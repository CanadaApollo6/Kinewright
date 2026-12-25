//! The search against a slow matcher that shares no code with it.

use proptest::prelude::*;

use super::*;

/// Every way to write a small set of words, and what each one means. "Notable"
/// and "nowhere" are here because joining "not able" or "now here" would change
/// what was said.
const HEARD: [&str; 14] = [
    "red",
    "red,",
    "Blue",
    "um",
    "uh",
    "touch",
    "down",
    "touchdown",
    "not",
    "able",
    "notable",
    "now",
    "here",
    "nowhere",
];
const WRITTEN: [&str; 12] = [
    "red",
    "blue",
    "um",
    "touch",
    "down",
    "touchdown",
    "not",
    "able",
    "notable",
    "now",
    "here",
    "nowhere",
];

fn meaning(word: &str) -> String {
    word.trim_matches(',').to_lowercase()
}

/// Try every way to read `heard` as `script`, straight from the rules.
fn says(script: &[String], heard: &[&str], started: bool, after_filler: bool) -> bool {
    if script.is_empty() {
        return heard.is_empty() && !after_filler;
    }
    let Some((first, rest)) = heard.split_first() else {
        return false;
    };
    let word = meaning(first);
    if word == script[0] && says(&script[1..], rest, true, false) {
        return true;
    }
    let filler = word == "um" || word == "uh";
    if started && !after_filler && filler && says(script, rest, true, true) {
        return true;
    }
    let split = [String::from("touch"), String::from("down")];
    if script[0] == "touchdown"
        && heard.len() >= 2
        && *first == split[0]
        && meaning(heard[1]) == split[1]
        && says(&script[1..], &heard[2..], true, false)
    {
        return true;
    }
    script.starts_with(&split) && word == "touchdown" && says(&script[2..], rest, true, false)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(6_000))]

    #[test]
    fn the_search_finds_exactly_what_brute_force_finds(
        lines in prop::collection::vec(prop::collection::vec(0..WRITTEN.len(), 1..5), 1..4),
        spoken in prop::collection::vec(prop::collection::vec(0..HEARD.len(), 0..14), 1..3),
    ) {
        let text: Vec<String> = lines
            .iter()
            .map(|line| line.iter().map(|&w| WRITTEN[w]).collect::<Vec<_>>().join(" "))
            .collect();
        let script = plain(&text.join("\n"));
        let heard: Vec<Vec<&str>> = spoken
            .iter()
            .map(|words| words.iter().map(|&w| HEARD[w]).collect())
            .collect();
        let transcripts: Vec<_> = (1..)
            .zip(&heard)
            .map(|(asset, words)| transcript(asset, &words.join(" ")))
            .collect();
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        for (line, found) in lines.iter().zip(search.lines()) {
            let line: Vec<String> = line.iter().map(|&w| WRITTEN[w].to_owned()).collect();
            let mut expected = Vec::new();
            for (recording, words) in heard.iter().enumerate() {
                for from in 0..words.len() {
                    for to in from + 1..=words.len() {
                        if says(&line, &words[from..to], false, false) {
                            expected.push((recording, from..to));
                        }
                    }
                }
            }
            prop_assert!(found.complete);
            prop_assert_eq!(certain(found), expected);
        }
    }

    /// Any whole number reads the same in digits and in words, and never as a
    /// different number.
    #[test]
    fn numbers_match_their_words_and_no_other_number(
        value in prop_oneof![0_u64..200, 0_u64..10_000, 0_u64..2_000_000_000],
        other in prop_oneof![0_u64..200, 0_u64..10_000, 0_u64..2_000_000_000],
        and in any::<bool>(),
    ) {
        let spoken = format!("Exactly {} seeds.", spell(value, and));
        prop_assert!(matches(&format!("Exactly {value} seeds."), &spoken), "{}", spoken);
        let commas = format!("Exactly {} seeds.", grouped(value));
        prop_assert!(matches(&commas, &spoken), "{} and {}", commas, spoken);
        if other != value {
            prop_assert!(!matches(&format!("Exactly {other} seeds."), &spoken), "{}", spoken);
        }
    }
}

proptest! {
    /// Any text can be a script and any text can be a recognized word. Reading
    /// them never stops the program, and every part keeps a valid place.
    #[test]
    fn odd_text_is_read_without_stopping(
        pieces in prop::collection::vec(prop::sample::select(ODD.to_vec()), 0..24),
        other in ".{0,40}",
    ) {
        let text = format!("{}{other}", pieces.concat());
        let transcripts = [transcript(1, &text)];
        for format in [ScriptFormat::Markdown, ScriptFormat::PlainText] {
            let script = parse_script(&text, format, &[]).unwrap();
            for line in &script.lines {
                prop_assert!(text.get(line.span.clone()).is_some_and(|raw| !raw.is_empty()));
            }
            for cue in &script.cues {
                prop_assert!(text.get(cue.span.clone()).is_some());
                prop_assert!(cue.line <= script.lines.len());
            }
            let search =
                TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default())
                    .unwrap();
            for (line, found) in search.lines().iter().enumerate() {
                for take in &found.takes {
                    let _ = search.facts(line, take);
                }
                let _ = search.near_misses(line, &mut { NEAR_MISS_BUDGET });
            }
        }
    }
}

const ODD: [&str; 48] = [
    "\n",
    "\n\n",
    "  \n",
    "\r\n",
    "\\",
    "\\\n",
    " ",
    "    ",
    "\t",
    "<!--",
    "-->",
    "<!-->",
    "<b>",
    "```",
    "`",
    "~~",
    "**",
    "_",
    "[",
    "]",
    "](",
    ")",
    "![",
    "[pause]",
    "\"",
    "\u{201c}",
    "# ",
    "- ",
    "1. ",
    "18. ",
    "> ",
    "| ",
    "---",
    "===",
    "Dr. ",
    "No. ",
    "$",
    "-",
    "5",
    ".5",
    "1,200",
    "%",
    "twenty ",
    "hundred ",
    "and ",
    "point ",
    "um ",
    "\u{e9}t\u{e9}",
];

/// The slow matcher itself, on one case it must accept and one it must refuse.
#[test]
fn brute_force_agrees_on_a_case_with_every_rule() {
    let line = ["touchdown", "um", "blue"].map(str::to_owned);
    assert!(says(
        &line,
        &["touch", "down", "uh", "um", "Blue"],
        false,
        false
    ));
    assert!(!says(
        &line,
        &["touch", "um", "down", "um", "Blue"],
        false,
        false
    ));
    assert!(matches("touchdown um blue", "touch down uh um Blue"));
    assert!(!matches("touchdown um blue", "touch um down um Blue"));
}

fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn spell(value: u64, and: bool) -> String {
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    let index = |value: u64| usize::try_from(value).unwrap();
    let with_rest = |head: String, rest: u64| match rest {
        0 => head,
        rest if and && rest < 100 => format!("{head} and {}", spell(rest, and)),
        rest => format!("{head} {}", spell(rest, and)),
    };
    match value {
        0..20 => SMALL[index(value)].to_owned(),
        20..100 if value.is_multiple_of(10) => TENS[index(value / 10)].to_owned(),
        20..100 => format!("{}-{}", TENS[index(value / 10)], SMALL[index(value % 10)]),
        100..1_000 => with_rest(format!("{} hundred", spell(value / 100, and)), value % 100),
        _ => {
            let (unit, name) = [
                (1_000_000_000, "billion"),
                (1_000_000, "million"),
                (1_000, "thousand"),
            ]
            .into_iter()
            .find(|(unit, _)| value >= *unit)
            .unwrap();
            with_rest(format!("{} {name}", spell(value / unit, and)), value % unit)
        }
    }
}
