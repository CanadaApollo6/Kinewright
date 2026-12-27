use super::{
    Arc, CallToolRequestParams, Command, Core, Document, FfmpegMediaEngine, McpServer,
    StreamableHttpClientTransport, TimeCode, commit_request, invoke_capability, json,
    mo2_solo_start, mo3_commit, mo3_open_shot, prepare_plan, query_document,
};
use kinewright_core::{BlendMode, ClipContent, PARTICLE_EFFECT, ParticleLook, ParticlePreset};
use rmcp::ServiceExt as _;
use serde_json::Value;

fn add() -> Value {
    json!({"op":"add_particle_clip", "track":1, "timeline_start":0, "duration":30, "preset":"sparks"})
}

fn keys(name: &str, from: i64, to: i64) -> Value {
    json!({"op":"set_effect_keyframes", "clip":1, "effect":1, "name":name,
    "curve":{"keyframes":[
        {"at":0, "value":from, "interpolation":"linear"},
        {"at":20, "value":to, "interpolation":"linear"}
    ]}})
}

fn track(kind: &str) -> Value {
    json!({"op":"add_track","track":{"id":1,"kind":kind,"clips":[]}})
}

fn invalid_plans() -> [(Value, &'static str); 7] {
    let mut disabled = add();
    disabled["effects"] = json!([{"id":1,"name":"particles","enabled":false,"parameters":{}}]);
    let mut unknown = add();
    unknown["preset"] = json!("fog");
    [
        (json!([track("Audio"), add()]), "video track"),
        (json!([track("Video"), disabled]), "particles"),
        (json!([track("Video"), unknown]), "fog"),
        (
            json!([track("Video"), add(), keys("seed", 1, 2)]),
            "hold keyframes",
        ),
        (
            json!([track("Video"), add(), keys("amount", 1, 4097)]),
            "amount",
        ),
        (
            json!([track("Video"),add(),{"op":"remove_effect","clip":1,"effect":1}]),
            "removed",
        ),
        (
            json!([track("Video"),add(),{"op":"set_clip_audio","clip":1,
            "gain_tenth_db":0,"fade_in_frames":0,"fade_out_frames":0}]),
            "no sound",
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn particles_are_discoverable_with_units_limits_and_keys() {
    let (server, client) = mo2_solo_start(Document::default()).await;
    let call = |name: &'static str, args: Value| {
        client.call_tool(
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
        )
    };
    for term in ["particles", "dust", "sparks", "snow", "confetti", "embers"] {
        let found = call(
            "search_capabilities",
            json!({"query":term,"kinds":["edit_operation"]}),
        )
        .await
        .unwrap();
        let results = found.structured_content.unwrap();
        assert!(
            results["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "add_particle_clip"),
            "{term}: {results}"
        );
    }
    let opened = call("get_capability", json!({"name":"add_particle_clip"}))
        .await
        .unwrap();
    let body = opened.structured_content.unwrap();
    assert_eq!(body["invocation"], "prepare_edit_plan");
    let schema = &body["input_schema"];
    let guide = schema["allOf"][0]["properties"]["effects"]["description"]
        .as_str()
        .unwrap();
    for parameter in kinewright_core::effect_descriptor(PARTICLE_EFFECT)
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
    for text in [
        "10000",
        "shorter side",
        "set_effect_param",
        "set_effect_keyframes",
        r#"Seed keys require "interpolation":"hold""#,
    ] {
        assert!(guide.contains(text), "{guide}");
    }
    assert_eq!(
        invoke_capability(&client, "add_particle_clip", add())
            .await
            .is_error,
        Some(true)
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn particles_are_prepared_keyed_and_undone_atomically() {
    let original = Document::default();
    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    for (operations, reason) in invalid_plans() {
        let refused = prepare_plan(&client, 0, operations).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(
            refused.content[0].as_text().unwrap().text.contains(reason),
            "{refused:?}"
        );
        assert_eq!(query_document(&core), original);
    }
    let prepared = prepare_plan(&client, 0, json!([track("Video"), add()])).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let preview = &prepared.structured_content.as_ref().unwrap()["preview"];
    assert_eq!(preview["after_clips"], 1);
    assert_eq!(preview["destructive_operations"], json!([]));
    assert_eq!(query_document(&core), original);
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let added = query_document(&core);
    let clip = &added.tracks[0].clips[0];
    assert_eq!(clip.content, ClipContent::Particles(ParticlePreset::Sparks));
    assert_eq!(clip.blend_mode, BlendMode::Add);
    assert_eq!(
        ParticleLook::at(clip, TimeCode::ZERO),
        ParticlePreset::Sparks.look()
    );
    mo3_commit(
        &client,
        1,
        json!([
            {"op":"set_effect_param","clip":1,"effect":1,"name":"seed","value":123},
            keys("x_basis_points", 0, 10000), keys("y_basis_points", 7000, 9000),
            keys("size_basis_points", 80, 100), keys("amount", 0, 4096)
        ]),
    )
    .await;
    let keyed = query_document(&core);
    let look = ParticleLook::at(&keyed.tracks[0].clips[0], TimeCode(10));
    assert_eq!(
        (
            look.seed,
            look.x_basis_points,
            look.y_basis_points,
            look.size_basis_points,
            look.amount
        ),
        (123, 5000, 8000, 90, 2048)
    );
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    for field in [
        "particles=sparks",
        "1:particles(",
        "seed=123",
        "keyframes=amount",
    ] {
        assert!(text.contains(field), "{text}");
    }
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), added);
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn particles_inside_a_shot_keep_their_effect_id_and_overrides() {
    let (server, client) = mo2_solo_start(Document {
        resolution: (160, 90),
        ..Document::default()
    })
    .await;
    let inside =
        |operation: Value| json!({"op":"in_composite","composite":1,"operation":operation});
    let mut particles = add();
    particles["effects"] = json!([{"id":7,"name":"particles","parameters":{
        "amount":77,"x_basis_points":5000,"y_basis_points":5000,"size_basis_points":1500,
        "speed_basis_points":0,"gravity_basis_points":0
    }}]);
    let mut amount = keys("amount", 0, 77);
    amount["effect"] = json!(7);
    let mut seed = keys("seed", 555, 999);
    seed["effect"] = json!(7);
    for key in seed["curve"]["keyframes"].as_array_mut().unwrap() {
        key["interpolation"] = json!("hold");
    }
    let applied = mo3_commit(
        &client,
        0,
        json!([
            {"op":"add_composite","composite":1,"name":"Fire"},
            inside(json!({"op":"add_track","track":{"id":1,"kind":"Video","clips":[]}})),
            inside(particles),
            inside(json!({"op":"set_effect_param","clip":1,"effect":7,"name":"seed","value":555})),
            inside(amount),
            inside(seed)
        ]),
    )
    .await;
    assert!(
        applied.contains("add_particle_clip in composite 1"),
        "{applied}"
    );
    let status = invoke_capability(&client, "get_color_context", json!({})).await;
    let row = &status.structured_content.unwrap()["clips"][0];
    assert_eq!(row["inside_composite"], 1);
    assert_eq!(row["content"], "particles");
    let info = invoke_capability(&client, "get_clip_info", json!({"clip_id":1})).await;
    let detail = &info.content[0].as_text().unwrap().text;
    assert!(detail.contains("content=particles=sparks"), "{detail}");
    let (shot, lit) = mo3_open_shot(&client, json!({"composite":1,"timecode":20})).await;
    let (_, dark) = mo3_open_shot(&client, json!({"composite":1,"timecode":0})).await;
    assert!(lit.unwrap()[0] > 150, "{lit:?}");
    assert_eq!(dark.unwrap()[0], 0);
    for field in [
        "particles=sparks",
        "7:particles(",
        "amount=77",
        "seed=555",
        "shutter_degrees=180",
    ] {
        assert!(shot.contains(field), "{shot}");
    }
    client.cancel().await.unwrap();
    server.shutdown();
}
