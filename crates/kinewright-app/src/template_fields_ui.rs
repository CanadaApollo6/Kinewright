use std::sync::Arc;

use eframe::egui;
use kinewright_agent::graphic_copy::{self, Field, Part};
use kinewright_core::{
    Command, CompositeId, CompositeShot, Document, IncidentSubject, MAIN_TIMELINE, OpError,
    Operation, TemplateField, TemplateFields, TimelineRevision,
};
use kinewright_project::operation_actor::Notification;

use crate::{
    app::KinewrightApp,
    graphic_copy_ui::{layer_label, part_key, refuses, reply_lost},
    mixer_ui::{record_keyed_rect, record_strip_rect},
    studio::Mode,
    theme::{self, color, space},
};

const FIXED_HEIGHT: f32 = 220.0;

struct Row {
    part: Part,
    layer: String,
    offered: bool,
    name: String,
}

struct Sent {
    revision: TimelineRevision,
    fields: TemplateFields,
}

pub(crate) struct TemplateFieldsDialog {
    session: u64,
    template: CompositeShot,
    rows: Result<Vec<Row>, String>,
    /// The draft is `TemplateFields::All`. Any change to a row makes it a
    /// selection.
    all: bool,
    sent: Option<Sent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Cancel,
    Save,
}

impl KinewrightApp {
    pub(crate) fn template_fields_button(&mut self, ui: &mut egui::Ui, shot: &CompositeShot) {
        let blocked = self.manual_edit_refusal();
        let mut button = ui
            .add_enabled(
                blocked.is_none(),
                egui::Button::new("Template fields…").small(),
            )
            .on_hover_text("Choose and name the words and colours a copy of this shot can change");
        if let Some(reason) = blocked {
            button = button.on_disabled_hover_text(reason);
        }
        record_keyed_rect("shot_template_fields", shot.id.0, button.rect);
        if button.clicked() {
            self.open_template_fields_dialog(shot.id);
        }
    }

    pub(crate) fn open_template_fields_dialog(&mut self, shot: CompositeId) {
        if let Some(reason) = self.manual_edit_refusal() {
            self.status = reason;
            return;
        }
        let session = self.focused();
        if self
            .template_fields_dialog
            .as_ref()
            .is_some_and(|open| open.session == session.id && open.template.id == shot)
        {
            return;
        }
        let document = &session.document;
        let Some(template) = document.composite(shot) else {
            return;
        };
        self.template_fields_dialog = Some(TemplateFieldsDialog {
            session: session.id,
            rows: graphic_copy::all_fields(document, shot)
                .map(|layers| rows(template, &layers, &template.template_fields)),
            all: template.template_fields == TemplateFields::All,
            template: template.clone(),
            sent: None,
        });
    }

    pub(crate) fn show_template_dialogs(&mut self, ctx: &egui::Context) {
        self.show_template_fields_dialog(ctx);
        self.show_graphic_picker(ctx);
        self.show_graphic_copy_dialog(ctx);
    }

    fn show_template_fields_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.template_fields_dialog.take() else {
            return;
        };
        let session = self.focused();
        if session.id != dialog.session
            || session.studio.mode != Mode::Editor
            || session.studio.selection.is_some()
        {
            return;
        }
        let document = Arc::clone(&session.document);
        let revision = session.revision;
        if let Some(sent) = dialog.sent.take_if(|sent| sent.revision != revision) {
            let saved = document
                .composite(dialog.template.id)
                .is_some_and(|shot| shot.template_fields == sent.fields);
            if saved {
                if let Some(copy) = &mut self.graphic_copy_dialog {
                    copy.refresh_fixed_copy(
                        dialog.session,
                        &dialog.template,
                        sent.fields,
                        &document,
                    );
                }
                self.status = format!("Saved the template fields of “{}”.", dialog.template.name);
                return;
            }
            "Another edit came first, so the template fields were not saved. Check them and save \
             again."
                .clone_into(&mut self.status);
        } else if reply_lost(session) {
            dialog.sent = None;
        }
        let blocked = self.manual_edit_refusal();
        let mut action = Action::Stay;
        egui::Window::new("Template fields")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                action = dialog.show(ui, &document, blocked.as_deref());
            });
        match action {
            Action::Stay => self.template_fields_dialog = Some(dialog),
            Action::Cancel => {}
            Action::Save => self.save_template_fields(dialog, &document),
        }
    }

    fn save_template_fields(&mut self, mut dialog: TemplateFieldsDialog, document: &Document) {
        if let Ok(fields) = dialog.draft(document) {
            let expected = self.focused().revision;
            let command = Command::DoBatchIfRevision {
                expected,
                operations: vec![Operation::SetTemplateFields {
                    composite: dialog.template.id,
                    fields: fields.clone(),
                }],
            };
            if let Err(error) = self
                .focused_mut()
                .send_manual_to(MAIN_TIMELINE, command, None)
            {
                self.note_manual_send_error(
                    error,
                    IncidentSubject::Project,
                    "Core actor stopped while saving template fields",
                );
            } else {
                dialog.sent = Some(Sent {
                    revision: expected,
                    fields,
                });
            }
        }
        self.template_fields_dialog = Some(dialog);
    }
}

impl TemplateFieldsDialog {
    pub(crate) fn observe_reply(&mut self, session: u64, reply: &Notification) {
        if self.session != session {
            return;
        }
        let shot = self.template.id;
        self.sent.take_if(|sent| {
            refuses(reply, |operation| {
                matches!(
                    operation,
                    Operation::SetTemplateFields { composite, fields }
                        if *composite == shot && *fields == sent.fields
                )
            })
        });
    }

    fn draft(&self, document: &Document) -> Result<TemplateFields, String> {
        if document.composite(self.template.id) != Some(&self.template) {
            return Err(format!(
                "“{}” changed after you opened this. Cancel, then choose Template fields… again.",
                self.template.name
            ));
        }
        if self.all && (self.rows.is_ok() || self.template.template_fields != TemplateFields::All) {
            return Ok(TemplateFields::All);
        }
        let rows = self.rows.as_ref().map_err(Clone::clone)?;
        let fields = TemplateFields::Selected(
            rows.iter()
                .filter(|row| row.offered)
                .map(|row| TemplateField {
                    clip: row.part.clip,
                    name: row.name.trim().to_owned(),
                    outline: row.part.outline,
                })
                .collect(),
        );
        fields
            .validate(self.template.id, &self.template.tracks)
            .map_err(|error| match error {
                OpError::InvalidTemplateFields { reason, .. } => {
                    format!("Can’t save because {reason}.")
                }
                error => error.to_string(),
            })?;
        Ok(fields)
    }

    fn show(&mut self, ui: &mut egui::Ui, document: &Document, blocked: Option<&str>) -> Action {
        let screen = ui.ctx().content_rect().size();
        ui.set_width((screen.x - space::EIGHT).clamp(180.0, 340.0));
        egui::ScrollArea::vertical()
            .id_salt("template-fields")
            .max_height((screen.y - FIXED_HEIGHT).clamp(80.0, 420.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add_enabled_ui(self.sent.is_none(), |ui| self.controls(ui));
            });
        ui.separator();
        let ready = if let Some(reason) = blocked {
            ui.colored_label(color::STATUS_WARNING, reason);
            false
        } else if self.sent.is_some() {
            ui.label("Saving the template fields…");
            false
        } else {
            match self.draft(document) {
                Ok(fields) => {
                    ui.label(self.summary(&fields));
                    fields != self.template.template_fields
                }
                Err(reason) => {
                    ui.colored_label(color::STATUS_DANGER, reason);
                    false
                }
            }
        };
        ui.separator();
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let save = ui.add_enabled(ready, egui::Button::new("Save"));
            record_strip_rect("template_fields_save", save.rect);
            if save.clicked() {
                action = Action::Save;
            }
            let can_reset = blocked.is_none()
                && self.sent.is_none()
                && !self.all
                && document.composite(self.template.id) == Some(&self.template);
            let reset = ui
                .add_enabled(can_reset, egui::Button::new("Reset"))
                .on_hover_text("Let every title and colour change again. Save to keep the reset");
            record_strip_rect("template_fields_reset", reset.rect);
            if reset.clicked() {
                self.reset(document);
            }
            let cancel = ui.button(if self.sent.is_some() {
                "Close"
            } else {
                "Cancel"
            });
            record_strip_rect("template_fields_cancel", cancel.rect);
            if cancel.clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    fn reset(&mut self, document: &Document) {
        if let Ok(layers) = graphic_copy::all_fields(document, self.template.id) {
            self.rows = Ok(rows(&self.template, &layers, &TemplateFields::All));
        }
        self.all = true;
    }

    fn summary(&self, fields: &TemplateFields) -> String {
        if self.rows.is_err() {
            return "Save to remove the field list from this shot.".to_owned();
        }
        let count = self.rows.as_ref().map_or(0, Vec::len);
        match fields {
            TemplateFields::All => {
                "Every title and colour can change, labelled by its layer.".to_owned()
            }
            TemplateFields::Selected(selected) if selected.is_empty() => {
                "Every layer is fixed. A copy will look the same as this shot.".to_owned()
            }
            TemplateFields::Selected(selected) => {
                format!("{} of {count} fields can change.", selected.len())
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let Ok(rows) = &mut self.rows else {
            return;
        };
        ui.label(format!(
            "Tick what a copy of “{}” can change, and name it. The rest stays fixed.",
            self.template.name
        ));
        theme::apply_input_visuals(ui);
        for row in rows {
            ui.add_space(space::TWO);
            let offered = ui
                .scope(|ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    ui.checkbox(&mut row.offered, row.layer.as_str())
                })
                .inner;
            let key = part_key(row.part);
            record_keyed_rect("template_field_offered", key, offered.rect);
            if offered.changed() {
                self.all = false;
            }
            if row.offered {
                let name = ui
                    .add(
                        egui::TextEdit::singleline(&mut row.name)
                            .id_salt(("template-field-name", key))
                            .desired_width(f32::INFINITY)
                            .hint_text("Field name"),
                    )
                    .labelled_by(offered.id);
                record_keyed_rect("template_field_name", key, name.rect);
                if name.changed() {
                    self.all = false;
                }
            }
        }
    }
}

/// One row for each layer a copy could change: the chosen fields in their
/// author's order, then the fixed layers from the bottom track up.
fn rows(template: &CompositeShot, layers: &[Field], fields: &TemplateFields) -> Vec<Row> {
    let (mut texts, mut colours, mut outlines) = (0, 0, 0);
    let mut rows: Vec<_> = layers
        .iter()
        .map(|layer| {
            let (kind, number) = match layer {
                Field::Text { .. } => ("Text", &mut texts),
                Field::Color { .. } => ("Colour", &mut colours),
                Field::Outline { .. } => ("Outline colour", &mut outlines),
            };
            let part = layer.part();
            *number += 1;
            Row {
                part,
                layer: layer_label(template, part),
                offered: true,
                name: if *number == 1 {
                    kind.to_owned()
                } else {
                    format!("{kind} {number}")
                },
            }
        })
        .collect();
    if let TemplateFields::Selected(selected) = fields {
        let is = |field: &TemplateField, part: Part| {
            (field.clip, field.outline) == (part.clip, part.outline)
        };
        for row in &mut rows {
            match selected.iter().find(|field| is(field, row.part)) {
                Some(field) => row.name.clone_from(&field.name),
                None => row.offered = false,
            }
        }
        rows.sort_by_key(|row| {
            selected
                .iter()
                .position(|field| is(field, row.part))
                .unwrap_or(usize::MAX)
        });
    }
    rows
}

#[cfg(test)]
#[path = "template_fields_ui_tests.rs"]
mod tests;
