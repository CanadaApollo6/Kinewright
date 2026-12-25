//! Copy, cut and paste for an agent, as one prepared plan.
use std::collections::{BTreeMap, BTreeSet};

use kinewright_core::{
    ClipId, CompositeId, CopiedClips, Document, Operation, ThreePointMode, TimeCode,
    TimelineRevision, apply_batch,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// Clip ids from one timeline. List linked picture and sound together.
    clips: Vec<ClipId>,
    /// Frame where the earliest copy starts, on the destination timeline.
    at: TimeCode,
    /// Destination shot id, or 0 for the main timeline. Omit to stay on the clips' own timeline.
    to_composite: Option<CompositeId>,
    #[serde(default = "overwrite")]
    mode: ThreePointMode,
    /// Remove the originals too, which moves the clips.
    #[serde(default)]
    cut: bool,
}

const fn overwrite() -> ThreePointMode {
    ThreePointMode::Overwrite
}

/// A planned paste, with what it does to clips already there.
pub(super) struct Planned {
    pub(super) operations: Vec<Operation>,
    destination: CompositeId,
    clips: Vec<ClipId>,
    new_tracks: Vec<kinewright_core::TrackId>,
    duration: TimeCode,
    replaced: Vec<ClipId>,
    shortened: Vec<ClipId>,
}

pub(super) fn plan(document: &Document, request: &Request) -> Result<Planned, String> {
    let clips: BTreeSet<ClipId> = request.clips.iter().copied().collect();
    let first = clips.first().ok_or("List at least one clip to copy.")?;
    let source = document
        .timeline_of_clip(*first)
        .ok_or_else(|| format!("Clip {first} does not exist."))?;
    let destination = request.to_composite.unwrap_or(source);
    let open = |timeline| {
        document
            .opened_at(timeline)
            .ok_or_else(|| format!("Composite shot {timeline} does not exist."))
    };
    let copied = CopiedClips::copy(&open(source)?, &clips).map_err(|error| error.to_string())?;
    let view = open(destination)?;
    let mut paste = copied
        .paste(&view, request.at, request.mode)
        .map_err(|error| error.to_string())?;
    let stays = source == destination;
    if request.cut && stays {
        paste = paste.removing(&clips);
    }
    // An insert covers nothing: what is there moves away.
    let covered = match request.mode {
        ThreePointMode::Overwrite => paste.overlaps(&view).map_err(|error| error.to_string())?,
        ThreePointMode::Insert => BTreeMap::new(),
    };
    let mut operations: Vec<Operation> = if request.cut && !stays {
        clips
            .iter()
            .map(|clip| Operation::DeleteClip { clip: *clip }.inside(source))
            .collect()
    } else {
        Vec::new()
    };
    operations.extend(
        paste
            .operations
            .into_iter()
            .map(|operation| operation.inside(destination)),
    );
    let mut after = document.clone();
    apply_batch(&mut after, &operations).map_err(|error| error.to_string())?;
    let after = after
        .opened_at(destination)
        .ok_or("The destination no longer exists.")?;
    let (mut replaced, mut shortened) = (Vec::new(), Vec::new());
    for clip in view.tracks.iter().flat_map(|track| &track.clips) {
        if request.cut && clips.contains(&clip.id) {
            continue;
        }
        let duration = view
            .clip_duration(clip)
            .map_err(|error| error.to_string())?;
        let whole = covered.get(&clip.id).is_some_and(|ranges| {
            ranges.iter().any(|range| {
                let start = clip.timeline_start;
                range.start <= start && duration.0 <= range.end.0 - start.0
            })
        });
        // The end of a clip whose start is covered stays under a new id.
        if whole {
            replaced.push(clip.id);
        } else if after
            .clip(clip.id)
            .is_none_or(|kept| kept.source_range != clip.source_range)
        {
            shortened.push(clip.id);
        }
    }
    Ok(Planned {
        operations,
        destination,
        clips: paste.clips,
        new_tracks: paste.new_tracks,
        duration: paste.duration,
        replaced,
        shortened,
    })
}

impl KinewrightMcp {
    pub(super) fn plan_paste_clips(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let planned = match plan(&document, request) {
            Ok(planned) => planned,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, planned.operations) {
            Ok(prepared) => prepared,
            Err(error) => return Ok(error_text(error)),
        };
        let changed = match (planned.replaced.len(), planned.shortened.len()) {
            (0, 0) => String::new(),
            (gone, cut) => format!(" It replaces {gone} clip(s) and cuts into {cut} more."),
        };
        Ok(success_structured(
            format!(
                "Prepared a paste of {} clip(s) at frame {}.{changed} Review plan {} before committing.",
                planned.clips.len(),
                request.at,
                prepared.id
            ),
            json!({
                "timeline_revision": revision,
                "composite": planned.destination,
                "at": request.at,
                "duration": planned.duration,
                "clips": planned.clips,
                "new_tracks": planned.new_tracks,
                "replaced_clips": planned.replaced,
                "shortened_clips": planned.shortened,
                "prepared_edit_plan": {
                    "plan_id": prepared.id,
                    "expected_revision": revision,
                    "preview": prepared.preview
                }
            }),
        ))
    }
}
