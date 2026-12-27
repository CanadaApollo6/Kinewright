use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use glam::{Vec2, Vec3, Vec3Swizzles};

use super::{Camera, ModelFrame, SIDE};
use crate::model::Scene;

pub(super) struct Plane {
    height: f32,
    sin: f32,
    cos: f32,
    ray: Vec3,
    pub(super) sigma: f32,
    opacity: f32,
}

impl Plane {
    pub(super) fn new(model: &ModelFrame, camera: &Camera) -> Option<Self> {
        let floor = model.floor?;
        let value = |get: fn(kinewright_core::ModelFloorLook) -> i64| {
            let read = |f| f32::from(i16::try_from(get(f)).expect("validated floor control"));
            let a = read(floor);
            camera
                .floor_motion
                .map_or(a, |(other, t)| a + (read(other) - a) * t)
        };
        let opacity = value(|f| f.opacity_basis_points) / 10_000.;
        if opacity <= 0. || camera.key[3] <= 0.0 {
            return None;
        }
        let scale = camera.placement.x_axis.truncate().length();
        let offset = value(|f| f.height_basis_points) / 10_000.;
        let (height, angle) = match model.camera {
            Some(crate::model::View::Matched(_)) => (-1. + scale * offset, 0.),
            _ => (
                scale * (model.scene.floor_y() + offset),
                value(|f| f.tilt_tenths) / 10.,
            ),
        };
        let (sin, cos) = angle.to_radians().sin_cos();
        let light = Vec3::from_slice(&camera.key);
        let incidence = cos * light.y - sin * light.z;
        let eye_height = (camera.eye.y - height) * cos - camera.eye.z * sin;
        if incidence <= 0.001 || eye_height <= 0.0 {
            return None;
        }
        Some(Self {
            height,
            sin,
            cos,
            ray: light / incidence,
            sigma: scale * (value(|f| f.softness_basis_points) / 10_000.),
            opacity,
        })
    }

    pub(super) fn parameters(
        &self,
        model: &ModelFrame,
        camera: &Camera,
        cache: &BoundsCache,
    ) -> Option<Parameters> {
        let bounds = cache.get(&model.scene);
        let mut low = Vec2::splat(f32::INFINITY);
        let mut high = -low;
        for draw in &*model.draws {
            let material = &model.scene.primitives[draw.primitive].material;
            if camera
                .uniform(draw.transform, draw.mirrored, material)
                .is_none()
            {
                continue;
            }
            let world = camera.placement * draw.transform;
            let mut min = Vec2::splat(f32::INFINITY);
            let mut max = -min;
            let mut above = false;
            let Bounds { lo, hi } = bounds[draw.primitive];
            for x in [lo.x, hi.x] {
                for y in [lo.y, hi.y] {
                    for z in [lo.z, hi.z] {
                        let p = world.transform_point3(Vec3::new(x, y, z));
                        let altitude = self.cos * (p.y - self.height) - self.sin * p.z;
                        above |= altitude >= 0.0;
                        let projected = (p - self.ray * altitude).xz() / Vec2::new(1.0, self.cos);
                        min = min.min(projected);
                        max = max.max(projected);
                    }
                }
            }
            if above {
                low = low.min(min);
                high = high.max(max);
            }
        }

        let span = high - low;
        if !span.is_finite() || span.min_element() <= 0.0 {
            return None;
        }
        // Reserve 3 sigma plus a bilinear border. Only shade the occupied rectangle.
        let side = f32::from(SIDE);
        let border = if self.sigma > 0.0 { 26.0 } else { 2.0 };
        let pitch = (span.max_element() / (side - 2.0 * border)).max(self.sigma / 8.0);
        let extent = pitch * side;
        let origin = low - Vec2::splat(pitch * border);
        if !origin.is_finite() || !extent.is_normal() {
            return None;
        }
        let region = (span / pitch + Vec2::splat(2.0 * border)) / side;
        let (center, pairs) = gaussian(self.sigma / pitch);
        Some(Parameters {
            projection: camera.projection,
            plane: [self.sin, self.cos, self.height, camera.depth[0]],
            eye: camera.eye.extend(camera.depth[1]).to_array(),
            rotation: camera.rotation.to_array(),
            light: self.ray.extend(self.opacity).to_array(),
            mask: [origin.x, origin.y, extent, center],
            region: [region.x, region.y, 0.0, 0.0],
            pairs,
        })
    }
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Parameters {
    projection: [f32; 4],
    plane: [f32; 4],
    eye: [f32; 4],
    rotation: [f32; 4],
    light: [f32; 4],
    mask: [f32; 4],
    region: [f32; 4],
    pairs: [[f32; 4]; 12],
}

fn gaussian(sigma: f32) -> (f32, [[f32; 4]; 12]) {
    let mut pairs = [[0.0; 4]; 12];
    let mut sum = 1.0;
    if sigma > 0.0 {
        let weight = |d: f32| (-0.5 * (d / sigma).powi(2)).exp();
        // Two adjacent taps share one linear sample at their weighted mean.
        for (i, pair) in (1_u16..=24).step_by(2).zip(&mut pairs) {
            let x = f32::from(i);
            let b = weight(x + 1.0);
            let w = weight(x) + b;
            if w == 0.0 {
                break;
            }
            *pair = [x + b / w, w, 0.0, 0.0];
            sum += 2.0 * w;
        }
    }
    (sum.recip(), pairs)
}

#[derive(Clone, Copy)]
struct Bounds {
    lo: Vec3,
    hi: Vec3,
}

struct Entry {
    scene: Weak<Scene>,
    bounds: Arc<[Bounds]>,
}

// Bound the animated mask in draw-count work after the first frame.
#[derive(Default)]
pub(super) struct BoundsCache(Mutex<VecDeque<Entry>>);

impl BoundsCache {
    fn get(&self, scene: &Arc<Scene>) -> Arc<[Bounds]> {
        let lock = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = lock()
            .iter()
            .find(|e| e.scene.as_ptr() == Arc::as_ptr(scene))
        {
            return Arc::clone(&entry.bounds);
        }
        let bounds: Arc<[Bounds]> = scene
            .primitives
            .iter()
            .map(|primitive| {
                let mut lo = Vec3::splat(f32::INFINITY);
                let mut hi = -lo;
                for &i in &primitive.indices {
                    let p = Vec3::from(primitive.vertices[i as usize].position);
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
                Bounds { lo, hi }
            })
            .collect();
        let mut entries = lock();
        entries.retain(|e| e.scene.strong_count() != 0);
        entries.push_front(Entry {
            scene: Arc::downgrade(scene),
            bounds: Arc::clone(&bounds),
        });
        entries.truncate(super::super::MAX_SCENES);
        bounds
    }
}
