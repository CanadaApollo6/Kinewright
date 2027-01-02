//! Mask, matte window, and subject reframe tracking handlers and geometry helpers.

pub mod matte_tracking;

use super::tracked_graphics::TrackingProgress;
use super::{
    Arc, AutomationCurve, BASE64, CallToolResult, Clip, ClipContent, ClipId, ContentBlock,
    Document, Effect, EffectId, InspectGradeMatteArgs, Keyframe, KeyframeInterpolation,
    KinewrightMcp, Marker, MarkerId, McpError, Operation, ParamValue, ReframeFocusBounds,
    SubjectCenterBasisPointSample, SubjectFocusBasisPointConstraint, SubjectReframeSettings,
    TimeCode, TrackMaskArgs, TrackMatteWindowArgs, TrackReframeArgs, URL_SAFE_NO_PAD, encode_png,
    error_structured, error_text, plan_subject_reframe_basis_points_with_containment,
    revision_conflict_text, success_structured,
};
use base64::Engine as _;
use kinewright_core::{Analysis, RgbaImage};

/// How a window that does not show where the tracking starts gets to be
/// tracked, in the words of the tool that was called.
fn hidden_window_recovery(effect: &Effect, shown: usize, for_mask: bool) -> &'static str {
    let count = kinewright_core::window_count_parameter(&effect.name);
    match (effect.name == "mask", effect.keyframes.contains_key(count)) {
        (true, true) => {
            "window_count has keys: start the range at a frame where they show the window, or key a higher count there with upsert_effect_keyframe."
        }
        (true, false) if shown == 0 && for_mask => {
            "This mask is a single shape: leave window_index out to track it, or set window_count with set_effect_param and place the window first."
        }
        (true, false) => {
            "Raise window_count with set_effect_param so the window renders, then track it."
        }
        (false, true) => {
            "matte_window_count has keys: start the range at a frame where they show the window, or key a higher count there with upsert_effect_keyframe."
        }
        (false, false) => {
            "Raise matte_window_count with plan_secondary_correction so the window renders, then track it."
        }
    }
}

impl KinewrightMcp {
    #[allow(clippy::too_many_lines)]
    pub(super) fn track_mask_region(
        &self,
        args: &TrackMaskArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        let Some(clip) = document.clip(args.clip_id) else {
            return Ok(error_text(format!("clip {} does not exist", args.clip_id)));
        };
        if !matches!(clip.content, ClipContent::Media) {
            return Ok(error_text("mask tracking requires a media clip"));
        }
        let Some(effect) = clip
            .effects
            .iter()
            .find(|effect| effect.id == args.effect_id)
        else {
            return Ok(error_text(format!(
                "effect {} does not exist on clip {}",
                args.effect_id, args.clip_id
            )));
        };
        if effect.name != "mask" {
            return Ok(error_text(format!(
                "effect {} is {}; mask tracking requires a mask effect",
                args.effect_id, effect.name
            )));
        }
        if let Some(window_index) = args.window_index {
            let args = TrackMatteWindowArgs {
                expected_revision: None,
                clip_id: args.clip_id,
                effect_id: args.effect_id,
                window_index,
                start_local_frame: args.start_local_frame,
                end_local_frame: args.end_local_frame,
                step_frames: args.step_frames,
                search_radius_percent: args.search_radius_percent,
                max_width: args.max_width,
                minimum_confidence_basis_points: None,
            };
            return self.track_window(&args, true);
        }
        let duration = match document.clip_duration(clip) {
            Ok(duration) => duration,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let start = args.start_local_frame.unwrap_or(TimeCode::ZERO);
        let end = args.end_local_frame.unwrap_or(duration);
        if start < TimeCode::ZERO || end > duration || end <= start {
            return Ok(error_text(format!(
                "tracking range {start}..{end} is outside clip-local range 0..{duration}"
            )));
        }
        // What the clip shows where the tracking starts, whether the count is
        // stored or has keys.
        if kinewright_core::mask_windows(&effect.evaluated_at(start)).is_some() {
            return Ok(error_text(format!(
                "mask effect {} shows windows at clip-local frame {start}; name the one to track with window_index",
                args.effect_id
            )));
        }
        if kinewright_core::has_mask_motion(effect) {
            return Ok(error_text(
                "Clear mask tracking before tracking this region. Use clear_effect_keyframes on the mask motion channels and set_effect_param to reset mask_xx and mask_yy to 62500 and mask_tx, mask_ty, mask_xy, mask_yx, mask_px and mask_py to 0.",
            ));
        }
        let step = args.step_frames.unwrap_or(DEFAULT_TRACKING_STEP_FRAMES);
        if !(1..=120).contains(&step) {
            return Ok(error_text("step_frames must be in 1..=120"));
        }
        let sample_frames = tracking_sample_frames(start..end, step);
        if sample_frames.len() > MAX_TRACKING_SAMPLES {
            return Ok(error_text(format!(
                "tracking would render {} samples; increase step_frames to stay at or below {MAX_TRACKING_SAMPLES}",
                sample_frames.len()
            )));
        }
        let parameter =
            |name: &str, neutral: i64| effect.integer_parameter_at(name, start).unwrap_or(neutral);
        if let Some(refused) = follows_another(clip) {
            return Ok(error_text(refused));
        }
        if let Some(refused) = pin_during_tracking(effect_chain(clip), &sample_frames) {
            return Ok(error_text(refused.recovery));
        }
        let seed_transform = resolve_layer_transform_at(effect_chain(clip), start);
        let stored_center_percent = [
            parameter("center_x_percent", 50).clamp(0, 100),
            parameter("center_y_percent", 50).clamp(0, 100),
        ];
        #[allow(clippy::cast_precision_loss)]
        let seed_layer = [
            stored_center_percent[0] as f64 / 100.0,
            stored_center_percent[1] as f64 / 100.0,
        ];
        let center_percent = match composite_seed_percent(seed_transform, seed_layer) {
            Ok(percent) => percent,
            Err(seed) => {
                return Ok(tracking_seed_outside_composite_error(
                    ["center_x_percent", "center_y_percent"],
                    args.clip_id,
                    start,
                    seed_transform,
                    &seed,
                    &[],
                )
                .into_tool());
            }
        };
        let stored_box_percent = [
            parameter("width_percent", 100),
            parameter("height_percent", 100),
        ];
        let box_percent = [
            tracked_box_percent(stored_box_percent[0], seed_transform.scale),
            tracked_box_percent(stored_box_percent[1], seed_transform.scale),
        ];
        let scale_extremes = layer_scale_extremes(effect_chain(clip), &sample_frames);
        if let Some((offending, [template_width, template_height])) = scale_extremes
            .and_then(|extremes| offending_template_scale(stored_box_percent, extremes))
        {
            let mut message = "mask width_percent and height_percent must each be in 1..=75 for tracking; set a bounded subject region first".to_owned();
            if (offending.scale - 1.0).abs() > f64::EPSILON {
                use std::fmt::Write as _;
                let _ = write!(
                    message,
                    " (the stored {}x{} percent region maps to a {}x{} percent template on the composite at layer scale {} at clip-local frame {})",
                    stored_box_percent[0],
                    stored_box_percent[1],
                    template_width,
                    template_height,
                    offending.scale,
                    offending.frame,
                );
            }
            return Ok(error_text(message));
        }
        let search_radius = args
            .search_radius_percent
            .unwrap_or(DEFAULT_TRACKING_SEARCH_RADIUS_PERCENT);
        if !(1..=25).contains(&search_radius) {
            return Ok(error_text("search_radius_percent must be in 1..=25"));
        }
        let max_width = args.max_width.unwrap_or(DEFAULT_TRACKING_WIDTH);
        if !(64..=512).contains(&max_width) {
            return Ok(error_text("max_width must be in 64..=512"));
        }

        let tracked = match self.track_clip_region(&RegionTrackingRequest {
            document: &document,
            clip_id: args.clip_id,
            clip_timeline_start: clip.timeline_start,
            sample_frames: &sample_frames,
            center_percent,
            box_percent,
            search_radius_percent: search_radius,
            max_width,
            excluded_effect: args.effect_id,
        }) {
            Ok(tracked) => tracked,
            Err(error) => return Ok(error_text(error)),
        };
        let observations = tracked.observations;
        let converted = observations
            .iter()
            .map(|observation| {
                let transform =
                    resolve_layer_transform_at(effect_chain(clip), observation.local_frame);
                let layer = tracked_centre_layer_unit(
                    observation.center,
                    tracked.width,
                    tracked.height,
                    transform,
                );
                (
                    transform,
                    [
                        layer_unit_to_percent(layer[0]),
                        layer_unit_to_percent(layer[1]),
                    ],
                )
            })
            .collect::<Vec<_>>();

        let curve_for = |axis: usize| AutomationCurve {
            motion: None,
            keyframes: observations
                .iter()
                .zip(&converted)
                .map(|(observation, (_, layer))| Keyframe {
                    at: observation.local_frame,
                    value: layer[axis],
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        };
        let x_curve = curve_for(0);
        let y_curve = curve_for(1);
        let operations = vec![
            Operation::SetEffectKeyframes {
                clip: args.clip_id,
                effect: args.effect_id,
                name: "center_x_percent".to_owned(),
                curve: x_curve.clone(),
            },
            Operation::SetEffectKeyframes {
                clip: args.clip_id,
                effect: args.effect_id,
                name: "center_y_percent".to_owned(),
                curve: y_curve.clone(),
            },
        ];
        let observations_json = observations
            .iter()
            .zip(&converted)
            .map(|(observation, (_, layer))| {
                serde_json::json!({
                    "local_frame": observation.local_frame.0,
                    "project_frame": observation.project_frame.0,
                    "center_x_percent": layer[0],
                    "center_y_percent": layer[1],
                    "layer_center_x_percent": layer[0],
                    "layer_center_y_percent": layer[1],
                    "composite_center_pixel": observation.center,
                    "composite_center_x_percent": layer_unit_to_percent(
                        tracker_pixel_to_composite_unit(observation.center[0], tracked.width),
                    ),
                    "composite_center_y_percent": layer_unit_to_percent(
                        tracker_pixel_to_composite_unit(observation.center[1], tracked.height),
                    ),
                    "confidence_basis_points": observation.confidence_basis_points,
                })
            })
            .collect::<Vec<_>>();
        let plan = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "tracked mask keyframes do not fit the current clip: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "clip_id": args.clip_id.0,
            "effect_id": args.effect_id.0,
            "range": {"start": start.0, "end": end.0, "step_frames": step},
            "observations": observations_json,
            "curves": {
                "center_x_percent": x_curve,
                "center_y_percent": y_curve,
            },
            "coordinate_space": {
                "measured_on": "composited thumbnail, whose uv is the output frame",
                "written_in": "layer uv, which is where the mask is evaluated",
                "thumbnail": {"width": tracked.width, "height": tracked.height},
                "pixel_to_unit": "u_composite = (pixel + 0.5) / extent",
                "composite_to_layer": "u_layer = (u_composite - 0.5) / scale - (offset_x, offset_y) / (2 * scale) + 0.5",
                "unit_to_percent": "center_percent = round(u_layer * 100), clamped to 0..=100",
                "seed_center_percent": center_percent,
                "box_percent": box_percent,
                "box_percent_rule": "the stored region rescaled by the layer scale: box_percent = round([width_percent, height_percent] * scale) (CC5 §5.2)",
                "per_frame_transform": true,
                "keyframed_transform": keyframed_transform_note(seed_transform.scale, scale_extremes),
                "samples": observations
                    .iter()
                    .zip(&converted)
                    .map(|(observation, (transform, _))| serde_json::json!({
                        "local_frame": observation.local_frame.0,
                        "scale": transform.scale,
                        "offset_x": transform.offset_x,
                        "offset_y": transform.offset_y,
                    }))
                    .collect::<Vec<_>>(),
            },
            "prepared_edit_plan": {
                "plan_id": plan.id,
                "expected_revision": revision,
                "preview": plan.preview,
            },
        });
        Ok(success_structured(
            format!(
                "tracked mask effect {} on clip {} across {} samples as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                args.effect_id,
                args.clip_id,
                observations.len(),
                plan.id,
            ),
            structured,
        ))
    }

    /// Measure one colour node's matte coverage at one exact project frame
    /// (CC5 §4.2).
    ///
    /// Read-only: it renders a scratch proof through the analysis backend and
    /// mutates nothing at all.
    #[allow(clippy::too_many_lines)]
    pub(super) fn inspect_grade_matte(
        &self,
        args: &InspectGradeMatteArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        if let Some(expected) = args.expected_revision
            && expected != revision
        {
            return Ok(revision_conflict_text(expected, revision));
        }
        let Some(clip) = document.clip(args.clip_id) else {
            return Ok(matte_error_result(
                "matte_clip_not_found",
                &format!("clip {} does not exist", args.clip_id),
                &serde_json::json!({
                    "field": "clip_id",
                    "observed": args.clip_id.0,
                    "allowed": "an existing clip id",
                    "recovery_action": "Call get_timeline_state or get_color_context for the current clip ids.",
                }),
            ));
        };
        let Some(effect) = clip
            .effects
            .iter()
            .find(|effect| effect.id == args.effect_id)
        else {
            return Ok(matte_error_result(
                "matte_effect_not_found",
                &format!(
                    "effect {} does not exist on clip {}",
                    args.effect_id, args.clip_id
                ),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": args.effect_id.0,
                    "allowed": "an effect id on the requested clip",
                    "recovery_action": "Call get_color_context for the clip's colour_nodes.",
                    "clip_id": args.clip_id.0,
                }),
            ));
        };
        // A key and a mask shape the clip's alpha rather than a correction, and
        // are measured the same way.
        let shapes_alpha = matches!(effect.name.as_str(), "mask" | "chroma_key");
        let kind = kinewright_core::classify_color_node(effect);
        if kind.is_none() && !shapes_alpha {
            return Ok(matte_error_result(
                "matte_effect_not_a_color_node",
                &format!("effect {} is {}", args.effect_id, effect.name),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": {"effect_id": args.effect_id.0, "name": effect.name},
                    "allowed": (crate::color_status::MATTE_CAPABLE_NODE_NAMES.into_iter())
                        .chain(["mask", "chroma_key"])
                        .collect::<Vec<_>>(),
                    "recovery_action": "Name a managed correction node with a matte, or a `mask` or `chroma_key` effect.",
                }),
            ));
        }
        if let Some(kind) = kind.filter(|kind| !kind.supports_matte()) {
            return Ok(matte_error_result(
                "matte_unsupported_node_kind",
                &format!("{} cannot carry a matte", kind.effect_name()),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": kind.effect_name(),
                    "allowed": crate::color_status::MATTE_CAPABLE_NODE_NAMES,
                    "recovery_action": "A technical input transform normalizes the whole source, so a partially applied one is not a meaningful state (CC5 §2.1).",
                }),
            ));
        }

        let clip_local = args
            .timecode
            .0
            .checked_sub(clip.timeline_start.0)
            .map_or(TimeCode::ZERO, TimeCode);
        // MO1 R4: a disabled node has no coverage to prove; fail closed here
        // rather than reporting the stored (unrendered) matte as resolved.
        if !effect.is_enabled_at(clip_local) {
            return Ok(matte_error_result(
                "matte_node_disabled",
                &format!(
                    "effect {} is disabled at clip-local frame {clip_local}",
                    args.effect_id
                ),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": {"effect_id": args.effect_id.0, "clip_id": args.clip_id.0, "clip_local_frame": clip_local.0, "enabled": false},
                    "allowed": "a node enabled at the inspected frame",
                    "recovery_action": "Re-enable the effect with set_effect_enabled (or clear its disabling enabled_curve key), then inspect again.",
                }),
            ));
        }
        let evaluated = effect.evaluated_at(clip_local);
        let matte = kinewright_core::mask_windows(&evaluated)
            .unwrap_or_else(|| kinewright_core::MatteParams::from_effect(&evaluated));
        let inactive_reason = kinewright_core::color_node_inactive_reason(&evaluated);
        let resolved = if shapes_alpha {
            alpha_parameter_object(&evaluated)
        } else {
            matte_parameter_object(&matte)
        };

        let image = match self.analysis.matte_proof_for_document(
            Arc::clone(&document),
            args.timecode,
            args.clip_id,
            args.effect_id,
        ) {
            Ok(proof) => proof,
            Err(error) => {
                return Ok(matte_error_result(
                    crate::color_status::MATTE_PROOF_UNAVAILABLE,
                    &format!(
                        "could not render a matte proof for effect {} on clip {} at project frame {}: {error}",
                        args.effect_id, args.clip_id, args.timecode
                    ),
                    &serde_json::json!({
                        "field": "effect_id",
                        "observed": {
                            "effect_id": args.effect_id.0,
                            "clip_id": args.clip_id.0,
                            "project_frame": args.timecode.0,
                            "message": error.to_string(),
                            "node_kind": effect.name,
                            "active": inactive_reason.is_none(),
                            "inactive_reason": inactive_reason.map(kinewright_core::ColorNodeInactiveReason::as_str),
                            // A mask and a key always say what they keep.
                            "has_matte": shapes_alpha || matte.has_matte(),
                        },
                        "allowed": if shapes_alpha {
                            "the clip's last enabled effect of this kind, rendered by a backend that implements matte proofs"
                        } else {
                            "an active matte-carrying colour node rendered by a backend that implements matte proofs"
                        },
                        "recovery_action": if shapes_alpha {
                            "A clip draws only its last enabled mask and its last enabled key: inspect that one, disable the later one with set_effect_enabled, or retry once this build's renderer supports matte proofs; no coverage is invented here."
                        } else {
                            "Enable the node's matte with plan_secondary_correction, clear its bypass, or retry once this build's renderer supports matte proofs; no coverage is invented here."
                        },
                        "resolved_matte": resolved,
                    }),
                ));
            }
        };

        let statistics = match kinewright_core::matte_coverage_statistics(&image.coverage) {
            Ok(statistics) => statistics,
            Err(error) => {
                return Ok(matte_error_result(
                    error.code(),
                    &error.to_string(),
                    &serde_json::json!({
                        "field": "coverage",
                        "observed": error.to_string(),
                        "allowed": "a coverage raster with R = G = B and an opaque alpha (CC5 §4.1)",
                        "recovery_action": "The renderer returned a raster that is not a coverage proof; report this build's provenance.",
                    }),
                ));
            }
        };

        let include_image = args.include_image.unwrap_or(true);
        let png = if include_image {
            Some(encode_png(&image.coverage)?)
        } else {
            None
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "clip_id": args.clip_id.0,
            "effect_id": args.effect_id.0,
            "project_frame": args.timecode.0,
            "clip_local_frame": clip_local.0,
            "kind": effect.name,
            "role": kind.map(kinewright_core::ColorNodeKind::role),
            "color_stage": kind.map(|kind| kind.stage().as_str()),
            "surface": match effect.name.as_str() {
                "mask" => "Mask (layer alpha)",
                "chroma_key" => "Key (layer alpha)",
                _ => "Matte (this correction)",
            },
            "distinct_from": if shapes_alpha {
                "Matte (one correction), which says where a colour node applies and never touches alpha"
            } else {
                "Mask (layer alpha), which is a compositing operation and is never a CC1 secondary"
            },
            "active": inactive_reason.is_none(),
            "inactive_reason": inactive_reason.map_or(serde_json::Value::Null, |reason| serde_json::json!(reason.as_str())),
            "matte": (!shapes_alpha).then(|| crate::color_status::matte_manifest_value(&evaluated)),
            "resolved_matte_parameters": resolved,
            "statistics": statistics,
            // CC5 §4.3's threshold, restated at the level a caller reads it.
            "matte_threshold": kinewright_core::MATTE_SCOPE_THRESHOLD,
            "covered_pixel_count": statistics.covered_pixel_count,
            "raster": {
                "width": image.coverage.width,
                "height": image.coverage.height,
            },
            "raster_aspect_millionths": image.metadata.raster_aspect_millionths,
            "coverage_encoding": image.metadata.coverage_encoding,
            "coverage_scale": image.metadata.coverage_scale,
            "coverage_histogram_buckets": kinewright_core::MATTE_COVERAGE_HISTOGRAM_BUCKETS,
            "provenance": {
                "render": image.metadata.render,
                "clip_id": image.metadata.clip.0,
                "effect_id": image.metadata.effect.0,
                "node_kind": image.metadata.node_kind,
                "matte_enabled": image.metadata.matte_enabled,
                "window_count": image.metadata.window_count,
                "qualifier_enabled": image.metadata.qualifier_enabled,
            },
            "image_included": include_image,
            "evidence_only": true,
            "applied": false,
        });
        let mut content = vec![ContentBlock::text(format!(
            "matte coverage clip={} effect={} kind={} project_frame={} covered={}/{} pixels ({} bp)",
            args.clip_id,
            args.effect_id,
            effect.name,
            args.timecode,
            statistics.covered_pixel_count,
            statistics.total_pixel_count,
            statistics.covered_basis_points,
        ))];
        if let Some(png) = png {
            content.push(ContentBlock::image(BASE64.encode(png), "image/png"));
        }
        let mut result = CallToolResult::success(content);
        result.structured_content = Some(structured);
        Ok(result)
    }
    /// Track one matte window through a clip and return an unapplied keyframe
    /// plan (CC5 §5.2).
    ///
    /// Commits nothing: the two `SetEffectKeyframes` operations are returned
    /// as a prepared edit plan, exactly like `track_mask_region`.
    pub(super) fn track_matte_window(
        &self,
        args: &TrackMatteWindowArgs,
    ) -> Result<CallToolResult, McpError> {
        self.track_window(args, false)
    }

    /// Track one window for either tool. `for_mask` is `track_mask_region`,
    /// whose caller cannot set a minimum confidence.
    #[allow(clippy::too_many_lines)]
    fn track_window(
        &self,
        args: &TrackMatteWindowArgs,
        for_mask: bool,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        if let Some(expected) = args.expected_revision
            && expected != revision
        {
            return Ok(revision_conflict_text(expected, revision));
        }
        let window = match WindowPlan::fit(&document, self.analysis.as_ref(), args, for_mask, None)
        {
            Ok(window) => window,
            Err(error) => return Ok(error.into_tool()),
        };
        let operations = window.operations(args.clip_id);
        let WindowPlan {
            effect,
            start,
            end,
            step,
            minimum_confidence,
            tracked,
            transform,
            box_percent,
            names: [x_name, y_name],
            curves: [x_curve, y_curve],
        } = window;
        let (observations, low_confidence_samples) =
            tracked.window_records(transform, minimum_confidence);
        let plan = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "tracked matte window keyframes do not fit the current clip: {error}"
                )));
            }
        };

        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "clip_id": args.clip_id.0,
            "effect_id": args.effect_id.0,
            "kind": effect.name,
            "window_index": args.window_index,
            "range": {"start": start.0, "end": end.0, "step_frames": step},
            "observations": observations,
            "low_confidence_samples": low_confidence_samples,
            "minimum_confidence_basis_points": minimum_confidence,
            "curves": {
                x_name: x_curve,
                y_name: y_curve,
            },
            "parameters": [x_name, y_name],
            "window_stabilization": {
                "median_filter": true,
                "dead_zone_basis_points": MATTE_TRACK_DEAD_ZONE_BASIS_POINTS,
                "maximum_step_basis_points": MATTE_TRACK_MAX_STEP_BASIS_POINTS,
                "minimum_basis_points": kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                "maximum_basis_points": kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
                "interpolation": "Linear",
                "known_systematic_lag": "the three-sample median filter replaces the final sample with median(o[n-3], o[n-2], o[n-1]), so the last smoothed value lags a moving subject by one inter-sample displacement (CC5 §5.2)",
            },
            "coordinate_space": {
                "measured_on": "composited thumbnail, whose uv is the output frame",
                "written_in": "layer uv, which is where the matte is evaluated",
                "thumbnail": {"width": tracked.width, "height": tracked.height},
                "layer_scale": transform.scale,
                "layer_offset": [transform.offset_x, transform.offset_y],
                "pixel_to_basis_points": "centre_bp = round((pixel + 0.5) * 10000 / extent)",
                "composite_to_layer": "u_layer = (u_composite - 0.5) / scale - (offset_x, offset_y) / (2 * scale) + 0.5",
                "box_percent": box_percent,
                "box_percent_rule": "the window bounding box rescaled by the layer scale: box_percent = [2 * hw * scale * 100, 2 * hh * scale * 100] (CC5 §5.2)",
            },
            // CC5 §5.2's provenance marker, mirroring M40's.
            "tracking_boundary": MATTE_TRACKING_BOUNDARY,
            "prepared_edit_plan": {
                "plan_id": plan.id,
                "expected_revision": revision,
                "preview": plan.preview,
            },
            "applied": false,
        });
        Ok(success_structured(
            format!(
                "tracked matte window {} on effect {} of clip {} across {} samples as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                args.window_index,
                args.effect_id,
                args.clip_id,
                observations.len(),
                plan.id,
            ),
            structured,
        ))
    }
}

impl<'a> WindowPlan<'a> {
    /// CC5 §5.2. Both the editor and the two MCP tools use this exact fit.
    #[allow(clippy::too_many_lines)]
    fn fit(
        document: &'a Document,
        analysis: &dyn Analysis,
        args: &TrackMatteWindowArgs,
        for_mask: bool,
        capture: Option<&mut WindowCapture<'_>>,
    ) -> Result<Self, WindowError> {
        let Some(clip) = document.clip(args.clip_id) else {
            return Err(WindowError::text(format!(
                "clip {} does not exist",
                args.clip_id
            )));
        };
        if !matches!(clip.content, ClipContent::Media) {
            return Err(WindowError::text(
                "matte window tracking requires a media clip",
            ));
        }
        let Some(effect) = clip
            .effects
            .iter()
            .find(|effect| effect.id == args.effect_id)
        else {
            return Err(WindowError::text(format!(
                "effect {} does not exist on clip {}",
                args.effect_id, args.clip_id
            )));
        };
        let mask = effect.name == "mask";
        let kind = kinewright_core::classify_color_node(effect);
        if kind.is_none() && !mask {
            return Err(WindowError::text(format!(
                "effect {} is {}; matte window tracking requires a matte-capable colour node or a mask",
                args.effect_id, effect.name
            )));
        }
        if let Some(kind) = kind.filter(|kind| !kind.supports_matte()) {
            return Err(WindowError::matte(
                "matte_unsupported_node_kind",
                &format!("{} cannot carry a matte", kind.effect_name()),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": kind.effect_name(),
                    "allowed": crate::color_status::MATTE_CAPABLE_NODE_NAMES,
                    "recovery_action": "Track a window on a primary_correction, color_wheels, color_curves, or creative_look node (CC5 §2.1).",
                }),
            ));
        }
        let window_index = usize::from(args.window_index);
        if window_index >= kinewright_core::MATTE_WINDOW_LIMIT {
            return Err(WindowError::matte(
                "matte_window_index_out_of_range",
                &format!("window_index {} is outside 0..=3", args.window_index),
                &serde_json::json!({
                    "field": "window_index",
                    "observed": args.window_index,
                    "allowed": {"min": 0, "max": kinewright_core::MATTE_WINDOW_LIMIT - 1},
                    "recovery_action": "A matte carries at most four windows (CC5 §2.2).",
                }),
            ));
        }

        let duration = match document.clip_duration(clip) {
            Ok(duration) => duration,
            Err(error) => return Err(WindowError::text(error.to_string())),
        };
        let start = args.start_local_frame.unwrap_or(TimeCode::ZERO);
        let end = args.end_local_frame.unwrap_or(duration);
        if start < TimeCode::ZERO || end > duration || end <= start {
            return Err(WindowError::text(format!(
                "tracking range {start}..{end} is outside clip-local range 0..{duration}"
            )));
        }
        let step = args.step_frames.unwrap_or(DEFAULT_TRACKING_STEP_FRAMES);
        if !(1..=120).contains(&step) {
            return Err(WindowError::text("step_frames must be in 1..=120"));
        }
        let sample_frames = tracking_sample_frames(start..end, step);
        if sample_frames.len() > MAX_TRACKING_SAMPLES {
            return Err(WindowError::text(format!(
                "tracking would render {} samples; increase step_frames to stay at or below {MAX_TRACKING_SAMPLES}",
                sample_frames.len()
            )));
        }
        let search_radius = args
            .search_radius_percent
            .unwrap_or(DEFAULT_TRACKING_SEARCH_RADIUS_PERCENT);
        if !(1..=25).contains(&search_radius) {
            return Err(WindowError::text("search_radius_percent must be in 1..=25"));
        }
        let max_width = args.max_width.unwrap_or(DEFAULT_TRACKING_WIDTH);
        if !(64..=512).contains(&max_width) {
            return Err(WindowError::text("max_width must be in 64..=512"));
        }
        let minimum_confidence = args
            .minimum_confidence_basis_points
            .unwrap_or(DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS);
        if !(0..=10_000).contains(&minimum_confidence) {
            return Err(WindowError::text(
                "minimum_confidence_basis_points must be in 0..=10000",
            ));
        }

        let Some(first_local) = sample_frames.first().copied() else {
            return Err(WindowError::text("tracking requires at least one sample"));
        };
        if let Some(refused) = follows_another(clip) {
            return Err(WindowError::text(refused));
        }
        let transform = match resolve_static_layer_transform(effect_chain(clip), &sample_frames) {
            Ok(transform) => transform,
            Err(unsupported) => {
                return Err(WindowError::matte(
                    "matte_track_layer_transform_unsupported",
                    &format!(
                        "window tracking on clip {} requires {}",
                        args.clip_id, unsupported.allowed
                    ),
                    &serde_json::json!({
                        "field": unsupported.field,
                        "observed": unsupported.observed,
                        "allowed": unsupported.allowed,
                        "recovery_action": unsupported.recovery,
                        "clip_id": args.clip_id.0,
                        "range": {"start": start.0, "end": end.0},
                    }),
                ));
            }
        };

        // MO1 R4: tracking a disabled node's window would match a template
        // against coverage that renders nothing. Every sample frame is
        // checked: a node that disables mid-range has no coverage there.
        if let Some(dark) = sample_frames
            .iter()
            .copied()
            .find(|sample| !effect.is_enabled_at(*sample))
        {
            return Err(WindowError::matte(
                "matte_node_disabled",
                &format!(
                    "effect {} is disabled at clip-local frame {dark}",
                    args.effect_id
                ),
                &serde_json::json!({
                    "field": "effect_id",
                    "observed": {"effect_id": args.effect_id.0, "clip_id": args.clip_id.0, "first_disabled_frame": dark.0, "enabled": false},
                    "allowed": "a node enabled across the tracked range",
                    "recovery_action": "Re-enable the effect with set_effect_enabled (or clear its disabling enabled_curve keys), then track again.",
                }),
            ));
        }
        let evaluated = effect.evaluated_at(first_local);
        let matte = kinewright_core::mask_windows(&evaluated)
            .unwrap_or_else(|| kinewright_core::MatteParams::from_effect(&evaluated));
        let count_name = kinewright_core::window_count_parameter(&effect.name);
        if window_index >= matte.window_count {
            return Err(WindowError::matte(
                "matte_window_not_active",
                &format!(
                    "effect {} resolves {count_name} {} at clip-local frame {first_local}, so window {} renders nothing",
                    args.effect_id, matte.window_count, args.window_index
                ),
                &serde_json::json!({
                    "field": "window_index",
                    "observed": args.window_index,
                    "allowed": {"max_active_index": matte.window_count.checked_sub(1), "window_count": matte.window_count},
                    "recovery_action": hidden_window_recovery(effect, matte.window_count, for_mask),
                }),
            ));
        }
        let names = if mask {
            kinewright_core::mask_window_parameter_names(window_index)
        } else {
            kinewright_core::matte_window_parameter_names(window_index)
        };
        let (Some(window), Some(names)) = (matte.window(window_index).copied(), names) else {
            return Err(WindowError::text("matte window index is outside 0..=3"));
        };
        // Both tables list the centre second and third.
        let [_, x_name, y_name, ..] = *names;

        let box_percent = [
            matte_track_box_percent(window.half_width_bp, transform.scale),
            matte_track_box_percent(window.half_height_bp, transform.scale),
        ];
        if box_percent.iter().any(|value| !(1..=75).contains(value)) {
            return Err(WindowError::matte(
                "matte_track_window_size_unsupported",
                &format!(
                    "window {} maps to a {}x{} percent template on the composite",
                    args.window_index, box_percent[0], box_percent[1]
                ),
                &serde_json::json!({
                    "field": "window_index",
                    "observed": {
                        "box_percent": box_percent,
                        "half_width_basis_points": window.half_width_bp,
                        "half_height_basis_points": window.half_height_bp,
                        "layer_scale": transform.scale,
                    },
                    "allowed": {"min_percent": 1, "max_percent": 75},
                    "recovery_action": "Shrink the window's half extents to bound the subject before tracking; a template covering most of the frame has no distinguishing content to match.",
                }),
            ));
        }
        let center_percent = match composite_seed_percent(
            transform,
            [
                basis_points_to_unit(window.center_x_bp),
                basis_points_to_unit(window.center_y_bp),
            ],
        ) {
            Ok(percent) => percent,
            Err(seed) => {
                let index = args.window_index;
                return Err(tracking_seed_outside_composite_error(
                    [x_name, y_name],
                    args.clip_id,
                    first_local,
                    transform,
                    &seed,
                    &[("window_index", serde_json::json!(index))],
                ));
            }
        };

        let tracked = TrackedRegion::measure(
            analysis,
            &RegionTrackingRequest {
                document,
                clip_id: args.clip_id,
                clip_timeline_start: clip.timeline_start,
                sample_frames: &sample_frames,
                center_percent,
                box_percent,
                search_radius_percent: search_radius,
                max_width,
                excluded_effect: args.effect_id,
            },
            capture,
        )
        .map_err(WindowError::text)?;
        let observations: Vec<_> = tracked
            .observations
            .iter()
            .filter(|sample| i64::from(sample.confidence_basis_points) >= minimum_confidence)
            .map(|sample| {
                (
                    sample.local_frame,
                    transform.composite_to_layer_basis_points(sample.composite(&tracked)),
                )
            })
            .collect();

        if observations.len() < MATTE_TRACK_MINIMUM_SAMPLES {
            let (_, low_confidence_samples) = tracked.window_records(transform, minimum_confidence);
            return Err(WindowError::matte(
                "tracking_confidence_too_low",
                &format!(
                    "only {} of {} samples reached {minimum_confidence} basis points of confidence",
                    observations.len(),
                    tracked.observations.len()
                ),
                &serde_json::json!({
                    "field": if for_mask { "samples" } else { "minimum_confidence_basis_points" },
                    "observed": {
                        "surviving_samples": observations.len(),
                        "total_samples": tracked.observations.len(),
                        (if for_mask { "needed_confidence_basis_points" } else { "minimum_confidence_basis_points" }): minimum_confidence,
                        "low_confidence_samples": low_confidence_samples,
                    },
                    "allowed": {"minimum_surviving_samples": MATTE_TRACK_MINIMUM_SAMPLES},
                    "recovery_action": format!(
                        "{} the tracked range, raise max_width, or set the window keyframes by hand; the tracker has no occlusion handling and will not invent a position it did not measure.",
                        if for_mask { "Shorten" } else { "Lower minimum_confidence_basis_points, shorten" }
                    ),
                }),
            ));
        }

        let smoothed = [0_usize, 1].map(|axis| {
            kinewright_core::stabilize_tracked_centres_basis_points(
                &observations
                    .iter()
                    .map(|(_, layer)| layer[axis])
                    .collect::<Vec<_>>(),
                kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
                MATTE_TRACK_DEAD_ZONE_BASIS_POINTS,
                MATTE_TRACK_MAX_STEP_BASIS_POINTS,
            )
        });

        let curve_for = |axis: usize| AutomationCurve {
            motion: None,
            keyframes: observations
                .iter()
                .enumerate()
                .map(|(index, (local_frame, _))| Keyframe {
                    at: *local_frame,
                    value: smoothed[axis].get(index).copied().unwrap_or_default(),
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        };
        Ok(Self {
            effect,
            start,
            end,
            step,
            minimum_confidence,
            tracked,
            transform,
            box_percent,
            names: [x_name, y_name],
            curves: [curve_for(0), curve_for(1)],
        })
    }
}
impl KinewrightMcp {
    #[allow(clippy::too_many_lines)]
    pub(super) fn track_reframe_subject(
        &self,
        args: &TrackReframeArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.preview_snapshot()?;
        let Some(clip) = document.clip(args.clip_id) else {
            return Ok(error_text(format!("clip {} does not exist", args.clip_id)));
        };
        if !matches!(clip.content, ClipContent::Media) {
            return Ok(error_text("subject reframe tracking requires a media clip"));
        }
        let Some(effect) = clip
            .effects
            .iter()
            .find(|effect| effect.id == args.effect_id)
        else {
            return Ok(error_text(format!(
                "effect {} does not exist on clip {}",
                args.effect_id, args.clip_id
            )));
        };
        if effect.name != "reframe" {
            return Ok(error_text(format!(
                "effect {} is {}; subject tracking requires a reframe effect",
                args.effect_id, effect.name
            )));
        }
        let Some((source_width, source_height)) = document
            .asset(clip.asset)
            .and_then(|asset| asset.resolution)
        else {
            return Ok(error_text(format!(
                "clip {} source resolution is required to plan full tracked-subject containment",
                args.clip_id
            )));
        };
        if source_width == 0 || source_height == 0 {
            return Ok(error_text(format!(
                "clip {} has invalid source resolution {source_width}x{source_height}",
                args.clip_id
            )));
        }
        if !(1..=75).contains(&args.subject_width_percent)
            || !(1..=75).contains(&args.subject_height_percent)
        {
            return Ok(error_text(
                "subject_width_percent and subject_height_percent must each be in 1..=75",
            ));
        }
        let duration = match document.clip_duration(clip) {
            Ok(duration) => duration,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let start = args.start_local_frame.unwrap_or(TimeCode::ZERO);
        let end = args.end_local_frame.unwrap_or(duration);
        if start < TimeCode::ZERO || end > duration || end <= start {
            return Ok(error_text(format!(
                "tracking range {start}..{end} is outside clip-local range 0..{duration}"
            )));
        }
        let step = args.step_frames.unwrap_or(DEFAULT_TRACKING_STEP_FRAMES);
        if !(1..=120).contains(&step) {
            return Ok(error_text("step_frames must be in 1..=120"));
        }
        let sample_frames = tracking_sample_frames(start..end, step);
        if sample_frames.len() > MAX_TRACKING_SAMPLES {
            return Ok(error_text(format!(
                "tracking would render {} samples; increase step_frames to stay at or below {MAX_TRACKING_SAMPLES}",
                sample_frames.len()
            )));
        }
        let stored_focus = |basis_points: &str, percent: &str| -> u8 {
            if let Some(value) = effect.integer_parameter_at(basis_points, start) {
                let rounded = (value.clamp(0, 10_000) + 50) / 100;
                return u8::try_from(rounded).unwrap_or(50);
            }
            effect
                .integer_parameter_at(percent, start)
                .map_or(50, |value| u8::try_from(value.clamp(0, 100)).unwrap_or(50))
        };
        let initial_x = args
            .initial_subject_x_percent
            .unwrap_or_else(|| stored_focus("focus_x_basis_points", "focus_x_percent"));
        let initial_y = args
            .initial_subject_y_percent
            .unwrap_or_else(|| stored_focus("focus_y_basis_points", "focus_y_percent"));
        if initial_x > 100 || initial_y > 100 {
            return Ok(error_text(
                "initial_subject_x_percent and initial_subject_y_percent must be in 0..=100",
            ));
        }
        let focus_bounds = [
            args.minimum_focus_x_percent.unwrap_or(0),
            args.maximum_focus_x_percent.unwrap_or(100),
            args.minimum_focus_y_percent.unwrap_or(0),
            args.maximum_focus_y_percent.unwrap_or(100),
        ];
        if focus_bounds.iter().any(|value| *value > 100)
            || focus_bounds[0] > focus_bounds[1]
            || focus_bounds[2] > focus_bounds[3]
        {
            return Ok(error_text(
                "focus bounds must be ordered percentages in 0..=100",
            ));
        }
        let focus_dead_zone = args
            .focus_dead_zone_percent
            .unwrap_or(DEFAULT_REFRAME_DEAD_ZONE_PERCENT);
        if focus_dead_zone > 25 {
            return Ok(error_text("focus_dead_zone_percent must be in 0..=25"));
        }
        let maximum_focus_step = args
            .maximum_focus_step_percent
            .unwrap_or(DEFAULT_REFRAME_MAXIMUM_STEP_PERCENT);
        if !(1..=25).contains(&maximum_focus_step) {
            return Ok(error_text("maximum_focus_step_percent must be in 1..=25"));
        }
        let search_radius = args
            .search_radius_percent
            .unwrap_or(DEFAULT_TRACKING_SEARCH_RADIUS_PERCENT);
        if !(1..=25).contains(&search_radius) {
            return Ok(error_text("search_radius_percent must be in 1..=25"));
        }
        let max_width = args.max_width.unwrap_or(DEFAULT_TRACKING_WIDTH);
        if !(64..=512).contains(&max_width) {
            return Ok(error_text("max_width must be in 64..=512"));
        }
        if let Some(refused) = follows_another(clip) {
            return Ok(error_text(refused));
        }
        if let Some(refused) = pin_during_tracking(effect_chain(clip), &sample_frames) {
            return Ok(error_text(refused.recovery));
        }
        let seed_transform = resolve_layer_transform_at(effect_chain(clip), start);
        let seed_center_percent = match composite_seed_percent(
            seed_transform,
            [f64::from(initial_x) / 100.0, f64::from(initial_y) / 100.0],
        ) {
            Ok(percent) => percent,
            Err(seed) => {
                return Ok(tracking_seed_outside_composite_error(
                    ["initial_subject_x_percent", "initial_subject_y_percent"],
                    args.clip_id,
                    start,
                    seed_transform,
                    &seed,
                    &[],
                )
                .into_tool());
            }
        };
        let subject_box_percent = [
            i64::from(args.subject_width_percent),
            i64::from(args.subject_height_percent),
        ];
        let box_percent = [
            tracked_box_percent(subject_box_percent[0], seed_transform.scale),
            tracked_box_percent(subject_box_percent[1], seed_transform.scale),
        ];
        let scale_extremes = layer_scale_extremes(effect_chain(clip), &sample_frames);
        if let Some((offending, [template_width, template_height])) = scale_extremes
            .and_then(|extremes| offending_template_scale(subject_box_percent, extremes))
        {
            return Ok(error_text(format!(
                "subject_width_percent and subject_height_percent must each be in 1..=75 for tracking; the {}x{} percent subject maps to a {}x{} percent template on the composite at layer scale {} at clip-local frame {}",
                subject_box_percent[0],
                subject_box_percent[1],
                template_width,
                template_height,
                offending.scale,
                offending.frame,
            )));
        }
        let tracked = match self.track_clip_region(&RegionTrackingRequest {
            document: &document,
            clip_id: args.clip_id,
            clip_timeline_start: clip.timeline_start,
            sample_frames: &sample_frames,
            center_percent: seed_center_percent,
            box_percent,
            search_radius_percent: search_radius,
            max_width,
            excluded_effect: args.effect_id,
        }) {
            Ok(tracked) => tracked,
            Err(error) => return Ok(error_text(error)),
        };
        let sample_transforms = tracked
            .observations
            .iter()
            .map(|observation| {
                resolve_layer_transform_at(effect_chain(clip), observation.local_frame)
            })
            .collect::<Vec<_>>();
        let composite_samples = tracked
            .observations
            .iter()
            .map(|observation| {
                tracked_subject_bounds(observation, tracked.width, tracked.height, box_percent)
            })
            .collect::<Vec<_>>();
        let layer_centres = tracked
            .observations
            .iter()
            .zip(&sample_transforms)
            .map(|(observation, transform)| {
                tracked_centre_layer_unit(
                    observation.center,
                    tracked.width,
                    tracked.height,
                    *transform,
                )
            })
            .collect::<Vec<_>>();
        let provenance_samples = tracked
            .observations
            .iter()
            .zip(&layer_centres)
            .map(|(observation, centre)| {
                layer_subject_bounds(observation.local_frame, *centre, subject_box_percent)
            })
            .collect::<Vec<_>>();
        let containment = provenance_samples
            .iter()
            .map(|subject| {
                let target_aspect_basis_points = effect
                    .integer_parameter_at("target_aspect_basis_points", subject.at)
                    .ok_or_else(|| {
                        format!(
                            "reframe effect {} has no target_aspect_basis_points at frame {}",
                            args.effect_id, subject.at
                        )
                    })?;
                tracked_subject_focus_constraint(
                    *subject,
                    source_width,
                    source_height,
                    target_aspect_basis_points,
                )
            })
            .collect::<Result<Vec<_>, _>>();
        let containment = match containment {
            Ok(constraints) => constraints,
            Err(error) => return Ok(error_text(error)),
        };
        let samples = tracked
            .observations
            .iter()
            .zip(&layer_centres)
            .map(|(observation, layer)| SubjectCenterBasisPointSample {
                at: observation.local_frame,
                x_basis_points: layer_unit_to_basis_points(layer[0]),
                y_basis_points: layer_unit_to_basis_points(layer[1]),
                confidence_basis_points: observation.confidence_basis_points,
            })
            .collect::<Vec<_>>();
        let reframe = match plan_subject_reframe_basis_points_with_containment(
            &document,
            SubjectReframeSettings {
                clip: args.clip_id,
                effect: args.effect_id,
                bounds: ReframeFocusBounds {
                    min_x_percent: i64::from(focus_bounds[0]),
                    max_x_percent: i64::from(focus_bounds[1]),
                    min_y_percent: i64::from(focus_bounds[2]),
                    max_y_percent: i64::from(focus_bounds[3]),
                },
                minimum_confidence_basis_points: 0,
                focus_dead_zone_percent: focus_dead_zone,
                maximum_focus_step_percent: maximum_focus_step,
            },
            &samples,
            &containment,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "full tracked-subject containment could not be planned: {error}"
                )));
            }
        };
        let x_curve = &reframe.focus_x_curve;
        let y_curve = &reframe.focus_y_curve;
        let focus_keyframes = tracked
            .observations
            .iter()
            .zip(&x_curve.keyframes)
            .zip(&y_curve.keyframes)
            .map(|((observation, x), y)| {
                serde_json::json!({
                    "frame": observation.local_frame.0,
                    "x_basis_points": x.value,
                    "y_basis_points": y.value,
                    "confidence": observation.confidence_basis_points,
                })
            })
            .collect::<Vec<_>>();
        let minimum_confidence = tracked
            .observations
            .iter()
            .map(|observation| observation.confidence_basis_points)
            .min()
            .unwrap_or_default();
        let provenance = ReframeSubjectProvenance {
            clip: args.clip_id,
            effect: args.effect_id,
            samples: provenance_samples.clone(),
        };
        let provenance_label = encode_reframe_subject_provenance(&provenance);
        let existing_provenance_marker = document.markers.iter().find_map(|marker| {
            decode_reframe_subject_provenance(&marker.label)
                .ok()
                .flatten()
                .filter(|existing| {
                    existing.clip == args.clip_id && existing.effect == args.effect_id
                })
                .map(|_| marker.id)
        });
        let provenance_operation = if let Some(marker) = existing_provenance_marker {
            Operation::SetMarkerParam {
                marker,
                name: "label".to_owned(),
                value: ParamValue::Text(provenance_label),
            }
        } else {
            let next_marker_id = document
                .markers
                .iter()
                .map(|marker| marker.id.0)
                .max()
                .unwrap_or_default()
                .checked_add(1)
                .map(MarkerId)
                .ok_or_else(|| {
                    McpError::internal_error("marker id space is exhausted".to_owned(), None)
                })?;
            Operation::AddMarker {
                marker: Marker {
                    id: next_marker_id,
                    position: clip.timeline_start,
                    label: provenance_label,
                    color_token: 3,
                },
            }
        };
        let subject_samples = tracked
            .observations
            .iter()
            .zip(&samples)
            .zip(&sample_transforms)
            .zip(&composite_samples)
            .zip(&provenance_samples)
            .map(|((((observation, sample), transform), composite), layer)| {
                serde_json::json!({
                    "local_frame": observation.local_frame.0,
                    "project_frame": observation.project_frame.0,
                    "layer_x_basis_points": sample.x_basis_points,
                    "layer_y_basis_points": sample.y_basis_points,
                    "composite_center_pixel": observation.center,
                    "composite_x_basis_points": matte_track_centre_basis_points(
                        observation.center[0],
                        tracked.width,
                    ),
                    "composite_y_basis_points": matte_track_centre_basis_points(
                        observation.center[1],
                        tracked.height,
                    ),
                    "composite_bounds_basis_points": {
                        "left": composite.left_basis_points,
                        "right": composite.right_basis_points,
                        "top": composite.top_basis_points,
                        "bottom": composite.bottom_basis_points,
                    },
                    "layer_bounds_basis_points": {
                        "left": layer.left_basis_points,
                        "right": layer.right_basis_points,
                        "top": layer.top_basis_points,
                        "bottom": layer.bottom_basis_points,
                    },
                    "layer_transform": {
                        "scale": transform.scale,
                        "offset_x": transform.offset_x,
                        "offset_y": transform.offset_y,
                    },
                    "confidence_basis_points": observation.confidence_basis_points,
                })
            })
            .collect::<Vec<_>>();
        let mut operations = reframe.operations;
        operations.push(provenance_operation);
        let plan = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "tracked reframe keyframes do not fit the current clip: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "clip_id": args.clip_id.0,
            "effect_id": args.effect_id.0,
            "range": {"start": start.0, "end": end.0, "step_frames": step},
            "subject_template": {
                "width_percent": args.subject_width_percent,
                "height_percent": args.subject_height_percent,
                "initial_center_percent": {"x": initial_x, "y": initial_y},
                "composite_box_percent": box_percent,
                "composite_seed_center_percent": seed_center_percent,
            },
            "coordinate_space": {
                "measured_on": "composited thumbnail, whose uv is the output frame",
                "written_in": "layer uv, which is where the reframe crop window is centred",
                "thumbnail": {"width": tracked.width, "height": tracked.height},
                "pixel_to_unit": "u_composite = (pixel + 0.5) / extent",
                "composite_to_layer": "u_layer = (u_composite - 0.5) / scale - (offset_x, offset_y) / (2 * scale) + 0.5",
                "unit_to_basis_points": "focus_basis_points = round(u_layer * 10000), clamped to 0..=10000",
                "seed_center_percent": seed_center_percent,
                "box_percent": box_percent,
                "box_percent_rule": "the subject template rescaled by the layer scale: box_percent = round([subject_width_percent, subject_height_percent] * scale) (CC5 §5.2)",
                "per_frame_transform": true,
                "keyframed_transform": keyframed_transform_note(seed_transform.scale, scale_extremes),
                "containment_space": "containment is planned in layer uv: each sample's box is the converted layer centre bracketed by the declared subject_width/height_percent (half extent = percent * 50 basis points), rounded outward — floor on left/top, ceil on right/bottom — and clamped to 0..=10000. The composite template bounds are provenance only and are never converted into the constraint, because that template is sized once at the seed frame's scale. The provenance marker records these layer-space bounds",
                "samples": tracked
                    .observations
                    .iter()
                    .zip(&sample_transforms)
                    .map(|(observation, transform)| serde_json::json!({
                        "local_frame": observation.local_frame.0,
                        "scale": transform.scale,
                        "offset_x": transform.offset_x,
                        "offset_y": transform.offset_y,
                    }))
                    .collect::<Vec<_>>(),
            },
            "subject_samples": subject_samples,
            "focus_bounds_percent": {
                "minimum_x": focus_bounds[0],
                "maximum_x": focus_bounds[1],
                "minimum_y": focus_bounds[2],
                "maximum_y": focus_bounds[3],
            },
            "camera_stabilization": {
                "controller": "offline_lookahead_containment",
                "subject_dead_zone_percent": focus_dead_zone,
                "maximum_step_percent": maximum_focus_step,
                "observation_filter": "three_sample_median",
                "keyframe_interpolation": "linear",
            },
            "minimum_confidence_basis_points": minimum_confidence,
            "focus_keyframes": focus_keyframes,
            "prepared_edit_plan": {
                "plan_id": plan.id,
                "expected_revision": revision,
                "preview": plan.preview,
            },
            "detection_boundary": "tracks the explicitly supplied subject region; no learned person or face detection",
        });
        Ok(success_structured(
            format!(
                "tracked and stabilized reframe effect {} on clip {} across {} samples (minimum confidence {minimum_confidence}/10000) as edit plan {}; review low-confidence spans and the preview, then commit it at timeline revision {revision}",
                args.effect_id,
                args.clip_id,
                tracked.observations.len(),
                plan.id,
            ),
            structured,
        ))
    }

    pub(super) fn track_clip_region(
        &self,
        request: &RegionTrackingRequest<'_>,
    ) -> Result<TrackedRegion, String> {
        TrackedRegion::measure(self.analysis.as_ref(), request, None)
    }
}

struct WindowPlan<'a> {
    effect: &'a Effect,
    start: TimeCode,
    end: TimeCode,
    step: i64,
    minimum_confidence: i64,
    tracked: TrackedRegion,
    transform: LayerTransform,
    box_percent: [i64; 2],
    names: [&'static str; 2],
    curves: [AutomationCurve; 2],
}

impl WindowPlan<'_> {
    fn operations(&self, clip: ClipId) -> Vec<Operation> {
        self.names
            .iter()
            .zip(&self.curves)
            .map(|(name, curve)| Operation::SetEffectKeyframes {
                clip,
                effect: self.effect.id,
                name: (*name).to_owned(),
                curve: curve.clone(),
            })
            .collect()
    }
}

impl TrackingObservation {
    fn composite(self, tracked: &TrackedRegion) -> [i64; 2] {
        [
            matte_track_centre_basis_points(self.center[0], tracked.width),
            matte_track_centre_basis_points(self.center[1], tracked.height),
        ]
    }
}

impl TrackedRegion {
    fn window_records(
        &self,
        transform: LayerTransform,
        minimum_confidence: i64,
    ) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
        let mut observations = Vec::new();
        let mut low_confidence_samples = Vec::new();
        for observation in &self.observations {
            let composite = observation.composite(self);
            let layer = transform.composite_to_layer_basis_points(composite);
            let record = serde_json::json!({
                "local_frame": observation.local_frame.0,
                "project_frame": observation.project_frame.0,
                "center_x_basis_points": layer[0],
                "center_y_basis_points": layer[1],
                "composite_center_x_basis_points": composite[0],
                "composite_center_y_basis_points": composite[1],
                "center_pixel": observation.center,
                "confidence_basis_points": observation.confidence_basis_points,
            });
            if i64::from(observation.confidence_basis_points) < minimum_confidence {
                low_confidence_samples.push(record);
                continue;
            }
            observations.push(record);
        }

        (observations, low_confidence_samples)
    }
}

struct WindowError {
    message: String,
    detail: Option<(&'static str, serde_json::Value)>,
}

impl WindowError {
    fn text(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            detail: None,
        }
    }

    fn matte(code: &'static str, message: &str, details: &serde_json::Value) -> Self {
        Self {
            message: message.to_owned(),
            detail: Some((code, details.clone())),
        }
    }

    fn into_tool(self) -> CallToolResult {
        match self.detail {
            Some((code, details)) => matte_error_result(code, &self.message, &details),
            None => error_text(self.message),
        }
    }
}

/// Keep just the editor's sampled pictures for scrubbing the proposed window.
struct WindowCapture<'a> {
    progress: &'a TrackingProgress,
    pictures: Vec<RgbaImage>,
}

impl WindowCapture<'_> {
    const MAX_BYTES: usize = 64 * 1024 * 1024;

    fn record(&mut self, image: &RgbaImage) -> Result<(), String> {
        self.progress.check_cancelled()?;
        // Bound retained preview memory even for very tall source pictures.
        if image.width < 3
            || image.height < 3
            || u64::from(image.width) * u64::from(image.height) != (image.pixels.len() / 4) as u64
            || !image.pixels.len().is_multiple_of(4)
            || image.pixels.len().saturating_mul(self.pictures.len() + 1) > Self::MAX_BYTES
        {
            return Err("Try a shorter range or a larger step for this picture size.".into());
        }
        self.pictures.push(image.clone());
        self.progress.set_completed(self.pictures.len());
        Ok(())
    }
}

impl TrackedRegion {
    fn measure(
        analysis: &dyn Analysis,
        request: &RegionTrackingRequest<'_>,
        mut capture: Option<&mut WindowCapture<'_>>,
    ) -> Result<Self, String> {
        let isolated = Arc::new(tracking_isolation(
            request.document,
            request.clip_id,
            Some(request.excluded_effect),
        ));
        let project_frame = |local: TimeCode| {
            request
                .clip_timeline_start
                .checked_add(local)
                .ok_or_else(|| "tracking frame overflowed".to_owned())
        };
        let Some(first_local) = request.sample_frames.first().copied() else {
            return Err("tracking requires at least one sample".to_owned());
        };
        let first_project = project_frame(first_local)?;
        let mut previous = analysis
            .thumbnail_for_document(Arc::clone(&isolated), first_project, request.max_width)
            .map_err(|error| error.to_string())?;
        if let Some(pass) = &mut capture {
            pass.record(&previous)?;
        }
        let width = previous.width;
        let height = previous.height;
        let half_size = tracking_half_size(&previous, request.box_percent);
        let mut center = clamp_tracking_center(
            &previous,
            [
                percent_to_pixel(request.center_percent[0], width),
                percent_to_pixel(request.center_percent[1], height),
            ],
            half_size,
        );
        let mut observations = vec![TrackingObservation {
            local_frame: first_local,
            project_frame: first_project,
            center,
            confidence_basis_points: 10_000,
        }];

        for local_frame in request.sample_frames.iter().copied().skip(1) {
            if let Some(pass) = &capture {
                pass.progress.check_cancelled()?;
            }
            let project_frame = project_frame(local_frame)?;
            let current = analysis
                .thumbnail_for_document(Arc::clone(&isolated), project_frame, request.max_width)
                .map_err(|error| error.to_string())?;
            if current.width != width || current.height != height {
                return Err("tracking compositor resolution changed between samples".to_owned());
            }
            if let Some(pass) = &mut capture {
                pass.record(&current)?;
            }
            let tracked = track_region(
                &previous,
                &current,
                center,
                half_size,
                request.search_radius_percent,
            );
            center = tracked.center;
            observations.push(TrackingObservation {
                local_frame,
                project_frame,
                center,
                confidence_basis_points: tracked.confidence_basis_points,
            });
            previous = current;
        }

        Ok(Self {
            observations,
            width,
            height,
        })
    }
}

pub(super) const DEFAULT_TRACKING_STEP_FRAMES: i64 = 5;
pub(super) const DEFAULT_TRACKING_SEARCH_RADIUS_PERCENT: u8 = 10;
pub(super) const DEFAULT_TRACKING_WIDTH: u32 = 256;
pub(super) const DEFAULT_REFRAME_DEAD_ZONE_PERCENT: u8 = 6;
pub(super) const DEFAULT_REFRAME_MAXIMUM_STEP_PERCENT: u8 = 2;
pub(super) const MAX_TRACKING_SAMPLES: usize = 120;
/// The CC5 §2.2 matte-invert control, named once so the `outside_only` proof
/// variant and its test cannot drift apart.
pub(super) const MATTE_INVERT_PARAMETER: &str = "matte_invert";
/// Compact marker-label sidecar for deterministic subject-tracking evidence.
///
/// Effects intentionally accept only registered render parameters, so this
/// marker is the smallest document-native place to retain non-rendering
/// tracker evidence through delivery materialization without exposing one
/// operation per observation to the editing model.
pub(crate) const REFRAME_SUBJECT_PROVENANCE_PREFIX: &str = "__kinewright_reframe_subject_v1:";
pub(super) const REFRAME_SUBJECT_PROVENANCE_HEADER_BYTES: usize = 18;
pub(super) const REFRAME_SUBJECT_PROVENANCE_SAMPLE_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrackingObservation {
    pub(super) local_frame: TimeCode,
    pub(super) project_frame: TimeCode,
    pub(super) center: [u32; 2],
    pub(super) confidence_basis_points: u16,
}

/// Conservative source-normalized bounds for one tracked subject sample.
///
/// Coordinates use basis points so the evaluator can distinguish an actual
/// camera follow from an integer-percent approximation without making the
/// reframe effect itself carry non-rendering parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrackedSubjectBounds {
    pub at: TimeCode,
    pub left_basis_points: u16,
    pub right_basis_points: u16,
    pub top_basis_points: u16,
    pub bottom_basis_points: u16,
}

/// Compact, document-persisted tracking evidence associated with one reframe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReframeSubjectProvenance {
    pub clip: ClipId,
    pub effect: EffectId,
    pub samples: Vec<TrackedSubjectBounds>,
}

pub(super) struct RegionTrackingRequest<'a> {
    pub(super) document: &'a Document,
    pub(super) clip_id: ClipId,
    pub(super) clip_timeline_start: TimeCode,
    pub(super) sample_frames: &'a [TimeCode],
    pub(super) center_percent: [u8; 2],
    pub(super) box_percent: [i64; 2],
    pub(super) search_radius_percent: u8,
    pub(super) max_width: u32,
    /// CC5 §5.2: exactly one effect id, not every effect sharing a name.
    /// This narrows the exclusion from *every effect with that name* to the one
    /// node being tracked, so a clip carrying two masks keeps the second mask's
    /// alpha in the tracking thumbnails — which is the correct behaviour.
    pub(super) excluded_effect: EffectId,
}

pub(super) struct TrackedRegion {
    pub(super) observations: Vec<TrackingObservation>,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrackingMatch {
    pub(super) center: [u32; 2],
    pub(super) confidence_basis_points: u16,
}

pub(crate) fn encode_reframe_subject_provenance(provenance: &ReframeSubjectProvenance) -> String {
    let sample_count = u16::try_from(provenance.samples.len()).unwrap_or(u16::MAX);
    let mut bytes = Vec::with_capacity(
        REFRAME_SUBJECT_PROVENANCE_HEADER_BYTES
            .saturating_add(usize::from(sample_count) * REFRAME_SUBJECT_PROVENANCE_SAMPLE_BYTES),
    );
    bytes.extend_from_slice(&provenance.clip.0.to_le_bytes());
    bytes.extend_from_slice(&provenance.effect.0.to_le_bytes());
    bytes.extend_from_slice(&sample_count.to_le_bytes());
    for sample in provenance.samples.iter().take(usize::from(sample_count)) {
        bytes.extend_from_slice(&sample.at.0.to_le_bytes());
        bytes.extend_from_slice(&sample.left_basis_points.to_le_bytes());
        bytes.extend_from_slice(&sample.right_basis_points.to_le_bytes());
        bytes.extend_from_slice(&sample.top_basis_points.to_le_bytes());
        bytes.extend_from_slice(&sample.bottom_basis_points.to_le_bytes());
    }
    format!(
        "{REFRAME_SUBJECT_PROVENANCE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes)
    )
}

/// Decode one opaque marker-label tracking sidecar.
///
/// Non-provenance labels return `Ok(None)` so ordinary user markers stay
/// entirely outside this contract. A matching prefix with malformed data is
/// intentionally an error: silently ignoring corrupted tracking evidence
/// would let a static or wrong-direction reframe pass evaluation.
pub(crate) fn decode_reframe_subject_provenance(
    label: &str,
) -> Result<Option<ReframeSubjectProvenance>, String> {
    let Some(encoded) = label.strip_prefix(REFRAME_SUBJECT_PROVENANCE_PREFIX) else {
        return Ok(None);
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| format!("invalid base64: {error}"))?;
    if bytes.len() < REFRAME_SUBJECT_PROVENANCE_HEADER_BYTES {
        return Err("missing provenance header".to_owned());
    }
    let decode_id = |offset: usize| {
        let slice = bytes
            .get(offset..offset.saturating_add(8))
            .ok_or_else(|| "truncated provenance header".to_owned())?;
        let array: [u8; 8] = slice
            .try_into()
            .map_err(|_| "invalid provenance header width".to_owned())?;
        Ok::<u64, String>(u64::from_le_bytes(array))
    };
    let read_u16 = |offset: usize| {
        let slice = bytes
            .get(offset..offset.saturating_add(2))
            .ok_or_else(|| "truncated provenance sample".to_owned())?;
        let array: [u8; 2] = slice
            .try_into()
            .map_err(|_| "invalid provenance sample width".to_owned())?;
        Ok::<u16, String>(u16::from_le_bytes(array))
    };
    let decode_frame = |offset: usize| {
        let slice = bytes
            .get(offset..offset.saturating_add(8))
            .ok_or_else(|| "truncated provenance sample".to_owned())?;
        let array: [u8; 8] = slice
            .try_into()
            .map_err(|_| "invalid provenance sample width".to_owned())?;
        Ok::<i64, String>(i64::from_le_bytes(array))
    };
    let clip = ClipId(decode_id(0)?);
    let effect = EffectId(decode_id(8)?);
    let sample_count = usize::from(read_u16(16)?);
    if sample_count > MAX_TRACKING_SAMPLES {
        return Err(format!(
            "contains {sample_count} samples, above the {MAX_TRACKING_SAMPLES} sample limit"
        ));
    }
    let expected_length = REFRAME_SUBJECT_PROVENANCE_HEADER_BYTES
        .saturating_add(sample_count.saturating_mul(REFRAME_SUBJECT_PROVENANCE_SAMPLE_BYTES));
    if bytes.len() != expected_length {
        return Err(format!(
            "expected {expected_length} bytes for {sample_count} samples, found {}",
            bytes.len()
        ));
    }
    if sample_count == 0 {
        return Err("contains no tracked subject samples".to_owned());
    }
    let mut samples = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let offset = REFRAME_SUBJECT_PROVENANCE_HEADER_BYTES
            .saturating_add(index.saturating_mul(REFRAME_SUBJECT_PROVENANCE_SAMPLE_BYTES));
        let at = TimeCode(decode_frame(offset)?);
        let left_basis_points = read_u16(offset + 8)?;
        let right_basis_points = read_u16(offset + 10)?;
        let top_basis_points = read_u16(offset + 12)?;
        let bottom_basis_points = read_u16(offset + 14)?;
        if at < TimeCode::ZERO
            || left_basis_points > right_basis_points
            || top_basis_points > bottom_basis_points
            || right_basis_points > 10_000
            || bottom_basis_points > 10_000
        {
            return Err(format!("sample {index} has invalid bounds"));
        }
        if samples
            .last()
            .is_some_and(|previous: &TrackedSubjectBounds| at <= previous.at)
        {
            return Err(format!("sample {index} is not strictly ordered"));
        }
        samples.push(TrackedSubjectBounds {
            at,
            left_basis_points,
            right_basis_points,
            top_basis_points,
            bottom_basis_points,
        });
    }
    Ok(Some(ReframeSubjectProvenance {
        clip,
        effect,
        samples,
    }))
}

/// A dead zone deliberately lags. That is right for a virtual camera and wrong
/// for a matte, which must stay on the subject (CC5 §5.2).
pub(crate) const MATTE_TRACK_DEAD_ZONE_BASIS_POINTS: i64 = 0;

/// 8 % of the frame between samples; at the default 5-frame step, 1.6 % per
/// frame — well above ordinary subject motion, while still rejecting a tracker
/// jump to a false match across the frame (CC5 §5.2).
pub(crate) const MATTE_TRACK_MAX_STEP_BASIS_POINTS: i64 = 800;

/// Default confidence floor below which a tracked sample is dropped.
pub(super) const DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS: i64 = 5_000;

/// Fewer surviving samples than this cannot describe motion, so the tool fails
/// typed rather than emitting a one-point curve (CC5 §5.2).
pub(super) const MATTE_TRACK_MINIMUM_SAMPLES: usize = 2;

/// CC5 §5.2's provenance marker, stated so the tool's reach is not inferred.
pub(super) const MATTE_TRACKING_BOUNDARY: &str = "tracks the explicitly supplied window rectangle by normalized SAD template match on composited thumbnails; no learned object, face, or skin detection, no scale or rotation estimation, and no occlusion handling. rotation_centidegrees, half_width_basis_points, and half_height_basis_points are never written.";

/// One layer's resolved geometric transform over a tracked range (CC5 §5.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LayerTransform {
    /// Product of the enabled coarse and fine uniform scales.
    pub(super) scale: f64,
    /// Horizontal shift in compositor units (two per frame width).
    pub(super) offset_x: f64,
    /// Vertical shift in compositor units (two per frame height).
    pub(super) offset_y: f64,
}

impl LayerTransform {
    /// The identity layer: no scale, no offset.
    pub(super) const IDENTITY: Self = Self {
        scale: 1.0,
        offset_x: 0.0,
        offset_y: 0.0,
    };

    /// Map a layer uv to the composited frame's uv (CC5 §5.2).
    ///
    /// Derived from `compositor.wgsl`'s vertex stage, which places the layer
    /// quad at NDC `p = q·scale + (offset_x, −offset_y)` and hands the
    /// fragment stage `uv.y = (1 − ndc.y)/2`. The two sign flips on y — the
    /// shader's own negation and the flip built into the uv convention —
    /// cancel exactly, so **both** axes carry `+offset/2`:
    ///
    /// `u_composite = scale·(u_layer − 0.5) + (offset_x, offset_y)/2 + 0.5`
    ///
    /// Each offset includes both the coarse and fine shifts.
    pub(super) fn layer_to_composite(self, layer: [f64; 2]) -> [f64; 2] {
        [
            (layer[0] - 0.5).mul_add(self.scale, self.offset_x / 2.0) + 0.5,
            (layer[1] - 0.5).mul_add(self.scale, self.offset_y / 2.0) + 0.5,
        ]
    }

    /// CC5 §5.2's normative composite → layer conversion, in normalized uv.
    ///
    /// The exact inverse of [`Self::layer_to_composite`], **unclamped**:
    ///
    /// `u_layer = (u_composite − 0.5)/scale − (offset_x, offset_y)/(2·scale) + 0.5`
    ///
    /// No clamp, deliberately: a layer scaled below 1 occupies only part of the
    /// composite, so composite coordinates outside the layer's own quad map to
    /// layer coordinates outside `0..=1`, and every caller decides for itself
    /// what to do with them. A degenerate `scale <= 0` collapses the quad and
    /// has no inverse, so the composite coordinate is returned unchanged rather
    /// than divided by zero.
    pub(super) fn composite_to_layer_unit(self, unit: [f64; 2]) -> [f64; 2] {
        let convert = |value: f64, offset: f64| {
            if self.scale <= 0.0 {
                return value;
            }
            (value - 0.5 - offset / 2.0) / self.scale + 0.5
        };
        [
            convert(unit[0], self.offset_x),
            convert(unit[1], self.offset_y),
        ]
    }

    /// [`Self::composite_to_layer_unit`] in basis points, clamped to CC5
    /// §2.2's matte window centre range.
    pub(super) fn composite_to_layer_basis_points(self, composite: [i64; 2]) -> [i64; 2] {
        #[allow(clippy::cast_precision_loss)]
        let unit = self.composite_to_layer_unit([
            composite[0] as f64 / 10_000.0,
            composite[1] as f64 / 10_000.0,
        ]);
        unit.map(|layer| {
            #[allow(clippy::cast_possible_truncation)]
            let basis_points = (layer * 10_000.0).round() as i64;
            basis_points.clamp(
                kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
            )
        })
    }
}

/// Tracking reads a layer's own transform to place what it finds, which is not
/// where a layer is that follows another clip.
fn follows_another(clip: &Clip) -> Option<String> {
    clip.parent.as_ref()?;
    Some(format!(
        "clip {} follows another clip or has a parent offset, so a tracked place cannot be stored on it; clear them first with set_clip_parent",
        clip.id
    ))
}

fn pin_during_tracking(
    effects: &[Effect],
    frames: &[TimeCode],
) -> Option<LayerTransformUnsupported> {
    let (&first, &last) = (frames.first()?, frames.last()?);
    effects
        .iter()
        .any(|effect| {
            effect.name == "corner_pin"
                && effect
                    .enabled_curve
                    .as_ref()
                    .map_or(effect.enabled, |curve| {
                        !curve.values_stay_in(first, last, ..1)
                    })
        })
        .then(|| LayerTransformUnsupported {
            field: "corner_pin",
            observed: serde_json::json!({"first_frame":first.0,"last_frame":last.0}),
            allowed: "a layer without corner pins",
            recovery: "Disable the corner pin before tracking.",
        })
}

/// A placement that the fixed window template cannot represent.
pub(super) struct LayerTransformUnsupported {
    pub(super) field: &'static str,
    pub(super) observed: serde_json::Value,
    allowed: &'static str,
    recovery: &'static str,
}

/// Resolve one layer's scale and offset at exactly one frame.
///
/// As in the compositor, enabled transforms add their coarse and fine
/// offsets and multiply their uniform scales. Resolve them at each sample
/// so a keyframed transform also maps back into the layer at that frame.
pub(super) fn resolve_layer_transform_at(effects: &[Effect], frame: TimeCode) -> LayerTransform {
    use kinewright_core::EffectUniform as U;

    let mut transform = LayerTransform::IDENTITY;
    for effect in effects.iter().filter(|effect| effect.is_enabled_at(frame)) {
        let Some(descriptor) = kinewright_core::effect_descriptor(&effect.name) else {
            continue;
        };
        for parameter in descriptor.parameters {
            let value = effect
                .integer_parameter_at(parameter.name, frame)
                .unwrap_or(parameter.neutral);
            #[allow(clippy::cast_precision_loss)]
            let value = value as f64;
            match parameter.uniform {
                U::Scale => transform.scale *= value / 100.0,
                U::OffsetX => transform.offset_x += value / 50.0,
                U::OffsetY => transform.offset_y += value / 50.0,
                U::ScaleFine => transform.scale *= value / 10_000.0,
                U::OffsetXBasisPoints => transform.offset_x += value / 5_000.0,
                U::OffsetYBasisPoints => transform.offset_y += value / 5_000.0,
                _ => {}
            }
        }
    }
    transform
}

/// Equal products of stacked percentages can round differently.
fn same_placement_value(a: f64, b: f64, roundoff: f64) -> bool {
    (a - b).abs() <= roundoff * a.abs().max(b.abs())
}

/// Reduce the compositor's placement to CC5's single scale and centre offset.
/// As in `Placement::of`, axis scales multiply, turns add and the last anchor wins.
fn window_transform_at(
    effects: &[Effect],
    frame: TimeCode,
    roundoff: f64,
) -> Result<LayerTransform, LayerTransformUnsupported> {
    let mut axis = [1.0_f64; 2];
    let mut rotation = 0_i64;
    let mut anchor = [0.5; 2];
    for effect in effects
        .iter()
        .filter(|effect| effect.name == "transform" && effect.is_enabled_at(frame))
    {
        for (scale, name) in axis.iter_mut().zip(["scale_x_percent", "scale_y_percent"]) {
            #[allow(clippy::cast_precision_loss)]
            let percent = effect.integer_parameter_at(name, frame).unwrap_or(100) as f64;
            *scale *= percent / 100.0;
        }
        rotation += effect
            .integer_parameter_at("rotation_centidegrees", frame)
            .unwrap_or(0);
        anchor = ["anchor_x_basis_points", "anchor_y_basis_points"].map(|name| {
            basis_points_to_unit(effect.integer_parameter_at(name, frame).unwrap_or(5_000))
        });
    }
    if rotation % 36_000 != 0 {
        return Err(LayerTransformUnsupported {
            field: "rotation_centidegrees",
            observed: serde_json::json!({"at_frame": frame.0, "rotation_centidegrees": rotation}),
            allowed: "an unrotated layer",
            recovery: "Set the layer rotation to zero over the tracked range.",
        });
    }
    if !same_placement_value(axis[0], axis[1], roundoff) {
        return Err(LayerTransformUnsupported {
            field: if same_placement_value(axis[0], 1.0, roundoff) {
                "scale_y_percent"
            } else {
                "scale_x_percent"
            },
            observed: serde_json::json!({
                "at_frame": frame.0,
                "scale_x_percent": axis[0] * 100.0,
                "scale_y_percent": axis[1] * 100.0,
            }),
            allowed: "equal horizontal and vertical layer scales",
            recovery: "Set scale_x_percent and scale_y_percent to the same value over the tracked range.",
        });
    }
    let mut transform = resolve_layer_transform_at(effects, frame);
    transform.scale *= axis[0];
    // Scaling about a instead of 0.5 shifts the result by (a - 0.5)(1 - s)
    // in frame shares. CC5 offsets count two units per frame.
    transform.offset_x += (2.0 * anchor[0] - 1.0) * (1.0 - transform.scale);
    transform.offset_y += (2.0 * anchor[1] - 1.0) * (1.0 - transform.scale);
    Ok(transform)
}

/// Resolve one layer's static scale and offset across every sampled frame.
///
/// CC5 §5.2 requires the composite → layer conversion to be one affine map, so
/// a `scale` or `offset` whose resolved value differs between samples is a
/// typed refusal rather than a silently-wrong conversion. A keyframe curve that
/// happens to resolve to one constant value is accepted: the rule is about the
/// values the renderer uses, not about the presence of automation.
pub(super) fn resolve_static_layer_transform(
    effects: &[Effect],
    sample_frames: &[TimeCode],
) -> Result<LayerTransform, LayerTransformUnsupported> {
    if let Some(refused) = pin_during_tracking(effects, sample_frames) {
        return Err(refused);
    }
    // Each transform multiplies master, fine and axis percentages. Allow
    // for rounding on both sides, relative to the scales being compared.
    #[allow(clippy::cast_precision_loss)]
    let count = effects
        .iter()
        .filter(|effect| effect.name == "transform")
        .count() as f64;
    let roundoff = 8.0 * f64::EPSILON * count.max(1.0);
    let mut resolved: Option<LayerTransform> = None;
    for frame in sample_frames {
        let transform = window_transform_at(effects, *frame, roundoff)?;
        match resolved {
            None => resolved = Some(transform),
            Some(first) => {
                for (field, first_value, value) in [
                    ("scale", first.scale, transform.scale),
                    ("offset_x", first.offset_x, transform.offset_x),
                    ("offset_y", first.offset_y, transform.offset_y),
                ] {
                    // Offset cancellation leaves roundoff near the origin.
                    // Unlike scale, offsets are measured in frame units.
                    let same = same_placement_value(first_value, value, roundoff)
                        || (field != "scale" && (first_value - value).abs() <= roundoff);
                    if !same {
                        return Err(LayerTransformUnsupported {
                            field,
                            observed: serde_json::json!({
                                "parameter": field,
                                "at_first_sample": first_value,
                                "at_frame": frame.0,
                                "value_at_frame": value,
                            }),
                            allowed: "a layer scale and offset that resolve to one value across the whole tracked range",
                            recovery: "Clear the transform automation or track a range with a static layer transform. CC5 §5.2 requires one template of one fixed size so the window is reproducible.",
                        });
                    }
                }
            }
        }
    }
    Ok(resolved.unwrap_or(LayerTransform::IDENTITY))
}

/// The clip's effect chain, borrowed for transform resolution.
pub(super) fn effect_chain(clip: &Clip) -> &[Effect] {
    &clip.effects
}

/// One resolved layer scale and the sampled frame it was resolved at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LayerScaleAt {
    pub(super) frame: TimeCode,
    pub(super) scale: f64,
}

/// The smallest and largest layer scale resolved over `sample_frames`.
///
/// CC5 §5.2: the tracking template is sized *once*, at the seed frame's scale,
/// while the composite → layer conversion is redone per frame. A keyframed
/// scale therefore makes the *same* template legal at one end of the range and
/// illegal at the other, so the `1..=75` template gate is applied at both
/// extremes rather than at the seed alone. Returns `None` for an empty range.
pub(super) fn layer_scale_extremes(
    effects: &[Effect],
    sample_frames: &[TimeCode],
) -> Option<(LayerScaleAt, LayerScaleAt)> {
    let mut minimum: Option<LayerScaleAt> = None;
    let mut maximum: Option<LayerScaleAt> = None;
    for frame in sample_frames {
        let resolved = LayerScaleAt {
            frame: *frame,
            scale: resolve_layer_transform_at(effects, *frame).scale,
        };
        if minimum.is_none_or(|current| resolved.scale < current.scale) {
            minimum = Some(resolved);
        }
        if maximum.is_none_or(|current| resolved.scale > current.scale) {
            maximum = Some(resolved);
        }
    }
    minimum.zip(maximum)
}

/// The first resolved scale at which a stored region is an illegal template.
///
/// The template gate is CC5 §5.2's `1..=75` percent of the composited frame.
/// [`tracked_box_percent`] is monotone in the scale, so a region that is legal
/// at both the smallest and the largest resolved scale is legal at every scale
/// between them. Returns the offending scale, the frame it was resolved at, and
/// the template that scale produces.
pub(super) fn offending_template_scale(
    stored_percent: [i64; 2],
    extremes: (LayerScaleAt, LayerScaleAt),
) -> Option<(LayerScaleAt, [i64; 2])> {
    let (minimum, maximum) = extremes;
    [minimum, maximum].into_iter().find_map(|resolved| {
        let template = [
            tracked_box_percent(stored_percent[0], resolved.scale),
            tracked_box_percent(stored_percent[1], resolved.scale),
        ];
        template
            .iter()
            .any(|value| !(1..=75).contains(value))
            .then_some((resolved, template))
    })
}

/// CC5 §5.2's exact statement of what the per-frame transform does and does not
/// cover, for the `coordinate_space` block of both region trackers.
///
/// The *conversion* is redone at every sampled frame; the *template* is sized
/// once, at the seed frame's scale, and is gated against the whole resolved
/// range. Stating the seed scale and both extremes keeps the claim falsifiable.
pub(super) fn keyframed_transform_note(
    seed_scale: f64,
    extremes: Option<(LayerScaleAt, LayerScaleAt)>,
) -> String {
    let range = extremes.map_or_else(
        || "no sampled frames".to_owned(),
        |(minimum, maximum)| {
            format!(
                "{} at clip-local frame {} to {} at clip-local frame {}",
                minimum.scale, minimum.frame, maximum.scale, maximum.frame
            )
        },
    );
    format!(
        "the composite-to-layer conversion is resolved at every sampled frame, so a keyframed scale or offset is converted sample by sample rather than refused; the tracking template itself is sized once, at the seed frame's scale {seed_scale}, and the 1..=75 percent template gate is applied across the resolved scale range {range}"
    )
}

/// A seed centre whose forward map lands outside the composited frame.
pub(super) struct TrackingSeedOutsideComposite {
    pub(super) layer: [f64; 2],
    pub(super) composite: [f64; 2],
}

/// Push one layer-space seed centre forward onto the composite (CC5 §5.2).
///
/// The tracker searches the composited thumbnail, so a seed that maps outside
/// `0..=1` names no pixel at all. Clamping it to the raster edge would silently
/// track whatever happens to sit in the corner, so the caller refuses instead.
pub(super) fn composite_seed_percent(
    transform: LayerTransform,
    layer: [f64; 2],
) -> Result<[u8; 2], TrackingSeedOutsideComposite> {
    let composite = transform.layer_to_composite(layer);
    if composite.iter().any(|unit| !(0.0..=1.0).contains(unit)) {
        return Err(TrackingSeedOutsideComposite { layer, composite });
    }
    Ok([unit_to_percent(composite[0]), unit_to_percent(composite[1])])
}

/// CC5 §5.2's typed refusal for a seed that leaves the composited frame.
///
/// `axis_fields` names the two *caller-editable parameters* the seed came from,
/// horizontal first. The published `field` is the one whose axis actually left
/// `0..=1`, or both of them when both did, so an agent can repair the exact
/// input rather than being handed a generic selector. `extra_observed` carries
/// any caller-specific context — `track_matte_window`'s `window_index`, say —
/// into `observed`, where it belongs now that it no longer names the field.
fn tracking_seed_outside_composite_error(
    axis_fields: [&str; 2],
    clip: ClipId,
    frame: TimeCode,
    transform: LayerTransform,
    seed: &TrackingSeedOutsideComposite,
    extra_observed: &[(&str, serde_json::Value)],
) -> WindowError {
    let outside = [
        !(0.0..=1.0).contains(&seed.composite[0]),
        !(0.0..=1.0).contains(&seed.composite[1]),
    ];
    let field = match outside {
        [true, true] => serde_json::json!([axis_fields[0], axis_fields[1]]),
        [false, true] => serde_json::json!(axis_fields[1]),
        _ => serde_json::json!(axis_fields[0]),
    };
    let mut observed = serde_json::json!({
        "layer_center_unit": seed.layer,
        "composite_center_unit": seed.composite,
        "scale": transform.scale,
        "offset_x": transform.offset_x,
        "offset_y": transform.offset_y,
        "clip_local_frame": frame.0,
    });
    if let Some(map) = observed.as_object_mut() {
        for (name, value) in extra_observed {
            map.insert((*name).to_owned(), value.clone());
        }
    }
    WindowError::matte(
        "tracking_seed_outside_composite",
        &format!(
            "clip {clip}'s layer transform at clip-local frame {frame} places the tracking seed at composite ({:.4}, {:.4}), outside the composited frame",
            seed.composite[0], seed.composite[1],
        ),
        &serde_json::json!({
            "field": field,
            "observed": observed,
            "allowed": "a seed whose forward-mapped composite centre lies in 0..=1 on both axes",
            "recovery_action": "Move the layer back inside the frame over the tracked range, or seed the tracker on a point that is actually visible; the tracker matches composited pixels and a seed off the raster names none (CC5 §5.2).",
            "clip_id": clip.0,
        }),
    )
}

/// CC5 §5.2's tracker-pixel to matte-basis-point conversion.
///
/// The tracker's own `pixel_to_basis_points` divides by `extent − 1`, because
/// it names a *sample position* on a lattice. A matte centre names a *fraction
/// of the extent*, so it divides by `extent` and adds the half-pixel that puts
/// the sample at the pixel centre. The two are deliberately different functions
/// and must not be interchanged; §9.2.11 records the ≤ 17 bp divergence.
pub(super) fn matte_track_centre_basis_points(pixel: u32, extent: u32) -> i64 {
    if extent == 0 {
        return 0;
    }
    let numerator = (u64::from(pixel).saturating_mul(2).saturating_add(1)).saturating_mul(10_000);
    let denominator = u64::from(extent).saturating_mul(2);
    i64::try_from(numerator.saturating_add(u64::from(extent)) / denominator).unwrap_or(10_000)
}

/// The tracking template width or height, as a whole frame percentage.
///
/// CC5 §5.2: the box is the window's bounding box *on the composite*, so a
/// half extent stored in layer basis points is doubled and rescaled by the
/// layer scale.
pub(super) fn matte_track_box_percent(half_extent_basis_points: i64, scale: f64) -> i64 {
    #[allow(clippy::cast_precision_loss)]
    let percent = half_extent_basis_points as f64 * scale / 50.0;
    // Rounding a product of percentages can miss an exact half step.
    let half = percent.floor() + 0.5;
    let snapped = if same_placement_value(percent, half, 8.0 * f64::EPSILON) {
        half
    } else {
        percent
    };
    #[allow(clippy::cast_possible_truncation)]
    {
        snapped.round() as i64
    }
}

/// CC5 §5.2's tracker pixel as a *fraction of the composited extent*.
///
/// The float twin of [`matte_track_centre_basis_points`]:
/// `u_composite = (pixel + 0.5) / extent`.
///
/// Deliberately **not** [`pixel_to_percent`]'s `extent − 1` lattice
/// denominator. `mask_center_x` and `focus_x_basis_points` are read by the
/// compositor as fractions of the extent (`value / 100`, `value / 10000`), not
/// as sample positions on a lattice, so the two conversions are different
/// functions and must not be interchanged.
pub(super) fn tracker_pixel_to_composite_unit(pixel: u32, extent: u32) -> f64 {
    if extent == 0 {
        return 0.5;
    }
    (f64::from(pixel) + 0.5) / f64::from(extent)
}

/// One tracked composite pixel centre as a layer-space unit pair (CC5 §5.2).
pub(super) fn tracked_centre_layer_unit(
    center: [u32; 2],
    width: u32,
    height: u32,
    transform: LayerTransform,
) -> [f64; 2] {
    transform.composite_to_layer_unit([
        tracker_pixel_to_composite_unit(center[0], width),
        tracker_pixel_to_composite_unit(center[1], height),
    ])
}

/// A unit-square coordinate as a whole-percent control value, clamped to
/// `0..=100`.
///
/// Used on layer units to produce the values the plan writes, and on composite
/// units to publish the tracker's raw reading as provenance in the same
/// convention, so the two are directly comparable.
pub(super) fn layer_unit_to_percent(unit: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let percent = (unit * 100.0).round().clamp(0.0, 100.0) as i64;
    percent
}

/// A layer-space unit as a basis-point control value, clamped to `0..=10000`.
pub(super) fn layer_unit_to_basis_points(unit: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let basis_points = (unit * 10_000.0).round().clamp(0.0, 10_000.0) as i64;
    basis_points
}

/// A tracked template extent, rescaled from layer percent onto the composite.
///
/// The mask region and the reframe subject both state a *full* width or height
/// percent in layer space, while the tracker matches on the composite, where
/// the layer scale has already been applied. Mirrors
/// [`matte_track_box_percent`], whose input is a half extent in basis points.
pub(super) fn tracked_box_percent(full_percent: i64, scale: f64) -> i64 {
    #[allow(clippy::cast_precision_loss)]
    let percent = full_percent as f64 * scale;
    #[allow(clippy::cast_possible_truncation)]
    let rounded = percent.round() as i64;
    rounded
}

/// A `0..=10000` basis-point control as a `0.0..=1.0` fraction.
pub(super) fn basis_points_to_unit(basis_points: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let value = basis_points as f64;
    value / 10_000.0
}

/// A normalized coordinate as the tracker's whole-percent seed, clamped.
pub(super) fn unit_to_percent(unit: f64) -> u8 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = (unit * 100.0).round().clamp(0.0, 100.0) as u8;
    percent
}

/// The CC5 §4.2 matte parameters as one compact integer object.
pub(super) fn matte_parameter_object(matte: &kinewright_core::MatteParams) -> serde_json::Value {
    serde_json::json!({
        "matte_enabled": matte.enabled,
        "matte_window_count": matte.window_count,
        "matte_combine_token": matte.combine_token,
        "matte_invert": matte.invert,
        "matte_mix_basis_points": matte.mix_bp,
        "matte_qualifier_enabled": matte.qualifier.enabled,
        "matte_domain_token": matte.domain_token,
        "matte_hue_center_centidegrees": matte.qualifier.hue_center_cd,
        "matte_hue_width_centidegrees": matte.qualifier.hue_width_cd,
        "matte_hue_softness_centidegrees": matte.qualifier.hue_softness_cd,
        "matte_saturation_low_basis_points": matte.qualifier.sat_low_bp,
        "matte_saturation_high_basis_points": matte.qualifier.sat_high_bp,
        "matte_saturation_softness_basis_points": matte.qualifier.sat_softness_bp,
        "matte_luma_low_basis_points": matte.qualifier.luma_low_bp,
        "matte_luma_high_basis_points": matte.qualifier.luma_high_bp,
        "matte_luma_softness_basis_points": matte.qualifier.luma_softness_bp,
        "windows": matte
            .active_windows()
            .enumerate()
            .map(|(index, window)| serde_json::json!({
                "index": index,
                "shape_token": window.shape_token,
                "center_x_basis_points": window.center_x_bp,
                "center_y_basis_points": window.center_y_bp,
                "half_width_basis_points": window.half_width_bp,
                "half_height_basis_points": window.half_height_bp,
                "rotation_centidegrees": window.rotation_cd,
                "feather_basis_points": window.feather_bp,
                "invert": window.invert,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Every value a mask or a key resolves at one frame, stored or not.
fn alpha_parameter_object(effect: &Effect) -> serde_json::Value {
    let parameters = kinewright_core::effect_descriptor(&effect.name)
        .map_or(&[][..], |descriptor| descriptor.parameters);
    parameters
        .iter()
        .map(|parameter| {
            let value = effect
                .static_integer_parameter(parameter.name)
                .unwrap_or(parameter.neutral);
            (parameter.name.to_owned(), serde_json::json!(value))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// One typed CC5 refusal in the CC1/CC2 `field`/`observed`/`allowed` shape.
pub(super) fn matte_error_result(
    code: &str,
    message: &str,
    details: &serde_json::Value,
) -> CallToolResult {
    error_structured(
        message.to_owned(),
        serde_json::json!({
            "code": code,
            "message": message,
            "details": details,
            "evidence_only": true,
            "applied": false,
        }),
    )
}

/// One tracked subject box, stated directly in layer uv (CC5 §5.2).
///
/// The reframe crop is a sub-rectangle of the *layer* texture, so the
/// containment constraint — and the provenance marker that records it — must be
/// stated in layer basis points. The box is built from the converted layer
/// centre and the **declared** layer subject size, never by converting the
/// composite template's own bounds: the template is sized once, at the seed
/// frame's scale, so converting it back through a *different* observation's
/// scale would inflate the box by `seed_scale / observation_scale`.
///
/// `subject_percent` is a full width/height in layer percent, so each half
/// extent is `percent · 50` basis points. Edges round **outward** — floor on
/// left/top, ceil on right/bottom — so the recorded box is never smaller than
/// the measured one and `eval.rs`'s zero-tolerance containment check stays
/// conservative. The result is clamped to `0..=10000` because the crop can only
/// sample layer uv `0..1`.
pub(super) fn layer_subject_bounds(
    at: TimeCode,
    layer_centre: [f64; 2],
    subject_percent: [i64; 2],
) -> TrackedSubjectBounds {
    let edge = |centre: f64, percent: i64, upper: bool| -> u16 {
        #[allow(clippy::cast_precision_loss)]
        let half = percent as f64 * 50.0;
        let snap = |value: f64| {
            let nearest = value.round();
            if (value - nearest).abs() < 1e-6 {
                nearest
            } else {
                value
            }
        };
        let value = snap(centre * 10_000.0);
        let value = if upper {
            (value + half).ceil()
        } else {
            (value - half).floor()
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let clamped = value.clamp(0.0, 10_000.0) as u16;
        clamped
    };
    TrackedSubjectBounds {
        at,
        left_basis_points: edge(layer_centre[0], subject_percent[0], false),
        right_basis_points: edge(layer_centre[0], subject_percent[0], true),
        top_basis_points: edge(layer_centre[1], subject_percent[1], false),
        bottom_basis_points: edge(layer_centre[1], subject_percent[1], true),
    }
}

/// The template's own bounds on the composited thumbnail, as **provenance**.
///
/// Nothing plans from these: the containment constraint is built by
/// [`layer_subject_bounds`] from the declared layer subject size. They are
/// published so a reader can see what the tracker actually matched.
///
/// The conversion is the same fraction-of-the-extent convention
/// [`tracker_pixel_to_composite_unit`] uses everywhere else in this path — the
/// matched pixel *covers* `[pixel, pixel + 1) / extent` — rounded outward, so
/// this tool never mixes the lattice (`extent − 1`) convention with the
/// fractional one.
pub(super) fn tracked_subject_bounds(
    observation: &TrackingObservation,
    width: u32,
    height: u32,
    box_percent: [i64; 2],
) -> TrackedSubjectBounds {
    let half_size = [
        tracking_half_extent(width, box_percent[0]),
        tracking_half_extent(height, box_percent[1]),
    ];
    let left = observation.center[0].saturating_sub(half_size[0]);
    let right = observation.center[0]
        .saturating_add(half_size[0])
        .min(width.saturating_sub(1));
    let top = observation.center[1].saturating_sub(half_size[1]);
    let bottom = observation.center[1]
        .saturating_add(half_size[1])
        .min(height.saturating_sub(1));
    TrackedSubjectBounds {
        at: observation.local_frame,
        left_basis_points: composite_edge_basis_points(left, width, false),
        right_basis_points: composite_edge_basis_points(right, width, true),
        top_basis_points: composite_edge_basis_points(top, height, false),
        bottom_basis_points: composite_edge_basis_points(bottom, height, true),
    }
}

/// One thumbnail pixel edge as a fraction of the extent, rounded outward.
///
/// `upper` names the pixel's far edge, `(pixel + 1) / extent`, so a one-pixel
/// box is one pixel wide rather than zero.
pub(super) fn composite_edge_basis_points(pixel: u32, extent: u32, upper: bool) -> u16 {
    let extent = u64::from(extent.max(1));
    let numerator = u64::from(pixel)
        .saturating_add(u64::from(upper))
        .saturating_mul(10_000);
    let value = if upper {
        numerator
            .saturating_add(extent.saturating_sub(1))
            .saturating_div(extent)
    } else {
        numerator.saturating_div(extent)
    };
    u16::try_from(value.min(10_000)).unwrap_or(10_000)
}

pub(super) fn tracking_sample_frames(range: std::ops::Range<TimeCode>, step: i64) -> Vec<TimeCode> {
    let Some(last) = range.end.0.checked_sub(1) else {
        return Vec::new();
    };
    if last < range.start.0 {
        return Vec::new();
    }
    if last == range.start.0 {
        return vec![range.start];
    }

    let span = i128::from(last) - i128::from(range.start.0);
    let requested_step = i128::from(step.max(1));
    let interval_count = usize::try_from((span + requested_step - 1) / requested_step)
        .unwrap_or(usize::MAX)
        .max(1);
    let interval_count_i128 = i128::try_from(interval_count).unwrap_or(i128::MAX);
    let mut frames = Vec::with_capacity(interval_count.saturating_add(1));
    for index in 0..=interval_count {
        let index_i128 = i128::try_from(index).unwrap_or(i128::MAX);
        let offset = span.saturating_mul(index_i128) / interval_count_i128;
        let frame = if index == interval_count {
            last
        } else {
            i64::try_from(i128::from(range.start.0).saturating_add(offset)).unwrap_or(last)
        };
        frames.push(TimeCode(frame));
    }
    frames
}

pub(super) fn tracking_half_size(
    image: &kinewright_core::RgbaImage,
    box_percent: [i64; 2],
) -> [u32; 2] {
    [
        tracking_half_extent(image.width, box_percent[0]),
        tracking_half_extent(image.height, box_percent[1]),
    ]
}

pub(super) fn tracking_half_extent(extent: u32, percent: i64) -> u32 {
    let percent = u32::try_from(percent).unwrap_or_default();
    extent
        .saturating_mul(percent)
        .div_ceil(200)
        .max(1)
        .min(extent.saturating_sub(1) / 2)
}

pub(super) fn percent_to_pixel(percent: u8, extent: u32) -> u32 {
    u32::from(percent)
        .saturating_mul(extent.saturating_sub(1))
        .saturating_add(50)
        / 100
}

/// The *lattice* pixel-to-percent conversion, `pixel / (extent − 1)`.
///
/// No production path uses it any more: `track_mask_region` published its
/// composite provenance through it, which contradicted the
/// `u = (pixel + 0.5) / extent` map the same response declares, so it now goes
/// through [`tracker_pixel_to_composite_unit`] like every other CC5 §5.2 path.
/// Kept as the reference the §9.2.11 divergence test measures the two
/// denominators against, alongside [`pixel_to_basis_points`].
#[cfg(test)]
pub(super) fn pixel_to_percent(pixel: u32, extent: u32) -> u8 {
    let denominator = extent.saturating_sub(1).max(1);
    let rounded = pixel.saturating_mul(100).saturating_add(denominator / 2) / denominator;
    u8::try_from(rounded.min(100)).unwrap_or(100)
}

/// The tracker's *lattice* pixel-to-basis-point conversion, `pixel / (extent −
/// 1)`.
///
/// No production path uses it any more: CC5 §5.2 requires every written control
/// to be a fraction of the extent, so `track_reframe_subject` now goes through
/// [`tracker_pixel_to_composite_unit`] like `track_matte_window` does. It is
/// kept as the reference the §9.2.11 divergence test measures the two
/// denominators against.
#[cfg(test)]
pub(super) fn pixel_to_basis_points(pixel: u32, extent: u32) -> u16 {
    let denominator = u64::from(extent.saturating_sub(1).max(1));
    let rounded = u64::from(pixel)
        .saturating_mul(10_000)
        .saturating_add(denominator / 2)
        / denominator;
    u16::try_from(rounded.min(10_000)).unwrap_or(10_000)
}

pub(super) fn tracked_subject_focus_constraint(
    subject: TrackedSubjectBounds,
    source_width: u32,
    source_height: u32,
    target_aspect_basis_points: i64,
) -> Result<SubjectFocusBasisPointConstraint, String> {
    if source_width == 0 || source_height == 0 {
        return Err(format!(
            "source resolution must be positive, found {source_width}x{source_height}"
        ));
    }
    if target_aspect_basis_points <= 0 {
        return Err(format!(
            "target_aspect_basis_points must be positive, found {target_aspect_basis_points}"
        ));
    }

    let source_width = i128::from(source_width);
    let source_height = i128::from(source_height);
    let target_aspect = i128::from(target_aspect_basis_points);
    let source_is_wider =
        source_width.saturating_mul(10_000) > source_height.saturating_mul(target_aspect);
    let source_is_taller =
        source_width.saturating_mul(10_000) < source_height.saturating_mul(target_aspect);
    let (visible_width, visible_height) = if source_is_wider {
        (
            i64::try_from(ceil_positive_ratio(
                target_aspect.saturating_mul(source_height),
                source_width,
            ))
            .unwrap_or(10_000)
            .clamp(1, 10_000),
            10_000,
        )
    } else if source_is_taller {
        (
            10_000,
            i64::try_from(ceil_positive_ratio(
                source_width.saturating_mul(100_000_000),
                source_height.saturating_mul(target_aspect),
            ))
            .unwrap_or(10_000)
            .clamp(1, 10_000),
        )
    } else {
        (10_000, 10_000)
    };
    let (minimum_x, maximum_x) = focus_interval_for_subject_axis(
        i64::from(subject.left_basis_points),
        i64::from(subject.right_basis_points),
        visible_width,
    )
    .ok_or_else(|| {
        format!(
            "tracked subject at frame {} is wider than the delivery crop",
            subject.at
        )
    })?;
    let (minimum_y, maximum_y) = focus_interval_for_subject_axis(
        i64::from(subject.top_basis_points),
        i64::from(subject.bottom_basis_points),
        visible_height,
    )
    .ok_or_else(|| {
        format!(
            "tracked subject at frame {} is taller than the delivery crop",
            subject.at
        )
    })?;

    Ok(SubjectFocusBasisPointConstraint {
        at: subject.at,
        min_x_basis_points: minimum_x,
        max_x_basis_points: maximum_x,
        min_y_basis_points: minimum_y,
        max_y_basis_points: maximum_y,
    })
}

pub(super) fn ceil_positive_ratio(numerator: i128, denominator: i128) -> i128 {
    numerator
        .saturating_add(denominator.saturating_sub(1))
        .checked_div(denominator.max(1))
        .unwrap_or_default()
}

/// Invert the compositor's clamped crop-axis transform.
///
/// At either frame edge, many focus values produce the same clamped crop. The
/// returned interval retains those plateaus instead of forcing the virtual
/// camera toward an arbitrary centre value.
pub(super) fn focus_interval_for_subject_axis(
    subject_minimum: i64,
    subject_maximum: i64,
    visible_basis_points: i64,
) -> Option<(i64, i64)> {
    let visible = visible_basis_points.clamp(1, 10_000);
    if subject_minimum < 0
        || subject_maximum > 10_000
        || subject_minimum > subject_maximum
        || subject_maximum.saturating_sub(subject_minimum) > visible
    {
        return None;
    }
    let maximum_crop_start = 10_000_i64.saturating_sub(visible);
    let minimum_crop_start = subject_maximum.saturating_sub(visible).max(0);
    let maximum_allowed_crop_start = subject_minimum.min(maximum_crop_start);
    if minimum_crop_start > maximum_allowed_crop_start {
        return None;
    }
    let half_visible = visible / 2;
    let minimum_focus = if minimum_crop_start == 0 {
        0
    } else {
        minimum_crop_start.saturating_add(half_visible)
    };
    let maximum_focus = if maximum_allowed_crop_start == maximum_crop_start {
        10_000
    } else {
        maximum_allowed_crop_start.saturating_add(half_visible)
    };
    Some((minimum_focus, maximum_focus))
}

pub(super) fn clamp_tracking_center(
    image: &kinewright_core::RgbaImage,
    center: [u32; 2],
    half_size: [u32; 2],
) -> [u32; 2] {
    let clamp = |value: u32, extent: u32, half: u32| {
        value.clamp(half, extent.saturating_sub(half).saturating_sub(1))
    };
    [
        clamp(center[0], image.width, half_size[0]),
        clamp(center[1], image.height, half_size[1]),
    ]
}

/// The tracking thumbnails' document: only `clip`, without `excluded`.
/// Every other clip is disabled, not removed, so the projection stays a
/// valid document (MO2 B1 fix G5: every render root validates).
pub(super) fn tracking_isolation(
    document: &Document,
    clip: ClipId,
    excluded: Option<EffectId>,
) -> Document {
    let mut isolated = document.clone();
    isolated.motion_tracks.clear();
    for candidate in isolated
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
    {
        if candidate.id == clip {
            candidate
                .effects
                .retain(|effect| Some(effect.id) != excluded);
        } else {
            candidate.enabled = false;
            candidate.enabled_curve = None;
        }
    }
    isolated
}

pub(super) fn track_region(
    previous: &kinewright_core::RgbaImage,
    current: &kinewright_core::RgbaImage,
    previous_center: [u32; 2],
    half_size: [u32; 2],
    search_radius_percent: u8,
) -> TrackingMatch {
    track_template(
        previous,
        current,
        previous_center,
        previous_center,
        half_size,
        Search::Adjacent(search_radius_percent),
    )
}

#[derive(Clone, Copy)]
pub(super) enum Search {
    Adjacent(u8),
    Graphic,
    Correction,
    /// Every position within this many pixels, the closest ones in full detail.
    Nearby(u32),
}

pub(super) fn track_template(
    previous: &kinewright_core::RgbaImage,
    current: &kinewright_core::RgbaImage,
    template_center: [u32; 2],
    previous_center: [u32; 2],
    half_size: [u32; 2],
    search: Search,
) -> TrackingMatch {
    let (search_radius_percent, refinement_samples) = match search {
        Search::Adjacent(percent) => (percent, 24),
        Search::Graphic => (10, 80),
        Search::Correction | Search::Nearby(_) => (1, 80),
    };
    let radius = [previous.width, previous.height].map(|size| {
        if let Search::Nearby(pixels) = search {
            return pixels;
        }
        size.saturating_mul(u32::from(search_radius_percent))
            .div_ceil(100)
            .max(1)
    });
    let extent = [current.width, current.height];
    let minimum = [0, 1].map(|axis| {
        previous_center[axis]
            .saturating_sub(radius[axis])
            .max(half_size[axis])
    });
    let maximum = [0, 1].map(|axis| {
        previous_center[axis].saturating_add(radius[axis]).min(
            extent[axis]
                .saturating_sub(half_size[axis])
                .saturating_sub(1),
        )
    });
    let mut refinement_radius = radius[0].max(radius[1]);
    let diameter = half_size[0]
        .saturating_mul(2)
        .saturating_add(1)
        .max(half_size[1].saturating_mul(2).saturating_add(1));
    let sample_step = diameter.div_ceil(24);
    let mut best = (
        u64::MAX,
        u32::MAX,
        previous_center[1],
        previous_center[0],
        1_u64,
    );
    if !matches!(search, Search::Correction) {
        let step = if matches!(search, Search::Nearby(_)) {
            refinement_radius = 2;
            1
        } else {
            refinement_radius = refinement_radius.div_ceil(8);
            refinement_radius
        };
        let columns = candidate_axis(minimum[0], maximum[0], step);
        for y in candidate_axis(minimum[1], maximum[1], step) {
            for &x in &columns {
                best = best.min(tracking_candidate(
                    previous,
                    current,
                    template_center,
                    previous_center,
                    [x, y],
                    half_size,
                    sample_step,
                ));
            }
        }
    }
    let coarse_center = [best.3, best.2];
    let sample_step = diameter.div_ceil(refinement_samples);
    best.0 = u64::MAX;
    let mut refine = |center: [u32; 2]| {
        let range = |axis: usize| {
            center[axis]
                .saturating_sub(refinement_radius)
                .max(minimum[axis])
                ..=center[axis]
                    .saturating_add(refinement_radius)
                    .min(maximum[axis])
        };
        for y in range(1) {
            for x in range(0) {
                best = best.min(tracking_candidate(
                    previous,
                    current,
                    template_center,
                    previous_center,
                    [x, y],
                    half_size,
                    sample_step,
                ));
            }
        }
    };
    refine(coarse_center);
    if matches!(search, Search::Graphic)
        && (0..2).any(|i| coarse_center[i].abs_diff(previous_center[i]) > refinement_radius)
    {
        refine(previous_center);
    }
    TrackingMatch {
        center: [best.3, best.2],
        confidence_basis_points: match_confidence(best.0, best.4),
    }
}

pub(super) fn match_confidence(sad: u64, samples: u64) -> u16 {
    let maximum_sad = samples.saturating_mul(3 * u64::from(u8::MAX)).max(1);
    let error_basis_points = sad.saturating_mul(10_000) / maximum_sad;
    u16::try_from(10_000_u64.saturating_sub(error_basis_points.min(10_000))).unwrap_or_default()
}

fn tracking_candidate(
    previous: &kinewright_core::RgbaImage,
    current: &kinewright_core::RgbaImage,
    template_center: [u32; 2],
    previous_center: [u32; 2],
    candidate_center: [u32; 2],
    half_size: [u32; 2],
    sample_step: u32,
) -> (u64, u32, u32, u32, u64) {
    let (score, samples) = region_sad(
        previous,
        current,
        template_center,
        candidate_center,
        half_size,
        sample_step,
    );
    let distance = candidate_center[0]
        .abs_diff(previous_center[0])
        .saturating_add(candidate_center[1].abs_diff(previous_center[1]));
    (
        score,
        distance,
        candidate_center[1],
        candidate_center[0],
        samples,
    )
}

pub(super) fn candidate_axis(minimum: u32, maximum: u32, step: u32) -> Vec<u32> {
    let mut values = (minimum..=maximum)
        .step_by(usize::try_from(step).unwrap_or(1).max(1))
        .collect::<Vec<_>>();
    if values.last() != Some(&maximum) {
        values.push(maximum);
    }
    values
}

pub(super) fn region_sad(
    previous: &kinewright_core::RgbaImage,
    current: &kinewright_core::RgbaImage,
    previous_center: [u32; 2],
    candidate_center: [u32; 2],
    half_size: [u32; 2],
    sample_step: u32,
) -> (u64, u64) {
    let step = sample_step.max(1);
    let span = half_size.map(|half| half.saturating_mul(2));
    let [columns, rows] = span.map(|last| u64::from(last / step) + 1);
    let row_start = |image: &RgbaImage, center: [u32; 2], offset_y: u32| {
        let x = center[0].saturating_sub(half_size[0]);
        let y = center[1]
            .saturating_sub(half_size[1])
            .saturating_add(offset_y);
        y.saturating_mul(image.width)
            .saturating_add(x)
            .saturating_mul(4)
    };
    let mut sad = 0_u64;
    for y in (0..=span[1]).step_by(step as usize) {
        let previous_row = row_start(previous, previous_center, y);
        let current_row = row_start(current, candidate_center, y);
        let mut row_sad = 0_u64;
        for x in (0..=span[0]).step_by(step as usize) {
            let offset = x.saturating_mul(4);
            let i = previous_row.saturating_add(offset) as usize;
            let j = current_row.saturating_add(offset) as usize;
            let source = &previous.pixels[i..i + 3];
            let candidate = &current.pixels[j..j + 3];
            for channel in 0..3 {
                row_sad += u64::from(source[channel].abs_diff(candidate[channel]));
            }
        }
        sad = sad.saturating_add(row_sad);
    }
    (sad, columns.saturating_mul(rows))
}

#[cfg(test)]
mod template_tests {
    use super::{RgbaImage, Search, TrackingMatch, region_sad, track_template};

    #[test]
    fn the_last_sample_breaks_a_tie_between_nearby_matches() {
        let previous = RgbaImage {
            width: 27,
            height: 5,
            pixels: vec![0; 27 * 5 * 4],
        };
        let mut current = previous.clone();
        for x in 0..27 {
            current.pixels[(2 * 27 + x) * 4 + 1] = 255;
        }
        let search = |image: &RgbaImage| {
            track_template(
                &previous,
                image,
                [13, 2],
                [13, 2],
                [12, 2],
                Search::Adjacent(10),
            )
        };
        assert_eq!(
            search(&current),
            TrackingMatch {
                center: [13, 2],
                confidence_basis_points: 8889
            }
        );

        current.pixels[(4 * 27 + 25) * 4] = 255;
        assert_eq!(
            search(&current),
            TrackingMatch {
                center: [12, 2],
                confidence_basis_points: 8889,
            }
        );
    }

    #[test]
    fn region_error_samples_only_the_grid_even_at_the_picture_edge() {
        let previous = RgbaImage {
            width: 5,
            height: 5,
            pixels: vec![0; 5 * 5 * 4],
        };
        let mut current = RgbaImage {
            width: 7,
            height: 5,
            pixels: [0, 0, 0, 255].repeat(7 * 5),
        };
        current.pixels[2 * 4] = 12;
        current.pixels[(3 * 7 + 5) * 4 + 2] = 87;
        current.pixels[(4 * 7 + 6) * 4] = 255;

        assert_eq!(
            region_sad(&previous, &current, [2, 2], [4, 2], [2, 2], 3),
            (99, 4)
        );
    }
}
