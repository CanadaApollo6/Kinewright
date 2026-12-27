use super::{Error, Request};
use crate::{
    ColorQcRegion, HDR_WORKING_PROOF_ENCODING, MATTE_SCOPE_THRESHOLD, NormalizedRoi,
    WORKING_PROOF_STAGE, WorkingProof, matte_coverage_statistics,
};

pub(super) fn region(proof: &WorkingProof, request: &Request<'_>) -> Result<ColorQcRegion, Error> {
    if request.project_frame < 0 {
        return Err(Error::InvalidRequest {
            field: "project_frame",
        });
    }
    let meta = &proof.metadata;
    let image = &proof.image;
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 {
        return Err(Error::InvalidProof { field: "raster" });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4));
    let aspect = (i64::from(width) * 1_000_000 + i64::from(height) / 2) / i64::from(height);
    for (field, valid) in [
        ("stage", meta.stage == WORKING_PROOF_STAGE),
        ("encoding", meta.encoding == HDR_WORKING_PROOF_ENCODING),
        ("full_resolution", meta.render.full_resolution),
        ("pixels", expected == Some(image.pixels.len())),
        (
            "raster_aspect_millionths",
            meta.raster_aspect_millionths == aspect,
        ),
    ] {
        if !valid {
            return Err(Error::InvalidProof { field });
        }
    }
    let normalized_roi = request.roi.unwrap_or_else(NormalizedRoi::full_frame);
    let pixel_roi = normalized_roi
        .to_pixels(width, height)
        .map_err(|_| Error::InvalidRequest { field: "roi" })?;
    if let Some(matte) = request.matte_region {
        let coverage = &matte.coverage;
        if (coverage.width, coverage.height) != (width, height) {
            return Err(Error::InvalidProof { field: "coverage" });
        }
        let stats = matte_coverage_statistics(coverage)
            .map_err(|_| Error::InvalidProof { field: "coverage" })?;
        if matte.description.threshold != MATTE_SCOPE_THRESHOLD
            || matte.description.covered_pixel_count != stats.covered_pixel_count
        {
            return Err(Error::InvalidProof {
                field: "matte_region",
            });
        }
    }
    // Media rejects a bad readback anywhere in the full picture, even if
    // the user later narrows the measurement to a single pixel.
    for pixel in image.pixels.as_chunks::<4>().0 {
        if !pixel.iter().all(|value| value.is_finite()) {
            return Err(Error::NonFinite);
        }
        if pixel[..3].iter().any(|v| v.abs() > 65_504.) || !(0.0..=1.0).contains(&pixel[3]) {
            return Err(Error::InvalidProof { field: "pixels" });
        }
    }
    Ok(ColorQcRegion {
        normalized_roi,
        pixel_roi,
        matte_region: request.matte_region.map(|m| m.description.clone()),
        region_pixel_count: 0,
        visible_pixel_count: 0,
        transparent_pixel_count: 0,
        non_finite_pixel_count: 0,
    })
}
