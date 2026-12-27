use std::sync::Arc;

use glam::{DQuat, DVec3, Mat4, Vec3};
use image::{Rgba, RgbaImage};
use kinewright_core::{ModelFloorLook, ModelLook, WorkingReference};

use super::{Compositor, Input, fixture_gpu_or_skip, panel, receiver};
use crate::compositor::model::tests::texture;

const UNIT: f64 = std::f64::consts::FRAC_1_SQRT_2;

fn animated(input: &Input, seconds: f64, x: u32, y: u32) -> Option<(bool, bool)> {
    let height = -UNIT + 0.18;
    let tilt = -30.0_f64.to_radians();
    let uv = receiver(input, x, y, height, -30.0)?;
    let p = DVec3::new(uv.x, height + tilt.sin() * uv.y, tilt.cos() * uv.y);
    // Trace from the floor toward the key, in the original triangle's coordinates.
    let to_local = DQuat::from_rotation_x(-14.0_f64.to_radians())
        * DQuat::from_rotation_y(-24.0_f64.to_radians())
        * DQuat::from_rotation_z(17.0_f64.to_radians());
    let (az, el) = (55.0_f64.to_radians(), 35.0_f64.to_radians());
    let light = to_local * DVec3::new(az.sin() * el.cos(), el.sin(), az.cos() * el.cos());
    let origin = to_local * p;
    let distance = -origin.z / light.z;
    let hit = origin + distance * light;
    let dx = hit.x - (seconds - 1.0) * 0.8 * UNIT;
    let base = hit.y + UNIT;
    let side = (UNIT - hit.y - 2.0 * dx.abs()) / 5.0_f64.sqrt();
    let margin = distance.min(base).min(side);
    let below = distance < -0.025 && base.min(side) > 0.025;
    (margin.abs() > 0.025).then_some((margin > 0.0, below))
}

#[test]
fn animation_and_xyz_turn_follow_a_fixed_floor_and_clip_below_it() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = panel();
    input.frame.scene = Arc::new(
        crate::model::decode(&crate::model::fixture::animated_triangle(), &|| false).unwrap(),
    );
    input.frame.look = ModelLook {
        rotation_x_tenths: 140,
        rotation_y_tenths: 240,
        rotation_z_tenths: -170,
        light_azimuth_tenths: 550,
        light_elevation_tenths: 350,
        x_basis_points: 5600,
        ..input.frame.look
    };
    let mut saved = Vec::new();
    let mut clipped = 0;
    for seconds in [0.0, 2.0, 0.75, 0.0] {
        input.frame.draws = input.frame.scene.pose(seconds).unwrap().into();
        input.frame.floor = None;
        let plain = input.render(&compositor, WorkingReference::default());
        input.frame.floor = Some(ModelFloorLook {
            height_basis_points: 1800,
            tilt_tenths: -300,
            opacity_basis_points: 4500,
            softness_basis_points: 0,
        });
        let actual = input.render(&compositor, WorkingReference::default());
        let mut covered = 0;
        let mut worst = 0.0_f64;
        for y in 0..input.size.1 {
            for x in 0..input.size.0 {
                let Some((cast, below)) = animated(&input, seconds, x, y) else {
                    continue;
                };
                let pixel = input.pixel(&actual, x, y);
                let original = input.pixel(&plain, x, y);
                if original[3] > 0.0 {
                    if original[3] >= 1.0 {
                        assert_eq!(pixel.map(f32::to_bits), original.map(f32::to_bits));
                    }
                    continue;
                }
                assert_eq!([pixel[0], pixel[1], pixel[2]].map(f32::to_bits), [0; 3]);
                let error = (f64::from(pixel[3]) - if cast { 0.45 } else { 0.0 }).abs();
                assert!(
                    error <= 0.002,
                    "t={seconds} ({x},{y}) alpha={} cast={cast}",
                    pixel[3]
                );
                worst = worst.max(error);
                covered += u32::from(cast);
                clipped += u32::from(below);
            }
        }
        println!("pose t={seconds} covered={covered} max_abs={worst:.7}");
        assert!(covered > 20);
        if saved.is_empty() {
            saved = actual;
        } else if seconds == 0.0 {
            assert_eq!(
                bytemuck::cast_slice::<_, u32>(&saved),
                bytemuck::cast_slice::<_, u32>(&actual)
            );
        }
    }
    println!("exposed pixels with the caster below the plane={clipped}");
    assert!(clipped > 0);
}

#[test]
fn material_vertex_and_either_uv_alpha_cut_the_shadow_once_across_overlapping_draws() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    for channel in [0, 1] {
        let mut input = panel();
        let scene = Arc::get_mut(&mut input.frame.scene).unwrap();
        let face = &mut scene.primitives[0];
        face.material.color_map = Some(texture(0, channel));
        face.material.base_color[3] = 0.8;
        face.material.alpha_cutoff = Some(0.5);
        for vertex in &mut face.vertices {
            let u = vertex.position[0] / 1.28 + 0.5;
            vertex.uv0 = [u, 0.0];
            vertex.uv1 = [1.0 - u, 0.0];
            vertex.color[3] = 0.8;
        }
        let map = RgbaImage::from_fn(2, 1, |x, _| {
            Rgba([255, 255, 255, if x == 0 { 180 } else { 220 }])
        });
        scene.images.push(map);
        let draw = &input.frame.draws[0];
        let mut collapsed = draw.clone();
        collapsed.transform =
            Mat4::from_translation(10_000.0 * Vec3::X) * Mat4::from_scale(Vec3::ZERO);
        input.frame.draws = Arc::from([collapsed, draw.clone(), draw.clone()]);
        input.frame.floor = Some(ModelFloorLook {
            height_basis_points: -3000,
            tilt_tenths: -250,
            opacity_basis_points: 6250,
            softness_basis_points: 0,
        });
        let pixels = input.render(&compositor, WorkingReference::default());
        for x in [80, 125] {
            let expected = if (x > 103) == (channel == 0) {
                0.625
            } else {
                0.0
            };
            let pixel = input.pixel(&pixels, x, 113);
            assert_eq!(
                pixel.map(f32::to_bits),
                [0.0_f32, 0.0, 0.0, expected].map(f32::to_bits)
            );
        }
    }
}
