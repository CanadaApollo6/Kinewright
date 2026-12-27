//! Deterministic render cache identity record.

use super::{
    RenderSettings, Version,
    limits::{validate_render_fps, validate_sha256, validate_supported_view},
    version::validate_version,
};
use serde::{Deserialize, Serialize};

const RENDER_RECORD_KEY_DOMAIN: &[u8] = b"kinewright/blender-render-record/v1\0";

/// Complete validated inputs that identify a cached Blender render.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderRecord {
    /// Canonical lowercase SHA-256 of the stored `.blend` scene file.
    pub scene_sha256: String,
    /// Blender release and build identity used for the render.
    pub version: Version,
    /// Validated render settings.
    pub settings: RenderSettings,
    /// Reduced positive scene frame-rate numerator.
    pub fps_num: u32,
    /// Reduced positive scene frame-rate denominator.
    pub fps_den: u32,
    /// Scene color management view transform name.
    pub view: String,
    /// Canonical lowercase SHA-256 of the embedded Blender driver script.
    pub driver_sha256: String,
    /// Whether scripts were explicitly authorized for this render run.
    pub scripts: bool,
    /// Canonical lowercase SHA-256 of an explicit script (requires
    /// `scripts == true`).
    pub script_sha256: Option<String>,
}

impl RenderRecord {
    /// Validate all fields and derive the deterministic SHA-256 render cache
    /// key over a versioned domain prefix and canonical serde bytes.
    ///
    /// # Errors
    /// Returns a short message if any hash is non-canonical, `script_sha256` is
    /// set when `scripts` is `false`, or any version, frame rate, view, or
    /// render setting is out of bounds.
    pub fn key(&self) -> Result<String, String> {
        validate_sha256(&self.scene_sha256, "scene_sha256")?;
        validate_version(&self.version)?;
        self.settings.validate_bounds()?;
        validate_render_fps(self.fps_num, self.fps_den)?;
        validate_supported_view(&self.view)?;
        validate_sha256(&self.driver_sha256, "driver_sha256")?;
        if let Some(ref script_sha256) = self.script_sha256 {
            if !self.scripts {
                return Err("script_sha256 requires scripts to be enabled".to_owned());
            }
            validate_sha256(script_sha256, "script_sha256")?;
        }

        let canonical = serde_json::to_vec(self)
            .map_err(|err| format!("failed to encode render record: {err}"))?;
        let mut preimage = Vec::with_capacity(RENDER_RECORD_KEY_DOMAIN.len() + canonical.len());
        preimage.extend_from_slice(RENDER_RECORD_KEY_DOMAIN);
        preimage.extend_from_slice(&canonical);
        Ok(kinewright_hash::sha256_bytes(&preimage))
    }
}
