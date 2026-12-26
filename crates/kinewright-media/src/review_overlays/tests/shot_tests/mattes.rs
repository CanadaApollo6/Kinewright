//! Track mattes and graphics inside shots: a graphic a matte touches is left
//! unchecked and says so, and every other one is checked as before.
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

#[test]
fn a_matte_on_the_clip_that_shows_a_shot_leaves_its_graphics_unchecked() {
    holds(&Case {
        name: "matte on the shot's clip",
        make: |it| {
            it.tracks[1].clips[0].track_matte = Some(shaped_by(70));
            // It is a picture of its own once the clip it shapes has ended.
            it.tracks.extend(tracks(70, vec![below(60, 14, 20)]));
        },
        unchecked: &[&[10, 22], &[10, 26]],
        checked: &[11, 22],
        wrong: 22,
    });
    holds(&Case {
        name: "matte on a shot inside a shot",
        make: |it| {
            let mut inner = showing(31, 1, 0, 10);
            inner.track_matte = Some(shaped_by(201));
            let shape = below(32, 10, 20);
            it.composites
                .push(shot(2, "Opening", 10, vec![inner, shape]));
            it.tracks[1].clips[0].content = ClipContent::Composite(CompositeId(2));
        },
        unchecked: &[&[10, 31, 22], &[10, 31, 26]],
        checked: &[11, 26],
        wrong: 26,
    });
}

#[test]
fn a_matte_on_a_title_in_a_shot_leaves_that_title_unchecked() {
    holds(&Case {
        name: "matte on the title",
        make: |it| {
            in_shot(it, 0, 1).track_matte = Some(shaped_by(150));
            add(it, 150, below(25, 10, 20));
        },
        unchecked: &[&[10, 22], &[11, 22]],
        checked: &[10, 26],
        wrong: 26,
    });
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
