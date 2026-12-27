//! Match a model's camera to lines in the picture, with a frame that shows it.
use base64::Engine as _;
use kinewright_core::{
    ClipId, Document, ModelCamera, Operation, RgbaImage, TimeCode, TimelineRevision, apply_batch,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use super::{
    BASE64, CallToolResult, ContentBlock, KinewrightMcp, McpError, encode_png, error_structured,
    error_text, revision_conflict_text, success_structured,
};

/// The longest side of the returned frame.
const PROOF_SIDE: u32 = 768;
const OUTLINE: Stroke = ([0, 0, 0], 2.0);
const LINE: Stroke = ([80, 220, 255], 0.9);

/// A colour and half a width in pixels.
type Stroke = ([u8; 3], f64);
type Segment = [[f64; 2]; 2];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// The model clip to match.
    clip_id: ClipId,
    /// Timeline frame the lines were read from. In a shot, the shot's own
    /// frame.
    at: TimeCode,
    /// Two pairs of lines. The two lines of a pair follow parallel edges of
    /// one flat surface, and the pairs run at right angles on it. Each line is
    /// its two ends as [x, y] in pixels of that timeline from the top left.
    pairs: [[Segment; 2]; 2],
    /// Optical centre as [x, y] in the same pixels, inside the frame or not.
    /// Omitted, the centre of the one picture below the model.
    center: Option<[f64; 2]>,
}

impl KinewrightMcp {
    pub(super) fn plan_camera_match(&self, request: &Request) -> Result<CallToolResult, McpError> {
        if self.host_scoped {
            let reason = kinewright_project::operation_history::Error::StudioModelsUnsupported;
            return Ok(error_text(format!("root_refused: {reason}")));
        }
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let id = request.clip_id;
        let timeline = document.timeline_of_clip(id);
        if let Some(endpoint) = &self.task_endpoint {
            // Check the requested target before giving the caller any information
            // about the clip or its picture. Only the private policy copy is edited.
            let target = Operation::SetModelCamera {
                clip: id,
                camera: None,
            }
            .inside(timeline.unwrap_or(kinewright_core::MAIN_TIMELINE));
            if let Err(reason) = endpoint.validate_batch(&document, &[target]) {
                return Ok(error_text(reason));
            }
        }
        let Some((shot, opened)) =
            timeline.and_then(|shot| Some((shot, document.opened_at(shot)?)))
        else {
            return Ok(error_text(format!("Clip {id} does not exist.")));
        };
        let Some(identity) = self.analysis.visual_cache_identity() else {
            return Ok(media_inactive());
        };
        let solved = match kinewright_media::match_model_camera(
            &opened,
            id,
            request.at,
            request.center,
            request.pairs,
        ) {
            Ok(solved) => solved,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let edit = Operation::SetModelCamera {
            clip: id,
            camera: Some(ModelCamera::Matched(solved.camera)),
        };
        let operations = [edit.inside(shot)];
        if let Err(error) = self.validate_task_edit(revision, &document, &operations) {
            return Ok(error_text(error.to_string()));
        }
        let mut proposed = Document::clone(&document);
        if let Err(error) = apply_batch(&mut proposed, &operations) {
            return Ok(error_text(error.to_string()));
        }
        let (image, lines) = match self.camera_proof(&proposed, request) {
            Ok(proof) => proof,
            Err(refusal) => return Ok(refusal),
        };
        let png = encode_png(&image)?;

        // Rendering takes a while, and the answer is about one moment.
        let (current, document) = self.snapshot()?;
        if current != revision {
            return Ok(revision_conflict_text(revision, current));
        }
        if self.analysis.visual_cache_identity() != Some(identity) {
            return Ok(media_inactive());
        }
        if let Err(error) = self.validate_task_edit(revision, &document, &operations) {
            return Ok(error_text(error.to_string()));
        }
        let mut result = success_structured(
            format!(
                "Matched clip {id} at frame {}. The lines miss by {:.2} pixels, and {lines} grid lines show on the {}x{} frame. Nothing is applied. If the grid lies on the surface, pass operations to prepare_edit_plan.",
                request.at, solved.line_error_px, image.width, image.height
            ),
            json!({
                "timeline_revision": revision,
                "applied": false,
                "clip_id": id,
                "composite": shot,
                "at": request.at,
                "camera": solved.camera,
                "line_error_px": solved.line_error_px,
                "lens_sensitivity": solved.lens_sensitivity,
                "normal_sensitivity_deg": solved.normal_sensitivity_deg,
                "grid_lines": lines,
                "operations": operations,
            }),
        );
        result
            .content
            .push(ContentBlock::image(BASE64.encode(png), "image/png"));
        Ok(result)
    }

    /// The frame `proposed` shows, under the grid of the camera saved in it.
    fn camera_proof(
        &self,
        proposed: &Document,
        request: &Request,
    ) -> Result<(RgbaImage, usize), CallToolResult> {
        let id = request.clip_id;
        let shown = proposed
            .timeline_of_clip(id)
            .and_then(|shot| proposed.opened_at(shot))
            .ok_or_else(|| error_text(format!("Clip {id} does not exist.")))?;
        let saved = shown.clip(id).and_then(|clip| clip.content.model_camera());
        let Some(ModelCamera::Matched(camera)) = saved.cloned() else {
            return Err(error_text(format!("Clip {id} has no matched camera.")));
        };
        let refusal = |error: kinewright_core::MediaError| error_text(error.to_string());
        let grid =
            kinewright_media::model_camera_grid(&shown, id, request.at, camera).map_err(refusal)?;
        if grid.is_empty() {
            return Err(error_text("The grid is outside the picture."));
        }
        if let Some(error) = self.document_availability_error(&shown, "camera match") {
            return Err(error);
        }
        let size = shown.resolution;
        let Some(width) = proof_width(size) else {
            return Err(error_text("This frame is too narrow for a camera grid."));
        };
        let mut image = self
            .analysis
            .thumbnail_for_document(Arc::new(shown), request.at, width)
            .map_err(refusal)?;
        draw(&mut image, size, &grid);
        Ok((image, grid.len()))
    }
}

fn media_inactive() -> CallToolResult {
    let message = "Matching a camera requires a local project with active media access.";
    error_structured(
        format!("plan_camera_match rejected: {message}"),
        json!({"code":"media_unavailable", "message":message, "applied":false}),
    )
}

/// Return None if even a one-pixel-wide thumbnail would exceed the height limit.
pub(super) fn proof_width((width, height): (u32, u32)) -> Option<u32> {
    let longest = u64::from(width.max(height)).max(1);
    let side = u64::from(PROOF_SIDE).min(longest);
    u32::try_from(u64::from(width) * side / longest)
        .ok()
        .filter(|&w| w > 0)
}

/// Draw `grid`, in pixels of a `size` frame, over that frame at any scale.
pub(super) fn draw(image: &mut RgbaImage, size: (u32, u32), grid: &[Segment]) {
    let scale = [
        f64::from(image.width) / f64::from(size.0),
        f64::from(image.height) / f64::from(size.1),
    ];
    let grid: Vec<Segment> = grid
        .iter()
        .map(|line| line.map(|[x, y]| [x * scale[0], y * scale[1]]))
        .collect();
    // Every outline goes first, so none covers a line it crosses.
    for look in [OUTLINE, LINE] {
        for line in &grid {
            stroke(image, *line, look);
        }
    }
}

/// Blend `line` into every pixel it touches, by how many of 16 points in the
/// pixel it covers.
fn stroke(image: &mut RgbaImage, [a, b]: Segment, (color, half): Stroke) {
    let near = half + 1.0;
    let [low, high] = [f64::min, f64::max].map(|pick| [0, 1].map(|axis| pick(a[axis], b[axis])));
    let outside = |axis: usize, at: f64| at < low[axis] - near || at > high[axis] + near;
    let along = [b[0] - a[0], b[1] - a[1]];
    let length = along[0].mul_add(along[0], along[1] * along[1]);
    let away = |x: f64, y: f64| {
        let from = [x - a[0], y - a[1]];
        let t = if length > 0.0 {
            (from[0].mul_add(along[0], from[1] * along[1]) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (from[0] - t * along[0]).hypot(from[1] - t * along[1])
    };
    let Some(row) = usize::try_from(image.width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .filter(|row| *row > 0)
    else {
        return;
    };
    for (y, pixels) in (0_u32..).zip(image.pixels.chunks_exact_mut(row)) {
        let y = f64::from(y);
        if outside(1, y + 0.5) {
            continue;
        }
        for (x, pixel) in (0_u32..).zip(pixels.as_chunks_mut::<4>().0) {
            let x = f64::from(x);
            if outside(0, x + 0.5) || away(x + 0.5, y + 0.5) > near {
                continue;
            }
            let covered = (0_u8..16)
                .filter(|point| {
                    let part = |step: u8| f64::from(step).mul_add(0.25, 0.125);
                    away(x + part(point % 4), y + part(point / 4)) <= half
                })
                .count();
            if covered == 0 {
                continue;
            }
            // Composite the ink over straight-alpha pixels, including
            // transparent areas of a shot.
            let covered = u32::try_from(covered).unwrap_or(16);
            let ink_weight = covered * 255;
            let background = (16 - covered) * u32::from(pixel[3]);
            let alpha = ink_weight + background;
            for (value, ink) in pixel.iter_mut().zip(color) {
                let mixed = u32::from(*value) * background + u32::from(ink) * ink_weight;
                *value = u8::try_from((mixed + alpha / 2) / alpha).unwrap_or(u8::MAX);
            }
            pixel[3] = u8::try_from((alpha + 8) / 16).unwrap_or(u8::MAX);
        }
    }
}
