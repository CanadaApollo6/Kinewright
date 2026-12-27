//! One clip's picture with its transparency, for an export of it alone.
use kinewright_core::{BlendMode, ClipId, Document, MediaError, TimeCode, WorkingSpace};

use super::{DecodeStrategy, FrameRenderer, RenderScale, Video, attribute_layer, compositor_layer};
use crate::compositor::LayerImage;

impl FrameRenderer {
    /// Draw only `clip`, with what shapes it, on nothing. Red, green and blue
    /// include the light of any glow beyond the covered area. `None` when it shows nothing.
    ///
    /// Its blend mode and the picture a push would move are left out, because
    /// both need the picture below it.
    pub(crate) fn render_isolated(
        &mut self,
        document: &Document,
        clip: ClipId,
        at: TimeCode,
    ) -> Result<Option<LayerImage>, MediaError> {
        let mut layers = self.decoded_layers(
            document,
            at,
            document.resolution,
            RenderScale::FullResolution,
            Video::Decode(DecodeStrategy::Sequential),
        )?;
        // A clip that shapes this one is a layer of its own while this is off.
        layers.retain(|layer| layer.clip == clip);
        let Some(layer) = layers.first_mut() else {
            return Ok(None);
        };
        layer.mode.blend = BlendMode::Normal;
        layer.transition.backdrop = None;
        let management = &document.color_context.management;
        let reference = management.working_reference;
        let stack = [compositor_layer(layer)];
        let library = Some(self.lut_library.as_ref());
        let result = match reference.space {
            WorkingSpace::Sdr709 => {
                self.compositor
                    .render_transparent(document.resolution, &stack, library)
            }
            WorkingSpace::Hdr2020 => self
                .compositor
                .render_transparent_with_reference(document.resolution, &stack, library, reference)
                .and_then(|mut frame| {
                    crate::managed_output::map_transparent_layer(
                        &mut frame.image,
                        frame.has_glow,
                        management,
                    )?;
                    Ok(frame)
                }),
        };
        result.map(Some).map_err(attribute_layer(&layers, at))
    }
}
