use kinewright_core::{
    ClipId, ColorContext, EffectId, HDR_WORKING_PROOF_ENCODING, LinearRgbaImage,
    MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_SCALE, MATTE_SCOPE_THRESHOLD, MatteProof,
    MatteProofMetadata, MonitorProofMetadata, NormalizedRoi, PixelRoi, RgbaImage,
    WORKING_PROOF_ENCODING, WORKING_PROOF_STAGE, WorkingProof, WorkingProofMetadata, WorkingSpace,
    hdr_scopes::{
        Accumulator, Error, Evidence, Request, bin_for_nits, compare, measure, row_for_nits,
        scope_comparable,
    },
    reference,
};

fn request() -> Request {
    Request::new(ColorContext::hdr_rec2020().management.working_reference)
}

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

#[test]
fn every_log_edge_belongs_to_the_higher_bin() {
    assert_eq!(bin_for_nits(-f64::MIN_POSITIVE).unwrap(), None);
    assert_eq!(bin_for_nits(-0.0).unwrap(), Some(0));
    for i in 0..=255u16 {
        let edge = 0.01 * 1_200_000_f64.powf(f64::from(i) / 255.0);
        let below = usize::from(i);
        assert_eq!(bin_for_nits(edge.next_down()).unwrap(), Some(below));
        assert_eq!(bin_for_nits(edge).unwrap(), Some(below + 1));
        assert_eq!(bin_for_nits(edge.next_up()).unwrap(), Some(below + 1));
        assert_eq!(row_for_nits(edge).unwrap(), 255 - below);
    }
    assert_eq!(bin_for_nits(12_000.0).unwrap(), Some(256));
    assert_eq!(bin_for_nits(f64::MAX).unwrap(), Some(256));
    assert_eq!(row_for_nits(-0.01).unwrap(), 257);
    assert_eq!(row_for_nits(0.0).unwrap(), 256);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(bin_for_nits(bad).is_err());
        assert!(row_for_nits(bad).is_err());
    }
}

#[test]
fn display_nit_ticks_and_measured_columns_have_the_same_log_axis() {
    for (nits, row) in [
        (1.0, 172),
        (10.0, 130),
        (100.0, 88),
        (203.0, 75),
        (1000.0, 46),
        (10_000.0, 4),
    ] {
        assert_eq!(row_for_nits(nits).unwrap(), row);
    }
    let mut req = request();
    req.columns = Some(2);
    let raster = proof(
        2,
        &[
            [1.0; 4],
            [4.0, 4.0, 4.0, 1.0],
            [1.0; 4],
            [4.0, 4.0, 4.0, 0.0],
        ],
    );
    let result = measure(&req, 2, &raster, None).unwrap();
    scope_comparable(&result, &result).unwrap();
    // White is 203 nits. Four times scene white renders at 1071.44 nits.
    let grids = result.grids.unwrap();
    for density in [
        &grids.waveform.density,
        &grids.parade.red.density,
        &grids.parade.green.density,
        &grids.parade.blue.density,
    ] {
        assert_eq!(density[75 * 2], 2);
        assert_eq!(density[45 * 2 + 1], 1);
        assert_eq!(density.iter().sum::<u64>(), 3);
    }
}

#[test]
fn scene_to_display_precedes_luminance_and_preserves_overflow_and_signed_light() {
    let samples = [
        [-0.5, 0.0, 0.0, 1.0],
        [0.5, -0.125, 3.0, 0.01],
        [1.0, 1.0, 1.0, 1.0],
        [4.0, 4.0, 4.0, 1.0],
        [64.0, 64.0, 64.0, 1.0],
        [200.0, 100.0, 100.0, 0.0],
    ];
    let result = measure(&request(), 12, &proof(3, &samples), None).unwrap();
    assert_eq!(result.metadata.stage, "post_grade_scene_float");
    assert_eq!(result.metadata.units, "nits");
    assert_eq!(result.metadata.visible_pixel_count, 5);
    assert_eq!(result.metadata.transparent_pixel_count, 1);
    assert_eq!(result.metadata.project_frames, [12]);
    assert_eq!(result.histograms.bins, 257);
    assert!(result.grids.is_none());

    let gamma = reference::hlg_gamma(1000.0).unwrap();
    let white = reference::s_white(203.0, 1000.0, gamma).unwrap();
    let rendered = samples[..5]
        .iter()
        .map(|&[r, g, b, _]| {
            let [r, g, b] =
                reference::scene_to_display([r, g, b].map(|v| f64::from(v) * white), 1000.0, gamma)
                    .unwrap();
            [r, g, b, 0.2627 * r + 0.6780 * g + 0.0593 * b]
        })
        .collect::<Vec<_>>();
    let histograms = &result.histograms;
    let statistics = &result.statistics;
    for (channel, (hist, stats)) in [
        (&histograms.red, statistics.red),
        (&histograms.green, statistics.green),
        (&histograms.blue, statistics.blue),
        (&histograms.luma, statistics.luma),
    ]
    .into_iter()
    .enumerate()
    {
        let mut values = rendered
            .iter()
            .map(|pixel| pixel[channel])
            .collect::<Vec<_>>();
        values.sort_by(f64::total_cmp);
        assert!((stats.min_nits - values[0]).abs() < 0.001);
        assert!((stats.mean_nits - values.iter().sum::<f64>() / 5.0).abs() < 0.01);
        assert!((stats.max_nits - values[4]).abs() < 0.05);
        let mut expected = vec![0u64; 257];
        let mut negative = 0;
        for value in values {
            if value < 0.0 {
                negative += 1;
            } else {
                let bin = (0..=255)
                    .filter(|&i| 0.01 * 1_200_000_f64.powf(f64::from(i) / 255.0) <= value)
                    .count();
                expected[bin] += 1;
            }
        }
        assert_eq!(stats.negative_count, negative);
        assert_eq!(*hist, expected);
        assert_eq!(hist[256], 1);
    }
}

fn matte(codes: &[u8]) -> MatteProof {
    let width = u32::try_from(codes.len()).unwrap();
    MatteProof {
        coverage: RgbaImage {
            width,
            height: 1,
            pixels: codes.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        },
        metadata: MatteProofMetadata {
            render: MonitorProofMetadata::test_double(),
            clip: ClipId(3),
            effect: EffectId(9),
            node_kind: "color_wheels".to_owned(),
            coverage_encoding: MATTE_COVERAGE_ENCODING.to_owned(),
            coverage_scale: MATTE_COVERAGE_SCALE,
            raster_aspect_millionths: i64::from(width) * 1_000_000,
            matte_enabled: true,
            window_count: 1,
            qualifier_enabled: false,
        },
    }
}

#[test]
fn matte_replaces_alpha_and_roi_offsets_the_waveform_and_parade() {
    let raster = proof(
        5,
        &[
            [20.0, 20.0, 20.0, 1.0],
            [-1.0, 0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0, 1.0],
            [0.0, 64.0, 0.0, 0.5],
            [20.0, 20.0, 20.0, 1.0],
        ],
    );
    let mut req = request();
    req.roi = NormalizedRoi::new(2100, 0, 5800, 10_000);
    req.columns = Some(6);
    req.bins = Some(257);
    req.matte_region = Some((ClipId(3), EffectId(9)));
    let result = measure(&req, 7, &raster, Some(&matte(&[5, 1, 0, 255, 0]))).unwrap();
    assert_eq!(
        result.metadata.pixel_roi,
        PixelRoi {
            x: 1,
            y: 0,
            width: 3,
            height: 1
        }
    );
    assert_eq!(result.metadata.visible_pixel_count, 2);
    assert_eq!(result.metadata.transparent_pixel_count, 1);
    let region = result.metadata.matte_region.unwrap();
    assert_eq!(region.covered_pixel_count, 3);
    assert_eq!(region.threshold, MATTE_SCOPE_THRESHOLD);
    assert_eq!(result.statistics.red.negative_count, 1);
    assert_eq!(result.statistics.luma.negative_count, 1);
    let grids = result.grids.unwrap();
    assert_eq!((grids.waveform.columns, grids.waveform.rows), (6, 258));
    assert_eq!((grids.parade.columns, grids.parade.rows), (6, 258));
    for (density, left_row, right_row) in [
        (&grids.waveform.density, 257, 0),
        (&grids.parade.red.density, 257, 256),
        (&grids.parade.green.density, 256, 0),
        (&grids.parade.blue.density, 256, 256),
    ] {
        assert_eq!(density.len(), 6 * 258);
        assert_eq!(density.iter().sum::<u64>(), 2);
        assert_eq!(density[left_row * 6], 1);
        assert_eq!(density[right_row * 6 + 4], 1);
    }
}

#[test]
fn checked_requests_and_full_resolution_proofs_only() {
    let raster = proof(1, &[[1.0; 4]]);
    for bins in [0, 1, 256, 258, u16::MAX] {
        let mut req = request();
        req.bins = Some(bins);
        assert_eq!(measure(&req, 0, &raster, None).unwrap_err().field(), "bins");
    }
    for columns in [0, 2049, u16::MAX] {
        let mut req = request();
        req.columns = Some(columns);
        assert_eq!(
            measure(&req, 0, &raster, None).unwrap_err().field(),
            "columns"
        );
    }
    let mut req = request();
    req.roi = NormalizedRoi::new(0, 0, 0, 10_000);
    assert_eq!(measure(&req, 0, &raster, None).unwrap_err().field(), "roi");
    let mut req = request();
    req.working_reference.space = WorkingSpace::Sdr709;
    assert_eq!(
        measure(&req, 0, &raster, None).unwrap_err().field(),
        "working_space"
    );
    let mut req = request();
    req.working_reference.peak_nits = 10_001;
    assert_eq!(
        measure(&req, 0, &raster, None).unwrap_err().field(),
        "peak_nits"
    );
    req.working_reference.peak_nits = 1_000;
    req.working_reference.reference_white_nits = 99;
    assert_eq!(
        measure(&req, 0, &raster, None).unwrap_err().field(),
        "reference_white_nits"
    );
    let refused = |proof: &WorkingProof| measure(&request(), 0, proof, None).unwrap_err().field();
    let mut bad = raster.clone();
    bad.metadata.encoding = WORKING_PROOF_ENCODING.to_owned();
    assert_eq!(refused(&bad), "encoding");
    bad = raster.clone();
    bad.metadata.stage = "monitoring_post_composite".into();
    assert_eq!(refused(&bad), "stage");
    bad = raster.clone();
    bad.metadata.render.full_resolution = false;
    assert_eq!(refused(&bad), "full_resolution");
    bad = raster.clone();
    bad.metadata.raster_aspect_millionths += 1;
    assert_eq!(refused(&bad), "raster_aspect_millionths");
    bad = raster.clone();
    bad.image.pixels.pop();
    assert_eq!(refused(&bad), "pixels");
    bad.image.width = 0;
    assert_eq!(refused(&bad), "source_resolution");
    bad.image.width = u32::MAX;
    bad.image.height = u32::MAX;
    assert_eq!(refused(&bad), "pixels");
    for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        bad = raster.clone();
        bad.image.pixels[2] = sample;
        assert_eq!(refused(&bad), "pixels");
    }
    bad = raster;
    bad.image.pixels[3] = f32::NAN;
    assert_eq!(refused(&bad), "pixels");
    bad.image.pixels[3] = 0.0;
    assert_eq!(refused(&bad), "visible_pixel_count");
}

#[test]
fn matte_proof_must_match_the_requested_node_format_and_raster() {
    let raster = proof(2, &[[1.0; 4]; 2]);
    let mut req = request();
    let mut mask = matte(&[1, 255]);
    assert_eq!(
        measure(&req, 0, &raster, Some(&mask)).unwrap_err().field(),
        "matte_region"
    );
    req.matte_region = Some((ClipId(3), EffectId(9)));
    let refused =
        |matte: Option<&MatteProof>| measure(&req, 0, &raster, matte).unwrap_err().field();
    assert_eq!(refused(None), "matte_region");
    assert_eq!(refused(Some(&matte(&[1]))), "matte_region.raster");
    assert_eq!(refused(Some(&matte(&[0, 0]))), "visible_pixel_count");
    mask.metadata.clip = ClipId(8);
    assert_eq!(refused(Some(&mask)), "matte_region.clip");
    mask.metadata.clip = ClipId(3);
    mask.metadata.effect = EffectId(2);
    assert_eq!(refused(Some(&mask)), "matte_region.effect");
    mask.metadata.effect = EffectId(9);
    mask.metadata.coverage_encoding.clear();
    assert_eq!(refused(Some(&mask)), "matte_region.coverage_encoding");
    mask = matte(&[1, 255]);
    mask.metadata.coverage_scale = 0;
    assert_eq!(refused(Some(&mask)), "matte_region.coverage_scale");
    mask = matte(&[1, 255]);
    mask.metadata.render.full_resolution = false;
    assert_eq!(refused(Some(&mask)), "matte_region.full_resolution");
    mask = matte(&[1, 255]);
    mask.coverage.pixels[2] = 0;
    assert_eq!(refused(Some(&mask)), "matte_region.coverage");
    mask.coverage.pixels.pop();
    assert_eq!(refused(Some(&mask)), "matte_region.coverage");
}

#[test]
fn temporal_samples_have_a_stable_order_and_a_per_pixel_mean() {
    let mut req = request();
    req.columns = Some(2);
    let white = proof(2, &[[1.0; 4]; 2]);
    let dark = proof(2, &[[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 0.0]]);
    let sample = |frames: [(i64, &WorkingProof); 2]| {
        let mut scopes = Accumulator::new(&req).unwrap();
        for (frame, proof) in frames {
            scopes.push(frame, proof, None).unwrap();
        }
        scopes.finish().unwrap()
    };
    let result = sample([(9, &white), (1, &dark)]);
    assert_eq!(result, sample([(1, &dark), (9, &white)]));
    assert_eq!(result.metadata.project_frames, [1, 9]);
    assert_eq!(result.metadata.roi_pixel_count, 4);
    assert_eq!(result.metadata.visible_pixel_count, 3);
    assert!((result.statistics.luma.mean_nits - 406.0 / 3.0).abs() < 0.001);
    let mut acc = Accumulator::new(&req).unwrap();
    acc.push(7, &dark, None).unwrap();
    let error = acc.push(7, &white, None).unwrap_err();
    assert_eq!(error.field(), "project_frame");
    assert_eq!(acc.finish(), Err(error));
    assert_eq!(
        measure(&req, -1, &white, None).unwrap_err().field(),
        "project_frame"
    );
    assert_eq!(
        Accumulator::new(&req)
            .unwrap()
            .finish()
            .unwrap_err()
            .field(),
        "project_frames"
    );
    let mut acc = Accumulator::new(&req).unwrap();
    acc.push(1, &dark, None).unwrap();
    assert_eq!(
        acc.push(2, &proof(1, &[[1.0; 4]]), None)
            .unwrap_err()
            .field(),
        "source_resolution"
    );
    let mut acc = Accumulator::new(&req).unwrap();
    for frame in 0..64 {
        acc.push(frame, &white, None).unwrap();
    }
    assert_eq!(
        acc.push(64, &white, None).unwrap_err().field(),
        "project_frames"
    );
}

#[test]
fn white_and_peak_set_the_reference_rendering_on_both_gamma_branches() {
    let raster = proof(1, &[[2.0, 2.0, 2.0, 1.0]]);
    for (white, peak) in [(100, 400), (400, 2000), (203, 2001), (400, 10_000)] {
        let mut req = request();
        req.working_reference.reference_white_nits = white;
        req.working_reference.peak_nits = peak;
        let result = measure(&req, 0, &raster, None).unwrap();
        let gamma = reference::hlg_gamma(f64::from(peak)).unwrap();
        let expected = f64::from(white) * 2.0f64.powf(gamma);
        assert!((result.statistics.luma.mean_nits - expected).abs() < 0.002);
    }
}

fn incomparable(reference: &Evidence, candidate: &Evidence, field: &'static str) {
    let error = Error::Incomparable { field };
    assert_eq!(error.code(), "scope_incomparable");
    assert_eq!(scope_comparable(reference, candidate), Err(error));
    assert_eq!(compare(candidate, reference), Err(error));
}

#[test]
fn comparison_requires_the_same_light_domain_raster_region_and_shape() {
    let mut req = request();
    req.columns = Some(2);
    let raster = proof(2, &[[1.0; 4]; 2]);
    let base = measure(&req, 1, &raster, None).unwrap();
    let mut changed = req;
    changed.working_reference.peak_nits += 1;
    incomparable(
        &base,
        &measure(&changed, 2, &raster, None).unwrap(),
        "peak_nits",
    );
    changed = req;
    changed.working_reference.reference_white_nits -= 1;
    incomparable(
        &base,
        &measure(&changed, 2, &raster, None).unwrap(),
        "reference_white_nits",
    );
    changed = req;
    changed.roi = NormalizedRoi::new(1, 0, 9999, 10_000);
    incomparable(&base, &measure(&changed, 2, &raster, None).unwrap(), "roi");
    changed = req;
    changed.columns = Some(3);
    incomparable(
        &base,
        &measure(&changed, 2, &raster, None).unwrap(),
        "waveform.columns",
    );
    changed.columns = None;
    incomparable(
        &base,
        &measure(&changed, 2, &raster, None).unwrap(),
        "grids",
    );
    incomparable(
        &base,
        &measure(&req, 2, &proof(1, &[[1.0; 4]; 2]), None).unwrap(),
        "source_resolution",
    );

    let reject = |field, change: fn(&mut Evidence)| {
        let mut corrupt = base.clone();
        change(&mut corrupt);
        incomparable(&base, &corrupt, field);
        incomparable(&corrupt, &corrupt, field);
    };
    reject("working_space", |e| {
        e.metadata.working_reference.space = WorkingSpace::Sdr709;
    });
    reject("stage", |e| {
        e.metadata.stage = "monitoring_post_composite".into();
    });
    reject("units", |e| e.metadata.units = "code".into());
    reject("active_area", |e| e.metadata.active_area.width -= 1);
    reject("rendering_version", |e| e.metadata.rendering_version += 1);
    reject("gamma_rule_version", |e| e.metadata.gamma_rule_version += 1);
    reject("bin_definition", |e| e.metadata.bin_definition.clear());
    reject("full_resolution", |e| e.metadata.full_resolution = false);
    reject("project_frames", |e| e.metadata.project_frames.push(1));
    reject("visible_pixel_count", |e| {
        e.metadata.visible_pixel_count = 0;
    });
    reject("histograms.bins", |e| e.histograms.bins -= 1);
    reject("histograms.red", |e| {
        e.histograms.red.pop();
    });
    reject("histograms.green", |e| e.histograms.green[0] = u64::MAX);
    reject("statistics.blue", |e| e.statistics.blue.min_nits = f64::NAN);
    reject("waveform.density", |e| {
        e.grids.as_mut().unwrap().waveform.density.clear();
    });
    reject("parade.rows", |e| {
        e.grids.as_mut().unwrap().parade.rows -= 1;
    });
    reject("parade.blue.density", |e| {
        e.grids.as_mut().unwrap().parade.blue.density[0] = 1;
    });
}

#[test]
fn matte_comparison_accepts_changed_coverage_for_the_same_target_and_reports_signed_deltas() {
    let mut req = request();
    req.matte_region = Some((ClipId(3), EffectId(9)));
    let raster = proof(2, &[[1.0; 4], [0.0; 4]]);
    let reference = measure(&req, 8, &raster, Some(&matte(&[1, 0]))).unwrap();
    let candidate = measure(&req, 9, &raster, Some(&matte(&[1, 1]))).unwrap();
    let delta = compare(&reference, &candidate).unwrap();
    assert_eq!(delta.visible_pixel_count.delta, 1);
    assert_eq!(delta.matte_covered_pixel_delta.unwrap().delta, 1);
    assert!((delta.luma_mean_nits + 101.5).abs() < 0.001);
    assert!((compare(&candidate, &reference).unwrap().red_mean_nits - 101.5).abs() < 0.001);
    let mut other = candidate.clone();
    other.metadata.matte_region.as_mut().unwrap().effect = EffectId(10);
    incomparable(&reference, &other, "matte_region.effect");
    other.metadata.matte_region = None;
    incomparable(&reference, &other, "matte_region");
    other = candidate;
    other
        .metadata
        .matte_region
        .as_mut()
        .unwrap()
        .threshold
        .clear();
    incomparable(&reference, &other, "matte_region.threshold");
}

#[test]
fn summary_wire_evidence_is_closed_and_has_no_grid_or_sdr_stage() {
    let summary = measure(&request(), 8, &proof(1, &[[1.0; 4]]), None).unwrap();
    let mut value = serde_json::to_value(&summary).unwrap();
    assert_eq!(value["metadata"]["stage"], "post_grade_scene_float");
    assert_eq!(value["metadata"]["units"], "nits");
    assert_eq!(value["histograms"]["luma"].as_array().unwrap().len(), 257);
    assert!(value.get("grids").is_none());
    let parsed = serde_json::from_value::<Evidence>(value.clone()).unwrap();
    scope_comparable(&summary, &parsed).unwrap();
    value["metadata"]["preview"] = true.into();
    assert!(serde_json::from_value::<Evidence>(value).is_err());
    assert!(
        serde_json::from_str::<kinewright_core::ScopeStage>(r#""post_grade_scene_float""#).is_err()
    );
    let schema = serde_json::to_value(schemars::schema_for!(Evidence)).unwrap();
    assert_eq!(schema["additionalProperties"], false);
    let metadata = &schema["$defs"]["Metadata"]["properties"];
    assert_eq!(metadata["stage"]["const"], "post_grade_scene_float");
    assert_eq!(metadata["units"]["const"], "nits");
}

#[test]
fn a_mean_outside_the_recorded_light_range_cannot_produce_a_delta() {
    let raster = proof(1, &[[1.0; 4]]);
    let white = measure(&request(), 0, &raster, None).unwrap();
    assert!(compare(&white, &white).is_ok());
    for mean in [0.0, 9999.0] {
        let mut corrupt = white.clone();
        corrupt.statistics.red.mean_nits = mean;
        incomparable(&white, &corrupt, "statistics.red");
        incomparable(&corrupt, &white, "statistics.red");
    }
}

#[test]
fn measured_light_requires_the_original_white_peak_and_working_space() {
    let mut req = request();
    req.working_reference.peak_nits = 4000;
    let summary = measure(&req, 0, &proof(1, &[[1.0; 4]]), None).unwrap();
    let wire = serde_json::to_value(&summary).unwrap();
    let roundtrip: Evidence = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(roundtrip.metadata.working_reference, req.working_reference);
    scope_comparable(&summary, &roundtrip).unwrap();
    for field in ["peak_nits", "reference_white_nits", "space"] {
        let mut broken = wire.clone();
        let reference = broken["metadata"]["working_reference"]
            .as_object_mut()
            .unwrap();
        assert!(reference.remove(field).is_some());
        assert!(
            serde_json::from_value::<Evidence>(broken).is_err(),
            "{field}"
        );
    }
}

#[test]
fn a_flat_field_can_be_compared_after_accumulating_many_frames() {
    let req = request();
    let flat = proof(257, &vec![[0.33, 0.37, 0.23, 1.0]; 257 * 7]);
    let mut accumulator = Accumulator::new(&req).unwrap();
    for frame in 0..24 {
        accumulator.push(frame, &flat, None).unwrap();
    }
    let evidence = accumulator.finish().unwrap();
    let stats = &evidence.statistics;
    for channel in [stats.red, stats.green, stats.blue, stats.luma] {
        assert_eq!(channel.min_nits.to_bits(), channel.max_nits.to_bits());
        assert_eq!(channel.min_nits.to_bits(), channel.mean_nits.to_bits());
    }
    scope_comparable(&evidence, &evidence).unwrap();
}
