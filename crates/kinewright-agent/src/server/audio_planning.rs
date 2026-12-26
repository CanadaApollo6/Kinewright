//! Audio normalization, ducking, clip fades, room-tone capture/fill, dialogue repair, and audio QC.

use kinewright_core::{
    AudioBus, AudioLoudness, MixWindowLevelReport, TRACK_MIX_GAIN_MAX, TRACK_MIX_GAIN_MIN,
    TimelineTranscriptWord,
};
use std::fmt::Write as _;

use super::{
    Analysis, AssetId, AudioBusId, AudioDuckingPlanArgs, AudioNormalizationPlanArgs, AudioQcArgs,
    AudioQcRefusal, AudioRepairArgs, AudioRepairRefusal, AutomationCurve, BTreeMap, BTreeSet,
    CallToolResult, CaptureRoomToneArgs, Clip, ClipContent, ClipFadesPlanArgs, ClipId,
    DialogueRepairPlanArgs, Document, Effect, EffectId, ExportCancellation, Keyframe,
    KeyframeInterpolation, KinewrightMcp, LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS, McpError,
    MediaAsset, MediaKind, MixLevelRequest, MixSpectrumPoint, MixWindowRequest, Operation,
    ParamValue, Path, RoomToneFillPlanArgs, SilenceStatus, TRACK_AUTOMATION_PARAMETERS, TimeCode,
    TimelineSilenceSpan, TrackId, TrackKind, apply_batch, color_scope_error_result, error_text,
    get_audio_qc, get_audio_repair, lut_error_detail, lut_error_field, lut_revision_conflict,
    lut_tool_error, map_source_range_to_project, media_refusal_code, render_asset_silences,
    success_structured, track_kind_name,
};

impl KinewrightMcp {
    /// Derive the AU5 room-tone store from the published project path.
    ///
    /// Exactly [`Self::lut_store`]'s shape and for the same reason: `None`
    /// means the project has never been saved, which is a distinct state from
    /// a store root that exists but cannot be used.
    pub(super) fn room_tone_store(
        &self,
    ) -> Option<Result<kinewright_media::RoomToneStore, kinewright_core::MediaError>> {
        self.project_path()
            .map(|path| kinewright_media::RoomToneStore::for_project(&path))
    }

    /// AU5 §5.8 `capture_room_tone`: decode one source range, write it into the
    /// project's room-tone store, and register it as one ordinary `AddAsset`.
    ///
    /// Rule 114: a hand-written capability on `import_lut_asset`'s exact shape,
    /// inferred as `CapabilityKind::Action` because it carries neither a `get_`
    /// nor a `plan_` prefix and needs no `CAPABILITY_KIND_OVERRIDES` entry.
    ///
    /// Rule 115: it decodes the chosen **source** range — the raw clip source,
    /// never the mix path, because capturing post-chain would apply the
    /// denoiser, the compressor and the limiter twice (rule 91) — writes
    /// `wav_f32` bytes under their own sha256, probes the written file like any
    /// import, and submits **one** `Operation::AddAsset`. It sits behind the
    /// same confirmation path as `import_lut_asset`, because it is the only
    /// AU5 tool that writes bytes into the project directory.
    ///
    /// Rule 116: when the store already holds that digest and `media_pool`
    /// already carries an asset at that path, it returns the existing
    /// `asset_id` and emits **no** operation, so a re-run is a no-op rather
    /// than a `DuplicateAsset` failure.
    #[allow(clippy::too_many_lines)]
    pub(super) fn capture_room_tone(
        &self,
        args: &CaptureRoomToneArgs,
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        if args.expected_revision != actual_revision {
            return Ok(lut_revision_conflict(
                "capture_room_tone",
                args.expected_revision,
                actual_revision,
            ));
        }
        let Some(store) = self.room_tone_store() else {
            return Ok(room_tone_capture_error(
                "project_not_saved",
                "the project has never been saved, so it has no room-tone store root",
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
            Err(error) => return Ok(room_tone_store_error_result(&error)),
        };
        let Some(source) = document.asset(args.asset_id) else {
            return Ok(room_tone_capture_error(
                "unknown_asset",
                &format!("asset {} is not in the media pool", args.asset_id),
                &serde_json::json!({
                    "field": "asset_id",
                    "observed": args.asset_id.0,
                    "allowed": "an asset id returned by get_timeline_state",
                    "recovery_action": "Import the source first, then capture a range of it.",
                }),
            ));
        };
        let from = args.source_start_frame;
        let to = args.source_end_frame;
        if from < TimeCode::ZERO || to <= from || to > source.duration {
            return Ok(room_tone_capture_error(
                "invalid_source_range",
                &format!(
                    "capture_room_tone needs 0 <= source_start_frame < source_end_frame <= {}; got {from}..{to}",
                    source.duration
                ),
                &serde_json::json!({
                    "field": "source_end_frame",
                    "observed": format!("{from}..{to}"),
                    "allowed": format!("0..{}", source.duration.0),
                    "recovery_action": "Read the asset's duration from get_source_info and pick a range inside it.",
                }),
            ));
        }
        let requested_milliseconds = capture_range_milliseconds(from, to, source.fps);
        if requested_milliseconds > kinewright_media::ROOM_TONE_MAX_CAPTURE_MILLISECONDS {
            return Ok(room_tone_capture_error(
                "room_tone_capture_too_long",
                &format!(
                    "source frames {from}..{to} are {requested_milliseconds} ms of room tone, over the {} ms cap",
                    kinewright_media::ROOM_TONE_MAX_CAPTURE_MILLISECONDS
                ),
                &serde_json::json!({
                    "field": "source_end_frame",
                    "observed": format!("{requested_milliseconds} ms"),
                    "allowed": format!("{} ms or fewer", kinewright_media::ROOM_TONE_MAX_CAPTURE_MILLISECONDS),
                    "recovery_action": "Capture a shorter range; a few seconds of steady tone is enough to tile a gap.",
                }),
            ));
        }
        if source.kind == MediaKind::Video {
            return Ok(room_tone_capture_error(
                "no_audio_stream",
                &format!("asset {} carries no audio stream to capture", source.id),
                &serde_json::json!({
                    "field": "asset_id",
                    "observed": source.id.0,
                    "allowed": "an asset whose kind is audio or audio_video",
                    "recovery_action": "Pick the production sound asset rather than a picture-only one.",
                }),
            ));
        }
        let description = format!(
            "The agent wants to capture room tone from source frames {from}..{to} of \"{}\" into this project's room-tone store at {}. The decoded 48 kHz stereo samples are written under the project directory and registered as an undoable AddAsset operation.",
            source.name,
            store.room_tone_dir().display(),
        );
        if let Err(reason) = self.confirmations.confirm("capture_room_tone", description) {
            return Ok(room_tone_capture_error(
                "capture_refused",
                &format!("refused destructive tool capture_room_tone: {reason}"),
                &serde_json::json!({
                    "field": "confirmation",
                    "observed": reason,
                    "allowed": "an approved confirmation",
                    "recovery_action": "Ask the operator to approve the capture, then resend at the current timeline_revision.",
                    "reason": reason,
                    "store_file_written": false,
                    "document_changed": false,
                }),
            ));
        }
        let samples = match kinewright_media::decode_audio_range(
            &source.path,
            source.fps,
            from,
            to,
            ROOM_TONE_CAPTURE_SAMPLE_RATE,
            ROOM_TONE_CAPTURE_CHANNELS,
            &ExportCancellation::default(),
        ) {
            Ok(samples) => samples,
            Err(error) => {
                return Ok(room_tone_capture_error(
                    "capture_decode_failed",
                    &format!("could not decode source frames {from}..{to}: {error}"),
                    &serde_json::json!({
                        "field": "asset_id",
                        "observed": source.path.display().to_string(),
                        "allowed": "a readable source with a decodable audio stream",
                        "recovery_action": "Relink the source, then capture again.",
                    }),
                ));
            }
        };
        let capture = match store.write_capture(&samples) {
            Ok(capture) => capture,
            Err(error) => return Ok(room_tone_store_error_result(&error)),
        };
        if let Some(existing) = document
            .media_pool
            .iter()
            .find(|asset| asset.path == capture.path)
        {
            return Ok(success_structured(
                format!(
                    "room tone asset {} \"{}\" already records sha256={}; reused the existing record instead of registering a second one",
                    existing.id, existing.name, capture.sha256
                ),
                serde_json::json!({
                    "timeline_revision": actual_revision.0,
                    "room_tone_asset": room_tone_asset_summary(existing, &capture, store.root()),
                    "reused_existing_asset": true,
                    "applied": false,
                    "next": "Fill this track's gaps with plan_room_tone_fill.",
                }),
            ));
        }
        let mut asset = match self.analysis.probe(&capture.path) {
            Ok(asset) => asset,
            Err(error) => {
                return Ok(room_tone_capture_error(
                    "capture_probe_failed",
                    &format!("could not probe the written room tone file: {error}"),
                    &serde_json::json!({
                        "field": "store_path",
                        "observed": capture.path.display().to_string(),
                        "allowed": "a probeable 48 kHz stereo WAV",
                        "recovery_action": "Check that the project directory is writable and try again.",
                    }),
                ));
            }
        };
        asset.name = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| format!("Room tone — {}", source.name), str::to_owned);
        let summary = room_tone_asset_summary(&asset, &capture, store.root());
        let text = format!(
            "captured {} ms of room tone as asset {} \"{}\" sha256={} into {}",
            capture.milliseconds,
            asset.id,
            asset.name,
            capture.sha256,
            store.room_tone_dir().display(),
        );
        let result = self.apply_operation_analyzing(
            "capture_room_tone",
            args.expected_revision,
            Operation::AddAsset { asset },
            false,
        );
        if result.is_error == Some(true) {
            return Ok(result);
        }
        Ok(success_structured(
            text,
            serde_json::json!({
                "timeline_revision": args.expected_revision.0,
                "room_tone_asset": summary,
                "reused_existing_asset": false,
                "applied": true,
                "next": "Fill this track's gaps with plan_room_tone_fill.",
            }),
        ))
    }

    /// AU3 §4.1: measure the master over a project range and publish
    /// evidence, nothing else.
    ///
    /// The revision is read once and republished; nothing on this path can
    /// advance it. A stale revision is the uniform `stale_revision` envelope;
    /// an inverted or sub-block range and any measurement failure are
    /// tool-call text, as for `get_audio_levels`.
    pub(super) fn audio_qc(&self, args: &AudioQcArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        match get_audio_qc(&document, revision, self.analysis.as_ref(), args) {
            Ok(response) => Ok(success_structured(response.text, response.value)),
            Err(AudioQcRefusal::Stale(error)) => {
                Ok(color_scope_error_result("get_audio_qc", &error))
            }
            Err(AudioQcRefusal::Text(text)) => Ok(error_text(text)),
        }
    }

    /// AU5 §4.1: measure one mix point's repair artefacts over a project
    /// range and publish evidence, nothing else.
    ///
    /// The revision is read once and republished; nothing on this path can
    /// advance it. A stale revision is the uniform `stale_revision` envelope;
    /// both `track` and `bus`, an inverted range and any measurement failure
    /// are tool-call text, exactly as for `get_audio_qc`.
    pub(super) fn audio_repair(&self, args: &AudioRepairArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        match get_audio_repair(&document, revision, self.analysis.as_ref(), args) {
            Ok(response) => Ok(success_structured(response.text, response.value)),
            Err(AudioRepairRefusal::Stale(error)) => {
                Ok(color_scope_error_result("get_audio_repair", &error))
            }
            Err(AudioRepairRefusal::Text(text)) => Ok(error_text(text)),
        }
    }

    pub(super) fn plan_audio_normalization(
        &self,
        args: &AudioNormalizationPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let context = match normalization_context(&document, args) {
            Ok(context) => context,
            Err(error) => return Ok(error_text(error)),
        };
        let current = match self.analysis.timeline_loudness(&document) {
            Ok(measurement) => measurement,
            Err(error) => {
                return Ok(error_text(format!(
                    "could not measure timeline audio: {error}"
                )));
            }
        };
        let (operation, predicted) = match verified_normalization_operation(
            self.analysis.as_ref(),
            &document,
            args,
            &context,
            current,
        ) {
            Ok(result) => result,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, vec![operation]) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "normalization plan does not fit the current timeline: {error}"
                )));
            }
        };
        let current_lufs = current.integrated_lufs_hundredths.unwrap_or_default();
        let predicted_lufs = predicted.integrated_lufs_hundredths.unwrap_or_default();
        Ok(success_structured(
            format!(
                "prepared measured audio normalization from {current_lufs} to {predicted_lufs} LUFS hundredths as edit plan {}; inspect the bus processing and preview, then commit it at timeline revision {revision}",
                prepared.id
            ),
            serde_json::json!({
                "timeline_revision": revision.0,
                "target_lufs_hundredths": args.target_lufs_hundredths,
                "maximum_sample_peak_dbfs_hundredths": args.maximum_sample_peak_dbfs_hundredths,
                "lossy_codec_peak_headroom_hundredths": LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS,
                "processing_ceiling_dbfs_hundredths": args.maximum_sample_peak_dbfs_hundredths
                    .saturating_sub(LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS),
                "tolerance_hundredths": args.tolerance_hundredths,
                "current": current,
                "predicted": predicted,
                "prepared_edit_plan": {
                    "plan_id": prepared.id,
                    "expected_revision": revision,
                    "preview": prepared.preview,
                },
            }),
        ))
    }

    /// AU4 §6.1: build one music-under-dialogue gain ride on the music track,
    /// keyed relative to that track's parked fader.
    ///
    /// Rule 124: `u = mix.gain_tenth_db` is the un-ducked value and
    /// `d = clamp(u + depth, -600, 120)` the ducked one, because a curve
    /// *replaces* its scalar — keying around `0 / depth` on a music track the
    /// editor had already pulled down would raise the un-ducked music instead
    /// of lowering the ducked music.
    #[allow(clippy::too_many_lines)]
    pub(super) fn plan_audio_ducking(
        &self,
        args: &AudioDuckingPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let settings = match ducking_settings(&document, args) {
            Ok(settings) => settings,
            Err(error) => return Ok(error_text(error)),
        };
        let dialogue = settings
            .dialogue_tracks
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        let (spoken, skipped) = match self.ducking_dialogue_spans(&document, &dialogue) {
            Ok(spans) => spans,
            Err(result) => return Ok(result),
        };
        let spoken = match &settings.range {
            Some(range) => spoken
                .into_iter()
                .filter(|span| span.start < range.end && span.end > range.start)
                .collect::<Vec<_>>(),
            None => spoken,
        };
        if spoken.is_empty() {
            return Ok(error_text(format!(
                "no dialogue span was found on tracks {}; nothing to duck",
                render_track_list(&settings.dialogue_tracks)
            )));
        }
        let spans = ducking_windows(
            &spoken,
            settings.hold_frames,
            settings.attack_frames,
            settings.release_frames,
            document.duration,
        );
        let bounds = ducking_key_bounds(&document, settings.range.as_ref());
        let curve = match ducking_curve(
            &spans,
            settings.parked_gain_tenth_db,
            settings.ducked_gain_tenth_db,
            settings.attack_frames,
            settings.release_frames,
            bounds,
        ) {
            Ok(curve) => curve,
            Err(error) => return Ok(error_text(error)),
        };
        let keyframe_count = curve.keyframes.len();
        let (ducked_windows, unducked_windows) = ducking_flat_spans(
            &curve,
            settings.parked_gain_tenth_db,
            settings.ducked_gain_tenth_db,
            document.duration,
        );
        let operation = Operation::SetTrackAutomation {
            track: settings.music_track,
            parameter: TRACK_AUTOMATION_PARAMETERS[0].to_owned(),
            curve: Some(curve),
        };
        let mut candidate = (*document).clone();
        if let Err(error) = apply_batch(&mut candidate, std::slice::from_ref(&operation)) {
            return Ok(error_text(format!(
                "ducking curve does not fit the current timeline: {error}"
            )));
        }
        let measured = self.measure_ducking(
            &candidate,
            &settings,
            &ducked_windows,
            &unducked_windows,
            &document,
        );
        let prepared = match self.prepare_operations(revision, &document, vec![operation]) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "ducking plan does not fit the current timeline: {error}"
                )));
            }
        };
        let mut text = format!(
            "prepared music ducking on track {} across {} dialogue window(s) as edit plan {}; the parked fader is {} tenth dB and the ducked floor is {} tenth dB over {keyframe_count} linear keys",
            settings.music_track,
            ducked_windows.len(),
            prepared.id,
            settings.parked_gain_tenth_db,
            settings.ducked_gain_tenth_db,
        );
        match &measured {
            Ok(measurement) => {
                let _ = write!(
                    text,
                    "; measured un-ducked {} against ducked {} LUFS hundredths, a delta of {}",
                    measurement.unducked_lufs_hundredths,
                    measurement.ducked_lufs_hundredths,
                    measurement.delta_hundredths,
                );
            }
            Err(reason) => {
                let _ = write!(text, "; measurement unavailable: {reason}");
            }
        }
        let _ = write!(
            text,
            "; inspect the preview, then commit it at timeline revision {revision}"
        );
        Ok(success_structured(
            text,
            serde_json::json!({
                "timeline_revision": revision.0,
                "music_track": settings.music_track,
                "dialogue_tracks": settings.dialogue_tracks,
                "depth_tenth_db": settings.depth_tenth_db,
                "attack_milliseconds": settings.attack_milliseconds,
                "release_milliseconds": settings.release_milliseconds,
                "hold_milliseconds": settings.hold_milliseconds,
                "range": settings.range.as_ref().map(|range| serde_json::json!({
                    "start_frame": range.start.0,
                    "end_frame": range.end.0,
                })),
                "parked_gain_tenth_db": settings.parked_gain_tenth_db,
                "ducked_gain_tenth_db": settings.ducked_gain_tenth_db,
                "windows": ducked_windows
                    .iter()
                    .map(|window| serde_json::json!({
                        "start_frame": window.start.0,
                        "end_frame": window.end.0,
                    }))
                    .collect::<Vec<_>>(),
                "skipped": skipped
                    .iter()
                    .map(|(clip, track, reason)| serde_json::json!({
                        "clip": clip,
                        "track": track,
                        "reason": reason,
                    }))
                    .collect::<Vec<_>>(),
                "keyframe_count": keyframe_count,
                "measured": measured.as_ref().ok().map(|measurement| serde_json::json!({
                    "unducked_lufs_hundredths": measurement.unducked_lufs_hundredths,
                    "ducked_lufs_hundredths": measurement.ducked_lufs_hundredths,
                    "delta_hundredths": measurement.delta_hundredths,
                })),
                "measurement_unavailable_reason": measured.as_ref().err(),
                "prepared_edit_plan": {
                    "plan_id": prepared.id,
                    "expected_revision": revision,
                    "preview": prepared.preview,
                },
            }),
        ))
    }

    /// AU4 §6.1 rule 126: the spoken spans of the dialogue tracks, in project
    /// frames, merged across tracks.
    ///
    /// Silence analysis is the primary evidence — a clip's spoken spans are
    /// the complement of its silent spans inside its own project extent — and
    /// any ready diarized transcript is unioned on top of it.
    ///
    /// A clip whose asset carries no audio stream at all is skipped with a
    /// reason rather than read as speech: `request_silences` answers
    /// `NoAudio` for it, `timeline_silences` returns nothing for it, and the
    /// silence-first complement would otherwise turn "no audio" into "all
    /// speech" over the clip's whole extent.
    pub(super) fn ducking_dialogue_spans(
        &self,
        document: &Document,
        dialogue: &BTreeSet<TrackId>,
    ) -> Result<DuckingDialogueEvidence, CallToolResult> {
        let referenced = document
            .tracks
            .iter()
            .filter(|track| dialogue.contains(&track.id))
            .flat_map(|track| &track.clips)
            .filter(|clip| document.clip_plays_media(clip))
            .map(|clip| clip.asset)
            .collect::<BTreeSet<_>>();
        if referenced.is_empty() {
            let shots = (document.tracks.iter())
                .filter(|track| dialogue.contains(&track.id))
                .flat_map(|track| &track.clips)
                .any(|clip| clip.content.composite().is_some());
            return Err(error_text(if shots {
                "the dialogue tracks carry only composite shots, and speech inside a shot is not read"
            } else {
                "the dialogue tracks carry no media clip to read speech from"
            }));
        }
        let mut no_audio = BTreeSet::new();
        for asset in document
            .media_pool
            .iter()
            .filter(|asset| referenced.contains(&asset.id))
        {
            match self.analysis.silence_status(asset) {
                SilenceStatus::Ready(_) => {}
                SilenceStatus::NoAudio => {
                    no_audio.insert(asset.id);
                }
                status => {
                    if status == SilenceStatus::NotRequested {
                        self.analysis.request_silence_detection(asset.clone());
                    }
                    return Err(error_text(format!(
                        "asset {} silence analysis is not ready: {}",
                        asset.id,
                        render_asset_silences(
                            asset.id,
                            &status,
                            DUCKING_MINIMUM_SILENCE_FRAMES,
                            None
                        )
                    )));
                }
            }
        }
        let silences =
            match self
                .analysis
                .timeline_silences(document, None, DUCKING_MINIMUM_SILENCE_FRAMES)
            {
                Ok(silences) => silences,
                Err(error) => return Err(error_text(error.to_string())),
            };
        let words = self
            .analysis
            .timeline_transcript(document, None)
            .unwrap_or_default();
        let skipped = document
            .tracks
            .iter()
            .filter(|track| dialogue.contains(&track.id))
            .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
            .filter_map(|(track, clip)| {
                let reason = if let Some(shot) = clip.content.composite() {
                    format!(
                        "the clip plays composite shot {shot}; speech inside a shot is not read"
                    )
                } else if clip.picture_only {
                    "this clip carries picture only".to_owned()
                } else if clip.content.is_media()
                    && (!document.clip_plays_media(clip) || no_audio.contains(&clip.asset))
                {
                    format!(
                        "asset {} carries no audio stream, so this clip cannot contain dialogue",
                        clip.asset
                    )
                } else {
                    return None;
                };
                Some((clip.id, track, reason))
            })
            .collect();
        Ok((
            dialogue_spoken_spans(document, dialogue, &silences, &words, &no_audio),
            skipped,
        ))
    }

    /// AU4 §6.1 rule 128: the un-ducked and ducked integrated loudness of the
    /// music stem, measured on the candidate document over the longest flat
    /// window of each kind.
    pub(super) fn measure_ducking(
        &self,
        candidate: &Document,
        settings: &DuckingSettings,
        ducked_windows: &[std::ops::Range<TimeCode>],
        unducked_windows: &[std::ops::Range<TimeCode>],
        document: &Document,
    ) -> Result<DuckingMeasurement, String> {
        let gating = gating_block_project_frames(document.fps);
        let (ducked_window, unducked_window) =
            ducking_measurement_windows(ducked_windows, unducked_windows, gating);
        let ducked_window = ducked_window.ok_or_else(|| {
            format!(
                "no ducked window is {gating} project frames long, the one 400 ms loudness gating block the mix measurement needs"
            )
        })?;
        let unducked_window = unducked_window.ok_or_else(|| {
            format!(
                "no un-ducked window is {gating} project frames long, the one 400 ms loudness gating block the mix measurement needs"
            )
        })?;
        let ducked = self
            .measure_track_loudness(candidate, settings.music_track, &ducked_window)
            .ok_or_else(|| {
                format!(
                    "the music stem could not be measured over ducked frames {}..{}",
                    ducked_window.start.0, ducked_window.end.0
                )
            })?;
        let unducked = self
            .measure_track_loudness(candidate, settings.music_track, &unducked_window)
            .ok_or_else(|| {
                format!(
                    "the music stem could not be measured over un-ducked frames {}..{}",
                    unducked_window.start.0, unducked_window.end.0
                )
            })?;
        Ok(DuckingMeasurement {
            unducked_lufs_hundredths: unducked,
            ducked_lufs_hundredths: ducked,
            delta_hundredths: i64::from(ducked) - i64::from(unducked),
        })
    }

    /// One track stem's integrated loudness over one project window, through
    /// the same real mix path `get_audio_levels` uses.
    pub(super) fn measure_track_loudness(
        &self,
        document: &Document,
        track: TrackId,
        window: &std::ops::Range<TimeCode>,
    ) -> Option<i32> {
        let report = self
            .analysis
            .mix_levels(
                document,
                &MixLevelRequest {
                    range: Some(window.clone()),
                },
            )
            .ok()?;
        report
            .tracks
            .iter()
            .find(|levels| levels.track == track)?
            .levels
            .integrated_lufs_hundredths
    }

    /// AU4 §6.2, as amended by AU5 §3.8 rule 67 / §0 R80: propose head and
    /// tail audio fades on clips whose first or last window level reads above
    /// the threshold.
    ///
    /// The level is a short-window RMS level in dBFS over the proposed fade's
    /// own length, measured in one `mix_window_levels` pass per track; AU4's
    /// rule 131 read a true peak over one 400 ms loudness gating block per
    /// clip edge and is superseded. It emits `SetClipAudio` only — no curve,
    /// the existing gain and the untouched fade carried through — and skips a
    /// clip that holds no whole measurement window with a per-clip reason
    /// rather than failing the plan.
    #[allow(clippy::too_many_lines)]
    pub(super) fn plan_clip_fades(
        &self,
        args: &ClipFadesPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let tracks = match clip_fade_tracks(&document, args.tracks.as_deref()) {
            Ok(tracks) => tracks,
            Err(error) => return Ok(error_text(error)),
        };
        let threshold = args
            .threshold_dbfs_hundredths
            .unwrap_or(DEFAULT_CLIP_FADE_THRESHOLD_DBFS_HUNDREDTHS);
        let fade_milliseconds = args
            .fade_milliseconds
            .unwrap_or(DEFAULT_CLIP_FADE_MILLISECONDS);
        let fade_frames = milliseconds_to_project_frames(fade_milliseconds, document.fps);
        let window_milliseconds = fade_milliseconds.clamp(1, CLIP_FADE_MAX_WINDOW_MILLISECONDS);
        let window_frames = milliseconds_to_project_frames(window_milliseconds, document.fps);
        let window_sample_frames =
            u64::from(window_milliseconds).saturating_mul(MIX_MEASUREMENT_SAMPLE_RATE) / 1_000;
        let mut operations = Vec::new();
        let mut planned = Vec::new();
        let mut skipped = Vec::new();
        let mut rejected_on_threshold = 0usize;
        for track in document
            .tracks
            .iter()
            .filter(|track| tracks.contains(&track.id))
        {
            let has_candidate = track
                .clips
                .iter()
                .any(|clip| document.clip_plays_media(clip));
            let levels = if fade_frames == 0 || !has_candidate {
                None
            } else {
                match self.analysis.mix_window_levels(
                    &document,
                    &MixWindowRequest {
                        range: None,
                        point: MixSpectrumPoint::Track(track.id),
                        window_milliseconds,
                        hop_milliseconds: window_milliseconds,
                    },
                ) {
                    Ok(report) => Some(report),
                    Err(error) => {
                        for clip in track
                            .clips
                            .iter()
                            .filter(|clip| document.clip_plays_media(clip))
                        {
                            skipped.push((
                                clip.id,
                                track.id,
                                format!("could not measure this track's stem: {error}"),
                            ));
                        }
                        continue;
                    }
                }
            };
            for clip in &track.clips {
                if let Some(shot) = clip.content.composite() {
                    skipped.push((
                        clip.id,
                        track.id,
                        format!("the clip plays composite shot {shot}; set its fades with set_clip_audio"),
                    ));
                    continue;
                }
                if !document.clip_plays_media(clip) {
                    continue;
                }
                if fade_frames == 0 {
                    skipped.push((
                        clip.id,
                        track.id,
                        "fade_milliseconds rounds to 0 frames at this fps".to_owned(),
                    ));
                    continue;
                }
                let duration = match document.clip_duration(clip) {
                    Ok(duration) => duration,
                    Err(error) => {
                        skipped.push((clip.id, track.id, error.to_string()));
                        continue;
                    }
                };
                let Some(end) = clip.timeline_start.checked_add(duration) else {
                    skipped.push((
                        clip.id,
                        track.id,
                        "clip end overflows the timeline".to_owned(),
                    ));
                    continue;
                };
                let Some(report) = levels.as_ref() else {
                    continue;
                };
                let Some((head_level, tail_level)) =
                    clip_window_levels(report, clip.timeline_start, end, document.fps)
                else {
                    skipped.push((
                        clip.id,
                        track.id,
                        format!(
                            "clip is {} project frames and holds no whole {window_milliseconds} ms measurement window",
                            duration.0
                        ),
                    ));
                    continue;
                };
                let (Some(head_peak), Some(tail_peak)) = (head_level, tail_level) else {
                    skipped.push((
                        clip.id,
                        track.id,
                        "the track stem is silent over this clip's head or tail window".to_owned(),
                    ));
                    continue;
                };
                let mut fade_in = clip.audio_fade_in_frames;
                let mut fade_out = clip.audio_fade_out_frames;
                // Rule 132: never overwrite a fade the editor already set.
                if head_peak > threshold && fade_in == TimeCode::ZERO {
                    fade_in = TimeCode(fade_frames);
                }
                if tail_peak > threshold && fade_out == TimeCode::ZERO {
                    fade_out = TimeCode(fade_frames);
                }
                let (fade_in, fade_out) = clamp_fade_pair(fade_in, fade_out, duration);
                if fade_in == clip.audio_fade_in_frames && fade_out == clip.audio_fade_out_frames {
                    if head_peak <= threshold || tail_peak <= threshold {
                        rejected_on_threshold += 1;
                    }
                    continue;
                }
                operations.push(Operation::SetClipAudio {
                    clip: clip.id,
                    gain_tenth_db: clip.audio_gain_tenth_db,
                    fade_in_frames: fade_in,
                    fade_out_frames: fade_out,
                });
                planned.push(serde_json::json!({
                    "clip": clip.id,
                    "track": track.id,
                    "head_dbfs_hundredths": head_peak,
                    "tail_dbfs_hundredths": tail_peak,
                    "fade_in_frames": fade_in.0,
                    "fade_out_frames": fade_out.0,
                }));
            }
        }
        let skipped_value = skipped
            .iter()
            .map(|(clip, track, reason)| {
                serde_json::json!({"clip": clip, "track": track, "reason": reason})
            })
            .collect::<Vec<_>>();
        let mut body = serde_json::json!({
            "timeline_revision": revision.0,
            "tracks": tracks.iter().copied().collect::<Vec<_>>(),
            "threshold_dbfs_hundredths": threshold,
            "fade_milliseconds": fade_milliseconds,
            "fade_frames": fade_frames,
            "window_milliseconds": window_milliseconds,
            "window_project_frames": window_frames,
            "window_sample_frames": window_sample_frames,
            "clips": planned,
            "skipped": skipped_value,
            "prepared_edit_plan": serde_json::Value::Null,
        });
        if operations.is_empty() {
            let threshold_clause = if rejected_on_threshold == 0 {
                String::new()
            } else {
                format!(
                    ": no clip head or tail window reads above {threshold} hundredths dBFS with a fade still at zero"
                )
            };
            return Ok(success_structured(
                format!(
                    "nothing to propose{threshold_clause}; {} clip(s) were skipped and nothing was prepared",
                    skipped.len()
                ),
                body,
            ));
        }
        let operation_count = operations.len();
        let prepared = match self.prepare_operations(revision, &document, operations) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "clip fade plan does not fit the current timeline: {error}"
                )));
            }
        };
        body["prepared_edit_plan"] = serde_json::json!({
            "plan_id": prepared.id,
            "expected_revision": revision,
            "preview": prepared.preview,
        });
        Ok(success_structured(
            format!(
                "prepared {operation_count} clip audio fade change(s) of {fade_frames} project frame(s) as edit plan {}; {} clip(s) were skipped; commit it at timeline revision {revision}",
                prepared.id,
                skipped.len()
            ),
            body,
        ))
    }

    /// AU5 §5.5: propose butt-joined room-tone fills for one audio track's
    /// leading and interior gaps.
    ///
    /// Rule 103: it enumerates [`Document::track_gaps`], filters to the
    /// requested `range` and to gaps at or above `minimum_gap_frames`, applies
    /// rule 97's exact-length arithmetic per gap, and reports every gap it saw
    /// with a `skipped_reason` when it proposed nothing for it. **It never
    /// fails a whole plan for one gap** — `plan_clip_fades`' idiom — and it
    /// raises no confirmation, because a fill removes nothing.
    ///
    /// Rule 104: it is idempotent by construction. A filled gap is not a gap,
    /// so a second run over the committed document proposes nothing, and the
    /// fill clip carries no marking of any kind: it is an ordinary media clip
    /// of a room-tone asset, so every AU4 survival rule already applies to it.
    #[allow(clippy::too_many_lines)]
    pub(super) fn plan_room_tone_fill(
        &self,
        args: &RoomToneFillPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let settings = match room_tone_fill_settings(&document, args) {
            Ok(settings) => settings,
            Err(error) => return Ok(error_text(error)),
        };
        let gaps = document.track_gaps(settings.track).unwrap_or_default();
        let mut operations = Vec::new();
        let mut reported = Vec::new();
        let mut filled = 0usize;
        let mut tile_total = 0usize;
        for gap in gaps {
            let clamped = match &settings.range {
                Some(range) => {
                    let start = gap.start.max(range.start);
                    let end = gap.end.min(range.end);
                    if start >= end {
                        continue;
                    }
                    start..end
                }
                None => gap.clone(),
            };
            let length = TimeCode(clamped.end.0.saturating_sub(clamped.start.0));
            if length < settings.minimum_gap_frames {
                reported.push(room_tone_gap_value(
                    &clamped,
                    0,
                    Some(&format!(
                        "gap of {} project frames is under minimum_gap_frames {}",
                        length.0, settings.minimum_gap_frames.0
                    )),
                ));
                continue;
            }
            match room_tone_fill_tiles(&document, &settings.asset, &clamped, settings.maximum_tiles)
            {
                Ok(tiles) => {
                    reported.push(room_tone_gap_value(&clamped, tiles.len(), None));
                    let mut at = clamped.start;
                    for (tile, duration) in &tiles {
                        operations.push(Operation::AddClip {
                            track: settings.track,
                            asset: settings.asset.id,
                            at,
                            source: tile.clone(),
                        });
                        at = TimeCode(at.0.saturating_add(duration.0));
                    }
                    filled += 1;
                    tile_total += tiles.len();
                }
                Err(reason) => reported.push(room_tone_gap_value(&clamped, 0, Some(&reason))),
            }
        }
        let mut body = serde_json::json!({
            "timeline_revision": revision.0,
            "track": settings.track,
            "asset_id": settings.asset.id,
            "asset_name": settings.asset.name,
            "minimum_gap_frames": settings.minimum_gap_frames.0,
            "maximum_tiles": settings.maximum_tiles,
            "range": settings.range.as_ref().map(|range| serde_json::json!({
                "start_frame": range.start.0,
                "end_frame": range.end.0,
            })),
            "gaps": reported,
            "tiles": tile_total,
            "prepared_edit_plan": serde_json::Value::Null,
        });
        if operations.is_empty() {
            let reason = if reported.is_empty() {
                format!(
                    "track {} has no leading or interior gap to fill",
                    settings.track
                )
            } else {
                format!(
                    "every one of the {} gap(s) on track {} was skipped with a reason",
                    reported.len(),
                    settings.track
                )
            };
            return Ok(success_structured(
                format!("nothing to propose: {reason}; nothing was prepared"),
                body,
            ));
        }
        let prepared = match self.prepare_operations(revision, &document, operations) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "room tone fill plan does not fit the current timeline: {error}"
                )));
            }
        };
        body["prepared_edit_plan"] = serde_json::json!({
            "plan_id": prepared.id,
            "expected_revision": revision,
            "preview": prepared.preview,
        });
        Ok(success_structured(
            format!(
                "prepared {tile_total} room tone clip(s) filling {filled} gap(s) on track {} as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                settings.track, prepared.id
            ),
            body,
        ))
    }

    /// AU5 §5.6: build one measured dialogue repair chain at the head of the
    /// tracks' bus, and **refuse** when it cannot prove it helped.
    ///
    /// Rule 106's loop is the deliverable: measure `Analysis::audio_repair` on
    /// the candidate point **before**, learn the noise profile over the longest
    /// silence span, build the chain, apply it to a candidate document, measure
    /// **after**, and refuse — as tool text, never a protocol error — when the
    /// SNR gain is under `minimum_snr_gain_db_hundredths`, naming both numbers
    /// and the direction of the percentile bias. Unlike AU4's `measured: null`
    /// idiom, an unmeasurable improvement refuses, because refusing is the
    /// deliverable.
    #[allow(clippy::too_many_lines)]
    pub(super) fn plan_dialogue_repair(
        &self,
        args: &DialogueRepairPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let settings = match dialogue_repair_settings(&document, args) {
            Ok(settings) => settings,
            Err(error) => return Ok(error_text(error)),
        };
        let existing = document.audio_mix.buses.iter().find(|bus| {
            bus.tracks
                .iter()
                .any(|track| settings.tracks.contains(track))
        });
        for bus in &document.audio_mix.buses {
            if bus
                .tracks
                .iter()
                .any(|track| settings.tracks.contains(track))
                && !settings
                    .tracks
                    .iter()
                    .all(|track| bus.tracks.contains(track))
            {
                return Ok(error_text(format!(
                    "audio bus {} ({}) already carries some but not all of tracks {}; repair one \
                     bus at a time",
                    bus.id,
                    bus.name,
                    render_track_list(&settings.tracks)
                )));
            }
        }
        let carried = existing.map_or_else(Vec::new, |bus| {
            bus.effects
                .iter()
                .filter(|effect| !is_au5_repair_node(&effect.name))
                .cloned()
                .collect::<Vec<_>>()
        });
        if let Some(bus) = existing {
            let present = bus
                .effects
                .iter()
                .filter(|effect| is_au5_repair_node(&effect.name))
                .map(|effect| effect.name.clone())
                .collect::<Vec<_>>();
            if !present.is_empty() && !args.replace {
                return Ok(error_text(format!(
                    "audio bus {} ({}) already carries an AU5 repair prefix ({}); pass replace \
                     true to rebuild it",
                    bus.id,
                    bus.name,
                    present.join(", ")
                )));
            }
        }
        let bus_id = existing.map_or_else(|| document.audio_mix.next_bus_id(), |bus| bus.id);
        let bus_name =
            existing.map_or_else(|| "Dialogue repair".to_owned(), |bus| bus.name.clone());
        let gain_tenth_db = existing.map_or(0, |bus| bus.gain_tenth_db);
        let gain_curve = existing.and_then(|bus| bus.gain_curve.clone());
        let sidechain = existing.map_or_else(Vec::new, |bus| bus.ducking_sidechain_tracks.clone());
        let learn_span = if settings.denoise {
            match self.dialogue_repair_learn_span(&document, &settings) {
                Ok(span) => Some(span),
                Err(result) => return Ok(result),
            }
        } else {
            None
        };
        // Rule 109: reusing a bus preserves **its** routing as well as its effects.
        let routed = existing.map_or_else(|| settings.tracks.clone(), |bus| bus.tracks.clone());
        let bus_of = |effects: Vec<Effect>| AudioBus {
            id: bus_id,
            name: bus_name.clone(),
            tracks: routed.clone(),
            gain_tenth_db,
            gain_curve: gain_curve.clone(),
            effects,
            ducking_sidechain_tracks: sidechain.clone(),
        };
        let baseline = match candidate_document(&document, bus_of(carried.clone())) {
            Ok(candidate) => candidate,
            Err(error) => {
                return Ok(error_text(format!(
                    "the repair bus does not fit the current timeline: {error}"
                )));
            }
        };
        let point = MixSpectrumPoint::Bus(bus_id);
        let before = match self.analysis.audio_repair(
            &baseline,
            &kinewright_core::AudioRepairRequest {
                range: settings.range.clone(),
                point,
            },
        ) {
            Ok(report) => report,
            Err(error) => {
                return Ok(error_text(format!(
                    "could not measure the dialogue before repair: {error}"
                )));
            }
        };
        let fundamental = settings.hum_fundamental_hertz.unwrap_or(
            match (
                before.hum_50_excess_db_hundredths,
                before.hum_60_excess_db_hundredths,
            ) {
                (Some(fifty), Some(sixty)) if sixty > fifty => {
                    REPAIR_ALTERNATE_HUM_FUNDAMENTAL_HERTZ
                }
                (None, Some(_)) => REPAIR_ALTERNATE_HUM_FUNDAMENTAL_HERTZ,
                _ => REPAIR_DEFAULT_HUM_FUNDAMENTAL_HERTZ,
            },
        );
        let mut effects = Vec::new();
        let mut next_effect_id = next_audio_effect_id(&document);
        let mut learned = None;
        if let Some(span) = learn_span {
            let profile = match self.analysis.mix_noise_profile(
                &document,
                &kinewright_core::MixNoiseProfileRequest {
                    range: Some(span.project_start..span.project_end),
                    point: MixSpectrumPoint::Track(span.track),
                },
            ) {
                Ok(profile) => profile,
                Err(error) => {
                    return Ok(error_text(format!(
                        "could not learn a noise profile over project frames {}..{} on track {}: {error}",
                        span.project_start, span.project_end, span.track
                    )));
                }
            };
            let mut parameters = vec![
                ("reduction_tenth_db", i64::from(settings.reduction_tenth_db)),
                (
                    "lookahead_milliseconds",
                    REPAIR_DENOISE_LOOKAHEAD_MILLISECONDS,
                ),
            ];
            for (name, band) in kinewright_core::NOISE_PROFILE_PARAMETER_NAMES
                .iter()
                .zip(profile.bands.iter())
            {
                parameters.push((name, i64::from(*band)));
            }
            effects.push(static_audio_effect(
                EffectId(next_effect_id),
                "audio_denoise",
                &parameters,
            ));
            next_effect_id = next_effect_id.saturating_add(1);
            learned = Some((span, profile));
        }
        if settings.hum {
            effects.push(static_audio_effect(
                EffectId(next_effect_id),
                "audio_hum_removal",
                &[
                    ("fundamental_hertz", fundamental),
                    ("harmonic_count", REPAIR_HUM_HARMONIC_COUNT),
                    ("depth_tenth_db", REPAIR_HUM_DEPTH_TENTH_DB),
                    ("notch_q_hundredths", REPAIR_HUM_NOTCH_Q_HUNDREDTHS),
                ],
            ));
            next_effect_id = next_effect_id.saturating_add(1);
        }
        if settings.declick {
            effects.push(static_audio_effect(
                EffectId(next_effect_id),
                "audio_declick",
                &[
                    (
                        "max_click_milliseconds",
                        REPAIR_DECLICK_MAX_CLICK_MILLISECONDS,
                    ),
                    (
                        "detector_threshold_tenth_db",
                        REPAIR_DECLICK_DETECTOR_THRESHOLD_TENTH_DB,
                    ),
                    (
                        "lookahead_milliseconds",
                        REPAIR_DECLICK_LOOKAHEAD_MILLISECONDS,
                    ),
                ],
            ));
        }
        let prefix_names = effects
            .iter()
            .map(|effect| effect.name.clone())
            .collect::<Vec<_>>();
        let prefix_declared = kinewright_core::chain_lookahead_milliseconds(&effects);
        debug_assert!(
            prefix_declared <= REPAIR_CHAIN_DECLARED_MILLISECONDS,
            "the repair prefix declared {prefix_declared} ms, over rule 108's {REPAIR_CHAIN_DECLARED_MILLISECONDS}"
        );
        effects.extend(carried.iter().cloned());
        let declared = kinewright_core::chain_lookahead_milliseconds(&effects);
        if declared > kinewright_core::CHAIN_LOOKAHEAD_MILLISECONDS {
            let carried_declared = kinewright_core::chain_lookahead_milliseconds(&carried);
            return Ok(error_text(format!(
                "audio bus {bus_id} already declares {carried_declared} ms of lookahead and this \
                 repair prefix declares {prefix_declared} more, which is over the {} ms chain \
                 budget",
                kinewright_core::CHAIN_LOOKAHEAD_MILLISECONDS
            )));
        }
        let bus = bus_of(effects);
        let candidate = match candidate_document(&document, bus.clone()) {
            Ok(candidate) => candidate,
            Err(error) => {
                return Ok(error_text(format!(
                    "the repair chain is not applicable: {error}"
                )));
            }
        };
        let after = match self.analysis.audio_repair(
            &candidate,
            &kinewright_core::AudioRepairRequest {
                range: settings.range.clone(),
                point,
            },
        ) {
            Ok(report) => report,
            Err(error) => {
                return Ok(error_text(format!(
                    "could not measure the dialogue after repair: {error}"
                )));
            }
        };
        let (Some(before_snr), Some(after_snr)) =
            (before.snr_db_hundredths, after.snr_db_hundredths)
        else {
            return Ok(error_text(format!(
                "the repair cannot be measured: the signal-to-noise ratio reads none {}, so there \
                 is no gain to hold against minimum_snr_gain_db_hundredths {}. {REPAIR_PERCENTILE_BIAS_SENTENCE}",
                if before.snr_db_hundredths.is_none() {
                    "before the repair"
                } else {
                    "after the repair"
                },
                settings.minimum_snr_gain_db_hundredths
            )));
        };
        let gain = i64::from(after_snr) - i64::from(before_snr);
        if gain < i64::from(settings.minimum_snr_gain_db_hundredths) {
            return Ok(error_text(format!(
                "the repair chain measures a signal-to-noise gain of {gain} hundredths of a dB \
                 against the required minimum_snr_gain_db_hundredths {}, so nothing was prepared. \
                 {REPAIR_PERCENTILE_BIAS_SENTENCE}",
                settings.minimum_snr_gain_db_hundredths
            )));
        }
        let prepared = match self.prepare_operations(
            revision,
            &document,
            vec![Operation::UpsertAudioBus { bus }],
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "dialogue repair plan does not fit the current timeline: {error}"
                )));
            }
        };
        Ok(success_structured(
            format!(
                "prepared a measured dialogue repair on audio bus {bus_id} as edit plan {}; the \
                 signal-to-noise ratio moves from {before_snr} to {after_snr} hundredths of a dB, \
                 a gain of {gain} against the required {}; inspect the preview, then commit it at \
                 timeline revision {revision}",
                prepared.id, settings.minimum_snr_gain_db_hundredths
            ),
            serde_json::json!({
                "timeline_revision": revision.0,
                "tracks": settings.tracks,
                "audio_bus": bus_id,
                "audio_bus_tracks": routed,
                "reused_existing_bus": existing.is_some(),
                "repair_prefix": prefix_names,
                "carried_effects": carried.iter().map(|effect| effect.name.clone()).collect::<Vec<_>>(),
                "reduction_tenth_db": settings.reduction_tenth_db,
                "hum_fundamental_hertz": fundamental,
                "chain_lookahead_milliseconds": declared,
                "repair_prefix_lookahead_milliseconds": prefix_declared,
                "learn_range": learned.as_ref().map(|(span, _)| serde_json::json!({
                    "track": span.track,
                    "start_frame": span.project_start.0,
                    "end_frame": span.project_end.0,
                })),
                "profile_bands_tenth_db": learned
                    .as_ref()
                    .map(|(_, profile)| profile.bands.to_vec()),
                "minimum_snr_gain_db_hundredths": settings.minimum_snr_gain_db_hundredths,
                "measured": {
                    "before_snr_db_hundredths": before_snr,
                    "after_snr_db_hundredths": after_snr,
                    "snr_gain_db_hundredths": gain,
                    "before_noise_floor_dbfs_hundredths": before.noise_floor_dbfs_hundredths,
                    "after_noise_floor_dbfs_hundredths": after.noise_floor_dbfs_hundredths,
                },
                "prepared_edit_plan": {
                    "plan_id": prepared.id,
                    "expected_revision": revision,
                    "preview": prepared.preview,
                },
            }),
        ))
    }

    /// AU5 §5.6 rule 107: the longest silence span on the requested tracks,
    /// gated on readiness exactly as `plan_audio_ducking` gates.
    ///
    /// The two refusals are deliberately **distinct** strings: "not analysed
    /// yet" is a wait, and "no span is long enough" is a different material
    /// problem, and an agent that cannot tell them apart retries the one it
    /// should give up on (R10, B9).
    pub(super) fn dialogue_repair_learn_span(
        &self,
        document: &Document,
        settings: &DialogueRepairSettings,
    ) -> Result<TimelineSilenceSpan, CallToolResult> {
        let referenced = document
            .tracks
            .iter()
            .filter(|track| settings.tracks.contains(&track.id))
            .flat_map(|track| &track.clips)
            .filter(|clip| document.clip_plays_media(clip))
            .map(|clip| clip.asset)
            .collect::<BTreeSet<_>>();
        if referenced.is_empty() {
            return Err(error_text(format!(
                "tracks {} carry no media clip to learn a noise profile from",
                render_track_list(&settings.tracks)
            )));
        }
        for asset in document
            .media_pool
            .iter()
            .filter(|asset| referenced.contains(&asset.id))
        {
            match self.analysis.silence_status(asset) {
                SilenceStatus::Ready(_) | SilenceStatus::NoAudio => {}
                status => {
                    if status == SilenceStatus::NotRequested {
                        self.analysis.request_silence_detection(asset.clone());
                    }
                    return Err(error_text(format!(
                        "asset {} silence analysis is not ready: {}",
                        asset.id,
                        render_asset_silences(
                            asset.id,
                            &status,
                            DUCKING_MINIMUM_SILENCE_FRAMES,
                            None
                        )
                    )));
                }
            }
        }
        let minimum = repair_minimum_learn_project_frames(document.fps);
        let silences =
            match self
                .analysis
                .timeline_silences(document, None, DUCKING_MINIMUM_SILENCE_FRAMES)
            {
                Ok(silences) => silences,
                Err(error) => return Err(error_text(error.to_string())),
            };
        // R46: the CALLER filters `timeline_silences` on the span's own track.
        silences
            .into_iter()
            .filter(|span| settings.tracks.contains(&span.track))
            .filter(|span| span.project_end.0.saturating_sub(span.project_start.0) >= minimum)
            .max_by_key(|span| span.project_end.0.saturating_sub(span.project_start.0))
            .ok_or_else(|| {
                error_text(format!(
                    "no silence span reaches {PLAN_REPAIR_MINIMUM_LEARN_MILLISECONDS} ms on \
                     tracks {}, which is {minimum} project frames here; a noise profile is learned \
                     over the longest silence and cannot be learned over less",
                    render_track_list(&settings.tracks)
                ))
            })
    }
}

/// AU5 §3.8 rule 67: the first and last whole RMS window inside one clip.
///
/// `mix_window_levels` anchors its window grid at the report's own range
/// start, so a clip's windows are *found* rather than requested. Only windows
/// lying entirely inside the clip are read, so neither level can mix in the
/// neighbouring clip's audio across a cut. `None` when the clip holds no whole
/// window, which is the only short-clip refusal left.
pub(super) fn clip_window_levels(
    report: &MixWindowLevelReport,
    start: TimeCode,
    end: TimeCode,
    fps: kinewright_core::Rational,
) -> Option<(Option<i32>, Option<i32>)> {
    let window_samples =
        u64::from(report.window_milliseconds).saturating_mul(u64::from(report.sample_rate)) / 1_000;
    if window_samples == 0 {
        return None;
    }
    let origin = kinewright_media::frame_to_samples(report.range.start, report.sample_rate, fps);
    let offset = |frame: TimeCode| {
        kinewright_media::frame_to_samples(frame, report.sample_rate, fps).saturating_sub(origin)
    };
    let first = offset(start).div_ceil(window_samples);
    let last = (offset(end) / window_samples).checked_sub(1)?;
    if first > last {
        return None;
    }
    let head = *report.windows.get(usize::try_from(first).ok()?)?;
    let tail = *report.windows.get(usize::try_from(last).ok()?)?;
    Some((head, tail))
}

/// AU4 §6.1: the finest silence resolution the ducking planner reads, so a
/// short breath inside a sentence still splits the spoken span before the
/// hold extension merges it back.
pub(super) const DUCKING_MINIMUM_SILENCE_FRAMES: TimeCode = TimeCode(1);
/// AU4 §6.1: the default duck depth under the parked fader, in tenth dB.
pub(super) const DEFAULT_DUCKING_DEPTH_TENTH_DB: i32 = -120;
/// AU4 §6.1 rule 126: the default ramp down into a window, in milliseconds
/// (5 project frames at 30 fps).
pub(super) const DEFAULT_DUCKING_ATTACK_MILLISECONDS: u32 = 150;
/// AU4 §6.1 rule 126: the default ramp back out of a window, in milliseconds
/// (12 project frames at 30 fps).
pub(super) const DEFAULT_DUCKING_RELEASE_MILLISECONDS: u32 = 400;
/// AU4 §6.1 rule 126: the default floor extension past the last spoken frame,
/// in milliseconds (6 project frames at 30 fps).
pub(super) const DEFAULT_DUCKING_HOLD_MILLISECONDS: u32 = 200;
/// AU5 §3.8 rule 67: the longest RMS window `mix_window_levels` answers, in
/// milliseconds. A fade longer than this is still proposed whole; only the
/// window the decision is measured over is clamped.
pub(super) const CLIP_FADE_MAX_WINDOW_MILLISECONDS: u32 = 1_000;
/// AU4 §6.2 rule 132: the default head/tail level above which a fade is
/// proposed, in hundredths of dBFS.
pub(super) const DEFAULT_CLIP_FADE_THRESHOLD_DBFS_HUNDREDTHS: i32 = -4_000;
/// AU4 §6.2 rule 132: the default proposed fade length in milliseconds
/// (1 project frame at 30 fps).
pub(super) const DEFAULT_CLIP_FADE_MILLISECONDS: u32 = 20;
/// AU4 §6.1 rule 128.1: the rate `measure_mix_levels` works at, so
/// [`kinewright_media::LOUDNESS_GATING_BLOCK_FRAMES`] (19,200 sample frames)
/// is 400 ms. AU5 §3.8 rule 67 gives `mix_window_levels` the same rate, which
/// is why the fade planner's window converts against it too. Media keeps its `AUDIO_RATE` private, so the agent
/// restates it here, pins the pair in `au4_the_gating_block_is_400_ms`, and
/// exports it so a real-engine test can pin it against the rate a decoded
/// `AudioLoudness` actually reports.
pub const MIX_MEASUREMENT_SAMPLE_RATE: u64 = 48_000;

/// AU5 §5.5 rule 102: the shortest gap `plan_room_tone_fill` proposes a fill
/// for, in project frames, as a named const rather than a serde default.
pub(super) const ROOM_TONE_MINIMUM_GAP_FRAMES: TimeCode = TimeCode(1);
/// AU5 §5.3 rule 95: the most butt-joined tiles one gap may be filled with.
///
/// A gap needing more is skipped with a reason rather than tiled without
/// bound: 64 tiles of the shortest legal capture is over half a minute of room
/// tone, and a hole that long is an edit decision, not a repair.
pub(super) const ROOM_TONE_MAX_TILES: u32 = 64;

/// AU5 §5.5: the validated, defaulted `plan_room_tone_fill` request.
#[derive(Debug)]
pub(super) struct RoomToneFillSettings {
    pub(super) track: TrackId,
    pub(super) asset: MediaAsset,
    pub(super) range: Option<std::ops::Range<TimeCode>>,
    pub(super) minimum_gap_frames: TimeCode,
    pub(super) maximum_tiles: u32,
}

/// AU5 §5.1: whether one pooled asset lives in this project's room-tone store.
///
/// The store is content-addressed under
/// `<stem>.kinewright-assets/room-tone/<sha256>.wav`, so the parent directory
/// name is the identity — and it is the only one available here, because a
/// captured room-tone asset is an **ordinary** `MediaAsset` (rule 89) with no
/// flag of its own to read.
pub(super) fn is_room_tone_asset(asset: &MediaAsset) -> bool {
    asset.path.parent().and_then(std::path::Path::file_name)
        == Some(std::ffi::OsStr::new(
            kinewright_media::ROOM_TONE_STORE_DIRECTORY,
        ))
}

/// AU5 §5.5 rule 102: validate and default one `plan_room_tone_fill` request.
pub(super) fn room_tone_fill_settings(
    document: &Document,
    args: &RoomToneFillPlanArgs,
) -> Result<RoomToneFillSettings, String> {
    let track = document
        .tracks
        .iter()
        .find(|track| track.id == args.track)
        .ok_or_else(|| format!("track {} does not exist", args.track))?;
    if track.kind != TrackKind::Audio {
        return Err(format!(
            "track {} is a {} track; room tone fills only an audio track",
            args.track,
            track_kind_name(track.kind)
        ));
    }
    let registered = document
        .media_pool
        .iter()
        .filter(|asset| is_room_tone_asset(asset))
        .collect::<Vec<_>>();
    let asset = if let Some(id) = args.asset_id {
        document
            .media_pool
            .iter()
            .find(|asset| asset.id == id)
            .ok_or_else(|| format!("asset {id} is not in the media pool"))?
    } else {
        match registered.as_slice() {
            [] => {
                return Err(
                    "the project has no registered room-tone asset; capture one with \
                     capture_room_tone first, or name an existing asset with asset_id"
                        .to_owned(),
                );
            }
            [only] => only,
            many => {
                return Err(format!(
                    "the project registers {} room-tone assets; name the one to tile with asset_id",
                    many.len()
                ));
            }
        }
    };
    if asset.kind == MediaKind::Video {
        return Err(format!(
            "asset {} carries no audio stream, so it cannot fill a gap",
            asset.id
        ));
    }
    let minimum_gap_frames = args
        .minimum_gap_frames
        .map_or(ROOM_TONE_MINIMUM_GAP_FRAMES, TimeCode);
    if minimum_gap_frames < TimeCode(1) {
        return Err("minimum_gap_frames must be at least 1".to_owned());
    }
    let maximum_tiles = args.maximum_tiles.unwrap_or(ROOM_TONE_MAX_TILES);
    if maximum_tiles == 0 || maximum_tiles > ROOM_TONE_MAX_TILES {
        return Err(format!(
            "maximum_tiles must be in 1..={ROOM_TONE_MAX_TILES}"
        ));
    }
    let range = match &args.range {
        Some(range) => {
            if range.start >= range.end {
                return Err(format!(
                    "range needs start < end; got {}..{}",
                    range.start, range.end
                ));
            }
            Some(range.start..range.end)
        }
        None => None,
    };
    Ok(RoomToneFillSettings {
        track: args.track,
        asset: asset.clone(),
        range,
        minimum_gap_frames,
        maximum_tiles,
    })
}

/// AU5 §5.3 / §0 R96: the sample rate the covering check is done at.
///
/// It is the rate the audio mix path actually runs at, restated as a `u32`
/// because that is the width core's helper takes; the `const` assertion below
/// is what stops the two spellings from drifting.
pub(super) const ROOM_TONE_FILL_SAMPLE_RATE: u32 = 48_000;
const _: () = assert!(ROOM_TONE_FILL_SAMPLE_RATE as u64 == MIX_MEASUREMENT_SAMPLE_RATE);

/// AU5 §5.3 rule 97's per-gap reason, built agent-side from the gap length,
/// the two rates and **which** way core refused (R92, R96, R119).
///
/// The three `TimeMappingError` kinds core answers are three different pieces
/// of advice and are never collapsed into one sentence: a duration that is not
/// representable at these rates is a rate problem the editor cannot fix by
/// recording more tone, a range that no phase can cover inside the asset is a
/// sample-supply problem at these rates, and an asset provably too short to
/// cover the gap at any phase is the one case whose answer really is "record
/// more room tone".
///
/// All three arms are reachable: `longest_coverable_project_tile` returns
/// **its own last refusal** rather than inventing one, so whichever kind core
/// ended on is the kind a caller reads. (Pass-2 finding 2 recorded the arm as
/// defensive; that was true only of the shortfall loop this function used to sit
/// behind, which core now owns.)
/// `au5_room_tone_skip_reason_gives_each_mapping_refusal_its_own_sentence` pins
/// all three directly, so the wording cannot drift from the app's copy of it.
pub(super) fn room_tone_skip_reason(
    length: TimeCode,
    source_fps: kinewright_core::Rational,
    project_fps: kinewright_core::Rational,
    error: &kinewright_core::TimeMappingError,
) -> String {
    let rates = format!(
        "{}/{} / {}/{}",
        source_fps.numerator(),
        source_fps.denominator(),
        project_fps.numerator(),
        project_fps.denominator()
    );
    match error {
        kinewright_core::TimeMappingError::InexactDuration { .. } => format!(
            "gap of {} project frames has no exact source range at {rates}",
            length.0
        ),
        kinewright_core::TimeMappingError::NoCoveringSourceRange {
            source_duration, ..
        } => format!(
            "gap of {} project frames has no exact source range at {rates} that also carries its \
             sample frames within the {source_duration}-source-frame room-tone asset",
            length.0
        ),
        kinewright_core::TimeMappingError::SourceTooShortToCover {
            minimum_source_frames,
            source_duration,
            ..
        } => format!(
            "gap of {} project frames needs at least {minimum_source_frames} source frames of room \
             tone at {rates}, and this asset carries only {source_duration}",
            length.0
        ),
        other => format!(
            "gap of {} project frames has no usable source range at {rates}: {other}",
            length.0
        ),
    }
}

/// AU5 §5.3 rules 95-98: the source ranges one gap is tiled from **with the
/// project length each was measured at**, or the per-gap reason it is skipped
/// with.
///
/// **The source start is chosen, never assumed, and so is the tile's length.**
/// Core's `longest_coverable_project_tile` answers the largest project span
/// this asset can actually *cover* — not merely the largest it maps to —
/// together with the source range that covers it, capped at what is left of the
/// gap. Both halves matter and both were got wrong before core owned them:
///
/// * Which exact ends exist depends on the **phase** of `source_start`, because
///   the audio mixer maps source samples to project samples one for one, opens
///   the decoder over the clip's source range, plays the mapped project span and
///   stops. At 30 -> 25 a seven-frame gap admits the eight-frame `0..8`, which
///   supplies 12 800 sample frames against a demand of 13 440 and runs out
///   early, and the nine-frame `1..10`, `2..11` and `3..12`, which do not — so a
///   planner hard-coding `source_start = 0` ships the one fill that leaves
///   silence in the middle of the hole it was asked to close (R96).
/// * How far below its mapped length a tile has to shrink is **not** a small
///   literal. At 30 -> 29.97 the covering tile is the map period's `0..1001`, so
///   an asset of 1 006..=1 500 frames has to step down by 5..=499 to reach it;
///   against the four-frame allowance this function used to carry, 496 of the
///   1 300 store-producible asset lengths found no tile at all and therefore
///   skipped **every** gap on the track (R119, pass-2 finding 1).
///
/// The loop asks for the whole remaining gap each time, so a span core can cover
/// in one tile is one `AddClip` and a longer one is butt-joined tiles that walk
/// the remainder down. Core's own refusal rides into
/// [`room_tone_skip_reason`], so the three kinds stay three sentences.
///
/// The duration rides back with the range so the emit loop advances by the
/// length this function already measured through `Document::clip_duration`
/// rather than re-deriving it through a second accessor (R85's rule, F7): two
/// spellings of one length would let a disagreement land two `AddClip`s at the
/// same frame and surface only as a generic `ClipOverlap`.
pub(super) fn room_tone_fill_tiles(
    document: &Document,
    asset: &MediaAsset,
    gap: &std::ops::Range<TimeCode>,
    maximum_tiles: u32,
) -> Result<Vec<(std::ops::Range<TimeCode>, TimeCode)>, String> {
    let project_fps = document.fps;
    let source_fps = asset.fps;
    let length = TimeCode(gap.end.0.saturating_sub(gap.start.0));
    let mut tiles: Vec<std::ops::Range<TimeCode>> = Vec::new();
    let mut remaining = length;
    while remaining > TimeCode::ZERO {
        if u32::try_from(tiles.len()).unwrap_or(u32::MAX) >= maximum_tiles {
            let whole = map_source_range_to_project(
                TimeCode::ZERO..asset.duration,
                source_fps,
                project_fps,
            )
            .unwrap_or(asset.duration);
            return Err(format!(
                "gap of {} project frames needs more than maximum_tiles {maximum_tiles} tiles of the {} project frame room-tone asset",
                length.0, whole.0
            ));
        }
        let placed_so_far = tiles.len();
        let (want, source) = kinewright_core::longest_coverable_project_tile(
            asset.duration,
            source_fps,
            project_fps,
            ROOM_TONE_FILL_SAMPLE_RATE,
            remaining,
        )
        .map_err(|error| {
            let reason = room_tone_skip_reason(length, source_fps, project_fps, &error);
            if remaining == length {
                reason
            } else {
                format!(
                    "{reason}; {placed_so_far} tile(s) covered all but its last {} project frame(s)",
                    remaining.0
                )
            }
        })?;
        tiles.push(source);
        remaining = TimeCode(remaining.0.saturating_sub(want.0));
    }
    let mut measured = 0_i64;
    let mut at = gap.start;
    let mut placed = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let fill = room_tone_fill_clip(asset, at, tile.clone());
        let duration = document
            .clip_duration(&fill)
            .map_err(|error| format!("the proposed fill does not measure: {error}"))?;
        measured = measured.saturating_add(duration.0);
        at = TimeCode(at.0.saturating_add(duration.0));
        placed.push((tile, duration));
    }
    if measured != length.0 || at != gap.end {
        return Err(format!(
            "the proposed fill measures {measured} project frames against a gap of {}",
            length.0
        ));
    }
    Ok(placed)
}

/// AU5 §5.3: the clip `AddClip` will build, for rule 97's `clip_duration`
/// assertion. `speed_percent` is 100 because `add_clip` writes 100 and the
/// planner never proposes a retimed fill (R44).
pub(super) fn room_tone_fill_clip(
    asset: &MediaAsset,
    at: TimeCode,
    source: std::ops::Range<TimeCode>,
) -> Clip {
    Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(0),
        asset: asset.id,
        source_range: source,
        content: ClipContent::Media,
        timeline_start: at,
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
    }
}

/// AU5 §5.5 rule 103's per-gap row: `{start, end, tiles, skipped_reason}`.
pub(super) fn room_tone_gap_value(
    gap: &std::ops::Range<TimeCode>,
    tiles: usize,
    skipped_reason: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "start": gap.start.0,
        "end": gap.end.0,
        "tiles": tiles,
        "skipped_reason": skipped_reason,
    })
}

/// AU5 §5.6 rule 105: the default maximum attenuation the repair chain asks
/// `audio_denoise` for, in tenth dB.
pub(super) const DEFAULT_REPAIR_REDUCTION_TENTH_DB: i32 = 120;
/// AU5 §5.6 rule 105: the default gate the measured SNR gain must clear, in
/// hundredths of a dB. 100 is 1.0 dB — deliberately modest, because the
/// percentile floor biases the measurement low (rule 21).
pub(super) const DEFAULT_REPAIR_MINIMUM_SNR_GAIN_HUNDREDTHS: i32 = 100;
/// AU5 §5.6 rule 108: the denoiser's declared whole algorithmic delay, in
/// milliseconds.
pub(super) const REPAIR_DENOISE_LOOKAHEAD_MILLISECONDS: i64 = 12;
/// AU5 §5.6 rule 108: how many harmonics above the mains fundamental the hum
/// cascade notches.
pub(super) const REPAIR_HUM_HARMONIC_COUNT: i64 = 3;
/// AU5 §5.6 rule 108: the depth of each hum notch, in tenth dB.
pub(super) const REPAIR_HUM_DEPTH_TENTH_DB: i64 = -300;
/// AU5 §5.6 rule 108: each hum notch's Q, in hundredths.
pub(super) const REPAIR_HUM_NOTCH_Q_HUNDREDTHS: i64 = 1_200;
/// AU5 §5.6 rule 108: the longest flagged span the de-clicker repairs, in
/// milliseconds — the descriptor's own maximum.
pub(super) const REPAIR_DECLICK_MAX_CLICK_MILLISECONDS: i64 = 1;
/// AU5 §5.6 rule 108: the de-click detector's threshold, in tenth dB — the
/// descriptor's neutral.
pub(super) const REPAIR_DECLICK_DETECTOR_THRESHOLD_TENTH_DB: i64 = 240;
/// AU5 §5.6 rule 108: the de-clicker's declared whole algorithmic delay, in
/// milliseconds.
pub(super) const REPAIR_DECLICK_LOOKAHEAD_MILLISECONDS: i64 = 3;
/// AU5 §5.6 rule 105: the mains frequency the hum cascade notches when neither
/// measured excess says otherwise.
pub(super) const REPAIR_DEFAULT_HUM_FUNDAMENTAL_HERTZ: i64 = 50;
/// AU5 §5.6 rule 105: the other mains frequency, chosen when its measured
/// excess is the larger of the two.
///
/// Named for the same reason its twin is (F8): it is as much a default as 50 —
/// the value an unarmed caller gets on 60 Hz material — and it is also the
/// other half of `hum_fundamental_hertz`' domain, which
/// `dialogue_repair_settings` validates against both consts rather than against
/// two bare literals.
pub(super) const REPAIR_ALTERNATE_HUM_FUNDAMENTAL_HERTZ: i64 = 60;
/// AU5 §5.6 rule 108: what the whole repair prefix declares, in milliseconds —
/// 12 of denoise plus 3 of de-click, hum declaring none. Rule 112 leaves
/// exactly 5 for `plan_audio_normalization`'s true-peak limiter, which is what
/// makes the two planners fit the 20 ms budget in either order.
pub(super) const REPAIR_CHAIN_DECLARED_MILLISECONDS: i64 = 15;
/// AU5 §5.6 rule 107: the shortest silence a noise profile can be learned
/// over, in milliseconds.
///
/// Media keeps `NOISE_PROFILE_MINIMUM_FRAMES` (22,528 sample frames) private,
/// exactly as it keeps its `AUDIO_RATE` private, so the agent restates the
/// duration here on [`MIX_MEASUREMENT_SAMPLE_RATE`]'s precedent and derives the
/// project-frame minimum from the sample-frame count rather than from the
/// rounded millisecond figure: 22,528 / 48,000 is 469.33 ms, and 469 ms of
/// audio would be sixteen sample frames short of what the profile refuses on.
pub(super) const PLAN_REPAIR_MINIMUM_LEARN_MILLISECONDS: u32 = 469;
/// AU5 §5.6 rule 107 / §3.7: `NOISE_PROFILE_MINIMUM_FRAMES`, restated.
pub(super) const PLAN_REPAIR_MINIMUM_LEARN_SAMPLE_FRAMES: u64 = 22_528;

/// AU5 §2.4 rule 21 / §5.6 rule 106: the direction of the percentile floor's
/// bias, in one sentence, spelled once and used by every refusal that quotes a
/// measured SNR.
///
/// A planner that refuses without saying which way the measurement leans sends
/// a caller looking for a repair bug that is really a material property.
pub(super) const REPAIR_PERCENTILE_BIAS_SENTENCE: &str = "The floor this is measured against is the \
10th-percentile 10 ms window and the signal the 90th, not a detected silence, so continuous \
speech reads a HIGHER floor and therefore a LOWER gain than the same repair would show on \
material that carries real room tone: measure a range that contains some, or lower \
minimum_snr_gain_db_hundredths deliberately.";

/// AU5 §5.6: whether one effect name is one of AU5's three repair nodes.
///
/// Rule 111 reads it to decide whether `plan_audio_normalization` may extend a
/// bus rather than refuse it, and rule 109 reads it to find a repair prefix
/// already on the bus.
pub(super) fn is_au5_repair_node(name: &str) -> bool {
    matches!(
        name,
        "audio_denoise" | "audio_hum_removal" | "audio_declick"
    )
}

/// AU5 §5.6 rule 107: [`PLAN_REPAIR_MINIMUM_LEARN_SAMPLE_FRAMES`] in project
/// frames, rounded up so a span that just clears it really does hold a whole
/// profile window. At 30 fps this is 15 frames, 500 ms.
pub(super) fn repair_minimum_learn_project_frames(fps: kinewright_core::Rational) -> i64 {
    let numerator = u128::from(PLAN_REPAIR_MINIMUM_LEARN_SAMPLE_FRAMES)
        .saturating_mul(u128::from(fps.numerator()));
    let denominator =
        u128::from(MIX_MEASUREMENT_SAMPLE_RATE).saturating_mul(u128::from(fps.denominator()));
    i64::try_from(numerator.div_ceil(denominator)).unwrap_or(i64::MAX)
}

/// AU5 §5.6: the validated, defaulted `plan_dialogue_repair` request.
#[derive(Debug)]
pub(super) struct DialogueRepairSettings {
    pub(super) tracks: Vec<TrackId>,
    pub(super) range: Option<std::ops::Range<TimeCode>>,
    pub(super) denoise: bool,
    pub(super) hum: bool,
    pub(super) declick: bool,
    pub(super) reduction_tenth_db: i32,
    pub(super) hum_fundamental_hertz: Option<i64>,
    pub(super) minimum_snr_gain_db_hundredths: i32,
}

/// AU5 §5.6 rule 105: validate and default one `plan_dialogue_repair` request.
pub(super) fn dialogue_repair_settings(
    document: &Document,
    args: &DialogueRepairPlanArgs,
) -> Result<DialogueRepairSettings, String> {
    if args.tracks.is_empty() {
        return Err("tracks must contain at least one audio track".to_owned());
    }
    let unique = args.tracks.iter().copied().collect::<BTreeSet<_>>();
    if unique.len() != args.tracks.len() {
        return Err("tracks must not contain duplicates".to_owned());
    }
    for track in &unique {
        let candidate = document
            .tracks
            .iter()
            .find(|candidate| candidate.id == *track)
            .ok_or_else(|| format!("track {track} does not exist"))?;
        if candidate.kind != TrackKind::Audio {
            return Err(format!(
                "track {track} is a {} track; dialogue repair runs on an audio track",
                track_kind_name(candidate.kind)
            ));
        }
    }
    let denoise = args.denoise.unwrap_or(true);
    let hum = args.hum.unwrap_or(true);
    let declick = args.declick.unwrap_or(true);
    if !(denoise || hum || declick) {
        return Err(
            "denoise, hum and declick are all false, so there is no repair chain to build"
                .to_owned(),
        );
    }
    let reduction_tenth_db = args
        .reduction_tenth_db
        .unwrap_or(DEFAULT_REPAIR_REDUCTION_TENTH_DB);
    if !(0..=600).contains(&reduction_tenth_db) {
        return Err("reduction_tenth_db must be in 0..=600".to_owned());
    }
    if let Some(hertz) = args.hum_fundamental_hertz
        && hertz != REPAIR_DEFAULT_HUM_FUNDAMENTAL_HERTZ
        && hertz != REPAIR_ALTERNATE_HUM_FUNDAMENTAL_HERTZ
    {
        return Err(format!(
            "hum_fundamental_hertz must be {REPAIR_DEFAULT_HUM_FUNDAMENTAL_HERTZ} or {REPAIR_ALTERNATE_HUM_FUNDAMENTAL_HERTZ}"
        ));
    }
    let minimum_snr_gain_db_hundredths = args
        .minimum_snr_gain_db_hundredths
        .unwrap_or(DEFAULT_REPAIR_MINIMUM_SNR_GAIN_HUNDREDTHS);
    if minimum_snr_gain_db_hundredths < 0 {
        return Err("minimum_snr_gain_db_hundredths must not be negative".to_owned());
    }
    let range = match &args.range {
        Some(range) => {
            if range.start >= range.end {
                return Err(format!(
                    "range needs start < end; got {}..{}",
                    range.start, range.end
                ));
            }
            Some(range.start..range.end)
        }
        None => None,
    };
    Ok(DialogueRepairSettings {
        tracks: unique.into_iter().collect(),
        range,
        denoise,
        hum,
        declick,
        reduction_tenth_db,
        hum_fundamental_hertz: args.hum_fundamental_hertz,
        minimum_snr_gain_db_hundredths,
    })
}

/// AU5 §5.6: one candidate document carrying `bus`, for a measurement taken
/// before anything is prepared.
pub(super) fn candidate_document(document: &Document, bus: AudioBus) -> Result<Document, String> {
    let mut candidate = document.clone();
    apply_batch(
        &mut candidate,
        std::slice::from_ref(&Operation::UpsertAudioBus { bus }),
    )
    .map_err(|error| error.to_string())?;
    Ok(candidate)
}

/// AU3 §6.3 / AU5 §5.6: the next free audio effect id in one document.
///
/// The master chain is scanned too, for symmetry rather than correctness —
/// effect ids are unique per owner (AU2 N1), so a master effect could never
/// have collided with a bus effect's id. Scanning it means the one place that
/// allocates audio effect ids reads every audio effect the document has, and
/// AU5's repair planner allocating from a second spelling of the same scan is
/// exactly the drift R85 exists to prevent.
pub(super) fn next_audio_effect_id(document: &Document) -> u64 {
    document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .flat_map(|clip| &clip.effects)
        .chain(document.audio_mix.buses.iter().flat_map(|bus| &bus.effects))
        .chain(document.audio_mix.master.effects.iter())
        .map(|effect| effect.id.0)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

/// AU4 §6.1 rule 126: the dialogue tracks' spoken spans, plus the per-clip
/// reason for every dialogue clip that contributed none of them.
pub(super) type DuckingDialogueEvidence = (
    Vec<std::ops::Range<TimeCode>>,
    Vec<(ClipId, TrackId, String)>,
);

/// AU4 §6.1: the validated, defaulted `plan_audio_ducking` request.
#[derive(Debug)]
pub(super) struct DuckingSettings {
    pub(super) music_track: TrackId,
    pub(super) dialogue_tracks: Vec<TrackId>,
    pub(super) depth_tenth_db: i32,
    pub(super) attack_milliseconds: u32,
    pub(super) release_milliseconds: u32,
    pub(super) hold_milliseconds: u32,
    pub(super) attack_frames: i64,
    pub(super) release_frames: i64,
    pub(super) hold_frames: i64,
    /// Rule 124: the stored scalar the curve is keyed relative to.
    pub(super) parked_gain_tenth_db: i32,
    pub(super) ducked_gain_tenth_db: i32,
    pub(super) range: Option<std::ops::Range<TimeCode>>,
}

/// AU4 §6.1 rule 129's `measured` triple.
///
/// Every field is a hundredth, which is the point: rule 129's structured
/// content is integers only.
#[derive(Debug)]
#[allow(clippy::struct_field_names)]
pub(super) struct DuckingMeasurement {
    pub(super) unducked_lufs_hundredths: i32,
    pub(super) ducked_lufs_hundredths: i32,
    pub(super) delta_hundredths: i64,
}

/// AU4 §6.1: `ceil(milliseconds x fps / 1000)` in project frames.
///
/// At 30 fps the rule 126 defaults are 5 (150 ms), 12 (400 ms) and 6 (200 ms).
pub(super) fn milliseconds_to_project_frames(
    milliseconds: u32,
    fps: kinewright_core::Rational,
) -> i64 {
    let numerator = u128::from(milliseconds).saturating_mul(u128::from(fps.numerator()));
    let denominator = 1_000_u128.saturating_mul(u128::from(fps.denominator()));
    i64::try_from(numerator.div_ceil(denominator)).unwrap_or(i64::MAX)
}

/// AU4 §6.1 rule 128.1: one loudness gating block in project frames —
/// 19,200 sample frames at 48 kHz, 400 ms, **12 project frames at 30 fps**.
///
/// It serves `plan_audio_ducking` alone now. AU4 §6.2 rule 131 also read it,
/// until AU5 §3.8 rule 67 / §0 R80 replaced the fade planner's gating-block
/// measurement with a short-window RMS pass.
pub(super) fn gating_block_project_frames(fps: kinewright_core::Rational) -> i64 {
    let numerator = u128::from(kinewright_media::LOUDNESS_GATING_BLOCK_FRAMES)
        .saturating_mul(u128::from(fps.numerator()));
    let denominator =
        u128::from(MIX_MEASUREMENT_SAMPLE_RATE).saturating_mul(u128::from(fps.denominator()));
    i64::try_from(numerator.div_ceil(denominator)).unwrap_or(i64::MAX)
}

pub(super) fn render_track_list(tracks: &[TrackId]) -> String {
    tracks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// AU4 §6.1 rules 124-126: validate and default one ducking request.
pub(super) fn ducking_settings(
    document: &Document,
    args: &AudioDuckingPlanArgs,
) -> Result<DuckingSettings, String> {
    if !document
        .tracks
        .iter()
        .any(|track| track.id == args.music_track)
    {
        return Err(format!("track {} does not exist", args.music_track));
    }
    if args.dialogue_tracks.is_empty() {
        return Err("dialogue_tracks must contain at least one track".to_owned());
    }
    let unique = args
        .dialogue_tracks
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    if unique.len() != args.dialogue_tracks.len() {
        return Err("dialogue_tracks must not contain duplicates".to_owned());
    }
    for track in &unique {
        if !document
            .tracks
            .iter()
            .any(|candidate| candidate.id == *track)
        {
            return Err(format!("track {track} does not exist"));
        }
        if *track == args.music_track {
            return Err(format!(
                "track {track} is both the music track and a dialogue track"
            ));
        }
    }
    let range = match &args.range {
        Some(range) => {
            if range.start < TimeCode::ZERO
                || range.end <= range.start
                || range.end > document.duration
            {
                return Err(format!(
                    "ducking range {}..{} is outside project range 0..{}",
                    range.start.0, range.end.0, document.duration.0
                ));
            }
            Some(range.start..range.end)
        }
        None => None,
    };
    let mix = document.track_mix(args.music_track);
    if mix.gain_curve.is_some() && !args.replace {
        return Err(format!(
            "track {} already carries a gain curve; clear it or pass replace: true",
            args.music_track
        ));
    }
    let depth_tenth_db = args
        .depth_tenth_db
        .unwrap_or(DEFAULT_DUCKING_DEPTH_TENTH_DB);
    if depth_tenth_db >= 0 {
        return Err(format!(
            "depth_tenth_db must be negative; got {depth_tenth_db}"
        ));
    }
    let parked_gain_tenth_db = mix.gain_tenth_db;
    let ducked_gain_tenth_db = parked_gain_tenth_db
        .saturating_add(depth_tenth_db)
        .clamp(TRACK_MIX_GAIN_MIN, TRACK_MIX_GAIN_MAX);
    if ducked_gain_tenth_db == parked_gain_tenth_db {
        return Err(format!(
            "depth_tenth_db {depth_tenth_db} leaves the music at its parked {parked_gain_tenth_db} tenth dB; nothing to duck"
        ));
    }
    let attack_milliseconds = args
        .attack_milliseconds
        .unwrap_or(DEFAULT_DUCKING_ATTACK_MILLISECONDS);
    let release_milliseconds = args
        .release_milliseconds
        .unwrap_or(DEFAULT_DUCKING_RELEASE_MILLISECONDS);
    let hold_milliseconds = args
        .hold_milliseconds
        .unwrap_or(DEFAULT_DUCKING_HOLD_MILLISECONDS);
    Ok(DuckingSettings {
        music_track: args.music_track,
        dialogue_tracks: unique.into_iter().collect(),
        depth_tenth_db,
        attack_milliseconds,
        release_milliseconds,
        hold_milliseconds,
        attack_frames: milliseconds_to_project_frames(attack_milliseconds, document.fps),
        release_frames: milliseconds_to_project_frames(release_milliseconds, document.fps),
        hold_frames: milliseconds_to_project_frames(hold_milliseconds, document.fps),
        parked_gain_tenth_db,
        ducked_gain_tenth_db,
        range,
    })
}

/// Sort and merge half-open project spans, joining touching neighbours.
pub(super) fn merge_project_spans(
    mut spans: Vec<std::ops::Range<TimeCode>>,
) -> Vec<std::ops::Range<TimeCode>> {
    spans.retain(|span| span.start < span.end);
    spans.sort_by_key(|span| (span.start, span.end));
    let mut merged: Vec<std::ops::Range<TimeCode>> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => {
                if span.end > last.end {
                    last.end = span.end;
                }
            }
            _ => merged.push(span),
        }
    }
    merged
}

/// AU4 §6.1 rule 126: every dialogue track's spoken spans, in project frames.
///
/// A clip's spoken spans are the complement of its silent spans inside its own
/// project extent; ready diarized transcript words are unioned on top, so a
/// project that has a transcript but no usable silence analysis still ducks.
pub(super) fn dialogue_spoken_spans(
    document: &Document,
    dialogue: &BTreeSet<TrackId>,
    silences: &[TimelineSilenceSpan],
    words: &[TimelineTranscriptWord],
    no_audio: &BTreeSet<AssetId>,
) -> Vec<std::ops::Range<TimeCode>> {
    let mut spoken = Vec::new();
    for track in document
        .tracks
        .iter()
        .filter(|track| dialogue.contains(&track.id))
    {
        for clip in &track.clips {
            if !document.clip_plays_media(clip)
                || !clip.plays_in_real_time()
                || no_audio.contains(&clip.asset)
            {
                continue;
            }
            let Ok(duration) = document.clip_duration(clip) else {
                continue;
            };
            let Some(end) = clip.timeline_start.checked_add(duration) else {
                continue;
            };
            let silent = merge_project_spans(
                silences
                    .iter()
                    .filter(|span| span.track == track.id && span.clip == clip.id)
                    .map(|span| {
                        span.project_start.max(clip.timeline_start)..span.project_end.min(end)
                    })
                    .collect(),
            );
            let mut cursor = clip.timeline_start;
            for span in silent {
                if span.start > cursor {
                    spoken.push(cursor..span.start);
                }
                cursor = cursor.max(span.end);
            }
            if cursor < end {
                spoken.push(cursor..end);
            }
        }
    }
    for word in words.iter().filter(|word| dialogue.contains(&word.track)) {
        spoken.push(word.project_start..word.project_end);
    }
    merge_project_spans(spoken)
}

/// AU4 §6.1 rule 126: extend each spoken span's end by the hold and merge the
/// overlaps, giving the flat ducked floors `[a, b)`.
///
/// Two held spans merge when they touch *or* when the gap between them is
/// shorter than `attack + release`: the release ramp out of the first window
/// and the attack ramp into the second would otherwise cross inside that gap,
/// putting two un-ducked keys around the second window's start and un-ducking
/// the music in the middle of the next line of dialogue. At the 150/400/200 ms
/// defaults that is every speech gap under 766 ms — the common case in real
/// dialogue — so the merge is the difference between a ride and a stutter.
pub(super) fn ducking_windows(
    spoken: &[std::ops::Range<TimeCode>],
    hold_frames: i64,
    attack_frames: i64,
    release_frames: i64,
    duration: TimeCode,
) -> Vec<std::ops::Range<TimeCode>> {
    let held = merge_project_spans(
        spoken
            .iter()
            .map(|span| {
                span.start..TimeCode(span.end.0.saturating_add(hold_frames).min(duration.0))
            })
            .collect(),
    );
    let ramps = attack_frames.saturating_add(release_frames);
    let mut merged: Vec<std::ops::Range<TimeCode>> = Vec::with_capacity(held.len());
    for span in held {
        match merged.last_mut() {
            Some(last) if span.start.0.saturating_sub(last.end.0) < ramps => {
                if span.end > last.end {
                    last.end = span.end;
                }
            }
            _ => merged.push(span),
        }
    }
    merged
}

/// AU4 §6.1 rule 126: the inclusive frame bounds every emitted key clamps
/// into — `0..=duration - 1`, narrowed to `range` when one was given.
pub(super) fn ducking_key_bounds(
    document: &Document,
    range: Option<&std::ops::Range<TimeCode>>,
) -> std::ops::RangeInclusive<i64> {
    let high = document.duration.0.saturating_sub(1).max(0);
    match range {
        Some(range) => {
            let low = range.start.0.clamp(0, high);
            low..=range.end.0.saturating_sub(1).clamp(low, high)
        }
        None => 0..=high,
    }
}

/// AU4 §6.1 rule 126: four `Linear` keys per merged span at
/// `(a - attack, u) (a, d) (b, d) (b + release, u)`, clamped into `bounds`,
/// deduped last-wins, and validated.
///
/// The one exception to last-wins is the upper bound. A window that reaches
/// the end of the project — or straddles `range.end` — clamps both `(b, d)`
/// and `(b + release, u)` onto `high`, and letting the release key win there
/// would leave the whole final window ramping back *up* to `u` instead of
/// sitting on the floor. The ducked value wins that collision, so the release
/// key is simply not emitted when `b >= high`.
pub(super) fn ducking_curve(
    windows: &[std::ops::Range<TimeCode>],
    parked_gain_tenth_db: i32,
    ducked_gain_tenth_db: i32,
    attack_frames: i64,
    release_frames: i64,
    bounds: std::ops::RangeInclusive<i64>,
) -> Result<AutomationCurve, String> {
    let (low, high) = (*bounds.start(), *bounds.end());
    let mut keyframes = Vec::with_capacity(windows.len().saturating_mul(4));
    for window in windows {
        let release_key = (window.end.0 < high).then(|| {
            (
                window.end.0.saturating_add(release_frames),
                parked_gain_tenth_db,
            )
        });
        for (at, value) in [
            (
                window.start.0.saturating_sub(attack_frames),
                parked_gain_tenth_db,
            ),
            (window.start.0, ducked_gain_tenth_db),
            (window.end.0, ducked_gain_tenth_db),
        ]
        .into_iter()
        .chain(release_key)
        {
            keyframes.push(Keyframe {
                at: TimeCode(at.clamp(low, high)),
                value: i64::from(value),
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            });
        }
    }
    keyframes.sort_by_key(|keyframe| keyframe.at);
    let mut deduped: Vec<Keyframe> = Vec::with_capacity(keyframes.len());
    for keyframe in keyframes {
        match deduped.last_mut() {
            Some(last) if last.at == keyframe.at => *last = keyframe,
            _ => deduped.push(keyframe),
        }
    }
    let curve = AutomationCurve {
        motion: None,
        keyframes: deduped,
    };
    curve
        .validate()
        .map_err(|error| format!("the ducking curve is not valid: {error}"))?;
    Ok(curve)
}

/// AU4 §6.1 rule 128.2: the flat ducked and flat un-ducked spans of the curve
/// that was actually emitted, in project frames.
///
/// A flat span is a consecutive pair of keyframes carrying the same value,
/// plus the head before the first key and the tail after the last one, where
/// an `AutomationCurve` holds its end values. Reading them off the curve —
/// rather than off the merged spans the curve was built from — is what makes
/// rule 128.2's "longest flat ducked/un-ducked window" literal: a key clamped
/// into `bounds` at either end reshapes the curve, and a `windows` array or a
/// measurement taken from the spans would describe a ride that was never
/// committed.
pub(super) fn ducking_flat_spans(
    curve: &AutomationCurve,
    parked_gain_tenth_db: i32,
    ducked_gain_tenth_db: i32,
    duration: TimeCode,
) -> (
    Vec<std::ops::Range<TimeCode>>,
    Vec<std::ops::Range<TimeCode>>,
) {
    fn record(
        flats: &mut Vec<(std::ops::Range<TimeCode>, i64)>,
        span: std::ops::Range<TimeCode>,
        value: i64,
    ) {
        if span.end <= span.start {
            return;
        }
        match flats.last_mut() {
            Some((last, last_value)) if *last_value == value && last.end >= span.start => {
                if span.end > last.end {
                    last.end = span.end;
                }
            }
            _ => flats.push((span, value)),
        }
    }

    let mut flats: Vec<(std::ops::Range<TimeCode>, i64)> = Vec::new();
    if let Some(first) = curve.keyframes.first() {
        record(&mut flats, TimeCode::ZERO..first.at, first.value);
    }
    for pair in curve.keyframes.windows(2) {
        if pair[0].value == pair[1].value {
            record(&mut flats, pair[0].at..pair[1].at, pair[0].value);
        }
    }
    if let Some(last) = curve.keyframes.last() {
        record(&mut flats, last.at..duration, last.value);
    }
    let mut ducked = Vec::new();
    let mut unducked = Vec::new();
    for (span, value) in flats {
        if value == i64::from(ducked_gain_tenth_db) {
            ducked.push(span);
        } else if value == i64::from(parked_gain_tenth_db) {
            unducked.push(span);
        }
    }
    (ducked, unducked)
}

/// AU4 §6.1 rule 128.2: the longest flat ducked window and the longest flat
/// un-ducked window, each at least one gating block long.
pub(super) fn ducking_measurement_windows(
    ducked: &[std::ops::Range<TimeCode>],
    unducked: &[std::ops::Range<TimeCode>],
    gating_frames: i64,
) -> (
    Option<std::ops::Range<TimeCode>>,
    Option<std::ops::Range<TimeCode>>,
) {
    let longest = |candidates: &[std::ops::Range<TimeCode>]| {
        candidates
            .iter()
            .filter(|window| window.end.0.saturating_sub(window.start.0) >= gating_frames)
            .max_by_key(|window| window.end.0.saturating_sub(window.start.0))
            .cloned()
    };
    (longest(ducked), longest(unducked))
}

/// AU4 §6.2: the tracks `plan_clip_fades` walks — the requested ones, or every
/// track in the document.
pub(super) fn clip_fade_tracks(
    document: &Document,
    requested: Option<&[TrackId]>,
) -> Result<BTreeSet<TrackId>, String> {
    let Some(requested) = requested else {
        return Ok(document.tracks.iter().map(|track| track.id).collect());
    };
    if requested.is_empty() {
        return Err("tracks must contain at least one track when it is given".to_owned());
    }
    let unique = requested.iter().copied().collect::<BTreeSet<_>>();
    if unique.len() != requested.len() {
        return Err("tracks must not contain duplicates".to_owned());
    }
    for track in &unique {
        if !document
            .tracks
            .iter()
            .any(|candidate| candidate.id == *track)
        {
            return Err(format!("track {track} does not exist"));
        }
    }
    Ok(unique)
}

/// AU4 §6.2 rule 132: clamp the proposed pair so the two fades never overlap
/// or overrun the clip.
pub(super) fn clamp_fade_pair(
    fade_in: TimeCode,
    fade_out: TimeCode,
    duration: TimeCode,
) -> (TimeCode, TimeCode) {
    let fade_in = TimeCode(fade_in.0.clamp(0, duration.0));
    let fade_out = TimeCode(fade_out.0.clamp(0, duration.0 - fade_in.0));
    (fade_in, fade_out)
}

#[derive(Debug)]
pub(super) struct NormalizationContext {
    pub(super) tracks: Vec<TrackId>,
    pub(super) bus_id: AudioBusId,
    pub(super) first_effect_id: u64,
    /// AU5 §5.7 rule 111: the bus this plan **extends** rather than creates.
    pub(super) extends: Option<ExtendedRepairBus>,
}

/// AU5 §5.7 rule 111: every [`AudioBus`] field except `effects`, carried off
/// an existing repair bus so `normalization_bus` can rebuild it without
/// resetting anything.
///
/// Enumerating the fields is deliberate (R35): `normalization_bus` builds a
/// whole fresh `AudioBus` and used to write `gain_tenth_db: 0`, so a field left
/// off this list is a field silently reset — and because `gain_tenth_db` is
/// `skip_serializing_if = "i32_is_zero"`, the reset would be invisible in the
/// golden too.
#[derive(Debug, Clone)]
pub(super) struct ExtendedRepairBus {
    /// The bus this plan rewrites. Carried rather than re-found (F9): the id is
    /// already in hand where this struct is built, and re-finding it with a
    /// loop-invariant predicate made the answer depend on two `find` calls
    /// agreeing about first-match order.
    pub(super) id: AudioBusId,
    pub(super) name: String,
    pub(super) tracks: Vec<TrackId>,
    pub(super) gain_tenth_db: i32,
    pub(super) gain_curve: Option<AutomationCurve>,
    pub(super) ducking_sidechain_tracks: Vec<TrackId>,
    /// The repair prefix rule 112 appends the delivery processing after.
    pub(super) prefix: Vec<Effect>,
}

pub(super) fn normalization_context(
    document: &Document,
    args: &AudioNormalizationPlanArgs,
) -> Result<NormalizationContext, String> {
    if args.track_ids.is_empty() {
        return Err("track_ids must contain at least one audio source track".to_owned());
    }
    let tracks = args.track_ids.iter().copied().collect::<BTreeSet<_>>();
    if tracks.len() != args.track_ids.len() {
        return Err("track_ids must not contain duplicates".to_owned());
    }
    for track in &tracks {
        let candidate = document
            .tracks
            .iter()
            .find(|candidate| candidate.id == *track)
            .ok_or_else(|| format!("track {track} does not exist"))?;
        if candidate.clips.is_empty() {
            return Err(format!("track {track} contains no audio source clips"));
        }
    }
    // AU5 §5.7 rule 111: one relaxation, and only one.
    let mut extends = None;
    if let Some(bus) = document
        .audio_mix
        .buses
        .iter()
        .find(|bus| bus.tracks.iter().any(|track| tracks.contains(track)))
    {
        if bus_is_au5_repair_prefix(bus, &tracks) {
            extends = Some(ExtendedRepairBus {
                id: bus.id,
                name: bus.name.clone(),
                tracks: bus.tracks.clone(),
                gain_tenth_db: bus.gain_tenth_db,
                gain_curve: bus.gain_curve.clone(),
                ducking_sidechain_tracks: bus.ducking_sidechain_tracks.clone(),
                prefix: bus.effects.clone(),
            });
        } else {
            return Err(format!(
                "track selection already intersects audio bus {} ({}); remove or deliberately revise that mix before normalizing",
                bus.id, bus.name
            ));
        }
    }
    if !(-2_400..=-900).contains(&args.target_lufs_hundredths) {
        return Err("target_lufs_hundredths must be in -2400..=-900".to_owned());
    }
    if !(-300..=0).contains(&args.maximum_sample_peak_dbfs_hundredths) {
        return Err("maximum_sample_peak_dbfs_hundredths must be in -300..=0".to_owned());
    }
    if !(25..=300).contains(&args.tolerance_hundredths) {
        return Err("tolerance_hundredths must be in 25..=300".to_owned());
    }
    let bus_id = extends
        .as_ref()
        .map_or_else(|| document.audio_mix.next_bus_id(), |bus| bus.id);
    let first_effect_id = next_audio_effect_id(document);
    Ok(NormalizationContext {
        tracks: tracks.into_iter().collect(),
        bus_id,
        first_effect_id,
        extends,
    })
}

/// AU5 §5.7 rule 111: whether one intersecting bus is a repair prefix this
/// plan may extend.
///
/// **Non-empty and every effect a repair node.** A bus with no effects at all
/// is an editor's routing decision that carries no repair, so it keeps the
/// refusal it always had; the relaxation exists so a *repaired* dialogue bus
/// can be normalized, and widening it to a bus that was never repaired would
/// silently rename and reprocess a submix nobody asked this plan to touch
/// (AU5 §0 R110).
pub(super) fn bus_is_au5_repair_prefix(bus: &AudioBus, requested: &BTreeSet<TrackId>) -> bool {
    !bus.effects.is_empty()
        && bus
            .effects
            .iter()
            .all(|effect| is_au5_repair_node(&effect.name))
        && bus.tracks.iter().copied().collect::<BTreeSet<_>>() == *requested
}

pub(super) fn verified_normalization_operation(
    analysis: &dyn Analysis,
    document: &Document,
    args: &AudioNormalizationPlanArgs,
    context: &NormalizationContext,
    current: AudioLoudness,
) -> Result<(Operation, AudioLoudness), String> {
    let current_lufs = current.integrated_lufs_hundredths.ok_or_else(|| {
        "timeline audio is silent; normalization cannot infer a programme level".to_owned()
    })?;
    let current_peak = current
        .sample_peak_dbfs_hundredths
        .ok_or_else(|| "timeline audio has no measurable sample peak".to_owned())?;
    let mut requested_gain = args.target_lufs_hundredths.saturating_sub(current_lufs);
    let mut final_operation = None;
    let mut predicted = current;
    for _ in 0..4 {
        let processing_ceiling = args
            .maximum_sample_peak_dbfs_hundredths
            .saturating_sub(LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS);
        let bus = normalization_bus(
            context.bus_id,
            context.first_effect_id,
            context.tracks.clone(),
            requested_gain,
            current_peak,
            processing_ceiling,
            context.extends.as_ref(),
        )?;
        let operation = Operation::UpsertAudioBus { bus };
        let mut candidate = document.clone();
        apply_batch(&mut candidate, std::slice::from_ref(&operation))
            .map_err(|error| format!("normalization processing is not applicable: {error}"))?;
        predicted = analysis
            .timeline_loudness(&candidate)
            .map_err(|error| format!("could not verify normalized timeline audio: {error}"))?;
        let predicted_lufs = predicted
            .integrated_lufs_hundredths
            .ok_or_else(|| "normalization unexpectedly produced silent output".to_owned())?;
        final_operation = Some(operation);
        let correction = args.target_lufs_hundredths.saturating_sub(predicted_lufs);
        if correction.unsigned_abs() <= u32::from(args.tolerance_hundredths) {
            break;
        }
        requested_gain = requested_gain.saturating_add(correction);
    }
    let predicted_lufs = predicted
        .integrated_lufs_hundredths
        .ok_or_else(|| "normalized loudness measurement disappeared".to_owned())?;
    let predicted_peak = predicted
        .sample_peak_dbfs_hundredths
        .ok_or_else(|| "normalized peak measurement disappeared".to_owned())?;
    if predicted_lufs.abs_diff(args.target_lufs_hundredths) > u32::from(args.tolerance_hundredths)
        || predicted_peak > args.maximum_sample_peak_dbfs_hundredths
    {
        return Err(format!(
            "normalization could not satisfy the delivery contract: predicted_lufs_hundredths={predicted_lufs}, predicted_peak_dbfs_hundredths={predicted_peak}"
        ));
    }
    Ok((
        final_operation.expect("normalization produced an operation"),
        predicted,
    ))
}

pub(super) fn round_hundredths_to_tenths(value: i32) -> i64 {
    i64::from(if value >= 0 {
        value.saturating_add(5) / 10
    } else {
        value.saturating_sub(5) / 10
    })
}

pub(super) fn static_audio_effect(id: EffectId, name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        enabled: true,
        enabled_curve: None,
        id,
        name: name.to_owned(),
        parameters: parameters
            .iter()
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
    }
}

/// AU3 §6.3, as amended by AU5 §5.7 rule 112: the delivery bus.
///
/// `extends` is the AU5 repair prefix rule 111 found on an existing bus. The
/// delivery processing is **appended** after it rather than started from an
/// empty `Vec`, the bus keeps its existing name rather than being renamed to
/// "Delivery normalization", and every other `AudioBus` field rides across —
/// so the prefix rides all four convergence iterations of
/// `verified_normalization_operation` and the loudness converged on is the
/// **repaired** loudness. The chain still ends in `audio_true_peak_limiter` at
/// 5 ms, which is what makes 15 + 5 = 20 exactly the budget.
pub(super) fn normalization_bus(
    bus_id: AudioBusId,
    first_effect_id: u64,
    tracks: Vec<TrackId>,
    gain_hundredths: i32,
    measured_peak_hundredths: i32,
    ceiling_hundredths: i32,
    extends: Option<&ExtendedRepairBus>,
) -> Result<AudioBus, String> {
    if !(kinewright_media::NORMALIZATION_MINIMUM_GAIN_HUNDREDTHS
        ..=kinewright_media::NORMALIZATION_MAXIMUM_GAIN_HUNDREDTHS)
        .contains(&gain_hundredths)
    {
        return Err(format!(
            "required normalization gain {gain_hundredths} hundredths dB exceeds the supported {}..={} range",
            kinewright_media::NORMALIZATION_MINIMUM_GAIN_HUNDREDTHS,
            kinewright_media::NORMALIZATION_MAXIMUM_GAIN_HUNDREDTHS
        ));
    }
    let mut effects = extends.map_or_else(Vec::new, |bus| bus.prefix.clone());
    let mut next_effect_id = first_effect_id;
    if gain_hundredths >= 0 {
        let makeup_hundredths = gain_hundredths.min(2_400);
        let post_gain_hundredths = gain_hundredths.saturating_sub(makeup_hundredths);
        let compression_required =
            measured_peak_hundredths.saturating_add(gain_hundredths) > ceiling_hundredths;
        let (threshold_tenth_db, ratio_hundredths) = if compression_required {
            let numerator = i64::from(ceiling_hundredths)
                .saturating_sub(i64::from(gain_hundredths))
                .saturating_sub(i64::from(measured_peak_hundredths).div_euclid(4));
            let threshold_hundredths = numerator.saturating_mul(4).div_euclid(3).clamp(-6_000, 0);
            (threshold_hundredths.div_euclid(10), 400)
        } else {
            (0, 100)
        };
        effects.push(static_audio_effect(
            EffectId(next_effect_id),
            "audio_compressor",
            &[
                ("threshold_tenth_db", threshold_tenth_db),
                ("ratio_hundredths", ratio_hundredths),
                ("attack_milliseconds", 5),
                ("release_milliseconds", 200),
                (
                    "makeup_gain_tenth_db",
                    round_hundredths_to_tenths(makeup_hundredths),
                ),
            ],
        ));
        next_effect_id = next_effect_id.saturating_add(1);
        if post_gain_hundredths > 0 {
            effects.push(static_audio_effect(
                EffectId(next_effect_id),
                "audio_gain",
                &[(
                    "gain_tenth_db",
                    round_hundredths_to_tenths(post_gain_hundredths),
                )],
            ));
            next_effect_id = next_effect_id.saturating_add(1);
        }
    } else {
        effects.push(static_audio_effect(
            EffectId(next_effect_id),
            "audio_gain",
            &[("gain_tenth_db", round_hundredths_to_tenths(gain_hundredths))],
        ));
        next_effect_id = next_effect_id.saturating_add(1);
    }
    effects.push(static_audio_effect(
        EffectId(next_effect_id),
        "audio_true_peak_limiter",
        &[
            (
                "ceiling_tenth_db",
                i64::from(ceiling_hundredths).div_euclid(10),
            ),
            ("lookahead_milliseconds", 5),
            ("release_milliseconds", 50),
            ("true_peak", 1),
        ],
    ));
    Ok(AudioBus {
        id: bus_id,
        name: extends.map_or_else(
            || "Delivery normalization".to_owned(),
            |bus| bus.name.clone(),
        ),
        tracks: extends.map_or(tracks, |bus| bus.tracks.clone()),
        gain_tenth_db: extends.map_or(0, |bus| bus.gain_tenth_db),
        effects,
        ducking_sidechain_tracks: extends
            .map_or_else(Vec::new, |bus| bus.ducking_sidechain_tracks.clone()),
        gain_curve: extends.and_then(|bus| bus.gain_curve.clone()),
    })
}

/// AU5 §5.8: the sample rate and channel count every room-tone capture is
/// decoded at, restated from `kinewright_media`'s own store constants so the
/// agent cannot ask for a rate the store will not accept.
pub(super) const ROOM_TONE_CAPTURE_SAMPLE_RATE: u32 = kinewright_media::ROOM_TONE_SAMPLE_RATE;
/// AU5 §5.8: see [`ROOM_TONE_CAPTURE_SAMPLE_RATE`].
pub(super) const ROOM_TONE_CAPTURE_CHANNELS: u16 = kinewright_media::ROOM_TONE_CHANNELS;

/// AU5 §5.8: one captured room tone's published summary, used by **both**
/// `capture_room_tone` branches so the payload shape does not depend on whether
/// the capture was applied or reused (F2).
pub(super) fn room_tone_asset_summary(
    asset: &MediaAsset,
    capture: &kinewright_media::RoomToneCapture,
    store_root: &Path,
) -> serde_json::Value {
    serde_json::json!({
        "asset_id": asset.id,
        "name": asset.name,
        "sha256": capture.sha256,
        "store_path": capture.path,
        "store_root": store_root,
        "byte_len": capture.byte_len,
        "frames": capture.frames.0,
        "fps": format!("{}/{}", asset.fps.numerator(), asset.fps.denominator()),
        "sample_frames": capture.sample_frames,
        "milliseconds": capture.milliseconds,
    })
}

/// AU5 §5.8 / F10: how long one requested source range is, in milliseconds,
/// rounded **down**.
///
/// Rounding down is what keeps this an early bound rather than a second
/// authority: the store measures the same range in sample frames and stays the
/// one that refuses, so this arm may only reject ranges the store would reject
/// too.
pub(super) fn capture_range_milliseconds(
    from: TimeCode,
    to: TimeCode,
    fps: kinewright_core::Rational,
) -> u64 {
    let frames = u128::try_from(to.0.saturating_sub(from.0)).unwrap_or_default();
    let numerator = frames
        .saturating_mul(1_000)
        .saturating_mul(u128::from(fps.denominator()));
    u64::try_from(numerator / u128::from(fps.numerator())).unwrap_or(u64::MAX)
}

/// [`lut_tool_error`] bound to `capture_room_tone`.
///
/// AU5 §5.8 rule 114 puts the capture on `import_lut_asset`'s **exact** shape,
/// which includes its structured-rejection envelope: a caller that already
/// pattern-matches `code`/`message`/`details`/`applied` on one tool needs to
/// learn nothing new for the other.
pub(super) fn room_tone_capture_error(
    code: &str,
    message: &str,
    details: &serde_json::Value,
) -> CallToolResult {
    lut_tool_error("capture_room_tone", code, message, details)
}

/// One `RoomToneStoreError` rendered into `capture_room_tone`'s envelope.
///
/// `IN1b` §6.2 rule 4: the code is [`media_refusal_code`]'s answer, read off
/// `MediaError::Store`'s typed `code` field, not this function's own reading of
/// the rendered sentence. `RoomToneStoreError` renders
/// `"<code>: <detail>; observed=<v>; allowed=<v>"`, which is `LutStoreError`'s
/// own spelling, so the two share [`lut_error_detail`] and [`lut_error_field`]
/// for the trailing keys rather than growing a second reader for one format.
///
/// **`field` and `recovery_action` are `capture_room_tone`'s tool-level
/// envelope and are deliberately not derived from the code.** Every body this
/// function builds says `source_end_frame` and the room-tone recovery sentence,
/// which is right for the ten `RoomToneStoreErrorCode` refusals this path
/// actually carries and wrong for any other typed `MediaError` that reached it:
/// such a caller would be served a field that is not its own. Sourcing `field`
/// from `IncidentCode::field()` is outside `IN1b` §14 row D and belongs with the
/// agent-crate refusal migration of §13 D-B1.
pub(super) fn room_tone_store_error_result(error: &kinewright_core::MediaError) -> CallToolResult {
    let rendered = error.to_string();
    let (code, remainder) = media_refusal_code(error, &rendered, "room_tone_capture_failed");
    room_tone_capture_error(
        code,
        lut_error_detail(remainder),
        &serde_json::json!({
            "field": "source_end_frame",
            "observed": lut_error_field(remainder, "observed"),
            "allowed": lut_error_field(remainder, "allowed"),
            "recovery_action": "Capture between 500 ms and 60 s of room tone into a writable project directory, then resend at the current timeline_revision.",
            "message": rendered,
        }),
    )
}
