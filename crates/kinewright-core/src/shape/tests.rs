//! What a shape clip accepts, on the way in and on load, and what happens to
//! its look when the clip is cut, copied, nested or resized.

use std::collections::{BTreeMap, BTreeSet};

use crate::*;

const VIDEO: TrackId = TrackId(1);
const AUDIO: TrackId = TrackId(2);
const SHAPE: ClipId = ClipId(1);
const LOOK: EffectId = EffectId(1);

fn apply(document: &mut Document, operation: &Operation) {
    operation.apply(document).unwrap();
}

fn add(shape: ShapeKind, at: i64, effects: Vec<Effect>) -> Operation {
    Operation::AddShapeClip {
        track: VIDEO,
        timeline_start: TimeCode(at),
        duration: TimeCode(40),
        shape,
        effects,
    }
}

/// An arrow (1) and a rectangle (2) in a row on the video track.
fn project() -> Document {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1920, 1080),
        ..Document::default()
    };
    for (id, kind) in [(VIDEO, TrackKind::Video), (AUDIO, TrackKind::Audio)] {
        let track = Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        apply(&mut document, &Operation::AddTrack { track });
    }
    apply(&mut document, &add(ShapeKind::ARROW, 0, Vec::new()));
    apply(&mut document, &add(ShapeKind::Rectangle, 40, Vec::new()));
    document
}

fn clip(document: &Document, id: u64) -> &Clip {
    (document.tracks.iter().flat_map(|track| &track.clips))
        .find(|clip| clip.id == ClipId(id))
        .unwrap()
}

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

/// Draws the arrow on over its whole length.
fn draw_on(document: &mut Document) {
    let operation = Operation::SetEffectKeyframes {
        clip: SHAPE,
        effect: LOOK,
        name: SHAPE_DRAWN.to_owned(),
        curve: AutomationCurve {
            keyframes: vec![key(0, 0), key(40, 10_000)],
            motion: None,
        },
    };
    apply(document, &operation);
}

/// How much of the outline each frame of the timeline shows.
fn drawn(document: &Document) -> BTreeMap<i64, i64> {
    let mut frames = BTreeMap::new();
    for clip in &document.tracks[0].clips {
        let length = clip.source_range.end.0 - clip.source_range.start.0;
        for local in 0..length {
            let look = ShapeLook::at(clip, TimeCode(local));
            frames.insert(clip.timeline_start.0 + local, look.drawn);
        }
    }
    frames
}

fn look(id: u64, name: &str, value: i64) -> Effect {
    Effect {
        id: EffectId(id),
        name: SHAPE_EFFECT.to_owned(),
        parameters: BTreeMap::from([(name.to_owned(), ParamValue::Integer(value))]),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

#[test]
fn a_shape_starts_with_the_look_it_is_given_or_a_plain_one() {
    let mut document = project();
    let plain = ShapeLook::at(clip(&document, 1), TimeCode::ZERO);
    assert_eq!(
        (plain.width, plain.height, plain.drawn),
        (4_000, 4_000, 10_000)
    );
    assert_eq!(
        plain.fill,
        SolidColor {
            r: 255,
            g: 255,
            b: 255
        }
    );

    let effects = vec![look(3, SHAPE_WIDTH, 7_000)];
    apply(&mut document, &add(ShapeKind::Ellipse, 80, effects.clone()));
    assert_eq!(clip(&document, 3).effects, effects);
    assert_eq!(ShapeLook::of(&effects).width, 7_000);

    let look = ShapeLook {
        width: 1,
        height: 2,
        corner_radius: 3,
        outline_width: 4,
        drawn: 5,
        fill: SolidColor { r: 6, g: 7, b: 8 },
        fill_opacity: 9,
        outline: SolidColor {
            r: 10,
            g: 11,
            b: 12,
        },
    };
    let mut stored = effects;
    stored[0].parameters = look.parameters();
    assert_eq!(ShapeLook::of(&stored), look);
}

#[test]
fn bad_shapes_are_refused_by_the_operation_and_on_load() {
    let document = project();
    let refused = |operation: Operation, expected: &str| {
        let mut edited = document.clone();
        let error = operation.apply(&mut edited).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert_eq!(edited, document);
    };
    let polygon = |sides| ShapeKind::Polygon { sides };
    for sides in [0, 2, 13] {
        refused(add(polygon(sides), 80, Vec::new()), "3 to 12 sides");
        let shape = polygon(sides);
        refused(
            Operation::SetShapeKind { clip: SHAPE, shape },
            "3 to 12 sides",
        );
    }
    let twice = vec![look(1, SHAPE_WIDTH, 1), look(2, SHAPE_WIDTH, 1)];
    refused(
        add(ShapeKind::Ellipse, 80, twice),
        "already has a shape effect",
    );
    refused(
        add(ShapeKind::Ellipse, 80, vec![look(1, SHAPE_WIDTH, -1)]),
        "width_basis_points",
    );
    let removed = Operation::RemoveEffect {
        clip: SHAPE,
        effect: LOOK,
    };
    refused(removed, "cannot be removed");
    let off = Operation::SetEffectEnabled {
        clip: SHAPE,
        effect: LOOK,
        enabled: false,
    };
    refused(off, "cannot be turned off");
    let sound = Operation::AddShapeClip {
        track: AUDIO,
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(10),
        shape: ShapeKind::Ellipse,
        effects: Vec::new(),
    };
    refused(sound, "video track");

    let loaded = |change: &dyn Fn(&mut Document)| {
        let mut edited = document.clone();
        change(&mut edited);
        edited.validate().is_err()
    };
    assert!(document.validate().is_ok());
    assert!(loaded(
        &|d| d.tracks[0].clips[0].content = ClipContent::Shape(polygon(2))
    ));
    assert!(loaded(&|d| d.tracks[0].clips[0].effects.clear()));
    assert!(loaded(&|d| d.tracks[0].clips[0].effects[0].enabled = false));
    assert!(loaded(&|d| {
        d.tracks[0].clips[0].content = ClipContent::Solid(SolidColor { r: 0, g: 0, b: 0 });
    }));
    assert!(loaded(&|d| {
        let shape = d.tracks[0].clips.pop().unwrap();
        d.tracks[1].clips.push(shape);
    }));
}

#[test]
fn a_solid_takes_no_shape_effect_and_is_no_shape() {
    let mut document = project();
    let solid = Operation::AddSolidClip {
        track: VIDEO,
        timeline_start: TimeCode(80),
        duration: TimeCode(10),
        color: SolidColor { r: 1, g: 2, b: 3 },
    };
    apply(&mut document, &solid);
    let effect = look(1, SHAPE_WIDTH, 100);
    let added = Operation::AddEffect {
        clip: ClipId(3),
        effect,
    };
    assert!(added.apply(&mut document.clone()).is_err());
    let set = Operation::SetShapeKind {
        clip: ClipId(3),
        shape: ShapeKind::Ellipse,
    };
    assert_eq!(
        set.apply(&mut document),
        Err(OpError::NotShapeClip(ClipId(3)))
    );
}

#[test]
fn another_shape_keeps_the_look_and_reloads() {
    let mut document = project();
    draw_on(&mut document);
    let before = clip(&document, 1).effects.clone();
    let shape = ShapeKind::Polygon { sides: 5 };
    apply(
        &mut document,
        &Operation::SetShapeKind { clip: SHAPE, shape },
    );
    assert_eq!(clip(&document, 1).content, ClipContent::Shape(shape));
    assert_eq!(clip(&document, 1).effects, before);
    let text = serde_json::to_string(&document).unwrap();
    assert!(
        text.contains(r#""content":{"shape":{"polygon":{"sides":5}}}"#),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Document>(&text).unwrap(), document);
}

#[test]
fn a_line_that_draws_itself_plays_the_same_when_cut_and_trimmed() {
    let mut document = project();
    draw_on(&mut document);
    let whole = drawn(&document);
    assert_eq!((whole[&0], whole[&20], whole[&39]), (0, 5_000, 9_750));
    let at = TimeCode(13);
    apply(&mut document, &Operation::SplitClip { clip: SHAPE, at });
    assert_eq!(drawn(&document), whole);
    // The second half, its first seven frames taken off.
    let second = document.tracks[0].clips[1].clone();
    assert_eq!(second.timeline_start, at);
    let start = second.source_range.start.0;
    let trim = Operation::TrimClip {
        clip: second.id,
        new_source: TimeCode(start + 7)..second.source_range.end,
    };
    apply(&mut document, &trim);
    let trimmed = drawn(&document);
    let first = document.tracks[0].clips[1].timeline_start.0;
    let shift = 20 - first;
    for frame in first..first + 20 {
        assert_eq!(trimmed[&frame], whole[&(frame + shift)], "{frame}");
    }
}

#[test]
fn attributes_carry_a_look_between_shapes_and_leave_it_off_other_clips() {
    let mut document = project();
    draw_on(&mut document);
    let solid = Operation::AddSolidClip {
        track: VIDEO,
        timeline_start: TimeCode(80),
        duration: TimeCode(40),
        color: SolidColor { r: 1, g: 2, b: 3 },
    };
    apply(&mut document, &solid);
    let copy = |to_clip| Operation::CopyClipAttributes {
        from_clip: SHAPE,
        to_clip,
        names: None,
        include_keyframes: true,
    };
    apply(&mut document, &copy(ClipId(2)));
    let [arrow, rectangle] = [1, 2].map(|id| &clip(&document, id).effects);
    assert_eq!(arrow[0].keyframes, rectangle[0].keyframes);
    assert_eq!(rectangle.len(), 1);
    apply(&mut document, &copy(ClipId(3)));
    assert!(clip(&document, 3).effects.is_empty());
    let mut named = copy(ClipId(3));
    if let Operation::CopyClipAttributes { names, .. } = &mut named {
        *names = Some(vec![SHAPE_EFFECT.to_owned()]);
    }
    assert!(named.apply(&mut document).is_err());
}

#[test]
fn copies_go_to_another_project_and_into_shots() {
    let mut document = project();
    draw_on(&mut document);
    let copied = CopiedClips::copy(&document, &BTreeSet::from([SHAPE])).unwrap();
    assert!(copied.stands_alone());

    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shapes".to_owned(),
        clips: vec![SHAPE, ClipId(2)],
    };
    let before = document.clone();
    apply(&mut document, &shot);
    let inside: Vec<_> = document
        .timelines()
        .filter(|timeline| timeline.id == CompositeId(1))
        .flat_map(|timeline| timeline.tracks.iter().flat_map(|track| &track.clips))
        .map(|clip| (clip.content.clone(), clip.effects.clone()))
        .collect();
    let outside: Vec<_> = (before.tracks[0].clips.iter())
        .map(|clip| (clip.content.clone(), clip.effects.clone()))
        .collect();
    assert_eq!(inside, outside);
    let set = Operation::SetShapeKind {
        clip: SHAPE,
        shape: ShapeKind::Ellipse,
    };
    apply(&mut document, &set.inside(CompositeId(1)));

    let clips = vec![document.tracks[0].clips[0].id];
    apply(&mut document, &Operation::BreakComposite { clips });
    let kinds: Vec<_> = (document.tracks.iter().flat_map(|track| &track.clips))
        .map(|clip| clip.content.clone())
        .collect();
    assert_eq!(
        kinds,
        [ShapeKind::Ellipse, ShapeKind::Rectangle].map(ClipContent::Shape)
    );
}

#[test]
fn a_shape_offers_its_colours_as_template_fields() {
    let mut document = project();
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shapes".to_owned(),
        clips: vec![SHAPE, ClipId(2)],
    };
    apply(&mut document, &shot);
    let field = |clip, name: &str, outline| TemplateField {
        clip: ClipId(clip),
        name: name.to_owned(),
        outline,
    };
    let set = |fields| Operation::SetTemplateFields {
        composite: CompositeId(1),
        fields: TemplateFields::Selected(fields),
    };
    let both = vec![field(2, "Box", false), field(2, "Border", true)];
    apply(&mut document, &set(both.clone()));
    // A line is all outline, so it has one colour.
    let line = set(vec![field(1, "Arrow", true)]);
    assert!(line.apply(&mut document.clone()).is_err());
    apply(&mut document.clone(), &set(vec![field(1, "Arrow", false)]));
    let twice = vec![field(2, "One", true), field(2, "Two", true)];
    assert!(set(twice).apply(&mut document.clone()).is_err());

    let text = serde_json::to_string(&both).unwrap();
    assert_eq!(
        text,
        r#"[{"clip":2,"name":"Box"},{"clip":2,"name":"Border","outline":true}]"#
    );
    // A project from before shapes names no outline.
    let old: Vec<TemplateField> = serde_json::from_str(r#"[{"clip":2,"name":"Box"}]"#).unwrap();
    assert_eq!(old, both[..1]);

    // Turned into a line, the rectangle loses the field for its outline.
    let set = Operation::SetShapeKind {
        clip: ClipId(2),
        shape: ShapeKind::ARROW,
    };
    apply(&mut document, &set.inside(CompositeId(1)));
    let shot = &document.composites[0];
    assert_eq!(
        shot.template_fields,
        TemplateFields::Selected(both[..1].to_vec())
    );
}

#[test]
fn a_new_project_size_keeps_the_shape_and_reports_where_it_goes() {
    let mut document = project();
    let id = BTreeSet::from([ClipId(2)]);
    let before = layer_places(&document, &id);
    assert_eq!(before[&ClipId(2)], ([0, 0], [432, 432]));
    let change = size_change(&document, (1080, 1920), false);
    // Both frames have the same shorter side, so nothing moves.
    assert!(change.placed.iter().all(|layer| layer.clip != ClipId(2)));
    let format = Operation::SetProjectFormat {
        resolution: (3840, 2160),
        fps: document.fps,
        keep_shapes: false,
    };
    apply(&mut document, &format);
    let after = layer_places(&document, &id);
    assert_eq!(after[&ClipId(2)], ([0, 0], [864, 864]));
}

/// The largest radius is that of the circle that touches the nearest sides.
#[test]
fn the_largest_corner_radius_fits_every_corner() {
    let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
    near(
        ShapeKind::Rectangle.largest_corner_radius([90.0, 40.0]),
        20.0,
    );
    let triangle = ShapeKind::Polygon { sides: 3 };
    // Twice the area over the way around.
    near(
        triangle.largest_corner_radius([80.0, 30.0]),
        80.0 * 30.0 / (80.0 + 2.0 * 50.0),
    );
    near(ShapeKind::Ellipse.largest_corner_radius([90.0, 40.0]), 0.0);
}
