use super::{
    DecodeStrategy, FrameRenderer, RenderScale, Video, compositor_layer, validate_managed_context,
};
use crate::{ModelPartPick, TimelineVisualLayer, compositor::params_for, visual_layers_at};
use kinewright_core::{BlendMode, ClipId, Document, MediaError, TimeCode};

impl FrameRenderer {
    pub(crate) fn pick_model_part(
        &mut self,
        document: &Document,
        at: TimeCode,
        clip: ClipId,
        pixel: (u32, u32),
    ) -> Result<Option<ModelPartPick>, MediaError> {
        let size = document.resolution;
        if pixel.0 >= size.0 || pixel.1 >= size.1 {
            return Ok(None);
        }
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        document
            .validate()
            .map_err(|error| MediaError::InvalidDocument(Box::new(error)))?;
        validate_managed_context(document)?;
        let Some(layer) = visual_layers_at(document, at)?
            .into_iter()
            .find(|layer| layer.clip() == clip)
        else {
            return Ok(None);
        };
        let TimelineVisualLayer::Model(model) = layer.unmatted() else {
            return Ok(None);
        };
        let params = params_for(&model.effects, model.transition);
        let Some(source) = crate::shape::source_pixel(&params, size, pixel) else {
            return Ok(None);
        };
        if params.fade_mix >= 1.0 || (params.opacity <= 0.0 && params.fade_mix <= 0.0) {
            return Ok(None);
        }
        let frame = self.model_frame(document, model)?;
        let Some(slot) = self.compositor.pick_model_draw(&frame, size, source)? else {
            return Ok(None);
        };
        let Some(part) = frame.scene.screen_part(slot) else {
            return Ok(None);
        };
        let needs_parts = document
            .model_asset(model.model_asset)
            .is_some_and(|asset| asset.parts.is_none());
        let shaped = matches!(layer, TimelineVisualLayer::Matted(_))
            || model.transition.coverage.is_some()
            || model.effects.iter().any(|effect| {
                !matches!(
                    effect.name.as_str(),
                    "model"
                        | "model_floor"
                        | "model_shutter"
                        | "transform"
                        | "reframe"
                        | "opacity"
                        | "crop"
                )
            });
        if shaped && !self.model_covers_pixel(document, layer, pixel)? {
            return Ok(None);
        }
        Ok(Some(ModelPartPick {
            part: part.key.clone(),
            parts: needs_parts.then(|| frame.scene.screen_parts()),
        }))
    }

    fn model_covers_pixel(
        &mut self,
        document: &Document,
        mut layer: TimelineVisualLayer,
        pixel: (u32, u32),
    ) -> Result<bool, MediaError> {
        let target = match &mut layer {
            TimelineVisualLayer::Matted(matted) => matted.layer.as_mut(),
            layer => layer,
        };
        let TimelineVisualLayer::Model(model) = target else {
            return Ok(false);
        };
        // Coverage belongs to the surface, not to what spills out of its mask.
        // Leave the matte source intact, including its colour for luma mattes.
        model.shutter = None;
        model.effects.retain(|effect| {
            !matches!(effect.name.as_str(), "drop_shadow" | "glow" | "model_floor")
        });
        // A screen replaces RGB over opaque black. Only a colour key needs
        // those pixels to decide coverage. An offline shot can be replaced.
        if !model
            .effects
            .iter()
            .any(|effect| effect.name == "chroma_key" && effect.enabled)
        {
            model.screen = None;
        }
        let size = document.resolution;
        let scale = RenderScale::FullResolution;
        let stack = std::slice::from_ref(&layer);
        self.set_demand(document, stack, size, scale);
        self.begin_frame(document, stack);
        let mut drawn = self.stage_one_layer(
            document,
            layer,
            (size, size),
            scale,
            Video::Decode(DecodeStrategy::Seek),
            &mut std::iter::repeat(0),
            1,
            None,
        )?;
        drawn.mode.blend = BlendMode::Normal;
        drawn.transition.backdrop = None;
        self.compositor.layer_covers_pixel(
            size,
            compositor_layer(&drawn),
            &self.lut_library,
            document.color_context.management.working_reference,
            pixel,
        )
    }
}
