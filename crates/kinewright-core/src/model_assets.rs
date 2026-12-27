//! Project-owned GLB records. Only the store reads the file by its digest.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ClipContent, ClipId, Document, ModelAssetId, OpError, model::is_canonical_sha256};

pub const MODEL_BYTE_LIMIT: u64 = 64 * 1024 * 1024;
pub const MODEL_TRIANGLE_LIMIT: u32 = 500_000;
/// Largest id that round-trips through JSON numbers in every client.
pub const MODEL_ASSET_ID_MAX: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelAsset {
    pub id: ModelAssetId,
    pub sha256: String,
    pub title: String,
    pub byte_len: u64,
    /// Provenance only. Playback and export use the project copy.
    pub source_path: String,
    pub triangles: u32,
    pub animation: Option<String>,
    pub ignored_extensions: Vec<String>,
}

/// # Errors
/// Returns the first invalid field of a project model record.
pub fn validate_model_asset(asset: &ModelAsset) -> Result<(), OpError> {
    let refuse = |reason| {
        Err(OpError::InvalidModelAsset {
            model_asset: asset.id,
            reason,
        })
    };
    let name = |value: &str| {
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
    };
    if !(1..=MODEL_ASSET_ID_MAX).contains(&asset.id.0) {
        return refuse("the id must be between 1 and 9007199254740991");
    }
    if !is_canonical_sha256(&asset.sha256) {
        return refuse("the SHA-256 must be 64 lowercase hexadecimal characters");
    }
    if !(1..=MODEL_BYTE_LIMIT).contains(&asset.byte_len) {
        return refuse("the file must be nonempty and at most 64 MiB");
    }
    if !(1..=MODEL_TRIANGLE_LIMIT).contains(&asset.triangles) {
        return refuse("a model needs 1 to 500,000 triangles");
    }
    if !name(&asset.title) {
        return refuse("the title needs 1 to 256 bytes without control characters");
    }
    if asset.source_path.len() > 4096 {
        return refuse("the source path exceeds 4096 bytes");
    }
    if asset.animation.as_ref().is_some_and(|value| !name(value)) {
        return refuse("the animation name needs 1 to 256 bytes without control characters");
    }
    let extensions = &asset.ignored_extensions;
    if extensions.len() > 64
        || !extensions.windows(2).all(|pair| pair[0] < pair[1])
        || !extensions.iter().all(|value| name(value))
    {
        return refuse(
            "list up to 64 distinct ignored extensions in order, each 1 to 256 bytes without control characters",
        );
    }
    Ok(())
}

impl Document {
    #[must_use]
    pub fn model_asset(&self, id: ModelAssetId) -> Option<&ModelAsset> {
        self.model_assets.iter().find(|asset| asset.id == id)
    }

    /// # Errors
    /// Returns [`OpError::ModelAssetIdExhausted`] past the last JSON-safe id.
    pub fn next_model_asset_id(&self) -> Result<ModelAssetId, OpError> {
        let last = self
            .model_assets
            .iter()
            .map(|asset| asset.id.0)
            .max()
            .unwrap_or(0);
        if last >= MODEL_ASSET_ID_MAX {
            return Err(OpError::ModelAssetIdExhausted);
        }
        Ok(ModelAssetId(last + 1))
    }

    /// All users in document order, including disabled clips and unused shots.
    #[must_use]
    pub fn model_asset_references(&self, id: ModelAssetId) -> Vec<ClipId> {
        self.every_clip()
            .filter(|clip| clip.content == ClipContent::Model(id))
            .map(|clip| clip.id)
            .collect()
    }

    pub(crate) fn validate_model_assets(&self) -> Result<HashSet<ModelAssetId>, OpError> {
        let mut ids = HashSet::new();
        let mut hashes = HashSet::new();
        for asset in &self.model_assets {
            validate_model_asset(asset)?;
            if !ids.insert(asset.id) {
                return Err(OpError::DuplicateModelAsset(asset.id));
            }
            if !hashes.insert(&asset.sha256) {
                return Err(OpError::DuplicateModelHash(asset.id));
            }
        }
        Ok(ids)
    }

    pub(crate) fn update_model_asset(&mut self, asset: &ModelAsset) -> Result<(), OpError> {
        let old = self
            .model_assets
            .iter_mut()
            .find(|entry| entry.id == asset.id)
            .ok_or(OpError::UnknownModelAsset(asset.id))?;
        if let Some(animation) = &old.animation
            && asset.animation.as_ref() != Some(animation)
        {
            return Err(OpError::ModelAnimationMissing {
                model_asset: asset.id,
                animation: animation.clone(),
            });
        }
        old.clone_from(asset);
        Ok(())
    }

    pub(crate) fn remove_model_asset(&mut self, model_asset: ModelAssetId) -> Result<(), OpError> {
        if let Some(clip) = self.model_asset_references(model_asset).first() {
            return Err(OpError::ModelAssetInUse {
                model_asset,
                clip: *clip,
            });
        }
        let index = self
            .model_assets
            .iter()
            .position(|entry| entry.id == model_asset)
            .ok_or(OpError::UnknownModelAsset(model_asset))?;
        self.model_assets.remove(index);
        Ok(())
    }
}
