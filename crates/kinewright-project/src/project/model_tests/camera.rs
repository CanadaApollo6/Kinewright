use super::*;
use crate::operation_inputs::{ManualInputs, requires_model_store};
use kinewright_core::{
    AudioBus, AudioBusId, AudioMaster, AutomationCurve, Clip, ClipId, Command, CompositeId, Effect,
    EffectId, Event, Keyframe, KeyframeInterpolation, MODEL_EFFECT, MODEL_SHUTTER_EFFECT,
    MatchedCamera, ModelAsset, ModelAssetId, ModelCamera, ModelClip, ModelFloorLook, ModelScreen,
    ModelShutterLook, OpError, Operation, ParamValue, ParticlePreset, PastedClip, ShapeKind,
    SolidColor, ThreePointMode, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{ModelStore, model_camera_fixture, test_support::TempDirectory};
use std::collections::BTreeMap;

fn camera_glb(right_x: f32) -> Vec<u8> {
    let mut bytes = model_camera_fixture();
    let bin_start = bytes.len() - 152;
    assert_eq!(
        f32::from_le_bytes(bytes[bin_start + 12..bin_start + 16].try_into().unwrap()),
        1.0
    );
    bytes[bin_start + 12..bin_start + 16].copy_from_slice(&right_x.to_le_bytes());
    bytes
}

fn blank_json_fragment(bytes: &mut [u8], needle: &[u8]) {
    let mut found = false;
    while let Some(pos) = bytes
        .windows(needle.len())
        .position(|window| window == needle)
    {
        bytes[pos..pos + needle.len()].fill(b' ');
        found = true;
    }
    assert!(found, "expected GLB JSON fragment");
}

fn import_camera(store: &ModelStore, path: &Path, right_x: f32) -> ModelAsset {
    fs::write(path, camera_glb(right_x)).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
}

fn import_unnamed_camera(store: &ModelStore, path: &Path, right_x: f32) -> ModelAsset {
    let mut bytes = camera_glb(right_x);
    blank_json_fragment(&mut bytes, br#""name":"Dolly","#);
    fs::write(path, bytes).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
}

fn import_without_camera(store: &ModelStore, path: &Path, right_x: f32) -> ModelAsset {
    let mut bytes = camera_glb(right_x);
    blank_json_fragment(&mut bytes, br#""camera":0,"#);
    fs::write(path, bytes).unwrap();
    store.import(path, ModelAssetId(1)).unwrap()
}

fn shutter_effect(id: u64, degrees: i64) -> Effect {
    Effect {
        id: EffectId(id),
        name: MODEL_SHUTTER_EFFECT.into(),
        parameters: ModelShutterLook {
            shutter_degrees: degrees,
        }
        .parameters(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn brightness_effect(id: u64) -> Effect {
    Effect {
        id: EffectId(id),
        name: "brightness".into(),
        parameters: BTreeMap::from([("amount_basis_points".into(), ParamValue::Integer(100))]),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn matched_camera() -> MatchedCamera {
    MatchedCamera {
        lens_um: 45_500,
        tilt_mdeg: -12_000,
        yaw_mdeg: -3_500,
        roll_mdeg: 250,
        center_x_ppm: -100_000,
        center_y_ppm: 500_000,
    }
}

fn solid_clip(id: u64, effects: Vec<Effect>) -> Clip {
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    };
    Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode(0),
        duration: TimeCode(30),
        color: SolidColor { r: 4, g: 5, b: 6 },
    }
    .apply(&mut doc)
    .unwrap();
    let mut clip = doc.tracks[0].clips.remove(0);
    clip.id = ClipId(id);
    clip.effects = effects;
    clip
}

fn model_clip_with(
    asset: &ModelAsset,
    camera: Option<ModelCamera>,
    screen: Option<ModelScreen>,
) -> Clip {
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    let mut ops = vec![Operation::AddModelClip {
        model_asset: asset.id,
        track: TrackId(1),
        timeline_start: TimeCode(0),
        duration: TimeCode(30),
        effects: vec![],
    }];
    if screen.is_some() {
        ops.insert(
            0,
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
        );
        ops.push(Operation::SetModelScreen {
            clip: ClipId(1),
            screen,
        });
    }
    if camera.is_some() {
        ops.push(Operation::SetModelCamera {
            clip: ClipId(1),
            camera,
        });
    }
    kinewright_core::apply_batch(&mut doc, &ops).unwrap();
    doc.tracks[0].clips.remove(0)
}

fn effect_bearing_refusals(effect: &Effect) -> Vec<Operation> {
    let mut ops = vec![
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect.clone(),
        },
        Operation::InsertEffect {
            clip: ClipId(1),
            index: 0,
            effect: effect.clone(),
        },
        Operation::AddAdjustmentClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![effect.clone()],
        },
        Operation::AddShapeClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            shape: ShapeKind::Rectangle,
            effects: vec![effect.clone()],
        },
        Operation::AddParticleClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            preset: ParticlePreset::Dust,
            effects: vec![effect.clone()],
        },
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: AudioBusId(1),
                name: "Bus".into(),
                tracks: vec![],
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![effect.clone()],
                ducking_sidechain_tracks: vec![],
            },
        },
        Operation::SetAudioMaster {
            master: AudioMaster {
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![effect.clone()],
            },
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(9),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![solid_clip(9, vec![effect.clone()])],
            },
        },
        Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip: solid_clip(10, vec![effect.clone()]),
            }],
            remove: vec![],
        },
        Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(2),
            names: Some(vec![effect.name.clone()]),
            include_keyframes: false,
        },
    ];
    ops.push(ops[0].clone().inside(CompositeId(1)));
    ops.push(ops[1].clone().inside(CompositeId(1)));
    ops.push(ops[2].clone().inside(CompositeId(1)));
    ops.push(ops[9].clone().inside(CompositeId(1)));
    ops
}

fn ordinary_non_model_controls() -> Vec<Operation> {
    let bright = brightness_effect(5);
    let plain_solid = solid_clip(11, vec![bright.clone()]);
    vec![
        Operation::AddEffect {
            clip: ClipId(1),
            effect: bright.clone(),
        },
        Operation::InsertEffect {
            clip: ClipId(1),
            index: 0,
            effect: bright.clone(),
        },
        Operation::AddAdjustmentClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![bright.clone()],
        },
        Operation::AddShapeClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            shape: ShapeKind::Rectangle,
            effects: vec![bright.clone()],
        },
        Operation::AddParticleClip {
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            preset: ParticlePreset::Dust,
            effects: vec![],
        },
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: AudioBusId(1),
                name: "Dialogue".into(),
                tracks: vec![],
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![],
                ducking_sidechain_tracks: vec![],
            },
        },
        Operation::SetAudioMaster {
            master: AudioMaster {
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![],
            },
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(8),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![plain_solid.clone()],
            },
        },
        Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip: plain_solid,
            }],
            remove: vec![],
        },
        Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(2),
            names: None,
            include_keyframes: true,
        },
        Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(2),
            names: Some(vec!["brightness".into()]),
            include_keyframes: false,
        },
    ]
}

#[test]
fn studio_refuses_camera_shutter_and_effect_bearing_operations() {
    let dir = TempDirectory::new("bl1-cam-studio-ops");
    let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    let asset = import_camera(&store, &dir.path("rig.glb"), 1.0);
    let key = asset.cameras.as_ref().unwrap()[0].clone();
    let part = asset.parts.as_ref().unwrap()[0].clone();
    let file_cam = ModelCamera::File { key };
    let matched = ModelCamera::Matched(matched_camera());
    let screen = ModelScreen {
        part,
        shot: CompositeId(1),
    };

    let camera_only_clip = model_clip_with(&asset, Some(matched.clone()), None);
    let screened_camera_clip = model_clip_with(&asset, Some(file_cam.clone()), Some(screen));
    let model_fx = camera_only_clip
        .effects
        .iter()
        .find(|effect| effect.name == MODEL_EFFECT)
        .unwrap()
        .clone();
    let floor_fx = floor_effect(2, ModelFloorLook::default());
    let shutter_fx = shutter_effect(3, 180);

    let mut refused = vec![
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: Some(matched),
        },
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: Some(file_cam),
        },
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: None,
        },
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: None,
        }
        .inside(CompositeId(1)),
        Operation::InComposite {
            composite: CompositeId(2),
            operation: Box::new(
                Operation::SetModelCamera {
                    clip: ClipId(1),
                    camera: None,
                }
                .inside(CompositeId(1)),
            ),
        },
        Operation::AddTrack {
            track: Track {
                id: TrackId(7),
                name: None,
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![camera_only_clip.clone()],
            },
        },
        Operation::PasteClips {
            mode: ThreePointMode::Insert,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip: camera_only_clip,
            }],
            remove: vec![],
        },
        Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip: screened_camera_clip,
            }],
            remove: vec![],
        }
        .inside(CompositeId(1)),
    ];
    for effect in [&model_fx, &floor_fx, &shutter_fx] {
        refused.extend(effect_bearing_refusals(effect));
    }

    let inputs = ManualInputs::fixture();
    for op in refused {
        assert!(requires_model_store(&op), "must refuse in Studio: {op:?}");
        assert!(!ManualInputs::imports(std::slice::from_ref(&op)));
        assert_eq!(
            inputs.check(&[op]).unwrap_err(),
            crate::operation_history::Error::StudioModelsUnsupported
        );
    }
    for op in ordinary_non_model_controls() {
        assert!(!requires_model_store(&op), "must allow in Studio: {op:?}");
        assert_eq!(inputs.check(&[op]), Ok(()));
    }
}

fn assert_dangling_studio_envelopes_refused(before: &str) {
    use crate::bundle::{
        BundleError, BundleWriteAdmission, STUDIO_MODELS_UNSUPPORTED, require_studio_document,
    };

    let mut base: serde_json::Value = serde_json::from_str(before).unwrap();
    base["format_version"] = 3.into();
    base["studio"] = serde_json::json!({});

    // Full document and dangling camera clip with model_assets removed.
    for keep_catalog in [true, false] {
        let mut env = base.clone();
        if !keep_catalog {
            env.as_object_mut().unwrap().remove("model_assets").unwrap();
        }
        let admission =
            BundleWriteAdmission::from_bytes(None, serde_json::to_vec(&env).unwrap()).unwrap();
        assert_eq!(admission.refusal(), Some(STUDIO_MODELS_UNSUPPORTED));
    }

    // Dangling model_shutter on a solid clip and on audio_master without any model asset/clip.
    let mut shutter_only_solid = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![solid_clip(1, vec![shutter_effect(2, 180)])],
        }],
        ..Document::default()
    };
    assert!(matches!(
        require_studio_document(&shutter_only_solid),
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_MODELS_UNSUPPORTED
    ));
    let mut solid_env = serde_json::to_value(&shutter_only_solid).unwrap();
    solid_env["format_version"] = 3.into();
    solid_env["studio"] = serde_json::json!({});
    let admission =
        BundleWriteAdmission::from_bytes(None, serde_json::to_vec(&solid_env).unwrap()).unwrap();
    assert_eq!(admission.refusal(), Some(STUDIO_MODELS_UNSUPPORTED));

    shutter_only_solid.tracks[0].clips.clear();
    shutter_only_solid.audio_mix.master.effects = vec![shutter_effect(3, 90)];
    assert!(matches!(
        require_studio_document(&shutter_only_solid),
        Err(BundleError::Unsupported(reason)) if reason == STUDIO_MODELS_UNSUPPORTED
    ));
}

#[test]
fn studio_refuses_camera_and_shutter_projects_and_dangling_envelopes() {
    use crate::{
        bundle::{BundleError, BundleWriteAdmission, ProjectBundle},
        editing_session::{Ja1EditingSession, OrdinaryCopy},
        storage_budget::StorageLimits,
    };

    let dir = TempDirectory::new("bl1-studio-camera");
    let project = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let asset = import_camera(&store, &dir.path("rig.glb"), 1.0);
    let key = asset.cameras.as_ref().unwrap()[0].clone();
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut doc,
        &[
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![shutter_effect(2, 180)],
            },
            Operation::SetModelCamera {
                clip: ClipId(1),
                camera: Some(ModelCamera::File { key }),
            },
        ],
    )
    .unwrap();
    let before = serialize_project_document(&doc).unwrap();
    write_project_document(&doc, &project, None).unwrap();

    let refusal = OrdinaryCopy::prepare(
        dir.root(),
        doc.clone().into(),
        None,
        StorageLimits::default(),
    )
    .err()
    .unwrap();
    assert!(refusal.to_string().contains("Studio"));
    let core = Core::for_test(doc).unwrap();
    let admission = BundleWriteAdmission::read(&project).unwrap();
    assert!(matches!(
        ProjectBundle::activate(&project, admission, core.history_pool()),
        Err(BundleError::Unsupported(reason)) if reason.contains("model")
    ));
    assert_dangling_studio_envelopes_refused(&before);

    let durable = TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "bl1-studio-cam-persist",
    );
    let mut session_store =
        crate::bundle_copy::SessionStore::create(durable.root(), StorageLimits::default()).unwrap();
    assert_eq!(
        core.export_history()
            .unwrap()
            .persist(session_store.store_mut(), |_| Ok(None))
            .err()
            .unwrap(),
        crate::operation_history::Error::StudioModelsUnsupported
    );
    assert_eq!(fs::read(&project).unwrap(), before.as_bytes());
    let empty = Core::for_test(Document::default()).unwrap();
    empty
        .request(Command::Do(Operation::AddModelAsset { asset }))
        .unwrap();
    empty.request(Command::Undo).unwrap();
    assert!(matches!(
        Ja1EditingSession::new(dir.root(), &empty, StorageLimits::default()),
        Err(BundleError::Unsupported(reason)) if reason.contains("model")
    ));
}

#[test]
fn legacy_plain_bytes_survive_matched_camera_with_omitted_screen() {
    let dir = TempDirectory::new("bl1-legacy-plain-cam");
    let path = dir.path("plain.kinewright");
    let store = ModelStore::for_project(&path).unwrap();
    let registered = import_camera(&store, &dir.path("rig.glb"), 1.0);
    let legacy_plain = ModelAsset {
        parts: None,
        cameras: None,
        ..registered.clone()
    };
    store.verify(&legacy_plain).unwrap();
    let wrong_cameras = ModelAsset {
        cameras: Some(vec![]),
        ..registered
    };
    assert!(store.verify(&wrong_cameras).is_err());

    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![legacy_plain.clone()],
        ..Document::default()
    };
    Operation::AddModelClip {
        model_asset: legacy_plain.id,
        track: TrackId(1),
        timeline_start: TimeCode(0),
        duration: TimeCode(30),
        effects: vec![],
    }
    .apply(&mut doc)
    .unwrap();
    write_project_document(&doc, &path, None).unwrap();
    let plain_bytes = fs::read_to_string(&path).unwrap();
    assert!(!plain_bytes.contains("\"parts\""));
    assert!(!plain_bytes.contains("\"cameras\""));
    let plain_json: serde_json::Value = serde_json::from_str(&plain_bytes).unwrap();
    assert_eq!(
        plain_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": 1})
    );

    let (reopened, _, _) = load_document(&path).unwrap();
    assert_eq!(reopened, doc);
    assert_eq!(serialize_project_document(&reopened).unwrap(), plain_bytes);

    let core = Core::for_test(reopened).unwrap();
    let matched = ModelCamera::Matched(matched_camera());
    core.request(Command::Do(Operation::SetModelCamera {
        clip: ClipId(1),
        camera: Some(matched.clone()),
    }))
    .unwrap();
    let with_cam = live(&core);
    let cam_bytes = serialize_project_document(&with_cam).unwrap();
    let cam_json: serde_json::Value = serde_json::from_str(&cam_bytes).unwrap();
    assert!(
        cam_json["tracks"][0]["clips"][0]["content"]["model"]
            .get("screen")
            .is_none(),
        "camera-only placement omits absent screen"
    );
    assert_eq!(
        cam_json["tracks"][0]["clips"][0]["content"]["model"]["camera"],
        serde_json::to_value(&matched).unwrap()
    );
    assert!(!cam_bytes.contains("\"cameras\""));

    core.request(Command::Do(Operation::SetModelCamera {
        clip: ClipId(1),
        camera: None,
    }))
    .unwrap();
    assert_eq!(
        serialize_project_document(&live(&core)).unwrap(),
        plain_bytes
    );
}

fn write_legacy_screen_only_project(
    path: &Path,
    legacy_screen: &ModelAsset,
    screen: &ModelScreen,
) -> (Document, String) {
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![legacy_screen.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut doc,
        &[
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: legacy_screen.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![],
            },
            Operation::SetModelScreen {
                clip: ClipId(1),
                screen: Some(screen.clone()),
            },
        ],
    )
    .unwrap();
    write_project_document(&doc, path, None).unwrap();
    let screen_bytes = fs::read_to_string(path).unwrap();
    assert!(screen_bytes.contains("\"parts\""));
    assert!(!screen_bytes.contains("\"cameras\""));
    let screen_json: serde_json::Value = serde_json::from_str(&screen_bytes).unwrap();
    assert_eq!(
        screen_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": {"asset": 1, "screen": {"part": screen.part, "shot": 1}}})
    );
    (doc, screen_bytes)
}

fn assert_clear_screen_then_camera_wire(core: &Core, key: &str) {
    core.request(Command::Do(Operation::SetModelScreen {
        clip: ClipId(1),
        screen: None,
    }))
    .unwrap();
    let cam_only = serialize_project_document(&live(core)).unwrap();
    let cam_only_json: serde_json::Value = serde_json::from_str(&cam_only).unwrap();
    assert_eq!(
        cam_only_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": {"asset": 1, "camera": {"file": {"key": key}}}})
    );
    core.request(Command::Do(Operation::SetModelCamera {
        clip: ClipId(1),
        camera: None,
    }))
    .unwrap();
    let cleared_json: serde_json::Value =
        serde_json::from_str(&serialize_project_document(&live(core)).unwrap()).unwrap();
    assert_eq!(
        cleared_json["tracks"][0]["clips"][0]["content"],
        serde_json::json!({"model": 1})
    );
}

#[test]
fn legacy_screen_only_bytes_register_file_camera_and_preserve_screen() {
    let dir = TempDirectory::new("bl1-legacy-screen-cam");
    let legacy_path = dir.path("screen-only.kinewright");
    let store = ModelStore::for_project(&legacy_path).unwrap();
    let registered = import_camera(&store, &dir.path("rig.glb"), 1.0);
    let part = registered.parts.as_ref().unwrap()[0].clone();
    let key = registered.cameras.as_ref().unwrap()[0].clone();
    assert!(part.starts_with("Display#"));
    assert!(key.starts_with("Dolly#"));
    let legacy_screen = ModelAsset {
        cameras: None,
        ..registered.clone()
    };
    store.verify(&legacy_screen).unwrap();

    let screen = ModelScreen {
        part,
        shot: CompositeId(1),
    };
    let (doc, screen_bytes) =
        write_legacy_screen_only_project(&legacy_path, &legacy_screen, &screen);
    let (reopened, _, _) = load_document(&legacy_path).unwrap();
    assert_eq!(reopened, doc);
    assert_eq!(reopened.model_assets[0].cameras, None);
    assert_eq!(serialize_project_document(&reopened).unwrap(), screen_bytes);

    let core = Core::for_test(reopened).unwrap();
    let file_cam = ModelCamera::File { key: key.clone() };
    let set_cam = Operation::SetModelCamera {
        clip: ClipId(1),
        camera: Some(file_cam.clone()),
    };
    let rev = core.change_id().unwrap().revision;
    assert!(matches!(
        core.request(Command::Do(set_cam.clone())).unwrap(),
        Event::OpRejected {
            error: OpError::ModelCameraMissing { clip: ClipId(1), key: ref missing },
            ..
        } if missing == &key
    ));
    assert_eq!(core.change_id().unwrap().revision, rev);

    let register_and_select = vec![
        Operation::UpdateModelAsset {
            asset: registered.clone(),
        },
        set_cam,
    ];
    let Event::DocumentChanged { doc: selected, .. } = core
        .request(Command::DoBatchIfRevision {
            expected: rev,
            operations: register_and_select.clone(),
        })
        .unwrap()
    else {
        panic!("registration + SetModelCamera batch rejected");
    };
    assert_eq!(
        selected.tracks[0].clips[0].content,
        ClipContent::Model(ModelClip::Camera {
            asset: registered.id,
            camera: Box::new(file_cam),
            screen: Some(Box::new(screen)),
        })
    );
    let saved_path = dir.path("camera.kinewright");
    let old = LutStore::for_project(&legacy_path).unwrap();
    save(&core, &saved_path, &old).unwrap();
    assert_eq!(load_document(&saved_path).unwrap().0, *selected);

    let Event::DocumentChanged {
        doc: undone,
        replayed,
        ..
    } = core.request(Command::Undo).unwrap()
    else {
        panic!("undo camera registration batch");
    };
    assert_eq!(replayed.as_deref(), Some(register_and_select.as_slice()));
    assert_eq!(serialize_project_document(&undone).unwrap(), screen_bytes);
    core.request(Command::Redo).unwrap();
    assert_clear_screen_then_camera_wire(&core, &key);
}

struct CrossTimelineCameraFixture {
    core: Core,
    screen: ModelScreen,
    file_cam: ModelCamera,
    matched: ModelCamera,
    floor_look: ModelFloorLook,
    main_clip: ClipId,
    stage_clip: ClipId,
    unused_clip: ClipId,
}

fn setup_cross_timeline_camera_core(first: &ModelAsset) -> CrossTimelineCameraFixture {
    let part = first.parts.as_ref().unwrap()[0].clone();
    let key = first.cameras.as_ref().unwrap()[0].clone();
    let screen = ModelScreen {
        part,
        shot: CompositeId(1),
    };
    let file_cam = ModelCamera::File { key };
    let matched = ModelCamera::Matched(matched_camera());
    let floor_look = ModelFloorLook {
        height_basis_points: -150,
        tilt_tenths: 95,
        opacity_basis_points: 5_200,
        softness_basis_points: 850,
    };
    let core = Core::for_test(Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    let shot_track = |id: u64| Track {
        id: TrackId(id),
        name: None,
        kind: TrackKind::Video,
        sync_lock: true,
        clips: vec![],
    };
    core.request(Command::DoBatch(vec![
        Operation::AddComposite {
            composite: CompositeId(1),
            name: "Feed".into(),
        },
        Operation::AddComposite {
            composite: CompositeId(2),
            name: "Stage".into(),
        },
        Operation::AddTrack {
            track: shot_track(20),
        }
        .inside(CompositeId(2)),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(20),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![shutter_effect(2, 90)],
        }
        .inside(CompositeId(2)),
        Operation::AddComposite {
            composite: CompositeId(3),
            name: "Unused".into(),
        },
        Operation::AddTrack {
            track: shot_track(30),
        }
        .inside(CompositeId(3)),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(30),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        }
        .inside(CompositeId(3)),
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![floor_effect(2, floor_look), shutter_effect(3, 180)],
        },
    ]))
    .unwrap();
    let doc = live(&core);
    let main_clip = doc.tracks[0].clips[0].id;
    let stage_clip = doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].id;
    let unused_clip = doc.composite(CompositeId(3)).unwrap().tracks[0].clips[0].id;
    CrossTimelineCameraFixture {
        core,
        screen,
        file_cam,
        matched,
        floor_look,
        main_clip,
        stage_clip,
        unused_clip,
    }
}

fn assign_cross_timeline_cameras_and_shutter(fixture: &CrossTimelineCameraFixture) {
    fixture
        .core
        .request(Command::DoBatch(vec![
            Operation::SetModelScreen {
                clip: fixture.main_clip,
                screen: Some(fixture.screen.clone()),
            },
            Operation::SetModelCamera {
                clip: fixture.main_clip,
                camera: Some(fixture.file_cam.clone()),
            },
            Operation::UpsertEffectKeyframe {
                clip: fixture.main_clip,
                effect: EffectId(3),
                name: "shutter_degrees".into(),
                key: Keyframe {
                    at: TimeCode(15),
                    value: 270,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            },
            Operation::SetEffectKeyframes {
                clip: fixture.main_clip,
                effect: EffectId(3),
                name: "enabled".into(),
                curve: AutomationCurve {
                    motion: None,
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(0),
                            value: 1,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(20),
                            value: 0,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            },
            Operation::SetModelCamera {
                clip: fixture.stage_clip,
                camera: Some(fixture.matched.clone()),
            }
            .inside(CompositeId(2)),
            Operation::SetModelScreen {
                clip: fixture.unused_clip,
                screen: Some(fixture.screen.clone()),
            }
            .inside(CompositeId(3)),
            Operation::SetModelCamera {
                clip: fixture.unused_clip,
                camera: Some(fixture.file_cam.clone()),
            }
            .inside(CompositeId(3)),
            Operation::SetClipEnabled {
                clip: fixture.unused_clip,
                enabled: false,
            }
            .inside(CompositeId(3)),
        ]))
        .unwrap();
}

fn assert_reopened_cross_timeline_camera_state(
    reopened: &Document,
    fixture: &CrossTimelineCameraFixture,
) {
    assert_eq!(reopened.opened, None);
    let main = &reopened.tracks[0].clips[0];
    assert_eq!(main.content.model_camera(), Some(&fixture.file_cam));
    assert_eq!(main.content.model_screen(), Some(&fixture.screen));
    assert_eq!(ModelFloorLook::of(&main.effects), Some(fixture.floor_look));
    assert_eq!(
        ModelShutterLook::of(&main.effects),
        Some(ModelShutterLook {
            shutter_degrees: 180
        })
    );
    let stage = &reopened.composite(CompositeId(2)).unwrap().tracks[0].clips[0];
    assert_eq!(stage.content.model_camera(), Some(&fixture.matched));
    assert_eq!(stage.content.model_screen(), None);
    assert_eq!(
        ModelShutterLook::of(&stage.effects),
        Some(ModelShutterLook {
            shutter_degrees: 90
        })
    );
    let hidden = &reopened.composite(CompositeId(3)).unwrap().tracks[0].clips[0];
    assert_eq!(hidden.content.model_camera(), Some(&fixture.file_cam));
    assert_eq!(hidden.content.model_screen(), Some(&fixture.screen));
}

#[test]
fn camera_and_shutter_save_as_preserves_screen_open_shot_updates_and_branches() {
    let dir = TempDirectory::new("bl1-camera-save-as");
    let project = dir.path("edit.kinewright");
    write_project_document(&Document::default(), &project, None).unwrap();
    let old = LutStore::for_project(&project).unwrap();
    let store = ModelStore::from_lut_store(&old);
    let source = dir.path("rig.glb");
    let first = import_camera(&store, &source, 1.0);
    let second = import_camera(&store, &source, 0.8);
    let third = import_camera(&store, &source, 0.6);
    let unused = import_camera(&store, &source, 0.5);
    let no_cam = import_without_camera(&store, &dir.path("nocam.glb"), 0.9);
    assert_eq!(first.cameras, second.cameras);
    assert_eq!(first.parts, no_cam.parts);
    assert_eq!(first.animation, no_cam.animation);
    assert_eq!(no_cam.cameras, Some(vec![]));
    fs::remove_file(&source).unwrap();

    let fixture = setup_cross_timeline_camera_core(&first);
    assign_cross_timeline_cameras_and_shutter(&fixture);
    let key = first.cameras.as_ref().unwrap()[0].clone();

    let before_refusal = live(&fixture.core);
    assert!(matches!(
        fixture
            .core
            .request(Command::Do(Operation::UpdateModelAsset { asset: no_cam }))
            .unwrap(),
        Event::OpRejected {
            error: OpError::ModelCameraMissing { key: missing, .. },
            ..
        } if missing == key
    ));
    assert_eq!(live(&fixture.core), before_refusal);

    fixture
        .core
        .request(Command::Do(Operation::UpdateModelAsset {
            asset: second.clone(),
        }))
        .unwrap();
    fixture.core.request(Command::Undo).unwrap();
    let wire = serde_json::to_vec(&fixture.core.portable_history().unwrap()).unwrap();
    let peer = Core::peer_for_test(serde_json::from_slice(&wire).unwrap()).unwrap();
    let branch = Core::for_test(live(&peer)).unwrap();
    branch
        .request(Command::Do(Operation::UpdateModelAsset {
            asset: third.clone(),
        }))
        .unwrap();
    branch.request(Command::Undo).unwrap();

    let opened_in_shot = live(&peer).opened_at(CompositeId(2)).unwrap();
    let target = dir.path("copy.kinewright");
    let writer = crate::lockfile::acquire_gui_project_lock(&target)
        .unwrap()
        .handle;
    write_project_bytes_with_history(
        &serialize_project_document(&opened_in_shot).unwrap(),
        &opened_in_shot,
        &writer,
        Some(&old),
        &[peer.clone(), branch],
    )
    .unwrap();

    let copy = ModelStore::for_project(&target).unwrap();
    assert!(!copy.path_for(&unused.sha256).unwrap().exists());
    fs::rename(old.root(), dir.path("offline")).unwrap();
    copy.verify(&first).unwrap();
    copy.verify(&second).unwrap();
    copy.verify(&third).unwrap();

    let (reopened, _, _) = load_document(&target).unwrap();
    assert_eq!(reopened, *live(&peer));
    assert_reopened_cross_timeline_camera_state(&reopened, &fixture);

    peer.request(Command::Redo).unwrap();
    copy.verify(&live(&peer).model_assets[0]).unwrap();
    peer.request(Command::Undo).unwrap();
    copy.verify(&live(&peer).model_assets[0]).unwrap();
}

#[test]
fn file_specific_at_camera_refuses_replacement_with_different_bytes() {
    let dir = TempDirectory::new("bl1-at-camera");
    let project = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&project).unwrap();
    let first = import_unnamed_camera(&store, &dir.path("v1.glb"), 1.0);
    let second = import_unnamed_camera(&store, &dir.path("v2.glb"), 0.8);
    let key = first.cameras.as_ref().unwrap()[0].clone();
    assert!(key.contains('@'), "unnamed camera uses @ key: {key}");
    assert_ne!(first.sha256, second.sha256);
    let same_key_different_bytes = ModelAsset {
        cameras: Some(vec![key.clone()]),
        ..second
    };
    let part = first.parts.as_ref().unwrap()[0].clone();
    let screen = ModelScreen {
        part,
        shot: CompositeId(1),
    };

    let core = Core::for_test(Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![first.clone()],
        ..Document::default()
    })
    .unwrap();
    core.request(Command::DoBatch(vec![
        Operation::AddComposite {
            composite: CompositeId(1),
            name: "Feed".into(),
        },
        Operation::AddModelClip {
            model_asset: first.id,
            track: TrackId(1),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![shutter_effect(2, 180)],
        },
        Operation::SetModelScreen {
            clip: ClipId(1),
            screen: Some(screen),
        },
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: Some(ModelCamera::File { key: key.clone() }),
        },
    ]))
    .unwrap();
    let before = live(&core);
    assert!(matches!(
        core.request(Command::Do(Operation::UpdateModelAsset {
            asset: same_key_different_bytes,
        }))
        .unwrap(),
        Event::OpRejected {
            error: OpError::ModelCameraMissing { clip: ClipId(1), key: missing },
            ..
        } if missing == key
    ));
    assert_eq!(live(&core), before);
}

type JsonMutation = Box<dyn FnOnce(&mut serde_json::Value)>;

fn damaged_camera_catalog_mutations(key: &str) -> Vec<(&'static str, JsonMutation)> {
    let other = key.replace("Dolly", "Wide");
    let over_limit: Vec<String> = (0..65).map(|i| format!("Camera{i:025}#{i:032x}")).collect();
    vec![
        (
            "missing cameras field for file camera",
            Box::new(|v| {
                v["model_assets"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("cameras");
            }),
        ),
        (
            "empty cameras for file camera",
            Box::new(|v| v["model_assets"][0]["cameras"] = serde_json::json!([])),
        ),
        (
            "wrong key in cameras catalog",
            Box::new({
                let other = other.clone();
                move |v| v["model_assets"][0]["cameras"] = serde_json::json!([other])
            }),
        ),
        (
            "null cameras field",
            Box::new(|v| v["model_assets"][0]["cameras"] = serde_json::Value::Null),
        ),
        (
            "unsorted cameras catalog",
            Box::new({
                let k = key.to_owned();
                move |v| v["model_assets"][0]["cameras"] = serde_json::json!([other, k])
            }),
        ),
        (
            "duplicate cameras catalog",
            Box::new({
                let k = key.to_owned();
                move |v| v["model_assets"][0]["cameras"] = serde_json::json!([k, k])
            }),
        ),
        (
            "over-limit cameras catalog",
            Box::new(move |v| v["model_assets"][0]["cameras"] = serde_json::json!(over_limit)),
        ),
        (
            "malformed camera key grammar",
            Box::new(|v| {
                v["model_assets"][0]["cameras"] =
                    serde_json::json!(["Dolly:123456789abcdef0123456789abcdef0"]);
            }),
        ),
    ]
}

fn damaged_camera_placement_mutations() -> Vec<(&'static str, JsonMutation)> {
    vec![
        (
            "camera null without screen",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"] =
                    serde_json::json!({"model": {"asset": 1, "camera": null}});
            }),
        ),
        (
            "camera null with screen",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"]["model"]["camera"] = serde_json::Value::Null;
            }),
        ),
        (
            "unknown field on model camera object",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["content"]["model"]["extra"] = serde_json::json!(1);
            }),
        ),
        (
            "unknown camera variant",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"]["model"]["camera"] =
                    serde_json::json!({"File": {"key": "Dolly#123456789abcdef0123456789abcdef0"}});
            }),
        ),
        (
            "matched camera missing required roll_mdeg",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"]["model"]["camera"]["matched"]
                    .as_object_mut()
                    .unwrap()
                    .remove("roll_mdeg");
            }),
        ),
        (
            "matched camera unknown field",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"]["model"]["camera"]["matched"]["pitch"] =
                    serde_json::json!(0);
            }),
        ),
        (
            "matched camera lens below minimum",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"]["model"]["camera"]["matched"]["lens_um"] =
                    serde_json::json!(9_999);
            }),
        ),
        (
            "matched camera center out of range",
            Box::new(|v| {
                v["tracks"][0]["clips"][1]["content"]["model"]["camera"]["matched"]["center_x_ppm"] =
                    serde_json::json!(9_000_001);
            }),
        ),
    ]
}

fn damaged_shutter_mutations() -> Vec<(&'static str, JsonMutation)> {
    vec![
        (
            "shutter angle out of range high",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["parameters"]["shutter_degrees"] =
                    serde_json::json!(361);
            }),
        ),
        (
            "shutter angle out of range negative",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["parameters"]["shutter_degrees"] =
                    serde_json::json!(-1);
            }),
        ),
        (
            "shutter keyframe out of range",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["keyframes"]["shutter_degrees"]["keyframes"]
                    [0]["value"] = serde_json::json!(361);
            }),
        ),
        (
            "shutter wrong parameter type",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["parameters"]["shutter_degrees"] =
                    serde_json::json!(true);
            }),
        ),
        (
            "shutter unknown parameter",
            Box::new(|v| {
                v["tracks"][0]["clips"][0]["effects"][1]["parameters"]["extra"] =
                    serde_json::json!(1);
            }),
        ),
        (
            "duplicate shutter effect on model clip",
            Box::new(|v| {
                let mut second = v["tracks"][0]["clips"][0]["effects"][1].clone();
                second["id"] = serde_json::json!(9);
                v["tracks"][0]["clips"][0]["effects"]
                    .as_array_mut()
                    .unwrap()
                    .push(second);
            }),
        ),
        (
            "shutter effect on solid clip",
            Box::new(|v| {
                let shutter = v["tracks"][0]["clips"][0]["effects"][1].clone();
                v["tracks"][0]["clips"][2]["effects"] = serde_json::json!([shutter]);
            }),
        ),
    ]
}

#[test]
fn damaged_model_camera_and_shutter_saves_are_refused_on_load() {
    let dir = TempDirectory::new("bl1-damaged-camera");
    let path = dir.path("camera.kinewright");
    let store = ModelStore::for_project(&path).unwrap();
    let asset = import_camera(&store, &dir.path("rig.glb"), 1.0);
    let part = asset.parts.as_ref().unwrap()[0].clone();
    let key = asset.cameras.as_ref().unwrap()[0].clone();
    let mut doc = Document {
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![],
        }],
        model_assets: vec![asset.clone()],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut doc,
        &[
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(1),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![shutter_effect(2, 180)],
            },
            Operation::UpsertEffectKeyframe {
                clip: ClipId(1),
                effect: EffectId(2),
                name: "shutter_degrees".into(),
                key: Keyframe {
                    at: TimeCode(10),
                    value: 240,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            },
            Operation::SetModelScreen {
                clip: ClipId(1),
                screen: Some(ModelScreen {
                    part,
                    shot: CompositeId(1),
                }),
            },
            Operation::SetModelCamera {
                clip: ClipId(1),
                camera: Some(ModelCamera::File { key: key.clone() }),
            },
            Operation::AddModelClip {
                model_asset: asset.id,
                track: TrackId(1),
                timeline_start: TimeCode(40),
                duration: TimeCode(30),
                effects: vec![],
            },
            Operation::SetModelCamera {
                clip: ClipId(2),
                camera: Some(ModelCamera::Matched(matched_camera())),
            },
            Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode(80),
                duration: TimeCode(20),
                color: SolidColor { r: 1, g: 2, b: 3 },
            },
        ],
    )
    .unwrap();
    write_project_document(&doc, &path, None).unwrap();
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        good["tracks"][0]["clips"][0]["effects"][1]["name"],
        MODEL_SHUTTER_EFFECT
    );
    assert_eq!(load_document(&path).unwrap().0, doc);

    let mut mutations = damaged_camera_catalog_mutations(&key);
    mutations.extend(damaged_camera_placement_mutations());
    mutations.extend(damaged_shutter_mutations());
    for (label, mutate) in mutations {
        let mut damaged = good.clone();
        mutate(&mut damaged);
        let saved = damaged.to_string();
        fs::write(&path, &saved).unwrap();
        assert!(
            load_document(&path).is_err(),
            "damaged save must be refused: {label}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), saved, "{label}");
    }
}
