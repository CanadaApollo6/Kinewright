use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use kinewright_core::{
    AgentCancel, Analysis, Clip, ClipContent, ClipId, Document, Effect, MASK_MOTION_SCALE,
    RgbaImage, TimeCode, TrackKind, unkeyed_picture,
};
use kinewright_media::SessionMedia;

const MAX_THUMB_WIDTH: u32 = 256;
const SEARCH_RADIUS_PERCENT: u32 = 10;
const MAX_GRID_SAMPLES_PER_AXIS: u32 = 32;
const MIN_TEMPLATE_SAMPLES: usize = 9;
const MIN_TEMPLATE_WEIGHT: f64 = 6.0;
const MIN_VISIBLE_SHAPE_SHARE: f64 = 0.25;
const MIN_OVERLAP_SAMPLES: usize = 4;
const MIN_OVERLAP_SHARE: f64 = 0.50;
const MIN_CONTRAST: f64 = 0.03;
const MIN_ZNCC: f64 = 0.70;
const MAX_MEAN_SAD: f64 = 0.20;
const MIN_MASK_SIZE_PERCENT: i64 = 1;
const MAX_MASK_SIZE_PERCENT: i64 = 75;
const OPAQUE_ALPHA: f64 = 0.5;
const SAD_PENALTY: f64 = 0.25;
const DIST_PENALTY: f64 = 1.0e-4;

mod fit;

type Motion = [i64; 8];
type Positions = Vec<(TimeCode, Motion)>;
type Tracked = Result<Positions, String>;

#[derive(Clone, Copy)]
pub(super) enum TrackMode {
    Position,
    Similarity,
    Plane,
}

struct TrackPlan {
    start: TimeCode,
    last: TimeCode,
    shape: MaskShape,
    motion: Motion,
    mode: TrackMode,
}

enum Outline {
    Box,
    Oval,
    Path(Vec<[f64; 2]>),
}

struct MaskShape {
    outline: Outline,
    center_percent: [i64; 2],
    size_percent: [i64; 2],
    feather: f64,
}

#[derive(Clone, Copy)]
struct Sample {
    dx: f64,
    dy: f64,
    weight: f64,
    rgb: [f64; 3],
}

struct Template {
    samples: Vec<Sample>,
    weight_sum: f64,
}

#[derive(Clone, Copy)]
struct MatchScore {
    center: [f64; 2],
    zncc: f64,
    mean_sad: f64,
    score: f64,
}

pub(super) struct MaskTrack {
    task: JoinHandle<Tracked>,
    cancel: AgentCancel,
    progress: Arc<AtomicU64>,
}

impl MaskTrack {
    pub fn begin(
        media: Arc<SessionMedia>,
        document: Arc<Document>,
        clip: ClipId,
        at: TimeCode,
        values: [i64; 7],
        mode: TrackMode,
        backward: bool,
    ) -> Result<Self, String> {
        if document.resolution.0 == 0 || document.resolution.1 == 0 {
            return Err("Project resolution is empty".into());
        }
        let shot = find_video_clip(&document, clip)?;
        let last = check_clip(&document, shot, at, backward)?;
        let local = at
            .checked_sub(shot.timeline_start)
            .ok_or("Frame outside the clip")?;
        let evaluated = shot
            .effects
            .iter()
            .find(|e| e.name == "mask")
            .map(|effect| effect.evaluated_at(local));
        let motion = evaluated
            .as_ref()
            .map(kinewright_core::mask_motion)
            .unwrap_or(kinewright_core::MASK_MOTION_IDENTITY);
        let plan = TrackPlan {
            start: at,
            last,
            shape: validate_mask(evaluated.as_ref(), values)?,
            motion,
            mode,
        };
        let isolated = Arc::new(isolate_clip(&document, clip)?);
        let cancel = AgentCancel::default();
        let stop = cancel.clone();
        let progress = Arc::new(AtomicU64::new(0));
        let done = Arc::clone(&progress);
        let task = thread::Builder::new()
            .name("mask track".into())
            .spawn(move || {
                stop.scope(|| track_frames(media.as_ref(), &isolated, plan, &stop, done.as_ref()))
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            task,
            cancel,
            progress,
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn finish(self) -> Result<Option<Positions>, String> {
        let tracked = self
            .task
            .join()
            .unwrap_or_else(|_| Err("Mask tracking stopped unexpectedly".into()));
        if self.cancel.is_cancelled() {
            Ok(None)
        } else {
            tracked.map(Some)
        }
    }

    pub fn progress(&self) -> u64 {
        self.progress.load(Ordering::Acquire).min(100)
    }
}

fn validate_mask(effect: Option<&Effect>, values: [i64; 7]) -> Result<MaskShape, String> {
    let [shape_token, cx, cy, width, height, feather, invert] = values;
    let outline = match shape_token {
        1 => Outline::Box,
        2 => Outline::Oval,
        kinewright_core::MASK_PATH_SHAPE_TOKEN => {
            let knots = effect
                .and_then(kinewright_core::mask_path)
                .ok_or("Mask path unavailable")?;
            Outline::Path(
                kinewright_core::mask_path_vertices(&knots)
                    .into_iter()
                    .map(|point| point.map(f64::from))
                    .collect(),
            )
        }
        _ => return Err("Choose a mask to track".into()),
    };
    if !(0..=100).contains(&cx) || !(0..=100).contains(&cy) {
        return Err("Mask center must be in 0..=100 percent".into());
    }
    if !(MIN_MASK_SIZE_PERCENT..=MAX_MASK_SIZE_PERCENT).contains(&width)
        || !(MIN_MASK_SIZE_PERCENT..=MAX_MASK_SIZE_PERCENT).contains(&height)
    {
        return Err("Reduce mask width and height to 75% or less".into());
    }
    if !(0..=100).contains(&feather) {
        return Err("Mask feather must be in 0..=100 percent".into());
    }
    if !(0..=1).contains(&invert) {
        return Err("Mask invert must be 0 or 1".into());
    }
    Ok(MaskShape {
        outline,
        center_percent: [cx, cy],
        size_percent: [width, height],
        feather: feather as f64 / 100.0,
    })
}

fn find_video_clip(document: &Document, clip: ClipId) -> Result<&Clip, String> {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .find(|candidate| candidate.id == clip)
        .ok_or_else(|| "Select a video clip".into())
}

fn check_clip(
    document: &Document,
    shot: &Clip,
    at: TimeCode,
    backward: bool,
) -> Result<TimeCode, String> {
    match shot.content {
        ClipContent::Media | ClipContent::Composite(_) => {}
        ClipContent::Adjustment => return Err("Adjustment clips have no picture".into()),
        ClipContent::Solid(_) => return Err("Solid clips have no detail to track".into()),
        ClipContent::Freeze(_) => return Err("Freeze clips have no motion to track".into()),
        ClipContent::Title(_)
        | ClipContent::Shape(_)
        | ClipContent::Particles(_)
        | ClipContent::Model(_)
        | ClipContent::SampleAudio(_) => {
            return Err("Mask tracking requires a video clip".into());
        }
    }
    let duration = document.clip_duration(shot).map_err(|e| e.to_string())?;
    let end = shot
        .timeline_start
        .0
        .checked_add(duration.0)
        .ok_or("Clip range overflows")?;
    if duration.0 <= 0 || at.0 < shot.timeline_start.0 || at.0 >= end {
        return Err("Move the playhead onto the clip".into());
    }
    let last = if backward {
        shot.timeline_start
    } else {
        TimeCode(end - 1)
    };
    if at == last {
        return Err("No frames left in this direction".into());
    }
    Ok(last)
}

fn isolate_clip(document: &Document, clip: ClipId) -> Result<Document, String> {
    let mut isolated = unkeyed_picture(document, clip).ok_or("Select a video clip")?;
    isolated.motion_tracks.clear();
    if let Some(target) = isolated
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|candidate| candidate.id == clip)
    {
        target.parent = None;
        for effect in &mut target.effects {
            if effect.name == "transform" {
                effect.enabled = false;
                effect.enabled_curve = None;
            }
        }
    }
    Ok(isolated)
}

fn track_frames(
    media: &dyn Analysis,
    isolated: &Arc<Document>,
    plan: TrackPlan,
    cancel: &AgentCancel,
    progress: &AtomicU64,
) -> Tracked {
    let TrackPlan {
        start,
        last,
        shape,
        motion,
        mode,
    } = plan;
    let total = last.0.abs_diff(start.0) + 1;
    let cancelled = || Err("Mask tracking cancelled".to_string());
    if cancel.is_cancelled() {
        return cancelled();
    }
    let first = media
        .thumbnail_for_document(Arc::clone(isolated), start, MAX_THUMB_WIDTH)
        .map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return cancelled();
    }
    validate_image(&first)?;
    let size = [first.width, first.height];
    let anchor = Anchor::new(size, &shape, motion)?;
    let grid = anchor.probes(&shape);
    let mut tracker = match mode {
        TrackMode::Position => Matcher::Position(Tracker::new(&first, anchor.center, &grid)?),
        TrackMode::Similarity | TrackMode::Plane => {
            let probes: Vec<_> = grid.iter().map(|p| [p.dx, p.dy, p.weight]).collect();
            Matcher::Fitted(Box::new(fit::Tracker::new(
                &first,
                anchor.center,
                &probes,
                matches!(mode, TrackMode::Plane),
            )?))
        }
    };
    let mut out = vec![(start, motion)];
    let mut at = start;
    set_progress(progress, 1, total);
    while at != last {
        if cancel.is_cancelled() {
            return cancelled();
        }
        at.0 += if last < start { -1 } else { 1 };
        let image = media
            .thumbnail_for_document(Arc::clone(isolated), at, MAX_THUMB_WIDTH)
            .map_err(|e| e.to_string())?;
        if cancel.is_cancelled() {
            return cancelled();
        }
        validate_image(&image)?;
        if [image.width, image.height] != size {
            return Err("Video frame size changed while tracking".into());
        }
        let delta = match &mut tracker {
            Matcher::Position(translator) => {
                let [x, y] = translator.step(&image, cancel)?;
                [
                    x - anchor.center[0],
                    y - anchor.center[1],
                    1.,
                    0.,
                    0.,
                    1.,
                    0.,
                    0.,
                ]
            }
            Matcher::Fitted(fit) => fit.step(&image, cancel)?,
        };
        if cancel.is_cancelled() {
            return cancelled();
        }
        out.push((at, anchor.compose(delta)?));
        set_progress(progress, out.len() as u64, total);
    }
    if last < start {
        out.reverse();
    }
    Ok(out)
}

fn set_progress(progress: &AtomicU64, completed: u64, total: u64) {
    let pct = completed
        .saturating_mul(100)
        .checked_div(total)
        .unwrap_or(100)
        .min(100);
    progress.store(pct, Ordering::Release);
}

fn validate_image(image: &RgbaImage) -> Result<(), String> {
    let expected = usize::try_from(image.width)
        .ok()
        .and_then(|w| {
            usize::try_from(image.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|px| px.checked_mul(4));
    if image.width < 2 || image.height < 2 || expected != Some(image.pixels.len()) {
        return Err("Incomplete picture".into());
    }
    Ok(())
}

enum Matcher {
    Position(Tracker),
    Fitted(Box<fit::Tracker>),
}

struct Anchor {
    center: [f64; 2],
    size: [u32; 2],
    map: [f64; 8],
    extent: [f64; 2],
}

impl Anchor {
    fn new(size: [u32; 2], shape: &MaskShape, motion: Motion) -> Result<Self, String> {
        let base = percent_to_center(shape.center_percent, size);
        let map = std::array::from_fn(|i| motion[i] as f64 / MASK_MOTION_SCALE[i] as f64);
        let mut extent = shape.size_percent.map(|n| n as f64 / 200.);
        if let Outline::Path(vertices) = &shape.outline {
            for axis in 0..2 {
                extent[axis] *= vertices.iter().map(|p| p[axis].abs()).fold(0., f64::max);
            }
        }
        let anchor = Self {
            center: [0, 1].map(|i| base[i] + f64::from(size[i]) * map[i]),
            size,
            map,
            extent,
        };
        anchor.check(map)?;
        Ok(anchor)
    }

    fn check(&self, [tx, ty, a, b, c, d, p, q]: [f64; 8]) -> Result<(), String> {
        if a * d - b * c < 0.0001
            || p.abs() * self.extent[0] + q.abs() * self.extent[1] > 0.95
            || tx.abs() > 1.
            || ty.abs() > 1.
            || [tx, ty, a, b, c, d, p, q]
                .iter()
                .any(|v| !v.is_finite() || v.abs() > 16.)
        {
            return Err("Lost track of the mask region".into());
        }
        Ok(())
    }

    fn probes(&self, shape: &MaskShape) -> Vec<Probe> {
        let mut grid = probes(self.size, shape);
        let [_, _, a, b, c, d, p, q] = self.map;
        let [w, h] = self.size.map(f64::from);
        for probe in &mut grid {
            let (x, y) = (probe.dx / w, probe.dy / h);
            let z = 1. + p * x + q * y;
            probe.dx = w * (a * x + b * y) / z;
            probe.dy = h * (c * x + d * y) / z;
        }
        grid
    }

    fn compose(&self, [dx, dy, a, b, c, d, p, q]: [f64; 8]) -> Result<Motion, String> {
        let [w, h] = self.size.map(f64::from);
        let [tx, ty, xx, xy, yx, yy, px, py] = self.map;
        let (b, c, p, q) = (b * h / w, c * w / h, p * w, q * h);
        let next = [
            tx + dx / w,
            ty + dy / h,
            a * xx + b * yx,
            a * xy + b * yy,
            c * xx + d * yx,
            c * xy + d * yy,
            px + p * xx + q * yx,
            py + p * xy + q * yy,
        ];
        self.check(next)?;
        Ok(std::array::from_fn(|i| {
            (next[i] * MASK_MOTION_SCALE[i] as f64).round() as i64
        }))
    }
}

struct Tracker {
    size: [u32; 2],
    center: [f64; 2],
    anchor: Template,
    radius: [i32; 2],
}

impl Tracker {
    fn new(first: &RgbaImage, center: [f64; 2], grid: &[Probe]) -> Result<Self, String> {
        let size = [first.width, first.height];
        let anchor = extract_template(first, center, grid)?;
        let radius = size.map(|extent| {
            i32::try_from(
                extent
                    .saturating_mul(SEARCH_RADIUS_PERCENT)
                    .div_ceil(100)
                    .max(1),
            )
            .unwrap_or(i32::MAX)
        });
        Ok(Self {
            size,
            center,
            anchor,
            radius,
        })
    }

    fn step(&mut self, current: &RgbaImage, cancel: &AgentCancel) -> Result<[f64; 2], String> {
        let hit = search_template(
            current,
            &self.anchor,
            self.center,
            self.radius,
            self.anchor.weight_sum * MIN_OVERLAP_SHARE,
            cancel,
        )?
        .ok_or("Lost track of the mask region")?;
        self.center = clamp_center(hit.center, self.size);
        Ok(self.center)
    }
}

fn percent_to_center(percent: [i64; 2], size: [u32; 2]) -> [f64; 2] {
    [0, 1].map(|axis| (percent[axis] as f64 / 100.0) * f64::from(size[axis]) - 0.5)
}

fn clamp_center(center: [f64; 2], size: [u32; 2]) -> [f64; 2] {
    [0, 1].map(|axis| center[axis].clamp(-0.5, f64::from(size[axis]) - 0.5))
}

fn path_depth(vertices: &[[f64; 2]], x: f64, y: f64) -> f64 {
    let mut inside = false;
    let mut squared = f64::INFINITY;
    for (&[ax, ay], &[bx, by]) in vertices.iter().zip(vertices.iter().cycle().skip(1)) {
        let (dx, dy) = (bx - ax, by - ay);
        let length = dx * dx + dy * dy;
        if length == 0.0 {
            continue;
        }
        if (ay > y) != (by > y) && x < ax + dx * (y - ay) / dy {
            inside = !inside;
        }
        let t = (((x - ax) * dx + (y - ay) * dy) / length).clamp(0.0, 1.0);
        squared = squared.min((x - ax - dx * t).powi(2) + (y - ay - dy * t).powi(2));
    }
    if inside {
        squared.sqrt()
    } else {
        -squared.sqrt()
    }
}

fn shape_weight(x: f64, y: f64, outline: &Outline, feather: f64) -> f64 {
    let distance = match outline {
        Outline::Oval => x.hypot(y),
        Outline::Box => x.abs().max(y.abs()),
        Outline::Path(vertices) => 1.0 - path_depth(vertices, x, y),
    };
    if distance > 1.0 {
        return 0.0;
    }
    let f = feather * 0.5;
    if f <= 1.0e-5 {
        return 1.0;
    }
    let edge0 = (1.0 - f).max(0.0);
    let t = ((distance - edge0) / (1.0 - edge0)).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

fn grid_step(span: i32) -> i32 {
    let extent = u32::try_from(span.max(1)).unwrap_or(1);
    i32::try_from(
        extent
            .saturating_mul(2)
            .div_ceil(MAX_GRID_SAMPLES_PER_AXIS)
            .max(1),
    )
    .unwrap_or(1)
}

struct Probe {
    dx: f64,
    dy: f64,
    weight: f64,
}

fn probes(size: [u32; 2], mask: &MaskShape) -> Vec<Probe> {
    let [w, h] = [0, 1].map(|i| f64::from(size[i]) * mask.size_percent[i] as f64 / 200.0);
    let [(x, span_x), (y, span_y)] = [0, 1].map(|axis| {
        let half = [w, h][axis];
        let Outline::Path(points) = &mask.outline else {
            return (0.0, half.ceil() as i32);
        };
        let (lo, hi) = points
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p[axis]), hi.max(p[axis]))
            });
        (
            (lo + hi) * half * 0.5,
            ((hi - lo) * half * 0.5).ceil() as i32,
        )
    });
    let step_x = grid_step(span_x);
    let step_y = grid_step(span_y);
    let count_x = span_x / step_x;
    let count_y = span_y / step_y;
    let mut grid = Vec::new();
    for ky in -count_y..=count_y {
        let dy = y + f64::from(ky * step_y);
        for kx in -count_x..=count_x {
            let dx = x + f64::from(kx * step_x);
            let weight = shape_weight(dx / w, dy / h, &mask.outline, mask.feather);
            if weight > 1.0e-4 {
                grid.push(Probe { dx, dy, weight });
            }
        }
    }
    grid
}

fn extract_template(
    image: &RgbaImage,
    center: [f64; 2],
    grid: &[Probe],
) -> Result<Template, String> {
    let mut samples = Vec::with_capacity(grid.len());
    let mut weight_sum = 0.0;
    let mut shape_weight_sum = 0.0;
    for &Probe { dx, dy, weight } in grid {
        shape_weight_sum += weight;
        if let Some(rgb) = sample_bilinear(image, center[0] + dx, center[1] + dy) {
            weight_sum += weight;
            samples.push(Sample {
                dx,
                dy,
                weight,
                rgb,
            });
        }
    }
    if samples.len() < MIN_TEMPLATE_SAMPLES || weight_sum < MIN_TEMPLATE_WEIGHT {
        return Err("Mask region is too small to track".into());
    }
    if weight_sum < shape_weight_sum * MIN_VISIBLE_SHAPE_SHARE {
        return Err("Mask region is mostly outside the visible picture".into());
    }
    if weighted_contrast(&samples, weight_sum) < MIN_CONTRAST {
        return Err("Mask region has too little detail to track".into());
    }
    Ok(Template {
        samples,
        weight_sum,
    })
}

fn weighted_contrast(samples: &[Sample], weight_sum: f64) -> f64 {
    if weight_sum <= 0.0 {
        return 0.0;
    }
    let mut mean = [0.0; 3];
    for sample in samples {
        for (avg, value) in mean.iter_mut().zip(sample.rgb) {
            *avg += sample.weight * value;
        }
    }
    for avg in &mut mean {
        *avg /= weight_sum;
    }
    let mut energy = 0.0;
    for sample in samples {
        for (value, avg) in sample.rgb.iter().zip(mean) {
            let diff = value - avg;
            energy += sample.weight * diff * diff;
        }
    }
    (energy / (weight_sum * 3.0)).sqrt()
}

fn search_template(
    image: &RgbaImage,
    template: &Template,
    prev_center: [f64; 2],
    radius: [i32; 2],
    min_weight: f64,
    cancel: &AgentCancel,
) -> Result<Option<MatchScore>, String> {
    let size = [image.width, image.height];
    let max_dist = f64::from(radius[0].saturating_add(radius[1])).max(1.0);
    let coarse_step =
        i32::try_from(radius[0].max(radius[1]).unsigned_abs().div_ceil(10).max(1)).unwrap_or(1);
    let mut best_coarse: Option<MatchScore> = None;
    let mut best_coarse_offset = [0_i32; 2];

    let consider = |ox: i32, oy: i32, best: &mut Option<MatchScore>, best_offset: &mut [i32; 2]| {
        let candidate = [
            prev_center[0] + f64::from(ox),
            prev_center[1] + f64::from(oy),
        ];
        if !in_center_bounds(candidate, size) {
            return;
        }
        let dist_norm = f64::from(ox.unsigned_abs().saturating_add(oy.unsigned_abs())) / max_dist;
        let Some(hit) = evaluate_candidate(image, template, candidate, min_weight, dist_norm, true)
        else {
            return;
        };
        if best.is_none_or(|cur| hit.score > cur.score) {
            *best = Some(hit);
            *best_offset = [ox, oy];
        }
    };

    for oy in axis_offsets(radius[1], coarse_step) {
        if cancel.is_cancelled() {
            return Err("Mask tracking cancelled".into());
        }
        for ox in axis_offsets(radius[0], coarse_step) {
            consider(ox, oy, &mut best_coarse, &mut best_coarse_offset);
        }
    }

    let mut best: Option<MatchScore> = None;
    let mut best_offset = [0_i32; 2];
    let mut refine_around = |anchor_offset: [i32; 2]| -> Result<(), String> {
        let min_x = anchor_offset[0].saturating_sub(coarse_step).max(-radius[0]);
        let max_x = anchor_offset[0].saturating_add(coarse_step).min(radius[0]);
        let min_y = anchor_offset[1].saturating_sub(coarse_step).max(-radius[1]);
        let max_y = anchor_offset[1].saturating_add(coarse_step).min(radius[1]);
        for oy in min_y..=max_y {
            if cancel.is_cancelled() {
                return Err("Mask tracking cancelled".into());
            }
            for ox in min_x..=max_x {
                consider(ox, oy, &mut best, &mut best_offset);
            }
        }
        Ok(())
    };

    if best_coarse.is_some() {
        refine_around(best_coarse_offset)?;
    }
    if best_coarse.is_none()
        || best_coarse_offset[0].abs() > coarse_step
        || best_coarse_offset[1].abs() > coarse_step
    {
        refine_around([0, 0])?;
    }

    let Some(mut winner) = best else {
        return Ok(None);
    };
    if winner.zncc < MIN_ZNCC || winner.mean_sad > MAX_MEAN_SAD {
        return Ok(None);
    }

    let shift_x = subpixel_shift(
        image,
        template,
        prev_center,
        best_offset,
        0,
        winner.zncc,
        min_weight,
    );
    let shift_y = subpixel_shift(
        image,
        template,
        prev_center,
        best_offset,
        1,
        winner.zncc,
        min_weight,
    );
    if shift_x != 0.0 || shift_y != 0.0 {
        let refined_center = clamp_center(
            [winner.center[0] + shift_x, winner.center[1] + shift_y],
            size,
        );
        if let Some(refined) =
            evaluate_candidate(image, template, refined_center, min_weight, 0.0, true)
            && refined.zncc >= winner.zncc
            && refined.mean_sad <= MAX_MEAN_SAD
        {
            winner = refined;
        }
    }
    Ok(Some(winner))
}

fn subpixel_shift(
    image: &RgbaImage,
    template: &Template,
    prev_center: [f64; 2],
    offset: [i32; 2],
    axis: usize,
    center_zncc: f64,
    min_weight: f64,
) -> f64 {
    let size = [image.width, image.height];
    let neighbor = |delta: i32| -> Option<f64> {
        let mut next = offset;
        next[axis] = next[axis].checked_add(delta)?;
        let candidate = [
            prev_center[0] + f64::from(next[0]),
            prev_center[1] + f64::from(next[1]),
        ];
        if !in_center_bounds(candidate, size) {
            return None;
        }
        evaluate_candidate(image, template, candidate, min_weight, 0.0, false).map(|m| m.zncc)
    };
    let (Some(minus), Some(plus)) = (neighbor(-1), neighbor(1)) else {
        return 0.0;
    };
    let denom = minus - 2.0 * center_zncc + plus;
    if denom >= -1.0e-6 {
        return 0.0;
    }
    ((minus - plus) / (2.0 * denom)).clamp(-0.5, 0.5)
}

fn axis_offsets(radius: i32, step: i32) -> Vec<i32> {
    let mut offsets = Vec::new();
    let mut value = -radius;
    while value < radius {
        offsets.push(value);
        value = value.saturating_add(step);
    }
    offsets.push(radius);
    if !offsets.contains(&0) {
        offsets.push(0);
    }
    offsets
}

fn in_center_bounds(center: [f64; 2], size: [u32; 2]) -> bool {
    center[0] >= -0.5
        && center[0] <= f64::from(size[0]) - 0.5
        && center[1] >= -0.5
        && center[1] <= f64::from(size[1]) - 0.5
}

fn evaluate_candidate(
    image: &RgbaImage,
    template: &Template,
    center: [f64; 2],
    min_weight: f64,
    dist_norm: f64,
    require_contrast: bool,
) -> Option<MatchScore> {
    let mut overlap_weight = 0.0;
    let mut overlap_count = 0_usize;
    let mut t_mean = [0.0; 3];
    let mut c_mean = [0.0; 3];
    let mut sad = 0.0;

    for sample in &template.samples {
        let Some(rgb) = sample_bilinear(image, center[0] + sample.dx, center[1] + sample.dy) else {
            continue;
        };
        overlap_weight += sample.weight;
        overlap_count += 1;
        for c in 0..3 {
            t_mean[c] += sample.weight * sample.rgb[c];
            c_mean[c] += sample.weight * rgb[c];
            sad += sample.weight * (sample.rgb[c] - rgb[c]).abs();
        }
    }

    if overlap_count < MIN_OVERLAP_SAMPLES || overlap_weight < min_weight {
        return None;
    }
    for c in 0..3 {
        t_mean[c] /= overlap_weight;
        c_mean[c] /= overlap_weight;
    }

    let mut t_energy = 0.0;
    let mut c_energy = 0.0;
    let mut dot = 0.0;
    for sample in &template.samples {
        let Some(rgb) = sample_bilinear(image, center[0] + sample.dx, center[1] + sample.dy) else {
            continue;
        };
        for c in 0..3 {
            let dt = sample.rgb[c] - t_mean[c];
            let dc = rgb[c] - c_mean[c];
            t_energy += sample.weight * dt * dt;
            c_energy += sample.weight * dc * dc;
            dot += sample.weight * dt * dc;
        }
    }

    let norm = overlap_weight * 3.0;
    if t_energy <= 0.0 || c_energy <= 0.0 {
        return None;
    }
    if require_contrast
        && ((t_energy / norm).sqrt() < MIN_CONTRAST || (c_energy / norm).sqrt() < MIN_CONTRAST)
    {
        return None;
    }
    let zncc = (dot / (t_energy * c_energy).sqrt()).clamp(-1.0, 1.0);
    let mean_sad = sad / norm;
    let score = zncc - SAD_PENALTY * mean_sad - DIST_PENALTY * dist_norm;
    Some(MatchScore {
        center,
        zncc,
        mean_sad,
        score,
    })
}

fn sample_bilinear(image: &RgbaImage, x: f64, y: f64) -> Option<[f64; 3]> {
    let max_x = f64::from(image.width - 1);
    let max_y = f64::from(image.height - 1);
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > max_x || y > max_y {
        return None;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    if fx == 0.0 && fy == 0.0 {
        let [r, g, b, a] = read_rgba(image, x0, y0)?;
        return (a >= OPAQUE_ALPHA).then_some([r, g, b]);
    }
    let x1 = (x0 + 1).min(image.width as usize - 1);
    let y1 = (y0 + 1).min(image.height as usize - 1);
    let corners = [
        (read_rgba(image, x0, y0)?, (1.0 - fx) * (1.0 - fy)),
        (read_rgba(image, x1, y0)?, fx * (1.0 - fy)),
        (read_rgba(image, x0, y1)?, (1.0 - fx) * fy),
        (read_rgba(image, x1, y1)?, fx * fy),
    ];
    let mut alpha = 0.0;
    let mut rgb = [0.0; 3];
    for ([r, g, b, a], w) in corners {
        let aw = a * w;
        alpha += aw;
        rgb[0] += r * aw;
        rgb[1] += g * aw;
        rgb[2] += b * aw;
    }
    if alpha < OPAQUE_ALPHA {
        return None;
    }
    Some(rgb.map(|channel| channel / alpha))
}

fn read_rgba(image: &RgbaImage, x: usize, y: usize) -> Option<[f64; 4]> {
    let start = y
        .checked_mul(image.width as usize)?
        .checked_add(x)?
        .checked_mul(4)?;
    let px = image.pixels.get(start..start + 4)?;
    Some([
        f64::from(px[0]) / 255.0,
        f64::from(px[1]) / 255.0,
        f64::from(px[2]) / 255.0,
        f64::from(px[3]) / 255.0,
    ])
}

#[cfg(test)]
mod tests;
