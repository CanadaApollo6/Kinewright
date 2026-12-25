//! Takes cut out of a longer sentence. Words left out beside a take can change
//! what it says, so such a take is never a clean one, whatever the words are.

use super::*;

/// The first take of the one-line script `line`, and the words left out.
fn first_take(line: &str, heard: &str) -> (Take, [Option<String>; 2]) {
    let script = plain(line);
    assert_eq!(script.lines.len(), 1, "{line}");
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let found = &search.lines()[0];
    assert_eq!(found.takes.len(), 1, "{line} / {heard}");
    let facts = search.facts(0, &found.takes[0]);
    let text = |left: Option<LeftOut>| left.map(|left| search.heard(0, left.words));
    (
        found.takes[0].clone(),
        [text(facts.left_out_before), text(facts.left_out_after)],
    )
}

/// Every sentence of the review rounds: a line, the recording, and the words
/// left out before and after it. In the first group they change an amount, and
/// in the second they do not. The answer is the same.
const REVIEWED: [(&str, &str, &str, &str); 39] = [
    (
        "$1 million is enough.",
        "A quarter of a million dollars is enough.",
        "A quarter of",
        "",
    ),
    (
        "A dozen eggs are left.",
        "Half of a dozen eggs are left.",
        "Half of",
        "",
    ),
    ("A second later.", "Half a second later.", "Half", ""),
    ("A dollar more.", "Half a dollar more.", "Half", ""),
    ("A percent higher.", "Half a percent higher.", "Half", ""),
    (
        "50 cents.",
        "It cost a dollar and 50 cents.",
        "It cost a dollar and",
        "",
    ),
    (
        "50 cents.",
        "It cost a dollar 50 cents.",
        "It cost a dollar",
        "",
    ),
    (
        "50 cents was left.",
        "The dollar and 50 cents was left.",
        "The dollar and",
        "",
    ),
    (
        "It runs every hour.",
        "It runs every hour and 30 minutes.",
        "",
        "and 30 minutes.",
    ),
    (
        "I watched the first minute.",
        "I watched the first minute and 30 seconds.",
        "",
        "and 30 seconds.",
    ),
    (
        "The crowd left.",
        "That's all. Half the crowd left.",
        "Half",
        "",
    ),
    (
        "The price is too much.",
        "Remember that. Twice the price is too much.",
        "Twice",
        "",
    ),
    ("My friends left.", "Half my friends left.", "Half", ""),
    (
        "My friends left.",
        "A couple of my friends left.",
        "A couple of",
        "",
    ),
    (
        "My coffee is gone.",
        "Two cups of my coffee is gone.",
        "Two cups of",
        "",
    ),
    (
        "That price is too high.",
        "Five times that price is too high.",
        "Five times",
        "",
    ),
    ("The crowd left.", "Half um the crowd left.", "Half um", ""),
    (
        "The players left.",
        "None of the players left.",
        "None of",
        "",
    ),
    (
        "We ran a lap.",
        "We ran a lap and a third.",
        "",
        "and a third.",
    ),
    (
        "A third is enough.",
        "A loaf and a third is enough.",
        "A loaf and",
        "",
    ),
    (
        "We ate two apples.",
        "We ate two apples and three quarters.",
        "",
        "and three quarters.",
    ),
    (
        "We ate two apples.",
        "We ate two apples and 1/2.",
        "",
        "and 1/2.",
    ),
    ("It was 5 degrees.", "It was 5 degrees below.", "", "below."),
    (
        "It costs a dollar.",
        "It costs a dollar and up.",
        "",
        "and up.",
    ),
    (
        "It took two hours.",
        "It took two hours longer.",
        "",
        "longer.",
    ),
    (
        "Six works.",
        "Quarter after six works.",
        "Quarter after",
        "",
    ),
    ("Six works.", "Ten before six works.", "Ten before", ""),
    (
        "50 people came.",
        "All except 50 people came.",
        "All except",
        "",
    ),
    (
        "50 years later.",
        "Two centuries and 50 years later.",
        "Two centuries and",
        "",
    ),
    (
        "15 frames.",
        "It took 30 secs and 15 frames.",
        "It took 30 secs and",
        "",
    ),
    // Nothing is lost here, and the tool can not know that.
    (
        "A new rule passed.",
        "In 2024, a new rule passed.",
        "In 2024,",
        "",
    ),
    (
        "He paid $50.",
        "He paid $50 to a friend.",
        "",
        "to a friend.",
    ),
    (
        "We waited 20 minutes.",
        "We waited 20 minutes and a bus arrived.",
        "",
        "and a bus arrived.",
    ),
    (
        "A dog barked.",
        "In my yard a dog barked.",
        "In my yard",
        "",
    ),
    (
        "50 people left.",
        "He spoke, but 50 people left.",
        "He spoke, but",
        "",
    ),
    (
        "We won 24-17.",
        "We won 24-17 but the first two drives stalled.",
        "",
        "but the first two drives stalled.",
    ),
    (
        "We won ten.",
        "We won ten and in 2019 we lost.",
        "",
        "and in 2019 we lost.",
    ),
    ("He can.", "He can not go.", "", "not go."),
    (
        "You should not skip it.",
        "I doubt that you should not skip it at all.",
        "I doubt that",
        "at all.",
    ),
];

fn capital(text: &str) -> String {
    let mut characters = text.chars();
    let first = characters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(characters).collect()
}

#[test]
fn every_reviewed_cut_is_named_and_a_sentence_end_makes_the_same_line_clean() {
    for (line, heard, before, after) in REVIEWED {
        let (take, left_out) = first_take(line, heard);
        assert!(!take.is_clean(), "{line} / {heard}");
        let some = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
        assert_eq!(left_out, [some(before), some(after)], "{line} / {heard}");
        assert_eq!(
            (take.cut_before, take.cut_after),
            (!before.is_empty(), !after.is_empty())
        );

        let said = heard.split_whitespace().skip(take.words.start);
        let said: Vec<_> = said.take(take.words.len()).collect();
        let sentence = |text: &str| match text.trim_end_matches([',', '.']) {
            "" => String::new(),
            text => format!("{}. ", capital(text)),
        };
        let apart = [before, &said.join(" "), after].map(sentence).concat();
        let (take, left_out) = first_take(line, &apart);
        assert!(take.is_clean(), "{line} / {apart}");
        assert_eq!(left_out, [None, None], "{line} / {apart}");
    }
}

const LINE: &str = "The crowd left.";
const FIVE: &str = "5 people left.";
/// A line, and a recording in which its take is whole.
const CLOSED: [(&str, &str); 26] = [
    (LINE, "The crowd left"),
    (LINE, "Um, the crowd left, uh"),
    (LINE, "Done. The crowd left. Then it rained."),
    (LINE, "Done! The crowd left! Then it rained."),
    (LINE, "Done? The crowd left? Then it rained."),
    (LINE, "Done. Um, uh, the crowd left, um. Then it rained."),
    (LINE, "Done. \"The crowd left. (Then it rained.)"),
    (LINE, "We won 24-17. The crowd left. 5 came back."),
    (LINE, "That was in 1999. The crowd left."),
    (LINE, "It rose 18%. The crowd left."),
    (LINE, "Go to example.com. The crowd left."),
    (LINE, "It was on TV. The crowd left."),
    (LINE, "Oh no. The crowd left."),
    (FIVE, "We won. 5 people left."),
    (FIVE, "We sat. 5 people left."),
    (LINE, "He played in the SEC. The crowd left."),
    (LINE, "Talk to HR. The crowd left."),
    // The first word after the short form has no second letter to go by.
    ("I loved it.", "It was on TV. I loved it."),
    ("I'm late.", "It was on TV. I'm late."),
    ("A dog barked.", "He played in the SEC. A dog barked."),
    (FIVE, "He played in the NFL. 5 people left."),
    (LINE, "Wait a sec. The crowd left."),
    (LINE, "I didn't. The crowd left."),
    (LINE, "It was on the 21st. The crowd left."),
    ("50 cents was left.", "It cost $5.00. 50 cents was left."),
    ("$50 was left.", "That was in 2024. $50 was left."),
];
/// A line, and a recording in which its take may be cut in front.
const OPEN_BEFORE: [(&str, &str); 61] = [
    (LINE, "Done, the crowd left."),
    (LINE, "Done; the crowd left."),
    (LINE, "Done: the crowd left."),
    (LINE, "Done \u{2014} the crowd left."),
    (LINE, "Done - the crowd left."),
    (LINE, "\"Done\" the crowd left."),
    (LINE, "Done... The crowd left."),
    (LINE, "Done\u{2026} The crowd left."),
    (LINE, "Done. the crowd left."),
    // A pause and a capital prove nothing.
    (LINE, "Done <900> The crowd left."),
    (LINE, "At 6 p.m. The crowd left."),
    (LINE, "In the U.S. The crowd left."),
    (LINE, "He has a Ph.D. The crowd left."),
    (LINE, "It was plan B. The crowd left."),
    (LINE, "Jones Jr. The crowd left."),
    (LINE, "5. The crowd left."),
    (LINE, "Done. Um, 5. The crowd left."),
    ("Reed left.", "Dr. Reed left."),
    ("Reed left.", "J. Reed left."),
    ("Everest is high.", "Mt. Everest is high."),
    (FIVE, "No. 5 people left."),
    (FIVE, "Vol. 5 people left."),
    (FIVE, "We won 3. 5 people left."),
    ("Five people left.", "No. Five people left."),
    // A quotation or bracket closes, or another mark follows.
    (FIVE, "All except (you guessed it!) 5 people left."),
    (FIVE, "All except (yes, really.) 5 people left."),
    (LINE, "Half (or more?) The crowd left."),
    (LINE, "Half [or more.] The crowd left."),
    (LINE, "\"Half?\" The crowd left."),
    (LINE, "\"Half.\" \"The crowd left."),
    (LINE, "\u{201c}Half!\u{201d} The crowd left."),
    (LINE, "Half!, The crowd left."),
    (LINE, "Half?; The crowd left."),
    (LINE, "Half.: The crowd left."),
    (LINE, "Half! \u{2014} The crowd left."),
    (LINE, "Half. - The crowd left."),
    (LINE, "HALF (OR MORE!) THE CROWD LEFT."),
    // More than one full stop.
    (LINE, "Half . . . The crowd left."),
    (LINE, "Half. . The crowd left."),
    (LINE, "Half.. The crowd left."),
    (LINE, "Half?.. The crowd left."),
    // The end of a joined word.
    ("Players left.", "Non-U.S. Players left."),
    ("Reed left.", "Ex-Dr. Reed left."),
    ("Reed left.", "Jean-P. Reed left."),
    ("Reed left.", "Half\u{2014}Dr. Reed left."),
    ("Reed left.", "Prof./Dr. Reed left."),
    ("Reed left.", "Gov't. Reed left."),
    ("Reed left.", "Lt.Col. Reed left."),
    // Short forms with a capital, or beside a number.
    ("Reed left.", "Sec. Reed left."),
    ("Reed left.", "SEC. REED LEFT."),
    ("Reed left.", "SEC. REED left."),
    ("I loved it.", "IT WAS ON TV. I LOVED IT."),
    ("I read it.", "ASK SEC. I. READ IT."),
    ("Reed left.", "Adm. Reed left."),
    ("Players left.", "On Sun. Players left."),
    ("Coke cans left.", "All but 5 oz. Coke cans left."),
    ("Coke cans left.", "All but 5oz. Coke cans left."),
    (FIVE, "At least approx. 5 people left."),
    (FIVE, "He wore no. 5 people left."),
    (FIVE, "About min. 5 people left."),
    // It may end there, but a unit after a number is often a short form.
    (LINE, "We start at 8 EST. The crowd left."),
];

#[test]
fn only_a_sure_sentence_end_or_the_recording_closes_an_edge() {
    let mut wrong = Vec::new();
    let mut expect = |line: &str, heard: &str, sides: (bool, bool)| {
        let (take, _) = first_take(line, heard);
        if (take.cut_before, take.cut_after) != sides {
            wrong.push(heard.to_owned());
        }
    };
    for (line, heard) in CLOSED {
        expect(line, heard, WHOLE);
    }
    for (line, heard) in OPEN_BEFORE {
        expect(line, heard, CUT_BEFORE);
    }
    for after in [
        ", then it rained.",
        "... Then it rained.",
        ". then it rained.",
        " <900> Then it rained.",
        " um then it rained.",
        "? he asked.",
        "?\" I asked.",
        "!\", John denied.",
        ".) Then it rained.",
        "!] Then it rained.",
        ".\u{201d} Then it rained.",
        "., Then it rained.",
        "!; Then it rained.",
        "? \u{2014} I asked.",
        " . . . Then it rained.",
    ] {
        expect(LINE, &format!("The crowd left{after}"), CUT_AFTER);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `(cut_before, cut_after)` for each take of each line.
fn cuts(script: &str, heard: &str) -> Vec<Vec<(bool, bool)>> {
    let script = plain(script);
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let sides = |take: &Take| (take.cut_before, take.cut_after);
    let lines = search.lines().iter();
    lines
        .map(|line| line.takes.iter().map(sides).collect())
        .collect()
}

const WHOLE: (bool, bool) = (false, false);
const CUT_BEFORE: (bool, bool) = (true, false);
const CUT_AFTER: (bool, bool) = (false, true);

#[test]
fn a_whole_neighbouring_line_closes_an_edge() {
    let script = "We won ten.\nThe crowd left early.\nHalf.\nThen it rained.";
    // "Half" stands between two longer lines of the script, where it belongs.
    assert_eq!(
        cuts(
            script,
            "we won ten um the crowd left early half then it rained"
        ),
        [[WHOLE]; 4]
    );
    for (heard, line, sides) in [
        // At the edge of a run, "half" is too short to prove anything.
        ("half then it rained", 3, vec![CUT_BEFORE]),
        ("Early. Half then it rained", 3, vec![CUT_BEFORE]),
        ("we won ten the crowd left early half", 1, vec![CUT_AFTER]),
        // The line after next, the same line, part of a neighbour, a neighbour
        // with other words between, and one on the wrong side.
        ("we won ten then it rained", 0, vec![CUT_AFTER]),
        ("we won ten we won ten", 0, vec![CUT_AFTER, CUT_BEFORE]),
        ("we won ten the crowd left early", 0, vec![WHOLE]),
        ("we won ten the crowd left", 0, vec![CUT_AFTER]),
        ("won ten the crowd left early", 1, vec![CUT_BEFORE]),
        ("we won ten and the crowd left early", 1, vec![CUT_BEFORE]),
        ("the crowd left early we won ten", 1, vec![CUT_AFTER]),
    ] {
        assert_eq!(cuts(script, heard)[line], sides, "{heard}");
    }
    // The next line is there, but its number runs on.
    assert_eq!(
        cuts(
            "The crowd left.\nWe won two.",
            "the crowd left we won two and a half"
        ),
        [[CUT_AFTER], [CUT_AFTER]]
    );
}

#[test]
fn a_neighbouring_line_that_is_cut_itself_closes_nothing() {
    let both = (true, true);
    for (script, heard, sides) in [
        (
            "The crowd left.\nThe players stayed.",
            "If the crowd left, the players stayed.",
            vec![vec![CUT_BEFORE]; 2],
        ),
        (
            "The players stayed.\nUntil the crowd left.",
            "The players stayed until the crowd left, or so he lied.",
            vec![vec![CUT_AFTER]; 2],
        ),
        (
            "Half of the crowd left.\nHalf of the crowd left.",
            "Not half of the crowd left, half of the crowd left.",
            vec![vec![CUT_BEFORE; 2], vec![both, CUT_BEFORE]],
        ),
        (
            "We won ten.\nThe crowd left.\nThen it rained.",
            "never we won ten the crowd left then it rained",
            vec![vec![CUT_BEFORE]; 3],
        ),
        (
            "We won ten.\nThe crowd left.\nThen it rained.",
            "we won ten the crowd left then it rained in his dream",
            vec![vec![CUT_AFTER]; 3],
        ),
        // A sentence end inside the run still closes the lines behind it.
        (
            "We won ten.\nThe crowd left.\nThen it rained.",
            "Never we won ten. The crowd left then it rained",
            vec![vec![CUT_BEFORE], vec![WHOLE], vec![WHOLE]],
        ),
        (
            "Half of the crowd left.\nHalf of the crowd left.",
            "half of the crowd left half of the crowd left",
            vec![vec![WHOLE, CUT_BEFORE], vec![CUT_AFTER, WHOLE]],
        ),
    ] {
        assert_eq!(cuts(script, heard), sides, "{heard}");
    }
}

#[test]
fn hesitations_between_two_lines_do_not_part_them() {
    for (script, heard) in [
        (
            "We won ten um.\nThe crowd left.",
            "we won ten um uh the crowd left",
        ),
        (
            "We won ten.\nUh the crowd left.",
            "we won ten um uh the crowd left",
        ),
        (
            "We won ten um.\nThe crowd left.",
            "We won ten, um, uh, um the crowd left.",
        ),
    ] {
        assert_eq!(cuts(script, heard), [[WHOLE], [WHOLE]], "{heard}");
    }
}

#[test]
fn a_repeated_start_is_cut_because_it_can_change_the_meaning() {
    for (line, heard, before) in [
        ("We won ten.", "We won, we won ten.", "We won,"),
        (
            "Half of the crowd left.",
            "Half of half of the crowd left.",
            "Half of",
        ),
        (
            "Friends of mine left.",
            "Friends of friends of mine left.",
            "Friends of",
        ),
    ] {
        let (take, left_out) = first_take(line, heard);
        assert!(!take.is_clean(), "{heard}");
        assert_eq!(left_out[0].as_deref(), Some(before));
    }
    let (take, _) = first_take("We won ten.", "We won. We won ten.");
    assert!(take.is_clean());
}

#[test]
fn the_words_left_out_are_the_nearest_twelve() {
    let script = plain("The crowd left.");
    let words = |from: usize| {
        let words: Vec<_> = (from..from + 14).map(|n| format!("row{n}")).collect();
        words.join(" ")
    };
    let heard = format!("Go. {} the crowd left {}", words(0), words(20));
    let transcripts = [transcript(1, &heard)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let facts = search.facts(0, &search.lines()[0].takes[0]);
    let left = |words, more| Some(LeftOut { words, more });
    assert_eq!(facts.left_out_before, left(3..15, true));
    assert_eq!(facts.left_out_after, left(18..30, true));
}

#[test]
fn a_part_of_the_script_gives_the_same_takes_as_all_of_it() {
    let script = plain("We won ten.\nThe crowd left.\nThen it rained.\nWe drove home.");
    for (heard, clean) in [
        (
            "we won ten the crowd left then it rained we drove home",
            true,
        ),
        (
            "if we won ten the crowd left then it rained we drove home",
            false,
        ),
        (
            "we won ten the crowd left then it rained we drove home alone",
            false,
        ),
    ] {
        let transcripts = [transcript(1, heard)];
        let search = |wanted, limits| {
            TakeSearch::of_lines(&script, wanted, recordings(&transcripts), limits).unwrap()
        };
        let all = search(0..4, SearchLimits::default());
        assert!((all.lines().iter()).all(|line| line.takes[0].is_clean() == clean));
        for line in 0..4 {
            let part = search(line..line + 1, SearchLimits::default());
            assert_eq!(part.lines()[line], all.lines()[line]);
            for other in (0..4).filter(|&other| other != line) {
                assert_eq!(part.lines()[other], LineTakes::default());
            }
            // With a small limit the answer is the same or not finished.
            for comparisons in 0..40 {
                let limits = SearchLimits {
                    comparisons,
                    ..SearchLimits::default()
                };
                let few = search(line..line + 1, limits);
                let few = &few.lines()[line];
                assert!(!few.complete || *few == all.lines()[line], "{comparisons}");
            }
        }
    }
}

#[test]
fn an_edge_that_waits_for_an_unfinished_line_makes_its_own_line_unfinished() {
    let script = plain("We won ten.\nThe crowd left.\nThen it rained.");
    let limits = SearchLimits {
        comparisons: 4,
        ..SearchLimits::default()
    };
    let search = |heard: &str| {
        let transcripts = [transcript(1, heard)];
        let recordings = recordings(&transcripts);
        let search = TakeSearch::of_lines(&script, 1..2, recordings, limits).unwrap();
        search.lines()[1].clone()
    };
    let open = search("we won ten the crowd left then it rained");
    assert!(!open.complete && open.takes[0].cut_before && open.takes[0].cut_after);
    // The lines beside this take do not matter.
    let closed = search("Done. The crowd left. Then it rained.");
    assert!(closed.complete && closed.takes[0].is_clean());
}
