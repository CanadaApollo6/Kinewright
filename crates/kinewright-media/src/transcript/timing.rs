use super::{AssetTranscript, MediaError, Path, Rational, TimeCode, TranscriptJob, recognizer};
use crate::audio::{
    AudioDecoder,
    analysis_clock::{AnalysisClock, RecordingClock, Stamp},
};
use crate::sound_profile::{Measurement, ProfileTarget};
use kinewright_core::{AUDIO_EDIT_RATE, ExportCancellation, frame_to_samples};
use serde::Serialize;
use std::{ops::Range, sync::Arc};

/// Clock observed during recognition, bound to the source and stream selection.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RecordingTiming {
    content: String,
    fps: Rational,
    frames: TimeCode,
    clock: RecordingClock,
}

impl RecordingTiming {
    pub(super) fn new(
        content: String,
        fps: Rational,
        frames: TimeCode,
        clock: RecordingClock,
    ) -> Self {
        Self {
            content,
            fps,
            frames,
            clock,
        }
    }

    /// Require the same content, analysis recipe geometry and selected stream origins.
    #[must_use]
    pub fn matches(
        &self,
        content: &str,
        fps: Rational,
        frames: TimeCode,
        audio: Stamp,
        video: Option<Stamp>,
    ) -> bool {
        self.content == content
            && self.fps == fps
            && self.frames == frames
            && self.clock.audio == audio
            && self.clock.video == video
    }

    /// Pairs of half-open analysis and recording ranges in 48 kHz samples.
    pub fn runs(&self) -> impl ExactSizeIterator<Item = (Range<u64>, Range<u64>)> + '_ {
        self.clock
            .runs
            .iter()
            .map(|r| (r.stream.clone(), r.start..r.end()))
    }
}

pub(crate) struct TimelineWords {
    pub frames: Arc<AssetTranscript>,
    pub timing: WordTiming,
}

pub(crate) enum WordTiming {
    Authored,
    Recognized(Option<Arc<WordSamples>>),
}

impl From<Arc<AssetTranscript>> for TimelineWords {
    fn from(frames: Arc<AssetTranscript>) -> Self {
        Self {
            frames,
            timing: WordTiming::Authored,
        }
    }
}

pub(crate) struct WordSamples {
    pub clock: RecordingClock,
    pub spans: Vec<Range<u64>>,
}

impl WordSamples {
    pub(super) fn new(clock: RecordingClock, words: &[recognizer::Word]) -> Self {
        let samples = |us: u64| u128::from(us) * u128::from(AUDIO_EDIT_RATE);
        let spans = words
            .iter()
            .map(|word| {
                let start = samples(word.start_us) / 1_000_000;
                let end = samples(word.end_us).div_ceil(1_000_000);
                u64::try_from(start).unwrap_or(u64::MAX)..u64::try_from(end).unwrap_or(u64::MAX)
            })
            .collect();
        Self { clock, spans }
    }
}

pub(super) fn feed_limit(fps: Rational, frames: TimeCode) -> u64 {
    frame_to_samples(frames, recognizer::SAMPLE_RATE, fps)
}

/// Old entries have words but no timing. Replay the bounded input once on the
/// worker, without loading a model. A failed replay leaves frame words usable.
pub(super) fn replay(
    job: &TranscriptJob,
    input: &super::Input,
    profile: Option<ProfileTarget>,
) -> Result<Option<RecordingClock>, MediaError> {
    let mut measurement = profile.as_ref().map(|_| Measurement::new());
    let clock = read_clock(
        &input.path,
        job.asset.fps,
        job.asset.duration,
        job.source.as_ref(),
        &job.cancellation,
        measurement.as_mut(),
    )?;
    if let (Some(target), Some(measurement)) = (profile, measurement) {
        input.verify(job)?;
        target.save(measurement.finish()?, &job.cancellation)?;
    }
    Ok(clock)
}

fn read_clock(
    path: &Path,
    fps: Rational,
    frames: TimeCode,
    source: Option<&crate::owned_io::CertifiedSource>,
    cancel: &ExportCancellation,
    mut measurement: Option<&mut Measurement>,
) -> Result<Option<RecordingClock>, MediaError> {
    super::cancelled(cancel)?;
    let end = feed_limit(fps, frames);
    // The profile pass covers the entire source. Count only the prefix the
    // frame-bounded recognizer would have consumed.
    let limit = if measurement.is_some() { u64::MAX } else { end };
    let mut decoder =
        AudioDecoder::open_cancellable(path, recognizer::SAMPLE_RATE, 1, 0..limit, source, cancel)?;
    let mut clock = AnalysisClock::new(&decoder, source);
    let mut fed = 0;
    while let Some(chunk) = clock.next_chunk(&mut decoder, measurement.as_deref_mut())? {
        super::cancelled(cancel)?;
        fed += (chunk.len() as u64).min(end - fed);
        if fed == end && measurement.is_none() {
            break;
        }
    }
    super::cancelled(cancel)?;
    Ok(clock.finish(fed))
}

#[cfg(any(test, feature = "test-util"))]
impl super::StoredSourceTranscript {
    /// Associate known fixture words with the decoder's measured recording clock.
    /// # Errors
    /// Returns the file or decoder error for an unreadable fixture.
    pub fn fixture(
        asset: &kinewright_core::MediaAsset,
        words: Vec<kinewright_core::dialogue::Word>,
    ) -> Result<Self, MediaError> {
        let content = crate::sha256_file(&asset.path)?;
        let clock = read_clock(
            &asset.path,
            asset.fps,
            asset.duration,
            None,
            &ExportCancellation::default(),
            None,
        )?
        .ok_or_else(|| MediaError::Backend("Missing fixture timing".into()))?;
        Ok(Self {
            audio_stream: clock.audio.0,
            recogniser_key: "fixture".into(),
            recording: Some(RecordingTiming::new(
                content.clone(),
                asset.fps,
                asset.duration,
                clock.bound(&content),
            )),
            words,
        })
    }
}
