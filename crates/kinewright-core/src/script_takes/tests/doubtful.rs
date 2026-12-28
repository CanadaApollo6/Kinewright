//! Wordings that look alike and mean something else. A doubtful take may be
//! missed or kept apart as uncertain. It is never offered as a clean one.

use std::time::Duration;

use super::*;

/// Takes of the one-line `script` anywhere in `heard` whose number is certain,
/// cut from a longer sentence or not.
fn certain_takes(script: &Script, heard: &str) -> usize {
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(script, recordings(&transcripts), SearchLimits::default()).unwrap();
    certain(&search.lines()[0]).len()
}

/// Lists every pair that has such a take, so one run shows them all.
fn assert_no_clean_take(format: ScriptFormat, pairs: &[(&str, &str)]) {
    let wrong: Vec<_> = pairs
        .iter()
        .filter(|(written, heard)| {
            let script = parse_script(written, format, &[]).unwrap();
            assert_eq!(script.lines.len(), 1, "{written}");
            certain_takes(&script, heard) > 0
        })
        .collect();
    assert!(wrong.is_empty(), "offered as takes: {wrong:#?}");
}

#[test]
fn a_sign_or_currency_is_never_dropped() {
    let pairs = [
        ("It moved -.5 degrees.", "It moved 0.5 degrees."),
        ("It moved \u{2212}.5 degrees.", "It moved 0.5 degrees."),
        ("It moved \u{2012}5 degrees.", "It moved five degrees."),
        ("It moved \u{ff0d}5 degrees.", "It moved five degrees."),
        ("It moved \u{2212} 5 degrees.", "It moved five degrees."),
        ("It moved -\u{bd} degrees.", "It moved \u{bd} degrees."),
        ("It costs -$.50 now.", "It costs $0.50 now."),
        ("It costs $-.5 now.", "It costs $0.5 now."),
        ("It costs -\u{a5}5 now.", "It costs \u{a5}5 now."),
        ("It costs \u{a5}5 now.", "It costs five now."),
        ("It costs 5\u{a2} now.", "It costs five now."),
        ("It moved 5-.5 degrees.", "It moved 5 0.5 degrees."),
        ("We waited...5 rows.", "We waited 0.5 rows."),
        ("It costs 5$ 6 times.", "It costs five six dollars times."),
        ("The grid is 2*3.", "The grid is two three."),
        ("The grid is 2^3.", "The grid is two three."),
        ("The grid is 2 * 3.", "The grid is two three."),
    ];
    assert_no_clean_take(ScriptFormat::PlainText, &pairs);
    let turned = pairs.map(|(written, heard)| (heard, written));
    assert_no_clean_take(ScriptFormat::PlainText, &turned);
    for (written, heard) in [
        ("It moved -.5 degrees.", "It moved minus 0.5 degrees."),
        ("It costs -$.50 now.", "It costs minus $0.50 now."),
        ("We waited...5 rows.", "We waited five rows."),
    ] {
        assert!(matches(written, heard), "{written:?} and {heard:?}");
    }
}

#[test]
fn the_end_of_a_longer_number_is_never_a_clean_take() {
    assert_no_clean_take(
        ScriptFormat::PlainText,
        &[
            ("First row.", "One hundred first row."),
            ("First row.", "One hundred and first row."),
            ("First row.", "One hundred um uh first row."),
            ("And first row.", "One hundred and first row."),
            ("Second place wins.", "Twenty second place wins."),
            ("Hundredth row.", "Two hundredth row."),
            ("Two hundred seeds.", "One thousand and two hundred seeds."),
            ("Five rows.", "One oh five rows."),
            ("Five rows.", "Hundred five rows."),
            ("1/2 cups go in.", "2 1/2 cups go in."),
            ("\u{bd} cups go in.", "2 \u{bd} cups go in."),
            ("1:20 is left.", "minus 1:20 is left."),
            ("Five degrees.", "Negative um five degrees."),
            ("Half is enough.", "One and a half is enough."),
            ("A third is enough.", "Two and a third is enough."),
        ],
    );
}

#[test]
fn the_start_of_a_longer_number_is_never_a_clean_take() {
    assert_no_clean_take(
        ScriptFormat::PlainText,
        &[
            ("We saw one hundred.", "We saw one hundred first rows"),
            ("We saw one hundred.", "We saw one hundred and first rows"),
            ("We saw twenty.", "We saw twenty second rows"),
            ("We saw one.", "We saw one hundredth of it"),
            ("We saw one.", "We saw one oh five"),
            ("We saw two.", "We saw two thirds of it"),
            ("We saw two.", "We saw two and a half"),
        ],
    );
    let script = plain("We saw twenty.");
    assert_eq!(certain_takes(&script, "We saw twenty rows of it"), 1);
    let script = plain("First row.");
    assert_eq!(certain_takes(&script, "The hall. First row."), 1);
    assert_eq!(certain_takes(&script, "We saw one hundred. First row."), 1);
}

#[test]
fn a_comma_before_a_written_fraction_starts_a_new_item() {
    for (written, heard) in [
        ("Add 2 and 1/2 cups.", "Add 2, and 1/2 cups."),
        ("Add two and 1/2 cups.", "Add two, and 1/2 cups."),
        ("Add 2 and 1/2 cups.", "Add 2, 1/2 cups."),
        ("Add 2 and a half cups.", "Add 2, and a half cups."),
    ] {
        assert!(!matches(written, heard), "{written:?} and {heard:?}");
        assert!(!matches(heard, written), "{heard:?} and {written:?}");
    }
    assert!(matches("Add 2 and 1/2 cups.", "Add two and 1/2 cups."));
}

#[test]
fn hundreds_above_nine_stand_alone() {
    assert!(matches("Rows 2,500.", "Rows twenty-five hundred."));
    for (written, heard) in [
        ("Rows 1,002,500.", "Rows one million twenty-five hundred."),
        ("Rows 2,500,000.", "Rows twenty-five hundred thousand."),
    ] {
        assert!(!matches(written, heard), "{written:?} and {heard:?}");
        assert!(!matches(heard, heard), "{heard:?}");
    }
}

/// The number starts after "dollar and". That is right for the whole sentence,
/// and half of the amount is cut from its sentence whatever the number says.
#[test]
fn a_unit_before_a_number_is_not_part_of_it() {
    let sentence = "The dollar and 50 cents was left.";
    assert!(matches(sentence, sentence));
    assert!(!matches(sentence, "The dollar and 15 cents was left."));
    let script = plain("50 cents was left.");
    let transcripts = [transcript(1, sentence)];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let take = &search.lines()[0].takes[0];
    assert!(!take.uncertain_number && take.cut_before && !take.is_clean());
}

#[test]
fn only_paired_markdown_markers_are_removed() {
    assert_no_clean_take(
        ScriptFormat::Markdown,
        &[
            ("The grid is 2*3.", "The grid is twenty-three."),
            ("The grid is 2*3.", "The grid is two three."),
            ("The grid is 2**3.", "The grid is twenty-three."),
            // Markdown shows this as 234, which no one would write on purpose.
            ("The grid is 2*3*4.", "The grid is 234."),
            ("The grid is 2`3`4.", "The grid is 234."),
            ("The grid is 2_3.", "The grid is twenty-three."),
            ("The grid is 2~~3.", "The grid is twenty-three."),
            ("The grid is [2](x)3.", "The grid is twenty-three."),
        ],
    );
    let read = |text| {
        let script = parse_script(text, ScriptFormat::Markdown, &[]).unwrap();
        script.lines[0].text.clone()
    };
    for (written, wanted) in [
        ("The *old* **oak** is ***tall***.", "The old oak is tall."),
        ("The _old_ __oak__ is here.", "The old oak is here."),
        ("**The *old* oak** is here.", "The old oak is here."),
        ("It is *un*believable.", "It is unbelievable."),
        ("*Hi.*", "Hi."),
        ("Say **\"now\"** twice.", "Say \"now\" twice."),
        ("A *[small *hole](x.com) here*.", "A small *hole here."),
        ("The `a*b` and *c*.", "The a*b and c."),
        ("Pick 5* of them.", "Pick 5* of them."),
        ("Name a_b_c and _d.", "Name a_b_c and _d."),
        ("2 * 3 * 4", "2 * 3 * 4"),
        ("Not \\*this* one.", "Not *this* one."),
        ("A **b* c.", "A *b c."),
    ] {
        assert_eq!(read(written), wanted, "{written}");
    }
}

#[test]
fn a_number_stops_at_a_sentence_colon_bracket_or_long_dash() {
    assert_no_clean_take(
        ScriptFormat::PlainText,
        &[
            ("Type $5 now.", "Type $. Five now."),
            ("Type $5 now.", "Type $, five now."),
            ("Year 1005", "Year one thousand: five"),
            ("Year 1005", "Year one thousand; five"),
            ("Year 1005", "Year one thousand (five)"),
            ("Year 1005", "Year one thousand [five]"),
            ("Year 1005", "Year \"one thousand\" five"),
            ("Year 1005", "Year one thousand \u{2014} five"),
            ("Year 1005", "Year one thousand\u{2014}five"),
            ("Year 1005", "Year one thousand \u{2015} five"),
            ("Year 1005", "Year one thousand - five"),
            ("Year 1005", "Year one thousand -- five"),
            ("Year 1005", "Year one thousand--five"),
            ("Year 1005", "Year one thousand\u{2013}five"),
            // A list, or one number. It stays two numbers.
            ("Rows 1005 and 9.", "Rows one thousand, five and nine."),
        ],
    );
    for heard in [
        "Year one thousand two hundred five",
        "Year one thousand two hundred and five",
    ] {
        assert!(matches("Year 1,205", heard), "{heard}");
    }
}

#[test]
fn a_symbol_or_word_outside_the_number_grammar_is_never_clean() {
    let pairs = [
        ("The grid is 2**3.", "The grid is two three."),
        ("The grid is (2) * 3.", "The grid is two three."),
        ("The grid is 20% * 3.", "The grid is twenty percent three."),
        ("The grid is 2*-3.", "The grid is two minus three."),
        ("The grid is 2^-3.", "The grid is two minus three."),
        ("It moved -(5) degrees.", "It moved five degrees."),
        ("It moved -five degrees.", "It moved five degrees."),
        ("It moved ~5 degrees.", "It moved five degrees."),
        ("It moved - 5 degrees.", "It moved five degrees."),
        ("Year 1005", "Year one thousand ~ five"),
        ("Year 1005", "Year one thousand -five"),
        ("Rows 10, 1005.", "Rows ten, one thousand, and five."),
        ("Year 1205", "Year one thousand, two hundred five"),
        ("Rows 102,000.", "Rows one hundred and two thousand."),
        ("The 21st down.", "The twenty first down."),
        ("A 200-yard game.", "A two hundred-yard game."),
        ("Three quarters are in.", "Two and three quarters are in."),
        ("1/2 is in.", "2 and 1/2 is in."),
        ("Half is in.", "Minus half is in."),
        ("Five are in.", "About five are in."),
        ("It costs 5M now.", "It costs 5m now."),
        ("It costs 1,20 now.", "It costs 1,20 now."),
        ("Rows 5#", "Rows five# two"),
    ];
    assert_no_clean_take(ScriptFormat::PlainText, &pairs);
    let turned = pairs.map(|(written, heard)| (heard, written));
    assert_no_clean_take(ScriptFormat::PlainText, &turned);
}

#[test]
fn a_joined_word_needs_whole_written_words() {
    let pairs = [
        ("I'm Erica, right?", "I America, right?"),
        ("You're a manager.", "You area manager."),
        ("Say I'm Erica.", "Say I America."),
    ];
    assert_no_clean_take(ScriptFormat::PlainText, &pairs);
    let turned = pairs.map(|(written, heard)| (heard, written));
    assert_no_clean_take(ScriptFormat::PlainText, &turned);
    assert!(matches("The foot-path is wet.", "The footpath is wet."));
}

#[test]
fn a_cut_stays_inside_the_recording() {
    let script = plain("Wait for it.");
    let facts = |starts: [i64; 5]| {
        let mut transcripts = [transcript(1, "So wait for it now")];
        for (word, start) in transcripts[0].words.iter_mut().zip(starts) {
            (word.source_start, word.source_end) = (TimeCode(start), TimeCode(start + 8));
        }
        let recording = Recording {
            transcript: &transcripts[0],
            duration: TimeCode(100),
        };
        let search = TakeSearch::new(&script, vec![recording], SearchLimits::default()).unwrap();
        let facts = search.facts(0, &search.lines()[0].takes[0]);
        (facts.cut, facts.uncertain_timing)
    };
    let cut = |from, to| TimeCode(from)..TimeCode(to);
    assert_eq!(facts([10, 20, 30, 40, 50]), (cut(18, 50), false));
    // Rounding the start down and the end up can share one frame at any join.
    assert_eq!(facts([10, 17, 24, 40, 47]), (cut(17, 48), false));
    assert_eq!(facts([10, 20, 27, 40, 50]), (cut(18, 50), false));
    assert_eq!(facts([10, 20, 28, 40, 50]), (cut(18, 50), false));
    assert_eq!(facts([10, 20, 26, 40, 50]), (cut(18, 50), true));
    assert_eq!(facts([10, 20, 30, 40, 46]), (cut(18, 48), true));
    // The next word starts after the end.
    assert_eq!(facts([60, 70, 80, 91, 120]), (cut(68, 100), true));
    // The take itself runs past the end.
    assert_eq!(facts([60, 70, 80, 96, 120]), (cut(68, 100), true));
    // The word before, and then the take, start before zero.
    assert_eq!(facts([-20, 1, 12, 22, 40]), (cut(0, 33), true));
    assert_eq!(facts([-20, -4, 12, 22, 40]), (cut(0, 33), true));
    // Nothing of the take is inside.
    assert_eq!(facts([90, 110, 120, 130, 140]), (cut(100, 100), true));
}

fn markdown(text: &str) -> Script {
    parse_script(text, ScriptFormat::Markdown, &[]).unwrap()
}

/// The text of each line, with a mark on those that wait for an answer.
fn read(script: &Script) -> Vec<String> {
    script
        .lines
        .iter()
        .map(|line| {
            let mark = if line.unclear.is_empty() { "" } else { "? " };
            format!("{mark}{}", line.text)
        })
        .collect()
}

#[test]
fn text_after_a_comment_or_byte_order_mark_is_not_code() {
    for text in [
        "<!-- cue --> Hello there.",
        "<!-- cue -->     Hello there.",
        "\u{feff}   Hello there.",
    ] {
        assert_eq!(read(&markdown(text)), ["Hello there."], "{text:?}");
    }
    for text in ["    let x", "\u{feff}    let x", "<!-- cue -->\n    let x"] {
        assert_eq!(read(&markdown(text)), ["? let x"], "{text:?}");
    }
}

#[test]
fn a_line_that_starts_with_inline_code_is_not_a_fence() {
    assert_eq!(
        read(&markdown("```a[0]``` is first.\n\nThen stop.")),
        ["a[0] is first.", "Then stop."]
    );
    // A shorter fence, or one with text after it, does not close a block.
    assert_eq!(
        read(&markdown("````\n```\nx\n```\n````\nThen stop.")),
        ["? ``` x ```", "Then stop."]
    );
    assert_eq!(
        read(&markdown("```\nx\n```y\n```\nThen stop.")),
        ["? x ```y", "Then stop."]
    );
}

#[test]
fn a_cue_span_ends_on_a_character() {
    let text = "[open\u{a0}\n>";
    let waiting = markdown(text);
    let answers = [PassageAnswer {
        text: waiting.lines[0].unclear[0].clone(),
        role: PassageRole::Cue,
    }];
    let script = parse_script(text, ScriptFormat::Markdown, &answers).unwrap();
    assert_eq!(text.get(script.cues[0].span.clone()), Some("[open"));
}

#[test]
fn a_take_in_a_short_recording_after_a_long_one_is_found() {
    let script = plain("Seeds.");
    for (before, after) in (0..12).flat_map(|before| (0..8).map(move |after| (before, after))) {
        let long = "row ".repeat(before) + "seeds";
        let short = "seeds ".to_owned() + &"row ".repeat(after);
        let transcripts = [transcript(1, &long), transcript(2, &short)];
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        let takes = [(0, before..before + 1), (1, 0..1)];
        assert_eq!(certain(&search.lines()[0]), takes, "{long} / {short}");
    }
}

/// Processor time of this thread, so that other work on the machine does not count.
fn thread_time() -> Duration {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    let time = stat.split(' ').next().unwrap();
    Duration::from_nanos(time.parse().unwrap())
}

/// The comparison limit has to bound the time, whatever the line looks like.
#[test]
fn a_line_of_hesitations_stops_at_the_limit_in_reasonable_time() {
    let words = "um ".repeat(10_000);
    let script = plain(&words);
    let transcripts = [transcript(1, &words)];
    let limits = SearchLimits {
        comparisons: 4_000_000,
        ..SearchLimits::default()
    };
    let start = thread_time();
    let search = TakeSearch::new(&script, recordings(&transcripts), limits).unwrap();
    assert!(!search.lines()[0].complete);
    let took = thread_time().saturating_sub(start);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// Once no more takes may be returned, a further line costs what it compares
/// and not every place it could start on.
#[test]
fn lines_after_the_last_allowed_take_cost_little() {
    let transcripts = [transcript(1, &"b ".repeat(MAX_RECOGNIZED_WORDS))];
    let time = |lines: usize| {
        let script = plain(&format!("bb\nbbb\n{}", "b b b\n".repeat(lines)));
        let start = thread_time();
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        let last = search.lines().last().unwrap();
        assert!(!last.complete && last.takes.is_empty());
        thread_time().saturating_sub(start)
    };
    let (few, many) = (time(1), time(1_998));
    assert!(many < few * 3, "{few:?} and {many:?}");
}

/// Four times the cues may take about four times as long, not sixteen.
#[test]
fn many_cues_are_placed_in_one_pass() {
    let time = |text: &str| {
        let read = || {
            let start = thread_time();
            let script = parse_script(text, ScriptFormat::Markdown, &[]).unwrap();
            assert!(script.cues.len() >= 5_000);
            thread_time().saturating_sub(start)
        };
        (0..3).map(|_| read()).min().unwrap()
    };
    let shapes: [&dyn Fn(usize) -> String; 2] = [&|times| ".\n\n".repeat(times), &|times| {
        "word ".repeat(times) + &"[pause] ".repeat(times)
    }];
    for shape in shapes {
        let (few, many) = (time(&shape(5_000)), time(&shape(20_000)));
        assert!(many < few * 9, "{few:?} and {many:?}");
    }
}

/// Markup that opens again and again and never closes.
#[test]
fn unclosed_markup_is_read_in_reasonable_time() {
    const PIECES: [&str; 12] = [
        "<a ",
        "![a ",
        "[a](b ",
        "<!--a ",
        "*a ",
        "a* ",
        "`a ``",
        "~~a",
        "a. ",
        "\"a\" [b] ",
        "Go. [x] ",
        "Go. [pause] ",
    ];
    let slow: Vec<_> = PIECES
        .iter()
        .map(|piece| {
            // One paragraph, after a first word that starts no block.
            let text = "Go ".to_owned() + &piece.repeat(100_000 / piece.len());
            let start = thread_time();
            let _ = parse_script(&text, ScriptFormat::Markdown, &[]);
            (piece, thread_time().saturating_sub(start))
        })
        .inspect(|(piece, took)| println!("{piece:?} {took:?}"))
        .filter(|(_, took)| *took > Duration::from_secs(4))
        .collect();
    assert!(slow.is_empty(), "{slow:?}");
}
