use glam::{DVec2, DVec3};
use kinewright_core::{ModelFloorLook, ModelLook};

use super::{Compositor, Input, Vertex, fixture_gpu_or_skip, references, triangle};

fn panel() -> Input {
    let mut face = triangle([0.6, 0.1, 0.2]);
    face.vertices = [(-0.64, -0.28), (0.64, -0.28), (0.64, 0.56), (-0.64, 0.56)]
        .map(|(x, y)| Vertex {
            position: [x, y, 0.0],
            normal: [0.0, 0.0, 1.0],
            color: [1.0; 4],
            ..Vertex::default()
        })
        .to_vec();
    face.indices = vec![0, 1, 2, 0, 2, 3];
    let mut input = Input::new(vec![face], vec![]);
    input.size = (241, 181);
    input.frame.look = ModelLook {
        x_basis_points: 4300,
        y_basis_points: 3900,
        scale_basis_points: 11_500,
        lens_mm: 55,
        light_azimuth_tenths: 0,
        light_elevation_tenths: 450,
        ..ModelLook::default()
    };
    input
}

fn number(n: i64) -> f64 {
    f64::from(i32::try_from(n).unwrap())
}

// Trace through the film plane in units of the unscaled model radius.
fn receiver(input: &Input, x: u32, y: u32, height: f64, tilt: f64) -> Option<DVec2> {
    let look = input.frame.look;
    let (width, rows) = (f64::from(input.size.0), f64::from(input.size.1));
    let angle = (0.75 * width.min(rows) / rows * 12.0 / 50.0).atan();
    let eye = DVec3::Z * (10_000.0 / number(look.scale_basis_points) / angle.sin());
    let ray = DVec3::new(
        f64::from(x) + 0.5 - width * number(look.x_basis_points) / 10_000.0,
        rows * number(look.y_basis_points) / 10_000.0 - f64::from(y) - 0.5,
        -rows * number(look.lens_mm) / 24.0,
    );
    let (sin, cos) = tilt.to_radians().sin_cos();
    let normal = DVec3::new(0.0, cos, -sin);
    let t = normal.dot(DVec3::Y * height - eye) / normal.dot(ray);
    let point = eye + t * ray;
    (t > 0.0).then_some(DVec2::new(point.x, point.z / cos))
}

// Standard normal CDF via the Abramowitz and Stegun 26.2.17 approximation.
fn cdf(z: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.231_641_9 * z.abs());
    let tail = (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt()
        * t
        * (0.319_381_530
            + t * (-0.356_563_782
                + t * (1.781_477_937 + t * (-1.821_255_978 + t * 1.330_274_429))));
    if z < 0.0 { tail } else { 1.0 - tail }
}

fn panel_alpha(point: DVec2, height: f64, tilt: f64, sigma: f64) -> Option<f64> {
    // The 45 degree key hits the upright panel at y = receiver.y - receiver.z.
    let (sin, cos) = tilt.to_radians().sin_cos();
    let range = |p: f64, low: f64, high: f64| {
        if sigma > 0.0 {
            Some(cdf((high - p) / sigma) - cdf((low - p) / sigma))
        } else if (p - low).abs().min((p - high).abs()) < 0.012 {
            None
        } else {
            Some(f64::from((low..high).contains(&p)))
        }
    };
    let u = range(point.x, -0.64, 0.64)?;
    let v = range(
        point.y,
        (height - 0.56) / (cos - sin),
        (height + 0.28) / (cos - sin),
    )?;
    Some(0.75 * u * v)
}

#[test]
fn tilted_receiver_matches_hard_coverage_and_gaussian_integral_in_both_domains() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let compositor = Compositor::new(gpu);
    let mut input = panel();
    let height = -std::f64::consts::FRAC_1_SQRT_2 - 0.3;
    for working in references() {
        input.frame.floor = None;
        let plain = input.render(&compositor, working);
        for (tilt, softness) in [(3, 0), (-25, 0), (-25, 600), (-25, 1800), (-25, 5000)] {
            input.frame.floor = Some(ModelFloorLook {
                height_basis_points: -3000,
                tilt_tenths: i64::from(tilt) * 10,
                opacity_basis_points: 7500,
                softness_basis_points: softness,
            });
            let actual = input.render(&compositor, working);
            let mut worst = 0.0_f64;
            let mut covered = 0;
            let mut ramp = 0;
            for y in 0..input.size.1 {
                for x in 0..input.size.0 {
                    if input.pixel(&plain, x, y)[3] > 0.0 {
                        continue;
                    }
                    let Some(p) = receiver(&input, x, y, height, f64::from(tilt)) else {
                        continue;
                    };
                    let Some(expected) =
                        panel_alpha(p, height, f64::from(tilt), number(softness) / 10_000.0)
                    else {
                        continue;
                    };
                    let [red, green, blue, alpha] = input.pixel(&actual, x, y);
                    assert_eq!([red, green, blue].map(f32::to_bits), [0; 3]);
                    let error = (f64::from(alpha) - expected).abs();
                    assert!(
                        error <= if softness == 0 { 0.002 } else { 0.035 },
                        "pixel ({x}, {y}), sigma_bp={softness}, alpha={alpha} expected={expected}"
                    );
                    worst = worst.max(error);
                    covered += u32::from(expected > 0.1);
                    ramp += u32::from((0.05..0.7).contains(&expected));
                }
            }
            println!(
                "panel {:?} tilt={tilt} sigma_bp={softness} covered={covered} ramp={ramp} max_abs={worst:.7}",
                working.space
            );
            assert!(covered > 100 && (softness == 0 || ramp > 50));
        }
    }
}

mod poses;
mod resources;
