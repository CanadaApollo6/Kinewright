use std::fs;
use std::path::Path;

use kinewright_core::{
    ClipId, Command, CompositeId, Document, EffectId, Event, Keyframe, KeyframeInterpolation,
    Operation, ParticleLook, ParticlePreset, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::{
    bundle::{BundleWriteAdmission, LoadedBundle, ProjectBundle},
    bundle_records::{BatchId, BranchId},
    load_document,
    operation_actor::Core,
    operation_history::{CreationOrigin, HistoryPool, PoolLimits, Resources, Role},
    project::required_format_version,
    write_project_document,
};

fn project() -> Document {
    Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        }],
        ..Document::default()
    }
}

fn edits() -> Vec<Operation> {
    vec![
        Operation::AddParticleClip {
            track: TrackId(1),
            timeline_start: TimeCode(12),
            duration: TimeCode(30),
            preset: ParticlePreset::Snow,
            effects: Vec::new(),
        },
        Operation::UpsertEffectKeyframe {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "amount".into(),
            key: Keyframe {
                at: TimeCode(4),
                value: 3_503,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        },
    ]
}

#[test]
fn particle_projects_keep_keys_and_reject_damaged_emitters_on_load() {
    let directory = TempDirectory::new("mo9-roundtrip");
    let path = directory.path("particles.kinewright");
    let mut document = project();
    assert_eq!(required_format_version(&document, None), 1);
    write_project_document(&document, &path, None).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["format_version"] = 1.into();
    fs::write(&path, legacy.to_string()).unwrap();
    assert_eq!(load_document(&path).unwrap().0, document);

    for operation in edits() {
        operation.apply(&mut document).unwrap();
    }
    assert_eq!(required_format_version(&document, None), 2);
    write_project_document(&document, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, document);
    let mut good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        good["tracks"][0]["clips"][0]["content"]["particles"],
        "snow"
    );
    good["tracks"][0]["clips"][0]["effects"][0]["enabled"] = true.into();
    let mut missing_position = good["tracks"][0]["clips"][0]["effects"][0]["parameters"].clone();
    assert!(
        missing_position
            .as_object_mut()
            .unwrap()
            .remove("y_basis_points")
            .is_some()
    );
    for (field, value) in [
        ("/effects/0/parameters", missing_position),
        ("/effects/0/parameters/size_basis_points", 0.into()),
        (
            "/effects/0/keyframes/amount/keyframes/0/value",
            4_097.into(),
        ),
        ("/effects/0/enabled", false.into()),
        ("/effects", serde_json::json!([])),
        ("/content/particles", "unknown".into()),
    ] {
        let mut damaged = good.clone();
        *damaged["tracks"][0]["clips"][0].pointer_mut(field).unwrap() = value;
        let saved = damaged.to_string();
        fs::write(&path, &saved).unwrap();
        assert!(load_document(&path).is_err(), "{field}");
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    }
}

#[test]
fn studio_reopens_a_particle_shot_with_the_original_undo_batch() {
    let directory = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "mo9-studio");
    let path = directory.path("shot.kinewright");
    let mut batch = edits();
    batch.push(Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Weather".into(),
        clips: vec![ClipId(1)],
    });
    let before = project();
    let saved = {
        let pool = HistoryPool::new(PoolLimits::default());
        let mut bundle =
            ProjectBundle::activate(&path, BundleWriteAdmission::new_document(), &pool).unwrap();
        let core = Core::spawn(
            &pool,
            Role::Ordinary,
            CreationOrigin {
                branch: BranchId::fresh().unwrap(),
                batch: BatchId::fresh().unwrap(),
            },
            before.clone(),
        )
        .unwrap();
        let Event::DocumentChanged { doc, .. } =
            core.request(Command::DoBatch(batch.clone())).unwrap()
        else {
            panic!("particle batch rejected")
        };
        assert!(Resources::document(&doc).is_empty());
        let clip = &doc.composites[0].tracks[0].clips[0];
        assert_eq!(ParticleLook::at(clip, TimeCode(4)).amount, 3_503);
        let inputs = bundle.empty_inputs().unwrap();
        bundle.save(&core, &inputs.reference).unwrap();
        doc
    };
    let mut loaded = LoadedBundle::read(&path, &HistoryPool::new(PoolLimits::default())).unwrap();
    assert_eq!(
        loaded.admission().inspection_document(),
        Some(saved.as_ref())
    );
    let reopened = loaded.open_manual().unwrap();
    for (command, expected) in [(Command::Undo, &before), (Command::Redo, saved.as_ref())] {
        let Event::DocumentChanged { doc, replayed, .. } = reopened.request(command).unwrap()
        else {
            panic!("particle history lost")
        };
        assert_eq!(replayed.as_deref(), Some(batch.as_slice()));
        assert_eq!(doc.as_ref(), expected);
    }
}
