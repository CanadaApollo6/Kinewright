//! The frozen review records a settings digest. The selected movie stream
//! supplies the output colour for both sides of an overlay comparison.
use ffmpeg_next::{decoder::Video, format::Pixel};
use kinewright_core::{
    ColorDescription, ColorMatrix, ColorPrimaries, ColorTransfer, DeliveryColorError,
    DeliveryEncodeDepth, DeliveryLane, DeliveryTagSource, Document, MediaError, WorkingSpace,
    delivery_color_for_depth, delivery_tag_check,
};

use crate::decode::color_description_from_decoder;

pub(super) struct Signal {
    pub(super) lane: Option<DeliveryLane>,
    format: Pixel,
    observed: ColorDescription,
}

impl Signal {
    pub(super) fn read(document: &Document, decoder: &Video) -> Result<Self, MediaError> {
        let format = decoder.format();
        let observed = color_description_from_decoder(decoder, Some(format));
        let lane = delivery_lane(document, &observed, format)?;
        Ok(Self {
            lane,
            format,
            observed,
        })
    }

    pub(super) fn check(&self, decoder: &Video, format: Pixel) -> Result<(), MediaError> {
        let observed = color_description_from_decoder(decoder, Some(format));
        if self.lane.is_none() && !hdr_tags(&observed) {
            return Ok(());
        }
        if self.format != format || self.observed != observed {
            return Err(MediaError::Backend(
                "review video colour or format changed during decode".into(),
            ));
        }
        Ok(())
    }
}

fn hdr_tags(observed: &ColorDescription) -> bool {
    matches!(
        observed.transfer,
        ColorTransfer::AribStdB67 | ColorTransfer::Smpte2084
    ) || observed.primaries == ColorPrimaries::Bt2020
        || matches!(
            observed.matrix,
            ColorMatrix::Bt2020Ncl | ColorMatrix::Bt2020Cl
        )
}

fn delivery_lane(
    document: &Document,
    observed: &ColorDescription,
    format: Pixel,
) -> Result<Option<DeliveryLane>, MediaError> {
    if document.color_context.management.working_reference.space == WorkingSpace::Sdr709 {
        if hdr_tags(observed) {
            return Err(MediaError::Backend(
                "HDR review video requires an HDR timeline".into(),
            ));
        }
        return Ok(None);
    }
    let depth = match format {
        Pixel::YUV420P => DeliveryEncodeDepth::Eight,
        Pixel::YUV420P10LE => DeliveryEncodeDepth::Ten,
        _ => {
            return Err(MediaError::Backend(format!(
                "unsupported review video format {format:?}"
            )));
        }
    };
    let (lane, expected) = if hdr_tags(observed) {
        (DeliveryLane::YoutubeHlg, ColorDescription::youtube_hlg())
    } else {
        (
            DeliveryLane::SdrFromHdr,
            delivery_color_for_depth(document, depth),
        )
    };
    let tags = delivery_tag_check(&expected, observed, DeliveryTagSource::ProbedOutputFile);
    if let Some(mismatch) = tags.mismatches.into_iter().next() {
        return Err(DeliveryColorError::UnsupportedField(mismatch).into());
    }
    Ok(Some(lane))
}
