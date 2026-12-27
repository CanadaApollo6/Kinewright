/// A self-contained, front-facing white triangle for model import and rendering tests.
#[must_use]
pub fn model_fixture() -> Vec<u8> {
    let points = [-1.0_f32, -1., 0., 1., -1., 0., 0., 1., 0.];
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
    })
    .to_string()
    .into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let len = u32::try_from(json.len()).expect("small fixture");
    let mut bytes = b"glTF".to_vec();
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend((28 + len + 36).to_le_bytes());
    bytes.extend(len.to_le_bytes());
    bytes.extend(b"JSON");
    bytes.extend(json);
    bytes.extend(36_u32.to_le_bytes());
    bytes.extend(b"BIN\0");
    bytes.extend(points.into_iter().flat_map(f32::to_le_bytes));
    bytes
}
