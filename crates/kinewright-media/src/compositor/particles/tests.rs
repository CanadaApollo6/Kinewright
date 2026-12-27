use half::f16;
use kinewright_core::{
    BT709_TO_BT2020_F64, BlendMode, Effect, MatteChannel, PARTICLE_EFFECT, ParticleLook,
    ParticlePreset, Rational, TimeCode, TrackId, WorkingReference, WorkingSpace, reference,
};

use super::motion::{Instance, instances};
use crate::{
    compositor::{
        CompositeSource, Compositor, CompositorInput, CompositorLayer, LayerMode, MatteSource,
        OUTPUT_FORMAT, ledger_probes,
    },
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{effect, opacity},
    timeline::TransitionRenderParams,
};

const AT: TimeCode = TimeCode(27);

fn rate() -> Rational {
    Rational::new(24_000, 1001).unwrap()
}

fn references() -> [WorkingReference; 2] {
    [
        WorkingReference::default(),
        WorkingReference {
            space: WorkingSpace::Hdr2020,
            peak_nits: 4000,
            ..WorkingReference::default()
        },
    ]
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Field(ParticlePreset),
    Image(&'a [[f16; 4]]),
    Shot(&'a Input<'a>, &'a [Effect]),
}

#[derive(Clone, Copy)]
struct Input<'a> {
    size: (u32, u32),
    source: Source<'a>,
    matte: Option<(&'a Self, &'a [Effect])>,
}

impl CompositorInput for Input<'_> {
    const FORMAT: wgpu::TextureFormat = OUTPUT_FORMAT;
    const BYTES_PER_PIXEL: u32 = 8;
    const LINEAR: bool = true;

    fn width(&self) -> u32 {
        self.size.0
    }

    fn height(&self) -> u32 {
        self.size.1
    }

    fn upload_bytes(&self) -> Vec<u8> {
        match self.source {
            Source::Image(pixels) => bytemuck::cast_slice(pixels).to_vec(),
            _ => panic!("procedural layers must never upload a picture"),
        }
    }

    fn particles(&self) -> Option<(ParticlePreset, TimeCode, Rational)> {
        match self.source {
            Source::Field(preset) => Some((preset, AT, rate())),
            _ => None,
        }
    }

    fn composite(&self) -> Option<CompositeSource<'_, Self>> {
        match self.source {
            Source::Shot(source, effects) => Some(CompositeSource {
                resolution: self.size,
                layers: vec![layer(source, effects)],
            }),
            _ => None,
        }
    }

    fn matte(&self) -> Option<MatteSource<'_, Self>> {
        self.matte.map(|(source, effects)| MatteSource {
            track: TrackId(1),
            channel: MatteChannel::Alpha,
            invert: false,
            layer: Some(layer(source, effects)),
        })
    }
}

fn layer<'a>(frame: &'a Input<'a>, effects: &'a [Effect]) -> CompositorLayer<'a, Input<'a>> {
    CompositorLayer {
        frame,
        effects,
        transition: TransitionRenderParams::default(),
        mode: LayerMode::NORMAL,
    }
}

fn field(size: (u32, u32), preset: ParticlePreset) -> Input<'static> {
    Input {
        size,
        source: Source::Field(preset),
        matte: None,
    }
}

fn emitter(look: ParticleLook) -> Effect {
    Effect {
        parameters: look.parameters(),
        ..effect(1, PARTICLE_EFFECT, &[])
    }
}

fn centered(preset: ParticlePreset, amount: i64) -> ParticleLook {
    ParticleLook {
        amount,
        x_basis_points: 5000,
        y_basis_points: 5000,
        line_basis_points: 0,
        size_basis_points: 1800,
        speed_basis_points: 0,
        gravity_basis_points: 0,
        lifetime_ms: 200,
        red: 223,
        green: 117,
        blue: 7,
        ..preset.look()
    }
}

#[test]
fn a_generated_layer_never_uploads_pixels_and_zero_amount_leaves_no_trace() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let preset = ParticlePreset::Confetti;
    let input = field((51, 39), preset);
    for count in [4, 0, 4] {
        let effects = [emitter(centered(preset, count))];
        let before = compositor.full_frame_readbacks();
        let rgba = compositor
            .render_transparent(input.size, &[layer(&input, &effects)], None)
            .unwrap()
            .image
            .pixels;
        assert_eq!(compositor.full_frame_readbacks() - before, 1);
        assert_eq!(rgba.iter().all(|&v| v == 0.0), count == 0);
    }
}

fn linear_tint(particle: Instance, working: WorkingReference) -> [f64; 3] {
    let [r, g, b, _] = particle.tint.map(f64::from);
    let linear = [r, g, b].map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    if working.space == WorkingSpace::Sdr709 {
        return linear;
    }
    let rgb = reference::apply_matrix(BT709_TO_BT2020_F64, linear).unwrap();
    let y = 0.2627 * rgb[0] + 0.678 * rgb[1] + 0.0593 * rgb[2];
    let gamma = reference::hlg_gamma(f64::from(working.peak_nits)).unwrap();
    if y > 0.0 {
        rgb.map(|v| v * y.powf(gamma.recip() - 1.0))
    } else {
        rgb
    }
}

// Evaluate every pixel without projecting or clipping triangles. Motion has its own oracle.
fn coverage(preset: ParticlePreset, particle: Instance, x: f64, y: f64) -> f64 {
    let [cx, cy] = particle.center.map(f64::from);
    let [dx, dy] = particle.axis.map(f64::from);
    let [length, width] = particle.radii.map(f64::from);
    let along = ((x - cx) * dx + (y - cy) * dy).abs();
    let across = ((y - cy) * dx - (x - cx) * dy).abs();
    let soft = |distance: f64| {
        let inside = (1.0 - distance).clamp(0.0, 1.0);
        inside.powi(2) * (3.0 - 2.0 * inside)
    };
    match preset {
        ParticlePreset::Confetti => {
            let overlap =
                |at: f64, radius: f64| ((at + 0.5).min(radius) - (at - 0.5).max(-radius)).max(0.0);
            overlap(along, length) * overlap(across, width)
        }
        ParticlePreset::Sparks => {
            let nearest = along.min(length - width);
            let distance = across.hypot(along - nearest);
            soft(distance - width + 0.5)
        }
        ParticlePreset::Dust | ParticlePreset::Snow | ParticlePreset::Embers => {
            soft((along / length).hypot(across / width))
        }
    }
}

fn control(
    size: (u32, u32),
    preset: ParticlePreset,
    look: ParticleLook,
    working: WorkingReference,
) -> Vec<[f64; 4]> {
    let mut image = vec![[0.0; 4]; (size.0 * size.1) as usize];
    for particle in instances(preset, look, AT, rate(), size).unwrap() {
        let [r, g, b] = linear_tint(particle, working);
        for y in 0..size.1 {
            for x in 0..size.0 {
                let share = coverage(preset, particle, f64::from(x) + 0.5, f64::from(y) + 0.5);
                let alpha = share * f64::from(particle.tint[3]);
                let pixel = &mut image[(y * size.0 + x) as usize];
                for (below, value) in pixel.iter_mut().zip([r, g, b, 1.0]) {
                    *below = *below * (1.0 - alpha) + value * alpha;
                }
            }
        }
    }
    image
}

fn assert_clear_outside(actual: &[f32], support: &[[f64; 4]]) {
    assert_eq!(actual.len(), support.len() * 4);
    let mut clear = 0;
    for (index, (pixel, light)) in actual.as_chunks::<4>().0.iter().zip(support).enumerate() {
        if light.iter().all(|&v| v == 0.0) {
            assert!(
                pixel.iter().all(|&v| v == 0.0),
                "untouched pixel {index}: {pixel:?}"
            );
            clear += 1;
        }
    }
    assert!(clear > 0);
}

fn compare(actual: &[f32], expected: &[[f64; 4]], tolerance: f64) -> f64 {
    assert_eq!(actual.len(), expected.len() * 4);
    let mut worst = 0.0_f64;
    for (index, (pixel, control)) in actual.as_chunks::<4>().0.iter().zip(expected).enumerate() {
        for (&v, &target) in pixel.iter().zip(control) {
            let error = (f64::from(v) - target).abs();
            assert!(
                error <= tolerance,
                "pixel {index}: {pixel:?} vs {control:?}, error {error} > {tolerance}"
            );
            worst = worst.max(error);
        }
    }
    worst
}

#[test]
fn every_preset_matches_linear_rgba_at_edges_small_sizes_and_overlaps() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let size = (73, 61);
    for working in references() {
        for preset in ParticlePreset::ALL {
            let input = field(size, preset);
            let one = centered(preset, 1);
            let moving = ParticleLook {
                speed_basis_points: 36_000,
                shutter_degrees: 360,
                lifetime_ms: 50,
                ..one
            };
            let clipped = ParticleLook {
                x_basis_points: 0,
                y_basis_points: 10_000,
                ..one
            };
            let tiny = ParticleLook {
                x_basis_points: 4932,
                y_basis_points: 5082,
                size_basis_points: 100,
                ..one
            };
            for look in [one, clipped, tiny, moving, centered(preset, 4)] {
                let expected = control(size, preset, look, working);
                let actual = compositor
                    .render_transparent_with_reference(
                        size,
                        &[layer(&input, &[emitter(look)])],
                        None,
                        working,
                    )
                    .unwrap();
                assert!(
                    actual
                        .image
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[3] > 0.0 && p[3] < 1.0)
                );
                let tolerance = if look.amount == 1 { 0.002 } else { 0.004 };
                assert_clear_outside(&actual.image.pixels, &expected);
                let worst = compare(&actual.image.pixels, &expected, tolerance);
                println!(
                    "{preset:?} {:?} count={} size={} x={} speed={} max_abs={worst:.8}",
                    working.space,
                    look.amount,
                    look.size_basis_points,
                    look.x_basis_points,
                    look.speed_basis_points
                );
            }
        }
    }
}

fn over_opaque(mode: BlendMode, [r, g, b, a]: [f64; 4]) -> [f64; 4] {
    let mut result = [0.25, 0.5, 0.75, 1.0];
    if a > 0.0 {
        for (back, value) in result.iter_mut().zip([r, g, b]) {
            let below = *back;
            let top = value / a;
            let blended = match mode {
                BlendMode::Normal => top,
                BlendMode::Add => top + below,
                BlendMode::Multiply => top * below,
                BlendMode::Darken => top.min(below),
                BlendMode::Lighten => top.max(below),
                BlendMode::Screen => top + below - top * below,
                BlendMode::Overlay if below <= 0.5 => 2.0 * top * below,
                BlendMode::Overlay => 1.0 - 2.0 * (1.0 - top) * (1.0 - below),
            };
            *back = below + (blended - below) * a;
        }
    }
    result
}

#[test]
fn all_blends_apply_once_to_the_finished_field() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let preset = ParticlePreset::Confetti;
    let input = field((67, 47), preset);
    let plate =
        vec![[0.25, 0.5, 0.75, 1.0].map(f16::from_f32); (input.width() * input.height()) as usize];
    let background = Input {
        source: Source::Image(&plate),
        ..input
    };
    let look = centered(preset, 4);
    let effects = [emitter(look)];
    for working in references() {
        let source = control(input.size, preset, look, working);
        for mode in BlendMode::ALL {
            let mut top = layer(&input, &effects);
            top.mode.blend = mode;
            let frame = compositor
                .render_working_with_reference(
                    input.size,
                    &[layer(&background, &[]), top],
                    None,
                    working,
                )
                .unwrap();
            let expected: Vec<_> = source.iter().map(|&p| over_opaque(mode, p)).collect();
            let worst = compare(&frame.pixels, &expected, 0.006);
            println!("{mode:?} {:?} max_abs={worst:.8}", working.space);
        }
    }
}

#[test]
fn a_failed_frame_keeps_the_particle_allocations_until_completion() {
    use crate::compositor::{FrameResources, Raster, UNIFORM_SIZE, grade_buffer_bytes};

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let size = (53, 41);
    let preset = ParticlePreset::Snow;
    let input = field(size, preset);
    let invalid = field((0, size.1), preset);
    let effects = [emitter(centered(preset, 4096))];
    let empty = [emitter(centered(preset, 0))];
    compositor
        .render_working(size, &[layer(&input, &effects), layer(&input, &empty)])
        .unwrap();
    let baseline = gpu.ledger().live_bytes();
    assert_eq!(baseline, ledger_probes::inventory(&compositor));
    let mut frame = FrameResources::default();
    let layers = [layer(&input, &effects), layer(&invalid, &effects)];
    assert!(
        compositor
            .stage_frame(
                Raster::frame(size.0, size.1),
                &layers,
                None,
                None,
                &mut frame
            )
            .is_err()
    );
    assert_eq!(frame.particles[0].tiles, [9; 8]);
    let particle_bytes = 2 * (16 + 40 * 4096 + 8 * 9 * 72);
    assert_eq!(
        frame.buffers.iter().map(|b| b.size()).sum::<u64>(),
        particle_bytes
    );
    assert_eq!(frame.snapshots[0].1.1, 8 * u64::from(size.0 * size.1));
    let charged = gpu.ledger().live_bytes();
    let ordinary = UNIFORM_SIZE + grade_buffer_bytes(&effects).unwrap().len() as u64;
    assert_eq!(charged - baseline, particle_bytes + 2 * ordinary);
    compositor.retire_failed(frame, |_, _| Err(wgpu::PollError::Timeout));
    assert_eq!(gpu.ledger().live_bytes(), charged);
    assert_eq!(charged, ledger_probes::inventory(&compositor));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    compositor.sweep_retired();
    assert!(gpu.ledger().live_bytes() <= baseline);
    assert_eq!(
        gpu.ledger().live_bytes(),
        ledger_probes::inventory(&compositor)
    );
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

fn pixels(control: &[[f64; 4]]) -> Vec<[f16; 4]> {
    control
        .iter()
        .map(|&[r, g, b, a]| {
            if a > 0.0 {
                [r / a, g / a, b / a, a].map(f16::from_f64)
            } else {
                [f16::ZERO; 4]
            }
        })
        .collect()
}

#[test]
fn nested_particles_and_particle_mattes_follow_the_picture_pipeline() {
    use crate::carrier::Carrier;

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let size = (72, 48);
    let field_preset = ParticlePreset::Confetti;
    let matte_preset = ParticlePreset::Snow;
    let look = centered(field_preset, 4);
    let matte_look = centered(matte_preset, 3);
    let picture = field(size, field_preset);
    let matte = field(size, matte_preset);
    let effects = [
        emitter(look),
        effect(2, "primary_correction", &[("exposure_milli_stops", 500)]),
        opacity(3, 70),
        effect(4, "transform", &[("x_percent", 1)]),
        effect(
            5,
            "mask",
            &[("width_percent", 12), ("center_x_percent", 54)],
        ),
        effect(
            6,
            "glow",
            &[
                ("threshold_percent", 0),
                ("radius_basis_points", 750),
                ("strength_percent", 100),
            ],
        ),
    ];
    let matte_effects = [emitter(matte_look)];
    for working in references() {
        let render = |source: Source<'_>, stencil: &Input<'_>| {
            let inner = Input {
                size,
                source,
                matte: Some((stencil, &matte_effects)),
            };
            let shot = Input {
                size,
                source: Source::Shot(&inner, &effects),
                matte: None,
            };
            let mut outer = layer(&shot, &[]);
            outer.transition.alpha = 0.75;
            outer.transition.carrier = Some(Carrier {
                rows: [1.0, 0.0, 0.125, 0.0, 1.0, -0.125],
            });
            let before = compositor.full_frame_readbacks();
            let image = compositor
                .render_transparent_with_reference((85, 61), &[outer], None, working)
                .unwrap();
            assert_eq!(compositor.full_frame_readbacks() - before, 1);
            assert!(image.has_glow);
            image.image.pixels
        };
        let actual = render(picture.source, &matte);
        assert!(actual.as_chunks::<4>().0.iter().any(|p| p[3] > 0.05));
        assert!(
            actual
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] == 0.0 && p[0] > 0.0)
        );
        let mut source = pixels(&control(size, field_preset, look, working));
        let mut stencil = pixels(&control(size, matte_preset, matte_look, working));
        let from_cpu = |source: &[[f16; 4]], stencil: &[[f16; 4]]| {
            // A 1:1 shot premultiplies the CPU picture before the fractional
            // transform. Filtering straight RGB first would darken the edges.
            let cpu_picture = Input {
                source: Source::Image(source),
                ..picture
            };
            let cpu_matte = Input {
                source: Source::Image(stencil),
                ..matte
            };
            render(Source::Shot(&cpu_picture, &[]), &cpu_matte)
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p.map(f64::from))
                .collect::<Vec<_>>()
        };
        let expected = from_cpu(&source, &stencil);
        // Half-float rounding can erase the last bit of a halo. Light the same
        // silhouettes at full white to identify pixels the glow cannot reach.
        for pixel in source.iter_mut().chain(&mut stencil) {
            if pixel[3] > f16::ZERO {
                *pixel = [f16::ONE; 4];
            }
        }
        let support = from_cpu(&source, &stencil);
        assert_clear_outside(&actual, &support);
        let worst = compare(&actual, &expected, 0.006);
        println!(
            "particle matte and glow {:?} max_abs={worst:.8}",
            working.space
        );
    }
}

#[test]
fn faint_overlaps_still_build_up_coverage_at_the_particle_limit() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let size = (73, 61);
    let preset = ParticlePreset::Snow;
    let look = ParticleLook {
        size_basis_points: 9,
        ..centered(preset, 4096)
    };
    let input = field(size, preset);
    for working in references() {
        let mut expected = [0.0; 4];
        for particle in instances(preset, look, AT, rate(), size).unwrap() {
            let [r, g, b] = linear_tint(particle, working);
            let alpha = f64::from(particle.tint[3]) * coverage(preset, particle, 36.5, 30.5);
            for (below, value) in expected.iter_mut().zip([r, g, b, 1.0]) {
                *below = *below * (1.0 - alpha) + value * alpha;
            }
        }
        assert!(expected[3] > 0.8);
        let actual = compositor
            .render_transparent_with_reference(
                size,
                &[layer(&input, &[emitter(look)])],
                None,
                working,
            )
            .unwrap();
        let center = actual.image.pixels.as_chunks::<4>().0[30 * 73 + 36];
        let worst = compare(&center, &[expected], 0.004);
        println!(
            "dense snow {:?} {center:?} vs {expected:?} max_abs={worst:.8}",
            working.space
        );
    }
}

#[test]
fn packed_tiles_keep_slot_order_and_support_through_a_partial_batch() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let size = (21, 17);
    for working in references() {
        for preset in [ParticlePreset::Confetti, ParticlePreset::Sparks] {
            let look = ParticleLook {
                x_basis_points: 3725,
                y_basis_points: 4625,
                line_basis_points: 7200,
                speed_basis_points: 3200,
                size_basis_points: 735,
                ..centered(preset, 545)
            };
            let expected = control(size, preset, look, working);
            assert!(expected.iter().any(|rgba| rgba[3] > 0.75));
            let input = field(size, preset);
            let actual = compositor
                .render_transparent_with_reference(
                    size,
                    &[layer(&input, &[emitter(look)])],
                    None,
                    working,
                )
                .unwrap();
            assert_clear_outside(&actual.image.pixels, &expected);
            let worst = compare(&actual.image.pixels, &expected, 0.004);
            println!("dense {preset:?} {:?} max_abs={worst:.8}", working.space);
        }
    }
}

#[test]
fn diagonal_sparks_visit_a_strip_of_tiles_at_the_particle_limit() {
    let preset = ParticlePreset::Sparks;
    let look = ParticleLook {
        direction_tenths: 450,
        speed_basis_points: 36_000,
        shutter_degrees: 360,
        lifetime_ms: 50,
        size_basis_points: 1,
        spread_tenths: 0,
        ..centered(preset, 4096)
    };
    let field = instances(preset, look, AT, Rational::new(1, 1).unwrap(), (4096, 4096)).unwrap();
    let tiles = super::tiles::bin(&field, 4096, 4096);
    let cells_per_side = 4096_u32.div_ceil(tiles.edge);
    let overlaps = tiles
        .instances
        .iter()
        .map(super::tiles::Tile::population)
        .sum::<u32>();
    let visits = u64::from(overlaps) * u64::from(tiles.edge).pow(2);
    println!("diagonal sparks {overlaps} occupied particle tiles, {visits} candidate fragments");
    assert!(overlaps <= 4 * 4096 * cells_per_side);
    assert!(overlaps >= 4096 * cells_per_side);
}
