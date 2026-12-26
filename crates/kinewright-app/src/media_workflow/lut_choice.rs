use std::{collections::VecDeque, path::PathBuf};

use eframe::egui;
use kinewright_core::{ClipId, ColorStage, WorkingSpace};

use super::{LutEditContext, LutImportIntent};
use crate::{
    app::KinewrightApp,
    display_text::{ROW_CHARS, display_text},
};

pub(crate) fn lut_space_buttons(ui: &mut egui::Ui) -> Option<WorkingSpace> {
    let mut choice = None;
    for (space, label) in [
        (WorkingSpace::Sdr709, "Authored in Rec.709"),
        (WorkingSpace::Hdr2020, "Authored in Rec.2020"),
    ] {
        if ui.button(label).clicked() {
            choice = Some(space);
        }
    }
    choice
}

pub(crate) struct LutImportChoice {
    context: LutEditContext,
    intent: LutImportIntent,
    remaining: VecDeque<PathBuf>,
    chosen: Vec<(PathBuf, WorkingSpace)>,
}

impl KinewrightApp {
    pub(crate) fn import_picked_look(&mut self, path: Option<PathBuf>, clip: Option<ClipId>) {
        if let Some(path) = path {
            self.start_lut_import(
                path,
                LutImportIntent::Apply {
                    clip,
                    stage: ColorStage::Look,
                },
            );
        }
    }

    pub(crate) fn start_lut_import(&mut self, path: PathBuf, intent: LutImportIntent) {
        let context = self.lut_edit_context();
        if !matches!(intent, LutImportIntent::Apply { .. })
            || context.space() != WorkingSpace::Hdr2020
        {
            self.start_lut_import_as(path, WorkingSpace::Sdr709, intent);
            return;
        }
        if self.lut_import_store().is_none() {
            return;
        }
        if let Some(pending) = &mut self.lut_import_choice {
            if pending.intent == intent && pending.context.accepts_import(&context, &intent) {
                pending.context = context;
                pending.remaining.push_back(path);
                return;
            }
            self.status =
                "Previous look import cancelled. The project or selection changed.".into();
        }
        self.lut_import_choice = Some(LutImportChoice {
            context,
            intent,
            remaining: VecDeque::from([path]),
            chosen: Vec::new(),
        });
    }

    pub(crate) fn show_lut_import_choice(&mut self, ctx: &egui::Context) {
        let Some(mut pending) = self.lut_import_choice.take() else {
            return;
        };
        let current = self.lut_edit_context();
        if !pending.context.accepts_import(&current, &pending.intent) {
            self.status = "Look import cancelled. The project or selection changed.".into();
            return;
        }
        pending.context = current;
        let Some(path) = pending.remaining.front() else {
            return;
        };
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("import-lut")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let total = pending.chosen.len() + pending.remaining.len();
            let prefix = if total > 1 {
                format!("{}/{} · ", pending.chosen.len() + 1, total)
            } else {
                String::new()
            };
            ui.heading(display_text(&[&prefix, &name], ROW_CHARS))
                .on_hover_text(display_text(&[&path.to_string_lossy()], ROW_CHARS));
            ui.horizontal_wrapped(|ui| {
                let choice = lut_space_buttons(ui);
                cancel = ui.button("Cancel").clicked();
                choice
            })
            .inner
        });
        if cancel || modal.should_close() {
            return;
        }
        if let Some(space) = modal.inner {
            let path = pending.remaining.pop_front().expect("displayed file");
            pending.chosen.push((path, space));
            if pending.remaining.is_empty() {
                self.start_lut_import_batch(pending.chosen, pending.intent);
                return;
            }
        }
        self.lut_import_choice = Some(pending);
    }
}
