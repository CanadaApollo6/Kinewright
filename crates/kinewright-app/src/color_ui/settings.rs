use std::collections::HashMap;

use eframe::egui;
use kinewright_core::{
    ColorContext, ColorManagement, Command, DeliveryLane, IncidentSubject, IntentId, IntentParams,
    MAIN_TIMELINE, MediaAsset, Operation, OutputTarget, SourceInterpretation, TimelineRevision,
    VersionedIntent, WorkingSpace,
};

use crate::{
    app::KinewrightApp,
    theme::{self, color},
};

mod source;
pub(super) use source::effective_summary;
use source::{source_controls, switch_space};

#[cfg(test)]
mod tests;

impl KinewrightApp {
    pub(crate) fn color_settings(&mut self, ui: &mut egui::Ui, asset: Option<&MediaAsset>) {
        let project = self.focused();
        let Some(command) = settings_button(
            ui,
            project.id,
            project.revision,
            &project.document.color_context,
            asset,
            project.ja1_read_only(),
        ) else {
            return;
        };
        if self.refuse_ja1_manual_edit() {
            return;
        }
        if let Err(error) = self
            .focused_mut()
            .send_manual_to(MAIN_TIMELINE, command, None)
        {
            self.note_manual_send_error(
                error,
                IncidentSubject::Project,
                "Core actor stopped while changing color settings",
            );
        }
    }
}

#[derive(Clone, Default)]
struct Draft {
    context: ColorContext,
    numbers: Numbers,
}

fn settings_button(
    ui: &mut egui::Ui,
    session: u64,
    revision: TimelineRevision,
    current: &ColorContext,
    asset: Option<&MediaAsset>,
    blocked: bool,
) -> Option<Command> {
    let label = if asset.is_some() {
        "Interpret footage"
    } else {
        match current.management.working_reference.space {
            WorkingSpace::Sdr709 => "Project color · SDR",
            WorkingSpace::Hdr2020 => "Project color · HDR",
        }
    };
    // A new revision, asset or project closes the old popup, including its text edits.
    let id = ui.make_persistent_id(("color-settings", session, revision.0, asset.map(|a| a.id.0)));
    let button = ui.push_id(id, |ui| ui.button(label)).inner;
    let width = (ui.ctx().content_rect().width() - 36.0).clamp(160.0, 312.0);
    egui::Popup::from_toggle_button_response(&button)
        .id(id)
        .width(width)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(width);
            let storage = egui::Id::new("open-color-draft");
            let mut draft = ui
                .data_mut(|data| data.remove_temp::<Draft>(storage))
                .filter(|_| !button.clicked())
                .unwrap_or_else(|| Draft {
                    context: current.clone(),
                    ..Draft::default()
                });
            // Allow the HDR form to outgrow the popup's remembered SDR height.
            let height = (ui.ctx().content_rect().height() - 132.0).clamp(96.0, 560.0);
            let error = egui::ScrollArea::vertical()
                .min_scrolled_height(height)
                .max_height(height)
                .show(ui, |ui| {
                    ui.add_enabled_ui(!blocked, |ui| draft.controls(ui, current, asset))
                        .inner
                })
                .inner;
            if let Some(message) = &error {
                ui.colored_label(color::STATUS_DANGER, message);
            }
            ui.separator();
            let ready = !blocked && error.is_none() && draft.context != *current;
            let apply = ui
                .horizontal(|ui| {
                    let apply = ui.add_enabled(ready, egui::Button::new("Apply")).clicked();
                    if ui.button("Cancel").clicked() || apply {
                        ui.close();
                    }
                    apply
                })
                .inner;
            if apply {
                Some(Command::DoIfRevision {
                    expected: revision,
                    operation: Operation::SetColorContext {
                        color_context: draft.context,
                    },
                    token: None,
                })
            } else {
                ui.data_mut(|data| data.insert_temp(storage, draft));
                None
            }
        })
        .and_then(|result| result.inner)
}

impl Draft {
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        current: &ColorContext,
        asset: Option<&MediaAsset>,
    ) -> Option<String> {
        self.numbers.invalid = false;
        let result = if let Some(asset) = asset {
            source_controls(ui, &mut self.context.management, asset, &mut self.numbers)
        } else {
            project_controls(ui, self, current);
            self.context.validate_management()
        };
        if self.numbers.invalid {
            return Some("Enter whole nits".into());
        }
        result.err().map(|error| error.to_string())
    }
}

/// Keep incomplete and out-of-range text visible until corrected. Only Core decides
/// which integer settings are legal, including interdependent peaks and ceilings.
#[derive(Clone, Default)]
struct Numbers {
    text: HashMap<egui::Id, String>,
    invalid: bool,
}

impl Numbers {
    fn field(&mut self, ui: &mut egui::Ui, label: &str, value: &mut u32) {
        let id = ui.make_persistent_id(label);
        let mut text = self.text.remove(&id).unwrap_or_else(|| value.to_string());
        ui.scope(|ui| {
            theme::apply_input_visuals(ui);
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .id(id)
                    .desired_width(54.0),
            )
        })
        .inner
        .labelled_by(ui.label("nits").id);
        if let Ok(parsed) = text.parse() {
            *value = parsed;
        } else {
            self.text.insert(id, text);
            self.invalid = true;
        }
    }

    fn reference(&mut self, ui: &mut egui::Ui, white: &mut u32, peak: &mut u32) {
        for (label, value) in [("Reference white", white), ("Peak", peak)] {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                self.field(ui, label, value);
            });
        }
    }

    fn optional(&mut self, ui: &mut egui::Ui, label: &str, value: &mut Option<u32>, default: u32) {
        ui.horizontal_wrapped(|ui| {
            ui.label(label);
            let mut auto = value.is_none();
            if ui.checkbox(&mut auto, "Auto").changed() {
                *value = (!auto).then_some(default);
                self.text.remove(&ui.make_persistent_id(label));
            }
            if let Some(value) = value {
                self.field(ui, label, value);
            } else {
                ui.weak(format!("{default} nits"));
            }
        });
    }
}

fn project_controls(ui: &mut egui::Ui, draft: &mut Draft, current: &ColorContext) {
    let context = &mut draft.context;
    let mut space = context.management.working_reference.space;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut space, WorkingSpace::Sdr709, "SDR Rec.709");
        ui.selectable_value(&mut space, WorkingSpace::Hdr2020, "HDR Rec.2020");
    });
    if space != context.management.working_reference.space {
        switch_space(context, space);
        if space == current.management.working_reference.space {
            context.management.preview = current.management.preview;
            context
                .management
                .sources
                .clone_from(&current.management.sources);
            context
                .management
                .outputs
                .clone_from(&current.management.outputs);
        }
    }
    let management = &mut context.management;
    let reference = &mut management.working_reference;
    draft.numbers.reference(
        ui,
        &mut reference.reference_white_nits,
        &mut reference.peak_nits,
    );
    if space != current.management.working_reference.space {
        let locks = management
            .sources
            .values()
            .filter(|source| matches!(source, SourceInterpretation::Explicit { .. }))
            .count();
        if locks != 0 {
            ui.weak(format!("Updated input intents · {locks}"));
        }
    }
    if space == WorkingSpace::Sdr709 {
        if !current.management.outputs.is_empty()
            || (current.management.working_reference.space == WorkingSpace::Hdr2020
                && current.management.preview != OutputTarget::default())
        {
            ui.colored_label(color::STATUS_WARNING, "Reset HDR targets");
        }
        if management.preview != OutputTarget::default() && ui.button("Reset HDR preview").clicked()
        {
            management.preview = OutputTarget::default();
        }
        return;
    }
    for lane in [
        DeliveryLane::PreviewSdr,
        DeliveryLane::SdrFromHdr,
        DeliveryLane::YoutubeHlg,
    ] {
        ui.separator();
        ui.push_id(lane as u8, |ui| {
            target_controls(ui, management, lane, &mut draft.numbers);
        });
    }
}

fn target_controls(
    ui: &mut egui::Ui,
    management: &mut ColorManagement,
    lane: DeliveryLane,
    numbers: &mut Numbers,
) {
    let preview = lane == DeliveryLane::PreviewSdr;
    let mut target = if preview {
        management.preview
    } else {
        management
            .outputs
            .get(&lane)
            .copied()
            .unwrap_or_else(|| OutputTarget::new(lane))
    };
    let before = target;
    let reference = management.working_reference;
    ui.strong(match lane {
        DeliveryLane::PreviewSdr => "SDR preview",
        DeliveryLane::SdrFromHdr => "SDR delivery",
        DeliveryLane::YoutubeHlg => "YouTube HLG",
    });
    let defaults = ColorManagement {
        working_reference: reference,
        ..Default::default()
    };
    if let Ok(resolved) = defaults.resolve_output(lane)
        && let Some(peak) = resolved.target_peak_nits
    {
        numbers.optional(ui, "Target peak", &mut target.target_peak_nits, peak);
    }
    if preview {
        for (label, intent, normal) in [
            ("Tone", &mut target.tone_intent, IntentId::EetfToTarget),
            ("Gamut", &mut target.gamut_intent, IntentId::GamutCompress),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                for id in [normal, IntentId::HardClipInspect] {
                    if ui
                        .selectable_label(intent.id == id, intent_label(id))
                        .clicked()
                        && intent.id != id
                    {
                        *intent = VersionedIntent::new(id);
                    }
                }
            });
        }
    } else {
        ui.weak(format!(
            "{} · {} gamut",
            intent_label(target.tone_intent.id),
            intent_label(target.gamut_intent.id)
        ));
    }
    if let IntentParams::Eetf {
        source_ceiling_nits,
    } = &mut target.tone_intent.params
    {
        numbers.optional(ui, "EETF ceiling", source_ceiling_nits, reference.peak_nits);
    }
    if before != target {
        if preview {
            management.preview = target;
        } else if target == OutputTarget::new(lane) {
            management.outputs.remove(&lane);
        } else {
            management.outputs.insert(lane, target);
        }
    }
    if let Ok(resolved) = management.resolve_output(lane)
        && let Some(peak) = resolved.target_peak_nits
        && let IntentParams::Eetf {
            source_ceiling_nits: Some(ceiling),
        } = resolved.tone_intent.params
        && let Ok(white) = kinewright_core::reference::eetf_to_target(
            reference.reference_white_nits.into(),
            ceiling.into(),
            peak.into(),
        )
    {
        ui.weak(format!("White → {:.1} nits", white.value));
    }
}

pub(super) fn target_summary(management: &ColorManagement, lane: DeliveryLane) -> String {
    match management.resolve_output(lane) {
        Ok(target) => format!(
            "{} nits · {} · {} gamut",
            target
                .target_peak_nits
                .expect("Core resolves the target peak"),
            intent_label(target.tone_intent.id),
            intent_label(target.gamut_intent.id)
        ),
        Err(error) => error.to_string(),
    }
}

fn intent_label(id: IntentId) -> &'static str {
    match id {
        IntentId::None => "Native",
        IntentId::AppearancePreserving => "Preserve appearance",
        IntentId::SceneMatching => "Match scene",
        IntentId::DisplayToScene => "Display to scene",
        IntentId::EetfToTarget => "EETF",
        IntentId::GamutCompress => "Compress",
        IntentId::HlgOutput => "HLG",
        IntentId::HardClipInspect => "Hard clip",
    }
}
