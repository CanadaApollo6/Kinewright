//! A shot's local zero on the project's 48 kHz clock. A trimmed shot
//! starting at project zero has a negative origin.
use super::{
    AudioSampleSpan, COMPOSITE_DEPTH_MAX, CompositeId, HashMap, SoundSegment, SoundSource, Timeline,
};
use kinewright_core::{AUDIO_EDIT_RATE, rescale_audio_sample};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EditClock(i128);

pub(super) struct MixRun<'a> {
    pub(super) segment: SoundSegment<'a>,
    pub(super) span: AudioSampleSpan,
    pub(super) child: EditClock,
}

impl EditClock {
    fn device(self, at: i128, rate: u32) -> i128 {
        let scale =
            |sample: i128| (sample * i128::from(rate)).div_euclid(i128::from(AUDIO_EDIT_RATE));
        scale(self.0 + at) - scale(self.0)
    }

    fn at(self, at: u64, rate: u32) -> u64 {
        u64::try_from(self.device(i128::from(at), rate)).unwrap_or(u64::MAX)
    }

    pub(super) fn envelope(self, at: u64, offset: u64, rate: u32) -> (i128, u64) {
        let origin = i128::from(at) - i128::from(offset);
        let before_zero = (-self.0 - origin).max(0);
        (
            self.device(origin + before_zero, rate),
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
        let mut runs: Vec<_> = segments
            .into_iter()
            .map(|segment| {
                let mut child = Self::default();
                let span = if rate != AUDIO_EDIT_RATE
                    && let SoundSource::Shot(id) = segment.source
                    && has_sample_audio(timeline, id, &mut shots, 0)
                {
                    let edit = segment.samples(timeline.fps, AUDIO_EDIT_RATE);
                    child = Self(
                        self.0 + i128::from(edit.project_start) - i128::from(edit.source_start),
                    );
                    AudioSampleSpan {
                        project_start: self.at(edit.project_start, rate),
                        project_end: self.at(edit.project_end, rate),
                        source_start: child.at(edit.source_start, rate),
                        source_end: child.at(edit.source_end, rate),
                    }
                } else if segment.clip.sample_audio().is_some() {
                    segment.samples(timeline.fps, AUDIO_EDIT_RATE)
                } else {
                    segment.samples(timeline.fps, rate)
                };
                MixRun {
                    segment,
                    span,
                    child,
                }
            })
            .collect();
        if rate != AUDIO_EDIT_RATE {
            for pieces in runs.chunk_by_mut(continuous) {
                if pieces[0].segment.clip.sample_audio().is_some() {
                    self.project_recording(pieces, rate);
                }
            }
        }
        runs
    }

    // Both clocks advance together across a split. Fit the whole selection
    // once, before discarding any pieces that precede a seek.
    fn project_recording(self, pieces: &mut [MixRun<'_>], rate: u32) {
        let head = pieces[0].span;
        let tail = pieces[pieces.len() - 1].span;
        let start = self.at(head.project_start, rate);
        let end = self.at(tail.project_end, rate);
        let source = rescale_audio_sample(head.source_start, rate)
            .max(rescale_audio_sample(tail.source_end, rate).saturating_sub(end - start));
        for piece in pieces {
            let span = &mut piece.span;
            span.project_start = self.at(span.project_start, rate);
            span.project_end = self.at(span.project_end, rate);
            span.source_start = source.saturating_add(span.project_start - start);
            span.source_end = source.saturating_add(span.project_end - start);
        }
    }
}

fn continuous(left: &MixRun<'_>, right: &MixRun<'_>) -> bool {
    left.segment.track.id == right.segment.track.id
        && left.segment.source == right.segment.source
        && left.segment.clip.sample_audio().is_some()
        && right.segment.clip.sample_audio().is_some()
        && left.span.project_end == right.span.project_start
        && left.span.source_end == right.span.source_start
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
