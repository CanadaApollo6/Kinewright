use kinewright_core::{
    Clip, ClipContent, ClipId, CompositeId, MatteChannel, Operation, Rational, SolidColor, TrackId,
    TrackMatte,
};

use super::*;
use crate::{
    graphic_copy_ui::tests::{Bench, Draw},
    timeline_ui::empty_track,
};

pub(crate) const PLATE: ClipId = ClipId(1);
const BASE: TrackId = TrackId(1);

/// A 1920 by 1080 project with one solid for a hundred frames.
pub(crate) fn project() -> Document {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1920, 1080),
        ..Document::default()
    };
    for operation in [
        Operation::AddTrack {
            track: empty_track(BASE, TrackKind::Video),
        },
        Operation::AddSolidClip {
            track: BASE,
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(100),
            color: SolidColor {
                r: 20,
                g: 60,
                b: 90,
            },
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    document
}

/// Where the picture is on screen.
pub(crate) fn image() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(50.0, 50.0), egui::vec2(640.0, 360.0))
}

/// What the Program viewer does with a shape.
pub(crate) const PICTURE: Draw = |app, ui| {
    let response = ui.allocate_rect(ui.max_rect(), egui::Sense::click_and_drag());
    if let Some(shape) = app.shape_on_picture().filter(|_| !app.drawing_a_shape()) {
        app.handle_shape_drag(ui, &response, image(), &shape);
    }
    app.draw_shape_on_picture(ui, &response, image());
};
const MENU: Draw = |app, ui| app.shape_menu(ui);

fn bench() -> Bench {
    let mut bench = Bench::on(project());
    bench.app.focused_mut().position = TimeCode(10);
    bench
}

pub(crate) fn drawn_shape(bench: &Bench) -> Clip {
    let selected = bench.app.focused().selected_clip.expect("it is selected");
    bench.app.focused().view().clip(selected).unwrap().clone()
}

/// The stored values of one of a clip's effects, by name.
pub(crate) fn stored(clip: &Clip, effect: &str) -> BTreeMap<String, i64> {
    let effect = (clip.effects.iter())
        .find(|held| held.name == effect)
        .expect("the effect");
    (effect.parameters.iter())
        .map(|(name, value)| match value {
            ParamValue::Integer(value) => (name.clone(), *value),
            _ => panic!("{name} is not a number"),
        })
        .collect()
}

fn values(pairs: &[(&str, i64)]) -> BTreeMap<String, i64> {
    (pairs.iter())
        .map(|(name, value)| ((*name).to_owned(), *value))
        .collect()
}

#[test]
fn a_shape_is_drawn_where_the_pointer_drags_and_is_one_step_to_undo() {
    let mut bench = bench();
    let before = bench.document();
    bench.app.focused_mut().shapes.tool = Some(ShapeTool::Ellipse);
    let middle = image().center();
    bench.drag(
        middle + egui::vec2(-36.0, 18.0),
        middle + egui::vec2(108.0, 90.0),
        PICTURE,
    );
    bench.settle();
    assert!(!bench.app.drawing_a_shape(), "one drag draws one shape");
    let shape = drawn_shape(&bench);
    assert_eq!(shape.content, ClipContent::Shape(ShapeKind::Ellipse));
    assert_eq!(shape.timeline_start, TimeCode(10));
    let document = bench.document();
    assert_eq!(document.clip_duration(&shape).unwrap(), TimeCode(60));
    assert_eq!(document.tracks.len(), 2, "the plate's track is taken");
    assert_eq!(document.tracks[1].clips[0].id, shape.id);
    // 144 by 72 points of a picture 360 high, 36 right of the middle and 54 down.
    let size = [
        ("width_basis_points", 4_000),
        ("height_basis_points", 2_000),
    ];
    assert_eq!(stored(&shape, SHAPE_EFFECT), values(&size));
    let place = [("x_basis_points", 563), ("y_basis_points", 1_500)];
    assert_eq!(stored(&shape, "transform"), values(&place));

    bench.app.undo();
    bench.settle();
    assert_eq!(*bench.document(), *before);
}

#[test]
fn an_arrow_points_the_way_it_was_drawn() {
    let mut bench = bench();
    bench.app.focused_mut().shapes.tool = Some(ShapeTool::Arrow);
    let middle = image().center();
    bench.drag(
        middle,
        middle + egui::Vec2::angled(-3.0 * std::f32::consts::FRAC_PI_4) * 90.0,
        PICTURE,
    );
    bench.settle();
    let shape = drawn_shape(&bench);
    assert_eq!(shape.content, ClipContent::Shape(ShapeKind::ARROW));
    assert_eq!(
        stored(&shape, SHAPE_EFFECT),
        values(&[("width_basis_points", 2_500)])
    );
    let turn = stored(&shape, "transform")["rotation_centidegrees"];
    assert_eq!(turn, -13_500);
}

#[test]
fn a_click_places_a_shape_and_escape_puts_the_tool_away() {
    let mut bench = bench();
    let shapes = |bench: &Bench| bench.document().tracks.len() - 1;
    bench.app.focused_mut().shapes.tool = Some(ShapeTool::Polygon);
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![escape], PICTURE);
    let at = image().center() + egui::vec2(64.0, 0.0);
    bench.drag(at, at, PICTURE);
    bench.settle();
    assert_eq!(shapes(&bench), 0);

    bench.app.focused_mut().shapes.tool = Some(ShapeTool::Polygon);
    bench.drag(at, at, PICTURE);
    bench.settle();
    assert_eq!(shapes(&bench), 1);
    let shape = drawn_shape(&bench);
    assert_eq!(stored(&shape, "transform")["x_basis_points"], 1_000);
    assert_eq!(stored(&shape, SHAPE_EFFECT)["width_basis_points"], PLACED);
}

/// With no picture to draw on, the menu adds the shape in the middle.
#[test]
fn the_menu_offers_every_shape() {
    let mut bench = bench();
    assert!(bench.app.program_picture().is_none());
    for (index, tool) in ShapeTool::ALL.into_iter().enumerate() {
        bench.press("timeline_add_shape", MENU);
        bench.press(tool.label(), MENU);
        bench.settle();
        let shape = drawn_shape(&bench);
        assert_eq!(shape.content, ClipContent::Shape(tool.kind()), "{tool:?}");
        assert_eq!(bench.document().tracks.len(), 2 + index, "{tool:?}");
        let rounded = stored(&shape, SHAPE_EFFECT).contains_key(SHAPE_CORNER_RADIUS);
        assert_eq!(rounded, tool == ShapeTool::RoundedRectangle);
    }
}

#[test]
fn a_shape_goes_on_the_top_track_only_when_that_is_free() {
    let mut document = project();
    let drawn = Drawn::placed(image().center(), image());
    let track_at = |document: &Document, at: i64| {
        let plan = add_shape(document, ShapeTool::Rectangle, drawn, TimeCode(at)).unwrap();
        let mut after = document.clone();
        for operation in &plan.operations {
            operation.apply(&mut after).unwrap();
        }
        let holds = |id| {
            after
                .tracks
                .iter()
                .find(|t| t.clips.iter().any(|c| c.id == id))
        };
        (holds(plan.clips[0]).unwrap().id, plan.new_tracks.len())
    };
    assert_eq!(track_at(&document, 100), (BASE, 0));
    assert_eq!(track_at(&document, 99), (TrackId(2), 1));
    // A track that shapes the plate is not free, though nothing is on it.
    let matte = empty_track(TrackId(2), TrackKind::Video);
    Operation::AddTrack { track: matte }
        .apply(&mut document)
        .unwrap();
    assert_eq!(track_at(&document, 99), (TrackId(2), 0));
    let matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    });
    Operation::SetClipTrackMatte { clip: PLATE, matte }
        .apply(&mut document)
        .unwrap();
    assert_eq!(track_at(&document, 99), (TrackId(3), 1));
}

/// A shape drawn while a shot is open goes into that shot.
#[test]
fn a_shape_is_drawn_in_the_open_shot() {
    let mut document = project();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Plate".to_owned(),
        clips: vec![PLATE],
    }
    .apply(&mut document)
    .unwrap();
    let main = document.tracks.clone();
    let mut bench = Bench::on(document);
    bench.app.open_shot(CompositeId(1));
    bench.settle();
    bench.app.focused_mut().position = TimeCode(10);
    bench.app.focused_mut().shapes.tool = Some(ShapeTool::Rectangle);
    let middle = image().center();
    bench.drag(middle, middle + egui::vec2(90.0, 90.0), PICTURE);
    bench.settle();
    let document = bench.document();
    assert_eq!(document.tracks, main);
    let shot = document.composite(CompositeId(1)).unwrap();
    assert_eq!(shot.tracks.len(), 2);
    assert_eq!(
        shot.tracks[1].clips[0].content,
        ClipContent::Shape(ShapeKind::Rectangle)
    );
}

#[test]
fn shift_draws_even_sides_and_eighths_of_a_circle() {
    let from = image().center();
    let draw = |kind, to: egui::Vec2| Drawn::dragged(kind, from, from + to, true, image());
    let square = draw(ShapeKind::Rectangle, egui::vec2(-90.0, 36.0));
    assert_eq!(square.size, [2_500, 2_500]);
    assert_eq!(square.offset, position(egui::vec2(-45.0, 45.0), image()));
    let line = draw(ShapeKind::ARROW, egui::vec2(100.0, 8.0));
    assert_eq!(line.turn, 0);
    let line = draw(ShapeKind::ARROW, egui::vec2(-60.0, 52.0));
    assert_eq!(line.turn, 13_500);
    // A flat drag still leaves something to see.
    let flat = Drawn::dragged(
        ShapeKind::Rectangle,
        from,
        from + egui::vec2(90.0, 0.0),
        false,
        image(),
    );
    assert_eq!(flat.size, [2_500, LEAST]);
}
