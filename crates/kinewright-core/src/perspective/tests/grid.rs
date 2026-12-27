//! Floor grid density, extent, and lattice position against literal references.

use super::{REF_LANDSCAPE, REF_PORTRAIT, dist2};
use crate::perspective::{
    CENTER_DEFAULT_PPM, DEFAULT_GRID_TARGET_CELLS, FloorGrid, GridAxis, GridSegment, MatchedCamera,
    vec::{cross3, dot3, scale3},
};

const NEGATIVE_YAW_SIZE: (u32, u32) = (3840, 2160);
const NEGATIVE_YAW: MatchedCamera = MatchedCamera {
    lens_um: 35_955,
    tilt_mdeg: 23_049,
    yaw_mdeg: -3_000,
    roll_mdeg: 8_049,
    center_x_ppm: CENTER_DEFAULT_PPM,
    center_y_ppm: CENTER_DEFAULT_PPM,
};
const NEGATIVE_YAW_QUAD: [[f64; 2]; 4] = [
    [454.596_721_518_033_06, 2_124.491_722_794_894],
    [3_542.149_847_610_044, 1_793.420_290_178_767_6],
    [2_767.068_669_308_360_8, 795.156_701_467_617_7],
    [1_128.700_756_435_827_8, 997.089_793_278_751_9],
];

/// `f = 1620 px` centred on `(960, 540)`, looking along the floor.
const LEVEL: MatchedCamera = MatchedCamera {
    lens_um: 36_000,
    tilt_mdeg: 0,
    yaw_mdeg: 0,
    roll_mdeg: 0,
    center_x_ppm: CENTER_DEFAULT_PPM,
    center_y_ppm: CENTER_DEFAULT_PPM,
};

fn edge_side(from: [f64; 2], to: [f64; 2], point: [f64; 2]) -> f64 {
    (to[0] - from[0]) * (point[1] - from[1]) - (to[1] - from[1]) * (point[0] - from[0])
}

/// Length in pixels of `segment` inside the convex `quad`, for either winding.
fn length_inside(quad: [[f64; 2]; 4], segment: [[f64; 2]; 2]) -> f64 {
    let winding = edge_side(quad[0], quad[1], quad[2]).signum();
    let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
    for i in 0..4 {
        let from = quad[i];
        let to = quad[(i + 1) % 4];
        let start = winding * edge_side(from, to, segment[0]);
        let end = winding * edge_side(from, to, segment[1]);
        if start <= 0.0 && end <= 0.0 {
            return 0.0;
        }
        let crossing = start / (start - end);
        if start < 0.0 {
            enter = enter.max(crossing);
        } else if end < 0.0 {
            leave = leave.min(crossing);
        }
    }
    (leave - enter).max(0.0) * dist2(segment[0], segment[1])
}

fn lines_through(grid: &FloorGrid, quad: [[f64; 2]; 4], axis: GridAxis) -> usize {
    grid.segments
        .iter()
        .filter(|seg| seg.axis == axis && length_inside(quad, seg.endpoints()) > 1.0)
        .count()
}

fn line(grid: &FloorGrid, axis: GridAxis, index: i32) -> [[f64; 2]; 2] {
    grid.segments
        .iter()
        .find(|seg| seg.axis == axis && seg.index == index)
        .expect("lattice line is visible")
        .endpoints()
}

#[test]
fn grid_lines_of_both_axes_cross_each_measured_tabletop() {
    let cases = [
        (
            "landscape",
            REF_LANDSCAPE.camera,
            REF_LANDSCAPE.size,
            REF_LANDSCAPE.q,
        ),
        (
            "portrait",
            REF_PORTRAIT.camera,
            REF_PORTRAIT.size,
            REF_PORTRAIT.q,
        ),
        (
            "negative yaw",
            NEGATIVE_YAW,
            NEGATIVE_YAW_SIZE,
            NEGATIVE_YAW_QUAD,
        ),
    ];
    let counts = cases.map(|(name, camera, size, quad)| {
        let grid = camera.view(size).expect("valid view").floor_grid();
        let x = lines_through(&grid, quad, GridAxis::X);
        let z = lines_through(&grid, quad, GridAxis::Z);
        println!(
            "{name}: spacing {}, {} segments, {x} X and {z} Z lines through the quad",
            grid.spacing,
            grid.segments.len()
        );
        (name, x, z, grid.segments.len())
    });
    let limit = usize::try_from(2 * (DEFAULT_GRID_TARGET_CELLS + 1)).expect("small limit");
    for (name, x, z, total) in counts {
        assert!(
            x >= 1 && z >= 1 && x + z >= 3,
            "{name}: {x} X and {z} Z lines through the tabletop, all: {counts:?}"
        );
        assert!(total <= limit, "{name}: {total} segments exceed {limit}");
    }
}

#[test]
fn level_grid_lines_land_on_hand_calculated_pixels() {
    let grid = LEVEL.view((1920, 1080)).expect("level view").floor_grid();
    assert!((grid.spacing - 1.0).abs() <= f64::EPSILON);

    // Room (1, 0, -4) is (1, -1, -4) from the eye: 960 + 1620/4, 540 + 1620/4.
    let lattice_point = [1_365.0, 945.0];
    let across = line(&grid, GridAxis::X, -4);
    assert!(dist2(across[0], [0.0, 945.0]) <= 1e-9, "{across:?}");
    assert!(dist2(across[1], [1_920.0, 945.0]) <= 1e-9, "{across:?}");

    // The floor enters the frame at depth 3 and the grid ends four times as deep, at 12.
    let along = line(&grid, GridAxis::Z, 1);
    assert!(dist2(along[0], [1_095.0, 675.0]) <= 1e-9, "{along:?}");
    assert!(dist2(along[1], [1_500.0, 1_080.0]) <= 1e-9, "{along:?}");
    let area = edge_side(along[0], along[1], lattice_point).abs();
    assert!(area / dist2(along[0], along[1]) <= 1e-9);
}

#[test]
fn grid_endpoints_backproject_to_their_lattice_line() {
    for case in [&REF_LANDSCAPE, &REF_PORTRAIT] {
        let grid = case
            .camera
            .view(case.size)
            .expect("valid view")
            .floor_grid();
        assert!(!grid.segments.is_empty());
        // Reference axes and focal length only: `a` is room +X and `b` is room -Z.
        let normal = cross3(case.a, case.b);
        let focal = f64::from(case.size.1) * 1.5;
        for seg in &grid.segments {
            for pixel in seg.endpoints() {
                let ray = [
                    (pixel[0] - f64::from(case.size.0) / 2.0) / focal,
                    (f64::from(case.size.1) / 2.0 - pixel[1]) / focal,
                    -1.0,
                ];
                let hit = scale3(ray, -1.0 / dot3(normal, ray));
                let across = match seg.axis {
                    GridAxis::X => -dot3(hit, case.b),
                    GridAxis::Z => dot3(hit, case.a),
                };
                let expected = f64::from(seg.index) * grid.spacing;
                assert!(
                    (across - expected).abs() <= 1e-9,
                    "{:?} {} backprojects to {across}, not {expected}",
                    seg.axis,
                    seg.index
                );
            }
        }
    }
}

#[test]
fn steep_grid_covers_the_frame_when_the_whole_view_is_floor() {
    let steep = MatchedCamera {
        tilt_mdeg: 80_000,
        yaw_mdeg: 15_000,
        ..LEVEL
    };
    let grid = steep.view((1920, 1080)).expect("steep view").floor_grid();
    let ends: Vec<_> = grid
        .segments
        .iter()
        .flat_map(GridSegment::endpoints)
        .collect();
    for (side, axis, edge) in [
        ("left", 0, 0.0),
        ("right", 0, 1_920.0),
        ("top", 1, 0.0),
        ("bottom", 1, 1_080.0),
    ] {
        assert!(
            ends.iter().any(|end| (end[axis] - edge).abs() <= 1e-6),
            "no grid line reaches the {side} edge"
        );
    }
}

/// Largest distance in pixels from a `base` endpoint to the same floor line in `other`.
pub(super) fn grid_shift_px(base: &FloorGrid, other: &FloorGrid) -> f64 {
    let coordinate = |grid: &FloorGrid, index: i32| f64::from(index) * grid.spacing;
    let mut shift = 0.0_f64;
    for seg in &base.segments {
        let same = other.segments.iter().find(|candidate| {
            candidate.axis == seg.axis
                && (coordinate(other, candidate.index) - coordinate(base, seg.index)).abs() <= 1e-12
        });
        if let Some(moved) = same {
            let length = dist2(moved.start, moved.end);
            for point in seg.endpoints() {
                shift = shift.max(edge_side(moved.start, moved.end, point).abs() / length);
            }
        }
    }
    shift
}
