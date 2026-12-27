//! Who takes over from a parent that is cut away, and which layers are said to
//! be out of step afterwards.

use super::*;

fn split(clip: u64, at: i64) -> Operation {
    Operation::SplitClip {
        clip: ClipId(clip),
        at: TimeCode(at),
    }
}

fn delete(clip: u64) -> Operation {
    Operation::DeleteClip { clip: ClipId(clip) }
}

fn ripple_delete(clip: u64) -> Operation {
    Operation::RippleDeleteClip { clip: ClipId(clip) }
}

fn to(clip: u64, track: u64, at: i64) -> Operation {
    Operation::MoveClip {
        clip: ClipId(clip),
        to_track: TrackId(track),
        to: TimeCode(at),
    }
}

/// Clip 1 is a parent on track 1 and clip 2 follows it on track 2.
fn pair(parent: (i64, i64), child: (i64, i64)) -> Document {
    let mut document = project(&[&[parent], &[child]]);
    edit(&mut document, &transform(1, &[("scale_percent", 50)])).unwrap();
    edit(&mut document, &follow(2, 1, None)).unwrap();
    document
}

/// The same with a parent that travels from `from` to `until`.
fn travelling(parent: (i64, i64), child: (i64, i64), from: i64, until: i64) -> Document {
    let mut document = pair(parent, child);
    edit(
        &mut document,
        &keys(1, "x_percent", &[(from, 0), (until, 60)]),
    )
    .unwrap();
    document
}

fn all(document: &mut Document, operations: &[Operation]) {
    for operation in operations {
        edit(document, operation).unwrap();
    }
}

#[track_caller]
fn refused(document: &Document, operation: &Operation, parent: u64) {
    let error = edit(&mut document.clone(), operation).unwrap_err();
    let OpError::MissingClipParent { parent: lost, .. } = error else {
        panic!("{error}")
    };
    assert_eq!(lost, ClipId(parent));
}

fn unlock(track: u64) -> Operation {
    Operation::SetTrackSyncLock {
        track: TrackId(track),
        locked: false,
    }
}

fn with_take(document: &mut Document) {
    let asset = MediaAsset {
        id: AssetId(1),
        path: "take.mov".into(),
        remote_locator: None,
        name: "take".to_owned(),
        duration: TimeCode(400),
        fps: document.fps,
        kind: MediaKind::Video,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    edit(document, &Operation::AddAsset { asset }).unwrap();
}

fn three_point(track: u64, mode: ThreePointMode, at: i64, frames: i64) -> Operation {
    Operation::ThreePointEdit {
        track: TrackId(track),
        asset: AssetId(1),
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(frames)),
        timeline_in: Some(TimeCode(at)),
        timeline_out: None,
        mode,
    }
}

pub(super) fn paste(
    of: &Document,
    clips: &[u64],
    onto: &Document,
    at: i64,
    mode: ThreePointMode,
) -> PastePlan {
    let clips = clips.iter().map(|clip| ClipId(*clip)).collect();
    let copied = CopiedClips::copy(of, &clips).unwrap();
    copied.paste(onto, TimeCode(at), mode).unwrap()
}

/// Two clips that look alike are not parts of one, wherever they lie.
#[test]
fn a_clip_that_only_looks_like_the_parent_never_takes_over() {
    for second in [(60, 90), (30, 60)] {
        let mut document = project(&[&[(0, 30), second], &[(0, 30)]]);
        let same = Operation::SetSolidColor {
            clip: ClipId(2),
            color: SolidColor { r: 1, g: 0, b: 0 },
        };
        let neutral = [("scale_percent", 100)];
        all(
            &mut document,
            &[
                same,
                transform(1, &neutral),
                transform(2, &neutral),
                follow(3, 1, 0),
            ],
        );
        refused(&document, &delete(1), 1);
        refused(&document, &ripple_delete(1), 1);
    }
}

/// Parts that were moved apart, in time or to another track, are clips of
/// their own.
#[test]
fn parts_moved_apart_no_longer_stand_in_for_each_other() {
    let mut document = pair((0, 60), (0, 60));
    let track = Track {
        id: TrackId(3),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    all(
        &mut document,
        &[split(1, 30), Operation::AddTrack { track }],
    );
    edit(&mut document.clone(), &delete(1)).unwrap();
    for apart in [to(3, 1, 80), to(3, 3, 30)] {
        let mut document = document.clone();
        edit(&mut document, &apart).unwrap();
        refused(&document, &delete(1), 1);
    }
    // Trimmed at the cut they no longer touch either.
    let trim = Operation::TrimClip {
        clip: ClipId(3),
        new_source: TimeCode(35)..TimeCode(60),
    };
    edit(&mut document, &trim).unwrap();
    refused(&document, &delete(1), 1);
}

#[test]
fn a_clip_being_pasted_never_takes_over() {
    let start = pair((0, 30), (0, 30));
    let removing = |plan: PastePlan, clip| plan.removing(&[ClipId(clip)].into()).operations;
    let over = paste(&start, &[1], &start, 0, ThreePointMode::Overwrite);
    refused(&start, &over.operations[0], 1);
    let later = paste(&start, &[1], &start, 60, ThreePointMode::Overwrite);
    refused(&start, &removing(later, 1)[0], 1);

    // Not even one that goes exactly where a part would be.
    let mut halves = pair((0, 60), (0, 60));
    edit(&mut halves, &split(1, 30)).unwrap();
    let mut left = halves.clone();
    edit(&mut left, &delete(3)).unwrap();
    for mode in [ThreePointMode::Overwrite, ThreePointMode::Insert] {
        let plan = paste(&halves, &[3], &left, 30, mode);
        refused(&left, &removing(plan, 1)[0], 1);
    }

    // Nor when the clip it looks like is only now cut there.
    let mut whole = pair((0, 60), (0, 60));
    let plan = paste(&halves, &[3], &whole, 30, ThreePointMode::Insert);
    let new = plan.clips[0];
    edit(&mut whole, &plan.operations[0]).unwrap();
    let child = (whole.tracks[1].clips.iter())
        .find(|clip| clip.timeline_start == TimeCode(60))
        .unwrap();
    let parent = child.parent_clip().unwrap();
    assert_ne!(parent, new);
    assert_eq!(whole.clip(parent).unwrap().timeline_start, TimeCode(60));
}

/// Fades and a word reveal are divided over the parts and move nothing.
#[test]
fn the_parts_of_a_title_that_fades_and_moves_stay_one_clip() {
    let mut start = project(&[&[], &[(0, 60)]]);
    let title = Title {
        text: "one two three".into(),
        fade_in_frames: TimeCode(10),
        fade_out_frames: TimeCode(10),
        words_revealed_curve: Some(Box::new(curve(&[(0, 0), (50, 3)]))),
        lettering: Some(Box::new(Lettering {
            entrance: Some(TextMovePreset::Rise.entrance(start.fps)),
            spacing: 25,
            spacing_curve: Some(curve(&[(0, 25), (50, 75)])),
            ..Lettering::default()
        })),
        ..Title::default()
    };
    let add = Operation::AddTitle {
        track: TrackId(1),
        at: TimeCode(0),
        duration: TimeCode(60),
        title,
    };
    // The title is clip 2 and follows nothing; clip 1 follows it.
    all(
        &mut start,
        &[
            add,
            transform(2, &[("scale_percent", 50)]),
            keys(2, "x_percent", &[(0, 0), (59, 60)]),
            follow(1, 2, None),
        ],
    );
    with_take(&mut start);

    // A split can remove a move. It cannot turn a rise into a fade.
    let mut changed = start.clone();
    let change = Operation::SetTitleAnimation {
        clip: ClipId(3),
        animation: TitleAnimation::Entrance(Some(TextMovePreset::Fade.entrance(start.fps))),
    };
    all(&mut changed, &[split(2, 2), change]);
    refused(&changed, &delete(2), 2);

    let mut document = start.clone();
    edit(
        &mut document,
        &three_point(1, ThreePointMode::Insert, 30, 30),
    )
    .unwrap();
    let after = |track: usize| {
        (document.tracks[track].clips.iter())
            .find(|clip| clip.timeline_start == TimeCode(60))
            .unwrap()
    };
    assert_eq!(after(1).parent_clip(), Some(after(0).id));
    assert_near(
        corners(&document, after(1).id.0, 75),
        corners(&start, 1, 45),
        1e-6,
        "after the gap",
    );

    let mut document = start.clone();
    all(&mut document, &[split(2, 30), delete(2)]);
    assert_eq!(parent_of(&document, 1), Some(3));
    assert_near(
        corners(&document, 1, 45),
        corners(&start, 1, 45),
        1e-6,
        "the part that is left",
    );
}

/// Several parts taken away at once count as one piece: what touches it takes
/// over, whichever route takes them.
#[test]
fn removing_several_parts_is_one_hand_over() {
    let mut start = pair((0, 90), (0, 90));
    with_take(&mut start);
    all(&mut start, &[split(1, 30), split(3, 60)]);
    // Parts 1, 3 and 4 on track 1.
    let own = |remove: &[u64], mode| {
        let extra = paste(&start, &[4], &start, 200, mode);
        extra
            .removing(&remove.iter().map(|clip| ClipId(*clip)).collect())
            .operations
    };
    let insert = ThreePointMode::Insert;
    let overwrite = ThreePointMode::Overwrite;
    for (heir, operations) in [
        (4, vec![three_point(1, overwrite, 0, 60)]),
        (1, vec![three_point(1, overwrite, 30, 60)]),
        (4, own(&[1, 3], overwrite)),
        (4, own(&[1, 3], insert)),
        (1, own(&[4, 3], insert)),
        (1, vec![delete(4), delete(3)]),
    ] {
        for lost in [1, 3, 4] {
            let mut document = start.clone();
            edit(&mut document, &follow(2, lost, None)).unwrap();
            all(&mut document, &operations);
            assert_eq!(parent_of(&document, 2), Some(heir), "{lost} {operations:?}");
        }
    }
    // Two edits one after the other: the first leaves a gap between the parts.
    let mut document = start.clone();
    all(&mut document, &[follow(2, 4, None), delete(3)]);
    refused(&document, &delete(4), 4);
    for operation in [
        three_point(1, overwrite, 0, 90),
        own(&[1, 3, 4], overwrite).remove(0),
        own(&[1, 3, 4], insert).remove(0),
        Operation::RemoveTrack { track: TrackId(1) },
    ] {
        refused(&start, &operation, 1);
    }
}

#[test]
fn breaking_a_followed_shot_is_deleting_a_parent() {
    let mut document = project(&[&[(0, 60)], &[(0, 60)]]);
    let make = Operation::MakeComposite {
        composite: SHOT,
        name: "Arm".to_owned(),
        clips: vec![ClipId(1)],
    };
    edit(&mut document, &make).unwrap();
    let shown = document.tracks[0].clips[0].id.0;
    all(&mut document, &[follow(2, shown, None), split(shown, 30)]);
    let last = document.tracks[0].clips[1].id;
    let open = |clip| Operation::BreakComposite { clips: vec![clip] };
    edit(&mut document, &open(ClipId(shown))).unwrap();
    assert_eq!(parent_of(&document, 2), Some(last.0));
    refused(&document, &open(last), last.0);
}

/// A layer that starts after the lost part goes with the part after it.
#[test]
fn a_later_layer_prefers_the_later_part() {
    let mut document = pair((0, 90), (0, 90));
    all(
        &mut document,
        &[split(1, 30), split(3, 60), split(2, 60), follow(5, 3, None)],
    );
    edit(&mut document, &follow(2, 3, None)).unwrap();
    edit(&mut document, &delete(3)).unwrap();
    assert_eq!(parent_of(&document, 2), Some(1));
    assert_eq!(parent_of(&document, 5), Some(4));
}

const NONE: [u64; 0] = [];

fn slipped(start: &Document, operations: &[Operation]) -> Vec<u64> {
    let mut after = start.clone();
    all(&mut after, operations);
    let layers = slipped_layers(start, &after);
    layers.iter().map(|clip| clip.0).collect()
}

#[test]
fn a_layer_whose_parent_changed_through_a_cut_is_named_when_it_moves() {
    // An insert on the parent's track alone.
    let mut start = travelling((0, 50), (25, 100), 0, 49);
    with_take(&mut start);
    edit(&mut start, &unlock(2)).unwrap();
    let insert = three_point(1, ThreePointMode::Insert, 25, 50);
    let mut after = start.clone();
    edit(&mut after, &insert).unwrap();
    assert_ne!(parent_of(&after, 2), Some(1));
    assert_eq!(slipped(&start, &[insert]), [2]);

    // A ripple that moves the child and not the part that takes over.
    let mut start = travelling((0, 100), (100, 150), 0, 140);
    edit(&mut start, &split(1, 50)).unwrap();
    assert_eq!(parent_of(&start, 2), Some(3));
    assert_eq!(slipped(&start, &[ripple_delete(3)]), [2]);

    // The part of the child after the gap is a new clip.
    let mut start = travelling((0, 100), (0, 100), 0, 99);
    with_take(&mut start);
    edit(&mut start, &unlock(1)).unwrap();
    let insert = three_point(2, ThreePointMode::Insert, 50, 30);
    let mut after = start.clone();
    edit(&mut after, &insert).unwrap();
    let moved = (after.tracks[1].clips.iter())
        .find(|clip| clip.timeline_start == TimeCode(80))
        .unwrap();
    assert_eq!(slipped(&start, &[insert]), [moved.id.0]);

    // With both tracks moved, or only cut, nothing slips.
    let mut start = travelling((0, 100), (0, 100), 0, 99);
    with_take(&mut start);
    let insert = three_point(1, ThreePointMode::Insert, 50, 30);
    assert_eq!(slipped(&start, &[insert]), NONE);
    assert_eq!(slipped(&start, &[split(1, 40), split(2, 40)]), NONE);
    assert_eq!(slipped(&start, &[split(1, 40), delete(1)]), NONE);
    let copy = paste(&start, &[2], &start, 200, ThreePointMode::Overwrite);
    assert_eq!(slipped(&start, &copy.operations), NONE);
}

#[test]
fn a_parent_whose_keys_are_fitted_to_a_new_length_moves_its_layers() {
    let mut start = pair((0, 60), (0, 60));
    let mut timed = curve(&[(0, 0), (30, 50), (59, 0)]);
    let whole = TimeCode(60);
    (timed.fit_motion(ProtectedFrames::default(), whole, whole)).unwrap();
    let set = Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "x_percent".to_owned(),
        curve: timed,
    };
    edit(&mut start, &set).unwrap();
    let trim = |clip| Operation::TrimClip {
        clip: ClipId(clip),
        new_source: TimeCode(0)..TimeCode(30),
    };
    assert_eq!(slipped(&start, &[trim(1)]), [2]);
    assert_eq!(slipped(&start, &[trim(2)]), NONE);
}

#[test]
fn nothing_is_said_when_nothing_moves_on_screen() {
    // A rolled cut trims the left edge of a solid without moving its source.
    let mut start = project(&[&[(0, 100)], &[(0, 40), (40, 100)]]);
    all(
        &mut start,
        &[
            transform(1, &[("scale_percent", 50)]),
            keys(1, "x_percent", &[(0, 0), (99, 60)]),
            follow(3, 1, None),
        ],
    );
    let roll = Operation::RollEdit {
        left_clip: ClipId(2),
        right_clip: ClipId(3),
        to: TimeCode(50),
    };
    assert_eq!(slipped(&start, &[roll]), NONE);

    // A transform that is switched off carries nothing.
    let start = travelling((0, 100), (0, 100), 0, 99);
    assert_eq!(slipped(&start, &[to(1, 1, 20)]), [2]);
    let mut off = start.clone();
    let switch = Operation::SetEffectEnabled {
        clip: ClipId(1),
        effect: EffectId(1),
        enabled: false,
    };
    edit(&mut off, &switch).unwrap();
    assert_eq!(slipped(&off, &[to(1, 1, 20)]), NONE);
    assert_eq!(slipped(&off, &[to(2, 2, 20)]), NONE);

    // Nor does a movement while the layer is not there.
    let start = travelling((0, 200), (0, 20), 100, 150);
    assert_eq!(slipped(&start, &[to(1, 1, 20)]), NONE);
    assert_eq!(slipped(&start, &[to(2, 2, 60)]), NONE);
    assert_eq!(slipped(&start, &[to(2, 2, 90)]), [2]);

    // A parent whose own values were changed takes its layers along on purpose.
    let start = travelling((0, 100), (0, 100), 0, 99);
    assert_eq!(
        slipped(&start, &[keys(1, "x_percent", &[(5, 0), (104, 60)])]),
        NONE
    );
    assert_eq!(
        slipped(
            &start,
            &[keys(1, "x_percent", &[(7, 9), (50, 80)]), to(1, 1, 20)]
        ),
        [2]
    );
}

#[test]
fn a_one_frame_nudge_moves_a_layer_between_keyframes() {
    let mut start = pair((0, 64), (0, 80));
    edit(&mut start, &keys(1, "x_percent", &[(0, 0), (60, 4)])).unwrap();
    let mut after = start.clone();
    edit(&mut after, &to(1, 1, 1)).unwrap();
    // The rounded offsets differ only at frames 8, 23, 38 and 53.
    assert_eq!(slipped_layers(&start, &after), [ClipId(2)]);
    assert_eq!(CarriedLayers::between(&start, &after).moved, [ClipId(2)]);
}

#[test]
fn moving_a_child_and_shortening_its_tail_still_shifts_its_frames() {
    let start = travelling((0, 100), (0, 100), 0, 99);
    let trim = Operation::TrimClip {
        clip: ClipId(2),
        new_source: TimeCode(0)..TimeCode(90),
    };
    assert_eq!(slipped(&start, &[to(2, 2, 10), trim]), [2]);
}

#[test]
fn a_long_pause_between_keys_can_be_skipped() {
    let end = 10_000_000;
    let mut start = pair((0, end + 10), (0, end));
    let mut motion = keys(1, "x_percent", &[(0, 0), (end, 4)]);
    if let Operation::SetEffectKeyframes { curve, .. } = &mut motion {
        curve.keyframes[0].interpolation = KeyframeInterpolation::Hold;
    }
    edit(&mut start, &motion).unwrap();
    assert_eq!(slipped(&start, &[to(1, 1, 1)]), NONE);
}
