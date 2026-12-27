//! Perspective cameras stored in the file. Only a camera whose view can be
//! posed at every time without shear, reflection or a flat axis is listed.

use super::{
    Rig,
    animation::Clock,
    identity::{FileDigest, digest, label},
    invalid,
};
use glam::{DMat3, DMat4, DVec3};
use gltf::json::{camera::Type, validation::Checked};
use kinewright_core::MediaError;
use std::collections::HashMap;

/// As many as a saved project can list.
const CATALOG: usize = 64;
/// Shear and unequal scale allowed over a whole chain of parents. It moves a
/// point of a 2,000 px picture by about 0.1 px.
const FAULT: f64 = 1e-4;

/// The view of one camera in the normalized world of the draws.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CameraPose {
    pub(crate) eye: DVec3,
    /// Local +X is right, +Y is up and -Z is forward. A rotation without scale.
    pub(crate) camera_to_world: DMat3,
    /// Vertical field angle in radians.
    pub(crate) yfov: f64,
    pub(crate) aspect: Option<f64>,
    pub(crate) near: f64,
    pub(crate) far: Option<f64>,
}

#[derive(Debug)]
pub(super) struct Camera {
    pub key: String,
    node: usize,
    lens: Lens,
}

/// Clipping distances are in the normalized world.
#[derive(Clone, Copy, Debug)]
struct Lens {
    yfov: f64,
    aspect: Option<f64>,
    near: f64,
    far: Option<f64>,
}

impl Lens {
    fn read(camera: &gltf::json::Camera, unit: f64) -> Option<Self> {
        let Checked::Valid(Type::Perspective) = camera.type_ else {
            return None;
        };
        let source = camera.perspective.as_ref()?;
        let lens = Self {
            yfov: source.yfov.into(),
            aspect: source.aspect_ratio.map(f64::from),
            near: f64::from(source.znear) * unit,
            far: source.zfar.map(|far| f64::from(far) * unit),
        };
        // The renderer works in f32. A subnormal divisor or an infinite factor has no picture.
        let drawable =
            |value: f64| (f64::from(f32::MIN_POSITIVE)..=f64::from(f32::MAX)).contains(&value);
        let angle = lens.yfov > 0. && lens.yfov < std::f64::consts::PI;
        let focal = (lens.yfov / 2.).tan().recip();
        (angle
            && drawable(focal)
            && lens
                .aspect
                .is_none_or(|aspect| drawable(aspect) && drawable(focal / aspect))
            && drawable(lens.near)
            && lens.far.is_none_or(|far| {
                let planes = glam::DVec2::new(lens.near, far).as_vec2();
                drawable(far) && planes.y > planes.x
            }))
        .then_some(lens)
    }
}

/// How far a transform is from a rotation with one positive scale, at worst,
/// over a range of poses.
#[derive(Clone, Copy)]
pub(super) struct Uniform {
    /// Frobenius norm of the Gram matrix at unit scale, less the identity.
    /// Rotations leave it alone, so a chain is no worse than its product.
    fault: f64,
    low: f64,
    high: f64,
}

impl Uniform {
    /// `None` for a flat or reflected matrix.
    pub fn of_matrix(matrix: DMat3) -> Option<Self> {
        let axes = [matrix.x_axis, matrix.y_axis, matrix.z_axis];
        let scale = (axes.map(DVec3::length_squared).iter().sum::<f64>() / 3.).sqrt();
        if !scale.is_normal() {
            return None;
        }
        let unit = matrix * scale.recip();
        let gram = unit.transpose() * unit - DMat3::IDENTITY;
        let fault = [gram.x_axis, gram.y_axis, gram.z_axis]
            .map(DVec3::length_squared)
            .iter()
            .sum::<f64>()
            .sqrt();
        (unit.determinant() > 0.).then_some(Self {
            fault,
            low: scale,
            high: scale,
        })
    }

    /// Covers every weighted average of the given scales.
    pub fn of_scales(scales: impl Iterator<Item = DVec3>) -> Option<Self> {
        let mut all = Self {
            fault: 0.,
            low: f64::INFINITY,
            high: 0.,
        };
        for scale in scales {
            let (low, high) = (scale.min_element(), scale.max_element());
            if low <= 0. || !scale.is_finite() {
                return None;
            }
            // Bounds the norm above for a diagonal matrix of these three scales.
            all.fault = all.fault.max(2. * (high - low) / low);
            all.low = all.low.min(low);
            all.high = all.high.max(high);
        }
        Some(all)
    }

    fn then(self, child: Self) -> Self {
        Self {
            fault: (1. + self.fault) * (1. + child.fault) - 1.,
            low: self.low * child.low,
            high: self.high * child.high,
        }
    }

    fn usable(self) -> bool {
        // Far inside the range of f64, so that no pose can lose its axes.
        self.fault <= FAULT && self.low >= 1e-100 && self.high <= 1e100
    }
}

/// Sorted by key. `sources` holds the glTF node of each rig node, and `paths` its name.
pub(super) fn read(
    root: &gltf::json::Root,
    sources: &[usize],
    rig: &Rig,
    paths: &[Option<String>],
    file: &mut FileDigest<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Camera>, MediaError> {
    let at = |source: usize| root.nodes[source].camera;
    // An unusable camera still makes its twin ambiguous.
    let mut cameras_at = HashMap::new();
    for (path, _) in paths
        .iter()
        .zip(sources)
        .filter(|&(_, &source)| at(source).is_some())
    {
        *cameras_at.entry(path.as_ref()).or_insert(0) += 1;
    }
    let mut cameras = Vec::new();
    if cameras_at.is_empty() {
        return Ok(cameras);
    }
    let unit = rig.normalize.x_axis.x;
    let mut chains: Vec<Option<Uniform>> = Vec::with_capacity(rig.nodes.len());
    let mut instance = 0;
    for (index, node) in rig.nodes.iter().enumerate() {
        super::check_cancel(cancelled)?;
        let local = node.local.uniform();
        let chain = match node.parent {
            Some(parent) => chains[parent].zip(local).map(|(a, b)| a.then(b)),
            None => local,
        };
        chains.push(chain);
        let source = sources[index];
        let Some(camera) = at(source) else {
            continue;
        };
        instance += 1;
        let camera = &root.cameras[camera.value()];
        let Some(lens) = Lens::read(camera, unit).filter(|_| chain.is_some_and(Uniform::usable))
        else {
            continue;
        };
        let name = root.nodes[source].name.as_deref().and_then(label);
        let path = paths[index]
            .as_ref()
            .filter(|&path| cameras_at[&Some(path)] == 1);
        let (label, mark, id) = if let Some(path) = path {
            let fields = [b"kinewright model camera path 1", path.as_bytes()];
            // The lens has a name too, but no part in the path. It must not change the key.
            (name.unwrap_or("Camera".into()), '#', digest(&fields))
        } else {
            let fields = [
                b"kinewright model camera file 1",
                file.hex(cancelled)?.as_bytes(),
                &(source as u64).to_le_bytes(),
            ];
            let label = name
                .or_else(|| camera.name.as_deref().and_then(label))
                .unwrap_or_else(|| format!("Camera {instance}"));
            (label, '@', digest(&fields))
        };
        cameras.push(Camera {
            key: format!("{label}{mark}{}", &id[..32]),
            node: index,
            lens,
        });
    }
    cameras.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    cameras.truncate(CATALOG);
    cameras.shrink_to_fit();
    Ok(cameras)
}

impl Rig {
    pub(super) fn camera_pose(&self, key: &str, clock: Clock) -> Result<CameraPose, MediaError> {
        let camera = self
            .cameras
            .binary_search_by(|camera| camera.key.as_str().cmp(key))
            .map(|i| &self.cameras[i])
            .map_err(|_| invalid("The model does not have this camera."))?;
        let mut chain = vec![camera.node];
        while let Some(parent) = self.nodes[chain[chain.len() - 1]].parent {
            chain.push(parent);
        }
        // From the root down, as the draws are posed.
        let mut world = DMat4::IDENTITY;
        for &node in chain.iter().rev() {
            world *= self.nodes[node].local.matrix(Some(clock))?;
        }
        let eye = self.normalize.transform_point3(world.w_axis.truncate());
        let axes = DMat3::from_mat4(world);
        // The catalog rules out bent axes. Twice its limit leaves room for rounding.
        if !eye.as_vec3().is_finite()
            || Uniform::of_matrix(axes).is_none_or(|axes| axes.fault > 2. * FAULT)
        {
            return Err(invalid("The camera has no usable view at this time."));
        }
        let back = axes.z_axis.normalize();
        let right = axes.y_axis.cross(back).normalize();
        let Lens {
            yfov,
            aspect,
            near,
            far,
        } = camera.lens;
        Ok(CameraPose {
            eye,
            camera_to_world: DMat3::from_cols(right, back.cross(right), back),
            yfov,
            aspect,
            near,
            far,
        })
    }
}
