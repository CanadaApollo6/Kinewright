use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use kinewright_core::{
    Analysis, AutomationCurve, Clip, ClipContent, ClipId, Document, Keyframe,
    KeyframeInterpolation, Operation, RgbaImage, TimeCode, TimelineRevision, TrackKind,
    apply_batch, effect_descriptor,
};
use kinewright_media::{review_layer_can_reshape_below, review_layer_reshapes_below_at};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text,
    success_structured,
    tracking::{
        MAX_TRACKING_SAMPLES, Search, TrackingMatch, clamp_tracking_center, region_sad,
        track_template, tracking_isolation,
    },
};
use crate::motion::{motion_clip, new_motion_effect, resolve_motion_target};

const POSITION: [&str; 2] = ["x_basis_points", "y_basis_points"];
const PROXY_WIDTH: u32 = 384;
const MIN_CONTRAST: u16 = 4;

/// Centre on the same feature at an absolute project frame after the first. Only after a held sample can a close match within 1% of the frame refine the click.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    pub frame: TimeCode,
    pub center: [u16; 2],
}

/// Track translation over the full span of a graphic on a video track.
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
    /// Permit replacing existing `x_basis_points` and `y_basis_points` animation.
    #[serde(default)]
    pub replace: bool,
}

/// Project-frame subject position. A held sample repeats the last trusted position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sample {
    pub frame: TimeCode,
    pub center: [u16; 2],
    /// RGB template similarity out of 10000, before the contrast check.
    pub confidence: u16,
    pub held: bool,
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

    fn check_cancelled(&self) -> Result<(), String> {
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
    args: &TrackGraphicArgs,
    first: TimeCode,
    last: TimeCode,
) -> Result<(), String> {
    let mut between = false;
    for track in document
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
    {
        let endpoint = track
            .clips
            .iter()
            .any(|c| c.id == args.source_clip || c.id == args.graphic_clip);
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
                    .find(|&f| review_layer_reshapes_below_at(clip, TimeCode(f)))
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
        &Arc::new(tracking_isolation(document, source_clip, None)),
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

impl TrackGraphicArgs {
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
        for correction in &self.corrections {
            if correction.frame <= previous
                || correction.frame >= end
                || !valid_point(correction.center)
            {
                return Err("Place corrections in increasing order after the first frame and inside the graphic.".into());
            }
            previous = correction.frame;
        }
        let last = TimeCode(end.0 - 1);
        if sample_count(start, last, self.step_frames, &self.corrections) > MAX_TRACKING_SAMPLES {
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
    threshold: u16,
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
        let threshold = 10_000 - (contrast * 17).min(1_500);
        Ok(Self {
            image,
            origin,
            half,
            threshold,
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
        found.confidence_basis_points >= self.threshold
            && template_contrast(image, found.center, self.half) >= MIN_CONTRAST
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
    args: &TrackGraphicArgs,
    frames: &[TimeCode],
    progress: &TrackingProgress,
) -> Result<Vec<Sample>, String> {
    let isolated = Arc::new(tracking_isolation(document, args.source_clip, None));
    let image_at = |frame| {
        progress.check_cancelled()?;
        render(&isolated, analysis, frame).map(smooth_for_matching)
    };
    let first = frames[0];
    let mut template = Template::new(image_at(first)?, first, args.center, args.box_size, None)?;
    for correction in &args.corrections {
        Template::box_center(
            &template.image,
            correction.frame,
            correction.center,
            template.half,
        )?;
    }
    let mut center = template.origin;
    let mut fraction = [0; 2];
    let mut samples = vec![Sample {
        frame: first,
        center: template.center(center, fraction),
        confidence: 10_000,
        held: false,
    }];
    progress.completed.store(1, Ordering::Relaxed);
    for &frame in &frames[1..] {
        let image = image_at(frame)?;
        if image.width != template.image.width || image.height != template.image.height {
            return Err("Tracking image dimensions changed during the analysis.".into());
        }
        let (confidence, held) =
            if let Some(correction) = args.corrections.iter().find(|c| c.frame == frame) {
                let lost = samples.last().is_some_and(|sample| sample.held);
                template = Template::new(
                    image,
                    frame,
                    correction.center,
                    args.box_size,
                    lost.then_some(&template),
                )?;
                center = template.origin;
                fraction = [0; 2];
                (10_000, false)
            } else {
                let found = track_template(
                    &template.image,
                    &image,
                    template.origin,
                    center,
                    template.half,
                    Search::Graphic,
                );
                let held = !template.accepts(&image, found);
                if !held {
                    center = found.center;
                    fraction = template.subpixel(&image, center);
                }
                (found.confidence_basis_points, held)
            };
        samples.push(Sample {
            frame,
            center: template.center(center, fraction),
            confidence,
            held,
        });
        progress.completed.store(samples.len(), Ordering::Relaxed);
    }
    Ok(samples)
}

impl Sample {
    fn key(&self, axis: usize) -> Keyframe {
        Keyframe {
            at: self.frame,
            value: i64::from(self.center[axis]),
            interpolation: if self.held {
                KeyframeInterpolation::Hold
            } else {
                KeyframeInterpolation::Linear
            },
            tangent_in: 0,
            tangent_out: 0,
        }
    }
}

impl GraphicPlan {
    /// Subject centre at a project frame, using the interpolation of the proposed keys.
    #[must_use]
    pub fn center_at(&self, frame: TimeCode) -> Option<[u16; 2]> {
        let index = self.samples.partition_point(|sample| sample.frame < frame);
        let next = self.samples.get(index)?;
        if next.frame == frame {
            return Some(next.center);
        }
        let previous = self.samples.get(index.checked_sub(1)?)?;
        let coordinate = |axis| {
            let pair = [previous.key(axis), next.key(axis)];
            u16::try_from(kinewright_core::value_at_keys(&pair, frame.0)?).ok()
        };
        Some([coordinate(0)?, coordinate(1)?])
    }
}

fn position_curve(
    samples: &[Sample],
    axis: usize,
    placement: i64,
) -> Result<AutomationCurve, String> {
    let start = &samples[0];
    let mut keyframes = Vec::with_capacity(samples.len());
    for sample in samples {
        let value = placement + i64::from(sample.center[axis]) - i64::from(start.center[axis]);
        if !(-10_000..=10_000).contains(&value) {
            return Err(format!(
                "The move exceeds {} at frame {}. Adjust the graphic's starting position.",
                POSITION[axis], sample.frame
            ));
        }
        keyframes.push(Keyframe {
            at: TimeCode(sample.frame.0 - start.frame.0),
            value,
            ..sample.key(axis)
        });
    }
    Ok(AutomationCurve {
        keyframes,
        motion: None,
    })
}

/// Prepare a translation relative to the graphic's first-frame placement.
/// Submit the operations together at the requested revision.
///
/// # Errors
/// Refuses stale revisions, invalid input, conflicting animation, cancellation,
/// failed renders and positions outside the transform range.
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
    let frames = args.frames(graphic.timeline_start, duration)?;
    check_framing(
        document,
        args,
        graphic.timeline_start,
        frames[frames.len() - 1],
    )?;
    let target = resolve_motion_target(document, graphic, "transform", &POSITION, args.replace)
        .map_err(|error| error.to_string())?;
    let existing = graphic
        .effects
        .iter()
        .find(|effect| effect.id == target.effect_id);
    if existing.is_some_and(|effect| effect.enabled_curve.is_some()) {
        return Err("Choose a graphic with a continuously enabled transform.".into());
    }
    let samples = track(document, analysis, args, &frames, progress)?;
    progress.check_cancelled()?;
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
    for (axis, name) in POSITION.into_iter().enumerate() {
        let placement = existing
            .and_then(|effect| effect.integer_parameter_at(name, TimeCode::ZERO))
            .unwrap_or(0);
        operations.push(Operation::SetEffectKeyframes {
            clip: graphic.id,
            effect: target.effect_id,
            name: name.into(),
            curve: position_curve(&samples, axis, placement)?,
        });
    }
    apply_batch(&mut document.clone(), &operations).map_err(|error| error.to_string())?;
    progress.check_cancelled()?;
    Ok(GraphicPlan {
        samples,
        operations,
    })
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
        let body = serde_json::json!({
            "timeline_revision": revision,
            "graphic_clip": args.graphic_clip,
            "source_clip": args.source_clip,
            "held_frames": held,
            "samples": result.samples,
            "prepared_edit_plan": {
                "plan_id": prepared.id,
                "expected_revision": revision,
                "preview": prepared.preview,
            },
        });
        Ok(success_structured(
            format!(
                "Prepared edit plan {} for clip {}. Held {} of {} samples. Review held frames, correct the track if needed, then commit the reviewed plan.",
                prepared.id,
                args.graphic_clip,
                held.len(),
                result.samples.len()
            ),
            body,
        ))
    }
}
