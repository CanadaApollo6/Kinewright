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

/// Every mix of locks, starts, ends and edits leaves a timeline that plays.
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
            document = drawn(&document, &line);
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
