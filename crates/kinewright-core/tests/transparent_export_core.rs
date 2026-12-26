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
    assert_eq!(
        source.notes,
        [IsolationNote::ShapesOtherClips { clips, more: false }]
    );
    // Clip 3 is not shaped, and clip 6 plays while nothing uses its track.
    assert_eq!(kept(&isolate(&document, 3)), [3]);
    assert_eq!(isolate(&document, 6).notes, []);
}

#[test]
fn a_matte_can_carry_the_picture_and_follow_an_offline_parent() {
    let mut document = project(&[&[(0, 30)], &[(0, 30)], &[(4, 30)]]);
    let parent = clip_mut(&mut document, 3);
    parent.asset = AssetId(7);
    parent.content = ClipContent::Media;
    document.media_pool.push(
        serde_json::from_value(serde_json::json!({
            "id": 7, "path": "missing.mp4", "name": "missing.mp4", "duration": 100,
            "fps": document.fps, "kind": "Video", "resolution": [64, 36],
            "color_description": ColorDescription::default(),
        }))
        .unwrap(),
    );
    for (id, follows) in [(1, 2), (2, 3)] {
        clip_mut(&mut document, id).parent = Some(Box::new(ParentLink {
            clip: Some(ClipId(follows)),
            ..ParentLink::default()
        }));
    }
    matte(&mut document, 1, 2);
    let isolated = isolate(&document, 1);
    let mut layers = isolated.document.timeline().video_clips();
    let picture = layers.find(|c| c.id == ClipId(2)).unwrap();
    assert_eq!(picture, clip_mut(&mut document, 2));
    let carrier = isolated
        .document
        .timeline()
        .video_clips()
        .find(|c| c.id == ClipId(3))
        .unwrap();
    assert!(!carrier.enabled);
    assert_eq!(carrier.timeline_start, TimeCode(4));
    assert_eq!(carrier.source_range.end, TimeCode(26));
    assert!(matches!(carrier.content, ClipContent::Solid(_)));
    assert_eq!(carrier.asset, AssetId::default());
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
                clips: vec![ClipId(4)],
                more: false,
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

    // Twenty in all, so there are no more.
    document.tracks[0].clips.truncate(20);
    document.duration = TimeCode(500);
    let text = isolate(&document, 1).notes[0].text();
    assert!(text.ends_with(" 30"), "{text}");
}

fn sample(frame: i64) -> MotionSample {
    MotionSample {
        frame: TimeCode(frame),
        center: [5_000; 2],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 10_000,
        held: false,
        pose_carried: false,
        recovered: false,
    }
}

/// Track `source` on the open timeline, and let `follower` follow it.
fn follow(document: &mut Document, name: &str, source: u64, follower: u64) {
    let effect = Effect {
        id: EffectId(follower),
        name: "transform".to_owned(),
        parameters: std::collections::BTreeMap::new(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    };
    let clip = ClipId(follower);
    let track = MotionTrack {
        timeline: document.timeline_id(),
        source_clip: Some(ClipId(source)),
        source_signature: "b".repeat(64),
        center: [5_000; 2],
        box_size: [1_000; 2],
        step_frames: 10,
        corrections: Vec::new(),
        motion: TrackMotion::Position,
        samples: vec![sample(0), sample(10)],
        followers: vec![MotionFollower {
            clip,
            effect: EffectId(follower),
            target: MotionTarget::Graphic {
                motion: TrackMotion::Position,
            },
            signature: "a".repeat(64),
        }],
    };
    apply(document, &Operation::AddEffect { clip, effect });
    let operation = Operation::SetMotionTrack {
        name: name.to_owned(),
        track: Some(Box::new(track)),
    };
    apply(document, &operation);
}

/// Three layers on the main timeline and three in a shot. On each, the second
/// follows the first and the third has nothing to do with them.
fn tracked_project() -> Document {
    let layer: &[(i64, i64)] = &[(0, 40)];
    let mut document = project(&[layer; 6]);
    follow(&mut document, "In the shot", 4, 5);
    let shot = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Card".to_owned(),
        clips: [4, 5, 6].map(ClipId).to_vec(),
    };
    apply(&mut document, &shot);
    follow(&mut document, "On the main timeline", 1, 2);
    assert_eq!(document.motion_tracks.len(), 2);
    document
}

#[test]
fn a_clip_that_is_tracked_or_follows_a_track_can_be_exported() {
    let document = tracked_project();
    for id in 1..=6 {
        let isolated = isolate(&document, id);
        assert_eq!(kept(&isolated), [id]);
        let clip = isolated.document.clip(ClipId(id)).unwrap();
        // The motion it follows is on the clip, as keys of its own.
        assert_eq!(clip.effects.len(), usize::from(id == 2 || id == 5));
    }
}

/// Every part of a project that names a clip, a track or a frame of the
/// timeline, with something in it.
#[test]
fn nothing_kept_refers_to_what_was_left_out() {
    let mut document = tracked_project();
    let shot = document.composites[0].id;
    let named = |id, name: &str| TemplateField {
        clip: ClipId(id),
        name: name.to_owned(),
        outline: false,
    };
    apply(
        &mut document,
        &Operation::SetTemplateFields {
            composite: shot,
            fields: TemplateFields::Selected(vec![named(4, "Plate"), named(6, "Colour")]),
        },
    );
    add_track(&mut document, TrackId(90), TrackKind::Audio);
    document.markers.push(Marker {
        id: MarkerId(1),
        position: TimeCode(39),
        label: "Late".to_owned(),
        color_token: 0,
    });
    document.audio_mix.buses.push(AudioBus {
        id: AudioBusId(1),
        name: "Music".to_owned(),
        tracks: vec![TrackId(90)],
        gain_tenth_db: 0,
        gain_curve: None,
        effects: Vec::new(),
        ducking_sidechain_tracks: vec![TrackId(90)],
    });
    for id in [1, 2] {
        clip_mut(&mut document, id).link = Some(LinkId(5));
    }
    // Media that was never here needs the import that says so.
    let mut remote: MediaAsset = serde_json::from_value(serde_json::json!({
        "id": 1, "path": "", "name": "remote.mp4", "duration": 100, "fps": document.fps,
        "kind": "Video", "resolution": [64, 36], "color_description": ColorDescription::default(),
    }))
    .unwrap();
    remote.remote_locator = Some(RemoteLocator::new(
        "https://example.invalid/a.mp4".to_owned(),
    ));
    document.media_pool.push(remote);
    document.catalog.bins.push(MediaBin {
        id: BinId(1),
        name: "Away".to_owned(),
        parent: None,
        assets: vec![AssetId(1)],
    });
    document.imported_from.push(ImportRecord {
        format: InterchangeFormat::Otio,
        format_version: "1".to_owned(),
        source_name: "cut.otio".to_owned(),
        source_sha256: "a".repeat(64),
        start_offset_frames: 0,
        items: 1,
        exact: 1,
        approximated: 0,
        dropped: 0,
        media: MediaCounts {
            assets: 1,
            offline: 1,
            remote: 1,
            ..MediaCounts::default()
        },
        estimated_assets: vec![AssetId(1)..AssetId(2)],
        retimed_source_end_drift_frames: None,
        rows: Vec::new(),
        omitted_codes: Vec::new(),
    });
    document.validate().unwrap();
    let shown = (document.tracks.iter().flat_map(|track| &track.clips))
        .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .unwrap()
        .id;
    for id in [1, 2, 3, 4, 5, 6, shown.0] {
        let isolated = isolate(&document, id);
        assert_eq!(kept(&isolated), [id]);
        // Another timeline comes along only when the clip shows it.
        let shots = isolated.document.composites.iter().map(|shot| shot.id);
        let expected = if id == shown.0 {
            vec![shot]
        } else {
            Vec::new()
        };
        assert_eq!(shots.collect::<Vec<_>>(), expected, "clip {id}");
    }
    // The shot itself comes along as it is, with the fields it offers.
    let whole = isolate(&document, shown.0);
    assert_eq!(whole.document.composites, document.composites);
}

#[test]
fn a_shot_keeps_its_own_frame_rate() {
    let mut document = tracked_project();
    let shot = &mut document.composites[0];
    shot.fps = Rational::new(12, 1).unwrap();
    shot.resolution = (320, 180);
    // Its 40 frames last 100 of the project's.
    document.duration = TimeCode(100);
    document.validate().unwrap();
    assert_ne!(document.fps, document.composites[0].fps);
    let inner = isolate(&document, 5);
    assert_eq!(inner.document.fps, document.composites[0].fps);
    assert_eq!(inner.document.resolution, (320, 180));
    assert_eq!(inner.range, TimeCode(0)..TimeCode(40));
    // The clip that shows it runs on the project's frames.
    let shown = (document.tracks.iter().flat_map(|track| &track.clips))
        .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .unwrap();
    let whole = isolate(&document, shown.id.0);
    assert_eq!(whole.document.fps, document.fps);
    let length = document.clip_duration(shown).unwrap();
    assert_eq!(whole.range, TimeCode(0)..length);
    assert_ne!(length, TimeCode(40));
}

/// A port without a media grant says so for every export it could be asked for.
#[test]
fn media_without_a_grant_refuses_an_export_with_transparency() {
    let isolated = isolate(&project(&[&[(0, 4)]]), 1);
    let refused = RefusedMedia.export_transparent(
        &isolated,
        std::path::Path::new("card"),
        ExportCancellation::default(),
        crossbeam_channel::unbounded().0,
    );
    assert!(
        matches!(refused, Err(MediaError::MediaAdmissionRequired)),
        "{refused:?}"
    );
}
