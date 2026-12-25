mod paste_clips {
    use super::{CallToolRequestParams, ConfirmationBroker, KinewrightMcp, fixture};
    use kinewright_core::{ClipId, CompositeId, Operation, PastedClip, ThreePointMode};
    use serde_json::json;

    /// Only the planner writes this operation. A hand-written one could carry
    /// any clip at all.
    #[test]
    fn a_raw_paste_operation_is_refused_everywhere() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let (revision, document) = service.snapshot().unwrap();
        let call = |name: &'static str, arguments: &serde_json::Value| {
            let arguments = arguments.as_object().unwrap().clone();
            let result = service
                .call_blocking(CallToolRequestParams::new(name).with_arguments(arguments))
                .unwrap();
            assert_eq!(result.is_error, Some(true), "{name}: {result:?}");
            let text = &result.content[0].as_text().unwrap().text;
            assert!(text.contains("plan_paste_clips"), "{name}: {text}");
        };
        let mut clip = document.tracks[0].clips[0].clone();
        clip.id = ClipId(90);
        clip.timeline_start = document.duration;
        let track = document.tracks[0].id;
        let paste = Operation::PasteClips {
            mode: ThreePointMode::Overwrite,
            clips: vec![PastedClip { track, clip }],
        };
        paste.apply(&mut (*document).clone()).unwrap();
        let mut short = json!(paste)["PasteClips"].clone();
        short["op"] = json!("paste_clips");
        for operation in [
            short,
            json!(paste),
            json!(paste.clone().inside(CompositeId(1))),
        ] {
            let plan = json!({"expected_revision": revision, "operations": [operation]});
            call("prepare_edit_plan", &plan);
            call("apply_edit_plan", &plan);
        }
        call(
            "in_composite",
            &json!({"expected_revision": revision, "composite": 1, "operation": paste}),
        );
        assert_eq!(service.snapshot().unwrap(), (revision, document));
    }
}
