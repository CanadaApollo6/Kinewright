use std::sync::Arc;

use eframe::egui;
use kinewright_agent::tracked_graphics::{
    self, Correction, GraphicPlan, Sample, recovered_frames,
    shared::{self, Target},
};
use kinewright_core::{
    Analysis, ClipId, Document, EffectId, MotionFollower, MotionTrack, Operation, TimeCode,
    TimelineRevision,
};

use super::{
    Controls, PreviewKey, Request, Staged, clip_label, correction_chips, found_again,
    insert_correction, motion_channels, motion_details, normalized, paint_box, paint_corrections,
    paint_path, paint_recoveries, recovery_button, sample_list,
};
use crate::theme::color;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CorrectKey {
    pub(super) revision: TimelineRevision,
    pub(super) name: String,
    pub(super) corrections: Vec<Correction>,
    pub(super) track: MotionTrack,
}

struct Corrected {
    key: CorrectKey,
    plan: GraphicPlan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Attach { target: Target, replace: bool },
    Detach(MotionFollower),
    Delete,
}

struct Linked {
    follower: MotionFollower,
    label: String,
    matches_saved_state: bool,
}

enum Source {
    Current(String),
    Changed(String),
    Removed,
}

struct View {
    path: GraphicPlan,
    targets: Vec<(Target, String)>,
    followers: Vec<Linked>,
    source: Source,
}

impl View {
    fn source_problem(&self) -> Option<&'static str> {
        match self.source {
            Source::Current(_) => None,
            Source::Changed(_) => Some(
                "The tracked source changed. Restore it or track the subject again. Detaching keeps existing keys.",
            ),
            Source::Removed => Some(
                "The source clip was removed. Track the subject again to make a new path. Detaching keeps existing keys.",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Saved {
    pub(super) timeline_tracks: Vec<(String, MotionTrack)>,
    name: Option<String>,
    view: Option<View>,
    frame: TimeCode,
    target: Option<Target>,
    replace: bool,
    editing: bool,
    corrections: Vec<Correction>,
    corrected: Option<Corrected>,
    confirm_delete: bool,
}

impl Saved {
    fn track(&self) -> Option<&MotionTrack> {
        let name = self.name.as_deref()?;
        self.timeline_tracks
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, track)| track)
    }

    fn has_draft(&self) -> bool {
        self.track()
            .is_some_and(|track| self.corrections != track.corrections)
    }

    fn first_last_frames(&self) -> Option<(TimeCode, TimeCode)> {
        self.track()?.first_last_frames()
    }

    pub(super) fn set_corrected(&mut self, key: CorrectKey, plan: GraphicPlan) {
        self.corrected = Some(Corrected { key, plan });
    }

    fn reset(&mut self) {
        let (frame, corrections) = self.track().map_or_else(Default::default, |track| {
            (
                track.samples.first().map_or(TimeCode::ZERO, |s| s.frame),
                track.corrections.clone(),
            )
        });
        self.frame = frame;
        self.corrections = corrections;
        self.corrected = None;
        self.target = None;
        self.replace = false;
        self.editing = false;
        self.confirm_delete = false;
    }

    fn inspect(&mut self, document: &Document, clip: ClipId) {
        self.view = self.track().map(|track| View {
            path: GraphicPlan {
                samples: track.samples.clone(),
                operations: Vec::new(),
            },
            targets: shared::targets(document, track, clip)
                .into_iter()
                .map(|target| (target, target_label(document, clip, target)))
                .collect(),
            followers: track
                .followers
                .iter()
                .map(|follower| Linked {
                    label: follower_label(document, clip, follower),
                    matches_saved_state: shared::follower_current(document, follower),
                    follower: follower.clone(),
                })
                .collect(),
            source: match track.source_clip {
                None => Source::Removed,
                Some(source) if shared::source_current(document, track) => {
                    Source::Current(clip_label(document, source))
                }
                Some(source) => Source::Changed(clip_label(document, source)),
            },
        });
        let targets = self.view.as_ref().map_or(&[][..], |view| &view.targets[..]);
        if !self
            .target
            .is_some_and(|target| targets.iter().any(|(choice, _)| *choice == target))
        {
            self.target = targets.first().map(|(target, _)| *target);
            self.replace = false;
        }
    }
}

impl Controls {
    pub(super) fn refresh_saved(&mut self, document: &Document, clip: ClipId) {
        let saved = &mut self.saved;
        let mut previous = saved.track().cloned();
        saved.timeline_tracks = shared::tracks(document)
            .map(|(name, track)| (name.to_owned(), track.clone()))
            .collect();
        if let (Some(current), Some(old)) = (saved.track(), previous.as_mut()) {
            old.followers.clone_from(&current.followers);
        }
        if saved.track().is_none() {
            saved.name = saved
                .timeline_tracks
                .iter()
                .find(|(_, track)| track.followers.iter().any(|link| link.clip == clip))
                .or_else(|| saved.timeline_tracks.first())
                .map(|(name, _)| name.clone());
            saved.reset();
        } else if saved.track() != previous.as_ref() {
            saved.reset();
        }
        saved.replace = false;
        saved.confirm_delete = false;
        saved.corrected = None;
        saved.inspect(document, clip);
    }

    pub(super) fn saved_preview_key(&self) -> Option<PreviewKey> {
        Some(PreviewKey {
            revision: self.revision?,
            source: self.saved.track()?.source_clip?,
            frame: self.saved.frame,
        })
    }

    pub(super) fn correct_current(&self, key: &CorrectKey) -> bool {
        self.revision == Some(key.revision)
            && self.saved.name.as_deref() == Some(key.name.as_str())
            && self.saved.corrections == key.corrections
            && self.saved.track() == Some(&key.track)
    }

    fn correct_key(&self) -> Option<CorrectKey> {
        Some(CorrectKey {
            revision: self.revision?,
            name: self.saved.name.clone()?,
            corrections: self.saved.corrections.clone(),
            track: self.saved.track()?.clone(),
        })
    }

    pub(super) fn has_correction(&self) -> bool {
        self.current_correction().is_some()
    }

    fn current_correction(&self) -> Option<&Corrected> {
        self.saved
            .corrected
            .as_ref()
            .filter(|corrected| self.correct_current(&corrected.key))
    }

    fn shown_path(&self) -> Option<(&GraphicPlan, &[Correction])> {
        if let Some(corrected) = self.current_correction() {
            return Some((&corrected.plan, corrected.key.corrections.as_slice()));
        }
        Some((
            &self.saved.view.as_ref()?.path,
            self.saved.track()?.corrections.as_slice(),
        ))
    }

    pub(super) fn saved_panel(
        &mut self,
        ui: &mut egui::Ui,
        document: &Document,
        clip: ClipId,
        height: f32,
    ) -> Option<Intent> {
        if self.saved.timeline_tracks.is_empty() {
            ui.label("No saved tracks in this timeline.");
            ui.weak("Under New track, choose Save as project track before applying.");
            return None;
        }
        ui.set_min_height(height);
        self.track_picker(ui, document, clip);
        let track = self.saved.track()?.clone();
        self.track_summary(ui, &track);
        let attach = self.attach_controls(ui, clip);
        let detach = self.follower_list(ui);
        self.saved_path(ui, &track);
        self.saved_corrections(ui, &track);
        self.saved_samples(ui, &track);
        let delete = self.delete_controls(ui, &track);
        attach.or(detach).or(delete)
    }

    fn track_picker(&mut self, ui: &mut egui::Ui, document: &Document, clip: ClipId) {
        let pending = self.saved.has_draft();
        let previous = self.saved.name.clone();
        let Saved {
            timeline_tracks,
            name,
            ..
        } = &mut self.saved;
        ui.horizontal(|ui| {
            ui.label("Saved track");
            if pending {
                ui.disable();
            }
            let picker = egui::ComboBox::from_id_salt("motion_track_saved")
                .width((ui.available_width() - 8.0).max(80.0))
                .selected_text(name.as_deref().map_or_else(String::new, display_name))
                .show_ui(ui, |ui| {
                    for (choice, track) in &*timeline_tracks {
                        let count = track.followers.len();
                        ui.selectable_value(
                            &mut *name,
                            Some(choice.clone()),
                            format!("{} · {count} linked", display_name(choice)),
                        );
                    }
                });
            crate::mixer_ui::record_strip_rect("motion_track_saved", picker.response.rect);
            picker.response.on_disabled_hover_text(
                "Apply the correction or choose Restore saved before switching tracks.",
            );
        });
        if self.saved.name != previous {
            self.saved.reset();
            self.saved.inspect(document, clip);
            self.error = None;
        }
    }

    fn track_summary(&self, ui: &mut egui::Ui, track: &MotionTrack) {
        let (Some(view), Some((first, last))) = (&self.saved.view, self.saved.first_last_frames())
        else {
            return;
        };
        ui.weak(format!(
            "Frames {}–{} · {} samples every {} f · {}",
            first.0,
            last.0,
            track.samples.len(),
            track.step_frames,
            motion_channels(track.motion)
        ));
        if let Source::Current(label) | Source::Changed(label) = &view.source {
            ui.weak(format!("Tracked in {label}"));
        }
        if let Some(problem) = view.source_problem() {
            ui.colored_label(color::STATUS_WARNING, problem);
        }
        let held = track.samples.iter().filter(|s| s.held).count();
        let carried = track.samples.iter().filter(|s| s.pose_carried).count();
        let found = recovered_frames(&track.samples).len();
        if held + carried > 0 {
            ui.colored_label(
                color::STATUS_WARNING,
                format!(
                    "Saved path · {held} held{} · {carried} with size and angle carried over",
                    found_again(found)
                ),
            );
        }
    }

    fn attach_controls(&mut self, ui: &mut egui::Ui, clip: ClipId) -> Option<Intent> {
        let pending = self.saved.has_draft();
        let Saved {
            view,
            target,
            replace,
            ..
        } = &mut self.saved;
        let view = view.as_ref()?;
        ui.separator();
        if view.targets.is_empty() {
            ui.weak(format!(
                "No available target on clip {clip}. Check the overlap, existing links and enabled effects."
            ));
            return None;
        }
        let previous = *target;
        let selected = view
            .targets
            .iter()
            .find(|(choice, _)| Some(*choice) == previous)
            .map_or("Choose a target", |(_, label)| label.as_str());
        ui.horizontal(|ui| {
            ui.label(format!("Attach to clip {clip}"));
            let picker = egui::ComboBox::from_id_salt("motion_track_target")
                .width((ui.available_width() - 8.0).max(80.0))
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (index, (choice, label)) in view.targets.iter().enumerate() {
                        let row = ui.selectable_value(&mut *target, Some(*choice), label.as_str());
                        crate::mixer_ui::record_keyed_rect(
                            "motion_track_target_row",
                            u64::try_from(index).unwrap_or(u64::MAX),
                            row.rect,
                        );
                    }
                });
            crate::mixer_ui::record_strip_rect("motion_track_target", picker.response.rect);
        });
        if *target != previous {
            self.error = None;
            *replace = false;
        }
        let pending_message =
            pending.then_some("Apply the correction or choose Restore saved before attaching.");
        let mut attach = false;
        ui.horizontal(|ui| {
            let consent = ui.checkbox(&mut *replace, "Replace all keys, including outside the overlap");
            if consent.changed() {
                self.error = None;
            }
            crate::mixer_ui::record_strip_rect("motion_track_attach_replace", consent.rect);
            consent.on_hover_text(
                "Overwrite animation already on the chosen channels. Without this, Attach leaves existing keys alone and refuses.",
            );
            let problem = view.source_problem().or(pending_message);
            let button = ui.add_enabled(
                problem.is_none() && target.is_some(),
                egui::Button::new("Attach"),
            );
            crate::mixer_ui::record_strip_rect("motion_track_attach", button.rect);
            attach = button
                .on_hover_text("Write the saved path as editable keys in one undo step. Nothing is tracked again.")
                .on_disabled_hover_text(problem.unwrap_or("Choose what should follow the track."))
                .clicked();
        });
        if let Some(message) = pending_message {
            ui.weak(message);
        }
        let target = (*target).filter(|_| attach)?;
        Some(Intent::Attach {
            target,
            replace: *replace,
        })
    }

    fn follower_list(&self, ui: &mut egui::Ui) -> Option<Intent> {
        let view = self.saved.view.as_ref()?;
        if view.followers.is_empty() {
            ui.weak("Nothing follows this track yet.");
            return None;
        }
        ui.label(format!("Linked targets · {}", view.followers.len()));
        let edited = view
            .followers
            .iter()
            .filter(|f| !f.matches_saved_state)
            .count();
        if edited > 0 {
            ui.colored_label(
                color::STATUS_WARNING,
                format!(
                    "{edited} edited since attaching. Corrections never overwrite them. Detach to keep their keys."
                ),
            );
        }
        let mut detach = None;
        egui::ScrollArea::vertical()
            .id_salt("motion-track-followers")
            .max_height(88.0)
            .show(ui, |ui| {
                for (index, follower) in view.followers.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let button = ui.small_button("Detach");
                        crate::mixer_ui::record_keyed_rect(
                            "motion_track_detach",
                            u64::try_from(index).unwrap_or(u64::MAX),
                            button.rect,
                        );
                        if button
                            .on_hover_text(
                                "Stop following this track. Its current keys stay editable.",
                            )
                            .clicked()
                        {
                            detach = Some(Intent::Detach(follower.follower.clone()));
                        }
                        let text = if follower.matches_saved_state {
                            egui::RichText::new(&follower.label).weak()
                        } else {
                            egui::RichText::new(format!(
                                "{} · clip or keys changed",
                                follower.label
                            ))
                            .color(color::STATUS_WARNING)
                        };
                        ui.add(egui::Label::new(text).truncate());
                    });
                }
            });
        detach
    }

    fn saved_path(&mut self, ui: &mut egui::Ui, track: &MotionTrack) {
        let Some((first, last)) = self.saved.first_last_frames() else {
            return;
        };
        ui.separator();
        if track.source_clip.is_some() {
            self.saved_picture(ui, track);
        }
        let next = self
            .shown_path()
            .and_then(|(path, _)| next_flagged(&path.samples, self.saved.frame));
        ui.horizontal(|ui| {
            if ui.small_button("First frame").clicked() {
                self.saved.frame = first;
            }
            if let Some(next) = next {
                let button = ui.small_button("Next flagged frame");
                crate::mixer_ui::record_strip_rect("motion_track_saved_flagged", button.rect);
                if button
                    .on_hover_text("Jump to the next held or carried-over sample.")
                    .clicked()
                {
                    self.saved.frame = next;
                }
            }
            ui.label("Project frame");
            ui.spacing_mut().slider_width = (ui.available_width() - 95.0).clamp(60.0, 480.0);
            let scrub = ui.add(egui::Slider::new(&mut self.saved.frame.0, first.0..=last.0));
            crate::mixer_ui::record_strip_rect("motion_track_saved_frame", scrub.rect);
        });
        let found = self
            .shown_path()
            .map(|(path, _)| recovered_frames(&path.samples));
        recovery_button(ui, &found.unwrap_or_default(), &mut self.saved.frame);
        if let Some(pose) = self
            .shown_path()
            .and_then(|(path, _)| path.pose_at(self.saved.frame))
        {
            ui.weak(motion_details(track.motion, pose))
                .on_hover_text("Subject in the source picture. Positive rotation is clockwise.");
        }
    }

    fn saved_picture(&mut self, ui: &mut egui::Ui, track: &MotionTrack) {
        let Some((image, response)) = self.picture_well(ui) else {
            return;
        };
        if self.saved.editing
            && let Some(pointer) = response.interact_pointer_pos()
            && (response.clicked() || response.dragged())
        {
            let origin = ui
                .input(|input| input.pointer.press_origin())
                .unwrap_or(pointer);
            if image.contains(origin) {
                self.saved_correct(normalized(image, pointer));
            }
        }
        self.paint_saved_overlay(ui, image, track);
    }

    fn saved_correct(&mut self, center: [u16; 2]) {
        let Some((first, last)) = self.saved.first_last_frames() else {
            return;
        };
        let frame = self.saved.frame;
        let result = if first < frame && frame <= last {
            insert_correction(&mut self.saved.corrections, frame, center)
        } else {
            Err("The saved starting box is fixed. Correct a later frame.".into())
        };
        self.error = result.err();
    }

    fn paint_saved_overlay(&self, ui: &egui::Ui, rect: egui::Rect, track: &MotionTrack) {
        let painter = ui.painter().with_clip_rect(rect);
        let Some((path, measured)) = self.shown_path() else {
            return;
        };
        paint_path(&painter, rect, &path.samples);
        paint_recoveries(&painter, rect, &path.samples);
        paint_corrections(&painter, rect, &self.saved.corrections);
        if let Some(mut pose) = path.pose_at(self.saved.frame) {
            if let Some(pick) = self
                .saved
                .corrections
                .iter()
                .find(|correction| correction.frame == self.saved.frame)
                && !measured.contains(pick)
            {
                pose.center = pick.center;
            }
            paint_box(
                &painter,
                rect,
                pose,
                track.box_size,
                track.motion.rotation(),
            );
        }
    }

    fn saved_corrections(&mut self, ui: &mut egui::Ui, track: &MotionTrack) {
        if !self.saved.has_draft()
            && self
                .saved
                .view
                .as_ref()
                .is_none_or(|view| view.source_problem().is_some())
        {
            return;
        }
        let editing = self.saved.editing;
        let restore = ui.horizontal(|ui| {
            let edit = ui.checkbox(&mut self.saved.editing, "Edit corrections");
            crate::mixer_ui::record_strip_rect("motion_track_saved_edit", edit.rect);
            edit.on_hover_text(
                "Click the subject on later frames, then re-track to review the update for every linked target.",
            );
            if self.saved.editing && self.saved.has_draft() {
                let restore = ui.small_button("Restore saved");
                crate::mixer_ui::record_strip_rect("motion_track_restore", restore.rect);
                return restore.clicked();
            }
            false
        }).inner;
        if restore || (editing && !self.saved.editing) {
            self.error = None;
            self.saved.corrections.clone_from(&track.corrections);
            self.saved.corrected = None;
        }
        if !self.saved.editing {
            return;
        }
        let count = samples_for(track, &self.saved.corrections);
        ui.weak(format!(
            "Click the subject on a later frame to correct it · {count} samples"
        ));
        let previous_count = self.saved.corrections.len();
        correction_chips(
            ui,
            &mut self.saved.corrections,
            &mut self.saved.frame,
            "motion-track-saved-corrections",
        );
        if previous_count != self.saved.corrections.len() {
            self.error = None;
        }
        if count > 120 {
            ui.colored_label(
                color::STATUS_WARNING,
                "These corrections add too many samples. Delete one to stay within 120.",
            );
        }
        if let Some(view) = &self.saved.view
            && !view.followers.is_empty()
        {
            let count = view.followers.len();
            let names = view
                .followers
                .iter()
                .map(|follower| follower.label.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            ui.colored_label(
                color::STATUS_WARNING,
                format!(
                    "Applying this correction rewrites keys on {count} linked target{}. {names}",
                    plural(count)
                ),
            );
        }
    }

    fn saved_samples(&mut self, ui: &mut egui::Ui, track: &MotionTrack) {
        let (Some((path, corrections)), Some((first, _))) =
            (self.shown_path(), self.saved.first_last_frames())
        else {
            return;
        };
        let frame = sample_list(
            ui,
            "motion-track-saved-samples",
            &path.samples,
            corrections,
            track.motion,
            first,
            self.saved.frame,
        );
        self.saved.frame = frame;
    }

    fn delete_controls(&mut self, ui: &mut egui::Ui, track: &MotionTrack) -> Option<Intent> {
        ui.separator();
        let unused = track.followers.is_empty();
        if self.saved.confirm_delete && unused {
            let name = self.saved.name.as_deref().map(display_name)?;
            let mut intent = None;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    color::STATUS_DANGER,
                    format!("Delete “{name}” from the project?"),
                );
                let delete = ui.button("Delete track");
                crate::mixer_ui::record_strip_rect("motion_track_delete_confirm", delete.rect);
                if delete.clicked() {
                    intent = Some(Intent::Delete);
                }
                if ui.button("Keep").clicked() {
                    self.saved.confirm_delete = false;
                }
            });
            return intent;
        }
        self.saved.confirm_delete = false;
        let delete = ui.add_enabled(unused, egui::Button::new("Delete track…"));
        crate::mixer_ui::record_strip_rect("motion_track_delete", delete.rect);
        if delete
            .on_hover_text("Remove this saved path from the project in one undo step.")
            .on_disabled_hover_text("Detach every linked target before deleting this track.")
            .clicked()
        {
            self.saved.confirm_delete = true;
        }
        None
    }

    pub(super) fn resolve(
        &self,
        document: &Document,
        clip: ClipId,
        intent: &Intent,
    ) -> Result<Vec<Operation>, String> {
        let name = self.saved.name.as_deref().ok_or("Choose a saved track.")?;
        match intent {
            Intent::Attach { target, replace } => {
                shared::attach(document, name, clip, *target, *replace)
            }
            Intent::Detach(follower) => shared::detach(document, name, follower),
            Intent::Delete => shared::remove(document, name),
        }
    }

    fn retrack_blocker(&self) -> Option<String> {
        let (Some(track), Some(view)) = (self.saved.track(), &self.saved.view) else {
            return Some("Choose a saved track.".into());
        };
        if let Some(problem) = view.source_problem() {
            return Some(problem.into());
        }
        let edited = view
            .followers
            .iter()
            .filter(|follower| !follower.matches_saved_state)
            .map(|follower| follower.label.as_str())
            .collect::<Vec<_>>();
        if !edited.is_empty() {
            return Some(format!(
                "Detach {} before re-tracking. Their timing, settings or keys have changed. Detaching keeps the keys.",
                edited.join("; ")
            ));
        }
        if self.saved.corrections == track.corrections {
            return Some("Change a correction to re-track.".into());
        }
        if samples_for(track, &self.saved.corrections) > 120 {
            return Some("Delete a correction to stay within 120 samples.".into());
        }
        None
    }

    pub(super) fn saved_status(&self, ui: &mut egui::Ui) {
        if let Some(corrected) = self.current_correction() {
            let samples = &corrected.plan.samples;
            let held = samples.iter().filter(|s| s.held).count();
            let carried = samples.iter().filter(|s| s.pose_carried).count();
            let found = found_again(recovered_frames(samples).len());
            let count = corrected.key.track.followers.len();
            ui.colored_label(
                if held + carried > 0 {
                    color::STATUS_WARNING
                } else {
                    color::STATUS_SUCCESS
                },
                format!(
                    "Correction ready · {count} linked target{} · {held} held{found} · {carried} carried over · one undo step",
                    plural(count)
                ),
            );
        } else if self.saved.editing {
            if let Some(reason) = self.retrack_blocker() {
                ui.colored_label(color::STATUS_WARNING, reason);
            } else {
                ui.weak("Re-track to review the corrected path before applying.");
            }
        }
    }

    pub(super) fn saved_buttons(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        analysis: &Arc<dyn Analysis>,
        available: bool,
    ) -> bool {
        if !self.saved.editing {
            return false;
        }
        let count = self.saved.track().map_or(0, |track| track.followers.len());
        let label = if count == 0 {
            "Re-track path".to_owned()
        } else {
            format!("Re-track {count} linked target{}", plural(count))
        };
        let blocker = self.retrack_blocker();
        let start = ui.add_enabled(available && blocker.is_none(), egui::Button::new(label));
        crate::mixer_ui::record_strip_rect("motion_track_retrack", start.rect);
        let start = start.on_disabled_hover_text(
            blocker.unwrap_or_else(|| "Wait for the current worker to finish.".into()),
        );
        if start.clicked()
            && let Some(key) = self.correct_key()
        {
            self.error = None;
            self.launch(
                Request::Correct(Box::new(key)),
                document,
                analysis,
                ui.ctx(),
            );
        }
        let apply = ui.add_enabled(
            !self.correcting() && self.current_correction().is_some(),
            egui::Button::new("Apply correction"),
        );
        crate::mixer_ui::record_strip_rect("motion_plan_apply", apply.rect);
        if !apply.clicked() {
            return false;
        }
        self.staged = self.stage_correction();
        self.staged.is_some()
    }

    pub(super) fn correcting(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| matches!(worker.request, Request::Correct(_)))
    }

    fn stage_correction(&self) -> Option<Staged> {
        let corrected = self.current_correction().filter(|_| !self.correcting())?;
        Some(Staged {
            revision: corrected.key.revision,
            operations: corrected.plan.operations.clone(),
        })
    }
}

fn samples_for(track: &MotionTrack, corrections: &[Correction]) -> usize {
    track.first_last_frames().map_or(0, |(first, last)| {
        tracked_graphics::sample_count(first, last, track.step_frames, corrections)
    })
}

pub(super) fn correct_samples(key: &CorrectKey) -> usize {
    samples_for(&key.track, &key.corrections)
}

fn next_flagged(samples: &[Sample], frame: TimeCode) -> Option<TimeCode> {
    let flagged = || {
        samples
            .iter()
            .filter(|sample| sample.held || sample.pose_carried)
    };
    flagged()
        .find(|sample| sample.frame > frame)
        .or_else(|| flagged().next())
        .map(|sample| sample.frame)
}

pub(super) fn default_name(document: &Document) -> String {
    (1..=document.motion_tracks.len() + 1)
        .map(|index| format!("Track {index}"))
        .find(|name| !document.motion_tracks.contains_key(name))
        .unwrap_or_default()
}

pub(super) fn display_name(name: &str) -> String {
    crate::display_text::display_text(&[name], 44)
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn follower_label(document: &Document, selected: ClipId, follower: &MotionFollower) -> String {
    let owner = if follower.clip == selected {
        "This clip".to_owned()
    } else {
        clip_label(document, follower.clip)
    };
    format!(
        "{owner} · {}",
        target_label(document, follower.clip, shared::target(follower))
    )
}

fn target_label(document: &Document, clip: ClipId, target: Target) -> String {
    match target {
        Target::Graphic { motion } => format!("Transform · {}", motion_channels(motion)),
        Target::Mask { effect } => format!("Mask · effect {effect}"),
        Target::MaskWindow { effect, window } => {
            format!("Mask · effect {effect} · window W{window}")
        }
        Target::MatteWindow { effect, window } => format!(
            "{} · effect {effect} · colour window W{window}",
            node_name(document, clip, effect)
        ),
    }
}

fn node_name(document: &Document, clip: ClipId, effect: EffectId) -> &str {
    document
        .clip(clip)
        .and_then(|clip| clip.effects.iter().find(|candidate| candidate.id == effect))
        .map_or("Colour node", |effect| {
            crate::inspector_ui::effect_display_name(&effect.name)
        })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        GRAPHIC, REVISION, click, paint_ui, painted, pending, plan, pointer,
        track_with_hold_and_carry,
    };
    use super::super::{Mode, Picture, Reply};
    use super::*;
    use kinewright_agent::tracked_graphics::TrackMotion;
    use kinewright_core::MotionTarget;

    const POSITION: Target = Target::Graphic {
        motion: TrackMotion::Position,
    };
    const MASK: Target = Target::Mask {
        effect: EffectId(4),
    };

    fn follower(clip: u64) -> MotionFollower {
        MotionFollower {
            clip: ClipId(clip),
            effect: EffectId(clip + 10),
            target: MotionTarget::Graphic {
                motion: TrackMotion::Position,
            },
            signature: "1".repeat(64),
        }
    }

    fn saved_controls(track: MotionTrack, current: &[bool]) -> Controls {
        let mut controls = Controls {
            revision: Some(REVISION),
            mode: Mode::Saved,
            ..Controls::default()
        };
        let saved = &mut controls.saved;
        saved.view = Some(View {
            path: GraphicPlan {
                samples: track.samples.clone(),
                operations: Vec::new(),
            },
            targets: vec![
                (POSITION, "Transform · Position X / Y".into()),
                (MASK, "Mask · effect 4".into()),
            ],
            followers: track
                .followers
                .iter()
                .zip(current)
                .map(|(follower, &current)| Linked {
                    follower: follower.clone(),
                    label: format!("Clip {}", follower.clip),
                    matches_saved_state: current,
                })
                .collect(),
            source: Source::Current("Clip 2".into()),
        });
        saved.timeline_tracks = vec![("Face".into(), track)];
        saved.name = Some("Face".into());
        saved.reset();
        saved.target = Some(POSITION);
        controls
    }

    fn click_panel(ctx: &egui::Context, controls: &mut Controls, name: &str) -> Option<Intent> {
        let document = Document::default();
        let mut intent = None;
        assert!(click(ctx, name, |ui| {
            if let Some(clicked) = controls.saved_panel(ui, &document, GRAPHIC, 120.0) {
                intent = Some(clicked);
            }
        }));
        intent
    }

    fn correct(controls: &mut Controls, frame: i64, center: [u16; 2]) {
        controls.saved.frame = TimeCode(frame);
        controls.saved_correct(center);
    }

    #[test]
    fn attaching_uses_the_chosen_target_and_replace_consent_without_tracking() {
        let ctx = egui::Context::default();
        let mut controls = saved_controls(track_with_hold_and_carry(Vec::new()), &[]);
        assert_eq!(
            click_panel(&ctx, &mut controls, "motion_track_attach"),
            Some(Intent::Attach {
                target: POSITION,
                replace: false
            })
        );
        assert!(click_panel(&ctx, &mut controls, "motion_track_attach_replace").is_none());
        assert!(controls.saved.replace);
        controls.error = Some("Choose Replace".into());
        click_panel(&ctx, &mut controls, "motion_track_target");
        click_panel(&ctx, &mut controls, "motion_track_target_row:1");
        assert_eq!(controls.saved.target, Some(MASK));
        assert!(!controls.saved.replace);
        assert!(controls.error.is_none());
        click_panel(&ctx, &mut controls, "motion_track_attach_replace");
        assert_eq!(
            click_panel(&ctx, &mut controls, "motion_track_attach"),
            Some(Intent::Attach {
                target: MASK,
                replace: true
            })
        );
        assert!(controls.worker.is_none());
        controls.saved.view.as_mut().unwrap().source = Source::Changed("Clip 2".into());
        assert!(click_panel(&ctx, &mut controls, "motion_track_attach").is_none());
        assert!(
            controls
                .retrack_blocker()
                .unwrap()
                .starts_with("The tracked source changed.")
        );
    }

    #[test]
    fn followers_detach_one_at_a_time_and_only_an_unused_track_deletes() {
        let ctx = egui::Context::default();
        let followers = vec![follower(7), follower(9)];
        let mut controls =
            saved_controls(track_with_hold_and_carry(followers.clone()), &[true, false]);
        let output = paint_ui(&ctx, Vec::new(), |ui| {
            let _ = controls.saved_panel(ui, &Document::default(), GRAPHIC, 120.0);
        });
        assert!(painted(&output, |text| text == "Linked targets · 2"));
        assert!(painted(&output, |text| text == "Clip 9 · clip or keys changed"));
        assert!(painted(&output, |text| text
            == "Frames 50–150 · 3 samples every 50 f · Position X / Y and Scale"));
        assert_eq!(
            click_panel(&ctx, &mut controls, "motion_track_detach:1"),
            Some(Intent::Detach(followers[1].clone()))
        );
        assert!(click_panel(&ctx, &mut controls, "motion_track_delete").is_none());
        assert!(!controls.saved.confirm_delete);
        let mut controls = saved_controls(track_with_hold_and_carry(Vec::new()), &[]);
        assert!(click_panel(&ctx, &mut controls, "motion_track_delete").is_none());
        assert!(controls.saved.confirm_delete);
        assert_eq!(
            click_panel(&ctx, &mut controls, "motion_track_delete_confirm"),
            Some(Intent::Delete)
        );
    }

    #[test]
    fn detaching_keeps_draft_picks_and_frame_but_a_changed_path_resets_them() {
        let track = track_with_hold_and_carry(vec![follower(7)]);
        let mut controls = saved_controls(track.clone(), &[false]);
        controls.saved.editing = true;
        controls.saved.replace = true;
        correct(&mut controls, 100, [5000, 5000]);
        let draft = controls.saved.corrections.clone();
        let mut document = Document::default();
        let mut detached = track;
        detached.followers.clear();
        document.motion_tracks.insert("Face".into(), detached);
        controls.refresh_saved(&document, GRAPHIC);
        assert!(controls.saved.editing);
        assert_eq!(controls.saved.corrections, draft);
        assert_eq!(controls.saved.frame, TimeCode(100));
        assert!(!controls.saved.replace);
        document.motion_tracks.get_mut("Face").unwrap().center = [1000, 2000];
        controls.refresh_saved(&document, GRAPHIC);
        assert!(!controls.saved.editing);
        assert!(controls.saved.corrections.is_empty());
    }

    #[test]
    fn retracking_needs_a_changed_correction_a_source_and_unedited_followers() {
        let mut controls = saved_controls(track_with_hold_and_carry(vec![follower(7)]), &[true]);
        assert_eq!(
            controls.retrack_blocker().as_deref(),
            Some("Change a correction to re-track.")
        );
        correct(&mut controls, 100, [5000, 5000]);
        assert!(controls.retrack_blocker().is_none());
        controls.saved.view.as_mut().unwrap().followers[0].matches_saved_state = false;
        assert_eq!(
            controls.retrack_blocker().as_deref(),
            Some(
                "Detach Clip 7 before re-tracking. Their timing, settings or keys have changed. Detaching keeps the keys."
            )
        );
        let mut removed = track_with_hold_and_carry(Vec::new());
        removed.source_clip = None;
        let mut controls = saved_controls(removed, &[]);
        controls.saved.view.as_mut().unwrap().source = Source::Removed;
        correct(&mut controls, 100, [5000, 5000]);
        assert_eq!(
            controls.retrack_blocker().as_deref(),
            Some(
                "The source clip was removed. Track the subject again to make a new path. Detaching keeps existing keys."
            )
        );
        assert!(controls.saved_preview_key().is_none());
    }

    #[test]
    fn a_correction_is_reviewed_and_staged_only_while_its_request_is_current() {
        let ctx = egui::Context::default();
        let mut controls = saved_controls(track_with_hold_and_carry(vec![follower(7)]), &[true]);
        controls.saved.editing = true;
        correct(&mut controls, 100, [5000, 6000]);
        let key = controls.correct_key().unwrap();
        let send = pending(&mut controls, Request::Correct(Box::new(key)));
        assert!(controls.stage_correction().is_none());
        send.send(Reply::Track(Ok(plan()))).unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(controls.worker.is_none());
        let staged = controls.stage_correction().unwrap();
        assert_eq!(
            (staged.revision, staged.operations),
            (REVISION, plan().operations)
        );
        assert_eq!(controls.shown_path().unwrap().0.samples.len(), 1);
        correct(&mut controls, 150, [5000, 6000]);
        assert!(controls.stage_correction().is_none());
        assert_eq!(controls.shown_path().unwrap().0.samples.len(), 3);
        controls.saved.corrections.pop();
        assert!(controls.stage_correction().is_some());
        controls.saved.timeline_tracks[0].1.followers.clear();
        assert!(controls.stage_correction().is_none());
        controls.saved.timeline_tracks[0]
            .1
            .followers
            .push(follower(7));
        controls.staged = controls.stage_correction();
        assert!(controls.take_apply(TimelineRevision(10)).is_none());
        controls.staged = controls.stage_correction();
        assert_eq!(
            controls.take_apply(REVISION),
            Some((REVISION, plan().operations))
        );
        assert!(controls.take_apply(REVISION).is_none());
        controls.revision = Some(TimelineRevision(10));
        assert!(controls.stage_correction().is_none());
    }

    #[test]
    fn changed_corrections_or_mode_cancel_a_retrack_and_drop_its_late_result() {
        let ctx = egui::Context::default();
        let mut controls = saved_controls(track_with_hold_and_carry(Vec::new()), &[]);
        correct(&mut controls, 100, [5000, 6000]);
        let key = controls.correct_key().unwrap();
        let send = pending(&mut controls, Request::Correct(Box::new(key.clone())));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        controls.cancel_stale(GRAPHIC);
        assert!(!progress.is_cancelled());
        correct(&mut controls, 150, [6000, 6000]);
        controls.cancel_stale(GRAPHIC);
        assert!(progress.is_cancelled());
        send.send(Reply::Track(Ok(plan()))).unwrap();
        controls.poll(&ctx, GRAPHIC);
        assert!(controls.saved.corrected.is_none());
        controls.saved.corrections.pop();
        let _send = pending(&mut controls, Request::Correct(Box::new(key)));
        let progress = Arc::clone(&controls.worker.as_ref().unwrap().progress);
        controls.mode = Mode::New;
        controls.cancel_stale(GRAPHIC);
        assert!(progress.is_cancelled());
    }

    #[test]
    fn saved_picture_clicks_correct_later_frames_only_while_editing() {
        let ctx = egui::Context::default();
        let mut controls = saved_controls(track_with_hold_and_carry(Vec::new()), &[]);
        let track = controls.saved.track().unwrap().clone();
        let load = |controls: &mut Controls| {
            controls.picture = Some(Picture {
                key: controls.saved_preview_key().unwrap(),
                texture: ctx.load_texture(
                    "saved-tracking-test",
                    egui::ColorImage::from_rgba_unmultiplied([2, 1], &[255; 8]),
                    egui::TextureOptions::LINEAR,
                ),
            });
        };
        let press = |controls: &mut Controls| {
            let _ = crate::mixer_ui::take_strip_rects();
            let _ = paint_ui(&ctx, Vec::new(), |ui| controls.saved_picture(ui, &track));
            let rect = crate::mixer_ui::take_strip_rects()
                .into_iter()
                .find(|(name, _)| name == "motion_track_preview")
                .unwrap()
                .1;
            let at = rect.min + rect.size() * egui::vec2(0.75, 0.5);
            for pressed in [true, false] {
                let _ = paint_ui(&ctx, pointer(at, pressed), |ui| {
                    controls.saved_picture(ui, &track);
                });
            }
        };
        load(&mut controls);
        press(&mut controls);
        assert!(controls.saved.corrections.is_empty());
        controls.saved.editing = true;
        press(&mut controls);
        assert!(controls.saved.corrections.is_empty());
        assert_eq!(
            controls.error.as_deref(),
            Some("The saved starting box is fixed. Correct a later frame.")
        );
        controls.saved.frame = TimeCode(100);
        load(&mut controls);
        press(&mut controls);
        assert_eq!(
            controls.saved.corrections,
            vec![Correction {
                frame: TimeCode(100),
                center: [7500, 5000]
            }]
        );
        assert!(controls.error.is_none());
    }

    #[test]
    fn a_reviewed_correction_lists_its_followers_holds_and_carried_samples() {
        let ctx = egui::Context::default();
        let mut controls = saved_controls(
            track_with_hold_and_carry(vec![follower(7), follower(9)]),
            &[true, true],
        );
        let track = controls.saved.track().unwrap().clone();
        controls.saved.editing = true;
        correct(&mut controls, 100, [5000, 6000]);
        let key = controls.correct_key().unwrap();
        let mut reviewed = plan();
        reviewed.samples.clone_from(&track.samples);
        controls.saved.set_corrected(key, reviewed);
        assert!(click_panel(&ctx, &mut controls, "motion_track_attach").is_none());
        let output = paint_ui(&ctx, Vec::new(), |ui| controls.saved_status(ui));
        assert!(painted(&output, |text| text
            == "Correction ready · 2 linked targets · 1 held · 1 carried over · one undo step"));
        let output = paint_ui(&ctx, Vec::new(), |ui| {
            controls.saved_corrections(ui, &track);
        });
        assert!(painted(&output, |text| text
            == "Applying this correction rewrites keys on 2 linked targets. Clip 7; Clip 9"));
        assert!(click(&ctx, "motion_track_restore", |ui| {
            controls.saved_corrections(ui, &track);
        }));
        assert!(controls.saved.editing);
        assert!(controls.saved.corrected.is_none());
        assert_eq!(controls.saved.corrections, track.corrections);
        correct(&mut controls, 100, [5000, 6000]);
        assert!(click(&ctx, "motion_track_saved_edit", |ui| {
            controls.saved_corrections(ui, &track);
        }));
        assert!(!controls.saved.editing);
        assert!(controls.saved.corrections.is_empty());
        assert!(controls.saved.corrected.is_none());
        assert!(matches!(
            click_panel(&ctx, &mut controls, "motion_track_attach"),
            Some(Intent::Attach { .. })
        ));
    }

    #[test]
    fn a_saved_path_jumps_to_the_place_where_the_subject_was_found_again() {
        let ctx = egui::Context::default();
        let mut track = track_with_hold_and_carry(Vec::new());
        track.samples[2].pose_carried = false;
        track.samples[2].recovered = true;
        let mut controls = saved_controls(track.clone(), &[]);
        assert!(click(&ctx, "motion_track_next_recovery", |ui| {
            controls.saved_path(ui, &track);
        }));
        assert_eq!(controls.saved.frame, TimeCode(150));
    }

    #[test]
    fn flagged_navigation_wraps_over_held_and_carried_samples() {
        let samples = track_with_hold_and_carry(Vec::new()).samples;
        assert_eq!(next_flagged(&samples, TimeCode(50)), Some(TimeCode(100)));
        assert_eq!(next_flagged(&samples, TimeCode(100)), Some(TimeCode(150)));
        assert_eq!(next_flagged(&samples, TimeCode(150)), Some(TimeCode(100)));
        assert_eq!(next_flagged(&samples[..1], TimeCode(50)), None);
    }
}
