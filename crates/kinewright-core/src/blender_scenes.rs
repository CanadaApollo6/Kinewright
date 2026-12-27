use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{BlenderSceneId, Document, MAIN_TIMELINE, OpError, model::is_canonical_sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlenderScene {
    pub id: BlenderSceneId,
    pub sha256: String,
    pub byte_len: u64,
    pub title: String,
    /// Provenance only. The digest identifies the stored copy.
    pub source_path: String,
}

impl BlenderScene {
    pub const PROJECT_LIMIT: usize = 256;
    pub const BYTE_LIMIT: u64 = 1 << 30;
    pub const ID_MAX: u64 = (1 << 53) - 1;

    /// # Errors
    /// Returns the first invalid field in the scene record.
    pub fn validate(&self) -> Result<(), OpError> {
        let refuse = |reason| {
            Err(OpError::InvalidBlenderScene {
                scene: self.id,
                reason,
            })
        };
        if !(1..=Self::ID_MAX).contains(&self.id.0) {
            return refuse("the id must be between 1 and 9007199254740991");
        }
        if !is_canonical_sha256(&self.sha256) {
            return refuse("the SHA-256 must be 64 lowercase hexadecimal characters");
        }
        if !(1..=Self::BYTE_LIMIT).contains(&self.byte_len) {
            return refuse("the file must be nonempty and at most 1 GiB");
        }
        if self.title.len() > 256
            || self.title.trim().is_empty()
            || self.title.chars().any(char::is_control)
        {
            return refuse("the title needs 1 to 256 bytes without control characters");
        }
        if self.source_path.len() > 4096 || self.source_path.chars().any(char::is_control) {
            return refuse("the source path must fit in 4096 bytes without control characters");
        }
        Ok(())
    }
}

impl Document {
    pub(crate) fn validate_blender_scenes(&self) -> Result<(), OpError> {
        if self.blender_scenes.len() > BlenderScene::PROJECT_LIMIT {
            return Err(OpError::TooManyBlenderScenes);
        }
        let mut ids = HashSet::new();
        for scene in &self.blender_scenes {
            scene.validate()?;
            if !ids.insert(scene.id) {
                return Err(OpError::DuplicateBlenderScene(scene.id));
            }
        }
        Ok(())
    }

    pub(crate) fn set_blender_scene(
        &mut self,
        scene: &BlenderScene,
        previous_sha256: Option<&str>,
    ) -> Result<(), OpError> {
        if self.timeline_id() != MAIN_TIMELINE {
            return Err(OpError::BlenderSceneInComposite);
        }
        let Some(previous) = previous_sha256 else {
            self.blender_scenes.push(scene.clone());
            return Ok(());
        };
        if !is_canonical_sha256(previous) {
            return Err(OpError::InvalidBlenderScene {
                scene: scene.id,
                reason: "the previous SHA-256 must be 64 lowercase hexadecimal characters",
            });
        }
        let stored = self
            .blender_scenes
            .iter_mut()
            .find(|entry| entry.id == scene.id)
            .ok_or(OpError::UnknownBlenderScene(scene.id))?;
        if stored.sha256 != previous {
            return Err(OpError::StaleBlenderScene(scene.id));
        }
        stored.clone_from(scene);
        Ok(())
    }
}
