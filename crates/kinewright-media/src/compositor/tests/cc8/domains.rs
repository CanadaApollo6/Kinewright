use super::*;
use kinewright_core::{NodeDomainReport, NodeDomainStage};

fn row(
    id: u64,
    stage: NodeDomainStage,
    [evaluated_pixels, below_pixels, above_pixels, outside_pixels]: [u64; 4],
) -> NodeDomainReport {
    NodeDomainReport {
        clip: ClipId(7),
        effect: EffectId(id),
        project_frame: 42,
        stage,
        evaluated_pixels,
        below_pixels,
        above_pixels,
        outside_pixels,
    }
}

#[test]
fn cc8_domains_count_signed_inputs_once_per_pixel_in_the_fused_stack() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let c = Compositor::for_proof(gpu, Some(42));
    // After one stop the four columns are (-.08,2), (-.04,1.25),
    // (0,2), (-.1,0). E(.04) < .2 < E(.08) and E(1.25) < 1.2 < E(2).
    // The 0.85 master then puts E(1.25) below nominal white. E(2) stays above.
    let mut frame = linear_frame([0.0; 3]);
    for (x, rgba) in Arc::make_mut(&mut frame.pixels)
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let (r, g) = [(-0.04, 1.0), (-0.02, 0.625), (0.0, 1.0), (-0.05, 0.0)][x % 4];
        *rgba = [r, g, 0.0, 1.0].map(f16::from_f32);
    }
    let picture = Picture::new(&frame);
    let mut disabled = wheels(9, &[("gain_master_thousandths", 2000)]);
    disabled.enabled = false;
    let effects = [
        disabled,
        exposure(1, 1000),
        wheels(8, &[("gain_master_thousandths", 0), ("bypass", 1)]),
        curves(2, "master", &[(0, 0), (10000, 8500)]),
        with_matte(qualifier(7, 0, 10000), &[("matte_mix_basis_points", 0)]),
        wheels(3, &[("gain_master_thousandths", 0)]),
    ];
    let (image, rows) = c
        .render_working_report((4, 4), &[layer(&picture, &effects)], None, hdr())
        .unwrap();
    assert_eq!(
        rows,
        [
            row(1, NodeDomainStage::PrimaryTonal, [16, 12, 12, 16]),
            row(2, NodeDomainStage::Curves, [16, 8, 8, 12]),
            row(3, NodeDomainStage::Wheels, [16, 12, 8, 16]),
        ]
    );
    assert_eq!(image.pixels, [0.0, 0.0, 0.0, 1.0].repeat(16));
}

#[test]
fn cc8_domains_count_qualifier_inputs_even_when_the_transform_is_skipped() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let c = Compositor::for_proof(gpu, Some(42));
    let frame = linear_frame([-0.5, 8.0, 0.0]);
    let picture = Picture::new(&frame);
    // Clamped RGB = (0,1,0), so only the second luma band admits it.
    let effects = [
        qualifier(1, 9999, 10000),
        with_matte(
            qualifier(2, 6779, 6781),
            &[("matte_mix_basis_points", 5000)],
        ),
    ];
    let (image, rows) = c
        .render_working_report((4, 4), &[layer(&picture, &effects)], None, hdr())
        .unwrap();
    assert_eq!(
        rows,
        [
            row(1, NodeDomainStage::Qualifier, [16; 4]),
            row(2, NodeDomainStage::Qualifier, [16; 4]),
            row(2, NodeDomainStage::PrimaryTonal, [16; 4]),
        ]
    );
    assert_eq!(image.pixels, [-0.75, 12.0, 0.0, 1.0].repeat(16));
}

#[test]
fn cc8_domains_see_the_return_from_a_foreign_lut_and_a_later_adjustment() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let c = Compositor::for_proof(gpu.clone(), Some(42));
    let ordinary = Compositor::new(gpu);
    let frame = linear_frame([0.05, 1.0, 0.05]);
    let picture = Picture::new(&frame);
    let luts = TestLuts::build("cc8-domains", &[mapped_cube(2, |_| [0.0; 3])]);
    let library = Some(luts.library());
    // Without the LUT, the master pushes green above white. The black
    // 709 LUT instead preserves just the out-of-gamut residual, around
    // (-.51, .12, -.05). Back in 2020 red is below the curve point range.
    for (mix, curves_counts, wheels_counts) in [
        (0, [16, 0, 0, 0], [16, 0, 16, 16]),
        (10000, [16, 16, 0, 16], [16, 16, 0, 16]),
    ] {
        let effects = [
            creative_look(1, 1, 1, mix),
            curves(3, "master", &[(0, 0), (10000, 12000)]),
        ];
        let gain = [wheels(4, &[("gain_master_thousandths", 500)])];
        let layers = [
            layer(&picture, &effects),
            CompositorLayer {
                mode: LayerMode {
                    role: LayerRole::Adjustment,
                    ..LayerMode::NORMAL
                },
                ..layer(&picture, &gain)
            },
        ];
        let (image, rows) = c
            .render_working_report((4, 4), &layers, library, hdr())
            .unwrap();
        assert_eq!(
            rows,
            [
                row(3, NodeDomainStage::Curves, curves_counts),
                row(4, NodeDomainStage::Wheels, wheels_counts),
            ]
        );
        assert_eq!(
            image,
            ordinary
                .render_working_with_reference((4, 4), &layers, library, hdr())
                .unwrap()
        );
    }
}

#[test]
fn cc8_domains_preserve_hidden_nonfinite_layer_identity_and_clear_between_proofs() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let c = Compositor::for_proof(gpu, Some(42));
    let limit = linear_frame([32768.0; 3]);
    let black = linear_frame([0.0; 3]);
    let bad = Picture::new(&limit);
    let good = Picture::new(&black);
    let grade = [exposure(1, 2000)];
    let layers = [layer(&good, &[]), layer(&bad, &grade), layer(&good, &[])];
    assert!(matches!(
        c.render_working_report((4, 4), &layers, None, hdr()),
        Err(MediaError::NonFiniteRender { layer: 1, .. })
    ));
    let (_, rows) = c
        .render_working_report((4, 4), &[layer(&good, &grade)], None, hdr())
        .unwrap();
    assert_eq!(rows, [row(1, NodeDomainStage::PrimaryTonal, [16, 0, 0, 0])]);
    let (_, rows) = c
        .render_working_report::<Picture>((4, 4), &[], None, hdr())
        .unwrap();
    assert!(rows.is_empty());
}

#[test]
fn cc8_domains_fit_sixteen_qualified_nodes_in_one_proof_readback() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let frame = working(32, 16, [-0.125, 0.25, 0.5, 1.0]);
    let picture = Picture::new(&frame);
    let effects: Vec<_> = (1..=16)
        .map(|id| {
            with_matte(
                wheels(id, &[("gain_master_thousandths", 1001)]),
                &[("matte_qualifier_enabled", 1)],
            )
        })
        .collect();
    let layers = [layer(&picture, &effects)];
    let render = |at| {
        let context = gpu.test_ledger_view();
        let c = Compositor::for_proof(context.clone(), at);
        let before = context.full_frame_readbacks();
        let (image, reports) = c
            .render_working_report((32, 16), &layers, None, hdr())
            .unwrap();
        assert_eq!(context.full_frame_readbacks(), before + 1);
        let idle = context.ledger().live_bytes();
        drop(c);
        assert_eq!(context.ledger().live_bytes(), 0);
        (image, reports, idle, context.ledger().peak_bytes())
    };
    let (plain, no_rows, idle, baseline) = render(None);
    assert!(no_rows.is_empty());
    let (proof, rows, after, peak) = render(Some(42));
    assert_eq!(proof, plain);
    assert_eq!(idle, after);
    // One flag and eight u32 bins per active node, once in storage and
    // once in the tail of the existing image readback.
    assert_eq!(peak - baseline, 2 * (4 + 16 * 32));
    assert_eq!(rows.len(), 32);
    for id in 1..=16 {
        for stage in [NodeDomainStage::Qualifier, NodeDomainStage::Wheels] {
            assert!(rows.contains(&row(id, stage, [512, 512, 0, 512])));
        }
    }
}

#[test]
fn cc8_domains_use_the_project_qualifier_ceiling_and_keep_sdr_unmeasured() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let proof = Compositor::for_proof(gpu.clone(), Some(42));
    let plain = Compositor::new(gpu);
    let frame = linear_frame([0.0, 2.0, 0.5]);
    let picture = Picture::new(&frame);
    let effects = [with_matte(
        wheels(1, &[("gain_master_thousandths", 500)]),
        &[("matte_qualifier_enabled", 1)],
    )];
    let layers = [layer(&picture, &effects)];
    let measure = |reference| {
        let (image, rows) = proof
            .render_working_report((4, 4), &layers, None, reference)
            .unwrap();
        assert_eq!(
            image,
            plain
                .render_working_with_reference((4, 4), &layers, None, reference)
                .unwrap()
        );
        rows
    };
    let above_white = row(1, NodeDomainStage::Wheels, [16, 0, 16, 16]);
    assert_eq!(
        measure(hdr()),
        [
            row(1, NodeDomainStage::Qualifier, [16, 0, 0, 0]),
            above_white
        ]
    );
    let ceiling_at_white = WorkingReference {
        peak_nits: 400,
        reference_white_nits: 400,
        ..hdr()
    };
    assert_eq!(
        measure(ceiling_at_white),
        [
            row(1, NodeDomainStage::Qualifier, [16, 0, 16, 16]),
            above_white
        ]
    );
    assert!(measure(WorkingReference::default()).is_empty());
}
