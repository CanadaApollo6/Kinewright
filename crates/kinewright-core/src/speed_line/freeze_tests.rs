use super::*;
use crate::{
    AssetId, ClipContent, ClipId, ClipTimeMap, ColorDescription, MediaAsset, MediaKind,
    MediaSourceFingerprint, Track, TrackId, TrackKind,
};
use KeyframeInterpolation as Shape;

const END: TimeCode = TimeCode(100);
const PICTURE: ClipId = ClipId(1);

fn film(keys: &[(i64, i64, Shape)], last: i64, sampling: FrameSampling) -> Document {
    let fps = Rational::new(25, 1).unwrap();
    let remap = TimeRemap {
        curve: AutomationCurve {
            keyframes: keys
                .iter()
                .map(|&(at, value, interpolation)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
            motion: None,
        },
        duration: TimeCode(last + 1),
        sampling,
    };
    let range = remap.source_range(Some(END)).unwrap();
    let mut clip = Clip::showing(PICTURE, ClipContent::Media, range, TimeCode::ZERO);
    clip.asset = AssetId(1);
    clip.time_remap = Some(Box::new(remap));
    let mut document = Document {
        fps,
        media_pool: vec![MediaAsset {
            remote_locator: None,
            id: clip.asset,
            path: "/media/1.mov".into(),
            name: "recording".into(),
            duration: END,
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: MediaSourceFingerprint::unknown(),
            color_description: ColorDescription::default(),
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
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    document
}

fn check_freeze(keys: &[(i64, i64, Shape)], last: i64, sampling: FrameSampling) {
    let document = film(keys, last, sampling);
    let clip = document.clip(PICTURE).unwrap();
    let mut line = SpeedLine::of(&document, clip).unwrap();
    assert!(line.freeze(TimeCode(last), 30));
    let mut edited = document.clone();
    for edit in line.operations(&document, PICTURE, &[]).unwrap() {
        edit.apply(&mut edited).unwrap();
    }
    edited.validate().unwrap();
    let frozen = edited.clip(PICTURE).unwrap();
    assert_eq!(edited.clip_duration(frozen).unwrap(), TimeCode(last + 31));
    let shown = |clip: &Clip, at| {
        ClipTimeMap::Remap(clip.time_remap.as_ref().unwrap())
            .moment(&clip.source_range, TimeCode(at), document.fps)
            .unwrap()
    };
    assert_eq!(shown(clip, last).frame, TimeCode(99));
    for at in 0..=last + 30 {
        assert_eq!(shown(frozen, at), shown(clip, at.min(last)), "frame {at}");
    }
}

#[test]
fn freezing_the_last_frame_keeps_the_pictures_before_the_new_point() {
    check_freeze(
        &[(0, 96_500, Shape::Linear), (3, 100_999, Shape::Linear)],
        3,
        FrameSampling::Nearest,
    );
}

#[test]
fn freezing_the_last_frame_keeps_the_picture_at_the_new_point() {
    check_freeze(
        &[(0, 1_044, Shape::Linear), (50, 100_999, Shape::Linear)],
        50,
        FrameSampling::Nearest,
    );
}

#[test]
fn freezing_the_last_frame_keeps_the_blends_on_a_ramp() {
    check_freeze(
        &[(0, 1_044, Shape::EaseInOut), (15, 100_999, Shape::Linear)],
        15,
        FrameSampling::Blend,
    );
}
