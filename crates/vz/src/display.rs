//! The guest's displays on the Mac. A display is one of the GPU device's sixteen scanouts: off, or
//! open in one ordinary window (on a test screen, offscreen without one). AppKit runs on the main
//! thread; each open display has a [`presenter`] thread that copies the guest's scanout into its
//! window's `CAMetalLayer`, and its window's view takes the keyboard and the pointer for the
//! guest's [`input`] devices. The pointer is the Mac's own cursor: its position over a view is the
//! guest's absolute pointer, and its image over the view is the guest's cursor image, so it never
//! waits for a guest frame.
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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use dispatch2::{DispatchQueue, run_on_main};
use hypervisor_core::display::offscreen::{Mode as OffscreenMode, mode as offscreen_mode};
use hypervisor_core::display::{Event, Refresh};
use hypervisor_core::input::Output;
use hypervisor_core::protocol::InputEvent;
use hypervisor_devices::gpu::{Cursor, Display, Frame};
use hypervisor_devices::virtio_gpu::MAX_SCANOUTS;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
};
use objc2_core_foundation::CGPoint;
use objc2_quartz_core::CACurrentMediaTime;

pub use presenter::FrameBuffer;
use presenter::{Presenter, Target};

/// The guest's displays as the Mac shows them, which the GPU device presents into.
#[derive(Clone)]
pub struct Screens(Arc<Shared>);

struct Shared {
    /// The guest's name.
    guest: String,
    /// Each scanout's display, by index.
    slots: [Mutex<Slot>; MAX_SCANOUTS],
    /// `HYPERVISOR_TEST_SCREEN`'s offscreen mode: a display opens without a window, in it.
    offscreen: Option<OffscreenMode>,
    /// Whether this is a scratch app ([`crate::scratch`]): its windows open on the built-in panel
    /// without activating it, and it takes no keys from macOS.
    scratch: bool,
    /// Called with a display's new mode, `None` when it closes.
    changed: Mutex<Option<Changed>>,
    /// Takes the windows' input events for the guest.
    input: Mutex<Option<mpsc::Sender<Vec<InputEvent>>>>,
    /// Whether the keys macOS keeps for itself go to the guest while one of its windows is key:
    /// from an `open` or a click in one of its windows until the release chord.
    captured: AtomicBool,
    /// The guest's outputs as its compositor lays them out, which place the pointer.
    layout: Mutex<Vec<Output>>,
}

/// Called with a display's index and its new mode, `None` when it closes.
type Changed = Box<dyn Fn(usize, Option<Display>) + Send>;

/// A scanout's display.
#[derive(Default)]
struct Slot {
    /// The display while it is open.
    screen: Option<Arc<Screen>>,
    /// The frames staged on the scanout so far, over every time it was open: a display opened
    /// again numbers its frames on from here, so a flush staged before it closed waits for none
    /// of the new display's frames.
    staged: u64,
}

/// Why a display did not open.
#[derive(Debug, thiserror::Error)]
pub enum Unopened {
    #[error("every display is open")]
    Full,
    /// A scratch app's window would have been on another screen than the built-in panel.
    #[error("a scratch window would open on {0}, not the built-in panel")]
    NotBuiltIn(String),
}

/// An open display.
struct Screen {
    presenter: Arc<Presenter>,
    /// The display's mode: its view's size, or the offscreen mode.
    size: Mutex<Display>,
    /// When the guest last reported its pointer moving, on the media clock.
    moved: Mutex<Option<f64>>,
    /// The request for the Mac display's full refresh rate while the guest is in use.
    refresh: Mutex<Refresh>,
}

/// An open display as [`Screens::list`] gives it.
pub struct Open {
    pub index: usize,
    pub mode: Display,
    /// The Mac screen its window is on; `offscreen` for one without a window.
    pub screen: String,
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

    /// Display `index` while it is open.
    fn screen(&self, index: usize) -> Option<Arc<Screen>> {
        self.0.slots.get(index)?.lock().unwrap().screen.clone()
    }

    /// The open displays.
    fn screens(&self) -> impl Iterator<Item = Arc<Screen>> + '_ {
        (0..MAX_SCANOUTS).filter_map(|index| self.screen(index))
    }

    /// The mode of display `index`; `None` while it is off.
    pub fn size(&self, index: usize) -> Option<Display> {
        self.screen(index)
            .map(|screen| *screen.size.lock().unwrap())
    }

    /// The guest's outputs as its compositor lays them out.
    fn layout(&self) -> Vec<Output> {
        self.0.layout.lock().unwrap().clone()
    }

    /// The guest reported its outputs' layout, by which the pointer is placed from then on.
    /// A changed one is logged: `layout: display 0 at 0,0 1512x982, display 1 at …`.
    pub fn lay_out(&self, outputs: Vec<Output>) {
        let mut layout = self.0.layout.lock().unwrap();
        if *layout != outputs {
            let placed: Vec<String> = outputs
                .iter()
                .map(|output| {
                    format!(
                        "display {} at {},{} {}x{}",
                        output.display, output.x, output.y, output.width, output.height
                    )
                })
                .collect();
            eprintln!("layout: {}", placed.join(", "));
            *layout = outputs;
        }
    }

    /// Calls `changed` with a display's index and its new mode whenever it changes: opened or a
    /// new mode (`Some`), or closed (`None`).
    pub fn on_change(&self, changed: impl Fn(usize, Option<Display>) + Send + 'static) {
        *self.0.changed.lock().unwrap() = Some(Box::new(changed));
    }

    fn notify(&self, index: usize, mode: Option<Display>) {
        if let Some(changed) = &*self.0.changed.lock().unwrap() {
            changed(index, mode);
        }
    }

    /// Sets open display `index`'s mode, telling `on_change`'s callback when it is a new one.
    fn change(&self, index: usize, mode: Display) {
        let Some(screen) = self.screen(index) else {
            return;
        };
        let before = std::mem::replace(&mut *screen.size.lock().unwrap(), mode);
        if before.refresh != mode.refresh {
            screen.presenter.set_refresh(mode.refresh);
            input::set_rate(index, mode.refresh as f32);
        }
        if before != mode {
            eprintln!(
                "display {index}: {}x{} pixels, {}x{} mm at {} Hz",
                mode.pixels.0, mode.pixels.1, mode.millimetres.0, mode.millimetres.1, mode.refresh
            );
            self.notify(index, Some(mode));
        }
    }

    /// Opens the lowest display that is off, in a new window, and returns its index. The window
    /// of an app that is not a scratch one is made key and the app activated: the user asked for
    /// it.
    pub fn open(&self) -> Result<usize, Unopened> {
        run_on_main(|mtm| self.open_on_main(mtm))
    }

    /// Closes display `index`, as its window's close button does; `false` when it is not open.
    pub fn close(&self, index: usize) -> bool {
        run_on_main(|mtm| {
            if window::close(mtm, index) {
                return true;
            }
            self.screen(index).is_some() && {
                self.closed(mtm, index);
                true
            }
        })
    }

    /// The open displays, in order.
    pub fn list(&self) -> Vec<Open> {
        run_on_main(|mtm| {
            (0..MAX_SCANOUTS)
                .filter_map(|index| {
                    let mode = self.size(index)?;
                    let screen = window::screen_name(mtm, index).unwrap_or("offscreen".into());
                    Some(Open {
                        index,
                        mode,
                        screen,
                    })
                })
                .collect()
        })
    }

    fn open_on_main(&self, mtm: MainThreadMarker) -> Result<usize, Unopened> {
        let index = (0..MAX_SCANOUTS)
            .find(|&index| self.screen(index).is_none())
            .ok_or(Unopened::Full)?;
        let staged = self.0.slots[index].lock().unwrap().staged;
        let (presenter, mode) = match self.0.offscreen {
            Some(mode) => {
                let target = Target::Offscreen {
                    refresh: mode.refresh,
                };
                (
                    Presenter::new(index, target, staged),
                    offscreen_display(mode),
                )
            }
            None => window::open(mtm, self, index, staged).map_err(Unopened::NotBuiltIn)?,
        };
        let screen = Screen {
            presenter,
            size: Mutex::new(mode),
            moved: Mutex::new(None),
            refresh: Mutex::default(),
        };
        self.0.slots[index].lock().unwrap().screen = Some(Arc::new(screen));
        eprintln!(
            "display {index} opened, {}x{} pixels, {}x{} mm at {} Hz",
            mode.pixels.0, mode.pixels.1, mode.millimetres.0, mode.millimetres.1, mode.refresh
        );
        self.notify(index, Some(mode));
        if self.0.offscreen.is_none() {
            window::show(mtm, index, !self.0.scratch);
            if !self.0.scratch {
                self.0.captured.store(true, Ordering::Relaxed);
            }
        }
        Ok(index)
    }

    /// Display `index` is closed: its presenter ends, answering every flush it holds, and the
    /// guest sees its connector unplugged. Its window, if it has one, is closing.
    fn closed(&self, mtm: MainThreadMarker, index: usize) {
        {
            let mut slot = self.0.slots[index].lock().unwrap();
            let Some(screen) = slot.screen.take() else {
                return;
            };
            // No frame is staged on the display after this: `present` stages under the lock.
            slot.staged = screen.presenter.end();
        }
        window::closed(mtm, index, !self.0.scratch);
        eprintln!("display {index} closed");
        self.notify(index, None);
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

    /// Whether the keys macOS keeps for itself go to the guest.
    fn captured(&self) -> bool {
        self.0.captured.load(Ordering::Relaxed)
    }

    /// The keys macOS keeps for itself go to the guest, or with `false` stay with macOS.
    fn capture(&self, captured: bool) {
        self.0.captured.store(captured, Ordering::Relaxed);
    }

    /// The guest took input or flushed a frame for display `index`: its Mac display is asked for
    /// its full refresh rate, if it is not already.
    fn active(&self, index: usize, screen: &Screen) {
        let now = CACurrentMediaTime();
        if screen.refresh.lock().unwrap().touch(now) {
            DispatchQueue::main().exec_async(move || input::refresh(index));
        }
    }

    /// Sends `events` to the guest.
    fn input(&self, events: &[InputEvent]) {
        record::record(CACurrentMediaTime(), Event::Input);
        for index in 0..MAX_SCANOUTS {
            if let Some(screen) = self.screen(index) {
                self.active(index, &screen);
            }
        }
        if let Some(input) = &*self.0.input.lock().unwrap() {
            let _ = input.send(events.to_vec());
        }
    }

    /// A key went down: the next frame flushed to each display is its answer.
    fn pressed(&self) {
        for screen in self.screens() {
            screen.presenter.pressed();
        }
    }

    /// Stages `frame` for display `index`'s next refresh and returns its number. It never waits:
    /// [`after`](Self::after) holds each flush's answer until its frame is copied. A frame that
    /// cannot be shown, or of a display that is off, is number 0, which waits for nothing.
    pub fn present(&self, index: usize, frame: Frame<'_, FrameBuffer>) -> u64 {
        let Some(slot) = self.0.slots.get(index) else {
            return 0;
        };
        let slot = slot.lock().unwrap();
        let Some(screen) = &slot.screen else {
            return 0;
        };
        self.active(index, screen);
        screen.presenter.stage(frame)
    }

    /// Calls `then` once display `index` has copied frame `number`, or a later one, and if
    /// `paced` at the display's first refresh after that, one period of its mode at most: at
    /// once if the display is off.
    pub fn after(
        &self,
        index: usize,
        number: u64,
        paced: bool,
        then: impl FnOnce() + Send + 'static,
    ) {
        match self.screen(index) {
            Some(screen) => screen.presenter.after(number, paced, then),
            None => then(),
        }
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
        let Some(screen) = self.screen(index) else {
            return;
        };
        let now = CACurrentMediaTime();
        let mut moved = screen.moved.lock().unwrap();
        match moved.map(|moved| now - moved) {
            Some(still) if still < 1.0 => {}
            Some(still) => eprintln!(
                "display {index}: guest pointer moved after {still:.1} s at {:.3}",
                wall(now)
            ),
            None => eprintln!(
                "display {index}: guest pointer moved first at {:.3}",
                wall(now)
            ),
        }
        *moved = Some(now);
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

/// Runs `body` on a new thread while the main thread runs the app that shows the displays of the
/// guest named `guest`, each off until [`Screens::open`], and returns what `body` returns once it
/// has, with every display closed.
pub fn run<T: Send + 'static>(guest: &str, body: impl FnOnce(Screens) -> T + Send + 'static) -> T {
    let mtm = MainThreadMarker::new().expect("`display::run` runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // Out of the Dock while no display is open.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let test_screen = std::env::var("HYPERVISOR_TEST_SCREEN").unwrap_or_default();
    let scratch = crate::scratch();
    let screens = Screens(Arc::new(Shared {
        guest: guest.to_owned(),
        slots: std::array::from_fn(|_| Mutex::default()),
        offscreen: offscreen_mode(&test_screen),
        scratch,
        changed: Mutex::new(None),
        input: Mutex::new(None),
        captured: AtomicBool::new(false),
        layout: Mutex::default(),
    }));
    // Each pointer move reaches the guest as it happens.
    NSEvent::setMouseCoalescingEnabled(false);
    if !scratch {
        input::tap_keys();
    }

    let worker = {
        let screens = screens.clone();
        thread::spawn(move || {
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
        })
    };
    app.run();
    for index in 0..MAX_SCANOUTS {
        if !window::close(mtm, index) {
            screens.closed(mtm, index);
        }
    }
    worker.join().expect("the guest's thread")
}
