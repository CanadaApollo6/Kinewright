//! Syncing recordings of one event by their sound, and putting the synced set
//! on the timeline.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use eframe::egui;
use kinewright_core::{
    AssetId, Command, Document, ExportCancellation, IncidentSubject, MAIN_TIMELINE, MediaAsset,
    MediaError, MediaKind, Operation, SoundMatch, SyncGroup, SyncGroupId, SyncGroupMember,
    TimeCode, TrackKind, place_synced_set, sound_match_reference,
};

use crate::{
    angle_strip::{AngleStrip, is_camera, refusal},
    app::KinewrightApp,
    icons::{self, Icon},
    mixer_ui::{record_keyed_rect, record_strip_rect},
    studio::Mode,
    theme::{self, color, space, type_size},
    timeline_ui::format_timecode,
};

/// What the synced-camera controls remember. It belongs to one open project.
#[derive(Default)]
pub(crate) struct Multicam {
    session: u64,
    pub(crate) strip: AngleStrip,
    /// Recordings Ctrl+clicked in the media bin.
    picks: BTreeSet<AssetId>,
    dialog: Option<SyncDialog>,
    /// The picture and sound chosen for each set, before it is placed.
    placing: BTreeMap<SyncGroupId, (AssetId, AssetId)>,
    listens: u64,
}

struct SyncDialog {
    /// The saved set being changed, or `None` for a new one.
    group: Option<SyncGroupId>,
    name: String,
    chosen: BTreeSet<AssetId>,
    stage: Stage,
    error: Option<String>,
}

enum Stage {
    Choose,
    Listening(Listening),
    Check(Vec<Row>),
}

/// Measuring in the background. Dropping it stops the work.
struct Listening {
    run: u64,
    cancellation: ExportCancellation,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

struct Row {
    asset: AssetId,
    angle: String,
    offset: i64,
    include: bool,
    found: Found,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Reference,
    Saved,
    Measured(SoundMatch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Stay,
    Close,
    Listen,
    Choose,
    Save,
}

impl Multicam {
    /// Start over when another project takes the window.
    pub(crate) fn belong_to(&mut self, session: u64) {
        if self.session != session {
            *self = Self {
                session,
                listens: self.listens,
                ..Self::default()
            };
        }
    }

    pub(crate) fn picked(&self, asset: AssetId) -> bool {
        self.picks.contains(&asset)
    }
}

impl KinewrightApp {
    /// Ctrl+click in the media bin gathers recordings to sync. Returns whether
    /// the click was one of those.
    pub(crate) fn pick_for_sync(&mut self, asset: AssetId, ctrl: bool) -> bool {
        let picks = &mut self.multicam.picks;
        if !ctrl {
            picks.clear();
            return false;
        }
        if !picks.remove(&asset) {
            picks.insert(asset);
        }
        true
    }

    /// The media bin's synced sets, and the way to make one.
    pub(crate) fn synced_cameras_list(&mut self, ui: &mut egui::Ui) {
        self.multicam.belong_to(self.focused().id);
        let document = Arc::clone(&self.focused().document);
        let groups = &document.catalog.sync_groups;
        if recordings(&document).nth(1).is_none() && groups.is_empty() {
            return;
        }
        self.multicam
            .picks
            .retain(|asset| recordings(&document).any(|held| held.id == *asset));
        let picked = self.multicam.picks.len();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Synced cameras").font(theme::semibold(type_size::BODY)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if picked >= 2 {
                    format!("Sync {picked}…")
                } else {
                    "Sync…".to_owned()
                };
                let sync = ui.small_button(label).on_hover_text(
                    "Line up recordings of one event by their sound. Ctrl+click recordings below \
                     to choose them first",
                );
                record_strip_rect("sync_open", sync.rect);
                if sync.clicked() {
                    self.open_sync_dialog(ui.ctx());
                }
            });
        });
        for group in groups {
            self.synced_set_card(ui, &document, group);
            ui.add_space(space::ONE);
        }
        ui.add_space(space::ONE);
        ui.separator();
        ui.add_space(space::ONE);
    }

    fn synced_set_card(&mut self, ui: &mut egui::Ui, document: &Document, group: &SyncGroup) {
        let cameras: Vec<_> = members(document, group, |asset| is_camera(document, asset.id));
        let sounds: Vec<_> = members(document, group, |asset| {
            asset.kind.supports(TrackKind::Audio)
        });
        let first_choice = cameras.first().zip(default_sound(document, group));
        theme::card_frame(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new(&group.name).font(theme::semibold(type_size::BODY)),
                    );
                    ui.colored_label(color::TEXT_MUTED, count(cameras.len(), "camera"));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let delete = icons::button(
                        ui,
                        Icon::Delete,
                        "Forget this set. Clips already on the timeline stay",
                    );
                    record_keyed_rect("sync_delete", group.id.0, delete.rect);
                    if delete.clicked() {
                        self.send_operation(Operation::RemoveSyncGroup {
                            sync_group: group.id,
                        });
                    }
                    let adjust = ui
                        .small_button("Adjust…")
                        .on_hover_text("Change the offsets and names, or measure again");
                    record_keyed_rect("sync_adjust", group.id.0, adjust.rect);
                    if adjust.clicked() {
                        self.adjust_synced_set(document, group);
                    }
                });
            });
            let Some((picture, sound)) = first_choice else {
                ui.colored_label(
                    color::TEXT_MUTED,
                    "This set needs a camera and a recording with sound.",
                );
                return;
            };
            let (mut picture, mut sound) = self
                .multicam
                .placing
                .get(&group.id)
                .copied()
                .filter(|(picture, sound)| {
                    cameras.iter().any(|member| member.asset == *picture)
                        && sounds.iter().any(|member| member.asset == *sound)
                })
                .unwrap_or((picture.asset, sound));
            member_choice(ui, "Picture", group.id, &cameras, &mut picture);
            member_choice(ui, "Sound", group.id, &sounds, &mut sound);
            self.multicam.placing.insert(group.id, (picture, sound));
            let add = ui.button("Add to timeline").on_hover_text(
                "Put this picture and this sound after the last clip. The sound runs on under \
                 every cut",
            );
            record_keyed_rect("sync_add", group.id.0, add.rect);
            if add.clicked() {
                self.add_synced_set(group.id, picture, sound);
            }
        });
    }

    fn add_synced_set(&mut self, group: SyncGroupId, picture: AssetId, sound: AssetId) {
        if self.refuse_ja1_manual_edit() {
            return;
        }
        let view = Arc::clone(self.focused().view());
        let at = view.duration;
        match place_synced_set(&view, group, picture, sound, at) {
            Ok(operations) => {
                self.send_operations(operations);
                self.focused_mut().position = at;
            }
            Err(error) => self.status = refusal(&view, &error),
        }
    }

    pub(crate) fn open_sync_dialog(&mut self, ctx: &egui::Context) {
        if self.refuse_ja1_manual_edit() {
            return;
        }
        self.multicam.belong_to(self.focused().id);
        let chosen = std::mem::take(&mut self.multicam.picks);
        let listen = chosen.len() >= 2;
        self.multicam.dialog = Some(SyncDialog {
            group: None,
            name: new_name(&self.focused().document),
            chosen,
            stage: Stage::Choose,
            error: None,
        });
        if listen {
            self.listen_for_offsets(ctx);
        }
    }

    fn adjust_synced_set(&mut self, document: &Document, group: &SyncGroup) {
        if self.refuse_ja1_manual_edit() {
            return;
        }
        let rows = group.members.iter().map(|member| Row {
            asset: member.asset,
            angle: member.angle_name.clone(),
            offset: member.offset.0,
            include: true,
            found: Found::Saved,
        });
        self.multicam.dialog = Some(SyncDialog {
            group: Some(group.id),
            name: group.name.clone(),
            chosen: group
                .members
                .iter()
                .filter(|member| document.asset(member.asset).is_some())
                .map(|member| member.asset)
                .collect(),
            stage: Stage::Check(rows.collect()),
            error: None,
        });
    }

    /// Measure the chosen recordings in the background.
    fn listen_for_offsets(&mut self, ctx: &egui::Context) {
        let document = Arc::clone(&self.focused().document);
        let analysis = self.focused().analysis();
        self.multicam.listens += 1;
        let run = self.multicam.listens;
        let Some(dialog) = &mut self.multicam.dialog else {
            return;
        };
        dialog.error = None;
        let chosen: Vec<_> = document
            .media_pool
            .iter()
            .filter(|asset| dialog.chosen.contains(&asset.id))
            .cloned()
            .collect();
        let Some(reference) = sound_match_reference(&chosen) else {
            dialog.error = Some("None of these recordings has sound.".to_owned());
            return;
        };
        let (mut first, others): (Vec<_>, Vec<_>) =
            chosen.into_iter().partition(|asset| asset.id == reference);
        let Some(first) = first.pop() else {
            return;
        };
        let cancellation = ExportCancellation::default();
        dialog.stage = Stage::Listening(Listening {
            run,
            cancellation: cancellation.clone(),
        });
        self.off_ui(
            ctx,
            move || {
                analysis
                    .match_sound(&first, &others, &cancellation)
                    .map(|found| others.iter().map(|asset| asset.id).zip(found).collect())
            },
            move |app, _, found| app.take_offsets(run, reference, found),
        );
    }

    fn take_offsets(
        &mut self,
        run: u64,
        reference: AssetId,
        found: Result<BTreeMap<AssetId, SoundMatch>, MediaError>,
    ) {
        let document = Arc::clone(&self.focused().document);
        let Some(dialog) = self.multicam.dialog.as_mut().filter(
            |dialog| matches!(&dialog.stage, Stage::Listening(listening) if listening.run == run),
        ) else {
            return;
        };
        match found {
            Ok(found) => {
                let saved = dialog
                    .group
                    .and_then(|id| saved_group(&document, id))
                    .map_or(&[][..], |group| group.members.as_slice());
                dialog.stage = Stage::Check(measured_rows(&document, saved, reference, &found));
            }
            Err(error) => {
                dialog.stage = Stage::Choose;
                dialog.error = Some(format!("The recordings could not be compared: {error}"));
            }
        }
    }

    pub(crate) fn show_sync_dialog(&mut self, ctx: &egui::Context) {
        self.multicam.belong_to(self.focused().id);
        let Some(mut dialog) = self.multicam.dialog.take() else {
            return;
        };
        let session = self.focused();
        if session.studio.mode != Mode::Editor || session.studio.selection.is_some() {
            return;
        }
        let document = Arc::clone(&session.document);
        let blocked = self.manual_edit_refusal();
        let mut action = Action::Stay;
        egui::Window::new("Sync cameras by sound")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                action = dialog.show(ui, &document, blocked.as_deref());
            });
        match action {
            Action::Close => return,
            Action::Stay | Action::Listen => {}
            Action::Choose => dialog.stage = Stage::Choose,
            Action::Save => {
                if self.save_synced_set(&dialog, &document) {
                    return;
                }
            }
        }
        self.multicam.dialog = Some(dialog);
        if action == Action::Listen {
            self.listen_for_offsets(ctx);
        }
    }

    /// Save the set as one undo step. The dialog stays open if it was not sent.
    fn save_synced_set(&mut self, dialog: &SyncDialog, document: &Document) -> bool {
        let Some(group) = dialog.synced_set(document) else {
            return false;
        };
        // The catalog belongs to the project, whichever timeline is open.
        let command = Command::DoIfRevision {
            expected: self.focused().revision,
            operation: Operation::UpsertSyncGroup { sync_group: group },
            token: None,
        };
        if let Err(error) = self
            .focused_mut()
            .send_manual_to(MAIN_TIMELINE, command, None)
        {
            self.note_manual_send_error(
                error,
                IncidentSubject::Project,
                "Core actor stopped while saving synced cameras",
            );
            return false;
        }
        true
    }
}

impl SyncDialog {
    fn show(&mut self, ui: &mut egui::Ui, document: &Document, blocked: Option<&str>) -> Action {
        let screen = ui.ctx().content_rect().size();
        ui.set_width((screen.x - space::EIGHT).clamp(180.0, 700.0));
        let height = (screen.y - 260.0).clamp(80.0, 420.0);
        theme::apply_input_visuals(ui);
        let action = match &mut self.stage {
            Stage::Choose => choose(ui, document, &mut self.chosen, height),
            Stage::Listening(_) => {
                let mut action = Action::Stay;
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "Listening to {}…",
                        count(self.chosen.len(), "recording")
                    ));
                });
                ui.separator();
                let stop = ui.button("Stop");
                record_strip_rect("sync_stop", stop.rect);
                if stop.clicked() {
                    action = Action::Choose;
                }
                action
            }
            Stage::Check(rows) => {
                ui.horizontal(|ui| {
                    let label = ui.label("Name of the set");
                    let name = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.name)
                                .id_salt("sync-name")
                                .desired_width(240.0),
                        )
                        .labelled_by(label.id);
                    record_strip_rect("sync_name", name.rect);
                });
                ui.add_space(space::ONE);
                check(ui, document, rows, height);
                finish_buttons(ui, &self.name, rows, document, blocked)
            }
        };
        if let Some(error) = &self.error {
            ui.colored_label(color::STATUS_DANGER, error);
        }
        action
    }

    fn synced_set(&self, document: &Document) -> Option<SyncGroup> {
        let Stage::Check(rows) = &self.stage else {
            return None;
        };
        if unready(&self.name, rows, document).is_some() {
            return None;
        }
        let next = || {
            let last = document.catalog.sync_groups.iter().map(|group| group.id.0);
            last.max().unwrap_or(0).checked_add(1).map(SyncGroupId)
        };
        Some(SyncGroup {
            id: self.group.or_else(next)?,
            name: self.name.trim().to_owned(),
            members: rows
                .iter()
                .filter(|row| row.include)
                .map(|row| SyncGroupMember {
                    asset: row.asset,
                    offset: TimeCode(row.offset),
                    angle_name: row.angle.trim().to_owned(),
                })
                .collect(),
        })
    }
}

fn choose(
    ui: &mut egui::Ui,
    document: &Document,
    chosen: &mut BTreeSet<AssetId>,
    height: f32,
) -> Action {
    ui.label("Choose two or more recordings of the same event. Each needs sound.");
    ui.add_space(space::ONE);
    egui::ScrollArea::vertical()
        .id_salt("sync-choose")
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for asset in recordings(document) {
                let mut on = chosen.contains(&asset.id);
                let kind = if is_camera(document, asset.id) {
                    "camera"
                } else {
                    "sound"
                };
                let length = format_timecode(asset.duration, asset.fps);
                let row = ui.checkbox(&mut on, format!("{} · {kind} · {length}", asset.name));
                record_keyed_rect("sync_choose", asset.id.0, row.rect);
                if on {
                    chosen.insert(asset.id);
                } else {
                    chosen.remove(&asset.id);
                }
            }
        });
    ui.separator();
    let mut action = Action::Stay;
    ui.horizontal(|ui| {
        let listen = ui
            .add_enabled(chosen.len() >= 2, egui::Button::new("Measure offsets"))
            .on_disabled_hover_text("Choose at least two recordings");
        record_strip_rect("sync_listen", listen.rect);
        if listen.clicked() {
            action = Action::Listen;
        }
        let cancel = ui.button("Cancel");
        record_strip_rect("sync_cancel", cancel.rect);
        if cancel.clicked() {
            action = Action::Close;
        }
    });
    action
}

fn check(ui: &mut egui::Ui, document: &Document, rows: &mut [Row], height: f32) {
    egui::ScrollArea::both()
        .id_salt("sync-check")
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            egui::Grid::new("sync-rows")
                .num_columns(4)
                .striped(true)
                .spacing(egui::vec2(space::THREE, space::TWO))
                .show(ui, |ui| {
                    for title in ["Recording", "Angle name", "Starts at", "Match by sound"] {
                        ui.colored_label(color::TEXT_MUTED, title);
                    }
                    ui.end_row();
                    for row in rows {
                        check_row(ui, document, row);
                        ui.end_row();
                    }
                });
        });
}

fn check_row(ui: &mut egui::Ui, document: &Document, row: &mut Row) {
    let id = row.asset.0;
    let name = document
        .asset(row.asset)
        .map_or("Missing recording", |asset| asset.name.as_str());
    let include = ui
        .add_enabled(
            row.found != Found::Reference,
            egui::Checkbox::new(&mut row.include, name),
        )
        .on_hover_text("Keep this recording in the set")
        .on_disabled_hover_text("The others are measured from this recording");
    record_keyed_rect("sync_include", id, include.rect);
    let angle = ui.add_enabled(
        row.include,
        egui::TextEdit::singleline(&mut row.angle)
            .id_salt(("sync-angle", id))
            .desired_width(120.0),
    );
    record_keyed_rect("sync_angle", id, angle.rect);
    ui.add_enabled_ui(row.include, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::HALF;
            for (label, by, key) in [("−", -1, "sync_earlier"), ("+", 1, "sync_later")] {
                if by > 0 {
                    let frames = ui
                        .add(egui::DragValue::new(&mut row.offset).suffix(" frames"))
                        .on_hover_text("Drag, or click to type");
                    record_keyed_rect("sync_offset", id, frames.rect);
                }
                let nudge = ui
                    .add(egui::Button::new(label).min_size(egui::vec2(22.0, 22.0)))
                    .on_hover_text(if by < 0 {
                        "One frame earlier"
                    } else {
                        "One frame later"
                    });
                record_keyed_rect(key, id, nudge.rect);
                if nudge.clicked() {
                    row.offset = row.offset.saturating_add(by);
                }
            }
            ui.colored_label(color::TEXT_MUTED, seconds(document, row.offset));
        });
    });
    let (text, detail, tone) = match_words(document, row);
    let words = ui.vertical(|ui| {
        ui.colored_label(tone, text);
        if !detail.is_empty() {
            ui.colored_label(
                color::TEXT_MUTED,
                egui::RichText::new(detail).size(type_size::CAPTION),
            );
        }
    });
    record_keyed_rect("sync_match", id, words.response.rect);
}

/// How sure the match is, in one line and a smaller second one.
fn match_words(document: &Document, row: &Row) -> (String, String, egui::Color32) {
    let measured = match row.found {
        Found::Reference => {
            return (
                "Reference".to_owned(),
                "The others are measured from it".to_owned(),
                color::TEXT_SECONDARY,
            );
        }
        Found::Saved => {
            return (
                "Saved offset".to_owned(),
                String::new(),
                color::TEXT_SECONDARY,
            );
        }
        Found::Measured(measured) => measured,
    };
    let mut detail = Vec::new();
    if let Some(offset) = measured.offset() {
        let nudged = row.offset - offset.frames(document.fps).0;
        if row.include && nudged != 0 {
            detail.push(format!("moved {nudged:+} by hand"));
        }
        detail.push(format!(
            "{} s of shared sound",
            offset.overlap_milliseconds / 1_000
        ));
        let drift = offset.drift_microseconds / 1_000;
        if drift.abs() >= 5 {
            detail.push(format!("drifts {} ms", drift.abs()));
        }
    }
    if let SoundMatch::Matched(offset) = measured {
        let sure = offset.confidence_basis_points / 100;
        return (
            format!("Match, {sure}% clear of the next best place"),
            detail.join(" · "),
            color::STATUS_SUCCESS,
        );
    }
    detail.push(if row.include {
        "Using the offset you set".to_owned()
    } else {
        "Tick it to set the offset by hand".to_owned()
    });
    (
        measured.refusal().unwrap_or_default().to_owned(),
        detail.join(" · "),
        color::STATUS_WARNING,
    )
}

fn finish_buttons(
    ui: &mut egui::Ui,
    name: &str,
    rows: &[Row],
    document: &Document,
    blocked: Option<&str>,
) -> Action {
    let mut action = Action::Stay;
    ui.separator();
    let unready = blocked
        .map(str::to_owned)
        .or_else(|| unready(name, rows, document));
    if let Some(reason) = &unready {
        ui.colored_label(color::STATUS_WARNING, reason);
    }
    ui.horizontal(|ui| {
        let save = ui.add_enabled(unready.is_none(), egui::Button::new("Save"));
        record_strip_rect("sync_save", save.rect);
        if save.clicked() {
            action = Action::Save;
        }
        let again = ui
            .button("Choose recordings…")
            .on_hover_text("Go back, change the recordings and measure again");
        record_strip_rect("sync_again", again.rect);
        if again.clicked() {
            action = Action::Choose;
        }
        let cancel = ui.button("Cancel");
        record_strip_rect("sync_cancel", cancel.rect);
        if cancel.clicked() {
            action = Action::Close;
        }
    });
    action
}

/// What still stops the set from being saved.
fn unready(name: &str, rows: &[Row], document: &Document) -> Option<String> {
    let kept: Vec<_> = rows.iter().filter(|row| row.include).collect();
    if kept.len() < 2 {
        return Some("Keep at least two recordings in the set.".to_owned());
    }
    if !kept.iter().any(|row| is_camera(document, row.asset)) {
        return Some("Keep at least one camera in the set.".to_owned());
    }
    if let Some(row) = kept.iter().find(|row| document.asset(row.asset).is_none()) {
        return Some(format!("{} is no longer in the project.", row.angle));
    }
    if name.trim().is_empty() || kept.iter().any(|row| row.angle.trim().is_empty()) {
        return Some("Give the set and every angle a name.".to_owned());
    }
    let mut names = BTreeSet::new();
    kept.iter()
        .find(|row| !names.insert(row.angle.trim().to_lowercase()))
        .map(|row| format!("Two angles are called {}.", row.angle.trim()))
}

fn measured_rows(
    document: &Document,
    saved: &[SyncGroupMember],
    reference: AssetId,
    found: &BTreeMap<AssetId, SoundMatch>,
) -> Vec<Row> {
    let mut names = BTreeSet::new();
    document
        .media_pool
        .iter()
        .filter_map(|asset| {
            let found = if asset.id == reference {
                Found::Reference
            } else {
                Found::Measured(*found.get(&asset.id)?)
            };
            let kept = saved.iter().find(|member| member.asset == asset.id);
            let base = kept.map_or_else(
                || {
                    Path::new(&asset.name)
                        .file_stem()
                        .map_or_else(|| asset.name.clone(), |stem| stem.to_string_lossy().into())
                },
                |member| member.angle_name.clone(),
            );
            let mut angle = base.clone();
            let mut copy = 2;
            while !names.insert(angle.trim().to_lowercase()) {
                angle = format!("{base} {copy}");
                copy += 1;
            }
            let measured = match found {
                Found::Measured(measured) => measured.offset(),
                Found::Reference | Found::Saved => None,
            };
            Some(Row {
                asset: asset.id,
                angle,
                offset: measured.map_or(0, |offset| offset.frames(document.fps).0),
                include: !matches!(found, Found::Measured(measured) if measured.refusal().is_some()),
                found,
            })
        })
        .collect()
}

/// Media that can be synced: anything recorded over time.
fn recordings(document: &Document) -> impl Iterator<Item = &MediaAsset> {
    document
        .media_pool
        .iter()
        .filter(|asset| asset.kind != MediaKind::Image)
}

fn members<'a>(
    document: &Document,
    group: &'a SyncGroup,
    keep: impl Fn(&MediaAsset) -> bool,
) -> Vec<&'a SyncGroupMember> {
    group
        .members
        .iter()
        .filter(|member| document.asset(member.asset).is_some_and(&keep))
        .collect()
}

/// A sound recorder when the set has one, and otherwise the first camera with
/// sound.
fn default_sound(document: &Document, group: &SyncGroup) -> Option<AssetId> {
    let heard = members(document, group, |asset| {
        asset.kind.supports(TrackKind::Audio)
    });
    heard
        .iter()
        .find(|member| !is_camera(document, member.asset))
        .or_else(|| heard.first())
        .map(|member| member.asset)
}

fn member_choice(
    ui: &mut egui::Ui,
    label: &str,
    group: SyncGroupId,
    members: &[&SyncGroupMember],
    chosen: &mut AssetId,
) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [48.0, ui.spacing().interact_size.y],
            egui::Label::new(label).halign(egui::Align::Min),
        );
        let shown = members
            .iter()
            .find(|member| member.asset == *chosen)
            .map_or("", |member| member.angle_name.as_str());
        egui::ComboBox::from_id_salt(("sync-member", label, group.0))
            .selected_text(shown)
            .width(150.0)
            .show_ui(ui, |ui| {
                for member in members {
                    ui.selectable_value(chosen, member.asset, &member.angle_name);
                }
            });
    });
}

fn saved_group(document: &Document, id: SyncGroupId) -> Option<&SyncGroup> {
    let groups = &document.catalog.sync_groups;
    groups.iter().find(|group| group.id == id)
}

fn new_name(document: &Document) -> String {
    let taken = |name: &str| {
        let groups = &document.catalog.sync_groups;
        groups.iter().any(|group| group.name == name)
    };
    let mut name = "Cameras".to_owned();
    let mut number = 2;
    while taken(&name) {
        name = format!("Cameras {number}");
        number += 1;
    }
    name
}

fn count(number: usize, thing: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {thing}{plural}")
}

/// Frames as signed seconds, to the millisecond.
fn seconds(document: &Document, frames: i64) -> String {
    let milliseconds = i128::from(frames) * i128::from(document.fps.denominator()) * 1_000
        / i128::from(document.fps.numerator().max(1));
    let sign = if milliseconds < 0 { "−" } else { "+" };
    let size = milliseconds.unsigned_abs();
    format!("{sign}{}.{:03} s", size / 1_000, size % 1_000)
}

#[cfg(test)]
#[path = "sync_cameras_ui_tests.rs"]
mod tests;
