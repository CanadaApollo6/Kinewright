//! What the overlay check says about each graphic, for a person to read.
use std::ops::Range;

use kinewright_core::{
    Clip, ClipContent, ClipId, Document, ExactMicros, Rational, TimeCode,
    output_review::{
        MAX_REVIEWED_RANGE_TEXT, OverlayKind, OverlayPixels, OverlayUnknown, ReviewExpectations,
        ReviewOverlay, ReviewRowResult, ReviewedRange, reviewed_range_text,
    },
};

use super::{
    OverlayElementStatus, OverlayElementSummary, OverlayFinding, OverlayFindingKind,
    OverlayVerificationReport, shots::clip_on_path, shots::expected_frames,
};
use crate::review_stills::clips_with_mattes;

/// How much of a name fits beside the other names, in bytes.
const NAME: usize = 40;

/// One range for every graphic, in time order. Captions of the main timeline
/// that passed one after the other are counted together.
pub(super) fn of(
    report: &OverlayVerificationReport,
    expectations: &ReviewExpectations,
    document: &Document,
) -> Vec<ReviewedRange> {
    let total = u64::try_from(expectations.output_frames.0).unwrap_or(0);
    let with_mattes = clips_with_mattes(document);
    let inventories = &expectations.overlays;
    let overlays = (inventories.captions.known())
        .chain(inventories.titles.known())
        .chain(inventories.cards.known());
    let mut ranges = Vec::new();
    let mut captions: Vec<ReviewedRange> = Vec::new();
    for overlay in overlays {
        let summary = (report.overlays.iter())
            .find(|it| it.element == overlay.element && it.through == overlay.through);
        let path = overlay.clip_path();
        let matted = path.iter().any(|clip| with_mattes.contains(clip));
        let (result, reason) = verdict(report, overlay, summary, (document, matted));
        let mut frames = expected_frames(overlay, expectations, total);
        if let Some(summary) = summary
            && !summary.problem_frames.is_empty()
        {
            frames = summary.problem_frames.clone();
        }
        let Some([start_micros, end_micros]) = micros(&frames, expectations.output_fps) else {
            continue;
        };
        let range = ReviewedRange {
            start_micros,
            end_micros,
            result,
            what: overlay_name(document, overlay.kind, &path),
            clips: path,
            reason: reviewed_range_text(&reason, MAX_REVIEWED_RANGE_TEXT),
        };
        let plain = overlay.kind == OverlayKind::Caption
            && overlay.through.is_empty()
            && result == ReviewRowResult::Pass;
        if plain {
            captions.push(range);
        } else {
            ranges.push(range);
        }
    }
    ranges.extend(together(captions));
    ReviewedRange::listed(ranges)
}

/// Join captions that follow one another without a gap.
fn together(mut captions: Vec<ReviewedRange>) -> Vec<ReviewedRange> {
    captions.sort_by_key(|range| range.start_micros);
    let mut joined: Vec<(ReviewedRange, usize)> = Vec::new();
    for caption in captions {
        match joined.last_mut() {
            Some((last, count)) if caption.start_micros <= last.end_micros => {
                last.end_micros = last.end_micros.max(caption.end_micros);
                *count += 1;
                last.what = format!("{count} captions");
                last.clips.clear();
            }
            _ => joined.push((caption, 1)),
        }
    }
    joined.into_iter().map(|(range, _)| range).collect()
}

fn verdict(
    report: &OverlayVerificationReport,
    overlay: &ReviewOverlay,
    summary: Option<&OverlayElementSummary>,
    (document, matted): (&Document, bool),
) -> (ReviewRowResult, String) {
    let about: Vec<_> = (report.findings.iter())
        .filter(|it| it.element == Some(overlay.element) && it.through == overlay.through)
        .collect();
    match summary.map(|summary| summary.status) {
        Some(OverlayElementStatus::Passed) => (ReviewRowResult::Pass, String::new()),
        Some(OverlayElementStatus::Failed) => {
            let reason = (about.iter())
                .find_map(|finding| defect(finding, document))
                .unwrap_or_else(|| "the export does not match it".into());
            (ReviewRowResult::Failed, reason)
        }
        Some(OverlayElementStatus::Unknown) => {
            let reason = (matted.then(|| OverlayUnknown::TrackMatte.words()))
                .or_else(|| unresolved(overlay))
                // Prefer a specific problem inside the cue even when
                // the boundary check reported uncertainty first.
                .or_else(|| {
                    about
                        .iter()
                        .find(|finding| {
                            finding.frame_index.is_some()
                                && matches!(
                                    finding.detail,
                                    OverlayFindingKind::UnmeasurableOverlay { .. }
                                )
                        })
                        .and_then(|finding| unmeasured(finding))
                })
                .or_else(|| about.iter().find_map(|finding| unmeasured(finding)))
                .unwrap_or("the export could not be compared with it");
            (ReviewRowResult::Unknown, reason.into())
        }
        None => (
            ReviewRowResult::Unknown,
            "the check stopped before it, because of another problem".into(),
        ),
    }
}

/// What is wrong, for a graphic the export has wrong.
fn defect(finding: &OverlayFinding, document: &Document) -> Option<String> {
    Some(match &finding.detail {
        OverlayFindingKind::CompositorReferenceMismatch {
            with_rms_tenths,
            without_rms_tenths,
            ..
        } if u32::from(*without_rms_tenths) * 2 < u32::from(*with_rms_tenths) => {
            "the export does not show it there".into()
        }
        OverlayFindingKind::CompositorReferenceMismatch { .. } => {
            "the export shows something else there".into()
        }
        OverlayFindingKind::UnexpectedOverlayOutsideCue { .. } => {
            "it is on screen before or after its time".into()
        }
        OverlayFindingKind::OutsideCueReferenceMismatch { .. } => {
            "the picture just before or after it is wrong".into()
        }
        OverlayFindingKind::HiddenUnderLayer { by, .. } => match clip_on_path(document, by) {
            Some(clip) => format!("it is hidden under {}", clip_name(document, clip)),
            None => "it is hidden under another layer".into(),
        },
        _ => return None,
    })
}

/// Why its place on the export is not known.
fn unresolved(overlay: &ReviewOverlay) -> Option<&'static str> {
    if let OverlayPixels::Unknown(reason) = overlay.pixels {
        return Some(reason.words());
    }
    (overlay.visible.iter()).find_map(|run| run.bounds.err().map(OverlayUnknown::words))
}

fn unmeasured(finding: &OverlayFinding) -> Option<&'static str> {
    Some(match finding.detail {
        OverlayFindingKind::UnmeasurableOverlay { .. } if finding.frame_index.is_some() => {
            "the picture differs too much to verify it"
        }
        OverlayFindingKind::UnmeasurableOverlay { .. } => {
            "it is too faint, too small or too covered to compare"
        }
        OverlayFindingKind::UnmeasurableBoundaryProbe { ref reason }
            if reason == super::UNCERTAIN_TIMING =>
        {
            super::UNCERTAIN_TIMING
        }
        OverlayFindingKind::UnmeasurableBoundaryProbe { .. } => {
            "it stands out too little just before or after its time"
        }
        OverlayFindingKind::StreamUnreadable { .. } => "the export could not be read there",
        _ => return None,
    })
}

fn micros(frames: &Range<u64>, fps: Rational) -> Option<[u64; 2]> {
    let at = |frame: u64| {
        let frame = TimeCode(i64::try_from(frame).ok()?);
        ExactMicros::frames(frame, fps).ok()
    };
    (!frames.is_empty()).then_some([at(frames.start)?.floor(), at(frames.end)?.ceil()])
}

/// A graphic by its kind, its words and the shots around it.
fn overlay_name(document: &Document, kind: OverlayKind, path: &[ClipId]) -> String {
    let kind = match kind {
        OverlayKind::Caption => "Caption",
        OverlayKind::Title => "Title",
        OverlayKind::Card => "Card",
    };
    let mut name = clip_on_path(document, path).map_or_else(
        || kind.to_owned(),
        |clip| format!("{kind} {}", clip_name(document, clip)),
    );
    let around = &path[..path.len().saturating_sub(1)];
    for depth in (1..=around.len()).rev() {
        if let Some(shot) = clip_on_path(document, &around[..depth]) {
            name = format!("{name} in {}", clip_name(document, shot));
        }
    }
    reviewed_range_text(&name, MAX_REVIEWED_RANGE_TEXT)
}

fn clip_name(document: &Document, clip: &Clip) -> String {
    let named = |name: &str| format!("“{}”", reviewed_range_text(name, NAME));
    match &clip.content {
        ClipContent::Title(title) => named(&title.text),
        ClipContent::Media | ClipContent::SampleAudio(_) | ClipContent::Freeze(_) => document
            .asset(clip.asset)
            .map_or_else(|| "a clip".into(), |asset| named(&asset.name)),
        ClipContent::Solid(_) => "a solid colour".into(),
        ClipContent::Adjustment => "an adjustment layer".into(),
        ClipContent::Composite(shot) => document
            .composite(*shot)
            .map_or_else(|| "a shot".into(), |shot| named(&shot.name)),
        ClipContent::Model(id) => document
            .model_asset(id.asset())
            .map_or_else(|| "a model".into(), |model| named(&model.title)),
        ClipContent::Particles(preset) => {
            format!("a particle layer ({})", preset.label().to_lowercase())
        }
        ClipContent::Shape(shape) => format!("a shape ({})", shape.label().to_lowercase()),
    }
}
