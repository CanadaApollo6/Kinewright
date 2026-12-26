use std::mem::{size_of, size_of_val};

use super::{
    Arc, MediaAsset, SampleCache, SampleEntry, SampleKey, SamplePeaks, SampleState, WaveformPeak,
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
    pub(super) fn reserve(&mut self, asset: &MediaAsset, frames: u64, pass: u64) -> Option<u64> {
        let mut metadata = entry_bytes(asset);
        if metadata > ENTRY_BYTES {
            return None;
        }
        let mut used = 0;
        for entry in self.entries.values() {
            metadata += entry_bytes(&entry.asset);
            used += entry.state.bytes();
        }
        let mut width = frames.div_ceil(PEAKS_PER_RECORDING);
        loop {
            let needed = usize::try_from(frames.div_ceil(width)).ok()? * size_of::<WaveformPeak>();
            if metadata <= ENTRY_BYTES && used + needed <= PEAK_BYTES {
                return Some(width);
            }
            if let Some((&key, oldest)) = self
                .entries
                .iter()
                .filter(|(_, e)| pass.saturating_sub(e.last_pass) > 1)
                .min_by_key(|(_, e)| e.last_pass)
            {
                used -= oldest.state.bytes();
                metadata -= entry_bytes(&oldest.asset);
                self.entries.remove(&key);
                continue;
            }
            if metadata > ENTRY_BYTES {
                return None;
            }
            let largest = self.entries.values_mut().max_by_key(|e| e.state.bytes())?;
            let bytes = largest.state.bytes();
            if needed > bytes {
                width *= 2;
            } else {
                let (SampleState::Ready(peaks) | SampleState::Recheck(peaks)) = &mut largest.state
                else {
                    return None;
                };
                Arc::make_mut(peaks).coarsen();
                used -= bytes - largest.state.bytes();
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
mod tests {
    use super::*;
    use kinewright_core::{AssetId, MediaKind, Rational, SampleAudio, TimeCode};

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
                width,
                peaks: peaks.into_boxed_slice(),
                studio: None,
            });
            cache.entries.insert(
                (asset.id, frames),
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
    fn failed_read_metadata_is_bounded_and_cold_entries_can_make_room() {
        let mut cache = SampleCache::default();
        let mut asset = recording(1);
        asset.name = "x".repeat(ENTRY_BYTES / 2);
        cache.entries.insert(
            (asset.id, 1),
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
                (asset.id, frames),
                SampleEntry {
                    asset,
                    last_pass: 0,
                    state: SampleState::Ready(Arc::new(SamplePeaks {
                        width,
                        peaks: peaks.into_boxed_slice(),
                        studio: None,
                    })),
                },
            );
        }
        // The budget breaks ties in hash order. Paint one of the merged copies.
        let merged = cache
            .entries
            .values()
            .find_map(|entry| match &entry.state {
                SampleState::Ready(peaks) if peaks.width == 96 => Some(Arc::clone(peaks)),
                _ => None,
            })
            .unwrap();
        cache.entries.get_mut(&(asset.id, frames)).unwrap().state = SampleState::Ready(merged);
    }
}
