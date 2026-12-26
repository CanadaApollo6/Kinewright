use super::{EditLoop, Handle, State};
use crate::{
    app::KinewrightApp,
    icons::{self, Icon},
    keys::KeyAction,
    theme::{self, color, size, space},
    timeline_ui::format_timecode,
};
use eframe::egui::{self, RichText};
use kinewright_core::TimeCode;
use kinewright_media::ComparisonSide;
use std::sync::atomic::Ordering;

fn handle_picker(ui: &mut egui::Ui, name: &str, value: &mut Handle) {
    ui.label(name);
    let choices = [
        (Handle::Half, "0.5 s"),
        (Handle::One, "1 s"),
        (Handle::Two, "2 s"),
    ];
    for (length, text) in choices {
        ui.selectable_value(value, length, text);
    }
}

impl KinewrightApp {
    pub(crate) fn edit_loop_monitor(&mut self, ui: &mut egui::Ui) {
        let Some(review) = self.edit_loop.as_mut() else {
            return;
        };
        let mut close = false;
        let mut action = None;
        ui.horizontal(|ui| {
            ui.colored_label(color::ACCENT, RichText::new("LOOP CUT").strong());
            ui.label(
                RichText::new(format_timecode(review.cut, review.document.fps))
                    .font(theme::timecode_font()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui
                    .button("Exit")
                    .on_hover_text("Stop looping (Esc or Shift+Space)")
                    .clicked();
                if ui
                    .button("Next")
                    .on_hover_text("Next edit (Down)")
                    .clicked()
                {
                    action = Some(KeyAction::NextEdit);
                }
                if ui
                    .button("Prev")
                    .on_hover_text("Previous edit (Up)")
                    .clicked()
                {
                    action = Some(KeyAction::PreviousEdit);
                }
            });
        });
        review.picture(ui);
        review.waveform(ui);
        ui.horizontal(|ui| {
            let playing = review.paused.is_none();
            let toggle = if playing { Icon::Pause } else { Icon::Play };
            if icons::transport_button(ui, Icon::StepBack, "Previous frame (Left)", false).clicked()
            {
                action = Some(KeyAction::StepBackward);
            }
            if icons::transport_button(ui, toggle, "Play or pause (Space)", playing).clicked() {
                action = Some(KeyAction::TogglePlayback);
            }
            if icons::transport_button(ui, Icon::StepForward, "Next frame (Right)", false).clicked()
            {
                action = Some(KeyAction::StepForward);
            }
            let at = review.display_position();
            ui.label(
                RichText::new(format_timecode(at, review.document.fps))
                    .font(theme::timecode_font()),
            );
            let delta = at.0 - review.cut.0;
            if ui
                .button(
                    RichText::new(format!("{delta:+}f"))
                        .color(color::ACCENT)
                        .monospace(),
                )
                .on_hover_text("Frames from the cut. Click to pause on the cut.")
                .clicked()
            {
                review.seek(review.cut);
            }
        });
        let handles = (review.before, review.after);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = space::ONE;
            handle_picker(ui, "Before", &mut review.before);
            ui.separator();
            handle_picker(ui, "After", &mut review.after);
        });
        if handles != (review.before, review.after) {
            review.restart();
        }
        if close {
            self.edit_loop = None;
        } else if let Some(key) = action {
            self.edit_loop_key(key);
        }
    }
}

impl EditLoop {
    fn display_position(&self) -> TimeCode {
        match &self.state {
            State::Ready(p, _) => p.frame_for_display(self.redraw).0,
            _ => self.position(),
        }
    }

    fn picture(&mut self, ui: &mut egui::Ui) {
        let height = (ui.available_width() * 9.0 / 16.0)
            .clamp(112.0, (ui.available_height() * 0.46).max(112.0));
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        ui.painter().rect_filled(rect, 3, color::LETTERBOX);
        if let State::Ready(p, texture) = &mut self.state
            && let Some((id, size)) = texture.current(ui.ctx(), p, self.redraw)
        {
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            egui::Image::new((id, size * scale)).paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), size * scale),
            );
            if let Some(preview) = crate::preview_ui::hdr::Preview::resolve(&self.document) {
                preview.show(ui);
            }
            return;
        }
        let range = self.range();
        let count = match &self.state {
            State::Loading(load) => load.progress.load(Ordering::Relaxed),
            _ => 0,
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            format!(
                "Preparing loop   {count} / {} frames",
                range.end.0 - range.start.0
            ),
            theme::code_font(),
            color::TEXT_SECONDARY,
        );
        if matches!(self.state, State::Queued) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    fn waveform(&mut self, ui: &mut egui::Ui) {
        let range = self.range();
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 36.0),
            egui::Sense::click_and_drag(),
        );
        let count = u16::try_from(range.end.0 - range.start.0).unwrap_or(1);
        let width = rect.width() / f32::from(count);
        let x = |at: TimeCode| {
            rect.left() + f32::from(u16::try_from(at.0 - range.start.0).unwrap_or_default()) * width
        };
        if let Some(pos) = response.interact_pointer_pos() {
            let index = (1..count)
                .take_while(|&i| rect.left() + f32::from(i) * width <= pos.x)
                .last()
                .unwrap_or_default();
            self.seek(TimeCode(range.start.0 + i64::from(index)));
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3, color::LETTERBOX);
        painter.hline(rect.x_range(), rect.center().y, (1.0, color::BORDER_STRONG));
        if let State::Ready(p, _) = &self.state {
            for (index, peak) in (0..count).zip(p.peaks(ComparisonSide::A)) {
                let at = TimeCode(range.start.0 + i64::from(index));
                let height = peak.sqrt().min(1.0) * (rect.height() - 4.0);
                let tint = if at < self.cut {
                    color::TEXT_SECONDARY
                } else {
                    color::ACCENT
                };
                painter.rect_filled(
                    egui::Rect::from_center_size(
                        egui::pos2(x(at) + width * 0.5, rect.center().y),
                        egui::vec2((width - 1.0).max(1.0), height),
                    ),
                    1,
                    tint,
                );
            }
        }
        painter.vline(x(self.cut), rect.y_range(), (2.0, color::STATUS_WARNING));
        painter.vline(
            x(self.display_position()) + 0.5 * width,
            rect.y_range(),
            (2.0, color::TEXT_PRIMARY),
        );
        response
            .on_hover_text("Drag to pause and inspect the mix frame by frame. Gold marks the cut.");
    }

    pub(crate) fn paint_ruler(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        x: impl Fn(TimeCode) -> f32,
    ) {
        let range = self.range();
        let band = egui::Rect::from_min_max(
            egui::pos2(x(range.start), rect.top()),
            egui::pos2(x(range.end), rect.top() + size::RULER_HEIGHT),
        );
        painter.rect_filled(band, 0, color::ACCENT_WASH);
        painter.hline(band.x_range(), band.bottom() - 1.0, (2.0, color::ACCENT));
        painter.vline(x(self.cut), band.y_range(), (3.0, color::STATUS_WARNING));
        if matches!(self.state, State::Ready(..)) {
            painter.vline(
                x(self.display_position()),
                rect.y_range(),
                (1.5, color::TEXT_PRIMARY),
            );
        }
    }
}
