use std::{fs::File, io::Seek, ops::Range};

use super::{ExportChecks, PlaybackInputs, check_cancelled, delivery_encode_depth};
use crate::decode::{ResolvedInput, backend, color_description_from_decoder, decoder_format_name};
use ffmpeg::codec::profile::{H264, Profile};
use ffmpeg::color::{Primaries, Space, TransferCharacteristic};
use ffmpeg_next as ffmpeg;
use kinewright_core::{
    DeliveryColorError, DeliveryColorMismatch, DeliveryEncodeDepth, DeliveryLane,
    DeliveryTagSource, Document, ExportSettings, MediaError, ProgrammeLight, TimeCode,
    delivery_tag_check, normative_d65_assumption,
};

#[derive(Clone, Copy)]
pub(super) struct Tags {
    pub primaries: Primaries,
    pub transfer: TransferCharacteristic,
    pub matrix: Space,
    pub scaler_matrix: &'static str,
    pub x264_params: &'static str,
}

impl Tags {
    pub const SDR: Self = Self {
        primaries: Primaries::BT709,
        transfer: TransferCharacteristic::BT709,
        matrix: Space::BT709,
        scaler_matrix: "bt709",
        x264_params: "colorprim=bt709:transfer=bt709:colormatrix=bt709",
    };
    pub const HLG: Self = Self {
        primaries: Primaries::BT2020,
        transfer: TransferCharacteristic::ARIB_STD_B67,
        matrix: Space::BT2020NCL,
        scaler_matrix: "bt2020nc",
        x264_params: "colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc",
    };

    pub fn stamp_rgb(self, frame: &mut ffmpeg::frame::Video) {
        frame.set_color_space(Space::RGB);
        frame.set_color_range(ffmpeg::color::Range::JPEG);
        frame.set_color_primaries(self.primaries);
        frame.set_color_transfer_characteristic(self.transfer);
    }

    pub fn stamp_yuv(self, frame: &mut ffmpeg::frame::Video) {
        frame.set_color_space(self.matrix);
        frame.set_color_range(ffmpeg::color::Range::MPEG);
        frame.set_color_primaries(self.primaries);
        frame.set_color_transfer_characteristic(self.transfer);
    }
}

impl PlaybackInputs {
    /// Source identities for [`ProgrammeLight::is_complete_for`]. Includes
    /// certified bytes and selected streams in asset ID order without any I/O.
    #[must_use]
    pub fn programme_light_source_digest(&self) -> [u8; 32] {
        let mut digest = kinewright_hash::Sha256::new();
        for (id, source) in &self.sources {
            digest.update(&id.0.to_le_bytes());
            digest.update(&source.identity().source_sha256);
            let selection = source.selected_streams();
            digest.update(&[u8::from(selection.is_some())]);
            let (video, audio) = selection.unwrap_or_default();
            for stream in [video, audio] {
                digest.update(&stream.unwrap_or(usize::MAX).to_le_bytes());
            }
        }
        digest.finalize()
    }
}

pub(super) struct Output {
    pub lane: Option<DeliveryLane>,
    pub tags: Tags,
    pub light: Option<Box<ProgrammeLight>>,
}

impl Output {
    pub fn preflight(
        document: &Document,
        checks: &ExportChecks<'_>,
        range: Range<TimeCode>,
    ) -> Result<Self, MediaError> {
        let settings = checks.settings;
        let lane = settings.managed_lane(document)?;
        let tags = match lane {
            Some(DeliveryLane::YoutubeHlg) => Tags::HLG,
            None | Some(DeliveryLane::SdrFromHdr) => Tags::SDR,
            Some(DeliveryLane::PreviewSdr) => unreachable!("preview cannot be selected for export"),
        };
        let assets = settings.delivery_visual_assets(document, range.clone())?;
        for id in assets {
            checks.check()?;
            let asset = document.asset(id).ok_or_else(|| {
                MediaError::InvalidDocument(Box::new(kinewright_core::OpError::MissingAsset(id)))
            })?;
            ResolvedInput::new(&document.color_context.management, asset).map_err(|error| {
                crate::render::contextual_managed_decode_error(
                    id,
                    &asset.path,
                    &asset.color_description,
                    normative_d65_assumption(&asset.color_description),
                    error,
                )
            })?;
        }
        let light = if lane.is_some() {
            let pinned = checks
                .inputs
                .map(PlaybackInputs::programme_light_source_digest);
            Some(Box::new(ProgrammeLight::for_export(
                document, settings, range, pinned,
            )?))
        } else {
            None
        };
        Ok(Self { lane, tags, light })
    }

    pub fn record(
        &mut self,
        light: Option<crate::managed_output::FrameLight>,
    ) -> Result<(), MediaError> {
        match (&mut self.light, light) {
            (Some(report), Some(frame)) => report.record_frame(
                frame.pixels,
                frame.max_rgb_nits,
                frame.mean_max_rgb_nits,
                frame.mean_luminance_nits,
            ),
            (None, None) => Ok(()),
            _ => Err(MediaError::ColorContextInvalid {
                field: "programme_light",
                observed: format!("{:?}", self.lane),
                allowed: "one full display-light measurement per managed delivery frame",
                reason: kinewright_core::ColorFailureKind::Unavailable,
                location: None,
            }),
        }
    }
}

/// Inspect the finished MP4 through its staging handle before publication.
/// Owned export may not reopen the staging name or any source locator.
pub(super) fn check_staged(mut file: File, settings: &ExportSettings) -> Result<(), MediaError> {
    check_cancelled(settings)?;
    file.rewind().map_err(backend)?;
    let io = ffmpeg::format::context::StreamIo::from_read_seek(file).map_err(backend)?;
    let cancel = settings.cancellation.clone();
    let input = ffmpeg::format::input_from_stream_with_interrupt(
        io,
        Some("delivery.mp4"),
        None,
        move || cancel.is_cancelled(),
    );
    check_cancelled(settings)?;
    let input = input.map_err(backend)?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| MediaError::Backend("delivery output has no video stream".into()))?;
    let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .and_then(|context| context.decoder().video())
        .map_err(backend)?;
    let depth = delivery_encode_depth(&settings.delivery_color)?;
    let format = decoder_format_name(decoder.format());
    if format != depth.pixel_format() {
        return Err(DeliveryColorError::PixelFormatDepthMismatch {
            observed: format,
            allowed: depth.pixel_format().to_owned(),
        }
        .into());
    }
    let profile = Profile::H264(match depth {
        DeliveryEncodeDepth::Eight => H264::High,
        DeliveryEncodeDepth::Ten => H264::High10,
    });
    if decoder.profile() != profile {
        return Err(DeliveryColorError::UnsupportedField(DeliveryColorMismatch {
            field: "profile".into(),
            observed: format!("{:?}", decoder.profile()),
            allowed: format!("{profile:?}"),
        })
        .into());
    }
    let observed = color_description_from_decoder(&decoder, Some(decoder.format()));
    let tags = delivery_tag_check(
        &settings.delivery_color,
        &observed,
        DeliveryTagSource::ProbedOutputFile,
    );
    if let Some(mismatch) = tags.mismatches.into_iter().next() {
        return Err(DeliveryColorError::UnsupportedField(mismatch).into());
    }
    check_cancelled(settings)
}
