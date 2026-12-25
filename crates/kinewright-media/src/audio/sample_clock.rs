//! Where decoded sound sits in its file.
//!
//! A sample's place is its number, counted from the first sample a read from
//! the start of the file returns. A read that begins in the middle has to find
//! that number for the first frame it decodes. Most containers stamp packets
//! finely enough to say. Matroska and `WebM` round to a millisecond, which is
//! 48 samples at 48 kHz, and some recordings stamp packets tens of
//! milliseconds late for seconds at a time. There, [`PacketIndex`] counts the
//! samples in the packets before it instead.
use std::{
    os::unix::fs::MetadataExt as _,
    path::Path,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
};

use ffmpeg_next as ffmpeg;
use kinewright_core::MediaError;
use kinewright_media_input::packet_samples::PacketSamples;

use super::check_cancel;
use crate::owned_io::{CertifiedSource, DecodeInput};

/// How far a timestamp may stray from the sample count and still be taken for
/// jitter. Past this the recording has a hole or its clocks have drifted
/// apart, and the timestamp says where the sound belongs.
const JITTER_MILLISECONDS: i64 = 100;
/// Files whose packet index is kept: 16 bytes for each packet, or about 3 MB
/// for an hour of Opus.
const KEPT_INDEXES: usize = 16;

/// A timestamp as a sample number, rounded to the nearest. A container that
/// ticks faster than the sample rate rounded it by less than half a sample.
pub(super) fn nearest_sample(timestamp: i64, time_base: ffmpeg::Rational, rate: u32) -> i64 {
    let ticks = i128::from(time_base.denominator()).max(1);
    let samples = i128::from(timestamp) * i128::from(time_base.numerator()) * i128::from(rate);
    i64::try_from((2 * samples + ticks).div_euclid(2 * ticks)).unwrap_or(i64::MAX)
}

fn strayed(stamp: i64, counted: i64, rate: u32) -> bool {
    stamp.saturating_sub(counted).saturating_abs() > i64::from(rate) * JITTER_MILLISECONDS / 1_000
}

/// Counts samples from the first one placed.
pub(super) struct SampleClock {
    next: i64,
    rate: u32,
}

impl SampleClock {
    pub(super) const fn starting_at(next: i64, rate: u32) -> Self {
        Self { next, rate }
    }

    /// The place of the next `samples` samples, whose timestamp says `stamp`.
    pub(super) fn place(&mut self, stamp: Option<i64>, samples: usize) -> i64 {
        let start = stamp
            .filter(|stamp| strayed(*stamp, self.next, self.rate))
            .unwrap_or(self.next);
        self.next = start.saturating_add(i64::try_from(samples).unwrap_or(i64::MAX));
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
}

impl IndexedStream {
    /// Whether the container's timestamps are too coarse to place a sample.
    pub(super) fn needs_index(&self, container: &str) -> bool {
        let tick = i64::from(self.time_base.numerator()) * i64::from(self.rate);
        let second = i64::from(self.time_base.denominator()).max(1);
        // A tick of whole samples is a sample count: AVI counts MP3 frames.
        container.contains("matroska") || (tick > second && tick % second != 0)
    }
}

/// Which file an index describes. A file that changes gets a new index.
#[derive(Clone, PartialEq, Eq)]
enum IndexedFile {
    Certified([u8; 32]),
    Path([i64; 5], u64, u64),
}

impl IndexedFile {
    fn new(path: &Path, source: Option<&CertifiedSource>) -> Option<Self> {
        if let Some(source) = source {
            return Some(Self::Certified(source.identity().source_sha256));
        }
        let file = std::fs::metadata(path).ok()?;
        Some(Self::Path(
            [
                file.mtime(),
                file.mtime_nsec(),
                file.ctime(),
                file.ctime_nsec(),
                i64::try_from(file.len()).ok()?,
            ],
            file.dev(),
            file.ino(),
        ))
    }
}

type Kept = (IndexedFile, usize, Option<Arc<PacketIndex>>);
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

/// One packet as the file stores it.
struct Packet {
    position: u64,
    stamp: Option<i64>,
    samples: Option<u32>,
}

/// The sample number at the end of every audio packet, by its byte position.
pub(super) struct PacketIndex(Vec<(u64, i64)>);

impl PacketIndex {
    /// The index of one stream of `input`, which reads the file through the
    /// first time. `None` if its packets cannot be counted. The input is left
    /// at an arbitrary place, so the caller has to seek.
    pub(super) fn of(
        input: &mut DecodeInput,
        path: &Path,
        source: Option<&CertifiedSource>,
        stream: IndexedStream,
        decoder: impl FnOnce(&mut DecodeInput) -> Result<ffmpeg::decoder::Audio, MediaError>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<Option<Arc<Self>>, MediaError> {
        let file = IndexedFile::new(path, source);
        let kept = || KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = &file {
            let mut kept = kept();
            if let Some(at) = kept
                .iter()
                .position(|(kept, index, _)| kept == file && *index == stream.index)
            {
                let found = kept.remove(at);
                let index = found.2.clone();
                kept.push(found);
                return Ok(index);
            }
        }
        // The lock is not held here: reading a long file takes a while.
        let decoder = decoder(input)?;
        let index = Self::read(input, stream, decoder, cancel)?.map(Arc::new);
        if let Some(file) = file {
            let mut kept = kept();
            if kept.len() >= KEPT_INDEXES {
                kept.remove(0);
            }
            kept.push((file, stream.index, index.clone()));
        }
        Ok(index)
    }

    fn read(
        input: &mut DecodeInput,
        stream: IndexedStream,
        mut decoder: ffmpeg::decoder::Audio,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<Option<Self>, MediaError> {
        let parameters = input
            .stream(stream.index)
            .expect("selected audio stream exists")
            .parameters();
        let Ok(mut lengths) = PacketSamples::new(parameters) else {
            return Ok(None);
        };
        let mut packets = Vec::new();
        // The first packet to decode, and how many samples came out of it.
        let mut first = None;
        loop {
            let mut packet = ffmpeg::Packet::empty();
            let read = packet.read(input);
            input.check()?;
            check_cancel(cancel)?;
            // A damaged file is counted up to the damage.
            if read.is_err() {
                break;
            }
            if packet.stream() != stream.index {
                continue;
            }
            let Ok(position) = u64::try_from(packet.position()) else {
                return Ok(None);
            };
            packets.push(Packet {
                position,
                stamp: packet.pts().map(|at| {
                    nearest_sample(
                        at.saturating_sub(stream.start),
                        stream.time_base,
                        stream.rate,
                    )
                }),
                samples: lengths.of(&packet),
            });
            if first.is_none() && decoder.send_packet(&packet).is_ok() {
                let mut frame = ffmpeg::frame::Audio::empty();
                if decoder.receive_frame(&mut frame).is_ok() {
                    input.audio(&frame)?;
                    first = Some((packets.len() - 1, frame.samples()));
                }
            }
        }
        Ok(first.and_then(|(at, samples)| Self::count(&packets, at, samples, stream.rate)))
    }

    /// Number the packets so that the first decoded sample is sample zero.
    fn count(packets: &[Packet], first: usize, decoded: usize, rate: u32) -> Option<Self> {
        let decoded = i64::try_from(decoded).ok()?;
        // Packets that cannot say how long they are all match the first.
        let length = |packet: &Packet| packet.samples.map_or(decoded, i64::from);
        // Codec delay is trimmed from the front, so work back from the end.
        let before = packets[..=first].iter().map(length).sum::<i64>();
        let mut next = decoded - before;
        let mut ends = Vec::with_capacity(packets.len());
        for packet in packets {
            if ends.last().is_some_and(|(at, _)| *at > packet.position) {
                return None;
            }
            let stamp = packet.stamp.filter(|stamp| strayed(*stamp, next, rate));
            next = stamp.unwrap_or(next).saturating_add(length(packet));
            ends.push((packet.position, next));
        }
        Some(Self(ends))
    }
}

/// Follows a read through the index until its first frame is placed.
pub(super) struct PacketCursor {
    index: Arc<PacketIndex>,
    at: Option<usize>,
}

impl PacketCursor {
    pub(super) const fn new(index: Arc<PacketIndex>) -> Self {
        Self { index, at: None }
    }

    /// Note the next packet of the stream after a seek.
    pub(super) fn follow(&mut self, position: isize) {
        self.at = Some(self.at.map_or_else(
            || {
                let position = u64::try_from(position).unwrap_or(u64::MAX);
                self.index.0.partition_point(|(at, _)| *at < position)
            },
            |at| at + 1,
        ));
    }

    /// The sample number just after the last packet noted.
    pub(super) fn end(&self) -> Option<i64> {
        self.index.0.get(self.at?).map(|(_, end)| *end)
    }
}
