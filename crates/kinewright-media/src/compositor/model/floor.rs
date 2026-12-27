use super::{Camera, Compositor, MediaError, ModelFrame};

pub(super) struct Pipelines;
pub(super) struct Pass;

pub(super) fn stage(
    _compositor: &Compositor,
    _model: &ModelFrame,
    _camera: &Camera,
    _earlier: &[super::Pass],
) -> Result<Option<Pass>, MediaError> {
    Ok(None)
}

impl Pass {
    pub(super) fn encode(&self, _encoder: &mut wgpu::CommandEncoder, _model: &super::Pass) {}
    pub(super) fn draw(&self, _pass: &mut wgpu::RenderPass<'_>) {}
}
