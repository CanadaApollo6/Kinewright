use std::sync::Arc;

use kinewright_core::{
    AssetId, Document, MediaAsset, MediaKind, TimeCode, TrackId, TrackKind, apply_batch,
};

use crate::{append, ingest};

pub(super) struct Source {
    pub view: Arc<Document>,
    pub asset: AssetId,
    pub destination: i64,
}

impl Source {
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
