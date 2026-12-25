use super::*;
use crate::graphic_copy_ui::tests::{Bench, CARDS, DIALOG, Draw, contents};
use kinewright_core::{CompositeId, TemplateFields};

const PICKER: Draw = |app, ui| app.show_template_dialogs(ui.ctx());
/// The name on a lower third. Its layer is numbered by its place in the form.
const NAME: &str = "graphic_copy_text:1";

fn open_lower_third() -> Bench {
    let mut bench = Bench::new();
    bench.press("graphic_add", CARDS);
    bench.press("graphic_card:0", PICKER);
    assert!(bench.app.graphic_picker.open.is_none());
    assert!(bench.app.graphic_copy_dialog.is_some());
    bench
}

#[test]
fn a_chosen_graphic_is_filled_in_placed_and_taken_back_in_one_undo() {
    let mut bench = open_lower_third();
    let before = bench.document();
    bench.write_in(NAME, "Robin Wu", DIALOG);
    assert_eq!(bench.document(), before, "typing edits nothing");
    bench.place();
    assert!(
        bench.app.graphic_copy_dialog.is_none(),
        "{}",
        bench.app.status
    );

    let after = bench.document();
    assert_eq!(after.composites.len(), before.composites.len() + 1);
    let shot = after.composites.last().unwrap();
    assert_eq!(
        shot.name, "Lower third 2",
        "the project had a “Lower third”"
    );
    let words: Vec<_> = contents(shot)
        .iter()
        .filter_map(|content| content.title().map(|title| title.text.clone()))
        .collect();
    assert_eq!(words, ["Robin Wu", "What they do"]);
    let TemplateFields::Selected(fields) = &shot.template_fields else {
        panic!("the fields keep their names");
    };
    assert_eq!(fields[0].name, "Name");
    let placed = after
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.content.composite() == Some(shot.id))
        .expect("it is on the timeline");
    assert_eq!(placed.timeline_start, TimeCode(100));

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, before.tracks);
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn words_too_long_to_read_are_named_before_they_are_placed() {
    let mut bench = open_lower_third();
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.rect("graphic_copy_tight").is_none());
    bench.write_in(NAME, &"W".repeat(90), DIALOG);
    assert!(bench.rect("graphic_copy_tight").is_some());
    assert_eq!(
        crate::graphic_copy_ui::tight_text(&["Name".to_owned()]).unwrap(),
        "“Name” is too long to read easily here, so the text is very small. Shorten it."
    );
}

#[test]
fn an_open_graphic_does_not_stand_in_for_the_first_shot() {
    let mut bench = open_lower_third();
    bench.app.open_graphic_copy_dialog(CompositeId(1));
    bench.frame(Vec::new(), DIALOG);
    bench.place();
    let after = bench.document();
    let words: Vec<_> = contents(after.composites.last().unwrap())
        .iter()
        .filter_map(|content| content.title().map(|title| title.text.clone()))
        .collect();
    assert_eq!(words, ["Jane Doe", "Director"]);
}

#[test]
fn every_graphic_has_a_picture_in_every_frame_shape() {
    for resolution in [(1_920, 1_080), (1_080, 1_920), (1_080, 1_080)] {
        let document = Document {
            resolution,
            ..Document::default()
        };
        for graphic in BuiltInGraphic::ALL {
            let (view, at) = picture_of(&document, graphic).unwrap();
            assert!(at < view.duration);
            assert_eq!(view.resolution, resolution);
        }
    }
}
