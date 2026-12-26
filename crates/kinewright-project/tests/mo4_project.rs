//! MO4: a clip whose speed changes, in a saved project.

use std::fs;

use kinewright_core::{
    AssetId, AutomationCurve, Clip, ClipContent, ClipId, ColorDescription, CompositeId, Document,
    FrameSampling, Keyframe, KeyframeInterpolation, MediaAsset, MediaKind, MediaSourceFingerprint,
    Operation, Rational, TimeCode, TimeRemap, Track, TrackId, TrackKind,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::project::required_format_version;
use kinewright_project::{load_document, write_project_document};

/// Footage alone: one recording on one track.
fn project() -> Document {
    let source = TimeCode(0)..TimeCode(100);
    let mut clip = Clip::showing(ClipId(1), ClipContent::Media, source, TimeCode::ZERO);
    clip.asset = AssetId(1);
    let document = Document {
        duration: TimeCode(100),
        media_pool: vec![MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "/media/1.mov".into(),
            name: "recording".into(),
            duration: TimeCode(1_000),
            fps: Rational::default(),
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: MediaSourceFingerprint::unknown(),
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }],
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }],
        ..Document::default()
    };
    document.validate().unwrap();
    document
}

fn ramp() -> Operation {
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::EaseInOut,
        tangent_in: 0,
        tangent_out: 0,
    };
    Operation::SetClipTimeRemap {
        clip: ClipId(1),
        remap: TimeRemap {
            fractions: None,
            curve: AutomationCurve {
                keyframes: vec![key(-5, 1_000), key(90, 70_500)],
                motion: None,
            },
            duration: TimeCode(120),
            sampling: FrameSampling::Blend,
        },
    }
}

#[test]
fn mo4_a_ramp_is_saved_and_a_project_without_one_does_not_mention_it() {
    let directory = TempDirectory::new("mo4-project");
    let path = directory.path("edit.kinewright");
    let plain = project();
    write_project_document(&plain, &path, None).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    assert!(!before.contains("time_remap"), "{before}");

    let mut ramped = plain;
    ramp().apply(&mut ramped).unwrap();
    write_project_document(&ramped, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, ramped);

    // Inside a shot too, and gone without a trace once cleared.
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![ClipId(1)],
    };
    let mut grouped = ramped.clone();
    shot.apply(&mut grouped).unwrap();
    write_project_document(&grouped, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, grouped);
    let clear = Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 100,
    };
    clear.apply(&mut ramped).unwrap();
    write_project_document(&ramped, &path, None).unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("time_remap"));
}

/// Footage alone is format 1. A ramp on it is not something a reader of
/// format 1 knows.
#[test]
fn mo4_a_ramp_needs_the_second_file_format() {
    let mut document = project();
    assert_eq!(required_format_version(&document, None), 1);
    ramp().apply(&mut document).unwrap();
    assert_eq!(required_format_version(&document, None), 2);
}

/// A file with a curve that cannot play is refused and left as it was.
/// A change to the curve in a file.
type Change = fn(&mut serde_json::Value);

#[test]
fn mo4_a_file_with_a_broken_curve_is_refused() {
    let directory = TempDirectory::new("mo4-broken");
    let path = directory.path("edit.kinewright");
    let mut document = project();
    ramp().apply(&mut document).unwrap();
    write_project_document(&document, &path, None).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let changes: [(&str, Change); 4] = [
        ("no length", |remap| remap["duration"] = 0.into()),
        ("no points", |remap| {
            remap["curve"]["keyframes"] = serde_json::json!([]);
        }),
        ("a point past the end of the source", |remap| {
            remap["curve"]["keyframes"][1]["value"] = 2_000_000.into();
        }),
        ("a field nobody knows", |remap| remap["loop"] = true.into()),
    ];
    for (label, change) in changes {
        let mut wire = wire.clone();
        change(find(&mut wire).unwrap_or_else(|| panic!("no curve in the file")));
        let bytes = wire.to_string();
        fs::write(&path, &bytes).unwrap();
        assert!(load_document(&path).is_err(), "{label}");
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}

/// The one speed curve in a project file.
fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.contains_key("time_remap") {
                return fields.get_mut("time_remap");
            }
            fields.values_mut().find_map(find)
        }
        serde_json::Value::Array(items) => items.iter_mut().find_map(find),
        _ => None,
    }
}
