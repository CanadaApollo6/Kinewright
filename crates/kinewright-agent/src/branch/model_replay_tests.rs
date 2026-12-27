use kinewright_core::{
    ClipId, CompositeId, ModelAsset, ModelAssetId, PastedClip, ThreePointMode, TimeCode, Track,
    TrackId, TrackKind,
};

use super::{tests::live_snapshot, *};

mod cameras;
mod screens;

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
        parts: None,
        cameras: None,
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
    commit(&branch.core(), vec![import("a")]);
    commit(&branch.core(), vec![place(1), independent()]);
    commit(&live, vec![import("b")]);
    let before = live_snapshot(&live);
    for indices in [&[2][..], &[3, 2]] {
        assert_eq!(
            branch.cherry_pick_into(&live, before.0, indices),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(live_snapshot(&live), before);
    }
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

#[test]
fn remaining_edits_use_the_binding_at_each_step_even_when_the_head_matches_live() {
    let (live, branch) = scene();
    commit(
        &branch.core(),
        vec![
            import("a"),
            place(1),
            Operation::UpdateModelAsset { asset: asset("b") },
        ],
    );
    commit(&live, vec![import("b")]);
    let (_, document) = live_snapshot(&live);
    let comparison = branch.compare().unwrap();
    assert_eq!(comparison.document.model_assets, document.model_assets);
    for indices in [&[2][..], &[3], &[2, 3]] {
        assert_eq!(
            comparison.check_model_replay(&document, indices),
            Err(BranchError::ModelDependencyChanged)
        );
    }

    // A prior pick of just the import can leave the correct model on live.
    let mut same_bytes = asset("a");
    same_bytes.source_path = "Other/Triangle.glb".into();
    commit(
        &live,
        vec![Operation::UpdateModelAsset { asset: same_bytes }],
    );
    let (revision, matching) = live_snapshot(&live);
    comparison.check_model_replay(&matching, &[2, 3]).unwrap();
    assert!(matches!(
        branch.cherry_pick_into(&live, revision, &[2]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
}

#[test]
fn showing_a_shot_checks_its_nested_models_even_when_the_clip_ids_match() {
    let (live, branch) = scene();
    let show = Operation::AddCompositeClip {
        track: TrackId(1),
        composite: SHOT,
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(10),
    };
    commit(
        &branch.core(),
        vec![import("a"), place(2).inside(SHOT), show],
    );
    commit(&live, vec![import("b"), place(2).inside(SHOT)]);
    let (revision, document) = live_snapshot(&live);
    assert_eq!(
        branch
            .compare()
            .unwrap()
            .check_model_replay(&document, &[3]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), (revision, document));
}

fn solid(track: u64, at: i64) -> Operation {
    Operation::AddSolidClip {
        track: TrackId(track),
        timeline_start: TimeCode(at),
        duration: TimeCode(10),
        color: kinewright_core::SolidColor {
            r: 40,
            g: 50,
            b: 60,
        },
    }
}

#[test]
fn a_paste_keeps_the_original_model_matte() {
    let (live, _) = scene();
    commit(
        &live,
        vec![
            import("a"),
            place(1),
            Operation::AddTrack { track: track(3) },
            solid(3, 10),
            Operation::SetClipTrackMatte {
                clip: ClipId(2),
                matte: Some(kinewright_core::TrackMatte {
                    track: TrackId(1),
                    channel: kinewright_core::MatteChannel::Alpha,
                    invert: false,
                }),
            },
        ],
    );
    let branch = TimelineBranch::fork("Paste", &live, false).unwrap();
    let mut clip = branch.base_document().clip(ClipId(2)).unwrap().clone();
    clip.id = ClipId(3);
    clip.timeline_start = TimeCode(0);
    commit(
        &branch.core(),
        vec![Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: TrackId(3),
                clip,
            }],
            remove: vec![],
        }],
    );
    assert!(
        branch
            .compare()
            .unwrap()
            .document
            .clip(ClipId(3))
            .unwrap()
            .track_matte
            .is_some()
    );
    refuse_after_change(&live, &branch);
}

fn refuse_after_change(live: &Core, branch: &TimelineBranch) {
    let initial = live_snapshot(live);
    branch
        .compare()
        .unwrap()
        .check_model_replay(&initial.1, &[1])
        .unwrap();
    commit(
        live,
        vec![Operation::UpdateModelAsset { asset: asset("b") }],
    );
    let before = live_snapshot(live);
    assert_eq!(
        branch.cherry_pick_into(live, before.0, &[1]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(live), before);
}

#[test]
fn a_slide_checks_the_model_it_resizes() {
    let (live, _) = scene();
    commit(
        &live,
        vec![import("a"), place(1), solid(1, 10), solid(1, 20)],
    );
    let branch = TimelineBranch::fork("Slide", &live, false).unwrap();
    commit(
        &branch.core(),
        vec![Operation::SlideClip {
            clip: ClipId(2),
            to: TimeCode(11),
        }],
    );
    refuse_after_change(&live, &branch);
}

#[test]
fn a_stale_proposal_cannot_disable_a_solid_reusing_a_removed_model_clip_id() {
    let (live, _) = scene();
    commit(&live, vec![import("a"), place(1)]);
    let clip = ClipId(1);
    let operation = Operation::SetClipEnabled {
        clip,
        enabled: false,
    };
    commit(
        &live,
        vec![
            Operation::DeleteClip { clip },
            Operation::RemoveModelAsset { model_asset: MODEL },
            solid(1, 0),
        ],
    );
    let before = live_snapshot(&live);
    assert!(matches!(
        before.1.clip(clip).unwrap().content,
        kinewright_core::ClipContent::Solid(_)
    ));
    assert!(apply_rebased_to_live(&live, before.0, vec![operation]).is_err());
    assert_eq!(live_snapshot(&live), before);
}

#[test]
fn a_known_model_free_origin_preserves_unrelated_clip_retries() {
    let (live, _) = scene();
    commit(&live, vec![solid(1, 0)]);
    let branch = TimelineBranch::fork("Plain", &live, true).unwrap();
    let base = branch.base_revision();
    let origin = branch.proposal_origin();
    drop(branch);
    commit(&live, vec![independent()]);
    let before = live_snapshot(&live);
    let disable = Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    };
    assert!(
        origin
            .rebase(&live, before.0, before.0, vec![disable.clone()])
            .is_err()
    );
    assert_eq!(before, live_snapshot(&live));
    assert!(matches!(
        origin.rebase(&live, before.0, base, vec![disable]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    assert!(!live_snapshot(&live).1.clip(ClipId(1)).unwrap().enabled);
}

#[test]
fn a_later_proposal_edit_cannot_resize_a_model_through_a_new_neighbor() {
    let (live, _) = scene();
    commit(&live, vec![solid(1, 0)]);
    let branch = TimelineBranch::fork("Slide new clip", &live, false).unwrap();
    let edits = vec![
        solid(1, 10),
        solid(1, 20),
        Operation::SlideClip {
            clip: ClipId(2),
            to: TimeCode(11),
        },
    ];
    commit(&branch.core(), edits.clone());
    commit(
        &live,
        vec![
            Operation::DeleteClip { clip: ClipId(1) },
            import("a"),
            place(1),
        ],
    );
    let before = live_snapshot(&live);
    assert_eq!(
        branch
            .proposal_origin()
            .rebase(&live, before.0, branch.base_revision(), edits),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), before);
}

#[test]
fn overwriting_another_version_of_a_model_requires_a_fresh_choice() {
    for paste in [false, true] {
        let (live, _) = scene();
        commit(&live, vec![import("a"), place(1), solid(1, 10)]);
        let branch = TimelineBranch::fork("Cover", &live, false).unwrap();
        let edit = if paste {
            let mut clip = branch.base_document().clip(ClipId(2)).unwrap().clone();
            clip.id = ClipId(3);
            clip.timeline_start = TimeCode(0);
            Operation::PasteClips {
                mode: ThreePointMode::Overwrite,
                clips: vec![PastedClip {
                    track: TrackId(1),
                    clip,
                }],
                remove: vec![],
            }
        } else {
            Operation::OverwriteMove {
                moves: vec![kinewright_core::ClipMove {
                    clip: ClipId(2),
                    to_track: TrackId(1),
                    to: TimeCode(0),
                }],
            }
        };
        commit(&branch.core(), vec![edit]);
        assert!(branch.compare().unwrap().document.clip(ClipId(1)).is_none());
        refuse_after_change(&live, &branch);
    }
}

#[test]
fn rippling_a_changed_model_checks_the_tracks_that_follow_the_cut() {
    for lock in [true, false] {
        let (live, _) = scene();
        commit(
            &live,
            vec![
                import("a"),
                place(1),
                Operation::SetTrackSyncLock {
                    track: TrackId(1),
                    locked: lock,
                },
                Operation::AddTrack { track: track(3) },
            ],
        );
        let branch = TimelineBranch::fork("Ripple", &live, false).unwrap();
        commit(
            &branch.core(),
            vec![Operation::RippleInsertGap {
                track: TrackId(3),
                at: TimeCode(0),
                duration: TimeCode(5),
            }],
        );
        if lock {
            refuse_after_change(&live, &branch);
        } else {
            commit(
                &live,
                vec![Operation::UpdateModelAsset { asset: asset("b") }],
            );
            let revision = live_snapshot(&live).0;
            assert!(matches!(
                branch.cherry_pick_into(&live, revision, &[1]),
                Ok(BranchApplyOutcome::Applied { .. })
            ));
        }
    }
}

#[test]
fn three_point_routes_check_models_under_the_destination_and_across_sync_locks() {
    for (patched, mode) in [
        (false, ThreePointMode::Overwrite),
        (true, ThreePointMode::Overwrite),
        (false, ThreePointMode::Insert),
        (true, ThreePointMode::Insert),
    ] {
        let (live, _) = scene();
        let mut video = tests::asset(1);
        video.fps = live_snapshot(&live).1.fps;
        let asset = video.id;
        commit(
            &live,
            vec![
                import("a"),
                place(1),
                Operation::AddTrack { track: track(3) },
                Operation::AddAsset { asset: video },
            ],
        );
        let branch = TimelineBranch::fork("Three point", &live, false).unwrap();
        let (track, end) = match mode {
            ThreePointMode::Overwrite => (TrackId(1), TimeCode(10)),
            ThreePointMode::Insert => (TrackId(3), TimeCode(15)),
        };
        let op = if patched {
            Operation::PatchedThreePointEdit {
                asset,
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: None,
                timeline_out: Some(end),
                mode,
                video_track: Some(track),
                audio_track: None,
            }
        } else {
            Operation::ThreePointEdit {
                asset,
                track,
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: None,
                timeline_out: Some(end),
                mode,
            }
        };
        commit(&branch.core(), vec![op.clone()]);
        let document = branch.compare().unwrap().document;
        let count = document.model_asset_references(MODEL).len();
        assert_eq!(
            count,
            if mode == ThreePointMode::Overwrite {
                0
            } else {
                2
            }
        );
        refuse_after_change(&live, &branch);
        let before = live_snapshot(&live);
        assert_eq!(
            apply_rebased_to_live(&live, before.0, vec![op]),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(live_snapshot(&live), before);
    }
}

fn cut_under_model(at: i64, depth: u64) -> (Core, TimelineBranch, TimelineBranch, Operation) {
    let (live, _) = scene();
    let mut video = tests::asset(1);
    video.fps = live_snapshot(&live).1.fps;
    let asset = video.id;
    commit(
        &live,
        vec![
            Operation::AddAsset { asset: video },
            Operation::AddClip {
                track: TrackId(1),
                asset,
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(30),
            },
        ],
    );
    let early = TimelineBranch::fork("Before the overlay", &live, false).unwrap();
    let mut layers = vec![import("a")];
    for i in 1..=depth {
        let layer = i + 2;
        layers.push(Operation::AddTrack {
            track: track(layer),
        });
        layers.push(if i == depth {
            Operation::AddModelClip {
                track: TrackId(layer),
                timeline_start: TimeCode(at),
                duration: TimeCode(5),
                model_asset: MODEL,
                effects: vec![],
            }
        } else {
            solid(layer, at)
        });
        layers.push(Operation::SetClipParent {
            clip: ClipId(i + 1),
            parent: Some(ClipId(i)),
            keep_at: None,
            offset: None,
        });
    }
    commit(&live, layers);
    let branch = TimelineBranch::fork("Cut under a model", &live, false).unwrap();
    let cut = Operation::ThreePointEdit {
        track: TrackId(1),
        asset,
        source_in: Some(TimeCode(0)),
        source_out: None,
        timeline_in: Some(TimeCode(5)),
        timeline_out: Some(TimeCode(10)),
        mode: ThreePointMode::Overwrite,
    };
    commit(&early.core(), vec![cut.clone()]);
    commit(&branch.core(), vec![cut.clone()]);
    let doc = branch.compare().unwrap().document;
    let parent = doc.clip(ClipId(2)).unwrap().parent_clip().unwrap();
    assert_eq!(
        doc.clip(parent).unwrap().timeline_start,
        TimeCode(if at == 0 { 0 } else { 10 })
    );
    if depth > 1 {
        // Only the top link changes. The model still follows the same solid.
        assert_eq!(
            doc.clip(ClipId(depth + 1)).unwrap().parent_clip(),
            Some(ClipId(depth))
        );
    }
    (live, early, branch, cut)
}

#[test]
fn overwriting_footage_checks_only_model_children_moved_to_another_fragment() {
    for depth in [1, 2, kinewright_core::PARENT_DEPTH_MAX as u64] {
        let (live, _, branch, _) = cut_under_model(0, depth);
        commit(
            &live,
            vec![Operation::UpdateModelAsset { asset: asset("b") }],
        );
        let (revision, _) = live_snapshot(&live);
        assert!(matches!(
            branch.cherry_pick_into(&live, revision, &[1]),
            Ok(BranchApplyOutcome::Applied { .. })
        ));

        let (live, _, branch, _) = cut_under_model(20, depth);
        refuse_after_change(&live, &branch);
    }
}

#[test]
fn overwriting_footage_on_retry_checks_models_carried_by_a_later_overlay() {
    for depth in [1, 2, kinewright_core::PARENT_DEPTH_MAX as u64] {
        for at in [0, 20] {
            let (live, early, _, cut) = cut_under_model(at, depth);
            let before = live_snapshot(&live);
            let result =
                early
                    .proposal_origin()
                    .rebase(&live, before.0, early.base_revision(), vec![cut]);
            if at == 0 {
                assert!(matches!(result, Ok(BranchApplyOutcome::Applied { .. })));
            } else {
                assert_eq!(result, Err(BranchError::ModelDependencyChanged));
                assert_eq!(live_snapshot(&live), before);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ParentEdit {
    Attach,
    Shift,
}

#[derive(Clone, Copy)]
enum ReplayRoute {
    CherryPick,
    Retry,
}

fn attaching_an_ancestor(action: ParentEdit, route: ReplayRoute, carried: bool) {
    let (live, _) = scene();
    let attach = |child, parent| Operation::SetClipParent {
        clip: ClipId(child),
        parent: Some(ClipId(parent)),
        keep_at: None,
        offset: None,
    };
    commit(
        &live,
        vec![
            solid(1, 0),
            Operation::AddTrack { track: track(3) },
            solid(3, 0),
            Operation::AddTrack { track: track(4) },
        ],
    );
    let edit = if matches!(action, ParentEdit::Shift) {
        commit(&live, vec![attach(2, 1)]);
        Operation::SetClipParent {
            clip: ClipId(2),
            parent: Some(ClipId(1)),
            keep_at: None,
            offset: Some(kinewright_core::ParentOffset {
                shift: [100_000_000, 0],
                ..kinewright_core::ParentOffset::NONE
            }),
        }
    } else {
        attach(2, 1)
    };
    let early = TimelineBranch::fork("Before adding the model", &live, false).unwrap();
    commit(&early.core(), vec![edit.clone()]);
    // A sibling that follows clip 1 directly is independent of clip 2.
    commit(
        &live,
        vec![
            import("a"),
            place(4),
            attach(3, if carried { 2 } else { 1 }),
        ],
    );
    let branch = TimelineBranch::fork("Attach the solid", &live, false).unwrap();
    commit(&branch.core(), vec![edit.clone()]);
    let original = live_snapshot(&live);
    branch
        .compare()
        .unwrap()
        .check_model_replay(&original.1, &[1])
        .unwrap();
    commit(
        &live,
        vec![Operation::UpdateModelAsset { asset: asset("b") }],
    );
    let before = live_snapshot(&live);
    let result = if matches!(route, ReplayRoute::Retry) {
        early
            .proposal_origin()
            .rebase(&live, before.0, early.base_revision(), vec![edit])
    } else {
        branch.cherry_pick_into(&live, before.0, &[1])
    };
    if carried {
        assert_eq!(result, Err(BranchError::ModelDependencyChanged));
        assert_eq!(live_snapshot(&live), before);
    } else {
        assert!(matches!(result, Ok(BranchApplyOutcome::Applied { .. })));
        let after = live_snapshot(&live).1;
        let link = after.clip(ClipId(2)).unwrap().parent.as_deref().unwrap();
        assert_eq!(link.clip, Some(ClipId(1)));
        assert_eq!(
            link.offset.shift[0],
            if matches!(action, ParentEdit::Shift) {
                100_000_000
            } else {
                0
            }
        );
        assert_eq!(
            after.clip(ClipId(3)).unwrap().parent_clip(),
            Some(ClipId(1))
        );
    }
}

#[test]
fn picking_a_new_parent_checks_a_model_following_the_layer() {
    for carried in [false, true] {
        attaching_an_ancestor(ParentEdit::Attach, ReplayRoute::CherryPick, carried);
    }
}

#[test]
fn picking_an_offset_change_checks_a_model_following_the_layer() {
    for carried in [false, true] {
        attaching_an_ancestor(ParentEdit::Shift, ReplayRoute::CherryPick, carried);
    }
}

#[test]
fn retrying_a_new_parent_checks_a_model_following_the_layer() {
    for carried in [false, true] {
        attaching_an_ancestor(ParentEdit::Attach, ReplayRoute::Retry, carried);
    }
}

#[test]
fn retrying_an_offset_change_checks_a_model_following_the_layer() {
    for carried in [false, true] {
        attaching_an_ancestor(ParentEdit::Shift, ReplayRoute::Retry, carried);
    }
}
