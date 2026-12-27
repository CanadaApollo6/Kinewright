use super::{
    Error,
    Error::{InvalidProof, InvalidRequest},
    MatteProof, Request, ScopeRasterResolution, WorkingProof, WorkingReference, WorkingSpace,
};
use crate::{
    HDR_WORKING_PROOF_ENCODING, MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_SCALE, OpError,
    WORKING_PROOF_STAGE, matte_coverage_statistics, s_white, scene_to_display,
};

pub(super) struct Rendering {
    peak: f32,
    gamma: f32,
    white: f32,
}

impl Rendering {
    pub(super) fn new(reference: WorkingReference) -> Result<Self, Error> {
        if reference.space != WorkingSpace::Hdr2020 {
            return Err(InvalidRequest {
                field: "working_space",
            });
        }
        let gamma = reference.gamma().map_err(|error| match error {
            OpError::InvalidColorManagement { field, .. } => InvalidRequest { field },
            _ => InvalidRequest {
                field: "working_reference",
            },
        })?;
        let peak = u16::try_from(reference.peak_nits)
            .map(f32::from)
            .map_err(|_| InvalidRequest { field: "peak_nits" })?;
        let white = u16::try_from(reference.reference_white_nits)
            .map(f32::from)
            .map_err(|_| InvalidRequest {
                field: "reference_white_nits",
            })?;
        let white = s_white(white, peak, gamma).map_err(|_| InvalidRequest {
            field: "working_reference",
        })?;
        Ok(Self { peak, gamma, white })
    }

    pub(super) fn nits(&self, rgb: [f32; 3]) -> Result<[f64; 4], Error> {
        let scene = rgb.map(|component| component * self.white);
        let [r, g, b] = scene_to_display(scene, self.peak, self.gamma)
            .map_err(|_| Error::NonFinite { field: "pixels" })?
            .map(f64::from);
        Ok([r, g, b, 0.2627 * r + 0.6780 * g + 0.0593 * b])
    }
}

pub(super) fn validate_proof(proof: &WorkingProof) -> Result<ScopeRasterResolution, Error> {
    let metadata = &proof.metadata;
    if metadata.stage != WORKING_PROOF_STAGE {
        return Err(InvalidProof { field: "stage" });
    }
    if metadata.encoding != HDR_WORKING_PROOF_ENCODING {
        return Err(InvalidProof { field: "encoding" });
    }
    if !metadata.render.full_resolution {
        return Err(InvalidProof {
            field: "full_resolution",
        });
    }
    let image = &proof.image;
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 {
        return Err(InvalidProof {
            field: "source_resolution",
        });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|len| len.checked_mul(4));
    if expected != Some(image.pixels.len()) {
        return Err(InvalidProof { field: "pixels" });
    }
    let aspect = (i64::from(width) * 1_000_000 + i64::from(height) / 2) / i64::from(height);
    if metadata.raster_aspect_millionths != aspect {
        return Err(InvalidProof {
            field: "raster_aspect_millionths",
        });
    }
    if image.pixels.iter().any(|value| !value.is_finite()) {
        return Err(Error::NonFinite { field: "pixels" });
    }
    Ok(ScopeRasterResolution { width, height })
}

pub(super) fn covered_pixels(
    request: &Request,
    proof: &WorkingProof,
    matte: Option<&MatteProof>,
) -> Result<u64, Error> {
    let (target, matte) = match (request.matte_region, matte) {
        (None, None) => return Ok(0),
        (Some(target), Some(matte)) => (target, matte),
        _ => {
            return Err(InvalidProof {
                field: "matte_region",
            });
        }
    };
    let metadata = &matte.metadata;
    let raster = &matte.coverage;
    for (field, correct) in [
        ("matte_region.clip", metadata.clip == target.0),
        ("matte_region.effect", metadata.effect == target.1),
        (
            "matte_region.full_resolution",
            metadata.render.full_resolution,
        ),
        (
            "matte_region.coverage_encoding",
            metadata.coverage_encoding == MATTE_COVERAGE_ENCODING,
        ),
        (
            "matte_region.coverage_scale",
            metadata.coverage_scale == MATTE_COVERAGE_SCALE,
        ),
        (
            "matte_region.raster",
            raster.width == proof.image.width
                && raster.height == proof.image.height
                && metadata.raster_aspect_millionths == proof.metadata.raster_aspect_millionths,
        ),
    ] {
        if !correct {
            return Err(InvalidProof { field });
        }
    }
    matte_coverage_statistics(raster)
        .map(|stats| stats.covered_pixel_count)
        .map_err(|_| InvalidProof {
            field: "matte_region.coverage",
        })
}
