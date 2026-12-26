//! Layer parenting: a layer goes along with the one it follows, stays put when
//! the link is made or cleared, and is never left following something else.

use kinewright_core::*;

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle as _;

const SHOT: CompositeId = CompositeId(1);

/// Every edit is also undone, redone, saved and opened again on a copy.
fn edit(document: &mut Document, operation: &Operation) -> Result<(), OpError> {
    let before = document.clone();
    let result = operation.apply_with_history_oracle(document);
    match result {
        Ok(()) => document.validate().expect("the project stays valid"),
        Err(_) => assert_eq!(*document, before, "a refused edit changes nothing"),
    }
    result
}

/// Solids on video tracks 1, 2, ... with clips 1, 2, ... coloured by their id.
fn project(tracks: &[&[(i64, i64)]]) -> Document {
    let mut document = Document::default();
    let mut clip = 0;
    for (index, spans) in tracks.iter().enumerate() {
        let id = TrackId(index as u64 + 1);
        let track = Track {
            id,
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        edit(&mut document, &Operation::AddTrack { track }).unwrap();
        for (start, end) in *spans {
            clip += 1;
            let solid = Operation::AddSolidClip {
                track: id,
                timeline_start: TimeCode(*start),
                duration: TimeCode(end - start),
                color: SolidColor {
                    r: clip,
                    g: 0,
                    b: 0,
                },
            };
            edit(&mut document, &solid).unwrap();
        }
    }
    document
}

fn transform(clip: u64, parameters: &[(&str, i64)]) -> Operation {
    Operation::AddEffect {
        clip: ClipId(clip),
        effect: Effect {
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: (parameters.iter())
                .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        },
    }
}

fn keys(clip: u64, parameter: &str, keys: &[(i64, i64)]) -> Operation {
    Operation::SetEffectKeyframes {
        clip: ClipId(clip),
        effect: EffectId(1),
        name: parameter.to_owned(),
        curve: curve(keys),
    }
}

fn curve(keys: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        keyframes: (keys.iter())
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    }
}

fn follow(clip: u64, parent: impl Into<Option<u64>>, keep_at: impl Into<Option<i64>>) -> Operation {
    Operation::SetClipParent {
        clip: ClipId(clip),
        parent: parent.into().map(ClipId),
        keep_at: keep_at.into().map(TimeCode),
        offset: None,
    }
}

fn parent_of(document: &Document, clip: u64) -> Option<u64> {
    let clip = document.clip(ClipId(clip)).expect("the clip exists");
    clip.parent_clip().map(|parent| parent.0)
}

/// Where the corners of a layer land at a frame, in pixels from the middle.
fn corners(document: &Document, clip: u64, at: i64) -> [[f64; 2]; 3] {
    let clip = document.clip(ClipId(clip)).expect("the clip exists");
    let at = TimeCode(at);
    let frame = document.resolution;
    let local = TimeCode(at.0 - clip.timeline_start.0);
    let own = Placement::of(&clip.effects, local, frame);
    let whole = (document.timeline().carrier(clip, at))
        .map_or(own, |carrier| carrier.after(&own))
        .shares(frame);
    let [width, height] = [frame.0, frame.1].map(f64::from);
    [[-0.5, -0.5], [0.5, -0.5], [-0.5, 0.5]].map(|[x, y]| {
        [
            (whole[0] * x + whole[1] * y + whole[2]) * width,
            (whole[3] * x + whole[4] * y + whole[5]) * height,
        ]
    })
}

#[track_caller]
fn assert_near(got: [[f64; 2]; 3], want: [[f64; 2]; 3], pixels: f64, what: &str) {
    for (got, want) in got.into_iter().zip(want) {
        assert!(
            (got[0] - want[0]).hypot(got[1] - want[1]) < pixels,
            "{what}: {got:?}, not {want:?}"
        );
    }
}

/// Clip 1 turns and travels, clip 2 sits on it.
fn carried() -> Document {
    let mut document = project(&[&[(0, 100)], &[(0, 100)]]);
    for operation in [
        transform(1, &[("scale_percent", 50), ("y_percent", 10)]),
        keys(1, "x_percent", &[(10, -40), (90, 40)]),
        keys(1, "rotation_centidegrees", &[(10, 0), (90, 27_000)]),
        transform(2, &[("scale_percent", 20), ("x_percent", 25)]),
        follow(2, 1, 40),
    ] {
        edit(&mut document, &operation).unwrap();
    }
    document
}

#[test]
fn a_link_is_set_and_cleared_without_a_jump_and_an_unused_one_is_not_saved() {
    let mut document = project(&[&[(0, 100)], &[(0, 100)]]);
    let saved = serde_json::to_string(&document).unwrap();
    assert!(!saved.contains("parent"), "{saved}");
    edit(
        &mut document,
        &transform(1, &[("rotation_centidegrees", 3_000)]),
    )
    .unwrap();
    edit(&mut document, &keys(1, "x_percent", &[(0, 0), (99, 60)])).unwrap();
    edit(
        &mut document,
        &transform(2, &[("scale_percent", 30), ("y_percent", -20)]),
    )
    .unwrap();
    let plain = document.clone();

    edit(&mut document, &follow(2, 1, 33)).unwrap();
    assert_near(
        corners(&document, 2, 33),
        corners(&plain, 2, 33),
        0.01,
        "linking",
    );
    let [before, after] = [33, 66].map(|at| corners(&document, 2, at));
    assert!(after[0][0] - before[0][0] > 300.0, "it goes along");
    assert_eq!(
        document.clip(ClipId(2)).unwrap().effects,
        plain.clip(ClipId(2)).unwrap().effects,
        "its own values stay"
    );

    // At the same frame, clearing leaves nothing behind.
    let mut cleared = document.clone();
    edit(&mut cleared, &follow(2, None, 33)).unwrap();
    assert_eq!(cleared, plain);

    // At another, the layer keeps the offset it had picked up.
    let there = corners(&document, 2, 80);
    edit(&mut document, &follow(2, None, 80)).unwrap();
    assert_eq!(parent_of(&document, 2), None);
    assert_near(corners(&document, 2, 80), there, 0.01, "clearing");
    assert_near(
        corners(&document, 2, 10),
        there,
        0.01,
        "it no longer travels",
    );
    // It can be dropped, and is then gone from the file.
    edit(&mut document, &follow(2, None, None)).unwrap();
    assert_eq!(document, plain);
}

#[test]
fn a_link_can_repeat_the_offset_of_another() {
    let mut document = carried();
    let link = *document.clip(ClipId(2)).unwrap().parent.as_deref().unwrap();
    assert_ne!(link.offset, ParentOffset::NONE);
    let set = |keep_at, offset| Operation::SetClipParent {
        clip: ClipId(2),
        parent: Some(ClipId(1)),
        keep_at,
        offset,
    };
    let there = corners(&document, 2, 70);
    edit(&mut document, &set(None, None)).unwrap();
    assert_ne!(corners(&document, 2, 70), there);
    edit(&mut document, &set(None, Some(link.offset))).unwrap();
    assert_eq!(corners(&document, 2, 70), there);

    let flat = ParentOffset {
        turn: [0; 4],
        ..link.offset
    };
    for refused in [
        set(Some(TimeCode(3)), Some(link.offset)),
        set(None, Some(flat)),
    ] {
        let error = edit(&mut document, &refused).unwrap_err();
        assert!(
            matches!(
                error,
                OpError::InvalidClipParent {
                    clip: ClipId(2),
                    ..
                }
            ),
            "{error}"
        );
    }
}

#[test]
fn opacity_and_switches_are_not_inherited() {
    let mut document = carried();
    let there = corners(&document, 2, 70);
    let off = Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    };
    edit(&mut document, &off).unwrap();
    assert_eq!(
        corners(&document, 2, 70),
        there,
        "a hidden parent still carries"
    );
}

#[test]
fn a_loop_a_long_chain_and_a_parent_out_of_reach_are_refused() {
    let mut document = project(&[&[(0, 10)][..]; 19]);
    let refused = |document: &mut Document, operation: &Operation| {
        let result = edit(document, operation);
        result.expect_err(&format!("{operation:?}")).to_string()
    };
    assert!(refused(&mut document, &follow(1, 1, 0)).contains("itself"));
    assert!(refused(&mut document, &follow(1, 99, 0)).contains("does not exist"));
    for clip in 2..=17 {
        edit(&mut document, &follow(clip, clip - 1, 0)).unwrap();
    }
    assert!(refused(&mut document, &follow(18, 17, 0)).contains("16 parents"));
    assert!(refused(&mut document, &follow(1, 18, 0)).contains("16 parents"));
    assert!(refused(&mut document, &follow(1, 17, 0)).contains("in turn"));
    let timeline = document.timeline();
    let choices = |clip| -> Vec<u64> {
        let clips = timeline.parent_choices(ClipId(clip));
        clips.iter().map(|clip| clip.id.0).collect()
    };
    assert_eq!(choices(1), Vec::<u64>::new());
    assert_eq!(choices(17), (1..17).chain([18, 19]).collect::<Vec<_>>());
    assert_eq!(choices(18), (1..17).chain([19]).collect::<Vec<_>>());
    // Every choice offered is accepted, and nothing else is.
    for clip in [1, 9, 17, 18] {
        let offered = choices(clip);
        for parent in 1..=19 {
            let mut copy = document.clone();
            let result = follow(clip, parent, 0).apply(&mut copy);
            assert_eq!(result.is_ok(), offered.contains(&parent), "{clip} {parent}");
        }
    }

    // Too small to say where the layer would be.
    let mut document = project(&[&[(0, 10)], &[(0, 10)], &[(0, 10)]]);
    let tiny = [
        ("scale_percent", 1),
        ("scale_x_percent", 1),
        ("scale_y_percent", 1),
        ("scale_fine_hundredths", 100),
    ];
    for clip in [1, 2] {
        edit(&mut document, &transform(clip, &tiny)).unwrap();
    }
    edit(&mut document, &follow(2, 1, None)).unwrap();
    let reason = refused(&mut document, &follow(3, 2, 0));
    assert!(reason.contains("too small"), "{reason}");
    edit(&mut document, &follow(3, 2, None)).unwrap();
}

#[test]
fn a_broken_file_is_refused() {
    fn link(document: &mut Document, clip: usize) -> &mut Option<Box<ParentLink>> {
        &mut document.tracks[clip - 1].clips[0].parent
    }
    let good = carried();
    let broken = |change: &dyn Fn(&mut Document)| {
        let mut document = good.clone();
        change(&mut document);
        document.validate().unwrap_err().to_string()
    };
    let to = |clip: Option<u64>, offset| {
        let clip = clip.map(ClipId);
        Some(Box::new(ParentLink { clip, offset }))
    };
    let none = ParentOffset::NONE;
    let flat = ParentOffset {
        turn: [0; 4],
        ..none
    };
    assert!(broken(&|it| *link(it, 1) = to(Some(2), none)).contains("in turn"));
    assert!(broken(&|it| *link(it, 1) = to(Some(1), none)).contains("in turn"));
    assert!(broken(&|it| *link(it, 1) = to(Some(7), none)).contains("follows clip 7"));
    assert!(broken(&|it| *link(it, 1) = to(None, none)).contains("names no clip"));
    assert!(broken(&|it| *link(it, 1) = to(None, flat)).contains("out of range"));
}

#[test]
fn a_followed_clip_stays_until_nothing_follows_it() {
    let mut document = carried();
    let delete = |clip| Operation::DeleteClip { clip: ClipId(clip) };
    for operation in [
        delete(1),
        Operation::RippleDeleteClip { clip: ClipId(1) },
        Operation::OverwriteMove {
            moves: vec![ClipMove {
                clip: ClipId(2),
                to_track: TrackId(1),
                to: TimeCode(0),
            }],
        },
    ] {
        let error = edit(&mut document, &operation).unwrap_err();
        assert_eq!(
            error,
            OpError::MissingClipParent {
                clip: ClipId(2),
                parent: ClipId(1)
            }
        );
    }
    let both = [delete(2), delete(1)];
    apply_batch(&mut document.clone(), &both).unwrap();
}

/// The new clip of an overwrite takes the lowest free id, which may be the one
/// the parent had.
#[test]
fn a_new_clip_never_becomes_a_parent_by_taking_its_id() {
    let mut document = project(&[&[(0, 50)], &[(0, 50)]]);
    let asset = MediaAsset {
        id: AssetId(1),
        path: "take.mov".into(),
        remote_locator: None,
        name: "take".to_owned(),
        duration: TimeCode(200),
        fps: document.fps,
        kind: MediaKind::Video,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    edit(&mut document, &Operation::AddAsset { asset }).unwrap();
    edit(&mut document, &follow(1, 2, 0)).unwrap();
    let error = edit(
        &mut document,
        &Operation::ThreePointEdit {
            track: TrackId(2),
            asset: AssetId(1),
            source_in: Some(TimeCode(0)),
            source_out: Some(TimeCode(60)),
            timeline_in: Some(TimeCode(0)),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
        },
    );
    assert!(
        matches!(error, Err(OpError::MissingClipParent { .. })),
        "{error:?}"
    );
}

#[test]
fn trimming_or_splitting_a_parent_moves_nothing() {
    let start = carried();
    let frames = [0, 25, 59, 60, 99];
    let still = |document: &Document, clip: u64, was: u64, what: &str| {
        for at in frames {
            assert_near(
                corners(document, clip, at),
                corners(&start, was, at),
                1e-6,
                what,
            );
        }
    };
    let mut document = start.clone();
    let trim = Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(30)..TimeCode(50),
    };
    edit(&mut document, &trim).unwrap();
    still(&document, 2, 2, "trimmed both ends");

    let split = |clip| Operation::SplitClip {
        clip: ClipId(clip),
        at: TimeCode(60),
    };
    // Whichever is cut first, the right part follows the right part.
    for order in [[1, 2], [2, 1]] {
        let mut document = start.clone();
        edit(&mut document, &split(order[0])).unwrap();
        edit(&mut document, &split(order[1])).unwrap();
        let right = |clip: u64| if clip == order[0] { 3 } else { 4 };
        assert_eq!(parent_of(&document, 2), Some(1), "{order:?}");
        assert_eq!(parent_of(&document, right(2)), Some(right(1)), "{order:?}");
        still(&document, 2, 2, "the left part");
        still(&document, right(2), 2, "the right part");
        // Either part of the parent can go: the other one takes over.
        for gone in [1, right(1)] {
            let mut document = document.clone();
            let delete = Operation::DeleteClip { clip: ClipId(gone) };
            edit(&mut document, &delete).unwrap();
            let left = if gone == 1 { right(1) } else { 1 };
            assert_eq!(parent_of(&document, 2), Some(left));
            still(&document, 2, 2, "after deleting a part");
            still(&document, right(2), 2, "after deleting a part");
        }
    }
}

/// An insert opens a gap through parent and child alike.
#[test]
fn an_insert_keeps_the_parts_after_the_gap_together() {
    let start = carried();
    let mut document = start.clone();
    let copied = CopiedClips::copy(&document, &[ClipId(1)].into()).unwrap();
    let plan = copied
        .paste(&document, TimeCode(60), ThreePointMode::Insert)
        .unwrap();
    for operation in &plan.operations {
        edit(&mut document, operation).unwrap();
    }
    for track in &document.tracks {
        for clip in &track.clips {
            let was = if track.id == TrackId(1) { 1 } else { 2 };
            let at = clip.timeline_start.0;
            if plan.clips.contains(&clip.id) {
                continue;
            }
            let shift = if at >= 160 { 100 } else { 0 };
            assert_near(
                corners(&document, clip.id.0, at + 20),
                corners(&start, was, at + 20 - shift),
                1e-6,
                &format!("clip {} on track {}", clip.id, track.id),
            );
        }
    }
}

/// Covering the middle of a parent leaves both ends, and covering an end
/// leaves the other.
#[test]
fn covering_part_of_a_parent_keeps_its_layers() {
    for (from, to) in [(40, 60), (0, 60), (40, 100)] {
        let mut document = project(&[&[(0, 100)], &[(0, 100)], &[(0, to - from)]]);
        edit(&mut document, &transform(1, &[("scale_percent", 50)])).unwrap();
        edit(&mut document, &keys(1, "x_percent", &[(0, 0), (99, 90)])).unwrap();
        edit(&mut document, &follow(2, 1, 20)).unwrap();
        edit(&mut document, &follow(3, 1, 20)).unwrap();
        let start = document.clone();
        let cover = Operation::OverwriteMove {
            moves: vec![ClipMove {
                clip: ClipId(3),
                to_track: TrackId(1),
                to: TimeCode(from),
            }],
        };
        edit(&mut document, &cover).unwrap();
        for at in [0, 50, 99] {
            assert_near(
                corners(&document, 2, at),
                corners(&start, 2, at),
                1e-6,
                &format!("{from}..{to}"),
            );
        }
    }
}

#[test]
fn a_layer_moved_in_time_against_its_parent_is_named() {
    let start = carried();
    let to = |clip, at| Operation::MoveClip {
        clip: ClipId(clip),
        to_track: TrackId(clip),
        to: TimeCode(at),
    };
    let slipped = |operations: &[Operation]| {
        let mut after = start.clone();
        apply_batch(&mut after, operations).unwrap();
        slipped_layers(&start, &after)
    };
    assert_eq!(slipped(&[to(1, 5)]), [ClipId(2)]);
    assert_eq!(slipped(&[to(2, 5)]), [ClipId(2)]);
    assert_eq!(slipped(&[to(1, 5), to(2, 5)]), []);
    assert_eq!(slipped(&[follow(2, None, 0), to(1, 5)]), []);
    assert_eq!(slipped(&[keys(1, "x_percent", &[(3, 1), (4, 2)])]), []);
    let trim = |clip| Operation::TrimClip {
        clip: ClipId(clip),
        new_source: TimeCode(30)..TimeCode(90),
    };
    assert_eq!(slipped(&[trim(1)]), []);
    assert_eq!(slipped(&[trim(2)]), []);
    // A parent that stands still carries a layer to the same place at any time.
    let mut still = start.clone();
    for name in ["x_percent", "rotation_centidegrees"] {
        let clear = Operation::ClearEffectKeyframes {
            clip: ClipId(1),
            effect: EffectId(1),
            name: name.to_owned(),
        };
        edit(&mut still, &clear).unwrap();
    }
    let mut moved = still.clone();
    edit(&mut moved, &to(1, 5)).unwrap();
    assert_eq!(slipped_layers(&still, &moved), []);
}

#[test]
fn copies_follow_copies_and_leave_the_originals_alone() {
    let start = carried();
    let paste = |document: &Document, clips: &[u64], at: i64| {
        let clips = clips.iter().map(|clip| ClipId(*clip)).collect();
        CopiedClips::copy(&start, &clips).unwrap().paste(
            document,
            TimeCode(at),
            ThreePointMode::Overwrite,
        )
    };
    let mut document = start.clone();
    let plan = paste(&document, &[1, 2], 200).unwrap();
    for operation in &plan.operations {
        edit(&mut document, operation).unwrap();
    }
    assert_eq!(parent_of(&document, 4), Some(3));
    assert_near(
        corners(&document, 4, 270),
        corners(&start, 2, 70),
        1e-6,
        "a copy",
    );
    assert_eq!(parent_of(&document, 2), Some(1));

    // Alone, a copy follows what the original follows, but only where that is.
    let mut document = start.clone();
    for operation in &paste(&document, &[2], 200).unwrap().operations {
        edit(&mut document, operation).unwrap();
    }
    assert_eq!(parent_of(&document, 3), Some(1));
    let mut elsewhere = start.clone();
    let shot = Operation::AddComposite {
        composite: SHOT,
        name: "Shot".to_owned(),
    };
    edit(&mut elsewhere, &shot).unwrap();
    let inside = elsewhere.opened_at(SHOT).unwrap();
    assert_eq!(
        paste(&inside, &[2], 0).unwrap_err(),
        PasteError::ParentNotCopied
    );
    assert!(paste(&inside, &[1, 2], 0).is_ok());
}

#[test]
fn a_copy_is_let_go_once_what_it_follows_is_gone() {
    let start = carried();
    let copied = CopiedClips::copy(&start, &[ClipId(2)].into()).unwrap();
    assert!(!copied.stands_alone());
    let mut after = start.clone();
    let delete = |clip| Operation::DeleteClip { clip: ClipId(clip) };
    let solid = Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode(0),
        duration: TimeCode(5),
        color: SolidColor::default(),
    };
    // The solid takes the id of the parent.
    let gone = vec![delete(2), delete(1), solid];
    apply_batch(&mut after, &gone).unwrap();
    assert!(after.clip(ClipId(1)).is_some());
    let change = JournalCommand::DoBatch(gone);
    assert!(!copied.same_after(&start, &after, Some(&change)));
    let mut turned = start.clone();
    let turn = keys(1, "rotation_centidegrees", &[(0, 5)]);
    turn.apply(&mut turned).unwrap();
    assert!(copied.same_after(&start, &turned, Some(&JournalCommand::Do(turn))));
}

#[test]
fn a_shot_takes_a_layer_and_what_it_follows_together() {
    let start = carried();
    let make = |clips: &[u64]| Operation::MakeComposite {
        composite: SHOT,
        name: "Arm".to_owned(),
        clips: clips.iter().map(|clip| ClipId(*clip)).collect(),
    };
    for alone in [1, 2] {
        let error = edit(&mut start.clone(), &make(&[alone])).unwrap_err();
        assert!(matches!(error, OpError::CompositeNotMakeable { .. }));
    }
    let mut document = start.clone();
    edit(&mut document, &make(&[1, 2])).unwrap();
    let inside = document.opened_at(SHOT).unwrap();
    assert_near(
        corners(&inside, 2, 70),
        corners(&start, 2, 70),
        1e-6,
        "inside",
    );

    // Links work inside a shot, and the shot's own clip can follow another.
    let shown = document.tracks.iter().flat_map(|track| &track.clips);
    let shown = shown.map(|clip| clip.id).collect::<Vec<_>>();
    let mut broken = document.clone();
    let open = Operation::BreakComposite {
        clips: shown.clone(),
    };
    edit(&mut broken, &open).unwrap();
    let clips: Vec<_> = broken
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .collect();
    let child = clips.iter().find(|clip| clip.parent.is_some()).unwrap().id;
    assert_ne!(parent_of(&broken, child.0), Some(1), "it follows the copy");
    assert_near(
        corners(&broken, child.0, 70),
        corners(&start, 2, 70),
        1e-6,
        "broken",
    );

    let solid = Operation::AddSolidClip {
        track: TrackId(3),
        timeline_start: TimeCode(0),
        duration: TimeCode(5),
        color: SolidColor::default(),
    };
    let track = Track {
        id: TrackId(3),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    let next = document.next_track_id().unwrap();
    let track = Track { id: next, ..track };
    edit(&mut document, &Operation::AddTrack { track }).unwrap();
    let Operation::AddSolidClip {
        timeline_start,
        duration,
        color,
        ..
    } = solid
    else {
        unreachable!()
    };
    let other = document.next_clip_id().unwrap().0;
    let solid = Operation::AddSolidClip {
        track: next,
        timeline_start,
        duration,
        color,
    };
    edit(&mut document, &solid).unwrap();
    let refusal = |child, parent| {
        let mut document = document.clone();
        edit(&mut document, &follow(child, parent, 0)).unwrap();
        edit(&mut document, &open).unwrap_err()
    };
    let error = refusal(shown[0].0, other);
    assert!(matches!(error, OpError::CompositeNotBreakable { .. }));
    // Followed by another clip, it is a parent that would go.
    let error = refusal(other, shown[0].0);
    assert!(matches!(error, OpError::MissingClipParent { .. }));
}

/// xorshift, so a failure can be run again.
struct Random(u64);

impl Random {
    fn next(&mut self, range: std::ops::RangeInclusive<i64>) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let span = u64::try_from(range.end() - range.start() + 1).unwrap();
        range.start() + i64::try_from(self.0 % span).unwrap()
    }
}

/// Where a point of a layer lands, one layer at a time in floating point, the
/// way the renderer's shader places a layer. Pixels from the top left corner.
fn slow(document: &Document, clip: ClipId, at: i64, point: [f64; 2]) -> [f64; 2] {
    let clip = document.clip(clip).unwrap();
    let [width, height] = [document.resolution.0, document.resolution.1].map(f64::from);
    let [mut x, mut y] = point;
    for effect in &clip.effects {
        let value = |name: &str, neutral: f64| {
            let local = TimeCode(at - clip.timeline_start.0);
            let value = effect.integer_parameter_at(name, local);
            value.map_or(neutral, |value| f64::from(i32::try_from(value).unwrap()))
        };
        let anchor = [
            value("anchor_x_basis_points", 5_000.0) / 1e4 * width,
            value("anchor_y_basis_points", 5_000.0) / 1e4 * height,
        ];
        let scale = value("scale_percent", 100.0) / 100.0;
        let angle = (value("rotation_centidegrees", 0.0) / 100.0).to_radians();
        let across = (x - anchor[0]) * scale * value("scale_x_percent", 100.0) / 100.0;
        let down = (y - anchor[1]) * scale * value("scale_y_percent", 100.0) / 100.0;
        x = across * angle.cos() - down * angle.sin()
            + anchor[0]
            + value("x_basis_points", 0.0) / 1e4 * width;
        y = across * angle.sin()
            + down * angle.cos()
            + anchor[1]
            + value("y_basis_points", 0.0) / 1e4 * height;
    }
    match clip.parent_clip() {
        Some(parent) => slow(document, parent, at, [x, y]),
        None => [x, y],
    }
}

#[test]
fn chains_of_random_transforms_match_a_slow_reference() {
    let mut random = Random(0x5EED);
    let mut worst = 0.0_f64;
    for round in 0..500_i64 {
        let depth = usize::try_from(round).unwrap() % (PARENT_DEPTH_MAX + 1) + 1;
        let mut document = project(&[]);
        document.resolution = [(1920, 1080), (1080, 1920), (720, 720), (4096, 1716)]
            [usize::try_from(random.next(0..=3)).unwrap()];
        for index in 0..depth {
            let id = index as u64 + 1;
            let mut clip = Clip::showing(
                ClipId(id),
                ClipContent::Solid(SolidColor::default()),
                TimeCode::ZERO..TimeCode(50),
                TimeCode(random.next(0..=40)),
            );
            let Operation::AddEffect { mut effect, .. } = transform(
                id,
                &[
                    ("scale_percent", random.next(50..=200)),
                    ("scale_x_percent", random.next(70..=140)),
                    ("scale_y_percent", random.next(70..=140)),
                    ("x_basis_points", random.next(-3_000..=3_000)),
                    ("y_basis_points", random.next(-3_000..=3_000)),
                    ("anchor_x_basis_points", random.next(0..=10_000)),
                    ("anchor_y_basis_points", random.next(0..=10_000)),
                ],
            ) else {
                unreachable!()
            };
            let turn = [0, 49].map(|at| (at, random.next(-36_000..=36_000)));
            (effect.keyframes).insert("rotation_centidegrees".to_owned(), curve(&turn));
            clip.effects.push(effect);
            if index > 0 {
                clip.parent = Some(Box::new(ParentLink {
                    clip: Some(ClipId(id - 1)),
                    offset: ParentOffset::NONE,
                }));
            }
            document.tracks.push(Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            });
        }
        let ends = document.tracks.iter().flat_map(|track| &track.clips);
        let ends = ends.map(|clip| clip.timeline_start.0 + 50);
        document.duration = TimeCode(ends.max().unwrap());
        document.validate().unwrap();
        for at in [0, 17, 45, 89] {
            let [width, height] = [document.resolution.0, document.resolution.1].map(f64::from);
            for index in 1..=depth as u64 {
                let got = corners(&document, index, at);
                let points = [[0.0, 0.0], [width, 0.0], [0.0, height]];
                let want = points.map(|point| {
                    let [x, y] = slow(&document, ClipId(index), at, point);
                    [x - width / 2.0, y - height / 2.0]
                });
                for (got, want) in got.into_iter().zip(want) {
                    let off = (got[0] - want[0]).hypot(got[1] - want[1]);
                    // As a share of how far out it is, once that is off screen.
                    worst = worst.max(off / want[0].hypot(want[1]).max(width));
                }
            }
        }
    }
    assert!(worst < 1e-8, "{worst}");
}

/// Thousands of layers on one parent take one look at the timeline.
#[test]
fn thousands_of_layers_can_follow_one() {
    let mut document = project(&[&[(0, 10)]]);
    for index in 0..4_000_u64 {
        let mut clip = document.tracks[0].clips[0].clone();
        clip.id = ClipId(index + 2);
        clip.parent = Some(Box::new(ParentLink {
            clip: Some(ClipId(1)),
            offset: ParentOffset::NONE,
        }));
        document.tracks.push(Track {
            id: TrackId(index + 2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        });
    }
    let started = std::time::Instant::now();
    let split = Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(5),
    };
    split.apply(&mut document).unwrap();
    let delete = Operation::DeleteClip { clip: ClipId(1) };
    delete.apply(&mut document).unwrap();
    let following = (document.timeline().video_clips())
        .filter(|clip| clip.parent_clip() == Some(ClipId(4_002)));
    assert_eq!(following.count(), 4_000);
    assert_eq!(document.timeline().parent_choices(ClipId(4_002)).len(), 0);
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

#[path = "parenting/cuts.rs"]
mod cuts;

#[path = "parenting/scale.rs"]
mod scale;
