use kinewright_core::{
    DeliveryLane, Document, HDR_WORKING_PROOF_ENCODING, IntentParams, RgbaImage,
    WORKING_PROOF_STAGE, WorkingProof, eetf_to_target, hdr_qc::Error, hlg_oetf, s_white,
    scene_to_display,
};

use super::{QC_MASK_OVER_RANGE_COLOR, QC_MASK_UNDER_RANGE_COLOR};

#[allow(
    clippy::cast_precision_loss,
    reason = "Validated peaks and ceilings are at most 10000 nits"
)]
pub(super) fn image(
    proof: &WorkingProof,
    document: &Document,
    lane: DeliveryLane,
) -> Result<RgbaImage, Error> {
    let image = &proof.image;
    let (width, height) = document.resolution;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4));
    if width == 0
        || height == 0
        || (image.width, image.height) != (width, height)
        || expected != Some(image.pixels.len())
        || proof.metadata.stage != WORKING_PROOF_STAGE
        || proof.metadata.encoding != HDR_WORKING_PROOF_ENCODING
        || !proof.metadata.render.full_resolution
        || proof.metadata.raster_aspect_millionths
            != (i64::from(width) * 1_000_000 + i64::from(height) / 2) / i64::from(height)
    {
        return Err(Error::InvalidProof { field: "raster" });
    }
    let management = &document.color_context.management;
    let reference = management.working_reference;
    let invalid = Error::InvalidRequest {
        field: "color_context",
    };
    let target = management.resolve_output(lane).map_err(|_| invalid)?;
    let IntentParams::Eetf {
        source_ceiling_nits: Some(ceiling),
    } = target.tone_intent.params
    else {
        return Err(invalid);
    };
    let peak = reference.peak_nits as f32;
    let target_peak = target.target_peak_nits.ok_or(invalid)? as f32;
    let gamma = reference.gamma().map_err(|_| invalid)?;
    let white = s_white(reference.reference_white_nits as f32, peak, gamma).map_err(|_| invalid)?;
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for &[r, g, b, alpha] in image.pixels.as_chunks::<4>().0 {
        let rgb = [r, g, b];
        if !alpha.is_finite() || rgb.iter().any(|c| !c.is_finite()) {
            return Err(Error::NonFinite);
        }
        if !(0.0..=1.0).contains(&alpha) || rgb.iter().any(|c| c.abs() > 65_504.) {
            return Err(Error::InvalidProof { field: "pixels" });
        }
        // Working-gamut excursions take precedence when a second channel clips.
        if rgb.iter().any(|c| *c < 0.) {
            pixels.extend_from_slice(&QC_MASK_UNDER_RANGE_COLOR);
            continue;
        }
        let scene = rgb.map(|v| v * white);
        let [red, green, blue] =
            scene_to_display(scene, peak, gamma).map_err(|_| Error::NonFinite)?;
        // Each channel has the same ceiling, so the largest one decides the flag.
        let tone = eetf_to_target(red.max(green).max(blue), ceiling as f32, target_peak)
            .map_err(|_| Error::NonFinite)?;
        if tone.clipped {
            pixels.extend_from_slice(&QC_MASK_OVER_RANGE_COLOR);
        } else {
            let luma = 0.2627 * scene[0] + 0.6780 * scene[1] + 0.0593 * scene[2];
            let signal = hlg_oetf(luma).map_err(|_| Error::NonFinite)?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let grey = (127. * signal.clamp(0., 1.)).round() as u8;
            pixels.extend_from_slice(&[grey, grey, grey, 255]);
        }
    }
    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}
