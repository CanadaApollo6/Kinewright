//! Colour context, LUT store/import/conversion, look proofs, video scopes, colour QC, and shot matching.

use super::{
    AnalyzeColorShotArgs, Arc, AssetId, BASE64, CallToolResult, ClipContent, ClipId,
    ColorContextArgs, ColorNodeKind, ColorNodePlan, ColorNodePlanError, ColorProofError,
    ColorQcArgs, ColorSourceError, Command, ContentBlock, ConvertLegacyLookArgs, Document, Effect,
    Event, ImportLutAssetArgs, KinewrightMcp, LegacyLookConversion, LookAssetContext,
    LookComparison, LutAsset, MAIN_TIMELINE, MATTE_INVERT_PARAMETER, MatteComparison, McpError,
    Operation, ParamValue, PathBuf, PlanShotMatchArgs, PrimaryCorrectionPlanArgs, PrimaryPlanError,
    RenderColorProofArgs, STORYBOARD_GUTTER, ScopeError, TimeCode, TimelineRevision,
    VideoScopesArgs, VideoScopesV2Args, active_layer_source_classification, analyze_color_shot,
    apply_batch, color_context_value_with_assumptions, color_context_value_with_options,
    color_node_manifest, compose_contact_sheet, core_refusal_text, effect_chain_manifest,
    encode_png, error_structured, error_text, get_color_qc, legacy_look_conversion,
    legacy_stage_warnings, look_assets_value, media_refusal_code, plan_primary_correction,
    plan_shot_match, raw_only_conflict, revision_conflict_text, success_structured,
    video_scopes_v2,
};
use base64::Engine as _;

impl KinewrightMcp {
    pub(super) fn color_context(
        &self,
        args: &ColorContextArgs,
    ) -> Result<CallToolResult, McpError> {
        if let Some(conflict) = raw_only_conflict(args) {
            return Ok(error_structured(
                conflict["message"].as_str().unwrap_or_default().to_owned(),
                conflict,
            ));
        }
        let (revision, document) = self.snapshot()?;
        let looks = self.look_context(&document);
        let value = if args.raw_only {
            color_context_value_with_options(
                revision,
                &document,
                None,
                &args.asset_ids,
                true,
                &looks,
            )
        } else {
            color_context_value_with_assumptions(
                revision,
                &document,
                args.profile_assumption,
                &args.asset_ids,
                &looks,
            )
        };
        Ok(success_structured(
            format!(
                "timeline_revision={} assets={} working={} monitoring={} delivery={}\n{}",
                revision,
                value["assets"].as_array().map_or(0, Vec::len),
                value["color_context"]["working"],
                value["color_context"]["monitoring"],
                value["color_context"]["delivery"],
                value,
            ),
            value,
        ))
    }

    pub(super) fn primary_correction_plan(
        &self,
        args: &PrimaryCorrectionPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        let plan = match plan_primary_correction(&document, actual_revision, args) {
            Ok(plan) => plan,
            Err(PrimaryPlanError::RevisionConflict { expected, actual }) => {
                return Ok(revision_conflict_text(expected, actual));
            }
            Err(error) => {
                return Ok(error_structured(
                    format!("primary correction plan rejected: {error}"),
                    serde_json::json!({
                        "code": error.code(),
                        "message": error.to_string(),
                        "details": error.details(),
                        "evidence_only": true,
                        "applied": false,
                    }),
                ));
            }
        };
        let operations = serde_json::to_value(&plan.operations)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let value = serde_json::json!({
            "timeline_revision": plan.expected_revision.0,
            "clip_id": plan.clip_id.0,
            "effect_id": plan.effect_id.0,
            "target_effect_id": plan.target_effect_id().map(|effect| effect.0),
            "created_new_node": plan.created_new_node,
            "existing_primary_node_count": plan.existing_primary_node_count,
            "no_change": plan.no_change,
            "warnings": plan.warnings,
            "source_profile": plan.source_profile.id(),
            "profile_assumption": plan.profile_assumption,
            "evidence_only": true,
            "applied": false,
            "before": {
                "primary_node_count": plan.existing_primary_node_count,
            },
            "after": {
                "primary_node_count": plan.existing_primary_node_count
                    + usize::from(plan.created_new_node),
            },
            "requested_parameters": plan.requested_parameters,
            "resolved_parameters": plan.resolved_parameters,
            "operations": operations,
            "next": "Review these exact operations; submit them through prepare_edit_plan at the same revision if the edit is requested.",
        });
        Ok(success_structured(
            format!(
                "prepared evidence-only primary correction for clip {} at revision {}; no operation was applied",
                plan.clip_id, plan.expected_revision
            ),
            value,
        ))
    }

    /// Derive the CC4 LUT store from the published project path.
    ///
    /// `None` means the project has never been saved, which is a distinct
    /// state from a store that exists but cannot be used: the outer `Option`
    /// answers "is there a project path", the inner `Result` answers "is its
    /// derived root usable" (CC4 §2.2).
    pub(super) fn lut_store(
        &self,
    ) -> Option<Result<kinewright_media::LutStore, kinewright_core::MediaError>> {
        self.project_path()
            .map(|path| kinewright_media::LutStore::for_project(&path))
    }

    /// Snapshot the document's LUT assets together with their live
    /// availability, resolved through the store when one is known.
    pub(super) fn look_context(&self, document: &Document) -> LookAssetContext {
        match self.lut_store() {
            Some(Ok(store)) => {
                let resolver = store.availability_resolver();
                LookAssetContext::new(
                    document,
                    Some(store.root().to_path_buf()),
                    Some(&resolver as &dyn Fn(&_) -> _),
                )
            }
            Some(Err(_)) | None => LookAssetContext::document_only(document),
        }
    }

    /// CC4 §8 `list_look_assets`: the built-in catalogue plus every project
    /// asset with its identity, provenance, availability, and references.
    pub(super) fn list_look_assets(&self) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let looks = self.look_context(&document);
        let value = look_assets_value(revision, &document, &looks);
        Ok(success_structured(
            format!(
                "timeline_revision={} builtin_looks={} project_lut_assets={} store_root={}",
                revision,
                kinewright_media::BuiltinLook::ALL.len(),
                document.lut_assets.len(),
                looks.store_root().map_or_else(
                    || "none (project not saved)".to_owned(),
                    |root| root.display().to_string()
                ),
            ),
            value,
        ))
    }

    /// CC4 §8 `import_lut_asset`: the only path that can create a `LutAsset`.
    ///
    /// The confirmation is requested **before the first byte is read**, so a
    /// refused import leaves no store file and no document change (CC4 §13).
    #[allow(clippy::too_many_lines)]
    pub(super) fn import_lut_asset(
        &self,
        args: &ImportLutAssetArgs,
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        if args.expected_revision != actual_revision {
            return Ok(lut_revision_conflict(
                "import_lut_asset",
                args.expected_revision,
                actual_revision,
            ));
        }
        let Some(store) = self.lut_store() else {
            return Ok(lut_import_error(
                "project_not_saved",
                "the project has never been saved, so it has no LUT store root",
                &serde_json::json!({
                    "field": "project_path",
                    "observed": serde_json::Value::Null,
                    "allowed": "a saved project file path such as <dir>/<stem>.kinewright",
                    "recovery_action": "Save the project first; the store root is <dir>/<stem>.kinewright-assets and is derived from the project path at runtime.",
                }),
            ));
        };
        let store = match store {
            Ok(store) => store,
            Err(error) => {
                return Ok(lut_store_error_result("import_lut_asset", &error));
            }
        };
        let observed_bytes = std::fs::symlink_metadata(&args.path)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map(|metadata| metadata.len());
        let primaries = match args.authored_space {
            kinewright_core::WorkingSpace::Sdr709 => "Rec.709",
            kinewright_core::WorkingSpace::Hdr2020 => "Rec.2020",
        };
        let description = format!(
            "Import {} ({}) as a {primaries} LUT into {}?",
            args.path.display(),
            observed_bytes.map_or_else(
                || "size unknown".to_owned(),
                |bytes| format!("{bytes} byte(s)")
            ),
            store.luts_dir().display(),
        );
        if let Err(reason) = self.confirmations.confirm("import_lut_asset", description) {
            return Ok(lut_import_error(
                "import_refused",
                &format!("refused destructive tool import_lut_asset: {reason}"),
                &serde_json::json!({
                    "field": "confirmation",
                    "observed": reason,
                    "allowed": "an approved confirmation",
                    "recovery_action": "Ask the operator to approve the import, then resend at the current timeline_revision.",
                    "reason": reason,
                    "store_file_written": false,
                    "document_changed": false,
                }),
            ));
        }
        let import = match store.import_lut_asset(&args.path) {
            Ok(import) => import,
            Err(error) => return Ok(lut_store_error_result("import_lut_asset", &error)),
        };
        if let Some(existing) = document.lut_assets.iter().find(|asset| {
            asset.sha256 == import.sha256 && asset.authored_space == args.authored_space
        }) {
            let looks = self.look_context(&document);
            return Ok(success_structured(
                format!(
                    "LUT asset {} \"{}\" already records sha256={}; reused the existing record instead of registering a second one",
                    existing.id, existing.title, existing.sha256
                ),
                serde_json::json!({
                    "timeline_revision": actual_revision.0,
                    "lut_asset": looks.asset_summary(existing),
                    "reused_existing_asset": true,
                    "applied": false,
                    "next": "Bind the asset with plan_technical_lut or plan_creative_look, then submit the returned operations through prepare_edit_plan.",
                }),
            ));
        }
        let lut_asset_id = match document.next_lut_asset_id() {
            Ok(id) => id,
            Err(error) => {
                return Ok(lut_import_error(
                    "lut_asset_id_exhausted",
                    &error.to_string(),
                    &serde_json::json!({
                        "field": "lut_asset_id",
                        "observed": "exhausted",
                        "allowed": format!("1..={}", kinewright_core::LUT_ASSET_ID_MAX),
                        "recovery_action": "Remove unused LUT asset records before importing another look.",
                    }),
                ));
            }
        };
        let store_path = store.path_for(&import.sha256).ok();
        let mut asset = import.into_lut_asset(lut_asset_id);
        asset.authored_space = args.authored_space;
        if let Some(title) = args.title.as_ref().map(|title| title.trim())
            && !title.is_empty()
        {
            title.clone_into(&mut asset.title);
        }
        let summary = serde_json::json!({
            "lut_asset_id": asset.id.0,
            "authored_space": asset.authored_space,
            "title": asset.title,
            "sha256": asset.sha256,
            "kind": asset.kind.as_str(),
            "size": asset.size,
            "byte_len": asset.byte_len,
            "domain_min_millionths": asset.domain_min_millionths,
            "domain_max_millionths": asset.domain_max_millionths,
            "store_path": store_path,
            "store_root": store.root(),
        });
        let result = self.apply_operation(
            "import_lut_asset",
            args.expected_revision,
            Operation::AddLutAsset { asset },
        );
        if result.is_error == Some(true) {
            return Ok(result);
        }
        Ok(success_structured(
            format!(
                "imported LUT asset {} \"{}\" sha256={} into {}",
                summary["lut_asset_id"],
                summary["title"].as_str().unwrap_or_default(),
                summary["sha256"].as_str().unwrap_or_default(),
                store.luts_dir().display(),
            ),
            serde_json::json!({
                "timeline_revision": args.expected_revision.0,
                "lut_asset": summary,
                "reused_existing_asset": false,
                "applied": true,
                "next": "Bind the asset with plan_technical_lut or plan_creative_look, then submit the returned operations through prepare_edit_plan.",
            }),
        ))
    }

    /// Commit a trusted import or conversion batch. Only store-verified
    /// records can enter the catalog through this path.
    pub(super) fn apply_asset_batch(
        &self,
        tool: &str,
        expected_revision: TimelineRevision,
        operations: &[Operation],
    ) -> Result<Result<TimelineRevision, CallToolResult>, McpError> {
        if let Some(endpoint) = &self.task_endpoint {
            let (_, document) = self.snapshot()?;
            if let Err(error) = endpoint.validate_batch(&document, operations) {
                return Ok(Err(error_text(error)));
            }
        }
        if let Err(error) = self.check_batch_history(operations) {
            return Ok(Err(error_text(error)));
        }
        let event = match self.core.request(Command::DoBatchIfRevision {
            expected: expected_revision,
            operations: operations.to_vec(),
        }) {
            Ok(event) => event,
            Err(error) => return Ok(Err(core_refusal_text(&error))),
        };
        Ok(match event {
            Event::DocumentChanged { doc, revision, .. } => {
                if self.publish_to_playback {
                    self.playback.set_document(doc);
                }
                Ok(revision)
            }
            Event::BatchRejected { error, .. } => Err(lut_tool_error(
                tool,
                "core_rejected",
                &error.to_string(),
                &serde_json::json!({
                    "field": "operations",
                    "observed": error.to_string(),
                    "allowed": "a batch Core validates against the current document",
                    "recovery_action": "Check the asset table and timeline revision before retrying.",
                }),
            )),
            Event::RevisionConflict {
                expected, actual, ..
            } => Err(lut_revision_conflict(tool, expected, actual)),
            _ => Err(lut_tool_error(
                tool,
                "core_rejected",
                "Core returned the wrong batch result",
                &serde_json::json!({
                    "field": "operations",
                    "observed": "an unexpected Core event",
                    "allowed": "a document change, a rejection, or a revision conflict",
                    "recovery_action": "Call get_timeline_state and retry.",
                }),
            )),
        })
    }

    /// CC4 §9 `convert_legacy_look`: the only agent path from a legacy
    /// compatibility stage to a managed `creative_look`.
    ///
    /// `get_color_context.legacy_look_conversions` publishes the exact batch
    /// each legacy node needs, but for a `look_lut` whose built-in is not
    /// registered yet that batch opens with `AddLutAsset`, which is refused on
    /// every plan path by design (CC4 §8) — so the evidence was unsubmittable.
    /// This tool performs the batch server-side under the same revision gate:
    ///
    /// - `look_lut`: resolve `preset_token` to a built-in, reuse an already
    ///   registered record with the same content hash or register the bake,
    ///   then convert. No filesystem access at all.
    /// - `cube_lut`: import the node's external `path` into the project store
    ///   through the same confirmation path as `import_lut_asset` — the
    ///   operator is asked **before the first byte is read** — then convert.
    ///
    /// The conversion is deliberately not bit-identical to the legacy stage
    /// (CC4 §9.3), which is why it is an explicit, confirmed, undoable action
    /// and never happens on load.
    #[allow(clippy::too_many_lines)]
    pub(super) fn convert_legacy_look(
        &self,
        args: &ConvertLegacyLookArgs,
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        if args.expected_revision != actual_revision {
            return Ok(lut_revision_conflict(
                "convert_legacy_look",
                args.expected_revision,
                actual_revision,
            ));
        }
        let conversion = match legacy_look_conversion(&document, args.clip_id, args.effect_id) {
            Ok(conversion) => conversion,
            Err(error) => {
                return Ok(lut_tool_error(
                    "convert_legacy_look",
                    error.code(),
                    &error.to_string(),
                    &serde_json::json!({
                        "field": error.field(),
                        "observed": error.observed(),
                        "allowed": error.allowed(),
                        "recovery_action": error.recovery_action(),
                        "clip_id": args.clip_id.0,
                        "effect_id": args.effect_id.0,
                    }),
                ));
            }
        };
        let (operations, summary) = match conversion {
            LegacyLookConversion::Builtin {
                operations,
                builtin_name,
                lut_asset,
                mix_basis_points,
                reused_existing_asset,
            } => {
                let summary = serde_json::json!({
                    "source": "builtin",
                    "builtin_name": builtin_name,
                    "lut_asset_id": lut_asset.0,
                    "mix_basis_points": mix_basis_points,
                    "reused_existing_asset": reused_existing_asset,
                    "store_file_written": false,
                });
                (operations, summary)
            }
            LegacyLookConversion::NeedsImport {
                path,
                mix_basis_points,
            } => match self.import_legacy_look_path(&document, &path) {
                Err(refusal) => return Ok(refusal),
                Ok((asset, register, reused_existing_asset, store_root)) => {
                    let lut_asset = asset.id;
                    let mut operations = Vec::new();
                    if let Some(asset) = register {
                        operations.push(Operation::AddLutAsset { asset });
                    }
                    let shot = document
                        .timeline_of_clip(args.clip_id)
                        .unwrap_or(MAIN_TIMELINE);
                    operations.push(
                        Operation::ConvertLegacyLook {
                            clip: args.clip_id,
                            effect: args.effect_id,
                            lut_asset,
                            mix_basis_points,
                        }
                        .inside(shot),
                    );
                    let summary = serde_json::json!({
                        "source": "imported",
                        "source_path": path,
                        "lut_asset_id": lut_asset.0,
                        "title": asset.title,
                        "sha256": asset.sha256,
                        "kind": asset.kind.as_str(),
                        "size": asset.size,
                        "byte_len": asset.byte_len,
                        "mix_basis_points": mix_basis_points,
                        "reused_existing_asset": reused_existing_asset,
                        "store_file_written": true,
                        "store_root": store_root,
                    });
                    (operations, summary)
                }
            },
        };
        let applied_operations = serde_json::to_value(&operations)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let revision = match self.apply_asset_batch(
            "convert_legacy_look",
            args.expected_revision,
            &operations,
        )? {
            Ok(revision) => revision,
            Err(rejection) => return Ok(rejection),
        };
        let (_, converted) = self.snapshot()?;
        let looks = self.look_context(&converted);
        let lut_asset_id = summary["lut_asset_id"]
            .as_u64()
            .map(kinewright_core::LutAssetId);
        Ok(success_structured(
            format!(
                "converted legacy {} on clip {} effect {} into a managed creative_look at revision {revision}",
                summary["source"].as_str().unwrap_or_default(),
                args.clip_id,
                args.effect_id,
            ),
            serde_json::json!({
                "timeline_revision": revision.0,
                "clip_id": args.clip_id.0,
                "effect_id": args.effect_id.0,
                "conversion": summary,
                "lut_asset": lut_asset_id
                    .and_then(|id| looks.asset(id).map(|asset| looks.asset_summary(asset))),
                "operations": applied_operations,
                "applied": true,
                "bit_identical_to_legacy": false,
                "next": "Render render_color_proof with this clip's new creative_look effect_id to see the deliberate difference from the legacy stage (CC4 §9.3); undo restores the legacy node.",
            }),
        ))
    }

    /// Import one legacy `cube_lut`'s external path into the project store,
    /// behind the same confirmation `import_lut_asset` uses.
    ///
    /// Returns the record to reference, the record to register (`None` when an
    /// existing asset already carries these bytes), whether it was reused, and
    /// the store root. The outer `Err` is a ready-to-return refusal.
    #[allow(clippy::type_complexity)]
    pub(super) fn import_legacy_look_path(
        &self,
        document: &Document,
        path: &str,
    ) -> Result<(LutAsset, Option<LutAsset>, bool, PathBuf), CallToolResult> {
        let source = PathBuf::from(path);
        let Some(store) = self.lut_store() else {
            return Err(lut_tool_error(
                "convert_legacy_look",
                "project_not_saved",
                "the project has never been saved, so it has no LUT store root to import this legacy .cube into",
                &serde_json::json!({
                    "field": "project_path",
                    "observed": serde_json::Value::Null,
                    "allowed": "a saved project file path such as <dir>/<stem>.kinewright",
                    "recovery_action": "Save the project first; the store root is <dir>/<stem>.kinewright-assets and is derived from the project path at runtime.",
                    "source_path": path,
                }),
            ));
        };
        let store = match store {
            Ok(store) => store,
            Err(error) => {
                return Err(lut_store_error_result("convert_legacy_look", &error));
            }
        };
        let observed_bytes = std::fs::symlink_metadata(&source)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map(|metadata| metadata.len());
        let description = format!(
            "The agent wants to convert a legacy cube_lut node into a managed creative_look. That imports the LUT file {} ({}) into this project's LUT store at {}. The bytes are copied under the project directory and registered as an undoable AddLutAsset operation.",
            source.display(),
            observed_bytes.map_or_else(
                || "size unknown".to_owned(),
                |bytes| format!("{bytes} byte(s)")
            ),
            store.luts_dir().display(),
        );
        if let Err(reason) = self
            .confirmations
            .confirm("convert_legacy_look", description)
        {
            return Err(lut_tool_error(
                "convert_legacy_look",
                "import_refused",
                &format!("refused destructive tool convert_legacy_look: {reason}"),
                &serde_json::json!({
                    "field": "confirmation",
                    "observed": reason,
                    "allowed": "an approved confirmation",
                    "recovery_action": "Ask the operator to approve the import, then resend at the current timeline_revision.",
                    "reason": reason,
                    "store_file_written": false,
                    "document_changed": false,
                    "source_path": path,
                }),
            ));
        }
        let import = match store.import_lut_asset(&source) {
            Ok(import) => import,
            Err(error) => return Err(lut_store_error_result("convert_legacy_look", &error)),
        };
        // Content addressing again: the same bytes are the same asset.
        if let Some(existing) = document.lut_assets.iter().find(|asset| {
            asset.sha256 == import.sha256
                && asset.authored_space == kinewright_core::WorkingSpace::Sdr709
        }) {
            return Ok((existing.clone(), None, true, store.root().to_path_buf()));
        }
        let lut_asset_id = match document.next_lut_asset_id() {
            Ok(id) => id,
            Err(error) => {
                return Err(lut_tool_error(
                    "convert_legacy_look",
                    "lut_asset_id_exhausted",
                    &error.to_string(),
                    &serde_json::json!({
                        "field": "lut_asset_id",
                        "observed": "exhausted",
                        "allowed": format!("1..={}", kinewright_core::LUT_ASSET_ID_MAX),
                        "recovery_action": "Remove unused LUT asset records before converting another look.",
                    }),
                ));
            }
        };
        let asset = import.into_lut_asset(lut_asset_id);
        Ok((
            asset.clone(),
            Some(asset),
            false,
            store.root().to_path_buf(),
        ))
    }

    /// Render one evidence-only managed colour-node proposal (CC3 §8, CC4 §8).
    ///
    /// Every node planner shares this response shape so an agent that learned
    /// `plan_color_wheels` can read a `plan_creative_look` result unchanged.
    pub(super) fn color_node_plan<Plan>(
        &self,
        tool: &str,
        plan: Plan,
    ) -> Result<CallToolResult, McpError>
    where
        Plan: FnOnce(&Document, TimelineRevision) -> Result<ColorNodePlan, ColorNodePlanError>,
    {
        let (actual_revision, document) = self.snapshot()?;
        let plan = match plan(&document, actual_revision) {
            Ok(plan) => plan,
            Err(ColorNodePlanError::RevisionConflict { expected, actual }) => {
                return Ok(revision_conflict_text(expected, actual));
            }
            Err(error) => {
                return Ok(error_structured(
                    format!("{tool} rejected: {error}"),
                    serde_json::json!({
                        "code": error.code(),
                        "message": error.to_string(),
                        "details": error.details(),
                        "evidence_only": true,
                        "applied": false,
                    }),
                ));
            }
        };
        let operations = serde_json::to_value(&plan.operations)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let value = serde_json::json!({
            "timeline_revision": plan.expected_revision.0,
            "expected_revision": plan.expected_revision.0,
            "clip_id": plan.clip_id.0,
            "kind": plan.kind.effect_name(),
            "effect_id": plan.effect_id.0,
            "target_effect_id": plan.target_effect_id().map(|effect| effect.0),
            "created_new_node": plan.created_new_node,
            "targets_existing_node": plan.targets_existing_node,
            "existing_color_node_count": plan.existing_color_node_count,
            "existing_nodes_of_kind": plan.existing_nodes_of_kind,
            "color_node_limit_per_layer": kinewright_core::COLOR_NODE_LIMIT_PER_LAYER,
            "no_change": plan.no_change,
            "warnings": plan.warnings,
            "assumptions": plan.assumptions,
            "source_profile": plan.source_profile.id(),
            "profile_assumption": plan.profile_assumption,
            "evidence_only": true,
            "applied": false,
            "before": {
                "color_node_count": plan.existing_color_node_count,
                "nodes_of_kind": plan.existing_nodes_of_kind,
            },
            "after": {
                "color_node_count": plan.existing_color_node_count
                    + usize::from(plan.created_new_node),
                "nodes_of_kind": plan.existing_nodes_of_kind
                    + usize::from(plan.created_new_node),
            },
            "requested_parameters": plan.requested_parameters,
            "resolved_parameters": plan.resolved_parameters,
            "requested_curves": plan.requested_curves,
            "resolved_curves": plan.resolved_curves,
            "insert_index": plan.insert_index,
            "lut_asset": plan.lut_asset,
            "lut_node_limit_per_layer": kinewright_core::LUT_NODE_LIMIT_PER_LAYER,
            "role": plan.kind.role(),
            "color_stage": plan.kind.stage().as_str(),
            "operations": operations,
            "next": "Review these exact operations; submit them through prepare_edit_plan at the same revision if the edit is requested.",
        });
        let mut value = value;
        if let Some(object) = value.as_object_mut() {
            for (key, field) in [
                ("matte", plan.matte),
                ("predicted_coverage", plan.predicted_coverage),
                ("sample_roi_evidence", plan.sample_evidence),
            ] {
                if let Some(field) = field {
                    object.insert(key.to_owned(), field);
                }
            }
        }
        Ok(success_structured(
            format!(
                "prepared evidence-only {} proposal for clip {} at revision {}; no operation was applied",
                plan.kind.effect_name(),
                plan.clip_id,
                plan.expected_revision
            ),
            value,
        ))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn render_color_proof(
        &self,
        args: &RenderColorProofArgs,
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.preview_snapshot()?;
        let looks = self.look_context(&document);
        if let Some(effect) = args.effect_id
            && !args.parameters.is_empty()
        {
            return Ok(color_proof_error_result(
                ColorProofError::LookProofParametersConflict { effect },
            ));
        }
        if args.look_comparison.is_some() && args.effect_id.is_none() {
            return Ok(color_proof_error_result(
                ColorProofError::LookComparisonRequiresEffectId,
            ));
        }
        if args.matte_comparison.is_some() && args.effect_id.is_none() {
            return Ok(color_proof_error_result(
                ColorProofError::MatteComparisonRequiresEffectId,
            ));
        }
        if args.matte_comparison.is_some() && args.look_comparison.is_some() {
            return Ok(color_proof_error_result(
                ColorProofError::MatteComparisonConflictsWithLookComparison,
            ));
        }
        let stored_node = match args.effect_id {
            None => None,
            Some(effect_id) => {
                let Some(stored) = document
                    .clip(args.clip_id)
                    .and_then(|clip| clip.effects.iter().find(|effect| effect.id == effect_id))
                else {
                    return Ok(color_proof_error_result(
                        ColorProofError::ProofEffectNotFound {
                            clip: args.clip_id,
                            effect: effect_id,
                        },
                    ));
                };
                let Some(kind) = kinewright_core::classify_color_node(stored) else {
                    return Ok(color_proof_error_result(
                        ColorProofError::ProofEffectNotAColorNode {
                            effect: effect_id,
                            name: stored.name.clone(),
                        },
                    ));
                };
                if matches!(args.look_comparison, Some(LookComparison::Bypass))
                    && kind == ColorNodeKind::Primary
                {
                    return Ok(color_proof_error_result(
                        ColorProofError::LookBypassUnsupported {
                            effect: effect_id,
                            kind: kind.effect_name(),
                        },
                    ));
                }
                if args.matte_comparison.is_some() {
                    if !kind.supports_matte() {
                        return Ok(color_proof_error_result(
                            ColorProofError::MatteComparisonUnsupportedKind {
                                effect: effect_id,
                                kind: kind.effect_name(),
                            },
                        ));
                    }
                    let clip_local = args
                        .timecode
                        .0
                        .checked_sub(
                            document
                                .clip(args.clip_id)
                                .map_or(0, |clip| clip.timeline_start.0),
                        )
                        .map_or(TimeCode::ZERO, TimeCode);
                    // MO1 R4: a disabled node renders no matte to partition.
                    if !stored.is_enabled_at(clip_local) {
                        return Ok(color_proof_error_result(
                            ColorProofError::MatteComparisonNodeDisabled { effect: effect_id },
                        ));
                    }
                    if !kinewright_core::MatteParams::from_effect(&stored.evaluated_at(clip_local))
                        .has_matte()
                    {
                        return Ok(color_proof_error_result(
                            ColorProofError::MatteComparisonNoMatte { effect: effect_id },
                        ));
                    }
                }
                Some((effect_id, kind))
            }
        };
        let plan_args = PrimaryCorrectionPlanArgs::from(args);
        let plan = match plan_primary_correction(&document, actual_revision, &plan_args) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(color_proof_error_result(ColorProofError::from(error)));
            }
        };
        let look_comparison = args.look_comparison.unwrap_or(LookComparison::After);
        if let Err(error) = kinewright_media::validate_managed_context(&document) {
            return Ok(color_proof_error_result(
                ColorProofError::PipelineIncompatible {
                    reason: error.to_string(),
                },
            ));
        }
        let management = &document.color_context.management;
        if args.timecode < TimeCode::ZERO || args.timecode >= document.duration {
            return Ok(color_proof_error_result(
                ColorProofError::ProjectFrameOutOfRange {
                    frame: args.timecode,
                    duration: document.duration,
                },
            ));
        }
        let Some(clip) = document.clip(args.clip_id) else {
            return Ok(color_proof_error_result(ColorProofError::Primary(
                PrimaryPlanError::MissingClip(args.clip_id),
            )));
        };
        let clip_duration = match document.clip_duration(clip) {
            Ok(duration) => duration,
            Err(error) => {
                return Ok(color_proof_error_result(
                    ColorProofError::ClipTimingInvalid {
                        clip: args.clip_id,
                        reason: error.to_string(),
                    },
                ));
            }
        };
        let Some(clip_end) = clip.timeline_start.checked_add(clip_duration) else {
            return Ok(color_proof_error_result(
                ColorProofError::ClipTimingInvalid {
                    clip: args.clip_id,
                    reason: "clip end overflowed".to_owned(),
                },
            ));
        };
        if args.timecode < clip.timeline_start || args.timecode >= clip_end {
            return Ok(color_proof_error_result(
                ColorProofError::ClipFrameOutOfRange {
                    clip: args.clip_id,
                    frame: args.timecode,
                    start: clip.timeline_start,
                    end: clip_end,
                },
            ));
        }
        let Some(asset) = document.asset(clip.asset) else {
            return Ok(color_proof_error_result(ColorProofError::Primary(
                PrimaryPlanError::MissingAsset {
                    clip: args.clip_id,
                    asset: clip.asset,
                },
            )));
        };
        let active_visual_layers =
            match kinewright_media::visual_layers_at(&document, args.timecode) {
                Ok(layers) => layers,
                Err(error) => {
                    return Ok(color_proof_error_result(ColorProofError::from_media_error(
                        "visual_layer_resolution",
                        error,
                    )));
                }
            };
        let mut active_rendered_layers = Vec::new();
        let mut active_rendered_sources = Vec::new();
        let mut unsupported_layer_warnings = Vec::new();
        let mut blocking_layer_source: Option<(ClipId, AssetId, ColorSourceError)> = None;
        let mut selected_clip_is_rendered = false;
        for (inside, layer) in with_shot_layers(active_visual_layers) {
            let (track_id, clip_id, asset_id) = match &layer {
                kinewright_media::TimelineVisualLayer::Video(layer) => (
                    layer.source.track,
                    layer.source.clip,
                    Some(layer.source.asset),
                ),
                kinewright_media::TimelineVisualLayer::Title(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Solid(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Adjustment(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Shape(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Model(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Particles(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Composite(layer) => {
                    (layer.track, layer.clip, None)
                }
                kinewright_media::TimelineVisualLayer::Matted(_) => {
                    unreachable!("with_shot_layers takes these apart")
                }
            };
            let Some(timeline_clip) = Self::document_clip_on_track(&document, track_id, clip_id)
            else {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "visual_layer_resolution",
                    message: format!(
                        "production visual resolver returned track {track_id} clip {clip_id}, but that clip is not present in the document"
                    ),
                }));
            };
            if timeline_clip.id == args.clip_id {
                selected_clip_is_rendered = true;
            }
            let Some(asset_id) = asset_id else {
                let kinewright_media::TimelineVisualLayer::Title(title_layer) = &layer else {
                    // MO2 R3/R18: solids and adjustments are generated layers
                    // with no source to classify; the proof names their kind
                    // and the stack the render runs.
                    let content = match &timeline_clip.content {
                        ClipContent::Solid(_) => "solid",
                        ClipContent::Composite(_) => "composite",
                        ClipContent::Shape(_) => "shape",
                        ClipContent::Model(_) => "model",
                        ClipContent::Particles(_) => "particles",
                        _ => "adjustment",
                    };
                    active_rendered_layers.push(placed_layer(
                        inside,
                        &layer,
                        serde_json::json!({
                            "track_id": track_id.0,
                            "clip_id": clip_id.0,
                            "content": content,
                            "effects": proof_effect_manifest(layer.effects()),
                            "color_nodes": proof_color_node_manifest(layer.effects(), &looks),
                            "legacy_stage_warnings": legacy_stage_warnings(timeline_clip),
                        }),
                    ));
                    unsupported_layer_warnings.extend(Self::layer_compatibility_warnings(
                        track_id,
                        timeline_clip,
                        None,
                    ));
                    continue;
                };
                let ClipContent::Title(document_title) = &timeline_clip.content else {
                    return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                        stage: "visual_layer_resolution",
                        message: format!(
                            "production visual resolver returned a title layer for track {track_id} clip {clip_id}, but the document clip is not a title"
                        ),
                    }));
                };
                // The resolver has already picked the words and letters for
                // this frame.
                let expected_title = kinewright_core::Title {
                    words_revealed: title_layer.title.words_revealed,
                    words_revealed_curve: None,
                    lettering: title_layer.title.lettering.clone(),
                    ..document_title.clone()
                };
                if expected_title != title_layer.title {
                    return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                        stage: "visual_layer_resolution",
                        message: format!(
                            "production visual resolver returned title parameters that differ from track {track_id} clip {clip_id}"
                        ),
                    }));
                }
                active_rendered_layers.push(placed_layer(
                    inside,
                    &layer,
                    serde_json::json!({
                        "track_id": track_id.0,
                        "clip_id": clip_id.0,
                        "content": "title",
                        "title": title_layer.title,
                        "effects": proof_effect_manifest(&title_layer.effects),
                        "color_nodes": proof_color_node_manifest(&title_layer.effects, &looks),
                        "transition": {
                            "alpha": title_layer.transition.alpha,
                            "fade_mix": title_layer.transition.fade_mix,
                            "fade_white": title_layer.transition.fade_white,
                        },
                        "legacy_stage_warnings": legacy_stage_warnings(timeline_clip),
                    }),
                ));
                unsupported_layer_warnings.extend(Self::layer_compatibility_warnings(
                    track_id,
                    timeline_clip,
                    None,
                ));
                continue;
            };
            if timeline_clip.asset != asset_id {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "visual_layer_resolution",
                    message: format!(
                        "production visual resolver mapped track {track_id} clip {clip_id} to asset {asset_id}, but the document clip references asset {}",
                        timeline_clip.asset
                    ),
                }));
            }
            let Some(timeline_asset) = document.asset(asset_id) else {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "visual_layer_resolution",
                    message: format!(
                        "production visual resolver returned missing asset {asset_id} for track {track_id} clip {clip_id}"
                    ),
                }));
            };
            let availability = self.analysis.media_availability(timeline_asset);
            if !matches!(
                availability.kind,
                kinewright_core::MediaAvailabilityKind::OnlineVerified
                    | kinewright_core::MediaAvailabilityKind::OnlineUnverified
            ) {
                return Ok(color_proof_error_result(
                    ColorProofError::MediaUnavailable {
                        clip: timeline_clip.id,
                        asset: timeline_asset.id,
                        status: availability,
                    },
                ));
            }
            let kinewright_media::TimelineVisualLayer::Video(video_layer) = &layer else {
                unreachable!("only video layers include an asset id")
            };
            let content = match &timeline_clip.content {
                ClipContent::SampleAudio(_) => "sample_audio",
                ClipContent::Media => "media",
                ClipContent::Freeze(_) => "freeze",
                ClipContent::Title(_)
                | ClipContent::Adjustment
                | ClipContent::Solid(_)
                | ClipContent::Shape(_)
                | ClipContent::Model(_)
                | ClipContent::Particles(_)
                | ClipContent::Composite(_) => {
                    return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                        stage: "visual_layer_resolution",
                        message: format!(
                            "production visual resolver returned a source-backed layer for generated clip {clip_id} on track {track_id}"
                        ),
                    }));
                }
            };
            let interpretation = management.resolve_source(timeline_asset).ok();
            let (layer_source_status, layer_source_error) = active_layer_source_classification(
                &timeline_asset.color_description,
                interpretation.as_ref(),
            );
            if let Some(error) = layer_source_error
                && blocking_layer_source.is_none()
            {
                blocking_layer_source = Some((timeline_clip.id, timeline_asset.id, error));
            }
            unsupported_layer_warnings.extend(Self::layer_compatibility_warnings(
                track_id,
                timeline_clip,
                Some(timeline_asset.id),
            ));
            active_rendered_layers.push(placed_layer(inside, &layer, serde_json::json!({
                "track_id": track_id.0,
                "clip_id": clip_id.0,
                "content": content,
                "asset_id": timeline_asset.id.0,
                "source_frame": video_layer.source.source_at.0,
                "source_end": video_layer.source.source_end.0,
                "timeline_end": video_layer.source.timeline_end.0,
                "source": {
                    "raw_description": timeline_asset.color_description,
                    "interpretation": interpretation,
                    "provenance": timeline_asset.color_description.provenance,
                    "confidence_basis_points": timeline_asset.color_description.confidence_basis_points,
                    "status": layer_source_status,
                },
                "source_fingerprint": timeline_asset.source_fingerprint,
                "availability": availability,
                "effects": proof_effect_manifest(&video_layer.effects),
                "color_nodes": proof_color_node_manifest(&video_layer.effects, &looks),
                "transition": {
                    "alpha": video_layer.transition.alpha,
                    "fade_mix": video_layer.transition.fade_mix,
                    "fade_white": video_layer.transition.fade_white,
                },
                "legacy_stage_warnings": legacy_stage_warnings(timeline_clip),
            })));
            active_rendered_sources.push((track_id, timeline_clip, timeline_asset, availability));
        }
        if let Some((clip, asset, error)) = blocking_layer_source {
            return Ok(color_proof_error_result(
                ColorProofError::UnsupportedActiveLayerSource {
                    clip,
                    asset,
                    error,
                    layer_warnings: unsupported_layer_warnings,
                },
            ));
        }
        if !selected_clip_is_rendered {
            return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                stage: "selected_visual_layer",
                message: format!(
                    "selected clip {} is not an active rendered visual layer at project frame {}; an overlapping or higher-priority clip may obscure it",
                    args.clip_id, args.timecode
                ),
            }));
        }

        let scratch_document = |operations: &[Operation]| -> Result<Arc<Document>, String> {
            if operations.is_empty() {
                return Ok(Arc::clone(&document));
            }
            let mut candidate = (*document).clone();
            apply_batch(&mut candidate, operations).map_err(|error| error.to_string())?;
            Ok(Arc::new(candidate))
        };
        let mut cleared_keyframes: Vec<&'static str> = Vec::new();
        let clip_local = args
            .timecode
            .checked_sub(clip.timeline_start)
            .unwrap_or(TimeCode::ZERO);
        let (before_operations, after_operations) = match stored_node {
            None => (Vec::new(), plan.operations.clone()),
            Some((effect_id, _)) => {
                let remove = vec![Operation::RemoveEffect {
                    clip: args.clip_id,
                    effect: effect_id,
                }];
                let after = match (args.matte_comparison, look_comparison) {
                    (Some(MatteComparison::OutsideOnly), _) => {
                        let stored_effect = document.clip(args.clip_id).and_then(|clip| {
                            clip.effects.iter().find(|effect| effect.id == effect_id)
                        });
                        // Automation beats the stored static invert from the first keyframe.
                        let rendered_invert = stored_effect
                            .and_then(|effect| {
                                effect.integer_parameter_at(MATTE_INVERT_PARAMETER, clip_local)
                            })
                            .map_or_else(
                                || {
                                    stored_effect
                                        .map(kinewright_core::MatteParams::from_effect)
                                        .is_some_and(|matte| matte.is_inverted())
                                },
                                |value| value != 0,
                            );
                        let keyframed = stored_effect.is_some_and(|effect| {
                            effect
                                .keyframes
                                .get(MATTE_INVERT_PARAMETER)
                                .is_some_and(|curve| !curve.keyframes.is_empty())
                        });
                        if keyframed {
                            cleared_keyframes.push(MATTE_INVERT_PARAMETER);
                        }
                        let mut operations = Vec::new();
                        if keyframed {
                            operations.push(Operation::ClearEffectKeyframes {
                                clip: args.clip_id,
                                effect: effect_id,
                                name: MATTE_INVERT_PARAMETER.to_owned(),
                            });
                        }
                        operations.push(Operation::SetEffectParam {
                            clip: args.clip_id,
                            effect: effect_id,
                            name: MATTE_INVERT_PARAMETER.to_owned(),
                            value: ParamValue::Integer(i64::from(!rendered_invert)),
                        });
                        operations
                    }
                    (Some(MatteComparison::Coverage | MatteComparison::InsideOnly), _) => {
                        Vec::new()
                    }
                    (None, LookComparison::Before) => remove.clone(),
                    (None, LookComparison::After) => Vec::new(),
                    (None, LookComparison::Bypass) => vec![Operation::SetEffectParam {
                        clip: args.clip_id,
                        effect: effect_id,
                        name: kinewright_core::COLOR_NODE_BYPASS_PARAMETER.to_owned(),
                        value: ParamValue::Integer(1),
                    }],
                };
                (remove, after)
            }
        };
        let before_document = match scratch_document(&before_operations) {
            Ok(document) => document,
            Err(message) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "before_document",
                    message,
                }));
            }
        };
        let after_document = match scratch_document(&after_operations) {
            Ok(document) => document,
            Err(message) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "candidate_document",
                    message,
                }));
            }
        };
        let before = match self
            .analysis
            .monitor_proof_for_document(Arc::clone(&before_document), args.timecode)
        {
            Ok(proof) => proof,
            Err(error) => {
                return Ok(color_proof_error_result(
                    ColorProofError::from_proof_render_error(
                        "before",
                        error,
                        &looks,
                        stored_node.map(|(effect, _)| effect),
                    ),
                ));
            }
        };
        let after = match self
            .analysis
            .monitor_proof_for_document(Arc::clone(&after_document), args.timecode)
        {
            Ok(proof) => proof,
            Err(error) => {
                return Ok(color_proof_error_result(
                    ColorProofError::from_proof_render_error(
                        "after",
                        error,
                        &looks,
                        stored_node.map(|(effect, _)| effect),
                    ),
                ));
            }
        };
        if !before.metadata.full_resolution || !after.metadata.full_resolution {
            return Ok(color_proof_error_result(ColorProofError::InvalidImage {
                stage: "before_after",
                message: "managed monitor proof did not report full_resolution=true".to_owned(),
            }));
        }
        if before.metadata != after.metadata {
            return Ok(color_proof_error_result(ColorProofError::InvalidImage {
                stage: "before_after",
                message: format!(
                    "before/after renderer provenance differs: {:?} vs {:?}",
                    before.metadata, after.metadata
                ),
            }));
        }
        if before.image.width != document.resolution.0
            || before.image.height != document.resolution.1
            || after.image.width != document.resolution.0
            || after.image.height != document.resolution.1
        {
            return Ok(color_proof_error_result(ColorProofError::InvalidImage {
                stage: "before_after",
                message: format!(
                    "full-resolution proof raster must match document resolution {}x{}; before={}x{}, after={}x{}",
                    document.resolution.0,
                    document.resolution.1,
                    before.image.width,
                    before.image.height,
                    after.image.width,
                    after.image.height,
                ),
            }));
        }
        let mut after = after;
        let mut matte_coverage = None;
        if matches!(args.matte_comparison, Some(MatteComparison::Coverage))
            && let Some((effect_id, _)) = stored_node
        {
            let proof = match self.analysis.matte_proof_for_document(
                Arc::clone(&after_document),
                args.timecode,
                args.clip_id,
                effect_id,
            ) {
                Ok(proof) => proof,
                Err(error) => {
                    return Ok(color_proof_error_result(
                        ColorProofError::MatteProofUnavailable {
                            effect: effect_id,
                            message: error.to_string(),
                        },
                    ));
                }
            };
            if proof.coverage.width != before.image.width
                || proof.coverage.height != before.image.height
            {
                return Ok(color_proof_error_result(ColorProofError::InvalidImage {
                    stage: "matte_coverage",
                    message: format!(
                        "coverage raster {}x{} does not match the proof raster {}x{}",
                        proof.coverage.width,
                        proof.coverage.height,
                        before.image.width,
                        before.image.height,
                    ),
                }));
            }
            matte_coverage = kinewright_core::matte_coverage_statistics(&proof.coverage)
                .ok()
                .map(|statistics| {
                    serde_json::json!({
                        "statistics": statistics,
                        "covered_pixel_count": statistics.covered_pixel_count,
                        "matte_threshold": kinewright_core::MATTE_SCOPE_THRESHOLD,
                        "coverage_encoding": proof.metadata.coverage_encoding,
                        "coverage_scale": proof.metadata.coverage_scale,
                        "raster_aspect_millionths": proof.metadata.raster_aspect_millionths,
                    })
                });
            after.image = proof.coverage;
        }
        let bypass_matches_absent = match (look_comparison, stored_node) {
            (LookComparison::Bypass, Some((effect_id, _))) => {
                let absent = kinewright_media::sha256_bytes(&before.image.pixels);
                let bypassed = kinewright_media::sha256_bytes(&after.image.pixels);
                if absent != bypassed
                    || before.image.width != after.image.width
                    || before.image.height != after.image.height
                {
                    return Ok(color_proof_error_result(
                        ColorProofError::BypassNotLossless {
                            effect: effect_id,
                            absent_rgba8_pixels_sha256: absent,
                            bypass_rgba8_pixels_sha256: bypassed,
                            absent_raster: (before.image.width, before.image.height),
                            bypass_raster: (after.image.width, after.image.height),
                        },
                    ));
                }
                Some(true)
            }
            _ => None,
        };
        let objective = match color_proof_objective(&before.image, &after.image) {
            Ok(objective) => objective,
            Err(message) => {
                return Ok(color_proof_error_result(ColorProofError::InvalidImage {
                    stage: "before_after",
                    message,
                }));
            }
        };
        let sheet = match compose_contact_sheet(&[before.image.clone(), after.image.clone()]) {
            Ok(sheet) => sheet,
            Err(error) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "before_after_composition",
                    message: error.to_string(),
                }));
            }
        };
        let png = match encode_png(&sheet) {
            Ok(png) => png,
            Err(error) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "png_encoding",
                    message: error.to_string(),
                }));
            }
        };
        let before_png = match encode_png(&before.image) {
            Ok(png) => png,
            Err(error) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "before_png_encoding",
                    message: error.to_string(),
                }));
            }
        };
        let after_png = match encode_png(&after.image) {
            Ok(png) => png,
            Err(error) => {
                return Ok(color_proof_error_result(ColorProofError::RenderFailed {
                    stage: "after_png_encoding",
                    message: error.to_string(),
                }));
            }
        };
        let hashes = serde_json::json!({
            "before_rgba8_pixels_sha256": kinewright_media::sha256_bytes(&before.image.pixels),
            "after_rgba8_pixels_sha256": kinewright_media::sha256_bytes(&after.image.pixels),
            "before_png_bytes_sha256": kinewright_media::sha256_bytes(&before_png),
            "after_png_bytes_sha256": kinewright_media::sha256_bytes(&after_png),
            "contact_sheet_rgba8_pixels_sha256": kinewright_media::sha256_bytes(&sheet.pixels),
            "contact_sheet_png_bytes_sha256": kinewright_media::sha256_bytes(&png),
        });
        let operations = serde_json::to_value(&plan.operations)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let profile_assumption = plan.profile_assumption.map(|_| {
            serde_json::json!({
                "selected": "d65",
                "source": if args.profile_assumption.is_some() {
                    "explicit"
                } else {
                    "application_profile_assumption"
                },
            })
        });
        let clip_local_frame = args
            .timecode
            .checked_sub(clip.timeline_start)
            .unwrap_or(TimeCode::ZERO);
        let matte_comparison_manifest = args.matte_comparison.map(|variant| {
            serde_json::json!({
                "variant": variant.as_str(),
                "effect_id": stored_node.map(|(effect_id, _)| effect_id.0),
                "kind": stored_node.map(|(_, kind)| kind.effect_name()),
                "after_cell": match variant {
                    MatteComparison::Coverage => "the CC5 §4.1 coverage image, R = G = B = round(255 * m), alpha 255",
                    MatteComparison::InsideOnly => "the document as stored: the correction applies inside the matte and nowhere else",
                    MatteComparison::OutsideOnly => "a scratch copy with matte_invert toggled: the correction applies outside the matte and nowhere else",
                },
                "after_operations": after_operations,
                "cleared_keyframes": cleared_keyframes,
                "coverage": matte_coverage,
            })
        });
        let manifest = serde_json::json!({
            "timeline_revision": actual_revision.0,
            "clip_id": args.clip_id.0,
            "asset_id": asset.id.0,
            "active_rendered_layers": active_rendered_layers,
            "unsupported_layer_warnings": unsupported_layer_warnings,
            "active_rendered_sources": active_rendered_sources.iter().map(|(track_id, active_clip, active_asset, availability)| {
                serde_json::json!({
                    "track_id": track_id.0,
                    "clip_id": active_clip.id.0,
                    "content": match &active_clip.content {
                        ClipContent::SampleAudio(_) => "sample_audio",
                ClipContent::Media => "media",
                        ClipContent::Freeze(_) => "freeze",
                        ClipContent::Title(_) => "title",
                        ClipContent::Adjustment => "adjustment",
                        ClipContent::Solid(_) => "solid",
                        ClipContent::Composite(_) => "composite",
                        ClipContent::Shape(_) => "shape",
                        ClipContent::Model(_) => "model",
                        ClipContent::Particles(_) => "particles",
                    },
                    "asset_id": active_asset.id.0,
                    "source": {
                        "raw_description": active_asset.color_description,
                        "interpretation": management.resolve_source(active_asset).ok(),
                        "provenance": active_asset.color_description.provenance,
                        "confidence_basis_points": active_asset.color_description.confidence_basis_points,
                    },
                    "source_fingerprint": active_asset.source_fingerprint,
                    "availability": availability,
                    "legacy_stage_warnings": legacy_stage_warnings(active_clip),
                })
            }).collect::<Vec<_>>(),
            "project_frame": args.timecode.0,
            "clip_local_frame": clip_local_frame.0,
            "source_profile": plan.source_profile.id(),
            "source": {
                "raw_description": asset.color_description,
                "interpretation": management.resolve_source(asset).ok(),
                "provenance": asset.color_description.provenance,
                "confidence_basis_points": asset.color_description.confidence_basis_points,
                "profile_assumption": profile_assumption,
            },
            "profile_assumption": profile_assumption,
            "render_kind": before.metadata.render_kind,
            "renderer": "analysis.monitor_proof_for_document",
            "backend": before.metadata.backend,
            "adapter": before.metadata.adapter,
            "backend_provenance": {
                "backend": before.metadata.backend,
                "adapter": before.metadata.adapter,
                "software_fallback": before.metadata.software_fallback,
            },
            "software_fallback": before.metadata.software_fallback,
            "gpu_claim": before.metadata.gpu_claim,
            "full_resolution": before.metadata.full_resolution,
            "cpu_reference": false,
            "decoded_delivery": false,
            "ordered_stage_names": crate::color_status::ordered_stage_names(management.working_reference.space),
            "legacy_stage_warnings": legacy_stage_warnings(clip),
            "color_context": {
                "pipeline_state": document.color_context.pipeline_state,
                "working": document.color_context.working,
                "monitoring": document.color_context.monitoring,
                "delivery": document.color_context.delivery,
            },
            "formats": {
                "input": {
                    "bit_depth": asset.color_description.bit_depth,
                    "range": asset.color_description.range,
                    "raster": asset.resolution,
                },
                "working": {
                    "bit_depth": document.color_context.working.bit_depth,
                    "range": document.color_context.working.range,
                },
                "monitoring": {
                    "bit_depth": document.color_context.monitoring.bit_depth,
                    "range": document.color_context.monitoring.range,
                },
                "delivery": {
                    "bit_depth": document.color_context.delivery.bit_depth,
                    "range": document.color_context.delivery.range,
                },
                "output": {
                    "bit_depth": "rgba8",
                    "range": document.color_context.monitoring.range,
                    "raster": [before.image.width, before.image.height],
                },
            },
            "sampling_region": {
                "project_frame": args.timecode.0,
                "clip_id": args.clip_id.0,
                "clip_local_frame": clip_local_frame.0,
            },
            "primary_correction": {
                "requested_parameters": plan.requested_parameters,
                "resolved_parameters": plan.resolved_parameters,
            },
            "look_comparison": stored_node.map(|(effect_id, kind)| serde_json::json!({
                "effect_id": effect_id.0,
                "kind": kind.effect_name(),
                "role": kind.role(),
                "color_stage": kind.stage().as_str(),
                "variant": look_comparison.as_str(),
                "before_variant": "absent",
                "bypass_matches_absent": bypass_matches_absent,
                "before_operations": before_operations,
                "after_operations": after_operations,
            })),
            "operations": operations,
            "evidence_only": true,
            "applied": false,
            "cells": [
                {
                    "cell": "before",
                    "label": "BEFORE",
                    "index": 0,
                    "x": 0,
                    "y": 0,
                    "width": before.image.width,
                    "height": before.image.height,
                },
                {
                    "cell": "after",
                    "label": "AFTER",
                    "index": 1,
                    "x": before.image.width.saturating_add(STORYBOARD_GUTTER),
                    "y": 0,
                    "width": after.image.width,
                    "height": after.image.height,
                },
            ],
            "sheet": {"width": sheet.width, "height": sheet.height},
            "hashes": hashes,
            "objective": objective,
            "next": "Review the mapped BEFORE/AFTER cells and exact unapplied operations; submit through prepare_edit_plan at the same revision only if the edit is requested.",
        });
        let mut manifest = manifest;
        let title = if management.working_reference.space == kinewright_core::WorkingSpace::Hdr2020
        {
            let preview = management
                .resolve_output(kinewright_core::DeliveryLane::PreviewSdr)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?;
            manifest["color_context"]["working_reference"] =
                serde_json::json!(management.working_reference);
            manifest["color_context"]["preview"] = serde_json::json!(preview);
            let tone = if preview.tone_intent.id == kinewright_core::IntentId::HardClipInspect {
                "Hard clip"
            } else {
                "EETF"
            };
            let gamut = if preview.gamut_intent.id == kinewright_core::IntentId::HardClipInspect {
                "Clip gamut"
            } else {
                "Compress gamut"
            };
            format!(
                "HDR colour proof · SDR preview · {} nits · {tone} · {gamut}",
                preview.target_peak_nits.unwrap_or(100)
            )
        } else {
            "CC1 colour proof".to_owned()
        };
        if let Some(matte_comparison) = matte_comparison_manifest
            && let Some(object) = manifest.as_object_mut()
        {
            object.insert("matte_comparison".to_owned(), matte_comparison);
        }
        let mut result = CallToolResult::success(vec![
            ContentBlock::text(format!(
                "{title} clip={} asset={} project_frame={} revision={} BEFORE|AFTER",
                args.clip_id, asset.id, args.timecode, actual_revision
            )),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]);
        result.structured_content = Some(manifest);
        Ok(result)
    }

    pub(super) fn video_scopes(&self, args: &VideoScopesArgs) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        if let Some(error) = self.document_availability_error(&document, "video scopes") {
            return Ok(error);
        }
        if args.timecode < TimeCode::ZERO || args.timecode >= document.duration {
            return Ok(error_text(format!(
                "frame {} is outside project range 0..{}",
                args.timecode.0, document.duration.0
            )));
        }
        let max_width = args.max_width.unwrap_or(512).clamp(32, 1_024);
        let bins = usize::from(args.bins.unwrap_or(64).clamp(16, 128));
        let image = match self
            .analysis
            .thumbnail_for_document(document, args.timecode, max_width)
        {
            Ok(image) => image,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let scopes = scope_data(&image, bins);
        Ok(success_structured(
            format!(
                "video scopes at project frame {} from {}x{} compositor output\n{}",
                args.timecode.0, image.width, image.height, scopes
            ),
            scopes,
        ))
    }

    pub(super) fn video_scopes_v2(
        &self,
        args: &VideoScopesV2Args,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        let label = if args.stage == kinewright_core::hdr_scopes::STAGE {
            "HDR scopes in nits"
        } else {
            "CC2 scopes"
        };
        match video_scopes_v2(&document, revision, self.analysis.as_ref(), args) {
            Ok(value) => Ok(success_structured(
                format!(
                    "{label} at timeline revision {revision}: {} sample(s), stage={}",
                    value["temporal"]["sample_count"], value["stage"]
                ),
                value,
            )),
            Err(error) => Ok(color_scope_error_result("get_video_scopes_v2", &error)),
        }
    }

    pub(super) fn analyze_color_shot(
        &self,
        args: &AnalyzeColorShotArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        match analyze_color_shot(&document, revision, self.analysis.as_ref(), args) {
            Ok(value) => Ok(success_structured(
                format!(
                    "evidence-only CC2 color analysis for clip {} at timeline revision {}; no operation was applied",
                    args.clip_id, revision
                ),
                value,
            )),
            Err(error) => Ok(color_scope_error_result("analyze_color_shot", &error)),
        }
    }

    /// Measure a single working frame for SDR or HDR delivery.
    ///
    /// The revision is read once and republished; nothing on this path can
    /// advance it, and the response says so at the top level.
    pub(super) fn color_qc(&self, args: &ColorQcArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        match get_color_qc(&document, revision, self.analysis.as_ref(), args) {
            Ok(value) => Ok(success_structured(
                format!(
                    "evidence-only {} colour QC at timeline revision {revision}, stage={}, project frame {}; no operation was applied",
                    if document.color_context.management.working_reference.space
                        == kinewright_core::WorkingSpace::Hdr2020
                    {
                        "HDR frame"
                    } else {
                        "CC6"
                    },
                    value["stage"]
                        .as_str()
                        .unwrap_or(kinewright_core::WORKING_PROOF_STAGE),
                    value["report"]["project_frame"]
                        .as_i64()
                        .unwrap_or_default()
                ),
                value,
            )),
            Err(error) => Ok(color_scope_error_result("get_color_qc", &error)),
        }
    }

    pub(super) fn plan_shot_match(
        &self,
        args: &PlanShotMatchArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        match plan_shot_match(&document, revision, self.analysis.as_ref(), args) {
            Ok(value) => Ok(success_structured(
                format!(
                    "evidence-only CC2 shot match at timeline revision {revision}; no operation was applied",
                ),
                value,
            )),
            Err(error) => Ok(color_scope_error_result("plan_shot_match", &error)),
        }
    }
}

/// One typed CC4 LUT rejection in the CC1/CC2 `field`/`observed`/`allowed`/
/// `recovery_action` shape.
pub(super) fn lut_tool_error(
    tool: &str,
    code: &str,
    message: &str,
    details: &serde_json::Value,
) -> CallToolResult {
    error_structured(
        format!("{tool} rejected: {message}"),
        serde_json::json!({
            "code": code,
            "message": message,
            "details": details,
            "applied": false,
        }),
    )
}

/// [`lut_tool_error`] bound to `import_lut_asset`.
pub(super) fn lut_import_error(
    code: &str,
    message: &str,
    details: &serde_json::Value,
) -> CallToolResult {
    lut_tool_error("import_lut_asset", code, message, details)
}

/// A revision conflict on a CC4 LUT tool, in the same structured shape as
/// every other rejection those tools return (CC4 §8).
pub(super) fn lut_revision_conflict(
    tool: &str,
    expected: TimelineRevision,
    actual: TimelineRevision,
) -> CallToolResult {
    lut_tool_error(
        tool,
        "revision_conflict",
        &format!("timeline revision conflict: expected {expected}, actual {actual}"),
        &serde_json::json!({
            "field": "expected_revision",
            "observed": expected.0,
            "allowed": actual.0,
            "recovery_action": "Call get_timeline_state, then resend at the current timeline_revision.",
            "expected_revision": expected.0,
            "actual_revision": actual.0,
        }),
    )
}

/// The trailing keys the two media LUT formatters append, in emission order.
///
/// `LutStoreError` renders `"<code>: <detail>; observed=<v>; allowed=<v>"` and
/// `LutParseError` renders `"<code>: observed=<v>; allowed=<v>; line=<n>"` (the
/// parser also tolerates the older space-separated spelling), so
/// a field is recognised only at a field boundary and only when followed by
/// `=` or a space.
pub(super) const LUT_ERROR_FIELD_KEYS: [&str; 3] = ["observed", "allowed", "line"];

/// The byte offset of `key` where it actually starts a field, or `None`.
///
/// A field starts at the beginning of the rendered remainder or immediately
/// after a `"; "` delimiter, and is always followed by `=` or a space. Bare
/// substring matching is wrong on both counts: `"line"` occurs inside a path
/// component such as `baseline`, and a value may itself contain `"; "`.
///
/// `allow_start_anchor` is what keeps a *value* from terminating itself. The
/// rendered remainder really can begin with a key — `LutParseError` leads with
/// `observed` — so offset 0 is a field boundary there. Inside an already
/// extracted value it is not: `observed=allowed=x` and
/// `observed line 1 2 3 4` both begin with another key's name, and anchoring
/// at 0 would cut them to the empty string.
pub(super) fn lut_error_field_start(
    text: &str,
    key: &str,
    allow_start_anchor: bool,
) -> Option<usize> {
    let followed_by_value = |rest: &str| matches!(rest.as_bytes().first(), Some(b'=' | b' '));
    if allow_start_anchor
        && let Some(rest) = text.strip_prefix(key)
        && followed_by_value(rest)
    {
        return Some(0);
    }
    let mut search = 0;
    while let Some(offset) = text[search..].find("; ") {
        let start = search + offset + "; ".len();
        if let Some(rest) = text[start..].strip_prefix(key)
            && followed_by_value(rest)
        {
            return Some(start);
        }
        search = start;
    }
    None
}

/// The value of one anchored `; <key>=<value>` or `; <key> <value>` field
/// inside a rendered media LUT failure.
///
/// The value runs to the next *anchored* key, never to the first `"; "`, so a
/// filesystem path containing `"; "` survives intact.
pub(super) fn lut_error_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = lut_error_field_start(text, key, true)?;
    let rest = &text[start + key.len()..];
    let value = rest.strip_prefix('=').or_else(|| rest.strip_prefix(' '))?;
    let end = LUT_ERROR_FIELD_KEYS
        .iter()
        .filter(|other| **other != key)
        .filter_map(|other| lut_error_field_start(value, other, false))
        // Back up over the `"; "` that introduced the next field.
        .map(|index| index.saturating_sub("; ".len()))
        .min()
        .unwrap_or(value.len());
    Some(&value[..end])
}

/// The leading detail sentence, cut at the first anchored trailing field.
pub(super) fn lut_error_detail(remainder: &str) -> &str {
    let cut = LUT_ERROR_FIELD_KEYS
        .iter()
        .filter_map(|key| lut_error_field_start(remainder, key, true))
        .map(|index| index.saturating_sub("; ".len()))
        .min()
        .unwrap_or(remainder.len());
    if cut == 0 {
        return remainder;
    }
    remainder[..cut].trim_end_matches([';', ' '])
}

/// Surface a media-layer LUT store or parser failure with its stable code.
///
/// `IN1b` §6.2 rule 4: the code is [`media_refusal_code`]'s answer, and after
/// N4/CR-D1 and CR-D2 **both** LUT families reach this crate typed, on
/// `MediaError::Store { code, message }` — `LutStoreError`'s eleven codes and
/// `LutParseError`'s six — so no text is read to recover a code. This tool's own
/// `lut_import_failed` label is left for a `MediaError` that declares no code at
/// all. The trailing keys are still split out with anchored readers so an agent
/// reads the same typed `field`/`observed`/`allowed`/`recovery_action` shape
/// every other CC1-CC4 rejection uses, and both `Store` and `Backend`
/// rendering the bare message is what makes that byte-identical
/// (`IN2B` §8 D-B4: no label remains on any template).
pub(super) fn lut_store_error_result(
    tool: &str,
    error: &kinewright_core::MediaError,
) -> CallToolResult {
    let rendered = error.to_string();
    let (code, remainder) = media_refusal_code(error, &rendered, "lut_import_failed");
    lut_tool_error(
        tool,
        code,
        lut_error_detail(remainder),
        &serde_json::json!({
            "field": "path",
            "observed": lut_error_field(remainder, "observed"),
            "allowed": lut_error_field(remainder, "allowed"),
            "line": lut_error_field(remainder, "line"),
            "recovery_action": "Choose a 3D .cube file this build can parse, or repair the project LUT store root, then resend at the current timeline_revision.",
            "message": rendered,
        }),
    )
}

/// Ordered production effect manifest for one resolved visual layer.
///
/// `visual_layers_at` evaluates clip-local automation before handing effects
/// to the compositor, so the returned parameters are the values actually
/// rendered at that frame. The shared `color_status` helper owns the shape so
/// the proof manifest and `get_color_context` can never disagree.
pub(super) fn proof_effect_manifest(effects: &[Effect]) -> Vec<serde_json::Value> {
    effect_chain_manifest(effects)
}

/// Keep the ordered CC3 colour-node stack aligned with `get_color_context`
/// while retaining the complete ordered effect chain above. This is
/// intentionally derived from the same frame-evaluated effects, never from the
/// raw clip vector, so bypass, activity, and resolved curve points describe the
/// frame that was actually rendered.
pub(super) fn proof_color_node_manifest(
    effects: &[Effect],
    looks: &LookAssetContext,
) -> Vec<serde_json::Value> {
    color_node_manifest(effects, looks)
}

/// Every layer of the picture in drawing order, each with the composite-shot
/// or model clip it sits inside. A shot comes first, then its own layers, so the footage
/// a shot shows is classified and reported like any other.
fn with_shot_layers(
    layers: Vec<kinewright_media::TimelineVisualLayer>,
) -> Vec<(Option<ClipId>, kinewright_media::TimelineVisualLayer)> {
    fn visit(
        inside: Option<ClipId>,
        layers: Vec<kinewright_media::TimelineVisualLayer>,
        all: &mut Vec<(Option<ClipId>, kinewright_media::TimelineVisualLayer)>,
    ) {
        for mut layer in layers {
            // What shapes a layer is part of the picture too.
            if let kinewright_media::TimelineVisualLayer::Matted(matted) = layer {
                let source = matted.matte.source.map(|source| *source);
                visit(
                    inside,
                    [Some(*matted.layer), source]
                        .into_iter()
                        .flatten()
                        .collect(),
                    all,
                );
                continue;
            }
            let nested = match &mut layer {
                kinewright_media::TimelineVisualLayer::Composite(shot) => {
                    Some((shot.clip, std::mem::take(&mut shot.layers)))
                }
                kinewright_media::TimelineVisualLayer::Model(model) => (model.screen.as_mut())
                    .map(|screen| (model.clip, std::mem::take(&mut screen.layers))),
                _ => None,
            };
            all.push((inside, layer));
            if let Some((clip, layers)) = nested {
                visit(Some(clip), layers, all);
            }
        }
    }
    let mut all = Vec::new();
    visit(None, layers, &mut all);
    all
}

/// Add which shot a proof layer shows, and which one it is drawn inside.
/// Layers of a project without shots keep their existing shape.
fn placed_layer(
    inside: Option<ClipId>,
    layer: &kinewright_media::TimelineVisualLayer,
    mut entry: serde_json::Value,
) -> serde_json::Value {
    if let Some(clip) = inside {
        entry["inside_clip_id"] = serde_json::json!(clip.0);
    }
    if let kinewright_media::TimelineVisualLayer::Composite(shot) = layer {
        entry["composite_id"] = serde_json::json!(shot.composite.0);
        entry["composite_frame"] = serde_json::json!(shot.at.0);
    }
    if let kinewright_media::TimelineVisualLayer::Model(model) = layer {
        if let Some(screen) = &model.screen {
            entry["model_screen"] = serde_json::json!({
                "part": screen.part,
                "composite_id": screen.shot.0,
                "composite_frame": screen.at.0,
            });
        }
        if let Some(camera) = &model.camera {
            entry["model_camera"] = serde_json::json!(camera);
        }
    }
    entry
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn color_proof_error_result(error: ColorProofError) -> CallToolResult {
    error_structured(
        format!("CC1 colour proof rejected: {error}"),
        serde_json::json!({
            "code": error.code(),
            "message": error.to_string(),
            "details": error.details(),
            "evidence_only": true,
            "applied": false,
        }),
    )
}

pub(super) fn color_scope_error_result(tool: &str, error: &ScopeError) -> CallToolResult {
    error_structured(
        format!("{tool} rejected: {error}"),
        serde_json::json!({
            "code": error.code(),
            "message": error.to_string(),
            "details": error.details(),
            "evidence_only": true,
            "applied": false,
        }),
    )
}

pub(super) fn color_proof_objective(
    before: &kinewright_core::RgbaImage,
    after: &kinewright_core::RgbaImage,
) -> Result<serde_json::Value, String> {
    let expected_len = usize::try_from(before.width)
        .ok()
        .and_then(|width| {
            usize::try_from(before.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "before raster dimensions overflowed".to_owned())?;
    if before.width != after.width || before.height != after.height {
        return Err(format!(
            "before raster is {}x{}, after raster is {}x{}",
            before.width, before.height, after.width, after.height
        ));
    }
    if before.pixels.len() != expected_len || after.pixels.len() != expected_len {
        return Err(format!(
            "RGBA8 raster length does not match {}x{} dimensions",
            before.width, before.height
        ));
    }
    let mut deltas = Vec::with_capacity(expected_len / 4 * 3);
    let mut before_clipped = 0_u128;
    let mut after_clipped = 0_u128;
    let mut channel_count = 0_u128;
    let mut delta_sum = 0_u128;
    for (before_pixel, after_pixel) in before
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.pixels.as_chunks::<4>().0.iter())
    {
        for channel in 0..3 {
            let before_channel = before_pixel[channel];
            let after_channel = after_pixel[channel];
            if before_channel == 0 || before_channel == u8::MAX {
                before_clipped = before_clipped.saturating_add(1);
            }
            if after_channel == 0 || after_channel == u8::MAX {
                after_clipped = after_clipped.saturating_add(1);
            }
            let delta = before_channel.abs_diff(after_channel);
            deltas.push(delta);
            delta_sum = delta_sum.saturating_add(u128::from(delta));
            channel_count = channel_count.saturating_add(1);
        }
    }
    if deltas.is_empty() {
        return Err("RGBA8 raster contains no RGB channels".to_owned());
    }
    deltas.sort_unstable();
    let p99_index = deltas
        .len()
        .saturating_mul(99)
        .div_ceil(100)
        .saturating_sub(1);
    let denominator = channel_count.saturating_mul(u128::from(u8::MAX));
    let mean_basis_points = delta_sum
        .saturating_mul(10_000)
        .saturating_add(denominator / 2)
        / denominator;
    let clipping_basis_points = |count: u128| {
        let rounded = count
            .saturating_mul(10_000)
            .saturating_add(channel_count / 2)
            / channel_count;
        u16::try_from(rounded).unwrap_or(u16::MAX).min(10_000)
    };
    let mean_milli_code_values = delta_sum
        .saturating_mul(1_000)
        .saturating_add(channel_count / 2)
        / channel_count;
    Ok(serde_json::json!({
        "max_channel_delta_code_values": deltas.last().copied().unwrap_or_default(),
        "p99_channel_delta_code_values": deltas[p99_index],
        "mean_channel_delta_milli_code_values": u32::try_from(mean_milli_code_values)
            .unwrap_or(u32::MAX),
        "mean_normalized_delta_basis_points": u16::try_from(mean_basis_points)
            .unwrap_or(u16::MAX)
            .min(10_000),
        "clipping_basis_points": {
            "before": clipping_basis_points(before_clipped),
            "after": clipping_basis_points(after_clipped),
            "definition": "RGB channels equal to final RGBA8 code 0 or 255",
        },
    }))
}

pub(super) fn scope_data(image: &kinewright_core::RgbaImage, bins: usize) -> serde_json::Value {
    const WAVEFORM_COLUMNS: usize = 64;
    let bins = bins.clamp(1, 256);
    let mut red = vec![0_u64; bins];
    let mut green = vec![0_u64; bins];
    let mut blue = vec![0_u64; bins];
    let mut luma = vec![0_u64; bins];
    let mut channel_sums = [0_u64; 4];
    let mut clipped_black = 0_u64;
    let mut clipped_white = 0_u64;
    let mut waveform_min = [u8::MAX; WAVEFORM_COLUMNS];
    let mut waveform_max = [0_u8; WAVEFORM_COLUMNS];
    let mut waveform_sum = [0_u64; WAVEFORM_COLUMNS];
    let mut waveform_count = [0_u64; WAVEFORM_COLUMNS];
    let width = usize::try_from(image.width).unwrap_or(1).max(1);
    let mut pixel_count = 0_u64;

    for (pixel_index, pixel) in image.pixels.as_chunks::<4>().0.iter().enumerate() {
        let [red_value, green_value, blue_value, alpha] = [pixel[0], pixel[1], pixel[2], pixel[3]];
        if alpha == 0 {
            continue;
        }
        let luma_value = u8::try_from(
            (54_u32 * u32::from(red_value)
                + 183_u32 * u32::from(green_value)
                + 19_u32 * u32::from(blue_value))
                / 256,
        )
        .unwrap_or(u8::MAX);
        let bucket = |value: u8| usize::from(value) * bins / 256;
        red[bucket(red_value)] += 1;
        green[bucket(green_value)] += 1;
        blue[bucket(blue_value)] += 1;
        luma[bucket(luma_value)] += 1;
        channel_sums[0] += u64::from(red_value);
        channel_sums[1] += u64::from(green_value);
        channel_sums[2] += u64::from(blue_value);
        channel_sums[3] += u64::from(luma_value);
        clipped_black += u64::from(luma_value <= 1);
        clipped_white += u64::from(luma_value >= 254);
        pixel_count += 1;

        let pixel_x = pixel_index % width;
        let column = (pixel_x * WAVEFORM_COLUMNS / width).min(WAVEFORM_COLUMNS - 1);
        waveform_min[column] = waveform_min[column].min(luma_value);
        waveform_max[column] = waveform_max[column].max(luma_value);
        waveform_sum[column] += u64::from(luma_value);
        waveform_count[column] += 1;
    }

    let mean_milli = channel_sums.map(|sum| {
        sum.saturating_mul(1_000)
            .checked_div(pixel_count)
            .unwrap_or(0)
    });
    let basis_points = |count: u64| {
        count
            .saturating_mul(10_000)
            .checked_div(pixel_count)
            .unwrap_or(0)
    };
    let waveform = (0..WAVEFORM_COLUMNS)
        .map(|column| {
            let count = waveform_count[column];
            serde_json::json!({
                "column": column,
                "minimum": if count == 0 { 0 } else { waveform_min[column] },
                "maximum": if count == 0 { 0 } else { waveform_max[column] },
                "mean_milli": waveform_sum[column].saturating_mul(1_000).checked_div(count).unwrap_or(0),
                "samples": count,
            })
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "resolution": [image.width, image.height],
        "visible_pixel_count": pixel_count,
        "histogram_bins": bins,
        "histograms": {
            "red": red,
            "green": green,
            "blue": blue,
            "luma": luma,
        },
        "mean_milli": {
            "red": mean_milli[0],
            "green": mean_milli[1],
            "blue": mean_milli[2],
            "luma": mean_milli[3],
        },
        "clipping_basis_points": {
            "black": basis_points(clipped_black),
            "white": basis_points(clipped_white),
        },
        "waveform_luma": waveform,
    })
}

#[cfg(test)]
mod screen_tests {
    use super::*;

    #[test]
    fn a_proof_lists_the_layers_on_a_model_screen_inside_the_model() {
        let (mut document, model, inner) = crate::shots::tests::screen_document();
        let [camera, _] = crate::shots::tests::cameras();
        let set = kinewright_core::Operation::SetModelCamera {
            clip: model,
            camera: Some(camera.clone()),
        };
        kinewright_core::apply_batch(&mut document, &[set]).unwrap();
        let layers =
            kinewright_media::visual_layers_at(&document, kinewright_core::TimeCode(4)).unwrap();
        let listed: Vec<_> = with_shot_layers(layers)
            .into_iter()
            .map(|(inside, layer)| {
                let entry = placed_layer(inside, &layer, serde_json::json!({}));
                (layer.clip(), entry)
            })
            .collect();
        let part = crate::shots::tests::surface();
        assert_eq!(
            listed,
            [
                (
                    model,
                    serde_json::json!({
                        "model_screen": {"part": part, "composite_id": 1, "composite_frame": 4},
                        "model_camera": camera,
                    })
                ),
                (inner, serde_json::json!({"inside_clip_id": model.0})),
            ]
        );
    }
}
