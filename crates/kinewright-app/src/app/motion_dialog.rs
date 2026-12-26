use std::{path::Path, sync::Arc};

use eframe::egui;
use kinewright_agent::{
    MOTION_PRESETS, MotionOptions, MotionPlanArgs, MotionPlanError, MotionPreset,
    TITLE_MOTION_PRESETS, plan_motion_with_options,
};
use kinewright_core::{
    Analysis, Clip, ClipContent, Document, EffectId, Operation, TimeCode, TimelineRevision,
};

mod follow;
pub(super) use follow::WorkerPermit;

use super::{
    MotionPlanDialog,
    motion_library::{self, SavedMove, Timing, has_animation},
    motion_plan_refresh_cached, operation_status, operation_variant_name,
};
use crate::{
    inspector_ui::{effect_display_name, is_motion_effect, motion_gui_senders},
    theme::{self, color},
};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Page {
    #[default]
    Behaviours,
    Saved,
    Save,
    Track,
}

#[derive(Default)]
pub(super) struct Controls {
    page: Page,
    range: Option<[i64; 2]>,
    strength: Option<u16>,
    seed: Option<u32>,
    names: Vec<String>,
    selected: String,
    saved: Option<SavedMove>,
    confirm_delete: bool,
    name: String,
    card: Option<EffectId>,
    timing: Timing,
    error: Option<String>,
    follow: follow::Controls,
}

#[derive(Default)]
pub(super) enum Action {
    #[default]
    Stay,
    Cancel,
    Saved(String),
    Apply,
    Detach,
}

impl MotionPlanDialog {
    pub(super) fn plan(
        &self,
        document: &Document,
        revision: TimelineRevision,
    ) -> Result<Vec<Operation>, String> {
        if self.controls.page == Page::Track {
            return Err("Track the subject before applying motion.".into());
        }
        if self.controls.page == Page::Saved {
            return self
                .controls
                .saved
                .as_ref()
                .ok_or("Choose a saved preset.")?
                .plan(document, self.clip, self.replace);
        }
        let args = MotionPlanArgs {
            expected_revision: revision,
            clip_id: self.clip,
            preset: self.preset,
            replace: self.replace,
        };
        let plan = plan_motion_with_options(document, revision, &args, self.options());
        plan.map(|p| p.operations).map_err(|error| match error {
            MotionPlanError::ExistingCurves { params, .. } => {
                let names = params.split(", ").map(display_label).collect::<Vec<_>>().join(", ");
                format!("Already animated on this clip ({names}). Choose Replace to overwrite these keys.")
            }
            _ => error.to_string(),
        })
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        revision: TimelineRevision,
        root: &Path,
        analysis: &Arc<dyn Analysis>,
    ) -> Action {
        let Some(clip) = document.clip(self.clip) else {
            return Action::Cancel;
        };
        let Ok(TimeCode(frames)) = document.clip_duration(clip) else {
            return Action::Cancel;
        };
        let width = if self.controls.page == Page::Track {
            600.0
        } else {
            448.0
        };
        ui.set_width(ui.ctx().content_rect().width().min(width) - 32.0);
        ui.horizontal(|ui| {
            for (page, label) in [
                (Page::Behaviours, "Behaviours"),
                (Page::Saved, "My presets"),
                (Page::Save, "Save preset"),
                (Page::Track, "Track"),
            ] {
                if ui
                    .selectable_value(&mut self.controls.page, page, label)
                    .changed()
                {
                    self.replace = false;
                    self.cached = None;
                    self.controls.error = None;
                    self.controls.confirm_delete = false;
                    self.controls.follow = follow::Controls::default();
                    if page == Page::Saved {
                        self.controls.refresh(root);
                    }
                }
            }
        });
        ui.separator();
        ui.label(theme::caps_label(
            &format!("Clip {}   ·   {frames} frames", self.clip),
            color::TEXT_MUTED,
        ));
        let previous_preset = self.preset;
        let changed = match self.controls.page {
            Page::Behaviours => self.behaviours(ui, clip, frames),
            Page::Saved => self.controls.choose(ui, root),
            Page::Save => return self.controls.save_panel(ui, root, clip, frames),
            Page::Track => {
                return self
                    .controls
                    .follow
                    .show(ui, document, revision, analysis, self.clip);
            }
        };
        if changed {
            self.cached = None;
            if self.controls.page == Page::Saved || self.preset != previous_preset {
                self.replace = false;
            }
        }
        let mut action = Action::Stay;
        let mut ready = false;
        if self.controls.page != Page::Saved || self.controls.saved.is_some() {
            let complete = self.controls.page == Page::Saved
                && self.controls.saved.as_ref().is_some_and(|m| !m.curves_only);
            ui.checkbox(
                &mut self.replace,
                if complete {
                    "Replace the entire matching effect"
                } else {
                    "Replace existing curves on affected channels"
                },
            );
            motion_plan_refresh_cached(self, document, revision);
            match &self.cached.as_ref().expect("refreshed").preview {
                Ok(operations) => {
                    ready = true;
                    preview(ui, operations);
                }
                Err(error) => {
                    ui.colored_label(color::STATUS_DANGER, error);
                }
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            let apply = ui.add_enabled(ready, egui::Button::new("Apply"));
            crate::mixer_ui::record_strip_rect("motion_plan_apply", apply.rect);
            if apply.clicked() {
                action = Action::Apply;
            }
            if ui.button("Cancel").clicked() {
                action = Action::Cancel;
            }
        });
        action
    }

    pub(super) fn take_apply(
        &mut self,
        revision: TimelineRevision,
    ) -> Option<(TimelineRevision, Vec<Operation>)> {
        if self.controls.page == Page::Track {
            return self.controls.follow.take_apply(revision);
        }
        let cached = self.cached.take()?;
        if cached.revision != revision {
            return None;
        }
        Some((cached.revision, cached.preview.ok()?))
    }

    fn options(&self) -> MotionOptions {
        MotionOptions {
            range: self
                .controls
                .range
                .map(|[first, last]| [TimeCode(first), TimeCode(last.saturating_add(1))]),
            strength_percent: self.controls.strength,
            wiggle_seed: self.controls.seed,
        }
    }

    fn behaviours(&mut self, ui: &mut egui::Ui, clip: &Clip, frames: i64) -> bool {
        let prior = (self.preset, self.options());
        ui.horizontal_wrapped(|ui| {
            for (preset, name) in moves_for(clip) {
                if ui
                    .selectable_value(&mut self.preset, preset, display_label(name))
                    .changed()
                {
                    self.controls.range = None;
                    self.controls.strength = None;
                    self.controls.seed = None;
                }
            }
        });
        if self.preset.adjustable() {
            ui.horizontal(|ui| {
                ui.label("Strength");
                let mut amount = self.controls.strength.unwrap_or(100);
                if ui
                    .add(egui::Slider::new(&mut amount, 1..=200).suffix("%"))
                    .changed()
                {
                    self.controls.strength = (amount != 100).then_some(amount);
                }
                if self.preset == MotionPreset::Wiggle {
                    ui.label("Seed");
                    let mut seed = self.controls.seed.unwrap_or(0);
                    if ui.add(egui::DragValue::new(&mut seed)).changed() {
                        self.controls.seed = (seed != 0).then_some(seed);
                    }
                }
            });
        }
        if self.preset != MotionPreset::Pip && frames >= 2 {
            let mut custom = self.controls.range.is_some();
            if ui
                .checkbox(&mut custom, "Set first and last frame")
                .changed()
            {
                let current = self
                    .cached
                    .as_ref()
                    .filter(|c| c.preset == self.preset)
                    .and_then(|c| c.preview.as_ref().ok())
                    .and_then(|ops| {
                        ops.iter().find_map(|op| {
                            let (Operation::SetEffectKeyframes { curve, .. }
                            | Operation::SetTitleRevealCurve {
                                curve: Some(curve), ..
                            }) = op
                            else {
                                return None;
                            };
                            Some([curve.keyframes.first()?.at.0, curve.keyframes.last()?.at.0])
                        })
                    });
                self.controls.range = custom.then_some(current.unwrap_or([0, frames - 1]));
            }
            if let Some([first, last]) = &mut self.controls.range {
                ui.horizontal(|ui| {
                    ui.label("First");
                    ui.add(egui::DragValue::new(first).range(0..=frames - 2));
                    ui.label("Last");
                    ui.add(egui::DragValue::new(last).range(*first + 1..=frames - 1));
                    ui.weak("Clip starts at 0");
                });
            }
        }
        prior != (self.preset, self.options())
    }
}

/// The moves the dialog offers for a clip.
fn moves_for(clip: &Clip) -> impl Iterator<Item = (MotionPreset, &'static str)> + use<> {
    let title = matches!(clip.content, ClipContent::Title(_)).then_some(TITLE_MOTION_PRESETS);
    MOTION_PRESETS
        .into_iter()
        .chain(title.into_iter().flatten())
}

fn display_label(name: &str) -> String {
    match name {
        "ken_burns" => "Ken Burns".into(),
        "pip" => "Picture in picture".into(),
        "scale_fine_hundredths" => "Scale".into(),
        "rotation_centidegrees" => "Rotation".into(),
        "x_basis_points" => "Position X".into(),
        "y_basis_points" => "Position Y".into(),
        "percent" => "Opacity".into(),
        "words_revealed" => "Words shown".into(),
        _ => {
            let mut label = name.replace('_', " ");
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            label
        }
    }
}

fn preview(ui: &mut egui::Ui, operations: &[Operation]) {
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("motion-channels")
        .max_height(98.0)
        .show(ui, |ui| {
            let mut channel = |name: &str, curve: &kinewright_core::AutomationCurve| {
                if let (Some(first), Some(last)) = (curve.keyframes.first(), curve.keyframes.last())
                {
                    ui.colored_label(
                        color::ACCENT,
                        format!(
                            "{}  ·  {} keys  ·  frames {}–{}",
                            display_label(name),
                            curve.keyframes.len(),
                            first.at.0,
                            last.at.0
                        ),
                    );
                }
            };
            for op in operations {
                match op {
                    Operation::SetEffectKeyframes { name, curve, .. } => channel(name, curve),
                    Operation::SetTitleRevealCurve {
                        curve: Some(curve), ..
                    } => channel("words_revealed", curve),
                    Operation::AddEffect { effect, .. }
                    | Operation::InsertEffect { effect, .. } => {
                        if let Some(curve) = &effect.enabled_curve {
                            channel("Enabled", curve);
                        }
                        for (name, curve) in &effect.keyframes {
                            channel(name, curve);
                        }
                    }
                    _ => {}
                }
            }
        });
    ui.collapsing(format!("Review changes ({})", operations.len()), |ui| {
        egui::ScrollArea::vertical()
            .max_height(136.0)
            .show(ui, |ui| {
                for op in operations {
                    ui.label(operation_status(op));
                    if let Some(senders) = motion_gui_senders(&operation_variant_name(op)) {
                        ui.weak(senders.join(" · "));
                    }
                }
            });
    });
}

impl Controls {
    fn refresh(&mut self, root: &Path) {
        self.saved = None;
        self.selected.clear();
        match motion_library::names(root) {
            Ok(names) => self.names = names,
            Err(error) => {
                self.names.clear();
                self.error = Some(error);
            }
        }
    }

    fn choose(&mut self, ui: &mut egui::Ui, root: &Path) -> bool {
        let previous = self.selected.clone();
        if self.names.is_empty() {
            ui.label("Save animation or a motion effect to reuse it in any project.");
        } else {
            egui::ComboBox::from_id_salt("choose_saved_motion")
                .selected_text(if self.selected.is_empty() {
                    "Choose preset…"
                } else {
                    &self.selected
                })
                .show_ui(ui, |ui| {
                    for name in &self.names {
                        ui.selectable_value(&mut self.selected, name.clone(), name);
                    }
                });
        }
        if self.selected != previous {
            self.error = None;
            self.confirm_delete = false;
            self.saved = match motion_library::load(root, &self.selected) {
                Ok(saved) => Some(saved),
                Err(error) => {
                    self.error = Some(error);
                    None
                }
            };
        }
        if let Some(saved) = &self.saved {
            let names = saved
                .effects
                .iter()
                .map(|e| effect_display_name(&e.name))
                .collect::<Vec<_>>()
                .join(", ");
            ui.label(format!("{names}  ·  {} source frames", saved.frames));
            if saved.effects.iter().any(has_animation) {
                ui.weak(format!(
                    "Auto-fit on trim  ·  entrance {}f  ·  exit {}f",
                    saved.timing.intro, saved.timing.outro
                ));
            }
        }
        if !self.selected.is_empty() {
            ui.horizontal(|ui| {
                if self.confirm_delete {
                    if ui.button("Delete this preset").clicked() {
                        match motion_library::delete(root, &self.selected) {
                            Ok(()) => {
                                self.error = None;
                                self.refresh(root);
                            }
                            Err(error) => self.error = Some(error),
                        }
                        self.confirm_delete = false;
                    }
                    if ui.button("Keep").clicked() {
                        self.confirm_delete = false;
                    }
                } else if ui.small_button("Delete…").clicked() {
                    self.confirm_delete = true;
                }
            });
        }
        self.show_error(ui);
        previous != self.selected
    }

    fn show_error(&self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.colored_label(color::STATUS_DANGER, error);
        }
    }

    fn timing_controls(&mut self, ui: &mut egui::Ui, frames: i64) {
        ui.label("Keep these frames at each end. The middle fits the clip when you apply the preset and when you trim it.");
        let max = (frames - 2).max(0);
        ui.horizontal(|ui| {
            ui.label("Entrance");
            ui.add(
                egui::DragValue::new(&mut self.timing.intro)
                    .range(0..=max)
                    .suffix(" f"),
            );
            ui.label("Exit");
            ui.add(
                egui::DragValue::new(&mut self.timing.outro)
                    .range(0..=max - self.timing.intro)
                    .suffix(" f"),
            );
        });
    }

    fn save_panel(&mut self, ui: &mut egui::Ui, root: &Path, clip: &Clip, frames: i64) -> Action {
        ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Preset name"));
        ui.selectable_value(&mut self.card, None, "Animated channels only");
        let effects = clip.effects.iter().filter(|e| is_motion_effect(&e.name));
        ui.horizontal_wrapped(|ui| {
            for effect in effects.clone() {
                ui.selectable_value(
                    &mut self.card,
                    Some(effect.id),
                    format!("Full {} #{}", effect_display_name(&effect.name), effect.id),
                );
            }
        });
        let timing = if effects
            .filter(|e| self.card.is_none_or(|id| id == e.id))
            .any(has_animation)
        {
            self.timing_controls(ui, frames);
            self.timing
        } else {
            Timing::default()
        };
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            let name = self.name.trim();
            if ui
                .add_enabled(!name.is_empty(), egui::Button::new("Save preset"))
                .clicked()
            {
                let result = SavedMove::capture(clip, frames, self.card, timing)
                    .and_then(|preset| motion_library::save(root, name, &preset));
                match result {
                    Ok(()) => action = Action::Saved(name.into()),
                    Err(error) => self.error = Some(error),
                }
            }
            if ui.button("Cancel").clicked() {
                action = Action::Cancel;
            }
        });
        self.show_error(ui);
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{ClipId, CompositeId, Title, Track, TrackId, TrackKind, apply_batch};

    #[test]
    fn only_a_title_offers_typewriter_and_it_plans_word_keys() {
        let mut document = Document::default();
        apply_batch(
            &mut document,
            &[
                Operation::AddTrack {
                    track: Track {
                        id: TrackId(1),
                        kind: TrackKind::Video,
                        name: None,
                        sync_lock: true,
                        clips: Vec::new(),
                    },
                },
                Operation::AddTitle {
                    track: TrackId(1),
                    at: TimeCode::ZERO,
                    duration: TimeCode(60),
                    title: Title {
                        text: "One two".into(),
                        ..Title::default()
                    },
                },
            ],
        )
        .unwrap();
        let title = document.tracks[0].clips[0].clone();
        let offers =
            |clip: &Clip| moves_for(clip).any(|(move_, _)| move_ == MotionPreset::Typewriter);
        assert!(offers(&title));
        assert!(!offers(&Clip {
            content: ClipContent::Adjustment,
            ..title.clone()
        }));

        let mut dialog = MotionPlanDialog::open(title.id, 1, CompositeId(0));
        dialog.preset = MotionPreset::Typewriter;
        dialog.controls.range = Some([5, 14]);
        let operations = dialog.plan(&document, TimelineRevision(3)).unwrap();
        let [
            Operation::SetTitleRevealCurve {
                curve: Some(curve), ..
            },
        ] = operations.as_slice()
        else {
            panic!("one word reveal, got {operations:?}");
        };
        let keys: Vec<_> = curve.keyframes.iter().map(|k| (k.at.0, k.value)).collect();
        assert_eq!(keys, [(5, 0), (14, 2)]);
        assert_eq!(
            operation_status(&operations[0]),
            format!("Set 2 word reveal keyframes on title clip {}", title.id)
        );
        apply_batch(&mut document, &operations).unwrap();
        let refused = dialog.plan(&document, TimelineRevision(3)).unwrap_err();
        assert!(refused.contains("Words shown"), "{refused}");
    }

    #[test]
    fn tracking_never_uses_a_behaviour_preview() {
        let mut dialog = MotionPlanDialog::open(ClipId(1), 1, CompositeId(0));
        dialog.cached = Some(super::super::CachedMotionPlan {
            revision: TimelineRevision(9),
            preset: dialog.preset,
            replace: false,
            preview: Ok(Vec::new()),
        });
        dialog.controls.page = Page::Track;
        assert!(
            dialog
                .plan(&Document::default(), TimelineRevision(9))
                .is_err()
        );
        assert!(dialog.take_apply(TimelineRevision(9)).is_none());
        dialog.controls.page = Page::Behaviours;
        assert!(dialog.take_apply(TimelineRevision(10)).is_none());
    }
}
