//! CC8 §10 scopes. The post-grade working raster stays in scene light until
//! the reference OOTF. No monitor or delivery transform enters this path.

use std::{collections::BTreeMap, sync::LazyLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    LumaWaveform, MatteRegionDescription, NormalizedRoi, ParadeChannel, PixelRoi, RgbParade,
    SCOPE_MAX_TEMPORAL_FRAMES, SCOPE_MAX_WAVEFORM_COLUMNS, ScopeHistograms, ScopeRasterResolution,
    scaled_index,
};
use crate::{ClipId, EffectId, MatteProof, WorkingProof, WorkingReference, WorkingSpace};

mod compare;
mod input;

pub use compare::{Comparison, compare, scope_comparable};

pub const STAGE: &str = "post_grade_scene_float";
pub const UNITS: &str = "nits";
pub const BINS: u16 = 257;
/// Brightest first, with a separate last row for negative light.
pub const ROWS: u16 = BINS + 1;
const BIN_DEFINITION: &str = "log_0.01_to_12000_nits_255_v1";
const RENDERING_VERSION: u16 = 1;
const GAMMA_RULE_VERSION: u16 = 1;

// Compare against the edges themselves. Inverting the formula with a log
// can round an exact boundary into the preceding interval.
static EDGES: LazyLock<[f64; 256]> = LazyLock::new(|| {
    let mut edges = [0.0; 256];
    for i in 0..=u8::MAX {
        edges[usize::from(i)] = 0.01 * 1_200_000_f64.powf(f64::from(i) / 255.0);
    }
    edges
});

/// Return the histogram index, or `None` for a negative sample.
///
/// # Errors
/// Refuses non-finite samples.
pub fn bin_for_nits(nits: f64) -> Result<Option<usize>, Error> {
    if !nits.is_finite() {
        return Err(Error::NonFinite { field: "nits" });
    }
    Ok((nits >= 0.0).then(|| EDGES.partition_point(|edge| *edge <= nits)))
}

fn row(bin: Option<usize>) -> usize {
    bin.map_or(usize::from(BINS), |bin| usize::from(BINS) - 1 - bin)
}

/// Locate a tick or sample on the waveform and parade axes.
///
/// # Errors
/// Refuses non-finite samples.
pub fn row_for_nits(nits: f64) -> Result<usize, Error> {
    bin_for_nits(nits).map(row)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub working_reference: WorkingReference,
    pub roi: NormalizedRoi,
    /// Omit or specify exactly 257 bins.
    pub bins: Option<u16>,
    /// Omit to skip all spatial allocations.
    pub columns: Option<u16>,
    pub matte_region: Option<(ClipId, EffectId)>,
}

impl Request {
    #[must_use]
    pub const fn new(working_reference: WorkingReference) -> Self {
        Self {
            working_reference,
            roi: NormalizedRoi::full_frame(),
            bins: None,
            columns: None,
            matte_region: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Error {
    #[error("Invalid HDR scope request field {field}")]
    InvalidRequest { field: &'static str },
    #[error("Invalid HDR proof field {field}")]
    InvalidProof { field: &'static str },
    #[error("Non-finite HDR sample in {field}")]
    NonFinite { field: &'static str },
    #[error("No visible samples in the requested HDR region")]
    EmptyPopulation,
    #[error("HDR scopes cannot be compared on {field}")]
    Incomparable { field: &'static str },
}

impl Error {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } => "invalid_scope_request",
            Self::InvalidProof { .. } => "invalid_scope_proof",
            Self::NonFinite { .. } => "non_finite_scope_sample",
            Self::EmptyPopulation => "empty_scope_population",
            Self::Incomparable { .. } => "scope_incomparable",
        }
    }

    #[must_use]
    pub const fn field(self) -> &'static str {
        match self {
            Self::InvalidRequest { field }
            | Self::InvalidProof { field }
            | Self::NonFinite { field }
            | Self::Incomparable { field } => field,
            Self::EmptyPopulation => "visible_pixel_count",
        }
    }
}

// A project may omit defaults. A measurement has to identify the reference
// it actually used, even if that reference happened to be the default.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeasuredReference {
    space: WorkingSpace,
    reference_white_nits: u32,
    peak_nits: u32,
}

fn read_reference<'de, D: serde::Deserializer<'de>>(data: D) -> Result<WorkingReference, D::Error> {
    let MeasuredReference {
        space,
        reference_white_nits,
        peak_nits,
    } = MeasuredReference::deserialize(data)?;
    Ok(WorkingReference {
        space,
        reference_white_nits,
        peak_nits,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    #[schemars(extend("const" = STAGE))]
    pub stage: String,
    #[schemars(extend("const" = UNITS))]
    pub units: String,
    #[serde(deserialize_with = "read_reference")]
    #[schemars(with = "MeasuredReference")]
    pub working_reference: WorkingReference,
    pub rendering_version: u16,
    pub gamma_rule_version: u16,
    pub bin_definition: String,
    pub source_resolution: ScopeRasterResolution,
    pub full_resolution: bool,
    /// The working proof contains the complete composited raster.
    pub active_area: PixelRoi,
    pub normalized_roi: NormalizedRoi,
    pub pixel_roi: PixelRoi,
    pub project_frames: Vec<i64>,
    pub roi_pixel_count: u64,
    /// With a matte, this counts positions outside its coverage, as in CC5.
    pub transparent_pixel_count: u64,
    pub visible_pixel_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte_region: Option<MatteRegionDescription>,
}

/// Statistics include signed light and overflows at full precision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelStatistics {
    pub min_nits: f64,
    pub mean_nits: f64,
    pub max_nits: f64,
    pub negative_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Statistics {
    pub red: ChannelStatistics,
    pub green: ChannelStatistics,
    pub blue: ChannelStatistics,
    pub luma: ChannelStatistics,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grids {
    pub waveform: LumaWaveform,
    pub parade: RgbParade,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub metadata: Metadata,
    pub statistics: Statistics,
    pub histograms: ScopeHistograms,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grids: Option<Grids>,
}

struct Channel {
    min: f64,
    max: f64,
    negative_count: u64,
    histogram: Vec<u64>,
    density: Vec<u64>,
}

impl Channel {
    fn new(cells: usize) -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            negative_count: 0,
            histogram: vec![0; usize::from(BINS)],
            density: vec![0; cells],
        }
    }

    fn observe(&mut self, value: f64, column: Option<(usize, usize)>) -> Result<(), Error> {
        let bin = bin_for_nits(value)?;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        if let Some(bin) = bin {
            self.histogram[bin] += 1;
        } else {
            self.negative_count += 1;
        }
        if let Some((x, stride)) = column {
            self.density[row(bin) * stride + x] += 1;
        }
        Ok(())
    }

    fn statistics(&self, mean_nits: f64) -> ChannelStatistics {
        ChannelStatistics {
            min_nits: self.min,
            // Summing identical samples can round beyond that same value.
            mean_nits: mean_nits.clamp(self.min, self.max),
            max_nits: self.max,
            negative_count: self.negative_count,
        }
    }
}

/// Streaming temporal measurement. Only four sums per frame survive the
/// reduction, so summing in frame order never requires retaining a proof.
pub struct Accumulator {
    request: Request,
    rendering: input::Rendering,
    resolution: Option<ScopeRasterResolution>,
    sums: BTreeMap<i64, [f64; 4]>,
    channels: [Channel; 4],
    visible: u64,
    covered: u64,
    failure: Option<Error>,
}

impl Accumulator {
    /// # Errors
    /// Refuses SDR references, invalid white, peak, ROI, bins or grid width.
    pub fn new(request: &Request) -> Result<Self, Error> {
        let rendering = input::Rendering::new(request.working_reference)?;
        request
            .roi
            .validate()
            .map_err(|_| Error::InvalidRequest { field: "roi" })?;
        if request.bins.is_some_and(|bins| bins != BINS) {
            return Err(Error::InvalidRequest { field: "bins" });
        }
        if request
            .columns
            .is_some_and(|c| !(1..=SCOPE_MAX_WAVEFORM_COLUMNS).contains(&c))
        {
            return Err(Error::InvalidRequest { field: "columns" });
        }
        let cells = usize::from(request.columns.unwrap_or(0)) * usize::from(ROWS);
        Ok(Self {
            request: *request,
            rendering,
            resolution: None,
            sums: BTreeMap::new(),
            channels: std::array::from_fn(|_| Channel::new(cells)),
            visible: 0,
            covered: 0,
            failure: None,
        })
    }

    /// Measure a full working proof and, if requested, its matte at the same frame.
    ///
    /// # Errors
    /// Refuses invalid frame identities, incompatible proofs and non-finite
    /// samples. A failed push also prevents publishing a partial result.
    pub fn push(
        &mut self,
        frame: i64,
        proof: &WorkingProof,
        matte: Option<&MatteProof>,
    ) -> Result<(), Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let result = self.add_frame(frame, proof, matte);
        self.failure = result.err();
        result
    }

    fn add_frame(
        &mut self,
        frame: i64,
        proof: &WorkingProof,
        matte: Option<&MatteProof>,
    ) -> Result<(), Error> {
        if frame < 0 || self.sums.contains_key(&frame) {
            return Err(Error::InvalidRequest {
                field: "project_frame",
            });
        }
        if self.sums.len() >= SCOPE_MAX_TEMPORAL_FRAMES {
            return Err(Error::InvalidRequest {
                field: "project_frames",
            });
        }
        let resolution = input::validate_proof(proof)?;
        if *self.resolution.get_or_insert(resolution) != resolution {
            return Err(Error::InvalidProof {
                field: "source_resolution",
            });
        }
        let ScopeRasterResolution { width, height } = resolution;
        // This upper bound covers every count, including full-frame matte
        // coverage, and every grid or histogram cell across the whole request.
        population(width, height, self.sums.len() + 1)?;
        self.covered += input::covered_pixels(&self.request, proof, matte)?;
        let roi = self
            .request
            .roi
            .to_pixels(width, height)
            .map_err(|_| Error::InvalidRequest { field: "roi" })?;
        let pixels = proof.image.pixels.as_chunks::<4>().0;
        let coverage = matte.map(|proof| proof.coverage.pixels.as_chunks::<4>().0);
        let mut sums = [0.0; 4];
        for y in roi.y..roi.bottom() {
            for x in roi.x..roi.right() {
                let index = y as usize * width as usize + x as usize;
                let [red, green, blue, alpha] = pixels[index];
                if !coverage.map_or(alpha > 0.0, |mask| mask[index][0] > 0) {
                    continue;
                }
                let column = self
                    .request
                    .columns
                    .map(|cols| (scaled_index(x - roi.x, roi.width, cols), usize::from(cols)));
                let values = self.rendering.nits([red, green, blue])?;
                for ((channel, sum), value) in self.channels.iter_mut().zip(&mut sums).zip(values) {
                    channel.observe(value, column)?;
                    *sum += value;
                }
                self.visible += 1;
            }
        }
        self.sums.insert(frame, sums);
        Ok(())
    }

    /// # Errors
    /// Refuses partial measurements, empty input and empty populations.
    pub fn finish(self) -> Result<Evidence, Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let source_resolution = self.resolution.ok_or(Error::InvalidRequest {
            field: "project_frames",
        })?;
        if self.visible == 0 {
            return Err(Error::EmptyPopulation);
        }
        let ScopeRasterResolution { width, height } = source_resolution;
        let pixel_roi = self
            .request
            .roi
            .to_pixels(width, height)
            .map_err(|_| Error::InvalidRequest { field: "roi" })?;
        let roi_pixel_count = population(pixel_roi.width, pixel_roi.height, self.sums.len())?;
        let metadata = Metadata {
            stage: STAGE.to_owned(),
            units: UNITS.to_owned(),
            working_reference: self.request.working_reference,
            rendering_version: RENDERING_VERSION,
            gamma_rule_version: GAMMA_RULE_VERSION,
            bin_definition: BIN_DEFINITION.to_owned(),
            source_resolution,
            full_resolution: true,
            active_area: PixelRoi {
                x: 0,
                y: 0,
                width,
                height,
            },
            normalized_roi: self.request.roi,
            pixel_roi,
            project_frames: self.sums.keys().copied().collect(),
            roi_pixel_count,
            transparent_pixel_count: roi_pixel_count - self.visible,
            visible_pixel_count: self.visible,
            matte_region: self
                .request
                .matte_region
                .map(|(clip, effect)| MatteRegionDescription::new(clip, effect, self.covered)),
        };
        #[allow(
            clippy::cast_precision_loss,
            reason = "The mean is in f64 nits. Integer counts stay exact in evidence."
        )]
        let denominator = self.visible as f64;
        let [red, green, blue, luma] = self.channels;
        let mean = |i: usize| self.sums.values().map(|s| s[i]).sum::<f64>() / denominator;
        let statistics = Statistics {
            red: red.statistics(mean(0)),
            green: green.statistics(mean(1)),
            blue: blue.statistics(mean(2)),
            luma: luma.statistics(mean(3)),
        };
        let histograms = ScopeHistograms {
            bins: BINS,
            red: red.histogram,
            green: green.histogram,
            blue: blue.histogram,
            luma: luma.histogram,
        };
        let grids = self.request.columns.map(|columns| Grids {
            waveform: LumaWaveform {
                columns,
                rows: ROWS,
                density: luma.density,
            },
            parade: RgbParade {
                columns,
                rows: ROWS,
                red: ParadeChannel {
                    density: red.density,
                },
                green: ParadeChannel {
                    density: green.density,
                },
                blue: ParadeChannel {
                    density: blue.density,
                },
            },
        });
        Ok(Evidence {
            metadata,
            statistics,
            histograms,
            grids,
        })
    }
}

fn population(width: u32, height: u32, frames: usize) -> Result<u64, Error> {
    (u64::from(width) * u64::from(height))
        .checked_mul(frames as u64)
        .ok_or(Error::InvalidProof {
            field: "source_resolution",
        })
}

/// Measure one post-grade scene float proof.
///
/// # Errors
/// Returns the same request, proof and population errors as [`Accumulator`].
pub fn measure(
    request: &Request,
    frame: i64,
    proof: &WorkingProof,
    matte: Option<&MatteProof>,
) -> Result<Evidence, Error> {
    let mut scopes = Accumulator::new(request)?;
    scopes.push(frame, proof, matte)?;
    scopes.finish()
}
