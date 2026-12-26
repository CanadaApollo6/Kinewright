//! A shot has one mixer, but two ways to address it. Frame clips keep their
//! native device clock. Recordings inherit the project's 48 kHz phase.
use super::{
    AudioSampleSpan, COMPOSITE_DEPTH_MAX, CompositeId, HashMap, SoundSegment, SoundSource, Timeline,
};
use kinewright_core::AUDIO_EDIT_RATE;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EditClock {
    origin: i128,
    frames: Window,
    samples: Window,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    offset: u64,
    start: u64,
    end: u64,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            offset: 0,
            start: 0,
            end: u64::MAX,
        }
    }
}

impl Window {
    fn place(self, mut span: AudioSampleSpan) -> AudioSampleSpan {
        span.project_start = span.project_start.saturating_add(self.offset);
        span.project_end = span.project_end.saturating_add(self.offset).min(self.end);
        span.from_sample(self.start)
    }

    fn inside(span: AudioSampleSpan, offset: u64) -> Self {
        let start = span.source_start.saturating_add(offset);
        let duration = span
            .project_end
            .saturating_sub(span.project_start)
            .min(span.source_end.saturating_sub(span.source_start));
        Self {
            offset,
            start,
            end: start.saturating_add(duration),
        }
    }
}

pub(super) struct MixRun<'a> {
    pub(super) segment: SoundSegment<'a>,
    pub(super) span: AudioSampleSpan,
    pub(super) child: EditClock,
}

impl EditClock {
    pub(super) fn frame_offset(self) -> u64 {
        self.frames.offset
    }

    fn device(self, at: i128, rate: u32) -> i128 {
        let scale =
            |sample: i128| (sample * i128::from(rate)).div_euclid(i128::from(AUDIO_EDIT_RATE));
        scale(self.origin + at) - scale(self.origin)
    }

    fn at(self, at: u64, rate: u32) -> u64 {
        u64::try_from(self.device(i128::from(at), rate)).unwrap_or(u64::MAX)
    }

    pub(super) fn envelope(self, at: u64, offset: u64, rate: u32) -> (i128, u64) {
        let origin = i128::from(at) - i128::from(offset);
        let before_zero = (-self.origin - origin).max(0);
        (
            self.device(origin + before_zero, rate) + i128::from(self.samples.offset),
            u64::try_from(before_zero).unwrap_or(u64::MAX),
        )
    }

    pub(super) fn resolve<'a>(
        self,
        timeline: Timeline<'_>,
        segments: Vec<SoundSegment<'a>>,
        rate: u32,
    ) -> Vec<MixRun<'a>> {
        let mut shots = HashMap::new();
        segments
            .into_iter()
            .filter_map(|segment| {
                let native = || self.frames.place(segment.samples(timeline.fps, rate));
                let (span, child) = if rate != AUDIO_EDIT_RATE
                    && let SoundSource::Shot(id) = segment.source
                    && has_sample_audio(timeline, id, &mut shots, 0)
                {
                    let (exact, origin) =
                        self.project(segment.samples(timeline.fps, AUDIO_EDIT_RATE), rate);
                    Self::shot(native(), exact, origin)
                } else if rate != AUDIO_EDIT_RATE && segment.clip.sample_audio().is_some() {
                    let (exact, _) =
                        self.project(segment.samples(timeline.fps, AUDIO_EDIT_RATE), rate);
                    (exact, Self::default())
                } else {
                    (native(), Self::default())
                };
                (span.project_start < span.project_end).then_some(MixRun {
                    segment,
                    span,
                    child,
                })
            })
            .collect()
    }

    fn project(self, edit: AudioSampleSpan, rate: u32) -> (AudioSampleSpan, i128) {
        let origin = self.origin + i128::from(edit.project_start) - i128::from(edit.source_start);
        let source = Self {
            origin,
            ..Self::default()
        };
        let span = AudioSampleSpan {
            project_start: self.at(edit.project_start, rate),
            project_end: self.at(edit.project_end, rate),
            source_start: source.at(edit.source_start, rate),
            source_end: source.at(edit.source_end, rate),
        };
        (self.samples.place(span), origin)
    }

    // Use the earlier local zero for the shared mixer. Keep both cropped
    // windows so that extending one never admits its neighbour's samples.
    fn shot(
        native: AudioSampleSpan,
        exact: AudioSampleSpan,
        origin: i128,
    ) -> (AudioSampleSpan, Self) {
        let zero = |s: AudioSampleSpan| i128::from(s.project_start) - i128::from(s.source_start);
        let first = zero(native).min(zero(exact));
        let local = |n: i128| u64::try_from(n - first).unwrap_or(u64::MAX);
        let frames = Window::inside(native, local(zero(native)));
        let samples = Window::inside(exact, local(zero(exact)));
        let project_start = native.project_start.min(exact.project_start);
        let project_end = native.project_end.max(exact.project_end);
        let span = AudioSampleSpan {
            project_start,
            project_end,
            source_start: local(i128::from(project_start)),
            source_end: local(i128::from(project_end)),
        };
        (
            span,
            Self {
                origin,
                frames,
                samples,
            },
        )
    }
}

fn has_sample_audio(
    timeline: Timeline<'_>,
    id: CompositeId,
    known: &mut HashMap<CompositeId, bool>,
    depth: usize,
) -> bool {
    if let Some(present) = known.get(&id) {
        return *present;
    }
    let present = depth < COMPOSITE_DEPTH_MAX
        && timeline.project.composite_timeline(id).is_some_and(|shot| {
            shot.tracks
                .iter()
                .flat_map(|track| &track.clips)
                .any(|clip| {
                    clip.sample_audio().is_some()
                        || clip
                            .content
                            .composite()
                            .is_some_and(|child| has_sample_audio(shot, child, known, depth + 1))
                })
        });
    known.insert(id, present);
    present
}
