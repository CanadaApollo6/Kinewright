mod append;
mod clipboard;
mod cut;
mod finish;
mod import;
mod ingest;
mod inspector;
mod jobs;
mod matching;
mod monitors;
mod movie;
mod painter;
mod pick;
mod picture;
mod placement;
mod projects;
mod relink;
mod shots;
mod source;
mod surface;
mod tempo;
#[cfg(test)]
mod test_image;
mod timeline;
mod track_mask;
mod waveforms;

use cut::Edit;
use import::Import;
use jobs::Job;
use picture::Picture;
use source::Source;
use std::{
    cell::RefCell,
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use timeline::Timeline;

use crossbeam_channel::Receiver;
use kinewright_core::{
    Analysis, Command, Document, KeyframeInterpolation, LegacyMediaGrant, MediaError, MediaEvent,
    MediaKind, Playback, PreviewFrame, TimeCode, TrackKind, VisualAssetResult,
};
use kinewright_media::{DisplaySession, FfmpegMediaEngine, GpuContext, SessionMedia};

const MUTED_GAIN: i32 = i32::MIN;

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
    timeline: Timeline,
    source: Option<Source>,
    waves: waveforms::Waveforms,
    cameras: tempo::CameraViews,
    job: Option<Job>,
    notice: String,
    draft: projects::Draft,
    engine: Arc<FfmpegMediaEngine>,
    media_grant: LegacyMediaGrant,
    media: Arc<SessionMedia>,
    frames: Receiver<PreviewFrame>,
    events: Receiver<MediaEvent>,
    visuals: Receiver<VisualAssetResult>,
    name: String,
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
        if let Some(job) = self.job.take() {
            job.stop();
        }
    }
}

fn project_name(path: &std::path::Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

impl Player {
    fn open() -> Result<Self, String> {
        let opened = Instant::now();
        let decoder = env::var("KINEWRIGHT_DECODER").unwrap_or_else(|_| "ffmpeg".into());
        if !matches!(decoder.as_str(), "ffmpeg" | "smear") {
            return Err("KINEWRIGHT_DECODER must be ffmpeg or smear".into());
        }
        eprintln!("Decoder {decoder}");
        let timeline = if env::var_os("KINEWRIGHT_NEW").is_some() {
            projects::fresh()
        } else {
            let path =
                PathBuf::from(env::var_os("KINEWRIGHT_PROJECT").ok_or("Missing project path")?);
            Timeline::open(&path)?
        };
        let name = projects::name(&timeline);
        let document = timeline.document().clone();
        let grant = timeline.media_grant()?;
        let cache = PathBuf::from(env::var_os("KINEWRIGHT_CACHE").ok_or("Missing cache path")?);
        let gpu = surface::gpu()?;
        let engine = Arc::new(
            FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu.clone(), cache)
                .map_err(|e| e.to_string())?,
        );
        let display = (!env::var_os("KINEWRIGHT_FORCE_UPLOAD").is_some_and(|v| v == "1"))
            .then(|| engine.enable_display(picture::display_config()));
        let media = engine.legacy_media(grant.clone(), document.clone());
        let frames = media.frames();
        let events = media.events();
        let visuals = media.visual_asset_results();
        media.set_document(document.clone());
        media.set_monitor_gain_tenth_db(MUTED_GAIN);
        if document.duration > TimeCode::ZERO {
            media.request_frame(TimeCode::ZERO);
        }
        let importing = if timeline.needs_path() {
            let paths: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
            if paths.is_empty() {
                None
            } else {
                Some(Import::begin(media.clone(), document.clone(), paths)?)
            }
        } else {
            None
        };
        eprintln!(
            "Opened {} ({} frames, {} tracks, {} clips)",
            name,
            document.duration.0,
            document.tracks.len(),
            timeline.segments.len()
        );
        Ok(Self {
            cadence: display
                .as_ref()
                .map(|_| Cadence::new(document.fps, gpu.device.adapter_info().device_type)),
            draft: projects::Draft::new(&timeline),
            engine,
            timeline,
            source: None,
            waves: waveforms::Waveforms::default(),
            cameras: tempo::CameraViews::default(),
            notice: String::new(),
            media_grant: grant,
            media,
            frames,
            events,
            visuals,
            picture: None,
            display,
            gpu,
            uploads: 0,
            name,
            job: importing.map(Job::Import),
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

    fn attempt(&mut self, action: impl FnOnce(&mut Timeline) -> Result<(), String>) -> bool {
        if let Err(error) = action(&mut self.timeline) {
            eprintln!("Edit refused: {error}");
            self.notice = error;
            return false;
        }
        self.waves.invalidate();
        self.notice.clear();
        true
    }

    fn change(&mut self, action: impl FnOnce(&mut Timeline) -> Result<(), String>) -> bool {
        let position = if self.program_position() == self.program_end() {
            Self::program_end
        } else {
            Self::program_position
        };
        self.change_at(position, action)
    }

    fn change_at(
        &mut self,
        position: impl FnOnce(&Self) -> i64,
        action: impl FnOnce(&mut Timeline) -> Result<(), String>,
    ) -> bool {
        let before = self.timeline.document().timeline_id();
        if !self.attempt(action) {
            return false;
        }
        if before != self.timeline.document().timeline_id() {
            self.cameras.reset();
            self.waves.clear_preview();
        }
        let at = position(self);
        self.source = None;
        self.switch_view(at);
        if self.trace {
            eprintln!(
                "Edited clips={} selected={} duration={} dirty={}",
                self.timeline.segments.len(),
                self.timeline.selected(),
                self.timeline.document().duration.0,
                self.timeline.dirty()
            );
        }
        true
    }

    fn after_placement(&self) -> i64 {
        self.timeline.placed_end()
    }

    fn program_position(&self) -> i64 {
        self.source
            .as_ref()
            .map_or(self.position, |s| s.destination)
    }

    fn program_end(&self) -> i64 {
        self.timeline.document().duration.0
    }

    fn playhead_frame(&self) -> TimeCode {
        let last = (self.program_end() - 1).max(0);
        TimeCode(self.program_position().min(last))
    }

    fn active_document(&self) -> &Arc<Document> {
        self.source
            .as_ref()
            .map_or_else(|| self.timeline.document(), |s| &s.view)
    }

    fn can_preview(&self) -> bool {
        self.source.is_none()
            && self.job.is_none()
            && (self.failed
                || self
                    .picture
                    .as_ref()
                    .is_some_and(|picture| picture.stamp.is_current(self.media.stamp())))
    }

    fn show_adjustment(&mut self, doc: Arc<Document>) {
        self.media.set_document(doc);
        self.seek(self.position);
    }

    fn show_key_edit(&mut self, at: i64) {
        self.media.set_document(self.timeline.document().clone());
        self.seek(at);
    }

    fn switch_view(&mut self, at: i64) {
        if self.playing {
            self.media.pause();
            self.playing = false;
        }
        self.picture = None;
        self.media.set_document(self.active_document().clone());
        if self.cadence.is_some() {
            self.cadence = Some(Cadence::new(
                self.active_document().fps,
                self.gpu.device.adapter_info().device_type,
            ));
        }
        self.seek(at);
    }

    fn cue(&mut self, number: u64, frame: i64) -> Result<(), String> {
        let destination = self.program_position();
        let at = if number == 0 {
            self.source = None;
            destination
        } else {
            let asset = self
                .timeline
                .document()
                .media_pool
                .get(number as usize - 1)
                .ok_or("Missing source")?;
            self.source = Some(Source::cue(asset, destination)?);
            frame
        };
        if self.trace {
            if number == 0 {
                eprintln!("Program");
            } else {
                eprintln!("Source {number}");
            }
        }
        self.switch_view(at);
        self.waves.cue(self.source.as_ref().map(|s| s.asset));
        self.notice.clear();
        Ok(())
    }

    fn place(
        &mut self,
        mode: placement::Mode,
        start: u64,
        end: u64,
        video: u64,
        audio: u64,
    ) -> bool {
        let Some(source) = &self.source else {
            self.notice = "Choose a source".into();
            return false;
        };
        let asset = source.asset;
        let at = match mode {
            placement::Mode::Append => self.timeline.document().duration.0,
            _ => source.destination,
        };
        let end = if let Some(still) = source
            .view
            .asset(asset)
            .filter(|a| a.kind == MediaKind::Image)
        {
            still.duration
        } else {
            TimeCode(end as i64)
        };
        let marks = TimeCode(start as i64)..end;
        self.change_at(Self::after_placement, |timeline| {
            timeline.place(asset, marks, TimeCode(at), (video, audio), mode)
        })
    }

    fn import(&mut self) -> u64 {
        if self.job.is_some() {
            return 0;
        }
        if self.playing {
            self.seek(self.position);
        }
        let paths = rfd::FileDialog::new()
            .set_title("Import media")
            .pick_files()
            .unwrap_or_default();
        if paths.is_empty() {
            return 0;
        }
        match Import::begin(self.media.clone(), self.timeline.document().clone(), paths) {
            Ok(job) => {
                self.job = Some(Job::Import(job));
                1
            }
            Err(error) => {
                self.notice = error;
                2
            }
        }
    }

    fn relink(&mut self, index: usize) -> u64 {
        if self.job.is_some() {
            return 0;
        }
        let Some(asset) = self.timeline.document().media_pool.get(index) else {
            return 0;
        };
        let id = asset.id;
        if self.playing {
            self.seek(self.position);
        }
        let Some(path) = rfd::FileDialog::new().set_title("Relink media").pick_file() else {
            return 0;
        };
        match Import::relink(
            self.media.clone(),
            self.timeline.document().clone(),
            id,
            path,
        ) {
            Ok(job) => {
                self.job = Some(Job::Import(job));
                1
            }
            Err(error) => {
                self.notice = error;
                2
            }
        }
    }

    fn finish_import(&mut self, job: Import) -> u64 {
        let Some(result) = job.finish() else {
            eprintln!("Import cancelled");
            return 3;
        };
        if let Ok([kinewright_core::Operation::RelinkAsset { asset, .. }]) = result.as_deref() {
            let id = *asset;
            if !self.change(|timeline| timeline.add_media(result?)) {
                return 2;
            }
            self.cameras.reset();
            self.waves.cue(Some(id));
            self.notice = "Media relinked".into();
            eprintln!("Relinked asset {}", id.0);
            return 1;
        }
        let count = self.timeline.document().media_pool.len();
        if self.change(|timeline| timeline.add_media(result?)) {
            let mut video = false;
            let mut image = false;
            for asset in &self.timeline.document().media_pool[count..] {
                if asset.assumed_from.is_some() {
                    if asset.kind == kinewright_core::MediaKind::Image {
                        image = true;
                    } else {
                        video = true;
                    }
                }
            }
            self.notice = match (video, image) {
                (true, true) => "Assumed Rec.709 video and sRGB stills",
                (true, false) => "Assumed Rec.709 video",
                (false, true) => "Assumed sRGB stills",
                _ => "",
            }
            .into();
            if !self.notice.is_empty() {
                eprintln!("{}", self.notice);
            }
            eprintln!(
                "Imported media pool={}",
                self.timeline.document().media_pool.len()
            );
            1
        } else {
            2
        }
    }

    fn seek(&mut self, at: i64) {
        self.failed = false;
        let duration = self.active_document().duration.0;
        let at = at.clamp(0, duration);
        let frame = at.min((duration - 1).max(0));
        self.position = if self.source.is_some() { frame } else { at };
        if self.playing {
            self.media.pause();
            self.playing = false;
        }
        if duration == 0 {
            return;
        }
        self.media.seek(TimeCode(frame));
        self.media.request_frame(TimeCode(frame));
        if self.trace {
            eprintln!("Seek {frame}");
        }
    }

    fn play(&mut self) {
        if self.active_document().duration == TimeCode::ZERO {
            return;
        }
        if self.position >= self.active_document().duration.0 - 1 {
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
        for result in self.visuals.try_iter() {
            self.cameras.monitors.receive(&result);
            self.waves.receive(result);
        }
        let mut restart_audio = false;
        for event in self.events.try_iter() {
            match event {
                MediaEvent::StampedError(s, _) if !s.is_current(stamp) => (),
                MediaEvent::Error(MediaError::Backend(message))
                    if message == "audio output stream failed"
                        && (!self.playing
                            || self.media.position() >= self.active_document().duration) =>
                {
                    eprintln!("Audio output stream failed after playback stopped");
                }
                MediaEvent::Error(MediaError::Backend(message))
                    if message == "audio output stream failed"
                        && self
                            .last_audio_retry
                            .is_none_or(|t| t.elapsed().as_secs() >= 10) =>
                {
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
        if self.failed || self.active_document().duration == TimeCode::ZERO {
            self.frames.try_iter().for_each(drop);
            drop(self.display.as_ref().and_then(DisplaySession::reserve));
            return false;
        }
        if self.playing {
            let at = self.media.position().0;
            if !restart_audio
                && at < self.active_document().duration.0 - 1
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
        if self.playing && self.position >= self.active_document().duration.0 {
            if self.looping && !self.failed {
                self.play();
            } else {
                self.seek(self.active_document().duration.0);
            }
            return false;
        }
        if restart_audio && self.playing {
            self.last_audio_retry = Some(Instant::now());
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
    if let Some(mut p) = PLAYER.take() {
        if !p.timeline.dirty() {
            p.discard();
        }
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

query!(kw_duration, p, p.timeline.document().duration.0);
query!(kw_width, p, p.timeline.document().resolution.0);
query!(kw_height, p, p.timeline.document().resolution.1);
query!(kw_numerator, p, p.timeline.document().fps.numerator());
query!(kw_denominator, p, p.timeline.document().fps.denominator());
query!(kw_tracks, p, p.timeline.document().tracks.len());
query!(kw_clips, p, p.timeline.segments.len());
query!(kw_assets, p, p.timeline.document().media_pool.len());
query!(kw_markers, p, p.timeline.markers.len());
query!(kw_playing, p, p.playing);
query!(kw_looping, p, p.looping);
query!(kw_position, p, p.program_position());
query!(kw_cursor, p, p.position);
query!(kw_view_length, p, p.active_document().duration.0);
query!(kw_view_width, p, p.active_document().resolution.0);
query!(kw_view_height, p, p.active_document().resolution.1);
query!(kw_view_num, p, p.active_document().fps.numerator());
query!(kw_view_den, p, p.active_document().fps.denominator());
query!(kw_waveform_missing, p, p.waves.missing);
query!(kw_waveform_len, p, p.waves.source.len());

#[unsafe(no_mangle)]
pub extern "C" fn kw_amplitude(index: u64) -> u64 {
    with_player(|p| {
        p.waves
            .source
            .get(index as usize)
            .copied()
            .unwrap_or_default()
            .into()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_audio_view(first: u64, span: u64) -> u64 {
    with_player(|p| {
        let changed = p.waves.refresh(
            p.timeline.document(),
            p.source.as_ref().map(|s| &s.view.media_pool[0]),
            first,
            span,
            |asset, token| p.media.request_waveform(asset, token),
        );
        if changed && p.trace {
            let audible = p
                .waves
                .strips
                .iter()
                .filter(|strip| strip.bars.iter().any(|(peak, _)| *peak != 0))
                .count();
            eprintln!("Timeline clips with peaks={audible}");
        }
        changed
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_band(clip: u64, index: u64, part: u64) -> i64 {
    with_player(|p| {
        let strip = p.waves.strips.get(clip as usize)?;
        let i = index as usize;
        Some(match part {
            0 => strip.bars.len() as i64,
            1 => i64::from(strip.bars.get(i)?.0),
            2 => strip.bars.get(i)?.1,
            3 => strip.keys.get(i)?.0,
            4 => strip.keys.get(i)?.1,
            5 => i64::from(strip.editable && p.timeline.can_adjust()),
            _ => return None,
        })
    })
    .unwrap_or(-1)
}

query!(kw_error, p, p.failed);
query!(kw_update, p, p.update());
query!(kw_painted, p, p.painted);
query!(kw_selected, p, p.timeline.selected());
query!(kw_dirty, p, p.timeline.dirty());
query!(kw_can_undo, p, p.timeline.can_undo());
query!(kw_can_redo, p, p.timeline.can_redo());
query!(kw_slip_earlier, p, p.change(|t| t.slip(TimeCode(-1))));
query!(kw_slip_later, p, p.change(|t| t.slip(TimeCode(1))));
query!(kw_roll_earlier, p, p.change(|t| t.roll(TimeCode(-1))));
query!(kw_roll_later, p, p.change(|t| t.roll(TimeCode(1))));
query!(kw_delete, p, p.change(|t| t.delete(false)));
query!(kw_ripple_delete, p, p.change(|t| t.delete(true)));
query!(kw_copy_clips, p, p.attempt(Timeline::copy));
query!(kw_cut, p, p.change(Timeline::cut));
query!(kw_paste, p, {
    let at = TimeCode(p.program_position());
    let position = if clipboard::appends_at(p.timeline.document(), at) {
        Player::program_end
    } else {
        Player::program_position
    };
    p.change_at(position, |t| t.paste(at))
});
query!(kw_add_marker, p, {
    let at = p.playhead_frame();
    p.change(|t| t.add_marker(at))
});
query!(kw_remove_marker, p, {
    let at = p.playhead_frame();
    p.change(|t| t.remove_marker(at))
});
query!(kw_undo, p, p.change(|t| t.execute(Command::Undo)));
query!(kw_redo, p, p.change(|t| t.execute(Command::Redo)));

const INSPECTOR_FIELDS: [inspector::Field; 12] = {
    use inspector::Field::*;
    [
        X, Y, Scale, Rotation, Opacity, Left, Right, Top, Bottom, Gain, FadeIn, FadeOut,
    ]
};

fn field(index: u64) -> Option<inspector::Field> {
    INSPECTOR_FIELDS.get(index as usize).copied()
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_inspect(index: u64) -> i64 {
    with_player(|p| {
        let id = p.timeline.inspected()?;
        let doc = p.timeline.document();
        if let Some(field) = field(index) {
            return inspector::read(doc, id, field, p.playhead_frame());
        }
        if index == 15 {
            return Some(i64::from(
                doc.clip(id)?
                    .effects
                    .iter()
                    .any(|effect| effect.name == "corner_pin"),
            ));
        }
        inspector::framing(doc, id)?
            .get(index as usize - INSPECTOR_FIELDS.len())
            .copied()
    })
    .unwrap_or(i64::MIN)
}

const TIMINGS: [KeyframeInterpolation; 5] = [
    KeyframeInterpolation::Linear,
    KeyframeInterpolation::EaseIn,
    KeyframeInterpolation::EaseOut,
    KeyframeInterpolation::EaseInOut,
    KeyframeInterpolation::Hold,
];

const CUSTOM: u64 = 8;

fn timing_code(timing: KeyframeInterpolation) -> u64 {
    use KeyframeInterpolation::*;
    match timing {
        Linear => 2,
        EaseIn => 3,
        EaseOut => 4,
        EaseInOut => 5,
        Hold => 6,
        Bezier { x1, y1, x2, y2 } => CUSTOM + u64::from(u32::from_be_bytes([x1, y1, x2, y2])),
    }
}

fn interpolation(code: u64) -> Option<KeyframeInterpolation> {
    if code < CUSTOM {
        return TIMINGS.get(code.checked_sub(2)? as usize).copied();
    }
    let [x1, y1, x2, y2] = u32::try_from(code - CUSTOM).ok()?.to_be_bytes();
    Some(KeyframeInterpolation::Bezier { x1, y1, x2, y2 })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_segment(index: u64, at: u64, part: u64) -> i64 {
    with_player(|p| {
        let (start, end, timing) = inspector::segment(
            p.timeline.document(),
            p.timeline.inspected()?,
            field(index)?,
            TimeCode(at.try_into().ok()?),
        )?;
        match part {
            0 => Some(start.0),
            1 => Some(end.0),
            2 => Some(timing_code(timing) as i64),
            _ => None,
        }
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_progress(code: u64, time: u64) -> u64 {
    use kinewright_core::{CURVE_SCALE, ease_kernel};
    let Some(timing) = interpolation(code) else {
        return 0;
    };
    if time >= CURVE_SCALE as u64 {
        return CURVE_SCALE as u64;
    }
    ease_kernel(time as i64, timing) as u64
}

unsafe fn selected_frames(ptr: *const u64, len: u64) -> Option<Vec<TimeCode>> {
    let len = usize::try_from(len).ok()?;
    if ptr.is_null()
        || !ptr.is_aligned()
        || len == 0
        || len > isize::MAX as usize / size_of::<u64>()
    {
        return None;
    }
    unsafe { std::slice::from_raw_parts(ptr, len) }
        .iter()
        .map(|&at| i64::try_from(at).ok().map(TimeCode))
        .collect()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_retime(index: u64, from: u64, to: u64, ptr: *const u64, len: u64) -> u64 {
    with_player(|p| {
        let (Some(field), Ok(from), Ok(to)) =
            (field(index), i64::try_from(from), i64::try_from(to))
        else {
            return false;
        };
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let Some(frames) = (unsafe { selected_frames(ptr, len) }) else {
            return false;
        };
        if !frames.contains(&TimeCode(from)) {
            return false;
        }
        let ok = p.attempt(|t| t.move_keys(field, &frames, to - from));
        if ok && from != to {
            p.show_key_edit(to);
        }
        ok
    }) as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_copy_keys(index: u64, ptr: *const u64, len: u64) -> u64 {
    with_player(|p| {
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let (Some(field), Some(frames)) = (field(index), unsafe { selected_frames(ptr, len) })
        else {
            return false;
        };
        p.attempt(|t| t.copy_keys(field, &frames))
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_paste_keys(index: u64, at: u64) -> u64 {
    with_player(|p| {
        let (Some(field), Ok(at)) = (field(index), i64::try_from(at)) else {
            return false;
        };
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let ok = p.attempt(|t| t.paste_keys(field, TimeCode(at)));
        if ok {
            p.show_adjustment(p.timeline.document().clone());
        }
        ok
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_copied_offset(ordinal: u64) -> i64 {
    with_player(|p| p.timeline.copied_offset(ordinal as usize)).map_or(-1, |at| at.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_key_state(index: u64) -> i64 {
    with_player(|p| {
        let doc = p.timeline.document();
        let id = p.timeline.inspected()?;
        let field = field(index)?;
        let Some(lane) = inspector::keys(doc, id, field, p.playhead_frame()) else {
            let start = doc.clip(id)?.timeline_start;
            let lane = inspector::keys(doc, id, field, start)?;
            return Some(if lane.keys.is_empty() { -1 } else { -2 });
        };
        if lane.keys.is_empty() {
            return Some(0);
        }
        let Ok(i) = lane.keys.binary_search_by_key(&lane.at, |key| key.at) else {
            return Some(1);
        };
        Some(timing_code(lane.keys[i].interpolation) as i64)
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_key_frame(index: u64, ordinal: u64) -> i64 {
    with_player(|p| {
        inspector::key_frame(
            p.timeline.document(),
            p.timeline.inspected()?,
            field(index)?,
            ordinal as usize,
        )
        .map(|at| at.0)
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_edit_key(index: u64, frame: u64, mode: u64) -> u64 {
    with_player(|p| {
        p.waves.clear_preview();
        let Some(field) = field(index) else {
            return false;
        };
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let timing = if mode == 0 {
            None
        } else {
            let Some(timing) = interpolation(mode) else {
                return false;
            };
            Some(timing)
        };
        let Ok(frame) = i64::try_from(frame) else {
            return false;
        };
        let at = TimeCode(frame);
        let ok = p.attempt(|t| t.edit_key(field, at, timing));
        if ok && p.trace {
            eprintln!("Key {field:?} {} {timing:?}", at.0);
        }
        p.show_adjustment(p.timeline.document().clone());
        ok
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_preview_timing(index: u64, frame: u64, code: u64) -> i64 {
    with_player(|p| {
        let field = field(index)?;
        if p.source.is_some()
            || p.job.is_some()
            || (field != inspector::Field::Gain && !p.can_preview())
        {
            return None;
        }
        let clip = p.timeline.inspected()?;
        let doc = p
            .timeline
            .preview_timing(
                field,
                TimeCode(frame.try_into().ok()?),
                interpolation(code)?,
            )
            .ok()?;
        let value = inspector::read(&doc, clip, field, p.playhead_frame());
        if field == inspector::Field::Gain {
            p.waves
                .preview(clip, doc.clip(clip)?.audio_gain_curve.as_deref()?.clone());
        } else if value.is_some() {
            p.show_adjustment(doc);
        }
        value
    })
    .unwrap_or(i64::MIN)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_preview(index: u64, value: i64, y: i64) -> u64 {
    with_player(|p| {
        if !p.can_preview() {
            return false;
        }
        if let Some(field) = field(index)
            && let Ok(doc) = p.timeline.preview(field, value, y, p.playhead_frame())
        {
            p.show_adjustment(doc);
        }
        true
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_gain_at(frame: u64) -> i64 {
    with_player(|p| {
        inspector::read(
            p.timeline.document(),
            p.timeline.inspected()?,
            inspector::Field::Gain,
            TimeCode(frame.try_into().ok()?),
        )
    })
    .unwrap_or(i64::MIN)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_clear_gain_preview() {
    with_player(|p| p.waves.clear_preview());
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_gain_point(from: u64, to: u64, level: i64, commit: u64) -> u64 {
    with_player(|p| {
        p.waves.clear_preview();
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let Some(clip) = p.timeline.inspected() else {
            return false;
        };
        let (Ok(from), Ok(to)) = (i64::try_from(from), i64::try_from(to)) else {
            return false;
        };
        let curve = inspector::gain_point(
            p.timeline.document(),
            clip,
            TimeCode(from),
            TimeCode(to),
            level,
        );
        if commit == 0 {
            let Ok(curve) = curve else { return false };
            p.waves.preview(clip, curve);
            return true;
        }
        let ok = p.attempt(|t| t.set_envelope(curve?));
        if ok {
            p.show_key_edit(to);
        }
        ok
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_adjust(index: u64, value: i64, y: i64) -> u64 {
    with_player(|p| {
        let Some(field) = field(index) else {
            return false;
        };
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let at = p.playhead_frame();
        let ok = p.attempt(|t| t.adjust(field, value, y, at));
        if p.trace && ok {
            eprintln!("Adjusted {field:?} {value} {y}");
        }
        p.show_adjustment(p.timeline.document().clone());
        ok
    }) as u64
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_restore_clip() {
    with_player(|p| p.show_adjustment(p.timeline.document().clone()));
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_save(choose: u64) -> u64 {
    with_player(|p| p.save(choose != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_switch_project(new: u64) -> u64 {
    with_player(|p| p.switch_project(new != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_recover(choice: u64) -> u64 {
    with_player(|p| p.recover(choice))
}

query!(kw_discard, p, p.discard());

query!(kw_autosave, p, p.autosave());
query!(kw_recovery, p, p.has_recovery());
query!(kw_import, p, p.import());
query!(kw_importing, p, matches!(p.job, Some(Job::Import(_))));
query!(kw_export, p, p.export());
query!(
    kw_job_percent,
    p,
    match &p.job {
        Some(Job::Export(job)) => job.percent(),
        Some(Job::Track { job, .. }) => job.progress(),
        _ => 0,
    }
);
#[unsafe(no_mangle)]
unsafe extern "C" fn kw_poll_job(dst: *mut i64, len: u64) -> u64 {
    with_player(|p| {
        let marks = if len == 0 {
            &mut [][..]
        } else if !dst.is_null()
            && dst.is_aligned()
            && len as usize == p.timeline.document().media_pool.len()
        {
            unsafe { std::slice::from_raw_parts_mut(dst, len as usize) }
        } else {
            return 0;
        };
        p.poll_job(marks)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_cancel_job() {
    with_player(|p| {
        if let Some(job) = &p.job {
            job.cancel();
        }
    })
}

macro_rules! clip_edit {
    ($name:ident, $edit:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(frame: u64) -> u64 {
            let Ok(at) = i64::try_from(frame) else {
                return 0;
            };
            with_player(|p| {
                p.change_at(Player::program_position, |t| t.edit($edit, TimeCode(at))) as u64
            })
        }
    };
}

clip_edit!(kw_split_at, Edit::Split);
clip_edit!(kw_trim_in_at, Edit::TrimIn);
clip_edit!(kw_trim_out_at, Edit::TrimOut);
clip_edit!(kw_move_at, Edit::Move);

#[unsafe(no_mangle)]
pub extern "C" fn kw_toggle_clip(index: u64) {
    with_player(|p| p.timeline.toggle_selection(index));
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_select_all() {
    with_player(|p| p.timeline.select_all());
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_select(index: u64) {
    with_player(|p| p.timeline.select(index));
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_track_info(lane: u64, field: u64) -> u64 {
    with_player(|p| p.timeline.track_info(lane as usize, field))
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_track(lane: u64, action: u64) -> u64 {
    with_player(|p| match action {
        0 => p.attempt(|t| t.toggle_lock(lane as usize)),
        6 => p.change(|t| t.add_track(TrackKind::Video)),
        7 => p.change(|t| t.add_track(TrackKind::Audio)),
        _ => p.change(|t| t.edit_track(lane as usize, action)),
    } as u64)
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_audio(track: u64) -> u64 {
    with_player(|p| {
        p.timeline
            .document()
            .tracks
            .get(track as usize)
            .is_some_and(|t| t.kind == TrackKind::Audio) as u64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_marker(i: u64) -> u64 {
    with_player(|p| {
        p.timeline
            .markers
            .get(i as usize)
            .map_or(0, |at| at.0 as u64)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_clip(i: u64, field: u64) -> u64 {
    with_player(|p| {
        p.timeline
            .segments
            .get(i as usize)
            .map_or(0, |c| match field {
                0 => c.lane,
                1 => c.start,
                2 => c.duration,
                3 => c.group,
                4 => p.timeline.is_selected(i + 1) as u64,
                5 => c.transition,
                _ => 0,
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
        } else if index == p.timeline.segments.len() as u64 + 1 {
            &p.notice
        } else if index == p.timeline.segments.len() as u64 + 2 {
            let doc = p.timeline.document();
            doc.composite_name(doc.timeline_id()).unwrap_or("Timeline")
        } else {
            let Some(c) = p.timeline.segments.get((index - 1) as usize) else {
                return 0;
            };
            &c.name
        };
        unsafe { copy_text(text, dst, len) }
    })
}

unsafe fn copy_text(text: &str, dst: *mut u8, len: u64) -> u64 {
    if dst.is_null() {
        return 0;
    }
    let n = text.floor_char_boundary(text.len().min(len as usize));
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), dst, n) };
    n as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_asset_name(index: u64, dst: *mut u8, len: u64) -> u64 {
    with_player(|p| {
        let Some(asset) = p.timeline.document().media_pool.get(index as usize) else {
            return 0;
        };
        unsafe { copy_text(&asset.name, dst, len) }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_missing(index: u64) -> u64 {
    with_player(|p| {
        p.timeline
            .document()
            .media_pool
            .get(index as usize)
            .is_none_or(relink::missing) as u64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_relink(index: u64) -> u64 {
    with_player(|p| p.relink(index as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_asset_kind(index: u64) -> u64 {
    with_player(|p| {
        let Some(asset) = p.timeline.document().media_pool.get(index as usize) else {
            return 0;
        };
        match asset.kind {
            MediaKind::Video => 1,
            MediaKind::Audio => 2,
            MediaKind::AudioVideo => 3,
            MediaKind::Image => 4,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_cue(number: u64, at: u64) -> u64 {
    with_player(|p| match p.cue(number, at as i64) {
        Ok(()) => 1,
        Err(error) => {
            eprintln!("Preview refused: {error}");
            p.notice = error;
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_place(mode: u64, start: u64, end: u64, video: u64, audio: u64) -> u64 {
    with_player(|p| {
        let mode = match mode {
            0 => placement::Mode::Append,
            1 => placement::Mode::Insert,
            2 => placement::Mode::Overwrite,
            _ => return 0,
        };
        p.place(mode, start, end, video, audio) as u64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kw_append(index: u64) -> u64 {
    with_player(|p| {
        let doc = p.timeline.document();
        let Some(id) = doc.media_pool.get(index as usize).map(|asset| asset.id) else {
            p.notice = "Missing asset".into();
            return 0;
        };
        p.change_at(Player::after_placement, |timeline| timeline.append(id)) as u64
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

#[test]
fn timing_codes_match_the_core_including_crossed_handles_and_hold_endpoints() {
    for timing in TIMINGS.into_iter().chain([
        KeyframeInterpolation::Bezier {
            x1: 255,
            y1: 0,
            x2: 0,
            y2: 231,
        },
        KeyframeInterpolation::Bezier {
            x1: 255,
            y1: 255,
            x2: 255,
            y2: 255,
        },
    ]) {
        let code = timing_code(timing);
        assert_eq!(interpolation(code), Some(timing));
        assert_eq!(kw_progress(code, 1000000), 1000000);
    }
    assert_eq!(
        [2, 3, 4, 5, 6].map(|code| kw_progress(code, 250_000)),
        [250_000, 62_500, 437_500, 156_250, 0]
    );
    for code in [0, 1, 7, u64::MAX] {
        assert_eq!(interpolation(code), None);
        assert_eq!(kw_progress(code, 1_000_000), 0);
    }
}
