mod compatibility;

use std::cell::Cell;

use super::*;
use crate::{
    AutomationCurve, Clip, ClipId, ColorContext, ColorDescription, CompositeId, CompositeShot,
    DeliveryEncodeDepth, DeliveryProfile, ExportCancellation, FrameSampling, Keyframe,
    KeyframeInterpolation, MILLI_FRAMES, MediaAsset, MediaKind, Rational, TimeRemap, Track,
    TrackId, TrackKind,
};

thread_local! {
    static PROBES: Cell<usize> = const { Cell::new(0) };
    static CANCEL_AT: Cell<usize> = const { Cell::new(usize::MAX) };
}

pub(super) fn clock_probe(settings: &ExportSettings) {
    PROBES.set(PROBES.get() + 1);
    if PROBES.get() == CANCEL_AT.get() {
        settings.cancellation.cancel();
    }
}

fn job(doc: &Document) -> ExportSettings {
    DeliveryProfile::SourceMaster.export_settings(
        doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    )
}

fn track(clip: Clip) -> Track {
    Track {
        id: TrackId(clip.id.0),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![clip],
    }
}

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn nest(doc: &mut Document, points: impl Iterator<Item = (i64, i64)>) {
    let id = u64::try_from(doc.composites.len()).unwrap() + 1;
    doc.composites.push(CompositeShot {
        id: CompositeId(id),
        name: format!("shot {id}"),
        tracks: std::mem::take(&mut doc.tracks),
        markers: Vec::new(),
        audio_mix: crate::AudioMix::default(),
        fps: doc.fps,
        resolution: doc.resolution,
        duration: doc.duration,
        template_fields: crate::TemplateFields::default(),
    });
    let mut clip = Clip::showing(
        ClipId(id + 1),
        ClipContent::Composite(CompositeId(id)),
        TimeCode::ZERO..doc.duration,
        TimeCode::ZERO,
    );
    let keyframes: Vec<_> = points
        .map(|(at, frame)| key(at, frame * MILLI_FRAMES))
        .collect();
    doc.duration = TimeCode(keyframes.last().unwrap().at.0 + 1);
    clip.time_remap = Some(Box::new(TimeRemap {
        curve: AutomationCurve {
            keyframes,
            motion: None,
        },
        duration: doc.duration,
        fractions: None,
        sampling: FrameSampling::Nearest,
    }));
    doc.tracks.push(track(clip));
}

fn bounced(keys: i64) -> Document {
    let mut clip = Clip::showing(
        ClipId(1),
        ClipContent::Media,
        TimeCode::ZERO..TimeCode(1),
        TimeCode(1),
    );
    clip.asset = AssetId(1);
    let mut doc = Document {
        color_context: ColorContext::hdr_rec2020(),
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(2),
        tracks: vec![track(clip)],
        ..Document::default()
    };
    doc.media_pool.push(MediaAsset {
        id: AssetId(1),
        name: "insert".into(),
        path: "insert.mp4".into(),
        remote_locator: None,
        duration: TimeCode(1),
        fps: doc.fps,
        kind: MediaKind::Video,
        resolution: Some(doc.resolution),
        source_fingerprint: crate::MediaSourceFingerprint::default(),
        color_description: ColorDescription::unknown(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    });
    let width = keys - 1;
    nest(&mut doc, (0..keys).map(|i| (i, i % 2)));
    nest(&mut doc, (0..keys).map(|i| (i * width, i % 2 * width)));
    nest(&mut doc, (0..keys).map(|i| (i * width, i * width)));
    doc.validate().unwrap();
    doc
}

#[test]
fn sparse_excerpt_limits_work_on_repeated_shot_clocks() {
    let doc = bounced(1024);
    for (frame, visible) in [(0, false), (1, true), (1023, true), (1024, false)] {
        PROBES.set(0);
        CANCEL_AT.set(64);
        let assets = job(&doc).delivery_visual_assets(&doc, TimeCode(frame)..TimeCode(frame + 1));
        eprintln!("frame {frame}: {} clock probes", PROBES.get());
        assert_eq!(
            assets
                .expect("one frame exceeded the shot clock budget")
                .contains(&AssetId(1)),
            visible
        );
    }
}

#[test]
fn cancellation_interrupts_nested_shot_sampling() {
    let doc = bounced(32);
    PROBES.set(0);
    CANCEL_AT.set(2);
    assert!(matches!(
        job(&doc).delivery_visual_assets(&doc, TimeCode::ZERO..doc.duration),
        Err(MediaError::Cancelled)
    ));
    assert_eq!(PROBES.get(), 2);
}

fn set_enabled(clip: &mut Clip, points: &[(i64, i64)]) {
    clip.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|&(at, value)| Keyframe {
                interpolation: KeyframeInterpolation::Hold,
                ..key(at, value)
            })
            .collect(),
    }));
}

fn explicit_sample(doc: &Document, mut frame: TimeCode) -> bool {
    let mut timeline = doc.timeline();
    while let ClipContent::Composite(id) = timeline.tracks[0].clips[0].content {
        let clip = &timeline.tracks[0].clips[0];
        let local = frame.checked_sub(clip.timeline_start).unwrap();
        if local < TimeCode::ZERO
            || local >= timeline.clip_duration(clip).unwrap()
            || !clip.is_enabled_at(local)
        {
            return false;
        }
        if clip.track_matte.is_some() {
            let matte = &timeline.tracks[1].clips[0];
            let push = clip.transition_in.as_ref().unwrap();
            if !matte.is_enabled_at(frame) && local.0 >= push.duration.0 - 1 {
                return false;
            }
        }
        let shot = doc.composite_timeline(id).unwrap();
        frame = clip_time_map(shot.fps, clip)
            .unwrap()
            .moment(&clip.source_range, local, timeline.fps)
            .unwrap()
            .frame;
        timeline = shot;
    }
    frame == TimeCode(1)
}

#[test]
fn nested_visibility_matches_the_output_grid() {
    let mut doc = bounced(8);
    doc.fps = Rational::new(30_000, 1001).unwrap();
    doc.composites[2].fps = Rational::new(24_000, 1001).unwrap();
    let outer = &mut doc.tracks[0].clips[0];
    outer.timeline_start = TimeCode(2);
    outer.source_range.start = TimeCode(1);
    outer.time_remap = None;
    outer.speed_percent = 175;
    set_enabled(outer, &[(0, 1), (7, 0), (11, 1), (25, 0), (28, 1)]);
    let middle = &mut doc.composites[2];
    let shot = &mut middle.tracks[0].clips[0];
    shot.track_matte = Some(crate::TrackMatte {
        track: TrackId(5),
        channel: crate::MatteChannel::Alpha,
        invert: false,
    });
    shot.transition_in = Some(crate::Transition {
        name: "push_left".into(),
        duration: TimeCode(6),
    });
    let keys = &mut shot.time_remap.as_mut().unwrap().curve.keyframes;
    keys[1].interpolation = KeyframeInterpolation::EaseIn;
    keys[2].interpolation = KeyframeInterpolation::Hold;
    keys[3].interpolation = KeyframeInterpolation::Bezier {
        x1: 170,
        y1: 56,
        x2: 30,
        y2: 235,
    };
    keys[4].interpolation = KeyframeInterpolation::EaseInOut;
    keys[5].interpolation = KeyframeInterpolation::EaseOut;
    let mut matte = Clip::showing(
        ClipId(5),
        ClipContent::Solid(crate::SolidColor::default()),
        TimeCode::ZERO..middle.duration,
        TimeCode::ZERO,
    );
    set_enabled(&mut matte, &[(0, 0), (10, 1), (23, 0), (29, 1)]);
    middle.tracks.push(track(matte));
    doc.duration = TimeCode(2 + doc.clip_duration(&doc.tracks[0].clips[0]).unwrap().0);
    doc.validate().unwrap();

    let mut settings = job(&doc);
    for (n, d) in [(12, 1), (24_000, 1001), (60, 1)] {
        settings.fps = Rational::new(n, d).unwrap();
        for start in 0..doc.duration.0 {
            for length in [1, 2, 5, 17] {
                let end = (start + length).min(doc.duration.0);
                let outputs = map_frames_with_rounding(
                    TimeCode(end - start),
                    doc.fps,
                    settings.fps,
                    FrameRounding::Ceil,
                )
                .unwrap();
                let expected = (0..outputs.0).any(|i| {
                    let offset = map_frames_with_rounding(
                        TimeCode(i),
                        settings.fps,
                        doc.fps,
                        FrameRounding::Floor,
                    )
                    .unwrap();
                    explicit_sample(&doc, TimeCode(start + offset.0))
                });
                let assets = settings
                    .delivery_visual_assets(&doc, TimeCode(start)..TimeCode(end))
                    .unwrap();
                assert_eq!(
                    assets.contains(&AssetId(1)),
                    expected,
                    "{n}/{d} {start}..{end}"
                );
            }
        }
    }
}

#[test]
fn conformance_rejects_unsupported_footage_only_when_the_shot_reaches_it() {
    let mut doc = bounced(8);
    for (frame, visible) in [(0, false), (1, true)] {
        set_enabled(
            &mut doc.tracks[0].clips[0],
            &[(0, 1 - frame), (1, frame), (2, 0)],
        );
        let report = crate::delivery_conformance(
            &doc,
            DeliveryProfile::SourceMaster,
            DeliveryEncodeDepth::Ten,
            50,
            50,
        )
        .unwrap();
        let blocked = report.issues.iter().any(|issue| {
            issue.code == "unsupported_source_color" && issue.asset == Some(AssetId(1))
        });
        assert_eq!(blocked, visible, "{:?}", report.issues);
    }
}

#[test]
fn a_long_ramp_only_reaches_the_insert_on_its_last_frame() {
    let mut doc = bounced(2);
    doc.duration = TimeCode(crate::TIME_REMAP_FRAMES_MAX);
    let outer = doc.tracks[0].clips[0].time_remap.as_mut().unwrap();
    outer.duration = doc.duration;
    outer.curve.keyframes[1].at = TimeCode(doc.duration.0 - 1);
    doc.validate().unwrap();

    for (start, visible) in [(0, false), (1, true)] {
        let mut settings = job(&doc);
        settings.fps = Rational::new(12, 1).unwrap();
        PROBES.set(0);
        CANCEL_AT.set(256);
        let assets = settings
            .delivery_visual_assets(&doc, TimeCode(start)..doc.duration)
            .expect("preflight scanned the length of the ramp");
        assert_eq!(assets.contains(&AssetId(1)), visible);
        eprintln!("long ramp from {start}: {} clock probes", PROBES.get());
    }
}

#[test]
fn empty_speed_curve_on_an_empty_visible_shot_returns_a_document_error() {
    let mut doc = Document {
        duration: TimeCode(2),
        ..Document::default()
    };
    nest(&mut doc, [(0, 0), (1, 1)].into_iter());
    let clip = &mut doc.tracks[0].clips[0];
    clip.time_remap.as_mut().unwrap().curve.keyframes.clear();
    let target = clip.id;
    assert!(matches!(
        job(&doc).delivery_visual_assets(&doc, TimeCode::ZERO..doc.duration),
        Err(MediaError::InvalidDocument(error)) if matches!(*error, OpError::InvalidTimeRemap { clip, .. } if clip == target)
    ));
}
