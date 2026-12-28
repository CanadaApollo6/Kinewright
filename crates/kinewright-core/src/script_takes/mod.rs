//! Matching a script against transcribed recordings.
//!
//! [`parse_script`] reads the script into lines. [`TakeSearch`] finds every
//! complete take of every line by exact wording and reports the exact source
//! frames. For a line without a take, [`TakeSearch::near_misses`] explains the
//! closest attempts. Nothing here reads media, stores a result or picks a take.

mod nearest;
mod numbers;
mod script;
mod search;
mod words;

#[cfg(test)]
mod tests;

use std::ops::Range;

pub use nearest::{CriticalWord, Difference, DifferenceKind, NearMiss};
pub use script::{
    CueKind, PassageAnswer, PassageRole, SCRIPT_MAX_BYTES, SCRIPT_MAX_LINES, SCRIPT_MAX_WORDS,
    Script, ScriptCue, ScriptError, ScriptFormat, ScriptLine, parse_script,
};
pub use search::{LeftOut, LineTakes, SearchLimits, Take};

use crate::{AssetTranscript, TimeCode, TranscriptWord, silence_cut_margin_frames};

/// The most recordings in one search.
pub const MAX_RECORDINGS: usize = 32;
/// The most recognized words in one search, over all recordings.
pub const MAX_RECOGNIZED_WORDS: usize = 100_000;
/// Comparison steps for one call of [`TakeSearch::near_misses`] or several
/// that share a budget.
pub const NEAR_MISS_BUDGET: u64 = 100_000_000;

/// A transcript and the length of the media it describes.
#[derive(Debug, Clone, Copy)]
pub struct Recording<'a> {
    pub transcript: &'a AssetTranscript,
    pub duration: TimeCode,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TakeSearchError {
    #[error("search at most {MAX_RECORDINGS} recordings at once")]
    TooManyRecordings,
    #[error("the transcripts have {0} words; search at most {MAX_RECOGNIZED_WORDS} at once")]
    TooManyWords(usize),
}

/// The takes of every script line in a set of recordings.
#[derive(Debug)]
pub struct TakeSearch<'a> {
    script: &'a Script,
    recordings: Vec<Recording<'a>>,
    index: search::Index,
    lines: Vec<LineTakes>,
    comparisons: u64,
}

/// Measured facts about one take. None of them rates the performance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeFacts {
    /// From the start of the first word to the end of the last.
    pub words: Range<TimeCode>,
    /// The same range with up to 100 ms of room on each side. It stops at the
    /// neighbouring words and at the ends of the recording.
    pub cut: Range<TimeCode>,
    /// The first longest positive word gap and the preceding transcript index.
    pub longest_pause: Option<(TimeCode, usize)>,
    /// "Um" and "uh" that the script does not have.
    pub added_fillers: usize,
    /// Word times run backwards, overlap beyond rounding, are empty or fall outside the recording.
    pub uncertain_timing: bool,
    /// The rest of the sentence on the sides where the take is cut from it.
    pub left_out_before: Option<LeftOut>,
    pub left_out_after: Option<LeftOut>,
}

impl<'a> TakeSearch<'a> {
    /// Search every line in every recording. Lines with unclear passages are
    /// not searched and stay incomplete.
    ///
    /// # Errors
    ///
    /// Returns an error when the recordings are over the stated limits.
    pub fn new(
        script: &'a Script,
        recordings: Vec<Recording<'a>>,
        limits: SearchLimits,
    ) -> Result<Self, TakeSearchError> {
        Self::of_lines(script, 0..script.lines.len(), recordings, limits)
    }

    /// Search only these lines. Each has the same takes as in a search of all
    /// lines, or it is incomplete. The lines around them are searched last, and
    /// only while they can show that a take is not cut. They stay empty and
    /// incomplete in the result.
    ///
    /// # Errors
    ///
    /// Returns an error when the recordings are over the stated limits.
    pub fn of_lines(
        script: &'a Script,
        wanted: Range<usize>,
        recordings: Vec<Recording<'a>>,
        limits: SearchLimits,
    ) -> Result<Self, TakeSearchError> {
        if recordings.len() > MAX_RECORDINGS {
            return Err(TakeSearchError::TooManyRecordings);
        }
        let total = recordings.iter().map(|r| r.transcript.words.len()).sum();
        if total > MAX_RECOGNIZED_WORDS {
            return Err(TakeSearchError::TooManyWords(total));
        }
        let lines = script
            .lines
            .iter()
            .map(|line| {
                if line.unclear.is_empty() {
                    line.tokens()
                } else {
                    Vec::new()
                }
            })
            .collect();
        let heard = recordings
            .iter()
            .map(|recording| {
                words::tokens(
                    recording
                        .transcript
                        .words
                        .iter()
                        .map(|word| word.text.as_str()),
                )
            })
            .collect();
        let index = search::Index::new(lines, heard);
        let (lines, comparisons) = index.search(wanted, limits);
        Ok(Self {
            script,
            recordings,
            index,
            lines,
            comparisons,
        })
    }

    /// One entry for each script line.
    #[must_use]
    pub fn lines(&self) -> &[LineTakes] {
        &self.lines
    }

    /// How many word comparisons the search made.
    #[must_use]
    pub const fn comparisons(&self) -> u64 {
        self.comparisons
    }

    /// The recognized words from `range`, as written in the transcript.
    #[must_use]
    pub fn heard(&self, recording: usize, range: Range<usize>) -> String {
        let words = &self.recordings[recording].transcript.words[range];
        let words: Vec<_> = words.iter().map(|word| word.text.trim()).collect();
        words.join(" ")
    }

    /// The closest attempts at a line, nearest first. They are explanations and
    /// never takes. Returns `None` when `budget` cannot cover the comparison.
    #[must_use]
    pub fn near_misses(&self, line: usize, budget: &mut u64) -> Option<Vec<NearMiss>> {
        let words: Vec<_> = self.script.lines[line].text.split_whitespace().collect();
        nearest::nearest(
            &self.index.lines[line],
            &self.index.recordings,
            &words,
            &|recording, range| self.heard(recording, range),
            budget,
        )
    }

    #[must_use]
    pub fn facts(&self, line: usize, take: &Take) -> TakeFacts {
        let recording = &self.recordings[take.recording];
        let all = &recording.transcript.words;
        let said = &all[take.words.clone()];
        let before = take.words.start.checked_sub(1).map(|index| &all[index]);
        let after = all.get(take.words.end);
        let start = said.iter().map(|word| word.source_start).min();
        let end = said.iter().map(|word| word.source_end).max();
        let words = start.unwrap_or_default()..end.unwrap_or_default();
        let margin = silence_cut_margin_frames(recording.transcript.source_fps);
        // Recognized times can lie outside the recording. The cut never does.
        let inside =
            |time: TimeCode| time.clamp(TimeCode::ZERO, recording.duration.max(TimeCode::ZERO));
        let floor = before.map_or(TimeCode::ZERO, |word| word.source_end);
        let ceiling = after.map_or(recording.duration, |word| word.source_start);
        let start = floor.max(TimeCode(words.start.0.saturating_sub(margin.0)));
        let end = ceiling.min(TimeCode(words.end.0.saturating_add(margin.0)));
        // Recognition floors starts and ceils ends. Even at the edges of a
        // take, two words meeting between frames can share one frame.
        let nearby = &all[take.words.start.saturating_sub(1)..(take.words.end + 1).min(all.len())];
        let in_order = |pair: &[TranscriptWord]| {
            let (left, right) = (&pair[0], &pair[1]);
            left.source_start <= right.source_start
                && left.source_end <= right.source_end
                && left.source_end.0 <= right.source_start.0.saturating_add(1)
        };
        let fillers = |tokens: &[words::Token]| tokens.iter().filter(|t| t.is_filler()).count();
        let heard = &self.index.recordings[take.recording];
        let tokens = heard.span(&take.words);
        let longest_pause = said
            .windows(2)
            .enumerate()
            .map(|(at, pair)| {
                let pause = pair[1].source_start.0.saturating_sub(pair[0].source_end.0);
                (TimeCode(pause), take.words.start + at)
            })
            .filter(|(pause, _)| *pause > TimeCode::ZERO)
            .max_by_key(|(pause, at)| (*pause, std::cmp::Reverse(*at)));
        TakeFacts {
            cut: inside(start.min(words.start))..inside(end.max(words.end)),
            longest_pause,
            left_out_before: (take.cut_before).then(|| heard.left_out_before(tokens.start)),
            left_out_after: (take.cut_after).then(|| heard.left_out_after(tokens.end)),
            added_fillers: fillers(&heard.tokens[tokens])
                .saturating_sub(fillers(&self.index.lines[line].tokens)),
            uncertain_timing: nearby.iter().any(|word| {
                word.source_start >= word.source_end
                    || word.source_start < TimeCode::ZERO
                    || word.source_end > recording.duration
            }) || !nearby.windows(2).all(in_order),
            words,
        }
    }
}
