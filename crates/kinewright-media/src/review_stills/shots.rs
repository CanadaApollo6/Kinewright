//! Drawing a graphic that is inside a composite shot on a reference still.
//!
//! It is drawn at the raster of its own shot, then its picture goes through
//! each clip around it, as the compositor stretches a shot over the raster of
//! the timeline that shows it.
use std::sync::Arc;

use kinewright_core::{
    ClipId, Document, ExportCancellation, MediaError, TimeCode,
    output_review::{OverlayPixels, ReviewExpectations, ReviewOverlay},
};

use crate::{
    compositor::{LayerParams, pixel_coverage_edge},
    render::shot_raster,
    review_overlays::{quad_covers_pixel, quad_uv, sample_rgba_bilinear, transition_covers_pixel},
    review_shot_bounds::drawn_params,
    timeline::{TimelineVisualLayer, visual_layers_at},
    title::TitleRasterizer,
};

use super::{
    DecodedCardCache, OmittedReferenceOverlay, PinnedImageLoader, PlannedReviewStill,
    TRACK_MATTE_REASON, clips_with_mattes, decode_pinned_card, omitted_effect,
};

type Picture = (u32, u32, Arc<Vec<u8>>);

/// What drawing needs besides the frame itself.
pub(super) struct Drawing<'a> {
    pub document: &'a Document,
    pub at: TimeCode,
    pub rasterizer: &'a TitleRasterizer,
    pub load: PinnedImageLoader<'a>,
    pub cards: &'a mut DecodedCardCache,
    pub cancellation: &'a ExportCancellation,
}

impl Drawing<'_> {
    /// Draw every graphic the sample has inside shots. One that cannot be
    /// drawn is listed with the reason.
    pub(super) fn draw_all(
        &mut self,
        canvas: &mut [u8],
        raster: (u32, u32),
        (sample, expectations): (&PlannedReviewStill, &ReviewExpectations),
        omitted: &mut Vec<OmittedReferenceOverlay>,
    ) -> Result<(), MediaError> {
        for path in &sample.in_shots {
            let expected = (expectations.overlays.captions.known())
                .chain(expectations.overlays.titles.known())
                .chain(expectations.overlays.cards.known())
                .find(|overlay| overlay.clip_path() == *path);
            let reason = match expected {
                Some(overlay) => self.draw(canvas, raster, overlay)?,
                None => Some("overlay missing from frozen expectation record".into()),
            };
            if let (Some(reason), Some(&element)) = (reason, path.last()) {
                omitted.push(OmittedReferenceOverlay { element, reason });
            }
        }
        Ok(())
    }

    /// Draw `overlay` over the canvas, or say why it cannot be drawn.
    fn draw(
        &mut self,
        canvas: &mut [u8],
        raster: (u32, u32),
        overlay: &ReviewOverlay,
    ) -> Result<Option<String>, MediaError> {
        let path = overlay.clip_path();
        let with_mattes = clips_with_mattes(self.document);
        if path.iter().any(|clip| with_mattes.contains(*clip)) {
            return Ok(Some(TRACK_MATTE_REASON.into()));
        }
        if let Some(reason) = overlay.visible.iter().find_map(|run| run.bounds.err()) {
            return Ok(Some(reason.words().into()));
        }
        let layers = visual_layers_at(self.document, self.at)?;
        let (leaf, steps) = match steps_to(&layers, &path, self.document, raster) {
            Ok(placed) => placed,
            Err(reason) => return Ok(Some(reason.into())),
        };
        let Some((_, drawn)) = steps.last().copied() else {
            return Ok(Some("it is not on screen on this frame".into()));
        };
        let mut picture = match (leaf, overlay.pixels) {
            (TimelineVisualLayer::Title(title), OverlayPixels::RenderedText) => {
                let text = self.rasterizer.rasterize(&title.title, drawn)?;
                (text.width, text.height, text.rgba)
            }
            (
                TimelineVisualLayer::Video(_),
                OverlayPixels::PinnedImage {
                    sha256,
                    byte_length,
                },
            ) => decode_pinned_card(
                (sha256, byte_length),
                &mut *self.load,
                self.cards,
                self.cancellation,
            )?,
            (_, OverlayPixels::Unknown(reason)) => return Ok(Some(reason.words().into())),
            _ => return Ok(Some("it is not the graphic the review expects".into())),
        };
        for (params, raster) in steps.into_iter().rev() {
            if self.cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            picture = treated(&picture, raster, params);
        }
        blend(canvas, &picture.2);
        Ok(None)
    }
}

type Step = (LayerParams, (u32, u32));

/// The layer at the end of `path`, and how it and each clip around it is
/// treated, outermost first, with the raster it is drawn on, or why the
/// standalone drawing cannot show it. Track mattes are checked first.
fn steps_to<'a>(
    layers: &'a [TimelineVisualLayer],
    path: &[ClipId],
    document: &Document,
    raster: (u32, u32),
) -> Result<(&'a TimelineVisualLayer, Vec<Step>), &'static str> {
    const ABSENT: &str = "it is not on screen on this frame";
    let (mut siblings, mut authored, mut drawn) = (layers, document.resolution, raster);
    let mut steps = Vec::with_capacity(path.len());
    let mut leaf = None;
    let mut omitted = None;
    for id in path {
        let layer = (siblings
            .iter()
            .find(|layer| layer.clip() == *id)
            .ok_or(ABSENT)?)
        .unmatted();
        steps.push((drawn_params(layer), drawn));
        // A missing clip on this frame takes precedence over an effect
        // on an enclosing shot.
        omitted = omitted.or_else(|| omitted_effect(layer.effects(), None));
        siblings = &[];
        if let TimelineVisualLayer::Composite(shot) = layer {
            drawn = shot_raster(shot.resolution, authored, drawn);
            authored = shot.resolution;
            siblings = &shot.layers;
        }
        leaf = Some(layer);
    }
    if let Some(reason) = omitted {
        return Err(reason);
    }
    Ok((leaf.ok_or(ABSENT)?, steps))
}

/// The picture after a clip's crop, placement, wipe and opacity, on a clear
/// raster. Its colours are left alone, as on every reference still.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rasters are bounded and values are clamped to a byte"
)]
fn treated(picture: &Picture, raster: (u32, u32), mut params: LayerParams) -> Picture {
    let (width, height) = raster;
    params.frame_aspect = height as f32 / width as f32;
    if params.coverage_on > 0.5 {
        pixel_coverage_edge(&mut params, width, height);
    }
    let extent = [width as f32, height as f32];
    let [left, right, top, bottom] = params.crop_insets();
    let mut out = vec![0_u8; width as usize * height as usize * 4];
    if params.opacity > 0.0 && params.scale_x != 0.0 && params.scale_y != 0.0 {
        for (index, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let at = [index % width as usize, index / width as usize];
            if !quad_covers_pixel(&params, extent, at)
                || !transition_covers_pixel(&params, extent, at)
            {
                continue;
            }
            let ndc = [
                (at[0] as f32 + 0.5) / extent[0] * 2.0 - 1.0,
                1.0 - (at[1] as f32 + 0.5) / extent[1] * 2.0,
            ];
            let uv = quad_uv(&params, ndc);
            if !(left..=1.0 - right).contains(&uv[0]) || !(top..=1.0 - bottom).contains(&uv[1]) {
                continue;
            }
            pixel.copy_from_slice(&sample_rgba_bilinear(&picture.2, picture.0, picture.1, uv));
            pixel[3] = (f32::from(pixel[3]) * params.opacity.min(1.0)).round() as u8;
        }
    }
    (width, height, Arc::new(out))
}

fn blend(canvas: &mut [u8], picture: &[u8]) {
    let (under, _) = canvas.as_chunks_mut::<4>();
    let (over, _) = picture.as_chunks::<4>();
    for (under, over) in under.iter_mut().zip(over) {
        let alpha = u32::from(over[3]);
        for channel in 0..3 {
            let mixed =
                u32::from(over[channel]) * alpha + u32::from(under[channel]) * (255 - alpha);
            under[channel] = u8::try_from((mixed + 127) / 255).unwrap_or(u8::MAX);
        }
    }
}
