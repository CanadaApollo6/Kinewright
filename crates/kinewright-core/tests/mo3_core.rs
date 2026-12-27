//! MO3: what making, breaking and nesting composite shots must keep.
//!
//! `kinewright-project`'s `kernel_contracts/mo3_core.rs` runs the operations
//! through undo and reload. This file holds the cases where an edit could
//! quietly change the picture, the sound or the timing.

use std::collections::BTreeMap;

use kinewright_core::{undo::*, *};

const SHOT: CompositeId = CompositeId(1);

fn fps(num: u32, den: u32) -> Rational {
    Rational::new(num, den).unwrap()
}

fn asset(rate: Rational) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(1),
        path: "/media/a.mov".into(),
        name: "a".to_owned(),
        duration: TimeCode(50_000),
        fps: rate,
        kind: MediaKind::AudioVideo,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// A project with one track per entry: its kind, and where its one clip is.
/// Tracks and clips are numbered from 1 in that order.
fn project(layers: &[(TrackKind, i64, i64)]) -> Document {
    let mut document = Document {
        fps: fps(30, 1),
        resolution: (1920, 1080),
        media_pool: vec![asset(fps(30, 1))],
        ..Document::default()
    };
    for (index, (kind, start, end)) in layers.iter().enumerate() {
        let id = TrackId(index as u64 + 1);
        let track = Track {
            id,
            kind: *kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        apply(&mut document, Operation::AddTrack { track });
        apply(
            &mut document,
            Operation::AddClip {
                track: id,
                asset: AssetId(1),
                at: TimeCode(*start),
                source: TimeCode(0)..TimeCode(end - start),
            },
        );
    }
    document
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "every caller builds the edit in place"
)]
fn apply(document: &mut Document, operation: Operation) {
    operation.apply(document).expect("the edit applies");
    document.validate().expect("the project stays valid");
}

fn make(clips: &[u64]) -> Operation {
    Operation::MakeComposite {
        composite: SHOT,
        name: "shot".to_owned(),
        clips: clips.iter().copied().map(ClipId).collect(),
    }
}

fn break_apart(document: &Document) -> Operation {
    Operation::BreakComposite {
        clips: showing(document).iter().map(|(_, clip)| clip.id).collect(),
    }
}

/// The clips showing the shot, with their tracks.
fn showing(document: &Document) -> Vec<(TrackId, Clip)> {
    (document.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| (track.id, clip.clone())))
        .filter(|(_, clip)| clip.content == ClipContent::Composite(SHOT))
        .collect()
}

fn mix(track: u64, gain: i32, mute: bool) -> TrackMix {
    TrackMix {
        gain_tenth_db: gain,
        mute,
        ..TrackMix::neutral(TrackId(track))
    }
}

fn duck(id: u64, tracks: &[u64], keys: &[u64]) -> AudioBus {
    AudioBus {
        id: AudioBusId(id),
        name: format!("Bus {id}"),
        tracks: tracks.iter().copied().map(TrackId).collect(),
        gain_tenth_db: 0,
        effects: vec![Effect {
            id: EffectId(1),
            name: "audio_ducking".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }],
        ducking_sidechain_tracks: keys.iter().copied().map(TrackId).collect(),
        gain_curve: None,
    }
}

/// The clips whose picture is on screen at a frame, bottom to top, reaching
/// into the shot.
fn stack(document: &Document, at: i64) -> Vec<u64> {
    let mut found = Vec::new();
    for clip in (document.tracks.iter())
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
    {
        let start = clip.timeline_start.0;
        let end = start + document.clip_duration(clip).unwrap().0;
        if !(start..end).contains(&at) {
            continue;
        }
        if let ClipContent::Composite(id) = clip.content {
            let shot = document.opened_at(id).unwrap();
            found.extend(stack(&shot, at - start + clip.source_range.start.0));
        } else {
            found.push(clip.id.0);
        }
    }
    found
}

use TrackKind::{Audio, Video};

/// A shot goes where its clips keep the order they had, on a selected track
/// when one will do and on a new one between tracks when none will.
#[test]
fn a_new_shot_stays_above_and_below_what_its_clips_did() {
    type Case<'a> = (&'a str, &'a [(TrackKind, i64, i64)], &'a [u64]);
    let cases: [Case<'_>; 5] = [
        ("topmost", &[(Video, 0, 100), (Video, 0, 100)], &[1, 2]),
        (
            "below a clip that only covers the lower one",
            &[(Video, 0, 100), (Video, 0, 100), (Video, 50, 100)],
            &[1],
        ),
        (
            "under a layer between two that never meet",
            &[(Video, 0, 50), (Video, 0, 50), (Video, 60, 100)],
            &[1, 3],
        ),
        (
            "over a layer between two that never meet",
            &[(Video, 0, 40), (Video, 50, 100), (Video, 50, 100)],
            &[1, 3],
        ),
        (
            "between two tracks",
            &[
                (Video, 0, 40),
                (Video, 60, 100),
                (Video, 0, 40),
                (Video, 60, 100),
            ],
            &[1, 4],
        ),
    ];
    for (label, layers, selected) in cases {
        let flat = project(layers);
        let mut shot = flat.clone();
        apply(&mut shot, make(selected));
        for at in [0, 30, 45, 55, 70, 99] {
            assert_eq!(stack(&shot, at), stack(&flat, at), "{label} at {at}");
        }
    }

    // Clips on both sides of another cannot be one layer and stay there: the
    // shot goes where its topmost clip was.
    let mut around = project(&[(Video, 0, 100), (Video, 0, 100), (Video, 0, 100)]);
    apply(&mut around, make(&[1, 3]));
    assert_eq!(stack(&around, 0), [2, 1, 3]);
}

/// Sound on picture tracks is mixed by its track too, so its level has to come
/// along the same way the sound of an audio track does.
#[test]
fn sound_on_picture_tracks_keeps_its_mix() {
    // Mixed alike, the level stays outside and nothing is applied twice.
    let mut alike = project(&[(Video, 0, 100), (Video, 0, 100)]);
    alike.audio_mix.tracks = vec![mix(1, -60, false), mix(2, -60, false)];
    apply(&mut alike, make(&[1, 2]));
    let (track, _) = &showing(&alike)[0];
    assert_eq!(alike.track_mix(*track).gain_tenth_db, -60);
    assert!(alike.composites[0].audio_mix.is_empty());

    // Mixed differently, each goes inside and the shot plays as it is.
    let mut one_muted = project(&[(Video, 0, 100), (Video, 0, 100)]);
    one_muted.audio_mix.tracks = vec![mix(2, 0, true)];
    apply(&mut one_muted, make(&[1, 2]));
    let (track, _) = &showing(&one_muted)[0];
    assert!(one_muted.track_audible(*track), "the shot is heard");
    let inside = one_muted.opened_at(SHOT).unwrap();
    let heard: Vec<_> = (inside.tracks.iter())
        .map(|track| (track.clips[0].id.0, inside.track_audible(track.id)))
        .collect();
    assert_eq!(heard, [(1, true), (2, false)]);

    // A layer without sound does not decide where the sound goes.
    let mut titled = project(&[(Video, 0, 100), (Video, 0, 100)]);
    titled.tracks[1].clips[0].content = ClipContent::Solid(SolidColor { r: 1, g: 2, b: 3 });
    titled.audio_mix.tracks = vec![mix(2, 0, true)];
    apply(&mut titled, make(&[1, 2]));
    let (track, _) = &showing(&titled)[0];
    assert!(titled.track_audible(*track), "the shot is heard");
    assert_eq!(stack(&titled, 0), [1, 2]);

    // One bus on both kinds goes inside once.
    let mut shared = project(&[(Video, 0, 100), (Audio, 0, 100), (Audio, 0, 100)]);
    let mut bus = duck(1, &[1, 2], &[]);
    bus.effects.clear();
    shared.audio_mix.buses = vec![bus];
    apply(&mut shared, make(&[1, 2, 3]));
    assert_eq!(shared.composites[0].audio_mix.buses.len(), 1);
    assert_eq!(shared.composites[0].audio_mix.buses[0].tracks.len(), 2);
}

/// Ducking follows single tracks. A shot that would lose the one it follows,
/// or be followed for more than it was, is refused with the reason.
#[test]
fn a_shot_that_would_change_the_ducking_is_refused() {
    let layers = [(Audio, 0, 100), (Audio, 0, 100), (Audio, 0, 100)];
    let refused = |bus: AudioBus, clips: &[u64]| {
        let mut document = project(&layers);
        document.audio_mix.buses = vec![bus];
        document.validate().unwrap();
        let before = document.clone();
        let error = make(clips).apply(&mut document).unwrap_err();
        assert_eq!(document, before, "a refused edit changes nothing");
        matches!(error, OpError::CompositeNotMakeable { .. })
    };
    assert!(refused(duck(1, &[1], &[3]), &[1, 2]), "loses its key");
    assert!(refused(duck(1, &[3], &[1]), &[1, 2]), "gains a key");

    // With the key inside, or nothing on it, the ducking goes along.
    let mut whole = project(&layers);
    whole.audio_mix.buses = vec![duck(1, &[1], &[3])];
    apply(&mut whole, make(&[1, 2, 3]));
    let bus = &whole.composites[0].audio_mix.buses[0];
    assert_eq!(bus.ducking_sidechain_tracks.len(), 1);
    assert_eq!(bus.effects.len(), 1);
}

/// Breaking a shot apart keeps what its tracks did to the sound, and refuses
/// where the copies could not.
#[test]
fn breaking_a_shot_keeps_or_refuses_its_sound() {
    let mut muted = project(&[(Video, 0, 100)]);
    apply(&mut muted, make(&[1]));
    let inner = muted.composites[0].tracks[0].id.0;
    muted.composites[0].audio_mix.tracks = vec![mix(inner, 0, true)];
    let broken = break_apart(&muted);
    apply(&mut muted, broken);
    let holding = (muted.tracks.iter()).find(|track| !track.clips.is_empty());
    assert!(!muted.track_audible(holding.unwrap().id), "still muted");

    let refused = |edit: &dyn Fn(&mut Document)| {
        let mut document = project(&[(Video, 0, 100)]);
        apply(&mut document, make(&[1]));
        edit(&mut document);
        document.validate().unwrap();
        let broken = break_apart(&document);
        let error = broken.apply(&mut document).unwrap_err();
        assert!(matches!(error, OpError::CompositeNotBreakable { .. }));
    };
    let shown = |document: &mut Document, edit: &dyn Fn(&mut Clip)| {
        edit(&mut document.tracks[0].clips[0]);
    };
    refused(&|document| {
        shown(document, &|clip| clip.audio_fade_in_frames = TimeCode(40));
    });
    // Trimmed part-way through a fade inside it.
    refused(&|document| {
        document.composites[0].tracks[0].clips[0].audio_fade_in_frames = TimeCode(40);
        shown(document, &|clip| clip.source_range.start = TimeCode(10));
        document.duration = TimeCode(90);
    });
    refused(&|document| {
        document.composites[0].tracks[0].clips[0].audio_fade_out_frames = TimeCode(40);
        shown(document, &|clip| clip.source_range.end = TimeCode(90));
        document.duration = TimeCode(90);
    });
}

/// Automation past the trimmed end of a shot does not come along, and what is
/// inside keeps its place.
#[test]
fn breaking_a_trimmed_shot_moves_its_automation() {
    let mut document = project(&[(Audio, 36, 150), (Audio, 0, 111)]);
    apply(&mut document, make(&[1, 2]));
    let shot = &mut document.composites[0];
    let mut automated = TrackMix::neutral(shot.tracks[0].id);
    automated.gain_curve = Some(AutomationCurve {
        motion: None,
        keyframes: [(7, -40), (137, -170)]
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .to_vec(),
    });
    shot.audio_mix.tracks = vec![automated];
    let id = showing(&document)[0].1.id;
    let new_source = TimeCode(61)..TimeCode(71);
    apply(
        &mut document,
        Operation::TrimClip {
            clip: id,
            new_source,
        },
    );
    let to_track = showing(&document)[0].0;
    let to = TimeCode(0);
    apply(
        &mut document,
        Operation::MoveClip {
            clip: id,
            to_track,
            to,
        },
    );
    let broken = break_apart(&document);
    apply(&mut document, broken);
    assert_eq!(document.duration, TimeCode(10));
    let curve = document.audio_mix.tracks[0].gain_curve.clone().unwrap();
    for at in 0..10 {
        let level = value_at_keys(&curve.keyframes, at);
        assert_eq!(level, Some(-40 - (61 + at - 7)), "at {at}");
    }
}

/// Making and breaking are each other's reverse for any stack of layers,
/// blends included, and the copies are new clips.
#[test]
fn breaking_a_shot_brings_its_layers_back() {
    let mut flat = project(&[(Video, 0, 100), (Video, 20, 80), (Audio, 0, 100)]);
    flat.tracks[1].clips[0].blend_mode = BlendMode::Multiply;
    let mut document = flat.clone();
    apply(&mut document, make(&[1, 2, 3]));
    let replaced: Vec<_> = showing(&document).iter().map(|(_, clip)| clip.id).collect();
    let mut history = History::new(
        document.clone(),
        RetentionPolicy::Fold,
        RoleBounds::ORDINARY,
    )
    .unwrap();
    let step = (history.execute(Command::Do(break_apart(&document)))).unwrap();
    let mut deleted = step.applied[0].identities[0].deleted.clone();
    deleted.sort_unstable();
    assert_eq!(deleted, replaced, "the shot's clips are gone, not renamed");
    let broken = history.document();
    let layers = |document: &Document| -> Vec<_> {
        (document.tracks.iter())
            .flat_map(|track| track.clips.iter().map(|clip| (track.kind, clip.clone())))
            .map(|(kind, clip)| {
                (
                    kind,
                    clip.timeline_start,
                    clip.source_range,
                    clip.blend_mode,
                )
            })
            .collect()
    };
    let sorted = |document: &Document| {
        let mut layers = layers(document);
        layers.sort_by_key(|(kind, ..)| *kind == Audio);
        layers
    };
    assert_eq!(sorted(broken), sorted(&flat));
}

/// A split or a slip of a shot never changes which of its frames plays where, or
/// how long it is, at any speed. A recording splits where it always has, since
/// saved histories are checked by applying their edits again.
#[test]
fn splitting_and_slipping_hold_the_frames_that_play() {
    for (speed, rate) in [(200, 30), (150, 30), (100, 60), (100, 24), (50, 30)] {
        let slower = i64::from(speed) * i64::from(rate) < 3_000;
        for shot in [false, true] {
            let mut document = project(&[(Video, 0, 90)]);
            if shot {
                apply(&mut document, make(&[1]));
                document.composites[0].fps = fps(rate, 1);
            }
            document.media_pool[0].fps = fps(rate, 1);
            // A cut can fall one frame off for a recording that runs fast.
            let slack = i64::from(!shot);
            let clip = document.tracks[0].clips[0].id;
            document.tracks[0].clips[0].speed_percent = speed;
            document.tracks[0].clips[0].source_range = TimeCode(0)..TimeCode(41);
            let duration = document
                .clip_duration(&document.tracks[0].clips[0])
                .unwrap();
            document.duration = duration;
            document.validate().unwrap();
            for at in 1..duration.0 {
                let mut split = document.clone();
                let cut = Operation::SplitClip {
                    clip,
                    at: TimeCode(at),
                };
                if cut.apply(&mut split).is_err() {
                    // Slower than the timeline, not every frame starts a new
                    // source frame, and only those can be cut at.
                    assert!(slower, "{speed} {rate} {at}");
                    continue;
                }
                // The left half keeps at least one frame.
                let playing = (at * i64::from(speed) * i64::from(rate) / 3_000).max(1);
                let cut = split.tracks[0].clips[1].source_range.start.0;
                // Slower than the timeline, the next frame can be due within
                // this one, and then the cut is there.
                assert!(
                    (cut - playing).abs() <= slack || (slower && cut == playing + 1),
                    "speed {speed}, rate {rate}, split at {at}: {cut}, not {playing}"
                );
            }
            for start in 1..6 {
                let mut slipped = document.clone();
                let slip = Operation::SlipClip {
                    clip,
                    new_source_in: TimeCode(start),
                };
                if slip.apply(&mut slipped).is_err() {
                    // No frames from there last exactly as long.
                    assert!(slower && shot, "{speed} {rate} slip {start}");
                    continue;
                }
                let off = (slipped.duration.0 - duration.0).abs();
                assert!(off <= slack, "{speed} {rate} slip {start}: {off}");
            }
        }
    }
}

/// What a hand-written or damaged project could hold that nothing else could
/// open, play or draw.
#[test]
fn projects_nothing_could_draw_are_refused() {
    // Each shot shows the next one several times, stacked or in a row.
    let chain = |count: u64, copies: u64, in_a_row: bool| {
        let mut document = project(&[]);
        for id in 1..=count {
            document.composites.push(CompositeShot {
                id: CompositeId(id),
                name: "s".to_owned(),
                tracks: Vec::new(),
                markers: Vec::new(),
                audio_mix: AudioMix::default(),
                fps: document.fps,
                resolution: document.resolution,
                duration: TimeCode(0),
                template_fields: TemplateFields::All,
            });
        }
        for id in 1..count {
            let clips = (0..copies).map(|copy| {
                let at = if in_a_row { copy } else { 0 };
                Clip::showing(
                    ClipId(id * 1_000 + copy),
                    ClipContent::Composite(CompositeId(id + 1)),
                    TimeCode(0)..TimeCode(1),
                    TimeCode(at.try_into().unwrap()),
                )
            });
            let clips: Vec<_> = clips.collect();
            let rows = if in_a_row { copies } else { 1 };
            let shot = &mut document.composites[usize::try_from(id - 1).unwrap()];
            shot.duration = TimeCode(rows.try_into().unwrap());
            shot.tracks = (clips.chunks(rows.try_into().unwrap()))
                .map(|clips| Track {
                    id: TrackId(clips[0].id.0),
                    kind: Video,
                    name: None,
                    sync_lock: true,
                    clips: clips.to_vec(),
                })
                .collect();
        }
        document.validate()
    };
    let shots = |count, copies| chain(count, copies, false);
    assert_eq!(shots(8, 1), Ok(()));
    let limit = COMPOSITE_DEPTH_MAX;
    assert_eq!(shots(9, 1), Err(OpError::CompositeTooDeep { limit }));
    let limit = COMPOSITE_LAYERS_MAX;
    assert_eq!(shots(8, 10), Err(OpError::CompositeTooManyLayers { limit }));
    assert_eq!(chain(5, 10, true), Ok(()));
    let limit = COMPOSITE_CLIPS_MAX;
    assert_eq!(
        chain(8, 10, true),
        Err(OpError::CompositeTooManyClips { limit })
    );

    let mut linked = project(&[(Video, 0, 10), (Video, 0, 10), (Video, 0, 10)]);
    for pair in [[1, 2], [1, 3]] {
        let clips = pair.map(ClipId).to_vec();
        apply(&mut linked, Operation::LinkClips { clips });
    }
    let link = linked.tracks[0].clips[0].link;
    apply(&mut linked, make(&[2]));
    linked.composites[0].tracks[0].clips[0].link = link;
    assert_eq!(
        linked.validate(),
        Err(OpError::LinkAcrossTimelines(link.unwrap()))
    );
}

/// A shot landing on many tracks copies its own track's automation onto each.
/// The history accounts for that before it accepts the edit.
#[test]
fn breaking_a_shot_cannot_outgrow_what_can_be_saved() {
    for tracks in [4_usize, 48] {
        let mut document = project(&vec![(Audio, 0, 5_000); tracks]);
        apply(
            &mut document,
            make(&(1..=tracks as u64).collect::<Vec<_>>()),
        );
        let track = showing(&document)[0].0;
        let mut automated = TrackMix::neutral(track);
        automated.gain_curve = Some(AutomationCurve {
            motion: None,
            keyframes: (0..5_000)
                .map(|at| Keyframe {
                    at: TimeCode(at),
                    value: at % 10,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        });
        document.audio_mix.tracks = vec![automated];
        let mut history = History::new(
            document.clone(),
            RetentionPolicy::Fold,
            RoleBounds::ORDINARY,
        )
        .unwrap();
        let outcome = history.execute(Command::Do(break_apart(&document)));
        assert_eq!(
            outcome.is_ok(),
            tracks == 4,
            "{tracks}: {:?}",
            outcome.err()
        );
        let bytes = history.into_record().encode().unwrap();
        Record::decode(&bytes, RoleBounds::ORDINARY).expect("it opens again");
    }
}

/// A history started from a project with a shot open is the project's, not the
/// shot's: what it stores opens again.
#[test]
fn a_history_of_an_open_shot_starts_at_the_main_timeline() {
    let mut document = project(&[(Video, 0, 100)]);
    apply(&mut document, make(&[1]));
    let open = document.opened_at(SHOT).unwrap();
    let history = History::new(open, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
    assert_eq!(history.document().as_ref(), &document);
    let bytes = history.into_record().encode().unwrap();
    Record::decode(&bytes, RoleBounds::ORDINARY).unwrap();
}

/// Rates at the edge of what a project may hold are refused, not overflowed.
#[test]
fn a_roll_at_extreme_rates_is_refused() {
    let mut document = project(&[(Video, 0, 100)]);
    apply(&mut document, make(&[1]));
    document.fps = fps(1, 2_000_000_000);
    let shot = &mut document.composites[0];
    shot.tracks.clear();
    shot.duration = TimeCode(0);
    shot.fps = fps(2_000_000_000, 1);
    document.tracks[0].clips[0].source_range.end = TimeCode(4_000_000_000_000_000_000);
    document.duration = TimeCode(1);
    document.validate().unwrap();
    let left = document.tracks[0].clips[0].id;
    let track = document.tracks[0].id;
    apply(
        &mut document,
        Operation::AddAdjustmentClip {
            track,
            timeline_start: TimeCode(1),
            duration: TimeCode(i64::MAX - 1),
            effects: Vec::new(),
        },
    );
    let roll = Operation::RollEdit {
        left_clip: left,
        right_clip: document.tracks[0].clips[1].id,
        to: TimeCode(i64::MAX - 1),
    };
    assert!(roll.apply(&mut document).is_err());
}

/// A film whose only sound is inside a shot is not a silent film, and one whose
/// shot is muted inside is.
#[test]
fn sound_inside_a_shot_counts_as_sound() {
    let quiet = |document: &Document| {
        qa_document(document)
            .issues
            .into_iter()
            .find(|issue| issue.code == "no_audible_media")
            .map(|issue| issue.message)
    };
    let mut document = project(&[(Video, 0, 60), (Audio, 0, 60)]);
    assert_eq!(quiet(&document), None);
    apply(&mut document, make(&[1, 2]));
    assert_eq!(quiet(&document), None);
    let clips = showing(&document).iter().map(|(_, clip)| clip.id).collect();
    apply(
        &mut document,
        Operation::MakeComposite {
            composite: CompositeId(2),
            name: "outer".to_owned(),
            clips,
        },
    );
    assert_eq!(quiet(&document), None, "a shot in a shot");

    let mut muted = document.clone();
    for track in document.composite(SHOT).unwrap().tracks.clone() {
        apply(
            &mut muted,
            Operation::SetTrackMix {
                track: track.id,
                gain_tenth_db: 0,
                pan_percent: 0,
                mute: true,
                solo: false,
            }
            .inside(SHOT),
        );
    }
    assert!(quiet(&muted).is_some_and(|message| message.contains("muted")));
}

/// Every reframe in a project, by the clip it is on.
fn reframes(document: &Document) -> BTreeMap<u64, i64> {
    document
        .every_clip()
        .filter_map(|clip| {
            let mut found = clip
                .effects
                .iter()
                .filter(|effect| effect.name == "reframe");
            let effect = found.next()?;
            assert!(found.next().is_none(), "one reframe per clip");
            let ParamValue::Integer(aspect) = effect.parameters["target_aspect_basis_points"]
            else {
                panic!("the aspect is a number");
            };
            Some((clip.id.0, aspect))
        })
        .collect()
}

/// Delivering another shape lays a shot out again, so its footage is cropped as
/// it would be flat. A shot with a shape of its own is cropped like footage.
#[test]
fn a_shot_is_delivered_in_another_shape_like_its_layers() {
    let vertical = DeliveryVariant::centered(DeliveryAspect::Vertical);
    let size = DeliveryAspect::Vertical.resolution();
    let deliver = |document: &Document| {
        let first = document_for_delivery_variant(document, vertical).unwrap();
        let again = document_for_delivery_variant(&first, vertical).unwrap();
        assert_eq!(reframes(&first), reframes(&again), "crops never stack");
        first
    };
    let flat = project(&[(Video, 0, 60), (Video, 0, 60), (Video, 0, 60)]);
    let everything = BTreeMap::from([(1, 5_625), (2, 5_625), (3, 5_625)]);
    assert_eq!(reframes(&deliver(&flat)), everything);

    let mut shot = flat.clone();
    apply(&mut shot, make(&[1, 2]));
    let delivered = deliver(&shot);
    assert_eq!(
        reframes(&delivered),
        everything,
        "the footage, not the shot"
    );
    assert_eq!(delivered.composite(SHOT).unwrap().resolution, size);

    let mut nested = shot.clone();
    let inner = showing(&shot)[0].1.id;
    apply(
        &mut nested,
        Operation::MakeComposite {
            composite: CompositeId(2),
            name: "outer".to_owned(),
            clips: vec![inner],
        },
    );
    let delivered = deliver(&nested);
    assert_eq!(reframes(&delivered), everything);
    assert!(
        delivered
            .composites
            .iter()
            .all(|shot| shot.resolution == size)
    );

    // Half the size keeps half the size.
    let mut small = shot.clone();
    small.composites[0].resolution = (960, 540);
    assert_eq!(
        deliver(&small).composite(SHOT).unwrap().resolution,
        (size.0 / 2, size.1 / 2)
    );

    // A square shot is a picture: it stays square and is cropped whole, and so
    // is everything in it.
    let mut square = nested.clone();
    square
        .composites
        .iter_mut()
        .find(|shot| shot.id == CompositeId(2))
        .unwrap()
        .resolution = (1080, 1080);
    let outer = (square.tracks.iter())
        .flat_map(|track| &track.clips)
        .find(|clip| clip.content.composite() == Some(CompositeId(2)))
        .unwrap()
        .id
        .0;
    let delivered = document_for_delivery_variant(&square, vertical).unwrap();
    assert_eq!(
        reframes(&delivered),
        BTreeMap::from([(3, 5_625), (outer, 5_625)])
    );
    assert_eq!(delivered.composites, square.composites);
}

/// A shot whose clip was reframed by hand for the delivered shape is cropped the
/// way it was reframed, so the shot is not laid out again.
#[test]
fn a_shot_reframed_by_hand_is_delivered_that_way() {
    let vertical = DeliveryVariant::centered(DeliveryAspect::Vertical);
    let mut by_hand = project(&[(Video, 0, 60), (Video, 0, 60)]);
    apply(&mut by_hand, make(&[1, 2]));
    let clip = showing(&by_hand)[0].1.id;
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let reframe = Effect {
        id: EffectId(40),
        name: "reframe".to_owned(),
        parameters: [
            ("target_aspect_basis_points", 5_625),
            ("focus_x_percent", 50),
            ("focus_y_percent", 50),
        ]
        .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
        .into(),
        keyframes: BTreeMap::from([(
            "focus_x_percent".to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![key(0, 30), key(59, 70)],
            },
        )]),
        enabled: true,
        enabled_curve: None,
    };
    apply(
        &mut by_hand,
        Operation::AddEffect {
            clip,
            effect: reframe.clone(),
        },
    );
    let delivered = document_for_delivery_variant(&by_hand, vertical).unwrap();
    assert_eq!(delivered.composites, by_hand.composites);
    assert_eq!(delivered.clip(clip).unwrap().effects, vec![reframe]);
}
