//! Where decoded sound sits in its file.
//!
//! A sample's place is its number, counted from the first sample a read from
//! the start of the file returns. A read that begins in the middle has to find
//! that number for the first frame it decodes. Most containers stamp packets
//! finely enough to say. Matroska and `WebM` round to a millisecond, which is
//! 48 samples at 48 kHz, and some recordings stamp packets tens of
//! milliseconds late for seconds at a time. An MP4 copied from one keeps those
//! stamps. There, a [`PacketIndex`](super::packet_index::PacketIndex) counts
//! the samples in the packets before it instead.
use ffmpeg_next as ffmpeg;

/// How far a timestamp may stray from the sample count and still be taken for
/// jitter. A clock that drifts further is followed a little at a time, so that
/// a cut there neither repeats nor drops sound anyone could hear. Past twice
/// this the recording has a hole, and the timestamp says where the sound
/// belongs.
const JITTER_MILLISECONDS: i64 = 100;
/// Drift is followed by at most one sample in this many, which outruns any
/// real pair of clocks and is too little to hear.
const DRIFT_STEP: i64 = 1_000;

/// A timestamp as a sample number, rounded to the nearest. A container that
/// ticks faster than the sample rate rounded it by less than half a sample.
pub(super) fn nearest_sample(timestamp: i64, time_base: ffmpeg::Rational, rate: u32) -> i64 {
    let ticks = i128::from(time_base.denominator()).max(1);
    let samples = i128::from(timestamp) * i128::from(time_base.numerator()) * i128::from(rate);
    i64::try_from((2 * samples + ticks).div_euclid(2 * ticks)).unwrap_or(i64::MAX)
}

/// Counts samples from the first one placed.
pub(super) struct SampleClock {
    next: i64,
    rate: u32,
    /// How far the timestamps were from the count at the start. `None` until
    /// the first one is seen.
    offset: Option<i64>,
}

impl SampleClock {
    pub(super) const fn starting_at(next: i64, rate: u32) -> Self {
        Self {
            next,
            rate,
            offset: Some(0),
        }
    }

    /// Let the timestamps keep the distance they have from a count that began
    /// elsewhere, so that a read returns as many samples as it asked for.
    pub(super) const fn at_any_offset(mut self) -> Self {
        self.offset = None;
        self
    }

    /// The place of the next `samples` samples, whose timestamp says `stamp`.
    pub(super) fn place(&mut self, stamp: Option<i64>, samples: usize) -> i64 {
        let samples = i64::try_from(samples).unwrap_or(i64::MAX);
        let jitter = i64::from(self.rate) * JITTER_MILLISECONDS / 1_000;
        let error = stamp.map_or(0, |stamp| {
            let error = stamp.saturating_sub(self.next);
            error.saturating_sub(*self.offset.get_or_insert(error))
        });
        let excess = error.saturating_abs().saturating_sub(jitter);
        let start = if excess > jitter {
            self.next.saturating_add(error)
        } else {
            let step = excess.clamp(0, samples / DRIFT_STEP + 1);
            self.next.saturating_add(step * error.signum())
        };
        self.next = start.saturating_add(samples);
        start
    }
}

/// The part of a stream that a packet index needs.
#[derive(Clone, Copy)]
pub(super) struct IndexedStream {
    pub(super) index: usize,
    pub(super) time_base: ffmpeg::Rational,
    pub(super) start: i64,
    pub(super) rate: u32,
    /// Whether its timestamps cannot place a sample, so its packets have to be
    /// counted.
    pub(super) needs_index: bool,
    /// A complete count can verify the stamps of uncompressed NUT packets.
    pub(super) nut_pcm: bool,
}

/// Whether a seek needs packet counts to recover the sample position.
pub(super) fn needs_index(
    container: &str,
    stream: &ffmpeg::Stream<'_>,
    rate: u32,
    positioned: bool,
) -> bool {
    let base = stream.time_base();
    let tick = i64::from(base.numerator()) * i64::from(rate);
    let second = i64::from(base.denominator()).max(1);
    container.contains("matroska")
        // NUT can stamp each packet independently, even in sample units.
        // A seek must keep the edit clock's earlier jitter correction.
        || (positioned && container == "nut")
        // A tick of whole samples is a sample count: AVI counts MP3 frames.
        || (tick > second && tick % second != 0)
        // MP4 keeps the rounded stamps of a Matroska recording copied into it.
        // It stamps uncompressed sound by the sample.
        || (container.contains("mp4")
            && !stream.parameters().id().name().starts_with("pcm_")
            && kinewright_media_input::packet_samples::stamps_stray(stream))
}
