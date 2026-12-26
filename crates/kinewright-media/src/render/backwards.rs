//! MO4: a clip that plays backwards, read in runs.
//!
//! A decoder only goes forward, so each step back costs a seek and everything
//! from the last key frame. One seek serves a whole run of frames instead: an
//! export keeps the run as it was decoded, and the preview asks its readers
//! for whole runs ahead of time.

use kinewright_core::{Document, TimeCode};

use super::{DecoderSlotKey, FrameRenderer, VideoSourceKey, content_rasters, working_bytes};
use crate::{MediaError, timeline::TimelineVisualLayer};

/// The most decoded frames an export keeps for one clip. They are kept as the
/// decoder made them, about a fifth of a working frame each.
const KEPT_MOST: usize = 64;
/// The most frames a reader decodes in one run.
const RUN_MOST: usize = 8;

/// Where one decoder's clip is, and which way it goes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Travel {
    shown: TimeCode,
    back: bool,
    /// The clip mixes the frame it shows with the one after.
    mixes: bool,
    /// The renderer's frame that used the decoder last.
    used: u64,
}

impl Travel {
    pub(super) const fn new(shown: TimeCode, used: u64) -> Self {
        Self {
            shown,
            back: false,
            mixes: false,
            used,
        }
    }

    /// Whether `at` is a next step back from here. A clip whose run ends keeps
    /// its decoder then, and does not take that of another clip of the file.
    pub(super) const fn reaches(self, at: TimeCode) -> bool {
        self.back && at.0 <= self.shown.0 && self.shown.0.abs_diff(at.0) <= RUN_MOST as u64
    }
}

impl FrameRenderer {
    /// Start a frame. A decoder that several layers share jumps between them,
    /// which is not a clip playing backwards.
    pub(super) fn begin_frame(&mut self, document: &Document, layers: &[TimelineVisualLayer]) {
        self.frame_count += 1;
        let alone = || {
            let layers = content_rasters(layers, document.resolution, document.resolution);
            let videos = layers
                .iter()
                .filter(|(layer, _)| matches!(layer, TimelineVisualLayer::Video(_)));
            videos.count() <= 1
        };
        self.apart = self.sequential_export || alone();
    }

    fn slot_key(&self, source: &VideoSourceKey, slot: u32) -> DecoderSlotKey {
        let shared = self.single_slot_sources.contains(source);
        DecoderSlotKey {
            source: source.clone(),
            slot: if shared { 0 } else { slot },
        }
    }

    /// Note which frame a layer shows next, and whether it mixes in another.
    pub(super) fn follow(&mut self, source: &VideoSourceKey, slot: u32, at: TimeCode, mixes: bool) {
        let apart = self.apart && !self.single_slot_sources.contains(source);
        let (key, used) = (self.slot_key(source, slot), self.frame_count);
        if let Some(source) = self.video_sources.get_mut(&key) {
            let was = source.travel;
            source.travel = Travel {
                shown: at,
                back: apart && (at < was.shown || (at == was.shown && was.back)),
                mixes,
                used,
            };
        }
    }

    pub(super) fn goes_back(&self, source: &VideoSourceKey, slot: u32) -> bool {
        (self.video_sources.get(&self.slot_key(source, slot)))
            .is_some_and(|source| source.travel.back)
    }

    /// Serve a frame of a clip playing backwards outside the preview. Returns
    /// whether it did; a clip playing forwards is left alone.
    pub(super) fn decode_backward_frame(
        &mut self,
        slot_key: &DecoderSlotKey,
        at: TimeCode,
        active_streams: usize,
    ) -> Result<bool, MediaError> {
        let share =
            self.cache_budget.saturating_sub(self.title_cache_bytes()) / active_streams.max(1);
        let Some(source) = self.video_sources.get_mut(slot_key) else {
            return Ok(false);
        };
        if !source.travel.back {
            source.decoder.drop_retained();
            return Ok(false);
        }
        // What the clip shows now comes out of the same share as its run.
        let working = working_bytes(source.decoder.frame_size());
        let shown = working * if source.travel.mixes { 2 } else { 1 };
        let each = source.decoder.decoded_frame_bytes().max(1);
        let window = (share.saturating_sub(shown) / each).clamp(1, KEPT_MOST);
        let first = |count: usize| at.0.saturating_sub_unsigned(count as u64).max(0);
        // Passed frames go, and so does what no longer fits.
        source.decoder.discard_kept_outside((first(window), at.0));
        let kept = source.decoder.keeps(at);
        if !kept {
            source.decoder.drop_retained();
        }
        let incoming = working.saturating_add(if kept { 0 } else { window * each });
        let room = self.reserve_for(incoming, Some(slot_key));
        let Some(source) = self.video_sources.get_mut(slot_key) else {
            return Ok(false);
        };
        if let Some(frame) = source.decoder.convert_retained(at.0) {
            source.cache.insert(at, frame?);
        } else {
            // Another layer can still need the previous frame's run.
            let count = room.saturating_sub(working) / each;
            let run = (TimeCode(first(count)), at);
            source.decoder.decode_backward(run, &mut source.cache)?;
        }
        Ok(true)
    }

    /// Let go of the run of one clip that is no longer on screen.
    pub(super) fn drop_idle_runs(&mut self) -> bool {
        let now = self.frame_count;
        let idle = (self.video_sources.values_mut()).find(|source| {
            source.travel.used.saturating_add(1) < now && source.decoder.kept_bytes() > 0
        });
        if let Some(source) = idle {
            source.decoder.drop_retained();
            return true;
        }
        false
    }
}

/// A source frame the preview wants soon, and the first project frame that
/// shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Ahead {
    pub(super) time: i64,
    pub(super) frame: i64,
}

/// Playing backwards, a lookahead that grows by one frame at a time costs a
/// seek for each. End it where a whole run ends, so a run is asked for at
/// once. Playing forwards changes nothing.
///
/// Up to real time the runs are so many source frames each. Faster, the clip
/// leaves frames out, and they are so many project frames each. Both are
/// counted from zero, so they stay the same from one frame to the next.
pub(super) fn whole_runs(at: i64, required: &[i64], window: usize, ahead: &mut Vec<Ahead>) {
    let (Some(shown), Some(last)) = (required.iter().min(), ahead.last().copied()) else {
        return;
    };
    // A clip that mixes frames asks for the one it shows, then the one after.
    let mut lowest = *shown;
    let mut before = None;
    for it in ahead.iter() {
        let mixed = before
            == Some(Ahead {
                time: it.time - 1,
                ..*it
            });
        if it.time >= *shown || !(it.time < lowest || mixed) {
            return;
        }
        lowest = lowest.min(it.time);
        before = Some(*it);
    }
    // Half the window gives a reader time for the next run. A window too small
    // for that still reads two at a time where two fit.
    let room = window.saturating_sub(required.len());
    let run = (window / 2).clamp(1, RUN_MOST).max(room.min(2));
    let frames = last.frame - at;
    let (span, count) = (shown - lowest, ahead.len());
    if span * 5 < frames * 7 {
        let run = i64::try_from(run).unwrap_or(1);
        let first = (lowest + run - 1).div_euclid(run) * run;
        if first < *shown {
            ahead.retain(|it| it.time >= first);
        }
        return;
    }
    let mixes = i64::try_from(count).is_ok_and(|count| count > frames);
    let run = if mixes { run / 2 } else { run };
    let run = i64::try_from(run.max(1)).unwrap_or(1);
    // The window can end between the two that one frame mixes.
    let cut = mixes && count >= room && ahead[count - 2].frame != last.frame;
    let end = (last.frame + i64::from(!cut)).div_euclid(run) * run - 1;
    if end > at {
        ahead.retain(|it| it.frame <= end);
    }
}

#[cfg(test)]
mod tests;
