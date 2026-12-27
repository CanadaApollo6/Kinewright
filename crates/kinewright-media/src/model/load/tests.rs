use super::{Scene, decode};
use glam::Vec3;
use kinewright_core::MediaError;
use serde_json::{Value, json};

mod camera;
mod exposure;
mod screen;

struct Fixture {
    root: Value,
    bytes: Vec<u8>,
}

impl Fixture {
    fn triangle() -> Self {
        let mut file = Self {
            root: json!({
                "asset":{"version":"2.0"},
                "scenes":[{"nodes":[0]}],
                "nodes":[{"mesh":0}],
                "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
                "bufferViews":[], "accessors":[]
            }),
            bytes: Vec::new(),
        };
        file.floats("VEC3", &[-1., -1., 0., 1., -1., 0., -1., 1., 0.]);
        file.root["accessors"][0]["min"] = json!([-1, -1, 0]);
        file.root["accessors"][0]["max"] = json!([1, 1, 0]);
        file
    }

    fn view(&mut self, bytes: &[u8]) -> usize {
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let views = self.root["bufferViews"].as_array_mut().unwrap();
        views.push(json!({"buffer":0,"byteOffset":self.bytes.len(),"byteLength":bytes.len()}));
        self.bytes.extend_from_slice(bytes);
        views.len() - 1
    }

    fn floats(&mut self, kind: &str, data: &[f32]) -> usize {
        let width = match kind {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => unreachable!(),
        };
        let view = self.view(
            &data
                .iter()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let accessors = self.root["accessors"].as_array_mut().unwrap();
        accessors.push(
            json!({"bufferView":view,"componentType":5126,"type":kind,"count":data.len()/width}),
        );
        accessors.len() - 1
    }

    fn glb(&self) -> Vec<u8> {
        let mut root = self.root.clone();
        if root.get("buffers").is_none() {
            root["buffers"] = json!([{"byteLength":self.bytes.len()}]);
        }
        gltf::binary::Glb {
            header: gltf::binary::Header {
                magic: *b"glTF",
                version: 2,
                length: 0,
            },
            json: serde_json::to_vec(&root).unwrap().into(),
            bin: Some(self.bytes.as_slice().into()),
        }
        .to_vec()
        .unwrap()
    }

    fn load(&self) -> Result<Scene, MediaError> {
        decode(&self.glb(), &|| false)
    }

    fn refused(&self, reason: &str) {
        let err = self.load().unwrap_err().to_string();
        assert!(
            err.to_lowercase().contains(reason),
            "{err} should mention {reason}"
        );
        assert!(!err.contains("PRIVATE"));
    }
}

fn close(got: Vec3, want: Vec3) {
    assert!(got.abs_diff_eq(want, 0.000_01), "{got:?} != {want:?}");
}

#[test]
fn absent_attributes_use_flat_normals_white_colors_and_default_material() {
    let scene = Fixture::triangle().load().unwrap();
    assert_eq!(scene.triangles, 1);
    assert!(scene.animation.is_none());
    assert_eq!(scene.images.len(), 0);
    let mesh = &scene.primitives[0];
    assert_eq!(mesh.indices, [0, 1, 2]);
    for v in &mesh.vertices {
        close(v.normal.into(), Vec3::Z);
        assert_eq!(v.color.map(f32::to_bits), [1_f32.to_bits(); 4]);
        assert_eq!(v.tangent.map(f32::to_bits), [0; 4]);
        close(Vec3::new(v.uv0[0], v.uv0[1], v.uv1[0]), Vec3::ZERO);
    }
    assert_eq!(
        mesh.material.base_color.map(f32::to_bits),
        [1_f32.to_bits(); 4]
    );
    assert_eq!(mesh.material.metallic.to_bits(), 1_f32.to_bits());
    assert_eq!(mesh.material.roughness.to_bits(), 1_f32.to_bits());
    assert!(mesh.material.alpha_cutoff.is_none());
    assert!(scene.byte_cost >= (3 * size_of_val(&mesh.vertices[0]) + 12) as u64);
    let draw = &scene.pose(0.).unwrap()[0];
    close(
        draw.transform.transform_point3(Vec3::new(-1., 1., 0.)),
        Vec3::new(-1., 1., 0.).normalize(),
    );
}

#[test]
fn selected_scene_instances_share_geometry_and_have_common_bind_bounds() {
    let mut file = Fixture::triangle();
    file.root["scenes"] = json!([{"nodes":[0]},{"nodes":[1]}]);
    file.root["scene"] = json!(1);
    file.root["nodes"] = json!([
        {"mesh":0,"translation":[100,0,0]},
        {"children":[3,2],"matrix":[1,0,0,0, 0,1,0,0, 0,0,1,0, 10,4,0,1]},
        {"mesh":0,"translation":[2,0,0]},
        {"mesh":0,"translation":[-2,0,0]}
    ]);
    let scene = file.load().unwrap();
    assert_eq!(scene.triangles, 2);
    assert_eq!(scene.primitives.len(), 1);
    let draws = scene.pose(9.).unwrap();
    assert_eq!(draws.len(), 2);
    assert_eq!(draws[0].primitive, draws[1].primitive);
    let centers = draws
        .iter()
        .map(|d| d.transform.transform_point3(Vec3::ZERO))
        .collect::<Vec<_>>();
    close(centers[0], Vec3::X * (-2. / 10_f32.sqrt()));
    close(centers[1], -centers[0]);
}

#[test]
fn lengths_indices_and_offsets_are_checked_before_access() {
    let bytes = Fixture::triangle().glb();
    for n in 0..bytes.len() {
        assert!(decode(&bytes[..n], &|| false).is_err());
    }
    for (offset, value) in [(8, 0), (8, 11), (12, u32::MAX), (bytes.len() - 44, 4)] {
        let mut corrupt = bytes.clone();
        corrupt[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(decode(&corrupt, &|| false).is_err());
    }
    for (path, value) in [
        ("/bufferViews/0/byteOffset", u64::MAX),
        ("/bufferViews/0/byteLength", u64::MAX),
        ("/accessors/0/count", 0),
        ("/accessors/0/count", u64::MAX),
        ("/accessors/0/bufferView", 77),
        ("/meshes/0/primitives/0/attributes/POSITION", 99),
        ("/nodes/0/mesh", 1 << 32),
        ("/scenes/0/nodes/0", 99),
    ] {
        let mut file = Fixture::triangle();
        *file.root.pointer_mut(path).unwrap() = json!(value);
        assert!(file.load().is_err(), "{path}");
    }
    let mut file = Fixture::triangle();
    file.root["accessors"][0]["byteOffset"] = json!(u64::MAX);
    assert!(file.load().is_err());
    file.root["accessors"][0]["byteOffset"] = json!(0);
    file.root["bufferViews"][0]["byteStride"] = json!(8);
    assert!(file.load().is_err());
}

#[test]
fn rejects_invalid_geometry_and_hierarchy() {
    let mut file = Fixture::triangle();
    file.bytes[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(file.load().is_err());
    file.bytes.fill(0);
    assert!(file.load().is_err());
    for nodes in [
        json!([{"mesh":0,"children":[0]}]),
        json!([{"mesh":0,"children":[1,1]},{}]),
        json!([{"mesh":0,"rotation":[0,0,0,0]}]),
        json!([{"mesh":0,"scale":[0,0,0]}]),
        json!([{"mesh":0,"children":[1]},{"children":[0]}]),
    ] {
        let mut file = Fixture::triangle();
        file.root["nodes"] = nodes;
        assert!(file.load().is_err());
    }
    let mut file = Fixture::triangle();
    file.root["meshes"][0]["primitives"][0]["attributes"]["TANGENT"] = json!(0);
    assert!(file.load().is_err());
}

#[test]
fn refuses_unsupported_content_without_echoing_private_file_data() {
    for (key, value, reason) in [
        ("extensionsRequired", json!(["PRIVATE"]), "required"),
        (
            "extensionsUsed",
            json!(["KHR_draco_mesh_compression"]),
            "compress",
        ),
        (
            "extensionsUsed",
            json!(["EXT_meshopt_compression"]),
            "compress",
        ),
        (
            "buffers",
            json!([{"byteLength":36,"uri":"PRIVATE.bin"}]),
            "embed",
        ),
        (
            "images",
            json!([{"uri":"https://PRIVATE/model.png"}]),
            "embed",
        ),
        ("skins", json!([{"joints":[0]}]), "skin"),
        ("materials", json!([{"alphaMode":"BLEND"}]), "blend"),
    ] {
        let mut file = Fixture::triangle();
        file.root[key] = value;
        file.refused(reason);
    }
    let mut file = Fixture::triangle();
    file.root["meshes"][0]["primitives"][0]["targets"] = json!([{"POSITION":0}]);
    file.refused("shape");
}

#[test]
fn optional_extension_names_are_sorted_and_deduplicated() {
    let mut file = Fixture::triangle();
    file.root["extensionsUsed"] = json!(["Z_ext", "A_ext", "Z_ext"]);
    assert_eq!(file.load().unwrap().ignored_extensions, ["A_ext", "Z_ext"]);
    file.root["extensionsUsed"] = json!(["bad\nname"]);
    assert!(file.load().is_err());
}

#[test]
fn cancellation_is_distinct_from_invalid_data() {
    assert!(matches!(decode(&[], &|| true), Err(MediaError::Cancelled)));
    let polls = std::cell::Cell::new(0);
    let result = decode(&Fixture::triangle().glb(), &|| {
        polls.set(polls.get() + 1);
        polls.get() > 2
    });
    assert!(matches!(result, Err(MediaError::Cancelled)));
}

fn indexed(mode: u32, indices: &[u8]) -> Fixture {
    let mut file = Fixture::triangle();
    file.bytes
        .extend([1_f32, 1., 0.].into_iter().flat_map(f32::to_le_bytes));
    file.root["bufferViews"][0]["byteLength"] = json!(48);
    file.root["accessors"][0]["count"] = json!(4);
    let view = file.view(indices);
    file.root["accessors"].as_array_mut().unwrap().push(
        json!({"type":"SCALAR","componentType":5121,"count":indices.len(),"bufferView":view}),
    );
    file.root["meshes"][0]["primitives"][0]["indices"] = json!(1);
    file.root["meshes"][0]["primitives"][0]["mode"] = json!(mode);
    file
}

#[test]
fn triangles_strips_and_fans_preserve_winding_and_split_flat_faces() {
    for (mode, indices) in [
        (4, &[0, 1, 2, 2, 1, 3][..]),
        (5, &[0, 1, 2, 3][..]),
        (6, &[0, 1, 3, 2][..]),
    ] {
        let mut file = indexed(mode, indices);
        file.bytes[44..48].copy_from_slice(&1_f32.to_le_bytes());
        file.root["accessors"][0]["max"] = json!([1, 1, 1]);
        let scene = file.load().unwrap();
        assert_eq!(scene.triangles, 2);
        let mesh = &scene.primitives[0];
        assert_eq!(mesh.indices.len(), 6);
        let n1 = Vec3::from(mesh.vertices[mesh.indices[0] as usize].normal);
        let n2 = Vec3::from(mesh.vertices[mesh.indices[3] as usize].normal);
        assert!(n1.z > 0. && n2.z > 0. && n1 != n2);
    }
    assert!(indexed(4, &[0, 1, 9]).load().is_err());
    assert!(indexed(4, &[0, 1, 2, 3]).load().is_err());
    assert!(indexed(5, &[0, 1, 1, 1]).load().is_err());
    assert_eq!(indexed(5, &[0, 1, 2, 2, 2]).load().unwrap().triangles, 1);
}

#[test]
fn sparse_accessors_validate_and_apply_overrides() {
    let mut file = Fixture::triangle();
    let slots = file.view(&[0, 2]);
    let values = file.view(
        &[0_f32, -1., 0., 0., 1., 0.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    file.root["accessors"][0]["sparse"] = json!({"count":2,"indices":{"componentType":5121,"bufferView":slots},"values":{"bufferView":values}});
    let scene = file.load().unwrap();
    close(scene.primitives[0].vertices[0].position.into(), Vec3::NEG_Y);
    close(scene.primitives[0].vertices[2].position.into(), Vec3::Y);
    for i in [0, 3] {
        file.bytes[37] = i;
        assert!(file.load().is_err());
    }
    file.bytes[37] = 2;
    file.root["accessors"][0]["sparse"]["values"]["byteOffset"] = json!(u64::MAX);
    assert!(file.load().is_err());
}

fn textured() -> Fixture {
    let mut file = Fixture::triangle();
    let uv = file.floats("VEC2", &[0., 0., 1., 0., 0., 1.]);
    let normal = file.floats("VEC3", &[0., 0., 1., 0., 0., 1., 0., 0., 1.]);
    let tangent = file.floats("VEC4", &[1., 0., 0., -1., 1., 0., 0., -1., 1., 0., 0., -1.]);
    let color = file.view(&[255, 0, 128, 127, 255, 255, 255, 255, 0, 0, 0, 0]);
    file.root["accessors"].as_array_mut().unwrap().push(
        json!({"type":"VEC4","componentType":5121,"normalized":true,"count":3,"bufferView":color}),
    );
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_raw(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8])
        .unwrap()
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = file.view(&png.into_inner());
    file.root["images"] = json!([{"bufferView":data,"mimeType":"image/png"}]);
    file.root["samplers"] = json!([{"wrapS":33648,"wrapT":33071,"magFilter":9728}]);
    file.root["textures"] = json!([{"source":0,"sampler":0}]);
    file.root["materials"] = json!([{
        "alphaMode":"MASK", "doubleSided":true,
        "pbrMetallicRoughness":{"baseColorFactor":[0.25,0.5,1,1],"roughnessFactor":0.25,"metallicFactor":0.5,
            "baseColorTexture":{"index":0,"texCoord":1},"metallicRoughnessTexture":{"index":0}},
        "emissiveFactor":[1,0,0],"emissiveTexture":{"index":0},"normalTexture":{"index":0,"scale":2},
        "occlusionTexture":{"index":0,"strength":0.5}
    }]);
    file.root["meshes"][0]["primitives"][0] = json!({"material":0,"attributes":{
        "POSITION":0,"NORMAL":normal,"TANGENT":tangent,"COLOR_0":4,"TEXCOORD_0":uv,"TEXCOORD_1":uv
    }});
    file
}

#[test]
fn reads_linear_factors_normalized_colors_and_embedded_textures_without_flipping() {
    let scene = textured().load().unwrap();
    let mesh = &scene.primitives[0];
    let mat = &mesh.material;
    assert!(mat.double_sided);
    assert_eq!(mat.alpha_cutoff, Some(0.5));
    assert_eq!(
        mat.base_color.map(f32::to_bits),
        [0.25_f32, 0.5, 1., 1.].map(f32::to_bits)
    );
    close(
        Vec3::new(mat.metallic, mat.roughness, mat.normal_scale),
        Vec3::new(0.5, 0.25, 2.),
    );
    close(mat.emissive.into(), Vec3::X);
    assert_eq!(mat.occlusion_strength.to_bits(), 0.5_f32.to_bits());
    let map = mat.color_map.unwrap();
    assert!(matches!(map.wrap_s, super::Wrap::Mirror));
    assert!(matches!(map.wrap_t, super::Wrap::Clamp));
    assert!(map.nearest);
    assert_eq!(map.uv, 1);
    for tex in [
        mat.emissive_map,
        mat.metallic_roughness_map,
        mat.normal_map,
        mat.occlusion_map,
    ] {
        assert_eq!(tex.unwrap().image, map.image);
    }
    assert_eq!(scene.images[map.image].as_raw(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(
        mesh.vertices[2].uv1.map(f32::to_bits),
        [0_f32, 1.].map(f32::to_bits)
    );
    let v = &mesh.vertices[0];
    assert_eq!(v.tangent[3].to_bits(), (-1_f32).to_bits());
    assert!((v.color[2] - 128. / 255.).abs() < 1e-6 && (v.color[3] - 127. / 255.).abs() < 1e-6);
}

#[test]
fn invalid_image_metadata_texcoords_and_material_factors_are_rejected() {
    for (path, value) in [
        ("/images/0/mimeType", json!("image/jpeg")),
        ("/images/0/bufferView", json!(77)),
        (
            "/materials/0/pbrMetallicRoughness/baseColorTexture/texCoord",
            json!(2),
        ),
        (
            "/materials/0/pbrMetallicRoughness/metallicFactor",
            json!(1.1),
        ),
        ("/accessors/4/normalized", json!(false)),
        ("/accessors/4/count", json!(1)),
    ] {
        let mut file = textured();
        *file.root.pointer_mut(path).unwrap() = value;
        assert!(file.load().is_err(), "{path}");
    }
    let mut file = textured();
    file.root["images"][0]
        .as_object_mut()
        .unwrap()
        .remove("mimeType");
    assert!(file.load().is_err());
}

#[test]
fn interleaved_accessors_apply_both_offsets_and_stride() {
    let mut file = Fixture::triangle();
    file.root["bufferViews"][0] =
        json!({"buffer":0,"byteOffset":4,"byteLength":72,"byteStride":24});
    file.root["accessors"][0]["byteOffset"] = json!(12);
    file.root["accessors"].as_array_mut().unwrap().push(json!({
        "bufferView":0,"type":"VEC3","count":3,"componentType":5126
    }));
    file.root["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(1);
    let mut bytes = vec![255; 4];
    for position in file.bytes.as_chunks::<12>().0 {
        bytes.extend([1_f32, 0., 0.].into_iter().flat_map(f32::to_le_bytes));
        bytes.extend_from_slice(position);
    }
    file.bytes = bytes;
    let scene = file.load().unwrap();
    let vertices = &scene.primitives[0].vertices;
    close(vertices[2].normal.into(), Vec3::X);
    close(vertices[2].position.into(), Vec3::new(-1., 1., 0.));
    file.root["bufferViews"][0]["byteLength"] = json!(71);
    assert!(file.load().is_err());
}

fn repeat_mesh(file: &mut Fixture, n: usize) {
    file.root["nodes"] = json!(vec![json!({"mesh":0}); n]);
    file.root["scenes"][0]["nodes"] = json!((0..n).collect::<Vec<_>>());
}

#[test]
fn budgets_charge_instances_even_when_the_mesh_is_shared() {
    let mut file = Fixture::triangle();
    repeat_mesh(&mut file, 2048);
    assert_eq!(file.load().unwrap().pose(0.).unwrap().len(), 2048);
    repeat_mesh(&mut file, 2049);
    file.refused("2,048");
    let mut file = indexed(4, &[0, 1, 2].repeat(2500));
    repeat_mesh(&mut file, 201);
    file.refused("500,000");
}

#[test]
fn texture_count_dimensions_and_jpeg_decoding() {
    let mut file = textured();
    let image = file.root["images"][0].clone();
    file.root["images"] = json!(vec![image; 129]);
    file.refused("128");
    for width in [4096, 4097] {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(width, 1)
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let view = file.view(&jpeg.into_inner());
        file.root["images"] = json!([{"bufferView":view,"mimeType":"image/jpeg"}]);
        if width == 4096 {
            let scene = file.load().unwrap();
            assert_eq!(scene.images[0].dimensions(), (4096, 1));
            assert_eq!(scene.images[0].get_pixel(0, 0)[3], 255);
            assert!(scene.byte_cost >= 4096 * 4);
        } else {
            file.refused("4096");
        }
    }
}

/// Adds one channel to the first animation, on a clock of its own.
fn animate(file: &mut Fixture, node: usize, path: &str, mode: &str, times: &[f32], values: &[f32]) {
    let input = file.floats("SCALAR", times);
    file.root["accessors"][input]["min"] = json!([times[0]]);
    file.root["accessors"][input]["max"] = json!([times[times.len() - 1]]);
    let kind = if path == "rotation" { "VEC4" } else { "VEC3" };
    let output = file.floats(kind, values);
    if file.root.get("animations").is_none() {
        file.root["animations"] = json!([{"channels":[], "samplers":[]}]);
    }
    let animation = &mut file.root["animations"][0];
    let samplers = animation["samplers"].as_array_mut().unwrap();
    samplers.push(json!({"input":input,"output":output,"interpolation":mode}));
    let sampler = samplers.len() - 1;
    let channels = animation["channels"].as_array_mut().unwrap();
    channels.push(json!({"sampler":sampler,"target":{"node":node,"path":path}}));
}

fn moving() -> Fixture {
    let mut file = Fixture::triangle();
    file.root["nodes"] = json!([{"children":[1]},{"mesh":0,"translation":[1,0,0]}]);
    let time = file.floats("SCALAR", &[1., 3.]);
    file.root["accessors"][time]["min"] = json!([1]);
    file.root["accessors"][time]["max"] = json!([3]);
    let shift = file.floats("VEC3", &[0., 0., 0., 4., 0., 0.]);
    let turn = file.floats("VEC4", &[0., 0., 0., 1., 0., 0., 3_f32.sqrt() / 2., -0.5]);
    let scale = file.floats("VEC3", &[1., 1., 1., 2., 2., 2.]);
    file.root["animations"] = json!([{
        "name":"Orbit",
        "channels":[
            {"sampler":0,"target":{"node":0,"path":"translation"}},
            {"sampler":1,"target":{"node":0,"path":"rotation"}},
            {"sampler":2,"target":{"node":1,"path":"scale"}}
        ],
        "samplers":[
            {"input":time,"output":shift},
            {"input":time,"output":turn},
            {"input":time,"output":scale,"interpolation":"STEP"}
        ]
    }]);
    file
}

#[test]
fn poses_sample_parent_slerp_child_steps_and_hold_in_any_seek_order() {
    let mut file = moving();
    let mut other = file.root["animations"][0].clone();
    other["name"] = json!("Ignored");
    other["samplers"][0]["interpolation"] = json!("STEP");
    file.root["animations"].as_array_mut().unwrap().push(other);
    let scene = file.load().unwrap();
    assert_eq!(scene.animation.as_deref(), Some("Orbit"));
    let matrix = |time| scene.pose(time).unwrap()[0].transform;
    let position = |time| matrix(time).transform_point3(Vec3::X);
    let scale = std::f32::consts::FRAC_1_SQRT_2;
    close(position(-2.), Vec3::X * scale);
    close(position(1.5), Vec3::new(3_f32.sqrt(), -1., 0.) * scale);
    close(
        position(3.),
        Vec3::new(1.5, -1.5 * 3_f32.sqrt(), 0.) * scale,
    );
    close(
        position(3. - 1e-9),
        Vec3::new(2., -3_f32.sqrt(), 0.) * scale,
    );
    let times = [0., 1.5, 2., 2.75, 3., 8.];
    let forward = times.map(|t| matrix(t).to_cols_array().map(f32::to_bits));
    assert_eq!(forward[4], forward[5]);
    for i in [5, 4, 3, 2, 1, 0, 4, 3, 0, 5, 2, 1] {
        assert_eq!(
            forward[i],
            matrix(times[i]).to_cols_array().map(f32::to_bits)
        );
    }
    assert!(scene.pose(f64::NAN).is_err());
}

#[test]
fn cubic_splines_scale_tangents_by_interval_and_normalize_rotations() {
    let mut file = moving();
    file.root["nodes"] = json!([{"mesh":0}]);
    let shift = file.floats(
        "VEC3",
        &[
            0., 0., 0., 0., 0., 0., 4., 0., 0., 0., 0., 0., 4., 0., 0., 0., 0., 0.,
        ],
    );
    let turn = file.floats(
        "VEC4",
        &[
            0., 0., 0., 0., 0., 0., 0., 1., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 1., 0., 0., 0.,
            0., 0.,
        ],
    );
    file.root["animations"] = json!([{
        "channels":[
            {"sampler":0,"target":{"node":0,"path":"translation"}},
            {"sampler":1,"target":{"node":0,"path":"rotation"}}
        ],
        "samplers":[
            {"input":1,"output":shift,"interpolation":"CUBICSPLINE"},
            {"input":1,"output":turn,"interpolation":"CUBICSPLINE"}
        ]
    }]);
    let scene = file.load().unwrap();
    assert_eq!(scene.animation.as_deref(), Some("Animation 1"));
    let position = |time| {
        scene.pose(time).unwrap()[0]
            .transform
            .transform_point3(Vec3::X)
    };
    let scale = std::f32::consts::FRAC_1_SQRT_2;
    close(position(0.), Vec3::X * scale);
    close(position(2.), Vec3::new(3., 1., 0.) * scale);
    close(position(4.), Vec3::X * 3. * scale);
}

#[test]
fn invalid_animation_counts_targets_and_times_fail_at_import() {
    for (path, value) in [
        ("/animations/0/channels/1/target/node", json!(9)),
        ("/animations/0/channels/1/target/path", json!("unknown")),
        ("/animations/0/channels/1/target/path", json!("translation")),
        ("/animations/0/channels/1/sampler", json!(77)),
        ("/animations/0/samplers/1/input", json!(0)),
        ("/animations/0/samplers/1/output", json!(0)),
        (
            "/animations/0/samplers/2/interpolation",
            json!("CUBICSPLINE"),
        ),
        ("/accessors/1/count", json!(1)),
        ("/animations/0/name", json!("bad\nname")),
    ] {
        let mut file = moving();
        *file.root.pointer_mut(path).unwrap() = value;
        assert!(file.load().is_err(), "{path}");
    }
    for time in [1_f32, 0., f32::NAN, f32::INFINITY] {
        let mut file = moving();
        file.bytes[40..44].copy_from_slice(&time.to_le_bytes());
        assert!(file.load().is_err());
    }
    let mut file = moving();
    file.bytes[68..84].fill(0);
    assert!(file.load().is_err());
}

#[test]
fn motion_preserves_bind_center_and_decodes_normalized_integer_quaternions() {
    let mut file = moving();
    file.root["nodes"][0]["translation"] = json!([2, 0, 0]);
    let view = file.view(&[0, 0, 0, 127, 0, 0, 127, 0]);
    file.root["accessors"][3] = json!({
        "bufferView":view, "type":"VEC4", "count":2, "componentType":5120, "normalized":true
    });
    let scene = file.load().unwrap();
    let scale = std::f32::consts::FRAC_1_SQRT_2;
    let origin = |t| {
        scene.pose(t).unwrap()[0]
            .transform
            .transform_point3(Vec3::ZERO)
    };
    close(origin(0.), Vec3::X * (-2. * scale));
    close(origin(2.), Vec3::new(-1., 1., 0.) * scale);
    file.root.as_object_mut().unwrap().remove("animations");
    let still = file.load().unwrap();
    assert!(scene.byte_cost >= still.byte_cost + 6 * 20);
}

#[test]
fn rejects_oversized_sparse_animation_before_expanding_it() {
    let mut file = moving();
    let view = file.view(&[0]);
    file.root["accessors"][2] = json!({
        "type":"VEC3", "count":500_001, "componentType":5126,
        "sparse":{"count":1,"indices":{"componentType":5121,"bufferView":view},"values":{"bufferView":2}}
    });
    file.refused("500,000");
}

#[test]
fn fit_preserves_a_small_mesh_far_from_the_world_origin() {
    let mut file = Fixture::triangle();
    file.root["nodes"] = json!([
        {"translation":[1_000_000,1_000_000,0],"rotation":[0,0,std::f32::consts::FRAC_1_SQRT_2,std::f32::consts::FRAC_1_SQRT_2],"children":[1]},
        {"mesh":0,"scale":[-0.01,0.02,0.01]}
    ]);
    let scene = file.load().unwrap();
    let transform = scene.pose(0.).unwrap()[0].transform;
    let radius = 5_f32.sqrt();
    for (x, y) in [(-1., -1.), (-1., 1.), (1., -1.)] {
        close(
            transform.transform_point3(Vec3::new(x, y, 0.)),
            Vec3::new(-2. * y, -x, 0.) / radius,
        );
    }
}

#[test]
fn fit_excludes_collapsed_siblings_without_dropping_their_instances() {
    let mut file = Fixture::triangle();
    file.root["scenes"][0]["nodes"] = json!([0, 1, 2]);
    file.root["nodes"] = json!([
        {"mesh":0},
        {"mesh":0,"translation":[1000,0,0],"scale":[0,0,0]},
        {"mesh":0,"translation":[0,2000,0],"scale":[0,1,1]}
    ]);
    let scene = file.load().unwrap();
    assert_eq!(scene.triangles, 3);
    let draws = scene.pose(0.).unwrap();
    assert_eq!(draws.len(), 3);
    close(
        draws[0].transform.transform_point3(Vec3::new(-1., 1., 0.)),
        Vec3::new(-1., 1., 0.).normalize(),
    );
}

#[test]
fn optional_texture_extension_uses_its_embedded_png_fallback() {
    let mut file = textured();
    let bytes=b"RIFF2\x00\x00\x00WEBPVP8L%\x00\x00\x00/\x00@\x00\x10\x0f@ i\x8b\xb7\xfd\x04\x92\xb6x\xdbO i\x8b\xb7\xfd\x04\x92\xb6x\xdb\x1f\xb9\xff?& \xa2\xff!\x00";
    let alt = file.view(bytes);
    file.root["images"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"mimeType":"image/webp","bufferView":alt}));
    file.root["textures"][0]["source"] = json!(1);
    file.root["textures"][0]["extensions"] = json!({"EXT_texture_webp":{"source":0}});
    file.root["extensionsUsed"] = json!(["EXT_texture_webp"]);
    let scene = file.load().unwrap();
    assert_eq!(scene.ignored_extensions, ["EXT_texture_webp"]);
    assert_eq!(scene.images.len(), 1);
    let m = &scene.primitives[0].material;
    for tex in [
        m.color_map,
        m.normal_map,
        m.metallic_roughness_map,
        m.emissive_map,
        m.occlusion_map,
    ] {
        assert_eq!(tex.unwrap().image, 0);
    }
    assert_eq!(scene.images[0].as_raw(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    file.root["extensionsRequired"] = json!(["EXT_texture_webp"]);
    file.refused("required");
    file.root["extensionsRequired"] = json!([]);
    file.root["textures"][0]["source"] = json!(0);
    file.refused("png");
}

#[test]
fn rotated_edge_on_instance_does_not_shift_the_visible_mesh() {
    let mut file = Fixture::triangle();
    file.bytes = [0_f32, 0., 0., 1., 0.1, 0., 0., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    file.root["accessors"][0]["min"] = json!([0, 0, 0]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    file.root["nodes"] = json!([
        {"mesh":0},
        {"mesh":0,"translation":[1000,0,0],"rotation":[0,0,3_f32.sqrt()/2.,0.5],"scale":[0,1,1]}
    ]);
    let scene = file.load().unwrap();
    close(
        scene.pose(0.).unwrap()[0]
            .transform
            .transform_point3(Vec3::ZERO),
        Vec3::new(-1., -1., 0.).normalize(),
    );
}

#[test]
fn sub_key_motion_at_a_large_offset_is_continuous() {
    for cubic in [false, true] {
        let mut file = Fixture::triangle();
        let x = 1_000_000_f32;
        file.root["nodes"] = json!([{"mesh":0,"translation":[x,0,0],"scale":[0.01,0.01,0.01]}]);
        let input = file.floats("SCALAR", &[0., 1.]);
        file.root["accessors"][input]["min"] = json!([0]);
        file.root["accessors"][input]["max"] = json!([1]);
        let mut values = Vec::new();
        for key in [x, x + 0.0625] {
            if cubic {
                values.extend([0.; 3]);
            }
            values.extend([key, 0., 0.]);
            if cubic {
                values.extend([0.; 3]);
            }
        }
        let output = file.floats("VEC3", &values);
        let interpolation = if cubic { "CUBICSPLINE" } else { "LINEAR" };
        file.root["animations"] = json!([{
            "channels":[{"target":{"node":0,"path":"translation"},"sampler":0}],
            "samplers":[{"input":input,"output":output,"interpolation":interpolation}]
        }]);
        let scene = file.load().unwrap();
        let at = |seconds| {
            scene.pose(seconds).unwrap()[0]
                .transform
                .transform_point3(Vec3::ZERO)
        };
        let end = at(1.);
        assert!(end.x > 4.);
        close(at(0.5), end * 0.5);
        close(at(0.25), end * if cubic { 0.15625 } else { 0.25 });
    }
}

#[test]
fn unchanged_parent_rotation_keeps_the_distant_child_at_its_bind_center() {
    let mut file = Fixture::triangle();
    let rotation = [0., 0., 3_f32.sqrt() / 2., 0.5];
    file.root["nodes"] = json!([
        {"rotation":rotation,"children":[1]},
        {"mesh":0,"translation":[1_000_000,0,0],"scale":[0.01,0.01,0.01]}
    ]);
    let input = file.floats("SCALAR", &[0., 1.]);
    file.root["accessors"][input]["min"] = json!([0]);
    file.root["accessors"][input]["max"] = json!([1]);
    let output = file.floats("VEC4", &rotation.repeat(2));
    file.root["animations"] = json!([{
        "channels":[{"target":{"node":0,"path":"rotation"},"sampler":0}],
        "samplers":[{"input":input,"output":output,"interpolation":"STEP"}]
    }]);
    let scene = file.load().unwrap();
    let transform = scene.pose(0.5).unwrap()[0].transform;
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    for vertex in &scene.primitives[0].vertices {
        let point = transform.transform_point3(vertex.position.into());
        low = low.min(point);
        high = high.max(point);
    }
    close(low + high, Vec3::ZERO);
}

#[test]
fn winding_tracks_parent_reflections_and_stays_neutral_under_a_flat_parent() {
    let mut file = Fixture::triangle();
    file.root["nodes"] = json!([
        {"children":[1], "scale":[-1,1,1]},
        {"mesh":0, "children":[2], "rotation":[0,0.258_819_04,0,0.965_925_8]},
        {"mesh":0, "scale":[-1,1,1]}
    ]);
    for (scale, expected) in [(-1, [true, false]), (0, [false, false]), (1, [false, true])] {
        file.root["nodes"][0]["scale"] = json!([1, 1, scale]);
        let scene = file.load().unwrap();
        let draws = scene.pose(0.).unwrap();
        assert_eq!([draws[0].mirrored, draws[1].mirrored], expected);
    }
}
