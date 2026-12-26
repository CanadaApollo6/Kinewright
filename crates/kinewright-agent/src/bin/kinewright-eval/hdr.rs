use std::{sync::Arc, time::Instant};

use kinewright_agent::eval::{
    ColorEvalRequest, EvalAssertion, EvalBudgets, EvalDefinition, EvalError, EvalOutcome,
    FixtureContext, HdrAssertion, PreparedFixture, SessionMetrics, evaluate, measure_color_block,
};
use kinewright_core::{Analysis, ColorContext};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory},
};

use super::{
    Options, cc7_timeline_document, color_workflow_budget, eval_suite, filter_definitions,
};

pub(super) const SUITE: &str = "color-workflow-hdr";
pub(super) const BENCHMARK: &str = "kinewright-color-workflow-hdr";

pub(super) fn definition() -> EvalDefinition {
    let assertions = [
        HdrAssertion::HdrImport,
        HdrAssertion::Insertion,
        HdrAssertion::ProgrammeLight,
        HdrAssertion::LaneTags,
        HdrAssertion::SdrRegression,
    ]
    .map(EvalAssertion::Hdr)
    .to_vec();
    EvalDefinition {
        name: "hdr Two-frame HLG delivery",
        rationale: "Check source interpretation, graphics white, rendered light, decoded HLG and legacy SDR.",
        fixture_builder: chart,
        prompts: &[],
        color: ColorEvalRequest::from_assertions(&assertions),
        assertions,
        budgets: EvalBudgets {
            max_cost_usd: None,
            ..color_workflow_budget(0)
        },
        deliverable: None,
        audio: None,
    }
}

// BT.2100 inverse OOTF, HLG OETF and limited BT.2020 NCL at 16 bits.
// Lossless 4:4:4 keeps the green boundary sharp through source decode.
fn chart() -> Result<PreparedFixture, EvalError> {
    const RED: [u16; 3] = [15_778, 26_417, 55_511];
    const GREEN: [u16; 3] = [37_188, 14_777, 9_814];
    const BLACK: [u16; 3] = [4_096, 32_768, 32_768];
    let mut planes = Vec::new();
    for code in RED {
        planes.extend(code.to_le_bytes().repeat(64 * 64));
    }
    for (green, black) in GREEN.into_iter().zip(BLACK) {
        planes.extend(green.to_le_bytes().repeat(64 * 16));
        planes.extend(black.to_le_bytes().repeat(64 * 48));
    }
    let raw = GeneratedMedia::from_bytes("hdr-chart", "yuv", &planes);
    let source = GeneratedMedia::ffmpeg(
        "hdr-chart",
        &[
            "-f",
            "rawvideo",
            "-s",
            "64x64",
            "-pix_fmt",
            "yuv444p16le",
            "-framerate",
            "25",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "arib-std-b67",
            "-colorspace",
            "bt2020nc",
            "-color_range",
            "tv",
            "-i",
            raw.path()
                .to_str()
                .ok_or_else(|| EvalError::Fixture("non-UTF-8 chart path".into()))?,
            "-c:v",
            "ffv1",
            "-threads",
            "1",
            "-level",
            "3",
            "-g",
            "1",
            "-pix_fmt",
            "+yuv444p16le",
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
    let data = TempDirectory::new("hdr-data");
    let media = FfmpegMediaEngine::test_gpu_context()
        .and_then(|gpu| FfmpegMediaEngine::new_with_paced_test_audio(gpu, data.path("media")))
        .map_err(|error| EvalError::Media(error.to_string()))?;
    let media = Arc::new(media.into_legacy_fixture());
    let asset = media
        .probe(source.path())
        .map_err(|error| EvalError::Fixture(error.to_string()))?;
    let mut document = cc7_timeline_document(vec![asset])?;
    document.resolution = (64, 64);
    document.color_context = ColorContext::hdr_rec2020();
    PreparedFixture::new(
        document,
        media,
        FixtureContext::default(),
        None,
        vec![Box::new(source), Box::new(data)],
    )
}

fn observe(definition: &EvalDefinition, fixture: &PreparedFixture) -> EvalOutcome {
    let started = Instant::now();
    let document = Arc::new(fixture.original_document.clone());
    let color = measure_color_block(
        definition,
        fixture.analysis.as_ref(),
        &document,
        None,
        Some(fixture.exporter.as_ref()),
    );
    EvalOutcome {
        final_document: (*document).clone(),
        original_document: fixture.original_document.clone(),
        color,
        audio: None,
        final_words: Vec::new(),
        final_timeline_words: Vec::new(),
        remaining_silences: Vec::new(),
        remaining_scenes: Vec::new(),
        context: fixture.context.clone(),
        session: SessionMetrics {
            wall_time_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..SessionMetrics::default()
        },
        operations: Vec::new(),
        undo_steps_to_original: None,
    }
}

pub(super) fn run(options: &Options) -> Result<bool, EvalError> {
    let (benchmark, definitions) = eval_suite(&options.suite)?;
    let mut passed = true;
    for definition in filter_definitions(definitions, options.only.as_deref())? {
        for _ in 0..options.samples {
            let fixture = std::panic::catch_unwind(definition.fixture_builder)
                .map_err(|_| EvalError::Fixture("could not build the HLG chart".into()))??;
            let outcome = observe(&definition, &fixture);
            let result = evaluate(&definition, &outcome);
            let hdr = outcome.color.as_ref().and_then(|color| color.hdr.as_ref());
            println!(
                "{}",
                serde_json::json!({"benchmark_id": benchmark, "hdr": hdr, "result": result})
            );
            passed &= result.passed;
        }
    }
    Ok(passed)
}

#[cfg(test)]
#[path = "hdr_tests.rs"]
mod tests;
