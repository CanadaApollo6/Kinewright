mod project_decision_reads {
    use super::{
        Arc, CallToolRequestParams, ConfirmationBroker, Core, INVESTIGATOR_CAPABILITY_DENYLIST,
        InvestigatorSessionContext, KinewrightMcp, McpServer, NoopExporter, RwLock,
        in2_investigator_parts, in2_investigator_service, project_decisions, s4_authority,
    };
    use crate::{ProjectDecisionReader, orchestration::tasks::TaskEndpoint};
    use kinewright_core::{IncidentId, IncidentLog, TimelineRevision};
    use rmcp::model::CallToolResult;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const NAME: &str = "get_project_decisions";
    const SECRET: &str = "/home/someone/films/turnover.kinewright";

    /// A chat's own branch, as every `start_isolated*` constructor builds it.
    fn chat() -> (Core, KinewrightMcp) {
        let (core, playback, analysis) = super::fixture();
        let handler = KinewrightMcp::configured(
            core.clone(),
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            false,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        );
        (core, handler)
    }

    fn counted(calls: &Arc<AtomicUsize>) -> Arc<ProjectDecisionReader> {
        let calls = Arc::clone(calls);
        Arc::new(move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(("h1".into(), json!([{"text": SECRET}])))
        })
    }

    fn request(tool: &str, args: Value) -> CallToolRequestParams {
        let Value::Object(args) = args else {
            panic!("arguments are an object")
        };
        CallToolRequestParams::new(tool.to_owned()).with_arguments(args)
    }

    fn invoke(handler: &KinewrightMcp, args: &Value) -> CallToolResult {
        handler
            .call_exposed_blocking(request(
                "invoke_capability",
                json!({"name": NAME, "arguments": args}),
            ))
            .unwrap()
    }

    fn text(result: &CallToolResult) -> String {
        result.content[0].as_text().unwrap().text.clone()
    }

    fn found(handler: &KinewrightMcp) -> bool {
        let found = handler
            .call_blocking(request(
                "search_capabilities",
                json!({"query": "project decisions"}),
            ))
            .unwrap();
        found.structured_content.unwrap()["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == NAME)
    }

    fn opened(handler: &KinewrightMcp) -> bool {
        handler
            .call_blocking(request("get_capability", json!({"name": NAME})))
            .unwrap()
            .is_error
            != Some(true)
    }

    #[test]
    fn only_a_local_chat_with_a_reader_can_find_open_or_run_it() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (_core, handler) = chat();
        assert!(!found(&handler) && !opened(&handler), "no reader installed");
        assert_eq!(invoke(&handler, &json!({})).is_error, Some(true));

        handler.project_decisions.set(Some(counted(&calls)));
        assert!(found(&handler) && opened(&handler));
        assert_eq!(invoke(&handler, &json!({})).is_error, Some(false));
        // Not a served tool, even here.
        let direct = handler.call_exposed_blocking(request(NAME, json!({})));
        assert_eq!(direct.unwrap().is_error, Some(true));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        for kind in ["live", "host", "task", "investigator"] {
            let (core, mut handler) = chat();
            match kind {
                "live" => handler.publish_to_playback = true,
                "host" => handler.host_scoped = true,
                "task" => {
                    handler = handler.with_task_endpoint(TaskEndpoint::for_fixture(
                        super::blender_tools::motion(),
                        s4_authority(),
                        &core,
                    ));
                }
                _ => {
                    handler.investigator = Some(InvestigatorSessionContext {
                        incident: IncidentId(1),
                        base_revision: TimelineRevision(0),
                    });
                }
            }
            handler.project_decisions.set(Some(counted(&calls)));
            assert!(!found(&handler), "{kind} finds it");
            assert!(!opened(&handler), "{kind} opens it");
            for args in [
                json!({}),
                json!({"offset": 0}),
                json!({"id": 1, "path": "x"}),
            ] {
                let refused = invoke(&handler, &args);
                assert_eq!(refused.is_error, Some(true), "{kind} {args}");
                assert_eq!(refused.structured_content, None, "{kind} {args}");
                // Past every outer gate, to the tool's own check, which comes
                // before the arguments are read.
                let raw = handler
                    .call_capability(NAME, args.as_object().unwrap().clone())
                    .unwrap();
                assert_eq!(raw.is_error, Some(true), "{kind} {args}");
                assert!(!text(&raw).contains(SECRET));
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no refused call reads");
    }

    #[test]
    fn an_investigator_is_refused_by_its_denylist_too() {
        assert!(INVESTIGATOR_CAPABILITY_DENYLIST.contains(&NAME));
        let calls = Arc::new(AtomicUsize::new(0));
        let (service, _incidents, _id) = in2_investigator_service();
        service.project_decisions.set(Some(counted(&calls)));
        let refused = invoke(&service, &json!({}));
        assert!(text(&refused).contains("investigator session"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_endpoint_that_is_not_a_local_chat_refuses_a_reader() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (core, playback, analysis) = super::fixture();
        let live = McpServer::start(core, playback, analysis).unwrap();
        let (core, playback, analysis) = super::fixture();
        let host = McpServer::start_host_isolated(
            core,
            playback,
            analysis,
            "studio",
            crate::writer_host::SessionRoots {
                read: vec![],
                write: vec![],
            },
        )
        .unwrap();
        let (branch, playback, analysis, incidents, incident) = in2_investigator_parts();
        let investigator = McpServer::start_investigator_session(
            branch,
            playback,
            analysis,
            Arc::new(NoopExporter),
            Arc::new(RwLock::new(None)),
            incidents,
            &INVESTIGATOR_CAPABILITY_DENYLIST,
            super::INVESTIGATOR_WORKER_THREADS,
            InvestigatorSessionContext {
                incident,
                base_revision: TimelineRevision(0),
            },
        )
        .unwrap();
        for server in [live, host, investigator] {
            let reader = counted(&calls);
            assert!(
                server
                    .set_project_decisions(Some(Arc::clone(&reader)))
                    .is_err()
            );
            assert_eq!(Arc::strong_count(&reader), 1, "nothing is kept");
            assert_eq!(server.set_project_decisions(None), Ok(()));
        }
    }

    #[test]
    fn a_reader_cleared_or_replaced_during_a_read_gives_nothing() {
        for replace in [false, true] {
            let (_core, handler) = chat();
            let slot = handler.project_decisions.clone();
            let calls = Arc::new(AtomicUsize::new(0));
            let next = replace.then(|| counted(&calls));
            handler.project_decisions.set(Some(Arc::new(move |_, _| {
                // Another project opened while this one was being read.
                slot.set(next.clone());
                Some(("h1".into(), json!([{"text": SECRET}])))
            })));
            let refused = invoke(&handler, &json!({}));
            assert_eq!(refused.is_error, Some(true), "replace={replace}");
            assert_eq!(refused.structured_content, None);
            assert!(!text(&refused).contains(SECRET));
        }
    }

    #[test]
    fn malformed_or_oversized_answers_are_refused_without_their_contents() {
        let page = |events: Value, next: Value| json!({"events": events, "next_offset": next});
        let fill = |bytes: usize| json!(["x".repeat(bytes - 4)]);
        assert_eq!(fill(7_168).to_string().len(), 7_168);
        let head = "h".to_owned();
        let bad = [
            (json!({}), String::new(), json!([])),
            (json!({}), "tête".into(), json!([])),
            (json!({}), "h\n".into(), json!([])),
            (json!({}), head.clone(), json!({"events": [SECRET]})),
            (json!({}), head.clone(), json!(SECRET)),
            (json!({}), head.clone(), fill(7_169)),
            // Data at its own limit, and a head that takes the reply past 8,192.
            (json!({}), "h".repeat(1_024), fill(7_168)),
            (json!({"offset": 0}), head.clone(), json!([SECRET])),
            (
                json!({"offset": 0}),
                head.clone(),
                json!({"events": [SECRET]}),
            ),
            (
                json!({"offset": 0}),
                head.clone(),
                page(json!(SECRET), Value::Null),
            ),
            (
                json!({"offset": 0}),
                head.clone(),
                page(json!([]), json!(0)),
            ),
            (
                json!({"offset": 0}),
                head.clone(),
                page(json!([]), json!(257)),
            ),
            (
                json!({"offset": 0}),
                head.clone(),
                page(json!([]), json!("8")),
            ),
            (
                json!({"offset": 8, "head": "h"}),
                head.clone(),
                page(json!([]), json!(8)),
            ),
        ];
        let (_core, handler) = chat();
        for (args, head, data) in bad {
            let shown = format!("{args} {:.60}", data.to_string());
            handler.project_decisions.set(Some(Arc::new(move |_, _| {
                Some((head.clone(), data.clone()))
            })));
            let refused = invoke(&handler, &args);
            assert_eq!(refused.is_error, Some(true), "{shown}");
            assert_eq!(refused.structured_content, None, "{shown}");
            assert_eq!(text(&refused), "The project decisions could not be read.");
        }

        // The largest answer the app may give still fits.
        let data = fill(7_168);
        handler.project_decisions.set(Some(Arc::new(move |_, _| {
            Some(("h".repeat(64), data.clone()))
        })));
        let read = invoke(&handler, &json!({}));
        assert_eq!(read.is_error, Some(false));
        assert!(read.structured_content.unwrap().to_string().len() <= 8_192);
    }

    #[test]
    fn it_is_a_read_only_inspector_with_strict_arguments() {
        assert_eq!(project_decisions::NAME, NAME);
        let tool = KinewrightMcp::capability_tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name == NAME)
            .unwrap();
        let hints = tool.annotations.as_ref().unwrap();
        assert_eq!(hints.read_only_hint, Some(true));
        assert_eq!(hints.destructive_hint, Some(false));
        assert_eq!(hints.idempotent_hint, Some(true));
        assert_eq!(hints.open_world_hint, Some(false));
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let properties = tool.input_schema["properties"].as_object().unwrap();
        assert_eq!(
            properties.keys().map(String::as_str).collect::<Vec<_>>(),
            ["head", "id", "offset"]
        );
        assert_eq!(properties["id"]["minimum"], 1);
        assert_eq!(properties["offset"]["maximum"], 256);
        // Search and get_capability publish the first sentence only.
        let first = crate::runtime::first_sentence(tool.description.as_deref().unwrap());
        assert!(first.contains("quoted data"), "{first}");
        let metrics = crate::ToolSurfaceMetrics::measure(std::slice::from_ref(&tool));
        println!("{NAME}={metrics:?}");
    }
}
