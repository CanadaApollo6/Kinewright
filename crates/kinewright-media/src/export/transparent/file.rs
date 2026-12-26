//! One frame as a PNG: 16-bit straight alpha in sRGB, and reading it back.
use std::{
    fs::File,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::{BufReader, Read, Seek as _},
    path::Path,
};

use crate::compositor::LayerImage;
use image::{
    ExtendedColorType, ImageDecoder as _, ImageEncoder as _,
    codecs::png::{CompressionType, FilterType, PngDecoder, PngEncoder},
};
use kinewright_core::MediaError;

use crate::decode::backend;

/// Light lost to the file's range that is worth telling a person about: about
/// half a step of 255 near white.
const VISIBLE_LOSS: f32 = 1.0 / 512.0;
/// The signature and the header chunk, which the colour tags follow.
const HEADER_BYTES: usize = 33;

/// A frame ready to be written.
pub(super) struct Encoded {
    pub bytes: Vec<u8>,
    pub empty: bool,
    pub clipped: bool,
    /// Identifies the samples, to compare with what a file holds.
    pub samples: u64,
}

/// Encode a frame of linear light multiplied by alpha. `None` is an empty one.
/// The frame is let go before the file is made, to hold less at a time.
pub(super) fn encode(
    frame: Option<LayerImage>,
    (width, height): (u32, u32),
) -> Result<Encoded, MediaError> {
    let count = width as usize * height as usize * 4;
    let mut samples = vec![0_u16; count];
    let (mut empty, mut clipped) = (true, false);
    if let Some(LayerImage {
        image: frame,
        has_glow,
    }) = frame
    {
        if frame.pixels.len() != count {
            return Err(MediaError::Backend(
                "a frame came back at another size".to_owned(),
            ));
        }
        let pixels = frame.pixels.as_chunks::<4>().0;
        for (pixel, out) in pixels.iter().zip(samples.as_chunks_mut::<4>().0) {
            let [red, green, blue, alpha] = *pixel;
            // PNG has no separate channel for additive light. Use the least
            // extra coverage that can reproduce the glow over black.
            let alpha = if has_glow {
                let peak = red.max(green).max(blue);
                clipped |= alpha < 1.0 && peak > 1.0 + VISIBLE_LOSS;
                alpha.max(peak)
            } else {
                alpha
            };
            if alpha <= 0.0 {
                continue;
            }
            let alpha = alpha.min(1.0);
            let straight = [red, green, blue].map(|light| light / alpha);
            // Over a whole pixel nothing is mixed in, so every export clips alike.
            clipped |= alpha < 1.0
                && (straight.iter())
                    .any(|light| (light - light.clamp(0.0, 1.0)).abs() * alpha > VISIBLE_LOSS);
            let [red, green, blue] = straight.map(|light| quantize(encode_srgb(light)));
            *out = [red, green, blue, quantize(alpha)];
            empty &= out[3] == 0;
        }
    }
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            bytemuck::cast_slice(&samples),
            width,
            height,
            ExtendedColorType::Rgba16,
        )
        .map_err(backend)?;
    bytes.splice(HEADER_BYTES..HEADER_BYTES, color_tags());
    Ok(Encoded {
        bytes,
        empty,
        clipped,
        samples: identity(&samples),
    })
}

fn identity(samples: &[u16]) -> u64 {
    let mut hasher = DefaultHasher::new();
    samples.hash(&mut hasher);
    hasher.finish()
}

fn encode_srgb(light: f32) -> f32 {
    let light = light.clamp(0.0, 1.0);
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a value held to 0..=1 fits the 16-bit scale"
)]
fn quantize(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

/// The sRGB tag, with the gamma and primaries older readers look for.
fn color_tags() -> Vec<u8> {
    // White, red, green and blue as x and y, in hundred-thousandths.
    const PRIMARIES: [u32; 8] = [
        31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
    ];
    let mut tags = chunk(*b"sRGB", &[0]);
    tags.extend(chunk(*b"gAMA", &45_455_u32.to_be_bytes()));
    let primaries: Vec<u8> = PRIMARIES
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    tags.extend(chunk(*b"cHRM", &primaries));
    tags
}

fn chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let length = u32::try_from(data.len()).unwrap_or(u32::MAX);
    let mut chunk = length.to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    let check = crc32(&chunk[4..]);
    chunk.extend(check.to_be_bytes());
    chunk
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// Check the size, depth and colour tag a file states, and return its length.
pub(super) fn check(path: &Path, (width, height): (u32, u32)) -> Result<u64, MediaError> {
    let wrong = |what: &str| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        MediaError::Backend(format!("{name} was not written correctly: {what}"))
    };
    let mut file = File::open(path).map_err(backend)?;
    let length = file.metadata().map_err(backend)?.len();
    let mut start = [0; HEADER_BYTES + 13];
    file.read_exact(&mut start)
        .map_err(|_| wrong("it is cut off"))?;
    let mut header = Vec::from(*b"IHDR");
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    // 16 bits a sample, red, green, blue and alpha.
    header.extend([16, 6]);
    if start[12..26] != header[..] {
        return Err(wrong("its size or format differs"));
    }
    if start[HEADER_BYTES..] != chunk(*b"sRGB", &[0])[..] {
        return Err(wrong("its colour tag is missing"));
    }
    let mut end = [0; 12];
    file.seek(std::io::SeekFrom::End(-12)).map_err(backend)?;
    file.read_exact(&mut end).map_err(backend)?;
    if end[..] != chunk(*b"IEND", &[])[..] {
        return Err(wrong("it is cut off"));
    }
    Ok(length)
}

/// The identity of the samples a file holds, as [`Encoded::samples`] gives it.
pub(super) fn decoded_samples(path: &Path) -> Result<u64, MediaError> {
    let file = BufReader::new(File::open(path).map_err(backend)?);
    let decoder = PngDecoder::new(file).map_err(backend)?;
    let (width, height) = decoder.dimensions();
    let mut samples = vec![0_u16; width as usize * height as usize * 4];
    if decoder.total_bytes() != samples.len() as u64 * 2 {
        return Err(MediaError::Backend(
            "a written frame has another format".to_owned(),
        ));
    }
    decoder
        .read_image(bytemuck::cast_slice_mut(&mut samples))
        .map_err(backend)?;
    Ok(identity(&samples))
}
