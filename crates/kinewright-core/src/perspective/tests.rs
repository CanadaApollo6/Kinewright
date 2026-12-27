//! Independent numeric tests for `kinewright_core::perspective`.
//!
//! All numeric references are embedded literals from independent calculations
//! (zero runtime dependency on workspace/ignored files).

use super::{
    CENTER_DEFAULT_PPM, ContactMiss, DEFAULT_GRID_TARGET_CELLS, DEFAULT_NEAR_PLANE, GridAxis,
    MatchedCamera, PerspectiveError, ReconstructedView, RoomBasis,
    vec::{add3, cross3, dot3, norm3, scale3, sub3},
};

mod grid;
use grid::grid_shift_px;

struct ReferenceCase {
    size: (u32, u32),
    camera: MatchedCamera,
    a: [f64; 3],
    b: [f64; 3],
    origin: [f64; 3],
    q: [[f64; 2]; 4],
    vanishing: [[f64; 2]; 2],
    o_px: [f64; 2],
    witness_px: [f64; 2],
    moved_depth: f64,
    fixed_plane_miss: f64,
}

const REF_LANDSCAPE: ReferenceCase = ReferenceCase {
    size: (1920, 1080),
    camera: MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 23_000,
        yaw_mdeg: 37_000,
        roll_mdeg: 8_000,
        center_x_ppm: CENTER_DEFAULT_PPM,
        center_y_ppm: CENTER_DEFAULT_PPM,
    },
    a: [
        0.758_136_986_865_923_5,
        0.344_008_000_768_477_8,
        -0.553_973_649_692_053_2,
    ],
    b: [
        -0.639_387_410_993_507_4,
        0.225_258_424_896_061_85,
        -0.735_147_863_137_998_3,
    ],
    origin: [0.492_297_230_779_284_4, -0.556_905_231_226_146_8, -5.5],
    q: [
        [1_077.068_254_091_516_3, 957.306_746_884_129_7],
        [1_508.542_926_367_989, 664.866_055_424_571_3],
        [1_122.826_179_656_882_5, 542.452_009_254_494_8],
        [716.959_696_322_732_4, 741.697_814_753_217_6],
    ],
    vanishing: [
        [3_177.040_322_054_174_3, -465.991_822_092_487_7],
        [-448.978_598_384_424_9, 43.611_903_632_617_27],
    ],
    o_px: [1_105.003_911_611_352_8, 704.033_904_470_246_9],
    witness_px: [1_153.374_318_881_767_3, 629.302_219_909_385],
    moved_depth: 4.898_067,
    fixed_plane_miss: 0.334_234,
};

const REF_PORTRAIT: ReferenceCase = ReferenceCase {
    size: (1080, 1920),
    camera: MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 23_000,
        yaw_mdeg: 37_000,
        roll_mdeg: -8_000,
        center_x_ppm: CENTER_DEFAULT_PPM,
        center_y_ppm: CENTER_DEFAULT_PPM,
    },
    a: [
        0.823_589_501_460_02,
        0.121_710_839_828_267_34,
        -0.553_973_649_692_053_2,
    ],
    b: [
        -0.552_528_990_439_377_3,
        0.392_771_350_848_910_13,
        -0.735_147_863_137_998_3,
    ],
    origin: [0.319_722_585_588_803_23, -0.671_027_174_013_400_5, -9.75],
    q: [
        [537.775_873_002_101_5, 1_346.805_331_730_025_5],
        [1_030.015_252_854_129_8, 1_229.653_863_001_878],
        [709.674_484_402_455_6, 1_011.430_597_058_442_9],
        [247.507_458_312_870_82, 1_088.328_854_107_273_4],
    ],
    vanishing: [
        [4_821.679_761_344_943_5, 327.249_292_632_847_2],
        [-1_624.576_097_212_566_8, -578.712_886_434_006_1],
    ],
    o_px: [634.441_132_973_923_5, 1_158.211_103_708_573_8],
    witness_px: [707.367_242_730_416_1, 1_104.406_223_213_727_8],
    moved_depth: 8.588_306,
    fixed_plane_miss: 0.592_505,
};

fn quad_pairs(q: [[f64; 2]; 4]) -> [[[[f64; 2]; 2]; 2]; 2] {
    [[[q[0], q[1]], [q[2], q[3]]], [[q[1], q[2]], [q[3], q[0]]]]
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn segment_dev_from_vanishing(
    view: &ReconstructedView,
    seg: [[f64; 2]; 2],
    dir_eye: [f64; 3],
) -> f64 {
    let vp = view
        .vanishing_homogeneous_px(dir_eye)
        .expect("finite direction");
    let mid = [
        f64::midpoint(seg[0][0], seg[1][0]),
        f64::midpoint(seg[0][1], seg[1][1]),
    ];
    let dx = vp[0] - vp[2] * mid[0];
    let dy = vp[1] - vp[2] * mid[1];
    let len = dx.hypot(dy);
    assert!(len > 1e-12, "vanishing direction degenerate");
    let ux = dx / len;
    let uy = dy / len;
    let hx = 0.5 * (seg[1][0] - seg[0][0]);
    let hy = 0.5 * (seg[1][1] - seg[0][1]);
    (hx * uy - hy * ux).abs()
}

#[test]
fn basis_matches_reference_axes_and_is_right_handed_orthonormal() {
    for case in [&REF_LANDSCAPE, &REF_PORTRAIT] {
        let basis = case.camera.room_basis().expect("valid camera basis");
        assert!((norm3(basis.x) - 1.0).abs() <= 1e-12);
        assert!((norm3(basis.y) - 1.0).abs() <= 1e-12);
        assert!((norm3(basis.z) - 1.0).abs() <= 1e-12);
        assert!(dot3(basis.x, basis.y).abs() <= 1e-12);
        assert!(dot3(basis.y, basis.z).abs() <= 1e-12);
        assert!(dot3(basis.z, basis.x).abs() <= 1e-12);
        assert!(norm3(sub3(cross3(basis.x, basis.y), basis.z)) <= 1e-12);

        // In reference.md, `a` is room +X and `b` is receding room -Z.
        assert!(norm3(sub3(basis.x, case.a)) <= 1e-12);
        assert!(norm3(add3(basis.z, case.b)) <= 1e-12);
        assert!(norm3(sub3(basis.normal(), cross3(case.a, case.b))) <= 1e-12);

        let sample = [1.25, -0.75, 2.5];
        let round_trip = basis.eye_to_room(basis.room_to_eye(sample));
        assert!(norm3(sub3(round_trip, sample)) <= 1e-12);
    }
}

#[test]
fn view_projects_known_camera_space_points_and_vanishing_points() {
    for case in [&REF_LANDSCAPE, &REF_PORTRAIT] {
        let view = case.camera.view(case.size).expect("valid view");
        let o_proj = view
            .project_eye_point(case.origin)
            .expect("origin in front");
        assert!(dist2(o_proj, case.o_px) <= 1e-9);

        let p_witness = add3(add3(case.origin, scale3(case.a, 0.5)), scale3(case.b, 0.25));
        let w_proj = view.project_eye_point(p_witness).expect("witness in front");
        assert!(dist2(w_proj, case.witness_px) <= 1e-9);

        let basis = view.basis();
        let vp_x = view.vanishing_point_px(basis.x).expect("finite vp x");
        let vp_z = view.vanishing_point_px(basis.z).expect("finite vp z");
        assert!(dist2(vp_x, case.vanishing[0]) <= 1e-8);
        assert!(dist2(vp_z, case.vanishing[1]) <= 1e-8);

        // Points behind camera or non-finite return None.
        assert!(view.project_eye_point([0.0, 0.0, 0.0]).is_none());
        assert!(view.project_eye_point([0.0, 0.0, 1.0]).is_none());
        assert!(view.project_eye_point([f64::NAN, 0.0, -5.0]).is_none());
    }
}

#[test]
fn floor_contact_preserves_plane_after_moving_and_handles_off_center_and_misses() {
    for case in [&REF_LANDSCAPE, &REF_PORTRAIT] {
        let view = case.camera.view(case.size).expect("valid view");
        let n = view.basis().normal();
        let plane_height = -dot3(case.origin, n);

        // Move anchor down by 10% of raster height (placement_check.py control).
        let h = f64::from(case.size.1);
        let moved_px = [case.o_px[0], case.o_px[1] + 0.1 * h];
        let contact = view
            .floor_contact_px(moved_px)
            .expect("moved anchor hits floor");
        assert!(contact.eye_point[2] < 0.0);
        assert!((dot3(contact.eye_point, n) + 1.0).abs() <= 1e-12);
        let reconstructed = view.eye_point_for_floor(contact.room_xz);
        assert!(norm3(sub3(reconstructed, contact.eye_point)) <= 1e-12);

        let reproj = view.project_eye_point(contact.eye_point).expect("projects");
        assert!(dist2(reproj, moved_px) <= 1e-9);

        let world_depth = contact.depth * plane_height;
        assert!((world_depth - case.moved_depth).abs() <= 1e-5);

        // Verify fixed-depth placement would indeed miss the plane by the reference amount.
        let ray = view.ray_for_pixel(moved_px).expect("finite ray");
        let fixed_eye = scale3(ray, -case.origin[2]);
        let fixed_miss = (dot3(fixed_eye, n) - dot3(case.origin, n)).abs();
        assert!((fixed_miss - case.fixed_plane_miss).abs() <= 1e-5);
        assert!(fixed_miss > 0.3);

        // Basis-point anchor helper agrees with pixel contact.
        let bp_contact = view
            .floor_contact_basis_points(5_000, 6_000)
            .expect("center-below basis points hit floor");
        let bp_px = view.pixel_for_basis_points(5_000, 6_000);
        let bp_reproj = view
            .project_eye_point(bp_contact.eye_point)
            .expect("projects");
        assert!(dist2(bp_reproj, bp_px) <= 1e-9);
    }

    // Off-frame optical centre contact stays on plane and re-projects cleanly.
    let off_cam = MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 23_000,
        yaw_mdeg: 37_000,
        roll_mdeg: 8_000,
        center_x_ppm: -500_000,
        center_y_ppm: 400_000,
    };
    let off_view = off_cam.view((1080, 1920)).expect("valid off-frame view");
    let hit = off_view
        .floor_contact_px([540.0, 1400.0])
        .expect("off-frame hit");
    assert!((dot3(hit.eye_point, off_view.basis().normal()) + 1.0).abs() <= 1e-12);
    assert!(
        dist2(
            off_view.project_eye_point(hit.eye_point).expect("proj"),
            [540.0, 1400.0]
        ) <= 1e-9
    );

    // Typed misses: above horizon, too distant near horizon, and non-finite.
    let level_cam = MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 0,
        yaw_mdeg: 0,
        roll_mdeg: 0,
        center_x_ppm: CENTER_DEFAULT_PPM,
        center_y_ppm: CENTER_DEFAULT_PPM,
    };
    let level_view = level_cam.view((1920, 1080)).expect("level view");
    assert_eq!(
        level_view.floor_contact_px([960.0, 200.0]),
        Err(ContactMiss::BehindCamera)
    );
    assert_eq!(
        level_view.floor_contact_px([960.0, 540.0]),
        Err(ContactMiss::BehindCamera)
    );
    // 1 px below horizon on f = 1620 px -> distance ~1620 camera heights > 100.
    assert_eq!(
        level_view.floor_contact_px([960.0, 541.0]),
        Err(ContactMiss::TooDistant)
    );
    assert_eq!(
        level_view.floor_contact_px([f64::NAN, 800.0]),
        Err(ContactMiss::NonFiniteAnchor)
    );
}

#[test]
fn quantized_line_error_and_clipped_grid_follow_stored_camera_without_refitting() {
    for case in [&REF_LANDSCAPE, &REF_PORTRAIT] {
        let view = case.camera.view(case.size).expect("valid view");
        let pairs = quad_pairs(case.q);
        let err = view.line_error_px(pairs).expect("exact error");
        assert!(
            err <= 1e-7,
            "expected ~0 residual on exact reference, got {err}"
        );

        // Perturb stored tilt by +1 deg: residual and grid must both move significantly.
        let perturbed_cam = MatchedCamera {
            tilt_mdeg: case.camera.tilt_mdeg + 1_000,
            ..case.camera
        };
        let perturbed_view = perturbed_cam.view(case.size).expect("perturbed view");
        let perturbed_err = perturbed_view.line_error_px(pairs).expect("perturbed err");
        assert!(
            perturbed_err > 1.0,
            "1 deg perturbation must increase residual, got {perturbed_err}"
        );

        let grid = view.floor_grid();
        let grid_again = view.floor_grid();
        assert_eq!(grid, grid_again, "grid must be deterministic");
        assert!(grid.spacing > 0.0 && grid.spacing.is_finite());
        assert!(
            !grid.segments.is_empty(),
            "visible floor must emit grid segments"
        );
        assert!(
            grid.segments.len()
                <= usize::try_from(2 * (DEFAULT_GRID_TARGET_CELLS + 2)).unwrap_or(44),
            "grid must stay bounded, got {}",
            grid.segments.len()
        );

        let w = f64::from(case.size.0);
        let h = f64::from(case.size.1);
        let basis = view.basis();
        let mut saw_x = false;
        let mut saw_z = false;
        for seg in &grid.segments {
            for pt in [seg.start, seg.end] {
                assert!(pt[0].is_finite() && pt[1].is_finite());
                assert!((0.0..=w).contains(&pt[0]), "x out of raster: {}", pt[0]);
                assert!((0.0..=h).contains(&pt[1]), "y out of raster: {}", pt[1]);
            }
            assert!(
                dist2(seg.start, seg.end) > 1e-6,
                "non-degenerate grid segment"
            );
            let dir = match seg.axis {
                GridAxis::X => {
                    saw_x = true;
                    basis.x
                }
                GridAxis::Z => {
                    saw_z = true;
                    basis.z
                }
            };
            let dev = segment_dev_from_vanishing(&view, seg.endpoints(), dir);
            assert!(
                dev <= 1e-9,
                "grid segment must converge to reconstructed VP, dev={dev}"
            );
        }
        assert!(
            saw_x && saw_z,
            "grid should include both room X and room Z lines"
        );

        let shift = grid_shift_px(&grid, &perturbed_view.floor_grid());
        assert!(shift > 1.0, "1 deg tilt moves the grid by {shift} px");
    }
}

#[test]
fn clipped_grid_handles_zero_yaw_sky_view_extreme_regimes_and_near_plane_clipping() {
    // Zero-yaw camera (infinite VP along room X) must still measure residual and draw clipped grid.
    let zero_yaw = MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 20_000,
        yaw_mdeg: 0,
        roll_mdeg: 0,
        center_x_ppm: CENTER_DEFAULT_PPM,
        center_y_ppm: CENTER_DEFAULT_PPM,
    };
    let zy_view = zero_yaw.view((1920, 1080)).expect("zero-yaw view");
    assert!(zy_view.vanishing_point_px(zy_view.basis().x).is_none());
    assert!(
        zy_view
            .vanishing_homogeneous_px(zy_view.basis().x)
            .is_some()
    );
    assert!(!zy_view.floor_grid().segments.is_empty());

    // Extreme focal lengths, tilts, and off-frame optical centres stay bounded and inside raster.
    let regimes = [
        (10_000, 23_000, 0, 0, 500_000, 500_000),
        (300_000, 23_000, 0, 0, 500_000, 500_000),
        (36_000, 80_000, 15_000, 0, 500_000, 500_000),
        (36_000, -5_000, 0, 0, 500_000, 500_000),
        (36_000, -17_500, 0, 0, 500_000, 500_000),
        (36_000, 23_000, 37_000, 8_000, 750_000, 500_000),
        (36_000, 23_000, 37_000, 8_000, -500_000, 500_000),
    ];
    for (lens_um, tilt_mdeg, yaw_mdeg, roll_mdeg, center_x_ppm, center_y_ppm) in regimes {
        let cam = MatchedCamera {
            lens_um,
            tilt_mdeg,
            yaw_mdeg,
            roll_mdeg,
            center_x_ppm,
            center_y_ppm,
        };
        let view = cam.view((1920, 1080)).expect("valid regime view");
        let grid = view.floor_grid();
        assert!(!grid.segments.is_empty());
        assert!(
            grid.segments.len()
                <= usize::try_from(2 * (DEFAULT_GRID_TARGET_CELLS + 2)).unwrap_or(44)
        );
        for seg in &grid.segments {
            for pt in seg.endpoints() {
                assert!(pt[0].is_finite() && pt[1].is_finite());
                assert!((0.0..=1920.0).contains(&pt[0]));
                assert!((0.0..=1080.0).contains(&pt[1]));
            }
        }
    }

    // Floor completely outside frustum produces an empty grid cleanly.
    let sky_cam = MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: -40_000,
        yaw_mdeg: 0,
        roll_mdeg: 0,
        center_x_ppm: CENTER_DEFAULT_PPM,
        center_y_ppm: CENTER_DEFAULT_PPM,
    };
    let sky_view = sky_cam.view((1920, 1080)).expect("sky view");
    assert!(sky_view.floor_grid().segments.is_empty());

    // Segments crossing the near plane clip cleanly without NaN.
    let clipped = zy_view
        .clip_segment_eye([0.0, 0.0, 2.0], [0.0, 0.0, -5.0], DEFAULT_NEAR_PLANE)
        .expect("ray along optical axis crosses center");
    assert!(dist2(clipped[0], [960.0, 540.0]) <= 1e-9);
    assert!(dist2(clipped[1], [960.0, 540.0]) <= 1e-9);
    let oblique = zy_view
        .clip_segment_eye([-0.5, -0.5, 1.0], [0.5, -0.5, -5.0], DEFAULT_NEAR_PLANE)
        .expect("oblique segment crosses near plane inside frustum");
    for pt in oblique {
        assert!((0.0..=1920.0).contains(&pt[0]) && (0.0..=1080.0).contains(&pt[1]));
    }

    // Here the near plane cuts first, a quarter of the way along at (-0.25, -0.5, -2).
    let near_cut = zy_view
        .clip_segment_eye([-0.5, -0.5, -1.0], [0.5, -0.5, -5.0], 2.0)
        .expect("segment crosses the near plane inside the frame");
    assert!(dist2(near_cut[0], [757.5, 945.0]) <= 1e-9, "{near_cut:?}");
    assert!(dist2(near_cut[1], [1_122.0, 702.0]) <= 1e-9, "{near_cut:?}");
}

#[test]
fn view_rejects_zero_raster_and_invalid_camera() {
    assert_eq!(
        ReconstructedView::new(REF_LANDSCAPE.camera, (0, 1080)),
        Err(PerspectiveError::ZeroRaster)
    );
    assert_eq!(
        ReconstructedView::new(REF_LANDSCAPE.camera, (1920, 0)),
        Err(PerspectiveError::ZeroRaster)
    );
    let bad = MatchedCamera {
        lens_um: 9_999,
        ..REF_LANDSCAPE.camera
    };
    assert_eq!(
        ReconstructedView::new(bad, (1920, 1080)),
        Err(PerspectiveError::InvalidCamera)
    );
    assert_eq!(
        RoomBasis::from_camera(bad),
        Err(PerspectiveError::InvalidCamera)
    );
}

#[test]
fn wrong_focal_roll_and_yaw_diverge_on_residual_grid_and_witness() {
    let view = REF_LANDSCAPE.camera.view(REF_LANDSCAPE.size).expect("view");
    let pairs = quad_pairs(REF_LANDSCAPE.q);
    let base_grid = view.floor_grid();
    let base_err = view.line_error_px(pairs).expect("base err");
    assert!(base_err <= 1e-7);

    let wrong_variants = [
        MatchedCamera {
            lens_um: REF_LANDSCAPE.camera.lens_um + 4_000,
            ..REF_LANDSCAPE.camera
        },
        MatchedCamera {
            roll_mdeg: REF_LANDSCAPE.camera.roll_mdeg + 2_000,
            ..REF_LANDSCAPE.camera
        },
        MatchedCamera {
            yaw_mdeg: REF_LANDSCAPE.camera.yaw_mdeg + 2_000,
            ..REF_LANDSCAPE.camera
        },
    ];
    for wrong in wrong_variants {
        let wrong_view = wrong.view(REF_LANDSCAPE.size).expect("wrong view");
        let err = wrong_view.line_error_px(pairs).expect("wrong err");
        assert!(err > 1.0, "wrong camera must raise residual, got {err}");
        let shift = grid_shift_px(&base_grid, &wrong_view.floor_grid());
        assert!(shift > 1.0, "{wrong:?} moves the grid by {shift} px");

        let basis = wrong_view.basis();
        let witness_eye = add3(
            add3(REF_LANDSCAPE.origin, scale3(basis.x, 0.5)),
            scale3(basis.z, -0.25),
        );
        let projected = wrong_view.project_eye_point(witness_eye).expect("projects");
        assert!(dist2(projected, REF_LANDSCAPE.witness_px) > 1.0);
    }

    // Projection params agree with `project_eye_point`.
    let [sx, sy, tx, ty] = view.projection_params();
    let p = REF_LANDSCAPE.origin;
    let ndc_x = p[0] * sx / (-p[2]) + tx;
    let ndc_y = p[1] * sy / (-p[2]) + ty;
    let px = [
        f64::midpoint(ndc_x, 1.0) * f64::from(REF_LANDSCAPE.size.0),
        (1.0 - ndc_y) * 0.5 * f64::from(REF_LANDSCAPE.size.1),
    ];
    assert!(dist2(px, REF_LANDSCAPE.o_px) <= 1e-9);

    // Contact TooClose miss and invalid grid / line_error options.
    assert_eq!(
        view.floor_contact_px_with_bounds(REF_LANDSCAPE.o_px, 5.0, 100.0),
        Err(ContactMiss::TooClose)
    );
    let mut nan_pairs = pairs;
    nan_pairs[0][0][0][0] = f64::NAN;
    assert_eq!(
        view.line_error_px(nan_pairs),
        Err(PerspectiveError::NonFiniteInput)
    );
    assert_eq!(
        view.floor_grid_with(super::GridOptions {
            near: 0.0,
            ..super::GridOptions::default()
        }),
        Err(PerspectiveError::OutOfRange)
    );
    assert_eq!(
        view.floor_grid_with(super::GridOptions {
            target_cells: 65,
            ..super::GridOptions::default()
        }),
        Err(PerspectiveError::OutOfRange)
    );
}

#[test]
fn matched_camera_is_valid_boundaries_and_strict_serde() {
    let min_cam = MatchedCamera {
        lens_um: 10_000,
        tilt_mdeg: -85_000,
        yaw_mdeg: -45_000,
        roll_mdeg: -180_000,
        center_x_ppm: -8_000_000,
        center_y_ppm: -8_000_000,
    };
    let max_cam = MatchedCamera {
        lens_um: 300_000,
        tilt_mdeg: 85_000,
        yaw_mdeg: 45_000,
        roll_mdeg: 180_000,
        center_x_ppm: 9_000_000,
        center_y_ppm: 9_000_000,
    };
    assert!(min_cam.is_valid());
    assert!(max_cam.is_valid());

    let invalid = [
        MatchedCamera {
            lens_um: 9_999,
            ..min_cam
        },
        MatchedCamera {
            lens_um: 300_001,
            ..max_cam
        },
        MatchedCamera {
            tilt_mdeg: -85_001,
            ..min_cam
        },
        MatchedCamera {
            tilt_mdeg: 85_001,
            ..max_cam
        },
        MatchedCamera {
            yaw_mdeg: -45_001,
            ..min_cam
        },
        MatchedCamera {
            yaw_mdeg: 45_001,
            ..max_cam
        },
        MatchedCamera {
            roll_mdeg: -180_001,
            ..min_cam
        },
        MatchedCamera {
            roll_mdeg: 180_001,
            ..max_cam
        },
        MatchedCamera {
            center_x_ppm: -8_000_001,
            ..min_cam
        },
        MatchedCamera {
            center_x_ppm: 9_000_001,
            ..max_cam
        },
        MatchedCamera {
            center_y_ppm: -8_000_001,
            ..min_cam
        },
        MatchedCamera {
            center_y_ppm: 9_000_001,
            ..max_cam
        },
    ];
    for cam in invalid {
        assert!(!cam.is_valid(), "expected invalid camera: {cam:?}");
    }

    let encoded = serde_json::to_string(&REF_LANDSCAPE.camera).expect("serialize");
    let decoded: MatchedCamera = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded, REF_LANDSCAPE.camera);
    let with_extra = format!("{},\"extra\":1}}", &encoded[..encoded.len() - 1]);
    assert!(serde_json::from_str::<MatchedCamera>(&with_extra).is_err());
}
