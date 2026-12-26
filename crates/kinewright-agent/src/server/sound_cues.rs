use kinewright_core::{
    AssetId, ClipId, Document, ExportCancellation, MarkerId, TimeCode, TimelineRevision, TrackId,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{sync::mpsc, time::Duration};

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};
use crate::sound_cue::{self, Cue};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    asset_id: AssetId,
    target: Target,
    #[serde(default)]
    exact: bool,
    #[serde(default)]
    fade_out_samples: u64,
    #[serde(default)]
    impact_sample: u64,
    gain_tenth_db: Option<i32>,
    #[serde(default)]
    fade_out_frames: TimeCode,
    track_id: Option<TrackId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum Target {
    Frame {
        frame: TimeCode,
    },
    Marker {
        marker_id: MarkerId,
    },
    Clip {
        clip_id: ClipId,
        clip_local_frame: TimeCode,
    },
}

impl Target {
    fn frame(&self, document: &Document, exact: bool) -> Result<TimeCode, String> {
        match *self {
            Self::Frame { frame } => Ok(frame),
            Self::Marker { marker_id } => document
                .marker(marker_id)
                .map(|marker| marker.position)
                .ok_or_else(|| format!("No marker {marker_id} on this timeline.")),
            Self::Clip {
                clip_id,
                clip_local_frame,
            } => {
                let clip = document
                    .clip(clip_id)
                    .ok_or_else(|| format!("No clip {clip_id} on this timeline."))?;
                let duration = document.clip_duration(clip).map_err(|e| e.to_string())?;
                if !(TimeCode::ZERO..duration).contains(&clip_local_frame) {
                    return Err(format!(
                        "Choose a clip_local_frame from 0 through {} for clip {clip_id}.",
                        duration.0 - 1
                    ));
                }
                if exact && (!clip.is_enabled_at(clip_local_frame) || !clip.plays_in_real_time()) {
                    return Err("Choose an enabled clip playing at normal speed.".into());
                }
                clip.timeline_start
                    .checked_add(clip_local_frame)
                    .ok_or_else(|| "Target frame exceeds the timeline clock.".into())
            }
        }
    }
}

impl KinewrightMcp {
    pub(super) fn plan_sound_cue(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if request.expected_revision != revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let frame = match request.target.frame(&document, request.exact) {
            Ok(frame) => frame,
            Err(error) => return Ok(error_text(error)),
        };
        let cue = Cue {
            asset: request.asset_id,
            target: frame,
            impact_sample: request.impact_sample,
            gain_tenth_db: request
                .gain_tenth_db
                .unwrap_or(sound_cue::DEFAULT_GAIN_TENTH_DB),
            fade_out_frames: request.fade_out_frames,
            track: request.track_id,
        };
        let recording = if request.exact {
            if request.fade_out_frames != TimeCode::ZERO {
                return Ok(error_text("Use fade_out_samples for exact placement."));
            }
            let Some(asset) = document.asset(cue.asset) else {
                return Ok(error_text(format!("asset {} does not exist", cue.asset)));
            };
            let recording = self.measure_cue(asset, revision);
            let (current, latest) = self.snapshot()?;
            if current != revision {
                return Ok(revision_conflict_text(revision, current));
            }
            if latest.asset(cue.asset) != Some(asset) {
                return Ok(error_text("The recording has changed."));
            }
            match recording {
                Ok(recording) => Some(recording),
                Err(error) => return Ok(error_text(error)),
            }
        } else {
            if request.fade_out_samples != 0 {
                return Ok(error_text("Sample fades require exact placement."));
            }
            None
        };
        let planned = match &recording {
            Some(sound) => sound_cue::plan_exact(&document, cue, sound, request.fade_out_samples),
            None => sound_cue::plan(&document, cue),
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let mut body = json!({
            "timeline_revision":revision, "asset_id":cue.asset, "target_frame":frame,
            "impact_sample":cue.impact_sample, "sample_rate":sound_cue::SAMPLE_RATE,
            "alignment_error_samples":plan.alignment_error_samples,
            "placement":{"at":plan.at,"track_id":plan.track,"creates_track":plan.creates_track,
                "gain_tenth_db":cue.gain_tenth_db,"fade_out_frames":cue.fade_out_frames},
            "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
        });
        let message = if let (Some(sound), Some(at)) = (recording, plan.at_sample) {
            body["target_sample"] = json!(at + cue.impact_sample);
            body["placement"]["at_sample"] = json!(at);
            body["placement"]["fade_out_samples"] = json!(request.fade_out_samples);
            body["placement"]["duration_samples"] = json!(sound.samples());
            body["stream_index"] = json!(sound.stream());
            format!(
                "Prepared sound cue {} on track {} at sample {at} (48 kHz). Hit on frame {frame}. Review before committing.",
                prepared.id, plan.track
            )
        } else {
            format!(
                "Prepared sound cue {} on track {} at frame {}. Impact error {:+} samples at 48 kHz (positive means late). Review before committing.",
                prepared.id, plan.track, plan.at, plan.alignment_error_samples
            )
        };
        Ok(success_structured(message, body))
    }

    fn measure_cue(
        &self,
        asset: &kinewright_core::MediaAsset,
        revision: TimelineRevision,
    ) -> Result<sound_cue::Recording, String> {
        let cancel = ExportCancellation::for_agent_request();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let signal = cancel.clone();
            let analysis = self.analysis.clone();
            scope.spawn(move || {
                let _ = tx.send(sound_cue::Recording::measure(
                    analysis.as_ref(),
                    asset,
                    &signal,
                ));
            });
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(result) => return result,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("Could not measure the recording.".into());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if !self.snapshot().is_ok_and(|(now, _)| now == revision) {
                            cancel.cancel();
                            return Err("The timeline changed.".into());
                        }
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{BASE64, ConfirmationBroker, Core};
    use base64::Engine as _;
    use kinewright_core::{
        Analysis, Command, Marker, MediaSourceOrigin, Operation, Rational, SolidColor, Track,
        TrackKind,
    };
    use kinewright_media::{
        FfmpegMediaEngine,
        test_support::{GeneratedMedia, TempDirectory, wav_f32},
    };
    use rmcp::model::CallToolRequestParams;
    use serde_json::Value;
    use std::sync::Arc;

    #[test]
    fn sound_cue_descriptor_offers_precision_but_no_override_for_measured_length() {
        let tools = KinewrightMcp::capability_tools().unwrap();
        let cue = tools
            .iter()
            .find(|tool| tool.name == "plan_sound_cue")
            .unwrap();
        let properties = &cue.input_schema["properties"];
        assert_eq!(properties["exact"]["default"], false);
        assert_eq!(properties["fade_out_samples"]["default"], 0);
        assert!(properties.get("decoded_frames").is_none());
        println!("CUE_DESCRIPTOR {}", serde_json::to_string(cue).unwrap());
    }

    fn call(service: &KinewrightMcp, name: &'static str, args: Value) -> CallToolResult {
        let (tool, args) = if name == "commit_edit_plan" {
            (name, args)
        } else {
            ("invoke_capability", json!({"name":name,"arguments":args}))
        };
        service
            .call_blocking(
                CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
            )
            .unwrap()
    }

    fn review_plan(service: &KinewrightMcp, plan: &Value, revision: u64) -> CallToolResult {
        call(
            service,
            "get_review_range",
            json!({
                "expected_revision":revision, "plan_id":plan,
                "range":{"start":64,"end":67}, "format":"frames_and_audio"
            }),
        )
    }

    fn hit(service: &KinewrightMcp, plan: &Value, revision: u64) -> usize {
        let review = review_plan(service, plan, revision);
        let data = &review
            .content
            .iter()
            .find_map(|block| block.as_audio())
            .unwrap_or_else(|| panic!("{review:?}"))
            .data;
        let wav = BASE64.decode(data).unwrap();
        let impulses = wav[44..]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, pair)| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() > 100)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(impulses.len(), 1);
        impulses[0] + 64 * 1_600
    }

    fn fixture() -> (
        GeneratedMedia,
        Document,
        KinewrightMcp,
        kinewright_core::LegacyMediaGrant,
    ) {
        let mut samples = vec![0.0; 16_013];
        samples[2_304] = 0.8;
        let file = GeneratedMedia::from_bytes("cue", "wav", &wav_f32(&samples, 48_000, 1));
        let engine = Arc::new(
            FfmpegMediaEngine::new_with_test_data_dir(
                FfmpegMediaEngine::test_gpu_context().unwrap(),
                TempDirectory::new("cue"),
            )
            .unwrap(),
        );
        let grant = MediaSourceOrigin::new_project().legacy_media().unwrap();
        let media = engine.legacy_media(grant.clone(), Arc::new(Document::default()));
        let mut asset = media.probe(file.path()).unwrap();
        asset.id = AssetId(2);
        let mut document = Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            media_pool: vec![asset],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            }],
            ..Document::default()
        };
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(60),
            duration: TimeCode(10),
            color: SolidColor::default(),
        }
        .apply(&mut document)
        .unwrap();
        Operation::AddMarker {
            marker: Marker {
                id: MarkerId(1),
                position: TimeCode(65),
                label: "Hit".into(),
                color_token: 0,
            },
        }
        .apply(&mut document)
        .unwrap();
        let core = Core::for_test(document.clone()).unwrap();
        let service = KinewrightMcp::new(core, media.clone(), media, ConfirmationBroker::default());
        (file, document, service, grant)
    }

    #[test]
    fn sound_cue_audition_and_commit_preserve_the_exact_impulse_and_tail() {
        let (_file, document, service, _) = fixture();
        let mut args = json!({"expected_revision":0,"asset_id":2,"impact_sample":2304,
            "target":{"frame":65}});
        let legacy = call(&service, "plan_sound_cue", args.clone())
            .structured_content
            .unwrap();
        assert_eq!(legacy["alignment_error_samples"], 704);
        assert_eq!(
            hit(&service, &legacy["prepared_edit_plan"]["plan_id"], 0),
            104_704
        );

        args["exact"] = json!(true);
        args["fade_out_samples"] = json!(507);
        for target in [
            json!({"marker_id":1}),
            json!({"clip_id":1,"clip_local_frame":5}),
        ] {
            args["target"] = target;
            let result = call(&service, "plan_sound_cue", args.clone());
            assert_eq!(result.structured_content.unwrap()["target_sample"], 104_000);
        }
        args["target"] = json!({"frame":65});
        let reply = call(&service, "plan_sound_cue", args.clone());
        let body = reply
            .structured_content
            .as_ref()
            .unwrap_or_else(|| panic!("{reply:?}"));
        assert_eq!(body["alignment_error_samples"], 0);
        assert_eq!(body["placement"]["at_sample"], 101_696);
        assert_eq!(body["target_sample"], 104_000);
        let id = &body["prepared_edit_plan"]["plan_id"];
        assert_eq!(hit(&service, id, 0), 104_000);
        assert_eq!(*service.snapshot().unwrap().1, document);
        let commit = json!({"expected_revision":0,"plan_id":id});
        assert_eq!(
            call(&service, "commit_edit_plan", commit.clone()).is_error,
            Some(false)
        );
        let (revision, placed) = service.snapshot().unwrap();
        assert_eq!(placed.tracks[0], document.tracks[0]);
        let clip = placed.clip(ClipId(2)).unwrap();
        let audio = clip.sample_audio().unwrap();
        assert_eq!(audio.source, 0..16_013);
        assert_eq!(audio.envelope().unwrap().fade_out, 507);
        assert_eq!(clip.audio_gain_tenth_db, -140);
        assert_eq!(
            placed.timeline().audio_end(placed.duration, 48_000),
            117_709
        );
        assert_eq!(hit(&service, &Value::Null, revision.0), 104_000);
        assert_eq!(
            call(&service, "commit_edit_plan", commit).is_error,
            Some(true)
        );
        assert_eq!(call(&service, "plan_sound_cue", args).is_error, Some(true));
        service.core.request(Command::Undo).unwrap();
        assert_eq!(*service.snapshot().unwrap().1, document);
    }

    fn exact_plan(service: &KinewrightMcp) -> Value {
        let result = call(
            service,
            "plan_sound_cue",
            json!({"expected_revision":0,"asset_id":2,"target":{"frame":65},
                "impact_sample":2304,"exact":true}),
        );
        let body = result.structured_content.unwrap();
        assert_eq!(body["target_sample"], 104_000);
        body["prepared_edit_plan"]["plan_id"].clone()
    }

    #[test]
    fn sound_cue_rechecks_the_recording_at_review_and_commit_and_can_retry() {
        let (file, document, service, _) = fixture();
        let original = std::fs::read(file.path()).unwrap();
        let id = exact_plan(&service);
        let commit = json!({"expected_revision":0,"plan_id":id});
        for length in [128, 16_013] {
            std::fs::write(file.path(), wav_f32(&vec![0.25; length], 48_000, 1)).unwrap();
            let submit = call(&service, "commit_edit_plan", commit.clone());
            assert_eq!(
                submit.is_error,
                Some(true),
                "commit accepted {length} samples"
            );
            let review = review_plan(&service, &id, 0);
            assert_eq!(
                review.is_error,
                Some(true),
                "review accepted {length} samples"
            );
            assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));
            assert_eq!(*service.snapshot().unwrap().1, document);
        }
        std::fs::write(file.path(), original).unwrap();
        assert_eq!(hit(&service, &id, 0), 104_000);
        assert_eq!(
            call(&service, "commit_edit_plan", commit).is_error,
            Some(false)
        );
        service.core.request(Command::Undo).unwrap();
        assert_eq!(*service.snapshot().unwrap().1, document);
    }

    fn add_marker(core: &Core) {
        core.request(Command::Do(Operation::AddMarker {
            marker: Marker {
                id: MarkerId(2),
                position: TimeCode(66),
                label: "Other".into(),
                color_token: 0,
            },
        }))
        .unwrap();
    }

    #[test]
    fn sound_cue_cannot_commit_a_cancelled_source_check() {
        let (_file, document, service, _) = fixture();
        let id = exact_plan(&service);
        let cancel = kinewright_core::AgentCancel::default();
        cancel.cancel();
        let submit = cancel.scope(|| {
            call(
                &service,
                "commit_edit_plan",
                json!({"expected_revision":0,"plan_id":id}),
            )
        });
        assert_eq!(submit.is_error, Some(true));
        assert_eq!(*service.snapshot().unwrap().1, document);
    }

    #[test]
    fn sound_cue_discards_a_source_check_after_cancellation_or_a_revision_change() {
        let (_file, _, service, grant) = fixture();
        let id = exact_plan(&service);
        for edit in [false, true] {
            let args = json!({"expected_revision":0,"plan_id":id});
            let hold = grant.hold_work();
            let cancel = kinewright_core::AgentCancel::default();
            std::thread::scope(|scope| {
                let worker =
                    scope.spawn(|| cancel.scope(|| call(&service, "commit_edit_plan", args)));
                hold.wait(1);
                if edit {
                    add_marker(&service.core);
                } else {
                    cancel.cancel();
                }
                let before = service.snapshot().unwrap();
                drop(hold);
                let reply = worker.join().unwrap();
                assert_eq!(reply.is_error, Some(true));
                if edit {
                    assert!(
                        reply.content[0]
                            .as_text()
                            .unwrap()
                            .text
                            .contains("revision")
                    );
                }
                assert_eq!(service.snapshot().unwrap(), before);
            });
        }
    }

    #[test]
    fn sound_cue_checks_sample_sources_even_in_an_unshown_composite() {
        let (file, document, service, _) = fixture();
        let shot = document.next_composite_id().unwrap();
        let track = TrackId(2);
        let operations = vec![
            Operation::AddComposite {
                composite: shot,
                name: "Hit".into(),
            },
            Operation::AddTrack {
                track: Track {
                    id: track,
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .inside(shot),
            Operation::AddSampleAudio {
                track,
                asset: AssetId(2),
                at: 101_696,
                source: 0..16_013,
                decoded_frames: 16_013,
            }
            .inside(shot),
        ];
        let plan = service
            .prepare_operations(TimelineRevision(0), &document, operations)
            .unwrap();
        let id = json!(plan.id);
        assert_eq!(review_plan(&service, &id, 0).is_error, Some(false));
        std::fs::write(file.path(), wav_f32(&vec![0.0; 16_013], 48_000, 1)).unwrap();
        let review = review_plan(&service, &id, 0);
        let submit = call(
            &service,
            "commit_edit_plan",
            json!({"expected_revision":0,"plan_id":id}),
        );
        assert_eq!(review.is_error, Some(true), "review skipped the shot");
        assert_eq!(submit.is_error, Some(true), "commit skipped the shot");
        assert_eq!(*service.snapshot().unwrap().1, document);
    }

    #[test]
    fn sound_cue_refuses_unknown_bounds_changed_content_and_invalid_clip_targets() {
        let (file, mut document, service, _) = fixture();
        let mut args =
            json!({"expected_revision":0,"asset_id":2,"target":{"frame":65},"exact":true});
        args["decoded_frames"] = json!(20);
        assert!(serde_json::from_value::<Request>(args.clone()).is_err());
        args.as_object_mut().unwrap().remove("decoded_frames");
        let target = Target::Clip {
            clip_id: ClipId(1),
            clip_local_frame: TimeCode(5),
        };
        document.tracks[0].clips[0].enabled = false;
        assert!(target.frame(&document, true).is_err());
        document.tracks[0].clips[0].enabled = true;
        document.tracks[0].clips[0].speed_percent = 50;
        assert!(target.frame(&document, true).is_err());
        std::fs::write(file.path(), wav_f32(&[0.0; 128], 48_000, 1)).unwrap();
        assert_eq!(call(&service, "plan_sound_cue", args).is_error, Some(true));
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));
    }

    #[test]
    fn sound_cue_rejects_a_measurement_that_crosses_a_revision() {
        let (_file, _, service, grant) = fixture();
        let hold = grant.hold_work();
        let core = service.core.clone();
        let worker = std::thread::spawn(move || {
            call(
                &service,
                "plan_sound_cue",
                json!({
                    "expected_revision":0,"asset_id":2,"target":{"frame":65},"exact":true
                }),
            )
        });
        hold.wait(1);
        add_marker(&core);
        drop(hold);
        let result = worker.join().unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("revision")
        );
    }
}
