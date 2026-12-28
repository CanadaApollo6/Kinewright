//! Graphics inside composite shots, checked in a real export: a right one
//! passes, each way of getting one wrong is caught and named, and what cannot
//! be checked says why and never passes.
use kinewright_core::{CompositeId, CompositeShot, Transition};

use super::*;
use crate::{
    mo2_fixtures::effect,
    render::FrameTarget,
    review_shots::{ShotPicture, shot_picture_runs},
};

mod cost;
mod coverage;
mod hdr;
mod mattes;
mod placement;
mod stops;

const PLATE: SolidColor = SolidColor {
    r: 30,
    g: 45,
    b: 70,
};
const BAR: SolidColor = SolidColor {
    r: 200,
    g: 60,
    b: 40,
};

fn tracks(first: u64, clips: Vec<Clip>) -> Vec<Track> {
    (first..)
        .zip(clips)
        .map(|(id, clip)| Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![clip],
        })
        .collect()
}

fn shot(id: u64, name: &str, duration: i64, clips: Vec<Clip>) -> CompositeShot {
    CompositeShot {
        id: CompositeId(id),
        name: name.into(),
        template_fields: kinewright_core::TemplateFields::All,
        tracks: tracks(100 * id, clips),
        markers: Vec::new(),
        audio_mix: kinewright_core::AudioMix::default(),
        fps: Rational::new(24, 1).unwrap(),
        resolution: RESOLUTION,
        duration: TimeCode(duration),
    }
}

/// A clip that shows a whole shot from frame `at` of its timeline.
fn showing(id: u64, composite: u64, at: i64, duration: i64) -> Clip {
    Clip {
        timeline_start: TimeCode(at),
        content: ClipContent::Composite(CompositeId(composite)),
        ..solid_clip(id, duration, PLATE)
    }
}

fn name_title(id: u64, text: &str) -> Clip {
    title_clip(
        id,
        0,
        10,
        Title {
            text: text.into(),
            position: TitlePosition::LowerThird,
            background_scrim: false,
            ..Title::default()
        },
    )
}

/// A plate of 40 frames with one lower third, used at frame 4 and at frame 24:
/// a coloured bar (21) under the name (22), in a shot of ten frames.
fn lower_third() -> Document {
    let mut bar = solid_clip(21, 10, BAR);
    bar.effects.push(effect(1, "crop", &[("top_percent", 45)]));
    let mut document = document_with(
        tracks(
            1,
            vec![
                solid_clip(1, 40, PLATE),
                showing(10, 1, 4, 10),
                showing(11, 1, 24, 10),
            ],
        ),
        Vec::new(),
        40,
    );
    document.composites = vec![shot(
        1,
        "Lower third",
        10,
        vec![bar, name_title(22, "Jane Doe")],
    )];
    document.validate().expect("a valid fixture");
    document
}

fn in_shot(document: &mut Document, composite: usize, track: usize) -> &mut Clip {
    &mut document.composites[composite].tracks[track].clips[0]
}

/// The expectations of a document, graphics inside shots included, as the
/// host derives them.
fn expected(document: &Document, pins: &BTreeMap<AssetId, ([u8; 32], u64)>) -> ReviewExpectations {
    let mut expectations = derive_overlay_expectations_for_test(document, pins);
    let raster = expectations.raster;
    let runs = shot_picture_runs(document, Some(raster), |_| Ok::<_, MediaError>(())).unwrap();
    let mut titles: Vec<_> = expectations.overlays.titles.known().cloned().collect();
    let mut cards: Vec<_> = expectations.overlays.cards.known().cloned().collect();
    for run in runs {
        if run.placed.is_empty() {
            continue;
        }
        let at = |frame| ExactMicros::frames(frame, document.fps).unwrap();
        let clip = shots::clip_on_path(document, &run.clip_path).unwrap();
        let (kind, text, pixels) = match (&clip.content, &run.picture) {
            (ClipContent::Title(title), _) => (
                OverlayKind::Title,
                OverlayText::Expected(title.text.to_string()),
                OverlayPixels::RenderedText,
            ),
            (_, ShotPicture::Media { asset, .. }) => (
                OverlayKind::Card,
                OverlayText::Unknown(OverlayUnknown::OpaqueCard),
                OverlayPixels::PinnedImage {
                    sha256: pins[asset].0,
                    byte_length: pins[asset].1,
                },
            ),
            other => panic!("not a graphic: {other:?}"),
        };
        let (element, through) = run.clip_path.split_last().unwrap();
        let known = if kind == OverlayKind::Card {
            &mut cards
        } else {
            &mut titles
        };
        let visible = (run.placed.iter()).map(|placed| OverlayBoundsRun {
            output: at(placed.project.start)..at(placed.project.end),
            bounds: placed.bounds,
        });
        // A graphic is one entry for each place, however many runs it has.
        if let Some(earlier) = (known.iter_mut()).find(|it| it.clip_path() == run.clip_path) {
            earlier.cue.end = at(run.project.end);
            earlier.visible.extend(visible);
            continue;
        }
        known.push(ReviewOverlay {
            element: *element,
            through: through.to_vec(),
            kind,
            cue: at(run.project.start)..at(run.project.end),
            visible: visible.collect(),
            text,
            pixels,
            sourced: false,
        });
    }
    let inventory = |mut known: Vec<ReviewOverlay>| {
        if known.is_empty() {
            ReviewInventory::NoneProven(AbsenceProof::NoDocumentElementsOnOutput)
        } else {
            let first = known.remove(0);
            ReviewInventory::Present { first, rest: known }
        }
    };
    expectations.overlays.titles = inventory(titles);
    expectations.overlays.cards = inventory(cards);
    expectations
}

pub(super) fn place_lower_title_in_shot(document: &mut Document) {
    let length = document.duration.0;
    let lower = document.tracks.last_mut().unwrap();
    let mut plate = solid_clip(11, length, PLATE);
    plate.enabled = false;
    let mut inner = shot(1, "Lower third", length, vec![plate]);
    let mut track = lower.clone();
    track.id = TrackId(101);
    inner.tracks.push(track);
    lower.clips = vec![showing(10, 1, 0, length)];
    document.composites = vec![inner];
}

/// Export `encoded` and check it against what `reviewed` should look like.
pub(super) fn check(reviewed: &Document, encoded: &Document) -> OverlayVerificationReport {
    encoded.validate().expect("a valid export");
    let dir = TempDirectory::new("review-shots");
    let (file, timing) = encode_doc(encoded, BTreeMap::new(), &dir.path("cut.mp4"));
    verify_review_overlays(
        file,
        &timing,
        &expected(reviewed, &BTreeMap::new()),
        &admit_inputs(reviewed, BTreeMap::new()),
        fallback_gpu().context(),
        &OverlayVerificationConfig::default(),
        &ExportCancellation::default(),
    )
    .expect("the check runs")
}

fn path(clips: &[u64]) -> Vec<ClipId> {
    clips.iter().copied().map(ClipId).collect()
}

/// The frame a range starts or ends on.
fn frame(micros: u64) -> u64 {
    (micros * 24 + 500_000) / 1_000_000
}

fn seen(range: &ReviewedRange) -> (Vec<ClipId>, ReviewRowResult, [u64; 2]) {
    (
        range.clips.clone(),
        range.result,
        [frame(range.start_micros), frame(range.end_micros)],
    )
}

#[test]
fn a_right_lower_third_passes_at_each_place_it_is_used() {
    let document = lower_third();
    let report = check(&document, &document);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    assert_eq!(report.checked_overlays, 2);
    assert_eq!(
        report.ranges.iter().map(seen).collect::<Vec<_>>(),
        [
            (path(&[10, 22]), ReviewRowResult::Pass, [4, 14]),
            (path(&[11, 22]), ReviewRowResult::Pass, [24, 34]),
        ]
    );
    assert_eq!(report.ranges[0].what, "Title “Jane Doe” in “Lower third”");
    for use_of_it in &report.overlays {
        assert_eq!(use_of_it.boundary_checked_frames, 2, "{use_of_it:?}");
        assert_eq!(use_of_it.checked_frames, 10);
    }
}

/// A name that arrives letter by letter inside a shot is found on its way.
#[test]
fn a_moving_name_in_a_shot_is_looked_for_where_it_is() {
    let swing = |x_hundredths| {
        let mut document = document_with(
            tracks(1, vec![solid_clip(1, 40, PLATE), showing(10, 1, 4, 30)]),
            Vec::new(),
            40,
        );
        let mut name = name_title(22, "Jane Doe");
        name.source_range.end = TimeCode(30);
        let ClipContent::Title(title) = &mut name.content else {
            unreachable!()
        };
        title.lettering = Some(Box::new(kinewright_core::Lettering {
            entrance: Some(kinewright_core::TextMove {
                unit: kinewright_core::TextUnit::Letter,
                order: kinewright_core::TextOrder::Forwards,
                delay_hundredths: 100,
                length_frames: 12,
                offsets: kinewright_core::TextOffsets {
                    x_hundredths,
                    opacity_percent: 0,
                    ..kinewright_core::TextOffsets::REST
                },
                easing: KeyframeInterpolation::Linear,
            }),
            ..kinewright_core::Lettering::default()
        }));
        document.composites = vec![shot(1, "Lower third", 30, vec![name])];
        document.validate().expect("a valid fixture");
        document
    };
    let reviewed = swing(200);
    let report = check(&reviewed, &reviewed);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    // Before the cue review checks both the faint moving name and its settled
    // position. At the end the letters are already at rest.
    assert_eq!(report.overlays[0].boundary_checked_frames, 3);
    let report = check(&reviewed, &swing(-200));
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
}

/// Each defect is made in the export only: the reviewed version is right.
#[test]
fn every_defect_in_the_export_is_caught_and_names_the_layer() {
    type Defect = (&'static str, fn(&mut Document), [u64; 2]);
    let defects: [Defect; 6] = [
        ("missing", |it| in_shot(it, 0, 1).enabled = false, [4, 14]),
        (
            "wrong text",
            |it| {
                let ClipContent::Title(title) = &mut in_shot(it, 0, 1).content else {
                    unreachable!()
                };
                title.text = "Jane Dee".into();
            },
            [4, 14],
        ),
        (
            "moved",
            |it| {
                let lift = effect(9, "transform", &[("y_percent", -20)]);
                in_shot(it, 0, 1).effects.push(lift);
            },
            [4, 14],
        ),
        (
            "cut off early",
            |it| in_shot(it, 0, 1).source_range.end = TimeCode(7),
            [11, 14],
        ),
        (
            "late",
            |it| {
                in_shot(it, 0, 1).timeline_start = TimeCode(2);
                in_shot(it, 0, 1).source_range.end = TimeCode(8);
            },
            [4, 6],
        ),
        (
            "hidden under another layer",
            |it| {
                let cover = solid_clip(23, 10, PLATE);
                it.composites[0].tracks.extend(tracks(150, vec![cover]));
            },
            [4, 14],
        ),
    ];
    let reviewed = lower_third();
    for (name, make, frames) in defects {
        let mut encoded = reviewed.clone();
        make(&mut encoded);
        // The shot keeps its length whatever happens inside it.
        encoded.composites[0].duration = TimeCode(10);
        let report = check(&reviewed, &encoded);
        let ranges: Vec<_> = report.ranges.iter().map(seen).collect();
        println!("REVIEW_SHOTS defect={name}: {:?}", report.ranges);
        assert_eq!(report.row_result, ReviewRowResult::Failed, "{name}");
        assert_eq!(
            ranges[0],
            (path(&[10, 22]), ReviewRowResult::Failed, frames),
            "{name}"
        );
        assert_eq!(ranges[1].0, path(&[11, 22]), "{name}");
        assert_eq!(ranges[1].1, ReviewRowResult::Failed, "{name}");
        assert!(report.ranges[0].what.contains("Jane Doe"), "{name}");
    }
}

/// Only the use that is wrong is reported wrong.
#[test]
fn a_shot_that_is_wrong_in_one_place_is_right_in_the_other() {
    let reviewed = lower_third();
    let mut encoded = reviewed.clone();
    encoded.tracks[2].clips[0]
        .effects
        .push(effect(9, "transform", &[("x_percent", 12)]));
    let report = check(&reviewed, &encoded);
    let ranges: Vec<_> = report.ranges.iter().map(seen).collect();
    assert_eq!(report.row_result, ReviewRowResult::Failed);
    assert_eq!(
        ranges,
        [
            (path(&[10, 22]), ReviewRowResult::Pass, [4, 14]),
            (path(&[11, 22]), ReviewRowResult::Failed, [24, 34]),
        ]
    );
}

/// The lower third inside another shot, with a treatment on every level: keys,
/// a turn, a crop, opacity, a fade, another raster and another transition.
fn nested() -> Document {
    let mut document = lower_third();
    let mut slide = effect(2, "transform", &[("scale_percent", 90)]);
    slide.keyframes.insert(
        "x_percent".into(),
        AutomationCurve {
            motion: None,
            keyframes: [(0, -6), (5, 4)]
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
    let title = in_shot(&mut document, 0, 1);
    title.effects.push(slide);
    let ClipContent::Title(text) = &mut title.content else {
        unreachable!()
    };
    text.fade_in_frames = TimeCode(3);
    document.composites[0].resolution = (960, 540);

    let mut inner = showing(31, 1, 1, 10);
    inner
        .effects
        .push(effect(3, "transform", &[("rotation_centidegrees", 400)]));
    inner.effects.push(effect(4, "opacity", &[("percent", 90)]));
    document
        .composites
        .push(shot(2, "Opening", 11, vec![inner]));
    document.tracks.truncate(1);
    let mut outer = showing(40, 2, 6, 11);
    outer.effects.push(effect(
        5,
        "crop",
        &[("left_percent", 4), ("right_percent", 6)],
    ));
    outer.effects.push(effect(
        6,
        "transform",
        &[("scale_percent", 80), ("y_percent", -5)],
    ));
    outer.transition_in = Some(Transition {
        name: "crossfade".into(),
        duration: TimeCode(4),
    });
    document.tracks.extend(tracks(50, vec![outer]));
    document.validate().expect("a valid nested fixture");
    document
}

#[test]
fn a_treated_graphic_in_a_shot_inside_a_shot_is_followed() {
    let document = nested();
    let report = check(&document, &document);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    let range = &report.ranges[0];
    assert_eq!(range.clips, path(&[40, 31, 22]));
    assert_eq!(range.what, "Title “Jane Doe” in “Lower third” in “Opening”");
    let mut turned = document.clone();
    turned.composites[1].tracks[0].clips[0].effects.remove(0);
    let report = check(&document, &turned);
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
}

/// The rectangle followed out of the shots holds every pixel the graphic
/// changes, and is not much larger.
#[test]
fn the_followed_bounds_hold_the_pixels_the_renderer_draws() {
    for (name, document) in [("lower third", lower_third()), ("nested", nested())] {
        let expectations = expected(&document, &BTreeMap::new());
        let mut renderer = FrameRenderer::new(fallback_gpu().context());
        renderer.set_inputs(Some(admit_inputs(&document, BTreeMap::new())));
        for overlay in expectations.overlays.titles.known() {
            for run in &overlay.visible {
                let frames = output_span_to_frames(&run.output, document.fps, 40).unwrap();
                let at = TimeCode(i64::try_from(frames.start).unwrap());
                let mut staged = renderer
                    .stage_delivery_layers(
                        &document,
                        at,
                        RESOLUTION,
                        RenderScale::FullResolution,
                        DecodeStrategy::Seek,
                    )
                    .unwrap();
                let target = FrameTarget::sdr(&document, at, RESOLUTION);
                let with = renderer
                    .render_staged_delivery(target, &staged, None)
                    .unwrap();
                let without = renderer
                    .render_without_shot_layer(target, &mut staged, &overlay.clip_path())
                    .unwrap();
                let bounds = run.bounds.expect("known bounds");
                let changed = |x: i32, y: i32| {
                    let at = usize::try_from((y * 480 + x) * 8).unwrap();
                    with.rgba64le[at..at + 6] != without.rgba64le[at..at + 6]
                };
                let mut drawn: Option<TitlePixelBounds> = None;
                for y in 0..270 {
                    for x in 0..480 {
                        if changed(x, y) {
                            let all = drawn.get_or_insert(TitlePixelBounds {
                                left: x,
                                top: y,
                                right: x + 1,
                                bottom: y + 1,
                            });
                            all.left = all.left.min(x);
                            all.right = all.right.max(x + 1);
                            all.bottom = y + 1;
                        }
                    }
                }
                let drawn = drawn.unwrap_or_else(|| panic!("{name} at {at:?} draws"));
                assert!(
                    bounds.contains(drawn),
                    "{name} at {at:?}: {drawn:?} outside {bounds:?}"
                );
                assert!(
                    bounds.right - bounds.left < 2 * (drawn.right - drawn.left)
                        && bounds.bottom - bounds.top < 4 * (drawn.bottom - drawn.top),
                    "{name} at {at:?}: {bounds:?} is far larger than {drawn:?}"
                );
            }
        }
    }
}

/// The reviewed version itself hides the name: the export is faithful and the
/// review still says what is wrong, and which layer to move.
#[test]
fn a_name_hidden_in_the_version_itself_fails_and_names_the_cover() {
    for outside in [false, true] {
        let mut document = lower_third();
        let mut cover = solid_clip(60, if outside { 40 } else { 10 }, BAR);
        cover
            .effects
            .push(effect(7, "crop", &[("top_percent", 45)]));
        if outside {
            document.tracks.extend(tracks(70, vec![cover]));
        } else {
            document.composites[0]
                .tracks
                .extend(tracks(150, vec![cover]));
        }
        let report = check(&document, &document);
        assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
        let by = if outside {
            path(&[60])
        } else {
            path(&[10, 60])
        };
        assert!(report.findings.iter().any(|finding| {
            finding.element == Some(ClipId(22))
                && matches!(&finding.detail, OverlayFindingKind::HiddenUnderLayer { by: named, .. }
                    if *named == by)
        }));
        assert_eq!(report.ranges[0].reason, "it is hidden under a solid colour");
        assert_eq!(report.ranges[0].clips, path(&[10, 22]));
    }
}

/// What cannot be checked fairly is named and blocks, and the other graphics
/// are still checked.
#[test]
fn what_cannot_be_checked_is_named_and_never_passes() {
    type Treatment = (&'static str, fn(&mut Document), &'static str);
    let treatments: [Treatment; 6] = [
        (
            "blend on the graphic",
            |it| in_shot(it, 0, 1).blend_mode = BlendMode::Screen,
            "it is under a blend mode",
        ),
        (
            "blend on the shot",
            |it| it.tracks[1].clips[0].blend_mode = BlendMode::Multiply,
            "it is under a blend mode",
        ),
        (
            "blend above it in the shot",
            |it| {
                let mut light = solid_clip(23, 10, BAR);
                light.blend_mode = BlendMode::Add;
                it.composites[0].tracks.extend(tracks(150, vec![light]));
            },
            "it is under a blend mode",
        ),
        (
            "adjustment layer",
            |it| {
                let mut grade = solid_clip(23, 10, BAR);
                grade.content = ClipContent::Adjustment;
                grade
                    .effects
                    .push(effect(8, "brightness", &[("percent", 10)]));
                it.composites[0].tracks.extend(tracks(150, vec![grade]));
            },
            "it is under an adjustment layer",
        ),
        (
            "reframe on the shot",
            |it| {
                it.tracks[1].clips[0].effects.push(effect(
                    8,
                    "reframe",
                    &[("target_aspect_basis_points", 10000)],
                ));
            },
            "it is under a mask, key or reframe",
        ),
        (
            "push above the shot",
            |it| {
                let mut push = solid_clip(61, 40, BAR);
                push.effects.push(effect(8, "opacity", &[("percent", 0)]));
                push.transition_in = Some(Transition {
                    name: "push_left".into(),
                    duration: TimeCode(40),
                });
                it.tracks.extend(tracks(70, vec![push]));
            },
            "a layer above moves or reshapes it",
        ),
    ];
    for (name, make, reason) in treatments {
        let mut document = lower_third();
        make(&mut document);
        let report = check(&document, &document);
        println!("REVIEW_SHOTS unknown={name}: {:?}", report.ranges);
        assert_eq!(report.row_result, ReviewRowResult::Unknown, "{name}");
        let first = &report.ranges[0];
        assert_eq!(first.clips, path(&[10, 22]), "{name}");
        assert_eq!(first.result, ReviewRowResult::Unknown, "{name}");
        assert_eq!(first.reason, reason, "{name}");
        if name.ends_with("on the shot") {
            assert_eq!(report.ranges[1].result, ReviewRowResult::Pass, "{name}");
        }
    }
}

/// A colour grade over the whole cut is as fair to a graphic in a shot as it
/// is to a title on the main timeline.
#[test]
fn a_grade_over_the_whole_cut_does_not_stop_the_check() {
    let mut document = lower_third();
    let mut grade = solid_clip(61, 40, BAR);
    grade.content = ClipContent::Adjustment;
    grade
        .effects
        .push(effect(8, "brightness", &[("percent", 8)]));
    document.tracks.extend(tracks(70, vec![grade]));
    let report = check(&document, &document);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
    let mut encoded = document.clone();
    in_shot(&mut encoded, 0, 1).enabled = false;
    assert_eq!(
        check(&document, &encoded).row_result,
        ReviewRowResult::Failed
    );
}

/// An image card in a shot is compared with the pinned picture.
#[test]
fn an_image_card_in_a_shot_is_checked() {
    check_image_card(false);
}

fn check_image_card(with_matte: bool) {
    let dir = TempDirectory::new("review-shots-card");
    let picture = |name: &str, light: u8| {
        let pixels: Vec<u8> = (0..160 * 90)
            .flat_map(|at| {
                let on = (at / 20 + at / 160 / 10) % 2 == 0;
                [if on { light } else { 40 }, 90, 120, 255]
            })
            .collect();
        write_png_rgba(&dir.path(name), 160, 90, &pixels);
        certify_image_asset(&dir.path(name), AssetId(7))
    };
    let (asset, source, sha256, length) = picture("card.png", 230);
    let mut document = lower_third();
    document.media_pool.push(asset);
    let card = in_shot(&mut document, 0, 1);
    card.content = ClipContent::Freeze(kinewright_core::FreezeFrame {
        source_frame: TimeCode::ZERO,
    });
    card.asset = AssetId(7);
    card.effects
        .push(effect(9, "transform", &[("scale_percent", 50)]));
    let plain = document.clone();
    if with_matte {
        mattes::show_left_half(&mut document);
    }
    document.validate().expect("a valid card fixture");
    let expectations = expected(&document, &BTreeMap::from([(AssetId(7), (sha256, length))]));
    let run = |name: &str, encoded: &Document, encoded_source: &CertifiedSource| {
        let sources = |it: &CertifiedSource| BTreeMap::from([(AssetId(7), it.clone())]);
        let (file, timing) = encode_doc(encoded, sources(encoded_source), &dir.path(name));
        verify_review_overlays(
            file,
            &timing,
            &expectations,
            &admit_inputs(&document, sources(&source)),
            fallback_gpu().context(),
            &OverlayVerificationConfig::default(),
            &ExportCancellation::default(),
        )
        .expect("the check runs")
    };
    let right = run("right.mp4", &document, &source);
    assert_eq!(right.row_result, ReviewRowResult::Pass, "{right:#?}");
    assert_eq!(right.ranges[0].clips, path(&[10, 22]));
    if with_matte {
        let wrong = run("unshaped.mp4", &plain, &source);
        assert_eq!(wrong.row_result, ReviewRowResult::Failed, "{wrong:#?}");
        assert_eq!(wrong.ranges[0].clips, path(&[10, 22]));
        return;
    }
    let (other, other_source, ..) = picture("other.png", 60);
    let mut swapped = document.clone();
    swapped.media_pool[0] = other;
    let wrong = run("wrong.mp4", &swapped, &other_source);
    assert_eq!(wrong.row_result, ReviewRowResult::Failed, "{wrong:#?}");
}

/// A record made before bounds were followed names no path and stays unknown,
/// and nothing is decoded for it.
#[test]
fn a_record_from_before_the_check_stays_unknown() {
    let document = lower_third();
    let mut expectations = expected(&document, &BTreeMap::new());
    let ReviewInventory::Present { first, rest } = &mut expectations.overlays.titles else {
        panic!("the fixture has titles");
    };
    for overlay in std::iter::once(first).chain(rest) {
        overlay.through.clear();
        for run in &mut overlay.visible {
            run.bounds = Err(OverlayUnknown::InsideShot);
        }
    }
    let stored = serde_json::to_string(&expectations).unwrap();
    assert!(!stored.contains("through"), "an old record has no path");
    let expectations: ReviewExpectations = serde_json::from_str(&stored).unwrap();
    let dir = TempDirectory::new("review-shots-old");
    let (file, timing) = encode_doc(&document, BTreeMap::new(), &dir.path("cut.mp4"));
    let report = verify_review_overlays(
        file,
        &timing,
        &expectations,
        &admit_inputs(&document, BTreeMap::new()),
        fallback_gpu().context(),
        &OverlayVerificationConfig::default(),
        &ExportCancellation::default(),
    )
    .unwrap();
    assert_eq!(report.row_result, ReviewRowResult::Unknown);
    assert_eq!(report.checked_frames, 0);
    assert_eq!(report.ranges[0].reason, "it is inside a composite shot");
}
