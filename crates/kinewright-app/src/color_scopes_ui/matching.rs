use std::{sync::Arc, time::Duration};

use eframe::egui;
use kinewright_agent::plan_measured_shot_match;
use kinewright_core::{
    ClipId, Command, CompositeId, Document, IncidentSubject, Operation, TimeCode, TimelineRevision,
    WorkingSpace,
};
use kinewright_media::{TimelineVisualLayer, visual_layers_at};

use super::{Sample, ScopeMeasurement, ScopeRequestKey, scope_measurement_from_proof};
use crate::{app::KinewrightApp, error_ui::WorkerError, studio::Mode, theme::color};

pub(super) type MatchPlan = Result<Vec<Operation>, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Target {
    timeline: CompositeId,
    reference: ClipId,
    clip: ClipId,
    key: ScopeRequestKey,
    selected: Option<ClipId>,
    epoch: u64,
}

#[derive(Debug)]
pub(super) struct MatchIntent {
    target: Target,
    last_frame: u64,
}

fn shot(document: &Document, at: TimeCode) -> Option<ClipId> {
    let layers = visual_layers_at(document, at).ok()?;
    let [TimelineVisualLayer::Video(layer)] = layers.as_slice() else {
        return None;
    };
    (layer.transition.alpha >= 1.0
        && layer.transition.fade_mix <= 0.0
        && layer.transition.coverage.is_none())
    .then_some(layer.source.clip)
}

fn usable(proof: &ScopeMeasurement, key: ScopeRequestKey) -> bool {
    let meta = &proof.evidence.metadata;
    proof.full_resolution
        && proof.key == key
        && meta.project_frames == [key.frame.0]
        && meta.normalized_roi == key.roi.to_core()
        && meta.matte_region.is_none()
}

impl KinewrightApp {
    pub(super) fn scopes_paused(&self) -> bool {
        !self.playing
            && !self.resume_after_scrub
            && self.pending_resume.is_none()
            && !self.qc_mask.is_scrubbing()
            && self.comparison.is_none()
            && self.edit_loop.is_none()
            && self.program_playback_ready()
            && self.focused().studio.mode == Mode::Editor
            && self.focused().studio.selection.is_none()
            && !self.focused().history_pending()
    }

    fn match_target(&self) -> Option<Target> {
        let scopes = &self.color_scopes;
        let reference = scopes.reference()?;
        let session = self.focused();
        let key = scopes.current_context?;
        if session
            .view()
            .color_context
            .management
            .working_reference
            .space
            != WorkingSpace::Sdr709
            || !scopes.source.available()
            || !self.scopes_paused()
            || session.ja1_read_only()
            || session
                .ja1
                .as_ref()
                .is_some_and(crate::ja1_attachment::Ja1Attachment::manual_edits_pending)
            || scopes.is_matte_scoped()
            || !usable(
                reference,
                ScopeRequestKey {
                    frame: reference.key.frame,
                    ..key
                },
            )
            || scopes
                .current
                .as_ref()
                .is_some_and(|proof| !usable(proof, key))
        {
            return None;
        }
        let reference = shot(session.view(), reference.key.frame)?;
        let clip = shot(session.view(), key.frame)?;
        let selected = session.selected_clip;
        if clip == reference
            || selected.is_some_and(|id| id != clip)
            || !session.selection().others.is_empty()
        {
            return None;
        }
        Some(Target {
            timeline: session.open_timeline(),
            reference,
            clip,
            key,
            selected,
            epoch: self.playback.stamp().epoch,
        })
    }

    pub(super) fn scope_match_controls(&mut self, ui: &mut egui::Ui) {
        if !self.color_scopes.has_reference() {
            return;
        }
        if self.color_scopes.source.space == WorkingSpace::Hdr2020 {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(false, egui::Button::new("Match to reference"));
                ui.colored_label(color::TEXT_SECONDARY, "SDR only");
            });
            return;
        }
        let target = self.match_target();
        ui.horizontal_wrapped(|ui| {
            let button = ui
                .push_id(target, |ui| {
                    ui.add_enabled(
                        target.is_some() && !self.color_scopes.is_pending(),
                        egui::Button::new("Match to reference"),
                    )
                })
                .inner;
            if let Some(target) = target {
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!("Clip {} · frame {}", target.clip, target.key.frame),
                );
                if button.clicked() {
                    self.start_match(target, ui.ctx().cumulative_frame_nr());
                    ui.ctx().request_repaint();
                }
            }
        });
    }

    fn start_match(&mut self, target: Target, last_frame: u64) {
        let Some(reference) = self.color_scopes.reference.clone() else {
            return;
        };
        let Some(analysis) = self.focused().media().session else {
            self.status = "Shot media unavailable.".into();
            return;
        };
        let document = Arc::clone(self.focused().view());
        let key = target.key;
        let intent = MatchIntent { target, last_frame };
        self.color_scopes.queue_sample(key, Some(intent), move || {
            // A source can be replaced and restored without an editor revision.
            // Never apply a correction from an earlier, unverified inspection.
            let measure = |key: ScopeRequestKey| {
                let proof = analysis
                    .shot_match_proof(Arc::clone(&document), key.frame)
                    .map_err(WorkerError::from)?;
                scope_measurement_from_proof(proof, key, key.roi, document.resolution, None)
                    .map_err(WorkerError::from)
            };
            let fresh = measure(reference.key)?;
            let candidate = measure(key)?;
            let plan = if !usable(&fresh, reference.key) || !usable(&candidate, key) {
                Err("Full-resolution sample unavailable.".into())
            } else if fresh.evidence != reference.evidence {
                Err("Reference changed. Capture it again.".into())
            } else {
                plan_measured_shot_match(
                    &document,
                    TimelineRevision(key.revision),
                    analysis.as_ref(),
                    (target.reference, &fresh.evidence),
                    (target.clip, &candidate.evidence),
                )
            };
            Ok(Sample::Monitor(Box::new(candidate), Some(plan)))
        });
    }

    pub(super) fn poll_scopes(&mut self, ui: &egui::Ui) {
        let frame = ui.ctx().cumulative_frame_nr();
        if let Some(intent) = self
            .color_scopes
            .pending
            .as_ref()
            .and_then(|p| p.matching.as_ref())
            && (frame > intent.last_frame.saturating_add(1)
                || Some(intent.target) != self.match_target())
        {
            self.color_scopes.invalidate(true);
        }
        let (observation, plan) = self.color_scopes.poll(self.focused().revision);
        if let Some(observation) = observation {
            self.note_observation(observation);
        }
        if let Some(pending) = &mut self.color_scopes.pending {
            if let Some(intent) = &mut pending.matching {
                intent.last_frame = frame;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        } else if let Some((intent, plan)) = plan {
            self.submit_match(intent.target, plan);
        }
    }

    fn submit_match(&mut self, target: Target, plan: MatchPlan) {
        let operations = match plan {
            Err(message) => {
                self.status = message;
                return;
            }
            Ok(ops) if ops.is_empty() => {
                self.status = "No correction proposed".into();
                return;
            }
            Ok(ops) => ops,
        };
        let command = Command::DoBatchIfRevision {
            expected: TimelineRevision(target.key.revision),
            operations,
        };
        if let Err(error) = self
            .focused_mut()
            .send_manual_to(target.timeline, command, None)
        {
            self.note_manual_send_error(
                error,
                IncidentSubject::Clip(target.clip),
                "Core actor stopped while matching the shot",
            );
        } else {
            self.status = format!("Matching clip {}…", target.clip);
        }
    }
}
