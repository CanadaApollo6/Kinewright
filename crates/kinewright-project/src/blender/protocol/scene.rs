//! Scene inspection metadata returned by the Blender driver.

use super::limits::{
    MAX_CAMERAS, MAX_NAME_BYTES, MAX_UNPACKED, MAX_VIEW_BYTES, check_wire_size,
    validate_fps_reduced, validate_frame_bounds, validate_render_fps, validate_supported_view,
    validate_text, validate_unpacked_name,
};
use serde::{Deserialize, Deserializer, Serialize};

fn deserialize_required_option<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

/// Untrusted scene inspection result decoded from the Blender driver reply.
///
/// The `scripts` and `blocked` booleans are informational only and must never
/// be used as permission to enable script execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneInfo {
    /// Active scene name.
    pub scene: String,
    /// Sorted unique case-sensitive names of accessible scene cameras.
    pub cameras: Vec<String>,
    /// Active camera name when listed in `cameras`, or `None`.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub camera: Option<String>,
    /// Inclusive scene start frame.
    pub start: i32,
    /// Inclusive scene end frame.
    pub end: i32,
    /// Reduced positive frame-rate numerator.
    pub fps_num: u32,
    /// Reduced positive frame-rate denominator.
    pub fps_den: u32,
    /// Effective scene render width in pixels.
    pub width: u32,
    /// Effective scene render height in pixels.
    pub height: u32,
    /// Scene color management view transform name.
    pub view: String,
    /// Scene render engine classification: `"eevee"`, `"cycles"`, or
    /// `"unsupported"`.
    pub engine: String,
    /// Scene render sample count.
    pub samples: u32,
    /// Whether the scene references scripts or drivers (informational only).
    pub scripts: bool,
    /// Whether Blender blocked auto-execution during inspection (informational
    /// only).
    pub blocked: bool,
    /// External unpacked resource names without host paths.
    pub unpacked: Vec<String>,
}

impl SceneInfo {
    /// Parse and validate an untrusted inspect reply JSON payload.
    ///
    /// Sensible but non-renderable scene defaults (such as zero cameras,
    /// unpacked external resources, an `"unsupported"` engine, oversized
    /// defaults like width > 8,192, or out-of-range frame rates) are accepted
    /// so the caller can present them and refuse rendering cleanly.
    ///
    /// # Errors
    /// Returns a short message if the payload is empty, exceeds 65,536 bytes,
    /// is invalid JSON, contains unknown or malformed fields, contains control
    /// characters or host paths, or violates inspection bounds.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        check_wire_size(bytes, "inspect reply")?;
        let info: Self = serde_json::from_slice(bytes)
            .map_err(|err| format!("invalid inspect reply JSON: {err}"))?;
        info.validate_inspect()?;
        Ok(info)
    }

    fn validate_inspect(&self) -> Result<(), String> {
        validate_text(&self.scene, MAX_NAME_BYTES, "scene name")?;
        validate_text(&self.view, MAX_VIEW_BYTES, "colour view")?;
        if !matches!(self.engine.as_str(), "eevee" | "cycles" | "unsupported") {
            return Err(format!("invalid inspect engine: {}", self.engine));
        }

        if self.cameras.len() > MAX_CAMERAS {
            return Err(format!("too many cameras (max {MAX_CAMERAS})"));
        }
        for name in &self.cameras {
            validate_text(name, MAX_NAME_BYTES, "camera name")?;
        }
        for pair in self.cameras.windows(2) {
            if pair[0] >= pair[1] {
                return Err("scene cameras must be sorted and unique".to_owned());
            }
        }
        if let Some(ref active) = self.camera
            && self.cameras.binary_search(active).is_err()
        {
            return Err("active camera is not listed in scene cameras".to_owned());
        }

        validate_frame_bounds(self.start, self.end, "scene")?;
        validate_fps_reduced(self.fps_num, self.fps_den)?;
        if self.width == 0 || self.height == 0 {
            return Err("scene resolution must be positive".to_owned());
        }
        if self.samples == 0 {
            return Err("scene samples must be positive".to_owned());
        }

        if self.unpacked.len() > MAX_UNPACKED {
            return Err(format!("too many unpacked resources (max {MAX_UNPACKED})"));
        }
        for resource in &self.unpacked {
            validate_unpacked_name(resource)?;
        }
        Ok(())
    }
}

pub(super) fn validate_scene_for_render(scene: &SceneInfo) -> Result<(), String> {
    validate_text(&scene.scene, MAX_NAME_BYTES, "scene name")?;
    if !matches!(scene.engine.as_str(), "eevee" | "cycles") {
        return Err("scene render engine is unsupported".to_owned());
    }
    validate_supported_view(&scene.view)?;
    if !scene.unpacked.is_empty() {
        return Err("scene has unpacked external resources".to_owned());
    }
    validate_frame_bounds(scene.start, scene.end, "scene")?;
    validate_render_fps(scene.fps_num, scene.fps_den)?;
    if scene.cameras.is_empty() {
        return Err("scene has no cameras".to_owned());
    }
    if scene.cameras.len() > MAX_CAMERAS {
        return Err(format!("too many cameras (max {MAX_CAMERAS})"));
    }
    for name in &scene.cameras {
        validate_text(name, MAX_NAME_BYTES, "camera name")?;
    }
    Ok(())
}
