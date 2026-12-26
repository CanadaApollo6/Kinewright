use super::super::{FfmpegMediaEngine, SessionMedia};
use crate::{
    audio::simulated::SimulatedAudio,
    cc1_fixtures::{fallback_gpu, simple_document},
    decode::probe_path,
    test_support::{TempDirectory, run_ffmpeg},
};
use kinewright_core::{
    Analysis, AssetId, ColorContext, ColorDescription, DeliveryEncodeDepth, DeliveryProfile,
    Document, Export, ExportCancellation, ExportSettings, MediaSourceOrigin, TimeCode,
};
use std::sync::Arc;

fn fixture(dir: &TempDirectory) -> (Arc<FfmpegMediaEngine>, Arc<Document>, ExportSettings) {
    let engine = FfmpegMediaEngine::new_for_harness(
        fallback_gpu().context(),
        dir.path("engine"),
        Some(SimulatedAudio::paced()),
        Arc::default(),
        Arc::default(),
    )
    .unwrap();
    let path = dir.path("input.mp4");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=white:s=64x64:r=24",
            "-frames:v",
            "2",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
            "-color_primaries",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
        &path,
    );
    let mut doc = simple_document(probe_path(&path, AssetId(1)).unwrap(), (64, 64));
    assert_eq!(doc.duration, TimeCode(2));
    doc.color_context = ColorContext::hdr_rec2020();
    let mut job = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    job.delivery_color = ColorDescription::youtube_hlg();
    (Arc::new(engine), Arc::new(doc), job)
}

fn miss(media: &SessionMedia, doc: &Arc<Document>, settings: &ExportSettings) {
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(doc), settings)
            .unwrap(),
        None
    );
}

#[test]
fn both_delivery_lanes_survive_the_next_export() {
    let dir = TempDirectory::new("light-lanes");
    let (engine, doc, hlg) = fixture(&dir);
    let origin = MediaSourceOrigin::new_project();
    let media = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&doc));
    let sdr = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (tx, _rx) = crossbeam_channel::unbounded();
    miss(&media, &doc, &hlg);
    media
        .export(&dir.path("hlg.mp4"), hlg.clone(), tx.clone())
        .unwrap();
    miss(&media, &doc, &sdr);
    let report = media
        .export_document_reporting(Arc::clone(&doc), &dir.path("sdr.mp4"), sdr.clone(), tx)
        .unwrap();
    let original = report.programme_light.unwrap();
    assert!(original.complete);
    let hit = media
        .programme_light_for_document(Arc::clone(&doc), &hlg)
        .unwrap()
        .expect("complete HLG export");
    assert!((hit.max_cll_nits - 203.).abs() < 1.);
    assert_eq!(hit.frames_measured, 2);
    assert!(original.max_cll_nits < 100.);
    assert_eq!(
        media
            .programme_light_for_document(Arc::clone(&doc), &sdr)
            .unwrap()
            .as_ref(),
        Some(original.as_ref())
    );
}
