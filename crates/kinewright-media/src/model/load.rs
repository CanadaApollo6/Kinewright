use super::{Draw, Material, Primitive, Scene, Texture, Vertex, Wrap};
use animation::Clock;
pub(crate) use camera::CameraPose;
use glam::{DMat4, DVec3, Vec3};
use kinewright_core::MediaError;
pub(crate) use screen::ScreenPart;
use std::ops::Range;

mod animation;
mod camera;
mod document;
mod geometry;
mod identity;
mod screen;
mod surface;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) struct Rig {
    nodes: Vec<Node>,
    normalize: DMat4,
    /// Lowest point of the normalized bind pose.
    floor: f32,
    /// What each draw can show, in the order of `draws`.
    parts: Vec<Option<ScreenPart>>,
    /// Eligible draw slots in catalog order. Comparing a saved list on a cache
    /// hit takes no string allocations or sorting.
    catalog: Vec<usize>,
    cameras: Vec<camera::Camera>,
}

#[derive(Debug)]
struct Node {
    parent: Option<usize>,
    parts: Range<usize>,
    local: animation::Local,
}

fn invalid(message: &str) -> MediaError {
    MediaError::Backend(message.to_owned())
}

fn check_cancel(cancelled: &dyn Fn() -> bool) -> Result<(), MediaError> {
    if cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

pub(crate) fn decode(bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<Scene, MediaError> {
    check_cancel(cancelled)?;
    let (doc, bin) = document::read(bytes, cancelled)?;
    check_cancel(cancelled)?;
    if doc.nodes().len() > 8192 {
        return Err(invalid("Reduce the GLB to 8,192 nodes."));
    }
    let mut animation = animation::read(&doc, &bin, cancelled)?;
    let mut geometry = geometry::Geometry::new(&doc);
    let (mut rig, sources) = Rig::read(&doc, &bin, &mut geometry, &mut animation, cancelled)?;
    if geometry.triangles == 0 {
        return Err(invalid("The default scene has no visible triangles."));
    }
    (rig.normalize, rig.floor) = rig.normalization(&geometry.primitives, cancelled)?;
    rig.draws(Clock::new(0., 0.)?)?;
    let images = surface::images(&doc, &bin, &mut geometry.primitives, cancelled)?;
    let mut root = doc.into_json();
    let mut scene = Scene {
        primitives: geometry.primitives,
        triangles: geometry.triangles,
        images,
        animation: animation.name,
        ignored_extensions: std::mem::take(&mut root.extensions_used),
        rig,
        byte_cost: 0,
    };
    scene.byte_cost = scene.resident_bytes();
    // Models were admitted before they had a camera list, so its empty header is free.
    if scene.byte_cost - size_of_val(&scene.rig.cameras) as u64 > 256 * 1024 * 1024 {
        return Err(invalid("Reduce the decoded model to 256 MiB or less."));
    }
    // Added after the limit, so that it cannot turn away a model that fits.
    let paths = identity::paths(&root, &scene.rig.nodes, &sources, cancelled)?;
    let mut file = identity::FileDigest::new(bytes);
    scene.rig.parts = screen::read(&root, &sources, &scene, &paths, &mut file, cancelled)?;
    scene.rig.cameras = camera::read(&root, &sources, &scene.rig, &paths, &mut file, cancelled)?;
    let rig = &mut scene.rig;
    rig.catalog = (0..rig.parts.len())
        .filter(|&i| rig.parts[i].is_some())
        .collect();
    rig.catalog
        .sort_unstable_by_key(|&i| rig.parts[i].as_ref().map(|p| &p.key));
    scene.byte_cost = scene.resident_bytes();
    check_cancel(cancelled)?;
    Ok(scene)
}

impl Rig {
    fn read(
        doc: &gltf::Document,
        bin: &[u8],
        geometry: &mut geometry::Geometry,
        animation: &mut animation::Animation,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Self, Vec<usize>), MediaError> {
        let root = doc.as_json();
        let scene = doc
            .default_scene()
            .or_else(|| doc.scenes().next())
            .ok_or_else(|| invalid("The GLB has no scene."))?;
        let mut parents = vec![None; root.nodes.len()];
        for (index, node) in root.nodes.iter().enumerate() {
            for child in node.children.iter().flatten() {
                if parents[child.value()].replace(index).is_some() {
                    return Err(invalid("A GLB node has multiple parents."));
                }
            }
        }
        for mut ancestor in parents.iter().copied() {
            let mut depth = 1;
            while let Some(parent) = ancestor {
                depth += 1;
                if depth > 128 {
                    return Err(invalid(
                        "Remove cycles or reduce the GLB hierarchy to 128 levels.",
                    ));
                }
                ancestor = parents[parent];
            }
        }
        let mut stack = Vec::new();
        let mut seen = vec![false; root.nodes.len()];
        for index in root.scenes[scene.index()]
            .nodes
            .iter()
            .rev()
            .map(gltf::json::Index::value)
        {
            if parents[index].is_some() || seen[index] {
                return Err(invalid("Invalid GLB scene roots."));
            }
            seen[index] = true;
            stack.push((index, None));
        }
        let mut nodes = Vec::new();
        let mut sources = Vec::new();
        while let Some((index, parent)) = stack.pop() {
            check_cancel(cancelled)?;
            let node = &root.nodes[index];
            let local =
                animation::Local::new(node, std::mem::take(&mut animation.channels[index]))?;
            let parts = match node.mesh {
                Some(id) => {
                    geometry.instance(&doc.meshes().nth(id.value()).unwrap(), bin, cancelled)?
                }
                None => 0..0,
            };
            for child in node.children.iter().flatten().rev() {
                stack.push((child.value(), Some(nodes.len())));
            }
            nodes.push(Node {
                parent,
                parts,
                local,
            });
            sources.push(index);
        }
        let rig = Self {
            nodes,
            normalize: DMat4::IDENTITY,
            floor: 0.,
            parts: Vec::new(),
            catalog: Vec::new(),
            cameras: Vec::new(),
        };
        Ok((rig, sources))
    }

    fn transforms(&self, clock: Option<Clock>) -> Result<Vec<(DMat4, f64)>, MediaError> {
        let mut world = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let (parent, winding) = node
                .parent
                .map_or((DMat4::IDENTITY, 1.0), |index| world[index]);
            let local = node.local.matrix(clock)?;
            let matrix = parent * local;
            if !matrix.is_finite() {
                return Err(invalid("GLB node transform exceeds the supported range."));
            }
            // A zero scale flattens the entire subtree. Determinants of the
            // rounded world or camera matrices can give a plane either sign.
            let determinant = local.determinant();
            let sign = if determinant == 0.0 {
                0.0
            } else {
                determinant.signum()
            };
            world.push((matrix, winding * sign));
        }
        Ok(world)
    }

    fn draws(&self, clock: Clock) -> Result<Vec<Draw>, MediaError> {
        let mut draws = Vec::new();
        for (node, (world, winding)) in self.nodes.iter().zip(self.transforms(Some(clock))?) {
            let transform = (self.normalize * world).as_mat4();
            if !transform.is_finite() {
                return Err(invalid("GLB node transform exceeds the supported range."));
            }
            draws.extend(node.parts.clone().map(|primitive| Draw {
                primitive,
                transform,
                mirrored: winding < 0.0,
            }));
        }
        Ok(draws)
    }

    // Center in world space before rounding to the GPU format. Large offsets
    // can otherwise round all three corners of a small face to the same point.
    fn normalization(
        &self,
        primitives: &[Primitive],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(DMat4, f32), MediaError> {
        let transforms = self.transforms(None)?;
        let visit = |point: &mut dyn FnMut(DVec3)| -> Result<(), MediaError> {
            for (node, (transform, _)) in self.nodes.iter().zip(&transforms) {
                for part in &primitives[node.parts.clone()] {
                    for (i, face) in part.indices.as_chunks::<3>().0.iter().enumerate() {
                        if i.is_multiple_of(4096) {
                            check_cancel(cancelled)?;
                        }
                        let [a, b, c] = face.map(|index| {
                            let vertex = Vec3::from(part.vertices[index as usize].position);
                            vertex.as_dvec3()
                        });
                        // Test transformed edges before a large world translation can
                        // perturb a collinear face. Allow for the two matrix products.
                        let base_edge = transform.transform_vector3(b - a);
                        let side_edge = transform.transform_vector3(c - a);
                        if base_edge.cross(side_edge).length()
                            <= 16. * f64::EPSILON * base_edge.length() * side_edge.length()
                        {
                            continue;
                        }
                        for vertex in [a, b, c] {
                            let p = transform.transform_point3(vertex);
                            if !p.is_finite() {
                                return Err(invalid("Invalid GLB vertex transform."));
                            }
                            point(p);
                        }
                    }
                }
            }
            Ok(())
        };
        let mut min = DVec3::splat(f64::INFINITY);
        let mut max = DVec3::splat(f64::NEG_INFINITY);
        visit(&mut |p| {
            min = min.min(p);
            max = max.max(p);
        })?;
        let center = min * 0.5 + max * 0.5;
        let mut radius_sq = 0_f64;
        visit(&mut |p| radius_sq = radius_sq.max(p.distance_squared(center)))?;
        if radius_sq <= 0. || !radius_sq.is_finite() {
            return Err(invalid("The model has empty or invalid bounds."));
        }
        let scale = radius_sq.sqrt().recip();
        let floor = ((min - center) * scale).as_vec3().y;
        let normalize = DMat4::from_scale(DVec3::splat(scale)) * DMat4::from_translation(-center);
        Ok((normalize, floor))
    }
}

impl Scene {
    pub(crate) fn pose(&self, seconds: f64) -> Result<Vec<Draw>, MediaError> {
        self.exposure_pose(seconds, seconds)
    }

    /// One sample of an exposure around `center_seconds`. Stepped channels keep
    /// their value at the center.
    pub(crate) fn exposure_pose(
        &self,
        seconds: f64,
        center_seconds: f64,
    ) -> Result<Vec<Draw>, MediaError> {
        self.rig.draws(Clock::new(seconds, center_seconds)?)
    }

    /// Every usable camera, sorted and without repeats.
    pub(crate) fn camera_keys(&self) -> Vec<String> {
        self.camera_catalog().cloned().collect()
    }

    fn camera_catalog(&self) -> impl Iterator<Item = &String> {
        self.rig.cameras.iter().map(|camera| &camera.key)
    }

    /// The view of one camera on the clock of `exposure_pose`.
    pub(crate) fn camera_pose(
        &self,
        key: &str,
        seconds: f64,
        center_seconds: f64,
    ) -> Result<CameraPose, MediaError> {
        self.rig
            .camera_pose(key, Clock::new(seconds, center_seconds)?)
    }

    /// The surface of one draw from `pose`, if it can show a shot.
    pub(crate) fn screen_part(&self, draw: usize) -> Option<&ScreenPart> {
        self.rig.parts.get(draw)?.as_ref()
    }

    fn catalog(&self) -> impl Iterator<Item = &String> {
        self.rig
            .catalog
            .iter()
            .filter_map(|&i| self.screen_part(i).map(|part| &part.key))
    }

    pub(super) fn matches_asset(&self, asset: &kinewright_core::ModelAsset) -> bool {
        self.triangles == asset.triangles
            && self.animation == asset.animation
            && self.ignored_extensions == asset.ignored_extensions
            && asset
                .parts
                .as_ref()
                .is_none_or(|keys| self.catalog().eq(keys))
            && asset
                .cameras
                .as_ref()
                .is_none_or(|keys| self.camera_catalog().eq(keys))
    }

    /// Every surface key, sorted and without repeats.
    pub(crate) fn screen_parts(&self) -> Vec<String> {
        self.catalog().cloned().collect()
    }

    pub(crate) fn screen_draw(&self, key: &str) -> Option<usize> {
        let slots = &self.rig.catalog;
        let i = slots
            .binary_search_by_key(&Some(key), |&draw| {
                self.screen_part(draw).map(|p| p.key.as_str())
            })
            .ok()?;
        Some(slots[i])
    }

    /// Height of the model's foot in the bind pose, before its look is applied.
    pub(crate) fn floor_y(&self) -> f32 {
        self.rig.floor
    }

    fn resident_bytes(&self) -> u64 {
        let mut bytes = size_of::<Self>()
            + storage(&self.primitives)
            + storage(&self.images)
            + storage(&self.rig.nodes)
            + storage(&self.rig.parts)
            + storage(&self.rig.catalog)
            + storage(&self.rig.cameras)
            + storage(&self.ignored_extensions)
            + self.animation.as_ref().map_or(0, String::capacity);
        for p in &self.primitives {
            bytes += storage(&p.indices) + storage(&p.vertices);
        }
        for node in &self.rig.nodes {
            bytes += node.local.heap_bytes();
        }
        for part in self.rig.parts.iter().flatten() {
            bytes += part.key.capacity();
        }
        for camera in &self.rig.cameras {
            bytes += camera.key.capacity();
        }
        for image in &self.images {
            bytes += image.as_raw().capacity();
        }
        for extension in &self.ignored_extensions {
            bytes += extension.capacity();
        }
        bytes as u64
    }
}

fn storage<T>(values: &Vec<T>) -> usize {
    values.capacity() * size_of::<T>()
}
