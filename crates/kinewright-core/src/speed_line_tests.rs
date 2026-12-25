use super::*;
use crate::{
    AssetId, ColorDescription, LinkId, MediaAsset, MediaKind, MediaSourceFingerprint, Track,
    TrackKind,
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
    line.reverse();
    let edited = drawn(&document, &line);
    let mut backwards = shown(&document, PICTURE);
    backwards.reverse();
    assert_eq!(shown(&edited, PICTURE), backwards);
    assert_eq!(shown(&edited, SOUND), backwards);
    let mut again = SpeedLine::of(&edited, edited.clip(PICTURE).unwrap()).unwrap();
    assert_eq!(again.speed_at(TimeCode(10)), -10_000);
    again.reverse();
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
                assert_eq!(read.keys(), line.keys(), "{label}");
            } else {
                assert_eq!(read.constant(), line.constant(), "{label}");
            }
            document = edited;
        }
    }
}
