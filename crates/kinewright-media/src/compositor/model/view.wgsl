// Model, screen, pick and floor vertices all start in room space.
// A unit quaternion takes the room axes into the eye's frame.
fn project_point(point: vec3f, eye: vec3f, rotation: vec4f, film: vec4f, depth: vec2f) -> vec4f {
    let ray = point - eye;
    let twice = 2.0 * cross(rotation.xyz, ray);
    let p = ray + rotation.w * twice + cross(rotation.xyz, twice);
    let distance = -p.z;
    let xy = p.xy * film.xy + distance * film.zw;
    return vec4f(xy, depth.x + distance * depth.y, distance);
}
