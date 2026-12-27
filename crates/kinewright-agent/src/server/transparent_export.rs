//! Export one clip with its transparency.

use std::path::PathBuf;

use kinewright_core::{ClipId, IsolationNote, TimelineRevision};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, ExportJobRecord, ExportQueueError, KinewrightMcp, McpError, error_structured,
    error_text, export_queue_error_result, revision_conflict_text, success_structured,
};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    /// Exact branch revision whose immutable snapshot should be rendered.
    expected_revision: TimelineRevision,
    /// A clip on a video track, on the main timeline or in a composite shot.
    clip_id: ClipId,
    /// The folder to create, or an empty one. Its parent must exist.
    output_folder: PathBuf,
}

impl KinewrightMcp {
    pub(super) fn queue_transparent_export(
        &self,
        request: &Request,
    ) -> Result<CallToolResult, McpError> {
        let Some(queue) = &self.export_queue else {
            return Ok(error_text(
                "agent exports are unavailable because this MCP server has no export backend",
            ));
        };
        let (revision, document) = self.preview_snapshot()?;
        if request.expected_revision != revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let queued = queue.enqueue_transparent(&document, request.clip_id, &request.output_folder);
        let record = match queued {
            Ok(record) => record,
            Err(ExportQueueError::Isolation(error)) => {
                return Ok(error_structured(
                    error.to_string(),
                    json!({"code": error.code(), "clip": request.clip_id, "applied": false}),
                ));
            }
            Err(error) => return Ok(export_queue_error_result(error)),
        };
        let mut text = format!(
            "queued export job {} of clip {} at timeline revision {revision} to {}",
            record.id.0,
            request.clip_id,
            record.output_path.display(),
        );
        for note in notes(&record) {
            text.push('\n');
            text.push_str(&note.text());
        }
        Ok(success_structured(
            text,
            json!({"timeline_revision": revision, "job": record}),
        ))
    }
}

fn notes(record: &ExportJobRecord) -> &[IsolationNote] {
    (record.transparent.as_ref()).map_or(&[], |transparent| &transparent.notes)
}

/// The line `get_export_jobs` adds for a job's finished folder.
pub(super) fn job_line(job: &ExportJobRecord) -> Option<String> {
    let transparent = job.transparent.as_ref()?;
    let report = transparent.report.as_ref()?;
    Some(format!(
        "job {} clip={} files={} first={} size={}x{} bits={} alpha={} color={} empty_frames={} clipped_frames={}",
        job.id.0,
        transparent.clip,
        report.frames,
        report.first_file,
        report.width,
        report.height,
        report.bit_depth,
        report.alpha,
        report.color,
        report.empty_frames,
        report.clipped_frames,
    ))
}
