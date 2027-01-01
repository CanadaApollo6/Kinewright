use std::sync::Arc;

use kinewright_core::{
    AssetId, Document, MediaAsset, MediaKind, TimeCode, TrackId, TrackKind, VisualAssetResult,
    VisualRequestKind, apply_batch,
};

use crate::{append, ingest};

pub(super) struct Source {
    pub view: Arc<Document>,
    pub asset: AssetId,
    pub destination: i64,
    pub waveform: Vec<u16>,
    pub request: Option<u64>,
}

impl Source {
    pub fn receive(&mut self, result: VisualAssetResult) {
        match result {
            VisualAssetResult::Waveform(wave) => self.receive_waveform(&wave),
            VisualAssetResult::Failed {
                asset,
                path,
                request_generation,
                request: VisualRequestKind::Waveform,
                message,
            } if self.request == Some(request_generation)
                && self.asset == asset
                && path == self.view.media_pool[0].path =>
            {
                self.request = None;
                eprintln!("Waveform unavailable: {message}");
            }
            _ => {}
        }
    }

    fn receive_waveform(&mut self, wave: &kinewright_core::WaveformData) {
        let asset = &self.view.media_pool[0];
        if self.request != Some(wave.request_generation)
            || wave.asset != self.asset
            || wave.path != asset.path
        {
            return;
        }
        self.request = None;
        if wave.source_fps != asset.fps
            || wave.source_frames != asset.duration
            || asset.source_fingerprint.content_sha256.as_ref() != Some(&wave.content_sha256)
        {
            return;
        }
        let count = wave.peaks.len().min(384);
        let edge = |n| wave.peaks.len() * n / count;
        self.waveform = (0..count)
            .map(|i| {
                wave.peaks[edge(i)..edge(i + 1)]
                    .iter()
                    .map(|p| p.minimum.unsigned_abs().max(p.maximum.unsigned_abs()))
                    .max()
                    .unwrap_or_default()
            })
            .collect();
    }

    pub fn cue(asset: &MediaAsset, destination: i64) -> Result<Self, String> {
        let mut view = ingest::project();
        if let Some(size) = asset.resolution {
            view.resolution = size;
        }
        if asset.kind != MediaKind::Image {
            view.fps = asset.fps;
        }
        view.media_pool.push(asset.clone());
        let (operations, _) = append::plan(&view, asset.id)?;
        apply_batch(&mut view, &operations).map_err(|e| e.to_string())?;
        if view.duration <= TimeCode::ZERO {
            return Err("No frames to preview".into());
        }
        Ok(Self {
            view: Arc::new(view),
            asset: asset.id,
            destination,
            waveform: Vec::new(),
            request: None,
        })
    }
}

pub(super) fn route(
    doc: &Document,
    kind: TrackKind,
    ordinal: u64,
) -> Result<Option<TrackId>, String> {
    if ordinal == 0 {
        return Ok(None);
    }
    doc.tracks
        .iter()
        .filter(|t| t.kind == kind)
        .nth(ordinal as usize - 1)
        .map(|t| Some(t.id))
        .ok_or_else(|| "Missing target track".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut;

    #[test]
    fn waveform_belongs_to_this_cue_and_includes_the_final_peak() {
        use kinewright_core::{WaveformData, WaveformPeak};
        let mut doc = cut::tests::linked();
        let asset = &mut doc.media_pool[0];
        asset.kind = MediaKind::Audio;
        let hash = "ab".repeat(32);
        asset.source_fingerprint.content_sha256 = Some(hash.clone());
        asset.source_fingerprint.byte_len = Some(4096);
        let mut source = Source::cue(asset, 0).unwrap();
        source.request = Some(5);
        let mut wave = WaveformData {
            asset: asset.id,
            request_generation: 4,
            path: asset.path.clone(),
            content_sha256: hash,
            source_fps: asset.fps,
            source_frames: asset.duration,
            peaks: vec![
                WaveformPeak {
                    minimum: -3,
                    maximum: 7
                };
                799
            ],
        };
        wave.peaks.last_mut().unwrap().minimum = i16::MIN;
        source.receive_waveform(&wave);
        assert!(source.waveform.is_empty());
        wave.request_generation = 5;
        wave.content_sha256.clear();
        source.receive_waveform(&wave);
        assert!(source.waveform.is_empty());
        assert!(source.request.is_none());
        let failure = |request_generation| VisualAssetResult::Failed {
            asset: asset.id,
            path: asset.path.clone(),
            request_generation,
            request: VisualRequestKind::Waveform,
            message: "Decode failed".into(),
        };
        source.request = Some(6);
        source.receive(failure(5));
        assert_eq!(source.request, Some(6));
        source.receive(failure(6));
        assert!(source.request.is_none());
        source.request = Some(7);
        wave.request_generation = 7;
        wave.content_sha256 = "ab".repeat(32);
        source.receive_waveform(&wave);
        assert_eq!(source.waveform.len(), 384);
        assert_eq!(source.waveform[0], 7);
        assert_eq!(source.waveform[383], 32768);
    }

    #[test]
    fn preview_uses_the_whole_source_clock_without_editing_the_sequence() {
        let doc = cut::tests::linked();
        let asset = &doc.media_pool[0];
        let source = Source::cue(asset, 23).unwrap();
        assert_ne!(doc.fps, source.view.fps);
        assert_eq!(source.view.fps, asset.fps);
        assert_eq!(source.view.duration, asset.duration);
        assert_eq!(source.destination, 23);
        let clips: Vec<_> = source.view.tracks.iter().flat_map(|t| &t.clips).collect();
        assert_eq!(clips.len(), 2);
        assert!(clips.iter().all(|c| c.asset == asset.id
            && c.source_range == (TimeCode::ZERO..asset.duration)
            && c.timeline_start == TimeCode::ZERO));
        assert_ne!(doc.tracks[0].clips[0].source_range.start, TimeCode::ZERO);
    }
}
