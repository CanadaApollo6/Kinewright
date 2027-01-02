use super::*;

const QUAD: [i64; 8] = [
    40_000, 20_000, 130_000, 40_000, 190_000, 170_000, 20_000, 180_000,
];

fn pin(coords: [i64; 8]) -> Effect {
    effect_with(
        1,
        "corner_pin",
        &std::array::from_fn::<_, 8, _>(|i| (kinewright_core::PIN_NAMES[i], coords[i])),
    )
}

fn draw(
    compositor: &Compositor,
    frame: &WorkingFrame,
    effects: &[Effect],
    carrier: Option<crate::Carrier>,
) -> Vec<f32> {
    let layer = CompositorLayer {
        frame,
        effects,
        transition: TransitionRenderParams {
            carrier,
            ..TransitionRenderParams::default()
        },
        mode: LayerMode::NORMAL,
    };
    compositor
        .render_transparent((frame.width, frame.height), &[layer], None)
        .unwrap()
        .image
        .pixels
}
fn gradient(width: u8, height: u8) -> WorkingFrame {
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
    for y in 0..height {
        let v = (f32::from(y) + 0.5) / f32::from(height);
        for x in 0..width {
            let u = (f32::from(x) + 0.5) / f32::from(width);
            pixels.extend([
                f16::from_f32(0.1 + 0.8 * u),
                f16::from_f32(0.1 + 0.8 * v),
                f16::from_f32(0.25 + 0.5 * (1.0 - u)),
                f16::from_f32(1.0),
            ]);
        }
    }
    WorkingFrame {
        width: u32::from(width),
        height: u32::from(height),
        pixels: Arc::new(pixels),
    }
}

fn check(actual: &[f32], x: u32, y: u32, width: u32, expected: [f32; 4]) {
    let start = usize::try_from((y * width + x) * 4).unwrap();
    let observed = &actual[start..start + 4];
    for (channel, (got, want)) in observed.iter().zip(expected).enumerate() {
        assert!(
            (got - want).abs() <= 0.004,
            "pixel ({x}, {y}) channel {channel}: got {got}, want {want} ({observed:?})"
        );
    }
}

fn clear(actual: &[f32], x: u32, y: u32, width: u32) {
    let start = usize::try_from((y * width + x) * 4).unwrap();
    let observed = &actual[start..start + 4];
    assert!(
        observed.iter().all(|&value| value == 0.0),
        "pixel ({x}, {y}) expected transparent, got {observed:?}"
    );
}

#[test]
fn identity_matches_unpinned_frame() {
    let Some(compositor) = fallback() else {
        return;
    };
    let frame = gradient(64, 64);
    let identity = pin(kinewright_core::PIN_IDENTITY);
    let layer = CompositorLayer {
        frame: &frame,
        effects: std::slice::from_ref(&identity),
        transition: TransitionRenderParams::default(),
        mode: LayerMode::NORMAL,
    };
    assert!(Compositor::is_pixel_exact_blit(
        &layer,
        &params_for(layer.effects, layer.transition),
        frame.width,
        frame.height,
    ));
    let expected = render_linear(&compositor, &frame, &[]);
    let actual = render_linear(&compositor, &frame, &[identity]);
    assert_eq!(actual.len(), expected.len());
    for (index, (got, want)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "identity corner_pin diverged at sample {index}: got {got}, want {want}"
        );
    }
}

#[test]
fn maps_non_parallelogram_with_projective_uvs_and_outside_alpha() {
    let Some(compositor) = fallback() else {
        return;
    };
    let frame = gradient(64, 64);
    let pin = pin(QUAD);
    let layer = CompositorLayer {
        frame: &frame,
        effects: std::slice::from_ref(&pin),
        transition: TransitionRenderParams::default(),
        mode: LayerMode::NORMAL,
    };
    assert!(!Compositor::is_pixel_exact_blit(
        &layer,
        &params_for(layer.effects, layer.transition),
        frame.width,
        frame.height,
    ));
    let pixels = draw(&compositor, &frame, layer.effects, None);
    for (x, y, expected) in [
        (28, 28, [0.419_852, 0.566_367, 0.550_092, 1.0]),
        (20, 36, [0.266_411, 0.696_139, 0.645_993, 1.0]),
        (38, 24, [0.665_742, 0.462_553, 0.396_411, 1.0]),
        (32, 27, [0.506_366, 0.540_021, 0.496_021, 1.0]),
    ] {
        check(&pixels, x, y, frame.width, expected);
    }
    for (x, y) in [(27, 6), (52, 30), (34, 58), (6, 32)] {
        clear(&pixels, x, y, frame.width);
    }
}

#[test]
fn crop_mask_and_opacity_follow_projected_uvs() {
    let Some(compositor) = fallback() else {
        return;
    };
    let frame = gradient(64, 64);
    let effects = [
        pin(QUAD),
        crop(2, 42, 0, 0, 0),
        effect_with(
            3,
            "mask",
            &[
                ("shape_token", 1),
                ("center_x_percent", 50),
                ("center_y_percent", 50),
                ("width_percent", 36),
                ("height_percent", 40),
            ],
        ),
        effect(4, "opacity", "percent", 50),
    ];
    let pixels = draw(&compositor, &frame, &effects, None);
    clear(&pixels, 28, 28, frame.width);
    clear(&pixels, 38, 24, frame.width);
    check(
        &pixels,
        32,
        27,
        frame.width,
        [0.253_183, 0.270_011, 0.248_011, 0.5],
    );
}

#[test]
fn runs_before_layer_transform_and_carrier() {
    let Some(compositor) = fallback() else {
        return;
    };
    let frame = gradient(64, 48);
    let effects = [
        pin(QUAD),
        effect_with(
            2,
            "transform",
            &[
                ("scale_x_percent", 75),
                ("scale_y_percent", 60),
                ("x_percent", 5),
                ("y_percent", -10),
                ("rotation_centidegrees", 9_000),
                ("anchor_x_basis_points", 4_000),
                ("anchor_y_basis_points", 6_000),
            ],
        ),
    ];
    let pixels = draw(
        &compositor,
        &frame,
        &effects,
        Some(crate::Carrier {
            rows: [0.85, -0.15, 0.12, 0.12, 0.80, -0.08],
        }),
    );
    for (x, y, expected) in [
        (34, 22, [0.257_113, 0.642_925, 0.651_805, 1.0]),
        (38, 22, [0.274_599, 0.470_477, 0.640_876, 1.0]),
        (40, 20, [0.217_932, 0.341_840, 0.676_293, 1.0]),
    ] {
        check(&pixels, x, y, frame.width, expected);
    }
    for (x, y) in [(14, 22), (52, 22), (36, 4), (36, 46)] {
        clear(&pixels, x, y, frame.width);
    }
}

#[test]
fn folded_or_degenerate_quads_contribute_no_color() {
    let Some(compositor) = fallback() else { return };
    let frame = gradient(16, 16);
    for points in [[0; 8], [0, 0, 200_000, 200_000, 0, 200_000, 200_000, 0]] {
        let pixels = draw(&compositor, &frame, &[pin(points)], None);
        assert!(pixels.into_iter().all(|v| v == 0.));
    }
}
