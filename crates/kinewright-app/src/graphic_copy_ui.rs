use std::sync::Arc;

use eframe::egui;
use kinewright_agent::graphic_copy::{self, Field, Hold, HoldError, Plan, TextOverlap};
use kinewright_core::{
    BuiltInGraphic, COMPOSITE_NAME_MAX_BYTES, ClipContent, ClipId, Command, CompositeId,
    CompositeShot, Document, Event, IncidentSubject, MAIN_TIMELINE, Operation, TemplateFields,
    TimeCode, TimelineRevision,
};

use kinewright_project::operation_actor::Notification;

use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    project::ProjectSession,
    sound_cue_ui::moment,
    studio::Mode,
    theme::{self, color, space},
    timeline_ui::{format_timecode, lane_caption},
};

const FIXED_HEIGHT: f32 = 220.0;
const MAX_FIELD_HEIGHT: f32 = 420.0;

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

/// Spreadsheet rows to check before they fill the fields.
#[derive(Default)]
struct PastedRows {
    text: String,
    error: Option<String>,
}

#[derive(Default)]
struct SpreadsheetPaste {
    /// Open rows replace the fields and Place, so nobody places the old values
    /// while they still check the new ones.
    rows: Option<PastedRows>,
    /// How many fields the last pasted rows filled.
    filled: Option<usize>,
    /// Send the keyboard to the rows as they open, and back to the button that
    /// opened them as they close.
    move_focus: bool,
}

pub(crate) struct GraphicCopyDialog {
    session: u64,
    /// The graphic being added, when it is not a copy of a shot. `template` is
    /// then how it starts out, and is not in the project.
    built_in: Option<BuiltInGraphic>,
    template: CompositeShot,
    name: String,
    /// The length as typed, in frames. The planner decides whether it fits.
    length: String,
    /// Place the copy after the last frame instead of over the playhead.
    append: bool,
    /// The part of the shot that can change length, or why none can.
    hold: Result<Hold, HoldError>,
    fields: Result<Vec<Field>, String>,
    paste: SpreadsheetPaste,
    planned: Option<Planned>,
    sent: Option<Sent>,
    /// The room the overlap notice or paste error took last frame, which the
    /// fields or rows give up.
    notice_height: f32,
    /// Keep the field being typed in on screen when a new notice covers it.
    reveal_edit: bool,
    /// Keep typing off the timeline even if a press missed a field.
    pub(crate) last_press_inside: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Cancel,
    Place,
}

impl KinewrightApp {
    pub(crate) fn template_buttons(&mut self, ui: &mut egui::Ui, shot: &CompositeShot) {
        if !has_title(shot) {
            if shot.template_fields != TemplateFields::All {
                self.template_fields_button(ui, shot);
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            self.graphic_copy_button(ui, shot);
            self.template_fields_button(ui, shot);
        });
    }

    fn graphic_copy_button(&mut self, ui: &mut egui::Ui, shot: &CompositeShot) {
        let blocked = self.graphic_copy_block();
        let mut button = ui
            .add_enabled(
                blocked.is_none(),
                egui::Button::new("Use as template…").small(),
            )
            .on_hover_text(
                "Place a separate copy with its own words, colours and length. This shot does not \
                 change",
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
        if self.graphic_copy_dialog.as_ref().is_some_and(|open| {
            open.session == session.id && open.built_in.is_none() && open.template.id == shot
        }) {
            return;
        }
        let document = &session.document;
        let Some(template) = document.composite(shot) else {
            return;
        };
        self.graphic_copy_dialog = Some(GraphicCopyDialog::new(
            session.id,
            None,
            copy_name(document, &template.name),
            graphic_copy::fields(document, shot),
            template.clone(),
        ));
    }

    /// Fill in one of the graphics that come with the editor.
    pub(crate) fn open_built_in_dialog(&mut self, graphic: BuiltInGraphic) {
        if let Some(reason) = self.graphic_placement_block("add a graphic") {
            self.status = reason;
            return;
        }
        let session = self.focused();
        match graphic_copy::built_in_template(&session.document, graphic) {
            Ok(template) => {
                self.graphic_copy_dialog = Some(GraphicCopyDialog::new(
                    session.id,
                    Some(graphic),
                    graphic_copy::built_in_name(&session.document, graphic),
                    Ok(graphic_copy::offered_fields(&template)),
                    template,
                ));
            }
            Err(reason) => self.status = reason,
        }
    }

    fn graphic_copy_block(&self) -> Option<String> {
        self.graphic_placement_block("place a copy")
    }

    /// Why nothing can be placed now. `task` completes "… to ____".
    pub(crate) fn graphic_placement_block(&self, task: &str) -> Option<String> {
        if let Some(reason) = self.manual_edit_refusal() {
            Some(reason)
        } else if self.template_fields_dialog.is_some() {
            Some("Save or cancel the template fields first.".to_owned())
        } else if self.focused().open_timeline() != MAIN_TIMELINE {
            Some(format!("Step out to the main timeline to {task} there."))
        } else if self.edit_loop.is_some() {
            Some(format!("Close Loop Cut to {task}."))
        } else if self.playing {
            Some(format!("Pause playback to {task}."))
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
                self.status = if dialog.built_in.is_some() {
                    format!("Added “{}”. Open it to change its layers.", sent.name)
                } else {
                    format!(
                        "Placed “{}”. Open it to make changes. “{}” is unchanged.",
                        sent.name, dialog.template.name
                    )
                };
                return;
            }
            self.status = format!(
                "Another edit came first, so the {} was not placed. Check it and place it again.",
                dialog.noun()
            );
        } else if reply_lost(session) {
            dialog.sent = None;
        }
        if self.template_fields_dialog.is_some() {
            dialog.last_press_inside = false;
            self.graphic_copy_dialog = Some(dialog);
            return;
        }
        let blocked = if dialog.built_in.is_some() {
            self.graphic_placement_block("add a graphic")
        } else {
            self.graphic_copy_block()
        };
        let mut action = Action::Stay;
        // Let a notice grow downwards without moving the field being edited.
        let screen = ctx.content_rect();
        let height = FIXED_HEIGHT + MAX_FIELD_HEIGHT;
        let top = screen.center().y - height * 0.5;
        let title = dialog
            .built_in
            .map_or("Use as template", BuiltInGraphic::name);
        let window = egui::Window::new(title)
            .id(egui::Id::new("graphic-copy-window"))
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_TOP)
            .default_pos(egui::pos2(screen.center().x, top.max(screen.top())))
            .show(ctx, |ui| {
                action = dialog.show(ui, &document, at, blocked.as_deref());
            });
        if let Some(window) = window
            && ctx.input(|input| input.pointer.any_pressed())
        {
            // A drag on the timeline should release the shortcuts too.
            // The colour picker opens on its own layer inside the form.
            let layer = ctx
                .pointer_interact_pos()
                .and_then(|pos| ctx.layer_id_at(pos));
            dialog.last_press_inside = layer.is_some_and(|layer| {
                layer == window.response.layer_id
                    || (dialog.last_press_inside && egui::Popup::is_id_open(ctx, layer.id))
            });
        }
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
    fn new(
        session: u64,
        built_in: Option<BuiltInGraphic>,
        name: String,
        fields: Result<Vec<Field>, String>,
        template: CompositeShot,
    ) -> Self {
        Self {
            session,
            built_in,
            name,
            length: template.duration.to_string(),
            append: false,
            hold: graphic_copy::hold(&template).map_err(HoldError::FixedLength),
            fields,
            template,
            paste: SpreadsheetPaste::default(),
            planned: None,
            sent: None,
            notice_height: 0.0,
            reveal_edit: false,
            last_press_inside: false,
        }
    }

    /// What this dialog places.
    const fn noun(&self) -> &'static str {
        if self.built_in.is_some() {
            "graphic"
        } else {
            "copy"
        }
    }

    /// A fixed copy keeps its name and length when the author opens up fields.
    pub(crate) fn refresh_fixed_copy(
        &mut self,
        session: u64,
        original: &CompositeShot,
        fields: TemplateFields,
        document: &Document,
    ) {
        if self.session == session
            && self.sent.is_none()
            && self.fields.as_ref().is_ok_and(Vec::is_empty)
            && self.template == *original
        {
            self.template.template_fields = fields;
            self.fields = graphic_copy::fields(document, original.id);
            self.planned = None;
        }
    }

    pub(crate) fn observe_reply(&mut self, session: u64, reply: &Notification) {
        if self.session != session {
            return;
        }
        self.sent.take_if(|sent| {
            refuses(reply, |operation| {
                matches!(
                    operation,
                    Operation::AddComposite { composite, name }
                        if sent.composite == *composite && sent.name == *name
                )
            })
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
        if self.built_in.is_some() {
            if (document.resolution, document.fps) != (self.template.resolution, self.template.fps)
            {
                return Err(
                    "The project’s frame size or rate changed. Cancel, then add the graphic again."
                        .to_owned(),
                );
            }
        } else if document.composite(self.template.id) != Some(&self.template) {
            return Err(format!(
                "“{}” changed after you opened this. Cancel, then choose Use as template… again.",
                self.template.name
            ));
        }
        let duration = self.length.trim().parse().map(TimeCode).map_err(|_| {
            format!(
                "Can’t use that length. Type a whole number of frames or choose {}.",
                reset_label(self.template.duration)
            )
        })?;
        if let Some(graphic) = self.built_in {
            return graphic_copy::plan_built_in(
                document,
                graphic,
                &self.name,
                at,
                None,
                fields,
                Some(duration),
            );
        }
        graphic_copy::plan(
            document,
            self.template.id,
            &self.name,
            at,
            None,
            fields,
            Some(duration),
        )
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
        let field_height =
            (screen.y - FIXED_HEIGHT - self.notice_height).clamp(80.0, MAX_FIELD_HEIGHT);
        if self.paste.rows.is_some() {
            self.pasted_rows(ui, field_height);
            return Action::Stay;
        }
        let fields = egui::ScrollArea::vertical()
            .id_salt("graphic-copy-fields")
            .max_height(field_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add_enabled_ui(self.sent.is_none(), |ui| self.controls(ui))
                    .inner
            });
        record_strip_rect("graphic_copy_fields", fields.inner_rect);
        let changed = fields.inner;
        if changed {
            self.planned = None;
            // The length controls precede the fields that can change the hold.
            ui.ctx().request_repaint();
        }
        let mut notice_height = 0.0;
        ui.separator();
        let ready = if let Some(reason) = blocked {
            ui.colored_label(color::STATUS_WARNING, reason);
            false
        } else if self.sent.is_some() {
            ui.label(format!("Placing the {}…", self.noun()));
            false
        } else {
            let at = ui
                .horizontal_wrapped(|ui| {
                    let append = ui
                        .checkbox(&mut self.append, "Append to timeline")
                        .on_hover_text("Start after the last frame. Clear to use the playhead.");
                    record_strip_rect("graphic_copy_append", append.rect);
                    let start = if self.append { document.duration } else { at };
                    ui.label(moment(start, document));
                    start
                })
                .inner;
            match self.plan(document, at) {
                Ok(plan) => {
                    ui.label(format!(
                        "Length {} · {} · {}",
                        format_timecode(plan.duration, document.fps),
                        frame_count(plan.duration),
                        track_name(plan, document)
                    ));
                    notice_height = overlap_notice(ui, &plan.text_overlaps)
                        + tight_notice(ui, &plan.tight_text);
                    true
                }
                Err(reason) => {
                    ui.colored_label(color::STATUS_DANGER, reason);
                    false
                }
            }
        };
        self.reserve_notice(ui, notice_height, changed);
        ui.separator();
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let place = ui.add_enabled(ready, egui::Button::new(format!("Place {}", self.noun())));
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

    /// Take the height of a notice off the fields from the next frame.
    fn reserve_notice(&mut self, ui: &egui::Ui, height: f32, typed: bool) {
        if (height - self.notice_height).abs() > 0.5 {
            self.reveal_edit = typed && height > self.notice_height;
            self.notice_height = height;
            ui.ctx().request_repaint();
        }
    }

    /// The paste box, shown in place of the fields and Place.
    fn pasted_rows(&mut self, ui: &mut egui::Ui, height: f32) {
        let Some(pasted) = &mut self.paste.rows else {
            return;
        };
        let focus = std::mem::take(&mut self.paste.move_focus);
        egui::ScrollArea::vertical()
            .id_salt("graphic-copy-paste")
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let help = ui.label(
                    "Copy two spreadsheet columns, field name then new value, without a header \
                     row, and paste them here. Fields you leave out stay as they are. Write a \
                     solid colour as #RRGGBB.",
                );
                ui.add_space(space::TWO);
                theme::apply_input_visuals(ui);
                let rows = ui
                    .add(
                        egui::TextEdit::multiline(&mut pasted.text)
                            .id_salt("graphic-copy-rows")
                            .desired_rows(6)
                            .desired_width(f32::INFINITY)
                            .hint_text(rows_hint(&self.template)),
                    )
                    .labelled_by(help.id);
                record_strip_rect("graphic_copy_rows", rows.rect);
                if focus {
                    rows.request_focus();
                }
                if rows.changed() {
                    pasted.error = None;
                }
            });
        ui.separator();
        let mut error_height = 0.0;
        if let Some(error) = &pasted.error {
            let error = ui.colored_label(color::STATUS_DANGER, error.as_str());
            record_strip_rect("graphic_copy_rows_error", error.rect);
            error_height = error.rect.height() + ui.spacing().item_spacing.y;
        }
        let ready = !pasted.text.trim().is_empty();
        ui.horizontal(|ui| {
            let fill = ui.add_enabled(ready, egui::Button::new("Fill fields"));
            record_strip_rect("graphic_copy_rows_fill", fill.rect);
            if fill.clicked() {
                self.fill_from_rows();
            }
            let cancel = ui.button("Cancel paste");
            record_strip_rect("graphic_copy_rows_cancel", cancel.rect);
            if cancel.clicked() {
                self.close_rows();
            }
        });
        self.reserve_notice(ui, error_height, false);
    }

    fn fill_from_rows(&mut self) {
        let (Some(pasted), Ok(fields)) = (&mut self.paste.rows, &mut self.fields) else {
            return;
        };
        match graphic_copy::fill_from_table(&self.template, fields, &pasted.text) {
            Ok(filled) => {
                self.hold = graphic_copy::hold_with_fields(&self.template, fields);
                self.planned = None;
                self.paste.filled = Some(filled);
                self.close_rows();
            }
            Err(reason) => pasted.error = Some(reason),
        }
    }

    fn close_rows(&mut self) {
        self.paste.rows = None;
        self.paste.move_focus = true;
    }

    fn intro(&self) -> String {
        match self.built_in {
            Some(_) => "Adds a composite shot, so you can open it and change any layer later. \
                        Clear a text field to leave it out."
                .to_owned(),
            None => format!(
                "Makes a separate shot from “{}”. The original and everywhere it is used stay \
                 as they are.",
                self.template.name
            ),
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let intro = self.intro();
        let reveal_edit = std::mem::take(&mut self.reveal_edit);
        let Ok(fields) = &mut self.fields else {
            return false;
        };
        ui.label(intro);
        ui.add_space(space::TWO);
        if let TemplateFields::Selected(selected) = &self.template.template_fields
            && !selected.is_empty()
        {
            let paste = ui
                .button("Paste from a spreadsheet…")
                .on_hover_text("Fill the fields below from two copied columns");
            record_strip_rect("graphic_copy_paste", paste.rect);
            if std::mem::take(&mut self.paste.move_focus) {
                paste.request_focus();
            }
            if paste.clicked() {
                self.paste.rows = Some(PastedRows::default());
                self.paste.move_focus = true;
            }
            if let Some(filled) = self.paste.filled {
                ui.label(format!(
                    "Filled {filled} of {} fields from the pasted rows.",
                    fields.len()
                ));
            }
            ui.add_space(space::TWO);
        }
        theme::apply_input_visuals(ui);
        let name_label = ui.label(if self.built_in.is_some() {
            "Name of the shot"
        } else {
            "Name of the copy"
        });
        let name = ui
            .add(
                egui::TextEdit::singleline(&mut self.name)
                    .id_salt("graphic-copy-name")
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(name_label.id);
        record_strip_rect("graphic_copy_name", name.rect);
        let mut changed = name.changed();
        ui.add_space(space::TWO);
        // Editing the words can remove the pause. Keep Reset available
        // until the draft is back at the original length.
        if let Err(HoldError::FixedLength(reason)) = &self.hold
            && self.length == self.template.duration.to_string()
        {
            ui.label(format!(
                "Fixed length of {}",
                frame_count(self.template.duration)
            ));
            ui.label(reason);
        } else {
            changed |= length_field(ui, &mut self.length, self.template.duration);
            if let Ok(hold) = self.hold {
                ui.label(hold_note(hold));
            }
        }
        if fields.is_empty() {
            ui.add_space(space::TWO);
            ui.label(
                "Every layer in this shot is fixed, so the copy keeps the same words and colours. \
                 To let them change, choose Template fields… on the shot.",
            );
        }
        let mut text_changed = false;
        for field in &mut *fields {
            ui.add_space(space::TWO);
            let (Field::Text { clip, .. } | Field::Color { clip, .. }) = field;
            let label = field_label(&self.template, *clip);
            let label = ui.add(egui::Label::new(label).truncate());
            changed |= match field {
                Field::Text { clip, value } => {
                    let text = ui
                        .add(
                            egui::TextEdit::multiline(value)
                                .id_salt(("graphic-copy-text", clip.0))
                                .desired_rows(2)
                                .desired_width(f32::INFINITY)
                                .hint_text("Title text"),
                        )
                        .labelled_by(label.id);
                    record_keyed_rect("graphic_copy_text", clip.0, text.rect);
                    if reveal_edit && text.has_focus() {
                        text.scroll_to_me(None);
                    }
                    text_changed |= text.changed();
                    text.changed()
                }
                Field::Color { clip, value } => color_field(ui, *clip, value, label.id),
            };
        }
        if text_changed {
            self.hold = graphic_copy::hold_with_fields(&self.template, fields);
        }
        changed
    }
}

/// Two of the template's own field names, laid out like the rows to paste.
fn rows_hint(template: &CompositeShot) -> String {
    let TemplateFields::Selected(selected) = &template.template_fields else {
        return String::new();
    };
    let rows: Vec<_> = selected
        .iter()
        .take(2)
        .map(|field| format!("{}\tnew value", field.name))
        .collect();
    rows.join("\n")
}

/// Warn that the new words may run into other text, and return the height used.
fn overlap_notice(ui: &mut egui::Ui, overlaps: &[TextOverlap]) -> f32 {
    let Some(text) = overlap_text(overlaps) else {
        return 0.0;
    };
    let notice = ui.colored_label(color::STATUS_WARNING, text);
    record_strip_rect("graphic_copy_overlap", notice.rect);
    notice.rect.height() + ui.spacing().item_spacing.y
}

/// Name the fields whose words had to shrink too far, and return the height used.
fn tight_notice(ui: &mut egui::Ui, tight: &[String]) -> f32 {
    let Some(text) = tight_text(tight) else {
        return 0.0;
    };
    let notice = ui.colored_label(color::STATUS_WARNING, text);
    record_strip_rect("graphic_copy_tight", notice.rect);
    notice.rect.height() + ui.spacing().item_spacing.y
}

pub(crate) fn tight_text(tight: &[String]) -> Option<String> {
    let (first, others) = tight.split_first()?;
    let names = match others.len() {
        0 => format!("“{first}” is"),
        1 => format!("“{first}” and one other field are"),
        count => format!("“{first}” and {count} other fields are"),
    };
    Some(format!(
        "{names} too long to read easily here, so the text is very small. Shorten it."
    ))
}

/// The planner compares text boxes on one frame, so this never says "will".
fn overlap_text(overlaps: &[TextOverlap]) -> Option<String> {
    let (overlap, others) = overlaps.split_first()?;
    let others = match others.len() {
        0 => String::new(),
        1 => " One other pair may overlap too.".to_owned(),
        count => format!(" {count} other pairs may overlap too."),
    };
    Some(format!(
        "“{}” and “{}” may overlap at frame {} of the copy.{others} Check the text in motion after placing it.",
        overlap.first_label, overlap.second_label, overlap.at
    ))
}

fn length_field(ui: &mut egui::Ui, length: &mut String, original: TimeCode) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        let label = ui.label("Length in frames");
        let field = ui
            .add(
                egui::TextEdit::singleline(length)
                    .id_salt("graphic-copy-length")
                    .desired_width(64.0),
            )
            .labelled_by(label.id);
        record_strip_rect("graphic_copy_length", field.rect);
        let reset = ui.add_enabled(
            *length != original.to_string(),
            egui::Button::new(reset_label(original)),
        );
        record_strip_rect("graphic_copy_length_reset", reset.rect);
        if reset.clicked() {
            *length = original.to_string();
        }
        field.changed() || reset.clicked()
    })
    .inner
}

fn reset_label(original: TimeCode) -> String {
    format!("Reset to {original}")
}

/// Which frames of the original stretch, and how short they let a copy be.
fn hold_note(hold: Hold) -> String {
    let last = hold.end.0 - 1;
    let frames = if hold.start.0 == last {
        format!("frame {last}")
    } else {
        format!("frames {}–{last}", hold.start)
    };
    format!(
        "The shot holds still on {frames}. Use at least {}.",
        frame_count(hold.minimum_duration)
    )
}

fn frame_count(frames: TimeCode) -> String {
    let unit = if frames.0 == 1 { "frame" } else { "frames" };
    format!("{frames} {unit}")
}

fn color_field(
    ui: &mut egui::Ui,
    clip: ClipId,
    value: &mut kinewright_core::SolidColor,
    label: egui::Id,
) -> bool {
    ui.horizontal(|ui| {
        let mut rgb = [value.r, value.g, value.b];
        let mut changed = ui
            .color_edit_button_srgb(&mut rgb)
            .labelled_by(label)
            .changed();
        for (channel, (kind, prefix, name)) in rgb.iter_mut().zip([
            ("graphic_copy_red", "R ", "Red"),
            ("graphic_copy_green", "G ", "Green"),
            ("graphic_copy_blue", "B ", "Blue"),
        ]) {
            let field = ui
                .add(egui::DragValue::new(channel).range(0..=255).prefix(prefix))
                .labelled_by(label)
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

/// Whether `reply` turns down a batch this window sent, and no later reply will
/// accept it. `ours` recognises the first edit of that batch.
pub(crate) fn refuses(reply: &Notification, ours: impl Fn(&Operation) -> bool) -> bool {
    if crate::manual_edits::is_backpressure(reply) {
        return false;
    }
    match reply {
        Ok(Event::BatchRejected { operations, .. }) => operations.first().is_some_and(ours),
        Ok(Event::MutationRefused { token, .. }) => token.is_none(),
        Err(refusal) => refusal.token.is_none(),
        _ => false,
    }
}

/// Host recovery can drop an unaccepted edit without a final reply.
pub(crate) fn reply_lost(session: &ProjectSession) -> bool {
    session
        .ja1
        .as_ref()
        .is_some_and(|attachment| attachment.read_only() && !attachment.manual_edits_pending())
}

/// The name the shot's author gave a layer, or a description of the layer.
fn field_label(template: &CompositeShot, clip: ClipId) -> String {
    if let TemplateFields::Selected(selected) = &template.template_fields
        && let Some(field) = selected.iter().find(|field| field.clip == clip)
    {
        return field.name.clone();
    }
    layer_label(template, clip)
}

pub(crate) fn layer_label(template: &CompositeShot, clip: ClipId) -> String {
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
            |(index, track)| format!("Track {}", lane_caption(track, index).0),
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
pub(crate) mod tests;
