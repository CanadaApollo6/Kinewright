use super::{
    Arc, CallToolRequestParams, Command, Core, Document, Duration, FfmpegMediaEngine, McpServer,
    PathBuf, RoleClient, RunningService, StreamableHttpClientTransport, TimeCode,
    cc7_approve_confirmations, invoke_capability, json, mo2_solo_png, mo3_commit, mo3_open_shot,
    prepare_plan, query_document,
};
use kinewright_core::{MODEL_EFFECT, MediaSourceOrigin, ModelLook};
use rmcp::ServiceExt as _;
use serde_json::Value;

struct Project {
    root: PathBuf,
    origin: MediaSourceOrigin,
    core: Core,
    server: McpServer,
    client: RunningService<RoleClient, ()>,
}

impl Project {
    async fn start(restricted: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agent-model-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&root).unwrap();
        let document = Document {
            resolution: (160, 90),
            ..Document::default()
        };
        let core = Core::for_test(document.clone()).unwrap();
        let engine = Arc::new(FfmpegMediaEngine::new().unwrap());
        let origin = if restricted {
            MediaSourceOrigin::inspect(&json!({"studio":{}}))
        } else {
            MediaSourceOrigin::new_project()
        };
        let media = match origin.legacy_media() {
            Some(grant) => engine.legacy_media(grant, Arc::new(document)),
            None => engine.unadmitted_media(Arc::new(document)),
        };
        let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
        let client =
            ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
                .await
                .unwrap();
        Self {
            root,
            origin,
            core,
            server,
            client,
        }
    }

    fn save(&self) {
        let path = self.root.join("edit.kinewright");
        std::fs::write(
            &path,
            serde_json::to_vec(&query_document(&self.core)).unwrap(),
        )
        .unwrap();
        self.server.set_project_path(Some(path));
    }

    async fn import(&self, revision: u64) -> Value {
        let result = invoke_capability(
            &self.client,
            "import_model",
            json!({
                "path":self.root.join("Triangle.glb"), "expected_revision":revision
            }),
        )
        .await;
        let body = result
            .structured_content
            .as_ref()
            .unwrap_or_else(|| panic!("{result:?}"));
        assert_eq!(result.is_error, Some(body.get("code").is_some()), "{body}");
        body.clone()
    }

    async fn finish(self) {
        self.client.cancel().await.unwrap();
        self.server.shutdown();
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

fn add() -> Value {
    json!({"op":"add_model_clip","model_asset":1,"track":1,"timeline_start":0,"duration":30})
}

fn track() -> Value {
    json!({"op":"add_track","track":{"id":1,"kind":"Video","clips":[]}})
}

#[tokio::test(flavor = "multi_thread")]
async fn model_discovery_keeps_catalog_writes_out_of_plans() {
    let project = Project::start(false).await;
    let client = &project.client;
    let call = |name: &'static str, args: Value| {
        client.call_tool(
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
        )
    };
    assert_eq!(client.list_tools(None).await.unwrap().tools.len(), 7);
    for query in ["glb", "3D model"] {
        let results = call("search_capabilities", json!({"query":query}))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let rows = results["capabilities"].as_array().unwrap();
        for name in ["import_model", "add_model_clip"] {
            assert!(
                rows.iter().any(|row| row["name"] == name),
                "{query}: {results}"
            );
        }
    }
    let body = call("get_capability", json!({"name":"add_model_clip"}))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(body["invocation"], "prepare_edit_plan");
    let guide = body["input_schema"]["allOf"][0]["properties"]["effects"]["description"]
        .as_str()
        .unwrap();
    for parameter in kinewright_core::effect_descriptor(MODEL_EFFECT)
        .unwrap()
        .parameters
    {
        assert!(
            guide.contains(&format!(
                "{} {} to {}",
                parameter.name, parameter.min, parameter.max
            )),
            "{guide}"
        );
    }
    for term in [
        "set_effect_param",
        "set_effect_keyframes",
        "10000",
        "tenths",
        "import_model",
    ] {
        assert!(guide.contains(term), "{guide}");
    }
    assert_eq!(
        invoke_capability(client, "add_model_clip", add())
            .await
            .is_error,
        Some(true)
    );
    let asset = json!({"id":1,"title":"Triangle","sha256":"a".repeat(64),"byte_len":24,
        "source_path":"Triangle.glb","triangles":1,"animation":null,"ignored_extensions":[]});
    for op in [
        "add_model_asset",
        "update_model_asset",
        "remove_model_asset",
    ] {
        assert!(
            !kinewright_agent::capability_tool_names()
                .unwrap()
                .iter()
                .any(|name| name == op)
        );
        let edit = if op == "remove_model_asset" {
            json!({"op":op,"model_asset":1})
        } else {
            json!({"op":op,"asset":asset})
        };
        for operation in [
            edit.clone(),
            json!({"op":"in_composite","composite":1,"operation":edit}),
        ] {
            let refusal = prepare_plan(client, 0, json!([operation])).await;
            assert_eq!(refusal.is_error, Some(true));
            assert!(
                refusal.content[0]
                    .as_text()
                    .unwrap()
                    .text
                    .contains("import_model"),
                "{refusal:?}"
            );
        }
    }
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn model_import_checks_revision_authority_and_approval_before_io() {
    let restricted = Project::start(true).await;
    restricted.save();
    assert_eq!(
        restricted.import(0).await["code"],
        "model_store_unavailable"
    );
    assert!(
        restricted
            .server
            .confirmations()
            .pending_requests()
            .is_empty()
    );
    restricted.finish().await;

    let project = Project::start(false).await;
    let broker = project.server.confirmations();
    assert_eq!(project.import(0).await["code"], "project_not_saved");
    project.save();
    assert_eq!(project.import(1).await["code"], "revision_conflict");
    assert!(broker.pending_requests().is_empty());
    let respond = async |switch: bool| {
        loop {
            if let Some(request) = broker.pending_requests().first() {
                assert_eq!(request.tool_name, "import_model");
                assert!(request.description.contains("Triangle.glb"));
                assert!(request.description.contains("edit.kinewright"));
                if switch {
                    project
                        .server
                        .set_project_path(Some(project.root.join("other.kinewright")));
                    assert!(broker.approve(request.id));
                } else {
                    assert!(broker.reject(request.id, "cancel"));
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    for (switch, code) in [(false, "import_refused"), (true, "project_changed")] {
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(project.import(0), respond(switch))
        })
        .await
        .unwrap();
        assert_eq!(reply["code"], code, "{reply}");
    }
    project.save();
    std::fs::write(project.root.join("Triangle.glb"), b"malformed").unwrap();
    let approvals = cc7_approve_confirmations(broker, "import_model");
    assert_eq!(project.import(0).await["code"], "model_import_failed");
    approvals.assert_approved_and_stop("import_model");
    assert!(!project.root.join("edit.kinewright-assets/models").exists());
    assert!(!project.root.join("other.kinewright-assets").exists());
    assert!(query_document(&project.core).model_assets.is_empty());
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_cannot_follow_a_revision_change_or_revocation() {
    let project = Project::start(false).await;
    project.save();
    std::fs::write(
        project.root.join("Triangle.glb"),
        kinewright_media::model_fixture(),
    )
    .unwrap();
    let broker = project.server.confirmations();
    for (revision, code) in [(0, "revision_conflict"), (1, "model_store_unavailable")] {
        let approve = async {
            loop {
                if let Some(request) = broker.pending_requests().first() {
                    if revision == 0 {
                        project
                            .core
                            .request(Command::Do(kinewright_core::Operation::AddTrack {
                                track: kinewright_core::Track {
                                    id: kinewright_core::TrackId(1),
                                    kind: kinewright_core::TrackKind::Video,
                                    name: None,
                                    sync_lock: true,
                                    clips: vec![],
                                },
                            }))
                            .unwrap();
                    } else {
                        project.origin.revoke_legacy_media();
                    }
                    assert!(broker.approve(request.id));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(project.import(revision), approve)
        })
        .await
        .unwrap();
        assert_eq!(reply["code"], code, "{reply}");
        assert!(!project.root.join("edit.kinewright-assets").exists());
        assert!(query_document(&project.core).model_assets.is_empty());
    }
    project.finish().await;
}

async fn import_triangle(project: &Project) {
    project.save();
    let source = project.root.join("Triangle.glb");
    let bytes = kinewright_media::model_fixture();
    std::fs::write(&source, &bytes).unwrap();
    let approvals = cc7_approve_confirmations(project.server.confirmations(), "import_model");
    let imported = project.import(0).await;
    assert_eq!(imported["applied"], true, "{imported}");
    assert_eq!(imported["timeline_revision"], 1);
    assert_eq!(imported["model_asset"]["id"], 1);
    assert_eq!(imported["model_asset"]["triangles"], 1);
    assert!(imported["model_asset"].get("source_path").is_none());
    let repeated = project.import(1).await;
    assert_eq!(repeated["reused_existing_asset"], true);
    assert_eq!(repeated["applied"], false);
    assert_eq!(repeated["timeline_revision"], 1);
    assert_eq!(repeated["model_asset"], imported["model_asset"]);
    assert_eq!(
        approvals.approved.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    approvals.assert_approved_and_stop("import_model");
    std::fs::remove_file(source).unwrap();
    let assets = query_document(&project.core).model_assets;
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].sha256, kinewright_media::sha256_bytes(&bytes));
    assert_eq!(
        std::fs::read(project.root.join(format!(
            "edit.kinewright-assets/models/{}.glb",
            assets[0].sha256
        )))
        .unwrap(),
        bytes
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn model_import_keys_saved_moves_and_undo_use_the_stored_triangle() {
    let project = Project::start(false).await;
    let client = &project.client;
    let original = query_document(&project.core);
    assert_eq!(
        prepare_plan(client, 0, json!([track(), add()]))
            .await
            .is_error,
        Some(true)
    );
    import_triangle(&project).await;
    let imported = query_document(&project.core);
    let mut operations = vec![track(), add()];
    for parameter in kinewright_core::effect_descriptor(MODEL_EFFECT)
        .unwrap()
        .parameters
    {
        operations.push(json!({"op":"set_effect_keyframes","clip":1,"effect":1,"name":parameter.name,
            "curve":{"motion":{"frames":30,"protected":{"intro":0,"outro":0},"positions":[0,29]},"keyframes":[
                {"at":0,"value":parameter.neutral,"interpolation":"linear"},
                {"at":29,"value":parameter.neutral + 1,"interpolation":"linear"}
            ]}}));
    }
    mo3_commit(client, 1, json!(operations)).await;
    let keyed = query_document(&project.core);
    let clip = &keyed.tracks[0].clips[0];
    assert_eq!(clip.effects[0].keyframes.len(), 11);
    assert_eq!(ModelLook::at(clip, TimeCode::ZERO), ModelLook::default());
    assert_eq!(ModelLook::at(clip, TimeCode(29)).lens_mm, 51);
    let invalid = json!({"op":"set_effect_param","clip":1,"effect":1,"name":"lens_mm","value":301});
    assert_eq!(
        prepare_plan(client, 2, json!([invalid])).await.is_error,
        Some(true)
    );
    assert_eq!(query_document(&project.core), keyed);
    mo3_commit(
        client,
        2,
        json!([{"op":"trim_clip","clip":1,"new_source":{"start":0,"end":20}}]),
    )
    .await;
    let trimmed = query_document(&project.core);
    assert_eq!(
        ModelLook::at(&trimmed.tracks[0].clips[0], TimeCode(19)).lens_mm,
        51
    );
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    for word in ["model=1", "Triangle", "1:model(", "auto-fit"] {
        assert!(text.contains(word), "{text}");
    }
    let preview = invoke_capability(
        client,
        "preview_solo",
        json!({"clip_id":1,"expected_revision":3,"full_res":true}),
    )
    .await;
    assert_eq!(preview.is_error, Some(false), "{preview:?}");
    let image = mo2_solo_png(&preview);
    assert!(image.get_pixel(80, 45)[0] > 80);
    assert_eq!(image.get_pixel(0, 0)[0], 0);
    let review = invoke_capability(
        client,
        "get_review_range",
        json!({"expected_revision":3,"range":{"start":0,"end":3},"format":"frames_and_audio"}),
    )
    .await;
    assert_eq!(review.is_error, Some(false), "{review:?}");
    let layer = &review.structured_content.unwrap()["landmarks"][0]["layers"][0];
    assert_eq!(layer["model_asset_id"], 1);
    assert_eq!(layer["model_frame"], 0);
    for expected in [keyed, imported, original] {
        project.core.request(Command::Undo).unwrap();
        assert_eq!(query_document(&project.core), expected);
    }
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn model_inside_a_shot_keeps_its_id_controls_and_preview() {
    let project = Project::start(false).await;
    import_triangle(&project).await;
    let inside = |op: Value| json!({"op":"in_composite","composite":1,"operation":op});
    let mut model = add();
    model["effects"] = json!([{"id":7,"name":"model","parameters":{"lens_mm":45}}]);
    let client = &project.client;
    mo3_commit(client,1,json!([
        {"op":"add_composite","composite":1,"name":"Tri"},
        inside(track()),inside(model),
        inside(json!({"op":"set_effect_param","clip":1,"effect":7,"name":"light_basis_points","value":9500}))
    ])).await;
    let status = invoke_capability(client, "get_color_context", json!({})).await;
    let row = &status.structured_content.unwrap()["clips"][0];
    assert_eq!(row["content"], "model");
    assert_eq!(row["inside_composite"], 1);
    assert_eq!(row["model_asset_id"], 1);
    let info = invoke_capability(client, "get_clip_info", json!({"clip_id":1})).await;
    let detail = &info.content[0].as_text().unwrap().text;
    let (shot, pixel) = mo3_open_shot(client, json!({"composite":1,"timecode":0})).await;
    for word in [
        "model=1",
        "7:model(",
        "lens_mm=45",
        "light_basis_points=9500",
    ] {
        assert!(shot.contains(word), "{shot}");
        assert!(detail.contains(word), "{detail}");
    }
    assert!(pixel.unwrap()[0] > 80);
    project.finish().await;
}
