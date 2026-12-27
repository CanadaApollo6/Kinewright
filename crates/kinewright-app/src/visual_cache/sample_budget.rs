use std::mem::{size_of, size_of_val};

use super::{
    Arc, MediaAsset, SampleAudio, SampleCache, SampleEntry, SampleKey, SamplePeaks, SampleState,
    WaveformPeak,
};

const PEAK_BYTES: usize = 32 * 1024 * 1024;
const ENTRY_BYTES: usize = 2 * 1024 * 1024;
const PEAKS_PER_RECORDING: u64 = 262_144;

fn entry_bytes(asset: &MediaAsset) -> usize {
    size_of::<(SampleKey, SampleEntry)>()
        + size_of::<SamplePeaks>()
        + asset.path.as_os_str().len()
        + asset.name.len()
        + asset
            .remote_locator
            .as_ref()
            .map_or(0, |s| s.as_text().len())
        + asset
            .source_fingerprint
            .content_sha256
            .as_ref()
            .map_or(0, String::len)
}

impl SampleState {
    fn bytes(&self) -> usize {
        match self {
            Self::Ready(peaks) | Self::Recheck(peaks) => size_of_val(&*peaks.peaks),
            Self::Unavailable => 0,
        }
    }
}

impl SampleCache {
    pub(super) fn overview(&self, asset: &MediaAsset, audio: &SampleAudio) -> SampleKey {
        let frames = audio.decoded_frames;
        let key = |source| SampleKey::new(asset.id, frames, source);
        let cut = key(audio.source.clone());
        let full = key(0..frames);
        let known = |key| {
            self.entries
                .get(key)
                .is_some_and(|entry| entry.asset == *asset)
        };
        if known(&cut) {
            return cut;
        }
        if frames <= PEAKS_PER_RECORDING && !known(&full) {
            return full;
        }

        // A short trim fits in one exact read. For a long split or slip,
        // keep the largest shared interior and read just the missing ends.
        let length = cut.end - cut.start;
        self.entries
            .range(key(0..0)..key(cut.end..cut.end))
            .filter_map(|(&key, entry)| {
                if key.end <= cut.start {
                    return None;
                }
                let (SampleState::Ready(peaks) | SampleState::Recheck(peaks)) = &entry.state else {
                    return None;
                };
                let covered = peaks.coverage(audio);
                let count = covered.end.saturating_sub(covered.start);
                let reusable =
                    count == length || (length > PEAKS_PER_RECORDING && count > length / 2);
                (reusable && entry.asset == *asset).then_some((count, key))
            })
            .max_by_key(|&(count, _)| count)
            .map_or(cut, |(_, key)| key)
    }

    pub(super) fn reserve(&mut self, asset: &MediaAsset, frames: u64, pass: u64) -> Option<u64> {
        let mut metadata = entry_bytes(asset);
        if metadata > ENTRY_BYTES {
            return None;
        }
        let mut used = 0;
        let mut recording = 0;
        let recording_limit =
            usize::try_from(PEAKS_PER_RECORDING).ok()? * size_of::<WaveformPeak>();
        for entry in self.entries.values() {
            metadata += entry_bytes(&entry.asset);
            used += entry.state.bytes();
            if entry.asset.id == asset.id {
                recording += entry.state.bytes();
            }
        }
        let mut width = frames.div_ceil(PEAKS_PER_RECORDING);
        loop {
            let needed = usize::try_from(frames.div_ceil(width)).ok()? * size_of::<WaveformPeak>();
            let local_pressure = recording + needed > recording_limit;
            if !local_pressure && metadata <= ENTRY_BYTES && used + needed <= PEAK_BYTES {
                return Some(width);
            }
            if let Some((&key, oldest)) = self
                .entries
                .iter()
                .filter(|(_, e)| {
                    metadata > ENTRY_BYTES || !local_pressure || e.asset.id == asset.id
                })
                .filter(|(_, e)| pass.saturating_sub(e.last_pass) > 1)
                .min_by_key(|(_, e)| e.last_pass)
            {
                used -= oldest.state.bytes();
                if oldest.asset.id == asset.id {
                    recording -= oldest.state.bytes();
                }
                metadata -= entry_bytes(&oldest.asset);
                self.entries.remove(&key);
                continue;
            }
            if metadata > ENTRY_BYTES {
                return None;
            }
            let largest = self
                .entries
                .values_mut()
                .filter(|e| !local_pressure || e.asset.id == asset.id)
                .max_by_key(|e| e.state.bytes())?;
            let bytes = largest.state.bytes();
            if needed > bytes {
                width *= 2;
            } else {
                let (SampleState::Ready(peaks) | SampleState::Recheck(peaks)) = &mut largest.state
                else {
                    return None;
                };
                Arc::make_mut(peaks).coarsen();
                let saved = bytes - largest.state.bytes();
                used -= saved;
                if largest.asset.id == asset.id {
                    recording -= saved;
                }
            }
        }
    }
}

impl SamplePeaks {
    fn coarsen(&mut self) {
        let mut peaks = std::mem::take(&mut self.peaks).into_vec();
        for i in 0..peaks.len() / 2 {
            peaks[i] = Self::merge(peaks[2 * i], peaks[2 * i + 1]);
        }
        if !peaks.len().is_multiple_of(2) {
            let last = peaks.len() - 1;
            peaks[last / 2] = peaks[last];
        }
        peaks.truncate(peaks.len().div_ceil(2));
        self.width *= 2;
        self.peaks = peaks.into_boxed_slice();
    }
}

#[cfg(test)]
impl super::VisualCache {
    pub(crate) fn pin_long_recordings(&mut self, asset: &MediaAsset, frames: u64, head: &[i16]) {
        let cache = &mut self.samples;
        for id in 1..=33 {
            let mut asset = asset.clone();
            asset.id = kinewright_core::AssetId(id);
            let width = cache.reserve(&asset, frames, 0).unwrap();
            assert_eq!(width, 48);
            let mut peaks = vec![
                WaveformPeak {
                    minimum: 0,
                    maximum: 0
                };
                usize::try_from(frames / width).unwrap()
            ];
            for (peak, samples) in peaks.iter_mut().zip(head.chunks(48)) {
                peak.minimum = *samples.iter().min().unwrap();
                peak.maximum = *samples.iter().max().unwrap();
            }
            cache.entries.insert(
                SampleKey::new(asset.id, frames, 0..frames),
                SampleEntry {
                    asset,
                    last_pass: 0,
                    state: SampleState::Ready(Arc::new(SamplePeaks {
                        source: 0..frames,
                        width,
                        peaks: peaks.into_boxed_slice(),
                        studio: None,
                    })),
                },
            );
        }
        let key = SampleKey::new(asset.id, frames, 0..frames);
        let mut target = cache.entries.remove(&key).unwrap();
        let merged = cache
            .entries
            .values_mut()
            .find(|entry| matches!(&entry.state, SampleState::Ready(peaks) if peaks.width == 96))
            .unwrap();
        std::mem::swap(&mut target.state, &mut merged.state);
        cache.entries.insert(key, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{AssetId, MediaKind, Rational, TimeCode};

    fn recording(id: u64) -> MediaAsset {
        MediaAsset {
            id: AssetId(id),
            name: format!("track-{id}"),
            path: format!("track-{id}.wav").into(),
            remote_locator: None,
            duration: TimeCode(164),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    #[test]
    fn pinned_peaks_fit_the_byte_budget_and_keep_both_extrema_and_the_odd_tail() {
        let mut cache = SampleCache::default();
        let frames = PEAKS_PER_RECORDING - 1;
        let audio = SampleAudio {
            at: 0,
            source: 0..frames,
            decoded_frames: frames,
            settings: None,
        };
        for id in 1..=33 {
            let asset = recording(id);
            let width = cache.reserve(&asset, frames, 7).unwrap();
            if id <= 32 {
                assert_eq!(width, 1);
            }
            let mut peaks = vec![
                WaveformPeak {
                    minimum: 0,
                    maximum: 0
                };
                usize::try_from(frames.div_ceil(width)).unwrap()
            ];
            peaks[0].maximum = 30_000;
            peaks[usize::try_from(1 / width).unwrap()].minimum = -27_000;
            peaks.last_mut().unwrap().minimum = -31_000;
            let peaks = Arc::new(SamplePeaks {
                source: 0..frames,
                width,
                peaks: peaks.into_boxed_slice(),
                studio: None,
            });
            cache.entries.insert(
                SampleKey::new(asset.id, frames, 0..frames),
                SampleEntry {
                    asset,
                    last_pass: 7,
                    state: SampleState::Ready(peaks),
                },
            );
        }
        assert_eq!(cache.entries.len(), 33);
        let mut bytes = 0;
        for entry in cache.entries.values() {
            let SampleState::Ready(peaks) = &entry.state else {
                panic!("lost a pinned recording")
            };
            bytes += size_of_val(&*peaks.peaks);
            let head = peaks.peak(&audio, 0..2).unwrap();
            assert_eq!((head.minimum, head.maximum), (-27_000, 30_000));
            assert_eq!(
                peaks.peak(&audio, frames - 1..frames).unwrap().minimum,
                -31_000
            );
        }
        assert!(bytes <= 32 * 1024 * 1024);
    }

    #[test]
    fn pinned_excerpts_share_one_recording_budget_and_keep_the_partial_last_bucket() {
        let mut cache = SampleCache::default();
        let asset = recording(1);
        let length = PEAKS_PER_RECORDING - 1;
        let frames = 3 * length;
        for start in [1, length + 1] {
            let source = start..start + length;
            let width = cache.reserve(&asset, length, 7).unwrap();
            let mut peaks = vec![
                WaveformPeak {
                    minimum: 0,
                    maximum: 0
                };
                usize::try_from(length.div_ceil(width)).unwrap()
            ];
            peaks.last_mut().unwrap().minimum = -30_000;
            cache.entries.insert(
                SampleKey::new(asset.id, frames, source.clone()),
                SampleEntry {
                    asset: asset.clone(),
                    last_pass: 7,
                    state: SampleState::Ready(Arc::new(SamplePeaks {
                        source,
                        width,
                        peaks: peaks.into_boxed_slice(),
                        studio: None,
                    })),
                },
            );
        }
        let mut total = 0;
        assert_eq!(cache.entries.len(), 2);
        for entry in cache.entries.values() {
            let SampleState::Ready(peaks) = &entry.state else {
                panic!("lost a pinned excerpt")
            };
            total += peaks.peaks.len();
            let end = peaks.source.end;
            let audio = SampleAudio {
                at: 0,
                source: peaks.source.clone(),
                decoded_frames: frames,
                settings: None,
            };
            assert_eq!(peaks.peak(&audio, end - 1..end).unwrap().minimum, -30_000);
            assert!(peaks.peak(&audio, end..end + 1).is_none());
        }
        assert!(total <= 262_144);
    }

    #[test]
    fn failed_read_metadata_is_bounded_and_cold_entries_can_make_room() {
        let mut cache = SampleCache::default();
        let mut asset = recording(1);
        asset.name = "x".repeat(ENTRY_BYTES / 2);
        cache.entries.insert(
            SampleKey::new(asset.id, 1, 0..1),
            SampleEntry {
                asset: asset.clone(),
                last_pass: 7,
                state: SampleState::Unavailable,
            },
        );
        asset.id = AssetId(2);
        assert_eq!(cache.reserve(&asset, 1, 8), None);
        assert_eq!(cache.reserve(&asset, 1, 9), Some(1));
        assert!(cache.entries.is_empty());
    }
}
