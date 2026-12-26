//! MO6: letter moves and letter spacing in a saved project.

use std::fs;

use kinewright_core::{
    ClipId, CompositeId, Document, Operation, ParamValue, Rational, TextMovePreset, TimeCode,
    Title, TitleAnimation, Track, TrackId, TrackKind, apply_batch,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::project::required_format_version;
use kinewright_project::{load_document, write_project_document};

const TITLE: ClipId = ClipId(1);

fn project() -> Document {
    let mut document = Document::default();
    let track = Track {
        id: TrackId(1),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    let title = Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(0),
        duration: TimeCode(90),
        title: Title {
            text: "Maya Chen".into(),
            ..Title::default()
        },
    };
    apply_batch(&mut document, &[Operation::AddTrack { track }, title]).unwrap();
    document
}

fn animate(animation: TitleAnimation) -> Operation {
    Operation::SetTitleAnimation {
        clip: TITLE,
        animation,
    }
}

fn letter_spacing(value: i64) -> Operation {
    Operation::SetTitleParam {
        clip: TITLE,
        name: "letter_spacing".into(),
        value: ParamValue::Integer(value),
    }
}

/// Spacing and two moves, cut in the middle of the entrance.
fn lettered() -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let rise = TextMovePreset::Rise;
    let mut document = project();
    let cut = Operation::SplitClip {
        clip: TITLE,
        at: TimeCode(4),
    };
    let edits = [
        letter_spacing(120),
        animate(TitleAnimation::Entrance(Some(rise.entrance(fps)))),
        animate(TitleAnimation::Exit(Some(rise.exit(fps)))),
        cut,
    ];
    apply_batch(&mut document, &edits).unwrap();
    document
}

#[test]
fn mo6_lettering_is_saved_and_a_project_without_it_does_not_mention_it() {
    let directory = TempDirectory::new("mo6-lettering");
    let path = directory.path("edit.kinewright");
    let plain = project();
    write_project_document(&plain, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("lettering"), "{before}");

    let document = lettered();
    write_project_document(&document, &path, None).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("hidden_before"), "{saved}");
    assert_eq!(load_document(&path).unwrap().0, document);

    // Inside a shot too, and gone without a trace once cleared.
    let mut grouped = document;
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Name".into(),
        clips: vec![TITLE],
    };
    shot.apply(&mut grouped).unwrap();
    write_project_document(&grouped, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, grouped);
    let mut cleared = plain;
    let edits = [letter_spacing(120), letter_spacing(0)];
    apply_batch(&mut cleared, &edits).unwrap();
    write_project_document(&cleared, &path, None).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

/// A title is format 1. Its letter moves are not something a reader of format 1
/// knows, and neither is its letter spacing.
#[test]
fn mo6_lettering_needs_the_second_file_format() {
    let fps = Rational::new(30, 1).unwrap();
    let document = project();
    assert_eq!(required_format_version(&document, None), 1);
    let rise = Some(TextMovePreset::Rise.entrance(fps));
    for edit in [animate(TitleAnimation::Entrance(rise)), letter_spacing(40)] {
        let mut document = document.clone();
        edit.apply(&mut document).unwrap();
        assert_eq!(required_format_version(&document, None), 2);
        let shot = Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Name".into(),
            clips: vec![TITLE],
        };
        shot.apply(&mut document).unwrap();
        assert_eq!(required_format_version(&document, None), 2);
    }
}

/// A file with a move no edit can make is refused and left as it was.
#[test]
fn mo6_a_file_with_broken_lettering_is_refused() {
    let directory = TempDirectory::new("mo6-broken");
    let path = directory.path("edit.kinewright");
    write_project_document(&lettered(), &path, None).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let hidden_only = serde_json::json!({ "hidden_before": 10 });
    let unknown = serde_json::json!({ "spacing": 10, "bounce": 1 });
    let too_far_apart = serde_json::json!({ "spacing": 1_001 });
    for (label, lettering) in [
        ("frames hidden from no move", hidden_only),
        ("a name it does not know", unknown),
        ("spacing out of range", too_far_apart),
    ] {
        let mut wire: serde_json::Value = serde_json::from_str(&text).unwrap();
        *find(&mut wire).unwrap_or_else(|| panic!("no lettering in {text}")) = lettering;
        let bytes = wire.to_string();
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err(), "{label}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}

/// The first lettering in a project file.
fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("lettering") {
                return fields.get_mut("lettering");
            }
            fields.values_mut().find_map(find)
        }
        serde_json::Value::Array(items) => items.iter_mut().find_map(find),
        _ => None,
    }
}
