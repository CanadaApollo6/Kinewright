use super::{Icon, KinewrightApp, MaterialTab};
use crate::{
    mixer_ui::record_strip_rect,
    studio::Mode,
    theme::{self, color, size, space},
};
use eframe::egui;

pub(super) const DESKTOP_WIDTH: f32 = 1000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Dock {
    #[default]
    Timeline,
    Transcript,
    Mixer,
    Media,
    Inspector,
    Chat,
    Threads,
}

impl KinewrightApp {
    pub(super) fn in_compact_editor(&self, ctx: &egui::Context) -> bool {
        let studio = &self.focused().studio;
        ctx.content_rect().width() < DESKTOP_WIDTH
            && studio.mode == Mode::Editor
            && studio.selection.is_none()
    }

    pub(crate) fn open_mixer(&mut self, ctx: &egui::Context) {
        if self.in_compact_editor(ctx) {
            self.compact_dock = Dock::Mixer;
        } else {
            self.show_material_strip = true;
            self.material_tab = MaterialTab::Mixer;
        }
    }

    pub(super) fn compact_editor(&mut self, ui: &mut egui::Ui) {
        let height = ui.available_height();
        let monitor = (ui.available_width() * 9.0 / 16.0 + 128.0).min(height * 0.60);
        let monitor = egui::Panel::top("compact-monitor")
            .default_size(monitor)
            .resizable(true)
            .size_range(240.0..=(height - 240.0).max(240.0))
            .frame(theme::panel_frame().fill(color::CANVAS))
            .show(ui, |ui| {
                // The panel keeps its content's height. Fill it, or each lost scroll bar shrinks it.
                ui.set_min_height(ui.available_height());
                ui.spacing_mut().item_spacing.x = space::ONE;
                ui.horizontal(|ui| {
                    if ui.selectable_label(false, "Studio").clicked() {
                        self.focused_mut().studio.mode = Mode::Studio;
                    }
                    self.file_menu(ui);
                    ui.menu_button("Edit", |ui| self.clipboard_menu(ui));
                    let recording = !matches!(self.recording, crate::recording::Recorder::Idle);
                    ui.menu_button("Project", |ui| {
                        self.project_menu(ui);
                        self.view_menu(ui);
                        self.look_menu(ui, crate::media_workflow::choose_lut_file);
                        if !recording {
                            self.record_control(ui);
                        }
                    });
                    if recording {
                        self.record_control(ui);
                        if ui.available_width() < 120.0 {
                            return;
                        }
                    }
                    ui.separator();
                    let name = egui::RichText::new(self.focused().display_name()).strong();
                    ui.add_sized(
                        [ui.available_width() * 0.5, size::CONTROL_HEIGHT],
                        egui::Label::new(name).truncate(),
                    );
                    self.toolbar_status(ui);
                });
                self.compact_monitor(ui);
            });
        record_strip_rect("compact_monitor", monitor.response.rect);
        egui::CentralPanel::default()
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                self.compact_tabs(ui);
                ui.separator();
                let dock = self.compact_dock;
                egui::ScrollArea::both()
                    .id_salt(("compact-dock", self.focused().id, dock))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match dock {
                        Dock::Timeline => self.timeline(ui),
                        Dock::Transcript => self.transcript_panel(ui),
                        Dock::Mixer => self.mixer_panel(ui),
                        Dock::Media => self.media_bin(ui),
                        Dock::Inspector => {
                            self.inspector(ui);
                            self.color_scopes_panel(ui);
                        }
                        Dock::Chat => self.agent_panel(ui),
                        Dock::Threads => self.thread_rail(ui),
                    });
            });
        self.matte_overlay.expire_unreported();
    }

    fn compact_monitor(&mut self, ui: &mut egui::Ui) {
        if self.edit_loop.is_none() {
            let transport = egui::Panel::bottom("compact-transport")
                .show_separator_line(false)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if ui.available_width() < 420.0 {
                                ui.spacing_mut().slider_width = 48.0;
                            }
                            self.transport(ui);
                        });
                });
            record_strip_rect("compact_transport", transport.response.rect);
        }
        let source = self.compact_dock == Dock::Media && self.focused().selected_asset.is_some();
        egui::ScrollArea::both()
            .id_salt(("compact-viewer", source, self.edit_loop.is_some()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.edit_loop.is_some() {
                    self.edit_loop_monitor(ui);
                } else if source {
                    self.preview(ui);
                } else {
                    let controls = size::CONTROL_HEIGHT + ui.spacing().item_spacing.y;
                    self.program_viewer(ui, (ui.available_height() - controls).max(112.0));
                }
            });
    }

    fn compact_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = space::ONE;
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let active = self.active_thread();
            let chat_pending = !active.pending_confirmations.is_empty();
            let other_pending = self
                .projects
                .iter()
                .flat_map(|project| &project.threads)
                .any(|thread| thread.id != active.id && !thread.pending_confirmations.is_empty());
            for (tab, name, pending) in [
                (Dock::Timeline, "Timeline", false),
                (Dock::Transcript, "Transcript", false),
                (Dock::Mixer, "Mixer", false),
                (Dock::Media, "Media", false),
                (Dock::Inspector, "Inspector", false),
                (Dock::Chat, "Chat", chat_pending),
                (Dock::Threads, "Threads", other_pending),
            ] {
                if pending {
                    let alert = Icon::Alert.image(size::ICON_SM).tint(color::STATUS_WARNING);
                    ui.selectable_value(&mut self.compact_dock, tab, (alert, name));
                } else {
                    ui.selectable_value(&mut self.compact_dock, tab, name);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
