//! The test pattern: each pixel's colour names its own place in the pattern, so a frame shows
//! where every pixel landed. `guest/pattern.html` draws it.

use std::collections::HashMap;

/// The colour of the pattern's pixel at `x`, `y` from its top left corner, both below 4096: red
/// is `x` and green `y` modulo 256, blue's low four bits `x / 256` and its high four `y / 256`.
pub fn colour(x: u32, y: u32) -> [u8; 3] {
    [
        (x & 0xff) as u8,
        (y & 0xff) as u8,
        ((x >> 8) & 0xf | ((y >> 8) & 0xf) << 4) as u8,
    ]
}

/// The place in the pattern a colour names.
fn place([red, green, blue]: [u8; 3]) -> (u32, u32) {
    (
        u32::from(red) | u32::from(blue & 0xf) << 8,
        u32::from(green) | u32::from(blue >> 4) << 8,
    )
}

/// The pattern as a frame shows it: the top left corner most of its pixels agree on, the size
/// of the rectangle those pixels span, and how many pixels in that rectangle differ from the
/// pattern, with the first of them.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub origin: (u32, u32),
    pub size: (u32, u32),
    pub wrong: u64,
    pub first_wrong: Option<(u32, u32)>,
}

impl Found {
    /// Whether the pattern is shown whole and exactly over at least `size`.
    pub fn exact(&self, size: (u32, u32)) -> bool {
        self.wrong == 0 && self.size.0 >= size.0 && self.size.1 >= size.1
    }
}

/// Finds the pattern in a frame of `width` by `height` pixels, three bytes each, rows packed.
/// Black pixels, which name the pattern's corner alone and are every background, cast no vote.
/// `None` when no pixel names a place.
pub fn find(rgb: &[u8], width: u32, height: u32) -> Option<Found> {
    let pixel = |x: u32, y: u32| {
        let at = (y as usize * width as usize + x as usize) * 3;
        [rgb[at], rgb[at + 1], rgb[at + 2]]
    };
    // Each candidate corner: its votes and the farthest place its voters reach.
    let mut votes: HashMap<(u32, u32), (u64, (u32, u32))> = HashMap::new();
    for y in 0..height {
        for x in 0..width {
            let colour = pixel(x, y);
            if colour == [0; 3] {
                continue;
            }
            let (px, py) = place(colour);
            let (Some(ox), Some(oy)) = (x.checked_sub(px), y.checked_sub(py)) else {
                continue;
            };
            let vote = votes.entry((ox, oy)).or_insert((0, (x, y)));
            vote.0 += 1;
            vote.1 = (vote.1.0.max(x), vote.1.1.max(y));
        }
    }
    let (origin, (_, last)) = votes.into_iter().max_by_key(|(_, (count, _))| *count)?;
    let size = (last.0 - origin.0 + 1, last.1 - origin.1 + 1);
    let mut wrong = 0;
    let mut first_wrong = None;
    for y in origin.1..origin.1 + size.1 {
        for x in origin.0..origin.0 + size.0 {
            if pixel(x, y) != colour(x - origin.0, y - origin.1) {
                wrong += 1;
                first_wrong.get_or_insert((x, y));
            }
        }
    }
    Some(Found {
        origin,
        size,
        wrong,
        first_wrong,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A black frame of `width` by `height` with a `w` by `h` pattern at `at`, each row of the
    /// pattern `shear` pixels further right than the one above.
    fn frame(width: u32, height: u32, at: (u32, u32), (w, h): (u32, u32), shear: u32) -> Vec<u8> {
        let mut rgb = vec![0; (width * height * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (at.0 + x + y * shear, at.1 + y);
                if fx < width && fy < height {
                    let i = ((fy * width + fx) * 3) as usize;
                    rgb[i..i + 3].copy_from_slice(&colour(x, y));
                }
            }
        }
        rgb
    }

    #[test]
    fn each_colour_names_its_place() {
        for (x, y) in [(0, 0), (255, 256), (3599, 2337), (4095, 4095), (61, 37)] {
            assert_eq!(place(colour(x, y)), (x, y));
        }
    }

    #[test]
    fn the_pattern_is_found_where_it_is_drawn() {
        let found = find(&frame(700, 300, (7, 5), (600, 290), 0), 700, 300).unwrap();
        assert_eq!(
            found,
            Found {
                origin: (7, 5),
                size: (600, 290),
                wrong: 0,
                first_wrong: None
            }
        );
        assert!(found.exact((600, 290)));
        assert!(!found.exact((601, 290)));
    }

    #[test]
    fn a_wrong_pixel_is_counted() {
        let mut rgb = frame(64, 48, (2, 3), (50, 40), 0);
        let i = ((10 * 64 + 20) * 3) as usize;
        rgb[i] ^= 1;
        let found = find(&rgb, 64, 48).unwrap();
        assert_eq!((found.wrong, found.first_wrong), (1, Some((20, 10))));
        assert!(!found.exact((50, 40)));
    }

    #[test]
    fn rows_drawn_further_along_each_time_are_no_pattern() {
        // The shear of a row pitch the importer does not share: 48 pixels a row at 3600 wide.
        let found = find(&frame(900, 60, (0, 0), (300, 50), 48), 900, 60).unwrap();
        assert!(!found.exact((300, 50)), "{found:?}");
    }

    #[test]
    fn a_black_frame_has_no_pattern() {
        assert_eq!(find(&[0; 3 * 16], 4, 4), None);
    }
}
