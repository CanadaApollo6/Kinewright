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
