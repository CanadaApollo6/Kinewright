//! Clock evidence for changes of top-level picture in a motion review.
use super::{Document, TimeCode, TimelineVisualLayer, Value, json, visual_layers_at};
use kinewright_core::{ClipId, PictureTiming, picture_timing};
use kinewright_media::{TimelineSource, TransitionRenderParams};
use std::collections::BTreeSet;

const MAX_JOINS: usize = 16;

pub(super) fn video(source: TimelineSource, motion: bool) -> Value {
    let mut mark = json!({
        "clip_id":source.clip, "asset_id":source.asset, "source_frame":source.source_at,
    });
    if motion {
        mark["track_id"] = json!(source.track);
        if source.next != 0 {
            mark["blend_next"] = json!(source.next);
        }
    }
    mark
}

pub(super) struct Frame {
    at: i64,
    clips: Vec<ClipId>,
    source: Option<TimelineSource>,
    limitation: Option<&'static str>,
}

impl Frame {
    pub(super) fn new(at: TimeCode, layers: &[TimelineVisualLayer]) -> Self {
        let mut source = None;
        let limitation = match layers {
            [] => Some("gap_or_disabled"),
            [TimelineVisualLayer::Video(layer)] => {
                source = Some(layer.source);
                // The parent transform persists outside transitions. So does
                // the fade colour, which only contributes while fade_mix > 0.
                if layer.transition
                    != (TransitionRenderParams {
                        carrier: layer.transition.carrier,
                        fade_white: layer.transition.fade_white,
                        ..TransitionRenderParams::default()
                    })
                {
                    Some("transition")
                } else if layer.source.next != 0 {
                    Some("frame_blend")
                } else {
                    None
                }
            }
            [TimelineVisualLayer::Matted(_)] => Some("matte"),
            [_] => Some("generated_or_nested"),
            _ => Some("layered"),
        };
        Self {
            at: at.0,
            clips: layers.iter().map(TimelineVisualLayer::clip).collect(),
            source,
            limitation,
        }
    }

    fn belongs_to(&self, clip: ClipId) -> bool {
        self.limitation.is_none() && self.source.is_some_and(|s| s.clip == clip)
    }
}

pub(super) fn report(document: &Document, frames: &[Frame]) -> Value {
    // The predecessor identifies a cut on the very first picture. It is
    // outside the review, so it can never supply a picture to compare.
    let first = frames[0].at;
    let predecessor = (first > 0)
        .then(|| visual_layers_at(document, TimeCode(first - 1)).ok())
        .flatten()
        .filter(|layers| layers.len() <= 64)
        .map(|layers| Frame::new(TimeCode(first - 1), &layers));
    let start = if predecessor.is_some() {
        first
    } else {
        first + 1
    };
    let mut joins = Vec::new();
    let mut resume = None;
    for (index, incoming) in frames.iter().enumerate() {
        let previous = if index == 0 {
            predecessor.as_ref()
        } else {
            Some(&frames[index - 1])
        };
        let Some(outgoing) = previous else { continue };
        if outgoing.clips == incoming.clips {
            continue;
        }
        if joins.len() == MAX_JOINS {
            resume = Some(incoming.at);
            break;
        }
        let mut change = json!({"cut":incoming.at,"outgoing_reviewed":index>0});
        if let Some(source) = outgoing.source {
            change["outgoing"] = video(source, true);
        } else {
            change["outgoing_clips"] = json!(outgoing.clips);
        }
        if let Some(source) = incoming.source {
            change["incoming"] = video(source, true);
        } else {
            change["incoming_clips"] = json!(incoming.clips);
        }
        let (before, after) = frames.split_at(index);
        if let Err(problem) = measure(document, outgoing, before, after, &mut change) {
            change["limitation"] = json!(problem);
        }
        joins.push(change);
    }
    let end = resume.unwrap_or_else(|| frames.last().unwrap().at + 1);
    json!({"examined": start..end, "joins": joins, "truncated": resume.is_some()})
}

fn measure(
    document: &Document,
    outgoing: &Frame,
    before: &[Frame],
    after: &[Frame],
    change: &mut Value,
) -> Result<(), &'static str> {
    let incoming = &after[0];
    if let Some(problem) = outgoing.limitation.or(incoming.limitation) {
        return Err(problem);
    }
    let left = outgoing.source.ok_or("no_picture")?;
    let right = incoming.source.ok_or("no_picture")?;
    if left.track != right.track {
        return Err("different_tracks");
    }
    let a = document.clip(left.clip).ok_or("unknown_clip")?;
    let b = document.clip(right.clip).ok_or("unknown_clip")?;
    if left.timeline_end != b.timeline_start || b.timeline_start.0 != incoming.at {
        return Err("non_adjacent");
    }
    match picture_timing(document, a, b) {
        PictureTiming::NoSharedGroup => Err("no_shared_sync"),
        PictureTiming::MultipleGroups => Err("ambiguous_sync"),
        PictureTiming::Unavailable => Err("unsupported_timing"),
        PictureTiming::Measured {
            step_back_frames,
            sync_group,
            rate_conversion,
        } => {
            let mut clock = match sync_group {
                Some(id) => json!({"basis":"sync_group","sync_group_id":id}),
                None => json!({"basis":"recording"}),
            };
            clock["rate_conversion"] = json!(rate_conversion);
            change["clock"] = clock;
            change["step_back_frames"] = json!(step_back_frames);

            let start = before
                .iter()
                .rposition(|f| !f.belongs_to(a.id))
                .map_or(0, |i| i + 1);
            let end = after
                .iter()
                .position(|f| !f.belongs_to(b.id))
                .unwrap_or(after.len());
            let (first, again) = (&before[start..], &after[..end]);
            change["compare"] = comparison(first, again, step_back_frames);
            if sync_group.is_none() && !first.is_empty() {
                let shown = |frames: &[Frame]| {
                    frames
                        .iter()
                        .filter_map(|f| f.source.map(|s| s.source_at))
                        .collect::<BTreeSet<_>>()
                };
                change["shared_source_frames"] =
                    json!(shown(first).intersection(&shown(again)).collect::<Vec<_>>());
            }
            Ok(())
        }
    }
}

fn comparison(first: &[Frame], again: &[Frame], step: i64) -> Value {
    let (Some(left), Some(right)) = (first.first(), again.last()) else {
        return Value::Null;
    };
    let cut = again[0].at;
    // Both t and t - step must be in the two contiguous reviewed runs.
    let start = cut.max(left.at.saturating_add(step));
    let end = (right.at + 1).min(cut.saturating_add(step));
    if start >= end {
        return Value::Null;
    }
    json!({"first":start-step..end-step,"again":start..end})
}

#[cfg(test)]
mod tests;
