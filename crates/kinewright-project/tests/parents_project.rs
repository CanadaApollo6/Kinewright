//! Layer parenting in a saved project.

use std::fs;

use kinewright_core::{
    ClipContent, ClipId, CompositeId, Document, Effect, EffectId, Operation, ParamValue,
    SolidColor, TimeCode, Title, Track, TrackId, TrackKind, apply_batch,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::project::required_format_version;
use kinewright_project::{load_document, write_project_document};

/// Three solids over each other, the lowest one turned.
fn project() -> Document {
    let mut document = Document::default();
    let mut edits: Vec<_> = (1..=3)
        .flat_map(|id| {
            let track = Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            };
            let solid = Operation::AddSolidClip {
                track: TrackId(id),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                color: SolidColor { r: 9, g: 9, b: 9 },
            };
            [Operation::AddTrack { track }, solid]
        })
        .collect();
    edits.push(Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: [(
                "rotation_centidegrees".to_owned(),
                ParamValue::Integer(3_000),
            )]
            .into(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        },
    });
    apply_batch(&mut document, &edits).unwrap();
    document
}

fn follow(clip: u64, parent: Option<u64>, keep_at: Option<i64>) -> Operation {
    Operation::SetClipParent {
        clip: ClipId(clip),
        parent: parent.map(ClipId),
        keep_at: keep_at.map(TimeCode),
        offset: None,
    }
}

#[test]
fn a_parent_is_saved_and_a_project_without_one_does_not_mention_it() {
    let directory = TempDirectory::new("parents-project");
    let path = directory.path("edit.kinewright");
    let plain = project();
    write_project_document(&plain, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("\"parent\""), "{before}");

    let mut linked = plain.clone();
    // One with an offset, one without.
    let links = [follow(2, Some(1), Some(10)), follow(3, Some(2), None)];
    apply_batch(&mut linked, &links).unwrap();
    write_project_document(&linked, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, linked);

    let mut grouped = linked.clone();
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![ClipId(1), ClipId(2), ClipId(3)],
    };
    shot.apply(&mut grouped).unwrap();
    write_project_document(&grouped, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, grouped);

    let clear = [follow(3, None, None), follow(2, None, None)];
    apply_batch(&mut linked, &clear).unwrap();
    write_project_document(&linked, &path, None).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

/// A reader of format 1 does not know that a layer can follow another one.
#[test]
fn a_parent_needs_the_second_file_format() {
    let mut document = project();
    for clip in (document.tracks.iter_mut()).flat_map(|track| &mut track.clips) {
        clip.content = ClipContent::Title(Title::default());
        clip.effects.clear();
    }
    document.validate().unwrap();
    assert_eq!(required_format_version(&document, None), 1);
    follow(2, Some(1), None).apply(&mut document).unwrap();
    assert_eq!(required_format_version(&document, None), 2);
}

/// A file with a loop, a missing parent or an offset out of range is refused and
/// left as it was.
#[test]
fn a_file_with_a_broken_parent_is_refused() {
    let directory = TempDirectory::new("parents-broken");
    let path = directory.path("edit.kinewright");
    let mut document = project();
    apply_batch(&mut document, &[follow(2, Some(1), Some(0))]).unwrap();
    write_project_document(&document, &path, None).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let refused = |label: &str, change: &dyn Fn(&mut serde_json::Value)| {
        let mut broken = wire.clone();
        change(find(&mut broken).expect("the file has a parent"));
        let bytes = broken.to_string();
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err(), "{label}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    };
    refused("itself", &|link| link["clip"] = 2.into());
    refused("a missing clip", &|link| link["clip"] = 9.into());
    refused("an unknown field", &|link| link["speed"] = 1.into());
    refused("a huge offset", &|link| {
        link["offset"]["shift"] = serde_json::json!([i64::MAX, 0]);
    });
    refused("a mirrored offset", &|link| {
        link["offset"]["turn"] = serde_json::json!([-1_000_000_000, 0, 0, 1_000_000_000]);
    });
}

/// The one link in a project file.
fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("parent") {
                return fields.get_mut("parent");
            }
            fields.values_mut().find_map(find)
        }
        serde_json::Value::Array(items) => items.iter_mut().find_map(find),
        _ => None,
    }
}
