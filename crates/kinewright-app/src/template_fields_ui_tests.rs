use kinewright_core::{
    ClipContent, ClipId, ParamValue, ShapeKind, SolidColor, TimeCode, TrackId, TrackKind,
};

use super::*;
use crate::graphic_copy_ui::tests::{
    BAR, BLUE, Bench, CARDS, DIALOG as COPY, Draw, PERSON, ROLE, TEMPLATE, contents, title,
};

const FIELDS: Draw = |app, ui| app.show_template_dialogs(ui.ctx());

fn open() -> Bench {
    let mut bench = Bench::new();
    bench.press("shot_template_fields:1", CARDS);
    assert_eq!(dialog(&bench).template.id, TEMPLATE);
    bench
}

fn dialog(bench: &Bench) -> &TemplateFieldsDialog {
    bench
        .app
        .template_fields_dialog
        .as_ref()
        .expect("the dialog is open")
}

fn drafted(bench: &Bench) -> Vec<(ClipId, bool, &str)> {
    let rows = dialog(bench).rows.as_ref().expect("the shot has fields");
    rows.iter()
        .map(|row| (row.part.clip, row.offered, row.name.as_str()))
        .collect()
}

fn refusal(bench: &Bench) -> String {
    dialog(bench)
        .draft(&bench.document())
        .expect_err("the draft is refused")
}

fn save(bench: &mut Bench) {
    bench.press("template_fields_save", FIELDS);
    bench.settle();
    bench.frame(Vec::new(), FIELDS);
}

fn saved(bench: &Bench) -> TemplateFields {
    let document = bench.document();
    document
        .composite(TEMPLATE)
        .unwrap()
        .template_fields
        .clone()
}

fn chosen(fields: &[(ClipId, &str)]) -> TemplateFields {
    TemplateFields::Selected(
        fields
            .iter()
            .map(|(clip, name)| TemplateField {
                clip: *clip,
                name: (*name).to_owned(),
                outline: false,
            })
            .collect(),
    )
}

fn choose(bench: &mut Bench, fields: &[(ClipId, &str)]) {
    bench.app.send_operation(Operation::SetTemplateFields {
        composite: TEMPLATE,
        fields: chosen(fields),
    });
    bench.settle();
    assert_eq!(saved(bench), chosen(fields));
}

fn set_text(bench: &mut Bench, clip: ClipId, text: &str) {
    bench.app.send_operation(
        Operation::SetTitleParam {
            clip,
            name: "text".to_owned(),
            value: ParamValue::Text(text.to_owned()),
        }
        .inside(TEMPLATE),
    );
    bench.settle();
}

#[test]
fn a_shot_with_a_title_offers_its_fields_on_a_narrow_card() {
    let mut bench = Bench::new();
    bench.screen = egui::vec2(220.0, 700.0);
    for _ in 0..3 {
        bench.frame(Vec::new(), CARDS);
    }
    let copy = bench.rect("shot_template:1").unwrap();
    let fields = bench.rect("shot_template_fields:1").unwrap();
    assert!(!copy.intersects(fields), "{copy:?} {fields:?}");
    assert!(copy.right() <= 220.0, "{copy:?}");
    assert!(fields.right() <= 220.0, "{fields:?}");
    assert!(bench.rect("shot_template_fields:2").is_none(), "no title");
}

#[test]
fn chosen_and_named_layers_are_saved_as_one_edit() {
    let mut bench = open();
    let before = bench.document();
    let revision = bench.app.focused().revision;
    assert_eq!(
        drafted(&bench),
        [
            (BAR, true, "Colour"),
            (PERSON, true, "Text"),
            (ROLE, true, "Text 2"),
        ]
    );
    save(&mut bench);
    assert_eq!(bench.app.focused().revision, revision, "nothing to save");

    bench.press("template_field_offered:10", FIELDS);
    bench.press("template_field_offered:12", FIELDS);
    bench.write_in("template_field_name:11", " Speaker ", FIELDS);
    assert!(bench.rect("template_field_name:12").is_none());
    bench.settle();
    assert_eq!(before, bench.document(), "a draft edits nothing");

    save(&mut bench);
    assert!(
        bench.app.template_fields_dialog.is_none(),
        "{}",
        bench.app.status
    );
    assert_eq!(saved(&bench), chosen(&[(PERSON, "Speaker")]));
    let after = bench.document();
    assert_eq!(after.tracks, before.tracks);
    assert_eq!(after.composites[0].tracks, before.composites[0].tracks);
    assert_eq!(after.composites[1..], before.composites[1..]);

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn chosen_fields_keep_their_order_and_a_new_one_goes_last() {
    let mut bench = Bench::new();
    choose(&mut bench, &[(ROLE, "Role"), (PERSON, "Speaker")]);
    bench.press("shot_template_fields:1", CARDS);
    assert_eq!(
        drafted(&bench),
        [
            (ROLE, true, "Role"),
            (PERSON, true, "Speaker"),
            (BAR, false, "Colour"),
        ]
    );
    bench.press("template_field_offered:10", FIELDS);
    bench.write_in("template_field_name:10", "Accent", FIELDS);
    save(&mut bench);
    assert_eq!(
        saved(&bench),
        chosen(&[(ROLE, "Role"), (PERSON, "Speaker"), (BAR, "Accent")])
    );
}

#[test]
fn a_copy_offers_the_named_field_with_its_new_default_and_keeps_hidden_layers() {
    let mut bench = open();
    bench.press("template_field_offered:10", FIELDS);
    bench.press("template_field_offered:12", FIELDS);
    bench.write_in("template_field_name:11", "Speaker", FIELDS);
    save(&mut bench);
    set_text(&mut bench, PERSON, "Your name");
    set_text(&mut bench, ROLE, "Producer");
    assert_eq!(saved(&bench), chosen(&[(PERSON, "Speaker")]));

    bench.press("shot_template:1", CARDS);
    for _ in 0..3 {
        bench.frame(Vec::new(), COPY);
    }
    assert!(bench.rect("graphic_copy_text:11").is_some());
    assert!(bench.rect("graphic_copy_text:12").is_none());
    assert!(bench.rect("graphic_copy_red:10").is_none());
    assert_eq!(
        graphic_copy::fields(&bench.document(), TEMPLATE).unwrap(),
        [Field::Text {
            clip: PERSON,
            value: "Your name".to_owned(),
        }]
    );
    let before = bench.document();
    bench.write_in("graphic_copy_text:11", "Sam Lee", COPY);
    bench.place();

    let after = bench.document();
    assert_eq!(after.composites[..3], before.composites[..]);
    let copy = &after.composites[3];
    assert_eq!(
        contents(copy),
        [
            ClipContent::Solid(BLUE),
            title("Sam Lee"),
            title("Producer")
        ]
    );
    let person = copy.tracks[1].clips[0].id;
    assert_ne!(person, PERSON);
    assert_eq!(copy.template_fields, chosen(&[(person, "Speaker")]));
}

#[test]
fn a_shot_with_every_layer_fixed_can_still_be_copied() {
    let mut bench = open();
    bench.press("shot_template:1", CARDS);
    assert!(bench.app.graphic_copy_dialog.is_none());
    for layer in [
        "template_field_offered:10",
        "template_field_offered:11",
        "template_field_offered:12",
    ] {
        bench.press(layer, FIELDS);
    }
    save(&mut bench);
    assert_eq!(saved(&bench), chosen(&[]));

    bench.press("shot_template:1", CARDS);
    bench.place();
    let document = bench.document();
    assert_eq!(document.composites.len(), 4, "{}", bench.app.status);
    assert_eq!(
        contents(&document.composites[3]),
        contents(&document.composites[0])
    );
    assert_eq!(document.composites[3].template_fields, chosen(&[]));
}

#[test]
fn resetting_fixed_layers_keeps_the_open_copy_name_and_offers_the_fields() {
    let mut bench = Bench::new();
    choose(&mut bench, &[]);
    bench.press("shot_template:1", CARDS);
    bench.write_in("graphic_copy_name", "Guest intro", COPY);
    bench.write_in("graphic_copy_length", "45", COPY);
    assert!(bench.rect("graphic_copy_text:11").is_none());
    bench.press("shot_template_fields:1", CARDS);
    bench.press("template_fields_reset", FIELDS);
    save(&mut bench);
    assert_eq!(saved(&bench), TemplateFields::All);
    assert!(bench.rect("graphic_copy_text:11").is_some());
    bench.write_in("graphic_copy_text:11", "Sam Lee", COPY);
    bench.place();
    let document = bench.document();
    let copy = &document.composites[3];
    assert_eq!(copy.name, "Guest intro");
    assert_eq!(copy.duration, TimeCode(45));
    assert_eq!(contents(copy)[1], title("Sam Lee"));
}

#[test]
fn reset_waits_for_save_and_cancel_drops_it() {
    let mut bench = Bench::new();
    choose(&mut bench, &[(PERSON, "Speaker")]);
    let revision = bench.app.focused().revision;
    bench.press("shot_template_fields:1", CARDS);
    bench.press("template_fields_reset", FIELDS);
    assert!(drafted(&bench).iter().all(|(_, offered, _)| *offered));
    bench.press("template_fields_cancel", FIELDS);
    bench.settle();
    assert!(bench.app.template_fields_dialog.is_none());
    assert_eq!(bench.app.focused().revision, revision);
    assert_eq!(saved(&bench), chosen(&[(PERSON, "Speaker")]));

    bench.press("shot_template_fields:1", CARDS);
    bench.press("template_fields_reset", FIELDS);
    save(&mut bench);
    assert!(bench.app.template_fields_dialog.is_none());
    assert_eq!(saved(&bench), TemplateFields::All);
}

#[test]
fn deleting_the_last_title_still_allows_resetting_the_shot() {
    let mut bench = Bench::new();
    choose(&mut bench, &[(PERSON, "Speaker")]);
    for clip in [PERSON, ROLE] {
        bench
            .app
            .send_operation(Operation::DeleteClip { clip }.inside(TEMPLATE));
        bench.settle();
    }
    assert_eq!(saved(&bench), TemplateFields::Selected(vec![]));
    bench.press("shot_template_fields:1", CARDS);
    bench.press("template_fields_reset", FIELDS);
    save(&mut bench);
    assert_eq!(saved(&bench), TemplateFields::All);
}

#[test]
fn a_blank_or_repeated_name_cannot_be_saved() {
    let mut bench = open();
    let revision = bench.app.focused().revision;
    for name in ["  ", "TEXT 2"] {
        bench.write_in("template_field_name:11", name, FIELDS);
        let reason = refusal(&bench);
        assert!(
            reason.contains("layer 11") || reason.contains("layer 12"),
            "{reason}"
        );
        save(&mut bench);
        assert_eq!(bench.app.focused().revision, revision);
        assert_eq!(drafted(&bench)[1], (PERSON, true, name));
    }
}

#[test]
fn a_shot_edited_since_the_dialog_opened_is_refused() {
    let mut bench = open();
    bench.write_in("template_field_name:11", "Speaker", FIELDS);
    bench.add_marker();
    bench.settle();
    assert!(
        dialog(&bench).draft(&bench.document()).is_ok(),
        "an edit elsewhere does not matter"
    );

    bench.app.send_operation(
        Operation::SetSolidColor {
            clip: BAR,
            color: SolidColor::default(),
        }
        .inside(TEMPLATE),
    );
    bench.settle();
    let reason = refusal(&bench);
    assert!(reason.contains("changed after you opened this"), "{reason}");
    bench.press("template_fields_reset", FIELDS);
    save(&mut bench);
    assert_eq!(saved(&bench), TemplateFields::All);
    assert_eq!(drafted(&bench)[1], (PERSON, true, "Speaker"));
}

#[test]
fn an_edit_that_lands_first_refuses_the_save_and_keeps_the_draft() {
    let mut bench = open();
    bench.write_in("template_field_name:11", "Speaker", FIELDS);
    // The app has not heard of the marker yet, so it sends an old revision.
    bench.add_marker();
    bench.press("template_fields_save", FIELDS);
    assert!(dialog(&bench).sent.is_some());
    bench.settle();
    bench.frame(Vec::new(), FIELDS);
    assert_eq!(bench.document().markers.len(), 1);
    assert_eq!(saved(&bench), TemplateFields::All);
    assert!(dialog(&bench).sent.is_none());
    assert_eq!(drafted(&bench)[1], (PERSON, true, "Speaker"));

    save(&mut bench);
    assert!(bench.app.template_fields_dialog.is_none());
    assert_eq!(
        saved(&bench),
        chosen(&[(BAR, "Colour"), (PERSON, "Speaker"), (ROLE, "Text 2")])
    );
}

#[test]
fn fields_can_be_saved_while_the_shot_is_open() {
    let mut bench = Bench::new();
    bench.app.open_shot(TEMPLATE);
    bench.settle();
    assert_eq!(bench.app.focused().open_timeline(), TEMPLATE);
    bench.press("shot_template_fields:1", CARDS);
    bench.press("template_field_offered:10", FIELDS);
    save(&mut bench);
    assert_eq!(saved(&bench), chosen(&[(PERSON, "Text"), (ROLE, "Text 2")]));
    assert_eq!(bench.app.focused().open_timeline(), TEMPLATE);
}

#[test]
fn a_read_only_project_keeps_the_draft_and_saves_nothing() {
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    use kinewright_project::{editing_session::Ja1EditingSession, storage_budget::StorageLimits};

    let temp = TempDirectory::new_in(&workspace_target_dir(), "template-fields-recovery");
    let mut bench = open();
    bench.write_in("template_field_name:11", "Speaker", FIELDS);
    let before = bench.document();
    let revision = bench.app.focused().revision;
    bench.app.template_fields_dialog.as_mut().unwrap().sent = Some(Sent {
        revision,
        fields: chosen(&[(PERSON, "Speaker")]),
    });
    let owner = Ja1EditingSession::new(
        temp.root(),
        &bench.app.focused().core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut attachment = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
    attachment.operation_panicked();
    bench.app.focused_mut().ja1 = Some(attachment);

    bench.press("template_fields_save", FIELDS);
    assert!(dialog(&bench).sent.is_none());
    assert_eq!(drafted(&bench)[1], (PERSON, true, "Speaker"));
    assert_eq!(bench.document(), before);

    bench.app.template_fields_dialog = None;
    bench.press("shot_template_fields:1", CARDS);
    assert!(bench.app.template_fields_dialog.is_none());
}

/// The outline colour of a shape is a field of its own.
#[test]
fn a_shape_offers_its_fill_and_its_outline_apart() {
    let shape = ClipId(40);
    let plain = CompositeId(2);
    let mut document = crate::graphic_copy_ui::tests::project();
    for operation in [
        Operation::AddTrack {
            track: crate::timeline_ui::empty_track(TrackId(90), TrackKind::Video),
        },
        Operation::AddShapeClip {
            track: TrackId(90),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(60),
            shape: ShapeKind::Ellipse,
            effects: Vec::new(),
        },
    ] {
        operation.inside(plain).apply(&mut document).unwrap();
    }
    let clip = &mut document.composites[1].tracks[1].clips[0];
    clip.id = shape;
    document.validate().unwrap();

    let mut bench = Bench::on(document);
    bench.press("shot_template_fields:2", CARDS);
    let layers = |bench: &Bench| -> Vec<_> {
        let rows = dialog(bench).rows.as_ref().unwrap();
        (rows.iter())
            .map(|row| (row.part.clip.0, row.part.outline, row.name.clone()))
            .collect()
    };
    let row = |clip, outline, name: &str| (clip, outline, name.to_owned());
    assert_eq!(
        layers(&bench),
        [
            row(20, false, "Colour"),
            row(40, false, "Colour 2"),
            row(40, true, "Outline colour"),
        ]
    );
    let outline = &dialog(&bench).rows.as_ref().unwrap()[2];
    assert!(
        outline.layer.ends_with("ellipse outline"),
        "{}",
        outline.layer
    );
    for hidden in [20, shape.0] {
        bench.press(&format!("template_field_offered:{hidden}"), FIELDS);
    }
    save(&mut bench);
    assert_eq!(
        bench.document().composite(plain).unwrap().template_fields,
        TemplateFields::Selected(vec![TemplateField {
            clip: shape,
            name: "Outline colour".to_owned(),
            outline: true,
        }])
    );
}
