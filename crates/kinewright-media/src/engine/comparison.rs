//! Preload two bounded windows on the same programme clock. One device
//! callback reads both mixes, so a cut between them never reopens a decoder,
//! resets the sample cursor or depends on a UI repaint.
use super::{DecodeStrategy, RenderScale, SessionMedia};
use crate::{audio::AudioMixer, clock::frame_to_samples, decode::backend, sha256::FileStamp};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use kinewright_core::{
    AgentCancel, Document, FrameTexture, LegacyMediaGrant, MediaError, TimeCode,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComparisonSide {
    A,
    B,
}

impl ComparisonSide {
    fn index(self) -> usize {
        usize::from(self == Self::B)
    }
}

struct Window {
    range: Range<TimeCode>,
    rate: u32,
    // One entry per picture frame and an exclusive end sentinel. Subtract
    // absolute sample positions, never repeatedly round a frame duration.
    edges: Vec<usize>,
}

impl Window {
    fn new(documents: [&Document; 2], centre: TimeCode, rate: u32) -> Result<Self, MediaError> {
        let [a, b] = documents;
        if !a.fps.is_valid() || a.fps != b.fps {
            return Err(MediaError::Backend(
                "A/B requires matching frame rates".into(),
            ));
        }
        let duration = a.duration.max(b.duration).0;
        let length = Self::max_frames(a).min(duration);
        if length < 1 {
            return Err(MediaError::Backend("Unsupported A/B duration".into()));
        }
        let start = centre
            .0
            .saturating_sub(length / 2)
            .clamp(0, duration - length);
        Self::for_range(a, TimeCode(start)..TimeCode(start + length), rate)
    }

    fn max_frames(doc: &Document) -> i64 {
        let fps = doc.fps;
        (4 * i64::from(fps.numerator()) / i64::from(fps.denominator())).min(240)
    }

    fn for_range(doc: &Document, range: Range<TimeCode>, rate: u32) -> Result<Self, MediaError> {
        if !(8_000..=192_000).contains(&rate) {
            return Err(MediaError::Backend("Unsupported review output rate".into()));
        }
        let fps = doc.fps;
        let start = range.start.0;
        let base = frame_to_samples(range.start, rate, fps);
        let edges = (start..=range.end.0)
            .map(|at| {
                usize::try_from(frame_to_samples(TimeCode(at), rate, fps) - base)
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>();
        if edges.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(MediaError::Backend(
                "Playback needs distinct audio frame boundaries".into(),
            ));
        }
        Ok(Self { range, rate, edges })
    }

    fn samples(&self) -> usize {
        self.edges[self.edges.len() - 1]
    }

    fn frame(&self, sample: usize) -> usize {
        self.edges.partition_point(|edge| *edge <= sample) - 1
    }

    fn resolution(&self, (w, h): (u32, u32)) -> Result<(u32, u32), MediaError> {
        if w == 0 || h == 0 {
            return Err(MediaError::Backend("Invalid preview dimensions".into()));
        }
        // Retain at most 48 MiB of RGBA per side, including portrait video.
        let frames = u64::try_from(self.edges.len() - 1).unwrap_or(240);
        let limit = (48 << 20) / (4 * frames);
        let long = u64::from(w.max(h));
        let short = u64::from(w.min(h));
        let edge = (limit * long / short).isqrt().min(640).min(long);
        let scale = |v| {
            u32::try_from(u64::from(v) * edge / long)
                .unwrap_or(1)
                .max(1)
        };
        Ok((scale(w), scale(h)))
    }
}

#[derive(Clone)]
struct Version {
    pictures: Vec<FrameTexture>,
    peaks: Vec<f32>,
    samples: Arc<Vec<f32>>,
    grant: Option<LegacyMediaGrant>,
}

fn review_permit(media: &SessionMedia) -> Result<std::sync::MutexGuard<'_, ()>, MediaError> {
    media
        .review_render
        .try_lock()
        .map_err(|_| MediaError::Backend("Another review is rendering. Try again shortly.".into()))
}

fn wait_for_review<'a>(
    media: &'a SessionMedia,
    cancel: &AgentCancel,
) -> Result<std::sync::MutexGuard<'a, ()>, MediaError> {
    use std::sync::TryLockError;
    while !cancel.is_cancelled() {
        match media.review_render.try_lock() {
            Ok(permit) => return Ok(permit),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(15)),
            Err(TryLockError::Poisoned(_)) => {
                return Err(MediaError::Backend("The review renderer stopped.".into()));
            }
        }
    }
    Err(MediaError::Cancelled)
}

impl Version {
    fn pair(
        media: &[Arc<SessionMedia>; 2],
        documents: &[Arc<Document>; 2],
        window: &Window,
        cancel: &AgentCancel,
        progress: &mut impl FnMut(),
    ) -> Result<[Self; 2], MediaError> {
        // The pair is a single review. Exclude other reviews for the whole
        // render, taking the shared engine's permit only once.
        let _a = review_permit(&media[0])?;
        let _b = (!Arc::ptr_eq(&media[0].engine, &media[1].engine))
            .then(|| review_permit(&media[1]))
            .transpose()?;
        // Stop the sibling on failure without cancelling the caller's token.
        let failed = AtomicBool::new(false);
        let stopped = || cancel.is_cancelled() || failed.load(Ordering::Relaxed);
        let render = |i: usize, tick: &mut dyn FnMut()| {
            Self::render(&media[i], &documents[i], window, stopped, tick, None)
                .inspect_err(|_| failed.store(true, Ordering::Relaxed))
        };
        std::thread::scope(|scope| {
            // Keep progress callbacks on the caller, including callbacks
            // that borrow local state. Each cut emits at most 240 ticks.
            let (tx, rx) = crossbeam_channel::bounded(window.edges.len() - 1);
            let deny_locators = crate::locator::opens_denied();
            let worker = std::thread::Builder::new()
                .name("kinewright-ab-b".into())
                .spawn_scoped(scope, move || {
                    let _deny = deny_locators.then(crate::locator::DenyLocatorOpens::enter);
                    cancel.scope(|| {
                        render(1, &mut || {
                            let _ = tx.send(());
                        })
                    })
                });
            let Ok(worker) = worker else {
                return Ok([render(0, progress)?, render(1, progress)?]);
            };
            let a = render(0, &mut || {
                progress();
                for () in rx.try_iter() {
                    progress();
                }
            });
            for () in rx {
                progress();
            }
            let b = worker
                .join()
                .map_err(|_| MediaError::Backend("A/B renderer stopped".into()))?;
            match (a, b) {
                // Report the original error when B stopped A.
                (Err(MediaError::Cancelled), Err(error)) => Err(error),
                (Ok(_), Ok(_)) if cancel.is_cancelled() => Err(MediaError::Cancelled),
                (a, b) => Ok([a?, b?]),
            }
        })
    }

    fn render(
        media: &SessionMedia,
        doc: &Arc<Document>,
        window: &Window,
        stopped: impl Fn() -> bool,
        progress: &mut dyn FnMut(),
        cached_pictures: Option<Vec<FrameTexture>>,
    ) -> Result<Self, MediaError> {
        let inputs = media.inputs_for(Arc::clone(doc))?;
        let legacy = if inputs.is_none() {
            Some(media.legacy_grant()?)
        } else {
            None
        };
        let _access = crate::locator::enter_retained(legacy.as_ref())?;
        let grant = legacy.or_else(|| {
            inputs
                .as_ref()?
                .read_authority
                .as_ref()
                .map(crate::owned_io::ReadAuthority::local_grant)
        });
        let check = || {
            if stopped() {
                return Err(MediaError::Cancelled);
            }
            grant.as_ref().map_or(Ok(()), LegacyMediaGrant::check)
        };
        check()?;
        let mut pictures = cached_pictures.unwrap_or_default();
        let mut samples = Vec::new();
        let range = window.range.start..window.range.end.min(doc.duration);
        if !range.is_empty() {
            let mut mixer =
                AudioMixer::for_range(doc, range.clone(), window.rate, 2, inputs.as_deref())?;
            while let Some(chunk) = mixer.next_chunk()? {
                check()?;
                samples.extend_from_slice(&chunk);
            }
            drop(mixer);
            // An edit may finish partway through the last picture. Check
            // every requested sample before padding to the common window.
            let first = frame_to_samples(range.start, window.rate, doc.fps);
            let end = doc.timeline().audio_end(range.end, window.rate);
            let expected = usize::try_from(end.saturating_sub(first)).map_err(backend)?;
            if expected > window.samples() || samples.len() != 2 * expected {
                return Err(MediaError::Backend("Incomplete preview audio mix".into()));
            }
            if pictures.is_empty() {
                let mut renderer = media.renderer_for(doc)?;
                let size = window.resolution(doc.resolution)?;
                let scale = RenderScale::Proxy { max_width: size.0 };
                for at in range.start.0..range.end.0 {
                    check()?;
                    pictures.push(renderer.render_live(
                        doc,
                        TimeCode(at),
                        size,
                        scale,
                        DecodeStrategy::Sequential,
                    )?);
                    progress();
                }
            }
        }
        // Beyond a shorter edit, show an explicitly empty monitor and mute.
        // Holding the last image or looping only one version would hide trims.
        samples.resize(2 * window.samples(), 0.0);
        let peaks = window
            .edges
            .windows(2)
            .map(|p| {
                samples[2 * p[0]..2 * p[1]]
                    .iter()
                    .fold(0.0_f32, |max, s| max.max(s.abs()))
            })
            .collect();
        check()?;
        if let Some(inputs) = inputs {
            inputs.check_read_authority()?;
        }
        Ok(Self {
            pictures,
            peaks,
            samples: Arc::new(samples),
            grant,
        })
    }
}

// The command is one atomic publication of a transport generation and a
// starting sample. Even generations are paused. Choosing a side is independent.
// The largest loop has at most 4 * 192000 stereo sample frames. The upper
// bits of the offset are free for explicit jumps, slot and cursor selection.
const WINDOW_BIT: u64 = 1 << 31;
// An explicit jump replaces both slots. An automatic advance alternates
// between them, so a pause before the boundary is heard can still select
// the outgoing audio even after the device has requested the next block.
const SLOT_BIT: u64 = 1 << 30;
const KEEP_CURSOR_BIT: u64 = 1 << 29;
type Mixes = [Arc<Vec<f32>>; 2];

#[derive(Default)]
struct Control {
    continuous: AtomicBool,
    stage_epoch: AtomicU64,
    loaded_window: AtomicBool,
    command: AtomicU64,
    b: AtomicBool,
    failed: AtomicBool,
}

#[derive(Clone, Copy)]
struct Block {
    slot: usize,
    samples: usize,
    waiting: bool,
    command: u64,
    at: Instant,
    first: usize,
    frames: usize,
    side: ComparisonSide,
}

struct Continuation {
    epoch: u64,
    slot: usize,
    skip: usize,
    mixes: Mixes,
}

struct Output {
    control: Arc<Control>,
    rate: u32,
    slots: [Option<Mixes>; 2],
    active: usize,
    successor: Option<(usize, usize, u64)>,
    incoming: Consumer<Continuation>,
    retired: Producer<Mixes>,
    replacements: Consumer<Mixes>,
    grants: [Option<LegacyMediaGrant>; 2],
    blocks: Producer<Block>,
    command: u64,
    next: usize,
}

impl Output {
    fn install(&mut self, slot: usize, mixes: Option<Mixes>) {
        if let Some(old) = std::mem::replace(&mut self.slots[slot], mixes) {
            self.retire(old);
        }
    }

    fn retire(&mut self, mixes: Mixes) {
        // Return references to the UI so evicting a cache entry cannot
        // make the callback responsible for freeing a PCM buffer.
        if self.retired.push(mixes).is_err() {
            self.control.failed.store(true, Ordering::Release);
        }
    }

    fn apply_changes(&mut self) {
        if let Ok(next) = self.incoming.pop() {
            if next.epoch == self.control.stage_epoch.load(Ordering::Acquire) {
                self.install(next.slot, Some(next.mixes));
                self.successor = Some((next.slot, next.skip, next.epoch));
            } else {
                self.retire(next.mixes);
            }
        }
        // A pause or jump preceding the staged pair must be visible before
        // interpreting its slot, even when both arrived during one callback.
        let command = self.control.command.load(Ordering::Acquire);
        if self.command == command {
            return;
        }
        if (self.command ^ command) & WINDOW_BIT != 0 {
            let Ok(samples) = self.replacements.pop() else {
                self.control.failed.store(true, Ordering::Release);
                return;
            };
            self.install(0, Some(samples));
            self.install(1, None);
            self.successor = None;
            self.control
                .loaded_window
                .store(command & WINDOW_BIT != 0, Ordering::Release);
        }
        let slot = usize::from(command & SLOT_BIT != 0);
        // Cancelling a future transition normally leaves the running audio
        // untouched. Reposition only if the device already crossed the seam
        // or skipped an intervening user command.
        let same_run = slot == self.active
            && (self.command ^ command) & WINDOW_BIT == 0
            && (self.command >> 32).wrapping_add(2) == command >> 32;
        if !same_run || command & KEEP_CURSOR_BIT == 0 {
            self.next = usize::try_from(command & (KEEP_CURSOR_BIT - 1)).unwrap_or_default();
        }
        self.active = slot;
        self.command = command;
    }

    fn fill<T: cpal::Sample + cpal::FromSample<f32>>(
        &mut self,
        output: &mut [T],
        channels: usize,
        at: Instant,
    ) {
        output.fill(T::EQUILIBRIUM);
        self.apply_changes();
        let command = self.command;
        if command >> 32 & 1 == 0 || self.control.failed.load(Ordering::Acquire) {
            return;
        }
        if self.grants.iter().flatten().any(|g| g.check().is_err()) {
            self.control.failed.store(true, Ordering::Release);
            return;
        }
        let side = if self.control.b.load(Ordering::Acquire) {
            ComparisonSide::B
        } else {
            ComparisonSide::A
        };
        let continuous = self.control.continuous.load(Ordering::Acquire);
        let mut written = 0;
        let frames = output.len() / channels;
        while written < frames {
            let Some(mixes) = self.slots[self.active].as_ref() else {
                self.control.failed.store(true, Ordering::Release);
                return;
            };
            let samples = &mixes[side.index()];
            let length = samples.len() / 2;
            if self.next == length {
                if !continuous {
                    self.next = 0;
                } else if let Some((slot, skip, epoch)) = self.successor
                    && slot != self.active
                    && epoch == self.control.stage_epoch.load(Ordering::Acquire)
                {
                    self.active = slot;
                    self.next = skip;
                    continue;
                }
            }
            // Split a callback at the exact sample boundary. Report an
            // unsupplied tail separately so silence cannot advance the clock.
            let waiting = self.next == length;
            let count = if continuous && !waiting {
                (frames - written).min(length - self.next)
            } else {
                frames - written
            };
            let nanos = (written as u64 * 1_000_000_000).div_ceil(u64::from(self.rate));
            let block = Block {
                command,
                slot: self.active,
                samples: length,
                waiting,
                at: at + Duration::from_nanos(nanos),
                first: self.next.min(length - 1),
                frames: count,
                side,
            };
            if !waiting {
                let dst = &mut output[written * channels..(written + count) * channels];
                for frame in dst.chunks_exact_mut(channels) {
                    let [l, r] = [samples[2 * self.next], samples[2 * self.next + 1]];
                    if channels == 1 {
                        frame[0] = T::from_sample(l.midpoint(r));
                    } else {
                        frame[0] = T::from_sample(l);
                        frame[1] = T::from_sample(r);
                    }
                    self.next += 1;
                    if !continuous && self.next == length {
                        self.next = 0;
                    }
                }
            }
            let _ = self.blocks.push(block);
            written += count;
        }
    }

    fn stream<T: cpal::SizedSample + cpal::FromSample<f32>>(
        mut self,
        device: &cpal::Device,
        config: cpal::StreamConfig,
    ) -> Result<cpal::Stream, MediaError> {
        let shared = Arc::clone(&self.control);
        device
            .build_output_stream(
                config,
                move |dst: &mut [T], info| {
                    let stamp = info.timestamp();
                    let delay = stamp.playback.duration_since(stamp.callback);
                    let now = Instant::now();
                    self.fill(
                        dst,
                        usize::from(config.channels),
                        now.checked_add(delay).unwrap_or(now),
                    );
                },
                move |_| shared.failed.store(true, Ordering::Release),
                None,
            )
            .map_err(backend)
    }
}

struct Transport {
    control: Arc<Control>,
    blocks: Consumer<Block>,
    replacements: Producer<Mixes>,
    stages: Producer<Continuation>,
    retired: Consumer<Mixes>,
    slot: usize,
    window_bit: u64,
    current: Option<Block>,
    pending: Option<Block>,
    generation: u32,
    sample: usize,
    shown: ComparisonSide,
}

impl Transport {
    fn pair(versions: &[Version; 2], rate: u32) -> (Self, Output) {
        let (tx, rx) = RingBuffer::new(256);
        let (replacements, jumps) = RingBuffer::new(1);
        let (stages, incoming) = RingBuffer::new(1);
        // Two slots, one advance being installed and one in the mailbox
        // can be displaced before the UI drains the ring at submission.
        let (retire, retired) = RingBuffer::new(4);
        let control = Arc::new(Control::default());
        let output = Output {
            control: Arc::clone(&control),
            rate,
            slots: [
                Some(versions.each_ref().map(|v| Arc::clone(&v.samples))),
                None,
            ],
            active: 0,
            successor: None,
            incoming,
            retired: retire,
            grants: versions.each_ref().map(|v| v.grant.clone()),
            blocks: tx,
            replacements: jumps,
            command: 0,
            next: 0,
        };
        (
            Self {
                control,
                blocks: rx,
                replacements,
                stages,
                retired,
                slot: 0,
                window_bit: 0,
                current: None,
                pending: None,
                generation: 0,
                sample: 0,
                shown: ComparisonSide::A,
            },
            output,
        )
    }
    fn playing(&self) -> bool {
        self.generation & 1 != 0
    }
    fn toggle(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.publish(self.sample, false);
    }
    fn stage(&mut self, versions: &[Version; 2], skip: usize) -> Result<(), MediaError> {
        while self.retired.pop().is_ok() {}
        self.stages
            .push(Continuation {
                epoch: self.control.stage_epoch.load(Ordering::Relaxed),
                slot: 1 - self.slot,
                skip,
                mixes: versions.each_ref().map(|v| Arc::clone(&v.samples)),
            })
            .map_err(|_| MediaError::Backend("A/B continuation still pending".into()))
    }

    fn replace(&mut self, versions: &[Version; 2]) -> Result<(), MediaError> {
        while self.retired.pop().is_ok() {}
        self.replacements
            .push(versions.each_ref().map(|v| Arc::clone(&v.samples)))
            .map_err(|_| MediaError::Backend("A/B audio change still pending".into()))?;
        self.control.stage_epoch.fetch_add(1, Ordering::Release);
        self.window_bit ^= WINDOW_BIT;
        self.slot = 0;
        // Preserve play/pause and the selected side. Hold the last picture
        // until the first block of the new generation reaches the speakers.
        self.generation = self.generation.wrapping_add(2);
        self.publish(0, false);
        Ok(())
    }
    fn publish(&mut self, sample: usize, keep_cursor: bool) {
        self.current = None;
        self.pending = None;
        self.control.command.store(
            u64::from(self.generation) << 32
                | self.window_bit
                | (self.slot as u64 * SLOT_BIT)
                | (u64::from(keep_cursor) * KEEP_CURSOR_BIT)
                | sample as u64,
            Ordering::Release,
        );
    }
    fn update(&mut self, window: &Window, now: Instant) {
        while self.retired.pop().is_ok() {}
        if !self.playing() {
            return;
        }
        let command = self.control.command.load(Ordering::Acquire);
        while let Some(block) = self.pending.take().or_else(|| self.blocks.pop().ok()) {
            if block.command != command {
                continue;
            }
            if block.at > now {
                self.pending = Some(block);
                break;
            }
            self.current = Some(block);
        }
        if let Some(block) = self.current {
            let elapsed = now.saturating_duration_since(block.at);
            let offset = elapsed_samples(elapsed, window.rate).min(block.frames.saturating_sub(1));
            self.slot = block.slot;
            self.sample = if block.waiting {
                block.first
            } else {
                (block.first + offset) % block.samples
            };
            self.shown = block.side;
        }
    }
}

fn elapsed_samples(time: Duration, rate: u32) -> usize {
    usize::try_from(time.as_nanos() * u128::from(rate) / 1_000_000_000).unwrap_or(usize::MAX)
}

enum Driver {
    Device {
        _stream: cpal::Stream,
    },
    #[cfg(any(test, feature = "test-util"))]
    Stepped(Box<Output>),
}

struct DeviceOutput {
    device: cpal::Device,
    format: cpal::SampleFormat,
    config: cpal::StreamConfig,
}

impl DeviceOutput {
    fn current() -> Result<Self, MediaError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| MediaError::Backend("No audio output device for playback".into()))?;
        let supported = device.default_output_config().map_err(backend)?;
        let mut config = supported.config();
        // Switch at a callback boundary. Target 10 ms where the device
        // advertises a period range, so a switch fits inside a 60 Hz frame.
        if let cpal::SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
            config.buffer_size =
                cpal::BufferSize::Fixed((config.sample_rate / 100).clamp(min, max));
        }
        if config.channels == 0 {
            return Err(MediaError::Backend("Audio output has no channels".into()));
        }
        Ok(Self {
            device,
            format: supported.sample_format(),
            config,
        })
    }
    fn start(self, output: Output) -> Result<Driver, MediaError> {
        let Self {
            device,
            format,
            config,
        } = self;
        let stream = match format {
            cpal::SampleFormat::F32 => output.stream::<f32>(&device, config),
            cpal::SampleFormat::I16 => output.stream::<i16>(&device, config),
            cpal::SampleFormat::U16 => output.stream::<u16>(&device, config),
            other => Err(MediaError::Backend(format!(
                "Unsupported audio output format {other:?}"
            ))),
        }?;
        stream.play().map_err(backend)?;
        Ok(Driver::Device { _stream: stream })
    }
}

/// A worker can prepare another section using the exact session bindings
/// and sample rate of the active monitor, without holding the player.
pub struct ComparisonSource {
    media: [Arc<SessionMedia>; 2],
    rate: u32,
}

impl ComparisonSource {
    /// Prepare a reusable section for the running audio device.
    /// # Errors
    /// Refuses unverifiable sources, unavailable media or cancellation.
    pub fn prepare(
        &self,
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: impl FnMut(),
    ) -> Result<PreparedComparison, MediaError> {
        PreparedComparison::render(
            self.media.clone(),
            centre,
            cancel,
            progress,
            self.rate,
            true,
        )
    }
}

/// A rendered pair with no output stream, transport or running decoder.
/// Keep the exact source bindings so a retained Studio version never falls
/// back to the manual document's file locators.
pub struct PreparedComparison {
    media: [Arc<SessionMedia>; 2],
    documents: [Arc<Document>; 2],
    stamps: [Option<Vec<FileStamp>>; 2],
    versions: [Version; 2],
    window: Window,
}

fn source_stamps(
    media: &SessionMedia,
    doc: &Arc<Document>,
    cancel: &AgentCancel,
) -> Result<Option<Vec<FileStamp>>, MediaError> {
    if media.inputs_for(Arc::clone(doc))?.is_some() {
        // inputs_for checks the retained read authority, including its owner.
        return Ok(Some(Vec::new()));
    }
    let _access = media.locator_access()?;
    // A missing file on another part of the timeline must not prevent
    // immediate playback. Only retain loops whose sources we can verify.
    let mut stamps = Vec::new();
    for asset in doc.timeline_referenced_media_assets() {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let Some(stamp) = crate::sha256::open_regular_file(&asset.path)
            .ok()
            .and_then(|(file, _)| FileStamp::read(&file).ok())
            .filter(FileStamp::supports_digest_reuse)
        else {
            return Ok(None);
        };
        stamps.push(stamp);
    }
    Ok(Some(stamps))
}

impl PreparedComparison {
    /// Decode both cuts at 48 kHz without querying or opening an output device.
    /// # Errors
    /// Refuses incompatible clocks, unavailable media or cancellation.
    pub fn prepare(
        media: [Arc<SessionMedia>; 2],
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: impl FnMut(),
    ) -> Result<Self, MediaError> {
        Self::render(media, centre, cancel, progress, 48_000, true)
    }

    /// Prepare one exact half-open timeline range, sharing its picture and mix
    /// across both sides. The range must fit four seconds and 240 frames.
    /// # Errors
    /// Refuses invalid ranges, unavailable media or cancellation.
    pub fn prepare_loop(
        media: Arc<SessionMedia>,
        range: Range<TimeCode>,
        cancel: &AgentCancel,
        mut progress: impl FnMut(),
    ) -> Result<Self, MediaError> {
        let doc = Self::snapshot(&media)?;
        if !doc.fps.is_valid()
            || range.start.0 < 0
            || range.end > doc.duration
            || range.is_empty()
            || range.end.0 - range.start.0 > Window::max_frames(&doc)
        {
            return Err(MediaError::Backend("Invalid edit loop range".into()));
        }
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let window = Window::for_range(&doc, range, 48_000)?;
        let stamps = source_stamps(&media, &doc, cancel)?;
        let version = {
            let _permit = wait_for_review(&media, cancel)?;
            Version::render(
                &media,
                &doc,
                &window,
                || cancel.is_cancelled(),
                &mut progress,
                None,
            )?
        };
        Ok(Self {
            media: [Arc::clone(&media), media],
            documents: [Arc::clone(&doc), doc],
            stamps: [stamps.clone(), stamps],
            versions: [version.clone(), version],
            window,
        })
    }

    fn snapshot(media: &SessionMedia) -> Result<Arc<Document>, MediaError> {
        media
            .document
            .read()
            .map(|doc| Arc::clone(&doc))
            .map_err(|_| MediaError::Backend("Review document unavailable".into()))
    }

    fn render(
        media: [Arc<SessionMedia>; 2],
        centre: TimeCode,
        cancel: &AgentCancel,
        mut progress: impl FnMut(),
        output_rate: u32,
        for_cache: bool,
    ) -> Result<Self, MediaError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let documents = [Self::snapshot(&media[0])?, Self::snapshot(&media[1])?];
        let window = Window::new([&documents[0], &documents[1]], centre, output_rate)?;
        let stamps = [
            source_stamps(&media[0], &documents[0], cancel)?,
            source_stamps(&media[1], &documents[1], cancel)?,
        ];
        if for_cache && stamps.iter().any(Option::is_none) {
            return Err(MediaError::Backend(
                "Cannot verify all A/B sources for reuse".into(),
            ));
        }
        let versions = Version::pair(&media, &documents, &window, cancel, &mut progress)?;
        Ok(Self {
            media,
            documents,
            stamps,
            versions,
            window,
        })
    }

    /// Whether both cuts have enough source metadata to check again later.
    /// Call `is_current` before reusing a retained window.
    #[must_use]
    pub fn can_cache(&self) -> bool {
        self.stamps.iter().all(Option::is_some)
    }

    /// Recheck unchanged document identities, read permissions and local files
    /// on a worker before handing a cached loop to a new transport.
    /// # Errors
    /// Returns an error if a source is inaccessible or its grant has expired.
    pub fn is_current(&self, cancel: &AgentCancel) -> Result<bool, MediaError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        for i in 0..2 {
            let doc = &self.documents[i];
            if !self.media[i]
                .document
                .read()
                .is_ok_and(|d| Arc::ptr_eq(&d, doc))
                || source_stamps(&self.media[i], doc, cancel)? != self.stamps[i]
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Attach a new audio output on a worker thread.
    /// # Errors
    /// Refuses stale sources, cancellation or device failure.
    pub fn play(self, cancel: &AgentCancel) -> Result<ComparisonPlayer, MediaError> {
        let device = DeviceOutput::current()?;
        self.connect(cancel, device.config.sample_rate, |output| {
            device.start(output)
        })
    }

    #[cfg(any(test, feature = "test-util"))]
    /// Attach the deterministic callback driver.
    /// # Errors
    /// Refuses the same stale or cancelled inputs as device playback.
    pub fn play_stepped(self, cancel: &AgentCancel) -> Result<ComparisonPlayer, MediaError> {
        self.connect(cancel, 48_000, |output| {
            Ok(Driver::Stepped(Box::new(output)))
        })
    }

    fn connect(
        mut self,
        cancel: &AgentCancel,
        rate: u32,
        connect: impl FnOnce(Output) -> Result<Driver, MediaError>,
    ) -> Result<ComparisonPlayer, MediaError> {
        if !self.is_current(cancel)? {
            return Err(MediaError::Backend(
                "Sources changed. Start playback again to refresh the preview.".into(),
            ));
        }
        if rate != self.window.rate {
            // Re-mix at the device rate without decoding the pictures again.
            self.window = Window::for_range(&self.documents[0], self.window.range.clone(), rate)?;
            let shared = Arc::ptr_eq(&self.media[0], &self.media[1])
                && Arc::ptr_eq(&self.documents[0], &self.documents[1]);
            let remix = |i: usize, version: &mut Version| -> Result<(), MediaError> {
                let _permit = if shared {
                    wait_for_review(&self.media[i], cancel)?
                } else {
                    review_permit(&self.media[i])?
                };
                let pictures = std::mem::take(&mut version.pictures);
                *version = Version::render(
                    &self.media[i],
                    &self.documents[i],
                    &self.window,
                    || cancel.is_cancelled(),
                    &mut || {},
                    Some(pictures),
                )?;
                Ok(())
            };
            let [a, b] = &mut self.versions;
            remix(0, a)?;
            if shared {
                *b = a.clone();
            } else {
                remix(1, b)?;
            }
        }
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let (transport, output) = Transport::pair(&self.versions, self.window.rate);
        Ok(ComparisonPlayer {
            driver: connect(output)?,
            transport,
            prepared: self,
            staged: None,
            finished: false,
            pending: None,
            previous: None,
        })
    }
}

/// A temporary A/B monitor. Its callback owns no document, decoder or UI lock.
pub struct ComparisonPlayer {
    #[cfg_attr(
        not(any(test, feature = "test-util")),
        allow(dead_code, reason = "retains the output stream until review closes")
    )]
    driver: Driver,
    transport: Transport,
    prepared: PreparedComparison,
    staged: Option<Box<PreparedComparison>>,
    finished: bool,
    pending: Option<Box<PreparedComparison>>,
    previous: Option<Box<PreparedComparison>>,
}

impl ComparisonPlayer {
    /// Prepare a four-second loop around a programme position, off the UI thread.
    /// # Errors
    /// Refuses incompatible clocks, unavailable media, cancellation or device failure.
    pub fn open(
        versions: [Arc<SessionMedia>; 2],
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: impl FnMut(),
    ) -> Result<Self, MediaError> {
        let device = DeviceOutput::current()?;
        let rate = device.config.sample_rate;
        PreparedComparison::render(versions, centre, cancel, progress, rate, false)?.connect(
            cancel,
            rate,
            |output| device.start(output),
        )
    }

    #[cfg(any(test, feature = "test-util"))]
    /// Drive the production sample callback without opening an audio device.
    /// # Errors
    /// Returns the same render and admission errors as the device path.
    pub fn open_stepped(
        versions: [Arc<SessionMedia>; 2],
        centre: TimeCode,
        cancel: &AgentCancel,
        progress: impl FnMut(),
    ) -> Result<Self, MediaError> {
        PreparedComparison::render(versions, centre, cancel, progress, 48_000, false)?
            .play_stepped(cancel)
    }

    /// Capture the inputs for preparing the next and previous loops.
    #[must_use]
    pub fn source(&self) -> ComparisonSource {
        ComparisonSource {
            media: self.prepared.media.clone(),
            rate: self.prepared.window.rate,
        }
    }

    fn compatible(&self, next: &PreparedComparison) -> Result<(), MediaError> {
        if self.pending.is_some()
            || self.previous.is_some()
            || !next.can_cache()
            || next.window.rate != self.prepared.window.rate
            || !(0..2).all(|i| {
                Arc::ptr_eq(&next.media[i], &self.prepared.media[i])
                    && Arc::ptr_eq(&next.documents[i], &self.prepared.documents[i])
            })
        {
            return Err(MediaError::Backend(
                "Incompatible or pending A/B window".into(),
            ));
        }
        for grant in next.versions.iter().filter_map(|v| v.grant.as_ref()) {
            grant.check()?;
        }
        Ok(())
    }

    /// Switch immediately on the next callback. Recheck sources on a worker first.
    /// # Errors
    /// Rejects another session, an incompatible rate or an outstanding swap.
    pub fn queue_window(&mut self, next: PreparedComparison) -> Result<(), MediaError> {
        self.compatible(&next)?;
        self.transport.replace(&next.versions)?;
        self.staged = None;
        self.finished = false;
        self.pending = Some(Box::new(next));
        Ok(())
    }

    /// Play to the end of the longer cut, or repeat the visible section.
    pub fn set_continuous(&mut self, enabled: bool) {
        self.transport
            .control
            .continuous
            .store(enabled, Ordering::Release);
    }

    #[must_use]
    pub fn continuous(&self) -> bool {
        self.transport.control.continuous.load(Ordering::Acquire)
    }

    /// Audio has reached an unprepared boundary. Hold the last picture.
    #[must_use]
    pub fn buffering(&self) -> bool {
        self.playing() && self.continuous() && self.transport.current.is_some_and(|b| b.waiting)
    }

    /// A cancelled submission must first leave the one-slot audio mailbox.
    #[must_use]
    pub fn can_stage(&self) -> bool {
        self.pending.is_none()
            && self.previous.is_none()
            && self.staged.is_none()
            && self.transport.stages.slots() > 0
    }

    /// Schedule the next pair without restarting the device or sample clock.
    /// Recheck sources on a worker before submission. A clamped final window
    /// can overlap this one, so enter it at the first unheard sample.
    /// # Errors
    /// Refuses unrelated, non-contiguous or already scheduled windows.
    pub fn stage_next(&mut self, next: PreparedComparison) -> Result<(), MediaError> {
        self.compatible(&next)?;
        let edge = self.prepared.window.range.end;
        let range = &next.window.range;
        if !self.can_stage()
            || range.start <= self.prepared.window.range.start
            || range.start > edge
            || range.end <= edge
        {
            return Err(MediaError::Backend("Invalid A/B continuation".into()));
        }
        let overlap = usize::try_from(edge.0 - range.start.0).unwrap_or_default();
        self.transport
            .stage(&next.versions, next.window.edges[overlap])?;
        self.staged = Some(Box::new(next));
        Ok(())
    }

    /// Recover the next section for revalidation after pausing or redirecting.
    pub fn unstage(&mut self) -> Option<PreparedComparison> {
        let next = self.staged.take()?;
        let clock = &mut self.transport;
        clock.control.stage_epoch.fetch_add(1, Ordering::Release);
        // Discard any already rendered but as yet inaudible continuation.
        if clock.playing() {
            clock.generation = clock.generation.wrapping_add(2);
            clock.publish(clock.sample, true);
        }
        Some(*next)
    }

    /// Recover the outgoing window after the audio clock has switched.
    pub fn take_previous(&mut self) -> Option<PreparedComparison> {
        self.previous.take().map(|pair| *pair)
    }

    fn follow(&mut self, now: Instant) {
        let clock = &mut self.transport;
        let old_slot = clock.slot;
        clock.update(&self.prepared.window, now);
        let next = if self.pending.is_some() {
            if clock.playing() {
                if clock.current.is_none() {
                    return;
                }
            } else {
                if clock.control.loaded_window.load(Ordering::Acquire) != (clock.window_bit != 0) {
                    return;
                }
                clock.sample = 0;
            }
            self.pending.take()
        } else if clock.slot != old_slot {
            self.staged.take()
        } else {
            None
        };
        if let Some(mut next) = next {
            std::mem::swap(&mut *next, &mut self.prepared);
            self.previous = Some(next);
        }
        if self.buffering()
            && self.prepared.window.range.end
                == self.prepared.documents[0]
                    .duration
                    .max(self.prepared.documents[1].duration)
        {
            self.toggle();
            self.finished = true;
        }
    }

    /// Release the audio stream and playhead. Only keep a decoded window
    /// when every local source can be checked on the next open.
    #[must_use]
    pub fn into_prepared(self) -> Option<PreparedComparison> {
        self.prepared.can_cache().then_some(self.prepared)
    }

    #[cfg(any(test, feature = "test-util"))]
    /// Consume exactly this many stereo sample frames on the stepped device.
    pub fn test_output(&mut self, frames: usize) -> Vec<f32> {
        let mut samples = vec![0.0; 2 * frames];
        if let Driver::Stepped(output) = &mut self.driver {
            let now = Instant::now();
            // The stepped device has already played the entire block.
            // A later UI poll must not rewind to its first sample.
            let elapsed =
                Duration::from_secs(1 + frames as u64 / u64::from(self.prepared.window.rate));
            output.fill(&mut samples, 2, now.checked_sub(elapsed).unwrap_or(now));
            self.follow(now);
        }
        samples
    }

    /// Follow the block scheduled at the speakers, including output latency.
    /// # Errors
    /// Returns a failure if the stream or either local read grant failed.
    pub fn update(&mut self) -> Result<(), MediaError> {
        if self.transport.control.failed.load(Ordering::Acquire) {
            return Err(MediaError::Backend("Audio output stopped".into()));
        }
        for grant in self
            .prepared
            .versions
            .iter()
            .filter_map(|v| v.grant.as_ref())
        {
            grant.check()?;
        }
        self.follow(Instant::now());
        Ok(())
    }
    #[must_use]
    pub fn range(&self) -> Range<TimeCode> {
        self.prepared.window.range.clone()
    }
    #[must_use]
    pub fn playing(&self) -> bool {
        self.transport.playing()
    }
    pub fn toggle(&mut self) {
        if self.pending.is_some() || self.finished {
            self.finished = false;
            self.transport.sample = 0;
        }
        self.transport.toggle();
        if !self.playing() {
            self.set_side(self.transport.shown);
        }
    }
    pub fn set_side(&mut self, side: ComparisonSide) {
        self.transport
            .control
            .b
            .store(side == ComparisonSide::B, Ordering::Release);
        if !self.playing() {
            self.transport.shown = side;
        }
    }
    #[must_use]
    pub fn side(&self) -> ComparisonSide {
        self.transport.shown
    }
    #[must_use]
    pub fn position(&self) -> TimeCode {
        self.frame_for_display(Duration::ZERO).0
    }
    /// Scrubbing pauses on the exact first sample of the selected frame.
    pub fn seek(&mut self, at: TimeCode) {
        self.finished = false;
        if self.playing() {
            self.toggle();
        }
        let frame = at.0.clamp(
            self.prepared.window.range.start.0,
            self.prepared.window.range.end.0 - 1,
        );
        let index = usize::try_from(frame - self.prepared.window.range.start.0).unwrap_or_default();
        self.transport.sample = self.prepared.window.edges[index];
    }
    #[must_use]
    pub fn picture(&self) -> Option<&FrameTexture> {
        self.frame_for_display(Duration::ZERO).1
    }
    /// Return the loop picture expected after one redraw, at most one frame
    /// ahead. Paused frames and the audio cursor stay sample-exact.
    #[must_use]
    pub fn frame_for_display(&self, redraw: Duration) -> (TimeCode, Option<&FrameTexture>) {
        let window = &self.prepared.window;
        let sample = self.transport.sample;
        let mut index = window.frame(sample);
        if !redraw.is_zero()
            && self.transport.current.is_some()
            && !self.transport.control.continuous.load(Ordering::Acquire)
            && elapsed_samples(redraw, window.rate) >= window.edges[index + 1] - sample
        {
            index = (index + 1) % (window.edges.len() - 1);
        }
        let at = TimeCode(window.range.start.0 + i64::try_from(index).unwrap_or_default());
        (
            at,
            self.prepared.versions[self.side().index()]
                .pictures
                .get(index),
        )
    }
    #[must_use]
    pub fn peaks(&self, side: ComparisonSide) -> &[f32] {
        &self.prepared.versions[side.index()].peaks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{Analysis, MediaSourceOrigin, Rational};

    fn version(samples: Vec<f32>) -> Version {
        Version {
            pictures: Vec::new(),
            peaks: Vec::new(),
            samples: Arc::new(samples),
            grant: None,
        }
    }

    #[test]
    fn switch_at_speaker_time_wrap_and_reject_queued_blocks_after_seek() {
        let window = Window {
            rate: 1_000,
            edges: vec![0, 2, 5],
            range: TimeCode(10)..TimeCode(12),
        };
        let versions = [
            version(vec![0.1, 0.1, 0.2, 0.2, 0.3, 0.3, 0.4, 0.4, 0.5, 0.5]),
            version(vec![
                -0.1, -0.1, -0.2, -0.2, -0.3, -0.3, -0.4, -0.4, -0.5, -0.5,
            ]),
        ];
        let (mut clock, mut output) = Transport::pair(&versions, 1_000);
        let at = |ms| Duration::from_millis(ms);
        let start = Instant::now();
        let mut buf = [0_f32; 6];
        clock.toggle();
        output.fill(&mut buf, 2, start + at(5));
        assert_eq!(buf, [0.1, 0.1, 0.2, 0.2, 0.3, 0.3]);
        clock.control.b.store(true, Ordering::Release);
        output.fill(&mut buf, 2, start + at(8));
        assert_eq!(buf, [-0.4, -0.4, -0.5, -0.5, -0.1, -0.1]);
        clock.update(&window, start + at(4));
        assert_eq!(clock.sample, 0);
        clock.update(&window, start + at(7));
        assert_eq!((clock.shown, clock.sample), (ComparisonSide::A, 2));
        clock.update(&window, start + at(8));
        assert_eq!((clock.shown, clock.sample), (ComparisonSide::B, 3));
        clock.update(&window, start + at(10));
        assert_eq!(clock.sample, 0);
        output.fill(&mut buf, 2, start + at(11));
        clock.toggle();
        output.fill(&mut buf, 2, start + at(14));
        assert_eq!(buf, [0.0; 6]);
        clock.sample = 2;
        clock.toggle();
        output.fill(&mut buf, 2, start + at(17));
        clock.update(&window, start + at(13));
        assert_eq!(clock.sample, 2);
        assert_eq!(buf, [-0.3, -0.3, -0.4, -0.4, -0.5, -0.5]);
        clock.update(&window, start + at(18));
        assert_eq!(clock.sample, 3);
    }

    #[test]
    fn live_window_changes_share_the_output_and_follow_the_audible_block() {
        let first = [version(vec![0.1; 10]), version(vec![0.2; 10])];
        let second = [version(vec![0.3; 8]), version(vec![0.4; 8])];
        let (mut clock, mut output) = Transport::pair(&first, 1_000);
        let next = Window {
            range: TimeCode(2)..TimeCode(4),
            rate: 1_000,
            edges: vec![0, 2, 4],
        };
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let mut pcm = [0.0_f32; 6];
        clock.control.b.store(true, Ordering::Release);
        clock.toggle();
        output.fill(&mut pcm, 2, at(5));
        assert_eq!(pcm, [0.2; 6]);
        clock.sample = 4;
        clock.replace(&second).unwrap();
        assert!(clock.playing());
        output.fill(&mut pcm, 2, at(8));
        assert_eq!(pcm, [0.4; 6]);
        clock.update(&next, at(7));
        assert_eq!(clock.sample, 4);
        assert!(clock.current.is_none());
        clock.update(&next, at(8));
        assert_eq!((clock.shown, clock.sample), (ComparisonSide::B, 0));
        output.fill(&mut pcm, 2, at(11));
        clock.update(&next, at(12));
        assert_eq!(clock.sample, 0);
        clock.toggle();
        clock.replace(&first).unwrap();
        assert!(clock.control.loaded_window.load(Ordering::Acquire));
        output.fill(&mut pcm, 2, at(14));
        assert!(!clock.control.loaded_window.load(Ordering::Acquire));
        assert_eq!(pcm, [0.0; 6]);
        clock.toggle();
        output.fill(&mut pcm, 2, at(17));
        assert_eq!(pcm, [0.2; 6]);
    }

    #[test]
    fn continuous_audio_splits_a_device_block_and_times_the_picture_at_the_seam() {
        let first = [
            version(vec![0.0; 6]),
            version(vec![0.1, 0.1, 0.2, 0.2, 0.3, 0.3]),
        ];
        let second = [
            version(vec![0.0; 8]),
            version(vec![0.3, 0.3, 0.4, 0.4, 0.5, 0.5, 0.6, 0.6]),
        ];
        let (mut clock, mut output) = Transport::pair(&first, 1_000);
        let window = Window {
            range: TimeCode(0)..TimeCode(2),
            rate: 1_000,
            edges: vec![0, 2, 3],
        };
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        clock.control.continuous.store(true, Ordering::Release);
        clock.control.b.store(true, Ordering::Release);
        clock.toggle();
        clock.stage(&second, 1).unwrap();
        let mut pcm = [0.0_f32; 10];
        output.fill(&mut pcm, 2, at(10));
        assert_eq!(pcm, [0.1, 0.1, 0.2, 0.2, 0.3, 0.3, 0.4, 0.4, 0.5, 0.5]);
        clock.update(&window, at(12));
        assert_eq!((clock.slot, clock.sample), (0, 2));
        clock.update(&window, at(13));
        assert_eq!(
            (clock.slot, clock.sample, clock.shown),
            (1, 1, ComparisonSide::B)
        );
        output.fill(&mut pcm, 2, at(15));
        assert_eq!(pcm, [0.6, 0.6, 0., 0., 0., 0., 0., 0., 0., 0.]);
        clock.update(&window, at(18));
        assert!(clock.current.unwrap().waiting);
        assert_eq!((clock.slot, clock.sample), (1, 3));
        clock.stage(&first, 0).unwrap();
        output.fill(&mut pcm, 2, at(20));
        assert_eq!(pcm, [0.1, 0.1, 0.2, 0.2, 0.3, 0.3, 0., 0., 0., 0.]);
        clock.update(&window, at(20));
        assert_eq!((clock.slot, clock.sample), (0, 0));
    }

    #[test]
    fn pause_while_a_boundary_is_in_flight_returns_to_the_audible_slot() {
        let first = [version(vec![0.1; 6]), version(vec![0.2; 6])];
        let second = [version(vec![0.3; 10]), version(vec![0.4; 10])];
        let (mut clock, mut output) = Transport::pair(&first, 1_000);
        let window = Window {
            range: TimeCode(0)..TimeCode(1),
            rate: 1_000,
            edges: vec![0, 3],
        };
        let now = Instant::now();
        clock.control.continuous.store(true, Ordering::Release);
        clock.toggle();
        clock.stage(&second, 0).unwrap();
        let mut pcm = [0.0_f32; 8];
        output.fill(&mut pcm, 2, now);
        clock.update(&window, now + Duration::from_millis(1));
        assert_eq!(clock.sample, 1);
        clock.toggle();
        output.fill(&mut pcm, 2, now + Duration::from_millis(4));
        assert_eq!(pcm, [0.; 8]);
        clock.toggle();
        output.fill(&mut pcm, 2, now + Duration::from_millis(8));
        assert_eq!(pcm, [0.1, 0.1, 0.1, 0.1, 0.3, 0.3, 0.3, 0.3]);
        clock.update(&window, now + Duration::from_millis(9));
        assert_eq!((clock.slot, clock.sample), (0, 2));
        clock.update(&window, now + Duration::from_millis(10));
        assert_eq!((clock.slot, clock.sample), (1, 0));
    }

    #[test]
    fn either_revoked_input_silences_the_entire_comparison() {
        let origin = MediaSourceOrigin::new_project();
        let mut versions = [version(vec![0.5; 2]), version(vec![0.5; 2])];
        versions[1].grant = origin.legacy_media();
        let (mut clock, mut output) = Transport::pair(&versions, 1_000);
        clock.toggle();
        origin.revoke_legacy_media();
        let mut buf = [1_f32; 8];
        output.fill(&mut buf, 2, Instant::now());
        assert_eq!(buf, [0.0; 8]);
        assert!(clock.control.failed.load(Ordering::Acquire));
    }

    #[test]
    fn fractional_edges_use_the_absolute_clock_and_keep_a_bounded_window() {
        let mut doc = Document {
            fps: Rational::new(30_000, 1_001).unwrap(),
            duration: TimeCode(400),
            ..Document::default()
        };
        let window = Window::new([&doc, &doc], TimeCode(60), 48_000).unwrap();
        assert_eq!(window.range, TimeCode(1)..TimeCode(120));
        assert_eq!(&window.edges[..4], &[0, 1602, 3203, 4805]);
        for (frame, pair) in window.edges.windows(2).enumerate() {
            assert_eq!(window.frame(pair[0]), frame);
            assert_eq!(window.frame(pair[1] - 1), frame);
        }
        doc.fps = Rational::new(120, 1).unwrap();
        let window = Window::new([&doc, &doc], TimeCode(400), 44_100).unwrap();
        assert_eq!(window.range, TimeCode(160)..TimeCode(400));
        for size in [(3840, 2160), (1080, 1920), (2048, 2048)] {
            let (w, h) = window.resolution(size).unwrap();
            assert!(w * h * 4 * 240 <= 48 << 20);
        }
        assert!(Window::new([&doc, &Document::default()], TimeCode(1), 44_100).is_err());
    }

    #[test]
    fn two_cuts_share_one_review_until_both_workers_stop() {
        let fixture = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let origin = MediaSourceOrigin::new_project();
        let grant = origin.legacy_media().unwrap();
        let clip = comparison_clip();
        let doc = Arc::new(crate::test_support::single_clip_document(
            fixture.probe(clip.path()).unwrap(),
        ));
        let docs = [Arc::clone(&doc), Arc::clone(&doc)];
        let media = docs
            .clone()
            .map(|d| fixture.engine().legacy_media(grant.clone(), d));
        let window = Window::new([&doc, &doc], TimeCode::ZERO, 48_000).unwrap();
        let cancel = AgentCancel::default();
        std::thread::scope(|scope| {
            let hold = grant.hold_work();
            let pair = scope.spawn(|| Version::pair(&media, &docs, &window, &cancel, &mut || {}));
            hold.wait(2);
            assert!(review_permit(&media[0]).is_err());
            cancel.cancel();
            drop(hold);
            assert!(matches!(pair.join().unwrap(), Err(MediaError::Cancelled)));
        });
        assert!(grant.is_quiescent());
        let caller = std::thread::current().id();
        let mut count = 0;
        PreparedComparison::prepare(media, TimeCode::ZERO, &AgentCancel::default(), || {
            assert_eq!(std::thread::current().id(), caller);
            count += 1;
        })
        .unwrap();
        assert_eq!(count, 48);
    }

    #[test]
    fn worker_respects_locator_restrictions_even_when_only_b_has_media() {
        let fixture = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let clip = comparison_clip();
        let b = Arc::new(crate::test_support::single_clip_document(
            fixture.probe(clip.path()).unwrap(),
        ));
        let a = Arc::new(Document {
            fps: b.fps,
            ..Document::default()
        });
        let window = Window::new([&a, &b], TimeCode::ZERO, 48_000).unwrap();
        let docs = [a, b];
        let origin = MediaSourceOrigin::new_project();
        let grant = origin.legacy_media().unwrap();
        let media = docs
            .clone()
            .map(|d| fixture.engine().legacy_media(grant.clone(), d));
        let cancel = AgentCancel::default();
        let deny = crate::locator::DenyLocatorOpens::enter();
        assert!(Version::pair(&media, &docs, &window, &cancel, &mut || {}).is_err());
        assert_eq!(grant.locator_opens(), 0);
        drop(deny);
        let mut count = 0;
        Version::pair(&media, &docs, &window, &cancel, &mut || count += 1).unwrap();
        assert_eq!(count, 24);
        assert!(grant.locator_opens() > 0);
    }

    fn comparison_clip() -> crate::test_support::GeneratedMedia {
        crate::test_support::GeneratedMedia::ffmpeg(
            "ab-playback",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=black:s=160x90:r=24:d=1,drawbox=color=white:t=fill:enable='gte(t,0.5)'",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=660:duration=0.12:sample_rate=48000,adelay=500,apad=whole_dur=1",
                "-c:v",
                "libx264",
                "-vf",
                "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
                "-c:a",
                "aac",
                "-t",
                "1",
            ],
            "mp4",
        )
    }

    #[test]
    fn edit_loop_waits_for_an_agent_review_and_can_cancel_a_queued_remix() {
        let file = comparison_clip();
        let engine = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = crate::test_support::single_clip_document(engine.probe(file.path()).unwrap());
        let origin = MediaSourceOrigin::new_project();
        let media = engine
            .engine()
            .legacy_media(origin.legacy_media().unwrap(), Arc::new(doc));
        let cancel = AgentCancel::default();
        let range = TimeCode(9)..TimeCode(16);
        std::thread::scope(|scope| {
            let agent = review_permit(&media).unwrap();
            let preparing = scope.spawn(|| {
                PreparedComparison::prepare_loop(Arc::clone(&media), range.clone(), &cancel, || {})
            });
            std::thread::sleep(Duration::from_millis(80));
            drop(agent);
            let prepared = preparing.join().unwrap().unwrap();
            assert_eq!(prepared.window.range, range);

            let agent = review_permit(&media).unwrap();
            let (tx, rx) = crossbeam_channel::bounded(1);
            let token = cancel.clone();
            scope.spawn(move || {
                let result =
                    prepared.connect(&token, 44_100, |out| Ok(Driver::Stepped(Box::new(out))));
                tx.send(result.map(|_| ())).unwrap();
            });
            assert!(matches!(
                rx.recv_timeout(Duration::from_millis(80)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout)
            ));
            cancel.cancel();
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Err(MediaError::Cancelled))
            ));
            drop(agent);
        });
    }

    /// The audio device asks for blocks of any size and does not wait for the
    /// window to repaint. Every sample of a loop must reach it once a turn.
    #[test]
    fn edit_loop_hands_the_device_every_sample_while_the_window_stalls() {
        let file = comparison_clip();
        let engine = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = crate::test_support::single_clip_document(engine.probe(file.path()).unwrap());
        let origin = MediaSourceOrigin::new_project();
        let media = engine
            .engine()
            .legacy_media(origin.legacy_media().unwrap(), Arc::new(doc));
        let cancel = AgentCancel::default();
        let range = TimeCode(9)..TimeCode(16);
        let prepared = PreparedComparison::prepare_loop(media, range, &cancel, || {}).unwrap();
        let mixed = Arc::clone(&prepared.versions[0].samples);
        let mut player = prepared.play_stepped(&cancel).unwrap();
        player.toggle();
        let Driver::Stepped(device) = &mut player.driver else {
            unreachable!("the stepped player has a stepped device")
        };
        let mut handed = Vec::new();
        // The window reads none of these blocks, and its queue holds 256.
        for frames in [1, 64, 255, 480, 1_024, 4_096]
            .into_iter()
            .cycle()
            .take(600)
        {
            let mut block = vec![0.0_f32; 2 * frames];
            device.fill(&mut block, 2, Instant::now());
            handed.extend(block);
        }
        assert!(handed.len() > 40 * mixed.len());
        for (turn, heard) in handed.chunks(mixed.len()).enumerate() {
            assert_eq!(heard, &mixed[..heard.len()], "turn {turn}");
        }
        player.update().unwrap();
    }

    #[test]
    fn edit_loop_repeats_the_exact_mix_and_picture_range_at_device_rate() {
        let file = comparison_clip();
        let engine = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let doc = crate::test_support::single_clip_document(engine.probe(file.path()).unwrap());
        let origin = MediaSourceOrigin::new_project();
        let media = engine
            .engine()
            .legacy_media(origin.legacy_media().unwrap(), Arc::new(doc));
        let cancel = AgentCancel::default();
        let mut count = 0;
        let range = TimeCode(9)..TimeCode(16);
        let prepared =
            PreparedComparison::prepare_loop(media, range.clone(), &cancel, || count += 1).unwrap();
        let mut player = prepared
            .connect(&cancel, 44_100, |out| Ok(Driver::Stepped(Box::new(out))))
            .unwrap();
        assert_eq!(player.range(), range);
        assert_eq!(count, 7);
        let length = 16 * 44100 / 24 - 9 * 44100 / 24;
        player.toggle();
        let first = player.test_output(length);
        assert!(first.iter().any(|v| v.abs() > 0.03));
        assert_eq!(player.position(), TimeCode(15));
        assert!(player.picture().unwrap().rgba[0] > 200);
        let (at, picture) = player.frame_for_display(Duration::from_millis(10));
        assert_eq!(at, TimeCode(9));
        assert!(picture.unwrap().rgba[0] < 50);
        assert_eq!(player.position(), TimeCode(15));
        let repeated = player.test_output(2 * length + 1);
        assert_eq!(&repeated[..2 * length], &first);
        assert_eq!(&repeated[2 * length..4 * length], &first);
        assert_eq!(&repeated[4 * length..], &first[..2]);
        assert_eq!(player.position(), TimeCode(9));
        assert!(player.picture().unwrap().rgba[0] < 50);
        let display = |p: &ComparisonPlayer, ms| p.frame_for_display(Duration::from_millis(ms)).0;
        assert_eq!(display(&player, 10), TimeCode(9));
        assert_eq!(display(&player, 500), TimeCode(10));
        player.seek(TimeCode(15));
        assert_eq!(display(&player, 500), TimeCode(15));
    }

    #[test]
    fn sample_review_pads_only_after_the_last_source_sample() {
        use crate::test_support::{GeneratedMedia, single_clip_document, wav_f32};
        use kinewright_core::{Operation, TrackId, TrackKind};

        let mut pcm = vec![0.0; 8009 * 2];
        pcm[8008 * 2..].copy_from_slice(&[0.625, -0.25]);
        let file =
            GeneratedMedia::from_bytes("sample-review-edge", "wav", &wav_f32(&pcm, 48_000, 2));
        let engine = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let asset = engine.probe(file.path()).unwrap();
        let id = asset.id;
        let mut doc = single_clip_document(asset);
        doc.tracks[0].kind = TrackKind::Audio;
        doc.tracks[0].clips.clear();
        doc.fps = Rational::new(30_000, 1001).unwrap();
        doc.duration = TimeCode::ZERO;
        Operation::AddSampleAudio {
            track: TrackId(1),
            asset: id,
            at: 0,
            source: 0..8009,
            decoded_frames: 8009,
        }
        .apply(&mut doc)
        .unwrap();
        doc.validate().unwrap();
        assert_eq!(doc.duration, TimeCode(6));
        let origin = MediaSourceOrigin::new_project();
        let media = engine
            .engine()
            .legacy_media(origin.legacy_media().unwrap(), Arc::new(doc));
        let cancel = AgentCancel::default();
        let tail = PreparedComparison::prepare_loop(
            Arc::clone(&media),
            TimeCode(5)..TimeCode(6),
            &cancel,
            || {},
        )
        .unwrap();
        let pair =
            PreparedComparison::prepare([Arc::clone(&media), media], TimeCode(3), &cancel, || {})
                .unwrap();
        for (versions, start) in [(&tail.versions, 8008), (&pair.versions, 0)] {
            for version in versions {
                assert_eq!(version.samples.len(), (9609 - start) * 2);
                let (heard, pad) = version.samples.split_at((8009 - start) * 2);
                assert_eq!(heard, &pcm[start * 2..]);
                assert!(pad.iter().all(|&v| v == 0.0));
            }
        }
    }

    #[test]
    fn preloaded_picture_and_sound_follow_each_cut_and_pad_only_the_shorter_tail() {
        use crate::test_support::single_clip_document;
        let file = comparison_clip();
        let media = super::super::FfmpegMediaEngine::legacy_fixture().unwrap();
        let a = Arc::new(single_clip_document(media.probe(file.path()).unwrap()));
        let mut b = (*a).clone();
        b.tracks[0].clips[0].source_range.start = TimeCode(6);
        b.duration = TimeCode(18);
        let b = Arc::new(b);
        let origin = MediaSourceOrigin::new_project();
        let sessions = [a, b].map(|doc| {
            media
                .engine()
                .legacy_media(origin.legacy_media().unwrap(), doc)
        });
        let cancel = AgentCancel::default();
        let mut count = 0;
        let pair =
            PreparedComparison::prepare(sessions, TimeCode(12), &cancel, || count += 1).unwrap();
        let [first, second] = &pair.versions;
        assert_eq!(first.pictures.len(), 24);
        assert_eq!(second.pictures.len(), 18);
        for (v, expected) in [(first, 12), (second, 6)] {
            assert_eq!(
                v.pictures.iter().position(|p| p.rgba[0] > 200),
                Some(expected)
            );
            assert_eq!(v.peaks.iter().position(|&peak| peak > 0.03), Some(expected));
            assert_eq!(v.samples.len(), 96_000);
        }
        assert!(second.samples[72_000..].iter().all(|&s| s == 0.0));
        assert_eq!(count, 42);
        let pixels = Arc::clone(&first.pictures[0].rgba);
        let mut player = pair
            .connect(&cancel, 44_100, |out| Ok(Driver::Stepped(Box::new(out))))
            .unwrap();
        assert!(Arc::ptr_eq(&pixels, &player.picture().unwrap().rgba));
        assert_eq!(player.prepared.versions[0].samples.len(), 88_200);
        assert_eq!(
            player
                .peaks(ComparisonSide::B)
                .iter()
                .position(|&v| v > 0.03),
            Some(6)
        );
        player.set_side(ComparisonSide::B);
        player.seek(TimeCode(15));
        let pair = player.into_prepared().unwrap();
        let player = pair.play_stepped(&cancel).unwrap();
        assert_eq!(player.position(), TimeCode::ZERO);
        assert_eq!(player.side(), ComparisonSide::A);
        assert!(!player.playing());
        assert!(Arc::ptr_eq(&pixels, &player.picture().unwrap().rgba));
        let pair = player.into_prepared().unwrap();
        let stop = AgentCancel::default();
        stop.cancel();
        assert!(matches!(pair.is_current(&stop), Err(MediaError::Cancelled)));
        // Atomic replacement preserves the path, contents and size.
        let replacement = file.path().with_extension("new");
        std::fs::copy(file.path(), &replacement).unwrap();
        std::fs::rename(replacement, file.path()).unwrap();
        assert!(!pair.is_current(&cancel).unwrap());
        origin.revoke_legacy_media();
        assert!(pair.is_current(&cancel).is_err());
        assert!(pair.play_stepped(&cancel).is_err());
    }
}
