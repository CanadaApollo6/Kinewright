//! MO4: slow motion around one moment, planned for an agent, and the words
//! that describe a clip's changing speed.
use kinewright_core::{
    Clip, ClipContent, ClipId, Document, FrameSampling, Operation, RampRefusal, SpeedLine,
    SpeedPoint, TimeCode, TimelineRevision,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};

/// The most points one description lists.
const MAX_LISTED_POINTS: usize = 24;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// The clip to slow down. Clips linked to it follow.
    clip_id: ClipId,
    /// Timeline frame whose picture the slow part centres on. In a shot, the
    /// shot's own frame.
    moment: TimeCode,
    /// Speed of the slow part, where 100 is real time. 5 to 1000.
    slow_percent: u32,
    /// Frames the slow part lasts on the timeline.
    slow_frames: u32,
    /// Frames spent slowing down before it. 0 jumps straight there. Omitted,
    /// a third of a second.
    ramp_in_frames: Option<u32>,
    /// Frames spent speeding up after it. 0 jumps straight back. Omitted, a
    /// third of a second.
    ramp_out_frames: Option<u32>,
    /// Mix neighbouring frames in this clip instead of repeating them.
    #[serde(default)]
    blend: bool,
}

/// The planned edits, in the clip's own timeline.
pub(super) struct Planned {
    pub(super) operations: Vec<Operation>,
    /// The speed of the slow part, below zero where the clip plays backwards.
    pub(super) speed: i64,
    /// Where the picture that was at the moment is now.
    pub(super) moment: TimeCode,
    pub(super) slow: std::ops::Range<TimeCode>,
    /// The slow part with the ramps around it.
    pub(super) ramp: std::ops::Range<TimeCode>,
    pub(super) duration: (TimeCode, TimeCode),
    linked: Vec<ClipId>,
}

/// The clips that keep in step with `clip`: those linked to it that play at
/// the same time.
fn in_step(document: &Document, clip: &Clip) -> Result<Vec<ClipId>, String> {
    let span = |clip: &Clip| {
        let start = clip.timeline_start.0;
        let lasts = document.clip_duration(clip).map_or(0, |lasts| lasts.0);
        start..start.saturating_add(lasts)
    };
    let meets = |a: &Clip, b: &Clip| {
        let (a, b) = (span(a), span(b));
        a.start < b.end && b.start < a.end
    };
    let Some(link) = clip.link else {
        return Ok(Vec::new());
    };
    // SpeedLine follows recordings and shots. A linked graphic neither
    // changes speed nor introduces an ambiguous cut on the same track.
    let follows = |other: &&Clip| {
        other.link == Some(link)
            && other.id != clip.id
            && matches!(
                other.content,
                ClipContent::Media | ClipContent::Composite(_)
            )
    };
    let clips = || document.tracks.iter().flat_map(|track| &track.clips);
    let linked = clips()
        .filter(follows)
        .filter(|other| meets(clip, other))
        .collect::<Vec<_>>();
    let beside = (document.tracks.iter())
        .find(|track| track.clips.iter().any(|other| other.id == clip.id))
        .into_iter()
        .flat_map(|track| &track.clips)
        .filter(follows)
        .collect::<Vec<_>>();
    for member in &linked {
        if let Some(other) = beside.iter().find(|other| meets(member, other)) {
            return Err(format!(
                "Clip {} is linked to clips {} and {} at once. Split it at their cut or unlink it first.",
                member.id, clip.id, other.id
            ));
        }
    }
    Ok(linked.into_iter().map(|clip| clip.id).collect())
}

fn refusal(clip: ClipId, error: RampRefusal) -> String {
    match error {
        RampRefusal::OutsideClip => format!("Clip {clip} is not playing at that moment."),
        RampRefusal::AlreadyChanging => format!(
            "Clip {clip} already changes speed at that moment. Choose a stretch at one speed, or clear its speed with set_clip_speed."
        ),
        RampRefusal::TooEarly(frames) => format!(
            "The ramp needs {frames} more frames of clip {clip} before the moment. Shorten the ramp in or the slow part, or extend the start of the clip."
        ),
        RampRefusal::TooLate(frames) => format!(
            "The ramp needs {frames} more frames of clip {clip} after the moment. Shorten the ramp out or the slow part, or extend the end of the clip."
        ),
    }
}

/// Plan the ramp on `document`, opened at the clip's timeline.
pub(super) fn plan(document: &Document, request: &Request) -> Result<Planned, String> {
    let id = request.clip_id;
    let clip = document
        .clip(id)
        .ok_or_else(|| format!("Clip {id} does not exist."))?;
    if !(5..=1_000).contains(&request.slow_percent) {
        return Err("slow_percent must be from 5 to 1000.".to_owned());
    }
    if request.slow_frames == 0 {
        return Err("slow_frames must be at least 1.".to_owned());
    }
    let mut line = SpeedLine::of(document, clip).map_err(|error| error.to_string())?;
    let third = document.fps.numerator() / document.fps.denominator().max(1) / 3;
    let lengths = [
        request.ramp_in_frames.unwrap_or(third),
        request.slow_frames,
        request.ramp_out_frames.unwrap_or(third),
    ]
    .map(i64::from);
    let moment = TimeCode(request.moment.0.saturating_sub(clip.timeline_start.0));
    let now = line.speed_at(moment);
    let same = now.abs() == i64::from(request.slow_percent) * 100;
    if (0..line.duration().0).contains(&moment.0) && line.is_level_at(moment) && same {
        return Err(format!(
            "Clip {id} already plays at {} there.",
            percent(now)
        ));
    }
    let before = line.duration();
    let picture = line.frame_at(moment);
    let slow = line
        .ramp(moment, i64::from(request.slow_percent) * 100, lengths)
        .map_err(|error| refusal(id, error))?;
    if request.blend {
        line.set_sampling(FrameSampling::Blend);
    }
    let linked = in_step(document, clip)?;
    let operations = line
        .operations(document, id, &linked)
        .map_err(|error| error.to_string())?;
    let slowest = line
        .points()
        .find(|point| point.index == slow)
        .ok_or("The ramp could not be placed.")?;
    let start = slowest.at.0;
    let on_timeline = |at: i64| TimeCode(clip.timeline_start.0 + at);
    // Fast clips skip frames, so take the nearest one that shows.
    let middle = (start..start + lengths[1])
        .min_by_key(|at| {
            let off = line.frame_at(TimeCode(*at)).0.abs_diff(picture.0);
            (off, at.abs_diff(start + lengths[1] / 2))
        })
        .unwrap_or(start);
    Ok(Planned {
        operations,
        speed: slowest.after,
        moment: on_timeline(middle),
        slow: on_timeline(start)..on_timeline(start + lengths[1]),
        ramp: on_timeline(start - lengths[0])..on_timeline(start + lengths[1] + lengths[2]),
        duration: (before, line.remap().duration),
        linked,
    })
}

impl KinewrightMcp {
    pub(super) fn plan_speed_ramp(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let id = request.clip_id;
        let opened = document
            .timeline_of_clip(id)
            .and_then(|shot| Some((shot, document.opened_at(shot)?)));
        let Some((shot, opened)) = opened else {
            return Ok(error_text(format!("Clip {id} does not exist.")));
        };
        let planned = match plan(&opened, request) {
            Ok(planned) => planned,
            Err(error) => return Ok(error_text(error)),
        };
        let operations = planned
            .operations
            .into_iter()
            .map(|operation| operation.inside(shot))
            .collect::<Vec<_>>();
        let shown = json!(operations);
        let prepared = match self.prepare_operations(revision, &document, operations) {
            Ok(prepared) => prepared,
            Err(error) => return Ok(error_text(error)),
        };
        let (was, now) = planned.duration;
        Ok(success_structured(
            format!(
                "Prepared clip {id} at {} from frame {} to {}. The picture from frame {} is now at frame {}, and the clip lasts {now} frames instead of {was}. Its sound is muted. Review plan {} before committing.",
                percent(planned.speed),
                planned.slow.start,
                planned.slow.end,
                request.moment,
                planned.moment,
                prepared.id
            ),
            json!({
                "timeline_revision": revision,
                "applied": false,
                "clip_id": id,
                "composite": shot,
                "linked_clip_ids": planned.linked,
                "moment": {"was": request.moment, "now": planned.moment},
                "slow": {"start": planned.slow.start, "end_exclusive": planned.slow.end},
                "ramp": {"start": planned.ramp.start, "end_exclusive": planned.ramp.end},
                "duration": {"was": was, "now": now},
                "sound": "muted",
                "operations": shown,
                "prepared_edit_plan": {"plan_id": prepared.id, "expected_revision": revision, "preview": prepared.preview}
            }),
        ))
    }
}

/// A speed in hundredths of a percent, in words.
fn percent(speed: i64) -> String {
    let (whole, part) = (speed / 100, (speed % 100).abs());
    let sign = if speed < 0 && whole == 0 { "-" } else { "" };
    if part == 0 {
        format!("{sign}{whole}%")
    } else {
        format!("{sign}{whole}.{part:02}%")
    }
}

/// A clip's changing speed in a line of text: the speed it opens at, then each
/// point as `frame:speed`, with both speeds where it jumps.
pub(crate) fn describe(document: &Document, clip: &Clip) -> String {
    let Ok(line) = SpeedLine::of(document, clip) else {
        return " speed=unknown".to_owned();
    };
    let points = line.points().collect::<Vec<SpeedPoint>>();
    let mut text = Vec::new();
    if points.first().is_none_or(|point| point.at > TimeCode::ZERO) {
        text.push(format!("0:{}", percent(line.speed_at(TimeCode::ZERO))));
    }
    for point in points.iter().take(MAX_LISTED_POINTS) {
        text.push(
            if point.before == point.after || point.at == TimeCode::ZERO {
                format!("{}:{}", point.at, percent(point.after))
            } else {
                format!(
                    "{}:{}>{}",
                    point.at,
                    percent(point.before),
                    percent(point.after)
                )
            },
        );
    }
    if let Some(more) = points.len().checked_sub(MAX_LISTED_POINTS + 1) {
        text.push(format!("{} more", more + 1));
    }
    let blend = if line.sampling() == FrameSampling::Blend {
        " blend_frames"
    } else {
        ""
    };
    format!(" speed=[{}]{blend} (audio muted)", text.join(","))
}
