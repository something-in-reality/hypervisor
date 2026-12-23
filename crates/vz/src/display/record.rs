//! The recording of what the presenters see, which tests replay: `HYPERVISOR_RECORD=<file>`
//! writes each event as a line of `hypervisor_core::display::recording`'s format.

use std::fs::File;
use std::io::{LineWriter, Write};
use std::sync::{Mutex, OnceLock};

use hypervisor_core::display::Event;
use hypervisor_core::log;

/// The file of `HYPERVISOR_RECORD`, if it is set and can be created.
fn file() -> Option<&'static Mutex<LineWriter<File>>> {
    static FILE: OnceLock<Option<Mutex<LineWriter<File>>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = std::env::var_os("HYPERVISOR_RECORD")?;
        match File::create(&path) {
            Ok(file) => Some(Mutex::new(LineWriter::new(file))),
            Err(error) => {
                log!("display: no recording at {}: {error}", path.display());
                None
            }
        }
    })
    .as_ref()
}

/// Records `event` at `time` on the media clock.
pub(super) fn record(time: f64, event: Event) {
    if let Some(file) = file() {
        let _ = writeln!(file.lock().unwrap(), "{time:.6} {event}");
    }
}
