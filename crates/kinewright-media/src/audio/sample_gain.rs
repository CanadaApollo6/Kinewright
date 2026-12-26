//! The same clip envelope for delivery and device-rate playback.
use super::{AudioGainRamp, EditClock, db_gain};
use kinewright_core::{AUDIO_EDIT_RATE, SampleAudio};

#[derive(Debug, Clone)]
pub(super) struct SampleGain {
    origin: i128,
    length: u64,
    offset: u64,
    fade_in: u64,
    fade_out: u64,
    anchors: Vec<(u64, f32)>,
}

impl SampleGain {
    pub(super) fn new(audio: &SampleAudio, rate: u32, clock: EditClock) -> Option<Self> {
        let shape = audio.envelope()?;
        let (origin, offset) = clock.envelope(audio.at, shape.offset, rate);
        Some(Self {
            origin,
            length: shape.length,
            offset,
            fade_in: shape.fade_in,
            fade_out: shape.fade_out,
            anchors: shape
                .gain
                .iter()
                .map(|key| (key.at, db_gain(i64::from(key.tenth_db))))
                .collect(),
        })
    }

    pub(super) fn replaces_scalar(&self) -> bool {
        !self.anchors.is_empty()
    }

    pub(super) fn at(&self, sample: u64, rate: u32) -> f32 {
        // A shot detector can read before project zero. Walk the envelope back
        // from its anchor with the same floor rule as the recording clock.
        let delta = i128::from(sample) - self.origin;
        let elapsed = if rate == AUDIO_EDIT_RATE {
            delta
        } else {
            (delta * i128::from(AUDIO_EDIT_RATE)).div_euclid(i128::from(rate.max(1)))
        };
        let at = u64::try_from((i128::from(self.offset) + elapsed).max(0)).unwrap_or(u64::MAX);
        let gain = match self
            .anchors
            .split_at(self.anchors.partition_point(|(x, _)| *x <= at))
        {
            ([.., (left, a)], [(right, b), ..]) => {
                let t = AudioGainRamp {
                    start_sample: *left,
                    end_sample: *right + 1,
                }
                .gain_at(at);
                a + t * (b - a)
            }
            ([.., (_, g)], []) | ([], [(_, g), ..]) => *g,
            ([], []) => 1.0,
        };
        gain * edge(at, self.fade_in)
            * edge(
                self.length.saturating_sub(1).saturating_sub(at),
                self.fade_out,
            )
    }
}

fn edge(distance: u64, length: u64) -> f32 {
    if distance >= length {
        return 1.0;
    }
    if length == 1 {
        return 0.0;
    }
    AudioGainRamp {
        start_sample: 0,
        end_sample: length,
    }
    .gain_at(distance)
}
