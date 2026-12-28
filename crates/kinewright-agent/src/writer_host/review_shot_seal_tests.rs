// A talking head whose lower third is a composite shot, from the queue to the
// seal, through the production checks.

/// Clips 11 and 12 show the shot; 21 is its bar and 22 its name.
#[cfg(target_os = "linux")]
fn shot_lower_thirds(doc: &mut Document) {
    use kinewright_core::{
        ClipContent, ClipId, CompositeId, CompositeShot, SolidColor, TimeCode, Title,
        TitlePosition, Track, TrackId, TrackKind,
    };
    let track = |id, clips| Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: false,
        clips,
    };
    let bar_colour = SolidColor {
        r: 180,
        g: 40,
        b: 30,
    };
    let mut bar = s5_c6_solid_clip(21, 0, 8, bar_colour);
    bar.effects.push(kinewright_core::Effect {
        id: kinewright_core::EffectId(1),
        name: "crop".into(),
        parameters: std::iter::once(("bottom_percent".into(), kinewright_core::ParamValue::Integer(45))).collect(),
        keyframes: std::collections::BTreeMap::default(),
        enabled: true,
        enabled_curve: None,
    });
    let name = Title {
        text: "Jane Doe".into(),
        position: TitlePosition::Top,
        background_scrim: false,
        ..Title::default()
    };
    doc.composites.push(CompositeShot {
        id: CompositeId(1),
        name: "Lower third".into(),
        template_fields: kinewright_core::TemplateFields::All,
        tracks: vec![
            track(100, vec![bar]),
            track(101, vec![s5_c6_title_clip(22, 0, 8, name, vec![])]),
        ],
        markers: Vec::new(),
        audio_mix: kinewright_core::AudioMix::default(),
        fps: doc.fps,
        resolution: doc.resolution,
        duration: TimeCode(8),
    });
    let shown = [(11, 6), (12, 30)].map(|(id, at)| {
        kinewright_core::Clip::showing(
            ClipId(id),
            ClipContent::Composite(CompositeId(1)),
            TimeCode::ZERO..TimeCode(8),
            TimeCode(at),
        )
    });
    doc.tracks.push(track(3, shown.to_vec()));
}

#[cfg(target_os = "linux")]
fn shot_seal(graphics: impl FnOnce(&mut Document)) -> kinewright_project::review_job::SealResult {
    let (f, _) = c7_talking_head_fixture_with(C7Transcript::Kept, graphics);
    let job = c7_job_with(f, false, s6_c1_start_default_encode_at_source_raster);
    let mut reviewer = C7Reviewer(|_: &ReviewToken| {
        c7_judge(&job.reviewer);
        Ok(())
    });
    let cancel = kinewright_core::ExportCancellation::default();
    c7_drive(&job, &c7_real_check, &mut reviewer, &cancel).expect("the driver runs")
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn a_talking_head_with_lower_thirds_in_shots_seals() {
    use kinewright_core::{
        ClipId,
        output_review::{RequiredReviewRow, ReviewRowResult, SealedReviewOutcome},
    };
    use kinewright_project::review_job::SealResult;
    let result = shot_seal(shot_lower_thirds);
    let SealResult::Sealed(sealed) = result else {
        panic!("the version seals: {result:#?}");
    };
    assert_eq!(sealed.receipt.outcome, SealedReviewOutcome::Delivered);
    let checked = &sealed.receipt.ranges[&RequiredReviewRow::OverlayVerification];
    let names: Vec<_> = (checked.iter())
        .filter(|range| range.clips.last() == Some(&ClipId(22)))
        .collect();
    assert_eq!(names.len(), 2, "{checked:#?}");
    for (range, shown) in names.iter().zip([ClipId(11), ClipId(12)]) {
        assert_eq!(range.result, ReviewRowResult::Pass);
        assert_eq!(range.clips, [shown, ClipId(22)]);
        assert_eq!(range.what, "Title “Jane Doe” in “Lower third”");
    }
    // The picture is accounted for from the first frame to the last.
    let skipped = &sealed.receipt.ranges[&RequiredReviewRow::TechnicalDefectScan];
    assert_eq!(skipped[0].start_micros, 0);
    assert!(
        (skipped.windows(2)).all(|pair| pair[0].end_micros.abs_diff(pair[1].start_micros) <= 1),
        "{skipped:#?}"
    );
    let last = skipped.last().unwrap();
    assert_eq!((last.end_micros, last.result), (6_000_000, ReviewRowResult::Pass));
    assert!(
        skipped.iter().any(|range| range.result == ReviewRowResult::Unrun
            && range.reason == "a composite shot is on screen"),
        "{skipped:#?}"
    );
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn a_lower_third_under_a_blend_mode_stops_the_seal_and_is_named() {
    second_use_stops_the_seal("it is under a blend mode", |doc| {
        doc.tracks[2].clips[1].blend_mode = kinewright_core::BlendMode::Screen;
    });
}

#[cfg(target_os = "linux")]
fn matte_on_second_lower_third(doc: &mut Document, duration: i64) {
    use kinewright_core::{MatteChannel, TrackId, TrackMatte};
    let white = kinewright_core::SolidColor {
        r: 255,
        g: 255,
        b: 255,
    };
    let mut shape = doc.tracks[2].clone();
    shape.id = TrackId(4);
    shape.clips = vec![s5_c6_solid_clip(13, 30, duration, white)];
    doc.tracks.push(shape);
    doc.tracks[2].clips[1].track_matte = Some(TrackMatte {
        track: TrackId(4),
        channel: MatteChannel::Alpha,
        invert: false,
    });
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn a_lower_third_with_a_matte_gap_stops_the_seal_and_is_named() {
    second_use_stops_the_seal("a track matte changes how it looks", |doc| {
        matte_on_second_lower_third(doc, 4);
    });
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn a_lower_third_with_a_full_matte_passes_export_review_but_needs_visual_review() {
    use kinewright_core::{
        ClipId,
        output_review::{RequiredReviewRow, ReviewRowResult},
    };
    use kinewright_project::review_job::{ReviewCheckpoint, SealResult};

    let result = shot_seal(|doc| {
        shot_lower_thirds(doc);
        matte_on_second_lower_third(doc, 8);
    });
    let SealResult::Paused(status) = result else {
        panic!("the missing reference must stop sealing: {result:#?}");
    };
    let ReviewPhase::Paused {
        checkpoint: ReviewCheckpoint::Checking(checks),
        findings,
        ..
    } = &status.phase
    else {
        panic!("expected paused checks: {:?}", status.phase);
    };
    let overlay = RequiredReviewRow::OverlayVerification;
    let visual = RequiredReviewRow::IndependentVisualReview;
    let checked = &checks.rows[&overlay];
    assert_eq!(checked.result, ReviewRowResult::Pass, "{checked:#?}");
    for shot in [ClipId(11), ClipId(12)] {
        assert!(
            checked
                .ranges
                .iter()
                .any(|range| range.clips == [shot, ClipId(22)]
                    && range.result == ReviewRowResult::Pass),
            "{checked:#?}"
        );
    }
    assert!(!findings.iter().any(|finding| finding.row == Some(overlay)));
    let reason =
        "The visual review could not check “Jane Doe” at frame 30 because of a track matte.";
    assert_eq!(checks.rows[&visual].result, ReviewRowResult::Unknown);
    assert_eq!(checks.rows[&visual].reason.as_deref(), Some(reason));
    assert!(
        findings
            .iter()
            .any(|finding| finding.row == Some(visual) && finding.note == reason),
        "{findings:#?}"
    );
}

/// Change the second use of the lower third so that nobody can check it: the
/// review pauses with one finding, about that use.
#[cfg(target_os = "linux")]
fn second_use_stops_the_seal(reason: &str, make: impl FnOnce(&mut Document)) {
    use kinewright_core::{
        ClipId,
        output_review::{RequiredReviewRow, ReviewRowResult},
    };
    use kinewright_project::review_job::{ReviewCheckpoint, SealResult};
    let result = shot_seal(|doc| {
        shot_lower_thirds(doc);
        make(doc);
    });
    let SealResult::Paused(status) = result else {
        panic!("the version does not seal: {result:#?}");
    };
    let ReviewPhase::Paused {
        checkpoint: ReviewCheckpoint::Checking(checks),
        findings,
        ..
    } = &status.phase
    else {
        panic!("paused: {:?}", status.phase);
    };
    let row = RequiredReviewRow::OverlayVerification;
    let checked = &checks.rows[&row];
    assert!(
        checked
            .ranges
            .iter()
            .any(|range| range.clips == [ClipId(11), ClipId(22)]
                && range.result == ReviewRowResult::Pass),
        "{checked:#?}"
    );
    let mut about = findings.iter().filter(|finding| finding.row == Some(row));
    let (Some(finding), None) = (about.next(), about.next()) else {
        panic!("one finding about the graphics: {findings:#?}");
    };
    assert_eq!(finding.clips, [ClipId(12), ClipId(22)]);
    assert_eq!(
        finding.note,
        format!("Title “Jane Doe” in “Lower third”: {reason}.")
    );
    let start = finding.output.as_ref().expect("a time").start_micros;
    let fps = u64::from(kinewright_media::test_support::talking_head::FPS);
    assert_eq!(start, 30 * 1_000_000 / fps);
}
