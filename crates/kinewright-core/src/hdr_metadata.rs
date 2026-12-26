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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrMetadataStatus {
    Missing,
    Partial,
    Malformed,
    Valid,
}

/// Indices refer to the original asset vector, including conflicting records.
/// Selection is independent for mastering display and content light.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HdrMetadataReport {
    pub kind: HdrMetadataKind,
    pub status: HdrMetadataStatus,
    pub records: Vec<(usize, HdrMetadataStatus)>,
    pub selected: Option<usize>,
    /// Records disagreeing with the selection, or all sides of a disputed
    /// field when no record can be selected.
    pub conflicts: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Claim<'a> {
    Number(f64),
    Raw(&'a str),
}

fn claim(raw: &str) -> Claim<'_> {
    number(raw).map_or(Claim::Raw(raw), Claim::Number)
}

fn number(raw: &str) -> Option<f64> {
    let value = if let Some((n, d)) = raw.split_once('/') {
        let denominator = d.parse::<u32>().ok()?;
        if denominator == 0 {
            return None;
        }
        n.parse::<f64>().ok()? / f64::from(denominator)
    } else {
        raw.parse::<f64>().ok()?
    };
    (value.is_finite() && value >= 0.0).then_some(value)
}

impl HdrMetadataRecord {
    #[must_use]
    pub fn status(&self) -> HdrMetadataStatus {
        use HdrMetadataStatus::{Malformed, Partial, Valid};
        let keys: &[&str] = match self.kind {
            HdrMetadataKind::ContentLight => &["max_content", "max_average"],
            HdrMetadataKind::MasteringDisplay => &[
                "red_x",
                "red_y",
                "green_x",
                "green_y",
                "blue_x",
                "blue_y",
                "white_point_x",
                "white_point_y",
                "min_luminance",
                "max_luminance",
            ],
        };
        let mut status = Valid;
        for &key in keys {
            let Some(raw) = self.fields.get(key) else {
                status = Partial;
                continue;
            };
            if self.kind == HdrMetadataKind::ContentLight {
                if raw.parse::<u16>().is_err() {
                    return Malformed;
                }
            } else {
                let Some(value) = number(raw) else {
                    return Malformed;
                };
                if (key.ends_with("_x") || key.ends_with("_y")) && value > 1.0 {
                    return Malformed;
                }
            }
        }
        let (low, high) = match self.kind {
            HdrMetadataKind::ContentLight => ("max_average", "max_content"),
            HdrMetadataKind::MasteringDisplay => ("min_luminance", "max_luminance"),
        };
        if let (Some(min), Some(max)) = (
            self.fields.get(low).and_then(|s| number(s)),
            self.fields.get(high).and_then(|s| number(s)),
        ) && min > max
        {
            return Malformed;
        }
        status
    }
}

impl crate::MediaAsset {
    /// Report raw source metadata only. No programme levels are inferred.
    #[must_use]
    pub fn hdr_metadata_report(&self, kind: HdrMetadataKind) -> HdrMetadataReport {
        use HdrMetadataStatus::{Malformed, Missing, Partial, Valid};
        let raw = &self.hdr_source_metadata;
        let records: Vec<_> = raw
            .iter()
            .enumerate()
            .filter(|(_, r)| r.kind == kind)
            .map(|(i, r)| (i, r.status()))
            .collect();
        let selected = records
            .iter()
            .filter(|(_, status)| *status == Valid)
            .map(|(i, _)| *i)
            .min_by_key(|&i| match raw[i].scope {
                HdrMetadataScope::Stream => None,
                HdrMetadataScope::Frame(frame) => Some(frame),
            });
        let status = if selected.is_some() {
            Valid
        } else if records.is_empty() {
            Missing
        } else if records.iter().any(|(_, s)| *s == Malformed) {
            Malformed
        } else {
            Partial
        };
        // A selected field is authoritative. Otherwise keep one value per
        // field until two records disagree, without comparing every pair.
        let mut claims = BTreeMap::new();
        for &(i, _) in &records {
            for (field, value) in &raw[i].fields {
                if selected.is_some_and(|s| s != i && raw[s].fields.contains_key(field)) {
                    continue;
                }
                let value = Some(claim(value));
                let shared = claims.entry(field).or_insert(value);
                if *shared != value {
                    *shared = None;
                }
            }
        }
        let conflicts = records
            .iter()
            .filter_map(|&(i, _)| {
                raw[i]
                    .fields
                    .iter()
                    .any(|(field, value)| claims[field] != Some(claim(value)))
                    .then_some(i)
            })
            .collect();
        HdrMetadataReport {
            kind,
            status,
            records,
            selected,
            conflicts,
        }
    }
}
