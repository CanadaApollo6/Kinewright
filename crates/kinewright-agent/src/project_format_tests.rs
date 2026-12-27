use kinewright_core::{
    AssetId, Clip, ClipContent, ClipId, ColorDescription, CompositeId, Effect, EffectId,
    FormatCheck, Marker, MarkerId, MediaAsset, MediaKind, MediaSourceFingerprint, ParamValue,
    TimeCode, Title, Track, TrackId, TrackKind,
};

use super::*;

const WIDE: (u32, u32) = (1920, 1080);
const TALL: (u32, u32) = (1080, 1920);
const BACK: &str = "from 1920x1080 at 30 fps to 1080x1920 at 30 fps and back";

/// Wide footage under a title.
fn project() -> Document {
    let track = |id, content, asset| {
        let span = TimeCode::ZERO..TimeCode(30);
        let mut clip = Clip::showing(ClipId(id), content, span, TimeCode::ZERO);
        clip.asset = AssetId(asset);
        Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }
    };
    let document = Document {
        duration: TimeCode(30),
        tracks: vec![
            track(1, ClipContent::Media, 1),
            track(2, ClipContent::Title(Title::default()), 0),
        ],
        media_pool: vec![MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "/media/1.mov".into(),
            name: "1.mov".to_owned(),
            duration: TimeCode(90),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some(WIDE),
            source_fingerprint: MediaSourceFingerprint::unknown(),
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }],
        fps: Rational::new(30, 1).unwrap(),
        ..Document::default()
    };
    document.validate().unwrap();
    document
}

fn format(resolution: (u32, u32), keep_shapes: bool) -> Operation {
    Operation::SetProjectFormat {
        resolution,
        fps: Rational::new(30, 1).unwrap(),
        keep_shapes,
    }
}

#[test]
fn a_plan_with_one_new_size_says_what_that_does() {
    let document = project();
    let direct = preview(&document, &[format(TALL, true)]).unwrap();
    assert_eq!(
        direct["cropped_or_fitted_clips"],
        json!({"total": 1, "listed": [1]})
    );
    assert_eq!(direct.get("stretched_clips"), None);
    assert_eq!(direct["titles_laid_out_again"], 1);
    for operations in [
        vec![format(WIDE, false), format(TALL, true)],
        vec![format(TALL, true), format(TALL, false)],
    ] {
        assert_eq!(preview(&document, &operations).as_ref(), Some(&direct));
    }
    for operations in [
        vec![],
        vec![format(WIDE, true)],
        vec![Operation::DeleteClip { clip: ClipId(1) }],
    ] {
        assert_eq!(preview(&document, &operations), None);
    }
}

fn effect(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

/// Clip 1 is masked footage, and clip 2 a title off the centre.
fn masked() -> Document {
    let mut document = project();
    document.tracks[0].clips[0].effects = vec![effect(1, "mask", &[("center_x_percent", 70)])];
    document.tracks[1].clips[0].effects = vec![effect(1, "transform", &[("x_percent", 25)])];
    document.validate().unwrap();
    document
}

/// The first step crops the footage and slides its mask, and the second only
/// stretches it.
#[test]
fn each_new_size_in_a_plan_is_told_once() {
    let one = json!({"total": 1, "listed": [1]});
    let mask = json!({"total": 1, "listed": [{"clip": 1, "check": "mask"}]});
    let square = (1080, 1080);
    let seen = preview(&masked(), &[format(TALL, true), format(square, false)]).unwrap();
    assert_eq!(seen["cropped_or_fitted_clips"], one);
    assert_eq!(seen["stretched_clips"], one);
    assert_eq!(seen["to_check"], mask);
    assert_eq!(seen["titles_laid_out_again"], 1);
    assert_eq!(
        seen["moved_layers"],
        json!({"total": 1, "listed": [{
            "clip": 2,
            "position": [[480, 0], [270, 0]],
            "size": [[1920, 1080], [1080, 1080]],
            "moves": false,
        }]})
    );

    // Back again: the crop stays, and the title is where it was.
    let seen = preview(&masked(), &[format(TALL, true), format(WIDE, false)]).unwrap();
    assert_eq!(seen["cropped_or_fitted_clips"], one);
    assert_eq!(seen["stretched_clips"], one);
    assert_eq!(seen["to_check"], mask);
    assert_eq!(seen["moved_layers"], json!({"total": 0, "listed": []}));
}

/// A fitted still that a later size leaves alone, because it fills that frame,
/// is told where it ends up, not where the size between left it.
#[test]
fn a_moved_layer_is_told_where_the_whole_plan_leaves_it() {
    let square = (1080, 1080);
    let mut document = project();
    let (x, y, fine) = kinewright_core::scale_to_frame_fit(square, WIDE);
    let fit = [
        ("scale_x_percent", x),
        ("scale_y_percent", y),
        ("scale_fine_hundredths", fine),
    ];
    document.media_pool[0].kind = MediaKind::Image;
    document.media_pool[0].resolution = Some(square);
    document.tracks[0].clips[0].effects = vec![effect(1, "transform", &fit)];
    document.validate().unwrap();
    let moved = |operations: &[Operation]| {
        let seen = preview(&document, operations).unwrap();
        seen["moved_layers"].clone()
    };
    let small = || format((720, 720), true);
    let sizes = |layers: Value| layers["listed"][0]["size"].clone();
    assert_eq!(sizes(moved(&[small()])), json!([[1080, 1080], [720, 720]]));
    assert_eq!(
        sizes(moved(&[small(), format(WIDE, false)])),
        json!([[1080, 1080], WIDE])
    );
    assert_eq!(
        moved(&[small(), format(square, false)]),
        json!({"total": 0, "listed": []})
    );
}

/// The places are the ones a new size gives, not what other edits of the plan
/// make of them.
#[test]
fn a_moved_layer_is_told_as_the_last_new_size_leaves_it() {
    let moved = |operations: &[Operation]| {
        let seen = preview(&masked(), operations).unwrap();
        seen["moved_layers"]["listed"].clone()
    };
    let title = |position: [i64; 2], size: [i64; 2]| {
        json!([{
            "clip": 2,
            "position": [[480, 0], position],
            "size": [WIDE, size],
            "moves": false,
        }])
    };
    let square = (1080, 1080);
    let delete = || Operation::DeleteClip { clip: ClipId(2) };
    let small = || format((720, 720), false);
    let gone = [format(TALL, true), format(square, false), delete(), small()];
    assert_eq!(moved(&gone), title([270, 0], [1080, 1080]));
    let back = [format(TALL, true), format(WIDE, false), delete(), small()];
    assert_eq!(moved(&back), json!([]));

    let push = Operation::SetEffectParam {
        clip: ClipId(2),
        effect: EffectId(1),
        name: "x_percent".to_owned(),
        value: ParamValue::Integer(50),
    };
    let pushed = [format(TALL, true), push, format(TALL, false)];
    assert_eq!(moved(&pushed), title([270, 0], [1080, 1920]));
}

/// The plan puts masked footage in a shot between two new sizes.
#[test]
fn a_clip_that_changes_timeline_is_listed_once() {
    let make = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Card".to_owned(),
        clips: vec![ClipId(1)],
    };
    let plan = [format(TALL, true), make, format((1080, 1080), true)];
    let seen = preview(&masked(), &plan).unwrap();
    assert_eq!(
        seen["to_check"],
        json!({"total": 1, "listed": [{"clip": 1, "check": "mask"}]})
    );
}

#[test]
fn a_clip_added_earlier_in_the_plan_counts() {
    let mut document = project();
    for track in &mut document.tracks {
        track.clips.clear();
    }
    document.duration = TimeCode::ZERO;
    let add = Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode::ZERO..TimeCode(30),
    };
    let seen = preview(&document, &[add, format(TALL, true)]).unwrap();
    assert_eq!(seen["cropped_or_fitted_clips"]["total"], 1);
}

/// A shot that is kept by the first step and resized by the second is resized.
#[test]
fn a_shot_is_listed_as_resized_or_kept() {
    let mut document = project();
    let make = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Card".to_owned(),
        clips: vec![ClipId(2)],
    };
    make.apply(&mut document).unwrap();
    let (one, none) = (
        json!({"total": 1, "listed": [1]}),
        json!({"total": 0, "listed": []}),
    );
    let square = (1080, 1080);
    document.composites[0].resolution = square;
    let there = preview(&document, &[format(square, false)]).unwrap();
    assert_eq!(there["resized_composites"], none);
    assert_eq!(there["kept_composites"], one);
    for first in [
        format(square, false),
        format(square, false).inside(CompositeId(1)),
    ] {
        let back = preview(&document, &[first, format(WIDE, false)]).unwrap();
        assert_eq!(back["resized_composites"], one);
        assert_eq!(back["kept_composites"], none);
    }
}

#[test]
fn the_preview_names_a_title_with_no_room() {
    let preview = preview(&project(), &[format((16, 16), true)]).unwrap();
    assert_eq!(
        preview["to_check"]["listed"],
        json!([{"clip": 2, "check": FormatCheck::TitleFit}])
    );
    assert_eq!(json!(FormatCheck::TitleFit), json!("title_fit"));
}

#[test]
fn the_person_is_told_the_old_and_the_new_format() {
    let document = project();
    let to_tall = "from 1920x1080 at 30 fps to 1080x1920 at 30 fps";
    let delete = |clip| Operation::DeleteClip { clip: ClipId(clip) };
    let marker = || Operation::AddMarker {
        marker: Marker {
            id: MarkerId(1),
            position: TimeCode(4),
            label: String::new(),
            color_token: 0,
        },
    };
    for (operations, expected) in [
        (vec![format(TALL, true)], Some(to_tall)),
        (
            vec![format((640, 640), true), format(TALL, true)],
            Some(to_tall),
        ),
        (vec![delete(1), format(TALL, true)], Some(to_tall)),
        (vec![format(WIDE, true)], None),
        // What the first step did to the clips stays.
        (vec![format(TALL, true), format(WIDE, true)], Some(BACK)),
        (
            vec![format(TALL, true), delete(1), delete(2), format(WIDE, true)],
            Some(BACK),
        ),
        (vec![marker(), format(TALL, true)], Some(to_tall)),
        (
            vec![delete(1), delete(2), format(TALL, true), format(WIDE, true)],
            None,
        ),
        // Nothing is left to change by then.
        (vec![delete(1), delete(2), format(TALL, true)], None),
        // It does not apply.
        (vec![format((1081, 1920), true)], None),
        (vec![delete(1)], None),
    ] {
        assert_eq!(changed(&document, &operations).as_deref(), expected);
    }
    // A project whose only clips are in a shot has clips.
    let mut shot = document.clone();
    let make = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Card".to_owned(),
        clips: vec![ClipId(1), ClipId(2)],
    };
    make.apply(&mut shot).unwrap();
    let shown: Vec<_> = (shot.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| delete(clip.id.0)))
        .collect();
    for hide in shown {
        hide.apply(&mut shot).unwrap();
    }
    assert_eq!(shot.every_clip().count(), 2);
    let inside = format(TALL, true).inside(CompositeId(1));
    for operation in [format(TALL, true), inside] {
        assert_eq!(
            changed(&shot, std::slice::from_ref(&operation)).as_deref(),
            Some(to_tall)
        );
        let back = [operation, format(WIDE, false)];
        assert_eq!(changed(&shot, &back).as_deref(), Some(BACK));
    }
    let film = Operation::SetProjectFormat {
        resolution: WIDE,
        fps: Rational::new(24_000, 1_001).unwrap(),
        keep_shapes: false,
    };
    assert_eq!(
        changed(&document, std::slice::from_ref(&film)),
        None,
        "it is refused"
    );
    let mut empty = document;
    empty.tracks.clear();
    assert_eq!(changed(&empty, &[film]), None, "nothing counts frames");
}
