//! Cameras on model clips: finding them, choosing one and taking it off.

use super::*;
use kinewright_core::{MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera};

/// The fixture has one surface, "Display", and one camera, "Dolly".
pub(super) async fn camera_project(forget: impl FnOnce(&mut ModelAsset)) -> (Project, ModelAsset) {
    let mut whole = None;
    let project = stored_project(kinewright_media::model_camera_fixture(), |asset| {
        whole = Some(asset.clone());
        forget(asset);
    })
    .await;
    let whole = whole.unwrap();
    assert!(whole.cameras.as_ref().unwrap()[0].starts_with("Dolly#"));
    (project, whole)
}

async fn list(project: &Project, tool: &str, args: Value) -> Value {
    let result = invoke_capability(&project.client, tool, args).await;
    result
        .structured_content
        .unwrap_or_else(|| panic!("{:?}", result.content))
}

fn set(camera: &Value) -> Value {
    json!({"op":"set_model_camera","clip":1,"camera":camera})
}

fn inside(shot: u64, operation: &Value) -> Value {
    json!({"op":"in_composite","composite":shot,"operation":operation})
}

fn matched() -> MatchedCamera {
    MatchedCamera {
        lens_um: 36_504,
        tilt_mdeg: 23_049,
        yaw_mdeg: -3_000,
        roll_mdeg: 8_049,
        center_x_ppm: 750_000,
        center_y_ppm: 500_000,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cameras_are_listed_apart_from_surfaces_in_pages_with_the_keys_a_plan_takes() {
    let project = Project::start(false).await;
    let mut cameras: Vec<_> = (0..63).map(|n| format!("Shot {n}#{n:032x}")).collect();
    cameras.push(format!("Camera@{:032x}", 7));
    cameras.sort();
    for (id, cameras) in [(1, Some(cameras.clone())), (2, None), (3, Some(vec![]))] {
        let asset = ModelAsset {
            id: kinewright_core::ModelAssetId(id),
            title: "Set".into(),
            sha256: format!("{id:064x}"),
            byte_len: 24,
            source_path: "/private/Set.glb".into(),
            triangles: 2,
            animation: None,
            ignored_extensions: vec![],
            parts: Some(vec![]),
            cameras,
        };
        let add = kinewright_core::Operation::AddModelAsset { asset };
        project.core.request(Command::Do(add)).unwrap();
    }
    let page = async |args: Value| {
        let page = list(&project, "get_model_cameras", args).await;
        assert!(!page.to_string().contains("/private"), "{page}");
        page
    };
    let mut found = Vec::new();
    let mut args = json!({"model_asset":1});
    for size in [50, 14] {
        let page = page(args.clone()).await;
        assert_eq!(
            (&page["inspected"], &page["total"]),
            (&json!(true), &json!(64))
        );
        let rows = page["cameras"].as_array().unwrap();
        assert_eq!(rows.len(), size, "{page}");
        for row in rows {
            let key = row["camera"].as_str().unwrap().to_owned();
            assert_eq!(row["file_specific"], key.contains('@'), "{row}");
            assert_eq!(row["name"], key.split(['#', '@']).next().unwrap());
            found.push(key);
        }
        args["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(found, cameras);
    assert!(args["cursor"].is_null());
    for (args, code) in [
        (json!({"model_asset":9}), "unknown_model_asset"),
        (json!({"model_asset":1,"cursor":"Gone"}), "invalid_cursor"),
        (json!({"model_asset":1,"limit":0}), "invalid_limit"),
        (json!({"model_asset":1,"limit":201}), "invalid_limit"),
    ] {
        assert_eq!(page(args).await["code"], code);
    }
    // Not looked at yet is not the same as having none.
    let unread = page(json!({"model_asset":2})).await;
    assert_eq!(
        (&unread["inspected"], &unread["total"]),
        (&json!(false), &json!(null))
    );
    assert!(unread["next"].as_str().unwrap().contains("import_model"));
    let none = page(json!({"model_asset":3})).await;
    assert_eq!(
        (&none["inspected"], &none["total"]),
        (&json!(true), &json!(0))
    );
    let surfaces = list(&project, "get_model_parts", json!({"model_asset":1})).await;
    assert_eq!(surfaces["total"], 0, "{surfaces}");
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_list_is_read_once_and_the_other_one_stays() {
    for (parts, cameras) in [(true, false), (false, true), (false, false)] {
        let (project, whole) = camera_project(|asset| {
            if !parts {
                asset.parts = None;
            }
            if !cameras {
                asset.cameras = None;
            }
        })
        .await;
        let before = query_document(&project.core);
        let start = revision(&project).await;
        for (tool, known) in [("get_model_parts", parts), ("get_model_cameras", cameras)] {
            let listed = list(&project, tool, json!({"model_asset":1})).await;
            assert_eq!(listed["inspected"], known, "{listed}");
        }

        let refused = answering(&project, inspect(&project, start), || {}, false).await;
        assert_eq!(refused["code"], "import_refused", "{refused}");
        assert_eq!(query_document(&project.core), before);

        let done = answering(&project, inspect(&project, start), || {}, true).await;
        assert_eq!(done["applied"], true, "{done}");
        assert_eq!(done["timeline_revision"], start + 1);
        assert_eq!(
            (
                &done["model_asset"]["screen_parts"],
                &done["model_asset"]["cameras"]
            ),
            (&json!(1), &json!(1))
        );
        assert_eq!(
            query_document(&project.core).model_assets,
            std::slice::from_ref(&whole)
        );
        let listed = list(&project, "get_model_cameras", json!({"model_asset":1})).await;
        assert_eq!(
            listed["cameras"][0]["camera"],
            whole.cameras.as_ref().unwrap()[0]
        );
        assert_eq!(listed["cameras"][0]["name"], "Dolly");

        // Asking again reads nothing, writes nothing and asks nobody.
        let again = inspect(&project, start + 1).await;
        assert_eq!(again["applied"], false, "{again}");
        assert_eq!(again["timeline_revision"], start + 1);
        assert!(project.server.confirmations().pending_requests().is_empty());
        project.core.request(Command::Undo).unwrap();
        assert_eq!(query_document(&project.core), before);
        project.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_only_the_cameras_keeps_every_import_guard() {
    let (project, _) = camera_project(|asset| asset.cameras = None).await;
    let now = revision(&project).await;
    let before = query_document(&project.core).model_assets;
    let saved = project.root.join("edit.kinewright");
    assert_eq!(
        inspect(&project, now + 1).await["code"],
        "revision_conflict"
    );
    let elsewhere = || {
        let other = project.root.join("other.kinewright");
        project.server.set_project_path(Some(other));
    };
    let refused = answering(&project, inspect(&project, now), elsewhere, true).await;
    assert_eq!(refused["code"], "project_changed", "{refused}");
    project.server.set_project_path(Some(saved));

    // A stored file that is not the one registered is never read for cameras.
    let file = project.root.join(format!(
        "edit.kinewright-assets/models/{}.glb",
        before[0].sha256
    ));
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, kinewright_media::model_fixture()).unwrap();
    let refused = answering(&project, inspect(&project, now), || {}, true).await;
    assert_eq!(refused["code"], "model_import_failed", "{refused}");
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, bytes).unwrap();

    let revoke = || project.origin.revoke_legacy_media();
    let refused = answering(&project, inspect(&project, now), revoke, true).await;
    assert_eq!(refused["code"], "model_store_unavailable", "{refused}");
    assert_eq!(query_document(&project.core).model_assets, before);
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_finds_the_camera_capabilities_outside_the_served_tools() {
    let project = Project::start(false).await;
    let served = project.client.list_tools(None).await.unwrap().tools;
    assert_eq!(served.len(), 7);
    for query in ["model camera", "perspective camera 3D"] {
        let request = CallToolRequestParams::new("search_capabilities")
            .with_arguments(json!({"query":query}).as_object().unwrap().clone());
        let results = project.client.call_tool(request).await.unwrap();
        let results = results.structured_content.unwrap();
        let rows = results["capabilities"].as_array().unwrap();
        assert!(
            rows.iter().any(|row| row["name"] == "get_model_cameras"),
            "{query}: {results}"
        );
        if query == "model camera" {
            assert!(
                rows.iter().any(|row| row["name"] == "set_model_camera"),
                "{query}: {results}"
            );
        }
    }
    project.finish().await;
}

/// The model clip of `document`, wherever it is.
pub(super) fn model(document: &Document) -> &kinewright_core::Clip {
    document
        .every_clip()
        .find(|clip| clip.content.model_asset().is_some())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_chooses_matches_and_resets_a_camera_beside_a_screen_and_a_shutter() {
    for nested in [false, true] {
        let (project, whole) = camera_project(|_| {}).await;
        let client = &project.client;
        panel_and_model(&project).await;
        let part = &whole.parts.as_ref().unwrap()[0];
        let shutter = json!({"op":"add_effect","clip":1,"effect":{
            "id":6,"name":MODEL_SHUTTER_EFFECT,"parameters":{"shutter_degrees":180}}});
        mo3_commit(client, 2, json!([show(part, 1), shutter])).await;
        let keys = json!({"op":"set_effect_keyframes","clip":1,"effect":6,
            "name":"shutter_degrees","curve":{"keyframes":[
                {"at":0,"value":0,"interpolation":"linear"},
                {"at":29,"value":360,"interpolation":"linear"}]}});
        mo3_commit(client, 3, json!([keys])).await;
        let mut now = 4;
        if nested {
            let make = json!({"op":"make_composite","composite":2,"name":"Desk","clips":[1]});
            mo3_commit(client, now, json!([make])).await;
            now += 1;
        }
        let place = |edit: Value| if nested { inside(2, &edit) } else { edit };
        let plain = query_document(&project.core);
        assert_eq!(model(&plain).content.model_camera(), None);
        let mut states = vec![plain.clone()];
        for camera in [
            ModelCamera::File {
                key: whole.cameras.as_ref().unwrap()[0].clone(),
            },
            ModelCamera::Matched(matched()),
        ] {
            mo3_commit(client, now, json!([place(set(&json!(camera)))])).await;
            now += 1;
            let document = query_document(&project.core);
            let clip = model(&document);
            assert_eq!(clip.content.model_camera(), Some(&camera));
            assert_eq!(
                clip.content.model_screen(),
                model(&plain).content.model_screen()
            );
            assert_eq!(clip.effects, model(&plain).effects);

            let info = invoke_capability(client, "get_clip_info", json!({"clip_id":1})).await;
            let text = &info.content[0].as_text().unwrap().text;
            for words in [
                format!("camera={}", json!(camera)),
                format!("6:{MODEL_SHUTTER_EFFECT}("),
            ] {
                assert!(text.contains(&words), "{words}: {text}");
            }
            let context = list(&project, "get_color_context", json!({})).await;
            let row = (context["clips"].as_array().unwrap().iter())
                .find(|row| row["model_asset_id"] == 1)
                .unwrap();
            assert_eq!(row["model_camera"], json!(camera));
            assert_eq!(row["model_screen"]["composite_id"], 1);
            states.push(document);
        }
        mo3_commit(client, now, json!([place(set(&Value::Null))])).await;
        assert_eq!(query_document(&project.core), plain);
        for expected in states.into_iter().rev() {
            project.core.request(Command::Undo).unwrap();
            assert_eq!(query_document(&project.core), expected);
        }
        project.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_cannot_use_a_camera_that_is_not_there_or_out_of_range() {
    let (project, whole) = camera_project(|asset| asset.cameras = None).await;
    let client = &project.client;
    panel_and_model(&project).await;
    let start = revision(&project).await;
    let key = &whole.cameras.as_ref().unwrap()[0];
    let refusal = async |start: u64, edit: Value| {
        let before = query_document(&project.core);
        let reply = prepare_plan(client, start, json!([edit])).await;
        assert_eq!(reply.is_error, Some(true), "{reply:?}");
        assert_eq!(query_document(&project.core), before);
        reply.content[0].as_text().unwrap().text.clone()
    };
    let unread = refusal(start, set(&json!({"file":{"key":key}}))).await;
    assert!(unread.contains("clip 1 needs model camera"), "{unread}");
    // A matched camera needs nothing from the file.
    let plan = json!([set(&json!(ModelCamera::Matched(matched())))]);
    assert_eq!(
        prepare_plan(client, start, plan).await.is_error,
        Some(false)
    );
    let read = answering(&project, inspect(&project, start), || {}, true).await;
    assert_eq!(read["applied"], true, "{read}");

    let start = start + 1;
    let mut wide = json!(ModelCamera::Matched(matched()));
    wide["matched"]["lens_um"] = json!(300_001);
    let mut extra = json!(ModelCamera::Matched(matched()));
    extra["matched"]["error"] = json!(0);
    for camera in [
        json!({"file":{"key":"Dolly"}}),
        json!({"file":{"key":format!("Dolly#{}", "0".repeat(32))}}),
        wide,
        extra,
        json!(key),
    ] {
        refusal(start, set(&camera)).await;
    }
    let omitted = refusal(start, json!({"op":"set_model_camera","clip":1})).await;
    assert!(
        omitted.contains("camera") && omitted.contains("missing"),
        "{omitted}"
    );
    // The solid inside "Panel" is not a model, and clip 1 is not in that shot.
    let clip = json!({"op":"set_model_camera","clip":2,"camera":null});
    let solid = refusal(start, inside(1, &clip)).await;
    assert!(solid.contains("only a model clip"), "{solid}");
    let elsewhere = refusal(start, inside(1, &set(&Value::Null))).await;
    assert!(elsewhere.contains("without in_composite"), "{elsewhere}");
    project.finish().await;
}
