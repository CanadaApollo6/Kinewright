use super::*;
use crate::{
    AssetId, ClipContent, ClipId, ColorDescription, LinkId, MediaAsset, MediaKind,
    MediaSourceFingerprint, Operation, Track, TrackId, TrackKind,
};

const PICTURE: ClipId = ClipId(1);
const SOUND: ClipId = ClipId(2);

/// A fixed-seed generator, so a failure repeats.
struct Random(u64);
impl Random {
    /// A number from `low` up to but not including `high`.
    fn range(&mut self, low: i64, high: i64) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        low + i64::try_from(self.0 % u64::try_from(high - low).unwrap()).unwrap()
    }
}

fn fps(numerator: u32, denominator: u32) -> Rational {
    Rational::new(numerator, denominator).unwrap()
}

/// A recording of 1,000 frames cut to 300..600, with its sound linked to it.
fn film(source: Rational, timeline: Rational) -> Document {
    let clip = |id: ClipId| {
        let content = ClipContent::Media;
        let source = TimeCode(300)..TimeCode(600);
        let mut clip = Clip::showing(id, content, source, TimeCode(100));
        clip.asset = AssetId(1);
        clip.link = Some(LinkId(1));
        clip
    };
    let track = |id, kind, clip| Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips: vec![clip],
    };
    let mut document = Document {
        fps: timeline,
        media_pool: vec![MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "/media/1.mov".into(),
            name: "recording".into(),
            duration: TimeCode(1_000),
            fps: source,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: MediaSourceFingerprint::unknown(),
            color_description: ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }],
        tracks: vec![
            track(1, TrackKind::Video, clip(PICTURE)),
            track(2, TrackKind::Audio, clip(SOUND)),
        ],
        ..Document::default()
    };
    document.recompute_duration().unwrap();
    document
}

fn plain() -> Document {
    film(Rational::default(), Rational::default())
}

fn line(document: &Document) -> SpeedLine {
    SpeedLine::of(document, document.clip(PICTURE).unwrap()).unwrap()
}

/// Apply a line to the picture and its sound.
fn drawn(document: &Document, line: &SpeedLine) -> Document {
    let mut edited = document.clone();
    for edit in line.operations(document, PICTURE, &[SOUND]).unwrap() {
        edit.apply(&mut edited)
            .unwrap_or_else(|error| panic!("{error} from {edit:?}"));
    }
    edited.validate().unwrap();
    edited
}

/// The source frame a clip shows at each of its own.
fn shown(document: &Document, id: ClipId) -> Vec<i64> {
    let clip = document.clip(id).unwrap();
    let source_fps = document.asset(clip.asset).unwrap().fps;
    let map = crate::clip_time_map(source_fps, clip).unwrap();
    (0..document.clip_duration(clip).unwrap().0)
        .map(|at| {
            map.moment(&clip.source_range, TimeCode(at), document.fps)
                .unwrap()
                .frame
                .0
        })
        .collect()
}

fn points(line: &SpeedLine) -> Vec<(i64, i64, i64)> {
    line.points()
        .map(|point| (point.at.0, point.before, point.after))
        .collect()
}

#[test]
fn a_line_drawn_over_a_constant_speed_shows_the_same_frames() {
    let rates = [(30, 1), (24, 1), (24_000, 1_001), (60, 1), (30_000, 1_001)];
    for (source, timeline) in rates.iter().flat_map(|a| rates.iter().map(move |b| (a, b))) {
        for speed_percent in [10, 33, 50, 100, 170, 400, 1_000] {
            let mut document = film(fps(source.0, source.1), fps(timeline.0, timeline.1));
            for clip in [PICTURE, SOUND] {
                let edit = Operation::SetClipSpeed {
                    clip,
                    speed_percent,
                };
                edit.apply(&mut document).unwrap();
            }
            let line = line(&document);
            assert_eq!(points(&line), []);
            assert_eq!(line.constant(), Some(speed_percent));
            let before = shown(&document, PICTURE);
            let remap = line.remap();
            let after = (0..remap.duration.0)
                .map(|at| {
                    let end = document.clip(PICTURE).unwrap().source_range.end.0;
                    (remap.position(TimeCode(at)) / MILLI_FRAMES).min(end - 1)
                })
                .collect::<Vec<_>>();
            assert_eq!(after.len(), before.len());
            // A place that is not a whole thousandth is a hair late.
            let off = (after.iter().zip(&before)).filter(|(a, b)| a != b).count();
            let label = format!("{speed_percent}% {source:?} on {timeline:?}");
            assert!(off * 200 <= before.len(), "{label}: {off} frames differ");
            if source == timeline {
                assert_eq!(after, before, "{label}");
            }
        }
    }
}

#[test]
fn slowing_a_part_shows_all_of_it_for_longer_and_changes_nothing_else() {
    let document = plain();
    let before = shown(&document, PICTURE);
    let mut line = line(&document);
    assert_eq!(line.add_point(TimeCode(100)), Some(1));
    assert_eq!(line.add_point(TimeCode(160)), Some(2));
    assert_eq!(line.constant(), None, "a point stays until it is removed");
    assert_eq!(shown(&drawn(&document, &line), PICTURE), before);

    assert!(line.set_speed(TimeCode(130), 2_500));
    let edited = drawn(&document, &line);
    let after = shown(&edited, PICTURE);
    assert_eq!(after.len(), 100 + 240 + 140);
    assert_eq!(after[..100], before[..100]);
    assert_eq!(after[340..], before[160..]);
    let slow = (0..240).map(|at| 400 + at / 4).collect::<Vec<_>>();
    assert_eq!(after[100..340], slow);
    assert_eq!(shown(&edited, SOUND), after, "the sound stays in step");

    // Reading it back gives the numbers that were set.
    let read = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
    assert_eq!(points(&read), [(100, 10_000, 2_500), (340, 2_500, 10_000)]);
    // Taking the points away brings the clip back, sound and all.
    let mut read = read;
    assert!(read.remove_point(2) && read.remove_point(1));
    assert_eq!(read.constant(), Some(100));
    let restored = drawn(&edited, &read);
    assert_eq!(restored.tracks, document.tracks);
}

#[test]
fn a_jump_pulled_apart_is_an_even_ramp() {
    let document = plain();
    let mut line = line(&document);
    line.add_point(TimeCode(100));
    line.add_point(TimeCode(160));
    line.set_speed(TimeCode(130), 2_000);
    // 60 frames at a fifth of the speed last 300.
    assert_eq!(points(&line)[1].0, 400);
    assert!(line.move_point(1, PointSide::Before, -20, 10_000));
    assert!(line.move_point(3, PointSide::After, 20, 10_000));
    let edited = drawn(&document, &line);
    let read = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
    assert_eq!(points(&read), points(&line));
    let speeds = points(&read);
    assert_eq!(speeds.len(), 4);
    assert_eq!(speeds[0], (80, 10_000, 10_000));
    assert_eq!((speeds[1].0, speeds[1].1), (100, 2_000));
    // Halfway down the ramp it plays at the speed halfway between.
    assert_eq!(read.speed_at(TimeCode(90)), 6_000);
    // The ramp covers 20 frames at an average of 60%, so it covers 12.
    let remap = &edited.clip(PICTURE).unwrap().time_remap;
    let place = |at| remap.as_ref().unwrap().position(TimeCode(at));
    assert_eq!(place(80), 380_000);
    assert_eq!(place(100), 392_000);
    // Even slowing: 20 frames in, t frames cover t - 0.02 t².
    for t in 0..=20 {
        let exact = 380_000 + 1_000 * t - 20 * t * t;
        assert!(
            (place(80 + t) - exact).abs() <= 40,
            "{t}: {}",
            place(80 + t)
        );
    }
    assert_eq!(shown(&edited, PICTURE).last(), Some(&599));
}

#[test]
fn a_freeze_holds_the_picture_and_plays_on_from_it() {
    let document = plain();
    let before = shown(&document, PICTURE);
    let mut line = line(&document);
    assert!(line.freeze(TimeCode(120), 30));
    assert_eq!(points(&line), [(120, 10_000, 0), (150, 0, 10_000)]);
    let edited = drawn(&document, &line);
    let mut expected = before[..120].to_vec();
    expected.extend([420; 30]);
    expected.extend(&before[120..]);
    assert_eq!(shown(&edited, PICTURE), expected);
    assert!(!line.freeze(TimeCode(-1), 30) && !line.freeze(TimeCode(330), 30));
    // Made longer by its end, then taken out.
    assert!(line.move_point(2, PointSide::Before, 15, 0));
    assert_eq!(line.duration(), TimeCode(345));
    assert!(line.remove_point(1) && line.remove_point(1));
    assert_eq!(drawn(&edited, &line).tracks, document.tracks);
}

#[test]
fn reversing_plays_the_same_frames_backwards_and_twice_restores_the_clip() {
    let document = plain();
    let mut line = line(&document);
    line.reverse().unwrap();
    let edited = drawn(&document, &line);
    let mut backwards = shown(&document, PICTURE);
    backwards.reverse();
    assert_eq!(shown(&edited, PICTURE), backwards);
    assert_eq!(shown(&edited, SOUND), backwards);
    let mut again = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
    assert_eq!(again.speed_at(TimeCode(10)), -10_000);
    again.reverse().unwrap();
    assert_eq!(drawn(&edited, &again).tracks, document.tracks);
}

#[test]
fn a_part_turned_round_keeps_its_length_and_plays_on() {
    let document = plain();
    let mut line = line(&document);
    line.add_point(TimeCode(100));
    line.add_point(TimeCode(130));
    assert!(line.set_speed(TimeCode(110), -10_000));
    let after = shown(&drawn(&document, &line), PICTURE);
    assert_eq!(after[99..104], [399, 400, 399, 398, 397]);
    assert_eq!(after[129..133], [371, 370, 371, 372]);
    assert_eq!((after.len(), after.last()), (300, Some(&539)));
    // Through a standstill: a point where it turns.
    assert!(line.move_point(1, PointSide::Before, -20, 10_000));
    let turned = points(&line);
    assert_eq!(turned[1], (90, 0, 0), "{turned:?}");
}

/// A curve that went back past where it is now leaves a wider range behind.
#[test]
fn a_line_that_is_level_again_opens_on_the_picture_it_did() {
    let document = plain();
    let mut line = line(&document);
    line.add_point(TimeCode(100));
    line.set_speed(TimeCode(200), -15_000);
    let edited = drawn(&document, &line);
    assert_eq!(shown(&edited, PICTURE).last(), Some(&101));
    let mut read = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
    assert!(read.remove_point(1));
    let level = drawn(&edited, &read);
    for clip in [PICTURE, SOUND] {
        assert!(level.clip(clip).unwrap().plays_in_real_time());
        assert_eq!(shown(&level, clip), shown(&document, clip));
    }
}

/// Mixing frames reaches one past the last, which one speed does not play.
#[test]
fn a_blended_clip_gets_its_own_length_back() {
    let document = plain();
    let mut line = line(&document);
    line.set_sampling(FrameSampling::Blend);
    line.add_point(TimeCode(100));
    line.set_speed(TimeCode(200), 3_300);
    let edited = drawn(&document, &line);
    let clip = edited.clip(PICTURE).unwrap();
    assert_eq!(clip.source_range, TimeCode(300)..TimeCode(601));
    let mut read = SpeedLine::of(&edited, clip).unwrap();
    assert!(read.remove_point(1));
    assert_eq!(drawn(&edited, &read).tracks, document.tracks);
    // The inspector's way back.
    let mut reset = edited.clone();
    for clip in [PICTURE, SOUND] {
        let edit = Operation::SetClipSpeed {
            clip,
            speed_percent: 100,
        };
        edit.apply(&mut reset).unwrap();
    }
    assert_eq!(reset.tracks, document.tracks);
}

#[test]
fn a_ramp_is_centred_on_its_moment() {
    let document = plain();
    let mut line = line(&document);
    assert_eq!(line.ramp(TimeCode(150), 2_500, [12, 40, 20]), Ok(2));
    let edited = drawn(&document, &line);
    let speeds = points(&line);
    assert_eq!(speeds.len(), 4);
    assert_eq!((speeds[0].1, speeds[0].2), (10_000, 10_000));
    assert_eq!((speeds[1].1, speeds[2].2), (2_500, 2_500));
    let lasts = |a: usize| speeds[a + 1].0 - speeds[a].0;
    assert_eq!([lasts(0), lasts(1), lasts(2)], [12, 40, 20]);
    let after = shown(&edited, PICTURE);
    let middle = usize::try_from(speeds[1].0 + 20).unwrap();
    assert_eq!(after[middle], 450, "the picture that was at frame 150");
    assert_eq!((after[0], after.last()), (300, Some(&599)));

    let mut fresh = SpeedLine::of(&document, document.clip(PICTURE).unwrap()).unwrap();
    let same = fresh.clone();
    assert_eq!(
        fresh.ramp(TimeCode(5), 2_500, [12, 40, 20]),
        Err(RampRefusal::TooEarly(9))
    );
    assert_eq!(
        fresh.ramp(TimeCode(299), 2_500, [0, 40, 0]),
        Err(RampRefusal::TooLate(5))
    );
    assert_eq!(
        fresh.ramp(TimeCode(300), 2_500, [0, 40, 0]),
        Err(RampRefusal::OutsideClip)
    );
    assert_eq!(fresh, same, "a refusal changes nothing");
    assert_eq!(
        line.ramp(TimeCode(speeds[1].0 - 5), 2_500, [0, 4, 0]),
        Err(RampRefusal::AlreadyChanging)
    );
}

#[test]
fn a_clip_that_grows_into_the_next_opens_a_gap() {
    let mut document = plain();
    let mut next = document.clip(PICTURE).unwrap().clone();
    next.id = ClipId(3);
    next.link = None;
    next.timeline_start = TimeCode(410);
    document.tracks[0].clips.push(next);
    document.recompute_duration().unwrap();
    let mut line = line(&document);
    line.freeze(TimeCode(50), 30);
    let edited = drawn(&document, &line);
    assert_eq!(edited.clip(ClipId(3)).unwrap().timeline_start.0, 440);
    let mut line = SpeedLine::of(&document, document.clip(PICTURE).unwrap()).unwrap();
    line.freeze(TimeCode(50), 10);
    let edited = drawn(&document, &line);
    assert_eq!(edited.clip(ClipId(3)).unwrap().timeline_start.0, 410);
}

/// A curve of any kind stored on the picture.
fn curved(points: &[(i64, i64, KeyframeInterpolation)], duration: i64) -> Document {
    let mut document = plain();
    let keyframes = points
        .iter()
        .map(|&(at, value, interpolation)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation,
            tangent_in: 0,
            tangent_out: 0,
        })
        .collect();
    let edit = Operation::SetClipTimeRemap {
        clip: PICTURE,
        remap: TimeRemap {
            fractions: None,
            curve: AutomationCurve {
                keyframes,
                motion: None,
            },
            duration: TimeCode(duration),
            sampling: FrameSampling::Nearest,
        },
    };
    edit.apply(&mut document).unwrap();
    document
}

const EASED: KeyframeInterpolation = KeyframeInterpolation::EaseInOut;
const HOLD: KeyframeInterpolation = KeyframeInterpolation::Hold;
const LINEAR: KeyframeInterpolation = KeyframeInterpolation::Linear;

#[test]
fn the_line_goes_on_where_the_curve_holds_a_frame() {
    let document = curved(&[(10, 0, LINEAR), (20, 10_000, LINEAR)], 30);
    let read = line(&document);
    assert_eq!(points(&read), [(10, 0, 10_000), (20, 10_000, 0)]);
    let speeds = [0, 9, 10, 19, 20, 29].map(|at| read.speed_at(TimeCode(at)));
    assert_eq!(speeds, [0, 0, 10_000, 10_000, 0, 0]);
    assert_eq!(read.speed_range(), (0, 10_000));

    // A frozen part takes a point, another speed and a longer freeze.
    let mut edited = read.clone();
    assert!(edited.freeze(TimeCode(5), 7));
    let after = shown(&drawn(&document, &edited), PICTURE);
    assert_eq!(after.len(), 37);
    assert_eq!(after[..17], [0; 17]);
    assert_eq!(after[17..28], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let mut edited = read.clone();
    assert!(edited.add_point(TimeCode(25)).is_some());
    assert!(edited.set_speed(TimeCode(27), 20_000));
    let after = shown(&drawn(&document, &edited), PICTURE);
    assert_eq!(after[20..], [10, 10, 10, 10, 10, 10, 12, 14, 16, 18]);

    // Both of its points can go, and take the freeze with them.
    let mut edited = read;
    let dots = |line: &SpeedLine| line.points().map(|point| point.index).collect::<Vec<_>>();
    assert!(edited.remove_point(dots(&edited)[1]) && edited.remove_point(dots(&edited)[0]));
    assert!(dots(&edited).is_empty());
    assert_eq!(edited.speed_range(), (10_000, 10_000));
    assert_eq!(shown(&drawn(&document, &edited), PICTURE)[0], 0);
}

#[test]
fn a_curve_with_one_point_is_a_line_at_a_standstill() {
    let document = curved(&[(0, 50_000, LINEAR)], 30);
    let read = line(&document);
    assert_eq!(read.speed_range(), (0, 0));
    let mut edited = read.clone();
    assert!(edited.freeze(TimeCode(5), 10));
    assert_eq!(shown(&drawn(&document, &edited), PICTURE), [50; 40]);
    let mut edited = read;
    assert!(edited.set_speed(TimeCode(20), 10_000));
    let after = shown(&drawn(&document, &edited), PICTURE);
    assert_eq!(after, (50..80).collect::<Vec<_>>());
}

#[test]
fn a_held_frame_reads_as_a_standstill() {
    let document = curved(&[(0, 0, HOLD), (30, 30_000, LINEAR)], 30);
    let read = line(&document);
    assert_eq!(read.speed_at(TimeCode(29)), 0);
    assert_eq!(read.speed_range(), (0, 0));
    assert!(read.is_level_at(TimeCode(29)));
}

/// The slowest and fastest frame of any curve, found by looking at them all.
#[test]
fn the_slowest_and_fastest_speeds_are_the_ones_the_clip_plays() {
    let read = line(&curved(&[(0, 0, EASED), (60, 60_000, LINEAR)], 60));
    let (slowest, fastest) = read.speed_range();
    assert_eq!((slowest / 100, fastest), (4, 14_994), "a peak of 150%");
    assert!(!read.is_level_at(TimeCode(30)));
    let read = line(&curved(&[(0, 60_000, EASED), (60, 0, LINEAR)], 60));
    assert_eq!(read.speed_range().0, -14_994, "and the same backwards");

    let mut random = Random(97);
    for _ in 0..2_000 {
        let mut byte = || match random.range(0, 5) {
            0 => 0,
            1 => 255,
            _ => u8::try_from(random.range(0, 256)).unwrap(),
        };
        let shape = KeyframeInterpolation::Bezier {
            x1: byte(),
            y1: byte(),
            x2: byte(),
            y2: byte(),
        };
        let shape = [shape, EASED, LINEAR][usize::from(byte() % 3)];
        let at = random.range(-80, 20);
        let last = at + random.range(1, 400);
        let duration = random.range(1, 300);
        let ends = [(at, 100_000, shape), (last, 700_000, LINEAR)];
        let read = line(&curved(&ends, duration));
        let speeds = (0..duration).map(|at| read.speed_at(TimeCode(at)));
        let all = speeds.fold((i64::MAX, i64::MIN), |(low, high), speed| {
            (low.min(speed), high.max(speed))
        });
        if read.points().next().is_none() {
            assert_eq!(read.speed_range(), all, "{shape:?} {at}..{last} {duration}");
        }
        // Each of those is what the frame really moves by.
        let remap = read.remap();
        for frame in 0..duration - 1 {
            let moved = remap.position(TimeCode(frame + 1)) - remap.position(TimeCode(frame));
            let speed = read.speed_at(TimeCode(frame));
            // Places are picked in steps, which show most where it is steep.
            let off = (moved * 10 - speed).abs();
            assert!(
                off <= 60 + speed.abs() / 100,
                "{off} at {frame}: {shape:?} {at}..{last}"
            );
        }
    }
}

#[test]
fn looking_at_a_line_never_changes_the_curve() {
    let mut random = Random(131);
    for _ in 0..3_000 {
        let shapes = [HOLD, LINEAR, EASED, KeyframeInterpolation::EaseIn];
        let mut at = random.range(-50, 30);
        let points = (0..random.range(1, 6))
            .map(|_| {
                let shape = match random.range(0, 6) {
                    index @ 0..4 => shapes[usize::try_from(index).unwrap()],
                    _ => KeyframeInterpolation::Bezier {
                        x1: u8::try_from(random.range(0, 256)).unwrap(),
                        y1: u8::try_from(random.range(0, 256)).unwrap(),
                        x2: u8::try_from(random.range(0, 256)).unwrap(),
                        y2: u8::try_from(random.range(0, 256)).unwrap(),
                    },
                };
                let point = (at, random.range(0, 900) * 1_000, shape);
                at += random.range(1, 60);
                point
            })
            .collect::<Vec<_>>();
        let document = curved(&points, random.range(1, 200));
        let clip = document.clip(PICTURE).unwrap();
        let mut read = line(&document);
        assert_eq!(Some(&read.remap()), clip.time_remap.as_deref());
        let edits = read.operations(&document, PICTURE, &[SOUND]).unwrap();
        assert_eq!(edits, []);
        // Every frame can be used, wherever the curve's points are.
        let before = shown(&document, PICTURE);
        for at in 0..read.duration().0 {
            assert!(read.stretch_at(at).is_some(), "{at} in {points:?}");
        }
        // Turned round, whatever the curve, it is the same frames backwards.
        read.reverse().unwrap();
        let mut after = document.clone();
        for edit in read.operations(&document, PICTURE, &[]).unwrap() {
            edit.apply(&mut after).unwrap();
        }
        let mut turned = shown(&after, PICTURE);
        turned.reverse();
        assert_eq!(turned, before, "{points:?}");
    }
}

/// The clip of the review: played backwards to the first frame of its source.
#[test]
fn a_ramp_never_loses_the_end_of_a_clip() {
    let mut random = Random(211);
    let mut fitted = 0;
    for round in 0..6_000 {
        let mut document = plain();
        let length = random.range(30, 200);
        // The source's own ends, or a part of it.
        let from = [0, 1_000 - length, random.range(0, 1_000 - length)]
            [usize::try_from(random.range(0, 3)).unwrap()];
        for track in &mut document.tracks {
            track.clips[0].source_range = TimeCode(from)..TimeCode(from + length);
        }
        document.recompute_duration().unwrap();
        let mut read = line(&document);
        let speed = [50, 100, 100, 200][usize::try_from(random.range(0, 4)).unwrap()];
        read.set_speed(TimeCode(0), speed * 100);
        if random.range(0, 3) > 0 {
            read.reverse().unwrap();
        }
        document = drawn(&document, &read);
        let before = shown(&document, PICTURE);
        let read = line(&document);
        let moment = random.range(0, read.duration().0);
        let slow = [500, 2_500, 25_000, 95_000][usize::try_from(random.range(0, 4)).unwrap()];
        let lengths = [
            random.range(0, 12),
            random.range(1, 12),
            random.range(0, 12),
        ];
        let label = format!("{round}: {moment} {slow} {lengths:?} on {read:?}");
        let mut ramped = read.clone();
        match ramped.ramp(TimeCode(moment), slow, lengths) {
            Ok(_) => {
                fitted += 1;
                let after = shown(&drawn(&document, &ramped), PICTURE);
                assert_eq!(after[0], before[0], "{label}");
                let (was, now) = (before[before.len() - 1], after[after.len() - 1]);
                let step = (speed + 99) / 100;
                assert!((was - now).abs() <= step, "{was} {now}: {label}");
            }
            Err(RampRefusal::TooEarly(missing) | RampRefusal::TooLate(missing)) => {
                assert!(missing > 0, "{label}");
                assert_eq!(ramped, read, "a refusal changes nothing");
            }
            Err(other) => panic!("{other:?}: {label}"),
        }
    }
    assert!(fitted > 1_000, "{fitted}");

    let mut document = plain();
    for track in &mut document.tracks {
        track.clips[0].source_range = TimeCode(0)..TimeCode(60);
    }
    document.recompute_duration().unwrap();
    let mut read = line(&document);
    read.reverse().unwrap();
    let edited = drawn(&document, &read);
    let read = line(&edited);
    let ramp = |moment, slow, hold| {
        read.clone()
            .ramp(TimeCode(moment), slow, [0, hold, 0])
            .err()
    };
    assert_eq!(ramp(54, 25_000, 3), Some(RampRefusal::TooLate(1)));
    assert_eq!(ramp(53, 25_000, 3), None);
}

/// Rates, places and lengths as far out as a project file may hold them.
#[test]
fn no_curve_a_file_may_hold_overflows_the_line() {
    let rates = [
        fps(1, 1_000_000),
        fps(1_000_000, 1),
        fps(u32::MAX, 1),
        fps(1, u32::MAX),
        fps(30, 1),
    ];
    let far = crate::TIME_REMAP_POSITION_MAX;
    let late = TIME_REMAP_FRAMES_MAX;
    let bezier = |x1, y1, x2, y2| KeyframeInterpolation::Bezier { x1, y1, x2, y2 };
    let shapes = [
        HOLD,
        LINEAR,
        KeyframeInterpolation::EaseIn,
        KeyframeInterpolation::EaseOut,
        EASED,
        bezier(85, 255, 170, 0),
        bezier(0, 255, 0, 255),
        bezier(255, 0, 255, 0),
    ];
    let mut played = 0;
    for (source, timeline) in rates.iter().flat_map(|a| rates.iter().map(move |b| (a, b))) {
        for shape in shapes {
            for (points, duration) in [
                ([(0, 0, shape), (1, far, LINEAR)], 1),
                ([(-1, -far, shape), (0, 0, shape)], 1),
                ([(-1, far, shape), (0, 0, shape)], 5),
                ([(-late, 0, shape), (late, far, shape)], late),
                ([(-late, far, shape), (late, 0, shape)], late),
                ([(late - 1, 0, shape), (late, far, shape)], late),
                ([(late - 1, far, shape), (late, 0, shape)], 9),
            ] {
                let mut document = plain();
                document.fps = *timeline;
                document.media_pool[0].fps = *source;
                let end = TimeCode(far / MILLI_FRAMES + 1);
                document.media_pool[0].duration = end;
                let keyframes = points.map(|(at, value, interpolation)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation,
                    tangent_in: 0,
                    tangent_out: 0,
                });
                let remap = TimeRemap {
                    fractions: None,
                    curve: AutomationCurve {
                        keyframes: keyframes.into(),
                        motion: None,
                    },
                    duration: TimeCode(duration),
                    sampling: FrameSampling::Nearest,
                };
                let Ok(range) = remap.source_range(Some(end)) else {
                    continue;
                };
                for track in &mut document.tracks {
                    let clip = &mut track.clips[0];
                    clip.timeline_start = TimeCode::ZERO;
                    clip.source_range = range.clone();
                    clip.time_remap = Some(Box::new(remap.clone()));
                }
                if document.recompute_duration().is_err() || document.validate().is_err() {
                    continue;
                }
                played += 1;
                use_everything(&document);
            }
        }
    }
    assert!(played > 500, "{played}");
}

/// Every reading and every edit of a clip's line, whatever they answer.
fn use_everything(document: &Document) {
    let read = line(document);
    let last = read.duration().0 - 1;
    let _ = read.speed_range();
    let _ = read.remap();
    for at in [0, 1, last / 2, last].map(TimeCode) {
        let _ = (read.speed_at(at), read.is_level_at(at), read.frame_at(at));
        for speed in [0, SPEED_POINT_MAX, -SPEED_POINT_MAX] {
            let mut edited = read.clone();
            let _ = edited.set_speed(at, speed);
            let _ = edited.operations(document, PICTURE, &[SOUND]);
        }
        let mut edited = read.clone();
        let _ = edited.freeze(at, 30);
        let _ = edited.operations(document, PICTURE, &[SOUND]);
        let mut edited = read.clone();
        let _ = edited.ramp(at, 2_500, [12, 40, 20]);
        let mut edited = read.clone();
        let _ = edited.add_point(at);
        let _ = edited.operations(document, PICTURE, &[SOUND]);
        for point in read.points() {
            for side in [PointSide::Both, PointSide::Before, PointSide::After] {
                let mut edited = read.clone();
                let _ = edited.move_point(point.index, side, i64::from(i32::MAX), 100_000);
                let _ = edited.operations(document, PICTURE, &[SOUND]);
                let mut edited = read.clone();
                let _ = edited.move_point(point.index, side, -7, -100_000);
                let _ = edited.remap();
            }
            let mut edited = read.clone();
            let _ = edited.remove_point(point.index);
            let _ = edited.operations(document, PICTURE, &[SOUND]);
        }
    }
    let mut turned = read;
    let _ = turned.reverse();
    let _ = turned.operations(document, PICTURE, &[SOUND]);
}

/// Whatever is dragged, the clip opens on its frame, every stored curve can be
/// applied, and reading it back gives the same line.
#[test]
fn random_edits_always_make_a_line_that_plays() {
    let mut random = Random(41);
    let rates = [(30, 1), (24, 1), (60_000, 1_001), (50, 1)];
    for round in 0..600 {
        let rate = |at: i64| {
            let (numerator, denominator) = rates[usize::try_from(at).unwrap()];
            fps(numerator, denominator)
        };
        let mut document = film(rate(random.range(0, 4)), rate(random.range(0, 4)));
        for step in 0..8 {
            let clip = document.clip(PICTURE).unwrap().clone();
            let first = shown(&document, PICTURE)[0];
            let mut line = SpeedLine::of(&document, &clip).unwrap();
            let duration = line.duration().0;
            let at = TimeCode(random.range(0, duration));
            let speed = random.range(-40, 41) * 500;
            let count = i64::try_from(line.points().count()).unwrap();
            let point = (count > 0).then(|| {
                let chosen = usize::try_from(random.range(0, count)).unwrap();
                line.points().nth(chosen).unwrap()
            });
            let kind = random.range(0, 8);
            let label = format!("{round}.{step}: {kind} at {at} to {speed} on {line:?}");
            match (kind, point) {
                (0 | 1, _) => {
                    line.add_point(at);
                }
                (2 | 3, _) => {
                    line.set_speed(at, speed);
                }
                (4, _) if duration < 20_000 => {
                    line.freeze(at, random.range(1, 60));
                }
                (5, Some(point)) => {
                    line.remove_point(point.index);
                }
                (6 | 7, Some(point)) => {
                    let side = if point.before == point.after {
                        PointSide::Both
                    } else if random.range(0, 2) == 0 {
                        PointSide::Before
                    } else {
                        PointSide::After
                    };
                    line.move_point(point.index, side, random.range(-50, 50), speed);
                }
                _ => {}
            }
            assert!(
                line.knots.windows(2).all(|pair| pair[0].at < pair[1].at),
                "{label}\n{line:?}"
            );
            let mut edited = document.clone();
            for edit in line.operations(&document, PICTURE, &[SOUND]).unwrap() {
                edit.apply(&mut edited)
                    .unwrap_or_else(|error| panic!("{error}: {label}\n{line:?}"));
            }
            edited.validate().unwrap();
            let after = shown(&edited, PICTURE);
            assert!(
                (after[0] - first).abs() <= 1,
                "{label}: {first} {}",
                after[0]
            );
            let read = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
            if edited.clip(PICTURE).unwrap().time_remap.is_some() {
                assert_eq!(read.whole().curve, line.whole().curve, "{label}");
            } else {
                assert_eq!(read.constant(), line.constant(), "{label}");
            }
            document = edited;
        }
    }
}

#[path = "speed_line/linked_tests.rs"]
mod linked;
