use std::sync::Arc;

use glam::{DVec2, DVec3, Mat4, Vec3};
use image::{Rgba, RgbaImage};
use kinewright_core::{ModelLook, WorkingReference, WorkingSpace};

use crate::{
    compositor::{Compositor, CompositorInput, CompositorLayer, LayerMode, OUTPUT_FORMAT},
    gpu_test_support::fixture_gpu_or_skip,
    model::{Draw, Material, ModelFrame, Primitive, Texture, Vertex, Wrap},
    timeline::TransitionRenderParams,
};

struct Input {
    size: (u32, u32),
    frame: ModelFrame,
}

impl CompositorInput for Input {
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
        panic!("model layers have no CPU image")
    }

    fn model(&self) -> Option<&ModelFrame> {
        Some(&self.frame)
    }
}

impl Input {
    fn new(primitives: Vec<Primitive>, images: Vec<RgbaImage>) -> Self {
        let mut scene = crate::model::decode(&crate::model_fixture(), &|| false).unwrap();
        scene.images = images;
        scene.primitives = primitives;
        let draws = (0..scene.primitives.len())
            .map(|primitive| Draw {
                primitive,
                transform: Mat4::IDENTITY,
                mirrored: false,
            })
            .collect();
        Self {
            size: (101, 81),
            frame: ModelFrame {
                camera: None,
                exposure: None,
                floor: None,
                scene: Arc::new(scene),
                draws,
                look: ModelLook {
                    light_basis_points: 0,
                    surround_basis_points: 0,
                    ..ModelLook::default()
                },
            },
        }
    }

    fn layer(&self) -> CompositorLayer<'_, Self> {
        CompositorLayer {
            frame: self,
            effects: &[],
            mode: LayerMode::NORMAL,
            transition: TransitionRenderParams::default(),
        }
    }

    fn render(&self, compositor: &Compositor, working: WorkingReference) -> Vec<f32> {
        let before = compositor.full_frame_readbacks();
        let image = compositor
            .render_transparent_with_reference(self.size, &[self.layer()], None, working)
            .unwrap()
            .image;
        assert_eq!(compositor.full_frame_readbacks() - before, 1);
        image.pixels
    }

    fn pixel(&self, pixels: &[f32], x: u32, y: u32) -> [f32; 4] {
        pixels.as_chunks::<4>().0[(y * self.size.0 + x) as usize]
    }
}

fn triangle(emissive: [f32; 3]) -> Primitive {
    let vertices = [[-0.8, -0.6, 0.0], [0.8, -0.6, 0.0], [0.0, 0.9, 0.0]]
        .map(|position| Vertex {
            position,
            normal: [0.0, 0.0, 1.0],
            color: [1.0; 4],
            uv0: [0.5 + position[0], 0.5 + position[1]],
            uv1: [0.5 + position[0], 0.5 - position[1]],
            ..Vertex::default()
        })
        .to_vec();
    Primitive {
        vertices,
        indices: vec![0, 1, 2],
        material: Material {
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            emissive,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha_cutoff: None,
            double_sided: false,
            color_map: None,
            metallic_roughness_map: None,
            normal_map: None,
            emissive_map: None,
            occlusion_map: None,
        },
    }
}

fn texture(image: usize, uv: u32) -> Texture {
    Texture {
        image,
        uv,
        wrap_s: Wrap::Clamp,
        wrap_t: Wrap::Clamp,
        nearest: true,
    }
}

fn check(actual: [f32; 4], expected: [f64; 4]) -> f64 {
    let mut worst = 0.0_f64;
    for (i, (sample, target)) in actual.into_iter().zip(expected).enumerate() {
        let tolerance = if i == 3 {
            0.001
        } else {
            0.006 + 0.01 * target.abs()
        };
        let error = (f64::from(sample) - target).abs();
        worst = worst.max(error);
        assert!(
            error <= tolerance,
            "component {i} of {actual:?} vs {expected:?}, tolerance {tolerance}"
        );
    }
    worst
}

#[test]
fn cutout_texels_reveal_the_rear_surface_in_either_draw_order() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut face = triangle([1.0; 3]);
    face.material.color_map = Some(texture(0, 1));
    face.material.emissive_map = Some(texture(0, 1));
    face.material.alpha_cutoff = Some(0.5);
    let mut map = RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 0]));
    map.put_pixel(0, 0, Rgba([255, 0, 0, 128]));
    map.put_pixel(1, 1, Rgba([0, 255, 0, 255]));
    let mut input = Input::new(vec![face, triangle([0.0, 0.0, 1.0])], vec![map]);
    Arc::make_mut(&mut input.frame.draws)[0].transform = Mat4::from_translation(Vec3::Z * 0.25);
    let first = input.render(&compositor, WorkingReference::default());
    for (x, y, expected) in [
        (46, 36, [1.0, 0.0, 0.0, 1.0]),
        (54, 36, [0.0, 0.0, 1.0, 1.0]),
        (46, 44, [0.0, 0.0, 1.0, 1.0]),
        (54, 44, [0.0, 1.0, 0.0, 1.0]),
        (0, 0, [0.0; 4]),
    ] {
        assert_eq!(
            input.pixel(&first, x, y).map(f32::to_bits),
            expected.map(f32::to_bits)
        );
    }
    Arc::make_mut(&mut input.frame.draws).reverse();
    let reversed = input.render(&compositor, WorkingReference::default());
    assert_eq!(first, reversed);
}

#[test]
fn reflected_nodes_preserve_winding_and_only_double_sided_backs_show() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    for double_sided in [false, true] {
        let mut face = triangle([1.0; 3]);
        face.material.double_sided = double_sided;
        let mut input = Input::new(vec![face], vec![]);
        for (matrix, covered) in [
            (Mat4::from_scale(Vec3::new(-0.6, 0.9, 1.0)), true),
            (Mat4::from_rotation_y(std::f32::consts::PI), double_sided),
        ] {
            let draw = &mut Arc::make_mut(&mut input.frame.draws)[0];
            draw.transform = matrix;
            draw.mirrored = matrix.determinant() < 0.0;
            let actual = input.render(&compositor, WorkingReference::default());
            assert_eq!(
                input.pixel(&actual, 50, 40).map(f32::to_bits),
                [f32::from(u8::from(covered)).to_bits(); 4]
            );
        }
    }
}

// Rotate point coordinates directly in each axis plane, then intersect the camera ray
// with the film plane. The sphere's apparent radius follows from its tangent cone.
fn screen(input: &Input, position: [f32; 3]) -> DVec2 {
    let [mut x, mut y, mut z] = position.map(f64::from);
    let (width, height) = (f64::from(input.size.0), f64::from(input.size.1));
    let look = input.frame.look;
    let control = |n| f64::from(i32::try_from(n).unwrap());
    let rotate = |a, b, angle| {
        let (sin, cos) = (control(angle) / 10.0).to_radians().sin_cos();
        (a * cos - b * sin, a * sin + b * cos)
    };
    (y, z) = rotate(y, z, look.rotation_x_tenths);
    (z, x) = rotate(z, x, look.rotation_y_tenths);
    (x, y) = rotate(x, y, look.rotation_z_tenths);
    let angle = (0.75 * width.min(height) / height * 12.0 / 50.0).atan();
    let scale = control(look.scale_basis_points) / 10000.0;
    let pixels = scale * height * control(look.lens_mm) / 24.0 / (angle.sin().recip() - z * scale);
    DVec2::new(
        width * control(look.x_basis_points) / 10000.0 + x * pixels,
        height * control(look.y_basis_points) / 10000.0 - y * pixels,
    )
}

fn coverage(corners: [DVec2; 3], origin: DVec2) -> Option<f64> {
    let mut covered = 0.0;
    for (x, y) in [(3, 1), (7, 3), (1, 5), (5, 7)] {
        let sample = origin + DVec2::new(f64::from(x), f64::from(y)) / 8.0;
        let mut inside = true;
        for i in 0..3 {
            let edge = (corners[(i + 1) % 3] - corners[i]).normalize();
            let distance = edge.perp_dot(sample - corners[i]);
            if distance.abs() < 0.01 {
                return None;
            }
            inside &= distance < 0.0;
        }
        if inside {
            covered += 0.25;
        }
    }
    Some(covered)
}

#[test]
fn projection_and_premultiplied_edges_match_four_sample_coverage() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = Input::new(vec![triangle([0.5, 0.25, 1.0])], vec![]);
    for size in [(101, 81), (81, 101)] {
        input.size = size;
        let default = input.frame.look;
        for look in [
            default,
            ModelLook {
                x_basis_points: 6800,
                y_basis_points: 3100,
                scale_basis_points: 12800,
                lens_mm: 63,
                rotation_x_tenths: -290,
                rotation_y_tenths: 320,
                rotation_z_tenths: 470,
                ..default
            },
        ] {
            input.frame.look = look;
            let vertices = &input.frame.scene.primitives[0].vertices;
            let corners = std::array::from_fn(|i| screen(&input, vertices[i].position));
            let actual = input.render(&compositor, WorkingReference::default());
            let mut worst = 0.0_f64;
            let mut edges = 0;
            let mut compared = 0;
            for y in 0..size.1 {
                for x in 0..size.0 {
                    let origin = DVec2::new(f64::from(x), f64::from(y));
                    if let Some(a) = coverage(corners, origin) {
                        let error = check(input.pixel(&actual, x, y), [0.5 * a, 0.25 * a, a, a]);
                        worst = worst.max(error);
                        edges += u32::from(a > 0.0 && a < 1.0);
                        compared += 1;
                    }
                }
            }
            println!(
                "size={size:?} lens={} pixels={compared} edges={edges} max_abs={worst:.8}",
                look.lens_mm
            );
            assert!(
                edges > 40 && compared > 8000,
                "{edges} edge pixels among {compared}"
            );
        }
        input.frame.look = default;
    }
}

fn working_color(linear: DVec3, working: WorkingReference) -> [f64; 4] {
    use kinewright_core::{BT709_TO_BT2020_F64, reference};
    let mut rgb = linear.to_array();
    if working.space == WorkingSpace::Hdr2020 {
        rgb = reference::apply_matrix(BT709_TO_BT2020_F64, rgb).unwrap();
        let y = 0.2627 * rgb[0] + 0.678 * rgb[1] + 0.0593 * rgb[2];
        let gamma = reference::hlg_gamma(f64::from(working.peak_nits)).unwrap();
        if y > 0.0 {
            rgb = rgb.map(|v| v * y.powf(gamma.recip() - 1.0));
        }
    }
    [rgb[0], rgb[1], rgb[2], 1.0]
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

fn decode(rgb: [u8; 3]) -> DVec3 {
    DVec3::from_array(rgb.map(|n| {
        let v = f64::from(n) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }))
}

// At the center pixel the camera ray is perpendicular to the unperturbed plane.
// Evaluate the correlated Smith term via the two masking functions.
fn studio_pixel(key: f64, surround: f64) -> DVec3 {
    let base = decode([220, 163, 77]) * DVec3::new(0.5, 0.8, 0.7) * DVec3::new(0.9, 0.6, 0.8);
    let metallic = 0.8 * 170.0 / 255.0;
    let roughness: f64 = 0.9 * 154.0 / 255.0;
    let occlusion = 1.0 - 0.75 * (1.0 - 85.0 / 255.0);
    let n = DVec3::new((183.0 - 127.5) * 0.7, (157.0 - 127.5) * 0.7, 253.0 - 127.5).normalize();
    let (sin_a, cos_a) = 37.0_f64.to_radians().sin_cos();
    let (sin_e, cos_e) = 23.0_f64.to_radians().sin_cos();
    let light = DVec3::new(sin_a * cos_e, sin_e, cos_a * cos_e);
    let half = (light + DVec3::Z).normalize();
    let fresnel = (1.0 - half.z).powi(5);
    let dielectric_fresnel = 0.04 + 0.96 * fresnel;
    let metal = base.lerp(DVec3::ONE, fresnel);
    let nl = n.dot(light);
    let nv = n.z;
    let slope = roughness.powi(4);
    let lambda = |cosine: f64| ((1.0 + slope * (cosine.powi(-2) - 1.0)).sqrt() - 1.0) / 2.0;
    let masking = (1.0 + lambda(nl) + lambda(nv)).recip();
    let distribution = slope / (1.0 + (slope - 1.0) * n.dot(half).powi(2)).powi(2);
    let glossy = distribution * masking / (4.0 * nv);
    let dielectric = (1.0 - dielectric_fresnel) * base * nl + dielectric_fresnel * glossy;
    let direct = dielectric.lerp(metal * glossy, metallic) / std::f64::consts::PI;
    let ambient =
        |y| DVec3::new(0.18, 0.15, 0.13).lerp(DVec3::new(0.54, 0.63, 0.78), f64::midpoint(y, 1.0));
    let reflected = 2.0 * nv * n - DVec3::Z;
    let panel = DVec3::new(-0.35, 0.75, 0.55).normalize();
    let spread = 1.0 + 12.0 * roughness.powi(2);
    let radiance = ambient(reflected.y * (1.0 - roughness))
        + 5.0 / spread * reflected.dot(panel).max(0.0).powf(48.0 / spread);
    let falloff = (1.0 - nv).powi(5);
    let dielectric_fresnel = 0.04 + ((1.0 - roughness).max(0.04) - 0.04) * falloff;
    let metal = base.lerp(base.max(DVec3::splat(1.0 - roughness)), falloff);
    let dielectric =
        ambient(n.y) * (1.0 - dielectric_fresnel) * base + radiance * dielectric_fresnel;
    let indirect = dielectric.lerp(radiance * metal, metallic);
    let emission = decode([64, 8, 117]) * DVec3::new(0.2, 0.6, 0.35);
    emission + key * direct + surround * occlusion * indirect
}

#[test]
fn textured_ggx_matches_linear_reference_with_supplied_and_derived_tangents() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    for supplied in [true, false] {
        let mut face = triangle([0.2, 0.6, 0.35]);
        for vertex in &mut face.vertices {
            vertex.color = [0.9, 0.6, 0.8, 0.3];
            if supplied {
                vertex.tangent = [1.0, 0.0, 0.0, 1.0];
            }
        }
        face.material = Material {
            base_color: [0.5, 0.8, 0.7, 0.4],
            metallic: 0.8,
            roughness: 0.9,
            normal_scale: 0.7,
            occlusion_strength: 0.75,
            color_map: Some(texture(0, 0)),
            metallic_roughness_map: Some(texture(1, 0)),
            normal_map: Some(texture(2, 0)),
            emissive_map: Some(texture(3, 0)),
            occlusion_map: Some(texture(1, 0)),
            ..face.material
        };
        let images = [
            [220, 163, 77, 255],
            [85, 154, 170, 255],
            [183, 157, 253, 255],
            [64, 8, 117, 255],
        ]
        .map(|rgba| RgbaImage::from_pixel(1, 1, Rgba(rgba)))
        .to_vec();
        let mut input = Input::new(vec![face], images);
        for working in references() {
            let mut worst = 0.0_f64;
            for (key, surround) in [(0, 0), (25000, 0), (0, 13000), (25000, 13000)] {
                input.frame.look = ModelLook {
                    light_azimuth_tenths: 370,
                    light_elevation_tenths: 230,
                    light_basis_points: i64::from(key),
                    surround_basis_points: i64::from(surround),
                    ..ModelLook::default()
                };
                let pixels = input.render(&compositor, working);
                let expected =
                    studio_pixel(f64::from(key) / 10000.0, f64::from(surround) / 10000.0);
                let error = check(
                    input.pixel(&pixels, 50, 40),
                    working_color(expected, working),
                );
                worst = worst.max(error);
            }
            println!(
                "GGX {:?} supplied_tangent={supplied} max_abs={worst:.8}",
                working.space
            );
        }
    }
}

#[test]
fn layers_share_uploads_and_clear_depth_before_compositing() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut front = Input::new(
        vec![triangle([0.0, 1.0, 0.0]), triangle([1.0, 0.0, 0.0])],
        vec![],
    );
    front.frame.draws = Arc::from([Draw {
        primitive: 0,
        transform: Mat4::from_translation(Vec3::Z),
        mirrored: false,
    }]);
    let mut back = Input {
        size: front.size,
        frame: front.frame.clone(),
    };
    back.frame.draws = Arc::from([Draw {
        primitive: 1,
        transform: Mat4::IDENTITY,
        mirrored: false,
    }]);
    let opacity = [crate::mo2_fixtures::opacity(1, 50)];
    let mut top = back.layer();
    top.effects = &opacity;
    let layers = [front.layer(), top];
    let before = compositor.full_frame_readbacks();
    let image = compositor
        .render_transparent(front.size, &layers, None)
        .unwrap()
        .image;
    check(front.pixel(&image.pixels, 50, 40), [0.5, 0.5, 0.0, 1.0]);
    assert_eq!(compositor.full_frame_readbacks() - before, 1);
    assert_eq!(Arc::strong_count(&front.frame.scene), 2);

    let (w, h) = front.size;
    for cold in [false, true] {
        if cold {
            compositor.clear_residency();
        }
        let (output, frame, encoder) = compositor.composite(w, h, &layers, None, None).unwrap();
        assert_eq!(
            frame
                .models
                .iter()
                .filter(|pass| pass.upload.is_some())
                .count(),
            usize::from(cold)
        );
        assert!(Arc::ptr_eq(
            &frame.models[0].targets,
            &frame.models[1].targets
        ));
        assert!(Arc::ptr_eq(
            &frame.models[0].geometry,
            &frame.models[1].geometry
        ));
        let (index, done) = compositor.submit_frame(encoder.finish(), &frame);
        compositor
            .gpu
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .unwrap();
        assert!(done.load(std::sync::atomic::Ordering::Acquire));
        compositor.finish_frame(output, frame);
    }
}

#[test]
fn geometry_expires_without_pinning_decoded_scenes_or_in_flight_allocations() {
    use crate::compositor::{FrameResources, Raster, ledger_probes};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let mut face = triangle([1.0; 3]);
    face.material.emissive_map = Some(texture(0, 0));
    let input = Input::new(
        vec![face],
        vec![RgbaImage::from_pixel(3, 2, Rgba([255; 4]))],
    );
    let (w, h) = input.size;
    let first = input.render(&compositor, WorkingReference::default());
    let retained = gpu.ledger().live_bytes();
    let targets = u64::from(w * h) * 4 * (8 + 4);
    let geometry = 3 * 72 + 3 * 4 + 3 * 2 * 4;
    assert!(compositor.maintenance_deadline().is_some());
    compositor.clear_residency();
    let ordinary = gpu.ledger().live_bytes();
    assert_eq!(ordinary, ledger_probes::inventory(&compositor));
    assert_eq!(retained, ordinary + targets + geometry);
    let mut frame = FrameResources::default();
    let invalid = Input {
        size: (0, h),
        frame: input.frame.clone(),
    };
    assert!(
        compositor
            .stage_frame(
                Raster::frame(w, h),
                &[input.layer(), invalid.layer()],
                None,
                None,
                &mut frame
            )
            .is_err()
    );
    let charged = gpu.ledger().live_bytes();
    let mesh_upload = 3 * 72 + 3 * 4;
    let texture_upload = 2 * 256;
    let draw = 2 * 256;
    let layer = 2
        * (crate::compositor::UNIFORM_SIZE
            + crate::compositor::grade_buffer_bytes(&[]).unwrap().len() as u64);
    assert_eq!(
        charged,
        ordinary
            + compositor.validity_stride * 2
            + targets
            + geometry
            + mesh_upload
            + texture_upload
            + draw
            + layer
    );
    compositor.retire_failed(frame, |_, _| Err(wgpu::PollError::Timeout));
    compositor.clear_residency();
    assert_eq!(gpu.ledger().live_bytes(), charged);
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    compositor.sweep_retired();
    assert_eq!(
        gpu.ledger().live_bytes(),
        ledger_probes::inventory(&compositor)
    );
    assert_eq!(
        first,
        input.render(&compositor, WorkingReference::default())
    );
    drop(invalid);
    let weak = Arc::downgrade(&input.frame.scene);
    drop(input);
    assert!(weak.upgrade().is_none());
    compositor.maintain();
    let after_drop = gpu.ledger().live_bytes();
    compositor.clear_residency();
    assert_eq!(after_drop, gpu.ledger().live_bytes() + targets);
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

#[test]
fn material_address_modes_and_linear_filtering_apply_before_graphic_conversion() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let map = RgbaImage::from_fn(2, 2, |x, y| {
        Rgba([u8::from(x == 1) * 255, u8::from(y == 1) * 255, 255, 255])
    });
    for (s, t, nearest, coords, rgb) in [
        (
            Wrap::Repeat,
            Wrap::Mirror,
            true,
            [1.25, -0.75],
            DVec3::new(0.0, 1.0, 1.0),
        ),
        (
            Wrap::Mirror,
            Wrap::Repeat,
            true,
            [1.25, -0.75],
            DVec3::new(1.0, 0.0, 1.0),
        ),
        (
            Wrap::Clamp,
            Wrap::Clamp,
            false,
            [0.5, 0.5],
            DVec3::new(0.5, 0.5, 1.0),
        ),
        (Wrap::Clamp, Wrap::Clamp, false, [1.25, 1.75], DVec3::ONE),
    ] {
        let mut face = triangle([1.0; 3]);
        for v in &mut face.vertices {
            v.uv0 = coords;
        }
        face.material.emissive_map = Some(Texture {
            wrap_s: s,
            wrap_t: t,
            nearest,
            ..texture(0, 0)
        });
        let input = Input::new(vec![face], vec![map.clone()]);
        for working in references() {
            let pixels = input.render(&compositor, working);
            check(input.pixel(&pixels, 50, 40), working_color(rgb, working));
        }
    }
}

#[test]
fn residency_evicts_the_cold_scene_and_never_reuses_an_unsubmitted_upload() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let inputs: Vec<_> = (0..=super::MAX_SCENES)
        .map(|_| Input::new(vec![triangle([1.0; 3])], vec![]))
        .collect();
    let (w, h) = inputs[0].size;
    let submit = |layers: &[CompositorLayer<'_, Input>]| {
        compositor.render_transparent((w, h), layers, None).unwrap();
    };
    let layers: Vec<_> = inputs.iter().map(Input::layer).collect();
    submit(&layers[..super::MAX_SCENES]);
    submit(&[inputs[0].layer(), inputs[super::MAX_SCENES].layer()]);
    let stage = || {
        compositor
            .composite(w, h, &layers[..2], None, None)
            .unwrap()
    };
    let (output, frame, commands) = stage();
    let (other_output, other, other_commands) = stage();
    for pending in [&frame, &other] {
        assert!(pending.models[0].upload.is_none());
        assert!(pending.models[1].upload.is_some());
    }
    let held = compositor.gpu.ledger().live_bytes();
    compositor.clear_residency();
    let evicted = u64::try_from(super::MAX_SCENES - 1).unwrap() * (3 * 72 + 3 * 4);
    assert_eq!(compositor.gpu.ledger().live_bytes(), held - evicted);
    drop((commands, other_commands, output, other_output));
    for pending in [frame, other] {
        compositor.retire_failed(pending, crate::compositor::frame_poll);
    }
}

#[test]
fn nonuniform_scale_keeps_a_metal_panel_reflection_in_both_working_spaces() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let panel = DVec3::new(-0.35, 0.75, 0.55).normalize();
    let scale = DVec3::new(1.5, 0.7, 2.0);
    let local_normal = ((panel + DVec3::Z) * scale).normalize();
    for roughness in [0.0_f32, 0.8] {
        let mut face = triangle([0.0; 3]);
        face.material.roughness = roughness;
        for vertex in &mut face.vertices {
            vertex.normal = local_normal.as_vec3().to_array();
        }
        let mut input = Input::new(vec![face], vec![]);
        input.frame.look.surround_basis_points = 10_000;
        Arc::make_mut(&mut input.frame.draws)[0].transform = Mat4::from_scale(scale.as_vec3());
        let rough = f64::from(roughness);
        let sky = f64::midpoint(1.0, panel.y * (1.0 - rough));
        let radiance = DVec3::new(0.18, 0.15, 0.13).lerp(DVec3::new(0.54, 0.63, 0.78), sky)
            + 5.0 / (1.0 + 12.0 * rough.powi(2));
        for working in references() {
            let pixels = input.render(&compositor, working);
            let expected = working_color(radiance, working);
            let worst = check(input.pixel(&pixels, 50, 40), expected);
            println!(
                "Panel {:?} roughness={roughness} max_abs={worst:.8}",
                working.space
            );
        }
    }
}

#[test]
fn scene_normalization_preserves_the_same_triangle_at_extreme_unit_scales() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let draw = |units: f32| {
        let mut face = triangle([0.0; 3]);
        for v in &mut face.vertices {
            v.position = v.position.map(|component| component * units);
        }
        let mut input = Input::new(vec![face], vec![]);
        input.frame.look = ModelLook::default();
        Arc::make_mut(&mut input.frame.draws)[0].transform =
            Mat4::from_scale(Vec3::splat(units.recip()));
        input.render(&compositor, WorkingReference::default())
    };
    let reference = draw(1.0);
    assert!(reference.iter().any(|&channel| channel > 0.0));
    for exponent in [-54, 54] {
        assert_eq!(draw(2.0_f32.powi(exponent)), reference);
    }
}

#[test]
fn half_metal_is_the_midpoint_of_solid_white_endpoints() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    // At normal incidence with roughness one, specular contributes F / (4 pi).
    let metal = 0.25 / std::f64::consts::PI;
    let dielectric = (0.96 + 0.04 * 0.25) / std::f64::consts::PI;
    for (factor, expected) in [
        (0.0, dielectric),
        (1.0, metal),
        (0.5, metal.midpoint(dielectric)),
    ] {
        let mut face = triangle([0.0; 3]);
        face.material.metallic = factor;
        let mut input = Input::new(vec![face], vec![]);
        input.frame.look.light_azimuth_tenths = 0;
        input.frame.look.light_elevation_tenths = 0;
        input.frame.look.light_basis_points = 10_000;
        let pixels = input.render(&compositor, WorkingReference::default());
        let actual = input.pixel(&pixels, 50, 40);
        println!("metallic={factor} red={} expected={expected}", actual[0]);
        check(actual, [expected, expected, expected, 1.0]);
    }
}

#[test]
fn zero_scale_perpendicular_to_the_surface_preserves_visible_triangles() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = Input::new(vec![triangle([0.0; 3])], vec![]);
    input.frame.look = ModelLook::default();
    let reference = input.render(&compositor, WorkingReference::default());
    assert!(input.pixel(&reference, 50, 40)[0] > 0.0);
    for scale in [
        Vec3::ZERO,
        Vec3::X,
        Vec3::new(0.0, 1.0, 1.0),
        Vec3::new(1.0, 1.0, 0.0),
    ] {
        Arc::make_mut(&mut input.frame.draws)[0].transform = Mat4::from_scale(scale);
        let pixels = input.render(&compositor, WorkingReference::default());
        assert!(pixels.iter().all(|v| v.is_finite()));
        if scale.x > 0.0 && scale.y > 0.0 {
            assert_eq!(
                input.pixel(&pixels, 50, 40).map(f32::to_bits),
                input.pixel(&reference, 50, 40).map(f32::to_bits)
            );
            assert_eq!(pixels, reference);
        } else {
            assert!(pixels.iter().all(|&v| v == 0.0));
        }
    }
}

fn edge_input(mask: bool) -> Input {
    let mut face = triangle([1.0; 3]);
    let film = 24.0 * (50.0_f32 / (12.0 * 0.75)).hypot(1.0) / (81.0 * 50.0);
    // Image center at x=25.25. The left edge is at 10.75, so only the sample
    // at x=10.875 is covered there. At the pixel center u would be negative.
    for (v, (x, y)) in face
        .vertices
        .iter_mut()
        .zip([(10.75, -15.0), (42.75, 0.0), (10.75, 15.0)])
    {
        v.position = [(x - 25.25) * film, y * film, 0.0];
        v.uv0 = [(x - 10.75) / 32.0, 0.5];
        if mask {
            v.color[3] = v.uv0[0];
        }
    }
    let images = if mask {
        face.material.alpha_cutoff = Some(0.001);
        vec![]
    } else {
        face.material.emissive_map = Some(Texture {
            wrap_s: Wrap::Repeat,
            ..texture(0, 0)
        });
        vec![RgbaImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 255, 0, 255])
            }
        })]
    };
    let mut input = Input::new(vec![face], images);
    input.frame.look.x_basis_points = 2500;
    input
}

#[test]
fn partial_coverage_samples_the_visible_side_of_a_repeated_texture() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let input = edge_input(false);
    let pixels = input.render(&Compositor::new(gpu), WorkingReference::default());
    check(input.pixel(&pixels, 9, 40), [0.0; 4]);
    check(input.pixel(&pixels, 11, 40), [1.0, 0.0, 0.0, 1.0]);
    check(input.pixel(&pixels, 30, 40), [0.0, 1.0, 0.0, 1.0]);
    check(input.pixel(&pixels, 10, 40), [0.25, 0.0, 0.0, 0.25]);
}

#[test]
fn partial_coverage_tests_vertex_alpha_inside_the_triangle() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let input = edge_input(true);
    let pixels = input.render(&Compositor::new(gpu), WorkingReference::default());
    check(input.pixel(&pixels, 9, 40), [0.0; 4]);
    check(input.pixel(&pixels, 11, 40), [1.0; 4]);
    check(input.pixel(&pixels, 10, 40), [0.25; 4]);
}

#[test]
fn surround_for_half_metal_interpolates_full_material_responses() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let [dielectric, metal, blend] = [0.0, 1.0, 0.5].map(|metallic| {
        let mut face = triangle([0.0; 3]);
        face.material.metallic = metallic;
        let mut input = Input::new(vec![face], vec![]);
        input.frame.look.surround_basis_points = 10_000;
        let pixels = input.render(&compositor, WorkingReference::default());
        input.pixel(&pixels, 50, 40)
    });
    assert!(metal[0] > dielectric[0] && dielectric[0] > 0.0);
    check(
        blend,
        std::array::from_fn(|i| f64::from(metal[i]).midpoint(f64::from(dielectric[i]))),
    );
}

#[test]
fn rotating_a_flat_parent_keeps_the_front_face_of_its_child() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = Input::new(vec![triangle([1.0; 3])], vec![]);
    for angle in [300, -300, 150, -450] {
        input.frame.look.rotation_y_tenths = angle;
        Arc::make_mut(&mut input.frame.draws)[0].transform = Mat4::IDENTITY;
        let expected = input.render(&compositor, WorkingReference::default());
        check(input.pixel(&expected, 50, 40), [1.0; 4]);
        // With all vertices on the XY plane the third basis vector is unused.
        let mut flat = Mat4::IDENTITY;
        flat.z_axis = glam::Vec4::X * 0.75;
        Arc::make_mut(&mut input.frame.draws)[0].transform = flat;
        let actual = input.render(&compositor, WorkingReference::default());
        check(input.pixel(&actual, 50, 40), [1.0; 4]);
        assert!(actual == expected, "orientation changed at {angle}");
    }
}

#[test]
fn derived_and_supplied_tangents_light_the_same_partial_samples() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let [supplied, derived] = [true, false].map(|explicit| {
        let mut input = edge_input(false);
        let scene = Arc::get_mut(&mut input.frame.scene).unwrap();
        let face = &mut scene.primitives[0];
        face.material.metallic = 0.0;
        face.material.emissive = [0.0; 3];
        face.material.emissive_map = None;
        face.material.normal_map = Some(texture(0, 0));
        scene.images[0] = RgbaImage::from_pixel(1, 1, Rgba([255, 128, 183, 255]));
        for vertex in &mut face.vertices {
            vertex.uv0[1] = 0.5 + vertex.position[1];
            if explicit {
                vertex.tangent = [1.0, 0.0, 0.0, 1.0];
            }
        }
        input.frame.look.light_azimuth_tenths = 0;
        input.frame.look.light_elevation_tenths = 600;
        input.frame.look.light_basis_points = 30_000;
        input.render(&compositor, WorkingReference::default())
    });
    let input = edge_input(false);
    for x in [11, 10] {
        let expected = input.pixel(&supplied, x, 40);
        assert!(expected[0] > 0.03);
        check(input.pixel(&derived, x, 40), expected.map(f64::from));
    }
}

fn pixel_center_inside(corners: [DVec2; 3], pixel: (u32, u32)) -> Option<bool> {
    let sample = DVec2::new(f64::from(pixel.0) + 0.5, f64::from(pixel.1) + 0.5);
    let mut inside = true;
    for i in 0..3 {
        let edge = (corners[(i + 1) % 3] - corners[i]).normalize();
        let distance = edge.perp_dot(sample - corners[i]);
        if distance.abs() < 0.01 {
            return None;
        }
        inside &= distance < 0.0;
    }
    Some(inside)
}

#[test]
fn pick_direct_occluded_and_uv_less_hits_are_order_independent() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();

    // Direct hit and background miss on a single draw.
    let single = Input::new(vec![triangle([1.0; 3])], vec![]);
    assert_eq!(
        compositor
            .pick_model_draw(&single.frame, single.size, (50, 40))
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        compositor
            .pick_model_draw(&single.frame, single.size, (0, 0))
            .unwrap(),
        None
    );

    // Front UV-less occluder (smaller triangle closer to camera) over a larger rear draw.
    let mut occluder = triangle([1.0, 0.0, 0.0]);
    for v in &mut occluder.vertices {
        v.uv0 = [0.0; 2];
        v.uv1 = [0.0; 2];
    }
    let rear = triangle([0.0, 0.0, 1.0]);
    let mut input = Input::new(vec![occluder, rear], vec![]);
    Arc::make_mut(&mut input.frame.draws)[0].transform =
        Mat4::from_translation(Vec3::Z * 0.25) * Mat4::from_scale(Vec3::splat(0.45));

    // Near-clipped draw behind the camera near plane must not occlude or hit.
    let near_clipped = Draw {
        primitive: 0,
        transform: Mat4::from_translation(Vec3::Z * 10.0),
        mirrored: false,
    };
    let mut draws = input.frame.draws.to_vec();
    draws.push(near_clipped);
    input.frame.draws = Arc::from(draws);

    // (50, 40) hits front occluder (slot 0); (50, 24) hits only rear (slot 1); (0, 0) misses.
    for (pixel, expected) in [((50, 40), Some(0)), ((50, 24), Some(1)), ((0, 0), None)] {
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, input.size, pixel)
                .unwrap(),
            expected,
            "forward order at {pixel:?}"
        );
    }

    // Reversing draw order moves front occluder to slot 2 and rear to slot 1; depth still wins.
    Arc::make_mut(&mut input.frame.draws).reverse();
    for (pixel, expected) in [((50, 40), Some(2)), ((50, 24), Some(1)), ((0, 0), None)] {
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, input.size, pixel)
                .unwrap(),
            expected,
            "reversed order at {pixel:?}"
        );
    }
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_cutout_uv_holes_reveal_rear_surface_in_either_draw_order() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();

    // UV1 alpha cutout map revealing rear surface through holes in either draw order.
    let mut face = triangle([1.0; 3]);
    face.material.color_map = Some(texture(0, 1));
    face.material.emissive_map = Some(texture(0, 1));
    face.material.alpha_cutoff = Some(0.5);
    let mut map = RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 0]));
    map.put_pixel(0, 0, Rgba([255, 0, 0, 128]));
    map.put_pixel(1, 1, Rgba([0, 255, 0, 255]));
    let mut input = Input::new(vec![face, triangle([0.0, 0.0, 1.0])], vec![map]);
    Arc::make_mut(&mut input.frame.draws)[0].transform = Mat4::from_translation(Vec3::Z * 0.25);

    for (pixel, expected) in [
        ((46, 36), Some(0)),
        ((54, 36), Some(1)),
        ((46, 44), Some(1)),
        ((54, 44), Some(0)),
        ((0, 0), None),
    ] {
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, input.size, pixel)
                .unwrap(),
            expected,
            "UV1 cutout forward at {pixel:?}"
        );
    }
    Arc::make_mut(&mut input.frame.draws).reverse();
    for (pixel, expected) in [
        ((46, 36), Some(1)),
        ((54, 36), Some(0)),
        ((46, 44), Some(0)),
        ((54, 44), Some(1)),
        ((0, 0), None),
    ] {
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, input.size, pixel)
                .unwrap(),
            expected,
            "UV1 cutout reversed at {pixel:?}"
        );
    }
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_cutout_wrap_filtering_vertex_alpha_and_pixel_center_edges() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();

    // UV0 wrap modes and linear alpha filtering against alpha_cutoff.
    let alpha_map = RgbaImage::from_fn(2, 1, |x, _| Rgba([255, 255, 255, u8::from(x == 1) * 255]));
    for (wrap_s, nearest, u, cutoff, expected) in [
        (Wrap::Repeat, true, 1.25, Some(0.5), Some(1)),
        (Wrap::Repeat, true, 1.75, Some(0.5), Some(0)),
        (Wrap::Mirror, true, 1.25, Some(0.5), Some(0)),
        (Wrap::Clamp, false, 0.5, Some(0.51), Some(1)),
        (Wrap::Clamp, false, 0.5, Some(0.49), Some(0)),
    ] {
        let mut front = triangle([1.0; 3]);
        for v in &mut front.vertices {
            v.uv0 = [u, 0.5];
        }
        front.material.color_map = Some(Texture {
            wrap_s,
            wrap_t: Wrap::Clamp,
            nearest,
            ..texture(0, 0)
        });
        front.material.alpha_cutoff = cutoff;
        let mut wrapped = Input::new(
            vec![front, triangle([0.0, 0.0, 1.0])],
            vec![alpha_map.clone()],
        );
        Arc::make_mut(&mut wrapped.frame.draws)[0].transform =
            Mat4::from_translation(Vec3::Z * 0.25);
        assert_eq!(
            compositor
                .pick_model_draw(&wrapped.frame, wrapped.size, (50, 40))
                .unwrap(),
            expected,
            "UV0 wrap={wrap_s:?} nearest={nearest} u={u} cutoff={cutoff:?}"
        );
    }

    // Vertex alpha * base_color alpha against cutoff, plus opaque mode ignoring alpha.
    for (base_a, vertex_a, cutoff, expected) in [
        (0.8, 0.4, Some(0.5), Some(1)),
        (0.8, 0.8, Some(0.5), Some(0)),
        (0.0, 0.0, None, Some(0)),
    ] {
        let mut front = triangle([1.0; 3]);
        front.material.base_color[3] = base_a;
        front.material.alpha_cutoff = cutoff;
        for v in &mut front.vertices {
            v.color[3] = vertex_a;
        }
        let mut alpha = Input::new(vec![front, triangle([0.0, 0.0, 1.0])], vec![]);
        Arc::make_mut(&mut alpha.frame.draws)[0].transform = Mat4::from_translation(Vec3::Z * 0.25);
        assert_eq!(
            compositor
                .pick_model_draw(&alpha.frame, alpha.size, (50, 40))
                .unwrap(),
            expected,
            "alpha base={base_a} vertex={vertex_a} cutoff={cutoff:?}"
        );
    }

    // Single-sample pixel-center boundary: edge_input has left edge at x = 10.75.
    // Pixel (10, 40) center is 10.5 (outside -> None); pixel (11, 40) center is 11.5 (inside -> Some(0)).
    let edge = edge_input(false);
    assert_eq!(
        compositor
            .pick_model_draw(&edge.frame, edge.size, (10, 40))
            .unwrap(),
        None
    );
    assert_eq!(
        compositor
            .pick_model_draw(&edge.frame, edge.size, (11, 40))
            .unwrap(),
        Some(0)
    );
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_mirrored_and_backfacing_geometry_respects_winding_and_double_sided() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();

    for double_sided in [false, true] {
        let mut front = triangle([1.0; 3]);
        front.material.double_sided = double_sided;
        let rear = triangle([0.0, 0.0, 1.0]);
        let mut input = Input::new(vec![front, rear], vec![]);
        let cases = [
            // Reflected front face stays front-facing even when single-sided.
            (Mat4::from_scale(Vec3::new(-0.6, 0.9, 1.0)), true),
            // Rotated back face is culled when single-sided, hit when double-sided.
            (Mat4::from_rotation_y(std::f32::consts::PI), double_sided),
            // Reflected back face is still back-facing: culled when single-sided, hit when double-sided.
            (
                Mat4::from_scale(Vec3::new(-0.6, 0.9, 1.0))
                    * Mat4::from_rotation_y(std::f32::consts::PI),
                double_sided,
            ),
        ];
        for (matrix, front_visible) in cases {
            let mirrored = matrix.determinant() < 0.0;
            let draw = &mut Arc::make_mut(&mut input.frame.draws)[0];
            draw.transform = Mat4::from_translation(Vec3::Z * 0.25) * matrix;
            draw.mirrored = mirrored;
            let expected = if front_visible { Some(0) } else { Some(1) };
            assert_eq!(
                compositor
                    .pick_model_draw(&input.frame, input.size, (50, 40))
                    .unwrap(),
                expected,
                "double_sided={double_sided} mirrored={mirrored}"
            );
        }
    }

    // Single-sided back face with no rear draw returns None.
    let mut solo_back = Input::new(vec![triangle([1.0; 3])], vec![]);
    Arc::make_mut(&mut solo_back.frame.draws)[0].transform =
        Mat4::from_rotation_y(std::f32::consts::PI);
    assert_eq!(
        compositor
            .pick_model_draw(&solo_back.frame, solo_back.size, (50, 40))
            .unwrap(),
        None
    );

    // Flat-parent transform preserves front facing under look rotation.
    let mut flat_input = Input::new(vec![triangle([1.0; 3])], vec![]);
    let mut flat = Mat4::IDENTITY;
    flat.z_axis = glam::Vec4::X * 0.75;
    Arc::make_mut(&mut flat_input.frame.draws)[0].transform = flat;
    for angle in [300, -300, 150, -450] {
        flat_input.frame.look.rotation_y_tenths = angle;
        assert_eq!(
            compositor
                .pick_model_draw(&flat_input.frame, flat_input.size, (50, 40))
                .unwrap(),
            Some(0),
            "flat parent at angle {angle}"
        );
    }
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_returns_original_draw_slot_before_filtering_and_distinguishes_instances() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();

    let mut input = Input::new(
        vec![triangle([1.0, 0.0, 0.0]), triangle([0.0, 1.0, 0.0])],
        vec![],
    );
    // Slots 0, 1, 2 are filtered out by Camera::uniform (zero scale, NaN, line scale).
    // Slots 3, 4, 6 all instance primitive 0 at distinct transforms; slot 5 uses primitive 1
    // with a zero Z scale (flat plane, which stays visible).
    input.frame.draws = Arc::from([
        Draw {
            primitive: 0,
            transform: Mat4::from_scale(Vec3::ZERO),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_translation(Vec3::new(f32::NAN, 0.0, 0.0)),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_scale(Vec3::X),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_translation(Vec3::new(-0.45, -0.15, 0.0))
                * Mat4::from_scale(Vec3::splat(0.35)),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_translation(Vec3::new(0.45, -0.15, 0.0))
                * Mat4::from_scale(Vec3::splat(0.35)),
            mirrored: false,
        },
        Draw {
            primitive: 1,
            transform: Mat4::from_translation(Vec3::new(0.0, 0.45, 0.1))
                * Mat4::from_scale(Vec3::new(0.35, 0.35, 0.0)),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_translation(Vec3::new(0.0, -0.15, 0.25))
                * Mat4::from_scale(Vec3::splat(0.28)),
            mirrored: false,
        },
    ]);

    for (slot, pixel) in [(3, (37, 45)), (4, (63, 45)), (5, (50, 26)), (6, (50, 45))] {
        let corners = std::array::from_fn(|i| {
            let p = input.frame.draws[slot]
                .transform
                .transform_point3(Vec3::from(
                    input.frame.scene.primitives[input.frame.draws[slot].primitive].vertices[i]
                        .position,
                ));
            screen(&input, p.to_array())
        });
        assert_eq!(pixel_center_inside(corners, pixel), Some(true));
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, input.size, pixel)
                .unwrap(),
            Some(slot),
            "expected original draw slot {slot} at {pixel:?}"
        );
    }
    assert_eq!(
        compositor
            .pick_model_draw(&input.frame, input.size, (0, 0))
            .unwrap(),
        None
    );
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_empty_and_all_filtered_draws_return_none_without_allocating() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let input = Input::new(vec![triangle([1.0; 3])], vec![]);
    let baseline = gpu.ledger().live_bytes();
    let peak = gpu.ledger().peak_bytes();
    let before = compositor.full_frame_readbacks();

    let mut filtered_only = input.frame.clone();
    filtered_only.draws = Arc::from([
        Draw {
            primitive: 0,
            transform: Mat4::from_scale(Vec3::ZERO),
            mirrored: false,
        },
        Draw {
            primitive: 0,
            transform: Mat4::from_translation(Vec3::new(f32::INFINITY, 0.0, 0.0)),
            mirrored: false,
        },
    ]);
    assert_eq!(
        compositor
            .pick_model_draw(&filtered_only, input.size, (50, 40))
            .unwrap(),
        None
    );
    let mut empty_draws = input.frame;
    empty_draws.draws = Arc::from([]);
    assert_eq!(
        compositor
            .pick_model_draw(&empty_draws, input.size, (50, 40))
            .unwrap(),
        None
    );
    assert!(!compositor.model_pipelines.has_pick_pipeline());
    assert_eq!(gpu.ledger().live_bytes(), baseline);
    assert_eq!(gpu.ledger().peak_bytes(), peak);
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_matches_placement_lens_aspect_and_pixel_center_projection() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = Input::new(vec![triangle([0.5, 0.25, 1.0])], vec![]);
    let default = input.frame.look;

    for size in [(101, 81), (81, 101)] {
        input.size = size;
        for look in [
            default,
            ModelLook {
                x_basis_points: 6800,
                y_basis_points: 3100,
                scale_basis_points: 12800,
                lens_mm: 63,
                rotation_x_tenths: -290,
                rotation_y_tenths: 320,
                rotation_z_tenths: 470,
                ..default
            },
            ModelLook {
                x_basis_points: 1800,
                y_basis_points: 8200,
                scale_basis_points: 9000,
                lens_mm: 24,
                rotation_x_tenths: 210,
                rotation_y_tenths: -350,
                rotation_z_tenths: -180,
                ..default
            },
        ] {
            input.frame.look = look;
            let rendered = input.render(&compositor, WorkingReference::default());
            let before_picks = compositor.full_frame_readbacks();
            let vertices = &input.frame.scene.primitives[0].vertices;
            let corners = std::array::from_fn(|i| screen(&input, vertices[i].position));
            let mut hits = 0;
            let mut misses = 0;
            for y in (0..size.1).step_by(3) {
                for x in (0..size.0).step_by(3) {
                    if let Some(inside) = pixel_center_inside(corners, (x, y)) {
                        let actual = compositor
                            .pick_model_draw(&input.frame, size, (x, y))
                            .unwrap();
                        assert_eq!(
                            actual,
                            inside.then_some(0),
                            "size={size:?} lens={} pixel=({x},{y})",
                            look.lens_mm
                        );
                        let alpha = input.pixel(&rendered, x, y)[3];
                        if alpha > 0.999 {
                            assert_eq!(actual, Some(0), "opaque pixel ({x},{y})");
                        } else if alpha < 0.001 {
                            assert_eq!(actual, None, "transparent pixel ({x},{y})");
                        }
                        if inside {
                            hits += 1;
                        } else {
                            misses += 1;
                        }
                    }
                }
            }
            assert_eq!(compositor.full_frame_readbacks(), before_picks);
            assert!(hits > 10 && misses > 100, "hits={hits} misses={misses}");
        }
        input.frame.look = default;
    }
}

#[test]
fn pick_handles_corners_4k_and_animated_glb_poses() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let before = compositor.full_frame_readbacks();
    let mut input = Input::new(vec![triangle([0.5, 0.25, 1.0])], vec![]);
    let default = input.frame.look;

    for (size, x_bp, y_bp, hit_pixel, miss_pixel) in [
        ((101, 81), 0, 0, (0, 0), (100, 80)),
        ((101, 81), 10_000, 10_000, (100, 80), (0, 0)),
        ((3840, 2160), 6800, 3100, (2611, 669), (0, 0)),
    ] {
        input.size = size;
        input.frame.look = ModelLook {
            x_basis_points: x_bp,
            y_basis_points: y_bp,
            ..default
        };
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, size, hit_pixel)
                .unwrap(),
            Some(0),
            "corner/4K hit size={size:?} pixel={hit_pixel:?}"
        );
        assert_eq!(
            compositor
                .pick_model_draw(&input.frame, size, miss_pixel)
                .unwrap(),
            None,
            "corner/4K miss size={size:?} pixel={miss_pixel:?}"
        );
    }

    // Animated GLB poses shift the picked region.
    let animated = Arc::new(
        crate::model::decode(&crate::model::fixture::animated_triangle(), &|| false).unwrap(),
    );
    let pose = |seconds| ModelFrame {
        camera: None,
        exposure: None,
        floor: None,
        scene: Arc::clone(&animated),
        draws: Arc::from(animated.pose(seconds).unwrap()),
        look: ModelLook::default(),
    };
    let start = pose(0.0);
    let end = pose(2.0);
    for (frame, pixel, expected) in [
        (&start, (25, 40), Some(0)),
        (&start, (75, 40), None),
        (&end, (25, 40), None),
        (&end, (75, 40), Some(0)),
    ] {
        assert_eq!(
            compositor.pick_model_draw(frame, (101, 81), pixel).unwrap(),
            expected,
            "animated pose at {pixel:?}"
        );
    }
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
}

#[test]
fn pick_rejects_invalid_sizes_and_coordinates_without_gpu_allocations() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    // Place geometry past the right edge of the raster so an unchecked pick projection would hit it.
    let mut input = Input::new(vec![triangle([1.0; 3])], vec![]);
    input.frame.look.x_basis_points = 10_200;
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    let live_before = gpu.ledger().live_bytes();
    let peak_before = gpu.ledger().peak_bytes();
    let readbacks_before = compositor.full_frame_readbacks();

    for (size, pixel) in [
        ((0, 0), (0, 0)),
        ((0, 81), (0, 0)),
        ((101, 0), (0, 0)),
        ((max_dim + 1, 81), (0, 0)),
        ((101, max_dim + 1), (0, 0)),
        ((101, 81), (101, 40)),
        ((101, 81), (50, 81)),
        ((101, 81), (101, 81)),
        ((101, 81), (u32::MAX, 0)),
        ((101, 81), (0, u32::MAX)),
    ] {
        assert!(
            compositor
                .pick_model_draw(&input.frame, size, pixel)
                .is_err(),
            "expected error for size={size:?} pixel={pixel:?}"
        );
    }

    assert!(!compositor.model_pipelines.has_pick_pipeline());
    assert_eq!(gpu.ledger().live_bytes(), live_before);
    assert_eq!(gpu.ledger().peak_bytes(), peak_before);
    assert_eq!(compositor.full_frame_readbacks(), readbacks_before);
}

#[test]
fn pick_charges_allocations_reuses_geometry_and_adds_no_unused_cost() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use crate::compositor::ledger_probes;

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let mut face = triangle([1.0; 3]);
    face.material.color_map = Some(texture(0, 0));
    let input = Input::new(
        vec![face],
        vec![RgbaImage::from_pixel(3, 2, Rgba([255; 4]))],
    );
    let (w, h) = input.size;
    let geometry = 3 * 72 + 3 * 4 + 3 * 2 * 4;
    let mesh_upload = 3 * 72 + 3 * 4;
    let texture_upload = 2 * 256;
    let pick_transient = 2 * super::STRIDE + 4 + 4 + 4;

    // Normal rendering never builds the pick pipeline or pays pick memory cost.
    let _ = input.render(&compositor, WorkingReference::default());
    assert!(!compositor.model_pipelines.has_pick_pipeline());
    compositor.clear_residency();
    let ordinary = gpu.ledger().live_bytes();
    assert_eq!(ordinary, ledger_probes::inventory(&compositor));

    // Cold pick: charges geometry + uploads + 1x1 targets + uniforms + 4-byte readback,
    // waits via frame_poll on its own submission without a deadline, and releases transient bytes.
    let readbacks_before = compositor.full_frame_readbacks();
    let at_poll = Rc::new(Cell::new(0));
    let seen_wait = Rc::new(RefCell::new(Vec::new()));
    let at_poll_hook = Rc::clone(&at_poll);
    let seen_wait_hook = Rc::clone(&seen_wait);
    let ledger = gpu.clone();
    let hit = ledger_probes::with_hook(
        move |_, wait| {
            seen_wait_hook.borrow_mut().push(matches!(
                wait,
                wgpu::PollType::Wait {
                    submission_index: Some(_),
                    timeout: None,
                }
            ));
            at_poll_hook.set(ledger.ledger().live_bytes());
            None
        },
        || compositor.pick_model_draw(&input.frame, (w, h), (50, 40)),
    )
    .unwrap();
    assert_eq!(hit, Some(0));
    assert!(compositor.model_pipelines.has_pick_pipeline());
    assert_eq!(*seen_wait.borrow(), [true]);
    assert_eq!(
        at_poll.get(),
        ordinary + geometry + mesh_upload + texture_upload + pick_transient
    );
    assert_eq!(gpu.ledger().live_bytes(), ordinary + geometry);
    assert!(compositor.maintenance_deadline().is_some());
    assert_eq!(compositor.full_frame_readbacks(), readbacks_before);

    // Warm pick on the same scene reuses cached geometry without re-uploading it,
    // even at 4K layer dimensions (still only 1x1 targets and 4-byte readback).
    let warm_at_poll = Rc::new(Cell::new(0));
    let warm_hook = Rc::clone(&warm_at_poll);
    let ledger = gpu.clone();
    let warm_hit = ledger_probes::with_hook(
        move |_, _| {
            warm_hook.set(ledger.ledger().live_bytes());
            None
        },
        || compositor.pick_model_draw(&input.frame, (3840, 2160), (1920, 1080)),
    )
    .unwrap();
    assert_eq!(warm_hit, Some(0));
    assert_eq!(warm_at_poll.get(), ordinary + geometry + pick_transient);
    assert_eq!(gpu.ledger().live_bytes(), ordinary + geometry);

    // Completed map overrules poll error, matching compositor readback rules.
    let overruled = ledger_probes::with_hook(
        |device, wait| {
            device.poll(wait.clone()).unwrap();
            Some(Err(wgpu::PollError::Timeout))
        },
        || compositor.pick_model_draw(&input.frame, (w, h), (50, 40)),
    )
    .unwrap();
    assert_eq!(overruled, Some(0));
    assert_eq!(gpu.ledger().live_bytes(), ordinary + geometry);
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

#[test]
fn pick_retires_unfinished_waits_and_drains_on_drop() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::compositor::ledger_probes;

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu.clone());
    let mut face = triangle([1.0; 3]);
    face.material.color_map = Some(texture(0, 0));
    let input = Input::new(
        vec![face],
        vec![RgbaImage::from_pixel(3, 2, Rgba([255; 4]))],
    );
    let (w, h) = input.size;
    let ordinary = gpu.ledger().live_bytes();
    assert_eq!(ordinary, ledger_probes::inventory(&compositor));
    let geometry = 3 * 72 + 3 * 4 + 3 * 2 * 4;
    let mesh_upload = 3 * 72 + 3 * 4;
    let texture_upload = 2 * 256;
    let pick_transient = 2 * super::STRIDE + 4 + 4 + 4;
    let expected_cold = ordinary + geometry + mesh_upload + texture_upload + pick_transient;

    // Poll error without completion retains EVERY cold pick allocation through retirement,
    // even across clear_residency(), until a real poll completes and sweep_retired() runs.
    let failed_at_poll = Rc::new(Cell::new(0));
    let failed_hook = Rc::clone(&failed_at_poll);
    let ledger = gpu.clone();
    let failed = ledger_probes::with_hook(
        move |_, _| {
            failed_hook.set(ledger.ledger().live_bytes());
            Some(Err(wgpu::PollError::Timeout))
        },
        || compositor.pick_model_draw(&input.frame, (w, h), (50, 40)),
    );
    assert!(
        matches!(&failed, Err(kinewright_core::MediaError::Backend(msg)) if msg.starts_with("wgpu pick readback poll failed")),
        "{failed:?}"
    );
    assert_eq!(failed_at_poll.get(), expected_cold);
    assert_eq!(gpu.ledger().live_bytes(), expected_cold);
    compositor.clear_residency();
    compositor.sweep_retired();
    assert_eq!(gpu.ledger().live_bytes(), expected_cold);
    assert!(compositor.maintenance_deadline().is_some());

    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    compositor.sweep_retired();
    assert_eq!(gpu.ledger().live_bytes(), ordinary);
    assert_eq!(
        gpu.ledger().live_bytes(),
        ledger_probes::inventory(&compositor)
    );

    // Non-completion poll status (PollStatus::Poll) also retains until completion.
    let poll_miss = ledger_probes::with_hook(
        |_, _| Some(Ok(wgpu::PollStatus::Poll)),
        || compositor.pick_model_draw(&input.frame, (w, h), (50, 40)),
    );
    assert!(
        matches!(&poll_miss, Err(kinewright_core::MediaError::Backend(msg)) if msg.contains("callback stopped")),
        "{poll_miss:?}"
    );
    assert_eq!(gpu.ledger().live_bytes(), expected_cold);

    // Dropping the scene does not stay pinned by cached pick geometry once retired work clears.
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    compositor.sweep_retired();
    assert_eq!(
        compositor
            .pick_model_draw(&input.frame, (w, h), (50, 40))
            .unwrap(),
        Some(0)
    );
    let weak = Arc::downgrade(&input.frame.scene);
    drop(input);
    assert!(weak.upgrade().is_none());
    compositor.maintain();
    assert_eq!(gpu.ledger().live_bytes(), ordinary);

    // Leave one retired pick pending at Compositor::drop and verify complete teardown.
    let last = Input::new(vec![triangle([1.0; 3])], vec![]);
    let _ = ledger_probes::with_hook(
        |_, _| Some(Err(wgpu::PollError::Timeout)),
        || compositor.pick_model_draw(&last.frame, (w, h), (50, 40)),
    );
    assert!(gpu.ledger().live_bytes() > ordinary);
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

#[test]
fn pick_concurrent_workers_share_compositor_and_retire_cleanly() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Arc::new(Compositor::new(gpu.clone()));
    let mut input = Input::new(
        vec![triangle([1.0, 0.0, 0.0]), triangle([0.0, 1.0, 0.0])],
        vec![],
    );
    Arc::make_mut(&mut input.frame.draws)[0].transform =
        Mat4::from_translation(Vec3::new(-0.35, 0.0, 0.2)) * Mat4::from_scale(Vec3::splat(0.4));
    Arc::make_mut(&mut input.frame.draws)[1].transform =
        Mat4::from_translation(Vec3::new(0.35, 0.0, 0.0)) * Mat4::from_scale(Vec3::splat(0.4));
    let frame = input.frame;
    let size = input.size;
    let before = compositor.full_frame_readbacks();

    let threads: Vec<_> = (0..4)
        .map(|worker| {
            let compositor = Arc::clone(&compositor);
            let frame = frame.clone();
            std::thread::spawn(move || {
                for step in 0..25 {
                    let (pixel, expected) = match (worker + step) % 3 {
                        0 => ((34, 40), Some(0)),
                        1 => ((66, 40), Some(1)),
                        _ => ((0, 0), None),
                    };
                    let got = compositor.pick_model_draw(&frame, size, pixel).unwrap();
                    assert_eq!(got, expected, "worker={worker} step={step} pixel={pixel:?}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(compositor.full_frame_readbacks() - before, 0);
    drop(compositor);
    assert_eq!(gpu.ledger().live_bytes(), 0);
}

mod floor_tests;

mod screen;

#[test]
fn pick_cannot_zoom_beyond_the_projection_range() {
    use crate::model::{CameraPose, View};
    let mut frame = Input::new(Vec::new(), Vec::new()).frame;
    frame.camera = Some(View::File(CameraPose {
        eye: DVec3::Z,
        camera_to_world: glam::DMat3::IDENTITY,
        yfov: 1e-37,
        aspect: None,
        near: 0.1,
        far: None,
    }));
    let size = (1920, 1080);
    super::Camera::new(&frame, size, super::GradeDomain::Sdr709).unwrap();
    assert!(super::Camera::for_pick(&frame, size, (960, 540)).is_err());
}

#[test]
fn model_draws_fit_the_device_and_the_last_dynamic_offset() {
    use super::{STRIDE, check_draw_count};

    assert!(check_draw_count(2, STRIDE * 2).is_ok());
    assert!(check_draw_count(2, STRIDE * 2 - 1).is_err());
    let count = usize::try_from(u64::from(u32::MAX) / STRIDE + 1).unwrap();
    assert!(check_draw_count(count, u64::MAX).is_ok());
    assert!(check_draw_count(count + 1, u64::MAX).is_err());
    assert!(check_draw_count(usize::MAX, u64::MAX).is_err());
}
