//! Titles that arrive and leave letter by letter, checked in a real export.
use kinewright_core::{Lettering, TextMove, TextMovePreset, TextOffsets, TextOrder, TextUnit};

use super::*;

const PLATE: SolidColor = SolidColor {
    r: 30,
    g: 45,
    b: 70,
};
/// A title on frames 5 to 53 of 58.
const START: i64 = 5;
const LENGTH: i64 = 48;

fn fps() -> Rational {
    Rational::new(24, 1).unwrap()
}

fn preset_moves(preset: TextMovePreset) -> Lettering {
    Lettering {
        entrance: Some(preset.entrance(fps())),
        exit: Some(preset.exit(fps())),
        ..Lettering::default()
    }
}

/// A name without a scrim over one with a scrim, moving alike.
fn document(length: i64, lettering: Option<&Lettering>) -> Document {
    let title = |position, background_scrim| Title {
        text: "Maya Li".into(),
        position,
        background_scrim,
        lettering: lettering.map(|held| Box::new(held.clone())),
        ..Title::default()
    };
    let plate = solid_clip(1, START * 2 + length, PLATE);
    let top = title_clip(2, START, length, title(TitlePosition::Top, false));
    let low = title_clip(3, START, length, title(TitlePosition::LowerThird, true));
    let tracks = (1..).zip([plate, top, low]).map(|(id, clip)| Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: false,
        clips: vec![clip],
    });
    document_with(tracks.collect(), Vec::new(), START * 2 + length)
}

/// Export one document and check it against what another should look like.
fn check(reviewed: &Document, encoded: &Document) -> OverlayVerificationReport {
    encoded.validate().expect("a valid export");
    let dir = TempDirectory::new("review-letters");
    let (file, timing) = encode_doc(encoded, BTreeMap::new(), &dir.path("cut.mp4"));
    let expectations = derive_overlay_expectations_for_test(reviewed, &BTreeMap::new());
    verify_review_overlays(
        file,
        &timing,
        &expectations,
        &admit_inputs(reviewed, BTreeMap::new()),
        fallback_gpu().context(),
        &OverlayVerificationConfig::default(),
        &ExportCancellation::default(),
    )
    .expect("the check runs")
}

fn passes(name: &str, reviewed: &Document) -> OverlayVerificationReport {
    let report = check(reviewed, reviewed);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Pass,
        "{name}: {report:#?}"
    );
    assert_eq!(report.checked_overlays, 2, "{name}");
    for title in &report.overlays {
        assert!(title.boundary_checked_frames >= 2, "{name}: {title:?}");
        assert_eq!(title.boundary_unmeasured_frames, 0, "{name}: {title:?}");
    }
    report
}

fn clean_exports_pass(presets: &[TextMovePreset]) {
    for preset in presets {
        let reviewed = document(LENGTH, Some(&preset_moves(*preset)));
        passes(preset.name(), &reviewed);
    }
}

#[test]
fn a_right_export_passes_with_letters_that_rise_fade_or_scale() {
    clean_exports_pass(&[
        TextMovePreset::Rise,
        TextMovePreset::Fade,
        TextMovePreset::Scale,
    ]);
}

#[test]
fn a_right_export_passes_with_letters_that_spread_slide_tumble_or_type() {
    clean_exports_pass(&[
        TextMovePreset::Spread,
        TextMovePreset::Slide,
        TextMovePreset::Tumble,
        TextMovePreset::Type,
    ]);
}

/// The frames that stand for a title outside its cue show most of it, however
/// faint its first and last frames are.
#[test]
fn probes_use_frames_that_show_the_letters() {
    for preset in TextMovePreset::ALL {
        let reviewed = document(LENGTH, Some(&preset_moves(preset)));
        let expectations = derive_overlay_expectations_for_test(&reviewed, &BTreeMap::new());
        let frames = u64::try_from(START * 2 + LENGTH).unwrap();
        for overlay in expectations.overlays.titles.known() {
            let schedule = build_overlay_schedule(
                overlay,
                &expectations,
                &reviewed,
                frames,
                16,
                &ExportCancellation::default(),
            )
            .unwrap_or_else(|_| panic!("{preset:?} can be checked"));
            assert!(schedule.boundary_probes.len() >= 2, "{preset:?}");
            let clip = reviewed.clip(overlay.element).unwrap();
            let ClipContent::Title(title) = &clip.content else {
                unreachable!()
            };
            for probe in &schedule.boundary_probes {
                let at = i64::try_from(probe.visibility_in_cue_frame).unwrap() - START;
                let shown = title.evaluated_at(TimeCode(at), TimeCode(LENGTH));
                let drawn = title_drawing(&shown, reviewed.resolution).unwrap();
                assert!(drawn.shown >= 0.5, "{preset:?} at {at}: {drawn:?}");
            }
        }
    }
}

/// Letters that are drawn in full, far from the block, for most of the clip.
fn swing() -> Lettering {
    Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Letter,
            order: TextOrder::Forwards,
            delay_hundredths: 0,
            length_frames: 20,
            offsets: TextOffsets {
                x_hundredths: 300,
                ..TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        }),
        ..Lettering::default()
    }
}

#[test]
fn letters_far_outside_their_block_are_looked_for_where_they_are() {
    let reviewed = document(30, Some(&swing()));
    for title in &passes("swing", &reviewed).overlays {
        assert_eq!(title.checked_frames, 30, "{title:?}");
    }
}

/// The reviewed version is right and the export is not: its letters are still,
/// absent until they land, or come from somewhere else.
#[test]
fn an_export_with_other_letters_on_the_way_does_not_pass() {
    let absent = |held: &mut TextMove| {
        held.offsets.opacity_percent = 0;
        held.easing = KeyframeInterpolation::Hold;
    };
    let from_below = |held: &mut TextMove| {
        held.offsets.x_hundredths = 0;
        held.offsets.y_hundredths = 250;
    };
    let changed = |moves: &Lettering, change: fn(&mut TextMove)| {
        let mut moves = moves.clone();
        for held in [&mut moves.entrance, &mut moves.exit].into_iter().flatten() {
            change(held);
        }
        Some(moves)
    };
    let rise = preset_moves(TextMovePreset::Rise);
    let slide = preset_moves(TextMovePreset::Slide);
    for (name, moves, wrong) in [
        ("rise, still", &rise, None),
        ("rise, absent", &rise, changed(&rise, absent)),
        ("slide, from below", &slide, changed(&slide, from_below)),
        ("swing, absent", &swing(), changed(&swing(), absent)),
    ] {
        let reviewed = document(LENGTH, Some(moves));
        let report = check(&reviewed, &document(LENGTH, wrong.as_ref()));
        for title in &report.overlays {
            assert_eq!(
                title.status,
                OverlayElementStatus::Failed,
                "{name}: {title:?}"
            );
        }
        assert_eq!(report.row_result, ReviewRowResult::Failed, "{name}");
    }
}

#[test]
fn the_scrim_alone_is_not_a_measure_of_the_letters_over_black() {
    for (preset, text) in [
        (TextMovePreset::Rise, "Maya Li"),
        (TextMovePreset::Type, "A"),
    ] {
        let mut reviewed = document(LENGTH, Some(&preset_moves(preset)));
        reviewed.tracks[0].clips[0] =
            solid_clip(1, START * 2 + LENGTH, SolidColor { r: 0, g: 0, b: 0 });
        let ClipContent::Title(title) = &mut reviewed.tracks[2].clips[0].content else {
            unreachable!()
        };
        title.text = text.into();
        passes(preset.name(), &reviewed);
    }
}
