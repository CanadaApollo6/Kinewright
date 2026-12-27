mod blender_tools {
    use super::{
        Arc, CallToolRequestParams, CallToolResult, Command, ConfirmationBroker, Core, IncidentId,
        IncidentLog, InvestigatorSessionContext, KinewrightMcp, NoopMedia, PathBuf, RwLock,
        blender::{Cancelled, Refusal, Service, Work, Worker},
    };
    use crate::{
        BlenderSetup, BranchApplyOutcome, TimelineBranch,
        orchestration::{orchestration_records::Role, policy::TaskPolicy, tasks::TaskEndpoint},
    };
    use kinewright_core::{
        AgentCancel, Analysis, AssetId, BlenderScene, BlenderSceneId, Document, Event, MediaAsset,
        MediaKind, MediaSourceOrigin, Operation, Query, QueryResult, Rational, RgbaImage, TimeCode,
        TimelineRevision, Track, TrackId, TrackKind,
    };
    use kinewright_project::blender::{Inspected, RenderSettings, Rendered, SceneInfo};
    use serde_json::{Value, json};
    use std::{
        path::Path,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    const PROJECT: &str = "/home/someone/films/edit.kinewright";
    const TOOLS: [&str; 3] = [
        "inspect_blender_scene",
        "render_blender_still",
        "render_blender_clip",
    ];

    type During = Mutex<Option<Box<dyn FnOnce() + Send>>>;

    fn info() -> SceneInfo {
        SceneInfo {
            scene: "Scene".into(),
            cameras: vec!["Close".into(), "Wide".into()],
            camera: Some("Wide".into()),
            start: 1,
            end: 48,
            fps_num: 24,
            fps_den: 1,
            width: 1_920,
            height: 1_080,
            view: "AgX".into(),
            engine: "eevee".into(),
            samples: 16,
            scripts: false,
            blocked: false,
            unpacked: vec![],
        }
    }

    /// Blender as the project service presents it, without the program.
    struct Fake {
        approved: AtomicBool,
        scripts: AtomicBool,
        info: Mutex<SceneInfo>,
        calls: Mutex<Vec<String>>,
        renders: Mutex<Vec<String>>,
        failure: Mutex<Option<String>>,
        /// What happens while a scene is read or frames are rendered.
        during: During,
    }

    impl Fake {
        fn said(&self, call: impl Into<String>) {
            self.calls.lock().unwrap().push(call.into());
        }
        fn act(&self) {
            let act = self.during.lock().unwrap().take();
            if let Some(act) = act {
                act();
            }
        }
        fn read(&self, id: BlenderSceneId, digit: &str, title: &str, from: &str) -> Inspected {
            self.act();
            Inspected {
                scene: BlenderScene {
                    id,
                    sha256: digit.repeat(64),
                    byte_len: 9,
                    title: title.into(),
                    source_path: from.into(),
                },
                info: self.info.lock().unwrap().clone(),
            }
        }
    }

    impl Worker for Fake {
        fn import(
            &self,
            path: &Path,
            choose: &dyn Fn(&str) -> Option<BlenderSceneId>,
        ) -> Result<Option<Inspected>, String> {
            let digit = if path.ends_with("other.blend") {
                "c"
            } else {
                "a"
            };
            let Some(id) = choose(&digit.repeat(64)) else {
                return Ok(None);
            };
            self.said("import");
            Ok(Some(self.read(
                id,
                digit,
                "phone",
                &path.display().to_string(),
            )))
        }
        fn create(&self, script: &str, id: BlenderSceneId) -> Result<Inspected, String> {
            self.said(format!("create {script}"));
            Ok(self.read(id, "b", "Scene", "Generated in Blender"))
        }
        fn inspect(&self, scene: &BlenderScene) -> Result<SceneInfo, String> {
            self.said(format!("inspect {}", scene.id));
            Ok(self.info.lock().unwrap().clone())
        }
        fn render(
            &self,
            scene: &BlenderScene,
            settings: &RenderSettings,
            fresh: bool,
        ) -> Result<Rendered, String> {
            let count = settings.count();
            self.said(format!("render {count} fresh={fresh}"));
            let base = format!("{}-{}-{count}", scene.sha256, settings.width);
            let mut renders = self.renders.lock().unwrap();
            let cached = !fresh && renders.iter().any(|key| key.starts_with(&base));
            if !cached {
                let take = renders.len();
                renders.push(format!("{base}-{take}"));
            }
            let key = renders
                .iter()
                .find(|key| key.starts_with(&base))
                .filter(|_| cached)
                .or(renders.last())
                .unwrap()
                .clone();
            drop(renders);
            self.act();
            if let Some(reason) = self.failure.lock().unwrap().take() {
                return Err(reason);
            }
            let asset = MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from(format!("/home/someone/films/assets/{key}.mov")),
                name: "phone Wide".into(),
                duration: TimeCode(count.into()),
                fps: Rational::new(24, 1).unwrap(),
                kind: if count == 1 {
                    MediaKind::Image
                } else {
                    MediaKind::Video
                },
                resolution: Some((settings.width, settings.height)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            };
            Ok(Rendered {
                asset,
                key,
                cached,
                blocked: false,
                peak_bytes: 7,
            })
        }
    }

    impl Service for Fake {
        fn script_decision(&self, project: &Path) -> Option<bool> {
            (project == Path::new(PROJECT) && self.scripts.load(Ordering::SeqCst)).then_some(true)
        }
        fn approved(&self, _: Cancelled) -> Result<(), Refusal> {
            if self.approved.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(Refusal::NotApproved)
            }
        }
        fn run(
            &self,
            project: &Path,
            _: &dyn Analysis,
            cancelled: Cancelled,
            work: &mut Work,
        ) -> Result<(), Refusal> {
            self.approved(cancelled)?;
            assert_eq!(project, Path::new(PROJECT));
            work(self).map_err(Refusal::Failed)?;
            if cancelled() {
                return Err(Refusal::Failed("Blender cancelled.".into()));
            }
            Ok(())
        }
        fn preview(&self, _: &MediaAsset, _: &dyn Analysis) -> Result<RgbaImage, String> {
            self.said("preview");
            Ok(RgbaImage {
                width: 2,
                height: 1,
                pixels: vec![255; 8],
            })
        }
    }

    struct Bench {
        live: Core,
        /// The chat branch the tools edit, as the application starts one.
        branch: TimelineBranch,
        handler: KinewrightMcp,
        origin: MediaSourceOrigin,
        fake: Arc<Fake>,
    }

    impl Bench {
        fn new() -> Self {
            let live = Core::for_test(Document::default()).unwrap();
            let branch = TimelineBranch::fork("chat", &live, false).unwrap();
            let origin = MediaSourceOrigin::new_project();
            let media = Arc::new(NoopMedia {
                visual_grant: origin.legacy_media(),
                ..NoopMedia::default()
            });
            let fake = Arc::new(Fake {
                approved: true.into(),
                scripts: false.into(),
                info: Mutex::new(info()),
                calls: Mutex::default(),
                renders: Mutex::default(),
                failure: Mutex::default(),
                during: Mutex::default(),
            });
            let mut handler = KinewrightMcp::configured(
                branch.core(),
                media.clone(),
                media,
                None,
                ConfirmationBroker::with_timeout(std::time::Duration::from_secs(10)),
                false,
                Arc::new(RwLock::new(Some(PathBuf::from(PROJECT)))),
                Arc::new(RwLock::new(IncidentLog::default())),
            );
            handler.blender = fake.clone();
            Self {
                live,
                branch,
                handler,
                origin,
                fake,
            }
        }

        /// The same, holding one scene as id 1.
        fn with_scene() -> Self {
            let bench = Self::new();
            bench.edit(set_scene("a", None));
            bench
        }

        fn edit(&self, operation: Operation) {
            let done = self.branch.core().request(Command::Do(operation)).unwrap();
            assert!(matches!(done, Event::DocumentChanged { .. }), "{done:?}");
        }

        fn document(&self) -> Document {
            query_document(&self.branch.core())
        }

        fn during(&self, act: impl FnOnce() + Send + 'static) {
            *self.fake.during.lock().unwrap() = Some(Box::new(act));
        }

        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.fake.calls.lock().unwrap())
        }

        fn call(&self, tool: &str, args: &Value) -> CallToolResult {
            let args = json!({"name": tool, "arguments": args});
            self.handler
                .call_blocking(
                    CallToolRequestParams::new("invoke_capability")
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .unwrap()
        }

        fn body(&self, tool: &str, args: &Value) -> Value {
            let result = self.call(tool, args);
            let body = result
                .structured_content
                .clone()
                .unwrap_or_else(|| panic!("{result:?}"));
            assert_eq!(result.is_error == Some(true), body.get("code").is_some());
            // Neither the project's folder nor the file's may be read back.
            assert!(!format!("{result:?}").contains("/home/"), "{result:?}");
            body
        }

        /// Answer the next question after `before`, and return its text.
        fn answering(
            &self,
            approve: bool,
            before: impl FnOnce() + Send,
            call: impl FnOnce() -> Value,
        ) -> (Value, String) {
            let broker = self.handler.confirmations.clone();
            std::thread::scope(|scope| {
                let asked = scope.spawn(move || {
                    let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
                    while std::time::Instant::now() < limit {
                        if let Some(request) = broker.pending_requests().first() {
                            assert_eq!(request.tool_name, "inspect_blender_scene");
                            before();
                            if approve {
                                assert!(broker.approve(request.id));
                            } else {
                                assert!(broker.reject(request.id, "no"));
                            }
                            return request.description.clone();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    panic!("nothing was asked");
                });
                let reply = call();
                (reply, asked.join().unwrap())
            })
        }

        fn asked_nothing(&self) {
            assert!(self.handler.confirmations.pending_requests().is_empty());
        }
    }

    fn query_document(core: &Core) -> Document {
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("the core answers a document query");
        };
        (*document).clone()
    }

    fn set_scene(digit: &str, previous: Option<&str>) -> Operation {
        Operation::SetBlenderScene {
            scene: BlenderScene {
                id: BlenderSceneId(1),
                sha256: digit.repeat(64),
                byte_len: 9,
                title: "phone".into(),
                source_path: "/home/someone/phone.blend".into(),
            },
            previous_sha256: previous.map(|digit| digit.repeat(64)),
        }
    }

    fn add_track() -> Operation {
        Operation::AddTrack {
            track: Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        }
    }

    fn import(revision: u64) -> Value {
        json!({"path": "/home/someone/phone.blend", "expected_revision": revision})
    }

    fn arguments(tool: &str) -> Vec<Value> {
        if tool == TOOLS[0] {
            vec![
                json!({"scene": 1}),
                import(1),
                json!({"script": "pass", "expected_revision": 1}),
            ]
        } else {
            vec![json!({"scene": 1})]
        }
    }

    pub(super) fn motion() -> TaskPolicy {
        let digest = |digit: &str| digit.repeat(64);
        TaskPolicy {
            role: Role::Motion,
            scope: super::s4_scope(kinewright_project::editing_session::BranchBinding {
                branch: super::s4_id(10),
                head: super::s4_id(11),
                checkpoint: kinewright_project::bundle_records::ObjectRef {
                    sha256: digest("1"),
                    byte_length: 1,
                    record_kind: kinewright_project::bundle_records::RecordKind::BranchCheckpoint,
                },
                document_hash: digest("2"),
            }),
        }
    }

    #[test]
    fn only_a_local_session_reaches_blender() {
        for kind in [
            "host",
            "task",
            "investigator",
            "studio",
            "revoked",
            "unsaved",
        ] {
            for publishes in [false, true] {
                let mut bench = Bench::with_scene();
                bench.fake.scripts.store(true, Ordering::SeqCst);
                bench.handler.publish_to_playback = publishes;
                match kind {
                    "host" => bench.handler.host_scoped = true,
                    "task" => {
                        let endpoint = TaskEndpoint::for_fixture(
                            motion(),
                            super::s4_authority(),
                            &bench.branch.core(),
                        );
                        bench.handler = bench.handler.with_task_endpoint(endpoint);
                    }
                    "investigator" => {
                        bench.handler.investigator = Some(InvestigatorSessionContext {
                            incident: IncidentId(1),
                            base_revision: TimelineRevision(0),
                        });
                    }
                    "studio" => bench.handler.analysis = Arc::new(NoopMedia::default()),
                    "revoked" => bench.origin.revoke_legacy_media(),
                    _ => bench.handler.project_path = Arc::new(RwLock::new(None)),
                }
                let before = bench.document();
                for tool in TOOLS {
                    for args in arguments(tool) {
                        // Past every outer gate, to the tool's own check.
                        let result = bench
                            .handler
                            .call_capability(tool, args.as_object().unwrap().clone())
                            .unwrap();
                        let code = &result.structured_content.unwrap()["code"];
                        let expected = if kind == "unsaved" {
                            "project_not_saved"
                        } else {
                            "blender_unavailable"
                        };
                        assert_eq!(code, expected, "{kind} {tool} {args}");
                    }
                }
                assert_eq!(bench.calls(), Vec::<String>::new(), "{kind}");
                bench.asked_nothing();
                assert_eq!(bench.handler.confirmations.take_blender_setup(), None);
                assert_eq!(bench.document(), before);
            }
        }
    }

    #[test]
    fn a_confirmed_file_is_registered_once_and_its_path_stays_private() {
        let bench = Bench::new();
        let (body, question) = bench.answering(
            true,
            || (),
            || bench.body("inspect_blender_scene", &import(0)),
        );
        assert!(
            question.contains("phone.blend") && question.contains("edit.kinewright"),
            "{question}"
        );
        assert_eq!(
            (&body["applied"], &body["timeline_revision"]),
            (&json!(true), &json!(1))
        );
        assert_eq!(body["blender_scene"]["id"], 1);
        assert_eq!(body["info"]["cameras"], json!(["Close", "Wide"]));
        assert_eq!(body["clip_defaults"]["camera"], "Wide");
        let Document { blender_scenes, .. } = bench.document();
        assert_eq!(blender_scenes.len(), 1);
        assert_eq!(blender_scenes[0].source_path, "/home/someone/phone.blend");

        // The same bytes keep the same scene, and it can be read again by id.
        let (again, _) = bench.answering(
            true,
            || (),
            || bench.body("inspect_blender_scene", &import(1)),
        );
        assert_eq!(again["applied"], false);
        assert_eq!(again["reused_existing_scene"], true);
        assert_eq!(again["blender_scene"], body["blender_scene"]);
        let stored = bench.body("inspect_blender_scene", &json!({"scene": 1}));
        assert_eq!(stored["blender_scene"], body["blender_scene"]);
        assert_eq!(bench.document().blender_scenes, blender_scenes);
        assert_eq!(bench.calls(), ["import", "import", "inspect 1"]);
        bench.asked_nothing();
        let state = bench
            .handler
            .call_capability("get_timeline_state", serde_json::Map::new());
        let state = format!("{:?}", state.unwrap());
        assert!(state.contains("blender_scene 1"), "{state}");
        assert!(!state.contains("phone.blend"), "{state}");
    }

    #[test]
    fn a_changed_answer_project_or_grant_registers_nothing() {
        for (change, code) in [
            ("no", "import_refused"),
            ("path", "project_changed"),
            ("edit", "revision_conflict"),
            ("grant", "blender_unavailable"),
        ] {
            for while_reading in [false, true] {
                if change == "no" && while_reading {
                    continue;
                }
                let bench = Bench::new();
                let (path, core, origin) = (
                    Arc::clone(&bench.handler.project_path),
                    bench.branch.core(),
                    bench.origin.clone(),
                );
                let act = move || match change {
                    "path" => *path.write().unwrap() = Some("/home/someone/b.kinewright".into()),
                    "edit" => drop(core.request(Command::Do(add_track())).unwrap()),
                    "grant" => origin.revoke_legacy_media(),
                    _ => {}
                };
                let mut act = Some(act);
                if while_reading {
                    bench.during(act.take().unwrap());
                }
                let (reply, _) = bench.answering(
                    change != "no",
                    || {
                        if let Some(act) = act {
                            act();
                        }
                    },
                    || bench.body("inspect_blender_scene", &import(0)),
                );
                assert_eq!(reply["code"], code, "{change} {while_reading}: {reply}");
                assert!(bench.document().blender_scenes.is_empty());
                assert_eq!(bench.calls().len(), usize::from(while_reading), "{change}");
            }
        }
    }

    #[test]
    fn a_full_catalog_still_recognizes_a_file_already_in_the_project() {
        let bench = Bench::new();
        let limit = u64::try_from(BlenderScene::PROJECT_LIMIT).unwrap();
        for id in 1..=limit {
            let mut operation = set_scene("a", None);
            let Operation::SetBlenderScene { scene, .. } = &mut operation else {
                unreachable!()
            };
            scene.id = BlenderSceneId(id);
            bench.edit(operation);
        }
        let before = bench.document();
        let (reply, _) = bench.answering(true, || (), || bench.body(TOOLS[0], &import(limit)));
        assert_eq!(reply["reused_existing_scene"], true, "{reply}");
        assert_eq!(reply["applied"], false);
        assert_eq!(bench.calls(), ["import"]);
        let other = json!({"path": "/home/someone/other.blend", "expected_revision": limit});
        let (reply, _) = bench.answering(true, || (), || bench.body(TOOLS[0], &other));
        assert_eq!(reply["code"], "too_many_blender_scenes", "{reply}");
        assert!(
            bench.calls().is_empty(),
            "no new scene may be copied or trusted"
        );
        bench.fake.scripts.store(true, Ordering::SeqCst);
        let full = bench.body(
            TOOLS[0],
            &json!({"script": "import bpy", "expected_revision": limit}),
        );
        assert_eq!(full["code"], "too_many_blender_scenes");
        assert_eq!(bench.document(), before);
    }

    #[test]
    fn setup_is_coalesced_per_project_and_dropped_with_other_requests() {
        let broker = ConfirmationBroker::default();
        let project = Path::new(PROJECT);
        broker.request_blender_setup(project, BlenderSetup::Scripts);
        broker.request_blender_setup(project, BlenderSetup::Installation);
        assert_eq!(
            broker.take_blender_setup(),
            Some((project.to_owned(), BlenderSetup::Both))
        );
        broker.request_blender_setup(project, BlenderSetup::Scripts);
        let next = project.with_file_name("next.kinewright");
        broker.request_blender_setup(&next, BlenderSetup::Installation);
        assert_eq!(
            broker.take_blender_setup(),
            Some((next, BlenderSetup::Installation))
        );
        broker.request_blender_setup(project, BlenderSetup::Scripts);
        broker.reject_all("Project closed");
        assert_eq!(broker.take_blender_setup(), None);
    }

    #[test]
    fn a_script_runs_only_where_a_person_already_allowed_it() {
        let bench = Bench::new();
        let script = json!({"script": "import bpy", "expected_revision": 0});
        let refused = bench.body("inspect_blender_scene", &script);
        assert_eq!(refused["code"], "scripts_not_allowed");
        let editor = bench.handler.confirmations.clone();
        assert_eq!(
            editor.take_blender_setup(),
            Some((PROJECT.into(), BlenderSetup::Scripts))
        );
        assert_eq!(editor.take_blender_setup(), None);
        assert_eq!(bench.calls(), Vec::<String>::new());
        bench.fake.scripts.store(true, Ordering::SeqCst);
        let made = bench.body("inspect_blender_scene", &script);
        assert_eq!(made["applied"], true, "{made}");
        assert_eq!(bench.calls(), ["create import bpy"]);
        bench.asked_nothing();
        assert_eq!(
            bench.document().blender_scenes[0].source_path,
            "Generated in Blender"
        );
    }

    #[test]
    fn revoking_scripts_during_creation_discards_the_result() {
        let bench = Bench::new();
        let fake = Arc::clone(&bench.fake);
        fake.scripts.store(true, Ordering::SeqCst);
        bench.during(move || fake.scripts.store(false, Ordering::SeqCst));
        let reply = bench.body(
            TOOLS[0],
            &json!({"script": "import bpy", "expected_revision": 0}),
        );
        assert_eq!(reply["code"], "scripts_not_allowed", "{reply}");
        assert_eq!(bench.calls(), ["create import bpy"]);
        assert!(bench.document().blender_scenes.is_empty());
        assert_eq!(bench.handler.confirmations.take_blender_setup(), None);
    }

    #[test]
    fn a_single_frame_range_adds_a_still_while_a_preview_does_not() {
        let bench = Bench::with_scene();
        let reply = bench.body(TOOLS[1], &json!({"scene": 1, "frame": 5}));
        assert!(reply.get("code").is_none(), "{reply}");
        let before = bench.document();
        assert!(before.media_pool.is_empty());
        let result = bench.body(TOOLS[2], &json!({"scene": 1, "start": 5, "end": 5}));
        assert_eq!(result["applied"], true, "{result}");
        assert_eq!(result["asset"]["kind"], json!(MediaKind::Image));
        let after = bench.document();
        assert_eq!(after.media_pool.len(), 1);
        assert_eq!(after.media_pool[0].kind, MediaKind::Image);
        assert_eq!(after.media_pool[0].duration, TimeCode(1));
        assert_eq!(after.tracks, before.tracks);
    }

    #[test]
    fn a_request_that_cannot_work_stops_before_blender_or_a_question() {
        let bench = Bench::with_scene();
        bench.fake.scripts.store(true, Ordering::SeqCst);
        let inspect = TOOLS[0];
        for (tool, args, code) in [
            (inspect, json!({}), "invalid_source"),
            (
                inspect,
                json!({"scene": 1, "script": "pass"}),
                "invalid_source",
            ),
            (
                inspect,
                json!({"path": "/home/someone/notes.txt", "expected_revision": 1}),
                "invalid_source",
            ),
            (
                inspect,
                json!({"script": " ", "expected_revision": 1}),
                "invalid_source",
            ),
            (inspect, json!({"path": "phone.blend"}), "revision_required"),
            (inspect, import(0), "revision_conflict"),
            (inspect, json!({"scene": 9}), "unknown_blender_scene"),
            (TOOLS[1], json!({"scene": 9}), "unknown_blender_scene"),
            (TOOLS[2], json!({"scene": 9}), "unknown_blender_scene"),
        ] {
            assert_eq!(bench.body(tool, &args)["code"], code, "{args}");
        }
        assert_eq!(bench.handler.confirmations.take_blender_setup(), None);
        bench.fake.approved.store(false, Ordering::SeqCst);
        for tool in TOOLS {
            for args in arguments(tool) {
                assert_eq!(bench.body(tool, &args)["code"], "blender_not_approved");
                assert_eq!(
                    bench.handler.confirmations.take_blender_setup(),
                    Some((PROJECT.into(), BlenderSetup::Installation))
                );
            }
        }
        assert_eq!(bench.calls(), Vec::<String>::new());
        bench.asked_nothing();
        assert_eq!(bench.document().blender_scenes.len(), 1);
        // The program, its approval and the scripts choice are not arguments.
        for extra in ["executable", "blender", "approve", "allow_scripts"] {
            for tool in TOOLS {
                let mut args = json!({"scene": 1});
                args[extra] = json!(true);
                let args = args.as_object().unwrap().clone();
                assert!(
                    bench.handler.call_capability(tool, args).is_err(),
                    "{extra}"
                );
            }
        }
    }

    #[test]
    fn a_still_shows_one_frame_and_leaves_the_project_alone() {
        let bench = Bench::with_scene();
        let before = bench.document();
        let result = bench.call(
            TOOLS[1],
            &json!({"scene": 1, "frame": 12, "camera": "Close"}),
        );
        assert_eq!(result.is_error, Some(false), "{result:?}");
        assert!(
            result
                .content
                .iter()
                .any(|block| block.as_image().is_some())
        );
        assert!(!format!("{:?}", result.structured_content).contains("/home/"));
        let body = result.structured_content.unwrap();
        assert_eq!(body["applied"], false);
        assert_eq!(
            body["settings"],
            json!({"camera": "Close", "start": 12, "end": 12, "width": 1920, "height": 1080,
                "engine": "eevee", "samples": 16})
        );
        assert_eq!(bench.document(), before);
        assert_eq!(
            bench.calls(),
            ["inspect 1", "render 1 fresh=false", "preview"]
        );
        let fresh = bench.body(TOOLS[1], &json!({"scene": 1, "fresh": true}));
        assert_eq!(fresh["cached"], false);
        assert_eq!(bench.document(), before);
        bench.asked_nothing();
    }

    #[test]
    fn a_clip_enters_the_bin_once_beside_an_unrelated_edit() {
        let bench = Bench::with_scene();
        let core = bench.branch.core();
        bench.during(move || drop(core.request(Command::Do(add_track())).unwrap()));
        let first = bench.body(TOOLS[2], &json!({"scene": 1}));
        assert_eq!(first["applied"], true, "{first}");
        assert_eq!(first["timeline_revision"], 3);
        let after = bench.document();
        assert_eq!(after.media_pool.len(), 1);
        assert!(after.tracks.iter().all(|track| track.clips.is_empty()));

        let again = bench.body(TOOLS[2], &json!({"scene": 1}));
        assert_eq!(
            (&again["cached"], &again["applied"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(again["asset"], first["asset"]);
        assert_eq!(bench.document(), after);

        // A new take sits beside the first, with its own id.
        let fresh = bench.body(TOOLS[2], &json!({"scene": 1, "fresh": true}));
        assert_eq!(fresh["applied"], true);
        assert_ne!(fresh["asset"]["id"], first["asset"]["id"]);
        assert_eq!(bench.document().media_pool.len(), 2);
        bench.asked_nothing();
    }

    #[test]
    fn a_render_is_dropped_when_what_it_was_for_is_gone() {
        for (change, code) in [
            ("scene", "scene_changed"),
            ("path", "project_changed"),
            ("grant", "blender_unavailable"),
            ("cancel", "cancelled"),
        ] {
            for tool in &TOOLS[1..] {
                let bench = Bench::with_scene();
                let cancel = AgentCancel::default();
                let (path, core, origin, stop) = (
                    Arc::clone(&bench.handler.project_path),
                    bench.branch.core(),
                    bench.origin.clone(),
                    cancel.clone(),
                );
                bench.during(move || match change {
                    "scene" => drop(
                        core.request(Command::Do(set_scene("c", Some("a"))))
                            .unwrap(),
                    ),
                    "path" => *path.write().unwrap() = Some("/home/someone/b.kinewright".into()),
                    "grant" => origin.revoke_legacy_media(),
                    _ => stop.cancel(),
                });
                let reply = cancel.scope(|| bench.body(tool, &json!({"scene": 1})));
                assert_eq!(reply["code"], code, "{tool}: {reply}");
                assert!(bench.document().media_pool.is_empty());
            }
        }
    }

    #[test]
    fn a_failed_render_gives_its_reason_without_the_folder() {
        let bench = Bench::with_scene();
        for tool in &TOOLS[1..] {
            *bench.fake.failure.lock().unwrap() =
                Some("cannot open /home/someone/films/assets/x.mov: Blender ran out".into());
            let refused = bench.body(tool, &json!({"scene": 1}));
            assert_eq!(refused["code"], "blender_failed");
            assert_eq!(
                refused["message"],
                "cannot open …/assets/x.mov: Blender ran out"
            );
            *bench.fake.failure.lock().unwrap() = Some("Blender cancelled.".into());
            let stopped = bench.body(tool, &json!({"scene": 1}));
            assert_eq!(stopped["code"], "cancelled", "a person stopped the job");
        }
        assert!(bench.document().media_pool.is_empty());
    }

    #[test]
    fn settings_come_from_the_scene_and_are_checked_against_it() {
        let bench = Bench::with_scene();
        let mut scene = info();
        scene.camera = None;
        scene.engine = "cycles".into();
        *bench.fake.info.lock().unwrap() = scene.clone();
        let refused = bench.body(TOOLS[2], &json!({"scene": 1}));
        assert_eq!(refused["code"], "camera_required");
        assert_eq!(refused["cameras"], json!(["Close", "Wide"]));
        let wide = json!({"scene": 1, "camera": "Wide"});
        let with = |extra: Value| {
            let mut args = wide.clone();
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        for args in [
            with(json!({"camera": "Missing"})),
            with(json!({"width": 640})),
            with(json!({"width": 9000, "height": 16})),
            with(json!({"samples": 0})),
            with(json!({"start": 0})),
            with(json!({"end": 49})),
            with(json!({"start": 6, "end": 5})),
        ] {
            assert_eq!(
                bench.body(TOOLS[2], &args)["code"],
                "invalid_render",
                "{args}"
            );
        }
        assert!(bench.calls().iter().all(|call| call == "inspect 1"));
        let done = bench.body(
            TOOLS[2],
            &with(json!({"start": 3, "end": 6, "width": 640, "height": 360})),
        );
        assert_eq!(done["settings"]["engine"], "cycles_cpu");
        assert_eq!(done["asset"]["duration"], 4);

        scene.cameras.clear();
        *bench.fake.info.lock().unwrap() = scene;
        assert_eq!(
            bench.body(TOOLS[1], &json!({"scene": 1}))["code"],
            "no_camera"
        );
        let read = bench.body(TOOLS[0], &json!({"scene": 1}));
        assert_eq!(read["clip_defaults"], json!(null));
        assert_eq!(read["problem"], "The scene has no camera.");
    }

    #[test]
    fn a_chat_branch_hands_its_scene_and_clip_to_merge() {
        let bench = Bench::new();
        bench.answering(
            true,
            || (),
            || bench.body("inspect_blender_scene", &import(0)),
        );
        bench.body(TOOLS[1], &json!({"scene": 1}));
        bench.body(TOOLS[2], &json!({"scene": 1}));
        assert_eq!(query_document(&bench.live), Document::default());

        let comparison = bench.branch.compare().unwrap();
        assert_eq!(comparison.operations.len(), 2, "a still is not an edit");
        let merged = bench.branch.merge_into(&bench.live).unwrap();
        assert!(
            matches!(merged, BranchApplyOutcome::Applied { .. }),
            "{merged:?}"
        );
        let live = query_document(&bench.live);
        assert_eq!(live, bench.document());
        assert_eq!((live.blender_scenes.len(), live.media_pool.len()), (1, 1));
        bench.live.request(Command::Undo).unwrap();
        assert_eq!(query_document(&bench.live), Document::default());
    }

    #[test]
    fn a_plan_cannot_write_the_scene_list() {
        let bench = Bench::new();
        let edit = json!({"op": "set_blender_scene", "scene": {
            "id": 1, "sha256": "a".repeat(64), "byte_len": 9, "title": "phone",
            "source_path": "phone.blend"
        }, "previous_sha256": null});
        for operation in [
            edit.clone(),
            json!({"op": "in_composite", "composite": 1, "operation": edit}),
        ] {
            let refused = bench
                .handler
                .call_blocking(
                    CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                        json!({"expected_revision": 0, "operations": [operation]})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .unwrap();
            assert_eq!(refused.is_error, Some(true));
            let text = &refused.content[0].as_text().unwrap().text;
            assert!(text.contains("inspect_blender_scene"), "{text}");
        }
        for operation in [
            set_scene("a", None),
            set_scene("a", None).inside(kinewright_core::CompositeId(1)),
        ] {
            let refused = bench
                .handler
                .apply_edit_plan(TimelineRevision(0), &[operation])
                .unwrap();
            assert_eq!(refused.is_error, Some(true));
            let text = &refused.content[0].as_text().unwrap().text;
            assert!(text.contains("inspect_blender_scene"), "{text}");
        }
        assert_eq!(bench.document(), Document::default());
    }
}
