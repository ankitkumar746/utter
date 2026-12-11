//! The menu bar icons, decoded from the PNG files in `assets/`.

/// RGBA pixels, width and height of a PNG; `None` if it cannot be read.
pub fn decode(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    if frame.color_type != png::ColorType::Rgba || frame.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(frame.buffer_size());
    Some((buf, frame.width, frame.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_icon_is_36_px_rgba() {
        for bytes in [
            &include_bytes!("../assets/menu-idle.png")[..],
            include_bytes!("../assets/menu-listening.png"),
            include_bytes!("../assets/menu-transcribing.png"),
            include_bytes!("../assets/menu-attention.png"),
        ] {
            let (rgba, w, h) = decode(bytes).expect("decodes");
            assert_eq!((w, h, rgba.len()), (36, 36, 36 * 36 * 4));
            assert!(rgba.chunks(4).any(|p| p[3] > 200), "has a drawing");
        }
    }
}
