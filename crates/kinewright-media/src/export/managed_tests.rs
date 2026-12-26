use super::*;
use crate::{
    cc1_fixtures::{fallback_gpu, simple_document},
    decode::probe_path,
    test_support::{TempDirectory, run_ffmpeg},
    verify::{DeliveryDecoder, native_planes},
};
use kinewright_core::{
    Analysis, AssetId, ClipContent, ColorContext, ColorMatrix, ColorTransfer,
    DeliveryVerificationRequest, FreezeFrame,
};

fn high10(directory: &TempDirectory, trc: &str, patches: &[[u16; 3]]) -> std::path::PathBuf {
    let raw = directory.path("input.yuv");
    let path = directory.path("input.mp4");
    let mut bytes = Vec::new();
    for patch in patches {
        for (&code, count) in patch.iter().zip([4096, 1024, 1024]) {
            bytes.extend(code.to_le_bytes().repeat(count));
        }
    }
    fs::write(&raw, bytes).unwrap();
    let vui = format!("colorprim=bt2020:transfer={trc}:colormatrix=bt2020nc");
    run_ffmpeg(
        &[
            "-f",
            "rawvideo",
            "-s",
            "64x64",
            "-pix_fmt",
            "yuv420p10le",
            "-framerate",
            "24",
            "-color_range",
            "tv",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            trc,
            "-colorspace",
            "bt2020nc",
            "-i",
            raw.to_str().unwrap(),
            "-an",
            "-c:v",
            "libx264",
            "-profile:v",
            "high10",
            "-qp",
            "1",
            "-threads",
            "1",
            "-pix_fmt",
            "+yuv420p10le",
            "-color_range",
            "tv",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            trc,
            "-colorspace",
            "bt2020nc",
            "-x264-params",
            &vui,
        ],
        &path,
    );
    path
}

fn document(dir: &TempDirectory, trc: &str, codes: &[[u16; 3]]) -> Document {
    crate::initialize_ffmpeg().unwrap();
    let path = high10(dir, trc, codes);
    let asset = probe_path(&path, AssetId(1)).unwrap();
    let mut document = simple_document(asset, (64, 64));
    document.color_context = ColorContext::hdr_rec2020();
    document
}

fn settings(doc: &Document, depth: DeliveryEncodeDepth, hlg: bool) -> ExportSettings {
    let mut settings =
        DeliveryProfile::SourceMaster.export_settings(doc, depth, ExportCancellation::default());
    if hlg {
        settings.delivery_color = ColorDescription::youtube_hlg();
    }
    settings
}

fn write(
    doc: &Document,
    out: &Path,
    settings: &ExportSettings,
) -> Result<ExportReport, MediaError> {
    let (progress, _) = crossbeam_channel::unbounded();
    export_document_with_luts(
        doc,
        out,
        settings,
        &progress,
        fallback_gpu().context(),
        LegacyRenderContext::fixture(Arc::new(LutLibrary::default())),
    )
}

fn verify(doc: &Document, out: &Path, settings: &ExportSettings) -> Vec<[u16; 3]> {
    let depth = delivery_encode_depth(&settings.delivery_color).unwrap();
    let hlg = settings.delivery_color.transfer == ColorTransfer::AribStdB67;
    let nclx: &[u8] = if hlg {
        b"colrnclx\0\x09\0\x12\0\x09\0"
    } else {
        b"colrnclx\0\x01\0\x01\0\x01\0"
    };
    assert!(
        fs::read(out)
            .unwrap()
            .windows(nclx.len())
            .any(|chunk| chunk == nclx)
    );
    let engine = crate::engine::FfmpegMediaEngine::new_with_test_data_dir(
        fallback_gpu().context(),
        TempDirectory::new("cc8-s4-verify"),
    )
    .unwrap()
    .into_legacy_fixture();
    let request = DeliveryVerificationRequest::new(depth, settings.delivery_color.clone());
    let result = engine
        .verify_delivery_output(Arc::new(doc.clone()), out, settings, request)
        .unwrap();
    assert!(result.tags.conforming, "{:?}", result.tags);
    assert_eq!(result.decoded_pixel_format, depth.pixel_format());
    assert!(result.technical_pass, "{:?}", result.exceptions);
    let mut decoder = DeliveryDecoder::open(out, settings.fps, &result.probed).unwrap();
    let scale = if depth == DeliveryEncodeDepth::Eight {
        1
    } else {
        4
    };
    (0..doc.duration.0.unsigned_abs())
        .map(|i| {
            let sample = decoder.sample(i).unwrap().native;
            let codes = [sample.luma[0], sample.cb[0], sample.cr[0]];
            assert!(
                sample
                    .luma
                    .iter()
                    .all(|code| (16 * scale..=235 * scale).contains(code))
            );
            assert!(
                sample
                    .cb
                    .iter()
                    .chain(&sample.cr)
                    .all(|code| (16 * scale..=240 * scale).contains(code))
            );
            codes
        })
        .collect()
}

#[test]
fn cc8_s4_hlg_and_pq_sources_encode_hlg_high10() {
    for (trc, input, expected) in [
        (
            "arib-std-b67",
            [
                [64, 512, 512],
                [721, 512, 512],
                [940, 512, 512],
                [294, 387, 960],
            ],
            [
                [64, 512, 512],
                [721, 512, 512],
                [940, 512, 512],
                [294, 387, 960],
            ],
        ),
        (
            "smpte2084",
            [
                [64, 512, 512],
                [573, 512, 512],
                [723, 512, 512],
                [509, 512, 512],
            ],
            [
                [64, 512, 512],
                [721, 512, 512],
                [940, 512, 512],
                [615, 512, 512],
            ],
        ),
    ] {
        let dir = TempDirectory::new("cc8-s4-native");
        let doc = document(&dir, trc, &input);
        let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
        let out = dir.path("delivery.mp4");
        let report = write(&doc, &out, &job).unwrap();
        let light = report.programme_light.unwrap();
        assert!(legacy_programme_light_matches(&light, &doc, &job).unwrap());
        assert_eq!(light.frames_measured, 4);
        let mut changed = doc.clone();
        changed.media_pool[0].source_fingerprint.content_sha256 = Some("0".repeat(64));
        assert!(!legacy_programme_light_matches(&light, &changed, &job).unwrap());
        assert!((light.max_cll_nits - 1000.0).abs() < 0.5, "{light:?}");
        assert!((light.max_fall_nits - 1000.0).abs() < 0.5);
        for (actual, target) in verify(&doc, &out, &job).into_iter().zip(expected) {
            for (a, b) in actual.into_iter().zip(target) {
                assert!(a.abs_diff(b) <= 2, "{trc} {actual:?} {target:?}");
            }
        }
    }
}

#[test]
fn cc8_s4_wrong_matrix_has_same_stamp_but_different_red_codes() {
    crate::initialize_ffmpeg().unwrap();
    let mut rgba = ffmpeg::frame::Video::new(DELIVERY_INTERMEDIATE_PIXEL, 64, 64);
    Tags::HLG.stamp_rgb(&mut rgba);
    let red = [65_280_u16, 0, 0, u16::MAX]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    copy_rgba64_to_frame(&red.repeat(4096), &mut rgba).unwrap();
    for (tags, expected) in [(Tags::HLG, [294, 387, 960]), (Tags::SDR, [250, 409, 960])] {
        let mut graph = delivery_filter_graph((64, 64), DeliveryEncodeDepth::Ten, tags).unwrap();
        let mut frame = graph.run(&rgba).unwrap();
        Tags::HLG.stamp_yuv(&mut frame);
        assert_eq!(frame.color_space(), Tags::HLG.matrix);
        let native = native_planes(&frame).unwrap();
        assert_eq!([native.luma[0], native.cb[0], native.cr[0]], expected);
    }
}

#[test]
fn cc8_s4_hdr_to_both_sdr_depths_and_refuse_wrong_staged_file() {
    let dir = TempDirectory::new("cc8-s4-sdr");
    let doc = document(
        &dir,
        "arib-std-b67",
        &[[64, 512, 512], [721, 512, 512], [940, 512, 512]],
    );
    for depth in DeliveryEncodeDepth::ALL {
        let job = settings(&doc, depth, false);
        let out = dir.path("sdr.mp4");
        let report = write(&doc, &out, &job).unwrap();
        let light = report.programme_light.unwrap();
        assert!(legacy_programme_light_matches(&light, &doc, &job).unwrap());
        assert!((light.max_cll_nits - 100.0).abs() < 0.5, "{light:?}");
        let codes = verify(&doc, &out, &job);
        let scale = if depth == DeliveryEncodeDepth::Eight {
            1
        } else {
            4
        };
        // The pinned 8-bit 4:2:0 path rounds black Cr up by one code.
        let black = if depth == DeliveryEncodeDepth::Eight {
            [16, 128, 129]
        } else {
            [64, 512, 512]
        };
        assert_eq!(codes[0], black);
        // HLG 0.75 gives 203.152 nits. CC8 §6 maps that to 88.259 nits.
        // Inverse BT.1886 gives 0.949291, or 223.895 and 895.579 in legal
        // range. Allow one code for conversion and one for lossy encoding.
        let midtone = if scale == 1 { 224 } else { 896 };
        assert!(codes[1][0].abs_diff(midtone) <= 2, "{depth:?} {codes:?}");
        assert!(codes[2][0].abs_diff(235 * scale) <= 1);
        let hlg = settings(&doc, DeliveryEncodeDepth::Ten, true);
        let err = output::check_staged(fs::File::open(&out).unwrap(), &hlg).unwrap_err();
        let MediaError::DeliveryColor(typed) = err else {
            panic!("{err}")
        };
        assert_eq!(
            typed.field(),
            if scale == 1 {
                "pixel_format"
            } else {
                "primaries"
            }
        );
    }
}

#[test]
fn cc8_s4_production_preflight_includes_only_visible_stills_and_freezes() {
    let dir = TempDirectory::new("cc8-s4-enable");
    let mut doc = document(
        &dir,
        "arib-std-b67",
        &[[64, 512, 512], [721, 512, 512], [940, 512, 512]],
    );
    let video = &mut doc.tracks[0].clips[0];
    video.content = ClipContent::Freeze(FreezeFrame {
        source_frame: TimeCode(1),
    });
    let mut hidden = doc.tracks[0].clone();
    hidden.id = kinewright_core::TrackId(2);
    let mut still = doc.media_pool[0].clone();
    still.id = AssetId(2);
    still.path = dir.path("missing.png");
    still.kind = kinewright_core::MediaKind::Image;
    still.color_description = ColorDescription::default();
    hidden.clips[0].id = kinewright_core::ClipId(2);
    hidden.clips[0].content = ClipContent::Media;
    hidden.clips[0].asset = still.id;
    hidden.clips[0].enabled = false;
    doc.media_pool.push(still);
    doc.tracks.push(hidden);
    let out = dir.path("freeze.mp4");
    let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
    write(&doc, &out, &job).unwrap();
    for [y, _, _] in verify(&doc, &out, &job) {
        assert!(y.abs_diff(721) <= 2);
    }
    let original = fs::read(&out).unwrap();
    doc.tracks[1].clips[0].enabled = true;
    let err = write(&doc, &out, &job).unwrap_err();
    assert!(
        matches!(err, MediaError::SourceColorForAsset(ref refusal) if refusal.asset == AssetId(2)),
        "{err}"
    );
    assert_eq!(original, fs::read(&out).unwrap());
    assert!(!temporary_output(&out).exists());
}

#[test]
fn cc8_s4_png_orientation_alpha_and_transform_survive_export() {
    use crate::mo1_fixtures::transform_effect;
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-s4-orientation");
    let png = dir.path("oriented.png");
    let raw = dir.path("image.rgba");
    let row = [
        [255_u8, 255, 255, 255].repeat(32),
        [255, 255, 255, 0].repeat(32),
    ]
    .concat();
    fs::write(&raw, row.repeat(64)).unwrap();
    run_ffmpeg(
        &[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            "64x64",
            "-i",
            raw.to_str().unwrap(),
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-c:v",
            "png",
        ],
        &png,
    );
    // Little-endian TIFF orientation 6 in a PNG eXIf chunk including its CRC.
    let mut bytes = fs::read(&png).unwrap();
    let exif =
        b"\0\0\0\x1aeXIfII*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0\xb7H\x11)";
    bytes.splice(33..33, exif.iter().copied());
    fs::write(&png, bytes).unwrap();
    let mut still = probe_path(&png, AssetId(1)).unwrap();
    still.color_description = ColorDescription {
        transfer: ColorTransfer::Srgb,
        matrix: ColorMatrix::Rgb,
        range: kinewright_core::ColorRange::Full,
        ..ColorContext::sdr_rec709().delivery
    };
    let mut doc = simple_document(still, (64, 64));
    doc.color_context = ColorContext::hdr_rec2020();
    doc.duration = TimeCode(1);
    doc.tracks[0].clips[0].source_range = TimeCode::ZERO..TimeCode(1);
    let effect = transform_effect(1, &[("scale_percent", 50)]);
    doc.tracks[0].clips[0].effects.push(effect);
    let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
    let out = dir.path("oriented.mp4");
    for enabled in [true, false] {
        doc.tracks[0].clips[0].effects[0].enabled = enabled;
        write(&doc, &out, &job).unwrap();
        let desc = probe_path(&out, AssetId(3)).unwrap().color_description;
        let mut decoder = DeliveryDecoder::open(&out, job.fps, &desc).unwrap();
        let y = decoder.sample(0).unwrap().native.luma;
        assert!(y[24 * 64 + 32] > 600);
        assert!(y[40 * 64 + 32] < 80);
        assert_eq!(y[8 * 64 + 32] < 80, enabled);
    }
}

#[test]
fn cc8_s4_cancel_during_render_preserves_completed_file() {
    let dir = TempDirectory::new("cc8-s4-cancel");
    let doc = document(&dir, "arib-std-b67", &[[721, 512, 512]; 6]);
    let settings = settings(&doc, DeliveryEncodeDepth::Ten, true);
    let out = dir.path("prior.mp4");
    fs::write(&out, b"completed file").unwrap();
    let (progress, events) = crossbeam_channel::bounded::<ExportProgress>(0);
    let cancel = settings.cancellation.clone();
    let worker = std::thread::spawn(move || {
        for event in events {
            if event.completed_frames == 1 {
                cancel.cancel();
                return;
            }
        }
        panic!("no frame reached the muxer");
    });
    let result = export_document_with_luts(
        &doc,
        &out,
        &settings,
        &progress,
        fallback_gpu().context(),
        LegacyRenderContext::fixture(Arc::new(LutLibrary::default())),
    );
    drop(progress);
    worker.join().unwrap();
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert_eq!(fs::read(&out).unwrap(), b"completed file");
    assert!(!temporary_output(&out).exists());
}

#[test]
fn cc8_s4_programme_uses_display_rgb_and_the_full_active_area() {
    use kinewright_core::{DeliveryLane, LinearRgbaImage, reference};
    let doc = Document {
        resolution: (2, 2),
        duration: TimeCode(2),
        color_context: ColorContext::hdr_rec2020(),
        ..Document::default()
    };
    let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
    let mut output = Output::preflight(
        &doc,
        &ExportChecks::legacy(&job),
        TimeCode::ZERO..doc.duration,
    )
    .unwrap();
    let white = reference::s_white(203., 1000., 1.2).unwrap();
    let working = |display| {
        let scene = reference::display_to_scene(display, 1000., 1.2).unwrap();
        #[allow(clippy::cast_possible_truncation)]
        scene.map(|channel| (channel / white) as f32)
    };
    let red = working([203., 0., 0.]);
    let green = working([0., 400., 0.]);
    for frame in [[red; 4], [green, [0.; 3], [0.; 3], [0.; 3]]] {
        let image = LinearRgbaImage {
            width: 2,
            height: 2,
            pixels: frame
                .into_iter()
                .flat_map(|[r, g, b]| [r, g, b, 1.])
                .collect(),
        };
        let mut padded = [0xaa; 40];
        let light = crate::managed_output::render_delivery_into(
            &image,
            &doc.color_context.management,
            DeliveryLane::YoutubeHlg,
            &mut padded,
            20,
        )
        .unwrap();
        output.record(Some(light)).unwrap();
    }
    let light = output.light.unwrap();
    assert!(light.is_complete_for(&doc, &job, None));
    assert!((light.max_cll_nits - 400.).abs() < 0.5);
    assert!((light.max_fall_nits - 203.).abs() < 0.5);
    assert!((light.max_frame_mean_luminance_nits - 67.8).abs() < 0.5);
}

#[test]
fn cc8_s4_matte_hides_untagged_picture_until_first_exposure() {
    use kinewright_core::{ClipId, TrackId, TrackMatte};

    let dir = TempDirectory::new("cc8-s4-matte");
    let mut doc = document(&dir, "arib-std-b67", &[[721, 512, 512]; 3]);
    let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
    let mut overlay = doc.tracks[0].clone();
    overlay.id = TrackId(2);
    let mut untagged = doc.media_pool[0].clone();
    untagged.id = AssetId(2);
    untagged.color_description = ColorDescription::unknown();
    overlay.clips[0].asset = untagged.id;
    overlay.clips[0].id = ClipId(2);
    overlay.clips[0].picture_only = true;
    overlay.clips[0].track_matte = Some(TrackMatte {
        track: TrackId(3),
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    });
    let mut source = doc.tracks[0].clone();
    source.id = TrackId(3);
    source.clips[0].id = ClipId(3);
    source.clips[0].timeline_start = TimeCode(2);
    source.clips[0].source_range.end = TimeCode(1);
    source.clips[0].enabled = false;
    doc.tracks.extend([overlay, source]);
    doc.media_pool.push(untagged);
    doc.validate().unwrap();
    let layers = crate::timeline::visual_layers_at(&doc, TimeCode(2)).unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].clip(), ClipId(1));

    let out = dir.path("delivery.mp4");
    write(&doc, &out, &job).unwrap();
    for [y, _, _] in verify(&doc, &out, &job) {
        assert!(y.abs_diff(721) <= 2);
    }
    let original = fs::read(&out).unwrap();
    doc.tracks[2].clips[0].enabled = true;
    let layers = crate::timeline::visual_layers_at(&doc, TimeCode(2)).unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[1].clip(), ClipId(2));
    Output::preflight(&doc, &ExportChecks::legacy(&job), TimeCode(0)..TimeCode(2)).unwrap();
    let err = write(&doc, &out, &job).unwrap_err();
    assert!(
        matches!(err, MediaError::SourceColorForAsset(ref refusal) if refusal.asset == AssetId(2)),
        "{err}"
    );
    assert_eq!(original, fs::read(&out).unwrap());
    assert!(!temporary_output(&out).exists());
}

#[test]
fn cc8_s4_late_legacy_grade_preserves_the_previous_hlg_movie_before_encoding() {
    use kinewright_core::{ClipId, Effect, EffectId, ParamValue};
    let dir = TempDirectory::new("cc8-s4-legacy-grade");
    let mut doc = document(&dir, "arib-std-b67", &[[721, 512, 512]; 4]);
    let out = dir.path("prior.mp4");
    let job = settings(&doc, DeliveryEncodeDepth::Ten, true);
    write(&doc, &out, &job).unwrap();
    let old = fs::read(&out).unwrap();

    let mut last = doc.tracks[0].clips[0].clone();
    doc.tracks[0].clips[0].source_range.end = TimeCode(3);
    last.id = ClipId(2);
    last.timeline_start = TimeCode(3);
    last.source_range = TimeCode(3)..TimeCode(4);
    last.effects.push(Effect {
        id: EffectId(7),
        name: "brightness".into(),
        parameters: [("percent".into(), ParamValue::Integer(10))].into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    });
    doc.tracks[0].clips.push(last);
    doc.validate().unwrap();
    let (progress, events) = crossbeam_channel::unbounded();
    let result = export_document_with_luts(
        &doc,
        &out,
        &job,
        &progress,
        fallback_gpu().context(),
        LegacyRenderContext::fixture(Arc::new(LutLibrary::default())),
    );
    assert!(
        matches!(
            &result, Err(MediaError::ColorContextInvalid { field: "compatibility_effect", observed, .. })
                if observed.contains("brightness") && observed.contains(&format!("clip {}", ClipId(2)))
        ),
        "{result:?}"
    );
    assert!(!events.try_iter().any(|event| event.completed_frames > 0));
    assert_eq!(fs::read(&out).unwrap(), old);
    assert!(!temporary_output(&out).exists());
}
