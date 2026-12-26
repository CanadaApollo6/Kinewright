use kinewright_core::*;
use std::mem::size_of;

fn project() -> Document {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let mut doc: Document = serde_json::from_value(cases["AddClip"]["document"].clone()).unwrap();
    doc.tracks[0].kind = TrackKind::Audio;
    doc.media_pool[0].kind = MediaKind::Audio;
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 3203,
        source: 100..200,
        decoded_frames: 1_500_000,
    }
    .apply(&mut doc)
    .unwrap();
    doc
}

fn sample(doc: &Document) -> &SampleAudio {
    doc.tracks[0].clips[0].sample_audio().unwrap()
}

#[test]
fn ordinary_sample_layout_and_settings_json_are_stable() {
    assert_eq!(size_of::<SampleAudio>(), 40);
    let plain = r#"{"at":3203,"source":{"start":100,"end":200},"decoded_frames":1500000}"#;
    assert_eq!(serde_json::to_string(sample(&project())).unwrap(), plain);
    for settings in [
        "",
        r#","settings":{}"#,
        r#","settings":{"envelope":{"offset":0,"length":100,"fade_in":1,"fade_out":2,"gain":[]}}"#,
    ] {
        let bytes = format!("{}{settings}}}", &plain[..plain.len() - 1]);
        let audio: SampleAudio = serde_json::from_str(&bytes).unwrap();
        assert_eq!(serde_json::to_string(&audio).unwrap(), bytes);
    }
}

#[test]
fn repair_operation_retains_the_source_rectangle_in_project_json() {
    let mut doc = project();
    let before = serde_json::to_vec(&doc).unwrap();
    let repair = serde_json::json!({
        "frames": {"start": 98, "end": 101},
        "band_hz": {"start": 2930, "end": 3070},
        "attenuation_tenth_db": 300,
        "enabled": true
    });
    let apply = |doc: &mut Document, value: serde_json::Value| {
        let op: Operation = serde_json::from_value(serde_json::json!({
            "EditSampleAudio": {"clip": 1, "edit": {"spectral_repair": {"repair": value}}}
        })).unwrap();
        op.apply(doc).unwrap();
    };
    apply(&mut doc, repair.clone());
    let reopened: Document = serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(reopened, doc);
    assert_eq!(serde_json::to_value(sample(&doc)).unwrap()["settings"]["repair"], repair);
    apply(&mut doc, serde_json::Value::Null);
    assert!(sample(&doc).settings.is_none());
    assert_eq!(serde_json::to_vec(&doc).unwrap(), before);
}
