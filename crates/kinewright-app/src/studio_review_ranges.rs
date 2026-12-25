//! What an output review looked at, at a glance, and the way from a problem to
//! the layer that has it.
use std::collections::BTreeMap;

use eframe::egui;
use kinewright_core::{
    ClipContent, ClipId, CompositeId, Document, TimeCode,
    output_review::{RequiredReviewRow, ReviewRowResult, ReviewedRange},
};
use kinewright_project::review_job::{
    ReviewCheckpoint, ReviewChecks, ReviewFinding, ReviewPhase, ReviewReceipt,
};

use crate::{
    app::{KinewrightApp, MaterialTab},
    theme::{color, space},
};

const STRIP_HEIGHT: f32 = 10.0;
const LANE_LABEL: f32 = 60.0;

/// A moment of the export and the clips on the way to the layer it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewPlace {
    pub(crate) start_micros: u64,
    pub(crate) clips: Vec<ClipId>,
}

impl ReviewPlace {
    fn of_finding(finding: &ReviewFinding) -> Option<Self> {
        Some(Self {
            start_micros: finding.output.as_ref()?.start_micros,
            clips: finding.clips.clone(),
        })
    }
}

/// The ranges the checks of a running or paused review recorded.
pub(crate) fn of_phase(phase: &ReviewPhase) -> Vec<(RequiredReviewRow, &ReviewedRange)> {
    let checks: &ReviewChecks = match phase {
        ReviewPhase::Checking(checks)
        | ReviewPhase::ReadyToSeal { checks, .. }
        | ReviewPhase::Paused {
            checkpoint: ReviewCheckpoint::Checking(checks),
            ..
        } => checks,
        _ => return Vec::new(),
    };
    (checks.rows.iter())
        .flat_map(|(row, check)| check.ranges.iter().map(|range| (*row, range)))
        .collect()
}

pub(crate) fn of_receipt(receipt: &ReviewReceipt) -> Vec<(RequiredReviewRow, &ReviewedRange)> {
    (receipt.ranges.iter())
        .flat_map(|(row, ranges)| ranges.iter().map(|range| (*row, range)))
        .collect()
}

/// A finding that stopped the seal, with the way to it when it has one.
pub(crate) fn show_finding(ui: &mut egui::Ui, finding: &ReviewFinding) -> Option<ReviewPlace> {
    let place = ReviewPlace::of_finding(finding);
    let Some(place) = place else {
        ui.label(format!("· {}", finding.note));
        return None;
    };
    let mut wanted = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "· {} · {}",
            clock(place.start_micros),
            finding.note
        ));
        if show_button(ui) {
            wanted = Some(place);
        }
    });
    wanted
}

/// The lanes, the count of each result and the list behind them.
pub(crate) fn show_ranges(
    ui: &mut egui::Ui,
    ranges: &[(RequiredReviewRow, &ReviewedRange)],
) -> Option<ReviewPlace> {
    if ranges.is_empty() {
        return None;
    }
    ui.add_space(space::ONE);
    let end = ranges.iter().map(|(_, range)| range.end_micros).max();
    ui.label(format!(
        "Looked at in the export, 0:00.0 to {}",
        clock(end.unwrap_or(0))
    ));
    lanes(ui, ranges);
    ui.horizontal_wrapped(|ui| {
        for (result, count) in counts(ranges) {
            ui.colored_label(tint(result), format!("{count} {}", word(result)));
        }
    });
    let mut wanted = None;
    ui.collapsing("All checked and skipped parts", |ui| {
        let mut ordered: Vec<_> = ranges.iter().map(|(_, range)| *range).collect();
        ordered.sort_by_key(|range| (rank(range.result), range.start_micros));
        for range in ordered {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} to {}",
                    clock(range.start_micros),
                    clock(range.end_micros)
                ));
                ui.colored_label(tint(range.result), word(range.result));
                ui.label(line(range));
                if !range.clips.is_empty() && show_button(ui) {
                    wanted = Some(ReviewPlace {
                        start_micros: range.start_micros,
                        clips: range.clips.clone(),
                    });
                }
            });
        }
    });
    wanted
}

fn show_button(ui: &mut egui::Ui) -> bool {
    ui.small_button("Show")
        .on_hover_text("Go to this time in the editor and select the layer")
        .clicked()
}

fn line(range: &ReviewedRange) -> String {
    if range.reason.is_empty() {
        range.what.clone()
    } else {
        format!("{}: {}", range.what, range.reason)
    }
}

/// One lane for each check, from the start of the export to the last range of
/// any of them. In a lane a worse result is drawn over a better one, so
/// nothing hides a problem.
fn lanes(ui: &mut egui::Ui, ranges: &[(RequiredReviewRow, &ReviewedRange)]) {
    let end = (ranges.iter().map(|(_, range)| range.end_micros))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut lanes: BTreeMap<RequiredReviewRow, Vec<&ReviewedRange>> = BTreeMap::new();
    for (row, range) in ranges {
        lanes.entry(*row).or_default().push(range);
    }
    for (row, mut ranges) in lanes {
        ranges.sort_by_key(|range| std::cmp::Reverse(rank(range.result)));
        ui.horizontal(|ui| {
            let label = egui::vec2(LANE_LABEL, ui.spacing().interact_size.y);
            let left = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(label, left, |ui| {
                ui.set_min_width(LANE_LABEL);
                ui.label(lane_name(row));
            });
            lane(ui, &ranges, end);
        });
    }
}

fn lane(ui: &mut egui::Ui, ranges: &[&ReviewedRange], end: u64) {
    let size = egui::vec2(ui.available_width(), STRIP_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 2.0, color::SURFACE_RAISED);
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a position on screen"
    )]
    let x = |micros: u64| rect.left() + rect.width() * (micros as f64 / end as f64) as f32;
    for range in ranges {
        let (left, right) = (x(range.start_micros), x(range.end_micros));
        let part = egui::Rect::from_x_y_ranges(left..=right.max(left + 2.0), rect.y_range());
        ui.painter().rect_filled(part, 0.0, tint(range.result));
    }
}

const fn lane_name(row: RequiredReviewRow) -> &'static str {
    match row {
        RequiredReviewRow::OverlayVerification => "Graphics",
        RequiredReviewRow::TechnicalDefectScan => "Picture",
        _ => "Other",
    }
}

/// How many ranges have each result, worst first.
fn counts(ranges: &[(RequiredReviewRow, &ReviewedRange)]) -> Vec<(ReviewRowResult, usize)> {
    let mut counts: BTreeMap<u8, (ReviewRowResult, usize)> = BTreeMap::new();
    for (_, range) in ranges {
        let count = counts.entry(rank(range.result));
        count.or_insert((range.result, 0)).1 += 1;
    }
    counts.into_values().collect()
}

const fn rank(result: ReviewRowResult) -> u8 {
    match result {
        ReviewRowResult::Failed => 0,
        ReviewRowResult::Unknown => 1,
        ReviewRowResult::Pass => 2,
        ReviewRowResult::Unrun => 3,
    }
}

const fn word(result: ReviewRowResult) -> &'static str {
    match result {
        ReviewRowResult::Failed => "wrong",
        ReviewRowResult::Unknown => "could not be checked",
        ReviewRowResult::Pass => "checked",
        ReviewRowResult::Unrun => "left to the visual review",
    }
}

const fn tint(result: ReviewRowResult) -> egui::Color32 {
    match result {
        ReviewRowResult::Failed => color::STATUS_DANGER,
        ReviewRowResult::Unknown => color::STATUS_WARNING,
        ReviewRowResult::Pass => color::STATUS_SUCCESS,
        ReviewRowResult::Unrun => color::TEXT_MUTED,
    }
}

fn clock(micros: u64) -> String {
    let tenths = micros / 100_000;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// The project frame an export time falls on. Range starts are rounded down to
/// a microsecond, so round up to the frame they came from.
fn project_frame(document: &Document, micros: u64) -> TimeCode {
    let frames = u128::from(micros) * u128::from(document.fps.numerator());
    let scale = 1_000_000 * u128::from(document.fps.denominator().max(1));
    TimeCode(i64::try_from(frames.div_ceil(scale)).unwrap_or(i64::MAX))
}

/// The shots to open to reach the last clip of `path`, if each clip is still
/// where the review saw it.
fn shots_to(document: &Document, path: &[ClipId]) -> Option<Vec<CompositeId>> {
    let mut tracks = &document.tracks;
    let mut shots = Vec::new();
    for (depth, id) in path.iter().enumerate() {
        let clip = (tracks.iter())
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == *id)?;
        if depth + 1 < path.len() {
            let ClipContent::Composite(shot) = clip.content else {
                return None;
            };
            tracks = &document.composite(shot)?.tracks;
            shots.push(shot);
        }
    }
    Some(shots)
}

impl KinewrightApp {
    /// Go from a review to the editor: the time of the export, the clip on the
    /// main timeline, and inside its shot the layer. Where that layer has gone
    /// from the working edit, stay and say so.
    pub(crate) fn show_review_place(&mut self, place: &ReviewPlace) -> Result<(), String> {
        let main = std::sync::Arc::clone(&self.focused().document);
        if shots_to(&main, &place.clips).is_none() {
            return Err(format!(
                "The working edit no longer has that layer. It was at {}.",
                clock(place.start_micros)
            ));
        }
        if self.focused().studio.selection.is_some()
            || self.focused().studio.mode == crate::studio::Mode::Studio
        {
            self.enter_editor_from_studio();
        }
        self.leave_shots();
        self.show_material_strip = true;
        self.material_tab = MaterialTab::Timeline;
        let mut at = project_frame(&main, place.start_micros);
        // An edit since the review may have moved the clip away from there.
        if let Some(clip) = place.clips.first().and_then(|first| main.clip(*first))
            && let Ok(duration) = main.clip_duration(clip)
        {
            let end = TimeCode(clip.timeline_start.0.saturating_add(duration.0));
            if !(clip.timeline_start..end).contains(&at) {
                at = clip.timeline_start;
            }
        }
        self.seek_to(at);
        if !place.clips.is_empty() {
            self.reveal_clip(&place.clips);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
