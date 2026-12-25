mod speed_ramps {
    use super::{CallToolRequestParams, ConfirmationBroker, KinewrightMcp, fixture};
    use crate::server::describe_speed;
    use kinewright_core::{
        ClipId, CompositeId, Document, FrameSampling, LinkId, MediaKind, Operation, Track, TrackId,
        TrackKind, TimeCode, apply_batch, clip_time_map,
    };
    use serde_json::json;

    /// A two second picture with its sound, which are linked.
    fn filmed() -> Document {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let mut document = Document::clone(&service.snapshot().unwrap().1);
        document.media_pool[0].kind = MediaKind::AudioVideo;
        document.tracks[0].clips[0].link = Some(LinkId(1));
        let mut sound = document.tracks[0].clips[0].clone();
        sound.id = ClipId(2);
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![sound],
        });
        document.validate().unwrap();
        document
    }

    fn request(change: serde_json::Value) -> super::super::speed_ramps::Request {
        let mut request = json!({
            "expected_revision": 0, "clip_id": 1, "moment": 30, "slow_percent": 25,
            "slow_frames": 40, "ramp_in_frames": 8, "ramp_out_frames": 8
        });
        for (name, value) in change.as_object().unwrap() {
            request[name] = value.clone();
        }
        serde_json::from_value(request).unwrap()
    }

    fn shown(document: &Document, id: u64) -> Vec<i64> {
        let clip = document.clip(ClipId(id)).unwrap();
        let map = clip_time_map(document.fps, clip).unwrap();
        (0..document.clip_duration(clip).unwrap().0)
            .map(|local| {
                let moment = map.moment(&clip.source_range, TimeCode(local), document.fps);
                moment.unwrap().frame.0
            })
            .collect()
    }

    #[test]
    fn a_planned_ramp_slows_down_around_the_moment_with_its_sound_in_step() {
        let document = filmed();
        let planned = super::super::speed_ramps::plan(&document, &request(json!({}))).unwrap();
        let mut after = document.clone();
        apply_batch(&mut after, &planned.operations).unwrap();

        let pictures = shown(&after, 1);
        assert_eq!(shown(&after, 2), pictures);
        assert_eq!((pictures[0], *pictures.last().unwrap()), (0, 59));
        let at = |frame: TimeCode| pictures[usize::try_from(frame.0).unwrap()];
        assert_eq!(at(planned.moment), 30);
        assert_eq!(planned.slow.end.0 - planned.slow.start.0, 40);
        // Ten source frames, four times each.
        assert_eq!(at(planned.slow.end) - at(planned.slow.start), 10);
        assert_eq!(planned.ramp.start.0, planned.slow.start.0 - 8);
        assert_eq!(planned.ramp.end.0, planned.slow.end.0 + 8);
        assert_eq!(
            planned.duration,
            (TimeCode(60), TimeCode(i64::try_from(pictures.len()).unwrap()))
        );
        let text = describe_speed(&after, after.clip(ClipId(1)).unwrap());
        assert!(text.starts_with(" speed=[0:100%,"), "{text}");
        assert!(text.contains(":25%,"), "{text}");
        assert!(text.ends_with(" (audio muted)"), "{text}");

        let blended = request(json!({"blend": true}));
        let planned = super::super::speed_ramps::plan(&document, &blended).unwrap();
        let mut after = document;
        apply_batch(&mut after, &planned.operations).unwrap();
        let remap = after.clip(ClipId(1)).unwrap().time_remap.as_ref().unwrap();
        assert_eq!(remap.sampling, FrameSampling::Blend);
    }

    #[test]
    fn a_ramp_that_does_not_fit_says_why() {
        let document = filmed();
        for (change, wanted) in [
            (json!({"clip_id": 9}), "does not exist"),
            (json!({"moment": 60}), "not playing at that moment"),
            (json!({"moment": -1}), "not playing at that moment"),
            (json!({"moment": 5}), "more frames of clip 1 before the moment"),
            (json!({"moment": 55}), "more frames of clip 1 after the moment"),
            (json!({"slow_percent": 4}), "from 5 to 1000"),
            (json!({"slow_percent": 1_001}), "from 5 to 1000"),
            (json!({"slow_percent": 100}), "already plays at 100%"),
            (json!({"slow_frames": 0}), "at least 1"),
        ] {
            let refused = super::super::speed_ramps::plan(&document, &request(change.clone()));
            let text = refused.err().unwrap_or_else(|| panic!("{change} was planned"));
            assert!(text.contains(wanted), "{change}: {text}");
        }
        let mut ramped = document;
        let planned = super::super::speed_ramps::plan(&ramped, &request(json!({}))).unwrap();
        apply_batch(&mut ramped, &planned.operations).unwrap();
        let on_the_ramp = request(json!({"moment": planned.ramp.start.0 + 3}));
        let refused = super::super::speed_ramps::plan(&ramped, &on_the_ramp);
        assert!(refused.err().unwrap().contains("already changes speed"));
    }

    /// The planner itself: nothing changes until the plan is committed, a stale
    /// revision is refused, and a clip inside a shot is found there.
    #[test]
    fn a_ramp_is_planned_at_one_revision_and_inside_a_shot() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let call = |name: &'static str, arguments: serde_json::Value| {
            let arguments = arguments.as_object().unwrap().clone();
            service
                .call_blocking(CallToolRequestParams::new(name).with_arguments(arguments))
                .unwrap()
        };
        let made = call(
            "apply_edit_plan",
            json!({"expected_revision": 0, "operations": [
                {"op": "make_composite", "composite": 1, "name": "Shot", "clips": [1]}
            ]}),
        );
        assert_eq!(made.is_error, Some(false), "{made:?}");
        let (revision, before) = service.snapshot().unwrap();
        let ramp = |revision| {
            json!({
                "expected_revision": revision, "clip_id": 1, "moment": 30, "slow_percent": 50,
                "slow_frames": 20
            })
        };
        let stale = call("plan_speed_ramp", ramp(json!(0)));
        assert_eq!(stale.is_error, Some(true), "{stale:?}");

        let planned = call("plan_speed_ramp", ramp(json!(revision)));
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        assert_eq!(service.snapshot().unwrap(), (revision, before.clone()));
        let body = planned.structured_content.unwrap();
        assert_eq!(body["composite"], 1);
        assert_eq!(body["applied"], false);
        let operations: Vec<Operation> =
            serde_json::from_value(body["operations"].clone()).unwrap();
        let mut after = Document::clone(&before);
        apply_batch(&mut after, &operations).unwrap();

        let plan = body["prepared_edit_plan"]["plan_id"].clone();
        let committed = call(
            "commit_edit_plan",
            json!({"plan_id": plan, "expected_revision": revision}),
        );
        assert_eq!(committed.is_error, Some(false), "{committed:?}");
        let (_, committed) = service.snapshot().unwrap();
        assert_eq!(*committed, after, "the listed operations are the plan");
        let shot = committed.composite(CompositeId(1)).unwrap();
        assert!(shot.tracks[0].clips[0].time_remap.is_some());
        assert_eq!(committed.tracks[0].clips, before.tracks[0].clips);
    }
}
