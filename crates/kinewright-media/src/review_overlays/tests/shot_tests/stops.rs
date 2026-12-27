//! A check that is stopped ends at once, and one that breaks on a frame keeps
//! what it found about the other graphics.
use super::*;

/// White, so far over what a picture shows that two of them added together do
/// not fit in a frame.
fn glare(id: u64) -> Clip {
    let white = SolidColor {
        r: 255,
        g: 255,
        b: 255,
    };
    let mut clip = solid_clip(id, 10, white);
    clip.timeline_start = TimeCode(4);
    for (node, stops) in [5_000, 5_000, 5_000, 500].into_iter().enumerate() {
        clip.effects.push(effect(
            id * 10 + node as u64,
            "primary_correction",
            &[("exposure_milli_stops", stops)],
        ));
    }
    clip
}

/// The name at frame 4 lies under a solid (61) with an added glare (62) over
/// it. Without the solid the glare falls on the one behind the shot, and the
/// frame cannot be drawn.
#[test]
fn a_frame_that_cannot_be_uncovered_keeps_the_other_findings() {
    let mut reviewed = lower_third();
    let mut solid = solid_clip(61, 10, BAR);
    solid.timeline_start = TimeCode(4);
    let mut added = glare(62);
    added.blend_mode = BlendMode::Add;
    let second = reviewed.tracks.split_off(1);
    reviewed.tracks.extend(tracks(60, vec![glare(60)]));
    reviewed.tracks.extend(second);
    reviewed.tracks.extend(tracks(70, vec![solid, added]));
    let mut encoded = reviewed.clone();
    encoded.tracks[3].clips[0]
        .effects
        .push(effect(9, "transform", &[("x_percent", 12)]));
    let report = check(&reviewed, &encoded);
    let ranges: Vec<_> = report.ranges.iter().map(seen).collect();
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    assert_eq!(ranges.len(), 2);
    assert_eq!(ranges[0].0, path(&[10, 22]));
    assert_eq!(ranges[0].1, ReviewRowResult::Unknown);
    assert_eq!(
        ranges[1],
        (path(&[11, 22]), ReviewRowResult::Failed, [24, 34])
    );
    let broken = (report.findings.iter())
        .find(|it| matches!(it.detail, OverlayFindingKind::StreamUnreadable { .. }))
        .expect("the frame that broke is named");
    assert_eq!(broken.element, Some(ClipId(22)));
    assert_eq!(broken.through, path(&[10]));
    assert_eq!(broken.frame_index, Some(4));

    // The other use is still found right, or hidden by the version itself.
    let report = check(&reviewed, &reviewed);
    let ranges: Vec<_> = report.ranges.iter().map(seen).collect();
    assert_eq!(report.row_result, ReviewRowResult::Unknown, "{report:#?}");
    assert_eq!(ranges[0].1, ReviewRowResult::Unknown);
    assert_eq!(
        ranges[1],
        (path(&[11, 22]), ReviewRowResult::Pass, [24, 34])
    );
    let mut covered = reviewed.clone();
    let mut over = solid_clip(63, 10, BAR);
    over.timeline_start = TimeCode(24);
    covered.tracks.extend(tracks(80, vec![over]));
    let report = check(&covered, &covered);
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    let hidden = (report.findings.iter())
        .find(|it| matches!(it.detail, OverlayFindingKind::HiddenUnderLayer { .. }))
        .expect("what hides the other use is named");
    assert_eq!(hidden.through, path(&[11]));
}

/// The search for the frames to probe resolves the whole project on every
/// frame it looks at, before the first frame of the export is read.
#[test]
fn a_stopped_check_does_not_search_for_frames_to_probe() {
    let document = lower_third();
    let expectations = expected(&document, &BTreeMap::new());
    let stop = ExportCancellation::default();
    let schedule = |overlay: &ReviewOverlay| {
        build_overlay_schedule(overlay, &expectations, &document, 40, 16, &stop)
            .map(|schedule| schedule.boundary_probes.len())
    };
    for overlay in expectations.overlays.titles.known() {
        assert_eq!(schedule(overlay), Ok(2));
    }
    stop.cancel();
    for overlay in expectations.overlays.titles.known() {
        assert_eq!(schedule(overlay), Err(Unscheduled::Cancelled));
    }
}

/// Finding what covers a graphic draws two more frames for each layer over it.
#[test]
fn a_stopped_check_does_not_look_for_what_covers_a_graphic() {
    let mut document = lower_third();
    let covers = [60, 61, 62].map(|id| solid_clip(id, 40, BAR));
    document.tracks.extend(tracks(70, covers.into()));
    let mut renderer = FrameRenderer::new(fallback_gpu().context());
    renderer.set_inputs(Some(admit_inputs(&document, BTreeMap::new())));
    let at = TimeCode(6);
    let mut staged = renderer
        .stage_delivery_layers(
            &document,
            at,
            RESOLUTION,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .unwrap();
    for (stop_at, looks) in [(0, 0), (1, 1), (2, 2), (usize::MAX, 4)] {
        let stop = ExportCancellation::default();
        if stop_at == 0 {
            stop.cancel();
        }
        let looked = std::cell::Cell::new(0);
        let result = shots::Cover::default().look(
            &mut renderer,
            FrameTarget::sdr(&document, at, RESOLUTION),
            &mut staged,
            &path(&[10, 22]),
            &stop,
            |_, _| {
                looked.set(looked.get() + 1);
                if looked.get() == stop_at {
                    stop.cancel();
                }
                true
            },
        );
        assert_eq!(looked.get(), looks, "stopped at {stop_at}");
        let cancelled = matches!(result, Err(MediaError::Cancelled));
        assert_eq!(cancelled, stop_at != usize::MAX, "{result:?}");
    }
}
