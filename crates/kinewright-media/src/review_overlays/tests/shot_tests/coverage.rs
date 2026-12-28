//! The box locates a graphic. Its contribution to the delivered picture
//! depends on the mask or key, including one on a shot around it.
use super::*;

#[test]
fn a_missing_mask_fails_only_the_placement_that_used_it() {
    let plain = lower_third();
    let mut masked = plain.clone();
    masked.tracks[1].clips[0].effects.push(effect(
        1,
        "mask",
        &[("center_x_percent", 25), ("width_percent", 50)],
    ));
    let right = check(&masked, &masked);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    assert_eq!(right.overlays[0].checked_frames, 10);
    assert_eq!(right.overlays[0].boundary_checked_frames, 2);
    let wrong = check(&masked, &plain);
    assert_eq!(wrong.row_result, ReviewRowResult::Failed);
    assert_eq!(wrong.ranges[0].clips, path(&[10, 22]));
    assert_eq!(wrong.ranges[0].result, ReviewRowResult::Failed);
    assert_eq!(wrong.ranges[1].result, ReviewRowResult::Pass);
}

#[test]
fn a_key_on_the_shot_takes_out_the_bar_behind_the_name() {
    let mut plain = lower_third();
    in_shot(&mut plain, 0, 0).content = ClipContent::Solid(SolidColor { r: 0, g: 255, b: 0 });
    let mut keyed = plain.clone();
    keyed.tracks[1].clips[0]
        .effects
        .push(effect(1, "chroma_key", &[]));
    let right = check(&keyed, &keyed);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    let wrong = check(&keyed, &plain);
    assert_eq!(wrong.ranges[0].clips, path(&[10, 22]));
    assert_eq!(wrong.row_result, ReviewRowResult::Failed);
    assert_eq!(wrong.ranges[0].result, ReviewRowResult::Failed);
    assert_eq!(wrong.ranges[1].result, ReviewRowResult::Pass);
}

#[test]
fn a_missing_key_cannot_supply_its_own_noise_tolerance() {
    // The lost red key changes most of the plate outside the title as
    // well as the tiles behind the letters. The second use has no key.
    let plain = lower_third();
    let mut keyed = plain.clone();
    keyed.tracks[1].clips[0].effects.push(effect(
        1,
        "chroma_key",
        &[("key_red", 200), ("key_green", 60), ("key_blue", 40)],
    ));
    assert_eq!(check(&keyed, &keyed).row_result, ReviewRowResult::Pass);
    let wrong = check(&keyed, &plain);
    assert_ne!(
        wrong.row_result,
        ReviewRowResult::Pass,
        "global {}, tile p99 {}, tile {}",
        wrong.max_frame_global_noise_rms,
        wrong.max_frame_tile_noise_p99,
        wrong.overlays[0].worst_tile_rms
    );
    assert_eq!(wrong.ranges[0].clips, path(&[10, 22]));
    assert_ne!(wrong.ranges[0].result, ReviewRowResult::Pass);
    assert_eq!(wrong.ranges[1].result, ReviewRowResult::Pass);
}

#[test]
fn a_masked_main_title_still_needs_its_visible_letters() {
    let mut name = name_title(22, "Jane Doe");
    name.effects.push(effect(
        1,
        "mask",
        &[("center_x_percent", 25), ("width_percent", 50)],
    ));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 10, PLATE), name]),
        Vec::new(),
        10,
    );
    let right = check(&cut, &cut);
    assert_eq!(right.checked_overlays, 1);
    assert_eq!(right.row_result, ReviewRowResult::Pass);
    let mut missing = cut.clone();
    missing.tracks[1].clips[0].effects.clear();
    assert_eq!(check(&cut, &missing).row_result, ReviewRowResult::Failed);
    missing.tracks[1].clips[0].enabled = false;
    assert_eq!(check(&cut, &missing).row_result, ReviewRowResult::Failed);
}

#[test]
fn a_mask_hiding_all_the_letters_never_verifies_the_name() {
    let mut cut = lower_third();
    in_shot(&mut cut, 0, 1)
        .effects
        .push(effect(1, "mask", &[("invert", 1)]));
    let report = check(&cut, &cut);
    assert_eq!(report.row_result, ReviewRowResult::Unknown);
    assert_eq!(report.overlays.len(), 2);
    for item in report.overlays {
        assert_eq!(item.measurable_frames, 0);
        assert_eq!(item.unmeasurable_frames, 10);
    }
}

pub(super) fn animated_mask(parameter: &str, keys: [(i64, i64); 3]) -> kinewright_core::Effect {
    let mut mask = effect(1, "mask", &[]);
    mask.keyframes.insert(
        parameter.into(),
        AutomationCurve {
            motion: None,
            keyframes: keys
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
        },
    );
    mask
}

#[test]
fn a_mask_can_close_at_both_ends_of_a_title() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.effects
        .push(animated_mask("invert", [(0, 1), (1, 0), (9, 1)]));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name]),
        Vec::new(),
        14,
    );
    let right = check(&cut, &cut);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    assert_eq!(right.overlays[0].boundary_checked_frames, 2);
    assert_eq!(right.overlays[0].unmeasurable_frames, 2);

    let mut early = cut.clone();
    let name = &mut early.tracks[1].clips[0];
    // Leave the original cue intact, and show the letters one frame early.
    name.effects.clear();
    name.source_range.end = TimeCode(1);
    name.timeline_start = TimeCode(1);
    name.id = ClipId(23);
    early.tracks[1].clips.push(cut.tracks[1].clips[0].clone());
    let wrong = check(&cut, &early);
    assert_eq!(
        seen(&wrong.ranges[0]),
        (path(&[22]), ReviewRowResult::Failed, [1, 2])
    );
}

/// A one-frame hole in a moving mask must not let extra letters through
/// just because the rest of the cue has plenty of measurable ink.
#[test]
fn letters_leaking_through_a_closed_mask_do_not_pass() {
    let plain = lower_third();
    let mut cut = plain.clone();
    let mask = animated_mask("invert", [(0, 0), (5, 1), (6, 0)]);
    in_shot(&mut cut, 0, 1).effects.push(mask);
    let right = check(&cut, &cut);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    assert_eq!(right.overlays[0].unmeasurable_frames, 1);
    let wrong = check(&cut, &plain);
    assert_eq!(
        wrong.row_result,
        ReviewRowResult::Unknown,
        "{:?}",
        wrong.ranges
    );
    assert_eq!(wrong.overlays[0].checked_frames, 9);
    assert_eq!(wrong.overlays[0].unmeasurable_frames, 1);
    let leaked: Vec<_> = wrong
        .findings
        .iter()
        .filter_map(|it| it.frame_index)
        .collect();
    assert_eq!(leaked, [9, 29]);
    assert_eq!(wrong.overlays[1].unmeasurable_frames, 1);
    assert_eq!(
        wrong.ranges.iter().map(seen).collect::<Vec<_>>(),
        [
            (path(&[10, 22]), ReviewRowResult::Unknown, [9, 10]),
            (path(&[11, 22]), ReviewRowResult::Unknown, [29, 30]),
        ]
    );
    for range in wrong.ranges {
        assert_eq!(range.reason, "the picture differs too much to verify it");
    }
}

#[test]
fn a_key_on_the_name_keeps_the_white_letters_measurable() {
    let mut cut = lower_third();
    in_shot(&mut cut, 0, 1)
        .effects
        .push(effect(1, "chroma_key", &[]));
    let right = check(&cut, &cut);
    assert_eq!(
        right.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        right.ranges
    );
    assert_eq!(right.overlays[0].checked_frames, 10);
    let mut missing = cut.clone();
    in_shot(&mut missing, 0, 1).enabled = false;
    assert_eq!(check(&cut, &missing).row_result, ReviewRowResult::Failed);
}

/// Before the cue, only the letters the mask normally hides appear.
#[test]
fn a_title_cannot_leak_early_on_the_other_side_of_its_mask() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.effects.push(effect(
        1,
        "mask",
        &[("center_x_percent", 25), ("width_percent", 50)],
    ));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name]),
        Vec::new(),
        14,
    );
    assert_eq!(check(&cut, &cut).row_result, ReviewRowResult::Pass);
    let mut leaked = name_title(23, "Jane Doe");
    leaked.source_range.end = TimeCode(1);
    leaked.timeline_start = TimeCode(1);
    leaked.effects.push(effect(
        1,
        "mask",
        &[("center_x_percent", 75), ("width_percent", 50)],
    ));
    let mut early = cut.clone();
    early.tracks[1].clips.insert(0, leaked);
    let wrong = check(&cut, &early);
    assert_eq!(
        seen(&wrong.ranges[0]),
        (path(&[22]), ReviewRowResult::Failed, [1, 2])
    );
}

#[test]
fn hidden_letters_cannot_prove_a_name_was_absent() {
    // At this edge only the part of the name the mask removes
    // would stand out against the background.
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    let mut patch = solid_clip(2, 2, SolidColor { r, g, b });
    patch
        .effects
        .push(effect(3, "crop", &[("right_percent", 45)]));
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.effects.push(effect(
        1,
        "mask",
        &[("center_x_percent", 25), ("width_percent", 50)],
    ));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), patch, name]),
        Vec::new(),
        14,
    );
    let report = check(&cut, &cut);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Unknown,
        "{:?}",
        report.ranges
    );
    assert_eq!(report.boundary_unmeasured_frames, 1);
    assert_eq!(report.findings[0].frame_index, Some(1));
}

#[test]
fn a_lost_key_is_not_a_name_hidden_under_a_grade() {
    let mut plain = lower_third();
    let mut grade = solid_clip(61, 40, BAR);
    grade.content = ClipContent::Adjustment;
    grade.effects.push(effect(
        8,
        "primary_correction",
        &[("exposure_milli_stops", -1000)],
    ));
    plain.tracks.extend(tracks(70, vec![grade]));
    let mut cut = plain.clone();
    cut.tracks[1].clips[0].effects.push(effect(
        1,
        "chroma_key",
        &[("key_red", 200), ("key_green", 60), ("key_blue", 40)],
    ));
    let wrong = check(&cut, &plain);
    assert_eq!(
        wrong.ranges[0].result,
        ReviewRowResult::Unknown,
        "{:?} {:?} {} {}",
        wrong.ranges,
        wrong.findings,
        wrong.max_frame_global_noise_rms,
        wrong.max_frame_tile_noise_p99
    );
    assert_eq!(wrong.ranges[1].result, ReviewRowResult::Pass);
}

#[test]
fn a_missing_key_can_change_the_whole_background_below_the_tile_limit() {
    let mut plain = lower_third();
    in_shot(&mut plain, 0, 0).content = ClipContent::Solid(SolidColor {
        r: 57,
        g: 72,
        b: 97,
    });
    let mut cut = plain.clone();
    cut.tracks[1].clips[0].effects.push(effect(
        1,
        "chroma_key",
        &[("key_red", 57), ("key_green", 72), ("key_blue", 97)],
    ));
    let wrong = check(&cut, &plain);
    assert!(
        wrong.max_frame_global_noise_rms > MAX_ADAPTIVE_GLOBAL_NOISE_RMS,
        "{}",
        wrong.max_frame_global_noise_rms
    );
    assert!(
        wrong.max_frame_tile_noise_p99 < MAX_ADAPTIVE_TILE_NOISE_P99,
        "{}",
        wrong.max_frame_tile_noise_p99
    );
    assert_eq!(
        wrong.ranges[0].result,
        ReviewRowResult::Unknown,
        "{:?} {:?} {} {}",
        wrong.ranges,
        wrong.findings,
        wrong.max_frame_global_noise_rms,
        wrong.max_frame_tile_noise_p99
    );
    assert_eq!(wrong.ranges[1].result, ReviewRowResult::Pass);
}

#[test]
fn the_timing_check_uses_the_open_frame_of_a_width_wipe() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    let mut mask = animated_mask("width_percent", [(0, 1), (1, 200), (9, 1)]);
    mask.parameters.insert(
        "center_x_percent".into(),
        kinewright_core::ParamValue::Integer(0),
    );
    name.effects.push(mask);
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name]),
        Vec::new(),
        14,
    );
    let report = check(&cut, &cut);
    assert_eq!(
        report.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        report.ranges
    );
    assert_eq!(report.overlays[0].boundary_checked_frames, 2);
    assert_eq!(report.overlays[0].unmeasurable_frames, 2);
}

#[test]
fn a_leak_inside_the_cue_takes_precedence_over_a_faint_boundary() {
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    let patch = solid_clip(2, 2, SolidColor { r, g, b });
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.effects
        .push(animated_mask("invert", [(0, 0), (5, 1), (6, 0)]));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), patch, name]),
        Vec::new(),
        14,
    );
    let mut leaked = cut.clone();
    leaked.tracks[2].clips[0].effects.clear();
    let report = check(&cut, &leaked);
    assert_eq!(report.boundary_unmeasured_frames, 1);
    assert_eq!(
        seen(&report.ranges[0]),
        (path(&[22]), ReviewRowResult::Unknown, [7, 8])
    );
    assert_eq!(
        report.ranges[0].reason,
        "the picture differs too much to verify it"
    );
}

#[test]
fn an_inverted_window_does_not_use_the_unused_rectangle_to_rank_frames() {
    let mut name = name_title(22, "Jane Doe");
    name.effects
        .push(effect(1, "mask", &[("invert", 1), ("window_count", 1)]));
    let cut = document_with(tracks(1, vec![name]), Vec::new(), 10);
    let view = overlay_shown(&cut, &cut.tracks[0].clips[0], TimeCode(0), cut.resolution).unwrap();
    assert!(view.mask_area >= 1.0);
    let mut nested = cut;
    place_lower_title_in_shot(&mut nested);
    let inner = shots::shown(
        &nested,
        &[ClipId(10)],
        ClipId(22),
        TimeCode(0),
        nested.resolution,
    )
    .unwrap();
    assert!(inner.mask_area >= 1.0);
}

#[test]
fn a_closed_mask_cannot_excuse_displaced_letters_one_frame_early() {
    let (mut cut, mut leaked) = super::super::letter_moves::edge_cuts(false, 600);
    // The settled letters are well clear of the entrance. Only a probe
    // at the moving position can see the unmasked slice before the cue.
    for track in &mut leaked.tracks[1..] {
        track.clips.pop();
    }
    let start = cut.tracks[1].clips[0].timeline_start.0;
    for doc in [&mut cut, &mut leaked] {
        for track in &mut doc.tracks[1..] {
            let title = track.clips.last_mut().unwrap();
            title
                .effects
                .push(animated_mask("invert", [(0, 1), (1, 0), (11, 0)]));
        }
    }
    let clean = check(&cut, &cut);
    assert_eq!(
        clean.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        clean.findings
    );
    let wrong = check(&cut, &leaked);
    assert_ne!(
        wrong.row_result,
        ReviewRowResult::Pass,
        "{:?}",
        wrong.findings
    );
    assert!(
        wrong
            .findings
            .iter()
            .any(|finding| finding.frame_index == u64::try_from(start - 1).ok()),
        "{:?}",
        wrong.findings
    );
    assert_eq!(wrong.ranges.len(), 2);
    let early = u64::try_from(start - 1).unwrap();
    for range in &wrong.ranges {
        assert_eq!(range.result, ReviewRowResult::Unknown);
        assert_eq!(seen(range).2, [early, early + 1]);
    }
}

#[test]
fn a_faint_start_does_not_hide_stray_letters_after_the_cue() {
    let (mut cut, mut leaked) = super::super::letter_moves::edge_cuts(false, 600);
    let [r, g, b, _] = kinewright_core::TITLE_COLORS[0].rgba;
    let start = cut.tracks[1].clips[0].timeline_start.0;
    let length = 12;
    for track in &mut leaked.tracks[1..] {
        track.clips.remove(0);
        let ClipContent::Title(extra) = &mut track.clips[1].content else {
            unreachable!()
        };
        let moves = extra.lettering.as_mut().unwrap();
        moves.hidden_before = TimeCode(length - 1);
        moves.hidden_after = TimeCode(0);
    }
    for doc in [&mut cut, &mut leaked] {
        // White letters on white just before the cue give no timing signal.
        let plate = &mut doc.tracks[0].clips;
        plate[0].timeline_start = TimeCode(start);
        plate[0].source_range.end.0 -= start;
        plate.insert(0, solid_clip(8, start, SolidColor { r, g, b }));
        for track in &mut doc.tracks[1..] {
            track.clips[0].effects.push(animated_mask(
                "invert",
                [(0, 0), (length - 2, 0), (length - 1, 1)],
            ));
        }
    }
    let report = check(&cut, &leaked);
    let late = u64::try_from(start + length).unwrap();
    assert_eq!(report.ranges.len(), 2);
    for range in &report.ranges {
        assert_eq!(range.result, ReviewRowResult::Unknown);
        assert_eq!(range.reason, super::super::super::UNCERTAIN_TIMING);
        assert_eq!(seen(range).2, [late, late + 1]);
    }
}

#[test]
fn an_unmeasurable_cue_still_reports_letters_before_it() {
    let mut name = name_title(22, "Jane Doe");
    name.timeline_start = TimeCode(2);
    name.effects.push(effect(1, "mask", &[("invert", 1)]));
    let cut = document_with(
        tracks(1, vec![solid_clip(1, 14, PLATE), name]),
        Vec::new(),
        14,
    );
    let mut early = cut.clone();
    let mut extra = name_title(23, "Jane Doe");
    extra.timeline_start = TimeCode(1);
    extra.source_range.end = TimeCode(1);
    early.tracks[1].clips.insert(0, extra);
    let report = check(&cut, &early);
    let range = &report.ranges[0];
    assert_eq!(range.result, ReviewRowResult::Unknown);
    assert_eq!(
        range.reason,
        super::super::super::UNCERTAIN_TIMING,
        "{:?} {:?}",
        report.findings,
        range
    );
    assert_eq!(seen(range).2, [1, 12]);
}
