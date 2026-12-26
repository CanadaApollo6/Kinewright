use super::super::review_c2_inspector::{drag_frames, route, texts, undo};
use super::*;
use kinewright_core::{ColorContext, WorkingSpace};
use kinewright_project::operation_actor::Core;

fn hdr(name: &str) -> Document {
    let mut document = matte_document(name);
    document.color_context = ColorContext::hdr_rec2020();
    document
}

fn inspector(document: &Document, width: f32) -> egui::Context {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let clip = &document.tracks[0].clips[0];
    let id = matte_section_id(clip.id, clip.effects[0].id);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(&ctx, id, true);
    state.set_open(true);
    state.store(&ctx);
    for _ in 0..2 {
        let (_, edits) = frame(&ctx, document, width, vec![]);
        assert!(edits.operations().is_empty(), "{edits:?}");
    }
    ctx
}

fn frame(
    ctx: &egui::Context,
    document: &Document,
    width: f32,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, InspectorEdits) {
    let clip = &document.tracks[0].clips[0];
    let kind = ColorNodeKind::from_effect_name(&clip.effects[0].name).unwrap();
    let mut edits = InspectorEdits::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 2800.0),
        )),
        events,
        ..Default::default()
    };
    let output = ctx.run_ui(input, |ui| {
        let looks = LookInspectorContext {
            at: TimeCode::ZERO,
            document,
            availability: &BTreeMap::new(),
            qc_clipping: &crate::color_qc_ui::ColorQcNodeClipping::default(),
            store_unavailable: None,
        };
        color_stage_section(ui, clip, kind.stage(), &looks, &mut edits);
    });
    (output, edits)
}

fn labels(document: &Document) -> String {
    let ctx = inspector(document, 360.0);
    theme::painted_text(&frame(&ctx, document, 360.0, vec![]).0).join("\n")
}

#[test]
fn hdr_luma_uses_reference_nits_and_selector_softness() {
    let text = labels(&hdr("primary_correction"));
    for label in [
        "Luma · neutral reference",
        "Low (nits)",
        "High (nits)",
        "Softness (selector bp)",
    ] {
        assert!(text.contains(label), "missing {label} in {text}");
    }
    assert!(!text.contains("Luma low (bp)"));
}

#[test]
fn skin_preset_is_offered_only_on_sdr() {
    let text = labels(&matte_document("primary_correction"));
    assert!(text.contains("Skin (SDR)"), "{text}");
    assert!(text.contains("Luma low (bp)"));
    assert!(!labels(&hdr("primary_correction")).contains("Skin (SDR)"));
}

#[test]
fn hdr_grades_name_their_domain_and_highlight_behavior() {
    for (name, expected) in [
        ("primary_correction", "Linear Rec.2020"),
        ("color_curves", "grade709 · endpoint extrapolation"),
        ("color_wheels", "grade709 · unbounded signed CDL"),
    ] {
        let mut doc = hdr(name);
        doc.color_context
            .management
            .working_reference
            .reference_white_nits = 250;
        let text = labels(&doc);
        if name == "primary_correction" {
            assert!(
                text.contains("Tone weights hold above reference white (250 nits)"),
                "{text}"
            );
        }
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("Managed SDR"));
    }
}

#[test]
fn hdr_lut_card_distinguishes_wrap_and_placement() {
    let mut doc = hdr("creative_look");
    let text = labels(&doc);
    assert!(text.contains("SDR Rec.709 · display709"), "{text}");
    assert!(text.contains("2020 → 709 → 2020"), "{text}");
    doc.lut_assets[0].source = LutAssetSource::Imported {
        source_path: "native.cube".into(),
    };
    doc.lut_assets[0].authored_space = WorkingSpace::Hdr2020;
    doc.validate().unwrap();
    let text = labels(&doc);
    assert!(text.contains("HDR Rec.2020 · display709"), "{text}");
    assert!(!text.contains("2020 → 709 → 2020"));
}

fn control(ctx: &egui::Context, doc: &Document, label: &str, value: bool) -> egui::Pos2 {
    let (output, edits) = frame(ctx, doc, 300.0, vec![]);
    assert!(edits.operations().is_empty());
    let rows = texts(&output);
    let index = rows
        .iter()
        .position(|(s, _)| s == label)
        .unwrap_or_else(|| panic!("{label} missing in {rows:?}"));
    let rect = rows[index + usize::from(value)].1;
    assert!(
        rect.right() <= 300.0,
        "{label} outside the Inspector at {rect:?}"
    );
    rect.center()
}

fn press(doc: &Document, label: &str) -> Vec<InspectorEdits> {
    let ctx = inspector(doc, 300.0);
    let at = control(&ctx, doc, label, false);
    drag_frames(|events, _| frame(&ctx, doc, 300.0, events).1, at, &[])
}

fn type_number(doc: &Document, label: &str, input: &str) -> Vec<InspectorEdits> {
    let ctx = inspector(doc, 300.0);
    let at = control(&ctx, doc, label, true);
    let draw = |events| frame(&ctx, doc, 300.0, events).1;
    let mut edits = drag_frames(|events, _| draw(events), at, &[]);
    assert!(edits.iter().all(|e| e.operations.is_empty()));
    edits.push(draw(vec![egui::Event::Text(input.to_owned())]));
    edits.push(draw(vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]));
    edits.push(draw(vec![]));
    edits
}

#[test]
fn typed_nits_write_selector_codes_under_the_project_reference() {
    for (white, peak, label, input, expected) in [
        (203, 1000, "Low (nits)", "100", 3915),
        (203, 1000, "High (nits)", "203", 5264),
        (203, 1000, "Low (nits)", "1000", 10000),
        (100, 1000, "Low (nits)", "100", 3988),
        (400, 400, "Low (nits)", "100", 5016),
        (250, 4000, "High (nits)", "1000", 6424),
        (400, 10000, "Low (nits)", "203", 3311),
        (100, 400, "Low (nits)", "401", 10000),
        (203, 1000, "High (nits)", "-5", 0),
        (203, 1000, "Softness (selector bp)", "203", 203),
    ] {
        let mut doc = hdr("primary_correction");
        let reference = &mut doc.color_context.management.working_reference;
        reference.reference_white_nits = white;
        reference.peak_nits = peak;
        let edits = type_number(&doc, label, input);
        let name = match label {
            "Low (nits)" => "matte_luma_low_basis_points",
            "High (nits)" => "matte_luma_high_basis_points",
            _ => "matte_luma_softness_basis_points",
        };
        assert_eq!(
            edits
                .iter()
                .flat_map(InspectorEdits::operations)
                .collect::<Vec<_>>(),
            [&effect_param_operation(
                ClipId(10),
                EffectId(1),
                name,
                expected
            )],
            "{white}/{peak} {input}"
        );
        let core = Core::for_test(doc.clone()).unwrap();
        route(&core, edits);
        assert_eq!(undo(&core), doc);
    }
}

#[test]
fn skin_click_and_reset_use_the_explicit_domain_and_undo_as_batches() {
    let doc = matte_document("color_wheels");
    let core = Core::for_test(doc.clone()).unwrap();
    let preset = route(&core, press(&doc, "Skin (SDR)"));
    let matte = stored_matte(&preset);
    assert_eq!(matte.domain_token, 1);
    assert!(matte.is_enabled() && matte.qualifier.is_enabled());
    assert!(!matte.qualifier.hue_leg_disabled());
    let reset = route(&core, press(&preset, "Reset qualifier"));
    assert_eq!(stored_matte(&reset).domain_token, 0);
    assert_eq!(
        stored_matte(&reset).qualifier,
        MatteQualifierParams::NEUTRAL
    );
    assert_eq!(undo(&core), preset);
    assert_eq!(undo(&core), doc);

    let mut generic = hdr("color_wheels");
    apply(
        &mut generic,
        &matte_qualifier_operations(ClipId(10), EffectId(1), &matte.qualifier),
        "matching thresholds",
    );
    apply(
        &mut generic,
        &[effect_param_operation(
            ClipId(10),
            EffectId(1),
            MATTE_ENABLED_PARAMETER,
            1,
        )],
        "generic range",
    );
    assert_eq!(stored_matte(&generic).domain_token, 0);
    assert!(!labels(&generic).contains("Skin (SDR)"));
}

fn hold(value: i64) -> AutomationCurve {
    AutomationCurve {
        keyframes: vec![Keyframe {
            at: TimeCode::ZERO,
            value,
            interpolation: KeyframeInterpolation::Hold,
            tangent_in: 0,
            tangent_out: 0,
        }],
        motion: None,
    }
}

fn step(from: i64, at: i64, to: i64) -> AutomationCurve {
    let mut curve = hold(from);
    curve.keyframes.push(Keyframe {
        at: TimeCode(at),
        value: to,
        ..curve.keyframes[0]
    });
    curve
}

fn redo(core: &Core) -> Document {
    match core.request(kinewright_core::Command::Redo).unwrap() {
        kinewright_core::Event::DocumentChanged { doc, .. } => doc.as_ref().clone(),
        other => panic!("redo failed: {other:?}"),
    }
}

#[test]
fn hdr_skin_blocks_only_an_overlapping_qualifier_or_matte() {
    for (control, label) in [
        ("matte_enabled", "Qualifier (HSL)"),
        ("matte_qualifier_enabled", "Enable matte"),
    ] {
        let mut doc = hdr("primary_correction");
        let effect = &mut doc.tracks[0].clips[0].effects[0];
        effect
            .keyframes
            .insert("matte_domain_token".into(), step(1, 10, 0));
        effect.keyframes.insert(control.into(), step(0, 9, 1));
        doc.validate().unwrap();
        assert!(labels(&doc).contains("Skin preset · SDR only"));
        assert!(press(&doc, label).iter().all(|e| e.operations.is_empty()));

        doc.tracks[0].clips[0].effects[0]
            .keyframes
            .insert(control.into(), step(0, 10, 1));
        let core = Core::for_test(doc.clone()).unwrap();
        let enabled = route(&core, press(&doc, label));
        let effect = &enabled.tracks[0].clips[0].effects[0];
        let after = MatteParams::from_effect(&effect.evaluated_at(TimeCode(10)));
        assert!(after.is_enabled() && after.qualifier.is_enabled());
        assert_eq!(after.domain_token, 0);
        assert_eq!(
            effect.keyframes,
            doc.tracks[0].clips[0].effects[0].keyframes
        );
        assert_eq!(undo(&core), doc);
        assert_eq!(redo(&core), enabled);
        let disabled = route(&core, press(&enabled, label));
        assert_eq!(route(&core, press(&disabled, label)), enabled);
        assert!(!labels(&doc).contains("Skin preset · SDR only"));
    }
}

#[test]
fn typing_nits_preserves_manual_keys_and_dragging_undoes_in_one_step() {
    let mut doc = hdr("color_curves");
    let key = "matte_luma_low_basis_points";
    doc.tracks[0].clips[0].effects[0]
        .keyframes
        .insert(key.into(), hold(6940));
    let core = Core::for_test(doc.clone()).unwrap();
    let changed = route(&core, type_number(&doc, "Low (nits)", "203"));
    let effect = &changed.tracks[0].clips[0].effects[0];
    assert_eq!(stored_matte(&changed).qualifier.luma_low_bp, 5264);
    assert_eq!(effect.integer_parameter_at(key, TimeCode(5)), Some(6940));
    assert_eq!(effect.keyframes[key], hold(6940));
    assert_eq!(undo(&core), doc);

    let ctx = inspector(&doc, 300.0);
    let pos = control(&ctx, &doc, "High (nits)", true);
    let edits = drag_frames(
        |events, _| frame(&ctx, &doc, 300.0, events).1,
        pos,
        &[-15., -30., -45.],
    );
    assert!(edits.iter().filter(|e| e.coalesce_key().is_some()).count() >= 2);
    let changed = route(&core, edits);
    assert!(stored_matte(&changed).qualifier.luma_high_bp < 10000);
    assert_eq!(undo(&core), doc);
}

#[test]
fn imported_luts_identify_placement_and_skip_conversions_when_inactive() {
    for (name, placement) in [
        ("technical_lut", "Before corrections"),
        ("creative_look", "After corrections"),
    ] {
        let mut asset = BuiltinLook::Warm.to_lut_asset(LutAssetId(1));
        asset.source = LutAssetSource::Imported {
            source_path: "imported.cube".into(),
        };
        let mut doc = look_document(vec![lut_effect(1, name, 1, None)], vec![asset]);
        doc.color_context = ColorContext::hdr_rec2020();
        for (encoding, label) in [(0, "display709"), (1, "linear"), (2, "grade709")] {
            doc.tracks[0].clips[0].effects[0].parameters.insert(
                LUT_INPUT_ENCODING_PARAMETER.into(),
                ParamValue::Integer(encoding),
            );
            let text = labels(&doc);
            assert!(
                text.contains(placement) && text.contains(&format!("SDR Rec.709 · {label}")),
                "{text}"
            );
            assert!(text.contains("2020 → 709 → 2020"));
        }
        doc.tracks[0].clips[0].effects[0]
            .keyframes
            .insert(COLOR_NODE_BYPASS_PARAMETER.into(), hold(1));
        let text = labels(&doc);
        assert!(
            text.contains("Bypassed") && !text.contains("2020 → 709 → 2020"),
            "{text}"
        );
        if name == "creative_look" {
            let keys = &mut doc.tracks[0].clips[0].effects[0].keyframes;
            keys.clear();
            keys.insert(LUT_MIX_PARAMETER.into(), hold(0));
            let text = labels(&doc);
            assert!(
                text.contains("Zero mix") && !text.contains("2020 → 709 → 2020"),
                "{text}"
            );
        }
    }
}

#[test]
fn a_parked_skin_qualifier_cannot_be_switched_on_in_hdr() {
    let mut doc = hdr("primary_correction");
    apply(
        &mut doc,
        &[
            effect_param_operation(ClipId(10), EffectId(1), "matte_domain_token", 1),
            effect_param_operation(ClipId(10), EffectId(1), MATTE_ENABLED_PARAMETER, 1),
        ],
        "inactive SDR preset",
    );
    assert!(labels(&doc).contains("Skin preset · SDR only"));
    assert!(
        press(&doc, "Qualifier (HSL)")
            .iter()
            .all(|edit| edit.operations.is_empty())
    );
    let core = Core::for_test(doc.clone()).unwrap();
    let reset = route(&core, press(&doc, "Reset qualifier"));
    assert_eq!(stored_matte(&reset).domain_token, 0);
    let enabled = route(&core, press(&reset, "Qualifier (HSL)"));
    assert!(stored_matte(&enabled).qualifier.is_enabled());
    assert_eq!(undo(&core), reset);
    assert_eq!(undo(&core), doc);
}

#[test]
fn reference_changes_relabel_the_same_codes_without_writing_them() {
    let mut doc = hdr("primary_correction");
    apply(
        &mut doc,
        &[effect_param_operation(
            ClipId(10),
            EffectId(1),
            "matte_luma_low_basis_points",
            5264,
        )],
        "stored reference white",
    );
    let ctx = inspector(&doc, 300.0);
    for (peak, expected) in [(1000, 203.0), (4000, 538.24), (1000, 203.0)] {
        doc.color_context.management.working_reference.peak_nits = peak;
        let (output, edits) = frame(&ctx, &doc, 300.0, vec![]);
        assert!(edits.operations.is_empty());
        let text = theme::painted_text(&output);
        let i = text.iter().position(|s| s == "Low (nits)").unwrap();
        let value: f32 = text[i + 1].parse().unwrap();
        assert!((value - expected).abs() < 0.05, "{peak} {value}");
    }
}

#[test]
fn pre_cc8_document_keeps_sdr_controls_and_integer_edits() {
    let legacy = serde_json::to_value(matte_document("creative_look")).unwrap();
    assert!(legacy["color_context"].get("management").is_none());
    assert!(legacy["lut_assets"][0].get("authored_space").is_none());
    let doc: Document = serde_json::from_value(legacy).unwrap();
    let text = labels(&doc);
    assert!(text.contains("Luma low (bp)") && !text.contains("Low (nits)"));
    assert!(!text.contains("2020 → 709 → 2020"));
    let core = Core::for_test(doc.clone()).unwrap();
    let edited = route(&core, type_number(&doc, "Luma low (bp)", "203"));
    assert_eq!(stored_matte(&edited).qualifier.luma_low_bp, 203);
    assert_eq!(undo(&core), doc);
}
