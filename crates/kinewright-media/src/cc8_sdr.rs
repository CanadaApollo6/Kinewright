//! CC8 G2. The driver compares every byte, including muxed audio and video.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use kinewright_core::{
    BlendMode, ClipContent, ClipId, DeliveryEncodeDepth, Document, FreezeFrame, LutAssetId,
    RgbaImage, STREAMING_PLATFORM_TARGET, ScopeRequest, TimeCode, TrackId, measure_scope,
};
use serde_json::json;

use crate::{
    BuiltinLook, GpuContext, LutLibrary,
    cc6_fixtures::{cc6_delivery_document, cc6_delivery_settings},
    decode_audio_range,
    export::{LegacyRenderContext, export_document_with_luts},
    mo1_fixtures::{hold_step_curve, mo1_bar_still, mo1_still_document},
    mo2_fixtures::{effect, opacity},
    mo2_identity_corpus,
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    test_support::run_ffmpeg,
};

fn source(dir: &Path) -> PathBuf {
    let video = dir.join("source.mkv");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-vf",
            "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
            "-fflags",
            "+bitexact",
            "-threads",
            "1",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv444p",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
            "-c:a",
            "pcm_s16le",
        ],
        &video,
    );
    video
}

fn programme(dir: &Path, video: &Path) -> Document {
    let mut doc = cc6_delivery_document(video, (64, 36), 25);
    doc.lut_assets
        .push(BuiltinLook::Warm.to_lut_asset(LutAssetId(1)));
    let mut look = effect(3, "creative_look", &[("lut_asset_id", 1)]);
    look.enabled_curve = Some(hold_step_curve(&[(0, 1), (5, 0), (12, 1)]));
    doc.tracks[0].clips[0].effects.push(look);

    let bars = mo1_bar_still("cc8-bars", 64, 36);
    let (mut still, mut asset) =
        mo1_still_document(&bars, 12, doc.resolution, vec![opacity(4, 60)]);
    asset.name = "bars.png".into();
    asset.path = dir.join(&asset.name);
    fs::copy(bars.path(), &asset.path).unwrap();
    doc.media_pool.push(asset);
    let mut overlay = still.tracks.remove(0);
    overlay.id = TrackId(2);
    let top = &mut overlay.clips[0];
    top.id = ClipId(2);
    top.blend_mode = BlendMode::Screen;
    top.enabled_curve = Some(Box::new(hold_step_curve(&[(0, 1), (8, 0)])));

    let mut freeze = top.clone();
    freeze.id = ClipId(3);
    freeze.asset = doc.media_pool[0].id;
    freeze.content = ClipContent::Freeze(FreezeFrame {
        source_frame: TimeCode(3),
    });
    freeze.timeline_start = TimeCode(12);
    freeze.source_range = TimeCode::ZERO..TimeCode(doc.duration.0 - freeze.timeline_start.0);
    freeze.blend_mode = BlendMode::Multiply;
    freeze.effects = vec![opacity(5, 65)];
    freeze.enabled_curve = None;
    overlay.clips.push(freeze);
    doc.tracks.push(overlay);
    doc.validate().unwrap();
    doc
}

fn frame(renderer: &mut FrameRenderer, doc: &Document, at: i64, dir: &Path) {
    let (t, size, full, seek) = (
        TimeCode(at),
        doc.resolution,
        RenderScale::FullResolution,
        DecodeStrategy::Seek,
    );
    let working = renderer.render_working(doc, t, size, full, seek).unwrap();
    let monitor = renderer.render(doc, t, size, full, seek).unwrap();
    let delivery = renderer.render_delivery(doc, t, size, full, seek).unwrap();
    assert_eq!((working.width, working.height), size);
    assert_eq!((monitor.width, monitor.height), size);
    assert_eq!((delivery.width, delivery.height), size);
    let mut linear = Vec::with_capacity(working.pixels.len() * 2);
    for &sample in &working.pixels {
        let stored = half::f16::from_f32(sample);
        assert!(stored.is_finite() && stored.to_f32().to_bits() == sample.to_bits());
        linear.extend(stored.to_le_bytes());
    }
    let image = RgbaImage {
        width: monitor.width,
        height: monitor.height,
        pixels: monitor.rgba.to_vec(),
    };
    let scopes = measure_scope(&image, at, &ScopeRequest::default()).unwrap();
    fs::create_dir(dir).unwrap();
    fs::write(dir.join("working.f16le"), linear).unwrap();
    fs::write(dir.join("monitor.rgba8"), image.pixels).unwrap();
    fs::write(dir.join("delivery.rgba64le"), delivery.rgba64le).unwrap();
    fs::write(
        dir.join("scopes.json"),
        serde_json::to_vec(&scopes).unwrap(),
    )
    .unwrap();
}

fn exports(dir: &Path, doc: &Document, gpu: &GpuContext, library: &Arc<LutLibrary>) {
    let (progress, _rx) = crossbeam_channel::unbounded();
    for (bits, depth) in [
        (8, DeliveryEncodeDepth::Eight),
        (10, DeliveryEncodeDepth::Ten),
    ] {
        let mut settings = cc6_delivery_settings(doc, depth);
        let mut original_peak = 0.0;
        for (mode, target) in [("off", None), ("on", Some(STREAMING_PLATFORM_TARGET))] {
            settings.loudness_normalization = target;
            let path = dir.join(format!("h264-{bits}-{mode}.mp4"));
            let report = export_document_with_luts(
                doc,
                &path,
                &settings,
                &progress,
                gpu.clone(),
                LegacyRenderContext::fixture(library.clone()),
            )
            .unwrap();
            let audio = decode_audio_range(
                &path,
                doc.fps,
                TimeCode::ZERO,
                doc.duration,
                48_000,
                2,
                &settings.cancellation,
            )
            .unwrap();
            let peak = audio.into_iter().map(f32::abs).fold(0.0, f32::max);
            assert!(peak > 0.01);
            if target.is_some() {
                let measured = report.audio.as_ref().unwrap();
                assert!(measured.on_target && measured.skipped_reason.is_none());
                assert!(measured.applied_gain_hundredths > 0 && peak > original_peak);
            } else {
                assert!(report.audio.is_none());
                original_peak = peak;
            }
            fs::write(
                path.with_extension("json"),
                serde_json::to_vec(&report).unwrap(),
            )
            .unwrap();
        }
    }
}

#[test]
#[ignore = "run via scripts/cc8_sdr.py"]
fn render_sdr() {
    let dir = PathBuf::from(std::env::var_os("KINEWRIGHT_CC8_OUTPUT").unwrap());
    fs::create_dir(&dir).unwrap();
    crate::initialize_ffmpeg().unwrap();
    let software = match std::env::var("KINEWRIGHT_CC8_ADAPTER").unwrap().as_str() {
        "lavapipe" => true,
        "hardware" => false,
        other => panic!("unknown CC8 adapter {other}"),
    };
    let gpu = GpuContext::headless(software).unwrap();
    let info = gpu.selected_adapter();
    assert_eq!(info.backend, wgpu::Backend::Vulkan);
    assert_eq!(info.device_type == wgpu::DeviceType::Cpu, software);
    assert_eq!(std::thread::available_parallelism().unwrap().get(), 1);
    if software {
        assert!(info.name.contains("llvmpipe"), "{info:?}");
    }
    let adapter = json!({
        "backend": info.backend.to_string(), "adapter": info.name, "software": software,
        "vendor": info.vendor, "device": info.device, "driver": info.driver, "driver_info": info.driver_info,
    });
    fs::write(dir.join("adapter.json"), adapter.to_string()).unwrap();

    let video = source(&dir);
    let doc = programme(&dir, &video);
    let (library, _) = LutLibrary::build(&doc.lut_assets, None);
    assert_eq!(library.len(), 1);
    let library = Arc::new(library);
    let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
    renderer.set_lut_library(library.clone());
    let mut documents = Vec::new();
    let mut cases = Vec::new();
    let mut capture = |label: &str, mut document: Document, frames: &[i64]| {
        let index = documents.len();
        for &at in frames {
            frame(
                &mut renderer,
                &document,
                at,
                &dir.join(format!("{index:02}-{at:02}")),
            );
        }
        // Author relative locators before the project writer sees the document.
        for asset in &mut document.media_pool {
            asset.path = asset.path.strip_prefix(&dir).unwrap().to_owned();
        }
        cases.push(json!({
            "project": index, "label": label, "frames": frames, "size": document.resolution,
        }));
        documents.push(document);
    };
    for (label, document, at) in mo2_identity_corpus::corpus(&video) {
        capture(label, document, &[at]);
    }
    capture(
        "matte + warm LUT + screen still + multiply freeze",
        doc.clone(),
        &[4, 5, 7, 8, 11, 12, 24],
    );
    exports(&dir, &doc, &gpu, &library);
    assert!(!gpu.poll_device_loss());
    fs::write(
        dir.join("documents.json"),
        serde_json::to_vec(&documents).unwrap(),
    )
    .unwrap();
    fs::write(dir.join("cases.json"), serde_json::to_vec(&cases).unwrap()).unwrap();
}
