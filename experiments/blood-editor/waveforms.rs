use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use kinewright_core::{
    AUDIO_EDIT_RATE, AssetId, AudioSampleSpan, AutomationCurve, Clip, ClipId, Document,
    MILLI_FRAMES, MediaAsset, MediaKind, TimeCode, TimeRemap, VisualAssetResult, VisualRequestKind,
    WaveformData, frame_to_samples,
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
        if base >= first.saturating_add(span) || !doc.clip_plays_media(clip) {
            return None;
        }
        let start = base.max(first);
        let clip_end = base + doc.clip_duration(clip).ok()?.0 as u64;
        let end = clip_end.min(first.saturating_add(span));
        if end <= start {
            return None;
        }
        let asset = doc.asset(clip.asset)?;
        let samples = AudioSampleSpan::for_run(
            clip,
            &(clip.timeline_start..TimeCode(clip_end as i64)),
            doc.fps,
            &clip.source_range,
            asset.fps,
            AUDIO_EDIT_RATE,
        );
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
                if let Some(remap) = clip.time_remap.as_deref() {
                    let local = (start - base) * count + (end - start) * i;
                    remap_peak(w, remap, local, local + end - start, count)
                } else {
                    peak_between(
                        w,
                        length,
                        &samples,
                        clip.speed_percent,
                        edge(i),
                        edge(i + 1),
                    )
                }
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
    speed: u32,
    from: u64,
    to: u64,
) -> u16 {
    let source = |sample: u64| {
        let elapsed = sample
            .min(samples.project_end)
            .saturating_sub(samples.project_start);
        samples
            .source_start
            .saturating_add(elapsed.saturating_mul(u64::from(speed)) / 100)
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

fn remap_peak(wave: &WaveformData, remap: &TimeRemap, from: u64, to: u64, unit: u64) -> u16 {
    let frames = TimeCode((from / unit) as i64)..TimeCode(to.div_ceil(unit) as i64);
    let mut start = from;
    let mut peak = 0;
    for hold in remap.held_intervals(frames) {
        let end = hold.start.0 as u64 * unit;
        if start < end {
            peak = peak.max(moving_peak(wave, remap, start, end, unit));
        }
        start = hold.end.0 as u64 * unit;
    }
    if start < to {
        peak = peak.max(moving_peak(wave, remap, start, to, unit));
    }
    peak
}

fn moving_peak(wave: &WaveformData, remap: &TimeRemap, from: u64, to: u64, unit: u64) -> u16 {
    let position = |at: u64| {
        let frame = (at / unit) as i64;
        let mix = i128::from(at % unit);
        let interpolate = |start| {
            i128::from(remap.position(TimeCode(start))) * (i128::from(unit) - mix)
                + i128::from(remap.position(TimeCode(start + 1))) * mix
        };
        let current = interpolate(frame);
        let previous = if remap.holds_at(TimeCode(frame - 1)) {
            i128::from(remap.position(TimeCode(frame))) * i128::from(unit)
        } else {
            interpolate(frame - 1)
        };
        (current.max(previous), current.cmp(&previous))
    };
    let bounds = |start: u64, end: u64| {
        let (low, high) = remap.audio_bounds(TimeCode(start as i64), TimeCode(end as i64));
        (
            i128::from(low) * i128::from(unit),
            i128::from(high) * i128::from(unit),
        )
    };
    let partial = |start, end| {
        let (a, before) = position(start);
        let (b, after) = position(end);
        let mut low = a.min(b);
        if !before.is_eq() && before.reverse() == after {
            low = low.min(bounds(start / unit, end.div_ceil(unit)).0);
        }
        (low, a.max(b))
    };
    let first = from.div_ceil(unit);
    let last = to / unit;
    let (low, high) = if first > last {
        partial(from, to)
    } else {
        let (mut low, mut high) = bounds(first, last);
        for (a, b) in [(from, first * unit), (last * unit, to)] {
            if a < b {
                let (start, end) = partial(a, b);
                low = low.min(start);
                high = high.max(end);
            }
        }
        (low, high)
    };
    let length = i128::from(wave.source_frames.0) * i128::from(MILLI_FRAMES) * i128::from(unit);
    if low == high || length <= 0 {
        return 0;
    }
    let index = |at: i128| at.clamp(0, length) * wave.peaks.len() as i128;
    let start = index(low) / length;
    let end = (index(high) + length - 1) / length;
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
    fn retimed_peaks_follow_speed_direction_and_hold_intervals() {
        let mut doc = recording();
        doc.tracks.remove(0);
        let mut w = Waveforms::default();
        w.refresh(&doc, None, 0, 70, |_, _| true);
        w.receive(VisualAssetResult::Waveform(Arc::new(result(
            &doc.media_pool[0],
            1,
        ))));
        doc.tracks[0].clips[0].speed_percent = 200;
        let mut peaks = |doc: &Document, start| {
            w.invalidate();
            w.refresh(doc, None, start, 1, |_, _| unreachable!());
            assert!(w.strips[0].editable);
            w.strips[0].bars.iter().map(|bar| bar.0).max().unwrap()
        };
        assert_eq!(peaks(&doc, 19), 7);
        assert_eq!(peaks(&doc, 20), 9000);
        let mut line = kinewright_core::SpeedLine::of(&doc, &doc.tracks[0].clips[0]).unwrap();
        assert!(line.freeze(TimeCode(5), 10));
        line.reverse().unwrap();
        doc.tracks[0].clips[0].time_remap = Some(Box::new(line.remap()));
        assert_eq!(peaks(&doc, 28), 7);
        assert_eq!(peaks(&doc, 29), 9000);
        assert_eq!(peaks(&doc, 39), 0);
    }

    #[test]
    fn one_bar_omits_held_jumps_and_includes_subframe_turns() {
        use kinewright_core::{FrameSampling, Keyframe, KeyframeInterpolation::Hold};
        let mut wave = result(&recording().media_pool[0], 1);
        wave.peaks[2].maximum = 3000;
        let mut remap = TimeRemap {
            curve: AutomationCurve {
                keyframes: [(0, 30), (30, 0), (60, 30)]
                    .map(|(at, value)| Keyframe {
                        at: TimeCode(at),
                        value: value * MILLI_FRAMES,
                        interpolation: Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    })
                    .to_vec(),
                motion: None,
            },
            duration: TimeCode(60),
            sampling: FrameSampling::Nearest,
            fractions: None,
        };
        assert_eq!(remap_peak(&wave, &remap, 0, 60, 1), 0);
        for key in &mut remap.curve.keyframes {
            key.interpolation = kinewright_core::KeyframeInterpolation::Linear;
        }
        for (start, end) in [(121, 123), (120, 123), (121, 124)] {
            assert_eq!(
                remap_peak(&wave, &remap, start, end, 4),
                3000,
                "{start}..{end}"
            );
        }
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
