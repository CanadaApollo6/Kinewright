use kinewright_core::{
    Clip, ClipContent, ClipId, CompositeId, MatteChannel, Operation, Rational, SolidColor, TrackId,
    TrackMatte,
};

use super::*;
use crate::{
    graphic_copy_ui::tests::{Bench, Draw, button},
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

pub(crate) fn effect(id: EffectId, name: &str, values: &[(&str, i64)]) -> Effect {
    Effect {
        id,
        name: name.to_owned(),
        parameters: values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

/// Where the picture is on screen.
pub(crate) fn image() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(50.0, 50.0), egui::vec2(640.0, 360.0))
}

/// What the Program viewer does with a shape, on a picture that is always in
/// the same place.
pub(crate) const PICTURE: Draw = |app, ui| {
    app.end_shape_gestures(ui.ctx());
    app.shapes_have_a_picture();
    let response = ui.allocate_rect(ui.max_rect(), egui::Sense::click_and_drag());
    if let Some(shape) = app
        .generated_on_picture()
        .filter(|_| !app.drawing_a_shape())
    {
        app.handle_layer_drag(ui, &response, image(), &shape);
    }
    app.draw_shape_on_picture(ui, &response, image());
};
const MENU: Draw = |app, ui| app.shape_menu(ui);
/// The viewer itself, after what every frame of the app does first.
const VIEWER: Draw = |app, ui| {
    app.end_shape_gestures(ui.ctx());
    app.program_viewer(ui, 460.0);
};

fn choose(bench: &mut Bench, tool: ShapeTool) {
    let session = bench.app.focused_mut();
    let timeline = session.open_timeline();
    session.shapes.take_up(tool, timeline);
}

/// A Program viewer with a picture, and where the picture is.
fn viewer() -> (Bench, egui::Rect) {
    let mut bench = bench();
    bench.show_picture([640, 360]);
    bench.frame(Vec::new(), VIEWER);
    let image = bench.rect("program_picture").expect("a picture");
    (bench, image)
}

fn escape(modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn shapes_in(document: &Document) -> usize {
    let shots = document.composites.iter().map(|shot| &shot.tracks);
    (shots.chain([&document.tracks]).flatten())
        .flat_map(|track| &track.clips)
        .filter(|clip| matches!(clip.content, ClipContent::Shape(_)))
        .count()
}

fn bench() -> Bench {
    let mut bench = Bench::on(project());
    bench.app.focused_mut().position = TimeCode(10);
    bench
}

pub(crate) fn drawn_shape(bench: &Bench) -> Clip {
    let selected = bench
        .app
        .focused()
        .selection
        .main()
        .expect("it is selected");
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

fn with_card(name: &str) -> Bench {
    let mut document = project();
    Operation::AddEffect {
        clip: PLATE,
        effect: effect(EffectId(1), name, &[]),
    }
    .apply(&mut document)
    .unwrap();
    let mut bench = Bench::on(document);
    let session = bench.app.focused_mut();
    session.select_clip(PLATE);
    session.position = TimeCode(10);
    bench.show_picture([640, 360]);
    bench
}

fn arm_rectangle(bench: &mut Bench) {
    bench.press("timeline_add_shape", MENU);
    bench.press("Rectangle", MENU);
    assert!(bench.app.drawing_a_shape());
}

fn open_card_tool(bench: &mut Bench) {
    let inspector = KinewrightApp::inspector_dock;
    let middle = egui::pos2(150.0, 180.0);
    bench.frame(vec![egui::Event::PointerMoved(middle)], inspector);
    let tool = bench.rect("viewer_tool").unwrap().center();
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, middle.y - tool.y),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![wheel], inspector);
    for _ in 0..12 {
        bench.frame(Vec::new(), inspector);
    }
    bench.press("viewer_tool", inspector);
    assert!(
        bench.app.matte_overlay.shows_clip_tool(),
        "tool was at {tool:?}, now at {:?}",
        bench.rect("viewer_tool")
    );
}

#[test]
fn mask_handles_take_the_next_drag_from_drawing() {
    let mut bench = with_card("mask");
    arm_rectangle(&mut bench);
    open_card_tool(&mut bench);
    bench.frame(Vec::new(), VIEWER);
    let image = bench.rect("program_picture").unwrap();
    let from = image.center();
    bench.drag(from, from + egui::vec2(image.width() / 10.0, 0.0), VIEWER);
    bench.settle();
    let document = bench.document();
    assert_eq!(shapes_in(&document), 0);
    let mask = stored(document.clip(PLATE).unwrap(), "mask");
    assert_eq!(mask["window0_center_x_basis_points"], 6_000);
}

#[test]
fn picking_a_colour_takes_the_next_click_from_drawing() {
    let mut bench = with_card("chroma_key");
    arm_rectangle(&mut bench);
    open_card_tool(&mut bench);
    assert!(bench.app.matte_overlay.picking());
    bench.frame(Vec::new(), VIEWER);
    let at = bench.rect("program_picture").unwrap().center();
    bench.drag(at, at, VIEWER);
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 0);
    assert!(!bench.app.drawing_a_shape());
}

#[test]
fn drawing_puts_the_inspectors_viewer_tool_away() {
    for name in ["mask", "chroma_key"] {
        let mut bench = with_card(name);
        open_card_tool(&mut bench);
        arm_rectangle(&mut bench);
        assert!(bench.app.focused().viewer_tool.is_none());
        assert!(!bench.app.matte_overlay.shows_clip_tool());
        bench.frame(Vec::new(), VIEWER);
        let at = bench.rect("program_picture").unwrap().center();
        bench.drag(at, at, VIEWER);
        bench.settle();
        assert_eq!(shapes_in(&bench.document()), 1);
    }
}

#[test]
fn a_shape_is_drawn_where_the_pointer_drags_and_is_one_step_to_undo() {
    let mut bench = bench();
    let before = bench.document();
    choose(&mut bench, ShapeTool::Ellipse);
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
    choose(&mut bench, ShapeTool::Arrow);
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
    choose(&mut bench, ShapeTool::Polygon);
    bench.frame(vec![escape(egui::Modifiers::NONE)], PICTURE);
    let at = image().center() + egui::vec2(64.0, 0.0);
    bench.drag(at, at, PICTURE);
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 0);

    choose(&mut bench, ShapeTool::Polygon);
    bench.drag(at, at, PICTURE);
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 1);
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
    choose(&mut bench, ShapeTool::Rectangle);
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

/// Every way to give up a shape that is being drawn, half way through the drag.
#[test]
fn a_shape_half_drawn_is_dropped() {
    type End = fn(&mut Bench);
    let ends: [(&str, End); 6] = [
        ("Escape", |bench| {
            bench.frame(vec![escape(egui::Modifiers::NONE)], VIEWER);
        }),
        ("Escape with Shift", |bench| {
            bench.frame(vec![escape(egui::Modifiers::SHIFT)], VIEWER);
        }),
        ("another window", |bench| {
            bench.frame(vec![egui::Event::WindowFocused(false)], VIEWER);
        }),
        ("no picture", |bench| {
            let picture = bench.app.texture.take();
            bench.frame(Vec::new(), VIEWER);
            bench.frame(Vec::new(), VIEWER);
            bench.app.texture = picture;
        }),
        ("another project", |bench| {
            bench.app.new_project();
            assert_eq!(bench.app.focused_project, 1, "{}", bench.app.status);
            bench.show_picture([640, 360]);
            bench.frame(Vec::new(), VIEWER);
            assert!(!bench.app.drawing_a_shape());
            bench.app.focus_project(0);
            bench.show_picture([640, 360]);
        }),
        ("another shot", |bench| {
            bench.app.open_shot(CompositeId(1));
            bench.settle();
            bench.show_picture([640, 360]);
        }),
    ];
    for (what, end) in ends {
        let (mut bench, image) = viewer();
        let shot = Operation::AddComposite {
            composite: CompositeId(1),
            name: "Empty".to_owned(),
        };
        bench.app.send_operation(shot);
        bench.settle();
        choose(&mut bench, ShapeTool::Rectangle);
        let (from, to) = (image.center(), image.center() + egui::vec2(80.0, 60.0));
        bench.frame(vec![egui::Event::PointerMoved(from)], VIEWER);
        bench.frame(vec![button(from, true)], VIEWER);
        bench.frame(vec![egui::Event::PointerMoved(to)], VIEWER);
        assert!(bench.app.drawing_a_shape(), "{what}");
        end(&mut bench);
        bench.frame(vec![button(to, false)], VIEWER);
        assert!(!bench.app.drawing_a_shape(), "{what}");
        bench.drag(from, to, VIEWER);
        bench.settle();
        for project in &bench.app.projects {
            assert_eq!(shapes_in(&project.document), 0, "{what}");
        }
    }
}

#[test]
fn a_press_and_release_in_one_frame_places_one_shape() {
    let (mut bench, image) = viewer();
    choose(&mut bench, ShapeTool::Rectangle);
    let at = image.center() + egui::vec2(image.width() / 4.0, 0.0);
    bench.frame(vec![egui::Event::PointerMoved(at)], VIEWER);
    bench.frame(vec![button(at, true), button(at, false)], VIEWER);
    bench.frame(Vec::new(), VIEWER);
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 1);
    assert!(!bench.app.drawing_a_shape());
    let shape = drawn_shape(&bench);
    assert_eq!(stored(&shape, "transform")["x_basis_points"], 2_500);
    assert_eq!(stored(&shape, SHAPE_EFFECT)[SHAPE_WIDTH], PLACED);
}

#[test]
fn a_drag_that_ends_where_it_began_is_a_click() {
    for tool in [ShapeTool::Rectangle, ShapeTool::Arrow] {
        let (mut bench, image) = viewer();
        choose(&mut bench, tool);
        let from = image.center();
        bench.frame(vec![egui::Event::PointerMoved(from)], VIEWER);
        bench.frame(vec![button(from, true)], VIEWER);
        for by in [30.0, 3.0] {
            let to = from + egui::vec2(by, 1.0);
            bench.frame(vec![egui::Event::PointerMoved(to)], VIEWER);
        }
        bench.frame(vec![button(from + egui::vec2(3.0, 1.0), false)], VIEWER);
        bench.settle();
        let shape = drawn_shape(&bench);
        assert_eq!(stored(&shape, SHAPE_EFFECT)[SHAPE_WIDTH], PLACED);
        let place = stored(&shape, "transform");
        assert_eq!(
            place,
            values(&[("x_basis_points", 0), ("y_basis_points", 0)])
        );
    }
}

#[test]
fn drawing_holds_the_picture_at_the_frame_of_the_press() {
    let (mut bench, image) = viewer();
    choose(&mut bench, ShapeTool::Ellipse);
    bench.app.playing = true;
    let (from, to) = (image.center(), image.center() + egui::vec2(80.0, 60.0));
    bench.frame(vec![egui::Event::PointerMoved(from)], VIEWER);
    assert!(bench.app.playing);
    bench.frame(vec![button(from, true)], VIEWER);
    assert!(!bench.app.playing);
    // A frame that was already on its way.
    bench.app.focused_mut().position = TimeCode(13);
    bench.frame(vec![egui::Event::PointerMoved(to)], VIEWER);
    bench.frame(vec![button(to, false)], VIEWER);
    bench.settle();
    assert_eq!(drawn_shape(&bench).timeline_start, TimeCode(10));
}

#[test]
fn a_whole_drag_in_one_frame_keeps_both_corners_unless_cancelled() {
    for (cancel, leave) in [(false, false), (false, true), (true, false)] {
        let mut bench = bench();
        choose(&mut bench, ShapeTool::Rectangle);
        let from = image().center();
        let to = from + egui::vec2(80.0, 60.0);
        bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
        let mut events = vec![
            button(from, true),
            egui::Event::PointerMoved(to),
            button(to, false),
        ];
        if leave {
            events.push(egui::Event::PointerMoved(egui::pos2(-10.0, -10.0)));
        }
        if cancel {
            events.push(escape(egui::Modifiers::NONE));
        }
        bench.frame(events, PICTURE);
        bench.frame(Vec::new(), PICTURE);
        bench.settle();
        assert_eq!(shapes_in(&bench.document()), usize::from(!cancel));
        assert!(!bench.app.drawing_a_shape());
        if !cancel {
            let shape = drawn_shape(&bench);
            assert_eq!(
                stored(&shape, SHAPE_EFFECT),
                values(&[("width_basis_points", 2222), ("height_basis_points", 1667)])
            );
            assert_eq!(
                stored(&shape, "transform"),
                values(&[("x_basis_points", 625), ("y_basis_points", 833)])
            );
        }
    }
}

fn draw_with_shift_at_release(one_frame: bool) {
    let mut bench = bench();
    choose(&mut bench, ShapeTool::Rectangle);
    let from = image().center();
    let to = from + egui::vec2(72.0, 36.0);
    bench.frame(vec![egui::Event::PointerMoved(from)], PICTURE);
    let mut events = vec![button(from, true), egui::Event::PointerMoved(to)];
    if !one_frame {
        for event in events.drain(..) {
            bench.frame(vec![event], PICTURE);
        }
    }
    let shift = |pressed| egui::Event::Key {
        key: egui::Key::ShiftLeft,
        physical_key: Some(egui::Key::ShiftLeft),
        pressed,
        repeat: false,
        modifiers: if pressed {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        },
    };
    events.push(shift(true));
    events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    events.push(egui::Event::PointerMoved(from + egui::vec2(144.0, 108.0)));
    events.push(shift(false));
    bench.frame(events, PICTURE);
    bench.frame(Vec::new(), PICTURE);
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 1);
    assert!(!bench.app.drawing_a_shape());
    let shape = drawn_shape(&bench);
    assert_eq!(
        stored(&shape, SHAPE_EFFECT),
        values(&[(SHAPE_WIDTH, 2_000), (SHAPE_HEIGHT, 2_000)])
    );
    assert_eq!(
        stored(&shape, "transform"),
        values(&[("x_basis_points", 563), ("y_basis_points", 1_000)])
    );
}

#[test]
fn a_held_drag_uses_the_pointer_and_shift_at_release() {
    draw_with_shift_at_release(false);
}

#[test]
fn a_one_frame_drag_uses_the_pointer_and_shift_at_release() {
    draw_with_shift_at_release(true);
}

#[test]
fn a_one_frame_stroke_must_start_and_end_on_the_viewer_layer() {
    const COVERED: Draw = |app, ui| {
        egui::Area::new(egui::Id::new("overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(image().center() - egui::Vec2::splat(12.0))
            .show(ui.ctx(), |ui| ui.set_min_size(egui::Vec2::splat(24.0)));
        PICTURE(app, ui);
    };
    let covered = image().center();
    let clear = covered + egui::vec2(80.0, 60.0);
    let mut bench = bench();
    choose(&mut bench, ShapeTool::Rectangle);
    bench.frame(Vec::new(), COVERED);
    for (from, to) in [(covered, clear), (clear, covered), (covered, covered)] {
        bench.frame(vec![egui::Event::PointerMoved(from)], COVERED);
        bench.frame(
            vec![
                button(from, true),
                egui::Event::PointerMoved(to),
                button(to, false),
                egui::Event::PointerMoved(clear),
            ],
            COVERED,
        );
        bench.settle();
        assert_eq!(shapes_in(&bench.document()), 0);
        assert!(bench.app.drawing_a_shape());
    }
}

#[test]
fn a_release_from_outside_does_not_swallow_the_next_shape() {
    let mut bench = bench();
    choose(&mut bench, ShapeTool::Rectangle);
    let outside = egui::pos2(-10.0, -10.0);
    let from = image().center();
    let to = from + egui::vec2(80.0, 60.0);
    bench.frame(
        vec![egui::Event::PointerMoved(outside), button(outside, true)],
        PICTURE,
    );
    bench.frame(
        vec![
            button(outside, false),
            egui::Event::PointerMoved(from),
            button(from, true),
            egui::Event::PointerMoved(to),
            button(to, false),
        ],
        PICTURE,
    );
    bench.settle();
    assert_eq!(shapes_in(&bench.document()), 1);
    assert_eq!(
        stored(&drawn_shape(&bench), SHAPE_EFFECT),
        values(&[("width_basis_points", 2222), ("height_basis_points", 1667)])
    );
}
