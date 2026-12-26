use super::*;
use crate::color_pipeline::{apply_color_nodes_at_reference, resolve_color_nodes_with};
use kinewright_core::{BT709_TO_BT2020_F64, BT2020_TO_BT709_F64, reference};
mod domains;

fn hdr() -> WorkingReference {
    WorkingReference {
        space: WorkingSpace::Hdr2020,
        ..WorkingReference::default()
    }
}

fn layer<'a, F>(frame: &'a F, effects: &'a [Effect]) -> CompositorLayer<'a, F> {
    CompositorLayer {
        frame,
        effects,
        transition: TransitionRenderParams::default(),
        mode: LayerMode::NORMAL,
    }
}

fn render(
    compositor: &Compositor,
    sample: [f32; 3],
    effects: &[Effect],
    library: Option<&LutLibrary>,
    reference: WorkingReference,
) -> Result<[f32; 3], MediaError> {
    let frame = linear_frame(sample);
    let image = compositor.render_working_with_reference(
        (4, 4),
        &[layer(&frame, effects)],
        library,
        reference,
    )?;
    Ok(first_rgb(&image.pixels))
}

fn close(actual: [f32; 3], expected: [f64; 3], tolerance: f64) {
    for (value, target) in actual.into_iter().zip(expected) {
        assert!(
            (f64::from(value) - target).abs() <= tolerance,
            "got {actual:?}, expected {expected:?} within {tolerance}"
        );
    }
}

fn exposure(id: u64, stops: i64) -> Effect {
    effect_with(id, "primary_correction", &[("exposure_milli_stops", stops)])
}

fn qualifier(id: u64, low: i64, high: i64) -> Effect {
    with_matte(
        exposure(id, 1000),
        &[
            ("matte_qualifier_enabled", 1),
            ("matte_luma_low_basis_points", low),
            ("matte_luma_high_basis_points", high),
        ],
    )
}

#[test]
fn hdr_primary_recovers_signed_highlights_and_changes_only_working_luma() {
    let Some(c) = fallback() else { return };
    let recover = [exposure(1, 2000), exposure(2, -4000)];
    let sample = [4.0, -0.5, 0.125];
    close(
        render(&c, sample, &recover, None, hdr()).unwrap(),
        [1.0, -0.125, 0.03125],
        0.0,
    );
    let mono = [effect_with(
        1,
        "primary_correction",
        &[("saturation_percent", -100)],
    )];
    for (reference, luma) in [(hdr(), 0.678), (WorkingReference::default(), 0.7152)] {
        close(
            render(&c, [0.0, 1.0, 0.0], &mono, None, reference).unwrap(),
            [luma; 3],
            0.0005,
        );
    }
    for input in [[0.0; 3], [1.0; 3], sample] {
        close(
            render(&c, input, &[], None, hdr()).unwrap(),
            input.map(f64::from),
            0.0,
        );
    }
    for invalid in [f32::NAN, f32::INFINITY, 32768.0] {
        assert!(matches!(
            render(&c, [invalid; 3], &[exposure(1, 2000)], None, hdr()),
            Err(MediaError::NonFiniteRender { layer: 0, .. })
        ));
    }
}

#[test]
fn hdr_qualifier_and_raw_matte_follow_entering_pixels_and_custom_reference() {
    let Some(c) = fallback() else { return };
    let target = MatteRenderTarget {
        layer_index: 0,
        clip: ClipId(1),
        effect: EffectId(2),
    };
    for (input, low, high, reference, selected) in [
        ([4.0; 3], 5263, 5265, hdr(), true),
        (
            [4.0; 3],
            5263,
            5265,
            WorkingReference {
                peak_nits: 4000,
                ..hdr()
            },
            false,
        ),
        ([4.0; 3], 5263, 5265, WorkingReference::default(), false),
        (
            [4.0; 3],
            9999,
            10000,
            WorkingReference {
                peak_nits: 400,
                reference_white_nits: 400,
                ..hdr()
            },
            true,
        ),
        ([-2.0, 16.0, 0.0], 6779, 6781, hdr(), true),
        ([-2.0, 16.0, 0.0], 7151, 7153, hdr(), false),
    ] {
        let frame = linear_frame(input);
        let stack = [exposure(1, -2000), qualifier(2, low, high)];
        let expected = if selected { 255 } else { 0 };
        let matte = c
            .render_matte_with_reference((4, 4), &[layer(&frame, &stack)], None, target, reference)
            .unwrap();
        assert_eq!(matte, vec![expected; 16], "{input:?} {reference:?}");
        let gain = if selected { 0.5 } else { 0.25 };
        close(
            render(&c, input, &stack, None, reference).unwrap(),
            input.map(|v| f64::from(v) * gain),
            0.0,
        );
    }
}

#[test]
fn hdr_refuses_only_participating_legacy_effects_and_sdr_qualifiers() {
    let Some(c) = fallback() else { return };
    let input = [4.0, -0.25, 0.5];
    let mut skin = qualifier(1, 0, 10000);
    skin.parameters
        .insert("matte_domain_token".into(), ParamValue::Integer(1));
    assert!(matches!(
        render(&c, input, std::slice::from_ref(&skin), None, hdr()),
        Err(MediaError::ColorContextInvalid {
            reason: ColorFailureKind::Qualifier,
            ..
        })
    ));
    skin.parameters
        .insert("matte_mix_basis_points".into(), ParamValue::Integer(0));
    let mut skipped = vec![skin];
    for (name, control) in [
        ("brightness", "percent"),
        ("contrast", "percent"),
        ("saturation", "percent"),
        ("cube_lut", "intensity_percent"),
        ("look_lut", "preset_token"),
    ] {
        let mut effect = effect_with(2, name, &[(control, 1)]);
        assert!(matches!(
            render(&c, input, std::slice::from_ref(&effect), None, hdr()),
            Err(MediaError::ColorContextInvalid {
                reason: ColorFailureKind::Unavailable,
                field: "compatibility_effect",
                ..
            })
        ));
        effect.enabled = false;
        skipped.push(effect);
        skipped.push(effect_with(3, name, &[(control, 0)]));
    }
    let mut hidden = creative_look(4, 55, 0, 10000);
    hidden.enabled = false;
    skipped.push(hidden);
    close(
        render(&c, input, &skipped, None, hdr()).unwrap(),
        input.map(f64::from),
        0.0,
    );
    let display = solid(4, 4, [255; 4]);
    assert!(matches!(
        c.render_working_with_reference((4, 4), &[layer(&display, &[])], None, hdr()),
        Err(MediaError::ColorContextInvalid {
            field: "compositor_input",
            ..
        })
    ));
}

// Closed form of the affine cube below, evaluated with independent f64 transfers.
fn expected_look(
    input: [f64; 3],
    working: WorkingSpace,
    authored: WorkingSpace,
    token: i64,
    mix: f64,
) -> [f64; 3] {
    let convert = |v, from| {
        if working == authored {
            v
        } else {
            reference::apply_matrix(
                if from == WorkingSpace::Sdr709 {
                    BT709_TO_BT2020_F64
                } else {
                    BT2020_TO_BT709_F64
                },
                v,
            )
            .unwrap()
        }
    };
    let rgb = convert(input, working);
    let (a, toe, cut) = if token == 0 {
        (1.099, 0.018, 0.081)
    } else {
        (1.099_296_8, 0.018_053_969, 0.081_242_86)
    };
    let e = rgb.map(|v| {
        if token == 1 {
            v
        } else if v.abs() < toe {
            v * 4.5
        } else {
            v.signum() * (a * v.abs().powf(0.45) - (a - 1.0))
        }
    });
    let u = e.map(|v| v.clamp(0.0, 1.0));
    let looked = [0.25 + 0.5 * u[2], 0.875 - 0.75 * u[1], 0.5 * u[0]];
    convert(
        std::array::from_fn(|i| {
            let v = looked[i] + e[i] - u[i];
            let decoded = if token == 1 {
                v
            } else if v.abs() < cut {
                v / 4.5
            } else {
                v.signum() * ((v.abs() + a - 1.0) / a).powf(1.0 / 0.45)
            };
            rgb[i] + mix * (decoded - rgb[i])
        }),
        authored,
    )
}

#[test]
fn lut_spaces_encodings_and_excursions_match_affine_oracle() {
    let Some(c) = fallback() else { return };
    let source = mapped_cube(2, |[r, g, b]| [0.25 + 0.5 * b, 0.875 - 0.75 * g, 0.5 * r]);
    for authored in [WorkingSpace::Hdr2020, WorkingSpace::Sdr709] {
        let luts = TestLuts::build_in("cc8-affine", &[source.clone(), identity_cube(2)], authored);
        let library = luts.library();
        for reference in [hdr(), WorkingReference::default()] {
            for token in 0..=2 {
                let look = creative_look(1, 1, token, 3750);
                let technical = lut_node(2, "technical_lut", 1, &[("input_encoding_token", token)]);
                let identity = creative_look(3, 2, token, 10000);
                for input in [[0.0; 3], [1.0; 3], [0.25, 0.5, 0.125], [-0.25, 2.0, 0.0625]] {
                    for (effect, mix) in [(&look, 0.375), (&technical, 1.0), (&identity, 0.0)] {
                        let stack = std::slice::from_ref(effect);
                        let expected = if mix == 0.0 {
                            input.map(f64::from)
                        } else {
                            expected_look(
                                input.map(f64::from),
                                reference.space,
                                authored,
                                token,
                                mix,
                            )
                        };
                        let nodes = resolve_color_nodes_with(stack, library).unwrap();
                        let cpu =
                            apply_color_nodes_at_reference(&nodes, input, [0.5; 2], 1.0, reference)
                                .unwrap();
                        let gpu = render(&c, input, stack, Some(library), reference).unwrap();
                        close(cpu, expected, 0.000_005);
                        close(gpu, expected, 0.001);
                    }
                }
                let input = [-0.25, 2.0, 0.0625];
                let base = render(&c, input, &[], None, reference).unwrap();
                let zero = creative_look(4, 1, token, 0);
                let bypass = lut_node(
                    5,
                    "technical_lut",
                    1,
                    &[("input_encoding_token", token), ("bypass", 1)],
                );
                let output = render(&c, input, &[bypass, zero], None, reference).unwrap();
                assert_eq!(base.map(f32::to_bits), output.map(f32::to_bits));
            }
        }
    }
}

#[test]
fn same_lattice_in_two_slots_keeps_each_look_in_its_authored_space() {
    let Some(c) = fallback() else { return };
    let mono = crate::builtin_looks::BuiltinLook::Monochrome;
    let foreign = mono.to_lut_asset(LutAssetId(1));
    let mut native = mono.to_lut_asset(LutAssetId(2));
    native.authored_space = WorkingSpace::Hdr2020;
    let (library, _) =
        LutLibrary::from_document_assets(&[foreign, native], &std::collections::HashMap::new());
    assert!(Arc::ptr_eq(
        library.get(LutAssetId(1)).unwrap(),
        library.get(LutAssetId(2)).unwrap(),
    ));

    // The same monochrome bake weights its input by BT.709 in either space.
    // Swap the two looks without changing a single texel in the cached atlas.
    let [r, g, b] = reference::apply_matrix(BT2020_TO_BT709_F64, [0.0, 1.0, 0.0]).unwrap();
    let converted = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let direct = 0.7152;
    for (first, last, first_luma, last_luma) in
        [(1, 2, converted, direct), (2, 1, direct, converted)]
    {
        let effects = [
            creative_look(1, first, 1, 2500),
            creative_look(2, last, 1, 10000),
        ];
        let actual = render(&c, [0.0, 1.0, 0.0], &effects, Some(&library), hdr()).unwrap();
        close(actual, [0.25 * first_luma + 0.75 * last_luma; 3], 0.0005);
    }
}

#[test]
fn sixteen_nodes_stay_fused_including_four_foreign_luts() {
    let Some(c) = fallback() else { return };
    let luts = TestLuts::build("cc8-fused", &[identity_cube(2)]);
    let mut effects: Vec<_> = (1..=12).map(|id| exposure(id, 1)).collect();
    effects.extend((13..=16).map(|id| creative_look(id, 1, 1, 10000)));
    let input = [0.0, 1.0, 0.0];
    let gpu = render(&c, input, &effects, Some(luts.library()), hdr()).unwrap();
    let expected = f16::from_f64(2.0_f64.powf(0.012)).to_f32();
    let rounded_each = (0..12).fold(1.0_f64, |x, _| {
        f16::from_f64(x * 2.0_f64.powf(0.001)).to_f64()
    });
    assert!((rounded_each - f64::from(expected)).abs() > 0.002);
    let in_709 =
        reference::apply_matrix(BT2020_TO_BT709_F64, [0.0, 2.0_f64.powf(0.012), 0.0]).unwrap();
    let wrong = reference::apply_matrix(
        BT709_TO_BT2020_F64,
        in_709.map(|v| f16::from_f64(v).to_f64()),
    )
    .unwrap();
    assert!(wrong[0].abs().max(wrong[2].abs()) > 0.000_01);
    close(gpu, [0.0, f64::from(expected), 0.0], 0.000_005);
    println!("CC8 fused stack {gpu:?}, per-node half green {rounded_each}, foreign half {wrong:?}");
    let mut too_many = effects[12..].to_vec();
    too_many.push(creative_look(17, 1, 1, 10000));
    let refused = render(&c, input, &too_many, Some(luts.library()), hdr());
    assert!(
        matches!(refused, Err(MediaError::Backend(message)) if message.starts_with("too_many_lut_nodes:"))
    );
}

#[derive(Clone, Copy)]
struct Picture<'a> {
    pixels: &'a WorkingFrame,
    shot: Option<&'a [CompositorLayer<'a, Self>]>,
    matte: Option<(&'a Self, &'a [Effect])>,
    shape: Option<ShapeKind>,
}

impl<'a> Picture<'a> {
    fn new(pixels: &'a WorkingFrame) -> Self {
        Self {
            pixels,
            shot: None,
            matte: None,
            shape: None,
        }
    }
}

impl CompositorInput for Picture<'_> {
    const FORMAT: wgpu::TextureFormat = WorkingFrame::FORMAT;
    const BYTES_PER_PIXEL: u32 = WorkingFrame::BYTES_PER_PIXEL;
    const LINEAR: bool = true;

    fn width(&self) -> u32 {
        self.pixels.width
    }
    fn height(&self) -> u32 {
        self.pixels.height
    }
    fn upload_bytes(&self) -> Vec<u8> {
        self.pixels.upload_bytes()
    }
    fn proof_clip(&self) -> Option<ClipId> {
        Some(ClipId(7))
    }
    fn shape(&self) -> Option<ShapeKind> {
        self.shape
    }
    fn composite(&self) -> Option<CompositeSource<'_, Self>> {
        self.shot.map(|layers| CompositeSource {
            resolution: (self.width(), self.height()),
            layers: layers
                .iter()
                .map(|entry| CompositorLayer { ..*entry })
                .collect(),
        })
    }
    fn matte(&self) -> Option<MatteSource<'_, Self>> {
        self.matte.map(|(source, effects)| MatteSource {
            track: TrackId(1),
            channel: MatteChannel::Luma,
            invert: false,
            layer: Some(layer(source, effects)),
        })
    }
}

#[test]
fn hdr_nested_shots_matte_and_adjustment_keep_alpha_and_grade_domain() {
    let Some(c) = fallback() else { return };
    let green = working(4, 4, [0.0, 4.0, 0.0, 0.5]);
    let leaf = Picture::new(&green);
    let mono = [effect_with(
        1,
        "primary_correction",
        &[("saturation_percent", -100)],
    )];
    let layers = [layer(&leaf, &mono)];
    let shot = Picture {
        shot: Some(&layers),
        ..leaf
    };
    let part = [exposure(2, -1000)];
    let layers = [layer(&shot, &part)];
    let outer = Picture {
        shot: Some(&layers),
        ..leaf
    };
    let transparent = |layers: &[CompositorLayer<'_, Picture<'_>>]| {
        c.render_transparent_with_reference((4, 4), layers, None, hdr())
            .unwrap()
            .image
            .pixels
    };
    let nested = transparent(&[layer(&outer, &[])]);
    let rounded = f16::from_f64(0.678).to_f64();
    close(first_rgb(&nested), [rounded; 3], 0.0);
    assert_eq!(nested[3].to_bits(), 0.5_f32.to_bits());

    let adjustment = CompositorLayer {
        mode: LayerMode {
            role: LayerRole::Adjustment,
            ..LayerMode::NORMAL
        },
        ..layer(&leaf, &mono)
    };
    let adjusted = transparent(&[layer(&leaf, &[]), adjustment]);
    close(first_rgb(&adjusted), [2.0 * rounded; 3], 0.0);
    assert_eq!(adjusted[3].to_bits(), 0.5_f32.to_bits());

    // The matte's grade uses 2020. Its final brightness remains display-coded 709.
    let white = linear_frame([1.0; 3]);
    let keyed = Picture {
        matte: Some((&leaf, &[])),
        ..Picture::new(&white)
    };
    let luma = transparent(&[layer(&keyed, &[])]);
    close(first_rgb(&luma), [0.5 * 0.7152; 3], 0.0003);
    let entering = [qualifier(3, 6779, 6781), exposure(4, -4000)];
    let matte = Picture {
        matte: Some((&leaf, &entering)),
        ..Picture::new(&white)
    };
    let graded = transparent(&[layer(&matte, &[])]);
    let coded = 1.099 * 0.5_f64.powf(0.45) - 0.099;
    close(first_rgb(&graded), [0.5 * 0.7152 * coded; 3], 0.0003);
}

#[test]
fn hdr_wheels_and_curves_extrapolate_through_signed_grade709() {
    let Some(c) = fallback() else { return };
    let effects = [
        wheels(1, &[("gain_master_thousandths", 1500)]),
        curves(2, "master", &[(0, 0), (10000, 8000)]),
    ];
    let sample = [4.0, -0.5, 0.25];
    let expected = sample.map(|x| {
        let x = f64::from(x);
        let e = 1.099_296_8 * x.abs().powf(0.45) - 0.099_296_8;
        x.signum() * ((1.2 * e + 0.099_296_8) / 1.099_296_8).powf(1.0 / 0.45)
    });
    let nodes = resolve_color_nodes_with(&effects, &LutLibrary::default()).unwrap();
    let cpu = apply_color_nodes_at_reference(&nodes, sample, [0.5; 2], 1.0, hdr()).unwrap();
    close(cpu, expected, 0.000_01);
    close(
        render(&c, sample, &effects, None, hdr()).unwrap(),
        expected.map(|x| f16::from_f64(x).to_f64()),
        0.0,
    );
}

#[test]
fn hdr_shapes_and_halos_insert_srgb_once_and_blur_keeps_headroom() {
    let Some(c) = fallback() else { return };
    let frame = working(32, 32, [0.0; 4]);
    let graphic = Picture {
        shape: Some(ShapeKind::Rectangle),
        ..Picture::new(&frame)
    };
    let effect = effect_with(
        1,
        "shape",
        &[
            ("width_basis_points", 10000),
            ("height_basis_points", 10000),
            ("outline_width_basis_points", 2000),
            ("fill_red", 128),
            ("fill_green", 128),
            ("fill_blue", 128),
            ("outline_red", 255),
            ("outline_green", 0),
            ("outline_blue", 0),
        ],
    );
    let shape = c
        .render_working_with_reference((32, 32), &[layer(&graphic, &[effect])], None, hdr())
        .unwrap();
    let pixel = |x: usize| first_rgb(&shape.pixels[(16 * 32 + x) * 4..]);
    let grey = ((128.0_f64 / 255.0 + 0.055) / 1.055).powf(2.4 / 1.2);
    close(pixel(16), [grey; 3], 0.00025);
    let red = reference::apply_matrix(BT709_TO_BT2020_F64, [1.0, 0.0, 0.0]).unwrap();
    let y = 0.2627 * red[0] + 0.678 * red[1] + 0.0593 * red[2];
    close(pixel(3), red.map(|v| v * y.powf(1.0 / 1.2 - 1.0)), 0.0005);

    let blur = effect_with(1, "gaussian_blur", &[("radius_basis_points", 2000)]);
    close(
        render(&c, [4.0, -0.5, 2.0], &[blur], None, hdr()).unwrap(),
        [4.0, -0.5, 2.0],
        0.0,
    );
    let glow = effect_with(
        2,
        "glow",
        &[
            ("threshold_percent", 0),
            ("radius_basis_points", 0),
            ("strength_percent", 100),
            ("tint_percent", 100),
            ("tint_red", 128),
            ("tint_green", 128),
            ("tint_blue", 128),
        ],
    );
    // Bright writes the tint to the blur source. Glow then adds that stored
    // value, which puts this sample exactly halfway between two f16 values.
    let light = f16::from_f64(2.0 * grey).to_f64();
    let combined = f16::from_f64(2.0 + light).to_f64();
    close(
        render(&c, [2.0; 3], &[glow], None, hdr()).unwrap(),
        [combined; 3],
        0.0,
    );
    let black = working(4, 4, [0.0, 0.0, 0.0, 0.5]);
    let shadow = effect_with(
        3,
        "drop_shadow",
        &[
            ("distance_basis_points", 0),
            ("softness_basis_points", 0),
            ("opacity_percent", 100),
            ("shadow_red", 128),
            ("shadow_green", 128),
            ("shadow_blue", 128),
        ],
    );
    let rgba = c
        .render_transparent_with_reference((4, 4), &[layer(&black, &[shadow])], None, hdr())
        .unwrap()
        .image
        .pixels;
    close(first_rgb(&rgba), [grey * 0.25; 3], 0.0001);
    assert_eq!(rgba[3].to_bits(), 0.75_f32.to_bits());
}

#[test]
fn hdr_partial_key_and_hidden_overflow_use_the_working_surface() {
    let Some(c) = fallback() else { return };
    let key = effect_with(
        1,
        "chroma_key",
        &[
            ("threshold_percent", 50),
            ("softness_percent", 100),
            ("spill_percent", 100),
        ],
    );
    let alpha = 0.132_483_8;
    let edge = render(&c, [0.05, 0.5, 0.05], &[key], None, hdr()).unwrap();
    close(
        edge,
        [0.05 * alpha, 0.080_793 * alpha, 0.05 * alpha],
        0.0002,
    );

    let front = linear_frame([1.0; 3]);
    let behind = linear_frame([32768.0; 3]);
    let stack = [exposure(2, 2000)];
    let layers = [layer(&behind, &stack), layer(&front, &[])];
    assert!(matches!(
        c.render_working_with_reference((4, 4), &layers, None, hdr()),
        Err(MediaError::NonFiniteRender { layer: 0, .. })
    ));
    let recover = [exposure(2, 2000), exposure(3, -3000)];
    close(
        render(&c, [32768.0; 3], &recover, None, hdr()).unwrap(),
        [16384.0; 3],
        0.0,
    );
}

#[test]
fn hdr_raw_mask_and_partial_qualifier_preserve_coverage() {
    let Some(c) = fallback() else { return };
    let frame = working(8, 8, [4.0, 4.0, 4.0, 0.5]);
    let mask = effect_with(
        1,
        "mask",
        &[
            ("shape_token", 2),
            ("width_percent", 50),
            ("height_percent", 50),
        ],
    );
    let partial = with_matte(
        qualifier(2, 9999, 10000),
        &[("matte_mix_basis_points", 5000)],
    );
    let effects = [mask, partial];
    let layers = [layer(&frame, &effects)];
    let proof = |reference, effect| {
        c.render_matte_with_reference(
            (8, 8),
            &layers,
            None,
            MatteRenderTarget {
                layer_index: 0,
                clip: ClipId(1),
                effect: EffectId(effect),
            },
            reference,
        )
        .unwrap()
    };
    let mask = proof(hdr(), 1);
    assert!(mask.contains(&255) && mask.contains(&0));
    assert_eq!(mask, proof(WorkingReference::default(), 1));
    assert_eq!(proof(hdr(), 2), vec![128; 64]);
    let image = c
        .render_transparent_with_reference((8, 8), &layers, None, hdr())
        .unwrap()
        .image;
    let (pixels, tail) = image.pixels.as_chunks::<4>();
    assert!(tail.is_empty());
    assert_eq!(pixels.len(), mask.len());
    for (coverage, pixel) in mask.into_iter().zip(pixels) {
        if matches!(coverage, 0 | 255) {
            let alpha = f64::from(coverage) / 510.0;
            close(first_rgb(pixel), [6.0 * alpha; 3], 0.0);
            assert_eq!(f64::from(pixel[3]).to_bits(), alpha.to_bits());
        }
    }
}

#[test]
fn hdr_normal_overlay_keeps_representable_highlights_in_either_order() {
    let Some(c) = fallback() else { return };
    let black = linear_frame([0.0; 3]);
    let composite = |layers: &[CompositorLayer<'_, WorkingFrame>]| {
        c.render_working_with_reference((4, 4), layers, None, hdr())
            .unwrap()
            .pixels
    };
    for (alpha, stops) in [(0.5, 1000), (0.25, 2000)] {
        let frame = working(4, 4, [32768.0, -32768.0, 0.5, alpha]);
        let grade = [exposure(1, stops)];
        let highlight = || layer(&frame, &grade);
        let cover = || layer(&black, &[]);
        let alone = composite(&[highlight()]);
        assert_eq!(alone, [32768.0, -32768.0, 0.5, 1.0].repeat(16));
        assert_eq!(
            composite(&[highlight(), cover()]),
            [0.0, 0.0, 0.0, 1.0].repeat(16)
        );
        assert_eq!(composite(&[cover(), highlight()]), alone);
    }
}

#[test]
fn hdr_normal_overlay_keeps_nested_grades_and_fractional_coverage() {
    let Some(c) = fallback() else { return };
    let frame = working(4, 4, [32768.0, -32768.0, 0.5, 0.25]);
    let leaf = Picture::new(&frame);
    let inner = [exposure(1, 1000)];
    let clear = working(4, 4, [0.0; 4]);
    let clear = Picture::new(&clear);
    let inner_layers = [layer(&clear, &[]), layer(&leaf, &inner)];
    let shot = Picture {
        shot: Some(&inner_layers),
        ..leaf
    };
    let outer = [exposure(2, 1000)];
    let below = working(4, 4, [4.0, -4.0, 2.0, 0.5]);
    let background = Picture::new(&below);
    let layers = [layer(&background, &[]), layer(&shot, &outer)];
    let image = c
        .render_transparent_with_reference((4, 4), &layers, None, hdr())
        .unwrap()
        .image;
    assert_eq!(image.pixels, [32768.0, -32768.0, 1.25, 0.625].repeat(16));
    assert_eq!(c.accumulator_copies(), 2);
    let raster = Raster {
        domain: GradeDomain::new(hdr()).unwrap(),
        ..Raster::frame(4, 4)
    };
    let mut staged = FrameResources::default();
    c.stage_frame(raster, &layers, None, None, &mut staged)
        .unwrap();
    let copies = staged.snapshots.iter().filter(|(shape, _)| !shape.drawn);
    assert_eq!(copies.count(), 1);
    c.release_layer_textures(staged);
}

#[test]
fn hdr_normal_overlay_rounds_ungraded_midpoints_to_even() {
    let Some(c) = fallback() else { return };
    let ulp = 1.0 / 1024.0;
    let below = linear_frame([1.0, 1.0, -1.0]);
    let frame = working(4, 4, [1.0 + ulp, 1.0 + 3.0 * ulp, -1.0 - 3.0 * ulp, 0.5]);
    let layers = [layer(&below, &[]), layer(&frame, &[])];
    let image = c
        .render_working_with_reference((4, 4), &layers, None, hdr())
        .unwrap();
    let even = 1.0 + 2.0 * ulp;
    assert_eq!(image.pixels, [1.0, even, -even, 1.0].repeat(16));
}

#[test]
fn hdr_normal_overlay_checks_the_rounded_sum_even_when_hidden() {
    let Some(c) = fallback() else { return };
    let frame = working(4, 4, [32768.0, 0.0, 0.0, 0.5]);
    let grade = [exposure(1, 1000)];
    let limit = linear_frame([65472.0; 3]);
    let over = linear_frame([65504.0; 3]);
    let cover = linear_frame([0.0; 3]);
    let layers = [layer(&over, &[]), layer(&frame, &grade), layer(&cover, &[])];
    assert!(matches!(
        c.render_working_with_reference((4, 4), &layers, None, hdr()),
        Err(MediaError::NonFiniteRender { layer: 1, .. })
    ));
    let layers = [layer(&limit, &[]), layer(&frame, &grade)];
    let image = c
        .render_working_with_reference((4, 4), &layers, None, hdr())
        .unwrap();
    assert_eq!(image.pixels, [65504.0, 32736.0, 32736.0, 1.0].repeat(16));

    // 65512 rounds down to the largest finite half. The hidden 65520 above
    // instead rounds up to infinity.
    let below = linear_frame([65440.0; 3]);
    let frame = working(4, 4, [32768.0, 0.0, 0.0, 0.75]);
    let layers = [layer(&below, &[]), layer(&frame, &grade)];
    let image = c
        .render_working_with_reference((4, 4), &layers, None, hdr())
        .unwrap();
    assert_eq!(image.pixels, [65504.0, 16360.0, 16360.0, 1.0].repeat(16));
}

#[test]
fn hdr_feathered_mask_multiplies_the_graded_overlay_and_its_alpha() {
    let Some(c) = fallback() else { return };
    let frame = working(8, 8, [4.0, -0.5, 0.125, 0.5]);
    let clear = working(8, 8, [0.0; 4]);
    let effects = [
        exposure(1, 1000),
        effect_with(
            2,
            "mask",
            &[
                ("shape_token", 1),
                ("width_percent", 50),
                ("height_percent", 100),
                ("feather_percent", 100),
            ],
        ),
    ];
    let layers = [layer(&clear, &[]), layer(&frame, &effects)];
    let mask = c
        .render_matte_with_reference(
            (8, 8),
            &layers,
            None,
            MatteRenderTarget {
                layer_index: 1,
                clip: ClipId(1),
                effect: EffectId(2),
            },
            hdr(),
        )
        .unwrap();
    let image = c
        .render_transparent_with_reference((8, 8), &layers, None, hdr())
        .unwrap()
        .image;
    let row = 3 * 8;
    assert_eq!(&mask[row..row + 8], &[0, 0, 128, 255, 255, 128, 0, 0]);
    for x in [2, 5] {
        let offset = 4 * (row + x);
        assert_eq!(
            &image.pixels[offset..offset + 4],
            &[2.0, -0.25, 0.0625, 0.25]
        );
    }
}

#[test]
fn four_affine_foreign_looks_round_only_after_the_last_mix() {
    let Some(c) = fallback() else { return };
    let source = mapped_cube(2, |[r, g, b]| [0.25 + 0.5 * b, 0.875 - 0.75 * g, 0.5 * r]);
    let luts = TestLuts::build("cc8-repeated", &[source]);
    let effects: Vec<_> = (1..=4).map(|id| creative_look(id, 1, 1, 3750)).collect();
    let input = [-0.25, 2.0, 0.0625];
    let gpu = render(&c, input, &effects, Some(luts.library()), hdr()).unwrap();
    let look = |v| expected_look(v, WorkingSpace::Hdr2020, WorkingSpace::Sdr709, 1, 0.375);
    let store = |rgb: [f64; 3]| rgb.map(|x| f16::from_f64(x).to_f64());
    let mut fused = input.map(f64::from);
    let mut rounded_each = fused;
    for _ in &effects {
        fused = look(fused);
        rounded_each = store(look(rounded_each));
    }
    let expected = store(fused);
    assert!((rounded_each[1] - expected[1]).abs() >= 1.0 / 1024.0);
    close(gpu, expected, 0.0);
}

#[test]
fn hdr_normal_overlay_blends_the_finished_blur_once() {
    let Some(c) = fallback() else { return };
    let frame = working(4, 4, [32768.0, 0.0, 0.5, 0.5]);
    let below = working(4, 4, [0.0, 1.0, 0.0, 0.5]);
    let effects = [
        exposure(1, 1000),
        effect_with(2, "gaussian_blur", &[("radius_basis_points", 2000)]),
    ];
    let layers = [layer(&below, &[]), layer(&frame, &effects)];
    let image = c
        .render_transparent_with_reference((4, 4), &layers, None, hdr())
        .unwrap()
        .image;
    assert_eq!(image.pixels, [32768.0, 0.25, 0.5, 0.75].repeat(16));
}
