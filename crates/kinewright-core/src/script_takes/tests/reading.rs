//! Which wordings count as the same, and how a script is read into lines.

use super::*;

#[test]
fn the_same_words_written_differently_match() {
    for (written, heard) in [
        ("DON'T panic.", "do not panic"),
        ("We can\u{2019}t stay", "we cannot stay"),
        ("We cannot stay", "we can not stay"),
        ("They'll say we're late", "they will say we are late"),
        ("It's a well-known tree", "It\u{2019}s a well known tree"),
        ("Dana's seeds", "Danas seeds"),
        ("Eighteen percent", "18%"),
        ("18 per cent", "18%"),
        ("$5 million", "five million dollars"),
        ("\u{a3}5", "five pounds"),
        ("1.5 million seeds", "1,500,000 seeds"),
        ("one point five million seeds", "1.5 million seeds"),
        ("Exactly 18.5 now", "exactly eighteen point five now"),
        ("The 21st row", "the twenty-first row"),
        ("the 3rd row", "The third row"),
        ("A hundred seeds", "100 seeds"),
        ("Rows 10, 12, and 14", "rows ten, twelve and fourteen"),
        ("A 5-yard row", "a five yard row"),
        (
            "between 100 and 200 seeds",
            "between one hundred and two hundred seeds",
        ),
        ("-3 degrees", "minus three degrees"),
        ("negative 3 degrees", "-3\u{b0}"),
        ("Salt & pepper", "salt and pepper"),
        ("at 6 p.m. sharp", "at 6 PM sharp"),
        ("COVID-19", "covid nineteen"),
        ("#1 pick", "number one pick"),
        ("It costs $10K now", "it costs $10K now"),
        ("In 16:9 or 4K", "in 16:9 or 4K"),
        ("kinewright.com", "Kinewright dot com"),
        ("in to the shed", "into the shed"),
    ] {
        assert!(matches(written, heard), "{written:?} and {heard:?}");
        assert!(matches(heard, written), "{heard:?} and {written:?}");
    }
}

#[test]
fn a_different_number_unit_name_or_negation_never_matches() {
    for (written, heard) in [
        ("grew 18%", "grew 80%"),
        ("grew 18%", "grew eighteen points"),
        ("grew 18%", "grew eighteen"),
        ("grew 18", "grew eighteen percent"),
        ("grew 18", "grew 18%"),
        ("costs $5", "costs five euros"),
        ("costs $5", "costs five"),
        ("costs 1.5", "costs 15"),
        ("version 2.0 is out", "version 2 is out"),
        ("costs 120", "costs one twenty"),
        // A time, a price or 120, whoever says it.
        ("one twenty", "one twenty"),
        ("Rows 10, 12, and 14", "rows ten twelve and fourteen"),
        ("at 1:20", "at 120"),
        ("a 10-7 record", "a 107 record"),
        ("the 22nd timeout", "the twenty second timeout"),
        ("rows 20, 5 and 9", "rows twenty-five and nine"),
        ("-3 degrees", "three degrees"),
        ("+3 degrees", "three degrees"),
        ("less than 3", "more than 3"),
        ("< 3 seeds", "3 seeds"),
        ("Dana agrees", "Diana agrees"),
        ("for the shed", "four the shed"),
        ("she can go", "she can't go"),
        ("she is able", "she is not able"),
        ("a notable tree", "a not able tree"),
        ("nowhere to go", "now here to go"),
        ("incomplete rows", "in complete rows"),
        ("it is late", "it's late"),
        ("we'd go", "wed go"),
        ("say umbrella", "say um brella"),
        ("C# is a note", "C is a note"),
    ] {
        assert!(!matches(written, heard), "{written:?} and {heard:?}");
        assert!(!matches(heard, written), "{heard:?} and {written:?}");
    }
}

fn markdown(text: &str) -> Script {
    parse_script(text, ScriptFormat::Markdown, &[]).unwrap()
}

fn texts(script: &Script) -> Vec<&str> {
    script.lines.iter().map(|line| line.text.as_str()).collect()
}

const SCRIPT: &str = "\u{feff}# Spring planting\r\n\
\r\n\
Welcome back.\r\n\
Today we plant 1.5 rows, as Dr. Reed\r\n\
suggested. [pause: 2s] Ready?\r\n\
\r\n\
[chart: seeds per row]\r\n\
\r\n\
- Dig a [small hole](https://example.com/hole).\r\n\
- Say `a[0]` and \"[chart: literal]\" out loud.\r\n\
\r\n\
18. Players is not a list.\r\n\
<!-- check this -->\r\n\
*Water* it \\[twice\\]. [card: thanks]\r\n";

#[test]
fn markdown_speech_and_cues_come_apart_without_losing_their_place() {
    let script = markdown(SCRIPT);
    assert_eq!(
        texts(&script),
        [
            "Welcome back.",
            "Today we plant 1.5 rows, as Dr. Reed suggested.",
            "Ready?",
            "Dig a small hole.",
            "Say a[0] and \"[chart: literal]\" out loud.",
            "18. Players is not a list.",
            "Water it [twice].",
        ]
    );
    assert!(script.lines.iter().all(|line| line.unclear.is_empty()));
    let beats: Vec<_> = script.lines.iter().map(|line| line.beat).collect();
    assert_eq!(beats, [0, 0, 0, 1, 2, 3, 4]);
    let span = script.lines[1].span.clone();
    assert_eq!(
        &SCRIPT[span],
        "Today we plant 1.5 rows, as Dr. Reed\r\nsuggested."
    );
    let cues: Vec<_> = script
        .cues
        .iter()
        .map(|cue| (cue.kind, cue.text.as_str(), cue.line, cue.word))
        .collect();
    assert_eq!(
        cues,
        [
            (CueKind::Heading, "Spring planting", 0, 0),
            (CueKind::Pause, "pause: 2s", 2, 0),
            (CueKind::Direction, "chart: seeds per row", 3, 0),
            (CueKind::Comment, "check this", 6, 0),
            (CueKind::Direction, "card: thanks", 6, 3),
        ]
    );
    let pause = &script.cues[1];
    assert_eq!(&SCRIPT[pause.span.clone()], "[pause: 2s]");
}

#[test]
fn a_comment_that_opens_and_closes_oddly_does_not_stop_the_reader() {
    let script = markdown("<!--> note -->\nHello there.");
    assert_eq!(texts(&script), ["Hello there."]);
    assert_eq!(script.cues[0].text, "> note");
}

#[test]
fn plain_text_breaks_at_each_line_and_sentence() {
    let script = plain("# Intro\nHello there. Sit down\nStay a while\n\n---\n#1 pick");
    assert_eq!(
        texts(&script),
        ["Hello there.", "Sit down", "Stay a while", "#1 pick"]
    );
    let kinds: Vec<_> = script.cues.iter().map(|cue| cue.kind).collect();
    assert_eq!(kinds, [CueKind::Heading, CueKind::Divider]);
}

#[test]
fn an_unclear_passage_waits_for_an_answer_and_blocks_only_its_line() {
    let text = "Smile now. [walk to the shed] Then stop.\n\nUse a[0] here.\n\n```\nlet x = 1;\n```\n\n\
                [chart: [nested]] Hi.\n\nAn [open bracket";
    let unclear: Vec<_> = markdown(text)
        .lines
        .iter()
        .map(|line| line.unclear.join("; "))
        .collect();
    assert_eq!(
        unclear,
        [
            "",
            "[walk to the shed]",
            "[0]",
            "let x = 1;",
            "[chart: [nested]]",
            "[open bracket"
        ]
    );

    let answer = |role| {
        let answers = [PassageAnswer {
            text: "[walk to the shed]".to_owned(),
            role,
        }];
        parse_script(text, ScriptFormat::Markdown, &answers).unwrap()
    };
    let cue = answer(PassageRole::Cue);
    assert_eq!(cue.lines[1].text, "Then stop.");
    assert!(cue.lines[1].unclear.is_empty());
    assert_eq!(cue.cues[0].text, "[walk to the shed]");
    let speech = answer(PassageRole::Speech);
    assert_eq!(speech.lines[1].text, "[walk to the shed] Then stop.");
    assert!(speech.lines[1].unclear.is_empty());

    // The waiting line is not searched, so it can not be called missing.
    let script = markdown("Go. [walk] Stop.");
    let transcripts = [transcript(1, "Go. Stop.")];
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    assert!(search.lines()[0].complete);
    assert!(!search.lines()[1].complete);
}

#[test]
fn scripts_and_recordings_over_the_limits_are_refused() {
    let read = |text: &str| parse_script(text, ScriptFormat::PlainText, &[]);
    assert_eq!(
        read(&"a".repeat(SCRIPT_MAX_BYTES + 1)),
        Err(ScriptError::TooLarge(SCRIPT_MAX_BYTES + 1))
    );
    assert_eq!(
        read(&"word\n".repeat(SCRIPT_MAX_LINES + 1)),
        Err(ScriptError::TooManyLines)
    );
    assert_eq!(
        read(&"word ".repeat(SCRIPT_MAX_WORDS + 1)),
        Err(ScriptError::TooManyWords)
    );
    assert_eq!(
        read(&"word\n".repeat(SCRIPT_MAX_LINES))
            .unwrap()
            .lines
            .len(),
        SCRIPT_MAX_LINES
    );

    let script = plain("word");
    let long = [transcript(1, &"word ".repeat(MAX_RECOGNIZED_WORDS + 1))];
    let error = TakeSearch::new(&script, recordings(&long), SearchLimits::default());
    assert_eq!(
        error.unwrap_err(),
        TakeSearchError::TooManyWords(MAX_RECOGNIZED_WORDS + 1)
    );
}
