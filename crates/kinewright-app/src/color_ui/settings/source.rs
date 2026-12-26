use super::{Numbers, intent_label};
use crate::{color_ui::color_description_summary, theme::color};
use eframe::egui;
use kinewright_core::{
    ColorContext, ColorManagement, ColorPrimaries, ColorTransfer, ColorWhitePoint, HdrMetadataKind,
    HdrMetadataStatus, Insertion, IntentId, IntentParams, MediaAsset, OpError, OutputTarget,
    ResolvedSource, SourceInterpretation, VersionedIntent, WorkingSpace,
};

pub(super) fn switch_space(context: &mut ColorContext, space: WorkingSpace) {
    let management = &mut context.management;
    management.working_reference.space = space;
    context.working.primaries = match space {
        WorkingSpace::Sdr709 => {
            management.outputs.clear();
            management.preview = OutputTarget::default();
            ColorPrimaries::Bt709
        }
        WorkingSpace::Hdr2020 => ColorPrimaries::Bt2020,
    };
    for source in management.sources.values_mut() {
        if let SourceInterpretation::Explicit {
            transfer,
            insertion,
            input_intent,
            ..
        } = source
        {
            *insertion = Insertion::default();
            *input_intent = placement(transfer, space);
        }
    }
}

// Presets for the explicit lock. Core validates the whole tuple against the
// original matrix, depth and range and resolves the effective input intent.
fn placement(transfer: &ColorTransfer, space: WorkingSpace) -> VersionedIntent {
    let id = match (space, transfer) {
        (WorkingSpace::Hdr2020, ColorTransfer::Smpte2084) => IntentId::DisplayToScene,
        (WorkingSpace::Hdr2020, ColorTransfer::AribStdB67) => IntentId::None,
        (WorkingSpace::Hdr2020, _) => IntentId::AppearancePreserving,
        (WorkingSpace::Sdr709, ColorTransfer::Smpte2084 | ColorTransfer::AribStdB67) => {
            IntentId::EetfToTarget
        }
        (WorkingSpace::Sdr709, _) => IntentId::None,
    };
    VersionedIntent::new(id)
}

pub(super) fn lock(management: &mut ColorManagement, asset: &MediaAsset, transfer: ColorTransfer) {
    let reference = management.working_reference;
    let (ref_white_nits, ref_peak_nits, prior) = match management.sources.get(&asset.id) {
        Some(SourceInterpretation::Explicit {
            ref_white_nits,
            ref_peak_nits,
            insertion,
            ..
        }) => (*ref_white_nits, *ref_peak_nits, *insertion),
        _ => (
            reference.reference_white_nits,
            reference.peak_nits,
            Insertion::default(),
        ),
    };
    let primaries = match transfer {
        ColorTransfer::Smpte2084 | ColorTransfer::AribStdB67 => ColorPrimaries::Bt2020,
        ColorTransfer::Srgb if asset.color_description.primaries != ColorPrimaries::Bt709 => {
            ColorPrimaries::Srgb
        }
        _ => ColorPrimaries::Bt709,
    };
    let input_intent = placement(&transfer, reference.space);
    let mut source = SourceInterpretation::Explicit {
        input_intent,
        transfer,
        primaries,
        white: ColorWhitePoint::D65,
        ref_white_nits,
        ref_peak_nits,
        gamma_rule_version: 1,
        insertion: Insertion::default(),
    };
    if input_intent.id == IntentId::AppearancePreserving {
        set_insertion(&mut source, prior);
    }
    management.sources.insert(asset.id, source);
}

pub(super) fn set_insertion(source: &mut SourceInterpretation, choice: Insertion) {
    if let SourceInterpretation::Explicit {
        insertion,
        input_intent,
        ..
    } = source
    {
        *insertion = choice;
        *input_intent = VersionedIntent::new(match choice {
            Insertion::SceneMatching => IntentId::SceneMatching,
            Insertion::AppearancePreserving => IntentId::AppearancePreserving,
        });
    }
}

pub(super) fn source_controls(
    ui: &mut egui::Ui,
    management: &mut ColorManagement,
    asset: &MediaAsset,
    numbers: &mut Numbers,
) -> Result<(), OpError> {
    ui.strong("Source color");
    let active = match management.sources.get(&asset.id) {
        Some(SourceInterpretation::Explicit { transfer, .. }) => Some(transfer.clone()),
        _ => None,
    };
    ui.horizontal_wrapped(|ui| {
        if ui.selectable_label(active.is_none(), "Auto").clicked() && active.is_some() {
            management.sources.remove(&asset.id);
            *numbers = Numbers::default();
        }
        for (transfer, label) in [
            (ColorTransfer::Bt709, "Rec.709"),
            (ColorTransfer::Bt1886, "BT.1886"),
            (ColorTransfer::Srgb, "sRGB"),
            (ColorTransfer::Smpte2084, "PQ"),
            (ColorTransfer::AribStdB67, "HLG"),
        ] {
            let selected = active.as_ref() == Some(&transfer);
            if ui.selectable_label(selected, label).clicked() && !selected {
                lock(management, asset, transfer);
            }
        }
    });
    if let Some(source) = management.sources.get_mut(&asset.id) {
        lock_controls(ui, source, numbers);
    }
    let resolved = management.resolve_source(asset);
    if let Ok(source) = &resolved {
        ui.label(effective_summary(source));
        if source.reference_mismatch {
            ui.colored_label(
                color::STATUS_WARNING,
                "Locked reference differs from project",
            );
        }
    }
    raw_status(ui, asset);
    // Unlocking must remain possible even when Auto cannot classify the probe.
    if matches!(
        management.sources.get(&asset.id),
        Some(SourceInterpretation::Explicit { .. })
    ) {
        resolved.map(|_| ())
    } else {
        if let Err(error) = resolved {
            ui.colored_label(color::STATUS_WARNING, error.to_string());
        }
        Ok(())
    }
}

fn raw_status(ui: &mut egui::Ui, asset: &MediaAsset) {
    ui.separator();
    ui.weak(format!(
        "Raw · {}",
        color_description_summary(
            asset
                .assumed_from
                .as_ref()
                .unwrap_or(&asset.color_description)
        )
    ));
    if !asset.hdr_source_metadata.is_empty()
        || asset.color_description.primaries == ColorPrimaries::Bt2020
    {
        for (kind, label) in [
            (HdrMetadataKind::MasteringDisplay, "Mastering"),
            (HdrMetadataKind::ContentLight, "Content light"),
        ] {
            let report = asset.hdr_metadata_report(kind);
            let status = match report.status {
                HdrMetadataStatus::Missing => "missing",
                HdrMetadataStatus::Valid => "valid",
                HdrMetadataStatus::Partial => "partial",
                HdrMetadataStatus::Malformed => "malformed",
            };
            let conflicts = if report.conflicts.is_empty() {
                ""
            } else {
                " · conflict"
            };
            ui.weak(format!("{label} · {status}{conflicts}"));
        }
    }
}

fn lock_controls(ui: &mut egui::Ui, source: &mut SourceInterpretation, numbers: &mut Numbers) {
    let SourceInterpretation::Explicit {
        ref_white_nits,
        ref_peak_nits,
        input_intent,
        insertion,
        ..
    } = source
    else {
        return;
    };
    numbers.reference(ui, ref_white_nits, ref_peak_nits);
    if let IntentParams::Eetf {
        source_ceiling_nits,
    } = &mut input_intent.params
    {
        numbers.optional(ui, "EETF ceiling", source_ceiling_nits, *ref_peak_nits);
    }
    if matches!(
        input_intent.id,
        IntentId::AppearancePreserving | IntentId::SceneMatching
    ) {
        let mut choice = *insertion;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut choice,
                Insertion::AppearancePreserving,
                "Preserve appearance",
            );
            ui.selectable_value(&mut choice, Insertion::SceneMatching, "Match scene");
        });
        if choice != *insertion {
            set_insertion(source, choice);
        }
    }
}

pub(in crate::color_ui) fn effective_summary(source: &ResolvedSource) -> String {
    let mode = if source.locked { "Locked" } else { "Auto" };
    let assumption = if source.profile_assumption.is_some() {
        " · D65 assumed"
    } else {
        ""
    };
    let profile = match source.description.transfer {
        ColorTransfer::Smpte2084 => "PQ Rec.2020",
        ColorTransfer::AribStdB67 => "HLG Rec.2020",
        ColorTransfer::Bt1886 => "BT.1886",
        ColorTransfer::Srgb => "sRGB",
        _ => "Rec.709",
    };
    format!(
        "{mode} · {profile} · {} · {} / {} nits{assumption}",
        intent_label(source.input_intent.id),
        source.reference.reference_white_nits,
        source.reference.peak_nits
    )
}
