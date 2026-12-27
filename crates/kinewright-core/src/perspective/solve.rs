//! Pure `f64` pinhole camera solver, conditioning checks, and quantization.

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use super::{
    CENTER_PPM_MAX, CENTER_PPM_MIN, CENTER_PPM_SCALE, LENS_UM_MAX, LENS_UM_MIN,
    MAX_LENS_SENSITIVITY, MAX_NORMAL_SENSITIVITY_DEG, MIN_COINCIDENT_DISTANCE_PX, MIN_HORIZON_SIN,
    MIN_PAIR_ANGLE_DEG, MIN_SEGMENT_LENGTH_PX, MatchedCamera, PerspectiveError, ROLL_MDEG_MAX,
    ROLL_MDEG_MIN, SENSITIVITY_PERTURBATION_PX, SENSOR_HEIGHT_MM, TILT_MDEG_MAX, TILT_MDEG_MIN,
    YAW_MDEG_MAX,
    vec::{
        add3, cross3, dot3, is_finite2, is_finite3, neg3, norm3, normalize3, round_to_i32, scale3,
        sub3,
    },
};

const YAW_TIE_EPS: f64 = 1e-12;
const BOUND_FP_EPS: f64 = 1e-11;

/// Result of solving and quantizing a matched pinhole camera from two perpendicular guide pairs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolvedCamera {
    /// Quantized calibration ready for storage.
    pub camera: MatchedCamera,
    /// Maximum perpendicular endpoint deviation in pixels measured from the quantized `camera`
    /// (never refitted), accounting for axis permutations.
    pub line_error_px: f64,
    /// Combined half-pixel root-sum-square fractional focal length sensitivity (`0.10` = 10%).
    pub lens_sensitivity: f64,
    /// Combined half-pixel root-sum-square floor normal sensitivity in degrees.
    pub normal_sensitivity_deg: f64,
}

#[derive(Clone, Copy)]
struct RawSolution {
    lens_mm: f64,
    normal: [f64; 3],
    tilt_deg: f64,
    yaw_deg: f64,
    roll_deg: f64,
}

/// Solve a matched pinhole camera from two perpendicular pairs of parallel 3D floor segments.
///
/// `size` is the model raster `(width, height)` in pixels, `center` is the optical centre
/// `[cx, cy]` in continuous pixel-edge coordinates from top-left (may be outside the raster),
/// and `pairs` holds two pairs of two segments (`[[[p0, p1], [p2, p3]]; 2]`).
///
/// # Errors
/// Returns a typed [`PerspectiveError`] on zero raster, non-finite inputs, short/coincident/parallel
/// pairs, non-positive `f²`, inconsistent or near-horizon geometry, out-of-range calibration, or
/// ill-conditioned half-pixel sensitivity.
pub fn solve(
    size: (u32, u32),
    center: [f64; 2],
    pairs: [[[[f64; 2]; 2]; 2]; 2],
) -> Result<SolvedCamera, PerspectiveError> {
    if size.0 == 0 || size.1 == 0 {
        return Err(PerspectiveError::ZeroRaster);
    }
    validate_finite_inputs(center, pairs)?;

    let raw = solve_raw(size, center, pairs)?;
    let camera = quantize_and_validate(size, center, raw)?;
    let (lens_sensitivity, normal_sensitivity_deg) =
        measure_half_pixel_sensitivity(size, center, pairs, raw)?;

    let view = camera.view(size)?;
    let line_error_px = view.line_error_px(pairs)?;
    Ok(SolvedCamera {
        camera,
        line_error_px,
        lens_sensitivity,
        normal_sensitivity_deg,
    })
}

fn validate_finite_inputs(
    center: [f64; 2],
    pairs: [[[[f64; 2]; 2]; 2]; 2],
) -> Result<(), PerspectiveError> {
    if !is_finite2(center) {
        return Err(PerspectiveError::NonFiniteInput);
    }
    for pair in &pairs {
        for seg in pair {
            for pt in seg {
                if !is_finite2(*pt) {
                    return Err(PerspectiveError::NonFiniteInput);
                }
            }
        }
    }
    Ok(())
}

fn solve_raw(
    size: (u32, u32),
    center: [f64; 2],
    pairs: [[[[f64; 2]; 2]; 2]; 2],
) -> Result<RawSolution, PerspectiveError> {
    let height = f64::from(size.1);
    let vp1 = intersect_pair(pairs[0], center, height)?;
    let vp2 = intersect_pair(pairs[1], center, height)?;

    let f_norm_sq = -(vp1[0] * vp2[0] + vp1[1] * vp2[1]);
    let vp_scale = vp1[0].hypot(vp1[1]) * vp2[0].hypot(vp2[1]);
    let min_focal_sq = 1e-12_f64.max(1e-12 * vp_scale);
    if !f_norm_sq.is_finite() || !min_focal_sq.is_finite() || f_norm_sq <= min_focal_sq {
        return Err(PerspectiveError::InvalidFocalSquare);
    }
    let f_norm = f_norm_sq.sqrt();
    let lens_mm = SENSOR_HEIGHT_MM * f_norm;
    if !lens_mm.is_finite() || lens_mm <= 0.0 {
        return Err(PerspectiveError::InvalidFocalSquare);
    }

    let axis1 =
        normalize3([vp1[0], vp1[1], -f_norm]).ok_or(PerspectiveError::InvalidFocalSquare)?;
    let axis2 =
        normalize3([vp2[0], vp2[1], -f_norm]).ok_or(PerspectiveError::InvalidFocalSquare)?;
    let normal_raw = cross3(axis1, axis2);
    let normal_len = norm3(normal_raw);
    if !normal_len.is_finite() || normal_len < 0.5 {
        return Err(PerspectiveError::InvalidFocalSquare);
    }
    let normal = orient_floor_normal(
        scale3(normal_raw, normal_len.recip()),
        center,
        height * f_norm,
        pairs,
    )?;

    let (tilt_rad, roll_rad, yaw_rad) = decompose_room_angles(normal, axis1, axis2)?;
    Ok(RawSolution {
        lens_mm,
        normal,
        tilt_deg: tilt_rad.to_degrees(),
        yaw_deg: yaw_rad.to_degrees(),
        roll_deg: roll_rad.to_degrees(),
    })
}

fn intersect_pair(
    pair: [[[f64; 2]; 2]; 2],
    center: [f64; 2],
    height: f64,
) -> Result<[f64; 2], PerspectiveError> {
    let dir_a = segment_unit_direction_px(pair[0])?;
    let dir_b = segment_unit_direction_px(pair[1])?;

    let max_sep = [
        point_line_distance_px(pair[1][0], pair[0][0], dir_a),
        point_line_distance_px(pair[1][1], pair[0][0], dir_a),
        point_line_distance_px(pair[0][0], pair[1][0], dir_b),
        point_line_distance_px(pair[0][1], pair[1][0], dir_b),
    ]
    .into_iter()
    .try_fold(0.0_f64, |acc, d| {
        d.is_finite()
            .then_some(acc.max(d))
            .ok_or(PerspectiveError::NonFiniteInput)
    })?;
    if max_sep < MIN_COINCIDENT_DISTANCE_PX {
        return Err(PerspectiveError::CoincidentLines);
    }

    let sin_angle = (dir_a[0] * dir_b[1] - dir_a[1] * dir_b[0]).abs();
    let cos_angle = (dir_a[0] * dir_b[0] + dir_a[1] * dir_b[1]).abs();
    let acute_deg = sin_angle.atan2(cos_angle).to_degrees();
    if !acute_deg.is_finite() || acute_deg < MIN_PAIR_ANGLE_DEG {
        return Err(PerspectiveError::ParallelPair);
    }

    let line_a = normalized_line_yup(pair[0], center, height)?;
    let line_b = normalized_line_yup(pair[1], center, height)?;
    let vp_hom = cross3(line_a, line_b);
    if !is_finite3(vp_hom) {
        return Err(PerspectiveError::NonFiniteInput);
    }
    if vp_hom[2].abs() <= 1e-12 {
        return Err(PerspectiveError::ParallelPair);
    }
    let vp = [vp_hom[0] / vp_hom[2], vp_hom[1] / vp_hom[2]];
    if !is_finite2(vp) {
        return Err(PerspectiveError::NonFiniteInput);
    }
    Ok(vp)
}

fn segment_unit_direction_px(seg: [[f64; 2]; 2]) -> Result<[f64; 2], PerspectiveError> {
    let dx = seg[1][0] - seg[0][0];
    let dy = seg[1][1] - seg[0][1];
    let len = dx.hypot(dy);
    if !dx.is_finite() || !dy.is_finite() || !len.is_finite() {
        return Err(PerspectiveError::NonFiniteInput);
    }
    if len < MIN_SEGMENT_LENGTH_PX {
        return Err(PerspectiveError::SegmentTooShort);
    }
    Ok([dx / len, dy / len])
}

fn point_line_distance_px(point: [f64; 2], line_origin: [f64; 2], line_unit_dir: [f64; 2]) -> f64 {
    let dx = point[0] - line_origin[0];
    let dy = point[1] - line_origin[1];
    (dx * line_unit_dir[1] - dy * line_unit_dir[0]).abs()
}

fn normalized_line_yup(
    seg: [[f64; 2]; 2],
    center: [f64; 2],
    height: f64,
) -> Result<[f64; 3], PerspectiveError> {
    let u0 = (seg[0][0] - center[0]) / height;
    let v0 = (center[1] - seg[0][1]) / height;
    let u1 = (seg[1][0] - center[0]) / height;
    let v1 = (center[1] - seg[1][1]) / height;
    let du = u1 - u0;
    let dv = v1 - v0;
    let len = du.hypot(dv);
    if !len.is_finite() || len == 0.0 {
        return Err(PerspectiveError::NonFiniteInput);
    }
    let nx = -dv / len;
    let ny = du / len;
    let mid_u = f64::midpoint(u0, u1);
    let mid_v = f64::midpoint(v0, v1);
    let offset = -(nx * mid_u + ny * mid_v);
    let line = [nx, ny, offset];
    if !is_finite3(line) {
        return Err(PerspectiveError::NonFiniteInput);
    }
    Ok(line)
}

fn orient_floor_normal(
    candidate: [f64; 3],
    center: [f64; 2],
    focal_px: f64,
    pairs: [[[[f64; 2]; 2]; 2]; 2],
) -> Result<[f64; 3], PerspectiveError> {
    let mut dots = [0.0_f64; 8];
    let mut idx = 0;
    for pair in &pairs {
        for seg in pair {
            for pt in seg {
                let ray = [
                    (pt[0] - center[0]) / focal_px,
                    (center[1] - pt[1]) / focal_px,
                    -1.0,
                ];
                let unit_ray = normalize3(ray).ok_or(PerspectiveError::NonFiniteInput)?;
                dots[idx] = dot3(candidate, unit_ray);
                idx += 1;
            }
        }
    }

    let all_neg = dots.iter().all(|&d| d < 0.0);
    let all_pos = dots.iter().all(|&d| d > 0.0);
    let (normal, min_grazing) = if all_neg {
        (
            candidate,
            dots.iter().map(|&d| -d).fold(f64::INFINITY, f64::min),
        )
    } else if all_pos {
        (
            neg3(candidate),
            dots.iter().copied().fold(f64::INFINITY, f64::min),
        )
    } else {
        return Err(PerspectiveError::InconsistentPlane);
    };

    if !min_grazing.is_finite() || min_grazing < MIN_HORIZON_SIN {
        return Err(PerspectiveError::NearHorizon);
    }
    Ok(normal)
}

fn decompose_room_angles(
    normal: [f64; 3],
    axis1: [f64; 3],
    axis2: [f64; 3],
) -> Result<(f64, f64, f64), PerspectiveError> {
    let tilt_rad = normal[2].clamp(-1.0, 1.0).asin();
    let roll_rad = if normal[0].abs() <= 1e-14 && normal[1] < 0.0 {
        PI
    } else {
        (-normal[0]).atan2(normal[1])
    };

    // Symmetrically orthonormalize the two horizontal axes in the floor plane.
    let u1 = normalize3(sub3(axis1, scale3(normal, dot3(axis1, normal))))
        .ok_or(PerspectiveError::InvalidFocalSquare)?;
    let u2 = normalize3(sub3(axis2, scale3(normal, dot3(axis2, normal))))
        .ok_or(PerspectiveError::InvalidFocalSquare)?;
    let sum = normalize3(add3(u1, u2)).ok_or(PerspectiveError::InvalidFocalSquare)?;
    let diff = normalize3(sub3(u1, u2)).ok_or(PerspectiveError::InvalidFocalSquare)?;
    let e1 = add3(scale3(sum, FRAC_1_SQRT_2), scale3(diff, FRAC_1_SQRT_2));
    let e2 = sub3(scale3(sum, FRAC_1_SQRT_2), scale3(diff, FRAC_1_SQRT_2));

    let (sin_tilt, cos_tilt) = tilt_rad.sin_cos();
    let (sin_roll, cos_roll) = roll_rad.sin_cos();

    let candidates = [e1, neg3(e1), e2, neg3(e2)];
    let mut best_cam_z = f64::NEG_INFINITY;
    let mut best_unrot_x = f64::NEG_INFINITY;
    let mut best_unrot_z = 0.0_f64;

    for cand in candidates {
        // Apply Rx(-tilt) * Rz(-roll) to recover Ry(yaw) * (0, 0, 1) = (sin yaw, 0, cos yaw).
        let x1 = cos_roll * cand[0] + sin_roll * cand[1];
        let y1 = -sin_roll * cand[0] + cos_roll * cand[1];
        let z1 = cand[2];
        let unrot_x = x1;
        let unrot_z = -sin_tilt * y1 + cos_tilt * z1;

        let better = if (cand[2] - best_cam_z).abs() <= YAW_TIE_EPS {
            unrot_x > best_unrot_x
        } else {
            cand[2] > best_cam_z
        };
        if better {
            best_cam_z = cand[2];
            best_unrot_x = unrot_x;
            best_unrot_z = unrot_z;
        }
    }

    let yaw_rad = best_unrot_x.atan2(best_unrot_z);
    if !tilt_rad.is_finite() || !roll_rad.is_finite() || !yaw_rad.is_finite() {
        return Err(PerspectiveError::InvalidFocalSquare);
    }
    Ok((tilt_rad, roll_rad, yaw_rad))
}

fn quantize_and_validate(
    size: (u32, u32),
    center: [f64; 2],
    raw: RawSolution,
) -> Result<MatchedCamera, PerspectiveError> {
    let min_lens = f64::from(LENS_UM_MIN) / 1_000.0;
    let max_lens = f64::from(LENS_UM_MAX) / 1_000.0;
    let min_tilt = f64::from(TILT_MDEG_MIN) / 1_000.0;
    let max_tilt = f64::from(TILT_MDEG_MAX) / 1_000.0;
    let max_yaw = f64::from(YAW_MDEG_MAX) / 1_000.0;
    let min_roll = f64::from(ROLL_MDEG_MIN) / 1_000.0;
    let max_roll = f64::from(ROLL_MDEG_MAX) / 1_000.0;
    let min_center = f64::from(CENTER_PPM_MIN) / CENTER_PPM_SCALE;
    let max_center = f64::from(CENTER_PPM_MAX) / CENTER_PPM_SCALE;

    let center_frac = [center[0] / f64::from(size.0), center[1] / f64::from(size.1)];

    // Reject real out-of-range values before quantization so boundary rounding cannot mask them.
    if raw.lens_mm < min_lens - BOUND_FP_EPS
        || raw.lens_mm > max_lens + BOUND_FP_EPS
        || raw.tilt_deg < min_tilt - BOUND_FP_EPS
        || raw.tilt_deg > max_tilt + BOUND_FP_EPS
        || raw.yaw_deg.abs() > max_yaw + BOUND_FP_EPS
        || raw.roll_deg < min_roll - BOUND_FP_EPS
        || raw.roll_deg > max_roll + BOUND_FP_EPS
        || !(min_center..=max_center).contains(&center_frac[0])
        || !(min_center..=max_center).contains(&center_frac[1])
    {
        return Err(PerspectiveError::OutOfRange);
    }

    let lens_um_i32 = round_to_i32(raw.lens_mm.clamp(min_lens, max_lens) * 1_000.0)
        .ok_or(PerspectiveError::OutOfRange)?;
    let lens_um = u32::try_from(lens_um_i32).map_err(|_| PerspectiveError::OutOfRange)?;
    let tilt_mdeg = round_to_i32(raw.tilt_deg.clamp(min_tilt, max_tilt) * 1_000.0)
        .ok_or(PerspectiveError::OutOfRange)?;
    let yaw_mdeg = round_to_i32(raw.yaw_deg.clamp(-max_yaw, max_yaw) * 1_000.0)
        .ok_or(PerspectiveError::OutOfRange)?;
    let roll_mdeg = round_to_i32(raw.roll_deg.clamp(min_roll, max_roll) * 1_000.0)
        .ok_or(PerspectiveError::OutOfRange)?;
    let center_ppm = [
        round_to_i32(center_frac[0] * CENTER_PPM_SCALE).ok_or(PerspectiveError::OutOfRange)?,
        round_to_i32(center_frac[1] * CENTER_PPM_SCALE).ok_or(PerspectiveError::OutOfRange)?,
    ];

    let camera = MatchedCamera {
        lens_um,
        tilt_mdeg,
        yaw_mdeg,
        roll_mdeg,
        center_x_ppm: center_ppm[0],
        center_y_ppm: center_ppm[1],
    };
    if !camera.is_valid() {
        return Err(PerspectiveError::OutOfRange);
    }
    Ok(camera)
}

fn measure_half_pixel_sensitivity(
    size: (u32, u32),
    center: [f64; 2],
    pairs: [[[[f64; 2]; 2]; 2]; 2],
    nominal: RawSolution,
) -> Result<(f64, f64), PerspectiveError> {
    let mut lens_sq_sum = 0.0_f64;
    let mut norm_sq_sum = 0.0_f64;

    for pair_idx in 0..2 {
        for seg_idx in 0..2 {
            for pt_idx in 0..2 {
                for coord_idx in 0..2 {
                    let mut lo = pairs;
                    let mut hi = pairs;
                    lo[pair_idx][seg_idx][pt_idx][coord_idx] -= SENSITIVITY_PERTURBATION_PX;
                    hi[pair_idx][seg_idx][pt_idx][coord_idx] += SENSITIVITY_PERTURBATION_PX;

                    // Non-recursive raw solve: every perturbed trial must remain geometrically valid.
                    let sol_lo = solve_raw(size, center, lo)
                        .map_err(|_| PerspectiveError::IllConditioned)?;
                    let sol_hi = solve_raw(size, center, hi)
                        .map_err(|_| PerspectiveError::IllConditioned)?;

                    let dl = (sol_lo.lens_mm - sol_hi.lens_mm) / (2.0 * nominal.lens_mm);
                    let diff_norm = norm3(sub3(sol_lo.normal, sol_hi.normal));
                    let sum_norm = norm3(add3(sol_lo.normal, sol_hi.normal));
                    // Half of the angle between n(-0.5) and n(+0.5) equals atan2(||n1-n2||, ||n1+n2||).
                    let da_deg = diff_norm.atan2(sum_norm).to_degrees();

                    lens_sq_sum += dl * dl;
                    norm_sq_sum += da_deg * da_deg;
                }
            }
        }
    }

    let lens_sensitivity = lens_sq_sum.sqrt();
    let normal_sensitivity_deg = norm_sq_sum.sqrt();
    if !lens_sensitivity.is_finite()
        || !normal_sensitivity_deg.is_finite()
        || lens_sensitivity > MAX_LENS_SENSITIVITY
        || normal_sensitivity_deg > MAX_NORMAL_SENSITIVITY_DEG
    {
        return Err(PerspectiveError::IllConditioned);
    }
    Ok((lens_sensitivity, normal_sensitivity_deg))
}
