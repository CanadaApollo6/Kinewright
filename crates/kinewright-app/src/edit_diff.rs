//! Changed-range computation between document snapshots (M24 phase 2).
//!
//! The session stream turns each agent edit into a watchable diff: the range
//! returned here is what the monitor cues and what an operation card plays.

use std::collections::BTreeMap;

use kinewright_core::{AutomationCurve, Clip, ClipContent, ClipId, Document, TimeCode};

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

/// Compare two documents and return every distinct content-visible changed span
/// in timeline order, merging overlapping spans while keeping separate edits
/// jumpable on their own.
///
/// A ripple edit shifts every downstream clip, which a naive field diff would
/// report as "everything after the cut changed". Clips that are identical
/// when aligned from the document END (same content, same distance from the
/// end) are treated as an unchanged, shifted suffix and excluded, so the
/// spans cover the seams a reviewer actually needs to watch. Returns empty
/// when nothing content-visible changed (for example marker or sync-lock
/// edits).
pub(crate) fn changed_project_spans(old: &Document, new: &Document) -> Vec<ChangedSpan> {
    let old_clips = clip_index(old);
    let new_clips = clip_index(new);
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

    for (id, (old_clip, old_end)) in &old_clips {
        match new_clips.get(id) {
            None => {
                push(
                    old_clip.timeline_start.0,
                    old_clip.timeline_start.0,
                    ChangeKinds::REMOVED,
                );
            }
            Some((new_clip, new_end)) => {
                let content_equal = clip_content_equal(old_clip, new_clip);
                if content_equal && old_clip.timeline_start == new_clip.timeline_start {
                    continue; // identical in place
                }
                let old_tail = old.duration.0 - old_end;
                let new_tail = new.duration.0 - new_end;
                if content_equal && old_tail == new_tail {
                    continue; // unchanged suffix, merely shifted by the edit
                }
                let kinds = classify_clip_delta(old_clip, new_clip);
                push(new_clip.timeline_start.0, *new_end, kinds);
            }
        }
    }
    for (id, (new_clip, new_end)) in &new_clips {
        if !old_clips.contains_key(id) {
            let kinds = if matches!(new_clip.content, ClipContent::Title(_)) {
                ChangeKinds::ADDED.union(ChangeKinds::TITLE)
            } else {
                ChangeKinds::ADDED
            };
            push(new_clip.timeline_start.0, *new_end, kinds);
        }
    }

    cover_mix_edits(old, new, &mut |from, to| push(from, to, ChangeKinds::MIX));

    raw.sort_by_key(|span| (span.start.0, span.end.0));
    let mut merged: Vec<ChangedSpan> = Vec::with_capacity(raw.len());
    for span in raw {
        if let Some(last) = merged.last_mut() {
            let overlaps = span.start.0 < last.end.0
                || (span.start.0 == last.start.0 && span.end.0 == last.end.0);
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

/// The last changed span starting strictly before `at`.
pub(crate) fn prev_changed_span(spans: &[ChangedSpan], at: TimeCode) -> Option<ChangedSpan> {
    spans.iter().rev().find(|span| span.start < at).copied()
}

/// The first changed span starting strictly after `at`.
pub(crate) fn next_changed_span(spans: &[ChangedSpan], at: TimeCode) -> Option<ChangedSpan> {
    spans.iter().find(|span| span.start > at).copied()
}

fn classify_clip_delta(old: &Clip, new: &Clip) -> ChangeKinds {
    let mut kinds = ChangeKinds::default();
    if old.timeline_start != new.timeline_start {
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

fn clip_index(document: &Document) -> BTreeMap<ClipId, (&Clip, i64)> {
    let mut index = BTreeMap::new();
    for clip in document.tracks.iter().flat_map(|track| &track.clips) {
        let end = document
            .clip_duration(clip)
            .map_or(clip.timeline_start.0, |duration| {
                clip.timeline_start.0.saturating_add(duration.0)
            });
        index.insert(clip.id, (clip, end));
    }
    index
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
    match (old, new) {
        (None, None) => {}
        (Some(old), None) => {
            let (start, end) = curve_span(old, duration);
            cover(start, end);
        }
        (_, Some(new)) => {
            let (start, end) = curve_span(new, duration);
            cover(start, end);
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

        assert_eq!(next_changed_span(&spans, TimeCode(0)), Some(spans[1]));
        assert_eq!(next_changed_span(&spans, TimeCode(200)), None);
        assert_eq!(prev_changed_span(&spans, TimeCode(250)), Some(spans[1]));
        assert_eq!(prev_changed_span(&spans, TimeCode(200)), Some(spans[0]));
        assert_eq!(prev_changed_span(&spans, TimeCode(0)), None);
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
}
