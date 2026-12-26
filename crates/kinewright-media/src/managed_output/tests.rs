use super::*;
use crate::color_pipeline::PrimaryCorrection;
use kinewright_core::{
    BT2020_TO_BT709_F64, ColorContext,
    DeliveryLane::{PreviewSdr, SdrFromHdr, YoutubeHlg},
    OutputTarget, VersionedIntent, reference,
};

fn hdr() -> ColorManagement {
    ColorContext::hdr_rec2020().management
}

fn image(width: u32, rgb: &[[f32; 3]]) -> LinearRgbaImage {
    let height = u32::try_from(rgb.len()).unwrap() / width;
    let pixels = rgb.iter().flat_map(|&[r, g, b]| [r, g, b, 1.0]).collect();
    LinearRgbaImage {
        width,
        height,
        pixels,
    }
}

fn codes(bytes: &[u8]) -> [u16; 4] {
    [0, 2, 4, 6].map(|i| u16::from_le_bytes([bytes[i], bytes[i + 1]]))
}

fn near(got: f64, expected: f64, tolerance: f64) {
    assert!(
        (got - expected).abs() <= tolerance,
        "{got} vs {expected} ±{tolerance}"
    );
}

#[allow(clippy::cast_possible_truncation)]
fn working(display: [f64; 3]) -> [f32; 3] {
    let white = reference::s_white(203., 1000., 1.2).unwrap();
    let scene = reference::display_to_scene(display, 1000., 1.2).unwrap();
    scene.map(|s| (s / white) as f32)
}

#[test]
fn default_black_white_and_highlight_recovery() {
    let recovered = PrimaryCorrection {
        exposure_milli_stops: -1000,
        ..Default::default()
    }
    .apply_checked([2.; 3])
    .unwrap();
    let src = image(4, &[[0.; 3], [1.; 3], recovered, [4.; 3]]);
    let settings = hdr();
    let monitor = render_monitor(&src, &settings).unwrap();
    assert_eq!((monitor.width, monitor.height), (4, 1));
    assert_eq!(
        monitor.rgba.as_slice(),
        &[
            0, 0, 0, 255, 241, 241, 241, 255, 241, 241, 241, 255, 255, 255, 255, 255
        ]
    );
    for (lane, expected) in [
        (YoutubeHlg, 0.749_877_365),
        (SdrFromHdr, 0.882_436_41_f64.powf(1. / 2.4)),
    ] {
        let (frame, light) = render_delivery(&src, &settings, lane).unwrap();
        assert_eq!(codes(&frame.rgba64le), [0, 0, 0, 65_280]);
        let [r, g, b, a] = codes(&frame.rgba64le[8..]);
        assert_eq!([g, b, a], [r, r, 65_280]);
        near(f64::from(r), (expected * 65_280.).round(), 0.);
        assert_eq!(&frame.rgba64le[8..16], &frame.rgba64le[16..24]);
        assert_eq!(codes(&frame.rgba64le[24..]), [65_280; 4]);
        assert_eq!(light.eetf_clipped_pixels, u64::from(lane == SdrFromHdr));
        assert_eq!(light.y_clamped_pixels, u64::from(lane == YoutubeHlg));
    }
}

#[test]
fn neutral_sdr_white_does_not_report_gamut_or_luma_loss() {
    let mut settings = hdr();
    let white = image(2, &[[4.0; 3]; 4]);
    for peak in [75, 100, 105, 203] {
        settings.outputs.insert(
            SdrFromHdr,
            OutputTarget {
                target_peak_nits: Some(peak),
                ..OutputTarget::new(SdrFromHdr)
            },
        );
        let (frame, light) = render_delivery(&white, &settings, SdrFromHdr).unwrap();
        let (pixels, trailing) = frame.rgba64le.as_chunks::<8>();
        assert!(trailing.is_empty() && !pixels.is_empty());
        assert!(pixels.iter().all(|pixel| codes(pixel) == [65_280; 4]));
        assert_eq!(light.gamut_compressed_pixels, 0, "{peak} nits");
        assert_eq!(light.y_clamped_pixels, 0, "{peak} nits");
        near(light.max_rgb_nits, f64::from(peak), 0.0001);
    }
}

#[test]
fn measured_light_after_rendering_counts_every_pixel_and_skips_padding() {
    let settings = hdr();
    let red = working([203., 0., 0.]);
    let green = working([0., 400., 0.]);
    let a = image(2, &[red; 4]);
    let b = image(2, &[green, [0.; 3], [0.; 3], [0.; 3]]);
    let mut dst = [0xab; 35];
    let first = render_delivery_into(&a, &settings, YoutubeHlg, &mut dst, 19).unwrap();
    let second = render_delivery_into(&b, &settings, YoutubeHlg, &mut dst, 19).unwrap();
    assert_eq!(&dst[16..19], &[0xab; 3]);
    assert_eq!(codes(&dst[19..]), [0, 0, 0, 65_280]);
    assert_eq!((first.pixels, second.pixels), (4, 4));
    near(first.max_rgb_nits, 203., 0.001);
    near(first.mean_max_rgb_nits, 203., 0.001);
    near(first.mean_luminance_nits, 53.3281, 0.001);
    near(second.max_rgb_nits, 400., 0.001);
    near(second.mean_max_rgb_nits, 100., 0.001);
    near(second.mean_luminance_nits, 67.8, 0.001);
    eprintln!("CC8 §9 A={first:?} B={second:?}");
}

#[test]
fn sdr_measures_luminance_in_the_destination_primaries_after_tone_mapping() {
    let src = image(1, &[working([203., 0., 0.])]);
    let (_, light) = render_delivery(&src, &hdr(), SdrFromHdr).unwrap();
    // Gamut fit preserves the luminance of the transformed 88.243641-nit red.
    let [r, g, b] = reference::apply_matrix(BT2020_TO_BT709_F64, [88.243_641, 0., 0.]).unwrap();
    near(
        light.mean_luminance_nits,
        0.2126 * r + 0.7152 * g + 0.0722 * b,
        0.001,
    );
    near(light.max_rgb_nits, 100., 0.001);
    assert_eq!(light.gamut_compressed_pixels, 1);
    assert_eq!(light.eetf_clipped_pixels, 0);
}

#[test]
fn saturated_hlg_measures_the_fitted_volume() {
    for (i, bound) in [800.283, 937.285, 624.466].into_iter().enumerate() {
        let mut display = [0.; 3];
        display[i] = 1000.;
        let (frame, light) =
            render_delivery(&image(1, &[working(display)]), &hdr(), YoutubeHlg).unwrap();
        near(light.max_rgb_nits, bound, 0.002);
        assert_eq!(codes(&frame.rgba64le)[i], 65_280);
        assert_eq!(light.gamut_compressed_pixels, 1);
    }
}

#[test]
fn validation_precedes_writes_even_for_the_last_pixel() {
    let mut src = image(2, &[[1.; 3]; 4]);
    let mut dst = [0xcc; 32];
    let settings = hdr();
    for (index, bad) in [
        (12, f32::NAN),
        (13, f32::INFINITY),
        (14, f32::NEG_INFINITY),
        (12, 65_505.),
        (13, -65_505.),
        (15, f32::NAN),
        (15, 1.1),
        (15, -0.1),
    ] {
        src.pixels[index] = bad;
        for result in [
            render_monitor(&src, &settings).map(|_| ()),
            render_delivery_into(&src, &settings, YoutubeHlg, &mut dst, 16).map(|_| ()),
            render_delivery_into(&src, &settings, SdrFromHdr, &mut dst, 16).map(|_| ()),
        ] {
            assert!(matches!(
                result,
                Err(MediaError::ColorContextInvalid {
                    reason: ColorFailureKind::NonFiniteSample,
                    ..
                })
            ));
        }
        src.pixels[index] = 1.;
    }
    for (len, stride) in [(32, 0), (32, 15), (31, 16), (32, usize::MAX)] {
        assert!(matches!(
            render_delivery_into(&src, &settings, YoutubeHlg, &mut dst[..len], stride),
            Err(MediaError::ColorContextInvalid { .. })
        ));
    }
    for (w, h) in [(0, 1), (1, 0), (u32::MAX, u32::MAX), (2, 1), (2, 3)] {
        src.width = w;
        src.height = h;
        assert!(render_monitor(&src, &settings).is_err());
        assert!(render_delivery_into(&src, &settings, SdrFromHdr, &mut dst, 16).is_err());
        assert!(render_delivery(&src, &settings, YoutubeHlg).is_err());
    }
    assert_eq!(dst, [0xcc; 32]);
}

#[test]
fn inspection_and_delivery_are_independent() {
    let mut settings = hdr();
    let src = image(1, &[[1.; 3]]);
    let normal = render_monitor(&src, &settings).unwrap();
    let delivered = render_delivery(&src, &settings, SdrFromHdr).unwrap();
    settings.preview.tone_intent = VersionedIntent::new(IntentId::HardClipInspect);
    assert_eq!(*render_monitor(&src, &settings).unwrap().rgba, [255; 4]);
    assert_eq!(
        render_delivery(&src, &settings, SdrFromHdr).unwrap(),
        delivered
    );
    assert!(render_delivery(&src, &settings, PreviewSdr).is_err());
    settings.preview.target_peak_nits = Some(0);
    assert!(render_monitor(&src, &settings).is_err());
    assert_eq!(
        render_delivery(&src, &settings, SdrFromHdr).unwrap(),
        delivered
    );
    settings.preview = OutputTarget::default();
    settings.outputs.insert(
        SdrFromHdr,
        OutputTarget {
            target_peak_nits: Some(200),
            ..OutputTarget::new(SdrFromHdr)
        },
    );
    assert_eq!(render_monitor(&src, &settings).unwrap(), normal);
    assert_ne!(
        render_delivery(&src, &settings, SdrFromHdr).unwrap(),
        delivered
    );
    let patch = image(1, &[[1., 0., 0.]]);
    let fitted = render_monitor(&patch, &settings).unwrap();
    settings.preview.gamut_intent = VersionedIntent::new(IntentId::HardClipInspect);
    assert_eq!(
        *render_monitor(&patch, &settings).unwrap().rgba,
        [255, 0, 0, 255]
    );
    assert_ne!(render_monitor(&patch, &settings).unwrap(), fitted);
}

#[test]
fn invalid_reference_lane_and_intents_keep_the_core_field() {
    let src = image(1, &[[1.; 3]]);
    let mut dst = [0xcc; 8];
    let mut settings = hdr();
    for (field, target) in [
        ("lane", OutputTarget::new(SdrFromHdr)),
        (
            "target_peak_nits",
            OutputTarget {
                target_peak_nits: Some(399),
                ..OutputTarget::new(YoutubeHlg)
            },
        ),
        (
            "tone_intent",
            OutputTarget {
                tone_intent: VersionedIntent::new(IntentId::HardClipInspect),
                ..OutputTarget::new(YoutubeHlg)
            },
        ),
        (
            "gamut_intent",
            OutputTarget {
                gamut_intent: VersionedIntent::new(IntentId::None),
                ..OutputTarget::new(YoutubeHlg)
            },
        ),
    ] {
        settings.outputs.insert(YoutubeHlg, target);
        assert!(
            matches!(render_delivery_into(&src, &settings, YoutubeHlg, &mut dst, 8),
            Err(MediaError::ColorContextInvalid { field: f, reason: ColorFailureKind::Settings, .. }) if f == field)
        );
        render_monitor(&src, &settings).unwrap();
    }
    assert_eq!(dst, [0xcc; 8]);
    settings.working_reference.peak_nits = 10_001;
    assert!(matches!(
        render_monitor(&src, &settings),
        Err(MediaError::ColorContextInvalid {
            field: "peak_nits",
            ..
        })
    ));
    assert!(render_monitor(&src, &ColorManagement::default()).is_err());
    assert!(render_delivery(&src, &ColorManagement::default(), SdrFromHdr).is_err());
}

#[test]
fn sdr_eetf_rolloff_and_source_ceiling() {
    for (ceiling, expected) in [
        (None, [88.243_641, 100., 100.]),
        (Some(10_000), [63.306_209, 91.070_396, 99.437_356]),
    ] {
        let mut settings = hdr();
        let mut target = OutputTarget::new(SdrFromHdr);
        target.tone_intent.params = IntentParams::Eetf {
            source_ceiling_nits: ceiling,
        };
        settings.outputs.insert(SdrFromHdr, target);
        for (nits, want) in [203., 1000., 4000.].into_iter().zip(expected) {
            let src = image(1, &[working([nits; 3])]);
            let (_, light) = render_delivery(&src, &settings, SdrFromHdr).unwrap();
            near(light.max_rgb_nits, want, 0.001);
            near(light.mean_luminance_nits, want, 0.001);
            if nits > 1000. {
                assert_eq!(light.eetf_clipped_pixels, u64::from(ceiling.is_none()));
            }
        }
    }
}

#[test]
fn full_frame_mean_preserves_one_bright_pixel() {
    let (width, height) = (640, 360);
    let mut src = LinearRgbaImage {
        width,
        height,
        pixels: [0., 0., 0., 1.].repeat((width * height) as usize),
    };
    let last = src.pixels.len() - 4;
    src.pixels[last..last + 3].copy_from_slice(&working([400., 0., 0.]));
    let (frame, light) = render_delivery(&src, &hdr(), YoutubeHlg).unwrap();
    assert_eq!((frame.width, frame.height), (width, height));
    assert_eq!(frame.rgba64le.len(), 640 * 360 * 8);
    assert_eq!(light.pixels, 640 * 360);
    near(light.max_rgb_nits, 400., 0.001);
    near(light.mean_max_rgb_nits, 400. / 230_400., 1e-8);
    near(light.mean_luminance_nits, 105.08 / 230_400., 1e-8);
    eprintln!("single red on black {light:?}");
}

fn reference_signal(
    rgb: [f32; 3],
    lane: DeliveryLane,
    white: f64,
    peak: f64,
    target: f64,
) -> [f64; 3] {
    let gamma = reference::hlg_gamma(peak).unwrap();
    let sw = reference::s_white(white, peak, gamma).unwrap();
    let display = reference::scene_to_display(rgb.map(|w| f64::from(w) * sw), peak, gamma).unwrap();
    let toned = display.map(|d| reference::eetf_to_target(d, peak, target).unwrap().value);
    if lane == YoutubeHlg {
        return reference::hlg_output(toned, target, reference::hlg_gamma(target).unwrap())
            .unwrap()
            .signal;
    }
    let rgb = reference::apply_matrix(BT2020_TO_BT709_F64, toned).unwrap();
    let fit = reference::gamut_compress(
        rgb,
        CompressDest::Sdr {
            target_peak: target,
        },
    )
    .unwrap();
    fit.value.map(|d| {
        let x = (d / target).clamp(0., 1.);
        match lane {
            PreviewSdr if x <= 0.003_130_8 => x * 12.92,
            PreviewSdr => x.powf(1. / 2.4) * 1.055 - 0.055,
            _ => x.powf(1. / 2.4),
        }
    })
}

#[test]
fn reference_sweep_includes_transfer_seams_signed_colours_and_distinct_peaks() {
    let mut patches: Vec<_> = (0..=1024_u16).map(|i| [f32::from(i) / 128.; 3]).collect();
    for nits in [0.313_08, 1000. * (1. / 12_f64).powf(1.2)] {
        for i in -100..=100 {
            patches.push(working([nits * (1. + f64::from(i) * 0.0001); 3]));
        }
    }
    patches.extend([
        [-0.25, 0.75, 0.1],
        [-0.001, 1., 1.],
        [-0.1; 3],
        [0.18; 3],
        [0.3, 1., 2.],
        [4., 0., 0.],
        [0., 4., 0.],
        [0., 0., 4.],
        [1.8, 0., 1.2],
        [0.001, 0.1, 3.],
    ]);
    let src = image(u32::try_from(patches.len()).unwrap(), &patches);
    for (white, peak, hlg, sdr) in [
        (203, 1000, 1000, 100),
        (100, 10_000, 400, 80),
        (400, 400, 2000, 200),
    ] {
        let mut settings = hdr();
        settings.working_reference.reference_white_nits = white;
        settings.working_reference.peak_nits = peak;
        settings.preview.target_peak_nits = Some(sdr);
        let monitor = render_monitor(&src, &settings).unwrap();
        assert!(
            monitor.rgba[..1025 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .is_sorted()
        );
        for (lane, target) in [(YoutubeHlg, hlg), (SdrFromHdr, sdr)] {
            settings.outputs.insert(
                lane,
                OutputTarget {
                    target_peak_nits: Some(target),
                    ..OutputTarget::new(lane)
                },
            );
            let (frame, light) = render_delivery(&src, &settings, lane).unwrap();
            assert!(light.gamut_compressed_pixels > 0);
            assert!(light.y_clamped_pixels > 0);
            let (span, tolerance) = if lane == YoutubeHlg {
                (876., 2.)
            } else {
                (219., 1.)
            };
            let mut max_error = 0_f64;
            let mut sum = 0.;
            for (i, &rgb) in patches.iter().enumerate() {
                let expected =
                    reference_signal(rgb, lane, white.into(), peak.into(), target.into());
                let got = codes(&frame.rgba64le[i * 8..]);
                assert_eq!(got[3], 65_280);
                for channel in 0..3 {
                    let encoded = f64::from(got[channel]) / 65_280.;
                    let error =
                        ((encoded * span).round() - (expected[channel] * span).round()).abs();
                    assert!(
                        error <= tolerance,
                        "{lane:?} {white}/{peak}→{target} {rgb:?} {channel} error {error}"
                    );
                    max_error = max_error.max(error);
                    sum += error;
                }
                if lane == SdrFromHdr {
                    let expected =
                        reference_signal(rgb, PreviewSdr, white.into(), peak.into(), sdr.into());
                    for (c, signal) in expected.into_iter().enumerate() {
                        near(
                            f64::from(monitor.rgba[i * 4 + c]),
                            (signal * 255.).round(),
                            1.,
                        );
                    }
                }
            }
            let mean = sum / (f64::from(src.width) * 3.);
            assert!(mean <= 0.5);
            eprintln!(
                "{lane:?} white={white} peak={peak} target={target} patches={} code error max={max_error} mean={mean}",
                src.width
            );
        }
    }
}

#[test]
fn transparent_output_keeps_coverage_and_the_light_of_an_uncovered_glow() {
    let settings = hdr();
    let white = reference::eetf_to_target(203., 1000., 100.).unwrap().value / 100.;
    let mut layer = image(3, &[[0.; 3], [0.25; 3], [1.; 3]]);
    layer.pixels[3] = 0.;
    layer.pixels[7] = 0.25;
    map_transparent_layer(&mut layer, false, &settings).unwrap();
    for (index, coverage) in [0., 0.25, 1.].into_iter().enumerate() {
        let rgba = &layer.pixels[index * 4..][..4];
        near(f64::from(rgba[3]), coverage, 0.);
        for &v in &rgba[..3] {
            near(f64::from(v), coverage * white, 0.000_01);
        }
    }
    let mut halo = image(1, &[[1.; 3]]);
    halo.pixels[3] = 0.;
    map_transparent_layer(&mut halo, true, &settings).unwrap();
    near(f64::from(halo.pixels[3]), 0., 0.);
    for &component in &halo.pixels[..3] {
        near(f64::from(component), white, 0.000_01);
    }
}
