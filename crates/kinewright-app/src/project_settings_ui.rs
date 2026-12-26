//! The Project settings dialog: the project's picture size and frame rate, and
//! what a new size would do to the project.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use eframe::egui;
use kinewright_core::{
    Clip, ClipContent, ClipId, Command, CompositeId, Document, FormatCheck, IncidentSubject,
    MAIN_TIMELINE, Operation, PROJECT_SIDE_RANGE, Rational, SizeChange, TimelineRevision,
    check_format, frame_rate_use, size_change,
};
use kinewright_project::operation_actor::Notification;

use crate::{
    app::KinewrightApp,
    graphic_copy_ui::{refuses, reply_lost},
    mixer_ui::record_strip_rect,
    studio::clip_label,
    theme::{self, color, space, type_size},
};

const SIZES: [(&str, &str, (u32, u32)); 4] = [
    ("project_landscape", "Landscape", (1_920, 1_080)),
    ("project_landscape_4k", "Landscape 4K", (3_840, 2_160)),
    ("project_portrait", "Portrait", (1_080, 1_920)),
    ("project_square", "Square", (1_080, 1_080)),
];
const RATES: [(u32, u32, &str); 11] = [
    (12, 1, "project_rate_12"),
    (24_000, 1_001, "project_rate_23_976"),
    (24, 1, "project_rate_24"),
    (25, 1, "project_rate_25"),
    (30_000, 1_001, "project_rate_29_97"),
    (30, 1, "project_rate_30"),
    (48, 1, "project_rate_48"),
    (50, 1, "project_rate_50"),
    (60_000, 1_001, "project_rate_59_94"),
    (60, 1, "project_rate_60"),
    (120, 1, "project_rate_120"),
];
const FIXED_HEIGHT: f32 = 330.0;
/// The most rows of one table.
const LISTED: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Format {
    resolution: (u32, u32),
    fps: Rational,
    keep_shapes: bool,
}

impl Format {
    fn operation(self) -> Operation {
        Operation::SetProjectFormat {
            resolution: self.resolution,
            fps: self.fps,
            keep_shapes: self.keep_shapes,
        }
    }

    fn is_shown_by(self, document: &Document) -> bool {
        document.resolution == self.resolution && document.fps == self.fps
    }
}

/// What the draft does to one revision of the project.
struct Checked {
    revision: TimelineRevision,
    draft: Format,
    change: SizeChange,
    to_check: Rows<2>,
    placed: Rows<3>,
    refused: Option<String>,
}

/// The rows of a table, worded once, and how many more there are.
struct Rows<const N: usize> {
    listed: Vec<[String; N]>,
    more: usize,
}

impl<const N: usize> Rows<N> {
    fn of<T>(entries: impl ExactSizeIterator<Item = T>, row: impl Fn(T) -> [String; N]) -> Self {
        Self {
            more: entries.len().saturating_sub(LISTED),
            listed: entries.take(LISTED).map(row).collect(),
        }
    }
}

pub(crate) struct ProjectSettingsDialog {
    session: u64,
    draft: Format,
    checked: Option<Checked>,
    /// The revision the draft was sent at.
    sent: Option<TimelineRevision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Cancel,
    Apply,
}

impl KinewrightApp {
    /// The Project menu of the editor.
    pub(crate) fn project_menu(&mut self, ui: &mut egui::Ui) {
        let blocked = self.manual_edit_refusal();
        let mut settings = ui.add_enabled(
            blocked.is_none(),
            egui::Button::new("Project settings\u{2026}"),
        );
        if let Some(reason) = blocked {
            settings = settings.on_disabled_hover_text(reason);
        }
        record_strip_rect("menu_project_settings", settings.rect);
        if settings.clicked() {
            self.open_project_settings();
            ui.close();
        }
        self.import_report_menu_item(ui);
    }

    pub(crate) fn open_project_settings(&mut self) {
        let session = self.focused();
        self.project_settings = Some(ProjectSettingsDialog {
            session: session.id,
            draft: Format {
                resolution: session.document.resolution,
                fps: session.document.fps,
                keep_shapes: true,
            },
            checked: None,
            sent: None,
        });
    }

    pub(crate) fn show_project_settings(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.project_settings.take() else {
            return;
        };
        let session = self.focused();
        if session.id != dialog.session || session.studio.selection.is_some() {
            return;
        }
        let (document, revision) = (Arc::clone(&session.document), session.revision);
        if dialog.sent.take_if(|sent| *sent != revision).is_some() {
            if dialog.draft.is_shown_by(&document) {
                return;
            }
            "The project changed, so apply the settings again.".clone_into(&mut self.status);
        } else if reply_lost(session) {
            dialog.sent = None;
        }
        let blocked = self.manual_edit_refusal();
        let mut action = Action::Stay;
        let modal = egui::Modal::new(egui::Id::new("project-settings")).show(ctx, |ui| {
            action = dialog.show(ui, &document, revision, blocked.as_deref());
        });
        if modal.should_close() || action == Action::Cancel {
            return;
        }
        if action == Action::Apply {
            let command = Command::DoBatchIfRevision {
                expected: revision,
                operations: vec![dialog.draft.operation()],
            };
            match self
                .focused_mut()
                .send_manual_to(MAIN_TIMELINE, command, None)
            {
                Ok(()) => dialog.sent = Some(revision),
                Err(error) => self.note_manual_send_error(
                    error,
                    IncidentSubject::Project,
                    "Core actor stopped while changing the project settings",
                ),
            }
        }
        self.project_settings = Some(dialog);
    }
}

impl ProjectSettingsDialog {
    pub(crate) fn observe_reply(&mut self, session: u64, reply: &Notification) {
        let ours = self.draft.operation();
        if self.session == session && refuses(reply, |operation| *operation == ours) {
            self.sent = None;
        }
    }

    fn check(&mut self, document: &Document, revision: TimelineRevision) -> &Checked {
        let draft = self.draft;
        self.checked
            .take_if(|checked| checked.revision != revision || checked.draft != draft);
        self.checked.get_or_insert_with(|| {
            let refused = check_format(document, draft.resolution, draft.fps).err();
            let change = if refused.is_none() {
                size_change(document, draft.resolution, draft.keep_shapes)
            } else {
                SizeChange::default()
            };
            let clips: HashMap<_, _> = document.every_clip().map(|clip| (clip.id, clip)).collect();
            let name = |timeline, id| layer_name(document, timeline, id, clips.get(&id).copied());
            Checked {
                revision,
                draft,
                to_check: check_rows(&change, &name),
                placed: placed_rows(&change, &name),
                change,
                refused: refused.map(|error| error.to_string()),
            }
        })
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Document,
        revision: TimelineRevision,
        blocked: Option<&str>,
    ) -> Action {
        let screen = ui.ctx().content_rect().size();
        ui.set_width((screen.x - space::EIGHT).clamp(180.0, 460.0));
        ui.heading("Project settings");
        ui.add_space(space::TWO);
        let waiting = self.sent.is_some();
        ui.add_enabled_ui(!waiting, |ui| {
            self.size_controls(ui);
            self.rate_controls(ui, document);
        });
        ui.separator();
        let mut draft = self.draft;
        let checked = self.check(document, revision);
        if draft.resolution != document.resolution {
            let tallest = (screen.y - FIXED_HEIGHT).clamp(60.0, 300.0);
            egui::ScrollArea::vertical()
                .id_salt("project-settings-change")
                .max_height(tallest)
                // Without this the list keeps the height it had for a shorter text.
                .min_scrolled_height(tallest)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add_enabled_ui(!waiting, |ui| {
                        show_change(ui, document.resolution, checked, &mut draft);
                    });
                });
            ui.separator();
        }
        if let Some(reason) = blocked {
            ui.colored_label(color::STATUS_WARNING, reason);
        } else if waiting {
            ui.label("Applying\u{2026}");
        } else if let Some(reason) = &checked.refused {
            ui.colored_label(color::STATUS_DANGER, reason);
        }
        let ready = blocked.is_none()
            && !waiting
            && checked.refused.is_none()
            && !draft.is_shown_by(document);
        self.draft = draft;
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let apply = ui.add_enabled(ready, egui::Button::new("Apply"));
            record_strip_rect("project_settings_apply", apply.rect);
            if apply.clicked() {
                action = Action::Apply;
            }
            let cancel = ui.button(if waiting { "Close" } else { "Cancel" });
            record_strip_rect("project_settings_cancel", cancel.rect);
            if cancel.clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    fn size_controls(&mut self, ui: &mut egui::Ui) {
        section(ui, "Picture size");
        ui.horizontal_wrapped(|ui| {
            for (name, label, size) in SIZES {
                let preset = ui
                    .selectable_label(self.draft.resolution == size, label)
                    .on_hover_text(size_label(size));
                record_strip_rect(name, preset.rect);
                if preset.clicked() {
                    self.draft.resolution = size;
                }
            }
        });
        ui.horizontal(|ui| {
            theme::apply_input_visuals(ui);
            let (width, height) = &mut self.draft.resolution;
            for (name, label, side) in [
                ("project_width", "Width", width),
                ("project_height", "Height", height),
            ] {
                let label = ui.label(label);
                let field = ui
                    .add(
                        egui::DragValue::new(&mut *side)
                            .range(PROJECT_SIDE_RANGE)
                            .clamp_existing_to_range(false)
                            .speed(2),
                    )
                    .labelled_by(label.id);
                // A field being typed in is dragged to select its text.
                if field.dragged() && field.changed() && !field.has_focus() {
                    *side -= *side % 2;
                }
                record_strip_rect(name, field.rect);
            }
            ui.label("pixels");
        });
        ui.add_space(space::TWO);
    }

    fn rate_controls(&mut self, ui: &mut egui::Ui, document: &Document) {
        section(ui, "Frame rate");
        let in_use = frame_rate_use(document);
        let rates = RATES
            .into_iter()
            .filter_map(|(frames, seconds, name)| {
                Some((Rational::new(frames, seconds).ok()?, name))
            })
            .collect::<Vec<_>>();
        let rate = ui.add_enabled_ui(in_use.is_none(), |ui| {
            egui::ComboBox::from_id_salt("project-frame-rate")
                .selected_text(rate_label(self.draft.fps))
                .show_ui(ui, |ui| {
                    for (rate, name) in rates {
                        let label = rate_label(rate);
                        let choice = ui.selectable_value(&mut self.draft.fps, rate, label);
                        record_strip_rect(name, choice.rect);
                    }
                });
        });
        record_strip_rect("project_frame_rate", rate.response.rect);
        if let Some(holds) = in_use {
            ui.small(format!("Locked by {holds}"));
        }
        ui.add_space(space::TWO);
    }
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).font(theme::semibold(type_size::BODY)));
}

fn size_label((width, height): (u32, u32)) -> String {
    format!("{width} \u{d7} {height}")
}

fn rate_label(rate: Rational) -> String {
    let frames = f64::from(rate.numerator()) / f64::from(rate.denominator());
    let frames = format!("{frames:.3}");
    let frames = frames.trim_end_matches('0').trim_end_matches('.');
    format!("{frames} frames per second")
}

/// Where the project is now. `rate` when that is new too.
pub(crate) fn format_status(size: (u32, u32), rate: Option<Rational>) -> String {
    let rate = rate.map_or(String::new(), |rate| format!(", {}", rate_label(rate)));
    format!("The project is now {}{rate}", size_label(size))
}

fn show_change(ui: &mut egui::Ui, from: (u32, u32), checked: &Checked, draft: &mut Format) {
    let change = &checked.change;
    let to = draft.resolution;
    section(ui, &format!("{} → {}", size_label(from), size_label(to)));
    if !change.stretched.is_empty() {
        let keep = ui.checkbox(&mut draft.keep_shapes, "Crop instead of stretching");
        record_strip_rect("project_keep_shapes", keep.rect);
    }
    let shapes = if draft.keep_shapes {
        "Clips cropped or fitted"
    } else {
        "Clips stretched"
    };
    egui::Grid::new("project-size-change").show(ui, |ui| {
        for (label, count) in [
            (shapes, change.stretched.len()),
            ("Titles laid out again", change.titles.len()),
            ("Composite shots resized", change.shots.len()),
            ("Composite shots kept", change.other_shots.len()),
        ] {
            if count > 0 {
                ui.label(label);
                ui.label(count.to_string());
                ui.end_row();
            }
        }
    });
    if !checked.to_check.listed.is_empty() {
        section(ui, "To check");
        table(ui, "project-checks", None, &checked.to_check);
    }
    if !checked.placed.listed.is_empty() {
        section(ui, "Layers that move");
        let heads = ["Layer", "Position", "Size"];
        table(ui, "project-placed-layers", Some(heads), &checked.placed);
    }
}

type Name<'a> = &'a dyn Fn(CompositeId, ClipId) -> String;

fn check_rows(change: &SizeChange, name: Name<'_>) -> Rows<2> {
    let mut layers = BTreeMap::<_, Vec<_>>::new();
    for (timeline, clip, check) in &change.checks {
        let checks = layers.entry((*timeline, *clip)).or_default();
        checks.push(check_label(*check));
    }
    Rows::of(layers.into_iter(), |((timeline, clip), checks)| {
        [name(timeline, clip), checks.join(", ")]
    })
}

fn placed_rows(change: &SizeChange, name: Name<'_>) -> Rows<3> {
    Rows::of(change.placed.iter(), |layer| {
        let [old, new] = layer.position.map(|[x, y]| format!("{x}, {y}"));
        let keys = if layer.moves { " (first key)" } else { "" };
        let [old_size, new_size] =
            (layer.size).map(|[width, height]| format!("{width} \u{d7} {height}"));
        [
            name(layer.timeline, layer.clip),
            format!("{old} → {new} px{keys}"),
            format!("{old_size} → {new_size}"),
        ]
    })
}

fn table<const N: usize>(ui: &mut egui::Ui, id: &str, heads: Option<[&str; N]>, rows: &Rows<N>) {
    egui::Grid::new(id).striped(true).show(ui, |ui| {
        if let Some(heads) = heads {
            for head in heads {
                ui.strong(head);
            }
            ui.end_row();
        }
        for row in &rows.listed {
            for cell in row {
                ui.label(cell);
            }
            ui.end_row();
        }
        if rows.more > 0 {
            ui.label(format!("and {} more", rows.more));
            ui.end_row();
        }
    });
}

fn check_label(check: FormatCheck) -> &'static str {
    match check {
        FormatCheck::Crop => "Crop",
        FormatCheck::Mask => "Mask",
        FormatCheck::PowerWindow => "Power window",
        FormatCheck::MotionTrack => "Motion track",
        FormatCheck::TrackMatte => "Track matte",
        FormatCheck::TitleFit => "Text does not fit",
        FormatCheck::Parent => "Parent",
    }
}

/// What a layer shows, its number, and the shot it is in.
fn layer_name(
    document: &Document,
    timeline: CompositeId,
    id: ClipId,
    clip: Option<&Clip>,
) -> String {
    const LONGEST: usize = 24;
    let Some(clip) = clip else {
        return format!("Clip {id}");
    };
    let mut name = match &clip.content {
        ClipContent::Title(title) if !title.text.trim().is_empty() => {
            title.text.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        _ => clip_label(document, clip),
    };
    if name.chars().count() > LONGEST {
        name = name.chars().take(LONGEST - 1).chain(['…']).collect();
    }
    let shot = (timeline != MAIN_TIMELINE)
        .then(|| document.composite_name(timeline))
        .flatten();
    match shot {
        Some(shot) => format!("{name} {id}, {shot}"),
        None => format!("{name} {id}"),
    }
}

#[cfg(test)]
#[path = "project_settings_ui_tests.rs"]
mod tests;
