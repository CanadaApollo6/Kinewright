//! Quantized pinhole calibration of a model layer.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
