use kinewright_core::{
    ColorDescription, DeliveryColorError, DeliveryColorMismatch, DeliveryEncodeDepth, DeliveryLane,
    DeliveryProfile, Document, ExportCancellation, ExportSettings, WorkingSpace,
};

#[derive(Clone, Copy)]
pub(crate) struct MovieLane(Option<DeliveryLane>);

impl MovieLane {
    pub(super) fn default_for(document: &Document) -> Self {
        let space = document.color_context.management.working_reference.space;
        Self((space == WorkingSpace::Hdr2020).then_some(DeliveryLane::SdrFromHdr))
    }

    pub(crate) fn select(
        document: &Document,
        lane: Option<DeliveryLane>,
        depth: Option<DeliveryEncodeDepth>,
    ) -> Result<(Self, DeliveryEncodeDepth), DeliveryColorError> {
        let default = Self::default_for(document);
        let Some(lane) = lane else {
            return Ok((default, depth.unwrap_or_default()));
        };
        if default.0.is_none() || lane == DeliveryLane::PreviewSdr {
            return Err(DeliveryColorError::UnsupportedField(
                DeliveryColorMismatch {
                    field: "delivery_lane".into(),
                    observed: lane.as_str().into(),
                    allowed: if default.0.is_none() {
                        "omit delivery_lane on SDR timelines"
                    } else {
                        "sdr_from_hdr or youtube_hlg"
                    }
                    .into(),
                },
            ));
        }
        if lane == DeliveryLane::YoutubeHlg {
            if depth == Some(DeliveryEncodeDepth::Eight) {
                return Err(DeliveryColorError::UnsupportedField(
                    DeliveryColorMismatch {
                        field: "delivery_bit_depth".into(),
                        observed: "eight".into(),
                        allowed: "ten".into(),
                    },
                ));
            }
            return Ok((Self(Some(lane)), DeliveryEncodeDepth::Ten));
        }
        Ok((default, depth.unwrap_or_default()))
    }

    pub(crate) fn id(self) -> Option<DeliveryLane> {
        self.0
    }

    pub(crate) fn settings(
        self,
        document: &Document,
        profile: DeliveryProfile,
        depth: DeliveryEncodeDepth,
    ) -> ExportSettings {
        let mut settings = profile.export_settings(document, depth, ExportCancellation::default());
        if self.0 == Some(DeliveryLane::YoutubeHlg) {
            settings.delivery_color = ColorDescription {
                bit_depth: depth.color_bit_depth(),
                ..ColorDescription::youtube_hlg()
            };
        }
        settings
    }
}
