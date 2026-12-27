use super::{
    Arc, BASE64, CallToolRequestParams, CallToolResult, Command, Core, Document, Duration,
    FfmpegMediaEngine, McpServer, PathBuf, RoleClient, RunningService,
    StreamableHttpClientTransport, TimeCode, cc7_approve_confirmations, invoke_capability, json,
    mo2_solo_png, mo3_commit, mo3_open_shot, prepare_plan, query_document,
};
use base64::Engine as _;
use kinewright_core::{MODEL_EFFECT, MediaSourceOrigin, ModelAsset, ModelLook};
use rmcp::ServiceExt as _;
use serde_json::Value;

#[path = "models/blender.rs"]
mod blender;
#[path = "models/camera_match.rs"]
mod camera_match;
#[path = "models/cameras.rs"]
mod cameras;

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

/// A saved project with the model `bytes` registered through the server.
/// `forget` clears what a project saved by an older version does not have.
async fn stored_project(bytes: Vec<u8>, forget: impl FnOnce(&mut ModelAsset)) -> Project {
    let root = Project::start(false).await;
    root.save();
    let source = root.root.join("Triangle.glb");
    std::fs::write(&source, bytes).unwrap();
    let approvals = cc7_approve_confirmations(root.server.confirmations(), "import_model");
    let imported = root.import(0).await;
    approvals.assert_approved_and_stop("import_model");
    std::fs::remove_file(source).unwrap();
    let registered = query_document(&root.core).model_assets.remove(0);
    let found = &imported["model_asset"];
    assert_eq!(
        found["screen_parts"],
        registered.parts.as_ref().unwrap().len()
    );
    assert_eq!(found["cameras"], registered.cameras.as_ref().unwrap().len());
    let mut asset = registered.clone();
    forget(&mut asset);
    if asset != registered {
        for command in [
            Command::Undo,
            Command::Do(kinewright_core::Operation::AddModelAsset {
                asset: asset.clone(),
            }),
        ] {
            root.core.request(command).unwrap();
        }
        assert_eq!(query_document(&root.core).model_assets, [asset]);
    }
    root
}

/// A saved project with the fixture's one surface, "Display", registered.
/// `legacy` clears its lists, as a project saved before there were any.
async fn screen_project(legacy: bool) -> (Project, String) {
    let mut found = None;
    let root = stored_project(kinewright_media::model_screen_fixture(), |asset| {
        found.clone_from(&asset.parts);
        assert_eq!(asset.cameras, Some(vec![]));
        if legacy {
            (asset.parts, asset.cameras) = (None, None);
        }
    })
    .await;
    let part = found.unwrap().remove(0);
    assert!(part.starts_with("Display"), "{part}");
    (root, part)
}

async fn revision(project: &Project) -> u64 {
    let list =
        invoke_capability(&project.client, "get_model_parts", json!({"model_asset":1})).await;
    list.structured_content.unwrap()["timeline_revision"]
        .as_u64()
        .unwrap()
}

async fn inspect(project: &Project, revision: u64) -> Value {
    let args = json!({"model_asset":1,"expected_revision":revision});
    let result = invoke_capability(&project.client, "import_model", args).await;
    result
        .structured_content
        .unwrap_or_else(|| panic!("{:?}", result.content))
}

/// Answer the one question asked while `ask` runs, after doing `first`.
async fn answering<T>(
    project: &Project,
    ask: impl Future<Output = T>,
    first: impl FnOnce(),
    approve: bool,
) -> T {
    let broker = project.server.confirmations();
    let answer = async {
        loop {
            if let Some(request) = broker.pending_requests().first() {
                assert_eq!(request.tool_name, "import_model");
                assert!(request.description.contains("Triangle"), "{request:?}");
                assert!(request.description.contains("edit.kinewright"));
                first();
                if approve {
                    assert!(broker.approve(request.id));
                } else {
                    assert!(broker.reject(request.id, "cancel"));
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let both = async { tokio::join!(ask, answer) };
    tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .unwrap()
        .0
}

#[tokio::test(flavor = "multi_thread")]
async fn model_parts_are_listed_in_pages_with_the_keys_a_plan_takes() {
    let project = Project::start(false).await;
    let key = |name: &str, mark: char, n: usize| format!("{name}{mark}{n:032x}");
    let mut parts: Vec<_> = (0..70).map(|n| key("Screen", '#', n)).collect();
    parts.push(key("Part 3", '@', 7));
    parts.sort();
    let asset = |id: u64, parts: Option<Vec<String>>| ModelAsset {
        id: kinewright_core::ModelAssetId(id),
        title: "Wall".into(),
        sha256: format!("{id:064x}"),
        byte_len: 24,
        source_path: "/private/Wall.glb".into(),
        triangles: 2,
        animation: None,
        ignored_extensions: vec![],
        parts,
        cameras: None,
    };
    for asset in [
        asset(1, Some(parts.clone())),
        asset(2, None),
        asset(3, Some(vec![])),
    ] {
        let add = kinewright_core::Operation::AddModelAsset { asset };
        project.core.request(Command::Do(add)).unwrap();
    }
    let list = async |args: Value| {
        let result = invoke_capability(&project.client, "get_model_parts", args).await;
        assert!(!format!("{result:?}").contains("/private"), "{result:?}");
        result
    };
    let mut found = Vec::new();
    let mut args = json!({"model_asset":1,"limit":30});
    for size in [30, 30, 11] {
        let page = list(args.clone()).await.structured_content.unwrap();
        assert_eq!(
            (&page["timeline_revision"], &page["total"]),
            (&json!(3), &json!(71))
        );
        let rows = page["parts"].as_array().unwrap();
        assert_eq!(rows.len(), size, "{page}");
        for row in rows {
            let part = row["part"].as_str().unwrap().to_owned();
            assert_eq!(row["file_specific"], part.contains('@'), "{row}");
            assert_eq!(row["name"], part.split(['#', '@']).next().unwrap());
            found.push(part);
        }
        args["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(found, parts);
    assert!(args["cursor"].is_null());
    assert_eq!(
        list(json!({"model_asset":1}))
            .await
            .structured_content
            .unwrap()["parts"]
            .as_array()
            .unwrap()
            .len(),
        50
    );
    for (args, code) in [
        (json!({"model_asset":9}), "unknown_model_asset"),
        (
            json!({"model_asset":1,"cursor":key("Gone", '#', 1)}),
            "invalid_cursor",
        ),
        (json!({"model_asset":1,"limit":0}), "invalid_limit"),
        (json!({"model_asset":1,"limit":201}), "invalid_limit"),
    ] {
        let refused = list(args).await;
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(refused.structured_content.unwrap()["code"], code);
    }
    // Not looked at yet is not the same as nothing to show a shot on.
    let unknown = list(json!({"model_asset":2}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(unknown["inspected"], false);
    assert!(unknown["total"].is_null());
    assert!(unknown["next"].as_str().unwrap().contains("import_model"));
    let none = list(json!({"model_asset":3}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(
        (&none["inspected"], &none["total"]),
        (&json!(true), &json!(0))
    );
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_finds_the_screen_capabilities_outside_the_served_tools() {
    let project = Project::start(false).await;
    let served = project.client.list_tools(None).await.unwrap().tools;
    assert_eq!(served.len(), 7);
    for query in ["model screen", "surface"] {
        let args = json!({"query":query});
        let results = project
            .client
            .call_tool(
                CallToolRequestParams::new("search_capabilities")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let rows = results["capabilities"].as_array().unwrap();
        for name in ["get_model_parts", "set_model_screen"] {
            assert!(
                rows.iter().any(|row| row["name"] == name),
                "{query}: {results}"
            );
        }
    }
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_model_gains_its_surfaces_once_with_approval() {
    let (project, part) = screen_project(true).await;
    let before = query_document(&project.core);
    let start = revision(&project).await;
    let list = json!({"model_asset":1});
    let listed = invoke_capability(&project.client, "get_model_parts", list.clone()).await;
    assert_eq!(listed.structured_content.unwrap()["inspected"], false);

    // The person's own copy is gone, so only the stored file can be read.
    assert!(!std::path::Path::new(&before.model_assets[0].source_path).exists());
    let done = answering(&project, inspect(&project, start), || {}, true).await;
    assert_eq!(done["applied"], true, "{done}");
    assert_eq!(done["timeline_revision"], start + 1);
    assert_eq!(done["model_asset"]["id"], 1);
    assert_eq!(done["model_asset"]["screen_parts"], 1);
    let mut expected = before.clone();
    expected.model_assets[0].parts = Some(vec![part.clone()]);
    expected.model_assets[0].cameras = Some(vec![]);
    assert_eq!(query_document(&project.core), expected);
    let listed = invoke_capability(&project.client, "get_model_parts", list).await;
    let listed = listed.structured_content.unwrap();
    assert_eq!(listed["parts"][0]["part"], part);
    assert_eq!(listed["parts"][0]["name"], "Display");

    // Asking again reads nothing, writes nothing and asks nobody.
    let again = inspect(&project, start + 1).await;
    assert_eq!(again["applied"], false, "{again}");
    assert_eq!(again["timeline_revision"], start + 1);
    let broker = project.server.confirmations();
    assert!(broker.pending_requests().is_empty());
    project.core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&project.core), before);
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_an_old_model_keeps_every_import_guard() {
    for args in [
        json!({"expected_revision":0}),
        json!({"expected_revision":0,"path":"/x.glb","model_asset":1}),
    ] {
        let project = Project::start(false).await;
        project.save();
        let refused = invoke_capability(&project.client, "import_model", args).await;
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.structured_content.unwrap()["code"],
            "invalid_source"
        );
        project.finish().await;
    }
    let restricted = Project::start(true).await;
    restricted.save();
    assert_eq!(
        inspect(&restricted, 0).await["code"],
        "model_store_unavailable"
    );
    restricted.finish().await;

    let (project, _) = screen_project(true).await;
    let broker = project.server.confirmations();
    let now = revision(&project).await;
    let before = query_document(&project.core);
    let saved = project.root.join("edit.kinewright");
    assert_eq!(
        inspect(&project, now + 1).await["code"],
        "revision_conflict"
    );
    let unknown = json!({"model_asset":7,"expected_revision":now});
    let unknown = invoke_capability(&project.client, "import_model", unknown).await;
    assert_eq!(
        unknown.structured_content.unwrap()["code"],
        "unknown_model_asset"
    );
    project.server.set_project_path(None);
    assert_eq!(inspect(&project, now).await["code"], "project_not_saved");
    project.server.set_project_path(Some(saved.clone()));
    assert!(broker.pending_requests().is_empty());

    let refused = answering(&project, inspect(&project, now), || {}, false).await;
    assert_eq!(refused["code"], "import_refused", "{refused}");
    let elsewhere = || {
        let other = project.root.join("other.kinewright");
        project.server.set_project_path(Some(other));
    };
    let refused = answering(&project, inspect(&project, now), elsewhere, true).await;
    assert_eq!(refused["code"], "project_changed", "{refused}");
    project.server.set_project_path(Some(saved));

    // A stored file that is not the one registered is never read for surfaces.
    let store = project.root.join("edit.kinewright-assets/models");
    let file = store.join(format!("{}.glb", before.model_assets[0].sha256));
    let bytes = std::fs::read(&file).unwrap();
    let writable = |on: bool| {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if on { 0o644 } else { 0o444 };
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    writable(true);
    std::fs::write(&file, kinewright_media::model_fixture()).unwrap();
    let refused = answering(&project, inspect(&project, now), || {}, true).await;
    assert_eq!(refused["code"], "model_import_failed", "{refused}");
    std::fs::write(&file, bytes).unwrap();
    writable(false);
    assert_eq!(query_document(&project.core), before);

    let edit = || {
        let shot = kinewright_core::Operation::AddComposite {
            composite: kinewright_core::CompositeId(1),
            name: "Later".into(),
        };
        project.core.request(Command::Do(shot)).unwrap();
    };
    let refused = answering(&project, inspect(&project, now), edit, true).await;
    assert_eq!(refused["code"], "revision_conflict", "{refused}");
    let revoke = || project.origin.revoke_legacy_media();
    let refused = answering(&project, inspect(&project, now + 1), revoke, true).await;
    assert_eq!(refused["code"], "model_store_unavailable", "{refused}");
    assert_eq!(
        query_document(&project.core).model_assets,
        before.model_assets
    );
    project.finish().await;
}

fn show(part: &str, shot: u64) -> Value {
    json!({"op":"set_model_screen","clip":1,"screen":{"part":part,"shot":shot}})
}

/// A shot of one red solid, "Panel", and the fixture model on track 1.
async fn panel_and_model(project: &Project) {
    let inside = |op: Value| json!({"op":"in_composite","composite":1,"operation":op});
    let solid = json!({"op":"add_solid_clip","track":2,"timeline_start":0,"duration":30,
        "color":{"r":255,"g":0,"b":0}});
    let inner = json!({"op":"add_track","track":{"id":2,"kind":"Video","clips":[]}});
    let start = revision(project).await;
    mo3_commit(
        &project.client,
        start,
        json!([
            track(), add(),
            {"op":"add_composite","composite":1,"name":"Panel"},
            inside(inner), inside(solid)
        ]),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_puts_a_shot_on_a_model_screen_and_takes_it_off() {
    let (project, part) = screen_project(false).await;
    let client = &project.client;
    panel_and_model(&project).await;
    let plain = query_document(&project.core);
    assert_eq!(plain.tracks[0].clips[0].content.model_screen(), None);

    let edits = json!([show(&part, 1), {"op":"add_effect","clip":1,
        "effect":{"id":5,"name":"model_floor","parameters":{"tilt_tenths":100}}}]);
    mo3_commit(client, 2, edits).await;
    let shown = query_document(&project.core);
    let screen = shown.tracks[0].clips[0].content.model_screen().unwrap();
    assert_eq!((screen.part.as_str(), screen.shot.0), (part.as_str(), 1));

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let info = invoke_capability(client, "get_clip_info", json!({"clip_id":1})).await;
    for reply in [state, info] {
        let text = &reply.content[0].as_text().unwrap().text;
        let screen = format!("model=1 screen=composite:1 part={part:?}");
        for words in [screen.as_str(), "5:model_floor(", "tilt_tenths=100"] {
            assert!(text.contains(words), "{words}: {text}");
        }
    }
    let status = invoke_capability(client, "get_color_context", json!({})).await;
    let row = &status.structured_content.unwrap()["clips"][0];
    assert_eq!(row["model_screen"], json!({"part":part,"composite_id":1}));

    let review = invoke_capability(
        client,
        "get_review_range",
        json!({"expected_revision":3,"range":{"start":0,"end":3},"format":"frames_and_audio"}),
    )
    .await;
    assert_eq!(review.is_error, Some(false), "{review:?}");
    let layer = &review.structured_content.unwrap()["landmarks"][0]["layers"][0];
    assert_eq!(layer["model_asset_id"], 1);
    assert_eq!(layer["screen"]["shot_id"], 1);
    assert_eq!(layer["screen"]["layers"][0]["clip_id"], 2);

    let floor = json!([{"op":"set_effect_keyframes","clip":1,"effect":5,
        "name":"opacity_basis_points","curve":{"keyframes":[
            {"at":0,"value":0,"interpolation":"linear"},
            {"at":29,"value":8000,"interpolation":"linear"}]}}]);
    mo3_commit(client, 3, floor).await;

    // A clear is spelled out: leaving the screen out is an error, not a clear.
    let omitted = json!([{"op":"set_model_screen","clip":1}]);
    let refusal = prepare_plan(client, 4, omitted).await;
    assert_eq!(refusal.is_error, Some(true), "{refusal:?}");
    let message = &refusal.content[0].as_text().unwrap().text;
    assert!(
        message.contains("screen") && message.contains("missing"),
        "{message}"
    );
    assert_eq!(revision(&project).await, 4);
    let keyed = query_document(&project.core);
    mo3_commit(
        client,
        4,
        json!([{"op":"set_model_screen","clip":1,"screen":null}]),
    )
    .await;
    let cleared = query_document(&project.core);
    assert_eq!(
        cleared.tracks[0].clips[0].content,
        plain.tracks[0].clips[0].content
    );
    assert_eq!(cleared.composites, plain.composites);
    for expected in [cleared.clone(), keyed, shown, plain] {
        assert_eq!(query_document(&project.core), expected);
        project.core.request(Command::Undo).unwrap();
    }
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_cannot_put_a_shot_on_a_surface_that_is_not_there() {
    let (project, part) = screen_project(true).await;
    let client = &project.client;
    panel_and_model(&project).await;
    let start = revision(&project).await;
    let before = query_document(&project.core);
    let refusal = async |start: u64, edit: Value| {
        let reply = prepare_plan(client, start, json!([edit])).await;
        assert_eq!(reply.is_error, Some(true), "{reply:?}");
        reply.content[0].as_text().unwrap().text.clone()
    };
    let unread = refusal(start, show(&part, 1)).await;
    assert!(unread.contains("clip 1 needs model part"), "{unread}");
    assert_eq!(query_document(&project.core), before);
    let read = answering(&project, inspect(&project, start), || {}, true).await;
    assert_eq!(read["applied"], true, "{read}");
    let start = start + 1;
    let other = format!("Display#{}", "0".repeat(32));
    for edit in [
        show(&other, 1),
        show("Display", 1),
        show(&part, 9),
        json!({"op":"in_composite","composite":1,"operation":show(&part, 1)}),
    ] {
        refusal(start, edit).await;
    }

    // Inside a shot it works the same, and a shot cannot hold itself.
    let inside = |op: Value| json!({"op":"in_composite","composite":2,"operation":op});
    let nested = json!([
        {"op":"make_composite","composite":2,"name":"Desk","clips":[1]},
        inside(show(&part, 1))
    ]);
    mo3_commit(client, start, nested).await;
    let status = invoke_capability(client, "get_color_context", json!({})).await;
    let status = status.structured_content.unwrap();
    let row = (status["clips"].as_array().unwrap().iter())
        .find(|row| row["model_screen"]["composite_id"] == 1)
        .unwrap();
    assert_eq!(row["inside_composite"], 2);
    let placed = query_document(&project.core);
    refusal(start + 1, inside(show(&part, 2))).await;
    assert_eq!(query_document(&project.core), placed);
    project.finish().await;
}
