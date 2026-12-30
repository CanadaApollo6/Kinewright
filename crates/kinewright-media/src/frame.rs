//! Media-owned working-frame storage for the managed SDR renderer.

use std::{
    cell::RefCell,
    sync::{Arc, LazyLock},
};

use half::{f16, slice::HalfFloatSliceExt as _};
use kinewright_core::{
    ColorMatrix, ColorRange, ColorSourceProfileAssumption, Effect, FrameTexture, MediaError,
};

use crate::{
    color_pipeline::{
        ColorPipelineError, PrimaryCorrection, decode_srgb, decode_transfer, expand_native_range,
        rgba64_normalization_max,
    },
    conversion::PixelStage,
};

/// Scene-linear RGBA working pixels stored as IEEE-754 binary16 values.
///
/// Colour operations convert each value to f32 for arithmetic and only round
/// at this named storage boundary. The final public `FrameTexture` remains an
/// RGBA8 monitor image; this type never crosses that API boundary.
#[derive(Debug, Clone)]
pub(crate) struct WorkingFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Arc<Vec<f16>>,
}

/// The per-pixel error text; descriptor-determined, so the table path
/// raises it verbatim at the first pixel (X-1).
pub(crate) fn managed_pixel_error(
    stage: PixelStage,
    description: &kinewright_core::ColorDescription,
    assumption: Option<ColorSourceProfileAssumption>,
    error: &ColorPipelineError,
) -> MediaError {
    let stage = match stage {
        PixelStage::RangeExpansion => "RGB range expansion",
        PixelStage::ColourDecode => "colour decode",
    };
    MediaError::Backend(format!(
        "managed source {stage} failed (transfer={:?}, matrix={:?}, range={:?}, white_point={:?}, assumption={assumption:?}): {error}",
        description.transfer, description.matrix, description.range, description.white_point,
    ))
}

impl WorkingFrame {
    pub(crate) fn from_rgba64_le(
        width: u32,
        height: u32,
        bytes: &[u8],
        description: &kinewright_core::ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
    ) -> Result<Self, MediaError> {
        #[allow(clippy::cast_precision_loss)]
        let rgb_max = rgba64_normalization_max(description).map_err(|error| {
            MediaError::Backend(format!("managed source depth rejected: {error}"))
        })? as f32;
        let expected = pixel_count(width, height)
            .and_then(|count| count.checked_mul(8))
            .ok_or_else(|| MediaError::Backend("managed source frame is too large".to_owned()))?;
        if bytes.len() != expected {
            return Err(MediaError::Backend(format!(
                "managed RGBA64 source frame has {} bytes, expected {expected}",
                bytes.len()
            )));
        }

        let mut pixels = Vec::with_capacity(expected / 2);
        for rgba in bytes.as_chunks::<8>().0 {
            let red = f32::from(u16::from_le_bytes([rgba[0], rgba[1]])) / rgb_max;
            let green = f32::from(u16::from_le_bytes([rgba[2], rgba[3]])) / rgb_max;
            let blue = f32::from(u16::from_le_bytes([rgba[4], rgba[5]])) / rgb_max;
            let alpha = f32::from(u16::from_le_bytes([rgba[6], rgba[7]])) / 65_535.0;
            let coded_rgb =
                if matches!(description.matrix, ColorMatrix::Rgb | ColorMatrix::Identity)
                    && matches!(description.range, ColorRange::Limited)
                {
                    expand_native_range(
                        [red, green, blue],
                        &description.bit_depth,
                        &description.range,
                    )
                    .map_err(|error| {
                        managed_pixel_error(
                            PixelStage::RangeExpansion,
                            description,
                            assumption,
                            &error,
                        )
                    })?
                } else {
                    [red, green, blue]
                };
            // Channels decode in R, G, B order and the first failure is the
            // error, exactly as the former per-pixel `collect` reported it.
            for value in coded_rgb {
                let decoded = decode_transfer(&description.transfer, value).map_err(|error| {
                    managed_pixel_error(PixelStage::ColourDecode, description, assumption, &error)
                })?;
                pixels.push(f16::from_f32(decoded));
            }
            pixels.push(f16::from_f32(alpha));
        }
        Ok(Self {
            width,
            height,
            pixels: Arc::new(pixels),
        })
    }

    /// Convert a display-coded RGBA8 title or compatibility frame into the
    /// same linear working representation used by managed video sources.
    #[cfg(test)]
    pub(crate) fn from_display_frame(frame: &FrameTexture) -> Result<Self, MediaError> {
        Self::from_display_with_reference(frame, kinewright_core::WorkingReference::default())
    }

    /// Straight sRGB graphics enter working light before coverage. The only
    /// binary16 rounding happens after the project's insertion transform.
    pub(crate) fn from_display_with_reference(
        frame: &FrameTexture,
        reference: kinewright_core::WorkingReference,
    ) -> Result<Self, MediaError> {
        let domain = crate::color_pipeline::GradeDomain::new(reference)?;
        let expected = pixel_count(frame.width, frame.height)
            .and_then(|count| count.checked_mul(4))
            .ok_or_else(|| MediaError::Backend("display source frame is too large".to_owned()))?;
        if frame.rgba.len() != expected {
            return Err(MediaError::Backend(
                "display source frame has invalid RGBA dimensions".to_owned(),
            ));
        }
        let linear = LazyLock::force(&SRGB8_TO_LINEAR);
        let input = frame.rgba.as_chunks::<4>().0;
        let mut pixels = Vec::<[f16; 4]>::with_capacity(input.len());
        for run in input.chunk_by(|left, right| left == right) {
            let rgba = run[0];
            let rgb = [rgba[0], rgba[1], rgba[2]].map(|c| linear[usize::from(c)]);
            let [r, g, b] = domain.insert_graphic(rgb)?.map(f16::from_f32);
            let pixel = [r, g, b, f16::from_f32(f32::from(rgba[3]) / 255.0)];
            pixels.resize(pixels.len() + run.len(), pixel);
        }
        Ok(Self {
            width: frame.width,
            height: frame.height,
            pixels: Arc::new(pixels.into_flattened()),
        })
    }

    /// Apply every serialized CC1 node in vector order without an
    /// intermediate RGB clamp.
    #[allow(dead_code)]
    pub(crate) fn apply_primary_effects(&mut self, effects: &[Effect]) -> Result<(), MediaError> {
        let corrections = effects
            .iter()
            .filter(|effect| effect.name == "primary_correction")
            .map(PrimaryCorrection::from_effect)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                MediaError::Backend(format!("managed primary correction failed: {error}"))
            })?;
        if corrections.is_empty() {
            return Ok(());
        }
        let pixels = Arc::make_mut(&mut self.pixels);
        for rgba in pixels.as_chunks_mut::<4>().0 {
            let mut rgb = [rgba[0].to_f32(), rgba[1].to_f32(), rgba[2].to_f32()];
            for correction in &corrections {
                rgb = correction.apply_checked(rgb).map_err(|error| {
                    MediaError::Backend(format!("managed primary correction failed: {error}"))
                })?;
            }
            rgba[0] = f16::from_f32(rgb[0]);
            rgba[1] = f16::from_f32(rgb[1]);
            rgba[2] = f16::from_f32(rgb[2]);
        }
        Ok(())
    }

    /// MO4: this frame with `next` mixed in by `part` thousandths, in
    /// scene-linear light. A see-through pixel counts for as much as it covers.
    pub(crate) fn mixed(&self, next: &Self, part: u16) -> Result<Self, MediaError> {
        if (self.width, self.height) != (next.width, next.height)
            || self.pixels.len() != next.pixels.len()
        {
            return Err(MediaError::Backend(
                "two frames of one source have different sizes".to_owned(),
            ));
        }
        let amount = f32::from(part.min(1_000)) / 1_000.0;
        let mut pixels = take_working_buffer(self.pixels.len());
        let workers = crate::decode::conversion_worker_count(pixels.len() / 4);
        let band = pixels.len().div_ceil(4 * workers).max(1) * 4;
        let parts = (pixels.chunks_mut(band))
            .zip(self.pixels.chunks(band))
            .zip(next.pixels.chunks(band));
        if workers <= 1 {
            for ((mixed, from), to) in parts {
                mix_pixels(mixed, from, to, amount);
            }
        } else {
            std::thread::scope(|scope| {
                for ((mixed, from), to) in parts {
                    scope.spawn(move || mix_pixels(mixed, from, to, amount));
                }
            });
        }
        Ok(Self {
            width: self.width,
            height: self.height,
            pixels: Arc::new(pixels),
        })
    }

    pub(crate) fn upload_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len().saturating_mul(2));
        for value in self.pixels.iter() {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.pixels.len().saturating_mul(2)
    }
}

/// Mix one band of straight-alpha pixels, a block at a time.
fn mix_pixels(mixed: &mut [f16], from: &[f16], to: &[f16], amount: f32) {
    const BLOCK: usize = 1_024;
    let (mut a, mut b) = ([0.0_f32; BLOCK], [0.0_f32; BLOCK]);
    let blocks = (mixed.chunks_mut(BLOCK))
        .zip(from.chunks(BLOCK))
        .zip(to.chunks(BLOCK));
    for ((mixed, from), to) in blocks {
        let (a, b) = (&mut a[..from.len()], &mut b[..to.len()]);
        from.convert_to_f32_slice(a);
        to.convert_to_f32_slice(b);
        let pixels = (a.as_chunks_mut::<4>().0.iter_mut()).zip(b.as_chunks::<4>().0);
        for (a, b) in pixels {
            let alpha = a[3] + (b[3] - a[3]) * amount;
            // How much of the result's cover comes from the second frame. For
            // two solid pixels this is `amount` itself.
            let share = if a[3].to_bits() == b[3].to_bits() || alpha <= 0.0 {
                amount
            } else {
                b[3] * amount / alpha
            };
            for (a, b) in a.iter_mut().zip(b).take(3) {
                *a += (b - *a) * share;
            }
            a[3] = alpha;
        }
        mixed.convert_from_f32_slice(a);
    }
}

/// Minimum buffer length (`2 Mi` `f16` elements = 4 MiB) eligible for
/// thread-local recycling, avoiding `mmap`/`munmap` page-fault storms on HD/4K
/// working frames while leaving tiny test frames untouched.
const MIN_POOLED_WORKING_ELEMS: usize = 2 * 1024 * 1024;
const MAX_POOLED_WORKING_BUFFERS: usize = 2;

thread_local! {
    static WORKING_BUFFER_POOL: RefCell<Vec<Vec<f16>>> = const { RefCell::new(Vec::new()) };
}

static SRGB8_TO_LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    let mut table = [0.0; 256];
    for code in 0..=u8::MAX {
        table[usize::from(code)] = decode_srgb(f32::from(code) / 255.0);
    }
    table
});

static EMPTY_WORKING_PIXELS: LazyLock<Arc<Vec<f16>>> = LazyLock::new(|| Arc::new(Vec::new()));

pub(crate) fn take_working_buffer(len: usize) -> Vec<f16> {
    if len >= MIN_POOLED_WORKING_ELEMS
        && let Some(buf) = WORKING_BUFFER_POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            let idx = pool.iter().position(|candidate| candidate.len() == len)?;
            Some(pool.swap_remove(idx))
        })
    {
        return buf;
    }
    vec![f16::ZERO; len]
}

pub(crate) fn recycle_working_buffer(pixels: Arc<Vec<f16>>) {
    if pixels.len() < MIN_POOLED_WORKING_ELEMS {
        return;
    }
    let Ok(buf) = Arc::try_unwrap(pixels) else {
        return;
    };
    WORKING_BUFFER_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() >= MAX_POOLED_WORKING_BUFFERS {
            if let Some(mismatch) = pool
                .iter()
                .position(|candidate| candidate.len() != buf.len())
            {
                pool.swap_remove(mismatch);
            } else {
                return;
            }
        }
        pool.push(buf);
    });
}

pub(crate) fn clear_working_buffer_pool() {
    WORKING_BUFFER_POOL.with(|pool| pool.borrow_mut().clear());
}

impl WorkingFrame {
    pub(crate) fn recycle(self) {
        recycle_working_buffer(self.pixels);
    }

    pub(crate) fn recycle_in_place(&mut self) {
        let pixels = std::mem::replace(&mut self.pixels, Arc::clone(&EMPTY_WORKING_PIXELS));
        recycle_working_buffer(pixels);
    }
}

pub(crate) trait CachedFrame: Clone {
    fn byte_len(&self) -> usize;

    /// Identify the shared pixel allocation behind this frame.
    ///
    /// A decoder that holds one decoded picture across several grid frames
    /// inserts `Arc` clones of the same buffer. Those clones cost one
    /// allocation, not one per grid frame, so cache byte accounting must
    /// count each distinct buffer once. Every live clone keeps its
    /// allocation alive, so the address is a stable identity for as long as
    /// the cache holds it.
    fn shared_buffer_id(&self) -> usize;

    fn recycle(self) {}
}

impl CachedFrame for FrameTexture {
    fn byte_len(&self) -> usize {
        self.rgba.len()
    }

    fn shared_buffer_id(&self) -> usize {
        Arc::as_ptr(&self.rgba) as usize
    }
}

impl CachedFrame for WorkingFrame {
    fn byte_len(&self) -> usize {
        self.byte_len()
    }

    fn shared_buffer_id(&self) -> usize {
        Arc::as_ptr(&self.pixels) as usize
    }

    fn recycle(self) {
        WorkingFrame::recycle(self);
    }
}

fn pixel_count(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color_pipeline::decode_bt709;
    use kinewright_core::{
        ColorBitDepth, ColorDescription, ColorMatrix, ColorPrimaries, ColorProvenance, ColorRange,
        ColorTransfer, ColorWhitePoint, WorkingReference, WorkingSpace,
    };

    fn rec709(depth: ColorBitDepth, range: ColorRange) -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range,
            white_point: ColorWhitePoint::D65,
            bit_depth: depth,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::UserOverride,
        }
    }

    fn rec709_rgb(depth: ColorBitDepth, range: ColorRange) -> ColorDescription {
        let mut description = rec709(depth, range);
        description.matrix = ColorMatrix::Rgb;
        description
    }

    fn srgb(depth: ColorBitDepth) -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Srgb,
            transfer: ColorTransfer::Srgb,
            matrix: ColorMatrix::Identity,
            range: ColorRange::Full,
            white_point: ColorWhitePoint::D65,
            bit_depth: depth,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::UserOverride,
        }
    }

    fn rgba64_bytes(rgb: &[[u16; 3]], alpha: &[u16]) -> Vec<u8> {
        assert_eq!(rgb.len(), alpha.len());
        let mut bytes = Vec::with_capacity(rgb.len() * 8);
        for (channels, alpha) in rgb.iter().zip(alpha) {
            for channel in channels {
                bytes.extend_from_slice(&channel.to_le_bytes());
            }
            bytes.extend_from_slice(&alpha.to_le_bytes());
        }
        bytes
    }

    fn assert_close(actual: f32, expected: f32, tolerance: f32) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "actual {actual} expected {expected} (tol {tolerance})"
        );
    }

    #[test]
    fn upload_bytes_are_tightly_packed_little_endian_half_floats() {
        let frame = WorkingFrame {
            width: 2,
            height: 1,
            pixels: Arc::new(vec![
                f16::from_f32(1.5),
                f16::from_f32(-0.25),
                f16::from_f32(0.0),
                f16::from_f32(1.0),
                f16::from_f32(2.0),
                f16::from_f32(0.5),
                f16::from_f32(0.25),
                f16::from_f32(1.0),
            ]),
        };
        let bytes = frame.upload_bytes();
        assert_eq!(bytes.len(), frame.byte_len());
        assert_eq!(bytes.len(), 16);
        let expected = frame
            .pixels
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(bytes, expected);
    }

    #[allow(clippy::cast_precision_loss)]
    #[test]
    fn full_8_bit_rgba64_ramp_uses_the_left_shifted_endpoint() {
        let rgb = (0_u16..=u16::from(u8::MAX))
            .map(|code| {
                let promoted = code << 8;
                [promoted; 3]
            })
            .collect::<Vec<_>>();
        let alpha = vec![u16::MAX; rgb.len()];
        let frame = WorkingFrame::from_rgba64_le(
            u32::try_from(rgb.len()).expect("ramp width"),
            1,
            &rgba64_bytes(&rgb, &alpha),
            &rec709(ColorBitDepth::Eight, ColorRange::Full),
            None,
        )
        .expect("8-bit full RGBA64 ramp");

        let mut previous = f32::NEG_INFINITY;
        for (code, rgba) in frame.pixels.as_chunks::<4>().0.iter().enumerate() {
            let expected = decode_bt709(code as f32 / f32::from(u8::MAX));
            assert_close(rgba[0].to_f32(), expected, 1.0e-3);
            assert_close(rgba[1].to_f32(), expected, 1.0e-3);
            assert_close(rgba[2].to_f32(), expected, 1.0e-3);
            assert!(rgba[0].to_f32() >= previous);
            assert_close(rgba[3].to_f32(), 1.0, 0.0);
            previous = rgba[0].to_f32();
        }
        assert_close(frame.pixels[0].to_f32(), 0.0, 0.0);
        assert_close(frame.pixels[frame.pixels.len() - 4].to_f32(), 1.0, 0.0);
    }

    #[test]
    fn full_10_bit_and_limited_10_bit_endpoints_use_their_effective_scales() {
        let full_10_rgb = [[0, 0, 0], [65_472, 65_472, 65_472]];
        let full_10 = WorkingFrame::from_rgba64_le(
            2,
            1,
            &rgba64_bytes(&full_10_rgb, &[0, u16::MAX]),
            &rec709(ColorBitDepth::Ten, ColorRange::Full),
            None,
        )
        .expect("10-bit full RGBA64 endpoints");
        assert_close(full_10.pixels[3].to_f32(), 0.0, 0.0);
        assert_close(full_10.pixels[4].to_f32(), 1.0, 1.0e-3);
        assert_close(full_10.pixels[7].to_f32(), 1.0, 0.0);

        let limited_10 = WorkingFrame::from_rgba64_le(
            3,
            1,
            &rgba64_bytes(
                &[
                    [0, 0, 0],
                    [33_387, 33_387, 33_387],
                    [65_283, 65_283, 65_283],
                ],
                &[0, u16::MAX, u16::MAX],
            ),
            &rec709(ColorBitDepth::Ten, ColorRange::Limited),
            None,
        )
        .expect("10-bit limited RGBA64 endpoints");
        assert_close(limited_10.pixels[3].to_f32(), 0.0, 0.0);
        assert_close(
            limited_10.pixels[4].to_f32(),
            decode_bt709(33_387.0 / 65_280.0),
            1.0e-3,
        );
        assert_close(
            limited_10.pixels[8].to_f32(),
            decode_bt709(65_283.0 / 65_280.0),
            1.0e-3,
        );
        assert_close(limited_10.pixels[11].to_f32(), 1.0, 0.0);
    }

    #[test]
    fn rec709_rgb_limited_range_is_expanded_after_swscale_rgb_packing() {
        let rgb8 = WorkingFrame::from_rgba64_le(
            3,
            1,
            &rgba64_bytes(
                &[
                    [4_094, 4_094, 4_094],
                    [32_767, 32_767, 32_767],
                    [60_159, 60_159, 60_159],
                ],
                &[u16::MAX; 3],
            ),
            &rec709_rgb(ColorBitDepth::Eight, ColorRange::Limited),
            None,
        )
        .expect("8-bit limited Rec.709 RGB");
        assert_close(rgb8.pixels[0].to_f32(), 0.0, 2.0e-3);
        assert_close(
            rgb8.pixels[4].to_f32(),
            decode_bt709((128.0 - 16.0) / 219.0),
            2.0e-3,
        );
        assert_close(rgb8.pixels[8].to_f32(), 1.0, 2.0e-3);

        let rgb10 = WorkingFrame::from_rgba64_le(
            3,
            1,
            &rgba64_bytes(
                &[
                    [4_100, 4_100, 4_100],
                    [32_800, 32_800, 32_800],
                    [60_218, 60_218, 60_218],
                ],
                &[u16::MAX; 3],
            ),
            &rec709_rgb(ColorBitDepth::Ten, ColorRange::Limited),
            None,
        )
        .expect("10-bit limited Rec.709 RGB");
        assert_close(rgb10.pixels[0].to_f32(), 0.0, 2.0e-3);
        assert_close(
            rgb10.pixels[4].to_f32(),
            decode_bt709((512.0 - 64.0) / 876.0),
            2.0e-3,
        );
        assert_close(rgb10.pixels[8].to_f32(), 1.0, 2.0e-3);
    }

    #[test]
    fn rec709_rgb_full_10_bit_uses_true_16_bit_rgba64_scale() {
        let frame = WorkingFrame::from_rgba64_le(
            2,
            1,
            &rgba64_bytes(&[[0, 0, 0], [u16::MAX, u16::MAX, u16::MAX]], &[u16::MAX; 2]),
            &rec709_rgb(ColorBitDepth::Ten, ColorRange::Full),
            None,
        )
        .expect("10-bit full Rec.709 RGB");
        assert_close(frame.pixels[0].to_f32(), 0.0, 0.0);
        assert_close(frame.pixels[4].to_f32(), 1.0, 1.0e-3);
    }

    #[test]
    fn srgb_rgb_8_and_10_bit_endpoints_and_alpha_are_preserved() {
        let rgb8 = WorkingFrame::from_rgba64_le(
            2,
            1,
            &rgba64_bytes(&[[0, 0, 0], [65_283, 65_283, 65_283]], &[0, u16::MAX]),
            &srgb(ColorBitDepth::Eight),
            None,
        )
        .expect("8-bit sRGB RGBA64 endpoints");
        assert_close(rgb8.pixels[3].to_f32(), 0.0, 0.0);
        assert_close(
            rgb8.pixels[4].to_f32(),
            decode_srgb(65_283.0 / 65_280.0),
            1.0e-3,
        );
        assert_close(rgb8.pixels[7].to_f32(), 1.0, 0.0);

        let rgb10 = WorkingFrame::from_rgba64_le(
            2,
            1,
            &rgba64_bytes(
                &[[0, 0, 0], [u16::MAX, u16::MAX, u16::MAX]],
                &[u16::MAX, u16::MAX],
            ),
            &srgb(ColorBitDepth::Ten),
            None,
        )
        .expect("10-bit sRGB RGBA64 endpoints");
        assert_close(rgb10.pixels[0].to_f32(), 0.0, 0.0);
        assert_close(rgb10.pixels[4].to_f32(), 1.0, 1.0e-3);
        assert_close(rgb10.pixels[3].to_f32(), 1.0, 0.0);
        assert_close(rgb10.pixels[7].to_f32(), 1.0, 0.0);
    }

    /// The pre-S1a per-pixel path, kept verbatim as the bit-identity witness.
    fn collect_reference(bytes: &[u8], description: &ColorDescription) -> Result<Vec<u16>, String> {
        #[allow(clippy::cast_precision_loss)]
        let rgb_max = rgba64_normalization_max(description).map_err(|e| e.to_string())? as f32;
        let mut pixels = Vec::new();
        for rgba in bytes.as_chunks::<8>().0 {
            let channel = |index: usize| {
                f32::from(u16::from_le_bytes([rgba[index], rgba[index + 1]])) / rgb_max
            };
            let rgb = [channel(0), channel(2), channel(4)];
            let coded = if matches!(description.matrix, ColorMatrix::Rgb | ColorMatrix::Identity)
                && matches!(description.range, ColorRange::Limited)
            {
                expand_native_range(rgb, &description.bit_depth, &description.range)
                    .map_err(|e| e.to_string())?
            } else {
                rgb
            };
            let decoded = coded
                .map(|value| decode_transfer(&description.transfer, value))
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            pixels.extend(decoded.into_iter().map(|v| f16::from_f32(v).to_bits()));
            let alpha = f32::from(u16::from_le_bytes([rgba[6], rgba[7]])) / 65_535.0;
            pixels.push(f16::from_f32(alpha).to_bits());
        }
        Ok(pixels)
    }

    #[test]
    fn rgba64_decode_matches_the_collect_reference_bit_for_bit() {
        let rgb = (0..=u16::MAX)
            .map(|code| [code, code ^ 0x5A5A, u16::MAX - code])
            .collect::<Vec<_>>();
        let alpha = (0..=u16::MAX).collect::<Vec<_>>();
        let bytes = rgba64_bytes(&rgb, &alpha);
        let mut descriptions = Vec::new();
        for depth in [
            ColorBitDepth::Eight,
            ColorBitDepth::Ten,
            ColorBitDepth::Sixteen,
        ] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                descriptions.push(rec709(depth.clone(), range.clone()));
                descriptions.push(rec709_rgb(depth.clone(), range));
            }
            descriptions.push(srgb(depth));
        }
        for description in &descriptions {
            let frame = WorkingFrame::from_rgba64_le(256, 256, &bytes, description, None)
                .expect("accepted description decodes");
            let actual = frame.pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert_eq!(
                Ok(actual),
                collect_reference(&bytes, description),
                "{description:?}"
            );
        }
        for transfer in [ColorTransfer::Unknown, ColorTransfer::Smpte2084] {
            let mut description = rec709(ColorBitDepth::Eight, ColorRange::Full);
            description.transfer = transfer;
            let error = WorkingFrame::from_rgba64_le(256, 256, &bytes, &description, None)
                .expect_err("unsupported transfer is rejected")
                .to_string();
            let reference = collect_reference(&bytes, &description).expect_err("reference");
            assert!(
                error.contains("managed source colour decode failed"),
                "{error}"
            );
            assert!(error.ends_with(&reference), "{error} / {reference}");
        }
    }

    #[test]
    fn rgba64_frame_rejects_non_integer_source_depth() {
        let description = srgb(ColorBitDepth::Float16);
        let error = WorkingFrame::from_rgba64_le(
            1,
            1,
            &rgba64_bytes(&[[0, 0, 0]], &[u16::MAX]),
            &description,
            None,
        )
        .expect_err("float source depth must be rejected");
        assert!(
            error
                .to_string()
                .contains("unsupported source colour bit depth")
        );
    }

    #[test]
    fn repeated_graphic_pixels_match_scalar_conversion_bit_for_bit() {
        let mut input = vec![[0, 0, 0, 0]; 2_048];
        input.extend([[12, 34, 56, 0], [12, 34, 56, 0], [12, 34, 56, 128]]);
        input.extend((0..=u8::MAX).map(|c| [c, 255 - c, c, c]));
        input.extend([[255, 255, 255, 255]; 2]);
        let frame = FrameTexture {
            width: u32::try_from(input.len()).unwrap(),
            height: 1,
            rgba: Arc::new(input.into_flattened()),
        };
        for space in [WorkingSpace::Sdr709, WorkingSpace::Hdr2020] {
            let reference = WorkingReference {
                space,
                ..WorkingReference::default()
            };
            let converted = WorkingFrame::from_display_with_reference(&frame, reference).unwrap();
            let domain = crate::color_pipeline::GradeDomain::new(reference).unwrap();
            assert_eq!(converted.pixels.len(), frame.rgba.len());
            for (rgba, actual) in frame
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(converted.pixels.as_chunks::<4>().0)
            {
                let rgb = [rgba[0], rgba[1], rgba[2]].map(|c| decode_srgb(f32::from(c) / 255.0));
                let [r, g, b] = domain.insert_graphic(rgb).unwrap();
                let expected = [r, g, b, f32::from(rgba[3]) / 255.0];
                assert_eq!(
                    actual.map(f16::to_bits),
                    expected.map(|x| f16::from_f32(x).to_bits())
                );
            }
        }
    }
}
