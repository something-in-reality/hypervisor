//! A display no screen shows, for tests: `HYPERVISOR_TEST_SCREEN=offscreen[:<width>x<height>@<hz>]`
//! gives each guest display that mode, and its frames are copied into textures at a refresh rate
//! of its own instead of into a window. A test plugs such a display in with a mode of its own,
//! changes its mode and unplugs it with the control socket's `display` request.

/// An offscreen display's mode: its size in pixels and refresh rate in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Mode {
    /// Width and height.
    pub pixels: (u32, u32),
    /// Refreshes a second.
    pub refresh: u32,
}

impl Mode {
    /// A 14-inch MacBook Pro's panel at 1800 by 1169 points.
    pub const DEFAULT: Mode = Mode {
        pixels: (3600, 2338),
        refresh: 120,
    };

    /// The panel's size in millimetres at the built-in panel's density, 254 pixels an inch.
    pub fn millimetres(&self) -> (u32, u32) {
        let mm = |pixels: u32| (f64::from(pixels) * 25.4 / 254.0).round() as u32;
        (mm(self.pixels.0), mm(self.pixels.1))
    }
}

/// The offscreen mode `HYPERVISOR_TEST_SCREEN` asks for: `offscreen` is [`Mode::DEFAULT`],
/// `offscreen:<width>x<height>@<hz>` that mode; `None` for anything else.
pub fn mode(screen: &str) -> Option<Mode> {
    let rest = screen.strip_prefix("offscreen")?;
    if rest.is_empty() {
        return Some(Mode::DEFAULT);
    }
    let (size, refresh) = rest.strip_prefix(':')?.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    let positive = |text: &str| text.parse::<u32>().ok().filter(|&n| n > 0);
    Some(Mode {
        pixels: (positive(width)?, positive(height)?),
        refresh: positive(refresh)?,
    })
}

/// An offscreen display's refresh: the refreshes are every `period` seconds from 0, each shows
/// one frame at most, and a frame whose copy ends at a time is shown at the first refresh after
/// it that no earlier frame took.
pub struct Refreshes {
    period: f64,
    /// The last refresh taken, by number.
    last: u64,
}

impl Refreshes {
    /// A display that refreshes `refresh` times a second.
    pub fn new(refresh: u32) -> Self {
        Refreshes {
            period: 1.0 / f64::from(refresh.max(1)),
            last: 0,
        }
    }

    /// When the next copy may begin: one refresh before the first refresh no frame has taken,
    /// so at most one frame waits for the display.
    pub fn ready(&self) -> f64 {
        self.last as f64 * self.period
    }

    /// The time of the refresh that shows a frame copied by `copied`, which it takes.
    pub fn show(&mut self, copied: f64) -> f64 {
        let first = (copied / self.period).floor() as u64 + 1;
        self.last = first.max(self.last + 1);
        self.last as f64 * self.period
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mode_is_read_from_the_test_screen() {
        assert_eq!(mode("offscreen"), Some(Mode::DEFAULT));
        assert_eq!(
            mode("offscreen:1366x768@60"),
            Some(Mode {
                pixels: (1366, 768),
                refresh: 60
            })
        );
        for refused in [
            "built-in",
            "offscreen:",
            "offscreen:1366x768",
            "offscreen:0x768@60",
            "offscreen:1366x768@0",
            "offscreen1366x768@60",
            "offscreen:axb@c",
        ] {
            assert_eq!(mode(refused), None, "{refused}");
        }
        assert_eq!(Mode::DEFAULT.millimetres(), (360, 234));
    }

    #[test]
    fn each_refresh_shows_one_frame_at_most() {
        let mut refreshes = Refreshes::new(100);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // A copy ending inside a refresh interval is shown at its end.
        assert!(close(refreshes.show(0.015), 0.02));
        assert!(close(refreshes.ready(), 0.02));
        // A second copy in the same interval waits for the refresh after.
        assert!(close(refreshes.show(0.016), 0.03));
        // After a pause the next frame takes the first refresh after its copy.
        assert!(close(refreshes.show(0.5551), 0.56));
        assert!(close(refreshes.ready(), 0.56));
    }
}
