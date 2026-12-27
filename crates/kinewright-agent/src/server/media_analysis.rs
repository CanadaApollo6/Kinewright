//! Media inspection, search, analysis status/requests, and dialogue/beat/music/multicam planners.

use super::{
    AnalysisKind, Arc, AssetId, AssetSilences, AssetTranscript, AudioLevelsArgs, AudioSpectrumArgs,
    BTreeMap, BTreeSet, BeatMontagePlanArgs, BeatMontageSelect, BeatPacingPlanArgs, BeatStatus,
    CallToolResult, DialogueAssemblyPlanArgs, Document, KinewrightMcp,
    MUSIC_STRUCTURE_DEFAULT_METER_BEATS, MUSIC_STRUCTURE_DEFAULT_PHRASE_BARS, McpError, MediaAsset,
    MediaSearchArgs, MixLevelRequest, MixSpectrumPoint, MixSpectrumRequest, MusicFitPlanArgs,
    MusicStructureArgs, Operation, PreparedEditPlan, SceneStatus, SilenceStatus, SourceInfoArgs,
    SpeakerMulticamPlanArgs, SpeakerMulticamSettings, TimeCode, TimelineBeat,
    TimelineBeatAnalysisState, TimelineRevision, TimelineSceneChange, TimelineSilenceSpan,
    TrackKind, TranscriptPageArgs, TranscriptRangeArgs, TranscriptStatus, beat_montage_plan,
    beat_montage_plan_near_anchors_with_report, beat_montage_plan_with_anchors, beat_pacing_plan,
    confidence_to_basis_points, error_structured, error_text, is_filler_word,
    map_source_range_to_project, music_fit_plan_with_end_anchor, music_structure_analysis,
    percentage_to_basis_points, plan_confirmation_description, plan_speaker_multicam,
    render_asset_scene_changes, render_asset_silences, render_asset_transcript,
    render_optional_hundredths, render_timeline_scene_changes, render_timeline_silences,
    render_transcript_page, success_structured, success_text, track_kind_name,
    validate_beat_montage_plan_cadence, validated_timeline_range,
};
use std::{fmt::Write as _, ops::Range};

impl KinewrightMcp {
    #[allow(clippy::too_many_lines)]
    pub(super) fn source_info(&self, args: &SourceInfoArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(asset) = document.asset(args.asset_id) else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.asset_id
            )));
        };
        let source_in = args.source_in.unwrap_or(TimeCode::ZERO);
        let source_out = args.source_out.unwrap_or(asset.duration);
        if source_in < TimeCode::ZERO || source_out > asset.duration || source_out <= source_in {
            return Ok(error_text(format!(
                "source monitor range {source_in}..{source_out} is outside asset {} range 0..{}",
                asset.id, asset.duration
            )));
        }

        let transcript = match self.analysis.transcript_status(asset) {
            TranscriptStatus::Ready(transcript) => Some(transcript),
            _ => None,
        };
        let words = transcript
            .as_ref()
            .map(|transcript| {
                transcript
                    .words
                    .iter()
                    .filter(|word| word.source_end > source_in && word.source_start < source_out)
                    .map(|word| {
                        serde_json::json!({
                            "text": word.text,
                            "speaker": word.speaker,
                            "source_start": word.source_start.0,
                            "source_end": word.source_end.0,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let speakers = transcript
            .as_ref()
            .into_iter()
            .flat_map(|transcript| &transcript.words)
            .filter(|word| word.source_end > source_in && word.source_start < source_out)
            .filter_map(|word| word.speaker.as_deref())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let scenes = match self.analysis.scene_status(asset) {
            SceneStatus::Ready(scenes) => scenes
                .changes
                .iter()
                .filter(|change| {
                    change.source_frame >= source_in && change.source_frame < source_out
                })
                .map(|change| {
                    serde_json::json!({
                        "source_frame": change.source_frame.0,
                        "confidence_basis_points": change.confidence_basis_points,
                    })
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let beats = match self.analysis.beat_status(asset) {
            BeatStatus::Ready(beats) => beats
                .beats
                .iter()
                .filter(|beat| beat.source_frame >= source_in && beat.source_frame < source_out)
                .map(|beat| {
                    serde_json::json!({
                        "source_frame": beat.source_frame.0,
                        "strength_basis_points": beat.strength_basis_points,
                    })
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let availability = self.analysis.media_availability(asset);
        let destinations = serde_json::json!({
            "video": document
                .tracks
                .iter()
                .filter(|track| {
                    track.kind == TrackKind::Video && asset.kind.supports(TrackKind::Video)
                })
                .map(|track| {
                    serde_json::json!({
                        "track_id": track.id.0,
                        "kind": track.kind,
                        "sync_lock": track.sync_lock,
                    })
                })
                .collect::<Vec<_>>(),
            "audio": document
                .tracks
                .iter()
                .filter(|track| {
                    track.kind == TrackKind::Audio && asset.kind.supports(TrackKind::Audio)
                })
                .map(|track| {
                    serde_json::json!({
                        "track_id": track.id.0,
                        "kind": track.kind,
                        "sync_lock": track.sync_lock,
                    })
                })
                .collect::<Vec<_>>(),
        });
        let value = serde_json::json!({
            "timeline_revision": revision.0,
            "asset": {
                "id": asset.id.0,
                "name": asset.name,
                "path": asset.path,
                "kind": asset.kind,
                "duration": asset.duration.0,
                "fps": {
                    "numerator": asset.fps.numerator(),
                    "denominator": asset.fps.denominator(),
                },
                "resolution": asset.resolution,
                "color_description": asset.color_description,
                "persisted_fingerprint": asset.source_fingerprint,
                "availability": availability,
            },
            "source_monitor": {
                "source_in": source_in.0,
                "source_out": source_out.0,
                "duration": source_out.0 - source_in.0,
                "in_marked": args.source_in.is_some(),
                "out_marked": args.source_out.is_some(),
            },
            "destinations": destinations,
            "speakers": speakers,
            "words": words,
            "scene_changes": scenes,
            "beats": beats,
            "analysis_jobs": self.analysis.analysis_jobs(asset),
        });
        Ok(success_structured(
            format!(
                "source asset={} range={}..{} words={} scenes={} beats={}\n{}",
                asset.id,
                source_in,
                source_out,
                value["words"].as_array().map_or(0, Vec::len),
                value["scene_changes"].as_array().map_or(0, Vec::len),
                value["beats"].as_array().map_or(0, Vec::len),
                value
            ),
            value,
        ))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn search_media(&self, args: &MediaSearchArgs) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let query = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .map(str::to_lowercase);
        let speaker = args
            .speaker
            .as_deref()
            .map(str::trim)
            .filter(|speaker| !speaker.is_empty())
            .map(str::to_lowercase);
        let limit = args.limit.unwrap_or(25).clamp(1, 100);
        let mut matches = Vec::new();

        for asset in &document.media_pool {
            if args.kind.is_some_and(|kind| kind != asset.kind)
                || args
                    .min_width
                    .is_some_and(|minimum| asset.resolution.is_none_or(|value| value.0 < minimum))
                || args
                    .min_height
                    .is_some_and(|minimum| asset.resolution.is_none_or(|value| value.1 < minimum))
                || args
                    .min_duration_frames
                    .is_some_and(|minimum| asset.duration < minimum)
            {
                continue;
            }

            let transcript = match self.analysis.transcript_status(asset) {
                TranscriptStatus::Ready(transcript) => Some(transcript),
                _ => None,
            };
            if args
                .has_transcript
                .is_some_and(|required| required != transcript.is_some())
            {
                continue;
            }
            let scene_count = match self.analysis.scene_status(asset) {
                SceneStatus::Ready(scenes) => scenes.changes.len(),
                _ => 0,
            };
            if args
                .min_scene_count
                .is_some_and(|minimum| scene_count < minimum)
            {
                continue;
            }
            let beat_count = match self.analysis.beat_status(asset) {
                BeatStatus::Ready(beats) => beats.beats.len(),
                _ => 0,
            };
            if args
                .min_beat_count
                .is_some_and(|minimum| beat_count < minimum)
            {
                continue;
            }

            let speaker_labels = transcript
                .as_ref()
                .into_iter()
                .flat_map(|transcript| &transcript.words)
                .filter_map(|word| word.speaker.as_deref())
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            if let Some(speaker) = speaker.as_deref()
                && !speaker_labels
                    .iter()
                    .any(|label| label.to_lowercase() == speaker)
            {
                continue;
            }

            let name_match = query.as_ref().is_some_and(|query| {
                asset.name.to_lowercase().contains(query)
                    || asset.path.to_string_lossy().to_lowercase().contains(query)
            });
            let matching_words = transcript
                .as_ref()
                .into_iter()
                .flat_map(|transcript| &transcript.words)
                .filter(|word| {
                    query.as_ref().is_some_and(|query| {
                        transcript_word_matches(&word.text, query)
                            || word
                                .speaker
                                .as_ref()
                                .is_some_and(|speaker| speaker.to_lowercase().contains(query))
                    })
                })
                .collect::<Vec<_>>();
            if query.is_some() && !name_match && matching_words.is_empty() {
                continue;
            }
            let score = usize::from(name_match) * 100 + matching_words.len().min(99);
            let word_matches = matching_words
                .into_iter()
                .take(12)
                .map(|word| {
                    serde_json::json!({
                        "text": word.text,
                        "speaker": word.speaker,
                        "source_start": word.source_start.0,
                        "source_end": word.source_end.0,
                    })
                })
                .collect::<Vec<_>>();
            matches.push((
                score,
                asset.id,
                serde_json::json!({
                    "asset_id": asset.id.0,
                    "name": asset.name,
                    "path": asset.path,
                    "kind": asset.kind,
                    "duration": asset.duration.0,
                    "fps": {
                        "numerator": asset.fps.numerator(),
                        "denominator": asset.fps.denominator(),
                    },
                    "resolution": asset.resolution,
                    "score": score,
                    "word_matches": word_matches,
                    "speakers": speaker_labels,
                    "scene_count": scene_count,
                    "beat_count": beat_count,
                    "analysis_jobs": self.analysis.analysis_jobs(asset),
                }),
            ));
        }
        matches.sort_by_key(|(score, asset, _)| (std::cmp::Reverse(*score), *asset));
        let total_matches = matches.len();
        let hits = matches
            .into_iter()
            .take(limit)
            .map(|(_, _, hit)| hit)
            .collect::<Vec<_>>();
        let value = serde_json::json!({
            "query": args.query,
            "speaker": args.speaker,
            "total_matches": total_matches,
            "returned": hits.len(),
            "hits": hits,
        });
        Ok(success_structured(
            format!(
                "media search matched {} asset(s), returned {}\n{}",
                total_matches, value["returned"], value
            ),
            value,
        ))
    }

    pub(super) fn asset_transcripts(
        &self,
        asset_ids: &[AssetId],
        page: TranscriptPageArgs,
    ) -> Result<CallToolResult, McpError> {
        if asset_ids.is_empty() || asset_ids.len() > 32 {
            return Ok(error_text("get_transcripts requires 1..=32 asset_ids"));
        }
        let unique = asset_ids.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() != asset_ids.len() {
            return Ok(error_text("get_transcripts asset_ids must be unique"));
        }
        let range = page.source_range.map(|range| range.start..range.end);
        if range
            .as_ref()
            .is_some_and(|range| range.start < TimeCode::ZERO || range.end <= range.start)
        {
            return Ok(error_text(
                "source_range must be non-empty and non-negative",
            ));
        }
        let document = self.document()?;
        let mut statuses = Vec::with_capacity(asset_ids.len());
        for asset_id in asset_ids {
            let Some(asset) = document.asset(*asset_id) else {
                return Ok(error_text(format!("asset {asset_id} does not exist")));
            };
            let mut status = self.analysis.transcript_status(asset);
            if status == TranscriptStatus::NotRequested {
                self.analysis.request_transcription(asset.clone());
                status = self.analysis.transcript_status(asset);
            }
            statuses.push((*asset_id, status));
        }
        Ok(
            match render_transcript_page(&statuses, range.as_ref(), page.cursor) {
                Ok((text, Some(next))) => {
                    success_structured(text, serde_json::json!({ "next_cursor": next }))
                }
                Ok((text, None)) => success_text(text),
                Err(error) => error_text(error),
            },
        )
    }

    pub(super) fn asset_silences(
        &self,
        asset_id: AssetId,
        requested_minimum: Option<TimeCode>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id) else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let minimum = requested_minimum.unwrap_or(TimeCode(DEFAULT_MINIMUM_SILENCE_FRAMES));
        if minimum <= TimeCode::ZERO {
            return Ok(error_text("min_duration_frames must be positive"));
        }
        let mut status = self.analysis.silence_status(asset);
        if status == SilenceStatus::NotRequested {
            self.analysis.request_silence_detection(asset.clone());
            status = self.analysis.silence_status(asset);
        }
        let transcript = match self.analysis.transcript_status(asset) {
            TranscriptStatus::Ready(transcript) => Some(transcript),
            _ => None,
        };
        Ok(success_text(render_asset_silences(
            asset_id,
            &status,
            minimum,
            transcript.as_deref(),
        )))
    }

    pub(super) fn asset_scene_changes(
        &self,
        asset_id: AssetId,
        requested_minimum: Option<f64>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id) else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let minimum = match requested_minimum {
            Some(value) => match confidence_to_basis_points(value) {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS,
        };
        let mut status = self.analysis.scene_status(asset);
        if status == SceneStatus::NotRequested {
            self.analysis.request_scene_detection(asset.clone());
            status = self.analysis.scene_status(asset);
        }
        Ok(success_text(render_asset_scene_changes(
            asset_id, &status, minimum,
        )))
    }

    pub(super) fn asset_beats(
        &self,
        asset_id: AssetId,
        requested_minimum: Option<f64>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id) else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let minimum = match requested_minimum {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        let mut status = self.analysis.beat_status(asset);
        if status == BeatStatus::NotRequested {
            self.analysis.request_beat_detection(asset.clone());
            status = self.analysis.beat_status(asset);
        }
        Ok(render_asset_beats(asset_id, &status, minimum))
    }

    pub(super) fn analysis_status(&self, asset_id: AssetId) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id) else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let jobs = self.analysis.analysis_jobs(asset);
        Ok(success_structured(
            format!(
                "asset {asset_id} analysis jobs {}",
                serde_json::to_string(&jobs).unwrap_or_else(|_| "[]".to_owned())
            ),
            serde_json::json!({"asset_id": asset_id.0, "jobs": jobs}),
        ))
    }

    pub(super) fn request_analysis(
        &self,
        asset_id: AssetId,
        requested: &[AnalysisKind],
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id).cloned() else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let kinds = if requested.is_empty() {
            AnalysisKind::ALL.as_slice()
        } else {
            requested
        };
        for kind in kinds {
            match kind {
                AnalysisKind::Transcript => self.analysis.request_transcription(asset.clone()),
                AnalysisKind::Silence => self.analysis.request_silence_detection(asset.clone()),
                AnalysisKind::Scene => self.analysis.request_scene_detection(asset.clone()),
                AnalysisKind::Beat => self.analysis.request_beat_detection(asset.clone()),
            }
        }
        self.analysis_status(asset_id)
    }

    pub(super) fn cancel_analysis(
        &self,
        asset_id: AssetId,
        kind: AnalysisKind,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(asset) = document.asset(asset_id) else {
            return Ok(error_text(format!("asset {asset_id} does not exist")));
        };
        let cancelled = self.analysis.cancel_analysis(asset, kind);
        let jobs = self.analysis.analysis_jobs(asset);
        Ok(success_structured(
            format!("asset {asset_id} analysis kind={kind:?} cancelled={cancelled}"),
            serde_json::json!({
                "asset_id": asset_id.0,
                "kind": kind,
                "cancelled": cancelled,
                "jobs": jobs,
            }),
        ))
    }

    /// AU1 §6.2: measure the mix through the track stage over an optional
    /// project range and report it per track, per bus, and at master.
    pub(super) fn audio_levels(&self, args: &AudioLevelsArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let request = match (args.start_frame, args.end_frame) {
            (None, None) => MixLevelRequest { range: None },
            (start, end) => {
                let start = start.unwrap_or(TimeCode::ZERO);
                let end = end.unwrap_or(document.duration);
                if start >= end {
                    return Ok(error_text(format!(
                        "get_audio_levels needs start_frame < end_frame; got {start}..{end}"
                    )));
                }
                MixLevelRequest {
                    range: Some(start..end),
                }
            }
        };
        let report = match self.analysis.mix_levels(&document, &request) {
            Ok(report) => report,
            Err(kinewright_core::MediaError::MixLoudnessRangeTooShort {
                sample_frames,
                required,
            }) => {
                return Ok(error_text(format!(
                    "get_audio_levels needs at least one 400 ms gating block ({required} sample frames); got {sample_frames}"
                )));
            }
            Err(error) => {
                return Ok(error_text(format!("could not measure mix levels: {error}")));
            }
        };
        let mut text = String::new();
        let _ = writeln!(
            text,
            "mix_levels range={}..{} any_solo={} lufs/peak in hundredths",
            report.range.start, report.range.end, report.any_solo
        );
        for track in &report.tracks {
            let kind = track_kind_name(track.kind);
            let _ = writeln!(
                text,
                "track {} {kind} gain={} pan={} mute={} solo={} audible={} bus={} lufs={} peak={}",
                track.track,
                track.mix.gain_tenth_db,
                track.mix.pan_percent,
                track.mix.mute,
                track.mix.solo,
                track.audible,
                track
                    .bus
                    .map_or_else(|| "none".to_owned(), |bus| bus.to_string()),
                render_optional_hundredths(track.levels.integrated_lufs_hundredths),
                render_optional_hundredths(track.levels.sample_peak_dbfs_hundredths),
            );
        }
        for bus in &report.buses {
            let _ = writeln!(
                text,
                "bus {} {:?} lufs={} peak={}",
                bus.bus,
                bus.name,
                render_optional_hundredths(bus.levels.integrated_lufs_hundredths),
                render_optional_hundredths(bus.levels.sample_peak_dbfs_hundredths),
            );
        }
        let _ = write!(
            text,
            "master lufs={} peak={} momentary_max={} short_term_max={} lra={} true_peak={}",
            render_optional_hundredths(report.master.integrated_lufs_hundredths),
            render_optional_hundredths(report.master.sample_peak_dbfs_hundredths),
            render_optional_hundredths(report.master.momentary_max_lufs_hundredths),
            render_optional_hundredths(report.master.short_term_max_lufs_hundredths),
            render_optional_hundredths(report.master.loudness_range_lu_hundredths),
            render_optional_hundredths(report.master.true_peak_dbtp_hundredths),
        );
        Ok(success_structured(
            text,
            serde_json::json!({
                "timeline_revision": revision.0,
                "report": report,
            }),
        ))
    }

    /// AU2 §6.2: the third-octave spectrum of one mix point, measured over an
    /// optional project range through the same real mix path
    /// [`Self::audio_levels`] uses.
    pub(super) fn audio_spectrum(
        &self,
        args: &AudioSpectrumArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let point = match (args.track, args.bus) {
            (Some(_), Some(_)) => {
                return Ok(error_text(
                    "get_audio_spectrum takes at most one of track and bus",
                ));
            }
            (Some(track), None) => MixSpectrumPoint::Track(track),
            (None, Some(bus)) => MixSpectrumPoint::Bus(bus),
            (None, None) => MixSpectrumPoint::Master,
        };
        let range = match (args.start_frame, args.end_frame) {
            (None, None) => None,
            (start, end) => {
                let start = start.unwrap_or(TimeCode::ZERO);
                let end = end.unwrap_or(document.duration);
                if start >= end {
                    return Ok(error_text(format!(
                        "get_audio_spectrum needs start_frame < end_frame; got {start}..{end}"
                    )));
                }
                Some(start..end)
            }
        };
        let request = MixSpectrumRequest { range, point };
        let report = match self.analysis.mix_spectrum(&document, &request) {
            Ok(report) => report,
            Err(error) => {
                return Ok(error_text(format!(
                    "could not measure the mix spectrum: {error}"
                )));
            }
        };
        let mut text = String::new();
        let _ = write!(
            text,
            "mix_spectrum range={}..{} point={} sample_frames={} segments={} levels in dBFS hundredths",
            report.range.start,
            report.range.end,
            render_mix_spectrum_point(report.point),
            report.sample_frames,
            report.segments,
        );
        for band in &report.bands {
            let _ = write!(
                text,
                "\nband {} {}{}",
                render_band_center_hertz(band.center_hertz_tenths),
                render_optional_hundredths(band.level_dbfs_hundredths),
                if band.window_limited {
                    " window_limited"
                } else {
                    ""
                },
            );
        }
        Ok(success_structured(
            text,
            serde_json::json!({
                "timeline_revision": revision.0,
                "report": report,
            }),
        ))
    }

    pub(super) fn timeline_silences(
        &self,
        requested: Option<TranscriptRangeArgs>,
        requested_minimum: Option<TimeCode>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let range = validated_timeline_range(&document, requested, "timeline silence")?;
        let minimum = requested_minimum.unwrap_or(TimeCode(DEFAULT_MINIMUM_SILENCE_FRAMES));
        if minimum <= TimeCode::ZERO {
            return Ok(error_text("min_duration_frames must be positive"));
        }
        for asset in &document.media_pool {
            if self.analysis.silence_status(asset) == SilenceStatus::NotRequested {
                self.analysis.request_silence_detection(asset.clone());
            }
        }
        let transcripts = document
            .media_pool
            .iter()
            .filter_map(|asset| match self.analysis.transcript_status(asset) {
                TranscriptStatus::Ready(transcript) => Some((asset.id, transcript)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        let spans: Vec<TimelineSilenceSpan> =
            match self
                .analysis
                .timeline_silences(&document, Some(range.clone()), minimum)
            {
                Ok(spans) => spans,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let mut rendered =
            render_timeline_silences(&document, range, &spans, &transcripts, minimum);
        for asset in &document.media_pool {
            let status = self.analysis.silence_status(asset);
            if !matches!(status, SilenceStatus::Ready(_) | SilenceStatus::NoAudio) {
                rendered.push('\n');
                rendered.push_str(&render_asset_silences(
                    asset.id,
                    &status,
                    minimum,
                    transcripts.get(&asset.id).map(Arc::as_ref),
                ));
            }
        }
        Ok(success_text(rendered))
    }

    pub(super) fn timeline_scene_changes(
        &self,
        requested: Option<TranscriptRangeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let range = validated_timeline_range(&document, requested, "timeline scene")?;
        for asset in &document.media_pool {
            if self.analysis.scene_status(asset) == SceneStatus::NotRequested {
                self.analysis.request_scene_detection(asset.clone());
            }
        }
        let changes: Vec<TimelineSceneChange> = match self.analysis.timeline_scene_changes(
            &document,
            Some(range.clone()),
            DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS,
        ) {
            Ok(changes) => changes,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let mut rendered = render_timeline_scene_changes(&document, range, &changes);
        for asset in &document.media_pool {
            let status = self.analysis.scene_status(asset);
            if !matches!(status, SceneStatus::Ready(_) | SceneStatus::NoVideo) {
                rendered.push('\n');
                rendered.push_str(&render_asset_scene_changes(
                    asset.id,
                    &status,
                    DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS,
                ));
            }
        }
        Ok(success_text(rendered))
    }

    pub(super) fn timeline_beats(
        &self,
        requested: Option<TranscriptRangeArgs>,
        requested_minimum: Option<f64>,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let range = validated_timeline_range(&document, requested, "timeline beat")?;
        let minimum = match requested_minimum {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        for asset in &document.media_pool {
            if self.analysis.beat_status(asset) == BeatStatus::NotRequested {
                self.analysis.request_beat_detection(asset.clone());
            }
        }
        let beats: Vec<TimelineBeat> =
            match self
                .analysis
                .timeline_beats(&document, Some(range.clone()), minimum)
            {
                Ok(beats) => beats,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let pending = document
            .media_pool
            .iter()
            .filter(|asset| {
                !matches!(
                    self.analysis.beat_status(asset),
                    BeatStatus::Ready(_) | BeatStatus::NoAudio
                )
            })
            .map(|asset| asset.id.0)
            .collect::<Vec<_>>();
        let beats = audible_sample_beats(&document, beats);
        Ok(success_structured(
            render_timeline_beats(&document, &range, &beats, &pending),
            serde_json::json!({
                "range": {"start": range.start.0, "end": range.end.0},
                "minimum_strength_basis_points": minimum,
                "beats": beats,
                "pending_asset_ids": pending,
            }),
        ))
    }

    /// Return a compact, read-only heuristic hypothesis about one music
    /// asset's beat/bar/phrase structure. The analysis is deliberately kept
    /// separate from edit planning: it produces no operations and never
    /// changes the document or prepared-plan store.
    #[allow(clippy::too_many_lines)]
    pub(super) fn music_structure(
        &self,
        args: &MusicStructureArgs,
    ) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        let Some(music_asset) = document.asset(args.music_asset_id) else {
            return Ok(error_text(format!(
                "music asset {} does not exist",
                args.music_asset_id
            )));
        };
        if !music_asset.kind.supports(TrackKind::Audio) {
            return Ok(error_text(format!(
                "music asset {} does not contain audio",
                args.music_asset_id
            )));
        }
        let requested_range = args.range.as_ref().map(|range| TranscriptRangeArgs {
            start: range.start,
            end: range.end,
        });
        let range = validated_timeline_range(&document, requested_range, "music structure")?;
        if !timeline_contains_asset(&document, args.music_asset_id, &range) {
            return Ok(error_text(format!(
                "music asset {} is not present on an audio-capable timeline clip overlapping project range {}..{}",
                args.music_asset_id, range.start, range.end
            )));
        }
        let minimum_strength = match args.min_strength {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        let meter_beats = args
            .meter_beats
            .unwrap_or(MUSIC_STRUCTURE_DEFAULT_METER_BEATS);
        let phrase_bars = args
            .phrase_bars
            .unwrap_or(MUSIC_STRUCTURE_DEFAULT_PHRASE_BARS);

        let mut status = self.analysis.beat_status(music_asset);
        if status == BeatStatus::NotRequested {
            self.analysis.request_beat_detection(music_asset.clone());
            status = self.analysis.beat_status(music_asset);
        }
        let analysis_state = beat_montage_analysis_state(args.music_asset_id, &status);
        let beats =
            match self
                .analysis
                .timeline_beats(&document, Some(range.clone()), minimum_strength)
            {
                Ok(beats) => beats,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let beats = audible_sample_beats(&document, beats);
        let analysis = match music_structure_analysis(
            &document,
            args.music_asset_id,
            range,
            &beats,
            &analysis_state,
            minimum_strength,
            meter_beats,
            phrase_bars,
        ) {
            Ok(analysis) => analysis,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let total_candidate_count = analysis.candidates.len();
        let omitted_ordinary_candidate_count = if args.structural_only {
            analysis
                .candidates
                .iter()
                .filter(|candidate| candidate.role == kinewright_core::MusicStructureRole::Beat)
                .count()
        } else {
            0
        };
        let candidates = if args.structural_only {
            analysis
                .candidates
                .iter()
                .copied()
                .filter(|candidate| candidate.role != kinewright_core::MusicStructureRole::Beat)
                .collect::<Vec<_>>()
        } else {
            analysis.candidates.clone()
        };
        let returned_candidate_count = candidates.len();
        let structured = serde_json::json!({
            "music_asset_id": analysis.music_asset.0,
            "range": {
                "start": analysis.timeline_range.start.0,
                "end": analysis.timeline_range.end.0,
            },
            "minimum_strength_basis_points": analysis.minimum_strength_basis_points,
            "analysis_status": "ready",
            "timeline_audio_asset_present": true,
            "heuristic": true,
            "structural_only": args.structural_only,
            "total_candidate_count": total_candidate_count,
            "returned_candidate_count": returned_candidate_count,
            "omitted_ordinary_candidate_count": omitted_ordinary_candidate_count,
            "disclaimer": "Heuristic candidates, not guaranteed music theory; validate the musical result by listening before using them to drive cuts.",
            "parameters": analysis.parameters,
            "candidates": candidates,
        });
        Ok(success_structured(
            format!(
                "heuristic music structure for asset {} in {}..{}: {} candidate onsets returned ({} total; {} ordinary omitted), inferred meter {} and phrase length {} bars; structural_only={}; candidates are not guaranteed music theory",
                analysis.music_asset,
                analysis.timeline_range.start,
                analysis.timeline_range.end,
                returned_candidate_count,
                total_candidate_count,
                omitted_ordinary_candidate_count,
                analysis.parameters.meter_beats,
                analysis.parameters.phrase_bars,
                args.structural_only,
            ),
            structured,
        ))
    }

    pub(super) fn plan_dialogue_assembly(
        &self,
        args: &DialogueAssemblyPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if let Err(error) = validate_dialogue_assembly_assets(args) {
            return Ok(error_text(error));
        }
        let target_track = args.target_track_id;
        if document.tracks.iter().all(|track| track.id != target_track) {
            return Ok(error_text(format!(
                "target track {target_track} does not exist"
            )));
        }
        let minimum = args.minimum_silence_source_frames.unwrap_or(TimeCode(20));
        if minimum <= TimeCode::ZERO {
            return Ok(error_text("minimum_silence_source_frames must be positive"));
        }
        let remove_fillers = args.remove_fillers.unwrap_or(true);
        let pacing = match dialogue_pacing_settings(args) {
            Ok(settings) => settings,
            Err(error) => return Ok(error_text(error)),
        };
        let mut at = args.timeline_start.unwrap_or(TimeCode::ZERO);
        if at < TimeCode::ZERO {
            return Ok(error_text("timeline_start must be non-negative"));
        }
        let mut operations = Vec::new();
        let mut selections = Vec::new();
        for (index, asset_id) in args.asset_ids.iter().enumerate() {
            let Some(asset) = document.asset(*asset_id).cloned() else {
                return Ok(error_text(format!("asset {asset_id} does not exist")));
            };
            let source_range = match dialogue_source_range(args, index, &asset) {
                Ok(range) => range,
                Err(error) => return Ok(error_text(error)),
            };
            let (transcript, silences) = match self.ready_dialogue_analysis(&asset, minimum) {
                Ok(analysis) => analysis,
                Err(result) => return Ok(result),
            };
            let selection = dialogue_selection(
                &asset,
                &transcript,
                &silences,
                minimum,
                remove_fillers,
                pacing,
                source_range,
            );
            if selection.kept_source_ranges.is_empty() {
                return Ok(error_text(format!(
                    "asset {asset_id} has no source frames left after dialogue cleanup"
                )));
            }
            for source in &selection.kept_source_ranges {
                operations.push(Operation::AddClip {
                    track: target_track,
                    asset: *asset_id,
                    at,
                    source: source.clone(),
                });
                let duration = map_source_range_to_project(source.clone(), asset.fps, document.fps)
                    .map_err(|error| McpError::internal_error(error.to_string(), None))?;
                at = at.checked_add(duration).ok_or_else(|| {
                    McpError::internal_error("dialogue assembly overflowed", None)
                })?;
            }
            selections.push(selection);
        }

        let plan = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "dialogue assembly does not fit the current target track: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision,
            "retained_pause_source_frames": pacing.retained_pause,
            "filler_padding_source_frames": pacing.filler_padding,
            "maximum_filler_bridge_pause_source_frames": pacing.maximum_filler_bridge_pause,
            "selections": selections,
            "resulting_range": {
                "start": args.timeline_start.unwrap_or(TimeCode::ZERO),
                "end": at,
            },
            "prepared_edit_plan": {
                "plan_id": plan.id,
                "expected_revision": revision,
                "preview": plan.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared {} gapless dialogue clip(s) from {} ordered asset(s) as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                plan.preview.operation_count,
                args.asset_ids.len(),
                plan.id,
            ),
            structured,
        ))
    }

    pub(super) fn prepare_operations(
        &self,
        revision: TimelineRevision,
        document: &Document,
        operations: Vec<Operation>,
    ) -> Result<PreparedEditPlan, String> {
        self.prepare_edit_plan(revision, document, operations)
            .map_err(|error| error.to_string())
    }

    pub(super) fn prepare_edit_plan(
        &self,
        revision: TimelineRevision,
        document: &Document,
        operations: Vec<Operation>,
    ) -> Result<PreparedEditPlan, crate::runtime::PreparePlanError> {
        self.validate_task_edit(revision, document, &operations)?;
        self.ensure_verified_patched_sources(document, &operations)?;
        self.prepared_plans
            .lock()
            .map_err(|_| "prepared plan store stopped".to_owned())?
            .prepare_operations(revision, revision, document, operations)
    }

    pub(super) fn validate_task_edit(
        &self,
        revision: TimelineRevision,
        document: &Document,
        operations: &[Operation],
    ) -> Result<(), crate::runtime::PreparePlanError> {
        // A screen edit can name only a clip. Check the decoded operation
        // before task policy, including edits inside a shot.
        if self.host_scoped
            && operations
                .iter()
                .any(kinewright_project::operation_inputs::requires_model_store)
        {
            let reason = kinewright_project::operation_history::Error::StudioModelsUnsupported;
            return Err(crate::runtime::PreparePlanError::Refused(format!(
                "root_refused: {reason}"
            )));
        }
        if let Some(endpoint) = &self.task_endpoint {
            use crate::orchestration::policy::TaskBatchError;
            use crate::runtime::PreparePlanError;
            use kinewright_core::{BatchError, OpError};

            endpoint
                .validate_batch_typed(document, operations)
                .map_err(|refusal| {
                    let e = match refusal {
                        TaskBatchError::Core {
                            number,
                            error: BatchError::OperationFailed { error, .. },
                            ..
                        } if matches!(
                            error,
                            OpError::InvalidColorManagement { .. }
                                | OpError::UnsupportedColorNodeDomain { .. }
                        ) =>
                        {
                            return PreparePlanError::InvalidPlan(BatchError::from_step_error(
                                &operations[..number - 1],
                                error,
                            ));
                        }
                        other => other.to_string(),
                    };
                    PreparePlanError::Refused(if self.task_control.is_some() {
                        format!(
                            "{}: {e}",
                            if crate::orchestration::tasks::is_liveness_refusal(&e) {
                                "consent_liveness"
                            } else {
                                "consent_policy"
                            }
                        )
                    } else {
                        e
                    })
                })?;
        }
        if let Some(control) = &self.task_control {
            control
                .validate_edit_consent(
                    &self.core,
                    revision,
                    document,
                    operations,
                    plan_confirmation_description(document, operations)
                        .as_deref()
                        .unwrap_or("Reversible private-branch edit"),
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn ready_dialogue_analysis(
        &self,
        asset: &MediaAsset,
        minimum: TimeCode,
    ) -> Result<(Arc<AssetTranscript>, Arc<AssetSilences>), CallToolResult> {
        let transcript = match self.analysis.transcript_status(asset) {
            TranscriptStatus::Ready(transcript) => transcript,
            status => {
                if status == TranscriptStatus::NotRequested {
                    self.analysis.request_transcription(asset.clone());
                }
                return Err(error_text(format!(
                    "asset {} transcript is not ready: {}",
                    asset.id,
                    render_asset_transcript(asset.id, &status)
                )));
            }
        };
        let silences = match self.analysis.silence_status(asset) {
            SilenceStatus::Ready(silences) => silences,
            status => {
                if status == SilenceStatus::NotRequested {
                    self.analysis.request_silence_detection(asset.clone());
                }
                return Err(error_text(format!(
                    "asset {} silence analysis is not ready: {}",
                    asset.id,
                    render_asset_silences(asset.id, &status, minimum, Some(transcript.as_ref()),)
                )));
            }
        };
        Ok((transcript, silences))
    }

    pub(super) fn plan_beat_pacing(
        &self,
        args: BeatPacingPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let minimum_strength = match args.min_strength {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        let range = args.range.map(|range| range.start..range.end);
        let referenced_assets = beat_pacing_assets(&document);
        let mut pending = Vec::new();
        let mut unavailable = Vec::new();
        for asset_id in &referenced_assets {
            let Some(asset) = document.asset(*asset_id) else {
                continue;
            };
            if self.analysis.beat_status(asset) == BeatStatus::NotRequested {
                self.analysis.request_beat_detection(asset.clone());
            }
            match self.analysis.beat_status(asset) {
                BeatStatus::Ready(_) | BeatStatus::NoAudio => {}
                BeatStatus::Failed(reason) => {
                    unavailable.push((*asset_id, format!("failed: {reason}")));
                }
                BeatStatus::Cancelled => {
                    unavailable.push((*asset_id, "cancelled".to_owned()));
                }
                BeatStatus::NotRequested
                | BeatStatus::Queued
                | BeatStatus::Hashing
                | BeatStatus::Analyzing { .. } => pending.push(*asset_id),
            }
        }
        let analysis_state = if !unavailable.is_empty() {
            let reason = unavailable
                .iter()
                .map(|(asset, reason)| format!("asset {asset}: {reason}"))
                .collect::<Vec<_>>()
                .join("; ");
            TimelineBeatAnalysisState::Unavailable {
                asset_ids: unavailable.into_iter().map(|(asset, _)| asset).collect(),
                reason,
            }
        } else if pending.is_empty() {
            TimelineBeatAnalysisState::Ready
        } else {
            TimelineBeatAnalysisState::Pending { asset_ids: pending }
        };
        let beats = match self
            .analysis
            .timeline_beats(&document, range.clone(), minimum_strength)
        {
            Ok(beats) => beats,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let beats = audible_sample_beats(&document, beats);
        let plan = match beat_pacing_plan(
            &document,
            args.clip_id,
            range,
            &beats,
            &analysis_state,
            minimum_strength,
            args.minimum_spacing_frames.unwrap_or(TimeCode(6)),
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations.clone()) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "beat pacing plan does not fit the current timeline: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "plan": plan,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared {} beat-aligned split(s) for clip {} as edit plan {}; inspect the selected onsets and preview, then commit it at timeline revision {revision}",
                plan.operations.len(),
                plan.target_clip,
                prepared.id,
            ),
            structured,
        ))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn plan_beat_montage(
        &self,
        args: &BeatMontagePlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(music_asset) = document.asset(args.music_asset_id) else {
            return Ok(error_text(format!(
                "music asset {} does not exist",
                args.music_asset_id
            )));
        };
        if !music_asset.kind.supports(TrackKind::Audio) {
            return Ok(error_text(format!(
                "music asset {} does not contain audio",
                args.music_asset_id
            )));
        }
        let minimum_strength = match args.min_strength {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        let range = args.timeline_range.start..args.timeline_range.end;
        let mut status = self.analysis.beat_status(music_asset);
        if status == BeatStatus::NotRequested {
            self.analysis.request_beat_detection(music_asset.clone());
            status = self.analysis.beat_status(music_asset);
        }
        let analysis_state = beat_montage_analysis_state(args.music_asset_id, &status);
        let beats =
            match self
                .analysis
                .timeline_beats(&document, Some(range.clone()), minimum_strength)
            {
                Ok(beats) => beats,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let selects = args
            .selects
            .iter()
            .map(|select| BeatMontageSelect {
                asset: select.asset_id,
                source_range: select.source_range.start..select.source_range.end,
            })
            .collect::<Vec<_>>();
        let minimum_shot_frames = args.minimum_shot_frames.unwrap_or(TimeCode(20));
        let maximum_shot_frames = args.maximum_shot_frames.unwrap_or(TimeCode(120));
        let (plan, anchor_repair) = match (
            args.cut_anchor_frames.as_deref(),
            args.anchor_repair.as_ref(),
        ) {
            (Some(preferred_anchors), Some(settings)) => {
                if settings.maximum_movement_frames < TimeCode::ZERO {
                    return Ok(error_text(
                        "anchor_repair.maximum_movement_frames must be non-negative; repair is always bounded and never silently broadened",
                    ));
                }
                if settings
                    .locked_anchor_indices
                    .windows(2)
                    .any(|pair| pair[0] >= pair[1])
                {
                    return Ok(error_text(
                        "anchor_repair.locked_anchor_indices must be strictly increasing and unique",
                    ));
                }
                let (plan, report) = match beat_montage_plan_near_anchors_with_report(
                    &document,
                    args.target_track_id,
                    args.music_asset_id,
                    range.clone(),
                    &selects,
                    preferred_anchors,
                    &beats,
                    &analysis_state,
                    minimum_strength,
                    minimum_shot_frames,
                    maximum_shot_frames,
                    args.mode,
                    Some(settings.maximum_movement_frames),
                    &settings.locked_anchor_indices,
                    args.cadence,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        let failure = error.to_string();
                        let recovery = beat_montage_plan_near_anchors_with_report(
                            &document,
                            args.target_track_id,
                            args.music_asset_id,
                            range,
                            &selects,
                            preferred_anchors,
                            &beats,
                            &analysis_state,
                            minimum_strength,
                            minimum_shot_frames,
                            maximum_shot_frames,
                            args.mode,
                            None,
                            &[],
                            args.cadence,
                        )
                        .ok()
                        .map(|(suggested_plan, suggested_report)| {
                            let shot_durations = suggested_plan
                                .shots
                                .iter()
                                .map(|shot| {
                                    shot.timeline_range
                                        .end
                                        .0
                                        .saturating_sub(shot.timeline_range.start.0)
                                })
                                .collect::<Vec<_>>();
                            serde_json::json!({
                                "cut_anchor_frames": suggested_report.resolved_anchors,
                                "shot_durations": shot_durations,
                                "signed_delta_frames": suggested_report.signed_deltas,
                                "maximum_absolute_delta_frames": suggested_report.maximum_absolute_delta,
                                "total_absolute_delta_frames": suggested_report.total_absolute_delta,
                                "exact_retry_patch": {
                                    "cut_anchor_frames": suggested_report.resolved_anchors,
                                    "anchor_repair": {
                                        "maximum_movement_frames": 0,
                                        "locked_anchor_indices": [],
                                    },
                                },
                            })
                        });
                        let message = format!(
                            "beat montage anchor repair could not satisfy preferred anchors within maximum_movement_frames={}: {failure}; revise preferred anchors, increase the explicit bound, unlock an anchor, or adjust source envelopes and retry{}",
                            settings.maximum_movement_frames,
                            if recovery.is_some() {
                                "; the structured error includes the nearest globally feasible source- and cadence-valid anchor schedule plus an exact_retry_patch, so reuse it instead of guessing"
                            } else {
                                ""
                            }
                        );
                        if let Some(recovery) = recovery {
                            return Ok(error_structured(
                                message,
                                serde_json::json!({
                                    "status": "bounded_anchor_repair_infeasible",
                                    "error": failure,
                                    "requested_maximum_movement_frames": settings.maximum_movement_frames,
                                    "requested_locked_anchor_indices": settings.locked_anchor_indices,
                                    "nearest_globally_feasible": recovery,
                                }),
                            ));
                        }
                        return Ok(error_text(message));
                    }
                };
                let repaired = report.signed_deltas.iter().any(|delta| *delta != 0);
                let evidence = serde_json::json!({
                    "repaired": repaired,
                    "preferred_anchor_frames": report.preferred_anchors,
                    "resolved_anchor_frames": report.resolved_anchors,
                    "signed_delta_frames": report.signed_deltas,
                    "absolute_delta_frames": report.absolute_deltas,
                    "maximum_absolute_delta_frames": report.maximum_absolute_delta,
                    "total_absolute_delta_frames": report.total_absolute_delta,
                    "maximum_movement_frames": settings.maximum_movement_frames,
                    "locked_anchor_indices": settings.locked_anchor_indices,
                });
                (plan, Some(evidence))
            }
            (Some(cut_anchor_frames), None) => {
                match beat_montage_plan_with_anchors(
                    &document,
                    args.target_track_id,
                    args.music_asset_id,
                    range,
                    &selects,
                    cut_anchor_frames,
                    &beats,
                    &analysis_state,
                    minimum_strength,
                    minimum_shot_frames,
                    maximum_shot_frames,
                    args.mode,
                ) {
                    Ok(plan) => (plan, None),
                    Err(error) => return Ok(error_text(error.to_string())),
                }
            }
            (None, Some(_)) => {
                return Ok(error_text(
                    "anchor_repair requires explicit cut_anchor_frames; supply exactly one fewer preferred anchor than selects or omit anchor_repair",
                ));
            }
            (None, None) => match beat_montage_plan(
                &document,
                args.target_track_id,
                args.music_asset_id,
                range,
                &selects,
                &beats,
                &analysis_state,
                minimum_strength,
                minimum_shot_frames,
                maximum_shot_frames,
                args.mode,
            ) {
                Ok(plan) => (plan, None),
                Err(error) => return Ok(error_text(error.to_string())),
            },
        };
        let cadence_summary = match args.cadence {
            Some(contract) => match validate_beat_montage_plan_cadence(&plan, contract) {
                Ok(summary) => Some(summary),
                Err(error) => {
                    return Ok(error_text(format!(
                        "beat montage cadence contract rejected prepared plan: {error}; revise shot durations or cut anchors and retry"
                    )));
                }
            },
            None => None,
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations.clone()) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "beat montage plan does not fit the current timeline: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "plan": plan,
            "cadence": cadence_summary,
            "anchor_repair": anchor_repair,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared {} model-ordered, source-feasible hard-cut montage shot(s) against music asset {} as edit plan {}; inspect the resolved beat anchors, optional anchor_repair evidence, and preview before committing it at timeline revision {revision}; no transition or retime was added",
                plan.shots.len(),
                plan.music_asset,
                prepared.id,
            ),
            structured,
        ))
    }

    pub(super) fn plan_music_fit(
        &self,
        args: &MusicFitPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(asset) = document.asset(args.asset_id) else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.asset_id
            )));
        };
        let minimum_strength = match args.min_strength {
            Some(value) => match percentage_to_basis_points(value, "min_strength") {
                Ok(value) => value,
                Err(error) => return Ok(error_text(error)),
            },
            None => DEFAULT_BEAT_STRENGTH_BASIS_POINTS,
        };
        if self.analysis.beat_status(asset) == BeatStatus::NotRequested {
            self.analysis.request_beat_detection(asset.clone());
        }
        let status = self.analysis.beat_status(asset);
        let end_anchor = match (args.preferred_source_end, args.maximum_end_drift_frames) {
            (None, None) => None,
            (Some(preferred_source_end), Some(maximum_drift_frames)) => {
                Some(kinewright_core::MusicEndAnchor {
                    preferred_source_end,
                    maximum_drift_frames,
                })
            }
            (Some(_), None) => {
                return Ok(error_text(
                    "preferred_source_end requires maximum_end_drift_frames; end targeting is always explicitly bounded",
                ));
            }
            (None, Some(_)) => {
                return Ok(error_text(
                    "maximum_end_drift_frames requires preferred_source_end; end targeting is never inferred",
                ));
            }
        };
        let plan = match music_fit_plan_with_end_anchor(
            &document,
            args.track_id,
            args.asset_id,
            args.timeline_range.start..args.timeline_range.end,
            args.preferred_source_start,
            end_anchor,
            &status,
            minimum_strength,
            args.mode,
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations.clone()) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "music fit plan does not fit the current timeline: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "plan": plan,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared {:?} real-time music edit from source frames {}..{} into project frames {}..{} as edit plan {}; inspect the endpoint evidence and preview, then commit it at timeline revision {revision}; no looping or hidden time stretch was used",
                plan.strategy,
                plan.source_range.start.0,
                plan.source_range.end.0,
                plan.timeline_range.start.0,
                plan.timeline_range.end.0,
                prepared.id,
            ),
            structured,
        ))
    }

    pub(super) fn plan_speaker_multicam(
        &self,
        args: SpeakerMulticamPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let Some(reference_asset) = document.asset(args.reference_asset_id) else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.reference_asset_id
            )));
        };
        let mut transcript_status = self.analysis.transcript_status(reference_asset);
        if transcript_status == TranscriptStatus::NotRequested {
            self.analysis.request_transcription(reference_asset.clone());
            transcript_status = self.analysis.transcript_status(reference_asset);
        }
        let TranscriptStatus::Ready(transcript) = transcript_status else {
            return Ok(error_text(format!(
                "speaker-aware multicam requires a ready diarized transcript for asset {}; current analysis state: {}",
                args.reference_asset_id,
                render_asset_transcript(args.reference_asset_id, &transcript_status),
            )));
        };
        let settings = SpeakerMulticamSettings {
            sync_group: args.sync_group_id,
            target_track: args.target_track_id,
            group_start: args.group_range.start,
            group_end: args.group_range.end,
            record_start: args.record_start,
            maximum_word_gap_frames: args.maximum_word_gap_frames.unwrap_or(TimeCode(3)),
            minimum_shot_frames: args.minimum_shot_frames.unwrap_or(TimeCode(5)),
            assignments: args.assignments,
        };
        let plan = match plan_speaker_multicam(&document, &transcript, &settings) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations.clone()) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Ok(error_text(format!(
                    "speaker multicam plan does not fit the current timeline: {error}"
                )));
            }
        };
        let structured = serde_json::json!({
            "timeline_revision": revision.0,
            "plan": plan,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "prepared {} speaker-aware multicam shot(s) from transcript asset {} as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                plan.cuts.len(),
                plan.reference_asset,
                prepared.id,
            ),
            structured,
        ))
    }
}

pub(super) const DEFAULT_MINIMUM_SILENCE_FRAMES: i64 = 6;
pub(super) const DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS: u16 = 1_000;
pub(super) const DEFAULT_BEAT_STRENGTH_BASIS_POINTS: u16 = 1_000;

pub(super) fn beat_montage_analysis_state(
    music_asset: AssetId,
    status: &BeatStatus,
) -> TimelineBeatAnalysisState {
    match status {
        BeatStatus::Ready(_) => TimelineBeatAnalysisState::Ready,
        BeatStatus::NoAudio => TimelineBeatAnalysisState::Unavailable {
            asset_ids: vec![music_asset],
            reason: "music asset has no audio stream".to_owned(),
        },
        BeatStatus::Cancelled => TimelineBeatAnalysisState::Unavailable {
            asset_ids: vec![music_asset],
            reason: "beat analysis was cancelled".to_owned(),
        },
        BeatStatus::Failed(reason) => TimelineBeatAnalysisState::Unavailable {
            asset_ids: vec![music_asset],
            reason: format!("beat analysis failed: {reason}"),
        },
        BeatStatus::NotRequested
        | BeatStatus::Queued
        | BeatStatus::Hashing
        | BeatStatus::Analyzing { .. } => TimelineBeatAnalysisState::Pending {
            asset_ids: vec![music_asset],
        },
    }
}

fn beat_source(
    document: &Document,
    track: kinewright_core::TrackId,
    clip: &kinewright_core::Clip,
) -> bool {
    clip.content.is_media()
        || (clip.sample_audio().is_some()
            && clip.enabled
            && document.track_audible(track)
            && document.clip_plays_media(clip))
}

// Cached detections belong to an asset. A muted copy must not contribute
// its own onsets even when another copy requested the same analysis.
fn audible_sample_beats(document: &Document, mut beats: Vec<TimelineBeat>) -> Vec<TimelineBeat> {
    let mut excluded = BTreeSet::new();
    for track in &document.tracks {
        for clip in &track.clips {
            if clip.sample_audio().is_some() && !beat_source(document, track.id, clip) {
                excluded.insert(clip.id);
            }
        }
    }
    beats.retain(|beat| !excluded.contains(&beat.clip));
    beats
}

fn beat_pacing_assets(document: &Document) -> BTreeSet<AssetId> {
    document
        .tracks
        .iter()
        .flat_map(|track| {
            track
                .clips
                .iter()
                .filter(move |clip| beat_source(document, track.id, clip))
        })
        .map(|clip| clip.asset)
        .collect::<BTreeSet<_>>()
}

pub(super) fn timeline_contains_asset(
    document: &Document,
    asset_id: AssetId,
    range: &std::ops::Range<TimeCode>,
) -> bool {
    document.tracks.iter().any(|track| {
        if track.kind != TrackKind::Audio {
            return false;
        }
        track.clips.iter().any(|clip| {
            if clip.asset != asset_id || !beat_source(document, track.id, clip) {
                return false;
            }
            let Some(duration) = document.clip_duration(clip).ok() else {
                return false;
            };
            let Some(end) = clip.timeline_start.checked_add(duration) else {
                return false;
            };
            clip.timeline_start < range.end && end > range.start
        })
    })
}

pub(super) fn transcript_word_matches(text: &str, query: &str) -> bool {
    let query = kinewright_core::normalize_transcript_word(query);
    !query.is_empty() && kinewright_core::normalize_transcript_word(text).contains(&query)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DialoguePacingSettings {
    pub(super) retained_pause: TimeCode,
    pub(super) filler_padding: TimeCode,
    pub(super) maximum_filler_bridge_pause: Option<TimeCode>,
}

pub(super) fn validate_dialogue_assembly_assets(
    args: &DialogueAssemblyPlanArgs,
) -> Result<(), &'static str> {
    if args.asset_ids.is_empty() {
        return Err("dialogue assembly requires at least one ordered asset id");
    }
    if args
        .source_ranges
        .as_ref()
        .is_some_and(|ranges| ranges.len() != args.asset_ids.len())
    {
        return Err("dialogue assembly source_ranges must match asset_ids length");
    }
    Ok(())
}

pub(super) fn dialogue_source_range(
    args: &DialogueAssemblyPlanArgs,
    index: usize,
    asset: &MediaAsset,
) -> Result<std::ops::Range<TimeCode>, String> {
    let source_range = args.source_ranges.as_ref().map_or_else(
        || TimeCode::ZERO..asset.duration,
        |ranges| ranges[index].start..ranges[index].end,
    );
    if source_range.start < TimeCode::ZERO
        || source_range.end > asset.duration
        || source_range.start >= source_range.end
    {
        return Err(format!(
            "asset {} source range {}..{} must be non-empty and within 0..{}",
            asset.id, source_range.start.0, source_range.end.0, asset.duration.0
        ));
    }
    Ok(source_range)
}

pub(super) fn dialogue_pacing_settings(
    args: &DialogueAssemblyPlanArgs,
) -> Result<DialoguePacingSettings, &'static str> {
    let retained = args.retained_pause_source_frames.unwrap_or(TimeCode::ZERO);
    let padding = args.filler_padding_source_frames.unwrap_or(TimeCode::ZERO);
    let maximum_filler_bridge_pause = args.maximum_filler_bridge_pause_source_frames;
    if retained < TimeCode::ZERO
        || padding < TimeCode::ZERO
        || maximum_filler_bridge_pause.is_some_and(|pause| pause < TimeCode::ZERO)
    {
        return Err(
            "retained_pause_source_frames, filler_padding_source_frames, and maximum_filler_bridge_pause_source_frames must be non-negative",
        );
    }
    Ok(DialoguePacingSettings {
        retained_pause: retained,
        filler_padding: padding,
        maximum_filler_bridge_pause,
    })
}

#[derive(serde::Serialize)]
pub(super) struct DialogueSelection {
    asset_id: AssetId,
    pub(super) kept_source_ranges: Vec<Range<TimeCode>>,
    pub(super) filler_bridges: Vec<DialogueFillerBridge>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct DialogueFillerBridge {
    pub(super) previous_word: String,
    pub(super) next_word: String,
    pub(super) source_start: TimeCode,
    pub(super) source_end: TimeCode,
    pub(super) cut_start: TimeCode,
    pub(super) cut_end: TimeCode,
    pub(super) available_pause_source_frames: TimeCode,
    pub(super) maximum_pause_source_frames: TimeCode,
    pub(super) maximum_contiguous_pause_source_frames: TimeCode,
    pub(super) retained_pause_source_frames: TimeCode,
    pub(super) measurement: &'static str,
}

pub(super) fn dialogue_filler_bridges(
    transcript: &AssetTranscript,
    silences: &AssetSilences,
    maximum_pause: Option<TimeCode>,
    minimum_silence_source_frames: TimeCode,
    source_range: &Range<TimeCode>,
) -> Vec<DialogueFillerBridge> {
    let Some(maximum_pause) = maximum_pause else {
        return Vec::new();
    };
    let (mut starts, mut ends): (Vec<_>, Vec<_>) = transcript
        .words
        .iter()
        .filter(|word| word.source_start < word.source_end)
        .map(|word| (word.source_start, word.source_end))
        .unzip();
    starts.sort_unstable();
    ends.sort_unstable();

    let mut bridges = Vec::new();
    let mut index = 0;
    while index < transcript.words.len() {
        if !is_filler_word(&transcript.words[index].text) {
            index += 1;
            continue;
        }
        let first_filler = index;
        while index < transcript.words.len() && is_filler_word(&transcript.words[index].text) {
            index += 1;
        }
        let next_non_filler = index;
        let Some(previous_non_filler) = first_filler.checked_sub(1) else {
            continue;
        };
        let Some(next) = transcript.words.get(next_non_filler) else {
            continue;
        };
        let previous = &transcript.words[previous_non_filler];
        if previous.source_end <= source_range.start || next.source_start >= source_range.end {
            continue;
        }
        let Some(run) = filler_run(&transcript.words[previous_non_filler..=next_non_filler]) else {
            continue;
        };
        let (bridge_start, bridge_end, measurement) =
            bridge_edges(silences, &run, previous.source_end..next.source_start);
        if bridge_start < source_range.start || bridge_end > source_range.end {
            continue;
        }
        // Count intersecting words even when timings arrive out of order. Only
        // the fillers and their two immediate neighbours may touch the bridge.
        let inside = starts.partition_point(|&start| start < bridge_end)
            - ends.partition_point(|&end| end <= bridge_start);
        let expected = next_non_filler - first_filler
            + usize::from(previous.source_end > bridge_start)
            + usize::from(next.source_start < bridge_end);
        if inside != expected {
            continue;
        }
        let left_available = run.start.0.saturating_sub(bridge_start.0);
        let right_available = bridge_end.0.saturating_sub(run.end.0);
        let available = left_available.saturating_add(right_available);
        let maximum_contiguous = minimum_silence_source_frames.0.saturating_sub(1);
        let left_capacity = left_available.min(maximum_contiguous);
        let right_capacity = right_available.min(maximum_contiguous);
        let requested = maximum_pause.0;
        let mut left = (requested / 2).min(left_capacity);
        let mut right = requested.saturating_sub(left).min(right_capacity);
        let mut remaining = requested.saturating_sub(left).saturating_sub(right);
        let left_extra = left_capacity.saturating_sub(left).min(remaining);
        left = left.saturating_add(left_extra);
        remaining = remaining.saturating_sub(left_extra);
        let right_extra = right_capacity.saturating_sub(right).min(remaining);
        right = right.saturating_add(right_extra);
        let cut_start = TimeCode(bridge_start.0.saturating_add(left));
        let cut_end = TimeCode(bridge_end.0.saturating_sub(right));
        // A late or early neighbour can lie wholly in measured silence.
        // Keep the whole word if even part of it is outside that silence.
        if cut_end <= cut_start
            || (cut_start < previous.source_end && previous.source_start < bridge_start)
            || (cut_end > next.source_start && next.source_end > bridge_end)
        {
            continue;
        }
        bridges.push(DialogueFillerBridge {
            previous_word: previous.text.clone(),
            next_word: next.text.clone(),
            source_start: bridge_start,
            source_end: bridge_end,
            cut_start,
            cut_end,
            available_pause_source_frames: TimeCode(available),
            maximum_pause_source_frames: maximum_pause,
            maximum_contiguous_pause_source_frames: TimeCode(maximum_contiguous),
            retained_pause_source_frames: TimeCode(left.saturating_add(right)),
            measurement,
        });
    }
    bridges
}

fn filler_run(words: &[kinewright_core::TranscriptWord]) -> Option<Range<TimeCode>> {
    let (previous, rest) = words.split_first()?;
    let (next, fillers) = rest.split_last()?;
    if words
        .iter()
        .any(|word| word.source_start < TimeCode::ZERO || word.source_end <= word.source_start)
    {
        return None;
    }
    // Adjacent fillers can share a frame after rounding.
    let start = fillers.iter().map(|word| word.source_start).min()?;
    let end = fillers.iter().map(|word| word.source_end).max()?;
    (previous.source_end <= start && end <= next.source_start).then_some(start..end)
}

fn bridge_edges(
    silences: &AssetSilences,
    run: &Range<TimeCode>,
    gap: Range<TimeCode>,
) -> (TimeCode, TimeCode, &'static str) {
    let left = silences
        .spans
        .iter()
        .filter(|span| span.source_start < run.start && span.source_end >= run.start)
        .map(|span| span.source_start)
        .min();
    let right = silences
        .spans
        .iter()
        .filter(|span| span.source_start <= run.end && span.source_end > run.end)
        .map(|span| span.source_end)
        .max();
    match (left, right) {
        (Some(start), Some(end)) => (start, end, "acoustic_silence"),
        _ => (gap.start, gap.end, "transcript_bounds"),
    }
}

pub(super) fn dialogue_selection(
    asset: &MediaAsset,
    transcript: &AssetTranscript,
    silences: &AssetSilences,
    minimum_silence_source_frames: TimeCode,
    remove_fillers: bool,
    pacing: DialoguePacingSettings,
    source_range: Range<TimeCode>,
) -> DialogueSelection {
    let mut speech = Vec::new();
    let mut fillers = Vec::new();
    for word in &transcript.words {
        let range =
            word.source_start.max(source_range.start)..word.source_end.min(source_range.end);
        if range.is_empty() {
            continue;
        }
        if remove_fillers && is_filler_word(&word.text) {
            fillers.push(range);
        } else {
            speech.push(range);
        }
    }
    let mut protected = merge_ranges(speech, TimeCode::ZERO);
    let fillers = merge_ranges(fillers, TimeCode::ZERO);
    let mut filler_bridges = dialogue_filler_bridges(
        transcript,
        silences,
        pacing
            .maximum_filler_bridge_pause
            .filter(|_| remove_fillers),
        minimum_silence_source_frames,
        &source_range,
    );
    filler_bridges.sort_by_key(|bridge| bridge.source_start);
    let mut previous_end = source_range.start;
    filler_bridges.retain(|bridge| {
        if bridge.source_start < previous_end {
            return false;
        }
        previous_end = bridge.source_end;
        true
    });
    if !filler_bridges.is_empty() {
        protected.extend(
            filler_bridges
                .iter()
                .map(|bridge| bridge.source_start..bridge.source_end),
        );
        protected = merge_ranges(protected, TimeCode::ZERO);
    }
    let silence_cuts = silences
        .spans
        .iter()
        .filter(|span| {
            span.source_end.0.saturating_sub(span.source_start.0) >= minimum_silence_source_frames.0
        })
        .flat_map(|span| {
            crate::silence::shrink_silence_span_for_cutting_with_transcript(
                *span,
                asset.fps,
                Some(&transcript.words),
            )
        })
        .flat_map(|span| uncovered(span.source_start..span.source_end, &protected))
        .filter_map(|span| {
            let before = pacing.retained_pause.0 / 2;
            let after = pacing.retained_pause.0.saturating_sub(before);
            let start = TimeCode(span.start.0.saturating_add(before));
            let end = TimeCode(span.end.0.saturating_sub(after));
            (end > start).then_some(start..end)
        })
        .collect();
    let silence_cuts = merge_ranges(silence_cuts, TimeCode::ZERO);
    let mut cuts = Vec::new();
    for gap in uncovered(source_range.clone(), &protected) {
        let mut ordinary = overlapping(&silence_cuts, &gap).to_vec();
        ordinary.extend(overlapping(&fillers, &gap).iter().map(|filler| {
            TimeCode(filler.start.0.saturating_sub(pacing.filler_padding.0))
                ..TimeCode(filler.end.0.saturating_add(pacing.filler_padding.0))
        }));
        for cut in &mut ordinary {
            cut.start = cut.start.max(gap.start);
            cut.end = cut.end.min(gap.end);
        }
        cuts.extend(merge_ranges(ordinary, pacing.retained_pause));
    }
    cuts.extend(
        filler_bridges
            .iter()
            .map(|bridge| bridge.cut_start..bridge.cut_end),
    );
    let cuts = merge_ranges(cuts, TimeCode::ZERO);
    DialogueSelection {
        asset_id: asset.id,
        kept_source_ranges: uncovered(source_range, &cuts),
        filler_bridges,
    }
}

fn merge_ranges(mut ranges: Vec<Range<TimeCode>>, join_gap: TimeCode) -> Vec<Range<TimeCode>> {
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged = Vec::<Range<TimeCode>>::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut()
            && range.start.0 <= previous.end.0.saturating_add(join_gap.0)
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn overlapping<'a>(
    merged: &'a [Range<TimeCode>],
    range: &Range<TimeCode>,
) -> &'a [Range<TimeCode>] {
    if range.is_empty() {
        return &[];
    }
    let start = merged.partition_point(|span| span.end <= range.start);
    let end = merged.partition_point(|span| span.start < range.end);
    &merged[start..end]
}

fn uncovered(range: Range<TimeCode>, merged: &[Range<TimeCode>]) -> Vec<Range<TimeCode>> {
    let mut kept = Vec::new();
    let mut cursor = range.start;
    for cut in overlapping(merged, &range) {
        if cut.start > cursor {
            kept.push(cursor..cut.start);
        }
        cursor = cut.end;
    }
    if cursor < range.end {
        kept.push(cursor..range.end);
    }
    kept
}

/// AU2 §6.2: the one spelling of a spectrum mix point in the agent's text,
/// so the header line and the structured `report.point` cannot drift. AU5
/// §4.1 reuses it for `get_audio_repair`, which is why it is `pub(crate)`.
pub(crate) fn render_mix_spectrum_point(point: MixSpectrumPoint) -> String {
    match point {
        MixSpectrumPoint::Master => "master".to_owned(),
        MixSpectrumPoint::Track(track) => format!("track {track}"),
        MixSpectrumPoint::Bus(bus) => format!("bus {bus}"),
    }
}

/// AU2 §6.2: an ISO nominal centre in tenths of a hertz as the shortest exact
/// decimal, so band 3 reads `31.5` and band 8 reads `1000`.
pub(super) fn render_band_center_hertz(tenths: u32) -> String {
    if tenths.is_multiple_of(10) {
        (tenths / 10).to_string()
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

pub(super) fn render_asset_beats(
    asset: AssetId,
    status: &BeatStatus,
    minimum_strength_basis_points: u16,
) -> CallToolResult {
    match status {
        BeatStatus::NotRequested => {
            success_text(format!("asset {asset} beats status=not-requested"))
        }
        BeatStatus::Queued => success_text(format!("asset {asset} beats status=queued")),
        BeatStatus::Hashing => success_text(format!("asset {asset} beats status=hashing")),
        BeatStatus::Analyzing { progress_percent } => success_text(progress_percent.map_or_else(
            || format!("asset {asset} beats status=analyzing"),
            |progress| format!("asset {asset} beats status=analyzing progress={progress}%"),
        )),
        BeatStatus::NoAudio => success_text(format!("asset {asset} beats: no audio stream")),
        BeatStatus::Cancelled => success_text(format!("asset {asset} beats status=cancelled")),
        BeatStatus::Failed(error) => {
            error_text(format!("asset {asset} beats status=failed error={error:?}"))
        }
        BeatStatus::Ready(beats) => {
            let selected = beats
                .beats
                .iter()
                .copied()
                .filter(|beat| beat.strength_basis_points >= minimum_strength_basis_points)
                .collect::<Vec<_>>();
            let mut output = format!(
                "asset {asset} beats fps={}/{} bpm={:.3} min_strength={:.2}% onsets={}\n",
                beats.source_fps.numerator(),
                beats.source_fps.denominator(),
                f64::from(beats.estimated_bpm_milli) / 1_000.0,
                f64::from(minimum_strength_basis_points) / 100.0,
                selected.len()
            );
            for beat in &selected {
                let _ = writeln!(
                    output,
                    "{}f strength={:.2}%",
                    beat.source_frame.0,
                    f64::from(beat.strength_basis_points) / 100.0
                );
            }
            output.pop();
            success_structured(
                output,
                serde_json::json!({
                    "asset_id": asset.0,
                    "source_fps": beats.source_fps,
                    "estimated_bpm_milli": beats.estimated_bpm_milli,
                    "minimum_strength_basis_points": minimum_strength_basis_points,
                    "beats": selected,
                }),
            )
        }
    }
}

pub(super) fn render_timeline_beats(
    document: &Document,
    range: &std::ops::Range<TimeCode>,
    beats: &[TimelineBeat],
    pending: &[u64],
) -> String {
    let mut output = format!(
        "timeline beats range={}..{} fps={}/{} onsets={} pending_assets={pending:?}\n",
        range.start.0,
        range.end.0,
        document.fps.numerator(),
        document.fps.denominator(),
        beats.len()
    );
    for beat in beats {
        let _ = writeln!(
            output,
            "clip={} asset={} project={}f source={}f strength={:.2}% bpm={:.3}",
            beat.clip,
            beat.asset,
            beat.project_frame.0,
            beat.source_frame.0,
            f64::from(beat.strength_basis_points) / 100.0,
            f64::from(beat.estimated_bpm_milli) / 1_000.0,
        );
    }
    output.pop();
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::tests::{recording, shifted_split};
    use kinewright_core::{TrackId, TrackMix};

    #[test]
    fn sample_projection_beat_readiness_and_music_overlap() {
        let mut document = recording();
        let asset = AssetId(4);
        let last = TimeCode(89)..TimeCode(90);
        assert_eq!(beat_pacing_assets(&document), BTreeSet::from([asset]));
        assert!(timeline_contains_asset(&document, asset, &last));
        shifted_split(&mut document);
        assert_eq!(beat_pacing_assets(&document), BTreeSet::from([asset]));
        assert!(timeline_contains_asset(&document, asset, &last));
        assert!(!timeline_contains_asset(
            &document,
            asset,
            &(TimeCode(90)..TimeCode(91))
        ));
        assert!(!timeline_contains_asset(&document, AssetId(5), &last));
        let beat = TimelineBeat {
            asset,
            track: TrackId(7),
            clip: document.tracks[0].clips[1].id,
            source_frame: TimeCode(119),
            project_frame: TimeCode(89),
            strength_basis_points: 9_000,
            estimated_bpm_milli: 120_000,
        };
        assert_eq!(audible_sample_beats(&document, vec![beat]), [beat]);
        assert!(matches!(
            beat_pacing_plan(
                &document, beat.clip, None, &[beat], &TimelineBeatAnalysisState::Ready,
                0, TimeCode(1),
            ),
            Err(kinewright_core::CreatorPlanError::NonMediaClip(id)) if id == beat.clip
        ));
        document.tracks[0].clips[1].enabled = false;
        assert!(audible_sample_beats(&document, vec![beat]).is_empty());
        assert_eq!(beat_pacing_assets(&document), BTreeSet::from([asset]));
        document.tracks[0].clips[1].enabled = true;
        let mut mix = TrackMix::neutral(TrackId(7));
        mix.mute = true;
        document.audio_mix.tracks.push(mix);
        assert!(beat_pacing_assets(&document).is_empty());
        assert!(!timeline_contains_asset(&document, asset, &last));
    }
}
