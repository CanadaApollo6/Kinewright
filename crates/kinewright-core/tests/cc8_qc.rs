use kinewright_core::{
    ClipId, ColorContext, ColorMatrix, ColorQcCheck, ColorQcRequest, DeliveryEncodeDepth,
    DeliveryEncodeDepth::{Eight, Ten},
    DeliveryLane::{self, PreviewSdr, SdrFromHdr, YoutubeHlg},
    EffectId, HDR_WORKING_PROOF_ENCODING, IntentParams, LinearRgbaImage, MatteRegionDescription,
    MatteRegionScope, MonitorProofMetadata, NormalizedRoi, OutputTarget, ProgrammeLight, RgbaImage,
    WORKING_PROOF_ENCODING, WORKING_PROOF_STAGE, WorkingProof, WorkingProofMetadata,
    YCbCrLegalSource, bt709_limited_ycbcr,
    hdr_qc::{self, Error, Report, Request, bt2020_ncl_limited_ycbcr},
    measure_color_qc,
};

fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} vs {expected} ±{tolerance}"
    );
}

#[test]
fn ncl_uses_bt2020_primaries_and_preserves_exact_legal_faces() {
    for (rgb, expected) in [
        ([1., 0., 0.], [294.125_2, 386.891_463_803_55, 960.]),
        (
            [0., 1., 0.],
            [657.928, 189.108_536_196_45, 100.032_008_680_32],
        ),
        ([0., 0., 1.], [115.946_8, 960., 475.967_991_319_68]),
    ] {
        for (depth, divisor) in [(Eight, 4.), (Ten, 1.)] {
            let codes = bt2020_ncl_limited_ycbcr(rgb, depth);
            for (code, want) in codes.into_iter().zip(expected) {
                near(code, want / divisor, 1e-10);
            }
            let wrong = bt709_limited_ycbcr(rgb, depth.bits());
            assert!((wrong[0] - codes[0]).abs() > 2.);
        }
    }
    for (rgb, plane, code) in [
        ([0.; 3], 0, 64.),
        ([1.; 3], 0, 940.),
        ([1., 1., 0.], 1, 64.),
        ([0., 1., 1.], 2, 64.),
        ([0., 0., 1.], 1, 960.),
        ([1., 0., 0.], 2, 960.),
        ([1.25, 0., 0.], 2, 1072.),
    ] {
        near(bt2020_ncl_limited_ycbcr(rgb, Ten)[plane], code, 0.);
    }
}

// For a single primary of luminance weight k and display value L, CC8 §2
// gives working = (L / 203)^(5/6) * k^(-1/6) at the project defaults.
const RED_203: [f32; 4] = [1.249_558_7, 0., 0., 1.];
const GREEN_400: [f32; 4] = [0., 1.877_579_6, 0., 1.];
const BLACK: [f32; 4] = [0., 0., 0., 1.];

fn proof(width: u32, pixels: &[[f32; 4]]) -> WorkingProof {
    let height = u32::try_from(pixels.len()).unwrap() / width;
    WorkingProof {
        image: LinearRgbaImage {
            width,
            height,
            pixels: pixels.iter().flatten().copied().collect(),
        },
        metadata: WorkingProofMetadata {
            render: MonitorProofMetadata::test_double(),
            stage: WORKING_PROOF_STAGE.to_owned(),
            encoding: HDR_WORKING_PROOF_ENCODING.to_owned(),
            raster_aspect_millionths: (i64::from(width) * 1_000_000 + i64::from(height) / 2)
                / i64::from(height),
        },
    }
}

fn measure(pixels: &[[f32; 4]], lane: DeliveryLane, depth: DeliveryEncodeDepth) -> Report {
    hdr_qc::measure(
        &proof(u32::try_from(pixels.len()).unwrap(), pixels),
        &ColorContext::hdr_rec2020(),
        &Request::new(lane, depth, 13),
    )
    .unwrap()
}

#[test]
fn frame_light_keeps_max_rgb_and_luminance_separate_and_never_certifies_a_programme() {
    let red = measure(&[RED_203; 4], YoutubeHlg, Ten);
    let green = measure(&[GREEN_400, BLACK, BLACK, [0.; 4]], YoutubeHlg, Ten);
    for (report, max, mean, luminance) in [(&red, 203., 203., 53.328_1), (&green, 400., 100., 67.8)]
    {
        let light = &report.light_estimate;
        assert_eq!(light.pixel_count, 4);
        near(light.max_rgb_nits, max, 0.001);
        near(light.mean_max_rgb_nits, mean, 0.001);
        near(light.mean_luminance_nits, luminance, 0.001);
        assert_eq!(report.project_frame, 13);
        assert_eq!(report.skin_withheld_reason, "skin_sdr_only");
        let data = serde_json::to_value(report).unwrap();
        assert!(data.get("skin").is_none());
        let estimate = &data["light_estimate"];
        assert_eq!(estimate["stage"], "rendered_display_before_signal_encoding");
        assert!(serde_json::from_value::<ProgrammeLight>(estimate.clone()).is_err());
        for field in ["max_cll_nits", "max_fall_nits", "complete"] {
            assert!(estimate.get(field).is_none());
        }
    }
    assert_eq!(green.region.transparent_pixel_count, 1);
    // HLG R' = 0.79320006. Substitution of the 709 weights changes Y' by 35 codes.
    let codes = red.predicted_ycbcr;
    assert_eq!(red.matrix, ColorMatrix::Bt2020Ncl);
    assert_eq!(codes.source, YCbCrLegalSource::Predicted);
    assert_eq!(codes.bit_depth, 10);
    assert_eq!(codes.luma.minimum_code_hundredths, 24_654);
    assert_eq!(codes.cb.minimum_code_hundredths, 41_276);
    assert_eq!(codes.cr.minimum_code_hundredths, 86_735);
    assert_eq!(green.predicted_ycbcr.luma.maximum_code_hundredths, 58_106);
    assert_eq!(green.predicted_ycbcr.luma.minimum_code_hundredths, 6_400);
}

#[test]
fn sdr_predicts_the_fitted_signal_but_finds_wide_colours_before_the_fit() {
    let report = measure(&[RED_203], SdrFromHdr, Eight);
    assert_eq!(report.matrix, ColorMatrix::Bt709);
    assert_eq!(report.working_gamut.out_of_gamut_pixel_count, 0);
    assert_eq!(report.output_gamut.out_of_gamut_pixel_count, 1);
    assert!(report.working_gamut.definition.contains("Rec.2020"));
    assert!(report.output_gamut.definition.contains("Rec.709"));
    assert_eq!(report.gamut_compressed_pixels, 1);
    assert_eq!(report.eetf_clipped_pixels, 0);
    near(report.light_estimate.max_rgb_nits, 100., 0.001);
    // Tone-map 203 to 88.243641 before multiplying by the red column of
    // the Rec.2020 to Rec.709 matrix. The fit preserves destination luma.
    let luma = 88.243_641 * (0.2126 * 1.660_491 - 0.7152 * 0.124_550_48 - 0.0722 * 0.018_150_76);
    near(report.light_estimate.mean_luminance_nits, luma, 0.001);
    let codes = report.predicted_ycbcr;
    assert_eq!(codes.source, YCbCrLegalSource::Predicted);
    assert_eq!(codes.bit_depth, 8);
    // The fitted SDR primary is [100, 1.896566, 7.744148] nits.
    assert_eq!(codes.luma.minimum_code_hundredths, 9_802);
    assert_eq!(codes.cb.minimum_code_hundredths, 12_436);
    assert_eq!(codes.cr.minimum_code_hundredths, 21_697);
    assert_eq!(report.output_gamut.minimum_linear_millionths, -109_908);
    assert_eq!(report.output_gamut.maximum_desaturation_millionths, 321_685);
    assert_eq!(codes.luma.below_count + codes.luma.above_count, 0);
    assert_eq!(codes.cb.below_count + codes.cb.above_count, 0);
    assert_eq!(codes.cr.below_count + codes.cr.above_count, 0);
    let neutral = measure(&[[1.; 4]], SdrFromHdr, Ten);
    near(neutral.light_estimate.max_rgb_nits, 88.243_641, 0.001);
    assert_eq!(neutral.predicted_ycbcr.luma.maximum_code_hundredths, 89_552);
    assert_eq!(neutral.predicted_ycbcr.cb.maximum_code_hundredths, 51_200);
}

#[test]
fn a_bright_primary_can_need_volume_compression_inside_the_triangle() {
    for (channel, working, max) in [
        (0, 4.718_927_4, 800.283),
        (1, 4.029_165, 937.285),
        (2, 6.047_523, 624.466),
    ] {
        let mut pixel = BLACK;
        pixel[channel] = working;
        let report = measure(&[pixel], YoutubeHlg, Ten);
        assert_eq!(report.working_gamut.out_of_gamut_pixel_count, 0);
        assert_eq!(report.output_gamut.out_of_gamut_pixel_count, 0);
        assert!(report.output_gamut.definition.contains("Rec.2020"));
        assert_eq!(report.gamut_compressed_pixels, 1);
        near(report.light_estimate.max_rgb_nits, max, 0.002);
    }
}

#[test]
fn signed_highlights_keep_the_working_and_destination_luma_tests_distinct() {
    let report = measure(
        &[[1., -0.25, 0., 1.], [-1., -1., -1., 1.], BLACK],
        YoutubeHlg,
        Ten,
    );
    let working = report.working_gamut;
    assert_eq!(working.out_of_gamut_pixel_count, 2);
    assert_eq!(working.out_of_gamut_basis_points, 6666);
    assert_eq!(working.below_black_pixel_count, 1);
    assert_eq!(working.minimum_linear_millionths, -1_000_000);
    // Y = .2627 - .25 * .678 = .0932 for the first working pixel.
    assert_eq!(working.maximum_desaturation_millionths, 728_438);
    // Signed rendering scales negative light by P, and the positive red
    // by P * Y_s^0.2. Here the result has negative luminance.
    assert_eq!(report.output_gamut.below_black_pixel_count, 2);
    assert_eq!(report.y_clamped_pixels, 2);
    near(report.light_estimate.max_rgb_nits, 0., 0.);
    assert_eq!(report.predicted_ycbcr.luma.maximum_code_hundredths, 6_400);
}

#[test]
fn signed_chromatic_light_is_fitted_without_an_early_clamp_or_alpha_weight() {
    // At project gamma 1.2 the positive gain is 203 * 0.55505^0.2.
    // Signed display RGB [360.90463, -66.19930, 90.22616] fits at t = 0.4550432.
    let report = measure(&[[2., -0.25, 0.5, 0.5]], YoutubeHlg, Ten);
    assert_eq!(report.output_gamut.minimum_linear_millionths, -66_199);
    assert_eq!(report.output_gamut.maximum_desaturation_millionths, 544_957);
    assert_eq!(report.gamut_compressed_pixels, 1);
    assert_eq!(report.y_clamped_pixels, 0);
    near(report.light_estimate.max_rgb_nits, 194.350_744, 0.001);
    near(report.light_estimate.mean_luminance_nits, 55.276_935, 0.001);
}

#[test]
fn target_peak_and_source_ceiling_control_tone_fit_and_encoding() {
    let mut context = ColorContext::hdr_rec2020();
    let picture = proof(1, &[[1.; 4]]);
    for peak in [75, 100, 105, 203] {
        context.management.outputs.insert(
            SdrFromHdr,
            OutputTarget {
                target_peak_nits: Some(peak),
                ..OutputTarget::new(SdrFromHdr)
            },
        );
        let request = Request::new(SdrFromHdr, Eight, 0);
        let white = hdr_qc::measure(&proof(1, &[[4., 4., 4., 1.]]), &context, &request).unwrap();
        near(white.light_estimate.max_rgb_nits, f64::from(peak), 0.);
        assert_eq!(white.predicted_ycbcr.luma.maximum_code_hundredths, 23_500);
        assert_eq!(white.eetf_clipped_pixels, 1);
        assert_eq!(white.gamut_compressed_pixels, 0);
        assert_eq!(white.y_clamped_pixels, 0);
    }
    let mut sdr = OutputTarget::new(SdrFromHdr);
    sdr.tone_intent.params = IntentParams::Eetf {
        source_ceiling_nits: Some(10_000),
    };
    context.management.outputs.insert(SdrFromHdr, sdr);
    let wide = hdr_qc::measure(&picture, &context, &Request::new(SdrFromHdr, Eight, 0)).unwrap();
    near(wide.light_estimate.max_rgb_nits, 63.306_209, 0.001);
    context.management.outputs.insert(
        YoutubeHlg,
        OutputTarget {
            target_peak_nits: Some(4000),
            ..OutputTarget::new(YoutubeHlg)
        },
    );
    let hlg = hdr_qc::measure(&picture, &context, &Request::new(YoutubeHlg, Ten, 0)).unwrap();
    assert_eq!(hlg.target.target_peak_nits, Some(4000));
    near(hlg.light_estimate.mean_max_rgb_nits, 203., 0.001);
    // HLG signal uses the 4000-nit target gamma while scene rendering stays at 1000.
    let scene = (203_f64 / 4000.).powf(1. / 1.481_185);
    let signal = 0.178_832_77 * (12. * scene - 0.284_668_92).ln() + 0.559_910_73;
    near(
        f64::from(i32::try_from(hlg.predicted_ycbcr.luma.maximum_code_hundredths).unwrap()),
        (64. + 876. * signal) * 100.,
        1.,
    );
}

#[test]
fn custom_reference_scales_scene_light_before_the_output_transform() {
    let mut context = ColorContext::hdr_rec2020();
    let reference = &mut context.management.working_reference;
    reference.reference_white_nits = 400;
    reference.peak_nits = 4000;
    let request = Request::new(YoutubeHlg, Ten, 0);
    let raster = proof(2, &[[1.; 4], [2., 2., 2., 1.]]);
    let report = hdr_qc::measure(&raster, &context, &request).unwrap();
    let highlight = 400. * 2_f64.powf(1.481_185);
    near(report.light_estimate.max_rgb_nits, highlight, 0.001);
    near(
        report.light_estimate.mean_luminance_nits,
        f64::midpoint(400., highlight),
        0.001,
    );
    assert_eq!(report.target.target_peak_nits, Some(4000));
    assert_eq!(
        report.working_reference,
        context.management.working_reference
    );
}

fn matte() -> MatteRegionScope {
    MatteRegionScope {
        description: MatteRegionDescription::new(ClipId(3), EffectId(7), 3),
        coverage: RgbaImage {
            width: 2,
            height: 2,
            pixels: [255, 0, 1, 255]
                .into_iter()
                .flat_map(|c| [c, c, c, 255])
                .collect(),
        },
    }
}

#[test]
fn roi_intersects_positive_matte_coverage_without_weighting_the_samples() {
    let context = ColorContext::hdr_rec2020();
    let raster = proof(2, &[[4., 4., 4., 1.], GREEN_400, RED_203, BLACK]);
    let mask = matte();
    let mut request = Request::new(YoutubeHlg, Ten, 0);
    request.roi = Some(NormalizedRoi::new(0, 5000, 10_000, 5000));
    request.matte_region = Some(&mask);
    let report = hdr_qc::measure(&raster, &context, &request).unwrap();
    assert_eq!(report.region.matte_region, Some(mask.description.clone()));
    assert_eq!(report.region.region_pixel_count, 2);
    assert_eq!(report.light_estimate.pixel_count, 2);
    near(report.light_estimate.mean_max_rgb_nits, 101.5, 0.001);
    assert_eq!(report.predicted_ycbcr.luma.maximum_code_hundredths, 24_654);
    request.roi = Some(NormalizedRoi::new(5000, 0, 5000, 10_000));
    let one = hdr_qc::measure(&raster, &context, &request).unwrap();
    assert_eq!(one.light_estimate.pixel_count, 1);
    near(one.light_estimate.max_rgb_nits, 0., 0.);
    request.roi = Some(NormalizedRoi::new(5000, 0, 5000, 5000));
    assert_eq!(
        hdr_qc::measure(&raster, &context, &request),
        Err(Error::EmptyPopulation)
    );
}

#[test]
fn invalid_settings_and_malformed_proofs_never_return_partial_evidence() {
    let raster = proof(2, &[BLACK; 4]);
    let context = ColorContext::hdr_rec2020();
    let mut request = Request::new(YoutubeHlg, Ten, 0);
    let refused = |proof: &WorkingProof, context: &ColorContext, request: &Request<'_>| {
        hdr_qc::measure(proof, context, request)
            .unwrap_err()
            .field()
    };
    assert_eq!(
        refused(&raster, &ColorContext::sdr_rec709(), &request),
        "working_space"
    );
    let mut bad_context = context.clone();
    bad_context
        .management
        .working_reference
        .reference_white_nits = 0;
    assert_eq!(
        refused(&raster, &bad_context, &request),
        "reference_white_nits"
    );
    bad_context = context.clone();
    bad_context.management.outputs.insert(
        YoutubeHlg,
        OutputTarget {
            target_peak_nits: Some(399),
            ..OutputTarget::new(YoutubeHlg)
        },
    );
    assert_eq!(refused(&raster, &bad_context, &request), "target_peak_nits");
    assert_eq!(
        refused(&raster, &context, &Request::new(PreviewSdr, Ten, 0)),
        "lane"
    );
    assert_eq!(
        refused(&raster, &context, &Request::new(YoutubeHlg, Eight, 0)),
        "delivery_bit_depth"
    );
    assert_eq!(
        refused(&raster, &context, &Request::new(SdrFromHdr, Ten, -1)),
        "project_frame"
    );

    let mut bad = raster.clone();
    bad.metadata.stage = "monitoring_post_composite".into();
    assert_eq!(refused(&bad, &context, &request), "stage");
    bad = raster.clone();
    bad.metadata.encoding = WORKING_PROOF_ENCODING.into();
    assert_eq!(refused(&bad, &context, &request), "encoding");
    bad = raster.clone();
    bad.metadata.render.full_resolution = false;
    assert_eq!(refused(&bad, &context, &request), "full_resolution");
    bad = raster.clone();
    bad.metadata.raster_aspect_millionths = 1;
    assert_eq!(
        refused(&bad, &context, &request),
        "raster_aspect_millionths"
    );
    bad = raster.clone();
    bad.image.pixels.pop();
    assert_eq!(refused(&bad, &context, &request), "pixels");
    bad.image.width = u32::MAX;
    bad.image.height = u32::MAX;
    assert_eq!(refused(&bad, &context, &request), "pixels");

    request.roi = Some(NormalizedRoi::new(0, 0, 0, 10_000));
    assert_eq!(refused(&raster, &context, &request), "roi");
    request.roi = None;
    let bad_matte = |mask: &MatteRegionScope| {
        refused(
            &raster,
            &context,
            &Request {
                matte_region: Some(mask),
                ..request
            },
        )
    };
    let mut mask = matte();
    mask.description.covered_pixel_count = 4;
    assert_eq!(bad_matte(&mask), "matte_region");
    mask = matte();
    mask.coverage.pixels[1] = 10;
    assert_eq!(bad_matte(&mask), "coverage");
    mask = matte();
    mask.coverage.width = 1;
    assert_eq!(bad_matte(&mask), "coverage");
}

#[test]
fn the_full_proof_must_be_finite_even_outside_the_requested_roi() {
    let mut request = Request::new(SdrFromHdr, Eight, 0);
    request.roi = Some(NormalizedRoi::new(0, 0, 5000, 10_000));
    let context = ColorContext::hdr_rec2020();
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for index in 4..8 {
            let mut raster = proof(2, &[BLACK; 2]);
            raster.image.pixels[index] = value;
            let error = hdr_qc::measure(&raster, &context, &request).unwrap_err();
            assert_eq!(error.code(), "color_qc_non_finite_sample");
        }
    }
    for (index, value) in [(4, -65_505.), (5, 65_505.), (7, -0.01), (7, 1.1)] {
        let mut raster = proof(2, &[BLACK; 2]);
        raster.image.pixels[index] = value;
        assert!(hdr_qc::measure(&raster, &context, &request).is_err());
    }
}

#[test]
fn original_sdr_qc_still_reports_the_legacy_codes_and_skin_statistics() {
    let mut raster = proof(2, &[BLACK, [1., 0., 0., 1.]]);
    raster.metadata.encoding = WORKING_PROOF_ENCODING.to_owned();
    let request = ColorQcRequest {
        checks: vec![ColorQcCheck::Skin],
        ..ColorQcRequest::default()
    };
    let report = measure_color_qc(&raster, &request).unwrap();
    assert_eq!(
        report.range.predicted_ycbcr.luma.maximum_code_hundredths,
        6256
    );
    assert_eq!(report.gamut.out_of_gamut_pixel_count, 0);
    assert_eq!(report.skin.unwrap().considered_pixel_count, 1);
}
