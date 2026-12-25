//! Explaining why a line has no complete take.
//!
//! This comparison tolerates errors, so its results are explanations only and
//! have a type of their own. Nothing here can become a take.

use std::ops::Range;

use super::{
    search::Stream,
    words::{Stop, Token},
};

/// The longest script line, in tokens, that is explained.
const MAX_LINE_TOKENS: usize = 512;
const MAX_ATTEMPTS: usize = 3;
/// The most candidates examined for one line, nearest first.
const MAX_CANDIDATES: usize = 64;
/// Cheaper than one missing word, so a wrong last word is shown as wrong.
const DIFFERENT: u32 = 5;
/// Extra cost of comparing with a word from another sentence. A line that stops
/// early is then missing its last word instead of borrowing the next one.
const OTHER_SENTENCE: u32 = 2;
const GAP: u32 = 5;
const GAP_WORD: u32 = 1;
const FAR: u32 = u32::MAX / 2;

/// The nearest incomplete attempt at a line. It is never a take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearMiss {
    pub recording: usize,
    /// Indices of the recognized words in this attempt.
    pub words: Range<usize>,
    pub differences: Vec<Difference>,
}

/// One place where an attempt departs from the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub kind: DifferenceKind,
    /// Script words, empty when words were added.
    pub script: String,
    /// Recognized words, empty when words are missing.
    pub heard: String,
    /// The difference changes a number or drops or adds a negation.
    pub critical: Option<CriticalWord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DifferenceKind {
    Missing,
    Added,
    Different,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CriticalWord {
    Number,
    Negation,
}

#[derive(Clone, Copy)]
struct Cell {
    cost: u32,
    /// The heard token this path starts on.
    start: usize,
}

const UNREACHED: Cell = Cell {
    cost: FAR,
    start: 0,
};

impl Cell {
    const fn plus(self, cost: u32) -> Self {
        Self {
            cost: self.cost + cost,
            start: self.start,
        }
    }

    /// The cheaper path, and on a tie the shorter one.
    fn better(self, other: Self) -> Self {
        if (other.cost, std::cmp::Reverse(other.start)) < (self.cost, std::cmp::Reverse(self.start))
        {
            other
        } else {
            self
        }
    }
}

/// The three ways a path can arrive: on a compared word, after leaving out
/// script words, or after extra heard words.
#[derive(Clone)]
struct Row {
    paired: Vec<Cell>,
    missing: Vec<Cell>,
    added: Vec<Cell>,
}

impl Row {
    fn best(&self, said: usize) -> Cell {
        self.paired[said]
            .better(self.missing[said])
            .better(self.added[said])
    }
}

/// Find the closest attempts in every recording. Returns `None` when the
/// comparison budget cannot cover the whole search.
pub(super) fn nearest(
    line: &Stream,
    recordings: &[Stream],
    script_words: &[&str],
    heard_words: &dyn Fn(usize, Range<usize>) -> String,
    budget: &mut u64,
) -> Option<Vec<NearMiss>> {
    let length = line.ids.len();
    let cells: u64 = recordings
        .iter()
        .map(|heard| (heard.ids.len() as u64 + 1) * (length as u64 + 1) * 3)
        .sum();
    if length > MAX_LINE_TOKENS || cells > *budget {
        return None;
    }
    *budget -= cells;
    // Leaving out the whole line costs this much, so nothing dearer is near.
    let nothing = GAP + GAP_WORD * u32::try_from(length).unwrap_or(FAR);
    let mut ends = Vec::new();
    for (recording, heard) in recordings.iter().enumerate() {
        let mut rows: Vec<Row> = Vec::new();
        for at in 0..=heard.ids.len() {
            let row = next_row(line, heard, at, &rows);
            let cell = row.best(length);
            if cell.cost > 0 && cell.cost < nothing {
                ends.push((cell.cost, at - cell.start, recording, cell.start..at));
            }
            if rows.len() == 3 {
                rows.remove(0);
            }
            rows.push(row);
        }
    }
    ends.sort_by_key(|(cost, length, recording, range)| (*cost, *length, *recording, range.start));
    let mut found: Vec<(usize, Range<usize>)> = Vec::new();
    let mut attempts = Vec::new();
    for (_, _, recording, range) in ends {
        if attempts.len() == MAX_ATTEMPTS || found.len() == MAX_CANDIDATES {
            break;
        }
        if found.iter().any(|(other, taken)| {
            *other == recording && taken.start < range.end && range.start < taken.end
        }) {
            continue;
        }
        found.push((recording, range.clone()));
        let heard = &recordings[recording];
        *budget = budget.checked_sub((range.len() as u64 + 1) * (length as u64 + 1) * 3)?;
        let moves = trace(line, heard, range.clone());
        if !close_enough(&moves, length) {
            continue;
        }
        let tokens = &heard.tokens[range];
        attempts.push(NearMiss {
            recording,
            words: tokens.first()?.words.start..tokens.last()?.words.end,
            differences: differences(line, heard, &moves, script_words, &|words| {
                heard_words(recording, words)
            }),
        });
    }
    Some(attempts)
}

/// One row of the comparison: every script position after `at` heard tokens.
/// `rows` holds up to three rows before it, the newest last.
fn next_row(line: &Stream, heard: &Stream, at: usize, rows: &[Row]) -> Row {
    let length = line.ids.len();
    let mut row = Row {
        paired: vec![UNREACHED; length + 1],
        missing: vec![UNREACHED; length + 1],
        added: vec![UNREACHED; length + 1],
    };
    let back = |tokens: usize| rows.len().checked_sub(tokens).map(|index| &rows[index]);
    // An attempt may start anywhere at no cost.
    row.paired[0] = Cell { cost: 0, start: at };
    for said in 0..=length {
        if said > 0 {
            let mut paired = UNREACHED;
            for (tokens, words, cost) in pairings(line, heard, at, said) {
                if let Some(earlier) = back(tokens) {
                    paired = paired.better(earlier.best(said - words).plus(cost));
                }
            }
            row.paired[said] = paired;
        }
        if said > 0
            && let Some(before) = back(1)
        {
            let word = if heard.tokens[at - 1].is_filler() {
                GAP_WORD
            } else {
                GAP + GAP_WORD
            };
            row.added[said] = before
                .best(said)
                .plus(word)
                .better(before.added[said].plus(GAP_WORD));
        }
        if said > 0 {
            row.missing[said] = row
                .best(said - 1)
                .plus(GAP + GAP_WORD)
                .better(row.missing[said - 1].plus(GAP_WORD));
        }
    }
    row
}

/// Ways to pair words that end at heard token `at` and script token `said`:
/// heard tokens used, script tokens used and the cost.
fn pairings(
    line: &Stream,
    heard: &Stream,
    at: usize,
    said: usize,
) -> impl Iterator<Item = (usize, usize, u32)> {
    let script = |words: usize| said.checked_sub(words);
    let sound = |tokens: usize| at.checked_sub(tokens);
    let same = |left: Option<&u32>, right: Option<&u32>| left.is_some() && left == right;
    let joined = [
        (
            2,
            1,
            sound(2).map(|s| &heard.pairs[s]),
            script(1).map(|w| &line.ids[w]),
        ),
        (
            3,
            1,
            sound(3).map(|s| &heard.triples[s]),
            script(1).map(|w| &line.ids[w]),
        ),
        (
            1,
            2,
            sound(1).map(|s| &heard.ids[s]),
            script(2).map(|w| &line.pairs[w]),
        ),
        (
            1,
            3,
            sound(1).map(|s| &heard.ids[s]),
            script(3).map(|w| &line.triples[w]),
        ),
    ]
    .map(|(tokens, words, left, right)| same(left, right).then_some((tokens, words, 0)));
    let single = sound(1).zip(script(1)).map(|(token, word)| {
        let equal = heard.ids[token] == line.ids[word];
        let ends = |token: usize| heard.tokens[token].stop >= Stop::MaybeSentence;
        let other_sentence =
            (word > 0 && token > 0 && ends(token - 1)) || (said < line.ids.len() && ends(token));
        let cost = match (equal, other_sentence) {
            (true, _) => 0,
            (false, false) => DIFFERENT,
            (false, true) => DIFFERENT + OTHER_SENTENCE,
        };
        (1, 1, cost)
    });
    std::iter::once(single).chain(joined).flatten()
}

/// One step of an explained attempt, as ranges of script and heard tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Move {
    same: bool,
    script: Range<usize>,
    heard: Range<usize>,
}

/// Recover the path that `next_row` scored for this range.
fn trace(line: &Stream, heard: &Stream, range: Range<usize>) -> Vec<Move> {
    let mut rows: Vec<Row> = Vec::with_capacity(range.len() + 1);
    for at in range.start..=range.end {
        let mut row = next_row(line, heard, at, &rows);
        if at > range.start {
            // Only the start of the range is free here.
            row.paired[0] = UNREACHED;
        }
        rows.push(row);
    }
    let (mut at, mut said) = (range.end, line.ids.len());
    let mut moves = Vec::new();
    let row = |at: usize| &rows[at - range.start];
    let mut state = arrival(row(at), said);
    while at > range.start || said > 0 {
        let here = row(at);
        match state {
            Arrival::Missing => {
                moves.push(Move {
                    same: false,
                    script: said - 1..said,
                    heard: at..at,
                });
                let extends = here.missing[said].cost == here.missing[said - 1].cost + GAP_WORD;
                said -= 1;
                state = if extends {
                    Arrival::Missing
                } else {
                    arrival(here, said)
                };
            }
            Arrival::Added => {
                moves.push(Move {
                    same: false,
                    script: said..said,
                    heard: at - 1..at,
                });
                let extends = here.added[said].cost == row(at - 1).added[said].cost + GAP_WORD;
                at -= 1;
                state = if extends {
                    Arrival::Added
                } else {
                    arrival(row(at), said)
                };
            }
            Arrival::Paired => {
                let step = pairings(line, heard, at, said).find(|(tokens, words, cost)| {
                    at - tokens >= range.start
                        && row(at - tokens).best(said - words).cost + cost == here.paired[said].cost
                });
                let Some((tokens, words, cost)) = step else {
                    break;
                };
                moves.push(Move {
                    same: cost == 0,
                    script: said - words..said,
                    heard: at - tokens..at,
                });
                at -= tokens;
                said -= words;
                state = arrival(row(at), said);
            }
        }
    }
    moves.reverse();
    moves
}

#[derive(Clone, Copy)]
enum Arrival {
    Paired,
    Missing,
    Added,
}

fn arrival(row: &Row, said: usize) -> Arrival {
    let best = row.best(said).cost;
    if row.paired[said].cost == best {
        Arrival::Paired
    } else if row.missing[said].cost == best {
        Arrival::Missing
    } else {
        Arrival::Added
    }
}

/// Half of the line, or four words in a row, makes an attempt worth showing.
fn close_enough(moves: &[Move], length: usize) -> bool {
    let (mut same, mut run, mut longest) = (0, 0, 0);
    for step in moves {
        if step.same {
            same += step.script.len();
            run += step.script.len();
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    same * 2 >= length || longest >= 4
}

fn differences(
    line: &Stream,
    heard: &Stream,
    moves: &[Move],
    script_words: &[&str],
    heard_words: &dyn Fn(Range<usize>) -> String,
) -> Vec<Difference> {
    moves
        .chunk_by(|left, right| !left.same && !right.same)
        .filter(|steps| !steps[0].same)
        .map(|steps| {
            let (first, last) = (&steps[0], &steps[steps.len() - 1]);
            let script = &line.tokens[first.script.start..last.script.end];
            let sound = &heard.tokens[first.heard.start..last.heard.end];
            let kind = match (script.is_empty(), sound.is_empty()) {
                (_, true) => DifferenceKind::Missing,
                (true, false) => DifferenceKind::Added,
                (false, false) => DifferenceKind::Different,
            };
            Difference {
                kind,
                script: spelling(script, &|words| script_words[words].join(" ")),
                heard: spelling(sound, heard_words),
                critical: critical(script, sound),
            }
        })
        .collect()
}

/// The words as written, or the tokens when they are only part of a word.
fn spelling(tokens: &[Token], words: &dyn Fn(Range<usize>) -> String) -> String {
    let (Some(first), Some(last)) = (tokens.first(), tokens.last()) else {
        return String::new();
    };
    if first.starts_word && last.ends_word {
        words(first.words.start..last.words.end)
    } else {
        let keys: Vec<_> = tokens.iter().map(|token| token.key.as_str()).collect();
        keys.join(" ")
    }
}

fn critical(script: &[Token], heard: &[Token]) -> Option<CriticalWord> {
    let keys = |tokens: &[Token], pick: fn(&Token) -> bool| -> Vec<String> {
        let picked = tokens.iter().filter(|token| pick(token));
        picked.map(|token| token.key.clone()).collect()
    };
    if keys(script, Token::is_number) != keys(heard, Token::is_number) {
        Some(CriticalWord::Number)
    } else if keys(script, Token::is_negation) != keys(heard, Token::is_negation) {
        Some(CriticalWord::Negation)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::script_takes::{search::Index, words::tokens};

    const WORDS: [&str; 7] = ["red", "blue", "green", "um", "touch", "down", "touchdown"];

    fn cost(heard: &Stream, moves: &[Move]) -> u32 {
        let kind = |step: &Move| (step.same, step.script.is_empty(), step.heard.is_empty());
        moves
            .chunk_by(|left, right| kind(left) == kind(right))
            .map(|run| {
                let more = GAP_WORD * u32::try_from(run.len() - 1).unwrap();
                match kind(&run[0]) {
                    (true, ..) => 0,
                    (_, true, _) if heard.tokens[run[0].heard.start].is_filler() => GAP_WORD + more,
                    (_, true, _) | (.., true) => GAP + GAP_WORD + more,
                    _ => DIFFERENT * u32::try_from(run.len()).unwrap(),
                }
            })
            .sum()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        /// An explained attempt covers its whole range and the whole line, and
        /// costs what the search said. `trace` keeps a free start on each row
        /// while it works that row out, so this shows that no path uses it.
        #[test]
        fn a_traced_attempt_is_the_one_that_was_scored(
            line in prop::collection::vec(0..WORDS.len(), 1..7),
            spoken in prop::collection::vec(0..WORDS.len(), 1..16),
        ) {
            let read = |words: &[usize]| tokens(words.iter().map(|&word| WORDS[word]));
            let index = Index::new(vec![read(&line)], vec![read(&spoken)]);
            let (line, heard) = (&index.lines[0], &index.recordings[0]);
            let length = line.ids.len();
            let mut rows = Vec::new();
            for at in 0..=heard.ids.len() {
                let row = next_row(line, heard, at, &rows[rows.len().saturating_sub(3)..]);
                let cell = row.best(length);
                rows.push(row);
                if cell.cost >= GAP + GAP_WORD * u32::try_from(length).unwrap() {
                    continue;
                }
                let moves = trace(line, heard, cell.start..at);
                let (mut said, mut sound) = (0, cell.start);
                for step in &moves {
                    prop_assert_eq!((step.script.start, step.heard.start), (said, sound));
                    (said, sound) = (step.script.end, step.heard.end);
                }
                prop_assert_eq!((said, sound), (length, at));
                prop_assert_eq!(cost(heard, &moves), cell.cost, "{:?}", moves);
            }
        }
    }
}
