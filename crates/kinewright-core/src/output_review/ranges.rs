//! Which stretches of an export a check looked at, in words for a person.
use serde::{Deserialize, Serialize};

use super::ReviewRowResult;
use crate::ClipId;

/// How many ranges one check keeps.
pub const MAX_REVIEWED_RANGES: usize = 128;
/// How long the name and the reason of a range may be, in bytes.
pub const MAX_REVIEWED_RANGE_TEXT: usize = 160;

/// One stretch of the export and what a check has to say about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedRange {
    pub start_micros: u64,
    pub end_micros: u64,
    /// `Pass` was checked and is right, `Failed` was checked and is wrong,
    /// `Unknown` could not be checked and blocks the row, and `Unrun` was left
    /// to another check.
    pub result: ReviewRowResult,
    /// What was looked at, by the name it has in the project.
    pub what: String,
    /// The clip on the main timeline first, then one for each shot around the
    /// layer, then the layer. Empty when the range is about no one clip.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ClipId>,
    /// What is wrong or in the way. Empty when it passed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

impl ReviewedRange {
    /// Whether the range keeps its row from passing.
    #[must_use]
    pub const fn blocks(&self) -> bool {
        matches!(
            self.result,
            ReviewRowResult::Failed | ReviewRowResult::Unknown
        )
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.start_micros < self.end_micros
            && !self.what.trim().is_empty()
            && self.what.len() <= MAX_REVIEWED_RANGE_TEXT
            && self.reason.len() <= MAX_REVIEWED_RANGE_TEXT
            && (self.result == ReviewRowResult::Pass) == self.reason.is_empty()
            && self.clips.len() <= crate::COMPOSITE_DEPTH_MAX + 2
    }

    /// Put ranges in time order and within the limit. What does not fit is
    /// what passed first, and one last range says how much was left out.
    #[must_use]
    pub fn listed(mut ranges: Vec<Self>) -> Vec<Self> {
        if ranges.len() > MAX_REVIEWED_RANGES {
            ranges.sort_by_key(|range| !range.blocks());
            let rest = ranges.split_off(MAX_REVIEWED_RANGES - 1);
            let worst = (rest.iter().map(|range| range.result))
                .find(|result| *result != ReviewRowResult::Pass);
            ranges.push(Self {
                start_micros: rest.iter().map(|it| it.start_micros).min().unwrap_or(0),
                end_micros: rest.iter().map(|it| it.end_micros).max().unwrap_or(0),
                result: worst.unwrap_or(ReviewRowResult::Pass),
                what: format!("{} more", rest.len()),
                clips: Vec::new(),
                reason: worst.map_or_else(String::new, |_| "too many to list".into()),
            });
        }
        ranges.sort_by_key(|range| (range.start_micros, range.end_micros));
        ranges
    }
}

/// `text` on one line and within the limit, cut with an ellipsis.
#[must_use]
pub fn reviewed_range_text(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.len() <= limit {
        return line;
    }
    let mut cut = String::new();
    for character in line.chars() {
        if cut.len() + character.len_utf8() + '…'.len_utf8() > limit {
            break;
        }
        cut.push(character);
    }
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(at: u64, result: ReviewRowResult) -> ReviewedRange {
        ReviewedRange {
            start_micros: at,
            end_micros: at + 1,
            result,
            what: "Title".into(),
            clips: vec![ClipId(at)],
            reason: if result == ReviewRowResult::Pass {
                String::new()
            } else {
                "it is missing".into()
            },
        }
    }

    #[test]
    fn a_long_list_keeps_its_problems_and_says_what_it_left_out() {
        let mut ranges: Vec<_> = (0..200)
            .map(|at| range(at, ReviewRowResult::Pass))
            .collect();
        ranges.push(range(500, ReviewRowResult::Failed));
        let listed = ReviewedRange::listed(ranges);
        assert_eq!(listed.len(), MAX_REVIEWED_RANGES);
        assert!(listed.iter().all(ReviewedRange::is_valid));
        assert!(listed.iter().any(|it| it.clips == [ClipId(500)]));
        assert!(listed.iter().any(|it| it.what == "74 more"));
    }

    #[test]
    fn names_are_cut_between_characters() {
        assert_eq!(reviewed_range_text("one\n two", 20), "one two");
        let cut = reviewed_range_text(&"é".repeat(50), 20);
        assert!(cut.len() <= 20 && cut.ends_with('…'));
    }
}
