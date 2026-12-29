use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown};
use crate::ix1_tests::{click_text, layout_text_position};
use kinewright_core::{
    AutomationCurve, ColorContext, Command, CompositeId, CompositeShot, Event, Keyframe,
    KeyframeInterpolation, WorkingSpace,
};

const SHOT: CompositeId = CompositeId(1);

fn keyed_document(project_first: bool) -> Document {
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 17,
        tangent_out: -23,
    };
    let mut node = look_effect(2, 1);
    node.keyframes.insert(
        LUT_ASSET_ID_PARAMETER.into(),
        AutomationCurve {
            keyframes: vec![key(3, 2), key(9, 2), key(17, 1)],
            motion: None,
        },
    );
    let mut clip = clip_with(vec![node]);
    clip.timeline_start = TimeCode(40);
    let mut imported = BuiltinLook::Warm.to_lut_asset(LutAssetId(3));
    imported.title = "Wide".into();
    imported.source = LutAssetSource::Imported {
        source_path: "wide.cube".into(),
    };
    imported.authored_space = WorkingSpace::Hdr2020;
    let mut assets = vec![
        imported,
        BuiltinLook::Warm.to_lut_asset(LutAssetId(2)),
        BuiltinLook::Cool.to_lut_asset(LutAssetId(1)),
        BuiltinLook::Monochrome.to_lut_asset(LutAssetId(4)),
        BuiltinLook::BleachBypass.to_lut_asset(LutAssetId(5)),
    ];
    if project_first {
        assets.push(BuiltinLook::Identity.to_lut_asset(LutAssetId(6)));
    }
    let mut doc = document_with(clip, assets);
    doc.color_context = ColorContext::hdr_rec2020();
    doc.composites.push(CompositeShot {
        id: SHOT,
        name: "Shot".into(),
        tracks: std::mem::take(&mut doc.tracks),
        markers: vec![],
        audio_mix: kinewright_core::AudioMix::default(),
        fps: doc.fps,
        resolution: doc.resolution,
        duration: TimeCode(64),
        template_fields: kinewright_core::TemplateFields::All,
    });
    doc.duration = TimeCode::ZERO;
    doc.validate().unwrap();
    doc
}

fn click_first(project_first: bool, position: i64, action: &str, deselect: bool) -> Document {
    let before = keyed_document(project_first);
    let (mut app, _engine) = in1_harness(before.clone());
    let ctx = egui::Context::default();
    theme::install(&ctx);
    app.open_shot(SHOT);
    app.take_timeline_step(&ctx);
    app.focused_mut().select_clip(ClipId(10));
    app.focused_mut().position = TimeCode(position);
    app.open_look_browser(ClipId(10), Some(EffectId(2)));
    let mut draw = |ui: &mut egui::Ui| app.look_browser(ui.ctx(), || None);
    let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let output = ctx.run_ui(egui::RawInput::default(), draw);
    let text = theme::painted_text(&output).join("\n");
    assert!(text.contains("Authored in SDR Rec.709"), "{text}");
    let button = layout_text_position(&output, |text| text == action);
    if deselect {
        app.focused_mut().selection = crate::selection::Selection::Empty;
    }
    click_text(&ctx, button, egui::PointerButton::Primary, |ui| {
        app.look_browser(ui.ctx(), || None);
    });
    let core = &app.focused().core;
    let history = core.export_history().unwrap();
    let after = history.history().document.as_ref().clone();
    if deselect {
        assert!(history.history().undo.is_empty());
    } else {
        assert_eq!(history.history().undo.len(), 1, "{}", app.status);
        let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
            panic!("Undo failed");
        };
        assert_eq!(*doc, before);
    }
    in1_shutdown(&mut app);
    after
}

#[test]
fn select_builtin_updates_only_the_held_key_in_the_open_shot() {
    let mut expected = keyed_document(false);
    expected
        .lut_assets
        .push(BuiltinLook::Identity.to_lut_asset(LutAssetId(6)));
    let node = &mut expected.composites[0].tracks[0].clips[0].effects[0];
    node.keyframes
        .get_mut(LUT_ASSET_ID_PARAMETER)
        .unwrap()
        .keyframes[1]
        .value = 6;
    let after = click_first(false, 53, "Select", false);
    assert_eq!(&after.composites[0].tracks[0].clips[0].effects[0], node);
    assert_eq!(after, expected);
}

#[test]
fn select_project_before_the_first_key_changes_that_key() {
    let mut expected = keyed_document(true);
    let node = &mut expected.composites[0].tracks[0].clips[0].effects[0];
    node.keyframes
        .get_mut(LUT_ASSET_ID_PARAMETER)
        .unwrap()
        .keyframes[0]
        .value = 3;
    let after = click_first(true, 41, "Select", false);
    assert_eq!(&after.composites[0].tracks[0].clips[0].effects[0], node);
    assert_eq!(after, expected);
}

#[test]
fn add_as_new_leaves_the_held_look_alone() {
    let after = click_first(true, 53, "Add as new look", false);
    let before = keyed_document(true);
    let nodes = &after.composites[0].tracks[0].clips[0].effects;
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0], before.composites[0].tracks[0].clips[0].effects[0]);
    assert_eq!(
        LutNodeParams::from_effect(&nodes[1]).lut_asset_id,
        LutAssetId(3)
    );
}

#[test]
fn losing_selection_closes_the_browser_without_editing_the_previous_clip() {
    assert_eq!(
        click_first(false, 53, "Select", true),
        keyed_document(false)
    );
}
