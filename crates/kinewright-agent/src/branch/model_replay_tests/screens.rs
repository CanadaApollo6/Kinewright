use kinewright_core::{MatteChannel, ModelScreen, TrackMatte};

use super::*;

const DISPLAY: ModelAssetId = ModelAssetId(2);
const OUTER: CompositeId = CompositeId(2);
const PART: &str = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
const OTHER: &str = "Frame#0123456789abcdef0123456789abcdef";

fn display(digest: &str) -> ModelAsset {
    ModelAsset {
        id: DISPLAY,
        parts: Some(vec![PART.into(), OTHER.into()]),
        ..asset(digest)
    }
}

fn show(clip: u64, shot: CompositeId) -> Operation {
    Operation::SetModelScreen {
        clip: ClipId(clip),
        screen: Some(ModelScreen {
            part: PART.into(),
            shot,
        }),
    }
}

fn panel(track: u64) -> Operation {
    Operation::AddModelClip {
        model_asset: DISPLAY,
        track: TrackId(track),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(10),
        effects: vec![],
    }
}

fn panels() -> Core {
    let (live, _) = scene();
    commit(
        &live,
        vec![
            import("a"),
            place(2).inside(SHOT),
            Operation::AddModelAsset {
                asset: display("c"),
            },
            panel(1),
            Operation::AddComposite {
                composite: OUTER,
                name: "Outer".into(),
            },
            Operation::AddTrack { track: track(3) }.inside(OUTER),
            panel(3).inside(OUTER),
        ],
    );
    live
}

#[test]
fn a_first_screen_needs_the_shot_update_even_inside_another_shot() {
    let live = panels();
    let branch = TimelineBranch::fork("Display", &live, false).unwrap();
    commit(
        &branch.core(),
        vec![
            Operation::UpdateModelAsset { asset: asset("b") },
            show(3, SHOT).inside(OUTER),
            independent(),
        ],
    );
    let before = live_snapshot(&live);
    assert_eq!(
        branch.cherry_pick_into(&live, before.0, &[2]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), before);
    assert!(matches!(
        branch.cherry_pick_into(&live, before.0, &[3]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let revision = live_snapshot(&live).0;
    assert!(matches!(
        branch.cherry_pick_into(&live, revision, &[1, 2]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    assert_eq!(live_snapshot(&live).1, branch.compare().unwrap().document);
}

#[test]
fn a_first_screen_checks_the_target_model_and_the_nested_screen_separately() {
    for (shot, changed) in [(SHOT, display("d")), (OUTER, asset("b"))] {
        let live = panels();
        commit(&live, vec![show(3, SHOT).inside(OUTER)]);
        let branch = TimelineBranch::fork("Display", &live, false).unwrap();
        commit(&branch.core(), vec![show(2, shot)]);
        commit(&live, vec![Operation::UpdateModelAsset { asset: changed }]);
        let before = live_snapshot(&live);
        assert_eq!(
            branch
                .compare()
                .unwrap()
                .check_model_replay(&before.1, &[1]),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(
            branch.cherry_pick_into(&live, before.0, &[1]),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(live_snapshot(&live), before);
    }
}

#[test]
fn a_pick_cannot_clear_a_different_surface_but_can_edit_another_use_of_the_model() {
    let live = panels();
    commit(&live, vec![show(2, SHOT)]);
    let branch = TimelineBranch::fork("Clear", &live, false).unwrap();
    let clear = Operation::SetModelScreen {
        clip: ClipId(2),
        screen: None,
    };
    let other_clip = Operation::SetClipEnabled {
        clip: ClipId(3),
        enabled: false,
    }
    .inside(OUTER);
    commit(&branch.core(), vec![clear.clone(), other_clip]);
    commit(
        &live,
        vec![Operation::SetModelScreen {
            clip: ClipId(2),
            screen: Some(ModelScreen {
                part: OTHER.into(),
                shot: SHOT,
            }),
        }],
    );
    let before = live_snapshot(&live);
    assert_eq!(
        apply_rebased_to_live(&live, before.0, vec![clear]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(
        branch.cherry_pick_into(&live, before.0, &[1]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), before);
    assert!(matches!(
        branch.cherry_pick_into(&live, before.0, &[2]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let (_, after) = live_snapshot(&live);
    assert!(
        !after
            .every_clip()
            .find(|clip| clip.id == ClipId(3))
            .unwrap()
            .enabled
    );
    assert_eq!(
        after
            .clip(ClipId(2))
            .unwrap()
            .content
            .model_screen()
            .unwrap(),
        &ModelScreen {
            part: OTHER.into(),
            shot: SHOT
        }
    );
}

#[test]
fn a_shot_proposed_before_import_cannot_pick_up_a_new_screen_on_retry() {
    let (live, _) = scene();
    commit(&live, vec![solid(2, 0).inside(SHOT)]);
    let early = TimelineBranch::fork("Place shot", &live, false).unwrap();
    let place_shot = Operation::AddCompositeClip {
        track: TrackId(1),
        composite: SHOT,
        at: TimeCode::ZERO,
        source: TimeCode::ZERO..TimeCode(10),
    };
    commit(&early.core(), vec![place_shot.clone()]);
    commit(
        &live,
        vec![
            Operation::AddComposite {
                composite: OUTER,
                name: "Display picture".into(),
            },
            Operation::AddTrack { track: track(3) }.inside(OUTER),
            solid(3, 0).inside(OUTER),
            Operation::AddModelAsset {
                asset: display("c"),
            },
            Operation::AddTrack { track: track(4) }.inside(SHOT),
            panel(4).inside(SHOT),
            show(3, OUTER).inside(SHOT),
        ],
    );
    let before = live_snapshot(&live);
    assert_eq!(
        early
            .proposal_origin()
            .rebase(&live, before.0, early.base_revision(), vec![place_shot]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), before);
}

#[test]
fn paste_checks_the_screen_in_the_payload_after_the_original_is_gone() {
    let live = panels();
    commit(&live, vec![show(3, SHOT).inside(OUTER), show(2, OUTER)]);
    let mut clip = live_snapshot(&live).1.clip(ClipId(2)).unwrap().clone();
    commit(&live, vec![Operation::DeleteClip { clip: clip.id }]);
    clip.id = ClipId(4);
    let branch = TimelineBranch::fork("Paste", &live, false).unwrap();
    commit(
        &branch.core(),
        vec![Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip,
            }],
            remove: vec![],
        }],
    );
    refuse_after_change(&live, &branch);
}

#[test]
fn clearing_sliding_or_using_a_screen_as_a_matte_checks_its_nested_shot() {
    let live = panels();
    commit(
        &live,
        vec![
            Operation::AddCompositeClip {
                track: TrackId(3),
                composite: SHOT,
                at: TimeCode(10),
                source: TimeCode::ZERO..TimeCode(10),
            }
            .inside(OUTER),
            show(2, OUTER),
            solid(1, 10),
            solid(1, 20),
            Operation::AddTrack { track: track(4) },
            solid(4, 0),
        ],
    );
    for edit in [
        Operation::SetModelScreen {
            clip: ClipId(2),
            screen: None,
        },
        Operation::SlideClip {
            clip: ClipId(5),
            to: TimeCode(11),
        },
        Operation::SetClipTrackMatte {
            clip: ClipId(7),
            matte: Some(TrackMatte {
                track: TrackId(1),
                channel: MatteChannel::Alpha,
                invert: false,
            }),
        },
    ] {
        let branch = TimelineBranch::fork("Edit", &live, false).unwrap();
        commit(&branch.core(), vec![edit]);
        refuse_after_change(&live, &branch);
        live.request(Command::Undo).unwrap();
    }
}
