use std::{collections::BTreeMap, time::Instant};

use proptest::prelude::*;

use super::*;
use crate::{
    AssetId, AutomationCurve, BlendMode, ColorDescription, Command, Effect, EffectId, FreezeFrame,
    Keyframe, KeyframeInterpolation, MAIN_TIMELINE, Marker, MarkerId, MatteChannel, MediaAsset,
    MediaKind, MediaSourceFingerprint, MotionFollower, MotionSample, MotionTarget, MotionTrack,
    ParamValue, SolidColor, Title, TrackMatte, TrackMotion, Transition,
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
                text: format!("Hi {text}"),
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
            name: "crossfade".to_owned(),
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
        name: "wipe_left".to_owned(),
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

/// A copy keeps the movement as keyframes and is not followed any more, and
/// markers stay where they are.
#[test]
fn a_copy_of_a_clip_that_follows_a_track_moves_on_its_own() {
    let curve = keys(&[(0, 100), (19, 150)]);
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
