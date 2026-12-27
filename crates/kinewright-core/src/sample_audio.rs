//! A sample is a whole stereo frame. Both clocks run at 48 kHz.
use crate::{AssetId, Clip, ClipContent, ClipId, OpError, Rational, TimeCode, Timeline, TrackId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::ops::Range;

pub const AUDIO_EDIT_RATE: u32 = 48_000;

/// Convert a project-frame boundary to an audio-device sample-frame boundary.
#[must_use]
pub fn frame_to_samples(frame: TimeCode, sample_rate: u32, fps: Rational) -> u64 {
    if frame.0 <= 0 || sample_rate == 0 || !fps.is_valid() {
        return 0;
    }
    let numerator = u128::try_from(frame.0)
        .unwrap_or_default()
        .saturating_mul(u128::from(sample_rate))
        .saturating_mul(u128::from(fps.denominator()));
    let samples = numerator / u128::from(fps.numerator());
    u64::try_from(samples).unwrap_or(u64::MAX)
}

/// The half-open range of picture frames touched by a range of sample frames.
/// Each picture owns the samples between consecutive [`frame_to_samples`]
/// boundaries. At fractional rates that can include a sample just before
/// the picture's nominal timestamp. A zero sample rate gives an empty range.
#[must_use]
pub fn frames_covering_samples(
    samples: &Range<u64>,
    sample_rate: u32,
    fps: Rational,
) -> Range<TimeCode> {
    if sample_rate == 0 || !fps.is_valid() {
        return TimeCode::ZERO..TimeCode::ZERO;
    }
    let first_boundary_at_or_after = |sample: u128| {
        (sample * u128::from(fps.numerator()))
            .div_ceil(u128::from(sample_rate) * u128::from(fps.denominator()))
    };
    let frame = |index| TimeCode(i64::try_from(index).unwrap_or(i64::MAX));
    let start = frame(first_boundary_at_or_after(u128::from(samples.start) + 1) - 1);
    if samples.is_empty() {
        return start..start;
    }
    start..frame(first_boundary_at_or_after(u128::from(samples.end)))
}

/// A source selection at its exact timeline position. The source and timeline
/// have equal lengths. Media measures `decoded_frames` before the first edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleAudio {
    pub at: u64,
    pub source: Range<u64>,
    pub decoded_frames: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Box<SourceAudioSettings>>,
}

/// Clip-local processing for a recording. The first non-default setting
/// allocates one box and clearing the last setting releases it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceAudioSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<SampleEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<SpectralCorrection>,
}

/// One reversible reduction in an absolute, half-open region of the recording.
/// Keep the full region on every cut so synthesis sees the original edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpectralCorrection {
    /// Stereo frames at 48 kHz, up to 30 seconds.
    pub frames: Range<u64>,
    pub band_hz: Range<u32>,
    /// Positive reduction in tenths of a dB. Zero leaves samples unchanged.
    pub attenuation_tenth_db: u16,
    pub enabled: bool,
}

/// The original envelope survives a cut. Each piece reads its own part from
/// offset, so a cut through a fade or between two keys cannot change the mix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleEnvelope {
    pub offset: u64,
    pub length: u64,
    pub fade_in: u64,
    pub fade_out: u64,
    pub gain: Vec<SampleGain>,
}

/// An absolute gain in tenths of a dB at a sample local to the envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleGain {
    pub at: u64,
    pub tenth_db: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum AudioEdit {
    /// Keep the audible part of an existing real-time audio track clip.
    Convert {
        decoded_frames: u64,
    },
    /// Use an entire audio-only recording measured to match the current cut.
    ReplaceTake {
        asset: AssetId,
        decoded_frames: u64,
    },
    /// Absolute timeline sample at which the right piece starts.
    Split {
        at: u64,
    },
    /// Reunite adjacent pieces of the same recording and envelope.
    Join {
        right: ClipId,
    },
    /// Change the source edges without moving the surviving sound.
    Trim {
        source: Range<u64>,
    },
    Slip {
        source_start: u64,
    },
    Move {
        track: TrackId,
        at: u64,
    },
    /// Replace the source repair, or clear it with None.
    SpectralRepair {
        // Only explicit null clears a repair. Omission is a malformed edit.
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(required, schema_with = "Option::<SpectralCorrection>::json_schema")]
        repair: Option<SpectralCorrection>,
    },
    /// Replace all sample fades and gain keys. Empty gain uses the clip scalar.
    Shape {
        fade_in: u64,
        fade_out: u64,
        gain: Vec<SampleGain>,
    },
}

impl Clip {
    #[must_use]
    pub const fn sample_audio(&self) -> Option<&SampleAudio> {
        match &self.content {
            ClipContent::SampleAudio(audio) => Some(audio),
            _ => None,
        }
    }

    pub(crate) fn placement_key(&self) -> (TimeCode, u64, ClipId) {
        (
            self.timeline_start,
            self.sample_audio().map_or(0, |audio| audio.at),
            self.id,
        )
    }

    pub(crate) fn require_frame_edit(&self) -> Result<(), OpError> {
        if self.sample_audio().is_some() {
            return Err(invalid(self.id, "edit this recording in samples"));
        }
        Ok(())
    }
}

pub(crate) const fn invalid(clip: ClipId, reason: &'static str) -> OpError {
    OpError::InvalidSampleAudio { clip, reason }
}

impl SampleAudio {
    #[must_use]
    pub fn envelope(&self) -> Option<&SampleEnvelope> {
        self.settings.as_deref()?.envelope.as_ref()
    }

    /// Includes bypassed repairs and regions outside the current cut.
    #[must_use]
    pub fn spectral_repair(&self) -> Option<&SpectralCorrection> {
        self.settings.as_deref()?.repair.as_ref()
    }

    pub(crate) fn edit_settings(&mut self, edit: impl FnOnce(&mut SourceAudioSettings)) {
        let settings = self.settings.get_or_insert_with(Box::default);
        edit(settings);
        if **settings == SourceAudioSettings::default() {
            self.settings = None;
        }
    }

    /// The half-open project range in stereo sample frames.
    ///
    /// # Errors
    /// Refuses an empty selection, an overrun or an unrepresentable endpoint.
    pub fn project(&self) -> Result<Range<u64>, OpError> {
        let length = self
            .source
            .end
            .checked_sub(self.source.start)
            .filter(|&n| {
                n > 0
                    && self.source.end <= self.decoded_frames
                    && i64::try_from(self.decoded_frames).is_ok()
            })
            .ok_or(OpError::TimeOverflow)?;
        let end = self
            .at
            .checked_add(length)
            .filter(|&n| i64::try_from(n).is_ok())
            .ok_or(OpError::TimeOverflow)?;
        Ok(self.at..end)
    }

    pub(crate) fn frames(&self, fps: Rational) -> Result<Range<TimeCode>, OpError> {
        let samples = self.project()?;
        let frames = frames_covering_samples(&samples, AUDIO_EDIT_RATE, fps);
        if frames.is_empty() || frame_to_samples(frames.end, AUDIO_EDIT_RATE, fps) < samples.end {
            return Err(OpError::TimeOverflow);
        }
        Ok(frames)
    }
}

/// A run before gain or mixing. Legacy clips can have more or less source
/// than fits their placement. Sample edits always play one for one at 48 kHz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioSampleSpan {
    pub project_start: u64,
    pub project_end: u64,
    pub source_start: u64,
    pub source_end: u64,
}

#[must_use]
pub fn rescale_audio_sample(at: u64, output_rate: u32) -> u64 {
    u64::try_from(u128::from(at) * u128::from(output_rate) / u128::from(AUDIO_EDIT_RATE))
        .unwrap_or(u64::MAX)
}

impl AudioSampleSpan {
    /// Resolve a validated enabled run, preserving the original source clock
    /// when a frame request clips either end.
    #[must_use]
    pub fn for_run(
        clip: &Clip,
        project: &Range<TimeCode>,
        project_rate: Rational,
        source: &Range<TimeCode>,
        source_rate: Rational,
        output_rate: u32,
    ) -> Self {
        let project_start = frame_to_samples(project.start, output_rate, project_rate);
        let project_end = frame_to_samples(project.end, output_rate, project_rate);
        if let Some(audio) = clip.sample_audio() {
            let scale = |at| rescale_audio_sample(at, output_rate);
            let start = scale(audio.at);
            let end = scale(
                audio
                    .at
                    .saturating_add(audio.source.end.saturating_sub(audio.source.start)),
            );
            // The covering picture can start later on the device clock than
            // its first edit sample. Only a shorter request trims the start.
            let first = if project.start == clip.timeline_start {
                start
            } else {
                project_start.clamp(start, end)
            };
            let last = project_end.clamp(first, end);
            // The position of source zero survives a split or trim. Floor it
            // on the same clock as both project edges, even before time zero.
            let origin =
                (i128::from(audio.at) - i128::from(audio.source.start)) * i128::from(output_rate);
            let zero = origin.div_euclid(i128::from(AUDIO_EDIT_RATE));
            let source_at =
                |sample: u64| u64::try_from(i128::from(sample) - zero).unwrap_or(u64::MAX);
            return Self {
                project_start: first,
                project_end: last,
                source_start: source_at(first),
                source_end: source_at(last),
            };
        }
        Self {
            project_start,
            project_end,
            source_start: frame_to_samples(source.start, output_rate, source_rate),
            source_end: frame_to_samples(source.end, output_rate, source_rate),
        }
    }

    #[must_use]
    pub fn from_sample(mut self, from: u64) -> Self {
        let skip = from.saturating_sub(self.project_start);
        self.project_start = self.project_start.max(from);
        self.source_start = self.source_start.saturating_add(skip);
        self
    }
}

impl Timeline<'_> {
    /// The entire recording's clocks, independent of mute or mixer routing.
    ///
    /// # Errors
    /// Refuses picture-only, retimed or non-recording clips.
    pub fn audio_samples(self, clip: &Clip) -> Result<AudioSampleSpan, OpError> {
        if !self.project.clip_plays_media(clip) || !clip.plays_in_real_time() {
            return Err(invalid(clip.id, "choose a real-time recording with sound"));
        }
        let rate = self
            .project
            .asset(clip.asset)
            .ok_or(OpError::MissingAsset(clip.asset))?
            .fps;
        let end = clip
            .timeline_start
            .checked_add(self.clip_duration(clip)?)
            .ok_or(OpError::TimeOverflow)?;
        Ok(AudioSampleSpan::for_run(
            clip,
            &(clip.timeline_start..end),
            self.fps,
            &clip.source_range,
            rate,
            AUDIO_EDIT_RATE,
        ))
    }

    /// End of the requested output, including all picture frames. If only
    /// sample-edited sound reaches the last frame, stop at its last sample.
    #[must_use]
    pub fn audio_end(self, end: TimeCode, output_rate: u32) -> u64 {
        let boundary = frame_to_samples(end, output_rate, self.fps);
        if end != self.duration {
            return boundary;
        }
        let mut last = 0;
        for clip in self.tracks.iter().filter_map(|track| track.clips.last()) {
            let Some(clip_end) = self
                .clip_duration(clip)
                .ok()
                .and_then(|d| clip.timeline_start.checked_add(d))
            else {
                return boundary;
            };
            if clip_end == end {
                let Some(audio) = clip.sample_audio() else {
                    return boundary;
                };
                let Ok(span) = audio.project() else {
                    return boundary;
                };
                last = last.max(span.end);
            }
        }
        if last == 0 {
            boundary
        } else {
            rescale_audio_sample(last, output_rate)
        }
    }
}
