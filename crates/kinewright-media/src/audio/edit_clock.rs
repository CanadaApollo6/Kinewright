//! Frame clips use the native device clock. Recordings inherit the project's
//! 48 kHz phase, even inside a shot.
use super::{
    AudioSampleSpan, COMPOSITE_DEPTH_MAX, CompositeId, HashMap, SoundSegment, SoundSource, Timeline,
};
use kinewright_core::{AUDIO_EDIT_RATE, TimeCode, TrackKind};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EditClock {
    origin: i128,
    frames: Window,
    samples: Window,
    edge: Option<Edge>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Edge {
    start: u64,
    end: u64,
    kind: TrackKind,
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

    fn edges(self) -> [u64; 2] {
        if self.start < self.end {
            [self.start, self.end]
        } else {
            [0, 0]
        }
    }

    fn input_at(self, at: u64) -> Self {
        Self {
            offset: self.offset,
            start: 0,
            end: if (self.start..self.end).contains(&at) {
                u64::MAX
            } else {
                0
            },
        }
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

    fn within(mut self, start: u64, end: u64) -> Self {
        for clock in [&mut self.frames, &mut self.samples] {
            clock.start = clock.start.max(start);
            clock.end = clock.end.min(end);
        }
        self
    }

    fn both_inputs(mut self) -> Self {
        self.frames.end = u64::MAX;
        self.samples.end = u64::MAX;
        self.edge = None;
        self
    }

    pub(super) fn resolve<'a>(
        self,
        timeline: Timeline<'_>,
        segments: Vec<SoundSegment<'a>>,
        rate: u32,
    ) -> Vec<MixRun<'a>> {
        let Some(Edge { start, end, kind }) = self.edge else {
            return self.runs(timeline, segments, rate);
        };

        // Only the clock that owns the edge can supply dry sound there.
        // A nested shot must see that same restriction on its own output.
        let edge = self.within(start, end);
        if !has_effects(timeline) {
            return edge.runs(timeline, segments, rate);
        }
        let mut runs = edge.runs(timeline, segments.clone(), rate);
        if !runs
            .iter()
            .any(|run| run.has_input(timeline, kind, rate, 0))
        {
            // Keep any tail on its original clock, even across a gap.
            return self.runs(timeline, segments, rate);
        }

        // The detector needs the complete mix on either side of the edge.
        let both = self.both_inputs();
        runs.extend(both.within(0, start).runs(timeline, segments.clone(), rate));
        runs.extend(both.within(end, u64::MAX).runs(timeline, segments, rate));
        runs
    }

    fn runs<'a>(
        self,
        timeline: Timeline<'_>,
        segments: Vec<SoundSegment<'a>>,
        rate: u32,
    ) -> Vec<MixRun<'a>> {
        let mut shots = HashMap::new();
        let mut runs = Vec::with_capacity(segments.len());
        for segment in segments {
            let native = || self.frames.place(segment.samples(timeline.fps, rate));
            let (span, child) = if rate != AUDIO_EDIT_RATE
                && let SoundSource::Shot(id) = segment.source
                && let audio @ ShotAudio {
                    recordings: true, ..
                } = shot_audio(timeline, id, &mut shots, 0)
            {
                let (exact, origin) =
                    self.project(segment.samples(timeline.fps, AUDIO_EDIT_RATE), rate);
                let (span, child) = Self::shot(native(), exact, origin);
                if audio.effects {
                    child.effect_runs(&segment, span, audio.frames, &mut runs);
                    continue;
                }
                (span, child)
            } else if rate != AUDIO_EDIT_RATE && segment.clip.sample_audio().is_some() {
                let (exact, _) = self.project(segment.samples(timeline.fps, AUDIO_EDIT_RATE), rate);
                (exact, Self::default())
            } else {
                (native(), Self::default())
            };
            if span.project_start < span.project_end {
                runs.push(MixRun {
                    segment,
                    span,
                    child,
                });
            }
        }
        runs
    }

    // Crop the result of the effects. Each active clock must still supply
    // the child's preroll and lookahead, even for a clip outside the crop.
    fn effect_runs<'a>(
        self,
        segment: &SoundSegment<'a>,
        span: AudioSampleSpan,
        has_frames: bool,
        runs: &mut Vec<MixRun<'a>>,
    ) {
        let mut frames = self.frames;
        if !has_frames {
            frames.end = 0;
        }
        let [frame_start, frame_end] = frames.edges();
        let [sample_start, sample_end] = self.samples.edges();
        let mut edges = [frame_start, frame_end, sample_start, sample_end];
        edges.sort_unstable();
        for (&start, &end) in edges.iter().zip(&edges[1..]) {
            if start == end {
                continue;
            }
            let frames = frames.input_at(start);
            let samples = self.samples.input_at(start);
            if frames.end == 0 && samples.end == 0 {
                continue;
            }
            let project = |at| span.project_start.saturating_add(at - span.source_start);
            let part = AudioSampleSpan {
                project_start: project(start),
                project_end: project(end),
                source_start: start,
                source_end: end,
            };
            let run = MixRun {
                segment: segment.clone(),
                span: part,
                child: Self {
                    frames,
                    samples,
                    edge: (has_frames && frames.end != samples.end).then_some(Edge {
                        start,
                        end,
                        kind: segment.track.kind,
                    }),
                    ..self
                },
            };
            if let Some(left) = runs.last_mut()
                && left.shares_cut(&run)
            {
                // The left frame and the right recording share a device sample.
                // Nonlinear effects have to process their sum once.
                left.child = left.child.both_inputs();
            } else {
                runs.push(run);
            }
        }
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
                edge: None,
            },
        )
    }
}

impl MixRun<'_> {
    // A shot can span the edge while all its audible clips miss it.
    fn has_input(&self, timeline: Timeline<'_>, kind: TrackKind, rate: u32, depth: usize) -> bool {
        let track = self.segment.track;
        if track.kind != kind || !timeline.audio_mix.audible(track.id) {
            return false;
        }
        let SoundSource::Shot(id) = self.segment.source else {
            return self.span.source_start < self.span.source_end;
        };
        let Some(shot) = timeline.project.composite_timeline(id) else {
            return false;
        };
        if depth >= COMPOSITE_DEPTH_MAX {
            return false;
        }
        let Ok(segments) = super::sound_segments(shot, TimeCode::ZERO..shot.duration) else {
            return false;
        };
        let start = self.span.source_start;
        let duration = self.span.project_end - self.span.project_start;
        let end = start.saturating_add(duration).min(self.span.source_end);
        let child = self.child.within(start, end);
        child
            .runs(shot, segments, rate)
            .iter()
            .any(|run| run.has_input(shot, kind, rate, depth + 1))
    }

    fn shares_cut(&self, next: &Self) -> bool {
        let flat = |run: &SoundSegment<'_>| {
            run.clip.audio_gain_curve.is_none()
                && run.clip.audio_fade_in_frames.0 == 0
                && run.clip.audio_fade_out_frames.0 == 0
                && run.clip.transition_in.is_none()
        };
        let (left, right) = (&self.segment, &next.segment);
        self.span == next.span
            && left.track.id == right.track.id
            && left.source == right.source
            && left.project.end == right.project.start
            && left.source_range.end == right.source_range.start
            && self.child.origin == next.child.origin
            && self.child.frames.offset == next.child.frames.offset
            && self.child.samples.offset == next.child.samples.offset
            && self.child.frames.end != next.child.frames.end
            && self.child.samples.end != next.child.samples.end
            && left.clip.audio_gain_tenth_db == right.clip.audio_gain_tenth_db
            && flat(left)
            && flat(right)
    }
}

#[derive(Clone, Copy, Default)]
struct ShotAudio {
    frames: bool,
    recordings: bool,
    effects: bool,
}

fn has_effects(timeline: Timeline<'_>) -> bool {
    let mix = timeline.audio_mix;
    !mix.master.effects.is_empty() || mix.buses.iter().any(|bus| !bus.effects.is_empty())
}

fn shot_audio(
    timeline: Timeline<'_>,
    id: CompositeId,
    known: &mut HashMap<CompositeId, ShotAudio>,
    depth: usize,
) -> ShotAudio {
    if let Some(audio) = known.get(&id) {
        return *audio;
    }
    let mut audio = ShotAudio::default();
    if depth < COMPOSITE_DEPTH_MAX
        && let Some(shot) = timeline.project.composite_timeline(id)
    {
        audio.effects = has_effects(shot);
        for clip in shot.tracks.iter().flat_map(|track| &track.clips) {
            if let Some(child) = clip.content.composite() {
                let nested = shot_audio(shot, child, known, depth + 1);
                audio.frames |= nested.frames;
                audio.recordings |= nested.recordings;
                audio.effects |= nested.effects;
            } else {
                audio.frames |= clip.content.is_media();
                audio.recordings |= clip.sample_audio().is_some();
            }
            if audio.frames && audio.recordings && audio.effects {
                break;
            }
        }
    }
    known.insert(id, audio);
    audio
}
