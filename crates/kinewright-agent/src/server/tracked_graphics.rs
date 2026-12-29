use std::fmt::Write as _;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use kinewright_core::{
    Analysis, AutomationCurve, Clip, ClipContent, ClipId, Document, Keyframe,
    KeyframeInterpolation, Operation, Parents, RgbaImage, TimeCode, TimelineRevision, TrackKind,
    apply_batch, effect_descriptor,
};
use kinewright_media::{review_layer_can_reshape_below, review_layer_reshapes_below_at};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text,
    success_structured,
    tracking::{
        MAX_TRACKING_SAMPLES, Search, TrackingMatch, clamp_tracking_center, match_confidence,
        region_sad, track_template, tracking_isolation,
    },
};
use crate::motion::{motion_clip, new_motion_effect, resolve_motion_target};

mod recovery;
pub mod shared;
mod similarity;

use recovery::{Found, Place, Recovery, running};
use similarity::Pose;

const X: &str = "x_basis_points";
const Y: &str = "y_basis_points";
const SCALE: &str = "scale_fine_hundredths";
const ROTATION: &str = "rotation_centidegrees";
const PROXY_WIDTH: u32 = 384;
const MIN_CONTRAST: u16 = 4;

pub use kinewright_core::{MotionCorrection as Correction, MotionSample as Sample, TrackMotion};

fn channels(motion: TrackMotion) -> &'static [&'static str] {
    match motion {
        TrackMotion::Position => &[X, Y],
        TrackMotion::PositionScale => &[X, Y, SCALE],
        TrackMotion::PositionRotation => &[X, Y, ROTATION],
        TrackMotion::PositionScaleRotation => &[X, Y, SCALE, ROTATION],
    }
}

/// Track a subject over the full span of a graphic on a video track.
/// All points are [x, y] in output-frame basis points, from the top left.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackGraphicArgs {
    pub expected_revision: TimelineRevision,
    pub graphic_clip: ClipId,
    /// A different video layer covering the whole graphic.
    pub source_clip: ClipId,
    /// Subject centre at the graphic's first frame, [x, y] in 0..=10000.
    pub center: [u16; 2],
    /// Full template width and height in basis points, each 200..=5000.
    pub box_size: [u16; 2],
    /// Maximum gap, 1..=120 frames. At most 120 samples including endpoints and corrections.
    pub step_frames: u16,
    /// Up to 16 corrections in strictly increasing project frame order.
    #[serde(default)]
    pub corrections: Vec<Correction>,
    /// Defaults to position. For scale or rotation, box a distinctive asymmetric feature with detail across both axes.
    #[serde(default)]
    pub motion: TrackMotion,
    /// Permit replacing the selected fine position, fine scale and rotation curves.
    #[serde(default)]
    pub replace: bool,
}

struct TrackingInput<'a> {
    source_clip: ClipId,
    center: [u16; 2],
    box_size: [u16; 2],
    step_frames: u16,
    corrections: &'a [Correction],
    motion: TrackMotion,
}

impl<'a> From<&'a TrackGraphicArgs> for TrackingInput<'a> {
    fn from(args: &'a TrackGraphicArgs) -> Self {
        Self {
            source_clip: args.source_clip,
            center: args.center,
            box_size: args.box_size,
            step_frames: args.step_frames,
            corrections: &args.corrections,
            motion: args.motion,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubjectPose {
    pub center: [u16; 2],
    pub scale_basis_points: u32,
    pub rotation_centidegrees: i32,
}

impl SubjectPose {
    #[must_use]
    pub fn initial(center: [u16; 2]) -> Self {
        Self {
            center,
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
        }
    }
}

impl From<&Sample> for SubjectPose {
    fn from(sample: &Sample) -> Self {
        Self {
            center: sample.center,
            scale_basis_points: sample.scale_basis_points,
            rotation_centidegrees: sample.rotation_centidegrees,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphicPlan {
    pub samples: Vec<Sample>,
    pub operations: Vec<Operation>,
}

/// Cancellation and sample count for one tracking pass.
#[derive(Default)]
pub struct TrackingProgress {
    cancelled: AtomicBool,
    completed: AtomicUsize,
}

impl TrackingProgress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn set_completed(&self, count: usize) {
        self.completed.store(count, Ordering::Relaxed);
    }

    pub(super) fn check_cancelled(&self) -> Result<(), String> {
        if self.is_cancelled()
            || kinewright_core::AgentCancel::current().is_some_and(|token| token.is_cancelled())
        {
            return Err("Tracking cancelled.".into());
        }
        Ok(())
    }

    #[must_use]
    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::Relaxed)
    }
}

fn covers(document: &Document, clip: &Clip, first: TimeCode, last: TimeCode) -> bool {
    !matches!(clip.content, ClipContent::Adjustment)
        && clip.timeline_start <= first
        && document
            .clip_duration(clip)
            .ok()
            .and_then(|duration| clip.timeline_start.checked_add(duration))
            .is_some_and(|end| last < end)
        && clip.is_enabled_at(TimeCode(first.0 - clip.timeline_start.0))
        && clip.is_enabled_at(TimeCode(last.0 - clip.timeline_start.0))
        && !clip.enabled_curve.as_ref().is_some_and(|curve| {
            curve.keyframes.iter().any(|key| {
                key.value == 0
                    && clip
                        .timeline_start
                        .checked_add(key.at)
                        .is_some_and(|at| (first..=last).contains(&at))
            })
        })
}

/// Video layers available to track throughout this graphic in the current timeline.
#[must_use]
pub fn sources(document: &Document, graphic_clip: ClipId) -> Vec<ClipId> {
    let Ok((graphic, _)) = motion_clip(document, graphic_clip) else {
        return Vec::new();
    };
    let Some(end) = document
        .clip_duration(graphic)
        .ok()
        .and_then(|duration| graphic.timeline_start.checked_add(duration))
    else {
        return Vec::new();
    };
    if matches!(graphic.content, ClipContent::Adjustment) {
        return Vec::new();
    }
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .filter(|clip| {
            clip.id != graphic_clip
                && covers(document, clip, graphic.timeline_start, TimeCode(end.0 - 1))
        })
        .map(|clip| clip.id)
        .collect()
}

fn check_framing(
    document: &Document,
    source: ClipId,
    graphic: ClipId,
    first: TimeCode,
    last: TimeCode,
) -> Result<(), String> {
    let timeline = document.timeline();
    let parents = Parents::of(timeline, timeline.video_clips());
    let mut between = false;
    for track in document
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
    {
        let endpoint = track
            .clips
            .iter()
            .any(|c| c.id == source || c.id == graphic);
        if between {
            for clip in &track.clips {
                if clip.timeline_start > last || !review_layer_can_reshape_below(clip) {
                    continue;
                }
                let duration = document.clip_duration(clip).map_err(|e| e.to_string())?;
                let end = clip
                    .timeline_start
                    .checked_add(duration)
                    .ok_or("Layer end exceeds the timeline.")?;
                let span = first.0.max(clip.timeline_start.0)..end.0.min(last.0 + 1);
                if let Some(at) = span
                    .into_iter()
                    .find(|&f| review_layer_reshapes_below_at(&parents, clip, TimeCode(f)))
                {
                    return Err(format!(
                        "Clip {} changes the framing between the subject and graphic at frame {at}. Move the adjustment above both layers or remove the spatial transition.",
                        clip.id
                    ));
                }
            }
            if endpoint {
                break;
            }
        }
        between |= endpoint;
    }
    Ok(())
}

fn render(
    document: &Arc<Document>,
    analysis: &dyn Analysis,
    frame: TimeCode,
) -> Result<RgbaImage, String> {
    let image = analysis
        .thumbnail_for_document(Arc::clone(document), frame, PROXY_WIDTH)
        .map_err(|error| format!("Could not render frame {frame}. {error}"))?;
    if image.width < 3
        || image.height < 3
        || u64::from(image.width) * u64::from(image.height) != (image.pixels.len() / 4) as u64
        || !image.pixels.len().is_multiple_of(4)
    {
        return Err(format!("Invalid tracking image at frame {frame}."));
    }
    Ok(image)
}

pub(super) fn tracking_document(document: &Document, source_clip: ClipId) -> Document {
    let mut isolated = tracking_isolation(document, source_clip, None);
    let excluded: Vec<_> = shared::tracks(document)
        .flat_map(|(_, path)| &path.followers)
        .filter(|link| {
            link.clip == source_clip
                && !matches!(link.target, kinewright_core::MotionTarget::Graphic { .. })
        })
        .map(|link| link.effect)
        .collect();
    if let Some(clip) = isolated
        .tracks
        .iter_mut()
        .flat_map(|t| &mut t.clips)
        .find(|c| c.id == source_clip)
    {
        for effect in &mut clip.effects {
            if excluded.contains(&effect.id) {
                effect.enabled = false;
                effect.enabled_curve = None;
            }
        }
    }
    isolated
}

/// Render the isolated source for picking a subject on an absolute project frame.
///
/// # Errors
/// Returns an error for an unavailable source, frame or renderer.
pub fn preview(
    document: &Document,
    analysis: &dyn Analysis,
    source_clip: ClipId,
    frame: TimeCode,
) -> Result<RgbaImage, String> {
    let (clip, _) = motion_clip(document, source_clip).map_err(|error| error.to_string())?;
    if !covers(document, clip, frame, frame) {
        return Err(format!(
            "Clip {source_clip} is unavailable at frame {frame}."
        ));
    }
    render(
        &Arc::new(tracking_document(document, source_clip)),
        analysis,
        frame,
    )
}

/// Count the two endpoints, regular steps and extra correction frames without
/// allocating a path. Corrections must be distinct and within the span.
#[must_use]
pub fn sample_count(
    first: TimeCode,
    last: TimeCode,
    step_frames: u16,
    corrections: &[Correction],
) -> usize {
    let step = u64::from(step_frames.max(1));
    let intervals = last.0.abs_diff(first.0).div_ceil(step);
    let extra = corrections
        .iter()
        .filter(|correction| {
            correction.frame != last && !correction.frame.0.abs_diff(first.0).is_multiple_of(step)
        })
        .count();
    usize::try_from(intervals)
        .unwrap_or(usize::MAX)
        .saturating_add(1 + extra)
}

/// Frames where a search of the whole picture found the subject after it was lost.
#[must_use]
pub fn recovered_frames(samples: &[Sample]) -> Vec<TimeCode> {
    samples
        .iter()
        .filter(|sample| sample.recovered)
        .map(|sample| sample.frame)
        .collect()
}

impl TrackingInput<'_> {
    fn frames(&self, start: TimeCode, duration: TimeCode) -> Result<Vec<TimeCode>, String> {
        let valid_point =
            |point: [u16; 2]| point.into_iter().all(|coordinate| coordinate <= 10_000);
        if !valid_point(self.center)
            || !self.box_size.iter().all(|size| (200..=5000).contains(size))
        {
            return Err(
                "Choose a subject inside the frame with a box 2% to 50% wide and high.".into(),
            );
        }
        if !(1..=120).contains(&self.step_frames) || duration.0 < 2 {
            return Err(
                "Choose a graphic at least two frames long and a step of 1 to 120 frames.".into(),
            );
        }
        let end = start
            .checked_add(duration)
            .ok_or("Graphic end exceeds the timeline.")?;
        if self.corrections.len() > 16 {
            return Err("Use at most 16 corrections.".into());
        }
        let mut previous = start;
        for correction in self.corrections {
            if correction.frame <= previous
                || correction.frame >= end
                || !valid_point(correction.center)
            {
                return Err("Place corrections in increasing order after the first frame and inside the graphic.".into());
            }
            previous = correction.frame;
        }
        let last = TimeCode(end.0 - 1);
        if sample_count(start, last, self.step_frames, self.corrections) > MAX_TRACKING_SAMPLES {
            return Err(
                "Increase the frame step or shorten the graphic to fit 120 samples including corrections.".into(),
            );
        }
        let mut frames = (start.0..last.0)
            .step_by(usize::from(self.step_frames))
            .map(TimeCode)
            .chain([last])
            .chain(self.corrections.iter().map(|correction| correction.frame))
            .collect::<Vec<_>>();
        frames.sort_unstable();
        frames.dedup();
        Ok(frames)
    }
}

struct Template {
    image: RgbaImage,
    origin: [u32; 2],
    half: [u32; 2],
    contrast: u16,
    phase: [i64; 2],
}

impl Template {
    fn new(
        image: RgbaImage,
        frame: TimeCode,
        point: [u16; 2],
        size: [u16; 2],
        previous: Option<&Self>,
    ) -> Result<Self, String> {
        let extent = [image.width, image.height];
        let half = [0, 1].map(|i| (extent[i] * u32::from(size[i]) / 20_000).max(1));
        let clicked = Self::box_center(&image, frame, point, half)?;
        let (origin, phase) = previous.map_or((clicked, [0; 2]), |template| {
            template.align_correction(&image, clicked)
        });
        let contrast = template_contrast(&image, origin, half);
        if contrast < MIN_CONTRAST {
            return Err(format!(
                "Too little detail at frame {frame}. Include a distinct edge or texture in the box."
            ));
        }
        Ok(Self {
            image,
            origin,
            half,
            contrast,
            phase,
        })
    }

    fn box_center(
        image: &RgbaImage,
        frame: TimeCode,
        point: [u16; 2],
        half: [u32; 2],
    ) -> Result<[u32; 2], String> {
        let extent = [image.width, image.height];
        let origin = [0, 1].map(|i| (extent[i] * u32::from(point[i]) / 10_000).min(extent[i] - 1));
        if clamp_tracking_center(image, origin, half) != origin {
            return Err(format!(
                "At frame {frame} the box extends past the edge. Move it inward or reduce its size."
            ));
        }
        Ok(origin)
    }

    fn center(&self, point: [u32; 2], fraction: [i64; 2]) -> [u16; 2] {
        let extent = [self.image.width, self.image.height];
        [0, 1].map(|i| {
            let scaled = i64::from(point[i]) * 10_000 + 5000 + self.phase[i] + fraction[i];
            let size = i64::from(extent[i]);
            u16::try_from(((scaled + size / 2) / size).clamp(0, 10_000)).unwrap_or_default()
        })
    }

    fn subpixel(&self, image: &RgbaImage, center: [u32; 2]) -> [i64; 2] {
        let score = |point| {
            let (sad, _) = region_sad(&self.image, image, self.origin, point, self.half, 1);
            i64::try_from(sad).unwrap_or_default()
        };
        let middle = score(center);
        if middle == 0 {
            return [0; 2];
        }
        let extent = [image.width, image.height];
        [0, 1].map(|i| {
            if center[i] <= self.half[i] || center[i] + self.half[i] + 1 >= extent[i] {
                return 0;
            }
            let mut point = center;
            point[i] -= 1;
            let left = score(point) - middle;
            point[i] += 2;
            let right = score(point) - middle;
            if left < 0 || right < 0 || left + right == 0 {
                return 0;
            }
            (left - right) * 5000 / (left + right)
        })
    }

    fn accepts(&self, image: &RgbaImage, found: TrackingMatch) -> bool {
        let error = 10_000 - found.confidence_basis_points;
        let budget = (self.contrast * 17).min(1_500);
        if error > 2 * budget || template_contrast(image, found.center, self.half) < MIN_CONTRAST {
            return false;
        }
        if error <= budget {
            return true;
        }

        let inner = self.half.map(|half| half / 2);
        let (sad, samples) = region_sad(&self.image, image, self.origin, found.center, inner, 1);
        let inner_error = 10_000 - match_confidence(sad, samples);
        error + inner_error <= 2 * budget
            && template_contrast(&self.image, self.origin, inner) >= self.contrast
            && template_contrast(image, found.center, inner) >= self.contrast
    }

    fn pose(center: [u32; 2]) -> Pose {
        Pose {
            center: center.map(f64::from),
            scale: 1.0,
            degrees: 0.0,
        }
    }

    /// The mean difference from the patch, where one is no better than a flat colour. A detailed
    /// middle counts as much as the whole box, as it does when following from sample to sample.
    fn relative_error(&self, image: &RgbaImage, center: [u32; 2]) -> f64 {
        let error = |half| {
            let (sad, samples) = region_sad(&self.image, image, self.origin, center, half, 1);
            f64::from(10_000 - match_confidence(sad, samples)) * 0.0255
        };
        let inner = self.half.map(|half| half / 2);
        let detailed = |image, center| template_contrast(image, center, inner) >= self.contrast;
        let whole = error(self.half);
        let mean = if detailed(&self.image, self.origin) && detailed(image, center) {
            whole.midpoint(error(inner))
        } else {
            whole
        };
        mean / f64::from(self.contrast)
    }

    fn settle(&self, image: &RgbaImage, rough: Pose, reach: u32) -> Place {
        let near = rough
            .center
            .map(|v| u32::try_from(similarity::rounded(v)).unwrap_or_default());
        let found = track_template(
            &self.image,
            image,
            self.origin,
            clamp_tracking_center(image, near, self.half),
            self.half,
            Search::Nearby(reach),
        );
        Place {
            pose: Self::pose(found.center),
            error: self.relative_error(image, found.center),
        }
    }

    /// Look for the subject across one more picture.
    fn search(
        &self,
        recovery: &mut Recovery<'_>,
        image: &RgbaImage,
        frame: TimeCode,
        local: Option<TrackingMatch>,
    ) -> Found<[u32; 2]> {
        let whole = |pose: Pose| {
            pose.center
                .map(|v| u32::try_from(similarity::rounded(v)).unwrap_or_default())
        };
        let settle = |image: &RgbaImage, rough, reach| self.settle(image, rough, reach);
        let sample = |found: TrackingMatch| Sample {
            frame,
            center: self.center(found.center, self.subpixel(image, found.center)),
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
            confidence: found.confidence_basis_points,
            pose_carried: false,
            held: false,
            recovered: false,
        };
        let nearby = local.map(|found| Place {
            pose: Self::pose(found.center),
            error: self.relative_error(image, found.center),
        });
        let judge = |pose| {
            let center = whole(pose);
            if let Some(found) = local.filter(|found| found.center == center) {
                return Some(sample(found));
            }
            let (sad, count) = region_sad(&self.image, image, self.origin, center, self.half, 1);
            let found = TrackingMatch {
                center,
                confidence_basis_points: match_confidence(sad, count),
            };
            self.accepts(image, found).then(|| sample(found))
        };
        let returned =
            recovery.observe_with_local(image, Self::pose(self.origin), nearby, settle, judge)?;
        Ok(returned.map(|(pose, path)| (whole(pose), path)))
    }

    /// Start looking for the subject everywhere after it was last seen at `center`.
    fn recovery<'a>(
        &self,
        last: Option<&RgbaImage>,
        center: [u32; 2],
        progress: &'a TrackingProgress,
    ) -> Result<Option<Recovery<'a>>, String> {
        let half = self.half.map(f64::from);
        let origin = Self::pose(self.origin);
        let motion = TrackMotion::Position;
        let Some(mut recovery) = Recovery::new(&self.image, origin, 1.0, half, motion, progress)
        else {
            return Ok(None);
        };
        let settle = |image: &RgbaImage, rough, reach| self.settle(image, rough, reach);
        recovery.compare(&self.image, origin, settle)?;
        if let Some(image) = last {
            recovery.compare(image, Self::pose(center), settle)?;
        }
        Ok(Some(recovery))
    }

    fn align_correction(&self, image: &RgbaImage, clicked: [u32; 2]) -> ([u32; 2], [i64; 2]) {
        let found = track_template(
            &self.image,
            image,
            self.origin,
            clicked,
            self.half,
            Search::Correction,
        );
        if !self.accepts(image, found) {
            return (clicked, [0; 2]);
        }
        let fraction = self.subpixel(image, found.center);
        (found.center, [0, 1].map(|i| self.phase[i] + fraction[i]))
    }
}

fn template_contrast(image: &RgbaImage, center: [u32; 2], half: [u32; 2]) -> u16 {
    let pixels = || {
        (center[1] - half[1]..=center[1] + half[1]).flat_map(|y| {
            (center[0] - half[0]..=center[0] + half[0]).map(move |x| {
                let at = ((y * image.width + x) * 4) as usize;
                [0, 1, 2].map(|i| u64::from(image.pixels[at + i]))
            })
        })
    };
    let count = u64::from(2 * half[0] + 1) * u64::from(2 * half[1] + 1);
    let sum = pixels().fold([0; 3], |total, pixel| {
        [0, 1, 2].map(|i| total[i] + pixel[i])
    });
    let mean = sum.map(|channel| channel / count);
    let deviation: u64 = pixels()
        .map(|pixel| (0..3).map(|i| pixel[i].abs_diff(mean[i])).sum::<u64>())
        .sum();
    u16::try_from(deviation / (3 * count)).unwrap_or(255)
}

fn smooth_for_matching(mut image: RgbaImage) -> RgbaImage {
    fn smooth_axis(src: &[u8], dst: &mut [u8], stride: usize) {
        for i in stride..src.len() - stride {
            dst[i] = src[i].midpoint(src[i - stride].midpoint(src[i + stride]));
        }
    }
    let row = image.width as usize * 4;
    let mut horizontal = image.pixels.clone();
    for (src, dst) in image
        .pixels
        .chunks_exact(row)
        .zip(horizontal.chunks_exact_mut(row))
    {
        smooth_axis(src, dst, 4);
    }
    image.pixels.copy_from_slice(&horizontal);
    smooth_axis(&horizontal, &mut image.pixels, row);
    image
}

fn track(
    document: &Document,
    analysis: &dyn Analysis,
    args: &TrackingInput<'_>,
    frames: &[TimeCode],
    progress: &TrackingProgress,
) -> Result<Vec<Sample>, String> {
    let isolated = Arc::new(tracking_document(document, args.source_clip));
    let image_at = |frame| {
        progress.check_cancelled()?;
        render(&isolated, analysis, frame).map(smooth_for_matching)
    };
    let first = frames[0];
    let initial = image_at(first)?;
    if args.motion != TrackMotion::Position {
        return similarity::track(initial, args, frames, progress, image_at);
    }
    let template = Template::new(initial, first, args.center, args.box_size, None)?;
    for correction in args.corrections {
        Template::box_center(
            &template.image,
            correction.frame,
            correction.center,
            template.half,
        )?;
    }
    follow(template, args, frames, progress, image_at)
}

fn follow(
    mut template: Template,
    args: &TrackingInput<'_>,
    frames: &[TimeCode],
    progress: &TrackingProgress,
    image_at: impl Fn(TimeCode) -> Result<RgbaImage, String>,
) -> Result<Vec<Sample>, String> {
    let sample = |frame, center, confidence, held| Sample {
        frame,
        center,
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence,
        pose_carried: false,
        held,
        recovered: false,
    };
    let mut center = template.origin;
    let mut fraction = [0; 2];
    let mut last_seen = None;
    let mut recovery = None;
    let mut samples = vec![sample(
        frames[0],
        template.center(center, fraction),
        10_000,
        false,
    )];
    progress.set_completed(1);
    for &frame in &frames[1..] {
        let image = image_at(frame)?;
        if image.width != template.image.width || image.height != template.image.height {
            return Err("Tracking image dimensions changed during the analysis.".into());
        }
        let was_held = samples.last().is_some_and(|sample| sample.held);
        if let Some(correction) = args.corrections.iter().find(|c| c.frame == frame) {
            template = Template::new(
                image,
                frame,
                correction.center,
                args.box_size,
                was_held.then_some(&template),
            )?;
            center = template.origin;
            fraction = [0; 2];
            last_seen = None;
            recovery = None;
            samples.push(sample(
                frame,
                template.center(center, fraction),
                10_000,
                false,
            ));
        } else {
            let found = track_template(
                &template.image,
                &image,
                template.origin,
                center,
                template.half,
                Search::Graphic,
            );
            let local = template.accepts(&image, found).then_some(found);
            let mut held = local.is_none() || recovery.is_some();
            if !held {
                center = found.center;
                fraction = template.subpixel(&image, center);
            }
            samples.push(sample(
                frame,
                template.center(center, fraction),
                found.confidence_basis_points,
                held,
            ));
            let start = || template.recovery(last_seen.as_ref(), center, progress);
            if held
                && was_held
                && let Some(search) = running(&mut recovery, start)?
                && let Some((found, path)) = template.search(search, &image, frame, local)?
            {
                center = found;
                fraction = template.subpixel(&image, center);
                samples.truncate(samples.len() - path.len());
                samples.extend(path);
                held = false;
            }
            if !held {
                last_seen = Some(image);
                recovery = None;
            }
        }
        progress.set_completed(samples.len());
    }
    Ok(samples)
}

fn sample_key(sample: &Sample, value: i64) -> Keyframe {
    Keyframe {
        at: sample.frame,
        value,
        interpolation: if sample.held {
            KeyframeInterpolation::Hold
        } else {
            KeyframeInterpolation::Linear
        },
        tangent_in: 0,
        tangent_out: 0,
    }
}
impl GraphicPlan {
    fn at(&self, frame: TimeCode, value: impl Fn(&Sample) -> i64) -> Option<i64> {
        let index = self.samples.partition_point(|sample| sample.frame < frame);
        let next = self.samples.get(index)?;
        if next.frame == frame {
            return Some(value(next));
        }
        let previous = self.samples.get(index.checked_sub(1)?)?;
        let pair = [
            sample_key(previous, value(previous)),
            sample_key(next, value(next)),
        ];
        kinewright_core::value_at_keys(&pair, frame.0)
    }

    /// Subject centre at a project frame, using the interpolation of the proposed keys.
    #[must_use]
    pub fn center_at(&self, frame: TimeCode) -> Option<[u16; 2]> {
        let coordinate = |i: usize| u16::try_from(self.at(frame, |s| i64::from(s.center[i]))?).ok();
        Some([coordinate(0)?, coordinate(1)?])
    }

    #[must_use]
    pub fn pose_at(&self, frame: TimeCode) -> Option<SubjectPose> {
        Some(SubjectPose {
            center: self.center_at(frame)?,
            scale_basis_points: u32::try_from(self.at(frame, |s| i64::from(s.scale_basis_points))?)
                .ok()?,
            rotation_centidegrees: i32::try_from(
                self.at(frame, |s| i64::from(s.rotation_centidegrees))?,
            )
            .ok()?,
        })
    }
}

fn anchor_at(graphic: &Clip, at: TimeCode) -> [i64; 2] {
    let last = graphic
        .effects
        .iter()
        .rev()
        .find(|e| e.name == "transform" && e.is_enabled_at(at));
    ["anchor_x_basis_points", "anchor_y_basis_points"].map(|name| {
        last.and_then(|effect| effect.integer_parameter_at(name, at))
            .unwrap_or(5000)
    })
}

fn insert_arc_keys(path: &[Keyframe], output: &mut Vec<Keyframe>) {
    if path.len() <= 2 {
        return;
    }
    let endpoints = [path[0], path[path.len() - 1]];
    if path[1..path.len() - 1].iter().any(|key| {
        kinewright_core::value_at_keys(&endpoints, key.at.0)
            .is_none_or(|linear| linear.abs_diff(key.value) > 1)
    }) {
        let mid = path.len() / 2;
        insert_arc_keys(&path[..=mid], output);
        output.push(path[mid]);
        insert_arc_keys(&path[mid..], output);
    }
}

struct Placement {
    fine: [i64; 2],
    scale: i64,
    angle: i64,
    pivot: [i64; 2],
    resolution: (u32, u32),
}

impl Placement {
    fn new(
        graphic: &Clip,
        target: kinewright_core::EffectId,
        resolution: (u32, u32),
        start: TimeCode,
    ) -> Self {
        let mut placement = Self {
            fine: [0; 2],
            scale: 10_000,
            angle: 0,
            pivot: anchor_at(graphic, start),
            resolution,
        };
        let mut offset = [0; 2];
        for effect in graphic
            .effects
            .iter()
            .filter(|e| e.name == "transform" && e.is_enabled_at(start))
        {
            let read = |name, neutral| effect.integer_parameter_at(name, start).unwrap_or(neutral);
            let fine = [read(X, 0), read(Y, 0)];
            offset[0] += fine[0] + read("x_percent", 0) * 100;
            offset[1] += fine[1] + read("y_percent", 0) * 100;
            if effect.id == target {
                placement.fine = fine;
                placement.scale = read(SCALE, 10_000);
                placement.angle = read(ROTATION, 0);
            }
        }
        placement.pivot = [0, 1].map(|i| placement.pivot[i] + offset[i]);
        placement
    }

    fn values(&self, start: &Sample, sample: SubjectPose) -> [i64; 4] {
        let scale = (self.scale * i64::from(sample.scale_basis_points) + 5000) / 10_000;
        let angle = self.angle + i64::from(sample.rotation_centidegrees);
        let mut xy =
            [0, 1].map(|i| self.fine[i] + i64::from(sample.center[i]) - i64::from(start.center[i]));
        if sample.scale_basis_points != 10_000 || sample.rotation_centidegrees != 0 {
            let extent = [self.resolution.0, self.resolution.1].map(f64::from);
            let offset = [0, 1].map(|i| {
                let delta = self.pivot[i] - i64::from(start.center[i]);
                f64::from(i32::try_from(delta).unwrap()) * extent[i]
            });
            let ratio = f64::from(sample.scale_basis_points) / 10_000.0;
            let (sin, cos) = (f64::from(sample.rotation_centidegrees) / 100.0)
                .to_radians()
                .sin_cos();
            let [x, y] = offset;
            let moved = [cos * x - sin * y, sin * x + cos * y];
            for i in 0..2 {
                xy[i] += i64::from(similarity::rounded(
                    (ratio * moved[i] - offset[i]) / extent[i],
                ));
            }
        }
        [xy[0], xy[1], scale, angle]
    }

    fn curves(
        &self,
        plan: &GraphicPlan,
        motion: TrackMotion,
    ) -> Result<Vec<(&'static str, AutomationCurve)>, String> {
        let descriptor = effect_descriptor("transform").ok_or("Missing transform descriptor.")?;
        let samples = &plan.samples;
        let selected = channels(motion);
        let mut curves: Vec<_> = selected
            .iter()
            .map(|&name| {
                (
                    name,
                    AutomationCurve {
                        keyframes: Vec::with_capacity(samples.len()),
                        motion: None,
                    },
                )
            })
            .collect();
        let mut arc = Vec::new();
        for (index, sample) in samples.iter().enumerate() {
            arc.clear();
            if motion.rotation() && index > 0 {
                let previous = &samples[index - 1];
                if !previous.held && previous.rotation_centidegrees != sample.rotation_centidegrees
                {
                    for frame in previous.frame.0 + 1..sample.frame.0 {
                        let pose = plan
                            .pose_at(TimeCode(frame))
                            .ok_or("Could not interpolate subject motion.")?;
                        arc.push(self.values(&samples[0], pose));
                    }
                }
            }
            let values = self.values(&samples[0], sample.into());
            for (name, curve) in &mut curves {
                let value = match *name {
                    X => values[0],
                    Y => values[1],
                    SCALE => values[2],
                    ROTATION => values[3],
                    _ => unreachable!(),
                };
                let parameter = descriptor
                    .parameter(name)
                    .ok_or("Missing transform parameter.")?;
                if !(parameter.min..=parameter.max).contains(&value) {
                    return Err(format!(
                        "The move exceeds {name} at frame {}. Adjust the graphic's starting transform or track a shorter range.",
                        sample.frame
                    ));
                }
                let key = Keyframe {
                    at: TimeCode(sample.frame.0 - samples[0].frame.0),
                    ..sample_key(sample, value)
                };
                if !arc.is_empty() && matches!(*name, X | Y) {
                    let axis = usize::from(*name == Y);
                    let mut path = vec![*curve.keyframes.last().unwrap()];
                    for values in &arc {
                        let mut next = *path.last().unwrap();
                        next.at.0 += 1;
                        next.value = values[axis];
                        if !(parameter.min..=parameter.max).contains(&next.value) {
                            return Err(format!(
                                "The turn exceeds {name} at frame {}. Move the graphic closer to the subject.",
                                next.at.0 + samples[0].frame.0
                            ));
                        }
                        path.push(next);
                    }
                    path.push(key);
                    insert_arc_keys(&path, &mut curve.keyframes);
                }
                curve.keyframes.push(key);
            }
        }
        Ok(curves)
    }
}

fn graphic_target(
    document: &Document,
    graphic: &Clip,
    motion: TrackMotion,
    replace: bool,
    range: std::ops::Range<i64>,
) -> Result<crate::motion::MotionTarget, String> {
    follows_none(graphic)?;
    let target = resolve_motion_target(document, graphic, "transform", channels(motion), replace)
        .map_err(|error| error.to_string())?;
    let existing = graphic
        .effects
        .iter()
        .find(|effect| effect.id == target.effect_id);
    if existing.is_some_and(|effect| effect.enabled_curve.is_some()) {
        return Err("Choose a graphic with a continuously enabled transform.".into());
    }
    if motion != TrackMotion::Position {
        let first = anchor_at(graphic, TimeCode(range.start));
        if range
            .into_iter()
            .skip(1)
            .any(|frame| anchor_at(graphic, TimeCode(frame)) != first)
        {
            return Err("Scale and rotation tracking need a fixed transform anchor. Make the anchor constant or track position alone.".into());
        }
    }
    Ok(target)
}

/// Tracked keys say where the graphic is on screen, and a parent would move it
/// from there.
fn follows_none(graphic: &Clip) -> Result<(), String> {
    match graphic.parent {
        Some(_) => {
            Err("This graphic follows another clip. Clear its parent before tracking.".into())
        }
        None => Ok(()),
    }
}

fn graphic_keys(
    document: &Document,
    graphic: &Clip,
    target: &crate::motion::MotionTarget,
    motion: TrackMotion,
    plan: &GraphicPlan,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::new();
    if target.created {
        operations.push(Operation::AddEffect {
            clip: graphic.id,
            effect: new_motion_effect(
                effect_descriptor("transform").ok_or("Missing transform descriptor.")?,
                target.effect_id,
            ),
        });
    }
    let start = TimeCode(plan.samples[0].frame.0 - graphic.timeline_start.0);
    let placement = Placement::new(graphic, target.effect_id, document.resolution, start);
    for (name, mut curve) in placement.curves(plan, motion)? {
        for key in &mut curve.keyframes {
            key.at.0 += start.0;
        }
        operations.push(Operation::SetEffectKeyframes {
            clip: graphic.id,
            effect: target.effect_id,
            name: name.into(),
            curve,
        });
    }
    Ok(operations)
}

/// Prepare editable motion around the subject relative to the first-frame placement.
/// Submit the operations together at the requested revision.
///
/// # Errors
/// Refuses stale revisions, invalid input, conflicting animation, cancellation,
/// failed renders and keys outside the transform range.
pub fn plan(
    document: &Document,
    revision: TimelineRevision,
    analysis: &dyn Analysis,
    args: &TrackGraphicArgs,
    progress: &TrackingProgress,
) -> Result<GraphicPlan, String> {
    if revision != args.expected_revision {
        return Err("Timeline changed. Track the graphic again.".into());
    }
    let (graphic, _) =
        motion_clip(document, args.graphic_clip).map_err(|error| error.to_string())?;
    if !sources(document, graphic.id).contains(&args.source_clip) {
        return Err("Choose a separate video layer covering the entire graphic.".into());
    }
    let duration = document
        .clip_duration(graphic)
        .map_err(|error| error.to_string())?;
    let input = TrackingInput::from(args);
    let frames = input.frames(graphic.timeline_start, duration)?;
    check_framing(
        document,
        args.source_clip,
        graphic.id,
        graphic.timeline_start,
        frames[frames.len() - 1],
    )?;
    let target = graphic_target(document, graphic, args.motion, args.replace, 0..duration.0)?;
    let samples = track(document, analysis, &input, &frames, progress)?;
    progress.check_cancelled()?;
    let mut result = GraphicPlan {
        samples,
        operations: Vec::new(),
    };
    result.operations = graphic_keys(document, graphic, &target, args.motion, &result)?;
    apply_batch(&mut document.clone(), &result.operations).map_err(|error| error.to_string())?;
    progress.check_cancelled()?;
    Ok(result)
}

impl KinewrightMcp {
    pub(super) fn track_graphic(
        &self,
        args: &TrackGraphicArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if args.expected_revision != revision {
            return Ok(revision_conflict_text(args.expected_revision, revision));
        }
        let progress = TrackingProgress::default();
        let result = match plan(&document, revision, self.analysis.as_ref(), args, &progress) {
            Ok(result) => result,
            Err(error) => return Ok(error_text(error)),
        };
        let (current, _) = self.snapshot()?;
        if current != revision {
            return Ok(revision_conflict_text(revision, current));
        }
        if let Err(error) = progress.check_cancelled() {
            return Ok(error_text(error));
        }
        let prepared = match self.prepare_operations(revision, &document, result.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let held: Vec<_> = result
            .samples
            .iter()
            .filter(|sample| sample.held)
            .map(|sample| sample.frame.0)
            .collect();
        let carried: Vec<_> = result
            .samples
            .iter()
            .filter(|s| s.pose_carried)
            .map(|s| s.frame.0)
            .collect();
        let recovered: Vec<_> = recovered_frames(&result.samples)
            .into_iter()
            .map(|frame| frame.0)
            .collect();
        let mut warning = String::new();
        if !recovered.is_empty() {
            let _ = write!(
                warning,
                " Found the subject again at frames {recovered:?}. Check that each one is the same subject."
            );
        }
        if !carried.is_empty() {
            let _ = write!(
                warning,
                " Check corrections at frames {carried:?}. Their size and angle came from the previous match."
            );
        }
        let body = serde_json::json!({
            "timeline_revision": revision,
            "graphic_clip": args.graphic_clip,
            "source_clip": args.source_clip,
            "motion": args.motion,
            "held_frames": held,
            "recovered_frames": recovered,
            "carried_pose_frames": carried,
            "samples": result.samples,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "Prepared edit plan {} for clip {}. Held {} of {} samples.{warning} Review held frames, correct the track if needed, then commit the reviewed plan.",
                prepared.id,
                args.graphic_clip,
                held.len(),
                result.samples.len()
            ),
            body,
        ))
    }
}

#[cfg(test)]
mod framing_tests;
