use super::*;
use crate::usage_text;
use kinewright_agent::eval::{
    AUDIO_WORKFLOW_BENCHMARK_ID, COLOR_WORKFLOW_BENCHMARK_ID, ColorEvidenceQuantity,
};
use kinewright_core::{
    AssetId, ColorSourceProfile, ColorWhitePoint, DeliveryLane, TimeCode,
    cc7_scenarios::CC7_SCENARIOS,
};

#[test]
fn cc8_hdr_registration_keeps_the_published_suites_separate() {
    for name in ["v6", "color-workflow-v6"] {
        let (benchmark, definitions) = eval_suite(name).unwrap();
        assert_eq!(benchmark, COLOR_WORKFLOW_BENCHMARK_ID);
        assert_eq!(definitions.len(), CC7_SCENARIOS.len());
        assert!(
            definitions
                .iter()
                .all(|task| task.color.as_ref().unwrap().hdr.is_none())
        );
    }
    assert_eq!(eval_suite("v7").unwrap().0, AUDIO_WORKFLOW_BENCHMARK_ID);
    let (benchmark, definitions) = eval_suite("color-workflow-hdr").unwrap();
    assert_eq!(benchmark, "kinewright-color-workflow-hdr");
    assert!(usage_text().contains("color-workflow-hdr"));
    let [definition] = definitions.as_slice() else {
        panic!("expected one offline two-frame workflow");
    };
    assert!(definition.color.is_some() && definition.audio.is_none());
    assert_eq!(definition.assertions.len(), 5);
    assert!(definition.prompts.is_empty());
}

#[test]
fn cc8_hdr_workflow_measures_all_five_quantities_and_rejects_changes() {
    let definition = definition();
    let fixture = (definition.fixture_builder)().unwrap();
    let mut outcome = observe(&definition, &fixture);
    let result = evaluate(&definition, &outcome);
    assert!(result.passed, "{:#?}", result.assertions);
    assert_eq!(result.measurements.len(), 5);
    let color = outcome.color.as_ref().unwrap();
    assert!(color.errors.is_empty());
    let chart = color.hdr.clone().unwrap();
    let wire = serde_json::to_value(&chart).unwrap();
    assert_eq!(
        wire["hdr_import"],
        serde_json::json!({
            "profile": "hlg_rec2020", "assumption": "d65", "raw_white": "unknown"
        })
    );
    assert_eq!(
        wire["lane_tags"],
        serde_json::json!({
            "primaries": "bt2020", "transfer": "arib-std-b67", "matrix": "bt2020nc",
            "range": "tv", "pix_fmt": "yuv420p10le", "profile": "High 10"
        })
    );
    for (quantity, mutate) in MUTATIONS {
        let mut changed = chart.clone();
        mutate(&mut changed);
        outcome.color.as_mut().unwrap().hdr = Some(changed);
        let scored = evaluate(&definition, &outcome);
        let failed = scored
            .measurements
            .iter()
            .filter(|row| !row.passed)
            .collect::<Vec<_>>();
        assert!(!scored.passed && failed.len() == 1, "{failed:?}");
        assert_eq!(failed[0].name, *quantity);
    }
}

type Mutation = (
    &'static str,
    fn(&mut kinewright_agent::eval::HdrEvalEvidence),
);

const MUTATIONS: &[Mutation] = &[
    ("hdr_import", |h| {
        h.hdr_import.as_mut().unwrap().profile = ColorSourceProfile::PqRec2020;
    }),
    ("hdr_import", |h| {
        h.hdr_import.as_mut().unwrap().raw_white = ColorWhitePoint::D65;
    }),
    ("insertion", |h| {
        h.insertion.as_mut().unwrap().white_bit_equal_working_1 = false;
    }),
    ("insertion", |h| {
        h.insertion.as_mut().unwrap().hlg_signal = 0.75;
    }),
    ("programme_light", |h| {
        h.programme_light.as_mut().unwrap().max_fall_nits = 67.8;
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().primaries = "bt709".into();
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().transfer = "smpte2084".into();
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().matrix = "bt709".into();
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().range = "pc".into();
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().pix_fmt = "yuv420p".into();
    }),
    ("lane_tags", |h| {
        h.lane_tags.as_mut().unwrap().profile = "High".into();
    }),
    ("sdr_regression", |h| {
        h.sdr_regression.as_mut().unwrap().byte_equal = false;
    }),
    ("hdr_import", |h| h.hdr_import = None),
    ("insertion", |h| h.insertion = None),
    ("programme_light", |h| h.programme_light = None),
    ("lane_tags", |h| h.lane_tags = None),
    ("sdr_regression", |h| h.sdr_regression = None),
];

#[test]
fn cc8_hdr_invalid_inputs_refuse_only_dependent_quantities() {
    let mut definition = definition();
    let fixture = (definition.fixture_builder)().unwrap();
    let request = definition.color.as_mut().unwrap().hdr.as_mut().unwrap();
    request.source_asset = AssetId(95);
    request.insertion_frame = TimeCode(2);
    let outcome = observe(&definition, &fixture);
    let color = outcome.color.as_ref().unwrap();
    let chart = color.hdr.as_ref().unwrap();
    assert!(chart.hdr_import.is_none() && chart.insertion.is_none());
    assert!(chart.programme_light.is_some() && chart.lane_tags.is_some());
    for quantity in [HdrAssertion::HdrImport, HdrAssertion::Insertion] {
        assert!(
            color
                .unmeasurable_reason(ColorEvidenceQuantity::Hdr(quantity))
                .is_some()
        );
    }
    let scored = evaluate(&definition, &outcome);
    assert!(!scored.passed);
    assert_eq!(scored.measurements.iter().filter(|m| !m.passed).count(), 2);

    for (lane, duration) in [
        (DeliveryLane::PreviewSdr, 2),
        (DeliveryLane::SdrFromHdr, 2),
        (DeliveryLane::YoutubeHlg, 1),
    ] {
        let mut invalid = self::definition();
        let request = invalid.color.as_mut().unwrap().hdr.as_mut().unwrap();
        request.lane = lane;
        request.programme_range.end = TimeCode(duration);
        let outcome = observe(&invalid, &fixture);
        let color = outcome.color.as_ref().unwrap();
        let chart = color.hdr.as_ref().unwrap();
        assert!(chart.programme_light.is_none() && chart.lane_tags.is_none());
        assert!(chart.hdr_import.is_some() && chart.sdr_regression.is_some());
        for quantity in [HdrAssertion::ProgrammeLight, HdrAssertion::LaneTags] {
            assert!(
                color
                    .unmeasurable_reason(ColorEvidenceQuantity::Hdr(quantity))
                    .is_some()
            );
        }
        assert!(!evaluate(&invalid, &outcome).passed);
    }
}

#[test]
fn cc8_hdr_white_follows_the_project_even_without_an_exporter() {
    let definition = definition();
    let fixture = (definition.fixture_builder)().unwrap();
    let mut edited = fixture.original_document.clone();
    edited
        .color_context
        .management
        .working_reference
        .reference_white_nits = 160;
    let evidence = kinewright_agent::eval::measure_color_evidence(
        definition.color.as_ref().unwrap(),
        fixture.analysis.as_ref(),
        &Arc::new(edited),
        None,
    );
    let chart = evidence.hdr.as_ref().unwrap();
    let insertion = chart.insertion.as_ref().unwrap();
    assert!(insertion.white_bit_equal_working_1);
    assert!(insertion.hlg_signal > 0.0 && insertion.hlg_signal < 0.74);
    assert!(chart.hdr_import.is_some() && chart.sdr_regression.as_ref().unwrap().byte_equal);
    assert!(chart.programme_light.is_none() && chart.lane_tags.is_none());
    assert_eq!(evidence.errors.len(), 2);
    for q in [HdrAssertion::ProgrammeLight, HdrAssertion::LaneTags] {
        assert!(
            evidence
                .unmeasurable_reason(ColorEvidenceQuantity::Hdr(q))
                .unwrap()
                .contains("exporter")
        );
    }
}
