//! Have swscale only resample and unpack the source planes. Converting
//! through unsigned RGBA here would discard NCL undershoot and headroom.

use std::sync::Arc;

use ffmpeg_next as ffmpeg;
use kinewright_core::{ColorDescription, ColorMatrix, ColorRange, ColorSourceError, MediaError};

use super::{InputCounts, InputTransform, VideoRotation, decoder_format_name, integer_depth_value};
use crate::frame::{WorkingFrame, take_working_buffer};

fn depth(desc: &ColorDescription) -> Result<u8, MediaError> {
    integer_depth_value(&desc.bit_depth).ok_or_else(|| {
        MediaError::SourceColor(ColorSourceError::UnsupportedBitDepth(
            desc.bit_depth.clone(),
        ))
    })
}

pub(super) fn format_name(desc: &ColorDescription, alpha: bool) -> Result<String, MediaError> {
    let stem = match desc.matrix {
        ColorMatrix::Rgb | ColorMatrix::Identity => {
            if alpha {
                "gbrap"
            } else {
                "gbrp"
            }
        }
        ColorMatrix::Bt709 | ColorMatrix::Bt2020Ncl => {
            if alpha {
                "yuva444p"
            } else {
                "yuv444p"
            }
        }
        _ => {
            return Err(MediaError::SourceColor(
                ColorSourceError::UnsupportedMatrix(desc.matrix.clone()),
            ));
        }
    };
    Ok(match depth(desc)? {
        8 => stem.to_owned(),
        bits => format!("{stem}{bits}le"),
    })
}

struct Signal {
    offset: f32,
    span: f32,
    center: f32,
    chroma_span: f32,
    max: f32,
    ncl: Option<(f32, f32)>,
}

impl Signal {
    fn new(desc: &ColorDescription) -> Result<Self, MediaError> {
        let bits = depth(desc)?;
        let scale = f32::from(1_u16 << (bits - 8));
        let max = 256.0 * scale - 1.0;
        let (offset, span, chroma_span) = match desc.range {
            ColorRange::Full => (0.0, max, max),
            ColorRange::Limited => (16.0 * scale, 219.0 * scale, 224.0 * scale),
            ColorRange::Unknown => {
                return Err(MediaError::SourceColor(ColorSourceError::UnknownRange));
            }
        };
        let ncl = match desc.matrix {
            ColorMatrix::Rgb | ColorMatrix::Identity => None,
            ColorMatrix::Bt2020Ncl => Some((0.2627, 0.0593)),
            ColorMatrix::Bt709 => Some((0.2126, 0.0722)),
            _ => {
                return Err(MediaError::SourceColor(
                    ColorSourceError::UnsupportedMatrix(desc.matrix.clone()),
                ));
            }
        };
        Ok(Self {
            offset,
            span,
            center: 128.0 * scale,
            chroma_span,
            max,
            ncl,
        })
    }

    fn rgb(&self, [first, second, third]: [f32; 3]) -> [f32; 3] {
        let expand = |v| (v - self.offset) / self.span;
        let Some((kr, kb)) = self.ncl else {
            return [third, first, second].map(expand); // planar GBR
        };
        let y = expand(first);
        let cb = (second - self.center) / self.chroma_span;
        let cr = (third - self.center) / self.chroma_span;
        let dr = 2.0 * (1.0 - kr) * cr;
        let db = 2.0 * (1.0 - kb) * cb;
        [y + dr, y - (kr * dr + kb * db) / (1.0 - kr - kb), y + db]
    }
}

pub(super) fn working_frame(
    frame: &ffmpeg::frame::Video,
    (width, height): (u32, u32),
    rotation: VideoRotation,
    flip: bool,
    desc: &ColorDescription,
    transform: InputTransform,
    counts: &mut InputCounts,
) -> Result<WorkingFrame, MediaError> {
    let planes = frame.planes();
    let expected = format_name(desc, planes == 4)?;
    if !matches!(planes, 3 | 4)
        || decoder_format_name(frame.format()) != expected
        || (frame.width(), frame.height()) != (width, height)
    {
        return Err(MediaError::Backend(format!(
            "expected {width}x{height} {expected} from the source filter"
        )));
    }
    let signal = Signal::new(desc)?;
    let step = if depth(desc)? == 8 { 1 } else { 2 };
    let (w, h) = (width as usize, height as usize);
    let mut data = [(&[][..], 0); 4];
    for (i, plane) in data.iter_mut().enumerate().take(planes) {
        let stride = frame.stride(i);
        let bytes = frame.data(i);
        if stride < w * step || bytes.len() < stride.saturating_mul(h) {
            return Err(MediaError::Backend("invalid source plane stride".into()));
        }
        *plane = (bytes, stride);
    }
    let count = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| MediaError::Backend("managed source frame is too large".into()))?;
    let mut pixels = take_working_buffer(count);
    let (width, height) = rotation.display_dimensions(width, height);
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let ox = index % width as usize;
        let oy = index / width as usize;
        let (x, y) = match rotation {
            VideoRotation::None => (ox, oy),
            VideoRotation::Clockwise90 => (oy, h - 1 - ox),
            VideoRotation::HalfTurn => (w - 1 - ox, h - 1 - oy),
            VideoRotation::Clockwise270 => (w - 1 - oy, ox),
        };
        let x = if flip { w - 1 - x } else { x };
        let read = |plane: usize| {
            let (bytes, stride) = data[plane];
            let at = y * stride + x * step;
            if step == 1 {
                f32::from(bytes[at])
            } else {
                f32::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
            }
        };
        let rgb = signal.rgb([read(0), read(1), read(2)]);
        let alpha = if planes == 4 {
            read(3) / signal.max
        } else {
            1.0
        };
        *pixel = transform.pixel(rgb, alpha, counts)?;
    }
    Ok(WorkingFrame {
        width,
        height,
        pixels: Arc::new(pixels),
    })
}

#[cfg(test)]
pub(super) fn check_hdr_descriptor(desc: &ColorDescription, transform: InputTransform) {
    use kinewright_core::{ColorTransfer, reference};
    let bits = depth(desc).unwrap();
    let scale = 1_u16 << (bits - 8);
    let max = u16::MAX >> (16 - bits);
    let center = 128 * scale;
    let (black, span) = match desc.range {
        ColorRange::Full => (0, max),
        ColorRange::Limited => (16 * scale, 219 * scale),
        ColorRange::Unknown => unreachable!(),
    };
    let signal = Signal::new(desc).unwrap();
    // All 65,536 patterns, expressed at this source's native bit depth.
    // Native planar codes never pass through the legacy RGBA64 denominator.
    for pattern in 0..=u16::MAX {
        let code = pattern >> (16 - bits);
        let native = if desc.matrix == ColorMatrix::Rgb {
            [code; 3]
        } else {
            [code, center, center]
        };
        let rgb = signal.rgb(native.map(f32::from));
        let v = (f32::from(code) - f32::from(black)) / f32::from(span);
        assert_eq!(rgb.map(f32::to_bits), [v.to_bits(); 3]);
    }
    for code in [black, black + span / 2, black + span] {
        let v = (f64::from(code) - f64::from(black)) / f64::from(span);
        let nits = match desc.transfer {
            ColorTransfer::Smpte2084 => reference::pq_eotf(v).unwrap(),
            ColorTransfer::AribStdB67 => 1000. * reference::hlg_inverse_oetf(v).unwrap().powf(1.2),
            _ => unreachable!(),
        };
        let expected = reference::eetf_to_target(nits, 1000., 100.).unwrap().value / 100.;
        let v = (f32::from(code) - f32::from(black)) / f32::from(span);
        let pixel = transform
            .pixel([v; 3], 1., &mut InputCounts::default())
            .unwrap();
        assert!(
            pixel[..3]
                .iter()
                .all(|c| (c.to_f64() - expected).abs() <= 0.0005),
            "{desc:?} {pixel:?} {expected}"
        );
    }
}
