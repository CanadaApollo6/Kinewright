use super::*;
use kinewright_core::{ColorContext, ProgrammeLight};

#[test]
fn cc8_hdr_light_rejects_absent_partial_and_stale_exports() {
    let doc = Document {
        color_context: ColorContext::hdr_rec2020(),
        duration: TimeCode(2),
        resolution: (64, 64),
        ..Document::default()
    };
    let job = settings(&doc);
    let mut report = ExportReport::default();
    assert!(bound_light(&report, &doc, &job).is_err());
    let light = ProgrammeLight::for_export(&doc, &job, TimeCode::ZERO..doc.duration, None).unwrap();
    report.programme_light = Some(Box::new(light));
    for _ in 0..2 {
        assert!(bound_light(&report, &doc, &job).is_err());
        report
            .programme_light
            .as_mut()
            .unwrap()
            .record_frame(4096, 1., 1., 1.)
            .unwrap();
    }
    assert!(bound_light(&report, &doc, &job).is_ok());
    let mut changed = job.clone();
    changed.video_bitrate += 1;
    assert!(bound_light(&report, &doc, &changed).is_err());
    let mut edited = doc.clone();
    edited
        .color_context
        .management
        .working_reference
        .reference_white_nits = 160;
    assert!(bound_light(&report, &edited, &job).is_err());
    report
        .programme_light
        .as_mut()
        .unwrap()
        .transform_id
        .clear();
    assert!(bound_light(&report, &doc, &job).is_err());
}

#[test]
fn cc8_hdr_tags_need_every_decoded_frame_and_its_stream() {
    let frame = serde_json::json!({
        "color_primaries": "bt2020", "color_transfer": "arib-std-b67",
        "color_space": "bt2020nc", "color_range": "tv", "pix_fmt": "yuv420p10le"
    });
    let mut stream = frame.clone();
    stream["profile"] = serde_json::json!("High 10");
    let mut probe = serde_json::json!({"streams":[stream], "frames":[frame,frame]});
    let read = |value: &serde_json::Value| decode_tags(&serde_json::to_vec(value).unwrap(), 2);
    assert!(read(&probe).is_ok());
    probe["frames"][1]["color_space"] = serde_json::json!("bt709");
    assert!(read(&probe).is_err());
    probe["frames"].as_array_mut().unwrap().pop();
    assert!(read(&probe).is_err());
    probe["frames"] = serde_json::json!([frame, frame]);
    probe["streams"][0]
        .as_object_mut()
        .unwrap()
        .remove("profile");
    assert!(read(&probe).is_err());
}
