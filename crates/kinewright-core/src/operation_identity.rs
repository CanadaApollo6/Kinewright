//! Exact object-identity effects emitted by the operation kernel.
use crate::{Clip, ClipContent, ClipId, TrackId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationIdentityEffect {
    /// Reuse in a single operation puts the ID in both created and deleted.
    pub created: Vec<ClipId>,
    pub deleted: Vec<ClipId>,
    /// Tracks removed, a removed composite shot's included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted_tracks: Vec<TrackId>,
    /// Content of new clips or clips whose content kind changed in this operation.
    pub clip_contents: Vec<(ClipId, ClipContent)>,
    /// Exact source range and identity before a split, including intermediate splits.
    pub split_parent: Option<Clip>,
    /// The actual children produced by that operation, before later batch edits.
    pub split_results: Vec<Clip>,
    /// For cuts inside inserts and overwrites, each surviving piece and its
    /// pre-operation parent. One edit can cut several clips on several tracks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compound_splits: Vec<(ClipId, Clip)>,
}
