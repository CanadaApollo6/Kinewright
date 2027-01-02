use super::{AgentCancel, RgbaImage, sample_bilinear};

const IDENTITY: [f64; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const UNKNOWNS: usize = 12;
const BLUR_PASSES: [usize; 3] = [16, 4, 1];
const FINEST: usize = BLUR_PASSES.len() - 1;
const MAX_POINTS: usize = 2048;
const MAX_SEARCH_POINTS: usize = 256;
const MAX_SEARCH_RADIUS: f64 = 32.0;
const SEARCH_RADIUS_SHARE: f64 = 0.10;
const MAX_EVALUATIONS: usize = 40;
const MIN_SAMPLES: usize = 16;
const MIN_WEIGHT: f64 = 9.0;
const MIN_VISIBLE_SHARE: f64 = 0.25;
const MIN_OVERLAP_SHARE: f64 = 0.50;
const MIN_INLIER_SHARE: f64 = 0.60;
const MIN_CONTRAST: f64 = 0.03;
const MIN_LEVEL_CONTRAST: f64 = 0.01;
const MIN_CORRELATION: f64 = 0.85;
const MAX_GAIN: f64 = 2.5;
const LOOSE_RESIDUAL: f64 = 2.0;
const TIGHT_RESIDUAL: f64 = 0.8;
const CLOSE_RESIDUAL: f64 = 0.35;
const SETTLED_SPREAD: f64 = 5.0;
const MIN_RESIDUAL_LIMIT: f64 = 0.03;
const REFERENCE_NOISE: f64 = 0.01;
const MIN_NOISE: f64 = 0.004;
const REFERENCE_NOISE_SHARE: f64 = 0.06;
const MAX_SIMILARITY_UNCERTAINTY: f64 = 0.2;
const MAX_PLANAR_UNCERTAINTY: f64 = 0.4;
const MIN_DEPTH: f64 = 0.3;
const MAX_STRETCH: f64 = 6.0;
const MAX_ANISOTROPY: f64 = 6.0;
const SETTLED: f64 = 1.0e-3;

const SMALL: &str = "Mask region is too small to track";
const OUTSIDE: &str = "Mask region is mostly outside the visible picture";
const PLAIN: &str = "Mask region has too little detail to track";
const LOST: &str = "Lost track of the mask region";
const CANCELLED: &str = "Mask tracking cancelled";

#[derive(Clone, Copy)]
enum Motion {
    Similarity,
    Affine,
    Planar,
}

#[derive(Clone, Copy)]
struct Point {
    at: [f64; 2],
    weight: f64,
    rgb: [f64; 3],
}

struct Level {
    points: Vec<Point>,
    weight: f64,
    contrast: f64,
}

#[derive(Clone, Copy)]
struct Pose {
    warp: [f64; 8],
    gain: f64,
    bias: [f64; 3],
}

struct Match {
    overlap: f64,
    inliers: f64,
    correlation: f64,
    noise: f64,
}

struct Normal {
    matrix: [[f64; UNKNOWNS]; UNKNOWNS],
    vector: [f64; UNKNOWNS],
}

pub(super) struct Tracker {
    size: [u32; 2],
    center: [f64; 2],
    extent: Vec<[f64; 2]>,
    reach: f64,
    planar: bool,
    levels: [Level; BLUR_PASSES.len()],
    pose: Pose,
}

impl Tracker {
    pub(super) fn new(
        first: &RgbaImage,
        center: [f64; 2],
        probes: &[[f64; 3]],
        planar: bool,
    ) -> Result<Self, String> {
        if !complete(first) {
            return Err("Incomplete picture".into());
        }
        if !center.iter().all(|v| v.is_finite())
            || probes.len() > MAX_POINTS
            || probes
                .iter()
                .any(|p| !p.iter().all(|v| v.is_finite()) || p[2] < 0.0)
        {
            return Err("Mask region cannot be tracked".into());
        }
        let probes: Vec<[f64; 3]> = probes.iter().copied().filter(|p| p[2] > 0.0).collect();
        let images = blurred(first);
        let levels = images
            .each_ref()
            .map(|image| Level::new(image, center, &probes));
        let total: f64 = probes.iter().map(|p| p[2]).sum();
        let finest = &levels[FINEST];
        if probes.len() < MIN_SAMPLES || total < MIN_WEIGHT {
            return Err(SMALL.into());
        }
        if finest.weight < total * MIN_VISIBLE_SHARE {
            return Err(OUTSIDE.into());
        }
        if finest.points.len() < MIN_SAMPLES || finest.weight < MIN_WEIGHT {
            return Err(SMALL.into());
        }
        if finest.contrast < MIN_CONTRAST {
            return Err(PLAIN.into());
        }
        let extent: Vec<[f64; 2]> = probes.iter().map(|&[x, y, _]| [x, y]).collect();
        let reach = extent
            .iter()
            .map(|u| u[0].hypot(u[1]))
            .fold(1.0_f64, f64::max);
        let tracker = Self {
            size: [first.width, first.height],
            center,
            extent,
            reach,
            planar,
            levels,
            pose: Pose {
                warp: IDENTITY,
                gain: 1.0,
                bias: [0.0; 3],
            },
        };
        let normal = tracker.normal(
            &images[FINEST],
            FINEST,
            &tracker.pose,
            f64::INFINITY,
            &tracker.directions(tracker.motion()),
        );
        let noise = (tracker.levels[FINEST].contrast * REFERENCE_NOISE_SHARE).max(REFERENCE_NOISE);
        if tracker
            .uncertainty(&normal, &tracker.pose, noise)
            .is_none_or(|error| error > tracker.max_uncertainty())
        {
            return Err(PLAIN.into());
        }
        Ok(tracker)
    }

    pub(super) fn step(
        &mut self,
        frame: &RgbaImage,
        cancel: &AgentCancel,
    ) -> Result<[f64; 8], String> {
        check(cancel)?;
        if [frame.width, frame.height] != self.size || !complete(frame) {
            return Err("Video frame size changed while tracking".into());
        }
        let images = blurred(frame);
        check(cancel)?;
        let mut pose = self.start(&images, cancel)?;
        for (index, image) in images.iter().enumerate().skip(1) {
            if self.levels[index].contrast < MIN_LEVEL_CONTRAST {
                continue;
            }
            for share in [LOOSE_RESIDUAL, TIGHT_RESIDUAL] {
                let limit = self.limit(index, share);
                pose = self
                    .refine(image, index, pose, limit, self.motion(), cancel)?
                    .ok_or(LOST)?
                    .0;
            }
        }
        for _ in 0..2 {
            let limit = self.settled_limit(&images[FINEST], &pose).ok_or(LOST)?;
            pose = self
                .refine(&images[FINEST], FINEST, pose, limit, self.motion(), cancel)?
                .ok_or(LOST)?
                .0;
        }
        if !self.reliable(&images[FINEST], &pose) {
            return Err(LOST.into());
        }
        check(cancel)?;
        self.pose = pose;
        Ok(pose.warp)
    }

    fn max_uncertainty(&self) -> f64 {
        if self.planar {
            MAX_PLANAR_UNCERTAINTY
        } else {
            MAX_SIMILARITY_UNCERTAINTY
        }
    }

    fn motion(&self) -> Motion {
        if self.planar {
            Motion::Planar
        } else {
            Motion::Similarity
        }
    }

    fn limit(&self, index: usize, share: f64) -> f64 {
        (self.levels[index].contrast * share).max(MIN_RESIDUAL_LIMIT)
    }

    fn settled_limit(&self, image: &RgbaImage, pose: &Pose) -> Option<f64> {
        let mut errors: Vec<f64> = self.levels[FINEST]
            .points
            .iter()
            .filter_map(|point| {
                let [x, y] = self.project(&pose.warp, point.at)?;
                Some(pose.error(point, sample_bilinear(image, x, y)?))
            })
            .collect();
        errors.sort_by(f64::total_cmp);
        let median = errors.get(errors.len() / 2)?.sqrt();
        Some(
            (median * SETTLED_SPREAD).clamp(MIN_RESIDUAL_LIMIT, self.limit(FINEST, TIGHT_RESIDUAL)),
        )
    }

    fn start(
        &self,
        images: &[RgbaImage; BLUR_PASSES.len()],
        cancel: &AgentCancel,
    ) -> Result<Pose, String> {
        let index = self
            .levels
            .iter()
            .position(|level| level.contrast >= MIN_LEVEL_CONTRAST)
            .ok_or(LOST)?;
        let image = &images[index];
        let limit = self.limit(index, LOOSE_RESIDUAL);
        let motion = if self.planar {
            Motion::Affine
        } else {
            Motion::Similarity
        };
        let mut best = self.refine(image, index, self.pose, limit, motion, cancel)?;
        if let Some(moved) = self.search(image, index, cancel)?
            && let Some(found) = self.refine(image, index, moved, limit, motion, cancel)?
            && best.as_ref().is_none_or(|(_, cost)| found.1 < cost * 0.8)
        {
            best = Some(found);
        }
        best.map(|(pose, _)| pose).ok_or_else(|| LOST.into())
    }

    fn search(
        &self,
        image: &RgbaImage,
        index: usize,
        cancel: &AgentCancel,
    ) -> Result<Option<Pose>, String> {
        let level = &self.levels[index];
        let pitch = [3.0, 2.0, 1.0][index];
        let radius = self.size.map(|extent| {
            ((f64::from(extent) * SEARCH_RADIUS_SHARE).clamp(3.0, MAX_SEARCH_RADIUS) / pitch).ceil()
                as i32
        });
        let stride = level.points.len().div_ceil(MAX_SEARCH_POINTS) | 1;
        let mut best: Option<(f64, Pose)> = None;
        for oy in -radius[1]..=radius[1] {
            check(cancel)?;
            for ox in -radius[0]..=radius[0] {
                let mut warp = self.pose.warp;
                warp[0] += f64::from(ox) * pitch;
                warp[1] += f64::from(oy) * pitch;
                let Some((score, gain, bias)) = self.correlate(image, level, &warp, stride) else {
                    continue;
                };
                let score = score - 1.0e-3 * f64::from(ox.abs() + oy.abs());
                if best.as_ref().is_none_or(|(top, _)| score > *top) {
                    best = Some((score, Pose { warp, gain, bias }));
                }
            }
        }
        Ok(best.map(|(_, pose)| pose))
    }

    fn correlate(
        &self,
        image: &RgbaImage,
        level: &Level,
        warp: &[f64; 8],
        stride: usize,
    ) -> Option<(f64, f64, [f64; 3])> {
        let pairs = || {
            level.points.iter().step_by(stride).filter_map(|point| {
                let [x, y] = self.project(warp, point.at)?;
                Some((point, sample_bilinear(image, x, y)?))
            })
        };
        let offered: f64 = level.points.iter().step_by(stride).map(|p| p.weight).sum();
        let fit = linear_fit(pairs().map(|(point, rgb)| (point.weight, rgb, point.rgb)))?;
        let gain = fit.gain.clamp(1.0 / MAX_GAIN, MAX_GAIN);
        (fit.weight >= offered * MIN_OVERLAP_SHARE && fit.correlation > 0.0).then(|| {
            let bias = std::array::from_fn(|c| fit.means[1][c] - gain * fit.means[0][c]);
            (fit.correlation, gain, bias)
        })
    }

    fn refine(
        &self,
        image: &RgbaImage,
        index: usize,
        start: Pose,
        limit: f64,
        motion: Motion,
        cancel: &AgentCancel,
    ) -> Result<Option<(Pose, f64)>, String> {
        let directions = self.directions(motion);
        let mut pose = start;
        let Some(mut cost) = self.cost(image, index, &pose, limit) else {
            return Ok(None);
        };
        let mut damping = 1.0e-3;
        let mut normal = self.normal(image, index, &pose, limit, &directions);
        for _ in 0..MAX_EVALUATIONS {
            check(cancel)?;
            let Some(change) = normal.solve(damping) else {
                return Ok(None);
            };
            let mut next = pose;
            let mut travel = change[8..].iter().map(|v| v.abs()).fold(0.0, f64::max);
            for (direction, amount) in directions.iter().zip(change) {
                travel = travel.max(amount.abs());
                for (value, part) in next.warp.iter_mut().zip(direction) {
                    *value += part * amount;
                }
            }
            next.gain += change[8];
            for (bias, amount) in next.bias.iter_mut().zip(&change[9..]) {
                *bias += amount;
            }
            match self.cost(image, index, &next, limit) {
                Some(better) if better <= cost => {
                    let gained = cost - better;
                    pose = next;
                    cost = better;
                    if travel < SETTLED || gained <= cost * 1.0e-7 {
                        break;
                    }
                    damping = (damping * 0.1).max(1.0e-7);
                    normal = self.normal(image, index, &pose, limit, &directions);
                }
                _ => {
                    if travel < SETTLED {
                        break;
                    }
                    damping *= 8.0;
                }
            }
        }
        Ok(Some((pose, cost)))
    }

    fn directions(&self, motion: Motion) -> Vec<[f64; 8]> {
        let unit = 1.0 / self.reach;
        let axis = |slot: usize, scale: f64| {
            let mut direction = [0.0; 8];
            direction[slot] = scale;
            direction
        };
        let mut directions = vec![axis(0, 1.0), axis(1, 1.0)];
        if let Motion::Similarity = motion {
            directions.push([0.0, 0.0, unit, 0.0, 0.0, unit, 0.0, 0.0]);
            directions.push([0.0, 0.0, 0.0, -unit, unit, 0.0, 0.0, 0.0]);
            return directions;
        }
        directions.extend((2..6).map(|slot| axis(slot, unit)));
        if let Motion::Planar = motion {
            directions.extend((6..8).map(|slot| axis(slot, unit * unit)));
        }
        directions
    }

    fn project(&self, warp: &[f64; 8], [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        let depth = 1.0 + warp[6] * x + warp[7] * y;
        (depth >= MIN_DEPTH).then(|| {
            [
                self.center[0] + warp[0] + (warp[2] * x + warp[3] * y) / depth,
                self.center[1] + warp[1] + (warp[4] * x + warp[5] * y) / depth,
            ]
        })
    }

    fn cost(&self, image: &RgbaImage, index: usize, pose: &Pose, limit: f64) -> Option<f64> {
        if !(1.0 / MAX_GAIN..=MAX_GAIN).contains(&pose.gain) || !self.sound(&pose.warp) {
            return None;
        }
        let level = &self.levels[index];
        let (mut weight, mut total) = (0.0, 0.0);
        for point in &level.points {
            let [x, y] = self.project(&pose.warp, point.at)?;
            let Some(rgb) = sample_bilinear(image, x, y) else {
                continue;
            };
            let share = (pose.error(point, rgb) / (limit * limit)).min(1.0);
            weight += point.weight;
            total += point.weight * (1.0 - (1.0 - share).powi(3));
        }
        (weight >= level.weight * MIN_OVERLAP_SHARE).then(|| total / weight)
    }

    fn normal(
        &self,
        image: &RgbaImage,
        index: usize,
        pose: &Pose,
        limit: f64,
        directions: &[[f64; 8]],
    ) -> Normal {
        let mut normal = Normal {
            matrix: [[0.0; UNKNOWNS]; UNKNOWNS],
            vector: [0.0; UNKNOWNS],
        };
        for point in &self.levels[index].points {
            let Some([x, y]) = self.project(&pose.warp, point.at) else {
                continue;
            };
            let (Some(rgb), Some(left), Some(right), Some(up), Some(down)) = (
                sample_bilinear(image, x, y),
                sample_bilinear(image, x - 0.5, y),
                sample_bilinear(image, x + 0.5, y),
                sample_bilinear(image, x, y - 0.5),
                sample_bilinear(image, x, y + 0.5),
            ) else {
                continue;
            };
            let share = (pose.error(point, rgb) / (limit * limit)).min(1.0);
            let weight = point.weight * (1.0 - share).powi(2) / 3.0;
            if weight <= 0.0 {
                continue;
            }
            let moves = spread(&pose.warp, point.at, directions);
            for channel in 0..3 {
                let slope = [right[channel] - left[channel], down[channel] - up[channel]];
                let mut row = [0.0; UNKNOWNS];
                for (value, shift) in row.iter_mut().zip(&moves) {
                    *value = pose.gain * (slope[0] * shift[0] + slope[1] * shift[1]);
                }
                row[8] = rgb[channel];
                row[9 + channel] = 1.0;
                let error = pose.gain * rgb[channel] + pose.bias[channel] - point.rgb[channel];
                for i in 0..UNKNOWNS {
                    normal.vector[i] -= weight * row[i] * error;
                    for j in 0..=i {
                        normal.matrix[i][j] += weight * row[i] * row[j];
                    }
                }
            }
        }
        for slot in directions.len()..8 {
            normal.matrix[slot][slot] = 1.0;
        }
        normal
    }

    fn sound(&self, warp: &[f64; 8]) -> bool {
        let &[_, _, a, b, c, d, p, q] = warp;
        if !warp.iter().all(|value| value.is_finite()) {
            return false;
        }
        self.extent.iter().all(|&[x, y]| {
            let depth = 1.0 + p * x + q * y;
            if depth < MIN_DEPTH {
                return false;
            }
            let (px, py) = ((a * x + b * y) / depth, (c * x + d * y) / depth);
            let local = [a - px * p, b - px * q, c - py * p, d - py * q].map(|v| v / depth);
            let area = local[0] * local[3] - local[1] * local[2];
            let energy: f64 = local.iter().map(|v| v * v).sum();
            let spread = (energy * energy - 4.0 * area * area).max(0.0).sqrt();
            let large = ((energy + spread) * 0.5).sqrt();
            let small = area / large;
            area > 0.0
                && large <= MAX_STRETCH
                && small >= 1.0 / MAX_STRETCH
                && large <= small * MAX_ANISOTROPY
        })
    }

    fn reliable(&self, image: &RgbaImage, pose: &Pose) -> bool {
        let limit = self.limit(FINEST, TIGHT_RESIDUAL);
        let Some(found) = self.assess(image, pose, limit) else {
            return false;
        };
        let normal = self.normal(image, FINEST, pose, limit, &self.directions(self.motion()));
        self.sound(&pose.warp)
            && found.overlap >= MIN_OVERLAP_SHARE
            && found.inliers >= MIN_INLIER_SHARE
            && found.correlation >= MIN_CORRELATION
            && self
                .uncertainty(&normal, pose, found.noise.max(MIN_NOISE))
                .is_some_and(|error| error <= self.max_uncertainty())
    }

    fn assess(&self, image: &RgbaImage, pose: &Pose, limit: f64) -> Option<Match> {
        let level = &self.levels[FINEST];
        let close = self.limit(FINEST, CLOSE_RESIDUAL);
        let (mut seen, mut matched, mut kept, mut error) = (0.0, 0.0, 0.0, 0.0);
        let mut pairs = Vec::with_capacity(level.points.len());
        for point in &level.points {
            let [x, y] = self.project(&pose.warp, point.at)?;
            let Some(rgb) = sample_bilinear(image, x, y) else {
                continue;
            };
            let squared = pose.error(point, rgb);
            let share = (squared / (limit * limit)).min(1.0);
            let weight = point.weight * (1.0 - share).powi(2);
            seen += point.weight;
            if squared <= close * close {
                matched += point.weight;
            }
            kept += weight;
            error += weight * squared;
            pairs.push((weight, rgb, point.rgb));
        }
        if seen <= 0.0 || kept <= 0.0 {
            return None;
        }
        Some(Match {
            overlap: seen / level.weight,
            inliers: matched / seen,
            correlation: linear_fit(pairs.into_iter())?.correlation,
            noise: (error / kept).sqrt(),
        })
    }

    fn uncertainty(&self, normal: &Normal, pose: &Pose, noise: f64) -> Option<f64> {
        let directions = self.directions(self.motion());
        let inverse = normal.inverse()?;
        let worst = self
            .extent
            .iter()
            .map(|&at| {
                let moves = spread(&pose.warp, at, &directions);
                let mut variance = 0.0;
                for (i, left) in moves.iter().enumerate() {
                    for (j, right) in moves.iter().enumerate() {
                        variance += inverse[i][j] * (left[0] * right[0] + left[1] * right[1]);
                    }
                }
                variance
            })
            .fold(0.0_f64, f64::max);
        let error = noise * worst.sqrt();
        error.is_finite().then_some(error)
    }
}

impl Level {
    fn new(image: &RgbaImage, center: [f64; 2], probes: &[[f64; 3]]) -> Self {
        let points: Vec<Point> = probes
            .iter()
            .filter_map(|&[x, y, weight]| {
                let rgb = sample_bilinear(image, center[0] + x, center[1] + y)?;
                Some(Point {
                    at: [x, y],
                    weight,
                    rgb,
                })
            })
            .collect();
        let contrast =
            linear_fit(points.iter().map(|p| (p.weight, p.rgb, p.rgb))).map_or(0.0, |f| f.contrast);
        Self {
            weight: points.iter().map(|p| p.weight).sum(),
            points,
            contrast,
        }
    }
}

impl Pose {
    fn error(&self, point: &Point, rgb: [f64; 3]) -> f64 {
        (0..3)
            .map(|c| (self.gain * rgb[c] + self.bias[c] - point.rgb[c]).powi(2))
            .sum::<f64>()
            / 3.0
    }
}

impl Normal {
    fn factor(&self, damping: f64) -> Option<[[f64; UNKNOWNS]; UNKNOWNS]> {
        let mut lower = [[0.0; UNKNOWNS]; UNKNOWNS];
        for i in 0..UNKNOWNS {
            let scale = self.matrix[i][i] * (1.0 + damping);
            for j in 0..=i {
                let known: f64 = (0..j).map(|k| lower[i][k] * lower[j][k]).sum();
                if i == j {
                    let pivot = scale - known;
                    if !pivot.is_finite() || pivot <= scale * 1.0e-10 || pivot <= 1.0e-12 {
                        return None;
                    }
                    lower[i][i] = pivot.sqrt();
                } else {
                    lower[i][j] = (self.matrix[i][j] - known) / lower[j][j];
                }
            }
        }
        Some(lower)
    }

    fn solve(&self, damping: f64) -> Option<[f64; UNKNOWNS]> {
        Some(substitute(&self.factor(damping)?, self.vector))
    }

    fn inverse(&self) -> Option<[[f64; UNKNOWNS]; UNKNOWNS]> {
        let lower = self.factor(0.0)?;
        Some(std::array::from_fn(|i| {
            let mut unit = [0.0; UNKNOWNS];
            unit[i] = 1.0;
            substitute(&lower, unit)
        }))
    }
}

fn substitute(lower: &[[f64; UNKNOWNS]; UNKNOWNS], mut values: [f64; UNKNOWNS]) -> [f64; UNKNOWNS] {
    for i in 0..UNKNOWNS {
        let known: f64 = (0..i).map(|k| lower[i][k] * values[k]).sum();
        values[i] = (values[i] - known) / lower[i][i];
    }
    for i in (0..UNKNOWNS).rev() {
        let known: f64 = (i + 1..UNKNOWNS).map(|k| lower[k][i] * values[k]).sum();
        values[i] = (values[i] - known) / lower[i][i];
    }
    values
}

fn spread(warp: &[f64; 8], [x, y]: [f64; 2], directions: &[[f64; 8]]) -> Vec<[f64; 2]> {
    let &[_, _, a, b, c, d, p, q] = warp;
    let depth = 1.0 + p * x + q * y;
    let (ux, uy) = (x / depth, y / depth);
    let (px, py) = (a * ux + b * uy, c * ux + d * uy);
    directions
        .iter()
        .map(|k| {
            let tilt = k[6] * ux + k[7] * uy;
            [
                k[0] + k[2] * ux + k[3] * uy - px * tilt,
                k[1] + k[4] * ux + k[5] * uy - py * tilt,
            ]
        })
        .collect()
}

struct LinearFit {
    weight: f64,
    gain: f64,
    means: [[f64; 3]; 2],
    correlation: f64,
    contrast: f64,
}

fn linear_fit(pairs: impl Iterator<Item = (f64, [f64; 3], [f64; 3])> + Clone) -> Option<LinearFit> {
    let mut weight = 0.0;
    let mut means = [[0.0; 3]; 2];
    for (w, from, to) in pairs.clone() {
        weight += w;
        for c in 0..3 {
            means[0][c] += w * from[c];
            means[1][c] += w * to[c];
        }
    }
    if weight <= 0.0 {
        return None;
    }
    let means = means.map(|mean| mean.map(|v| v / weight));
    let (mut source, mut target, mut shared) = (0.0, 0.0, 0.0);
    for (w, from, to) in pairs {
        for c in 0..3 {
            let (f, t) = (from[c] - means[0][c], to[c] - means[1][c]);
            source += w * f * f;
            target += w * t * t;
            shared += w * f * t;
        }
    }
    if source <= weight * 1.0e-8 || target <= weight * 1.0e-8 {
        return None;
    }
    Some(LinearFit {
        weight,
        gain: shared / source,
        means,
        correlation: shared / (source * target).sqrt(),
        contrast: (target / (weight * 3.0)).sqrt(),
    })
}

fn check(cancel: &AgentCancel) -> Result<(), String> {
    if cancel.is_cancelled() {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

fn complete(image: &RgbaImage) -> bool {
    let bytes = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    image.width >= 2 && image.height >= 2 && bytes == Some(image.pixels.len())
}

fn blurred(image: &RgbaImage) -> [RgbaImage; BLUR_PASSES.len()] {
    BLUR_PASSES.map(|passes| blur(image, passes))
}

fn blur(image: &RgbaImage, passes: usize) -> RgbaImage {
    let (width, height) = (image.width as usize, image.height as usize);
    let mut from: Vec<[f32; 4]> = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| {
            let alpha = f32::from(px[3]) / 255.0;
            [
                f32::from(px[0]) * alpha,
                f32::from(px[1]) * alpha,
                f32::from(px[2]) * alpha,
                alpha,
            ]
        })
        .collect();
    let mut into = from.clone();
    for _ in 0..passes {
        for (before, after) in from.chunks_exact(width).zip(into.chunks_exact_mut(width)) {
            for x in 0..width {
                after[x] = smooth(
                    before[x.saturating_sub(1)],
                    before[x],
                    before[(x + 1).min(width - 1)],
                );
            }
        }
        for y in 0..height {
            let (above, below) = (y.saturating_sub(1) * width, (y + 1).min(height - 1) * width);
            for x in 0..width {
                from[y * width + x] = smooth(into[above + x], into[y * width + x], into[below + x]);
            }
        }
    }
    let pixels = from
        .iter()
        .flat_map(|&[r, g, b, alpha]| {
            let scale = if alpha > 0.0 { 1.0 / alpha } else { 0.0 };
            [r * scale, g * scale, b * scale, alpha * 255.0].map(|v| v.round() as u8)
        })
        .collect();
    RgbaImage {
        width: image.width,
        height: image.height,
        pixels,
    }
}

fn smooth(a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| 0.25 * (a[i] + c[i]) + 0.5 * b[i])
}

#[cfg(test)]
mod tests;
