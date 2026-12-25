mod paste_clips {
    use super::{CallToolRequestParams, ConfirmationBroker, KinewrightMcp, fixture};
    use kinewright_core::{
        AutomationCurve, ClipId, CompositeId, Document, Keyframe, KeyframeInterpolation,
        Operation, PastedClip, ThreePointMode, TimeCode, apply_batch,
    };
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
            remove: Vec::new(),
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

    /// Clips 1 and 2 fill 0..120, with master keys at 0 and 100.
    fn keyed() -> Document {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let mut document = Document::clone(&service.snapshot().unwrap().1);
        let mut second = document.tracks[0].clips[0].clone();
        second.id = ClipId(2);
        second.timeline_start = TimeCode(60);
        document.tracks[0].clips.push(second);
        document.duration = TimeCode(120);
        let key = |at, value| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        };
        document.audio_mix.master.gain_curve = Some(AutomationCurve {
            keyframes: vec![key(0, 0), key(100, -60)],
            motion: None,
        });
        document.validate().unwrap();
        document
    }

    /// What `plan_paste_clips` prepares.
    fn planned(document: &Document, request: serde_json::Value) -> Vec<Operation> {
        let request = serde_json::from_value(request).unwrap();
        super::super::paste_clips::plan(document, &request)
            .unwrap()
            .operations
    }

    #[test]
    fn a_cut_keeps_the_automation_past_where_the_clips_were() {
        let document = keyed();
        for (clips, at, mode) in [
            (json!([2]), 120, "overwrite"),
            (json!([2]), 120, "insert"),
            (json!([1, 2]), 120, "overwrite"),
            (json!([2]), 60, "overwrite"),
        ] {
            let operations = planned(
                &document,
                json!({"expected_revision": 0, "clips": clips, "at": at, "mode": mode, "cut": true}),
            );
            let mut after = document.clone();
            apply_batch(&mut after, &operations).unwrap();
            assert_eq!(after.audio_mix, document.audio_mix, "{clips} at {at}");
            for clip in clips.as_array().unwrap() {
                assert!(after.clip(ClipId(clip.as_u64().unwrap())).is_none());
            }
        }
    }

    /// Taking clips to another timeline really shortens the one they leave.
    #[test]
    fn a_cut_to_another_timeline_deletes_the_originals_there() {
        let mut document = keyed();
        let shot = Operation::AddComposite {
            composite: CompositeId(1),
            name: "Shot".to_owned(),
        };
        shot.apply(&mut document).unwrap();
        let operations = planned(
            &document,
            json!({"expected_revision": 0, "clips": [2], "at": 0, "to_composite": 1, "cut": true}),
        );
        assert_eq!(operations[0], Operation::DeleteClip { clip: ClipId(2) });
        apply_batch(&mut document, &operations).unwrap();
        assert_eq!(document.duration, TimeCode(60));
        let curve = document.audio_mix.master.gain_curve.unwrap();
        assert_eq!(curve.keyframes.last().unwrap().at, TimeCode(59));
    }

    #[test]
    fn a_paste_that_removes_clips_is_confirmed_like_deleting_them() {
        let document = keyed();
        let moving = |clips: &[u64]| {
            let operations = planned(
                &document,
                json!({"expected_revision": 0, "clips": clips, "at": 120, "cut": true}),
            );
            let [paste] = operations.try_into().unwrap();
            assert!(matches!(paste, Operation::PasteClips { .. }));
            paste
        };
        let say = KinewrightMcp::confirmation_description;
        let one = moving(&[2]);
        assert_eq!(
            say(&document, &one).unwrap(),
            "The agent wants to delete clip 2. This edit can be undone."
        );
        let both = moving(&[1, 2]);
        assert_eq!(
            say(&document, &both).unwrap(),
            "The agent wants to delete clips 1, 2. This edit can be undone."
        );
        assert_eq!(
            super::plan_confirmation_description(&document, std::slice::from_ref(&both)).unwrap(),
            "Plan removes 2 clips and 0 tracks - approve?"
        );
        for paste in [&one, &both, &both.clone().inside(CompositeId(1))] {
            assert!(crate::runtime::is_destructive_operation(paste));
        }

        let copied = planned(
            &document,
            json!({"expected_revision": 0, "clips": [2], "at": 120}),
        );
        assert!(!crate::runtime::is_destructive_operation(&copied[0]));
        assert_eq!(say(&document, &copied[0]), None);
        assert_eq!(super::plan_confirmation_description(&document, &copied), None);
    }
}
