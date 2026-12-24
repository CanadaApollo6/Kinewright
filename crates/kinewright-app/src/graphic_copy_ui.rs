use std::sync::Arc;

use eframe::egui;
use kinewright_agent::graphic_copy::{self, Field, Plan};
use kinewright_core::{
    COMPOSITE_NAME_MAX_BYTES, ClipContent, ClipId, Command, CompositeId, CompositeShot, Document,
    Event, IncidentSubject, MAIN_TIMELINE, TimeCode, TimelineRevision,
};

use kinewright_project::operation_actor::Notification;

use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    sound_cue_ui::moment,
    studio::Mode,
    theme::{self, color, space},
    timeline_ui::{format_timecode, lane_caption},
};

const FIXED_HEIGHT: f32 = 220.0;

struct Planned {
    document: Arc<Document>,
    at: TimeCode,
    plan: Result<Plan, String>,
}

struct Sent {
    revision: TimelineRevision,
    composite: CompositeId,
    name: String,
}

pub(crate) struct GraphicCopyDialog {
    session: u64,
    template: CompositeShot,
    name: String,
    fields: Result<Vec<Field>, String>,
    planned: Option<Planned>,
    sent: Option<Sent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Cancel,
    Place,
}

impl KinewrightApp {
    pub(crate) fn graphic_copy_button(&mut self, ui: &mut egui::Ui, shot: &CompositeShot) {
        if !has_title(shot) {
            return;
        }
        let blocked = self.graphic_copy_block();
        let mut button = ui
            .add_enabled(
                blocked.is_none(),
                egui::Button::new("Use as template…").small(),
            )
            .on_hover_text(
                "Place a separate copy with its own words and colours. This shot does not change",
            );
        if let Some(reason) = blocked {
            button = button.on_disabled_hover_text(reason);
        }
        record_keyed_rect("shot_template", shot.id.0, button.rect);
        if button.clicked() {
            self.open_graphic_copy_dialog(shot.id);
        }
    }

    pub(crate) fn open_graphic_copy_dialog(&mut self, shot: CompositeId) {
        if let Some(reason) = self.graphic_copy_block() {
            self.status = reason;
            return;
        }
        let session = self.focused();
        if self
            .graphic_copy_dialog
            .as_ref()
            .is_some_and(|open| open.session == session.id && open.template.id == shot)
        {
            return;
        }
        let document = &session.document;
        let Some(template) = document.composite(shot) else {
            return;
        };
        self.graphic_copy_dialog = Some(GraphicCopyDialog {
            session: session.id,
            name: copy_name(document, &template.name),
            fields: graphic_copy::fields(document, shot),
            template: template.clone(),
            planned: None,
            sent: None,
        });
    }

    fn graphic_copy_block(&self) -> Option<String> {
        if let Some(reason) = self.manual_edit_refusal() {
            Some(reason)
        } else if self.focused().open_timeline() != MAIN_TIMELINE {
            Some("Step out to the main timeline to place a copy there.".to_owned())
        } else if self.edit_loop.is_some() {
            Some("Close Loop Cut to place a copy at the playhead.".to_owned())
        } else if self.playing {
            Some("Pause playback to place a copy at the playhead.".to_owned())
        } else {
            None
        }
    }

    pub(crate) fn show_graphic_copy_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.graphic_copy_dialog.take() else {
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
        let at = session.main_position();
        if let Some(sent) = dialog.sent.take_if(|sent| sent.revision != revision) {
            let placed = document
                .composite(sent.composite)
                .is_some_and(|shot| shot.name == sent.name);
            if placed {
                self.status = format!(
                    "Placed “{}”. Open it to make changes. “{}” is unchanged.",
                    sent.name, dialog.template.name
                );
                return;
            }
            "Another edit came first, so the copy was not placed. Check it and place it again."
                .clone_into(&mut self.status);
        } else if session
            .ja1
            .as_ref()
            .is_some_and(|attachment| attachment.read_only() && !attachment.manual_edits_pending())
        {
            // Host recovery can drop an unaccepted edit without a final reply.
            dialog.sent = None;
        }
        let blocked = self.graphic_copy_block();
        let mut action = Action::Stay;
        egui::Window::new("Use as template")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                action = dialog.show(ui, &document, at, blocked.as_deref());
            });
        match action {
            Action::Stay => self.graphic_copy_dialog = Some(dialog),
            Action::Cancel => {}
            Action::Place => self.place_graphic_copy(dialog),
        }
    }

    fn place_graphic_copy(&mut self, mut dialog: GraphicCopyDialog) {
        if let Some(Planned { plan: Ok(plan), .. }) = dialog.planned.take() {
            let expected = self.focused().revision;
            let command = Command::DoBatchIfRevision {
                expected,
                operations: plan.operations,
            };
            if let Err(error) = self
                .focused_mut()
                .send_manual_to(MAIN_TIMELINE, command, None)
            {
                self.note_manual_send_error(
                    error,
                    IncidentSubject::Project,
                    "Core actor stopped while placing a copy of a shot",
                );
            } else {
                dialog.sent = Some(Sent {
                    revision: expected,
                    composite: plan.composite,
                    name: dialog.name.trim().to_owned(),
                });
            }
        }
        self.graphic_copy_dialog = Some(dialog);
    }
}

impl GraphicCopyDialog {
    pub(crate) fn observe_reply(&mut self, session: u64, reply: &Notification) {
        if self.session != session || crate::manual_edits::is_backpressure(reply) {
            return;
        }
        self.sent.take_if(|sent| match reply {
            Ok(Event::BatchRejected { operations, .. }) => matches!(
                operations.first(),
                Some(kinewright_core::Operation::AddComposite { composite, name })
                    if sent.composite == *composite && sent.name == *name
            ),
            Ok(Event::MutationRefused { token, .. }) => token.is_none(),
            Err(refusal) => refusal.token.is_none(),
            _ => false,
        });
    }

    fn plan(&mut self, document: &Arc<Document>, at: TimeCode) -> &Result<Plan, String> {
        let held = self
            .planned
            .take()
            .filter(|held| Arc::ptr_eq(&held.document, document) && held.at == at);
        let planned = held.unwrap_or_else(|| Planned {
            document: Arc::clone(document),
            at,
            plan: self.make_plan(document, at),
        });
        &self.planned.insert(planned).plan
    }

    fn make_plan(&self, document: &Document, at: TimeCode) -> Result<Plan, String> {
        let fields = self.fields.as_ref().map_err(Clone::clone)?;
        if document.composite(self.template.id) != Some(&self.template) {
            return Err(format!(
                "“{}” changed after you opened this. Cancel, then choose Use as template… again.",
                self.template.name
            ));
        }
        graphic_copy::plan(document, self.template.id, &self.name, at, None, fields)
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        at: TimeCode,
        blocked: Option<&str>,
    ) -> Action {
        let screen = ui.ctx().content_rect().size();
        ui.set_width((screen.x - space::EIGHT).clamp(180.0, 340.0));
        egui::ScrollArea::vertical()
            .id_salt("graphic-copy-fields")
            .max_height((screen.y - FIXED_HEIGHT).clamp(80.0, 420.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let changed = ui
                    .add_enabled_ui(self.sent.is_none(), |ui| self.controls(ui))
                    .inner;
                if changed {
                    self.planned = None;
                }
            });
        ui.separator();
        let ready = if let Some(reason) = blocked {
            ui.colored_label(color::STATUS_WARNING, reason);
            false
        } else if self.sent.is_some() {
            ui.label("Placing the copy…");
            false
        } else {
            match self.plan(document, at) {
                Ok(plan) => {
                    ui.label(format!("Main timeline: {}", moment(at, document)));
                    ui.label(format!(
                        "Length: {} · Track: {}",
                        format_timecode(plan.duration, document.fps),
                        track_name(plan, document)
                    ));
                    true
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
            let place = ui.add_enabled(ready, egui::Button::new("Place copy"));
            record_strip_rect("graphic_copy_place", place.rect);
            if place.clicked() {
                action = Action::Place;
            }
            let cancel = ui.button(if self.sent.is_some() {
                "Close"
            } else {
                "Cancel"
            });
            record_strip_rect("graphic_copy_cancel", cancel.rect);
            if cancel.clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let Ok(fields) = &mut self.fields else {
            return false;
        };
        ui.label(format!(
            "Makes a separate shot from “{}”. The original and everywhere it is used stay as \
             they are.",
            self.template.name
        ));
        ui.add_space(space::TWO);
        theme::apply_input_visuals(ui);
        ui.label("Name of the copy");
        let name = ui.add(
            egui::TextEdit::singleline(&mut self.name)
                .id_salt("graphic-copy-name")
                .desired_width(f32::INFINITY),
        );
        record_strip_rect("graphic_copy_name", name.rect);
        let mut changed = name.changed();
        for field in fields {
            ui.add_space(space::TWO);
            let (Field::Text { clip, .. } | Field::Color { clip, .. }) = field;
            let label = layer_label(&self.template, *clip);
            ui.add(egui::Label::new(label).truncate());
            changed |= match field {
                Field::Text { clip, value } => {
                    let text = ui.add(
                        egui::TextEdit::multiline(value)
                            .id_salt(("graphic-copy-text", clip.0))
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("Title text"),
                    );
                    record_keyed_rect("graphic_copy_text", clip.0, text.rect);
                    text.changed()
                }
                Field::Color { clip, value } => color_field(ui, *clip, value),
            };
        }
        changed
    }
}

fn color_field(ui: &mut egui::Ui, clip: ClipId, value: &mut kinewright_core::SolidColor) -> bool {
    ui.horizontal(|ui| {
        let mut rgb = [value.r, value.g, value.b];
        let mut changed = ui.color_edit_button_srgb(&mut rgb).changed();
        for (channel, (kind, prefix, name)) in rgb.iter_mut().zip([
            ("graphic_copy_red", "R ", "Red"),
            ("graphic_copy_green", "G ", "Green"),
            ("graphic_copy_blue", "B ", "Blue"),
        ]) {
            let field = ui
                .add(egui::DragValue::new(channel).range(0..=255).prefix(prefix))
                .on_hover_text(format!("{name}, 0–255"));
            record_keyed_rect(kind, clip.0, field.rect);
            changed |= field.changed();
        }
        [value.r, value.g, value.b] = rgb;
        changed
    })
    .inner
}

fn has_title(shot: &CompositeShot) -> bool {
    shot.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .any(|clip| matches!(clip.content, ClipContent::Title(_)))
}

fn layer_label(template: &CompositeShot, clip: ClipId) -> String {
    template
        .tracks
        .iter()
        .enumerate()
        .find_map(|(index, track)| {
            let held = track.clips.iter().find(|held| held.id == clip)?;
            let lane = lane_caption(track, index).0;
            let layer = match &held.content {
                ClipContent::Title(title) => {
                    let words: Vec<_> = title.text.split_whitespace().collect();
                    format!("title “{}”", words.join(" "))
                }
                _ => "solid colour".to_owned(),
            };
            Some(format!("{lane} · layer {clip} · {layer}"))
        })
        .unwrap_or_else(|| format!("layer {clip}"))
}

fn track_name(plan: &Plan, document: &Document) -> String {
    if plan.creates_track {
        return "new video track on top".to_owned();
    }
    document
        .tracks
        .iter()
        .enumerate()
        .find(|(_, track)| track.id == plan.track)
        .map_or_else(
            || format!("track {}", plan.track),
            |(index, track)| lane_caption(track, index).0,
        )
}

fn copy_name(document: &Document, template: &str) -> String {
    let base = template
        .rsplit_once(" copy")
        .filter(|(_, tail)| tail.is_empty() || tail.trim_start().parse::<u32>().is_ok())
        .map_or(template, |(base, _)| base);
    (1..=document.composites.len() + 1)
        .map(|number| {
            let suffix = if number == 1 {
                " copy".to_owned()
            } else {
                format!(" copy {number}")
            };
            let room = base.floor_char_boundary(COMPOSITE_NAME_MAX_BYTES - suffix.len());
            format!("{}{suffix}", &base[..room]).trim().to_owned()
        })
        .find(|name| {
            !document
                .composites
                .iter()
                .any(|shot| shot.name.trim() == name)
        })
        .expect("one more name than there are shots leaves one free")
}

#[cfg(test)]
#[path = "graphic_copy_ui_tests.rs"]
mod tests;
