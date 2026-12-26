//! MO4: edits to clips whose speed follows a curve keep the frame shown at
//! every point of the timeline. Each edit runs on random curves and is
//! compared with a frame-by-frame reading of the timeline before it.

use std::collections::BTreeMap;

use kinewright_core::*;

const V1: TrackId = TrackId(1);
const A1: TrackId = TrackId(2);
const FRAMES: i64 = 1_000;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// A number from `low` up to but not including `high`.
    fn range(&mut self, low: i64, high: i64) -> i64 {
        low + i64::try_from(self.next() % u64::try_from(high - low).unwrap()).unwrap()
    }
    fn curve(&mut self) -> AutomationCurve {
        let mut at = self.range(-60, 10);
        let keyframes = (0..self.range(1, 7))
            .map(|_| {
                let interpolation = match self.next() % 7 {
                    0 => KeyframeInterpolation::Hold,
                    1 => KeyframeInterpolation::EaseIn,
                    2 => KeyframeInterpolation::EaseOut,
                    3 => KeyframeInterpolation::EaseInOut,
                    4 => KeyframeInterpolation::Bezier {
                        x1: 85,
                        y1: u8::try_from(self.range(0, 256)).unwrap(),
                        x2: 170,
                        y2: u8::try_from(self.range(0, 256)).unwrap(),
                    },
                    _ => KeyframeInterpolation::Linear,
                };
                let made = key(at, self.range(0, FRAMES * 1_000), interpolation);
                at += self.range(1, 60);
                made
            })
            .collect();
        AutomationCurve {
            keyframes,
            motion: None,
        }
    }
    fn remap(&mut self) -> TimeRemap {
        TimeRemap {
            fractions: None,
            curve: self.curve(),
            duration: TimeCode(self.range(2, 120)),
            sampling: if self.range(0, 2) == 0 {
                FrameSampling::Nearest
            } else {
                FrameSampling::Blend
            },
        }
    }
}

fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn line(points: &[(i64, i64)], duration: i64) -> TimeRemap {
    TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes: (points.iter())
                .map(|(at, value)| key(*at, *value, KeyframeInterpolation::Linear))
                .collect(),
            motion: None,
        },
        duration: TimeCode(duration),
        sampling: FrameSampling::Nearest,
    }
}

fn asset(id: u64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("/media/{id}.mov").into(),
        name: format!("recording {id}"),
        duration: TimeCode(FRAMES),
        // Unlike the project's rate, which a curve does not depend on.
        fps: Rational::new(60, 1).unwrap(),
        kind: MediaKind::AudioVideo,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

fn project() -> Document {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1920, 1080),
        media_pool: vec![asset(1), asset(2), asset(3)],
        ..Document::default()
    };
    for (id, kind) in [(V1, TrackKind::Video), (A1, TrackKind::Audio)] {
        let track = Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        apply(&mut document, &Operation::AddTrack { track });
    }
    document
}

fn apply(document: &mut Document, operation: &Operation) {
    if let Err(error) = operation.apply(document) {
        panic!("{operation:?}: {error}");
    }
    document.validate().expect("the project stays valid");
}

fn place(document: &mut Document, track: TrackId, asset: u64, at: i64, frames: i64) -> ClipId {
    let clip = document.next_clip_id().unwrap();
    apply(
        document,
        &Operation::AddClip {
            track,
            asset: AssetId(asset),
            at: TimeCode(at),
            source: TimeCode(0)..TimeCode(frames * 2),
        },
    );
    clip
}

fn ramp(document: &mut Document, clip: ClipId, remap: &TimeRemap) {
    let remap = remap.clone();
    apply(document, &Operation::SetClipTimeRemap { clip, remap });
}

fn end_of(document: &Document, clip: &Clip) -> i64 {
    clip.timeline_start.0 + document.clip_duration(clip).unwrap().0
}

type Shown = BTreeMap<(TrackId, i64), (AssetId, SourceMoment)>;

/// The source frame shown at every frame of every track, and how much of the
/// next one is mixed in.
fn shown(document: &Document) -> Shown {
    let mut shown = Shown::new();
    for track in &document.tracks {
        for clip in &track.clips {
            let source = document.asset(clip.asset).unwrap();
            let map = clip_time_map(source.fps, clip).unwrap();
            for local in 0..document.clip_duration(clip).unwrap().0 {
                let moment = map
                    .moment(&clip.source_range, TimeCode(local), document.fps)
                    .unwrap();
                let at = clip.timeline_start.0 + local;
                let earlier = shown.insert((track.id, at), (clip.asset, moment));
                assert_eq!(earlier, None, "two clips at frame {at}");
            }
        }
    }
    shown
}

/// One clip with a random curve at frame 200, alone on the video track.
fn ramped(random: &mut Random) -> (Document, ClipId, TimeRemap) {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 200, 30);
    let remap = random.remap();
    ramp(&mut document, clip, &remap);
    (document, clip, remap)
}

#[test]
fn a_split_shows_the_same_frames() {
    let mut random = Random(1);
    for _ in 0..3_000 {
        let (mut document, _, remap) = ramped(&mut random);
        let before = shown(&document);
        for _ in 0..3 {
            let clips = &document.tracks[0].clips;
            let index = usize::try_from(random.range(0, i64::try_from(clips.len()).unwrap()));
            let clip = &clips[index.unwrap()];
            let length = document.clip_duration(clip).unwrap().0;
            if length < 2 {
                continue;
            }
            let at = TimeCode(clip.timeline_start.0 + random.range(1, length));
            let clip = clip.id;
            apply(&mut document, &Operation::SplitClip { clip, at });
            assert_eq!(shown(&document), before, "cut at {at}: {remap:?}");
        }
    }
}

#[test]
fn a_trim_shows_the_same_frames_and_reveals_what_the_curve_holds() {
    let mut random = Random(2);
    for _ in 0..3_000 {
        let (mut document, clip, remap) = ramped(&mut random);
        let mut whole = document.clone();
        ramp(
            &mut whole,
            clip,
            &TimeRemap {
                fractions: None,
                duration: TimeCode(400),
                curve: AutomationCurve {
                    keyframes: (remap.curve.keyframes.iter())
                        .map(|key| Keyframe {
                            at: TimeCode(key.at.0 + 150),
                            ..*key
                        })
                        .collect(),
                    motion: None,
                },
                ..remap
            },
        );
        // The same curve, with 150 frames of it before the clip on show.
        let whole = shown(&whole);
        for _ in 0..3 {
            let clip_now = document.clip(clip).unwrap();
            let length = document.clip_duration(clip_now).unwrap().0;
            let at = clip_now.timeline_start.0;
            let start = random.range(-40, length);
            let end = random.range(start + 1, length + 40);
            apply(
                &mut document,
                &Operation::TrimRemappedClip {
                    clip,
                    start: TimeCode(start),
                    end: TimeCode(end),
                },
            );
            let now = shown(&document);
            assert_eq!(now.len(), usize::try_from(end - start).unwrap());
            for ((track, frame), picture) in &now {
                assert!((at + start..at + end).contains(frame));
                assert_eq!(whole.get(&(*track, frame + 150)), Some(picture));
            }
        }
    }
}

/// Random curves on three clips that touch, and what they show.
fn three(random: &mut Random) -> (Document, [ClipId; 3], Shown) {
    let mut document = project();
    let clips = [1, 2, 3].map(|asset| {
        let clip = place(
            &mut document,
            V1,
            asset,
            i64::try_from(asset).unwrap() * 400,
            30,
        );
        let remap = random.remap();
        ramp(&mut document, clip, &remap);
        clip
    });
    let mut at = 100;
    for clip in clips {
        let to = TimeCode(at);
        let to_track = V1;
        apply(&mut document, &Operation::MoveClip { clip, to_track, to });
        at += document
            .clip_duration(document.clip(clip).unwrap())
            .unwrap()
            .0;
    }
    let before = shown(&document);
    (document, clips, before)
}

#[test]
fn rolling_a_cut_and_sliding_a_clip_keep_the_frames_that_stay() {
    let mut random = Random(3);
    for _ in 0..3_000 {
        let (document, [left, middle, right], before) = three(&mut random);
        let ends = |clip| {
            let clip = document.clip(clip).unwrap();
            (clip.timeline_start.0, end_of(&document, clip))
        };
        let owner = |document: &Document| {
            let mut owner = BTreeMap::new();
            for clip in &document.tracks[0].clips {
                for at in clip.timeline_start.0..end_of(document, clip) {
                    owner.insert(at, clip.id);
                }
            }
            owner
        };

        let mut rolled = document.clone();
        let cut = random.range(ends(left).0 + 1, ends(middle).1);
        apply(
            &mut rolled,
            &Operation::RollEdit {
                left_clip: left,
                right_clip: middle,
                to: TimeCode(cut),
            },
        );
        let (was, now) = (owner(&document), owner(&rolled));
        for (at, picture) in shown(&rolled) {
            assert_eq!(now[&at.1] == left, at.1 < cut);
            if was[&at.1] == now[&at.1] {
                assert_eq!(before[&at], picture, "frame {at:?}");
            }
        }

        let mut slid = document.clone();
        let (from, until) = ends(middle);
        let to = random.range(ends(left).0 + 1, ends(right).1 - (until - from));
        apply(
            &mut slid,
            &Operation::SlideClip {
                clip: middle,
                to: TimeCode(to),
            },
        );
        let now = owner(&slid);
        for (at, picture) in shown(&slid) {
            if now[&at.1] == middle {
                assert_eq!(before[&(V1, at.1 - to + from)], picture);
            } else if was[&at.1] == now[&at.1] {
                assert_eq!(before[&at], picture, "frame {at:?}");
            }
        }
    }
}

#[test]
fn a_slip_moves_every_frame_by_the_same_amount() {
    let mut random = Random(4);
    for _ in 0..2_000 {
        let (mut document, clip, _) = ramped(&mut random);
        let before = shown(&document);
        let range = document.clip(clip).unwrap().source_range.clone();
        let start = random.range(0, FRAMES - (range.end.0 - range.start.0) + 1);
        apply(
            &mut document,
            &Operation::SlipClip {
                clip,
                new_source_in: TimeCode(start),
            },
        );
        let moved = start - range.start.0;
        for (at, (asset, mut moment)) in shown(&document) {
            moment.frame.0 -= moved;
            if moment.frame.0 == FRAMES - 1 {
                // The source had nothing after its last frame to mix in.
                moment.next = 0;
            }
            assert_eq!(before[&at], (asset, moment));
        }
    }
}

/// A blended clip's range stops at the end of the source, one frame early.
#[test]
fn a_blended_clip_slips_right_up_to_the_end_of_its_source() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let mut remap = line(&[(0, 0), (10, 89_500)], 11);
    remap.sampling = FrameSampling::Blend;
    ramp(&mut document, clip, &remap);
    assert_eq!(document.clip(clip).unwrap().source_range.end, TimeCode(91));
    let slip = |to: i64| {
        let mut slipped = document.clone();
        let edit = Operation::SlipClip {
            clip,
            new_source_in: TimeCode(to),
        };
        edit.apply(&mut slipped).map(|()| {
            slipped.validate().unwrap();
            slipped.clip(clip).unwrap().source_range.clone()
        })
    };
    assert_eq!(slip(FRAMES - 91).unwrap().end, TimeCode(FRAMES));
    let end = TimeCode(FRAMES);
    assert_eq!(slip(FRAMES - 90).unwrap(), TimeCode(FRAMES - 90)..end);
    assert!(slip(FRAMES - 88).is_err());
    assert!(slip(-1).is_err());
}

#[test]
fn a_still_has_no_frames_to_blend() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let mut remap = line(&[(0, 0)], 30);
    remap.sampling = FrameSampling::Blend;
    ramp(&mut document, clip, &remap);
    document.validate().unwrap();
    document.media_pool[0].kind = MediaKind::Image;
    let error = document.validate().unwrap_err().to_string();
    assert!(error.contains("only a recording's picture"), "{error}");
}

#[test]
fn dropping_another_clip_on_one_keeps_what_it_does_not_cover() {
    let mut random = Random(5);
    for _ in 0..2_000 {
        let (mut document, _, _) = ramped(&mut random);
        let before = shown(&document);
        let frames = random.range(1, 30);
        let other = place(&mut document, V1, 2, 0, frames);
        let to = random.range(170, 330);
        apply(
            &mut document,
            &Operation::OverwriteMove {
                moves: vec![ClipMove {
                    clip: other,
                    to_track: V1,
                    to: TimeCode(to),
                }],
            },
        );
        let after = shown(&document);
        for (at, picture) in &before {
            if !(to..to + frames).contains(&at.1) {
                assert_eq!(after.get(at), Some(picture), "frame {at:?}");
            }
        }
    }
}

#[test]
fn a_shot_shows_the_frames_its_ramped_layers_showed() {
    let mut random = Random(6);
    for _ in 0..500 {
        let (document, clips, before) = three(&mut random);
        let mut made = document.clone();
        let composite = made.next_composite_id().unwrap();
        apply(
            &mut made,
            &Operation::MakeComposite {
                composite,
                name: "Shot".into(),
                clips: clips.to_vec(),
            },
        );
        let inside: Shown = shown(&made.opened_at(composite).unwrap())
            .into_iter()
            .map(|((_, at), picture)| ((V1, at + 100), picture))
            .collect();
        assert_eq!(inside, before);

        // Trimming the shot and breaking it again cuts the ramps inside.
        let outer = made.tracks[0].clips[0].clone();
        let length = made.clip_duration(&outer).unwrap().0;
        let start = random.range(0, length - 1);
        let end = random.range(start + 1, length);
        apply(
            &mut made,
            &Operation::TrimClip {
                clip: outer.id,
                new_source: TimeCode(start)..TimeCode(end),
            },
        );
        let at = made.tracks[0].clips[0].timeline_start.0;
        let clips = vec![outer.id];
        apply(&mut made, &Operation::BreakComposite { clips });
        let broken = shown(&made);
        assert_eq!(broken.len(), usize::try_from(end - start).unwrap());
        for ((_, frame), picture) in broken {
            assert_eq!(before[&(V1, frame - at + start + 100)], picture);
        }
    }
}

#[test]
fn a_shot_itself_can_be_ramped_split_and_trimmed() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 200);
    let composite = document.next_composite_id().unwrap();
    let name = "Shot".to_owned();
    let clips = vec![clip];
    apply(
        &mut document,
        &Operation::MakeComposite {
            composite,
            name,
            clips,
        },
    );
    let shot = document.tracks[0].clips[0].id;
    // Forward to frame 100, a hold, and back.
    let points = [(0, 0), (50, 100_000), (70, 100_000), (120, 0)];
    ramp(&mut document, shot, &line(&points, 120));
    let picture = |document: &Document| -> Vec<i64> {
        let fps = document.composite(composite).unwrap().fps;
        (document.tracks[0].clips.iter())
            .flat_map(|clip| {
                let map = clip_time_map(fps, clip).unwrap();
                let frames = document.clip_duration(clip).unwrap().0;
                (0..frames)
                    .map(|at| {
                        map.moment(&clip.source_range, TimeCode(at), document.fps)
                            .unwrap()
                            .frame
                            .0
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let before = picture(&document);
    assert_eq!((before[25], before[60], before[95]), (50, 100, 50));
    let (at, clip) = (TimeCode(60), shot);
    apply(&mut document, &Operation::SplitClip { clip, at });
    assert_eq!(picture(&document), before);
    let (start, end) = (TimeCode(10), TimeCode(60));
    apply(
        &mut document,
        &Operation::TrimRemappedClip { clip, start, end },
    );
    assert_eq!(picture(&document), before[10..]);
    let clips = vec![shot];
    assert!(matches!(
        Operation::BreakComposite { clips }.apply(&mut document),
        Err(OpError::CompositeNotBreakable { .. })
    ));
}

#[test]
fn copies_and_moves_keep_the_curve() {
    let mut random = Random(7);
    for _ in 0..500 {
        let (mut document, clip, _) = ramped(&mut random);
        let before = shown(&document);
        let copy = document.clip(clip).unwrap().clone();
        let length = document.clip_duration(&copy).unwrap().0;
        let mut pasted = copy;
        pasted.id = document.next_clip_id().unwrap();
        pasted.timeline_start = TimeCode(600);
        apply(
            &mut document,
            &Operation::PasteClips {
                mode: ThreePointMode::Overwrite,
                clips: vec![PastedClip {
                    track: V1,
                    clip: pasted,
                }],
                remove: Vec::new(),
            },
        );
        let after = shown(&document);
        for local in 0..length {
            assert_eq!(after[&(V1, 600 + local)], before[&(V1, 200 + local)]);
        }
        apply(
            &mut document,
            &Operation::MoveClip {
                clip,
                to_track: V1,
                to: TimeCode(0),
            },
        );
        let after = shown(&document);
        for local in 0..length {
            assert_eq!(after[&(V1, local)], before[&(V1, 200 + local)]);
        }
    }
}

#[test]
fn a_ramped_clip_is_silent_and_a_constant_speed_clears_the_curve() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let heard = |document: &Document| document.clip(clip).unwrap().plays_in_real_time();
    assert!(heard(&document));
    ramp(&mut document, clip, &line(&[(0, 50_000), (100, 0)], 100));
    assert!(!heard(&document), "it plays backwards");
    let speed = |document: &mut Document, speed_percent| {
        apply(
            document,
            &Operation::SetClipSpeed {
                clip,
                speed_percent,
            },
        );
        document.clip(clip).unwrap().time_remap.is_some()
    };
    assert!(!speed(&mut document, 100));
    assert!(heard(&document));
    assert_eq!(
        document.clip(clip).unwrap().source_range,
        TimeCode(0)..TimeCode(51),
        "the frames it showed"
    );
}

#[test]
fn refusals_name_the_clip_and_the_reason() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let sound = place(&mut document, A1, 1, 0, 100);
    let try_ramp = |clip, remap| {
        Operation::SetClipTimeRemap { clip, remap }
            .apply(&mut document.clone())
            .map_err(|error| error.to_string())
    };
    for (points, expected) in [
        ([(0, -1_000), (50, 0)], "past the start of the source"),
        ([(0, 0), (50, 1_100_000)], "past the end of the source"),
        ([(9, 0), (9, 0)], "in time order"),
    ] {
        let error = try_ramp(clip, line(&points, 100)).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("clip 1"), "{error}");
    }
    let mut blend = line(&[(0, 0), (99, 50_000)], 100);
    blend.sampling = FrameSampling::Blend;
    assert_eq!(try_ramp(clip, blend.clone()), Ok(()));
    let error = try_ramp(sound, blend).unwrap_err();
    assert!(error.contains("only a recording's picture"), "{error}");
    let trim = Operation::TrimRemappedClip {
        clip,
        start: TimeCode(0),
        end: TimeCode(10),
    };
    let error = trim.apply(&mut document.clone()).unwrap_err().to_string();
    assert!(error.contains("use trim_clip"), "{error}");
    ramp(&mut document, clip, &line(&[(0, 0), (99, 50_000)], 100));
    let new_source = TimeCode(0)..TimeCode(10);
    let trim = Operation::TrimClip { clip, new_source };
    let error = trim.apply(&mut document.clone()).unwrap_err().to_string();
    assert!(error.contains("use trim_remapped_clip"), "{error}");
}

/// A project file can hold anything, so loading checks what an edit does.
#[test]
fn a_stored_curve_that_does_not_fit_its_clip_is_refused_on_load() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let plain = serde_json::to_string(&document).unwrap();
    assert!(!plain.contains("time_remap"), "{plain}");
    ramp(&mut document, clip, &line(&[(0, 0), (100, 50_000)], 100));
    let text = serde_json::to_string(&document).unwrap();
    assert!(!text.contains("sampling"), "{text}");
    let read: Document = serde_json::from_str(&text).unwrap();
    assert_eq!(read, document);
    read.validate().unwrap();
    for change in [
        (|clip: &mut Clip| clip.source_range.end = TimeCode(80)) as fn(&mut Clip),
        |clip| clip.time_remap.as_mut().unwrap().duration = TimeCode(0),
        |clip| clip.time_remap.as_mut().unwrap().duration = TimeCode(60),
        |clip| {
            let remap = clip.time_remap.as_mut().unwrap();
            remap.curve.keyframes[1].value = i64::MAX;
        },
        |clip| clip.time_remap.as_mut().unwrap().curve.keyframes.clear(),
        |clip| {
            let remap = clip.time_remap.as_mut().unwrap();
            remap.curve.keyframes[0].tangent_out = 1;
        },
    ] {
        let mut bad = document.clone();
        change(&mut bad.tracks[0].clips[0]);
        assert!(bad.validate().is_err(), "{:?}", bad.tracks[0].clips[0]);
    }
}

#[test]
fn undo_brings_back_the_speed_and_the_length() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 100);
    let mut history = undo::History::new(
        document.clone(),
        undo::RetentionPolicy::NeverFold,
        undo::RoleBounds::ORDINARY,
    )
    .unwrap();
    let remap = line(&[(0, 0), (150, 50_000)], 150);
    let ramp = Operation::SetClipTimeRemap { clip, remap };
    history.execute(Command::Do(ramp.clone())).unwrap();
    let mut ramped = document.clone();
    apply(&mut ramped, &ramp);
    assert_eq!(**history.document(), ramped);
    history.execute(Command::Undo).unwrap();
    assert_eq!(**history.document(), document);
}

/// A linked pair with as many points as a curve may have, each as long to
/// write down as a point can be, is still one step, recorded for recovery.
#[test]
fn the_largest_curves_fit_on_a_linked_pair_in_one_step() {
    let mut document = project();
    let clips = [
        place(&mut document, V1, 1, 0, 100),
        place(&mut document, A1, 1, 0, 100),
    ];
    document.media_pool[0].duration = TimeCode(TIME_REMAP_POSITION_MAX / 1_000 + 1);
    let interpolation = KeyframeInterpolation::Bezier {
        x1: 255,
        y1: 255,
        x2: 255,
        y2: 255,
    };
    let keyframes = (0..4_096)
        .map(|at| {
            key(
                at - TIME_REMAP_FRAMES_MAX,
                TIME_REMAP_POSITION_MAX - at,
                interpolation,
            )
        })
        .collect();
    let remap = TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes,
            motion: None,
        },
        duration: TimeCode(TIME_REMAP_FRAMES_MAX),
        sampling: FrameSampling::Nearest,
    };
    let edits = clips.map(|clip| Operation::SetClipTimeRemap {
        clip,
        remap: remap.clone(),
    });
    let mut history = undo::History::with_recorder(
        document.clone(),
        undo::RetentionPolicy::Fold,
        undo::RoleBounds::ORDINARY,
    )
    .unwrap();
    history.execute(Command::DoBatch(edits.to_vec())).unwrap();
    history.execute(Command::Undo).unwrap();
    assert_eq!(**history.document(), document);
}

/// A curve with thousands of points on thousands of cuts stays quick.
#[test]
fn many_points_and_many_cuts_stay_quick() {
    let mut document = project();
    let clip = place(&mut document, V1, 1, 0, 400);
    let mut random = Random(8);
    let points: Vec<_> = (0..4_096)
        .map(|at| (at, random.range(0, FRAMES * 1_000)))
        .collect();
    ramp(&mut document, clip, &line(&points, 4_096));
    let before = shown(&document);
    let started = std::time::Instant::now();
    for cut in (1..128).rev() {
        let at = TimeCode(cut * 32);
        apply(&mut document, &Operation::SplitClip { clip, at });
    }
    assert_eq!(shown(&document), before);
    let took = started.elapsed();
    assert!(took.as_secs() < 20, "127 cuts took {took:?}");
}

fn mixed_rate_cut(source_fps: Rational, end: i64, linked: bool) -> Document {
    cut_at_rates(source_fps, Rational::new(24, 1).unwrap(), end, linked)
}

fn cut_at_rates(source_fps: Rational, project_fps: Rational, end: i64, linked: bool) -> Document {
    let mut document = project();
    document.fps = project_fps;
    document.media_pool[0].fps = source_fps;
    let place = |track| Operation::AddClip {
        track,
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode(20)..TimeCode(end),
    };
    apply(&mut document, &place(V1));
    if linked {
        apply(&mut document, &place(A1));
        apply(
            &mut document,
            &Operation::LinkClips {
                clips: vec![ClipId(1), ClipId(2)],
            },
        );
    }
    document
}

fn edit_speed_line(document: &mut Document, edit: impl FnOnce(&mut SpeedLine)) {
    let picture = document.clip(ClipId(1)).unwrap();
    let mut line = SpeedLine::of(document, picture).unwrap();
    edit(&mut line);
    let mut members = vec![picture.id];
    if picture.link.is_some() {
        members.push(ClipId(2));
    }
    let edits = line.operations(document, picture.id, &members).unwrap();
    apply_batch(document, &edits).unwrap();
    document.validate().unwrap();
}

fn remove_speed_point(document: &mut Document, at: i64) {
    edit_speed_line(document, |line| {
        let point = line
            .points()
            .find(|point| point.at == TimeCode(at))
            .unwrap();
        assert!(line.remove_point(point.index));
    });
}

#[test]
fn removing_an_unchanged_speed_point_restores_the_last_picture_and_sound() {
    for linked in [false, true] {
        let mut document = mixed_rate_cut(Rational::new(30, 1).unwrap(), 220, linked);
        let original = document.clone();
        let frames = shown(&original);
        assert_eq!(frames[&(V1, 159)].1.frame, TimeCode(218));
        for _ in 0..5 {
            edit_speed_line(&mut document, |line| {
                line.add_point(TimeCode(79)).unwrap();
            });
            assert_eq!(shown(&document), frames);
            let audible = if linked { ClipId(2) } else { ClipId(1) };
            assert!(!document.clip(audible).unwrap().plays_in_real_time());
            remove_speed_point(&mut document, 79);
            assert_eq!(document.duration, TimeCode(160));
            assert_eq!(
                document.clip(audible).unwrap().source_range,
                TimeCode(20)..TimeCode(220)
            );
            assert!(document.clip(audible).unwrap().plays_in_real_time());
            assert_eq!(shown(&document), frames);
            assert_eq!(document, original);
        }
    }
}

#[test]
fn removing_an_unchanged_speed_point_preserves_distinct_cuts_at_the_same_frame() {
    for end in [219, 220, 221] {
        let mut document = mixed_rate_cut(Rational::new(60, 1).unwrap(), end, true);
        assert_eq!(document.duration, TimeCode(80));
        for track in [V1, A1] {
            place(&mut document, track, 2, 80, 12);
        }
        let original = document.clone();
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(40)).unwrap();
        });
        let bytes = serde_json::to_vec(&document).unwrap();
        document = serde_json::from_slice(&bytes).unwrap();
        document.validate().unwrap();
        remove_speed_point(&mut document, 40);
        for id in [ClipId(1), ClipId(2)] {
            assert_eq!(
                document.clip(id).unwrap().source_range,
                TimeCode(20)..TimeCode(end)
            );
        }
        assert_eq!(document, original);
    }
}

#[test]
fn a_trim_or_speed_change_replaces_the_unplayed_cut() {
    let mut document = mixed_rate_cut(Rational::new(30, 1).unwrap(), 220, false);
    let picture = ClipId(1);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(80)).unwrap();
    });

    let mut trimmed = document.clone();
    apply(
        &mut trimmed,
        &Operation::TrimRemappedClip {
            clip: picture,
            start: TimeCode(8),
            end: TimeCode(134),
        },
    );
    let before = shown(&trimmed);
    remove_speed_point(&mut trimmed, 72);
    assert_eq!(
        trimmed.clip(picture).unwrap().source_range,
        TimeCode(30)..TimeCode(187)
    );
    assert_eq!(shown(&trimmed), before);

    edit_speed_line(&mut document, |line| {
        assert!(line.set_speed(TimeCode(100), 2 * REAL_TIME));
    });
    assert_eq!(document.duration, TimeCode(120));
    assert_eq!(
        document.clip(picture).unwrap().source_range,
        TimeCode(20)..TimeCode(218)
    );
    document.tracks[0].clips[0].source_range.end = TimeCode(220);
    assert!(matches!(
        document.validate(),
        Err(OpError::InvalidTimeRemap { .. })
    ));
}

#[test]
fn an_unplayed_cut_must_match_the_constant_clock() {
    let mut document = mixed_rate_cut(Rational::new(30, 1).unwrap(), 220, false);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(79)).unwrap();
    });
    let mut wrong_cut = document.clone();
    wrong_cut.tracks[0].clips[0].source_range.end = TimeCode(221);
    assert!(matches!(
        wrong_cut.validate(),
        Err(OpError::InvalidTimeRemap { .. })
    ));

    let remap = document.tracks[0].clips[0].time_remap.as_mut().unwrap();
    remap.curve.keyframes[1].value += 1;
    assert!(matches!(
        document.validate(),
        Err(OpError::InvalidTimeRemap { .. })
    ));
}

#[test]
fn removing_an_unchanged_speed_point_keeps_fractional_starts_and_fast_cuts() {
    for (rate, denominator, end, speed_percent) in [(30_000, 1_001, 220, 100), (30, 1, 242, 1_000)]
    {
        let fps = Rational::new(rate, denominator).unwrap();
        let mut document = mixed_rate_cut(fps, end, true);
        for clip in [ClipId(1), ClipId(2)] {
            apply(
                &mut document,
                &Operation::SetClipSpeed {
                    clip,
                    speed_percent,
                },
            );
        }
        let original = document.clone();
        let at = (document.duration.0 - 1) / 2;
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(at)).unwrap();
        });
        remove_speed_point(&mut document, at);
        assert_eq!(document, original);
    }
}

#[test]
fn unchanged_points_keep_the_fractional_clock_in_either_removal_order() {
    let original = mixed_rate_cut(Rational::new(30_000, 1_001).unwrap(), 220, true);
    let frames = shown(&original);
    for second in [80, 20] {
        for order in [[79, second], [second, 79]] {
            let mut document = original.clone();
            for at in [79, second] {
                edit_speed_line(&mut document, |line| {
                    line.add_point(TimeCode(at)).unwrap();
                });
                assert_eq!(shown(&document), frames);
            }
            for at in order {
                remove_speed_point(&mut document, at);
                assert_eq!(document.duration, original.duration);
                assert_eq!(shown(&document), frames);
            }
            assert!(document.clip(ClipId(2)).unwrap().plays_in_real_time());
            assert_eq!(document, original);
        }
    }
}

#[test]
fn unchanged_points_on_low_rate_footage_keep_the_picture_between_them() {
    let original = cut_at_rates(
        Rational::new(5, 1).unwrap(),
        Rational::new(24_000, 1_001).unwrap(),
        220,
        true,
    );
    assert_eq!(original.duration, TimeCode(959));
    let plain = shown(&original);
    for at in 0..959 {
        let expected = TimeCode(20 + at * 1_001 / 4_800);
        for track in [V1, A1] {
            assert_eq!(plain[&(track, at)].1.frame, expected, "{track:?} at {at}");
        }
    }
    // At 398 the source is 102 + 2399/2400. Rounding the two neighbouring
    // points to thousandths can put their midpoint on picture 103.
    assert_eq!(plain[&(V1, 398)].1.frame, TimeCode(102));
    let check = |document: &Document, length: i64, original_at: fn(i64) -> i64| {
        assert_eq!(document.duration, TimeCode(length));
        let actual = shown(document);
        assert_eq!(actual.len(), usize::try_from(2 * length).unwrap());
        for track in [V1, A1] {
            for at in 0..length {
                assert_eq!(
                    actual[&(track, at)],
                    plain[&(track, original_at(at))],
                    "{track:?} at {at}"
                );
            }
        }
    };
    let unchanged = |document: &Document| check(document, 959, |at| at);
    let mut document = original.clone();
    for at in [397, 399] {
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(at)).unwrap();
        });
        unchanged(&document);
    }
    let bytes = serde_json::to_vec(&document).unwrap();
    let mut reopened: Document = serde_json::from_slice(&bytes).unwrap();
    reopened.validate().unwrap();
    unchanged(&reopened);
    for id in [ClipId(1), ClipId(2)] {
        let clip = reopened.clip(id).unwrap();
        let line = SpeedLine::of(&reopened, clip).unwrap();
        assert_eq!(line.frame_at(TimeCode(398)), TimeCode(102));
        let remap = clip.time_remap.as_ref().unwrap();
        assert_eq!(remap.position(TimeCode(398)) / MILLI_FRAMES, 102);
    }

    // Check 398 as both the first and the last frame of a split clip.
    for at in [TimeCode(398), TimeCode(399)] {
        let mut split = reopened.clone();
        for clip in [ClipId(1), ClipId(2)] {
            apply(&mut split, &Operation::SplitClip { clip, at });
        }
        unchanged(&split);
    }

    let mut frozen = reopened.clone();
    edit_speed_line(&mut frozen, |line| assert!(line.freeze(TimeCode(398), 12)));
    check(&frozen, 959 + 12, |at| match at {
        ..398 => at,
        398..410 => 398,
        _ => at - 12,
    });

    let mut reversed = reopened.clone();
    edit_speed_line(&mut reversed, |line| line.reverse().unwrap());
    check(&reversed, 959, |at| 958 - at);

    for at in [399, 397] {
        remove_speed_point(&mut reopened, at);
        unchanged(&reopened);
    }
    assert!(reopened.clip(ClipId(2)).unwrap().plays_in_real_time());
    assert_eq!(reopened, original);
}

fn separate_recordings(picture_end: i64, sound_start: i64, sound_end: i64) -> Document {
    let mut document = project();
    document.fps = Rational::new(24, 1).unwrap();
    document.media_pool[0].fps = Rational::new(30, 1).unwrap();
    document.media_pool[1].fps = Rational::new(25, 1).unwrap();
    document.media_pool[1].duration = TimeCode(sound_end);
    for (track, asset, start, source) in [
        (V1, AssetId(1), 0, 10..picture_end),
        (A1, AssetId(2), sound_start, 3..170),
    ] {
        apply(
            &mut document,
            &Operation::AddClip {
                track,
                asset,
                at: TimeCode(start),
                source: TimeCode(source.start)..TimeCode(source.end),
            },
        );
    }
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(2)],
        },
    );
    document
}

#[test]
fn unchanged_points_keep_linked_sound_on_its_own_clock() {
    for (picture_end, sound_start, sound_end, at) in
        [(210, 0, 1_002, 78), (210, 30, 1_002, 5), (310, 0, 170, 180)]
    {
        let mut document = separate_recordings(picture_end, sound_start, sound_end);
        let original = document.clone();
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(at)).unwrap();
        });
        assert_eq!(shown(&document), shown(&original));
        assert!(!document.clip(ClipId(2)).unwrap().plays_in_real_time());
        remove_speed_point(&mut document, at);
        let sound = document.clip(ClipId(2)).unwrap();
        assert!(sound.plays_in_real_time());
        assert_eq!(sound.source_range, TimeCode(3)..TimeCode(170));
        assert_eq!(shown(&document), shown(&original));
        assert_eq!(document, original);
    }
}

#[test]
fn unchanged_points_keep_linked_points_hidden_by_a_trim() {
    let mut document = mixed_rate_cut(Rational::new(24, 1).unwrap(), 220, true);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(20)).unwrap();
        line.add_point(TimeCode(170)).unwrap();
    });
    for clip in [ClipId(1), ClipId(2)] {
        apply(
            &mut document,
            &Operation::TrimRemappedClip {
                clip,
                start: TimeCode(40),
                end: TimeCode(155),
            },
        );
    }
    let trimmed = document.clone();
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(80)).unwrap();
    });
    remove_speed_point(&mut document, 80);
    assert_eq!(document, trimmed);
}

#[test]
fn a_last_point_on_low_rate_footage_still_reads_the_original_speed() {
    for (rate, frames) in [(5, 10), (10, 100)] {
        let mut document = project();
        document.fps = Rational::new(60, 1).unwrap();
        document.media_pool[0].fps = Rational::new(rate, 1).unwrap();
        document.media_pool[0].duration = TimeCode(frames);
        let clip = place(&mut document, V1, 1, 0, frames / 2);
        let original = document.clone();
        let last = document.duration.0 - 1;
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(last)).unwrap();
        });
        let encoded = serde_json::to_vec(&document).unwrap();
        let mut reopened: Document = serde_json::from_slice(&encoded).unwrap();
        let line = SpeedLine::of(&reopened, reopened.clip(clip).unwrap()).unwrap();
        let point = line.points().next().unwrap();
        assert_eq!(point.at, TimeCode(last));
        assert_eq!((point.before, point.after), (REAL_TIME, REAL_TIME));
        remove_speed_point(&mut reopened, last);
        assert!(reopened.clip(clip).unwrap().plays_in_real_time());
        assert_eq!(reopened, original);
    }
}

#[test]
fn removing_the_shared_point_keeps_each_recordings_own_hidden_points() {
    for hidden in [ClipId(1), ClipId(2)] {
        let mut document = project();
        document.fps = Rational::new(24, 1).unwrap();
        for (track, id) in [(V1, ClipId(1)), (A1, ClipId(2))] {
            let (rate, source) = if id == hidden {
                (24, TimeCode(0)..TimeCode(200))
            } else {
                (30, TimeCode(20)..TimeCode(220))
            };
            document.media_pool[usize::try_from(id.0 - 1).unwrap()].fps =
                Rational::new(rate, 1).unwrap();
            apply(
                &mut document,
                &Operation::AddClip {
                    track,
                    asset: AssetId(id.0),
                    at: TimeCode::ZERO,
                    source,
                },
            );
        }
        // A point beyond this recording's trim predates the link. Only that
        // recording should retain its curve after the shared point is gone.
        let mut line = SpeedLine::of(&document, document.clip(hidden).unwrap()).unwrap();
        line.add_point(TimeCode(170)).unwrap();
        let ops = line.operations(&document, hidden, &[hidden]).unwrap();
        apply_batch(&mut document, &ops).unwrap();
        apply(
            &mut document,
            &Operation::TrimRemappedClip {
                clip: hidden,
                start: TimeCode::ZERO,
                end: TimeCode(160),
            },
        );
        apply(
            &mut document,
            &Operation::LinkClips {
                clips: vec![ClipId(1), ClipId(2)],
            },
        );
        let original = document.clone();
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(79)).unwrap();
        });
        remove_speed_point(&mut document, 79);
        for id in [ClipId(1), ClipId(2)] {
            let now = document.clip(id).unwrap();
            assert_eq!(
                now.source_range,
                original.clip(id).unwrap().source_range,
                "hidden point on {hidden:?}, measuring {id:?}"
            );
            assert_eq!(now.plays_in_real_time(), id != hidden);
        }
        assert_eq!(document, original);
    }
}

#[test]
fn a_shared_point_preserves_independent_points_on_unequally_trimmed_recordings() {
    for other in [170, 60] {
        let mut document = project();
        document.fps = Rational::new(24, 1).unwrap();
        document.media_pool[0].fps = document.fps;
        document.media_pool[1].fps = document.fps;
        // These points were set on separate recordings before the link.
        // One is hidden after the picture. The other can be visible or lie
        // between the trimmed end of the sound and the end of the picture.
        for (track, asset, point, end) in [(V1, 1, 210, 200), (A1, 2, other, 160)] {
            let clip = place(&mut document, track, asset, 0, 120);
            let mut line = SpeedLine::of(&document, document.clip(clip).unwrap()).unwrap();
            line.add_point(TimeCode(point)).unwrap();
            let ops = line.operations(&document, clip, &[clip]).unwrap();
            apply_batch(&mut document, &ops).unwrap();
            apply(
                &mut document,
                &Operation::TrimRemappedClip {
                    clip,
                    start: TimeCode::ZERO,
                    end: TimeCode(end),
                },
            );
        }
        apply(
            &mut document,
            &Operation::LinkClips {
                clips: vec![ClipId(1), ClipId(2)],
            },
        );
        let original = document.clone();
        let sound_points = |document: &Document| {
            let clip = document.clip(ClipId(2)).unwrap();
            clip.time_remap
                .iter()
                .flat_map(|remap| &remap.curve.keyframes)
                .map(|key| key.at.0)
                .filter(|&at| (0..240).contains(&at))
                .collect::<Vec<_>>()
        };
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(79)).unwrap();
        });
        assert_eq!(sound_points(&document), [79.min(other), 79.max(other)]);
        remove_speed_point(&mut document, 79);
        assert_eq!(sound_points(&document), [other]);
        assert_eq!(document, original);
    }
}

#[test]
fn a_point_past_the_sound_cannot_change_an_earlier_picture() {
    let mut document = project();
    document.fps = Rational::new(30_000, 1_001).unwrap();
    document.media_pool[0].fps = document.fps;
    document.media_pool[1].fps = Rational::new(24, 1).unwrap();
    let picture = place(&mut document, V1, 1, 0, 400);
    let sound = place(&mut document, A1, 2, 0, 300);
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let original = document.clone();
    let frames = shown(&original);
    let check = |document: &Document| {
        let actual = shown(document);
        for (time, original) in &frames {
            assert_eq!(actual.get(time), Some(original), "{time:?}");
        }
        assert_eq!(actual.len(), frames.len());
    };
    for at in [748, 753] {
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(at)).unwrap();
        });
        check(&document);
    }
    for at in [753, 748] {
        remove_speed_point(&mut document, at);
        check(&document);
    }
    assert_eq!(document, original);
}

#[test]
fn a_point_just_past_a_fractional_cut_keeps_the_last_visible_sample() {
    let mut document = project();
    document.fps = Rational::new(24, 1).unwrap();
    document.media_pool[0].fps = document.fps;
    document.media_pool[1].fps = Rational::new(30_000, 1_001).unwrap();
    document.media_pool[1].duration = TimeCode(256);
    let picture = place(&mut document, V1, 1, 0, 103);
    let sound = document.next_clip_id().unwrap();
    apply(
        &mut document,
        &Operation::AddClip {
            track: A1,
            asset: AssetId(2),
            at: TimeCode::ZERO,
            source: TimeCode(4)..TimeCode(256),
        },
    );
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let original = document.clone();
    let frames = shown(&original);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(202)).unwrap();
    });
    let actual = shown(&document);
    assert_eq!(actual.get(&(A1, 201)), frames.get(&(A1, 201)));
    assert_eq!(actual, frames);
    remove_speed_point(&mut document, 202);
    assert_eq!(document, original);
}

#[test]
fn a_point_one_thousandth_before_the_next_frame_stays_on_the_previous_picture() {
    let mut document = mixed_rate_cut(Rational::new(30_000, 1_001).unwrap(), 1_000, true);
    let original = document.clone();
    let frames = shown(&original);
    // At 201 the source offset is 250 + 1,000 / 1,001. Rounding its
    // thousandths up must not advance the source picture to 251.
    for at in [201, 202] {
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(at)).unwrap();
        });
        let actual = shown(&document);
        assert_eq!(actual[&(V1, 201)].1.frame, TimeCode(270));
        assert_eq!(actual, frames);
    }
    for at in [202, 201] {
        remove_speed_point(&mut document, at);
        assert_eq!(shown(&document), frames);
    }
    assert_eq!(document, original);
}

#[test]
fn a_point_and_a_hold_preserve_both_recording_rates() {
    let mut project = cut_at_rates(
        Rational::new(5, 1).unwrap(),
        Rational::new(24_000, 1_001).unwrap(),
        220,
        true,
    );
    project.media_pool[1].fps = Rational::new(10, 1).unwrap();
    let sound = &mut project.tracks[1].clips[0];
    sound.asset = AssetId(2);
    sound.source_range = TimeCode(3)..TimeCode(403);
    project.validate().unwrap();
    let before = shown(&project);
    for add in [false, true] {
        let mut copy = project.clone();
        if add {
            edit_speed_line(&mut copy, |line| {
                line.add_point(TimeCode(397)).unwrap();
            });
        }
        edit_speed_line(&mut copy, |line| assert!(line.freeze(TimeCode(398), 12)));
        let after = shown(&copy);
        for frame in 0..971 {
            let from = if frame < 398 {
                frame
            } else {
                (frame - 12).max(398)
            };
            for track in [V1, A1] {
                assert_eq!(
                    after[&(track, frame)],
                    before[&(track, from)],
                    "point {add}, {track:?}, frame {frame}"
                );
            }
        }
    }
}

fn check_speed_prefix(at: i64, speed: i64, advanced: i64) {
    let mut document = project();
    document.fps = Rational::new(24, 1).unwrap();
    document.media_pool[0].fps = Rational::new(25, 1).unwrap();
    place(&mut document, V1, 1, 0, 50);
    let before = shown(&document);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(at)).unwrap();
    });
    assert_eq!(shown(&document), before);

    edit_speed_line(&mut document, |line| {
        assert!(line.set_speed(TimeCode(at + 1), speed));
    });
    let after = shown(&document);
    for frame in 0..=at {
        assert_eq!(after[&(V1, frame)], before[&(V1, frame)], "frame {frame}");
    }
    assert_eq!(after[&(V1, at + 24)], before[&(V1, at + advanced)]);
}

#[test]
fn speed_prefix_survives_halving_after_a_whole_source_frame() {
    check_speed_prefix(48, REAL_TIME / 2, 12);
}

#[test]
fn speed_prefix_survives_doubling_after_a_fractional_source_frame() {
    check_speed_prefix(31, 2 * REAL_TIME, 48);
}

#[test]
fn speed_prefix_of_early_linked_sound_survives_a_picture_ramp() {
    let mut document = project();
    document.fps = Rational::new(24, 1).unwrap();
    document.media_pool[0].fps = document.fps;
    document.media_pool[1].fps = Rational::new(25, 1).unwrap();
    let picture = place(&mut document, V1, 1, 24, 96);
    let sound = place(&mut document, A1, 2, 0, 125);
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&document);
    edit_speed_line(&mut document, |line| {
        line.ramp(TimeCode(48), REAL_TIME / 2, [8, 8, 8]).unwrap();
    });
    let after = shown(&document);
    // Slowing begins at picture frame 40, timeline frame 64.
    for frame in 0..=64 {
        assert_eq!(after[&(A1, frame)], before[&(A1, frame)], "frame {frame}");
    }
    // The eight frames at half speed cover four original frames.
    for track in [V1, A1] {
        assert_eq!(after[&(track, 72)], before[&(track, 70)]);
        assert_eq!(after[&(track, 80)], before[&(track, 74)]);
    }
}

#[test]
fn speed_prefix_stays_exact_when_a_point_divides_a_fractional_stretch() {
    let mut document = project();
    let picture = place(&mut document, V1, 1, 0, 50);
    let mut curve = line(&[(0, 999), (6, 1000)], 7);
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 3,
        remainders: vec![2, 2],
    }));
    ramp(&mut document, picture, &curve);
    let before = shown(&document);
    assert_ne!(before[&(V1, 1)], before[&(V1, 2)]);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(1)).unwrap();
    });
    let after = shown(&document);
    assert_eq!(after[&(V1, 2)], before[&(V1, 2)]);
    assert_eq!(after, before);
}

#[test]
fn speed_prefix_opens_a_rounded_line_with_its_original_source_cut() {
    let mut document = mixed_rate_cut(Rational::new(30_000, 1001).unwrap(), 220, false);
    let before = document.clone();
    // Rounded positions saved at 30000/1001 fps on a 24 fps timeline.
    document.tracks[0].clips[0].time_remap = Some(Box::new(line(
        &[(-17, -1228), (79, 118_652), (177, 241_029)],
        160,
    )));
    let mut reopened: Document =
        serde_json::from_slice(&serde_json::to_vec(&document).unwrap()).unwrap();
    reopened.validate().unwrap();
    let poses = shown(&reopened);
    edit_speed_line(&mut reopened, |line| {
        line.add_point(TimeCode(20)).unwrap();
    });
    assert_eq!(shown(&reopened), poses);
    assert_eq!(
        reopened.tracks[0].clips[0].source_range,
        document.tracks[0].clips[0].source_range
    );
    let mut other_order = reopened.clone();
    remove_speed_point(&mut other_order, 79);
    assert_eq!(
        other_order.tracks[0].clips[0].source_range,
        document.tracks[0].clips[0].source_range
    );
    remove_speed_point(&mut other_order, 20);
    assert_eq!(other_order, before);
    remove_speed_point(&mut reopened, 20);
    assert_eq!(reopened, document);
    reopened.validate().unwrap();
    remove_speed_point(&mut reopened, 79);
    assert_eq!(reopened, before);
    document.tracks[0].clips[0]
        .time_remap
        .as_mut()
        .unwrap()
        .curve
        .keyframes[1]
        .value += 1;
    assert!(document.validate().is_err());
}

#[test]
fn speed_prefix_on_another_recording_rate_remains_exact_inside_the_ramp() {
    let mut document = project();
    document.fps = Rational::new(24, 1).unwrap();
    document.media_pool[0].fps = document.fps;
    document.media_pool[1].fps = Rational::new(25, 1).unwrap();
    let picture = place(&mut document, V1, 1, 0, 48);
    let sound = place(&mut document, A1, 2, 0, 50);
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    edit_speed_line(&mut document, |line| {
        line.ramp(TimeCode(25), 0, [8, 8, 8]).unwrap();
    });
    // The first four frames of slowing cover three original frames.
    // Source position 24 on the picture is exactly 25 on the sound.
    let after = shown(&document);
    assert_eq!(after[&(V1, 25)].1.frame, TimeCode(24));
    assert_eq!(after[&(A1, 25)].1.frame, TimeCode(25));
}

#[test]
fn speed_prefix_reversal_keeps_a_fractional_point_next_to_a_hold() {
    let mut curve = line(&[(0, 999), (6, 1000), (11, 4000)], 12);
    curve.curve.keyframes[1].interpolation = KeyframeInterpolation::Hold;
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 3,
        remainders: vec![2, 2, 0],
    }));
    curve.check().unwrap();
    let back = curve.mirrored().unwrap();
    back.check().unwrap();
    for at in 0..12 {
        assert_eq!(
            curve.position(TimeCode(at)),
            back.position(TimeCode(11 - at))
        );
    }
}

#[test]
fn speed_prefix_reduces_repeated_units_before_splitting_a_stretch() {
    let mut document = project();
    let picture = place(&mut document, V1, 1, 0, 50);
    let mut curve = line(&[(0, 0), (2, 1001)], 3);
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: u64::MAX,
        remainders: vec![u64::MAX / 3; 2],
    }));
    ramp(&mut document, picture, &curve);
    let before = shown(&document);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(1)).unwrap();
    });
    assert_eq!(shown(&document), before);
    let stored = document.clip(picture).unwrap().time_remap.as_ref().unwrap();
    let parts = stored.fractions.as_ref().unwrap();
    assert_eq!(parts.divisor, 6);
    assert_eq!(parts.remainders, [2, 5, 2]);
}

#[test]
fn speed_prefix_inserting_into_a_rounded_file_keeps_the_visible_line() {
    let mut document = project();
    document.fps = Rational::new(24_000, 1001).unwrap();
    document.media_pool[0].fps = Rational::new(5, 1).unwrap();
    place(&mut document, V1, 1, 0, 100);
    let old = line(
        &[(-1, -208), (387, 80_706), (409, 85_294), (960, 200_200)],
        959,
    );
    document.tracks[0].clips[0].time_remap = Some(Box::new(old));
    document.validate().unwrap();
    let before = shown(&document);
    assert_eq!(before[&(V1, 398)].1.frame, TimeCode(83));
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(400)).unwrap();
    });
    let after = shown(&document);
    assert_eq!(after[&(V1, 398)], before[&(V1, 398)]);
    assert_eq!(after, before);
}

#[test]
fn speed_prefix_a_new_point_does_not_round_up_an_existing_straight_segment() {
    let mut document = project();
    let picture = place(&mut document, V1, 1, 0, 50);
    let curve = line(&[(0, 999), (6, 1001)], 7);
    ramp(&mut document, picture, &curve);
    let before = shown(&document);
    assert_eq!(before[&(V1, 2)].1.frame, TimeCode(0));
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(2)).unwrap();
    });
    assert_eq!(shown(&document), before);
}

#[test]
fn speed_prefix_keeps_a_trimmed_point_that_only_differs_below_one_thousandth() {
    let mut document = project();
    let picture = place(&mut document, V1, 1, 0, 50);
    let mut curve = line(&[(-1, 999), (5, 1001)], 6);
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 3,
        remainders: vec![1, 1],
    }));
    ramp(&mut document, picture, &curve);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(0)).unwrap();
    });
    let stored = document.clip(picture).unwrap().time_remap.as_ref().unwrap();
    let first = stored.curve.keyframes[0];
    assert_eq!(first.at, TimeCode(-1));
    assert_eq!(stored.fractions.as_ref().unwrap().remainders, vec![1, 2, 1]);
}

#[test]
fn speed_prefix_freezing_a_fractional_final_frame_keeps_every_incoming_sample() {
    for (first, kind) in [
        (98_666, KeyframeInterpolation::EaseIn),
        (97_999, KeyframeInterpolation::Linear),
    ] {
        let mut document = project();
        document.media_pool[0].duration = TimeCode(100);
        let picture = place(&mut document, V1, 1, 0, 50);
        let mut curve = line(&[(0, first), (2, 100_000)], 3);
        curve.curve.keyframes[0].interpolation = kind;
        curve.fractions = Some(Box::new(TimeRemapFractions {
            divisor: 2,
            remainders: vec![1, 1],
        }));
        curve.sampling = FrameSampling::Blend;
        ramp(&mut document, picture, &curve);
        let before = shown(&document);
        assert_eq!(before[&(V1, 1)].1.frame, TimeCode(99));
        edit_speed_line(&mut document, |line| assert!(line.freeze(TimeCode(2), 30)));
        let after = shown(&document);
        assert_eq!(after.len(), 33);
        for at in 0..33 {
            assert_eq!(
                after[&(V1, at)],
                before[&(V1, at.min(2))],
                "{kind:?} at {at}"
            );
        }
    }
}

#[test]
fn speed_prefix_reversing_a_malformed_fraction_table_returns_an_error() {
    let mut curve = line(&[(0, 0), (3, 3000)], 4);
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 3,
        remainders: vec![1],
    }));
    assert!(curve.mirrored().is_err());
}

#[test]
fn speed_prefix_linked_recordings_cancel_shared_factors_before_combining_units() {
    let mut document = project();
    let picture = place(&mut document, V1, 1, 0, 50);
    let sound = place(&mut document, A1, 2, 0, 50);
    let mut curve = line(&[(0, 0), (2, 1001)], 3);
    curve.fractions = Some(Box::new(TimeRemapFractions {
        divisor: u64::MAX,
        remainders: vec![u64::MAX / 3; 2],
    }));
    for clip in [picture, sound] {
        ramp(&mut document, clip, &curve);
    }
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&document);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(1)).unwrap();
    });
    assert_eq!(shown(&document), before);
    for clip in [picture, sound] {
        let stored = document.clip(clip).unwrap().time_remap.as_ref().unwrap();
        let parts = stored.fractions.as_ref().unwrap();
        assert_eq!(parts.divisor, 6);
        assert_eq!(parts.remainders, vec![2, 5, 2]);
    }
}

#[test]
fn speed_prefix_a_late_recording_keeps_the_fraction_at_the_join() {
    for (picture_rate, sound_rate, unit, last, sound_start, sound_unit, sound_parts) in [
        (30, 30, u64::MAX, 1999, 999, 6, [5, 2]),
        (30, 60, u64::MAX, 1001, 1999, 5, [4, 4]),
        (30, 30, u64::MAX - 3, 1001, 1499, 10, [4, 9]),
    ] {
        let mut document = project();
        document.media_pool[0].fps = Rational::new(picture_rate, 1).unwrap();
        document.media_pool[1].fps = Rational::new(sound_rate, 1).unwrap();
        let picture = place(&mut document, V1, 1, 0, 50);
        let sound = place(&mut document, A1, 2, 1, 50);
        let mut master = line(&[(0, 0), (2, last)], 3);
        master.fractions = Some(Box::new(TimeRemapFractions {
            divisor: unit,
            remainders: vec![unit / 3; 2],
        }));
        let mut follower = line(
            &[
                (0, sound_start),
                (1, if sound_rate == 60 { 3000 } else { 1999 }),
            ],
            2,
        );
        follower.fractions = Some(Box::new(TimeRemapFractions {
            divisor: sound_unit,
            remainders: sound_parts.to_vec(),
        }));
        ramp(&mut document, picture, &master);
        ramp(&mut document, sound, &follower);
        apply(
            &mut document,
            &Operation::LinkClips {
                clips: vec![picture, sound],
            },
        );
        let before = shown(&document);
        edit_speed_line(&mut document, |line| {
            line.add_point(TimeCode(1)).unwrap();
        });
        assert_eq!(
            shown(&document),
            before,
            "sound at {sound_rate}, start {sound_start}"
        );
    }
}

#[test]
fn speed_prefix_the_sound_rate_cancels_the_fraction_at_a_late_start() {
    let mut document = project();
    document.media_pool[0].fps = Rational::new(30, 1).unwrap();
    let picture = place(&mut document, V1, 1, 0, 50);
    let sound = place(&mut document, A1, 2, 1, 50);
    // The overlap at frame 1 is 500½ plus the shared offset. The offset
    // cancels and the sound has two frames to the picture's one.
    let mut master = line(&[(0, 0), (4, 2002)], 5);
    master.fractions = Some(Box::new(TimeRemapFractions {
        divisor: u64::MAX,
        remainders: vec![1; 2],
    }));
    let follower = line(&[(0, 1001), (3, 4004)], 4);
    ramp(&mut document, picture, &master);
    ramp(&mut document, sound, &follower);
    apply(
        &mut document,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&document);
    edit_speed_line(&mut document, |line| {
        line.add_point(TimeCode(2)).unwrap();
    });
    assert_eq!(shown(&document), before);
    let after = document.clip(sound).unwrap().time_remap.as_ref().unwrap();
    for local in 0..4 {
        assert_eq!(after.position(TimeCode(local)), 1001 * (local + 1));
    }
}

#[test]
fn a_cut_in_a_reversed_or_frozen_parent_keeps_the_right_half_with_its_child() {
    for points in [vec![(0, 90000), (59, 31000)], vec![(0, 47000)]] {
        let mut doc = project();
        doc.tracks[1].kind = TrackKind::Video;
        let parent = place(&mut doc, V1, 1, 10, 60);
        let child = place(&mut doc, A1, 2, 10, 60);
        ramp(&mut doc, parent, &line(&points, 60));
        apply(
            &mut doc,
            &Operation::SetClipParent {
                clip: child,
                parent: Some(parent),
                keep_at: None,
                offset: None,
            },
        );
        let right = doc.next_clip_id().unwrap();
        apply(
            &mut doc,
            &Operation::SplitClip {
                clip: parent,
                at: TimeCode(31),
            },
        );
        let later = doc.next_clip_id().unwrap();
        apply(
            &mut doc,
            &Operation::SplitClip {
                clip: child,
                at: TimeCode(31),
            },
        );
        assert_eq!(doc.clip(later).unwrap().parent_clip(), Some(right));
        apply(&mut doc, &Operation::DeleteClip { clip: parent });
        assert_eq!(doc.clip(child).unwrap().parent_clip(), Some(right));
    }
}

#[test]
fn matching_source_edges_do_not_join_two_different_speed_curves() {
    let mut doc = project();
    doc.tracks[1].kind = TrackKind::Video;
    let parent = place(&mut doc, V1, 1, 10, 30);
    let other = place(&mut doc, V1, 1, 40, 30);
    let child = place(&mut doc, A1, 2, 10, 60);
    ramp(&mut doc, parent, &line(&[(0, 0), (29, 29000)], 30));
    ramp(&mut doc, other, &line(&[(0, 30000), (29, 88000)], 30));
    assert_eq!(
        doc.clip(parent).unwrap().source_range.end,
        doc.clip(other).unwrap().source_range.start
    );
    apply(
        &mut doc,
        &Operation::SetClipParent {
            clip: child,
            parent: Some(parent),
            keep_at: None,
            offset: None,
        },
    );
    let before = doc.clone();
    assert!(matches!(
        Operation::DeleteClip { clip: parent }.apply(&mut doc),
        Err(OpError::MissingClipParent { .. })
    ));
    assert_eq!(doc, before);
}

#[test]
fn a_parent_keeps_time_with_a_cut_child_until_the_cut_piece_moves() {
    // Reverse, freeze, and a turn that makes the two halves show the same
    // source frames. A source range alone cannot identify which part moved.
    for keys in [
        vec![(0, 90_000), (59, 31_000)],
        vec![(0, 47_000)],
        vec![(0, 0), (29, 58_000), (30, 58_000), (59, 0)],
    ] {
        let mut start = project();
        start.tracks[1].kind = TrackKind::Video;
        let parent = place(&mut start, V1, 1, 0, 100);
        let child = place(&mut start, A1, 2, 0, 60);
        ramp(&mut start, child, &line(&keys, 60));
        apply(
            &mut start,
            &Operation::AddEffect {
                clip: parent,
                effect: Effect {
                    id: EffectId(1),
                    name: "transform".into(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::from([(
                        "x_percent".into(),
                        line(&[(0, 0), (99, 99)], 100).curve,
                    )]),
                    enabled: true,
                    enabled_curve: None,
                },
            },
        );
        apply(
            &mut start,
            &Operation::SetClipParent {
                clip: child,
                parent: Some(parent),
                keep_at: None,
                offset: None,
            },
        );
        if keys.len() == 1 {
            check_held_key_and_trim(&start, child);
        }
        let mut split = start.clone();
        let right = split.next_clip_id().unwrap();
        apply(
            &mut split,
            &Operation::SplitClip {
                clip: child,
                at: TimeCode(30),
            },
        );
        assert!(slipped_layers(&start, &split).is_empty(), "{keys:?}");
        apply(
            &mut split,
            &Operation::MoveClip {
                clip: right,
                to_track: A1,
                to: TimeCode(31),
            },
        );
        assert_eq!(slipped_layers(&start, &split), [right], "{keys:?}");
        let mut trimmed = start.clone();
        apply(
            &mut trimmed,
            &Operation::TrimRemappedClip {
                clip: child,
                start: TimeCode(10),
                end: TimeCode(50),
            },
        );
        assert!(slipped_layers(&start, &trimmed).is_empty(), "{keys:?}");
        assert!(
            CarriedLayers::between(&start, &trimmed).moved.is_empty(),
            "{keys:?}"
        );
    }
}

fn check_held_key_and_trim(start: &Document, child: ClipId) {
    let mut rebased = start.clone();
    apply(
        &mut rebased,
        &Operation::TrimRemappedClip {
            clip: child,
            start: TimeCode(10),
            end: TimeCode(70),
        },
    );
    assert_eq!(rebased.clip(child).unwrap().timeline_start, TimeCode(10));
    assert!(slipped_layers(start, &rebased).is_empty());
    assert!(CarriedLayers::between(start, &rebased).moved.is_empty());
    let mut held = start.clone();
    ramp(&mut held, child, &line(&[(59, 47_000)], 60));
    assert_eq!(shown(start), shown(&held));
    assert!(
        slipped_layers(start, &held).is_empty(),
        "changing where the hold is written did not move it"
    );
    assert!(CarriedLayers::between(start, &held).moved.is_empty());
    apply(
        &mut held,
        &Operation::MoveClip {
            clip: child,
            to_track: A1,
            to: TimeCode(1),
        },
    );
    assert_eq!(slipped_layers(start, &held), [child]);
}

#[test]
fn overwriting_two_identical_freezes_keeps_the_second_tail_in_time_with_its_parent() {
    for both in [true, false] {
        check_overwritten_tail(both, 120, 91);
    }
}

#[test]
fn a_moved_freeze_can_land_on_the_other_recordings_old_position() {
    check_overwritten_tail(false, 120, 30);
}

#[test]
fn a_frozen_tail_moving_after_its_parent_stops_stays_in_step() {
    check_overwritten_tail(true, 90, 91);
}

fn two_frozen_children(both: bool, last_motion: i64) -> (Document, ClipId, [ClipId; 2]) {
    let mut before = project();
    before.tracks[1].kind = TrackKind::Video;
    let parent = place(&mut before, V1, 1, 0, 121);
    apply(
        &mut before,
        &Operation::AddEffect {
            clip: parent,
            effect: Effect {
                id: EffectId(1),
                name: "transform".into(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "x_percent".into(),
                    line(&[(0, 0), (last_motion, 90)], 121).curve,
                )]),
                enabled: true,
                enabled_curve: None,
            },
        },
    );
    for at in [0, 60] {
        let child = place(&mut before, A1, 2, at, 60);
        ramp(&mut before, child, &line(&[(0, 47_000)], 60));
        if at == 0 && !both {
            continue;
        }
        apply(
            &mut before,
            &Operation::SetClipParent {
                clip: child,
                parent: Some(parent),
                keep_at: None,
                offset: None,
            },
        );
    }
    let children = [0, 1].map(|index| before.tracks[1].clips[index].id);
    (before, parent, children)
}

#[test]
fn a_frozen_tail_still_belongs_to_the_first_freeze_after_it_moves_past_the_second() {
    let (before, _, [first, second]) = two_frozen_children(true, 90);
    let mut split = before.clone();
    let tail = split.next_clip_id().unwrap();
    apply(
        &mut split,
        &Operation::SplitClip {
            clip: first,
            at: TimeCode(30),
        },
    );
    apply(
        &mut split,
        &Operation::TrimRemappedClip {
            clip: second,
            start: TimeCode(0),
            end: TimeCode(20),
        },
    );
    assert!(slipped_layers(&before, &split).is_empty());
    for at in [91, 90] {
        let mut after = split.clone();
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: tail,
                to_track: A1,
                to: TimeCode(at),
            },
        );
        // The first 30 frames still meet the tail exactly. The second
        // freeze lost its last 40 and cannot complete that cut.
        assert_eq!(slipped_layers(&before, &after), [tail], "at {at}");
    }
}

#[test]
fn a_frozen_tail_keeps_its_origin_when_the_other_parent_piece_takes_over() {
    for has_effect in [true, false] {
        let (mut before, parent, children @ [first, second]) = two_frozen_children(true, 90);
        distinguish_freezes(&mut before, parent, children, true);
        if has_effect {
            distinguish_freezes(&mut before, parent, children, false);
        }
        let right = before.clip(second).unwrap().parent_clip().unwrap();
        let mut after = before.clone();
        let tail = after.next_clip_id().unwrap();
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: first,
                at: TimeCode(30),
            },
        );
        apply(
            &mut after,
            &Operation::TrimRemappedClip {
                clip: second,
                start: TimeCode::ZERO,
                end: TimeCode(20),
            },
        );
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: tail,
                to_track: A1,
                to: TimeCode(91),
            },
        );
        assert_eq!(slipped_layers(&before, &after), [tail]);
        apply(&mut after, &Operation::DeleteClip { clip: parent });
        assert!(after.clip(parent).is_none());
        for id in [first, second, tail] {
            assert_eq!(after.clip(id).unwrap().parent_clip(), Some(right));
        }
        assert_eq!(
            slipped_layers(&before, &after),
            [tail],
            "effect {has_effect}"
        );
    }
}

#[test]
fn a_frozen_tail_still_follows_the_far_end_when_the_left_parent_is_removed() {
    check_middle_heir(true);
}

#[test]
fn a_frozen_tail_still_follows_the_near_end_when_the_right_parent_is_removed() {
    check_middle_heir(false);
}

fn check_middle_heir(delete_left: bool) {
    let (mut before, left, children @ [first, second]) = two_frozen_children(true, 90);
    distinguish_freezes(&mut before, left, children, true);
    let right = before.clip(second).unwrap().parent_clip().unwrap();
    let middle = before.next_clip_id().unwrap();
    apply(
        &mut before,
        &Operation::SplitClip {
            clip: left,
            at: TimeCode(40),
        },
    );
    assert_eq!(before.clip(first).unwrap().parent_clip(), Some(left));
    assert_eq!(before.clip(second).unwrap().parent_clip(), Some(right));

    let mut after = before.clone();
    let tail = after.next_clip_id().unwrap();
    let trim = |clip, end| Operation::TrimRemappedClip {
        clip,
        start: TimeCode::ZERO,
        end: TimeCode(end),
    };
    let (removed, inherited, kept) = if delete_left {
        apply(&mut after, &trim(first, 30));
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: second,
                at: TimeCode(90),
            },
        );
        apply(&mut after, &trim(second, 20));
        (left, first, right)
    } else {
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: first,
                at: TimeCode(30),
            },
        );
        apply(&mut after, &trim(second, 30));
        (right, second, left)
    };
    apply(
        &mut after,
        &Operation::MoveClip {
            clip: tail,
            to_track: A1,
            to: TimeCode(91),
        },
    );
    let expected = if delete_left { vec![] } else { vec![tail] };
    assert_eq!(slipped_layers(&before, &after), expected);

    apply(&mut after, &Operation::DeleteClip { clip: removed });
    assert_eq!(after.clip(inherited).unwrap().parent_clip(), Some(middle));
    assert_eq!(after.clip(tail).unwrap().parent_clip(), Some(kept));
    assert_eq!(slipped_layers(&before, &after), expected);
}

#[test]
fn a_frozen_tail_can_change_parents_again_at_a_join_after_a_handover() {
    // Moving this tail slips it from the moving part of its parent
    // onto the still part. A cut at 30 puts it on the same parent as
    // its sibling, before either moves.
    for keep_stationary_tail in [false, true] {
        let (mut before, left, children @ [first, second]) = two_frozen_children(true, 90);
        distinguish_freezes(&mut before, left, children, false);
        let right = before.next_clip_id().unwrap();
        apply(
            &mut before,
            &Operation::SplitClip {
                clip: left,
                at: TimeCode(30),
            },
        );
        let middle = before.next_clip_id().unwrap();
        apply(
            &mut before,
            &Operation::SplitClip {
                clip: left,
                at: TimeCode(20),
            },
        );
        let trim = |clip, end| Operation::TrimRemappedClip {
            clip,
            start: TimeCode::ZERO,
            end: TimeCode(end),
        };
        if keep_stationary_tail {
            apply(&mut before, &trim(first, 50));
        }

        let mut after = before.clone();
        apply(&mut after, &Operation::DeleteClip { clip: left });
        assert_eq!(after.clip(first).unwrap().parent_clip(), Some(middle));
        let tail = after.next_clip_id().unwrap();
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: first,
                at: TimeCode(30),
            },
        );
        assert_eq!(after.clip(tail).unwrap().parent_clip(), Some(right));
        assert_eq!(after.clip(second).unwrap().parent_clip(), Some(right));
        let to = if keep_stationary_tail {
            apply(&mut after, &trim(first, 20));
            apply(
                &mut after,
                &Operation::SplitClip {
                    clip: second,
                    at: TimeCode(90),
                },
            );
            TimeCode(155)
        } else {
            apply(&mut after, &trim(second, 20));
            TimeCode(91)
        };
        assert!(slipped_layers(&before, &after).is_empty());
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: tail,
                to_track: A1,
                to,
            },
        );
        assert_eq!(
            slipped_layers(&before, &after),
            [tail],
            "stationary tail {keep_stationary_tail}"
        );
    }
}

#[test]
fn a_frozen_tail_does_not_cross_a_gap_when_its_sibling_inherits_the_left_parent() {
    check_parent_gap(false, false);
}

#[test]
fn a_frozen_tail_does_not_cross_a_gap_when_the_link_was_set_before_the_cut() {
    check_parent_gap(true, false);
}

#[test]
fn a_frozen_tail_can_reuse_the_id_of_a_deleted_parent() {
    check_parent_gap(true, true);
}

fn check_parent_gap(place_at_start: bool, reuse_id: bool) {
    let (mut before, parent, [first, second]) = two_frozen_children(true, 90);
    let move_to = |clip, to| Operation::MoveClip {
        clip,
        to_track: A1,
        to: TimeCode(to),
    };
    if place_at_start {
        apply(&mut before, &move_to(second, 70));
        apply(&mut before, &move_to(first, 10));
    }
    let right = before.next_clip_id().unwrap();
    for at in [30, 20, 10] {
        apply(
            &mut before,
            &Operation::SplitClip {
                clip: parent,
                at: TimeCode(at),
            },
        );
    }
    let remove = before.tracks[0].clips[1].id;
    if !reuse_id {
        place(&mut before, A1, 1, 200, 5);
    }
    if !place_at_start {
        apply(
            &mut before,
            &Operation::SetClipParent {
                clip: first,
                parent: Some(remove),
                keep_at: None,
                offset: None,
            },
        );
    }
    assert_eq!(before.clip(first).unwrap().parent_clip(), Some(remove));
    assert_eq!(before.clip(second).unwrap().parent_clip(), Some(right));

    let mut after = before.clone();
    apply(&mut after, &Operation::DeleteClip { clip: remove });
    assert_eq!(after.clip(first).unwrap().parent_clip(), Some(parent));

    let trim_to = |clip, end| Operation::TrimRemappedClip {
        clip,
        start: TimeCode::ZERO,
        end: TimeCode(end),
    };
    let cut = 30 - before.clip(first).unwrap().timeline_start.0;
    apply(&mut after, &trim_to(first, cut));
    let tail = after.next_clip_id().unwrap();
    assert_eq!(tail == remove, reuse_id);
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: second,
            at: TimeCode(90),
        },
    );
    apply(&mut after, &trim_to(second, cut - 10));
    apply(&mut after, &move_to(tail, 91));
    assert_eq!(after.clip(tail).unwrap().parent_clip(), Some(right));
    assert!(slipped_layers(&before, &after).is_empty());
    apply(&mut after, &move_to(tail, 89));
    assert_eq!(slipped_layers(&before, &after), [tail]);
}

#[test]
fn a_frozen_tail_can_follow_the_next_piece_of_an_already_cut_parent() {
    let (mut before, parent, [first, second]) = two_frozen_children(true, 120);
    let right = before.next_clip_id().unwrap();
    apply(
        &mut before,
        &Operation::SplitClip {
            clip: parent,
            at: TimeCode(30),
        },
    );
    assert_eq!(before.clip(first).unwrap().parent_clip(), Some(parent));
    assert_eq!(before.clip(second).unwrap().parent_clip(), Some(right));
    let a = place(&mut before, A1, 3, 120, 10);
    let b = place(&mut before, A1, 3, 130, 40);
    let mut after = before.clone();
    let tail = after.next_clip_id().unwrap();
    apply(
        &mut after,
        &Operation::OverwriteMove {
            moves: vec![
                ClipMove {
                    clip: a,
                    to_track: A1,
                    to: TimeCode(20),
                },
                ClipMove {
                    clip: b,
                    to_track: A1,
                    to: TimeCode(80),
                },
            ],
        },
    );
    let piece = after.clip(tail).unwrap();
    assert_eq!(piece.timeline_start, TimeCode(30));
    assert_eq!(piece.parent_clip(), Some(right));
    assert_eq!(
        piece.time_remap.as_deref(),
        Some(&line(&[(-30, 47_000)], 30))
    );
    assert!(slipped_layers(&before, &after).is_empty());
}

#[test]
fn overwriting_both_freezes_leaves_each_tail_on_its_own_parent_clock() {
    for (a, b, tails) in [
        (20..30, 90..120, vec![30]),
        (30..40, 80..90, vec![40, 90]),
        (20..30, 80..90, vec![30, 90]),
    ] {
        let (mut before, _, _) = two_frozen_children(true, 120);
        let first = place(&mut before, A1, 3, 120, a.end - a.start);
        let second = place(&mut before, A1, 3, 160, b.end - b.start);
        let mut after = before.clone();
        let moves = [(first, a.start), (second, b.start)]
            .map(|(clip, at)| ClipMove {
                clip,
                to_track: A1,
                to: TimeCode(at),
            })
            .to_vec();
        apply(&mut after, &Operation::OverwriteMove { moves });
        // Each of these pieces is new. None has moved against the parent.
        let starts = after.tracks[1]
            .clips
            .iter()
            .filter(|clip| before.clip(clip.id).is_none())
            .map(|clip| clip.timeline_start.0)
            .collect::<Vec<_>>();
        assert_eq!(starts, tails);
        assert_eq!(slipped_layers(&before, &after), [], "at {a:?} and {b:?}");
    }
}

#[test]
fn overwriting_the_middle_of_two_freezes_leaves_the_last_tail_on_its_parent_clock() {
    let (mut before, parent, _) = two_frozen_children(true, 120);
    let right = before.next_clip_id().unwrap();
    apply(
        &mut before,
        &Operation::SplitClip {
            clip: parent,
            at: TimeCode(60),
        },
    );
    let cover = place(&mut before, A1, 3, 120, 60);
    let mut after = before.clone();
    apply(
        &mut after,
        &Operation::OverwriteMove {
            moves: vec![ClipMove {
                clip: cover,
                to_track: A1,
                to: TimeCode(30),
            }],
        },
    );
    let tail = after.tracks[1]
        .clips
        .iter()
        .find(|clip| before.clip(clip.id).is_none())
        .unwrap()
        .id;
    assert_eq!(after.clip(tail).unwrap().timeline_start, TimeCode(90));
    assert_eq!(after.clip(tail).unwrap().parent_clip(), Some(right));
    assert!(slipped_layers(&before, &after).is_empty());
    apply(
        &mut after,
        &Operation::MoveClip {
            clip: tail,
            to_track: A1,
            to: TimeCode(91),
        },
    );
    assert_eq!(slipped_layers(&before, &after), [tail]);
}

#[test]
fn two_moved_tails_cannot_both_use_the_same_frames_of_a_freeze() {
    check_two_moved_tails(None);
}

#[test]
fn two_moved_tails_still_have_separate_origins_when_the_parent_was_already_split() {
    check_two_moved_tails(Some(true));
}

#[test]
fn two_moved_tails_still_have_separate_origins_when_the_parent_is_split_later() {
    check_two_moved_tails(Some(false));
}

#[test]
fn two_moved_tails_keep_their_origins_when_a_child_on_the_same_track_is_cut() {
    check_nested_freeze(false);
}

#[test]
fn a_frozen_tail_can_reuse_an_id_while_its_own_child_is_being_cut() {
    check_nested_freeze(true);
}

fn check_nested_freeze(reuse_id: bool) {
    let (mut before, _, [first, _]) = two_frozen_children(true, 90);
    apply(
        &mut before,
        &Operation::TrimRemappedClip {
            clip: first,
            start: TimeCode(0),
            end: TimeCode(50),
        },
    );
    let cover = place(&mut before, A1, 3, 155, 10);
    let child = place(&mut before, A1, 2, 180, 20);
    ramp(&mut before, child, &line(&[(0, 50_000)], 20));
    apply(
        &mut before,
        &Operation::SetClipParent {
            clip: child,
            parent: Some(first),
            keep_at: None,
            offset: None,
        },
    );
    let removed = reuse_id.then(|| place(&mut before, V1, 1, 200, 10));
    let mut after = before.clone();
    if let Some(clip) = removed {
        apply(&mut after, &Operation::DeleteClip { clip });
        assert_eq!(after.next_clip_id().unwrap(), clip);
    }
    let short = after.next_clip_id().unwrap();
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: first,
            at: TimeCode(30),
        },
    );
    apply(
        &mut after,
        &Operation::OverwriteMove {
            moves: [(cover, 80), (short, 155)]
                .map(|(clip, at)| ClipMove {
                    clip,
                    to_track: A1,
                    to: TimeCode(at),
                })
                .to_vec(),
        },
    );
    assert_eq!(slipped_layers(&before, &after), [short]);
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: first,
            at: TimeCode(20),
        },
    );
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: child,
            at: TimeCode(190),
        },
    );
    assert_eq!(slipped_layers(&before, &after), [short]);
}

// The same parent can keep its transform and children even when
// its recording, timing and track have all changed.
fn retime_replacement_on_another_track(doc: &mut Document, parent: ClipId) {
    let track = Track {
        id: TrackId(3),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    apply(doc, &Operation::AddTrack { track });
    apply(
        doc,
        &Operation::ReplaceClip {
            clip: parent,
            asset: AssetId(3),
            source: TimeCode(0)..TimeCode(242),
        },
    );
    apply(
        doc,
        &Operation::MoveClip {
            clip: parent,
            to_track: TrackId(3),
            to: TimeCode::ZERO,
        },
    );
    ramp(doc, parent, &line(&[(0, 0), (120, 120_000)], 121));
}

fn check_two_moved_tails(split_before: Option<bool>) {
    let (mut before, parent, [first, _]) = two_frozen_children(true, 90);
    let split = Operation::SplitClip {
        clip: parent,
        at: TimeCode(90),
    };
    if split_before == Some(true) {
        apply(&mut before, &split);
    }
    apply(
        &mut before,
        &Operation::TrimRemappedClip {
            clip: first,
            start: TimeCode(0),
            end: TimeCode(50),
        },
    );
    let cover = place(&mut before, A1, 3, 155, 10);
    for first_at in [120, 155] {
        let mut after = before.clone();
        let short = after.next_clip_id().unwrap();
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: first,
                at: TimeCode(30),
            },
        );
        let long = after.next_clip_id().unwrap();
        let moves = [(cover, 80), (short, first_at)]
            .map(|(clip, at)| ClipMove {
                clip,
                to_track: A1,
                to: TimeCode(at),
            })
            .to_vec();
        apply(&mut after, &Operation::OverwriteMove { moves });
        if split_before == Some(false) {
            apply(&mut after, &split);
        }
        if split_before.is_some() {
            assert_ne!(after.clip(long).unwrap().parent_clip().unwrap(), parent);
        }
        // The 30-frame tail can only be from the second freeze. The
        // shorter tail shows some of those very same source positions.
        for (id, duration) in [(short, 20), (long, 30)] {
            assert_eq!(
                after.clip(id).unwrap().time_remap.as_deref(),
                Some(&line(&[(-30, 47_000)], duration))
            );
        }
        for at in 90..=91.min(first_at - 30) {
            if at == 91 {
                apply(
                    &mut after,
                    &Operation::MoveClip {
                        clip: long,
                        to_track: A1,
                        to: TimeCode(at),
                    },
                );
            }
            assert_eq!(
                slipped_layers(&before, &after),
                [short],
                "at {at} and {first_at}"
            );
            if split_before.is_none() {
                let mut replaced = after.clone();
                retime_replacement_on_another_track(&mut replaced, parent);
                assert_eq!(replaced.clip(long).unwrap().parent_clip(), Some(parent));
                assert_eq!(
                    slipped_layers(&before, &replaced),
                    [short],
                    "replacement at {at} and {first_at}"
                );
            }
        }
    }
}

#[test]
fn a_frozen_tail_cannot_borrow_the_frames_of_a_stationary_longer_cut() {
    check_stationary_claim(FrozenEdit::TrimFirst);
}

#[test]
fn a_frozen_tail_still_belongs_to_a_moved_pair_after_the_pair_is_split() {
    check_stationary_claim(FrozenEdit::SplitMovedTail);
}

#[test]
fn a_frozen_tail_keeps_its_own_clock_when_the_parent_was_split_between_siblings() {
    check_stationary_claim(FrozenEdit::SplitParent);
}

#[test]
fn a_frozen_tail_cannot_borrow_stationary_frames_after_a_parent_handover() {
    check_stationary_claim(FrozenEdit::RemoveLeftParent);
}

#[derive(Clone, Copy)]
enum FrozenEdit {
    TrimFirst,
    SplitMovedTail,
    SplitParent,
    RemoveLeftParent,
}

fn check_stationary_claim(edit: FrozenEdit) {
    let move_pair = matches!(edit, FrozenEdit::SplitMovedTail);
    let hand_over = matches!(edit, FrozenEdit::RemoveLeftParent);
    let split_parent = hand_over || matches!(edit, FrozenEdit::SplitParent);
    let (mut before, parent, children @ [first, second]) = two_frozen_children(true, 90);
    if !move_pair {
        distinguish_freezes(&mut before, parent, children, split_parent);
    }
    if hand_over {
        distinguish_freezes(&mut before, parent, children, false);
    }
    let trim = |end| Operation::TrimRemappedClip {
        clip: first,
        start: TimeCode::ZERO,
        end: TimeCode(end),
    };
    apply(&mut before, &trim(50));
    let mut after = before.clone();
    let moved = after.next_clip_id().unwrap();
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: first,
            at: TimeCode(if move_pair { 20 } else { 30 }),
        },
    );
    apply(
        &mut after,
        &Operation::MoveClip {
            clip: moved,
            to_track: A1,
            to: TimeCode(if move_pair { 145 } else { 155 }),
        },
    );
    let mut warned = vec![moved];
    if move_pair {
        warned.push(after.next_clip_id().unwrap());
        apply(
            &mut after,
            &Operation::SplitClip {
                clip: moved,
                at: TimeCode(155),
            },
        );
    } else {
        apply(&mut after, &trim(20));
    }
    let stationary = after.next_clip_id().unwrap();
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: second,
            at: TimeCode(90),
        },
    );
    for (id, duration, at) in [(stationary, 30, 90), (*warned.last().unwrap(), 20, 155)] {
        let piece = after.clip(id).unwrap();
        assert_eq!(piece.timeline_start, TimeCode(at));
        assert_eq!(
            piece.time_remap.as_deref(),
            Some(&line(&[(-30, 47_000)], duration))
        );
    }
    if hand_over {
        let right = before.clip(second).unwrap().parent_clip().unwrap();
        assert_eq!(after.clip(moved).unwrap().parent_clip(), Some(parent));
        apply(&mut after, &Operation::DeleteClip { clip: parent });
        assert_eq!(after.clip(moved).unwrap().parent_clip(), Some(right));
        assert_eq!(after.clip(stationary).unwrap().parent_clip(), Some(right));
    }
    assert_eq!(slipped_layers(&before, &after), warned);
    // A one-frame move of the long tail is still on the flat part of
    // the parent's motion. Both pieces must keep their own clocks.
    apply(
        &mut after,
        &Operation::MoveClip {
            clip: stationary,
            to_track: A1,
            to: TimeCode(91),
        },
    );
    assert_eq!(slipped_layers(&before, &after), warned);
}

fn distinguish_freezes(
    before: &mut Document,
    parent: ClipId,
    [first, second]: [ClipId; 2],
    split_parent: bool,
) {
    if split_parent {
        apply(
            before,
            &Operation::SplitClip {
                clip: parent,
                at: TimeCode(60),
            },
        );
        assert_ne!(
            before.clip(first).unwrap().parent_clip(),
            before.clip(second).unwrap().parent_clip()
        );
    } else {
        apply(
            before,
            &Operation::AddEffect {
                clip: first,
                effect: Effect {
                    id: EffectId(2),
                    name: "transform".into(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::new(),
                    enabled: true,
                    enabled_curve: None,
                },
            },
        );
    }
}

#[test]
fn a_frozen_tail_moved_farther_than_a_copy_keeps_its_original_effects() {
    check_distant_tail(false);
}

#[test]
fn a_frozen_tail_moved_farther_than_a_copy_keeps_its_piece_of_a_split_parent() {
    check_distant_tail(true);
}

fn check_distant_tail(split_parent: bool) {
    let (mut before, parent, children @ [first, second]) = two_frozen_children(true, 90);
    distinguish_freezes(&mut before, parent, children, split_parent);
    let trim = |clip, end| Operation::TrimRemappedClip {
        clip,
        start: TimeCode::ZERO,
        end: TimeCode(end),
    };
    apply(&mut before, &trim(first, 50));
    let (mut after, tail) = copy_and_trim_second_tail(&before, children, 155, true);
    let original = before.clip(second).unwrap();
    for at in [185, 190, 30] {
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: tail,
                to_track: A1,
                to: TimeCode(at),
            },
        );
        let moved = after.clip(tail).unwrap();
        assert_eq!(moved.parent, original.parent);
        assert_eq!(moved.effects, original.effects);
        let expected = if at < 90 { vec![tail] } else { vec![] };
        assert_eq!(slipped_layers(&before, &after), expected, "moved to {at}");
    }
}
#[test]
fn a_frozen_tail_keeps_the_effect_keys_shifted_by_its_cut() {
    let (mut before, _, children @ [first, second]) = two_frozen_children(true, 90);
    // Both use the same effect and values. Only the key times differ.
    for (clip, at) in [(first, 0), (second, 30)] {
        apply(
            &mut before,
            &Operation::AddEffect {
                clip,
                effect: Effect {
                    id: EffectId(2),
                    name: "transform".into(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::from([(
                        "y_percent".into(),
                        line(&[(at, 0), (at + 10, 30)], 60).curve,
                    )]),
                    enabled: true,
                    enabled_curve: None,
                },
            },
        );
    }
    apply(
        &mut before,
        &Operation::TrimRemappedClip {
            clip: first,
            start: TimeCode::ZERO,
            end: TimeCode(50),
        },
    );
    let (mut after, tail) = copy_and_trim_second_tail(&before, children, 155, true);
    let keys = &after.clip(tail).unwrap().effects[0].keyframes["y_percent"].keyframes;
    assert_eq!([keys[0].at, keys[1].at], [TimeCode(0), TimeCode(10)]);
    for (at, expected) in [(185, vec![]), (30, vec![tail])] {
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: tail,
                to_track: A1,
                to: TimeCode(at),
            },
        );
        assert_eq!(slipped_layers(&before, &after), expected, "moved to {at}");
    }
}

fn copy_and_trim_second_tail(
    before: &Document,
    [first, second]: [ClipId; 2],
    start: i64,
    linked: bool,
) -> (Document, ClipId) {
    let mut after = before.clone();
    apply(
        &mut after,
        &Operation::TrimRemappedClip {
            clip: first,
            start: TimeCode(0),
            end: TimeCode(20),
        },
    );
    let tail = after.next_clip_id().unwrap();
    apply(
        &mut after,
        &Operation::SplitClip {
            clip: second,
            at: TimeCode(90),
        },
    );
    let mut copy = after.clip(tail).unwrap().clone();
    copy.id = after.next_clip_id().unwrap();
    copy.timeline_start = TimeCode(start);
    if !linked {
        copy.parent = None;
    }
    let pasted = copy.id;
    apply(
        &mut after,
        &Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: A1,
                clip: copy,
            }],
            remove: Vec::new(),
        },
    );
    apply(
        &mut after,
        &Operation::TrimRemappedClip {
            clip: tail,
            start: TimeCode(0),
            end: TimeCode(20),
        },
    );
    for (id, duration) in [(tail, 20), (pasted, 30)] {
        assert_eq!(
            after.clip(id).unwrap().time_remap.as_deref(),
            Some(&line(&[(-30, 47_000)], duration))
        );
    }
    (after, tail)
}

#[test]
fn copying_a_frozen_tail_does_not_move_the_original_away_from_its_parent() {
    let (mut before, _, [first, second]) = two_frozen_children(true, 90);
    apply(
        &mut before,
        &Operation::TrimRemappedClip {
            clip: first,
            start: TimeCode(0),
            end: TimeCode(50),
        },
    );
    for (start, linked) in [(30, false), (30, true), (155, false), (155, true)] {
        let (mut after, tail) = copy_and_trim_second_tail(&before, [first, second], start, linked);
        assert_eq!(after.clip(tail).unwrap().timeline_start, TimeCode(90));
        let parent = before.clip(second).unwrap().parent_clip().unwrap();
        assert_eq!(after.clip(tail).unwrap().parent_clip(), Some(parent));
        assert!(
            !slipped_layers(&before, &after).contains(&tail),
            "copy at {start}, linked {linked}"
        );
        if linked && start == 155 {
            apply(
                &mut after,
                &Operation::SplitClip {
                    clip: parent,
                    at: TimeCode(90),
                },
            );
            apply(
                &mut after,
                &Operation::MoveClip {
                    clip: tail,
                    to_track: A1,
                    to: TimeCode(91),
                },
            );
            assert!(
                !slipped_layers(&before, &after).contains(&tail),
                "a one-frame move after the parent stops"
            );
        }
    }
}

fn check_overwritten_tail(both: bool, last_motion: i64, moved_to: i64) {
    let (mut before, parent, _) = two_frozen_children(both, last_motion);
    let cover = place(&mut before, A1, 3, 120, 70);
    let mut after = before.clone();
    apply(
        &mut after,
        &Operation::OverwriteMove {
            moves: vec![ClipMove {
                clip: cover,
                to_track: A1,
                to: TimeCode(20),
            }],
        },
    );

    // Both freezes match the shifted key, but only the second had it at timeline frame 60.
    let tail = after.tracks[1]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == TimeCode(90))
        .unwrap();
    assert_eq!(tail.parent_clip(), Some(parent));
    assert_eq!(
        tail.time_remap.as_deref(),
        Some(&line(&[(-30, 47_000)], 30))
    );
    let tail = tail.id;
    assert!(before.clip(tail).is_none());
    assert!(slipped_layers(&before, &after).is_empty());
    if moved_to < 90 {
        apply(
            &mut after,
            &Operation::MoveClip {
                clip: cover,
                to_track: A1,
                to: TimeCode(120),
            },
        );
    }
    apply(
        &mut after,
        &Operation::MoveClip {
            clip: tail,
            to_track: A1,
            to: TimeCode(moved_to),
        },
    );
    if last_motion <= 90 && moved_to >= last_motion {
        assert!(slipped_layers(&before, &after).is_empty());
    } else {
        assert_eq!(slipped_layers(&before, &after), [tail]);
    }
}

#[test]
fn speed_prefix_exact_clock_keeps_the_unseen_end_of_linked_sound() {
    let mut doc = project();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[1].fps = Rational::new(50, 1).unwrap();
    let picture = place(&mut doc, V1, 1, 0, 3);
    let sound = place(&mut doc, A1, 2, 0, 5);
    let mut master = line(&[(-1, -1000), (6, 6000)], 6);
    master.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 50,
        remainders: vec![1, 1],
    }));
    ramp(&mut doc, picture, &master);
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&doc);
    for point in [2, 4] {
        edit_speed_line(&mut doc, |line| {
            line.add_point(TimeCode(point)).unwrap();
        });
        assert_eq!(shown(&doc), before);
        assert_eq!(
            doc.clip(sound).unwrap().source_range,
            TimeCode(0)..TimeCode(10)
        );
    }
}

#[test]
fn speed_prefix_equal_fractional_origins_cancel_before_storing_sound_positions() {
    let mut doc = project();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[1].fps = doc.fps;
    let picture = place(&mut doc, V1, 1, 0, 5);
    let sound = place(&mut doc, A1, 2, 1, 5);
    for (clip, start, len) in [(picture, 0, 5), (sound, -1, 4)] {
        let mut remap = line(&[(start, 0), (start + 4, 2002)], len);
        remap.fractions = Some(Box::new(TimeRemapFractions {
            divisor: u64::MAX,
            remainders: vec![1; 2],
        }));
        ramp(&mut doc, clip, &remap);
    }
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&doc);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(2)).unwrap();
    });
    assert_eq!(shown(&doc), before);
    let curve = doc.clip(sound).unwrap().time_remap.as_ref().unwrap();
    assert_eq!(
        curve
            .curve
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
        [(-1, 0), (1, 1001), (3, 2002)]
    );
    assert_eq!(
        curve.fractions.as_deref(),
        Some(&TimeRemapFractions {
            divisor: u64::MAX,
            remainders: vec![1; 3]
        })
    );
}

#[test]
fn speed_prefix_the_linked_recording_keeps_its_saved_rounded_positions() {
    let mut doc = project();
    doc.fps = Rational::new(24000, 1001).unwrap();
    for asset in &mut doc.media_pool {
        asset.fps = Rational::new(5, 1).unwrap();
    }
    let picture = place(&mut doc, V1, 1, 0, 100);
    let sound = place(&mut doc, A1, 2, 0, 100);
    let mut exact = line(&[(-1, -209), (23, 4796), (959, 199_991)], 959);
    exact.fractions = Some(Box::new(TimeRemapFractions {
        divisor: 24,
        remainders: vec![11; 3],
    }));
    ramp(&mut doc, picture, &exact);
    let rounded = line(&[(-1, -208), (23, 4797), (959, 199_992)], 959);
    ramp(&mut doc, sound, &rounded);
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let original = doc.clone();
    let before = shown(&doc);
    assert_ne!(before[&(A1, 398)].1, before[&(V1, 398)].1);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(400)).unwrap();
    });
    let after = shown(&doc);
    assert_eq!(after[&(A1, 398)], before[&(A1, 398)]);
    assert_eq!(after, before);
    let audio = &doc
        .clip(sound)
        .unwrap()
        .time_remap
        .as_ref()
        .unwrap()
        .curve
        .keyframes;
    assert!(audio.iter().any(|key| key.at == TimeCode(400)));
    remove_speed_point(&mut doc, 400);
    assert_eq!(doc, original);
}

#[test]
fn speed_prefix_a_faster_linked_recording_cancels_fractional_origins_after_conversion() {
    let mut doc = project();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[1].fps = Rational::new(90, 1).unwrap();
    let picture = place(&mut doc, V1, 1, 0, 5);
    let sound = place(&mut doc, A1, 2, 1, 10);
    for (clip, start, len, end) in [(picture, 0, 5, 2002), (sound, -1, 4, 6006)] {
        let mut remap = line(&[(start, 0), (start + 4, end)], len);
        remap.fractions = Some(Box::new(TimeRemapFractions {
            divisor: u64::MAX,
            remainders: vec![1; 2],
        }));
        ramp(&mut doc, clip, &remap);
    }
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&doc);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(2)).unwrap();
    });
    assert_eq!(shown(&doc), before);
    let curve = doc.clip(sound).unwrap().time_remap.as_ref().unwrap();
    assert_eq!(
        curve
            .curve
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
        [(-1, 0), (1, 3003), (3, 6006)]
    );
    assert_eq!(
        curve.fractions.as_deref(),
        Some(&TimeRemapFractions {
            divisor: u64::MAX,
            remainders: vec![1; 3]
        })
    );
}

#[test]
fn speed_prefix_unequal_divisors_fit_before_changing_the_shared_origin() {
    let mut doc = project();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[1].fps = doc.fps;
    let picture = place(&mut doc, V1, 1, 0, 7);
    let sound = place(&mut doc, A1, 2, 1, 6);
    let unit = 3_000_000_000_000_000_001;
    for (clip, start, len, end, divisor) in [(picture, 0, 7, 3001, 10), (sound, -1, 6, 3004, unit)]
    {
        let mut remap = line(&[(start, 0), (start + 6, end)], len);
        remap.fractions = Some(Box::new(TimeRemapFractions {
            divisor,
            remainders: vec![1; 2],
        }));
        ramp(&mut doc, clip, &remap);
    }
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let before = shown(&doc);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(3)).unwrap();
    });
    assert_eq!(shown(&doc)[&(A1, 1)], before[&(A1, 1)]);
    let map = doc.clip(sound).unwrap().time_remap.as_ref().unwrap();
    let i = map
        .curve
        .keyframes
        .iter()
        .position(|key| key.at == TimeCode(2))
        .unwrap();
    assert_eq!(map.curve.keyframes[i].value, 1501);
    let parts = map.fractions.as_ref().unwrap();
    assert_eq!(
        u128::from(parts.remainders[i]) * u128::from(unit),
        u128::from(parts.divisor)
    );
}

#[test]
fn speed_prefix_beyond_a_saved_rounded_recording_stays_linked_after_reopening() {
    let mut doc = project();
    doc.fps = Rational::new(24000, 1001).unwrap();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[1].fps = Rational::new(5, 1).unwrap();
    let picture = place(&mut doc, V1, 1, 0, 500);
    let sound = place(&mut doc, A1, 2, 0, 100);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(23)).unwrap();
    });
    ramp(
        &mut doc,
        sound,
        &line(&[(-1, -208), (23, 4797), (959, 199_992)], 959),
    );
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let original = doc.clone();
    let before = shown(&doc);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(980)).unwrap();
    });
    assert_eq!(shown(&doc), before);
    let mut reopened: Document =
        serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
    remove_speed_point(&mut reopened, 23);
    let recording = reopened.clip(sound).unwrap();
    assert!(!recording.plays_in_real_time());
    assert!(
        recording
            .time_remap
            .as_ref()
            .unwrap()
            .curve
            .keyframes
            .iter()
            .any(|key| key.at == TimeCode(980))
    );
    remove_speed_point(&mut reopened, 980);
    assert!(reopened.clip(sound).unwrap().plays_in_real_time());
    remove_speed_point(&mut doc, 980);
    assert_eq!(doc, original);
}

#[test]
fn speed_prefix_a_shared_point_can_round_to_a_recordings_existing_end() {
    let mut doc = project();
    doc.fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].duration = TimeCode(5000);
    doc.media_pool[1].fps = Rational::new(1, 80).unwrap();
    doc.media_pool[1].duration = TimeCode(2);
    let picture = place(&mut doc, V1, 1, 0, 2100);
    let sound = place(&mut doc, A1, 2, 0, 1);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(23)).unwrap();
    });
    ramp(
        &mut doc,
        sound,
        &line(&[(-1, 0), (23, 12), (4001, 2001)], 4000),
    );
    apply(
        &mut doc,
        &Operation::LinkClips {
            clips: vec![picture, sound],
        },
    );
    let original = doc.clone();
    let before = shown(&doc);
    edit_speed_line(&mut doc, |line| {
        line.add_point(TimeCode(4002)).unwrap();
    });
    let added = shown(&doc);
    assert_eq!(added.len(), before.len());
    for (at, moment) in before {
        assert_eq!(added[&at], moment, "at {at:?}");
    }
    let after: Document = serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
    let tail: Vec<_> = after
        .clip(sound)
        .unwrap()
        .time_remap
        .as_ref()
        .unwrap()
        .curve
        .keyframes
        .iter()
        .map(|k| (k.at.0, k.value))
        .collect();
    assert!(tail.ends_with(&[(4001, 2001), (4002, 2001)]), "{tail:?}");
    for (first, second) in [(4002, 23), (23, 4002)] {
        let mut reopened = after.clone();
        remove_speed_point(&mut reopened, first);
        if first == 4002 {
            assert_eq!(reopened.clip(sound), original.clip(sound));
        }
        assert!(!reopened.clip(sound).unwrap().plays_in_real_time());
        remove_speed_point(&mut reopened, second);
        assert!(
            reopened.clip(sound).unwrap().plays_in_real_time(),
            "removing {first}, {second}"
        );
        assert_eq!(
            reopened.clip(sound).unwrap().source_range,
            TimeCode(0)..TimeCode(2)
        );
    }
}
