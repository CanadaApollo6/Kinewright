use kinewright_core::{
    ClipId, CompositeId, ModelAsset, ModelAssetId, PastedClip, ThreePointMode, TimeCode, Track,
    TrackId, TrackKind,
};

use super::{tests::live_snapshot, *};

const SHOT: CompositeId = CompositeId(1);
const MODEL: ModelAssetId = ModelAssetId(1);

fn asset(digest: &str) -> ModelAsset {
    ModelAsset {
        id: MODEL,
        title: "Triangle".into(),
        sha256: digest.repeat(64),
        byte_len: 24,
        source_path: "Triangle.glb".into(),
        triangles: 1,
        animation: None,
        ignored_extensions: vec![],
    }
}

fn import(digest: &str) -> Operation {
    Operation::AddModelAsset {
        asset: asset(digest),
    }
}

fn place(track: u64) -> Operation {
    Operation::AddModelClip {
        track: TrackId(track),
        timeline_start: TimeCode(0),
        duration: TimeCode(10),
        model_asset: MODEL,
        effects: vec![],
    }
}

fn track(id: u64) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![],
    }
}

fn scene() -> (Core, TimelineBranch) {
    let mut document = Document {
        tracks: vec![track(1)],
        ..Document::default()
    };
    Operation::AddComposite {
        composite: SHOT,
        name: "Shot".into(),
    }
    .apply(&mut document)
    .unwrap();
    Operation::AddTrack { track: track(2) }
        .inside(SHOT)
        .apply(&mut document)
        .unwrap();
    let live = Core::for_test(document).unwrap();
    let branch = TimelineBranch::fork("Models", &live, false).unwrap();
    (live, branch)
}

fn commit(core: &Core, operations: Vec<Operation>) {
    let event = core.request(Command::DoBatch(operations)).unwrap();
    assert!(matches!(event, Event::DocumentChanged { .. }), "{event:?}");
}

fn independent() -> Operation {
    Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }
}

#[test]
fn cherry_pick_cannot_bind_a_placement_to_another_import_or_block_an_independent_edit() {
    let (live, branch) = scene();
    commit(&branch.core(), vec![import("a"), place(1), independent()]);
    commit(&live, vec![import("b")]);
    let before = live_snapshot(&live);
    let refusal = branch
        .cherry_pick_into(&live, before.0, &[3, 2])
        .unwrap_err();
    assert!(refusal.to_string().to_lowercase().contains("model"));
    assert_eq!(live_snapshot(&live), before);
    assert!(matches!(
        branch.cherry_pick_into(&live, before.0, &[3]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let (_, after) = live_snapshot(&live);
    assert!(!after.tracks[0].sync_lock);
    assert_eq!(after.model_assets, vec![asset("b")]);
    assert!(after.tracks[0].clips.is_empty());
}

#[test]
fn nested_placement_paste_and_clip_edits_check_the_model_the_branch_saw() {
    let (live, branch) = scene();
    commit(&branch.core(), vec![import("a"), place(2).inside(SHOT)]);
    let mut clip = branch
        .compare()
        .unwrap()
        .document
        .every_clip()
        .next()
        .unwrap()
        .clone();
    clip.id = ClipId(2);
    let paste = Operation::PasteClips {
        mode: ThreePointMode::Overwrite,
        clips: vec![PastedClip {
            track: TrackId(1),
            clip,
        }],
        remove: Vec::new(),
    };
    let disable = Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    }
    .inside(SHOT);
    commit(&branch.core(), vec![paste, disable]);
    commit(&live, vec![import("b")]);
    let first = live_snapshot(&live);
    for selection in [[2], [3]] {
        assert!(branch.cherry_pick_into(&live, first.0, &selection).is_err());
        assert_eq!(live_snapshot(&live), first);
    }
    commit(&live, vec![place(2).inside(SHOT)]);
    let before = live_snapshot(&live);
    assert!(branch.cherry_pick_into(&live, before.0, &[4]).is_err());
    assert_eq!(live_snapshot(&live), before);
}

#[test]
fn stale_proposals_cannot_assume_the_identity_of_a_live_model() {
    let (live, _) = scene();
    commit(&live, vec![import("b")]);
    let before = live_snapshot(&live);
    assert!(apply_rebased_to_live(&live, before.0, vec![place(2).inside(SHOT)]).is_err());
    assert_eq!(live_snapshot(&live), before);
    assert!(matches!(
        apply_rebased_to_live(&live, before.0, vec![independent()]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
}

#[test]
fn import_and_placement_merge_or_replay_together_and_undo_once() {
    for full_merge in [true, false] {
        let (live, branch) = scene();
        let (revision, original) = live_snapshot(&live);
        commit(&branch.core(), vec![import("a"), place(1)]);
        let result = if full_merge {
            branch.merge_into(&live)
        } else {
            branch.cherry_pick_into(&live, revision, &[2, 1])
        };
        assert!(matches!(
            result,
            Ok(BranchApplyOutcome::Applied {
                operation_count: 2,
                ..
            })
        ));
        assert_eq!(live_snapshot(&live).1, branch.compare().unwrap().document);
        live.request(Command::Undo).unwrap();
        assert_eq!(live_snapshot(&live).1, original);
    }
}
