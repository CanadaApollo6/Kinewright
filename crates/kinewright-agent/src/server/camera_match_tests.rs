mod camera_match {
    use super::{
        Arc, CallToolRequestParams, CallToolResult, Command, ConfirmationBroker, Core,
        KinewrightMcp, NoopMedia,
    };
    use crate::orchestration::{
        orchestration_records::Role, policy::TaskPolicy, tasks::TaskEndpoint,
    };
    use kinewright_core::{
        ClipId, CompositeId, Document, MediaSourceOrigin, Operation, Track, TrackId, TrackKind,
        apply_batch,
    };
    use serde_json::{Value, json};
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    /// Corners of a 2 by 1.8 rectangle through a 36 mm lens on a 1920 by 1080
    /// frame, tilted 23 degrees, turned 37 and rolled 8.
    const CORNERS: [[f64; 2]; 4] = [
        [1_077.068_254_091_516_3, 957.306_746_884_129_7],
        [1_508.542_926_367_989, 664.866_055_424_571_3],
        [1_122.826_179_656_882_5, 542.452_009_254_494_8],
        [716.959_696_322_732_4, 741.697_814_753_217_6],
    ];

    fn matching(revision: &Value, clip: u64) -> Value {
        let [a, b, c, d] = CORNERS;
        json!({
            "expected_revision": revision, "clip_id": clip, "at": 3,
            "pairs": [[[a, b], [d, c]], [[b, c], [a, d]]]
        })
    }

    /// Model clips 1 and 2 on their own tracks, both in shot 1 when `nested`.
    fn models(nested: bool) -> Document {
        let mut document = Document {
            resolution: (1_920, 1_080),
            ..Document::default()
        };
        let asset = crate::shots::tests::model_with_a_screen();
        let id = asset.id;
        let mut operations = vec![Operation::AddModelAsset { asset }];
        for track in [TrackId(1), TrackId(2)] {
            operations.push(Operation::AddTrack {
                track: Track {
                    id: track,
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![],
                },
            });
            operations.push(
                serde_json::from_value(json!({"AddModelClip": {
                    "model_asset": id, "track": track, "timeline_start": 0, "duration": 30,
                    "effects": []
                }}))
                .unwrap(),
            );
        }
        if nested {
            operations.push(Operation::MakeComposite {
                composite: CompositeId(1),
                name: "Desk".into(),
                clips: vec![ClipId(1), ClipId(2)],
            });
        }
        apply_batch(&mut document, &operations).unwrap();
        document
    }

    type During = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

    struct Bench {
        core: Core,
        handler: KinewrightMcp,
        endpoint: Option<TaskEndpoint>,
        origin: MediaSourceOrigin,
        /// What happens while the proof renders.
        during: During,
        renders: Arc<AtomicUsize>,
    }

    impl Bench {
        fn new(document: Document, policy: Option<TaskPolicy>) -> Self {
            let core = Core::for_test(document).unwrap();
            let origin = MediaSourceOrigin::new_project();
            let during = During::default();
            let renders = Arc::new(AtomicUsize::new(0));
            let (act, count) = (Arc::clone(&during), Arc::clone(&renders));
            let media = Arc::new(NoopMedia {
                visual_grant: origin.legacy_media(),
                at_thumbnail: Some(Box::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    if let Some(act) = act.lock().unwrap().take() {
                        act();
                    }
                })),
                ..NoopMedia::default()
            });
            let mut handler = KinewrightMcp::new(
                core.clone(),
                media.clone(),
                media,
                ConfirmationBroker::default(),
            );
            let endpoint = policy
                .map(|policy| TaskEndpoint::for_fixture(policy, super::s4_authority(), &core));
            if let Some(endpoint) = &endpoint {
                handler = handler.with_task_endpoint(endpoint.clone());
            }
            Self {
                core,
                handler,
                endpoint,
                origin,
                during,
                renders,
            }
        }

        fn revision(&self) -> Value {
            json!(self.handler.snapshot().unwrap().0)
        }

        /// The tool by its own name, or through the compact surface.
        fn ask(&self, nested: bool, clip: u64) -> CallToolResult {
            self.ask_with(nested, &matching(&self.revision(), clip))
        }

        fn ask_with(&self, nested: bool, arguments: &Value) -> CallToolResult {
            let name = "plan_camera_match";
            if nested {
                let arguments = json!({"name": name, "arguments": arguments});
                return super::s4_call(&self.handler, "invoke_capability", arguments);
            }
            let arguments = arguments.as_object().unwrap().clone();
            self.handler
                .call_blocking(CallToolRequestParams::new(name).with_arguments(arguments))
                .unwrap()
        }
    }

    fn text(result: &CallToolResult) -> &str {
        &result.content[0].as_text().unwrap().text
    }

    /// Motion on clip 1 only.
    fn motion(document: &Document) -> TaskPolicy {
        let mut scope = super::s4_scope(kinewright_project::editing_session::BranchBinding {
            branch: super::s4_id(10),
            head: super::s4_id(11),
            checkpoint: kinewright_project::bundle_records::ObjectRef {
                sha256: "1".repeat(64),
                byte_length: 1,
                record_kind: kinewright_project::bundle_records::RecordKind::BranchCheckpoint,
            },
            document_hash: "2".repeat(64),
        });
        scope.operations.insert("set_model_camera".to_owned());
        scope.objects.remove("clip:2");
        scope.objects.insert("model:1".to_owned());
        for shot in &document.composites {
            scope.objects.insert(format!("composite:{}", shot.id));
            for track in &shot.tracks {
                scope.objects.insert(format!("track:{}", track.id));
                scope.tracks.insert(format!("track:{}", track.id));
            }
        }
        for clip in document.tracks.iter().flat_map(|track| &track.clips) {
            if clip.content.composite().is_some() {
                scope.objects.insert(format!("clip:{}", clip.id));
            }
        }
        TaskPolicy {
            role: Role::Motion,
            scope,
        }
    }

    #[test]
    fn a_motion_task_matches_and_commits_only_the_model_it_may_edit() {
        for shot in [false, true] {
            let document = models(shot);
            for nested in [false, true] {
                let bench = Bench::new(document.clone(), Some(motion(&document)));
                let before = bench.core.export_history().unwrap();
                let refused = bench.ask(nested, 2);
                assert_eq!(refused.is_error, Some(true), "{refused:?}");
                assert!(text(&refused).contains("clip:2"), "{refused:?}");
                let unknown = bench.ask(nested, 99);
                assert!(text(&unknown).contains("clip:99"), "{unknown:?}");
                assert_eq!(bench.renders.load(Ordering::SeqCst), 0);

                let matched = bench.ask(nested, 1);
                assert_eq!(matched.is_error, Some(false), "{matched:?}");
                assert_eq!(bench.renders.load(Ordering::SeqCst), 1);
                assert_eq!(bench.core.export_history().unwrap(), before);
                let body = matched.structured_content.unwrap();
                let prepared = super::s4_prepare(&bench.handler, body["operations"].clone());
                assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
                let plan = prepared.structured_content.unwrap();
                let committed = super::s4_call(
                    &bench.handler,
                    "commit_edit_plan",
                    json!({
                        "plan_id": plan["plan_id"], "expected_revision": bench.revision()
                    }),
                );
                assert_eq!(committed.is_error, Some(false), "{committed:?}");
                let after = bench.handler.snapshot().unwrap().1;
                let camera = |id| {
                    let mut clips = after.every_clip();
                    let clip = clips.find(|clip| clip.id == ClipId(id)).unwrap();
                    clip.content.model_camera().cloned()
                };
                assert_eq!(json!(camera(1).unwrap())["matched"], body["camera"]);
                assert_eq!(camera(2), None);
            }
        }
    }

    #[test]
    fn a_camera_task_checks_the_target_before_interpreting_guides() {
        for shot in [false, true] {
            let document = models(shot);
            let bench = Bench::new(document.clone(), Some(motion(&document)));
            for nested in [false, true] {
                let mut args = matching(&bench.revision(), 2);
                args["at"] = json!(30);
                let refused = bench.ask_with(nested, &args);
                assert!(text(&refused).contains("clip:2"), "{refused:?}");
            }
            assert_eq!(bench.renders.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn a_match_without_a_visible_grid_does_not_render_a_proof() {
        use kinewright_core::{Effect, EffectId, ParamValue};
        let mut doc = models(false);
        for (id, name, field, value) in [
            (101, "transform", "x_percent", 100),
            (102, "crop", "left_percent", 20),
        ] {
            doc.tracks[0].clips[0].effects.push(Effect {
                id: EffectId(id),
                name: name.into(),
                parameters: [(field.to_owned(), ParamValue::Integer(value))].into(),
                enabled: true,
                keyframes: std::collections::BTreeMap::new(),
                enabled_curve: None,
            });
        }
        doc.validate().unwrap();
        let bench = Bench::new(doc, None);
        let before = bench.core.export_history().unwrap();
        let refused = bench.ask(true, 1);
        assert!(
            refused.is_error == Some(true) && text(&refused).contains("grid is outside"),
            "{}",
            text(&refused)
        );
        assert_eq!(bench.renders.load(Ordering::SeqCst), 0);
        assert_eq!(bench.core.export_history().unwrap(), before);
    }

    #[test]
    fn a_task_without_the_grant_gets_no_match_and_no_picture() {
        let document = models(false);
        let mut policies = [Role::Colour, Role::Editor, Role::Audio, Role::Reviewer]
            .map(|role| TaskPolicy {
                role,
                ..motion(&document)
            })
            .to_vec();
        for grant in ["clip:1", "model:1"] {
            let mut policy = motion(&document);
            assert!(policy.scope.objects.remove(grant));
            policies.push(policy);
        }
        let mut unlisted = motion(&document);
        assert!(unlisted.scope.operations.remove("set_model_camera"));
        policies.push(unlisted);
        for policy in policies {
            for nested in [false, true] {
                let bench = Bench::new(document.clone(), Some(policy.clone()));
                let refused = bench.ask(nested, 1);
                assert_eq!(refused.is_error, Some(true), "{refused:?}");
                assert_eq!(refused.structured_content, None);
                assert_eq!(refused.content.len(), 1);
                assert_eq!(bench.renders.load(Ordering::SeqCst), 0);
            }
        }
    }

    #[test]
    fn a_change_while_the_proof_renders_leaves_no_answer() {
        let document = models(false);
        for (change, words) in [
            ("edit", "revision"),
            ("media", "active media access"),
            ("task", "task_authority_expired"),
        ] {
            let bench = Bench::new(document.clone(), Some(motion(&document)));
            let (core, origin) = (bench.core.clone(), bench.origin.clone());
            let endpoint = bench.endpoint.clone().unwrap();
            *bench.during.lock().unwrap() = Some(Box::new(move || match change {
                "edit" => {
                    let split = Operation::SplitClip {
                        clip: ClipId(2),
                        at: kinewright_core::TimeCode(10),
                    };
                    core.request(Command::Do(split)).unwrap();
                }
                "media" => origin.revoke_legacy_media(),
                _ => endpoint.revoke(),
            }));
            let refused = bench.ask(false, 1);
            assert_eq!(bench.renders.load(Ordering::SeqCst), 1);
            assert_eq!(refused.is_error, Some(true), "{change}: {refused:?}");
            assert!(text(&refused).contains(words), "{change}: {refused:?}");
            assert_eq!(refused.content.len(), 1, "{change} still sent the frame");
        }
        // Without media access there is nothing to look at in the first place.
        let bench = Bench::new(document, None);
        bench.origin.revoke_legacy_media();
        let refused = bench.ask(true, 1);
        assert_eq!(
            refused.structured_content.unwrap()["code"],
            "media_unavailable"
        );
        assert_eq!(bench.renders.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_studio_session_is_refused_before_anything_renders() {
        for shot in [false, true] {
            let document = models(shot);
            let mut bench = Bench::new(document.clone(), Some(motion(&document)));
            bench.handler.host_scoped = true;
            // An absent picture would return a visibility error if the solver ran first.
            let mut outside = matching(&bench.revision(), 1);
            outside["at"] = json!(30);
            for nested in [false, true] {
                let refused = bench.ask_with(nested, &outside);
                assert_eq!(refused.is_error, Some(true), "{refused:?}");
                assert!(text(&refused).contains("root_refused"), "{refused:?}");
                assert_eq!(refused.content.len(), 1);
            }
            assert_eq!(bench.renders.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn matching_takes_no_plan_slot_and_refuses_what_it_cannot_use() {
        let bench = Bench::new(models(false), None);
        let before = bench.core.export_history().unwrap();
        let reset = json!([{"op": "set_model_camera", "clip": 1, "camera": null}]);
        let slot = || {
            let prepared = super::s4_prepare(&bench.handler, reset.clone());
            let plan = prepared.structured_content.unwrap()["plan_id"].clone();
            plan.to_string().trim_matches('"').parse::<u64>().unwrap()
        };
        let first = slot();
        for nested in [false, true] {
            let matched = bench.ask(nested, 1);
            assert_eq!(matched.is_error, Some(false), "{matched:?}");
        }
        assert_eq!(slot(), first + 1);
        let renders = bench.renders.load(Ordering::SeqCst);

        let now = bench.revision();
        let mut late = matching(&now, 1);
        late["at"] = json!(30);
        let mut flat = matching(&now, 1);
        flat["pairs"][1] = flat["pairs"][0].clone();
        for (arguments, words) in [
            (matching(&json!(99), 1), "revision"),
            (matching(&now, 9), "Clip 9 does not exist."),
            (late, "No model is visible"),
            (flat, "Cannot match this camera"),
        ] {
            let refused = bench.ask_with(false, &arguments);
            assert_eq!(refused.is_error, Some(true), "{refused:?}");
            assert!(text(&refused).contains(words), "{words}: {refused:?}");
        }
        assert_eq!(bench.renders.load(Ordering::SeqCst), renders);
        assert_eq!(bench.core.export_history().unwrap(), before);

        // The one-step tool takes the same operations.
        let matched = bench.ask(false, 1).structured_content.unwrap();
        let plan = json!({"expected_revision": now, "operations": matched["operations"]});
        let plan = plan.as_object().unwrap().clone();
        let request = CallToolRequestParams::new("apply_edit_plan").with_arguments(plan);
        let applied = bench.handler.call_blocking(request).unwrap();
        assert_eq!(applied.is_error, Some(false), "{applied:?}");
        let after = bench.handler.snapshot().unwrap().1;
        let camera = after.tracks[0].clips[0].content.model_camera();
        assert_eq!(json!(camera)["matched"], matched["camera"]);
    }

    #[test]
    fn grid_lines_are_drawn_at_the_scale_of_the_returned_frame() {
        use super::super::camera_match::{draw, proof_width};
        assert_eq!(proof_width((1_920, 1_080)), Some(768));
        assert_eq!(proof_width((1_080, 1_920)), Some(432));
        assert_eq!(proof_width((160, 90)), Some(160));
        assert_eq!(proof_width((1, 8_192)), None);
        assert_eq!(proof_width((1, 768)), Some(1));

        let mut image = kinewright_core::RgbaImage {
            width: 40,
            height: 20,
            pixels: [200, 100, 50, 77].repeat(800),
        };
        let plain = image.clone();
        let line = [[-100.0, 105.0], [900.0, 105.0]];
        draw(&mut image, (400, 200), &[line, [[-90.0, -90.0]; 2]]);
        let pixel = |x: usize, y: usize| &image.pixels[(y * 40 + x) * 4..][..4];
        for x in 0..40 {
            assert_eq!(pixel(x, 10), [80, 220, 255, 255], "column {x}");
            assert_eq!(pixel(x, 9), [40, 110, 128, 255]);
            assert_eq!(pixel(x, 8), [46, 23, 12, 166]);
            assert_eq!(pixel(x, 5), [200, 100, 50, 77]);
        }
        let mut clear = plain.clone();
        clear.pixels.fill(0);
        draw(&mut clear, (400, 200), &[line]);
        let pixels = clear.pixels.as_chunks::<4>().0;
        assert_eq!(pixels[40 * 10], [80, 220, 255, 255]);
        assert_eq!(pixels[40 * 5], [0; 4]);
        let mut nothing = plain.clone();
        draw(&mut nothing, (400, 200), &[]);
        assert_eq!(nothing, plain);
    }
}
