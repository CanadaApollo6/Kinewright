use std::{path::Path, process::Command, sync::Arc};

use kinewright_core::{
    ColorDescription, DeliveryEncodeDepth, DeliveryProfile, Document, Export, ExportCancellation,
    ExportReport, ExportSettings, TimeCode,
};
use kinewright_media::{
    legacy_programme_light_matches,
    test_support::{TempDirectory, ffprobe_executable},
};
use serde::Deserialize;

use super::{DeliveryLane, HdrEvalRequest, LaneTags, RenderedLight};

fn settings(document: &Document) -> ExportSettings {
    let mut job = DeliveryProfile::SourceMaster.export_settings(
        document,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    job.delivery_color = ColorDescription::youtube_hlg();
    job
}

pub(super) struct Delivery {
    pub light: Result<RenderedLight, String>,
    pub tags: Result<LaneTags, String>,
}

pub(super) fn measure(
    request: &HdrEvalRequest,
    document: &Arc<Document>,
    exporter: Option<&dyn Export>,
    scratch: &Path,
) -> Result<Delivery, String> {
    if request.lane != DeliveryLane::YoutubeHlg {
        return Err(format!(
            "the HLG chart requires youtube_hlg, got {:?}",
            request.lane
        ));
    }
    if request.programme_range.is_empty()
        || request.programme_range != (TimeCode::ZERO..document.duration)
    {
        return Err(format!(
            "expected full programme 0..{}, got {:?}",
            document.duration.0, request.programme_range
        ));
    }
    let exporter = exporter.ok_or("HDR measurement requires the fixture exporter")?;
    let job = settings(document);
    let dir = TempDirectory::try_new_in(scratch, "hdr-delivery")
        .map_err(|error| format!("Cannot create HDR delivery directory: {error}"))?;
    let path = dir.path("chart.mp4");
    let (progress, _) = crossbeam_channel::unbounded();
    let report = exporter
        .export_document_reporting(Arc::clone(document), &path, job.clone(), progress)
        .map_err(|error| format!("HLG export failed: {error}"))?;
    Ok(Delivery {
        light: bound_light(&report, document, &job),
        tags: probe_tags(&path, document.duration.0.unsigned_abs()),
    })
}

fn bound_light(
    report: &ExportReport,
    document: &Document,
    job: &ExportSettings,
) -> Result<RenderedLight, String> {
    let light = report
        .programme_light
        .as_deref()
        .ok_or("export returned no rendered programme light")?;
    if !legacy_programme_light_matches(light, document, job).map_err(|error| error.to_string())? {
        return Err(
            "incomplete programme light or mismatched project, sources, transform or settings"
                .into(),
        );
    }
    Ok(RenderedLight {
        max_cll_nits: light.max_cll_nits,
        max_fall_nits: light.max_fall_nits,
        max_frame_mean_luminance_nits: light.max_frame_mean_luminance_nits,
    })
}

fn probe_tags(path: &Path, expected: u64) -> Result<LaneTags, String> {
    let output = Command::new(ffprobe_executable())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            concat!(
                "stream=color_primaries,color_transfer,color_space,color_range,pix_fmt,profile:",
                "frame=color_primaries,color_transfer,color_space,color_range,pix_fmt",
            ),
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| format!("could not run ffprobe-testgen: {error}"))?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "HLG decode failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    decode_tags(&output.stdout, expected)
}

fn decode_tags(bytes: &[u8], expected: u64) -> Result<LaneTags, String> {
    #[derive(Deserialize)]
    struct Probe {
        streams: [Stream; 1],
        frames: Vec<Frame>,
    }
    #[derive(Deserialize)]
    struct Stream {
        profile: String,
        #[serde(flatten)]
        tags: Frame,
    }
    #[derive(Deserialize, PartialEq)]
    struct Frame {
        color_primaries: String,
        color_transfer: String,
        color_space: String,
        color_range: String,
        pix_fmt: String,
    }
    let Probe {
        streams: [Stream { profile, tags }],
        frames,
    } = serde_json::from_slice(bytes)
        .map_err(|error| format!("incomplete HLG stream or frame tags: {error}"))?;
    if frames.is_empty() || u64::try_from(frames.len()) != Ok(expected) {
        return Err(format!(
            "decoded {} frames, expected {expected}",
            frames.len()
        ));
    }
    if let Some(index) = frames.iter().position(|frame| *frame != tags) {
        return Err(format!(
            "decoded frame {index} disagrees with the stream tags"
        ));
    }
    Ok(LaneTags {
        primaries: tags.color_primaries,
        transfer: tags.color_transfer,
        matrix: tags.color_space,
        range: tags.color_range,
        pix_fmt: tags.pix_fmt,
        profile,
    })
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
