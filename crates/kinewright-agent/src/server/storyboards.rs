//! Timeline, cut-neighborhood, source, shot-board, and delivery-variant storyboard handlers.

use super::{
    Arc, BASE64, BTreeMap, BTreeSet, CallToolResult, Clip, ClipContent, ClipId, ContentBlock,
    CutNeighborhoodsArgs, DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS, DeliveryStoryboardArgs,
    DeliveryVariant, Document, KinewrightMcp, McpError, Operation, SceneStatus,
    ShotBoardCandidateSelection, SourceProgramEditArgs, SourceShotBoardArgs, SourceStoryboardArgs,
    StoryboardArgs, THUMBNAIL_MAX_WIDTH, ThreePointMode, TimeCode, TimelineRevision, Track,
    TrackId, TrackKind, document_for_delivery_variant, encode_png, error_structured, error_text,
    map_source_range_to_project, revision_conflict_text, success_structured, success_text,
    validated_timeline_range,
};
use base64::Engine as _;

/// Reuse the admitted media and LUT namespace. Only the temporary timeline
/// changes, so certified readers never have to open a locator.
pub(super) fn source_document(
    document: &Document,
    asset: &kinewright_core::MediaAsset,
    source_range: std::ops::Range<TimeCode>,
    duration: TimeCode,
) -> Arc<Document> {
    Arc::new(Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(1),
                asset: asset.id,
                source_range,
                content: ClipContent::Media,
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        }],
        media_pool: document.media_pool.clone(),
        lut_assets: document.lut_assets.clone(),
        fps: asset.fps,
        resolution: asset.resolution.unwrap_or((1_920, 1_080)),
        duration,
        ..Document::default()
    })
}

impl KinewrightMcp {
    pub(super) fn timeline_storyboard(
        &self,
        args: StoryboardArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        self.storyboard_for_document(revision, &document, args, "timeline storyboard", None)
    }

    /// Render exact frames on both sides of contiguous media cuts.
    ///
    /// Uniform storyboards are intentionally poor at finding one-frame flashes
    /// and near-match jump cuts. This inspector keeps the cut-local evidence
    /// compact and maps every cell back to its exact project frame.
    #[allow(clippy::too_many_lines)]
    pub(super) fn cut_neighborhoods(
        &self,
        args: &CutNeighborhoodsArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if let Some(error) = self.document_availability_error(&document, "cut proof") {
            return Ok(error);
        }
        let Some(track) = document
            .tracks
            .iter()
            .find(|track| track.id == args.track_id)
        else {
            return Ok(error_text(format!(
                "track {} does not exist",
                args.track_id
            )));
        };
        if track.kind != TrackKind::Video {
            return Ok(error_text(format!(
                "track {} is not a video track",
                args.track_id
            )));
        }

        let frames_before = args.frames_before.unwrap_or(1);
        let frames_after = args.frames_after.unwrap_or(3);
        if !(1..=6).contains(&frames_before) || !(1..=6).contains(&frames_after) {
            return Ok(error_text(
                "frames_before and frames_after must be in 1..=6",
            ));
        }
        let cut_count = args.cut_count.unwrap_or(12);
        if !(1..=12).contains(&cut_count) {
            return Ok(error_text("cut_count must be in 1..=12"));
        }
        let max_width = args.max_width.unwrap_or(160);
        if !(64..=THUMBNAIL_MAX_WIDTH).contains(&max_width) {
            return Ok(error_text(format!(
                "max_width must be in 64..={THUMBNAIL_MAX_WIDTH}"
            )));
        }
        let maximum_secondary_change_basis_points = args
            .maximum_secondary_change_basis_points
            .unwrap_or(DEFAULT_MAXIMUM_CUT_SECONDARY_CHANGE_BASIS_POINTS);
        if maximum_secondary_change_basis_points > 10_000 {
            return Ok(error_text(
                "maximum_secondary_change_basis_points must be in 0..=10000",
            ));
        }

        let mut clips = track
            .clips
            .iter()
            .filter(|clip| clip.content.is_media())
            .collect::<Vec<_>>();
        clips.sort_by_key(|clip| (clip.timeline_start, clip.id));
        let mut cuts = Vec::new();
        for pair in clips.windows(2) {
            let outgoing = pair[0];
            let incoming = pair[1];
            let Some(outgoing_end) = document
                .clip_duration(outgoing)
                .ok()
                .and_then(|duration| outgoing.timeline_start.checked_add(duration))
            else {
                return Ok(error_text(format!(
                    "could not map clip {} duration",
                    outgoing.id
                )));
            };
            if outgoing_end == incoming.timeline_start {
                cuts.push((outgoing, incoming));
            }
        }

        let cut_offset = args.cut_offset.unwrap_or_default();
        if cut_offset > cuts.len() {
            return Ok(error_text(format!(
                "cut_offset {cut_offset} exceeds {} contiguous media cuts",
                cuts.len()
            )));
        }
        let selected = cuts
            .iter()
            .enumerate()
            .skip(cut_offset)
            .take(usize::from(cut_count))
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Ok(success_structured(
                format!(
                    "track {} has no selected contiguous media cuts",
                    args.track_id
                ),
                serde_json::json!({
                    "timeline_revision": revision.0,
                    "track_id": args.track_id.0,
                    "total_cut_count": cuts.len(),
                    "cut_offset": cut_offset,
                    "returned_cut_count": 0,
                    "cuts": [],
                    "cells": [],
                }),
            ));
        }

        let returned_cut_count = selected.len();
        let mut images = Vec::with_capacity(
            selected.len() * (usize::from(frames_before) + usize::from(frames_after)),
        );
        let mut cells = Vec::with_capacity(images.capacity());
        let mut cut_manifest = Vec::with_capacity(selected.len());
        let mut issues = Vec::new();
        let mut complete = frames_after >= 2;
        for &(cut_index, &(outgoing, incoming)) in &selected {
            let cut_frame = incoming.timeline_start;
            let Ok(duration) = document.clip_duration(incoming) else {
                return Ok(error_text(format!(
                    "could not map clip {} duration",
                    incoming.id
                )));
            };
            let before = i64::from(frames_before)
                .min(cut_frame.0.saturating_sub(outgoing.timeline_start.0.max(0)));
            let after = i64::from(frames_after)
                .min(duration.0)
                .min(document.duration.0.saturating_sub(cut_frame.0));
            if before < 1 || after < 1 {
                return Ok(error_text(format!(
                    "cut at {cut_frame} falls outside the timeline"
                )));
            }
            complete &= before == i64::from(frames_before) && after == i64::from(frames_after);
            let first_cell = cells.len() + 1;
            let first_image = images.len();
            for offset in -before..after {
                let project_frame = TimeCode(cut_frame.0 + offset);
                match self.analysis.thumbnail_for_document(
                    Arc::clone(&document),
                    project_frame,
                    max_width,
                ) {
                    Ok(image) => images.push(image),
                    Err(error) => return Ok(error_text(error.to_string())),
                }
                cells.push(serde_json::json!({
                    "cell": cells.len() + 1,
                    "cut_index": cut_index,
                    "cut_frame": cut_frame.0,
                    "project_frame": project_frame.0,
                    "offset_from_cut": offset,
                    "side": if offset < 0 { "outgoing" } else { "incoming" },
                }));
            }
            let mut changes = Vec::new();
            for (offset, pair) in (-before..after).zip(images[first_image..].windows(2)) {
                let Some(change) = rgba_mean_absolute_difference_basis_points(&pair[0], &pair[1])
                else {
                    let from = cut_frame.0 + offset;
                    return Ok(error_text(format!(
                        "could not compare frames {from} and {}",
                        from + 1
                    )));
                };
                let secondary = offset >= 0 && change > maximum_secondary_change_basis_points;
                if secondary {
                    issues.push(serde_json::json!({
                        "cut_index": cut_index,
                        "cut_frame": cut_frame.0,
                        "kind": "suspected_internal_cut_after_in_point",
                        "from_offset": offset,
                        "to_offset": offset + 1,
                        "change_basis_points": change,
                        "maximum_basis_points": maximum_secondary_change_basis_points,
                    }));
                }
                changes.push(serde_json::json!({
                    "from_offset": offset,
                    "to_offset": offset + 1,
                    "change_basis_points": change,
                    "secondary_change": secondary,
                }));
            }
            cut_manifest.push(serde_json::json!({
                "cut_index": cut_index,
                "project_frame": cut_frame.0,
                "outgoing_clip_id": outgoing.id.0,
                "incoming_clip_id": incoming.id.0,
                "outgoing_frames": before,
                "incoming_frames": after,
                "first_cell": first_cell,
                "last_cell": cells.len(),
                "adjacent_changes": changes,
            }));
        }

        let sheet = compose_contact_sheet(&images)?;
        let png = encode_png(&sheet)?;
        let next_cut_offset = (cut_offset + returned_cut_count < cuts.len())
            .then_some(cut_offset + returned_cut_count);
        let manifest = serde_json::json!({
            "timeline_revision": revision.0,
            "track_id": args.track_id.0,
            "total_cut_count": cuts.len(),
            "cut_offset": cut_offset,
            "returned_cut_count": returned_cut_count,
            "next_cut_offset": next_cut_offset,
            "frames_before": frames_before,
            "frames_after": frames_after,
            "maximum_secondary_change_basis_points": maximum_secondary_change_basis_points,
            "complete": complete,
            "clean": complete && issues.is_empty(),
            "issue_count": issues.len(),
            "issues": issues,
            "cuts": cut_manifest,
            "cells": cells,
            "sheet": {"width": sheet.width, "height": sheet.height},
        });
        let status = match (issues.is_empty(), complete) {
            (false, _) => "CUT EDGE REVIEW FAILED",
            (true, true) => "CUT EDGE REVIEW PASSED",
            (true, false) => "CUT EDGE REVIEW INCOMPLETE",
        };
        let mut result = CallToolResult::success(vec![
            ContentBlock::text(format!("{status}: cut neighborhoods {manifest}")),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]);
        result.structured_content = Some(manifest);
        Ok(result)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn source_storyboard(
        &self,
        args: &SourceStoryboardArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(asset) = document.asset(args.asset_id).cloned() else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.asset_id
            )));
        };
        if !asset.kind.supports(TrackKind::Video) {
            return Ok(error_text(format!(
                "asset {} is not a video asset",
                asset.id
            )));
        }
        if let Some(error) = self.source_availability_error(&asset, "source storyboard") {
            return Ok(error);
        }

        let source_in = args
            .range
            .as_ref()
            .map_or(TimeCode::ZERO, |range| range.start);
        let source_out = args
            .range
            .as_ref()
            .map_or(asset.duration, |range| range.end);
        if source_in < TimeCode::ZERO || source_out > asset.duration || source_out <= source_in {
            return Ok(error_text(format!(
                "source storyboard range {source_in}..{source_out} is outside asset {} range 0..{}",
                asset.id, asset.duration
            )));
        }

        let frame_count = args.frame_count.unwrap_or(STORYBOARD_DEFAULT_FRAMES);
        if !(1..=STORYBOARD_MAX_FRAMES).contains(&frame_count) {
            return Ok(error_text(format!(
                "frame_count must be in 1..={STORYBOARD_MAX_FRAMES}"
            )));
        }
        let max_width = args.max_width.unwrap_or(STORYBOARD_DEFAULT_CELL_WIDTH);
        if !(64..=THUMBNAIL_MAX_WIDTH).contains(&max_width) {
            return Ok(error_text(format!(
                "max_width must be in 64..={THUMBNAIL_MAX_WIDTH}"
            )));
        }
        let source_range = source_in..source_out;
        let duration = match map_source_range_to_project(source_range.clone(), asset.fps, asset.fps)
        {
            Ok(duration) => duration,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let temporary = source_document(&document, &asset, source_range, duration);

        let frames = storyboard_sample_frames(&(TimeCode::ZERO..duration), frame_count);
        let mut images = Vec::with_capacity(frames.len());
        for frame in &frames {
            match self
                .analysis
                .thumbnail_for_document(Arc::clone(&temporary), *frame, max_width)
            {
                Ok(image) => images.push(image),
                Err(error) => return Ok(error_text(error.to_string())),
            }
        }
        let sheet = compose_contact_sheet(&images)?;
        let png = encode_png(&sheet)?;
        let source_range_value = serde_json::json!({
            "start": source_in.0,
            "end": source_out.0,
        });
        let cells = frames
            .iter()
            .enumerate()
            .map(|(index, frame)| {
                let source_frame = source_in
                    .checked_add(*frame)
                    .expect("validated source storyboard frame cannot overflow");
                serde_json::json!({
                    "cell": index + 1,
                    "asset_id": asset.id.0,
                    "source_frame": source_frame.0,
                    "source_range": source_range_value.clone(),
                })
            })
            .collect::<Vec<_>>();
        let manifest = serde_json::json!({
            "timeline_revision": revision.0,
            "asset_id": asset.id.0,
            "source_range": source_range_value,
            "cells": cells,
            "sheet": {"width": sheet.width, "height": sheet.height},
        });
        let mut result = CallToolResult::success(vec![
            ContentBlock::text(format!(
                "source storyboard asset={} range={}..{} cells={}\n{}",
                asset.id,
                source_in,
                source_out,
                frames.len(),
                manifest
            )),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]);
        result.structured_content = Some(manifest);
        Ok(result)
    }

    /// Prepare one explicit source/program patch against one observed
    /// timeline revision. Core owns the compound operation's exact
    /// three-point derivation, route validation, insert/overwrite semantics,
    /// and linked A/V construction; this boundary only adds typed agent
    /// routing, revision gating, and inspectable evidence around it.
    #[allow(clippy::too_many_lines)]
    pub(super) fn source_program_edit_plan(
        &self,
        args: &SourceProgramEditArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if args.expected_revision != revision {
            return Ok(revision_conflict_text(args.expected_revision, revision));
        }

        let Some(asset) = document.asset(args.asset).cloned() else {
            return Ok(error_structured(
                format!("asset {} does not exist", args.asset),
                serde_json::json!({
                    "code": "missing_asset",
                    "asset_id": args.asset.0,
                    "timeline_revision": revision.0,
                }),
            ));
        };
        if let Some(error) = self.source_availability_error(&asset, "source program edit") {
            return Ok(error);
        }
        if args.video_track.is_none() && args.audio_track.is_none() {
            return Ok(error_structured(
                "source program edit requires at least one explicit destination",
                serde_json::json!({
                    "code": "empty_source_patch",
                    "asset_id": asset.id.0,
                    "timeline_revision": revision.0,
                    "video_track": serde_json::Value::Null,
                    "audio_track": serde_json::Value::Null,
                }),
            ));
        }
        if let (Some(video_track), Some(audio_track)) = (args.video_track, args.audio_track)
            && video_track == audio_track
        {
            let track = video_track;
            return Ok(error_structured(
                format!("source program edit targets track {track} more than once"),
                serde_json::json!({
                    "code": "duplicate_source_patch_track",
                    "track_id": track.0,
                    "timeline_revision": revision.0,
                }),
            ));
        }

        for (component, requested, expected_kind) in [
            ("video", args.video_track, TrackKind::Video),
            ("audio", args.audio_track, TrackKind::Audio),
        ] {
            let Some(track_id) = requested else {
                continue;
            };
            if !asset.kind.supports(expected_kind) {
                return Ok(error_structured(
                    format!(
                        "asset {} has no {component} component for destination track {track_id}",
                        asset.id
                    ),
                    serde_json::json!({
                        "code": "invalid_source_patch_route_kind",
                        "component": component,
                        "asset_kind": asset.kind,
                        "expected_track_kind": expected_kind,
                        "track_id": track_id.0,
                        "timeline_revision": revision.0,
                    }),
                ));
            }
            let Some(track) = document.tracks.iter().find(|track| track.id == track_id) else {
                return Ok(error_structured(
                    format!("destination track {track_id} does not exist"),
                    serde_json::json!({
                        "code": "missing_source_patch_track",
                        "component": component,
                        "track_id": track_id.0,
                        "timeline_revision": revision.0,
                    }),
                ));
            };
            if track.kind != expected_kind {
                return Ok(error_structured(
                    format!(
                        "{component} source route requires a {expected_kind:?} track, got {:?} track {track_id}",
                        track.kind
                    ),
                    serde_json::json!({
                        "code": "invalid_source_patch_route_kind",
                        "component": component,
                        "expected_track_kind": expected_kind,
                        "actual_track_kind": track.kind,
                        "track_id": track_id.0,
                        "timeline_revision": revision.0,
                    }),
                ));
            }
        }

        let operation = Operation::PatchedThreePointEdit {
            asset: asset.id,
            source_in: args.source_in,
            source_out: args.source_out,
            timeline_in: args.timeline_in,
            timeline_out: args.timeline_out,
            mode: args.mode,
            video_track: args.video_track,
            audio_track: args.audio_track,
        };
        let mut range_document = document.as_ref().clone();
        for track in &mut range_document.tracks {
            track.clips.clear();
        }
        range_document.motion_tracks.clear();
        range_document.duration = TimeCode::ZERO;
        if let Err(error) = operation.apply(&mut range_document) {
            return Ok(error_structured(
                format!("source program edit is invalid: {error}"),
                serde_json::json!({
                    "code": "invalid_source_program_edit",
                    "asset_id": asset.id.0,
                    "timeline_revision": revision.0,
                    "mode": args.mode,
                    "video_track": args.video_track.map(|track| track.0),
                    "audio_track": args.audio_track.map(|track| track.0),
                    "error": error.to_string(),
                }),
            ));
        }
        let expected_clip = args
            .video_track
            .or(args.audio_track)
            .and_then(|track_id| {
                range_document
                    .tracks
                    .iter()
                    .find(|track| track.id == track_id)
                    .and_then(|track| track.clips.iter().find(|clip| clip.asset == asset.id))
            })
            .ok_or_else(|| {
                McpError::internal_error(
                    "patched source program range resolution produced no route clip",
                    None,
                )
            })?;
        let expected_source = expected_clip.source_range.clone();
        let expected_timeline_start = expected_clip.timeline_start;
        let mut projected = document.as_ref().clone();
        if let Err(error) = operation.apply(&mut projected) {
            return Ok(error_structured(
                format!("source program edit is invalid: {error}"),
                serde_json::json!({
                    "code": "invalid_source_program_edit",
                    "asset_id": asset.id.0,
                    "timeline_revision": revision.0,
                    "mode": args.mode,
                    "video_track": args.video_track.map(|track| track.0),
                    "audio_track": args.audio_track.map(|track| track.0),
                    "error": error.to_string(),
                }),
            ));
        }

        let mut routed_clips = BTreeMap::new();
        for (component, requested) in [("video", args.video_track), ("audio", args.audio_track)] {
            let Some(track_id) = requested else {
                continue;
            };
            let Some(clip) = projected
                .tracks
                .iter()
                .find(|track| track.id == track_id)
                .and_then(|track| {
                    track.clips.iter().find(|clip| {
                        clip.asset == asset.id
                            && clip.source_range == expected_source
                            && clip.timeline_start == expected_timeline_start
                    })
                })
            else {
                return Err(McpError::internal_error(
                    format!(
                        "patched source program operation did not produce its {component} route"
                    ),
                    None,
                ));
            };
            routed_clips.insert(component, clip.clone());
        }

        let first_clip = routed_clips
            .values()
            .next()
            .expect("at least one route was validated");
        let duration = projected
            .clip_duration(first_clip)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let timeline_out = first_clip
            .timeline_start
            .checked_add(duration)
            .ok_or_else(|| McpError::internal_error("timeline range overflowed", None))?;
        for clip in routed_clips.values() {
            if clip.source_range != first_clip.source_range
                || clip.timeline_start != first_clip.timeline_start
            {
                return Err(McpError::internal_error(
                    "patched source program routes are not aligned",
                    None,
                ));
            }
        }
        let linked = routed_clips.len() > 1
            && routed_clips
                .values()
                .map(|clip| clip.link)
                .collect::<BTreeSet<_>>()
                .len()
                == 1
            && routed_clips.values().all(|clip| clip.link.is_some());
        if routed_clips.len() > 1 && !linked {
            return Err(McpError::internal_error(
                "patched source program routes are not linked",
                None,
            ));
        }

        let plan = match self.prepare_operations(revision, &document, vec![operation]) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_structured(
                    format!("source program edit could not be prepared: {error}"),
                    serde_json::json!({
                        "code": "invalid_source_program_edit",
                        "asset_id": asset.id.0,
                        "timeline_revision": revision.0,
                        "error": error,
                    }),
                ));
            }
        };

        let routed = routed_clips
            .iter()
            .map(|(component, clip)| {
                (
                    (*component).to_owned(),
                    serde_json::json!({
                        "track_id": if *component == "video" { args.video_track } else { args.audio_track },
                        "clip_id": clip.id.0,
                        "link_id": clip.link.map(|link| link.0),
                    }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "asset_id": asset.id.0,
            "mode": args.mode,
            "source_range": {
                "start": first_clip.source_range.start.0,
                "end": first_clip.source_range.end.0,
            },
            "timeline_range": {
                "start": first_clip.timeline_start.0,
                "end": timeline_out.0,
            },
            "destinations": routed,
            "linked": linked,
            "prepared_edit_plan": {
                "plan_id": plan.id,
                "expected_revision": revision,
                "preview": plan.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared source program {} edit for asset {} as plan {}; inspect the preview, then commit it at timeline revision {revision}",
                match args.mode {
                    ThreePointMode::Insert => "insert",
                    ThreePointMode::Overwrite => "overwrite",
                },
                asset.id,
                plan.id,
            ),
            structured,
        ))
    }

    /// Return source-monitor candidates derived from cached scene boundaries.
    ///
    /// This deliberately builds an isolated, throwaway document for thumbnail
    /// rendering. It is an inspector: no Core command, prepared plan, or
    /// playback document is changed.
    #[allow(clippy::too_many_lines)]
    pub(super) fn source_shot_board(
        &self,
        args: &SourceShotBoardArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(asset) = document.asset(args.asset_id).cloned() else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.asset_id
            )));
        };
        if !asset.kind.supports(TrackKind::Video) {
            return Ok(error_text(format!(
                "asset {} is not a video asset",
                asset.id
            )));
        }
        if let Some(error) = self.source_availability_error(&asset, "source shot board") {
            return Ok(error);
        }

        let source_in = args
            .range
            .as_ref()
            .map_or(TimeCode::ZERO, |range| range.start);
        let source_out = args
            .range
            .as_ref()
            .map_or(asset.duration, |range| range.end);
        if source_in < TimeCode::ZERO || source_out > asset.duration || source_out <= source_in {
            return Ok(error_text(format!(
                "source shot board range {source_in}..{source_out} is outside asset {} range 0..{}",
                asset.id, asset.duration
            )));
        }
        let candidate_selection = args.candidate_selection.unwrap_or_default();
        if candidate_selection == ShotBoardCandidateSelection::Coverage
            && args.candidate_offset.is_some()
        {
            return Ok(error_text(
                "candidate_offset is only supported when candidate_selection is `page`; omit it when using `coverage`",
            ));
        }
        let candidate_count = args
            .candidate_count
            .unwrap_or(SHOT_BOARD_DEFAULT_CANDIDATES);
        if !(1..=SHOT_BOARD_MAX_CANDIDATES).contains(&candidate_count) {
            return Ok(error_text(format!(
                "candidate_count must be in 1..={SHOT_BOARD_MAX_CANDIDATES}"
            )));
        }
        let max_width = args.max_width.unwrap_or(STORYBOARD_DEFAULT_CELL_WIDTH);
        if !(64..=THUMBNAIL_MAX_WIDTH).contains(&max_width) {
            return Ok(error_text(format!(
                "max_width must be in 64..={THUMBNAIL_MAX_WIDTH}"
            )));
        }
        if let Some(minimum_duration_frames) = args.minimum_duration_frames
            && minimum_duration_frames.0 < 1
        {
            return Ok(error_text(
                "minimum_duration_frames must be at least 1 when provided",
            ));
        }
        let minimum_confidence_basis_points = args
            .minimum_confidence_basis_points
            .unwrap_or(DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS);
        if minimum_confidence_basis_points > 10_000 {
            return Ok(error_text(
                "minimum_confidence_basis_points must be in 0..=10000",
            ));
        }

        let mut status = self.analysis.scene_status(&asset);
        if status == SceneStatus::NotRequested {
            self.analysis.request_scene_detection(asset.clone());
            status = self.analysis.scene_status(&asset);
        }
        let scenes = match status {
            SceneStatus::Ready(scenes) => scenes,
            SceneStatus::NotRequested
            | SceneStatus::Queued
            | SceneStatus::Hashing
            | SceneStatus::Analyzing => {
                let status = match status {
                    SceneStatus::NotRequested => "requested",
                    SceneStatus::Queued => "queued",
                    SceneStatus::Hashing => "hashing",
                    SceneStatus::Analyzing => "analyzing",
                    _ => unreachable!(),
                };
                let manifest = serde_json::json!({
                    "timeline_revision": revision.0,
                    "asset_id": asset.id.0,
                    "source_range": {"start": source_in.0, "end": source_out.0},
                    "status": "pending",
                    "analysis_status": status,
                    "scene_confidence_threshold_basis_points": minimum_confidence_basis_points,
                    "minimum_duration_frames": args.minimum_duration_frames.map(|duration| duration.0),
                    "candidate_selection": candidate_selection.as_str(),
                    "candidate_offset": (candidate_selection == ShotBoardCandidateSelection::Page).then(|| args.candidate_offset.unwrap_or(0)),
                    "requested_candidate_count": candidate_count,
                    "message": "scene analysis is pending; call get_source_shot_board again when it is ready",
                });
                let mut result = success_text(manifest.to_string());
                result.structured_content = Some(manifest);
                return Ok(result);
            }
            SceneStatus::NoVideo => {
                return Ok(error_text(format!(
                    "asset {} has no decodable video stream",
                    asset.id
                )));
            }
            SceneStatus::Cancelled => {
                return Ok(error_text(format!(
                    "scene analysis for asset {} was cancelled; request it again",
                    asset.id
                )));
            }
            SceneStatus::Failed(message) => {
                return Ok(error_text(format!(
                    "scene analysis for asset {} failed: {message}",
                    asset.id
                )));
            }
        };

        let mut cuts = BTreeMap::<TimeCode, u16>::new();
        for change in &scenes.changes {
            if change.confidence_basis_points >= minimum_confidence_basis_points
                && change.source_frame > source_in
                && change.source_frame < source_out
            {
                cuts.entry(change.source_frame)
                    .and_modify(|confidence| {
                        *confidence = (*confidence).max(change.confidence_basis_points);
                    })
                    .or_insert(change.confidence_basis_points);
            }
        }
        let boundaries = std::iter::once(source_in)
            .chain(cuts.keys().copied())
            .chain(std::iter::once(source_out))
            .collect::<Vec<_>>();
        let candidates = boundaries
            .windows(2)
            .enumerate()
            .map(|(index, boundary)| {
                let start = boundary[0];
                let end = boundary[1];
                serde_json::json!({
                    "candidate_id": format!("asset-{}-scene-{}-{}", asset.id.0, start.0, end.0),
                    "candidate_index": index,
                    "asset_id": asset.id.0,
                    "source_range": {"start": start.0, "end": end.0},
                    "duration_frames": end.0 - start.0,
                    "boundary_provenance": {
                        "start": if let Some(confidence) = cuts.get(&start) {
                            serde_json::json!({"kind": "scene_cut", "source_frame": start.0, "confidence_basis_points": confidence})
                        } else {
                            serde_json::json!({"kind": "requested_range_start", "source_frame": start.0})
                        },
                        "end": if let Some(confidence) = cuts.get(&end) {
                            serde_json::json!({"kind": "scene_cut", "source_frame": end.0, "confidence_basis_points": confidence})
                        } else {
                            serde_json::json!({"kind": "requested_range_end", "source_frame": end.0})
                        },
                    },
                })
            })
            .collect::<Vec<_>>();
        let minimum_duration_frames = args.minimum_duration_frames.map(|duration| duration.0);
        let eligible_candidates = candidates
            .iter()
            .filter(|candidate| {
                minimum_duration_frames.is_none_or(|minimum| {
                    candidate["duration_frames"]
                        .as_i64()
                        .is_some_and(|duration| duration >= minimum)
                })
            })
            .collect::<Vec<_>>();
        let selected_positions = match candidate_selection {
            ShotBoardCandidateSelection::Page => {
                let offset = args.candidate_offset.unwrap_or(0);
                if offset >= eligible_candidates.len() {
                    return Ok(error_text(format!(
                        "candidate_offset {offset} is outside 0..{} for the {} eligible candidates in this source range",
                        eligible_candidates.len().saturating_sub(1),
                        eligible_candidates.len()
                    )));
                }
                (offset..(offset + usize::from(candidate_count)).min(eligible_candidates.len()))
                    .collect::<Vec<_>>()
            }
            ShotBoardCandidateSelection::Coverage => coverage_candidate_positions(
                eligible_candidates.len(),
                usize::from(candidate_count),
            ),
        };
        let selected = selected_positions
            .iter()
            .map(|&position| eligible_candidates[position].clone())
            .collect::<Vec<_>>();

        let source_range = source_in..source_out;
        let duration = match map_source_range_to_project(source_range.clone(), asset.fps, asset.fps)
        {
            Ok(duration) => duration,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let temporary = Arc::new(Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: asset.id,
                    source_range,
                    content: ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    picture_only: false,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                }],
            }],
            media_pool: vec![asset.clone()],
            fps: asset.fps,
            resolution: asset.resolution.unwrap_or((1_920, 1_080)),
            duration,
            ..Document::default()
        });
        let mut images = Vec::new();
        let mut cells = Vec::new();
        for candidate in &selected {
            let candidate_range = candidate["source_range"]
                .as_object()
                .expect("candidate source range");
            let candidate_start =
                TimeCode(candidate_range["start"].as_i64().expect("candidate start"));
            let candidate_end = TimeCode(candidate_range["end"].as_i64().expect("candidate end"));
            for (evidence_index, source_frame) in
                shot_board_evidence_frames(candidate_start..candidate_end)
                    .into_iter()
                    .enumerate()
            {
                let evidence = ["start", "middle", "end"][evidence_index];
                let local_frame = TimeCode(source_frame.0 - source_in.0);
                match self.analysis.thumbnail_for_document(
                    Arc::clone(&temporary),
                    local_frame,
                    max_width,
                ) {
                    Ok(image) => images.push(image),
                    Err(error) => return Ok(error_text(error.to_string())),
                }
                cells.push(serde_json::json!({
                    "cell": cells.len() + 1,
                    "candidate_id": candidate["candidate_id"].clone(),
                    "candidate_index": candidate["candidate_index"].clone(),
                    "evidence": evidence,
                    "asset_id": asset.id.0,
                    "source_frame": source_frame.0,
                    "source_range": candidate["source_range"].clone(),
                }));
            }
        }
        let sheet = compose_contact_sheet(&images)?;
        let png = encode_png(&sheet)?;
        let manifest = serde_json::json!({
            "timeline_revision": revision.0,
            "asset_id": asset.id.0,
            "source_range": {"start": source_in.0, "end": source_out.0},
            "status": "ready",
            "scene_confidence_threshold_basis_points": minimum_confidence_basis_points,
            "minimum_duration_frames": minimum_duration_frames,
            "candidate_selection": candidate_selection.as_str(),
            "candidate_offset": (candidate_selection == ShotBoardCandidateSelection::Page).then(|| args.candidate_offset.unwrap_or(0)),
            "candidate_count": selected.len(),
            "requested_candidate_count": candidate_count,
            "returned_candidates": selected.len(),
            "filtered_candidates": eligible_candidates.len(),
            "total_candidates": candidates.len(),
            "selected_eligible_candidate_positions": selected_positions,
            "selected_candidate_indexes": selected.iter().map(|candidate| candidate["candidate_index"].clone()).collect::<Vec<_>>(),
            "next_candidate_offset": (candidate_selection == ShotBoardCandidateSelection::Page).then(|| {
                let offset = args.candidate_offset.unwrap_or(0);
                (offset + selected.len() < eligible_candidates.len()).then_some(offset + selected.len())
            }).flatten(),
            "evidence_per_candidate": SHOT_BOARD_EVIDENCE_PER_CANDIDATE,
            "candidates": selected,
            "cells": cells,
            "sheet": {"width": sheet.width, "height": sheet.height},
        });
        let mut result = CallToolResult::success(vec![
            ContentBlock::text(format!(
                "source shot board asset={} ready: returned {} of {} eligible candidates (selection={}, {}), {} evidence cells, sheet={}x{}; candidate ranges are in structured content",
                asset.id,
                selected.len(),
                eligible_candidates.len(),
                candidate_selection.as_str(),
                if candidate_selection == ShotBoardCandidateSelection::Page {
                    format!("offset={}", args.candidate_offset.unwrap_or(0))
                } else {
                    "full-range coverage".to_owned()
                },
                cells.len(),
                sheet.width,
                sheet.height,
            )),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]);
        result.structured_content = Some(manifest);
        Ok(result)
    }

    pub(super) fn delivery_variant_storyboard(
        &self,
        args: DeliveryStoryboardArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let variant =
            match DeliveryVariant::new(args.aspect, args.focus_x_percent, args.focus_y_percent) {
                Ok(variant) => variant,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let document = match document_for_delivery_variant(&document, variant) {
            Ok(document) => Arc::new(document),
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let metadata = serde_json::json!({
            "aspect": variant.aspect,
            "aspect_label": variant.aspect.as_str(),
            "focus_x_percent": variant.focus_x_percent,
            "focus_y_percent": variant.focus_y_percent,
            "resolution": {"width": document.resolution.0, "height": document.resolution.1},
        });
        self.storyboard_for_document(
            revision,
            &document,
            args.storyboard,
            "delivery variant storyboard",
            Some(metadata),
        )
    }

    pub(super) fn storyboard_for_document(
        &self,
        revision: TimelineRevision,
        document: &Arc<Document>,
        args: StoryboardArgs,
        label: &str,
        variant: Option<serde_json::Value>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(error) = self.document_availability_error(document, label) {
            return Ok(error);
        }
        let range = validated_timeline_range(document, args.range, label)?;
        let frame_count = args.frame_count.unwrap_or(STORYBOARD_DEFAULT_FRAMES);
        if !(1..=STORYBOARD_MAX_FRAMES).contains(&frame_count) {
            return Ok(error_text(format!(
                "frame_count must be in 1..={STORYBOARD_MAX_FRAMES}"
            )));
        }
        let max_width = args.max_width.unwrap_or(STORYBOARD_DEFAULT_CELL_WIDTH);
        if !(64..=THUMBNAIL_MAX_WIDTH).contains(&max_width) {
            return Ok(error_text(format!(
                "max_width must be in 64..={THUMBNAIL_MAX_WIDTH}"
            )));
        }
        let frames = storyboard_sample_frames(&range, frame_count);
        let mut images = Vec::with_capacity(frames.len());
        for frame in &frames {
            match self
                .analysis
                .thumbnail_for_document(Arc::clone(document), *frame, max_width)
            {
                Ok(image) => images.push(image),
                Err(error) => return Ok(error_text(error.to_string())),
            }
        }
        let sheet = compose_contact_sheet(&images)?;
        let png = encode_png(&sheet)?;
        let cells = frames
            .iter()
            .enumerate()
            .map(|(index, frame)| {
                serde_json::json!({
                    "cell": index + 1,
                    "project_frame": frame.0,
                })
            })
            .collect::<Vec<_>>();
        let mut manifest = serde_json::json!({
            "timeline_revision": revision.0,
            "range": {"start": range.start.0, "end": range.end.0},
            "cells": cells,
            "sheet": {"width": sheet.width, "height": sheet.height},
        });
        if let Some(variant) = variant {
            manifest["delivery_variant"] = variant;
        }
        let mut result = CallToolResult::success(vec![
            ContentBlock::text(format!("{label} {manifest}")),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]);
        result.structured_content = Some(manifest);
        Ok(result)
    }
}

pub(super) const STORYBOARD_DEFAULT_FRAMES: u8 = 9;
pub(super) const STORYBOARD_MAX_FRAMES: u8 = 16;
pub(super) const STORYBOARD_DEFAULT_CELL_WIDTH: u32 = 320;
pub(super) const SHOT_BOARD_DEFAULT_CANDIDATES: u8 = 6;
pub(super) const SHOT_BOARD_MAX_CANDIDATES: u8 = 12;
pub(super) const SHOT_BOARD_EVIDENCE_PER_CANDIDATE: u8 = 3;
pub(super) const DEFAULT_MAXIMUM_CUT_SECONDARY_CHANGE_BASIS_POINTS: u16 = 1_200;
pub(super) const STORYBOARD_COLUMNS: u32 = 4;
pub(super) const STORYBOARD_GUTTER: u32 = 4;

pub(super) fn storyboard_sample_frames(
    range: &std::ops::Range<TimeCode>,
    frame_count: u8,
) -> Vec<TimeCode> {
    let count = usize::from(frame_count.max(1));
    let inclusive_span = range.end.0.saturating_sub(range.start.0).saturating_sub(1);
    if count == 1 {
        return vec![TimeCode(range.start.0.saturating_add(inclusive_span / 2))];
    }
    let divisor = i128::try_from(count.saturating_sub(1)).unwrap_or(i128::MAX);
    (0..count)
        .map(|index| {
            let numerator = i128::from(inclusive_span)
                .saturating_mul(i128::try_from(index).unwrap_or(i128::MAX));
            let offset = i64::try_from(numerator / divisor).unwrap_or(inclusive_span);
            TimeCode(range.start.0.saturating_add(offset))
        })
        .collect()
}

/// Three source-monitor views per candidate. The last sample is always the
/// last visible frame, which makes an embedded fade or abrupt pre-cut visible
/// whenever the candidate is long enough to contain one. This is evidence,
/// not a claim that the server detected a fade.
pub(super) fn shot_board_evidence_frames(range: std::ops::Range<TimeCode>) -> Vec<TimeCode> {
    storyboard_sample_frames(&range, SHOT_BOARD_EVIDENCE_PER_CANDIDATE)
}

/// Return stable positions from an eligible candidate list for a bounded,
/// whole-range inspection. The integer interpolation deliberately avoids
/// floating point rounding so every caller gets identical candidate ids.
pub(super) fn coverage_candidate_positions(
    eligible_count: usize,
    requested_count: usize,
) -> Vec<usize> {
    let count = eligible_count.min(requested_count);
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![0];
    }

    let last = eligible_count.saturating_sub(1);
    let divisor = count.saturating_sub(1);
    (0..count)
        .map(|index| index.saturating_mul(last) / divisor)
        .collect()
}

pub(super) fn rgba_mean_absolute_difference_basis_points(
    left: &kinewright_core::RgbaImage,
    right: &kinewright_core::RgbaImage,
) -> Option<u16> {
    if left.width != right.width
        || left.height != right.height
        || left.pixels.len() != right.pixels.len()
        || !left.pixels.len().is_multiple_of(4)
    {
        return None;
    }
    let mut difference = 0_u128;
    let mut channels = 0_u128;
    for (left_pixel, right_pixel) in left
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(right.pixels.as_chunks::<4>().0.iter())
    {
        for channel in 0..3 {
            difference = difference.saturating_add(u128::from(
                left_pixel[channel].abs_diff(right_pixel[channel]),
            ));
            channels = channels.saturating_add(1);
        }
    }
    if channels == 0 {
        return None;
    }
    let denominator = channels.saturating_mul(u128::from(u8::MAX));
    let rounded = difference
        .saturating_mul(10_000)
        .saturating_add(denominator / 2)
        / denominator;
    Some(u16::try_from(rounded).unwrap_or(10_000).min(10_000))
}

pub(super) fn compose_contact_sheet(
    images: &[kinewright_core::RgbaImage],
) -> Result<kinewright_core::RgbaImage, McpError> {
    let cell_width = images.iter().map(|image| image.width).max().unwrap_or(1);
    let cell_height = images.iter().map(|image| image.height).max().unwrap_or(1);
    let count = u32::try_from(images.len()).unwrap_or(u32::MAX).max(1);
    let columns = count.min(STORYBOARD_COLUMNS);
    let rows = count.div_ceil(columns);
    let width = cell_width
        .checked_mul(columns)
        .and_then(|value| {
            value.checked_add(STORYBOARD_GUTTER.saturating_mul(columns.saturating_sub(1)))
        })
        .ok_or_else(|| McpError::internal_error("storyboard width overflowed", None))?;
    let height = cell_height
        .checked_mul(rows)
        .and_then(|value| {
            value.checked_add(STORYBOARD_GUTTER.saturating_mul(rows.saturating_sub(1)))
        })
        .ok_or_else(|| McpError::internal_error("storyboard height overflowed", None))?;
    let byte_count = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| McpError::internal_error("storyboard allocation overflowed", None))?;
    let mut pixels = vec![16_u8; byte_count];
    for alpha in pixels.iter_mut().skip(3).step_by(4) {
        *alpha = u8::MAX;
    }
    for (index, image) in images.iter().enumerate() {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        let column = index % columns;
        let row = index / columns;
        let x = column.saturating_mul(cell_width.saturating_add(STORYBOARD_GUTTER));
        let y = row.saturating_mul(cell_height.saturating_add(STORYBOARD_GUTTER));
        for source_y in 0..image.height {
            let source_start = usize::try_from(source_y)
                .unwrap_or(usize::MAX)
                .saturating_mul(usize::try_from(image.width).unwrap_or(usize::MAX))
                .saturating_mul(4);
            let source_len = usize::try_from(image.width)
                .unwrap_or(usize::MAX)
                .saturating_mul(4);
            let destination_start = usize::try_from(y.saturating_add(source_y))
                .unwrap_or(usize::MAX)
                .saturating_mul(usize::try_from(width).unwrap_or(usize::MAX))
                .saturating_add(usize::try_from(x).unwrap_or(usize::MAX))
                .saturating_mul(4);
            let Some(source) = image
                .pixels
                .get(source_start..source_start.saturating_add(source_len))
            else {
                return Err(McpError::internal_error(
                    "storyboard source image is truncated",
                    None,
                ));
            };
            let Some(destination) =
                pixels.get_mut(destination_start..destination_start.saturating_add(source_len))
            else {
                return Err(McpError::internal_error(
                    "storyboard destination image overflowed",
                    None,
                ));
            };
            destination.copy_from_slice(source);
        }
    }
    Ok(kinewright_core::RgbaImage {
        width,
        height,
        pixels,
    })
}
