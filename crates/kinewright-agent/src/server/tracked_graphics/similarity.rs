use super::{
    MIN_CONTRAST, Ordering, RgbaImage, Sample, TimeCode, TrackMotion, TrackingInput,
    TrackingProgress,
    recovery::{Place, Recovery, running},
};

#[expect(
    clippy::cast_possible_truncation,
    reason = "Round fractional pixels and transform values to the nearest integer"
)]
pub(super) fn rounded(value: f64) -> i32 {
    value.round() as i32
}

const CORRECTION_RADIUS: f64 = 6.0;
const SEARCH_STEP: f64 = 1.5;
const PIXEL_EPSILON: f64 = 1e-9;
/// The largest turn and change of size between samples.
const MAX_TURN: f64 = 20.0;
const ZOOM: std::ops::RangeInclusive<f64> = 0.75..=4.0 / 3.0;

type Point = [f64; 2];
type Rgb = [f64; 3];

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub center: Point,
    pub scale: f64,
    pub degrees: f64,
}

impl Pose {
    pub(super) fn project(self) -> impl Fn(Point) -> Point {
        let (sin, cos) = self.degrees.to_radians().sin_cos();
        let (a, b) = (self.scale * cos, self.scale * sin);
        move |[x, y]| {
            [
                self.center[0] + a * x - b * y,
                self.center[1] + b * x + a * y,
            ]
        }
    }

    fn within(self, center: Point, radius: Point) -> bool {
        (0..2).all(|i| (self.center[i] - center[i]).abs() <= radius[i] + PIXEL_EPSILON)
    }

    /// Whether the tracker could have moved here from the previous sample.
    pub(super) fn follows(self, previous: Self, radius: Point) -> bool {
        self.within(previous.center, radius)
            && (self.degrees - previous.degrees).abs() <= MAX_TURN
            && ZOOM.contains(&(self.scale / previous.scale))
    }

    fn moved(mut self, axis: usize, delta: f64) -> Self {
        match axis {
            0 | 1 => self.center[axis] += delta,
            2 => self.scale += delta,
            _ => self.degrees += delta,
        }
        self
    }
}

fn inside(image: &RgbaImage, [x, y]: Point) -> bool {
    (-PIXEL_EPSILON..=f64::from(image.width - 1) + PIXEL_EPSILON).contains(&x)
        && (-PIXEL_EPSILON..=f64::from(image.height - 1) + PIXEL_EPSILON).contains(&y)
}

fn pixel(image: &RgbaImage, point: Point) -> Option<Rgb> {
    if !inside(image, point) {
        return None;
    }
    let x = point[0].clamp(0.0, f64::from(image.width - 1));
    let y = point[1].clamp(0.0, f64::from(image.height - 1));
    let left = rounded(x.floor()).min(i32::try_from(image.width).ok()? - 2);
    let top = rounded(y.floor()).min(i32::try_from(image.height).ok()? - 2);
    let (dx, dy) = (x - f64::from(left), y - f64::from(top));
    let stride = image.width as usize * 4;
    let start = usize::try_from(top).ok()? * stride + usize::try_from(left).ok()? * 4;
    let row = |at: usize| {
        let p = &image.pixels[at..at + 8];
        [0, 1, 2].map(|i| f64::from(p[i]) * (1.0 - dx) + f64::from(p[i + 4]) * dx)
    };
    let upper = row(start);
    let lower = row(start + stride);
    Some([0, 1, 2].map(|i| upper[i] * (1.0 - dy) + lower[i] * dy))
}

fn contrast(colors: &[Rgb]) -> f64 {
    let count = f64::from(u32::try_from(colors.len()).unwrap());
    let mean = colors
        .iter()
        .fold([0.0; 3], |sum, c| [0, 1, 2].map(|i| sum[i] + c[i]))
        .map(|v| v / count);
    colors.iter().map(|c| difference(*c, mean)).sum::<f64>() / (3.0 * count)
}

fn difference(a: Rgb, b: Rgb) -> f64 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()
}

struct Patch {
    corners: [Point; 4],
    points: Vec<Point>,
    colors: Vec<Rgb>,
    detail: f64,
    threshold: f64,
}

impl Patch {
    fn new(extent: Point, size: [u16; 2]) -> Self {
        let half = [0, 1].map(|i| (extent[i] * f64::from(size[i]) / 20_000.0 - 0.5).max(0.0));
        let axis = |i: usize| {
            let n = rounded(half[i]).clamp(1, 12);
            (-n..=n).map(move |x| f64::from(x) * half[i] / f64::from(n))
        };
        let points = axis(1).flat_map(|y| axis(0).map(move |x| [x, y])).collect();
        let [x, y] = half;
        Self {
            corners: [[-x, -y], [-x, y], [x, -y], [x, y]],
            points,
            colors: Vec::new(),
            detail: 0.0,
            threshold: 0.0,
        }
    }

    fn read(&self, image: &RgbaImage, pose: Pose) -> Option<Vec<Rgb>> {
        let project = pose.project();
        self.points
            .iter()
            .map(|&p| pixel(image, project(p)))
            .collect()
    }

    fn seed(&mut self, image: &RgbaImage, pose: Pose, frame: TimeCode) -> Result<(), String> {
        self.colors = self.read(image, pose).ok_or_else(|| {
            format!("At frame {frame} the tracking box extends past the picture. Move it inward or reduce its size.")
        })?;
        let detail = contrast(&self.colors);
        if detail < f64::from(MIN_CONTRAST) {
            return Err(format!(
                "Too little detail at frame {frame}. Choose a feature with distinct edges."
            ));
        }
        self.detail = detail;
        self.threshold = 10_000.0 - (detail * 17.0).min(1500.0);
        Ok(())
    }

    fn cost(&self, image: &RgbaImage, pose: Pose, stride: usize, ceiling: f64) -> f64 {
        let project = pose.project();
        if stride > 1 && !self.corners.iter().all(|&p| inside(image, project(p))) {
            return f64::INFINITY;
        }
        let mut sum = 0.0;
        for (&offset, &reference) in self.points.iter().zip(&self.colors).step_by(stride) {
            let Some(color) = pixel(image, project(offset)) else {
                return f64::INFINITY;
            };
            sum += difference(color, reference);
            if sum >= ceiling {
                break;
            }
        }
        sum
    }

    fn quality(&self, image: &RgbaImage, pose: Pose) -> (u16, bool) {
        let Some(colors) = self.read(image, pose) else {
            return (0, false);
        };
        let error: f64 = colors
            .iter()
            .zip(&self.colors)
            .map(|(&a, &b)| difference(a, b))
            .sum();
        let max_error = f64::from(u32::try_from(colors.len()).unwrap()) * 765.0;
        let score = (1.0 - error / max_error) * 10_000.0;
        let trusted = score >= self.threshold && contrast(&colors) >= f64::from(MIN_CONTRAST);
        (u16::try_from(rounded(score)).unwrap_or_default(), trusted)
    }

    /// The best nearby fit, starting from a rough place found across the whole picture.
    fn settle(&self, image: &RgbaImage, rough: Pose, reach: u32) -> Place {
        let pose = Search {
            patch: self,
            image,
            prior: rough,
            radius: [f64::from(reach).max(CORRECTION_RADIUS); 2],
            recovery: false,
        }
        .fit();
        let cost = self.cost(image, pose, 1, f64::INFINITY);
        let detail = f64::from(u32::try_from(self.colors.len()).unwrap()) * 3.0 * self.detail;
        Place {
            pose,
            error: cost / detail,
        }
    }
}

/// The last pictures that showed the subject, for judging a match after it was lost.
struct Seen {
    seed: (RgbaImage, Pose),
    last: Option<(RgbaImage, Pose)>,
}

impl Seen {
    fn recovery<'a>(
        &self,
        patch: &Patch,
        motion: TrackMotion,
        progress: &'a TrackingProgress,
    ) -> Result<Option<Recovery<'a>>, String> {
        let (image, pose) = &self.seed;
        let half = patch.corners[3];
        let scale = self
            .last
            .as_ref()
            .map_or(pose.scale, |(_, last)| last.scale);
        let Some(mut recovery) = Recovery::new(image, *pose, scale, half, motion, progress) else {
            return Ok(None);
        };
        for (image, pose) in std::iter::once(&self.seed).chain(&self.last) {
            recovery.compare(image, *pose, |image, rough, reach| {
                patch.settle(image, rough, reach)
            })?;
        }
        Ok(Some(recovery))
    }
}

struct Search<'a> {
    patch: &'a Patch,
    image: &'a RgbaImage,
    prior: Pose,
    radius: Point,
    recovery: bool,
}

impl Search<'_> {
    fn allowed(&self, pose: Pose) -> bool {
        let (turn, zoom) = if self.recovery {
            (180.0, 0.5..=2.0)
        } else {
            (MAX_TURN, ZOOM)
        };
        pose.within(self.prior.center, self.radius)
            && (pose.degrees - self.prior.degrees).abs() <= turn
            && zoom.contains(&(pose.scale / self.prior.scale))
            && (0.1..=10.0).contains(&pose.scale)
    }

    fn locate(&self) -> Pose {
        let stride = (self.patch.points.len() / 100).next_power_of_two();
        let cost = |pose, limit| self.patch.cost(self.image, pose, stride, limit);
        let mut pose = self.prior;
        let initial_cost = cost(pose, f64::INFINITY);
        let mut best = initial_cost;
        if best == 0.0 {
            return pose;
        }
        if !self.recovery {
            let [rx, ry] = self.radius.map(|r| rounded(r / 3.0));
            for y in -ry..=ry {
                for x in -rx..=rx {
                    let p = self
                        .prior
                        .moved(0, f64::from(x) * 3.0)
                        .moved(1, f64::from(y) * 3.0);
                    if !self.allowed(p) {
                        continue;
                    }
                    let score = cost(p, best);
                    if score < best {
                        best = score;
                        pose = p;
                    }
                }
            }
        }
        let coarse = pose;
        let (turns, scales): (i32, &[f64]) = if self.recovery {
            (22, &[1.0, 0.85, 1.2, 0.72, 1.4, 0.6, 1.65, 0.5, 2.0])
        } else {
            (2, &[0.8, 0.9, 1.0, 1.1, 1.2])
        };
        let steps = if self.recovery {
            rounded(CORRECTION_RADIUS / SEARCH_STEP)
        } else {
            1
        };
        let second = (best < initial_cost).then_some(self.prior);
        for origin in std::iter::once(coarse).chain(second) {
            for turn in -turns..=turns {
                for &scale in scales {
                    let mut candidate = origin.moved(3, f64::from(turn) * 8.0);
                    candidate.scale = self.prior.scale * scale;
                    for y in -steps..=steps {
                        for x in -steps..=steps {
                            let p = candidate
                                .moved(0, f64::from(x) * SEARCH_STEP)
                                .moved(1, f64::from(y) * SEARCH_STEP);
                            if !self.allowed(p) {
                                continue;
                            }
                            let score = cost(p, best);
                            if score < best {
                                best = score;
                                pose = p;
                            }
                        }
                    }
                }
            }
        }
        pose
    }

    fn fit(&self) -> Pose {
        let mut pose = self.locate();
        let mut cost = self.patch.cost(self.image, pose, 1, f64::INFINITY);
        if cost == 0.0 {
            return pose;
        }
        let mut steps = [SEARCH_STEP, SEARCH_STEP, self.prior.scale * 0.06, 4.0];
        for _ in 0..7 {
            for _ in 0..4 {
                let mut improved = false;
                for (axis, step) in steps.into_iter().enumerate() {
                    let origin = pose;
                    for delta in [-step, step] {
                        let candidate = origin.moved(axis, delta);
                        if !self.allowed(candidate) {
                            continue;
                        }
                        let score = self.patch.cost(self.image, candidate, 1, cost);
                        if score < cost {
                            pose = candidate;
                            cost = score;
                            improved = true;
                        }
                    }
                }
                if !improved {
                    break;
                }
            }
            steps = steps.map(|s| s * 0.5);
        }
        pose
    }
}

fn sample_at(pose: Pose, frame: TimeCode, motion: TrackMotion, extent: Point) -> Sample {
    Sample {
        frame,
        center: [0, 1].map(|i| {
            u16::try_from(rounded((pose.center[i] + 0.5) * 10_000.0 / extent[i])).unwrap()
        }),
        confidence: 10_000,
        pose_carried: false,
        held: false,
        recovered: false,
        scale_basis_points: if motion.scale() {
            u32::try_from(rounded(pose.scale * 10_000.0)).unwrap()
        } else {
            10_000
        },
        rotation_centidegrees: if motion.rotation() {
            rounded(pose.degrees * 100.0)
        } else {
            0
        },
    }
}

pub(super) fn track(
    initial: RgbaImage,
    args: &TrackingInput<'_>,
    frames: &[TimeCode],
    progress: &TrackingProgress,
    image_at: impl Fn(TimeCode) -> Result<RgbaImage, String>,
) -> Result<Vec<Sample>, String> {
    let dimensions = [initial.width, initial.height];
    let extent = dimensions.map(f64::from);
    if (0..2).any(|i| extent[i] * f64::from(args.box_size[i]) < 10_000.0) {
        return Err(format!(
            "Enlarge the tracking box to cover at least one pixel in each direction on the {}×{} preview.",
            initial.width, initial.height
        ));
    }
    let project = |p: [u16; 2]| [0, 1].map(|i| f64::from(p[i]) * extent[i] / 10_000.0 - 0.5);
    let mut patch = Patch::new(extent, args.box_size);
    let mut pose = Pose {
        center: project(args.center),
        scale: 1.0,
        degrees: 0.0,
    };
    patch.seed(&initial, pose, frames[0])?;
    let mut seen = Seen {
        seed: (initial, pose),
        last: None,
    };
    let mut recovery = None;
    let mut samples = Vec::with_capacity(frames.len());
    samples.push(sample_at(pose, frames[0], args.motion, extent));
    progress.completed.store(1, Ordering::Relaxed);
    for &frame in &frames[1..] {
        let image = image_at(frame)?;
        if [image.width, image.height] != dimensions {
            return Err("Tracking image dimensions changed during the analysis.".into());
        }
        let was_held = samples.last().is_some_and(|sample| sample.held);
        let correction = args.corrections.iter().find(|c| c.frame == frame);
        let mut prior = pose;
        let radius = if let Some(c) = correction {
            prior.center = project(c.center);
            [CORRECTION_RADIUS + SEARCH_STEP; 2]
        } else {
            extent.map(|d| d * 0.1)
        };
        let found = Search {
            patch: &patch,
            image: &image,
            prior,
            radius,
            recovery: was_held && correction.is_some(),
        }
        .fit();
        let (confidence, trusted) = patch.quality(&image, found);
        let judged = |pose, confidence| Sample {
            confidence,
            ..sample_at(pose, frame, args.motion, extent)
        };
        if correction.is_some() {
            let pose_carried = !trusted || !found.within(prior.center, [CORRECTION_RADIUS; 2]);
            pose = if pose_carried { prior } else { found };
            if !was_held {
                pose.center = prior.center;
            }
            patch.seed(&image, pose, frame)?;
            seen = Seen {
                seed: (image, pose),
                last: None,
            };
            recovery = None;
            samples.push(Sample {
                pose_carried,
                ..judged(pose, confidence)
            });
        } else if trusted {
            pose = found;
            seen.last = Some((image, pose));
            recovery = None;
            samples.push(judged(pose, confidence));
        } else {
            samples.push(Sample {
                held: true,
                ..judged(pose, confidence)
            });
            let settle = |image: &RgbaImage, rough, reach| patch.settle(image, rough, reach);
            let start = || seen.recovery(&patch, args.motion, progress);
            if was_held
                && let Some(search) = running(&mut recovery, start)?
                && let Some((found, path)) = search.observe(&image, pose, settle, |pose| {
                    let (confidence, trusted) = patch.quality(&image, pose);
                    trusted.then(|| judged(pose, confidence))
                })?
            {
                pose = found;
                samples.truncate(samples.len() - path.len());
                samples.extend(path);
                seen.last = Some((image, pose));
                recovery = None;
            }
        }
        progress.completed.store(samples.len(), Ordering::Relaxed);
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_search_rejects_a_turn_that_pushes_an_unsampled_corner_outside() {
        let image = RgbaImage {
            width: 384,
            height: 216,
            pixels: vec![0; 384 * 216 * 4],
        };
        let mut patch = Patch::new([384.0, 216.0], [1500, 1100]);
        let pose = Pose {
            center: [330.0, 196.0],
            scale: 1.0,
            degrees: 16.0,
        };
        patch.colors = patch.read(&image, pose).unwrap();
        let stride = (patch.points.len() / 100).next_power_of_two();
        let cost = |p| patch.cost(&image, p, stride, f64::INFINITY);
        assert!(cost(pose).is_finite());
        assert!(cost(pose.moved(1, 1.0)).is_infinite());
    }
}
