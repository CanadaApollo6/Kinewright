//! The search against a slow matcher that shares no code with it.

use proptest::prelude::*;

use super::*;

/// Every way to write a small set of words. "Notable" and "nowhere" are here
/// because joining "not able" or "now here" would change what was said. "I'm
/// Erica" holds the letters of "America" without the word.
const HEARD: [&str; 22] = [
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
    "I'm Erica",
    "I America",
    "am Erica",
    "erica",
    "You're a",
    "you area",
    "are a",
    "you",
];
const WRITTEN: [&str; 20] = [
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
    "I'm Erica",
    "I America",
    "am erica",
    "Erica",
    "You're a",
    "you area",
    "are a",
    "you",
];
/// Two whole written words that are also written as one.
const COMPOUNDS: [(&str, &str, &str); 3] = [
    ("touch", "down", "touchdown"),
    ("am", "erica", "america"),
    ("are", "a", "area"),
];

/// A spoken word, and whether it is a whole written one.
#[derive(Clone, Debug, PartialEq)]
struct Sound {
    text: String,
    whole: bool,
}

fn meaning(word: &str) -> Vec<Sound> {
    let word = word.trim_matches(',').to_lowercase();
    let parts = match word.as_str() {
        "i'm" => vec!["i", "am"],
        "you're" => vec!["you", "are"],
        word => vec![word],
    };
    let whole = parts.len() == 1;
    let sound = |text: &str| Sound {
        text: text.to_owned(),
        whole,
    };
    parts.into_iter().map(sound).collect()
}

/// What two neighbouring words spell together.
fn compound(words: &[Sound]) -> Option<&'static str> {
    let [first, second, ..] = words else {
        return None;
    };
    let found = COMPOUNDS
        .iter()
        .find(|(left, right, _)| first.text == *left && second.text == *right)?;
    (first.whole && second.whole).then_some(found.2)
}

/// Try every way to read `heard` as `script`, straight from the rules.
fn says(script: &[Sound], heard: &[Sound], started: bool, after_filler: bool) -> bool {
    if script.is_empty() {
        return heard.is_empty() && !after_filler;
    }
    let Some((first, rest)) = heard.split_first() else {
        return false;
    };
    if first.text == script[0].text && says(&script[1..], rest, true, false) {
        return true;
    }
    let filler = first.text == "um" || first.text == "uh";
    if started && !after_filler && filler && says(script, rest, true, true) {
        return true;
    }
    if compound(heard).is_some_and(|word| word == script[0].text)
        && says(&script[1..], &heard[2..], true, false)
    {
        return true;
    }
    compound(script).is_some_and(|word| word == first.text) && says(&script[2..], rest, true, false)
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
            .map(|words| words.iter().flat_map(|&w| HEARD[w].split(' ')).collect())
            .collect();
        let transcripts: Vec<_> = (1..)
            .zip(&heard)
            .map(|(asset, words)| transcript(asset, &words.join(" ")))
            .collect();
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        for (line, found) in lines.iter().zip(search.lines()) {
            let line: Vec<Sound> = line
                .iter()
                .flat_map(|&w| WRITTEN[w].split(' '))
                .flat_map(meaning)
                .collect();
            let mut expected = Vec::new();
            for (recording, words) in heard.iter().enumerate() {
                for from in 0..words.len() {
                    for to in from + 1..=words.len() {
                        let said: Vec<_> =
                            words[from..to].iter().flat_map(|word| meaning(word)).collect();
                        if says(&line, &said, false, false) {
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

    /// A line that holds only some words of a spoken number, order or signed
    /// number is never a clean take. The whole phrase is, unless it can be read
    /// in two ways or holds a hesitation.
    #[test]
    fn part_of_a_spoken_number_is_never_a_clean_take(
        value in prop_oneof![1_u64..130, 1_u64..3_000, 1_u64..2_000_000],
        (and, order, split) in any::<(bool, bool, bool)>(),
        sign in prop::sample::select(vec!["", "minus ", "negative "]),
        filler in 0_usize..20,
    ) {
        let mut phrase = format!("{sign}{}", spell(value, and));
        if order {
            let start = phrase.rfind([' ', '-']).map_or(0, |at| at + 1);
            let last = order_name(&phrase[start..]);
            phrase.replace_range(start.., &last);
        }
        if split {
            phrase = phrase.replace('-', " ");
        }
        let mut words: Vec<&str> = phrase.split(' ').collect();
        // "Twenty first" may be 20 first downs, and "twenty-second" a time.
        let tail = value % 10;
        let ordinal = value <= 20 || (value < 100 && (tail == 0 || (!split && tail != 2)));
        let mut clear = !order || (sign.is_empty() && ordinal);
        if (1..words.len()).contains(&filler) {
            words.insert(filler, "um");
            clear = false;
        }
        let heard = format!("we saw {} rows win", words.join(" "));
        let parts: Vec<(usize, usize)> = (0..words.len())
            .flat_map(|from| (from + 1..=words.len()).map(move |to| (from, to)))
            .collect();
        let lines: Vec<String> = parts
            .iter()
            .map(|&(from, to)| {
                let before = if from == 0 { "we saw " } else { "" };
                let after = if to == words.len() { " rows win" } else { "" };
                format!("{before}{}{after}", words[from..to].join(" "))
            })
            .collect();
        let script = plain(&lines.join("\n"));
        prop_assert_eq!(script.lines.len(), lines.len());
        let transcripts = [transcript(1, &heard)];
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        for ((part, line), found) in parts.iter().zip(&lines).zip(search.lines()) {
            let whole = usize::from(clear && *part == (0, words.len()));
            prop_assert_eq!(certain(found).len(), whole, "{:?} in {:?}", line, heard);
        }
    }

    /// Signs, currencies and points in every order. Two written amounts match
    /// only when all three are the same and the sign comes first.
    #[test]
    fn a_written_amount_keeps_its_sign_and_currency(
        left in (0_usize..4, 0_usize..4, any::<bool>(), any::<bool>(), 1_u64..30),
        right in (0_usize..4, 0_usize..4, any::<bool>(), any::<bool>(), 1_u64..30),
        same in any::<bool>(),
    ) {
        const DASHES: [&str; 4] = ["", "-", "\u{2212}", "\u{2013}"];
        const SIGNS: [&str; 4] = ["", "$", "\u{a3}", "\u{a5}"];
        let write = |(dash, sign, dash_first, zero, value): (usize, usize, bool, bool, u64)| {
            let whole = if value < 10 && !zero { String::new() } else { (value / 10).to_string() };
            let (dash, sign) = (DASHES[dash], SIGNS[sign]);
            let marks = if dash_first { [dash, sign] } else { [sign, dash] }.concat();
            format!("It is {marks}{whole}.{} now.", value % 10)
        };
        let right = if same { (right.0, left.1, right.2, right.3, left.4) } else { right };
        let equal = (left.0 > 0, left.1, left.4) == (right.0 > 0, right.1, right.4);
        let in_order = left.0 == 0 || left.1 == 0 || (left.2 && right.2);
        let (left, right) = (write(left), write(right));
        prop_assert_eq!(matches(&left, &right), equal && in_order, "{} and {}", left, right);
    }
}

/// "One" as "first".
pub(super) fn order_name(word: &str) -> String {
    match word {
        "one" => "first".to_owned(),
        "two" => "second".to_owned(),
        "three" => "third".to_owned(),
        "five" => "fifth".to_owned(),
        "eight" => "eighth".to_owned(),
        "nine" => "ninth".to_owned(),
        "twelve" => "twelfth".to_owned(),
        word => word
            .strip_suffix('y')
            .map_or_else(|| format!("{word}th"), |tens| format!("{tens}ieth")),
    }
}

/// Every place is a real piece of the text, and no markup joins two numbers.
fn assert_places(text: &str, script: &Script) -> Result<(), TestCaseError> {
    for line in &script.lines {
        prop_assert!(
            text.get(line.span.clone())
                .is_some_and(|raw| !raw.is_empty())
        );
        for number in line.text.split(|c: char| !c.is_numeric()) {
            prop_assert!(text.contains(number), "{} in {:?}", number, line.text);
        }
    }
    for cue in &script.cues {
        prop_assert!(text.get(cue.span.clone()).is_some(), "{:?}", cue);
        prop_assert!(cue.line <= script.lines.len());
    }
    Ok(())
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
            assert_places(&text, &script)?;
            for role in [PassageRole::Cue, PassageRole::Speech] {
                let answers: Vec<_> = script
                    .lines
                    .iter()
                    .flat_map(|line| &line.unclear)
                    .map(|text| PassageAnswer { text: text.clone(), role })
                    .collect();
                assert_places(&text, &parse_script(&text, format, &answers).unwrap())?;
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

const ODD: [&str; 61] = [
    "*",
    "3",
    "2*3",
    "`7`",
    "[4](x)",
    ">",
    "\u{a0}",
    "\u{3000}",
    "\u{2028}",
    "\u{1f331}",
    "\u{bd}",
    "I'm ",
    "first ",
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
    let sounds = |text: &str| -> Vec<Sound> { text.split(' ').flat_map(meaning).collect() };
    let brute = |script: &str, heard: &str| says(&sounds(script), &sounds(heard), false, false);
    assert!(brute("touchdown um blue", "touch down uh um Blue"));
    assert!(!brute("touchdown um blue", "touch um down um Blue"));
    assert!(brute("America", "am Erica"));
    assert!(!brute("I America", "I'm Erica"));
    assert!(matches("touchdown um blue", "touch down uh um Blue"));
    assert!(!matches("touchdown um blue", "touch um down um Blue"));
}

pub(super) fn grouped(value: u64) -> String {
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

/// "And" comes only before the last part. "Two hundred and five thousand" may
/// be 200 and 5,000, so a clean take never rests on it.
pub(super) fn spell(value: u64, and: bool) -> String {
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
            with_rest(
                format!("{} {name}", spell(value / unit, false)),
                value % unit,
            )
        }
    }
}
