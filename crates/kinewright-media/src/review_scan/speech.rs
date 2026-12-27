//! The join audit (L11): every audible edge of a speech-bearing kept segment
//! is guarded on its source PCM, with the kept words' source spans as the
//! words and voice. No recognition runs; the output is not transcribed.
//!
//! Edges at output 0 and at the output's end are guarded like any other
//! (F5): what matters is whether the source is cut inside sound. A segment
//! that starts at its source's first sample or ends at its last cuts
//! nothing there.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use kinewright_core::dialogue::measure::ProfileBuilder;
use kinewright_core::dialogue::{
    AudibleSide, Dialogue, RefusalReason, Settings, SourceRange, Word,
};
use kinewright_core::{
    AUDIO_EDIT_RATE, AssetId, ExactMicros, ExportCancellation, MediaAsset, MediaError,
};

use super::plan::{Plan, SourceClock, samples_at};
use super::{MAX_JOIN_EDGES, MAX_JOIN_PROFILE_HOPS, RetainedSpeechConfig, ReviewScanInputs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum JoinVerdict {
    Clean,
    InSound(String),
    Unmeasured,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JoinResult {
    pub output_us: u64,
    pub verdict: JoinVerdict,
}

#[derive(Debug, Default)]
pub(super) struct JoinScan {
    pub joins: Vec<JoinResult>,
    /// Edges found, including those not guarded.
    pub expected: u64,
    /// Edges past `MAX_JOIN_EDGES` or the profile budget.
    pub omitted: u64,
    /// Assets whose profile could not be built, with the edges it held.
    pub failed: Vec<(AssetId, String, u64)>,
}

/// A segment edge this close to its source's end (one sample at 48 kHz,
/// rounded up) cuts nothing there: source durations on 29.97 or 59.94 fps
/// clocks are not exact (R9).
const UNCUT_SLACK_US: u64 = 21;

/// An edge at its source's first sample, or within `UNCUT_SLACK_US` of
/// its last, cuts nothing.
pub(super) fn uncut_edge(source: ExactMicros, duration: Option<ExactMicros>) -> bool {
    source == ExactMicros::integer(0)
        || duration.is_some_and(|duration| {
            duration.floor().abs_diff(source.floor()) <= UNCUT_SLACK_US
                || duration.ceil().abs_diff(source.ceil()) <= UNCUT_SLACK_US
        })
}

impl SourceClock {
    fn duration(self, media: &MediaAsset) -> Option<ExactMicros> {
        match self {
            Self::Stream => Plan::asset_duration(media),
            Self::Recording { frames } => {
                ExactMicros::new(u128::from(frames) * 1_000_000, u64::from(AUDIO_EDIT_RATE)).ok()
            }
            Self::Unresolved => None,
        }
    }
}

type SourceKey = (AssetId, SourceClock);

/// One audible edge on its source clock.
struct Edge {
    source: ExactMicros,
    output_us: u64,
}

/// Share one profile across all edges of an asset on the same clock.
#[derive(Default)]
struct JoinGroup<'a> {
    words: Vec<(u64, u64, &'a str)>,
    edges: Vec<Edge>,
}

fn join_groups<'a>(
    inputs: &'a ReviewScanInputs<'_>,
    plan: &Plan<'_>,
    scan: &mut JoinScan,
) -> BTreeMap<SourceKey, JoinGroup<'a>> {
    let mut groups = BTreeMap::<SourceKey, JoinGroup>::new();
    for word in inputs.expectations.kept_words.known() {
        let Some((part, heard)) = plan.word_source(word) else {
            continue;
        };
        let part = &plan.audio[part];
        groups
            .entry((part.segment.asset, part.clock))
            .or_default()
            .words
            .push((heard.start.floor(), heard.end.ceil(), word.text.as_str()));
    }
    // A kept word makes every cut of this asset eligible. Only words on
    // the same clock can calibrate the profile for a cut.
    let assets_with_words: BTreeSet<_> = groups.keys().map(|&(asset, _)| asset).collect();
    for part in &plan.audio {
        if part.muted || !assets_with_words.contains(&part.segment.asset) {
            continue;
        }
        let duration = part.asset.and_then(|media| part.clock.duration(media));
        let sides = [
            (
                part.segment.source.start,
                part.segment.output.start,
                part.continued[0],
            ),
            (
                part.segment.source.end,
                part.segment.output.end,
                part.continued[1],
            ),
        ];
        for (source, output, continued) in sides {
            let uncut = match part.clock {
                SourceClock::Recording { .. } => {
                    source == ExactMicros::ZERO || duration == Some(source)
                }
                _ => uncut_edge(source, duration),
            };
            if continued || uncut {
                continue;
            }
            scan.expected += 1;
            if usize::try_from(scan.expected).unwrap_or(usize::MAX) > MAX_JOIN_EDGES {
                scan.omitted += 1;
                continue;
            }
            groups
                .entry((part.segment.asset, part.clock))
                .or_default()
                .edges
                .push(Edge {
                    source,
                    output_us: output.floor(),
                });
        }
    }
    groups.retain(|_, group| !group.edges.is_empty());
    groups
}

pub(super) fn guard_joins(
    inputs: &ReviewScanInputs<'_>,
    plan: &Plan<'_>,
    config: &RetainedSpeechConfig,
    cancellation: &ExportCancellation,
) -> Result<JoinScan, MediaError> {
    let mut scan = JoinScan::default();
    let mut budget = MAX_JOIN_PROFILE_HOPS;
    for ((asset, clock), mut group) in join_groups(inputs, plan, &mut scan) {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if group.words.is_empty() {
            scan.joins
                .extend(group.edges.into_iter().map(|edge| JoinResult {
                    output_us: edge.output_us,
                    verdict: JoinVerdict::Unmeasured,
                }));
            continue;
        }
        group.edges.sort_by_key(|edge| edge.source);
        let count = u64::try_from(group.edges.len()).unwrap_or(u64::MAX);
        let Some(media) = plan
            .document()
            .media_pool
            .iter()
            .find(|item| item.id == asset)
        else {
            scan.failed
                .push((asset, "the asset is not in the document".into(), count));
            continue;
        };
        let duration = clock.duration(media);
        let (duration_us, voice_limit) = match clock {
            SourceClock::Recording { .. } => {
                let end = duration.map_or(u64::MAX, ExactMicros::ceil);
                (end, end)
            }
            _ => (duration.map_or(u64::MAX, ExactMicros::floor), u64::MAX),
        };
        let windows = with_voice(
            windows(&group.edges, config.join_window_us, duration_us),
            &group.words,
            config.join_window_us,
            voice_limit,
        );
        let hops = window_hops(&windows);
        if hops > budget {
            scan.omitted += count;
            continue;
        }
        budget -= hops;
        match profile(
            inputs,
            media,
            clock,
            &windows,
            &group.words,
            config,
            cancellation,
        ) {
            Ok((dialogue, offsets)) => {
                for edge in &group.edges {
                    let verdict = guard(
                        &dialogue,
                        config.join_profile_rate,
                        &windows,
                        &offsets,
                        edge.source,
                    );
                    scan.joins.push(JoinResult {
                        output_us: edge.output_us,
                        verdict,
                    });
                }
            }
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Err(error) => scan.failed.push((asset, super::reason(&error), count)),
        }
    }
    Ok(scan)
}

/// Merged source windows of `reach` on each side of every edge.
fn windows(edges: &[Edge], reach: u64, duration_us: u64) -> Vec<Range<u64>> {
    let mut merged: Vec<Range<u64>> = Vec::new();
    for edge in edges {
        let at = edge.source.floor();
        let window =
            at.saturating_sub(reach).min(duration_us)..at.saturating_add(reach).min(duration_us);
        match merged.last_mut() {
            Some(last) if window.start <= last.end => last.end = last.end.max(window.end),
            _ => merged.push(window),
        }
    }
    merged
}

/// The 10 ms profile hops the windows hold.
fn window_hops(windows: &[Range<u64>]) -> u64 {
    windows
        .iter()
        .map(|window| (window.end - window.start).div_ceil(10_000))
        .sum()
}

/// R9: the profile needs voice to measure the speaker's level. When no
/// kept word falls in any edge window (cuts far from speech), the window
/// of the first kept words of the asset (up to `reach` long) joins them.
fn with_voice(
    mut windows: Vec<Range<u64>>,
    words: &[(u64, u64, &str)],
    reach: u64,
    limit: u64,
) -> Vec<Range<u64>> {
    let heard = |window: &Range<u64>| {
        words
            .iter()
            .any(|&(start, end, _)| start < window.end && end > window.start)
    };
    if windows.iter().any(heard) {
        return windows;
    }
    // The whole first word, and at least `reach`: a word cut by its window
    // maps outside the profile and flags no voice.
    let Some(&(start, end, _)) = words.iter().min_by_key(|&&(start, _, _)| start) else {
        return windows;
    };
    if start >= limit {
        return windows;
    }
    windows.push(start..end.max(start.saturating_add(reach.max(1))).min(limit));
    windows.sort_by_key(|window| window.start);
    let mut merged: Vec<Range<u64>> = Vec::with_capacity(windows.len());
    for window in windows {
        match merged.last_mut() {
            Some(last) if window.start <= last.end => last.end = last.end.max(window.end),
            _ => merged.push(window),
        }
    }
    merged
}

/// A profile window: its first source sample, its first sample on the
/// profile clock, and the samples it decoded.
type Offset = (u64, u64, u64);

/// The source windows decoded into one profile, with each window's first
/// sample on the profile clock and the samples it decoded.
fn profile(
    inputs: &ReviewScanInputs<'_>,
    media: &MediaAsset,
    clock: SourceClock,
    windows: &[Range<u64>],
    words: &[(u64, u64, &str)],
    config: &RetainedSpeechConfig,
    cancellation: &ExportCancellation,
) -> Result<(Dialogue, Vec<Offset>), MediaError> {
    let refuse = |error: &dyn std::fmt::Display| MediaError::Backend(super::reason(&error));
    let rate = config.join_profile_rate;
    let certified = inputs.sources.source(media.id)?;
    let mut builder = ProfileBuilder::new(rate, 1).map_err(|e| refuse(&e))?;
    // (window start sample, profile start sample, decoded samples) per
    // window; a source shorter than its window decodes less (R9).
    let mut offsets = Vec::with_capacity(windows.len());
    let mut position = 0_u64;
    for window in windows {
        let start = samples_at(ExactMicros::integer(window.start), rate);
        let end = samples_at(ExactMicros::integer(window.end), rate);
        let mut taken = 0_u64;
        // Calibrate joins from the original words, independent of clip effects.
        clock.read(
            (media, &certified),
            (rate, 1),
            None,
            start..end,
            cancellation,
            |chunk| {
                let keep = u64::try_from(chunk.len())
                    .unwrap_or(0)
                    .min(end - start - taken.min(end - start));
                builder
                    .push(&chunk[..usize::try_from(keep).unwrap_or(0)])
                    .map_err(|e| refuse(&e))?;
                taken += keep;
                Ok(taken < end - start)
            },
        )?;
        offsets.push((start, position, taken));
        position += taken;
    }
    let to_profile = |at: u64| -> Option<u64> {
        let sample = samples_at(ExactMicros::integer(at), rate);
        let index = offsets
            .partition_point(|(start, _, _)| *start <= sample)
            .checked_sub(1)?;
        let (start, profile_start, taken) = offsets[index];
        (sample < start + taken).then(|| {
            let local = at - start * 1_000_000 / u64::from(rate);
            profile_start * 1_000_000 / u64::from(rate) + local
        })
    };
    let mut spoken: Vec<Word> = Vec::new();
    let mut voice: Vec<SourceRange> = Vec::new();
    let mut sorted: Vec<&(u64, u64, &str)> = words.iter().collect();
    sorted.sort_unstable();
    sorted.dedup();
    for &&(start, end, text) in &sorted {
        // Words outside every window cannot touch a guarded edge.
        let (Some(start), Some(end)) = (to_profile(start), to_profile(end.saturating_sub(1)))
        else {
            continue;
        };
        let end = end + 1;
        if start >= end || spoken.last().is_some_and(|last| start < last.end_micros) {
            continue;
        }
        spoken.push(Word {
            text: text.to_owned(),
            start_micros: start,
            end_micros: end,
        });
        match voice.last_mut() {
            Some(range) if start <= range.end_micros => {
                range.end_micros = range.end_micros.max(end);
            }
            _ => voice.push(SourceRange {
                start_micros: start,
                end_micros: end,
            }),
        }
    }
    let profile = builder.finish(Some(&voice)).map_err(|e| refuse(&e))?;
    let dialogue = Dialogue::new(profile, spoken, Settings::default()).map_err(|e| refuse(&e))?;
    Ok((dialogue, offsets))
}

fn guard(
    dialogue: &Dialogue,
    rate: u32,
    windows: &[Range<u64>],
    offsets: &[Offset],
    source: ExactMicros,
) -> JoinVerdict {
    let at = source.floor();
    let Some(index) = windows.iter().position(|window| window.contains(&at)) else {
        return JoinVerdict::Unmeasured;
    };
    let (start, profile_start, taken) = offsets[index];
    if samples_at(source, rate) > start + taken {
        return JoinVerdict::Unmeasured;
    }
    let exact = |sample: u64| ExactMicros::new(u128::from(sample) * 1_000_000, u64::from(rate));
    let mapped = match (exact(start), exact(profile_start)) {
        (Ok(window_start), Ok(profile_at)) => source
            .checked_sub(window_start)
            .ok()
            .and_then(|local| local.checked_add(profile_at).ok()),
        _ => None,
    };
    let Some(mapped) = mapped else {
        return JoinVerdict::Unmeasured;
    };
    match dialogue.guard_exact(mapped, AudibleSide::In) {
        Ok(()) => JoinVerdict::Clean,
        Err(refusal) => match refusal.reason {
            RefusalReason::Unmeasured | RefusalReason::TimeOverflow => JoinVerdict::Unmeasured,
            reason => JoinVerdict::InSound(super::reason(&reason)),
        },
    }
}
