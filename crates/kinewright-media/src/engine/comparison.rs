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
        let fps = a.fps;
        let length = (4 * i64::from(fps.numerator()) / i64::from(fps.denominator()))
            .min(240)
            .min(duration);
        if length < 1 || !(8_000..=192_000).contains(&rate) {
            return Err(MediaError::Backend(
                "Unsupported A/B duration or output rate".into(),
            ));
        }
        let start = centre
            .0
            .saturating_sub(length / 2)
            .clamp(0, duration - length);
        let range = TimeCode(start)..TimeCode(start + length);
        let base = frame_to_samples(range.start, rate, fps);
        let edges = (start..=range.end.0)
            .map(|at| {
                usize::try_from(frame_to_samples(TimeCode(at), rate, fps) - base)
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>();
        if edges.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(MediaError::Backend(
                "A/B needs distinct audio frame boundaries".into(),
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
            return Err(MediaError::Backend("Invalid A/B dimensions".into()));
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

struct Version {
    pictures: Vec<FrameTexture>,
    peaks: Vec<f32>,
    samples: Arc<Vec<f32>>,
    grant: Option<LegacyMediaGrant>,
}

impl Version {
    fn render(
        media: &SessionMedia,
        doc: &Arc<Document>,
        window: &Window,
        cancel: &AgentCancel,
        progress: &mut impl FnMut(),
        cached_pictures: Option<Vec<FrameTexture>>,
    ) -> Result<Self, MediaError> {
        let _render = media.review_render.try_lock().map_err(|_| {
            MediaError::Backend("Another review is rendering. Try again shortly.".into())
        })?;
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
            if cancel.is_cancelled() {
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
            let count = usize::try_from(range.end.0 - range.start.0).unwrap_or_default();
            if samples.len() != 2 * window.edges[count] {
                return Err(MediaError::Backend("Incomplete A/B audio mix".into()));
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
#[derive(Default)]
struct Control {
    command: AtomicU64,
    b: AtomicBool,
    failed: AtomicBool,
}

#[derive(Clone, Copy)]
struct Block {
    command: u64,
    at: Instant,
    first: usize,
    frames: usize,
    side: ComparisonSide,
}

struct Output {
    control: Arc<Control>,
    samples: [Arc<Vec<f32>>; 2],
    grants: [Option<LegacyMediaGrant>; 2],
    blocks: Producer<Block>,
    command: u64,
    next: usize,
}

impl Output {
    fn fill<T: cpal::Sample + cpal::FromSample<f32>>(
        &mut self,
        output: &mut [T],
        channels: usize,
        at: Instant,
    ) {
        let command = self.control.command.load(Ordering::Acquire);
        output.fill(T::EQUILIBRIUM);
        if command >> 32 & 1 == 0 {
            return;
        }
        if self.grants.iter().flatten().any(|g| g.check().is_err()) {
            self.control.failed.store(true, Ordering::Release);
            return;
        }
        if self.command != command {
            self.next = usize::try_from(command & u64::from(u32::MAX)).unwrap_or_default();
            self.command = command;
        }
        let side = if self.control.b.load(Ordering::Acquire) {
            ComparisonSide::B
        } else {
            ComparisonSide::A
        };
        let samples = &self.samples[side.index()];
        let block = Block {
            command,
            at,
            first: self.next,
            frames: output.len() / channels,
            side,
        };
        for frame in output.chunks_exact_mut(channels) {
            let [l, r] = [samples[2 * self.next], samples[2 * self.next + 1]];
            if channels == 1 {
                frame[0] = T::from_sample(l.midpoint(r));
            } else {
                frame[0] = T::from_sample(l);
                frame[1] = T::from_sample(r);
            }
            self.next += 1;
            if self.next == samples.len() / 2 {
                self.next = 0;
            }
        }
        // A stalled viewer must never block audio. The next block carries
        // its own absolute offset, even after many missed UI updates.
        let _ = self.blocks.push(block);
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
    current: Option<Block>,
    pending: Option<Block>,
    generation: u32,
    sample: usize,
    shown: ComparisonSide,
}

impl Transport {
    fn pair(versions: &[Version; 2]) -> (Self, Output) {
        let (tx, rx) = RingBuffer::new(256);
        let control = Arc::new(Control::default());
        let output = Output {
            control: Arc::clone(&control),
            samples: versions.each_ref().map(|v| Arc::clone(&v.samples)),
            grants: versions.each_ref().map(|v| v.grant.clone()),
            blocks: tx,
            command: 0,
            next: 0,
        };
        (
            Self {
                control,
                blocks: rx,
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
        self.current = None;
        self.pending = None;
        self.control.command.store(
            u64::from(self.generation) << 32 | self.sample as u64,
            Ordering::Release,
        );
    }
    fn update(&mut self, window: &Window, now: Instant) {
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
            self.sample = (block.first + offset) % window.samples();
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
            .ok_or_else(|| MediaError::Backend("No audio output device for A/B playback".into()))?;
        let supported = device.default_output_config().map_err(backend)?;
        let mut config = supported.config();
        // Switch at a callback boundary. Target 10 ms where the device
        // advertises a period range, so a switch fits inside a 60 Hz frame.
        if let cpal::SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
            config.buffer_size =
                cpal::BufferSize::Fixed((config.sample_rate / 100).clamp(min, max));
        }
        if config.channels == 0 {
            return Err(MediaError::Backend("A/B output has no channels".into()));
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
                "Unsupported A/B audio format {other:?}"
            ))),
        }?;
        stream.play().map_err(backend)?;
        Ok(Driver::Device { _stream: stream })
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
        Self::render(media, centre, cancel, progress, None)
    }

    fn render(
        media: [Arc<SessionMedia>; 2],
        centre: TimeCode,
        cancel: &AgentCancel,
        mut progress: impl FnMut(),
        output_rate: Option<u32>,
    ) -> Result<Self, MediaError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let document = |media: &SessionMedia| {
            media
                .document
                .read()
                .map(|doc| Arc::clone(&doc))
                .map_err(|_| MediaError::Backend("A/B document unavailable".into()))
        };
        let documents = [document(&media[0])?, document(&media[1])?];
        let window = Window::new(
            [&documents[0], &documents[1]],
            centre,
            output_rate.unwrap_or(48_000),
        )?;
        let stamps = [
            source_stamps(&media[0], &documents[0], cancel)?,
            source_stamps(&media[1], &documents[1], cancel)?,
        ];
        if output_rate.is_none() && stamps.iter().any(Option::is_none) {
            return Err(MediaError::Backend(
                "Cannot verify all A/B sources for reuse".into(),
            ));
        }
        let mut render = |i: usize| {
            Version::render(
                &media[i],
                &documents[i],
                &window,
                cancel,
                &mut progress,
                None,
            )
        };
        let versions = [render(0)?, render(1)?];
        Ok(Self {
            media,
            documents,
            stamps,
            versions,
            window,
        })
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
                "A/B sources changed. Retry to refresh both cuts.".into(),
            ));
        }
        if rate != self.window.rate {
            // Re-mix at the device rate without decoding the pictures again.
            let centre = self.window.range.start.0
                + (self.window.range.end.0 - self.window.range.start.0) / 2;
            self.window = Window::new(
                [&self.documents[0], &self.documents[1]],
                TimeCode(centre),
                rate,
            )?;
            for (i, version) in self.versions.iter_mut().enumerate() {
                let pictures = std::mem::take(&mut version.pictures);
                *version = Version::render(
                    &self.media[i],
                    &self.documents[i],
                    &self.window,
                    cancel,
                    &mut || {},
                    Some(pictures),
                )?;
            }
        }
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let (transport, output) = Transport::pair(&self.versions);
        Ok(ComparisonPlayer {
            driver: connect(output)?,
            transport,
            prepared: self,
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
        PreparedComparison::render(versions, centre, cancel, progress, Some(rate))?.connect(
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
        PreparedComparison::render(versions, centre, cancel, progress, Some(48_000))?
            .play_stepped(cancel)
    }

    /// Release the audio stream and playhead. Only keep a decoded window
    /// when every local source can be checked on the next open.
    #[must_use]
    pub fn into_prepared(self) -> Option<PreparedComparison> {
        self.prepared
            .stamps
            .iter()
            .all(Option::is_some)
            .then_some(self.prepared)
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
            self.transport.update(&self.prepared.window, now);
        }
        samples
    }

    /// Follow the block scheduled at the speakers, including output latency.
    /// # Errors
    /// Returns a failure if the stream or either local read grant failed.
    pub fn update(&mut self) -> Result<(), MediaError> {
        if self.transport.control.failed.load(Ordering::Acquire) {
            return Err(MediaError::Backend("A/B output stopped".into()));
        }
        for grant in self
            .prepared
            .versions
            .iter()
            .filter_map(|v| v.grant.as_ref())
        {
            grant.check()?;
        }
        self.transport.update(&self.prepared.window, Instant::now());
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
        TimeCode(
            self.prepared.window.range.start.0
                + i64::try_from(self.prepared.window.frame(self.transport.sample))
                    .unwrap_or_default(),
        )
    }
    /// Scrubbing pauses on the exact first sample of the selected frame.
    pub fn seek(&mut self, at: TimeCode) {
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
        self.prepared.versions[self.side().index()]
            .pictures
            .get(self.prepared.window.frame(self.transport.sample))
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
        let (mut clock, mut output) = Transport::pair(&versions);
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
    fn either_revoked_input_silences_the_entire_comparison() {
        let origin = MediaSourceOrigin::new_project();
        let mut versions = [version(vec![0.5; 2]), version(vec![0.5; 2])];
        versions[1].grant = origin.legacy_media();
        let (mut clock, mut output) = Transport::pair(&versions);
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
    fn preloaded_picture_and_sound_follow_each_cut_and_pad_only_the_shorter_tail() {
        use crate::test_support::{GeneratedMedia, single_clip_document};
        let file = GeneratedMedia::ffmpeg(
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
        );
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
