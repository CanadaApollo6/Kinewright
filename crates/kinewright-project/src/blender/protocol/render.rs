//! Render engine choices, request encoding, and completion parsing.

use super::{
    SceneInfo,
    limits::{
        MAX_DIMENSION, MAX_NAME_BYTES, MAX_PIXELS, MAX_RENDER_FRAMES, MAX_SAMPLES, check_wire_size,
        validate_frame_bounds, validate_text,
    },
    scene::validate_scene_for_render,
};
use serde::{Deserialize, Serialize};

/// Canonical inspect request sent to the Blender driver.
pub const INSPECT_REQUEST: &[u8] = br#"{"action":"inspect","scripts":false}"#;

/// Render engine supported by the Blender driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// EEVEE renderer (GPU).
    Eevee,
    /// Cycles renderer on CPU.
    CyclesCpu,
    /// Cycles renderer on a supported GPU device.
    CyclesGpu,
}

/// Host-selected settings for a Blender still or clip render.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderSettings {
    /// Exact camera name from the inspected scene.
    pub camera: String,
    /// Inclusive signed Blender start frame.
    pub start: i32,
    /// Inclusive signed Blender end frame.
    pub end: i32,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Target render engine.
    pub engine: Engine,
    /// Render sample count.
    pub samples: u32,
}

#[derive(Serialize)]
struct RenderRequestWire<'a> {
    action: &'static str,
    scripts: bool,
    camera: &'a str,
    start: i32,
    end: i32,
    width: u32,
    height: u32,
    engine: Engine,
    samples: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionReply {
    frames: u32,
    blocked: bool,
}

impl RenderSettings {
    /// Return the inclusive frame count, or `0` if `start > end` or the count
    /// overflows `u32` (such as `i32::MIN..=i32::MAX`).
    #[must_use]
    pub const fn count(&self) -> u32 {
        if self.start > self.end {
            return 0;
        }
        match self.end.abs_diff(self.start).checked_add(1) {
            Some(count) => count,
            None => 0,
        }
    }

    pub(super) fn validate_bounds(&self) -> Result<(), String> {
        validate_text(&self.camera, MAX_NAME_BYTES, "camera name")?;
        validate_frame_bounds(self.start, self.end, "render")?;
        let count = self.count();
        if count == 0 || count > MAX_RENDER_FRAMES {
            return Err(format!(
                "render frame count must be between 1 and {MAX_RENDER_FRAMES}"
            ));
        }
        if !(1..=MAX_DIMENSION).contains(&self.width) || !(1..=MAX_DIMENSION).contains(&self.height)
        {
            return Err(format!(
                "render width and height must each be between 1 and {MAX_DIMENSION}"
            ));
        }
        if u64::from(self.width) * u64::from(self.height) > MAX_PIXELS {
            return Err(format!("render resolution exceeds {MAX_PIXELS} pixels"));
        }
        if !(1..=MAX_SAMPLES).contains(&self.samples) {
            return Err(format!(
                "render samples must be between 1 and {MAX_SAMPLES}"
            ));
        }
        Ok(())
    }

    /// Validate these render settings against the driver limits and inspected
    /// scene metadata.
    ///
    /// # Errors
    /// Returns a short message if the scene is unsupported, has unpacked
    /// resources or invalid frame rate, the chosen camera is not listed, or
    /// any render bound is violated.
    pub fn validate(&self, scene: &SceneInfo) -> Result<(), String> {
        validate_scene_for_render(scene)?;
        self.validate_bounds()?;
        if self.start < scene.start || self.end > scene.end {
            return Err("render frame range must stay within the inspected scene range".to_owned());
        }
        if !scene.cameras.iter().any(|camera| camera == &self.camera) {
            return Err(format!(
                "camera {:?} is not in the inspected scene",
                self.camera
            ));
        }
        Ok(())
    }

    /// Validate and encode the driver JSON request for remaining frames after
    /// `completed` frames have already been rendered.
    ///
    /// The `scripts` flag is taken solely from the caller's explicit
    /// authorization and never from `scene.scripts` or `scene.blocked`.
    ///
    /// # Errors
    /// Returns a short message if validation fails, `completed >= count()`, or
    /// serialization fails.
    pub fn request(
        &self,
        scene: &SceneInfo,
        scripts: bool,
        completed: u32,
    ) -> Result<Vec<u8>, String> {
        self.validate(scene)?;
        let total = self.count();
        if completed >= total {
            return Err(format!(
                "completed frames ({completed}) must be less than total frames ({total})"
            ));
        }
        let remaining_start = i32::try_from(i64::from(self.start) + i64::from(completed))
            .map_err(|_| "resumed start frame overflows i32".to_owned())?;
        let wire = RenderRequestWire {
            action: "render",
            scripts,
            camera: &self.camera,
            start: remaining_start,
            end: self.end,
            width: self.width,
            height: self.height,
            engine: self.engine,
            samples: self.samples,
        };
        serde_json::to_vec(&wire).map_err(|err| format!("failed to encode render request: {err}"))
    }
}

/// Parse and validate a render completion JSON reply against the expected frame
/// count, returning whether Blender reported blocked auto-execution.
///
/// # Errors
/// Returns a short message if `expected` is out of bounds, the reply is empty
/// or exceeds 65,536 bytes, is malformed or contains unknown fields, or does
/// not match `expected` frames exactly.
pub fn parse_completion(bytes: &[u8], expected: u32) -> Result<bool, String> {
    if !(1..=MAX_RENDER_FRAMES).contains(&expected) {
        return Err(format!(
            "expected frame count must be between 1 and {MAX_RENDER_FRAMES}"
        ));
    }
    check_wire_size(bytes, "completion reply")?;
    let reply: CompletionReply = serde_json::from_slice(bytes)
        .map_err(|err| format!("invalid completion reply JSON: {err}"))?;
    if reply.frames != expected {
        return Err(format!(
            "completion reported {} frames, expected {expected}",
            reply.frames
        ));
    }
    Ok(reply.blocked)
}
