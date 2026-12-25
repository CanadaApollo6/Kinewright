use kinewright_core::{
    AutomationCurve, Keyframe, KeyframeInterpolation, Operation, SHAPE_EFFECT, SHAPE_OUTLINE_WIDTH,
    TrackId, TrackKind,
};

use super::*;
use crate::{
    graphic_copy_ui::tests::Bench,
    shapes_ui::tests::{PICTURE, drawn_shape, image, project, stored},
    timeline_ui::empty_track,
};

const SHAPE: kinewright_core::ClipId = kinewright_core::ClipId(2);
const LOOK: EffectId = EffectId(1);
const PLACE: EffectId = EffectId(2);

/// A shape over the plate, selected, with the playhead ten frames into it.
fn bench(kind: ShapeKind, look: &[(&str, i64)], place: &[(&str, i64)]) -> Bench {
    let mut document = project();
    let effect = |id, name: &str, values: &[(&str, i64)]| kinewright_core::Effect {
        id,
        name: name.to_owned(),
        parameters: (values.iter())
            .map(|(name, value)| {
                (
                    (*name).to_owned(),
                    kinewright_core::ParamValue::Integer(*value),
                )
            })
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    };
    for operation in [
        Operation::AddTrack {
            track: empty_track(TrackId(2), TrackKind::Video),
        },
        Operation::AddShapeClip {
            track: TrackId(2),
            timeline_start: TimeCode(20),
            duration: TimeCode(60),
            shape: kind,
            effects: vec![
                effect(LOOK, SHAPE_EFFECT, look),
                effect(PLACE, "transform", place),
            ],
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    let mut bench = Bench::on(document);
    let session = bench.app.focused_mut();
    session.position = TimeCode(30);
    session.selected_clip = Some(SHAPE);
    bench
}

fn layout(bench: &Bench) -> Layout {
    let (clip, kind, at) = bench.app.shape_on_picture().expect("it is on the picture");
    Layout::of(&clip, kind, at, image())
}

fn spot(bench: &Bench, grip: Grip) -> egui::Pos2 {
    let grips = layout(bench).grips();
    let (_, spot) = (grips.iter())
        .find(|(held, _)| *held == grip)
        .unwrap_or_else(|| panic!("{grip:?} is not there: {grips:?}"));
    *spot
}

fn pull(bench: &mut Bench, grip: Grip, by: egui::Vec2) {
    let from = match grip {
        Grip::Body => layout(bench).placement.middle,
        _ => spot(bench, grip),
    };
    bench.frame(Vec::new(), PICTURE);
    bench.drag(from, from + by, PICTURE);
    bench.settle();
    assert!(bench.app.focused().shapes.drag.is_none());
}

fn near(a: egui::Pos2, b: egui::Pos2) {
    assert!(a.distance(b) < 0.2, "{a} against {b}");
}

const TURNED: [(&str, i64); 6] = [
    ("scale_x_percent", 150),
    ("scale_y_percent", 80),
    ("rotation_centidegrees", 3_000),
    ("x_basis_points", 400),
    ("y_basis_points", -300),
    ("anchor_x_basis_points", 2_500),
];
const BOX: [(&str, i64); 2] = [(SHAPE_WIDTH, 5_000), (SHAPE_HEIGHT, 3_000)];

#[test]
fn a_side_follows_the_pointer_and_the_other_one_stays() {
    for side in [[1.0, 0.0], [0.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
        let mut bench = bench(ShapeKind::Rectangle, &BOX, &TURNED);
        let (grip, across) = (Grip::Side(side), Grip::Side(side.map(|way| -way)));
        let (held, fixed) = (spot(&bench, grip), spot(&bench, across));
        // Straight away from the side that stays, so that a side which moves
        // one way only can follow all of it.
        let by = (held - fixed).normalized() * 30.0;
        let before = bench.document();
        pull(&mut bench, grip, by);
        near(spot(&bench, across), fixed);
        near(spot(&bench, grip), held + by);
        bench.app.undo();
        bench.settle();
        assert_eq!(*bench.document(), *before, "one drag is one step");
    }
}

#[test]
fn a_shape_is_moved_by_its_body() {
    let mut bench = bench(ShapeKind::Ellipse, &BOX, &TURNED);
    let from = layout(&bench).placement.middle;
    pull(&mut bench, Grip::Body, egui::vec2(-40.0, 25.0));
    near(
        layout(&bench).placement.middle,
        from + egui::vec2(-40.0, 25.0),
    );
    assert_eq!(stored(&drawn_shape(&bench), SHAPE_EFFECT).len(), 2);
}

#[test]
fn an_end_of_a_line_follows_the_pointer_and_the_other_one_stays() {
    for end in [1.0, -1.0] {
        let look = [(SHAPE_WIDTH, 5_000), (SHAPE_OUTLINE_WIDTH, 300)];
        let mut bench = bench(ShapeKind::ARROW, &look, &TURNED);
        let (held, fixed) = (spot(&bench, Grip::End(end)), spot(&bench, Grip::End(-end)));
        let by = egui::vec2(35.0, -80.0);
        pull(&mut bench, Grip::End(end), by);
        near(spot(&bench, Grip::End(end)), held + by);
        near(spot(&bench, Grip::End(-end)), fixed);
    }
}

#[test]
fn the_round_handle_sets_the_corner_radius() {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
    pull(&mut bench, Grip::Radius, egui::vec2(18.0, 18.0));
    let radius = |bench: &Bench| stored(&drawn_shape(bench), SHAPE_EFFECT)[SHAPE_CORNER_RADIUS];
    assert_eq!(radius(&bench), 500);
    near(
        spot(&bench, Grip::Radius),
        spot(&bench, Grip::Side([-1.0, -1.0])) + egui::vec2(18.0, 18.0),
    );
    // No further than half the shorter side.
    pull(&mut bench, Grip::Radius, egui::vec2(200.0, 200.0));
    assert_eq!(radius(&bench), 1_500);
}

/// A width with keys gets one at the playhead. The shape's place has none, so
/// moving it would show on every other frame: it grows from its middle.
#[test]
fn a_keyed_side_takes_a_key_and_leaves_other_frames_alone() {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    bench.app.send_operation(Operation::SetEffectKeyframes {
        clip: SHAPE,
        effect: LOOK,
        name: SHAPE_WIDTH.to_owned(),
        curve: AutomationCurve {
            keyframes: vec![key(0, 4_000), key(40, 6_000)],
            motion: None,
        },
    });
    bench.settle();
    let middle = layout(&bench).placement.middle;
    pull(&mut bench, Grip::Side([1.0, 0.0]), egui::vec2(36.0, 0.0));
    near(layout(&bench).placement.middle, middle);
    let clip = drawn_shape(&bench);
    let look = shape_effect(&clip).unwrap();
    let width = |at| look.integer_parameter_at(SHAPE_WIDTH, TimeCode(at));
    // Both sides moved 36 points of 360.
    assert_eq!(
        [width(0), width(10), width(40)],
        [Some(4_000), Some(6_500), Some(6_000)]
    );
    assert!(stored(&clip, "transform").is_empty());
}

#[test]
fn a_shape_off_the_playhead_has_no_handles() {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
    assert!(bench.app.shape_on_picture().is_some());
    for at in [19, 80] {
        bench.app.focused_mut().position = TimeCode(at);
        assert!(bench.app.shape_on_picture().is_none(), "{at}");
    }
    // The plate is not a shape.
    let session = bench.app.focused_mut();
    session.position = TimeCode(30);
    session.selected_clip = Some(crate::shapes_ui::tests::PLATE);
    assert!(bench.app.shape_on_picture().is_none());
}
