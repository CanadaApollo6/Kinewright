//! Independent numeric tests for `kinewright_core::perspective::solve`.
//!
//! All numeric references are embedded literals from independent calculations
//! (zero runtime dependency on workspace/ignored files).

use super::{
    CENTER_DEFAULT_PPM, MatchedCamera, PerspectiveError, solve,
    vec::{add3, dot3, scale3},
};

const LANDSCAPE_Q: [[f64; 2]; 4] = [
    [1_077.068_254_091_516_3, 957.306_746_884_129_7],
    [1_508.542_926_367_989, 664.866_055_424_571_3],
    [1_122.826_179_656_882_5, 542.452_009_254_494_8],
    [716.959_696_322_732_4, 741.697_814_753_217_6],
];
const LANDSCAPE_ORIGIN: [f64; 3] = [0.492_297_230_779_284_4, -0.556_905_231_226_146_8, -5.5];
const LANDSCAPE_O_PX: [f64; 2] = [1_105.003_911_611_352_8, 704.033_904_470_246_9];
const LANDSCAPE_WITNESS: [f64; 2] = [1_153.374_318_881_767_3, 629.302_219_909_385];

const PORTRAIT_Q: [[f64; 2]; 4] = [
    [537.775_873_002_101_5, 1_346.805_331_730_025_5],
    [1_030.015_252_854_129_8, 1_229.653_863_001_878],
    [709.674_484_402_455_6, 1_011.430_597_058_442_9],
    [247.507_458_312_870_82, 1_088.328_854_107_273_4],
];
const PORTRAIT_ORIGIN: [f64; 3] = [0.319_722_585_588_803_23, -0.671_027_174_013_400_5, -9.75];
const PORTRAIT_O_PX: [f64; 2] = [634.441_132_973_923_5, 1_158.211_103_708_573_8];
const PORTRAIT_WITNESS: [f64; 2] = [707.367_242_730_416_1, 1_104.406_223_213_727_8];

const NEG_YAW_Q: [[f64; 2]; 4] = [
    [454.596_721_518_033_06, 2_124.491_722_794_894],
    [3_542.149_847_610_044, 1_793.420_290_178_767_6],
    [2_767.068_669_308_360_8, 795.156_701_467_617_7],
    [1_128.700_756_435_827_8, 997.089_793_278_751_9],
];
const NEG_YAW_WITNESS: [f64; 2] = [2_165.672_500_779_251, 1_462.467_113_881_463_3];

fn quad_pairs(q: [[f64; 2]; 4]) -> [[[[f64; 2]; 2]; 2]; 2] {
    [[[q[0], q[1]], [q[2], q[3]]], [[q[1], q[2]], [q[3], q[0]]]]
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn shift_pairs(pairs: [[[[f64; 2]; 2]; 2]; 2], dx: f64, dy: f64) -> [[[[f64; 2]; 2]; 2]; 2] {
    pairs.map(|pair| pair.map(|seg| seg.map(|[x, y]| [x + dx, y + dy])))
}

/// Independent synthetic pinhole projector (does not call production `ReconstructedView`).
struct SyntheticCamera {
    size: (u32, u32),
    center: [f64; 2],
    lens_mm: f64,
    tilt_deg: f64,
    yaw_deg: f64,
    roll_deg: f64,
}

impl SyntheticCamera {
    fn basis(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        let (st, ct) = self.tilt_deg.to_radians().sin_cos();
        let (sy, cy) = self.yaw_deg.to_radians().sin_cos();
        let (sr, cr) = self.roll_deg.to_radians().sin_cos();
        let rx = [cr * cy - sr * st * sy, sr * cy + cr * st * sy, -ct * sy];
        let ry = [-sr * ct, cr * ct, st];
        let rz = [cr * sy + sr * st * cy, sr * sy - cr * st * cy, ct * cy];
        (rx, ry, rz)
    }

    fn project_eye(&self, p: [f64; 3]) -> [f64; 2] {
        let f = f64::from(self.size.1) * self.lens_mm / 24.0;
        [
            self.center[0] - f * p[0] / p[2],
            self.center[1] + f * p[1] / p[2],
        ]
    }

    fn floor_quad(&self, origin_eye: [f64; 3], half_u: f64, half_v: f64) -> [[f64; 2]; 4] {
        let (rx, _, rz) = self.basis();
        let corners = [
            (-half_u, -half_v),
            (half_u, -half_v),
            (half_u, half_v),
            (-half_u, half_v),
        ];
        corners.map(|(u, v)| {
            let p = add3(add3(origin_eye, scale3(rx, u)), scale3(rz, v));
            self.project_eye(p)
        })
    }
}

fn assert_all_128_permutations_match(
    size: (u32, u32),
    center: [f64; 2],
    base_pairs: [[[[f64; 2]; 2]; 2]; 2],
    expected: MatchedCamera,
) {
    for swap_pairs in [false, true] {
        let p = if swap_pairs {
            [base_pairs[1], base_pairs[0]]
        } else {
            base_pairs
        };
        for swap_a in [false, true] {
            let pa = if swap_a { [p[0][1], p[0][0]] } else { p[0] };
            for swap_b in [false, true] {
                let pb = if swap_b { [p[1][1], p[1][0]] } else { p[1] };
                for rev_mask in 0_u8..16 {
                    let rev = |seg: [[f64; 2]; 2], bit: u8| {
                        if (rev_mask & (1 << bit)) != 0 {
                            [seg[1], seg[0]]
                        } else {
                            seg
                        }
                    };
                    let perm = [
                        [rev(pa[0], 0), rev(pa[1], 1)],
                        [rev(pb[0], 2), rev(pb[1], 3)],
                    ];
                    let solved = solve(size, center, perm).expect("permutation must solve");
                    assert_eq!(solved.camera, expected);
                    assert!(solved.line_error_px <= 1e-6);
                }
            }
        }
    }
}

#[test]
fn solves_independent_references_conditioning_and_negative_yaw() {
    let cases = [
        (
            (1920, 1080),
            [960.0, 540.0],
            quad_pairs(LANDSCAPE_Q),
            MatchedCamera {
                lens_um: 36_000,
                tilt_mdeg: 23_000,
                yaw_mdeg: 37_000,
                roll_mdeg: 8_000,
                center_x_ppm: CENTER_DEFAULT_PPM,
                center_y_ppm: CENTER_DEFAULT_PPM,
            },
            0.008_54,
            0.2732,
        ),
        (
            (1080, 1920),
            [540.0, 960.0],
            quad_pairs(PORTRAIT_Q),
            MatchedCamera {
                lens_um: 36_000,
                tilt_mdeg: 23_000,
                yaw_mdeg: 37_000,
                roll_mdeg: -8_000,
                center_x_ppm: CENTER_DEFAULT_PPM,
                center_y_ppm: CENTER_DEFAULT_PPM,
            },
            0.017_35,
            0.4404,
        ),
        (
            (3840, 2160),
            [1920.0, 1080.0],
            quad_pairs(NEG_YAW_Q),
            MatchedCamera {
                lens_um: 35_955,
                tilt_mdeg: 23_049,
                yaw_mdeg: -3_000,
                roll_mdeg: 8_049,
                center_x_ppm: CENTER_DEFAULT_PPM,
                center_y_ppm: CENTER_DEFAULT_PPM,
            },
            0.014_45,
            0.3008,
        ),
    ];

    for (size, center, pairs, expected, expected_lens_sens, expected_norm_sens) in cases {
        let solved = solve(size, center, pairs).expect("reference solves");
        assert_eq!(solved.camera, expected);
        assert!(solved.line_error_px <= 1e-6);
        let view = solved.camera.view(size).expect("valid view");
        let direct_err = view.line_error_px(pairs).expect("direct residual");
        assert!((solved.line_error_px - direct_err).abs() <= 1e-12);
        assert!((solved.lens_sensitivity - expected_lens_sens).abs() <= 1e-4);
        assert!((solved.normal_sensitivity_deg - expected_norm_sens).abs() <= 1e-3);
    }
}

#[test]
fn permutations_and_equal_depth_45_degree_tie_are_order_invariant() {
    assert_all_128_permutations_match(
        (1920, 1080),
        [960.0, 540.0],
        quad_pairs(LANDSCAPE_Q),
        MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 23_000,
            yaw_mdeg: 37_000,
            roll_mdeg: 8_000,
            center_x_ppm: CENTER_DEFAULT_PPM,
            center_y_ppm: CENTER_DEFAULT_PPM,
        },
    );
    assert_all_128_permutations_match(
        (1080, 1920),
        [540.0, 960.0],
        quad_pairs(PORTRAIT_Q),
        MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 23_000,
            yaw_mdeg: 37_000,
            roll_mdeg: -8_000,
            center_x_ppm: CENTER_DEFAULT_PPM,
            center_y_ppm: CENTER_DEFAULT_PPM,
        },
    );
    assert_all_128_permutations_match(
        (3840, 2160),
        [1920.0, 1080.0],
        quad_pairs(NEG_YAW_Q),
        MatchedCamera {
            lens_um: 35_955,
            tilt_mdeg: 23_049,
            yaw_mdeg: -3_000,
            roll_mdeg: 8_049,
            center_x_ppm: CENTER_DEFAULT_PPM,
            center_y_ppm: CENTER_DEFAULT_PPM,
        },
    );

    // Exact 45 degree yaw (equal depth along both horizontal axes): must deterministically pick +45 deg.
    let tie_cam = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 36.0,
        tilt_deg: 25.0,
        yaw_deg: 45.0,
        roll_deg: 5.0,
    };
    let (_, ry, rz) = tie_cam.basis();
    let center_floor = add3(scale3(ry, -2.5), scale3(rz, -5.0));
    let q_tie = tie_cam.floor_quad(center_floor, 1.5, 1.5);
    assert_all_128_permutations_match(
        (1920, 1080),
        [960.0, 540.0],
        quad_pairs(q_tie),
        MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 25_000,
            yaw_mdeg: 45_000,
            roll_mdeg: 5_000,
            center_x_ppm: CENTER_DEFAULT_PPM,
            center_y_ppm: CENTER_DEFAULT_PPM,
        },
    );
}

#[test]
fn held_out_witness_lands_within_quarter_pixel_with_external_translation_and_scale() {
    // 1. Landscape and portrait references (direct eye translation AND contact-derived origin).
    for (size, q, origin, o_px, witness) in [
        (
            (1920, 1080),
            LANDSCAPE_Q,
            LANDSCAPE_ORIGIN,
            LANDSCAPE_O_PX,
            LANDSCAPE_WITNESS,
        ),
        (
            (1080, 1920),
            PORTRAIT_Q,
            PORTRAIT_ORIGIN,
            PORTRAIT_O_PX,
            PORTRAIT_WITNESS,
        ),
    ] {
        let center = [f64::from(size.0) * 0.5, f64::from(size.1) * 0.5];
        let solved = solve(size, center, quad_pairs(q)).expect("reference solves");
        let view = solved.camera.view(size).expect("valid view");
        let basis = view.basis();

        // Supply external translation `origin` and scale `(0.5, 0.25)`.
        let p_direct = add3(add3(origin, scale3(basis.x, 0.5)), scale3(basis.z, -0.25));
        let proj_direct = view.project_eye_point(p_direct).expect("projects");
        assert!(dist2(proj_direct, witness) <= 0.25);
        assert!(dist2(proj_direct, witness) <= 1e-6);

        // Also supply external plane height via floor contact at `o_px`.
        let plane_height = -dot3(origin, basis.normal());
        let contact = view.floor_contact_px(o_px).expect("anchor hits floor");
        let origin_from_contact = scale3(contact.eye_point, plane_height);
        let p_contact = add3(
            add3(origin_from_contact, scale3(basis.x, 0.5)),
            scale3(basis.z, -0.25),
        );
        let proj_contact = view.project_eye_point(p_contact).expect("projects");
        assert!(dist2(proj_contact, witness) <= 0.25);
    }

    // 2. Negative-yaw 4K reference (`witness = project(0.35, -0.8)` -> +0.35 room_x + 0.8 room_z).
    let neg_solved =
        solve((3840, 2160), [1920.0, 1080.0], quad_pairs(NEG_YAW_Q)).expect("neg-yaw solves");
    let neg_view = neg_solved.camera.view((3840, 2160)).expect("neg-yaw view");
    let (sr, cr) = 8.049_f64.to_radians().sin_cos();
    let neg_origin = [0.35 * sr, -0.35 * cr, -6.0];
    let neg_p = add3(
        add3(neg_origin, scale3(neg_view.basis().x, 0.35)),
        scale3(neg_view.basis().z, 0.8),
    );
    let neg_proj = neg_view.project_eye_point(neg_p).expect("projects");
    assert!(dist2(neg_proj, NEG_YAW_WITNESS) <= 0.25);
    assert!(dist2(neg_proj, NEG_YAW_WITNESS) <= 1e-6);
}

#[test]
fn fractional_off_frame_camera_witness_and_quantized_residual() {
    // Non-grid-aligned fractional lens/angles AND off-frame optical centre: exercises real quantization!
    let frac = SyntheticCamera {
        size: (1920, 1080),
        center: [-412.37, 617.63],
        lens_mm: 35.955_4,
        tilt_deg: 23.049_4,
        yaw_deg: -3.000_4,
        roll_deg: 8.049_4,
    };
    let (rx, ry, rz) = frac.basis();
    let origin = add3(add3(scale3(ry, -2.6), scale3(rx, 2.2)), scale3(rz, -6.0));
    let q_frac = frac.floor_quad(origin, 1.4, 1.8);
    let pairs_frac = quad_pairs(q_frac);
    let witness_eye = add3(add3(origin, scale3(rx, 0.65)), scale3(rz, -0.45));
    let witness_px = frac.project_eye(witness_eye);

    let solved_frac =
        solve(frac.size, frac.center, pairs_frac).expect("fractional off-frame solves");
    assert!(
        solved_frac.camera.center_x_ppm < 0,
        "optical centre is off-frame left"
    );
    assert!(
        solved_frac.line_error_px > 0.0 && solved_frac.line_error_px < 0.05,
        "quantization residual must be nonzero and small, got {}",
        solved_frac.line_error_px
    );
    let view_frac = solved_frac.camera.view(frac.size).expect("view");
    assert!(
        (solved_frac.line_error_px - view_frac.line_error_px(pairs_frac).expect("err")).abs()
            <= 1e-12
    );

    let witness_from_quantized = add3(
        add3(origin, scale3(view_frac.basis().x, 0.65)),
        scale3(view_frac.basis().z, -0.45),
    );
    let proj_frac = view_frac
        .project_eye_point(witness_from_quantized)
        .expect("projects");
    assert!(
        dist2(proj_frac, witness_px) <= 0.25,
        "quantized fractional off-frame witness error {} px > 0.25 px",
        dist2(proj_frac, witness_px)
    );
}

#[test]
fn imperfect_rounded_and_shifted_layer_controls_match_independent_checks() {
    // Rounding reference corners to whole pixels matches reference.md (36.5036 and 36.2280 mm).
    let round_q = |q: [[f64; 2]; 4]| q.map(|[x, y]| [x.round(), y.round()]);
    let rounded_land = solve(
        (1920, 1080),
        [960.0, 540.0],
        quad_pairs(round_q(LANDSCAPE_Q)),
    )
    .expect("rounded landscape solves");
    assert!((i64::from(rounded_land.camera.lens_um) - 36_504).abs() <= 1);
    let rounded_port = solve(
        (1080, 1920),
        [540.0, 960.0],
        quad_pairs(round_q(PORTRAIT_Q)),
    )
    .expect("rounded portrait solves");
    assert!((i64::from(rounded_port.camera.lens_um) - 36_228).abs() <= 1);

    // Layer translated left by w/4 (placement_check.py): local centre fails by >1 mm, inverse centre is exact.
    for (size, q, o_px, origin, expected_roll, expected_moved_depth) in [
        (
            (1920, 1080),
            LANDSCAPE_Q,
            LANDSCAPE_O_PX,
            LANDSCAPE_ORIGIN,
            8_000,
            4.898_067,
        ),
        (
            (1080, 1920),
            PORTRAIT_Q,
            PORTRAIT_O_PX,
            PORTRAIT_ORIGIN,
            -8_000,
            8.588_306,
        ),
    ] {
        let w = f64::from(size.0);
        let h = f64::from(size.1);
        let dx = w * 0.25;
        let shifted = shift_pairs(quad_pairs(q), dx, 0.0);

        let wrong_center = solve(size, [w * 0.5, h * 0.5], shifted).expect("wrong center solves");
        assert!((f64::from(wrong_center.camera.lens_um) / 1_000.0 - 36.0).abs() > 1.0);

        let inv_center =
            solve(size, [w * 0.5 + dx, h * 0.5], shifted).expect("inverse center solves");
        assert_eq!(inv_center.camera.lens_um, 36_000);
        assert_eq!(inv_center.camera.tilt_mdeg, 23_000);
        assert_eq!(inv_center.camera.yaw_mdeg, 37_000);
        assert_eq!(inv_center.camera.roll_mdeg, expected_roll);
        assert_eq!(inv_center.camera.center_x_ppm, 750_000);
        assert_eq!(inv_center.camera.center_y_ppm, 500_000);

        // Moving anchor down 10% in the shifted layer preserves plane contact and depth.
        let view = inv_center.camera.view(size).expect("shifted view");
        let moved_layer_px = [o_px[0] + dx, o_px[1] + 0.1 * h];
        let contact = view
            .floor_contact_px(moved_layer_px)
            .expect("shifted contact");
        let plane_height = -dot3(origin, view.basis().normal());
        assert!((contact.depth * plane_height - expected_moved_depth).abs() <= 1e-5);
        assert!(
            dist2(
                view.project_eye_point(contact.eye_point).expect("proj"),
                moved_layer_px
            ) <= 1e-9
        );
    }
}

#[test]
fn refuses_nonfinite_zero_raster_short_coincident_parallel_and_invalid_focal() {
    let valid = quad_pairs(LANDSCAPE_Q);

    assert_eq!(
        solve((0, 1080), [960.0, 540.0], valid),
        Err(PerspectiveError::ZeroRaster)
    );
    assert_eq!(
        solve((1920, 0), [960.0, 540.0], valid),
        Err(PerspectiveError::ZeroRaster)
    );

    assert_eq!(
        solve((1920, 1080), [f64::NAN, 540.0], valid),
        Err(PerspectiveError::NonFiniteInput)
    );
    assert_eq!(
        solve((1920, 1080), [960.0, f64::INFINITY], valid),
        Err(PerspectiveError::NonFiniteInput)
    );
    let mut bad_nan = valid;
    bad_nan[1][0][1][0] = f64::NEG_INFINITY;
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], bad_nan),
        Err(PerspectiveError::NonFiniteInput)
    );
    let mut huge = valid;
    huge[0][0][0][0] = 1e308;
    huge[0][0][1][0] = -1e308;
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], huge),
        Err(PerspectiveError::NonFiniteInput)
    );

    // Segment shorter than 2 px.
    let mut short = valid;
    short[0][0][1] = [short[0][0][0][0] + 1.5, short[0][0][0][1]];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], short),
        Err(PerspectiveError::SegmentTooShort)
    );

    // Coincident / collinear lines in one pair.
    let mut coincident = valid;
    coincident[0] = [
        [[100.0, 800.0], [300.0, 800.0]],
        [[400.0, 800.0], [600.0, 800.0]],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], coincident),
        Err(PerspectiveError::CoincidentLines)
    );
    let mut near_coincident = valid;
    near_coincident[0] = [
        [[100.0, 800.0], [200.0, 800.0]],
        [[100.0, 800.5], [200.0, 801.5]],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], near_coincident),
        Err(PerspectiveError::CoincidentLines)
    );

    // Parallel and sub-0.5-deg pairs.
    let mut parallel = valid;
    parallel[0] = [
        [[0.0, 700.0], [400.0, 700.0]],
        [[0.0, 900.0], [400.0, 900.0]],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], parallel),
        Err(PerspectiveError::ParallelPair)
    );
    let mut nearly_parallel = valid;
    let dy = 400.0 * 0.4_f64.to_radians().tan();
    nearly_parallel[0] = [
        [[0.0, 700.0], [400.0, 700.0]],
        [[0.0, 900.0], [400.0, 900.0 + dy]],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], nearly_parallel),
        Err(PerspectiveError::ParallelPair)
    );

    // Duplicate pair -> v1 == v2 -> f^2 <= 0.
    let dup = [valid[0], valid[0]];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], dup),
        Err(PerspectiveError::InvalidFocalSquare)
    );
}

#[test]
fn refuses_inconsistent_horizon_out_of_range_and_ill_conditioned_geometry() {
    // 1. X-crossing segments in pair 0 put the intersection inside the segment -> crosses horizon.
    let mut crossing = quad_pairs(LANDSCAPE_Q);
    crossing[0] = [
        [LANDSCAPE_Q[0], LANDSCAPE_Q[2]],
        [LANDSCAPE_Q[1], LANDSCAPE_Q[3]],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], crossing),
        Err(PerspectiveError::InconsistentPlane)
    );

    // 2. Near-horizon endpoint (-n . unit_ray < 0.01).
    let shallow_cam = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 36.0,
        tilt_deg: 20.0,
        yaw_deg: 35.0,
        roll_deg: 0.0,
    };
    let (rx, ry, rz) = shallow_cam.basis();
    let base_origin = add3(scale3(ry, -1.0), scale3(rz, -2.5));
    let near_horizon_pt = add3(scale3(ry, -1.0), scale3(rz, -250.0));
    let near_horizon_pt2 = add3(near_horizon_pt, scale3(rx, 40.0));
    let mut near_h = quad_pairs(shallow_cam.floor_quad(base_origin, 0.8, 0.8));
    // Replace one pair's line with a genuine parallel line way out near the horizon (dist > 250).
    near_h[0][1] = [
        shallow_cam.project_eye(near_horizon_pt),
        shallow_cam.project_eye(near_horizon_pt2),
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], near_h),
        Err(PerspectiveError::NearHorizon)
    );

    // 3. Real out-of-range calibration — including values that would round inside valid integer bounds!
    let out_of_range_cases = [
        (9.999_9, 23.0, 35.0, 0.0, [960.0, 540.0]),
        (300.000_4, 23.0, 35.0, 0.0, [960.0, 540.0]),
        (36.0, 85.000_4, 35.0, 0.0, [960.0, 540.0]),
        (36.0, 23.0, 35.0, 0.0, [-8.000_000_4 * 1920.0, 540.0]),
        (36.0, 23.0, 35.0, 0.0, [9.000_000_4 * 1920.0, 540.0]),
    ];
    for (lens_mm, tilt_deg, yaw_deg, roll_deg, center) in out_of_range_cases {
        let cam = SyntheticCamera {
            size: (1920, 1080),
            center,
            lens_mm,
            tilt_deg,
            yaw_deg,
            roll_deg,
        };
        let (_, normal, axis_z) = cam.basis();
        let orig = add3(scale3(normal, -1.0), scale3(axis_z, -1.6));
        let half = if lens_mm > 150.0 { 0.08 } else { 0.45 };
        let pairs = quad_pairs(cam.floor_quad(orig, half, half));
        assert_eq!(
            solve(cam.size, cam.center, pairs),
            Err(PerspectiveError::OutOfRange),
            "expected OutOfRange for lens={lens_mm}, tilt={tilt_deg}, center={center:?}"
        );
    }
}

#[test]
fn enforces_half_pixel_stability_and_invalid_trial_boundaries() {
    let base = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 50.0,
        tilt_deg: 20.0,
        yaw_deg: 35.0,
        roll_deg: 0.0,
    };
    let (_, ry, rz) = base.basis();
    let orig = add3(scale3(ry, -1.0), scale3(rz, -2.8));

    // Just inside both limits (~6.94% focal, ~1.20 deg normal): accepted.
    let stable_pairs = quad_pairs(base.floor_quad(orig, 0.20, 0.20));
    let stable = solve(base.size, base.center, stable_pairs).expect("stable quad passes");
    assert!(stable.lens_sensitivity <= 0.10);
    assert!(stable.normal_sensitivity_deg <= 2.0);

    // Focal-only breach (~10.87% focal > 10%, ~1.87 deg normal < 2 deg): refused.
    let focal_unstable = quad_pairs(base.floor_quad(orig, 0.16, 0.16));
    assert_eq!(
        solve(base.size, base.center, focal_unstable),
        Err(PerspectiveError::IllConditioned)
    );

    // Normal-only breach (~8.67% focal < 10%, ~2.25 deg normal > 2 deg): refused.
    let steep = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 15.0,
        tilt_deg: 65.0,
        yaw_deg: 35.0,
        roll_deg: 0.0,
    };
    let (_, normal, axis_z) = steep.basis();
    let orig_s = add3(scale3(normal, -1.0), scale3(axis_z, -0.5));
    let normal_unstable = quad_pairs(steep.floor_quad(orig_s, 0.125, 0.125));
    assert_eq!(
        solve(steep.size, steep.center, normal_unstable),
        Err(PerspectiveError::IllConditioned)
    );

    // Nominal pair passes >= 0.5 deg and >= 2 px, yet +-0.5 px perturbation fails a trial.
    let mut trial_break = quad_pairs(LANDSCAPE_Q);
    let seg_len = 2.2;
    let p0 = LANDSCAPE_Q[0];
    let p1 = LANDSCAPE_Q[1];
    let dir = [p1[0] - p0[0], p1[1] - p0[1]];
    let full_len = dir[0].hypot(dir[1]);
    trial_break[0][0][1] = [
        p0[0] + dir[0] * (seg_len / full_len),
        p0[1] + dir[1] * (seg_len / full_len),
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], trial_break),
        Err(PerspectiveError::IllConditioned)
    );
}

#[test]
fn solves_negative_tilt_large_roll_and_extreme_off_frame_center() {
    // 1. Negative tilt (camera tilted slightly upward while floor stays visible below horizon).
    let up_cam = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 24.0,
        tilt_deg: -5.0,
        yaw_deg: 28.0,
        roll_deg: -4.0,
    };
    let (_, normal_up, axis_z_up) = up_cam.basis();
    let orig_u = add3(scale3(normal_up, -1.0), scale3(axis_z_up, -3.5));
    let solved_up = solve(
        up_cam.size,
        up_cam.center,
        quad_pairs(up_cam.floor_quad(orig_u, 0.8, 0.8)),
    )
    .expect("negative tilt solves");
    assert_eq!(solved_up.camera.lens_um, 24_000);
    assert_eq!(solved_up.camera.tilt_mdeg, -5_000);
    assert_eq!(solved_up.camera.yaw_mdeg, 28_000);
    assert_eq!(solved_up.camera.roll_mdeg, -4_000);

    // 2. Large roll (180 deg upside-down) is deterministic across all 128 permutations.
    let inv_cam = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 36.0,
        tilt_deg: 23.0,
        yaw_deg: -12.0,
        roll_deg: 180.0,
    };
    let (_, normal_inv, axis_z_inv) = inv_cam.basis();
    let orig_i = add3(scale3(normal_inv, -1.0), scale3(axis_z_inv, -2.6));
    assert_all_128_permutations_match(
        inv_cam.size,
        inv_cam.center,
        quad_pairs(inv_cam.floor_quad(orig_i, 0.7, 0.7)),
        MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 23_000,
            yaw_mdeg: -12_000,
            roll_mdeg: 180_000,
            center_x_ppm: CENTER_DEFAULT_PPM,
            center_y_ppm: CENTER_DEFAULT_PPM,
        },
    );

    // 3. Extreme valid off-frame optical centre (-8.0 * width) keeps full conditioning accuracy.
    let extreme_shift = -8.5 * 1920.0;
    let extreme_pairs = shift_pairs(quad_pairs(LANDSCAPE_Q), extreme_shift, 0.0);
    let extreme_solved = solve((1920, 1080), [960.0 + extreme_shift, 540.0], extreme_pairs)
        .expect("extreme off-frame center solves");
    assert_eq!(extreme_solved.camera.lens_um, 36_000);
    assert_eq!(extreme_solved.camera.tilt_mdeg, 23_000);
    assert_eq!(extreme_solved.camera.yaw_mdeg, 37_000);
    assert_eq!(extreme_solved.camera.roll_mdeg, 8_000);
    assert_eq!(extreme_solved.camera.center_x_ppm, -8_000_000);
}

#[test]
fn rejects_mixed_floor_ceiling_and_acute_or_centered_vanishing_points() {
    // 1. Floor pair + ceiling pair share identical vanishing points yet lie on opposite sides of horizon.
    let up_cam = SyntheticCamera {
        size: (1920, 1080),
        center: [960.0, 540.0],
        lens_mm: 24.0,
        tilt_deg: -5.0,
        yaw_deg: 28.0,
        roll_deg: -4.0,
    };
    let (_, normal_up, axis_z_up) = up_cam.basis();
    let orig_u = add3(scale3(normal_up, -1.0), scale3(axis_z_up, -3.5));
    let floor_pairs = quad_pairs(up_cam.floor_quad(orig_u, 0.8, 0.8));
    let ceil_orig = add3(scale3(normal_up, 1.0), scale3(axis_z_up, -3.5));
    let ceil_pairs = quad_pairs(up_cam.floor_quad(ceil_orig, 0.8, 0.8));
    let mixed = [floor_pairs[0], ceil_pairs[1]];
    assert_eq!(
        solve(up_cam.size, up_cam.center, mixed),
        Err(PerspectiveError::InconsistentPlane)
    );

    // 2. Distinct vanishing points with acute angle (v1 . v2 > 0) and v1 == center -> InvalidFocalSquare.
    let ray_seg = |vp: [f64; 2], p: [f64; 2], frac: f64| -> [[f64; 2]; 2] {
        [
            p,
            [p[0] + frac * (vp[0] - p[0]), p[1] + frac * (vp[1] - p[1])],
        ]
    };
    let vp1 = [1_600.0, 200.0];
    let vp2 = [1_900.0, 260.0];
    let acute_vps = [
        [
            ray_seg(vp1, [400.0, 900.0], 0.3),
            ray_seg(vp1, [700.0, 950.0], 0.3),
        ],
        [
            ray_seg(vp2, [450.0, 880.0], 0.3),
            ray_seg(vp2, [800.0, 960.0], 0.3),
        ],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], acute_vps),
        Err(PerspectiveError::InvalidFocalSquare)
    );
    let center_vp = [
        [
            ray_seg([960.0, 540.0], [400.0, 900.0], 0.3),
            ray_seg([960.0, 540.0], [700.0, 950.0], 0.3),
        ],
        acute_vps[1],
    ];
    assert_eq!(
        solve((1920, 1080), [960.0, 540.0], center_vp),
        Err(PerspectiveError::InvalidFocalSquare)
    );
}
