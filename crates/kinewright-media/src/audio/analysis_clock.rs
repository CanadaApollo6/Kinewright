//! Analysis concatenates decoded samples. Edits follow the picture clock and
//! leave holes between runs. Track just the discontinuities during the read.
use super::{
    AudioDecoder, IndexedStream, nearest_sample, normalized_start, positioned, timestamp_to_samples,
};
use crate::{owned_io::CertifiedSource, sound_profile::Measurement};
use ffmpeg_next as ffmpeg;
use kinewright_core::{AUDIO_EDIT_RATE, MediaError};
use serde::{Deserialize, Serialize};
use std::ops::Range;

const MAX_RUNS: usize = 4096;
pub(crate) type Stamp = (u32, (i64, i64), i64);

fn stamp(stream: &ffmpeg::Stream<'_>) -> Option<Stamp> {
    let base = stream.time_base();
    Some((
        stream.index().try_into().ok()?,
        (base.numerator().into(), base.denominator().into()),
        normalized_start(stream.start_time()),
    ))
}

/// Both coordinates count 48 kHz samples. The first audible run can begin
/// partway through the analysis when the recording starts before picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Run {
    pub stream: Range<u64>,
    pub start: u64,
}

impl Run {
    pub fn end(&self) -> u64 {
        self.start + (self.stream.end - self.stream.start)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecordingClock {
    pub audio: Stamp,
    pub video: Option<Stamp>,
    #[serde(deserialize_with = "bounded_runs")]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub checksum: [u8; 32],
}

// Preserve legacy frame words when a clock exceeds the worker's limit.
// Never allocate the rest of an oversized run table on cache restore.
fn bounded_runs<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Vec<Run>, D::Error> {
    struct Runs;
    impl<'de> serde::de::Visitor<'de> for Runs {
        type Value = Vec<Run>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("recording runs")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut runs = Vec::new();
            while let Some(run) = seq.next_element()? {
                if runs.len() == MAX_RUNS {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    return Ok(Vec::new());
                }
                runs.push(run);
            }
            Ok(runs)
        }
    }
    decoder.deserialize_seq(Runs)
}

impl RecordingClock {
    // JsonCache buffers each field through the versioned envelope. A
    // malformed optional table must not invalidate independent frame data.
    pub fn cached<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<Self>, D::Error> {
        Self::deserialize(decoder).map(Some).or(Ok(None))
    }

    // A suffix of a valid map can look exactly like a late first run. Check
    // all coordinates and both origins before using holes as silence evidence.
    fn checksum(&self, version: &str, content: &str) -> [u8; 32] {
        let mut hash = kinewright_hash::Sha256::new();
        let header = serde_json::to_vec(&(version, content, self.audio, self.video))
            .expect("recording clock header");
        hash.update(&header);
        for run in &self.runs {
            for value in [run.stream.start, run.stream.end, run.start] {
                hash.update(&value.to_le_bytes());
            }
        }
        hash.finalize()
    }

    pub fn bound(mut self, content: &str) -> Self {
        self.checksum = self.checksum("recording-v2", content);
        self
    }

    pub fn valid(&self, content: &str, limit: u64) -> bool {
        // Earlier video maps can have the estimated Matroska origin even
        // when the first picture was later. Rebuild those from the source.
        self.well_formed(limit)
            && (self.checksum == self.checksum("recording-v2", content)
                || (self.video.is_none()
                    && self.checksum == self.checksum("recording-v1", content)))
    }

    fn well_formed(&self, limit: u64) -> bool {
        (self.video.is_some() || !self.runs.is_empty())
            && limit > 0
            && self.runs.len() <= MAX_RUNS
            && self.runs.iter().all(|run| {
                !run.stream.is_empty()
                    && run.stream.end <= limit
                    && run
                        .start
                        .checked_add(run.stream.end - run.stream.start)
                        .is_some()
            })
            && self.runs.windows(2).all(|pair| {
                pair[0].stream.end == pair[1].stream.start && pair[0].end() < pair[1].start
            })
    }

    /// Keep the first and last audible samples of an event, excluding cuts
    /// wholly in a hole. A word across a gap still produces one caption.
    pub fn project(&self, event: Range<u64>, cut: Range<u64>) -> Option<Range<u64>> {
        let first = self
            .runs
            .partition_point(|r| r.stream.end <= event.start || r.end() <= cut.start);
        let end = self
            .runs
            .partition_point(|r| r.stream.start < event.end && r.start < cut.end);
        let runs = self.runs.get(first..end)?;
        let left = runs.first()?;
        let right = runs.last()?;
        let start = cut
            .start
            .max(left.start + event.start.saturating_sub(left.stream.start));
        let end = cut
            .end
            .min(right.start + (event.end.min(right.stream.end) - right.stream.start));
        (start < end).then_some(start..end)
    }
}

pub(crate) struct AnalysisClock(Option<Builder>);

struct Builder {
    stream: IndexedStream,
    output_rate: u32,
    offset: i64,
    native: i64,
    lead: u64,
    run: Option<positioned::Run>,
    clock: RecordingClock,
}

impl AnalysisClock {
    pub fn new(decoder: &AudioDecoder, source: Option<&CertifiedSource>) -> Self {
        Self(Builder::new(decoder, source))
    }

    pub fn next_chunk(
        &mut self,
        decoder: &mut AudioDecoder,
        mut profile: Option<&mut Measurement>,
    ) -> Result<Option<Vec<f32>>, MediaError> {
        let chunk = decoder.next_chunk_with(&mut |frame| {
            if let Some(builder) = &mut self.0
                && builder.observe(frame).is_none()
            {
                // An ambiguous edit clock need not prevent a frame analysis.
                self.0 = None;
            }
            if let Some(measurement) = &mut profile {
                measurement.source(frame)?;
            }
            Ok(())
        })?;
        if let (Some(measurement), Some(samples)) = (profile, &chunk) {
            measurement.mono(samples);
        }
        Ok(chunk)
    }

    pub fn finish(self, fed: u64) -> Option<RecordingClock> {
        let mut builder = self.0?;
        let end = fed.checked_mul(u64::from(AUDIO_EDIT_RATE / builder.output_rate))?;
        let clock = &mut builder.clock;
        clock.runs.retain(|run| run.stream.start < end);
        if let Some(last) = clock.runs.last_mut() {
            last.stream.end = last.stream.end.min(end);
        } else if builder.native == 0 || builder.offset >= 0 {
            return None;
        }
        // A real decoded prefix can lie entirely before picture. Retain its
        // empty run list so it cannot be confused with a failed read.
        clock.well_formed(end).then_some(builder.clock)
    }
}

impl Builder {
    fn new(decoder: &AudioDecoder, source: Option<&CertifiedSource>) -> Option<Self> {
        let input = &decoder.input;
        let audio = input.stream(decoder.stream.index)?;
        let video = match source.and_then(CertifiedSource::selected_streams) {
            Some((Some(index), _)) => Some(stamp(&input.stream(index)?)?),
            Some((None, _)) => None,
            None => crate::codec_policy::best_stream(input, ffmpeg::media::Type::Video)
                .as_ref()
                .and_then(stamp),
        };
        Some(Self {
            stream: decoder.stream,
            output_rate: decoder.output_rate,
            offset: positioned::picture_offset(input, source, &audio).ok()?,
            native: 0,
            lead: 0,
            run: None,
            clock: RecordingClock {
                audio: stamp(&audio)?,
                video,
                runs: Vec::new(),
                checksum: [0; 32],
            },
        })
    }

    fn observe(&mut self, frame: &ffmpeg::frame::Audio) -> Option<()> {
        let rate = frame.rate();
        if rate == 0 || rate != self.stream.rate || frame.is_corrupt() || frame.has_decode_errors()
        {
            return None;
        }
        let pts = frame.timestamp()?.checked_sub(self.stream.start)?;
        let stamp = nearest_sample(pts, self.stream.time_base, rate);
        if stamp == i64::MAX {
            return None;
        }
        let size = i64::try_from(frame.samples()).ok()?;
        let base = ffmpeg::Rational(1, i32::try_from(rate).ok()?);
        let at = |n| nearest_sample(n, base, AUDIO_EDIT_RATE);
        // The legacy read pads only its first chunk, by at most a second.
        if self.run.is_none() {
            let lead = timestamp_to_samples(pts, self.stream.time_base, self.output_rate);
            self.lead = lead.min(u64::from(self.output_rate))
                * u64::from(AUDIO_EDIT_RATE / self.output_rate);
        }
        let previous = self.run.as_ref().map(positioned::Run::next_sample);
        let run = self
            .run
            .get_or_insert_with(|| positioned::Run::starting_at(stamp.max(0), self.stream));
        let first = run
            .advance(previous.map(|_| stamp), size)
            .ok()?
            .checked_sub(size)?;
        let stream = |native| u64::try_from(at(native)).ok()?.checked_add(self.lead);
        let start = stream(self.native)?;
        self.native = self.native.checked_add(size)?;
        let end = stream(self.native)?;
        if previous == Some(first)
            && let Some(last) = self.clock.runs.last_mut()
        {
            last.stream.end = end;
        } else {
            let recording = at(first).checked_add(self.offset)?;
            let skip = recording.min(0).unsigned_abs();
            let start = start.checked_add(skip)?;
            if start < end {
                if self.clock.runs.len() >= MAX_RUNS {
                    return None;
                }
                self.clock.runs.push(Run {
                    stream: start..end,
                    start: recording.max(0).cast_unsigned(),
                });
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sound_recordings_without_video_keep_their_first_version_map() {
        for video in [None, Some((0, (1, 1000), 0))] {
            let mut clock = RecordingClock {
                audio: (1, (1, 48_000), 0),
                video,
                runs: vec![Run {
                    stream: 0..480,
                    start: 0,
                }],
                checksum: [0; 32],
            };
            let mut old = kinewright_hash::Sha256::new();
            let header =
                serde_json::to_vec(&("recording-v1", "recording", clock.audio, video)).unwrap();
            old.update(&header);
            for n in [0_u64, 480, 0] {
                old.update(&n.to_le_bytes());
            }
            clock.checksum = old.finalize();
            assert_eq!(clock.valid("recording", 480), video.is_none());
            assert!(!clock.valid("another recording", 480));
            clock.runs[0].start = 1;
            assert!(!clock.valid("recording", 480));
        }
    }
}
