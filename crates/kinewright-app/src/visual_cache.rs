use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::Range,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

use eframe::egui;
use kinewright_core::{
    AUDIO_EDIT_RATE, AgentCancel, Analysis, AssetId, Document, ExportCancellation,
    LegacyMediaIdentity, MediaAsset, Operation, ReviewFormat, SampleAudio, TimeCode, Track,
    TrackId, TrackKind, VisualAssetResult, VisualRequestKind, WaveformData, WaveformPeak,
};
use kinewright_media::{
    MAX_THUMBNAIL_BYTES, MAX_THUMBNAIL_FILES, SessionMedia,
    owned_io::{CertifiedIdentity, PlaybackInputs},
    review_scan::ReviewSources,
};

/// Paths distinguish sources within one authority-bound cache instance.
type ThumbKey = (PathBuf, TimeCode, u32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoryRequest {
    CachedOnly,
    AllowDecode,
}

pub(crate) struct VisualCache {
    authority: Option<LegacyMediaIdentity>,
    results: crossbeam_channel::Receiver<VisualAssetResult>,
    samples: SampleCache,
    waveforms: HashMap<PathBuf, Arc<WaveformData>>,
    requested_waveforms: HashSet<PathBuf>,
    failed_waveforms: HashSet<PathBuf>,
    thumbnails: HashMap<ThumbKey, CachedTexture>,
    requested_thumbnails: HashSet<ThumbKey>,
    failed_thumbnails: HashSet<ThumbKey>,
    thumbnail_order: VecDeque<ThumbKey>,
    thumbnail_bytes: u64,
    blocked_paths: HashSet<PathBuf>,
    path_generations: HashMap<PathBuf, u64>,
}

struct CachedTexture {
    texture: egui::TextureHandle,
    bytes: u64,
}

impl VisualCache {
    pub(crate) fn new(results: crossbeam_channel::Receiver<VisualAssetResult>) -> Self {
        Self {
            authority: None,
            results,
            samples: SampleCache::default(),
            waveforms: HashMap::new(),
            requested_waveforms: HashSet::new(),
            failed_waveforms: HashSet::new(),
            thumbnails: HashMap::new(),
            requested_thumbnails: HashSet::new(),
            failed_thumbnails: HashSet::new(),
            thumbnail_order: VecDeque::new(),
            thumbnail_bytes: 0,
            blocked_paths: HashSet::new(),
            path_generations: HashMap::new(),
        }
    }

    /// A cache already bound to `media`'s authority (a test's own channel).
    #[cfg(test)]
    pub(crate) fn bound_to(mut self, media: &dyn Analysis) -> Self {
        self.authority = media.visual_cache_identity();
        self
    }

    fn bind(&mut self, media: &dyn Analysis) {
        let authority = media.visual_cache_identity();
        if self.authority != authority {
            self.samples.cancel();
            let pending = self.samples.pending.take();
            *self = Self::new(media.visual_asset_results());
            self.samples.pending = pending;
            self.authority = authority;
        }
    }

    fn generation(&self, path: &std::path::Path) -> u64 {
        self.path_generations.get(path).copied().unwrap_or(0)
    }

    fn advance_generation(&mut self, path: &std::path::Path) {
        let generation = self.path_generations.entry(path.to_path_buf()).or_default();
        *generation = generation
            .checked_add(1)
            .expect("visual source generation exhausted");
    }

    pub(crate) fn waveform(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
    ) -> Option<Arc<WaveformData>> {
        self.bind(media);
        if self.blocked_paths.contains(&asset.path) {
            return None;
        }
        if let Some(waveform) = self.waveforms.get(&asset.path) {
            return Some(Arc::clone(waveform));
        }
        if !self.failed_waveforms.contains(&asset.path)
            && self.requested_waveforms.insert(asset.path.clone())
            && !media.request_waveform(asset.clone(), self.generation(&asset.path))
        {
            self.requested_waveforms.remove(&asset.path);
        }
        None
    }

    pub(crate) fn thumbnail(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
        source_at: TimeCode,
        max_width: u32,
    ) -> Option<egui::TextureHandle> {
        self.bind(media);
        if self.blocked_paths.contains(&asset.path) {
            return None;
        }
        self.thumbnail_with_policy(media, asset, source_at, max_width, true)
    }

    fn thumbnail_with_policy(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
        source_at: TimeCode,
        max_width: u32,
        request: bool,
    ) -> Option<egui::TextureHandle> {
        let source_at = TimeCode(
            source_at
                .0
                .clamp(0, asset.duration.0.saturating_sub(1).max(0)),
        );
        let max_width = max_width.clamp(1, 512);
        let key: ThumbKey = (asset.path.clone(), source_at, max_width);
        if let Some(cached) = self.thumbnails.get(&key) {
            let texture = cached.texture.clone();
            self.touch_thumbnail(&key);
            return Some(texture);
        }
        if request
            && !self.failed_thumbnails.contains(&key)
            && self.requested_thumbnails.insert(key.clone())
            && !media.request_thumbnail(
                asset.clone(),
                source_at,
                max_width,
                self.generation(&asset.path),
            )
        {
            self.requested_thumbnails.remove(&key);
        }
        None
    }

    fn story_source(&mut self, media: &dyn Analysis, asset: &MediaAsset) -> bool {
        self.bind(media);
        self.authority.is_some() && !self.blocked_paths.contains(&asset.path)
    }

    pub(crate) fn story_thumbnail(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
        at: TimeCode,
        request: StoryRequest,
    ) -> Option<egui::TextureHandle> {
        let (w, h) = asset.resolution?;
        let width = (w.saturating_mul(256) / h.max(1)).clamp(1, 128);
        if !self.story_source(media, asset) {
            return None;
        }
        let allow = request == StoryRequest::AllowDecode && self.requested_thumbnails.len() < 2;
        self.thumbnail_with_policy(media, asset, at, width, allow)
    }

    pub(crate) fn story_waveform(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
        request: StoryRequest,
    ) -> Option<Arc<WaveformData>> {
        if !self.story_source(media, asset) {
            return None;
        }
        if request == StoryRequest::AllowDecode && self.requested_waveforms.is_empty() {
            return self.waveform(media, asset);
        }
        self.waveforms.get(&asset.path).cloned()
    }

    pub(crate) fn poll_scoped(
        &mut self,
        ctx: &egui::Context,
        media: &dyn Analysis,
    ) -> Vec<(AssetId, String)> {
        self.bind(media);
        self.poll(ctx)
    }

    fn poll(&mut self, ctx: &egui::Context) -> Vec<(AssetId, String)> {
        let mut failures = Vec::new();
        let mut changed = self.samples.poll();
        while let Ok(result) = self.results.try_recv() {
            changed = true;
            let (path, request_generation) = match &result {
                VisualAssetResult::Waveform(waveform) => {
                    (&waveform.path, waveform.request_generation)
                }
                VisualAssetResult::Thumbnail(frame) => (&frame.path, frame.request_generation),
                VisualAssetResult::Failed {
                    path,
                    request_generation,
                    ..
                } => (path, *request_generation),
            };
            if self.blocked_paths.contains(path) || request_generation != self.generation(path) {
                continue;
            }
            match result {
                VisualAssetResult::Waveform(waveform) => {
                    self.requested_waveforms.remove(&waveform.path);
                    self.failed_waveforms.remove(&waveform.path);
                    self.waveforms.insert(waveform.path.clone(), waveform);
                }
                VisualAssetResult::Thumbnail(frame) => {
                    let width = usize::try_from(frame.image.width).unwrap_or_default();
                    let height = usize::try_from(frame.image.height).unwrap_or_default();
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [width, height],
                        &frame.image.pixels,
                    );
                    let texture = ctx.load_texture(
                        format!(
                            "kinewright-thumbnail-{}-{}-{}",
                            frame.path.display(),
                            frame.key.source_at.0,
                            frame.key.max_width
                        ),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    let bytes = u64::from(frame.image.width)
                        .saturating_mul(u64::from(frame.image.height))
                        .saturating_mul(4);
                    let key: ThumbKey = (frame.path, frame.key.source_at, frame.key.max_width);
                    self.requested_thumbnails.remove(&key);
                    if let Some(previous) = self
                        .thumbnails
                        .insert(key.clone(), CachedTexture { texture, bytes })
                    {
                        self.thumbnail_bytes = self.thumbnail_bytes.saturating_sub(previous.bytes);
                    }
                    self.thumbnail_bytes = self.thumbnail_bytes.saturating_add(bytes);
                    self.touch_thumbnail(&key);
                    self.enforce_thumbnail_bounds();
                }
                VisualAssetResult::Failed {
                    asset,
                    request_generation: _,
                    path,
                    request,
                    message,
                } => {
                    match request {
                        VisualRequestKind::Waveform => {
                            self.requested_waveforms.remove(&path);
                            self.failed_waveforms.insert(path);
                        }
                        VisualRequestKind::Thumbnail(key) => {
                            let key = (path, key.source_at, key.max_width);
                            self.requested_thumbnails.remove(&key);
                            self.failed_thumbnails.insert(key);
                        }
                    }
                    failures.push((asset, message));
                }
            }
        }
        if changed {
            ctx.request_repaint();
        }
        failures
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.samples.pending.is_some()
            || self.requested_waveforms.iter().any(|path| {
                !self.waveforms.contains_key(path) && !self.failed_waveforms.contains(path)
            })
            || self.requested_thumbnails.iter().any(|key| {
                !self.thumbnails.contains_key(key) && !self.failed_thumbnails.contains(key)
            })
    }

    /// Drop every in-memory visual derived from a source path. Relink can
    /// reuse the same path with a newly verified fingerprint, so path-only UI
    /// caches must not survive the document change even though the persistent
    /// media cache remains content-addressed.
    pub(crate) fn invalidate_path(&mut self, path: &std::path::Path) {
        self.advance_generation(path);
        self.samples.invalidate_path(path);
        self.waveforms.remove(path);
        self.requested_waveforms.remove(path);
        self.failed_waveforms.remove(path);

        let keys: Vec<ThumbKey> = self
            .thumbnails
            .keys()
            .filter(|(cached_path, _, _)| cached_path == path)
            .cloned()
            .collect();
        for key in keys {
            if let Some(removed) = self.thumbnails.remove(&key) {
                self.thumbnail_bytes = self.thumbnail_bytes.saturating_sub(removed.bytes);
            }
        }
        self.requested_thumbnails
            .retain(|(cached_path, _, _)| cached_path != path);
        self.failed_thumbnails
            .retain(|(cached_path, _, _)| cached_path != path);
        self.thumbnail_order
            .retain(|(cached_path, _, _)| cached_path != path);
    }

    /// Invalidate a changed source and quarantine its path. While blocked,
    /// callers cannot request visuals and late worker results are discarded.
    pub(crate) fn block_path(&mut self, path: &std::path::Path) {
        self.invalidate_path(path);
        self.blocked_paths.insert(path.to_path_buf());
    }

    /// A fresh online observation or document relink establishes a new source
    /// identity for this path. Invalidate once more before accepting results.
    pub(crate) fn invalidate_and_unblock_path(&mut self, path: &std::path::Path) {
        self.invalidate_path(path);
        self.blocked_paths.remove(path);
    }

    fn touch_thumbnail(&mut self, key: &ThumbKey) {
        self.thumbnail_order.retain(|entry| entry != key);
        self.thumbnail_order.push_back(key.clone());
    }

    fn enforce_thumbnail_bounds(&mut self) {
        while self.thumbnails.len() > MAX_THUMBNAIL_FILES
            || self.thumbnail_bytes > MAX_THUMBNAIL_BYTES
        {
            let Some(oldest) = self.thumbnail_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.thumbnails.remove(&oldest) {
                self.thumbnail_bytes = self.thumbnail_bytes.saturating_sub(removed.bytes);
                self.requested_thumbnails.remove(&oldest);
                self.failed_thumbnails.remove(&oldest);
            }
        }
    }
}

mod sample_budget;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SampleKey {
    asset: AssetId,
    frames: u64,
    start: u64,
    end: u64,
}

impl SampleKey {
    fn new(asset: AssetId, frames: u64, source: Range<u64>) -> Self {
        Self {
            asset,
            frames,
            start: source.start,
            end: source.end,
        }
    }
}

#[derive(Default)]
struct SampleCache {
    entries: BTreeMap<SampleKey, SampleEntry>,
    inputs: Weak<PlaybackInputs>,
    pending: Option<SampleJob>,
}

struct SampleEntry {
    asset: MediaAsset,
    last_pass: u64,
    state: SampleState,
}

enum SampleState {
    Ready(Arc<SamplePeaks>),
    Recheck(Arc<SamplePeaks>),
    Unavailable,
}

struct SampleJob {
    key: SampleKey,
    cancel: AgentCancel,
    reply: crossbeam_channel::Receiver<Option<SampleReply>>,
}

enum SampleReply {
    Ready(Arc<SamplePeaks>),
    Changed,
}

impl Drop for SampleJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl SampleCache {
    fn cancel(&self) {
        if let Some(job) = &self.pending {
            job.cancel.cancel();
        }
    }

    fn invalidate_path(&mut self, path: &std::path::Path) {
        self.entries.retain(|_, entry| entry.asset.path != path);
        if let Some(job) = &self.pending
            && !self.entries.contains_key(&job.key)
        {
            job.cancel.cancel();
        }
    }

    fn poll(&mut self) -> bool {
        let Some(job) = &self.pending else {
            return false;
        };
        let reply = match job.reply.try_recv() {
            Ok(reply) => reply,
            Err(crossbeam_channel::TryRecvError::Disconnected) => None,
            Err(crossbeam_channel::TryRecvError::Empty) => return false,
        };
        if !job.cancel.is_cancelled()
            && let Some(entry) = self.entries.get_mut(&job.key)
        {
            match reply {
                Some(SampleReply::Ready(peaks)) => entry.state = SampleState::Ready(peaks),
                Some(SampleReply::Changed) => {
                    self.entries.remove(&job.key);
                }
                None => entry.state = SampleState::Unavailable,
            }
        }
        self.pending = None;
        true
    }

    fn bind_studio(&mut self, inputs: Option<Arc<PlaybackInputs>>) -> Option<Arc<PlaybackInputs>> {
        let Some(inputs) = inputs.filter(|inputs| inputs.check_local_grant().is_ok()) else {
            self.cancel();
            self.entries.clear();
            self.inputs = Weak::new();
            return None;
        };
        let current = Arc::downgrade(&inputs);
        if !self.inputs.ptr_eq(&current) {
            self.cancel();
            self.inputs = current;
            self.entries.retain(|_, entry| {
                let (SampleState::Ready(peaks) | SampleState::Recheck(peaks)) = &entry.state else {
                    return false;
                };
                if inputs.document().asset(entry.asset.id) != Some(&entry.asset) {
                    return false;
                }
                entry.state = SampleState::Recheck(Arc::clone(peaks));
                true
            });
        }
        Some(inputs)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StudioSource {
    identity: CertifiedIdentity,
    streams: Option<(Option<usize>, Option<usize>)>,
}

#[derive(Clone)]
pub(crate) struct SamplePeaks {
    source: Range<u64>,
    width: u64,
    peaks: Box<[WaveformPeak]>,
    studio: Option<StudioSource>,
}

pub(crate) struct SampleView {
    pub(crate) main: Arc<SamplePeaks>,
    edges: [Option<Arc<SamplePeaks>>; 2],
}

impl SampleView {
    pub(crate) fn peak(&self, audio: &SampleAudio, column: Range<u64>) -> Option<WaveformPeak> {
        std::iter::once(&self.main)
            .chain(self.edges.iter().flatten())
            .filter_map(|peaks| peaks.peak(audio, column.clone()))
            .reduce(SamplePeaks::merge)
    }
}

impl SamplePeaks {
    // Only complete buckets are safe at a cut. The array's last bucket ends
    // at the exact end of the decoded excerpt, even after a merge.
    fn coverage(&self, audio: &SampleAudio) -> Range<u64> {
        let origin = self.source.start;
        let skip = audio.source.start.saturating_sub(origin);
        let start = origin + skip.div_ceil(self.width) * self.width;
        let end = if audio.source.end >= self.source.end {
            self.source.end
        } else {
            origin + audio.source.end.saturating_sub(origin) / self.width * self.width
        };
        start..end
    }

    pub(crate) fn peak(&self, audio: &SampleAudio, column: Range<u64>) -> Option<WaveformPeak> {
        let covered = self.coverage(audio);
        let start = column.start.max(covered.start);
        let end = column.end.min(covered.end);
        if start >= end {
            return None;
        }
        let first = (start - self.source.start) / self.width;
        let end = (end - self.source.start).div_ceil(self.width);
        self.peaks
            .get(usize::try_from(first).ok()?..usize::try_from(end).ok()?)?
            .iter()
            .copied()
            .reduce(Self::merge)
    }

    fn merge(a: WaveformPeak, b: WaveformPeak) -> WaveformPeak {
        WaveformPeak {
            minimum: a.minimum.min(b.minimum),
            maximum: a.maximum.max(b.maximum),
        }
    }
}

struct SampleRequest {
    media: Arc<SessionMedia>,
    project: Arc<Document>,
    inputs: Option<Arc<PlaybackInputs>>,
    asset: MediaAsset,
    key: SampleKey,
    work: SampleWork,
}

enum SampleWork {
    Verify(Arc<SamplePeaks>),
    Decode { width: u64 },
}

impl SampleRequest {
    fn read(self, render: &Mutex<()>) -> Option<SampleReply> {
        let cancel = ExportCancellation::for_agent_request();
        self.media.verify_sample_source(&self.asset, &cancel).ok()?;
        if cancel.is_cancelled() {
            return None;
        }
        let studio = if let Some(inputs) = &self.inputs {
            if inputs.document().media_pool != self.project.media_pool
                || inputs.document().lut_assets != self.project.lut_assets
            {
                return None;
            }
            let source = ReviewSources::source(inputs.as_ref(), self.asset.id).ok()?;
            source.check_quarantine().ok()?;
            Some(StudioSource {
                identity: source.identity(),
                streams: source.selected_streams(),
            })
        } else {
            None
        };
        match self.work {
            SampleWork::Verify(previous) => Some(if previous.studio == studio {
                SampleReply::Ready(previous)
            } else {
                SampleReply::Changed
            }),
            SampleWork::Decode { width } => {
                let peaks = self.decode(render, &cancel, width)?;
                self.media.verify_sample_source(&self.asset, &cancel).ok()?;
                Some(SampleReply::Ready(Arc::new(SamplePeaks {
                    source: self.key.start..self.key.end,
                    width,
                    peaks,
                    studio,
                })))
            }
        }
    }

    fn decode(
        &self,
        render: &Mutex<()>,
        cancel: &ExportCancellation,
        width: u64,
    ) -> Option<Box<[WaveformPeak]>> {
        let frames = self.key.end - self.key.start;
        // Studio binds both pools. Only the dry recording goes into the review mix.
        let track = TrackId(1);
        let mut isolated = Document {
            media_pool: self.project.media_pool.clone(),
            lut_assets: self.project.lut_assets.clone(),
            tracks: vec![Track {
                id: track,
                name: None,
                kind: TrackKind::Audio,
                clips: Vec::new(),
                sync_lock: true,
            }],
            ..Document::default()
        };
        Operation::AddSampleAudio {
            track,
            asset: self.asset.id,
            at: 0,
            source: self.key.start..self.key.end,
            decoded_frames: self.key.frames,
        }
        .apply(&mut isolated)
        .ok()?;
        let isolated = Arc::new(isolated);
        let mut peaks = vec![
            WaveformPeak {
                minimum: 0,
                maximum: 0
            };
            usize::try_from(frames.div_ceil(width)).ok()?
        ];
        let mut offset = 0;
        let mut start = TimeCode::ZERO;
        while start < isolated.duration {
            let end = TimeCode(start.0.saturating_add(180)).min(isolated.duration);
            let output = {
                let _guard = render.lock().ok()?;
                if cancel.is_cancelled() {
                    return None;
                }
                self.media
                    .review_range(
                        Arc::clone(&isolated),
                        start..end,
                        ReviewFormat::FramesAndAudio,
                    )
                    .ok()?
            };
            let wav = output.bytes;
            if output.sample_frames == 0
                || wav.len() as u64 != 44 + 4 * output.sample_frames
                || &wav[8..16] != b"WAVEfmt "
                || wav[20..24] != [1, 0, 2, 0]
                || wav[24..28] != AUDIO_EDIT_RATE.to_le_bytes()
                || wav[34..36] != [16, 0]
                || &wav[36..40] != b"data"
            {
                return None;
            }
            for &[a, b, c, d] in wav[44..].as_chunks::<4>().0 {
                let left = i16::from_le_bytes([a, b]);
                let right = i16::from_le_bytes([c, d]);
                let peak = peaks.get_mut(usize::try_from(offset / width).ok()?)?;
                peak.minimum = peak.minimum.min(left).min(right);
                peak.maximum = peak.maximum.max(left).max(right);
                offset += 1;
            }
            start = end;
        }
        (offset == frames).then(|| peaks.into_boxed_slice())
    }
}

impl crate::app::KinewrightApp {
    pub(crate) fn sample_peaks(
        &mut self,
        ctx: &egui::Context,
        analysis: &dyn Analysis,
        asset: &MediaAsset,
        audio: &SampleAudio,
    ) -> Option<SampleView> {
        self.visual_cache.bind(analysis);
        if audio.source.is_empty()
            || audio.source.end > audio.decoded_frames
            || !asset.source_fingerprint.is_verified()
            || self.visual_cache.blocked_paths.contains(&asset.path)
        {
            return None;
        }
        let inputs = if self.visual_cache.authority.is_none() {
            let inputs = self.focused().studio.manual_inputs.clone();
            let inputs = self.visual_cache.samples.bind_studio(inputs)?;
            if inputs.document().asset(asset.id) != Some(asset) {
                return None;
            }
            Some(inputs)
        } else {
            None
        };
        let overview = self.visual_cache.samples.overview(asset, audio);
        let main = self.sample_range(ctx, asset, |_| Some(overview), inputs.as_ref())?;
        let edges = [true, false].map(|opening| {
            self.sample_range(
                ctx,
                asset,
                |cache| {
                    let SampleState::Ready(current) = &cache.entries.get(&overview)?.state else {
                        return None;
                    };
                    let covered = current.coverage(audio);
                    let source = if opening {
                        audio.source.start..covered.start
                    } else {
                        covered.end..audio.source.end
                    };
                    (!source.is_empty())
                        .then(|| SampleKey::new(asset.id, audio.decoded_frames, source))
                },
                inputs.as_ref(),
            )
        });
        Some(SampleView { main, edges })
    }

    fn sample_range(
        &mut self,
        ctx: &egui::Context,
        asset: &MediaAsset,
        lookup: impl Fn(&SampleCache) -> Option<SampleKey>,
        inputs: Option<&Arc<PlaybackInputs>>,
    ) -> Option<Arc<SamplePeaks>> {
        let pass = ctx.cumulative_pass_nr();
        let cache = &mut self.visual_cache.samples;
        let (key, work) = loop {
            let key = lookup(cache)?;
            let previous =
                if let Some(entry) = cache.entries.get_mut(&key).filter(|e| e.asset == *asset) {
                    entry.last_pass = pass;
                    match &entry.state {
                        SampleState::Ready(peaks) => return Some(Arc::clone(peaks)),
                        SampleState::Unavailable => return None,
                        SampleState::Recheck(peaks) => Some(Arc::clone(peaks)),
                    }
                } else {
                    None
                };
            if cache.pending.is_some() {
                return None;
            }
            let work = if let Some(previous) = previous {
                SampleWork::Verify(previous)
            } else {
                cache.entries.remove(&key);
                let width = cache.reserve(asset, key.end - key.start, pass)?;
                // Reserving an edge can merge the overview buckets. Recompute
                // the cut before any verification or decoding starts.
                if lookup(cache) != Some(key) {
                    continue;
                }
                cache.entries.insert(
                    key,
                    SampleEntry {
                        asset: asset.clone(),
                        last_pass: pass,
                        state: SampleState::Unavailable,
                    },
                );
                SampleWork::Decode { width }
            };
            break (key, work);
        };
        let request = SampleRequest {
            media: self.focused().media().session?,
            project: Arc::clone(&self.focused().document),
            inputs: inputs.cloned(),
            asset: asset.clone(),
            key,
            work,
        };
        let render = Arc::clone(&self.comparison_cache.render);
        let (tx, reply) = crossbeam_channel::bounded(1);
        let cancel = AgentCancel::default();
        let signal = cancel.clone();
        let ctx = ctx.clone();
        let worker = self.spawn_media_worker("kinewright-timeline-peaks", move || {
            let peaks = signal.scope(|| request.read(&render));
            if tx.send(peaks).is_ok() {
                ctx.request_repaint();
            }
        });
        if worker.is_ok() {
            self.visual_cache.samples.pending = Some(SampleJob { key, cancel, reply });
        } else if let Some(entry) = self.visual_cache.samples.entries.get_mut(&key) {
            entry.state = SampleState::Unavailable;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c2_r4_visual_cache_rebinds_equal_paths_and_drops_revoked_pixels() {
        use kinewright_core::{Document, MediaSourceOrigin};
        use kinewright_media::{FfmpegMediaEngine, test_support::GeneratedMedia};
        use std::time::{Duration, Instant};

        let source = GeneratedMedia::ffmpeg(
            "c2-r4-ui-cache",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=red:s=64x64:r=30",
                "-t",
                "0.2",
                "-c:v",
                "mpeg4",
            ],
            "avi",
        );
        let engine = Arc::new(
            FfmpegMediaEngine::new_with_test_data_dir(
                FfmpegMediaEngine::test_gpu_context().unwrap(),
                kinewright_media::test_support::TempDirectory::new("dq1-test-engine"),
            )
            .unwrap(),
        );
        let origin_a = MediaSourceOrigin::new_project();
        let origin_b = MediaSourceOrigin::new_project();
        let a = engine.legacy_media(
            origin_a.legacy_media().unwrap(),
            Arc::new(Document::default()),
        );
        let grant_b = origin_b.legacy_media().unwrap();
        let b = engine.legacy_media(grant_b.clone(), Arc::new(Document::default()));
        let asset = a.probe(source.path()).unwrap();
        let ctx = egui::Context::default();
        let mut cache = VisualCache::new(a.visual_asset_results());
        for media in [&*a, &*b] {
            assert!(
                cache.thumbnail(media, &asset, TimeCode::ZERO, 64).is_none(),
                "C2_R4_UI_CACHE_NEVER_SHARES_ANOTHER_AUTHORITYS_PIXELS"
            );
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                assert!(cache.poll(&ctx).is_empty());
                if cache.thumbnail(media, &asset, TimeCode::ZERO, 64).is_some() {
                    break;
                }
                assert!(Instant::now() < deadline, "native thumbnail did not arrive");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        for frame in [TimeCode(2), TimeCode::ZERO] {
            assert!(
                cache
                    .story_thumbnail(&*b, &asset, frame, StoryRequest::AllowDecode)
                    .is_none()
            );
            let deadline = Instant::now() + Duration::from_secs(30);
            while cache
                .story_thumbnail(&*b, &asset, frame, StoryRequest::CachedOnly)
                .is_none()
            {
                assert!(Instant::now() < deadline, "story thumbnail did not arrive");
                std::thread::sleep(Duration::from_millis(5));
                assert!(cache.poll(&ctx).is_empty());
            }
        }
        for (at, expected) in [(TimeCode(2), TimeCode(2)), (TimeCode(-1), TimeCode::ZERO)] {
            assert!(
                cache
                    .story_thumbnail(&*b, &asset, at, StoryRequest::CachedOnly)
                    .is_some()
            );
            assert_eq!(cache.thumbnail_order.back().unwrap().1, expected);
        }
        assert!(cache.thumbnail(&*b, &asset, TimeCode(1), 64).is_none());
        let deadline = Instant::now() + Duration::from_secs(30);
        while cache.results.is_empty() {
            assert!(
                Instant::now() < deadline,
                "queued native thumbnail did not arrive"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        origin_b.revoke_legacy_media();
        assert!(cache.poll_scoped(&ctx, &*b).is_empty());
        assert!(
            cache.thumbnail(&*b, &asset, TimeCode::ZERO, 64).is_none(),
            "revoked authority cannot serve retained UI pixels"
        );
        assert!(cache.thumbnails.is_empty());
        assert!(cache.waveforms.is_empty());
    }

    fn texture(ctx: &egui::Context, name: &str) -> egui::TextureHandle {
        ctx.load_texture(
            name,
            egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]),
            egui::TextureOptions::LINEAR,
        )
    }

    fn waveform(path: &std::path::Path, hash: &str, request_generation: u64) -> Arc<WaveformData> {
        Arc::new(WaveformData {
            asset: AssetId(1),
            request_generation,
            path: path.to_path_buf(),
            content_sha256: hash.to_owned(),
            source_fps: kinewright_core::Rational::new(24, 1).expect("valid fps"),
            source_frames: TimeCode(10),
            peaks: Vec::new(),
        })
    }

    #[test]
    fn thumbnail_lru_never_exceeds_entry_bound() {
        let (_tx, rx) = crossbeam_channel::bounded(1);
        let mut cache = VisualCache::new(rx);
        let ctx = egui::Context::default();
        for index in 0..=MAX_THUMBNAIL_FILES {
            let key: ThumbKey = (
                PathBuf::from(format!("clip-{index}.mp4")),
                TimeCode::ZERO,
                1,
            );
            let texture = ctx.load_texture(
                format!("test-thumbnail-{index}"),
                egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]),
                egui::TextureOptions::LINEAR,
            );
            cache
                .thumbnails
                .insert(key.clone(), CachedTexture { texture, bytes: 4 });
            cache.thumbnail_bytes += 4;
            cache.touch_thumbnail(&key);
        }

        cache.enforce_thumbnail_bounds();

        assert_eq!(cache.thumbnails.len(), MAX_THUMBNAIL_FILES);
        assert_eq!(cache.thumbnail_order.len(), MAX_THUMBNAIL_FILES);
    }

    #[test]
    fn invalidate_path_drops_all_visual_state_for_only_that_source() {
        let (_tx, rx) = crossbeam_channel::bounded(1);
        let mut cache = VisualCache::new(rx);
        let ctx = egui::Context::default();
        let stale_path = PathBuf::from("replaced.mov");
        let retained_path = PathBuf::from("other.mov");
        let stale_key = (stale_path.clone(), TimeCode::ZERO, 64);
        let stale_pending_key = (stale_path.clone(), TimeCode(1), 64);
        let retained_key = (retained_path.clone(), TimeCode::ZERO, 64);

        cache
            .waveforms
            .insert(stale_path.clone(), waveform(&stale_path, "stale", 0));
        cache.requested_waveforms.insert(stale_path.clone());
        cache.failed_waveforms.insert(stale_path.clone());
        cache.thumbnails.insert(
            stale_key.clone(),
            CachedTexture {
                texture: texture(&ctx, "stale-thumbnail"),
                bytes: 4,
            },
        );
        cache.thumbnails.insert(
            retained_key.clone(),
            CachedTexture {
                texture: texture(&ctx, "retained-thumbnail"),
                bytes: 4,
            },
        );
        cache.thumbnail_bytes = 8;
        cache.requested_thumbnails.insert(stale_pending_key.clone());
        cache.failed_thumbnails.insert(stale_pending_key.clone());
        cache.thumbnail_order.push_back(stale_key.clone());
        cache.thumbnail_order.push_back(stale_pending_key);
        cache.thumbnail_order.push_back(retained_key.clone());

        cache.invalidate_path(&stale_path);

        assert!(!cache.waveforms.contains_key(&stale_path));
        assert!(!cache.requested_waveforms.contains(&stale_path));
        assert!(!cache.failed_waveforms.contains(&stale_path));
        assert!(!cache.thumbnails.contains_key(&stale_key));
        assert!(cache.thumbnails.contains_key(&retained_key));
        assert!(
            cache
                .requested_thumbnails
                .iter()
                .all(|(path, _, _)| path != &stale_path)
        );
        assert!(
            cache
                .failed_thumbnails
                .iter()
                .all(|(path, _, _)| path != &stale_path)
        );
        assert!(
            cache
                .thumbnail_order
                .iter()
                .all(|(path, _, _)| path != &stale_path)
        );
        assert_eq!(cache.thumbnail_bytes, 4);
    }

    #[test]
    fn blocked_path_drops_late_results_until_an_online_identity_unblocks_it() {
        let (tx, rx) = crossbeam_channel::bounded(8);
        let mut cache = VisualCache::new(rx);
        let ctx = egui::Context::default();
        let blocked_path = PathBuf::from("replaced.mov");
        let sibling_path = PathBuf::from("other.mov");
        let thumbnail_key = kinewright_core::ThumbnailKey {
            asset: AssetId(1),
            source_at: TimeCode::ZERO,
            max_width: 64,
        };

        let stale_generation = cache.generation(&blocked_path);
        cache.block_path(&blocked_path);
        tx.send(VisualAssetResult::Waveform(waveform(
            &blocked_path,
            "late-stale",
            stale_generation,
        )))
        .expect("send late waveform");
        tx.send(VisualAssetResult::Thumbnail(
            kinewright_core::ThumbnailFrame {
                key: thumbnail_key,
                request_generation: stale_generation,
                path: blocked_path.clone(),
                image: Arc::new(kinewright_core::RgbaImage {
                    width: 1,
                    height: 1,
                    pixels: vec![0, 0, 0, 255],
                }),
            },
        ))
        .expect("send late thumbnail");
        tx.send(VisualAssetResult::Failed {
            asset: AssetId(1),
            request_generation: stale_generation,
            path: blocked_path.clone(),
            request: VisualRequestKind::Waveform,
            message: "late failure".to_owned(),
        })
        .expect("send late failure");
        tx.send(VisualAssetResult::Waveform(waveform(
            &sibling_path,
            "sibling",
            cache.generation(&sibling_path),
        )))
        .expect("send sibling waveform");

        assert!(cache.poll(&ctx).is_empty());
        assert!(!cache.waveforms.contains_key(&blocked_path));
        assert!(cache.waveforms.contains_key(&sibling_path));
        assert!(
            cache
                .thumbnails
                .keys()
                .all(|(path, _, _)| path != &blocked_path)
        );
        assert!(!cache.failed_waveforms.contains(&blocked_path));

        cache.invalidate_and_unblock_path(&blocked_path);
        tx.send(VisualAssetResult::Waveform(waveform(
            &blocked_path,
            "fresh",
            cache.generation(&blocked_path),
        )))
        .expect("send fresh waveform");
        assert!(cache.poll(&ctx).is_empty());
        assert_eq!(
            cache
                .waveforms
                .get(&blocked_path)
                .map(|waveform| waveform.content_sha256.as_str()),
            Some("fresh")
        );
    }

    #[test]
    fn stale_generation_delivered_after_same_path_unblock_cannot_repopulate_cache() {
        let (tx, rx) = crossbeam_channel::bounded(8);
        let mut cache = VisualCache::new(rx);
        let ctx = egui::Context::default();
        let path = PathBuf::from("restored.mov");
        let key = kinewright_core::ThumbnailKey {
            asset: AssetId(1),
            source_at: TimeCode::ZERO,
            max_width: 64,
        };
        let stale_generation = cache.generation(&path);

        cache.block_path(&path);
        cache.invalidate_and_unblock_path(&path);
        let current_generation = cache.generation(&path);
        assert!(current_generation > stale_generation);
        let app_key = (path.clone(), TimeCode::ZERO, 64);
        cache.requested_waveforms.insert(path.clone());
        cache.requested_thumbnails.insert(app_key.clone());

        tx.send(VisualAssetResult::Waveform(waveform(
            &path,
            "stale",
            stale_generation,
        )))
        .expect("send stale waveform");
        tx.send(VisualAssetResult::Thumbnail(
            kinewright_core::ThumbnailFrame {
                key,
                request_generation: stale_generation,
                path: path.clone(),
                image: Arc::new(kinewright_core::RgbaImage {
                    width: 1,
                    height: 1,
                    pixels: vec![255, 0, 0, 255],
                }),
            },
        ))
        .expect("send stale thumbnail");
        tx.send(VisualAssetResult::Failed {
            asset: AssetId(1),
            request_generation: stale_generation,
            path: path.clone(),
            request: VisualRequestKind::Waveform,
            message: "stale failure".to_owned(),
        })
        .expect("send stale failure");

        assert!(cache.poll(&ctx).is_empty());
        assert!(cache.requested_waveforms.contains(&path));
        assert!(cache.requested_thumbnails.contains(&app_key));
        assert!(!cache.failed_waveforms.contains(&path));
        assert!(!cache.waveforms.contains_key(&path));
        assert!(!cache.thumbnails.contains_key(&app_key));

        tx.send(VisualAssetResult::Waveform(waveform(
            &path,
            "fresh",
            current_generation,
        )))
        .expect("send fresh waveform");
        tx.send(VisualAssetResult::Thumbnail(
            kinewright_core::ThumbnailFrame {
                key,
                request_generation: current_generation,
                path: path.clone(),
                image: Arc::new(kinewright_core::RgbaImage {
                    width: 1,
                    height: 1,
                    pixels: vec![0, 255, 0, 255],
                }),
            },
        ))
        .expect("send fresh thumbnail");

        assert!(cache.poll(&ctx).is_empty());
        assert_eq!(
            cache
                .waveforms
                .get(&path)
                .map(|waveform| waveform.content_sha256.as_str()),
            Some("fresh")
        );
        assert!(cache.thumbnails.contains_key(&app_key));
        assert!(!cache.requested_waveforms.contains(&path));
        assert!(!cache.requested_thumbnails.contains(&app_key));
        assert!(!cache.failed_waveforms.contains(&path));
    }
}
