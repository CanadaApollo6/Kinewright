//! Synthetic recordings with hand-written answers. The words are invented for
//! these tests. They are not from anyone's script or footage.
//!
//! Every answer lists the word positions of all takes of each line. The answers
//! were written from the text before the matcher first ran.

use super::*;

struct Case {
    name: &'static str,
    script: &'static str,
    recordings: &'static [&'static str],
    /// For each line: `(recording, first word, word after the last)`.
    takes: &'static [&'static [(usize, usize, usize)]],
}

const CASES: &[Case] = &[
    Case {
        name: "lines recorded out of order, across two recordings",
        script: "The garden opens at nine.\nBring a hat and water.\nWe close when it rains.",
        recordings: &[
            // 0..5 is line 3, 5..10 is line 1.
            "We close when it rains. The garden opens at nine.",
            // 0..5 is line 2, 5..10 is line 1 again.
            "Bring a hat and water. The garden opens at nine.",
        ],
        takes: &[&[(0, 5, 10), (1, 5, 10)], &[(1, 0, 5)], &[(0, 0, 5)]],
    },
    Case {
        name: "a false start, then the full take",
        script: "Every tree in this row was planted by hand.",
        recordings: &[
            // 0..5 stops early, 5..14 is complete.
            "Every tree in this row <30> Every tree in this row was planted by hand.",
        ],
        takes: &[&[(0, 5, 14)]],
    },
    Case {
        name: "two lines and two takes that share a phrase",
        script: "Turn left at the old mill.\nTurn left at the old bridge.",
        recordings: &[
            // mill 0..6, bridge 6..12, mill 12..18, a bare phrase 18..23.
            "Turn left at the old mill. Turn left at the old bridge. \
             Turn left at the old mill. Turn left at the old",
        ],
        takes: &[&[(0, 0, 6), (0, 12, 18)], &[(0, 6, 12)]],
    },
    Case {
        name: "a wrong number, then the right one spoken in words",
        script: "It grew 18% in one year.",
        recordings: &[
            // 0..7 says eighty, 7..14 says eighteen, 14..21 has the wrong unit.
            "It grew eighty percent in one year. It grew eighteen percent in one year. \
             It grew eighteen points in one year.",
        ],
        takes: &[&[(0, 7, 14)]],
    },
    Case {
        name: "a dropped not, and a contraction that keeps it",
        script: "You should not water it at noon.",
        recordings: &[
            // 0..6 has no "not", 6..12 says "shouldn't".
            "You should water it at noon. You shouldn't water it at noon.",
        ],
        takes: &[&[(0, 6, 12)]],
    },
    Case {
        name: "a long pause in the middle of one delivery",
        script: "Wait for the soil to dry before you dig.",
        recordings: &["So. Wait for the soil <66> to dry before you dig. Right."],
        takes: &[&[(0, 1, 10)]],
    },
    Case {
        name: "a line that was never spoken",
        script: "The pond freezes in winter.\nCall us before you visit.",
        recordings: &["The pond freezes in winter. Thanks for watching."],
        takes: &[&[(0, 0, 5)], &[]],
    },
    Case {
        name: "recognition joins one word and splits another",
        script: "The greenhouse is by the foot path.",
        recordings: &[
            // "green house" is 1..3 and "footpath" is 6.
            "The green house is by the footpath.",
        ],
        takes: &[&[(0, 0, 7)]],
    },
    Case {
        name: "lone hesitations between words, but not two in a row",
        script: "Start with the smallest pot.",
        recordings: &[
            // 1..7 has two lone fillers. 7..14 has a double filler.
            "Um, Start with um the smallest uh pot. Start with um uh the smallest pot.",
        ],
        takes: &[&[(0, 1, 8)]],
    },
    Case {
        name: "an authored hesitation is a required word",
        script: "And then, um, it fell over.",
        recordings: &[
            // 0..5 has no "um", 5..11 has it.
            "And then it fell over. And then um it fell over.",
        ],
        takes: &[&[(0, 5, 11)]],
    },
];

fn labelled(case: &Case) -> Vec<Vec<(usize, Range<usize>)>> {
    case.takes
        .iter()
        .map(|takes| takes.iter().map(|&(r, from, to)| (r, from..to)).collect())
        .collect()
}

#[test]
fn every_labelled_take_is_found_and_nothing_else() {
    for case in CASES {
        let script = plain(case.script);
        let transcripts: Vec<_> = (1..)
            .zip(case.recordings)
            .map(|(asset, text)| transcript(asset, text))
            .collect();
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        assert!(search.lines().iter().all(|line| line.complete));
        assert!(
            (search.lines().iter().flat_map(|line| &line.takes)).all(|take| !take.uncertain_number)
        );
        let found: Vec<_> = search.lines().iter().map(certain).collect();
        assert_eq!(found, labelled(case), "{}", case.name);
    }
}

fn explain(script: &str, heard: &str) -> Vec<(DifferenceKind, String, String, bool)> {
    let script = plain(script);
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    assert!(search.lines()[0].takes.is_empty());
    let mut budget = NEAR_MISS_BUDGET;
    let attempts = search.near_misses(0, &mut budget).unwrap();
    attempts.first().map_or_else(Vec::new, |attempt| {
        let differences = attempt.differences.iter();
        differences
            .map(|d| {
                (
                    d.kind,
                    d.script.clone(),
                    d.heard.clone(),
                    d.critical.is_some(),
                )
            })
            .collect()
    })
}

#[test]
fn a_line_without_a_take_is_explained_word_by_word() {
    use DifferenceKind::{Added, Different, Missing};
    let one = |kind, script: &str, heard: &str, critical| {
        vec![(kind, script.to_owned(), heard.to_owned(), critical)]
    };
    assert_eq!(
        explain(
            "It grew 18% in one year.",
            "It grew eighty percent in one year."
        ),
        one(Different, "18%", "eighty percent", true)
    );
    assert_eq!(
        explain("You should not water it.", "You should water it."),
        one(Missing, "not", "", true)
    );
    assert_eq!(
        explain("You shouldn't water it.", "You should water it."),
        one(Missing, "not", "", true)
    );
    assert_eq!(
        explain(
            "Every tree in this row was planted by hand.",
            "Every tree in this row"
        ),
        one(Missing, "was planted by hand.", "", false)
    );
    assert_eq!(
        explain("Ask Dana about the seeds.", "Ask Dana about all the seeds."),
        one(Added, "", "all", false)
    );
    assert_eq!(
        explain("Ask Dana about the seeds.", "Ask Diana about the seeds."),
        one(Different, "Dana", "Diana", false)
    );
    // The next sentence does not lend its first word to a line that stops early.
    assert_eq!(
        explain("Rake the whole path.", "Rake the whole. Then rest."),
        one(Missing, "path.", "", false)
    );
    // The joined word is not reported as a difference.
    assert_eq!(
        explain(
            "The greenhouse door is green.",
            "The green house door is blue."
        ),
        one(Different, "green.", "blue.", false)
    );
    assert!(explain("Call us before you visit.", "The pond freezes.").is_empty());
}

#[test]
fn equally_close_attempts_keep_three_word_joins_in_recording_order() {
    let script = plain("Newfoundland is cold.");
    let transcripts = [
        transcript(1, "All right. New found land is warm."),
        transcript(2, "New found land is wet."),
    ];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let states_per_cell = 3;
    let script_positions = script.lines[0].text.split_whitespace().count() + 1;
    let scan_rows = transcripts.iter().map(|t| t.words.len() + 1).sum::<usize>();
    let expected = [(0, 2..7), (1, 0..5)];
    let trace_rows = expected
        .iter()
        .map(|(_, words)| words.len() + 1)
        .sum::<usize>();
    let mut budget = (states_per_cell * script_positions * (scan_rows + trace_rows)) as u64;
    let attempts = search.near_misses(0, &mut budget).unwrap();
    let spans: Vec<_> = attempts
        .into_iter()
        .map(|attempt| (attempt.recording, attempt.words))
        .collect();
    assert_eq!(spans, expected);
    assert_eq!(budget, 0);
}

#[test]
fn a_search_that_hits_a_limit_never_calls_a_line_missing() {
    let script = plain("First things first.\nThe very last words.");
    let transcripts = [transcript(1, "First things first. The very last words.")];
    let search = |limits| {
        let found = TakeSearch::new(&script, recordings(&transcripts), limits).unwrap();
        found.lines().to_vec()
    };
    let full = search(SearchLimits::default());
    assert!(
        full.iter()
            .all(|line| line.complete && line.takes.len() == 1)
    );

    let few = search(SearchLimits {
        comparisons: 7,
        ..SearchLimits::default()
    });
    assert!(few[0].complete);
    assert_eq!((few[1].complete, few[1].takes.len()), (false, 0));

    let one_take = search(SearchLimits {
        takes: 1,
        ..SearchLimits::default()
    });
    assert!(one_take[0].complete);
    assert_eq!((one_take[1].complete, one_take[1].takes.len()), (false, 0));
}

#[test]
fn a_number_that_may_be_part_of_a_longer_one_is_kept_apart() {
    let script = plain("We picked eighteen.\nTwelve of them were ripe.");
    let uncertain = |heard: &str| {
        let transcripts = [transcript(1, heard)];
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        let takes = search.lines().iter().flat_map(|line| &line.takes);
        takes.map(|take| take.uncertain_number).collect::<Vec<_>>()
    };
    // A sentence end separates the two numbers. Without it, "eighteen twelve"
    // could be one phrase.
    assert_eq!(
        uncertain("We picked eighteen. Twelve of them were ripe."),
        [false, false]
    );
    assert_eq!(
        uncertain("We picked eighteen twelve of them were ripe."),
        [true, true]
    );
    assert!(uncertain("We picked eighteen point five.").is_empty());
    assert_eq!(uncertain("Minus twelve of them were ripe."), [true]);
}

#[test]
fn facts_are_measured_from_the_words_of_the_take() {
    let script = plain("Wait for the soil to dry.");
    // Words start at 10, 20, 30 and so on, and the pause adds 66 frames.
    let transcripts = [transcript(1, "So wait for um the soil <66> to dry now")];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let take = &search.lines()[0].takes[0];
    assert_eq!(take.words, 1..8);
    let facts = search.facts(0, take);
    assert_eq!(facts.words, TimeCode(20)..TimeCode(154));
    // 100 ms is three frames, but the neighbouring words are two frames away.
    assert_eq!(facts.cut, TimeCode(18)..TimeCode(156));
    assert_eq!(facts.longest_pause, Some((TimeCode(68), 5)));
    assert_eq!(facts.added_fillers, 1);
    assert!(!facts.uncertain_timing);

    let mut overlapping = transcripts;
    overlapping[0].words[0].source_end = TimeCode(23);
    let search =
        TakeSearch::new(&script, recordings(&overlapping), SearchLimits::default()).unwrap();
    assert!(
        search
            .facts(0, &search.lines()[0].takes[0])
            .uncertain_timing
    );
}
