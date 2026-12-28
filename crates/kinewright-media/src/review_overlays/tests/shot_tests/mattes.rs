//! Review the part of a graphic that shows through a track matte. A graphic
//! used to shape another layer may never appear as itself.
use kinewright_core::{MatteChannel, TrackMatte};

use super::*;

const MATTED: &str = "a track matte changes how it looks";

fn shaped_by(track: u64) -> TrackMatte {
    TrackMatte {
        track: TrackId(track),
        channel: MatteChannel::Alpha,
        invert: false,
    }
}

/// A solid that is only there below `top` percent of the frame.
fn below(id: u64, duration: i64, top: i64) -> Clip {
    let mut solid = solid_clip(id, duration, BAR);
    let crop = effect(id, "crop", &[("top_percent", top)]);
    solid.effects.push(crop);
    solid
}

/// The lower third with a second name (26) at the top of the frame.
fn two_names() -> Document {
    let mut document = lower_third();
    let mut second = name_title(26, "John Roe");
    let ClipContent::Title(title) = &mut second.content else {
        unreachable!()
    };
    title.position = TitlePosition::Top;
    add(&mut document, 140, second);
    document.validate().expect("a valid fixture");
    document
}

/// Put a clip on a new top track of the first shot.
fn add(document: &mut Document, track: u64, clip: Clip) {
    document.composites[0]
        .tracks
        .extend(tracks(track, vec![clip]));
}

fn misspell(document: &mut Document, name: u64) {
    let tracks = (document.composites.iter_mut()).flat_map(|shot| &mut shot.tracks);
    let clip = (tracks.flat_map(|track| &mut track.clips))
        .find(|clip| clip.id == ClipId(name))
        .expect("the name is in a shot");
    let ClipContent::Title(title) = &mut clip.content else {
        panic!("clip {name} is a title");
    };
    title.text = title.text.replace(['o', 'e'], "a").into_boxed_str();
}

struct Case {
    name: &'static str,
    make: fn(&mut Document),
    /// The graphics a matte touches, by path.
    unchecked: &'static [&'static [u64]],
    /// One that no matte touches, and is wrong when `wrong` is misspelt.
    checked: &'static [u64],
    wrong: u64,
}

fn holds(case: &Case) {
    let mut reviewed = two_names();
    (case.make)(&mut reviewed);
    reviewed
        .validate()
        .unwrap_or_else(|e| panic!("{}: {e}", case.name));
    let mut encoded = reviewed.clone();
    misspell(&mut encoded, case.wrong);
    for (encoded, row, result) in [
        (&reviewed, ReviewRowResult::Unknown, ReviewRowResult::Pass),
        (&encoded, ReviewRowResult::Failed, ReviewRowResult::Failed),
    ] {
        let report = check(&reviewed, encoded);
        let name = case.name;
        println!("REVIEW_SHOTS matte={name}: {:?}", report.ranges);
        assert_eq!(report.row_result, row, "{name}: {report:#?}");
        let of = |clips: &[u64]| {
            let mut found = (report.ranges.iter()).filter(|range| range.clips == path(clips));
            let (Some(range), None) = (found.next(), found.next()) else {
                panic!("{name}: one range for {clips:?}: {:#?}", report.ranges);
            };
            range
        };
        for clips in case.unchecked {
            assert_eq!(of(clips).result, ReviewRowResult::Unknown, "{name}");
            assert_eq!(of(clips).reason, MATTED, "{name}");
            // It is listed for all of its own time.
            let frames = if clips[0] == 10 { [4, 14] } else { [24, 34] };
            assert_eq!(seen(of(clips)).2, frames, "{name}");
        }
        assert_eq!(of(case.checked).result, result, "{name}");
        let unknown = |it: &&ReviewedRange| it.result == ReviewRowResult::Unknown;
        assert_eq!(
            report.ranges.iter().filter(unknown).count(),
            case.unchecked.len(),
            "{name}: only what the matte touches is unchecked"
        );
        assert!(
            (report.findings.iter()).all(|finding| match &finding.detail {
                OverlayFindingKind::UnresolvedExpectation { reason } =>
                    reason == crate::review_stills::TRACK_MATTE_REASON,
                _ => row == ReviewRowResult::Failed,
            }),
            "{name}: {:#?}",
            report.findings
        );
    }
}

fn half(id: u64, duration: i64, center: i64) -> Clip {
    let mut shape = solid_clip(id, duration, PLATE);
    shape.effects.push(effect(
        id,
        "mask",
        &[("center_x_percent", center), ("width_percent", 50)],
    ));
    shape
}

fn check_shaped(
    cut: &Document,
    wrong: &Document,
    clips: &[u64],
    wrong_frames: [u64; 2],
    second_result: Option<ReviewRowResult>,
) {
    let right = check(cut, cut);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:#?}",
        right.ranges
    );
    let first = &right.overlays[0];
    assert_eq!(first.checked_frames, 10);
    assert_eq!(first.boundary_checked_frames, 2);
    let bad = check(cut, wrong);
    let affected = bad
        .ranges
        .iter()
        .find(|it| it.clips == path(clips))
        .unwrap();
    assert_eq!(
        seen(affected),
        (path(clips), ReviewRowResult::Failed, wrong_frames),
        "{:#?}",
        bad.ranges
    );
    if let Some(result) = second_result {
        let second = bad
            .ranges
            .iter()
            .find(|it| it.clips == path(&[11, 22]))
            .unwrap();
        assert_eq!(second.result, result);
    }
}

#[test]
fn a_matte_on_one_placement_of_a_shot_only_changes_that_use() {
    let plain = lower_third();
    let mut cut = plain.clone();
    cut.tracks[1].clips[0].track_matte = Some(shaped_by(70));
    cut.tracks.extend(tracks(70, vec![half(60, 14, 25)]));
    check_shaped(
        &cut,
        &plain,
        &[10, 22],
        [4, 14],
        Some(ReviewRowResult::Pass),
    );

    let mut inner = showing(31, 1, 0, 10);
    inner.track_matte = Some(shaped_by(201));
    let shape = half(32, 10, 75);
    let mut nested = plain.clone();
    nested
        .composites
        .push(shot(2, "Opening", 10, vec![inner, shape]));
    nested.tracks[1].clips[0].content = ClipContent::Composite(CompositeId(2));
    check_shaped(
        &nested,
        &plain,
        &[10, 31, 22],
        [4, 14],
        Some(ReviewRowResult::Pass),
    );
}

pub(super) fn show_left_half(cut: &mut Document) {
    in_shot(cut, 0, 1).track_matte = Some(shaped_by(150));
    add(cut, 150, half(25, 10, 25));
}

#[test]
fn a_matte_on_an_image_card_in_a_shot_is_checked() {
    check_image_card(true);
}

#[test]
fn a_matte_on_a_title_in_a_shot_shapes_both_uses() {
    let plain = lower_third();
    let mut cut = plain.clone();
    show_left_half(&mut cut);
    check_shaped(
        &cut,
        &plain,
        &[10, 22],
        [4, 14],
        Some(ReviewRowResult::Failed),
    );
}

#[test]
fn a_main_title_that_leaks_early_can_show_the_other_half() {
    // The matte shows the right half before the cue, the left during it.
    // On its own the matte has exactly the colour of the background.
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    let mut shape = half(23, 12, 25);
    shape.timeline_start = TimeCode(2);
    let mut layers = tracks(1, vec![solid_clip(1, 14, PLATE), name, half(24, 2, 75)]);
    layers[2].clips.push(shape);
    let cut = document_with(layers, vec![], 14);
    let mut early = cut.clone();
    let title = &mut early.tracks[1].clips[0];
    title.timeline_start = TimeCode(1);
    title.source_range.end = TimeCode(11);
    check_shaped(&cut, &early, &[22], [1, 2], None);
}

/// The shot keeps playing on both sides of the cue. Its matte changes
/// sides before the first letter, just as in the main-timeline case.
#[test]
fn a_title_in_a_longer_shot_cannot_leak_early_on_the_other_side() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(101));
    let mut shape = half(23, 12, 25);
    shape.timeline_start = TimeCode(2);
    let mut inner = shot(1, "Opening", 14, vec![name, half(24, 2, 75)]);
    inner.tracks[1].clips.push(shape);
    let mut cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), showing(10, 1, 0, 14)]),
        vec![],
        14,
    );
    cut.composites = vec![inner];
    let mut early = cut.clone();
    let title = in_shot(&mut early, 0, 0);
    title.timeline_start = TimeCode(1);
    title.source_range.end = TimeCode(11);
    check_shaped(&cut, &early, &[10, 22], [1, 2], None);
}

#[test]
fn a_main_title_cannot_show_through_a_one_frame_gap_in_the_matte() {
    let mut name = name_title(22, "Jane Doe");
    name.track_matte = Some(shaped_by(3));
    let mut layers = tracks(1, vec![solid_clip(1, 10, PLATE), name, half(23, 5, 25)]);
    let mut end = half(24, 4, 25);
    end.timeline_start = TimeCode(6);
    layers[2].clips.push(end);
    let cut = document_with(layers, vec![], 10);
    let right = check(&cut, &cut);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    assert_eq!(right.overlays[0].unmeasurable_frames, 1);

    let mut leak = cut.clone();
    leak.tracks[2].clips[0].source_range.end = TimeCode(6);
    let wrong = check(&cut, &leak);
    assert_eq!(
        wrong.row_result,
        ReviewRowResult::Unknown,
        "{:?}",
        wrong.ranges
    );
    assert!(wrong.findings.iter().any(|it| it.frame_index == Some(5)));
}

#[test]
fn a_gap_in_the_shape_of_a_title_in_a_shot_stays_unchecked() {
    // The track it takes its shape from is empty for part of the time, and
    // then for all of it.
    holds(&Case {
        name: "matte that ends early",
        make: |it| {
            in_shot(it, 0, 1).track_matte = Some(shaped_by(150));
            add(it, 150, below(25, 5, 20));
        },
        unchecked: &[&[10, 22], &[11, 22]],
        checked: &[11, 26],
        wrong: 26,
    });
    holds(&Case {
        name: "empty matte",
        make: |it| {
            in_shot(it, 0, 1).track_matte = Some(shaped_by(150));
            let mut off = below(25, 10, 20);
            off.enabled = false;
            add(it, 150, off);
        },
        unchecked: &[&[10, 22], &[11, 22]],
        checked: &[10, 26],
        wrong: 26,
    });
}

#[test]
fn a_shot_or_a_title_used_as_a_matte_is_unchecked() {
    holds(&Case {
        name: "shot as a matte",
        make: |it| {
            let mut footage = solid_clip(60, 40, BAR);
            footage.track_matte = Some(shaped_by(2));
            it.tracks.extend(tracks(70, vec![footage]));
        },
        unchecked: &[&[10, 22], &[10, 26]],
        checked: &[11, 22],
        wrong: 22,
    });
    // It shapes one clip for three frames and another for the first two of
    // them. The rest of the time the title is drawn as itself.
    holds(&Case {
        name: "title as a matte in a shot",
        make: |it| {
            for (track, id, length) in [(150, 27, 3), (151, 28, 2)] {
                let mut footage = solid_clip(id, length, PLATE);
                footage.track_matte = Some(shaped_by(101));
                add(it, track, footage);
            }
        },
        unchecked: &[&[10, 22], &[11, 22]],
        checked: &[11, 26],
        wrong: 26,
    });
}

/// The first name under a layer with a matte that hides nothing of it, which
/// is checked like any other, and one that hides all of it.
#[test]
fn a_layer_with_a_matte_above_a_title_can_cover_it() {
    // The names stand at the bottom and the top. A strip between them is all
    // the first matte leaves of the cover.
    let covered = |reach: i64| {
        let mut document = two_names();
        for (track, id) in [(150, 23), (151, 24)] {
            let mut cover = solid_clip(id, 10, BAR);
            cover.track_matte = Some(shaped_by(160));
            add(&mut document, track, cover);
        }
        let mut shape = below(25, 10, 45);
        let crop = ParamValue::Integer(reach);
        (shape.effects[0].parameters).insert("bottom_percent".into(), crop);
        add(&mut document, 160, shape);
        document.validate().expect("a valid fixture");
        document
    };
    let open = covered(45);
    let report = check(&open, &open);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    assert_eq!(report.checked_overlays, 4);
    for name in [22, 26] {
        let mut wrong = open.clone();
        misspell(&mut wrong, name);
        let report = check(&open, &wrong);
        for range in &report.ranges {
            let right = range.clips.last() != Some(&ClipId(name));
            let expected = [ReviewRowResult::Failed, ReviewRowResult::Pass][usize::from(right)];
            assert_eq!(range.result, expected, "{range:?}");
        }
    }

    // Two layers share the matte, and either one alone hides the name.
    let hidden = covered(0);
    let report = check(&hidden, &hidden);
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    let by: Vec<_> = (report.findings.iter())
        .filter_map(|finding| match &finding.detail {
            OverlayFindingKind::HiddenUnderLayer { by, .. } => Some((finding.element, by.clone())),
            _ => None,
        })
        .collect();
    let name = Some(ClipId(22));
    assert_eq!(by, [(name, path(&[10, 24])), (name, path(&[11, 24]))]);
    assert_eq!(report.ranges[0].reason, "it is hidden under a solid colour");
    let second = |range: &&ReviewedRange| range.clips.last() == Some(&ClipId(26));
    for range in report.ranges.iter().filter(second) {
        assert_eq!(range.result, ReviewRowResult::Pass, "{range:?}");
    }
}

/// On the main timeline, a matted layer covers what is in a shot below it.
#[test]
fn a_layer_with_a_matte_over_a_shot_can_cover_its_title() {
    let mut document = two_names();
    let mut cover = solid_clip(60, 40, BAR);
    cover.track_matte = Some(shaped_by(71));
    let shape = below(61, 14, 45);
    document.tracks.extend(tracks(70, vec![cover, shape]));
    let report = check(&document, &document);
    let seen: Vec<_> = report.ranges.iter().map(seen).collect();
    // The matte ends with the first use of the shot.
    let (right, wrong) = (ReviewRowResult::Pass, ReviewRowResult::Failed);
    assert_eq!(report.row_result, wrong, "{report:#?}");
    for (clips, result) in [
        ([10, 22], wrong),
        ([10, 26], right),
        ([11, 22], right),
        ([11, 26], right),
    ] {
        assert!(
            (seen.iter()).any(|it| it.0 == path(&clips) && it.1 == result),
            "{clips:?}: {seen:#?}"
        );
    }
    assert!((report.findings.iter()).any(|finding| {
        matches!(&finding.detail, OverlayFindingKind::HiddenUnderLayer { by, .. }
            if *by == path(&[60]))
    }));
}

/// A matte does not make an adjustment layer or a blend fair to check through.
#[test]
fn a_matted_adjustment_or_blend_above_a_title_is_named() {
    for (blend, reason) in [
        (false, "it is under an adjustment layer"),
        (true, "it is under a blend mode"),
    ] {
        let mut document = lower_third();
        let mut above = solid_clip(23, 10, BAR);
        above.track_matte = Some(shaped_by(151));
        if blend {
            above.blend_mode = BlendMode::Add;
        } else {
            above.content = ClipContent::Adjustment;
            let lift = effect(8, "brightness", &[("percent", 10)]);
            above.effects.push(lift);
        }
        add(&mut document, 150, above);
        add(&mut document, 151, below(25, 10, 20));
        let report = check(&document, &document);
        assert_eq!(report.row_result, ReviewRowResult::Unknown, "{report:#?}");
        assert_eq!(report.ranges[0].clips, path(&[10, 22]));
        assert_eq!(report.ranges[0].reason, reason);
    }
}

/// Taking out a layer takes what shapes it along, and leaves the others as
/// they were: the picture is that of the version without the layer.
#[test]
fn taking_out_a_layer_leaves_the_mattes_of_the_others() {
    let mut document = two_names();
    // One is on the left of the frame and one on the right, in a strip above
    // the first name.
    for (track, id, side) in [(150, 23, "right_percent"), (151, 24, "left_percent")] {
        let mut above = solid_clip(id, 10, BAR);
        let crop = effect(id, "crop", &[(side, 45)]);
        above.effects.push(crop);
        above.track_matte = Some(shaped_by(160));
        add(&mut document, track, above);
    }
    let mut shape = below(25, 10, 30);
    let crop = &mut shape.effects[0].parameters;
    crop.insert("bottom_percent".into(), ParamValue::Integer(45));
    add(&mut document, 160, shape);
    document.validate().expect("a valid fixture");
    let at = TimeCode(5);
    let stage = |document: &Document| {
        let mut renderer = FrameRenderer::new(fallback_gpu().context());
        renderer.set_inputs(Some(admit_inputs(document, BTreeMap::new())));
        let scale = RenderScale::FullResolution;
        let staged = renderer
            .stage_delivery_layers(document, at, RESOLUTION, scale, DecodeStrategy::Seek)
            .unwrap();
        (renderer, staged)
    };
    let picture = |document: &Document| {
        let (mut renderer, staged) = stage(document);
        renderer
            .render_staged_delivery(FrameTarget::sdr(document, at, RESOLUTION), &staged, None)
            .unwrap()
            .rgba64le
    };
    let without = |clips: &[u64]| {
        let mut document = document.clone();
        let tracks = &mut document.composites[0].tracks;
        for clip in tracks.iter_mut().flat_map(|track| &mut track.clips) {
            clip.enabled = !clips.contains(&clip.id.0);
        }
        picture(&document)
    };
    let whole = picture(&document);
    let (mut renderer, mut staged) = stage(&document);
    let target = FrameTarget::sdr(&document, at, RESOLUTION);
    let name = path(&[10, 22]);
    assert_eq!(
        staged.layers_over(&name),
        [[10, 24], [10, 23], [10, 26]].map(|it| path(&it)),
        "what only shapes a layer is not over anything"
    );
    for clip in [23, 24, 22] {
        let taken = renderer
            .render_without_shot_layer(target, &mut staged, &path(&[10, clip]))
            .unwrap();
        assert!(taken.rgba64le == without(&[clip]), "without {clip}");
        assert!(taken.rgba64le != whole, "{clip} draws something");
    }
    // With neither of the two there is no trace of the solid that shapes them,
    // and one of them alone keeps its shape.
    let upper = path(&[10, 24]);
    for (keep, gone) in [
        (None, vec![26, 23, 24, 25]),
        (Some(&upper[..]), vec![26, 23]),
    ] {
        let [with, bare] = renderer
            .render_uncovered(target, &mut staged, &name, keep)
            .unwrap();
        assert!(with.rgba64le == without(&gone), "with the name: {gone:?}");
        let gone = [gone, vec![22]].concat();
        assert!(bare.rgba64le == without(&gone), "without it: {gone:?}");
    }
    let after = renderer
        .render_staged_delivery(target, &staged, None)
        .unwrap();
    assert!(after.rgba64le == whole, "every layer is put back");
}

#[test]
fn a_matte_cannot_lend_contrast_from_letters_it_hides() {
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    let mut patch = solid_clip(2, 2, SolidColor { r, g, b });
    patch
        .effects
        .push(effect(3, "crop", &[("right_percent", 45)]));
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    // When the matte starts early, it hides the patch. Removing the
    // standalone matte to inject the title must not count as visible ink.
    for (start, nested) in [(2, false), (0, false), (2, true), (0, true)] {
        name.track_matte = Some(shaped_by(if nested { 103 } else { 4 }));
        let mut matte = half(24, 12 - start, 25);
        matte.timeline_start = TimeCode(start);
        let layers = vec![solid_clip(1, 14, PLATE), patch.clone(), name.clone(), matte];
        let cut = if nested {
            let mut cut = document_with(tracks(1, vec![showing(11, 1, 0, 14)]), Vec::new(), 14);
            cut.composites = vec![shot(1, "Names", 14, layers)];
            cut
        } else {
            document_with(tracks(1, layers), Vec::new(), 14)
        };
        cut.validate().unwrap();
        let report = check(&cut, &cut);
        assert_eq!(
            report.row_result,
            ReviewRowResult::Unknown,
            "matte starts at {start}, nested={nested}: {:?}",
            report.ranges
        );
        assert_eq!(report.boundary_unmeasured_frames, 1);
        assert_eq!(report.findings[0].frame_index, Some(1));
    }
}

/// A dark matte covers a white plate only before the cue. It must not
/// give white letters contrast when the probe consumes the matte.
fn white_on_white(mut name: Clip, sources: Vec<Clip>) {
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    name.timeline_start = TimeCode(2);
    let mut layers = vec![
        solid_clip(1, 14, PLATE),
        solid_clip(2, 2, SolidColor { r, g, b }),
    ];
    layers.extend(sources);
    layers.push(name);
    let cut = document_with(tracks(1, layers), vec![], 14);
    cut.validate().unwrap();
    let report = check(&cut, &cut);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Unknown,
        "{:?}",
        report.ranges
    );
    assert_eq!(report.findings[0].frame_index, Some(1));
}

#[test]
fn an_inverted_matte_empty_during_the_cue_cannot_lend_contrast() {
    let mut name = name_title(22, "Jane Doe");
    name.track_matte = Some(TrackMatte {
        invert: true,
        ..shaped_by(3)
    });
    white_on_white(name, vec![solid_clip(3, 2, PLATE)]);
}

#[test]
fn the_last_track_in_a_chain_cannot_lend_contrast() {
    let mut name = name_title(22, "Jane Doe");
    name.track_matte = Some(shaped_by(4));
    let mut shape = solid_clip(4, 10, PLATE);
    shape.timeline_start = TimeCode(2);
    shape.track_matte = Some(shaped_by(3));
    white_on_white(name, vec![solid_clip(3, 12, PLATE), shape]);
}

#[test]
fn timing_uses_an_open_frame_of_a_matte_wipe() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    let mut shape = solid_clip(23, 10, PLATE);
    shape.timeline_start = TimeCode(2);
    let mut mask = coverage::animated_mask("width_percent", [(0, 1), (1, 200), (9, 1)]);
    mask.parameters.insert(
        "center_x_percent".into(),
        kinewright_core::ParamValue::Integer(0),
    );
    shape.effects.push(mask);
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name, shape]),
        vec![],
        14,
    );
    check_early_name(&cut);
}

#[test]
fn timing_uses_an_open_frame_after_a_gap_in_the_matte() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    let mut shape = solid_clip(23, 9, PLATE);
    shape.timeline_start = TimeCode(3);
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name, shape]),
        vec![],
        14,
    );
    check_early_name(&cut);
}

fn check_early_name(cut: &Document) {
    cut.validate().unwrap();
    let mut early = cut.clone();
    let mut extra = name_title(24, "Jane Doe");
    extra.timeline_start = TimeCode(1);
    extra.source_range.end = TimeCode(1);
    early.tracks[1].clips.insert(0, extra);
    let report = check(cut, cut);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        report.ranges
    );
    let bad = check(cut, &early);
    assert_eq!(
        seen(&bad.ranges[0]),
        (path(&[22]), ReviewRowResult::Failed, [1, 2])
    );
}

#[test]
fn a_luma_matte_matching_the_ink_cannot_disguise_an_early_title() {
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(TrackMatte {
        channel: MatteChannel::Luma,
        ..shaped_by(3)
    });
    // This pale matte is a solid on its own before the cue. The
    // translucent strokes still contrast with it and with the dark plate.
    let shape = solid_clip(23, 12, SolidColor { r, g, b });
    let layers = tracks(1, vec![solid_clip(1, 14, PLATE), name, shape]);
    let cut = document_with(layers, vec![], 14);
    let mut early = cut.clone();
    let title = &mut early.tracks[1].clips[0];
    title.timeline_start = TimeCode(1);
    title.source_range.end = TimeCode(11);
    check_shaped(&cut, &early, &[22], [1, 2], None);
}

#[test]
fn a_timing_probe_moves_the_matte_with_its_title() {
    use crate::timeline::TimelineVisualLayer;
    let mut name = name_title(22, "Jane Doe");
    name.track_matte = Some(shaped_by(3));
    let mut shape = solid_clip(23, 10, PLATE);
    let mut slide = slide_x(2, [(0, -20), (5, 10)]);
    shape.effects.push(slide.clone());
    slide.id = kinewright_core::EffectId(3);
    name.effects.push(slide);
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 10, PLATE), name, shape]),
        vec![],
        10,
    );
    cut.validate().unwrap();
    let at = |cut: &Document, frame| {
        let layer =
            crate::render::boundary_layer(cut, &[ClipId(22)], (TimeCode(5), TimeCode(frame)))
                .unwrap()
                .unwrap();
        let TimelineVisualLayer::Matted(matted) = layer else {
            panic!("missing track matte")
        };
        let position =
            |layer: &TimelineVisualLayer| layer.effects()[0].parameters["x_percent"].clone();
        (
            position(&matted.layer),
            position(matted.matte.source.as_deref().unwrap()),
        )
    };
    let (name, shape) = at(&cut, 0);
    assert_ne!(name, at(&cut, 5).0);
    assert_eq!(name, shape);

    // A different clip on that track has its own transform. Do not
    // borrow it to move the matte that shows the letters.
    let mut switched = cut.clone();
    switched.tracks[2].clips[0].timeline_start = TimeCode(1);
    switched.tracks[2].clips[0].source_range.end = TimeCode(9);
    let mut other = solid_clip(24, 1, PLATE);
    other
        .effects
        .push(effect(4, "transform", &[("x_percent", -45)]));
    switched.tracks[2].clips.insert(0, other);
    switched.validate().unwrap();
    assert_eq!(at(&switched, 0).1, at(&switched, 5).1);
}

fn slide_x<const N: usize>(id: u64, keys: [(i64, i64); N]) -> kinewright_core::Effect {
    animated_effect(id, "transform", "x_percent", keys)
}

fn animated_effect<const N: usize>(
    id: u64,
    name: &str,
    parameter: &str,
    keys: [(i64, i64); N],
) -> kinewright_core::Effect {
    let mut slide = effect(id, name, &[]);
    slide.keyframes.insert(
        parameter.into(),
        AutomationCurve {
            motion: None,
            keyframes: keys
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
        },
    );
    slide
}

fn gap_on_slide(letters: bool) -> Document {
    use kinewright_core::{Lettering, TextMove, TextOffsets, TextOrder, TextUnit};
    let mut name = name_title(22, "HI");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    let slide = if letters {
        let ClipContent::Title(title) = &mut name.content else {
            unreachable!()
        };
        // The scrim keeps the resting box while the two letters fade in.
        title.background_scrim = true;
        title.lettering = Some(Box::new(Lettering {
            entrance: Some(TextMove {
                unit: TextUnit::Letter,
                order: TextOrder::Forwards,
                delay_hundredths: 0,
                length_frames: 12,
                offsets: TextOffsets {
                    opacity_percent: 90,
                    ..TextOffsets::REST
                },
                easing: KeyframeInterpolation::Linear,
            }),
            ..Lettering::default()
        }));
        slide_x(1, [(0, 30), (1, -30), (5, 30)])
    } else {
        slide_x(1, [(0, 0), (1, -20), (5, 20), (9, 0)])
    };
    name.effects.push(slide);
    let mut shape = solid_clip(23, 9, PLATE);
    shape.timeline_start = TimeCode(3);
    if letters {
        // Only the first open frame shows the letters at full matte strength.
        // They are still moving there, on the other side of the picture.
        shape.effects.push(animated_effect(
            3,
            "opacity",
            "percent",
            [(0, 100), (1, 75)],
        ));
    }
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name, shape]),
        vec![],
        14,
    );
    cut.validate().unwrap();
    cut
}

#[test]
fn a_moving_title_has_a_position_before_its_matte_opens() {
    let cut = gap_on_slide(false);
    let report = check(&cut, &cut);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Pass,
        "{:?} {:?}",
        report.findings,
        report.ranges
    );
}

fn with_early_letters(cut: &Document) -> Document {
    let mut wrong = cut.clone();
    let mut extra = name_title(24, "HI");
    extra.timeline_start = TimeCode(1);
    extra.source_range.end = TimeCode(1);
    extra
        .effects
        .push(effect(2, "transform", &[("x_percent", 30)]));
    wrong.tracks[1].clips.insert(0, extra);
    wrong
}

#[test]
fn moving_letters_cannot_arrive_before_their_matte_opens() {
    let cut = gap_on_slide(true);
    let clean = check(&cut, &cut);

    let wrong = with_early_letters(&cut);
    let report = check(&cut, &wrong);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Failed,
        "{:?} {:?}, clean {:?}",
        report.findings,
        report.ranges,
        clean.row_result
    );
    assert_eq!(
        clean.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        clean.findings
    );
    assert_eq!(seen(&report.ranges[0]).2, [1, 2]);
}

#[test]
fn a_moving_title_and_its_matte_cannot_linger_after_the_cue() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    // The last fully opaque frame is on the left. The final frame
    // moves right, beyond the matte's reach at the earlier position.
    name.effects.push(slide_x(1, [(0, -32), (8, -32), (9, 32)]));
    name.effects.push(animated_effect(
        3,
        "opacity",
        "percent",
        [(0, 100), (8, 100), (9, 75)],
    ));
    let mut shape = solid_clip(23, 14, PLATE);
    shape
        .effects
        .push(slide_x(2, [(2, -32), (10, -32), (11, 32)]));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name, shape]),
        vec![],
        14,
    );
    let mut late = cut.clone();
    late.tracks[1].clips[0].source_range.end = TimeCode(11);
    let clean = check(&cut, &cut);
    assert_eq!(
        clean.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        clean.findings
    );
    // One before the cue, then the last clear and final positions after it.
    assert_eq!(clean.overlays[0].boundary_checked_frames, 3);
    let wrong = check(&cut, &late);
    assert_eq!(
        seen(&wrong.ranges[0]),
        (path(&[22]), ReviewRowResult::Failed, [12, 13])
    );
}

#[test]
fn a_probe_restores_the_standalone_matte_for_the_next_check() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.track_matte = Some(shaped_by(3));
    let cut = document_with(
        tracks(
            1,
            vec![solid_clip(1, 14, PLATE), name, solid_clip(23, 12, BAR)],
        ),
        vec![],
        14,
    );
    let mut renderer = FrameRenderer::new(fallback_gpu().context());
    renderer.set_inputs(Some(admit_inputs(&cut, BTreeMap::new())));
    let scale = RenderScale::FullResolution;
    let at = TimeCode(1);
    let target = || FrameTarget::sdr(&cut, at, RESOLUTION);
    let mut staged = renderer
        .stage_delivery_layers(&cut, at, RESOLUTION, scale, DecodeStrategy::Seek)
        .unwrap();
    let before = renderer
        .render_staged_delivery(target(), &staged, None)
        .unwrap();
    let injected = renderer
        .stage_single_clip_for_boundary(
            &cut,
            ClipId(22),
            TimeCode(2),
            TimeCode(2),
            RESOLUTION,
            scale,
            DecodeStrategy::Seek,
        )
        .unwrap()
        .unwrap();
    let (_, backdrop) = renderer
        .render_staged_delivery_with_injected(target(), &mut staged, &injected)
        .unwrap();
    let after = renderer
        .render_staged_delivery(target(), &staged, None)
        .unwrap();
    // Report the first differing byte instead of dumping two entire frames.
    let first_change = |pixels: &[u8]| {
        assert_eq!(before.rgba64le.len(), pixels.len());
        before.rgba64le.iter().zip(pixels).position(|(a, b)| a != b)
    };
    assert!(first_change(&backdrop.unwrap().rgba64le).is_some());
    assert_eq!(first_change(&after.rgba64le), None);
}

#[test]
fn an_empty_matte_does_not_turn_a_letter_move_into_a_stop() {
    let mut cut = gap_on_slide(true);
    let ClipContent::Title(title) = &mut cut.tracks[1].clips[0].content else {
        unreachable!()
    };
    title.background_scrim = false;
    title
        .lettering
        .as_mut()
        .unwrap()
        .entrance
        .as_mut()
        .unwrap()
        .offsets = kinewright_core::TextOffsets {
        x_hundredths: 25,
        ..kinewright_core::TextOffsets::REST
    };
    cut.tracks[2].clips[0].effects.clear();
    let clean = check(&cut, &cut);
    assert_eq!(
        clean.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        clean.findings
    );
    assert_eq!(clean.overlays[0].unmeasurable_frames, 1);

    let early = with_early_letters(&cut);
    let leaked = check(&cut, &early);
    assert_eq!(
        seen(&leaked.ranges[0]),
        (path(&[22]), ReviewRowResult::Failed, [1, 2])
    );
}

#[test]
fn a_gap_in_the_matte_cannot_excuse_displaced_letters_before_or_after_the_cue() {
    let (mut cut, mut leaked) = super::super::letter_moves::edge_cuts(false, 600);
    // Both titles run from frame 5 to 17. The matte hides the first and
    // last frames, where the letters are well clear of their settled box.
    leaked.tracks[1].clips.pop();
    leaked.tracks[2].clips.remove(0);
    let ClipContent::Title(late) = &mut leaked.tracks[2].clips[1].content else {
        unreachable!()
    };
    let exit = late.lettering.as_mut().unwrap();
    exit.hidden_before = TimeCode(11);
    exit.hidden_after = TimeCode(0);
    for doc in [&mut cut, &mut leaked] {
        for track in &mut doc.tracks[1..] {
            let cue = track
                .clips
                .iter_mut()
                .find(|clip| clip.timeline_start == TimeCode(5))
                .unwrap();
            cue.track_matte = Some(shaped_by(4));
        }
        let mut shape = solid_clip(8, 10, PLATE);
        shape.timeline_start = TimeCode(6);
        doc.tracks.extend(tracks(4, vec![shape]));
        doc.validate().unwrap();
    }
    let clean = check(&cut, &cut);
    assert_eq!(
        clean.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        clean.findings
    );
    let wrong = check(&cut, &leaked);
    assert_eq!(
        wrong.ranges.iter().map(seen).collect::<Vec<_>>(),
        [
            (path(&[2]), ReviewRowResult::Unknown, [4, 5]),
            (path(&[3]), ReviewRowResult::Unknown, [17, 18]),
        ],
        "{:?}",
        wrong.findings
    );
    for range in wrong.ranges {
        assert_eq!(range.reason, super::super::super::UNCERTAIN_TIMING);
    }
}
