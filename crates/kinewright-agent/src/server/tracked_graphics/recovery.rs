//! Finds a lost subject again anywhere in the picture.
//!
//! Every error here is the mean colour difference from the original patch divided by the patch's
//! own contrast. Zero is identical and one is no better than a flat colour.

use super::{RgbaImage, Sample, TrackMotion, similarity::Pose, similarity::rounded};

/// The largest error a returning subject may have.
const LIMIT: f64 = 0.40;
/// How much worse every other place must be.
const MARGIN: f64 = 0.20;
/// Consecutive samples that must agree before the path leaves the hold.
const CONFIRM: usize = 4;
/// Smaller boxes hold too little detail to recognise across a whole picture.
const SMALLEST_SIDE: f64 = 8.0;
/// Turns further apart than this count as different answers.
const DISTINCT_DEGREES: f64 = 45.0;
const TURNS: u8 = 30;
const SCALES: [f64; 7] = [1.0, 0.8, 1.25, 0.65, 1.55, 0.5, 2.0];
/// Places compared at full detail in each picture.
const PLACES: usize = 6;
/// Points that settle whether a place deserves a full look.
const PROBE: usize = 16;

pub(super) struct Place {
    pub pose: Pose,
    pub error: f64,
}

/// A picture averaged down in square blocks.
struct Small {
    width: usize,
    height: usize,
    pixels: Vec<[i32; 3]>,
}

impl Small {
    fn new(image: &RgbaImage, factor: u32) -> Self {
        let factor = factor as usize;
        let [width, height] = [image.width, image.height].map(|side| side as usize / factor);
        let row = image.width as usize * 4;
        let area = i32::try_from(factor * factor).unwrap_or(1);
        let pixels = (0..width * height)
            .map(|at| {
                let start = at / width * factor * row + at % width * factor * 4;
                let mut sum = [0; 3];
                for line in 0..factor {
                    let from = start + line * row;
                    for pixel in image.pixels[from..from + factor * 4].as_chunks::<4>().0 {
                        for (total, &value) in sum.iter_mut().zip(pixel) {
                            *total += i32::from(value);
                        }
                    }
                }
                sum.map(|total| total / area)
            })
            .collect();
        Self {
            width,
            height,
            pixels,
        }
    }

    /// The offsets of the patch points, and the block ranges that keep all of them inside.
    fn layout(&self, points: &[[f64; 2]], pose: Pose, factor: f64) -> Option<Layout> {
        let project = Pose {
            center: [0.0; 2],
            ..pose
        }
        .project();
        let points: Vec<_> = points
            .iter()
            .map(|&point| project(point).map(|v| rounded(v / factor)))
            .collect();
        let range = |axis: usize, size: usize| {
            let values = || points.iter().map(|point| point[axis]);
            let first = usize::try_from(-values().min()?).ok()?;
            let last = size.checked_sub(1 + usize::try_from(values().max()?).ok()?)?;
            (first <= last).then_some(first..=last)
        };
        let columns = range(0, self.width)?;
        let rows = range(1, self.height)?;
        let width = i32::try_from(self.width).ok()?;
        let offsets = points
            .iter()
            .map(|&[x, y]| isize::try_from(y * width + x).ok())
            .collect::<Option<_>>()?;
        Some(Layout {
            columns,
            rows,
            offsets,
        })
    }
}

struct Layout {
    columns: std::ops::RangeInclusive<usize>,
    rows: std::ops::RangeInclusive<usize>,
    offsets: Vec<isize>,
}

/// One gap in a track, from the second lost sample until the subject is found.
pub(super) struct Recovery {
    motion: TrackMotion,
    half: [f64; 2],
    factor: u32,
    points: Vec<[f64; 2]>,
    colors: Vec<[i32; 3]>,
    /// The summed difference at which a place looks no better than a flat colour.
    ceiling: i32,
    /// The share of `ceiling` that the first points may use.
    probe: i32,
    /// The best place that was not the subject while the subject was in view.
    rival: f64,
    trail: Vec<(Pose, Sample)>,
}

impl Recovery {
    /// `half` is half the box in preview pixels at the subject's starting size.
    pub(super) fn new(
        seed: &RgbaImage,
        pose: Pose,
        half: [f64; 2],
        motion: TrackMotion,
    ) -> Option<Self> {
        let side = 2.0 * half[0].min(half[1]) + 1.0;
        if side < SMALLEST_SIDE {
            return None;
        }
        let factor = rounded(side / 6.0).clamp(2, 4);
        let blocks = half.map(|h| rounded(h / f64::from(factor)).clamp(1, 5));
        let axis = |i: usize| {
            let n = blocks[i];
            (-n..=n).map(move |x| f64::from(x) * half[i] / f64::from(n))
        };
        let mut points: Vec<_> = axis(1).flat_map(|y| axis(0).map(move |x| [x, y])).collect();
        // Spread neighbouring points apart so a poor place is dropped early.
        let count = points.len();
        let stride = [37, 41].into_iter().find(|s| !count.is_multiple_of(*s))?;
        points = (0..count).map(|i| points[i * stride % count]).collect();
        let factor = u32::try_from(factor).ok()?;
        let small = Small::new(seed, factor);
        let project = pose.project();
        let colors: Vec<_> = points
            .iter()
            .map(|&point| {
                let [x, y] = project(point).map(|v| {
                    let block = (v - middle(factor)) / f64::from(factor);
                    usize::try_from(rounded(block)).unwrap_or_default()
                });
                small.pixels[y.min(small.height - 1) * small.width + x.min(small.width - 1)]
            })
            .collect();
        let count = i32::try_from(count).ok()?;
        let mean = [0, 1, 2].map(|i| colors.iter().map(|c| c[i]).sum::<i32>() / count);
        let ceiling: i32 = colors.iter().map(|&color| difference(color, mean)).sum();
        let probe = i32::try_from(PROBE).ok()?.min(count);
        Some(Self {
            motion,
            half,
            factor,
            points,
            colors,
            ceiling,
            probe: ceiling / count * probe,
            rival: f64::INFINITY,
            trail: Vec::new(),
        })
    }

    /// Record how closely anything else resembled the subject in a picture that shows it.
    pub(super) fn compare(
        &mut self,
        image: &RgbaImage,
        subject: Pose,
        refine: impl Fn(&RgbaImage, Pose) -> Place,
    ) {
        let other = self
            .places(image, subject, refine)
            .into_iter()
            .find(|place| self.distinct(place.pose, subject));
        self.rival = self
            .rival
            .min(other.map_or(f64::INFINITY, |place| place.error));
    }

    /// Search one more picture. Returns the last pose and the samples from the frame where the
    /// subject returned, once enough pictures in a row agree.
    pub(super) fn observe(
        &mut self,
        image: &RgbaImage,
        prior: Pose,
        refine: impl Fn(&RgbaImage, Pose) -> Place,
        sample: impl FnOnce(Pose) -> Option<Sample>,
    ) -> Option<(Pose, Vec<Sample>)> {
        let last = self.trail.last().map_or(prior, |&(pose, _)| pose);
        let found = self.winner(image, prior, refine).and_then(|mut pose| {
            // Stay on the same turn, so a subject near half a revolution does not spin around.
            pose.degrees -= 360.0 * ((pose.degrees - last.degrees) / 360.0).round();
            Some((pose, sample(pose)?))
        });
        let Some((pose, sample)) = found else {
            self.trail.clear();
            return None;
        };
        let reach = [image.width, image.height].map(|side| f64::from(side) * 0.1);
        if !pose.follows(last, reach) {
            self.trail.clear();
        }
        self.trail.push((pose, sample));
        (self.trail.len() == CONFIRM)
            .then(|| (pose, self.trail.drain(..).map(|(_, s)| s).collect()))
    }

    fn winner(
        &self,
        image: &RgbaImage,
        prior: Pose,
        refine: impl Fn(&RgbaImage, Pose) -> Place,
    ) -> Option<Pose> {
        if self.rival < MARGIN {
            return None;
        }
        let places = self.places(image, prior, refine);
        let best = places.first()?;
        let next = places.get(1).map_or(f64::INFINITY, |place| place.error);
        (best.error <= LIMIT && best.error + MARGIN <= next.min(self.rival)).then_some(best.pose)
    }

    fn distinct(&self, a: Pose, b: Pose) -> bool {
        let scale = a.scale.min(b.scale);
        let turn = (a.degrees - b.degrees).rem_euclid(360.0);
        (0..2).any(|i| (a.center[i] - b.center[i]).abs() > self.half[i] * scale)
            || (self.motion.rotation() && turn.min(360.0 - turn) > DISTINCT_DEGREES)
    }

    /// Distinct places ordered by how closely they match at full detail.
    fn places(
        &self,
        image: &RgbaImage,
        prior: Pose,
        refine: impl Fn(&RgbaImage, Pose) -> Place,
    ) -> Vec<Place> {
        let mut rough = self.scan(&Small::new(image, self.factor), prior);
        rough.sort_unstable_by_key(|&(sum, _)| sum);
        let mut kept: Vec<Pose> = Vec::new();
        for (_, pose) in rough {
            if kept.iter().all(|&other| self.distinct(pose, other)) {
                kept.push(pose);
                if kept.len() == PLACES {
                    break;
                }
            }
        }
        let mut places: Vec<_> = kept.into_iter().map(|pose| refine(image, pose)).collect();
        places.sort_by(|a, b| a.error.total_cmp(&b.error));
        let mut result: Vec<Place> = Vec::new();
        for place in places {
            if result
                .iter()
                .all(|other| self.distinct(place.pose, other.pose))
            {
                result.push(place);
            }
        }
        result
    }

    /// The best pose in every block of the picture, separately for each quarter of a turn.
    fn scan(&self, small: &Small, prior: Pose) -> Vec<(i32, Pose)> {
        let area = small.width * small.height;
        let mut best = vec![(self.ceiling, prior); area * 4];
        for (sector, pose) in self.poses(prior) {
            let Some(layout) = small.layout(&self.points, pose, f64::from(self.factor)) else {
                continue;
            };
            for y in layout.rows {
                for x in layout.columns.clone() {
                    let at = y * small.width + x;
                    let cell = &mut best[sector * area + at];
                    let sum = self.sum(small, at, &layout.offsets, cell.0);
                    if sum < cell.0 {
                        *cell = (sum, pose);
                    }
                }
            }
        }
        best.into_iter()
            .zip(
                (0..small.height)
                    .flat_map(|y| (0..small.width).map(move |x| [x, y]))
                    .cycle(),
            )
            .filter(|((sum, _), _)| *sum < self.ceiling)
            .map(|((sum, pose), at)| {
                let center = at.map(|block| {
                    let block = u32::try_from(block).unwrap_or_default();
                    f64::from(block * self.factor) + middle(self.factor)
                });
                (sum, Pose { center, ..pose })
            })
            .collect()
    }

    /// Every size and angle the selected channels allow, with its quarter of a turn.
    fn poses(&self, prior: Pose) -> impl Iterator<Item = (usize, Pose)> {
        let turns: u8 = if self.motion.rotation() { TURNS } else { 1 };
        let scales = if self.motion.scale() { SCALES.len() } else { 1 };
        (0..turns).flat_map(move |turn| {
            let turned = f64::from(turn) * 360.0 / f64::from(TURNS);
            let turned = if turned > 180.0 {
                turned - 360.0
            } else {
                turned
            };
            SCALES[..scales]
                .iter()
                .map(move |scale| Pose {
                    scale: prior.scale * scale,
                    degrees: prior.degrees + turned,
                    ..prior
                })
                .filter(|pose| (0.1..=10.0).contains(&pose.scale))
                .map(move |pose| (usize::from(turn * 4 / TURNS), pose))
        })
    }

    /// The summed difference at a block, or more than `limit` when it cannot do better.
    fn sum(&self, small: &Small, at: usize, offsets: &[isize], limit: i32) -> i32 {
        let add = |sum: i32, (&offset, &color): (&isize, &[i32; 3])| {
            sum + difference(small.pixels[at.wrapping_add_signed(offset)], color)
        };
        let (first, rest) = offsets.split_at(PROBE.min(offsets.len()));
        let probed = first.iter().zip(&self.colors).fold(0, add);
        if probed >= self.probe {
            return i32::MAX;
        }
        let mut sum = probed;
        for pair in rest.iter().zip(&self.colors[first.len()..]) {
            sum = add(sum, pair);
            if sum >= limit {
                break;
            }
        }
        sum
    }
}

/// The middle of a block, in pixels from its first pixel.
fn middle(factor: u32) -> f64 {
    f64::from(factor - 1) / 2.0
}

fn difference(a: [i32; 3], b: [i32; 3]) -> i32 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()
}
