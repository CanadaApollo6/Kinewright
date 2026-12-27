//! Quantized pinhole calibration and pure `f64` perspective geometry of a model layer.
//!
//! # Coordinate conventions, signs, and units
//!
//! - **Image coordinates:** continuous pixel-edge coordinates with origin `(0, 0)` at the
//!   top-left edge of the layer raster, `+X` right, `+Y` down, spanning `[0, width] × [0, height]`.
//!   Inputs to this module are already mapped into the model layer's raster.
//! - **Optical centre:** stored as `(center_x_ppm, center_y_ppm)` in millionths of raster
//!   width and height from top-left (`500_000` is the raster centre). Valid values span
//!   `-8_000_000..=9_000_000`, allowing off-frame principal points produced by crops,
//!   reframes, or layer translation relative to a background plate.
//! - **Camera (eye) space:** right-handed with the eye at the origin `(0, 0, 0)`, `+X` right,
//!   `+Y` up, and `-Z` forward into the scene.
//! - **Focal length:** stored as `lens_um` in micrometres (`10_000..=300_000`, i.e. 10–300 mm)
//!   on a `24 mm` vertical sensor (`SENSOR_HEIGHT_MM`). In pixels:
//!   `f_px = height * (lens_um / 24_000.0)`.
//!   A camera-space point `(x, y, z)` with `z < 0` projects to
//!   `px = cx - f_px * x / z`, `py = cy + f_px * y / z`.
//! - **Room orientation:** stored in millidegrees as `tilt_mdeg` (`-85_000..=85_000`),
//!   `yaw_mdeg` (`-45_000..=45_000`), and `roll_mdeg` (`-180_000..=180_000`).
//!   The right-handed orthonormal rotation from room space to eye space is
//!   `R = Rz(roll) * Rx(tilt) * Ry(yaw)`.
//!   - Room `+Y` is the floor unit normal `n = R · (0, 1, 0) = (-sin r cos t, cos r cos t, sin t)`,
//!     pointing from the floor toward the eye (`tilt = asin(n.z)`, `roll = atan2(-n.x, n.y)`).
//!     Positive `tilt` pitches the camera downward toward the floor; positive `roll` rolls the
//!     camera image counter-clockwise about `+Z` (Y-up).
//!   - Room `+Z` is chosen as the signed horizontal floor axis pointing most toward the camera
//!     (largest camera-space `z`), keeping `yaw` in `[-45°, +45°]` near zero instead of
//!     wrapping negative yaw by `90°`. At equal depths (`|yaw| = 45°`) `+45°` is chosen
//!     deterministically, independent of pair and endpoint ordering.
//!   - Room `+X = n × Z`.
//! - **Reference floor plane and contact:** the eye sits one unit above the floor (`n · p = -1`
//!   in eye space; floor origin directly beneath the eye is `-n`). Position controls `X`/`Y`
//!   in basis points (`10_000` per raster side, `5_000` centred) cast anchor ray
//!   `r = ((x - cx) / f_px, (cy - y) / f_px, -1)` to `-r / (n · r)`.
//! - **Conditioning and refusals:** guide segments must be at least `MIN_SEGMENT_LENGTH_PX`
//!   (`2.0 px`), pairs must not be coincident (`MIN_COINCIDENT_DISTANCE_PX = 2.0 px`) or
//!   near-parallel (`MIN_PAIR_ANGLE_DEG = 0.5°`), vanishing points must yield `f² > 0`, and
//!   all eight guide endpoint rays must lie strictly below the horizon (`-n · ray >= 0.01`).
//!   Each of the 16 endpoint coordinates is perturbed by `±0.5 px` (non-recursively) and the
//!   central-difference root-sum-square sensitivity must stay within `10%` focal change and
//!   `2°` normal change with every perturbed trial valid. Ranges are checked both before and
//!   after quantization to `MatchedCamera`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod solve;
mod vec;
mod view;

#[cfg(test)]
mod solve_tests;
#[cfg(test)]
mod tests;

pub use solve::{SolvedCamera, solve};
pub use view::{
    ContactMiss, FloorContact, FloorGrid, GridAxis, GridOptions, GridSegment, ReconstructedView,
    RoomBasis,
};

/// Vertical sensor height in millimetres used to convert `lens_um` to pixels.
pub const SENSOR_HEIGHT_MM: f64 = 24.0;
/// Scale factor for `center_x_ppm` and `center_y_ppm` (parts per million of raster side).
pub const CENTER_PPM_SCALE: f64 = 1_000_000.0;
/// Optical centre coordinate corresponding to the exact middle of the raster.
pub const CENTER_DEFAULT_PPM: i32 = 500_000;
/// Scale factor for layer `x_basis_points` and `y_basis_points` controls.
pub const POSITION_BASIS_POINTS_SCALE: f64 = 10_000.0;

/// Minimum valid focal length in micrometres (`10.0 mm`).
pub const LENS_UM_MIN: u32 = 10_000;
/// Maximum valid focal length in micrometres (`300.0 mm`).
pub const LENS_UM_MAX: u32 = 300_000;
/// Minimum valid camera tilt in millidegrees (`-85.0°`).
pub const TILT_MDEG_MIN: i32 = -85_000;
/// Maximum valid camera tilt in millidegrees (`+85.0°`).
pub const TILT_MDEG_MAX: i32 = 85_000;
/// Minimum valid room yaw in millidegrees (`-45.0°`).
pub const YAW_MDEG_MIN: i32 = -45_000;
/// Maximum valid room yaw in millidegrees (`+45.0°`).
pub const YAW_MDEG_MAX: i32 = 45_000;
/// Minimum valid camera roll in millidegrees (`-180.0°`).
pub const ROLL_MDEG_MIN: i32 = -180_000;
/// Maximum valid camera roll in millidegrees (`+180.0°`).
pub const ROLL_MDEG_MAX: i32 = 180_000;
/// Minimum valid optical centre coordinate in ppm (`-8.0` raster widths/heights).
pub const CENTER_PPM_MIN: i32 = -8_000_000;
/// Maximum valid optical centre coordinate in ppm (`+9.0` raster widths/heights).
pub const CENTER_PPM_MAX: i32 = 9_000_000;

/// Minimum length in pixels of each guide segment.
pub const MIN_SEGMENT_LENGTH_PX: f64 = 2.0;
/// Minimum maximum endpoint-to-opposite-line separation in pixels for a guide pair.
pub const MIN_COINCIDENT_DISTANCE_PX: f64 = 2.0;
/// Minimum acute angle in degrees between the two lines of a guide pair.
pub const MIN_PAIR_ANGLE_DEG: f64 = 0.5;
/// Minimum sine of the below-horizon grazing angle (`-n · unit_ray`) for guide endpoints.
pub const MIN_HORIZON_SIN: f64 = 0.01;
/// Half-pixel endpoint perturbation used for central-difference conditioning checks.
pub const SENSITIVITY_PERTURBATION_PX: f64 = 0.5;
/// Maximum allowed RSS fractional focal length change under half-pixel perturbations (`10%`).
pub const MAX_LENS_SENSITIVITY: f64 = 0.10;
/// Maximum allowed RSS floor normal change in degrees under half-pixel perturbations (`2°`).
pub const MAX_NORMAL_SENSITIVITY_DEG: f64 = 2.0;

/// Default near clipping plane depth in camera-height units (matches reversed-Z `0.01`).
pub const DEFAULT_NEAR_PLANE: f64 = 0.01;
/// Maximum accepted floor contact distance from the eye in camera-height units.
pub const MAX_CONTACT_DISTANCE: f64 = 100.0;
/// Default target cell count along the longer visible floor span for bounded grid generation.
pub const DEFAULT_GRID_TARGET_CELLS: u32 = 20;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MatchedCamera {
    pub lens_um: u32,
    pub tilt_mdeg: i32,
    pub yaw_mdeg: i32,
    pub roll_mdeg: i32,
    pub center_x_ppm: i32,
    pub center_y_ppm: i32,
}

impl MatchedCamera {
    #[must_use]
    pub fn is_valid(self) -> bool {
        (10_000..=300_000).contains(&self.lens_um)
            && (-85_000..=85_000).contains(&self.tilt_mdeg)
            && (-45_000..=45_000).contains(&self.yaw_mdeg)
            && (-180_000..=180_000).contains(&self.roll_mdeg)
            && (-8_000_000..=9_000_000).contains(&self.center_x_ppm)
            && (-8_000_000..=9_000_000).contains(&self.center_y_ppm)
    }
}

impl MatchedCamera {
    /// Construct the orthonormal room-to-eye basis from this quantized calibration.
    ///
    /// # Errors
    /// Returns [`PerspectiveError::InvalidCamera`] if [`Self::is_valid`] is false.
    pub fn room_basis(self) -> Result<RoomBasis, PerspectiveError> {
        RoomBasis::from_camera(self)
    }

    /// Reconstruct the pinhole view for a raster of `size = (width, height)`.
    ///
    /// # Errors
    /// Returns [`PerspectiveError::ZeroRaster`] when either dimension is zero, or
    /// [`PerspectiveError::InvalidCamera`] when [`Self::is_valid`] is false.
    pub fn view(self, size: (u32, u32)) -> Result<ReconstructedView, PerspectiveError> {
        ReconstructedView::new(self, size)
    }
}

/// Typed failure returned by perspective solving, reconstruction, or residual checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PerspectiveError {
    /// Raster width or height is zero.
    #[error("raster width and height must both be positive")]
    ZeroRaster,
    /// One or more floating-point inputs are NaN, infinite, or overflow finite arithmetic.
    #[error("input coordinates must be finite")]
    NonFiniteInput,
    /// A stored [`MatchedCamera`] fails [`MatchedCamera::is_valid`].
    #[error("calibration values are outside valid bounds")]
    InvalidCamera,
    /// One of the four guide segments is shorter than [`MIN_SEGMENT_LENGTH_PX`].
    #[error("guide segment is shorter than the minimum length")]
    SegmentTooShort,
    /// The two segments in a pair lie effectively on the same line.
    #[error("guide lines in a pair are coincident")]
    CoincidentLines,
    /// The two segments in a pair have an acute angle below [`MIN_PAIR_ANGLE_DEG`].
    #[error("guide lines in a pair are too close to parallel")]
    ParallelPair,
    /// The two vanishing points do not produce a real positive `f² = -(v1 · v2)`.
    #[error("vanishing points do not yield a real positive focal length")]
    InvalidFocalSquare,
    /// Guide endpoint rays do not lie on a single consistent visible side of the floor plane.
    #[error("guide endpoints are inconsistent with a single visible floor plane")]
    InconsistentPlane,
    /// One or more guide endpoints lie too close to the horizon (`-n · ray < MIN_HORIZON_SIN`).
    #[error("guide endpoints lie too close to the horizon")]
    NearHorizon,
    /// Solved focal length, angles, or optical centre lie outside representable storage bounds.
    #[error("solved calibration falls outside representable storage bounds")]
    OutOfRange,
    /// Half-pixel endpoint perturbations fail or exceed lens/normal sensitivity bounds.
    #[error("guide geometry is too sensitive to half-pixel endpoint error")]
    IllConditioned,
}
