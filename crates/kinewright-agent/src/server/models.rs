use kinewright_core::{Document, LegacyMediaIdentity, ModelAsset, Operation, TimelineRevision};
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

use super::{KinewrightMcp, McpError, error_structured, lut_revision_conflict, success_structured};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportModelArgs {
    /// Exact revision from get_timeline_state.
    expected_revision: TimelineRevision,
    /// Path to a self-contained .glb file.
    path: PathBuf,
}

impl KinewrightMcp {
    fn model_authority(&self) -> Option<LegacyMediaIdentity> {
        if self.host_scoped || self.task_endpoint.is_some() || self.investigator.is_some() {
            return None;
        }
        self.analysis.visual_cache_identity()
    }

    pub(super) fn preview_snapshot(
        &self,
    ) -> Result<(TimelineRevision, std::sync::Arc<Document>), McpError> {
        let (revision, document) = self.snapshot()?;
        self.publish_models(&document);
        Ok((revision, document))
    }

    pub(super) fn publish_models(&self, document: &Document) {
        if !document.model_assets.is_empty()
            && self.model_authority().is_some()
            && let Some(path) = self.project_path()
        {
            self.analysis.publish_model_store(document, &path);
        }
    }

    pub(super) fn import_model(&self, args: &ImportModelArgs) -> Result<CallToolResult, McpError> {
        let expected = args.expected_revision;
        let (revision, _) = self.snapshot()?;
        if revision != expected {
            return Ok(lut_revision_conflict("import_model", expected, revision));
        }
        let Some(identity) = self.model_authority() else {
            return Ok(unavailable());
        };
        let Some(path) = self.project_path() else {
            return Ok(refused(
                "project_not_saved",
                "Save the project before importing a model.",
            ));
        };
        let description = format!(
            "Import “{}” and copy it into the assets for “{}”?",
            args.path.display().to_string().escape_debug(),
            path.display().to_string().escape_debug()
        );
        if let Err(reason) = self.confirmations.confirm("import_model", description) {
            return Ok(refused("import_refused", &reason));
        }

        // Save As can change the destination without advancing the edit revision.
        let saved = self
            .project_path
            .read()
            .map_err(|_| McpError::internal_error("Project path unavailable", None))?;
        if saved.as_ref() != Some(&path) {
            return Ok(refused(
                "project_changed",
                "The saved project changed. Request the import again.",
            ));
        }
        if self.model_authority() != Some(identity) {
            return Ok(unavailable());
        }
        let (revision, document) = self.snapshot()?;
        if revision != expected {
            return Ok(lut_revision_conflict("import_model", expected, revision));
        }
        let id = match document.next_model_asset_id() {
            Ok(id) => id,
            Err(error) => return Ok(refused("model_asset_id_exhausted", &error.to_string())),
        };
        let asset = match self.analysis.import_model(&path, &args.path, id) {
            Ok(asset) => asset,
            Err(error) => return Ok(refused("model_import_failed", &error.to_string())),
        };
        if self.model_authority() != Some(identity) {
            return Ok(unavailable());
        }
        if let Some(existing) = document
            .model_assets
            .iter()
            .find(|item| item.sha256 == asset.sha256)
        {
            let (current, _) = self.snapshot()?;
            if current != expected {
                return Ok(lut_revision_conflict("import_model", expected, current));
            }
            if existing.byte_len != asset.byte_len
                || existing.triangles != asset.triangles
                || existing.animation != asset.animation
                || existing.ignored_extensions != asset.ignored_extensions
            {
                return Ok(refused(
                    "model_metadata_mismatch",
                    "The registered model metadata differs from the selected GLB.",
                ));
            }
            return Ok(imported(existing, revision, true));
        }
        let edit = Operation::AddModelAsset {
            asset: asset.clone(),
        };
        match self.apply_asset_batch("import_model", expected, &[edit])? {
            Ok(revision) => Ok(imported(&asset, revision, false)),
            Err(refusal) => Ok(refusal),
        }
    }
}

fn imported(asset: &ModelAsset, revision: TimelineRevision, reused: bool) -> CallToolResult {
    success_structured(
        format!(
            "model_asset={} {:?} triangles={} timeline_revision={revision}",
            asset.id, asset.title, asset.triangles
        ),
        json!({
            "timeline_revision":revision,
            "model_asset":{
                "id":asset.id, "title":asset.title, "sha256":asset.sha256,
                "byte_len":asset.byte_len, "triangles":asset.triangles, "animation":asset.animation,
                "ignored_extensions":asset.ignored_extensions,
            },
            "reused_existing_asset":reused,
            "applied":!reused,
            "next":"Use model_asset.id as model_asset in add_model_clip through prepare_edit_plan."
        }),
    )
}

fn unavailable() -> CallToolResult {
    refused(
        "model_store_unavailable",
        "Model imports require a local project with active media access.",
    )
}

fn refused(code: &str, message: &str) -> CallToolResult {
    error_structured(
        format!("import_model rejected: {message}"),
        json!({"code":code, "message":message, "applied":false}),
    )
}
