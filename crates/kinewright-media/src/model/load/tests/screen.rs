use super::{Fixture, close, decode, moving, repeat_mesh};
use crate::model::{Scene, load::ScreenPart};
use glam::Vec3;
use kinewright_core::MediaError;
use serde_json::{Value, json};

const UNIT: [f32; 6] = [0., 0., 1., 0., 0., 1.];

fn uv(file: &mut Fixture, set: u32, data: &[f32]) {
    let accessor = file.floats("VEC2", data);
    file.root["meshes"][0]["primitives"][0]["attributes"][format!("TEXCOORD_{set}")] =
        json!(accessor);
}

/// One mesh whose UV set 0 covers the picture.
fn surface(nodes: Value) -> Fixture {
    let mut file = Fixture::triangle();
    uv(&mut file, 0, &UNIT);
    file.root["nodes"] = nodes;
    file
}

fn part(scene: &Scene, draw: usize) -> &ScreenPart {
    scene.screen_part(draw).unwrap()
}

fn key(scene: &Scene, draw: usize) -> &str {
    &part(scene, draw).key
}

fn stable(scene: &Scene, draw: usize) -> bool {
    check(scene);
    key(scene, draw).contains('#')
}

/// The syntax Core stores, and agreement between the four lookups.
fn check(scene: &Scene) {
    let keys = scene.screen_parts();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    let draws = scene.pose(0.).unwrap().len();
    let eligible = (0..draws).filter(|&i| scene.screen_part(i).is_some());
    assert_eq!(eligible.count(), keys.len());
    for key in &keys {
        let (label, digest) = key.split_once(['#', '@']).unwrap();
        assert!((1..=31).contains(&label.len()), "{key}");
        assert_eq!(label, label.trim());
        assert!(!label.contains(|c: char| c.is_control() || "\"\\#@".contains(c)));
        assert_eq!(digest.len(), 32, "{key}");
        assert!(
            digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        assert_eq!(part(scene, scene.screen_draw(key).unwrap()).key, *key);
    }
    assert!(scene.screen_part(draws).is_none());
    assert!(scene.screen_draw("Display").is_none());
}

fn bits(bounds: [f32; 4]) -> [u32; 4] {
    bounds.map(f32::to_bits)
}

#[test]
fn instances_of_one_mesh_are_separate_surfaces() {
    let mut file = surface(json!([
        {"name":"Left", "children":[1]}, {"name":"Display", "mesh":0},
        {"name":"Right", "children":[3], "translation":[5,0,0]}, {"name":"Display", "mesh":0}
    ]));
    file.root["scenes"][0]["nodes"] = json!([0, 2]);
    let scene = file.load().unwrap();
    let draws = scene.pose(0.).unwrap();
    assert_eq!(draws[0].primitive, draws[1].primitive);
    assert!(stable(&scene, 0) && stable(&scene, 1));
    assert_ne!(key(&scene, 0), key(&scene, 1));
    for draw in 0..2 {
        assert!(key(&scene, draw).starts_with("Display#"));
        assert_eq!(scene.screen_draw(key(&scene, draw)), Some(draw));
        assert_eq!(part(&scene, draw).uv, 0);
        assert_eq!(bits(part(&scene, draw).bounds), bits([0., 0., 1., 1.]));
    }
    // The same names in the other hierarchy belong to the other phone.
    file.root["scenes"][0]["nodes"] = json!([2, 0]);
    let swapped = file.load().unwrap();
    assert_eq!(key(&swapped, 0), key(&scene, 1));
    assert_eq!(key(&swapped, 1), key(&scene, 0));
}

/// A phone of three named materials. Each has its own UV width to follow it by.
fn phone(order: [usize; 3]) -> Fixture {
    let mut file = surface(json!([{"name":"Phone", "mesh":0}]));
    let names = ["Body", "Display", "Lens"];
    let materials = order.map(|i| json!({"name":names[i]}));
    let mut parts = Vec::new();
    for (slot, &i) in order.iter().enumerate() {
        let width = [1., 2., 3.][i];
        let accessor = file.floats("VEC2", &[0., 0., width, 0., 0., 1.]);
        parts.push(json!({"attributes":{"POSITION":0,"TEXCOORD_0":accessor}, "material":slot}));
    }
    file.root["materials"] = json!(materials);
    file.root["meshes"][0]["primitives"] = json!(parts);
    file
}

#[test]
fn reordered_names_and_new_geometry_keep_their_keys() {
    let first = phone([0, 1, 2]).load().unwrap();
    let mut file = phone([2, 0, 1]);
    file.root["nodes"] = json!([
        {"name":"Stand", "mesh":1}, {"mesh":0, "name":"Phone", "translation":[1,2,3]}
    ]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let stand = file.root["meshes"][0]["primitives"][0].clone();
    let meshes = file.root["meshes"].as_array_mut().unwrap();
    meshes.push(json!({"primitives":[stand]}));
    // Move a corner without changing the topology or the names.
    file.bytes[..4].copy_from_slice(&(-0.75_f32).to_le_bytes());
    let next = file.load().unwrap();
    assert_eq!(next.screen_parts().len(), 4);
    for draw in 0..3 {
        assert!(stable(&first, draw));
        let found = next.screen_draw(key(&first, draw)).unwrap();
        assert_ne!(found, draw);
        assert_eq!(
            bits(part(&next, found).bounds),
            bits(part(&first, draw).bounds)
        );
    }
    assert!(key(&first, 1).starts_with("Display#"));
}

#[test]
fn renamed_nodes_materials_and_parents_are_other_surfaces() {
    let mut file = phone([0, 1, 2]);
    file.root["nodes"] = json!([{"name":"Desk", "children":[1]}, {"name":"Phone", "mesh":0}]);
    let old = file.load().unwrap();
    for path in ["/nodes/0/name", "/nodes/1/name", "/materials/1/name"] {
        let mut file = Fixture {
            root: file.root.clone(),
            bytes: file.bytes.clone(),
        };
        *file.root.pointer_mut(path).unwrap() = json!("Other");
        let new = file.load().unwrap();
        assert!(stable(&new, 1));
        assert!(new.screen_draw(key(&old, 1)).is_none(), "{path}");
    }
}

#[test]
fn path_steps_cannot_run_together() {
    let load = |parent: &str, child: &str| {
        let nodes = json!([{"name":parent, "children":[1]}, {"name":child, "mesh":0}]);
        let scene = surface(nodes).load().unwrap();
        assert!(stable(&scene, 0));
        key(&scene, 0).split_once('#').unwrap().1.to_owned()
    };
    let digests = [
        load("A", "BC"),
        load("AB", "C"),
        load("A/B", "C"),
        load("A", "B/C"),
    ];
    for (i, digest) in digests.iter().enumerate() {
        assert!(!digests[..i].contains(digest));
    }
}

/// A key that names nothing dependable must stop at the next export.
fn pinned(file: &mut Fixture, draw: usize) {
    let scene = file.load().unwrap();
    assert!(!stable(&scene, draw), "{}", key(&scene, draw));
    assert_eq!(key(&file.load().unwrap(), draw), key(&scene, draw));
    file.root["asset"]["generator"] = json!("another export");
    let changed = file.load().unwrap();
    check(&changed);
    assert!(changed.screen_draw(key(&scene, draw)).is_none());
    file.root["asset"]
        .as_object_mut()
        .unwrap()
        .remove("generator");
}

#[test]
fn anonymous_overlong_and_duplicate_paths_are_pinned_to_the_file() {
    let long = "n".repeat(257);
    for nodes in [
        json!([{"mesh":0}]),
        json!([{"name":"", "mesh":0}]),
        json!([{"name":" 　", "mesh":0}]),
        json!([{"name":long, "mesh":0}]),
        json!([{"name":"two\nlines", "mesh":0}]),
        json!([{"children":[1]}, {"name":"Display", "mesh":0}]),
        json!([{"name":long, "children":[1]}, {"name":"Display", "mesh":0}]),
    ] {
        pinned(&mut surface(nodes), 0);
    }
    let mut file = surface(json!([
        {"name":"Phone", "children":[2]}, {"name":"Phone", "children":[3]},
        {"name":"Display", "mesh":0}, {"name":"Display", "mesh":0},
        {"name":"Watch", "mesh":0}
    ]));
    file.root["scenes"][0]["nodes"] = json!([0, 1, 4]);
    pinned(&mut file, 0);
    pinned(&mut file, 1);
    let scene = file.load().unwrap();
    assert_ne!(key(&scene, 0), key(&scene, 1));
    assert!(stable(&scene, 2));
    // Byte changes do not disturb the surfaces that do have names.
    file.root["asset"]["generator"] = json!("another export");
    assert_eq!(key(&file.load().unwrap(), 2), key(&scene, 2));
    let mut longest = surface(json!([{"name":"n".repeat(256), "mesh":0}]));
    assert!(stable(&longest.load().unwrap(), 0));
    longest.root["nodes"] = json!([{"mesh":0}]);
    assert!(key(&longest.load().unwrap(), 0).starts_with("Part 1@"));
}

#[test]
fn a_surface_without_uvs_still_makes_its_twin_ambiguous() {
    // A sibling node with the same path, first by itself and then with other materials.
    let mut file = surface(json!([{"name":"Display", "mesh":0}, {"name":"Display", "mesh":1}]));
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let bare = json!({"primitives":[{"attributes":{"POSITION":0}}]});
    file.root["meshes"].as_array_mut().unwrap().push(bare);
    assert!(file.load().unwrap().screen_part(1).is_none());
    pinned(&mut file, 0);
    file.root["materials"] = json!([{"name":"Glass"}, {"name":"Metal"}]);
    file.root["meshes"][0]["primitives"][0]["material"] = json!(0);
    file.root["meshes"][1]["primitives"][0]["material"] = json!(1);
    pinned(&mut file, 0);
    // A sibling primitive with the same material name, on a separate or shared material.
    for second in [0, 1] {
        let mut file = phone([0, 1, 2]);
        file.root["materials"] = json!([{"name":"Glass"}, {"name":"Glass"}]);
        let parts = &mut file.root["meshes"][0]["primitives"];
        parts.as_array_mut().unwrap().truncate(2);
        parts[1] = json!({"attributes":{"POSITION":0}, "material":second});
        assert!(file.load().unwrap().screen_part(1).is_none());
        pinned(&mut file, 0);
    }
    // One twin on the other UV set is still a twin.
    let mut file = phone([0, 1, 2]);
    let uv = file.root["meshes"][0]["primitives"][1]["attributes"]["TEXCOORD_0"].take();
    file.root["meshes"][0]["primitives"][1]["attributes"] = json!({"POSITION":0,"TEXCOORD_1":uv});
    file.root["materials"][1]["name"] = json!("Body");
    pinned(&mut file, 0);
    pinned(&mut file, 1);
    assert!(stable(&file.load().unwrap(), 2));
}

#[test]
fn an_unnamed_material_only_identifies_the_sole_primitive() {
    let mut file = surface(json!([{"name":"Display", "mesh":0}]));
    let alone = file.load().unwrap();
    assert!(stable(&alone, 0));
    file.root["materials"] = json!([{}, {"name":"Bezel"}, {"name":"m".repeat(300)}]);
    file.root["meshes"][0]["primitives"][0]["material"] = json!(0);
    assert_eq!(key(&file.load().unwrap(), 0), key(&alone, 0));
    // The unnamed remainder of a larger mesh may no longer be the screen.
    let mut bezel = file.root["meshes"][0]["primitives"][0].clone();
    bezel["material"] = json!(1);
    let parts = file.root["meshes"][0]["primitives"].as_array_mut().unwrap();
    parts.push(bezel);
    pinned(&mut file, 0);
    let scene = file.load().unwrap();
    assert!(stable(&scene, 1));
    assert!(scene.screen_draw(key(&alone, 0)).is_none());
    file.root["materials"][1]["name"] = json!("   ");
    pinned(&mut file, 1);
    file.root["materials"][1]["name"] = json!("Bezel");
    // Further parts leave a named one alone.
    let parts = file.root["meshes"][0]["primitives"].as_array_mut().unwrap();
    parts.remove(0);
    assert_eq!(key(&file.load().unwrap(), 0), key(&scene, 1));
    file.root["meshes"][0]["primitives"][0]["material"] = json!(2);
    pinned(&mut file, 0);
}

#[test]
fn labels_are_short_clean_text_and_never_the_identity() {
    let label = |name: &str| {
        let scene = surface(json!([{"name":name, "mesh":0}])).load().unwrap();
        assert!(stable(&scene, 0), "{name}");
        key(&scene, 0).split_once('#').unwrap().0.to_owned()
    };
    assert_eq!(label("  \"#Phone@\\ "), "Phone");
    assert_eq!(label("Main\"display"), "Main display");
    assert_eq!(label(&"é".repeat(40)), "é".repeat(15));
    assert_eq!(label(&format!("{} tail", "n".repeat(30))), "n".repeat(30));
    // No draw number here. It would change the key when the file is reordered.
    assert_eq!(label("#@#"), "Part");
    let mut file = surface(json!([
        {"name":format!("{} one", "n".repeat(31)), "mesh":0},
        {"name":format!("{} two", "n".repeat(31)), "mesh":0}
    ]));
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let scene = file.load().unwrap();
    assert!(stable(&scene, 0) && stable(&scene, 1));
    assert_ne!(key(&scene, 0), key(&scene, 1));
}

/// A material sampling the given UV sets.
fn sampled(base: Option<u32>, emissive: Option<u32>) -> Fixture {
    let mut file = super::textured();
    let attributes = json!({"POSITION":0});
    file.root["meshes"][0]["primitives"][0]["attributes"] = attributes;
    file.root["nodes"][0]["name"] = json!("Display");
    let mut material = json!({"name":"Glass", "pbrMetallicRoughness":{}});
    if let Some(set) = base {
        material["pbrMetallicRoughness"]["baseColorTexture"] = json!({"index":0,"texCoord":set});
    }
    if let Some(set) = emissive {
        material["emissiveTexture"] = json!({"index":0,"texCoord":set});
    }
    file.root["materials"] = json!([material]);
    file
}

#[test]
fn the_sampled_uv_set_is_chosen_before_the_first_one() {
    let wide = [0., 0., 2., 0., 0., 1.];
    let flat = [0.5; 6];
    for (base, emissive, first, second, chosen) in [
        (None, None, Some(UNIT), Some(wide), Some(0)),
        (None, None, None, Some(wide), Some(1)),
        (None, None, Some(flat), Some(wide), Some(1)),
        (Some(1), None, Some(UNIT), Some(wide), Some(1)),
        (Some(1), Some(0), Some(UNIT), Some(wide), Some(1)),
        (None, Some(1), Some(UNIT), Some(wide), Some(1)),
        (Some(0), Some(1), Some(UNIT), Some(wide), Some(0)),
        // A swatch in the base set leaves the emissive picture, then the others.
        (Some(0), Some(1), Some(flat), Some(wide), Some(1)),
        (Some(1), Some(1), Some(UNIT), Some(flat), Some(0)),
        (Some(1), None, Some(flat), Some(flat), None),
        (None, None, None, None, None),
    ] {
        let mut file = sampled(base, emissive);
        for (set, data) in [(0, first), (1, second)] {
            if let Some(data) = data {
                uv(&mut file, set, &data);
            }
        }
        let scene = file.load().unwrap();
        check(&scene);
        let part = scene.screen_part(0);
        assert_eq!(part.map(|part| part.uv), chosen);
        if let Some(part) = part {
            let width = if part.uv == 0 { 1. } else { 2. };
            assert_eq!(bits(part.bounds), bits([0., 0., width, 1.]));
        }
    }
    let on = |set| {
        let mut file = sampled(None, None);
        uv(&mut file, set, &UNIT);
        let scene = file.load().unwrap();
        assert!(stable(&scene, 0));
        key(&scene, 0).to_owned()
    };
    assert_ne!(on(0), on(1));
}

#[test]
fn bounds_follow_the_drawn_corners() {
    // A strip of two triangles with authored normals, so unused vertices stay in the mesh.
    let mut file = Fixture::triangle();
    let points = [
        [-1., -1., 0.],
        [1., -1., 0.],
        [-1., 1., 0.],
        [1., 1., 0.],
        [0., 0., 0.],
    ];
    let position = file.floats("VEC3", points.as_flattened());
    file.root["accessors"][position]["min"] = json!([-1, -1, 0]);
    file.root["accessors"][position]["max"] = json!([1, 1, 0]);
    let normal = file.floats("VEC3", &[0., 0., 1.].repeat(5));
    let coords = file.floats(
        "VEC2",
        &[0.25, 0.5, 0.75, 0.5, 0.25, -1., 0.75, 3., -50., 80.],
    );
    let view = file.view(&[0, 1, 2, 1, 1, 4, 2, 1, 3]);
    file.root["accessors"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"SCALAR","componentType":5121,"count":9,"bufferView":view}));
    file.root["meshes"][0]["primitives"][0] = json!({
        "attributes":{"POSITION":position,"NORMAL":normal,"TEXCOORD_0":coords}, "indices":coords + 1
    });
    let scene = file.load().unwrap();
    assert_eq!(scene.primitives[0].vertices.len(), 5);
    assert_eq!(scene.primitives[0].indices.len(), 6);
    assert_eq!(bits(part(&scene, 0).bounds), bits([0.25, -1., 0.75, 3.]));
}

#[test]
fn degenerate_and_unusable_uv_spans_are_not_surfaces() {
    let tiny = f32::from_bits(1);
    let top = f32::MAX;
    for (data, eligible) in [
        ([0., 0., 1., 0., 2., 0.], false),
        ([0.5; 6], false),
        // Rounding moves these three off their common line.
        ([0.1, 0.13, 0.4, 0.33, 0.7, 0.53], false),
        ([100.1, 7.13, 100.4, 7.33, 100.7, 7.53], false),
        ([0., 0., tiny, 0., 0., tiny], false),
        ([0., 0., tiny, 0., 0., 1.], false),
        ([-top, 0., top, 0., 0., 1.], false),
        ([0., 0., top, 0., 0., top], false),
        ([0., 0., 1e-20, 0., 0., 1e-20], true),
        ([0., 0., 1., 0., 1., 1e-7], true),
        ([-1e30, 0., 1e30, 0., 0., 1.], true),
        ([5., 5., 4., 5., 5., 4.], true),
    ] {
        let mut file = Fixture::triangle();
        uv(&mut file, 0, &data);
        let scene = file.load().unwrap();
        assert_eq!(scene.pose(0.).unwrap().len(), 1);
        assert_eq!(scene.screen_part(0).is_some(), eligible, "{data:?}");
        check(&scene);
        if let Some(part) = scene.screen_part(0) {
            let [left, top, right, bottom] = part.bounds;
            for corner in data.as_chunks::<2>().0 {
                let u = (corner[0] - left) / (right - left);
                let v = (corner[1] - top) / (bottom - top);
                assert!((0.0..=1.).contains(&u) && (0.0..=1.).contains(&v));
            }
        }
    }
}

#[test]
fn slots_count_collapsed_and_plain_draws_at_every_time() {
    let mut file = moving();
    uv(&mut file, 0, &UNIT);
    let bare = json!({"primitives":[{"attributes":{"POSITION":0}}]});
    file.root["meshes"].as_array_mut().unwrap().push(bare);
    file.root["nodes"] = json!([
        {"name":"Phone", "children":[1]}, {"name":"Display", "mesh":0},
        {"name":"Gone", "mesh":0, "scale":[0,0,0]}, {"name":"Plain", "mesh":1}
    ]);
    file.root["scenes"][0]["nodes"] = json!([2, 3, 0]);
    let scene = file.load().unwrap();
    assert!(stable(&scene, 0) && stable(&scene, 2));
    assert!(scene.screen_part(1).is_none());
    assert!(key(&scene, 2).starts_with("Display#"));
    assert_eq!(scene.screen_draw(key(&scene, 2)), Some(2));
    let display = |time| scene.pose(time).unwrap()[2].transform;
    for time in [0., 1. / 3., 1.7, 2.999, 8.] {
        let draws = scene.pose(time).unwrap();
        assert_eq!(draws.len(), 3);
        close(draws[0].transform.transform_vector3(Vec3::ONE), Vec3::ZERO);
        assert_eq!(draws[1].primitive, 1);
    }
    assert_ne!(display(0.), display(1.7));
    // Neither the clip nor its timing is part of the name.
    file.root.as_object_mut().unwrap().remove("animations");
    let still = file.load().unwrap();
    assert_eq!(still.screen_parts(), scene.screen_parts());
}

#[test]
fn the_floor_is_the_lowest_drawn_point_of_the_bind_pose() {
    let low = |file: &Fixture| file.load().unwrap().floor_y();
    let near = |got: f32, want: f32| assert!((got - want).abs() < 1e-6, "{got} != {want}");
    let unit = std::f32::consts::FRAC_1_SQRT_2;
    let mut file = Fixture::triangle();
    near(low(&file), -unit);
    file.root["nodes"] = json!([{"mesh":0, "translation":[4,900,-2], "scale":[1000,1000,1000]}]);
    near(low(&file), -unit);
    // Lying flat, the model touches a floor through its own centre.
    file.root["nodes"] = json!([{"mesh":0, "rotation":[unit,0,0,unit]}]);
    near(low(&file), 0.);
    file.root["nodes"] = json!([
        {"mesh":0}, {"mesh":0, "translation":[0,-500,0], "scale":[0,1,1]},
        {"translation":[0,-9,0], "scale":[0,0,0], "children":[3]}, {"mesh":0}
    ]);
    file.root["scenes"][0]["nodes"] = json!([0, 1, 2]);
    near(low(&file), -unit);
    // Two parts: x from -1 to 1, y from -4 to 1.
    file.root["nodes"] = json!([{"mesh":0}, {"mesh":0, "translation":[0,-3,0]}]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let radius = 2.5_f32.hypot(1.);
    near(low(&file), -2.5 / radius);
    // The first key is not the bind pose.
    let mut file = moving();
    file.root["nodes"][0]["translation"] = json!([0, 7, 0]);
    file.root["nodes"][0]["rotation"] = json!([0, 0, 1, 0]);
    let scene = file.load().unwrap();
    near(scene.floor_y(), -unit);
    let posed = scene.pose(0.).unwrap()[0].transform;
    assert!(posed.transform_point3(Vec3::new(-1., -1., 0.)).y < -4.);
}

#[test]
fn a_full_catalog_is_bounded_and_charged() {
    let mut file = surface(json!([]));
    repeat_mesh(&mut file, 2048);
    let pinned = file.load().unwrap();
    check(&pinned);
    assert_eq!(pinned.screen_parts().len(), 2048);
    assert!(key(&pinned, 2047).starts_with("Part 2048@"));
    for (i, node) in file.root["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        node["name"] = json!(format!("{i:04} {}", "n".repeat(200)));
    }
    let named = file.load().unwrap();
    check(&named);
    let keys = named.screen_parts();
    assert_eq!(keys.len(), 2048);
    assert!(keys.iter().all(|key| key.contains('#') && key.len() <= 64));
    assert!(serde_json::to_vec(&keys).unwrap().len() <= 137_217);
    let attributes = file.root["meshes"][0]["primitives"][0]["attributes"]
        .as_object_mut()
        .unwrap();
    attributes.remove("TEXCOORD_0");
    let plain = file.load().unwrap();
    assert!(plain.screen_parts().is_empty());
    let text = keys.iter().map(String::len).sum::<usize>() as u64;
    assert!(named.byte_cost >= plain.byte_cost + text);
    assert!(named.byte_cost - plain.byte_cost < 512 * 1024);
}

#[test]
fn an_enormous_shared_name_is_not_copied_for_each_draw() {
    let mut file = surface(json!([]));
    repeat_mesh(&mut file, 2048);
    for name in [" ".repeat(3_000_000), "m".repeat(3_000_000)] {
        file.root["materials"] = json!([{"name":name}]);
        file.root["meshes"][0]["primitives"][0]["material"] = json!(0);
        let scene = file.load().unwrap();
        check(&scene);
        assert_eq!(scene.screen_parts().len(), 2048);
        assert!(scene.byte_cost < 1024 * 1024);
    }
}

/// The outcome, and how often the load asked whether to stop.
pub(super) fn polled(bytes: &[u8], limit: usize) -> (Result<Scene, MediaError>, usize) {
    let polls = std::cell::Cell::new(0);
    let result = decode(bytes, &|| {
        polls.set(polls.get() + 1);
        polls.get() > limit
    });
    (result, polls.get())
}

#[test]
fn every_check_for_cancellation_stops_the_load() {
    let mut file = surface(json!([{"name":"Phone", "mesh":0}, {"mesh":0}]));
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let bytes = file.glb();
    let (scene, total) = polled(&bytes, usize::MAX);
    assert_eq!(scene.unwrap().screen_parts().len(), 2);
    for limit in 0..total {
        assert!(matches!(
            polled(&bytes, limit).0,
            Err(MediaError::Cancelled)
        ));
    }
}

#[test]
fn hashing_a_file_and_scanning_uvs_ask_whether_to_stop() {
    let count = |file: &Fixture| {
        let (scene, polls) = polled(&file.glb(), usize::MAX);
        assert_eq!(scene.unwrap().screen_parts().len(), 1);
        polls
    };
    // Only an unnamed surface needs the digest of the whole file.
    let mut file = surface(json!([{"name":"Display", "mesh":0}]));
    file.view(&vec![0; 3 * 1024 * 1024]);
    let named = count(&file);
    file.root["nodes"] = json!([{"mesh":0}]);
    assert!(count(&file) >= named + 3);
    // A second UV set is a second pass over 5,000 faces.
    let mut file = super::indexed(4, &[0, 1, 2].repeat(5000));
    let good = file.floats("VEC2", &[0., 0., 1., 0., 0., 1., 1., 1.]);
    let flat = file.floats("VEC2", &[0.; 8]);
    let mut polls = |first: usize, second: usize| {
        let attributes = json!({"POSITION":0,"TEXCOORD_0":first,"TEXCOORD_1":second});
        file.root["meshes"][0]["primitives"][0]["attributes"] = attributes;
        count(&file)
    };
    let one = polls(good, flat);
    assert_eq!(polls(flat, good), one + 2);
}
