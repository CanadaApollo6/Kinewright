//! The complete exact search.
//!
//! A take is an unbroken run of recognized words that says every script word
//! in order. Only a lone "um" or "uh" between two script words may be extra.
//! The search tries every word a take could start on, keeps every way of
//! reading on from there, and stops only at the end of the recording or at a
//! stated limit. A line it did not finish is reported as incomplete.

use std::{collections::HashMap, ops::Range};

use super::{
    edges::OpenEdges,
    numbers::{Phrase, phrases},
    words::{Token, joined},
};

const NONE: u32 = u32::MAX;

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
    /// A number in the take is unclear, or the take holds only part of a longer
    /// amount. The words are complete, the value is not certain.
    pub uncertain_number: bool,
}

/// Every take of one line, in recording and time order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineTakes {
    pub takes: Vec<Take>,
    /// False when a limit stopped the search. The line is then not missing.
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
    open: OpenEdges,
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
        Self {
            phrases: phrases(&tokens),
            open: OpenEdges::new(&tokens),
            tokens,
            ids: numbers,
            pairs: Vec::new(),
            triples: Vec::new(),
        }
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

    /// Whether these heard tokens hold the same whole numbers as this line, every
    /// one of them is clear, and no amount runs on past them.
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
            && !heard.open.starts[tokens.start]
            && !heard.open.ends[tokens.end]
    }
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

    pub(super) fn search(&self, limits: SearchLimits) -> (Vec<LineTakes>, u64) {
        let mut budget = Budget {
            comparisons: limits.comparisons,
            takes: limits.takes,
        };
        let lines = self
            .lines
            .iter()
            .map(|line| self.search_line(line, &mut budget))
            .collect();
        (lines, limits.comparisons - budget.comparisons)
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
