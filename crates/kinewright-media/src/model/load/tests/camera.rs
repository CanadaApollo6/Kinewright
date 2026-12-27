//! Cameras stored in a GLB. The numeric poses come from a separate scalar calculation.

use super::{Fixture, animate, moving, repeat_mesh, screen::polled};
use crate::model::{
    Scene,
    load::{CameraPose, camera::Camera},
};
use glam::{DVec3, Vec3};
use kinewright_core::MediaError;
use serde_json::{Value, json};

const POSITION: f64 = 1e-6;
const NDC: f64 = 2e-6;

/// A product on its own clock, and a camera under a moving ancestor and a stepped one.
fn shot() -> Fixture {
    let mut file = Fixture::triangle();
    let pitch = -10_f32.to_radians();
    file.root["nodes"] = json!([
        {"name":"Product", "mesh":0, "translation":[2,1,-3], "scale":[3,3,3]},
        {"name":"Dolly", "scale":[2,2,2], "children":[2]},
        {"name":"Head", "children":[3]},
        {"name":"Shot", "camera":0, "translation":[0,0.5,4],
            "rotation":[pitch.sin(),0,0,pitch.cos()]}
    ]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    file.root["cameras"] = json!([lens()]);
    let yaw = |degrees: f32| {
        let half = degrees.to_radians() / 2.;
        [0., half.sin(), 0., half.cos()]
    };
    animate(
        &mut file,
        1,
        "translation",
        "LINEAR",
        &[0.5, 2.5],
        &[0., 0., 0., 4., 2., -1.],
    );
    animate(
        &mut file,
        1,
        "rotation",
        "LINEAR",
        &[0.5, 2.5],
        [yaw(0.), yaw(60.)].as_flattened(),
    );
    animate(
        &mut file,
        2,
        "rotation",
        "STEP",
        &[1., 2., 3.],
        [yaw(0.), yaw(90.), yaw(30.)].as_flattened(),
    );
    animate(
        &mut file,
        0,
        "translation",
        "LINEAR",
        &[0., 4.],
        &[2., 1., -3., 3., 1., -3.],
    );
    file
}

fn lens() -> Value {
    json!({"type":"perspective", "perspective":{"yfov":0.8,"aspectRatio":1.6,"znear":0.25,"zfar":40}})
}

fn near(got: f64, want: f64, limit: f64) {
    assert!((got - want).abs() <= limit, "{got} != {want}");
}

fn close(got: DVec3, want: [f64; 3]) {
    let want = DVec3::from(want);
    assert!(
        (got - want).abs().max_element() <= POSITION,
        "{got} != {want}"
    );
}

/// The picture position and depth of a point, from the stored fields only.
fn project(camera: &CameraPose, point: DVec3) -> [f64; 3] {
    let local = camera.camera_to_world.transpose() * (point - camera.eye);
    let focal = (camera.yfov / 2.).tan().recip();
    let depth = -local.z;
    let aspect = camera.aspect.unwrap_or(1.);
    [
        focal * local.x / (depth * aspect),
        focal * local.y / depth,
        depth,
    ]
}

fn only(scene: &Scene) -> String {
    let keys = checked(scene);
    assert_eq!(keys.len(), 1, "{keys:?}");
    keys[0].clone()
}

/// The syntax Core stores, and a usable pose behind every key.
fn checked(scene: &Scene) -> Vec<String> {
    let keys = scene.camera_keys();
    assert!(keys.len() <= 64);
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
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
        let pose = scene.camera_pose(key, 0., 0.).unwrap();
        let axes = pose.camera_to_world;
        assert!((axes.transpose() * axes).abs_diff_eq(glam::DMat3::IDENTITY, 1e-12));
        near(axes.determinant(), 1., 1e-12);
    }
    keys
}

struct View {
    time: [f64; 2],
    eye: [f64; 3],
    right: [f64; 3],
    up: [f64; 3],
    back: [f64; 3],
    corner: [f64; 3],
}

#[test]
fn moving_cameras_match_independent_projections() {
    let scene = shot().load().unwrap();
    let key = only(&scene);
    for view in [
        View {
            time: [0., 0.],
            eye: [-0.471_404_520_791, 0., 2.592_724_864_351],
            right: [1., 0., 0.],
            up: [0., 0.939_692_620_786, -0.342_020_143_326],
            back: [0., 0.342_020_143_326, 0.939_692_620_786],
            corner: [-0.158_772_862_940, 1.671_890_806_055, 2.194_519_660_110],
        },
        View {
            time: [1.5, 1.5],
            eye: [0.942_809_041_582, 0.235_702_260_396, 2.222_248_812_844],
            right: [0.866_025_403_784, 0., -0.5],
            up: [-0.171_010_071_663, 0.939_692_620_786, -0.296_198_132_726],
            back: [0.469_846_310_393, 0.342_020_143_326, 0.813_797_681_349],
            corner: [-0.149_755_578_165, 1.359_223_601_694, 2.380_909_012_271],
        },
        // The sample and the center fall on opposite sides of the step at 2 s.
        View {
            time: [1.9, 2.1],
            eye: [1.589_849_129_646, 0.329_983_164_554, -0.719_609_572_439],
            right: [-0.669_130_606_359, 0., -0.743_144_825_477],
            up: [-0.254_170_499_722, 0.939_692_620_786, 0.228_856_145_890],
            back: [0.698_327_708_676, 0.342_020_143_326, -0.628_777_093_137],
            corner: [0.741_216_149_689, 1.374_150_709_260, 1.849_334_325_652],
        },
        View {
            time: [2.1, 1.9],
            eye: [1.684_130_033_805, 0.377_123_616_633, 1.780_269_744_219],
            right: [0.669_130_606_359, 0., -0.743_144_825_477],
            up: [-0.254_170_499_722, 0.939_692_620_786, -0.228_856_145_890],
            back: [0.698_327_708_676, 0.342_020_143_326, 0.628_777_093_137],
            corner: [-0.110_870_891_952, 1.181_557_050_335, 2.589_985_226_248],
        },
        // The dolly has stopped and the head has not taken its last step.
        View {
            time: [2.6, 2.6],
            eye: [
                std::f64::consts::SQRT_2,
                0.471_404_520_791,
                -1.161_588_641_064,
            ],
            right: [-0.866_025_403_784, 0., -0.5],
            up: [-0.171_010_071_663, 0.939_692_620_786, 0.296_198_132_726],
            back: [0.469_846_310_393, 0.342_020_143_326, -0.813_797_681_349],
            corner: [0.928_269_413_120, 1.192_416_622_821, 1.789_394_264_172],
        },
        View {
            time: [2.9, 3.],
            eye: [2.357_022_603_955, 0.471_404_520_791, 0.471_404_520_791],
            right: [0., 0., -1.],
            up: [-0.342_020_143_326, 0.939_692_620_786, 0.],
            back: [0.939_692_620_786, 0.342_020_143_326, 0.],
            corner: [0.264_147_724_407, 1.085_750_667_884, 2.638_146_287_241],
        },
        View {
            time: [9., 9.],
            eye: [2.357_022_603_955, 0.471_404_520_791, 0.471_404_520_791],
            right: [0., 0., -1.],
            up: [-0.342_020_143_326, 0.939_692_620_786, 0.],
            back: [0.939_692_620_786, 0.342_020_143_326, 0.],
            corner: [0.270_390_457_166, 1.091_065_369_838, 2.577_237_176_672],
        },
    ] {
        let [seconds, center] = view.time;
        let pose = scene.camera_pose(&key, seconds, center).unwrap();
        close(pose.eye, view.eye);
        close(pose.camera_to_world.x_axis, view.right);
        close(pose.camera_to_world.y_axis, view.up);
        close(pose.camera_to_world.z_axis, view.back);
        // A corner of the drawn product lands where the authored scene puts it.
        let draw = &scene.exposure_pose(seconds, center).unwrap()[0];
        let corner = draw.transform.transform_point3(Vec3::new(-1., 1., 0.));
        let seen = project(&pose, corner.as_dvec3());
        for (got, want) in seen.into_iter().zip(view.corner) {
            near(got, want, NDC);
        }
    }
}

#[test]
fn clipping_follows_the_model_fit_and_ignores_the_camera_scale() {
    let mut file = shot();
    let read = |file: &Fixture| {
        let scene = file.load().unwrap();
        scene.camera_pose(&only(&scene), 0., 0.).unwrap()
    };
    let pose = read(&file);
    near(pose.near, 0.058_925_565_098_879, 1e-8);
    near(pose.far.unwrap(), 9.428_090_415_820_632, 1e-6);
    near(pose.yfov, 0.8, 1e-7);
    near(pose.aspect.unwrap(), 1.6, 1e-7);
    file.root["nodes"][1]["scale"] = json!([0.5, 0.5, 0.5]);
    let small = read(&file);
    assert_eq!(small.near.to_bits(), pose.near.to_bits());
    assert_eq!(small.far.map(f64::to_bits), pose.far.map(f64::to_bits));
    assert!(
        small
            .camera_to_world
            .abs_diff_eq(pose.camera_to_world, 1e-12)
    );
    // The translation after the scale is (0, 0.25, 2). The product's
    // bind bounds have centre (2, 1, -3) and radius 3√2.
    let unit = std::f64::consts::FRAC_1_SQRT_2 / 3.;
    close(small.eye, [-2. * unit, -0.75 * unit, 5. * unit]);
    file.root["cameras"][0]["perspective"] = json!({"yfov":0.8,"znear":0.25});
    let open = read(&file);
    assert!(open.far.is_none() && open.aspect.is_none());
}

#[test]
fn static_matrices_and_uniform_scales_give_a_clean_rotation() {
    let mut file = Fixture::triangle();
    file.root["cameras"] = json!([lens()]);
    // Columns: X to -Z, Y to Y, Z to X, all times 5.
    file.root["nodes"] = json!([
        {"mesh":0},
        {"name":"Rig", "matrix":[0,0,-5,0, 0,5,0,0, 5,0,0,0, 7,8,9,1], "children":[2]},
        {"name":"Shot", "camera":0, "translation":[1,2,3], "scale":[0.01,0.01,0.01]}
    ]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let scene = file.load().unwrap();
    let pose = scene.camera_pose(&only(&scene), 3., 1.).unwrap();
    let unit = std::f64::consts::FRAC_1_SQRT_2;
    close(pose.eye, [22. * unit, 18. * unit, 4. * unit]);
    close(pose.camera_to_world.x_axis, [0., 0., -1.]);
    close(pose.camera_to_world.y_axis, [0., 1., 0.]);
    close(pose.camera_to_world.z_axis, [1., 0., 0.]);
}

/// Every camera here sits on a root node of its own.
fn roots(nodes: &Value) -> Fixture {
    let mut file = Fixture::triangle();
    let mut all = vec![json!({"name":"Product", "mesh":0})];
    all.extend(nodes.as_array().unwrap().iter().cloned());
    file.root["scenes"][0]["nodes"] = json!((0..all.len()).collect::<Vec<_>>());
    file.root["nodes"] = json!(all);
    file.root["cameras"] = json!([lens()]);
    file
}

#[test]
fn a_named_camera_keeps_its_key_when_the_file_is_reordered() {
    let mut file = Fixture::triangle();
    let camera = |yfov: f32| json!({"type":"perspective","perspective":{"yfov":yfov,"znear":0.1}});
    file.root["cameras"] = json!([camera(0.5), camera(1.)]);
    file.root["nodes"] = json!([
        {"mesh":0},
        {"name":"Desk", "children":[2, 3]},
        {"name":"Shot", "camera":0, "translation":[0,0,1]},
        {"name":"Wide", "camera":1, "translation":[0,0,2]}
    ]);
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let first = file.load().unwrap();
    let keys = checked(&first);
    // The digest comes from a separate SHA-256 calculation over the two names.
    assert_eq!(keys[0], "Shot#f8ea4e1ec902c41561b8ed64383da9f2");
    assert!(keys[1].starts_with("Wide#"));

    file.root["asset"]["generator"] = json!("another export");
    file.root["cameras"] = json!([camera(0.3), camera(1.), camera(0.5)]);
    file.root["nodes"] = json!([
        {"name":"Wide", "camera":1, "translation":[0,0,2]},
        {"name":"Extra", "camera":0},
        {"name":"Shot", "camera":2, "translation":[0,0,1]},
        {"mesh":0},
        {"name":"Desk", "children":[5, 0, 2]},
        {"name":"Shot"}
    ]);
    file.root["scenes"][0]["nodes"] = json!([1, 4, 3]);
    let second = file.load().unwrap();
    assert_eq!(checked(&second).len(), 3);
    for (key, yfov, z) in [(&keys[0], 0.5, 1.), (&keys[1], 1., 2.)] {
        for scene in [&first, &second] {
            let pose = scene.camera_pose(key, 0., 0.).unwrap();
            near(pose.yfov, yfov, 1e-7);
            close(pose.eye, [0., 0., z * std::f64::consts::FRAC_1_SQRT_2]);
        }
    }
}

#[test]
fn renamed_nodes_and_parents_are_other_cameras() {
    let mut file = roots(&json!([{"name":"Desk", "children":[2]}, {"name":"Shot", "camera":0}]));
    file.root["scenes"][0]["nodes"] = json!([0, 1]);
    let old = only(&file.load().unwrap());
    for node in [1, 2] {
        let name = file.root["nodes"][node]["name"].take();
        file.root["nodes"][node]["name"] = json!("Other");
        let scene = file.load().unwrap();
        assert!(only(&scene).contains('#'));
        assert!(scene.camera_pose(&old, 0., 0.).is_err());
        file.root["nodes"][node]["name"] = name;
    }
    // Nothing about the lens is part of the name.
    file.root["cameras"][0]["name"] = json!("Lens");
    file.root["cameras"][0]["perspective"]["yfov"] = json!(0.2);
    assert_eq!(only(&file.load().unwrap()), old);
}

#[test]
fn nodes_sharing_one_camera_are_separate_views() {
    let scene = roots(&json!([
        {"name":"Left", "camera":0, "translation":[-4,0,0]},
        {"name":"Right", "camera":0, "translation":[4,0,0]}
    ]))
    .load()
    .unwrap();
    let keys = checked(&scene);
    assert!(keys[0].starts_with("Left#") && keys[1].starts_with("Right#"));
    for (key, side) in keys.iter().zip([-1., 1.]) {
        let pose = scene.camera_pose(key, 0., 0.).unwrap();
        close(pose.eye, [side * 8_f64.sqrt(), 0., 0.]);
    }
}

/// A key that names nothing dependable must stop at the next export.
fn pinned(file: &mut Fixture, count: usize) {
    let scene = file.load().unwrap();
    let keys = checked(&scene);
    let fixed = |keys: &[String]| keys.iter().filter(|key| key.contains('@')).count();
    assert_eq!(fixed(&keys), count, "{keys:?}");
    assert_eq!(file.load().unwrap().camera_keys(), keys);
    file.root["asset"]["generator"] = json!("another export");
    let next = file.load().unwrap();
    assert_eq!(fixed(&checked(&next)), count);
    for key in &keys {
        assert_eq!(next.camera_pose(key, 0., 0.).is_err(), key.contains('@'));
    }
    file.root["asset"]
        .as_object_mut()
        .unwrap()
        .remove("generator");
}

#[test]
fn anonymous_and_ambiguous_cameras_are_pinned_to_the_file() {
    let long = "n".repeat(257);
    for name in [
        json!(null),
        json!(""),
        json!(" 　"),
        json!(long),
        json!("two\nlines"),
    ] {
        pinned(&mut roots(&json!([{"name":name, "camera":0}])), 1);
        let mut file = roots(&json!([{"name":name,"children":[2]}, {"name":"Shot","camera":0}]));
        file.root["scenes"][0]["nodes"] = json!([0, 1]);
        pinned(&mut file, 1);
    }
    let twins = json!([
        {"name":"Shot","camera":0}, {"name":"Shot","camera":0,"translation":[1,0,0]},
        {"name":"Wide","camera":0}
    ]);
    pinned(&mut roots(&twins), 2);
    // A twin this feature cannot use is still a twin.
    for twin in [
        json!({"name":"Shot","camera":1}),
        json!({"name":"Shot","camera":0,"scale":[-1,1,1]}),
        json!({"name":"Shot","camera":0,"scale":[0,0,0]}),
    ] {
        let mut file = roots(&json!([{"name":"Shot","camera":0}, twin]));
        let flat =
            json!({"type":"orthographic","orthographic":{"xmag":1,"ymag":1,"znear":0,"zfar":9}});
        file.root["cameras"].as_array_mut().unwrap().push(flat);
        assert_eq!(file.load().unwrap().camera_keys().len(), 1);
        pinned(&mut file, 1);
    }
}

#[test]
fn unrelated_twins_leave_a_named_camera_alone() {
    let key = only(&roots(&json!([{"name":"Shot","camera":0}])).load().unwrap());
    // A plain node or a mesh of the same name is not a camera.
    for twin in [json!({"name":"Shot"}), json!({"name":"Shot","mesh":0})] {
        let scene = roots(&json!([{"name":"Shot","camera":0}, twin]))
            .load()
            .unwrap();
        assert_eq!(only(&scene), key);
    }
    // Neither is a camera in another scene.
    let mut file = roots(&json!([{"name":"Shot","camera":0}, {"name":"Shot","camera":0}]));
    file.root["scenes"] = json!([{"nodes":[2]}, {"nodes":[0, 1]}]);
    file.root["scene"] = json!(1);
    assert_eq!(only(&file.load().unwrap()), key);
    // The same name below two different parents is two named cameras.
    let mut file = roots(&json!([
        {"name":"A","children":[3]}, {"name":"B","children":[4]},
        {"name":"Shot","camera":0}, {"name":"Shot","camera":0}
    ]));
    file.root["scenes"][0]["nodes"] = json!([0, 1, 2]);
    let keys = checked(&file.load().unwrap());
    assert!(keys.len() == 2 && keys.iter().all(|key| key.starts_with("Shot#")));
}

#[test]
fn labels_are_short_clean_text() {
    let label = |node: Value, mark: char| {
        let mut file = roots(&json!([node]));
        file.root["cameras"][0]["name"] = json!("Lens@50\"mm");
        let key = only(&file.load().unwrap());
        key.split_once(mark).unwrap().0.to_owned()
    };
    assert_eq!(
        label(json!({"name":"  \"#Shot@\\ ","camera":0}), '#'),
        "Shot"
    );
    assert_eq!(
        label(json!({"name":"é".repeat(40),"camera":0}), '#'),
        "é".repeat(15)
    );
    // A lens name is not part of the node path, so it stays out of a lasting key.
    assert_eq!(label(json!({"name":"#@#","camera":0}), '#'), "Camera");
    assert_eq!(label(json!({"camera":0}), '@'), "Lens 50 mm");
    let bare = roots(&json!([{"camera":0}, {"camera":0}])).load().unwrap();
    let keys = checked(&bare);
    assert!(keys[0].starts_with("Camera 1@") && keys[1].starts_with("Camera 2@"));
}

#[test]
fn unusable_lenses_are_left_out_and_the_model_still_opens() {
    let plain = Fixture::triangle().load().unwrap();
    assert!(plain.camera_keys().is_empty());
    let pose = |scene: &Scene| scene.pose(0.).unwrap()[0].transform;
    for (lens, eligible) in [
        (json!({"yfov":1,"znear":0.1}), true),
        (json!({"yfov":3.141_592_5,"znear":0.1}), true),
        (json!({"yfov":0,"znear":0.1}), false),
        (json!({"yfov":-1,"znear":0.1}), false),
        (json!({"yfov":3.141_592_8,"znear":0.1}), false),
        (json!({"yfov":1e39,"znear":0.1}), false),
        (json!({"yfov":1e-42,"znear":0.1}), false),
        (json!({"yfov":1,"znear":0}), false),
        (json!({"yfov":1,"znear":-0.1}), false),
        (json!({"yfov":1,"znear":1e39}), false),
        (json!({"yfov":1,"znear":1e-42}), false),
        (json!({"yfov":1,"znear":0.1,"zfar":0.1}), false),
        (json!({"yfov":1,"znear":0.1,"zfar":0.05}), false),
        (json!({"yfov":1,"znear":0.1,"zfar":-5}), false),
        (json!({"yfov":1,"znear":0.1,"zfar":1e39}), false),
        (json!({"yfov":1,"znear":0.1,"zfar":0.2}), true),
        (json!({"yfov":1,"znear":0.1,"aspectRatio":0}), false),
        (json!({"yfov":1,"znear":0.1,"aspectRatio":-2}), false),
        (json!({"yfov":1,"znear":0.1,"aspectRatio":1e39}), false),
        (json!({"yfov":1,"znear":0.1,"aspectRatio":1e-39}), false),
        (json!({"yfov":1,"znear":0.1,"aspectRatio":0.5}), true),
        (json!({"yfov":1e-30,"znear":0.1,"aspectRatio":1e-12}), false),
        // Adjacent authored floats collapse to the same depth after normalization.
        (
            json!({"yfov":1,"znear":1.500_000_4,"zfar":1.500_000_5}),
            false,
        ),
    ] {
        let mut file = roots(&json!([{"name":"Shot","camera":0}]));
        file.root["cameras"][0]["perspective"] = lens.clone();
        let scene = file.load().unwrap();
        assert_eq!(checked(&scene).len(), usize::from(eligible), "{lens}");
        assert_eq!(pose(&scene), pose(&plain));
    }
    let flat = json!({"xmag":1,"ymag":1,"znear":0,"zfar":9});
    for camera in [
        json!({"type":"orthographic","orthographic":flat}),
        json!({"type":"perspective","orthographic":flat}),
        json!({"type":"orthographic","perspective":{"yfov":1,"znear":0.1}}),
    ] {
        let mut file = roots(&json!([{"name":"Shot","camera":0}]));
        file.root["cameras"] = json!([camera]);
        assert!(file.load().unwrap().camera_keys().is_empty());
    }
}

#[test]
fn turning_a_camera_upside_down_still_allows_a_moving_eye() {
    let mut file = roots(&json!([{"name":"Lens","camera":0,"scale":[-1,-1,1]}]));
    let key = only(&file.load().unwrap());
    animate(
        &mut file,
        1,
        "translation",
        "LINEAR",
        &[0., 2.],
        &[0., 0., 0., 2., 4., 6.],
    );
    let scene = file.load().unwrap();
    assert_eq!(only(&scene), key);
    let pose = scene.camera_pose(&key, 1., 1.).unwrap();
    let unit = std::f64::consts::FRAC_1_SQRT_2;
    close(pose.eye, [unit, 2. * unit, 3. * unit]);
    close(pose.camera_to_world.x_axis, [-1., 0., 0.]);
    close(pose.camera_to_world.y_axis, [0., -1., 0.]);
    close(pose.camera_to_world.z_axis, [0., 0., 1.]);
}

#[test]
fn bent_and_flattened_cameras_are_left_out() {
    let tilt = [0.5_f32, 0.5, 0.5, 0.5];
    let turn = json!([0.382_683_43, 0, 0, 0.923_879_5]);
    for (parent, child, eligible) in [
        (json!({"scale":[2,2,2]}), json!({"rotation":tilt}), true),
        (
            json!({"scale":[1,1.00001,1]}),
            json!({"rotation":turn}),
            true,
        ),
        (
            json!({"scale":[1,1.001,1]}),
            json!({"rotation":turn}),
            false,
        ),
        (json!({"scale":[1,1,2]}), json!({"rotation":turn}), false),
        (json!({}), json!({"scale":[1,1,2]}), false),
        (json!({"scale":[-1,1,1]}), json!({}), false),
        (json!({"scale":[-1,-1,-1]}), json!({}), false),
        // The pair cancels at this pose, but the chain is still reflected.
        (json!({"scale":[-1,1,1]}), json!({"scale":[-1,1,1]}), false),
        (json!({"scale":[0,0,0]}), json!({}), false),
        (json!({"scale":[1,0,1]}), json!({}), false),
        (
            json!({"matrix":[1,0,0,0, 0.5,1,0,0, 0,0,1,0, 0,0,0,1]}),
            json!({}),
            false,
        ),
        (
            json!({"matrix":[0,3,0,0, -3,0,0,0, 0,0,3,0, 0,0,0,1]}),
            json!({}),
            true,
        ),
    ] {
        let mut file = roots(&json!([{"name":"Rig"}, {"name":"Shot","camera":0}]));
        for (node, fields) in [(1, &parent), (2, &child)] {
            let node = file.root["nodes"][node].as_object_mut().unwrap();
            node.extend(fields.as_object().unwrap().clone());
        }
        file.root["nodes"][1]["children"] = json!([2]);
        file.root["scenes"][0]["nodes"] = json!([0, 1]);
        let scene = file.load().unwrap();
        assert_eq!(
            checked(&scene).len(),
            usize::from(eligible),
            "{parent} {child}"
        );
        assert_eq!(scene.pose(0.).unwrap().len(), 1);
    }
}

#[test]
fn small_faults_add_up_along_the_hierarchy() {
    let load = |levels: usize| {
        let mut nodes = vec![json!({"name":"Product","mesh":0})];
        for level in 1..=levels {
            nodes.push(json!({"name":"Rig","scale":[1,1.00003,1],"children":[level + 1]}));
        }
        nodes.push(json!({"name":"Shot","camera":0}));
        let mut file = Fixture::triangle();
        file.root["nodes"] = json!(nodes);
        file.root["scenes"][0]["nodes"] = json!([0, 1]);
        file.root["cameras"] = json!([lens()]);
        checked(&file.load().unwrap()).len()
    };
    assert_eq!([load(1), load(2), load(3)], [1, 1, 0]);
}

#[test]
fn animated_scale_needs_every_pose_to_be_safe() {
    let one = [1.; 3];
    let zero = [0.; 3];
    for (mode, keys, eligible) in [
        ("LINEAR", vec![one, one], true),
        ("LINEAR", vec![one, [3.; 3]], true),
        ("STEP", vec![one, [0.5; 3]], true),
        ("LINEAR", vec![one, [1., 2., 1.]], false),
        ("STEP", vec![one, [1., 2., 1.]], false),
        ("LINEAR", vec![one, zero], false),
        // Passes through zero between two keys that are fine or mirrored.
        ("LINEAR", vec![one, [-1.; 3]], false),
        (
            "CUBICSPLINE",
            vec![zero, one, zero, zero, [2.; 3], zero],
            true,
        ),
        (
            "CUBICSPLINE",
            vec![zero, one, one, one, [2.; 3], zero],
            true,
        ),
        // Good keys, but the curve dips to minus one or bends on the way.
        (
            "CUBICSPLINE",
            vec![zero, one, [-6.; 3], [6.; 3], one, zero],
            false,
        ),
        (
            "CUBICSPLINE",
            vec![zero, one, [1., 0., 0.], zero, one, zero],
            false,
        ),
    ] {
        let mut file = roots(&json!([{"name":"Rig","children":[2]}, {"name":"Shot","camera":0}]));
        file.root["scenes"][0]["nodes"] = json!([0, 1]);
        animate(&mut file, 1, "scale", mode, &[1., 3.], keys.as_flattened());
        let scene = file.load().unwrap();
        let found = checked(&scene);
        assert_eq!(found.len(), usize::from(eligible), "{mode} {keys:?}");
        for key in found {
            for step in 0..=40 {
                let time = f64::from(step) / 10.;
                let pose = scene.camera_pose(&key, time, time).unwrap();
                assert!(
                    pose.camera_to_world
                        .abs_diff_eq(glam::DMat3::IDENTITY, 1e-12)
                );
            }
        }
    }
}

#[test]
fn only_the_first_animation_moves_or_excludes_a_camera() {
    let mut file = shot();
    let still = only(&file.load().unwrap());
    animate(
        &mut file,
        3,
        "scale",
        "LINEAR",
        &[0., 1.],
        &[1., 1., 1., 1., 5., 1.],
    );
    assert!(file.load().unwrap().camera_keys().is_empty());
    let first = &mut file.root["animations"][0];
    let channel = first["channels"].as_array_mut().unwrap().pop().unwrap();
    let samplers = first["samplers"].clone();
    let second = json!({"name":"Other","channels":[channel],"samplers":samplers});
    file.root["animations"].as_array_mut().unwrap().push(second);
    let scene = file.load().unwrap();
    assert_eq!(only(&scene), still);
    let pose = scene.camera_pose(&still, 1.5, 1.5).unwrap();
    close(
        pose.eye,
        [0.942_809_041_582, 0.235_702_260_396, 2.222_248_812_844],
    );
}

#[test]
fn a_pose_out_of_range_is_an_error_and_never_a_number() {
    let mut file = roots(&json!([{"name":"Shot","camera":0}]));
    file.root["nodes"][0]["scale"] = json!([0.01, 0.01, 0.01]);
    animate(
        &mut file,
        1,
        "translation",
        "LINEAR",
        &[0., 1.],
        &[0., 0., 0., 3e38, 0., 0.],
    );
    let scene = file.load().unwrap();
    let key = only(&scene);
    assert!(scene.camera_pose(&key, 0.001, 0.).is_ok());
    assert!(scene.camera_pose(&key, 1., 0.).is_err());
    for (seconds, center) in [
        (f64::NAN, 0.),
        (0., f64::NAN),
        (f64::INFINITY, 0.),
        (0., f64::NEG_INFINITY),
    ] {
        assert!(scene.camera_pose(&key, seconds, center).is_err());
    }
    for key in ["", "Shot", "Shot#00000000000000000000000000000000"] {
        assert!(scene.camera_pose(key, 0., 0.).is_err());
    }
}

#[test]
fn the_catalog_keeps_the_same_first_64_in_any_order() {
    let node = |i: usize| json!({"name":format!("Shot {i:03}"), "camera":0, "translation":[i,0,0]});
    let load = |order: Vec<usize>| {
        // An ineligible camera sorts first and takes no place in the list.
        let mut nodes = vec![json!({"name":"A","camera":0,"scale":[1,2,1]})];
        nodes.extend(order.into_iter().map(node));
        roots(&json!(nodes)).load().unwrap()
    };
    let scene = load((0..100).collect());
    let keys = checked(&scene);
    assert_eq!(keys.len(), 64);
    for (i, key) in keys.iter().enumerate() {
        assert!(key.starts_with(&format!("Shot {i:03}#")));
    }
    let reversed = load((0..100).rev().collect());
    assert_eq!(checked(&reversed), keys);
    let dropped = only(&load(vec![64]));
    assert!(dropped.starts_with("Shot 064#"));
    for scene in [&scene, &reversed] {
        assert!(scene.camera_pose(&dropped, 0., 0.).is_err());
    }
}

#[test]
fn a_large_file_is_hashed_once_and_every_check_stops_the_load() {
    let polls = |file: &Fixture| {
        let (scene, polls) = polled(&file.glb(), usize::MAX);
        (scene.unwrap().camera_keys().len(), polls)
    };
    let named = |i: usize| json!({"name":format!("Shot {i}"), "camera":0});
    let mut file = roots(&json!((0..50).map(named).collect::<Vec<_>>()));
    file.view(&vec![0; 3 * 1024 * 1024]);
    let (count, stable) = polls(&file);
    assert_eq!(count, 50);
    for node in &mut file.root["nodes"].as_array_mut().unwrap()[1..] {
        node.as_object_mut().unwrap().remove("name");
    }
    let (count, fixed) = polls(&file);
    assert_eq!(count, 50);
    assert!(
        (stable + 3..=stable + 4).contains(&fixed),
        "{stable} {fixed}"
    );
    // Screens and cameras share the one digest.
    let uv = file.floats("VEC2", &[0., 0., 1., 0., 0., 1.]);
    file.root["nodes"][0]
        .as_object_mut()
        .unwrap()
        .remove("name");
    file.root["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(uv);
    let (_, both) = polls(&file);
    assert!(both <= fixed + 1, "{fixed} {both}");

    let bytes = roots(&json!([{"camera":0}, {"name":"Shot","camera":0}])).glb();
    let (scene, total) = polled(&bytes, usize::MAX);
    assert_eq!(scene.unwrap().camera_keys().len(), 2);
    for limit in 0..total {
        let stopped = polled(&bytes, limit).0;
        assert!(matches!(stopped, Err(MediaError::Cancelled)));
    }
}

#[test]
fn the_catalog_is_bounded_and_charged() {
    let mut file = Fixture::triangle();
    repeat_mesh(&mut file, 2048);
    let plain = file.load().unwrap();
    file.root["cameras"] = json!([lens()]);
    for node in file.root["nodes"].as_array_mut().unwrap() {
        node["camera"] = json!(0);
    }
    let full = file.load().unwrap();
    let keys = checked(&full);
    assert_eq!(keys.len(), 64);
    let text = keys.iter().map(String::len).sum::<usize>();
    let charge = (text + 64 * size_of::<Camera>()) as u64;
    assert!(full.byte_cost >= plain.byte_cost + charge);
    assert!(full.byte_cost - plain.byte_cost < 16 * 1024);
}

#[test]
fn cameras_leave_screens_and_poses_as_they_were() {
    let mut file = moving();
    let uv = file.floats("VEC2", &[0., 0., 1., 0., 0., 1.]);
    file.root["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(uv);
    file.root["nodes"][0]["name"] = json!("Desk");
    file.root["nodes"][1]["name"] = json!("Phone");
    let before = file.load().unwrap();
    // Also from the separate SHA-256 calculation.
    let screen = "Phone#d99690ca68168c3c99af9b773c9943f5";
    assert_eq!(before.screen_parts(), [screen]);
    file.root["cameras"] = json!([lens()]);
    file.root["nodes"][1]["camera"] = json!(0);
    let nodes = file.root["nodes"].as_array_mut().unwrap();
    nodes.push(json!({"name":"Shot","camera":0}));
    file.root["scenes"][0]["nodes"] = json!([2, 0]);
    let after = file.load().unwrap();
    assert_eq!(after.screen_parts(), [screen]);
    assert_eq!(after.screen_draw(screen), Some(0));
    // One node can hold both a mesh and a camera.
    let keys = checked(&after);
    assert!(keys[0].starts_with("Phone#") && keys[1].starts_with("Shot#"));
    assert_ne!(keys[0], screen);
    for time in [-2., 0., 1.5, 2., 2.75, 3., 8.] {
        let bits = |scene: &Scene| {
            let draws = scene.pose(time).unwrap();
            draws[0].transform.to_cols_array().map(f32::to_bits)
        };
        assert_eq!(bits(&after), bits(&before));
    }
}
