use kinewright_core::{
    AutomationCurve, BlendMode, ClipContent, ClipId, ColorContext, Command, CompositeId,
    CopiedClips, Document, Effect, EffectId, EffectUniform, FrameSampling, JournalCommand,
    Keyframe, KeyframeInterpolation, MODEL_ASSET_ID_MAX, MODEL_BYTE_LIMIT, MODEL_EFFECT,
    MODEL_FLOOR_EFFECT, MODEL_TRIANGLE_LIMIT, ModelAsset, ModelAssetId, ModelFloorLook, ModelLook,
    OpError, Operation, ParamValue, ProtectedFrames, ThreePointMode, TimeCode, TimeRemap, Track,
    TrackId, TrackKind, apply_batch, clip_time_map, document_support_fields, effect_descriptor,
    isolate_clip, model_effect, operation_support_fields,
    undo::{History, RetentionPolicy, RoleBounds},
    validate_model_asset,
};
use serde_json::json;

#[test]
fn model_operations_round_trip_and_fill_the_intrinsic_effect() {
    let mut doc = Document::default();
    for wire in [
        json!({"AddTrack":{"track":{"id":1,"kind":"Video","clips":[]}}}),
        json!({"AddModelAsset":{"asset":{
            "id":1, "title":"Phone", "source_path":"/original/phone.glb",
            "byte_len":128, "sha256":"a".repeat(64), "triangles":12,
            "animation":"Spin", "ignored_extensions":[]
        }}}),
        json!({"AddModelClip":{"model_asset":1,"track":1,"timeline_start":0,"duration":40}}),
    ] {
        let op: Operation = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&op).unwrap(), wire);
        op.apply(&mut doc).unwrap();
    }
    let clip = &doc.tracks[0].clips[0];
    assert_eq!(clip.effects.len(), 1);
    assert_eq!(clip.effects[0].name, "model");
    assert_eq!(clip.effects[0].parameters.len(), 11);
    doc.validate().unwrap();
}

const MODEL: ModelAssetId = ModelAssetId(1);
const CLIP: ClipId = ClipId(1);
const VIDEO: TrackId = TrackId(1);
const AUDIO: TrackId = TrackId(2);
const LOOK: EffectId = EffectId(1);

fn asset(digest: &str) -> ModelAsset {
    ModelAsset {
        id: MODEL,
        sha256: digest.repeat(64),
        title: "Phone".into(),
        byte_len: 144,
        source_path: "/offline/phone.glb".into(),
        triangles: 4,
        animation: Some("Spin".into()),
        ignored_extensions: vec!["EXAMPLE_material".into()],
        parts: None,
        cameras: None,
    }
}

fn track(id: TrackId, kind: TrackKind) -> Operation {
    Operation::AddTrack {
        track: Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

fn project() -> Document {
    let mut doc = Document::default();
    apply_batch(
        &mut doc,
        &[
            track(VIDEO, TrackKind::Video),
            track(AUDIO, TrackKind::Audio),
            Operation::AddModelAsset { asset: asset("a") },
        ],
    )
    .unwrap();
    doc
}

fn place(at: i64, effects: Vec<Effect>) -> Operation {
    Operation::AddModelClip {
        model_asset: MODEL,
        track: VIDEO,
        timeline_start: TimeCode(at),
        duration: TimeCode(40),
        effects,
    }
}

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn line(end: i64, start_value: i64, end_value: i64) -> AutomationCurve {
    AutomationCurve {
        keyframes: vec![key(0, start_value), key(end, end_value)],
        motion: None,
    }
}

fn animate(name: &str, curve: AutomationCurve) -> Operation {
    Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: LOOK,
        name: name.into(),
        curve,
    }
}

#[test]
fn cutting_trimming_and_pasting_preserve_model_time_and_need_the_catalog() {
    let mut doc = project();
    apply_batch(
        &mut doc,
        &[
            place(10, vec![]),
            animate("rotation_y_tenths", line(40, 0, 400)),
            Operation::SplitClip {
                clip: CLIP,
                at: TimeCode(23),
            },
            Operation::TrimClip {
                clip: ClipId(2),
                new_source: TimeCode(20)..TimeCode(38),
            },
        ],
    )
    .unwrap();
    let copy = CopiedClips::copy(&doc, &[ClipId(2)].into()).unwrap();
    assert!(!copy.stands_alone());
    assert!(
        copy.paste(&Document::default(), TimeCode(0), ThreePointMode::Overwrite)
            .is_err()
    );
    let plan = copy
        .paste(&doc, TimeCode(100), ThreePointMode::Insert)
        .unwrap();
    apply_batch(&mut doc, &plan.operations).unwrap();
    for (id, start, end) in [(CLIP, 0, 13), (ClipId(2), 20, 38), (plan.clips[0], 20, 38)] {
        let clip = doc.clip(id).unwrap();
        assert_eq!(clip.content, ClipContent::Model(MODEL.into()));
        assert_eq!(clip.source_range, TimeCode(start)..TimeCode(end));
        for frame in start..end {
            assert_eq!(
                ModelLook::at(clip, TimeCode(frame - start)).rotation_y_tenths,
                frame * 10
            );
        }
    }
    let before = doc.clone();
    let update = Operation::UpdateModelAsset { asset: asset("b") };
    update.apply(&mut doc).unwrap();
    assert!(copy.same_after(&before, &doc, Some(&JournalCommand::Do(update))));
    assert!(!copy.same_after(&before, &doc, None));
    assert!(!copy.same_after(&doc, &before, Some(&JournalCommand::Undo)));
    let remove = Operation::RemoveModelAsset { model_asset: MODEL };
    let mut reuse = doc
        .every_clip()
        .map(|clip| Operation::DeleteClip { clip: clip.id })
        .collect::<Vec<_>>();
    reuse.extend([remove, Operation::AddModelAsset { asset: asset("a") }]);
    let mut reused = doc.clone();
    apply_batch(&mut reused, &reuse).unwrap();
    assert!(!copy.same_after(&doc, &reused, Some(&JournalCommand::DoBatch(reuse))));
}

#[test]
fn metadata_has_the_same_limits_on_import_update_and_load() {
    let mut largest = asset("b");
    largest.id = ModelAssetId(MODEL_ASSET_ID_MAX);
    largest.byte_len = MODEL_BYTE_LIMIT;
    largest.triangles = MODEL_TRIANGLE_LIMIT;
    largest.title = "é".repeat(128);
    largest.animation = Some("s".repeat(256));
    largest.source_path = "界".repeat(1365) + "a";
    largest.ignored_extensions = (0..64).map(|n| format!("{n:0256}")).collect();
    validate_model_asset(&largest).unwrap();
    let mut doc = project();
    assert_eq!(doc.next_model_asset_id().unwrap(), ModelAssetId(2));
    Operation::AddModelAsset { asset: largest }
        .apply(&mut doc)
        .unwrap();
    assert_eq!(
        doc.next_model_asset_id(),
        Err(OpError::ModelAssetIdExhausted)
    );

    let invalid = [
        ("id", json!(0)),
        ("id", json!(MODEL_ASSET_ID_MAX + 1)),
        ("byte_len", json!(0)),
        ("byte_len", json!(64 * 1024 * 1024 + 1)),
        ("triangles", json!(0)),
        ("triangles", json!(500_001)),
        ("title", json!("")),
        ("title", json!("\n")),
        ("title", json!("é".repeat(129))),
        ("animation", json!("")),
        ("animation", json!("Sp\u{80}in")),
        ("animation", json!("x".repeat(257))),
        ("sha256", json!("a".repeat(63))),
        ("sha256", json!("A".repeat(64))),
        ("sha256", json!("g".repeat(64))),
        ("source_path", json!("x".repeat(4097))),
        ("ignored_extensions", json!([""])),
        ("ignored_extensions", json!(["B", "A"])),
        ("ignored_extensions", json!(["A", "A"])),
        ("ignored_extensions", json!(["EXT_\rX"])),
        ("ignored_extensions", json!(["a".repeat(257)])),
        (
            "ignored_extensions",
            json!((0..65).map(|n| format!("{n:02}")).collect::<Vec<_>>()),
        ),
    ];
    for (name, value) in invalid {
        let mut record = serde_json::to_value(asset("a")).unwrap();
        record[name] = value;
        let bad: ModelAsset = serde_json::from_value(record).unwrap();
        assert!(
            matches!(
                validate_model_asset(&bad),
                Err(OpError::InvalidModelAsset { .. })
            ),
            "{name}"
        );
        let mut empty = Document::default();
        assert!(
            Operation::AddModelAsset { asset: bad.clone() }
                .apply(&mut empty)
                .is_err()
        );
        assert_eq!(empty, Document::default());
        empty.model_assets.push(bad.clone());
        assert!(empty.validate().is_err());
        let before = doc.clone();
        assert!(
            Operation::UpdateModelAsset { asset: bad }
                .apply(&mut doc)
                .is_err()
        );
        assert_eq!(doc, before);
    }
}

#[test]
fn updates_cannot_switch_animation_or_duplicate_another_model() {
    let mut doc = project();
    let mut second = asset("b");
    second.id = ModelAssetId(2);
    second.animation = None;
    Operation::AddModelAsset {
        asset: second.clone(),
    }
    .apply(&mut doc)
    .unwrap();
    let before = doc.clone();
    for animation in [None, Some("Roll".into())] {
        let mut replacement = asset("c");
        replacement.animation = animation;
        let err = Operation::UpdateModelAsset { asset: replacement }
            .apply(&mut doc)
            .unwrap_err();
        assert_eq!(
            err,
            OpError::ModelAnimationMissing {
                model_asset: MODEL,
                animation: "Spin".into()
            }
        );
        assert!(err.to_string().contains("Spin"));
    }
    assert_eq!(
        Operation::AddModelAsset { asset: asset("c") }.apply(&mut doc),
        Err(OpError::DuplicateModelAsset(MODEL))
    );
    assert_eq!(
        Operation::UpdateModelAsset { asset: asset("b") }.apply(&mut doc),
        Err(OpError::DuplicateModelHash(second.id))
    );
    let duplicate = ModelAsset {
        id: ModelAssetId(3),
        ..asset("a")
    };
    assert_eq!(
        Operation::AddModelAsset {
            asset: duplicate.clone()
        }
        .apply(&mut doc),
        Err(OpError::DuplicateModelHash(duplicate.id))
    );
    assert_eq!(
        Operation::UpdateModelAsset {
            asset: duplicate.clone()
        }
        .apply(&mut doc),
        Err(OpError::UnknownModelAsset(duplicate.id))
    );
    assert_eq!(
        Operation::RemoveModelAsset {
            model_asset: duplicate.id
        }
        .apply(&mut doc),
        Err(OpError::UnknownModelAsset(duplicate.id))
    );
    assert_eq!(doc, before);
    doc.model_assets.push(duplicate);
    assert!(matches!(
        doc.validate(),
        Err(OpError::DuplicateModelHash(_))
    ));
    doc.model_assets[2] = asset("c");
    assert_eq!(doc.validate(), Err(OpError::DuplicateModelAsset(MODEL)));
}

#[test]
fn ordinary_history_restores_the_old_hash_and_legacy_bytes_without_files() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let legacy = &cases["AddParticleClip"]["document"];
    let original: Document = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&original).unwrap(), legacy);
    let saved = serde_json::to_vec(&original).unwrap();
    let mut history = History::new(original, RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
    let mut states = vec![saved];
    for op in [
        Operation::AddModelAsset { asset: asset("a") },
        place(60, vec![]),
        Operation::UpdateModelAsset { asset: asset("b") },
        Operation::DeleteClip { clip: ClipId(5) },
        Operation::RemoveModelAsset { model_asset: MODEL },
    ] {
        let wire = serde_json::to_value(op).unwrap();
        operation_support_fields(&wire).unwrap();
        history
            .execute(Command::Do(serde_json::from_value(wire).unwrap()))
            .unwrap();
        let bytes = serde_json::to_vec(history.document().as_ref()).unwrap();
        let restored: Document = serde_json::from_slice(&bytes).unwrap();
        document_support_fields(&serde_json::from_slice(&bytes).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(&restored, history.document().as_ref());
        states.push(bytes);
    }
    assert_eq!(states.first(), states.last());
    for i in (0..5).rev() {
        history.drop_cache();
        history.execute(Command::Undo).unwrap();
        assert_eq!(
            serde_json::to_vec(history.document().as_ref()).unwrap(),
            states[i]
        );
        if i == 2 {
            assert_eq!(history.document().model_asset(MODEL), Some(&asset("a")));
        }
    }
    for expected in &states[1..] {
        history.drop_cache();
        history.execute(Command::Redo).unwrap();
        assert_eq!(
            &serde_json::to_vec(history.document().as_ref()).unwrap(),
            expected
        );
    }
}

fn control(id: u64, name: &str, parameter: &str, value: i64) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: [(parameter.into(), ParamValue::Integer(value))].into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

#[test]
fn sparse_creation_preserves_keys_and_ids_but_damaged_loads_are_refused() {
    let mut doc = project();
    let mut partial = control(7, MODEL_EFFECT, "lens_mm", 75);
    partial
        .keyframes
        .insert("light_basis_points".into(), line(40, 0, 1000));
    place(0, vec![partial]).apply(&mut doc).unwrap();
    let clip = doc.clip(CLIP).unwrap();
    assert_eq!(clip.blend_mode, BlendMode::Normal);
    let effect = model_effect(clip).unwrap();
    assert_eq!(effect.id, EffectId(7));
    assert_eq!(effect.parameters.len(), 11);
    assert_eq!(
        ModelLook::of(&clip.effects),
        ModelLook {
            lens_mm: 75,
            ..ModelLook::default()
        }
    );
    assert_eq!(ModelLook::at(clip, TimeCode(20)).light_basis_points, 500);
    assert_eq!(
        ModelLook::of(&[effect.evaluated_at(TimeCode(20))]),
        ModelLook::at(clip, TimeCode(20))
    );
    let wire = serde_json::to_value(&doc).unwrap();
    for (path, bad) in [
        ("/tracks/0/clips/0/effects", json!([])),
        (
            "/tracks/0/clips/0/effects/0/parameters",
            json!({"lens_mm":75}),
        ),
        ("/tracks/0/clips/0/effects/0/parameters/lens_mm", json!(301)),
        (
            "/tracks/0/clips/0/effects/0/parameters/lens_mm",
            json!(true),
        ),
        (
            "/tracks/0/clips/0/effects/0/parameters/lens_mm",
            json!("50"),
        ),
        ("/tracks/0/clips/0/content", json!({"model":42})),
        ("/tracks/0/clips/0/content", json!("adjustment")),
        ("/model_assets", json!([])),
    ] {
        let mut damaged = wire.clone();
        *damaged.pointer_mut(path).unwrap() = bad;
        let loaded: Document = serde_json::from_value(damaged).unwrap();
        assert!(loaded.validate().is_err(), "{path}");
    }
}

fn upsert(name: &str, value: i64) -> Operation {
    Operation::UpsertEffectKeyframe {
        clip: CLIP,
        effect: LOOK,
        name: name.into(),
        key: key(20, value),
    }
}

#[test]
fn every_registered_control_accepts_static_values_and_keys_in_hdr() {
    let mut doc = project();
    doc.color_context = ColorContext::hdr_rec2020();
    place(0, vec![]).apply(&mut doc).unwrap();
    let controls = [
        ("x_basis_points", 5000, -20_000, 30_000),
        ("y_basis_points", 5000, -20_000, 30_000),
        ("rotation_x_tenths", 0, -36_000, 36_000),
        ("rotation_y_tenths", 0, -36_000, 36_000),
        ("rotation_z_tenths", 0, -36_000, 36_000),
        ("scale_basis_points", 10_000, 1, 100_000),
        ("lens_mm", 50, 10, 300),
        ("light_azimuth_tenths", -350, -3600, 3600),
        ("light_elevation_tenths", 450, -900, 900),
        ("light_basis_points", 10_000, 0, 100_000),
        ("surround_basis_points", 10_000, 0, 100_000),
    ];
    let descriptor = effect_descriptor(MODEL_EFFECT).unwrap();
    assert_eq!(descriptor.parameters.len(), controls.len());
    for (parameter, (name, default, min, max)) in descriptor.parameters.iter().zip(controls) {
        assert_eq!(parameter.uniform, EffectUniform::Model);
        assert_eq!(
            (
                parameter.name,
                parameter.neutral,
                parameter.min,
                parameter.max
            ),
            (name, default, min, max)
        );
        assert_eq!(
            ModelLook::default().parameters()[name],
            ParamValue::Integer(default)
        );
        let set = |value| Operation::SetEffectParam {
            clip: CLIP,
            effect: LOOK,
            name: name.into(),
            value: ParamValue::Integer(value),
        };
        for value in [min, max] {
            set(value).apply(&mut doc).unwrap();
            upsert(name, value).apply(&mut doc).unwrap();
            let clip = doc.clip(CLIP).unwrap();
            assert_eq!(
                ModelLook::at(clip, TimeCode(20)).parameters()[name],
                ParamValue::Integer(value)
            );
            assert_eq!(
                ModelLook::of(&clip.effects).parameters()[name],
                ParamValue::Integer(value)
            );
        }
        let before = doc.clone();
        for value in [min - 1, max + 1] {
            for change in [set(value), upsert(name, value)] {
                assert!(
                    matches!(
                        change.apply(&mut doc),
                        Err(OpError::EffectParamOutOfRange { .. })
                    ),
                    "{name} {value}"
                );
                assert_eq!(doc, before);
            }
        }
        animate(name, line(40, min, max)).apply(&mut doc).unwrap();
        assert_eq!(
            ModelLook::at(doc.clip(CLIP).unwrap(), TimeCode(20)).parameters()[name],
            ParamValue::Integer((min + max + 1) / 2)
        );
    }
}

#[test]
fn only_model_clips_own_one_fixed_on_model_effect_and_cannot_play_audio() {
    let mut doc = project();
    place(0, vec![]).apply(&mut doc).unwrap();
    assert!(!doc.clip_has_sound(doc.clip(CLIP).unwrap(), TrackKind::Video, false));
    let extra = control(2, MODEL_EFFECT, "lens_mm", 90);
    let before = doc.clone();
    for invalid in [
        Operation::AddEffect {
            clip: CLIP,
            effect: extra.clone(),
        },
        Operation::RemoveEffect {
            clip: CLIP,
            effect: LOOK,
        },
        Operation::SetEffectEnabled {
            clip: CLIP,
            effect: LOOK,
            enabled: false,
        },
        upsert("enabled", 1),
        place(40, vec![extra, control(3, MODEL_EFFECT, "lens_mm", 90)]),
    ] {
        assert!(matches!(
            invalid.apply(&mut doc),
            Err(OpError::InvalidModel { .. })
        ));
        assert_eq!(doc, before);
    }
    for invalid in [
        Operation::AddModelClip {
            model_asset: MODEL,
            track: AUDIO,
            timeline_start: TimeCode(0),
            duration: TimeCode(1),
            effects: vec![],
        },
        Operation::MoveClip {
            clip: CLIP,
            to_track: AUDIO,
            to: TimeCode(40),
        },
    ] {
        assert_eq!(
            invalid.apply(&mut doc),
            Err(OpError::ModelOnAudioTrack(AUDIO))
        );
    }
    for invalid in [
        Operation::SetClipAudio {
            clip: CLIP,
            gain_tenth_db: 10,
            fade_in_frames: TimeCode(0),
            fade_out_frames: TimeCode(0),
        },
        Operation::SetClipGainEnvelope {
            clip: CLIP,
            curve: None,
        },
    ] {
        assert_eq!(
            invalid.apply(&mut doc),
            Err(OpError::ModelClipHasNoAudio(CLIP))
        );
    }
    assert_eq!(doc, before);
    Operation::SetClipEnabled {
        clip: CLIP,
        enabled: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert!(!doc.clip(CLIP).unwrap().is_enabled_at(TimeCode(0)));
    assert_eq!(doc.model_asset_references(MODEL), [CLIP]);
    assert_eq!(
        Operation::RemoveModelAsset { model_asset: MODEL }.apply(&mut doc),
        Err(OpError::ModelAssetInUse {
            model_asset: MODEL,
            clip: CLIP
        })
    );
}

#[test]
fn saved_moves_refit_on_copy_and_trim_without_changing_the_model_or_effect_id() {
    let mut doc = project();
    let second = ModelAssetId(2);
    let mut saved = line(19, 0, 3600);
    saved
        .fit_motion(
            ProtectedFrames { intro: 3, outro: 3 },
            TimeCode(20),
            TimeCode(40),
        )
        .unwrap();
    let restored: AutomationCurve =
        serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    assert_eq!(restored, saved);
    let copy = |to, names| Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: ClipId(to),
        names,
        include_keyframes: true,
    };
    apply_batch(
        &mut doc,
        &[
            Operation::AddModelAsset {
                asset: ModelAsset {
                    id: second,
                    ..asset("b")
                },
            },
            place(0, vec![]),
            animate("rotation_z_tenths", restored),
            Operation::AddModelClip {
                model_asset: second,
                track: VIDEO,
                timeline_start: TimeCode(40),
                duration: TimeCode(30),
                effects: vec![control(6, "opacity", "percent", 75)],
            },
            Operation::AddSolidClip {
                track: VIDEO,
                timeline_start: TimeCode(80),
                duration: TimeCode(40),
                color: kinewright_core::SolidColor::default(),
            },
            copy(2, None),
            copy(3, None),
        ],
    )
    .unwrap();
    for duration in [30, 20] {
        let clip = doc.clip(ClipId(2)).unwrap();
        assert_eq!(clip.content, ClipContent::Model(second.into()));
        let intrinsic = model_effect(clip).unwrap();
        assert_eq!(intrinsic.id, EffectId(7));
        assert_eq!(clip.effects[1].name, "opacity");
        let curve = &intrinsic.keyframes["rotation_z_tenths"];
        assert!(curve.motion.is_some());
        assert_eq!(curve.keyframes[1].at, TimeCode(duration - 1));
        assert_eq!(
            ModelLook::at(clip, TimeCode(duration - 1)).rotation_z_tenths,
            3600
        );
        if duration == 30 {
            Operation::TrimClip {
                clip: ClipId(2),
                new_source: TimeCode(0)..TimeCode(20),
            }
            .apply(&mut doc)
            .unwrap();
        }
    }
    assert!(model_effect(doc.clip(ClipId(3)).unwrap()).is_none());
    assert!(matches!(
        copy(3, Some(vec![MODEL_EFFECT.into()])).apply(&mut doc),
        Err(OpError::InvalidModel { .. })
    ));
    Operation::ClearEffectKeyframes {
        clip: CLIP,
        effect: LOOK,
        name: "rotation_z_tenths".into(),
    }
    .apply(&mut doc)
    .unwrap();
    upsert("rotation_z_tenths", 45).apply(&mut doc).unwrap();
    Operation::RemoveEffectKeyframe {
        clip: CLIP,
        effect: LOOK,
        name: "rotation_z_tenths".into(),
        at: TimeCode(20),
    }
    .apply(&mut doc)
    .unwrap();
    let original = doc.clip(CLIP).unwrap();
    assert_eq!(ModelLook::of(&original.effects).rotation_z_tenths, 45);
    assert!(model_effect(original).unwrap().keyframes.is_empty());
}

#[test]
fn shot_edits_keep_project_references_and_follow_the_retimed_shot_clock() {
    let mut doc = Document::default();
    let shot = CompositeId(1);
    let remove = Operation::RemoveModelAsset { model_asset: MODEL };
    apply_batch(
        &mut doc,
        &[
            track(TrackId(2), TrackKind::Video),
            Operation::AddComposite {
                composite: shot,
                name: "Phone".into(),
            },
            track(VIDEO, TrackKind::Video).inside(shot),
            Operation::AddModelAsset { asset: asset("a") }.inside(shot),
            place(4, vec![]).inside(shot),
            animate("x_basis_points", line(40, 0, 4000)).inside(shot),
            Operation::SetClipEnabled {
                clip: CLIP,
                enabled: false,
            }
            .inside(shot),
        ],
    )
    .unwrap();
    assert_eq!(doc.model_asset_references(MODEL), [CLIP]);
    for edit in [remove.clone(), remove.inside(shot)] {
        assert_eq!(
            edit.apply(&mut doc),
            Err(OpError::ModelAssetInUse {
                model_asset: MODEL,
                clip: CLIP
            })
        );
    }
    apply_batch(
        &mut doc,
        &[
            Operation::SetClipEnabled {
                clip: CLIP,
                enabled: true,
            }
            .inside(shot),
            Operation::UpdateModelAsset { asset: asset("b") }.inside(shot),
            Operation::AddCompositeClip {
                track: TrackId(2),
                composite: shot,
                at: TimeCode(10),
                source: TimeCode(4)..TimeCode(44),
            },
            Operation::SetClipSpeed {
                clip: ClipId(2),
                speed_percent: 200,
            },
        ],
    )
    .unwrap();
    let isolated = isolate_clip(&doc, CLIP).unwrap();
    assert_eq!(isolated.document.model_asset(MODEL), Some(&asset("b")));
    let verify = |doc: &Document, reversed: bool| {
        let parent = doc.clip(ClipId(2)).unwrap();
        let shot = doc.composite_timeline(shot).unwrap();
        let model = &shot.tracks[0].clips[0];
        let clock = clip_time_map(shot.fps, parent).unwrap();
        assert_eq!(doc.clip_duration(parent).unwrap(), TimeCode(20));
        for t in 0..20 {
            let frame = clock
                .moment(&parent.source_range, TimeCode(t), doc.fps)
                .unwrap()
                .frame;
            let local = TimeCode(frame.0 - model.timeline_start.0);
            let expected = if reversed { 38 - 2 * t } else { 2 * t };
            assert_eq!(ModelLook::at(model, local).x_basis_points, 100 * expected);
        }
    };
    verify(&doc, false);
    Operation::SetClipTimeRemap {
        clip: ClipId(2),
        remap: TimeRemap {
            duration: TimeCode(20),
            curve: line(19, 42_000, 4000),
            sampling: FrameSampling::Nearest,
            fractions: None,
        },
    }
    .apply(&mut doc)
    .unwrap();
    verify(&doc, true);
    let nested = CopiedClips::copy(&doc, &[ClipId(2)].into()).unwrap();
    let before = doc.clone();
    Operation::UpdateModelAsset { asset: asset("c") }
        .apply(&mut doc)
        .unwrap();
    assert!(!nested.same_after(&before, &doc, None));
    let opened = doc.opened_at(shot).unwrap();
    let copied = CopiedClips::copy(&opened, &[CLIP].into()).unwrap();
    let plan = copied
        .paste(&doc, TimeCode(50), ThreePointMode::Overwrite)
        .unwrap();
    apply_batch(&mut doc, &plan.operations).unwrap();
    assert_eq!(doc.model_asset_references(MODEL), [plan.clips[0], CLIP]);
}

#[test]
fn rolling_a_split_preserves_the_model_pose_on_both_sides() {
    let mut cut = project();
    apply_batch(
        &mut cut,
        &[
            place(10, vec![]),
            animate("rotation_y_tenths", line(40, 0, 400)),
            Operation::SplitClip {
                clip: CLIP,
                at: TimeCode(30),
            },
        ],
    )
    .unwrap();
    for at in [25, 35] {
        let mut doc = cut.clone();
        Operation::RollEdit {
            left_clip: CLIP,
            right_clip: ClipId(2),
            to: TimeCode(at),
        }
        .apply(&mut doc)
        .unwrap();
        doc.validate().unwrap();
        let left = doc.clip(CLIP).unwrap();
        let right = doc.clip(ClipId(2)).unwrap();
        assert_eq!(left.source_range, TimeCode(0)..TimeCode(at - 10));
        assert_eq!(right.source_range, TimeCode(at - 10)..TimeCode(40));
        assert_eq!(right.timeline_start, TimeCode(at));
        for frame in 10..50 {
            let clip = if frame < at { left } else { right };
            let local = TimeCode(frame - clip.timeline_start.frames());
            assert_eq!(
                clip.source_range.start.frames() + local.frames(),
                frame - 10
            );
        }
        assert_eq!(
            ModelLook::at(right, TimeCode(39 - (at - 10))).rotation_y_tenths,
            390
        );
    }
}

const FLOOR: EffectId = EffectId(2);

fn shadow() -> Effect {
    control(FLOOR.0, MODEL_FLOOR_EFFECT, "height_basis_points", -250)
}

#[test]
fn a_model_can_add_disable_copy_and_remove_one_optional_floor() {
    let mut doc = project();
    let read = |doc: &Document, id| ModelFloorLook::of(&doc.clip(ClipId(id)).unwrap().effects);
    let copy = |to, names| Operation::CopyClipAttributes {
        from_clip: CLIP,
        to_clip: ClipId(to),
        names,
        include_keyframes: true,
    };
    place(0, vec![]).apply(&mut doc).unwrap();
    assert_eq!(read(&doc, 1), None);
    apply_batch(
        &mut doc,
        &[
            Operation::AddEffect {
                clip: CLIP,
                effect: shadow(),
            },
            place(40, vec![]),
            Operation::AddSolidClip {
                track: VIDEO,
                timeline_start: TimeCode(80),
                duration: TimeCode(40),
                color: kinewright_core::SolidColor::default(),
            },
            copy(2, Some(vec![MODEL_FLOOR_EFFECT.into()])),
            copy(3, None),
        ],
    )
    .unwrap();
    let sparse = ModelFloorLook {
        height_basis_points: -250,
        ..ModelFloorLook::default()
    };
    assert_eq!(read(&doc, 1), Some(sparse));
    assert_eq!(read(&doc, 2), Some(sparse));
    assert!(doc.clip(ClipId(3)).unwrap().effects.is_empty());
    Operation::SetEffectEnabled {
        clip: CLIP,
        effect: FLOOR,
        enabled: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(read(&doc, 1), None);
    let before = doc.clone();
    for invalid in [
        Operation::AddEffect {
            clip: CLIP,
            effect: Effect {
                id: EffectId(3),
                ..shadow()
            },
        },
        Operation::AddEffect {
            clip: ClipId(3),
            effect: Effect {
                enabled: false,
                ..shadow()
            },
        },
        copy(3, Some(vec![MODEL_FLOOR_EFFECT.into()])),
    ] {
        assert!(matches!(
            invalid.apply(&mut doc),
            Err(OpError::InvalidModel { .. })
        ));
        assert_eq!(doc, before);
    }
    Operation::RemoveEffect {
        clip: CLIP,
        effect: FLOOR,
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(read(&doc, 1), None);
    assert_eq!(doc.clip(CLIP).unwrap().effects.len(), 1);
    assert_eq!(read(&doc, 2), Some(sparse));
}

#[test]
fn all_floor_controls_use_model_uniforms_and_accept_sdr_and_hdr_keys() {
    let controls = [
        ("height_basis_points", 0, -30_000, 30_000),
        ("tilt_tenths", 0, -800, 800),
        ("opacity_basis_points", 4500, 0, 10_000),
        ("softness_basis_points", 600, 0, 5000),
    ];
    assert_eq!(MODEL_FLOOR_EFFECT, "model_floor");
    let descriptor = effect_descriptor(MODEL_FLOOR_EFFECT).unwrap();
    assert_eq!(descriptor.parameters.len(), controls.len());
    for context in [ColorContext::default(), ColorContext::hdr_rec2020()] {
        let mut doc = project();
        doc.color_context = context;
        place(0, vec![shadow()]).apply(&mut doc).unwrap();
        for (param, (name, default, min, max)) in descriptor.parameters.iter().zip(controls) {
            assert_eq!(param.uniform, EffectUniform::Model);
            assert_eq!(
                (param.name, param.neutral, param.min, param.max),
                (name, default, min, max)
            );
            assert_eq!(
                ModelFloorLook::default().parameters()[name],
                ParamValue::Integer(default)
            );
            let set = |value| Operation::SetEffectParam {
                clip: CLIP,
                effect: FLOOR,
                name: name.into(),
                value: ParamValue::Integer(value),
            };
            let upsert = |at, value| Operation::UpsertEffectKeyframe {
                clip: CLIP,
                effect: FLOOR,
                name: name.into(),
                key: key(at, value),
            };
            for (start, end) in [(min, max), (max, min)] {
                apply_batch(&mut doc, &[set(start), upsert(0, start), upsert(20, end)]).unwrap();
                let effects = &doc.clip(CLIP).unwrap().effects;
                for (at, expected) in [(10, i64::midpoint(start, end)), (20, end)] {
                    let frame = effects
                        .iter()
                        .map(|effect| effect.evaluated_at(TimeCode(at)))
                        .collect::<Vec<_>>();
                    assert_eq!(
                        ModelFloorLook::of(&frame).unwrap().parameters()[name],
                        ParamValue::Integer(expected)
                    );
                }
            }
            for value in [min - 1, max + 1] {
                for change in [set(value), upsert(20, value)] {
                    assert!(matches!(
                        change.apply(&mut doc),
                        Err(OpError::EffectParamOutOfRange { .. })
                    ));
                }
            }
        }
    }
}

#[path = "bl1_core/shutter.rs"]
mod shutter;
