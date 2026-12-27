//! Names the drawn surfaces that can show a shot. A stable key depends only on
//! the file's own names. Every other surface is tied to the exact file bytes.

use super::{Primitive, Scene, check_cancel, valid_name};
use glam::Vec2;
use kinewright_core::MediaError;
use std::collections::HashMap;

#[derive(Debug)]
pub(crate) struct ScreenPart {
    pub(crate) key: String,
    /// Texture coordinate set, 0 or 1.
    pub(crate) uv: u32,
    /// Least u and v, then greatest u and v, over the indexed vertices.
    pub(crate) bounds: [f32; 4],
}

/// One entry for each draw of the rig. `sources` holds the glTF node of each rig node.
pub(super) fn read(
    root: &gltf::json::Root,
    sources: &[usize],
    scene: &Scene,
    bytes: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Option<ScreenPart>>, MediaError> {
    let mut surfaces = Vec::with_capacity(scene.primitives.len());
    for primitive in &scene.primitives {
        surfaces.push(surface(primitive, cancelled)?);
    }
    let nodes = &scene.rig.nodes;
    // Chain digests from parent to child, so a deep hierarchy is never spelled out per draw.
    let mut paths: Vec<Option<String>> = Vec::with_capacity(nodes.len());
    let mut meshes_at = HashMap::new();
    for (node, &source) in nodes.iter().zip(sources) {
        check_cancel(cancelled)?;
        let parent = node
            .parent
            .map_or(Some(""), |index| paths[index].as_deref());
        let name = root.nodes[source].name.as_deref().filter(|s| named(s));
        let path = parent.zip(name).map(|(parent, name)| {
            let fields = ["kinewright model path 1", parent, name];
            digest(&fields.map(str::as_bytes))
        });
        if let Some(path) = path.as_ref().filter(|_| !node.parts.is_empty()) {
            *meshes_at.entry(path.clone()).or_insert(0) += 1;
        }
        paths.push(path);
    }

    let mut file = None;
    let mut parts = Vec::with_capacity(nodes.iter().map(|node| node.parts.len()).sum());
    for ((node, &source), path) in nodes.iter().zip(sources).zip(&paths) {
        check_cancel(cancelled)?;
        let source = &root.nodes[source];
        let Some(mesh) = source.mesh else {
            continue;
        };
        let path = path.as_ref().filter(|&path| meshes_at[path] == 1);
        let materials = root.meshes[mesh.value()].primitives.iter().map(|part| {
            part.material
                .and_then(|index| root.materials[index.value()].name.as_deref())
                .filter(|name| !name.is_empty())
        });
        let mut parts_with = HashMap::new();
        for name in materials.clone().flatten().filter(|s| named(s)) {
            *parts_with.entry(name).or_insert(0) += 1;
        }
        for (primitive, material) in node.parts.clone().zip(materials) {
            let draw = parts.len() as u64;
            let Some((uv, bounds)) = surfaces[primitive] else {
                parts.push(None);
                continue;
            };
            let part = match material {
                None if node.parts.len() == 1 => Some(""),
                Some(name) if named(name) && parts_with[name] == 1 => Some(name),
                _ => None,
            };
            let label = [material, source.name.as_deref()]
                .into_iter()
                .flatten()
                .find_map(label);
            let (label, mark, id) = if let Some((path, part)) = path.zip(part) {
                let fields = [
                    b"kinewright model part 1",
                    path.as_bytes(),
                    part.as_bytes(),
                    &uv.to_le_bytes(),
                ];
                // A draw number here would change the key when the file is reordered.
                (label.unwrap_or("Part".into()), '#', digest(&fields))
            } else {
                let file = match &mut file {
                    Some(file) => file,
                    None => file.insert(file_digest(bytes, cancelled)?),
                };
                let fields = [
                    b"kinewright model draw 1",
                    file.as_bytes(),
                    &draw.to_le_bytes(),
                    &uv.to_le_bytes(),
                ];
                let label = label.unwrap_or_else(|| format!("Part {}", draw + 1));
                (label, '@', digest(&fields))
            };
            parts.push(Some(ScreenPart {
                key: format!("{label}{mark}{}", &id[..32]),
                uv,
                bounds,
            }));
        }
    }
    Ok(parts)
}

fn named(name: &str) -> bool {
    valid_name(name) && !name.trim().is_empty()
}

fn file_digest(bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<String, MediaError> {
    use std::fmt::Write as _;
    let mut hash = kinewright_hash::Sha256::new();
    for chunk in bytes.chunks(1024 * 1024) {
        check_cancel(cancelled)?;
        hash.update(chunk);
    }
    let mut encoded = String::with_capacity(64);
    for byte in hash.finalize() {
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(encoded)
}

fn digest(fields: &[&[u8]]) -> String {
    let mut data = Vec::new();
    for field in fields {
        data.extend((field.len() as u64).to_le_bytes());
        data.extend_from_slice(field);
    }
    crate::sha256_bytes(&data)
}

/// Up to 31 bytes of readable text. Many draws can share one very long name.
fn label(name: &str) -> Option<String> {
    let mut text = String::new();
    for c in name.chars().take(256) {
        let c = if c.is_control() || matches!(c, '"' | '\\' | '#' | '@') {
            ' '
        } else {
            c
        };
        if text.is_empty() && c.is_whitespace() {
            continue;
        }
        if text.len() + c.len_utf8() > 31 {
            break;
        }
        text.push(c);
    }
    text.truncate(text.trim_end().len());
    (!text.is_empty()).then_some(text)
}

type Surface = (u32, [f32; 4]);

fn surface(
    primitive: &Primitive,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Surface>, MediaError> {
    let material = &primitive.material;
    let sampled = [material.color_map, material.emissive_map];
    let mut tried = [false; 2];
    for uv in sampled.iter().flatten().map(|map| map.uv).chain([0, 1]) {
        if std::mem::replace(&mut tried[uv as usize], true) {
            continue;
        }
        if let Some(bounds) = coverage(primitive, uv, cancelled)? {
            return Ok(Some((uv, bounds)));
        }
    }
    Ok(None)
}

/// A missing attribute was read as zeros, which cover nothing.
fn coverage(
    primitive: &Primitive,
    uv: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<[f32; 4]>, MediaError> {
    let mut min = Vec2::INFINITY;
    let mut max = Vec2::NEG_INFINITY;
    let mut covered = false;
    for (i, face) in primitive.indices.as_chunks::<3>().0.iter().enumerate() {
        if i.is_multiple_of(4096) {
            check_cancel(cancelled)?;
        }
        let face = face.map(|index| {
            let vertex = &primitive.vertices[index as usize];
            Vec2::from(if uv == 0 { vertex.uv0 } else { vertex.uv1 })
        });
        for corner in face {
            min = min.min(corner);
            max = max.max(corner);
        }
        covered = covered || has_area(face);
    }
    // Both the span and its reciprocal must survive a GPU that flushes subnormals.
    let usable = |span: f32| span.is_normal() && span.recip().is_normal();
    let span = max - min;
    Ok((covered && usable(span.x) && usable(span.y)).then_some([min.x, min.y, max.x, max.y]))
}

/// More area than f32 rounding alone can give three corners on one line.
fn has_area(face: [Vec2; 3]) -> bool {
    let [a, b, c] = face.map(|corner| corner.as_dvec2());
    let (base, side) = (b - a, c - a);
    let error = a.abs().max(b.abs()).max(c.abs()) * f64::from(f32::EPSILON);
    let reach = base.abs() + side.abs();
    base.perp_dot(side).abs() > error.x * reach.y + error.y * reach.x
}
