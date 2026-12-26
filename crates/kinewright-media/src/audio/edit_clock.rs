//! A shot's local zero on the project's 48 kHz clock. A trimmed shot
//! starting at project zero has a negative origin.
use super::{
    AudioSampleSpan, COMPOSITE_DEPTH_MAX, CompositeId, HashMap, SoundSegment, SoundSource, Timeline,
};
use kinewright_core::AUDIO_EDIT_RATE;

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
        segments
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
                    self.project(edit, rate)
                } else if rate != AUDIO_EDIT_RATE && segment.clip.sample_audio().is_some() {
                    self.project(segment.samples(timeline.fps, AUDIO_EDIT_RATE), rate)
                } else {
                    segment.samples(timeline.fps, rate)
                };
                MixRun {
                    segment,
                    span,
                    child,
                }
            })
            .collect()
    }

    fn project(self, edit: AudioSampleSpan, rate: u32) -> AudioSampleSpan {
        let origin = i128::from(edit.project_start) - i128::from(edit.source_start);
        let source = Self(self.0 + origin);
        AudioSampleSpan {
            project_start: self.at(edit.project_start, rate),
            project_end: self.at(edit.project_end, rate),
            source_start: source.at(edit.source_start, rate),
            source_end: source.at(edit.source_end, rate),
        }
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
