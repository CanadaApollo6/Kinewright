mod painter;
mod picture;
mod surface;

use picture::Picture;
use std::{
    cell::RefCell,
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crossbeam_channel::Receiver;
use kinewright_core::{
    ClipContent, Document, MediaError, MediaEvent, Playback, PreviewFrame, TimeCode, TrackKind,
};
use kinewright_media::{DisplaySession, FfmpegMediaEngine, GpuContext, SessionMedia};
use kinewright_project::bundle::BundleWriteAdmission;

const MUTED_GAIN: i32 = i32::MIN;

struct Segment {
    start: u64,
    duration: u64,
    lane: u64,
    name: String,
}

struct Cadence {
    period: Duration,
    max_wait: Duration,
    deadline: Option<(i64, Instant)>,
}

impl Cadence {
    fn new(fps: kinewright_core::Rational, device: wgpu::DeviceType) -> Self {
        let period =
            Duration::from_secs_f64(f64::from(fps.denominator()) / f64::from(fps.numerator()));
        let draw_budget = Duration::from_millis(16);
        let wait_limit = match device {
            wgpu::DeviceType::Cpu => Duration::from_millis(24),
            _ => Duration::from_millis(12).min(period / 3),
        };
        let max_wait = period.saturating_sub(draw_budget).min(wait_limit);
        Self {
            period,
            max_wait,
            deadline: None,
        }
    }

    fn waiting(&mut self, frame: i64, now: Instant) -> bool {
        let latest = now + self.max_wait;
        let due = match self.deadline {
            Some((last, due)) if frame == last => due,
            Some((last, due)) if frame == last + 1 => (due + self.period).clamp(now, latest),
            _ => latest,
        };
        self.deadline = Some((frame, due));
        now < due
    }
}

struct Player {
    cadence: Option<Cadence>,
    picture: Option<Picture>,
    display: Option<DisplaySession>,
    gpu: GpuContext,
    uploads: usize,
    _admission: BundleWriteAdmission,
    media: Arc<SessionMedia>,
    frames: Receiver<PreviewFrame>,
    events: Receiver<MediaEvent>,
    document: Arc<Document>,
    name: String,
    segments: Vec<Segment>,
    position: i64,
    playing: bool,
    looping: bool,
    failed: bool,
    trace: bool,
    opened: Instant,
    painted: usize,
    last_audio_retry: Option<Instant>,
}

impl Drop for Player {
    fn drop(&mut self) {
        // Media shutdown waits for all display leases, including the last paused picture.
        self.picture.take();
        self.display.take();
    }
}

impl Player {
    fn open() -> Result<Self, String> {
        let opened = Instant::now();
        let decoder = env::var("KINEWRIGHT_DECODER").unwrap_or_else(|_| "ffmpeg".into());
        if !matches!(decoder.as_str(), "ffmpeg" | "smear") {
            return Err("KINEWRIGHT_DECODER must be ffmpeg or smear".into());
        }
        eprintln!("Decoder {decoder}");
        let path = PathBuf::from(env::var_os("KINEWRIGHT_PROJECT").ok_or("Missing project path")?);
        let admission = BundleWriteAdmission::read(&path).map_err(|e| e.to_string())?;
        let document = Arc::new(admission.legacy_document().map_err(|e| e.to_string())?);
        document.validate().map_err(|e| e.to_string())?;
        if document.duration.0 <= 0 {
            return Err("The timeline is empty".into());
        }
        let grant = admission
            .legacy_media()
            .ok_or("Local media access refused")?;
        let mut segments = Vec::new();
        for (lane, track) in document.tracks.iter().enumerate() {
            for clip in &track.clips {
                let name = match &clip.content {
                    ClipContent::Title(title) => title.text.to_string(),
                    ClipContent::Composite(_) => "Composite".into(),
                    ClipContent::Solid(_) => "Solid".into(),
                    _ => document
                        .media_pool
                        .iter()
                        .find(|asset| asset.id == clip.asset)
                        .map(|asset| asset.name.clone())
                        .unwrap_or_else(|| format!("Clip {}", clip.id.0)),
                };
                segments.push(Segment {
                    start: clip.timeline_start.0 as u64,
                    duration: document.clip_duration(clip).map_err(|e| e.to_string())?.0 as u64,
                    lane: lane as u64,
                    name,
                });
            }
        }
        let cache = PathBuf::from(env::var_os("KINEWRIGHT_CACHE").ok_or("Missing cache path")?);
        let gpu = surface::gpu()?;
        let engine = Arc::new(
            FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu.clone(), cache)
                .map_err(|e| e.to_string())?,
        );
        let display = (!env::var_os("KINEWRIGHT_FORCE_UPLOAD").is_some_and(|v| v == "1"))
            .then(|| engine.enable_display(picture::display_config()));
        let media = engine.legacy_media(grant, document.clone());
        let frames = media.frames();
        let events = media.events();
        media.set_document(document.clone());
        media.set_monitor_gain_tenth_db(MUTED_GAIN);
        media.request_frame(TimeCode(0));
        eprintln!(
            "Opened {} ({} frames, {} tracks, {} clips)",
            path.display(),
            document.duration.0,
            document.tracks.len(),
            segments.len()
        );
        Ok(Self {
            cadence: display
                .as_ref()
                .map(|_| Cadence::new(document.fps, gpu.device.adapter_info().device_type)),
            _admission: admission,
            media,
            frames,
            events,
            picture: None,
            display,
            gpu,
            uploads: 0,
            document,
            name: path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            segments,
            position: 0,
            playing: false,
            looping: env::var_os("KINEWRIGHT_LOOP").is_some_and(|v| v == "1"),
            failed: false,
            trace: env::var_os("KINEWRIGHT_TRACE").is_some(),
            opened,
            painted: 0,
            last_audio_retry: None,
        })
    }

    fn seek(&mut self, at: i64) {
        self.failed = false;
        self.position = at.clamp(0, self.document.duration.0 - 1);
        if self.playing {
            self.media.pause();
            self.playing = false;
        }
        self.media.seek(TimeCode(self.position));
        self.media.request_frame(TimeCode(self.position));
        if self.trace {
            eprintln!("Seek {}", self.position);
        }
    }

    fn play(&mut self) {
        if self.position >= self.document.duration.0 - 1 {
            self.position = 0;
        }
        self.failed = false;
        self.start_audio();
        self.playing = true;
        if self.trace {
            eprintln!(
                "Play {} elapsed_us={}",
                self.position,
                self.opened.elapsed().as_micros()
            );
        }
    }

    fn start_audio(&mut self) {
        if let Some(cadence) = &mut self.cadence {
            cadence.deadline = None;
        }
        self.media.play(TimeCode(self.position));
    }

    fn update(&mut self) -> bool {
        let stamp = self.media.stamp();
        let mut restart_audio = false;
        for event in self.events.try_iter() {
            match event {
                MediaEvent::StampedError(s, _) if !s.is_current(stamp) => (),
                MediaEvent::Error(MediaError::Backend(message))
                    if message == "audio output stream failed"
                        && self.playing
                        && self
                            .last_audio_retry
                            .is_none_or(|t| t.elapsed().as_secs() >= 10) =>
                {
                    self.last_audio_retry = Some(Instant::now());
                    restart_audio = true;
                }
                MediaEvent::Error(error) | MediaEvent::StampedError(_, error) => {
                    eprintln!("Playback error: {error}");
                    if self.playing {
                        self.media.pause();
                        self.playing = false;
                    }
                    self.failed = true;
                }
                _ => (),
            }
        }
        if self.failed {
            self.frames.try_iter().for_each(drop);
            drop(self.display.as_ref().and_then(DisplaySession::reserve));
            return false;
        }
        if self.playing {
            let at = self.media.position().0;
            if !restart_audio
                && at < self.document.duration.0 - 1
                && let Some(cadence) = &mut self.cadence
                && cadence.waiting(at, Instant::now())
                && self.picture.as_ref().is_some_and(|p| {
                    p.at.0 + 1 == at && p.stamp.is_current(stamp) && p.slot().is_some()
                })
            {
                return false;
            }
            self.position = at;
        }
        if self.position >= self.document.duration.0 {
            if self.looping && !self.failed {
                self.play();
            } else {
                self.seek(self.document.duration.0 - 1);
            }
            return false;
        }
        if restart_audio && self.playing {
            eprintln!(
                "Audio output stream failed. Reopening at frame {}",
                self.position
            );
            self.start_audio();
            return false;
        }
        let latest = self
            .frames
            .try_iter()
            .filter(|f| f.stamp.is_current(stamp))
            .last();
        if let Some(frame) = self
            .display
            .as_ref()
            .and_then(DisplaySession::reserve)
            .filter(|f| f.stamp.is_current(stamp))
        {
            self.picture = Some(Picture::direct(frame));
        } else if let Some(frame) = latest {
            self.uploads += 1;
            self.picture = Some(Picture::upload(&self.gpu, frame, self.picture.take()));
        } else {
            return false;
        }
        true
    }

    fn submitted(&mut self) {
        let Some(picture) = self.picture.as_mut().filter(|p| p.pending) else {
            return;
        };
        picture.pending = false;
        if !picture.stamp.is_current(self.media.stamp()) {
            return;
        }
        let clock = self.media.position();
        self.media.ack_presented(
            picture.stamp,
            picture.at,
            Instant::now(),
            clock > picture.at,
        );
        self.painted += 1;
        if self.trace {
            let size = picture.view.texture().size();
            eprintln!(
                "Submitted {} clock={} epoch={} size={}x{} slot={:?} readbacks={} uploads={} elapsed_us={}",
                picture.at.0,
                clock.0,
                picture.stamp.epoch,
                size.width,
                size.height,
                picture.slot(),
                self.gpu.full_frame_readbacks(),
                self.uploads,
                self.opened.elapsed().as_micros()
            );
        }
    }
}

thread_local! { static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) }; }

fn with_player<T: Default>(f: impl FnOnce(&mut Player) -> T) -> T {
    PLAYER.with_borrow_mut(|slot| slot.as_mut().map(f).unwrap_or_default())
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_open() -> u64 {
    match Player::open() {
        Ok(player) => {
            PLAYER.with_borrow_mut(|slot| *slot = Some(player));
            1
        }
        Err(e) => {
            eprintln!("Cannot open project: {e}");
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_close() {
    if let Some(p) = PLAYER.take() {
        if p.trace {
            let stats = p.media.stats();
            eprintln!(
                "Preview reader_seeks={} sync_fallback_frames={}",
                stats.reader_seeks, stats.sync_fallback_frames
            );
        }
        p.media.pause();
        eprintln!(
            "Submitted {} frames, readbacks={} uploads={}",
            p.painted,
            p.gpu.full_frame_readbacks(),
            p.uploads
        );
    }
}

macro_rules! query {
    ($name:ident, $player:ident, $value:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name() -> u64 {
            with_player(|$player| ($value) as u64)
        }
    };
}

query!(kw_duration, p, p.document.duration.0);
query!(kw_width, p, p.document.resolution.0);
query!(kw_height, p, p.document.resolution.1);
query!(kw_numerator, p, p.document.fps.numerator());
query!(kw_denominator, p, p.document.fps.denominator());
query!(kw_tracks, p, p.document.tracks.len());
query!(kw_clips, p, p.segments.len());
query!(kw_playing, p, p.playing);
query!(kw_looping, p, p.looping);
query!(kw_position, p, p.position);
query!(kw_error, p, p.failed);
query!(kw_update, p, p.update());
query!(kw_painted, p, p.painted);

#[unsafe(no_mangle)]
pub extern "C" fn kw_audio(track: u64) -> u64 {
    with_player(|p| {
        p.document
            .tracks
            .get(track as usize)
            .is_some_and(|t| t.kind == TrackKind::Audio) as u64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_clip(i: u64, field: u64) -> u64 {
    with_player(|p| {
        p.segments.get(i as usize).map_or(0, |c| match field {
            0 => c.lane,
            1 => c.start,
            _ => c.duration,
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_play() {
    with_player(Player::play);
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_seek(at: u64) {
    with_player(|p| p.seek(at as i64));
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_mute(muted: u64) {
    with_player(|p| {
        p.media
            .set_monitor_gain_tenth_db(if muted == 0 { 0 } else { MUTED_GAIN })
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_loop(enabled: u64) {
    with_player(|p| {
        p.looping = enabled != 0;
        if p.trace {
            eprintln!("Loop {}", p.looping);
        }
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_label(index: u64, dst: *mut u8, len: u64) -> u64 {
    with_player(|p| {
        let text = if index == 0 {
            &p.name
        } else {
            let Some(c) = p.segments.get((index - 1) as usize) else {
                return 0;
            };
            &c.name
        };
        let n = text.floor_char_boundary(text.len().min(len as usize));
        if dst.is_null() {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), dst, n) };
        n as u64
    })
}

#[test]
fn audio_steps_do_not_move_the_deadline_on_each_poll() {
    let fps = kinewright_core::Rational::new(25, 1).unwrap();
    for (device, budget) in [
        (wgpu::DeviceType::Cpu, 24),
        (wgpu::DeviceType::IntegratedGpu, 12),
        (wgpu::DeviceType::DiscreteGpu, 12),
    ] {
        let mut clock = Cadence::new(fps, device);
        let start = Instant::now();
        let mut waiting = |frame, ms| clock.waiting(frame, start + Duration::from_millis(ms));
        for (frame, crossing) in [0, 43, 86, 128, 160].into_iter().enumerate() {
            let frame = frame as i64;
            let due = frame as u64 * 40 + budget;
            assert!(waiting(frame, crossing));
            assert!(waiting(frame, due - 1));
            assert!(!waiting(frame, due));
        }
        assert!(!waiting(5, 230));
        assert!(!waiting(5, 232));
        assert!(waiting(6, 242));
        assert!(!waiting(6, 242 + budget));
    }
}

#[test]
fn deadlines_follow_fractional_rates_and_leave_room_to_draw() {
    let fps = kinewright_core::Rational::new(30_000, 1_001).unwrap();
    let mut clock = Cadence::new(fps, wgpu::DeviceType::Cpu);
    let start = Instant::now();
    assert!(clock.waiting(0, start));
    assert!(clock.waiting(1, start + Duration::from_millis(37)));
    assert!(clock.waiting(1, start + Duration::from_micros(50_700)));
    assert!(!clock.waiting(1, start + Duration::from_micros(50_740)));
    let mut gpu = Cadence::new(fps, wgpu::DeviceType::DiscreteGpu);
    assert!(gpu.waiting(0, start));
    assert!(gpu.waiting(0, start + Duration::from_micros(11_100)));
    assert!(!gpu.waiting(0, start + Duration::from_micros(11_130)));
    let mut fast = Cadence::new(
        kinewright_core::Rational::new(120, 1).unwrap(),
        wgpu::DeviceType::Cpu,
    );
    assert!(!fast.waiting(1, start));
}
