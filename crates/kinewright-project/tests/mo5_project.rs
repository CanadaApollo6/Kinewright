//! MO5: track mattes and masks with windows in a saved project.

use std::fs;

use kinewright_core::{
    AutomationCurve, ClipId, CompositeId, Document, Effect, EffectId, Keyframe,
    KeyframeInterpolation, MatteChannel, Operation, ParamValue, SolidColor, TimeCode, Track,
    TrackId, TrackKind, TrackMatte, apply_batch,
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

/// Footage with an old mask and an old key is format 1. A window or a screen
/// key on it is not something a reader of format 1 knows, whether it is stored
/// as a value or as a key. The file says so, comes back as it was, and is
/// refused when the format it names is newer than this reader.
#[test]
fn mo5_windows_and_screen_keys_need_the_second_file_format() {
    let effect = |name: &str, parameters: &[(&str, i64)]| Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: name.into(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
    };
    let keyed = |name: &str, parameter: &str| {
        let mut effect = effect(name, &[]);
        effect.keyframes.insert(
            parameter.into(),
            AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode(4),
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
                motion: None,
            },
        );
        effect
    };
    let directory = TempDirectory::new("mo5-format");
    for (index, (effect, version)) in [
        (effect("mask", &[("width_percent", 60), ("invert", 1)]), 1),
        (effect("chroma_key", &[("threshold_percent", 17)]), 1),
        (effect("mask", &[("window_count", 1)]), 2),
        (keyed("mask", "window_count"), 2),
        (effect("chroma_key", &[("method_token", 1)]), 2),
        (effect("chroma_key", &[("screen_spill_percent", 40)]), 2),
        (keyed("chroma_key", "method_token"), 2),
    ]
    .into_iter()
    .enumerate()
    {
        let path = directory.path(&format!("edit-{index}.kinewright"));
        let mut document = project();
        for clip in document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            clip.content = kinewright_core::ClipContent::Title(kinewright_core::Title::default());
        }
        let label = format!("{effect:?}");
        Operation::AddEffect {
            clip: ClipId(1),
            effect,
        }
        .apply(&mut document)
        .unwrap();
        assert_eq!(required_format_version(&document, None), version, "{label}");
        write_project_document(&document, &path, None).unwrap();
        assert_eq!(load_document(&path).unwrap().0, document, "{label}");
        let mut wire: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        wire["format_version"] = 99.into();
        let bytes = wire.to_string();
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err(), "{label}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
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

/// A mask saved before windows existed comes back and is written again byte for
/// byte. Windows are saved, and a file with one nobody could have made is
/// refused and left as it was.
#[test]
fn mo5_an_old_mask_is_saved_as_it_was_and_windows_are_checked() {
    let directory = TempDirectory::new("mo5-masks");
    let path = directory.path("edit.kinewright");
    let mask = |parameters: &[(&str, i64)]| {
        let effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "mask".into(),
            parameters: (parameters.iter())
                .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: std::collections::BTreeMap::new(),
        };
        let mut document = project();
        Operation::AddEffect {
            clip: ClipId(1),
            effect,
        }
        .apply(&mut document)
        .unwrap();
        document
    };
    let old = mask(&[
        ("shape_token", 2),
        ("center_x_percent", 40),
        ("center_y_percent", 50),
        ("width_percent", 60),
        ("height_percent", 70),
        ("feather_percent", 10),
        ("invert", 1),
    ]);
    write_project_document(&old, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("window"), "{before}");
    let loaded = load_document(&path).unwrap().0;
    assert_eq!(loaded, old);
    write_project_document(&loaded, &path, None).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);

    let windows = mask(&[
        ("window_count", 4),
        ("combine_token", 1),
        ("window3_center_x_basis_points", 12_345),
        ("window3_rotation_centidegrees", -4_500),
    ]);
    write_project_document(&windows, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, windows);
    let good = fs::read_to_string(&path).unwrap();
    for (from, to) in [("12345", "20001"), ("-4500", "-18001")] {
        let bad = good.replace(from, to);
        assert_ne!(bad, good);
        fs::write(&path, &bad).unwrap();
        assert!(load_document(&path).is_err(), "{to}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
}

/// A key saved before it could take a screen out is written again byte for
/// byte, and a screen key with a value out of bounds is refused at load.
#[test]
fn mo5_an_old_key_is_saved_as_it_was_and_a_screen_key_is_checked() {
    let directory = TempDirectory::new("mo5-keys");
    let path = directory.path("edit.kinewright");
    let key = |parameters: &[(&str, i64)]| {
        let effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "chroma_key".into(),
            parameters: (parameters.iter())
                .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: std::collections::BTreeMap::new(),
        };
        let mut document = project();
        Operation::AddEffect {
            clip: ClipId(1),
            effect,
        }
        .apply(&mut document)
        .unwrap();
        document
    };
    let old = key(&[("key_green", 190), ("threshold_percent", 17)]);
    write_project_document(&old, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("method_token") && !before.contains("screen_"));
    let loaded = load_document(&path).unwrap().0;
    assert_eq!(loaded, old);
    write_project_document(&loaded, &path, None).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);

    let screen = key(&[("method_token", 1), ("screen_removal_percent", 87)]);
    write_project_document(&screen, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, screen);
    let good = fs::read_to_string(&path).unwrap();
    let bad = good.replace("87", "97");
    assert_ne!(bad, good);
    fs::write(&path, &bad).unwrap();
    assert!(load_document(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), bad);
}
