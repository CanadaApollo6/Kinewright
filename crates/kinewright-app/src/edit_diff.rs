//! Changed-range computation between document snapshots (M24 phase 2).
//!
//! The session stream turns each agent edit into a watchable diff: the range
//! returned here is what the monitor cues and what an operation card plays.

use std::collections::BTreeMap;

use kinewright_core::{AutomationCurve, Clip, ClipContent, ClipId, Document, TimeCode, TrackId};

/// The project-frame span in the NEW document that a change affects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChangedRange {
    pub start: TimeCode,
    pub end: TimeCode,
}

/// Bitmask of content-visible edit categories affecting one changed span.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ChangeKinds(u8);

impl ChangeKinds {
    pub(crate) const ADDED: Self = Self(1 << 0);
    pub(crate) const REMOVED: Self = Self(1 << 1);
    pub(crate) const TRIMMED: Self = Self(1 << 2);
    pub(crate) const MOVED: Self = Self(1 << 3);
    pub(crate) const EFFECTS: Self = Self(1 << 4);
    pub(crate) const AUDIO: Self = Self(1 << 5);
    pub(crate) const TITLE: Self = Self(1 << 6);
    pub(crate) const MIX: Self = Self(1 << 7);

    #[must_use]
    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self.0 {
            x if x == Self::ADDED.0 => "Added",
            x if x == Self::REMOVED.0 => "Cut",
            x if x == Self::TRIMMED.0 => "Trimmed",
            x if x == Self::MOVED.0 => "Moved",
            x if x == Self::EFFECTS.0 => "Effects",
            x if x == Self::AUDIO.0 => "Audio",
            x if x == Self::TITLE.0 => "Title",
            x if x == Self::MIX.0 => "Mix",
            x if x == (Self::ADDED.0 | Self::TITLE.0) => "Added title",
            _ => "Multiple edits",
        }
    }
}

/// One distinct content-visible changed region in the NEW document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChangedSpan {
    pub start: TimeCode,
    pub end: TimeCode,
    pub kinds: ChangeKinds,
}

impl ChangedSpan {
    /// Nearest playable frame in a document of `duration` frames.
    ///
    /// An end-of-programme cut lands at `duration`, whereas playback seeks
    /// clamp to `0..=duration - 1`. Stepping and jumping use this target so
    /// navigation reaches the cut and terminates cleanly.
    #[must_use]
    pub(crate) fn seek_target(self, duration: TimeCode) -> TimeCode {
        let last_playable = duration.0.saturating_sub(1).max(0);
        TimeCode(self.start.0.clamp(0, last_playable))
    }
}

struct IndexedClip<'a> {
    track: TrackId,
    clip: &'a Clip,
    end: i64,
}

/// Compare two documents and return every distinct content-visible changed span
/// in timeline order, merging overlapping spans while keeping separate edits
/// jumpable on their own.
///
/// Ripple edits shift downstream clips without modifying their content. Only
/// shifts attributable to earlier deletions, insertions, or trims on the same
/// track (or another sync-locked track) are suppressed, so genuine moves remain
/// visible and multiple ripple cuts locate their exact seams in the new
/// timeline. Returns empty when nothing content-visible changed (for example
/// marker or sync-lock edits).
pub(crate) fn changed_project_spans(old: &Document, new: &Document) -> Vec<ChangedSpan> {
    let old_clips = clip_index(old);
    let new_clips = clip_index(new);
    let track_index = TrackDiffIndex::build(old, new, &old_clips, &new_clips);
    let maximum = new.duration.0.max(0);
    let mut raw: Vec<ChangedSpan> = Vec::new();
    let mut push = |from: i64, to: i64, kinds: ChangeKinds| {
        if kinds.is_empty() {
            return;
        }
        let clamped_start = from.clamp(0, maximum);
        let clamped_end = to.clamp(0, maximum).max(clamped_start);
        raw.push(ChangedSpan {
            start: TimeCode(clamped_start),
            end: TimeCode(clamped_end),
            kinds,
        });
    };

    for (id, old_entry) in &old_clips {
        match new_clips.get(id) {
            None => {
                let seam = track_index.removed_clip_seam(old_entry);
                push(seam, seam, ChangeKinds::REMOVED);
            }
            Some(new_entry) => {
                let content_equal = clip_content_equal(old_entry.clip, new_entry.clip);
                let same_track = old_entry.track == new_entry.track;
                if content_equal
                    && same_track
                    && old_entry.clip.timeline_start == new_entry.clip.timeline_start
                {
                    continue;
                }
                if content_equal
                    && same_track
                    && track_index.shift_attributable_to_ripple(old_entry, new_entry)
                {
                    continue;
                }
                let kinds = classify_clip_delta(
                    old_entry.track,
                    old_entry.clip,
                    new_entry.track,
                    new_entry.clip,
                );
                push(new_entry.clip.timeline_start.0, new_entry.end, kinds);
            }
        }
    }
    for (id, new_entry) in &new_clips {
        if !old_clips.contains_key(id) {
            let kinds = if matches!(new_entry.clip.content, ClipContent::Title(_)) {
                ChangeKinds::ADDED.union(ChangeKinds::TITLE)
            } else {
                ChangeKinds::ADDED
            };
            push(new_entry.clip.timeline_start.0, new_entry.end, kinds);
        }
    }

    cover_mix_edits(old, new, &mut |from, to| push(from, to, ChangeKinds::MIX));

    raw.sort_by_key(|span| (span.start.0, span.end.0));
    let mut merged: Vec<ChangedSpan> = Vec::with_capacity(raw.len());
    for span in raw {
        if let Some(last) = merged.last_mut() {
            let overlaps = span.start.0 < last.end.0
                || (last.start.0 == last.end.0 && span.start.0 == last.start.0);
            if overlaps {
                last.end = TimeCode(last.end.0.max(span.end.0));
                last.kinds = last.kinds.union(span.kinds);
                continue;
            }
        }
        merged.push(span);
    }
    merged
}

/// Compare two documents and return the overall bounding span covering all
/// content-visible changes, or `None` when nothing content-visible changed.
pub(crate) fn changed_project_range(old: &Document, new: &Document) -> Option<ChangedRange> {
    let spans = changed_project_spans(old, new);
    let start = spans.first()?.start;
    let end = spans.iter().map(|span| span.end).max()?;
    Some(ChangedRange { start, end })
}

/// The last changed span whose playable seek target is strictly before `at`.
pub(crate) fn prev_changed_span(
    spans: &[ChangedSpan],
    at: TimeCode,
    duration: TimeCode,
) -> Option<ChangedSpan> {
    spans
        .iter()
        .rev()
        .find(|span| span.seek_target(duration) < at)
        .copied()
}

/// The first changed span whose playable seek target is strictly after `at`.
pub(crate) fn next_changed_span(
    spans: &[ChangedSpan],
    at: TimeCode,
    duration: TimeCode,
) -> Option<ChangedSpan> {
    spans
        .iter()
        .find(|span| span.seek_target(duration) > at)
        .copied()
}

fn classify_clip_delta(
    old_track: TrackId,
    old: &Clip,
    new_track: TrackId,
    new: &Clip,
) -> ChangeKinds {
    let mut kinds = ChangeKinds::default();
    if old_track != new_track || old.timeline_start != new.timeline_start {
        kinds = kinds.union(ChangeKinds::MOVED);
    }
    if old.asset != new.asset
        || old.source_range != new.source_range
        || old.speed_percent != new.speed_percent
    {
        kinds = kinds.union(ChangeKinds::TRIMMED);
    }
    if old.effects != new.effects
        || old.transition_in != new.transition_in
        || old.blend_mode != new.blend_mode
        || old.enabled != new.enabled
        || old.enabled_curve != new.enabled_curve
    {
        kinds = kinds.union(ChangeKinds::EFFECTS);
    }
    if old.audio_gain_tenth_db != new.audio_gain_tenth_db
        || old.audio_fade_in_frames != new.audio_fade_in_frames
        || old.audio_fade_out_frames != new.audio_fade_out_frames
        || old.audio_gain_curve != new.audio_gain_curve
    {
        kinds = kinds.union(ChangeKinds::AUDIO);
    }
    if old.content != new.content {
        let kind = if matches!(new.content, ClipContent::Title(_))
            || matches!(old.content, ClipContent::Title(_))
        {
            ChangeKinds::TITLE
        } else {
            ChangeKinds::EFFECTS
        };
        kinds = kinds.union(kind);
    }
    kinds
}

fn clip_index(document: &Document) -> BTreeMap<ClipId, IndexedClip<'_>> {
    let mut index = BTreeMap::new();
    for track in &document.tracks {
        for clip in &track.clips {
            let end = document
                .clip_duration(clip)
                .map_or(clip.timeline_start.0, |duration| {
                    clip.timeline_start.0.saturating_add(duration.0)
                });
            index.insert(
                clip.id,
                IndexedClip {
                    track: track.id,
                    clip,
                    end,
                },
            );
        }
    }
    index
}

struct TrackPrefixData {
    /// Surviving clips staying on this track, sorted by `(old_start, old_end)`.
    /// Each entry is `(old_start, old_end, new_start, new_end)`.
    survivors: Vec<(i64, i64, i64, i64)>,
    /// Prefix sums of removed clip durations keyed by `old_end`.
    removed_prefix: Vec<(i64, i64)>,
    /// Prefix sums of old-timeline length deltas (deletions and trims) keyed by `old_end`.
    old_delta_prefix: Vec<(i64, i64)>,
    /// Prefix sums of inserted clip lengths keyed by `new_end`.
    new_delta_prefix: Vec<(i64, i64)>,
    /// Whether this track has `sync_lock` enabled in the new document.
    sync_lock: bool,
}

impl TrackPrefixData {
    fn has_length_changes(&self) -> bool {
        !self.old_delta_prefix.is_empty() || !self.new_delta_prefix.is_empty()
    }

    fn removed_before(&self, cutoff: i64) -> i64 {
        prefix_sum_at(&self.removed_prefix, cutoff)
    }

    fn length_delta_before(&self, old_cutoff: i64, new_cutoff: i64) -> i64 {
        prefix_sum_at(&self.old_delta_prefix, old_cutoff)
            .saturating_add(prefix_sum_at(&self.new_delta_prefix, new_cutoff))
    }
}

struct TrackDiffIndex {
    tracks: BTreeMap<TrackId, TrackPrefixData>,
    changed_tracks: Vec<TrackId>,
}

impl TrackDiffIndex {
    fn build(
        old: &Document,
        new: &Document,
        old_clips: &BTreeMap<ClipId, IndexedClip<'_>>,
        new_clips: &BTreeMap<ClipId, IndexedClip<'_>>,
    ) -> Self {
        let mut tracks: BTreeMap<TrackId, TrackPrefixData> = BTreeMap::new();
        for track in &old.tracks {
            tracks.entry(track.id).or_insert_with(|| TrackPrefixData {
                survivors: Vec::new(),
                removed_prefix: Vec::new(),
                old_delta_prefix: Vec::new(),
                new_delta_prefix: Vec::new(),
                sync_lock: false,
            });
        }
        for track in &new.tracks {
            let entry = tracks.entry(track.id).or_insert_with(|| TrackPrefixData {
                survivors: Vec::new(),
                removed_prefix: Vec::new(),
                old_delta_prefix: Vec::new(),
                new_delta_prefix: Vec::new(),
                sync_lock: track.sync_lock,
            });
            entry.sync_lock = track.sync_lock;
        }

        for (id, old_entry) in old_clips {
            let Some(data) = tracks.get_mut(&old_entry.track) else {
                continue;
            };
            let old_start = old_entry.clip.timeline_start.0;
            let old_end = old_entry.end;
            let old_len = old_end.saturating_sub(old_start);
            match new_clips.get(id) {
                None => {
                    data.removed_prefix.push((old_end, old_len));
                    data.old_delta_prefix.push((old_end, -old_len));
                }
                Some(new_entry) if new_entry.track == old_entry.track => {
                    let new_start = new_entry.clip.timeline_start.0;
                    let new_end = new_entry.end;
                    data.survivors
                        .push((old_start, old_end, new_start, new_end));
                    let new_len = new_end.saturating_sub(new_start);
                    let delta = new_len.saturating_sub(old_len);
                    if delta != 0 {
                        data.old_delta_prefix.push((old_end, delta));
                    }
                }
                Some(_) => {}
            }
        }
        for (id, new_entry) in new_clips {
            if !old_clips.contains_key(id)
                && let Some(data) = tracks.get_mut(&new_entry.track)
            {
                let new_start = new_entry.clip.timeline_start.0;
                let new_end = new_entry.end;
                let new_len = new_end.saturating_sub(new_start);
                if new_len != 0 {
                    data.new_delta_prefix.push((new_end, new_len));
                }
            }
        }

        let mut changed_tracks = Vec::new();
        for (&track_id, data) in &mut tracks {
            data.survivors.sort_by_key(|&(s, e, _, _)| (s, e));
            build_prefix_sums(&mut data.removed_prefix);
            build_prefix_sums(&mut data.old_delta_prefix);
            build_prefix_sums(&mut data.new_delta_prefix);
            if data.has_length_changes() {
                changed_tracks.push(track_id);
            }
        }
        Self {
            tracks,
            changed_tracks,
        }
    }

    fn removed_clip_seam(&self, old_entry: &IndexedClip<'_>) -> i64 {
        let old_start = old_entry.clip.timeline_start.0;
        let old_end = old_entry.end;
        let Some(data) = self.tracks.get(&old_entry.track) else {
            return old_start;
        };
        let prev_idx = data
            .survivors
            .partition_point(|&(_, e, _, _)| e <= old_start);
        let prev = prev_idx
            .checked_sub(1)
            .map(|i| data.survivors[i])
            .map(|(_, prev_old_end, _, prev_new_end)| (prev_old_end, prev_new_end));
        let next_idx = data.survivors.partition_point(|&(s, _, _, _)| s < old_end);
        let next = data
            .survivors
            .get(next_idx)
            .map(|&(next_old_start, _, next_new_start, _)| (next_old_start, next_new_start));
        match (prev, next) {
            (Some((prev_old_end, prev_new_end)), Some((next_old_start, next_new_start))) => {
                let prev_shift = prev_new_end - prev_old_end;
                let gap_closed = (next_old_start - prev_old_end)
                    .saturating_sub(next_new_start - prev_new_end)
                    .max(0);
                let removed_between = data
                    .removed_before(old_start)
                    .saturating_sub(data.removed_before(prev_old_end));
                old_start
                    .saturating_add(prev_shift)
                    .saturating_sub(removed_between.min(gap_closed))
                    .clamp(
                        prev_new_end.min(next_new_start),
                        prev_new_end.max(next_new_start),
                    )
            }
            (Some((prev_old_end, prev_new_end)), None) => {
                let prev_shift = prev_new_end - prev_old_end;
                old_start.saturating_add(prev_shift)
            }
            (None, Some((next_old_start, next_new_start))) => {
                let gap_closed = next_old_start.saturating_sub(next_new_start).max(0);
                let removed_before = data.removed_before(old_start);
                old_start
                    .saturating_sub(removed_before.min(gap_closed))
                    .clamp(0, next_new_start.max(0))
            }
            (None, None) => old_start,
        }
    }

    fn shift_attributable_to_ripple(
        &self,
        old_entry: &IndexedClip<'_>,
        new_entry: &IndexedClip<'_>,
    ) -> bool {
        let old_start = old_entry.clip.timeline_start.0;
        let new_start = new_entry.clip.timeline_start.0;
        let shift = new_start - old_start;
        if shift == 0 {
            return true;
        }
        let Some(track) = self.tracks.get(&old_entry.track) else {
            return false;
        };
        if track.length_delta_before(old_start, new_start) == shift {
            return true;
        }
        if !track.sync_lock {
            return false;
        }
        // Core ripples every sync-locked receiving track regardless of whether
        // the source track itself has sync-lock enabled (`operation.rs`).
        self.changed_tracks.iter().any(|&other_id| {
            other_id != old_entry.track
                && self
                    .tracks
                    .get(&other_id)
                    .is_some_and(|other| other.length_delta_before(old_start, new_start) == shift)
        })
    }
}

fn build_prefix_sums(events: &mut Vec<(i64, i64)>) {
    if events.is_empty() {
        return;
    }
    events.sort_by_key(|&(at, _)| at);
    let mut write = 0_usize;
    let mut running = 0_i64;
    for read in 0..events.len() {
        let (at, delta) = events[read];
        running = running.saturating_add(delta);
        if write > 0 && events[write - 1].0 == at {
            events[write - 1].1 = running;
        } else {
            events[write] = (at, running);
            write += 1;
        }
    }
    events.truncate(write);
}

fn prefix_sum_at(prefix: &[(i64, i64)], cutoff: i64) -> i64 {
    let idx = prefix.partition_point(|&(at, _)| at <= cutoff);
    idx.checked_sub(1).map_or(0, |i| prefix[i].1)
}

/// Everything that affects rendered output, ignoring absolute position.
fn clip_content_equal(left: &Clip, right: &Clip) -> bool {
    left.asset == right.asset
        && left.source_range == right.source_range
        && left.content == right.content
        && left.effects == right.effects
        && left.transition_in == right.transition_in
        && left.speed_percent == right.speed_percent
        && left.audio_gain_tenth_db == right.audio_gain_tenth_db
        && left.audio_fade_in_frames == right.audio_fade_in_frames
        && left.audio_fade_out_frames == right.audio_fade_out_frames
        && left.audio_gain_curve == right.audio_gain_curve
        && left.blend_mode == right.blend_mode
        && left.enabled == right.enabled
        && left.enabled_curve == right.enabled_curve
}

fn curve_span(curve: &AutomationCurve, duration: i64) -> (i64, i64) {
    let start = curve
        .keyframes
        .iter()
        .map(|key| key.at.0)
        .min()
        .unwrap_or(0);
    let end = curve
        .keyframes
        .iter()
        .map(|key| key.at.0)
        .max()
        .unwrap_or(0);
    (
        start.clamp(0, duration),
        end.clamp(0, duration).max(start.clamp(0, duration)),
    )
}

fn cover_curve_change(
    old: Option<&AutomationCurve>,
    new: Option<&AutomationCurve>,
    duration: i64,
    cover: &mut impl FnMut(i64, i64),
) {
    if old == new {
        return;
    }
    match (old, new) {
        (None, None) => {}
        (Some(old), None) => {
            let (start, end) = curve_span(old, duration);
            cover(start, end);
        }
        (None, Some(new)) => {
            let (start, end) = curve_span(new, duration);
            cover(start, end);
        }
        (Some(old), Some(new)) => {
            let (old_start, old_end) = curve_span(old, duration);
            let (new_start, new_end) = curve_span(new, duration);
            cover(old_start.min(new_start), old_end.max(new_end));
        }
    }
}

fn cover_mix_edits(old: &Document, new: &Document, cover: &mut impl FnMut(i64, i64)) {
    let duration = new.duration.0.max(0);

    if old.audio_mix.pan_law != new.audio_mix.pan_law {
        cover(0, duration);
    }
    if old.audio_mix.master.gain_tenth_db != new.audio_mix.master.gain_tenth_db
        || old.audio_mix.master.effects != new.audio_mix.master.effects
    {
        cover(0, duration);
    }
    cover_curve_change(
        old.audio_mix.master.gain_curve.as_ref(),
        new.audio_mix.master.gain_curve.as_ref(),
        duration,
        cover,
    );

    let track_ids: std::collections::BTreeSet<_> = old
        .tracks
        .iter()
        .chain(new.tracks.iter())
        .map(|track| track.id)
        .collect();
    for id in track_ids {
        let before = old.audio_mix.track(id);
        let after = new.audio_mix.track(id);
        if before.gain_tenth_db != after.gain_tenth_db
            || before.pan_percent != after.pan_percent
            || before.mute != after.mute
            || before.solo != after.solo
        {
            cover(0, duration);
        }
        cover_curve_change(
            before.gain_curve.as_ref(),
            after.gain_curve.as_ref(),
            duration,
            cover,
        );
        cover_curve_change(
            before.pan_curve.as_ref(),
            after.pan_curve.as_ref(),
            duration,
            cover,
        );
    }

    let bus_ids: std::collections::BTreeSet<_> = old
        .audio_mix
        .buses
        .iter()
        .chain(new.audio_mix.buses.iter())
        .map(|bus| bus.id)
        .collect();
    for id in bus_ids {
        let before = old.audio_mix.bus(id);
        let after = new.audio_mix.bus(id);
        match (before, after) {
            (None, None) => {}
            (Some(before), Some(after)) => {
                if before.gain_tenth_db != after.gain_tenth_db
                    || before.tracks != after.tracks
                    || before.effects != after.effects
                    || before.name != after.name
                {
                    cover(0, duration);
                }
                cover_curve_change(
                    before.gain_curve.as_ref(),
                    after.gain_curve.as_ref(),
                    duration,
                    cover,
                );
            }
            _ => cover(0, duration),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kinewright_core::{
        AssetId, ClipContent, MediaAsset, MediaKind, Operation, Rational, Track, TrackId, TrackKind,
    };

    use super::*;

    fn fixture() -> Document {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("diff.mp4"),
            name: "diff.mp4".to_owned(),
            duration: TimeCode(600),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let clips = [(1, 0, 0..100), (2, 100, 100..200), (3, 200, 200..300)]
            .into_iter()
            .map(|(id, at, source)| Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(id),
                asset: AssetId(1),
                source_range: TimeCode(source.start)..TimeCode(source.end),
                content: ClipContent::Media,
                timeline_start: TimeCode(at),
                effects: Vec::new(),
                transition_in: None,
                link: None,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
            })
            .collect();
        Document {
            investigator: None,
            imported_from: Vec::new(),
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips,
            }],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps,
            resolution: (1_920, 1_080),
            lut_assets: Vec::new(),
            duration: TimeCode(300),
        }
    }

    #[test]
    fn identical_documents_have_no_changed_range() {
        let document = fixture();
        assert_eq!(changed_project_range(&document, &document.clone()), None);
    }

    #[test]
    fn marker_only_changes_are_not_content_changes() {
        let old = fixture();
        let mut new = old.clone();
        new.markers.push(kinewright_core::Marker {
            id: kinewright_core::MarkerId(1),
            position: TimeCode(50),
            label: "note".to_owned(),
            color_token: 0,
        });
        assert_eq!(changed_project_range(&old, &new), None);
    }

    #[test]
    fn ripple_delete_covers_the_seam_not_the_shifted_tail() {
        let old = fixture();
        let mut new = old.clone();
        Operation::RippleDeleteClip { clip: ClipId(2) }
            .apply(&mut new)
            .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(100));
        assert_eq!(range.end, TimeCode(100));
    }

    #[test]
    fn an_effect_change_covers_exactly_that_clip() {
        let old = fixture();
        let mut new = old.clone();
        Operation::AddEffect {
            clip: ClipId(2),
            effect: kinewright_core::Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(1),
                name: "brightness".to_owned(),
                parameters: [(
                    "percent".to_owned(),
                    kinewright_core::ParamValue::Integer(25),
                )]
                .into_iter()
                .collect(),
                keyframes: BTreeMap::default(),
            },
        }
        .apply(&mut new)
        .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(100));
        assert_eq!(range.end, TimeCode(200));
    }

    #[test]
    fn a_middle_trim_covers_from_the_trim_to_the_last_moved_content() {
        let old = fixture();
        let mut new = old.clone();
        Operation::TrimClip {
            clip: ClipId(2),
            new_source: TimeCode(100)..TimeCode(160),
        }
        .apply(&mut new)
        .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(100));
        assert_eq!(range.end, TimeCode(160));
    }

    #[test]
    fn au6_a_track_curve_covers_its_keyframe_span() {
        let old = fixture();
        let mut new = old.clone();
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: Some(AutomationCurve {
                keyframes: vec![
                    kinewright_core::Keyframe {
                        at: TimeCode(40),
                        value: -120,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    kinewright_core::Keyframe {
                        at: TimeCode(80),
                        value: 0,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }),
        }
        .apply(&mut new)
        .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(40));
        assert_eq!(range.end, TimeCode(80));
        assert_eq!(changed_project_range(&old, &old.clone()), None);
    }

    #[test]
    fn au6_a_scalar_mix_edit_covers_the_programme() {
        let old = fixture();
        let mut new = old.clone();
        Operation::SetTrackMix {
            track: TrackId(1),
            gain_tenth_db: -60,
            pan_percent: 0,
            mute: false,
            solo: false,
        }
        .apply(&mut new)
        .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(0));
        assert_eq!(range.end, TimeCode(300));
        assert_ne!(range.end, TimeCode(80));
    }

    #[test]
    fn au6_a_cleared_curve_covers_the_span_it_held() {
        let mut old = fixture();
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: Some(AutomationCurve {
                keyframes: vec![
                    kinewright_core::Keyframe {
                        at: TimeCode(10),
                        value: -60,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    kinewright_core::Keyframe {
                        at: TimeCode(90),
                        value: 0,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }),
        }
        .apply(&mut old)
        .unwrap();
        let mut new = old.clone();
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: None,
        }
        .apply(&mut new)
        .unwrap();
        let range = changed_project_range(&old, &new).unwrap();
        assert_eq!(range.start, TimeCode(10));
        assert_eq!(range.end, TimeCode(90));
    }

    #[test]
    fn disjoint_edits_stay_separate_and_navigable() {
        let old = fixture();
        let mut new = old.clone();
        Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(0)..TimeCode(60),
        }
        .apply(&mut new)
        .unwrap();
        Operation::AddEffect {
            clip: ClipId(3),
            effect: kinewright_core::Effect {
                enabled: true,
                enabled_curve: None,
                id: kinewright_core::EffectId(1),
                name: "brightness".to_owned(),
                parameters: [(
                    "percent".to_owned(),
                    kinewright_core::ParamValue::Integer(15),
                )]
                .into_iter()
                .collect(),
                keyframes: BTreeMap::default(),
            },
        }
        .apply(&mut new)
        .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].start, TimeCode(0));
        assert_eq!(spans[0].end, TimeCode(60));
        assert_eq!(spans[0].kinds.label(), "Trimmed");
        assert_eq!(spans[1].start, TimeCode(200));
        assert_eq!(spans[1].end, TimeCode(300));
        assert_eq!(spans[1].kinds.label(), "Effects");

        assert_eq!(
            next_changed_span(&spans, TimeCode(0), new.duration),
            Some(spans[1])
        );
        assert_eq!(next_changed_span(&spans, TimeCode(200), new.duration), None);
        assert_eq!(
            prev_changed_span(&spans, TimeCode(250), new.duration),
            Some(spans[1])
        );
        assert_eq!(
            prev_changed_span(&spans, TimeCode(200), new.duration),
            Some(spans[0])
        );
        assert_eq!(prev_changed_span(&spans, TimeCode(0), new.duration), None);
    }

    #[test]
    fn overlapping_edits_merge_with_combined_label() {
        let old = fixture();
        let mut new = old.clone();
        new.tracks[0].clips[1].audio_gain_tenth_db = -30;
        new.tracks[0].clips[1].enabled = false;

        let spans = changed_project_spans(&old, &new);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start, TimeCode(100));
        assert_eq!(spans[0].end, TimeCode(200));
        assert_eq!(spans[0].kinds.label(), "Multiple edits");
    }

    #[test]
    fn two_ripple_cuts_report_exact_seams_without_marking_survivor_moved() {
        let mut old = fixture();
        let template = old.tracks[0].clips[0].clone();
        old.tracks[0].clips = (1_u64..=5)
            .map(|id| {
                let start = i64::try_from((id - 1) * 100).unwrap();
                Clip {
                    id: ClipId(id),
                    timeline_start: TimeCode(start),
                    source_range: TimeCode(start)..TimeCode(start + 100),
                    ..template.clone()
                }
            })
            .collect();
        old.duration = TimeCode(500);
        let mut new = old.clone();
        Operation::RippleDeleteClip { clip: ClipId(2) }
            .apply(&mut new)
            .unwrap();
        Operation::RippleDeleteClip { clip: ClipId(4) }
            .apply(&mut new)
            .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![
                ChangedSpan {
                    start: TimeCode(100),
                    end: TimeCode(100),
                    kinds: ChangeKinds::REMOVED,
                },
                ChangedSpan {
                    start: TimeCode(200),
                    end: TimeCode(200),
                    kinds: ChangeKinds::REMOVED,
                },
            ]
        );
    }

    #[test]
    fn genuine_move_of_final_clip_is_not_hidden_as_shifted_suffix() {
        let old = fixture();
        let mut new = old.clone();
        Operation::MoveClip {
            clip: ClipId(3),
            to_track: TrackId(1),
            to: TimeCode(250),
        }
        .apply(&mut new)
        .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![ChangedSpan {
                start: TimeCode(250),
                end: TimeCode(350),
                kinds: ChangeKinds::MOVED,
            }]
        );
    }

    #[test]
    fn cross_track_move_at_same_timestamp_reports_moved() {
        let mut old = fixture();
        old.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        let mut new = old.clone();
        Operation::MoveClip {
            clip: ClipId(2),
            to_track: TrackId(2),
            to: TimeCode(100),
        }
        .apply(&mut new)
        .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![ChangedSpan {
                start: TimeCode(100),
                end: TimeCode(200),
                kinds: ChangeKinds::MOVED,
            }]
        );
    }

    #[test]
    fn unchanged_gain_curve_does_not_report_mix_change() {
        let mut document = fixture();
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: Some(AutomationCurve {
                keyframes: vec![
                    kinewright_core::Keyframe {
                        at: TimeCode(40),
                        value: -120,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    kinewright_core::Keyframe {
                        at: TimeCode(80),
                        value: 0,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            }),
        }
        .apply(&mut document)
        .unwrap();

        assert!(changed_project_spans(&document, &document.clone()).is_empty());
        assert_eq!(changed_project_range(&document, &document.clone()), None);
    }

    #[test]
    fn deleting_last_clip_uses_playable_seek_target_so_next_terminates() {
        let old = fixture();
        let mut new = old.clone();
        Operation::DeleteClip { clip: ClipId(3) }
            .apply(&mut new)
            .unwrap();
        assert_eq!(new.duration, TimeCode(200));

        let spans = changed_project_spans(&old, &new);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start, TimeCode(200));
        assert_eq!(spans[0].seek_target(new.duration), TimeCode(199));
        assert_eq!(
            next_changed_span(&spans, TimeCode(0), new.duration),
            Some(spans[0])
        );
        assert_eq!(
            next_changed_span(&spans, TimeCode(199), new.duration),
            None,
            "once seek clamps to the last playable frame, Next must disable"
        );
    }

    #[test]
    fn in_place_replacement_merges_cut_and_added_while_adjacent_ranges_stay_separate() {
        let old = fixture();
        let mut replaced = old.clone();
        let mut replacement = replaced.tracks[0].clips[1].clone();
        replacement.id = ClipId(99);
        replacement.source_range = TimeCode(300)..TimeCode(400);
        replaced.tracks[0].clips[1] = replacement;

        let spans = changed_project_spans(&old, &replaced);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start, TimeCode(100));
        assert_eq!(spans[0].end, TimeCode(200));
        assert_eq!(
            spans[0].kinds,
            ChangeKinds::REMOVED.union(ChangeKinds::ADDED)
        );

        // Adjacent nonempty edited ranges still stay distinct jump stops.
        let mut adjacent = old.clone();
        adjacent.tracks[0].clips[0].audio_gain_tenth_db = -20;
        adjacent.tracks[0].clips[1].audio_gain_tenth_db = -40;
        let adjacent_spans = changed_project_spans(&old, &adjacent);
        assert_eq!(adjacent_spans.len(), 2);
        assert_eq!(adjacent_spans[0].start, TimeCode(0));
        assert_eq!(adjacent_spans[0].end, TimeCode(100));
        assert_eq!(adjacent_spans[1].start, TimeCode(100));
        assert_eq!(adjacent_spans[1].end, TimeCode(200));
    }

    #[test]
    fn adjacent_ripple_deletes_with_gaps_project_both_exact_seams() {
        let mut old = fixture();
        let template = old.tracks[0].clips[0].clone();
        old.tracks[0].clips = (1_u64..=4)
            .map(|id| {
                let start = i64::try_from((id - 1) * 125).unwrap();
                Clip {
                    id: ClipId(id),
                    timeline_start: TimeCode(start),
                    source_range: TimeCode(0)..TimeCode(100),
                    ..template.clone()
                }
            })
            .collect();
        old.duration = TimeCode(475);
        let mut new = old.clone();
        Operation::RippleDeleteClip { clip: ClipId(2) }
            .apply(&mut new)
            .unwrap();
        Operation::RippleDeleteClip { clip: ClipId(3) }
            .apply(&mut new)
            .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![
                ChangedSpan {
                    start: TimeCode(125),
                    end: TimeCode(125),
                    kinds: ChangeKinds::REMOVED,
                },
                ChangedSpan {
                    start: TimeCode(150),
                    end: TimeCode(150),
                    kinds: ChangeKinds::REMOVED,
                },
            ]
        );
    }

    #[test]
    fn plain_delete_does_not_hide_cross_track_move_starting_inside_deleted_interval() {
        let mut old = fixture();
        let mut other = old.tracks[0].clips[0].clone();
        other.id = ClipId(10);
        other.timeline_start = TimeCode(150);
        old.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![other],
        });
        let mut new = old.clone();
        Operation::DeleteClip { clip: ClipId(2) }
            .apply(&mut new)
            .unwrap();
        Operation::MoveClip {
            clip: ClipId(10),
            to_track: TrackId(2),
            to: TimeCode(50),
        }
        .apply(&mut new)
        .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![ChangedSpan {
                start: TimeCode(50),
                end: TimeCode(150),
                kinds: ChangeKinds::MOVED.union(ChangeKinds::REMOVED),
            }]
        );
    }

    #[test]
    fn ripple_delete_on_unlocked_source_suppresses_shifted_locked_receiving_track() {
        let mut old = fixture();
        old.tracks[0].sync_lock = false;
        let mut locked_clip = old.tracks[0].clips[2].clone();
        locked_clip.id = ClipId(10);
        old.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![locked_clip],
        });
        let mut new = old.clone();
        Operation::RippleDeleteClip { clip: ClipId(2) }
            .apply(&mut new)
            .unwrap();

        let spans = changed_project_spans(&old, &new);
        assert_eq!(
            spans,
            vec![ChangedSpan {
                start: TimeCode(100),
                end: TimeCode(100),
                kinds: ChangeKinds::REMOVED,
            }]
        );
    }

    #[test]
    fn head_ripple_delete_on_4096_clip_track_stays_sublinear_and_exact() {
        let mut old = fixture();
        let template = old.tracks[0].clips[0].clone();
        old.media_pool[0].duration = TimeCode(100_000);
        old.tracks[0].clips = (1_u64..=4_096)
            .map(|id| {
                let start = i64::try_from((id - 1) * 10).unwrap();
                Clip {
                    id: ClipId(id),
                    timeline_start: TimeCode(start),
                    source_range: TimeCode(0)..TimeCode(10),
                    ..template.clone()
                }
            })
            .collect();
        old.duration = TimeCode(40_960);
        let mut new = old.clone();
        Operation::RippleDeleteClip { clip: ClipId(1) }
            .apply(&mut new)
            .unwrap();

        let started = std::time::Instant::now();
        let spans = changed_project_spans(&old, &new);
        let elapsed = started.elapsed();
        assert_eq!(
            spans,
            vec![ChangedSpan {
                start: TimeCode(0),
                end: TimeCode(0),
                kinds: ChangeKinds::REMOVED,
            }]
        );
        assert!(
            elapsed < std::time::Duration::from_millis(250),
            "4096-clip ripple diff should stay O(N log N), took {elapsed:?}"
        );
    }
}
