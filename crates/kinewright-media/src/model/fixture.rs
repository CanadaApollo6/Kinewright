/// A self-contained, front-facing white triangle for model import and rendering tests.
#[must_use]
pub fn model_fixture() -> Vec<u8> {
    triangle(false)
}

fn triangle(moving: bool) -> Vec<u8> {
    let mut points = vec![-1.0_f32, -1., 0., 1., -1., 0., 0., 1., 0.];
    let mut json = serde_json::json!({
        "asset":{"version":"2.0"},
        "scene":0,
        "scenes":[{"nodes":[0]}],
        "nodes":[{"mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
        "buffers":[{"byteLength":36}],
        "bufferViews":[{"buffer":0,"byteLength":36}],
        "accessors":[{"bufferView":0, "componentType":5126,"count":3,"type":"VEC3",
            "min":[-1,-1,0], "max":[1,1,0]}]
    });
    if moving {
        use serde_json::json;
        points.extend_from_slice(&[0., 2., -0.8, 0., 0., 0.8, 0., 0.]);
        json["bufferViews"].as_array_mut().unwrap().extend([
            json!({"buffer":0,"byteLength":8,"byteOffset":36}),
            json!({"buffer":0,"byteLength":24,"byteOffset":44}),
        ]);
        json["accessors"].as_array_mut().unwrap().extend([
            json!({"bufferView":1,"componentType":5126,"count":2,"type":"SCALAR","min":[0],"max":[2]}),
            json!({"bufferView":2,"componentType":5126,"count":2,"type":"VEC3"}),
        ]);
        json["animations"] = json!([{
            "name":"Slide",
            "samplers":[{"input":1,"output":2,"interpolation":"LINEAR"}],
            "channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}]
        }]);
    }
    glb(json, points)
}

/// A front-facing white display with UV0 running from top left to bottom right.
#[must_use]
pub fn model_screen_fixture() -> Vec<u8> {
    let (json, points) = display();
    glb(json, points)
}

fn display() -> (serde_json::Value, Vec<f32>) {
    let mut points = vec![
        -1., -1., 0., 1., -1., 0., 1., 1., 0., -1., -1., 0., 1., 1., 0., -1., 1., 0.,
    ];
    points.extend_from_slice(&[0., 1., 1., 1., 1., 0., 0., 1., 1., 0., 0., 0.]);
    let json = serde_json::json!({
        "asset":{"version":"2.0"}, "scene":0, "scenes":[{"nodes":[0]}],
        "nodes":[{"name":"Display","mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0,"TEXCOORD_0":1}}]}],
        "buffers":[{"byteLength":120}],
        "bufferViews":[{"buffer":0,"byteLength":72},{"buffer":0,"byteOffset":72,"byteLength":48}],
        "accessors":[
            {"bufferView":0,"componentType":5126,"count":6,"type":"VEC3","min":[-1,-1,0],"max":[1,1,0]},
            {"bufferView":1,"componentType":5126,"count":6,"type":"VEC2"}
        ]
    });
    (json, points)
}

/// A display and an animated perspective camera. At 240 × 144 and 24 fps,
/// the display is 90 pixels wide and travels left by 16 pixels per frame.
#[must_use]
pub fn model_camera_fixture() -> Vec<u8> {
    camera_panel(false, 1., 8.)
}

pub(crate) fn camera_panel(inverse_motion: bool, near: f32, far: f32) -> Vec<u8> {
    let (json, points) = camera_data(inverse_motion, near, far);
    glb(json, points)
}

#[cfg(test)]
pub(crate) fn camera_aspect(aspect: Option<f64>) -> Vec<u8> {
    let (mut json, points) = camera_data(false, 1., 8.);
    let lens = &mut json["cameras"][0]["perspective"];
    if let Some(aspect) = aspect {
        lens["aspectRatio"] = aspect.into();
    } else {
        lens.as_object_mut().unwrap().remove("aspectRatio");
    }
    glb(json, points)
}

fn camera_data(inverse_motion: bool, near: f32, far: f32) -> (serde_json::Value, Vec<f32>) {
    use serde_json::json;
    let (mut json, mut points) = display();
    json["scenes"][0]["nodes"] = json!([0, 1]);
    json["nodes"].as_array_mut().unwrap().push(json!({
        "name":"Dolly","camera":0,"translation":[0,0,4]
    }));
    json["cameras"] = json!([{
        "name":"Dolly", "type":"perspective",
        "perspective":{"aspectRatio":4./3., "yfov":2.*0.5_f64.atan(),"znear":near,"zfar":far}
    }]);
    let (target, x, z) = if inverse_motion {
        (0, 64. / 15., 0.)
    } else {
        (1, -64. / 15., 4.)
    };
    points.extend([0., 1., x, 0., z, -x, 0., z]);
    json["bufferViews"].as_array_mut().unwrap().extend([
        json!({"buffer":0,"byteLength":8,"byteOffset":120}),
        json!({"buffer":0,"byteLength":24,"byteOffset":128}),
    ]);
    json["accessors"].as_array_mut().unwrap().extend([
        json!({"bufferView":2,"componentType":5126,"count":2,"type":"SCALAR","min":[0],"max":[1]}),
        json!({"bufferView":3,"componentType":5126,"count":2,"type":"VEC3"}),
    ]);
    json["animations"] = json!([{
        "name":"Move",
        "samplers":[{"input":2,"output":3,"interpolation":"LINEAR"}],
        "channels":[{"sampler":0,"target":{"node":target,"path":"translation"}}]
    }]);
    (json, points)
}

/// A moving camera over the display, with a quarter of its surface cut out.
#[cfg(test)]
pub(crate) fn camera_cutout() -> Vec<u8> {
    use serde_json::json;
    let (mut json, mut points) = camera_data(false, 1., 8.);
    json["meshes"][0]["primitives"][0] =
        json!({"material":0,"attributes":{"POSITION":0,"TEXCOORD_0":1,"COLOR_0":4}});
    json["materials"] = json!([{"alphaMode":"MASK","alphaCutoff":0.25}]);
    json["bufferViews"]
        .as_array_mut()
        .unwrap()
        .push(json!({"buffer":0,"byteOffset":152,"byteLength":96}));
    json["accessors"]
        .as_array_mut()
        .unwrap()
        .push(json!({"bufferView":4,"componentType":5126,"count":6,"type":"VEC4"}));
    for i in 0..6 {
        let alpha = f32::midpoint(points[3 * i], 1.);
        points.extend([1., 1., 1., alpha]);
    }
    glb(json, points)
}

/// At local frame 12 a STEP jumps to the centred camera, or the screen
/// shrinks to zero and stays there. Both use the same static bind bounds.
#[cfg(test)]
pub(crate) fn shutter_edge(collapse: bool) -> Vec<u8> {
    let (json, points) = shutter_data(collapse);
    glb(json, points)
}

/// The first draw shrinks away halfway through an exposure. The second is
/// a fixed display in front of it and must keep its screen in all samples.
#[cfg(test)]
pub(crate) fn shutter_stand() -> Vec<u8> {
    use serde_json::json;
    let (mut json, points) = shutter_data(true);
    json["nodes"][0] = json!({"name":"Stand","mesh":0,"translation":[0,0,-1]});
    json["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Display","mesh":0}));
    json["scenes"][0]["nodes"] = json!([0, 1, 2]);
    glb(json, points)
}

#[cfg(test)]
fn shutter_data(collapse: bool) -> (serde_json::Value, Vec<f32>) {
    use serde_json::json;
    let (mut json, mut points) = camera_data(false, 1., 8.);
    points[31] = 0.5;
    json["accessors"][2]["max"] = json!([0.5]);
    if collapse {
        // 4x at 11.5, then the last scale (0) holds for the second half.
        points[32..].copy_from_slice(&[96., 96., 1., 0., 0., 1.]);
        json["animations"][0]["channels"][0]["target"] = json!({"node":0,"path":"scale"});
    } else {
        points[35] = 0.;
        json["animations"][0]["samplers"][0]["interpolation"] = json!("STEP");
    }
    (json, points)
}

/// Two instances of one panel. Its left quarter is cut out and its UV1
/// occupies only the lower right of a larger atlas.
#[cfg(test)]
pub(crate) fn two_panels() -> Vec<u8> {
    use serde_json::json;
    let (mut json, mut points) = display();
    json["scenes"][0]["nodes"] = json!([0, 1]);
    json["nodes"] = json!([
        {"name":"First","mesh":0,"translation":[-1.25,0,0]},
        {"name":"Second","mesh":0,"translation":[1.25,0,0]}
    ]);
    json["meshes"][0]["primitives"][0] =
        json!({"material":0,"attributes":{"POSITION":0,"TEXCOORD_1":1,"COLOR_0":2}});
    json["materials"] = json!([{"alphaMode":"MASK","alphaCutoff":0.25}]);
    for uv in &mut points[18..] {
        *uv = *uv * 0.25 + 0.5;
    }
    for i in 0..6 {
        let alpha = f32::midpoint(points[3 * i], 1.);
        points.extend([1., 1., 1., alpha]);
    }
    json["bufferViews"]
        .as_array_mut()
        .unwrap()
        .push(json!({"buffer":0,"byteOffset":120,"byteLength":96}));
    json["accessors"]
        .as_array_mut()
        .unwrap()
        .push(json!({"bufferView":2,"componentType":5126,"count":6,"type":"VEC4"}));
    glb(json, points)
}

fn glb(mut json: serde_json::Value, points: Vec<f32>) -> Vec<u8> {
    let size = u32::try_from(points.len() * 4).unwrap();
    json["buffers"][0]["byteLength"] = size.into();
    let mut json = json.to_string().into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let len = u32::try_from(json.len()).expect("small fixture");
    let mut bytes = b"glTF".to_vec();
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend((28 + len + size).to_le_bytes());
    bytes.extend(len.to_le_bytes());
    bytes.extend(b"JSON");
    bytes.extend(json);
    bytes.extend(size.to_le_bytes());
    bytes.extend(b"BIN\0");
    bytes.extend(points.into_iter().flat_map(f32::to_le_bytes));
    bytes
}

#[cfg(test)]
pub(crate) fn animated_triangle() -> Vec<u8> {
    triangle(true)
}
