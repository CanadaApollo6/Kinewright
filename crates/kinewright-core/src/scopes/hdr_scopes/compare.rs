use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    BIN_DEFINITION, BINS, ChannelStatistics, Error, Evidence, GAMMA_RULE_VERSION, Grids, Metadata,
    RENDERING_VERSION, ROWS, SCOPE_MAX_TEMPORAL_FRAMES, SCOPE_MAX_WAVEFORM_COLUMNS, STAGE, UNITS,
    input, population,
};
use crate::{MATTE_SCOPE_THRESHOLD, PixelRoi, SignedDelta, scopes::signed};

/// Candidate minus reference, in display nits and sample counts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Comparison {
    pub red_mean_nits: f64,
    pub green_mean_nits: f64,
    pub blue_mean_nits: f64,
    pub luma_mean_nits: f64,
    pub visible_pixel_count: SignedDelta,
    pub matte_covered_pixel_delta: Option<SignedDelta>,
}

fn require(condition: bool, field: &'static str) -> Result<(), Error> {
    if condition {
        Ok(())
    } else {
        Err(Error::Incomparable { field })
    }
}

fn validate_metadata(m: &Metadata) -> Result<(), Error> {
    require(m.stage == STAGE, "stage")?;
    require(m.units == UNITS, "units")?;
    require(
        m.rendering_version == RENDERING_VERSION,
        "rendering_version",
    )?;
    require(
        m.gamma_rule_version == GAMMA_RULE_VERSION,
        "gamma_rule_version",
    )?;
    require(m.bin_definition == BIN_DEFINITION, "bin_definition")?;
    require(m.full_resolution, "full_resolution")?;
    input::Rendering::new(m.working_reference).map_err(|error| Error::Incomparable {
        field: error.field(),
    })?;
    let frames = &m.project_frames;
    require(
        (1..=SCOPE_MAX_TEMPORAL_FRAMES).contains(&frames.len())
            && frames[0] >= 0
            && frames.windows(2).all(|pair| pair[0] < pair[1]),
        "project_frames",
    )?;
    let raster = m.source_resolution;
    let area = PixelRoi {
        x: 0,
        y: 0,
        width: raster.width,
        height: raster.height,
    };
    let total =
        population(raster.width, raster.height, frames.len()).map_err(|_| Error::Incomparable {
            field: "source_resolution",
        })?;
    require(
        total > 0 && i64::try_from(total).is_ok(),
        "source_resolution",
    )?;
    require(m.active_area == area, "active_area")?;
    let roi = m
        .normalized_roi
        .to_pixels(raster.width, raster.height)
        .map_err(|_| Error::Incomparable { field: "roi" })?;
    require(m.pixel_roi == roi, "pixel_roi")?;
    require(
        population(roi.width, roi.height, frames.len()) == Ok(m.roi_pixel_count),
        "roi_pixel_count",
    )?;
    require(
        m.visible_pixel_count > 0
            && m.visible_pixel_count.checked_add(m.transparent_pixel_count)
                == Some(m.roi_pixel_count),
        "visible_pixel_count",
    )?;
    if let Some(region) = &m.matte_region {
        require(
            region.threshold == MATTE_SCOPE_THRESHOLD,
            "matte_region.threshold",
        )?;
        require(
            (m.visible_pixel_count..=total - m.transparent_pixel_count)
                .contains(&region.covered_pixel_count),
            "matte_region.covered_pixel_count",
        )?;
    }
    Ok(())
}

fn validate_grids(grids: &Grids) -> Result<(), Error> {
    let waveform = &grids.waveform;
    let parade = &grids.parade;
    require(
        (1..=SCOPE_MAX_WAVEFORM_COLUMNS).contains(&waveform.columns),
        "waveform.columns",
    )?;
    require(waveform.rows == ROWS, "waveform.rows")?;
    require(parade.columns == waveform.columns, "parade.columns")?;
    require(parade.rows == ROWS, "parade.rows")
}

fn counts_match(counts: &[u64], total: u64) -> bool {
    counts.iter().copied().try_fold(0u64, u64::checked_add) == Some(total)
}

fn validate(e: &Evidence) -> Result<(), Error> {
    validate_metadata(&e.metadata)?;
    let hist = &e.histograms;
    let stats = &e.statistics;
    require(hist.bins == BINS, "histograms.bins")?;
    if let Some(grids) = &e.grids {
        validate_grids(grids)?;
    }
    let visible = e.metadata.visible_pixel_count;
    for (name, channel, bins_name, bins, grid_name, grid) in [
        (
            "statistics.red",
            stats.red,
            "histograms.red",
            &hist.red,
            "parade.red.density",
            e.grids.as_ref().map(|g| &g.parade.red.density),
        ),
        (
            "statistics.green",
            stats.green,
            "histograms.green",
            &hist.green,
            "parade.green.density",
            e.grids.as_ref().map(|g| &g.parade.green.density),
        ),
        (
            "statistics.blue",
            stats.blue,
            "histograms.blue",
            &hist.blue,
            "parade.blue.density",
            e.grids.as_ref().map(|g| &g.parade.blue.density),
        ),
        (
            "statistics.luma",
            stats.luma,
            "histograms.luma",
            &hist.luma,
            "waveform.density",
            e.grids.as_ref().map(|g| &g.waveform.density),
        ),
    ] {
        let ChannelStatistics {
            min_nits,
            mean_nits,
            max_nits,
            negative_count,
        } = channel;
        require(
            [min_nits, mean_nits, max_nits]
                .iter()
                .all(|v| v.is_finite() && v.abs() <= f64::from(f32::MAX))
                && min_nits <= mean_nits
                && mean_nits <= max_nits
                && negative_count <= visible,
            name,
        )?;
        require(
            bins.len() == usize::from(BINS) && counts_match(bins, visible - negative_count),
            bins_name,
        )?;
        if let (Some(grid), Some(grids)) = (grid, &e.grids) {
            let columns = usize::from(grids.waveform.columns);
            require(grid.len() == columns * usize::from(ROWS), grid_name)?;
            let expected = bins.iter().rev().copied().chain([negative_count]);
            require(
                grid.chunks_exact(columns)
                    .zip(expected)
                    .all(|(cells, count)| counts_match(cells, count)),
                grid_name,
            )?;
        }
    }
    Ok(())
}

/// Check the light domain, requested population and shape of both endpoints.
/// Measured coverage and frame identities may differ.
///
/// # Errors
/// Returns [`Error::Incomparable`] naming the first incompatible field.
pub fn scope_comparable(reference: &Evidence, candidate: &Evidence) -> Result<(), Error> {
    validate(reference)?;
    validate(candidate)?;
    let (a, b) = (&reference.metadata, &candidate.metadata);
    require(
        a.working_reference.peak_nits == b.working_reference.peak_nits,
        "peak_nits",
    )?;
    require(
        a.working_reference.reference_white_nits == b.working_reference.reference_white_nits,
        "reference_white_nits",
    )?;
    require(
        a.source_resolution == b.source_resolution,
        "source_resolution",
    )?;
    require(a.normalized_roi == b.normalized_roi, "roi")?;
    match (&a.matte_region, &b.matte_region) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            require(a.clip == b.clip, "matte_region.clip")?;
            require(a.effect == b.effect, "matte_region.effect")?;
        }
        _ => {
            return Err(Error::Incomparable {
                field: "matte_region",
            });
        }
    }
    match (&reference.grids, &candidate.grids) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) => require(a.waveform.columns == b.waveform.columns, "waveform.columns"),
        _ => Err(Error::Incomparable { field: "grids" }),
    }
}

/// # Errors
/// Refuses incompatible or malformed evidence via [`scope_comparable`].
pub fn compare(reference: &Evidence, candidate: &Evidence) -> Result<Comparison, Error> {
    scope_comparable(reference, candidate)?;
    let (a, b) = (&reference.metadata, &candidate.metadata);
    let (before, after) = (&reference.statistics, &candidate.statistics);
    let delta =
        |from, to, field| signed(from, to, field).map_err(|_| Error::Incomparable { field });
    Ok(Comparison {
        red_mean_nits: after.red.mean_nits - before.red.mean_nits,
        green_mean_nits: after.green.mean_nits - before.green.mean_nits,
        blue_mean_nits: after.blue.mean_nits - before.blue.mean_nits,
        luma_mean_nits: after.luma.mean_nits - before.luma.mean_nits,
        visible_pixel_count: delta(
            a.visible_pixel_count,
            b.visible_pixel_count,
            "visible_pixel_count",
        )?,
        matte_covered_pixel_delta: a
            .matte_region
            .as_ref()
            .zip(b.matte_region.as_ref())
            .map(|(a, b)| {
                delta(
                    a.covered_pixel_count,
                    b.covered_pixel_count,
                    "matte_region.covered_pixel_count",
                )
            })
            .transpose()?,
    })
}
