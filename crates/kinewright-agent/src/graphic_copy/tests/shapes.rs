use kinewright_core::{SHAPE_DRAWN, SHAPE_FILL, SHAPE_OUTLINE, ShapeKind, ShapeLook};

use super::*;

const ARROW: ClipId = ClipId(1);
const CARD_BACK: ClipId = ClipId(2);

fn shape(track: u64, shape: ShapeKind, look: &serde_json::Value) -> Operation {
    let effect = serde_json::json!({
        "id": 1, "name": "shape", "parameters": look["parameters"], "keyframes": look["keyframes"],
    });
    Operation::AddShapeClip {
        track: TrackId(track),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(40),
        shape,
        effects: vec![serde_json::from_value(effect).unwrap()],
    }
}

/// A shot of two shapes and no title. The arrow draws itself on.
fn project() -> Document {
    let mut document = Document::default();
    let drawn = serde_json::json!({
        "parameters": {"outline_red": 200, "outline_green": 0, "outline_blue": 0},
        "keyframes": {SHAPE_DRAWN: {"keyframes": [
            {"at": 0, "value": 0, "interpolation": "linear"},
            {"at": 20, "value": 10_000, "interpolation": "linear"}
        ]}}
    });
    let back = serde_json::json!({
        "parameters": {"outline_red": 9, "outline_green": 9, "outline_blue": 9},
        "keyframes": {"fill_green": {"keyframes": [
            {"at": 0, "value": 40, "interpolation": "linear"},
            {"at": 20, "value": 90, "interpolation": "linear"}
        ]}}
    });
    let inside = [
        lane(2, TrackKind::Video, "Back"),
        lane(3, TrackKind::Video, "Arrow"),
        shape(3, ShapeKind::ARROW, &drawn),
        shape(2, ShapeKind::Rectangle, &back),
    ];
    let shot = Operation::AddComposite {
        composite: CARD,
        name: "Pointer".to_owned(),
    };
    let operations = [lane(1, TrackKind::Video, "Main"), shot];
    let inside = inside.map(|operation| operation.inside(CARD));
    for operation in operations.into_iter().chain(inside) {
        operation.apply(&mut document).unwrap();
    }
    document
}

const fn color(clip: ClipId, value: SolidColor) -> Field {
    Field::Color { clip, value }
}

const fn outline(clip: ClipId, value: SolidColor) -> Field {
    Field::Outline { clip, value }
}

/// The two shapes of a shot: the back and the arrow over it.
fn shapes(document: &Document, shot: CompositeId) -> [Clip; 2] {
    let tracks = look(document, shot);
    [0, 1].map(|track| tracks[track].clips[0].clone())
}

#[test]
fn a_shot_of_shapes_is_copied_with_new_colours() {
    let document = project();
    let nine = SolidColor { r: 9, g: 9, b: 9 };
    let back = SolidColor {
        r: 255,
        g: 40,
        b: 255,
    };
    // A line has one colour. A colour with keys is the one it starts with.
    assert_eq!(
        fields(&document, CARD).unwrap(),
        [
            color(CARD_BACK, back),
            outline(CARD_BACK, nine),
            color(ARROW, RED)
        ]
    );
    let same = applied(&document, &copy(&document, "Same", &[]).unwrap());
    let made = CompositeId(2);
    assert_eq!(shapes(&same, made), shapes(&document, CARD));

    // Only what is given changes: its fill keeps the keys when the outline is
    // new, and the arrow still draws itself.
    let plan = copy(
        &document,
        "Teal",
        &[outline(CARD_BACK, TEAL), color(ARROW, TEAL)],
    );
    let after = applied(&document, &plan.unwrap());
    let ([old_back, old_arrow], [back, arrow]) = (shapes(&document, CARD), shapes(&after, made));
    let at = |clip: &Clip| ShapeLook::at(clip, TimeCode(20));
    assert_eq!([at(&back).outline, at(&arrow).outline], [TEAL, TEAL]);
    assert_eq!(at(&back).fill, at(&old_back).fill);
    assert_eq!(arrow.effects[0].keyframes, old_arrow.effects[0].keyframes);
    assert_eq!(at(&arrow).fill, at(&old_arrow).fill);

    // A new fill is that colour from start to end.
    let plan = copy(&document, "Red", &[color(CARD_BACK, RED)]).unwrap();
    let [back, _] = shapes(&applied(&document, &plan), made);
    for frame in [0, 10, 39] {
        assert_eq!(ShapeLook::at(&back, TimeCode(frame)).fill, RED);
    }
    assert!((SHAPE_FILL.iter()).all(|name| !back.effects[0].keyframes.contains_key(*name)));
    assert!(back.effects[0].parameters.contains_key(SHAPE_OUTLINE[0]));
}

#[test]
fn an_author_names_each_colour_of_a_shape() {
    let mut document = project();
    let field = |clip, name: &str, outline| TemplateField {
        clip,
        name: name.to_owned(),
        outline,
    };
    Operation::SetTemplateFields {
        composite: CARD,
        fields: TemplateFields::Selected(vec![
            field(CARD_BACK, "Border", true),
            field(ARROW, "Arrow", false),
        ]),
    }
    .apply(&mut document)
    .unwrap();
    let shot = document.composite(CARD).unwrap();
    let border = named_part(shot, "border").unwrap();
    assert_eq!((border.clip, border.outline), (CARD_BACK, true));
    let given = [outline(CARD_BACK, TEAL)];
    assert!(copy(&document, "Copy", &given).is_ok());
    // The fill is not on offer.
    assert!(copy(&document, "Copy", &[color(CARD_BACK, TEAL)]).is_err());
}

#[test]
fn a_shape_takes_a_colour_as_the_request_writes_it() {
    let read = |value| serde_json::from_value::<Field>(value).unwrap();
    let teal = serde_json::json!({"r": 0, "g": 128, "b": 128});
    assert_eq!(
        read(serde_json::json!({"clip": 2, "outline": teal})),
        outline(CARD_BACK, TEAL)
    );
    assert_eq!(
        read(serde_json::json!({"clip": 2, "color": teal})),
        color(CARD_BACK, TEAL)
    );
}
