use kinewright_core::{
    AssetId, Clip, ClipContent, ClipId, ColorDescription, CompositeId, FormatCheck, MediaAsset,
    MediaKind, MediaSourceFingerprint, TimeCode, Title, Track, TrackId, TrackKind,
};

use super::*;

const WIDE: (u32, u32) = (1920, 1080);
const TALL: (u32, u32) = (1080, 1920);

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
fn the_preview_is_of_the_size_the_plan_ends_with() {
    let document = project();
    let direct = preview(&document, &[format(TALL, true)]).unwrap();
    assert_eq!(
        direct["cropped_or_fitted_clips"],
        json!({"total": 1, "listed": [1]})
    );
    assert_eq!(direct["titles_laid_out_again"], 1);
    for operations in [
        vec![format(WIDE, false), format(TALL, true)],
        vec![format((640, 640), false), format(TALL, true)],
        vec![format(TALL, true), format(TALL, false)],
        vec![format(TALL, true).inside(CompositeId(1))],
    ] {
        assert_eq!(preview(&document, &operations).as_ref(), Some(&direct));
    }
    for operations in [
        vec![],
        vec![format(WIDE, true)],
        vec![format(TALL, true), format(WIDE, true)],
        vec![Operation::DeleteClip { clip: ClipId(1) }],
    ] {
        assert_eq!(preview(&document, &operations), None);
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
    for (operations, expected) in [
        (vec![format(TALL, true)], Some(to_tall)),
        (
            vec![format((640, 640), true), format(TALL, true)],
            Some(to_tall),
        ),
        (vec![delete(1), format(TALL, true)], Some(to_tall)),
        (vec![format(WIDE, true)], None),
        (vec![format(TALL, true), format(WIDE, true)], None),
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
        assert_eq!(changed(&shot, &[operation]).as_deref(), Some(to_tall));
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
