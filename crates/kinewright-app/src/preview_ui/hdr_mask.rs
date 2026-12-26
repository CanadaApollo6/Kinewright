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

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{
        ColorContext, DeliveryEncodeDepth, LinearRgbaImage, MonitorProofMetadata, OutputTarget,
        WorkingProofMetadata, hdr_qc,
    };

    #[test]
    fn a_custom_ceiling_moves_the_mask_and_the_qc_count_together() {
        let lane = DeliveryLane::SdrFromHdr;
        let mut document = Document {
            resolution: (2, 1),
            color_context: ColorContext::hdr_rec2020(),
            ..Document::default()
        };
        let mut proof = WorkingProof {
            image: LinearRgbaImage {
                width: 2,
                height: 1,
                pixels: vec![5., 5., 5., 1., -0.1, 10., 10., 1.],
            },
            metadata: WorkingProofMetadata {
                render: MonitorProofMetadata::test_double(),
                stage: WORKING_PROOF_STAGE.into(),
                encoding: HDR_WORKING_PROOF_ENCODING.into(),
                raster_aspect_millionths: 2_000_000,
            },
        };
        let request = hdr_qc::Request::new(lane, DeliveryEncodeDepth::Eight, 0);
        for (ceiling, clips) in [(1000, 2), (2000, 1)] {
            let mut output = OutputTarget::new(lane);
            output.tone_intent.params = IntentParams::Eetf {
                source_ceiling_nits: Some(ceiling),
            };
            document
                .color_context
                .management
                .outputs
                .insert(lane, output);
            let report = hdr_qc::measure(&proof, &document.color_context, &request).unwrap();
            assert_eq!(report.eetf_clipped_pixels, clips);
            let mask = image(&proof, &document, lane).unwrap();
            assert_eq!(mask.pixels[..4] == QC_MASK_OVER_RANGE_COLOR, clips == 2);
            assert_eq!(mask.pixels[4..], QC_MASK_UNDER_RANGE_COLOR);
        }
        proof.metadata.render.full_resolution = false;
        assert!(image(&proof, &document, lane).is_err());
        proof.metadata.render.full_resolution = true;
        proof.image.pixels[1] = f32::NAN;
        assert_eq!(
            image(&proof, &document, lane).unwrap_err(),
            Error::NonFinite
        );
        proof.image.pixels[1] = 1.;
        proof.metadata.encoding = kinewright_core::WORKING_PROOF_ENCODING.into();
        assert!(image(&proof, &document, lane).is_err());
    }
}
