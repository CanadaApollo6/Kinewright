use std::sync::Arc;

use kinewright_core::{
    AutomationCurve, ClipContent, Document, Keyframe, KeyframeInterpolation, ShapeKind,
};

use super::*;
use crate::{
    graphic_copy_ui::tests::{Bench, Draw, button},
    inspector_ui::clip_playhead_local,
    shape_handles::tests::{LOOK, SHAPE, bench as on_picture},
};

/// The shape controls of the selected clip.
const SECTION: Draw = |app, ui| {
    let document = Arc::clone(app.focused().view());
    let clip = document.clip(SHAPE).expect("the shape");
    let ClipContent::Shape(kind) = clip.content else {
        panic!("not a shape");
    };
    let at = clip_playhead_local(clip, app.focused().position);
    let duration = document.clip_duration(clip).unwrap();
    let mut pending = InspectorEdits::default();
    shape_section(ui, clip, kind, at, duration, &mut pending);
    app.submit_inspector_edits(pending);
};

/// A shape at its tenth frame.
fn bench(kind: ShapeKind, look: &[(&str, i64)]) -> Bench {
    let mut bench = on_picture(kind, look, &[]);
    bench.screen.y = 1_600.0;
    bench
}

fn key_channel(bench: &mut Bench, name: &str, keys: &[(i64, i64)]) {
    key_channel_with_easing(bench, name, keys, KeyframeInterpolation::Linear);
}

fn key_channel_with_easing(
    bench: &mut Bench,
    name: &str,
    keys: &[(i64, i64)],
    interpolation: KeyframeInterpolation,
) {
    let curve = AutomationCurve {
        keyframes: (keys.iter())
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    };
    bench.app.send_operation(Operation::SetEffectKeyframes {
        clip: SHAPE,
        effect: LOOK,
        name: name.to_owned(),
        curve,
    });
    bench.settle();
}

/// Drag in many small steps, with the project catching up after each.
fn drag_slowly(bench: &mut Bench, from: egui::Pos2, by: egui::Vec2) {
    bench.frame(vec![egui::Event::PointerMoved(from)], SECTION);
    bench.frame(vec![button(from, true)], SECTION);
    for step in 1..=10_u8 {
        let to = from + by * f32::from(step) / 10.0;
        bench.frame(vec![egui::Event::PointerMoved(to)], SECTION);
        bench.settle();
    }
    bench.frame(vec![button(from + by, false)], SECTION);
    bench.settle();
}

fn click(bench: &mut Bench, at: egui::Pos2) {
    bench.drag(at, at, SECTION);
    bench.settle();
    for _ in 0..3 {
        bench.frame(Vec::new(), SECTION);
    }
}

fn nth(bench: &Bench, name: &str, index: usize) -> egui::Pos2 {
    bench.rects(name)[index].center()
}

fn look(document: &Document) -> &Effect {
    shape_effect(document.clip(SHAPE).unwrap()).unwrap()
}

/// The fill at these frames.
fn fills(bench: &Bench, frames: &[i64]) -> Vec<[i64; 3]> {
    let document = bench.document();
    let look = look(&document);
    (frames.iter())
        .map(|at| {
            SHAPE_FILL.map(|name| {
                look.integer_parameter_at(name, TimeCode(*at))
                    .unwrap_or(255)
            })
        })
        .collect()
}

/// The frames of the keys on each channel of the fill.
fn key_frames(bench: &Bench) -> [Vec<i64>; 3] {
    let document = bench.document();
    SHAPE_FILL.map(|name| {
        (look(&document).keyframes.get(name))
            .map(|curve| curve.keyframes.iter().map(|key| key.at.0).collect())
            .unwrap_or_default()
    })
}

/// Choose a colour in the picker: open it and press on its field of shades.
fn pick(bench: &mut Bench, name: &str) {
    bench.press(name, SECTION);
    for _ in 0..3 {
        bench.frame(Vec::new(), SECTION);
    }
    let swatch = bench.rect(name).unwrap();
    click(bench, swatch.left_bottom() + egui::vec2(50.0, 130.0));
}

#[test]
fn shares_read_and_parse_as_percentages() {
    assert_eq!(percent(4_000.0), "40 %");
    assert_eq!(percent(125.0), "1.25 %");
    for (text, stored) in [("40 %", 4_000.0), (" 1.25%", 125.0), ("7", 700.0)] {
        assert_eq!(parsed_percent(text), Some(stored));
    }
    assert_eq!(parsed_percent("wide"), None);
}

#[test]
fn choosing_polygon_sets_six_sides_without_editing_the_number() {
    let mut bench = bench(ShapeKind::Rectangle, &[]);
    let before = bench.document();
    bench.press("Shape", SECTION);
    bench.press("Polygon", SECTION);
    bench.settle();
    assert_eq!(
        bench.document().clip(SHAPE).unwrap().content,
        ClipContent::Shape(ShapeKind::Polygon { sides: 6 })
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

#[test]
fn a_drag_on_the_number_of_sides_is_one_step_to_undo() {
    let mut bench = bench(ShapeKind::Polygon { sides: 3 }, &[]);
    bench.frame(Vec::new(), SECTION);
    let before = bench.document();
    let sides = bench.rect("shape_sides").unwrap().center();
    drag_slowly(&mut bench, sides, egui::vec2(120.0, 0.0));
    let after = bench.document().clip(SHAPE).unwrap().content.clone();
    let ClipContent::Shape(ShapeKind::Polygon { sides }) = after else {
        panic!("{after:?}");
    };
    assert!(sides > 5, "{sides}");
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

/// Only the green of the fill has keys, as a request can leave it.
#[test]
fn a_colour_with_keys_on_one_channel_changes_at_the_playhead_only() {
    let mut bench = bench(
        ShapeKind::Rectangle,
        &[("fill_red", 100), ("fill_blue", 30)],
    );
    bench.frame(Vec::new(), SECTION);
    assert!(!bench.shows("KEYFRAMED"));
    key_channel(&mut bench, SHAPE_FILL[1], &[(0, 0), (40, 200)]);
    bench.frame(Vec::new(), SECTION);
    assert!(bench.shows("KEYFRAMED"));
    let before = fills(&bench, &[0, 10, 40, 59]);

    let document = bench.document();
    pick(&mut bench, "Fill");
    assert_eq!(key_frames(&bench), [(); 3].map(|()| vec![0, 10, 40]));
    let after = fills(&bench, &[0, 10, 40, 59]);
    assert_ne!(after[1], before[1]);
    for frame in [0, 2, 3] {
        assert_eq!(after[frame], before[frame], "{frame}");
    }
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *document);
}

#[test]
fn picking_a_key_colour_preserves_channel_easing_during_playback() {
    let mut bench = bench(ShapeKind::Rectangle, &[("fill_blue", 30)]);
    key_channel(&mut bench, SHAPE_FILL[0], &[(0, 250), (40, 0)]);
    key_channel_with_easing(
        &mut bench,
        SHAPE_FILL[1],
        &[(0, 10), (40, 250)],
        KeyframeInterpolation::Hold,
    );
    let before = bench.document();
    pick(&mut bench, "color_key_value");
    let document = bench.document();
    let clip = document.clip(SHAPE).unwrap();
    let fill = |at| ShapeLook::at(clip, TimeCode(at)).fill;
    let picked = fill(0);
    assert_ne!(
        picked,
        ShapeLook::at(before.clip(SHAPE).unwrap(), TimeCode(0)).fill
    );
    assert_eq!(
        fill(40),
        SolidColor {
            r: 0,
            g: 250,
            b: 30
        }
    );
    let middle = fill(20);
    assert_eq!(middle.g, picked.g, "green should hold until frame 40");
    assert_eq!(middle.r, picked.r / 2, "red should interpolate linearly");
    assert_eq!(key_frames(&bench), [(); 3].map(|()| vec![0, 40]));
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

/// The three channels of a colour move, ease and go together.
#[test]
fn the_keys_of_a_colour_are_edited_as_one_for_each_frame() {
    let mut bench = bench(ShapeKind::Rectangle, &[]);
    for (name, middle) in SHAPE_FILL.into_iter().zip([10, 20, 30]) {
        key_channel(&mut bench, name, &[(0, 250), (20, middle), (40, 90)]);
    }
    // A key of its own, where the others have none.
    key_channel(
        &mut bench,
        SHAPE_FILL[1],
        &[(0, 250), (20, 20), (30, 60), (40, 90)],
    );
    bench.frame(Vec::new(), SECTION);
    for name in ["color_key_frame", "color_key_value", "color_key_remove"] {
        assert_eq!(bench.rects(name).len(), 4, "{name}");
    }

    let before = bench.document();
    let second = nth(&bench, "color_key_frame", 1);
    drag_slowly(&mut bench, second, egui::vec2(-30.0, 0.0));
    let frames = key_frames(&bench);
    let moved = frames[0][1];
    assert!((1..20).contains(&moved), "{frames:?}");
    assert_eq!(frames, [(); 3].map(|()| vec![0, moved, 30, 40]));
    assert_eq!(
        fills(&bench, &[0, moved, 30, 40]),
        [[250; 3], [10, 20, 30], [50, 60, 60], [90; 3]]
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before, "one drag is one step");

    bench.frame(Vec::new(), SECTION);
    let easing = nth(&bench, "keyframe_row_easing", 1);
    click(&mut bench, easing);
    let hold = nth(&bench, "Hold", 0);
    click(&mut bench, hold);
    let document = bench.document();
    for name in SHAPE_FILL {
        let key = look(&document).keyframes[name].keyframes[1];
        assert_eq!(
            (key.at, key.interpolation),
            (TimeCode(20), KeyframeInterpolation::Hold),
            "{name}"
        );
    }

    assert_eq!(fills(&bench, &[25]), [[10, 20, 30]]);

    for left in [vec![0, 30, 40], vec![0, 40]] {
        let second = nth(&bench, "color_key_remove", 1);
        click(&mut bench, second);
        assert_eq!(key_frames(&bench), [(); 3].map(|()| left.clone()));
    }
    bench.press(SHAPE_FILL[1], SECTION);
    bench.settle();
    assert_eq!(key_frames(&bench), [(); 3].map(|()| Vec::<i64>::new()));
}

#[test]
fn a_colour_without_keys_stays_without() {
    let mut bench = bench(ShapeKind::ARROW, &[]);
    pick(&mut bench, "Colour");
    let document = bench.document();
    let look = look(&document);
    assert!(look.keyframes.is_empty());
    assert!(
        SHAPE_OUTLINE
            .iter()
            .any(|name| look.parameters.contains_key(*name)),
        "{look:?}"
    );
    // The picker is still open over the button.
    click(&mut bench, egui::pos2(5.0, 1_590.0));
    // The first key takes the whole colour.
    bench.press(SHAPE_OUTLINE[0], SECTION);
    bench.settle();
    let document = bench.document();
    let look = shape_effect(document.clip(SHAPE).unwrap()).unwrap();
    for name in SHAPE_OUTLINE {
        assert_eq!(look.keyframes[name].keyframes[0].at, TimeCode(10));
    }
}

#[test]
fn picking_a_row_colour_keeps_the_hold_across_another_channels_key() {
    let mut bench = bench(ShapeKind::Rectangle, &[("fill_blue", 30)]);
    key_channel(&mut bench, SHAPE_FILL[0], &[(0, 250), (20, 120), (40, 0)]);
    key_channel_with_easing(
        &mut bench,
        SHAPE_FILL[1],
        &[(0, 10), (40, 250)],
        KeyframeInterpolation::Hold,
    );
    let before = bench.document();
    pick(&mut bench, "color_key_value");
    let document = bench.document();
    let clip = document.clip(SHAPE).unwrap();
    let fill = |at| ShapeLook::at(clip, TimeCode(at)).fill;
    assert_ne!(
        fill(0),
        ShapeLook::at(before.clip(SHAPE).unwrap(), TimeCode(0)).fill
    );
    assert_ne!(fill(0).g, 10);
    assert_eq!(fill(20).g, 10, "keep the colour of the existing row");
    assert_eq!(fill(30).g, 10, "hold green up to its own next key");
    assert_eq!(fill(40).g, 250);
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

#[test]
fn changing_only_red_keeps_the_green_ease_intact() {
    let mut bench = bench(ShapeKind::Rectangle, &[("fill_blue", 30)]);
    key_channel(&mut bench, SHAPE_FILL[0], &[(0, 10), (20, 50), (40, 250)]);
    key_channel_with_easing(
        &mut bench,
        SHAPE_FILL[1],
        &[(0, 0), (40, 160)],
        KeyframeInterpolation::EaseIn,
    );
    let before = bench.document();
    let keys = ColorKeys {
        clip: before.clip(SHAPE).unwrap(),
        effect: look(&before),
        names: SHAPE_FILL,
        duration: TimeCode(60),
    };
    let green = u8::try_from(fills(&bench, &[20])[0][1]).unwrap();
    let (operations, _) = keys.with_key(TimeCode(20), Some([100, green, 30]));
    bench.app.send_operations(operations);
    bench.settle();
    assert_eq!(fills(&bench, &[20, 30]), [[100, 40, 30], [175, 90, 30]]);
    assert_eq!(
        look(&bench.document()).keyframes[SHAPE_FILL[1]],
        look(&before).keyframes[SHAPE_FILL[1]]
    );
}

#[test]
fn an_easing_change_belongs_to_the_key_on_that_row() {
    let mut bench = bench(ShapeKind::Rectangle, &[]);
    key_channel_with_easing(
        &mut bench,
        SHAPE_FILL[0],
        &[(0, 10), (40, 160)],
        KeyframeInterpolation::Hold,
    );
    key_channel(&mut bench, SHAPE_FILL[1], &[(0, 10), (20, 50), (40, 250)]);
    bench.frame(Vec::new(), SECTION);
    let easing = nth(&bench, "keyframe_row_easing", 1);
    click(&mut bench, easing);
    let hold = nth(&bench, "Hold", 0);
    click(&mut bench, hold);
    assert_eq!(fills(&bench, &[30])[0][1], 50);
}

fn sparse_fill(green: &[(i64, i64)]) -> Bench {
    let mut bench = bench(ShapeKind::Rectangle, &[("fill_blue", 0)]);
    key_channel(&mut bench, SHAPE_FILL[0], &[(20, 100)]);
    key_channel_with_easing(
        &mut bench,
        SHAPE_FILL[1],
        green,
        KeyframeInterpolation::EaseIn,
    );
    bench.app.focused_mut().position = TimeCode(20);
    bench.frame(Vec::new(), SECTION);
    bench
}

#[test]
fn adding_a_colour_key_after_an_ease_keeps_the_earlier_segment() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160)]);
    bench.app.focused_mut().position = TimeCode(70);
    bench.press(SHAPE_FILL[0], SECTION);
    bench.settle();
    assert_eq!(fills(&bench, &[30])[0][1], 90);
    assert_eq!(key_frames(&bench)[1], [0, 40, 50]);
    assert!(key_frames(&bench).iter().all(|keys| keys.contains(&50)));
}

#[test]
fn editing_a_later_colour_row_keeps_the_earlier_segment() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160), (50, 200)]);
    let swatch = bench.rects("color_key_value")[3];
    click(&mut bench, swatch.center());
    click(&mut bench, swatch.left_bottom() + egui::vec2(50.0, 130.0));
    assert_ne!(fills(&bench, &[50])[0][1], 200);
    assert_eq!(fills(&bench, &[30])[0][1], 90);
    assert_eq!(key_frames(&bench)[1], [0, 40, 50]);
}

#[test]
fn moving_a_later_colour_row_keeps_the_earlier_segment() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160), (50, 200)]);
    let frame = nth(&bench, "color_key_frame", 3);
    drag_slowly(&mut bench, frame, egui::vec2(10.0, 0.0));
    assert!(*key_frames(&bench)[1].last().unwrap() > 50);
    assert_eq!(fills(&bench, &[30])[0][1], 90);
}

fn drag_to_pink(bench: &mut Bench, name: &str) -> egui::Pos2 {
    let swatch = bench.rect(name).unwrap();
    click(bench, swatch.center());
    let shade = swatch.left_bottom() + egui::vec2(50.0, 130.0);
    bench.frame(vec![egui::Event::PointerMoved(shade)], SECTION);
    bench.frame(vec![button(shade, true)], SECTION);
    bench.frame(
        vec![egui::Event::PointerMoved(shade + egui::vec2(15.0, 0.0))],
        SECTION,
    );
    bench.settle();
    assert_ne!(fills(bench, &[0])[0][1], 0, "{name}");
    assert_eq!(fills(bench, &[20])[0][1], 40, "{name}");
    shade
}

#[test]
fn a_picker_drag_that_returns_green_to_zero_keeps_its_ease() {
    for name in ["color_key_value", "Fill"] {
        let mut bench = sparse_fill(&[(0, 0), (40, 160)]);
        let before = bench.document();
        let shade = drag_to_pink(&mut bench, name);
        let red = shade + egui::vec2(300.0, 20.0);
        bench.frame(vec![button(red, false)], SECTION);
        bench.settle();
        let [r, g, b] = fills(&bench, &[0])[0];
        assert_ne!(r, 100, "{name}");
        assert_eq!([g, b], [0, 0], "{name}");
        assert_eq!(fills(&bench, &[30])[0][1], 90, "{name}");
        assert_eq!(key_frames(&bench)[1], [0, 40], "{name}");
        bench.app.undo();
        bench.settle();
        assert_eq!(*bench.document(), *before, "{name}");
    }
}

#[test]
fn changing_the_outgoing_easing_keeps_the_incoming_ease() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160), (50, 200)]);
    let easing = nth(&bench, "keyframe_row_easing", 2);
    click(&mut bench, easing);
    let hold = nth(&bench, "Hold", 0);
    click(&mut bench, hold);
    assert_eq!(fills(&bench, &[45])[0][1], 160);
    assert_eq!(fills(&bench, &[30])[0][1], 90);
    assert_eq!(key_frames(&bench)[1], [0, 40, 50]);
}

#[test]
fn releasing_the_picker_keeps_other_edits_made_during_the_drag() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160)]);
    let shade = drag_to_pink(&mut bench, "Fill");
    let r = fills(&bench, &[0])[0][0];
    key_channel(&mut bench, SHAPE_FILL[0], &[(0, r), (20, 88)]);
    let before_release = bench.document();
    bench.frame(
        vec![button(shade + egui::vec2(300.0, 20.0), false)],
        SECTION,
    );
    bench.settle();
    assert_eq!(fills(&bench, &[20])[0], [88, 40, 0]);
    assert_eq!(fills(&bench, &[30])[0][1], 90);
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before_release);
}

#[test]
fn releasing_on_the_displayed_colour_supersedes_a_queued_picker_change() {
    let mut bench = sparse_fill(&[(0, 0), (40, 160)]);
    let before = bench.document();
    let shade = drag_to_pink(&mut bench, "Fill");
    let red = shade + egui::vec2(300.0, 20.0);
    bench.frame(vec![egui::Event::PointerMoved(red)], SECTION);
    bench.settle();
    let displayed = bench.document();
    assert_eq!(fills(&bench, &[0])[0][1], 0);

    bench.frame(vec![egui::Event::PointerMoved(shade)], SECTION);
    bench.frame(vec![button(red, false)], SECTION);
    bench.settle();
    assert_eq!(*bench.document(), *displayed);
    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

#[test]
fn typing_the_same_colour_frame_does_not_split_an_ease() {
    for text in ["21", "020", "22"] {
        let mut bench = sparse_fill(&[(0, 0), (40, 160)]);
        if text == "22" {
            key_channel(&mut bench, SHAPE_FILL[2], &[(20, 10), (21, 11)]);
        }
        let before = bench.document();
        let frame = nth(&bench, "color_key_frame", 1);
        click(&mut bench, frame);
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        bench.frame(
            vec![
                press(egui::Key::A, egui::Modifiers::COMMAND),
                egui::Event::Text(text.into()),
            ],
            SECTION,
        );
        bench.frame(
            vec![press(egui::Key::Enter, egui::Modifiers::NONE)],
            SECTION,
        );
        bench.settle();
        if text == "21" {
            assert!(key_frames(&bench)[0].contains(&21));
        } else {
            assert_eq!(fills(&bench, &[30])[0][1], 90);
            assert_eq!(*before, *bench.document());
        }
    }
}
