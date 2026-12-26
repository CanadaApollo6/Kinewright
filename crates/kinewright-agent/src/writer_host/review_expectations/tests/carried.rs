//! Review of graphics and adjustments that a parent moves.

use kinewright_core::{ParentLink, ParentOffset, output_review::OverlayBoundsRun};

use super::*;

fn following(mut clip: Clip, parent: Option<u64>, offset: ParentOffset) -> Clip {
    clip.parent = Some(Box::new(ParentLink {
        clip: parent.map(ClipId),
        offset,
    }));
    clip
}

/// A solid that jumps `x` percent to the right at frame 10 and back at 20.
fn jumping(id: u64, x: i64) -> Clip {
    let mut solid = clip(id, 0, 0, 0, 30);
    solid.content = ClipContent::Solid(kinewright_core::SolidColor { r: 0, g: 0, b: 0 });
    let mut effect = test_effect("transform", "x_percent", 0);
    effect.keyframes.insert(
        "x_percent".into(),
        AutomationCurve {
            motion: None,
            keyframes: vec![hold(0, 0), hold(10, x), hold(20, 0)],
        },
    );
    solid.effects.push(effect);
    solid
}

fn title_runs(document: &Document) -> Vec<OverlayBoundsRun> {
    let record = derive(document, &manifest(document), &[], &annotations()).unwrap();
    record
        .overlays
        .titles
        .known()
        .next()
        .unwrap()
        .visible
        .clone()
}

fn spans(runs: &[OverlayBoundsRun], document: &Document) -> bool {
    let span = |start, end| times(TimeCode(start)..TimeCode(end), document.fps).unwrap();
    runs.iter()
        .map(|run| run.output.clone())
        .collect::<Vec<_>>()
        == [span(0, 10), span(10, 20), span(20, 30)]
}

#[test]
fn a_title_is_expected_where_its_moving_parent_carries_it() {
    let still = title(2, 0, "Name", false);
    // Directly, and through a parent with nothing of its own to move.
    for between in [false, true] {
        let mut tracks = vec![track(1, vec![jumping(1, 10)])];
        let mut above = 1;
        if between {
            let mut middle = jumping(3, 0);
            middle.effects.clear();
            tracks.push(track(
                3,
                vec![following(middle, Some(1), ParentOffset::NONE)],
            ));
            above = 3;
        }
        let child = following(still.clone(), Some(above), ParentOffset::NONE);
        tracks.push(track(2, vec![child]));
        let document = doc(Vec::new(), tracks);
        let runs = title_runs(&document);
        assert!(spans(&runs, &document), "{runs:?}");
        let [first, moved, last] = [0, 1, 2].map(|run: usize| runs[run].bounds.unwrap());
        assert_eq!(first, last);
        // A tenth of the frame, give or take the pixel a moved quad may touch.
        let tenth = i32::try_from(document.resolution.0 / 10).unwrap();
        assert!((moved.left - first.left - tenth).abs() <= 2, "{runs:?}");
    }
    // The other way round: out of view first, seen later.
    let mut hidden = jumping(1, 0);
    let curve = hidden.effects[0].keyframes.get_mut("x_percent").unwrap();
    curve.keyframes = vec![hold(0, 100), hold(10, 0)];
    let child = following(still, Some(1), ParentOffset::NONE);
    let document = doc(
        Vec::new(),
        vec![track(1, vec![hidden]), track(2, vec![child])],
    );
    let runs = title_runs(&document);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].bounds.is_ok());
}

#[test]
fn a_carried_adjustment_moves_the_titles_below_it() {
    let graded = adjustment(3, 0, 30, test_effect("brightness", "percent", 10));
    let shifted = ParentOffset {
        shift: [250_000_000, 0],
        ..ParentOffset::NONE
    };
    let below = || track(1, vec![title(1, 0, "Lower title", false)]);
    let case = |parent, offset, x| {
        let layer = following(graded.clone(), parent, offset);
        doc(
            Vec::new(),
            vec![
                below(),
                track(2, vec![jumping(2, x)]),
                track(3, vec![layer]),
            ],
        )
    };
    let unknown = Err(OverlayUnknown::UpperLayerGeometry);
    // Only while the parent is away from its place.
    let runs = title_runs(&case(Some(2), ParentOffset::NONE, 40));
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert_eq!(runs[1].bounds, unknown);
    assert!(runs[0].bounds.is_ok() && runs[2].bounds.is_ok());
    // An offset stays where the parent was let go of.
    let runs = title_runs(&case(None, shifted, 0));
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].bounds, unknown);
    // A parent that moves nothing leaves the titles alone.
    let runs = title_runs(&case(Some(2), ParentOffset::NONE, 0));
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].bounds.is_ok());
}

/// The frames of everything a title follows are paid for.
#[test]
fn the_parents_of_a_title_count_towards_the_work_limit() {
    let mut parent = jumping(1, 0);
    parent.source_range.end = TimeCode(108_000);
    let curve = parent.effects[0].keyframes.get_mut("x_percent").unwrap();
    curve.keyframes = (0..10_000).map(|at| hold(at, 0)).collect();
    let mut child = title(2, 0, "Long title", false);
    child.source_range.end = TimeCode(108_000);
    let child = following(child, Some(1), ParentOffset::NONE);
    let document = doc(
        Vec::new(),
        vec![track(1, vec![parent]), track(2, vec![child])],
    );
    assert_bound(
        &derive(&document, &manifest(&document), &[], &annotations()),
        "derivation_work",
        MAX_REVIEW_DERIVATION_WORK,
    );
}

/// The same for a title inside a shot, under an adjustment of the main
/// timeline.
#[test]
fn a_carried_adjustment_moves_the_shots_below_it() {
    let layer = adjustment(3, 0, 30, test_effect("brightness", "percent", 10));
    let layer = following(layer, Some(2), ParentOffset::NONE);
    let mut document = doc(
        Vec::new(),
        vec![
            track(1, vec![title(1, 0, "Lower title", false)]),
            track(2, vec![jumping(2, 40)]),
            track(3, vec![layer]),
        ],
    );
    kinewright_core::Operation::MakeComposite {
        composite: kinewright_core::CompositeId(1),
        name: "card".into(),
        clips: vec![ClipId(1)],
    }
    .apply(&mut document)
    .unwrap();
    let runs = title_runs(&document);
    assert!(spans(&runs, &document), "{runs:?}");
    assert_eq!(runs[1].bounds, Err(OverlayUnknown::UpperLayerGeometry));
    assert!(runs[0].bounds.is_ok() && runs[2].bounds.is_ok());
}
