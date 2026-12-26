use std::{fs, path::Path, sync::Arc};

use half::f16;
use kinewright_core::{
    AssetId, ColorContext, ColorManagement, ColorMatrix, ColorRange, ColorSourceProfileAssumption,
    ColorTransfer, ColorWhitePoint, TimeCode, reference,
};
use kinewright_hash::Sha256;

use super::{InputCounts, ResolvedInput, VideoDecoder, probe_path};
use crate::{
    cache::FrameCache,
    frame::WorkingFrame,
    owned_io::CertifiedSource,
    test_support::{TempDirectory, run_ffmpeg},
};

fn high10(
    directory: &TempDirectory,
    trc: &str,
    range: &str,
    patches: &[[u16; 3]],
) -> std::path::PathBuf {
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
            range,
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
            range,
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

fn certify(path: &Path) -> CertifiedSource {
    let digest = |data: &[u8]| {
        let mut hash = Sha256::new();
        hash.update(data);
        hash.finalize()
    };
    let bytes = fs::read(path).unwrap();
    let hash = digest(&bytes);
    CertifiedSource::verify(
        fs::File::open(path).unwrap(),
        hash,
        bytes.len() as u64,
        digest(&hash),
        Arc::new([hash]),
        Arc::new(()),
        Arc::new(|_| Ok(Arc::new(()))),
    )
    .unwrap()
}

fn decoded(decoder: &mut VideoDecoder, count: usize) -> Vec<WorkingFrame> {
    decoded_with_counts(decoder, count)
        .into_iter()
        .map(|picture| picture.frame)
        .collect()
}

fn decoded_with_counts(decoder: &mut VideoDecoder, count: usize) -> Vec<super::SourceFrame> {
    let mut frames = FrameCache::<super::SourceFrame>::new(count);
    decoder
        .decode_window(
            TimeCode::ZERO,
            TimeCode(i64::try_from(count).unwrap() - 1),
            &mut frames,
        )
        .unwrap();
    assert_eq!(frames.len(), count);
    (0..i64::try_from(count).unwrap())
        .map(|index| frames.frame_at_or_before(TimeCode(index)).unwrap())
        .collect()
}

fn expected_signal([y, cb, cr]: [u16; 3]) -> [f64; 3] {
    let y = (f64::from(y) - 64.0) / 876.0;
    let red = y + (f64::from(cr) - 512.0) * 1.4746 / 896.0;
    let blue = y + (f64::from(cb) - 512.0) * 1.8814 / 896.0;
    let green = (y - red * 0.2627 - blue * 0.0593) / 0.678;
    [red, green, blue]
}

fn expected_hdr(patch: [u16; 3], pq: bool) -> [f64; 3] {
    let signal = expected_signal(patch);
    let scene = if pq {
        let display = signal.map(|v| reference::pq_eotf(v.max(0.0)).unwrap());
        reference::display_to_scene(display, 1000.0, 1.2).unwrap()
    } else {
        signal.map(|v| reference::hlg_inverse_oetf(v).unwrap())
    };
    scene.map(|v| v / 0.264_797_19)
}

fn expected_adapter(patch: [u16; 3], pq: bool) -> [f64; 3] {
    use kinewright_core::{BT2020_TO_BT709_F64, CompressDest};

    let signal = expected_signal(patch);
    let nits = if pq {
        signal.map(|v| reference::pq_eotf(v.max(0.0)).unwrap())
    } else {
        let scene = signal.map(|v| reference::hlg_inverse_oetf(v).unwrap());
        reference::scene_to_display(scene, 1000., 1.2).unwrap()
    };
    let toned = nits.map(|v| reference::eetf_to_target(v, 1000., 100.).unwrap().value);
    let rgb = reference::apply_matrix(BT2020_TO_BT709_F64, toned).unwrap();
    reference::gamut_compress(rgb, CompressDest::Sdr { target_peak: 100. })
        .unwrap()
        .value
        .map(|v| v / 100.)
}

fn assert_patch(frame: &WorkingFrame, expected: [f64; 3]) {
    let max = expected.into_iter().map(f64::abs).fold(0.0, f64::max);
    for pixel in frame.pixels.as_chunks::<4>().0 {
        for (value, target) in pixel.iter().zip(expected) {
            assert!(
                (value.to_f64() - target).abs() <= max * 0.001 + 1e-7,
                "{pixel:?} vs {expected:?}"
            );
        }
        assert_eq!(pixel[3], f16::ONE);
    }
}

#[test]
fn high10_probes_feed_both_opens_and_preserve_native_ncl_excursions() {
    crate::initialize_ffmpeg().unwrap();
    for (trc, white, red, green, pq) in [
        ("arib-std-b67", 721, [247, 413, 867], [581, 231, 153], false),
        ("smpte2084", 573, [198, 439, 772], [452, 301, 243], true),
    ] {
        let directory = TempDirectory::new("cc8-high10");
        let patches = [
            [64, 512, 512],
            [white, 512, 512],
            red,
            green,
            [940, 512, 512],
        ];
        let path = high10(&directory, trc, "tv", &patches);
        let asset = probe_path(&path, AssetId(47)).unwrap();
        let raw = &asset.color_description;
        assert_eq!(raw.matrix, ColorMatrix::Bt2020Ncl);
        assert_eq!(raw.range, ColorRange::Limited);
        assert_eq!(
            raw.transfer,
            if pq {
                ColorTransfer::Smpte2084
            } else {
                ColorTransfer::AribStdB67
            }
        );
        let input = ResolvedInput::new(&ColorContext::hdr_rec2020().management, &asset).unwrap();
        assert_eq!(input.assumption, Some(ColorSourceProfileAssumption::D65));
        assert_eq!(raw.white_point, ColorWhitePoint::Unknown);
        let source = certify(&path);
        let mut regular =
            VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 2, None).unwrap();
        let mut owned = VideoDecoder::open_resolved_certified(
            &directory.path("absent.mp4"),
            asset.fps,
            Some(32),
            &input,
            &source,
            None,
        )
        .unwrap();
        for (index, (a, b)) in decoded(&mut regular, patches.len())
            .iter()
            .zip(decoded(&mut owned, patches.len()))
            .enumerate()
        {
            assert_eq!((a.width, b.width), (64, 32));
            let expected = expected_hdr(patches[index], pq);
            assert_patch(a, expected);
            assert_patch(&b, expected);
            for (channel, &value) in expected.iter().enumerate() {
                if value < -1e-7 {
                    assert!(a.pixels[channel] < f16::ZERO);
                    assert!(b.pixels[channel] < f16::ZERO);
                }
            }
        }
        let sdr = ResolvedInput::new(&ColorManagement::default(), &asset).unwrap();
        let mut decoder =
            VideoDecoder::open_resolved_threads(&path, asset.fps, None, &sdr, 1, None).unwrap();
        let mapped = decoded_with_counts(&mut decoder, patches.len());
        if pq {
            // 10,000 nits exceeds the default 1,000-nit source ceiling.
            assert_eq!(mapped.last().unwrap().counts.clipped_channels, 3 * 4096);
        }
        for (frame, patch) in mapped.iter().zip(patches) {
            assert_patch(&frame.frame, expected_adapter(patch, pq));
        }
    }
}

#[test]
fn full_range_high10_uses_native_luma_and_centered_chroma() {
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-high10-full");
    let patches = [[0, 512, 512], [500, 400, 700], [1023, 512, 512]];
    let path = high10(&dir, "arib-std-b67", "pc", &patches);
    let asset = probe_path(&path, AssetId(60)).unwrap();
    assert_eq!(asset.color_description.range, ColorRange::Full);
    let input = ResolvedInput::new(&ColorContext::hdr_rec2020().management, &asset).unwrap();
    let mut decoder =
        VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None).unwrap();
    let frames = decoded(&mut decoder, 3);
    assert_patch(&frames[0], [0.0; 3]);
    let y = 500.0 / 1023.0;
    let r = y + 188.0 * 1.4746 / 1023.0;
    let b = y - 112.0 * 1.8814 / 1023.0;
    let g = (y - 0.2627 * r - 0.0593 * b) / 0.678;
    let expected = [r, g, b].map(|v| reference::hlg_inverse_oetf(v).unwrap() / 0.264_797_19);
    assert_patch(&frames[1], expected);
    assert_patch(&frames[2], [1.0 / 0.264_797_19; 3]);
}

#[test]
fn bt709_video_insertion_bypasses_the_direct_sdr_lut() {
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-sdr-insert");
    let raw = dir.path("video.yuv");
    let path = dir.path("insert.mp4");
    let mut bytes = Vec::new();
    for code in [16_u8, 126, 235, 250, 8] {
        bytes.extend([code; 4096]);
        bytes.extend([128; 2048]);
    }
    fs::write(&raw, bytes).unwrap();
    run_ffmpeg(
        &[
            "-f",
            "rawvideo",
            "-s",
            "64x64",
            "-pix_fmt",
            "yuv420p",
            "-framerate",
            "24",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-i",
            raw.to_str().unwrap(),
            "-an",
            "-c:v",
            "libx264",
            "-qp",
            "0",
            "-threads",
            "1",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-x264-params",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
        ],
        &path,
    );
    let asset = probe_path(&path, AssetId(67)).unwrap();
    let open = |management: &ColorManagement| {
        let input = ResolvedInput::new(management, &asset).unwrap();
        VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None).unwrap()
    };
    let sdr = open(&ColorManagement::default());
    assert!(matches!(
        sdr.converter,
        super::VideoConverter::Managed(None)
    ));
    let mut hdr = open(&ColorContext::hdr_rec2020().management);
    assert!(matches!(
        hdr.converter,
        super::VideoConverter::Managed(Some(_))
    ));
    let frames = decoded_with_counts(&mut hdr, 5);
    for (frame, code) in frames.iter().zip([16., 126., 235., 250., 8.]) {
        let v = ((code - 16.) / 219.0_f64).max(0.);
        assert_patch(&frame.frame, [v.powi(2); 3]);
    }
    assert_eq!(frames[4].counts.below_black_channels, 3 * 4096);
}

#[test]
fn full_and_limited_rgb16_keep_alpha_orientation_and_highlights() {
    use super::tests::{insert_png_chunk_after_ihdr, png_chunk, tiff_orientation};
    use kinewright_core::{ColorBitDepth, ColorPrimaries};

    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-rgba16");
    let path = dir.path("partial.png");
    let image = image::ImageBuffer::from_fn(2, 1, |x, _| {
        if x == 0 {
            image::Rgba([4096_u16, 60160, 65535, 16384])
        } else {
            image::Rgba([0, 32768, 49152, 49152])
        }
    });
    image.save(&path).unwrap();
    insert_png_chunk_after_ihdr(&path, &png_chunk(*b"eXIf", &tiff_orientation(5)));
    let mut asset = probe_path(&path, AssetId(10)).unwrap();
    assert_eq!(asset.color_description.matrix, ColorMatrix::Rgb);
    assert_eq!(asset.color_description.bit_depth, ColorBitDepth::Sixteen);
    asset.color_description.primaries = ColorPrimaries::Bt2020;
    asset.color_description.transfer = ColorTransfer::AribStdB67;
    for (range, offset, span) in [
        (ColorRange::Full, 0., 65535.),
        (ColorRange::Limited, 4096., 56064.),
    ] {
        asset.color_description.range = range;
        let input = ResolvedInput::new(&ColorContext::hdr_rec2020().management, &asset).unwrap();
        let mut decoder =
            VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None).unwrap();
        let frame = decoded(&mut decoder, 1).pop().unwrap();
        assert_eq!((frame.width, frame.height), (1, 2));
        for (pixel, expected) in frame.pixels.as_chunks::<4>().0.iter().zip(image.pixels()) {
            for (value, code) in pixel[..3].iter().zip(expected.0) {
                let signal = (f64::from(code) - offset) / span;
                let scene = reference::hlg_inverse_oetf(signal).unwrap() / 0.264_797_19;
                assert_eq!(*value, f16::from_f64(scene), "{pixel:?} for {expected:?}");
            }
            assert_eq!(pixel[3], f16::from_f64(f64::from(expected[3]) / 65535.));
        }
    }
}

#[test]
fn inserted_srgb_still_is_straight_and_uses_the_locked_reference() {
    use super::tests::{insert_png_chunk_after_ihdr, png_chunk};
    use kinewright_core::{
        ColorPrimaries, Insertion, IntentId, SourceInterpretation, VersionedIntent,
    };

    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-srgb");
    let path = dir.path("insert.png");
    image::ImageBuffer::from_pixel(4, 2, image::Rgba([255_u8, 128, 0, 73]))
        .save(&path)
        .unwrap();
    insert_png_chunk_after_ihdr(&path, &png_chunk(*b"sRGB", &[0]));
    let asset = probe_path(&path, AssetId(77)).unwrap();
    let mut management = ColorContext::hdr_rec2020().management;
    management.working_reference.peak_nits = 4000;
    management.working_reference.reference_white_nits = 100;
    for (insertion, intent) in [
        (
            Insertion::AppearancePreserving,
            IntentId::AppearancePreserving,
        ),
        (Insertion::SceneMatching, IntentId::SceneMatching),
    ] {
        management.sources.insert(
            asset.id,
            SourceInterpretation::Explicit {
                transfer: ColorTransfer::Srgb,
                primaries: ColorPrimaries::Bt709,
                white: ColorWhitePoint::D65,
                ref_white_nits: 203,
                ref_peak_nits: 1000,
                gamma_rule_version: 1,
                insertion,
                input_intent: VersionedIntent::new(intent),
            },
        );
        let input = ResolvedInput::new(&management, &asset).unwrap();
        let mut decoder =
            VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None).unwrap();
        let frame = decoded(&mut decoder, 1).pop().unwrap();
        let green = ((128.0_f64 / 255.0 + 0.055) / 1.055).powf(2.4);
        let rgb =
            reference::apply_matrix(kinewright_core::BT709_TO_BT2020_F64, [1., green, 0.]).unwrap();
        let expected = if insertion == Insertion::AppearancePreserving {
            let y = 0.2627 * rgb[0] + 0.678 * rgb[1] + 0.0593 * rgb[2];
            rgb.map(|v| v * y.powf(1. / 1.2 - 1.))
        } else {
            rgb
        };
        for pixel in frame.pixels.as_chunks::<4>().0 {
            assert_eq!(pixel[..3], expected.map(f16::from_f64));
            assert_eq!(pixel[3], f16::from_f64(73. / 255.));
        }
    }
}

#[test]
fn source_and_reference_refusals_remain_distinct() {
    use kinewright_core::{ColorBitDepth, ColorFailureKind, ColorSourceError, MediaError};
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-source-refusal");
    let path = high10(&dir, "smpte2084", "tv", &[[64, 512, 512], [573, 512, 512]]);
    let mut asset = probe_path(&path, AssetId(12)).unwrap();
    let mut management = ColorContext::hdr_rec2020().management;
    // Invalid profiles do not qualify for an implicit D65 assumption.
    asset.color_description.white_point = ColorWhitePoint::D65;
    asset.color_description.bit_depth = ColorBitDepth::Eight;
    assert!(matches!(
        ResolvedInput::new(&management, &asset),
        Err(MediaError::SourceColor(
            ColorSourceError::UnsupportedBitDepth(ColorBitDepth::Eight)
        ))
    ));
    asset.color_description.bit_depth = ColorBitDepth::Twelve;
    let input = ResolvedInput::new(&management, &asset).unwrap();
    assert!(matches!(
        VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None),
        Err(MediaError::UnsupportedDecoderFormat {
            declared_bit_depth: Some(12),
            decoder_bit_depth: Some(10),
            ..
        })
    ));
    asset.color_description.bit_depth = ColorBitDepth::Ten;
    asset.color_description.matrix = ColorMatrix::Rgb;
    let input = ResolvedInput::new(&management, &asset).unwrap();
    assert!(matches!(
        VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None),
        Err(MediaError::UnsupportedDecoderFormat { reason, .. })
            if reason.contains("matrix")
    ));
    management.working_reference.peak_nits = 399;
    assert!(matches!(
        ResolvedInput::new(&management, &asset),
        Err(MediaError::ColorContextInvalid {
            field: "peak_nits",
            reason: ColorFailureKind::Settings,
            location: Some(location),
            ..
        }) if location.asset == Some(asset.id)
    ));
}

fn rgb_asset(transfer: ColorTransfer) -> kinewright_core::MediaAsset {
    use kinewright_core::{ColorBitDepth, ColorDescription, ColorPrimaries, MediaKind, Rational};
    let hdr = matches!(
        transfer,
        ColorTransfer::AribStdB67 | ColorTransfer::Smpte2084
    );
    kinewright_core::MediaAsset {
        id: AssetId(105),
        path: "signal.png".into(),
        remote_locator: None,
        name: "signal.png".into(),
        kind: MediaKind::Image,
        duration: TimeCode(1),
        fps: Rational::default(),
        resolution: Some((2, 1)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        color_description: ColorDescription {
            primaries: if hdr {
                ColorPrimaries::Bt2020
            } else {
                ColorPrimaries::Bt709
            },
            transfer,
            matrix: ColorMatrix::Rgb,
            range: ColorRange::Full,
            bit_depth: ColorBitDepth::Ten,
            ..ColorDescription::unknown()
        },
        hdr_source_metadata: vec![],
        assumed_from: None,
    }
}

#[test]
fn insertions_use_the_signal_once_and_agree_at_black_and_reference_white() {
    use kinewright_core::{
        ColorPrimaries, Insertion, IntentId, SourceInterpretation, VersionedIntent,
    };
    for (transfer, appearance, scene) in [
        (ColorTransfer::Bt709, 0.25, 0.259_719),
        (ColorTransfer::Srgb, 0.276_746, 0.214_041),
    ] {
        let asset = rgb_asset(transfer.clone());
        let mut management = ColorContext::hdr_rec2020().management;
        for (insertion, intent, mid) in [
            (
                Insertion::AppearancePreserving,
                IntentId::AppearancePreserving,
                appearance,
            ),
            (Insertion::SceneMatching, IntentId::SceneMatching, scene),
        ] {
            management.sources.insert(
                asset.id,
                SourceInterpretation::Explicit {
                    transfer: transfer.clone(),
                    primaries: ColorPrimaries::Bt709,
                    white: ColorWhitePoint::D65,
                    ref_white_nits: 203,
                    ref_peak_nits: 1000,
                    gamma_rule_version: 1,
                    insertion,
                    input_intent: VersionedIntent::new(intent),
                },
            );
            let input = ResolvedInput::new(&management, &asset).unwrap();
            let transform = input.transform.unwrap();
            let working = |v| {
                transform
                    .working([v; 3], &mut InputCounts::default())
                    .unwrap()
            };
            assert_eq!(working(0.).map(f32::to_bits), [0; 3]);
            assert_eq!(working(1.).map(f32::to_bits), [1_f32.to_bits(); 3]);
            assert!(working(0.5).iter().all(|&v| (v - mid).abs() <= 1e-6));
            assert!(working(1.1).iter().all(|&v| v > 1.0));
            assert_eq!(working(-0.1).map(f32::to_bits), [0; 3]);
        }
    }
}

#[test]
fn input_adapters_use_display_nits_and_resolved_ceiling() {
    use kinewright_core::{
        ColorPrimaries, Insertion, IntentId, IntentParams, SourceInterpretation, VersionedIntent,
    };
    for (transfer, code) in [
        (ColorTransfer::AribStdB67, 0.749_877_33),
        (ColorTransfer::Smpte2084, 0.580_688_9),
    ] {
        let asset = rgb_asset(transfer.clone());
        let mut management = ColorManagement::default();
        let adapter = |settings: &ColorManagement| {
            ResolvedInput::new(settings, &asset)
                .unwrap()
                .transform
                .unwrap()
        };
        let mapped = adapter(&management)
            .working([code; 3], &mut InputCounts::default())
            .unwrap();
        assert!((mapped[0] - 0.882_436_4).abs() < 0.0001);
        management.sources.insert(
            asset.id,
            SourceInterpretation::Explicit {
                transfer,
                primaries: ColorPrimaries::Bt2020,
                white: ColorWhitePoint::D65,
                ref_white_nits: 203,
                ref_peak_nits: 1000,
                gamma_rule_version: 1,
                insertion: Insertion::AppearancePreserving,
                input_intent: VersionedIntent {
                    params: IntentParams::Eetf {
                        source_ceiling_nits: Some(10_000),
                    },
                    ..VersionedIntent::new(IntentId::EetfToTarget)
                },
            },
        );
        management.working_reference.peak_nits = 4000;
        let wide = adapter(&management)
            .working([code; 3], &mut InputCounts::default())
            .unwrap();
        assert!((wide[0] - 0.633_062_1).abs() < 0.0001);
        for peak in [80, 100, 1_000] {
            management.preview.target_peak_nits = Some(peak);
            let custom = adapter(&management)
                .working([code; 3], &mut InputCounts::default())
                .unwrap();
            assert_eq!(
                custom.map(f32::to_bits),
                wide.map(f32::to_bits),
                "the monitor target must not change the source's 100-nit SDR mapping"
            );
        }
    }
}

#[test]
fn hdr_working_input_tracks_auto_reference_and_refuses_binary16_overflow() {
    use kinewright_core::{ColorFailureKind, MediaError};
    let mut management = ColorContext::hdr_rec2020().management;
    let asset = rgb_asset(ColorTransfer::AribStdB67);
    let hlg = ResolvedInput::new(&management, &asset)
        .unwrap()
        .transform
        .unwrap();
    let [red, green, blue] = hlg
        .working([0.75, -0.2, 1.1], &mut InputCounts::default())
        .unwrap();
    assert!((red - 1.000_625).abs() < 1e-6);
    assert!(green < 0.0 && blue > 3.776);
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.] {
        assert!(matches!(
            hlg.pixel([v; 3], 1., &mut InputCounts::default()),
            Err(MediaError::ColorContextInvalid {
                reason: ColorFailureKind::NonFiniteSample, location: Some(location), ..
            }) if location.asset == Some(asset.id)
        ));
    }
    management.working_reference.peak_nits = 10_000;
    management.working_reference.reference_white_nits = 100;
    let updated = ResolvedInput::new(&management, &asset)
        .unwrap()
        .transform
        .unwrap();
    let gamma = reference::hlg_gamma(10_000.).unwrap();
    let expected = reference::hlg_inverse_oetf(0.75).unwrap()
        / reference::s_white(100., 10_000., gamma).unwrap();
    assert!(
        (f64::from(
            updated
                .working([0.75; 3], &mut InputCounts::default())
                .unwrap()[0]
        ) - expected)
            .abs()
            < 1e-5
    );
    assert!(
        (hlg.working([0.75; 3], &mut InputCounts::default()).unwrap()[0] - 1.000_625).abs() < 1e-6
    );
}

#[test]
fn pq_overflow_never_enters_the_cache_and_carries_source_frame_identity() {
    use kinewright_core::{ColorFailureKind, MediaError};
    crate::initialize_ffmpeg().unwrap();
    let dir = TempDirectory::new("cc8-pq-overflow");
    // Legal Y' and Cb codes can exceed the representable PQ working range together.
    let path = high10(&dir, "smpte2084", "tv", &[[64, 512, 512], [940, 960, 512]]);
    let asset = probe_path(&path, AssetId(48)).unwrap();
    let input = ResolvedInput::new(&ColorContext::hdr_rec2020().management, &asset).unwrap();
    let mut decoder =
        VideoDecoder::open_resolved_threads(&path, asset.fps, None, &input, 1, None).unwrap();
    let mut cache = FrameCache::<WorkingFrame>::new(2);
    let error = decoder
        .decode_window(TimeCode::ZERO, TimeCode(1), &mut cache)
        .unwrap_err();
    assert!(matches!(error, MediaError::ColorContextInvalid {
        reason: ColorFailureKind::NonFiniteSample, location: Some(location), ..
    } if location.asset == Some(asset.id) && location.frame == Some(TimeCode(1))));
    assert!(!cache.contains(TimeCode(1)));
}

mod proofs;
