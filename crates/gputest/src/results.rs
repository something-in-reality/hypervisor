//! What the guest's programs hand back: deqp-runner's unexpected results, fio's speeds and the
//! display's snapshots.

use std::fmt;

/// deqp-runner's `failures.csv`, lines `<test>,<status>` of the results that differ from the
/// baseline, split into regressions and improvements (`UnexpectedImprovement(…)`: a test of the
/// baseline that now does better, to be taken out of it).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unexpected {
    pub regressions: Vec<String>,
    pub improvements: Vec<String>,
}

pub fn unexpected(failures: &str) -> Unexpected {
    let mut unexpected = Unexpected::default();
    for line in failures.lines().filter(|line| line.contains(',')) {
        if line.contains(",UnexpectedImprovement") {
            unexpected.improvements.push(line.to_owned());
        } else {
            unexpected.regressions.push(line.to_owned());
        }
    }
    unexpected
}

impl fmt::Display for Unexpected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} regressions, {} improvements",
            self.regressions.len(),
            self.improvements.len()
        )?;
        if let Some(first) = self.regressions.first().or(self.improvements.first()) {
            write!(f, ", first {first}")?;
        }
        Ok(())
    }
}

/// The speeds of `guest.sh disk`'s jobs `write`, `read` and `sync` in fio's JSON, on one line; `None`
/// for another text.
pub fn disk(output: &str) -> Option<String> {
    let output: serde_json::Value = serde_json::from_str(output).ok()?;
    let jobs = output["jobs"].as_array()?;
    let job = |name: &str| jobs.iter().find(|job| job["jobname"] == name);
    let rate = |name: &str| Some(job(name)?[name]["bw_bytes"].as_f64()? / 1e6);
    let sync = &job("sync")?["sync"]["lat_ns"];
    let sync = |percentile: &str| Some(sync["percentile"][percentile].as_f64()? / 1e6);
    Some(format!(
        "MB/s: write and sync {:.0}, read {:.0}; ms 50/99 %: fsync of 4 KiB {:.2}/{:.2}",
        rate("write")?,
        rate("read")?,
        sync("50.000000")?,
        sync("99.000000")?,
    ))
}

/// A PNG's pixels as packed 8-bit RGB rows, with its width and height; `None` for a file that
/// is no 8-bit RGB or RGBA PNG.
pub fn rgb(png: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    if info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let pixels = match info.color_type {
        png::ColorType::Rgb => pixels,
        png::ColorType::Rgba => pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[red, green, blue, _]| [*red, *green, *blue])
            .collect(),
        _ => return None,
    };
    Some((pixels, info.width, info.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_split_into_regressions_and_improvements() {
        let csv = "dEQP-VK.a,Fail\ndEQP-VK.b,UnexpectedImprovement(Pass)\ndEQP-VK.c,Crash\n";
        assert_eq!(
            unexpected(csv),
            Unexpected {
                regressions: vec!["dEQP-VK.a,Fail".into(), "dEQP-VK.c,Crash".into()],
                improvements: vec!["dEQP-VK.b,UnexpectedImprovement(Pass)".into()],
            }
        );
        assert_eq!(unexpected(""), Unexpected::default());
    }

    #[test]
    fn fio_s_jobs_are_read_by_name() {
        let output = r#"{"fio version": "fio-3.41", "jobs": [
            {"jobname": "write", "write": {"bw_bytes": 1500000000}},
            {"jobname": "read", "read": {"bw_bytes": 4000400000}},
            {"jobname": "sync", "sync": {"lat_ns": {"percentile":
                {"50.000000": 4100000, "99.000000": 9030000}}}}]}"#;
        assert_eq!(
            disk(output).as_deref(),
            Some("MB/s: write and sync 1500, read 4000; ms 50/99 %: fsync of 4 KiB 4.10/9.03")
        );
        assert_eq!(disk("fio: No space left on device"), None);
        assert_eq!(disk(r#"{"jobs": []}"#), None);
    }

    #[test]
    fn a_png_reads_back_as_rgb() {
        for (colour, channels) in [(png::ColorType::Rgb, 3), (png::ColorType::Rgba, 4)] {
            let pixels: Vec<u8> = (0..2 * 3 * channels).map(|byte| byte as u8).collect();
            let mut file = Vec::new();
            let mut encoder = png::Encoder::new(&mut file, 2, 3);
            encoder.set_color(colour);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&pixels).unwrap();
            writer.finish().unwrap();
            let (rgb, width, height) = rgb(&file).unwrap();
            assert_eq!((width, height), (2, 3));
            let expected: Vec<u8> = pixels
                .chunks_exact(channels)
                .flat_map(|pixel| pixel[..3].to_vec())
                .collect();
            assert_eq!(rgb, expected);
        }
        assert_eq!(rgb(b"no png"), None);
    }
}
