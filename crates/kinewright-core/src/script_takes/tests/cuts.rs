//! Takes cut out of a longer sentence. Words left out beside a take can change
//! what it says, so such a take is never a clean one, whatever the words are.

use super::{
    numbers::{self, Random},
    random::spell,
    *,
};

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

#[test]
fn only_a_sure_sentence_end_or_the_recording_closes_an_edge() {
    const LINE: &str = "The crowd left.";
    const FIVE: &str = "5 people left.";
    let closed = [
        (LINE, "The crowd left"),
        (LINE, "Um, the crowd left, uh"),
        (LINE, "Done. The crowd left. Then it rained."),
        (LINE, "Done! The crowd left! Then it rained."),
        (LINE, "Done? The crowd left? Then it rained."),
        (LINE, "Done. Um, uh, the crowd left, um. Then it rained."),
        (
            LINE,
            "He said \"done.\" \"The crowd left.\" (Then it rained.)",
        ),
        (LINE, "We won 24-17. The crowd left. 5 came back."),
        (LINE, "That was in 1999. The crowd left."),
        (LINE, "It rose 18%. The crowd left."),
        (LINE, "Go to example.com. The crowd left."),
        (LINE, "It was on TV. The crowd left."),
        (LINE, "Oh no. The crowd left."),
        (FIVE, "We won. 5 people left."),
    ];
    for (line, heard) in closed {
        let (take, _) = first_take(line, heard);
        assert!(take.is_clean(), "{heard}");
    }
    let open_before = [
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
    ];
    for (line, heard) in open_before {
        let (take, _) = first_take(line, heard);
        assert_eq!((take.cut_before, take.cut_after), (true, false), "{heard}");
    }
    for after in [
        ", then it rained.",
        "... Then it rained.",
        ". then it rained.",
        " <900> Then it rained.",
        " um then it rained.",
    ] {
        let (take, _) = first_take(LINE, &format!("The crowd left{after}"));
        assert_eq!((take.cut_before, take.cut_after), (false, true), "{after}");
    }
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

#[test]
fn a_whole_neighbouring_line_of_three_words_closes_an_edge() {
    let script = "We won ten.\nThe crowd left early.\nHalf.\nThen it rained.";
    let whole = (false, false);
    assert_eq!(
        cuts(
            script,
            "we won ten um the crowd left early half then it rained"
        ),
        // "Half" is whole, and too short to prove that the script goes on.
        [[whole], [(false, true)], [whole], [(true, false)]]
    );
    // The line after next, the same line, part of a neighbour, a neighbour
    // with other words between, and one on the wrong side.
    for (heard, line, sides) in [
        ("we won ten then it rained", 0, vec![(false, true)]),
        (
            "we won ten we won ten",
            0,
            vec![(false, true), (true, false)],
        ),
        ("we won ten the crowd left early", 0, vec![(false, false)]),
        ("we won ten the crowd left", 0, vec![(false, true)]),
        ("won ten the crowd left early", 1, vec![(true, false)]),
        (
            "we won ten and the crowd left early",
            1,
            vec![(true, false)],
        ),
        ("the crowd left early we won ten", 1, vec![(false, true)]),
    ] {
        assert_eq!(cuts(script, heard)[line], sides, "{heard}");
    }
    // The next line is there, but its number runs on.
    assert_eq!(
        cuts(
            "The crowd left.\nWe won two.",
            "the crowd left we won two and a half"
        ),
        [[(false, true)], [(false, true)]]
    );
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
    let transcripts = [transcript(
        1,
        "we won ten the crowd left then it rained we drove home",
    )];
    let search = |wanted| {
        let recordings = recordings(&transcripts);
        TakeSearch::of_lines(&script, wanted, recordings, SearchLimits::default()).unwrap()
    };
    let all = search(0..4);
    assert!((all.lines().iter()).all(|line| line.takes[0].is_clean()));
    for line in 0..4 {
        assert_eq!(search(line..line + 1).lines()[line], all.lines()[line]);
    }
    assert!(!search(0..1).lines()[3].complete);

    // The lines around the wanted one get only what is left of the limit.
    let limits = SearchLimits {
        comparisons: 4,
        ..SearchLimits::default()
    };
    let few = TakeSearch::of_lines(&script, 1..2, recordings(&transcripts), limits).unwrap();
    assert!(few.lines()[1].complete && !few.lines()[0].complete);
    assert_eq!(few.lines()[1].takes.len(), 1);
    assert!(few.lines()[1].takes[0].cut_before);
}

/// Common words. The generator adds invented ones and numbers.
const COMMON: &str = "the a an of and or but to in on at by for from with without not no never \
    none all every each some any most many much more less few half twice double third quarter \
    dozen couple pair part rest over under up down out off about around nearly almost only just \
    even still also than then so if when while because though until after before since again \
    except besides plus minus times per he she it we they you who which that this these those \
    is was were be been has had have do did does can could will would should may might must \
    says said think thought know knew want wanted need needed left won lost ran ate took gave \
    came went made got saw heard told asked crowd player players friend friends people price \
    coffee cup cups lap loaf apple apples hour hours minute minutes second seconds year years \
    degree degrees dollar dollars cent cents percent mile miles foot feet inch inches game games \
    team early late longer below above high low big small first last next other same new old \
    hardly barely maybe perhaps nobody nothing nowhere neither nor unless instead";
const NUMBERS: [&str; 16] = [
    "5", "50", "1,012", "$5", "$1.5", "18%", "1/2", "24-17", "6:30", "4K", "21st", "-3", "2024",
    "#1", "4.5", "90s",
];
const SOFT: [&str; 8] = ["", "", "", ",", ";", ":", " \u{2014}", "-"];
/// Marks and abbreviations that may stand inside a sentence, before a capital.
const DOUBTFUL: [&str; 8] = [
    "Dr.",
    "Mt.",
    "J.",
    "p.m.",
    "U.S.",
    "Prof.",
    "well...",
    "well\u{2026}",
];

fn word(random: &mut Random, common: &[&str]) -> String {
    match random.below(8) {
        0..=3 => random.pick(common).to_owned(),
        4 => random.pick(&NUMBERS).to_owned(),
        5 => {
            let value = u64::try_from(random.below(130)).unwrap();
            spell(value, false).split(' ').next().unwrap().to_owned()
        }
        _ => (0..2 + random.below(3))
            .flat_map(|_| [random.pick(b"bdfgklmnprstvz"), random.pick(b"aeiou")])
            .map(char::from)
            .collect(),
    }
}

/// One word of a generated recording and what the generator knows about it.
#[derive(Clone, Debug)]
struct Sound {
    text: String,
    /// The generator ended a sentence here.
    ends: bool,
}

impl Sound {
    fn is_filler(&self) -> bool {
        matches!(bare(&self.text).as_str(), "um" | "uh")
    }
}

fn bare(text: &str) -> String {
    text.trim_matches(|c: char| ",;:.!?\u{2014}\u{2026}-".contains(c))
        .to_lowercase()
}

#[derive(Default)]
struct Speech(Vec<Sound>);

impl Speech {
    /// Add words after a mark, and now and then a hesitation or a pause.
    fn say(&mut self, words: &[String], random: &mut Random) {
        for (at, word) in words.iter().enumerate() {
            let opens = self.0.last().is_none_or(|last| last.ends);
            if at == 0 && random.one_in(4) {
                for count in 0..=random.below(3) {
                    let filler = random.pick(&["um", "uh"]);
                    let first = opens && count == 0;
                    self.add(&if first {
                        capital(filler)
                    } else {
                        filler.to_owned()
                    });
                }
            }
            if at == 0 && !opens && random.one_in(8) {
                // A capital that proves nothing.
                self.add(random.pick(&DOUBTFUL));
                self.add(&capital(word));
            } else if opens {
                self.add(&capital(word));
            } else {
                self.add(word);
            }
        }
    }

    fn add(&mut self, text: &str) {
        self.0.push(Sound {
            text: text.to_owned(),
            ends: false,
        });
    }

    fn soften(&mut self, random: &mut Random) {
        if let Some(last) = self.0.last_mut().filter(|last| !last.ends) {
            last.text += random.pick(&SOFT).trim();
        }
    }

    /// End the sentence in a way that leaves no doubt.
    fn end(&mut self, random: &mut Random) {
        let Some(last) = self.0.last_mut() else {
            return;
        };
        let word = bare(&last.text);
        let plain = word.len() > 1 && word != "no" && word.chars().all(char::is_alphabetic);
        let mark = if plain {
            random.pick(&[".", ".", "!", "?"])
        } else {
            random.pick(&["!", "?"])
        };
        last.text = last
            .text
            .trim_end_matches(['.', '\u{2026}', '-'])
            .to_owned()
            + mark;
        last.ends = true;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Edge {
    /// The recording or a sentence ends, by what the generator put there.
    End,
    /// The whole neighbouring line stands there.
    Neighbour,
    Open,
}

/// The rule once more, word by word, from what the generator knows.
fn edge(words: &[Sound], neighbour: Option<&Vec<String>>, forward: bool) -> Edge {
    let word = |at: usize| &words[if forward { at } else { words.len() - 1 - at }];
    let mut at = 0;
    loop {
        if at == words.len() || (!forward && word(at).ends) {
            return Edge::End;
        }
        if let Some(line) = neighbour.filter(|line| at + line.len() <= words.len()) {
            let place = |n: usize| if forward { n } else { line.len() - 1 - n };
            if (0..line.len()).all(|n| bare(&word(at + n).text) == bare(&line[place(n)])) {
                return Edge::Neighbour;
            }
        }
        if !word(at).is_filler() {
            return Edge::Open;
        }
        if forward && word(at).ends {
            return Edge::End;
        }
        at += 1;
    }
}

#[derive(Debug, Default)]
struct Counts {
    recordings: usize,
    takes: usize,
    cut: usize,
    ended: usize,
    neighbours: usize,
    clean: usize,
    wrong: Vec<String>,
}

/// Words beside the middle line: none, any words, part of a neighbouring line,
/// a repeated start or end of the line itself, or the whole neighbour.
fn beside(random: &mut Random, common: &[&str], line: &[String], near: &[String]) -> Vec<String> {
    match random.below(8) {
        0 | 1 => Vec::new(),
        2 => near.to_vec(),
        3 => near[..random.below(near.len())].to_vec(),
        4 => near[random.below(near.len())..].to_vec(),
        5 => line[..=random.below(line.len())].to_vec(),
        _ => (0..=random.below(6))
            .map(|_| word(random, common))
            .collect(),
    }
}

/// Three script lines, a recording of the middle one with words around it, and
/// which words that line has.
fn invent(random: &mut Random, common: &[&str]) -> ([Vec<String>; 3], Vec<Sound>, Range<usize>) {
    let lines: [Vec<String>; 3] = std::array::from_fn(|_| {
        let length = 1 + random.below(8);
        (0..length).map(|_| word(random, common)).collect()
    });
    let mut speech = Speech::default();
    if random.one_in(2) {
        speech.say(&lines[random.below(3)], random);
        speech.end(random);
    }
    let before = beside(random, common, &lines[1], &lines[0]);
    speech.say(&before, random);
    speech.soften(random);
    speech.say(&lines[1], random);
    let place = speech.0.len() - lines[1].len()..speech.0.len();
    let after = beside(random, common, &lines[1], &lines[2]);
    if !after.is_empty() {
        speech.soften(random);
        speech.say(&after, random);
    }
    if random.one_in(2) {
        speech.end(random);
        speech.say(&lines[random.below(3)], random);
    }
    (lines, speech.0, place)
}

/// Words that can be part of a number phrase, or of one written word with the
/// word beside them. A take that ends inside a number has an uncertain number.
fn is_numeric(word: &str) -> bool {
    const SMALL: [&str; 26] = [
        "a", "an", "and", "of", "about", "around", "nearly", "almost", "minus", "plus", "per",
        "cent", "percent", "dollar", "dollars", "half", "third", "quarter", "dozen", "couple",
        "few", "first", "second", "point", "not", "no",
    ];
    let word = bare(word);
    word.contains(char::is_numeric)
        || SMALL.contains(&word.as_str())
        || (0..130).any(|n| {
            spell(n, false)
                .split([' ', '-'])
                .any(|part| word.starts_with(part))
        })
}

fn check(random: &mut Random, common: &[&str], counts: &mut Counts) {
    let (lines, words, place) = invent(random, common);
    let texts: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    // Long and short pauses anywhere. None of them may matter.
    let heard: Vec<_> = (texts.iter())
        .flat_map(|&text| [["", "", "<9>", "<900>"][random.below(4)], text])
        .collect();
    let heard = heard.join(" ");
    let script = lines.each_ref().map(|line| line.join(" ") + "!").join("\n");
    let read = plain(&script);
    assert_eq!(read.lines.len(), 3, "{script}");
    let transcripts = [transcript(1, &heard)];
    let search = TakeSearch::new(&read, recordings(&transcripts), SearchLimits::default()).unwrap();
    let mut wrong = |what: String| {
        counts
            .wrong
            .push(format!("{what}: {script:?} in {heard:?}"));
    };
    counts.recordings += 1;
    // "Twenty | five" is heard as 25, and then the line is not there.
    let merges = |at: usize| {
        (1..texts.len()).contains(&at) && { is_numeric(texts[at - 1]) && is_numeric(texts[at]) }
    };
    let found = search.lines()[1]
        .takes
        .iter()
        .any(|take| take.words == place);
    if !found && !merges(place.start) && !merges(place.end) {
        wrong("no take".to_owned());
    }
    for (line, found) in search.lines().iter().enumerate() {
        for take in &found.takes {
            let near = [
                line.checked_sub(1).map(|at| &lines[at]),
                lines.get(line + 1),
            ];
            let after = if words[take.words.end - 1].ends {
                Edge::End
            } else {
                edge(&words[take.words.end..], near[1], true)
            };
            let sides = [edge(&words[..take.words.start], near[0], false), after];
            let cut = [take.cut_before, take.cut_after];
            let facts = search.facts(line, take);
            let left_out = [facts.left_out_before, facts.left_out_after];
            for at in 0..2 {
                let right = match (&sides[at], near[at]) {
                    (Edge::Open, _) => cut[at],
                    (Edge::End, _) => !cut[at],
                    (Edge::Neighbour, Some(near)) if near.len() < 3 => cut[at],
                    // Its number may be unclear, and then it proves nothing.
                    (Edge::Neighbour, near) => {
                        !cut[at] || near.is_some_and(|near| near.iter().any(|w| is_numeric(w)))
                    }
                };
                if !right || cut[at] != left_out[at].is_some() {
                    wrong(format!(
                        "line {line} {:?} side {at} {:?}",
                        take.words, sides[at]
                    ));
                }
                counts.cut += usize::from(cut[at]);
                counts.ended += usize::from(sides[at] == Edge::End);
                counts.neighbours += usize::from(sides[at] == Edge::Neighbour && !cut[at]);
            }
            counts.takes += 1;
            counts.clean += usize::from(take.is_clean());
            // Between two ends, a take is as good as the line on its own.
            if sides == [Edge::End, Edge::End]
                && take.is_clean() != alone(&read, line, &texts[take.words.clone()].join(" "))
            {
                wrong(format!("line {line} {:?} alone", take.words));
            }
        }
    }
}

/// Whether a recording of just these words is a clean take of the line.
fn alone(script: &Script, line: usize, heard: &str) -> bool {
    let transcripts = [transcript(1, heard)];
    let search =
        TakeSearch::new(script, recordings(&transcripts), SearchLimits::default()).unwrap();
    let whole = 0..heard.split(' ').count();
    let mut takes = search.lines()[line].takes.iter();
    let take = takes.find(|take| take.words == whole).unwrap();
    assert!(!take.cut_before && !take.cut_after);
    take.is_clean()
}

/// `KINEWRIGHT_NUMBER_ROUNDS` and `KINEWRIGHT_NUMBER_SEED` apply here too.
#[test]
fn a_clean_take_never_leaves_out_part_of_its_sentence() {
    let common: Vec<_> = COMMON.split_whitespace().collect();
    let (rounds, mut random) = numbers::settings();
    let mut counts = Counts::default();
    for _ in 0..rounds * 10_000 {
        check(&mut random, &common, &mut counts);
    }
    let Counts {
        recordings,
        takes,
        cut,
        ended,
        neighbours,
        clean,
        wrong,
    } = &counts;
    println!(
        "{recordings} recordings, {takes} takes, {clean} clean; edges: {cut} cut, {ended} at an \
         end, {neighbours} at a neighbouring line; {} wrong",
        wrong.len()
    );
    assert!(wrong.is_empty(), "{:#?}", &wrong[..wrong.len().min(20)]);
    assert!(*cut > 0 && *neighbours > 0 && *clean > 0);
}
