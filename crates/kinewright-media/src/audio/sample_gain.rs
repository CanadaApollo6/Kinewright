//! The same clip envelope for delivery and device-rate playback.
use super::{AudioGainRamp, db_gain};
use kinewright_core::{AUDIO_EDIT_RATE, SampleAudio, rescale_audio_sample};

#[derive(Debug, Clone)]
pub(super) struct SampleGain {
    origin: u64,
    length: u64,
    offset: u64,
    fade_in: u64,
    fade_out: u64,
    anchors: Vec<(u64, f32)>,
}

impl SampleGain {
    pub(super) fn new(audio: &SampleAudio, rate: u32) -> Option<Self> {
        let shape = audio.envelope()?;
        Some(Self {
            // Anchor the original envelope, even if a moved piece puts its
            // beginning before project zero.
            origin: rescale_audio_sample(audio.at.saturating_sub(shape.offset), rate),
            length: shape.length,
            offset: shape.offset.saturating_sub(audio.at),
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
        let delta = sample.saturating_sub(self.origin);
        let elapsed = if rate == AUDIO_EDIT_RATE {
            delta
        } else {
            u64::try_from(u128::from(delta) * u128::from(AUDIO_EDIT_RATE) / u128::from(rate.max(1)))
                .unwrap_or(u64::MAX)
        };
        let at = self.offset.saturating_add(elapsed);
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
