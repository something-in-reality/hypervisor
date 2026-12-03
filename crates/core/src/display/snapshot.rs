//! A frame as a PNG file's bytes, for looking at what a display was given.

/// The PNG of `height` rows of `width` pixels, each four bytes (blue, green, red and one
/// ignored), `stride` bytes apart in `pixels`.
///
/// # Panics
///
/// If `pixels` is shorter than the rows it is said to hold.
pub fn png(
    pixels: &[u8],
    stride: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, png::EncodingError> {
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in pixels.chunks(stride).take(height as usize) {
        for &[blue, green, red, _] in row[..width as usize * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&[red, green, blue]);
        }
    }
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgb)?;
    writer.finish()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::png;

    #[test]
    fn a_frame_is_read_back_from_its_png_with_red_and_blue_in_place() {
        // Two rows of two pixels with four bytes of padding after each row.
        let pixels = [
            1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
            7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
        ];
        let file = png(&pixels, 12, 2, 2).unwrap();
        let mut reader = ::png::Decoder::new(std::io::Cursor::new(file))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(rgb, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
    }
}
