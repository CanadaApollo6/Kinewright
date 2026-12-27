use kinewright_core::{
    AutomationCurve, Keyframe, KeyframeInterpolation, Operation, SHAPE_EFFECT, SHAPE_OUTLINE_WIDTH,
    TrackId, TrackKind,
};

use super::*;
use crate::{
    graphic_copy_ui::tests::{Bench, button},
    shapes_ui::tests::{PICTURE, PLATE, drawn_shape, effect, image, project, stored},
    timeline_ui::empty_track,
};

pub(crate) const SHAPE: kinewright_core::ClipId = kinewright_core::ClipId(2);
pub(crate) const LOOK: EffectId = EffectId(1);
const PLACE: EffectId = EffectId(2);

/// A shape over the plate, selected, with the playhead ten frames into it.
pub(crate) fn bench(kind: ShapeKind, look: &[(&str, i64)], place: &[(&str, i64)]) -> Bench {
    let mut document = project();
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
    let (clip, at) = bench
        .app
        .generated_on_picture()
        .expect("it is on the picture");
    let ClipContent::Shape(kind) = clip.content else {
        panic!("expected a shape")
    };
    Layout::of(bench.app.focused().view(), &clip, kind, at, image()).unwrap()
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

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

// The plate moves a quarter of the picture right and turns clockwise at
// frame 30 (frame 10 of the shape), stretching across and squeezing down.
fn carried(kind: ShapeKind) -> Bench {
    let mut parent = effect(
        EffectId(1),
        "transform",
        &[
            (X, 2_500),
            ("scale_x_percent", 150),
            ("scale_y_percent", 75),
        ],
    );
    parent.keyframes.insert(
        TURN.to_owned(),
        AutomationCurve {
            keyframes: vec![key(10, 0), key(30, 9_000), key(33, 0)],
            motion: None,
        },
    );
    parented(bench(kind, &BOX, &[]), parent)
}

fn parented(mut bench: Bench, parent: Effect) -> Bench {
    for operation in [
        Operation::AddEffect {
            clip: PLATE,
            effect: parent,
        },
        Operation::SetClipParent {
            clip: SHAPE,
            parent: Some(PLATE),
            keep_at: None,
            offset: None,
        },
    ] {
        bench.app.send_operation(operation);
        bench.settle();
    }
    assert_eq!(drawn_shape(&bench).parent_clip(), Some(PLATE));
    bench
}

fn reframed(kind: ShapeKind, width: i64, place: &[(&str, i64)]) -> Bench {
    let mut bench = bench(kind, &[(SHAPE_WIDTH, width), (SHAPE_HEIGHT, 3_000)], place);
    bench.app.send_operation(Operation::AddEffect {
        clip: SHAPE,
        effect: effect(
            EffectId(3),
            "reframe",
            &[
                ("target_aspect_basis_points", 10_000),
                ("focus_x_basis_points", 4_000),
            ],
        ),
    });
    bench.settle();
    assert_eq!(stored(&drawn_shape(&bench), "reframe").len(), 2);
    bench
}

#[test]
fn a_reframed_side_resizes_from_the_visible_edge() {
    let mut bench = reframed(ShapeKind::Rectangle, 4_000, &[]);
    let (clip, at) = bench.app.generated_on_picture().unwrap();
    let ClipContent::Shape(kind) = clip.content else {
        panic!("expected a shape")
    };
    let frame = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
    let full = Layout::of(bench.app.focused().view(), &clip, kind, at, frame).unwrap();
    let middle = egui::pos2(1_301.33, 540.0);
    let half = egui::vec2(384.0, 0.0);
    near(full.seen(egui::Vec2::ZERO), middle);
    assert_eq!(full.grip_at(middle), Some(Grip::Body));
    assert_eq!(full.grip_at(egui::pos2(800.0, 540.0)), None);
    let left = Grip::Side([-1.0, 0.0]);
    let right = Grip::Side([1.0, 0.0]);
    assert_eq!(full.grip_at(middle - half), Some(left));
    assert_eq!(full.grip_at(middle + half), Some(right));

    // The viewer is one third of the frame. A 32-point pull adds 54 source pixels.
    let viewer = |point: egui::Pos2| image().min + point.to_vec2() / 3.0;
    let from = viewer(middle + half);
    let to = from + egui::vec2(32.0, 0.0);
    bench.drag(from, to, PICTURE);
    bench.settle();
    assert_eq!(
        stored(&drawn_shape(&bench), SHAPE_EFFECT)[SHAPE_WIDTH],
        4_500
    );
    near(spot(&bench, left), viewer(middle - half));
    near(spot(&bench, right), to);
}

#[test]
fn a_reframed_arrow_turns_about_its_fixed_end() {
    let mut bench = reframed(ShapeKind::ARROW, 2_000, &[(TURN, 9_000)]);
    let middle = image().center() + egui::vec2(0.0, 113.78);
    let start = middle - egui::vec2(0.0, 64.0);
    let end = middle + egui::vec2(0.0, 64.0);
    near(spot(&bench, Grip::End(-1.0)), start);
    near(spot(&bench, Grip::End(1.0)), end);
    let to = start + egui::vec2(128.0, 0.0);
    bench.drag(end, to, PICTURE);
    bench.settle();
    near(spot(&bench, Grip::End(-1.0)), start);
    near(spot(&bench, Grip::End(1.0)), to);
}

#[test]
fn a_parented_shape_moves_by_its_body_on_screen() {
    let mut bench = carried(ShapeKind::Ellipse);
    let middle = image().center() + egui::vec2(160.0, 0.0);
    bench.drag(middle, middle + egui::vec2(-13.5, 24.0), PICTURE);
    bench.settle();
    // The move is 16 right and 18 down before the plate carries it.
    let place = stored(&drawn_shape(&bench), "transform");
    assert_eq!(place.get(X), Some(&250));
    assert_eq!(place.get(Y), Some(&500));
}

#[test]
fn a_body_drag_can_cross_more_than_one_frame_in_the_parents_space() {
    let shape = bench(ShapeKind::Ellipse, &BOX, &[(X, -7_500)]);
    let parent = effect(EffectId(1), "transform", &[("scale_percent", 50)]);
    let mut bench = parented(shape, parent);
    let from = image().center() - egui::vec2(240.0, 0.0);
    let to = image().center() + egui::vec2(240.0, 0.0);
    near(layout(&bench).seen(egui::Vec2::ZERO), from);
    bench.drag(from, to, PICTURE);
    bench.settle();
    near(layout(&bench).seen(egui::Vec2::ZERO), to);
    assert_eq!(stored(&drawn_shape(&bench), "transform")[X], 7_500);
}

#[test]
fn a_body_drag_stops_at_the_stored_position_limits() {
    let shape = bench(ShapeKind::Ellipse, &BOX, &[(X, 7_500), (Y, -7_500)]);
    let parent = effect(EffectId(1), "transform", &[("scale_percent", 25)]);
    let mut bench = parented(shape, parent);
    let from = image().center() + egui::vec2(120.0, -67.5);
    bench.drag(from, image().center() + egui::vec2(-280.0, 150.0), PICTURE);
    bench.settle();
    let place = stored(&drawn_shape(&bench), "transform");
    assert_eq!([place[X], place[Y]], [-10_000, 10_000]);
    near(
        layout(&bench).seen(egui::Vec2::ZERO),
        image().center() + egui::vec2(-160.0, 90.0),
    );
}

fn shift_drag_arrow(bench: &mut Bench, end: f32, by: egui::Vec2, expected: egui::Vec2) {
    let fixed = spot(bench, Grip::End(-end));
    let from = spot(bench, Grip::End(end));
    let to = fixed + by;
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    bench.frame(vec![button(from, true)], PICTURE);
    bench.frame(vec![egui::Event::PointerMoved(to)], |app, ui| {
        ui.input_mut(|input| input.modifiers.shift = true);
        PICTURE(app, ui);
    });
    // Mouse-up comes before Shift is released. The frame ends without Shift.
    let release = egui::Event::PointerButton {
        pos: to,
        pressed: false,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::SHIFT,
    };
    bench.frame(vec![release], PICTURE);
    bench.settle();
    near(spot(bench, Grip::End(-end)), fixed);
    near(spot(bench, Grip::End(end)), fixed + expected);
}

#[test]
fn shift_keeps_a_diagonal_on_screen_under_a_wide_parent() {
    let shape = bench(ShapeKind::ARROW, &BOX, &[]);
    let parent = effect(EffectId(1), "transform", &[("scale_x_percent", 200)]);
    let mut bench = parented(shape, parent);
    let diagonal = egui::Vec2::splat(120.0);
    shift_drag_arrow(&mut bench, 1.0, diagonal, diagonal);
}

#[test]
fn shift_snaps_a_reframed_arrow_on_screen_under_a_rotated_parent() {
    let shape = reframed(
        ShapeKind::ARROW,
        2_000,
        &[(TURN, -3_000), ("scale_x_percent", 110)],
    );
    let parent = effect(
        EffectId(1),
        "transform",
        &[
            (TURN, 3_000),
            ("scale_x_percent", 150),
            ("scale_y_percent", 75),
        ],
    );
    let mut bench = parented(shape, parent);
    let diagonal = egui::Vec2::splat(-150.0 / std::f32::consts::SQRT_2);
    shift_drag_arrow(&mut bench, -1.0, egui::vec2(-120.0, -90.0), diagonal);
}

#[test]
fn a_parented_side_uses_the_plate_at_the_press() {
    let mut bench = carried(ShapeKind::Rectangle);
    let right = image().center() + egui::vec2(160.0, 135.0);
    bench.frame(vec![egui::Event::PointerMoved(right)], PICTURE);
    bench.frame(vec![button(right, true)], PICTURE);
    bench.app.focused_mut().position = TimeCode(33);
    let to = right + egui::vec2(0.0, 27.0);
    bench.frame(vec![egui::Event::PointerMoved(to)], PICTURE);
    bench.frame(vec![button(to, false)], PICTURE);
    bench.settle();
    let shape = drawn_shape(&bench);
    // The right side moved 18 in the shape's frame, its middle 9.
    assert_eq!(stored(&shape, SHAPE_EFFECT)[SHAPE_WIDTH], 5_500);
    assert_eq!(stored(&shape, "transform")[X], 141);
}

#[test]
fn a_parented_corner_rounds_in_the_shapes_own_space() {
    let mut bench = carried(ShapeKind::Rectangle);
    let corner = image().center() + egui::vec2(200.5, -135.0);
    let handle = corner + egui::vec2(-16.0, 16.0);
    bench.drag(handle, handle + egui::vec2(-13.5, 27.0), PICTURE);
    bench.settle();
    let look = stored(&drawn_shape(&bench), SHAPE_EFFECT);
    assert_eq!(look.get(SHAPE_CORNER_RADIUS), Some(&500));
}

#[test]
fn a_parented_arrow_turns_around_the_end_that_stays() {
    let mut bench = carried(ShapeKind::ARROW);
    let middle = image().center() + egui::vec2(160.0, 0.0);
    let end = middle + egui::vec2(0.0, 135.0);
    let start = middle - egui::vec2(0.0, 135.0);
    bench.drag(end, start - egui::vec2(135.0, 0.0), PICTURE);
    bench.settle();
    let arrow = drawn_shape(&bench);
    let place = stored(&arrow, "transform");
    assert_eq!(place.get(TURN), Some(&9_000));
    assert_eq!(stored(&arrow, SHAPE_EFFECT)[SHAPE_WIDTH], 5_000);
    assert_eq!([place[X], place[Y]], [-1_406, 2_500]);
}

fn collapse_parent(bench: &mut Bench) {
    bench.app.send_operation(Operation::SetClipParent {
        clip: SHAPE,
        parent: Some(PLATE),
        keep_at: None,
        offset: Some(kinewright_core::ParentOffset {
            turn: [1, 0, 0, 1],
            shift: [0; 2],
        }),
    });
    bench.settle();
    assert_eq!(drawn_shape(bench).parent_clip(), Some(PLATE));
}

#[test]
fn a_collapsed_parent_leaves_no_shape_to_drag() {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
    collapse_parent(&mut bench);
    let before = bench.document();
    let from = image().center();
    bench.drag(from, from + egui::vec2(25.0, 0.0), PICTURE);
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

#[test]
fn a_collapsed_parent_ends_a_drag_in_progress() {
    let mut bench = carried(ShapeKind::Rectangle);
    let from = image().center() + egui::vec2(160.0, 0.0);
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    bench.frame(vec![button(from, true)], PICTURE);
    let to = from + egui::vec2(0.0, 24.0);
    bench.frame(vec![egui::Event::PointerMoved(to)], PICTURE);
    bench.settle();
    assert_eq!(stored(&drawn_shape(&bench), "transform")[X], 250);
    collapse_parent(&mut bench);
    let further = to + egui::vec2(0.0, 24.0);
    bench.frame(vec![egui::Event::PointerMoved(further)], PICTURE);
    bench.frame(vec![button(further, false)], PICTURE);
    bench.settle();
    assert_eq!(stored(&drawn_shape(&bench), "transform")[X], 250);
}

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
    assert!(bench.app.generated_on_picture().is_some());
    for at in [19, 80] {
        bench.app.focused_mut().position = TimeCode(at);
        assert!(bench.app.generated_on_picture().is_none(), "{at}");
    }
    // The plate is not a shape.
    let session = bench.app.focused_mut();
    session.position = TimeCode(30);
    session.selected_clip = Some(crate::shapes_ui::tests::PLATE);
    assert!(bench.app.generated_on_picture().is_none());
}

/// Press on a side of a box and pull it half way.
fn half_pulled() -> (Bench, egui::Pos2) {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
    let from = spot(&bench, Grip::Side([1.0, 0.0]));
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    bench.frame(vec![button(from, true)], PICTURE);
    let to = from + egui::vec2(18.0, 0.0);
    bench.frame(vec![egui::Event::PointerMoved(to)], PICTURE);
    bench.settle();
    assert!(bench.app.focused().shapes.drag.is_some());
    (bench, from)
}

/// Every way to let go of a handle before the button is up.
#[test]
fn a_handle_is_let_go() {
    type End = fn(&mut Bench);
    let escape = |modifiers| egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    let gone = |bench: &mut Bench| {
        bench
            .app
            .send_operation(Operation::DeleteClip { clip: SHAPE });
        bench.settle();
    };
    let tick: crate::graphic_copy_ui::tests::Draw = |app, ui| app.end_shape_gestures(ui.ctx());
    let another: End = |bench| {
        bench.app.new_project();
        assert_eq!(bench.app.focused_project, 1, "{}", bench.app.status);
    };
    for what in [
        "escape",
        "shift escape",
        "window",
        "picture",
        "clip",
        "project",
    ] {
        let (mut bench, from) = half_pulled();
        let width = |bench: &Bench| {
            let clip = bench.app.projects[0].document.clip(SHAPE).cloned();
            clip.map(|clip| stored(&clip, SHAPE_EFFECT)[SHAPE_WIDTH])
        };
        match what {
            "escape" => bench.frame(vec![escape(egui::Modifiers::NONE)], PICTURE),
            "shift escape" => bench.frame(vec![escape(egui::Modifiers::SHIFT)], PICTURE),
            "window" => bench.frame(vec![egui::Event::WindowFocused(false)], PICTURE),
            "picture" => {
                bench.frame(Vec::new(), tick);
                bench.frame(Vec::new(), tick);
            }
            "clip" => gone(&mut bench),
            _ => another(&mut bench),
        }
        bench.frame(Vec::new(), PICTURE);
        assert!(bench.app.projects[0].shapes.drag.is_none(), "{what}");
        let held = width(&bench);
        assert_eq!(held.is_some(), what != "clip");
        let to = from + egui::vec2(90.0, 0.0);
        bench.frame(vec![egui::Event::PointerMoved(to)], PICTURE);
        bench.frame(vec![button(to, false)], PICTURE);
        bench.settle();
        assert_eq!(width(&bench), held, "{what}");
    }
}

/// The key goes on the frame that was on screen when the button went down.
#[test]
fn a_handle_holds_the_picture_at_the_frame_of_the_press() {
    let mut bench = bench(ShapeKind::Rectangle, &BOX, &[]);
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
    bench.app.playing = true;
    let from = spot(&bench, Grip::Side([1.0, 0.0]));
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    bench.frame(vec![button(from, true)], PICTURE);
    assert!(!bench.app.playing);
    bench.app.focused_mut().position = TimeCode(33);
    let to = from + egui::vec2(36.0, 0.0);
    bench.frame(vec![egui::Event::PointerMoved(to)], PICTURE);
    bench.frame(vec![button(to, false)], PICTURE);
    bench.settle();
    let clip = drawn_shape(&bench);
    let keys: Vec<_> = (shape_effect(&clip).unwrap().keyframes[SHAPE_WIDTH]
        .keyframes
        .iter())
    .map(|key| (key.at.0, key.value))
    .collect();
    assert_eq!(keys, [(0, 4_000), (10, 6_500), (40, 6_000)]);
}

/// A side or an end stops where the shape can grow no longer, and the other one
/// stays even then.
#[test]
fn the_other_side_stays_at_the_longest_length() {
    let look = [(SHAPE_WIDTH, 99_000), (SHAPE_HEIGHT, 3_000)];
    let small = [("scale_percent", 5)];
    for (kind, grip, across) in [
        (
            ShapeKind::Rectangle,
            Grip::Side([1.0, 0.0]),
            Grip::Side([-1.0, 0.0]),
        ),
        (ShapeKind::ARROW, Grip::End(1.0), Grip::End(-1.0)),
    ] {
        let mut bench = bench(kind, &look, &small);
        let fixed = spot(&bench, across);
        pull(&mut bench, grip, egui::vec2(60.0, 0.0));
        assert_eq!(
            stored(&drawn_shape(&bench), SHAPE_EFFECT)[SHAPE_WIDTH],
            100_000
        );
        near(spot(&bench, across), fixed);
    }
}

#[test]
fn the_round_handle_keeps_off_the_corner_of_a_squeezed_shape() {
    let look = [(SHAPE_WIDTH, 9_000), (SHAPE_HEIGHT, 9_000)];
    let bench = bench(ShapeKind::Rectangle, &look, &[("scale_y_percent", 20)]);
    let corner = spot(&bench, Grip::Side([-1.0, -1.0]));
    near(
        spot(&bench, Grip::Radius),
        corner + egui::Vec2::splat(RADIUS_INSET),
    );
}

/// The handle stops at the largest radius that is drawn: for a triangle this is
/// the circle that touches all three sides.
#[test]
fn the_round_handle_of_a_triangle_stops_at_the_largest_circle() {
    let triangle = ShapeKind::Polygon { sides: 3 };
    let look = [(SHAPE_WIDTH, 6_000), (SHAPE_HEIGHT, 6_000)];
    let mut bench = bench(triangle, &look, &[]);
    pull(&mut bench, Grip::Radius, egui::vec2(0.0, 150.0));
    let radius = stored(&drawn_shape(&bench), SHAPE_EFFECT)[SHAPE_CORNER_RADIUS];
    // Twice the area over the way around.
    let side = 6_000.0_f64;
    let slanted = (side / 2.0).hypot(side);
    let largest = side * side / (side + 2.0 * slanted);
    assert!(
        (f64_from(radius) - largest).abs() <= 1.0,
        "{radius} {largest}"
    );
    near(
        spot(&bench, Grip::Radius),
        layout(&bench).placement.place(egui::vec2(
            0.0,
            layout(&bench).radius - layout(&bench).half.y,
        )),
    );
}

fn f64_from(value: i64) -> f64 {
    f64::from(i32::try_from(value).unwrap())
}

/// How near a line has to be is counted on screen, however it is scaled.
#[test]
fn a_line_is_held_as_near_at_every_scale() {
    for scale in [20, 100, 400] {
        let look = [(SHAPE_WIDTH, 200_000 / scale)];
        let bench = bench(ShapeKind::ARROW, &look, &[("scale_percent", scale)]);
        let layout = layout(&bench);
        for (away, held) in [(0.0, true), (9.0, true), (12.0, false), (30.0, false)] {
            let spot = layout.placement.middle + egui::vec2(0.0, away);
            let grip = held.then_some(Grip::Body);
            assert_eq!(layout.grip_at(spot), grip, "{scale} {away}");
        }
    }
}

#[test]
fn a_handle_stops_where_the_button_came_up() {
    let mut bench = bench(ShapeKind::Ellipse, &BOX, &[]);
    let from = image().center();
    let to = from + egui::vec2(64.0, 36.0);
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    bench.frame(vec![button(from, true)], PICTURE);
    bench.frame(
        vec![egui::Event::PointerMoved(from + egui::vec2(35.0, 0.0))],
        PICTURE,
    );
    bench.frame(
        vec![button(to, false), egui::Event::PointerMoved(from)],
        PICTURE,
    );
    bench.settle();
    near(layout(&bench).seen(egui::Vec2::ZERO), to);
}
