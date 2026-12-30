use std::{collections::BTreeSet, path::Path, sync::Arc};

use ffmpeg_next as ffmpeg;
use kinewright_core::{
    AssetId, ColorBitDepth, ColorDescription, ColorMatrix, ColorPrimaries, ColorProvenance,
    ColorRange, ColorSourceError, ColorSourceProfileAssumption, ColorTransfer, ColorWhitePoint,
    FrameTexture, MediaAsset, MediaError, MediaKind, ProbeEvent, ProbeObserver, Rational,
    RgbaImage, TimeCode,
};

use crate::{
    cache::FrameCache,
    conversion::{Conversion, TransferTable, alpha_table, select_conversion},
    frame::{CachedFrame, WorkingFrame, managed_pixel_error},
    sched::KeptFrames,
    sha256::source_fingerprint_observed,
};

pub(crate) mod hdr_metadata;
mod input;
#[cfg(test)]
mod input_tests;
mod signal;
#[cfg(feature = "blood-smear")]
mod smear;
pub(crate) use input::{InputCounts, InputTransform, ResolvedInput};

const AV_TIME_BASE: i64 = 1_000_000;
const COLOR_COVERAGE_PER_FIELD_BASIS_POINTS: u16 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoRotation {
    None,
    Clockwise90,
    HalfTurn,
    Clockwise270,
}

impl VideoRotation {
    pub(crate) fn display_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Clockwise90 | Self::Clockwise270 => (height, width),
            Self::None | Self::HalfTurn => (width, height),
        }
    }

    fn encoded_dimensions(self, display_width: u32, display_height: u32) -> (u32, u32) {
        match self {
            Self::Clockwise90 | Self::Clockwise270 => (display_height, display_width),
            Self::None | Self::HalfTurn => (display_width, display_height),
        }
    }
}

pub(crate) fn probe_path(path: &Path, id: AssetId) -> Result<MediaAsset, MediaError> {
    probe_path_observed(path, id, &())
}

#[allow(clippy::too_many_lines)]
pub(crate) fn probe_path_observed(
    path: &Path,
    id: AssetId,
    observer: &dyn ProbeObserver,
) -> Result<MediaAsset, MediaError> {
    let source_fingerprint = source_fingerprint_observed(path, observer)?;
    if !observer.observe(ProbeEvent::MetadataStarted) {
        return Err(MediaError::Cancelled);
    }
    let probe_io = ProbeIo::new(path, observer);
    let input = probe_io.open(path)?;
    let video = crate::codec_policy::best_stream(&input, ffmpeg::media::Type::Video);
    let audio = crate::codec_policy::best_stream(&input, ffmpeg::media::Type::Audio);

    if let Some(stream) = &video {
        ensure_decoder(stream, "video", path)?;
    }
    if let Some(stream) = &audio {
        ensure_decoder(stream, "audio", path)?;
    }

    let av_kind = match (video.is_some(), audio.is_some()) {
        (true, true) => MediaKind::AudioVideo,
        (true, false) => MediaKind::Video,
        (false, true) => MediaKind::Audio,
        (false, false) => {
            return Err(MediaError::Backend(format!(
                "media {} has no decodable audio or video stream; the file may be truncated or its codecs may be unsupported",
                path.display()
            )));
        }
    };

    let mut hdr_source_metadata = Vec::new();
    let (fps, resolution, duration, color_description, kind) = if let Some(stream) = video {
        let timing = analyze_video_packets(
            path,
            stream.index(),
            normalized_start(stream.start_time()),
            &probe_io,
        )?;
        let rate = select_video_rate(path, &stream, &timing)?;
        let rotation = stream_rotation(&stream).map_err(|error| {
            MediaError::Backend(format!(
                "could not read video orientation for {}: {error}",
                path.display()
            ))
        })?;
        let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|error| media_error(path, "could not read video codec parameters", error))?;
        crate::locator::check()?;
        let decoder = context
            .decoder()
            .video()
            .map_err(|error| media_error(path, "could not open the video decoder", error))?;
        // MO1 R7: a video-only still-image stream with exactly one packet is
        // a still. A still codec WITH audio stays `AudioVideo` (probed as a
        // one-frame video, exactly as before) so the audio never strands.
        let still =
            audio.is_none() && is_still_image_codec(decoder.id()) && timing.packet_count == 1;
        let (fps, resolution, duration, kind) = if still {
            let orientation = crate::still_orientation::still_file_orientation(path);
            let rotation = orientation.map_or(rotation, |found| found.rotation);
            let resolution = rotation.display_dimensions(decoder.width(), decoder.height());
            if resolution.0 == 0 || resolution.1 == 0 {
                return Err(MediaError::Backend(format!(
                    "still image {} has no decodable dimensions; the file may be truncated or corrupt",
                    path.display()
                )));
            }
            if resolution.0 > MAX_STILL_DIMENSION || resolution.1 > MAX_STILL_DIMENSION {
                return Err(MediaError::Backend(format!(
                    "still image {} is {}x{} but stills are limited to {MAX_STILL_DIMENSION}px on either axis; downscale it and re-import",
                    path.display(),
                    resolution.0,
                    resolution.1,
                )));
            }
            (
                Rational::default(),
                resolution,
                TimeCode(1),
                MediaKind::Image,
            )
        } else {
            let stream_duration =
                timestamp_to_grid_ceil(stream.duration(), stream.time_base(), rate);
            let packet_duration = timing.duration.map_or(0, |duration| {
                timestamp_to_grid_ceil(duration, stream.time_base(), rate)
            });
            let container_duration = duration_us_to_frames(input.duration(), rate);
            let video_duration = stream_duration.max(packet_duration);
            let duration = TimeCode(if video_duration > 0 {
                video_duration
            } else {
                container_duration
            });
            let resolution = rotation.display_dimensions(decoder.width(), decoder.height());
            (rate, resolution, duration, av_kind)
        };
        hdr_source_metadata = hdr_metadata::stream_records(&stream);
        let pixel_format = first_video_frame(path, stream.index(), &probe_io).map(|frame| {
            hdr_metadata::append_first_frame(&mut hdr_source_metadata, &frame);
            frame.format()
        });
        // G3: untagged stills keep the decoder-known range and matrix
        // (PNG: full + RGB; JPEG: full + BT.601) — never reset to
        // fully unknown. The unknown primaries/transfer still route
        // them into the source-colour incident path, while the kept
        // fields let the recovery refuse honestly (rule 37) instead
        // of crushing full-range stills with a limited expansion.
        let color_description = color_description_from_decoder(&decoder, pixel_format);
        (fps, Some(resolution), duration, color_description, kind)
    } else {
        let rate = Rational::default();
        (
            rate,
            None,
            TimeCode(duration_us_to_frames(input.duration(), rate)),
            ColorDescription::unknown(),
            av_kind,
        )
    };

    if observer.cancelled() {
        return Err(MediaError::Cancelled);
    }
    if duration <= TimeCode::ZERO {
        return Err(MediaError::Backend(format!(
            "media duration is missing or zero for {}; the file may be truncated",
            path.display()
        )));
    }

    Ok(MediaAsset {
        remote_locator: None,
        id,
        path: path.to_path_buf(),
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("media")
            .to_owned(),
        duration,
        fps,
        kind,
        resolution,
        source_fingerprint,
        color_description,
        hdr_source_metadata,
        assumed_from: None,
    })
}

pub(crate) fn color_description_from_decoder(
    decoder: &ffmpeg::codec::decoder::Video,
    negotiated_pixel_format: Option<ffmpeg::format::Pixel>,
) -> ColorDescription {
    let (primaries, transfer, matrix, range) =
        kinewright_media_input::color::decoder_colour_numbers(decoder);
    let primaries = map_color_primaries(primaries);
    let transfer = map_color_transfer(transfer);
    let matrix = map_color_matrix(matrix);
    let range = map_color_range(range);
    let bit_depth = negotiated_pixel_format
        .map(bit_depth_from_pixel)
        .filter(|depth| !matches!(depth, ColorBitDepth::Unknown))
        .unwrap_or_else(|| bit_depth_from_pixel(decoder.format()));
    let (provenance, confidence_basis_points) =
        color_metadata_coverage(&primaries, &transfer, &matrix, &range, &bit_depth);

    ColorDescription {
        primaries,
        transfer,
        matrix,
        range,
        white_point: ColorWhitePoint::Unknown,
        bit_depth,
        confidence_basis_points,
        provenance,
    }
}

/// Probe the first decoded frame for its negotiated format and side data.
///
/// Some codecs leave `AVCodecContext::pix_fmt` at `AV_PIX_FMT_NONE` until the
/// first decoded frame. Probe-time color metadata uses the negotiated frame
/// format when available and preserves `Unknown` when the stream never yields
/// one.
fn first_video_frame(
    path: &Path,
    stream_index: usize,
    probe_io: &ProbeIo<'_>,
) -> Option<ffmpeg::frame::Video> {
    let mut input = probe_io.open(path).ok()?;
    let mut decoder = {
        let stream = input
            .streams()
            .find(|stream| stream.index() == stream_index)?;
        let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters()).ok()?;
        context.decoder().video().ok()?
    };

    let mut frame = ffmpeg::frame::Video::empty();
    while let Some(packet) = probe_io.packet(&mut input).ok()? {
        if packet.stream() != stream_index {
            continue;
        }
        decoder.send_packet(&packet).ok()?;
        match decoder.receive_frame(&mut frame) {
            Ok(()) => return Some(frame),
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {}
            Err(_) => return None,
        }
    }

    decoder.send_eof().ok()?;
    decoder.receive_frame(&mut frame).ok()?;
    Some(frame)
}

/// Score how completely the probe described the source rather than claiming
/// that a declared value is intrinsically correct. Each of the four `FFmpeg`
/// stream colorimetry fields covers one fifth of the description, and a safely
/// inferred component depth covers the final fifth.
fn color_metadata_coverage(
    primaries: &ColorPrimaries,
    transfer: &ColorTransfer,
    matrix: &ColorMatrix,
    range: &ColorRange,
    bit_depth: &ColorBitDepth,
) -> (ColorProvenance, u16) {
    let known_stream_fields = [
        !matches!(primaries, ColorPrimaries::Unknown),
        !matches!(transfer, ColorTransfer::Unknown),
        !matches!(matrix, ColorMatrix::Unknown),
        !matches!(range, ColorRange::Unknown),
    ]
    .into_iter()
    .filter(|known| *known)
    .count();
    let bit_depth_known = !matches!(bit_depth, ColorBitDepth::Unknown);
    let known_fields = known_stream_fields + usize::from(bit_depth_known);
    let confidence_basis_points = u16::try_from(known_fields)
        .unwrap_or(5)
        .saturating_mul(COLOR_COVERAGE_PER_FIELD_BASIS_POINTS)
        .min(kinewright_core::COLOR_CONFIDENCE_MAX_BASIS_POINTS);
    let provenance = if known_stream_fields > 0 {
        ColorProvenance::StreamMetadata
    } else if bit_depth_known {
        ColorProvenance::Inferred
    } else {
        ColorProvenance::Unknown
    };
    (provenance, confidence_basis_points)
}

fn map_color_primaries(value: u32) -> ColorPrimaries {
    use ffmpeg::ffi::AVColorPrimaries as Native;

    match value {
        value if value == Native::AVCOL_PRI_BT709 as u32 => ColorPrimaries::Bt709,
        value if value == Native::AVCOL_PRI_BT2020 as u32 => ColorPrimaries::Bt2020,
        value if value == Native::AVCOL_PRI_BT470M as u32 => ColorPrimaries::Bt470M,
        value if value == Native::AVCOL_PRI_BT470BG as u32 => ColorPrimaries::Bt470Bg,
        value if value == Native::AVCOL_PRI_SMPTE170M as u32 => ColorPrimaries::Smpte170M,
        value if value == Native::AVCOL_PRI_SMPTE240M as u32 => ColorPrimaries::Smpte240M,
        value if value == Native::AVCOL_PRI_SMPTE431 as u32 => ColorPrimaries::DciP3,
        value if value == Native::AVCOL_PRI_SMPTE432 as u32 => ColorPrimaries::DisplayP3,
        value if value == Native::AVCOL_PRI_FILM as u32 => ColorPrimaries::Film,
        value if value == Native::AVCOL_PRI_SMPTE428 as u32 => ColorPrimaries::Smpte428,
        value if value == Native::AVCOL_PRI_EBU3213 as u32 => ColorPrimaries::Ebu3213,
        _ => ColorPrimaries::Unknown,
    }
}

fn map_color_transfer(value: u32) -> ColorTransfer {
    use ffmpeg::ffi::AVColorTransferCharacteristic as Native;

    match value {
        value if value == Native::AVCOL_TRC_BT709 as u32 => ColorTransfer::Bt709,
        value if value == Native::AVCOL_TRC_GAMMA22 as u32 => ColorTransfer::Gamma22,
        value if value == Native::AVCOL_TRC_GAMMA28 as u32 => ColorTransfer::Gamma28,
        value if value == Native::AVCOL_TRC_SMPTE170M as u32 => ColorTransfer::Smpte170M,
        value if value == Native::AVCOL_TRC_LINEAR as u32 => ColorTransfer::Linear,
        value if value == Native::AVCOL_TRC_LOG as u32 => ColorTransfer::Log,
        value if value == Native::AVCOL_TRC_IEC61966_2_1 as u32 => ColorTransfer::Srgb,
        value if value == Native::AVCOL_TRC_SMPTE2084 as u32 => ColorTransfer::Smpte2084,
        value if value == Native::AVCOL_TRC_ARIB_STD_B67 as u32 => ColorTransfer::AribStdB67,
        value if value == Native::AVCOL_TRC_SMPTE240M as u32 => ColorTransfer::Smpte240M,
        value if value == Native::AVCOL_TRC_LOG_SQRT as u32 => ColorTransfer::LogSqrt,
        value if value == Native::AVCOL_TRC_IEC61966_2_4 as u32 => ColorTransfer::Iec61966TwoFour,
        value if value == Native::AVCOL_TRC_BT1361_ECG as u32 => ColorTransfer::Bt1361Ecg,
        value if value == Native::AVCOL_TRC_BT2020_10 as u32 => ColorTransfer::Bt2020Ten,
        value if value == Native::AVCOL_TRC_BT2020_12 as u32 => ColorTransfer::Bt2020Twelve,
        value if value == Native::AVCOL_TRC_SMPTE428 as u32 => ColorTransfer::Smpte428,
        _ => ColorTransfer::Unknown,
    }
}

fn map_color_matrix(value: u32) -> ColorMatrix {
    use ffmpeg::ffi::AVColorSpace as Native;

    match value {
        value if value == Native::AVCOL_SPC_RGB as u32 => ColorMatrix::Rgb,
        value if value == Native::AVCOL_SPC_BT709 as u32 => ColorMatrix::Bt709,
        value if value == Native::AVCOL_SPC_BT470BG as u32 => ColorMatrix::Bt470Bg,
        value if value == Native::AVCOL_SPC_BT2020_NCL as u32 => ColorMatrix::Bt2020Ncl,
        value if value == Native::AVCOL_SPC_BT2020_CL as u32 => ColorMatrix::Bt2020Cl,
        value if value == Native::AVCOL_SPC_SMPTE170M as u32 => ColorMatrix::Smpte170M,
        value if value == Native::AVCOL_SPC_SMPTE240M as u32 => ColorMatrix::Smpte240M,
        value if value == Native::AVCOL_SPC_YCGCO as u32 => ColorMatrix::Ycgco,
        value if value == Native::AVCOL_SPC_CHROMA_DERIVED_NCL as u32 => {
            ColorMatrix::ChromaDerivedNcl
        }
        value if value == Native::AVCOL_SPC_CHROMA_DERIVED_CL as u32 => {
            ColorMatrix::ChromaDerivedCl
        }
        value if value == Native::AVCOL_SPC_ICTCP as u32 => ColorMatrix::Ictcp,
        value if value == Native::AVCOL_SPC_FCC as u32 => ColorMatrix::Fcc,
        value if value == Native::AVCOL_SPC_SMPTE2085 as u32 => ColorMatrix::Smpte2085,
        value if value == Native::AVCOL_SPC_IPT_C2 as u32 => ColorMatrix::IptC2,
        value if value == Native::AVCOL_SPC_YCGCO_RE as u32 => ColorMatrix::YcgcoRe,
        value if value == Native::AVCOL_SPC_YCGCO_RO as u32 => ColorMatrix::YcgcoRo,
        _ => ColorMatrix::Unknown,
    }
}

fn map_color_range(value: u32) -> ColorRange {
    use ffmpeg::ffi::AVColorRange as Native;

    match value {
        value if value == Native::AVCOL_RANGE_MPEG as u32 => ColorRange::Limited,
        value if value == Native::AVCOL_RANGE_JPEG as u32 => ColorRange::Full,
        _ => ColorRange::Unknown,
    }
}

#[allow(clippy::too_many_lines)]
fn bit_depth_from_pixel(pixel: ffmpeg::format::Pixel) -> ColorBitDepth {
    let Some(name) = pixel
        .descriptor()
        .map(ffmpeg::format::pixel::Descriptor::name)
    else {
        return ColorBitDepth::Unknown;
    };

    if matches!(
        name,
        "yuv420p"
            | "yuv422p"
            | "yuv444p"
            | "yuv440p"
            | "yuv411p"
            | "yuv410p"
            | "yuvj420p"
            | "yuvj422p"
            | "yuvj444p"
            | "yuvj440p"
            | "yuyv422"
            | "uyvy422"
            | "nv12"
            | "nv21"
            | "nv16"
            | "gbrp"
            | "gbrap"
            | "yuva420p"
            | "yuva422p"
            | "yuva444p"
            | "rgba"
            | "bgra"
            | "argb"
            | "abgr"
            | "rgb0"
            | "bgr0"
            | "0rgb"
            | "0bgr"
            | "rgb24"
            | "bgr24"
            | "gray"
            | "ya8"
    ) {
        return ColorBitDepth::Eight;
    }

    if matches!(
        name,
        "yuv420p9be"
            | "yuv420p9le"
            | "yuv422p9be"
            | "yuv422p9le"
            | "yuv444p9be"
            | "yuv444p9le"
            | "gbrp9be"
            | "gbrp9le"
            | "yuva420p9be"
            | "yuva420p9le"
            | "yuva422p9be"
            | "yuva422p9le"
            | "yuva444p9be"
            | "yuva444p9le"
            | "gray9be"
            | "gray9le"
    ) {
        return ColorBitDepth::Integer(9);
    }

    if matches!(
        name,
        "yuv420p10be"
            | "yuv420p10le"
            | "yuv422p10be"
            | "yuv422p10le"
            | "yuv444p10be"
            | "yuv444p10le"
            | "gbrp10be"
            | "gbrp10le"
            | "yuva420p10be"
            | "yuva420p10le"
            | "yuva422p10be"
            | "yuva422p10le"
            | "yuva444p10be"
            | "yuva444p10le"
            | "yuv440p10be"
            | "yuv440p10le"
            | "gbrap10be"
            | "gbrap10le"
            | "p010be"
            | "p010le"
            | "gray10be"
            | "gray10le"
    ) {
        return ColorBitDepth::Ten;
    }

    if matches!(
        name,
        "yuv420p12be"
            | "yuv420p12le"
            | "yuv422p12be"
            | "yuv422p12le"
            | "yuv440p12be"
            | "yuv440p12le"
            | "yuv444p12be"
            | "yuv444p12le"
            | "gbrp12be"
            | "gbrp12le"
            | "gbrap12be"
            | "gbrap12le"
            | "yuva422p12be"
            | "yuva422p12le"
            | "yuva444p12be"
            | "yuva444p12le"
            | "p012be"
            | "p012le"
            | "gray12be"
            | "gray12le"
    ) {
        return ColorBitDepth::Twelve;
    }

    if matches!(
        name,
        "yuv420p14be"
            | "yuv420p14le"
            | "yuv422p14be"
            | "yuv422p14le"
            | "yuv444p14be"
            | "yuv444p14le"
            | "gbrp14be"
            | "gbrp14le"
            | "gbrap14be"
            | "gbrap14le"
            | "gray14be"
            | "gray14le"
    ) {
        return ColorBitDepth::Integer(14);
    }

    if matches!(
        name,
        "yuv420p16be"
            | "yuv420p16le"
            | "yuv422p16be"
            | "yuv422p16le"
            | "yuv444p16be"
            | "yuv444p16le"
            | "gbrp16be"
            | "gbrp16le"
            | "gbrap16be"
            | "gbrap16le"
            | "yuva420p16be"
            | "yuva420p16le"
            | "yuva422p16be"
            | "yuva422p16le"
            | "yuva444p16be"
            | "yuva444p16le"
            | "p016be"
            | "p016le"
            | "gray16be"
            | "gray16le"
            | "ya16be"
            | "ya16le"
            | "rgb48be"
            | "rgb48le"
            | "rgba64be"
            | "rgba64le"
    ) {
        return ColorBitDepth::Sixteen;
    }

    if matches!(
        name,
        "gbrpf16be" | "gbrpf16le" | "gbrapf16be" | "gbrapf16le"
    ) {
        return ColorBitDepth::Float16;
    }
    if matches!(
        name,
        "gbrpf32be" | "gbrpf32le" | "gbrapf32be" | "gbrapf32le"
    ) {
        return ColorBitDepth::Float32;
    }

    ColorBitDepth::Unknown
}

fn declared_integer_depth(description: &ColorDescription) -> Result<u8, String> {
    if let Some(bits) = integer_depth_value(&description.bit_depth) {
        return Ok(bits);
    }
    if matches!(description.bit_depth, ColorBitDepth::Unknown) {
        return Err("source integer bit depth is unknown".to_owned());
    }
    Err(format!(
        "unsupported source integer bit depth: {:?}",
        description.bit_depth
    ))
}

/// The integer sample depths this decoder can expand.
///
/// Core owns the named/numeric mapping, so a new named depth cannot be
/// silently dropped here; this adds only the range the expansion supports.
fn integer_depth_value(depth: &ColorBitDepth) -> Option<u8> {
    depth.integer_bits().filter(|bits| (8..=16).contains(bits))
}

pub(crate) fn decoder_format_name(pixel: ffmpeg::format::Pixel) -> String {
    pixel
        .descriptor()
        .map_or("unknown", ffmpeg::format::pixel::Descriptor::name)
        .to_owned()
}

fn unsupported_decoder_format(
    path: &Path,
    pixel: ffmpeg::format::Pixel,
    declared_bit_depth: Option<u8>,
    decoder_bit_depth: Option<u8>,
    reason: impl Into<String>,
) -> MediaError {
    MediaError::UnsupportedDecoderFormat {
        path: path.into(),
        format: decoder_format_name(pixel),
        declared_bit_depth,
        decoder_bit_depth,
        reason: reason.into(),
    }
}

fn validate_managed_decoder_depth(
    path: &Path,
    decoder: &ffmpeg::codec::decoder::Video,
    source: &ManagedSource,
) -> Result<(), MediaError> {
    let declared_depth = declared_integer_depth(&source.description).map_err(|error| {
        unsupported_decoder_format(
            path,
            decoder.format(),
            integer_depth_value(&source.description.bit_depth),
            None,
            format!("managed source depth rejected: {error}"),
        )
    })?;
    let decoder_depth = bit_depth_from_pixel(decoder.format());
    let Some(decoded_bits) = integer_depth_value(&decoder_depth) else {
        return Err(unsupported_decoder_format(
            path,
            decoder.format(),
            Some(declared_depth),
            None,
            "managed decoder depth could not be identified",
        ));
    };
    if source.needs_native_planes() {
        // An implicit conversion between RGB and YUV would quantize and
        // clip the signal before range expansion and our own NCL matrix.
        let name = decoder_format_name(decoder.format());
        let gray = name.starts_with("gray") || name.starts_with("ya");
        let rgb = name.contains("rgb") || name.contains("bgr") || name.starts_with("gbr");
        if !gray && rgb != managed_filter_is_rgb(&source.description) {
            return Err(unsupported_decoder_format(
                path,
                decoder.format(),
                Some(declared_depth),
                Some(decoded_bits),
                "source matrix and decoded pixel family disagree",
            ));
        }
    }
    if declared_depth != decoded_bits {
        return Err(unsupported_decoder_format(
            path,
            decoder.format(),
            Some(declared_depth),
            Some(decoded_bits),
            format!(
                "managed source depth mismatch (declared={declared_depth}-bit, decoder={decoded_bits}-bit)"
            ),
        ));
    }
    Ok(())
}

fn valid_rate(rate: ffmpeg::Rational) -> Option<Rational> {
    let numerator = u32::try_from(rate.numerator()).ok()?;
    let denominator = u32::try_from(rate.denominator()).ok()?;
    Rational::new(numerator, denominator).ok()
}

pub(crate) fn duration_us_to_frames(duration: i64, fps: Rational) -> i64 {
    if duration <= 0 {
        return 0;
    }
    mul_div_ceil(
        duration,
        i64::from(fps.numerator()),
        AV_TIME_BASE.saturating_mul(i64::from(fps.denominator())),
    )
}

fn select_video_rate(
    path: &Path,
    stream: &ffmpeg::Stream<'_>,
    timing: &VideoPacketTiming,
) -> Result<Rational, MediaError> {
    let average = valid_rate(stream.avg_frame_rate());
    let nominal = valid_rate(stream.rate());
    match (average, nominal) {
        (Some(average), Some(nominal)) if average != nominal => {
            if timing.variable {
                Ok(average)
            } else {
                Ok(nominal)
            }
        }
        (Some(average), _) => Ok(average),
        (None, Some(nominal)) => Ok(nominal),
        (None, None) => Err(MediaError::Backend(format!(
            "video {} has no valid frame rate",
            path.display()
        ))),
    }
}

struct VideoPacketTiming {
    variable: bool,
    duration: Option<i64>,
    /// Every packet on the stream, pts-bearing or not — MO1 R7's "exactly
    /// one frame" still test counts packets, not timestamps.
    packet_count: u64,
}

fn analyze_video_packets(
    path: &Path,
    stream_index: usize,
    stream_start: i64,
    probe_io: &ProbeIo<'_>,
) -> Result<VideoPacketTiming, MediaError> {
    let mut input = probe_io.open(path)?;
    let mut reference_duration = None;
    let mut duration_variable = false;
    let mut pictures = Vec::new();
    let mut packet_count = 0_u64;
    while let Some(packet) = probe_io.packet(&mut input)? {
        if packet.stream() != stream_index {
            continue;
        }
        packet_count = packet_count.saturating_add(1);
        let packet_duration = packet.duration();
        if packet_duration > 0 {
            if reference_duration
                .is_some_and(|reference| timing_values_differ(reference, packet_duration))
            {
                duration_variable = true;
            }
            reference_duration.get_or_insert(packet_duration);
        }
        if let Some(pts) = packet.pts() {
            pictures.push((pts, packet_duration.max(0)));
        }
    }
    pictures.sort_unstable_by_key(|(pts, _)| *pts);
    pictures.dedup_by(|current, previous| {
        if current.0 == previous.0 {
            previous.1 = previous.1.max(current.1);
            true
        } else {
            false
        }
    });
    let mut delta = None;
    let mut delta_count = 0_u64;
    let mut pts_variable = false;
    for pair in pictures.windows(2) {
        let current = pair[1].0.saturating_sub(pair[0].0);
        if current <= 0 {
            continue;
        }
        delta_count = delta_count.saturating_add(1);
        if delta.is_some_and(|reference| timing_values_differ(reference, current)) {
            pts_variable = true;
        }
        delta.get_or_insert(current);
    }
    let duration = pictures.last().and_then(|(last_pts, last_duration)| {
        let final_interval = if *last_duration > 0 {
            *last_duration
        } else {
            delta.unwrap_or(0)
        };
        let end = last_pts.saturating_add(final_interval);
        (end > stream_start).then_some(end.saturating_sub(stream_start))
    });
    let variable = if delta_count >= 2 {
        pts_variable
    } else {
        duration_variable
    };
    Ok(VideoPacketTiming {
        variable,
        duration,
        packet_count,
    })
}

fn timing_values_differ(lhs: i64, rhs: i64) -> bool {
    let tolerance = lhs.abs().min(rhs.abs()).saturating_div(1_000).max(1);
    lhs.abs_diff(rhs) > u64::try_from(tolerance).unwrap_or(u64::MAX)
}

pub(crate) fn timestamp_to_grid_ceil(
    timestamp: i64,
    time_base: ffmpeg::Rational,
    fps: Rational,
) -> i64 {
    if timestamp <= 0 {
        return 0;
    }
    let numerator = i64::from(time_base.numerator()).saturating_mul(i64::from(fps.numerator()));
    let denominator =
        i64::from(time_base.denominator()).saturating_mul(i64::from(fps.denominator()));
    mul_div_ceil(timestamp, numerator, denominator)
}

fn mul_div_ceil(value: i64, multiplier: i64, divisor: i64) -> i64 {
    if divisor <= 0 {
        return 0;
    }
    let value = i128::from(value).saturating_mul(i128::from(multiplier));
    let divisor = i128::from(divisor);
    let rounded = value.saturating_add(divisor - 1) / divisor;
    i64::try_from(rounded).unwrap_or(i64::MAX)
}

pub(crate) fn frame_to_global_timestamp(frame: TimeCode, fps: Rational) -> i64 {
    if frame.0 <= 0 {
        return 0;
    }
    let numerator = i128::from(frame.0)
        .saturating_mul(i128::from(AV_TIME_BASE))
        .saturating_mul(i128::from(fps.denominator()));
    let timestamp = numerator / i128::from(fps.numerator());
    i64::try_from(timestamp).unwrap_or(i64::MAX)
}

pub(crate) fn stream_timestamp_to_global(timestamp: i64, time_base: ffmpeg::Rational) -> i64 {
    if timestamp <= 0 {
        return 0;
    }
    let numerator = i128::from(timestamp)
        .saturating_mul(i128::from(time_base.numerator()))
        .saturating_mul(i128::from(AV_TIME_BASE));
    let denominator = i128::from(time_base.denominator());
    i64::try_from(numerator / denominator).unwrap_or(i64::MAX)
}

pub(crate) fn media_input(path: &Path) -> Result<ffmpeg::format::context::Input, MediaError> {
    crate::locator::before_decoder_open()?;
    crate::quiet_ffmpeg_log();
    crate::owned_io::bridge::path_input(path, false)
}

/// Open `path`, or give up as soon as `stop` is set. Once it is open, `stop` no
/// longer ends its reads.
pub(crate) fn media_input_until(
    path: &Path,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) -> Result<ffmpeg::format::context::Input, MediaError> {
    let stopped = || stop.load(std::sync::atomic::Ordering::Acquire);
    if stopped() {
        return Err(MediaError::Cancelled);
    }
    let reader = reader_stop(path, Arc::clone(stop));
    let _restore = RestoreReaderStop(READER_STOP.replace(Some(reader)));
    let input = interruptible_input(path);
    if stopped() {
        return Err(MediaError::Cancelled);
    }
    input
}

thread_local! {
    /// Amendment R43 (RS-1): the stop flag of the reader running on this
    /// thread, which the FFmpeg interrupt callback reads. A reader's decoder
    /// opens, seeks and reads only on its reader's thread, and FFmpeg calls
    /// the callback on the thread doing the IO, so the callback needs no
    /// pointer of its own: `ffmpeg-next` leaks the callback's box, and a
    /// zero-sized one allocates nothing (and the workspace forbids `unsafe`).
    static READER_STOP: std::cell::RefCell<Option<ReaderStop>> =
        const { std::cell::RefCell::new(None) };
}

struct ReaderStop {
    stop: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    path: std::path::PathBuf,
}

struct ProbeIo<'a> {
    observer: &'a dyn ProbeObserver,
    restore: Option<RestoreReaderStop>,
}

struct RestoreReaderStop(Option<ReaderStop>);

impl Drop for RestoreReaderStop {
    fn drop(&mut self) {
        READER_STOP.set(self.0.take());
    }
}

impl<'a> ProbeIo<'a> {
    fn new(path: &Path, observer: &'a dyn ProbeObserver) -> Self {
        let restore = observer.interrupt_flag().map(|stop| {
            let previous = READER_STOP.replace(Some(reader_stop(path, stop)));
            RestoreReaderStop(previous)
        });
        Self { observer, restore }
    }

    fn open(&self, path: &Path) -> Result<ffmpeg::format::context::Input, MediaError> {
        if self.observer.cancelled() {
            return Err(MediaError::Cancelled);
        }
        let result = if self.restore.is_some() {
            interruptible_input(path)
        } else {
            media_input(path)
        };
        if self.observer.cancelled() {
            return Err(MediaError::Cancelled);
        }
        result
    }

    fn packet(
        &self,
        input: &mut ffmpeg::format::context::Input,
    ) -> Result<Option<ffmpeg::Packet>, MediaError> {
        next_probe_packet(|| self.observer.cancelled(), |packet| packet.read(input))
    }
}

fn next_probe_packet(
    cancelled: impl Fn() -> bool,
    mut read: impl FnMut(&mut ffmpeg::Packet) -> Result<(), ffmpeg::Error>,
) -> Result<Option<ffmpeg::Packet>, MediaError> {
    let mut packet = ffmpeg::Packet::empty();
    loop {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        match read(&mut packet) {
            Ok(()) => return Ok(Some(packet)),
            Err(ffmpeg::Error::Eof) => return Ok(None),
            Err(_) => {}
        }
    }
}

fn reader_stop(path: &Path, stop: Arc<std::sync::atomic::AtomicBool>) -> ReaderStop {
    #[cfg(not(test))]
    let _ = path;
    ReaderStop {
        stop,
        #[cfg(test)]
        path: path.to_path_buf(),
    }
}

/// Amendment R43 (RS-1): libavformat's `AVIOInterruptCB`, called before each
/// real read of the file (open, stream probing, seek, packet read): true
/// ends that IO with `AVERROR_EXIT`.
pub(crate) fn reader_interrupted() -> bool {
    READER_STOP.with_borrow(|reader| {
        reader.as_ref().is_some_and(|reader| {
            #[cfg(test)]
            interrupt_seam::hold(&reader.path, &reader.stop);
            let stopped = reader.stop.load(std::sync::atomic::Ordering::Acquire);
            #[cfg(test)]
            interrupt_seam::interrupted(&reader.path, stopped);
            stopped
        })
    })
}

/// Amendment R43 (RS-1): a reader's input, its format context carrying
/// the interrupt callback tied to `stop` (the reader's flag).
fn reader_input(
    path: &Path,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) -> Result<ffmpeg::format::context::Input, MediaError> {
    READER_STOP.set(Some(reader_stop(path, Arc::clone(stop))));
    interruptible_input(path)
}

fn interruptible_input(path: &Path) -> Result<ffmpeg::format::context::Input, MediaError> {
    crate::quiet_ffmpeg_log();
    crate::locator::before_decoder_open()?;
    crate::owned_io::bridge::path_input(path, true)
}

/// Amendment R43 (RS-1) test seam: hold a reader inside the interrupt
/// callback's first call for an armed path, that is inside its open's IO
/// with the file open. `Interruptible` returns once the reader's flag is
/// set (libavformat then ends the IO); `Stuck` ignores the flag until released,
/// as a read blocked in the OS would.
#[cfg(test)]
pub(crate) mod interrupt_seam {
    use std::{
        path::{Path, PathBuf},
        sync::{
            Condvar, Mutex, PoisonError,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Mode {
        Interruptible,
        Stuck,
    }

    struct Armed {
        path: PathBuf,
        mode: Mode,
        entered: bool,
        released: bool,
        interrupted: u32,
        exits: u32,
    }

    static ARMED: Mutex<Vec<Armed>> = Mutex::new(Vec::new());
    static CHANGED: Condvar = Condvar::new();

    fn armed() -> std::sync::MutexGuard<'static, Vec<Armed>> {
        ARMED.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn arm(path: &Path, mode: Mode) {
        let path = path.to_path_buf();
        let (entered, released, interrupted, exits) = (false, false, 0, 0);
        armed().push(Armed {
            path,
            mode,
            entered,
            released,
            interrupted,
            exits,
        });
    }

    pub(crate) fn disarm(path: &Path) {
        armed().retain(|armed| armed.path != path);
    }

    /// A reader's flag changed: held readers look again.
    pub(crate) fn poke() {
        let _armed = armed();
        CHANGED.notify_all();
    }

    pub(crate) fn release(path: &Path) {
        let mut armed = armed();
        for armed in armed.iter_mut().filter(|armed| armed.path == path) {
            armed.released = true;
        }
        CHANGED.notify_all();
    }

    /// Wait (bounded) until a reader is held in `path`'s callback.
    pub(crate) fn wait_entered(path: &Path, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let mut armed = armed();
        loop {
            if armed
                .iter()
                .any(|armed| armed.path == path && armed.entered)
            {
                return true;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            armed = CHANGED
                .wait_timeout(armed, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whether a reader was ever held in `path`'s callback.
    pub(crate) fn entered(path: &Path) -> bool {
        armed()
            .iter()
            .any(|armed| armed.path == path && armed.entered)
    }

    /// Opens, seeks and reads of `path` that failed with `AVERROR_EXIT`
    /// (the interrupt ended them) while it was armed.
    pub(crate) fn exits(path: &Path) -> u32 {
        armed()
            .iter()
            .filter(|armed| armed.path == path)
            .map(|armed| armed.exits)
            .sum()
    }

    pub(crate) fn exited(path: &Path, error: ffmpeg_next::Error) {
        if matches!(error, ffmpeg_next::Error::Exit) {
            let mut armed = armed();
            for armed in armed.iter_mut().filter(|armed| armed.path == path) {
                armed.exits += 1;
            }
        }
    }

    /// Callbacks for `path` that returned true while it was armed.
    pub(crate) fn interrupts(path: &Path) -> u32 {
        armed()
            .iter()
            .filter(|armed| armed.path == path)
            .map(|armed| armed.interrupted)
            .sum()
    }

    /// Runs inside the callback, where a panic aborts the process
    /// (`ffmpeg-next`): it never indexes a list another test may change.
    pub(super) fn hold(path: &Path, stop: &AtomicBool) {
        let mut armed = armed();
        let first = |armed: &Armed| armed.path == path && !armed.entered;
        let Some(entry) = armed.iter_mut().find(|armed| first(armed)) else {
            return;
        };
        entry.entered = true;
        CHANGED.notify_all();
        loop {
            let Some(entry) = armed.iter().find(|armed| armed.path == path) else {
                return; // disarmed
            };
            let done = match entry.mode {
                Mode::Interruptible => stop.load(Ordering::Acquire),
                Mode::Stuck => entry.released,
            };
            if done {
                return;
            }
            armed = CHANGED.wait(armed).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn interrupted(path: &Path, stopped: bool) {
        if stopped {
            let mut armed = armed();
            for armed in armed.iter_mut().filter(|armed| armed.path == path) {
                armed.interrupted += 1;
            }
            CHANGED.notify_all();
        }
    }
}

pub(crate) fn media_error(path: &Path, action: &str, error: impl std::fmt::Display) -> MediaError {
    MediaError::Backend(format!(
        "{action} for {}: {error}; the file may be truncated",
        path.display()
    ))
}

pub(crate) fn ensure_decoder(
    stream: &ffmpeg::Stream<'_>,
    kind: &str,
    path: &Path,
) -> Result<(), MediaError> {
    let codec = stream.parameters().id();
    if ffmpeg::decoder::find(codec).is_none() {
        return Err(MediaError::Backend(format!(
            "{kind} codec {codec:?} in {} is not supported by this FFmpeg build",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn stream_rotation(stream: &ffmpeg::Stream<'_>) -> Result<VideoRotation, MediaError> {
    let side_data_rotation = stream.side_data().find_map(|side_data| {
        (side_data.kind() == ffmpeg::codec::packet::side_data::Type::DisplayMatrix)
            .then(|| rotation_from_display_matrix(side_data.data()))
    });
    if let Some(rotation) = side_data_rotation {
        return rotation;
    }
    let metadata = stream.metadata();
    let Some(value) = metadata.get("rotate") else {
        return Ok(VideoRotation::None);
    };
    let degrees = value.parse::<i32>().map_err(|_| {
        MediaError::Backend(format!("video rotation metadata {value:?} is invalid"))
    })?;
    rotation_from_degrees(degrees)
}

fn rotation_from_display_matrix(data: &[u8]) -> Result<VideoRotation, MediaError> {
    if data.len() < 36 {
        return Err(MediaError::Backend(
            "video display matrix is truncated".to_owned(),
        ));
    }
    let element = |index: usize| {
        let offset = index * 4;
        i32::from_ne_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ])
    };
    let a = i64::from(element(0));
    let b = i64::from(element(1));
    let c = i64::from(element(3));
    let d = i64::from(element(4));
    let determinant = a.saturating_mul(d).saturating_sub(b.saturating_mul(c));
    if determinant < 0 {
        return Err(MediaError::Backend(
            "reflected video display matrices are not supported".to_owned(),
        ));
    }
    if determinant == 0 {
        return Err(MediaError::Backend(
            "video display matrix is singular or invalid".to_owned(),
        ));
    }
    let dominant = a.abs().max(b.abs());
    let residual = a.abs().min(b.abs());
    if dominant == 0 || residual.saturating_mul(1_000) > dominant {
        return Err(MediaError::Backend(
            "non-right-angle video display rotation is not supported".to_owned(),
        ));
    }
    let degrees = if a.abs() >= b.abs() {
        if a >= 0 { 0 } else { 180 }
    } else if b < 0 {
        90
    } else {
        270
    };
    rotation_from_degrees(degrees)
}

fn rotation_from_degrees(degrees: i32) -> Result<VideoRotation, MediaError> {
    match degrees.rem_euclid(360) {
        0 => Ok(VideoRotation::None),
        90 => Ok(VideoRotation::Clockwise90),
        180 => Ok(VideoRotation::HalfTurn),
        270 => Ok(VideoRotation::Clockwise270),
        angle => Err(MediaError::Backend(format!(
            "video display rotation {angle} degrees is not supported; use a right-angle rotation"
        ))),
    }
}

/// PF1 S2c C-4: the first video packet after a seek, as S-2 rule 1 defines the
/// anchor: (`pos`, DTS, key flag).
pub(crate) type Anchor = (isize, Option<i64>, bool);

/// PF1 S2c S-2: what forward continuation knows about the decoder's run
/// since its last seek (§8 S-2's four rules).
#[derive(Default)]
#[allow(clippy::struct_excessive_bools, reason = "one flag per S-2 rule")]
struct Continuation {
    /// Rule 4: the demuxer/codec pair is witnessed (`mov`/H.264, not
    /// fragmented: `unfragmented_mov`).
    pair: bool,
    /// Rule 1: today's seek selects the decoder's video stream
    /// (`av_find_default_stream_index` can pick no other).
    stream: bool,
    /// Rule 1: the demux-only shadow context, opened on first use (with the
    /// reader's interrupt, as the real one is).
    shadow: Option<ffmpeg::format::context::Input>,
    /// The shadow could not be opened: the anchor is unknown for good.
    shadow_failed: bool,
    /// The run's anchor A(t0), from the shadow at the run's seek.
    run: Option<Anchor>,
    /// Rule 2: a seek's real first packet disagreed with A(t0), so
    /// continuation is off until the decoder resets.
    disabled: bool,
    /// The real context's first video packet since the seek.
    first: Option<Anchor>,
    /// Video packets read since the seek.
    packets: u64,
    /// Rule 3: a frame since the seek had no timestamp, or not a larger one.
    stamps_broken: bool,
    /// S2c-5: the grid frame of the first frame decoded since the seek.
    first_frame: Option<i64>,
    /// S2c-5 (R39 item 4 (b)): the run's seek landed on an open-GOP key past
    /// its start and was retried before that key, so the run has no anchor
    /// (rule 2 cannot hold) and its first packet is no shadow's A(t).
    retried: bool,
    last_stamp: Option<i64>,
    /// A continuation is running: a rule it breaks ends it (`abandoned`).
    continuing: bool,
    abandoned: bool,
    /// S-2: cancellation is checked between produced frames (the paused
    /// entry point; playback keeps today's check between packets).
    frame_checks: bool,
    #[cfg(test)]
    fault: Option<ShadowFault>,
    #[cfg(test)]
    mismatch_once: bool,
}

impl Continuation {
    /// A seek: the run starts again.
    fn seeked(&mut self) {
        (self.run, self.first, self.packets, self.last_stamp) = (None, None, 0, None);
        (self.stamps_broken, self.first_frame, self.retried) = (false, None, false);
    }

    /// A video packet read: the first is the run's real anchor (rule 2).
    /// Amendment R51: a later key packet, read-ahead included, ends nothing;
    /// rule 2 is the anchor test alone (`may_continue`).
    fn on_packet(&mut self, packet: &ffmpeg::Packet) {
        self.packets += 1;
        if self.packets == 1 {
            self.first = Some((packet.position(), packet.dts(), packet.is_key()));
        }
    }

    /// A frame received with `stamp`; true if it ends a running
    /// continuation (rule 3).
    fn on_frame(&mut self, stamp: Option<i64>) -> bool {
        let increasing = stamp.is_some_and(|ts| self.last_stamp.is_none_or(|last| ts > last));
        self.last_stamp = stamp.or(self.last_stamp);
        if increasing {
            return false;
        }
        self.stamps_broken = true;
        self.abandon()
    }

    fn abandon(&mut self) -> bool {
        self.abandoned |= self.continuing;
        self.continuing
    }

    /// The injected fault applied to a shadow anchor (test builds only).
    #[cfg(test)]
    fn faulted(&mut self, anchor: Anchor, at_seek: bool) -> Anchor {
        let moved = (anchor.0 + 1, anchor.1, anchor.2);
        let once = at_seek && std::mem::take(&mut self.mismatch_once);
        match self.fault {
            Some(ShadowFault::Mismatch) => moved,
            Some(ShadowFault::Drifts) if !at_seek => moved,
            _ if once => moved,
            _ => anchor,
        }
    }
}

/// PF1 S2c C-4: an injected shadow fault (test builds only).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShadowFault {
    /// The shadow fails: every anchor is unknown.
    Fails,
    /// The shadow's anchor never matches the real seek's.
    Mismatch,
    /// Today's seek would select another stream: every anchor is unknown.
    StreamMismatch,
    /// A(t) for a later target differs from the run's (not at the seek).
    Drifts,
}

/// PF1 S2c S-2 rule 1: can today's seek (`av_find_default_stream_index`)
/// select a stream other than the decoder's `index`? Video scores 25, +50
/// with dimensions, -400 as an attached picture; audio at most 50; every
/// stream +12 once probed and +200 unless discarded. The decoder's stream
/// (dimensions checked at open) therefore wins whenever it is neither an
/// attached picture nor discarded and no other stream is a video stream
/// that is not an attached picture.
fn selects_stream(input: &ffmpeg::format::context::Input, index: usize) -> bool {
    use ffmpeg::format::stream::Disposition;
    input.streams().all(|stream| {
        let attached = stream.disposition().contains(Disposition::ATTACHED_PIC);
        if stream.index() == index {
            !attached && stream.discard() != ffmpeg::Discard::All
        } else {
            attached || stream.parameters().medium() != ffmpeg::media::Type::Video
        }
    })
}

/// PF1 S2c S-2 rule 4 (lead ruling after R51/R52): the `mov` pair excludes
/// fragmented MP4, whose `moof` path C-4 never witnessed. A fragmented file
/// declares its fragments with an `mvex` box in `moov` (ISO/IEC 14496-12
/// §8.8.1), so the top-level boxes are walked to `moov` and its children
/// read. True only for a `moov` read without `mvex`; anything unreadable,
/// odd or past 64 top-level boxes counts as fragmented (no continuation).
fn unfragmented_mov(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    /// The box at `at` below `end`: (its size, its type, its header size).
    fn header(file: &mut std::fs::File, at: u64, end: u64) -> Option<(u64, [u8; 4], u64)> {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut head[..8]).ok()?;
        let kind: [u8; 4] = head[4..8].try_into().ok()?;
        let (size, header) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (end - at, 8),
            1 => {
                file.read_exact(&mut head[8..]).ok()?;
                (u64::from_be_bytes(head[8..].try_into().ok()?), 16)
            }
            size => (u64::from(size), 8),
        };
        (size >= header && size <= end - at).then_some((size, kind, header))
    }
    if crate::locator::before_decoder_open().is_err() {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(end) = file.metadata().map(|metadata| metadata.len()) else {
        return false;
    };
    let mut at = 0;
    for _ in 0..64 {
        let Some((size, kind, head)) = header(&mut file, at, end) else {
            return false;
        };
        if &kind == b"moov" {
            let (mut child, moov_end) = (at + head, at + size);
            while child < moov_end {
                let Some((size, kind, _)) = header(&mut file, child, moov_end) else {
                    return false;
                };
                if &kind == b"mvex" {
                    return false;
                }
                child += size;
            }
            return true;
        }
        at += size;
    }
    false
}

/// PF1 S2c C-4: a held frame: its grid position, `best_effort_timestamp` and a
/// hash of its decoded planes (so retained pixels are compared, not counted).
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Retained {
    pub(crate) grid: i64,
    pub(crate) pts: Option<i64>,
    pub(crate) hash: u64,
}

/// PF1 S2c C-4: the S-2 state the witnesses compare, plus the run's anchor.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecoderState {
    pub(crate) pending: Option<Retained>,
    pub(crate) lookahead: Option<Retained>,
    pub(crate) continuation_at: Option<i64>,
    pub(crate) eof_sent: bool,
    pub(crate) fallback_index: i64,
    /// The first video packet the real context read after the run's seek.
    pub(crate) first_packet: Option<Anchor>,
}

/// PF1 S2c C-4: a test-injected timestamp fault, keyed by the frame's true
/// `best_effort_timestamp` so a fresh decoder and a continuing one meet the
/// same fault at the same frame.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tamper {
    /// The frame with this timestamp has none (S-2 rule 3: falls back to the index).
    Missing(i64),
    /// The frame with this timestamp repeats its predecessor's timestamp.
    Repeat(i64),
}

/// PF1 S2c C-4: one received frame: `packets` read in the run when it arrived,
/// its grid position and the timestamp the decoder acted on (after any tamper).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameLog {
    pub(crate) packets: u64,
    pub(crate) grid: i64,
    pub(crate) ts: Option<i64>,
}

/// PF1 S2c C-4: counters the witnesses read (test builds only). Whatever
/// implements S-2 continuation must keep feeding them: `on_packet` for every
/// video packet read, `on_frame` for every frame received (with the
/// timestamp selection acted on, after `tampered`), and it must leave
/// `first_packet` alone (it is the run's anchor).
#[cfg(test)]
#[derive(Default)]
pub(crate) struct DecoderProbe {
    pub(crate) first_packet: Option<Anchor>,
    awaiting_first: bool,
    /// Frames received over the decoder's lifetime (a seek does not reset it).
    pub(crate) received: u64,
    /// Video packets read since the run's seek (the anchor packet is 1).
    pub(crate) packets: u64,
    /// The frames received since the run's seek, in arrival order.
    pub(crate) frames: Vec<FrameLog>,
    cancel_at_received: Option<u64>,
    /// Model S-2's "cancellation is checked between produced frames": after
    /// a received frame raises the stop flag, the run ends with `Cancelled`
    /// before any further frame is accepted. Off, the decoder is today's:
    /// it checks between packets, so frames already decoded and waiting
    /// (frame threads, the end-of-stream flush) are still drained. A test
    /// seam standing in for the check S2c-2 puts in `receive_frames`. Private:
    /// only `arm_between_frames` sets it, and that needs the positive
    /// control's `ControlToken`.
    check_between_frames: bool,
    /// How many times the seam has been set or cleared over the decoder's
    /// lifetime (monotonic; there is no way to reset it), so arming and
    /// clearing again inside one call still shows.
    seam_arms: u64,
    pub(crate) tampers: Vec<Tamper>,
    last_ts: Option<i64>,
    /// Colour conversions run over the decoder's lifetime.
    pub(crate) conversions: u64,
    /// Amendment R53's witnesses: frames converted over the decoder's
    /// lifetime, by either converter (`conversions` counts the managed one).
    pub(crate) converted: u64,
    /// The timestamp of the frame being converted.
    converting_pts: Option<i64>,
    /// Amendment R55 (Rec): the conversion running is a kept window frame's.
    window_conversion: bool,
    /// The latest conversion's RGBA64 bytes (the input to the working frame).
    pub(crate) last_conversion: Option<Converted>,
    /// Amendment R62's witness: the kept frame's conversion of this time
    /// fails (after the converter ran, as a failed conversion leaves the
    /// kept frames).
    fail_conversion: Option<i64>,
}

/// PF1 S2c C-4: what the shared conversion path handed to the working-frame
/// stage: the source frame's own timestamp and the tightly packed RGBA64LE.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Converted {
    pub(crate) pts: Option<i64>,
    pub(crate) rgba: Arc<Vec<u8>>,
}

/// PF1 S2c C-4: a deliberate fault in the shared output path (the mutation
/// that a continuation-versus-Seek comparison cannot see, since both share
/// the path). Per thread, so parallel tests do not meet each other's fault.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFault {
    /// The colour conversion (graph or scaler) returns wrong RGBA64.
    Conversion,
    /// The working-frame stage receives wrong RGBA64 (the conversion was right).
    WorkingFrame,
    /// The working frame comes out with one sample replaced by NaN.
    Nan,
}

#[cfg(test)]
thread_local! {
    pub(crate) static OUTPUT_FAULT: std::cell::Cell<Option<OutputFault>> =
        const { std::cell::Cell::new(None) };
    /// PF1 S2c C-4 (lead ruling after R51/R52): the conversion tap copies
    /// its RGBA64 only while a C-4 witness holds the tap on this thread
    /// (`pf1_s2c_witness::Tap`; a count, so holders nest). Counting and
    /// `OUTPUT_FAULT` always apply; other test binaries' runs (the timing
    /// harness) no longer pay a frame-sized copy per conversion.
    pub(crate) static CONVERSION_TAP: std::cell::Cell<u32> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
impl DecoderProbe {
    /// Set the between-frames cancel seam. Only the positive control holds a
    /// `ControlToken` (its constructor is private to `pf1_s2c_witness::reference`),
    /// so any other path calling this does not compile.
    pub(crate) fn arm_between_frames(
        &mut self,
        on: bool,
        _control: &crate::pf1_s2c_witness::ControlToken,
    ) {
        self.check_between_frames = on;
        self.seam_arms += 1;
    }

    /// Times the seam was set or cleared over the decoder's lifetime.
    pub(crate) fn seam_arms(&self) -> u64 {
        self.seam_arms
    }

    pub(crate) fn on_seek(&mut self) {
        self.first_packet = None;
        (self.awaiting_first, self.packets, self.last_ts) = (true, 0, None);
        self.frames.clear();
    }

    pub(crate) fn on_packet(&mut self, packet: &ffmpeg::Packet) {
        self.packets += 1;
        if std::mem::take(&mut self.awaiting_first) {
            self.first_packet = Some((packet.position(), packet.dts(), packet.is_key()));
        }
    }

    /// The timestamp the decoder acts on for a frame whose true one is `ts`.
    pub(crate) fn tampered(&mut self, ts: Option<i64>) -> Option<i64> {
        let out = match ts {
            Some(true_ts) => self.tampers.iter().find_map(|t| match *t {
                Tamper::Missing(at) if at == true_ts => Some(None),
                Tamper::Repeat(at) if at == true_ts => Some(self.last_ts),
                _ => None,
            }),
            None => None,
        };
        let out = out.unwrap_or(ts);
        self.last_ts = out.or(self.last_ts);
        out
    }

    /// Record a conversion's RGBA64 (`rgba` is the graph or scaler output),
    /// applying the thread's `OUTPUT_FAULT`, if any, on its side of the tap.
    /// The copy is made only under `CONVERSION_TAP`; without it no
    /// conversion is recorded, so the output oracle fails on a returned
    /// frame rather than reading a stale one.
    pub(crate) fn tap_conversion(
        &mut self,
        pts: Option<i64>,
        rgba: &mut ffmpeg::frame::Video,
        (width, height): (u32, u32),
    ) {
        let fault = OUTPUT_FAULT.with(std::cell::Cell::get);
        let flip = |rgba: &mut ffmpeg::frame::Video| rgba.data_mut(0)[1] ^= 0x10;
        if fault == Some(OutputFault::Conversion) {
            flip(rgba);
        }
        self.conversions += 1;
        self.last_conversion = None;
        if CONVERSION_TAP.with(std::cell::Cell::get) > 0 {
            let (row, stride) = (usize::try_from(width).unwrap() * 8, rgba.stride(0));
            let bytes = (0..usize::try_from(height).unwrap())
                .flat_map(|y| rgba.data(0)[y * stride..y * stride + row].iter().copied())
                .collect();
            self.last_conversion = Some(Converted {
                pts,
                rgba: Arc::new(bytes),
            });
        }
        if fault == Some(OutputFault::WorkingFrame) {
            flip(rgba);
        }
    }

    /// Count a received frame; a cancel armed for it raises the stop flag.
    pub(crate) fn on_frame(
        &mut self,
        grid: i64,
        ts: Option<i64>,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) {
        self.received += 1;
        self.frames.push(FrameLog {
            packets: self.packets,
            grid,
            ts,
        });
        if self.cancel_at_received.is_some_and(|n| self.received >= n)
            && let Some(stop) = stop
        {
            stop.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

struct PendingVideoFrame {
    first_grid_frame: i64,
    decoded: Option<ffmpeg::frame::Video>,
    #[cfg(test)]
    s4: Option<crate::s4_d13::Registration>,
}

pub(crate) struct ManagedSource {
    description: ColorDescription,
    assumption: Option<ColorSourceProfileAssumption>,
    conversion: Conversion,
}

fn source_color(error: ColorSourceError) -> MediaError {
    MediaError::SourceColor(error)
}

impl ManagedSource {
    #[cfg(test)]
    pub(crate) fn with_conversion(
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
    ) -> Result<Self, ColorSourceError> {
        Self::from_input(&ResolvedInput::legacy(description, assumption))
    }

    fn from_input(input: &ResolvedInput) -> Result<Self, ColorSourceError> {
        Ok(Self {
            conversion: select_conversion(&input.description, input.assumption, input.transform)?,
            description: input.description.clone(),
            assumption: input.assumption,
        })
    }

    fn needs_native_planes(&self) -> bool {
        matches!(self.conversion, Conversion::PerPixel(Some(_)))
    }
}

enum VideoConverter {
    Legacy(ffmpeg::software::scaling::Context),
    Managed(Option<ffmpeg::filter::Graph>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectYuvRange {
    Limited,
    Full,
}

struct Bt709YuvLuts {
    y: [i32; 256],
    cr_r: [i32; 256],
    cb_g: [i32; 256],
    cr_g: [i32; 256],
    cb_b: [i32; 256],
}

impl Bt709YuvLuts {
    #[allow(clippy::cast_possible_truncation)]
    fn build(range: DirectYuvRange) -> Self {
        const SCALE: f64 = 65_280.0 * 4096.0;
        const KR: f64 = 0.2126;
        const KG: f64 = 0.7152;
        const KB: f64 = 0.0722;
        const R_CR: f64 = 2.0 * (1.0 - KR);
        const B_CB: f64 = 2.0 * (1.0 - KB);
        const G_CB: f64 = -(KB / KG) * B_CB;
        const G_CR: f64 = -(KR / KG) * R_CR;

        let mut luts = Self {
            y: [0; 256],
            cr_r: [0; 256],
            cb_g: [0; 256],
            cr_g: [0; 256],
            cb_b: [0; 256],
        };
        for code in 0..256 {
            let v = f64::from(u32::try_from(code).unwrap_or(0));
            let (y_norm, c_norm) = match range {
                DirectYuvRange::Limited => ((v - 16.0) / 219.0, (v - 128.0) / 224.0),
                DirectYuvRange::Full => (v / 255.0, (v - 128.0) / 255.0),
            };
            luts.y[code] = (y_norm * SCALE).round() as i32;
            luts.cr_r[code] = (c_norm * R_CR * SCALE).round() as i32;
            luts.cb_g[code] = (c_norm * G_CB * SCALE).round() as i32;
            luts.cr_g[code] = (c_norm * G_CR * SCALE).round() as i32;
            luts.cb_b[code] = (c_norm * B_CB * SCALE).round() as i32;
        }
        luts
    }

    fn get(range: DirectYuvRange) -> &'static Self {
        static LIMITED: std::sync::LazyLock<Bt709YuvLuts> =
            std::sync::LazyLock::new(|| Bt709YuvLuts::build(DirectYuvRange::Limited));
        static FULL: std::sync::LazyLock<Bt709YuvLuts> =
            std::sync::LazyLock::new(|| Bt709YuvLuts::build(DirectYuvRange::Full));
        match range {
            DirectYuvRange::Limited => &LIMITED,
            DirectYuvRange::Full => &FULL,
        }
    }
}

fn direct_yuv420_range(
    format: ffmpeg::format::Pixel,
    (src_w, src_h): (u32, u32),
    (dst_w, dst_h): (u32, u32),
    rotation: VideoRotation,
    flip_horizontal: bool,
    source: &ManagedSource,
) -> Option<DirectYuvRange> {
    if rotation != VideoRotation::None || flip_horizontal {
        return None;
    }
    if !matches!(
        format,
        ffmpeg::format::Pixel::YUV420P | ffmpeg::format::Pixel::YUVJ420P
    ) {
        return None;
    }
    if src_w < 2
        || src_h < 14
        || !src_w.is_multiple_of(2)
        || !src_h.is_multiple_of(2)
        || dst_w == 0
        || dst_h == 0
        || dst_w > src_w
        || dst_h > src_h
    {
        return None;
    }
    if source.description.matrix != ColorMatrix::Bt709
        || source.description.bit_depth != ColorBitDepth::Eight
    {
        return None;
    }
    if !matches!(&source.conversion, Conversion::Separable(table) if table.entries().is_ok()) {
        return None;
    }
    match source.description.range {
        ColorRange::Limited => Some(DirectYuvRange::Limited),
        ColorRange::Full => Some(DirectYuvRange::Full),
        ColorRange::Unknown => None,
    }
}

pub(crate) fn conversion_worker_count(pixel_count: usize) -> usize {
    if pixel_count < 262_144 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(8)
}

#[allow(clippy::cast_sign_loss)]
#[inline]
fn yuv_to_rgb_f16(
    luma: usize,
    cb: usize,
    cr: usize,
    luts: &Bt709YuvLuts,
    rgb: &[half::f16; 65_536],
) -> [half::f16; 4] {
    let yv = luts.y[luma];
    let red = ((yv + luts.cr_r[cr] + 2048) >> 12).clamp(0, 65_535) as usize;
    let green = ((yv + luts.cb_g[cb] + luts.cr_g[cr] + 2048) >> 12).clamp(0, 65_535) as usize;
    let blue = ((yv + luts.cb_b[cb] + 2048) >> 12).clamp(0, 65_535) as usize;
    [rgb[red], rgb[green], rgb[blue], half::f16::ONE]
}

/// Exact `libswscale` fixed-point BT.709 coefficients (`yuv2rgb.c` /
/// `output.c` `yuv2rgba64_X_c_template`) for unscaled `yuv420p -> rgba64le`
/// (`flags=bicubic`, `out_range=jpeg`). Matches `FFmpeg`'s scalar fallback
/// byte-for-byte while running parallel across CPU cores.
struct SwsBt709Coeffs {
    y_term: [i32; 256],
    v2r: i32,
    v2g: i32,
    u2g: i32,
    u2b: i32,
}

impl SwsBt709Coeffs {
    fn build(range: DirectYuvRange) -> Self {
        let (y_coeff, y_offset, v2r, v2g, u2g, u2b) = match range {
            DirectYuvRange::Limited => (
                9539_i32, 8192_i32, 14686_i32, -4366_i32, -1747_i32, 17305_i32,
            ),
            DirectYuvRange::Full => (8192_i32, 0_i32, 12901_i32, -3835_i32, -1534_i32, 15201_i32),
        };
        let mut y_term = [0_i32; 256];
        for (idx, slot) in y_term.iter_mut().enumerate() {
            let luma = i32::try_from(idx).unwrap_or(0);
            *slot = ((luma << 9) - y_offset)
                .wrapping_mul(y_coeff)
                .wrapping_add((1 << 13) - (1 << 29));
        }
        Self {
            y_term,
            v2r,
            v2g,
            u2g,
            u2b,
        }
    }

    fn get(range: DirectYuvRange) -> &'static Self {
        static LIMITED: std::sync::LazyLock<SwsBt709Coeffs> =
            std::sync::LazyLock::new(|| SwsBt709Coeffs::build(DirectYuvRange::Limited));
        static FULL: std::sync::LazyLock<SwsBt709Coeffs> =
            std::sync::LazyLock::new(|| SwsBt709Coeffs::build(DirectYuvRange::Full));
        match range {
            DirectYuvRange::Limited => &LIMITED,
            DirectYuvRange::Full => &FULL,
        }
    }
}

/// Exact `libswscale` 4-tap vertical bicubic chroma filter row (`initFilter`,
/// `SWS_BICUBIC`, 4:2:0 left-sited) for any even `height >= 14` (`ch >= 7`).
#[inline]
fn sws_vchr_row_taps(row: usize, height: usize, ch: usize) -> (usize, [i32; 4]) {
    if row == 0 {
        (0, [4432, -336, 0, 0])
    } else if row == 1 {
        (0, [3226, 985, -115, 0])
    } else if row == 2 {
        (0, [959, 3473, -336, 0])
    } else if row == height - 3 {
        (ch - 4, [0, -346, 3572, 870])
    } else if row == height - 2 {
        (ch - 4, [0, -115, 985, 3226])
    } else if row == height - 1 {
        (ch - 4, [0, 0, -346, 4442])
    } else if row.is_multiple_of(2) {
        (row / 2 - 2, [-115, 985, 3572, -346])
    } else {
        (row / 2 - 1, [-346, 3572, 985, -115])
    }
}

#[allow(clippy::cast_sign_loss)]
fn fill_direct_yuv420_unscaled(
    decoded: &ffmpeg::frame::Video,
    w: usize,
    h: usize,
    range: DirectYuvRange,
    rgb: &[half::f16; 65_536],
) -> Result<Vec<half::f16>, MediaError> {
    let cw = w / 2;
    let ch = h / 2;
    let (y_plane, y_stride) = (decoded.data(0), decoded.stride(0));
    let (u_plane, u_stride) = (decoded.data(1), decoded.stride(1));
    let (v_plane, v_stride) = (decoded.data(2), decoded.stride(2));
    if y_stride < w
        || u_stride < cw
        || v_stride < cw
        || y_plane.len() < (h - 1).saturating_mul(y_stride).saturating_add(w)
        || u_plane.len() < (ch - 1).saturating_mul(u_stride).saturating_add(cw)
        || v_plane.len() < (ch - 1).saturating_mul(v_stride).saturating_add(cw)
    {
        return Err(MediaError::Backend(
            "decoded YUV420P frame has an invalid stride".to_owned(),
        ));
    }
    let coeffs = SwsBt709Coeffs::get(range);
    let mut pixels = crate::frame::take_working_buffer(w.saturating_mul(h).saturating_mul(4));
    let workers = conversion_worker_count(w.saturating_mul(h));
    let rows_per_chunk = h.div_ceil(workers).max(1);
    let out_row_elems = w * 4;
    let process_band = |row_start: usize, band_out: &mut [half::f16]| {
        for (local_row, out_row) in band_out.chunks_exact_mut(out_row_elems).enumerate() {
            let row = row_start + local_row;
            let (pos, [w0, w1, w2, w3]) = sws_vchr_row_taps(row, h, ch);
            let y_row = &y_plane[row * y_stride..row * y_stride + w];
            let u0 = &u_plane[pos * u_stride..pos * u_stride + cw];
            let u1 = &u_plane[(pos + 1) * u_stride..(pos + 1) * u_stride + cw];
            let u2 = &u_plane[(pos + 2) * u_stride..(pos + 2) * u_stride + cw];
            let u3 = &u_plane[(pos + 3) * u_stride..(pos + 3) * u_stride + cw];
            let v0 = &v_plane[pos * v_stride..pos * v_stride + cw];
            let v1 = &v_plane[(pos + 1) * v_stride..(pos + 1) * v_stride + cw];
            let v2 = &v_plane[(pos + 2) * v_stride..(pos + 2) * v_stride + cw];
            let v3 = &v_plane[(pos + 3) * v_stride..(pos + 3) * v_stride + cw];
            let out_px = out_row.as_chunks_mut::<4>().0;

            for cx in 0..cw {
                let u_sum = i32::from(u0[cx]) * w0
                    + i32::from(u1[cx]) * w1
                    + i32::from(u2[cx]) * w2
                    + i32::from(u3[cx]) * w3
                    - (128 << 12);
                let v_sum = i32::from(v0[cx]) * w0
                    + i32::from(v1[cx]) * w1
                    + i32::from(v2[cx]) * w2
                    + i32::from(v3[cx]) * w3
                    - (128 << 12);
                let cb = u_sum >> 3;
                let cr = v_sum >> 3;
                let red_chr = cr.wrapping_mul(coeffs.v2r);
                let green_chr = cr
                    .wrapping_mul(coeffs.v2g)
                    .wrapping_add(cb.wrapping_mul(coeffs.u2g));
                let blue_chr = cb.wrapping_mul(coeffs.u2b);

                let x0 = cx * 2;
                let y_val0 = coeffs.y_term[usize::from(y_row[x0])];
                let r0 = ((red_chr.wrapping_add(y_val0) >> 14) + 32_768).clamp(0, 65_535) as usize;
                let g0 =
                    ((green_chr.wrapping_add(y_val0) >> 14) + 32_768).clamp(0, 65_535) as usize;
                let b0 = ((blue_chr.wrapping_add(y_val0) >> 14) + 32_768).clamp(0, 65_535) as usize;
                out_px[x0] = [rgb[r0], rgb[g0], rgb[b0], half::f16::ONE];

                let x1 = x0 + 1;
                let y_val1 = coeffs.y_term[usize::from(y_row[x1])];
                let r1 = ((red_chr.wrapping_add(y_val1) >> 14) + 32_768).clamp(0, 65_535) as usize;
                let g1 =
                    ((green_chr.wrapping_add(y_val1) >> 14) + 32_768).clamp(0, 65_535) as usize;
                let b1 = ((blue_chr.wrapping_add(y_val1) >> 14) + 32_768).clamp(0, 65_535) as usize;
                out_px[x1] = [rgb[r1], rgb[g1], rgb[b1], half::f16::ONE];
            }
        }
    };

    if workers <= 1 {
        process_band(0, &mut pixels);
    } else {
        std::thread::scope(|scope| {
            let chunk_elems = rows_per_chunk * out_row_elems;
            for (idx, band) in pixels.chunks_mut(chunk_elems).enumerate() {
                let row_start = idx * rows_per_chunk;
                scope.spawn(move || process_band(row_start, band));
            }
        });
    }
    Ok(pixels)
}

#[derive(Clone, Copy)]
struct BilinearTap {
    i0: usize,
    i1: usize,
    w1: u32, // 0..=256
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn build_bilinear_taps(src_len: usize, dst_len: usize) -> Vec<BilinearTap> {
    let max_idx = src_len.saturating_sub(1);
    let scale = (src_len as f64) / (dst_len as f64);
    (0..dst_len)
        .map(|i| {
            let pos = ((i as f64) + 0.5) * scale - 0.5;
            if pos <= 0.0 {
                BilinearTap {
                    i0: 0,
                    i1: 0,
                    w1: 0,
                }
            } else {
                let f = pos.floor() as usize;
                if f >= max_idx {
                    BilinearTap {
                        i0: max_idx,
                        i1: max_idx,
                        w1: 0,
                    }
                } else {
                    let frac = ((pos - (f as f64)) * 256.0).round() as u32;
                    BilinearTap {
                        i0: f,
                        i1: f + 1,
                        w1: frac.min(256),
                    }
                }
            }
        })
        .collect()
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn build_left_sited_chroma_horiz_taps(
    src_luma_w: usize,
    chroma_w: usize,
    dst_w: usize,
) -> Vec<BilinearTap> {
    let max_idx = chroma_w.saturating_sub(1);
    let luma_scale = (src_luma_w as f64) / (dst_w as f64);
    (0..dst_w)
        .map(|i| {
            // Left-sited 4:2:0: chroma sample cx sits at luma column 2*cx.
            let pos = (((i as f64) + 0.5) * luma_scale - 0.5) * 0.5;
            if pos <= 0.0 {
                BilinearTap {
                    i0: 0,
                    i1: 0,
                    w1: 0,
                }
            } else {
                let f = pos.floor() as usize;
                if f >= max_idx {
                    BilinearTap {
                        i0: max_idx,
                        i1: max_idx,
                        w1: 0,
                    }
                } else {
                    let frac = ((pos - (f as f64)) * 256.0).round() as u32;
                    BilinearTap {
                        i0: f,
                        i1: f + 1,
                        w1: frac.min(256),
                    }
                }
            }
        })
        .collect()
}

#[inline]
fn sample_bilinear_u8(r0: &[u8], r1: &[u8], x: BilinearTap, wy1: u32) -> usize {
    let wx0 = 256 - x.w1;
    let wy0 = 256 - wy1;
    let top = u32::from(r0[x.i0]) * wx0 + u32::from(r0[x.i1]) * x.w1;
    let bot = u32::from(r1[x.i0]) * wx0 + u32::from(r1[x.i1]) * x.w1;
    ((top * wy0 + bot * wy1 + 32_768) >> 16) as usize
}

fn fill_direct_yuv420_scaled(
    decoded: &ffmpeg::frame::Video,
    (src_w, src_h): (usize, usize),
    (dst_w, dst_h): (usize, usize),
    range: DirectYuvRange,
    rgb: &[half::f16; 65_536],
) -> Result<Vec<half::f16>, MediaError> {
    let (cw, ch) = (src_w / 2, src_h / 2);
    let (y_plane, y_stride) = (decoded.data(0), decoded.stride(0));
    let (u_plane, u_stride) = (decoded.data(1), decoded.stride(1));
    let (v_plane, v_stride) = (decoded.data(2), decoded.stride(2));
    if y_stride < src_w
        || u_stride < cw
        || v_stride < cw
        || y_plane.len() < (src_h - 1).saturating_mul(y_stride).saturating_add(src_w)
        || u_plane.len() < (ch - 1).saturating_mul(u_stride).saturating_add(cw)
        || v_plane.len() < (ch - 1).saturating_mul(v_stride).saturating_add(cw)
    {
        return Err(MediaError::Backend(
            "decoded YUV420P frame has an invalid stride".to_owned(),
        ));
    }
    let luma_horiz = build_bilinear_taps(src_w, dst_w);
    let luma_vert = build_bilinear_taps(src_h, dst_h);
    let chroma_horiz = build_left_sited_chroma_horiz_taps(src_w, cw, dst_w);
    let chroma_vert = build_bilinear_taps(ch, dst_h);
    let luts = Bt709YuvLuts::get(range);

    let mut pixels =
        crate::frame::take_working_buffer(dst_w.saturating_mul(dst_h).saturating_mul(4));
    let workers = conversion_worker_count(dst_w.saturating_mul(dst_h));
    let rows_per_chunk = dst_h.div_ceil(workers).max(1);
    let out_row_elems = dst_w * 4;
    let process_band = |y_start: usize, band_out: &mut [half::f16]| {
        for (local_y, out_row) in band_out.chunks_exact_mut(out_row_elems).enumerate() {
            let oy = y_start + local_y;
            let yt = luma_vert[oy];
            let ct = chroma_vert[oy];
            let y_r0 = &y_plane[yt.i0 * y_stride..yt.i0 * y_stride + src_w];
            let y_r1 = &y_plane[yt.i1 * y_stride..yt.i1 * y_stride + src_w];
            let u_r0 = &u_plane[ct.i0 * u_stride..ct.i0 * u_stride + cw];
            let u_r1 = &u_plane[ct.i1 * u_stride..ct.i1 * u_stride + cw];
            let v_r0 = &v_plane[ct.i0 * v_stride..ct.i0 * v_stride + cw];
            let v_r1 = &v_plane[ct.i1 * v_stride..ct.i1 * v_stride + cw];
            let out_px = out_row.as_chunks_mut::<4>().0;
            for ox in 0..dst_w {
                let y = sample_bilinear_u8(y_r0, y_r1, luma_horiz[ox], yt.w1);
                let u = sample_bilinear_u8(u_r0, u_r1, chroma_horiz[ox], ct.w1);
                let v = sample_bilinear_u8(v_r0, v_r1, chroma_horiz[ox], ct.w1);
                out_px[ox] = yuv_to_rgb_f16(y, u, v, luts, rgb);
            }
        }
    };

    if workers <= 1 {
        process_band(0, &mut pixels);
    } else {
        std::thread::scope(|scope| {
            let chunk_elems = rows_per_chunk * out_row_elems;
            for (idx, band) in pixels.chunks_mut(chunk_elems).enumerate() {
                let y_start = idx * rows_per_chunk;
                scope.spawn(move || process_band(y_start, band));
            }
        });
    }
    Ok(pixels)
}

fn managed_filter_matrix(description: &ColorDescription) -> &'static str {
    match description.matrix {
        ColorMatrix::Rgb | ColorMatrix::Identity => "gbr",
        ColorMatrix::Bt2020Ncl => "bt2020nc",
        _ => "bt709",
    }
}

fn managed_filter_is_rgb(description: &ColorDescription) -> bool {
    matches!(description.matrix, ColorMatrix::Rgb | ColorMatrix::Identity)
}

fn managed_filter_range(description: &ColorDescription) -> &'static str {
    match description.range {
        ColorRange::Limited => "mpeg",
        _ => "jpeg",
    }
}

pub(crate) fn managed_filter_graph(
    path: &Path,
    decoder: &ffmpeg::codec::decoder::Video,
    stream_time_base: ffmpeg::Rational,
    scaled_width: u32,
    scaled_height: u32,
    description: &ColorDescription,
) -> Result<ffmpeg::filter::Graph, MediaError> {
    filter_graph(
        path,
        decoder,
        stream_time_base,
        scaled_width,
        scaled_height,
        description,
        false,
    )
}

fn filter_graph(
    path: &Path,
    decoder: &ffmpeg::codec::decoder::Video,
    stream_time_base: ffmpeg::Rational,
    scaled_width: u32,
    scaled_height: u32,
    description: &ColorDescription,
    planar: bool,
) -> Result<ffmpeg::filter::Graph, MediaError> {
    let source_filter = ffmpeg::filter::find("buffer").ok_or_else(|| {
        MediaError::Backend(format!(
            "managed source filter 'buffer' is unavailable for {}",
            path.display()
        ))
    })?;
    let sink_filter = ffmpeg::filter::find("buffersink").ok_or_else(|| {
        MediaError::Backend(format!(
            "managed sink filter 'buffersink' is unavailable for {}",
            path.display()
        ))
    })?;
    let scale_filter = ffmpeg::filter::find("scale").ok_or_else(|| {
        MediaError::Backend(format!(
            "managed scale filter is unavailable for {}",
            path.display()
        ))
    })?;
    let format_filter = ffmpeg::filter::find("format").ok_or_else(|| {
        MediaError::Backend(format!(
            "managed format filter is unavailable for {}",
            path.display()
        ))
    })?;
    let source_pixel = decoder_format_name(decoder.format());
    let source_range = managed_filter_range(description);
    let source_matrix = managed_filter_matrix(description);
    let rgb_source = managed_filter_is_rgb(description);
    let args = format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect=1/1:colorspace={}:range={}",
        decoder.width(),
        decoder.height(),
        source_pixel,
        stream_time_base.numerator(),
        stream_time_base.denominator(),
        source_matrix,
        source_range,
    );
    let (output, out_range) = if planar {
        // The admitted integer formats carry alpha as component two
        // (YA) or four (YUVA / RGBA). RGB0 padding is not a component.
        let alpha = decoder
            .format()
            .descriptor()
            .is_some_and(|d| matches!(d.nb_components(), 2 | 4));
        (signal::format_name(description, alpha)?, source_range)
    } else {
        ("rgba64le".to_owned(), "jpeg")
    };
    let scale_args = if rgb_source {
        format!(
            "w={scaled_width}:h={scaled_height}:flags=bicubic:in_range={source_range}:out_range={out_range}"
        )
    } else {
        format!(
            "w={scaled_width}:h={scaled_height}:flags=bicubic:in_color_matrix={source_matrix}:out_color_matrix={source_matrix}:in_range={source_range}:out_range={out_range}"
        )
    };
    let mut graph = ffmpeg::filter::Graph::new();
    let mut source_context = graph
        .add(&source_filter, "source", &args)
        .map_err(|error| {
            MediaError::Backend(format!(
                "could not configure managed source filter for {} (matrix={source_matrix}, range={source_range}): {error}",
                path.display()
            ))
        })?;
    let mut scale_context = graph
        .add(&scale_filter, "scale", &scale_args)
        .map_err(|error| {
            MediaError::Backend(format!(
                "could not configure managed scale filter for {} (args={scale_args:?}): {error}",
                path.display()
            ))
        })?;
    let mut format_context = graph
        .add(&format_filter, "format", &format!("pix_fmts={output}"))
        .map_err(|error| {
            MediaError::Backend(format!(
                "could not configure managed {output} format filter for {}: {error}",
                path.display()
            ))
        })?;
    let mut sink_context = graph.add(&sink_filter, "sink", "").map_err(|error| {
        MediaError::Backend(format!(
            "could not configure managed sink filter for {}: {error}",
            path.display()
        ))
    })?;
    source_context.link(0, &mut scale_context, 0);
    scale_context.link(0, &mut format_context, 0);
    format_context.link(0, &mut sink_context, 0);
    graph.validate().map_err(|error| {
        MediaError::Backend(format!(
            "could not validate managed colour conversion for {} (scale_args={scale_args:?}, matrix={source_matrix}, range={source_range}, rgb_source={rgb_source}, output={output}/{out_range}): {error}",
            path.display()
        ))
    })?;
    Ok(graph)
}

pub(crate) trait DecoderFrame: CachedFrame {
    fn from_direct_yuv420(
        _decoded: &ffmpeg::frame::Video,
        _scaled: (u32, u32),
        _rotation: VideoRotation,
        _flip_horizontal: bool,
        _managed_source: Option<&ManagedSource>,
    ) -> Option<Result<Self, MediaError>> {
        None
    }

    fn from_filtered_frame(
        rgba: &ffmpeg::frame::Video,
        width: u32,
        height: u32,
        rotation: VideoRotation,
        flip_horizontal: bool,
        managed_source: Option<&ManagedSource>,
        counts: &mut InputCounts,
    ) -> Result<Self, MediaError>;

    /// PF1 S2c C-4: replace one sample with NaN (the test-only shared-path
    /// fault `OutputFault::Nan`); frames without float samples ignore it.
    #[cfg(test)]
    fn poison_sample(&mut self) {}
}

impl DecoderFrame for FrameTexture {
    fn from_filtered_frame(
        rgba: &ffmpeg::frame::Video,
        width: u32,
        height: u32,
        rotation: VideoRotation,
        flip_horizontal: bool,
        managed_source: Option<&ManagedSource>,
        _counts: &mut InputCounts,
    ) -> Result<Self, MediaError> {
        if managed_source.is_some() {
            return Err(MediaError::Backend(
                "legacy RGBA8 decoder output cannot carry managed source metadata".to_owned(),
            ));
        }
        let pixels = read_plane(rgba, width, height, 4)?;
        // MO1 R7: EXIF's mirrored orientations flip in stored-pixel space
        // before the right-angle rotation.
        let pixels = flip_optional(flip_horizontal, width, height, 4, pixels)?;
        let (width, height, pixels) = rotate_bytes(rotation, width, height, 4, pixels)?;
        Ok(Self {
            width,
            height,
            rgba: Arc::new(pixels),
        })
    }
}

impl DecoderFrame for WorkingFrame {
    fn from_direct_yuv420(
        decoded: &ffmpeg::frame::Video,
        (dst_w, dst_h): (u32, u32),
        rotation: VideoRotation,
        flip_horizontal: bool,
        managed_source: Option<&ManagedSource>,
    ) -> Option<Result<Self, MediaError>> {
        let source = managed_source?;
        let (src_w, src_h) = (decoded.width(), decoded.height());
        let range = direct_yuv420_range(
            decoded.format(),
            (src_w, src_h),
            (dst_w, dst_h),
            rotation,
            flip_horizontal,
            source,
        )?;
        if decoded.planes() < 3 {
            return None;
        }
        let Conversion::Separable(table) = &source.conversion else {
            return None;
        };
        let Ok(rgb_slice) = table.entries() else {
            return None;
        };
        let Ok(rgb_table) = <&[half::f16; 65_536]>::try_from(rgb_slice) else {
            return None;
        };
        let (sw, sh) = (usize::try_from(src_w).ok()?, usize::try_from(src_h).ok()?);
        let (dw, dh) = (usize::try_from(dst_w).ok()?, usize::try_from(dst_h).ok()?);
        let pixels = if sw == dw && sh == dh {
            fill_direct_yuv420_unscaled(decoded, dw, dh, range, rgb_table)
        } else {
            fill_direct_yuv420_scaled(decoded, (sw, sh), (dw, dh), range, rgb_table)
        };
        Some(pixels.map(|pixels| Self {
            width: dst_w,
            height: dst_h,
            pixels: Arc::new(pixels),
        }))
    }

    fn from_filtered_frame(
        rgba: &ffmpeg::frame::Video,
        width: u32,
        height: u32,
        rotation: VideoRotation,
        flip_horizontal: bool,
        managed_source: Option<&ManagedSource>,
        counts: &mut InputCounts,
    ) -> Result<Self, MediaError> {
        let source = managed_source.ok_or_else(|| {
            MediaError::Backend(
                "managed decoder output is missing source colour metadata".to_owned(),
            )
        })?;
        if let Conversion::PerPixel(Some(transform)) = source.conversion {
            return signal::working_frame(
                rgba,
                (width, height),
                rotation,
                flip_horizontal,
                &source.description,
                transform,
                counts,
            );
        }
        if let Conversion::Separable(table) = &source.conversion {
            let plane = (rgba.data(0), rgba.stride(0));
            return fill_managed_plane(
                plane,
                (width, height),
                rotation,
                flip_horizontal,
                table,
                source,
            );
        }
        let pixels = read_plane(rgba, width, height, 8)?;
        // MO1 R7: EXIF's mirrored orientations flip in stored-pixel space
        // before the right-angle rotation.
        let pixels = flip_optional(flip_horizontal, width, height, 8, pixels)?;
        let (width, height, pixels) = rotate_bytes(rotation, width, height, 8, pixels)?;
        WorkingFrame::from_rgba64_le(
            width,
            height,
            &pixels,
            &source.description,
            source.assumption,
        )
    }

    #[cfg(test)]
    fn poison_sample(&mut self) {
        Arc::make_mut(&mut self.pixels)[2] = half::f16::NAN; // pixel 0, blue
    }
}

/// Cache the conversion counts with the exact picture they describe.
/// A decode window can fill multiple grid positions from one picture, or
/// convert more pictures after the one a layer requested.
#[derive(Clone)]
pub(crate) struct SourceFrame {
    pub(crate) frame: WorkingFrame,
    pub(crate) counts: InputCounts,
}

impl CachedFrame for SourceFrame {
    fn byte_len(&self) -> usize {
        self.frame.byte_len()
    }

    fn shared_buffer_id(&self) -> usize {
        self.frame.shared_buffer_id()
    }

    fn recycle(self) {
        self.frame.recycle();
    }
}

impl DecoderFrame for SourceFrame {
    fn from_direct_yuv420(
        decoded: &ffmpeg::frame::Video,
        scaled: (u32, u32),
        rotation: VideoRotation,
        flip_horizontal: bool,
        source: Option<&ManagedSource>,
    ) -> Option<Result<Self, MediaError>> {
        // Only the separable SDR path can bypass the filter graph.
        let converted =
            WorkingFrame::from_direct_yuv420(decoded, scaled, rotation, flip_horizontal, source)?;
        Some(converted.map(|frame| Self {
            frame,
            counts: InputCounts::default(),
        }))
    }

    fn from_filtered_frame(
        rgba: &ffmpeg::frame::Video,
        width: u32,
        height: u32,
        rotation: VideoRotation,
        flip_horizontal: bool,
        source: Option<&ManagedSource>,
        counts: &mut InputCounts,
    ) -> Result<Self, MediaError> {
        let frame = WorkingFrame::from_filtered_frame(
            rgba,
            width,
            height,
            rotation,
            flip_horizontal,
            source,
            counts,
        )?;
        Ok(Self {
            frame,
            counts: *counts,
        })
    }

    #[cfg(test)]
    fn poison_sample(&mut self) {
        self.frame.poison_sample();
    }
}

/// H-5: a synchronous decoder's frame threads, min(P, 16).
pub(crate) fn default_threads() -> usize {
    // Replace only the CPU-count input in tests; share the cap below.
    #[cfg(test)]
    use s4_cpu as std;
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(16)
}

#[cfg(test)]
thread_local! {
    static S4_PARALLELISM: std::cell::Cell<Option<std::num::NonZeroUsize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod s4_cpu {
    pub use std::num;
    pub mod thread {
        pub fn available_parallelism() -> std::io::Result<std::num::NonZeroUsize> {
            super::super::S4_PARALLELISM
                .with(std::cell::Cell::get)
                .map_or_else(std::thread::available_parallelism, Ok)
        }
    }
}

pub(crate) struct VideoDecoder {
    #[cfg(feature = "blood-smear")]
    smear: Option<smear::Decoder>,
    legacy_media: Option<kinewright_core::LegacyMediaGrant>,
    path: std::path::PathBuf,
    decoder: ffmpeg::decoder::Video,
    converter: VideoConverter,
    input: crate::owned_io::DecodeInput,
    managed_source: Option<ManagedSource>,
    stream_index: usize,
    stream_time_base: ffmpeg::Rational,
    stream_start: i64,
    fps: Rational,
    rotation: VideoRotation,
    /// MO1 R7: EXIF's mirrored orientations (2/4/5/7) flip in stored-pixel
    /// space before `rotation` runs. Always false for video.
    flip_horizontal: bool,
    scaled_width: u32,
    scaled_height: u32,
    fallback_index: i64,
    pending: Option<PendingVideoFrame>,
    lookahead: Option<PendingVideoFrame>,
    continuation_at: Option<TimeCode>,
    eof_sent: bool,
    seek_count: u64,
    /// PF1 H-2: a reader's decode stops at the next packet boundary once
    /// set; Amendment R43 (RS-1): and its IO (seek, packet read) at the next
    /// read of the file, through `input`'s interrupt callback.
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The decoder was opened with a reader's interrupt (the shadow is too).
    interruptible: bool,
    /// PF1 S2c S-2: the run since the last seek, for forward continuation.
    s2: Continuation,
    /// Amendment R53 [S2c]: a refill's window [start, t) being decoded: its
    /// frames are kept unconverted (`retained`) rather than converted.
    /// Amendment R54: only frames t's own decode produces are kept.
    retaining: Option<(i64, i64)>,
    /// Amendment R63 [S2c] (F2): the window times the refill keeps (the
    /// scheduler's: the window less the times the ring already holds).
    retain: BTreeSet<i64>,
    /// Amendment R53 [S2c]: the refill window's decoded frames, not yet
    /// converted: (first grid frame, last grid frame, timestamp, frame).
    /// Amendment R54: each the decoder's own reference-counted output (no
    /// copy), unless the frame also shows at t.
    retained: KeptFrames<KeptFrame>,
    #[cfg(test)]
    probe: DecoderProbe,
    #[cfg(test)]
    s4_window: u64,
    #[cfg(test)]
    s4_owner: Option<crate::s4_d13::Owner>,
}

/// Amendment R53 [S2c]: a refill window's decoded frame, kept unconverted
/// (`KeptFrames` holds the grid times it owes).
struct KeptFrame {
    #[cfg_attr(not(test), allow(dead_code))]
    pts: Option<i64>,
    decoded: ffmpeg::frame::Video,
    #[cfg(test)]
    _s4: Option<crate::s4_d13::Registration>,
}

impl VideoDecoder {
    pub(crate) fn check_certified(&mut self) -> Result<(), MediaError> {
        self.input.check()
    }
    #[cfg(test)]
    pub(crate) fn open(path: &Path, fps: Rational) -> Result<Self, MediaError> {
        Self::open_scaled(path, fps, None)
    }

    pub(crate) fn open_scaled(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
    ) -> Result<Self, MediaError> {
        Self::open_scaled_internal(path, fps, max_width, None, default_threads(), None, None)
    }

    #[cfg(test)]
    pub(crate) fn open_scaled_managed(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
    ) -> Result<Self, MediaError> {
        Self::open_managed_threads(
            path,
            fps,
            max_width,
            description,
            assumption,
            default_threads(),
            None,
        )
    }

    /// PF1 S2b H-5: a managed open with `threads` frame threads (a reader's
    /// share; synchronous decoders keep min(P, 16)). Amendment R43 (RS-1):
    /// a reader passes its `stop` flag, which interrupts the open's IO and
    /// every later seek and read.
    #[cfg(test)]
    pub(crate) fn open_managed_threads(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
        threads: usize,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Self, MediaError> {
        Self::open_resolved_threads(
            path,
            fps,
            max_width,
            &ResolvedInput::legacy(description, assumption),
            threads,
            stop,
        )
    }

    pub(crate) fn open_resolved_threads(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        input: &ResolvedInput,
        threads: usize,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Self, MediaError> {
        let managed = Self::admit_managed_source(path, input)?;
        Self::open_scaled_internal(
            path,
            fps,
            max_width,
            Some(managed),
            threads.max(1),
            stop,
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn open_certified(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        description: &ColorDescription,
        assumption: Option<ColorSourceProfileAssumption>,
        source: &crate::owned_io::CertifiedSource,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Self, MediaError> {
        Self::open_resolved_certified(
            path,
            fps,
            max_width,
            &ResolvedInput::legacy(description, assumption),
            source,
            stop,
        )
    }

    pub(crate) fn open_resolved_certified(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        input: &ResolvedInput,
        source: &crate::owned_io::CertifiedSource,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Self, MediaError> {
        let managed = Self::admit_managed_source(path, input)?;
        Self::open_scaled_internal(path, fps, max_width, Some(managed), 1, stop, Some(source))
    }

    fn admit_managed_source(
        path: &Path,
        input: &ResolvedInput,
    ) -> Result<ManagedSource, MediaError> {
        let description = &input.description;
        // IN1 §4.2 rule 8: the typed refusal leaves the decoder intact. The
        // contextual sentence this site used to build by hand is rebuilt by
        // `SourceColorRefusal`'s `#[error(...)]` template once
        // `contextual_managed_decode_error` has added the asset and the path,
        // so no caller sees a different string.
        let source = ManagedSource::from_input(input).map_err(source_color)?;
        let _declared_depth = declared_integer_depth(description).map_err(|error| {
            unsupported_decoder_format(
                path,
                ffmpeg::format::Pixel::None,
                integer_depth_value(&description.bit_depth),
                None,
                format!("managed source depth rejected: {error}"),
            )
        })?;
        Ok(source)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn open_scaled_internal(
        path: &Path,
        fps: Rational,
        max_width: Option<u32>,
        managed_source: Option<ManagedSource>,
        threads: usize,
        stop: Option<&Arc<std::sync::atomic::AtomicBool>>,
        certified: Option<&crate::owned_io::CertifiedSource>,
    ) -> Result<Self, MediaError> {
        let mut input = if let Some(source) = certified {
            crate::owned_io::DecodeInput::open(
                source,
                stop.cloned()
                    .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false))),
            )?
        } else {
            crate::owned_io::DecodeInput::Legacy(match stop {
                Some(stop) => reader_input(path, stop)?,
                None => media_input(path)?,
            })
        };
        let stream = match certified.and_then(crate::owned_io::CertifiedSource::selected_streams) {
            Some((video, _)) => video
                .and_then(|index| input.stream(index))
                .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
                .ok_or(MediaError::OwnedMediaOperationUnavailable)?,
            None => crate::codec_policy::best_stream(&input, ffmpeg::media::Type::Video)
                .ok_or_else(|| {
                    MediaError::Backend(format!("media {} has no video stream", path.display()))
                })?,
        };
        let stream_index = stream.index();
        let stream_time_base = stream.time_base();
        let stream_start = input.picture_start(&stream, certified)?;
        ensure_decoder(&stream, "video", path)?;
        let mut rotation = stream_rotation(&stream).map_err(|error| {
            MediaError::Backend(format!(
                "could not read video orientation for {}: {error}",
                path.display()
            ))
        })?;
        let mut context = if let Some(source) = certified {
            input.context(source, stream_index, true)?
        } else {
            ffmpeg::codec::context::Context::from_parameters(stream.parameters()).map_err(
                |error| media_error(path, "could not read video codec parameters", error),
            )?
        };
        context.set_threading(ffmpeg::codec::threading::Config {
            kind: ffmpeg::codec::threading::Type::Frame,
            count: threads,
        });
        crate::locator::check()?;
        let decoder = context
            .decoder()
            .video()
            .map_err(|error| media_error(path, "could not open the video decoder", error))?;
        if let Some(source) = &managed_source {
            validate_managed_decoder_depth(path, &decoder, source)?;
        }
        // PF1 S2c S-2 rules 1 and 4, fixed by the file.
        let s2 = Continuation {
            pair: input.format().name().split(',').any(|name| name == "mov")
                && decoder.id() == ffmpeg::codec::Id::H264
                && certified.is_none()
                && unfragmented_mov(path),
            stream: selects_stream(&input, stream_index),
            ..Continuation::default()
        };
        let flip_horizontal = if is_still_image_codec(decoder.id())
            && crate::codec_policy::best_stream(&input, ffmpeg::media::Type::Audio).is_none()
            && let Some(orientation) = input.still_orientation(path)
        {
            rotation = orientation.rotation;
            orientation.flip_horizontal
        } else {
            false
        };
        let source_width = decoder.width();
        let source_height = decoder.height();
        if source_width == 0 || source_height == 0 {
            return Err(MediaError::Backend(format!(
                "video {} reports an invalid zero-sized frame",
                path.display()
            )));
        }
        let display_source = rotation.display_dimensions(source_width, source_height);
        let display_width = max_width
            .unwrap_or(display_source.0)
            .min(display_source.0)
            .max(1);
        let display_height = u32::try_from(
            u64::from(display_source.1).saturating_mul(u64::from(display_width))
                / u64::from(display_source.0.max(1)),
        )
        .unwrap_or(display_source.1)
        .max(1);
        let (scaled_width, scaled_height) =
            rotation.encoded_dimensions(display_width, display_height);
        let target_pixel = if managed_source.is_some() {
            ffmpeg::format::Pixel::RGBA64LE
        } else {
            ffmpeg::format::Pixel::RGBA
        };
        let converter = if let Some(source) = &managed_source {
            if direct_yuv420_range(
                decoder.format(),
                (source_width, source_height),
                (scaled_width, scaled_height),
                rotation,
                flip_horizontal,
                source,
            )
            .is_some()
            {
                VideoConverter::Managed(None)
            } else {
                VideoConverter::Managed(Some(filter_graph(
                    path,
                    &decoder,
                    stream_time_base,
                    scaled_width,
                    scaled_height,
                    &source.description,
                    source.needs_native_planes(),
                )?))
            }
        } else {
            VideoConverter::Legacy(
                ffmpeg::software::scaling::Context::get(
                    decoder.format(),
                    source_width,
                    source_height,
                    target_pixel,
                    scaled_width,
                    scaled_height,
                    ffmpeg::software::scaling::Flags::BILINEAR,
                )
                .map_err(|error| {
                    media_error(path, "could not create video pixel converter", error)
                })?,
            )
        };

        Ok(Self {
            #[cfg(feature = "blood-smear")]
            smear: None,
            legacy_media: crate::locator::capture(),
            path: path.to_path_buf(),
            input,
            decoder,
            converter,
            managed_source,
            stream_index,
            stream_time_base,
            stream_start,
            fps,
            rotation,
            flip_horizontal,
            scaled_width,
            scaled_height,
            fallback_index: 0,
            pending: None,
            lookahead: None,
            continuation_at: None,
            eof_sent: false,
            seek_count: 0,
            stop: stop.cloned(),
            interruptible: stop.is_some(),
            s2,
            retaining: None,
            retain: BTreeSet::new(),
            retained: KeptFrames::default(),
            #[cfg(test)]
            probe: DecoderProbe::default(),
            #[cfg(test)]
            s4_window: 0,
            #[cfg(test)]
            s4_owner: crate::s4_d13::Owner::new(),
        })
    }

    pub(crate) fn decode_window<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        let timestamp = frame_to_global_timestamp(start, self.fps).saturating_add(
            stream_timestamp_to_global(self.stream_start, self.stream_time_base),
        );
        self.seek_to(timestamp, start)?;
        self.decode_from_cursor(start, end, cache)?;
        // PF1 S2c-5 (R39 item 4 (b), lead rulings of 2026-10-06): on the S-2
        // pair, a seek that landed on a key past the stream start whose first
        // frame presents after `start` (an open-GOP key: its leading frames
        // reference the GOP before) holds no frame for `start`. One seek to
        // just before that key's DTS decodes them from the earlier key; the
        // run then has no anchor (`retried`). Other demuxers keep one seek.
        let past = self.s2.first_frame.is_some_and(|grid| grid > start.0);
        let key = (self.s2.first)
            .filter(|(_, dts, key)| *key && dts.is_some_and(|dts| dts > self.stream_start));
        if let (true, true, Some((_, Some(dts), _))) = (self.s2.pair, past, key) {
            let earlier = stream_timestamp_to_global(dts.saturating_sub(1), self.stream_time_base);
            // Amendment R54: a refill keeps what the retried run decodes.
            self.retained.clear();
            self.seek_to(earlier, start)?;
            self.s2.retried = true;
            self.decode_from_cursor(start, end, cache)?;
        }
        Ok(())
    }

    /// Seek to the global `timestamp` for a window from `start`, and reset
    /// the decode state (a failed seek resets the decoder).
    fn seek_to(&mut self, timestamp: i64, start: TimeCode) -> Result<(), MediaError> {
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        if let Err(error) = self.input.seek(timestamp, ..timestamp) {
            // Amendment R43 (RS-1): the reader's interrupt ended the seek.
            #[cfg(test)]
            interrupt_seam::exited(&self.path, error);
            self.continuation_at = None;
            if self.stopped() {
                return Err(MediaError::Cancelled);
            }
            self.reset_continuation();
            return Err(media_error(&self.path, "video seek failed", error));
        }
        #[cfg(feature = "blood-smear")]
        if let Some(smear) = &mut self.smear {
            smear.reset();
        }
        self.decoder.flush();
        self.fallback_index = start.0;
        self.pending = None;
        self.lookahead = None;
        self.continuation_at = None;
        self.eof_sent = false;
        self.seek_count = self.seek_count.saturating_add(1);
        self.s2.seeked();
        #[cfg(test)]
        self.probe.on_seek();
        Ok(())
    }

    /// Continue directly from the prior window when it ended immediately
    /// before `start`. A discontinuity falls back to the deterministic seek
    /// path used by scrubbing.
    pub(crate) fn decode_window_sequential<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        if self.continuation_at != Some(start) {
            return self.decode_window(start, end, cache);
        }
        self.decode_from_cursor(start, end, cache)
    }

    /// MO4: whether `at` is so little past the cursor that decoding up to it
    /// is less work than looking for it again.
    pub(crate) fn is_near(&self, at: TimeCode) -> bool {
        const NEAR: i64 = 12;
        self.continuation_at
            .is_some_and(|next| (next.0..=next.0.saturating_add(NEAR)).contains(&at.0))
    }

    /// MO4: decode forward from the cursor to `at` and keep only that frame,
    /// as after a seek.
    pub(crate) fn decode_onward<T: DecoderFrame>(
        &mut self,
        at: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        self.decode_from_cursor(at, at, cache)
    }

    /// PF1 H-2: a reader asked this decoder to stop.
    fn stopped(&self) -> bool {
        let stop = self.stop.as_ref();
        stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire))
    }

    /// PF1 K-1 (review B F1): the (display) size every frame this decoder
    /// converts has, its orientation and proxy bound applied.
    pub(crate) fn frame_size(&self) -> (u32, u32) {
        (self.rotation).display_dimensions(self.scaled_width, self.scaled_height)
    }

    /// The source's own display size, orientation applied, before any
    /// scaling: the dimensions an aspect comparison needs (JA-1 S5a R6).
    pub(crate) fn source_display_size(&self) -> (u32, u32) {
        (self.rotation).display_dimensions(self.decoder.width(), self.decoder.height())
    }

    /// After the stream ended, the grid frame of the last decoded frame,
    /// which the decoder holds to every later window end (JA-1 S5a R4: a
    /// reader past the source's last frame must not take the hold for it).
    pub(crate) fn held_at_eof(&self) -> Option<i64> {
        self.pending
            .as_ref()
            .filter(|_| self.eof_sent)
            .map(|pending| pending.first_grid_frame)
    }

    /// Whether `start` continues directly from this decoder's prior sequential window.
    pub(crate) fn is_continuation(&self, start: TimeCode) -> bool {
        self.continuation_at == Some(start)
    }

    /// The seeks this decoder made (S2c-1: P-seek's `drag_seeks`).
    pub(crate) fn seek_count(&self) -> u64 {
        self.seek_count
    }

    /// PF1 S2c C-4: the witnesses' stop signal on a decoder opened without
    /// one (checked at packet and frame boundaries; R43's IO interrupt reads
    /// only the flag given to `open`).
    #[cfg(test)]
    pub(crate) fn set_stop(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) {
        self.stop = Some(stop);
    }

    /// PF1 S2c C-4: the fields §8 S-2 names, for the witnesses to compare.
    #[cfg(test)]
    pub(crate) fn state(&self) -> DecoderState {
        let frame = |f: &PendingVideoFrame| Retained {
            grid: f.first_grid_frame,
            pts: f.decoded.as_ref().and_then(|d| d.timestamp()),
            hash: f.decoded.as_ref().map_or(0, plane_hash),
        };
        DecoderState {
            pending: self.pending.as_ref().map(frame),
            lookahead: self.lookahead.as_ref().map(frame),
            continuation_at: self.continuation_at.map(|t| t.0),
            eof_sent: self.eof_sent,
            fallback_index: self.fallback_index,
            first_packet: self.probe.first_packet,
        }
    }

    #[cfg(test)]
    pub(crate) fn certified_chunks(&self) -> Vec<u64> {
        self.input.cached_chunks()
    }
    #[cfg(test)]
    pub(crate) fn buffer_certified_packet(&mut self) {
        let (_, packet) = self
            .input
            .packets()
            .find(|(stream, _)| stream.index() == self.stream_index)
            .unwrap();
        self.decoder.send_packet(&packet).unwrap();
        let mut cache = FrameCache::<crate::frame::WorkingFrame>::new(2);
        self.receive_frames(TimeCode::ZERO, TimeCode(100), &mut cache)
            .unwrap();
        let (_, packet) = self
            .input
            .packets()
            .find(|(stream, _)| stream.index() == self.stream_index)
            .unwrap();
        self.decoder.send_packet(&packet).unwrap();
    }
    #[cfg(test)]
    pub(crate) fn receive_certified_buffered(&mut self) -> Result<bool, MediaError> {
        let mut cache = FrameCache::<crate::frame::WorkingFrame>::new(2);
        self.receive_frames(TimeCode::ZERO, TimeCode::ZERO, &mut cache)
            .map(|_| cache.len() > 0)
    }
    #[cfg(test)]
    pub(crate) fn probe(&self) -> &DecoderProbe {
        &self.probe
    }

    #[cfg(test)]
    pub(crate) fn probe_mut(&mut self) -> &mut DecoderProbe {
        &mut self.probe
    }

    /// Raise the stop flag once `frames` more frames have been received.
    #[cfg(test)]
    pub(crate) fn arm_cancel_after(&mut self, frames: Option<u64>) {
        self.probe.cancel_at_received = frames.map(|n| self.probe.received + n);
    }

    /// Flip one bit of the held lookahead frame's luma (a corrupted retained frame).
    #[cfg(test)]
    pub(crate) fn corrupt_lookahead(&mut self) {
        if let Some(frame) = self.lookahead.as_mut().and_then(|f| f.decoded.as_mut()) {
            frame.data_mut(0)[0] ^= 1;
        }
    }

    /// The tightly packed decoded planes of the held frames, exactly the bytes
    /// `ffmpeg -f framehash` hashes (8-bit planar), for the independent oracle.
    #[cfg(test)]
    pub(crate) fn retained_planes(&self) -> [Option<Vec<u8>>; 2] {
        [&self.pending, &self.lookahead]
            .map(|f| f.as_ref().and_then(|f| f.decoded.as_ref()).map(plane_bytes))
    }

    /// The anchor of a raw `avformat_seek_file` target on the real context
    /// (the test-only seam for S-2's tick boundaries). Use on a scratch
    /// decoder: it moves the demuxer.
    #[cfg(test)]
    pub(crate) fn probe_anchor_at(&mut self, timestamp: i64) -> Option<Anchor> {
        self.input.seek(timestamp, ..timestamp).ok()?;
        let index = self.stream_index;
        let (_, packet) = self.input.packets().find(|(s, _)| s.index() == index)?;
        Some((packet.position(), packet.dts(), packet.is_key()))
    }

    /// Amendment R43 (RS-1): a failed or stopped window leaves no cursor, so
    /// the next window seeks (and flushes) rather than continuing from a
    /// read the interrupt may have cut short.
    fn decode_from_cursor<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        let result = self.decode_cursor(start, end, cache);
        match &result {
            Ok(()) => {}
            // S-2: a stopped run leaves no cursor; an error resets the decoder.
            Err(MediaError::Cancelled) => self.continuation_at = None,
            Err(_) => self.reset_continuation(),
        }
        result
    }

    /// PF1 S2c S-2: a paused target `t`, the reader's last produced frame
    /// being `from`. The decoder continues forward from `from` only inside
    /// S-2's domain (`may_continue`), and seeks as `decode_window` does
    /// otherwise or once a rule breaks mid-run (the frames are a fresh
    /// seek's either way). Cancellation is checked between produced frames.
    pub(crate) fn decode_paused<T: DecoderFrame>(
        &mut self,
        from: Option<i64>,
        t: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        self.s2.frame_checks = true;
        let result = self.paused(from, t, cache);
        self.s2.frame_checks = false;
        result
    }

    /// Amendment R53 [S2c]: a paused backward refill of the window
    /// [start, t]: only t is converted (into `cache`), and the decoded
    /// frames of [start, t) are kept for `convert_retained`. Amendment R54:
    /// the refill seeks and decodes exactly as a fresh paused seek to t
    /// (the same anchor, S2c-5's retry on its pair); the window keeps only
    /// the frames that decode produces in [start, t) (`kept_from`), never
    /// seeking earlier to fill it. A failure keeps none. Amendment R63
    /// [S2c] (F2): it keeps only the times in `retain`; the decode is the
    /// same, the other window frames drop as it passes them.
    pub(crate) fn decode_refill<T: DecoderFrame>(
        &mut self,
        (start, t): (TimeCode, TimeCode),
        retain: BTreeSet<i64>,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        #[cfg(test)]
        {
            self.s4_window += 1;
        }
        self.retained.clear();
        (self.retaining, self.retain) = (Some((start.0, t.0)), retain);
        let result = self.decode_paused(None, t, cache);
        self.retaining = None;
        self.retain.clear();
        if result.is_err() {
            self.retained.clear();
        }
        #[cfg(test)]
        if result.is_ok() {
            use crate::pf1_clock::{KEPT_BYTES, REFILLS, WINDOWS_FULL, add};
            add(REFILLS, 1);
            add(KEPT_BYTES, self.kept_bytes() as u64);
            if self.retained.is_empty() {
                add(WINDOWS_FULL, 1);
            }
        }
        result
    }

    /// MO4: decode `t` into `cache` for a clip playing backwards, and keep the
    /// decoded frames of [start, t) for `convert_retained`. One seek and one
    /// run through the frames then serve the whole window, where a seek for
    /// each frame would decode everything since the last key frame every time.
    pub(crate) fn decode_backward<T: DecoderFrame>(
        &mut self,
        (start, t): (TimeCode, TimeCode),
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        self.retained.clear();
        (self.retaining, self.retain) = (Some((start.0, t.0)), (start.0..t.0).collect());
        let result = self.decode_window(t, t, cache);
        self.retaining = None;
        self.retain.clear();
        if result.is_err() {
            self.retained.clear();
        }
        result
    }

    /// Whether `convert_retained` has the frame at `at`.
    pub(crate) fn keeps(&self, at: TimeCode) -> bool {
        self.retained.times().contains(&at.0)
    }

    /// Amendment R54 [S2c]: the first window time the last refill kept
    /// (`None`: it kept nothing).
    pub(crate) fn kept_from(&self) -> Option<i64> {
        self.retained.kept_from()
    }

    /// Amendment R54 (K-1): d, an upper bound on one decoded frame's
    /// bytes as the decoder keeps it: its pixel format's planes at the
    /// decoder's default buffer geometry (every plane's stride a multiple
    /// of 64 bytes, so the width is padded to 64 chroma samples; the height
    /// padded to 32 past H.264's two extra rows), or 8 bytes a pixel if the
    /// format is not known yet.
    pub(crate) fn decoded_frame_bytes(&self) -> usize {
        let padded = |n: u32, to: u32| n.div_ceil(to).saturating_mul(to);
        let (width, height) = (self.decoder.width(), self.decoder.height());
        if width == 0 || height == 0 {
            return 0;
        }
        let format = self.decoder.format();
        let shift = format
            .descriptor()
            .map_or(0, ffmpeg::format::pixel::Descriptor::log2_chroma_w);
        let width = padded(width, 64 << shift);
        let height = padded(height.saturating_add(2), 32);
        let planes = if format == ffmpeg::format::Pixel::None {
            0
        } else {
            let frame = ffmpeg::frame::Video::new(format, width, height);
            (0..frame.planes()).map(|i| frame.data(i).len()).sum()
        };
        match planes {
            0 => usize::try_from(u64::from(width) * u64::from(height) * 8).unwrap_or(usize::MAX),
            bytes => bytes,
        }
    }

    /// Amendment R53 [S2c]: the kept refill frame at `at`, converted, if
    /// the decoder keeps one (no decode, no seek; the cursor stays).
    /// Amendment R61: `at` leaves the frame's times. The managed converter
    /// takes the frame it is given (its buffers move into the graph), so a
    /// frame still kept for another time converts a copy, and its last time
    /// converts the frame itself, which releases it.
    pub(crate) fn convert_retained<T: DecoderFrame>(
        &mut self,
        at: i64,
    ) -> Option<Result<T, MediaError>> {
        let _access = match crate::locator::enter_retained(self.legacy_media.as_ref()) {
            Ok(access) => access,
            Err(error) => return Some(Err(error)),
        };
        if let Err(error) = self.check_certified() {
            return Some(Err(error));
        }
        let kept = self.retained.take(at)?;
        #[cfg(test)]
        {
            self.probe.converting_pts = kept.value.pts;
            self.probe.window_conversion = true;
        }
        let frame = if kept.times.is_empty() {
            self.convert::<T>(&kept.value.decoded, TimeCode(at))
        } else {
            let copy = kept.value.decoded.clone();
            self.convert::<T>(&copy, TimeCode(at))
        };
        #[cfg(test)]
        {
            self.probe.window_conversion = false;
        }
        self.retained.put_back(kept); // its grid frames not yet converted
        #[cfg(test)]
        let frame = match self.probe.fail_conversion.take_if(|time| *time == at) {
            Some(_) => Err(MediaError::Backend(format!(
                "injected: the conversion of kept {at} fails (Amendment R62)"
            ))),
            None => frame,
        };
        #[cfg(test)]
        if self.retained.is_empty() {
            crate::pf1_clock::add(crate::pf1_clock::WINDOWS_FULL, 1);
        }
        Some(frame)
    }

    /// The bytes of the decoded frames the decoder keeps (every plane's
    /// rows).
    pub(crate) fn kept_bytes(&self) -> usize {
        (self.retained.values())
            .map(|kept| {
                let frame = &kept.decoded;
                (0..frame.planes())
                    .map(|i| frame.data(i).len())
                    .sum::<usize>()
            })
            .sum()
    }

    /// Amendment R62's witness: the kept frame's conversion of `at` fails.
    #[cfg(test)]
    pub(crate) fn fail_conversion_at(&mut self, at: i64) {
        self.probe.fail_conversion = Some(at);
    }

    /// Exact grid coverage for successful-refill accounting (R75 D14), ascending.
    pub(crate) fn kept_times(&self) -> Vec<i64> {
        self.retained.times()
    }

    /// Amendment R57 [S2c]: the kept refill frames above `bound` go (a
    /// newer post's t′ is below them: they are never converted). Amendment
    /// R61: so do those below `low` (a continuation cut to fit K-3).
    pub(crate) fn discard_kept_outside(&mut self, keep: (i64, i64)) {
        self.retained.discard_outside(keep);
    }

    /// Amendment R53 [S2c]: the decoder decodes something else; its kept
    /// refill frames go.
    pub(crate) fn drop_retained(&mut self) {
        self.retained.clear();
    }

    /// Amendment R62 [S2c]: a reader's result came back (`ok`: it did not
    /// fail); a failure leaves nothing kept ([`KeptFrames::settle`]).
    pub(crate) fn settle_kept(&mut self, ok: bool) {
        self.retained.settle(ok);
    }

    fn paused<T: DecoderFrame>(
        &mut self,
        from: Option<i64>,
        t: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        if from.is_some_and(|c| self.may_continue(c, t.0)) {
            self.s2.continuing = true;
            let result = self.decode_from_cursor(t, t, cache);
            self.s2.continuing = false;
            if !std::mem::take(&mut self.s2.abandoned) {
                return result;
            }
            self.continuation_at = None;
        }
        self.decode_window(t, t, cache)?;
        if self.s2.retried {
            // S2c-5: a retried run has no anchor (rule 2 is not judged on
            // it, so no latch); the next paused frame seeks.
            return Ok(());
        }
        // Rule 2: the run's anchor, and the real seek's first packet must be it.
        let shadow = self.shadow_anchor(t, true);
        if shadow.is_some() && self.s2.first.is_some() && self.s2.first != shadow {
            self.s2.disabled = true;
        }
        self.s2.run = shadow;
        Ok(())
    }

    /// The frame the decoder last produced (its cursor), if it has one.
    pub(crate) fn cursor(&self) -> Option<i64> {
        self.continuation_at.map(|next| next.0.saturating_sub(1))
    }

    /// PF1 S2c S-2: does every rule hold for continuing from `c` to `t`?
    fn may_continue(&mut self, c: i64, t: i64) -> bool {
        let s2 = &self.s2;
        let held = !s2.disabled
            && s2.pair
            && s2.stream
            && self.continuation_at == Some(TimeCode(c.saturating_add(1)))
            && c < t
            && t <= c.saturating_add(12)
            && !s2.stamps_broken
            && s2.run.is_some()
            && s2.first == s2.run;
        held && self.shadow_anchor(TimeCode(t), false) == self.s2.run
    }

    /// PF1 S2c S-2 rule 1: A(t), the first packet of the selected stream
    /// after today's seek to `t` on the shadow context (`None`: unknown).
    fn shadow_anchor(&mut self, t: TimeCode, at_seek: bool) -> Option<Anchor> {
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref()).ok()?;
        #[cfg(test)]
        if matches!(
            self.s2.fault,
            Some(ShadowFault::Fails | ShadowFault::StreamMismatch)
        ) {
            return None;
        }
        if !(self.s2.pair && self.s2.stream) || self.s2.shadow_failed {
            return None;
        }
        if self.s2.shadow.is_none() {
            let opened = match (&self.stop, self.interruptible) {
                (Some(stop), true) => reader_input(&self.path, stop),
                _ => media_input(&self.path),
            };
            match opened {
                Ok(input) => self.s2.shadow = Some(input),
                // An interrupted open may succeed later; any other is final.
                Err(_) if self.stopped() => return None,
                Err(_) => {
                    self.s2.shadow_failed = true;
                    return None;
                }
            }
        }
        let timestamp = frame_to_global_timestamp(t, self.fps).saturating_add(
            stream_timestamp_to_global(self.stream_start, self.stream_time_base),
        );
        let shadow = self.s2.shadow.as_mut()?;
        shadow.seek(timestamp, ..timestamp).ok()?;
        // One read per turn (Amendment R43): an error ends the lookup.
        let anchor = loop {
            crate::locator::check().ok()?;
            let mut packet = ffmpeg::Packet::empty();
            packet.read(shadow).ok()?;
            if packet.stream() == self.stream_index {
                break (packet.position(), packet.dts(), packet.is_key());
            }
        };
        #[cfg(test)]
        let anchor = self.s2.faulted(anchor, at_seek);
        #[cfg(not(test))]
        let _ = at_seek;
        Some(anchor)
    }

    /// PF1 S2c S-2: the decoder resets (an error): no cursor, no run, and
    /// continuation is allowed again after the next seek.
    pub(crate) fn reset_continuation(&mut self) {
        self.continuation_at = None;
        (self.s2.run, self.s2.disabled) = (None, false);
    }

    /// PF1 S2c C-4: inject a shadow fault from now on.
    #[cfg(test)]
    pub(crate) fn fault_shadow(&mut self, fault: ShadowFault) {
        self.s2.fault = Some(fault);
    }

    /// PF1 S2c C-4: at the next seek, once, the shadow's anchor disagrees.
    #[cfg(test)]
    pub(crate) fn mismatch_once(&mut self) {
        self.s2.mismatch_once = true;
    }

    /// PF1 S2c C-4: the decoder meets this timestamp fault from now on.
    #[cfg(test)]
    pub(crate) fn tamper(&mut self, tamper: Tamper) {
        self.probe.tampers.push(tamper);
    }

    fn decode_cursor<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        if end < start {
            self.continuation_at = Some(start);
            return Ok(());
        }

        if self.apply_lookahead(start, end, cache)? {
            self.continuation_at = Some(TimeCode(end.0.saturating_add(1)));
            return Ok(());
        }

        loop {
            crate::locator::check()?;
            // Amendment R43 (RS-1): checked first, so no frame is taken
            // after a read the reader's interrupt ended.
            if self.stopped() {
                return Err(MediaError::Cancelled);
            }
            if self.receive_frames(start, end, cache)? {
                self.continuation_at = Some(TimeCode(end.0.saturating_add(1)));
                return Ok(());
            }
            if self.eof_sent {
                self.cache_pending_until(end.0.saturating_add(1), start, end, cache)?;
                self.continuation_at = Some(TimeCode(end.0.saturating_add(1)));
                return Ok(());
            }
            // PF1 S2c C-4: and before each read, so a stop raised while
            // decoded frames drained reads no further packet.
            if self.stopped() {
                return Err(MediaError::Cancelled);
            }
            // Amendment R43 (RS-1): one read per turn, not `packets()`,
            // whose iterator retries a failed read forever: an interrupted
            // read fails with `AVERROR_EXIT` until the flag clears, so the
            // flag's check above ends it. Other failures retry, as before.
            // A demuxer may report the interrupted read as the end: while
            // stopped, that is no end.
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) if !self.stopped() => {
                    #[cfg(feature = "blood-smear")]
                    if let Some(smear) = &mut self.smear {
                        smear.reset();
                        self.eof_sent = true;
                        continue;
                    }
                    self.decoder.send_eof().map_err(|error| {
                        media_error(&self.path, "video decoder flush failed", error)
                    })?;
                    self.eof_sent = true;
                    continue;
                }
                #[cfg_attr(not(test), allow(unused_variables))]
                Err(error) => {
                    #[cfg(test)]
                    interrupt_seam::exited(&self.path, error);
                    continue;
                }
            }
            if packet.stream() != self.stream_index {
                continue;
            }
            #[cfg(test)]
            self.probe.on_packet(&packet);
            // S-2 rule 2: the run's real first packet (its anchor).
            self.s2.on_packet(&packet);
            #[cfg(feature = "blood-smear")]
            if let Some(smear) = &mut self.smear {
                smear.send(&packet)?;
                continue;
            }
            self.decoder
                .send_packet(&packet)
                .map_err(|error| media_error(&self.path, "video decode failed", error))?;
        }
    }

    fn apply_lookahead<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<bool, MediaError> {
        let Some(next) = self.lookahead.take() else {
            return Ok(false);
        };
        self.accept_frame(next, start, end, cache)
    }

    fn next_picture(&mut self) -> Result<Option<(ffmpeg::frame::Video, Option<i64>)>, MediaError> {
        #[cfg(feature = "blood-smear")]
        if let Some(smear) = &mut self.smear {
            return Ok(smear
                .receive(
                    &self.path,
                    &self.decoder,
                    self.stream_time_base.denominator(),
                    self.stop.as_deref(),
                )?
                .map(|frame| {
                    let pts = frame.pts();
                    (frame, pts)
                }));
        }
        let mut decoded = ffmpeg::frame::Video::empty();
        if self.decoder.receive_frame(&mut decoded).is_err() {
            self.input.check()?;
            return Ok(None);
        }
        let timestamp = decoded.timestamp();
        Ok(Some((decoded, timestamp)))
    }

    fn receive_frames<T: DecoderFrame>(
        &mut self,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<bool, MediaError> {
        while let Some((decoded, timestamp)) = self.next_picture()? {
            self.input.video(&decoded)?;
            #[cfg(test)]
            crate::pf1_clock::add(crate::pf1_clock::DECODED, 1);
            // PF1 S2c C-4: test builds may inject a timestamp fault (`Tamper`).
            #[cfg(test)]
            let timestamp = self.probe.tampered(timestamp);
            let first_grid_frame = timestamp.map_or_else(
                || {
                    let index = self.fallback_index;
                    self.fallback_index = self.fallback_index.saturating_add(1);
                    index
                },
                |pts| {
                    timestamp_to_grid_ceil(
                        pts.saturating_sub(self.stream_start),
                        self.stream_time_base,
                        self.fps,
                    )
                },
            );
            self.s2.first_frame.get_or_insert(first_grid_frame);
            #[cfg(test)]
            self.probe
                .on_frame(first_grid_frame, timestamp, self.stop.as_ref());
            #[cfg(test)]
            if self.probe.check_between_frames
                && (self.stop.as_ref())
                    .is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire))
            {
                self.continuation_at = None;
                return Err(MediaError::Cancelled);
            }
            // PF1 S2c S-2: cancellation is checked between produced frames,
            // so frames already decoded and waiting are not drained.
            if self.s2.frame_checks && self.stopped() {
                self.continuation_at = None;
                return Err(MediaError::Cancelled);
            }
            // S-2 rule 3: a missing or repeated timestamp ends a running
            // continuation.
            if self.s2.on_frame(timestamp) {
                return Ok(true);
            }
            let next = PendingVideoFrame {
                #[cfg(test)]
                s4: self.s4_owner.as_ref().map(|o| o.register(&decoded, 0)),
                first_grid_frame,
                decoded: Some(decoded),
            };
            self.fallback_index = first_grid_frame.saturating_add(1);
            if self.accept_frame(next, start, end, cache)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn accept_frame<T: DecoderFrame>(
        &mut self,
        next: PendingVideoFrame,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<bool, MediaError> {
        if self.pending.is_some() {
            self.cache_pending_until(next.first_grid_frame, start, end, cache)?;
        }
        if next.first_grid_frame > end.0 && self.pending.is_some() {
            self.lookahead = Some(next);
            return Ok(true);
        }
        self.pending = Some(next);
        Ok(false)
    }

    fn cache_pending_until<T: DecoderFrame>(
        &mut self,
        next_grid_frame: i64,
        start: TimeCode,
        end: TimeCode,
        cache: &mut FrameCache<T>,
    ) -> Result<(), MediaError> {
        let Some(pending) = self.pending.as_mut() else {
            return Ok(());
        };
        let raw_last = next_grid_frame.saturating_sub(1);
        // Amendment R53 [S2c]: the part of the frame inside a refill's
        // window is kept, not converted (`convert_retained` converts it
        // later). Amendment R54: t's own decode runs from t's anchor, so
        // the window is what lands in [from, to); a frame shown only below
        // t is kept as the decoder's reference (moved, not copied: the
        // pending frame is replaced next), one also shown at t is copied.
        // Amendment R63 [S2c] (F2): only the times in `retain` (the window
        // less the ring's); a frame owing none is not kept.
        if let Some((from, to)) = self.retaining {
            let first = pending.first_grid_frame.max(from);
            let last = raw_last.min(to.saturating_sub(1));
            if first <= last {
                self.retained.cover(first);
            }
            let times: BTreeSet<i64> = (first..=last)
                .filter(|at| self.retain.contains(at))
                .collect();
            if !times.is_empty() {
                let pts = pending.decoded.as_ref().and_then(|d| d.timestamp());
                let below = raw_last < to;
                let decoded = if below {
                    pending.decoded.take()
                } else {
                    pending.decoded.clone()
                };
                let decoded = decoded.ok_or_else(|| {
                    MediaError::Backend("pending video frame has no pixels".to_owned())
                })?;
                #[cfg(test)]
                let s4 = self
                    .s4_owner
                    .as_ref()
                    .map(|o| o.register(&decoded, self.s4_window));
                #[cfg(test)]
                if below {
                    pending.s4.take();
                }
                self.retained.push(
                    times,
                    KeptFrame {
                        pts,
                        decoded,
                        #[cfg(test)]
                        _s4: s4,
                    },
                );
            }
            if first <= last && raw_last < to {
                return Ok(());
            }
        }
        let pending = self.pending.as_ref().expect("the pending frame");
        let first = pending.first_grid_frame.max(start.0);
        let last = raw_last.min(end.0);
        if first <= last {
            let decoded = pending
                .decoded
                .as_ref()
                .ok_or_else(|| MediaError::Backend("pending video frame has no pixels".to_owned()))?
                .clone();
            // The clone drops the timestamp; the tap records the frame's own.
            #[cfg(test)]
            {
                self.probe.converting_pts = pending.decoded.as_ref().and_then(|d| d.timestamp());
            }
            let texture = self.convert::<T>(&decoded, TimeCode(first))?;
            for index in first..=last {
                cache.insert(TimeCode(index), texture.clone());
            }
        }
        Ok(())
    }

    fn try_convert_direct<T: DecoderFrame>(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        #[cfg(test)] clock: (std::time::Instant, u64),
    ) -> Option<Result<T, MediaError>> {
        #[cfg(test)]
        let needs_rgba_tap = CONVERSION_TAP.with(std::cell::Cell::get) > 0
            || matches!(
                OUTPUT_FAULT.with(std::cell::Cell::get),
                Some(OutputFault::Conversion | OutputFault::WorkingFrame)
            );
        #[cfg(not(test))]
        let needs_rgba_tap = false;
        if needs_rgba_tap || !matches!(self.converter, VideoConverter::Managed(_)) {
            return None;
        }
        let direct = T::from_direct_yuv420(
            decoded,
            (self.scaled_width, self.scaled_height),
            self.rotation,
            self.flip_horizontal,
            self.managed_source.as_ref(),
        )?;
        let frame = match direct {
            Ok(frame) => frame,
            Err(error) => return Some(Err(error)),
        };
        #[cfg(test)]
        {
            self.probe.conversions += 1;
            self.probe.last_conversion = None;
            let done = std::time::Instant::now();
            let cpu = crate::pf1_clock::thread_cpu_ns().saturating_sub(clock.1);
            crate::pf1_clock::converted(
                self.probe.window_conversion,
                done - clock.0,
                std::time::Duration::ZERO,
                cpu,
            );
        }
        #[cfg(test)]
        let frame = {
            let mut frame = frame;
            if OUTPUT_FAULT.with(std::cell::Cell::get) == Some(OutputFault::Nan) {
                frame.poison_sample();
            }
            frame
        };
        Some(Ok(frame))
    }

    fn run_managed_graph(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        rgba: &mut ffmpeg::frame::Video,
    ) -> Result<(), MediaError> {
        let VideoConverter::Managed(graph_slot) = &mut self.converter else {
            unreachable!("run_managed_graph called for non-managed converter");
        };
        let graph = if let Some(graph) = graph_slot {
            graph
        } else {
            let source = self.managed_source.as_ref().ok_or_else(|| {
                MediaError::Backend(
                    "managed decoder output is missing source colour metadata".to_owned(),
                )
            })?;
            let built = filter_graph(
                &self.path,
                &self.decoder,
                self.stream_time_base,
                self.scaled_width,
                self.scaled_height,
                &source.description,
                source.needs_native_planes(),
            )?;
            graph_slot.insert(built)
        };
        {
            let mut source_context = graph.get("source").ok_or_else(|| {
                MediaError::Backend(format!(
                    "managed source filter disappeared for {}",
                    self.path.display()
                ))
            })?;
            let mut source = source_context.source();
            source.add(decoded).map_err(|error| {
                MediaError::Backend(format!(
                    "managed source frame submission failed for {}: {error}",
                    self.path.display()
                ))
            })?;
        }
        let mut sink_context = graph.get("sink").ok_or_else(|| {
            MediaError::Backend(format!(
                "managed sink filter disappeared for {}",
                self.path.display()
            ))
        })?;
        let mut sink = sink_context.sink();
        sink.frame(rgba).map_err(|error| {
            MediaError::Backend(format!(
                "managed colour conversion failed for {} (output={}): {error}",
                self.path.display(),
                if self
                    .managed_source
                    .as_ref()
                    .is_some_and(ManagedSource::needs_native_planes)
                {
                    "native planar"
                } else {
                    "rgba64le/full"
                }
            ))
        })
    }

    fn convert<T: DecoderFrame>(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        at: TimeCode,
    ) -> Result<T, MediaError> {
        let mut rgba = ffmpeg::frame::Video::empty();
        #[cfg(test)]
        {
            self.probe.converted += 1;
        }
        #[cfg(test)]
        let clock = (std::time::Instant::now(), crate::pf1_clock::thread_cpu_ns());
        if let Some(direct) = self.try_convert_direct(
            decoded,
            #[cfg(test)]
            clock,
        ) {
            return direct;
        }
        match &mut self.converter {
            VideoConverter::Legacy(scaler) => scaler
                .run(decoded, &mut rgba)
                .map_err(|error| media_error(&self.path, "video pixel conversion failed", error))?,
            VideoConverter::Managed(_) => self.run_managed_graph(decoded, &mut rgba)?,
        }
        #[cfg(test)]
        let clock = (
            clock.0,
            std::time::Instant::now(),
            crate::pf1_clock::thread_cpu_ns().saturating_sub(clock.1),
        );
        #[cfg(test)]
        if matches!(self.converter, VideoConverter::Managed(_))
            && rgba.format() == ffmpeg::format::Pixel::RGBA64LE
        {
            self.probe.tap_conversion(
                self.probe.converting_pts,
                &mut rgba,
                (self.scaled_width, self.scaled_height),
            );
        }
        let mut counts = InputCounts::default();
        let frame = T::from_filtered_frame(
            &rgba,
            self.scaled_width,
            self.scaled_height,
            self.rotation,
            self.flip_horizontal,
            self.managed_source.as_ref(),
            &mut counts,
        )
        .map_err(|mut error| {
            if let MediaError::ColorContextInvalid {
                location: Some(location),
                ..
            } = &mut error
            {
                location.frame = Some(at);
            }
            error
        })?;
        #[cfg(test)]
        crate::pf1_clock::converted(
            self.probe.window_conversion,
            clock.1 - clock.0,
            clock.1.elapsed(),
            clock.2,
        );
        #[cfg(test)]
        let frame = {
            let mut frame = frame;
            if OUTPUT_FAULT.with(std::cell::Cell::get) == Some(OutputFault::Nan) {
                frame.poison_sample();
            }
            frame
        };
        Ok(frame)
    }
}

/// PF1 S2c C-4: a decoded frame's visible plane bytes, tightly packed
/// (8-bit planar formats, as the witness fixtures are).
#[cfg(test)]
fn plane_bytes(frame: &ffmpeg::frame::Video) -> Vec<u8> {
    let mut bytes = Vec::new();
    for plane in 0..frame.planes() {
        let (width, height) = (frame.plane_width(plane), frame.plane_height(plane));
        let stride = frame.stride(plane);
        let data = frame.data(plane);
        for row in 0..height as usize {
            bytes.extend_from_slice(&data[row * stride..row * stride + width as usize]);
        }
    }
    bytes
}

#[cfg(test)]
fn plane_hash(frame: &ffmpeg::frame::Video) -> u64 {
    plane_bytes(frame)
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        })
}

fn read_plane(
    frame: &ffmpeg::frame::Video,
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
) -> Result<Vec<u8>, MediaError> {
    let row_bytes = usize::try_from(width)
        .unwrap_or_default()
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| MediaError::Backend("decoded frame row is too large".to_owned()))?;
    let height = usize::try_from(height).unwrap_or_default();
    let mut pixels = Vec::with_capacity(row_bytes.saturating_mul(height));
    let plane = frame.data(0);
    let stride = frame.stride(0);
    for row in 0..height {
        let start = row.saturating_mul(stride);
        let end = start.saturating_add(row_bytes);
        let source = plane.get(start..end).ok_or_else(|| {
            MediaError::Backend("decoded RGBA frame has an invalid stride".to_owned())
        })?;
        pixels.extend_from_slice(source);
    }
    Ok(pixels)
}

/// PF1 X-3: `read_plane` + flip + rotate + table lookup in one pass, raising
/// the error the unfused path would raise first.
fn fill_managed_plane(
    (plane, stride): (&[u8], usize),
    (width, height): (u32, u32),
    rotation: VideoRotation,
    flip_horizontal: bool,
    table: &TransferTable,
    source: &ManagedSource,
) -> Result<WorkingFrame, MediaError> {
    let (w, h) = (
        usize::try_from(width).unwrap_or_default(),
        usize::try_from(height).unwrap_or_default(),
    );
    let row_bytes = w
        .checked_mul(8)
        .ok_or_else(|| MediaError::Backend("decoded frame row is too large".to_owned()))?;
    for row in 0..h {
        let start = row.saturating_mul(stride);
        if plane.get(start..start.saturating_add(row_bytes)).is_none() {
            return Err(MediaError::Backend(
                "decoded RGBA frame has an invalid stride".to_owned(),
            ));
        }
    }
    let too_large = match (flip_horizontal, rotation) {
        (true, _) => "flipped frame is too large",
        (false, VideoRotation::None) => "managed source frame is too large",
        (false, _) => "rotated frame is too large",
    };
    let bytes = row_bytes
        .checked_mul(h)
        .ok_or_else(|| MediaError::Backend(too_large.to_owned()))?;
    let rgb = match table.entries() {
        Ok(rgb) => rgb,
        Err(_) if bytes == 0 => &[],
        Err((stage, error)) => {
            return Err(managed_pixel_error(
                *stage,
                &source.description,
                source.assumption,
                error,
            ));
        }
    };
    let alpha = alpha_table();
    let (out_width, out_height) = rotation.display_dimensions(width, height);
    let (out_w, out_h) = (
        usize::try_from(out_width).unwrap_or_default(),
        usize::try_from(out_height).unwrap_or_default(),
    );
    // Amendment R57 [S2c]: an unrotated, unflipped frame fills row-wise.
    let pixels = if rotation == VideoRotation::None && !flip_horizontal {
        fill_rows((plane, stride), (w, h), (rgb, alpha))
    } else {
        fill_fused(
            (plane, stride),
            (w, h),
            (out_w, out_h),
            (rotation, flip_horizontal),
            (rgb, alpha),
        )
    };
    Ok(WorkingFrame {
        width: out_width,
        height: out_height,
        pixels: Arc::new(pixels),
    })
}

/// PF1 X-3's fused loop: each output pixel's source pixel through the
/// rotation and flip, then the tables. `plane` holds `h` rows of `w`
/// pixels at `stride` (checked by the caller).
fn fill_fused(
    (plane, stride): (&[u8], usize),
    (w, h): (usize, usize),
    (out_w, out_h): (usize, usize),
    (rotation, flip_horizontal): (VideoRotation, bool),
    (rgb, alpha): (&[half::f16], &[half::f16]),
) -> Vec<half::f16> {
    let mut pixels = Vec::with_capacity(out_w.saturating_mul(out_h).saturating_mul(4));
    for oy in 0..out_h {
        for ox in 0..out_w {
            let (x, y) = match rotation {
                VideoRotation::None => (ox, oy),
                VideoRotation::Clockwise90 => (oy, h - 1 - ox),
                VideoRotation::HalfTurn => (w - 1 - ox, h - 1 - oy),
                VideoRotation::Clockwise270 => (w - 1 - oy, ox),
            };
            let x = if flip_horizontal { w - 1 - x } else { x };
            let at = y * stride + x * 8;
            let code =
                |i: usize| usize::from(u16::from_le_bytes([plane[at + i], plane[at + i + 1]]));
            pixels.extend([rgb[code(0)], rgb[code(2)], rgb[code(4)], alpha[code(6)]]);
        }
    }
    pixels
}

/// Amendment R57 [S2c]: the fused loop's output for an unrotated, unflipped
/// plane, row by row: the output allocated once, each row sliced once, each
/// pixel's codes read from its 8 bytes. `plane` holds `h` rows of `w` pixels
/// at `stride` (checked by the caller); the tables have 65,536 entries
/// whenever there is a pixel.
fn fill_rows(
    (plane, stride): (&[u8], usize),
    (w, h): (usize, usize),
    (rgb, alpha): (&[half::f16], &[half::f16]),
) -> Vec<half::f16> {
    type Table<'a> = &'a [half::f16; 65_536];
    let mut pixels = crate::frame::take_working_buffer(w.saturating_mul(h).saturating_mul(4));
    let (Ok(rgb), Ok(alpha)) = (Table::try_from(rgb), Table::try_from(alpha)) else {
        return pixels; // no pixel: a failed table is only taken for an empty frame
    };
    if w == 0 {
        return pixels;
    }
    let row_bytes = w * 8;
    let workers = conversion_worker_count(w.saturating_mul(h));
    let process_band = |y_start: usize, band: &mut [half::f16]| {
        for (local_y, out) in band.chunks_exact_mut(w * 4).enumerate() {
            let start = (y_start + local_y) * stride;
            let row = &plane[start..start + row_bytes];
            for (px, out) in row
                .as_chunks::<8>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                let code = |i: usize| usize::from(u16::from_le_bytes([px[i], px[i + 1]]));
                *out = [rgb[code(0)], rgb[code(2)], rgb[code(4)], alpha[code(6)]];
            }
        }
    };
    if workers <= 1 {
        process_band(0, &mut pixels);
    } else {
        let rows_per_chunk = h.div_ceil(workers).max(1);
        let chunk_elems = rows_per_chunk * w * 4;
        std::thread::scope(|scope| {
            for (idx, band) in pixels.chunks_mut(chunk_elems).enumerate() {
                let y_start = idx * rows_per_chunk;
                scope.spawn(move || process_band(y_start, band));
            }
        });
    }
    pixels
}

fn rotate_bytes(
    rotation: VideoRotation,
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    pixels: Vec<u8>,
) -> Result<(u32, u32, Vec<u8>), MediaError> {
    if rotation == VideoRotation::None {
        return Ok((width, height, pixels));
    }
    let expected = usize::try_from(width)
        .unwrap_or_default()
        .checked_mul(usize::try_from(height).unwrap_or_default())
        .and_then(|value| value.checked_mul(bytes_per_pixel))
        .ok_or_else(|| MediaError::Backend("rotated frame is too large".to_owned()))?;
    if pixels.len() != expected {
        return Err(MediaError::Backend(
            "decoded frame size does not match its dimensions".to_owned(),
        ));
    }
    let (output_width, output_height) = rotation.display_dimensions(width, height);
    let mut rotated = vec![0_u8; expected];
    for output_y in 0..output_height {
        for output_x in 0..output_width {
            let (source_x, source_y) = match rotation {
                VideoRotation::Clockwise90 => (output_y, height - 1 - output_x),
                VideoRotation::HalfTurn => (width - 1 - output_x, height - 1 - output_y),
                VideoRotation::Clockwise270 => (width - 1 - output_y, output_x),
                VideoRotation::None => (output_x, output_y),
            };
            let source = usize::try_from(source_y)
                .unwrap_or_default()
                .saturating_mul(usize::try_from(width).unwrap_or_default())
                .saturating_add(usize::try_from(source_x).unwrap_or_default())
                .saturating_mul(bytes_per_pixel);
            let destination = usize::try_from(output_y)
                .unwrap_or_default()
                .saturating_mul(usize::try_from(output_width).unwrap_or_default())
                .saturating_add(usize::try_from(output_x).unwrap_or_default())
                .saturating_mul(bytes_per_pixel);
            rotated[destination..destination + bytes_per_pixel]
                .copy_from_slice(&pixels[source..source + bytes_per_pixel]);
        }
    }
    Ok((output_width, output_height, rotated))
}

/// Mirror a stored-pixel buffer left-right (MO1 R7, EXIF 2/4/5/7), or pass
/// it through untouched when the orientation needs no flip.
fn flip_optional(
    flip_horizontal: bool,
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    pixels: Vec<u8>,
) -> Result<Vec<u8>, MediaError> {
    if !flip_horizontal {
        return Ok(pixels);
    }
    let row_bytes = usize::try_from(width)
        .unwrap_or_default()
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| MediaError::Backend("flipped frame is too large".to_owned()))?;
    let expected = row_bytes
        .checked_mul(usize::try_from(height).unwrap_or_default())
        .ok_or_else(|| MediaError::Backend("flipped frame is too large".to_owned()))?;
    if pixels.len() != expected {
        return Err(MediaError::Backend(
            "decoded frame size does not match its dimensions".to_owned(),
        ));
    }
    let mut flipped = vec![0_u8; expected];
    for row in 0..usize::try_from(height).unwrap_or_default() {
        for column in 0..usize::try_from(width).unwrap_or_default() {
            let source = row
                .saturating_mul(row_bytes)
                .saturating_add(column.saturating_mul(bytes_per_pixel));
            let mirror = usize::try_from(width)
                .unwrap_or_default()
                .saturating_sub(1)
                .saturating_sub(column);
            let destination = row
                .saturating_mul(row_bytes)
                .saturating_add(mirror.saturating_mul(bytes_per_pixel));
            flipped[destination..destination + bytes_per_pixel]
                .copy_from_slice(&pixels[source..source + bytes_per_pixel]);
        }
    }
    Ok(flipped)
}

pub(crate) fn thumbnail(
    path: &Path,
    fps: Rational,
    at: TimeCode,
    max_width: u32,
) -> Result<RgbaImage, MediaError> {
    let mut decoder = VideoDecoder::open_scaled(path, fps, Some(max_width.max(1)))?;
    let mut cache: FrameCache<FrameTexture> = FrameCache::new(2);
    decoder.decode_window(at, at, &mut cache)?;
    let frame = cache
        .frame_at_or_before(at)
        .ok_or_else(|| MediaError::Backend(format!("no video frame decoded at {at}")))?;
    // The cache held the other reference; with it gone the pixels move out.
    drop(cache);
    Ok(RgbaImage {
        width: frame.width,
        height: frame.height,
        pixels: Arc::try_unwrap(frame.rgba).unwrap_or_else(|shared| (*shared).clone()),
    })
}

pub(crate) fn normalized_start(start: i64) -> i64 {
    if start < -1_000_000_000_000 { 0 } else { start }
}

/// MO1 R7: stills over 8192 px on either axis are refused at probe (named
/// limit, typed refusal) — a larger still would blow the texture budget the
/// hold path pins by decoding once.
pub(crate) const MAX_STILL_DIMENSION: u32 = 8192;

/// MO1 R7: the still-image codec set — PNG and JPEG, per the design's
/// parenthetical. Other image codecs probe exactly as before (video).
pub(crate) fn is_still_image_codec(id: ffmpeg::codec::Id) -> bool {
    matches!(id, ffmpeg::codec::Id::PNG | ffmpeg::codec::Id::MJPEG)
}

pub(crate) fn backend(error: impl std::fmt::Display) -> MediaError {
    MediaError::Backend(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::classify_source_with_assumption;
    use std::time::Duration;

    #[test]
    fn s4_transient_third_decoder_must_latch() {
        let workload = crate::perf_fixtures::cuts((64, 64), 60, 1, 60, 1);
        let ledger = crate::s4_d13::Ledger::new(1);
        crate::s4_d13::START.with_borrow_mut(|slot| *slot = Some(Arc::clone(&ledger)));
        let decoders: Vec<_> = (0..3)
            .map(|_| VideoDecoder::open(workload.1[0].0.path(), workload.0.fps).unwrap())
            .collect();
        crate::s4_d13::START.with_borrow_mut(|slot| *slot = None);
        drop(decoders);
        assert!(ledger.closed());
        assert!(std::panic::catch_unwind(|| ledger.snapshot()).is_err());
    }

    #[test]
    fn s4_sync_decoder_thread_cap() {
        let workload = crate::perf_fixtures::cuts((64, 64), 60, 1, 60, 1);
        for p in [1, 2, 3, 20] {
            S4_PARALLELISM.set(std::num::NonZeroUsize::new(p));
            let decoder = VideoDecoder::open(workload.1[0].0.path(), workload.0.fps).unwrap();
            assert_eq!(decoder.decoder.threading().count, p.min(16), "P={p}");
            assert!(
                decoder.stop.is_none(),
                "synchronous open, outside the reader pool"
            );
        }
        S4_PARALLELISM.set(None);
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one real-stream and native-metadata import witness"
    )]
    fn unlisted_stream_colour_tags_import_as_unknown() {
        crate::initialize_ffmpeg().expect("FFmpeg initializes");
        let directory = crate::test_support::TempDirectory::new("unlisted-colour-import");
        let source = directory.path("source.avi");
        let path = directory.path("unlisted.avi");
        // AVI carries no colour description of its own and is in the shipping
        // demuxer set (MPEG-TS is not, MS1), so the tags read back come from the
        // H.264 VUI alone.
        crate::test_support::run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=gray:size=32x32:rate=25:duration=0.64",
                "-frames:v",
                "16",
                "-an",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-bf",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "1",
                "-color_trc",
                "1",
                "-colorspace",
                "1",
                "-color_range",
                "1",
                "-f",
                "avi",
            ],
            &source,
        );
        for (primaries, constructed) in [(3, false), (13, false), (99, false), (99, true)] {
            // Rewrite VUI metadata after encoding so the encoder's colour
            // conversion cannot reject or normalize the unlisted values.
            let filter = format!(
                "h264_metadata=colour_primaries={primaries}:transfer_characteristics=3:matrix_coefficients=3"
            );
            crate::test_support::run_ffmpeg(
                &[
                    std::ffi::OsStr::new("-i"),
                    source.as_os_str(),
                    std::ffi::OsStr::new("-c:v"),
                    std::ffi::OsStr::new("copy"),
                    std::ffi::OsStr::new("-bsf:v"),
                    std::ffi::OsStr::new(&filter),
                    std::ffi::OsStr::new("-f"),
                    std::ffi::OsStr::new("avi"),
                ],
                &path,
            );
            let mut asset =
                probe_path(&path, AssetId(1)).expect("unlisted tags must not prevent import");
            if constructed {
                // Some codecs normalize reserved values. Construct all four
                // native fields to prove the open numeric boundary directly.
                let input = media_input(&source).unwrap();
                let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
                let context =
                    ffmpeg::codec::context::Context::from_parameters(stream.parameters()).unwrap();
                let mut decoder = context.decoder().video().unwrap();
                crate::owned_io::set_decoder_colour_numbers_for_test(&mut decoder, [99; 4]);
                assert_eq!(
                    crate::owned_io::decoder_colour_numbers(&decoder),
                    (99, 99, 99, 99)
                );
                asset.color_description =
                    color_description_from_decoder(&decoder, Some(ffmpeg::format::Pixel::YUV420P));
            }
            assert_eq!(
                asset.color_description.primaries,
                ColorPrimaries::Unknown,
                "tag {primaries}"
            );
            assert_eq!(asset.color_description.transfer, ColorTransfer::Unknown);
            assert_eq!(asset.color_description.matrix, ColorMatrix::Unknown);
            assert_eq!(
                asset.color_description.range,
                if constructed {
                    ColorRange::Unknown
                } else {
                    ColorRange::Limited
                }
            );
            assert_eq!(
                asset.color_description.provenance,
                if constructed {
                    ColorProvenance::Inferred
                } else {
                    ColorProvenance::StreamMetadata
                }
            );
            assert_eq!(
                asset.color_description.confidence_basis_points,
                if constructed { 2_000 } else { 4_000 }
            );
            let mut document = kinewright_core::Document::default();
            kinewright_core::Operation::AddAsset { asset }
                .apply(&mut document)
                .expect("the probed clip imports into the media pool");
            assert_eq!(document.media_pool.len(), 1);
            let encoded = serde_json::to_vec(&document).unwrap();
            assert_eq!(
                serde_json::from_slice::<kinewright_core::Document>(&encoded).unwrap(),
                document
            );
        }
    }

    #[test]
    fn ffmpeg_colour_numbers_map_known_and_unlisted_values() {
        assert_eq!(
            map_color_primaries(ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_BT709 as u32),
            ColorPrimaries::Bt709
        );
        assert_eq!(
            map_color_primaries(ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_SMPTE431 as u32),
            ColorPrimaries::DciP3
        );
        assert_eq!(
            map_color_primaries(ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_SMPTE428 as u32),
            ColorPrimaries::Smpte428
        );
        assert_eq!(
            map_color_primaries(ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_EBU3213 as u32),
            ColorPrimaries::Ebu3213
        );
        assert_eq!(
            map_color_primaries(ffmpeg::ffi::AVColorPrimaries::AVCOL_PRI_UNSPECIFIED as u32),
            ColorPrimaries::Unknown
        );

        assert_eq!(
            map_color_transfer(ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709 as u32),
            ColorTransfer::Bt709
        );
        assert_eq!(
            map_color_transfer(
                ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1 as u32
            ),
            ColorTransfer::Srgb
        );
        assert_eq!(
            map_color_transfer(
                ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT2020_10 as u32
            ),
            ColorTransfer::Bt2020Ten
        );
        assert_eq!(
            map_color_transfer(
                ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE428 as u32
            ),
            ColorTransfer::Smpte428
        );
        assert_eq!(
            map_color_transfer(
                ffmpeg::ffi::AVColorTransferCharacteristic::AVCOL_TRC_UNSPECIFIED as u32
            ),
            ColorTransfer::Unknown
        );

        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_RGB as u32),
            ColorMatrix::Rgb
        );
        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_BT2020_NCL as u32),
            ColorMatrix::Bt2020Ncl
        );
        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_FCC as u32),
            ColorMatrix::Fcc
        );
        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_BT470BG as u32),
            ColorMatrix::Bt470Bg
        );
        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_IPT_C2 as u32),
            ColorMatrix::IptC2
        );
        assert_eq!(
            map_color_matrix(ffmpeg::ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED as u32),
            ColorMatrix::Unknown
        );

        assert_eq!(
            map_color_range(ffmpeg::ffi::AVColorRange::AVCOL_RANGE_MPEG as u32),
            ColorRange::Limited
        );
        assert_eq!(
            map_color_range(ffmpeg::ffi::AVColorRange::AVCOL_RANGE_JPEG as u32),
            ColorRange::Full
        );
        assert_eq!(
            map_color_range(ffmpeg::ffi::AVColorRange::AVCOL_RANGE_UNSPECIFIED as u32),
            ColorRange::Unknown
        );
        for number in [99, u32::MAX] {
            assert_eq!(map_color_primaries(number), ColorPrimaries::Unknown);
            assert_eq!(map_color_transfer(number), ColorTransfer::Unknown);
            assert_eq!(map_color_matrix(number), ColorMatrix::Unknown);
            assert_eq!(map_color_range(number), ColorRange::Unknown);
        }
    }

    #[test]
    fn common_pixel_formats_map_to_component_depth() {
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::YUV420P),
            ColorBitDepth::Eight
        );
        for pixel in [
            ffmpeg::format::Pixel::YUYV422,
            ffmpeg::format::Pixel::UYVY422,
            ffmpeg::format::Pixel::NV16,
            ffmpeg::format::Pixel::GBRP,
            ffmpeg::format::Pixel::YUVA420P,
            ffmpeg::format::Pixel::GBRAP,
            ffmpeg::format::Pixel::YUVJ440P,
        ] {
            assert_eq!(bit_depth_from_pixel(pixel), ColorBitDepth::Eight);
        }
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::YUV420P9LE),
            ColorBitDepth::Integer(9)
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::YUV420P10LE),
            ColorBitDepth::Ten
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::P010LE),
            ColorBitDepth::Ten
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::YUV420P12LE),
            ColorBitDepth::Twelve
        );
        for pixel in [
            ffmpeg::format::Pixel::YUV440P12LE,
            ffmpeg::format::Pixel::YUVA422P12LE,
            ffmpeg::format::Pixel::YUVA444P12LE,
            ffmpeg::format::Pixel::GBRAP12LE,
        ] {
            assert_eq!(bit_depth_from_pixel(pixel), ColorBitDepth::Twelve);
        }
        for pixel in [
            ffmpeg::format::Pixel::YUV422P14LE,
            ffmpeg::format::Pixel::GBRAP14LE,
        ] {
            assert_eq!(bit_depth_from_pixel(pixel), ColorBitDepth::Integer(14));
        }
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::RGBA64LE),
            ColorBitDepth::Sixteen
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::GBRPF32LE),
            ColorBitDepth::Float32
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::None),
            ColorBitDepth::Unknown
        );
        assert_eq!(
            bit_depth_from_pixel(ffmpeg::format::Pixel::RGB565LE),
            ColorBitDepth::Unknown,
            "packed total-pixel widths must not be mistaken for component depth"
        );
    }

    #[test]
    fn ffmpeg_grayscale_descriptors_have_explicit_component_depths() {
        let cases = [
            (ffmpeg::format::Pixel::GRAY8, "gray", ColorBitDepth::Eight),
            (
                ffmpeg::format::Pixel::GRAY9BE,
                "gray9be",
                ColorBitDepth::Integer(9),
            ),
            (
                ffmpeg::format::Pixel::GRAY9LE,
                "gray9le",
                ColorBitDepth::Integer(9),
            ),
            (
                ffmpeg::format::Pixel::GRAY10BE,
                "gray10be",
                ColorBitDepth::Ten,
            ),
            (
                ffmpeg::format::Pixel::GRAY10LE,
                "gray10le",
                ColorBitDepth::Ten,
            ),
            (
                ffmpeg::format::Pixel::GRAY12BE,
                "gray12be",
                ColorBitDepth::Twelve,
            ),
            (
                ffmpeg::format::Pixel::GRAY12LE,
                "gray12le",
                ColorBitDepth::Twelve,
            ),
            (
                ffmpeg::format::Pixel::GRAY14BE,
                "gray14be",
                ColorBitDepth::Integer(14),
            ),
            (
                ffmpeg::format::Pixel::GRAY14LE,
                "gray14le",
                ColorBitDepth::Integer(14),
            ),
            (
                ffmpeg::format::Pixel::GRAY16BE,
                "gray16be",
                ColorBitDepth::Sixteen,
            ),
            (
                ffmpeg::format::Pixel::GRAY16LE,
                "gray16le",
                ColorBitDepth::Sixteen,
            ),
            (ffmpeg::format::Pixel::YA8, "ya8", ColorBitDepth::Eight),
            (
                ffmpeg::format::Pixel::YA16BE,
                "ya16be",
                ColorBitDepth::Sixteen,
            ),
            (
                ffmpeg::format::Pixel::YA16LE,
                "ya16le",
                ColorBitDepth::Sixteen,
            ),
        ];

        for (pixel, expected_name, expected_depth) in cases {
            let descriptor = pixel
                .descriptor()
                .expect("FFmpeg should expose the grayscale descriptor");
            assert_eq!(
                descriptor.name(),
                expected_name,
                "the regression must track FFmpeg's actual descriptor name"
            );
            assert_eq!(bit_depth_from_pixel(pixel), expected_depth);
        }
    }

    #[test]
    fn probe_infers_actual_ffmpeg_grayscale_integer_depths() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-grayscale-depths");
        let cases = [
            ("gray", ColorBitDepth::Eight),
            ("gray9le", ColorBitDepth::Integer(9)),
            ("gray10le", ColorBitDepth::Ten),
            ("gray12le", ColorBitDepth::Twelve),
            ("gray14le", ColorBitDepth::Integer(14)),
            ("gray16le", ColorBitDepth::Sixteen),
        ];

        for (pixel_format, expected_depth) in cases {
            let path = directory.path(&format!("{pixel_format}.nut"));
            let arguments = vec![
                "-f".to_owned(),
                "lavfi".to_owned(),
                "-i".to_owned(),
                "color=c=gray:size=4x1:rate=1:duration=1".to_owned(),
                "-vf".to_owned(),
                format!("format={pixel_format}"),
                "-frames:v".to_owned(),
                "1".to_owned(),
                "-an".to_owned(),
                "-c:v".to_owned(),
                "rawvideo".to_owned(),
                "-pix_fmt".to_owned(),
                pixel_format.to_owned(),
            ];
            crate::test_support::run_ffmpeg(&arguments, &path);

            let asset = probe_path(&path, AssetId(1))
                .unwrap_or_else(|error| panic!("{pixel_format} should probe: {error}"));
            assert_eq!(
                asset.color_description.bit_depth, expected_depth,
                "production probe should classify {pixel_format} from its decoded frame"
            );
        }
    }

    #[test]
    fn probe_infers_gbrp_depth_from_first_decoded_frame() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-gbrp-depth");
        let path = directory.path("gbrp.nut");
        crate::test_support::run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=gray:size=4x1:rate=1:duration=1",
                "-vf",
                "format=gbrp",
                "-frames:v",
                "1",
                "-an",
                "-c:v",
                "rawvideo",
                "-pix_fmt",
                "gbrp",
            ],
            &path,
        );

        let asset = probe_path(&path, AssetId(1)).expect("generated gbrp should probe");
        assert_eq!(asset.color_description.bit_depth, ColorBitDepth::Eight);
    }

    #[test]
    fn unsupported_decoder_format_has_a_stable_recovery_code() {
        let error = unsupported_decoder_format(
            Path::new("/tmp/source.mov"),
            ffmpeg::format::Pixel::None,
            Some(10),
            None,
            "decoder pixel format is unresolved",
        );
        assert_eq!(error.recovery_code(), Some("unsupported_decoder_format"));
        match error {
            MediaError::UnsupportedDecoderFormat {
                path,
                format,
                declared_bit_depth,
                decoder_bit_depth,
                reason,
            } => {
                assert_eq!(path.as_ref(), Path::new("/tmp/source.mov"));
                assert_eq!(format, "unknown");
                assert_eq!(declared_bit_depth, Some(10));
                assert_eq!(decoder_bit_depth, None);
                assert!(reason.contains("unresolved"));
            }
            other => panic!("expected structured decoder error, got {other:?}"),
        }
    }

    #[test]
    fn color_confidence_measures_partial_metadata_coverage() {
        let unknown_primaries = ColorPrimaries::Unknown;
        let unknown_transfer = ColorTransfer::Unknown;
        let unknown_matrix = ColorMatrix::Unknown;
        let unknown_range = ColorRange::Unknown;
        let unknown_depth = ColorBitDepth::Unknown;
        assert_eq!(
            color_metadata_coverage(
                &unknown_primaries,
                &unknown_transfer,
                &unknown_matrix,
                &unknown_range,
                &unknown_depth,
            ),
            (ColorProvenance::Unknown, 0)
        );

        let eight_bit = ColorBitDepth::Eight;
        assert_eq!(
            color_metadata_coverage(
                &unknown_primaries,
                &unknown_transfer,
                &unknown_matrix,
                &unknown_range,
                &eight_bit,
            ),
            (ColorProvenance::Inferred, 2_000)
        );

        let bt709_primaries = ColorPrimaries::Bt709;
        assert_eq!(
            color_metadata_coverage(
                &bt709_primaries,
                &unknown_transfer,
                &unknown_matrix,
                &unknown_range,
                &unknown_depth,
            ),
            (ColorProvenance::StreamMetadata, 2_000)
        );
        assert_eq!(
            color_metadata_coverage(
                &bt709_primaries,
                &unknown_transfer,
                &unknown_matrix,
                &unknown_range,
                &eight_bit,
            ),
            (ColorProvenance::StreamMetadata, 4_000)
        );

        assert_eq!(
            color_metadata_coverage(
                &bt709_primaries,
                &ColorTransfer::Bt709,
                &ColorMatrix::Bt709,
                &ColorRange::Limited,
                &eight_bit,
            ),
            (ColorProvenance::StreamMetadata, 10_000)
        );
    }

    /// Generate a one-frame still with lavfi (`color` source, PNG or MJPEG).
    fn still_fixture(
        directory: &crate::test_support::TempDirectory,
        name: &str,
        source: &str,
        codec: &str,
    ) -> std::path::PathBuf {
        let path = directory.path(name);
        crate::test_support::run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                source,
                "-frames:v",
                "1",
                "-c:v",
                codec,
                "-an",
            ],
            &path,
        );
        path
    }

    /// Table-free CRC-32 (ISO 3309) for hand-built PNG chunks.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                let mask = crc & 1;
                crc >>= 1;
                if mask == 1 {
                    crc ^= 0xEDB8_8320;
                }
            }
        }
        !crc
    }

    pub(super) fn png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        chunk.extend_from_slice(&kind);
        chunk.extend_from_slice(data);
        let mut check = kind.to_vec();
        check.extend_from_slice(data);
        chunk.extend_from_slice(&crc32(&check).to_be_bytes());
        chunk
    }

    /// Insert `chunk` after IHDR in the PNG at `path`, in place.
    pub(super) fn insert_png_chunk_after_ihdr(path: &std::path::Path, chunk: &[u8]) {
        let bytes = std::fs::read(path).expect("fixture PNG should read");
        assert_eq!(&bytes[12..16], b"IHDR", "fixture must be a PNG");
        let mut out = bytes[..33].to_vec();
        out.extend_from_slice(chunk);
        out.extend_from_slice(&bytes[33..]);
        std::fs::write(path, out).expect("chunked PNG should write");
    }

    /// Minimal little-endian TIFF header with IFD0 carrying Orientation.
    pub(super) fn tiff_orientation(orientation: u8) -> Vec<u8> {
        let mut header = b"II*\0\x08\0\0\0".to_vec();
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&0x0112_u16.to_le_bytes());
        header.extend_from_slice(&3_u16.to_le_bytes());
        header.extend_from_slice(&1_u32.to_le_bytes());
        header.extend_from_slice(&[orientation, 0, 0, 0]);
        header.extend_from_slice(&0_u32.to_le_bytes());
        header
    }

    /// Inject a JPEG APP1 EXIF orientation segment after SOI, in place.
    fn inject_jpeg_orientation(path: &std::path::Path, orientation: u8) {
        let bytes = std::fs::read(path).expect("fixture JPEG should read");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "fixture must be a JPEG");
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff_orientation(orientation));
        let mut out = bytes[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&bytes[2..]);
        std::fs::write(path, out).expect("oriented JPEG should write");
    }

    /// MO1 R7: PNG and JPEG stills probe as `Image` with nominal fps and a
    /// one-frame duration; untagged files carry `unknown()` colour (the
    /// decoder's GBR-matrix / full-range defaults are pixel-format facts,
    /// not file tagging).
    #[test]
    fn probe_classifies_png_and_jpeg_stills() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-stills");
        let png = still_fixture(
            &directory,
            "red.png",
            "color=c=red:size=64x36:rate=1:duration=1",
            "png",
        );
        let jpeg = still_fixture(
            &directory,
            "blue.jpg",
            "color=c=blue:size=64x36:rate=1:duration=1",
            "mjpeg",
        );

        for path in [&png, &jpeg] {
            let asset = probe_path(path, AssetId(1))
                .unwrap_or_else(|error| panic!("{} should probe: {error}", path.display()));
            assert_eq!(asset.kind, MediaKind::Image, "{}", path.display());
            assert_eq!(asset.fps, Rational::default(), "{}", path.display());
            assert_eq!(asset.duration, TimeCode(1), "{}", path.display());
            assert_eq!(asset.resolution, Some((64, 36)), "{}", path.display());
            // G3: untagged stills keep the decoder-known range and matrix
            // (never reset to fully unknown) — the unknown primaries still
            // route them into the incident path, while the kept fields let
            // the recovery refuse honestly instead of crushing.
            let description = &asset.color_description;
            assert_eq!(description.primaries, ColorPrimaries::Unknown);
            assert_eq!(description.transfer, ColorTransfer::Unknown);
            assert_eq!(description.range, ColorRange::Full, "{}", path.display());
            assert_eq!(
                description.bit_depth,
                ColorBitDepth::Eight,
                "{}",
                path.display()
            );
            let expected_matrix = if path == &png {
                ColorMatrix::Rgb
            } else {
                ColorMatrix::Bt470Bg
            };
            assert_eq!(description.matrix, expected_matrix, "{}", path.display());
            assert_ne!(
                asset.color_description,
                ColorDescription::unknown(),
                "untagged {} must keep its decoder-known fields",
                path.display()
            );
        }
    }

    /// MO1 R7: a tagged still keeps the decoder description exactly as
    /// video does — and untagged stills keep their decoder-known fields.
    #[test]
    fn probe_takes_decoder_colorimetry_for_tagged_stills() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-tagged-still");
        let path = still_fixture(
            &directory,
            "red.png",
            "color=c=red:size=64x36:rate=1:duration=1",
            "png",
        );
        insert_png_chunk_after_ihdr(&path, &png_chunk(*b"sRGB", &[0]));

        let asset = probe_path(&path, AssetId(1)).expect("tagged still should probe");
        assert_eq!(asset.kind, MediaKind::Image);
        assert_eq!(asset.color_description.primaries, ColorPrimaries::Bt709);
        assert_eq!(asset.color_description.transfer, ColorTransfer::Srgb);
        assert_ne!(asset.color_description, ColorDescription::unknown());
    }

    /// MO1 R7: stills over 8192 px on either axis are refused at probe with
    /// the named limit and a recovery; 8192 itself probes.
    #[test]
    fn probe_refuses_stills_over_8192_pixels() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-still-limit");
        let big = still_fixture(
            &directory,
            "big.png",
            "color=c=gray:size=8193x16:rate=1:duration=1",
            "png",
        );
        let error = probe_path(&big, AssetId(1)).expect_err("8193 px must refuse");
        let message = error.to_string();
        assert!(
            message.contains("8192"),
            "the refusal must name the limit: {message}"
        );
        assert!(
            message.contains("downscale"),
            "the refusal must carry a recovery: {message}"
        );

        let edge = still_fixture(
            &directory,
            "edge.png",
            "color=c=gray:size=8192x16:rate=1:duration=1",
            "png",
        );
        let asset = probe_path(&edge, AssetId(1)).expect("8192 px must probe");
        assert_eq!(asset.kind, MediaKind::Image);
        assert_eq!(asset.resolution, Some((8192, 16)));
    }

    /// MO1 R7: a still codec beside an audio stream stays `AudioVideo`,
    /// probed as a one-frame video exactly as before — the audio never
    /// strands on a kind the segment walk skips.
    #[test]
    fn probe_keeps_audio_beside_a_still_codec_stream() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-still-audio");
        let jpeg = still_fixture(
            &directory,
            "blue.jpg",
            "color=c=blue:size=64x36:rate=1:duration=1",
            "mjpeg",
        );
        let muxed = directory.path("motion.mkv");
        crate::test_support::run_ffmpeg(
            &[
                "-i",
                jpeg.to_str().unwrap(),
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c:v",
                "copy",
                "-c:a",
                "aac",
                "-shortest",
            ],
            &muxed,
        );

        let asset = probe_path(&muxed, AssetId(1)).expect("muxed still+audio should probe");
        assert_eq!(asset.kind, MediaKind::AudioVideo);
    }

    /// MO1 R7: an oriented still probes its DISPLAY dimensions.
    #[test]
    fn probe_reports_display_dimensions_for_oriented_stills() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-oriented-still");
        let path = still_fixture(
            &directory,
            "blue.jpg",
            "color=c=blue:size=64x36:rate=1:duration=1",
            "mjpeg",
        );
        inject_jpeg_orientation(&path, 6);

        let asset = probe_path(&path, AssetId(1)).expect("oriented still should probe");
        assert_eq!(asset.kind, MediaKind::Image);
        assert_eq!(
            asset.resolution,
            Some((36, 64)),
            "a 90° orientation swaps the probed dimensions"
        );
    }

    #[test]
    fn certified_still_orientation_survives_probe_and_decode() {
        use crate::audio::packet_index::tests::certify;

        let directory = crate::test_support::TempDirectory::new("certified-oriented-still");
        for (name, codec) in [("rotated.png", "png"), ("rotated.jpg", "mjpeg")] {
            let path = still_fixture(&directory, name, "color=s=64x36:r=1:d=1", codec);
            if codec == "png" {
                insert_png_chunk_after_ihdr(&path, &png_chunk(*b"eXIf", &tiff_orientation(6)));
            } else {
                inject_jpeg_orientation(&path, 6);
            }
            let source = certify(&path, Arc::new(|_| Ok(Arc::new(()))));
            let probe = source.probe_with_cancellation(None).unwrap();
            assert_eq!(probe.kind, MediaKind::Image);
            assert_eq!(probe.resolution, Some((36, 64)));
            let mut decoder = VideoDecoder::open_scaled_internal(
                &directory.path("missing"),
                probe.fps,
                None,
                None,
                1,
                None,
                Some(&source),
            )
            .unwrap();
            let mut frames = FrameCache::<FrameTexture>::new(1);
            decoder
                .decode_window(TimeCode::ZERO, TimeCode::ZERO, &mut frames)
                .unwrap();
            let frame = frames.frame_at_or_before(TimeCode::ZERO).unwrap();
            assert_eq!((frame.width, frame.height), (36, 64));
        }
    }

    /// Amendment R43 (RS-1): a reader's decoder carries its interrupt into
    /// every packet read. Held inside a read's IO (the seam) and its flag
    /// then set, the read fails with `AVERROR_EXIT` and the decode ends
    /// `Cancelled`; `packets()` retried that read forever. The source is
    /// noisy, so reads past the open do real IO (the seam must be entered).
    #[test]
    fn an_interrupt_ends_a_readers_packet_read() {
        use interrupt_seam::{Mode, arm, disarm, exits, poke, wait_entered};
        let media = crate::test_support::GeneratedMedia::ffmpeg(
            "r43-read",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30",
                "-frames:v",
                "60",
                "-vf",
                "noise=alls=40:allf=t",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "60",
                "-pix_fmt",
                "yuv420p",
            ],
            "mp4",
        );
        let path = media.path().to_path_buf();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (opened, open) = crossbeam_channel::bounded::<()>(0);
        let (go, went) = crossbeam_channel::bounded::<()>(0);
        let (done, result) = crossbeam_channel::bounded(1);
        let (reader_path, reader_stop) = (path.clone(), Arc::clone(&stop));
        // The reader's thread: the callback reads its thread's flag.
        std::thread::spawn(move || {
            let fps = Rational::new(30, 1).expect("fps");
            let flag = Some(&reader_stop);
            let decoder =
                VideoDecoder::open_scaled_internal(&reader_path, fps, None, None, 1, flag, None);
            let mut decoder = decoder.expect("the source opens");
            opened.send(()).expect("opened");
            went.recv().expect("go");
            let mut cache: FrameCache<FrameTexture> = FrameCache::new(2);
            let window = decoder.decode_window(TimeCode(59), TimeCode(59), &mut cache);
            let _ = done.send(window);
        });
        open.recv().expect("the reader opened");
        arm(&path, Mode::Interruptible);
        go.send(()).expect("go");
        let held = wait_entered(&path, Duration::from_secs(60));
        assert!(held, "not vacuous: a packet read did IO past the open");
        stop.store(true, std::sync::atomic::Ordering::Release);
        poke();
        let decoded = result.recv_timeout(Duration::from_secs(60));
        let decoded = decoded.expect("the interrupted read ended");
        assert!(matches!(decoded, Err(MediaError::Cancelled)), "{decoded:?}");
        assert!(exits(&path) >= 1, "the read failed with AVERROR_EXIT");
        disarm(&path);
    }

    /// PF1 S2c S-2 rules 1 and 4, as the decoder reads them at open: the
    /// witnessed pair (`mov`/H.264, not fragmented) and the stream today's seek selects
    /// (an audio stream or a cover picture beside the video cannot win; a
    /// second video stream might). Outside either, every paused frame
    /// seeks, c + 1 included; inside both, c + 1 continues.
    #[test]
    fn continuation_needs_the_witnessed_pair_and_the_seek_stream() {
        let video = "-f lavfi -t 0.4 -i testsrc2=size=64x36:rate=30";
        let cases = [
            ("s2-plain", "", "-c:v libx264 -g 12", "mp4", (true, true)),
            (
                "s2-audio",
                "-f lavfi -t 0.4 -i sine",
                "-c:v libx264 -g 12 -c:a aac",
                "mp4",
                (true, true),
            ),
            (
                "s2-cover",
                "-f lavfi -t 0.04 -i color=red:size=32x32:rate=25",
                "-map 0 -map 1 -c:v:0 libx264 -g 12 -c:v:1 png -disposition:v:1 attached_pic",
                "mp4",
                (true, true),
            ),
            (
                "s2-two-videos",
                "-f lavfi -t 0.4 -i testsrc=size=64x36:rate=30",
                "-map 0 -map 1 -c:v libx264 -g 12",
                "mp4",
                (true, false),
            ),
            ("s2-mpeg4", "", "-c:v mpeg4 -g 12", "mp4", (false, true)),
            // Fragmented MP4 is outside the witnessed pair (`mvex` in
            // `moov`, with or without an empty `moov`); `moov` first is not.
            (
                "s2-fragmented",
                "",
                "-c:v libx264 -g 12 -movflags frag_keyframe+empty_moov",
                "mp4",
                (false, true),
            ),
            (
                "s2-fragmented-moov",
                "",
                "-c:v libx264 -g 12 -movflags frag_keyframe",
                "mp4",
                (false, true),
            ),
            (
                "s2-faststart",
                "",
                "-c:v libx264 -g 12 -movflags +faststart",
                "mp4",
                (true, true),
            ),
            (
                "s2-matroska",
                "",
                "-c:v libx264 -g 12",
                "mkv",
                (false, true),
            ),
        ];
        let fps = Rational::new(30, 1).expect("fps");
        for (label, input, output, ext, known) in cases {
            let args = format!("{video} {input} -pix_fmt yuv420p {output}");
            let args: Vec<&str> = args.split_whitespace().collect();
            let media = crate::test_support::GeneratedMedia::ffmpeg(label, &args, ext);
            let decoder =
                VideoDecoder::open_scaled_internal(media.path(), fps, None, None, 1, None, None);
            let mut decoder = decoder.expect("the source opens");
            assert_eq!((decoder.s2.pair, decoder.s2.stream), known, "{label}");
            let mut cache: FrameCache<FrameTexture> = FrameCache::new(1);
            decoder
                .decode_paused(None, TimeCode(3), &mut cache)
                .expect("3");
            let seeks = decoder.seek_count();
            let from = decoder.cursor();
            decoder
                .decode_paused(from, TimeCode(4), &mut cache)
                .expect("4");
            let continued = decoder.seek_count() == seeks;
            assert_eq!(continued, known == (true, true), "{label}: c + 1");
        }
    }

    /// Decode one still frame through the legacy path (RGBA8) for content
    /// pins without managed-colour conversion in the way.
    fn decode_still_legacy(path: &std::path::Path) -> FrameTexture {
        let mut decoder =
            VideoDecoder::open(path, Rational::default()).expect("still should open to decode");
        let mut cache: FrameCache<FrameTexture> = FrameCache::new(2);
        decoder
            .decode_window(TimeCode::ZERO, TimeCode::ZERO, &mut cache)
            .expect("still frame should decode");
        cache
            .frame_at_or_before(TimeCode::ZERO)
            .expect("still frame should be cached")
    }

    fn still_pixel(frame: &FrameTexture, x: u32, y: u32) -> &[u8] {
        let index = usize::try_from((y * frame.width + x) * 4).unwrap();
        &frame.rgba[index..index + 4]
    }

    /// PF1 K-1 (review B F1): `frame_size` is the size the decoder's frames
    /// convert to, orientation and proxy bound included (what admission
    /// charges), for a plain and an EXIF-rotated still at three widths.
    #[test]
    fn frame_size_is_what_the_decoder_converts() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("frame-size");
        let source = "color=c=black:size=64x36:rate=1:duration=1";
        let plain = still_fixture(&directory, "plain.png", source, "png");
        let rotated = still_fixture(&directory, "rotated.png", source, "png");
        insert_png_chunk_after_ihdr(&rotated, &png_chunk(*b"eXIf", &tiff_orientation(6)));
        let cases = [
            (&plain, None, (64, 36)),
            (&plain, Some(20), (20, 11)),
            (&rotated, None, (36, 64)),
            (&rotated, Some(20), (20, 35)),
            (&rotated, Some(99), (36, 64)),
        ];
        for (path, max_width, expected) in cases {
            let mut decoder = VideoDecoder::open_scaled(path, Rational::default(), max_width)
                .expect("the still opens");
            let size = decoder.frame_size();
            assert_eq!(size, expected, "{} at {max_width:?}", path.display());
            let mut cache: FrameCache<FrameTexture> = FrameCache::new(2);
            decoder
                .decode_window(TimeCode::ZERO, TimeCode::ZERO, &mut cache)
                .expect("the frame decodes");
            let frame = cache.frame_at_or_before(TimeCode::ZERO).expect("cached");
            assert_eq!((frame.width, frame.height), size, "the decoded frame");
        }
    }

    /// MO1 R7: EXIF orientation applies at decode. The fixture's vertical
    /// edge (left black, right white) rotates to a horizontal one: with
    /// orientation 6 (90° CW) display (x, y) = stored (y, 35 − x), so rows
    /// 0..32 decode black and rows 32..64 white; orientation 2 mirrors in
    /// place; the transpose (5) flips first, inverting the horizontal edge.
    #[test]
    fn still_decode_applies_exif_orientation() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("decode-oriented-still");
        let source =
            "color=c=black:size=64x36:rate=1:duration=1,drawbox=x=32:y=0:w=32:h=36:c=white:t=fill";

        let rotated = still_fixture(&directory, "edge.png", source, "png");
        insert_png_chunk_after_ihdr(&rotated, &png_chunk(*b"eXIf", &tiff_orientation(6)));
        let frame = decode_still_legacy(&rotated);
        assert_eq!((frame.width, frame.height), (36, 64));
        assert!(still_pixel(&frame, 0, 0)[0] < 56, "top-left must be black");
        assert!(
            still_pixel(&frame, 35, 0)[0] < 56,
            "top-right must be black"
        );
        assert!(still_pixel(&frame, 0, 31)[0] < 56, "row 31 must be black");
        assert!(still_pixel(&frame, 0, 32)[0] > 200, "row 32 must be white");
        assert!(
            still_pixel(&frame, 35, 63)[0] > 200,
            "bottom-right must be white"
        );

        let mirrored = still_fixture(&directory, "mirror.png", source, "png");
        insert_png_chunk_after_ihdr(&mirrored, &png_chunk(*b"eXIf", &tiff_orientation(2)));
        let frame = decode_still_legacy(&mirrored);
        assert_eq!((frame.width, frame.height), (64, 36));
        assert!(
            still_pixel(&frame, 0, 18)[0] > 200,
            "mirrored left must be white"
        );
        assert!(
            still_pixel(&frame, 63, 18)[0] < 56,
            "mirrored right must be black"
        );

        let transposed = still_fixture(&directory, "transpose.png", source, "png");
        insert_png_chunk_after_ihdr(&transposed, &png_chunk(*b"eXIf", &tiff_orientation(5)));
        let frame = decode_still_legacy(&transposed);
        assert_eq!((frame.width, frame.height), (36, 64));
        assert!(
            still_pixel(&frame, 0, 0)[0] < 56,
            "transposed top-left must be black"
        );
        assert!(
            still_pixel(&frame, 35, 0)[0] < 56,
            "transposed top-right must be black"
        );
        assert!(
            still_pixel(&frame, 0, 63)[0] > 200,
            "transposed bottom-left must be white"
        );
        assert!(
            still_pixel(&frame, 35, 63)[0] > 200,
            "transposed bottom-right must be white"
        );
    }

    /// MO1 G2: all eight EXIF orientations on tagged JPEGs with an
    /// asymmetric quadrant pattern. Expected layouts derive from the EXIF
    /// spec's display mapping per orientation (cross-checked against
    /// `ImageMagick` `-auto-orient` on the same fixture): 5 is the transpose
    /// (flip + 90° CCW), 7 the transverse (flip + 90° CW). Quadrant
    /// centres classify by dominant channel with JPEG margins.
    #[test]
    fn still_decode_matches_exif_spec_for_all_eight_orientations() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("decode-exif-all-eight");
        let base = still_fixture(
            &directory,
            "quadrants.jpg",
            "color=c=red:size=64x36:rate=1:duration=1,drawbox=x=32:y=0:w=32:h=36:c=green:t=fill,drawbox=x=0:y=18:w=32:h=18:c=blue:t=fill,drawbox=x=32:y=18:w=32:h=18:c=white:t=fill",
            "mjpeg",
        );
        // (orientation, display dims, TL, TR, BL, BR) with R/G/B/W quadrants.
        for (orientation, dims, tl, tr, bl, br) in [
            (1, (64, 36), "R", "G", "B", "W"),
            (2, (64, 36), "G", "R", "W", "B"),
            (3, (64, 36), "W", "B", "G", "R"),
            (4, (64, 36), "B", "W", "R", "G"),
            (5, (36, 64), "R", "B", "G", "W"),
            (6, (36, 64), "B", "R", "W", "G"),
            (7, (36, 64), "W", "G", "B", "R"),
            (8, (36, 64), "G", "W", "R", "B"),
        ] {
            let path = directory.path(&format!("exif-{orientation}.jpg"));
            std::fs::copy(&base, &path).expect("fixture should copy");
            if orientation != 1 {
                inject_jpeg_orientation(&path, orientation);
            }
            let asset = probe_path(&path, AssetId(1)).expect("oriented still should probe");
            assert_eq!(
                asset.resolution,
                Some(dims),
                "orientation {orientation} must probe its display dimensions"
            );
            let frame = decode_still_legacy(&path);
            assert_eq!(
                (frame.width, frame.height),
                dims,
                "orientation {orientation} must decode at its display dimensions"
            );
            let (disp_w, disp_h) = dims;
            let corners = [
                (disp_w / 4, disp_h / 4, tl, "TL"),
                (disp_w * 3 / 4, disp_h / 4, tr, "TR"),
                (disp_w / 4, disp_h * 3 / 4, bl, "BL"),
                (disp_w * 3 / 4, disp_h * 3 / 4, br, "BR"),
            ];
            for (x, y, expected, name) in corners {
                let pixel = still_pixel(&frame, x, y);
                let seen = match pixel {
                    [red, grn, blu, _] if *red > 150 && *grn < 100 && *blu < 100 => "R",
                    [red, grn, blu, _] if *grn > 80 && *red < 100 && *blu < 100 => "G",
                    [red, grn, blu, _] if *blu > 150 && *red < 100 && *grn < 100 => "B",
                    [red, grn, blu, _] if *red > 180 && *grn > 180 && *blu > 180 => "W",
                    _ => "?",
                };
                assert_eq!(
                    seen, expected,
                    "orientation {orientation} {name} ({x}, {y}) must be {expected}, got {pixel:?}"
                );
            }
        }
    }

    /// MO1 R7: the mirrored orientations compose flip-before-rotation
    /// exactly, at the byte level.
    #[test]
    fn flip_before_rotation_composes_exactly() {
        // 2 × 1 stored: [A][B]. EXIF 5 = flip (→ [B][A]) then 90° CCW,
        // which stacks the row into a 1 × 2 column, A over B.
        let flipped = flip_optional(true, 2, 1, 1, vec![10, 20]).expect("flip should apply");
        assert_eq!(flipped, vec![20, 10]);
        let (width, height, pixels) = rotate_bytes(VideoRotation::Clockwise270, 2, 1, 1, flipped)
            .expect("rotation should apply");
        assert_eq!((width, height), (1, 2));
        assert_eq!(pixels, vec![10, 20]);

        // No flip passes the buffer through untouched (same allocation).
        let pixels = vec![10, 20, 30, 40];
        let passed = flip_optional(false, 2, 2, 1, pixels).expect("pass-through");
        assert_eq!(passed, vec![10, 20, 30, 40]);

        // Truncated buffers refuse instead of panicking.
        assert!(flip_optional(true, 2, 2, 1, vec![1, 2, 3]).is_err());
    }

    /// MO1 R7: PNG alpha survives the still decode — the hold path composites
    /// it, so the decoder must not flatten it.
    #[test]
    fn still_decode_preserves_png_alpha() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("decode-still-alpha");
        let path = still_fixture(
            &directory,
            "half.png",
            "color=c=red@0.5:size=64x36:rate=1:duration=1,format=rgba",
            "png",
        );
        let frame = decode_still_legacy(&path);
        assert_eq!((frame.width, frame.height), (64, 36));
        let alpha = still_pixel(&frame, 32, 18)[3];
        assert!(
            (120..=140).contains(&alpha),
            "half alpha must survive decode, got {alpha}"
        );
    }

    #[test]
    fn cancelling_an_observed_probe_interrupts_ffmpeg_open() {
        use std::{
            sync::atomic::{AtomicBool, Ordering},
            time::Duration,
        };

        struct Observer(Arc<AtomicBool>);
        impl ProbeObserver for Observer {
            fn observe(&self, _: ProbeEvent) -> bool {
                !self.cancelled()
            }
            fn cancelled(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
            fn interrupt_flag(&self) -> Option<Arc<AtomicBool>> {
                Some(Arc::clone(&self.0))
            }
        }

        crate::initialize_ffmpeg().unwrap();
        let fixture = crate::test_support::GeneratedMedia::ffmpeg(
            "ix1-probe-interrupt",
            &["-f", "lavfi", "-i", "sine=sample_rate=48000", "-t", "0.1"],
            "wav",
        );
        let path = fixture.path();
        interrupt_seam::arm(path, interrupt_seam::Mode::Interruptible);
        let flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&flag);
        let result = std::thread::scope(|scope| {
            let worker =
                scope.spawn(move || probe_path_observed(path, AssetId(1), &Observer(worker_flag)));
            let entered = interrupt_seam::wait_entered(path, Duration::from_secs(2));
            flag.store(true, Ordering::Release);
            interrupt_seam::poke();
            (entered, worker.join().unwrap())
        });
        let interrupts = interrupt_seam::interrupts(path);
        let exits = interrupt_seam::exits(path);
        interrupt_seam::disarm(path);
        assert!(result.0, "the probe must install the FFmpeg callback");
        assert_eq!(result.1.unwrap_err(), MediaError::Cancelled);
        assert!(interrupts > 0);
        assert!(exits > 0);
        assert_eq!(
            Arc::strong_count(&flag),
            1,
            "the callback flag must be released"
        );
    }

    #[test]
    fn probe_packet_reader_observes_cancel_between_repeated_read_failures() {
        use std::cell::Cell;

        let attempts = Cell::new(0);
        let result = next_probe_packet(
            || attempts.get() == 4,
            |_| {
                let attempt = attempts.get() + 1;
                attempts.set(attempt);
                if attempt > 4 {
                    return Err(ffmpeg::Error::Eof);
                }
                Err(ffmpeg::Error::InvalidData)
            },
        );
        assert_eq!(attempts.get(), 4);
        assert!(matches!(result, Err(MediaError::Cancelled)));
    }

    #[test]
    fn observed_probe_hashes_before_metadata_and_cancels_at_either_checkpoint() {
        use std::cell::RefCell;

        struct Observer {
            events: RefCell<Vec<ProbeEvent>>,
            stop: ProbeEvent,
        }
        impl ProbeObserver for Observer {
            fn observe(&self, event: ProbeEvent) -> bool {
                self.events.borrow_mut().push(event);
                event != self.stop
            }
        }

        let directory = crate::test_support::TempDirectory::new("probe-observed");
        let path = directory.path("not-media");
        let chunk = 1024 * 1024;
        std::fs::write(&path, vec![42; chunk + 1]).unwrap();
        let expected = [
            ProbeEvent::HashedBytes(0),
            ProbeEvent::HashedBytes(chunk as u64),
            ProbeEvent::HashedBytes(chunk as u64 + 1),
            ProbeEvent::MetadataStarted,
        ];
        for last in [1, 3] {
            let observer = Observer {
                events: RefCell::default(),
                stop: expected[last],
            };
            assert_eq!(
                probe_path_observed(&path, AssetId(1), &observer).unwrap_err(),
                MediaError::Cancelled,
            );
            assert_eq!(observer.events.into_inner(), expected[..=last]);
        }
    }

    /// MO1 R30: a still-probe failure is the existing `Backend` incident —
    /// no new code is minted for stills.
    #[test]
    fn still_probe_failure_rides_backend_unclassified() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("probe-still-garbage");
        let path = directory.path("garbage.png");
        std::fs::write(&path, b"not a still file at all").expect("garbage should write");

        let error = probe_path(&path, AssetId(1)).expect_err("garbage must not probe");
        assert!(
            matches!(error, MediaError::Backend(_)),
            "a still-probe failure must stay Backend, got {error:?}"
        );
        let observation = kinewright_core::IncidentObservation::from_media_error(
            &error,
            kinewright_core::IncidentSubject::Project,
            kinewright_core::TimelineRevision(1),
        );
        assert_eq!(
            observation.code,
            kinewright_core::IncidentCode::Media(
                kinewright_core::MediaIncident::BackendUnclassified
            )
        );
    }

    /// MO1 R30: a 16-bit still under an 8-bit managed description refuses
    /// with the existing `UnsupportedDecoderFormat` — no new media incident.
    #[test]
    fn still_depth_mismatch_is_unsupported_decoder_format() {
        crate::initialize_ffmpeg().expect("FFmpeg should initialize for generated media");
        let directory = crate::test_support::TempDirectory::new("decode-still-depth");
        let path = still_fixture(
            &directory,
            "deep.png",
            "color=c=red:size=64x36:rate=1:duration=1,format=rgb48le",
            "png",
        );
        let asset = probe_path(&path, AssetId(1)).expect("the 16-bit still should probe");
        assert_eq!(asset.kind, MediaKind::Image);

        // A valid 8-bit stamp passes classification, so the refusal is the
        // decoder's 16-bit depth, not the tagging.
        let description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Srgb,
            matrix: ColorMatrix::Rgb,
            range: ColorRange::Full,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::UserOverride,
        };
        let Err(error) =
            VideoDecoder::open_scaled_managed(&path, Rational::default(), None, &description, None)
        else {
            panic!("16-bit pixels under an 8-bit stamp must refuse");
        };
        assert_eq!(error.recovery_code(), Some("unsupported_decoder_format"));
        let MediaError::UnsupportedDecoderFormat {
            declared_bit_depth,
            decoder_bit_depth,
            ..
        } = error
        else {
            panic!("the refusal must stay UnsupportedDecoderFormat, got {error:?}");
        };
        assert_eq!(declared_bit_depth, Some(8));
        assert_eq!(decoder_bit_depth, Some(16));
    }

    /// A stride-padded RGBA64LE frame whose four channels carry distinct codes.
    fn rgba64_frame(width: u32, height: u32) -> ffmpeg::frame::Video {
        let mut frame = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGBA64LE, width, height);
        let (stride, w) = (frame.stride(0), usize::try_from(width).expect("width"));
        let plane = frame.data_mut(0);
        for (index, code) in (0..=u16::MAX).cycle().take(w * height as usize).enumerate() {
            let at = index / w * stride + index % w * 8;
            let rgba = [code, code ^ 0x5A5A, !code, code.rotate_left(7)];
            for (channel, value) in rgba.into_iter().enumerate() {
                plane[at + channel * 2..at + channel * 2 + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
        frame
    }

    fn per_pixel(source: &ManagedSource) -> ManagedSource {
        ManagedSource {
            description: source.description.clone(),
            assumption: source.assumption,
            conversion: Conversion::PerPixel(None),
        }
    }

    fn decode_bits(
        frame: &ffmpeg::frame::Video,
        (width, height): (u32, u32),
        rotation: VideoRotation,
        flip: bool,
        source: &ManagedSource,
    ) -> Result<(u32, u32, Vec<u16>), String> {
        WorkingFrame::from_filtered_frame(
            frame,
            width,
            height,
            rotation,
            flip,
            Some(source),
            &mut InputCounts::default(),
        )
        .map(|f| {
            (
                f.width,
                f.height,
                f.pixels.iter().map(|v| v.to_bits()).collect(),
            )
        })
        .map_err(|error| error.to_string())
    }

    fn described(
        primaries: ColorPrimaries,
        white_point: ColorWhitePoint,
        matrix: ColorMatrix,
        range: ColorRange,
        bit_depth: ColorBitDepth,
        transfer: ColorTransfer,
    ) -> ColorDescription {
        ColorDescription {
            primaries,
            transfer,
            matrix,
            range,
            white_point,
            bit_depth,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::UserOverride,
        }
    }

    /// PF1 X-3: the fused fill equals `read_plane` → flip → rotate → per-pixel.
    #[test]
    fn fused_table_fill_matches_the_unfused_path_for_every_orientation() {
        let frame = rgba64_frame(5, 3);
        let description = described(
            ColorPrimaries::Bt709,
            ColorWhitePoint::D65,
            ColorMatrix::Rgb,
            ColorRange::Limited,
            ColorBitDepth::Ten,
            ColorTransfer::Bt709,
        );
        let tables = ManagedSource::with_conversion(&description, None).expect("accepted");
        assert!(matches!(tables.conversion, Conversion::Separable(_)));
        let reference = per_pixel(&tables);
        for rotation in [
            VideoRotation::None,
            VideoRotation::Clockwise90,
            VideoRotation::HalfTurn,
            VideoRotation::Clockwise270,
        ] {
            for flip in [false, true] {
                let fused = decode_bits(&frame, (5, 3), rotation, flip, &tables);
                let unfused = decode_bits(&frame, (5, 3), rotation, flip, &reference);
                assert!(fused.is_ok(), "{rotation:?} {flip}");
                assert_eq!(fused, unfused, "{rotation:?} flip={flip}");
                // A plane shorter than the claimed height fails identically.
                let fused = decode_bits(&frame, (5, 4), rotation, flip, &tables);
                assert_eq!(
                    fused,
                    decode_bits(&frame, (5, 4), rotation, flip, &reference)
                );
                assert!(fused.is_err());
            }
        }
    }

    /// Amendment R57 [S2c]: the row-wise fill equals the fused loop for an
    /// unrotated, unflipped plane: every separable description the fixtures
    /// use, odd widths, pixel counts that are not a multiple of 8 and strides
    /// wider than a row (by whole and part pixels); every orientation still
    /// fills as the fused loop does.
    #[test]
    fn the_row_wise_fill_matches_the_fused_loop() {
        use {ColorBitDepth as D, ColorMatrix as M, ColorRange as R, ColorTransfer as T};
        let descriptions = [
            (M::Bt709, R::Limited, D::Eight, T::Bt709), // perf fixtures (BT.709, tv)
            (M::Bt709, R::Full, D::Eight, T::Bt709),
            (M::Rgb, R::Limited, D::Ten, T::Bt709), // the X-3 fixture
            (M::Bt709, R::Limited, D::Integer(12), T::Bt1886),
            (M::Identity, R::Full, D::Sixteen, T::Srgb),
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for (matrix, range, depth, transfer) in descriptions {
            let description = described(
                ColorPrimaries::Bt709,
                ColorWhitePoint::D65,
                matrix,
                range,
                depth,
                transfer,
            );
            let source = ManagedSource::with_conversion(&description, None).expect("accepted");
            let Conversion::Separable(table) = &source.conversion else {
                panic!("{description:?} is separable");
            };
            let tables = (table.entries().expect("a table"), alpha_table());
            for (w, h) in [(1, 1), (5, 3), (7, 5), (33, 7), (64, 4)] {
                for pad in [0, 3, 8, 24] {
                    let stride = w * 8 + pad;
                    let plane: Vec<u8> = (0..stride * h)
                        .map(|_| {
                            state ^= state << 13;
                            state ^= state >> 7;
                            state ^= state << 17;
                            state.to_le_bytes()[3]
                        })
                        .collect();
                    let fused = fill_fused(
                        (&plane, stride),
                        (w, h),
                        (w, h),
                        (VideoRotation::None, false),
                        tables,
                    );
                    let rows = fill_rows((&plane, stride), (w, h), tables);
                    assert_eq!(rows, fused, "{description:?} {w}x{h} stride {stride}");
                    let size = (u32::try_from(w).expect("w"), u32::try_from(h).expect("h"));
                    for rotation in [
                        VideoRotation::None,
                        VideoRotation::Clockwise90,
                        VideoRotation::HalfTurn,
                        VideoRotation::Clockwise270,
                    ] {
                        for flip in [false, true] {
                            let out = rotation.display_dimensions(size.0, size.1);
                            let out = (out.0 as usize, out.1 as usize);
                            let filled = fill_managed_plane(
                                (&plane, stride),
                                size,
                                rotation,
                                flip,
                                table,
                                &source,
                            );
                            let filled = filled.expect("fills");
                            let fused =
                                fill_fused((&plane, stride), (w, h), out, (rotation, flip), tables);
                            assert_eq!(*filled.pixels, fused, "{rotation:?} flip={flip}");
                        }
                    }
                }
            }
        }
    }

    /// PF1 X-2 (I1): every descriptor tuple through the production dispatch.
    /// All 65,536 patterns use the scalar SDR reference or the native HDR
    /// range and light anchors. Rejections retain the classifier's exact cause.
    #[rustfmt::skip]
    #[test]
    fn input_tables_match_every_accepted_descriptor() {
        use {ColorBitDepth as D, ColorMatrix as M, ColorPrimaries as P, ColorRange as R};
        use {ColorTransfer as T, ColorWhitePoint as W};
        let primaries = [P::Unknown, P::Srgb, P::Bt709, P::Bt2020, P::DisplayP3, P::DciP3,
            P::Smpte170M, P::Smpte240M, P::Bt470M, P::Bt470Bg, P::Film, P::Smpte428, P::Ebu3213];
        let white_points = [W::Unknown, W::D50, W::D55, W::D60, W::D65, W::Dci];
        let matrices = [M::Unknown, M::Identity, M::Rgb, M::Bt709, M::Bt2020Ncl, M::Bt2020Cl,
            M::Smpte170M, M::Smpte240M, M::Ycgco, M::ChromaDerivedNcl, M::ChromaDerivedCl,
            M::Ictcp, M::Bt470Bg, M::Fcc, M::Smpte2085, M::IptC2, M::YcgcoRe, M::YcgcoRo];
        let ranges = [R::Unknown, R::Full, R::Limited];
        let mut depths = vec![D::Unknown, D::Eight, D::Ten, D::Twelve, D::Sixteen, D::Float16,
            D::Float32];
        depths.extend([0, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 256].map(D::Integer));
        let transfers = [T::Unknown, T::Srgb, T::Bt709, T::Bt1886, T::Linear, T::Gamma22,
            T::Gamma28, T::Smpte170M, T::Smpte2084, T::AribStdB67, T::Log, T::LogC, T::Log3G10,
            T::Smpte240M, T::LogSqrt, T::Iec61966TwoFour, T::Bt1361Ecg, T::Bt2020Ten, T::Bt2020Twelve, T::Smpte428];
        let frame = rgba64_frame(256, 256);
        let decode = |source: &ManagedSource| {
            decode_bits(&frame, (256, 256), VideoRotation::None, false, source)
        };
        let (mut separable, mut coupled, mut rejected) = (0_usize, 0_usize, 0_usize);
        for pr in &primaries { for wp in &white_points { for mx in &matrices { for rg in &ranges {
        for bd in &depths { for tf in &transfers {
        for a in [None, Some(ColorSourceProfileAssumption::D65)] {
            let (pr, wp, mx, rg) = (pr.clone(), wp.clone(), mx.clone(), rg.clone());
            let desc = described(pr, wp, mx, rg, bd.clone(), tf.clone());
            let expected = classify_source_with_assumption(&desc, a);
            let source = match ManagedSource::with_conversion(&desc, a) {
                Err(error) => {
                    assert_eq!(Err(error), expected, "{desc:?}");
                    rejected += 1;
                    continue;
                }
                Ok(source) => source,
            };
            assert!(expected.is_ok(), "{desc:?}");
            if expected.unwrap().is_hdr() {
                let Conversion::PerPixel(Some(transform)) = source.conversion else {
                    panic!("HDR reached the SDR path for {desc:?}");
                };
                super::signal::check_hdr_descriptor(&desc, transform);
                coupled += 1;
            } else {
                assert!(matches!(source.conversion, Conversion::Separable(_)), "{desc:?}");
                separable += 1;
                // Each accepted tuple gets its own reference decode, never one
                // shared through the production key.
                let actual = decode(&source);
                assert!(actual.is_ok(), "{desc:?}");
                assert_eq!(actual, decode(&per_pixel(&source)), "{desc:?} {a:?}");
            }
        }
        } } } } } }
        assert_eq!((separable, coupled), (442, 240));
        assert!(rejected > 0);
    }

    fn random_yuv420p_frame(width: u32, height: u32, seed: u64) -> ffmpeg::frame::Video {
        let mut yuv = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::YUV420P, width, height);
        let mut state = seed;
        let mut next_u8 = || -> u8 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        };
        let (w, h) = (
            usize::try_from(width).unwrap(),
            usize::try_from(height).unwrap(),
        );
        for (plane, (pw, ph)) in [(0, (w, h)), (1, (w / 2, h / 2)), (2, (w / 2, h / 2))] {
            let stride = yuv.stride(plane);
            let data = yuv.data_mut(plane);
            for row in 0..ph {
                for col in 0..pw {
                    data[row * stride + col] = next_u8();
                }
            }
        }
        yuv
    }

    #[test]
    fn direct_yuv420_unscaled_matches_managed_filter_graph_bit_for_bit() {
        ffmpeg::init().expect("ffmpeg init");
        let (width, height) = (64_u32, 32_u32);

        for (color_range, in_range_arg) in
            [(ColorRange::Limited, "mpeg"), (ColorRange::Full, "jpeg")]
        {
            let seed =
                0x517c_c1b7_2722_0a95_u64 ^ u64::from(matches!(color_range, ColorRange::Full));
            let yuv = random_yuv420p_frame(width, height, seed);
            let desc = described(
                ColorPrimaries::Bt709,
                ColorWhitePoint::D65,
                ColorMatrix::Bt709,
                color_range.clone(),
                ColorBitDepth::Eight,
                ColorTransfer::Bt709,
            );
            let managed = ManagedSource::with_conversion(&desc, None).expect("managed BT.709");

            // Reference: FFmpeg libavfilter managed scale+format=rgba64le -> WorkingFrame.
            let mut graph = ffmpeg::filter::Graph::new();
            let src_args = format!(
                "video_size={width}x{height}:pix_fmt=yuv420p:time_base=1/30:pixel_aspect=1/1:colorspace=bt709:range={in_range_arg}"
            );
            let scale_args = format!(
                "w={width}:h={height}:flags=bicubic:in_color_matrix=bt709:out_color_matrix=bt709:in_range={in_range_arg}:out_range=jpeg"
            );
            let mut src_ctx = graph
                .add(
                    &ffmpeg::filter::find("buffer").unwrap(),
                    "source",
                    &src_args,
                )
                .unwrap();
            let mut scale_ctx = graph
                .add(
                    &ffmpeg::filter::find("scale").unwrap(),
                    "scale",
                    &scale_args,
                )
                .unwrap();
            let mut fmt_ctx = graph
                .add(
                    &ffmpeg::filter::find("format").unwrap(),
                    "format",
                    "pix_fmts=rgba64le",
                )
                .unwrap();
            let mut sink_ctx = graph
                .add(&ffmpeg::filter::find("buffersink").unwrap(), "sink", "")
                .unwrap();
            src_ctx.link(0, &mut scale_ctx, 0);
            scale_ctx.link(0, &mut fmt_ctx, 0);
            fmt_ctx.link(0, &mut sink_ctx, 0);
            graph.validate().unwrap();
            graph.get("source").unwrap().source().add(&yuv).unwrap();
            let mut rgba = ffmpeg::frame::Video::empty();
            graph.get("sink").unwrap().sink().frame(&mut rgba).unwrap();

            let reference = WorkingFrame::from_filtered_frame(
                &rgba,
                width,
                height,
                VideoRotation::None,
                false,
                Some(&managed),
                &mut InputCounts::default(),
            )
            .expect("reference WorkingFrame");
            let direct = WorkingFrame::from_direct_yuv420(
                &yuv,
                (width, height),
                VideoRotation::None,
                false,
                Some(&managed),
            )
            .expect("direct eligible")
            .expect("direct WorkingFrame");

            let direct_bits: Vec<u16> = direct.pixels.iter().map(|v| v.to_bits()).collect();
            let ref_bits: Vec<u16> = reference.pixels.iter().map(|v| v.to_bits()).collect();
            assert_eq!(
                direct_bits, ref_bits,
                "direct YUV420p unscaled must match libswscale bit-for-bit for {color_range:?}"
            );
        }
    }
}
