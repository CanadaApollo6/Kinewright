//! Finds a lost subject again anywhere in the picture.
//!
//! Every error here is the mean colour difference from the original patch divided by the patch's
//! own contrast. Zero is identical and one is no better than a flat colour.

use super::{
    RgbaImage, Sample, TrackMotion, TrackingProgress, similarity::Pose, similarity::rounded,
};

/// The largest error a returning subject may have.
const LIMIT: f64 = 0.40;
/// How much worse every other place must be.
const MARGIN: f64 = 0.20;
/// Consecutive samples that must agree before the path leaves the hold.
const CONFIRM: usize = 4;
/// Smaller boxes hold too little detail to recognise across a whole picture.
const SMALLEST_SIDE: f64 = 8.0;
/// Pixels in the widest usual picture, 16:9. A taller one is searched in larger blocks.
const WIDE_PICTURE: u32 = 384 * 216;
/// Turns further apart than this count as different answers.
const DISTINCT_DEGREES: f64 = 45.0;
const TURNS: u8 = 30;
const SCALES: [f64; 7] = [1.0, 0.8, 1.25, 0.65, 1.55, 0.5, 2.0];
/// Places compared at full detail in each picture.
const PLACES: usize = 6;
/// The same, when the first ones all turn out to be the same place.
const MOST_PLACES: usize = 48;
/// Points that settle whether a place deserves a full look.
const PROBE: usize = 16;

#[derive(Clone, Copy)]
pub(super) struct Place {
    pub pose: Pose,
    pub error: f64,
}

/// Where the subject is now and the samples since it returned, once it was found.
pub(super) type Found<P> = Result<Option<(P, Vec<Sample>)>, String>;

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

/// The search for this gap, started on first use. There is none for a box without enough detail.
pub(super) fn running<'a, 'b>(
    recovery: &'b mut Option<Recovery<'a>>,
    start: impl FnOnce() -> Result<Option<Recovery<'a>>, String>,
) -> Result<Option<&'b mut Recovery<'a>>, String> {
    if recovery.is_none() {
        *recovery = start()?;
    }
    Ok(recovery.as_mut())
}

/// One gap in a track, from the second lost sample until the subject is found.
pub(super) struct Recovery<'a> {
    progress: &'a TrackingProgress,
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

impl<'a> Recovery<'a> {
    /// `half` is half the box in preview pixels at the subject's starting size, and `scale` is
    /// its size when it was last seen.
    pub(super) fn new(
        seed: &RgbaImage,
        pose: Pose,
        scale: f64,
        half: [f64; 2],
        motion: TrackMotion,
        progress: &'a TrackingProgress,
    ) -> Option<Self> {
        let mut factor = rounded(shortest_side(half) / 6.0).clamp(2, 4);
        // Search at most half as many blocks again as a wide picture has.
        let most = WIDE_PICTURE * 3 / 2 / factor.unsigned_abs().pow(2);
        while (seed.width / factor.unsigned_abs()) * (seed.height / factor.unsigned_abs()) > most {
            factor += 1;
        }
        if !detailed(half, pose.scale.min(scale), factor) {
            return None;
        }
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
            progress,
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

    /// How far a place can be from the middle of the nearest block that was searched, counting
    /// the pixels past the last whole block.
    fn reach(&self) -> u32 {
        (2 * self.factor - 1).max(self.factor + 2)
    }

    /// Record how closely anything else resembled the subject in a picture that shows it.
    pub(super) fn compare(
        &mut self,
        image: &RgbaImage,
        subject: Pose,
        refine: impl Fn(&RgbaImage, Pose, u32) -> Place,
    ) -> Result<(), String> {
        let known = Place {
            pose: subject,
            error: 0.0,
        };
        if self.rival >= MARGIN
            && let Some((_, other)) = self.rank(image, subject, Some(known), refine)?
        {
            self.rival = self.rival.min(other);
        }
        Ok(())
    }

    /// Search one more picture. Returns the last pose and the samples from the frame where the
    /// subject returned, once enough pictures in a row agree.
    pub(super) fn observe(
        &mut self,
        image: &RgbaImage,
        prior: Pose,
        refine: impl Fn(&RgbaImage, Pose, u32) -> Place,
        sample: impl FnOnce(Pose) -> Option<Sample>,
    ) -> Found<Pose> {
        self.observe_with_local(image, prior, None, refine, sample)
    }

    pub(super) fn observe_with_local(
        &mut self,
        image: &RgbaImage,
        prior: Pose,
        local: Option<Place>,
        refine: impl Fn(&RgbaImage, Pose, u32) -> Place,
        sample: impl FnOnce(Pose) -> Option<Sample>,
    ) -> Found<Pose> {
        let Some(best) = self.winner(image, prior, local, refine)? else {
            self.trail.clear();
            return Ok(None);
        };
        let found = best.pose;
        let nearest_turn = |last: Pose| Pose {
            degrees: found.degrees - 360.0 * ((found.degrees - last.degrees) / 360.0).round(),
            ..found
        };
        let next = self.trail.last().and_then(|&(last, _)| {
            let reach = [image.width, image.height].map(|side| f64::from(side) * 0.1);
            let pose = nearest_turn(last);
            pose.follows(last, reach).then_some(pose)
        });
        if let Some(nearby) = local
            && !self.distinct(nearby.pose, found)
            && (best.error > LIMIT || next.is_none())
        {
            self.trail.clear();
            return Ok(sample(found).map(|point| (found, vec![point])));
        }
        if best.error > LIMIT || !detailed(self.half, found.scale, self.factor.cast_signed()) {
            self.trail.clear();
            return Ok(None);
        }
        let pose = next.unwrap_or_else(|| {
            self.trail.clear();
            nearest_turn(prior)
        });
        let Some(sample) = sample(pose) else {
            self.trail.clear();
            return Ok(None);
        };
        self.trail.push((pose, sample));
        if self.trail.len() < CONFIRM {
            return Ok(None);
        }
        let mut path: Vec<_> = self.trail.drain(..).map(|(_, sample)| sample).collect();
        path[0].recovered = true;
        Ok(Some((pose, path)))
    }

    fn winner(
        &self,
        image: &RgbaImage,
        prior: Pose,
        local: Option<Place>,
        refine: impl Fn(&RgbaImage, Pose, u32) -> Place,
    ) -> Result<Option<Place>, String> {
        if self.rival < MARGIN {
            return Ok(None);
        }
        let ranked = self.rank(image, prior, local, refine)?;
        Ok(ranked
            .and_then(|(best, next)| (best.error + MARGIN <= next.min(self.rival)).then_some(best)))
    }

    fn distinct(&self, a: Pose, b: Pose) -> bool {
        let scale = a.scale.max(b.scale);
        let turn = (a.degrees - b.degrees).rem_euclid(360.0);
        (0..2).any(|i| (a.center[i] - b.center[i]).abs() > self.half[i] * scale)
            || (self.motion.rotation() && turn.min(360.0 - turn) > DISTINCT_DEGREES)
    }

    /// The subject's place, or the best one when that is unknown, and the error of the best other
    /// place. That error is zero when no other place was found but some were left unchecked.
    fn rank(
        &self,
        image: &RgbaImage,
        prior: Pose,
        initial: Option<Place>,
        refine: impl Fn(&RgbaImage, Pose, u32) -> Place,
    ) -> Result<Option<(Place, f64)>, String> {
        let mut rough = self.scan(&Small::new(image, self.factor), prior)?;
        rough.sort_unstable_by_key(|&(sum, _)| sum);
        let mut tried: Vec<Pose> = Vec::new();
        let mut places: Vec<Place> = initial.into_iter().collect();
        let mut ranked = initial.map(|place| (place, f64::INFINITY));
        for (_, pose) in rough {
            if !tried.iter().all(|&other| self.distinct(pose, other)) {
                continue;
            }
            if tried.len() >= PLACES
                && let Some((best, next)) = ranked
            {
                if next.is_finite() || (initial.is_none() && best.error > LIMIT) {
                    break;
                }
                if tried.len() == MOST_PLACES {
                    return Ok(Some((best, 0.0)));
                }
            }
            self.progress.check_cancelled()?;
            tried.push(pose);
            places.push(refine(image, pose, self.reach()));
            ranked = self.compared(&places);
        }
        if initial.is_some()
            && self.motion == TrackMotion::Position
            && let Some((best, _)) = ranked
            && !self.one_location(&places, best)
        {
            return Ok(Some((best, 0.0)));
        }
        Ok(ranked)
    }

    fn one_location(&self, places: &[Place], best: Place) -> bool {
        let mut low = best.pose.center;
        let mut high = low;
        for point in places
            .iter()
            .filter(|place| place.error < best.error + MARGIN)
        {
            for i in 0..2 {
                low[i] = low[i].min(point.pose.center[i]);
                high[i] = high[i].max(point.pose.center[i]);
            }
        }
        (0..2).all(|i| high[i] - low[i] <= self.half[i])
    }

    fn compared(&self, places: &[Place]) -> Option<(Place, f64)> {
        let best = *places.iter().min_by(|a, b| a.error.total_cmp(&b.error))?;
        let next = places
            .iter()
            .filter(|place| self.distinct(place.pose, best.pose))
            .map(|place| place.error)
            .fold(f64::INFINITY, f64::min);
        Some((best, next))
    }

    /// The best pose in every block of the picture, separately for each quarter of a turn.
    fn scan(&self, small: &Small, prior: Pose) -> Result<Vec<(i32, Pose)>, String> {
        let area = small.width * small.height;
        let mut best = vec![(self.ceiling, prior); area * 4];
        for (sector, pose) in self.poses(prior) {
            self.progress.check_cancelled()?;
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
        Ok(best
            .into_iter()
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
            .collect())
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
                .filter(|pose| {
                    (0.1..=10.0).contains(&pose.scale)
                        && detailed(self.half, pose.scale, self.factor.cast_signed())
                })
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

/// The shorter side of the box in preview pixels at its starting size.
fn shortest_side(half: [f64; 2]) -> f64 {
    2.0 * half[0].min(half[1]) + 1.0
}

/// Whether the box still has enough pixels and blocks at this size.
fn detailed(half: [f64; 2], scale: f64, factor: i32) -> bool {
    shortest_side(half) * scale >= SMALLEST_SIDE.max(2.0 * f64::from(factor))
}

/// The middle of a block, in pixels from its first pixel.
fn middle(factor: u32) -> f64 {
    f64::from(factor - 1) / 2.0
}

fn difference(a: [i32; 3], b: [i32; 3]) -> i32 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()
}

#[cfg(test)]
mod tests;
