//! Monitor status follows the picture that reached the viewer.

use eframe::egui;
use kinewright_core::{DeliveryLane, Document, IntentId, IntentParams, WorkingSpace};

use crate::{
    app::KinewrightApp,
    theme::{self, color, space, type_size},
};

#[derive(Clone, Copy)]
pub(crate) struct Preview {
    peak: u32,
    ceiling: Option<u32>,
    clip_gamut: bool,
}

impl Preview {
    pub(crate) fn resolve(document: &Document) -> Option<Self> {
        let management = &document.color_context.management;
        if management.working_reference.space != WorkingSpace::Hdr2020 {
            return None;
        }
        let target = management.resolve_output(DeliveryLane::PreviewSdr).ok()?;
        let ceiling = match target.tone_intent.params {
            IntentParams::Eetf {
                source_ceiling_nits,
            } => source_ceiling_nits,
            IntentParams::Empty => None,
        };
        Some(Self {
            peak: target.target_peak_nits?,
            ceiling,
            clip_gamut: target.gamut_intent.id == IntentId::HardClipInspect,
        })
    }

    fn label(self, compact: bool) -> String {
        let prefix = if compact { "" } else { "SDR preview · " };
        let tone = match (self.ceiling, compact) {
            (Some(_), _) => "EETF",
            (None, true) => "Clip",
            (None, false) => "Hard clip",
        };
        let gamut = match (self.clip_gamut, compact) {
            (true, _) => "Clip gamut",
            (false, true) => "Gamut fit",
            (false, false) => "Compress gamut",
        };
        format!("{prefix}{} nits · {tone} · {gamut}", self.peak)
    }

    fn details(self, response: egui::Response) {
        response.on_hover_ui(|ui| {
            ui.label(self.label(false));
            if let Some(ceiling) = self.ceiling {
                ui.label(format!("EETF ceiling · {ceiling} nits"));
            }
            ui.label("Project color → SDR preview");
        });
    }

    /// A/B already leaves a gap between the picture and the waveform.
    pub(crate) fn above_waveform(self, ui: &egui::Ui, picture: egui::Rect) {
        let strip = egui::Rect::from_min_size(
            picture.left_bottom(),
            egui::vec2(picture.width(), ui.spacing().item_spacing.y + space::TWO),
        );
        let painter = ui.painter_at(strip);
        let text = self.single_line(&painter, strip.width());
        let rect = egui::Rect::from_center_size(strip.center(), text.size());
        painter.galley(rect.min, text, color::TEXT_SECONDARY);
        self.details(ui.interact(strip, ui.id().with("preview-status"), egui::Sense::hover()));
    }

    fn single_line(self, painter: &egui::Painter, width: f32) -> std::sync::Arc<egui::Galley> {
        let full = painter.layout_no_wrap(
            self.label(false),
            theme::medium(type_size::CAPTION),
            color::TEXT_SECONDARY,
        );
        if full.size().x <= width {
            return full;
        }
        painter.layout_no_wrap(
            format!("SDR preview · {}", self.label(true)),
            theme::medium(type_size::MICRO),
            color::TEXT_SECONDARY,
        )
    }

    pub(crate) fn show(self, ui: &mut egui::Ui) {
        let text = egui::RichText::new(self.label(false))
            .font(theme::medium(type_size::CAPTION))
            .color(color::TEXT_SECONDARY);
        self.details(ui.add(egui::Label::new(text).wrap()));
    }
}

// The presenter may rebind the same texture after layout. A change of texture
// route instead leaves the old texture in this pass's image mesh.
pub(crate) struct Caption {
    painter: egui::Painter,
    slot: egui::layers::ShapeIdx,
    texture: egui::TextureId,
    strip: egui::Response,
    program: Option<(egui::Rect, egui::Rect)>,
}

impl Caption {
    pub(super) fn program(
        ui: &egui::Ui,
        texture: egui::TextureId,
        frame: egui::Rect,
        image: egui::Rect,
    ) -> Self {
        let strip = egui::Rect::from_min_max(
            frame.left_bottom() - egui::vec2(0.0, space::FOUR),
            frame.max,
        );
        Self::reserve(ui, texture, strip, Some((frame, image)))
    }

    pub(crate) fn studio(ui: &egui::Ui, texture: egui::TextureId, picture: egui::Rect) -> Self {
        let strip = egui::Rect::from_min_size(
            picture.left_bottom(),
            egui::vec2(picture.width(), space::THREE + space::HALF),
        );
        Self::reserve(ui, texture, strip, None)
    }

    fn reserve(
        ui: &egui::Ui,
        texture: egui::TextureId,
        strip: egui::Rect,
        program: Option<(egui::Rect, egui::Rect)>,
    ) -> Self {
        let painter = ui.painter_at(program.map_or(strip, |(frame, _)| frame));
        let slot = painter.add(egui::Shape::Noop);
        let strip = ui.interact(strip, ui.id().with("preview-status"), egui::Sense::hover());
        Self {
            painter,
            slot,
            texture,
            strip,
            program,
        }
    }

    pub(crate) fn finish(self, app: &KinewrightApp) {
        let Some(cell) = app.presenter.bound() else {
            return;
        };
        if app.presenter.stale()
            || app
                .program_picture()
                .is_none_or(|(id, _)| id != self.texture)
        {
            if let Some((_, image)) = self.program {
                self.painter
                    .set(self.slot, super::stale_caption(&self.painter, image));
            }
            return;
        }
        let document = cell.context.as_ref().map_or_else(
            || app.program_document(),
            |context| context.inputs.document(),
        );
        let Some(preview) = Preview::resolve(document) else {
            return;
        };
        let ink = color::TEXT_SECONDARY;
        let strip = self.strip.rect;
        let mut text = preview.single_line(&self.painter, strip.width());
        if text.size().x + space::TWO > strip.width()
            && let Some((frame, image)) = self.program
        {
            let top = (image.top() - frame.top() - space::THREE).min(space::TWO);
            self.painter.text(
                frame.right_top() + egui::vec2(-space::TWO, top),
                egui::Align2::RIGHT_TOP,
                "SDR preview",
                theme::semibold(type_size::MICRO),
                ink,
            );
            text = self.painter.layout_no_wrap(
                preview.label(true),
                theme::medium(type_size::MICRO),
                ink,
            );
        }
        let rect = egui::Rect::from_center_size(strip.center(), text.size());
        self.painter
            .set(self.slot, egui::Shape::galley(rect.min, text, ink));
        preview.details(self.strip);
    }
}
