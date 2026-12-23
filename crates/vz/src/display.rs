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

use std::sync::{Arc, Mutex, mpsc};

use dispatch2::{DispatchQueue, run_on_main};
use hypervisor_core::display::offscreen::{Mode as OffscreenMode, mode as offscreen_mode};
use hypervisor_core::display::{Event, Refresh};
use hypervisor_core::input::{Keyboard, Output};
use hypervisor_core::log;
use hypervisor_core::protocol::{Device, InputEvent};
use hypervisor_devices::gpu::{Cursor, Display, Frame};
use hypervisor_devices::virtio_gpu::MAX_SCANOUTS;
use objc2::MainThreadMarker;
use objc2_quartz_core::CACurrentMediaTime;

pub(crate) use input::monitor_keys;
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
    /// Whether this is a scratch app ([`crate::scratch`]): its windows open without activating
    /// it, and it takes no keys from macOS.
    scratch: bool,
    /// Called with a display's new mode, `None` when it closes.
    changed: Mutex<Option<Changed>>,
    /// Takes the windows' input events for the guest.
    input: Mutex<Option<mpsc::Sender<Vec<InputEvent>>>>,
    keyboard: Mutex<Keyboard>,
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
    #[error("the Mac has no screen")]
    NoScreen,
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

/// Seconds since the Unix epoch at `time` on the media clock that `presentedTime` uses.
fn wall(time: f64) -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    now - (CACurrentMediaTime() - time)
}

impl Screens {
    /// The displays of `guest`, all closed.
    pub(crate) fn new(guest: &str) -> Screens {
        let test_screen = std::env::var("HYPERVISOR_TEST_SCREEN").unwrap_or_default();
        Screens(Arc::new(Shared {
            guest: guest.to_owned(),
            slots: std::array::from_fn(|_| Mutex::default()),
            offscreen: offscreen_mode(&test_screen),
            scratch: crate::scratch(),
            changed: Mutex::new(None),
            input: Mutex::new(None),
            keyboard: Mutex::default(),
            layout: Mutex::default(),
        }))
    }

    /// Whether the displays open without windows.
    pub(crate) fn offscreen(&self) -> bool {
        self.0.offscreen.is_some()
    }

    /// Whether a display is open.
    pub fn any_open(&self) -> bool {
        self.screens().next().is_some()
    }

    /// The guest's name.
    pub fn guest(&self) -> &str {
        &self.0.guest
    }

    /// Display `index` while it is open.
    fn screen(&self, index: usize) -> Option<Arc<Screen>> {
        self.0.slots.get(index)?.lock().unwrap().screen.clone()
    }

    /// The open displays, each with its index.
    fn screens(&self) -> impl Iterator<Item = (usize, Arc<Screen>)> + '_ {
        (0..MAX_SCANOUTS).filter_map(|index| Some((index, self.screen(index)?)))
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
            log!("layout: {}", placed.join(", "));
            *layout = outputs;
        }
    }

    /// Calls `changed` with the index and the mode of each open display, now and whenever the mode
    /// changes, and with `None` when a display closes.
    pub fn on_change(&self, changed: impl Fn(usize, Option<Display>) + Send + 'static) {
        run_on_main(|_| {
            for (index, screen) in self.screens() {
                changed(index, Some(*screen.size.lock().unwrap()));
            }
            *self.0.changed.lock().unwrap() = Some(Box::new(changed));
        });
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
            log!(
                "display {index}: {}x{} pixels, {}x{} mm at {} Hz",
                mode.pixels.0,
                mode.pixels.1,
                mode.millimetres.0,
                mode.millimetres.1,
                mode.refresh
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

    /// Brings the first open display's window to the front, or opens a display if none is open.
    pub fn show(&self) -> Result<(), Unopened> {
        run_on_main(|mtm| match self.screens().next() {
            Some((index, _)) => {
                window::show(mtm, index, !self.0.scratch);
                Ok(())
            }
            None => self.open_on_main(mtm).map(drop),
        })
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
            None => window::open(mtm, self, index, staged).ok_or(Unopened::NoScreen)?,
        };
        let screen = Screen {
            presenter,
            size: Mutex::new(mode),
            moved: Mutex::new(None),
            refresh: Mutex::default(),
        };
        self.0.slots[index].lock().unwrap().screen = Some(Arc::new(screen));
        log!(
            "display {index} opened, {}x{} pixels, {}x{} mm at {} Hz",
            mode.pixels.0,
            mode.pixels.1,
            mode.millimetres.0,
            mode.millimetres.1,
            mode.refresh
        );
        self.notify(index, Some(mode));
        if self.0.offscreen.is_none() {
            if !self.0.scratch && !input::ask_for_keys() {
                log!("display: without Accessibility, macOS keeps Command-Tab and its like");
            }
            window::show(mtm, index, !self.0.scratch);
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
        window::closed(mtm, index);
        log!("display {index} closed");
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

    /// The guest took input or flushed a frame for display `index`: its Mac display is asked for
    /// its full refresh rate, if it is not already.
    fn active(&self, index: usize, screen: &Screen) {
        let now = CACurrentMediaTime();
        if screen.refresh.lock().unwrap().touch(now) {
            DispatchQueue::main().exec_async(move || input::refresh(index));
        }
    }

    /// Sends the keyboard's or the pointer's `events` to the guest. The next frame of each display
    /// is the answer to a key that went down.
    pub fn input(&self, events: &[InputEvent]) {
        if events.is_empty() {
            return;
        }
        record::record(CACurrentMediaTime(), Event::Input);
        let pressed = |event: &InputEvent| event.device == Device::Keyboard && event.value != 0;
        let pressed = events.iter().any(pressed);
        for (index, screen) in self.screens() {
            self.active(index, &screen);
            if pressed {
                screen.presenter.pressed();
            }
        }
        if let Some(input) = &*self.0.input.lock().unwrap() {
            let _ = input.send(events.to_vec());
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
            Some(still) => log!(
                "display {index}: guest pointer moved after {still:.1} s at {:.3}",
                wall(now)
            ),
            None => log!(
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
