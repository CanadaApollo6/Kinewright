//! Clips linked to one whose speed changes, when they do not start and end
//! with it, and the room each of them needs.
use super::*;
use std::ops::Range;

/// The picture and its sound, each over its own frames of the timeline. Both
/// play the recording's frame 200 at the timeline's frame 0.
fn cut(picture: Range<i64>, sound: Range<i64>) -> Document {
    let mut document = plain();
    for (track, span) in document.tracks.iter_mut().zip([picture, sound]) {
        let clip = &mut track.clips[0];
        clip.timeline_start = TimeCode(span.start);
        clip.source_range = TimeCode(200 + span.start)..TimeCode(200 + span.end);
    }
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    document
}

/// Another clip on a track, from its frame `at` on.
fn followed(document: &mut Document, track: usize, id: u64, at: i64) {
    let mut next = document.clip(PICTURE).unwrap().clone();
    next.id = ClipId(id);
    next.link = None;
    next.time_remap = None;
    next.timeline_start = TimeCode(at);
    next.source_range = TimeCode(0)..TimeCode(20);
    document.tracks[track].clips.push(next);
    document.recompute_duration().unwrap();
    document.validate().unwrap();
}

fn start(document: &Document, id: u64) -> i64 {
    document.clip(ClipId(id)).unwrap().timeline_start.0
}

/// What the clip shows at the timeline's frames.
fn during(document: &Document, id: ClipId, frames: Range<i64>) -> Vec<i64> {
    let from = document.clip(id).unwrap().timeline_start.0;
    let shown = shown(document, id);
    frames
        .map(|at| shown[usize::try_from(at - from).unwrap()])
        .collect()
}

#[test]
fn a_rounded_recording_keeps_shared_points_on_both_sides_and_its_own_hidden_point() {
    let mut original = film(fps(24, 1), fps(24, 1));
    let mut recording = original.media_pool[0].clone();
    recording.id = AssetId(2);
    recording.fps = fps(30_000, 1001);
    original.media_pool.push(recording);
    let sound = &mut original.tracks[1].clips[0];
    sound.asset = AssetId(2);
    sound.timeline_start = TimeCode(150);
    sound.source_range = TimeCode(20)..TimeCode(220);
    // A cut at 220 includes one source frame that never plays. The point
    // at 170 was on the sound before the picture was linked to it.
    let saved = curved(
        &[
            (-17, -1228, LINEAR),
            (170, 232_288, LINEAR),
            (177, 241_029, LINEAR),
        ],
        160,
    );
    sound.time_remap = saved.clip(PICTURE).unwrap().time_remap.clone();
    original.validate().unwrap();
    let before = shown(&original, SOUND);
    let mut edited = original.clone();
    for at in [20, 240, 10, 70, 235] {
        let mut picture = line(&edited);
        picture.add_point(TimeCode(at)).unwrap();
        edited = drawn(&edited, &picture);
        assert_eq!(shown(&edited, SOUND), before);
    }
    let mut changed = edited.clone();
    let remap = changed.tracks[1].clips[0].time_remap.as_mut().unwrap();
    remap.curve.keyframes[0].value += 1;
    assert!(changed.validate().is_err());
    for at in [70, 20, 240, 235, 10] {
        edited = serde_json::from_slice(&serde_json::to_vec(&edited).unwrap()).unwrap();
        let sound = edited.clip(SOUND).unwrap();
        assert_eq!(sound.source_range, TimeCode(20)..TimeCode(220));
        let remap = sound.time_remap.as_ref().unwrap();
        assert!(
            remap
                .curve
                .keyframes
                .iter()
                .any(|key| key.at == TimeCode(at - 50))
        );
        let mut picture = line(&edited);
        let point = picture
            .points()
            .find(|point| point.at == TimeCode(at))
            .unwrap();
        assert!(picture.remove_point(point.index));
        edited = drawn(&edited, &picture);
        assert_eq!(shown(&edited, SOUND), before);
    }
    assert_eq!(edited, original);
}

#[test]
fn a_linked_clip_that_starts_earlier_plays_its_own_frames_there() {
    let document = cut(10..100, 0..100);
    let own = shown(&document, SOUND);
    let half = |document: &Document| {
        let mut line = line(document);
        line.set_speed(TimeCode(30), 5_000);
        drawn(document, &line)
    };
    let frozen = |document: &Document| {
        let mut line = line(document);
        assert!(line.freeze(TimeCode(40), 30));
        drawn(document, &line)
    };
    let turned = |document: &Document| {
        let mut line = line(document);
        line.reverse().unwrap();
        drawn(document, &line)
    };
    for (edited, end) in [
        (half(&document), 190),
        (frozen(&document), 130),
        (turned(&document), 100),
        // A clip that has a curve already, like the one in the review.
        (half(&frozen(&document)), 170),
    ] {
        assert_eq!(during(&edited, SOUND, 0..10), own[..10]);
        assert_eq!(
            during(&edited, SOUND, 10..end),
            during(&edited, PICTURE, 10..end)
        );
        assert_eq!(shown(&edited, SOUND).len(), usize::try_from(end).unwrap());
    }
    // One speed again, and both are what they were.
    let slow = half(&document);
    let mut back = line(&slow);
    back.set_speed(TimeCode(30), REAL_TIME);
    assert_eq!(drawn(&slow, &back).tracks, document.tracks);
}

/// An edit of a line.
type Edit = fn(&mut SpeedLine);

#[test]
fn a_linked_clip_that_ends_later_plays_its_own_frames_there() {
    let document = cut(0..60, 0..90);
    let own = shown(&document, SOUND);
    let edits: [(&str, Edit, i64); 4] = [
        (
            "half",
            |line| assert!(line.set_speed(TimeCode(5), 5_000)),
            120,
        ),
        ("frozen", |line| assert!(line.freeze(TimeCode(40), 30)), 90),
        ("turned", |line| line.reverse().unwrap(), 60),
        (
            "ramped",
            |line| assert!(line.ramp(TimeCode(30), 2_500, [5, 20, 5]).is_ok()),
            0,
        ),
    ];
    for (name, edit, end) in edits {
        let mut line = line(&document);
        edit(&mut line);
        let edited = drawn(&document, &line);
        let end = if end == 0 { line.duration().0 } else { end };
        assert_eq!(line.duration().0, end, "{name}");
        let after = shown(&edited, SOUND);
        assert_eq!(after.len(), usize::try_from(end + 30).unwrap(), "{name}");
        assert_eq!(during(&edited, SOUND, end..end + 30), own[60..], "{name}");
        let (sound, picture) = (
            during(&edited, SOUND, 0..end),
            during(&edited, PICTURE, 0..end),
        );
        let off = sound.iter().zip(&picture).map(|(a, b)| (a - b).abs());
        assert_eq!(off.max(), Some(0), "{name}");
    }
}

#[test]
fn a_linked_clip_that_ends_earlier_ends_on_the_same_picture() {
    let document = cut(0..100, 0..60);
    let own = shown(&document, SOUND);
    // A freeze after its end does nothing to it.
    let mut later = line(&document);
    later.freeze(TimeCode(80), 30);
    assert_eq!(shown(&drawn(&document, &later), SOUND), own);
    let mut inside = line(&document);
    inside.freeze(TimeCode(20), 30);
    let after = shown(&drawn(&document, &inside), SOUND);
    assert_eq!((after.len(), after.last()), (90, own.last()));
    let mut slow = line(&document);
    slow.add_point(TimeCode(40));
    slow.set_speed(TimeCode(70), 5_000);
    let after = shown(&drawn(&document, &slow), SOUND);
    assert_eq!((after.len(), after.last()), (80, own.last()));
}

/// One half of a split clip is still linked to the sound of the other.
#[test]
fn a_linked_clip_at_another_time_is_left_alone() {
    for sound in [60..100, 80..100] {
        let document = cut(0..60, sound);
        let mut line = line(&document);
        line.set_speed(TimeCode(30), 5_000);
        let edited = drawn(&document, &line);
        assert_eq!(edited.clip(SOUND), document.clip(SOUND));
        assert_eq!(shown(&edited, PICTURE).len(), 120);
    }
}

/// The review's first case: only the picture's track ripples.
#[test]
fn a_track_that_does_not_ripple_gets_room_too() {
    for locks in [[true, false], [false, true], [false, false], [true, true]] {
        let mut document = cut(0..60, 0..60);
        for (track, lock) in document.tracks.iter_mut().zip(locks) {
            track.sync_lock = lock;
        }
        followed(&mut document, 0, 3, 60);
        followed(&mut document, 1, 4, 60);
        followed(&mut document, 1, 5, 95);
        let mut line = line(&document);
        assert!(line.set_speed(TimeCode(5), 5_000));
        let edited = drawn(&document, &line);
        let starts = [3, 4, 5].map(|id| start(&edited, id));
        assert_eq!(starts, [120, 120, 155], "{locks:?}");
        assert_eq!(shown(&edited, SOUND).len(), 120);
    }
}

/// The review's second case: the clips linked to each other end apart.
#[test]
fn every_linked_clip_gets_room_at_its_own_end() {
    for locks in [[true, true], [true, false], [false, true]] {
        for (picture, sound) in [(70, 60), (60, 70)] {
            let mut document = cut(0..picture, 0..sound);
            for (track, lock) in document.tracks.iter_mut().zip(locks) {
                track.sync_lock = lock;
            }
            followed(&mut document, 0, 3, picture);
            followed(&mut document, 1, 4, sound);
            let mut line = line(&document);
            line.freeze(TimeCode(20), 30);
            let edited = drawn(&document, &line);
            assert_eq!(start(&edited, 3), picture + 30, "{locks:?}");
            assert_eq!(start(&edited, 4), sound + 30, "{locks:?}");
        }
    }
}

#[test]
fn a_track_with_room_stays_as_it_is() {
    let mut document = cut(0..60, 0..60);
    document.tracks[1].sync_lock = false;
    followed(&mut document, 0, 3, 60);
    followed(&mut document, 1, 4, 90);
    let mut line = line(&document);
    line.freeze(TimeCode(20), 30);
    let edited = drawn(&document, &line);
    assert_eq!([3, 4].map(|id| start(&edited, id)), [90, 90]);
}

/// Every mix of locks, starts, ends and edits leaves a timeline that plays
/// or refuses a late start that lost its entire span.
#[test]
fn random_linked_clips_always_get_their_room() {
    let mut random = Random(53);
    for round in 0..3_000 {
        let picture = random.range(0, 40)..random.range(60, 150);
        let sound = random.range(0, 40)..random.range(60, 150);
        let mut document = cut(picture.clone(), sound.clone());
        for (index, end) in [(0, picture.end), (1, sound.end)] {
            document.tracks[index].sync_lock = random.range(0, 2) == 0;
            let id = 3 + u64::try_from(index).unwrap();
            followed(&mut document, index, id, end + random.range(0, 40));
        }
        let own = shown(&document, SOUND);
        for _ in 0..3 {
            let mut line = line(&document);
            let at = TimeCode(random.range(0, line.duration().0));
            match random.range(0, 5) {
                0 => assert!(line.freeze(at, random.range(1, 50))),
                1 => line.reverse().unwrap(),
                2 => drop(line.ramp(at, 2_500, [4, 10, 4])),
                3 => assert!(line.set_speed(at, random.range(1, 40) * 500)),
                _ => {
                    line.add_point(at);
                    assert!(line.set_speed(at, random.range(1, 40) * 500));
                }
            }
            let edits = match line.operations(&document, PICTURE, &[SOUND]) {
                Err(OpError::ZeroProjectDuration(SOUND)) => {
                    let lasts = |id| {
                        document
                            .clip_duration(document.clip(id).unwrap())
                            .unwrap()
                            .0
                    };
                    assert!(sound.start > picture.start, "{round}");
                    assert!(
                        lasts(PICTURE) - line.duration().0 >= lasts(SOUND),
                        "{round}"
                    );
                    continue;
                }
                result => result.unwrap(),
            };
            for edit in edits {
                edit.apply(&mut document).unwrap();
            }
            document.validate().unwrap();
            // The gap may move clips linked to each other, but never apart.
            let from = [PICTURE, SOUND].map(|id| start(&document, id.0));
            assert_eq!(from, [picture.start, sound.start], "{round}");
            let early = usize::try_from((picture.start - sound.start).max(0)).unwrap();
            assert_eq!(shown(&document, SOUND)[..early], own[..early], "{round}");
        }
    }
}

/// Sound that is out of step: the picture has frames before its first one.
#[test]
fn a_follower_that_cannot_play_is_refused_by_name() {
    let mut document = cut(0..60, 0..60);
    document.tracks[1].clips[0].source_range = TimeCode(0)..TimeCode(60);
    // Where its source runs out on the way, it is cut short there.
    let mut forth = line(&document);
    forth.add_point(TimeCode(20));
    forth.set_speed(TimeCode(30), -10_000);
    let edited = drawn(&document, &forth);
    assert_eq!(shown(&edited, PICTURE).len(), 60);
    assert_eq!(shown(&edited, SOUND).last(), Some(&0));

    let falls = |at: i64, value: i64| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let edit = Operation::SetClipTimeRemap {
        clip: PICTURE,
        remap: TimeRemap {
            fractions: None,
            curve: crate::AutomationCurve {
                keyframes: vec![falls(0, 500_000), falls(60, 200_000)],
                motion: None,
            },
            duration: TimeCode(60),
            sampling: FrameSampling::Nearest,
        },
    };
    edit.apply(&mut document).unwrap();
    // Turned round, the picture starts far before where it did.
    let mut line = super::line(&document);
    line.reverse().unwrap();
    let error = line.operations(&document, PICTURE, &[SOUND]).unwrap_err();
    let error = error.to_string();
    assert!(
        error.contains("clip 2") && error.contains("start of the source"),
        "{error}"
    );
}

fn split_sound(document: &mut Document, clip: ClipId, at: i64) -> ClipId {
    let right = document.next_clip_id().unwrap();
    Operation::SplitClip {
        clip,
        at: TimeCode(at),
    }
    .apply(document)
    .unwrap();
    right
}

fn edit_linked(document: &Document, line: &SpeedLine, members: &[ClipId]) -> Document {
    let mut edited = document.clone();
    let edits = line.operations(document, PICTURE, members).unwrap();
    crate::apply_batch(&mut edited, &edits).unwrap();
    edited.validate().unwrap();
    edited
}

#[test]
fn split_sound_keeps_its_cut_when_a_freeze_moves_it() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let mut freeze = line(&document);
    assert!(freeze.freeze(TimeCode(20), 30));
    let edited = edit_linked(&document, &freeze, &[SOUND, right]);
    assert_eq!(start(&edited, right.0), 80);
    assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 0..80));
    assert_eq!(shown(&edited, right), (250..300).collect::<Vec<_>>());
    assert_eq!(edited.duration, TimeCode(130));
}

#[test]
fn split_sound_holds_the_clamped_picture_on_the_right_of_the_cut() {
    for (last, at, edge) in [(100_005, 99, 99), (100_999, 0, 129)] {
        let mut document = curved(&[(0, 0, LINEAR), (99, last, LINEAR)], 100);
        document.media_pool[0].duration = TimeCode(100);
        for track in &mut document.tracks {
            track.clips[0].timeline_start = TimeCode::ZERO;
            track.clips[0].source_range = TimeCode(0)..TimeCode(100);
        }
        document.recompute_duration().unwrap();
        document.validate().unwrap();
        let right = split_sound(&mut document, SOUND, 99);
        let mut freeze = line(&document);
        assert!(freeze.freeze(TimeCode(at), 30));
        let edited = edit_linked(&document, &freeze, &[SOUND, right]);
        assert_eq!(start(&edited, right.0), edge);
        assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 0..edge));
        assert_eq!(
            shown(&edited, right),
            vec![99; usize::try_from(130 - edge).unwrap()]
        );
    }
}

#[test]
fn split_sound_keeps_an_eased_cut_between_keys_at_twice_the_picture_rate() {
    let mut document = curved(
        &[
            (0, 0, KeyframeInterpolation::EaseIn),
            (100, 103_050, LINEAR),
        ],
        100,
    );
    document.media_pool[0].duration = TimeCode(100);
    let mut audio = document.media_pool[0].clone();
    audio.id = AssetId(2);
    audio.fps = fps(60, 1);
    audio.duration = TimeCode(200);
    document.media_pool.push(audio);
    document.tracks[1].clips[0].asset = AssetId(2);
    for (track, end) in document.tracks.iter_mut().zip([100, 200]) {
        track.clips[0].timeline_start = TimeCode::ZERO;
        track.clips[0].source_range = TimeCode::ZERO..TimeCode(end);
    }
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    let right = split_sound(&mut document, SOUND, 99);
    let mut freeze = line(&document);
    assert!(freeze.freeze(TimeCode::ZERO, 30));
    let edited = edit_linked(&document, &freeze, &[SOUND, right]);
    assert_eq!(start(&edited, right.0), 129);
    assert_eq!(shown(&edited, right), shown(&document, right));
    let expected = (0..129_i64)
        .map(|at| 2 * 103_050 * (at - 30).max(0).pow(2) / (100 * 100 * MILLI_FRAMES))
        .collect::<Vec<_>>();
    assert_eq!(shown(&edited, SOUND), expected);
}

#[test]
fn split_sound_moves_each_cut_once_and_keeps_the_tail() {
    for locks in [[true, true], [false, true], [true, false], [false, false]] {
        let mut document = cut(0..100, 0..120);
        let mut track = document.tracks[1].clone();
        track.id = TrackId(3);
        let other = ClipId(3);
        track.clips[0].id = other;
        document.tracks.push(track);
        let right = split_sound(&mut document, SOUND, 50);
        let last = split_sound(&mut document, right, 75);
        let second = split_sound(&mut document, other, 35);
        for (track, lock) in document.tracks[1..].iter_mut().zip(locks) {
            track.sync_lock = lock;
        }
        followed(&mut document, 0, 7, 100);
        followed(&mut document, 1, 8, 120);
        followed(&mut document, 2, 9, 120);
        let mut freeze = line(&document);
        assert!(freeze.freeze(TimeCode(20), 30));
        let members = [last, second, SOUND, right, other];
        let edited = edit_linked(&document, &freeze, &members);
        assert_eq!(
            [right, last, second].map(|id| start(&edited, id.0)),
            [80, 105, 65]
        );
        assert_eq!([7, 8, 9].map(|id| start(&edited, id)), [130, 150, 150]);
        for (id, range) in [(right, 250..275), (last, 275..320), (second, 235..320)] {
            assert_eq!(shown(&edited, id), range.collect::<Vec<_>>());
        }
    }
}

#[test]
fn split_sound_closes_up_after_a_faster_stretch() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let mut faster = line(&document);
    assert!(faster.set_speed(TimeCode(10), 20_000));
    let edited = edit_linked(&document, &faster, &[right, SOUND]);
    assert_eq!(start(&edited, right.0), 25);
    assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 0..25));
    assert_eq!(shown(&edited, right), during(&edited, PICTURE, 25..50));
    assert_eq!(edited.duration, TimeCode(50));
}

#[test]
fn linked_sound_returns_to_real_time_across_different_frame_rates() {
    let document = film(fps(25, 1), fps(30, 1));
    let mut slow = line(&document);
    assert!(slow.set_speed(TimeCode::ZERO, 6_000));
    let edited = drawn(&document, &slow);
    let mut back = line(&edited);
    assert!(back.set_speed(TimeCode::ZERO, REAL_TIME));
    let restored = drawn(&edited, &back);
    let sound = restored.clip(SOUND).unwrap();
    assert!(sound.plays_in_real_time(), "{:?}", sound.time_remap);
    assert_eq!(shown(&restored, SOUND), shown(&document, PICTURE));
    assert_eq!(restored.tracks, document.tracks);
}

#[test]
fn changing_a_plain_speed_preserves_the_unplayed_end_of_the_range() {
    let mut document = cut(0..102, 0..102);
    for track in &mut document.tracks {
        track.clips[0].source_range = TimeCode(0)..TimeCode(102);
    }
    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode(0), 40_000));
    let edited = drawn(&document, &fast);
    assert_eq!(shown(&edited, PICTURE).len(), 26);
    let mut back = line(&edited);
    assert!(back.set_speed(TimeCode(0), REAL_TIME));
    let restored = drawn(&edited, &back);
    for id in [PICTURE, SOUND] {
        assert_eq!(
            restored.clip(id).unwrap().source_range,
            TimeCode(0)..TimeCode(102)
        );
    }
    assert_eq!(restored.tracks, document.tracks);
}

#[test]
fn a_sync_locked_gap_can_open_far_along_the_timeline() {
    let mut document = cut(0..100, 0..100);
    let start_at = 1_i64 << 62;
    for track in &mut document.tracks {
        track.clips[0].timeline_start = TimeCode(start_at);
    }
    followed(&mut document, 0, 3, start_at + 100);
    let mut freeze = line(&document);
    assert!(freeze.freeze(TimeCode(20), 30));
    let edited = drawn(&document, &freeze);
    assert_eq!(start(&edited, 3), start_at + 130);
}

#[test]
fn a_linked_reversal_fits_at_the_key_limit() {
    let count = i64::try_from(crate::TIME_REMAP_KEYS_MAX).unwrap();
    let points = (0..count)
        .map(|at| (at, 300_000 + at * 100, LINEAR))
        .collect::<Vec<_>>();
    let mut document = curved(&points, count);
    let mut audio = document.clip(PICTURE).unwrap().clone();
    audio.id = SOUND;
    document.tracks[1].clips[0] = audio;
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    let mut reverse = line(&document);
    reverse.reverse().unwrap();
    let edited = drawn(&document, &reverse);
    let mut expected = shown(&document, PICTURE);
    expected.reverse();
    for id in [PICTURE, SOUND] {
        assert_eq!(shown(&edited, id), expected);
        let remap = edited.clip(id).unwrap().time_remap.as_ref().unwrap();
        assert_eq!(remap.curve.keyframes.len(), crate::TIME_REMAP_KEYS_MAX);
    }
}

#[test]
fn freezing_the_clamped_last_picture_keeps_every_earlier_picture() {
    for (first, last) in [(0, 99), (1_098, 100)] {
        let mut document = curved(&[(0, first, LINEAR), (last, 100_999, LINEAR)], last + 1);
        document.media_pool[0].duration = TimeCode(100);
        document.tracks[0].clips[0].source_range.end = TimeCode(100);
        let mut audio = document.clip(PICTURE).unwrap().clone();
        audio.id = SOUND;
        document.tracks[1].clips[0] = audio;
        document.recompute_duration().unwrap();
        document.validate().unwrap();
        let mut expected = shown(&document, PICTURE);
        assert_eq!(expected.last(), Some(&99));
        expected.extend([99; 30]);
        let mut freeze = line(&document);
        assert!(freeze.freeze(TimeCode(last), 30));
        let edited = drawn(&document, &freeze);
        for id in [PICTURE, SOUND] {
            assert_eq!(shown(&edited, id), expected);
        }
    }
}

#[test]
fn split_sound_can_shorten_and_lengthen_on_either_side_of_a_cut() {
    for sync_lock in [true, false] {
        let mut document = cut(0..100, 0..120);
        document.tracks[1].sync_lock = sync_lock;
        let mut pieces = vec![SOUND];
        for at in [10, 45, 75, 90] {
            pieces.push(split_sound(&mut document, *pieces.last().unwrap(), at));
        }
        followed(&mut document, 0, 7, 100);
        followed(&mut document, 1, 8, 120);
        let mut speeds = line(&document);
        speeds.add_point(TimeCode(40)).unwrap();
        assert!(speeds.set_speed(TimeCode(10), 20_000));
        assert!(speeds.set_speed(TimeCode(30), 5_000));
        let edited = edit_linked(&document, &speeds, &pieces);
        let mut expected = shown(&edited, PICTURE);
        expected.extend(300..320);
        for (piece, range) in pieces.iter().zip([0..5, 5..30, 30..90, 90..120, 120..160]) {
            assert_eq!(start(&edited, piece.0), i64::try_from(range.start).unwrap());
            assert_eq!(shown(&edited, *piece), expected[range]);
        }
        assert_eq!([7, 8].map(|id| start(&edited, id)), [140, 160]);
    }
}

#[test]
fn a_cut_between_fast_frames_stays_on_the_picture() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode(10), 40_000));
    let edited = edit_linked(&document, &fast, &[right, SOUND]);
    assert_eq!(start(&edited, right.0), 13);
    assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 0..13));
    assert_eq!(shown(&edited, right), during(&edited, PICTURE, 13..25));
}

fn retime_split(document: &Document, right: ClipId, speed: i64) -> Document {
    let mut speeds = line(document);
    assert!(speeds.set_speed(TimeCode::ZERO, speed));
    edit_linked(document, &speeds, &[right, SOUND])
}

#[test]
fn split_sound_follows_the_whole_picture_after_two_fast_speeds() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let fast = retime_split(&document, right, 40_000);
    let edited = retime_split(&fast, right, 30_000);
    assert_eq!(start(&edited, right.0), 18);
    assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 0..18));
    assert_eq!(shown(&edited, right), during(&edited, PICTURE, 18..33));
}

#[test]
fn split_sound_plays_again_when_both_pieces_return_to_real_time() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let fast = retime_split(&document, right, 40_000);
    let slower = retime_split(&fast, right, 30_000);
    for (edited, at) in [(fast, 52), (slower, 54)] {
        let back = retime_split(&edited, right, REAL_TIME);
        assert_eq!(start(&back, right.0), at);
        for (id, frames) in [(SOUND, 0..at), (right, at..100)] {
            assert!(back.clip(id).unwrap().plays_in_real_time(), "{id}");
            assert_eq!(shown(&back, id), during(&back, PICTURE, frames));
        }
    }
}

#[test]
fn split_sound_with_an_existing_curve_keeps_its_source_offset() {
    for (offset, timeline) in [(0, fps(30, 1)), (17, fps(30, 1)), (0, fps(30_000, 1_001))] {
        let mut document = cut(0..100, 0..100);
        document.tracks[0].clips[0].source_range = TimeCode(0)..TimeCode(100);
        document.tracks[1].clips[0].source_range = TimeCode(offset)..TimeCode(offset + 100);
        let identity = SpeedLine::of(&document, document.clip(SOUND).unwrap())
            .unwrap()
            .remap();
        document.fps = timeline;
        Operation::SetClipTimeRemap {
            clip: SOUND,
            remap: identity,
        }
        .apply(&mut document)
        .unwrap();
        let right = split_sound(&mut document, SOUND, 51);
        if timeline != document.media_pool[0].fps {
            let piece = document.clip(right).unwrap();
            assert_eq!(piece.source_range.start, TimeCode(51));
            assert_eq!(
                document.clip_duration_at_speed(piece, 200).unwrap(),
                TimeCode(25)
            );
        }
        let edited = retime_split(&document, right, 20_000);
        assert_eq!(start(&edited, right.0), 26);
        for (id, frames) in [(SOUND, 0..26), (right, 26..50)] {
            let expected = during(&edited, PICTURE, frames)
                .into_iter()
                .map(|frame| frame + offset)
                .collect::<Vec<_>>();
            assert_eq!(shown(&edited, id), expected);
        }
        assert_eq!(edited.duration, TimeCode(50));
    }
}

#[test]
fn split_sound_keeps_a_half_frame_offset_even_when_the_length_matches() {
    let mut document = cut(0..100, 0..100);
    let mut remap = line(&document).remap();
    for key in &mut remap.curve.keyframes {
        key.value += MILLI_FRAMES / 2;
    }
    Operation::SetClipTimeRemap { clip: SOUND, remap }
        .apply(&mut document)
        .unwrap();
    let right = split_sound(&mut document, SOUND, 50);
    let edited = retime_split(&document, right, 15_000);
    assert_eq!(start(&edited, right.0), 34);
    for (id, frames) in [(SOUND, 0..34), (right, 34..67)] {
        let expected = frames.map(|at| 200 + (3 * at + 1) / 2).collect::<Vec<_>>();
        assert_eq!(shown(&edited, id), expected);
    }
}

#[test]
fn split_sound_cannot_lose_its_last_piece_to_a_speed_change() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 99);
    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode::ZERO, 40_000));
    assert_eq!(
        fast.operations(&document, PICTURE, &[SOUND, right]),
        Err(OpError::ZeroProjectDuration(right))
    );
}

#[test]
fn split_sound_cannot_lose_an_interior_piece_to_a_speed_change() {
    let mut document = cut(0..100, 0..100);
    let middle = split_sound(&mut document, SOUND, 49);
    let right = split_sound(&mut document, middle, 50);
    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode::ZERO, 40_000));
    assert_eq!(
        fast.operations(&document, PICTURE, &[right, middle, SOUND]),
        Err(OpError::ZeroProjectDuration(middle))
    );
}

#[test]
fn a_late_start_without_a_cut_stays_in_step() {
    let document = cut(0..100, 50..100);
    let mut slow = line(&document);
    assert!(slow.set_speed(TimeCode(10), 5_000));
    let edited = drawn(&document, &slow);
    assert_eq!(start(&edited, SOUND.0), 50);
    assert_eq!(shown(&edited, SOUND), during(&edited, PICTURE, 50..200));

    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode(10), 20_000));
    assert_eq!(
        fast.operations(&document, PICTURE, &[SOUND]),
        Err(OpError::ZeroProjectDuration(SOUND))
    );
}

#[test]
fn a_split_across_tracks_keeps_the_shared_cut() {
    let mut document = cut(0..100, 0..100);
    let right = split_sound(&mut document, SOUND, 50);
    let mut track = document.tracks[1].clone();
    track.clips.clear();
    track.id = TrackId(3);
    track.sync_lock = false;
    document.tracks.push(track);
    Operation::MoveClip {
        clip: right,
        to_track: TrackId(3),
        to: TimeCode(50),
    }
    .apply(&mut document)
    .unwrap();
    followed(&mut document, 2, 4, 100);
    let mut freeze = line(&document);
    assert!(freeze.freeze(TimeCode(20), 30));
    let edited = edit_linked(&document, &freeze, &[SOUND, right]);
    assert_eq!(start(&edited, right.0), 80);
    assert_eq!(shown(&edited, right), during(&edited, PICTURE, 80..130));
    assert_eq!(start(&edited, 4), 130);

    let mut before = document.clip(ClipId(4)).unwrap().clone();
    before.id = ClipId(5);
    before.timeline_start = TimeCode(20);
    document.tracks[2].clips.insert(0, before);
    document.validate().unwrap();
    let mut fast = line(&document);
    assert!(fast.set_speed(TimeCode(10), 20_000));
    let edited = edit_linked(&document, &fast, &[right, SOUND]);
    assert_eq!(start(&edited, right.0), 40);
    assert_eq!(shown(&edited, right), during(&edited, PICTURE, 40..50));
    assert_eq!(edited.clip(ClipId(5)), document.clip(ClipId(5)));
}

fn clamped_cut(extra: i64, last: i64, sound_end: i64) -> (Document, ClipId) {
    let mut keys = (-extra..0)
        .map(|at| (at, at.rem_euclid(2) * 10_000, LINEAR))
        .collect::<Vec<_>>();
    keys.extend([(0, 0, LINEAR), (99, last, LINEAR)]);
    let mut doc = curved(&keys, 100);
    doc.media_pool[0].duration = TimeCode(100);
    if sound_end > 100 {
        let mut audio = doc.media_pool[0].clone();
        audio.id = AssetId(2);
        audio.duration = TimeCode(sound_end);
        doc.tracks[1].clips[0].asset = audio.id;
        doc.media_pool.push(audio);
    }
    for (track, end) in doc.tracks.iter_mut().zip([100, sound_end]) {
        track.clips[0].timeline_start = TimeCode::ZERO;
        track.clips[0].source_range = TimeCode::ZERO..TimeCode(end);
    }
    doc.recompute_duration().unwrap();
    doc.validate().unwrap();
    let right = split_sound(&mut doc, SOUND, 99);
    let mut freeze = line(&doc);
    assert!(freeze.freeze(TimeCode::ZERO, 30));
    (edit_linked(&doc, &freeze, &[SOUND, right]), right)
}

#[test]
fn the_clamped_cut_does_not_need_an_extra_held_endpoint() {
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    let (doc, right) = clamped_cut(count - 3, 100_500, 100);
    assert_eq!(start(&doc, right.0), 129);
    assert_eq!(shown(&doc, right), [99]);
    assert_eq!(
        doc.clip(PICTURE)
            .unwrap()
            .time_remap
            .as_ref()
            .unwrap()
            .curve
            .keyframes
            .len(),
        TIME_REMAP_KEYS_MAX
    );
}

#[test]
fn the_clamped_cut_keeps_the_picture_just_before_it() {
    let (doc, right) = clamped_cut(0, 100_500, 100);
    let tail = doc.clip(right).unwrap().time_remap.as_ref().unwrap();
    // The earlier sample is 100500 * 98 / 99, relative to 99999 at
    // the cut. The sound starts at 99000.
    let previous = 100_500 * 98 / 99 - 99_999 + 99_000;
    assert_eq!(tail.position(TimeCode(-1)), previous);
    assert_eq!(shown(&doc, right), [99]);
}

#[test]
fn the_clamped_cut_leaves_room_for_the_sound_after_the_picture() {
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    // The freeze and cut use three points. The sound after the cut needs two.
    let (doc, right) = clamped_cut(count - 5, 100_089, 120);
    assert_eq!(start(&doc, right.0), 129);
    assert_eq!(shown(&doc, SOUND), during(&doc, PICTURE, 0..129));
    assert_eq!(shown(&doc, right), (99..120).collect::<Vec<_>>());
}

#[test]
fn the_clamped_cut_keeps_the_incoming_curve_when_the_sound_tail_just_fits() {
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    let (doc, right) = clamped_cut(count - 6, 100_089, 120);
    let tail = doc.clip(right).unwrap().time_remap.as_ref().unwrap();
    assert_eq!(shown(&doc, right), (99..120).collect::<Vec<_>>());
    for at in 0..99 {
        let expected = 100_089 * at / 99 - 99_999 + 99_000;
        assert_eq!(tail.position(TimeCode(at - 99)), expected);
    }
}
