//! Ordinary spoken sentences with numbers, each with a likely recognition of
//! the same words. They measure what the care with numbers costs. The
//! sentences are invented for these tests.

use super::*;

const SENTENCES: [(&str, &str); 60] = [
    // American football.
    (
        "He caught 104 passes for 1,012 yards.",
        "He caught 104 passes for 1,012 yards.",
    ),
    (
        "He caught one hundred and four passes.",
        "He caught 104 passes.",
    ),
    ("He ran a 4.5 forty.", "He ran a 4.5 40."),
    ("It was third and long.", "It was third and long."),
    (
        "On third and 8, they threw.",
        "On third and eight, they threw.",
    ),
    ("It's first and ten.", "It's first and 10."),
    (
        "They punted on 4th and 1.",
        "They punted on fourth and one.",
    ),
    (
        "In the 2024 season he sat out.",
        "In the 2024 season, he sat out.",
    ),
    (
        "He scored twenty-one touchdowns.",
        "He scored 21 touchdowns.",
    ),
    ("They won 24-17.", "They won 24-17."),
    ("They won 24 to 17.", "They won twenty-four to seventeen."),
    ("A 10-7 record is not bad.", "A 10-7 record is not bad."),
    ("They went 13 and 4.", "They went thirteen and four."),
    (
        "He threw for 4,183 yards and 33 touchdowns.",
        "He threw for 4,183 yards and 33 touchdowns.",
    ),
    ("He had two 100-yard games.", "He had two 100-yard games."),
    (
        "A 52-yard field goal won it.",
        "A 52 yard field goal won it.",
    ),
    (
        "They led by three at the half.",
        "They led by 3 at the half.",
    ),
    (
        "In the fourth quarter it fell apart.",
        "In the 4th quarter, it fell apart.",
    ),
    (
        "He completed 67.5% of his passes.",
        "He completed 67.5 percent of his passes.",
    ),
    (
        "He was the first overall pick in 2011.",
        "He was the first overall pick in 2011.",
    ),
    ("The 49ers ran it 35 times.", "The 49ers ran it 35 times."),
    ("They had 20 first downs.", "They had 20 first downs."),
    (
        "He averaged 5.4 yards per carry.",
        "He averaged five point four yards per carry.",
    ),
    ("She wears number 80.", "She wears number eighty."),
    (
        "That is two and a half sacks a game.",
        "That is two and a half sacks a game.",
    ),
    ("They play a 3-4 defense.", "They play a 3-4 defense."),
    (
        "The first two drives stalled.",
        "The first two drives stalled.",
    ),
    (
        "He lost 7 yards on 2nd down.",
        "He lost seven yards on second down.",
    ),
    (
        "There were 1:52 left on the clock.",
        "There were 1:52 left on the clock.",
    ),
    ("About 70,000 people came.", "About 70,000 people came."),
    // A person talking to a camera.
    ("I bought this for $50.", "I bought this for 50 dollars."),
    ("It costs $1.5 million.", "It costs 1.5 million dollars."),
    ("Half of you will skip this.", "Half of you will skip this."),
    (
        "Here are 5 things I learned.",
        "Here are five things I learned.",
    ),
    (
        "Number one, buy a good microphone.",
        "Number one, buy a good microphone.",
    ),
    ("I waited 30 seconds.", "I waited thirty seconds."),
    ("It is a 30-second clip.", "It is a 30 second clip."),
    ("I shoot in 4K at 60 frames.", "I shoot in 4K at 60 frames."),
    ("That was in 1999.", "That was in 1999."),
    (
        "Back in the 90s this was normal.",
        "Back in the 90s, this was normal.",
    ),
    ("One of my friends called.", "One of my friends called."),
    ("We need two or three more.", "We need two or three more."),
    ("It takes a hundred hours.", "It takes 100 hours."),
    (
        "It takes a couple hundred hours.",
        "It takes a couple hundred hours.",
    ),
    ("I ate half a dozen eggs.", "I ate half a dozen eggs."),
    ("Two thirds of them agreed.", "Two-thirds of them agreed."),
    (
        "Thousands of people watched.",
        "Thousands of people watched.",
    ),
    ("I woke up at 6:30.", "I woke up at 6:30."),
    ("It was minus 20 outside.", "It was minus twenty outside."),
    (
        "Between 10 and 15 people wrote.",
        "Between ten and fifteen people wrote.",
    ),
    (
        "Try chapters 1, 2, and 3.",
        "Try chapters one, two, and three.",
    ),
    ("On May 5th, 2023, I quit.", "On May 5th, 2023, I quit."),
    ("In 2020, five of us moved.", "In 2020, five of us moved."),
    ("This is the second one.", "This is the second one."),
    ("It is a two-minute read.", "It is a 2-minute read."),
    (
        "There are over 200 comments.",
        "There are over two hundred comments.",
    ),
    (
        "We grew 100% in 12 months.",
        "We grew one hundred percent in twelve months.",
    ),
    ("The odds are fifty-fifty.", "The odds are 50-50."),
    (
        "My great hope \u{2014} 3 days off.",
        "My great hope, three days off.",
    ),
    ("I read twenty-five pages a day.", "I read 25 pages a day."),
];

#[test]
fn ordinary_sentences_with_numbers_are_clean_takes() {
    let unclear: Vec<_> = SENTENCES
        .iter()
        .filter(|(written, heard)| !matches(written, heard))
        .collect();
    println!(
        "{} of {} are clean",
        SENTENCES.len() - unclear.len(),
        SENTENCES.len()
    );
    // A score and two words are never compared, so this one has no take at all.
    assert_eq!(
        unclear,
        [&("The odds are fifty-fifty.", "The odds are 50-50.")]
    );
}

/// Two sentences that a speaker may record apart are two script lines.
#[test]
fn a_script_splits_after_a_short_word_that_is_no_title() {
    for script in [
        "He played in the SEC. The scouts noticed.",
        "Talk to HR. They will help.",
        "We start at 8 EST. Be on time.",
        "Wait a sec. Look at this.",
        "We sat. 5 minutes passed.",
        "Stay out of the sun. 5 minutes is enough.",
        "He said no. Then he left.",
        "Go to example.com. The crowd left.",
    ] {
        assert_eq!(plain(script).lines.len(), 2, "{script}");
    }
    for script in [
        "Dr. Reed left.",
        "No. 5 left.",
        "J. Reed left.",
        "He has a Ph.D. Reed has none.",
        "At 6 p.m. Reed left.",
        "Lt.Col. Reed left.",
    ] {
        assert_eq!(plain(script).lines.len(), 1, "{script}");
    }
}
