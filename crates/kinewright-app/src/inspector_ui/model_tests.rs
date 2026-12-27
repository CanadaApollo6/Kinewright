use eframe::egui;
use kinewright_core::{
    Clip, ClipId, Document, MODEL_EFFECT, ModelAsset, ModelAssetId, Operation, TimeCode, TrackId,
    TrackKind, model_effect,
};

use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::Bench,
    shapes_ui::tests::{PLATE, project},
    timeline_ui::empty_track,
};

pub(crate) const MODEL: ClipId = ClipId(2);

pub(crate) fn model_project() -> Document {
    let mut doc = project();
    for op in [
        Operation::AddTrack {
            track: empty_track(TrackId(2), TrackKind::Video),
        },
        Operation::AddModelAsset {
            asset: ModelAsset {
                id: ModelAssetId(1),
                title: "Triangle".into(),
                source_path: "/synthetic/triangle.glb".into(),
                sha256: "a".repeat(64),
                byte_len: 128,
                triangles: 1,
                parts: None,
                cameras: None,
                animation: None,
                ignored_extensions: Vec::new(),
            },
        },
        Operation::AddModelClip {
            model_asset: ModelAssetId(1),
            track: TrackId(2),
            timeline_start: TimeCode(20),
            duration: TimeCode(60),
            effects: Vec::new(),
        },
    ] {
        op.apply(&mut doc).unwrap();
    }
    doc
}

pub(crate) fn bench() -> Bench {
    let mut bench = Bench::on(model_project());
    bench.app.focused_mut().position = TimeCode(30);
    bench.app.focused_mut().selected_clip = Some(MODEL);
    bench.screen.y = 1_600.0;
    bench
}

pub(crate) fn model(bench: &Bench) -> &Clip {
    bench.app.focused().view().clip(MODEL).unwrap()
}

pub(crate) fn key(bench: &mut Bench, name: &str) {
    bench.frame(Vec::new(), KinewrightApp::inspector);
    let field = bench.rect(name).unwrap_or_else(|| panic!("missing {name}"));
    let add = bench
        .rects("motion_add_key")
        .into_iter()
        .find(|rect| rect.center().y > field.bottom())
        .unwrap()
        .center();
    bench.drag(add, add, KinewrightApp::inspector);
    bench.settle();
}

pub(crate) fn enter(bench: &mut Bench, name: &str, text: &str) {
    bench.write_in(name, text, KinewrightApp::inspector);
    bench.frame(
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        KinewrightApp::inspector,
    );
    bench.settle();
}

#[test]
fn model_fields_take_precise_values_and_keys_once_each() {
    let mut bench = bench();
    let before = bench.document();
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.shows("Triangle"));
    assert!(bench.shows("Lens") && bench.shows(" mm"));
    assert!(!super::is_effect_insertable(MODEL_EFFECT));
    assert!(bench.rect("motion_remove").is_none());
    for (name, input, expected) in [
        ("x_basis_points", "-2.15", -215),
        ("y_basis_points", "63.47 %", 6347),
        ("rotation_x_tenths", "-72.4°", -724),
        ("rotation_y_tenths", "450.2", 4502),
        ("rotation_z_tenths", "39.8", 398),
        ("scale_basis_points", "112.01", 11201),
        ("lens_mm", "85 mm", 85),
        ("light_azimuth_tenths", "94.5", 945),
        ("light_elevation_tenths", "-18.6", -186),
        ("light_basis_points", "109.51", 10951),
        ("surround_basis_points", "51.28", 5128),
    ] {
        enter(&mut bench, name, input);
        let effect = model_effect(model(&bench)).unwrap();
        assert_eq!(
            effect.static_integer_parameter(name),
            Some(expected),
            "{name}"
        );
        key(&mut bench, name);
        let curve = &model_effect(model(&bench)).unwrap().keyframes[name];
        assert_eq!(curve.keyframes.len(), 1);
        let key = curve.keyframes[0];
        assert_eq!((key.at, key.value), (TimeCode(10), expected));
        for _ in 0..2 {
            bench.app.undo();
            bench.settle();
        }
        assert_eq!(bench.document(), before);
    }
    bench.app.focused_mut().selected_clip = Some(PLATE);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.rect("lens_mm").is_none());
    assert!(!bench.shows("+ Model") && !bench.shows("+ model"));
}

#[test]
fn keyed_model_values_edit_in_display_units_and_respect_clip_bounds() {
    for (name, input, expected) in [
        ("light_azimuth_tenths", "-12.3°", -123),
        ("scale_basis_points", "127.41 %", 12741),
        ("lens_mm", "105 mm", 105),
    ] {
        let mut bench = bench();
        key(&mut bench, name);
        enter(&mut bench, "keyframe_row_value", input);
        assert_eq!(
            model_effect(model(&bench))
                .unwrap()
                .integer_parameter_at(name, TimeCode(10)),
            Some(expected)
        );
        bench.app.focused_mut().position = TimeCode(35);
        let before = bench.document();
        enter(&mut bench, name, "16");
        let curve = &model_effect(model(&bench)).unwrap().keyframes[name];
        assert_eq!(curve.keyframes.len(), 2);
        assert_eq!(curve.keyframes[1].at, TimeCode(15));
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), before);
        for at in [19, 80] {
            bench.app.focused_mut().position = TimeCode(at);
            key(&mut bench, name);
            let from = bench.rect(name).unwrap().center();
            bench.drag(from, from + egui::vec2(15.0, 0.0), KinewrightApp::inspector);
            bench.settle();
            assert_eq!(bench.document(), before);
        }
    }
}

#[test]
fn model_floor_is_optional_and_preserves_keys_when_switched_off() {
    use kinewright_core::{MODEL_FLOOR_EFFECT, ModelFloorLook};
    let mut bench = bench();
    bench.screen.y = 2200.0;
    let before = bench.document();
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.shows("Floor"));
    assert!(!super::is_effect_insertable(MODEL_FLOOR_EFFECT));
    assert!(bench.rect("tilt_tenths").is_none());
    bench.press("model_floor", KinewrightApp::inspector);
    bench.settle();
    let added = bench.document();
    assert_eq!(
        ModelFloorLook::of(&model(&bench).effects),
        Some(ModelFloorLook::default())
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
    bench.app.redo();
    bench.settle();
    assert_eq!(bench.document(), added);
    for (name, input, expected) in [
        ("height_basis_points", "-12.34 %", -1234),
        ("tilt_tenths", "-15.6°", -156),
        ("opacity_basis_points", "51.43 %", 5143),
        ("softness_basis_points", "7.45 %", 745),
    ] {
        enter(&mut bench, name, input);
        key(&mut bench, name);
        let effect = model(&bench)
            .effects
            .iter()
            .find(|e| e.name == MODEL_FLOOR_EFFECT)
            .unwrap();
        let keys = &effect.keyframes[name].keyframes;
        assert_eq!(keys.len(), 1);
        assert_eq!((keys[0].at, keys[0].value), (TimeCode(10), expected));
    }
    let keyed = bench.document();
    for expected in [false, true] {
        bench.press("model_floor", KinewrightApp::inspector);
        bench.settle();
        assert_eq!(
            ModelFloorLook::of(&model(&bench).effects).is_some(),
            expected
        );
    }
    assert_eq!(bench.document(), keyed);
    bench.app.focused_mut().selected_clip = Some(PLATE);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(!bench.shows("Floor"));
    assert!(bench.rect("tilt_tenths").is_none());
}

#[test]
fn model_floor_keys_and_removal_leave_model_and_opacity_controls_untouched() {
    use kinewright_core::{MODEL_FLOOR_EFFECT, effect_descriptor};

    let mut bench = bench();
    bench.screen.y = 2200.0;
    let add_opacity =
        super::add_effect_operation(model(&bench), &effect_descriptor("opacity").unwrap());
    bench.app.send_operation(add_opacity);
    bench.settle();
    let before = bench.document();
    bench.press("model_floor", KinewrightApp::inspector);
    bench.settle();
    key(&mut bench, "height_basis_points");
    enter(&mut bench, "keyframe_row_value", "-12.34 %");
    bench.app.focused_mut().position = TimeCode(35);
    enter(&mut bench, "height_basis_points", "1.5 %");
    let floor = model(&bench)
        .effects
        .iter()
        .find(|e| e.name == MODEL_FLOOR_EFFECT)
        .unwrap();
    let keys = &floor.keyframes["height_basis_points"].keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[0].at, keys[0].value), (TimeCode(10), -1234));
    assert_eq!((keys[1].at, keys[1].value), (TimeCode(15), 150));
    key(&mut bench, "model_floor");
    bench.app.focused_mut().position = TimeCode(40);
    bench.press("model_floor", KinewrightApp::inspector);
    bench.settle();
    let floor = model(&bench)
        .effects
        .iter()
        .find(|e| e.name == MODEL_FLOOR_EFFECT)
        .unwrap();
    assert!(floor.is_enabled_at(TimeCode(15)));
    assert!(!floor.is_enabled_at(TimeCode(20)));
    let keyed = bench.document();
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert_eq!(bench.rects("height_basis_points").len(), 1);
    assert_eq!(bench.rects("motion_remove").len(), 2);
    let remove = bench.rects("motion_remove")[0].center();
    bench.drag(remove, remove, KinewrightApp::inspector);
    bench.settle();
    assert_eq!(bench.document(), before);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), keyed);
}

#[test]
fn model_shutter_keys_in_degrees_and_disables_without_losing_motion() {
    use kinewright_core::MODEL_SHUTTER_EFFECT;
    let mut bench = bench();
    bench.screen.y = 2200.;
    let before = bench.document();
    bench.press("model_shutter", KinewrightApp::inspector);
    bench.settle();
    assert!(!super::is_effect_insertable(MODEL_SHUTTER_EFFECT));
    enter(&mut bench, "shutter_degrees", "180");
    key(&mut bench, "shutter_degrees");
    bench.app.focused_mut().position = TimeCode(40);
    enter(&mut bench, "shutter_degrees", "270");
    let shutter = |bench: &Bench| {
        model(bench)
            .effects
            .iter()
            .find(|effect| effect.name == MODEL_SHUTTER_EFFECT)
            .unwrap()
            .clone()
    };
    let keys = shutter(&bench).keyframes["shutter_degrees"]
        .keyframes
        .clone();
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[0].at, keys[0].value), (TimeCode(10), 180));
    assert_eq!((keys[1].at, keys[1].value), (TimeCode(20), 270));
    bench.press("model_shutter", KinewrightApp::inspector);
    bench.settle();
    assert!(!shutter(&bench).enabled);
    assert_eq!(shutter(&bench).keyframes["shutter_degrees"].keyframes, keys);
    bench.press("motion_remove", KinewrightApp::inspector);
    bench.settle();
    assert_eq!(bench.document(), before);
}
