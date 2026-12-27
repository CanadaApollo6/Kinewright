//! CC8 output from a finished, black-ground linear Rec.2020 composite.

use half::f16;
use kinewright_core::{
    BT2020_TO_BT709, Cc8KernelError, ColorFailureKind, ColorManagement, CompressDest, DeliveryLane,
    FrameTexture, GamutOutput, IntentId, IntentParams, LinearRgbaImage, MediaError, OpError,
    WorkingSpace, apply_matrix, eetf_to_target, gamut_compress, hlg_gamma, hlg_output, s_white,
    scene_to_display,
};

use crate::{DeliveryFrame, color_pipeline::DELIVERY_INTERMEDIATE_WHITE};

/// Full raster, excluding row padding. Light uses the fitted display RGB in
/// nits before signal encoding. Each flag counts affected pixels once.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct FrameLight {
    pub(crate) pixels: u64,
    pub(crate) max_rgb_nits: f64,
    pub(crate) mean_max_rgb_nits: f64,
    pub(crate) mean_luminance_nits: f64,
    pub(crate) eetf_clipped_pixels: u64,
    pub(crate) gamut_compressed_pixels: u64,
    pub(crate) y_clamped_pixels: u64,
}

struct Transform {
    scene_white: f32,
    project_peak: f32,
    project_gamma: f32,
    target_peak: f32,
    tone: Tone,
    encoding: Encoding,
}

enum Tone {
    Eetf(f32),
    HardClip,
}

enum Encoding {
    Monitor { clip_gamut: bool },
    Sdr,
    Hlg { gamma: f32 },
}

struct Pixel {
    signal: [f32; 3],
    fit: GamutOutput<f32>,
    clipped: bool,
}

fn invalid(
    field: &'static str,
    observed: String,
    allowed: &'static str,
    reason: ColorFailureKind,
) -> MediaError {
    MediaError::ColorContextInvalid {
        field,
        observed,
        allowed,
        reason,
        location: None,
    }
}

fn settings(error: OpError) -> MediaError {
    match error {
        OpError::InvalidColorManagement {
            field,
            observed,
            allowed,
            ..
        } => invalid(field, observed, allowed, ColorFailureKind::Settings),
        _ => invalid(
            "output",
            error.to_string(),
            "a valid output target",
            ColorFailureKind::Settings,
        ),
    }
}

fn kernel(error: Cc8KernelError) -> MediaError {
    invalid(
        "output_sample",
        error.to_string(),
        "finite display light in the output domain",
        ColorFailureKind::NonFiniteSample,
    )
}

fn validate_image(image: &LinearRgbaImage) -> Result<(), MediaError> {
    let size = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(4));
    if image.pixels.is_empty() || size != Some(image.pixels.len()) {
        return Err(invalid(
            "working_image",
            format!(
                "{}x{}, {} samples",
                image.width,
                image.height,
                image.pixels.len()
            ),
            "a nonempty full RGBA raster",
            ColorFailureKind::Unavailable,
        ));
    }
    // Preflight the whole readback before the first write to a caller's buffer.
    for (index, &[r, g, b, a]) in image.pixels.as_chunks::<4>().0.iter().enumerate() {
        if ![r, g, b].iter().all(|c| c.abs() <= f16::MAX.to_f32()) || !(0.0..=1.0).contains(&a) {
            return Err(invalid(
                "working_sample",
                format!("pixel {index} {:?}", [r, g, b, a]),
                "finite binary16-range RGB and alpha in [0, 1]",
                ColorFailureKind::NonFiniteSample,
            ));
        }
    }
    Ok(())
}

/// Fit display-linear Rec.2020 nits to a Rec.709 display after tone mapping.
pub(crate) fn fit_rec709(
    rgb: [f32; 3],
    target_peak: f32,
) -> Result<GamutOutput<f32>, Cc8KernelError> {
    // Both spaces share D65. Rounded matrix coefficients can otherwise push
    // exact neutral white just outside the cube and count a false warning.
    let [v, g, b] = rgb;
    if v.to_bits() == g.to_bits() && v.to_bits() == b.to_bits() && (0.0..=target_peak).contains(&v)
    {
        return Ok(GamutOutput {
            value: rgb,
            compressed: false,
            y_clamped: false,
        });
    }
    gamut_compress(
        apply_matrix(BT2020_TO_BT709, rgb)?,
        CompressDest::Sdr { target_peak },
    )
}

impl Transform {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Core bounds resolved luminance to 10000 nits"
    )]
    fn new(management: &ColorManagement, lane: DeliveryLane) -> Result<Self, MediaError> {
        let reference = management.working_reference;
        if reference.space != WorkingSpace::Hdr2020 {
            return Err(invalid(
                "working_space",
                format!("{:?}", reference.space),
                "HDR Rec.2020",
                ColorFailureKind::Settings,
            ));
        }
        let target = management.resolve_output(lane).map_err(settings)?;
        let project_peak = reference.peak_nits as f32;
        let project_gamma = reference.gamma().map_err(settings)?;
        let scene_white = s_white(
            reference.reference_white_nits as f32,
            project_peak,
            project_gamma,
        )
        .map_err(kernel)?;
        let target_peak = target
            .target_peak_nits
            .expect("Core resolves the target peak") as f32;
        let tone = match target.tone_intent.params {
            IntentParams::Eetf {
                source_ceiling_nits: Some(ceiling),
            } => Tone::Eetf(ceiling as f32),
            IntentParams::Empty if target.tone_intent.id == IntentId::HardClipInspect => {
                Tone::HardClip
            }
            _ => unreachable!("Core resolves and validates the tone intent"),
        };
        let encoding = match lane {
            DeliveryLane::PreviewSdr => Encoding::Monitor {
                clip_gamut: target.gamut_intent.id == IntentId::HardClipInspect,
            },
            DeliveryLane::SdrFromHdr => Encoding::Sdr,
            DeliveryLane::YoutubeHlg => Encoding::Hlg {
                gamma: hlg_gamma(target_peak).map_err(kernel)?,
            },
        };
        Ok(Self {
            scene_white,
            project_peak,
            project_gamma,
            target_peak,
            tone,
            encoding,
        })
    }

    fn delivery(
        image: &LinearRgbaImage,
        management: &ColorManagement,
        lane: DeliveryLane,
    ) -> Result<Self, MediaError> {
        if lane == DeliveryLane::PreviewSdr {
            return Err(invalid(
                "lane",
                format!("{lane:?}"),
                "a delivery lane",
                ColorFailureKind::Settings,
            ));
        }
        let transform = Self::new(management, lane)?;
        validate_image(image)?;
        Ok(transform)
    }

    fn pixel(&self, &[r, g, b, _]: &[f32; 4]) -> Result<Pixel, Cc8KernelError> {
        let scene = [r, g, b].map(|w| w * self.scene_white);
        let mut rgb = scene_to_display(scene, self.project_peak, self.project_gamma)?;
        let mut clipped = false;
        for c in &mut rgb {
            match self.tone {
                Tone::Eetf(ceiling) => {
                    let tone = eetf_to_target(*c, ceiling, self.target_peak)?;
                    *c = tone.value;
                    clipped |= tone.clipped;
                }
                Tone::HardClip => *c = c.clamp(0., self.target_peak),
            }
        }
        if let Encoding::Hlg { gamma } = self.encoding {
            let out = hlg_output(rgb, self.target_peak, gamma)?;
            return Ok(Pixel {
                signal: out.signal,
                fit: out.fit,
                clipped,
            });
        }

        let fit = if matches!(self.encoding, Encoding::Monitor { clip_gamut: true }) {
            let rgb = apply_matrix(BT2020_TO_BT709, rgb)?;
            GamutOutput {
                value: rgb.map(|c| c.clamp(0., self.target_peak)),
                compressed: false,
                y_clamped: false,
            }
        } else {
            fit_rec709(rgb, self.target_peak)?
        };
        let signal = fit.value.map(|nits| {
            // Affine fit can leave float residue at a face of the cube.
            let light = (nits / self.target_peak).clamp(0., 1.);
            if matches!(self.encoding, Encoding::Monitor { .. }) {
                if light <= 0.003_130_8 {
                    12.92 * light
                } else {
                    1.055 * light.powf(1. / 2.4) - 0.055
                }
            } else {
                // Invert the reference BT.1886 display EOTF (CC8 §4, Lb = 0).
                light.powf(1. / 2.4)
            }
        });
        Ok(Pixel {
            signal,
            fit,
            clipped,
        })
    }
}

/// The source and the encoded picture must use the same Y′ scale in review.
pub(crate) struct ReviewLuma {
    transform: Transform,
    weights: [f32; 3],
}

impl ReviewLuma {
    pub(crate) fn new(
        management: &ColorManagement,
        lane: DeliveryLane,
    ) -> Result<Self, MediaError> {
        let weights = match lane {
            DeliveryLane::SdrFromHdr => [0.2126, 0.7152, 0.0722],
            DeliveryLane::YoutubeHlg => [0.2627, 0.6780, 0.0593],
            DeliveryLane::PreviewSdr => {
                return Err(invalid(
                    "lane",
                    format!("{lane:?}"),
                    "a delivery lane",
                    ColorFailureKind::Settings,
                ));
            }
        };
        Ok(Self {
            transform: Transform::new(management, lane)?,
            weights,
        })
    }

    pub(crate) fn at(&self, pixel: [half::f16; 4]) -> Result<f32, MediaError> {
        let [r, g, b, alpha] = pixel.map(f16::to_f32);
        if !(0.0..=1.0).contains(&alpha) {
            return Err(invalid(
                "working_sample",
                format!("alpha {alpha}"),
                "finite alpha in [0, 1]",
                ColorFailureKind::NonFiniteSample,
            ));
        }
        // The decoder gives us straight colour. Match the opaque canvas's
        // half-float store over black before applying the delivery transform.
        let mut stored = [r, g, b, 1.0];
        if alpha < 1.0 {
            for value in &mut stored[..3] {
                *value = f16::from_f32(*value * alpha).to_f32();
            }
        }
        let [r, g, b] = self.transform.pixel(&stored).map_err(kernel)?.signal;
        let [yr, yg, yb] = self.weights;
        Ok((yr * r + yg * g + yb * b).clamp(0., 1.))
    }
}

/// PNG stores straight sRGB. Return linear Rec.709 with coverage applied so
/// the sequence writer can unpremultiply and encode exactly once. A glow can
/// carry light without coverage, so fit that image as seen over black.
pub(crate) fn map_transparent_layer(
    image: &mut LinearRgbaImage,
    has_glow: bool,
    management: &ColorManagement,
) -> Result<(), MediaError> {
    let transform = Transform::delivery(image, management, DeliveryLane::SdrFromHdr)?;
    for pixel in image.pixels.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *pixel;
        let coverage = if has_glow { 1.0 } else { a };
        if coverage == 0.0 {
            pixel[..3].fill(0.0);
            continue;
        }
        let straight = [r / coverage, g / coverage, b / coverage, 1.0];
        let fit = transform.pixel(&straight).map_err(kernel)?.fit;
        let linear = fit
            .value
            .map(|nits| (nits / transform.target_peak).clamp(0.0, 1.0) * coverage);
        pixel[..3].copy_from_slice(&linear);
    }
    Ok(())
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounded sRGB signal"
)]
pub(crate) fn render_monitor(
    image: &LinearRgbaImage,
    management: &ColorManagement,
) -> Result<FrameTexture, MediaError> {
    let transform = Transform::new(management, DeliveryLane::PreviewSdr)?;
    validate_image(image)?;
    let mut rgba = Vec::with_capacity(image.pixels.len());
    for pixel in image.pixels.as_chunks::<4>().0 {
        let [r, g, b] = transform
            .pixel(pixel)
            .map_err(kernel)?
            .signal
            .map(|s| (s * 255.).round() as u8);
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    Ok(FrameTexture {
        width: image.width,
        height: image.height,
        rgba: rgba.into(),
    })
}

pub(crate) fn render_delivery(
    image: &LinearRgbaImage,
    management: &ColorManagement,
    lane: DeliveryLane,
) -> Result<(DeliveryFrame, FrameLight), MediaError> {
    let transform = Transform::delivery(image, management, lane)?;
    let mut rgba64le = vec![0; image.pixels.len() * 2];
    let light = write_delivery(image, &transform, &mut rgba64le, image.width as usize * 8)?;
    Ok((
        DeliveryFrame {
            width: image.width,
            height: image.height,
            rgba64le,
        },
        light,
    ))
}

pub(crate) fn render_delivery_into(
    image: &LinearRgbaImage,
    management: &ColorManagement,
    lane: DeliveryLane,
    dst: &mut [u8],
    dst_stride: usize,
) -> Result<FrameLight, MediaError> {
    let transform = Transform::delivery(image, management, lane)?;
    write_delivery(image, &transform, dst, dst_stride)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounded delivery signal"
)]
fn write_delivery(
    image: &LinearRgbaImage,
    transform: &Transform,
    dst: &mut [u8],
    dst_stride: usize,
) -> Result<FrameLight, MediaError> {
    let luma = if matches!(transform.encoding, Encoding::Hlg { .. }) {
        [0.2627, 0.6780, 0.0593]
    } else {
        [0.2126, 0.7152, 0.0722]
    };
    let width = image.width as usize;
    let row_bytes = width * 8;
    let required = (image.height as usize - 1)
        .checked_mul(dst_stride)
        .and_then(|n| n.checked_add(row_bytes));
    if dst_stride < row_bytes || required.is_none_or(|n| n > dst.len()) {
        return Err(invalid(
            "delivery_buffer",
            format!("{} bytes, stride {dst_stride}", dst.len()),
            "room for each RGBA64LE row",
            ColorFailureKind::Unavailable,
        ));
    }
    let mut light = FrameLight::default();
    let mut sum_max = 0.;
    let mut sum_y = 0.;
    for (row, out) in image
        .pixels
        .chunks_exact(width * 4)
        .zip(dst.chunks_mut(dst_stride))
    {
        for (rgba, bytes) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out[..row_bytes].as_chunks_mut::<8>().0)
        {
            let pixel = transform.pixel(rgba).map_err(kernel)?;
            let [r, g, b] = pixel.fit.value.map(f64::from);
            let max = r.max(g).max(b);
            sum_max += max;
            sum_y += luma[0] * r + luma[1] * g + luma[2] * b;
            light.max_rgb_nits = light.max_rgb_nits.max(max);
            light.eetf_clipped_pixels += u64::from(pixel.clipped);
            light.gamut_compressed_pixels += u64::from(pixel.fit.compressed);
            light.y_clamped_pixels += u64::from(pixel.fit.y_clamped);
            let [r, g, b] = pixel
                .signal
                .map(|s| (s * f32::from(DELIVERY_INTERMEDIATE_WHITE)).round() as u16);
            let codes = [r, g, b, DELIVERY_INTERMEDIATE_WHITE];
            for (component, code) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(codes) {
                *component = code.to_le_bytes();
            }
        }
    }
    let count = f64::from(image.width) * f64::from(image.height);
    light.pixels = u64::from(image.width) * u64::from(image.height);
    light.mean_max_rgb_nits = sum_max / count;
    light.mean_luminance_nits = sum_y / count;
    Ok(light)
}

#[cfg(test)]
mod tests;
