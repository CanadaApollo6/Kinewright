//! The number rule against phrases whose value is known.
//!
//! The generator writes a number phrase and says what it means. It does not
//! use the reader. Different phrases often have the same words here, such as
//! "twenty first" for the 21st and for 20 first downs, because those are the
//! ones that could be mistaken for each other.

use super::{
    random::{grouped, spell},
    *,
};

pub(super) struct Random(u64);

impl Random {
    pub(super) fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }

    pub(super) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }

    pub(super) fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }
}

/// What was said, and one way to write it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    value: String,
    text: String,
}

fn said(value: impl Into<String>, text: impl Into<String>) -> Said {
    Said {
        value: value.into(),
        text: text.into(),
    }
}

/// Few numbers with few digits, so that different phrases collide.
const NUMBERS: [u64; 30] = [
    0, 1, 2, 3, 4, 5, 8, 10, 12, 15, 19, 20, 21, 25, 30, 90, 99, 100, 102, 105, 120, 200, 205,
    1_000, 1_005, 1_200, 2_000, 5_000, 102_000, 1_000_005,
];

/// A whole number and whether it is in words.
fn whole(random: &mut Random, value: u64) -> (String, bool) {
    match random.below(6) {
        0 | 1 => (value.to_string(), false),
        2 => (grouped(value), false),
        3 => (spell(value, false), true),
        4 => (spell(value, true), true),
        _ => (spell(value, true).replace('-', " "), true),
    }
}

/// "One hundred and two thousand", with "and" in every place English has it.
fn with_every_and(value: u64) -> String {
    let head = value / 1_000;
    if head > 100 && !head.is_multiple_of(100) && value.is_multiple_of(1_000) {
        format!(
            "{} and {} thousand",
            spell(head / 100 * 100, true),
            spell(head % 100, true)
        )
    } else {
        spell(value, true)
    }
}

fn number(random: &mut Random) -> Said {
    let value = random.pick(&NUMBERS);
    let (text, _) = whole(random, value);
    said(value.to_string(), text)
}

fn decimal(random: &mut Random) -> Said {
    let (left, right) = (
        random.pick(&[0, 1, 2, 4, 20, 100]),
        random.pick(&[1, 2, 5, 25]),
    );
    let text = if random.one_in(2) {
        format!("{left}.{right}")
    } else {
        let digits = right.to_string();
        let digits = digits
            .bytes()
            .map(|digit| spell(u64::from(digit - b'0'), false));
        format!(
            "{} point {}",
            spell(left, true),
            digits.collect::<Vec<_>>().join(" ")
        )
    };
    said(format!("{left}.{right}"), text)
}

fn signed(random: &mut Random) -> Said {
    let amount = if random.one_in(4) {
        decimal(random)
    } else {
        number(random)
    };
    let (sign, marks): (&str, &[&str]) = match random.below(3) {
        0 | 1 => (
            "-",
            &[
                "-",
                "\u{2212}",
                "\u{2013}",
                "- ",
                "\u{2212} ",
                "minus ",
                "negative ",
                "minus-",
                "-(",
            ],
        ),
        _ => ("~", &["~", "~ ", "about ", "\u{2248}", "roughly "]),
    };
    let mark = random.pick(marks);
    let close = if mark == "-(" { ")" } else { "" };
    said(
        format!("{sign}{}", amount.value),
        format!("{mark}{}{close}", amount.text),
    )
}

fn ordinal_word(text: &str) -> String {
    let start = text.rfind([' ', '-']).map_or(0, |at| at + 1);
    format!(
        "{}{}",
        &text[..start],
        super::random::order_name(&text[start..])
    )
}

fn ordinal(random: &mut Random) -> Said {
    let value = random.pick(&NUMBERS[1..]);
    let suffix = match (value % 100, value % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    let words = ordinal_word(&spell(value, random.one_in(2)));
    let text = match random.below(3) {
        0 => format!("{value}{suffix}"),
        1 => words,
        _ => words.replace('-', " "),
    };
    said(format!("{value}th"), text)
}

/// "Twenty first" as in 20 first downs.
fn counted_ordinal(random: &mut Random) -> Said {
    let (left, right) = (random.pick(&NUMBERS[1..24]), random.pick(&[1, 2, 3, 5]));
    let word = ordinal_word(&spell(right, false));
    let (text, _) = whole(random, left);
    let value = match (left, right) {
        (1, 3) => "1/3".to_owned(),
        _ => format!("{left} times {right}th"),
    };
    said(value, format!("{text} {word}"))
}

/// "Two hundred-yard" as in two runs of 100 yards.
fn counted_length(random: &mut Random) -> Said {
    let (left, right) = (
        random.pick(&NUMBERS[1..24]),
        random.pick(&[1, 5, 20, 100, 1_000, 1_000_000]),
    );
    let ((left_text, _), (right_text, _)) = (whole(random, left), whole(random, right));
    let short = right_text.strip_prefix("one ").filter(|_| random.one_in(2));
    let right_text = short.unwrap_or(&right_text).to_owned();
    said(
        format!("{left} times {right}-"),
        format!("{left_text} {right_text}"),
    )
}

fn unit(random: &mut Random) -> Said {
    let amount = if random.one_in(4) {
        decimal(random)
    } else {
        number(random)
    };
    let (unit, before, after) = random.pick(&[
        ("%", "", "%"),
        ("%", "", " percent"),
        ("%", "", " per cent"),
        ("$", "$", ""),
        ("$", "", " dollars"),
        ("$", "", "$"),
        ("$", "$ ", ""),
        ("-$", "-$", ""),
        ("-$", "$-", ""),
        ("-$", "minus $", ""),
        ("c", "", "\u{a2}"),
        ("yen", "\u{a5}", ""),
        ("\u{b0}", "", "\u{b0}"),
        ("permille", "", "\u{2030}"),
        ("foot", "", "'"),
        ("inch", "", "\""),
        ("+", "", "+"),
        ("+", "", " plus"),
        ("*", "", "*"),
    ]);
    said(
        format!("{} {unit}", amount.value),
        format!("{before}{}{after}", amount.text),
    )
}

const PARTS: [(&str, u64, u64); 10] = [
    ("1/2", 1, 2),
    ("half", 1, 2),
    ("a half", 1, 2),
    ("one half", 1, 2),
    ("a third", 1, 3),
    ("one third", 1, 3),
    ("two thirds", 2, 3),
    ("a quarter", 1, 4),
    ("three quarters", 3, 4),
    ("3/4", 3, 4),
];

fn fraction(random: &mut Random) -> Said {
    let (text, top, bottom) = random.pick(&PARTS);
    let part = format!("{top}/{bottom}");
    let (value, text) = match random.below(4) {
        0 => (part, text.to_owned()),
        1 => (
            format!("-{part}"),
            format!("{}{text}", random.pick(&["minus ", "-", "negative "])),
        ),
        _ => {
            let value = random.pick(&NUMBERS[1..24]);
            let (number, _) = whole(random, value);
            let join = random.pick(&[" and ", " and ", " ", "-", " um and "]);
            if value == 1 && text == "half" && !join.contains("and") {
                (part, format!("{number}{join}{text}"))
            } else {
                (format!("{value}+{part}"), format!("{number}{join}{text}"))
            }
        }
    };
    if random.one_in(5) {
        return said(format!("{value} million"), format!("{text} million"));
    }
    said(value, text)
}

fn scaled(random: &mut Random) -> Said {
    match random.below(4) {
        0 => {
            let value = random.pick(&[102_000, 105_000, 205_000, 1_005_000, 2_000_000]);
            said(value.to_string(), with_every_and(value))
        }
        1 => {
            let amount = number(random);
            let value = amount.value.parse::<u64>().unwrap() * 1_000_000;
            said(value.to_string(), format!("{} million", amount.text))
        }
        2 => {
            let digit = random.pick(&[1_u64, 2, 5]);
            let words = format!("one point {} million", spell(digit, false));
            let text = [format!("1.{digit} million"), words];
            said(
                (1_000_000 + digit * 100_000).to_string(),
                text[random.below(2)].clone(),
            )
        }
        _ => {
            let (value, text) = random.pick(&[
                ("few 100", "a few hundred"),
                ("100", "a hundred"),
                ("100", "hundred"),
                ("few 1000", "few thousand"),
                ("1/2 million", "half a million"),
                ("1000000", "a million"),
                ("12", "a dozen"),
                ("6", "half a dozen"),
                ("24", "two dozen"),
                ("many 1000", "thousands"),
                ("many 10000", "tens of thousands"),
                ("5 mega", "5M"),
                ("5 metres", "5m"),
            ]);
            said(value, text)
        }
    }
}

/// Digits read one by one or in pairs, times, scores and years.
fn series(random: &mut Random) -> Said {
    let (left, right) = (
        random.pick(&[1, 2, 5, 10, 19, 20]),
        random.pick(&[5, 10, 12, 20, 25, 99]),
    );
    let (one, two) = (spell(left, false), spell(right, false));
    if (left, right) == (20, 5) || (right == 5 && random.one_in(4)) {
        // English reads these words as 25 and as 1.5.
        return if left == 20 {
            said("25", format!("{one}-{two}"))
        } else {
            said(format!("{left}.{right}"), format!("{one} point {two}"))
        };
    }
    let text = match random.below(9) {
        0 => return said(format!("{left}:{right}"), format!("{left}:{right:02}")),
        1 => return said(format!("{left}:{right}"), format!("{one} {two}")),
        2 => return said(format!("{left} to {right}"), format!("{left}-{right}")),
        3 => {
            return said(
                format!("{left} to {right}"),
                format!("{left}\u{2013}{right}"),
            );
        }
        4 => return said(format!("{left} to {right}"), format!("{one}-{two}")),
        5 => return said(format!("{left} to {right}"), format!("{one}\u{2013}{two}")),
        6 => format!("{one} oh {two}"),
        7 if right > 5 => format!("{one} point {two}"),
        _ => format!("point {two}"),
    };
    said(format!("series {text}"), text)
}

fn sum(random: &mut Random) -> Said {
    let (left, right) = (number(random), number(random));
    let (name, sign) = random.pick(&[
        ("*", "*"),
        ("^", "^"),
        ("^", "**"),
        ("*", "\u{d7}"),
        ("*", "\u{b7}"),
        ("/", "/"),
        ("/", "\u{f7}"),
        ("+", "+"),
        ("-", "-"),
        ("-", "\u{2212}"),
        ("=", "="),
        ("<", "<"),
        ("~", "~"),
        ("_", "_"),
        ("\\", "\\"),
        ("|", "|"),
        ("-", "minus"),
        ("+", "plus"),
        ("#", "#"),
        ("\u{b1}", "\u{b1}"),
        ("*", "\u{1f331}"),
        ("*-", "*-"),
        ("^-", "^-"),
    ]);
    let (before, after) = random.pick(&[("", ""), (" ", " "), (" ", ""), ("", " ")]);
    let (open, close) = random.pick(&[("", ""), ("", ""), ("(", ")"), ("\"", "\"")]);
    let word = sign.is_ascii() && sign.len() > 3;
    let (before, after) = if word { (" ", " ") } else { (before, after) };
    let value = format!("{} {name} {}", left.value, right.value);
    // A minus sign before 5 and a range of two are the same marks.
    let text = format!(
        "{open}{}{close}{before}{sign}{after}{}",
        left.text, right.text
    );
    said(value, text)
}

fn item(random: &mut Random) -> Said {
    match random.below(12) {
        0..=2 => number(random),
        3 => decimal(random),
        4 => signed(random),
        5 => ordinal(random),
        6 => counted_ordinal(random),
        7 => unit(random),
        8 | 9 => fraction(random),
        10 => scaled(random),
        _ => series(random),
    }
}

/// English reads these two spoken numbers as one. The words then mean that one.
fn is_one_number(left: &str, right: &str) -> bool {
    let round = ["hundred", "thousand", "million"]
        .iter()
        .any(|word| left.ends_with(word));
    let right = right.replace('-', " ");
    let mut words = right.split(' ');
    let small = |word: &str| (0..100).any(|n| spell(n, false).split('-').any(|w| w == word));
    let last = words.next_back().unwrap_or_default().to_owned();
    round
        && words.all(small)
        && (small(&last) || PARTS.iter().any(|(part, ..)| part.ends_with(&last)))
        || (round && right.contains(" point "))
        || PARTS
            .iter()
            .any(|(part, ..)| *part == right.replace("1 ", "one "))
}

fn list(random: &mut Random) -> Said {
    let mut all = item(random);
    for _ in 0..=random.below(2) {
        let next = item(random);
        let join = random.pick(&[
            ", ",
            ", ",
            " and ",
            " and ",
            ", and ",
            "; ",
            " \u{2014} ",
            ": ",
        ]);
        if join == " and " && is_one_number(&all.text, &next.text) {
            continue;
        }
        all = said(
            format!("{} | {}", all.value, next.value),
            format!("{}{join}{}", all.text, next.text),
        );
    }
    all
}

fn phrase(random: &mut Random) -> Said {
    let mut phrase = match random.below(8) {
        0..=3 => item(random),
        4 => sum(random),
        5 => counted_length(random),
        _ => list(random),
    };
    if random.one_in(12) {
        phrase.text = phrase.text.replacen(' ', " um ", 1);
    }
    phrase
}

const FRAMES: [(&str, &str); 4] = [
    ("", " rows"),
    ("", ""),
    ("", "-yard rows"),
    ("about ", " rows"),
];
/// The frame that makes "two hundred" a count of lengths.
const LENGTH: (&str, &str) = ("", "-yard rows");

/// What the two tests below count.
#[derive(Debug, Default)]
struct Counts {
    pairs: usize,
    same: usize,
    clean: usize,
    parts: usize,
    wrong: Vec<String>,
}

/// Every phrase of one set against every phrase of another. A clean take
/// always says the same value. Only the number is looked at, because lines cut
/// from a longer sentence have a rule and a generator of their own in `cuts`.
fn compare(random: &mut Random, size: usize, counts: &mut Counts) {
    let mut set = || -> Vec<Said> {
        (0..size)
            .map(|_| {
                let Said { value, text } = phrase(random);
                let length = value.contains(" times ") && value.ends_with('-');
                let (before, mut after) = if length { LENGTH } else { random.pick(&FRAMES) };
                // "Nineteen twenty-yard rows" is never the time 19:20.
                if value.contains(':') && after == LENGTH.1 {
                    after = "";
                }
                said(
                    format!("{before}{value}").replace("about ", "~"),
                    format!("It was {before}{text}{after}."),
                )
            })
            .collect()
    };
    let (written, spoken) = (set(), set());
    let join = |set: &[Said], end: &str| {
        let texts: Vec<_> = set.iter().map(|said| said.text.as_str()).collect();
        texts.join(end)
    };
    let script = plain(&join(&written, "\n"));
    assert_eq!(script.lines.len(), size);
    let transcripts = [transcript(1, &join(&spoken, " "))];
    // The sentence that each word belongs to.
    let sentences: Vec<usize> = (0..)
        .zip(&spoken)
        .flat_map(|(at, said)| said.text.split(' ').map(move |_| at))
        .collect();
    let search =
        TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
    for (said, found) in written.iter().zip(search.lines()) {
        assert!(found.complete);
        for (_, words) in certain(found) {
            let heard = &spoken[sentences[words.start]];
            if said.value != heard.value {
                counts.wrong.push(format!("{said:?} matches {heard:?}"));
            }
            counts.clean += 1;
        }
        counts.same += spoken.iter().filter(|h| h.value == said.value).count();
    }
    counts.pairs += size * size;
}

/// A line with only some of the words of a phrase never has a certain number. A
/// degree sign is the ordinary word "degrees", so a phrase ends there.
fn cut(random: &mut Random, counts: &mut Counts) {
    let Said { text, .. } = phrase(random);
    if text.contains('\u{b0}') {
        return;
    }
    let words: Vec<&str> = text.split(' ').collect();
    let transcripts = [transcript(1, &format!("We saw {text} rows win"))];
    for (from, to) in
        (0..words.len()).flat_map(|from| (from + 1..=words.len()).map(move |to| (from, to)))
    {
        let part = &words[from..to];
        let small = |word: &&str| {
            matches!(*word, "um" | "and" | "a") || !word.contains(char::is_alphanumeric)
        };
        if part.len() == words.len() || part.iter().all(small) {
            continue;
        }
        let before = if from == 0 { "We saw " } else { "" };
        let after = if to == words.len() { " rows win" } else { "" };
        let line = format!("{before}{}{after}", part.join(" "));
        let script = plain(&line);
        let search =
            TakeSearch::new(&script, recordings(&transcripts), SearchLimits::default()).unwrap();
        if search
            .lines()
            .iter()
            .any(|found| !certain(found).is_empty())
        {
            counts
                .wrong
                .push(format!("{line:?} is offered in {text:?}"));
        }
        counts.parts += 1;
    }
}

/// `KINEWRIGHT_NUMBER_ROUNDS` runs more than the usual round, and
/// `KINEWRIGHT_NUMBER_SEED` other phrases.
pub(super) fn settings() -> (u64, Random) {
    let setting = |name: &str| std::env::var(name).ok()?.parse::<u64>().ok();
    let rounds = setting("KINEWRIGHT_NUMBER_ROUNDS").unwrap_or(1);
    (
        rounds,
        Random(setting("KINEWRIGHT_NUMBER_SEED").unwrap_or(0x5eed)),
    )
}

#[test]
fn a_clean_take_never_changes_or_cuts_a_number() {
    let (rounds, mut random) = settings();
    let mut counts = Counts::default();
    for _ in 0..rounds {
        compare(&mut random, 400, &mut counts);
        for _ in 0..200 {
            cut(&mut random, &mut counts);
        }
    }
    let Counts {
        pairs,
        same,
        clean,
        parts,
        wrong,
    } = &counts;
    println!(
        "{pairs} pairs, {same} of one value, {clean} clean takes, {parts} parts, {} wrong",
        wrong.len()
    );
    assert!(wrong.is_empty(), "{:#?}", &wrong[..wrong.len().min(100)]);
    assert!(*clean > 0);
}
