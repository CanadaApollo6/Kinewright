//! Frame clips use the native device clock. Recordings inherit the project's
//! 48 kHz phase, even inside a shot.
use super::{
    AudioSampleSpan, COMPOSITE_DEPTH_MAX, CompositeId, HashMap, MediaError, Rational, SoundSegment,
    SoundSource, TimeCode, Timeline, TrackKind, graph_latency_frames, has_gain_computer,
    resolved_runs, seek_decode_start,
};
use kinewright_core::AUDIO_EDIT_RATE;

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) struct EditClock {
    origin: i128,
    frames: Window,
    samples: Window,
    edge: Option<Edge>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Edge {
    pub(super) start: u64,
    pub(super) end: u64,
    separate_tail: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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
    pub(super) input: Input,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    Shared,
    Program,
    Detector,
    Paired(Tap),
    Joined(Tap),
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

    /// Repairs also feed a shot's effects during preroll before project zero.
    pub(super) fn recording_at(self, at: u64, rate: u32) -> u64 {
        self.at(at, rate).saturating_add(self.samples.offset)
    }

    pub(super) fn envelope(self, at: u64, offset: u64, rate: u32) -> (i128, u64) {
        let origin = i128::from(at) - i128::from(offset);
        let before_zero = (-self.origin - origin).max(0);
        (
            self.device(origin + before_zero, rate) + i128::from(self.samples.offset),
            u64::try_from(before_zero).unwrap_or(u64::MAX),
        )
    }

    pub(super) fn edge(self) -> Option<Edge> {
        self.edge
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
        let mix = timeline.audio_mix;
        let mut effects = mix
            .master
            .effects
            .iter()
            .chain(mix.buses.iter().flat_map(|bus| &bus.effects));
        if self.edge.is_none()
            || !effects
                .any(|effect| has_gain_computer(&effect.name) || effect.name == "audio_declick")
        {
            return self.runs(timeline, segments, rate);
        }

        // An earlier clip can still be audible through a filter. Supply the
        // owning clock continuously, including shots that ended before the cut.
        // A mixed child can sound different when both clocks play together.
        let mut program = Vec::new();
        let mut detector = Vec::new();
        let mut shots = HashMap::new();
        for segment in segments {
            let audio = match segment.source {
                SoundSource::Media(_) => ShotAudio {
                    frames: segment.clip.sample_audio().is_none(),
                    recordings: segment.clip.sample_audio().is_some(),
                    ..ShotAudio::default()
                },
                SoundSource::Shot(id) => shot_audio(timeline, id, &mut shots, 0),
            };
            let (own, other) = if self.samples.end == 0 {
                (audio.frames, audio.recordings)
            } else {
                (audio.recordings, audio.frames)
            };
            if other {
                detector.push(segment.clone());
            }
            if own {
                program.push(segment);
            }
        }
        let mut runs = self.runs(timeline, program, rate);
        for run in &mut runs {
            if let SoundSource::Shot(id) = run.segment.source
                && shots[&id].frames
                && shots[&id].recordings
            {
                run.input = Input::Program;
            }
        }
        let first = runs.len();
        runs.extend(self.both_inputs().runs(timeline, detector, rate));
        for run in &mut runs[first..] {
            run.input = Input::Detector;
        }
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
                if audio.frames
                    && audio.effects
                    && self == Self::default()
                    && audio.whole_gain_mix == Some((timeline.fps, segment.project.end))
                    && segment.project.start == TimeCode::ZERO
                    && segment.source_range == segment.project
                {
                    // The media already ends on each clock. Compensated gain
                    // changes cannot carry sound across that boundary.
                    (span, child.both_inputs())
                } else if audio.effects {
                    child.effect_runs(&segment, span, audio.frames, self.edge, &mut runs);
                    continue;
                } else {
                    (span, child)
                }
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
                    input: Input::Shared,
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
        parent: Option<Edge>,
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
                input: Input::Shared,
                child: Self {
                    frames,
                    samples,
                    edge: (has_frames && frames.end != samples.end).then(|| {
                        let (start, end) = parent.map_or((start, end), |edge| {
                            let local = |at: u64| {
                                at.saturating_sub(span.project_start)
                                    .saturating_add(span.source_start)
                            };
                            (local(edge.start), local(edge.end))
                        });
                        Edge {
                            start,
                            end,
                            separate_tail: false,
                        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tap {
    BeforeCut,
    AfterCut,
}

impl MixRun<'_> {
    fn same_clip(&self, other: &Self) -> bool {
        self.segment.clip.id == other.segment.clip.id
            && self.segment.track.id == other.segment.track.id
            && self.segment.source == other.segment.source
    }

    fn same_input(&self, other: &Self) -> bool {
        self.same_clip(other) && self.child == other.child && self.span == other.span
    }

    fn same_preroll(&self, tail: &Self, timeline: Timeline<'_>, rate: u32, from: u64) -> bool {
        let SoundSource::Shot(id) = self.segment.source else {
            return false;
        };
        let Some(shot) = timeline.project.composite_timeline(id) else {
            return false;
        };
        let start = self.span.from_sample(from).source_start;
        self.child.decode_start(shot, start, rate)
            == tail.child.decode_start(shot, tail.span.source_start, rate)
    }
}

impl EditClock {
    pub(super) fn decode_start(self, timeline: Timeline<'_>, at: u64, rate: u32) -> u64 {
        let offset = self.frame_offset();
        let start = seek_decode_start(timeline, at.saturating_sub(offset), rate);
        if start == 0 { 0 } else { start + offset }
    }

    // Can the child's ordinary mix read the tracks already needed for its
    // edge? Check both requests before opening either tree of mixers.
    fn tap(
        &mut self,
        shot: Timeline<'_>,
        kind: TrackKind,
        edge: Edge,
        from: u64,
        rate: u32,
    ) -> Result<Option<Tap>, MediaError> {
        let delay = graph_latency_frames(&shot.audio_mix.lookahead_milliseconds(), rate) as u64;
        let inputs = |clock, end: u64| {
            resolved_runs(
                shot,
                Some(kind),
                from..end.saturating_add(delay),
                rate,
                clock,
            )
        };
        let program = inputs(*self, edge.end)?;
        let Some(first_detector) = program.iter().find(|run| run.input == Input::Detector) else {
            return Ok(None);
        };
        let full = inputs(self.both_inputs(), edge.start)?;
        let context = program.iter().filter(|run| run.input != Input::Program);
        // Shared and detector tracks are summed separately. Preserve the
        // ordinary track's addition order if both groups use the same track.
        let last_shared = program.iter().rfind(|run| run.input == Input::Shared);
        if last_shared.is_none_or(|run| run.segment.track.id != first_detector.segment.track.id)
            && context.clone().count() == full.len()
            && context.zip(&full).all(|(a, b)| a.same_input(b))
        {
            return Ok(Some(Tap::BeforeCut));
        }
        // A nested shot can supply the last sample on the other clock.
        // Its long run may replace that short read only with the same preroll.
        if let [own, detector] = program.as_slice()
            && own.input == Input::Program
            && detector.input == Input::Detector
            && let [both, tail] = full.as_slice()
            && own.same_clip(detector)
            && detector.same_input(both)
            && both.span.project_end == edge.start
            && tail.span.project_start == edge.start
            && tail.span.project_end == edge.end
            && own.same_clip(tail)
            && own.child == tail.child
            && own.span.from_sample(edge.start) == tail.span
        {
            if own.same_preroll(tail, shot, rate, from) {
                return Ok(Some(Tap::AfterCut));
            }
            if edge.end > edge.start.saturating_add(delay) {
                return Ok(None);
            }
            // Both parents still need the same prefix. Only the ordinary
            // mix's lookahead must replay the suffix from its later anchor.
            self.edge = Some(Edge {
                separate_tail: true,
                ..edge
            });
            return Ok(Some(Tap::BeforeCut));
        }
        Ok(None)
    }

    pub(super) fn pair_inputs(
        self,
        runs: &mut Vec<MixRun<'_>>,
        timeline: Timeline<'_>,
        rate: u32,
        input: &std::ops::Range<u64>,
    ) -> Result<(), MediaError> {
        if let Some(edge) = self.edge {
            let tail = runs
                .first()
                .filter(|_| edge.separate_tail)
                .map(|own| MixRun {
                    segment: own.segment.clone(),
                    span: own.span.from_sample(edge.start),
                    child: own.child,
                    input: Input::Detector,
                });
            if let [own, detector] = runs.as_mut_slice()
                && own.input == Input::Program
                && detector.input == Input::Detector
                && own.span.project_start == detector.span.project_start
                && own.span.source_start == detector.span.source_start
                && own.span.project_end == edge.end
                && detector.span.project_end == edge.start
                && let Some(tap) = own.shared_tap(detector, timeline, rate, input.start)?
            {
                own.input = Input::Paired(tap);
                runs.pop();
            }
            runs.extend(tail);
        } else if rate != AUDIO_EDIT_RATE && runs.iter().any(|run| run.child.edge.is_some()) {
            let mut joined: Vec<MixRun<'_>> = Vec::with_capacity(runs.len());
            for mut run in runs.drain(..) {
                if let Some(left) = joined.last_mut()
                    && left.input == Input::Shared
                    && left.span.project_end == run.span.project_start
                    && left.span.source_end == run.span.source_start
                    && run.span.project_end <= input.end
                    && let Some(tap) = run.shared_tap(left, timeline, rate, input.start)?
                {
                    left.span.project_end = run.span.project_end;
                    left.span.source_end = run.span.source_end;
                    left.child = run.child;
                    left.input = Input::Joined(tap);
                } else {
                    joined.push(run);
                }
            }
            *runs = joined;
        }
        Ok(())
    }
}

impl MixRun<'_> {
    // The same child can supply two simultaneous tracks to an edge mixer,
    // or one continuous output ending with the edge. Both must start with
    // exactly the history each separate request would have decoded.
    fn shared_tap(
        &mut self,
        full: &Self,
        timeline: Timeline<'_>,
        rate: u32,
        from: u64,
    ) -> Result<Option<Tap>, MediaError> {
        if let Some(edge) = self.child.edge
            && self.same_clip(full)
            && self.child.both_inputs() == full.child
            && edge.start == full.span.source_end
            && edge.end == self.span.source_end
            && let SoundSource::Shot(id) = self.segment.source
            && let Some(shot) = timeline.project.composite_timeline(id)
        {
            let start = self.span.from_sample(from).source_start;
            let full_start = full.span.from_sample(from).source_start;
            let anchor = self.child.decode_start(shot, start, rate);
            if start == full_start || anchor == self.child.decode_start(shot, full_start, rate) {
                return self
                    .child
                    .tap(shot, self.segment.track.kind, edge, anchor, rate);
            }
        }
        Ok(None)
    }

    pub(super) fn trim_for_edge(&mut self, edge: Edge, input: &std::ops::Range<u64>) -> bool {
        let span = &mut self.span;
        let end = span.project_end.min(input.end);
        // EdgeMix substitutes the program here. Keep a detector that plays
        // beyond the cut continuous so its filters retain their own history.
        if self.input == Input::Detector && end <= edge.end {
            span.project_end = span.project_end.min(edge.start);
            if span.project_end <= span.project_start.max(input.start) {
                return false;
            }
        }
        if let SoundSource::Shot(_) = self.segment.source {
            // Crop the requested output. The child adds its own preroll and lookahead.
            let length = span.project_end.min(input.end) - span.project_start;
            span.source_end = span
                .source_end
                .min(span.source_start.saturating_add(length));
        }
        true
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
    whole_gain_mix: Option<(Rational, TimeCode)>,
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
        let mix = shot.audio_mix;
        let gains_only = mix.buses.is_empty()
            && mix.master.effects.iter().all(|effect| {
                matches!(
                    effect.name.as_str(),
                    "audio_gate" | "audio_compressor" | "audio_true_peak_limiter"
                )
            });
        audio.whole_gain_mix = gains_only.then_some((shot.fps, shot.duration));
        for clip in shot.tracks.iter().flat_map(|track| &track.clips) {
            if let Some(child) = clip.content.composite() {
                let nested = shot_audio(shot, child, known, depth + 1);
                audio.frames |= nested.frames;
                audio.recordings |= nested.recordings;
                audio.effects |= nested.effects;
                if nested.whole_gain_mix != audio.whole_gain_mix
                    || clip.enabled_curve.is_some()
                    || clip.timeline_start != TimeCode::ZERO
                    || clip.source_range != (TimeCode::ZERO..shot.duration)
                {
                    audio.whole_gain_mix = None;
                }
            } else {
                audio.frames |= clip.content.is_media();
                audio.recordings |= clip.sample_audio().is_some();
            }
            if audio.frames && audio.recordings && audio.effects && audio.whole_gain_mix.is_none() {
                break;
            }
        }
    }
    known.insert(id, audio);
    audio
}
