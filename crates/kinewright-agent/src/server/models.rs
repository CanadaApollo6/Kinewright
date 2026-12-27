use kinewright_core::{
    Document, LegacyMediaIdentity, ModelAsset, ModelAssetId, Operation, TimelineRevision,
};
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};

use super::{KinewrightMcp, McpError, error_structured, lut_revision_conflict, success_structured};

const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 200;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportModelArgs {
    /// The revision from `get_timeline_state`.
    expected_revision: TimelineRevision,
    /// Path to a self-contained .glb file. Send this or `model_asset`.
    #[serde(default)]
    path: Option<PathBuf>,
    /// A model already in the project whose surfaces or cameras have not been read.
    #[serde(default)]
    model_asset: Option<ModelAssetId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ModelCatalogArgs {
    /// The model id from `get_timeline_state` or `import_model`.
    model_asset: ModelAssetId,
    /// `next_cursor` from the last page.
    #[serde(default)]
    cursor: Option<String>,
    /// Rows per page, 1 to 200. Default 50.
    #[serde(default)]
    limit: Option<usize>,
}

/// What a model file offers by name, listed one page at a time.
#[derive(Clone, Copy)]
pub(super) enum Catalog {
    Parts,
    Cameras,
}

impl Catalog {
    const fn tool(self) -> &'static str {
        match self {
            Self::Parts => "get_model_parts",
            Self::Cameras => "get_model_cameras",
        }
    }

    /// The word for one row, its list and what a person calls them.
    const fn words(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Parts => ("part", "parts", "surfaces"),
            Self::Cameras => ("camera", "cameras", "cameras"),
        }
    }

    const fn keys(self, asset: &ModelAsset) -> Option<&Vec<String>> {
        match self {
            Self::Parts => asset.parts.as_ref(),
            Self::Cameras => asset.cameras.as_ref(),
        }
    }
}

enum Source<'a> {
    File(&'a Path),
    Registered(ModelAssetId),
}

impl KinewrightMcp {
    /// Local sessions only, chat branches included.
    pub(super) fn model_authority(&self) -> Option<LegacyMediaIdentity> {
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
        let source = match (&args.path, args.model_asset) {
            (Some(path), None) => Source::File(path),
            (None, Some(id)) => Source::Registered(id),
            _ => {
                return Ok(refused(
                    "invalid_source",
                    "Send either path or model_asset, not both.",
                ));
            }
        };
        let (revision, document) = self.snapshot()?;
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
        let project = path.display().to_string();
        let description = match source {
            Source::File(file) => format!(
                "Import “{}” and copy it into the assets for “{}”?",
                file.display().to_string().escape_debug(),
                project.escape_debug()
            ),
            Source::Registered(id) => {
                let Some(asset) = document.model_asset(id) else {
                    return Ok(unknown_model("import_model", id));
                };
                if asset.parts.is_some() && asset.cameras.is_some() {
                    return Ok(imported(asset, revision, true));
                }
                format!(
                    "Read the surfaces and cameras of “{}” in “{}”?",
                    asset.title.escape_debug(),
                    project.escape_debug()
                )
            }
        };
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
        match source {
            Source::File(file) => self.import_file(&path, file, expected, &document, identity),
            Source::Registered(id) => self.read_catalogs(&path, id, expected, &document, identity),
        }
    }

    fn import_file(
        &self,
        project: &Path,
        file: &Path,
        expected: TimelineRevision,
        document: &Document,
        identity: LegacyMediaIdentity,
    ) -> Result<CallToolResult, McpError> {
        let id = match document.next_model_asset_id() {
            Ok(id) => id,
            Err(error) => return Ok(refused("model_asset_id_exhausted", &error.to_string())),
        };
        let asset = match self.analysis.import_model(project, file, id) {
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
            let catalogs_differ = [Catalog::Parts, Catalog::Cameras]
                .into_iter()
                .any(|catalog| {
                    matches!(
                        (catalog.keys(existing), catalog.keys(&asset)),
                        (Some(registered), Some(read)) if registered != read
                    )
                });
            if existing.byte_len != asset.byte_len
                || existing.triangles != asset.triangles
                || existing.animation != asset.animation
                || existing.ignored_extensions != asset.ignored_extensions
                || catalogs_differ
            {
                return Ok(refused(
                    "model_metadata_mismatch",
                    "The registered model metadata differs from the selected GLB.",
                ));
            }
            return Ok(imported(existing, expected, true));
        }
        let edit = Operation::AddModelAsset {
            asset: asset.clone(),
        };
        self.register(&asset, expected, edit)
    }

    /// Record the surfaces and cameras of a model registered before they were
    /// kept. They come from the project's own verified copy, never from the
    /// original path. A list the project already has stays as it is.
    fn read_catalogs(
        &self,
        project: &Path,
        id: ModelAssetId,
        expected: TimelineRevision,
        document: &Document,
        identity: LegacyMediaIdentity,
    ) -> Result<CallToolResult, McpError> {
        let Some(asset) = document.model_asset(id) else {
            return Ok(unknown_model("import_model", id));
        };
        let mut read = asset.clone();
        let found = (|| {
            if read.parts.is_none() {
                read.parts = Some(self.analysis.model_parts(project, asset)?);
            }
            if read.cameras.is_none() {
                read.cameras = Some(self.analysis.model_cameras(project, asset)?);
            }
            Ok::<_, kinewright_core::MediaError>(())
        })();
        if let Err(error) = found {
            return Ok(refused("model_import_failed", &error.to_string()));
        }
        if self.model_authority() != Some(identity) {
            return Ok(unavailable());
        }
        let asset = read;
        let edit = Operation::UpdateModelAsset {
            asset: asset.clone(),
        };
        self.register(&asset, expected, edit)
    }

    fn register(
        &self,
        asset: &ModelAsset,
        expected: TimelineRevision,
        edit: Operation,
    ) -> Result<CallToolResult, McpError> {
        Ok(
            match self.apply_asset_batch("import_model", expected, &[edit])? {
                Ok(revision) => imported(asset, revision, false),
                Err(refusal) => refusal,
            },
        )
    }

    pub(super) fn model_catalog(
        &self,
        catalog: Catalog,
        args: &ModelCatalogArgs,
    ) -> Result<CallToolResult, McpError> {
        let tool = catalog.tool();
        let (row, list, word) = catalog.words();
        let (revision, document) = self.snapshot()?;
        let id = args.model_asset;
        let Some(asset) = document.model_asset(id) else {
            return Ok(unknown_model(tool, id));
        };
        let limit = args.limit.unwrap_or(DEFAULT_PAGE);
        if !(1..=MAX_PAGE).contains(&limit) {
            return Ok(rejected(tool, "invalid_limit", "limit must be 1 to 200."));
        }
        let Some(keys) = catalog.keys(asset) else {
            return Ok(success_structured(
                format!(
                    "model_asset={id} {word} not read yet; call import_model with model_asset={id}"
                ),
                json!({
                    "timeline_revision":revision, "model_asset":id, "inspected":false,
                    "total":null, list:[], "next_cursor":null,
                    "next":"Call import_model with model_asset instead of path to read them."
                }),
            ));
        };
        // Core keeps the keys sorted.
        let start = match &args.cursor {
            None => 0,
            Some(cursor) => match keys.binary_search(cursor) {
                Ok(index) => index + 1,
                Err(_) => {
                    return Ok(rejected(
                        tool,
                        "invalid_cursor",
                        "The model changed. Start again without a cursor.",
                    ));
                }
            },
        };
        let page = &keys[start..keys.len().min(start + limit)];
        let next = page.last().filter(|_| start + page.len() < keys.len());
        let mut text = format!(
            "model_asset={id} {:?} {word}={} timeline_revision={revision}",
            asset.title,
            keys.len()
        );
        for key in page {
            text.push_str("\n  ");
            text.push_str(key);
        }
        if let Some(next) = next {
            text.push_str("\nnext_cursor=");
            text.push_str(next);
        }
        let rows: Vec<_> = page
            .iter()
            .map(|key| {
                json!({
                    row:key,
                    "name":key.split(['#', '@']).next(),
                    "file_specific":key.contains('@'),
                })
            })
            .collect();
        Ok(success_structured(
            text,
            json!({
                "timeline_revision":revision, "model_asset":id, "inspected":true,
                "total":keys.len(), list:rows, "next_cursor":next,
            }),
        ))
    }
}

fn imported(asset: &ModelAsset, revision: TimelineRevision, reused: bool) -> CallToolResult {
    let next = if asset.parts.is_some() && asset.cameras.is_some() {
        "Use model_asset.id as model_asset in add_model_clip through prepare_edit_plan. get_model_parts lists the surfaces that can show a composite shot, and get_model_cameras its own cameras."
    } else {
        "Use model_asset.id as model_asset in add_model_clip through prepare_edit_plan. To show a composite shot on it or use its own camera, first call import_model with model_asset instead of path."
    };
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
                "screen_parts":asset.parts.as_ref().map(Vec::len),
                "cameras":asset.cameras.as_ref().map(Vec::len),
            },
            "reused_existing_asset":reused,
            "applied":!reused,
            "next":next
        }),
    )
}

fn unavailable() -> CallToolResult {
    refused(
        "model_store_unavailable",
        "Model imports require a local project with active media access.",
    )
}

fn unknown_model(tool: &str, id: ModelAssetId) -> CallToolResult {
    rejected(
        tool,
        "unknown_model_asset",
        &format!("Model {id} is not in the project."),
    )
}

fn refused(code: &str, message: &str) -> CallToolResult {
    rejected("import_model", code, message)
}

fn rejected(tool: &str, code: &str, message: &str) -> CallToolResult {
    error_structured(
        format!("{tool} rejected: {message}"),
        json!({"code":code, "message":message, "applied":false}),
    )
}
