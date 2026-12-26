//! MO5: a track matte in a saved project.

use std::fs;

use kinewright_core::{
    ClipId, CompositeId, Document, MatteChannel, Operation, SolidColor, TimeCode, Track, TrackId,
    TrackKind, TrackMatte, apply_batch,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::project::required_format_version;
use kinewright_project::{load_document, write_project_document};

/// Two solid clips, one over the other.
fn project() -> Document {
    let mut document = Document::default();
    let edits: Vec<_> = [1, 2]
        .into_iter()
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
    apply_batch(&mut document, &edits).unwrap();
    document
}

fn matte(clip: u64, track: u64) -> Operation {
    Operation::SetClipTrackMatte {
        clip: ClipId(clip),
        matte: Some(TrackMatte {
            track: TrackId(track),
            channel: MatteChannel::Luma,
            invert: true,
        }),
    }
}

#[test]
fn mo5_a_matte_is_saved_and_a_project_without_one_does_not_mention_it() {
    let directory = TempDirectory::new("mo5-project");
    let path = directory.path("edit.kinewright");
    let plain = project();
    write_project_document(&plain, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("matte"), "{before}");

    let mut matted = plain.clone();
    matte(1, 2).apply(&mut matted).unwrap();
    write_project_document(&matted, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, matted);

    // Inside a shot too, and gone without a trace once cleared.
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![ClipId(1), ClipId(2)],
    };
    let mut grouped = matted.clone();
    shot.apply(&mut grouped).unwrap();
    write_project_document(&grouped, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, grouped);
    let clear = Operation::SetClipTrackMatte {
        clip: ClipId(1),
        matte: None,
    };
    clear.apply(&mut matted).unwrap();
    write_project_document(&matted, &path, None).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
}

/// Footage alone is format 1. A matte on it is not something a reader of
/// format 1 knows.
#[test]
fn mo5_a_matte_needs_the_second_file_format() {
    let mut document = project();
    for clip in document
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
    {
        clip.content = kinewright_core::ClipContent::Title(kinewright_core::Title::default());
    }
    document.validate().unwrap();
    assert_eq!(required_format_version(&document, None), 1);
    matte(1, 2).apply(&mut document).unwrap();
    assert_eq!(required_format_version(&document, None), 2);
}

/// Neither is a shape.
#[test]
fn a_shape_needs_the_second_file_format() {
    let mut document = Document::default();
    let shape = kinewright_core::ClipContent::Shape(kinewright_core::ShapeKind::Ellipse);
    for operation in [
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        },
        Operation::AddTitle {
            track: TrackId(1),
            at: TimeCode(0),
            duration: TimeCode(30),
            title: kinewright_core::Title::default(),
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    assert_eq!(required_format_version(&document, None), 1);
    let added = Operation::AddShapeClip {
        track: TrackId(1),
        timeline_start: TimeCode(30),
        duration: TimeCode(30),
        shape: kinewright_core::ShapeKind::Ellipse,
        effects: Vec::new(),
    };
    added.apply(&mut document).unwrap();
    assert_eq!(document.tracks[0].clips[1].content, shape);
    assert_eq!(required_format_version(&document, None), 2);

    let directory = TempDirectory::new("shape-format");
    let path = directory.path("edit.kinewright");
    write_project_document(&document, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, document);
}

/// A file that names a missing track is refused and left as it was.
#[test]
fn mo5_a_file_with_a_broken_matte_is_refused() {
    let directory = TempDirectory::new("mo5-broken");
    let path = directory.path("edit.kinewright");
    let mut document = project();
    matte(1, 2).apply(&mut document).unwrap();
    write_project_document(&document, &path, None).unwrap();
    let mut wire: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let text = wire.to_string();
    for (label, track) in [("its own track", 1), ("a missing one", 9)] {
        wire = serde_json::from_str(&text).unwrap();
        let clip = find(&mut wire).unwrap_or_else(|| panic!("no matte in {text}"));
        clip["track"] = track.into();
        let bytes = wire.to_string();
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err(), "{label}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}

/// The one matte in a project file.
fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("track_matte") {
                return fields.get_mut("track_matte");
            }
            fields.values_mut().find_map(find)
        }
        serde_json::Value::Array(items) => items.iter_mut().find_map(find),
        _ => None,
    }
}
