use eframe::egui;
use kinewright_core::{CompositeId, EffectId, ModelLook, Operation, TimeCode, model_effect};

use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::{Bench, button},
    inspector_ui::model_tests::{MODEL, bench, key, model, model_project},
    shapes_ui::tests::{PLATE, effect},
};

fn viewer(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    app.end_shape_gestures(ui.ctx());
    app.program_viewer(ui, 420.0);
}

fn picture(bench: &mut Bench) -> egui::Rect {
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), viewer);
    bench.rect("program_picture").unwrap()
}

fn wheel(amount: f32) -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, amount),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn model_drag_uses_the_open_shot_and_inverts_parent_crop_and_rotation() {
    let mut doc = model_project();
    let shot = CompositeId(1);
    for op in [
        Operation::AddEffect {
            clip: PLATE,
            effect: effect(
                EffectId(1),
                "transform",
                &[("scale_x_percent", 200), ("scale_y_percent", 75)],
            ),
        },
        Operation::AddEffect {
            clip: MODEL,
            effect: effect(
                EffectId(2),
                "reframe",
                &[("target_aspect_basis_points", 10000)],
            ),
        },
        Operation::AddEffect {
            clip: MODEL,
            effect: effect(
                EffectId(3),
                "transform",
                &[
                    ("rotation_centidegrees", 9000),
                    ("scale_x_percent", 125),
                    ("scale_y_percent", 50),
                    ("x_basis_points", 500),
                ],
            ),
        },
        Operation::SetClipParent {
            clip: MODEL,
            parent: Some(PLATE),
            keep_at: None,
            offset: None,
        },
        Operation::MakeComposite {
            composite: shot,
            name: "Insert".into(),
            clips: vec![PLATE, MODEL],
        },
    ] {
        op.apply(&mut doc).unwrap();
    }
    let mut bench = Bench::on(doc);
    bench.app.open_shot(shot);
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), shot);
    bench.screen.y = 1600.0;
    bench.app.focused_mut().select_clip(MODEL);
    bench.app.focused_mut().position = TimeCode(20);
    key(&mut bench, "x_basis_points");
    let before = bench.document();
    bench.app.focused_mut().position = TimeCode(30);
    let image = picture(&mut bench);
    let from = image.center() + egui::vec2(image.width() * 0.1, 0.0);
    assert!(bench.rect("model_ring").unwrap().center().distance(from) < 0.2);
    let delta = egui::vec2(-image.height() * 0.1, image.width() * 0.15);
    bench.frame(vec![egui::Event::PointerMoved(from)], viewer);
    bench.app.playing = true;
    bench.frame(vec![button(from, true)], viewer);
    assert!(!bench.app.playing);
    bench.frame(vec![egui::Event::PointerMoved(from + delta * 0.5)], viewer);
    bench.settle();
    bench.frame(vec![button(from + delta, false)], viewer);
    bench.settle();
    let effect = model_effect(model(&bench)).unwrap();
    let keys = &effect.keyframes["x_basis_points"].keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[1].at, keys[1].value), (TimeCode(10), 5900));
    assert_eq!(
        effect.static_integer_parameter("y_basis_points"),
        Some(6000)
    );
    assert_eq!(bench.document().tracks, before.tracks);
    bench.frame(Vec::new(), viewer);
    assert!(
        bench
            .rect("model_ring")
            .unwrap()
            .center()
            .distance(from + delta)
            < 0.2
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn ring_accumulates_counterclockwise_turns_across_the_seam_in_one_undo() {
    let mut bench = bench();
    key(&mut bench, "rotation_z_tenths");
    bench.app.focused_mut().position = TimeCode(40);
    let before = bench.document();
    picture(&mut bench);
    let ring = bench.rect("model_ring").unwrap();
    let start = ring.right_center();
    bench.frame(vec![egui::Event::PointerMoved(start)], viewer);
    bench.frame(vec![button(start, true)], viewer);
    for point in [
        ring.center_top(),
        ring.left_center(),
        ring.center_bottom(),
        start,
    ] {
        bench.frame(vec![egui::Event::PointerMoved(point)], viewer);
        bench.settle();
    }
    bench.frame(vec![button(ring.center_top(), false)], viewer);
    bench.settle();
    let effect = model_effect(model(&bench)).unwrap();
    let keys = &effect.keyframes["rotation_z_tenths"].keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[1].at, keys[1].value), (TimeCode(20), 4500));
    assert_eq!(
        ModelLook::at(model(&bench), TimeCode(20)),
        ModelLook {
            rotation_z_tenths: 4500,
            ..ModelLook::default()
        }
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn wheel_bursts_accumulate_without_waiting_for_readback_and_undo_separately() {
    let mut bench = bench();
    key(&mut bench, "scale_basis_points");
    bench.app.focused_mut().position = TimeCode(40);
    let before = bench.document();
    let center = picture(&mut bench).center();
    bench.frame(vec![egui::Event::PointerMoved(center), wheel(1.0)], viewer);
    bench.frame(vec![wheel(1.0)], viewer);
    bench.settle();
    let scaled = bench.document();
    let keys = &model_effect(model(&bench)).unwrap().keyframes["scale_basis_points"].keyframes;
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[1].at, keys[1].value), (TimeCode(20), 11025));
    for _ in 0..10 {
        bench.frame(Vec::new(), viewer);
    }
    bench.frame(vec![wheel(-1.0)], viewer);
    bench.settle();
    assert_eq!(
        ModelLook::at(model(&bench), TimeCode(20)).scale_basis_points,
        10500
    );
    for expected in [scaled, before] {
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), expected);
    }
}

#[test]
fn model_handles_leave_other_selections_and_playback_alone() {
    let mut bench = bench();
    bench.settle();
    let image = picture(&mut bench);
    let before = bench.document();
    for (clip, at, pos) in [
        (Some(MODEL), 30, image.min + egui::Vec2::splat(10.0)),
        (Some(MODEL), 80, image.center()),
        (Some(PLATE), 30, image.center()),
        (None, 30, image.center()),
    ] {
        bench.app.focused_mut().selection = crate::selection::Selection::of(clip);
        bench.app.focused_mut().position = TimeCode(at);
        bench.app.playing = true;
        bench.frame(vec![egui::Event::PointerMoved(pos), wheel(1.0)], viewer);
        assert!(bench.app.playing, "wheel paused {clip:?} at {at}");
        bench.drag(pos, pos + egui::vec2(25.0, 0.0), viewer);
        assert!(bench.app.playing, "drag paused {clip:?} at {at}");
        bench.settle();
        assert!(bench.app.playing, "Core edit paused {clip:?} at {at}");
        assert_eq!(bench.document(), before);
    }
}

#[test]
fn clockwise_drag_and_wheel_write_only_static_values_and_respect_limits() {
    let mut bench = bench();
    picture(&mut bench);
    let before = bench.document();
    let ring = bench.rect("model_ring").unwrap();
    bench.drag(ring.right_center(), ring.center_bottom(), viewer);
    bench.settle();
    let turned = bench.document();
    let center = ring.center();
    bench.frame(
        vec![egui::Event::PointerMoved(center), wheel(100.0)],
        viewer,
    );
    bench.settle();
    let effect = model_effect(model(&bench)).unwrap();
    assert!(effect.keyframes.is_empty());
    assert_eq!(
        effect.static_integer_parameter("rotation_z_tenths"),
        Some(-900)
    );
    assert_eq!(
        effect.static_integer_parameter("scale_basis_points"),
        Some(100_000)
    );
    for expected in [turned, before] {
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.document(), expected);
    }
}

#[test]
fn a_single_wheel_tick_can_resize_the_smallest_model() {
    let mut bench = bench();
    let center = picture(&mut bench).center();
    bench.frame(
        vec![egui::Event::PointerMoved(center), wheel(-500.0)],
        viewer,
    );
    bench.settle();
    assert_eq!(
        ModelLook::at(model(&bench), TimeCode(10)).scale_basis_points,
        1
    );
    bench.frame(vec![wheel(1.0)], viewer);
    bench.settle();
    assert_eq!(
        ModelLook::at(model(&bench), TimeCode(10)).scale_basis_points,
        2
    );
}

#[test]
fn disabled_model_and_modified_wheel_leave_scale_untouched() {
    let mut bench = bench();
    let center = picture(&mut bench).center();
    let mut modified = wheel(1.0);
    if let egui::Event::MouseWheel { modifiers, .. } = &mut modified {
        *modifiers = egui::Modifiers::CTRL;
    }
    let before = bench.document();
    bench.frame(vec![egui::Event::PointerMoved(center), modified], viewer);
    bench.settle();
    assert_eq!(bench.document(), before);
    bench.app.send_operation(Operation::SetClipEnabled {
        clip: MODEL,
        enabled: false,
    });
    bench.settle();
    let disabled = bench.document();
    bench.frame(vec![wheel(1.0)], viewer);
    assert!(bench.rect("model_ring").is_none());
    bench.drag(center, center + egui::vec2(35.0, 10.0), viewer);
    bench.settle();
    assert_eq!(bench.document(), disabled);
}

#[test]
fn undo_between_wheel_ticks_starts_from_the_restored_scale() {
    let mut bench = bench();
    let center = picture(&mut bench).center();
    let before = bench.document();
    bench.frame(vec![egui::Event::PointerMoved(center), wheel(1.0)], viewer);
    bench.settle();
    let once = bench.document();
    assert_ne!(before, once);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
    bench.frame(vec![wheel(1.0)], viewer);
    bench.settle();
    assert_eq!(bench.document(), once);
}

fn model_with_held_height(initial: i64) -> kinewright_core::Document {
    use kinewright_core::{Keyframe, KeyframeInterpolation};
    let mut doc = model_project();
    let effect = model_effect(doc.clip(MODEL).unwrap()).unwrap().id;
    for (at, value) in [(0, initial), (20, 7000)] {
        Operation::UpsertEffectKeyframe {
            clip: MODEL,
            effect,
            name: "y_basis_points".into(),
            key: Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            },
        }
        .apply(&mut doc)
        .unwrap();
    }
    doc
}

#[test]
fn horizontal_model_drag_preserves_the_held_vertical_channel() {
    let mut bench = Bench::on(model_with_held_height(5000));
    bench.app.focused_mut().select_clip(MODEL);
    bench.app.focused_mut().position = TimeCode(30);
    bench.screen.y = 1_600.;
    let before = bench.document();
    let image = picture(&mut bench);
    let start = image.center();
    bench.drag(start, start + egui::vec2(image.width() * 0.1, 0.), viewer);
    bench.settle();
    let moved = model_effect(model(&bench)).unwrap();
    assert_eq!(moved.static_integer_parameter("x_basis_points"), Some(6000));
    assert_eq!(
        moved.integer_parameter_at("y_basis_points", TimeCode(15)),
        Some(5000)
    );
    assert_eq!(
        moved.keyframes,
        model_effect(before.clip(MODEL).unwrap()).unwrap().keyframes
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn a_model_drag_against_the_vertical_limit_only_changes_the_horizontal_position() {
    let mut doc = model_with_held_height(30_000);
    Operation::AddEffect {
        clip: MODEL,
        effect: effect(EffectId(2), "transform", &[("scale_y_percent", 10)]),
    }
    .apply(&mut doc)
    .unwrap();
    let mut bench = Bench::on(doc);
    bench.app.focused_mut().select_clip(MODEL);
    bench.app.focused_mut().position = TimeCode(30);
    bench.screen.y = 1_600.;
    let before = bench.document();
    let image = picture(&mut bench);
    let start = bench.rect("model_ring").unwrap().center();
    assert!(image.contains(start));
    bench.drag(
        start,
        start + egui::vec2(image.width() * 0.1, image.height() * 0.05),
        viewer,
    );
    bench.settle();
    let moved = model_effect(model(&bench)).unwrap();
    assert_eq!(moved.static_integer_parameter("x_basis_points"), Some(6000));
    assert_eq!(
        moved.keyframes,
        model_effect(before.clip(MODEL).unwrap()).unwrap().keyframes
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn model_light_drag_keys_both_angles_in_one_undo() {
    let mut bench = bench();
    bench.screen.y = 2200.;
    key(&mut bench, "light_azimuth_tenths");
    key(&mut bench, "light_elevation_tenths");
    bench.app.focused_mut().position = TimeCode(40);
    let before = bench.document();
    picture(&mut bench);
    let light = bench.rect("model_light").unwrap().center();
    bench.drag(light, light + egui::vec2(24., -12.), viewer);
    bench.settle();
    let effect = model_effect(model(&bench)).unwrap();
    for name in ["light_azimuth_tenths", "light_elevation_tenths"] {
        let keys = &effect.keyframes[name].keyframes;
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[1].at, TimeCode(20));
        assert!(keys[1].value > keys[0].value);
    }
    assert_eq!(
        effect.parameters,
        model_effect(before.clip(MODEL).unwrap())
            .unwrap()
            .parameters
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn compact_model_view_keeps_the_light_clear_of_the_ring() {
    fn small(app: &mut KinewrightApp, ui: &mut egui::Ui) {
        app.end_shape_gestures(ui.ctx());
        app.program_viewer(ui, 110.);
    }
    let mut bench = bench();
    bench.screen = egui::vec2(181., 220.);
    bench.show_picture([640, 360]);
    for _ in 0..3 {
        bench.frame(Vec::new(), small);
    }
    let image = bench.rect("program_picture").unwrap();
    let ring = bench.rect("model_ring").unwrap();
    let light = bench.rect("model_light").unwrap();
    assert!(image.width() < 182. && image.height() < 103., "{image:?}");
    assert!(image.contains_rect(light), "{image:?} {light:?}");
    assert!(
        ring.center().distance(light.center()) >= ring.width() * 0.5 + 2. * super::REACH,
        "{image:?} {ring:?} {light:?}"
    );
    let before = bench.document();
    bench.drag(light.center(), light.center() + egui::vec2(0., 12.), small);
    bench.settle();
    bench.frame(Vec::new(), small);
    let moved = bench.rect("model_light").unwrap();
    assert!(
        (moved.center().y - light.center().y - 12.).abs() < 0.2,
        "{light:?} -> {moved:?}"
    );
    assert_ne!(bench.document(), before);
    bench.app.undo();
    bench.settle();
    assert_eq!(before, bench.document());
    bench.drag(ring.center_bottom(), ring.right_center(), small);
    bench.settle();
    let look = ModelLook::at(model(&bench), TimeCode(10));
    assert_eq!(look.rotation_z_tenths, 900);
    assert_eq!(
        look.light_elevation_tenths,
        ModelLook::default().light_elevation_tenths
    );
}
