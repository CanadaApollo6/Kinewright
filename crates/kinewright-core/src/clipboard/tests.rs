use std::{collections::BTreeMap, time::Instant};

use proptest::prelude::*;

use super::*;
use crate::{
    AssetId, AudioBus, AudioBusId, AutomationCurve, BlendMode, ColorDescription, Command, Effect,
    EffectId, FreezeFrame, Keyframe, KeyframeInterpolation, LutAsset, LutAssetKind, LutAssetSource,
    MAIN_TIMELINE, Marker, MarkerId, MatteChannel, MediaAsset, MediaKind, MediaSourceFingerprint,
    MotionFollower, MotionSample, MotionTarget, MotionTrack, ParamValue, SolidColor, Title,
    TrackMatte, TrackMotion, Transition,
    undo::{History, RetentionPolicy, RoleBounds},
};

const SHOT: CompositeId = CompositeId(1);
const OUTER: CompositeId = CompositeId(2);
const V1: TrackId = TrackId(1);
const V2: TrackId = TrackId(2);
const A1: TrackId = TrackId(3);
const LONG: i64 = 100;

fn track(id: TrackId, kind: TrackKind, clips: Vec<Clip>) -> Track {
    Track {
        id,
        kind,
        name: None,
        sync_lock: true,
        clips,
    }
}

fn asset(id: u64, fps: u32) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("/media/{id}.mov").into(),
        name: format!("{id}.mov"),
        duration: TimeCode(50_000),
        fps: Rational::new(fps, 1).unwrap(),
        kind: MediaKind::AudioVideo,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

fn solid(id: u64, at: i64, frames: i64) -> Clip {
    let colour = SolidColor { r: 1, g: 2, b: 3 };
    Clip::showing(
        ClipId(id),
        ClipContent::Solid(colour),
        TimeCode::ZERO..TimeCode(frames),
        TimeCode(at),
    )
}

fn sound(id: u64, at: i64, frames: i64) -> Clip {
    let mut clip = Clip::showing(
        ClipId(id),
        ClipContent::Media,
        TimeCode(200)..TimeCode(200 + frames),
        TimeCode(at),
    );
    clip.asset = AssetId(1);
    clip
}

/// Two video tracks and one audio track at 30 frames per second, two media
/// files, and a shot of 200 frames shown by nothing.
fn project(v1: Vec<Clip>, v2: Vec<Clip>, a1: Vec<Clip>) -> Document {
    let fps = Rational::new(30, 1).unwrap();
    let mut document = Document {
        fps,
        tracks: vec![
            track(V1, TrackKind::Video, v1),
            track(V2, TrackKind::Video, v2),
            track(A1, TrackKind::Audio, a1),
        ],
        media_pool: vec![asset(1, 30), asset(2, 24)],
        composites: vec![crate::CompositeShot {
            id: SHOT,
            name: "Shot".to_owned(),
            tracks: vec![track(
                TrackId(9),
                TrackKind::Video,
                vec![solid(900, 0, 200)],
            )],
            markers: Vec::new(),
            audio_mix: crate::AudioMix::default(),
            fps,
            resolution: (1920, 1080),
            duration: TimeCode(200),
            template_fields: crate::TemplateFields::All,
        }],
        ..Document::default()
    };
    document.duration = document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| document.clip_end(clip).unwrap())
        .max()
        .unwrap_or_default();
    document.validate().expect("the fixture is legal");
    document
}

fn copy(document: &Document, clips: &[u64]) -> CopiedClips {
    CopiedClips::copy(document, &clips.iter().copied().map(ClipId).collect()).unwrap()
}

fn paste(document: &mut Document, clips: &CopiedClips, at: i64, mode: ThreePointMode) -> PastePlan {
    let plan = clips.paste(document, TimeCode(at), mode).unwrap();
    crate::apply_batch(document, &plan.operations).unwrap();
    document.validate().unwrap();
    plan
}

/// `(track, id, start, end)` of every clip on the open timeline.
fn layout(document: &Document) -> Vec<(u64, u64, i64, i64)> {
    let place = |track: &Track, clip: &Clip| {
        let end = document.clip_end(clip).unwrap();
        (track.id.0, clip.id.0, clip.timeline_start.0, end.0)
    };
    document
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| place(track, clip)))
        .collect()
}

fn keys(values: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        keyframes: values
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 3,
                tangent_out: -3,
            })
            .collect(),
        motion: None,
    }
}

fn effect(
    name: &str,
    parameters: &[(&str, i64)],
    curve: Option<(&str, AutomationCurve)>,
) -> Effect {
    Effect {
        id: EffectId(7),
        name: name.to_owned(),
        parameters: parameters
            .iter()
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: curve
            .into_iter()
            .map(|(name, curve)| (name.to_owned(), curve))
            .collect(),
        enabled: true,
        enabled_curve: None,
    }
}

/// One clip of every kind, each at least 40 frames long on the timeline.
fn contents() -> impl Strategy<Value = (ClipContent, AssetId, i64)> {
    prop_oneof![
        Just((ClipContent::Media, AssetId(1), 300)),
        Just((ClipContent::Media, AssetId(2), 1_000)),
        ".{0,12}".prop_map(|text| {
            let title = Title {
                text: format!("Hi {text}").into_boxed_str(),
                fade_in_frames: TimeCode(4),
                words_revealed_curve: Some(Box::new(keys(&[(0, 0), (20, 2)]))),
                ..Title::default()
            };
            (ClipContent::Title(title), AssetId(0), 0)
        }),
        Just((
            ClipContent::Freeze(FreezeFrame {
                source_frame: TimeCode(77),
            }),
            AssetId(2),
            0,
        )),
        Just((ClipContent::Adjustment, AssetId(0), 0)),
        any::<[u8; 3]>()
            .prop_map(|[r, g, b]| { (ClipContent::Solid(SolidColor { r, g, b }), AssetId(0), 0) }),
        Just((ClipContent::Composite(SHOT), AssetId(0), 10)),
    ]
}

prop_compose! {
    fn any_clip()(
        (content, asset, source) in contents(),
        length in 40_i64..150,
        speed in prop_oneof![Just(100_u32), 25_u32..=100],
        blend in 0..BlendMode::ALL.len(),
        gain in -600_i32..=120,
        fades in (0_i64..15, 0_i64..15),
        gain_keys in proptest::option::of((-600_i64..=120, -600_i64..=120)),
        opacity in proptest::option::of((1_i64..=400, 1_i64..=400)),
        entrance in proptest::option::of(1_i64..20),
        blink in any::<bool>(),
        enabled in any::<bool>(),
    ) -> Clip {
        let timed = matches!(content, ClipContent::Media | ClipContent::Composite(_));
        let mut clip = Clip::showing(
            ClipId(0),
            content,
            TimeCode(source)..TimeCode(source + length),
            TimeCode::ZERO,
        );
        clip.asset = asset;
        clip.speed_percent = if timed { speed } else { 100 };
        clip.blend_mode = BlendMode::ALL[blend];
        clip.enabled = enabled;
        if blink {
            clip.enabled_curve = Some(Box::new(keys(&[(0, 1), (9, 0), (12, 1)])));
        }
        clip.transition_in = entrance.map(|frames| Transition {
            name: "crossfade".into(),
            duration: TimeCode(frames),
        });
        if let Some((from, to)) = opacity {
            let curve = keys(&[(0, from), (30, to)]);
            clip.effects = vec![effect(
                "transform",
                &[("x_percent", 20)],
                Some(("scale_percent", curve)),
            )];
        }
        if timed {
            clip.audio_gain_tenth_db = gain;
            clip.audio_fade_in_frames = TimeCode(fades.0);
            clip.audio_fade_out_frames = TimeCode(fades.1);
            clip.audio_gain_curve =
                gain_keys.map(|(from, to)| Box::new(keys(&[(0, from), (25, to)])));
        }
        clip
    }
}

/// The clips on `document`'s timeline without what a paste may change.
fn without_identity(document: &Document, clips: &[ClipId], from: i64) -> Vec<(TrackId, Clip)> {
    let mut links = BTreeMap::new();
    let mut found = Vec::new();
    for track in &document.tracks {
        for clip in track.clips.iter().filter(|clip| clips.contains(&clip.id)) {
            let mut clip = clip.clone();
            clip.id = ClipId(0);
            clip.timeline_start.0 -= from;
            // Links count from the first one met, so only the grouping is left.
            let next = LinkId(links.len() as u64 + 1);
            clip.link = clip.link.map(|link| *links.entry(link).or_insert(next));
            found.push((track.id, clip));
        }
    }
    found
}

proptest! {
    #[test]
    fn a_pasted_clip_differs_only_in_ids_and_times(
        clips in prop::collection::vec((any_clip(), 0_i64..30), 1..4),
        upper in prop::collection::vec((any_clip(), 0_i64..30), 0..3),
        linked in any::<bool>(),
        insert in any::<bool>(),
        at in 0_i64..3_000,
    ) {
        let probe = project(Vec::new(), Vec::new(), Vec::new());
        let mut id = 0;
        let mut row = |clips: Vec<(Clip, i64)>| {
            let mut from = 50;
            clips.into_iter().map(|(mut clip, gap)| {
                id += 1;
                clip.id = ClipId(id);
                clip.link = linked.then_some(LinkId(5));
                clip.timeline_start = TimeCode(from + gap);
                from = probe.clip_end(&clip).unwrap().0;
                clip
            }).collect::<Vec<_>>()
        };
        let (lower, upper) = (row(clips), row(upper));
        let source = project(lower, upper, Vec::new());
        let ids: BTreeSet<_> = source.every_clip().map(|clip| clip.id)
            .filter(|clip| clip.0 < 900).collect();
        let copied = CopiedClips::copy(&source, &ids).unwrap();
        let first = copied.start().0;

        // The originals go, so the copies land on empty tracks.
        let mut document = source.clone();
        for clip in &ids {
            Operation::DeleteClip { clip: *clip }.apply(&mut document).unwrap();
        }
        let mode = if insert { ThreePointMode::Insert } else { ThreePointMode::Overwrite };
        let plan = paste(&mut document, &copied, at, mode);

        prop_assert!(plan.new_tracks.is_empty());
        prop_assert_eq!(plan.clips.len(), ids.len());
        let before = without_identity(&source, &ids.iter().copied().collect::<Vec<_>>(), first);
        let after = without_identity(&document, &plan.clips, at);
        // A link needs two clips.
        let kept = |mut clips: Vec<(TrackId, Clip)>| {
            if ids.len() == 1 { clips[0].1.link = None; }
            clips
        };
        prop_assert_eq!(kept(before), kept(after));

        // The same beside the originals: ids are fresh and nothing moved.
        let mut beside = source.clone();
        let end = source.duration.0;
        let plan = paste(&mut beside, &copied, end, mode);
        prop_assert!(plan.clips.iter().all(|clip| source.clip(*clip).is_none()));
        for clip in source.tracks.iter().flat_map(|track| &track.clips) {
            prop_assert_eq!(beside.clip(clip.id), Some(clip));
        }
        let shared = |document: &Document, wanted: &[ClipId]| -> BTreeSet<LinkId> {
            document.every_clip().filter(|clip| wanted.contains(&clip.id))
                .filter_map(|clip| clip.link).collect()
        };
        let old: Vec<_> = ids.iter().copied().collect();
        prop_assert!(shared(&beside, &old).is_disjoint(&shared(&beside, &plan.clips)));
    }
}

#[test]
fn a_paste_replaces_only_what_it_covers() {
    let mut document = project(
        vec![solid(1, 0, 20), solid(2, 40, LONG)],
        vec![solid(3, 10, 20)],
        vec![sound(4, 0, 200)],
    );
    let copied = copy(&document, &[1, 3]);
    assert_eq!(copied.duration(), TimeCode(30));
    let plan = paste(&mut document, &copied, 60, ThreePointMode::Overwrite);
    assert_eq!(plan.clips, [ClipId(901), ClipId(902)]);
    assert_eq!(
        layout(&document),
        [
            (1, 1, 0, 20),
            (1, 2, 40, 60),
            (1, 901, 60, 80),
            (1, 903, 80, 140),
            (2, 3, 10, 30),
            (2, 902, 70, 90),
            (3, 4, 0, 200),
        ],
        "the gap above the second copy and the sound are left alone"
    );
}

#[test]
fn an_insert_moves_everything_after_it_and_replaces_nothing() {
    let mut picture = sound(2, 40, LONG);
    picture.link = Some(LinkId(1));
    let mut audio = sound(3, 40, LONG);
    audio.link = Some(LinkId(1));
    let mut document = project(vec![solid(1, 0, 20), picture], Vec::new(), vec![audio]);
    let copied = copy(&document, &[1]);
    paste(&mut document, &copied, 60, ThreePointMode::Insert);
    assert_eq!(
        layout(&document),
        [
            (1, 1, 0, 20),
            (1, 2, 40, 60),
            (1, 901, 60, 80),
            (1, 902, 80, 160),
            (3, 3, 40, 60),
            (3, 903, 80, 160),
        ]
    );
    let link = |clip| document.clip(ClipId(clip)).unwrap().link;
    assert_eq!(link(2), link(3));
    assert_eq!(link(902), link(903));
    assert!(link(902).is_some());
    assert_ne!(link(2), link(902), "the two sides are separate shots now");
}

/// Track 3 plays 0..60 with a volume key at 80, and track 1, which does not
/// move with it, plays 0..100.
#[test]
fn an_insert_moves_volume_keys_with_room_for_the_new_clips() {
    let mut document = project(
        vec![solid(1, 0, LONG)],
        Vec::new(),
        vec![sound(2, 0, 50), sound(3, 50, 10)],
    );
    document.tracks[0].sync_lock = false;
    document.audio_mix.tracks = vec![crate::TrackMix {
        track: A1,
        gain_curve: Some(keys(&[(0, 0), (80, -30)])),
        ..crate::TrackMix::neutral(A1)
    }];
    document.validate().unwrap();
    let copied = copy(&document, &[2]);
    paste(&mut document, &copied, 60, ThreePointMode::Insert);
    assert_eq!(document.duration, TimeCode(110));
    let curve = document.audio_mix.tracks[0].gain_curve.as_ref().unwrap();
    let at: Vec<_> = curve.keyframes.iter().map(|key| key.at.0).collect();
    assert_eq!(at, [0, 109]);
}

#[test]
fn a_link_to_a_clip_left_behind_is_dropped() {
    let linked = |mut clip: Clip| {
        clip.link = Some(LinkId(4));
        clip
    };
    let mut document = project(
        vec![linked(solid(1, 0, 20))],
        vec![linked(solid(2, 0, 20))],
        vec![linked(sound(3, 0, 20))],
    );
    let alone = copy(&document, &[1]);
    let pair = copy(&document, &[1, 3]);
    let plan = paste(&mut document, &alone, 100, ThreePointMode::Overwrite);
    assert_eq!(document.clip(plan.clips[0]).unwrap().link, None);
    let plan = paste(&mut document, &pair, 200, ThreePointMode::Overwrite);
    let link = |clip: ClipId| document.clip(clip).unwrap().link;
    assert_eq!(link(plan.clips[0]), link(plan.clips[1]));
    assert_eq!(link(plan.clips[0]), Some(LinkId(5)));
}

#[test]
fn two_links_are_never_joined_when_the_ids_run_out() {
    let linked = |mut clip: Clip, link| {
        clip.link = Some(LinkId(link));
        clip
    };
    let document = project(
        vec![
            linked(solid(1, 0, 20), 1),
            linked(solid(2, 20, 20), u64::MAX - 1),
        ],
        Vec::new(),
        vec![
            linked(sound(3, 0, 20), 1),
            linked(sound(4, 20, 20), u64::MAX - 1),
        ],
    );
    let paste = |clips: &[u64]| {
        copy(&document, clips).paste(&document, TimeCode(100), ThreePointMode::Overwrite)
    };
    assert!(paste(&[1, 3]).is_ok(), "one id is left");
    assert_eq!(
        paste(&[1, 2, 3, 4]),
        Err(PasteError::Operation(OpError::LinkIdExhausted))
    );
}

#[test]
fn a_transition_between_two_pasted_neighbours_is_kept() {
    let mut second = solid(2, 20, 20);
    second.transition_in = Some(Transition {
        name: "wipe_left".into(),
        duration: TimeCode(8),
    });
    let mut document = project(
        vec![solid(1, 0, 20), second.clone()],
        Vec::new(),
        Vec::new(),
    );
    let both = copy(&document, &[1, 2]);
    let plan = paste(&mut document, &both, 100, ThreePointMode::Overwrite);
    let pasted = document.clip(plan.clips[1]).unwrap();
    assert_eq!(pasted.transition_in, second.transition_in);
    assert_eq!(pasted.timeline_start, TimeCode(120));
}

#[test]
fn clips_go_between_the_main_timeline_and_a_shot() {
    let mut document = project(
        vec![solid(1, 5, 20)],
        vec![solid(2, 0, 20)],
        vec![sound(3, 5, 20)],
    );
    let copied = copy(&document, &[1, 2, 3]);
    let shot = document.opened_at(SHOT).unwrap();
    let plan = copied
        .paste(&shot, TimeCode(300), ThreePointMode::Overwrite)
        .unwrap();
    // The shot has one video track: the lower layer goes there, and the rest
    // get tracks of their own.
    assert_eq!(plan.new_tracks.len(), 2);
    let inside: Vec<_> = (plan.operations.iter().cloned())
        .map(|operation| operation.inside(SHOT))
        .collect();
    crate::apply_batch(&mut document, &inside).unwrap();
    document.validate().unwrap();
    let shot = document.opened_at(SHOT).unwrap();
    let starts: Vec<_> = (layout(&shot).into_iter())
        .map(|(track, _, start, end)| (track, start, end))
        .collect();
    assert_eq!(
        starts,
        [
            (9, 0, 200),
            (9, 305, 325),
            (plan.new_tracks[0].0, 300, 320),
            (plan.new_tracks[1].0, 305, 325)
        ]
    );
    assert_eq!(shot.duration, TimeCode(325));

    // And back out again.
    let back = copy(&shot, &[plan.clips[0].0]);
    let plan = paste(&mut document, &back, 400, ThreePointMode::Overwrite);
    assert_eq!(
        document.clip(plan.clips[0]).unwrap().timeline_start,
        TimeCode(400)
    );
}

#[test]
fn a_matte_follows_the_track_that_shapes_the_copy() {
    let mut shaped = solid(1, 0, 20);
    shaped.track_matte = Some(TrackMatte {
        track: V2,
        channel: MatteChannel::Luma,
        invert: true,
    });
    let mut document = project(vec![shaped], vec![solid(2, 0, 20)], Vec::new());
    let matte_of = |document: &Document, clip| {
        let matte = document.clip(clip).unwrap().track_matte.unwrap();
        assert_eq!((matte.channel, matte.invert), (MatteChannel::Luma, true));
        matte.track
    };
    let alone = copy(&document, &[1]);
    let both = copy(&document, &[1, 2]);

    // On its own timeline the shape is still there.
    for (copied, at) in [(&alone, 40), (&both, 80)] {
        let plan = paste(&mut document, copied, at, ThreePointMode::Insert);
        assert_eq!(matte_of(&document, plan.clips[0]), V2);
    }

    // Elsewhere the shape has to come along, to whichever track it gets.
    let shot = document.opened_at(SHOT).unwrap();
    let into = |copied: &CopiedClips| copied.paste(&shot, TimeCode(300), ThreePointMode::Overwrite);
    assert_eq!(into(&alone), Err(PasteError::MatteNotCopied));
    let plan = into(&both).unwrap();
    let mut shot = shot.clone();
    crate::apply_batch(&mut shot, &plan.operations).unwrap();
    shot.validate().unwrap();
    assert_eq!(matte_of(&shot, plan.clips[0]), plan.new_tracks[0]);

    // Another project can have a track with the same id and another picture.
    assert!(both.stands_alone() && !alone.stands_alone());

    // So can this one, once the track is gone and its id is given out again.
    document.tracks.remove(1);
    assert_eq!(
        alone.check_project(&document),
        Err(PasteError::MatteNotCopied)
    );
    document.composites[0].tracks[0].id = V2;
    assert_eq!(
        alone.check_project(&document),
        Err(PasteError::MatteNotCopied),
        "a track of a shot is not the one they were copied beside"
    );
    let shot = document.opened_at(SHOT).unwrap();
    assert_eq!(
        alone.paste(&shot, TimeCode(300), ThreePointMode::Overwrite),
        Err(PasteError::MatteNotCopied)
    );
}

#[test]
fn a_shot_cannot_be_pasted_inside_itself_at_any_depth() {
    let shown = |id, shot| {
        Clip::showing(
            ClipId(id),
            ClipContent::Composite(shot),
            TimeCode::ZERO..TimeCode(50),
            TimeCode::ZERO,
        )
    };
    let mut document = project(vec![shown(1, SHOT)], Vec::new(), Vec::new());
    let mut outer = document.composites[0].clone();
    outer.id = OUTER;
    outer.name = "Outer".to_owned();
    outer.tracks = vec![track(TrackId(20), TrackKind::Video, vec![shown(901, SHOT)])];
    outer.duration = TimeCode(50);
    document.composites.push(outer);
    document.tracks[1].clips.push(shown(2, OUTER));
    document.validate().unwrap();

    let refused = |clip, into| {
        copy(&document, &[clip])
            .paste(
                &document.opened_at(into).unwrap(),
                TimeCode(300),
                ThreePointMode::Overwrite,
            )
            .err()
    };
    assert_eq!(refused(1, SHOT), Some(PasteError::ShotInsideItself(SHOT)));
    assert_eq!(refused(2, SHOT), Some(PasteError::ShotInsideItself(OUTER)));
    assert_eq!(refused(2, OUTER), Some(PasteError::ShotInsideItself(OUTER)));
    assert_eq!(refused(1, OUTER), None, "a shot can be used twice");
    assert_eq!(refused(2, MAIN_TIMELINE), None);
}

/// MO4: into the same timeline, a shot and another project. One pasted
/// over it leaves both ends as they were.
#[test]
fn a_pasted_clip_keeps_its_speed_curve() {
    let mut original = project(vec![sound(1, 0, 60)], Vec::new(), Vec::new());
    let mut remap = crate::TimeRemap {
        fractions: None,
        curve: keys(&[(0, 200_000), (30, 215_000), (70, 215_000), (90, 205_000)]),
        duration: TimeCode(90),
        sampling: crate::FrameSampling::Blend,
    };
    for key in &mut remap.curve.keyframes {
        (key.tangent_in, key.tangent_out) = (0, 0);
    }
    let ramp = Operation::SetClipTimeRemap {
        clip: ClipId(1),
        remap,
    };
    ramp.apply(&mut original).unwrap();
    let clips = copy(&original, &[1]);
    let shown = |document: &Document, clip: &Clip| {
        let map = crate::clip_time_map(document.media_pool[0].fps, clip).unwrap();
        (0..document.clip_duration(clip).unwrap().0)
            .map(|at| {
                map.moment(&clip.source_range, TimeCode(at), document.fps)
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let before = shown(&original, original.clip(ClipId(1)).unwrap());

    let shot = original.opened_at(SHOT).unwrap();
    let other = project(Vec::new(), vec![solid(5, 0, 40)], Vec::new());
    for (mut document, at) in [(original.clone(), 120), (shot, 210), (other, 50)] {
        let known: Vec<ClipId> = document.tracks[0]
            .clips
            .iter()
            .map(|clip| clip.id)
            .collect();
        paste(&mut document, &clips, at, ThreePointMode::Overwrite);
        let track = &document.tracks[0];
        let pasted = (track.clips.iter())
            .find(|clip| !known.contains(&clip.id))
            .unwrap();
        assert_eq!(shown(&document, pasted), before);
        assert_eq!(
            pasted.time_remap,
            original.clip(ClipId(1)).unwrap().time_remap
        );
    }

    let lone = project(vec![solid(7, 0, 20)], Vec::new(), Vec::new());
    let over = copy(&lone, &[7]);
    paste(&mut original, &over, 30, ThreePointMode::Overwrite);
    let ends = (original.tracks[0].clips.iter())
        .filter(|clip| clip.time_remap.is_some())
        .map(|clip| (clip.timeline_start.0, shown(&original, clip)))
        .collect::<Vec<_>>();
    assert_eq!(
        ends,
        [(0, before[..30].to_vec()), (50, before[50..].to_vec())]
    );
}

#[test]
fn copies_are_refused_where_they_would_mean_something_else() {
    let mut look = solid(3, 0, 20);
    look.effects = vec![effect(
        "creative_look",
        &[(LUT_ASSET_ID_PARAMETER, 1)],
        None,
    )];
    let document = project(vec![solid(1, 0, 20)], Vec::new(), vec![sound(2, 0, 20)]);
    let with_look = {
        let mut document = document.clone();
        document.tracks[1].clips.push(look);
        document
    };
    let into = |clips: &CopiedClips, document: &Document| {
        clips
            .paste(document, TimeCode(300), ThreePointMode::Overwrite)
            .map(|plan| plan.clips.len())
    };

    let plain = copy(&document, &[1]);
    let media = copy(&document, &[2]);
    let empty = Document {
        fps: document.fps,
        ..Document::default()
    };
    assert!(plain.stands_alone() && !media.stands_alone());
    assert_eq!(
        into(&plain, &empty),
        Ok(1),
        "a project with no tracks gets one"
    );
    assert_eq!(into(&media, &empty), Err(PasteError::MissingMedia));
    let graded = copy(&with_look, &[3]);
    assert!(!graded.stands_alone());
    assert_eq!(into(&graded, &document), Err(PasteError::MissingLook));

    let mut slower = document.clone();
    slower.fps = Rational::new(24, 1).unwrap();
    let refused = into(&plain, &slower).unwrap_err();
    assert!(refused.to_string().contains("30 fps"), "{refused}");
    assert_eq!(
        CopiedClips::copy(&document, &BTreeSet::new()),
        Err(PasteError::NothingCopied)
    );
    assert_eq!(
        CopiedClips::copy(&document, &BTreeSet::from([ClipId(900)])),
        Err(PasteError::MissingClip(ClipId(900))),
        "a clip of another timeline is not on this one"
    );
}

/// Clip 2 follows a track that was made from clip 1, by `curve`.
fn followed(curve: &AutomationCurve) -> Document {
    let mut follower = solid(2, 0, 20);
    follower.effects = vec![effect(
        "transform",
        &[],
        Some(("scale_percent", curve.clone())),
    )];
    let mut document = project(vec![solid(1, 0, 20)], vec![follower], Vec::new());
    document.markers.push(Marker {
        id: MarkerId(1),
        position: TimeCode(5),
        label: "Here".to_owned(),
        color_token: 0,
    });
    let sample = |frame| MotionSample {
        frame: TimeCode(frame),
        center: [5000, 5000],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 10_000,
        held: false,
        pose_carried: false,
        recovered: false,
    };
    document.motion_tracks.insert(
        "Subject".to_owned(),
        MotionTrack {
            timeline: MAIN_TIMELINE,
            source_clip: Some(ClipId(1)),
            source_signature: "b".repeat(64),
            center: [5000, 5000],
            box_size: [1000, 1000],
            step_frames: 10,
            corrections: Vec::new(),
            motion: TrackMotion::Position,
            samples: vec![sample(0), sample(10), sample(19)],
            followers: vec![MotionFollower {
                clip: ClipId(2),
                effect: EffectId(7),
                target: MotionTarget::Graphic {
                    motion: TrackMotion::Position,
                },
                signature: "a".repeat(64),
            }],
        },
    );
    document.validate().unwrap();
    document
}

/// A copy keeps the movement as keyframes and is not followed any more, and
/// markers stay where they are.
#[test]
fn a_copy_of_a_clip_that_follows_a_track_moves_on_its_own() {
    let curve = keys(&[(0, 100), (19, 150)]);
    let mut document = followed(&curve);
    let (tracks, markers) = (document.motion_tracks.clone(), document.markers.clone());
    let copied = copy(&document, &[1, 2]);
    let plan = paste(&mut document, &copied, 100, ThreePointMode::Overwrite);
    let pasted = document.clip(plan.clips[1]).unwrap();
    assert_eq!(pasted.effects[0].keyframes["scale_percent"], curve);
    assert_eq!(document.motion_tracks, tracks);
    assert_eq!(document.markers, markers);
}

#[test]
fn five_hundred_clips_paste_quickly_and_undo_once() {
    let row = |first: i64, make: fn(u64, i64, i64) -> Clip| -> Vec<Clip> {
        (0..250)
            .map(|index| {
                let mut clip = make((first + index).cast_unsigned(), index * 12, 12);
                clip.effects = vec![effect(
                    "transform",
                    &[],
                    Some(("scale_percent", keys(&[(0, 100), (11, 120)]))),
                )];
                clip
            })
            .collect()
    };
    let mut audio = row(301, sound);
    for clip in &mut audio {
        clip.effects.clear();
        clip.audio_gain_curve = Some(Box::new(keys(&[(0, 0), (11, -100)])));
    }
    let document = project(row(1, solid), Vec::new(), audio);
    let ids: BTreeSet<_> = (document.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    assert_eq!(ids.len(), 500);
    let mut history = History::new(
        document.clone(),
        RetentionPolicy::Fold,
        RoleBounds::ORDINARY,
    )
    .unwrap();

    for (mode, at) in [
        (ThreePointMode::Overwrite, 1_506),
        (ThreePointMode::Insert, 1_506),
    ] {
        let started = Instant::now();
        let plan = CopiedClips::copy(&document, &ids)
            .unwrap()
            .paste(&document, TimeCode(at), mode)
            .unwrap();
        let planned = started.elapsed();
        history.execute(Command::DoBatch(plan.operations)).unwrap();
        let took = started.elapsed();
        println!("500 clips, {mode:?}: planned in {planned:?}, pasted in {took:?}");
        assert!(took.as_millis() < 1_000, "{mode:?} took {took:?}");
        assert!(
            plan.clips
                .iter()
                .all(|clip| history.document().clip(*clip).is_some())
        );
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), &document);
    }
}

#[test]
fn a_paste_that_reuses_an_id_is_refused_and_changes_nothing() {
    let document = project(vec![solid(1, 0, 20)], Vec::new(), Vec::new());
    let clips = |clips: Vec<(TrackId, Clip)>| Operation::PasteClips {
        mode: ThreePointMode::Overwrite,
        clips: clips
            .into_iter()
            .map(|(track, clip)| PastedClip { track, clip })
            .collect(),
        remove: Vec::new(),
    };
    for (refused, error) in [
        (
            vec![(V1, solid(1, 50, 5))],
            OpError::DuplicateClip(ClipId(1)),
        ),
        // Clip 900 is inside the shot.
        (
            vec![(V1, solid(900, 50, 5))],
            OpError::DuplicateClip(ClipId(900)),
        ),
        (
            vec![(V1, solid(2, 50, 5)), (V2, solid(2, 50, 5))],
            OpError::DuplicateClip(ClipId(2)),
        ),
        (
            vec![(TrackId(99), solid(2, 50, 5))],
            OpError::MissingTrack(TrackId(99)),
        ),
        (Vec::new(), OpError::TooFewLinkedClips { minimum: 1 }),
    ] {
        let mut after = document.clone();
        assert_eq!(clips(refused).apply(&mut after), Err(error));
        assert_eq!(after, document);
    }
    for bad in [solid(2, -5, 5), solid(2, 50, 0)] {
        let mut after = document.clone();
        assert!(clips(vec![(V1, bad)]).apply(&mut after).is_err());
        assert_eq!(after, document);
    }
    let overlapping = clips(vec![(V1, solid(2, 50, 20)), (V1, solid(3, 60, 20))]);
    assert!(overlapping.apply(&mut document.clone()).is_err());
}

fn done(operations: Vec<Operation>) -> JournalCommand {
    JournalCommand::DoBatch(operations)
}

fn matte(track: TrackId) -> TrackMatte {
    TrackMatte {
        track,
        channel: MatteChannel::Alpha,
        invert: false,
    }
}

/// Clip 1 is shaped by the track of clip 2.
fn shaped() -> Document {
    let mut clip = solid(1, 0, 20);
    clip.track_matte = Some(matte(V2));
    project(vec![clip], vec![solid(2, 0, 20)], Vec::new())
}

fn add_solid(track: TrackId, at: i64, frames: i64) -> Operation {
    Operation::AddSolidClip {
        track,
        timeline_start: TimeCode(at),
        duration: TimeCode(frames),
        color: SolidColor { r: 200, g: 0, b: 0 },
    }
}

fn add_track(id: TrackId) -> Operation {
    Operation::AddTrack {
        track: track(id, TrackKind::Video, Vec::new()),
    }
}

/// The batch that puts another shape on a new track with the id of the old one.
fn other_shape() -> Vec<Operation> {
    vec![
        Operation::DeleteClip { clip: ClipId(1) },
        Operation::RemoveTrack { track: V2 },
        add_track(V2),
        add_solid(V2, 0, 5),
    ]
}

fn after(before: &Document, operations: &[Operation]) -> Document {
    let mut after = before.clone();
    crate::apply_batch(&mut after, operations).unwrap();
    after
}

#[test]
fn a_matte_track_whose_id_is_given_out_again_is_not_the_one_that_was_copied() {
    let before = shaped();
    let batch = other_shape();
    let changed = after(&before, &batch);
    let copied = copy(&before, &[1]);
    assert_eq!(copied.check_project(&changed), Ok(()), "the id is there");
    let coalesced = JournalCommand::DoBatchCoalesced {
        operations: batch.clone(),
        coalesce_key: "drag".to_owned(),
    };
    for change in [
        Some(done(batch.clone())),
        Some(coalesced),
        // The same change arriving some other way.
        Some(JournalCommand::Undo),
        Some(JournalCommand::Redo),
        None,
    ] {
        assert!(
            !copied.same_after(&before, &changed, change.as_ref()),
            "{change:?}"
        );
    }

    // The same inside a shot.
    let mut inside = before.clone();
    let shot = &mut inside.composites[0];
    shot.tracks = std::mem::take(&mut inside.tracks);
    inside.tracks = vec![track(TrackId(9), TrackKind::Video, Vec::new())];
    inside.duration = TimeCode::ZERO;
    inside.composites[0].duration = TimeCode(20);
    inside.validate().unwrap();
    let copied = copy(&inside.opened_at(SHOT).unwrap(), &[1]);
    let batch: Vec<_> = batch.into_iter().map(|edit| edit.inside(SHOT)).collect();
    let changed = after(&inside, &batch);
    for change in [Some(done(batch)), Some(JournalCommand::Undo), None] {
        assert!(
            !copied.same_after(&inside, &changed, change.as_ref()),
            "{change:?}"
        );
    }
    let gone = [Operation::RemoveComposite { composite: SHOT }];
    let changed = after(&inside, &gone);
    assert!(!copied.same_after(&inside, &changed, Some(&done(gone.to_vec()))));
}

#[test]
fn a_shape_that_only_exists_in_a_shot_is_not_the_one_that_was_copied() {
    let before = shaped();
    let copied = copy(&before, &[1]);
    let mut moved = before.clone();
    moved.tracks[0].clips.clear();
    let shape = moved.tracks.remove(1);
    moved.composites[0].tracks = vec![shape];
    assert!(!copied.same_after(&before, &moved, None));
    assert!(!copied.same_after(&before, &moved, Some(&done(Vec::new()))));
}

#[test]
fn editing_the_matte_or_anything_else_keeps_what_was_copied() {
    let mut before = shaped();
    let mut spare = before.composites[0].clone();
    spare.id = OUTER;
    spare.name = "Spare".to_owned();
    spare.tracks = Vec::new();
    spare.duration = TimeCode::ZERO;
    before.composites.push(spare);
    let copied = copy(&before, &[1]);
    let red = SolidColor { r: 200, g: 0, b: 0 };
    for operations in [
        vec![Operation::SetSolidColor {
            clip: ClipId(2),
            color: red,
        }],
        vec![Operation::SplitClip {
            clip: ClipId(2),
            at: TimeCode(5),
        }],
        vec![
            Operation::DeleteClip { clip: ClipId(2) },
            add_solid(V2, 3, 9),
        ],
        vec![Operation::DeleteClip { clip: ClipId(1) }],
        vec![Operation::RemoveTrack { track: A1 }],
        vec![Operation::RemoveComposite { composite: OUTER }],
        vec![add_solid(TrackId(9), 300, 9).inside(SHOT)],
    ] {
        let changed = after(&before, &operations);
        assert!(
            copied.same_after(&before, &changed, Some(&done(operations.clone()))),
            "{operations:?}"
        );
    }

    // Undoing what has nothing to do with the shape keeps it too, and so does
    // a ripple that only moved it.
    for operations in [
        vec![Operation::DeleteClip { clip: ClipId(1) }],
        vec![add_solid(V1, 50, 9)],
        vec![Operation::RemoveTrack { track: A1 }],
        vec![Operation::RippleInsertGap {
            track: V1,
            at: TimeCode::ZERO,
            duration: TimeCode(30),
        }],
    ] {
        let changed = after(&before, &operations);
        assert!(
            copied.same_after(&changed, &before, Some(&JournalCommand::Undo)),
            "{operations:?}"
        );
    }
}

#[test]
fn a_new_picture_size_lets_go_of_what_was_copied() {
    let before = shaped();
    let copied = copy(&before, &[1]);
    let format = |resolution| {
        vec![Operation::SetProjectFormat {
            resolution,
            fps: before.fps,
            keep_shapes: true,
        }]
    };
    let (width, height) = before.resolution;
    let turned = format((height, width));
    let changed = after(&before, &turned);
    assert!(!copied.same_after(&before, &changed, Some(&done(turned))));
    let copied_there = copy(&changed, &[1]);
    assert!(!copied_there.same_after(&changed, &before, Some(&JournalCommand::Undo)));

    let same = format((width, height));
    assert!(copied.same_after(&before, &after(&before, &same), Some(&done(same))));
}

/// Clips 1, 2 and 3 use a media file, a look and a shot.
fn with_things() -> Document {
    let mut look = solid(2, 50, 20);
    look.effects = vec![effect(
        "creative_look",
        &[(LUT_ASSET_ID_PARAMETER, 1)],
        None,
    )];
    let shown = Clip::showing(
        ClipId(3),
        ClipContent::Composite(SHOT),
        TimeCode::ZERO..TimeCode(50),
        TimeCode(100),
    );
    let mut document = project(Vec::new(), Vec::new(), vec![sound(1, 0, 20)]);
    document.lut_assets.push(LutAsset {
        id: LutAssetId(1),
        sha256: "a".repeat(64),
        title: "Look".to_owned(),
        kind: LutAssetKind::Cube3d,
        size: 33,
        byte_len: 100,
        domain_min_millionths: [0; 3],
        authored_space: crate::WorkingSpace::Sdr709,
        domain_max_millionths: [1_000_000; 3],
        source: LutAssetSource::Builtin {
            name: "look".to_owned(),
        },
    });
    document.tracks[0].clips = vec![look, shown];
    document.composites[0].tracks[0].clips = vec![{
        let mut clip = sound(900, 0, 200);
        clip.asset = AssetId(2);
        clip.source_range = TimeCode::ZERO..TimeCode(160);
        clip
    }];
    document
}

#[test]
fn media_a_look_or_a_shot_with_the_same_id_is_compared_by_what_it_is() {
    let before = with_things();
    let [media, look, shot] = [1, 2, 3].map(|clip| copy(&before, &[clip]));
    let changed = |change: fn(&mut Document)| {
        let mut document = before.clone();
        change(&mut document);
        [&media, &look, &shot].map(|copied| {
            let undone = copied.same_after(&before, &document, Some(&JournalCommand::Undo));
            assert_eq!(undone, copied.same_after(&before, &document, None));
            undone
        })
    };
    assert_eq!(changed(|_| ()), [true, true, true]);
    assert_eq!(
        changed(|document| document.media_pool[0].path = "/other.mov".into()),
        [false, true, true]
    );
    assert_eq!(
        changed(|document| document.media_pool[1].path = "/other.mov".into()),
        [true, true, false],
        "media inside the shot"
    );
    assert_eq!(
        changed(|document| {
            document.media_pool[0].name = "Renamed".to_owned();
            document.media_pool[0]
                .color_description
                .confidence_basis_points = 5;
            document.media_pool[0].source_fingerprint = MediaSourceFingerprint {
                content_sha256: Some("b".repeat(64)),
                byte_len: Some(9),
            };
        }),
        [true, true, true],
        "what is known about a file is not the file"
    );
    assert_eq!(
        changed(|document| document.lut_assets[0].sha256 = "c".repeat(64)),
        [true, false, true]
    );
    assert_eq!(
        changed(|document| {
            let clips = &mut document.composites[0].tracks[0].clips;
            *clips = vec![solid(900, 0, 200)];
        }),
        [true, true, false]
    );
    assert_eq!(
        changed(|document| {
            let shot = &mut document.composites[0];
            shot.name = "Renamed".to_owned();
            shot.tracks[0].name = Some("Renamed".to_owned());
            shot.markers.clear();
        }),
        [true, true, true]
    );
}

#[test]
fn a_file_that_was_moved_or_is_offline_is_still_the_same_file() {
    let mut before = with_things();
    let media = copy(&before, &[1]);
    let same = |before: &Document, after: &Document| media.same_after(before, after, None);
    before.media_pool[0].source_fingerprint = MediaSourceFingerprint {
        content_sha256: Some("b".repeat(64)),
        byte_len: Some(9),
    };
    let mut moved = before.clone();
    moved.media_pool[0].path = "/moved/1.mov".into();
    assert!(same(&before, &moved));

    let offline = |locator: &str| {
        let mut document = with_things();
        document.media_pool[0].path = std::path::PathBuf::new();
        document.media_pool[0].remote_locator = Some(crate::RemoteLocator::new(locator.to_owned()));
        document
    };
    assert!(same(&offline("file://a/1.mov"), &offline("file://a/1.mov")));
    assert!(!same(
        &offline("file://a/1.mov"),
        &offline("file://a/2.mov")
    ));
}

#[test]
fn a_file_replaced_in_the_same_place_or_without_a_place_is_not_the_same_file() {
    let holding = |path: &str, contents: Option<&str>| {
        let mut document = with_things();
        document.media_pool[0].path = path.into();
        document.media_pool[0].source_fingerprint = MediaSourceFingerprint {
            content_sha256: contents.map(|digit| digit.repeat(64)),
            byte_len: contents.map(|_| 9),
        };
        document
    };
    let same =
        |before: &Document, after: &Document| copy(before, &[1]).same_after(before, after, None);
    let (first, second) = (Some("a"), Some("b"));
    assert!(!same(&holding("/1.mov", first), &holding("/1.mov", second)));
    // Contents that are not known yet leave the place to go by.
    assert!(same(&holding("/1.mov", None), &holding("/1.mov", first)));
    assert!(!same(&holding("/1.mov", None), &holding("/2.mov", first)));
    // Offline media can have no place at all.
    assert!(!same(&holding("", None), &holding("", None)));
    assert!(!same(&holding("", first), &holding("", None)));
    assert!(same(&holding("", first), &holding("", first)));
}

#[test]
fn removing_a_look_or_shot_lets_go_even_when_its_id_comes_back() {
    let before = with_things();
    let [media, look, shot] = [1, 2, 3].map(|clip| copy(&before, &[clip]));
    let lets_go = |operation: Operation| {
        let change = done(vec![operation]);
        [&media, &look, &shot].map(|copied| !copied.same_after(&before, &before, Some(&change)))
    };
    let lut_asset = LutAssetId(1);
    assert_eq!(
        lets_go(Operation::RemoveLutAsset { lut_asset }),
        [false, true, false]
    );
    assert_eq!(
        lets_go(Operation::RemoveComposite { composite: SHOT }),
        [false, false, true]
    );
    assert_eq!(
        lets_go(Operation::RemoveComposite { composite: OUTER }),
        [false, false, false]
    );
}

/// The shape of a shape is part of it.
#[test]
fn a_matte_is_compared_with_everything_that_shapes_it() {
    let mut before = shaped();
    before.tracks[1].clips[0].track_matte = Some(matte(TrackId(10)));
    let deepest = track(TrackId(10), TrackKind::Video, vec![solid(3, 0, 20)]);
    before.tracks.push(deepest);
    before.validate().unwrap();
    let copied = copy(&before, &[1]);
    let mut changed = before.clone();
    changed.tracks[3].clips = vec![solid(3, 0, 5)];
    assert!(!copied.same_after(&before, &changed, None));
    let mut elsewhere = before.clone();
    elsewhere.tracks[0].clips.push(solid(4, 90, 5));
    assert!(copied.same_after(&before, &elsewhere, None));
}

#[test]
fn clips_that_need_nothing_are_never_let_go() {
    let before = shaped();
    let copied = copy(&before, &[1, 2]);
    assert!(copied.stands_alone());
    let changed = after(&before, &other_shape());
    let empty = Document::default();
    for (document, change) in [
        (&changed, Some(done(other_shape()))),
        (&changed, Some(JournalCommand::Undo)),
        (&empty, None),
    ] {
        assert!(copied.same_after(&before, document, change.as_ref()));
    }
}

/// Take `clips` off `document` and paste them at `at`, as one operation.
fn plan_move(document: &Document, clips: &[u64], at: i64, mode: ThreePointMode) -> PastePlan {
    copy(document, clips)
        .paste(document, TimeCode(at), mode)
        .unwrap()
        .removing(&clips.iter().copied().map(ClipId).collect())
}

fn moved(document: &Document, clips: &[u64], at: i64, mode: ThreePointMode) -> Document {
    let plan = plan_move(document, clips, at, mode);
    let moved = after(document, &plan.operations);
    moved.validate().unwrap();
    assert!(clips.iter().all(|clip| moved.clip(ClipId(*clip)).is_none()));
    assert!(plan.clips.iter().all(|clip| moved.clip(*clip).is_some()));
    moved
}

/// What the same move gives when every clip is deleted first.
fn deleted_then_pasted(
    document: &Document,
    clips: &[u64],
    at: i64,
    mode: ThreePointMode,
) -> Result<Document, crate::BatchError> {
    let mut operations: Vec<_> = (clips.iter())
        .map(|clip| Operation::DeleteClip {
            clip: ClipId(*clip),
        })
        .collect();
    let plan = copy(document, clips).paste(document, TimeCode(at), mode);
    operations.extend(plan.unwrap().operations);
    let mut after = document.clone();
    crate::apply_batch(&mut after, &operations).map(|()| after)
}

/// Sounds 1 and 2 fill 0..100. Track, bus and master all have keys at 0 and 80.
fn automated() -> Document {
    let mut document = project(
        Vec::new(),
        Vec::new(),
        vec![sound(1, 0, 50), sound(2, 50, 50)],
    );
    let curve = Some(keys(&[(0, 0), (80, -30)]));
    let mix = &mut document.audio_mix;
    mix.tracks = vec![crate::TrackMix {
        gain_curve: curve.clone(),
        pan_curve: curve.clone(),
        ..crate::TrackMix::neutral(A1)
    }];
    mix.buses = vec![AudioBus {
        id: AudioBusId(1),
        name: "Bus".to_owned(),
        tracks: vec![A1],
        gain_tenth_db: 0,
        gain_curve: curve.clone(),
        effects: Vec::new(),
        ducking_sidechain_tracks: Vec::new(),
    }];
    mix.master.gain_curve = curve;
    document.validate().unwrap();
    document
}

#[test]
fn moving_clips_keeps_the_automation_past_where_they_were() {
    let document = automated();
    for mode in [ThreePointMode::Overwrite, ThreePointMode::Insert] {
        for (clips, at, duration) in [
            (vec![2], 100, 150),
            (vec![1, 2], 100, 200),
            // Onto itself.
            (vec![2], 50, 100),
            (vec![1, 2], 0, 100),
        ] {
            let after = moved(&document, &clips, at, mode);
            let case = format!("{clips:?} at {at}, {mode:?}");
            assert_eq!(after.duration, TimeCode(duration), "{case}");
            assert_eq!(after.audio_mix.buses, document.audio_mix.buses, "{case}");
            assert_eq!(after.audio_mix.master, document.audio_mix.master, "{case}");
            // An insert moves the keys of its own track that come after it.
            if mode == ThreePointMode::Overwrite || at == 100 {
                assert_eq!(after.audio_mix.tracks, document.audio_mix.tracks, "{case}");
            }
        }
    }
}

/// Sound 2 leaves a gap behind, so the timeline ends sooner: 40 frames go in
/// front of 50. The keys of the track move first and are cut to fit after.
#[test]
fn a_move_that_shortens_the_timeline_fits_the_automation_to_its_new_end() {
    let mut document = automated();
    document.tracks[2].clips = vec![sound(1, 0, 50), sound(2, 60, 40)];
    let curve = keys(&[(0, 0), (95, -300)]);
    document.audio_mix.tracks[0].gain_curve = Some(curve.clone());
    document.audio_mix.master.gain_curve = Some(curve.clone());
    document.validate().unwrap();
    let after = moved(&document, &[2], 0, ThreePointMode::Insert);
    let end = TimeCode(90);
    assert_eq!(after.duration, end);
    assert_eq!(
        after.audio_mix.master.gain_curve,
        Some(crate::clamp_project_curve(&curve, end))
    );
    let mut later = curve;
    for key in &mut later.keyframes {
        key.at.0 += 40;
    }
    assert_eq!(
        after.audio_mix.tracks[0].gain_curve,
        Some(crate::clamp_project_curve(&later, end))
    );
}

proptest! {
    #[test]
    fn a_move_is_a_delete_and_a_paste(
        lower in prop::collection::vec((any_clip(), 0_i64..30), 1..4),
        upper in prop::collection::vec((any_clip(), 0_i64..30), 0..3),
        chosen in prop::collection::vec(any::<bool>(), 7),
        linked in any::<bool>(),
        insert in any::<bool>(),
        at in 0_i64..900,
    ) {
        let probe = project(Vec::new(), Vec::new(), Vec::new());
        let mut id = 0;
        let mut row = |clips: Vec<(Clip, i64)>| {
            let mut from = 0;
            clips.into_iter().map(|(mut clip, gap)| {
                id += 1;
                clip.id = ClipId(id);
                clip.link = linked.then_some(LinkId(1 + id % 2));
                clip.timeline_start = TimeCode(from + gap);
                from = probe.clip_end(&clip).unwrap().0;
                clip
            }).collect::<Vec<_>>()
        };
        let (lower, upper) = (row(lower), row(upper));
        let document = project(lower, upper, vec![sound(20, 0, 60), sound(21, 90, 60)]);
        let mut ids: Vec<u64> = document.tracks.iter().flat_map(|track| &track.clips)
            .zip(&chosen).filter(|(_, chosen)| **chosen).map(|(clip, _)| clip.id.0).collect();
        if ids.is_empty() { ids.push(1); }
        let mode = if insert { ThreePointMode::Insert } else { ThreePointMode::Overwrite };
        let plan = plan_move(&document, &ids, at, mode);
        let mut one = document.clone();
        let one = crate::apply_batch(&mut one, &plan.operations).map(|()| one);
        prop_assert_eq!(
            one.map_err(|_| ()),
            deleted_then_pasted(&document, &ids, at, mode).map_err(|_| ())
        );
    }
}

#[test]
fn a_move_settles_links_and_motion_tracks_as_deleting_does() {
    let mut document = followed(&keys(&[(0, 100), (19, 150)]));
    for track in &mut document.tracks[..2] {
        track.clips[0].link = Some(LinkId(1));
    }
    for clips in [vec![1], vec![2], vec![1, 2]] {
        for mode in [ThreePointMode::Overwrite, ThreePointMode::Insert] {
            let after = moved(&document, &clips, 10, mode);
            assert_eq!(
                Ok(&after),
                deleted_then_pasted(&document, &clips, 10, mode).as_ref()
            );
            let subject = &after.motion_tracks["Subject"];
            assert_eq!(subject.source_clip.is_none(), clips.contains(&1));
            assert_eq!(subject.followers.is_empty(), clips.contains(&2));
        }
    }
    let both = moved(&document, &[1, 2], 100, ThreePointMode::Overwrite);
    let links: Vec<_> = (both.tracks.iter().flat_map(|track| &track.clips))
        .map(|clip| clip.link)
        .collect();
    assert_eq!(links, [Some(LinkId(2)); 2]);
}

#[test]
fn undo_and_redo_of_a_move_give_back_the_exact_project() {
    let document = automated();
    for mode in [ThreePointMode::Overwrite, ThreePointMode::Insert] {
        for (clips, at) in [(vec![2], 100), (vec![1, 2], 20), (vec![1], 0)] {
            let plan = plan_move(&document, &clips, at, mode);
            let stored = serde_json::to_string(&plan.operations).unwrap();
            assert_eq!(
                serde_json::from_str::<Vec<Operation>>(&stored).unwrap(),
                plan.operations
            );
            let mut history = History::new(
                document.clone(),
                RetentionPolicy::Fold,
                RoleBounds::ORDINARY,
            )
            .unwrap();
            history.execute(Command::DoBatch(plan.operations)).unwrap();
            let after = Document::clone(history.document());
            assert_eq!(after, moved(&document, &clips, at, mode));
            history.execute(Command::Undo).unwrap();
            assert_eq!(history.document().as_ref(), &document);
            history.execute(Command::Redo).unwrap();
            assert_eq!(history.document().as_ref(), &after);
        }
    }
}

#[test]
fn a_paste_that_removes_nothing_is_stored_without_the_field() {
    let document = project(vec![solid(1, 0, 20)], Vec::new(), Vec::new());
    let plan = copy(&document, &[1]).paste(&document, TimeCode(50), ThreePointMode::Overwrite);
    let stored = serde_json::to_value(&plan.unwrap().operations[0]).unwrap();
    assert!(stored["PasteClips"].get("remove").is_none(), "{stored}");
    assert!(serde_json::from_value::<Operation>(stored).is_ok());
}

#[test]
fn a_move_refuses_a_clip_that_is_not_there_or_is_named_twice() {
    let document = project(vec![solid(1, 0, 20)], Vec::new(), Vec::new());
    let refused = |clips: &[u64]| {
        let plan = copy(&document, &[1]).paste(&document, TimeCode(50), ThreePointMode::Overwrite);
        let mut operation = plan.unwrap().operations.remove(0);
        let Operation::PasteClips { remove, .. } = &mut operation else {
            panic!("the paste itself");
        };
        remove.extend(clips.iter().copied().map(ClipId));
        let mut after = document.clone();
        let error = operation.apply(&mut after).unwrap_err();
        assert_eq!(after, document);
        error
    };
    assert_eq!(refused(&[1, 99]), OpError::MissingClip(ClipId(99)));
    // Clip 900 is inside the shot.
    assert_eq!(refused(&[900]), OpError::MissingClip(ClipId(900)));
    assert_eq!(refused(&[1, 1]), OpError::DuplicateClipSelection(ClipId(1)));
}

#[test]
fn a_piece_that_is_cut_off_never_takes_the_id_of_a_removed_clip() {
    // Clip 900 is inside the shot, so 901 is the next id once clip 901 is gone.
    let document = project(
        vec![solid(1, 0, 20), solid(901, 20, 20)],
        Vec::new(),
        vec![],
    );
    for mode in [ThreePointMode::Overwrite, ThreePointMode::Insert] {
        let mut after = document.clone();
        let paste = Operation::PasteClips {
            mode,
            clips: vec![PastedClip {
                track: V1,
                clip: solid(2, 5, 5),
            }],
            remove: vec![ClipId(901)],
        };
        paste.apply(&mut after).unwrap();
        assert_eq!(after.clip(ClipId(901)), None, "{mode:?}");
        assert_eq!(after.tracks[0].clips.len(), 3, "{mode:?}");
    }
}

#[test]
fn a_move_does_not_count_its_own_originals_as_covered() {
    let document = project(vec![solid(1, 0, 20), solid(2, 20, 20)], Vec::new(), vec![]);
    let plan = plan_move(&document, &[1], 10, ThreePointMode::Overwrite);
    let covered: Vec<_> = plan.overlaps(&document).unwrap().into_keys().collect();
    assert_eq!(covered, [ClipId(2)]);
}
