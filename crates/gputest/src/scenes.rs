//! The scenes (`guest/scenes.c`): each rendered on the device and on the software reference
//! (llvmpipe) in the same guest, and the two compared under the scene's bound in
//! `guest/scenes.list`, WebRender's reftest form `fuzzy(<channel>, <pixels>) <scene>`: at most
//! `pixels` pixels differ, none by more than `channel` in any channel.

use std::fmt;

/// How far a scene's two renderings may differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound {
    /// The largest difference of a channel.
    pub channel: u8,
    /// The most pixels that differ.
    pub pixels: usize,
}

impl Bound {
    pub fn holds(self, difference: &Difference) -> bool {
        difference.largest <= self.channel && difference.pixels <= self.pixels
    }
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fuzzy({},{})", self.channel, self.pixels)
    }
}

/// The manifest's scenes and their bounds, in its order; an error names the line it cannot read.
pub fn manifest(text: &str) -> Result<Vec<(String, Bound)>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let read = || {
                let (bound, scene) = line.strip_prefix("fuzzy(")?.split_once(')')?;
                let (channel, pixels) = bound.split_once(',')?;
                let scene = scene.trim();
                (!scene.is_empty() && !scene.contains(char::is_whitespace)).then_some(())?;
                Some((
                    scene.to_owned(),
                    Bound {
                        channel: channel.trim().parse().ok()?,
                        pixels: pixels.trim().parse().ok()?,
                    },
                ))
            };
            read().ok_or_else(|| format!("not `fuzzy(<channel>,<pixels>) <scene>`: {line}"))
        })
        .collect()
}

/// An RGBA image, top row first.
#[derive(Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    /// The opaque image of packed RGB rows.
    pub fn opaque((rgb, width, height): (Vec<u8>, u32, u32)) -> Image {
        let pixels = rgb.as_chunks::<3>().0.iter();
        Image {
            width,
            height,
            rgba: pixels.flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        }
    }
}

/// Files as the guest hands them back: a line naming each, then the file, a PAM of RGBA. An
/// error names the file it cannot read.
pub fn files(mut bytes: &[u8]) -> Result<Vec<(String, Image)>, String> {
    let mut files = Vec::new();
    while !bytes.is_empty() {
        let (name, rest) = line(bytes).ok_or("no file name")?;
        let (image, rest) = pam(rest).ok_or_else(|| format!("{name}: no RGBA PAM"))?;
        files.push((name.to_owned(), image));
        bytes = rest;
    }
    Ok(files)
}

/// The first line of `bytes` and what follows it.
fn line(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let end = bytes.iter().position(|&byte| byte == b'\n')?;
    Some((std::str::from_utf8(&bytes[..end]).ok()?, &bytes[end + 1..]))
}

/// A PAM of depth 4 and maxval 255 at the start of `bytes`, and what follows it.
fn pam(bytes: &[u8]) -> Option<(Image, &[u8])> {
    let (magic, mut rest) = line(bytes)?;
    (magic == "P7").then_some(())?;
    let (mut width, mut height, mut depth, mut maxval) = (None, None, None, None);
    loop {
        let (header, after) = line(rest)?;
        rest = after;
        if header == "ENDHDR" {
            break;
        }
        let (key, value) = header.split_once(' ')?;
        match key {
            "WIDTH" => width = value.parse::<u32>().ok(),
            "HEIGHT" => height = value.parse::<u32>().ok(),
            "DEPTH" => depth = value.parse::<u32>().ok(),
            "MAXVAL" => maxval = value.parse::<u32>().ok(),
            _ => {}
        }
    }
    (depth? == 4 && maxval? == 255).then_some(())?;
    let (width, height) = (width?, height?);
    let size = width as usize * height as usize * 4;
    let rgba = rest.get(..size)?.to_vec();
    Some((
        Image {
            width,
            height,
            rgba,
        },
        &rest[size..],
    ))
}

/// Where two images of one size differ.
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    /// The largest difference of a channel.
    pub largest: u8,
    /// The pixels that differ.
    pub pixels: usize,
    /// The first pixel that differs, as (x, y) from the top left.
    pub first: Option<(u32, u32)>,
}

/// How `a` and `b` differ; `None` when their sizes do.
pub fn compare(a: &Image, b: &Image) -> Option<Difference> {
    (a.width == b.width && a.height == b.height && a.rgba.len() == b.rgba.len()).then_some(())?;
    let mut difference = Difference {
        largest: 0,
        pixels: 0,
        first: None,
    };
    for (index, (p, q)) in a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0)
        .enumerate()
    {
        let largest = p
            .iter()
            .zip(q)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        if largest > 0 {
            difference.largest = difference.largest.max(largest);
            difference.pixels += 1;
            let index = index as u32;
            difference
                .first
                .get_or_insert((index % a.width, index / a.width));
        }
    }
    Some(difference)
}

/// An image of where `a` and `b` (of one size) differ: a pixel that differs is red, brighter the
/// larger its difference; one that does not is `a`'s, dimmed to a quarter in grey.
pub fn diff(a: &Image, b: &Image) -> Image {
    let rgba = a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0)
        .flat_map(|(p, q)| {
            let largest = p
                .iter()
                .zip(q)
                .map(|(x, y)| x.abs_diff(*y))
                .max()
                .unwrap_or(0);
            if largest > 0 {
                [128u8.saturating_add(largest / 2), 0, 0, 255]
            } else {
                let grey = ((u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2])) / 12) as u8;
                [grey, grey, grey, 255]
            }
        })
        .collect();
    Image {
        width: a.width,
        height: a.height,
        rgba,
    }
}

/// `image` as a PNG file's bytes.
pub fn png(image: &Image) -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    // Writing to a vector fails only on an image whose size disagrees with its pixels, which
    // `pam`, `diff` and the tests never make.
    if let Ok(mut writer) = encoder.write_header() {
        let _ = writer.write_image_data(&image.rgba);
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn image(width: u32, height: u32, rgba: Vec<u8>) -> Image {
        Image {
            width,
            height,
            rgba,
        }
    }

    fn file(name: &str, image: &Image) -> Vec<u8> {
        let mut bytes = format!(
            "{name}\nP7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n",
            image.width, image.height
        )
        .into_bytes();
        bytes.extend(&image.rgba);
        bytes
    }

    #[test]
    fn the_manifest_reads_bounds_and_names_a_line_it_cannot() {
        let text = "# bounds\nfuzzy(0,0) glyphs\n\n  fuzzy( 3 , 120 ) blur\n";
        assert_eq!(
            manifest(text).unwrap(),
            vec![
                (
                    "glyphs".into(),
                    Bound {
                        channel: 0,
                        pixels: 0
                    }
                ),
                (
                    "blur".into(),
                    Bound {
                        channel: 3,
                        pixels: 120
                    }
                ),
            ]
        );
        for bad in [
            "fuzzy(0) a",
            "fuzzy(0,0)",
            "fuzzy(300,0) a",
            "exact a",
            "fuzzy(0,0) a b",
        ] {
            assert!(manifest(bad).unwrap_err().contains(bad), "{bad}");
        }
    }

    #[test]
    fn files_read_back_in_order_and_a_short_one_is_named() {
        let a = image(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let b = image(1, 2, vec![9; 8]);
        let bytes = [file("venus/a.pam", &a), file("llvmpipe/b.pam", &b)].concat();
        assert_eq!(
            files(&bytes).unwrap(),
            vec![("venus/a.pam".into(), a), ("llvmpipe/b.pam".into(), b)]
        );
        let short = &bytes[..bytes.len() - 1];
        assert_eq!(files(short).unwrap_err(), "llvmpipe/b.pam: no RGBA PAM");
        assert_eq!(files(b"").unwrap(), vec![]);
    }

    #[test]
    fn a_difference_counts_pixels_and_keeps_the_largest_and_the_first() {
        let a = image(2, 2, vec![0; 16]);
        let mut rgba = vec![0; 16];
        rgba[4 * 3 + 1] = 2;
        rgba[4 * 2 + 3] = 9;
        let b = image(2, 2, rgba);
        let difference = compare(&a, &b).unwrap();
        assert_eq!(
            difference,
            Difference {
                largest: 9,
                pixels: 2,
                first: Some((0, 1))
            }
        );
        assert!(
            Bound {
                channel: 9,
                pixels: 2
            }
            .holds(&difference)
        );
        assert!(
            !Bound {
                channel: 8,
                pixels: 2
            }
            .holds(&difference)
        );
        assert!(
            !Bound {
                channel: 9,
                pixels: 1
            }
            .holds(&difference)
        );
        assert_eq!(compare(&a, &image(1, 4, vec![0; 16])), None);
    }

    proptest! {
        #[test]
        fn an_image_equals_itself_and_its_diff_is_grey(rgba in proptest::collection::vec(any::<u8>(), 4 * 6)) {
            let a = image(3, 2, rgba);
            prop_assert_eq!(compare(&a, &a), Some(Difference { largest: 0, pixels: 0, first: None }));
            let diff = diff(&a, &a);
            prop_assert!(diff.rgba.as_chunks::<4>().0.iter().all(|[r, g, b, alpha]| r == g && g == b && *alpha == 255));
        }

        #[test]
        fn a_png_holds_the_image(rgba in proptest::collection::vec(any::<u8>(), 4 * 6)) {
            let a = image(2, 3, rgba);
            let file = png(&a);
            let mut reader = png::Decoder::new(std::io::Cursor::new(&file)).read_info().unwrap();
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            reader.next_frame(&mut pixels).unwrap();
            prop_assert_eq!(pixels, a.rgba);
        }
    }
}
