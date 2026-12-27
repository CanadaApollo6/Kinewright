/// A surface that can show a shot instead of its authored material.
#[derive(Debug)]
pub(crate) struct ScreenPart {
    pub(crate) key: String,
    pub(crate) uv: u32,
    pub(crate) bounds: [f32; 4],
}
