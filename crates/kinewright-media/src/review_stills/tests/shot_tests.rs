//! A graphic inside a composite shot on the stills a reviewer looks at.
use kinewright_core::{
    CompositeId, Title, TitlePixelBounds, TitlePosition, output_review::OverlayUnknown,
};

use super::*;
use crate::review_shots::shot_picture_runs;

fn track(id: u64, clip: Clip) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: false,
        clips: vec![clip],
    }
}

/// A name from frame 2 to frame 8, in a shot shown at 60 percent.
fn document() -> Document {
    let clip = |id, content, at, length| {
        Clip::showing(
            ClipId(id),
            content,
            TimeCode::ZERO..TimeCode(length),
            TimeCode(at),
        )
    };
    let plate = SolidColor {
        r: 20,
        g: 35,
        b: 60,
    };
    let title = Title {
        text: "Jane Doe".into(),
        position: TitlePosition::LowerThird,
        ..Title::default()
    };
    let mut document = Document {
        resolution: (320, 180),
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(10),
        tracks: vec![
            track(1, clip(1, ClipContent::Solid(plate), 0, 10)),
            track(2, clip(2, ClipContent::Title(title), 2, 6)),
        ],
        ..Document::default()
    };
    kinewright_core::apply_batch(
        &mut document,
        &[kinewright_core::Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Lower third".into(),
            clips: vec![ClipId(2)],
        }],
    )
    .unwrap();
    let shown = &mut document.tracks[1].clips[0];
    shown.id = ClipId(9);
    shown.effects.push(crate::mo2_fixtures::effect(
        1,
        "transform",
        &[("scale_percent", 60)],
    ));
    document.validate().expect("a valid fixture");
    document
}

#[test]
fn a_graphic_in_a_shot_is_drawn_where_the_export_has_it() {
    let document = document();
    let runs = shot_picture_runs(&document, Some((320, 180)), |_| Ok::<_, MediaError>(()));
    let run = runs.unwrap().into_iter().next().expect("the title's run");
    let bounds = run.placed[0].bounds.expect("known bounds");
    let stills = stills(&document, Ok(bounds));
    let still = |kind| stills.iter().find(|still| still.kind == kind).unwrap();
    let reference = still(ReviewStillKind::OverlayReference);
    assert!(reference.omitted_overlays.is_empty(), "{reference:?}");
    let drawn = lit(&reference.rgba8);
    let exported = lit(&still(ReviewStillKind::DecodedOutput).rgba8);
    assert!(bounds.contains(drawn), "{drawn:?} is outside {bounds:?}");
    for (drawn, exported) in [
        (drawn.left, exported.left),
        (drawn.top, exported.top),
        (drawn.right, exported.right),
        (drawn.bottom, exported.bottom),
    ] {
        assert!((drawn - exported).abs() <= 3, "{drawn} and {exported}");
    }
}

/// A name that a track matte touches is not drawn as if it were whole, whether
/// the matte is on the clip that shows its shot or on the name.
#[test]
fn a_graphic_with_a_track_matte_is_left_off_and_says_why() {
    for on_the_name in [false, true] {
        let mut document = document();
        let mut shape = document.tracks[0].clips[0].clone();
        shape.id = ClipId(30);
        shape.source_range.end = TimeCode(6);
        let shape = track(30, shape);
        let shown = &mut document.tracks[1].clips[0];
        let matte = Some(kinewright_core::TrackMatte {
            track: TrackId(30),
            channel: kinewright_core::MatteChannel::Alpha,
            invert: false,
        });
        if on_the_name {
            document.composites[0].tracks[0].clips[0].track_matte = matte;
            document.composites[0].tracks.push(shape);
        } else {
            shown.track_matte = matte;
            document.tracks.push(shape);
        }
        document.validate().expect("a valid fixture");
        // Bounds from a review that did not know about the matte.
        let whole = TitlePixelBounds {
            left: 0,
            top: 0,
            right: 320,
            bottom: 180,
        };
        for bounds in [Ok(whole), Err(OverlayUnknown::TrackMatte)] {
            let stills = stills(&document, bounds);
            let omitted: Vec<_> = (stills.iter())
                .flat_map(|still| &still.omitted_overlays)
                .map(|it| (it.element, it.reason.as_str()))
                .collect();
            assert_eq!(omitted, [(ClipId(2), TRACK_MATTE_REASON)]);
        }
    }
}

/// A name with a shadow and a glow is checked as far as they reach, and is not
/// drawn on the reference as if it had none, wherever on its way they are.
#[test]
fn a_graphic_with_a_halo_is_checked_whole_and_left_off_the_reference() {
    let place = |document: &Document| {
        let runs = shot_picture_runs(document, Some((320, 180)), |_| Ok::<_, MediaError>(()));
        let run = runs.unwrap().into_iter().next().expect("the title's run");
        run.placed[0].bounds.expect("known bounds")
    };
    let plain = place(&document());
    for on_the_name in [false, true] {
        let mut document = document();
        let clip = if on_the_name {
            &mut document.composites[0].tracks[0].clips[0]
        } else {
            &mut document.tracks[1].clips[0]
        };
        clip.effects.push(crate::mo2_fixtures::effect(
            7,
            "drop_shadow",
            &[
                ("distance_basis_points", 1_000),
                ("shadow_red", 255),
                ("shadow_green", 255),
                ("shadow_blue", 255),
                ("opacity_percent", 100),
            ],
        ));
        clip.effects
            .push(crate::mo2_fixtures::effect(8, "glow", &[]));
        document.validate().expect("a valid fixture");
        let bounds = place(&document);
        assert!(bounds.contains(plain) && bounds != plain, "{bounds:?}");
        let stills = stills(&document, Ok(bounds));
        let still = |kind| stills.iter().find(|still| still.kind == kind).unwrap();
        let exported = lit(&still(ReviewStillKind::DecodedOutput).rgba8);
        assert!(bounds.contains(exported), "{exported:?} outside {bounds:?}");
        assert!(exported.bottom > plain.bottom + 3, "the shadow shows");
        let omitted = &still(ReviewStillKind::OverlayReference).omitted_overlays;
        let omitted: Vec<_> = (omitted.iter())
            .map(|it| (it.element, it.reason.as_str()))
            .collect();
        assert_eq!(omitted, [(ClipId(2), PICTURE_EFFECT_REASON)]);
    }
}

/// The export and the reference still of a sample with the name on it.
fn stills(
    document: &Document,
    bounds: Result<TitlePixelBounds, OverlayUnknown>,
) -> Vec<DecodedReviewStill> {
    let dir = TempDirectory::new("review-stills-shots");
    let out = dir.path("stills.mp4");
    let timing = export_simple_doc(document, &out);
    let at = |frame| ExactMicros::frames(TimeCode(frame), document.fps).unwrap();
    let mut expectations = sample_expectations(10, &[], None);
    expectations.overlays.titles = ReviewInventory::Present {
        first: ReviewOverlay {
            element: ClipId(2),
            through: vec![ClipId(9)],
            kind: OverlayKind::Title,
            cue: at(2)..at(8),
            visible: vec![OverlayBoundsRun {
                output: at(2)..at(8),
                bounds,
            }],
            text: OverlayText::Expected("Jane Doe".into()),
            pixels: OverlayPixels::RenderedText,
            sourced: false,
        },
        rest: Vec::new(),
    };
    let cfg = ReviewStillsConfig::default();
    let input = ReviewStillPlanInput::default();
    let plan = plan_review_stills(&expectations, &timing, &input, &cfg).unwrap();
    let sample = (plan.samples.iter())
        .find(|sample| sample.expects_reference())
        .expect("a sample with the name on it");
    assert!(sample.overlays.is_empty());
    assert_eq!(sample.in_shots, [vec![ClipId(9), ClipId(2)]]);

    decode_review_stills_page(
        File::open(&out).unwrap(),
        &timing,
        &expectations,
        document,
        &mut |_, _| Err(MediaError::Backend("no cards".into())),
        std::slice::from_ref(sample),
        &cfg,
        &ExportCancellation::default(),
    )
    .unwrap()
    .stills
}

/// The rectangle around the bright pixels of a 320 by 180 picture.
fn lit(rgba: &[u8]) -> TitlePixelBounds {
    let mut all: Option<TitlePixelBounds> = None;
    for (index, pixel) in (0_i32..).zip(rgba.as_chunks::<4>().0) {
        if pixel[..3].iter().all(|channel| *channel > 160) {
            let (x, y) = (index % 320, index / 320);
            let all = all.get_or_insert(TitlePixelBounds {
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
    all.expect("bright pixels")
}

#[test]
fn coverage_effects_do_not_leave_a_whole_name_on_the_reference_still() {
    for name in ["mask", "chroma_key"] {
        let mut cut = document();
        let clip = if name == "mask" {
            &mut cut.tracks[1].clips[0]
        } else {
            &mut cut.composites[0].tracks[0].clips[0]
        };
        clip.effects.push(crate::mo2_fixtures::effect(7, name, &[]));
        let whole = TitlePixelBounds {
            left: 0,
            top: 0,
            right: 320,
            bottom: 180,
        };
        let images = stills(&cut, Ok(whole));
        let reference = images
            .iter()
            .find(|still| still.kind == ReviewStillKind::OverlayReference)
            .unwrap();
        assert_eq!(reference.omitted_overlays.len(), 1, "{name}");
        assert_eq!(reference.omitted_overlays[0].element, ClipId(2));
        assert_eq!(reference.omitted_overlays[0].reason, MASK_OR_KEY_REASON);
    }
}

#[test]
fn a_masked_shot_does_not_explain_a_missing_title() {
    let mut cut = document();
    cut.tracks[1].clips[0]
        .effects
        .push(crate::mo2_fixtures::effect(7, "mask", &[]));
    cut.composites[0].tracks[0].clips[0].enabled = false;
    let images = stills(
        &cut,
        Ok(TitlePixelBounds {
            left: 0,
            top: 0,
            right: 320,
            bottom: 180,
        }),
    );
    let reference = images
        .iter()
        .find(|still| still.kind == ReviewStillKind::OverlayReference)
        .unwrap();
    assert_eq!(reference.omitted_overlays.len(), 1);
    assert_eq!(
        reference.omitted_overlays[0].reason,
        "it is not on screen on this frame"
    );
}
