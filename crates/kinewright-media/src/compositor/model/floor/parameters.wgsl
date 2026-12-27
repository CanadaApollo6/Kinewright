struct Receiver {
    projection: vec4f,
    plane: vec4f, // sin, cos, foot height, depth intercept
    eye: vec4f, // eye position, depth slope
    rotation: vec4f,
    light: vec4f, // key divided by incidence, opacity
    mask: vec4f, // origin, length of a texture side in world units, kernel normalization
    region: vec4f,
    pairs: array<vec4f, 12>,
}
