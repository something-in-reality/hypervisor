//! One Mac window per guest display. AppKit runs on the main thread; each window's view is a
//! `CAMetalLayer` that a [`presenter`] thread copies the guest's scanout into, and takes the
//! keyboard and the pointer for the guest's [`input`] devices. The pointer is the Mac's own
//! cursor: its position over the view is the guest's absolute pointer, and its image over the
//! view is the guest's cursor image, so it never waits for a guest frame.
#![expect(
    unsafe_code,
    reason = "AppKit, Core Animation and Metal calls whose preconditions are their types; Metal \
              queues and layers' drawables are used from any thread, as Metal allows, and AppKit \
              objects only on the main thread"
)]

mod input;
mod offscreen;
mod presenter;
mod record;
mod snapshot;
mod window;

use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use dispatch2::DispatchQueue;
use hypervisor_core::display::offscreen::{Mode as OffscreenMode, mode as offscreen_mode};
use hypervisor_core::display::{Event, Refresh};
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{Cursor, Display, Frame};
use hypervisor_devices::virtio_gpu::MAX_SCANOUTS;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSScreen, NSWindow,
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::CGDisplayIsBuiltin;
use objc2_foundation::NSString;
use objc2_quartz_core::CACurrentMediaTime;

use input::InputView;
pub use presenter::FrameBuffer;
use presenter::{Presenter, Target};
use window::{DisplayWindow, WindowDelegate, cover, display, screen_number};

/// The guest's displays as the Mac shows them, which the GPU device presents into.
#[derive(Clone)]
pub struct Screens(Arc<Shared>);

struct Shared {
    /// The guest's name.
    guest: String,
    screens: Vec<Screen>,
    /// Takes the windows' input events for the guest.
    input: Mutex<Option<mpsc::Sender<Vec<InputEvent>>>>,
}

/// Called with a display's new mode, `None` when it is unplugged.
type Changed = Box<dyn Fn(Option<Display>) + Send>;

struct Screen {
    presenter: Arc<Presenter>,
    /// When the guest last reported its pointer moving, on the media clock.
    moved: Mutex<f64>,
    /// The display's mode while it is plugged in: its view's size, or the offscreen mode.
    size: Mutex<Option<Display>>,
    /// Called with the display's new mode when it changes.
    changed: Mutex<Option<Changed>>,
    /// The request for the Mac display's full refresh rate while the guest is in use.
    refresh: Mutex<Refresh>,
}

/// Seconds since the Unix epoch at `time` on the media clock that `presentedTime` uses.
fn wall(time: f64) -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    now - (CACurrentMediaTime() - time)
}

impl Screens {
    /// The guest's name.
    pub fn guest(&self) -> &str {
        &self.0.guest
    }

    /// The number of displays.
    pub fn count(&self) -> usize {
        self.0.screens.len()
    }

    /// The mode of display `index`; `None` while it is unplugged.
    pub fn size(&self, index: usize) -> Option<Display> {
        *self.0.screens[index].size.lock().unwrap()
    }

    /// The displays' sizes in pixels, an unplugged one's 0 by 0.
    fn sizes(&self) -> Vec<(u32, u32)> {
        (0..self.count())
            .map(|index| self.size(index).map_or((0, 0), |size| size.pixels))
            .collect()
    }

    /// Calls `changed` with display `index`'s new mode whenever it changes: plugged in or a new
    /// mode (`Some`), or unplugged (`None`).
    pub fn on_change(&self, index: usize, changed: impl Fn(Option<Display>) + Send + 'static) {
        *self.0.screens[index].changed.lock().unwrap() = Some(Box::new(changed));
    }

    /// Sets display `index`'s mode, telling `on_change`'s callback when it is a new one.
    fn change(&self, index: usize, mode: Option<Display>) {
        let screen = &self.0.screens[index];
        if std::mem::replace(&mut *screen.size.lock().unwrap(), mode) != mode
            && let Some(changed) = &*screen.changed.lock().unwrap()
        {
            changed(mode);
        }
    }

    /// Plugs offscreen display `index` in with `mode`, changes its mode, or with `None` unplugs
    /// it; `false` when it is not an offscreen display, whose mode is its window's. Its presenter
    /// keeps the refresh rate of `HYPERVISOR_TEST_SCREEN`.
    pub fn set(&self, index: usize, mode: Option<OffscreenMode>) -> bool {
        let offscreen = self
            .0
            .screens
            .get(index)
            .is_some_and(|screen| screen.presenter.layer().is_none());
        if offscreen {
            self.change(index, mode.map(offscreen_display));
        }
        offscreen
    }

    /// Sends the windows' keyboard and pointer events to `input`.
    /// `input` runs on a thread of its own, so the main thread never waits on the guest.
    pub fn on_input(&self, input: impl Fn(&[InputEvent]) + Send + 'static) {
        let (events, received) = mpsc::channel::<Vec<InputEvent>>();
        crate::qos::interactive("hypervisor-input", move || {
            for events in received {
                input(&events);
            }
        })
        .expect("an input thread");
        *self.0.input.lock().unwrap() = Some(events);
    }

    /// The guest took input or flushed a frame for display `index`: its Mac display is asked for
    /// its full refresh rate, if it is not already.
    fn active(&self, index: usize) {
        let now = CACurrentMediaTime();
        if self.0.screens[index].refresh.lock().unwrap().touch(now) {
            DispatchQueue::main().exec_async(move || input::refresh(index));
        }
    }

    /// Sends `events` to the guest.
    fn input(&self, events: &[InputEvent]) {
        record::record(CACurrentMediaTime(), Event::Input);
        (0..self.count()).for_each(|index| self.active(index));
        if let Some(input) = &*self.0.input.lock().unwrap() {
            let _ = input.send(events.to_vec());
        }
    }

    /// A key went down: the next frame flushed to each display is its answer.
    fn pressed(&self) {
        for screen in &self.0.screens {
            screen.presenter.pressed();
        }
    }

    /// Stages `frame` for display `index`'s next refresh and returns its number. It never waits:
    /// [`after`](Self::after) holds each flush's answer until its frame is copied. A frame that
    /// cannot be shown is number 0, which waits for nothing.
    pub fn present(&self, index: usize, frame: Frame<'_, FrameBuffer>) -> u64 {
        self.active(index);
        self.0.screens[index].presenter.stage(frame)
    }

    /// Calls `then` once display `index` has copied frame `number`, or a later one: at once if
    /// it has.
    pub fn after(&self, index: usize, number: u64, then: impl FnOnce() + Send + 'static) {
        self.0.screens[index].presenter.after(number, then);
    }

    /// The guest's pointer image on a display becomes the Mac cursor's image over its view; where
    /// the guest shows none, a clear one.
    pub fn cursor(&self, cursor: Cursor) {
        input::cursor(cursor);
    }

    /// The guest reported its pointer moving on display `index`: the first report after a second
    /// without one is logged with its wall-clock time, which against the time of the Mac's
    /// event is how long the guest's compositor takes to follow the pointer.
    pub fn pointer_moved(&self, index: usize) {
        let Some(screen) = self.0.screens.get(index) else {
            return;
        };
        let now = CACurrentMediaTime();
        let mut moved = screen.moved.lock().unwrap();
        if now - *moved >= 1.0 {
            eprintln!(
                "display {index}: guest pointer moved after {:.1} s at {:.3}",
                now - *moved,
                wall(now)
            );
        }
        *moved = now;
    }
}

/// An offscreen display of `mode`.
fn offscreen_display(mode: OffscreenMode) -> Display {
    Display {
        pixels: mode.pixels,
        millimetres: mode.millimetres(),
        refresh: mode.refresh,
    }
}

/// Runs `body` on a new thread while the main thread shows `displays` windows titled `title`,
/// each full screen, and returns what `body` returns once it has, with the windows closed.
pub fn run<T: Send + 'static>(
    title: &str,
    displays: u32,
    body: impl FnOnce(Screens) -> T + Send + 'static,
) -> T {
    let mtm = MainThreadMarker::new().expect("`display::run` runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // The windows open under the accessory policy: macOS shows an accessory app's windows
    // whether or not it activates the app, and a regular app's only once it has been active.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let mut windows = Vec::new();
    let mut screens = Vec::new();
    let macs = NSScreen::screens(mtm);
    // Scratch guests (`HYPERVISOR_TEST_SCREEN=built-in`) show on the Mac's built-in panel alone,
    // and never take the focus from the owner's apps; offscreen ones
    // (`HYPERVISOR_TEST_SCREEN=offscreen[:<width>x<height>@<hz>]`) have no window at all.
    let test_screen = std::env::var("HYPERVISOR_TEST_SCREEN").unwrap_or_default();
    let offscreen = offscreen_mode(&test_screen);
    let scratch = hypervisor_core::display::scratch(&test_screen);
    let built_in = macs
        .iter()
        .find(|mac| CGDisplayIsBuiltin(screen_number(mac)));
    // Offscreen, every scanout has a display, the first `displays` plugged in and the others
    // off until `Screens::set` plugs them in.
    let count = match offscreen {
        Some(_) => MAX_SCANOUTS,
        None => displays as usize,
    };
    for index in 0..count {
        if let Some(mode) = offscreen {
            let size = offscreen_display(mode);
            let plugged = index < displays as usize;
            if plugged {
                eprintln!(
                    "display {index} is offscreen, {}x{} pixels at {} Hz",
                    size.pixels.0, size.pixels.1, size.refresh
                );
            }
            screens.push(Screen {
                presenter: Presenter::new(
                    index,
                    Target::Offscreen {
                        refresh: mode.refresh,
                    },
                ),
                moved: Mutex::new(0.0),
                size: Mutex::new(plugged.then_some(size)),
                changed: Mutex::new(None),
                refresh: Mutex::default(),
            });
            continue;
        }
        // Display `index` covers the Mac's screen `index`, or the last.
        let mac = match (&built_in, scratch) {
            (Some(built_in), true) => built_in.clone(),
            (None, true) => {
                panic!("`HYPERVISOR_TEST_SCREEN=built-in` on a Mac without a built-in panel")
            }
            (_, false) => macs
                .iter()
                .nth(index.min(macs.count().saturating_sub(1)))
                .expect("a screen"),
        };
        let window: Retained<NSWindow> = DisplayWindow::new(mtm, mac.frame()).into_super();
        unsafe { window.setReleasedWhenClosed(false) };
        cover(&window);
        let size = display(&window);
        // A panel with an adaptive refresh rate slows down while its picture is still, and the
        // first frame after a pause waits for its slow refresh.
        eprintln!(
            "display {index} is on {}, {}x{} pixels, {}x{} mm at {} Hz, refreshed every {:.1} to {:.1} ms",
            mac.localizedName(),
            size.pixels.0,
            size.pixels.1,
            size.millimetres.0,
            size.millimetres.1,
            size.refresh,
            mac.minimumRefreshInterval() * 1e3,
            mac.maximumRefreshInterval() * 1e3
        );
        window.setTitle(&NSString::from_str(title));
        screens.push(Screen {
            presenter: Presenter::new(
                index,
                Target::Layer {
                    scale: window.backingScaleFactor(),
                },
            ),
            moved: Mutex::new(0.0),
            size: Mutex::new(Some(size)),
            changed: Mutex::new(None),
            refresh: Mutex::default(),
        });
        windows.push(window);
    }
    let shared = Screens(Arc::new(Shared {
        guest: title.to_owned(),
        screens,
        input: Mutex::new(None),
    }));
    // Each pointer move reaches the guest as it happens.
    NSEvent::setMouseCoalescingEnabled(false);
    for (index, (window, screen)) in windows.iter().zip(&shared.0.screens).enumerate() {
        // A scratch guest's view starts released: nothing of the owner's input is taken until
        // its window is clicked.
        let view = InputView::new(mtm, shared.clone(), index, !scratch);
        view.setWantsLayer(true);
        view.setLayer(screen.presenter.layer().map(|layer| &**layer));
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
        let refresh = screen.size.lock().unwrap().map_or(60, |size| size.refresh);
        view.request_refresh(refresh as f32);
    }
    if !scratch {
        input::tap_keys();
    }
    let delegates: Vec<_> = windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let delegate = WindowDelegate::new(mtm, shared.clone(), index);
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            window.setAcceptsMouseMovedEvents(true);
            if !scratch {
                window.makeKeyAndOrderFront(None);
            }
            // In front even while another app is active: activation is the user's to give.
            window.orderFrontRegardless();
            delegate
        })
        .collect();
    // With its windows on the screen the app becomes a regular one, in the Dock and the app
    // switcher, and is activated once, never again, so a running guest never takes the focus
    // later. Cooperative activation (`activate`) waits for the active app to yield, which no app
    // does for a process launchd starts, and macOS refuses this one while the user types: the
    // windows show all the same, and a click gives them the keyboard. A scratch guest stays an
    // accessory, out of the Dock, and is never activated.
    if !scratch {
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[expect(
            deprecated,
            reason = "the one activation that needs no other app to yield, for a process launchd starts"
        )]
        app.activateIgnoringOtherApps(true);
    }

    let screens = shared.clone();
    let worker = thread::spawn(move || {
        let result = body(screens);
        DispatchQueue::main().exec_async(|| {
            let mtm = MainThreadMarker::new().expect("the main queue runs on the main thread");
            let app = NSApplication::sharedApplication(mtm);
            app.stop(None);
            // `stop` takes effect after the next event.
            let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                CGPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                0,
                0,
            );
            if let Some(event) = event {
                app.postEvent_atStart(&event, true);
            }
        });
        result
    });
    app.run();
    for window in &windows {
        window.setDelegate(None);
        window.close();
    }
    input::close();
    drop(delegates);
    worker.join().expect("the guest's thread")
}
