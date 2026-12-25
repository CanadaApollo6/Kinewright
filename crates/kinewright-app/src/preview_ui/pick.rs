//! Pick a key's colour from the clip's own picture in the Program viewer.

use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    Analysis, ClipId, Document, EffectId, MediaError, RgbaImage, TimeCode, encode_bt709_delivery,
    is_screen_color, unkeyed_picture,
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

/// The clip's picture with no key, mask or opacity on it, in the 8-bit BT.709
/// codes a key stores its colour in.
pub(super) struct UnkeyedPicture(pub(super) Arc<dyn Analysis>);

impl MatteProofSource for UnkeyedPicture {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn matte_proof(
        &self,
        document: Arc<Document>,
        at: TimeCode,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<RgbaImage, MediaError> {
        let shown = unkeyed_picture(&document, clip)
            .ok_or(kinewright_core::MatteProofError::EffectNotFound { clip, effect })?;
        let picture = self.0.working_proof_for_document(Arc::new(shown), at)?;
        let code = |linear: &f32| (encode_bt709_delivery(*linear).clamp(0.0, 1.0) * 255.0).round();
        let pixels = (picture.image.pixels.as_chunks::<4>().0.iter())
            .flat_map(|[r, g, b, _]| [code(r) as u8, code(g) as u8, code(b) as u8, u8::MAX])
            .collect();
        Ok(RgbaImage {
            width: picture.image.width,
            height: picture.image.height,
            pixels,
        })
    }
}

/// The mean colour around a point of the picture, given from 0 to 1 across it.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn colour_at(picture: &RgbaImage, at: egui::Vec2) -> Option<[u8; 3]> {
    if picture.width == 0 || picture.height == 0 {
        return None;
    }
    let around = |share: f32, size: u32| {
        let middle = ((share * size as f32).max(0.0) as u32).min(size - 1);
        middle.saturating_sub(REACH)..(middle + REACH + 1).min(size)
    };
    let (mut sum, mut count) = ([0_u32; 3], 0_u32);
    for y in around(at.y, picture.height) {
        for x in around(at.x, picture.width) {
            let index = (y as usize * picture.width as usize + x as usize) * 4;
            let pixel = picture.pixels.get(index..index + 3)?;
            for (sum, code) in sum.iter_mut().zip(pixel) {
                *sum += u32::from(*code);
            }
            count += 1;
        }
    }
    Some(sum.map(|sum| ((sum + count / 2) / count) as u8))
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
