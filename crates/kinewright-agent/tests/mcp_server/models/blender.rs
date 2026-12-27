use super::{CallToolRequestParams, Project, Value, invoke_capability, json, query_document};

const TOOLS: [&str; 3] = [
    "inspect_blender_scene",
    "render_blender_still",
    "render_blender_clip",
];

/// Nothing here may reach Blender, or this person's choice of it.
#[tokio::test(flavor = "multi_thread")]
async fn blender_is_found_by_search_and_refused_without_a_saved_local_project() {
    for (restricted, code) in [(false, "project_not_saved"), (true, "blender_unavailable")] {
        let project = Project::start(restricted).await;
        if restricted {
            project.save();
        }
        let call = async |name: &'static str, args: Value| {
            let request =
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
            project.client.call_tool(request).await.unwrap()
        };
        let served = project.client.list_tools(None).await.unwrap().tools;
        assert_eq!(served.len(), 7);
        assert!(served.iter().all(|tool| !TOOLS.contains(&&*tool.name)));
        let found = call("search_capabilities", json!({"query": "blender"})).await;
        let found = found.structured_content.unwrap();
        for tool in TOOLS {
            let rows = found["capabilities"].as_array().unwrap();
            assert!(rows.iter().any(|row| row["name"] == tool), "{found}");
            let opened = call("get_capability", json!({"name": tool})).await;
            let opened = opened.structured_content.unwrap();
            assert_eq!(opened["invocation"], "invoke_capability", "{opened}");
            assert_eq!(opened["input_schema"]["additionalProperties"], false);

            let direct = call(tool, json!({"scene": 1})).await;
            assert_eq!(direct.is_error, Some(true), "{direct:?}");
            let refused = invoke_capability(&project.client, tool, json!({"scene": 1})).await;
            assert_eq!(refused.is_error, Some(true));
            assert_eq!(refused.structured_content.unwrap()["code"], code, "{tool}");
        }
        let script = json!({"script": "import bpy", "expected_revision": 0});
        let refused = invoke_capability(&project.client, TOOLS[0], script).await;
        assert_eq!(refused.structured_content.unwrap()["code"], code);
        assert!(project.server.confirmations().pending_requests().is_empty());
        assert!(query_document(&project.core).blender_scenes.is_empty());
        project.finish().await;
    }
}
