//! The complete exact search.
//!
//! A take is an unbroken run of recognized words that says every script word
//! in order. Only a lone "um" or "uh" between two script words may be extra.
//! The search tries every word a take could start on, keeps every way of
//! reading on from there, and stops only at the end of the recording or at a
//! stated limit. A line it did not finish is reported as incomplete.
//!
//! A take is clean only when nothing of its sentence is left out. An edge of a
//! take is closed when, past any "um" or "uh", one of these stands there:
//!
//! - the start or end of the recording;
//! - a sure end of a sentence in the transcript, see `Stop::Sentence`;
//! - a take of the script's neighbouring line: the next line after the take, or
//!   the line before it in front of the take. That take must have clear numbers
//!   and be closed on its own far side, so a cut at the end of a run of lines
//!   opens the whole run. A line of fewer than [`NEIGHBOUR_WORDS`] words could
//!   stand there by chance, so its far side must be closed by a line too.
//!
//! Every other edge is open and the take is cut from a longer sentence, whatever
//! the words are. A pause closes nothing. Neither does a repeated start of the
//! line: "half of, half of the crowd left" reads like a false start, and "half
//! of half of the crowd left" is a quarter.
//!
//! An edge that waits for a line the search did not finish makes its own line
//! incomplete too.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::{
    numbers::{Phrase, phrases},
    words::{Stop, Token, joined},
};

const NONE: u32 = u32::MAX;
/// "Half" before "the crowd left" may be a line of the script or not.
const NEIGHBOUR_WORDS: usize = 3;
/// The most words of the rest of a sentence that are given on one side.
const LEFT_OUT_WORDS: usize = 12;

/// Stated bounds for one search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchLimits {
    /// The most word comparisons, over all lines together.
    pub comparisons: u64,
    /// The most takes kept, over all lines together.
    pub takes: usize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            comparisons: 50_000_000,
            takes: 100_000,
        }
    }
}

/// One complete reading of a script line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Take {
    /// Index of the recording in the order given to the search.
    pub recording: usize,
    /// Indices of the recognized words, without a gap.
    pub words: Range<usize>,
    /// A number in the take is unclear, or the take holds only part of it. The
    /// words are complete, the value is not certain.
    pub uncertain_number: bool,
    /// The sentence began before the take.
    pub cut_before: bool,
    /// The sentence goes on after the take.
    pub cut_after: bool,
}

impl Take {
    /// Nothing of the sentence is left out and every number is certain.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        !(self.uncertain_number || self.cut_before || self.cut_after)
    }
}

/// The rest of the sentence on one side of a cut take, up to 12 words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// Indices of the recognized words, next to the take.
    pub words: Range<usize>,
    /// The sentence goes on past these words.
    pub more: bool,
}

/// Every take of one line, in recording and time order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineTakes {
    pub takes: Vec<Take>,
    /// False when a limit stopped the search of this line, or of a line that may
    /// show that one of these takes is not cut. The line is then not missing.
    pub complete: bool,
}

/// Tokens as numbers, with the joined spellings that start at each token.
#[derive(Debug)]
pub(super) struct Stream {
    pub(super) tokens: Vec<Token>,
    pub(super) ids: Vec<u32>,
    pub(super) pairs: Vec<u32>,
    pub(super) triples: Vec<u32>,
    phrases: Vec<Phrase>,
    /// What stands before each token and at the end, and what follows there.
    before: Vec<Outside>,
    after: Vec<Outside>,
}

/// What stands on one side of a place, past any "um" or "uh".
#[derive(Debug, Clone, Copy)]
struct Outside {
    /// The recording or a sentence ends there.
    closed: bool,
    /// The place past the hesitations.
    past: usize,
}

/// The two sides of every place in these tokens. Nothing starts at the end or
/// ends at the start, so those two places are never asked for.
fn outsides(tokens: &[Token]) -> (Vec<Outside>, Vec<Outside>) {
    let place = |past: usize| Outside {
        closed: past == 0 || past == tokens.len() || tokens[past - 1].stop == Stop::Sentence,
        past,
    };
    let mut before: Vec<_> = (0..=tokens.len()).map(place).collect();
    let mut after = before.clone();
    for at in 1..=tokens.len() {
        if !before[at].closed && tokens[at - 1].is_filler() {
            before[at] = before[at - 1];
        }
    }
    for at in (0..tokens.len()).rev() {
        if !after[at].closed && tokens[at].is_filler() {
            after[at] = after[at + 1];
        }
    }
    (before, after)
}

impl Stream {
    fn new(tokens: Vec<Token>, ids: &mut HashMap<String, u32>) -> Self {
        let numbers = tokens
            .iter()
            .map(|token| {
                if let Some(id) = ids.get(&token.key) {
                    return *id;
                }
                let id = u32::try_from(ids.len()).expect("token counts are bounded");
                ids.insert(token.key.clone(), id);
                id
            })
            .collect();
        let (before, after) = outsides(&tokens);
        Self {
            phrases: phrases(&tokens),
            before,
            after,
            tokens,
            ids: numbers,
            pairs: Vec::new(),
            triples: Vec::new(),
        }
    }

    /// A line that waits for an answer has no tokens and is never searched.
    const fn is_read(&self) -> bool {
        !self.tokens.is_empty()
    }

    /// A joined spelling only matters when some other token is spelled so.
    fn join(&mut self, ids: &HashMap<String, u32>) {
        let find = |length: usize| {
            (0..self.tokens.len())
                .map(|at| {
                    self.tokens
                        .get(at..at + length)
                        .and_then(joined)
                        .and_then(|key| ids.get(&key).copied())
                        .unwrap_or(NONE)
                })
                .collect::<Vec<_>>()
        };
        (self.pairs, self.triples) = (find(2), find(3));
    }

    /// Whether these heard tokens hold the same whole numbers as this line, and
    /// every one of them is clear.
    fn same_numbers(&self, heard: &Self, tokens: &Range<usize>) -> bool {
        let first = heard
            .phrases
            .partition_point(|phrase| phrase.tokens.end <= tokens.start);
        let mut spoken = heard.phrases[first..]
            .iter()
            .take_while(|phrase| phrase.tokens.start < tokens.end);
        self.phrases.iter().all(|written| {
            spoken.next().is_some_and(|spoken| {
                tokens.start <= spoken.tokens.start
                    && spoken.tokens.end <= tokens.end
                    && spoken.value.is_some()
                    && spoken.value == written.value
            })
        }) && spoken.next().is_none()
    }

    /// The tokens of some whole words.
    pub(super) fn span(&self, words: &Range<usize>) -> Range<usize> {
        let first = self.tokens.partition_point(|t| t.words.start < words.start);
        first..self.tokens.partition_point(|t| t.words.end <= words.end)
    }

    /// The rest of the sentence before the token `at`, which starts a take.
    pub(super) fn left_out_before(&self, at: usize) -> LeftOut {
        let end = self.tokens[at].words.start;
        let mut from = at;
        while from > 0 && self.tokens[from - 1].stop < Stop::Sentence {
            from -= 1;
            if end - self.tokens[from].words.start > LEFT_OUT_WORDS {
                break;
            }
        }
        let start = self.tokens[from].words.start;
        let near = start.max(end.saturating_sub(LEFT_OUT_WORDS));
        LeftOut {
            words: near..end,
            more: near > start,
        }
    }

    /// The rest of the sentence from the token `at`, which follows a take.
    pub(super) fn left_out_after(&self, at: usize) -> LeftOut {
        let start = self.tokens[at - 1].words.end;
        let mut end = start;
        for token in &self.tokens[at..] {
            end = token.words.end;
            if token.stop == Stop::Sentence || end - start > LEFT_OUT_WORDS {
                break;
            }
        }
        let near = end.min(start + LEFT_OUT_WORDS);
        LeftOut {
            words: start..near,
            more: near < end,
        }
    }
}

/// A recording and a place in it, past any "um" or "uh". Two takes meet there
/// when nothing but those stands between them.
type Place = (usize, usize);

#[derive(Debug, Clone, Copy)]
enum Side {
    Before,
    After,
}

/// Script lines and recordings, ready to compare.
#[derive(Debug)]
pub(super) struct Index {
    pub(super) lines: Vec<Stream>,
    pub(super) recordings: Vec<Stream>,
    /// Where each token, or joined pair or triple, starts in each recording.
    starts: Vec<HashMap<u32, Vec<usize>>>,
}

impl Index {
    pub(super) fn new(lines: Vec<Vec<Token>>, recordings: Vec<Vec<Token>>) -> Self {
        let mut ids = HashMap::new();
        let mut encode = |streams: Vec<Vec<Token>>| {
            streams
                .into_iter()
                .map(|tokens| Stream::new(tokens, &mut ids))
                .collect::<Vec<_>>()
        };
        let (mut lines, mut recordings) = (encode(lines), encode(recordings));
        for stream in lines.iter_mut().chain(&mut recordings) {
            stream.join(&ids);
        }
        let starts = recordings
            .iter()
            .map(|heard| {
                let mut starts: HashMap<u32, Vec<usize>> = HashMap::new();
                for at in (0..heard.ids.len()).filter(|&at| heard.tokens[at].starts_word) {
                    for id in [heard.ids[at], heard.pairs[at], heard.triples[at]] {
                        if id != NONE {
                            starts.entry(id).or_default().push(at);
                        }
                    }
                }
                starts
            })
            .collect();
        Self {
            lines,
            recordings,
            starts,
        }
    }

    /// Search `wanted`, and then outwards from them only while the lines there
    /// can still close an edge. Only the wanted lines are returned.
    pub(super) fn search(
        &self,
        wanted: Range<usize>,
        limits: SearchLimits,
    ) -> (Vec<LineTakes>, u64) {
        let mut budget = Budget {
            comparisons: limits.comparisons,
            takes: limits.takes,
        };
        let mut found = vec![LineTakes::default(); self.lines.len()];
        for line in wanted.clone() {
            found[line] = self.search_line(&self.lines[line], &mut budget);
        }
        if !wanted.is_empty() {
            let first = self.search_on(wanted.start, Side::Before, &mut found, &mut budget);
            let last = self.search_on(wanted.end - 1, Side::After, &mut found, &mut budget);
            let mut unsure = self.close(first..wanted.end, Side::Before, &mut found);
            unsure.extend(self.close((wanted.start..=last).rev(), Side::After, &mut found));
            for line in unsure {
                found[line].complete = false;
            }
        }
        for (line, found) in found.iter_mut().enumerate() {
            if !wanted.contains(&line) {
                *found = LineTakes::default();
            }
        }
        (found, limits.comparisons - budget.comparisons)
    }

    /// The two ends of a take, seen from one side of it: its edge there, and the
    /// place where it meets a line on its other side.
    fn ends(&self, take: &Take, side: Side) -> (Outside, Place) {
        let heard = &self.recordings[take.recording];
        let tokens = heard.span(&take.words);
        let (edge, meets) = match side {
            Side::Before => (heard.before[tokens.start], heard.before[tokens.end]),
            Side::After => (heard.after[tokens.end], heard.after[tokens.start]),
        };
        (edge, (take.recording, meets.past))
    }

    /// Whether a take of this line proves that the script goes on there.
    fn is_long(&self, line: usize) -> bool {
        let words = self.lines[line].tokens.iter();
        let words = words.filter(|token| token.starts_word && !token.is_filler());
        words.count() >= NEIGHBOUR_WORDS
    }

    /// Search on from `line` while a take there waits for the next line. Returns
    /// the last line searched.
    fn search_on(
        &self,
        mut line: usize,
        side: Side,
        found: &mut [LineTakes],
        budget: &mut Budget,
    ) -> usize {
        // The places where lines further out can close something. A short line
        // passes on only what a line closes, so it waits at a sentence end too.
        let mut waiting: Option<HashSet<Place>> = None;
        loop {
            let long = self.is_long(line);
            let takes = found[line].takes.iter().filter_map(|take| {
                let (edge, meets) = self.ends(take, side);
                // Every take of the first line counts.
                let asked = (waiting.as_ref())
                    .is_none_or(|waiting| !take.uncertain_number && waiting.contains(&meets));
                (asked && !(long && edge.closed)).then_some((take.recording, edge.past))
            });
            let outer: HashSet<Place> = takes.collect();
            let next = match side {
                Side::Before => line.checked_sub(1),
                Side::After => Some(line + 1),
            };
            let next = next.filter(|&next| self.lines.get(next).is_some_and(Stream::is_read));
            let Some(next) = next.filter(|_| !outer.is_empty()) else {
                return line;
            };
            waiting = Some(outer);
            line = next;
            found[line] = self.search_line(&self.lines[line], budget);
        }
    }

    /// Takes start as cut on both sides. Clear this side where nothing of the
    /// sentence is left out, from the outermost line inwards. Returns the lines
    /// with an edge that a line the search did not finish could close.
    fn close(
        &self,
        lines: impl Iterator<Item = usize>,
        side: Side,
        found: &mut [LineTakes],
    ) -> Vec<usize> {
        let mut unsure = Vec::new();
        // Where the takes of the last line that close an edge, or may do so, end.
        let (mut closing, mut maybe) = (HashSet::new(), HashSet::new());
        let mut unfinished = false;
        for line in lines {
            let long = self.is_long(line);
            let (mut closing_next, mut maybe_next) = (HashSet::new(), HashSet::new());
            let LineTakes { takes, complete } = &mut found[line];
            let mut waits = false;
            for take in takes {
                let (edge, meets) = self.ends(take, side);
                let place = (take.recording, edge.past);
                let by_line = closing.contains(&place);
                // A line the search did not finish may still close it.
                let open = !by_line && (unfinished || maybe.contains(&place));
                let closed = edge.closed || by_line;
                match side {
                    Side::Before => take.cut_before = !closed,
                    Side::After => take.cut_after = !closed,
                }
                waits |= open && !closed;
                if take.uncertain_number {
                    continue;
                }
                if by_line || (long && closed) {
                    closing_next.insert(meets);
                } else if open {
                    maybe_next.insert(meets);
                }
            }
            if waits {
                unsure.push(line);
            }
            unfinished = !*complete && self.lines[line].is_read();
            (closing, maybe) = (closing_next, maybe_next);
        }
        unsure
    }

    fn search_line(&self, line: &Stream, budget: &mut Budget) -> LineTakes {
        let mut found = LineTakes::default();
        if line.ids.is_empty() {
            return found;
        }
        let mut seen = Seen::new(line.ids.len());
        for (recording, heard) in self.recordings.iter().enumerate() {
            let first = [line.ids[0], line.pairs[0], line.triples[0]];
            // Three sorted lists, read together. Only the starts tried cost time.
            let mut starts = first.map(|id| {
                self.starts[recording]
                    .get(&id)
                    .map_or(&[][..], Vec::as_slice)
            });
            while let Some(&start) = starts.iter().filter_map(|list| list.first()).min() {
                for list in &mut starts {
                    while list.first() == Some(&start) {
                        *list = &list[1..];
                    }
                }
                let Some(ends) = ends_from(line, heard, start, &mut seen, budget) else {
                    return found;
                };
                for end in ends {
                    if budget.takes == 0 {
                        return found;
                    }
                    budget.takes -= 1;
                    let (first, last) = (&heard.tokens[start], &heard.tokens[end - 1]);
                    found.takes.push(Take {
                        recording,
                        words: first.words.start..last.words.end,
                        uncertain_number: !line.same_numbers(heard, &(start..end)),
                        cut_before: true,
                        cut_after: true,
                    });
                }
            }
        }
        found.complete = true;
        found
    }
}

/// Which readings already wait at the next few tokens. Asking takes the same
/// short time however many wait, so the comparison limit bounds the real work.
struct Seen {
    width: usize,
    /// The last mark for each reading, for four tokens in turn.
    marks: Vec<u64>,
    /// Added to a token index, so marks from earlier starts never fit.
    base: u64,
    /// The highest mark so far.
    highest: u64,
}

impl Seen {
    fn new(line: usize) -> Self {
        let width = 2 * (line + 1);
        Self {
            width,
            marks: vec![0; width * 4],
            base: 0,
            highest: 0,
        }
    }

    /// Forget every reading. The next start can be in another recording, so the
    /// new marks begin above all old ones.
    fn clear(&mut self) {
        self.base = self.highest + 1;
    }

    /// Remember a reading that waits at token `at`. False when it was known.
    fn insert(&mut self, at: usize, reading: Reading) -> bool {
        let place = at % 4 * self.width + 2 * reading.said + usize::from(reading.skipped);
        let mark = self.base + at as u64;
        self.highest = self.highest.max(mark);
        std::mem::replace(&mut self.marks[place], mark) != mark
    }
}

struct Budget {
    comparisons: u64,
    takes: usize,
}

/// A partial reading: script tokens said so far, and whether the last heard
/// token was a skipped hesitation.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Reading {
    said: usize,
    skipped: bool,
}

/// Every token index a complete take starting at `start` can end on, or `None`
/// when the budget ran out.
fn ends_from(
    line: &Stream,
    heard: &Stream,
    start: usize,
    seen: &mut Seen,
    budget: &mut Budget,
) -> Option<Vec<usize>> {
    seen.clear();
    // Readings that have consumed everything before `at`, `at + 1` and so on.
    // A joined word looks at most three tokens ahead.
    let mut ahead: [Vec<Reading>; 4] = Default::default();
    ahead[0].push(Reading {
        said: 0,
        skipped: false,
    });
    let mut ends = Vec::new();
    let mut at = start;
    while ahead.iter().any(|readings| !readings.is_empty()) {
        let readings = std::mem::take(&mut ahead[0]);
        for reading in readings {
            budget.comparisons = budget.comparisons.checked_sub(1)?;
            if reading.said == line.ids.len() {
                if heard.tokens[at - 1].ends_word {
                    ends.push(at);
                }
                continue;
            }
            if at == heard.ids.len() {
                continue;
            }
            for (tokens, next) in steps(line, heard, at, reading).into_iter().flatten() {
                if seen.insert(at + tokens, next) {
                    ahead[tokens].push(next);
                }
            }
        }
        ahead.rotate_left(1);
        at += 1;
    }
    Some(ends)
}

/// The legal next steps: how many heard tokens each uses, and what follows.
fn steps(
    line: &Stream,
    heard: &Stream,
    at: usize,
    Reading { said, skipped }: Reading,
) -> [Option<(usize, Reading)>; 6] {
    let step = |allowed: bool, tokens: usize, words: usize| {
        allowed.then_some((
            tokens,
            Reading {
                said: said + words,
                skipped: words == 0,
            },
        ))
    };
    let (wanted, given) = (line.ids[said], heard.ids[at]);
    [
        step(wanted == given, 1, 1),
        step(heard.pairs[at] == wanted, 2, 1),
        step(heard.triples[at] == wanted, 3, 1),
        step(line.pairs[said] == given, 1, 2),
        step(line.triples[said] == given, 1, 3),
        step(said > 0 && !skipped && heard.tokens[at].is_filler(), 1, 0),
    ]
}
