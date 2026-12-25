//! MO5: a clip shaped by another track stays shaped by it, or the edit is
//! refused.

use kinewright_core::*;

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle as _;

const SHOT: CompositeId = CompositeId(1);

/// Every edit is also undone and redone on a copy.
fn edit(document: &mut Document, operation: &Operation) -> Result<(), OpError> {
    let before = document.clone();
    let result = operation.apply_with_history_oracle(document);
    match result {
        Ok(()) => document.validate().expect("the project stays valid"),
        Err(_) => assert_eq!(*document, before, "a refused edit changes nothing"),
    }
    result
}

fn add_track(document: &mut Document, id: u64, kind: TrackKind) {
    let track = Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    edit(document, &Operation::AddTrack { track }).unwrap();
}

/// Solids on video tracks 1, 2, ... Each is coloured with its clip id, so a
/// copy can still be told apart.
fn project(tracks: &[&[(i64, i64)]]) -> Document {
    let mut document = Document::default();
    let mut clip = 0;
    for (index, spans) in tracks.iter().enumerate() {
        let id = index as u64 + 1;
        add_track(&mut document, id, TrackKind::Video);
        for (start, end) in *spans {
            clip += 1;
            let solid = Operation::AddSolidClip {
                track: TrackId(id),
                timeline_start: TimeCode(*start),
                duration: TimeCode(end - start),
                color: SolidColor {
                    r: clip,
                    g: 0,
                    b: 0,
                },
            };
            edit(&mut document, &solid).unwrap();
        }
    }
    document
}

fn matte(clip: u64, track: u64) -> Operation {
    Operation::SetClipTrackMatte {
        clip: ClipId(clip),
        matte: Some(TrackMatte {
            track: TrackId(track),
            channel: MatteChannel::Luma,
            invert: true,
        }),
    }
}

fn clear(clip: u64) -> Operation {
    Operation::SetClipTrackMatte {
        clip: ClipId(clip),
        matte: None,
    }
}

fn matte_of(document: &Document, clip: u64) -> Option<u64> {
    let clip = document.clip(ClipId(clip)).expect("the clip exists");
    clip.track_matte.map(|matte| matte.track.0)
}

/// What a frame draws, reaching into shots: each solid's own number, with what
/// its matte track shows in brackets. Tracks in use as a matte are left out.
fn drawn(document: &Document, at: i64) -> Vec<String> {
    let active: Vec<(TrackId, &Clip)> = (document.tracks.iter())
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
        .filter(|(_, clip)| {
            let start = clip.timeline_start.0;
            (start..start + document.clip_duration(clip).unwrap().0).contains(&at)
        })
        .collect();
    let used =
        |track| (active.iter()).any(|(_, clip)| clip.track_matte.is_some_and(|m| m.track == track));
    let mut names: Vec<String> = (active.iter())
        .filter(|(track, _)| !used(*track))
        .flat_map(|(_, clip)| shown(document, &active, clip, at))
        .collect();
    names.sort();
    names
}

fn shown(document: &Document, active: &[(TrackId, &Clip)], clip: &Clip, at: i64) -> Vec<String> {
    let mut names = match clip.content {
        ClipContent::Solid(color) => vec![color.r.to_string()],
        ClipContent::Composite(id) => {
            let shot = document.opened_at(id).unwrap();
            drawn(
                &shot,
                at - clip.timeline_start.0 + clip.source_range.start.0,
            )
        }
        _ => unreachable!("these projects hold solids and shots"),
    };
    if let Some(matte) = clip.track_matte {
        let by = (active.iter())
            .filter(|(track, _)| *track == matte.track)
            .flat_map(|(_, clip)| shown(document, active, clip, at))
            .collect::<Vec<_>>()
            .join("+");
        for name in &mut names {
            *name = format!("{name}[{by}]");
        }
    }
    names
}

#[test]
fn a_matte_is_set_cleared_and_undone_and_an_unused_one_is_not_saved() {
    let plain = project(&[&[(0, 20)], &[(0, 20)]]);
    let saved = serde_json::to_string(&plain).unwrap();
    assert!(!saved.contains("matte"), "{saved}");
    assert_eq!(serde_json::from_str::<Document>(&saved).unwrap(), plain);

    let mut document = plain.clone();
    edit(&mut document, &matte(1, 2)).unwrap();
    let text = serde_json::to_string(&document).unwrap();
    assert!(
        text.contains(r#""track_matte":{"track":2,"channel":"luma","invert":true}"#),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Document>(&text).unwrap(), document);
    edit(&mut document, &clear(1)).unwrap();
    assert_eq!(serde_json::to_string(&document).unwrap(), saved);
}

#[test]
fn the_matte_must_be_written_out_and_its_details_have_defaults() {
    let read = |matte: serde_json::Value| {
        serde_json::from_value::<Operation>(
            serde_json::json!({"SetClipTrackMatte": {"clip": 1, "matte": matte}}),
        )
    };
    assert_eq!(read(serde_json::Value::Null).unwrap(), clear(1));
    assert_eq!(
        read(serde_json::json!({"track": 2})).unwrap(),
        Operation::SetClipTrackMatte {
            clip: ClipId(1),
            matte: Some(TrackMatte {
                track: TrackId(2),
                channel: MatteChannel::Alpha,
                invert: false,
            }),
        }
    );
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"track": 2, "channel": "red"}),
        serde_json::json!({"track": 2, "clip": 3}),
    ] {
        assert!(read(bad.clone()).is_err(), "{bad}");
    }
    let omitted = serde_json::json!({"SetClipTrackMatte": {"clip": 1}});
    assert!(serde_json::from_value::<Operation>(omitted).is_err());
}

#[test]
fn a_matte_that_cannot_work_is_refused_by_the_edit_and_on_load() {
    let mut document = project(&[&[(0, 20)], &[(0, 20), (30, 40)], &[(0, 20)]]);
    add_track(&mut document, 4, TrackKind::Audio);
    // Clip 3 is alone on track 2 at 30..40, away from every other clip. The
    // loop below is refused all the same, so no later move can close it.
    edit(&mut document, &matte(1, 2)).unwrap();
    edit(&mut document, &matte(3, 3)).unwrap();
    for (clip, track, why) in [
        (1, 1, "its own"),
        (1, 4, "audio track"),
        (1, 9, "track 9"),
        (4, 1, "itself shaped by this one"),
        (4, 2, "itself shaped by this one"),
    ] {
        let error = edit(&mut document, &matte(clip, track)).unwrap_err();
        assert!(error.to_string().contains(why), "{clip}->{track}: {error}");
        let mut loaded = document.clone();
        for on in loaded.tracks.iter_mut().flat_map(|track| &mut track.clips) {
            if on.id == ClipId(clip) {
                on.track_matte = Some(TrackMatte {
                    track: TrackId(track),
                    channel: MatteChannel::Alpha,
                    invert: false,
                });
            }
        }
        assert!(loaded.validate().is_err(), "{clip}->{track} loaded");
    }
    // What a person is offered is what would be accepted.
    for clip in [1, 2, 3, 4] {
        let offered: Vec<u64> = (document.timeline().matte_choices(ClipId(clip)).iter())
            .map(|track| track.id.0)
            .collect();
        let accepted: Vec<u64> = (1..=4)
            .filter(|track| edit(&mut document.clone(), &matte(clip, *track)).is_ok())
            .collect();
        assert_eq!(offered, accepted, "clip {clip}");
    }
    assert_eq!(
        edit(&mut document, &matte(99, 2)),
        Err(OpError::MissingClip(ClipId(99)))
    );
}

#[test]
fn a_chain_of_mattes_has_a_limit() {
    let tracks: Vec<&[(i64, i64)]> = vec![&[(0, 5)]; TRACK_MATTE_DEPTH_MAX + 2];
    let mut document = project(&tracks);
    for clip in 1..=TRACK_MATTE_DEPTH_MAX as u64 {
        edit(&mut document, &matte(clip, clip + 1)).unwrap();
    }
    let last = TRACK_MATTE_DEPTH_MAX as u64 + 1;
    assert!(matches!(
        edit(&mut document, &matte(last, last + 1)),
        Err(OpError::InvalidTrackMatte { .. })
    ));

    // What a person is offered stays within it, from either end of a chain.
    let mut parted = document.clone();
    edit(&mut parted, &clear(4)).unwrap();
    for document in [document, parted] {
        for clip in 1..=last + 1 {
            let offered: Vec<u64> = (document.timeline().matte_choices(ClipId(clip)).iter())
                .map(|track| track.id.0)
                .collect();
            let accepted: Vec<u64> = (1..=last + 1)
                .filter(|track| edit(&mut document.clone(), &matte(clip, *track)).is_ok())
                .collect();
            assert_eq!(offered, accepted, "clip {clip}");
        }
    }
}

#[test]
fn a_track_in_use_as_a_matte_cannot_be_removed() {
    let mut document = project(&[&[(0, 20)], &[(0, 20)]]);
    edit(&mut document, &matte(1, 2)).unwrap();
    let remove = |track| Operation::RemoveTrack {
        track: TrackId(track),
    };
    assert_eq!(
        edit(&mut document, &remove(2)),
        Err(OpError::TrackMatteInUse {
            track: TrackId(2),
            clip: ClipId(1)
        })
    );
    // Emptying the matte track is fine: the clip then has an empty matte.
    edit(&mut document, &Operation::DeleteClip { clip: ClipId(2) }).unwrap();
    assert_eq!(drawn(&document, 5), ["1[]"]);
    let mut without_user = document.clone();
    edit(&mut without_user, &remove(1)).unwrap();
    edit(&mut document, &clear(1)).unwrap();
    edit(&mut document, &remove(2)).unwrap();
}

#[test]
fn moving_cutting_and_copying_keep_the_matte() {
    let mut document = project(&[&[(0, 20)], &[(0, 20)], &[(40, 60)]]);
    add_track(&mut document, 4, TrackKind::Audio);
    edit(&mut document, &matte(1, 2)).unwrap();
    let to = |clip, track, to| Operation::MoveClip {
        clip: ClipId(clip),
        to_track: TrackId(track),
        to: TimeCode(to),
    };
    // Onto its own matte track, by either kind of move.
    let overwrite = Operation::OverwriteMove {
        moves: vec![ClipMove {
            clip: ClipId(1),
            to_track: TrackId(2),
            to: TimeCode(10),
        }],
    };
    for onto in [to(1, 2, 30), overwrite] {
        assert!(matches!(
            edit(&mut document, &onto),
            Err(OpError::InvalidTrackMatte { .. })
        ));
    }
    edit(&mut document, &to(1, 3, 0)).unwrap();
    assert_eq!(matte_of(&document, 1), Some(2));

    let split = Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(8),
    };
    edit(&mut document, &split).unwrap();
    let trim = Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(2)..TimeCode(8),
    };
    edit(&mut document, &trim).unwrap();
    assert_eq!(matte_of(&document, 1), Some(2));
    assert_eq!(matte_of(&document, 4), Some(2));

    // Attributes are effects. They bring no matte and take none away.
    for (from, target) in [(1, 3), (3, 1)] {
        let copy = Operation::CopyClipAttributes {
            from_clip: ClipId(from),
            to_clip: ClipId(target),
            names: None,
            include_keyframes: true,
        };
        edit(&mut document, &copy).unwrap();
    }
    assert_eq!(matte_of(&document, 1), Some(2));
    assert_eq!(matte_of(&document, 3), None);
}

#[test]
fn a_shot_moved_to_an_audio_track_loses_its_matte() {
    let mut document = project(&[&[], &[(0, 20)]]);
    add_track(&mut document, 3, TrackKind::Audio);
    for operation in [
        Operation::AddComposite {
            composite: SHOT,
            name: "shot".into(),
        },
        Operation::AddCompositeClip {
            track: TrackId(1),
            composite: SHOT,
            at: TimeCode(0),
            source: TimeCode(0)..TimeCode(20),
        },
        matte(2, 2),
        Operation::MoveClip {
            clip: ClipId(2),
            to_track: TrackId(3),
            to: TimeCode(0),
        },
    ] {
        edit(&mut document, &operation).unwrap();
    }
    assert_eq!(matte_of(&document, 2), None);
    assert!(edit(&mut document, &matte(2, 2)).is_err());
}

/// Every choice of clips from a project with a shared matte and a chain of
/// two: the shot shows what its clips did, each shaped by what it was, or it
/// is refused. So does breaking it apart again.
#[test]
fn making_and_breaking_a_shot_keeps_every_shape_or_refuses() {
    let mut document = project(&[
        &[(0, 20), (20, 40)],
        &[(0, 10), (12, 30)],
        &[(5, 35)],
        &[(0, 40)],
        &[(0, 15)],
    ]);
    for (clip, track) in [(1, 2), (5, 4), (6, 2)] {
        edit(&mut document, &matte(clip, track)).unwrap();
    }
    let frames = |document: &Document| (0..40).map(|at| drawn(document, at)).collect::<Vec<_>>();
    let before = frames(&document);
    assert_eq!(before[7], ["1[3]", "5[6[3]]", "7"]);
    assert_eq!(before[11], ["1[]", "5[6[]]", "7"]);

    let (mut made, mut broken) = (Vec::new(), 0);
    for choice in 1_u32..1 << 7 {
        let clips: Vec<ClipId> = (1..=7)
            .filter(|id| choice & (1 << (id - 1)) != 0)
            .map(ClipId)
            .collect();
        let mut with_shot = document.clone();
        let group = Operation::MakeComposite {
            composite: SHOT,
            name: "shot".into(),
            clips: clips.clone(),
        };
        match edit(&mut with_shot, &group) {
            Err(OpError::CompositeNotMakeable { .. }) => continue,
            other => other.unwrap(),
        }
        assert_eq!(frames(&with_shot), before, "made from {clips:?}");
        made.push(clips.iter().map(|clip| clip.0).collect::<Vec<_>>());
        let shown = (with_shot.tracks.iter())
            .flat_map(|track| &track.clips)
            .find(|clip| clip.content == ClipContent::Composite(SHOT))
            .unwrap();
        let apart = Operation::BreakComposite {
            clips: vec![shown.id],
        };
        match edit(&mut with_shot, &apart) {
            Err(OpError::CompositeNotBreakable { .. }) => continue,
            other => other.unwrap(),
        }
        assert_eq!(frames(&with_shot), before, "broken from {clips:?}");
        broken += 1;
    }
    for kept in [
        // Everything; only the shared matte; the chain with all it reads.
        &[1, 2, 3, 4, 5, 6, 7][..],
        &[3, 4],
        &[1, 3, 4, 5, 6],
        &[2, 7],
    ] {
        assert!(made.contains(&kept.to_vec()), "{kept:?} was refused");
    }
    for parted in [&[1][..], &[1, 3], &[5], &[3, 7], &[1, 3, 4]] {
        assert!(!made.contains(&parted.to_vec()), "{parted:?} was allowed");
    }
    assert_eq!(broken, made.len(), "each of these shots comes apart again");
}

#[test]
fn a_shot_with_a_matte_of_its_own_is_not_broken_apart() {
    let mut document = project(&[&[(0, 20)], &[(0, 20)]]);
    let group = Operation::MakeComposite {
        composite: SHOT,
        name: "shot".into(),
        clips: vec![ClipId(1)],
    };
    edit(&mut document, &group).unwrap();
    edit(&mut document, &matte(3, 2)).unwrap();
    assert_eq!(drawn(&document, 5), ["1[2]"]);
    let apart = Operation::BreakComposite {
        clips: vec![ClipId(3)],
    };
    assert!(matches!(
        edit(&mut document, &apart),
        Err(OpError::CompositeNotBreakable { .. })
    ));
}

/// Each clip draws its matte again, so clips sharing a large one count it each
/// time. A small file could otherwise ask for more layers than can be drawn.
#[test]
fn mattes_count_towards_the_layers_of_a_shot() {
    let users = 40;
    let mut tracks: Vec<&[(i64, i64)]> = vec![&[(0, 5)]; 30];
    let mut document = project(&tracks);
    let make = |composite, last: u64| Operation::MakeComposite {
        composite: CompositeId(composite),
        name: format!("shot {composite}"),
        clips: (1..=last).map(ClipId).collect(),
    };
    edit(&mut document, &make(1, 30)).unwrap();
    let source = document.next_clip_id().unwrap().0 - 1;
    let track = (document.tracks.iter())
        .find(|track| track.clips.iter().any(|clip| clip.id.0 == source))
        .unwrap()
        .id;
    tracks.clear();
    let mut clips = vec![ClipId(source)];
    for _ in 0..users {
        let id = document.next_track_id().unwrap();
        add_track(&mut document, id.0, TrackKind::Video);
        let clip = document.next_clip_id().unwrap();
        let solid = Operation::AddSolidClip {
            track: id,
            timeline_start: TimeCode(0),
            duration: TimeCode(5),
            color: SolidColor { r: 1, g: 1, b: 1 },
        };
        edit(&mut document, &solid).unwrap();
        edit(&mut document, &matte(clip.0, track.0)).unwrap();
        clips.push(clip);
    }
    let nested = Operation::MakeComposite {
        composite: CompositeId(2),
        name: "nested".into(),
        clips,
    };
    assert_eq!(
        edit(&mut document, &nested),
        Err(OpError::CompositeTooManyLayers {
            limit: COMPOSITE_LAYERS_MAX
        })
    );
}
