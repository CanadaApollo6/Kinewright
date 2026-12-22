use super::{Arc, BASE64, ContentBlock, Document, ReviewWindow, encode_png};
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use kinewright_core::{Analysis, RgbaImage};
use kinewright_media::{REVIEW_AUDIO_RATE, frame_to_samples};
use serde_json::{Value, json};

pub(super) fn proxy_width((w, h): (u32, u32), long_edge: u32) -> u32 {
    u32::try_from(u64::from(w) * u64::from(long_edge) / u64::from(w.max(h).max(1)))
        .unwrap_or(long_edge)
        .max(1)
}

pub(super) fn pictures(
    analysis: &dyn Analysis,
    document: &Arc<Document>,
    window: &ReviewWindow,
    label: &str,
    landmarks: &mut [Value],
    blocks: &mut Vec<ContentBlock>,
) -> Result<(u32, u32), String> {
    let single = window.frames.len() == 1;
    let width = proxy_width(document.resolution, if single { 640 } else { 384 });
    let samples = |at| frame_to_samples(at, REVIEW_AUDIO_RATE, document.fps);
    let start = samples(window.range.start);
    let mut resolution = None;
    for (&at, mark) in window.frames.iter().zip(landmarks) {
        let offset = samples(at) - start;
        mark["wav_sample"] = json!(offset);
        let frame = analysis
            .thumbnail_for_document(Arc::clone(document), at, width)
            .map_err(|error| error.to_string())?;
        resolution = Some((frame.width, frame.height));
        blocks.push(ContentBlock::text(format!(
            "{label}frame {} at WAV sample {offset}",
            at.0
        )));
        blocks.push(picture(frame, single)?);
    }
    blocks.push(ContentBlock::text(format!(
        "{label}stereo WAV, {REVIEW_AUDIO_RATE} Hz"
    )));
    resolution.ok_or_else(|| "motion review requires at least one frame".into())
}

fn picture(frame: RgbaImage, single: bool) -> Result<ContentBlock, String> {
    let (bytes, mime) = if single {
        (
            encode_png(&frame).map_err(|error| error.to_string())?,
            "image/png",
        )
    } else {
        let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels)
            .ok_or("invalid review thumbnail RGBA buffer")?;
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 85)
            .encode_image(&image)
            .map_err(|error| error.to_string())?;
        (bytes, "image/jpeg")
    };
    Ok(ContentBlock::image(BASE64.encode(bytes), mime))
}
