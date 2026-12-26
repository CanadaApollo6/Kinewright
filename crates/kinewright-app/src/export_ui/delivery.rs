use super::{ConformanceKey, ExportConformance, ExportDialog, ExportVerification, egui};
use kinewright_core::{
    ColorDescription, DeliveryEncodeDepth, DeliveryProfile, DeliveryVariantError, Document,
    ExportCancellation, ExportSettings,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MovieDelivery {
    Sdr(DeliveryEncodeDepth),
    YoutubeHlg,
}

impl MovieDelivery {
    pub(super) fn depth(self) -> DeliveryEncodeDepth {
        match self {
            Self::Sdr(depth) => depth,
            Self::YoutubeHlg => DeliveryEncodeDepth::Ten,
        }
    }

    pub(super) fn settings(
        self,
        profile: DeliveryProfile,
        document: &Document,
        cancellation: ExportCancellation,
    ) -> ExportSettings {
        let mut settings = profile.export_settings(document, self.depth(), cancellation);
        if self == Self::YoutubeHlg {
            settings.delivery_color = ColorDescription::youtube_hlg();
        }
        settings
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, running: bool) {
        ui.horizontal_wrapped(|ui| {
            if running {
                ui.disable();
            }
            ui.label("Color");
            ui.radio_value(self, Self::Sdr(DeliveryEncodeDepth::Eight), "SDR · 8-bit");
            ui.radio_value(self, Self::Sdr(DeliveryEncodeDepth::Ten), "SDR · 10-bit");
            ui.radio_value(self, Self::YoutubeHlg, "YouTube HLG · High 10");
        });
    }
}

pub(crate) struct DeliveryPreview {
    project: u64,
    hdr: Option<MovieDelivery>,
    pub(super) checked: Option<(
        ConformanceKey,
        Result<ExportConformance, DeliveryVariantError>,
    )>,
}

pub(crate) struct MovieReview {
    key: ConformanceKey,
    output: String,
    fps: (u32, u32),
    normalize: bool,
    pub(super) picture: Option<ExportVerification>,
    pub(super) light: Option<Box<kinewright_core::ProgrammeLight>>,
}

impl ExportDialog {
    pub(super) fn follow_delivery(&mut self, project: u64, document: &Document) {
        let hdr = document.color_context.management.working_reference.space
            == kinewright_core::WorkingSpace::Hdr2020;
        if self
            .conformance_cache
            .as_ref()
            .is_none_or(|preview| preview.project != project || preview.hdr.is_some() != hdr)
        {
            self.conformance_cache = Some(DeliveryPreview {
                project,
                hdr: hdr.then_some(MovieDelivery::Sdr(self.delivery_bit_depth)),
                checked: None,
            });
        }
    }

    pub(super) fn delivery(&self) -> MovieDelivery {
        self.conformance_cache
            .as_ref()
            .and_then(|preview| preview.hdr)
            .unwrap_or(MovieDelivery::Sdr(self.delivery_bit_depth))
    }

    pub(super) fn hdr_delivery(&mut self) -> Option<&mut MovieDelivery> {
        self.conformance_cache.as_mut()?.hdr.as_mut()
    }

    pub(super) fn conformance_key(&self, project: u64, revision: u64) -> ConformanceKey {
        ConformanceKey {
            project,
            revision,
            aspect: self.delivery_aspect,
            focus_x_percent: self.focus_x_percent,
            focus_y_percent: self.focus_y_percent,
            width: self.width,
            height: self.height,
            delivery: self.delivery(),
        }
    }

    pub(super) fn begin_review(&mut self, project: u64, revision: u64) {
        self.verification = Some(MovieReview {
            key: self.conformance_key(project, revision),
            output: self.output.clone(),
            fps: (self.fps_numerator, self.fps_denominator),
            normalize: self.normalize_loudness,
            picture: None,
            light: None,
        });
        self.audio_verification = None;
        self.audio_report = None;
    }

    pub(super) fn current_review(&self, project: u64, revision: u64) -> Option<&MovieReview> {
        self.verification.as_ref().filter(|review| {
            review.key == self.conformance_key(project, revision)
                && review.output == self.output
                && review.fps == (self.fps_numerator, self.fps_denominator)
                && review.normalize == self.normalize_loudness
                && (review.picture.is_some()
                    || self.audio_verification.is_some()
                    || review.light.is_some())
        })
    }
}

impl MovieReview {
    pub(super) fn light_label(&self) -> Option<String> {
        let light = self.light.as_ref()?;
        if !light.complete || light.frames_measured != light.binding.frames_expected {
            return None;
        }
        let label = match (self.key.delivery, light.binding.lane) {
            (MovieDelivery::Sdr(_), kinewright_core::DeliveryLane::SdrFromHdr) => "SDR",
            (MovieDelivery::YoutubeHlg, kinewright_core::DeliveryLane::YoutubeHlg) => "YouTube HLG",
            _ => return None,
        };
        Some(format!(
            "{label} · MaxCLL {:.1} nits · MaxFALL {:.1} nits",
            light.max_cll_nits, light.max_fall_nits
        ))
    }
}
