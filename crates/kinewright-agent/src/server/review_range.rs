//! A short source, program or prepared-plan audition on one immutable snapshot.
mod joins;
mod motion;
mod sound;

use super::{
    Arc, BASE64, CallToolResult, ContentBlock, Document, KinewrightMcp, McpError, TimeCode,
    encode_png, error_text, revision_conflict_text,
    schemas::{ReviewOutput, ReviewRangeArgs},
    storyboards::{
        STORYBOARD_COLUMNS, compose_contact_sheet, source_document, storyboard_sample_frames,
    },
};
use base64::Engine as _;
use kinewright_core::{ReviewFormat, ReviewMedia, TrackKind, apply_batch};
use kinewright_media::{REVIEW_AUDIO_RATE, TimelineVisualLayer, visual_layers_at};
use rmcp::model::ResourceContents;
use serde_json::{Value, json};
use std::ops::Range;

pub(super) const GUIDE: &str = "For cut continuity, find the placements and revision in get_timeline_state. Request motion across both sides. For a prepared change use compare_motion with plan_id. Read the last text block for picture_joins in each program or plan take (takes.A and takes.B for comparison).
Match track_id, clip_id and asset_id on both sides in each take. examined covers top-level picture changes, end excluded. If truncated, review from a few frames before examined.end to cover the next change. outgoing_reviewed=false gives placement only. If the join is missing or lacks either picture, recenter or widen the review. A moved cut can leave the window. A limitation means inspect the layers and pictures yourself.
Positive step_back_frames goes back in project frames by the recording clock or saved camera sync. Negative skips ahead. Check sync and rate_conversion. compare gives two reviewed intervals to inspect, ends excluded. For one recording, shared_source_frames lists mapped frames in both reviewed runs. Holds and skips can come from rate conversion. blend_next gives thousandths of the next frame. Check the action in the pictures and any replay decision before suggesting a slip. If unclear ask for Program playback.
Trace commentary through audio.inputs by track_id, clip_path and asset_id at 48000 Hz. For unbroken commentary from one recording check that both project_samples and source_samples run continuously. A source jump can skip a whole word without a partial flag. Check cached_words for partial words and truncation. Routing precedes gain and effects. Listen to the mixed WAV at the landmark's wav_sample if available. Say what you saw and heard and what remains unchecked. Verify both ends of any slip and recheck at the new revision.";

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
        let program = (args.format == ReviewOutput::CompareMotion).then_some(&current);
        if program.is_some() && args.plan_id.is_none() {
            return Ok(error_text("compare_motion requires a prepared plan_id"));
        }
        let document = match self.review_document(Arc::clone(&current), args) {
            Ok(doc) => doc,
            Err(error) => return Ok(error_text(error)),
        };
        let window =
            match ReviewWindow::new(args, &document, program.map(Arc::as_ref), self.codex_media) {
                Ok(window) => window,
                Err(error) => return Ok(error_text(error)),
            };
        for cut in program.into_iter().chain([&document]) {
            if let Some(error) = self.document_availability_error(cut, "range review") {
                return Ok(error);
            }
        }
        let result = self.render_review(&document, program, args, &window);
        let (actual, _) = self.snapshot()?;
        if actual != revision {
            return Ok(revision_conflict_text(revision, actual));
        }
        Ok(result.unwrap_or_else(error_text))
    }

    fn render_review(
        &self,
        document: &Arc<Document>,
        program: Option<&Arc<Document>>,
        args: &ReviewRangeArgs,
        window: &ReviewWindow,
    ) -> Result<CallToolResult, String> {
        let mut blocks = Vec::new();
        let mut manifest = if let Some(current) = program {
            let a = self.render_take(current, window, Target::Program, &mut blocks)?;
            let b = self.render_take(document, window, Target::PreparedPlan, &mut blocks)?;
            json!({"target":"comparison","takes":{"A":a,"B":b}})
        } else {
            let target = if args.asset_id.is_some() {
                Target::Source
            } else if args.plan_id.is_some() {
                Target::PreparedPlan
            } else {
                Target::Program
            };
            self.render_take(document, window, target, &mut blocks)?
        };
        manifest["timeline_revision"] = json!(args.expected_revision);
        manifest["asset_id"] = json!(args.asset_id);
        manifest["plan_id"] = json!(args.plan_id);
        manifest["requested_format"] = json!(args.format);
        manifest["format"] = json!(window.format);
        manifest["model_receipt"] = json!("unconfirmed");
        manifest["requested"] = json!(args.range.start..args.range.end);
        manifest["covered"] = json!(window.range);
        manifest["fps"] = json!(document.fps);

        let description = match window.format {
            ReviewOutput::Mp4 => "Embedded MP4. If motion or sound is missing, request motion.",
            ReviewOutput::FramesAndAudio => {
                "Sampled stills in landmark order and separate stereo WAV. frame_peak_dbfs starts at covered.start, one stereo sample peak per frame, floor -120. Motion between stills is unchecked."
            }
            ReviewOutput::Motion => {
                "Every frame in order, then a stereo WAV. Labels give absolute frame and sample offset in the WAV."
            }
            ReviewOutput::CompareMotion => {
                "A is the program. B is the prepared edit. Each has every frame in order followed by its own stereo WAV. Labels give absolute frame and sample offset in that WAV."
            }
        };
        let motion = window.format.motion_limit().is_some();
        let details = if motion {
            blocks.push(ContentBlock::text(manifest.to_string()));
            format!(
                "Revision {}, frames {}..{} at {}/{} fps. Details follow the media.",
                args.expected_revision,
                window.range.start.0,
                window.range.end.0,
                document.fps.numerator(),
                document.fps.denominator()
            )
        } else {
            manifest.to_string()
        };
        let intro = format!("{description} Report only media you can perceive. {details}");
        blocks.insert(0, ContentBlock::text(intro));
        let mut result = CallToolResult::success(blocks);
        // Claude Code 2.1.355 drops the labels between pictures when structuredContent is present.
        if !motion {
            result.structured_content = Some(manifest);
        } else if crate::runtime::serialized_size(&result)
            .is_none_or(|bytes| bytes > MAX_MOTION_BYTES)
        {
            return Err("motion review exceeds the media limit, request a shorter range".into());
        }
        Ok(result)
    }

    fn render_take(
        &self,
        document: &Arc<Document>,
        window: &ReviewWindow,
        target: Target,
        blocks: &mut Vec<ContentBlock>,
    ) -> Result<Value, String> {
        let source = target == Target::Source;
        let sound = sound::review_sound(
            self.analysis.as_ref(),
            document,
            window.range.clone(),
            source,
        )?;
        let (mut marks, picture_joins) = landmarks(
            document,
            &window.frames,
            source,
            window.format.motion_limit().is_some(),
        )?;
        let media = self
            .analysis
            .review_range(
                Arc::clone(document),
                window.range.clone(),
                window.format.media_format(),
            )
            .map_err(|e| e.to_string())?;
        let mut resolution = media.resolution;
        match window.format {
            ReviewOutput::Mp4 => {
                let uri = format!(
                    "kinewright://review/{}.mp4",
                    kinewright_media::sha256_bytes(&media.bytes)
                );
                blocks.push(ContentBlock::resource(
                    ResourceContents::blob(BASE64.encode(media.bytes), uri)
                        .with_mime_type("video/mp4"),
                ));
            }
            ReviewOutput::FramesAndAudio => {
                let width = motion::proxy_width(document.resolution, 224);
                let images = window
                    .frames
                    .iter()
                    .map(|at| {
                        self.analysis
                            .thumbnail_for_document(Arc::clone(document), *at, width)
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                let sheet = compose_contact_sheet(&images).map_err(|e| e.to_string())?;
                let png = encode_png(&sheet).map_err(|e| e.to_string())?;
                blocks.push(ContentBlock::image(BASE64.encode(png), "image/png"));
                blocks.push(ContentBlock::audio(BASE64.encode(media.bytes), "audio/wav"));
            }
            ReviewOutput::Motion | ReviewOutput::CompareMotion => {
                let label = match (window.format, target) {
                    (ReviewOutput::CompareMotion, Target::Program) => "A ",
                    (ReviewOutput::CompareMotion, _) => "B ",
                    _ => "",
                };
                resolution = Some(motion::pictures(
                    self.analysis.as_ref(),
                    document,
                    window,
                    label,
                    &mut marks,
                    blocks,
                )?);
                blocks.push(ContentBlock::audio(BASE64.encode(media.bytes), "audio/wav"));
            }
        }
        let mut manifest = json!({
            "target": target,
            "resolution": resolution,
            "audio": {
                "mix": if source {"source"} else {"program"},
                "rate": REVIEW_AUDIO_RATE, "channels": 2, "sample_frames": media.sample_frames,
                "frame_peak_dbfs": media.frame_peak_dbfs,
                "inputs": sound.inputs
            },
            "landmarks": marks,
            "cached_words": sound.cached_words,
            "sheet_columns": (window.format == ReviewOutput::FramesAndAudio)
                .then_some(STORYBOARD_COLUMNS.min(u32::try_from(window.frames.len()).unwrap_or(12))),
        });
        if let Some(joins) = picture_joins {
            manifest["picture_joins"] = joins;
        }
        Ok(manifest)
    }
}

const MAX_MOTION_BYTES: u64 = 3_584 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Target {
    Source,
    Program,
    PreparedPlan,
}

struct ReviewWindow {
    format: ReviewOutput,
    range: Range<TimeCode>,
    frames: Vec<TimeCode>,
}

impl ReviewWindow {
    fn new(
        args: &ReviewRangeArgs,
        document: &Document,
        program: Option<&Document>,
        codex: bool,
    ) -> Result<Self, String> {
        let requested = args.range.start..args.range.end;
        ReviewMedia::validate_range(document, &requested).map_err(|e| e.to_string())?;
        let mut duration = document.duration;
        if let Some(cut) = program {
            if cut.fps != document.fps {
                return Err("compare_motion requires matching frame rates".into());
            }
            ReviewMedia::validate_range(cut, &requested).map_err(|e| e.to_string())?;
            duration = duration.min(cut.duration);
        }
        let handles = i64::from(args.handle_frames.unwrap_or(0));
        let range = TimeCode((requested.start.0 - handles).max(0))
            ..TimeCode(requested.end.0.saturating_add(handles).min(duration.0));
        ReviewMedia::validate_range(document, &range).map_err(|e| e.to_string())?;
        let format = match args.format {
            ReviewOutput::Mp4 if codex => ReviewOutput::FramesAndAudio,
            format => format,
        };
        let len = range.end.0 - range.start.0;
        let frames = if let Some(limit) = format.motion_limit() {
            if len > limit {
                return Err(format!(
                    "motion review allows {limit} frames per cut including handles, request a shorter range"
                ));
            }
            (range.start.0..range.end.0).map(TimeCode).collect()
        } else {
            let count = u8::try_from(len.min(12)).unwrap_or(12);
            let mut frames = storyboard_sample_frames(&range, count);
            if let Err(next) = frames.binary_search(&args.range.start) {
                let slot = next.min(frames.len() - 2);
                frames[slot] = args.range.start;
            }
            frames
        };
        Ok(Self {
            format,
            range,
            frames,
        })
    }
}

impl ReviewOutput {
    fn motion_limit(self) -> Option<i64> {
        match self {
            Self::Motion => Some(48),
            Self::CompareMotion => Some(24),
            Self::Mp4 | Self::FramesAndAudio => None,
        }
    }

    fn media_format(self) -> ReviewFormat {
        match self {
            Self::Mp4 => ReviewFormat::Mp4,
            _ => ReviewFormat::FramesAndAudio,
        }
    }
}

// Follow the renderer's own mapping at each sample, including nested shots,
// enabled curves, differing frame rates, freezes and retiming.
fn landmarks(
    document: &Document,
    frames: &[TimeCode],
    source: bool,
    motion: bool,
) -> Result<(Vec<Value>, Option<Value>), String> {
    let mut pictures = Vec::new();
    let marks = frames
        .iter()
        .map(|at| {
            if source {
                return Ok(json!({"source_frame":at}));
            }
            let layers = visual_layers_at(document, *at).map_err(|e| e.to_string())?;
            let mut remaining = 64;
            let mapped = layer_map(&layers, &mut remaining, motion)?;
            if motion {
                pictures.push(joins::Frame::new(*at, &layers));
            }
            Ok(json!({"program_frame":at,"layers":mapped}))
        })
        .collect::<Result<_, String>>()?;
    let joins = (!pictures.is_empty()).then(|| joins::report(document, &pictures));
    Ok((marks, joins))
}

fn layer_map(
    layers: &[TimelineVisualLayer],
    remaining: &mut usize,
    motion: bool,
) -> Result<Vec<Value>, String> {
    *remaining = remaining
        .checked_sub(layers.len())
        .ok_or("review landmark exceeds 64 visual layers")?;
    layers
        .iter()
        .map(|layer| {
            Ok(match layer {
                TimelineVisualLayer::Video(video) => joins::video(video.source, motion),
                TimelineVisualLayer::Model(model) => {
                    let mut entry = json!({
                        "clip_id": model.clip,
                        "model_asset_id": model.model_asset,
                        "model_frame": model.at,
                    });
                    if let Some(screen) = &model.screen {
                        entry["screen"] = json!({
                            "part": screen.part,
                            "shot_id": screen.shot,
                            "shot_frame": screen.at,
                            "layers": layer_map(&screen.layers, remaining, motion)?,
                        });
                    }
                    if let Some(camera) = &model.camera {
                        entry["camera"] = json!(camera);
                    }
                    entry
                }
                TimelineVisualLayer::Composite(shot) => json!({
                    "clip_id": shot.clip,
                    "shot_id": shot.composite,
                    "shot_frame": shot.at,
                    "layers": layer_map(&shot.layers, remaining, motion)?,
                }),
                TimelineVisualLayer::Matted(matted) => {
                    let mut one = |layer: &TimelineVisualLayer| {
                        layer_map(std::slice::from_ref(layer), remaining, motion)
                            .map(|mut found| found.remove(0))
                    };
                    let mut entry = one(&matted.layer)?;
                    entry["track_matte"] = json!({
                        "track_id": matted.matte.track,
                        "channel": matted.matte.channel,
                        "invert": matted.matte.invert,
                        "shows": matted.matte.source.as_deref().map(one).transpose()?,
                    });
                    entry
                }
                _ => json!({"clip_id": layer.clip()}),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landmark_names_what_a_model_screen_shows() {
        let (document, model, inner) = crate::shots::tests::screen_document();
        let (found, _) = landmarks(&document, &[TimeCode(4)], false, false).unwrap();
        let layer = &found[0]["layers"][0];
        assert_eq!(layer["clip_id"], model.0);
        assert_eq!(
            layer["screen"],
            json!({
                "part": crate::shots::tests::surface(),
                "shot_id": 1,
                "shot_frame": 4,
                "layers": [{"clip_id": inner.0}],
            })
        );
        assert!(layer.get("camera").is_none());
    }

    #[test]
    fn a_landmark_and_the_color_context_name_the_model_camera() {
        let (mut document, clip, _) = crate::shots::tests::screen_document();
        for camera in crate::shots::tests::cameras() {
            let set = kinewright_core::Operation::SetModelCamera {
                clip,
                camera: Some(camera.clone()),
            };
            kinewright_core::apply_batch(&mut document, &[set]).unwrap();
            let (found, _) = landmarks(&document, &[TimeCode(4)], false, false).unwrap();
            assert_eq!(found[0]["layers"][0]["camera"], json!(camera));
            assert_eq!(found[0]["layers"][0]["screen"]["shot_id"], 1);
            let status = crate::color_status::color_context_value(
                kinewright_core::TimelineRevision(1),
                &document,
            );
            assert_eq!(status["clips"][0]["model_camera"], json!(camera));
        }
    }
}
