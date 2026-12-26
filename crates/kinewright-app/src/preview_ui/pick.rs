//! Pick a key's colour from the clip's own picture in the Program viewer.

use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    Analysis, ClipId, Document, EffectId, MediaError, RgbaImage, TimeCode, encode_bt709_delivery,
    is_screen_color, over_white, unkeyed_picture,
};

use super::MatteOverlayContext;
use crate::{
    app::KinewrightApp,
    inspector_ui::{InspectorEdits, key_card},
    matte_overlay_ui::MatteProofSource,
    viewer_tool::ToolChoice,
};

/// Half the side of the square a pick averages, in pixels of the picture.
const REACH: u32 = 2;

/// The least a pixel must hold of the picture for a click to take its colour.
const COVERED: u8 = 13;

/// The clip's picture with no key, mask or opacity on it, in the 8-bit BT.709
/// codes a key stores its colour in. Its alpha is how much of the picture is
/// there: a clip can be smaller than the frame, or have holes of its own.
pub(super) struct UnkeyedPicture(pub(super) Arc<dyn Analysis>);

impl MatteProofSource for UnkeyedPicture {
    fn matte_proof(
        &self,
        document: Arc<Document>,
        at: TimeCode,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<RgbaImage, MediaError> {
        let shown = unkeyed_picture(&document, clip)
            .ok_or(kinewright_core::MatteProofError::EffectNotFound { clip, effect })?;
        let lit = over_white(&shown).map_err(|error| MediaError::Backend(error.to_string()))?;
        let on_black = self.0.working_proof_for_document(Arc::new(shown), at)?;
        let on_white = self.0.working_proof_for_document(Arc::new(lit), at)?;
        let (black, white) = (&on_black.image.pixels, &on_white.image.pixels);
        let pixels = (black
            .as_chunks::<4>()
            .0
            .iter()
            .zip(white.as_chunks::<4>().0))
        .flat_map(|(black, white)| with_coverage(black, white))
        .collect();
        Ok(RgbaImage {
            width: on_black.image.width,
            height: on_black.image.height,
            pixels,
        })
    }
}

/// A pixel's own colour and how much of it is there, from what it looks like
/// over black and over white.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn with_coverage(black: &[f32; 4], white: &[f32; 4]) -> [u8; 4] {
    let shines_through = (0..3).map(|c| white[c] - black[c]).sum::<f32>() / 3.0;
    let kept = (1.0 - shines_through).clamp(0.0, 1.0);
    let byte = |share: f32| (share.clamp(0.0, 1.0) * 255.0).round() as u8;
    let alpha = byte(kept);
    if alpha == 0 {
        return [0; 4];
    }
    let code = |c: usize| byte(encode_bt709_delivery(black[c] / kept));
    [code(0), code(1), code(2), alpha]
}

/// The mean colour around a point of the picture, given from 0 to 1 across it.
/// `None` where the clip has no picture.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn colour_at(picture: &RgbaImage, at: egui::Vec2) -> Option<[u8; 3]> {
    if picture.width == 0 || picture.height == 0 {
        return None;
    }
    let under = |share: f32, size: u32| ((share * size as f32).max(0.0) as u32).min(size - 1);
    let around =
        |middle: u32, size: u32| middle.saturating_sub(REACH)..(middle + REACH + 1).min(size);
    let pixel = |x: u32, y: u32| {
        let index = (y as usize * picture.width as usize + x as usize) * 4;
        picture.pixels.get(index..index + 4)
    };
    let (x, y) = (under(at.x, picture.width), under(at.y, picture.height));
    if pixel(x, y)?[3] < COVERED {
        return None;
    }
    let (mut sum, mut kept) = ([0_u32; 3], 0_u32);
    for y in around(y, picture.height) {
        for x in around(x, picture.width) {
            let pixel = pixel(x, y)?;
            let weight = u32::from(pixel[3]);
            for (sum, code) in sum.iter_mut().zip(pixel) {
                *sum += u32::from(*code) * weight;
            }
            kept += weight;
        }
    }
    Some(sum.map(|sum| ((sum + kept / 2) / kept) as u8))
}

impl KinewrightApp {
    /// Take the colour under a click for the key, and go back to the picture.
    pub(super) fn pick_key_colour(
        &mut self,
        response: &egui::Response,
        image_rect: egui::Rect,
        context: &MatteOverlayContext,
    ) {
        let response = response
            .clone()
            .on_hover_cursor(egui::CursorIcon::Crosshair);
        let Some(pointer) = response
            .interact_pointer_pos()
            .filter(|pointer| response.clicked() && image_rect.contains(*pointer))
        else {
            return;
        };
        // Undo or Redo may have replaced this key since the last draw.
        if self.focused().history_pending() {
            return;
        }
        // What the click changes shows on the next frame.
        response.ctx.request_repaint();
        let at = (pointer - image_rect.min) / image_rect.size();
        // The picture of any other frame, revision or project is not here.
        let Some(rgb) = (self.matte_overlay.coverage_for(context.key))
            .and_then(|picture| colour_at(picture, at))
        else {
            return;
        };
        let target = context.target;
        let session = self.focused();
        let Some(clip) = session.view().clip(target.clip) else {
            return;
        };
        let Some(key) = clip
            .effects
            .iter()
            .find(|effect| effect.id == target.effect)
        else {
            return;
        };
        let at = TimeCode(context.key.frame.0 - clip.timeline_start.0);
        if key_card::is_screen(key, at) && !is_screen_color(rgb) {
            self.matte_overlay.refuse_pick();
            return;
        }
        let mut edits = InspectorEdits::default();
        edits.extend(key_card::pick_operations(target.clip, key, rgb, at));
        edits.choose_viewer_tool(ToolChoice::Close);
        self.submit_inspector_edits(edits);
    }
}

#[cfg(test)]
mod tests;
