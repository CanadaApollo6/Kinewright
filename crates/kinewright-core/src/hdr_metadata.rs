//! Source metadata records retain the exact probe strings, including bad values.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HdrMetadataScope {
    Stream,
    Frame(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HdrMetadataKind {
    MasteringDisplay,
    ContentLight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HdrMetadataRecord {
    pub scope: HdrMetadataScope,
    pub kind: HdrMetadataKind,
    #[serde(deserialize_with = "crate::color_management::unique_map")]
    pub fields: BTreeMap<String, String>,
}
