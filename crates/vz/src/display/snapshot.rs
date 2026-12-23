//! Frames as PNG files, for looking at what a display shows: with `HYPERVISOR_SNAPSHOT=<file>`
//! set, a presenter writes the frame it is about to show to that file whenever the file is not
//! there. Removing the file asks for the next frame.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use hypervisor_core::display::snapshot::png;
use hypervisor_core::log;

/// Whether a frame is being written.
static WRITING: AtomicBool = AtomicBool::new(false);

/// The file of `HYPERVISOR_SNAPSHOT`, if it is set.
fn file() -> Option<&'static Path> {
    static FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("HYPERVISOR_SNAPSHOT").map(Into::into))
        .as_deref()
}

/// Writes the frame of `height` rows of `width` pixels, `stride` bytes apart in `pixels`, to
/// the snapshot's file if one is asked for and not there. The file appears whole: it is
/// written beside its name and renamed.
pub(super) fn offer(pixels: &[u8], stride: usize, width: usize, height: usize) {
    let Some(file) = file() else {
        return;
    };
    if file.exists() || WRITING.swap(true, Ordering::AcqRel) {
        return;
    }
    let pixels = pixels[..stride * (height - 1) + width * 4].to_vec();
    std::thread::spawn(move || {
        let partial = file.with_extension("partial");
        let written = png(&pixels, stride, width as u32, height as u32)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&partial, bytes))
            .and_then(|()| std::fs::rename(&partial, file));
        if let Err(error) = written {
            log!("display: no snapshot at {}: {error}", file.display());
        }
        WRITING.store(false, Ordering::Release);
    });
}
