//! The model store supplies verified, self-contained scene data to the compositor.
use glam::Mat4;
use std::sync::Arc;
#[cfg(any(test, feature = "test-util"))]
pub(crate) mod fixture;
mod store;
pub use store::ModelStore;

mod bindings;
pub(crate) mod exposure;
pub(crate) use bindings::{ModelBindings, ModelCache, PublishedModels};
mod load;
pub(crate) use load::{CameraPose, decode};

#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(crate) struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub tangent: [f32; 4],
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub color: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Texture {
    pub image: usize,
    pub uv: u32,
    pub wrap_s: Wrap,
    pub wrap_t: Wrap,
    pub nearest: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Wrap {
    Repeat,
    Mirror,
    Clamp,
}

#[derive(Debug)]
pub(crate) struct Material {
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    pub alpha_cutoff: Option<f32>,
    pub double_sided: bool,
    pub color_map: Option<Texture>,
    pub metallic_roughness_map: Option<Texture>,
    pub normal_map: Option<Texture>,
    pub emissive_map: Option<Texture>,
    pub occlusion_map: Option<Texture>,
}

#[derive(Debug)]
pub(crate) struct Primitive {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: Material,
}

#[derive(Debug)]
pub(crate) struct Scene {
    pub primitives: Vec<Primitive>,
    pub images: Vec<image::RgbaImage>,
    pub triangles: u32,
    pub animation: Option<String>,
    pub ignored_extensions: Vec<String>,
    pub byte_cost: u64,
    pub(crate) rig: load::Rig,
}

#[derive(Clone, Debug)]
pub(crate) struct Draw {
    pub primitive: usize,
    pub transform: Mat4,
    pub mirrored: bool,
}

/// File poses vary across samples. A matched calibration is fixed to the
/// plate and resolves the foot of each pose on the same reference plane.
#[derive(Debug, Clone, Copy)]
pub(crate) enum View {
    File(CameraPose),
    Matched(kinewright_core::MatchedCamera),
}

#[derive(Debug, Clone)]
pub struct ModelFrame {
    pub(crate) scene: Arc<Scene>,
    pub(crate) draws: Arc<[Draw]>,
    pub(crate) camera: Option<View>,
    pub(crate) exposure: Option<Arc<exposure::Exposure>>,
    pub(crate) look: kinewright_core::ModelLook,
    pub(crate) floor: Option<kinewright_core::ModelFloorLook>,
}
