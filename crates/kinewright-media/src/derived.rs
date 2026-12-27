use std::{
    collections::BTreeMap,
    ops::Range,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::Arc,
};

use crossbeam_channel::unbounded;
use kinewright_core::{
    AssetBeats, AssetSceneChanges, AssetSilences, BeatMarker, BeatStatus, Document,
    ExportCancellation, FrameRounding, FrameTexture, MediaAsset, MediaError, MediaKind, Rational,
    SceneChange, SceneStatus, SilenceSpan, SilenceStatus, TimeCode, TimelineBeat,
    TimelineSceneChange, TimelineSilenceSpan, map_frames_with_rounding,
};
use serde::{Deserialize, Serialize};

use crate::{
    audio::{
        AudioDecoder,
        analysis_clock::{AnalysisClock, RecordingClock},
    },
    cache::FrameCache,
    decode::VideoDecoder,
    derived_cache::{
        CacheDirectory, CacheStats, ContentHashes, HashedFile, JobStates, JsonCache, cache_root,
        spawn_worker, stamped_name,
    },
};

pub(crate) mod projection;
use projection::{AudioProjection, ProjectedSpan};

const CACHE_VERSION: u32 = 1;
// Older audio entries have no recording timestamps. Leave the scene cache alone.
const AUDIO_CACHE_VERSION: u32 = 2;

// Publish timing and status under one authority and cancellation token.
type Timed<S> = (S, Option<Arc<RecordingClock>>);

pub(crate) fn cache_directory(data_dir: &Path) -> Result<CacheDirectory, MediaError> {
    cache_root(data_dir, "derived-analysis", CACHE_VERSION)
}

const ANALYSIS_SAMPLE_RATE: u32 = 48_000;
const SCENE_WINDOW_FRAMES: i64 = 32;
/// Speech-oriented silence threshold. -35 dBFS tracks perceived dialogue
/// onsets and offsets more closely than the previous -40 dBFS threshold.
pub const DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS: i32 = -3_500;
pub const DEFAULT_SILENCE_WINDOW_MILLISECONDS: u32 = 10;
pub const DEFAULT_MINIMUM_SILENCE_FRAMES: i64 = 6;
pub const DEFAULT_SCENE_PROXY_WIDTH: u32 = 320;
pub const DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS: u16 = 1_000;
pub const DEFAULT_BEAT_WINDOW_MILLISECONDS: u32 = 20;
pub const DEFAULT_BEAT_MINIMUM_INTERVAL_MILLISECONDS: u32 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SilenceDetectionConfig {
    pub threshold_dbfs_hundredths: i32,
    pub window_milliseconds: u32,
}

impl Default for SilenceDetectionConfig {
    fn default() -> Self {
        Self {
            threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
            window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneDetectionConfig {
    pub proxy_width: u32,
}

impl Default for SceneDetectionConfig {
    fn default() -> Self {
        Self {
            proxy_width: DEFAULT_SCENE_PROXY_WIDTH,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeatDetectionConfig {
    pub window_milliseconds: u32,
    pub minimum_interval_milliseconds: u32,
}

impl Default for BeatDetectionConfig {
    fn default() -> Self {
        Self {
            window_milliseconds: DEFAULT_BEAT_WINDOW_MILLISECONDS,
            minimum_interval_milliseconds: DEFAULT_BEAT_MINIMUM_INTERVAL_MILLISECONDS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DerivedAnalysisConfig {
    pub silence: SilenceDetectionConfig,
    pub scenes: SceneDetectionConfig,
    pub beats: BeatDetectionConfig,
}

pub(crate) struct DerivedAnalysisService {
    jobs: crate::worker::OwnedWorker<crate::locator::LocatorJob<Job>>,
    silence_states: JobStates<Timed<SilenceStatus>>,
    scene_states: JobStates<SceneStatus>,
    beat_states: JobStates<Timed<BeatStatus>>,
    config: DerivedAnalysisConfig,
    root: CacheDirectory,
}

impl Drop for DerivedAnalysisService {
    fn drop(&mut self) {
        self.silence_states.cancel_all(true);
        self.scene_states.cancel_all(true);
        self.beat_states.cancel_all(true);
    }
}

impl DerivedAnalysisService {
    pub(crate) fn new(data_dir: &Path, config: DerivedAnalysisConfig) -> Result<Self, MediaError> {
        let (jobs, jobs_rx) = unbounded();
        let silence_states = JobStates::new((SilenceStatus::Cancelled, None));
        let scene_states = JobStates::new(SceneStatus::Cancelled);
        let beat_states = JobStates::new((BeatStatus::Cancelled, None));
        let root = cache_directory(data_dir)?;
        let mut worker = DerivedAnalysisWorker::new(
            root.clone(),
            silence_states.clone(),
            scene_states.clone(),
            beat_states.clone(),
        );
        let jobs = spawn_worker(
            "kinewright-derived-analysis",
            "derived analysis",
            (jobs, jobs_rx),
            move |job| worker.handle_scoped(job),
        )?;
        Ok(Self {
            jobs,
            silence_states,
            scene_states,
            beat_states,
            config,
            root,
        })
    }

    #[cfg(test)]
    fn worker_for_test(&self) -> DerivedAnalysisWorker {
        DerivedAnalysisWorker::new(
            self.root.clone(),
            self.silence_states.clone(),
            self.scene_states.clone(),
            self.beat_states.clone(),
        )
    }

    pub(crate) fn request_silences(
        &self,
        asset: MediaAsset,
        grant: kinewright_core::LegacyMediaGrant,
    ) {
        let _authority = crate::locator::LocatorAuthority::enter(&grant);
        if !matches!(asset.kind, MediaKind::Audio | MediaKind::AudioVideo) {
            self.silence_states
                .register(&asset.path, (SilenceStatus::NoAudio, None));
            return;
        }
        let Some(cancellation) =
            self.silence_states
                .start(&asset.path, (SilenceStatus::Queued, None), |status| {
                    matches!(status.0, SilenceStatus::Ready(_) | SilenceStatus::NoAudio)
                })
        else {
            return;
        };
        let path = asset.path.clone();
        if self
            .jobs
            .send(crate::locator::LocatorJob::new(
                grant,
                Job::Silences(asset, self.config.silence, cancellation.clone()),
            ))
            .is_err()
        {
            self.silence_states.finish(
                &path,
                &cancellation,
                (
                    SilenceStatus::Failed("derived analysis worker stopped".to_owned()),
                    None,
                ),
            );
        }
    }

    pub(crate) fn request_scenes(
        &self,
        asset: MediaAsset,
        grant: kinewright_core::LegacyMediaGrant,
    ) {
        let _authority = crate::locator::LocatorAuthority::enter(&grant);
        if !matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo) {
            self.scene_states
                .register(&asset.path, SceneStatus::NoVideo);
            return;
        }
        let Some(cancellation) =
            self.scene_states
                .start(&asset.path, SceneStatus::Queued, |status| {
                    matches!(status, SceneStatus::Ready(_) | SceneStatus::NoVideo)
                })
        else {
            return;
        };
        let path = asset.path.clone();
        if self
            .jobs
            .send(crate::locator::LocatorJob::new(
                grant,
                Job::Scenes(asset, self.config.scenes, cancellation.clone()),
            ))
            .is_err()
        {
            self.scene_states.finish(
                &path,
                &cancellation,
                SceneStatus::Failed("derived analysis worker stopped".to_owned()),
            );
        }
    }

    pub(crate) fn silence_status(&self, path: &Path) -> SilenceStatus {
        self.silence_states
            .get_or(path, (SilenceStatus::NotRequested, None))
            .0
    }

    pub(crate) fn scene_status(&self, path: &Path) -> SceneStatus {
        self.scene_states.get_or(path, SceneStatus::NotRequested)
    }

    pub(crate) fn request_beats(
        &self,
        asset: MediaAsset,
        grant: kinewright_core::LegacyMediaGrant,
    ) {
        let _authority = crate::locator::LocatorAuthority::enter(&grant);
        if !matches!(asset.kind, MediaKind::Audio | MediaKind::AudioVideo) {
            self.beat_states
                .register(&asset.path, (BeatStatus::NoAudio, None));
            return;
        }
        let Some(cancellation) =
            self.beat_states
                .start(&asset.path, (BeatStatus::Queued, None), |status| {
                    matches!(status.0, BeatStatus::Ready(_) | BeatStatus::NoAudio)
                })
        else {
            return;
        };
        let path = asset.path.clone();
        if self
            .jobs
            .send(crate::locator::LocatorJob::new(
                grant,
                Job::Beats(asset, self.config.beats, cancellation.clone()),
            ))
            .is_err()
        {
            self.beat_states.finish(
                &path,
                &cancellation,
                (
                    BeatStatus::Failed("derived analysis worker stopped".to_owned()),
                    None,
                ),
            );
        }
    }

    pub(crate) fn beat_status(&self, path: &Path) -> BeatStatus {
        self.beat_states
            .get_or(path, (BeatStatus::NotRequested, None))
            .0
    }

    pub(crate) fn cache_stats(&self) -> Result<CacheStats, MediaError> {
        self.root.inventory()
    }

    pub(crate) fn clear_cache(&self) -> Result<CacheStats, MediaError> {
        crate::audio::packet_index::forget();
        self.root.clear()
    }

    pub(crate) fn retire(&self, authority: kinewright_core::LegacyMediaIdentity) {
        self.silence_states.retire(authority);
        self.scene_states.retire(authority);
        self.beat_states.retire(authority);
    }

    pub(crate) fn cancel_all(&self) {
        self.silence_states.cancel_all(false);
        self.scene_states.cancel_all(false);
        self.beat_states.cancel_all(false);
    }

    pub(crate) fn cancel(&self, path: &Path, kind: kinewright_core::AnalysisKind) -> bool {
        match kind {
            kinewright_core::AnalysisKind::Transcript => false,
            kinewright_core::AnalysisKind::Silence => self.silence_states.cancel(path),
            kinewright_core::AnalysisKind::Scene => self.scene_states.cancel(path),
            kinewright_core::AnalysisKind::Beat => self.beat_states.cancel(path),
        }
    }

    pub(crate) fn timeline_silences(
        &self,
        document: &Document,
        range: Option<Range<TimeCode>>,
        minimum_source_frames: TimeCode,
    ) -> Result<Vec<TimelineSilenceSpan>, MediaError> {
        map_timeline_silences(document, range, minimum_source_frames, |asset| {
            match self
                .silence_states
                .get_or(&asset.path, (SilenceStatus::NotRequested, None))
            {
                (SilenceStatus::Ready(silences), clock) => Some((silences, clock)),
                _ => None,
            }
        })
    }

    pub(crate) fn timeline_scenes(
        &self,
        document: &Document,
        range: Option<Range<TimeCode>>,
        minimum_confidence_basis_points: u16,
    ) -> Result<Vec<TimelineSceneChange>, MediaError> {
        map_timeline_scene_changes(document, range, minimum_confidence_basis_points, |asset| {
            match self.scene_status(&asset.path) {
                SceneStatus::Ready(scenes) => Some(scenes),
                _ => None,
            }
        })
    }

    pub(crate) fn timeline_beats(
        &self,
        document: &Document,
        range: Option<Range<TimeCode>>,
        minimum_strength_basis_points: u16,
    ) -> Result<Vec<TimelineBeat>, MediaError> {
        map_timeline_beats(
            document,
            range,
            minimum_strength_basis_points,
            |asset| match self
                .beat_states
                .get_or(&asset.path, (BeatStatus::NotRequested, None))
            {
                (BeatStatus::Ready(beats), clock) => Some((beats, clock)),
                _ => None,
            },
        )
    }
}

enum Job {
    Silences(MediaAsset, SilenceDetectionConfig, ExportCancellation),
    Scenes(MediaAsset, SceneDetectionConfig, ExportCancellation),
    Beats(MediaAsset, BeatDetectionConfig, ExportCancellation),
}

struct DerivedAnalysisWorker {
    root: CacheDirectory,
    silence_states: JobStates<Timed<SilenceStatus>>,
    scene_states: JobStates<SceneStatus>,
    beat_states: JobStates<Timed<BeatStatus>>,
    hashes: ContentHashes,
}

impl DerivedAnalysisWorker {
    fn new(
        root: CacheDirectory,
        silence_states: JobStates<Timed<SilenceStatus>>,
        scene_states: JobStates<SceneStatus>,
        beat_states: JobStates<Timed<BeatStatus>>,
    ) -> Self {
        Self {
            root,
            silence_states,
            scene_states,
            beat_states,
            hashes: ContentHashes::default(),
        }
    }

    fn handle_scoped(&mut self, job: crate::locator::LocatorJob<Job>) -> bool {
        job.run(self, Self::handle, |worker, job, error| {
            match job {
                Job::Silences(asset, _, token) => worker.silence_states.refuse_admission(
                    &asset.path,
                    &token,
                    (SilenceStatus::Failed(error.to_string()), None),
                ),
                Job::Scenes(asset, _, token) => worker.scene_states.refuse_admission(
                    &asset.path,
                    &token,
                    SceneStatus::Failed(error.to_string()),
                ),
                Job::Beats(asset, _, token) => worker.beat_states.refuse_admission(
                    &asset.path,
                    &token,
                    (BeatStatus::Failed(error.to_string()), None),
                ),
            }
            true
        })
    }

    fn handle(&mut self, job: Job) -> bool {
        match job {
            Job::Silences(asset, config, cancellation) => {
                let status = self
                    .analyze_silences(&asset, config, &cancellation)
                    .unwrap_or_else(|error| (SilenceStatus::Failed(error.to_string()), None));
                self.silence_states
                    .finish(&asset.path, &cancellation, status);
            }
            Job::Scenes(asset, config, cancellation) => {
                let status = self
                    .analyze_scenes(&asset, config, &cancellation)
                    .unwrap_or_else(|error| SceneStatus::Failed(error.to_string()));
                self.scene_states.finish(&asset.path, &cancellation, status);
            }
            Job::Beats(asset, config, cancellation) => {
                let status = self
                    .analyze_beats(&asset, config, &cancellation)
                    .unwrap_or_else(|error| (BeatStatus::Failed(error.to_string()), None));
                self.beat_states.finish(&asset.path, &cancellation, status);
            }
        }
        true
    }

    fn analyze_silences(
        &mut self,
        asset: &MediaAsset,
        config: SilenceDetectionConfig,
        cancellation: &ExportCancellation,
    ) -> Result<Timed<SilenceStatus>, MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.silence_states
            .progress(&asset.path, cancellation, (SilenceStatus::Hashing, None));
        let hash = self.content_hash(&asset.path)?;
        check_cancelled(cancellation)?;
        let store = SilenceStore::new(self.root.child("silences")?, config);
        if let Some((mut cached, clock)) = store.load(&hash.sha256, asset.fps, asset.duration)? {
            check_cancelled(cancellation)?;
            cached.asset = asset.id;
            return Ok((SilenceStatus::Ready(Arc::new(cached)), clock.map(Arc::new)));
        }
        self.silence_states
            .progress(&asset.path, cancellation, (SilenceStatus::Analyzing, None));
        let (windows, clock) = decode_energy_windows(
            &asset.path,
            &hash,
            asset.fps,
            asset.duration,
            config.window_milliseconds,
            cancellation,
        )?;
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let spans = detect_silences(
            &windows,
            ANALYSIS_SAMPLE_RATE,
            asset.fps,
            asset.duration,
            config,
            TimeCode(1),
        )?;
        let result = AssetSilences {
            asset: asset.id,
            content_sha256: hash.sha256,
            source_fps: asset.fps,
            source_frames: asset.duration,
            threshold_dbfs_hundredths: config.threshold_dbfs_hundredths,
            window_milliseconds: config.window_milliseconds,
            spans,
        };
        check_cancelled(cancellation)?;
        store.save(&result, clock.as_ref())?;
        check_cancelled(cancellation)?;
        Ok((SilenceStatus::Ready(Arc::new(result)), clock.map(Arc::new)))
    }

    fn analyze_scenes(
        &mut self,
        asset: &MediaAsset,
        config: SceneDetectionConfig,
        cancellation: &ExportCancellation,
    ) -> Result<SceneStatus, MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.scene_states
            .progress(&asset.path, cancellation, SceneStatus::Hashing);
        let hash = self.content_hash(&asset.path)?.sha256;
        check_cancelled(cancellation)?;
        let store = SceneStore::new(self.root.child("scenes")?, config);
        if let Some(mut cached) = store.load(&hash, asset.fps, asset.duration)? {
            check_cancelled(cancellation)?;
            cached.asset = asset.id;
            return Ok(SceneStatus::Ready(Arc::new(cached)));
        }
        self.scene_states
            .progress(&asset.path, cancellation, SceneStatus::Analyzing);
        let changes =
            detect_scene_changes(&asset.path, asset.fps, asset.duration, config, cancellation)?;
        let result = AssetSceneChanges {
            asset: asset.id,
            content_sha256: hash,
            source_fps: asset.fps,
            source_frames: asset.duration,
            proxy_width: config.proxy_width,
            changes,
        };
        check_cancelled(cancellation)?;
        store.save(&result)?;
        check_cancelled(cancellation)?;
        Ok(SceneStatus::Ready(Arc::new(result)))
    }

    fn analyze_beats(
        &mut self,
        asset: &MediaAsset,
        config: BeatDetectionConfig,
        cancellation: &ExportCancellation,
    ) -> Result<Timed<BeatStatus>, MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.beat_states
            .progress(&asset.path, cancellation, (BeatStatus::Hashing, None));
        let hash = self.content_hash(&asset.path)?;
        check_cancelled(cancellation)?;
        let store = BeatStore::new(self.root.child("beats")?, config);
        if let Some((mut cached, clock)) = store.load(&hash.sha256, asset.fps, asset.duration)? {
            check_cancelled(cancellation)?;
            cached.asset = asset.id;
            return Ok((BeatStatus::Ready(Arc::new(cached)), clock.map(Arc::new)));
        }
        self.beat_states.progress(
            &asset.path,
            cancellation,
            (
                BeatStatus::Analyzing {
                    progress_percent: Some(0),
                },
                None,
            ),
        );
        let (windows, clock) = decode_energy_windows(
            &asset.path,
            &hash,
            asset.fps,
            asset.duration,
            config.window_milliseconds,
            cancellation,
        )?;
        check_cancelled(cancellation)?;
        self.beat_states.progress(
            &asset.path,
            cancellation,
            (
                BeatStatus::Analyzing {
                    progress_percent: Some(75),
                },
                None,
            ),
        );
        let (beats, estimated_bpm_milli) = detect_beats(
            &windows,
            ANALYSIS_SAMPLE_RATE,
            asset.fps,
            asset.duration,
            config,
            cancellation,
        )?;
        let result = AssetBeats {
            asset: asset.id,
            content_sha256: hash.sha256,
            source_fps: asset.fps,
            source_frames: asset.duration,
            estimated_bpm_milli,
            beats,
        };
        check_cancelled(cancellation)?;
        store.save(&result, clock.as_ref())?;
        check_cancelled(cancellation)?;
        Ok((BeatStatus::Ready(Arc::new(result)), clock.map(Arc::new)))
    }

    fn content_hash(&mut self, path: &Path) -> Result<HashedFile, MediaError> {
        self.hashes.get(path)
    }
}

fn check_cancelled(cancellation: &ExportCancellation) -> Result<(), MediaError> {
    if cancellation.is_cancelled() {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

struct EnergyWindows {
    rms: Vec<f64>,
    width: usize,
    samples: usize,
    square_sum: f64,
}

impl EnergyWindows {
    fn new(sample_rate: u32, milliseconds: u32) -> Self {
        let width = u64::from(sample_rate) * u64::from(milliseconds);
        Self {
            rms: Vec::new(),
            width: usize::try_from(width.div_ceil(1000))
                .unwrap_or(usize::MAX)
                .max(1),
            samples: 0,
            square_sum: 0.0,
        }
    }

    fn extend(&mut self, mut chunk: &[f32]) {
        while !chunk.is_empty() {
            let take = chunk.len().min(self.width - self.samples % self.width);
            for &sample in &chunk[..take] {
                self.square_sum += f64::from(sample) * f64::from(sample);
            }
            self.samples += take;
            chunk = &chunk[take..];
            if self.samples.is_multiple_of(self.width) {
                self.flush(self.width);
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn flush(&mut self, count: usize) {
        self.rms.push((self.square_sum / count as f64).sqrt());
        self.square_sum = 0.0;
    }

    fn finish(mut self, expected: usize) -> Self {
        // decode_audio_range pads a short source to the declared asset duration.
        // Pad the last data window before emitting the remaining all-zero windows.
        let partial = self.samples % self.width;
        if partial != 0 {
            self.flush(self.width.min(expected - self.samples + partial));
        }
        self.rms.resize(expected.div_ceil(self.width), 0.0);
        self.samples = expected;
        self
    }
}

fn decode_energy_windows(
    path: &Path,
    content: &HashedFile,
    fps: Rational,
    duration: TimeCode,
    milliseconds: u32,
    cancellation: &ExportCancellation,
) -> Result<(EnergyWindows, Option<RecordingClock>), MediaError> {
    check_cancelled(cancellation)?;
    if milliseconds == 0 {
        return Err(MediaError::Backend(
            "analysis window must be positive".into(),
        ));
    }
    let end = crate::clock::frame_to_samples(duration, ANALYSIS_SAMPLE_RATE, fps);
    let expected = usize::try_from(end).map_err(crate::decode::backend)?;
    // Open the decoder on the exact file whose generation we checked. A
    // path can be replaced temporarily while its packets are being read.
    crate::locator::before_file_open()?;
    let (file, _) = crate::sha256::open_regular_file(path)?;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let generation = stamped_name(&pinned);
    let changed = || MediaError::Backend("Recording changed during sound analysis".into());
    if generation
        .as_ref()
        .is_some_and(|stamp| !content.was_named(stamp))
    {
        return Err(changed());
    }
    let mut decoder = AudioDecoder::open_counting(
        &pinned,
        content,
        ANALYSIS_SAMPLE_RATE,
        end,
        Some(cancellation),
    )?;
    let mut windows = EnergyWindows::new(ANALYSIS_SAMPLE_RATE, milliseconds);
    windows
        .rms
        .try_reserve_exact(expected.div_ceil(windows.width))
        .map_err(crate::decode::backend)?;
    let mut clock = AnalysisClock::new(&decoder, None);
    while let Some(chunk) = clock.next_chunk(&mut decoder, None)? {
        check_cancelled(cancellation)?;
        windows.extend(&chunk[..chunk.len().min(expected - windows.samples)]);
    }
    decoder.finish_packets(|| check_cancelled(cancellation))?;
    check_cancelled(cancellation)?;
    if generation != stamped_name(&pinned) || generation != stamped_name(path) {
        return Err(changed());
    }
    let clock = generation.and_then(|_| clock.finish(windows.samples as u64));
    Ok((windows.finish(expected), clock))
}

fn detect_silences(
    windows: &EnergyWindows,
    sample_rate: u32,
    source_fps: Rational,
    source_frames: TimeCode,
    config: SilenceDetectionConfig,
    minimum_source_frames: TimeCode,
) -> Result<Vec<SilenceSpan>, MediaError> {
    if config.window_milliseconds == 0 {
        return Err(MediaError::Backend(
            "silence analysis window must be positive".to_owned(),
        ));
    }
    let threshold = 10.0_f64.powf(f64::from(config.threshold_dbfs_hundredths) / 2_000.0);
    let mut spans = Vec::new();
    let mut silent_start = None;
    let sample_fps =
        Rational::new(sample_rate, 1).map_err(|error| MediaError::Backend(error.to_string()))?;
    for (window_index, &rms) in windows.rms.iter().enumerate() {
        let start_sample = window_index.saturating_mul(windows.width);
        if rms <= threshold {
            silent_start.get_or_insert(start_sample);
        } else if let Some(start) = silent_start.take() {
            push_silence_span(
                &mut spans,
                start,
                start_sample,
                sample_fps,
                source_fps,
                source_frames,
                minimum_source_frames,
            )?;
        }
    }
    if let Some(start) = silent_start {
        push_silence_span(
            &mut spans,
            start,
            windows.samples,
            sample_fps,
            source_fps,
            source_frames,
            minimum_source_frames,
        )?;
    }
    Ok(spans)
}

#[allow(clippy::too_many_arguments)]
fn push_silence_span(
    spans: &mut Vec<SilenceSpan>,
    start_sample: usize,
    end_sample: usize,
    sample_fps: Rational,
    source_fps: Rational,
    source_frames: TimeCode,
    minimum_source_frames: TimeCode,
) -> Result<(), MediaError> {
    let start_sample = TimeCode(i64::try_from(start_sample).unwrap_or(i64::MAX));
    let end_sample = TimeCode(i64::try_from(end_sample).unwrap_or(i64::MAX));
    let start =
        map_frames_with_rounding(start_sample, sample_fps, source_fps, FrameRounding::Floor)
            .map_err(|error| MediaError::Backend(error.to_string()))?;
    let end = map_frames_with_rounding(end_sample, sample_fps, source_fps, FrameRounding::Ceil)
        .map_err(|error| MediaError::Backend(error.to_string()))?;
    let start = TimeCode(start.0.clamp(0, source_frames.0));
    let end = TimeCode(end.0.clamp(start.0, source_frames.0));
    if end.0.saturating_sub(start.0) >= minimum_source_frames.0.max(1) {
        spans.push(SilenceSpan {
            source_start: start,
            source_end: end,
        });
    }
    Ok(())
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
fn detect_beats(
    windows: &EnergyWindows,
    sample_rate: u32,
    source_fps: Rational,
    source_frames: TimeCode,
    config: BeatDetectionConfig,
    cancellation: &ExportCancellation,
) -> Result<(Vec<BeatMarker>, u32), MediaError> {
    const BASELINE_WINDOWS: usize = 8;
    if config.window_milliseconds == 0 || config.minimum_interval_milliseconds == 0 {
        return Err(MediaError::Backend(
            "beat analysis windows and minimum interval must be positive".to_owned(),
        ));
    }
    check_cancelled(cancellation)?;
    let energies = &windows.rms;
    let window_samples = windows.width;
    if energies.len() < 3 {
        return Ok((Vec::new(), 0));
    }

    let novelty = energies
        .iter()
        .enumerate()
        .map(|(index, energy)| {
            let start = index.saturating_sub(BASELINE_WINDOWS);
            let history = &energies[start..index];
            let baseline = if history.is_empty() {
                0.0
            } else {
                history.iter().sum::<f64>() / history.len() as f64
            };
            (energy - baseline).max(0.0)
        })
        .collect::<Vec<_>>();
    let maximum = novelty.iter().copied().fold(0.0_f64, f64::max);
    if maximum <= f64::EPSILON {
        return Ok((Vec::new(), 0));
    }
    let threshold = (maximum * 0.12).max(0.002);
    let minimum_windows = usize::try_from(
        u64::from(config.minimum_interval_milliseconds)
            .div_ceil(u64::from(config.window_milliseconds)),
    )
    .unwrap_or(usize::MAX)
    .max(1);
    let mut selected: Vec<usize> = Vec::new();
    for index in 1..novelty.len().saturating_sub(1) {
        let strength = novelty[index];
        if strength < threshold || strength < novelty[index - 1] || strength < novelty[index + 1] {
            continue;
        }
        if let Some(previous) = selected.last_mut()
            && index.saturating_sub(*previous) < minimum_windows
        {
            if strength > novelty[*previous] {
                *previous = index;
            }
            continue;
        }
        selected.push(index);
    }

    let sample_fps =
        Rational::new(sample_rate, 1).map_err(|error| MediaError::Backend(error.to_string()))?;
    let mut beats: Vec<BeatMarker> = Vec::with_capacity(selected.len());
    for window_index in &selected {
        let center_sample = window_index
            .saturating_mul(window_samples)
            .saturating_add(window_samples / 2);
        let source_frame = map_frames_with_rounding(
            TimeCode(i64::try_from(center_sample).unwrap_or(i64::MAX)),
            sample_fps,
            source_fps,
            FrameRounding::Nearest,
        )
        .map_err(|error| MediaError::Backend(error.to_string()))?;
        let source_frame = TimeCode(source_frame.0.clamp(0, source_frames.0.saturating_sub(1)));
        let strength_basis_points =
            u16::try_from(((novelty[*window_index] / maximum) * 10_000.0).round() as u64)
                .unwrap_or(10_000)
                .min(10_000);
        if let Some(previous) = beats.last_mut()
            && previous.source_frame == source_frame
        {
            previous.strength_basis_points =
                previous.strength_basis_points.max(strength_basis_points);
            continue;
        }
        beats.push(BeatMarker {
            source_frame,
            strength_basis_points,
        });
    }
    Ok((
        beats,
        estimate_tempo_milli(&selected, window_samples, sample_rate),
    ))
}

fn estimate_tempo_milli(selected: &[usize], window_samples: usize, sample_rate: u32) -> u32 {
    let mut intervals = selected
        .windows(2)
        .filter_map(|pair| pair[1].checked_sub(pair[0]))
        .map(|windows| windows.saturating_mul(window_samples))
        .filter(|samples| *samples > 0)
        .collect::<Vec<_>>();
    if intervals.is_empty() {
        return 0;
    }
    intervals.sort_unstable();
    let median = intervals[intervals.len() / 2];
    let numerator = u64::from(sample_rate).saturating_mul(60_000);
    let mut bpm_milli = numerator.saturating_div(u64::try_from(median).unwrap_or(u64::MAX));
    while bpm_milli > 0 && bpm_milli < 40_000 {
        bpm_milli = bpm_milli.saturating_mul(2);
    }
    while bpm_milli > 240_000 {
        bpm_milli = bpm_milli.saturating_div(2);
    }
    u32::try_from(bpm_milli).unwrap_or(u32::MAX)
}

fn detect_scene_changes(
    path: &Path,
    fps: Rational,
    duration: TimeCode,
    config: SceneDetectionConfig,
    cancellation: &ExportCancellation,
) -> Result<Vec<SceneChange>, MediaError> {
    let proxy_width = config.proxy_width.clamp(32, 512);
    let mut decoder = VideoDecoder::open_scaled(path, fps, Some(proxy_width))?;
    let mut cache: FrameCache<FrameTexture> =
        FrameCache::new(usize::try_from(SCENE_WINDOW_FRAMES + 1).unwrap_or(33));
    let mut previous_pixels: Option<Arc<Vec<u8>>> = None;
    let mut previous_difference: Option<f64> = None;
    let mut changes = Vec::new();
    let mut start = 0_i64;
    while start < duration.0 {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let end = start
            .saturating_add(SCENE_WINDOW_FRAMES - 1)
            .min(duration.0.saturating_sub(1));
        if start == 0 {
            decoder.decode_window(TimeCode(start), TimeCode(end), &mut cache)?;
        } else {
            decoder.decode_window_sequential(TimeCode(start), TimeCode(end), &mut cache)?;
        }
        for frame_index in start..=end {
            if cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            let frame = cache
                .frame_at_or_before(TimeCode(frame_index))
                .ok_or_else(|| {
                    MediaError::Backend(format!(
                        "scene analysis did not decode source frame {frame_index}"
                    ))
                })?;
            if let Some(previous) = previous_pixels.as_deref() {
                let difference = frame_difference(previous, &frame.rgba);
                if let Some(previous_difference) = previous_difference {
                    let confidence = difference
                        .min((difference - previous_difference).abs())
                        .clamp(0.0, 1.0);
                    let basis_points = confidence_basis_points(confidence);
                    if basis_points > 0 {
                        changes.push(SceneChange {
                            source_frame: TimeCode(frame_index),
                            confidence_basis_points: basis_points,
                        });
                    }
                }
                previous_difference = Some(difference);
            }
            previous_pixels = Some(Arc::clone(&frame.rgba));
        }
        start = end.saturating_add(1);
    }
    Ok(changes)
}

// Aggregate pixel counts are intentionally normalized in f64 for scene scoring.
#[allow(clippy::cast_precision_loss)]
fn frame_difference(previous: &[u8], current: &[u8]) -> f64 {
    let pixel_count = previous.len().min(current.len()) / 4;
    if pixel_count == 0 {
        return 0.0;
    }
    let mut previous_histogram = [0_u64; 64];
    let mut current_histogram = [0_u64; 64];
    let mut sad = 0_u64;
    for (before, after) in previous
        .as_chunks::<4>()
        .0
        .iter()
        .zip(current.as_chunks::<4>().0.iter())
        .take(pixel_count)
    {
        let before_luma =
            (u32::from(before[0]) * 77 + u32::from(before[1]) * 150 + u32::from(before[2]) * 29)
                >> 8;
        let after_luma =
            (u32::from(after[0]) * 77 + u32::from(after[1]) * 150 + u32::from(after[2]) * 29) >> 8;
        sad = sad.saturating_add(u64::from(before_luma.abs_diff(after_luma)));
        previous_histogram[usize::try_from(before_luma >> 2).unwrap_or(63).min(63)] += 1;
        current_histogram[usize::try_from(after_luma >> 2).unwrap_or(63).min(63)] += 1;
    }
    let normalized_sad = sad as f64 / (pixel_count as f64 * 255.0);
    let histogram_l1 = previous_histogram
        .iter()
        .zip(current_histogram)
        .map(|(before, after)| before.abs_diff(after))
        .sum::<u64>() as f64
        / (pixel_count as f64 * 2.0);
    histogram_l1.max(normalized_sad * 1.5).clamp(0.0, 1.0)
}

// Confidence is clamped to 0..=1 before this rounded conversion to basis points.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn confidence_basis_points(confidence: f64) -> u16 {
    (confidence * 10_000.0).round() as u16
}

pub(crate) fn map_timeline_silences<F>(
    document: &Document,
    range: Option<Range<TimeCode>>,
    minimum_source_frames: TimeCode,
    mut silences_for: F,
) -> Result<Vec<TimelineSilenceSpan>, MediaError>
where
    F: FnMut(&MediaAsset) -> Option<Timed<Arc<AssetSilences>>>,
{
    let requested = validated_range(document, range, "timeline silence")?;
    let minimum = minimum_source_frames.0.max(1);
    let mut analyses = BTreeMap::new();
    let mut mapped = Vec::new();
    for track in &document.tracks {
        for clip in &track.clips {
            let Some(projection) = AudioProjection::new(document, clip)? else {
                continue;
            };
            let asset = projection.asset;
            let cached_silences = analyses
                .entry(asset.id)
                .or_insert_with(|| silences_for(asset));
            let Some((silences, clock)) = cached_silences else {
                continue;
            };
            if !projection.overlaps(&requested) {
                continue;
            }
            let mut add = |ProjectedSpan { source, project }: ProjectedSpan| {
                if source.end.0.saturating_sub(source.start.0) < minimum {
                    return;
                }
                mapped.push(TimelineSilenceSpan {
                    asset: asset.id,
                    track: track.id,
                    clip: clip.id,
                    source_start: source.start,
                    source_end: source.end,
                    project_start: project.start,
                    project_end: project.end,
                });
            };
            if clip.sample_audio().is_some() {
                let timing = clock.as_deref().ok_or_else(missing_timing)?;
                projection.recorded_silences(timing, &silences.spans, &requested, add);
            } else {
                for span in &silences.spans {
                    if let Some(span) =
                        projection.span(&(span.source_start..span.source_end), &requested)?
                    {
                        add(span);
                    }
                }
            }
        }
    }
    mapped.sort_by_key(|span| (span.project_start, span.track, span.clip, span.source_start));
    Ok(mapped)
}

pub(crate) fn map_timeline_scene_changes<F>(
    document: &Document,
    range: Option<Range<TimeCode>>,
    minimum_confidence_basis_points: u16,
    mut scenes_for: F,
) -> Result<Vec<TimelineSceneChange>, MediaError>
where
    F: FnMut(&MediaAsset) -> Option<Arc<AssetSceneChanges>>,
{
    let requested = validated_range(document, range, "timeline scene")?;
    let mut analyses = BTreeMap::new();
    let mut mapped = Vec::new();
    for track in &document.tracks {
        for clip in &track.clips {
            if !clip.content.is_media() {
                continue;
            }
            if !clip.plays_in_real_time() {
                continue;
            }
            let Some(asset) = document.asset(clip.asset) else {
                continue;
            };
            // MO1 R8: stills carry no transcript, silence, or scenes — skipped
            // like M23's speeded clips, not mapped.
            if asset.kind == MediaKind::Image {
                continue;
            }
            let cached_scenes = analyses
                .entry(asset.id)
                .or_insert_with(|| scenes_for(asset));
            let Some(scenes) = cached_scenes else {
                continue;
            };
            for change in &scenes.changes {
                if change.confidence_basis_points < minimum_confidence_basis_points
                    || change.source_frame < clip.source_range.start
                    || change.source_frame >= clip.source_range.end
                {
                    continue;
                }
                let offset = change
                    .source_frame
                    .checked_sub(clip.source_range.start)
                    .ok_or_else(|| MediaError::Backend("source position underflowed".to_owned()))?;
                let project_frame = clip
                    .timeline_start
                    .checked_add(
                        map_frames_with_rounding(
                            offset,
                            asset.fps,
                            document.fps,
                            FrameRounding::Nearest,
                        )
                        .map_err(|error| MediaError::Backend(error.to_string()))?,
                    )
                    .ok_or_else(|| {
                        MediaError::Backend("timeline position overflowed".to_owned())
                    })?;
                if project_frame < requested.start || project_frame >= requested.end {
                    continue;
                }
                mapped.push(TimelineSceneChange {
                    asset: asset.id,
                    track: track.id,
                    clip: clip.id,
                    source_frame: change.source_frame,
                    project_frame,
                    confidence_basis_points: change.confidence_basis_points,
                });
            }
        }
    }
    mapped.sort_by_key(|change| {
        (
            change.project_frame,
            change.track,
            change.clip,
            change.source_frame,
        )
    });
    Ok(mapped)
}

pub(crate) fn map_timeline_beats<F>(
    document: &Document,
    range: Option<Range<TimeCode>>,
    minimum_strength_basis_points: u16,
    mut beats_for: F,
) -> Result<Vec<TimelineBeat>, MediaError>
where
    F: FnMut(&MediaAsset) -> Option<Timed<Arc<AssetBeats>>>,
{
    let requested = validated_range(document, range, "timeline beat")?;
    let mut analyses = BTreeMap::new();
    let mut mapped = Vec::new();
    for track in &document.tracks {
        for clip in &track.clips {
            let Some(projection) = AudioProjection::new(document, clip)? else {
                continue;
            };
            let asset = projection.asset;
            let cached_beats = analyses.entry(asset.id).or_insert_with(|| beats_for(asset));
            let Some((beats, clock)) = cached_beats else {
                continue;
            };
            for beat in &beats.beats {
                if beat.strength_basis_points < minimum_strength_basis_points {
                    continue;
                }
                let (source_frame, project_frame) = if clip.sample_audio().is_some() {
                    let timing = clock.as_deref().ok_or_else(missing_timing)?;
                    let at = crate::clock::frame_to_samples(
                        beat.source_frame,
                        ANALYSIS_SAMPLE_RATE,
                        asset.fps,
                    );
                    let Some(span) =
                        projection.recorded(timing, at..at.saturating_add(1), &requested)
                    else {
                        continue;
                    };
                    (span.source.start, span.project.start)
                } else {
                    let Some(frame) = projection.beat(beat.source_frame)? else {
                        continue;
                    };
                    (beat.source_frame, frame)
                };
                if project_frame < requested.start || project_frame >= requested.end {
                    continue;
                }
                mapped.push(TimelineBeat {
                    asset: asset.id,
                    track: track.id,
                    clip: clip.id,
                    source_frame,
                    project_frame,
                    strength_basis_points: beat.strength_basis_points,
                    estimated_bpm_milli: beats.estimated_bpm_milli,
                });
            }
        }
    }
    mapped.sort_by_key(|beat| (beat.project_frame, beat.track, beat.clip, beat.source_frame));
    Ok(mapped)
}

fn missing_timing() -> MediaError {
    MediaError::Backend("Recording analysis timing is unavailable".into())
}

fn validated_range(
    document: &Document,
    range: Option<Range<TimeCode>>,
    label: &str,
) -> Result<Range<TimeCode>, MediaError> {
    let requested = range.unwrap_or(TimeCode::ZERO..document.duration);
    if requested.start < TimeCode::ZERO || requested.end <= requested.start {
        return Err(MediaError::Backend(format!(
            "{label} range must be non-empty and non-negative: {}..{}",
            requested.start.0, requested.end.0
        )));
    }
    Ok(requested)
}

// Keep valid v2 clock objects readable. Only an explicit unavailable result
// can stand in for a clock, so old nulls and damaged records get one new pass.
#[derive(Serialize, Deserialize)]
enum StoredRecording {
    Unavailable,
    #[serde(untagged)]
    Measured(RecordingClock),
}

impl StoredRecording {
    fn new(clock: Option<&RecordingClock>, hash: &str) -> Self {
        match clock {
            Some(clock) => Self::Measured(clock.clone().bound(hash)),
            None => Self::Unavailable,
        }
    }

    fn restore<T>(
        self,
        analysis: T,
        hash: &str,
        fps: Rational,
        frames: TimeCode,
    ) -> Option<(T, Option<RecordingClock>)> {
        match self {
            Self::Unavailable => Some((analysis, None)),
            Self::Measured(clock) => {
                let end = crate::clock::frame_to_samples(frames, ANALYSIS_SAMPLE_RATE, fps);
                clock.valid(hash, end).then_some((analysis, Some(clock)))
            }
        }
    }
}

struct SilenceStore {
    cache: JsonCache,
    config: SilenceDetectionConfig,
}

impl SilenceStore {
    fn new(root: CacheDirectory, config: SilenceDetectionConfig) -> Self {
        Self {
            cache: JsonCache::new(root, AUDIO_CACHE_VERSION, "silence"),
            config,
        }
    }

    fn path_for(&self, hash: &str) -> PathBuf {
        self.cache.path_for(
            hash,
            &format!(
                "-t{}-w{}",
                self.config.threshold_dbfs_hundredths, self.config.window_milliseconds
            ),
        )
    }

    fn load(
        &self,
        hash: &str,
        fps: Rational,
        frames: TimeCode,
    ) -> Result<Option<(AssetSilences, Option<RecordingClock>)>, MediaError> {
        self.cache
            .load(&self.path_for(hash), |stored: StoredSilences| {
                let silences = stored.silences;
                (silences.content_sha256 == hash
                    && silences.source_fps == fps
                    && silences.source_frames == frames
                    && silences.threshold_dbfs_hundredths == self.config.threshold_dbfs_hundredths
                    && silences.window_milliseconds == self.config.window_milliseconds
                    && !silences.spans.iter().any(|span| {
                        span.source_start < TimeCode::ZERO
                            || span.source_end <= span.source_start
                            || span.source_end > frames
                    }))
                .then_some(())?;
                stored.recording.restore(silences, hash, fps, frames)
            })
    }

    fn save(
        &self,
        silences: &AssetSilences,
        clock: Option<&RecordingClock>,
    ) -> Result<(), MediaError> {
        self.cache.save(
            &self.path_for(&silences.content_sha256),
            &StoredSilences {
                silences: silences.clone(),
                recording: StoredRecording::new(clock, &silences.content_sha256),
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
struct StoredSilences {
    silences: AssetSilences,
    recording: StoredRecording,
}

struct SceneStore {
    cache: JsonCache,
    config: SceneDetectionConfig,
}

impl SceneStore {
    fn new(root: CacheDirectory, config: SceneDetectionConfig) -> Self {
        Self {
            cache: JsonCache::new(root, CACHE_VERSION, "scene"),
            config,
        }
    }

    fn path_for(&self, hash: &str) -> PathBuf {
        self.cache
            .path_for(hash, &format!("-w{}", self.config.proxy_width))
    }

    fn load(
        &self,
        hash: &str,
        fps: Rational,
        frames: TimeCode,
    ) -> Result<Option<AssetSceneChanges>, MediaError> {
        self.cache
            .load(&self.path_for(hash), |stored: StoredScenes| {
                let scenes = stored.scenes;
                (scenes.content_sha256 == hash
                    && scenes.source_fps == fps
                    && scenes.source_frames == frames
                    && scenes.proxy_width == self.config.proxy_width
                    && !scenes.changes.iter().any(|change| {
                        change.source_frame <= TimeCode::ZERO || change.source_frame >= frames
                    }))
                .then_some(scenes)
            })
    }

    fn save(&self, scenes: &AssetSceneChanges) -> Result<(), MediaError> {
        self.cache.save(
            &self.path_for(&scenes.content_sha256),
            &StoredScenes {
                scenes: scenes.clone(),
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
struct StoredScenes {
    scenes: AssetSceneChanges,
}

struct BeatStore {
    cache: JsonCache,
    config: BeatDetectionConfig,
}

impl BeatStore {
    fn new(root: CacheDirectory, config: BeatDetectionConfig) -> Self {
        Self {
            cache: JsonCache::new(root, AUDIO_CACHE_VERSION, "beat"),
            config,
        }
    }

    fn path_for(&self, hash: &str) -> PathBuf {
        self.cache.path_for(
            hash,
            &format!(
                "-w{}-i{}",
                self.config.window_milliseconds, self.config.minimum_interval_milliseconds
            ),
        )
    }

    fn load(
        &self,
        hash: &str,
        fps: Rational,
        frames: TimeCode,
    ) -> Result<Option<(AssetBeats, Option<RecordingClock>)>, MediaError> {
        self.cache
            .load(&self.path_for(hash), |stored: StoredBeats| {
                let beats = stored.beats;
                (beats.content_sha256 == hash
                    && beats.source_fps == fps
                    && beats.source_frames == frames
                    && !beats.beats.iter().any(|beat| {
                        beat.source_frame < TimeCode::ZERO
                            || beat.source_frame >= frames
                            || beat.strength_basis_points > 10_000
                    }))
                .then_some(())?;
                stored.recording.restore(beats, hash, fps, frames)
            })
    }

    fn save(&self, beats: &AssetBeats, clock: Option<&RecordingClock>) -> Result<(), MediaError> {
        self.cache.save(
            &self.path_for(&beats.content_sha256),
            &StoredBeats {
                beats: beats.clone(),
                recording: StoredRecording::new(clock, &beats.content_sha256),
            },
        )
    }
}

#[derive(Serialize, Deserialize)]
struct StoredBeats {
    beats: AssetBeats,
    recording: StoredRecording,
}

#[cfg(test)]
mod tests {
    mod sample_edits;
    use std::{fs, path::PathBuf, process::Command};

    use kinewright_core::{
        AssetId, Clip, ClipContent, ClipId, MediaAsset, Track, TrackId, TrackKind,
    };

    use super::*;
    use crate::test_support::{TempDirectory, ffmpeg_executable};

    // The generated fixture intentionally narrows its analytic f64 sine wave to PCM f32.
    #[allow(clippy::cast_possible_truncation)]
    fn tone_silence_tone(sample_rate: u32) -> Vec<f32> {
        let seconds = 3_u32;
        (0..sample_rate * seconds)
            .map(|sample| {
                if (sample_rate..sample_rate * 2).contains(&sample) {
                    0.0
                } else {
                    let phase =
                        std::f64::consts::TAU * 440.0 * f64::from(sample) / f64::from(sample_rate);
                    (phase.sin() * 0.5) as f32
                }
            })
            .collect()
    }

    #[allow(clippy::cast_possible_truncation)]
    fn click_track(sample_rate: u32, bpm: u32, seconds: u32) -> Vec<f32> {
        let interval = sample_rate.saturating_mul(60).saturating_div(bpm);
        let click_length = sample_rate / 100;
        (0..sample_rate.saturating_mul(seconds))
            .map(|sample| {
                if sample % interval < click_length {
                    let phase = std::f64::consts::TAU * 1_000.0 * f64::from(sample)
                        / f64::from(sample_rate);
                    (phase.sin() * 0.9) as f32
                } else {
                    0.0
                }
            })
            .collect()
    }

    fn summarize(samples: &[f32], rate: u32, milliseconds: u32) -> EnergyWindows {
        let mut windows = EnergyWindows::new(rate, milliseconds);
        for chunk in samples.chunks(127) {
            windows.extend(chunk);
        }
        windows.finish(samples.len())
    }

    #[test]
    fn silence_spans_are_exact_across_multiple_sample_rates() {
        let fps = Rational::new(30, 1).unwrap();
        for sample_rate in [22_050, 44_100, 48_000] {
            let spans = detect_silences(
                &summarize(&tone_silence_tone(sample_rate), sample_rate, 10),
                sample_rate,
                fps,
                TimeCode(90),
                SilenceDetectionConfig::default(),
                TimeCode(1),
            )
            .unwrap();
            assert_eq!(spans.len(), 1, "sample rate {sample_rate}");
            assert!(
                spans[0].source_start.0.abs_diff(30) <= 1,
                "sample rate {sample_rate}: {spans:?}"
            );
            assert!(
                spans[0].source_end.0.abs_diff(60) <= 1,
                "sample rate {sample_rate}: {spans:?}"
            );
        }
    }

    #[test]
    fn beat_detector_finds_a_stable_one_hundred_twenty_bpm_click_track() {
        let fps = Rational::new(30, 1).unwrap();
        for sample_rate in [44_100, 48_000] {
            let (beats, bpm_milli) = detect_beats(
                &summarize(&click_track(sample_rate, 120, 4), sample_rate, 20),
                sample_rate,
                fps,
                TimeCode(120),
                BeatDetectionConfig::default(),
                &ExportCancellation::default(),
            )
            .unwrap();
            assert!(bpm_milli.abs_diff(120_000) <= 2_500, "{bpm_milli}");
            assert!(beats.len() >= 6, "sample rate {sample_rate}: {beats:?}");
            for (index, beat) in beats.iter().take(6).enumerate() {
                let expected = i64::try_from(index + 1).unwrap() * 15;
                assert!(
                    beat.source_frame.0.abs_diff(expected) <= 1,
                    "sample rate {sample_rate}: {beats:?}"
                );
            }
        }
    }

    #[test]
    fn beat_detector_honors_pre_cancelled_work() {
        let cancellation = ExportCancellation::default();
        cancellation.cancel();
        assert_eq!(
            detect_beats(
                &summarize(&click_track(48_000, 120, 2), 48_000, 20),
                48_000,
                Rational::new(30, 1).unwrap(),
                TimeCode(60),
                BeatDetectionConfig::default(),
                &cancellation,
            ),
            Err(MediaError::Cancelled)
        );
    }

    #[test]
    fn decoded_pcm_audio_preserves_known_silence_gaps() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("decoded-silence");
        let fps = Rational::new(30, 1).unwrap();
        for sample_rate in [22_050, 48_000] {
            let path = directory.path(&format!("tone-gap-{sample_rate}.wav"));
            write_pcm16_mono(&path, sample_rate, &tone_silence_tone(sample_rate));
            let (decoded, _) = decode_energy_windows(
                &path,
                &ContentHashes::default().get(&path).unwrap(),
                fps,
                TimeCode(90),
                DEFAULT_SILENCE_WINDOW_MILLISECONDS,
                &ExportCancellation::default(),
            )
            .unwrap();
            let spans = detect_silences(
                &decoded,
                ANALYSIS_SAMPLE_RATE,
                fps,
                TimeCode(90),
                SilenceDetectionConfig::default(),
                TimeCode(1),
            )
            .unwrap();
            assert_eq!(spans.len(), 1, "sample rate {sample_rate}: {spans:?}");
            assert!(
                spans[0].source_start.0.abs_diff(30) <= 1,
                "sample rate {sample_rate}: {spans:?}"
            );
            assert!(
                spans[0].source_end.0.abs_diff(60) <= 1,
                "sample rate {sample_rate}: {spans:?}"
            );
        }
    }

    #[test]
    fn minimum_duration_filters_short_energy_gaps() {
        let sample_rate = 1_000;
        let mut samples = vec![0.5; 1_000];
        samples[400..500].fill(0.0);
        let config = SilenceDetectionConfig {
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 10,
        };
        assert_eq!(
            detect_silences(
                &summarize(&samples, sample_rate, config.window_milliseconds),
                sample_rate,
                Rational::new(100, 1).unwrap(),
                TimeCode(100),
                config,
                TimeCode(11),
            )
            .unwrap(),
            Vec::new()
        );
        assert_eq!(
            detect_silences(
                &summarize(&samples, sample_rate, config.window_milliseconds),
                sample_rate,
                Rational::new(100, 1).unwrap(),
                TimeCode(100),
                config,
                TimeCode(10),
            )
            .unwrap(),
            vec![SilenceSpan {
                source_start: TimeCode(40),
                source_end: TimeCode(50),
            }]
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn derived_caches_round_trip_and_ignore_corruption() {
        let directory = TempDirectory::new("derived-cache");
        let silence_store = SilenceStore::new(
            CacheDirectory::new(directory.root(), Path::new("silence")).unwrap(),
            SilenceDetectionConfig::default(),
        );
        let silence = AssetSilences {
            asset: AssetId(1),
            content_sha256: "a".repeat(64),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(90),
            threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
            window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
            spans: vec![SilenceSpan {
                source_start: TimeCode(30),
                source_end: TimeCode(60),
            }],
        };
        silence_store.save(&silence, None).unwrap();
        let (mut loaded, _) = silence_store
            .load(
                &silence.content_sha256,
                silence.source_fps,
                silence.source_frames,
            )
            .unwrap()
            .unwrap();
        loaded.asset = AssetId(99);
        assert_eq!(loaded.spans, silence.spans);
        fs::write(silence_store.path_for(&silence.content_sha256), b"broken").unwrap();
        assert!(
            silence_store
                .load(
                    &silence.content_sha256,
                    silence.source_fps,
                    silence.source_frames
                )
                .unwrap()
                .is_none()
        );

        let scene_store = SceneStore::new(
            CacheDirectory::new(directory.root(), Path::new("scene")).unwrap(),
            SceneDetectionConfig::default(),
        );
        let scenes = AssetSceneChanges {
            asset: AssetId(2),
            content_sha256: "b".repeat(64),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(90),
            proxy_width: DEFAULT_SCENE_PROXY_WIDTH,
            changes: vec![SceneChange {
                source_frame: TimeCode(30),
                confidence_basis_points: 8_000,
            }],
        };
        scene_store.save(&scenes).unwrap();
        assert_eq!(
            scene_store
                .load(
                    &scenes.content_sha256,
                    scenes.source_fps,
                    scenes.source_frames
                )
                .unwrap()
                .unwrap()
                .changes,
            scenes.changes
        );
        fs::write(scene_store.path_for(&scenes.content_sha256), b"broken").unwrap();
        assert!(
            scene_store
                .load(
                    &scenes.content_sha256,
                    scenes.source_fps,
                    scenes.source_frames
                )
                .unwrap()
                .is_none()
        );

        let beat_store = BeatStore::new(
            CacheDirectory::new(directory.root(), Path::new("beat")).unwrap(),
            BeatDetectionConfig::default(),
        );
        let beats = AssetBeats {
            asset: AssetId(3),
            content_sha256: "c".repeat(64),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(90),
            estimated_bpm_milli: 120_000,
            beats: vec![BeatMarker {
                source_frame: TimeCode(15),
                strength_basis_points: 9_000,
            }],
        };
        beat_store.save(&beats, None).unwrap();
        assert_eq!(
            beat_store
                .load(&beats.content_sha256, beats.source_fps, beats.source_frames)
                .unwrap()
                .unwrap()
                .0
                .beats,
            beats.beats
        );
        fs::write(beat_store.path_for(&beats.content_sha256), b"broken").unwrap();
        assert!(
            beat_store
                .load(&beats.content_sha256, beats.source_fps, beats.source_frames)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn generated_hard_cuts_are_detected_without_continuous_false_positives() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("scene-detection");
        let hard_cuts = directory.path("hard-cuts.mp4");
        let continuous = directory.path("continuous.mp4");
        let ffmpeg = ffmpeg_executable();
        let hard_status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=red:size=160x90:rate=10:duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=blue:size=160x90:rate=10:duration=1",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=10:duration=1",
                "-filter_complex",
                "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
                "-map",
                "[v]",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&hard_cuts)
            .status()
            .unwrap();
        assert!(hard_status.success());
        let continuous_status = Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=10:duration=3",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&continuous)
            .status()
            .unwrap();
        assert!(continuous_status.success());

        let changes = detect_scene_changes(
            &hard_cuts,
            Rational::new(10, 1).unwrap(),
            TimeCode(30),
            SceneDetectionConfig::default(),
            &ExportCancellation::default(),
        )
        .unwrap();
        let strong = changes
            .iter()
            .filter(|change| {
                change.confidence_basis_points >= DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS
            })
            .collect::<Vec<_>>();
        assert_eq!(strong.len(), 2, "all candidates: {changes:?}");
        assert!(strong[0].source_frame.0.abs_diff(10) <= 1);
        assert!(strong[1].source_frame.0.abs_diff(20) <= 1);
        assert!(strong[0].confidence_basis_points > 2_000);
        assert!(strong[1].confidence_basis_points > 2_000);

        let continuous_changes = detect_scene_changes(
            &continuous,
            Rational::new(10, 1).unwrap(),
            TimeCode(30),
            SceneDetectionConfig::default(),
            &ExportCancellation::default(),
        )
        .unwrap();
        assert!(
            continuous_changes.iter().all(|change| {
                change.confidence_basis_points < DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS
            }),
            "continuous candidates: {continuous_changes:?}"
        );
    }

    #[test]
    fn timeline_mapping_clips_and_orders_derived_data() {
        let document = fixture_document();
        let silences = Arc::new(AssetSilences {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
            window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
            spans: vec![SilenceSpan {
                source_start: TimeCode(9),
                source_end: TimeCode(20),
            }],
        });
        let mapped = map_timeline_silences(&document, None, TimeCode(1), |_| {
            Some((Arc::clone(&silences), None))
        })
        .unwrap();
        assert_eq!(mapped[0].source_start, TimeCode(10));
        assert_eq!(mapped[0].project_start, TimeCode(100));

        let scenes = Arc::new(AssetSceneChanges {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            proxy_width: DEFAULT_SCENE_PROXY_WIDTH,
            changes: vec![SceneChange {
                source_frame: TimeCode(18),
                confidence_basis_points: 8_000,
            }],
        });
        let mapped =
            map_timeline_scene_changes(&document, None, 1_000, |_| Some(Arc::clone(&scenes)))
                .unwrap();
        assert_eq!(mapped[0].project_frame, TimeCode(110));

        let beats = Arc::new(AssetBeats {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            estimated_bpm_milli: 120_000,
            beats: vec![BeatMarker {
                source_frame: TimeCode(18),
                strength_basis_points: 9_000,
            }],
        });
        let mapped =
            map_timeline_beats(&document, None, 5_000, |_| Some((Arc::clone(&beats), None)))
                .unwrap();
        assert_eq!(mapped[0].project_frame, TimeCode(110));
        assert_eq!(mapped[0].estimated_bpm_milli, 120_000);
    }

    /// MO1 R8: every derived mapping skips Image clips — both a Media clip
    /// over a still (hand-built; the R9 ops refuse it) and the real Freeze
    /// shape — even when analysis is offered for the asset.
    #[test]
    fn derived_mappings_skip_image_clips() {
        let mut document = fixture_document();
        document.media_pool[0].kind = MediaKind::Image;
        let silences = Arc::new(AssetSilences {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
            window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
            spans: vec![SilenceSpan {
                source_start: TimeCode(9),
                source_end: TimeCode(20),
            }],
        });
        let scenes = Arc::new(AssetSceneChanges {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            proxy_width: DEFAULT_SCENE_PROXY_WIDTH,
            changes: vec![SceneChange {
                source_frame: TimeCode(18),
                confidence_basis_points: 8_000,
            }],
        });
        let beats = Arc::new(AssetBeats {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(24, 1).unwrap(),
            source_frames: TimeCode(100),
            estimated_bpm_milli: 120_000,
            beats: vec![BeatMarker {
                source_frame: TimeCode(18),
                strength_basis_points: 9_000,
            }],
        });

        for content in [
            ClipContent::Media,
            ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode(10),
            }),
        ] {
            document.tracks[0].clips[0].content = content.clone();
            assert!(
                map_timeline_silences(&document, None, TimeCode(1), |_| {
                    Some((Arc::clone(&silences), None))
                })
                .unwrap()
                .is_empty(),
                "silences must skip {content:?} over a still"
            );
            assert!(
                map_timeline_scene_changes(&document, None, 1_000, |_| {
                    Some(Arc::clone(&scenes))
                })
                .unwrap()
                .is_empty(),
                "scenes must skip {content:?} over a still"
            );
            assert!(
                map_timeline_beats(&document, None, 5_000, |_| Some((Arc::clone(&beats), None)))
                    .unwrap()
                    .is_empty(),
                "beats must skip {content:?} over a still"
            );
        }
    }

    #[test]
    fn cancelled_queued_silence_accepts_one_retry_before_drain() {
        let directory = TempDirectory::new("retry-derived");
        let mut service =
            DerivedAnalysisService::new(directory.root(), DerivedAnalysisConfig::default())
                .unwrap();
        let (tx, queue) = unbounded();
        service.jobs = crate::worker::OwnedWorker::inline(tx);
        let asset = fixture_document().media_pool.remove(0);
        let grant = crate::locator::fixture_grant();
        let _scope = crate::locator::LocatorAuthority::enter(&grant);
        service.request_silences(asset.clone(), grant.clone());
        assert!(service.cancel(&asset.path, kinewright_core::AnalysisKind::Silence));
        service.request_silences(asset.clone(), grant.clone());
        service.request_silences(asset.clone(), grant);
        assert_eq!(queue.len(), 2, "original plus exactly one retry");
        let mut worker = service.worker_for_test();
        assert!(worker.handle_scoped(queue.recv().unwrap()));
        assert_eq!(service.silence_status(&asset.path), SilenceStatus::Queued);
        assert!(worker.handle_scoped(queue.recv().unwrap()));
        assert!(
            matches!(
                service.silence_status(&asset.path),
                SilenceStatus::Failed(_)
            ),
            "retry ran and reported the missing fixture"
        );
    }

    #[test]
    fn revoked_beat_jobs_publish_the_admission_refusal_only_for_the_current_request() {
        let directory = TempDirectory::new("refused-beat-retry");
        let mut service =
            DerivedAnalysisService::new(directory.root(), DerivedAnalysisConfig::default())
                .unwrap();
        let (tx, queue) = unbounded();
        service.jobs = crate::worker::OwnedWorker::inline(tx);
        let asset = fixture_document().media_pool.remove(0);
        let origin = kinewright_core::MediaSourceOrigin::new_project();
        let grant = origin.legacy_media().unwrap();
        let _scope = crate::locator::LocatorAuthority::enter(&grant);

        service.request_beats(asset.clone(), grant.clone());
        assert!(service.cancel(&asset.path, kinewright_core::AnalysisKind::Beat));
        let path = asset.path.clone();
        service.request_beats(asset, grant);
        service.cancel_all();
        origin.revoke_legacy_media();

        let mut worker = service.worker_for_test();
        assert!(worker.handle_scoped(queue.try_recv().unwrap()));
        assert_eq!(service.beat_status(&path), BeatStatus::Cancelled);
        assert!(worker.handle_scoped(queue.try_recv().unwrap()));
        assert_eq!(
            service.beat_status(&path),
            BeatStatus::Failed(MediaError::MediaAdmissionRequired.to_string())
        );
    }

    fn fixture_document() -> Document {
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("fixture.mp4"),
            name: "fixture".to_owned(),
            duration: TimeCode(100),
            fps: Rational::new(24, 1).unwrap(),
            kind: MediaKind::AudioVideo,
            resolution: Some((160, 90)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let duration = kinewright_core::map_source_range_to_project(
            TimeCode(10)..TimeCode(40),
            asset.fps,
            Rational::new(30, 1).unwrap(),
        )
        .unwrap();
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: asset.id,
                    source_range: TimeCode(10)..TimeCode(40),
                    content: ClipContent::Media,
                    timeline_start: TimeCode(100),
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    picture_only: false,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                }],
            }],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(100 + duration.0),
        }
    }

    // The clamped, rounded fixture samples are intentionally quantized to PCM i16.
    #[allow(clippy::cast_possible_truncation)]
    fn write_pcm16_mono(path: &Path, sample_rate: u32, samples: &[f32]) {
        let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap();
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36_u32 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for sample in samples {
            let pcm = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            bytes.extend_from_slice(&pcm.to_le_bytes());
        }
        fs::write(path, bytes).unwrap();
    }
}
