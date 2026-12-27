//! Only project the parts of a shot that the enclosing timeline can show.

use super::{Span, check_cancelled, invalid, overflow};
use crate::{
    Clip, ClipTimeMap, ExportSettings, FrameRounding, MediaError, Rational, TimeCode,
    map_frames_with_rounding,
};

pub(super) struct Clock<'a> {
    pub clip: &'a Clip,
    pub map: ClipTimeMap<'a>,
    pub fps: Rational,
    pub settings: &'a ExportSettings,
    pub sampled: &'a dyn Fn(&Span) -> Result<bool, MediaError>,
}

pub(super) struct Segment {
    parent: Span,
    source: Span,
    reversed: bool,
}

pub(super) fn bounds(segments: &[Segment]) -> Option<Span> {
    let start = segments.iter().map(|part| part.source.start).min()?;
    let end = segments.iter().map(|part| part.source.end).max()?;
    Some(start..end)
}

impl Clock<'_> {
    fn frame(&self, parent: TimeCode) -> Result<TimeCode, MediaError> {
        #[cfg(test)]
        super::tests::clock_probe(self.settings);
        check_cancelled(self.settings)?;
        let local = parent
            .checked_sub(self.clip.timeline_start)
            .ok_or_else(overflow)?;
        // A model trim counts frames of the enclosing timeline, not shot frames.
        if let ClipTimeMap::Constant(rate) = self.map
            && self.clip.content.model_screen().is_some()
        {
            let frame = self
                .clip
                .source_range
                .start
                .checked_add(local)
                .ok_or_else(overflow)?;
            return map_frames_with_rounding(frame, self.fps, rate, FrameRounding::Floor)
                .map_err(invalid);
        }
        self.map
            .moment(&self.clip.source_range, local, self.fps)
            .map(|moment| moment.frame)
            .map_err(invalid)
    }

    // Between speed keys the clock moves in one direction or holds. The
    // endpoint frames bound that piece, but faster clocks can skip frames.
    pub(super) fn segments(&self, runs: &[Span]) -> Result<Vec<Segment>, MediaError> {
        let keys = match self.map {
            ClipTimeMap::Constant(_) => &[][..],
            ClipTimeMap::Remap(remap) => &remap.curve.keyframes[..],
        };
        let mut segments = Vec::new();
        for run in runs {
            let local = |at: TimeCode| {
                at.checked_sub(self.clip.timeline_start)
                    .ok_or_else(overflow)
            };
            let from = local(run.start)?;
            let to = local(run.end)?;
            let first = keys.partition_point(|key| key.at <= from);
            let breaks = keys[first..]
                .iter()
                .take_while(|key| key.at < to)
                .map(|key| key.at);
            let mut start = run.start;
            for stop in breaks.chain([to]) {
                check_cancelled(self.settings)?;
                let end = self
                    .clip
                    .timeline_start
                    .checked_add(stop)
                    .ok_or_else(overflow)?;
                let parent = start..end;
                start = end;
                // Visibility already proved that the entire run has a sample.
                if parent != *run && !(self.sampled)(&parent)? {
                    continue;
                }
                let a = self.frame(parent.start)?;
                let last = TimeCode(parent.end.0 - 1);
                let b = if last == parent.start {
                    a
                } else {
                    self.frame(last)?
                };
                segments.push(Segment {
                    parent,
                    source: a.min(b)..a.max(b).checked_add(TimeCode(1)).ok_or_else(overflow)?,
                    reversed: b < a,
                });
            }
        }
        Ok(segments)
    }

    pub(super) fn shows(&self, segments: &[Segment], wanted: &Span) -> Result<bool, MediaError> {
        // A screen uses the same monotone boundary search as a retimed shot.
        if let ClipTimeMap::Constant(_) = self.map
            && self.clip.content.model_screen().is_none()
        {
            #[cfg(test)]
            super::tests::clock_probe(self.settings);
            for local in self
                .map
                .showing(&self.clip.source_range, wanted, self.fps)
                .map_err(invalid)?
            {
                if local.is_empty() {
                    continue;
                }
                let at = |frame| {
                    self.clip
                        .timeline_start
                        .checked_add(frame)
                        .ok_or_else(overflow)
                };
                let start = at(local.start)?;
                let end = at(local.end)?;
                let first = segments.partition_point(|part| part.parent.end <= start);
                for part in &segments[first..] {
                    check_cancelled(self.settings)?;
                    if part.parent.start >= end {
                        break;
                    }
                    if (self.sampled)(&(start.max(part.parent.start)..end.min(part.parent.end)))? {
                        return Ok(true);
                    }
                }
            }
            return Ok(false);
        }
        for part in segments {
            check_cancelled(self.settings)?;
            if part.source.start >= wanted.end || part.source.end <= wanted.start {
                continue;
            }
            // Every retained segment has a sampled parent frame. For a
            // partial overlap only the matching subrange can prove a hit.
            if wanted.start <= part.source.start && part.source.end <= wanted.end {
                return Ok(true);
            }
            let parent = if part.reversed {
                self.boundary(part, wanted.end)?..self.boundary(part, wanted.start)?
            } else {
                self.boundary(part, wanted.start)?..self.boundary(part, wanted.end)?
            };
            if !parent.is_empty() && (self.sampled)(&parent)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // First parent frame at or above the boundary, or below it in reverse.
    fn boundary(&self, part: &Segment, target: TimeCode) -> Result<TimeCode, MediaError> {
        let (mut lo, mut hi) = (part.parent.start.0, part.parent.end.0);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let below = self.frame(TimeCode(mid))? < target;
            if below == part.reversed {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Ok(TimeCode(lo))
    }
}
