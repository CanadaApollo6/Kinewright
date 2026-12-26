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
        fractions: None,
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

#[test]
fn rounding_down_the_new_point_alone_would_lose_an_earlier_picture() {
    check_freeze(
        &[(0, 95_001, Shape::Linear), (4, 100_999, Shape::Linear)],
        4,
        FrameSampling::Nearest,
    );
}

#[test]
fn freezing_a_trimmed_curve_keeps_every_blend() {
    for shape in [
        Shape::Linear,
        Shape::EaseIn,
        Shape::EaseOut,
        Shape::EaseInOut,
        Shape::Bezier {
            x1: 24,
            y1: 12,
            x2: 215,
            y2: 186,
        },
    ] {
        check_freeze(
            &[(-2, 321, shape), (7, 100_999, Shape::Linear)],
            7,
            FrameSampling::Blend,
        );
    }
    check_freeze(
        &[(0, 1_044, Shape::Linear), (60, 120_990, Shape::Linear)],
        50,
        FrameSampling::Blend,
    );
}

#[test]
fn a_long_fractional_stretch_fits_within_the_point_limit() {
    check_freeze(
        &[(0, 321, Shape::Linear), (65_537, 100_000, Shape::Linear)],
        65_537,
        FrameSampling::Blend,
    );
}

#[test]
fn a_freeze_that_needs_too_many_points_names_the_clip_and_the_limit() {
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    let mut keys = (0..count - 1)
        .map(|at| (at, at % 2 * 10_000, Shape::Linear))
        .collect::<Vec<_>>();
    keys.push((count + 2, 100_999, Shape::Linear));
    let document = film(&keys, count + 2, FrameSampling::Blend);
    let mut line = SpeedLine::of(&document, document.clip(PICTURE).unwrap()).unwrap();
    assert!(line.freeze(TimeCode(count + 2), 30));
    assert!(matches!(
        line.operations(&document, PICTURE, &[]),
        Err(OpError::InvalidTimeRemap { clip: PICTURE, reason })
            if reason.contains("4096")
    ));
}

#[test]
fn freezing_a_deeply_trimmed_curve_only_pins_visible_frames() {
    check_freeze(
        &[
            (-65_537, 1_235, Shape::EaseInOut),
            (1, 100_000, Shape::Linear),
        ],
        1,
        FrameSampling::Blend,
    );
    let start = -(1 << 25);
    let keys = [(start, start, Shape::EaseIn), (1, 100_000, Shape::Linear)];
    check_freeze(&keys, 1, FrameSampling::Blend);

    let document = film(&keys, 1, FrameSampling::Blend);
    let mut line = SpeedLine::of(&document, document.clip(PICTURE).unwrap()).unwrap();
    assert!(line.freeze(TimeCode(1), 30));
    let points = line.remap().curve.keyframes;
    assert_eq!(points[0].at, TimeCode(start));
    assert_eq!(points[0].value, start);
    let frames = points.iter().map(|point| point.at.0).collect::<Vec<_>>();
    assert_eq!(frames, [start, 0, 1, 31]);
    check_freeze(
        &[(start, start, Shape::EaseIn), (7, 100_000, Shape::Linear)],
        7,
        FrameSampling::Blend,
    );
}

#[test]
fn freezing_a_trimmed_end_keeps_the_pictures_a_trim_can_restore() {
    for (start, value) in [(-4, 1_235), (-5_000, 99_850), (-65_536, 99_850)] {
        let keys = [
            (start, value, Shape::EaseInOut),
            (1, 100_000, Shape::Linear),
        ];
        let document = film(&keys, 1, FrameSampling::Blend);
        let clip = document.clip(PICTURE).unwrap();
        let before = clip.time_remap.as_ref().unwrap();
        let mut line = SpeedLine::of(&document, clip).unwrap();
        assert!(line.freeze(TimeCode(1), 30));
        let after = line.remap();
        after.check().unwrap();
        for at in start..=0 {
            let at = TimeCode(at);
            assert_eq!(after.position(at), before.position(at), "frame {at:?}");
        }
    }
}

#[test]
fn a_freeze_leaves_room_for_visible_frames_on_a_nearly_full_curve() {
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    for (room, start, value, shape, last) in [
        (4, -4, 1_235, Shape::EaseInOut, 1),
        (6, -5, 1_237, Shape::Linear, 4),
    ] {
        let mut keys = (start - (count - room)..start)
            .map(|at| (at, at.rem_euclid(2) * 10_000, Shape::Linear))
            .collect::<Vec<_>>();
        keys.extend([(start, value, shape), (last, 100_000, Shape::Linear)]);
        check_freeze(&keys, last, FrameSampling::Blend);
    }
}
