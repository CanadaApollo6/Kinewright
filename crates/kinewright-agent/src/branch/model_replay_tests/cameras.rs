use kinewright_core::{
    Effect, EffectId, MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera, ModelScreen,
    ModelShutterLook,
};

use super::*;

const FIRST: &str = "Camera#0123456789abcdef0123456789abcdef";
const SECOND: &str = "Camera#abcdef0123456789abcdef0123456789";
const PART: &str = "Screen#abcdabcdabcdabcdabcdabcdabcdabcd";

fn camera_asset(digest: &str) -> ModelAsset {
    ModelAsset {
        cameras: Some(vec![FIRST.into(), SECOND.into()]),
        parts: Some(vec![PART.into()]),
        ..asset(digest)
    }
}

fn models() -> Core {
    let (live, _) = scene();
    commit(
        &live,
        vec![
            Operation::AddModelAsset {
                asset: camera_asset("a"),
            },
            place(1),
            place(2).inside(SHOT),
        ],
    );
    live
}

fn file(key: &str) -> ModelCamera {
    ModelCamera::File { key: key.into() }
}

fn matched(center_x_ppm: i32) -> ModelCamera {
    ModelCamera::Matched(MatchedCamera {
        lens_um: 35_125,
        tilt_mdeg: -12_000,
        yaw_mdeg: -3_000,
        roll_mdeg: 200,
        center_x_ppm,
        center_y_ppm: 500_000,
    })
}

fn set(clip: u64, camera: Option<ModelCamera>) -> Operation {
    Operation::SetModelCamera {
        clip: ClipId(clip),
        camera,
    }
}

#[test]
fn setting_or_clearing_a_camera_checks_the_previous_choice_on_both_replay_paths() {
    for (previous, changed, next) in [
        (file(FIRST), file(SECOND), None),
        (matched(500_000), matched(500_001), Some(file(FIRST))),
    ] {
        let live = models();
        commit(&live, vec![set(1, Some(previous))]);
        let branch = TimelineBranch::fork("Camera", &live, false).unwrap();
        let edit = set(1, next);
        commit(&branch.core(), vec![edit.clone()]);
        commit(&live, vec![set(1, Some(changed))]);
        let before = live_snapshot(&live);
        assert_eq!(
            apply_rebased_to_live(&live, before.0, vec![edit]),
            Err(BranchError::ModelDependencyChanged)
        );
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
fn a_camera_key_still_needs_the_original_file_inside_a_shot() {
    let live = models();
    let branch = TimelineBranch::fork("Camera", &live, false).unwrap();
    let edit = set(2, Some(file(FIRST))).inside(SHOT);
    commit(&branch.core(), vec![edit.clone()]);
    commit(
        &live,
        vec![Operation::UpdateModelAsset {
            asset: camera_asset("b"),
        }],
    );
    let before = live_snapshot(&live);
    assert_eq!(
        branch
            .proposal_origin()
            .rebase(&live, before.0, branch.base_revision(), vec![edit]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(
        branch.cherry_pick_into(&live, before.0, &[1]),
        Err(BranchError::ModelDependencyChanged)
    );
    assert_eq!(live_snapshot(&live), before);
}

fn show_shot() -> Operation {
    Operation::SetModelScreen {
        clip: ClipId(1),
        screen: Some(ModelScreen {
            shot: SHOT,
            part: PART.into(),
        }),
    }
}

#[test]
fn a_new_screen_and_an_existing_screen_both_depend_on_the_camera_in_the_shot() {
    for existing in [false, true] {
        let live = models();
        commit(&live, vec![set(2, Some(matched(500_000))).inside(SHOT)]);
        if existing {
            commit(&live, vec![show_shot()]);
        }
        let branch = TimelineBranch::fork("Display", &live, false).unwrap();
        let edit = if existing {
            set(1, Some(file(FIRST)))
        } else {
            show_shot()
        };
        commit(&branch.core(), vec![edit]);
        commit(&live, vec![set(2, Some(matched(500_001))).inside(SHOT)]);
        let before = live_snapshot(&live);
        assert_eq!(
            branch.cherry_pick_into(&live, before.0, &[1]),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(live_snapshot(&live), before);
    }
}

#[test]
fn editing_the_shot_does_not_depend_on_the_camera_of_its_display() {
    let live = models();
    commit(&live, vec![show_shot(), set(1, Some(file(FIRST)))]);
    let branch = TimelineBranch::fork("Shot", &live, false).unwrap();
    commit(
        &branch.core(),
        vec![set(2, Some(matched(450_000))).inside(SHOT)],
    );
    commit(&live, vec![set(1, Some(file(SECOND)))]);
    let (revision, before) = live_snapshot(&live);
    assert!(matches!(
        branch.cherry_pick_into(&live, revision, &[1]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let (revision, after) = live_snapshot(&live);
    assert_eq!(after.clip(ClipId(1)), before.clip(ClipId(1)));
    assert_eq!(
        after
            .opened_at(SHOT)
            .unwrap()
            .clip(ClipId(2))
            .unwrap()
            .content
            .model_camera(),
        Some(&matched(450_000))
    );
    assert!(matches!(
        apply_rebased_to_live(&live, revision, vec![independent()]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let (_, retried) = live_snapshot(&live);
    assert!(!retried.tracks[0].sync_lock);
    assert_eq!(retried.clip(ClipId(1)), after.clip(ClipId(1)));
    assert_eq!(retried.composite(SHOT), after.composite(SHOT));
}

#[test]
fn a_shutter_edit_needs_the_intermediate_camera_but_another_use_is_independent() {
    let live = models();
    let branch = TimelineBranch::fork("Shutter", &live, false).unwrap();
    let shutter = ModelShutterLook {
        shutter_degrees: 180,
    };
    commit(
        &branch.core(),
        vec![
            set(2, Some(file(FIRST))).inside(SHOT),
            Operation::AddEffect {
                clip: ClipId(2),
                effect: Effect {
                    id: EffectId(2),
                    name: MODEL_SHUTTER_EFFECT.into(),
                    parameters: shutter.parameters(),
                    keyframes: std::collections::BTreeMap::new(),
                    enabled: true,
                    enabled_curve: None,
                },
            }
            .inside(SHOT),
            set(1, Some(matched(400_000))),
            set(2, None).inside(SHOT),
        ],
    );
    let before = live_snapshot(&live);
    let comparison = branch.compare().unwrap();
    for indices in [&[2][..], &[4], &[3, 2]] {
        assert_eq!(
            branch.cherry_pick_into(&live, before.0, indices),
            Err(BranchError::ModelDependencyChanged)
        );
        assert_eq!(live_snapshot(&live), before);
    }
    let BranchApplyOutcome::Applied {
        revision, document, ..
    } = branch.cherry_pick_into(&live, before.0, &[3]).unwrap()
    else {
        panic!("independent camera edit was refused");
    };
    assert_eq!(
        document.clip(ClipId(1)).unwrap().content.model_camera(),
        Some(&matched(400_000))
    );
    assert_eq!(document.composite(SHOT), before.1.composite(SHOT));
    assert_eq!(
        comparison.check_model_replay(&document, &[2, 4]),
        Err(BranchError::ModelDependencyChanged)
    );
    comparison
        .check_model_replay(&document, &[1, 2, 4])
        .unwrap();
    assert!(matches!(
        branch.cherry_pick_into(&live, revision, &[1, 2, 4]),
        Ok(BranchApplyOutcome::Applied { .. })
    ));
    let after = live_snapshot(&live).1;
    assert_eq!(after, comparison.document);
    let open = after.opened_at(SHOT).unwrap();
    let clip = open.clip(ClipId(2)).unwrap();
    assert_eq!(clip.content.model_camera(), None);
    assert_eq!(ModelShutterLook::of(&clip.effects), Some(shutter));
}
