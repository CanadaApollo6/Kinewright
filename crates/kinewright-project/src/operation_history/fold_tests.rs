use super::tests::{document, origin};
use super::*;
use kinewright_core::{
    Command, Document, Marker, MarkerId, Operation, TimeCode, TrackId, undo::RoleBounds,
};
#[path = "../../../kinewright-core/tests/support/undo_fixture.rs"]
mod fixture;
fn edit(track: TrackId, n: u64) -> Command {
    Command::Do(Operation::SetTrackSyncLock {
        track,
        locked: n % 2 == 1,
    })
}
fn marker(n: u64) -> Command {
    Command::Do(Operation::AddMarker {
        marker: Marker {
            id: MarkerId(n),
            position: TimeCode(0),
            label: format!("fold {n}"),
            color_token: 0,
        },
    })
}
fn make(doc: Document, bounds: RoleBounds) -> OwnerHistory {
    OwnerHistory::measured(
        &super::tests::story_pool(),
        Role::Ordinary,
        Role::Ordinary.policy(),
        &origin(1),
        bounds,
        || Ok(doc),
    )
    .unwrap()
}
fn check(owner: &OwnerHistory) {
    owner.fold.as_ref().unwrap().assert_matches(
        &owner.seeds,
        owner.history().baseline(),
        &owner.resources().baseline,
    );
    super::roundtrip_tests::saved_open(owner);
}
fn no_aggregate(c: OwnerCounters) {
    assert_eq!(c.document_scans, 0, "FOLD_HAS_NO_OWNER_DOCUMENT_SCAN");
    assert_eq!(c.exact_measurements, 0, "FOLD_HAS_NO_AGGREGATE_MEASUREMENT");
    assert_eq!(c.seed_map_copies, 0, "FOLD_DOES_NOT_COPY_SEEDS");
    assert_eq!(
        c.seed_capacity_scans + c.seed_prune_scans + c.seed_verify_scans,
        0,
        "FOLD_DOES_NOT_SCAN_SEEDS"
    );
    assert_eq!(
        c.resource_document_scans, 0,
        "FOLD_DOES_NOT_SCAN_BASELINE_RESOURCES"
    );
    assert_eq!(c.lineage_encodings, 0, "FOLD_DOES_NOT_ENCODE_SEED_MAP");
    assert_eq!(
        c.owner_identity_hashes, 0,
        "FOLD_DOES_NOT_HASH_OWNER_RECORD"
    );
}
#[test]
fn a_fold_touches_only_its_step_with_unrelated_seeds_resources_and_approvals() {
    for large in [false, true] {
        let mut doc = if large { fixture::heavy() } else { document() };
        let track = doc.tracks[0].id;
        if large {
            let cases: serde_json::Value = serde_json::from_str(include_str!(
                "../../../kinewright-core/tests/support/history_operation_cases.json"
            ))
            .unwrap();
            let asset: kinewright_core::LutAsset = serde_json::from_value(
                cases["AddLutAsset"]["operation"]["AddLutAsset"]["asset"].clone(),
            )
            .unwrap();
            for id in 1..=100 {
                let mut asset = asset.clone();
                asset.id = kinewright_core::LutAssetId(id);
                asset.sha256 = format!("{id:064x}");
                doc.lut_assets.push(asset);
            }
        }
        let mut owner = make(
            doc,
            RoleBounds {
                operation_bytes: 500,
                ..Role::Ordinary.bounds()
            },
        );
        if large {
            for n in 0..128 {
                owner
                    .execute(edit(track, n), origin(2 + n * 3), vec![], None)
                    .unwrap();
                let id = crate::bundle_records::ObjectRef {
                    sha256: format!("{n:064x}"),
                    byte_length: 1,
                    record_kind: crate::bundle_records::RecordKind::OwnedEvidence,
                };
                owner
                    .approve_transition(
                        id,
                        Direction::Undo,
                        owner.transition_target(Direction::Undo).unwrap(),
                    )
                    .unwrap();
                owner
                    .execute(Command::Redo, origin(3 + n * 3), vec![], None)
                    .unwrap();
            }
        }
        for n in 0..32 {
            owner
                .execute(edit(track, n), origin(1000 + n), vec![], None)
                .unwrap();
        }
        let before = OwnerCounters::read();
        let effects = owner
            .execute(edit(track, 32), origin(2000), vec![], None)
            .unwrap();
        let c = OwnerCounters::read().since(before);
        assert_eq!(effects.folded.len(), 1, "COUNTER_GUARD_FOLDED_ONE_COMMAND");
        no_aggregate(c);
        assert_eq!(c.folded_commands, 1, "FOLD_COMMAND_WORK_IS_ONE_STEP");
        assert_eq!(
            c.folded_seed_ids
                + c.folded_ancestry
                + c.folded_resource_ids
                + c.folded_payload_references,
            0,
            "UNRELATED_BASELINE_METADATA_IS_NOT_VISITED"
        );
        assert_eq!(c.ledger_entries, 0, "UNRELATED_APPROVALS_ARE_NOT_VISITED");
        assert!(c.origin_lookups <= 4, "ONLY_FOLDED_ORIGINS_ARE_LOOKED_UP");
        assert_eq!(c.payload_encodings, 1, "COMMAND_PAYLOAD_IS_ENCODED_ONCE");
        check(&owner);
    }
}
fn split_case() -> (Document, Operation) {
    let mut cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    (
        serde_json::from_value(cases["SplitClip"]["document"].take()).unwrap(),
        serde_json::from_value(cases["SplitClip"]["operation"].take()).unwrap(),
    )
}
#[test]
fn fold_reclaims_only_dead_ancestry_and_frees_its_empty_array() {
    let (doc, split) = split_case();
    let track = doc.tracks[0].id;
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    owner
        .execute(Command::Do(split), origin(2), vec![], None)
        .unwrap();
    owner
        .execute(edit(track, 0), origin(3), vec![], None)
        .unwrap();
    check(&owner);
    assert!(!owner.seeds.split_ancestry.is_empty());
    let deletes = owner.history().document().tracks[0]
        .clips
        .iter()
        .map(|clip| Operation::DeleteClip { clip: clip.id })
        .collect();
    owner
        .execute(Command::DoBatch(deletes), origin(4), vec![], None)
        .unwrap();
    let before = OwnerCounters::read();
    owner
        .execute(edit(track, 1), origin(5), vec![], None)
        .unwrap();
    let c = OwnerCounters::read().since(before);
    no_aggregate(c);
    assert!(
        c.folded_ancestry > 0,
        "FOLD_RECLAIMS_CAUSALLY_DEAD_ANCESTORS"
    );
    assert!(
        owner.seeds.occurrences.is_empty() && owner.seeds.split_ancestry.is_empty(),
        "NO_UNREACHABLE_ANCESTRY_RETAINED"
    );
    assert_eq!(
        owner.seeds.split_ancestry.capacity(),
        0,
        "EMPTY_ANCESTRY_ARRAY_RELEASED_WITHOUT_COPY"
    );
    check(&owner);
}
#[test]
fn split_then_remove_inside_one_folded_batch_keeps_no_temporary_edges() {
    let (doc, split) = split_case();
    let track = doc.tracks[0].id;
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    owner
        .execute(
            Command::DoBatch(vec![split, Operation::RemoveTrack { track }]),
            origin(2),
            vec![],
            None,
        )
        .unwrap();
    owner.execute(marker(1), origin(3), vec![], None).unwrap();
    assert!(
        owner.seeds.occurrences.is_empty() && owner.seeds.split_ancestry.is_empty(),
        "TEMPORARY_SPLIT_EDGES_NEVER_REACH_BASELINE"
    );
    check(&owner);
}

#[test]
fn repeated_splits_keep_shared_ancestors_then_prune_only_the_dead_branch() {
    let (doc, _) = split_case();
    let track = doc.tracks[0].id;
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    for n in 1_u64..12 {
        let at = i64::try_from(n * 5).unwrap();
        let clip = owner.history().document().tracks[0]
            .clips
            .last()
            .unwrap()
            .id;
        owner
            .execute(
                Command::Do(Operation::SplitClip {
                    clip,
                    at: TimeCode(at),
                }),
                origin(2 + n * 5),
                vec![],
                None,
            )
            .unwrap();
        owner
            .execute(edit(track, n * 5), origin(100 + n * 5), vec![], None)
            .unwrap();
        check(&owner);
    }
    let first = owner.history().document().tracks[0].clips[0].id;
    let deletes = owner.history().document().tracks[0]
        .clips
        .iter()
        .skip(1)
        .map(|clip| Operation::DeleteClip { clip: clip.id })
        .collect();
    owner
        .execute(Command::DoBatch(deletes), origin(200), vec![], None)
        .unwrap();
    let before = OwnerCounters::read();
    owner
        .execute(edit(track, 0), origin(201), vec![], None)
        .unwrap();
    let c = OwnerCounters::read().since(before);
    no_aggregate(c);
    assert!(c.folded_ancestry > 0, "DEAD_SPLIT_BRANCH_IS_PRUNED");
    assert_eq!(
        owner.seeds.occurrences.len(),
        1,
        "SHARED_ROOT_LEAF_SURVIVES"
    );
    assert_eq!(
        owner.seeds.split_ancestry.len(),
        1,
        "ONLY_LIVE_LEAF_PARENT_REMAINS"
    );
    check(&owner);
    owner
        .execute(
            Command::Do(Operation::DeleteClip { clip: first }),
            origin(202),
            vec![],
            None,
        )
        .unwrap();
    owner
        .execute(edit(track, 1), origin(203), vec![], None)
        .unwrap();
    assert!(
        owner.seeds.split_ancestry.is_empty(),
        "FINAL_SHARED_ROOT_IS_RELEASED"
    );
    check(&owner);
}

#[test]
fn sparse_fold_scratch_refusal_does_not_mutate_the_source() {
    let (doc, split) = split_case();
    let owner = make(doc, Role::Ordinary.bounds());
    let before = owner.capture().unwrap().snapshot_identity().unwrap();
    let mut replay = kinewright_core::undo::History::new(
        split_case().0,
        Role::Ordinary.policy(),
        Role::Ordinary.bounds(),
    )
    .unwrap();
    let effects = replay.execute(Command::Do(split.clone())).unwrap();
    let state = owner.fold.as_ref().unwrap();
    let mut patch = super::fold::FoldPatch::new(state, 1, Role::Ordinary.envelope().workspace);
    assert_eq!(
        patch.apply(
            state,
            &owner.seeds,
            &origin(2),
            &[split],
            &effects.applied[0].identities
        ),
        Err(Error::Capacity("fold metadata")),
        "SPARSE_FOLD_SCRATCH_IS_ADMITTED_BEFORE_ALLOCATION"
    );
    assert_eq!(
        owner.capture().unwrap().snapshot_identity().unwrap(),
        before,
        "SPARSE_FOLD_REFUSAL_DOES_NOT_MUTATE_SOURCE"
    );
    check(&owner);
}

#[test]
fn origin_array_spare_capacity_stays_charged_after_redo_discard() {
    let doc = document();
    let track = doc.tracks[0].id;
    let mut owner = make(doc, Role::Ordinary.bounds());
    for n in 0..256 {
        owner
            .execute(edit(track, n), origin(2 + n), vec![], None)
            .unwrap();
    }
    for n in 0..255 {
        owner
            .execute(Command::Undo, origin(1000 + n), vec![], None)
            .unwrap();
    }
    owner
        .execute(edit(track, 256), origin(2000), vec![], None)
        .unwrap();
    assert_eq!(owner.origins.0.len(), 2);
    let array =
        (owner.origins.0.capacity() * std::mem::size_of::<super::owner::LiveOrigin>()) as u64;
    assert!(
        owner.owner_bytes() >= array,
        "OWNER_BOUND_COUNTS_ORIGIN_ARRAY_SPARE_CAPACITY: bound={} array={array}",
        owner.owner_bytes()
    );
    check(&owner);
}

#[test]
fn an_empty_fold_releases_the_origin_array_without_copying() {
    let doc = document();
    let track = doc.tracks[0].id;
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 0,
            ..Role::Ordinary.bounds()
        },
    );
    owner
        .execute(edit(track, 0), origin(2), vec![], None)
        .unwrap();
    assert_eq!(
        owner.origins.0.capacity(),
        0,
        "EMPTY_ORIGIN_ARRAY_RELEASED_WITHOUT_COPY"
    );
    check(&owner);
}

#[test]
fn model_hashes_follow_the_baseline_and_reachable_undo_and_redo() {
    use kinewright_core::{ModelAsset, ModelAssetId};
    let asset = |version: u64| ModelAsset {
        id: ModelAssetId(1),
        sha256: format!("{version:064x}"),
        title: "Triangle".into(),
        byte_len: 40,
        source_path: String::new(),
        triangles: 1,
        animation: None,
        ignored_extensions: vec![],
        parts: None,
        cameras: None,
    };
    let mut owner = make(
        document(),
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    let commands = [
        (
            Command::Do(Operation::AddModelAsset { asset: asset(1) }),
            vec![1],
        ),
        (
            Command::Do(Operation::UpdateModelAsset { asset: asset(2) }),
            vec![1, 2],
        ),
        (Command::Undo, vec![1, 2]),
        (
            Command::Do(Operation::UpdateModelAsset { asset: asset(3) }),
            vec![1, 3],
        ),
        (
            Command::Do(Operation::RemoveModelAsset {
                model_asset: ModelAssetId(1),
            }),
            vec![3],
        ),
        (marker(1), vec![]),
    ];
    for (i, (command, versions)) in commands.into_iter().enumerate() {
        owner
            .execute(command, origin(i as u64 + 2), vec![], None)
            .unwrap();
        check(&owner);
        let actual: Vec<_> = owner
            .resources()
            .values()
            .map(|resource| match resource {
                Resource::Model {
                    sha256,
                    byte_len: 40,
                } => sha256.clone(),
                other => panic!("unexpected resource {other:?}"),
            })
            .collect();
        assert_eq!(
            actual,
            versions
                .into_iter()
                .map(|v| asset(v).sha256)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn blender_scene_hashes_follow_baseline_shared_ids_undo_redo_and_fold() {
    use kinewright_core::{BlenderScene, BlenderSceneId};

    let scene = |id: u64, version: u64| BlenderScene {
        id: BlenderSceneId(id),
        sha256: format!("{version:064x}"),
        byte_len: 128,
        title: format!("Scene {id}"),
        source_path: format!("/offline/scene-{id}.blend"),
    };
    let mut owner = make(
        document(),
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    let commands = [
        (
            Command::Do(Operation::SetBlenderScene {
                scene: scene(1, 1),
                previous_sha256: None,
            }),
            vec![1],
        ),
        // Second id shares hash 1 with id 1; step 1 folds into baseline.
        (
            Command::Do(Operation::SetBlenderScene {
                scene: scene(2, 1),
                previous_sha256: None,
            }),
            vec![1],
        ),
        // Update id 1 to hash 2; hash 1 stays needed by baseline and id 2.
        (
            Command::Do(Operation::SetBlenderScene {
                scene: scene(1, 2),
                previous_sha256: Some(scene(1, 1).sha256),
            }),
            vec![1, 2],
        ),
        // Fold id 1 -> hash 2 into baseline; id 2 still retains hash 1.
        (marker(1), vec![1, 2]),
        // Update id 2 from hash 1 to hash 3, then Undo (Redo retains hash 3).
        (
            Command::Do(Operation::SetBlenderScene {
                scene: scene(2, 3),
                previous_sha256: Some(scene(2, 1).sha256),
            }),
            vec![1, 2, 3],
        ),
        (Command::Undo, vec![1, 2, 3]),
        (Command::Redo, vec![1, 2, 3]),
        // Folding id 2 -> hash 3 drops hash 1 once neither id nor Undo/Redo uses it.
        (marker(2), vec![2, 3]),
    ];
    for (i, (command, versions)) in commands.into_iter().enumerate() {
        owner
            .execute(command, origin(i as u64 + 2), vec![], None)
            .unwrap();
        check(&owner);
        let actual: Vec<_> = owner
            .resources()
            .values()
            .map(|resource| match resource {
                Resource::BlenderScene {
                    sha256,
                    byte_len: 128,
                } => sha256.clone(),
                other => panic!("unexpected resource {other:?}"),
            })
            .collect();
        let expected: Vec<_> = versions.into_iter().map(|v| scene(1, v).sha256).collect();
        assert_eq!(actual, expected);
        assert_eq!(
            owner.resources().blender_scene_files(),
            expected.into_iter().map(|sha| (sha, 128)).collect()
        );
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn screen_registration_splits_and_large_part_catalog_fold_cleanly() {
    use kinewright_core::{CompositeId, ModelAsset, ModelAssetId, ModelScreen};

    let parts: Vec<String> = (0..2048).map(|i| format!("{i:031}#{i:032x}")).collect();
    assert_eq!(serde_json::to_vec(&parts).unwrap().len(), 137_217);
    let pick = ModelScreen {
        part: parts[2047].clone(),
        shot: CompositeId(1),
    };
    let legacy = ModelAsset {
        id: ModelAssetId(1),
        sha256: format!("{:064x}", 1_u64),
        title: "Display".into(),
        byte_len: 120,
        source_path: "display.glb".into(),
        triangles: 2,
        animation: None,
        ignored_extensions: vec![],
        parts: None,
        cameras: None,
    };
    let registered = ModelAsset {
        parts: Some(parts),
        ..legacy.clone()
    };
    let updated = ModelAsset {
        sha256: format!("{:064x}", 2_u64),
        ..registered.clone()
    };

    let mut base = document();
    let track = base.tracks[0].id;
    kinewright_core::apply_batch(
        &mut base,
        &[
            Operation::AddModelAsset {
                asset: legacy.clone(),
            },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: legacy.id,
                track,
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: vec![],
            },
        ],
    )
    .unwrap();
    let clip = base.tracks[0].clips[0].id;

    let mut owner = make(
        base,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    let hashes = |owner: &OwnerHistory| -> Vec<String> {
        owner
            .resources()
            .values()
            .map(|resource| match resource {
                Resource::Model {
                    sha256,
                    byte_len: 120,
                } => sha256.clone(),
                other => panic!("unexpected resource {other:?}"),
            })
            .collect()
    };

    // 1. Same-byte registration of a 2048-part catalog + SetModelScreen in one batch.
    owner
        .execute(
            Command::DoBatch(vec![
                Operation::UpdateModelAsset {
                    asset: registered.clone(),
                },
                Operation::SetModelScreen {
                    clip,
                    screen: Some(pick.clone()),
                },
            ]),
            origin(2),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    assert_eq!(hashes(&owner), vec![legacy.sha256.clone()]);

    // Portable transport round-trip with the full 2048-part catalog in history.
    let transport = owner.capture().unwrap().into_transport().unwrap();
    let wire = serde_json::to_vec(&transport).unwrap();
    let received: SnapshotTransport = serde_json::from_slice(&wire).unwrap();
    let reopened = received
        .validate(&super::tests::story_pool(), Role::Ordinary)
        .unwrap()
        .open()
        .unwrap();
    assert_eq!(reopened.identity().unwrap(), owner.identity().unwrap());
    drop(reopened);

    // 2. Splitting the screened model folds the registration step and records split ancestry.
    owner
        .execute(
            Command::Do(Operation::SplitClip {
                clip,
                at: TimeCode(20),
            }),
            origin(3),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    assert_eq!(hashes(&owner), vec![legacy.sha256.clone()]);
    assert_eq!(
        owner.history().baseline().model_assets[0]
            .parts
            .as_ref()
            .map(Vec::len),
        Some(2048)
    );

    // 3. Updating to a new hash folds the split into baseline seeds and retains both hashes.
    owner
        .execute(
            Command::Do(Operation::UpdateModelAsset {
                asset: updated.clone(),
            }),
            origin(4),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    assert_eq!(owner.seeds.split_ancestry.len(), 2);
    assert!(
        owner
            .seeds
            .split_ancestry
            .iter()
            .all(|(_, _, half)| half.content.model_screen() == Some(&pick))
    );
    assert_eq!(hashes(&owner), vec![legacy.sha256, updated.sha256.clone()]);

    // 4. Clearing screens, deleting halves and removing the asset releases the model on fold.
    let halves: Vec<_> = owner.history().document().tracks[0]
        .clips
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(halves.len(), 2);
    let mut teardown = Vec::new();
    for half in &halves {
        teardown.push(Operation::SetModelScreen {
            clip: *half,
            screen: None,
        });
        teardown.push(Operation::DeleteClip { clip: *half });
    }
    teardown.push(Operation::RemoveModelAsset {
        model_asset: ModelAssetId(1),
    });
    owner
        .execute(Command::DoBatch(teardown), origin(5), vec![], None)
        .unwrap();
    check(&owner);
    assert_eq!(hashes(&owner), vec![updated.sha256]);

    owner.execute(marker(1), origin(6), vec![], None).unwrap();
    check(&owner);
    assert!(hashes(&owner).is_empty());
    assert!(owner.seeds.split_ancestry.is_empty());
}

fn model_hashes(owner: &OwnerHistory) -> Vec<String> {
    owner
        .resources()
        .values()
        .map(|resource| match resource {
            Resource::Model { sha256, .. } => sha256.clone(),
            other => panic!("unexpected resource {other:?}"),
        })
        .collect()
}

fn shutter_effect(id: u64, degrees: i64) -> kinewright_core::Effect {
    kinewright_core::Effect {
        id: kinewright_core::EffectId(id),
        name: kinewright_core::MODEL_SHUTTER_EFFECT.into(),
        parameters: kinewright_core::ModelShutterLook {
            shutter_degrees: degrees,
        }
        .parameters(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn setup_max_camera_fold_owner() -> (
    OwnerHistory,
    kinewright_core::ClipId,
    kinewright_core::ModelAsset,
    kinewright_core::ModelAsset,
    kinewright_core::ModelAsset,
    kinewright_core::ModelScreen,
    kinewright_core::ModelCamera,
) {
    use kinewright_core::{CompositeId, ModelAsset, ModelAssetId, ModelCamera, ModelScreen};

    let parts: Vec<String> = (0..2048).map(|i| format!("{i:031}#{i:032x}")).collect();
    let cameras: Vec<String> = (0..64).map(|i| format!("Camera{i:025}#{i:032x}")).collect();
    let screen = ModelScreen {
        part: parts[2047].clone(),
        shot: CompositeId(1),
    };
    let camera = ModelCamera::File {
        key: cameras[63].clone(),
    };
    let legacy = ModelAsset {
        id: ModelAssetId(1),
        sha256: format!("{:064x}", 1_u64),
        title: "Rig".into(),
        byte_len: 152,
        source_path: "rig.glb".into(),
        triangles: 2,
        animation: Some("Move".into()),
        ignored_extensions: vec![],
        parts: None,
        cameras: None,
    };
    let registered = ModelAsset {
        parts: Some(parts),
        cameras: Some(cameras),
        ..legacy.clone()
    };
    let updated = ModelAsset {
        sha256: format!("{:064x}", 2_u64),
        ..registered.clone()
    };

    let mut base = document();
    let track = base.tracks[0].id;
    kinewright_core::apply_batch(
        &mut base,
        &[
            Operation::AddModelAsset {
                asset: legacy.clone(),
            },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Feed".into(),
            },
            Operation::AddModelClip {
                model_asset: legacy.id,
                track,
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: vec![],
            },
        ],
    )
    .unwrap();
    let clip = base.tracks[0].clips[0].id;
    let owner = make(
        base,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    (owner, clip, legacy, registered, updated, screen, camera)
}

fn assert_camera_teardown_releases_model(owner: &mut OwnerHistory, updated_hash: String) {
    use kinewright_core::ModelAssetId;

    let halves: Vec<_> = owner.history().document().tracks[0]
        .clips
        .iter()
        .map(|c| c.id)
        .collect();
    let mut teardown = Vec::new();
    for half in &halves {
        teardown.push(Operation::SetModelCamera {
            clip: *half,
            camera: None,
        });
        teardown.push(Operation::SetModelScreen {
            clip: *half,
            screen: None,
        });
        teardown.push(Operation::DeleteClip { clip: *half });
    }
    teardown.push(Operation::RemoveModelAsset {
        model_asset: ModelAssetId(1),
    });
    owner
        .execute(Command::DoBatch(teardown), origin(5), vec![], None)
        .unwrap();
    check(owner);
    assert_eq!(model_hashes(owner), vec![updated_hash]);
    owner.execute(marker(1), origin(6), vec![], None).unwrap();
    check(owner);
    assert!(model_hashes(owner).is_empty());
    assert!(owner.seeds.split_ancestry.is_empty());
}

fn assert_camera_transport_roundtrip(owner: &OwnerHistory, expected: &kinewright_core::ModelAsset) {
    let transport = owner.capture().unwrap().into_transport().unwrap();
    let wire = serde_json::to_vec(&transport).unwrap();
    let received: SnapshotTransport = serde_json::from_slice(&wire).unwrap();
    let reopened = received
        .validate(&super::tests::story_pool(), Role::Ordinary)
        .unwrap()
        .open()
        .unwrap();
    assert_eq!(reopened.identity().unwrap(), owner.identity().unwrap());
    assert_eq!(
        reopened.history().document().model_assets[0].cameras,
        expected.cameras
    );
}

#[test]
fn camera_registration_splits_max_catalog_and_shutter_fold_cleanly() {
    use kinewright_core::{EffectId, Keyframe, KeyframeInterpolation, ModelShutterLook};

    let (mut owner, clip, legacy, registered, updated, screen, camera) =
        setup_max_camera_fold_owner();
    owner
        .execute(
            Command::DoBatch(vec![
                Operation::UpdateModelAsset {
                    asset: registered.clone(),
                },
                Operation::SetModelScreen {
                    clip,
                    screen: Some(screen.clone()),
                },
                Operation::SetModelCamera {
                    clip,
                    camera: Some(camera.clone()),
                },
                Operation::AddEffect {
                    clip,
                    effect: shutter_effect(2, 180),
                },
                Operation::UpsertEffectKeyframe {
                    clip,
                    effect: EffectId(2),
                    name: "shutter_degrees".into(),
                    key: Keyframe {
                        at: TimeCode(20),
                        value: 360,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                },
            ]),
            origin(2),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    assert_eq!(model_hashes(&owner), vec![legacy.sha256.clone()]);
    assert_camera_transport_roundtrip(&owner, &registered);

    owner
        .execute(
            Command::Do(Operation::SplitClip {
                clip,
                at: TimeCode(20),
            }),
            origin(3),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    let baseline_model = &owner.history().baseline().model_assets[0];
    assert_eq!(baseline_model.cameras.as_ref().map(Vec::len), Some(64));
    assert_eq!(baseline_model.parts.as_ref().map(Vec::len), Some(2048));

    owner
        .execute(
            Command::Do(Operation::UpdateModelAsset {
                asset: updated.clone(),
            }),
            origin(4),
            vec![],
            None,
        )
        .unwrap();
    check(&owner);
    assert_eq!(owner.seeds.split_ancestry.len(), 2);
    for (_, _, half) in &owner.seeds.split_ancestry {
        assert_eq!(half.content.model_camera(), Some(&camera));
        assert_eq!(half.content.model_screen(), Some(&screen));
        assert_eq!(
            ModelShutterLook::of(&half.effects),
            Some(ModelShutterLook {
                shutter_degrees: 180
            })
        );
    }
    assert_eq!(
        model_hashes(&owner),
        vec![legacy.sha256, updated.sha256.clone()]
    );
    assert_camera_teardown_releases_model(&mut owner, updated.sha256);
}

#[test]
fn owner_history_charges_camera_and_shutter_against_live_document_limit() {
    use kinewright_core::{ModelAsset, ModelAssetId, ModelCamera};

    let key = "Camera0000000000000000000000001#0123456789abcdef0123456789abcdef";
    let asset = ModelAsset {
        id: ModelAssetId(1),
        sha256: format!("{:064x}", 7_u64),
        title: "Rig".into(),
        byte_len: 152,
        source_path: "rig.glb".into(),
        triangles: 2,
        animation: None,
        ignored_extensions: vec![],
        parts: None,
        cameras: Some(vec![key.into()]),
    };
    let mut base = document();
    let track = base.tracks[0].id;
    kinewright_core::apply_batch(
        &mut base,
        &[
            Operation::AddModelAsset { asset },
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track,
                timeline_start: TimeCode(0),
                duration: TimeCode(40),
                effects: vec![],
            },
        ],
    )
    .unwrap();
    let clip = base.tracks[0].clips[0].id;
    let edit = vec![
        Operation::SetModelCamera {
            clip,
            camera: Some(ModelCamera::File { key: key.into() }),
        },
        Operation::AddEffect {
            clip,
            effect: shutter_effect(2, 180),
        },
    ];
    let mut bound_doc = base.clone();
    kinewright_core::apply_batch(&mut bound_doc, &edit).unwrap();
    let needed = kinewright_core::undo::initial_document_charge(&bound_doc)
        .unwrap()
        .decoded;
    let initial = kinewright_core::undo::initial_document_charge(&base)
        .unwrap()
        .decoded;
    assert!(needed > initial);

    let mut tight = make(
        base.clone(),
        RoleBounds {
            document_live_bytes: needed - 1,
            ..Role::Ordinary.bounds()
        },
    );
    let before = tight.identity().unwrap();
    assert_eq!(
        tight.execute(Command::DoBatch(edit.clone()), origin(2), vec![], None),
        Err(Error::History(
            kinewright_core::undo::Error::DocumentCapacity
        ))
    );
    assert_eq!(tight.identity().unwrap(), before);

    let mut exact = make(
        base,
        RoleBounds {
            document_live_bytes: needed,
            ..Role::Ordinary.bounds()
        },
    );
    exact
        .execute(Command::DoBatch(edit), origin(2), vec![], None)
        .unwrap();
    check(&exact);
    assert_eq!(exact.history().document().as_ref(), &bound_doc);
    exact
        .execute(Command::Undo, origin(3), vec![], None)
        .unwrap();
    exact
        .execute(Command::Redo, origin(4), vec![], None)
        .unwrap();
    assert_eq!(exact.history().document().as_ref(), &bound_doc);
}

#[test]
fn compound_cuts_preserve_later_creation_ordinals_when_the_batch_folds() {
    use kinewright_core::{ClipId, ThreePointMode};
    let (doc, _) = split_case();
    let track = doc.tracks[0].id;
    let asset = doc.tracks[0].clips[0].asset;
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    let place = |mode, at, length| Operation::ThreePointEdit {
        track,
        asset,
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(length)),
        timeline_in: Some(TimeCode(at)),
        timeline_out: None,
        mode,
    };
    let batch = Command::DoBatch(vec![
        place(ThreePointMode::Overwrite, 0, 60),
        place(ThreePointMode::Insert, 20, 10),
        Operation::AddClip {
            track,
            asset,
            at: TimeCode(100),
            source: TimeCode(0)..TimeCode(10),
        },
    ]);
    owner.execute(batch, origin(2), vec![], None).unwrap();
    let before = owner.boundary(1).unwrap().lineage().clone();
    // The original writer already numbered the tail, insert and later clip.
    for (id, ordinal) in [(2, 0), (3, 1), (4, 2), (1, 4)] {
        let result = &before.occurrences[&ClipId(id)];
        assert_eq!(result.creation_batch_id, origin(2).batch);
        assert_eq!(result.result_ordinal, ordinal);
    }
    assert_eq!(before.split_ancestry.len(), 2);
    for (child, parent, piece) in &before.split_ancestry {
        assert_eq!(child, &before.occurrences[&piece.id]);
        assert_eq!(parent.creation_batch_id, origin(2).batch);
        assert_eq!(
            parent.result_ordinal, 3,
            "both children descend from the replacement"
        );
    }
    owner
        .execute(edit(track, 0), origin(3), vec![], None)
        .unwrap();
    assert_eq!(owner.seeds, before);
    check(&owner);
}

#[test]
fn overwrite_gives_a_reused_video_id_the_surviving_audio_pieces_parent() {
    use kinewright_core::{ClipId, ThreePointMode};
    let mut cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    let mut doc: Document =
        serde_json::from_value(cases["PatchedThreePointEdit"]["document"].take()).unwrap();
    doc.tracks.truncate(2);
    doc.tracks[0].clips[0].id = ClipId(2);
    doc.tracks[0].clips[0].timeline_start = TimeCode(10);
    doc.tracks[0].clips[0].source_range.end = TimeCode(10);
    doc.tracks[1].clips[0].id = ClipId(1);
    doc.duration = TimeCode(100);
    let overwrite = Operation::PatchedThreePointEdit {
        asset: doc.tracks[0].clips[0].asset,
        video_track: Some(doc.tracks[0].id),
        audio_track: Some(doc.tracks[1].id),
        source_in: Some(TimeCode(200)),
        source_out: Some(TimeCode(210)),
        timeline_in: Some(TimeCode(10)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
    };
    let expected = super::differential::first_edit(doc.clone(), &overwrite);
    let mut owner = make(
        doc,
        RoleBounds {
            step_cap: 1,
            ..Role::Ordinary.bounds()
        },
    );
    let audio = owner.seeds.occurrences[&ClipId(1)].clone();
    let video = owner.seeds.occurrences[&ClipId(2)].clone();
    owner
        .execute(Command::Do(overwrite), origin(2), vec![], None)
        .unwrap();
    let after = owner.boundary(1).unwrap().lineage().clone();
    assert!(!after.occurrences.values().any(|id| *id == video));
    assert_eq!(after.split_ancestry.len(), 2);
    let (child, parent, piece) = &after.split_ancestry[0];
    assert_eq!(piece.id, ClipId(2));
    assert_eq!(piece.source_range, TimeCode(20)..TimeCode(100));
    assert_eq!(child, &after.occurrences[&piece.id]);
    assert_eq!(parent, &audio);
    assert_eq!(after.split_ancestry[1].2.id, ClipId(1));
    assert_eq!(after.split_ancestry[1].1, audio);
    assert_eq!(after, expected);
    owner.execute(marker(1), origin(3), vec![], None).unwrap();
    assert_eq!(owner.seeds, after);
    check(&owner);
}
