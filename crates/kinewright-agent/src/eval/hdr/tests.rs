use super::super::{ColorEvalRequest, EvalAssertion, is_audio_assertion, is_color_assertion};
use super::*;

const QUANTITIES: [&str; 5] = [
    "hdr_import",
    "insertion",
    "programme_light",
    "lane_tags",
    "sdr_regression",
];

#[test]
fn cc8_hdr_assertions_round_trip_as_colour_quantities() {
    for name in QUANTITIES {
        let wire = serde_json::json!({"hdr": name});
        let assertion: EvalAssertion = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&assertion).unwrap(), wire);
        assert!(is_color_assertion(&assertion));
        assert!(!is_audio_assertion(&assertion));
    }
}

#[test]
fn cc8_hdr_unrequested_and_failed_quantities_remain_absent() {
    assert!(ColorEvalRequest::default().hdr.is_none());
    assert!(ColorEvalEvidence::default().hdr.is_none());
    let empty = ColorEvalEvidence {
        hdr: Some(HdrEvalEvidence::default()),
        ..ColorEvalEvidence::default()
    };
    assert_eq!(
        serde_json::to_value(&empty.hdr).unwrap(),
        serde_json::json!({})
    );
    for name in QUANTITIES {
        let quantity: HdrAssertion = serde_json::from_value(serde_json::json!(name)).unwrap();
        for color in [None, Some(&ColorEvalEvidence::default()), Some(&empty)] {
            let scored = quantity.score(color);
            assert!(!scored.result.passed && !scored.measurement.passed);
            assert_eq!(scored.result.assertion, name);
        }
    }
}

#[test]
fn cc8_hdr_light_requires_all_three_finite_values_in_tolerance() {
    let mut evidence = ColorEvalEvidence {
        hdr: Some(HdrEvalEvidence {
            programme_light: Some(RenderedLight {
                max_cll_nits: 400.5,
                max_fall_nits: 202.5,
                max_frame_mean_luminance_nits: 68.3,
            }),
            sdr_regression: Some(SdrRegression { byte_equal: true }),
            ..HdrEvalEvidence::default()
        }),
        ..ColorEvalEvidence::default()
    };
    let quantity = HdrAssertion::ProgrammeLight;
    assert!(quantity.score(Some(&evidence)).result.passed);
    for (cll, fall, mean) in [
        (400.501, 203., 67.8),
        (400., 202.499, 67.8),
        (400., 203., 68.301),
        (400., f64::NAN, 67.8),
    ] {
        evidence.hdr.as_mut().unwrap().programme_light = Some(RenderedLight {
            max_cll_nits: cll,
            max_fall_nits: fall,
            max_frame_mean_luminance_nits: mean,
        });
        assert!(!quantity.score(Some(&evidence)).result.passed);
    }
    let sdr = HdrAssertion::SdrRegression;
    evidence.record(ColorEvidenceQuantity::Hdr(quantity), "partial".into());
    assert!(sdr.score(Some(&evidence)).result.passed);
    evidence.record(ColorEvidenceQuantity::Hdr(sdr), "missing raster".into());
    evidence.record(ColorEvidenceQuantity::Hdr(sdr), "wrong size".into());
    let scored = sdr.score(Some(&evidence));
    assert!(!scored.result.passed);
    assert!(scored.result.detail.contains("missing raster"));
    assert!(scored.result.detail.contains("wrong size"));
    assert!(!scored.result.detail.contains("partial"));
}

#[test]
fn cc8_hdr_unwritable_delivery_preserves_independent_evidence() {
    use kinewright_media::{
        FfmpegMediaEngine,
        test_support::{GeneratedMedia, TempDirectory, single_clip_document},
    };
    let root = TempDirectory::new("hdr-eval-no-scratch");
    let source = GeneratedMedia::ffmpeg(
        "hdr-eval-import",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=white:size=64x64:rate=25",
            "-frames:v",
            "2",
            "-c:v",
            "ffv1",
            "-vf",
            "setparams=range=limited:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc",
            "-pix_fmt",
            "yuv444p16le",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "arib-std-b67",
            "-colorspace",
            "bt2020nc",
            "-color_range",
            "tv",
        ],
        "mkv",
    );
    let engine = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("data"),
    )
    .unwrap()
    .into_legacy_fixture();
    let mut doc = single_clip_document(engine.probe(source.path()).unwrap());
    doc.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let request = HdrEvalRequest::two_frame_chart();
    assert_eq!(request.programme_range.end, doc.duration);
    let blocked = root.path("blocked");
    std::fs::write(&blocked, b"keep").unwrap();
    let mut color = ColorEvalEvidence::default();
    color.hdr = Some(measure(
        &request,
        &engine,
        &Arc::new(doc),
        Some(&engine),
        &blocked,
        &mut color,
    ));
    let chart = color.hdr.as_ref().unwrap();
    assert!(chart.programme_light.is_none() && chart.lane_tags.is_none());
    assert_eq!(color.errors.len(), 2, "{:?}", color.errors);
    for quantity in [HdrAssertion::LaneTags, HdrAssertion::ProgrammeLight] {
        let message = color
            .unmeasurable_reason(ColorEvidenceQuantity::Hdr(quantity))
            .unwrap();
        assert!(message.contains("delivery directory"), "{message}");
        assert!(!quantity.score(Some(&color)).result.passed);
    }
    for quantity in [
        HdrAssertion::HdrImport,
        HdrAssertion::Insertion,
        HdrAssertion::SdrRegression,
    ] {
        assert!(quantity.score(Some(&color)).result.passed, "{quantity:?}");
    }
    assert_eq!(std::fs::read(blocked).unwrap(), b"keep");
}
