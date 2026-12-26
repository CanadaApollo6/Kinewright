//! Analysis data uses source frames. Intersect it with the selected samples
//! before rounding either end back to the frames that contain the result.
use kinewright_core::{
    AUDIO_EDIT_RATE, AudioSampleSpan, Clip, Document, FrameRounding, MediaAsset, MediaError,
    MediaKind, Rational, TimeCode, frame_to_samples, frames_covering_samples,
    map_frames_with_rounding, map_source_range_to_project,
};
use std::ops::Range;

pub(crate) struct AudioProjection<'a> {
    pub asset: &'a MediaAsset,
    clip: &'a Clip,
    project_fps: Rational,
    clock: Clock,
}

enum Clock {
    Frames { end: TimeCode },
    Samples(AudioSampleSpan),
}

pub(crate) struct ProjectedSpan {
    pub source: Range<TimeCode>,
    pub project: Range<TimeCode>,
}

impl<'a> AudioProjection<'a> {
    pub fn new(document: &'a Document, clip: &'a Clip) -> Result<Option<Self>, MediaError> {
        if (!clip.content.is_media() && clip.sample_audio().is_none())
            || !clip.plays_in_real_time()
            || clip.picture_only
        {
            return Ok(None);
        }
        let Some(asset) = document.asset(clip.asset) else {
            return Ok(None);
        };
        if asset.kind == MediaKind::Image {
            return Ok(None);
        }
        let clock = if clip.sample_audio().is_some() {
            Clock::Samples(
                document
                    .timeline()
                    .audio_samples(clip)
                    .map_err(|error| MediaError::Backend(error.to_string()))?,
            )
        } else {
            let duration =
                map_source_range_to_project(clip.source_range.clone(), asset.fps, document.fps)
                    .map_err(|error| MediaError::Backend(error.to_string()))?;
            Clock::Frames {
                end: add(clip.timeline_start, duration)?,
            }
        };
        Ok(Some(Self {
            asset,
            clip,
            project_fps: document.fps,
            clock,
        }))
    }

    fn frame(&self, source: TimeCode, rounding: FrameRounding) -> Result<TimeCode, MediaError> {
        let offset = source
            .checked_sub(self.clip.source_range.start)
            .ok_or_else(|| MediaError::Backend("source position underflowed".to_owned()))?;
        let mapped = map_frames_with_rounding(offset, self.asset.fps, self.project_fps, rounding)
            .map_err(|error| MediaError::Backend(error.to_string()))?;
        add(self.clip.timeline_start, mapped)
    }

    pub fn overlaps(&self, requested: &Range<TimeCode>) -> bool {
        let end = match self.clock {
            Clock::Frames { end } => end,
            Clock::Samples(span) => {
                frames_covering_samples(
                    &(span.project_start..span.project_end),
                    AUDIO_EDIT_RATE,
                    self.project_fps,
                )
                .end
            }
        };
        self.clip.timeline_start < requested.end && end > requested.start
    }

    pub fn recorded(
        &self,
        clock: &crate::audio::analysis_clock::RecordingClock,
        event: Range<u64>,
        requested: &Range<TimeCode>,
    ) -> Option<ProjectedSpan> {
        let Clock::Samples(span) = self.clock else {
            return None;
        };
        let samples = clock.project(event, span.source_start..span.source_end)?;
        self.samples(span, samples, requested)
    }

    fn samples(
        &self,
        span: AudioSampleSpan,
        samples: Range<u64>,
        requested: &Range<TimeCode>,
    ) -> Option<ProjectedSpan> {
        let at = |n| span.project_start + (n - span.source_start);
        let project = frames_covering_samples(
            &(at(samples.start)..at(samples.end)),
            AUDIO_EDIT_RATE,
            self.project_fps,
        );
        let source = frames_covering_samples(&samples, AUDIO_EDIT_RATE, self.asset.fps);
        (project.start < requested.end && project.end > requested.start)
            .then_some(ProjectedSpan { source, project })
    }

    // Merge the detector's silence with known recording gaps in sample
    // order. Decoder padding after EOF is not part of a recording.
    pub fn recorded_silences(
        &self,
        clock: &crate::audio::analysis_clock::RecordingClock,
        silences: &[kinewright_core::SilenceSpan],
        requested: &Range<TimeCode>,
        mut emit: impl FnMut(ProjectedSpan),
    ) {
        let Clock::Samples(span) = self.clock else {
            return;
        };
        let mut pending: Option<Range<u64>> = None;
        let mut push = |range: Range<u64>| {
            let range = range.start.max(span.source_start)..range.end.min(span.source_end);
            if range.is_empty() {
                return;
            }
            if let Some(open) = &mut pending
                && range.start <= open.end
            {
                open.end = open.end.max(range.end);
            } else if let Some(done) = pending.replace(range)
                && let Some(mapped) = self.samples(span, done, requested)
            {
                emit(mapped);
            }
        };
        let at = |frame| frame_to_samples(frame, AUDIO_EDIT_RATE, self.asset.fps);
        let first = clock.runs.partition_point(|r| r.end() <= span.source_start);
        let mut cursor = span.source_start;
        for run in &clock.runs[first..] {
            push(cursor..run.start);
            if run.start >= span.source_end {
                break;
            }
            let from = run.stream.start + span.source_start.saturating_sub(run.start);
            let through = run.stream.end - run.end().saturating_sub(span.source_end);
            let first = silences.partition_point(|s| at(s.source_end) <= from);
            for silence in &silences[first..] {
                let start = at(silence.source_start);
                if start >= through {
                    break;
                }
                let end = at(silence.source_end);
                let offset = |n| run.start + (n - run.stream.start);
                push(offset(from.max(start))..offset(through.min(end)));
            }
            cursor = run.end();
            if cursor >= span.source_end {
                break;
            }
        }
        if let Some(last) = pending
            && let Some(mapped) = self.samples(span, last, requested)
        {
            emit(mapped);
        }
    }

    pub fn span(
        &self,
        source: &Range<TimeCode>,
        requested: &Range<TimeCode>,
    ) -> Result<Option<ProjectedSpan>, MediaError> {
        let source = source.start.max(self.clip.source_range.start)
            ..source.end.min(self.clip.source_range.end);
        if source.is_empty() {
            return Ok(None);
        }
        let project = match self.clock {
            Clock::Frames { end } => {
                self.frame(source.start, FrameRounding::Floor)?
                    ..self.frame(source.end, FrameRounding::Ceil)?.min(end)
            }
            Clock::Samples(span) => {
                let start = frame_to_samples(source.start, AUDIO_EDIT_RATE, self.asset.fps)
                    .max(span.source_start);
                let end = frame_to_samples(source.end, AUDIO_EDIT_RATE, self.asset.fps)
                    .min(span.source_end);
                if start >= end {
                    return Ok(None);
                }
                let at = |sample| span.project_start + (sample - span.source_start);
                frames_covering_samples(&(at(start)..at(end)), AUDIO_EDIT_RATE, self.project_fps)
            }
        };
        Ok(
            (!project.is_empty() && project.start < requested.end && project.end > requested.start)
                .then_some(ProjectedSpan { source, project }),
        )
    }

    pub fn beat(&self, source: TimeCode) -> Result<Option<TimeCode>, MediaError> {
        if !self.clip.source_range.contains(&source) {
            return Ok(None);
        }
        match self.clock {
            Clock::Frames { .. } => self.frame(source, FrameRounding::Nearest).map(Some),
            Clock::Samples(span) => {
                let onset = frame_to_samples(source, AUDIO_EDIT_RATE, self.asset.fps);
                if !(span.source_start..span.source_end).contains(&onset) {
                    return Ok(None);
                }
                let at = span.project_start + (onset - span.source_start);
                Ok(Some(
                    frames_covering_samples(&(at..at + 1), AUDIO_EDIT_RATE, self.project_fps).start,
                ))
            }
        }
    }
}

fn add(start: TimeCode, offset: TimeCode) -> Result<TimeCode, MediaError> {
    start
        .checked_add(offset)
        .ok_or_else(|| MediaError::Backend("timeline position overflowed".to_owned()))
}
