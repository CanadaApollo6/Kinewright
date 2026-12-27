use super::{Primitive, Vertex, check_cancel, invalid, surface};
use glam::{Vec2, Vec3};
use gltf::{
    Semantic,
    accessor::{DataType, Dimensions},
    mesh::Mode,
};
use kinewright_core::{MODEL_TRIANGLE_LIMIT, MediaError};
use std::ops::Range;

const MAX_VERTICES: usize = 3 * MODEL_TRIANGLE_LIMIT as usize;

#[derive(Default)]
pub(super) struct Geometry {
    pub primitives: Vec<Primitive>,
    pub triangles: u32,
    meshes: Vec<Option<Range<usize>>>,
    inputs: usize,
    vertices: usize,
    faces: usize,
    draws: usize,
}

impl Geometry {
    pub fn new(doc: &gltf::Document) -> Self {
        Self {
            meshes: vec![None; doc.meshes().len()],
            ..Self::default()
        }
    }

    pub fn instance(
        &mut self,
        mesh: &gltf::Mesh<'_>,
        bin: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Range<usize>, MediaError> {
        self.draws += mesh.primitives().len();
        if self.draws > 2048 || mesh.primitives().len() == 0 {
            return Err(invalid(
                "Use meshes with 1 to 2,048 parts in total, including instances.",
            ));
        }
        let range = if let Some(range) = &self.meshes[mesh.index()] {
            range.clone()
        } else {
            let start = self.primitives.len();
            for part in mesh.primitives() {
                check_cancel(cancelled)?;
                let primitive = self.read(&part, bin, cancelled)?;
                self.primitives.push(primitive);
            }
            let range = start..self.primitives.len();
            self.meshes[mesh.index()] = Some(range.clone());
            range
        };
        for primitive in &self.primitives[range.clone()] {
            self.triangles += u32::try_from(primitive.indices.len() / 3).unwrap();
            if self.triangles > MODEL_TRIANGLE_LIMIT {
                return Err(invalid(
                    "Reduce the scene to 500,000 triangles including instances.",
                ));
            }
        }
        Ok(range)
    }

    fn read(
        &mut self,
        part: &gltf::Primitive<'_>,
        bin: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Primitive, MediaError> {
        let count = part
            .get(&Semantic::Positions)
            .ok_or_else(|| invalid("Missing vertex positions."))?
            .count();
        for (kind, a) in part.attributes() {
            if a.count() != count || !attribute_supported(&kind, &a) {
                return Err(invalid("Invalid GLB vertex attribute type or count."));
            }
        }
        let index_count = if let Some(indices) = part.indices() {
            if !matches!(
                indices.data_type(),
                DataType::U8 | DataType::U16 | DataType::U32
            ) || indices.normalized()
                || indices.dimensions() != Dimensions::Scalar
                || indices.view().is_some_and(|view| view.stride().is_some())
            {
                return Err(invalid("Invalid GLB index type."));
            }
            indices.count()
        } else {
            count
        };
        let mode = part.mode();
        let faces = match mode {
            Mode::Triangles if index_count.is_multiple_of(3) => index_count / 3,
            Mode::TriangleStrip | Mode::TriangleFan if index_count >= 3 => index_count - 2,
            _ => {
                return Err(invalid(
                    "Export complete triangles, triangle strips or triangle fans.",
                ));
            }
        };
        let flat = part.get(&Semantic::Normals).is_none();
        self.faces += faces;
        self.inputs += count;
        self.vertices += if flat { 3 * faces } else { count };
        if self.faces > MODEL_TRIANGLE_LIMIT as usize
            || self.inputs > MAX_VERTICES
            || self.vertices > MAX_VERTICES
        {
            return Err(invalid(
                "Reduce the GLB to 500,000 triangles and 1,500,000 vertices.",
            ));
        }
        let material = surface::material(part)?;
        let vertices = read_vertices(part, bin, count, cancelled)?;
        let reader = part.reader(|_| Some(bin));
        let source = if let Some(indices) = reader.read_indices() {
            indices.into_u32().collect::<Vec<_>>()
        } else {
            (0..u32::try_from(count).unwrap()).collect()
        };
        if source.len() != index_count || source.iter().any(|&index| index as usize >= count) {
            return Err(invalid("GLB triangle index outside the vertex list."));
        }
        let mut indices = Vec::with_capacity(faces * 3);
        let mut corners = if flat {
            Vec::with_capacity(faces * 3)
        } else {
            Vec::new()
        };
        for i in 0..faces {
            if i.is_multiple_of(4096) {
                check_cancel(cancelled)?;
            }
            let face = match mode {
                Mode::Triangles => [source[3 * i], source[3 * i + 1], source[3 * i + 2]],
                Mode::TriangleStrip if i.is_multiple_of(2) => {
                    [source[i], source[i + 1], source[i + 2]]
                }
                Mode::TriangleStrip => [source[i + 1], source[i], source[i + 2]],
                Mode::TriangleFan => [source[0], source[i + 1], source[i + 2]],
                _ => unreachable!(),
            };
            let [a, b, c] =
                face.map(|index| Vec3::from(vertices[index as usize].position).as_dvec3());
            let Some(normal) = (b - a).cross(c - a).try_normalize() else {
                continue;
            };
            if flat {
                for index in face {
                    let mut vertex = vertices[index as usize];
                    vertex.normal = normal.as_vec3().to_array();
                    vertex.tangent = [0.; 4];
                    indices.push(u32::try_from(corners.len()).unwrap());
                    corners.push(vertex);
                }
            } else {
                indices.extend_from_slice(&face);
            }
        }
        if indices.is_empty() {
            return Err(invalid("The GLB mesh has no nondegenerate triangles."));
        }
        Ok(Primitive {
            vertices: if flat { corners } else { vertices },
            indices,
            material,
        })
    }
}

fn attribute_supported(kind: &Semantic, a: &gltf::Accessor<'_>) -> bool {
    let float = a.data_type() == DataType::F32 && !a.normalized();
    let normalized = matches!(a.data_type(), DataType::U8 | DataType::U16) && a.normalized();
    match kind {
        Semantic::Positions | Semantic::Normals => float && a.dimensions() == Dimensions::Vec3,
        Semantic::Tangents => float && a.dimensions() == Dimensions::Vec4,
        Semantic::TexCoords(_) => (float || normalized) && a.dimensions() == Dimensions::Vec2,
        Semantic::Colors(_) => {
            (float || normalized) && matches!(a.dimensions(), Dimensions::Vec3 | Dimensions::Vec4)
        }
        Semantic::Joints(_) | Semantic::Weights(_) => false,
    }
}

fn read_vertices(
    part: &gltf::Primitive<'_>,
    bin: &[u8],
    count: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Vertex>, MediaError> {
    let reader = part.reader(|_| Some(bin));
    let positions = reader
        .read_positions()
        .ok_or_else(|| invalid("Invalid GLB positions."))?;
    let mut normals = reader.read_normals();
    let mut tangents = reader.read_tangents();
    let mut uv0 = reader
        .read_tex_coords(0)
        .map(gltf::mesh::util::ReadTexCoords::into_f32);
    let mut uv1 = reader
        .read_tex_coords(1)
        .map(gltf::mesh::util::ReadTexCoords::into_f32);
    let mut colors = reader
        .read_colors(0)
        .map(gltf::mesh::util::ReadColors::into_rgba_f32);
    let mut vertices = Vec::with_capacity(count);
    for (i, position) in positions.enumerate() {
        if i.is_multiple_of(4096) {
            check_cancel(cancelled)?;
        }
        let mut v = Vertex {
            position,
            color: colors.as_mut().and_then(Iterator::next).unwrap_or([1.; 4]),
            uv0: uv0.as_mut().and_then(Iterator::next).unwrap_or_default(),
            uv1: uv1.as_mut().and_then(Iterator::next).unwrap_or_default(),
            ..Vertex::default()
        };
        if !Vec3::from(position).is_finite()
            || !Vec2::from(v.uv0).is_finite()
            || !Vec2::from(v.uv1).is_finite()
            || !v.color.iter().all(|c| (0.0..=1.).contains(c))
        {
            return Err(invalid("Invalid GLB vertex values."));
        }
        if let Some(n) = normals.as_mut().and_then(Iterator::next) {
            v.normal = Vec3::from(n)
                .try_normalize()
                .ok_or_else(|| invalid("Invalid GLB vertex normal."))?
                .to_array();
        }
        if let Some([x, y, z, w]) = tangents.as_mut().and_then(Iterator::next) {
            if !matches!(w, 1.0 | -1.0) {
                return Err(invalid("Invalid GLB tangent handedness."));
            }
            v.tangent = Vec3::new(x, y, z)
                .try_normalize()
                .ok_or_else(|| invalid("Invalid GLB vertex tangent."))?
                .extend(w)
                .to_array();
        }
        vertices.push(v);
    }
    Ok(vertices)
}
