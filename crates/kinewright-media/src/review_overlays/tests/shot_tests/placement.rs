//! Where the renderer really draws a graphic, against where the review looks.
use super::*;
use crate::compositor::DeliveryFrame;

/// The pixels a graphic changes on one frame, if any.
fn drawn(
    renderer: &mut FrameRenderer,
    document: &Document,
    at: TimeCode,
    path: &[ClipId],
) -> Option<TitlePixelBounds> {
    let raster = document.resolution;
    let mut staged = renderer
        .stage_delivery_layers(
            document,
            at,
            raster,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .unwrap();
    let target = FrameTarget::sdr(document, at, raster);
    let with = renderer
        .render_staged_delivery(target, &staged, None)
        .unwrap();
    let without = renderer
        .render_without_shot_layer(target, &mut staged, path)
        .unwrap();
    changed(&with, &without, raster)
}

/// The pixels that differ between two frames, if any do.
fn changed(
    with: &DeliveryFrame,
    without: &DeliveryFrame,
    raster: (u32, u32),
) -> Option<TitlePixelBounds> {
    let pixels = |frame: &[u8]| frame.as_chunks::<8>().0.to_vec();
    let mut found: Option<TitlePixelBounds> = None;
    let across = raster.0 as usize;
    for (index, (with, without)) in (pixels(&with.rgba64le).iter())
        .zip(&pixels(&without.rgba64le))
        .enumerate()
    {
        if with[..6] == without[..6] {
            continue;
        }
        let [x, y] = [index % across, index / across].map(|it| i32::try_from(it).unwrap());
        let all = found.get_or_insert(TitlePixelBounds {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        });
        all.left = all.left.min(x);
        all.right = all.right.max(x + 1);
        all.bottom = y + 1;
    }
    found
}

fn renderer(document: &Document) -> FrameRenderer {
    let mut renderer = FrameRenderer::new(fallback_gpu().context());
    renderer.set_inputs(Some(admit_inputs(document, BTreeMap::new())));
    renderer
}

/// A title on a solid box that fills its whole rectangle, in a shot of its own
/// size, on a light plate.
fn boxed(project: (u32, u32), inside: (u32, u32)) -> Document {
    let light = SolidColor {
        r: 230,
        g: 230,
        b: 230,
    };
    let mut document = document_with_raster(
        project,
        tracks(1, vec![solid_clip(1, 4, light), showing(10, 1, 0, 4)]),
        Vec::new(),
        4,
    );
    let title = Title {
        text: "Jane".into(),
        background_scrim: true,
        ..Title::default()
    };
    let mut small = shot(1, "Card", 4, vec![title_clip(22, 0, 4, title)]);
    small.resolution = inside;
    document.composites = vec![small];
    document.validate().expect("a valid fixture");
    document
}

/// Filtering spreads the edge of a small picture over many pixels of a large
/// one, so the rectangle grows with the ratio, on each axis by its own.
#[test]
fn a_graphic_in_a_shot_of_another_size_stays_inside_its_bounds() {
    let same = RESOLUTION;
    let cases = [
        ("ten times", (1920, 1080), (192, 108), 100),
        ("fractional", (1000, 563), (147, 131), 100),
        ("wide", (960, 270), (100, 260), 100),
        ("tall", (480, 1000), (470, 101), 100),
        ("enlarged by the clip", same, same, 400),
        ("smaller", same, (1920, 1080), 100),
        ("a little smaller", same, (613, 377), 100),
    ];
    for (name, project, inside, percent) in cases {
        let mut document = boxed(project, inside);
        if percent != 100 {
            let larger = effect(5, "transform", &[("scale_percent", percent)]);
            document.tracks[1].clips[0].effects.push(larger);
        }
        let at = TimeCode(1);
        let drawn = drawn(&mut renderer(&document), &document, at, &path(&[10, 22])).unwrap();
        let runs =
            shot_picture_runs(&document, Some(project), |_| Ok::<_, MediaError>(())).unwrap();
        let bounds = runs[0].placed[0].bounds.unwrap();
        println!("REVIEW_SHOTS bounds {name}: drawn {drawn:?} in {bounds:?}");
        assert!(bounds.contains(drawn), "{name}: {drawn:?} in {bounds:?}");
        // Half a source pixel is seen only when it is a full step of colour.
        let ratio = |to: u32, from: u32| to.div_ceil(from).max(1) * u32::try_from(percent).unwrap();
        let spare = |to, from| i32::try_from(ratio(to, from) / 100).unwrap() + 2;
        let (across, down) = (spare(project.0, inside.0), spare(project.1, inside.1));
        assert!(
            drawn.left - bounds.left <= across
                && bounds.right - drawn.right <= across
                && drawn.top - bounds.top <= down
                && bounds.bottom - drawn.bottom <= down,
            "{name}: {bounds:?} is much larger than {drawn:?}"
        );
    }
}

/// A shot of another shape is stretched with its blur, further across than its
/// height says.
#[test]
fn a_blurred_shot_of_another_shape_stays_inside_its_bounds() {
    for (name, inside) in [("portrait", (100, 260)), ("wide", (900, 100))] {
        let mut document = boxed((960, 270), inside);
        let effects = &mut document.tracks[1].clips[0].effects;
        effects.push(effect(
            5,
            "gaussian_blur",
            &[("radius_basis_points", 1_000), ("edge_token", 1)],
        ));
        effects.push(effect(6, "transform", &[("scale_percent", 40)]));
        let graphic = path(&[10, 22]);
        let drawn = drawn(&mut renderer(&document), &document, TimeCode(1), &graphic).unwrap();
        let runs =
            shot_picture_runs(&document, Some((960, 270)), |_| Ok::<_, MediaError>(())).unwrap();
        let bounds = runs[0].placed[0].bounds.unwrap();
        assert!(bounds.contains(drawn), "{name}: {drawn:?} in {bounds:?}");
    }
}

/// An adjustment above the shot that blurs or lights what is below it changes
/// the graphic, so the review cannot say where it is or how it looks.
#[test]
fn a_blur_above_a_shot_is_named() {
    let bounds = |effects: Vec<Effect>| {
        let mut document = boxed(RESOLUTION, RESOLUTION);
        let mut above = solid_clip(40, 4, SolidColor { r: 0, g: 0, b: 0 });
        above.content = kinewright_core::ClipContent::Adjustment;
        above.effects = effects;
        let mut track = document.tracks[1].clone();
        track.id = kinewright_core::TrackId(90);
        track.clips = vec![above];
        document.tracks.push(track);
        document.validate().expect("a valid fixture");
        let runs =
            shot_picture_runs(&document, Some(RESOLUTION), |_| Ok::<_, MediaError>(())).unwrap();
        runs[0].placed[0].bounds
    };
    let unknown = Err(kinewright_core::output_review::OverlayUnknown::UpperLayerGeometry);
    let blur = || effect(5, "gaussian_blur", &[("radius_basis_points", 800)]);
    let hidden = effect(6, "opacity", &[("percent", 0)]);
    assert!(bounds(vec![]).is_ok());
    assert_eq!(bounds(vec![blur()]), unknown);
    assert_eq!(bounds(vec![effect(5, "glow", &[])]), unknown);
    assert!(bounds(vec![blur(), hidden]).is_ok());
    // There is a picture everywhere below, so nothing shows a shadow.
    assert!(bounds(vec![effect(5, "drop_shadow", &[])]).is_ok());
}

/// The first two frames show the left part and the others the right. They
/// share the middle tenth of the picture, where the title has only spaces.
fn moving_crop() -> Effect {
    let mut crop = effect(51, "crop", &[]);
    for (side, values) in [("right_percent", [45, 0]), ("left_percent", [0, 45])] {
        let keyframes = [(0, values[0]), (2, values[1])].map(|(at, value)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Hold,
            tangent_in: 0,
            tangent_out: 0,
        });
        let curve = AutomationCurve {
            motion: None,
            keyframes: keyframes.to_vec(),
        };
        crop.keyframes.insert(side.into(), curve);
    }
    crop
}

/// A graphic that fades in while its crop moves is looked for, just before
/// its time, where its first frame has it.
#[test]
fn a_fade_with_a_moving_crop_is_checked_before_and_after_its_time() {
    type Treatment = (&'static str, fn(&mut Document));
    let treatments: [Treatment; 2] = [
        ("on the graphic", |it| {
            let title = in_shot(it, 0, 1);
            title.effects.push(moving_crop());
            let ClipContent::Title(text) = &mut title.content else {
                unreachable!()
            };
            text.fade_in_frames = TimeCode(3);
        }),
        ("on the clip showing the shot", |it| {
            for track in &mut it.tracks[1..] {
                track.clips[0].effects.push(moving_crop());
                track.clips[0].transition_in = Some(Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(3),
                });
            }
        }),
    ];
    for (name, treat) in treatments {
        let mut document = lower_third();
        let ClipContent::Title(title) = &mut in_shot(&mut document, 0, 1).content else {
            unreachable!()
        };
        title.text = format!("JANE DOE{}DIRECTOR", " ".repeat(16)).into_boxed_str();
        let plain = document.clone();
        treat(&mut document);
        document.validate().expect("a valid fixture");
        let report = check(&document, &document);
        assert_eq!(
            report.row_result,
            ReviewRowResult::Pass,
            "{name}: {report:#?}"
        );
        for use_of_it in &report.overlays {
            assert_eq!(use_of_it.boundary_unmeasured_frames, 0, "{name}");
            assert!(use_of_it.boundary_checked_frames >= 2, "{name}");
        }
        // An export that shows it from the frame before is still caught.
        let mut early = document.clone();
        if name == "on the graphic" {
            in_shot(&mut early, 0, 1).content = in_shot(&mut plain.clone(), 0, 1).content.clone();
        } else {
            for track in &mut early.tracks[1..] {
                track.clips[0].transition_in = None;
            }
        }
        let report = check(&document, &early);
        assert_eq!(report.row_result, ReviewRowResult::Failed, "{name}");
        assert!(
            (report.findings.iter()).any(|it| matches!(
                it.detail,
                OverlayFindingKind::UnexpectedOverlayOutsideCue { .. }
                    | OverlayFindingKind::OutsideCueReferenceMismatch { .. }
            )),
            "{name}: {report:#?}"
        );
    }
}

/// A shot that is clear but fades from a colour is drawn whole while it does.
fn clear_and_fading(from: &str) -> Document {
    let mut document = lower_third();
    document.tracks.truncate(2);
    let shown = &mut document.tracks[1].clips[0];
    shown.effects.push(effect(9, "opacity", &[("percent", 0)]));
    shown.transition_in = Some(Transition {
        name: from.into(),
        duration: TimeCode(9),
    });
    document.validate().expect("a valid fixture");
    document
}

#[test]
fn a_clear_shot_is_seen_while_it_fades_from_a_colour() {
    for from in ["fade_from_white", "fade_from_black"] {
        let document = clear_and_fading(from);
        let mut renderer = renderer(&document);
        let runs = shot_picture_runs(&document, Some(document.resolution), |_| {
            Ok::<_, MediaError>(())
        })
        .unwrap();
        let title = (runs.iter())
            .find(|run| run.clip_path == path(&[10, 22]))
            .unwrap();
        for frame in 4..14 {
            let at = TimeCode(frame);
            let seen = drawn(&mut renderer, &document, at, &title.clip_path);
            // The first frame is all colour, and from the last of the fade on
            // the shot is clear.
            assert_eq!(seen.is_some(), (5..12).contains(&frame), "{from} {frame}");
            let bounds = (title.placed.iter())
                .find(|run| run.project.contains(&at))
                .map(|run| run.bounds.expect("a known place"));
            if let Some(seen) = seen {
                let bounds = bounds.unwrap_or_else(|| panic!("{from}: not placed on {frame}"));
                assert!(bounds.contains(seen), "{from} {frame}");
            }
            assert_eq!(bounds.is_some(), (4..12).contains(&frame), "{from} {frame}");
        }
        let report = check(&document, &document);
        assert_eq!(
            report.row_result,
            ReviewRowResult::Pass,
            "{from}: {report:#?}"
        );
        let mut missing = document.clone();
        in_shot(&mut missing, 0, 1).enabled = false;
        let report = check(&document, &missing);
        assert_eq!(report.row_result, ReviewRowResult::Failed, "{from}");
    }
}

/// White words alone, on a light plate, in a shot that fades from a colour and
/// is `percent` opaque after that.
fn words_that_fade(from: &str, percent: i64) -> Document {
    let mut document = clear_and_fading(from);
    let light = SolidColor {
        r: 150,
        g: 150,
        b: 150,
    };
    document.tracks[0].clips[0].content = ClipContent::Solid(light);
    document.tracks[1].clips[0].effects = vec![effect(9, "opacity", &[("percent", percent)])];
    document.composites[0].tracks.remove(0);
    document.validate().expect("a valid fixture");
    document
}

/// The colour a shot fades from is no part of the graphic. Looked for with
/// that colour around it, a graphic left on screen is lost in it.
#[test]
fn words_left_on_screen_after_a_fade_from_a_colour_are_caught() {
    for from in ["fade_from_white", "fade_from_black"] {
        // A clear shot is gone with its fade.
        for (percent, end) in [(50, 14), (0, 12)] {
            let name = format!("{from} at {percent}%");
            let document = words_that_fade(from, percent);
            let report = check(&document, &document);
            assert_eq!(
                report.row_result,
                ReviewRowResult::Pass,
                "{name}: {report:#?}"
            );
            assert_eq!(report.overlays[0].boundary_checked_frames, 2, "{name}");
            for frame in [3, end] {
                let mut left = document.clone();
                let mut early_or_late = showing(12, 1, frame, 1);
                let faint = effect(9, "opacity", &[("percent", 25)]);
                early_or_late.effects.push(faint);
                left.tracks.extend(tracks(70, vec![early_or_late]));
                let report = check(&document, &left);
                assert_eq!(
                    report.row_result,
                    ReviewRowResult::Failed,
                    "{name} on {frame}: {report:#?}"
                );
            }
        }
    }
}

#[test]
fn a_graphic_put_back_beside_its_time_brings_no_fade_colour() {
    let raster = RESOLUTION;
    let plain = {
        let mut document = words_that_fade("fade_from_white", 50);
        document.tracks[1].clips[0].transition_in = None;
        document
    };
    let through = path(&[10, 22]);
    let words = drawn(&mut renderer(&plain), &plain, TimeCode(8), &through).unwrap();
    for from in ["fade_from_white", "fade_from_black"] {
        let document = words_that_fade(from, 0);
        let mut renderer = renderer(&document);
        let at = TimeCode(12);
        let mut staged = renderer
            .stage_delivery_layers(
                &document,
                at,
                raster,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .unwrap();
        let target = FrameTarget::sdr(&document, at, raster);
        let without = renderer
            .render_staged_delivery(target, &staged, None)
            .unwrap();
        let injected = renderer
            .stage_shot_layer_for_boundary(
                &document,
                &through,
                (TimeCode(11), TimeCode(11)),
                raster,
            )
            .unwrap()
            .unwrap();
        let (with, _) = renderer
            .render_staged_delivery_with_injected(target, &mut staged, &injected)
            .unwrap();
        assert_eq!(changed(&with, &without, raster), Some(words), "{from}");
    }
}

/// A clear layer over the graphic is in the way for as long as it fades.
#[test]
fn a_clear_layer_over_a_graphic_counts_while_it_fades_from_a_colour() {
    let mut document = lower_third();
    let mut over = solid_clip(23, 10, BAR);
    over.blend_mode = BlendMode::Multiply;
    over.effects.push(effect(8, "opacity", &[("percent", 0)]));
    over.transition_in = Some(Transition {
        name: "fade_from_white".into(),
        duration: TimeCode(5),
    });
    document.composites[0]
        .tracks
        .extend(tracks(150, vec![over]));
    document.validate().expect("a valid fixture");
    let runs = shot_picture_runs(&document, Some(RESOLUTION), |_| Ok::<_, MediaError>(())).unwrap();
    let title = (runs.iter())
        .find(|run| run.clip_path == path(&[10, 22]))
        .unwrap();
    let reasons: Vec<_> = (title.placed.iter())
        .map(|run| (run.project.start.0..run.project.end.0, run.bounds.err()))
        .collect();
    assert_eq!(
        reasons,
        [(4..8, Some(OverlayUnknown::BlendMode)), (8..14, None)]
    );
}

#[test]
fn a_lower_third_of_another_size_than_the_cut_passes() {
    for size in [(1920, 1080), (120, 68)] {
        let mut document = lower_third();
        document.composites[0].resolution = size;
        let report = check(&document, &document);
        assert_eq!(
            report.row_result,
            ReviewRowResult::Pass,
            "{size:?}: {report:#?}"
        );
        assert_eq!(report.unmeasurable_frames, 0, "{size:?}");
    }
}

/// The first frame of the fade is as black as the plate, so the graphic is
/// looked for as a later frame shows it.
#[test]
fn a_shot_that_fades_from_the_colour_behind_it_is_checked() {
    let mut document = lower_third();
    document.tracks[0].clips[0].content = ClipContent::Solid(SolidColor { r: 0, g: 0, b: 0 });
    for track in &mut document.tracks[1..] {
        track.clips[0].transition_in = Some(Transition {
            name: "fade_from_black".into(),
            duration: TimeCode(4),
        });
    }
    let report = check(&document, &document);
    assert_eq!(report.row_result, ReviewRowResult::Pass, "{report:#?}");
}
