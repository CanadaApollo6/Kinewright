mod hdr_queue {
    use super::{
        CallToolRequestParams, CallToolResult, ConfirmationBroker, Core, ExportJobRecord,
        ExportQueue, KinewrightMcp, McpError, in2_investigator_service, invoke_in_background,
        wait_for_request,
    };
    use kinewright_core::{
        ColorContext, Command, Document, Operation, RefusedMedia, SolidColor, TimeCode, Track,
        TrackId, TrackKind,
    };
    use kinewright_media::{
        FfmpegMediaEngine,
        test_support::{TempDirectory, ffprobe_executable},
    };
    use serde_json::{Value, json};
    use std::{
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };

    const QUEUE: &str = "queue_export";
    const CHECK: &str = "get_delivery_conformance";

    fn service(color_context: ColorContext) -> KinewrightMcp {
        let mut document = Document {
            resolution: (64, 64),
            color_context,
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
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(6),
            color: SolidColor {
                r: 255,
                g: 255,
                b: 255,
            },
        }
        .apply(&mut document)
        .unwrap();
        let mut server = KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            Arc::new(RefusedMedia),
            Arc::new(RefusedMedia),
            ConfirmationBroker::with_timeout(Duration::from_secs(5)),
        );
        server.export_queue =
            Some(ExportQueue::new(Arc::new(RefusedMedia), Arc::new(RefusedMedia)).unwrap());
        server
    }

    fn invoke(name: &str, arguments: &Value) -> CallToolRequestParams {
        CallToolRequestParams::new("invoke_capability").with_arguments(
            json!({"name": name, "arguments": arguments})
                .as_object()
                .unwrap()
                .clone(),
        )
    }

    fn call(server: &KinewrightMcp, name: &str, args: &Value) -> Result<CallToolResult, McpError> {
        server.call_exposed_blocking(invoke(name, args))
    }

    fn success(server: &KinewrightMcp, name: &str, args: &Value) -> Value {
        let reply = call(server, name, args).unwrap();
        assert_eq!(reply.is_error, Some(false), "{name} {reply:?}");
        reply.structured_content.unwrap()
    }

    #[test]
    fn profiles_and_schema_offer_hdr_without_changing_sdr_defaults() {
        let tools = KinewrightMcp::capability_tools().unwrap();
        println!(
            "registry={:?} served={:?}",
            crate::runtime::ToolSurfaceMetrics::measure(&tools),
            crate::runtime::ToolSurfaceMetrics::measure(&KinewrightMcp::served_tools().unwrap())
        );
        for name in [CHECK, QUEUE] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let schema = &tool.input_schema;
            for field in ["delivery_lane", "delivery_bit_depth"] {
                assert!(schema["properties"].get(field).is_some());
                assert!(
                    !schema["required"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(field))
                );
            }
        }
        let sdr = service(ColorContext::sdr_rec709());
        let listed = success(&sdr, "get_delivery_profiles", &json!({}));
        assert!(listed.get("delivery_lanes").is_none());
        let report = success(&sdr, CHECK, &json!({"profile":"source_master"}));
        assert!(report.get("delivery_lane").is_none());
        assert_eq!(report["report"]["delivery_bit_depth"], "eight");
        assert_eq!(report["delivery_color"]["transfer"], "bt709");
        let hdr = service(ColorContext::hdr_rec2020());
        let listed = success(&hdr, "get_delivery_profiles", &json!({}));
        assert_eq!(
            listed["delivery_lanes"],
            json!([
                {"id":"sdr_from_hdr", "delivery_bit_depths":["eight", "ten"]},
                {"id":"youtube_hlg", "delivery_bit_depths":["ten"]}
            ])
        );
        let youtube = listed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|profile| profile["id"] == "youtube_1080p")
            .unwrap();
        for profile in [youtube["id"].clone(), json!("youtube1080p")] {
            let checked = success(
                &hdr,
                CHECK,
                &json!({"profile":profile,"delivery_lane":"youtube_hlg"}),
            );
            assert_eq!(checked["report"]["resolution"], json!([1920, 1080]));
            assert_eq!(checked["report"]["profile"], "youtube1080p");
        }
        let report = success(
            &hdr,
            CHECK,
            &json!({"profile":"square_social", "delivery_lane":"youtube_hlg"}),
        );
        assert_eq!(report["report"]["resolution"], json!([1080, 1080]));
        assert_eq!(report["report"]["delivery_bit_depth"], "ten");
        assert_eq!(report["delivery_color"]["transfer"], "arib_std_b67");
    }

    #[test]
    fn invalid_lanes_are_refused_before_confirmation_or_admission() {
        let data = TempDirectory::new("invalid-lanes");
        let hdr = service(ColorContext::hdr_rec2020());
        let sdr = service(ColorContext::sdr_rec709());
        for tool in [CHECK, QUEUE] {
            let mut args = json!({"profile":"source_master"});
            if tool == QUEUE {
                args["expected_revision"] = json!(0);
                args["output_path"] = json!(data.path("refused.mp4"));
                args["overwrite"] = json!(true);
            }
            args["delivery_bit_depth"] = json!("twelve");
            assert_eq!(
                call(&hdr, tool, &args).unwrap_err().code,
                rmcp::model::ErrorCode::INVALID_PARAMS
            );
            args.as_object_mut().unwrap().remove("delivery_bit_depth");
            for lane in ["youtube_pq", "hlg", "unknown"] {
                args["delivery_lane"] = json!(lane);
                let error = call(&hdr, tool, &args).unwrap_err();
                assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            }
            for (server, lane, field) in [
                (&sdr, "sdr_from_hdr", "delivery_lane"),
                (&sdr, "youtube_hlg", "delivery_lane"),
                (&hdr, "preview_sdr", "delivery_lane"),
                (&hdr, "youtube_hlg", "delivery_bit_depth"),
            ] {
                args["delivery_lane"] = json!(lane);
                if field == "delivery_bit_depth" {
                    args["delivery_bit_depth"] = json!("eight");
                }
                let reply = call(server, tool, &args).unwrap();
                assert_eq!(reply.is_error, Some(true), "{reply:?}");
                let refusal = reply.structured_content.unwrap();
                assert_eq!(refusal["code"], "unsupported_delivery_color");
                assert_eq!(refusal["details"]["field"], field);
                for key in ["observed", "allowed", "recovery_action"] {
                    assert!(!refusal["details"][key].is_null());
                }
            }
        }
        for server in [sdr, hdr] {
            assert!(server.export_queue.as_ref().unwrap().list().is_empty());
            assert!(server.confirmations.pending_requests().is_empty());
        }
        assert!(!data.path("refused.mp4").exists());
    }

    #[test]
    fn overwrite_review_expires_when_the_timeline_changes_and_confined_sessions_cannot_queue() {
        let data = TempDirectory::new("hdr-review");
        let path = data.path("review.mp4");
        std::fs::write(&path, b"keep").unwrap();
        let args = json!({"profile":"source_master","expected_revision":0,"output_path":path,
            "overwrite":true,"delivery_lane":"youtube_hlg"});
        let (investigator, _, _) = in2_investigator_service();
        let reply = call(&investigator, QUEUE, &args).unwrap();
        assert!(
            reply.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("investigator session")
        );
        let server = service(ColorContext::hdr_rec2020());
        let mut confined = server.clone();
        confined.host_scoped = true;
        let reply = call(&confined, QUEUE, &args).unwrap();
        assert!(
            reply.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("root_refused")
        );
        let pending = invoke_in_background(server.clone(), invoke(QUEUE, &args));
        let request = wait_for_request(&server.confirmations);
        assert_eq!(request.tool_name, QUEUE);
        server
            .core
            .request(Command::Do(Operation::SetTrackSyncLock {
                track: TrackId(1),
                locked: false,
            }))
            .unwrap();
        assert!(server.confirmations.approve(request.id));
        let reply = pending
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(reply.is_error, Some(true));
        assert!(
            reply.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("revision conflict")
        );
        assert!(server.export_queue.as_ref().unwrap().list().is_empty());
        assert_eq!(std::fs::read(path).unwrap(), b"keep");
    }

    #[test]
    fn failed_hlg_encode_keeps_selection_without_publishing_measurements() {
        let data = TempDirectory::new("hdr-backend-error");
        let server = service(ColorContext::hdr_rec2020());
        let path = data.path("refused.mp4");
        let queued = success(
            &server,
            QUEUE,
            &json!({
                "profile": "source_master", "output_path": path, "expected_revision": 0,
                "delivery_lane": "youtube_hlg",
            }),
        );
        let job = terminal(&server, &queued["job"]["id"]);
        assert_eq!(job["state"], "failed", "{job}");
        assert_eq!(
            job["error"],
            kinewright_core::MediaError::MediaAdmissionRequired.to_string()
        );
        assert_eq!(job["delivery_lane"], "youtube_hlg");
        assert_eq!(job["delivery_bit_depth"], "ten");
        for field in ["verification", "programme_light", "audio_report"] {
            assert!(job.get(field).is_none(), "{job}");
        }
        assert!(!path.exists());
    }

    fn terminal(server: &KinewrightMcp, id: &Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let jobs = success(server, "get_export_jobs", &json!({}));
            let job = jobs["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == *id)
                .unwrap();
            match job["state"].as_str().unwrap() {
                "completed" | "failed" | "cancelled" => return job.clone(),
                "queued" | "running" if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => panic!("export did not complete: {job}"),
            }
        }
    }

    fn probe(path: &Path, format: &str, hlg: bool) {
        let result = std::process::Command::new(ffprobe_executable())
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries",
                "stream=codec_name,profile,pix_fmt,color_primaries,color_transfer,color_space,color_range",
                "-of", "json"])
            .arg(path).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let info: Value = serde_json::from_slice(&result.stdout).unwrap();
        let stream = &info["streams"][0];
        assert_eq!(stream["codec_name"], "h264");
        assert_eq!(stream["pix_fmt"], format);
        assert_eq!(stream["color_range"], "tv");
        let tags = if hlg {
            ["bt2020", "arib-std-b67", "bt2020nc"]
        } else {
            ["bt709"; 3]
        };
        for (field, expected) in ["color_primaries", "color_transfer", "color_space"]
            .into_iter()
            .zip(tags)
        {
            assert_eq!(stream[field], expected);
        }
        assert_eq!(
            stream["profile"],
            if format == "yuv420p10le" {
                "High 10"
            } else {
                "High"
            }
        );
        println!("file={stream}");
    }

    fn check_movie(path: &Path, job: Value, check: &Value, lane: &str, depth: &str, verify: bool) {
        let hlg = lane == "youtube_hlg";
        let format = if depth == "ten" {
            "yuv420p10le"
        } else {
            "yuv420p"
        };
        probe(path, format, hlg);
        let light = &job["programme_light"];
        assert_eq!(light["binding"]["lane"], lane);
        assert_eq!(light["frames_measured"], 6);
        assert_eq!(light["complete"], true);
        let expected_nits = if hlg { 203.0 } else { 88.243_641 };
        for field in [
            "max_cll_nits",
            "max_fall_nits",
            "max_frame_mean_luminance_nits",
        ] {
            assert!(
                (light[field].as_f64().unwrap() - expected_nits).abs() <= 0.5,
                "{light}"
            );
        }
        println!(
            "lane={lane} depth={depth} verify={verify} max_cll={}",
            light["max_cll_nits"]
        );
        let record: ExportJobRecord = serde_json::from_value(job).unwrap();
        let lines = super::export_job_lines(std::slice::from_ref(&record));
        assert!(lines.contains(&format!("delivery_lane={lane} delivery_bit_depth={depth}")));
        assert_eq!(record.verification.is_some(), verify, "{record:?}");
        assert_eq!(record.verification_unavailable_reason, None);
        if let Some(measured) = record.verification {
            assert!(measured.technical_pass, "{measured:?}");
            assert!(measured.tags.conforming);
            assert_eq!(json!(measured.tags.expected), check["delivery_color"]);
            assert_eq!(measured.decoded_pixel_format, format);
            assert_eq!(measured.delivery_bit_depth.as_str(), depth);
            let native = measured.comparison.decoded_ycbcr;
            assert_eq!(
                native.source,
                kinewright_core::YCbCrLegalSource::DecodedNativePlanes
            );
            for plane in [native.luma, native.cb, native.cr] {
                assert!(plane.samples_seen());
                assert_eq!((plane.below_count, plane.above_count), (0, 0));
            }
        }
    }

    #[test]
    fn queued_movies_bind_the_selected_lane_to_conformance_light_and_verification() {
        let data = TempDirectory::new("queued-hdr");
        let mut server = service(ColorContext::hdr_rec2020());
        let media = Arc::new(
            FfmpegMediaEngine::new_with_paced_test_audio(
                FfmpegMediaEngine::test_gpu_context().unwrap(),
                data.path("media"),
            )
            .unwrap()
            .into_legacy_fixture(),
        );
        server.export_queue = Some(ExportQueue::new(media.clone(), media).unwrap());
        let before = server.snapshot().unwrap();
        for (name, selection, lane, depth, normalize, verify) in [
            (
                "hlg",
                json!({"delivery_lane":"youtube_hlg"}),
                "youtube_hlg",
                "ten",
                false,
                true,
            ),
            (
                "normalized",
                json!({"delivery_lane":"youtube_hlg","delivery_bit_depth":"ten"}),
                "youtube_hlg",
                "ten",
                true,
                false,
            ),
            ("default", json!({}), "sdr_from_hdr", "eight", false, true),
            (
                "sdr-ten",
                json!({"delivery_lane":"sdr_from_hdr","delivery_bit_depth":"ten"}),
                "sdr_from_hdr",
                "ten",
                true,
                true,
            ),
        ] {
            let path = data.path(&format!("{name}.mp4"));
            let mut args = selection;
            args["profile"] = json!("source_master");
            let check = success(&server, CHECK, &args);
            assert_eq!(check["export_ready"], true, "{check}");
            assert_eq!(check["delivery_lane"], lane);
            args["expected_revision"] = json!(0);
            args["output_path"] = json!(path);
            if normalize {
                args["normalize_loudness"] = json!(true);
            }
            if !verify {
                args["verify"] = json!(false);
            }
            let admitted = success(&server, QUEUE, &args);
            let queued = &admitted["job"];
            assert_eq!(queued["delivery_bit_depth"], depth);
            assert_eq!(queued["delivery_lane"], lane);
            assert_eq!(queued["conformance"], check["report"]);
            assert!(queued.get("programme_light").is_none());
            let job = terminal(&server, &queued["id"]);
            assert_eq!(job["state"], "completed", "{job}");
            assert_eq!(job["delivery_lane"], lane);
            assert_eq!(job["delivery_bit_depth"], depth);
            assert_eq!(job["conformance"], check["report"]);
            assert_eq!(job.get("audio_report").is_some(), normalize);
            check_movie(&path, job, &check, lane, depth, verify);
        }
        assert_eq!(server.snapshot().unwrap(), before);
    }
}
