//! Which layers of a shot its author offers for editing, through edits, undo
//! and reload.

use kinewright_core::{undo::*, *};

const SHOT: CompositeId = CompositeId(1);
const VIDEO: TrackId = TrackId(1);

fn field(clip: u64, name: &str) -> TemplateField {
    TemplateField {
        clip: ClipId(clip),
        name: name.to_owned(),
        outline: false,
    }
}

fn selected(fields: &[(u64, &str)]) -> TemplateFields {
    TemplateFields::Selected(fields.iter().map(|(id, name)| field(*id, name)).collect())
}

fn set(fields: TemplateFields) -> Operation {
    Operation::SetTemplateFields {
        composite: SHOT,
        fields,
    }
}

fn title(track: TrackId, at: i64) -> Operation {
    Operation::AddTitle {
        track,
        at: TimeCode(at),
        duration: TimeCode(10),
        title: Title {
            text: "words".to_owned(),
            ..Title::default()
        },
    }
}

fn solid(track: TrackId, at: i64) -> Operation {
    Operation::AddSolidClip {
        track,
        timeline_start: TimeCode(at),
        duration: TimeCode(10),
        color: SolidColor { r: 1, g: 2, b: 3 },
    }
}

fn track(id: u64, kind: TrackKind) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

/// Shot 1 holds a solid (1), titles (2, 3) and an adjustment (4) in a row.
fn project() -> Document {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1920, 1080),
        ..Document::default()
    };
    let add = Operation::AddComposite {
        composite: SHOT,
        name: "Lower third".to_owned(),
    };
    let inside = [
        track(1, TrackKind::Video),
        track(2, TrackKind::Video),
        solid(VIDEO, 0),
        title(VIDEO, 10),
        title(VIDEO, 20),
        Operation::AddAdjustmentClip {
            track: VIDEO,
            timeline_start: TimeCode(30),
            duration: TimeCode(10),
            effects: Vec::new(),
        },
    ];
    apply(&mut document, &add);
    for operation in inside {
        apply(&mut document, &operation.inside(SHOT));
    }
    document
}

fn apply(document: &mut Document, operation: &Operation) {
    operation.apply(document).expect("the edit applies");
    document.validate().expect("the project stays valid");
}

fn fields(document: &Document) -> &TemplateFields {
    &document.composite(SHOT).unwrap().template_fields
}

fn delete(clip: u64) -> Operation {
    Operation::DeleteClip { clip: ClipId(clip) }.inside(SHOT)
}

#[test]
fn unconfigured_empty_and_named_fields_save_differently() {
    let mut document = project();
    let plain = serde_json::to_string(&document).unwrap();
    assert!(!plain.contains("template_fields"));
    for (choice, wire) in [
        (selected(&[]), serde_json::json!({"selected": []})),
        (
            selected(&[(3, "Role"), (1, "Accent")]),
            serde_json::json!({"selected": [{"clip": 3, "name": "Role"}, {"clip": 1, "name": "Accent"}]}),
        ),
    ] {
        apply(&mut document, &set(choice.clone()));
        let saved = serde_json::to_value(&document).unwrap();
        assert_eq!(saved["composites"][0]["template_fields"], wire);
        let reopened: Document = serde_json::from_value(saved).unwrap();
        reopened.validate().unwrap();
        assert_eq!(reopened, document);
        assert_eq!(fields(&reopened), &choice);
    }
    apply(&mut document, &set(TemplateFields::All));
    assert_eq!(serde_json::to_string(&document).unwrap(), plain);
}

#[test]
fn the_operation_requires_an_explicit_choice() {
    let parse = |value| serde_json::from_value::<Operation>(value);
    let all = serde_json::json!({"SetTemplateFields": {"composite": 1, "fields": "all"}});
    assert_eq!(parse(all).unwrap(), set(TemplateFields::All));
    for malformed in [
        serde_json::json!({"SetTemplateFields": {"composite": 1}}),
        serde_json::json!({"SetTemplateFields": {"composite": 1, "fields": null}}),
        serde_json::json!({"SetTemplateFields": {"composite": 1, "fields": {"selected": [{"clip": 1, "name": "A", "text": "x"}]}}}),
    ] {
        assert!(parse(malformed.clone()).is_err(), "{malformed}");
    }
    let schema = serde_json::to_value(schemars::schema_for!(Operation)).unwrap();
    let variant = (schema["oneOf"].as_array().unwrap().iter())
        .find_map(|variant| variant["properties"].get("SetTemplateFields"))
        .unwrap();
    assert_eq!(
        variant["required"],
        serde_json::json!(["composite", "fields"])
    );
}

#[test]
fn malformed_choices_are_refused_by_edits_and_by_loading() {
    let document = project();
    let long = "n".repeat(TEMPLATE_FIELD_NAME_MAX_BYTES + 1);
    let many: Vec<_> = (0..=TEMPLATE_FIELDS_MAX as u64)
        .map(|id| field(id, &format!("n{id}")))
        .collect();
    for bad in [
        selected(&[(2, "")]),
        selected(&[(2, " Name")]),
        selected(&[(2, "Na\nme")]),
        selected(&[(2, &long)]),
        selected(&[(2, "Name"), (3, "nAME")]),
        selected(&[(2, "Name"), (2, "Role")]),
        selected(&[(4, "Adjustment")]),
        selected(&[(99, "Missing")]),
        TemplateFields::Selected(many),
    ] {
        let mut edited = document.clone();
        let error = set(bad.clone()).apply(&mut edited).unwrap_err();
        assert!(
            matches!(error, OpError::InvalidTemplateFields { .. }),
            "{error}"
        );
        assert_eq!(edited, document);
        edited.composites[0].template_fields = bad;
        assert_eq!(edited.validate(), Err(error));
    }
    let longest = "n".repeat(TEMPLATE_FIELD_NAME_MAX_BYTES);
    apply(&mut document.clone(), &set(selected(&[(2, &longest)])));
    for missing in [MAIN_TIMELINE, CompositeId(9)] {
        let edit = Operation::SetTemplateFields {
            composite: missing,
            fields: TemplateFields::All,
        };
        assert_eq!(
            edit.apply(&mut document.clone()),
            Err(OpError::MissingComposite(missing))
        );
    }
}

#[test]
fn fields_follow_the_shot_while_it_is_open() {
    let mut document = project();
    let choice = selected(&[(2, "Speaker"), (1, "Accent")]);
    apply(&mut document, &set(choice.clone()));

    let mut open = document.opened_at(SHOT).unwrap();
    open.validate().unwrap();
    assert_eq!(open.opened.as_ref().unwrap().template_fields, choice);
    assert_eq!(open.composites[0].template_fields, TemplateFields::All);
    assert_eq!(open.opened_at(MAIN_TIMELINE).unwrap(), document);

    apply(&mut open, &set(selected(&[(3, "Role"), (1, "Accent")])));
    apply(&mut open, &Operation::DeleteClip { clip: ClipId(3) });
    let closed = open.opened_at(MAIN_TIMELINE).unwrap();
    assert_eq!(fields(&closed), &selected(&[(1, "Accent")]));

    apply(&mut document, &set(selected(&[(3, "Role")])).inside(SHOT));
    assert_eq!(fields(&document), &selected(&[(3, "Role")]));
}

#[test]
fn a_reused_clip_id_does_not_inherit_a_field() {
    let mut document = project();
    apply(&mut document, &delete(4));
    apply(
        &mut document,
        &set(selected(&[(2, "Speaker"), (3, "Role")])),
    );
    let batch = vec![delete(3), title(VIDEO, 20).inside(SHOT)];
    let mut history =
        History::new(document, RetentionPolicy::NeverFold, RoleBounds::ORDINARY).unwrap();
    history.execute(Command::DoBatch(batch)).unwrap();
    let mut document = history.document().as_ref().clone();
    assert!(document.every_clip().any(|clip| clip.id == ClipId(3)));
    assert_eq!(fields(&document), &selected(&[(2, "Speaker")]));

    apply(&mut document, &delete(2));
    assert_eq!(fields(&document), &selected(&[]));
}

#[test]
fn undo_and_redo_restore_fields_with_their_layer() {
    let mut document = project();
    let choice = selected(&[(3, "Role"), (2, "Speaker")]);
    let mut history = History::new(
        document.clone(),
        RetentionPolicy::NeverFold,
        RoleBounds::ORDINARY,
    )
    .unwrap();
    for operation in [set(choice.clone()), delete(3)] {
        apply(&mut document, &operation);
        history.execute(Command::Do(operation)).unwrap();
    }
    let pruned = selected(&[(2, "Speaker")]);
    assert_eq!(fields(history.document().as_ref()), &pruned);
    history.execute(Command::Undo).unwrap();
    assert_eq!(fields(history.document().as_ref()), &choice);
    history.execute(Command::Undo).unwrap();
    assert_eq!(fields(history.document().as_ref()), &TemplateFields::All);
    history.execute(Command::Redo).unwrap();
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document().as_ref(), &document);

    let bytes = history.record().encode().unwrap();
    let mut reopened = Record::decode(&bytes, RoleBounds::ORDINARY)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.document().as_ref(), &document);
    reopened.execute(Command::Undo).unwrap();
    assert_eq!(fields(reopened.document().as_ref()), &choice);
}
