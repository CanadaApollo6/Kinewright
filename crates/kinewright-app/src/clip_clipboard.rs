//! Copying, cutting, pasting and duplicating clips on the timeline on screen.
//!
//! The copied clips stay in this app. Only their count goes to the system
//! clipboard, because the window system reports a paste key only while there is
//! some text to paste.

use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    ClipId, Command, CompositeId, CopiedClips, Document, Event, IncidentSubject, JournalCommand,
    Operation, PasteError, PastePlan, ThreePointMode, TimeCode, TimelineRevision,
};
use kinewright_project::operation_actor::Notification;

use crate::{
    app::KinewrightApp, graphic_copy_ui::refuses, keys::KeyAction, mixer_ui::record_strip_rect,
    selection::Selection, shots::refusal,
};

#[derive(Default)]
pub(crate) struct ClipClipboard {
    held: Option<Held>,
}

/// Copied clips, and the open project they came from.
struct Held {
    session: u64,
    /// The project when the clips were last known to mean what was copied.
    document: Arc<Document>,
    clips: CopiedClips,
}

impl Held {
    /// Follow the project to `now`, reached from `previous` by `change`. False
    /// when something the clips use is gone or may be something else.
    fn follow(
        &mut self,
        previous: &Arc<Document>,
        now: &Arc<Document>,
        change: Option<&JournalCommand>,
    ) -> bool {
        // A studio view replaces the project without a change to follow.
        let same = (Arc::ptr_eq(&self.document, previous)
            || self.clips.same_after(&self.document, previous, None))
            && (Arc::ptr_eq(previous, now) || self.clips.same_after(previous, now, change));
        self.document = Arc::clone(now);
        same
    }
}

/// A paste the project has not shown yet.
pub(crate) struct Pasting {
    timeline: CompositeId,
    /// The project the paste was planned on. It is refused on any other, where
    /// the ids it names may belong to something else.
    expected: TimelineRevision,
    /// The batch as the project receives it.
    operations: Vec<Operation>,
    clips: Vec<ClipId>,
    /// Where the playhead was, and where it goes once the clips are there.
    playhead: Option<(TimeCode, TimeCode)>,
}

/// Where a paste at the playhead starts. The playhead stops on the last frame,
/// so there it means the end of the timeline.
fn paste_position(document: &Document, playhead: TimeCode) -> TimeCode {
    if playhead.0 >= document.duration.0 - 1 {
        document.duration
    } else {
        playhead
    }
}

/// The timeline as `plan` leaves it.
fn pasted(document: &Document, plan: &PastePlan) -> Result<Document, PasteError> {
    let mut after = document.clone();
    for operation in &plan.operations {
        operation.apply(&mut after)?;
    }
    Ok(after)
}

/// Copies of `clips` straight after them: over free space, or else making room
/// so that nothing is replaced.
fn duplicate_plan(document: &Document, clips: &CopiedClips) -> Result<PastePlan, PasteError> {
    let at = clips
        .start()
        .checked_add(clips.duration())
        .ok_or(kinewright_core::OpError::TimeOverflow)?;
    let plan = clips.paste(document, at, ThreePointMode::Overwrite)?;
    if plan.overlaps(document)?.is_empty() {
        Ok(plan)
    } else {
        clips.paste(document, at, ThreePointMode::Insert)
    }
}

fn count(clips: usize) -> String {
    if clips == 1 {
        "1 clip".to_owned()
    } else {
        format!("{clips} clips")
    }
}

impl KinewrightApp {
    /// Take the selected clips, or say why there is nothing to take.
    fn selected_copy(&mut self) -> Option<CopiedClips> {
        if self.focused().transcript_selection.is_some() {
            "Transcript words are selected.".clone_into(&mut self.status);
            return None;
        }
        let copied = CopiedClips::copy(self.focused().view(), &self.focused().selected_clips());
        copied.map_err(|error| self.status = error.to_string()).ok()
    }

    pub(crate) fn copy_selected_clips(&mut self, ctx: &egui::Context) -> bool {
        // Text selected in a label is copied as text.
        if label_text_selected(ctx) {
            return false;
        }
        let Some(clips) = self.selected_copy() else {
            return false;
        };
        let count = count(clips.len());
        ctx.copy_text(format!("{count} from Kinewright"));
        self.status = format!("Copied {count}");
        self.clip_clipboard.held = Some(Held {
            session: self.focused().id,
            document: Arc::clone(&self.focused().document),
            clips,
        });
        true
    }

    pub(crate) fn cut_selected_clips(&mut self, ctx: &egui::Context) {
        if !self.refuse_ja1_manual_edit() && self.copy_selected_clips(ctx) {
            self.delete_selected_clips(self.ripple_mode);
        }
    }

    pub(crate) fn paste_clips_at_playhead(&mut self, mode: ThreePointMode) {
        let session = &self.projects[self.focused_project];
        let now = &session.document;
        self.clip_clipboard
            .held
            .take_if(|held| held.session == session.id && !held.follow(now, now, None));
        let playhead = session.position;
        let at = paste_position(session.view(), playhead);
        let Some(held) = &self.clip_clipboard.held else {
            "No clips copied.".clone_into(&mut self.status);
            return;
        };
        if held.session != session.id && !held.clips.stands_alone() {
            "The copied clips belong to another project.".clone_into(&mut self.status);
            return;
        }
        let plan = held.clips.paste(session.view(), at, mode);
        let end = TimeCode(at.0.saturating_add(held.clips.duration().0));
        self.send_paste(plan, Some((playhead, end)));
    }

    pub(crate) fn duplicate_selected_clips(&mut self) {
        if let Some(clips) = self.selected_copy() {
            let plan = duplicate_plan(self.focused().view(), &clips);
            self.send_paste(plan, None);
        }
    }

    /// Send new clips that are selected once the project shows them. False when
    /// they were not sent, which the status line explains.
    pub(crate) fn send_paste(
        &mut self,
        plan: Result<PastePlan, PasteError>,
        playhead: Option<(TimeCode, TimeCode)>,
    ) -> bool {
        if self.refuse_ja1_manual_edit() {
            return false;
        }
        let session = self.focused();
        // Clip ids are chosen from the project on screen, so a second paste
        // waits until it shows the first.
        if session.pasting.is_some() {
            "Still pasting.".clone_into(&mut self.status);
            return false;
        }
        let document = Arc::clone(session.view());
        let (timeline, expected) = (session.open_timeline(), session.revision);
        let playhead_now = session.position;
        let checked = plan.and_then(|mut plan| {
            plan.operations =
                crate::parent_ui::letting_go(&document, playhead_now, plan.operations);
            pasted(&document, &plan)?;
            Ok(plan)
        });
        match checked {
            Ok(plan) => {
                let operations: Vec<_> = (plan.operations.into_iter())
                    .map(|operation| operation.inside(timeline))
                    .collect();
                let command = Command::DoBatchIfRevision {
                    expected,
                    operations: operations.clone(),
                };
                if let Err(error) = self.focused_mut().send_manual_command(command) {
                    self.note_manual_send_error(
                        error,
                        IncidentSubject::Project,
                        "Core actor stopped while pasting",
                    );
                    return false;
                }
                self.focused_mut().pasting = Some(Pasting {
                    timeline,
                    expected,
                    operations,
                    clips: plan.clips,
                    playhead,
                });
                "Pasting…".clone_into(&mut self.status);
                return true;
            }
            Err(PasteError::Operation(error)) => self.status = refusal(&document, &error),
            Err(PasteError::ShotInsideItself(shot)) => {
                self.status = refusal(
                    &document,
                    &kinewright_core::OpError::CompositeContainsItself(shot),
                );
            }
            Err(error) => self.status = error.to_string(),
        }
        false
    }

    /// Follow a paste the project turned down, so another can be made.
    pub(crate) fn observe_paste_reply(&mut self, project_index: usize, reply: &Notification) {
        self.projects[project_index].pasting.take_if(|pasting| {
            let outdated = matches!(
                reply,
                Ok(Event::RevisionConflict { expected, token: None, .. })
                    if *expected == pasting.expected
            );
            outdated || refuses(reply, |first| pasting.operations.first() == Some(first))
        });
    }

    /// Let go of a paste that nothing will answer. A host answers each edit it
    /// passes on, but can drop the ones that wait for their turn. Call this once
    /// the answers that came are read.
    pub(crate) fn forget_dropped_pastes(&mut self) {
        for session in &mut self.projects {
            let attachment = session.ja1.as_ref();
            if attachment.is_some_and(|ja1| ja1.host_attached() && !ja1.manual_edits_pending()) {
                session.pasting = None;
            }
        }
    }

    /// Select clips that were just pasted and put the playhead after them.
    /// Also let go of copied clips once something they use has left the project:
    /// its id may belong to something else by now, or later.
    pub(crate) fn settle_paste(
        &mut self,
        project_index: usize,
        previous: &Arc<Document>,
        applied: Option<&JournalCommand>,
    ) {
        let session = &mut self.projects[project_index];
        let clipboard = &mut self.clip_clipboard;
        clipboard.held.take_if(|held| {
            held.session == session.id && !held.follow(previous, &session.document, applied)
        });
        let Some(pasted) = session.pasting.take_if(|pasting| {
            matches!(applied, Some(JournalCommand::DoBatch(done)) if *done == pasting.operations)
        }) else {
            return;
        };
        if session.open_timeline() != pasted.timeline {
            return;
        }
        session.selected_marker = None;
        session.selected_asset = None;
        session.reconcile_source_state();
        session.set_selection(Selection::of(pasted.clips));
        if let Some((from, to)) = pasted.playhead
            && session.position == from
            && !self.playing
        {
            session.position = to;
            session.keep_position_inside();
        }
    }

    /// The clipboard entries of the Edit menu and of a clip's own menu.
    pub(crate) fn clipboard_menu(&mut self, ui: &mut egui::Ui) {
        let selected = self.focused().selected_clip.is_some();
        let held = self.clip_clipboard.held.is_some();
        for (action, name, label, enabled) in [
            (KeyAction::Cut, "menu_cut", "Cut", selected),
            (KeyAction::Copy, "menu_copy", "Copy", selected),
            (KeyAction::Paste, "menu_paste", "Paste over", held),
            (
                KeyAction::PasteInsert,
                "menu_paste_insert",
                "Paste and shift",
                held,
            ),
            (
                KeyAction::Duplicate,
                "menu_duplicate",
                "Duplicate",
                selected,
            ),
        ] {
            let shortcut = crate::keys::KEYMAP
                .iter()
                .find(|binding| binding.action == action)
                .map_or("", |binding| binding.shortcut);
            let button = ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(shortcut));
            record_strip_rect(name, button.rect);
            if button.clicked() {
                self.perform_key_action(action, ui.ctx());
                ui.close();
            }
        }
    }
}

fn label_text_selected(ctx: &egui::Context) -> bool {
    ctx.plugin_opt::<egui::text_selection::LabelSelectionState>()
        .is_some_and(|labels| labels.lock().has_selection())
}

#[cfg(test)]
#[path = "clip_clipboard_tests.rs"]
mod tests;
