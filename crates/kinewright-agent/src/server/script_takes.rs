//! Every complete take of every script line, one bounded page at a time.

use std::{
    fmt::Write as _,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
};

use kinewright_core::{
    AssetId, AssetTranscript, MediaAsset, Rational, TimeCode, TimelineRevision, TranscriptStatus,
    script_takes::{
        LeftOut, LineTakes, MAX_RECORDINGS, NEAR_MISS_BUDGET, NearMiss, PassageAnswer, Recording,
        Script, ScriptCue, ScriptFormat, SearchLimits, Take, TakeSearch, TakeSearchError,
        parse_script,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Arc, BTreeSet, CallToolResult, KinewrightMcp, McpError, error_text, render_asset_transcript,
    revision_conflict_text, success_structured, transcript_snapshot,
};

pub(super) const GUIDE: &str = "Compare two distinct clean takes of the same line. Read every page at one revision. Count the same range on a duplicate recording (same_recording_as) once. Flag missing recordings and checks. A near miss or uncertain take cannot prove an alternative.
Name both recordings and source ranges. Compare wording, extra fillers and timing against the editor's goal. Distinguish a recorded reason (get_project_decisions when available) from your recommendation. Offer to keep, restore or switch without making an edit.
duration_ms spans the words. gap marks the first longest positive transcript gap [start,end) in source frames. before.gap and after.gap count source frames. Negative values indicate overlap. left_index counts from zero in the recording. For clipped labels or another beat, pass word_range as source_range to get_transcripts. Word times alone cannot establish silence, delivery or what happens on screen.
Use get_review_range with frames_and_audio (up to 6 seconds and 360 frames). For the current cut, locate the clip in get_timeline_state and omit plan_id. For a proposal, pass plan_id and identify the routed clip by track_id and clip_path in audio.inputs. Match cached_words to that occurrence in order. Check source_word_frames, partial words and cached_words.truncated. A one-frame partial neighbour can come from rounding. Listen for speech at both edges.
audio.inputs follows track mute and solo settings before gain, fades and effects. It omits disabled, picture-only and retimed clips. Intersect source_samples with the gap, converting each boundary with floor(frame × 48000 / recording fps). Use project_samples at 48000 Hz for elapsed time. Flag interruptions or incomplete evidence.
Recheck search and review before committing and after edits or Undo. A transcript can change independently of timeline revision.";

const PAGE_LINES: usize = 16;
const REPLY_BYTES: usize = 64 * 1024;
/// Room for the lines of one page. The totals around them are bounded too, and
/// a whole reply stays under 64 KiB.
const PAGE_BYTES: usize = 40 * 1024;
const TEXT_CHARACTERS: usize = 600;
const NOTE_CHARACTERS: usize = 160;
const GAP_LABEL_CHARACTERS: usize = 32;
const MAX_CUES: usize = 8;
const MAX_DIFFERENCES: usize = 8;
/// Longer pauses are worth a look before the take is used.
const LONG_PAUSE_SECONDS: i64 = 2;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// The whole script as written.
    script: String,
    format: ScriptFormat,
    /// Transcribed recordings to search, up to 32.
    asset_ids: Vec<AssetId>,
    /// Answers for the unclear passages a reply listed.
    #[serde(default)]
    passages: Vec<PassageAnswer>,
    /// Search only these lines, counted from 1. Use it after an incomplete search.
    lines: Option<LineRange>,
    /// `next_cursor` from the last page. Keep every other argument the same.
    cursor: Option<String>,
}

#[derive(Clone, Copy, Hash, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LineRange {
    first: usize,
    last: usize,
}

impl KinewrightMcp {
    pub(super) fn script_takes(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let ids = &request.asset_ids;
        if ids.is_empty() || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return Ok(error_text("asset_ids needs one or more different assets"));
        }
        let mut sources = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(asset) = document.asset(*id) else {
                return Ok(error_text(format!("asset {id} does not exist")));
            };
            sources.push(Source::new(asset, self.analysis.transcript_status(asset)));
        }
        Ok(match reply(request, revision, &sources) {
            Ok((text, body)) => {
                let result = success_structured(text, body);
                if crate::runtime::serialized_size(&result)
                    .is_none_or(|bytes| bytes >= REPLY_BYTES as u64)
                {
                    return Ok(error_text(
                        "This page cannot fit one line of evidence. Request fewer lines or recordings.",
                    ));
                }
                result
            }
            Err(error) => error_text(error),
        })
    }
}

/// One recording and what is known about its speech.
struct Source<'a> {
    asset: &'a MediaAsset,
    status: TranscriptStatus,
    /// Present when the whole recording can be searched.
    transcript: Option<Arc<AssetTranscript>>,
}

impl<'a> Source<'a> {
    fn new(asset: &'a MediaAsset, status: TranscriptStatus) -> Self {
        let transcript = match &status {
            // The path cache retains the ID of the first import.
            TranscriptStatus::Ready(transcript)
                if transcript.source_fps == asset.fps
                    && asset
                        .source_fingerprint
                        .content_sha256
                        .as_ref()
                        .is_none_or(|hash| *hash == transcript.content_sha256) =>
            {
                Some(transcript.clone())
            }
            TranscriptStatus::NoSpeech => Some(Arc::new(AssetTranscript {
                asset: asset.id,
                content_sha256: String::new(),
                source_fps: asset.fps,
                words: Vec::new(),
            })),
            _ => None,
        };
        Self {
            asset,
            status,
            transcript,
        }
    }

    fn report(&self, earlier: &[Self]) -> Value {
        let mut report = json!({
            "asset_id": self.asset.id,
            "searched": self.transcript.is_some(),
            "duration": self.asset.duration,
            "fps": {"numerator": self.asset.fps.numerator(), "denominator": self.asset.fps.denominator()},
        });
        if let Some(transcript) = &self.transcript {
            report["words"] = json!(transcript.words.len());
            let hash = &transcript.content_sha256;
            if !hash.is_empty()
                && let Some(first) = earlier.iter().find(|source| {
                    source
                        .transcript
                        .as_ref()
                        .is_some_and(|t| t.content_sha256 == *hash)
                })
            {
                report["same_recording_as"] = json!(first.asset.id);
            }
        } else {
            let detail = match &self.status {
                TranscriptStatus::Ready(_) => {
                    "the transcript does not match this recording or its frame rate".to_owned()
                }
                status => render_asset_transcript(self.asset.id, status),
            };
            report["no_transcript"] = json!(clip(&detail, NOTE_CHARACTERS));
        }
        report
    }
}

/// Where a page starts: a script line and a take of that line, from zero.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    line: usize,
    take: usize,
}

fn reply(
    request: &Request,
    revision: TimelineRevision,
    sources: &[Source<'_>],
) -> Result<(String, Value), String> {
    // Each asset takes room in the reply, with or without a transcript.
    if sources.len() > MAX_RECORDINGS {
        return Err(TakeSearchError::TooManyRecordings.to_string());
    }
    let script = parse_script(&request.script, request.format, &request.passages)
        .map_err(|error| error.to_string())?;
    let written = script.lines.len();
    let wanted = select_lines(written, request.lines)?;
    let snapshot = snapshot(request, sources);
    let first = Place {
        line: wanted.start,
        take: 0,
    };
    let place = match &request.cursor {
        Some(cursor) => read_cursor(cursor, &snapshot, &wanted)?,
        None => first,
    };
    let searched: Vec<_> = sources
        .iter()
        .filter_map(|source| Some((source.asset, source.transcript.as_deref()?)))
        .collect();
    let recordings = searched
        .iter()
        .map(|(asset, transcript)| Recording {
            transcript,
            duration: asset.duration,
        })
        .collect();
    let limits = SearchLimits::default();
    let search = TakeSearch::of_lines(&script, wanted.clone(), recordings, limits)
        .map_err(|error| error.to_string())?;
    let report = Report {
        script: &script,
        wanted: wanted.clone(),
        searched,
        search,
        every_source: sources.iter().all(|source| source.transcript.is_some()),
    };
    let (summary, counts) = report.summary();
    let mut body = json!({
        "timeline_revision": revision,
        "script_lines": written,
        "searched_lines": {"first": wanted.start + 1, "last": wanted.end},
        "comparisons": report.search.comparisons(),
        "limits": {"comparisons": limits.comparisons, "takes": limits.takes},
        "recordings": sources.iter().enumerate().map(|(i, source)| source.report(&sources[..i])).collect::<Vec<_>>(),
        "summary": summary,
        "lines": [],
        "next_cursor": null,
    });
    let closing = report.cues(written);
    if place == first && wanted.end == written && !closing.is_empty() {
        body["cues_after_last_line"] = json!(closing);
    }
    let missing: Vec<_> = sources
        .iter()
        .filter(|source| source.transcript.is_none())
        .map(|source| source.asset.id.to_string())
        .collect();
    let mut text = counts;
    if !missing.is_empty() {
        let _ = write!(
            text,
            " No transcript for asset {}, so no line can be called missing yet. Transcribe with get_transcripts and search again.",
            missing.join(", ")
        );
    }
    // Long recording errors and the summary for 2,000 lines share the reply
    // with the takes. Leave space for both copies of the cursor and framing.
    let overhead = text.len() + body.to_string().len() + 1024;
    let room = PAGE_BYTES.min(REPLY_BYTES.saturating_sub(overhead));
    let (lines, next) = report.page(place, room);
    body["lines"] = Value::Array(lines);
    if let Some(next) = next {
        let cursor = format!("{}.{}.{snapshot}", next.line, next.take);
        let _ = write!(text, " Continue with cursor={cursor}.");
        body["next_cursor"] = Value::String(cursor);
    }
    Ok((text, body))
}

/// The lines to search, counted from zero.
fn select_lines(written: usize, range: Option<LineRange>) -> Result<Range<usize>, String> {
    match range {
        None => Ok(0..written),
        Some(LineRange { first, last }) if first > 0 && first <= last && last <= written => {
            Ok(first - 1..last)
        }
        Some(_) => Err(format!(
            "lines must be within 1 and {written}, first before last"
        )),
    }
}

/// What a cursor belongs to. Any change to the request or transcripts ends it.
fn snapshot(request: &Request, sources: &[Source<'_>]) -> String {
    let statuses: Vec<_> = sources
        .iter()
        .map(|source| (source.asset.id, source.status.clone()))
        .collect();
    let mut hash = DefaultHasher::new();
    transcript_snapshot(&statuses, None).hash(&mut hash);
    // A recording without speech is searched. One without a transcript is not.
    for source in sources {
        source.transcript.is_some().hash(&mut hash);
        source.asset.duration.hash(&mut hash);
        source.asset.fps.hash(&mut hash);
        source
            .asset
            .source_fingerprint
            .content_sha256
            .hash(&mut hash);
    }
    request.script.hash(&mut hash);
    format!("{:?}{:?}", request.format, request.passages).hash(&mut hash);
    request.lines.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

fn read_cursor(cursor: &str, snapshot: &str, wanted: &Range<usize>) -> Result<Place, String> {
    let mut parts = cursor.splitn(3, '.');
    let mut number = || parts.next()?.parse::<usize>().ok();
    let place = number().zip(number());
    let same = parts.next() == Some(snapshot);
    place
        .filter(|(line, _)| same && wanted.contains(line))
        .map(|(line, take)| Place { line, take })
        .ok_or_else(|| {
            "The script, lines, assets or transcripts changed. Start again without a cursor."
                .to_owned()
        })
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum LineState {
    TakesFound,
    /// Takes, and each has a reason not to use it before it is read.
    OnlyUncertainTakes,
    NoCompleteTake,
    SearchIncomplete,
    NeedsAnswer,
}

struct Report<'a> {
    script: &'a Script,
    /// The searched lines. The others are only there for their neighbours.
    wanted: Range<usize>,
    searched: Vec<(&'a MediaAsset, &'a AssetTranscript)>,
    search: TakeSearch<'a>,
    every_source: bool,
}

impl Report<'_> {
    fn state(&self, line: usize) -> LineState {
        let LineTakes { takes, complete } = &self.search.lines()[line];
        if !self.script.lines[line].unclear.is_empty() {
            LineState::NeedsAnswer
        } else if takes.iter().any(Take::is_clean) {
            LineState::TakesFound
        } else if !complete || !self.every_source {
            LineState::SearchIncomplete
        } else if takes.is_empty() {
            LineState::NoCompleteTake
        } else {
            LineState::OnlyUncertainTakes
        }
    }

    /// Totals over every searched line, so each page says what is missing.
    fn summary(&self) -> (Value, String) {
        let numbers = |wanted: LineState| -> Vec<usize> {
            (self.wanted.clone())
                .filter(|&line| self.state(line) == wanted)
                .map(|line| line + 1)
                .collect()
        };
        let found = numbers(LineState::TakesFound).len();
        let groups = [
            (
                "no_complete_take",
                "No complete take",
                LineState::NoCompleteTake,
            ),
            (
                "only_uncertain_takes",
                "Only uncertain takes",
                LineState::OnlyUncertainTakes,
            ),
            (
                "search_incomplete",
                "Search incomplete",
                LineState::SearchIncomplete,
            ),
            (
                "needs_answer",
                "Needs an answer about unclear text",
                LineState::NeedsAnswer,
            ),
        ];
        let mut summary = json!({"takes_found": found});
        let mut text = format!(
            "{found} of {} script lines have a clean take.",
            self.wanted.len()
        );
        for (key, label, state) in groups {
            let lines = numbers(state);
            if !lines.is_empty() {
                let _ = write!(text, " {label}: {}.", list(&lines));
            }
            summary[key] = json!(lines);
        }
        (summary, text)
    }

    /// Lines from `place` until the page is full, and where the next one starts.
    fn page(&self, place: Place, mut room: usize) -> (Vec<Value>, Option<Place>) {
        let mut lines = Vec::new();
        let mut near_miss_budget = NEAR_MISS_BUDGET;
        for line in place.line..self.wanted.end {
            let from = if line == place.line { place.take } else { 0 };
            if lines.len() == PAGE_LINES {
                return (lines, Some(Place { line, take: 0 }));
            }
            let mut entry = self.line(line, &mut near_miss_budget);
            let size = entry.to_string().len();
            if size > room && !lines.is_empty() {
                return (lines, Some(Place { line, take: from }));
            }
            room = room.saturating_sub(size);
            let takes = &self.search.lines()[line].takes;
            for (index, take) in takes.iter().enumerate().skip(from) {
                let value = self.take(line, index, take);
                let size = value.to_string().len() + 1;
                if size > room && index == from && !lines.is_empty() {
                    return (lines, Some(Place { line, take: from }));
                }
                if size > room && index > from {
                    lines.push(entry);
                    return (lines, Some(Place { line, take: index }));
                }
                room = room.saturating_sub(size);
                let group = if take.is_clean() {
                    "takes"
                } else {
                    "uncertain_takes"
                };
                match entry[group].as_array_mut() {
                    Some(group) => group.push(value),
                    None => entry[group] = json!([value]),
                }
            }
            lines.push(entry);
        }
        (lines, None)
    }

    fn line(&self, line: usize, near_miss_budget: &mut u64) -> Value {
        let written = &self.script.lines[line];
        let state = self.state(line);
        let found = &self.search.lines()[line];
        let mut entry = json!({
            "line": line + 1,
            "paragraph": written.beat + 1,
            "text": clip(&written.text, TEXT_CHARACTERS),
            "state": state,
            "takes_total": found.takes.len(),
            "clean_total": found.takes.iter().filter(|take| take.is_clean()).count(),
        });
        let cues = self.cues(line);
        if !cues.is_empty() {
            entry["cues"] = json!(cues);
        }
        if !written.unclear.is_empty() {
            entry["unclear"] = json!(written.unclear.iter().take(MAX_CUES).collect::<Vec<_>>());
        }
        if state == LineState::TakesFound && !(found.complete && self.every_source) {
            entry["more_takes_possible"] = json!(true);
        }
        let mut earlier = 0..line;
        if let Some(same) = earlier.find(|&at| self.script.lines[at].text == written.text) {
            entry["same_text_as_line"] = json!(same + 1);
        }
        if state == LineState::NoCompleteTake {
            match self.search.near_misses(line, near_miss_budget) {
                Some(attempts) => {
                    let attempts: Vec<_> = attempts.iter().map(|a| self.near_miss(a)).collect();
                    entry["near_misses_not_usable"] = json!(attempts);
                }
                None => entry["near_misses_skipped"] = json!("over the comparison limit"),
            }
        }
        entry
    }

    fn cues(&self, line: usize) -> Vec<Value> {
        let cues = self.script.cues.iter().filter(|cue| cue.line == line);
        cues.take(MAX_CUES)
            .map(
                |ScriptCue {
                     kind, text, word, ..
                 }| {
                    json!({"kind": kind, "text": clip(text, NOTE_CHARACTERS), "after_words": word})
                },
            )
            .collect()
    }

    fn take(&self, line: usize, index: usize, take: &Take) -> Value {
        let (asset, transcript) = self.searched[take.recording];
        let facts = self.search.facts(line, take);
        let takes = &self.search.lines()[line].takes;
        let later = takes
            .iter()
            .filter(|other| {
                other.recording == take.recording
                    && other.words.start > take.words.start
                    && other.is_clean()
            })
            .count();
        let pause = facts
            .longest_pause
            .map_or(TimeCode::ZERO, |(pause, _)| pause);
        let long = i128::from(pause.0) * i128::from(asset.fps.denominator())
            > i128::from(LONG_PAUSE_SECONDS) * i128::from(asset.fps.numerator());
        let checks: Vec<_> = [(long, "long_pause"), (facts.uncertain_timing, "word_times")]
            .into_iter()
            .filter_map(|(check, name)| check.then_some(name))
            .collect();
        let reasons: Vec<_> = [
            (
                take.cut_before || take.cut_after,
                "cut_from_longer_sentence",
            ),
            (take.uncertain_number, "number_uncertain"),
        ]
        .into_iter()
        .filter_map(|(reason, name)| reason.then_some(name))
        .collect();
        // The word next to the take, or the rest of the sentence it is cut from.
        let words = &transcript.words;
        let edge_gap = |end: TimeCode, start: TimeCode| {
            let frames = start.0.saturating_sub(end.0);
            // Preserve signed overlaps for inspection when word times are suspect.
            if facts.uncertain_timing {
                frames
            } else {
                frames.max(0)
            }
        };
        let before = take.words.start.checked_sub(1).map(|at| {
            let gap = edge_gap(words[at].source_end, facts.words.start);
            match &facts.left_out_before {
                Some(LeftOut { words, more }) => {
                    let text = self.search.heard(take.recording, words.clone());
                    json!({"left_out": clip_start(&text, *more), "gap": gap})
                }
                None => json!({"word": clip(&words[at].text, NOTE_CHARACTERS), "gap": gap}),
            }
        });
        let after = words.get(take.words.end).map(|word| {
            let gap = edge_gap(facts.words.end, word.source_start);
            match &facts.left_out_after {
                Some(LeftOut { words, more }) => {
                    let mut text = self.search.heard(take.recording, words.clone());
                    text.push_str(if *more { " \u{2026}" } else { "" });
                    json!({"left_out": clip(&text, NOTE_CHARACTERS), "gap": gap})
                }
                None => json!({"word": clip(&word.text, NOTE_CHARACTERS), "gap": gap}),
            }
        });
        let duration = facts.words.end.0.saturating_sub(facts.words.start.0);
        let (duration_ms, gap) = if facts.uncertain_timing {
            (None, None)
        } else {
            (
                milliseconds(duration, asset.fps),
                facts
                    .longest_pause
                    .and_then(|(frames, at)| word_gap(transcript, frames, at)),
            )
        };
        let mut value = json!({
            "take": index + 1,
            "asset_id": asset.id,
            "source_range": {"start": facts.cut.start, "end": facts.cut.end},
            "word_range": {"start": facts.words.start, "end": facts.words.end},
            "heard": clip(&self.search.heard(take.recording, take.words.clone()), TEXT_CHARACTERS),
            "duration": duration,
            "duration_ms": duration_ms,
            "gap": gap,
            "longest_pause": pause,
            "added_fillers": facts.added_fillers,
            "later_takes": later,
            "before": before,
            "after": after,
        });
        if !reasons.is_empty() {
            value["reasons"] = json!(reasons);
        }
        if !checks.is_empty() {
            value["check"] = json!(checks);
        }
        value
    }

    fn near_miss(&self, attempt: &NearMiss) -> Value {
        let (asset, transcript) = self.searched[attempt.recording];
        let words = &transcript.words[attempt.words.clone()];
        let differences: Vec<_> = attempt
            .differences
            .iter()
            .take(MAX_DIFFERENCES)
            .map(|difference| {
                let mut value = json!({"kind": difference.kind});
                for (key, text) in [("script", &difference.script), ("heard", &difference.heard)] {
                    if !text.is_empty() {
                        value[key] = json!(clip(text, NOTE_CHARACTERS));
                    }
                }
                if let Some(critical) = difference.critical {
                    value["critical"] = json!(critical);
                }
                value
            })
            .collect();
        json!({
            "asset_id": asset.id,
            "from": words.first().map(|word| word.source_start),
            "to": words.last().map(|word| word.source_end),
            "differences_total": attempt.differences.len(),
            "differences": differences,
        })
    }
}

fn milliseconds(frames: i64, fps: Rational) -> Option<u64> {
    let scaled = i128::from(frames) * 1_000 * i128::from(fps.denominator());
    let rate = i128::from(fps.numerator());
    u64::try_from((scaled + rate / 2).checked_div(rate)?).ok()
}

fn word_gap(transcript: &AssetTranscript, frames: TimeCode, at: usize) -> Option<Value> {
    let left = &transcript.words[at];
    let right = &transcript.words[at + 1];
    let mut gap = json!({
        "left_index": at,
        "left": clip(&left.text, GAP_LABEL_CHARACTERS),
        "right": clip(&right.text, GAP_LABEL_CHARACTERS),
        "start": left.source_end,
        "end": right.source_start,
        "ms": milliseconds(frames.0, transcript.source_fps)?,
    });
    if left.text.chars().nth(GAP_LABEL_CHARACTERS).is_some()
        || right.text.chars().nth(GAP_LABEL_CHARACTERS).is_some()
    {
        gap["clipped"] = json!(true);
    }
    Some(gap)
}

fn clip(text: &str, characters: usize) -> String {
    match text.char_indices().nth(characters) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_owned(),
    }
}

/// The end of a text, for words that stand before a take.
fn clip_start(text: &str, more: bool) -> String {
    let long = text.char_indices().rev().nth(NOTE_CHARACTERS - 1);
    let from = long.map_or(0, |(at, _)| at);
    match (from, more) {
        (0, false) => text.to_owned(),
        (0, true) => format!("\u{2026} {text}"),
        _ => format!("\u{2026}{}", &text[from..]),
    }
}

/// Line numbers as "3, 5 to 9 and 40 more".
fn list(lines: &[usize]) -> String {
    const SHOWN: usize = 12;
    let runs: Vec<_> = lines.chunk_by(|left, right| left + 1 == *right).collect();
    let shown: Vec<_> = runs
        .iter()
        .take(SHOWN)
        .map(|run| match run {
            [only] => format!("line {only}"),
            [first, .., last] => format!("lines {first} to {last}"),
            [] => String::new(),
        })
        .collect();
    let rest: usize = runs.iter().skip(SHOWN).map(|run| run.len()).sum();
    let mut text = shown.join(", ");
    if rest > 0 {
        let _ = write!(text, " and {rest} more");
    }
    text
}

#[cfg(test)]
#[path = "script_takes_tests.rs"]
mod tests;
