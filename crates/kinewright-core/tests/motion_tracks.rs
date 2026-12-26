use std::collections::BTreeMap;

use kinewright_core::{
    undo::{History, Record, RetentionPolicy, RoleBounds, document_capacity_bytes},
    *,
};

fn effect(id: u64, name: &str) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: BTreeMap::new(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn add_solid(track: u64, start: i64, duration: i64) -> Operation {
    Operation::AddSolidClip {
        track: TrackId(track),
        timeline_start: TimeCode(start),
        duration: TimeCode(duration),
        color: SolidColor {
            r: 10,
            g: 20,
            b: 30,
        },
    }
}

fn fixture() -> Document {
    let mut document = Document::default();
    for id in [1, 2] {
        Operation::AddTrack {
            track: Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        }
        .apply(&mut document)
        .unwrap();
    }
    add_solid(1, 0, 30).apply(&mut document).unwrap();
    add_solid(2, 5, 20).apply(&mut document).unwrap();
    for (id, name) in [(1, "transform"), (2, "mask"), (3, "primary_correction")] {
        Operation::AddEffect {
            clip: ClipId(2),
            effect: effect(id, name),
        }
        .apply(&mut document)
        .unwrap();
    }
    document
}

fn follower(effect: u64, target: MotionTarget) -> MotionFollower {
    MotionFollower {
        clip: ClipId(2),
        effect: EffectId(effect),
        target,
        signature: "a".repeat(64),
    }
}

fn track() -> MotionTrack {
    MotionTrack {
        timeline: MAIN_TIMELINE,
        source_clip: Some(ClipId(1)),
        source_signature: "b".repeat(64),
        center: [5000, 5000],
        box_size: [1000, 1000],
        step_frames: 10,
        corrections: Vec::new(),
        motion: TrackMotion::Position,
        samples: [5, 15, 24]
            .into_iter()
            .enumerate()
            .map(|(index, frame)| MotionSample {
                frame: TimeCode(frame),
                center: [5000 + u16::try_from(index).unwrap() * 100, 5000],
                scale_basis_points: 10_000,
                rotation_centidegrees: 0,
                confidence: 10_000,
                held: false,
                pose_carried: false,
                recovered: false,
            })
            .collect(),
        followers: vec![follower(
            1,
            MotionTarget::Graphic {
                motion: TrackMotion::Position,
            },
        )],
    }
}

fn save(name: &str, track: MotionTrack) -> Operation {
    Operation::SetMotionTrack {
        name: name.into(),
        track: Some(Box::new(track)),
    }
}

fn curve() -> AutomationCurve {
    AutomationCurve {
        keyframes: [(0, 0), (19, 100)]
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .to_vec(),
        motion: None,
    }
}

#[test]
fn key_writes_and_track_updates_share_one_atomic_batch() {
    let mut document = fixture();
    save("Subject", track()).apply(&mut document).unwrap();
    let mut revised = track();
    revised.source_signature = "c".repeat(64);
    revised.followers[0].signature = "d".repeat(64);
    let write = Operation::SetEffectKeyframes {
        clip: ClipId(2),
        effect: EffectId(1),
        name: "x_basis_points".into(),
        curve: curve(),
    };
    apply_batch(
        &mut document,
        &[write.clone(), save("Subject", revised.clone())],
    )
    .unwrap();
    assert_eq!(document.motion_tracks["Subject"], revised);
    assert_eq!(
        document.clip(ClipId(2)).unwrap().effects[0].keyframes["x_basis_points"],
        curve()
    );

    let before = document.clone();
    revised.samples[1].confidence = 10_001;
    let mut different = curve();
    different.keyframes[1].value = 999;
    let write = Operation::SetEffectKeyframes {
        clip: ClipId(2),
        effect: EffectId(1),
        name: "x_basis_points".into(),
        curve: different,
    };
    assert!(apply_batch(&mut document, &[write, save("Subject", revised)]).is_err());
    assert_eq!(document, before);
}

#[test]
fn stale_signatures_survive_ordinary_edits_trim_and_split_without_linking_copies() {
    let mut document = fixture();
    save("Subject", track()).apply(&mut document).unwrap();
    for operation in [
        Operation::SetEffectParam {
            clip: ClipId(2),
            effect: EffectId(1),
            name: "x_basis_points".into(),
            value: ParamValue::Integer(999),
        },
        Operation::TrimClip {
            clip: ClipId(2),
            new_source: TimeCode(2)..TimeCode(18),
        },
        Operation::SplitClip {
            clip: ClipId(2),
            at: TimeCode(10),
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    assert_eq!(document.motion_tracks["Subject"], track());
    assert_eq!(document.tracks[1].clips.len(), 2);
    assert_eq!(
        document.motion_tracks["Subject"].followers[0].clip,
        ClipId(2)
    );
    document.validate().unwrap();
}

#[test]
fn malformed_records_are_rejected_before_reference_pruning() {
    type Change = fn(&mut MotionTrack);
    let changes: &[Change] = &[
        |track| track.timeline = CompositeId(99),
        |track| track.source_clip = Some(ClipId(99)),
        |track| track.source_signature = "A".repeat(64),
        |track| track.center[0] = 10_001,
        |track| track.box_size[0] = 199,
        |track| track.step_frames = 0,
        |track| track.step_frames = 121,
        |track| track.samples.clear(),
        |track| track.samples.truncate(1),
        |track| track.samples[0].frame = TimeCode(-1),
        |track| track.samples[1].frame = track.samples[0].frame,
        |track| track.samples[1].frame = TimeCode(16),
        |track| track.samples[1].center[0] = 10_001,
        |track| track.samples[1].scale_basis_points = 0,
        |track| track.samples[1].rotation_centidegrees = i32::MAX,
        |track| track.samples[1].confidence = 10_001,
        |track| track.samples[1].held = true,
        |track| track.samples[1].pose_carried = true,
        |track| track.samples[0].recovered = true,
        |track| {
            track.samples[1].center = track.samples[0].center;
            track.samples[1].held = true;
            track.samples[1].recovered = true;
        },
        |track| {
            track.corrections.push(MotionCorrection {
                frame: TimeCode(7),
                center: [5000, 5000],
            });
        },
        |track| track.followers[0].clip = ClipId(99),
        |track| track.followers[0].effect = EffectId(99),
        |track| track.followers[0].signature.clear(),
        |track| track.followers[0].target = MotionTarget::Mask,
        |track| {
            track.followers[0].target = MotionTarget::Graphic {
                motion: TrackMotion::PositionScale,
            }
        },
        |track| track.followers.push(track.followers[0].clone()),
        |track| track.followers = vec![follower(3, MotionTarget::MatteWindow { window: 4 })],
    ];
    for change in changes {
        let before = fixture();
        let mut document = before.clone();
        let mut invalid = track();
        change(&mut invalid);
        assert!(matches!(
            save("Subject", invalid.clone()).apply(&mut document),
            Err(OpError::InvalidMotionTrack(_))
        ));
        assert_eq!(document, before);
        document.motion_tracks.insert("Subject".into(), invalid);
        assert!(matches!(
            document.validate(),
            Err(OpError::InvalidMotionTrack(_))
        ));
    }
}

#[test]
fn names_limits_and_target_ownership_are_enforced() {
    let mut document = fixture();
    for name in ["", " Subject", "Subject ", "Sub\nject", &"é".repeat(41)] {
        assert!(matches!(
            save(name, track()).apply(&mut document),
            Err(OpError::InvalidMotionTrack(_))
        ));
    }
    let mut all = track();
    all.motion = TrackMotion::PositionScaleRotation;
    all.followers.extend([
        follower(2, MotionTarget::Mask),
        follower(3, MotionTarget::MatteWindow { window: 0 }),
        follower(3, MotionTarget::MatteWindow { window: 1 }),
    ]);
    assert!(matches!(
        save("Subject", all.clone()).apply(&mut document),
        Err(OpError::InvalidMotionTrack(_))
    ));
    Operation::SetEffectParam {
        clip: ClipId(2),
        effect: EffectId(3),
        name: "matte_window_count".into(),
        value: ParamValue::Integer(2),
    }
    .apply(&mut document)
    .unwrap();
    save("Subject", all.clone()).apply(&mut document).unwrap();
    let mut conflict = track();
    conflict.followers[0].target = MotionTarget::Graphic {
        motion: TrackMotion::PositionScale,
    };
    conflict.motion = TrackMotion::PositionScale;
    assert!(matches!(
        save("Other", conflict).apply(&mut document),
        Err(OpError::InvalidMotionTrack(_))
    ));
    let mut free = track();
    free.followers.clear();
    for index in 1..64 {
        save(&format!("Track {index}"), free.clone())
            .apply(&mut document)
            .unwrap();
    }
    assert!(matches!(
        save("Overflow", free.clone()).apply(&mut document),
        Err(OpError::InvalidMotionTrack(_))
    ));
    save("Track 1", free).apply(&mut document).unwrap();
    save("Subject", all).apply(&mut document).unwrap();
}

#[test]
fn sample_correction_and_follower_collection_limits_are_enforced() {
    let mut document = fixture();
    let mut saved = track();
    saved.samples = (0..120)
        .map(|frame| MotionSample {
            frame: TimeCode(frame),
            ..track().samples[0].clone()
        })
        .collect();
    saved.step_frames = 1;
    saved.corrections = (1..=16)
        .map(|frame| MotionCorrection {
            frame: TimeCode(frame),
            center: [5000, 5000],
        })
        .collect();
    saved.followers.clear();
    for id in 4..=35 {
        Operation::AddEffect {
            clip: ClipId(2),
            effect: effect(id, "transform"),
        }
        .apply(&mut document)
        .unwrap();
        saved.followers.push(follower(
            id,
            MotionTarget::Graphic {
                motion: TrackMotion::Position,
            },
        ));
    }
    save("Subject", saved.clone()).apply(&mut document).unwrap();
    let mut invalid = saved.clone();
    invalid.samples.push(MotionSample {
        frame: TimeCode(120),
        ..saved.samples[0].clone()
    });
    assert!(save("Subject", invalid).apply(&mut document).is_err());
    let mut invalid = saved.clone();
    invalid.corrections.push(MotionCorrection {
        frame: TimeCode(17),
        center: [5000, 5000],
    });
    assert!(save("Subject", invalid).apply(&mut document).is_err());
    saved.followers.push(follower(
        1,
        MotionTarget::Graphic {
            motion: TrackMotion::Position,
        },
    ));
    assert!(save("Subject", saved).apply(&mut document).is_err());
}

#[test]
fn detach_and_remove_leave_animation_keys_unchanged() {
    let mut document = fixture();
    Operation::SetEffectKeyframes {
        clip: ClipId(2),
        effect: EffectId(1),
        name: "x_basis_points".into(),
        curve: curve(),
    }
    .apply(&mut document)
    .unwrap();
    save("Subject", track()).apply(&mut document).unwrap();
    let remove = Operation::SetMotionTrack {
        name: "Subject".into(),
        track: None,
    };
    let before = document.clone();
    assert_eq!(
        remove.apply(&mut document),
        Err(OpError::MotionTrackInUse("Subject".into()))
    );
    assert_eq!(document, before);
    let mut detached = track();
    detached.followers.clear();
    save("Subject", detached).apply(&mut document).unwrap();
    remove.apply(&mut document).unwrap();
    assert!(document.motion_tracks.is_empty());
    assert_eq!(
        document.clip(ClipId(2)).unwrap().effects[0].keyframes["x_basis_points"],
        curve()
    );
    assert_eq!(
        remove.apply(&mut document),
        Err(OpError::MissingMotionTrack("Subject".into()))
    );
}

#[test]
fn deleted_effects_are_pruned_on_direct_and_batch_paths_before_id_reuse() {
    for batched in [false, true] {
        let mut document = fixture();
        let mut saved = track();
        saved.followers.push(follower(2, MotionTarget::Mask));
        save("Subject", saved).apply(&mut document).unwrap();
        let operations = [
            Operation::RemoveEffect {
                clip: ClipId(2),
                effect: EffectId(1),
            },
            Operation::AddEffect {
                clip: ClipId(2),
                effect: effect(1, "transform"),
            },
        ];
        if batched {
            apply_batch(&mut document, &operations).unwrap();
        } else {
            for operation in operations {
                operation.apply(&mut document).unwrap();
            }
        }
        assert_eq!(
            document.motion_tracks["Subject"].followers,
            vec![follower(2, MotionTarget::Mask)]
        );
    }
}

#[test]
fn deleted_clips_invalidate_sources_and_followers_before_clip_id_reuse() {
    for batched in [false, true] {
        let mut document = fixture();
        let mut saved = track();
        saved.source_clip = Some(ClipId(2));
        save("Subject", saved.clone()).apply(&mut document).unwrap();
        let operations = [
            Operation::DeleteClip { clip: ClipId(2) },
            add_solid(2, 5, 20),
        ];
        if batched {
            apply_batch(&mut document, &operations).unwrap();
        } else {
            for operation in operations {
                operation.apply(&mut document).unwrap();
            }
        }
        assert!(document.clip(ClipId(2)).is_some());
        saved.source_clip = None;
        saved.followers.clear();
        assert_eq!(document.motion_tracks["Subject"], saved);
    }
    let mut document = fixture();
    save("Subject", track()).apply(&mut document).unwrap();
    Operation::RemoveTrack { track: TrackId(2) }
        .apply(&mut document)
        .unwrap();
    assert!(document.motion_tracks["Subject"].followers.is_empty());
    assert_eq!(
        document.motion_tracks["Subject"].source_clip,
        Some(ClipId(1))
    );
}

#[test]
fn records_are_timeline_scoped_and_removed_with_deleted_timelines() {
    let mut document = fixture();
    Operation::AddComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
    }
    .apply(&mut document)
    .unwrap();
    let mut saved = track();
    saved.timeline = CompositeId(1);
    saved.source_clip = None;
    saved.followers.clear();
    assert!(
        save("Shot path", saved.clone())
            .apply(&mut document)
            .is_err()
    );
    save("Shot path", saved)
        .inside(CompositeId(1))
        .apply(&mut document)
        .unwrap();
    let remove = Operation::SetMotionTrack {
        name: "Shot path".into(),
        track: None,
    };
    assert!(remove.apply(&mut document).is_err());
    let mut wrong_timeline = track();
    wrong_timeline.timeline = CompositeId(1);
    assert!(
        save("Other", wrong_timeline)
            .inside(CompositeId(1))
            .apply(&mut document)
            .is_err()
    );
    let opened = document.opened_at(CompositeId(1)).unwrap();
    opened.validate().unwrap();
    assert_eq!(opened.motion_tracks, document.motion_tracks);
    Operation::RemoveComposite {
        composite: CompositeId(1),
    }
    .apply(&mut document)
    .unwrap();
    assert!(document.motion_tracks.is_empty());
    Operation::AddComposite {
        composite: CompositeId(1),
        name: "Replacement".into(),
    }
    .apply(&mut document)
    .unwrap();
    assert!(document.motion_tracks.is_empty());
}

#[test]
fn serde_defaults_pose_carried_and_omits_empty_track_maps() {
    let empty = Document::default();
    let bytes = serde_json::to_vec(&empty).unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(raw.get("motion_tracks").is_none());
    assert_eq!(serde_json::from_slice::<Document>(&bytes).unwrap(), empty);
    let operation = save("Subject", track());
    let mut raw = serde_json::to_value(&operation).unwrap();
    let sample = &mut raw["SetMotionTrack"]["track"]["samples"][0];
    assert!(sample.get("pose_carried").is_none());
    assert!(sample.get("recovered").is_none());
    assert_eq!(
        serde_json::from_value::<Operation>(raw.clone()).unwrap(),
        operation
    );
    operation_support_fields(&raw).unwrap();
    raw["SetMotionTrack"]["track"]["samples"][0]["future_flag"] = true.into();
    assert!(operation_support_fields(&raw).is_err());
    assert!(serde_json::from_value::<Operation>(raw).is_err());

    let mut document = fixture();
    operation.apply(&mut document).unwrap();
    let raw = serde_json::to_value(&document).unwrap();
    document_support_fields(&raw).unwrap();
    assert_eq!(serde_json::from_value::<Document>(raw).unwrap(), document);
}

#[test]
fn undo_redo_and_history_reload_restore_track_lifecycle_and_capacity() {
    let mut history =
        History::new(fixture(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    history
        .execute(Command::DoBatch(vec![
            Operation::SetEffectKeyframes {
                clip: ClipId(2),
                effect: EffectId(1),
                name: "x_basis_points".into(),
                curve: curve(),
            },
            save("Subject", track()),
        ]))
        .unwrap();
    let linked = history.document().as_ref().clone();
    history
        .execute(Command::DoBatch(vec![
            Operation::RemoveEffect {
                clip: ClipId(2),
                effect: EffectId(1),
            },
            Operation::AddEffect {
                clip: ClipId(2),
                effect: effect(1, "transform"),
            },
        ]))
        .unwrap();
    assert!(
        history.document().motion_tracks["Subject"]
            .followers
            .is_empty()
    );
    let encoded = history.record().encode().unwrap();
    let mut restored = Record::decode(&encoded, RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(restored.document(), history.document());
    assert!(
        restored.document_bound().decoded >= document_capacity_bytes(restored.document()).unwrap()
    );
    restored.execute(Command::Undo).unwrap();
    assert_eq!(restored.document().as_ref(), &linked);
    restored.execute(Command::Undo).unwrap();
    assert!(restored.document().motion_tracks.is_empty());
    restored.execute(Command::Redo).unwrap();
    assert_eq!(restored.document().as_ref(), &linked);
    restored.execute(Command::Redo).unwrap();
    assert_eq!(restored.document(), history.document());
}

#[test]
fn overwriting_a_source_with_identical_footage_does_not_rebind_its_recycled_id() {
    let mut document = fixture();
    document.media_pool.push(MediaAsset {
        id: AssetId(1),
        path: "source.mp4".into(),
        name: "source".into(),
        duration: TimeCode(60),
        fps: document.fps,
        kind: MediaKind::Video,
        resolution: Some(document.resolution),
        source_fingerprint: MediaSourceFingerprint::default(),
        remote_locator: None,
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    });
    let overwrite = Operation::ThreePointEdit {
        track: TrackId(1),
        asset: AssetId(1),
        source_in: Some(TimeCode::ZERO),
        source_out: Some(TimeCode(30)),
        timeline_in: Some(TimeCode::ZERO),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
    };
    overwrite.apply(&mut document).unwrap();
    let mut path = track();
    path.source_clip = Some(ClipId(3));
    save("Runner", path).apply(&mut document).unwrap();
    let source = document.clip(ClipId(3)).unwrap().clone();
    overwrite.apply(&mut document).unwrap();
    assert_eq!(document.clip(ClipId(3)), Some(&source));
    assert_eq!(document.motion_tracks["Runner"].source_clip, None);
}
