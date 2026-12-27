//! Reconstructed pinhole view, room basis, floor contact, residual, and bounded clipped grid.

use super::{
    CENTER_PPM_SCALE, DEFAULT_GRID_TARGET_CELLS, DEFAULT_NEAR_PLANE, MAX_CONTACT_DISTANCE,
    MatchedCamera, POSITION_BASIS_POINTS_SCALE, PerspectiveError, SENSOR_HEIGHT_MM,
    vec::{
        add3, ceil_to_i32, dot3, floor_to_i32, i64_to_f64, is_finite2, is_finite3, neg3, norm3,
        scale3, sub3,
    },
};

const MIN_GRID_SEGMENT_PX: f64 = 1e-6;
/// Grid depth as a multiple of the nearest visible floor depth. Four reaches three quarters of the
/// way to the horizon in the picture. More depth widens the cells past a marked tabletop.
const GRID_FAR_DEPTH_MULTIPLIER: f64 = 4.0;

/// Right-handed orthonormal room basis expressed in camera/eye space
/// (`+X` right, `+Y` up, `-Z` forward, eye at origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomBasis {
    /// Room `+X` axis in eye space (`y × z`).
    pub x: [f64; 3],
    /// Room `+Y` axis in eye space (floor unit normal `n` pointing from floor toward eye).
    pub y: [f64; 3],
    /// Room `+Z` axis in eye space (horizontal floor axis pointing most toward the camera).
    pub z: [f64; 3],
}

impl RoomBasis {
    /// Reconstruct `Rz(roll) * Rx(tilt) * Ry(yaw)` from a validated [`MatchedCamera`].
    ///
    /// # Errors
    /// Returns [`PerspectiveError::InvalidCamera`] when `camera.is_valid()` is false.
    pub fn from_camera(camera: MatchedCamera) -> Result<Self, PerspectiveError> {
        if !camera.is_valid() {
            return Err(PerspectiveError::InvalidCamera);
        }
        let tilt = (f64::from(camera.tilt_mdeg) / 1_000.0).to_radians();
        let yaw = (f64::from(camera.yaw_mdeg) / 1_000.0).to_radians();
        let roll = (f64::from(camera.roll_mdeg) / 1_000.0).to_radians();

        let (sin_tilt, cos_tilt) = tilt.sin_cos();
        let (sin_yaw, cos_yaw) = yaw.sin_cos();
        let (sin_roll, cos_roll) = roll.sin_cos();

        let x = [
            cos_roll * cos_yaw - sin_roll * sin_tilt * sin_yaw,
            sin_roll * cos_yaw + cos_roll * sin_tilt * sin_yaw,
            -cos_tilt * sin_yaw,
        ];
        let y = [-sin_roll * cos_tilt, cos_roll * cos_tilt, sin_tilt];
        let z = [
            cos_roll * sin_yaw + sin_roll * sin_tilt * cos_yaw,
            sin_roll * sin_yaw - cos_roll * sin_tilt * cos_yaw,
            cos_tilt * cos_yaw,
        ];
        Ok(Self { x, y, z })
    }

    /// Floor unit normal `n` pointing from the floor toward the eye.
    #[must_use]
    pub const fn normal(&self) -> [f64; 3] {
        self.y
    }

    /// Column-major 3×3 rotation matrix mapping room vectors into eye space (`[x, y, z]`).
    #[must_use]
    pub const fn room_to_eye_cols(&self) -> [[f64; 3]; 3] {
        [self.x, self.y, self.z]
    }

    /// Column-major 3×3 rotation matrix mapping eye vectors into room space (transpose).
    #[must_use]
    pub const fn eye_to_room_cols(&self) -> [[f64; 3]; 3] {
        [
            [self.x[0], self.y[0], self.z[0]],
            [self.x[1], self.y[1], self.z[1]],
            [self.x[2], self.y[2], self.z[2]],
        ]
    }

    /// Transform a direction or displacement vector from room space into eye space.
    #[must_use]
    pub fn room_to_eye(&self, room: [f64; 3]) -> [f64; 3] {
        add3(
            add3(scale3(self.x, room[0]), scale3(self.y, room[1])),
            scale3(self.z, room[2]),
        )
    }

    /// Transform a direction or displacement vector from eye space into room space.
    #[must_use]
    pub fn eye_to_room(&self, eye: [f64; 3]) -> [f64; 3] {
        [dot3(self.x, eye), dot3(self.y, eye), dot3(self.z, eye)]
    }

    /// Reference floor origin directly beneath the eye (`-n` in eye space).
    #[must_use]
    pub fn floor_origin_in_eye(&self) -> [f64; 3] {
        neg3(self.y)
    }
}

/// Typed miss returned when an anchor ray cannot intersect the reference floor plane cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContactMiss {
    /// Anchor coordinates are NaN or infinite.
    #[error("anchor coordinates must be finite")]
    NonFiniteAnchor,
    /// Anchor ray is parallel to the floor or intersects behind the camera (`n · r >= 0`).
    #[error("anchor ray does not intersect the floor in front of the camera")]
    BehindCamera,
    /// Anchor intersection depth is closer than the near clipping plane.
    #[error("anchor ray intersects the floor too close to the near plane")]
    TooClose,
    /// Anchor intersection lies past the maximum allowed contact distance.
    #[error("anchor ray intersects the floor past the maximum distance")]
    TooDistant,
}

/// Intersection of an anchor ray with the reference floor plane `n · p = -1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloorContact {
    /// Contact point in camera/eye space (`n · eye_point == -1.0`, `eye_point[2] < 0.0`).
    pub eye_point: [f64; 3],
    /// Floor coordinates `[u, v]` along `(room_x, room_z)` relative to floor origin `-n`.
    pub room_xz: [f64; 2],
    /// Forward camera depth (`-eye_point[2] > 0`).
    pub depth: f64,
    /// Euclidean distance from the eye to the contact point (`>= 1.0`).
    pub distance: f64,
}

/// Direction family of a projected floor grid segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GridAxis {
    /// Line running along room `+X` at constant room `Z = index * spacing`.
    X,
    /// Line running along room `+Z` at constant room `X = index * spacing`.
    Z,
}

/// One clipped 2D grid segment in continuous pixel-edge coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridSegment {
    /// Which room floor axis this segment runs along.
    pub axis: GridAxis,
    /// Integer lattice index (`coordinate = index * spacing`).
    pub index: i32,
    /// Clipped start pixel inside `[0, width] × [0, height]`.
    pub start: [f64; 2],
    /// Clipped end pixel inside `[0, width] × [0, height]`.
    pub end: [f64; 2],
}

impl GridSegment {
    /// Endpoints as `[start, end]`.
    #[must_use]
    pub const fn endpoints(&self) -> [[f64; 2]; 2] {
        [self.start, self.end]
    }
}

/// Deterministic, position-independent clipped grid on the reference floor plane `n · p = -1`.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorGrid {
    /// Room-space cell spacing in camera-height units.
    pub spacing: f64,
    /// Clipped 2D pixel segments in `[0, width] × [0, height]`.
    pub segments: Vec<GridSegment>,
}

/// Configurable bounds for [`ReconstructedView::floor_grid_with`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridOptions {
    /// Near clipping plane depth (`> 0`).
    pub near: f64,
    /// Maximum depth/distance bound in camera-height units (`> near`).
    pub max_distance: f64,
    /// Target cell count along the longer visible floor span (`1..=64`).
    pub target_cells: u32,
}

impl Default for GridOptions {
    fn default() -> Self {
        Self {
            near: DEFAULT_NEAR_PLANE,
            max_distance: MAX_CONTACT_DISTANCE,
            target_cells: DEFAULT_GRID_TARGET_CELLS,
        }
    }
}

/// Linear half-space `dot(normal, p) + offset >= 0` in camera/eye space.
#[derive(Clone, Copy)]
struct HalfSpace {
    normal: [f64; 3],
    offset: f64,
}

/// Reconstructed pinhole view built strictly from a quantized [`MatchedCamera`] and raster size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReconstructedView {
    camera: MatchedCamera,
    size: (u32, u32),
    focal_px: f64,
    center_px: [f64; 2],
    basis: RoomBasis,
}

impl ReconstructedView {
    /// Build a reconstructed view from a validated [`MatchedCamera`] and non-zero raster size.
    ///
    /// # Errors
    /// Returns [`PerspectiveError::ZeroRaster`] or [`PerspectiveError::InvalidCamera`].
    pub fn new(camera: MatchedCamera, size: (u32, u32)) -> Result<Self, PerspectiveError> {
        if size.0 == 0 || size.1 == 0 {
            return Err(PerspectiveError::ZeroRaster);
        }
        let basis = RoomBasis::from_camera(camera)?;
        let width = f64::from(size.0);
        let height = f64::from(size.1);
        let focal_px = height * (f64::from(camera.lens_um) / (1_000.0 * SENSOR_HEIGHT_MM));
        let center_px = [
            width * (f64::from(camera.center_x_ppm) / CENTER_PPM_SCALE),
            height * (f64::from(camera.center_y_ppm) / CENTER_PPM_SCALE),
        ];
        Ok(Self {
            camera,
            size,
            focal_px,
            center_px,
            basis,
        })
    }

    /// Stored quantized camera backing this view.
    #[must_use]
    pub const fn camera(&self) -> MatchedCamera {
        self.camera
    }

    /// Raster `(width, height)` in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Focal length in millimetres on the `24 mm` vertical sensor.
    #[must_use]
    pub fn lens_mm(&self) -> f64 {
        f64::from(self.camera.lens_um) / 1_000.0
    }

    /// Focal length in pixels (`height * lens_um / 24_000.0`).
    #[must_use]
    pub const fn focal_px(&self) -> f64 {
        self.focal_px
    }

    /// Reconstructed optical centre `[cx, cy]` in continuous pixels from top-left.
    #[must_use]
    pub const fn center_px(&self) -> [f64; 2] {
        self.center_px
    }

    /// Orthonormal room-to-eye basis reconstructed from the quantized angles.
    #[must_use]
    pub const fn basis(&self) -> RoomBasis {
        self.basis
    }

    /// NDC projection vector `[focal / aspect, focal, shift_x, shift_y]` matching the renderer.
    #[must_use]
    pub fn projection_params(&self) -> [f64; 4] {
        let aspect = f64::from(self.size.0) / f64::from(self.size.1);
        let focal = self.lens_mm() / (0.5 * SENSOR_HEIGHT_MM);
        let shift_x = 2.0 * (f64::from(self.camera.center_x_ppm) / CENTER_PPM_SCALE) - 1.0;
        let shift_y = 1.0 - 2.0 * (f64::from(self.camera.center_y_ppm) / CENTER_PPM_SCALE);
        [focal / aspect, focal, shift_x, shift_y]
    }

    /// Convert layer `ModelLook` basis points to continuous pixel coordinates.
    #[must_use]
    pub fn pixel_for_basis_points(&self, x_basis_points: i64, y_basis_points: i64) -> [f64; 2] {
        let width = f64::from(self.size.0);
        let height = f64::from(self.size.1);
        [
            (i64_to_f64(x_basis_points) / POSITION_BASIS_POINTS_SCALE) * width,
            (i64_to_f64(y_basis_points) / POSITION_BASIS_POINTS_SCALE) * height,
        ]
    }

    /// Unnormalized camera-space ray `[(x - cx) / f_px, (cy - y) / f_px, -1.0]` for a pixel.
    #[must_use]
    pub fn ray_for_pixel(&self, pixel: [f64; 2]) -> Option<[f64; 3]> {
        if !is_finite2(pixel) {
            return None;
        }
        let ray = [
            (pixel[0] - self.center_px[0]) / self.focal_px,
            (self.center_px[1] - pixel[1]) / self.focal_px,
            -1.0,
        ];
        is_finite3(ray).then_some(ray)
    }

    /// Convert a room-space point `[rx, ry, rz]` (floor at `ry = 0`, eye at `[0, 1, 0]`) to eye space.
    #[must_use]
    pub fn eye_point_for_room(&self, room: [f64; 3]) -> [f64; 3] {
        self.basis.room_to_eye([room[0], room[1] - 1.0, room[2]])
    }

    /// Convert a floor coordinate `[u, v]` (`ry = 0`) to eye space (`-n + u * room_x + v * room_z`).
    #[must_use]
    pub fn eye_point_for_floor(&self, room_xz: [f64; 2]) -> [f64; 3] {
        self.eye_point_for_room([room_xz[0], 0.0, room_xz[1]])
    }

    /// Project a known camera-space point `[x, y, z]` (`z < 0`) to continuous pixel coordinates.
    #[must_use]
    pub fn project_eye_point(&self, point: [f64; 3]) -> Option<[f64; 2]> {
        if !is_finite3(point) || point[2] >= 0.0 {
            return None;
        }
        let depth = -point[2];
        let projected = [
            self.center_px[0] + self.focal_px * (point[0] / depth),
            self.center_px[1] - self.focal_px * (point[1] / depth),
        ];
        is_finite2(projected).then_some(projected)
    }

    /// Project a room-space point `[rx, ry, rz]` to continuous pixel coordinates.
    #[must_use]
    pub fn project_room_point(&self, room: [f64; 3]) -> Option<[f64; 2]> {
        if !is_finite3(room) {
            return None;
        }
        self.project_eye_point(self.eye_point_for_room(room))
    }

    /// Project a floor point `[u, v]` on `n · p = -1` to continuous pixel coordinates.
    #[must_use]
    pub fn project_floor_point(&self, room_xz: [f64; 2]) -> Option<[f64; 2]> {
        if !is_finite2(room_xz) {
            return None;
        }
        self.project_eye_point(self.eye_point_for_floor(room_xz))
    }

    /// Finite vanishing point in pixel coordinates for an eye-space direction (`None` when `dz == 0`).
    #[must_use]
    pub fn vanishing_point_px(&self, direction_eye: [f64; 3]) -> Option<[f64; 2]> {
        if !is_finite3(direction_eye) || direction_eye[2] == 0.0 {
            return None;
        }
        let vp = [
            self.center_px[0] - self.focal_px * (direction_eye[0] / direction_eye[2]),
            self.center_px[1] + self.focal_px * (direction_eye[1] / direction_eye[2]),
        ];
        is_finite2(vp).then_some(vp)
    }

    /// Homogeneous pixel vanishing point `[Vx, Vy, Vw]` for an eye-space direction (finite or infinite).
    #[must_use]
    pub fn vanishing_homogeneous_px(&self, direction_eye: [f64; 3]) -> Option<[f64; 3]> {
        if !is_finite3(direction_eye) || norm3(direction_eye) == 0.0 {
            return None;
        }
        let [dx, dy, dz] = direction_eye;
        let vp = [
            self.focal_px * dx - dz * self.center_px[0],
            -self.focal_px * dy - dz * self.center_px[1],
            -dz,
        ];
        is_finite3(vp).then_some(vp)
    }

    /// Intersect an anchor pixel ray with the floor plane `n · p = -1`.
    ///
    /// # Errors
    /// Returns [`ContactMiss`] if the anchor is non-finite, behind the camera, too close, or too distant.
    pub fn floor_contact_px(&self, pixel: [f64; 2]) -> Result<FloorContact, ContactMiss> {
        self.floor_contact_px_with_bounds(pixel, DEFAULT_NEAR_PLANE, MAX_CONTACT_DISTANCE)
    }

    /// Intersect an anchor ray specified in `ModelLook` basis points with `n · p = -1`.
    ///
    /// # Errors
    /// Returns [`ContactMiss`] if the anchor is non-finite, behind the camera, too close, or too distant.
    pub fn floor_contact_basis_points(
        &self,
        x_basis_points: i64,
        y_basis_points: i64,
    ) -> Result<FloorContact, ContactMiss> {
        self.floor_contact_px(self.pixel_for_basis_points(x_basis_points, y_basis_points))
    }

    /// Intersect an anchor pixel ray with `n · p = -1` using explicit near-depth and max-distance bounds.
    ///
    /// # Errors
    /// Returns [`ContactMiss`] if the anchor or bounds are non-finite or the hit falls outside bounds.
    pub fn floor_contact_px_with_bounds(
        &self,
        pixel: [f64; 2],
        near: f64,
        max_distance: f64,
    ) -> Result<FloorContact, ContactMiss> {
        if !is_finite2(pixel)
            || !near.is_finite()
            || !max_distance.is_finite()
            || near <= 0.0
            || max_distance <= near
        {
            return Err(ContactMiss::NonFiniteAnchor);
        }
        let ray = self
            .ray_for_pixel(pixel)
            .ok_or(ContactMiss::NonFiniteAnchor)?;
        let normal = self.basis.normal();
        let denom = dot3(normal, ray);
        if !denom.is_finite() || denom >= 0.0 {
            return Err(ContactMiss::BehindCamera);
        }
        let depth = -1.0 / denom;
        if !depth.is_finite() {
            return Err(ContactMiss::TooDistant);
        }
        let eye_point = scale3(ray, depth);
        if !is_finite3(eye_point) {
            return Err(ContactMiss::TooDistant);
        }
        let distance = norm3(eye_point);
        if !distance.is_finite() || distance > max_distance {
            return Err(ContactMiss::TooDistant);
        }
        if depth < near {
            return Err(ContactMiss::TooClose);
        }
        let floor_offset = add3(eye_point, normal);
        let room_xz = [
            dot3(floor_offset, self.basis.x),
            dot3(floor_offset, self.basis.z),
        ];
        Ok(FloorContact {
            eye_point,
            room_xz,
            depth,
            distance,
        })
    }

    /// Measure max perpendicular endpoint deviation in pixels from lines through each segment
    /// midpoint toward this reconstructed view's vanishing directions, accounting for axis swap.
    ///
    /// # Errors
    /// Returns [`PerspectiveError::NonFiniteInput`] if any endpoint coordinate is non-finite,
    /// or [`PerspectiveError::InconsistentPlane`] if a segment midpoint coincides with both
    /// reconstructed vanishing directions.
    pub fn line_error_px(&self, pairs: [[[[f64; 2]; 2]; 2]; 2]) -> Result<f64, PerspectiveError> {
        for pair in &pairs {
            for seg in pair {
                for pt in seg {
                    if !is_finite2(*pt) {
                        return Err(PerspectiveError::NonFiniteInput);
                    }
                }
            }
        }
        let vp_x = self
            .vanishing_homogeneous_px(self.basis.x)
            .ok_or(PerspectiveError::InvalidCamera)?;
        let vp_z = self
            .vanishing_homogeneous_px(self.basis.z)
            .ok_or(PerspectiveError::InvalidCamera)?;

        let direct = pair_assignment_error(pairs[0], vp_x, pairs[1], vp_z);
        let swapped = pair_assignment_error(pairs[0], vp_z, pairs[1], vp_x);
        match (direct, swapped) {
            (Some(a), Some(b)) => Ok(a.min(b)),
            (Some(a), None) => Ok(a),
            (None, Some(b)) => Ok(b),
            (None, None) => Err(PerspectiveError::InconsistentPlane),
        }
    }

    /// Clip a 3D eye-space segment against `-z >= near` and `[0, width] × [0, height]` and project it.
    #[must_use]
    pub fn clip_segment_eye(
        &self,
        start: [f64; 3],
        end: [f64; 3],
        near: f64,
    ) -> Option<[[f64; 2]; 2]> {
        self.clip_segment_eye_planes(start, end, near, None)
    }

    /// Generate a grid on the reference floor plane `n · p = -1`. Limit depth
    /// to four times the nearest visible floor depth so the foreground cells
    /// stay useful. Distant surfaces may lie beyond the grid.
    #[must_use]
    pub fn floor_grid(&self) -> FloorGrid {
        self.floor_grid_with(GridOptions::default())
            .unwrap_or(FloorGrid {
                spacing: 1.0,
                segments: Vec::new(),
            })
    }

    /// Generate the bounded clipped floor grid with explicit near/far/density options.
    ///
    /// # Errors
    /// Returns [`PerspectiveError::NonFiniteInput`] if `options` has non-finite values or
    /// [`PerspectiveError::OutOfRange`] if bounds are non-positive or `target_cells` is not in `1..=64`.
    pub fn floor_grid_with(&self, options: GridOptions) -> Result<FloorGrid, PerspectiveError> {
        if !options.near.is_finite() || !options.max_distance.is_finite() {
            return Err(PerspectiveError::NonFiniteInput);
        }
        if options.near <= 0.0
            || options.max_distance <= options.near
            || !(1..=64).contains(&options.target_cells)
        {
            return Err(PerspectiveError::OutOfRange);
        }

        let initial_poly =
            self.visible_floor_polygon(options.near, options.max_distance, options.max_distance);
        if initial_poly.is_empty() {
            return Ok(FloorGrid {
                spacing: 1.0,
                segments: Vec::new(),
            });
        }

        let mut min_depth = f64::INFINITY;
        for &uv in &initial_poly {
            let eye = self.eye_point_for_floor(uv);
            min_depth = min_depth.min(-eye[2]);
        }
        let grid_far = (min_depth * GRID_FAR_DEPTH_MULTIPLIER).min(options.max_distance);
        let visible_poly = self.visible_floor_polygon(options.near, grid_far, options.max_distance);
        if visible_poly.is_empty() {
            return Ok(FloorGrid {
                spacing: 1.0,
                segments: Vec::new(),
            });
        }

        let bounds = polygon_bounds(&visible_poly);
        let span = (bounds.u_max - bounds.u_min).max(bounds.v_max - bounds.v_min);
        if !span.is_finite() || span <= 1e-9 {
            return Ok(FloorGrid {
                spacing: 1.0,
                segments: Vec::new(),
            });
        }

        let raw_spacing = span / f64::from(options.target_cells);
        let spacing = 2.0_f64.powf(raw_spacing.log2().ceil());
        if !spacing.is_finite() || spacing <= 0.0 {
            return Ok(FloorGrid {
                spacing: 1.0,
                segments: Vec::new(),
            });
        }

        let segments = self.collect_grid_segments(bounds, spacing, options.near, grid_far);
        Ok(FloorGrid { spacing, segments })
    }

    fn collect_grid_segments(
        &self,
        bounds: FloorBounds,
        spacing: f64,
        near: f64,
        far: f64,
    ) -> Vec<GridSegment> {
        let (Some(v_start), Some(v_end), Some(u_start), Some(u_end)) = (
            ceil_to_i32(bounds.v_min / spacing),
            floor_to_i32(bounds.v_max / spacing),
            ceil_to_i32(bounds.u_min / spacing),
            floor_to_i32(bounds.u_max / spacing),
        ) else {
            return Vec::new();
        };

        let pad = 0.01 * spacing;
        let u_lo = bounds.u_min - pad;
        let u_hi = bounds.u_max + pad;
        let v_lo = bounds.v_min - pad;
        let v_hi = bounds.v_max + pad;

        let mut segments = Vec::new();
        for index in v_start..=v_end {
            let v_coord = f64::from(index) * spacing;
            let p0 = self.eye_point_for_floor([u_lo, v_coord]);
            let p1 = self.eye_point_for_floor([u_hi, v_coord]);
            if let Some([start, end]) = self.clip_segment_eye_planes(p0, p1, near, Some(far))
                && (end[0] - start[0]).hypot(end[1] - start[1]) > MIN_GRID_SEGMENT_PX
            {
                segments.push(GridSegment {
                    axis: GridAxis::X,
                    index,
                    start,
                    end,
                });
            }
        }
        for index in u_start..=u_end {
            let u_coord = f64::from(index) * spacing;
            let p0 = self.eye_point_for_floor([u_coord, v_lo]);
            let p1 = self.eye_point_for_floor([u_coord, v_hi]);
            if let Some([start, end]) = self.clip_segment_eye_planes(p0, p1, near, Some(far))
                && (end[0] - start[0]).hypot(end[1] - start[1]) > MIN_GRID_SEGMENT_PX
            {
                segments.push(GridSegment {
                    axis: GridAxis::Z,
                    index,
                    start,
                    end,
                });
            }
        }
        segments
    }

    fn frustum_side_planes(&self) -> [HalfSpace; 4] {
        let width = f64::from(self.size.0);
        let height = f64::from(self.size.1);
        let f = self.focal_px;
        let [cx, cy] = self.center_px;
        [
            // px >= 0: f * x - cx * z >= 0
            HalfSpace {
                normal: [f, 0.0, -cx],
                offset: 0.0,
            },
            // px <= width: -f * x + (cx - width) * z >= 0
            HalfSpace {
                normal: [-f, 0.0, cx - width],
                offset: 0.0,
            },
            // py >= 0: -f * y - cy * z >= 0
            HalfSpace {
                normal: [0.0, -f, -cy],
                offset: 0.0,
            },
            // py <= height: f * y + (cy - height) * z >= 0
            HalfSpace {
                normal: [0.0, f, cy - height],
                offset: 0.0,
            },
        ]
    }

    fn clip_segment_eye_planes(
        &self,
        start: [f64; 3],
        end: [f64; 3],
        near: f64,
        far: Option<f64>,
    ) -> Option<[[f64; 2]; 2]> {
        if !is_finite3(start) || !is_finite3(end) || !near.is_finite() || near <= 0.0 {
            return None;
        }
        let dir = sub3(end, start);
        if !is_finite3(dir) {
            return None;
        }

        let sides = self.frustum_side_planes();
        let near_plane = HalfSpace {
            normal: [0.0, 0.0, -1.0],
            offset: -near,
        };
        let mut t_min = 0.0_f64;
        let mut t_max = 1.0_f64;

        for plane in [near_plane, sides[0], sides[1], sides[2], sides[3]] {
            if !clip_interval_half_space(start, dir, plane, &mut t_min, &mut t_max) {
                return None;
            }
        }
        if let Some(far_depth) = far {
            let far_plane = HalfSpace {
                normal: [0.0, 0.0, 1.0],
                offset: far_depth,
            };
            if !clip_interval_half_space(start, dir, far_plane, &mut t_min, &mut t_max) {
                return None;
            }
        }

        let p0 = add3(start, scale3(dir, t_min));
        let p1 = add3(start, scale3(dir, t_max));
        let q0 = self.project_eye_point(p0)?;
        let q1 = self.project_eye_point(p1)?;
        let width = f64::from(self.size.0);
        let height = f64::from(self.size.1);
        Some([
            [q0[0].clamp(0.0, width), q0[1].clamp(0.0, height)],
            [q1[0].clamp(0.0, width), q1[1].clamp(0.0, height)],
        ])
    }

    fn visible_floor_polygon(&self, near: f64, far: f64, bound: f64) -> Vec<[f64; 2]> {
        let mut poly = vec![
            [-bound, -bound],
            [bound, -bound],
            [bound, bound],
            [-bound, bound],
        ];
        let sides = self.frustum_side_planes();
        let planes = [
            HalfSpace {
                normal: [0.0, 0.0, -1.0],
                offset: -near,
            },
            HalfSpace {
                normal: [0.0, 0.0, 1.0],
                offset: far,
            },
            sides[0],
            sides[1],
            sides[2],
            sides[3],
        ];
        for plane in planes {
            let a = dot3(plane.normal, self.basis.x);
            let b = dot3(plane.normal, self.basis.z);
            let c = -dot3(plane.normal, self.basis.y) + plane.offset;
            poly = clip_polygon_half_plane(&poly, a, b, c);
            if poly.is_empty() {
                break;
            }
        }
        poly
    }
}

fn clip_interval_half_space(
    start: [f64; 3],
    dir: [f64; 3],
    plane: HalfSpace,
    t_min: &mut f64,
    t_max: &mut f64,
) -> bool {
    let v0 = dot3(plane.normal, start) + plane.offset;
    let dv = dot3(plane.normal, dir);
    if dv == 0.0 {
        return v0 >= 0.0;
    }
    let hit = -v0 / dv;
    if !hit.is_finite() {
        return false;
    }
    if dv > 0.0 {
        *t_min = (*t_min).max(hit);
    } else {
        *t_max = (*t_max).min(hit);
    }
    *t_min <= *t_max
}

fn clip_polygon_half_plane(poly: &[[f64; 2]], a: f64, b: f64, c: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(poly.len() + 1);
    let count = poly.len();
    for i in 0..count {
        let p0 = poly[i];
        let p1 = poly[(i + 1) % count];
        let v0 = a * p0[0] + b * p0[1] + c;
        let v1 = a * p1[0] + b * p1[1] + c;
        if v0 >= 0.0 {
            out.push(p0);
            if v1 < 0.0 {
                let t = v0 / (v0 - v1);
                out.push([p0[0] + t * (p1[0] - p0[0]), p0[1] + t * (p1[1] - p0[1])]);
            }
        } else if v1 >= 0.0 {
            let t = v0 / (v0 - v1);
            out.push([p0[0] + t * (p1[0] - p0[0]), p0[1] + t * (p1[1] - p0[1])]);
        }
    }
    out
}

#[derive(Clone, Copy)]
struct FloorBounds {
    u_min: f64,
    u_max: f64,
    v_min: f64,
    v_max: f64,
}

fn polygon_bounds(poly: &[[f64; 2]]) -> FloorBounds {
    let mut u_min = f64::INFINITY;
    let mut u_max = f64::NEG_INFINITY;
    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;
    for &[u, v] in poly {
        u_min = u_min.min(u);
        u_max = u_max.max(u);
        v_min = v_min.min(v);
        v_max = v_max.max(v);
    }
    FloorBounds {
        u_min,
        u_max,
        v_min,
        v_max,
    }
}

fn pair_assignment_error(
    first_pair: [[[f64; 2]; 2]; 2],
    first_vp: [f64; 3],
    second_pair: [[[f64; 2]; 2]; 2],
    second_vp: [f64; 3],
) -> Option<f64> {
    let mut max_err = 0.0_f64;
    for seg in first_pair {
        max_err = max_err.max(segment_vanishing_deviation(seg, first_vp)?);
    }
    for seg in second_pair {
        max_err = max_err.max(segment_vanishing_deviation(seg, second_vp)?);
    }
    Some(max_err)
}

fn segment_vanishing_deviation(seg: [[f64; 2]; 2], vp: [f64; 3]) -> Option<f64> {
    let mid_x = f64::midpoint(seg[0][0], seg[1][0]);
    let mid_y = f64::midpoint(seg[0][1], seg[1][1]);
    let dir_x = vp[0] - vp[2] * mid_x;
    let dir_y = vp[1] - vp[2] * mid_y;
    let len = dir_x.hypot(dir_y);
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    let ux = dir_x / len;
    let uy = dir_y / len;
    let hx = 0.5 * (seg[1][0] - seg[0][0]);
    let hy = 0.5 * (seg[1][1] - seg[0][1]);
    let dev = (hx * uy - hy * ux).abs();
    dev.is_finite().then_some(dev)
}
