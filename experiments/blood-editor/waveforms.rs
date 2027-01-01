use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use kinewright_core::{
    AUDIO_EDIT_RATE, AssetId, AudioSampleSpan, AutomationCurve, Clip, ClipId, Document, MediaAsset,
    MediaKind, TimeCode, VisualAssetResult, VisualRequestKind, WaveformData, frame_to_samples,
};

#[derive(Default)]
pub(super) struct Waveforms {
    preview: Option<(ClipId, AutomationCurve)>,
    next: u64,
    retry: Option<Instant>,
    pending: Option<(u64, MediaAsset)>,
    cache: HashMap<AssetId, (MediaAsset, Option<Arc<WaveformData>>)>,
    view: Option<(u64, u64)>,
    pub source: Vec<u16>,
    pub missing: bool,
    pub strips: Vec<Strip>,
}

#[derive(Default)]
pub(super) struct Strip {
    pub bars: Vec<(u16, i64)>,
    pub keys: Vec<(i64, i64)>,
    pub editable: bool,
}

fn magnitude(wave: &WaveformData, start: usize, end: usize) -> u16 {
    wave.peaks[start..end]
        .iter()
        .map(|p| p.minimum.unsigned_abs().max(p.maximum.unsigned_abs()))
        .max()
        .unwrap_or_default()
}

fn overview(wave: &WaveformData) -> Vec<u16> {
    let count = wave.peaks.len().min(384);
    let edge = |n| wave.peaks.len() * n / count;
    (0..count)
        .map(|i| magnitude(wave, edge(i), edge(i + 1)))
        .collect()
}

impl Waveforms {
    pub fn reset(&mut self) {
        *self = Self {
            next: self.next,
            ..Self::default()
        };
    }

    pub fn invalidate(&mut self) {
        self.view = None;
    }

    pub fn cue(&mut self, source: Option<AssetId>) {
        if let Some(id) = source
            && matches!(self.cache.get(&id), Some((_, None)))
        {
            self.cache.remove(&id);
        }
        self.invalidate();
    }

    pub fn preview(&mut self, clip: ClipId, curve: AutomationCurve) {
        self.preview = Some((clip, curve));
        self.invalidate();
    }

    pub fn clear_preview(&mut self) {
        if self.preview.take().is_some() {
            self.invalidate();
        }
    }

    pub fn receive(&mut self, result: VisualAssetResult) {
        let Some((token, asset)) = &self.pending else {
            return;
        };
        let ready = match result {
            VisualAssetResult::Waveform(wave)
                if wave.request_generation == *token
                    && wave.asset == asset.id
                    && wave.path == asset.path =>
            {
                (wave.source_fps == asset.fps
                    && wave.source_frames == asset.duration
                    && asset.source_fingerprint.content_sha256.as_ref()
                        == Some(&wave.content_sha256)
                    && !wave.peaks.is_empty())
                .then_some(wave)
            }
            VisualAssetResult::Failed {
                asset: id,
                path,
                request_generation,
                request: VisualRequestKind::Waveform,
                message,
            } if *token == request_generation && id == asset.id && path == asset.path => {
                eprintln!("Waveform unavailable: {message}");
                None
            }
            _ => return,
        };
        let (_, asset) = self.pending.take().unwrap();
        self.cache.insert(asset.id, (asset, ready));
        self.invalidate();
    }

    fn get(
        &mut self,
        asset: &MediaAsset,
        request: &mut impl FnMut(MediaAsset, u64) -> bool,
    ) -> Option<Arc<WaveformData>> {
        if let Some((old, data)) = self.cache.get(&asset.id)
            && old == asset
        {
            return data.clone();
        }
        if self.pending.is_none() && self.retry.is_none() && asset.source_fingerprint.is_verified()
        {
            self.next += 1;
            if request(asset.clone(), self.next) {
                self.pending = Some((self.next, asset.clone()));
            } else {
                self.retry = Some(Instant::now() + Duration::from_millis(250));
            }
        }
        None
    }

    pub fn refresh(
        &mut self,
        doc: &Document,
        source: Option<&MediaAsset>,
        first: u64,
        span: u64,
        mut request: impl FnMut(MediaAsset, u64) -> bool,
    ) -> bool {
        if self.retry.is_some_and(|at| Instant::now() >= at) {
            self.retry = None;
            self.invalidate();
        }
        if span == 0 || self.view == Some((first, span)) {
            return false;
        }
        self.view = Some((first, span));
        self.cache
            .retain(|id, (known, _)| doc.asset(*id) == Some(known));
        self.source.clear();
        self.missing = false;
        if let Some(asset) = source.filter(|a| a.kind == MediaKind::Audio) {
            if let Some(data) = self.get(asset, &mut request) {
                self.source = overview(&data);
            } else {
                self.missing =
                    !asset.source_fingerprint.is_verified() || self.cache.contains_key(&asset.id);
            }
        }
        self.strips.clear();
        for clip in doc.tracks.iter().flat_map(|t| &t.clips) {
            let strip = self.strip(doc, clip, first, span, &mut request);
            self.strips.push(strip.unwrap_or_default());
        }
        true
    }

    fn strip(
        &mut self,
        doc: &Document,
        clip: &Clip,
        first: u64,
        span: u64,
        request: &mut impl FnMut(MediaAsset, u64) -> bool,
    ) -> Option<Strip> {
        let base = clip.timeline_start.0 as u64;
        if base >= first.saturating_add(span)
            || !clip.plays_in_real_time()
            || !doc.clip_plays_media(clip)
        {
            return None;
        }
        let start = base.max(first);
        let end = (base + doc.clip_duration(clip).ok()?.0 as u64).min(first.saturating_add(span));
        if end <= start {
            return None;
        }
        let asset = doc.asset(clip.asset)?;
        let samples = doc.timeline().audio_samples(clip).ok()?;
        let wave = self.get(asset, request);
        let length = frame_to_samples(asset.duration, AUDIO_EDIT_RATE, asset.fps);
        let count = (768u128 * u128::from(end - start)).div_ceil(u128::from(span)) as u64;
        let from = frame_to_samples(TimeCode(start as i64), AUDIO_EDIT_RATE, doc.fps);
        let until = frame_to_samples(TimeCode(end as i64), AUDIO_EDIT_RATE, doc.fps);
        let count = count.min((until - from).max(1));
        let edge =
            |n| from + ((u128::from(until - from) * u128::from(n)) / u128::from(count)) as u64;
        let curve = match &self.preview {
            Some((id, curve)) if *id == clip.id => Some(curve),
            _ => clip.audio_gain_curve.as_deref(),
        };
        let mut strip = Strip {
            editable: clip.sample_audio().is_none(),
            ..Strip::default()
        };
        for i in 0..count {
            let peak = wave.as_ref().map_or(0, |w| {
                peak_between(w, length, &samples, edge(i), edge(i + 1))
            });
            let offset =
                ((u128::from(2 * i + 1) * u128::from(end - start)) / u128::from(2 * count)) as u64;
            let at = TimeCode((start - base + offset) as i64);
            let gain = curve
                .and_then(|c| c.value_at(at))
                .unwrap_or(i64::from(clip.audio_gain_tenth_db));
            strip.bars.push((peak, gain));
        }
        if let Some(curve) = curve {
            for key in &curve.keyframes {
                let at = base + key.at.0 as u64;
                if (start..end).contains(&at) {
                    strip.keys.push((at as i64, key.value));
                }
            }
        }
        Some(strip)
    }
}

fn peak_between(
    wave: &WaveformData,
    length: u64,
    samples: &AudioSampleSpan,
    from: u64,
    to: u64,
) -> u16 {
    let source = |sample: u64| {
        samples
            .source_start
            .saturating_add(
                sample
                    .min(samples.project_end)
                    .saturating_sub(samples.project_start),
            )
            .min(samples.source_end)
            .min(length)
    };
    let left = source(from);
    let right = source(to);
    if right <= left {
        return 0;
    }
    let numerator = |sample| u128::from(sample) * wave.peaks.len() as u128;
    let start = numerator(left) / u128::from(length);
    let end = numerator(right).div_ceil(u128::from(length));
    magnitude(wave, start as usize, end as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut;
    use kinewright_core::{MediaSourceFingerprint, WaveformPeak};

    fn recording() -> Document {
        let mut doc = cut::tests::linked();
        doc.media_pool[0].source_fingerprint = MediaSourceFingerprint {
            content_sha256: Some("ab".repeat(32)),
            byte_len: Some(4096),
        };
        doc
    }

    fn result(asset: &MediaAsset, token: u64) -> WaveformData {
        let mut peaks = vec![
            WaveformPeak {
                minimum: -3,
                maximum: 7
            };
            800
        ];
        peaks[440].maximum = 9000;
        peaks[799].minimum = i16::MIN;
        WaveformData {
            asset: asset.id,
            path: asset.path.clone(),
            request_generation: token,
            source_fps: asset.fps,
            source_frames: asset.duration,
            content_sha256: asset.source_fingerprint.content_sha256.clone().unwrap(),
            peaks,
        }
    }

    #[test]
    fn peaks_follow_source_time_through_scroll_and_slip_without_decoding_twice() {
        let mut doc = recording();
        doc.media_pool[0].kind = MediaKind::Audio;
        doc.tracks.remove(0);
        let mut w = Waveforms::default();
        let asset = &doc.media_pool[0];
        let mut requests = vec![];
        w.refresh(&doc, None, 0, 70, |a, t| {
            requests.push((a, t));
            true
        });
        assert_eq!(requests, [(asset.clone(), 1)]);
        assert!(!w.refresh(&doc, None, 0, 70, |_, _| unreachable!()));
        w.refresh(&doc, Some(asset), 30, 10, |_, _| unreachable!());
        w.receive(VisualAssetResult::Waveform(Arc::new(result(asset, 1))));
        w.refresh(&doc, Some(asset), 30, 10, |_, _| unreachable!());
        assert_eq!(w.source.len(), 384);
        assert_eq!(w.source[0], 7);
        assert_eq!(w.source[383], 32768);
        assert_eq!(w.strips[0].bars[0].0, 9000);
        assert_eq!(w.strips[0].bars[767].0, 7);
        doc.tracks[0].clips[0].source_range = TimeCode(101)..TimeCode(131);
        w.invalidate();
        w.refresh(&doc, None, 30, 10, |_, _| unreachable!());
        assert!(w.strips[0].bars.iter().all(|b| b.0 == 7));
        w.refresh(&doc, None, 28, 10, |_, _| unreachable!());
        assert_eq!(w.strips[0].bars[0].0, 9000);
    }

    #[test]
    fn a_full_queue_retries_once_available_and_a_replaced_asset_gets_new_peaks() {
        let mut doc = recording();
        let mut w = Waveforms::default();
        w.refresh(&doc, None, 0, 70, |_, _| false);
        assert!(w.pending.is_none());
        assert!(w.retry.is_some());
        w.retry = Some(Instant::now());
        w.refresh(&doc, None, 0, 70, |_, _| true);
        let old = result(&doc.media_pool[0], 2);
        doc.media_pool[0].source_fingerprint.content_sha256 = Some("de".repeat(32));
        w.receive(VisualAssetResult::Waveform(Arc::new(old)));
        w.refresh(&doc, None, 0, 70, |_, t| {
            assert_eq!(t, 3);
            true
        });
        assert!(w.strips[1].bars.iter().all(|b| b.0 == 0));
        w.receive(VisualAssetResult::Waveform(Arc::new(result(
            &doc.media_pool[0],
            3,
        ))));
        w.refresh(&doc, None, 0, 70, |_, _| unreachable!());
        assert_eq!(w.strips[1].bars.iter().map(|b| b.0).max(), Some(9000));
    }

    #[test]
    fn linked_audio_shares_one_request_and_rejects_foreign_or_stale_results() {
        let mut doc = recording();
        let mut w = Waveforms::default();
        let refresh = |w: &mut Waveforms, doc: &Document| w.refresh(doc, None, 0, 70, |_, _| true);
        refresh(&mut w, &doc);
        assert!(w.strips[0].bars.is_empty());
        assert!(!w.strips[1].bars.is_empty());
        let a = &doc.media_pool[0];
        let failure = |request_generation| VisualAssetResult::Failed {
            asset: a.id,
            path: a.path.clone(),
            request_generation,
            request: VisualRequestKind::Waveform,
            message: "Decode failed".into(),
        };
        w.receive(failure(0));
        w.receive(VisualAssetResult::Waveform(Arc::new(result(a, 0))));
        assert!(!refresh(&mut w, &doc));
        let mut wrong = result(a, 1);
        wrong.content_sha256.clear();
        w.receive(VisualAssetResult::Waveform(Arc::new(wrong)));
        refresh(&mut w, &doc);
        assert_eq!(w.strips[1].bars.iter().map(|b| b.0).max(), Some(0));
        assert!(w.pending.is_none());
        doc.media_pool[0].source_fingerprint.byte_len = Some(123);
        w.invalidate();
        refresh(&mut w, &doc);
        w.receive(VisualAssetResult::Failed {
            request: VisualRequestKind::Waveform,
            asset: doc.media_pool[0].id,
            path: doc.media_pool[0].path.clone(),
            request_generation: 2,
            message: "Decode failed".into(),
        });
        refresh(&mut w, &doc);
        assert!(w.pending.is_none());
        assert_eq!(w.next, 2);
        w.cue(Some(doc.media_pool[0].id));
        refresh(&mut w, &doc);
        assert_eq!(w.next, 3);
        w.receive(VisualAssetResult::Waveform(Arc::new(result(
            &doc.media_pool[0],
            3,
        ))));
        w.cue(Some(doc.media_pool[0].id));
        refresh(&mut w, &doc);
        assert_eq!(w.strips[1].bars.iter().map(|b| b.0).max(), Some(9000));
        assert_eq!(w.next, 3);
    }
}
