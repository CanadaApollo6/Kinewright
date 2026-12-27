use super::{Draw, Material, Primitive, Scene, Texture, Vertex, Wrap};
use glam::{Mat4, Quat, Vec3, Vec4};
use kinewright_core::MediaError;
use std::ops::Range;

mod document;
mod geometry;
mod surface;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) struct Rig {
    nodes: Vec<Node>,
    normalize: Mat4,
}

#[derive(Debug)]
struct Node {
    parent: Option<usize>,
    parts: Range<usize>,
    bind: Mat4,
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
    if doc.animations().next().is_some() {
        return Err(invalid("GLB animation unavailable."));
    }
    let mut geometry = geometry::Geometry::new(&doc);
    let mut rig = Rig::read(&doc, &bin, &mut geometry, cancelled)?;
    if geometry.triangles == 0 {
        return Err(invalid("The default scene has no visible triangles."));
    }
    let bind = rig.draws()?;
    rig.normalize = normalization(&geometry.primitives, &bind, cancelled)?;
    let images = surface::images(&doc, &bin, cancelled)?;
    let mut scene = Scene {
        primitives: geometry.primitives,
        triangles: geometry.triangles,
        images,
        animation: None,
        ignored_extensions: doc.into_json().extensions_used,
        rig,
        byte_cost: 0,
    };
    scene.byte_cost = scene.resident_bytes();
    if scene.byte_cost > 256 * 1024 * 1024 {
        return Err(invalid("Reduce the decoded model to 256 MiB or less."));
    }
    check_cancel(cancelled)?;
    Ok(scene)
}

impl Rig {
    fn read(
        doc: &gltf::Document,
        bin: &[u8],
        geometry: &mut geometry::Geometry,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, MediaError> {
        let root = doc.as_json();
        if root.nodes.len() > 8192 {
            return Err(invalid("Reduce the GLB to 8,192 nodes."));
        }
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
        while let Some((index, parent)) = stack.pop() {
            check_cancel(cancelled)?;
            let node = &root.nodes[index];
            let bind = bind_matrix(node)?;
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
                bind,
            });
        }
        Ok(Self {
            nodes,
            normalize: Mat4::IDENTITY,
        })
    }

    fn draws(&self) -> Result<Vec<Draw>, MediaError> {
        let mut world = Vec::with_capacity(self.nodes.len());
        let mut draws = Vec::new();
        for node in &self.nodes {
            let parent = node.parent.map_or(self.normalize, |index| world[index]);
            let transform = parent * node.bind;
            if !transform.is_finite() {
                return Err(invalid("GLB node transform exceeds the supported range."));
            }
            world.push(transform);
            draws.extend(node.parts.clone().map(|primitive| Draw {
                primitive,
                transform,
            }));
        }
        Ok(draws)
    }
}

fn bind_matrix(node: &gltf::json::scene::Node) -> Result<Mat4, MediaError> {
    if let Some(matrix) = node.matrix {
        let m = Mat4::from_cols_array(&matrix);
        if node.rotation.is_some()
            || node.scale.is_some()
            || node.translation.is_some()
            || m.row(3) != Vec4::W
        {
            return Err(invalid("Invalid GLB node matrix."));
        }
        return Ok(m);
    }
    let rotation = Quat::from_array(node.rotation.unwrap_or_default().0);
    if (rotation.length_squared() - 1.).abs() > 0.001 || !rotation.is_finite() {
        return Err(invalid("Invalid GLB node rotation."));
    }
    Ok(Mat4::from_scale_rotation_translation(
        node.scale.unwrap_or([1.; 3]).into(),
        rotation.normalize(),
        node.translation.unwrap_or_default().into(),
    ))
}

fn normalization(
    primitives: &[Primitive],
    draws: &[Draw],
    cancelled: &dyn Fn() -> bool,
) -> Result<Mat4, MediaError> {
    let points = || {
        draws.iter().flat_map(|draw| {
            let part = &primitives[draw.primitive];
            part.indices.iter().map(move |&i| {
                draw.transform
                    .transform_point3(Vec3::from(part.vertices[i as usize].position))
            })
        })
    };
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (i, p) in points().enumerate() {
        if i.is_multiple_of(4096) {
            check_cancel(cancelled)?;
        }
        if !p.is_finite() {
            return Err(invalid("Invalid GLB vertex transform."));
        }
        min = min.min(p);
        max = max.max(p);
    }
    let center = min * 0.5 + max * 0.5;
    let mut radius = 0_f32;
    for (i, p) in points().enumerate() {
        if i.is_multiple_of(4096) {
            check_cancel(cancelled)?;
        }
        radius = radius.max(p.distance_squared(center));
    }
    let scale = radius.sqrt().recip();
    let matrix = Mat4::from_scale(Vec3::splat(scale)) * Mat4::from_translation(-center);
    if scale <= 0. || !matrix.is_finite() {
        return Err(invalid("The model has empty or invalid bounds."));
    }
    Ok(matrix)
}

impl Scene {
    pub(crate) fn pose(&self, seconds: f64) -> Result<Vec<Draw>, MediaError> {
        if !seconds.is_finite() {
            return Err(invalid("Invalid model animation time."));
        }
        self.rig.draws()
    }

    fn resident_bytes(&self) -> u64 {
        let mut bytes = size_of::<Self>()
            + storage(&self.primitives)
            + storage(&self.images)
            + storage(&self.rig.nodes)
            + storage(&self.ignored_extensions)
            + self.animation.as_ref().map_or(0, String::capacity);
        for p in &self.primitives {
            bytes += storage(&p.indices) + storage(&p.vertices);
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
