//! The graphics that come with the editor, placed like copies.

use kinewright_core::{BuiltInGraphic, GraphicValue};

use super::timing::shown;
use super::*;

const LONG: &str = "Featherstonehaugh-Adeyemi";

fn sized(resolution: (u32, u32)) -> Document {
    Document {
        resolution,
        ..project()
    }
}

fn place(
    document: &Document,
    graphic: BuiltInGraphic,
    changes: &[Field],
    duration: Option<i64>,
) -> Result<Plan, String> {
    plan_built_in(
        document,
        graphic,
        "Placed",
        TimeCode(100),
        None,
        changes,
        duration.map(TimeCode),
    )
}

/// Every text field filled with the longest name.
fn long_words(graphic: BuiltInGraphic) -> Vec<Field> {
    graphic
        .fields()
        .into_iter()
        .zip(1..)
        .filter(|(field, _)| matches!(field.value, GraphicValue::Text(_)))
        .map(|(_, id)| title_text(ClipId(id), LONG))
        .collect()
}

fn first_text(graphic: BuiltInGraphic) -> String {
    let mut fields = graphic.fields().into_iter();
    let first = fields.find(|field| matches!(field.value, GraphicValue::Text(_)));
    first.unwrap().name
}

#[test]
fn a_length_change_leaves_the_entrance_and_the_exit_as_they_were() {
    for graphic in BuiltInGraphic::ALL {
        for resolution in [(1_920, 1_080), (1_080, 1_920), (1_080, 1_080)] {
            let document = sized(resolution);
            let made = |frames: i64| {
                let plan = place(&document, graphic, &[], Some(frames)).unwrap();
                assert_eq!(plan.duration, TimeCode(frames));
                let after = applied(&document, &plan);
                after.validate().unwrap();
                after.composite(plan.composite).unwrap().clone()
            };
            let (eight, four) = (made(240), made(120));
            let still = hold(&four).unwrap();
            assert!(still.start.0 < still.end.0);
            for frame in 0..120 {
                let from = if frame < still.end.0 { 0 } else { 120 };
                assert_eq!(
                    shown(&four, frame),
                    shown(&eight, frame + from),
                    "{graphic:?} at {resolution:?}, frame {frame}"
                );
            }
        }
    }
}

#[test]
fn each_graphic_is_one_undo_and_can_be_copied_again() {
    for graphic in BuiltInGraphic::ALL {
        let document = project();
        let plan = place(&document, graphic, &long_words(graphic), None).unwrap();
        let core = Core::for_test(document.clone()).unwrap();
        let read = || match core.request(Command::Query(Query::Document)).unwrap() {
            Event::QueryResult(QueryResult::Document(document)) => document,
            event => panic!("unexpected event: {event:?}"),
        };
        core.request(Command::DoBatch(plan.operations.clone()))
            .unwrap();
        let after = read();
        let saved = serde_json::to_string(&*after).unwrap();
        assert_eq!(serde_json::from_str::<Document>(&saved).unwrap(), *after);

        let first = named_part(
            after.composite(plan.composite).unwrap(),
            &first_text(graphic),
        );
        let again = super::plan(
            &after,
            plan.composite,
            "Placed again",
            TimeCode(400),
            None,
            &[title_text(first.unwrap().clip, "Ana Li")],
            None,
        )
        .unwrap();
        applied(&after, &again).validate().unwrap();

        core.request(Command::Undo).unwrap();
        assert_eq!(*read(), document, "{graphic:?}");
    }
}

#[test]
fn the_same_request_makes_the_same_plan() {
    let document = project();
    for graphic in BuiltInGraphic::ALL {
        let request = || place(&document, graphic, &long_words(graphic), Some(150)).unwrap();
        assert_eq!(request().operations, request().operations);
    }
}

#[test]
fn names_count_up_past_the_ones_in_use() {
    let mut document = project();
    let name = |document: &Document| built_in_name(document, BuiltInGraphic::Callout);
    assert_eq!(name(&document), "Callout");
    document.composites[0].name = "Callout ".to_owned();
    assert_eq!(name(&document), "Callout 2");
}

#[test]
fn a_blank_field_is_left_out_but_a_blank_graphic_is_refused() {
    let document = project();
    let graphic = BuiltInGraphic::LowerThird;
    let plan = place(&document, graphic, &[title_text(ClipId(2), "")], None).unwrap();
    let after = applied(&document, &plan);
    let shot = after.composite(plan.composite).unwrap();
    assert!(named_part(shot, "Name").is_ok());
    assert!(named_part(shot, "Role").is_err());

    let blank = [title_text(ClipId(1), " "), title_text(ClipId(2), "")];
    assert_eq!(
        place(&document, graphic, &blank, None).unwrap_err(),
        "Fill in at least one text field."
    );
}

#[test]
fn crowded_text_is_named_and_a_length_too_short_is_refused() {
    let document = project();
    let graphic = BuiltInGraphic::LowerThird;
    let crowded = [title_text(ClipId(1), &"W".repeat(120))];
    let plan = place(&document, graphic, &crowded, None).unwrap();
    assert_eq!(plan.tight_text, ["Name"]);
    assert!(
        place(&document, graphic, &[], None)
            .unwrap()
            .tight_text
            .is_empty()
    );
    assert!(place(&document, graphic, &[], Some(5)).is_err());
    let wrong_kind = [Field::Color {
        clip: ClipId(1),
        value: TEAL,
    }];
    assert!(place(&document, graphic, &wrong_kind, None).is_err());
}
