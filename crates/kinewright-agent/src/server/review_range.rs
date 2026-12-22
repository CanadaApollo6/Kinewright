//! A short source, program or prepared-plan audition on one immutable snapshot.
use super::{
    Arc, BASE64, CallToolResult, ContentBlock, Document, KinewrightMcp, McpError, TimeCode,
    encode_png, error_text, revision_conflict_text,
    schemas::ReviewRangeArgs,
    storyboards::{
        STORYBOARD_COLUMNS, compose_contact_sheet, source_document, storyboard_sample_frames,
    },
};
use base64::Engine as _;
use kinewright_core::{ReviewFormat, ReviewMedia, TrackKind, apply_batch};
use kinewright_media::{TimelineVisualLayer, visual_layers_at};
use rmcp::model::ResourceContents;
use serde_json::{Value, json};
use std::ops::Range;

/// Codex 0.179 uses structuredContent *instead of* the media blocks when
/// both are present. Keep the manifest available once, in the text channel.
pub(super) fn preserve_codex_media(reply: &mut CallToolResult) {
    if reply
        .content
        .iter()
        .any(|block| block.as_image().is_some() || block.as_audio().is_some())
        && let Some(manifest) = reply.structured_content.take()
    {
        let text = manifest.to_string();
        if !reply
            .content
            .iter()
            .filter_map(ContentBlock::as_text)
            .any(|block| block.text.contains(&text))
        {
            reply.content.push(ContentBlock::text(text));
        }
    }
}

impl KinewrightMcp {
    fn review_document(
        &self,
        current: Arc<Document>,
        args: &ReviewRangeArgs,
    ) -> Result<Arc<Document>, String> {
        match (args.asset_id, args.plan_id) {
            (Some(_), Some(_)) => Err("choose either asset_id or plan_id".into()),
            (None, None) => Ok(current),
            (Some(id), None) => {
                let asset = current
                    .asset(id)
                    .ok_or_else(|| format!("asset {id} does not exist"))?;
                if !asset.kind.supports(TrackKind::Video) {
                    return Err(format!("asset {id} has no picture"));
                }
                Ok(source_document(
                    &current,
                    asset,
                    TimeCode::ZERO..asset.duration,
                    asset.duration,
                ))
            }
            (None, Some(id)) => {
                let plan = self
                    .prepared_plans
                    .lock()
                    .map_err(|_| "prepared plan store stopped")?
                    .get(id)
                    .ok_or_else(|| format!("prepared edit plan {id} is missing or expired"))?;
                if plan.expected_revision != args.expected_revision {
                    return Err(format!(
                        "prepared edit plan {id} belongs to revision {}",
                        plan.expected_revision
                    ));
                }
                self.ensure_verified_source_assets(&current, &plan.referenced_source_assets)?;
                let mut candidate = current.as_ref().clone();
                apply_batch(&mut candidate, &plan.operations).map_err(|e| e.to_string())?;
                if candidate.media_pool != current.media_pool
                    || candidate.lut_assets != current.lut_assets
                {
                    return Err("audition requires unchanged media and LUT assets".into());
                }
                Ok(Arc::new(candidate))
            }
        }
    }

    pub(super) fn get_review_range(
        &self,
        args: &ReviewRangeArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, current) = self.snapshot()?;
        if revision != args.expected_revision {
            return Ok(revision_conflict_text(args.expected_revision, revision));
        }
        let document = match self.review_document(current, args) {
            Ok(doc) => doc,
            Err(error) => return Ok(error_text(error)),
        };
        let requested = args.range.start..args.range.end;
        if let Err(error) = ReviewMedia::validate_range(&document, &requested) {
            return Ok(error_text(error.to_string()));
        }
        let handles = i64::from(args.handle_frames.unwrap_or(0));
        let range = TimeCode((requested.start.0 - handles).max(0))
            ..TimeCode(
                requested
                    .end
                    .0
                    .saturating_add(handles)
                    .min(document.duration.0),
            );
        if let Err(error) = ReviewMedia::validate_range(&document, &range) {
            return Ok(error_text(error.to_string()));
        }
        if let Some(error) = self.document_availability_error(&document, "range review") {
            return Ok(error);
        }
        let result = self.render_review(&document, args, range);
        // A render can outlive a manual edit. Never hand the caller a stale
        // preview as evidence for the current cut.
        let (actual, _) = self.snapshot()?;
        if actual != revision {
            return Ok(revision_conflict_text(revision, actual));
        }
        Ok(result.unwrap_or_else(error_text))
    }

    fn render_review(
        &self,
        document: &Arc<Document>,
        args: &ReviewRangeArgs,
        range: Range<TimeCode>,
    ) -> Result<CallToolResult, String> {
        // A blob resource becomes base64 text in the Codex model input.
        let format = if self.codex_media {
            ReviewFormat::FramesAndAudio
        } else {
            args.format
        };
        let media = self
            .analysis
            .review_range(Arc::clone(document), range.clone(), format)
            .map_err(|e| e.to_string())?;
        let count = u8::try_from((range.end.0 - range.start.0).min(12)).unwrap_or(12);
        let mut frames = storyboard_sample_frames(&range, count);
        // Include the exact in point when handles extend the sampled window.
        if let Err(next) = frames.binary_search(&args.range.start) {
            let slot = next.min(frames.len() - 2);
            frames[slot] = args.range.start;
        }
        let source = args.asset_id.is_some();
        let target = if source {
            "source"
        } else if args.plan_id.is_some() {
            "prepared_plan"
        } else {
            "program"
        };
        let manifest = json!({
            "timeline_revision": args.expected_revision,
            "target": target,
            "asset_id": args.asset_id,
            "plan_id": args.plan_id,
            "requested_format": args.format,
            "format": format,
            "model_receipt": "unconfirmed",
            "requested": {"start": args.range.start, "end": args.range.end},
            "covered": range,
            "fps": {
                "numerator": document.fps.numerator(),
                "denominator": document.fps.denominator()
            },
            "resolution": media.resolution,
            "audio": {
                "mix": if source {"source"} else {"program"},
                "rate": 48000, "channels": 2, "sample_frames": media.sample_frames,
                "frame_peak_dbfs": media.frame_peak_dbfs
            },
            "landmarks": landmarks(document, &frames, source)?,
            "cached_words": self.review_words(document, range.clone(), source),
            "sheet_columns": (format == ReviewFormat::FramesAndAudio)
                .then_some(STORYBOARD_COLUMNS.min(u32::from(count))),
        });
        let description = match format {
            ReviewFormat::Mp4 => {
                "Embedded MP4. If motion or sound is missing, request frames_and_audio."
            }
            ReviewFormat::FramesAndAudio => {
                "Sampled stills in landmark order and separate stereo WAV. frame_peak_dbfs starts at covered.start, one stereo sample peak per frame, floor -120. Motion between stills is unchecked."
            }
        };
        let mut content = vec![ContentBlock::text(format!(
            "{description} Report only media you can perceive. {manifest}"
        ))];
        match format {
            ReviewFormat::Mp4 => {
                let uri = format!(
                    "kinewright://review/{}.mp4",
                    kinewright_media::sha256_bytes(&media.bytes)
                );
                content.push(ContentBlock::resource(
                    ResourceContents::blob(BASE64.encode(media.bytes), uri)
                        .with_mime_type("video/mp4"),
                ));
            }
            ReviewFormat::FramesAndAudio => {
                let (w, h) = document.resolution;
                let width = u32::try_from(u64::from(w) * 224 / u64::from(h.max(w).max(1)))
                    .unwrap_or(224)
                    .max(1);
                let images = frames
                    .iter()
                    .map(|at| {
                        self.analysis
                            .thumbnail_for_document(Arc::clone(document), *at, width)
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                let sheet = compose_contact_sheet(&images).map_err(|e| e.to_string())?;
                let png = encode_png(&sheet).map_err(|e| e.to_string())?;
                content.push(ContentBlock::image(BASE64.encode(png), "image/png"));
                content.push(ContentBlock::audio(BASE64.encode(media.bytes), "audio/wav"));
            }
        }
        let mut result = CallToolResult::success(content);
        result.structured_content = Some(manifest);
        Ok(result)
    }

    // The existing transcript view does not traverse shots. Keep the scope
    // explicit, and never start a recognition job just to play a short cut.
    fn review_words(&self, document: &Document, range: Range<TimeCode>, source: bool) -> Value {
        let Ok(words) = self.analysis.timeline_transcript(document, Some(range)) else {
            return Value::Null;
        };
        let entries = words
            .iter()
            .take(64)
            .map(|word| {
                json!({
                    "text": word.text.chars().take(128).collect::<String>(),
                    "asset_id": word.asset,
                    "clip_id": (!source).then_some(word.clip),
                    "start": word.project_start,
                    "end": word.project_end,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "scope": if source {"asset"} else {"open_timeline_only"},
            "truncated": words.len() > entries.len(),
            "words": entries
        })
    }
}

// Follow the renderer's own mapping at each sample, including nested shots,
// enabled curves, differing frame rates, freezes and retiming.
fn landmarks(document: &Document, frames: &[TimeCode], source: bool) -> Result<Vec<Value>, String> {
    frames
        .iter()
        .map(|at| {
            if source {
                return Ok(json!({"source_frame":at}));
            }
            let layers = visual_layers_at(document, *at).map_err(|e| e.to_string())?;
            let mut remaining = 64;
            let layers = layer_map(&layers, &mut remaining)?;
            Ok(json!({"program_frame":at,"layers":layers}))
        })
        .collect()
}

fn layer_map(layers: &[TimelineVisualLayer], remaining: &mut usize) -> Result<Vec<Value>, String> {
    *remaining = remaining
        .checked_sub(layers.len())
        .ok_or("review landmark exceeds 64 visual layers")?;
    layers
        .iter()
        .map(|layer| {
            Ok(match layer {
                TimelineVisualLayer::Video(video) => json!({
                    "clip_id": layer.clip(),
                    "asset_id": video.source.asset,
                    "source_frame": video.source.source_at,
                }),
                TimelineVisualLayer::Composite(shot) => json!({
                    "clip_id": shot.clip,
                    "shot_id": shot.composite,
                    "shot_frame": shot.at,
                    "layers": layer_map(&shot.layers, remaining)?,
                }),
                _ => json!({"clip_id": layer.clip()}),
            })
        })
        .collect()
}
