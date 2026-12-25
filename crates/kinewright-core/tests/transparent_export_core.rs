//! What comes along when one clip is exported with its transparency, and what
//! is said about the rest.

use kinewright_core::*;

fn apply(document: &mut Document, operation: &Operation) {
    operation.apply(document).unwrap();
    document.validate().unwrap();
}

/// Solids on video tracks 1, 2, ... numbered from 1 in the order given.
fn project(tracks: &[&[(i64, i64)]]) -> Document {
    let mut document = Document::default();
    for (index, spans) in tracks.iter().enumerate() {
        let track = TrackId(index as u64 + 1);
        add_track(&mut document, track, TrackKind::Video);
        for (start, end) in *spans {
            let solid = Operation::AddSolidClip {
                track,
                timeline_start: TimeCode(*start),
                duration: TimeCode(end - start),
                color: SolidColor { r: 9, g: 9, b: 9 },
            };
            apply(&mut document, &solid);
        }
    }
    document
}

fn add_track(document: &mut Document, id: TrackId, kind: TrackKind) {
    let track = Track {
        id,
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    apply(document, &Operation::AddTrack { track });
}

fn matte(document: &mut Document, clip: u64, track: u64) {
    let operation = Operation::SetClipTrackMatte {
        clip: ClipId(clip),
        matte: Some(TrackMatte {
            track: TrackId(track),
            channel: MatteChannel::Alpha,
            invert: false,
        }),
    };
    apply(document, &operation);
}

fn clip_mut(document: &mut Document, id: u64) -> &mut Clip {
    (document.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == ClipId(id))
        .unwrap()
}

fn kept(isolated: &IsolatedClip) -> Vec<u64> {
    let clips = isolated.document.tracks.iter().flat_map(|t| &t.clips);
    let mut ids: Vec<_> = clips.map(|clip| clip.id.0).collect();
    ids.sort_unstable();
    ids
}

fn isolate(document: &Document, clip: u64) -> IsolatedClip {
    let before = document.clone();
    let isolated = isolate_clip(document, ClipId(clip)).unwrap();
    assert_eq!(*document, before);
    isolated.document.validate().unwrap();
    isolated
}

#[test]
fn a_clip_comes_with_its_matte_and_what_shapes_that_and_nothing_else() {
    // 1 | 2, 3 | 4, 5 | 6 | 7: clip 2 is shaped by 4 and 5, and 5 by 6.
    let mut document = project(&[
        &[(0, 40)],
        &[(5, 25), (25, 40)],
        &[(0, 15), (15, 30), (30, 40)],
        &[(0, 40)],
        &[(0, 40)],
    ]);
    matte(&mut document, 2, 3);
    matte(&mut document, 5, 4);
    let own = isolate(&document, 2);
    assert_eq!(kept(&own), [2, 4, 5, 7]);
    assert_eq!(own.range, TimeCode(5)..TimeCode(25));
    assert_eq!(own.notes, []);
    assert_eq!(own.document.resolution, document.resolution);

    // A matte is exported as itself, and says whose it is.
    let source = isolate(&document, 5);
    assert_eq!(kept(&source), [5, 7]);
    let clips = vec![ClipId(2)];
    assert_eq!(source.notes, [IsolationNote::ShapesOtherClips { clips }]);
    // Clip 3 is not shaped, and clip 6 plays while nothing uses its track.
    assert_eq!(kept(&isolate(&document, 3)), [3]);
    assert_eq!(isolate(&document, 6).notes, []);
}

#[test]
fn what_needs_the_picture_below_is_refused_or_noted() {
    let mut document = project(&[&[(0, 30)], &[(0, 30)], &[(0, 30)]]);
    add_track(&mut document, TrackId(4), TrackKind::Video);
    for start in [0, 30] {
        let adjustment = Operation::AddAdjustmentClip {
            track: TrackId(4),
            timeline_start: TimeCode(start),
            duration: TimeCode(30),
            effects: Vec::new(),
        };
        apply(&mut document, &adjustment);
    }
    let clip = clip_mut(&mut document, 2);
    clip.blend_mode = BlendMode::Multiply;
    clip.transition_in = Some(Transition {
        name: "push_left".to_owned(),
        duration: TimeCode(10),
    });
    let notes = isolate(&document, 2).notes;
    assert_eq!(
        notes,
        [
            IsolationNote::BlendModeLeftOut {
                blend_mode: BlendMode::Multiply
            },
            IsolationNote::PushMovesClipOnly,
            // The one that starts where the clip ends does not touch it.
            IsolationNote::AdjustmentsLeftOut {
                clips: vec![ClipId(4)]
            },
        ]
    );
    let text: Vec<_> = notes.iter().map(IsolationNote::text).collect();
    assert_eq!(
        text,
        [
            "Blend mode not applied: multiply",
            "Push moves this clip only",
            "Adjustments not applied: clip 4"
        ]
    );
    // An adjustment that is off changes nothing, so it is not named.
    clip_mut(&mut document, 4).enabled = false;
    assert_eq!(isolate(&document, 1).notes, []);

    let refused = |document: &Document, id| isolate_clip(document, ClipId(id)).unwrap_err();
    let adjustment = refused(&document, 5);
    assert_eq!(adjustment, IsolationError::Adjustment(ClipId(5)));
    assert_eq!(adjustment.code(), "transparent_export_adjustment");
    clip_mut(&mut document, 3).enabled = false;
    assert_eq!(refused(&document, 3), IsolationError::NeverShown(ClipId(3)));
    assert_eq!(
        refused(&document, 99),
        IsolationError::NoSuchClip(ClipId(99))
    );
}

#[test]
fn a_clip_inside_a_shot_uses_the_shots_own_frames_and_layers() {
    let mut document = project(&[&[(10, 40)], &[(20, 40)], &[(0, 40)]]);
    matte(&mut document, 1, 2);
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Card".to_owned(),
        clips: vec![ClipId(1), ClipId(2)],
    };
    apply(&mut document, &shot);
    let inner = isolate(&document, 1);
    assert_eq!(kept(&inner), [1, 2]);
    assert_eq!(inner.range, TimeCode(0)..TimeCode(30));
    // The clip showing the shot brings all of it.
    let shown = (document.tracks.iter().flat_map(|track| &track.clips))
        .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .unwrap();
    let whole = isolate(&document, shown.id.0);
    assert_eq!(kept(&whole), [shown.id.0]);
    assert_eq!(whole.document.composites, document.composites);
    assert_eq!(whole.range, TimeCode(10)..TimeCode(40));
}

#[test]
fn sound_is_left_out_and_an_audio_clip_is_refused() {
    let mut document = project(&[&[(0, 30)]]);
    add_track(&mut document, TrackId(2), TrackKind::Audio);
    let mut sound = clip_mut(&mut document, 1).clone();
    sound.id = ClipId(2);
    sound.content = ClipContent::Media;
    sound.asset = AssetId(7);
    let asset = serde_json::from_value(serde_json::json!({
        "id": 7, "path": "missing.wav", "name": "missing.wav",
        "duration": 100, "fps": document.fps, "kind": "Audio", "resolution": null,
        "color_description": ColorDescription::default(),
    }))
    .unwrap();
    document.media_pool.push(asset);
    document.tracks[1].clips.push(sound);
    document.validate().unwrap();
    assert_eq!(kept(&isolate(&document, 1)), [1]);
    assert_eq!(
        isolate_clip(&document, ClipId(2)),
        Err(IsolationError::NoPicture(ClipId(2)))
    );
}

#[test]
fn a_note_names_twenty_clips_and_says_there_are_more() {
    let spans: Vec<_> = (0..500).map(|at| (at, at + 1)).collect();
    let mut document = project(&[&[], &[(0, 500)]]);
    let mut clips = project(&[&spans]).tracks.remove(0).clips;
    for clip in &mut clips {
        clip.id.0 += 10;
        clip.track_matte = Some(TrackMatte {
            track: TrackId(2),
            channel: MatteChannel::Luma,
            invert: false,
        });
    }
    document.tracks[0].clips = clips;
    document.validate().unwrap();
    let text = isolate(&document, 1).notes[0].text();
    assert!(text.starts_with("Own picture of the track matte for clips 11, 12,"));
    assert!(text.ends_with(" 30…"), "{text}");
}
