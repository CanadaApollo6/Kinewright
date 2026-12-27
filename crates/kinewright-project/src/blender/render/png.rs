//! Keep the validated scanlines and sRGB tag. Drop ancillary data such as
//! private paths, text, EXIF orientation and alternate colour profiles.
use super::super::files::err;
use std::io::Cursor;

pub(super) fn validate(bytes: &mut Vec<u8>, size: (u32, u32)) -> Result<(), String> {
    if bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return Err("Missing Blender PNG signature.".into());
    }
    let mut read = 8;
    let mut keep = 8;
    loop {
        let header = bytes.get(read..read + 8).ok_or("Incomplete PNG header.")?;
        let length = u32::from_be_bytes(header[..4].try_into().map_err(err)?) as usize;
        let tag = &header[4..8];
        let next = read + 12 + length;
        if next > bytes.len() {
            return Err("Incomplete PNG frame.".into());
        }
        let end = tag == b"IEND";
        if matches!(tag, b"IHDR" | b"IDAT" | b"IEND" | b"sRGB") {
            bytes.copy_within(read..next, keep);
            keep += next - read;
        } else if !tag[0].is_ascii_lowercase()
            || matches!(tag, b"acTL" | b"fcTL" | b"fdAT" | b"tRNS")
        {
            return Err("Unexpected PNG frame format.".into());
        }
        read = next;
        if end {
            if read != bytes.len() || length != 0 {
                return Err("Invalid PNG ending.".into());
            }
            break;
        }
    }
    bytes.truncate(keep);
    let mut options = png::DecodeOptions::default();
    options.set_ignore_checksums(false);
    options.set_skip_ancillary_crc_failures(false);
    let mut decoder = png::Decoder::new_with_options(Cursor::new(bytes), options);
    decoder.set_limits(png::Limits { bytes: 8 << 20 });
    let mut reader = decoder.read_info().map_err(err)?;
    let info = reader.info();
    if (info.width, info.height) != size
        || info.interlaced
        || info.bit_depth != png::BitDepth::Sixteen
        || info.color_type != png::ColorType::Rgba
    {
        return Err("Expected a 16-bit RGBA frame at the requested size.".into());
    }
    for _ in 0..size.1 {
        reader
            .next_row()
            .map_err(err)?
            .ok_or("Missing Blender image row.")?;
    }
    reader.finish().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use png::{BitDepth, ColorType, Encoder};

    fn sample(depth: BitDepth, color: ColorType) -> Vec<u8> {
        let mut bytes = vec![];
        {
            let mut encoder = Encoder::new(&mut bytes, 3, 2);
            encoder.set_color(color);
            encoder.set_depth(depth);
            encoder
                .add_text_chunk("Note".into(), "Blender output".into())
                .unwrap();
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&vec![
                    89;
                    6 * color.samples()
                        * if depth == BitDepth::Sixteen { 2 } else { 1 }
                ])
                .unwrap();
        }
        bytes
    }

    #[test]
    fn validate_blender_pixels_and_strip_incidental_metadata() {
        let mut bytes = sample(BitDepth::Sixteen, ColorType::Rgba);
        assert!(bytes.windows(4).any(|tag| tag == b"tEXt"));
        validate(&mut bytes, (3, 2)).unwrap();
        assert!(!bytes.windows(4).any(|tag| tag == b"tEXt"));
        validate(&mut bytes, (3, 2)).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut pixels = [0; 48];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels, [89; 48]);
    }

    #[test]
    fn a_partial_or_wrong_frame_never_becomes_a_completed_frame() {
        let mut frame = sample(BitDepth::Sixteen, ColorType::Rgba);
        for end in 0..frame.len() {
            assert!(
                validate(&mut frame[..end].to_vec(), (3, 2)).is_err(),
                "{end}"
            );
        }
        assert!(validate(&mut frame.clone(), (2, 3)).is_err());
        assert!(validate(&mut sample(BitDepth::Eight, ColorType::Rgba), (3, 2)).is_err());
        assert!(validate(&mut sample(BitDepth::Sixteen, ColorType::Rgb), (3, 2)).is_err());
        let index = frame.windows(4).position(|tag| tag == b"IDAT").unwrap() + 5;
        let mut corrupt = frame.clone();
        corrupt[index] ^= 1;
        assert!(validate(&mut corrupt, (3, 2)).is_err());
        frame.extend_from_slice(b"junk");
        assert!(validate(&mut frame, (3, 2)).is_err());
    }
}
