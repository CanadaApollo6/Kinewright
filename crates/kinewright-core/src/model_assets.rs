//! Project-owned GLB records. Only the store reads the file by its digest.

use std::collections::{HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    ClipId, CompositeId, Document, MatchedCamera, ModelAssetId, OpError, model::is_canonical_sha256,
};

pub const MODEL_BYTE_LIMIT: u64 = 64 * 1024 * 1024;
pub const MODEL_TRIANGLE_LIMIT: u32 = 500_000;
/// Largest id that round-trips through JSON numbers in every client.
pub const MODEL_ASSET_ID_MAX: u64 = (1 << 53) - 1;

/// A plain placement keeps the original integer encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum ModelClip {
    Plain(ModelAssetId),
    Screen {
        asset: ModelAssetId,
        screen: Box<ModelScreen>,
    },
    Camera {
        asset: ModelAssetId,
        camera: Box<ModelCamera>,
        #[serde(skip_serializing_if = "Option::is_none")]
        screen: Option<Box<ModelScreen>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelCamera {
    Matched(MatchedCamera),
    File { key: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelScreen {
    pub part: String,
    pub shot: CompositeId,
}

impl From<ModelAssetId> for ModelClip {
    fn from(asset: ModelAssetId) -> Self {
        Self::Plain(asset)
    }
}

impl ModelClip {
    pub(crate) fn assigned(
        asset: ModelAssetId,
        camera: Option<&ModelCamera>,
        screen: Option<&ModelScreen>,
    ) -> Self {
        match (camera, screen) {
            (Some(camera), screen) => Self::Camera {
                asset,
                camera: Box::new(camera.clone()),
                screen: screen.cloned().map(Box::new),
            },
            (None, Some(screen)) => Self::Screen {
                asset,
                screen: Box::new(screen.clone()),
            },
            (None, None) => Self::Plain(asset),
        }
    }

    #[must_use]
    pub const fn asset(&self) -> ModelAssetId {
        match self {
            Self::Plain(asset) | Self::Screen { asset, .. } | Self::Camera { asset, .. } => *asset,
        }
    }

    #[must_use]
    pub fn camera(&self) -> Option<&ModelCamera> {
        match self {
            Self::Plain(_) | Self::Screen { .. } => None,
            Self::Camera { camera, .. } => Some(camera),
        }
    }

    #[must_use]
    pub fn screen(&self) -> Option<&ModelScreen> {
        match self {
            Self::Plain(_) => None,
            Self::Screen { screen, .. } => Some(screen),
            Self::Camera { screen, .. } => screen.as_deref(),
        }
    }

    pub(crate) fn validate(&self, clip: ClipId, asset: Option<&ModelAsset>) -> Result<(), OpError> {
        let asset = asset.ok_or_else(|| OpError::UnknownModelAsset(self.asset()))?;
        if let Some(screen) = self.screen()
            && asset
                .parts
                .as_ref()
                .is_none_or(|parts| parts.binary_search(&screen.part).is_err())
        {
            return Err(screen.missing(clip));
        }
        match self.camera() {
            Some(ModelCamera::Matched(camera)) if !camera.is_valid() => {
                return Err(OpError::InvalidModel {
                    clip,
                    reason: "the matched camera is out of range",
                });
            }
            Some(ModelCamera::File { key })
                if asset
                    .cameras
                    .as_ref()
                    .is_none_or(|keys| keys.binary_search(key).is_err()) =>
            {
                return Err(OpError::ModelCameraMissing {
                    clip,
                    key: key.clone(),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn pinned_screen(&self) -> Option<&ModelScreen> {
        self.screen().filter(|screen| screen.part.contains('@'))
    }

    fn pinned_camera(&self) -> Option<&str> {
        match self.camera() {
            Some(ModelCamera::File { key }) if key.contains('@') => Some(key),
            _ => None,
        }
    }

    pub(crate) fn file_specific(&self) -> bool {
        self.pinned_screen().is_some() || self.pinned_camera().is_some()
    }

    pub(crate) fn check_file_change(&self, clip: ClipId) -> Result<(), OpError> {
        if let Some(screen) = self.pinned_screen() {
            return Err(screen.missing(clip));
        }
        if let Some(key) = self.pinned_camera() {
            return Err(OpError::ModelCameraMissing {
                clip,
                key: key.to_owned(),
            });
        }
        Ok(())
    }
}

impl ModelScreen {
    fn missing(&self, clip: ClipId) -> OpError {
        OpError::ModelPartMissing {
            clip,
            part: self.part.clone(),
        }
    }
}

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
    /// Absent until inspected. An empty list means no surface can show a shot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<String>>,
    /// Absent until inspected. An empty list means no eligible perspective camera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cameras: Option<Vec<String>>,
}

fn valid_catalog(keys: &[String], limit: usize) -> bool {
    keys.len() <= limit
        && keys.iter().all(|key| valid_key(key))
        && keys.windows(2).all(|pair| pair[0] < pair[1])
}

fn valid_key(key: &str) -> bool {
    let Some((label, suffix)) = key.split_once(['#', '@']) else {
        return false;
    };
    (1..=31).contains(&label.len())
        && label.trim() == label
        && !label
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
        && suffix.len() == 32
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    if asset
        .parts
        .as_ref()
        .is_some_and(|keys| !valid_catalog(keys, 2048))
    {
        return refuse("expected up to 2048 valid, distinct model parts in sorted order");
    }
    if asset
        .cameras
        .as_ref()
        .is_some_and(|keys| !valid_catalog(keys, 64))
    {
        return refuse("expected up to 64 valid, distinct model cameras in sorted order");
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
            .filter(|clip| clip.content.model_asset() == Some(id))
            .map(|clip| clip.id)
            .collect()
    }

    pub(crate) fn validate_model_assets(
        &self,
    ) -> Result<HashMap<ModelAssetId, &ModelAsset>, OpError> {
        let mut ids = HashMap::new();
        let mut hashes = HashSet::new();
        for asset in &self.model_assets {
            validate_model_asset(asset)?;
            if ids.insert(asset.id, asset).is_some() {
                return Err(OpError::DuplicateModelAsset(asset.id));
            }
            if !hashes.insert(&asset.sha256) {
                return Err(OpError::DuplicateModelHash(asset.id));
            }
        }
        Ok(ids)
    }

    pub(crate) fn update_model_asset(&mut self, asset: &ModelAsset) -> Result<(), OpError> {
        let index = self
            .model_assets
            .iter()
            .position(|entry| entry.id == asset.id)
            .ok_or(OpError::UnknownModelAsset(asset.id))?;
        let previous = &self.model_assets[index];
        if let Some(animation) = &previous.animation
            && asset.animation.as_ref() != Some(animation)
        {
            return Err(OpError::ModelAnimationMissing {
                model_asset: asset.id,
                animation: animation.clone(),
            });
        }
        if previous.sha256 != asset.sha256 {
            for clip in self.every_clip() {
                if let crate::ClipContent::Model(model) = &clip.content
                    && model.asset() == asset.id
                {
                    model.check_file_change(clip.id)?;
                }
            }
        }
        self.model_assets[index].clone_from(asset);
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
