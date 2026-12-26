//! A task that moves a clip moves everything that follows it, so all of that
//! has to be in its scope.

use kinewright_core::SolidColor;

use super::*;

const PARENT: ClipId = ClipId(1);

struct Case {
    document: Document,
    child: ClipId,
    grandchild: ClipId,
    /// Everything but the child, the grandchild and their tracks.
    narrow: TaskPolicy,
}

/// Clip 1 with a transform, a solid on track 4 that follows it, and one on
/// track 5 that follows the solid.
fn case(role: Role, keyed: bool) -> Case {
    let mut document = fixture();
    let child = document.next_clip_id().unwrap();
    let grandchild = ClipId(child.0 + 1);
    let track = |id| Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![],
        },
    };
    let solid = |id| Operation::AddSolidClip {
        track: TrackId(id),
        timeline_start: TimeCode(120),
        duration: TimeCode(60),
        color: SolidColor { r: 9, g: 9, b: 9 },
    };
    let follow = |clip, parent| Operation::SetClipParent {
        clip,
        parent: Some(parent),
        keep_at: None,
        offset: None,
    };
    let mut edits = vec![
        track(4),
        track(5),
        solid(4),
        solid(5),
        Operation::AddEffect {
            clip: PARENT,
            effect: effect("transform", 1),
        },
        Operation::AddEffect {
            clip: PARENT,
            effect: effect("opacity", 2),
        },
        follow(child, PARENT),
        follow(grandchild, child),
    ];
    if keyed {
        let curve = serde_json::json!({"keyframes": [
            {"at": 0, "value": 0, "interpolation": "linear"},
            {"at": 50, "value": 40, "interpolation": "linear"}
        ]});
        edits.push(Operation::SetEffectKeyframes {
            clip: PARENT,
            effect: EffectId(1),
            name: "x_percent".into(),
            curve: serde_json::from_value(curve).unwrap(),
        });
    }
    apply_batch(&mut document, &edits).unwrap();
    let mut narrow = policy(&document, role);
    for gone in [
        format!("clip:{child}"),
        format!("clip:{grandchild}"),
        "track:4".to_owned(),
        "track:5".to_owned(),
    ] {
        narrow.scope.objects.remove(&gone);
        narrow.scope.tracks.remove(&gone);
    }
    Case {
        document,
        child,
        grandchild,
        narrow,
    }
}

impl Case {
    /// The edit is refused until every one of the followers is in scope.
    fn needs_every_follower(&self, edits: &[Operation]) {
        let mut wide = self.narrow.clone();
        let clips = [self.child, self.grandchild].map(|clip| format!("clip:{clip}"));
        let tracks = ["track:4", "track:5"].map(str::to_owned);
        wide.scope
            .objects
            .extend(clips.iter().chain(&tracks).cloned());
        wide.scope.tracks.extend(tracks.iter().cloned());
        wide.validate_batch(&self.document, edits).unwrap();
        for missing in clips.iter().chain(&tracks) {
            let mut narrowed = wide.clone();
            narrowed.scope.objects.remove(missing);
            let refused = narrowed.validate_batch(&self.document, edits).unwrap_err();
            assert!(refused.contains(missing.as_str()), "{missing}: {refused}");
        }
        let mut narrowed = wide;
        narrowed.scope.tracks.remove("track:5");
        assert!(narrowed.validate_batch(&self.document, edits).is_err());
    }

    fn needs_no_follower(&self, edits: &[Operation]) {
        self.narrow.validate_batch(&self.document, edits).unwrap();
    }
}

fn set(effect: u64, name: &str, value: i64) -> Operation {
    Operation::SetEffectParam {
        clip: PARENT,
        effect: EffectId(effect),
        name: name.into(),
        value: ParamValue::Integer(value),
    }
}

fn to(at: i64) -> Operation {
    Operation::MoveClip {
        clip: PARENT,
        to_track: TrackId(1),
        to: TimeCode(at),
    }
}

#[test]
fn moving_a_parent_needs_everything_that_follows_it() {
    let still = case(Role::Motion, false);
    still.needs_every_follower(&[set(1, "x_percent", 30)]);
    let remove = Operation::RemoveEffect {
        clip: PARENT,
        effect: EffectId(1),
    };
    still.needs_every_follower(&[set(1, "x_percent", 30), remove]);
    // What the others do not inherit is the clip's own affair.
    still.needs_no_follower(&[set(2, "percent", 40)]);
    // Its values hold at every frame, so its place in time moves nothing.
    case(Role::Editor, false).needs_no_follower(&[to(130)]);
    case(Role::Editor, true).needs_every_follower(&[to(130)]);
}

/// A cut that only changes which part a layer follows moves nothing.
#[test]
fn a_cut_that_moves_no_layer_needs_no_layer() {
    let split = Operation::SplitClip {
        clip: PARENT,
        at: TimeCode(150),
    };
    let delete = |clip| Operation::DeleteClip { clip };
    for keyed in [false, true] {
        let case = case(Role::Editor, keyed);
        case.needs_no_follower(std::slice::from_ref(&split));
        let right = case.document.next_clip_id().unwrap();
        case.needs_no_follower(&[split.clone(), delete(right)]);
        // The first part goes, and the layers follow the second one.
        case.needs_no_follower(&[split.clone(), delete(PARENT)]);
    }
    // Asking for another parent is an edit of the layer itself.
    let mut case = case(Role::Motion, false);
    let ask = Operation::SetClipParent {
        clip: case.child,
        parent: None,
        keep_at: None,
        offset: None,
    };
    let ask = std::slice::from_ref(&ask);
    assert!(case.narrow.validate_batch(&case.document, ask).is_err());
    case.narrow
        .scope
        .objects
        .insert(format!("clip:{}", case.child));
    assert!(case.narrow.validate_batch(&case.document, ask).is_err());
}

#[test]
fn a_parent_in_a_shot_needs_the_layers_that_follow_it_there() {
    let Case {
        mut document,
        child,
        grandchild,
        ..
    } = case(Role::Motion, false);
    Operation::MakeComposite {
        composite: SHOT,
        name: "sky".into(),
        clips: vec![PARENT, child, grandchild],
    }
    .apply(&mut document)
    .unwrap();
    let mut wide = policy(&document, Role::Motion);
    for timeline in document.timelines() {
        for track in timeline.tracks {
            let id = format!("track:{}", track.id);
            wide.scope.objects.insert(id.clone());
            wide.scope.tracks.insert(id);
        }
    }
    wide.scope.objects.insert(format!("composite:{SHOT}"));
    let edit = [set(1, "x_percent", 30).inside(SHOT)];
    wide.validate_batch(&document, &edit).unwrap();
    for clip in [child, grandchild] {
        let mut narrowed = wide.clone();
        let clip = format!("clip:{clip}");
        narrowed.scope.objects.remove(&clip);
        let refused = narrowed.validate_batch(&document, &edit).unwrap_err();
        assert!(refused.contains(&clip), "{refused}");
    }
}

#[test]
fn a_one_frame_nudge_needs_every_follower_even_between_keyframes() {
    let mut edit = case(Role::Editor, false);
    let curve = serde_json::json!({"keyframes": [
        {"at": 0, "value": 0, "interpolation": "linear"},
        {"at": 60, "value": 4, "interpolation": "linear"}
    ]});
    Operation::SetEffectKeyframes {
        clip: PARENT,
        effect: EffectId(1),
        name: "x_percent".into(),
        curve: serde_json::from_value(curve).unwrap(),
    }
    .apply(&mut edit.document)
    .unwrap();
    edit.needs_every_follower(&[to(121)]);
}
