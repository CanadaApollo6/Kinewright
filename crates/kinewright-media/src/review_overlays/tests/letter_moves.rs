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
    assert_clean(name, &report);
    report
}

fn assert_clean(name: &str, report: &OverlayVerificationReport) {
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
            let required: std::collections::BTreeSet<_> = schedule
                .boundary_probes
                .iter()
                .filter(|probe| !probe.faint_edge)
                .map(|probe| probe.outside_frame)
                .collect();
            assert_eq!(required.len(), 2, "{preset:?}");
            let clip = reviewed.clip(overlay.element).unwrap();
            let ClipContent::Title(title) = &clip.content else {
                unreachable!()
            };
            for probe in &schedule.boundary_probes {
                let at = i64::try_from(probe.visibility_in_cue_frame).unwrap() - START;
                let shown = title.evaluated_at(TimeCode(at), TimeCode(LENGTH));
                let drawn = title_drawing(&shown, reviewed.resolution).unwrap();
                if probe.faint_edge {
                    assert!(drawn.moving && drawn.shown > 0.0);
                } else {
                    assert!(drawn.shown >= 0.5, "{preset:?} at {at}: {drawn:?}");
                }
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

#[test]
fn a_title_one_frame_early_is_caught_where_its_parent_starts_it() {
    for blend in [
        kinewright_core::BlendMode::Normal,
        kinewright_core::BlendMode::Screen,
    ] {
        early_on_a_parent(blend);
    }
}

fn early_on_a_parent(blend: kinewright_core::BlendMode) {
    let mut reviewed = document(24, Some(&preset_moves(TextMovePreset::Type)));
    // The scrim gives the lower title bounds even before the first letter.
    // Over black, only the letters can give away an early title.
    let plate = &mut reviewed.tracks[0].clips[0];
    plate.content = ClipContent::Solid(SolidColor { r: 0, g: 0, b: 0 });
    let mut shift = crate::mo2_fixtures::effect(1, "transform", &[]);
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    // The name starts 120 pixels to the right, clear of its settled bounds.
    shift.keyframes.insert(
        "x_percent".into(),
        AutomationCurve {
            keyframes: vec![key(0, 25), key(START + 1, 0)],
            motion: None,
        },
    );
    plate.effects.push(shift);
    reviewed.tracks[2].clips[0].parent = Some(Box::new(kinewright_core::ParentLink {
        clip: Some(plate.id),
        ..Default::default()
    }));
    reviewed.tracks[2].clips[0].blend_mode = blend;
    passes(&format!("parented type {blend:?}"), &reviewed);

    let mut early = reviewed.clone();
    let lower = &reviewed.tracks[2].clips[0];
    let mut leak = lower.clone();
    leak.id = ClipId(4);
    leak.timeline_start = TimeCode(START - 1);
    leak.source_range.end = TimeCode(1);
    let ClipContent::Title(title) = &mut leak.content else {
        unreachable!()
    };
    title.lettering = None;
    early.tracks[2].clips.insert(0, leak);

    let report = check(&reviewed, &early);
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    assert!(
        report.findings.iter().any(|finding| {
            finding.element == Some(lower.id)
                && finding.frame_index == Some(u64::try_from(START - 1).unwrap())
                && matches!(
                    finding.detail,
                    OverlayFindingKind::UnexpectedOverlayOutsideCue { .. }
                )
        }),
        "{report:#?}"
    );
}

#[test]
fn a_displaced_title_is_caught_early_in_motion_and_late_at_rest() {
    check_edges(false, 600);
}

#[test]
fn a_displaced_letter_is_caught_inside_a_fixed_scrim_on_the_timeline_and_in_a_shot() {
    check_edges(true, 45);
}

#[test]
fn two_references_to_the_same_leaked_frame_count_as_one_failure() {
    check_edges(true, 0);
}

pub(super) fn edge_cuts(scrim: bool, x_hundredths: i32) -> (Document, Document) {
    const LEN: i64 = 12;
    let mut reviewed = document(LEN, None);
    reviewed.tracks[0].clips[0].content = ClipContent::Solid(if scrim {
        // The scrim blends into the plate. Only the displaced ink gives the leak away.
        SolidColor { r: 5, g: 7, b: 10 }
    } else {
        SolidColor { r: 0, g: 0, b: 0 }
    });
    for (track, opacity_percent) in
        reviewed.tracks[1..]
            .iter_mut()
            .zip(if scrim { [40, 40] } else { [40, 100] })
    {
        let ClipContent::Title(title) = &mut track.clips[0].content else {
            unreachable!()
        };
        title.text = if scrim { "I" } else { "HI" }.into();
        title.background_scrim = scrim;
        if scrim {
            title.font_size_token = 5;
        }
        let slide = TextMove {
            unit: TextUnit::Letter,
            order: TextOrder::Forwards,
            delay_hundredths: 0,
            length_frames: 4,
            offsets: TextOffsets {
                x_hundredths,
                opacity_percent,
                ..TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        };
        title.lettering = Some(Box::new(Lettering {
            entrance: Some(slide),
            exit: Some(slide),
            ..Lettering::default()
        }));
    }

    // Keep the original cues intact. Each extra frame is a slice of the
    // original animation, which would stop playing on a one-frame clip alone.
    let mut leaked = reviewed.clone();
    for (track, id) in leaked.tracks[1..].iter_mut().zip([4, 6]) {
        let ClipContent::Title(title) = &track.clips[0].content else {
            unreachable!()
        };
        let slice = |id, start, at| {
            let mut title = title.clone();
            let moves = title.lettering.as_mut().unwrap();
            moves.hidden_before = TimeCode(at);
            moves.hidden_after = TimeCode(LEN - 1 - at);
            title_clip(id, start, 1, title)
        };
        let early = slice(id, START - 1, 0);
        let late = slice(id + 1, START + LEN, LEN / 2);
        track.clips.insert(0, early);
        track.clips.push(late);
    }

    if scrim {
        for document in [&mut reviewed, &mut leaked] {
            shot_tests::place_lower_title_in_shot(document);
        }
    }
    (reviewed, leaked)
}

fn check_edges(scrim: bool, x_hundredths: i32) {
    let (reviewed, leaked) = edge_cuts(scrim, x_hundredths);
    let end = reviewed.duration.0 - START;
    let clean = shot_tests::check(&reviewed, &reviewed);
    assert_clean("clean animated titles", &clean);
    let report = shot_tests::check(&reviewed, &leaked);
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    for title in &report.overlays {
        assert_eq!(title.failed_frames, 2, "{title:#?}");
    }
    for element in [ClipId(2), ClipId(3)] {
        for frame in [START - 1, end] {
            assert!(
                report.findings.iter().any(|finding| {
                    finding.element == Some(element)
                        && finding.frame_index == Some(u64::try_from(frame).unwrap())
                        && matches!(
                            finding.detail,
                            OverlayFindingKind::UnexpectedOverlayOutsideCue { .. }
                        )
                }),
                "{element:?} at {frame}: {report:#?}"
            );
        }
    }
}
