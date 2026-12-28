//! Synthetic words, invented for these tests.

use kinewright_core::{MediaKind, Rational, TranscriptWord};

use super::*;

fn asset(id: u64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("take-{id}.mp4").into(),
        name: format!("take-{id}"),
        duration: TimeCode(1_000_000),
        fps: Rational::new(30, 1).unwrap(),
        kind: MediaKind::AudioVideo,
        resolution: Some((320, 180)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// Eight frames for each word and two between them.
fn heard(id: u64, text: &str) -> TranscriptStatus {
    let words = (0..)
        .zip(text.split_whitespace())
        .map(|(at, text)| TranscriptWord {
            text: text.to_owned(),
            source_start: TimeCode(at * 10),
            source_end: TimeCode(at * 10 + 8),
            speaker: None,
        })
        .collect();
    TranscriptStatus::Ready(Arc::new(AssetTranscript {
        asset: AssetId(id),
        content_sha256: format!("synthetic-{id}"),
        source_fps: Rational::new(30, 1).unwrap(),
        words,
    }))
}

fn request(script: &str) -> Request {
    Request {
        expected_revision: TimelineRevision(0),
        script: script.to_owned(),
        format: ScriptFormat::PlainText,
        asset_ids: Vec::new(),
        passages: Vec::new(),
        lines: None,
        cursor: None,
    }
}

fn ask(request: &Request, statuses: &[TranscriptStatus]) -> Result<(String, Value), String> {
    let assets: Vec<_> = (1..).take(statuses.len()).map(asset).collect();
    let sources: Vec<_> = assets
        .iter()
        .zip(statuses)
        .map(|(asset, status)| Source::new(asset, status.clone()))
        .collect();
    reply(request, TimelineRevision(0), &sources)
}

#[test]
fn every_take_arrives_once_over_bounded_pages() {
    // Line 1 is repeated 300 times, and 60 other lines are each spoken twice.
    let other = |n: usize| format!("The gardener waters long row number {n} in the morning.");
    let mut script = String::from("Water the seeds.\n");
    let mut spoken = "Water the seeds. ".repeat(300);
    for n in 1..=60 {
        script.push_str(&other(n));
        script.push('\n');
        spoken.push_str(&[other(n), other(n), String::new()].join(" "));
    }
    let statuses = [heard(1, &spoken)];
    let mut request = request(&script);
    let mut takes = vec![Vec::new(); 61];
    let mut pages = 0;
    loop {
        let (text, body) = ask(&request, &statuses).unwrap();
        assert!(text.len() + body.to_string().len() < 64 * 1024);
        assert_eq!(body["summary"]["takes_found"], 61);
        for line in body["lines"].as_array().unwrap() {
            let number = usize::try_from(line["line"].as_u64().unwrap()).unwrap();
            for take in line["takes"].as_array().unwrap() {
                takes[number - 1].push(take["take"].as_u64().unwrap());
            }
        }
        pages += 1;
        let Some(cursor) = body["next_cursor"].as_str() else {
            break;
        };
        request.cursor = Some(cursor.to_owned());
    }
    assert!(pages > 2, "{pages}");
    assert_eq!(takes[0], (1..=300).collect::<Vec<_>>());
    assert!(takes[1..].iter().all(|takes| takes == &[1, 2]));
}

#[test]
fn a_recording_without_a_transcript_is_named_and_nothing_is_called_missing() {
    let request = request("Water the seeds.\nClose the gate.");
    let ready = heard(1, "Water the seeds.");
    let (text, body) = ask(&request, &[ready.clone(), TranscriptStatus::NotRequested]).unwrap();
    assert!(text.contains("No transcript for asset 2"), "{text}");
    assert_eq!(body["recordings"][0]["searched"], true);
    assert_eq!(body["recordings"][1]["asset_id"], 2);
    assert_eq!(body["recordings"][1]["searched"], false);
    assert_eq!(body["summary"]["no_complete_take"], json!([]));
    assert_eq!(body["summary"]["search_incomplete"], json!([2]));
    assert_eq!(body["lines"][0]["state"], "takes_found");
    assert_eq!(body["lines"][0]["more_takes_possible"], true);

    // Silence is a finished transcript, so the same line is now missing.
    let (_, body) = ask(&request, &[ready, TranscriptStatus::NoSpeech]).unwrap();
    assert_eq!(body["summary"]["no_complete_take"], json!([2]));
    assert_eq!(body["lines"][0]["more_takes_possible"], Value::Null);
}

#[test]
fn a_wrong_number_is_explained_and_never_listed_as_a_take() {
    let statuses = [heard(
        1,
        "It grew eighty percent. We picked eighteen twelve were ripe.",
    )];
    let (_, body) = ask(&request("It grew 18%.\nWe picked 18."), &statuses).unwrap();
    let wrong = &body["lines"][0];
    assert_eq!(wrong["state"], "no_complete_take");
    assert_eq!(wrong["takes"], Value::Null);
    assert_eq!(
        wrong["near_misses_not_usable"][0]["differences"],
        json!([{"kind": "different", "script": "18%.", "heard": "eighty percent.", "critical": "number"}])
    );
    let uncertain = &body["lines"][1];
    assert_eq!(uncertain["state"], "only_uncertain_takes");
    assert_eq!(uncertain["takes"], Value::Null);
    let take = &uncertain["uncertain_takes"][0];
    assert_eq!(take["heard"], "We picked eighteen");
    assert_eq!(
        take["reasons"],
        json!(["cut_from_longer_sentence", "number_uncertain"])
    );
    assert_eq!(take["after"]["left_out"], "twelve were ripe.");
}

#[test]
fn the_first_longest_gap_names_its_words_on_the_recording_clock() {
    let mut recording = asset(1);
    recording.fps = Rational::new(24_000, 1_001).unwrap();
    let TranscriptStatus::Ready(mut transcript) = heard(1, "Start here. We wait here.") else {
        unreachable!()
    };
    Arc::make_mut(&mut transcript).source_fps = recording.fps;
    let read = |data| {
        let sources = [Source::new(&recording, TranscriptStatus::Ready(data))];
        let (_, body) = reply(&request("We wait here."), TimelineRevision(0), &sources).unwrap();
        body["lines"][0]["takes"][0].clone()
    };
    let take = read(transcript.clone());
    assert_eq!(take["duration"], 28);
    assert_eq!(take["duration_ms"], 1168);
    assert_eq!(take["longest_pause"], 2);
    assert_eq!(
        take["gap"],
        json!({
            "left_index": 2, "left": "We", "right": "wait", "start": 28, "end": 30, "ms": 83
        })
    );

    // Touching words can share a frame. The later gap still measures two frames.
    Arc::make_mut(&mut transcript).words[2].source_end = TimeCode(31);
    let rounded = read(transcript.clone());
    assert_eq!(rounded["duration_ms"], 1168);
    assert_eq!(rounded["gap"]["left_index"], 3);
    assert_eq!(rounded["gap"]["ms"], 83);

    // Sharing two frames cannot be explained by boundary rounding.
    Arc::make_mut(&mut transcript).words[2].source_end = TimeCode(32);
    let overlap = read(transcript.clone());
    assert_eq!(overlap["check"], json!(["word_times"]));
    assert_eq!(overlap.get("duration_ms"), Some(&Value::Null));
    assert_eq!(overlap.get("gap"), Some(&Value::Null));

    let words = &mut Arc::make_mut(&mut transcript).words;
    words[2].source_end = TimeCode(30);
    words[3].source_end = TimeCode(40);
    let touching = read(transcript);
    assert_eq!(touching["duration_ms"], 1168);
    assert_eq!(touching.get("gap"), Some(&Value::Null));
}

#[test]
fn the_two_edges_of_a_take_distinguish_rounding_from_overlap() {
    let read = |starts: [i64; 5]| {
        let TranscriptStatus::Ready(mut transcript) = heard(1, "So. Wait for it. Now.") else {
            unreachable!()
        };
        for (word, start) in Arc::make_mut(&mut transcript).words.iter_mut().zip(starts) {
            word.source_start = TimeCode(start);
            word.source_end = TimeCode(start + 8);
        }
        let (_, body) = ask(
            &request("Wait for it."),
            &[TranscriptStatus::Ready(transcript)],
        )
        .unwrap();
        body["lines"][0]["takes"][0].clone()
    };
    let rounded = read([10, 17, 24, 40, 47]);
    assert!(rounded.get("check").is_none());
    assert_eq!(rounded["gap"]["ms"], 267);
    assert_eq!(
        (&rounded["before"]["gap"], &rounded["after"]["gap"]),
        (&json!(0), &json!(0))
    );

    let overlap = read([11, 17, 24, 40, 46]);
    assert_eq!(overlap["check"], json!(["word_times"]));
    assert_eq!(overlap["before"]["gap"], -2);
    assert_eq!(overlap["after"]["gap"], -2);
}

#[test]
fn a_clipped_gap_label_keeps_the_original_word_index_and_boundaries() {
    let word = "a".repeat(80);
    let line = format!("{word} now.");
    let (_, body) = ask(&request(&line), &[heard(1, &line)]).unwrap();
    let gap = &body["lines"][0]["takes"][0]["gap"];
    assert_eq!(gap["clipped"], true);
    assert_eq!(gap["left"], format!("{}…", "a".repeat(32)));
    assert_eq!(gap["left_index"], 0);
    assert_eq!(gap["start"], 8);
    assert_eq!(gap["end"], 10);
}

#[test]
fn a_changed_recording_cannot_supply_an_alternative_or_continue_a_page() {
    let mut recording = asset(1);
    let mut query = request(&"Wait here.\n".repeat(20));
    // Keep searchability and transcript status fixed across the metadata changes.
    let run = |query: &Request, asset: &MediaAsset| {
        let source = Source::new(asset, TranscriptStatus::NoSpeech);
        reply(query, TimelineRevision(0), &[source])
    };
    let (_, body) = run(&query, &recording).unwrap();
    query.cursor = Some(body["next_cursor"].as_str().unwrap().to_string());
    assert!(run(&query, &recording).is_ok());
    recording.duration = TimeCode(17);
    assert!(run(&query, &recording).is_err());

    let mut replaced = asset(1);
    replaced.source_fingerprint.content_sha256 = Some("replaced".into());
    let mut retimed = asset(1);
    retimed.fps = Rational::new(24, 1).unwrap();
    for other in [replaced, retimed] {
        assert!(run(&query, &other).is_err());
        let source = Source::new(&other, heard(1, "Wait here."));
        let (_, page) = reply(&request("Wait here."), TimelineRevision(0), &[source]).unwrap();
        assert_eq!(page["recordings"][0]["searched"], false);
        assert_eq!(page["lines"][0]["state"], "search_incomplete");
        assert_eq!(page["lines"][0]["takes_total"], 0);
    }
}

#[test]
fn recording_statuses_and_the_whole_script_summary_leave_room_for_gap_evidence() {
    let script = format!("Wait here.\n{}", "Other.\n".repeat(1999));
    let mut statuses = vec![heard(1, &"Wait here. ".repeat(200))];
    statuses.resize(32, TranscriptStatus::Failed("🛑".repeat(160)));
    let mut query = request(&script);
    let (text, body) = ask(&query, &statuses).unwrap();
    let line = &body["lines"][0];
    assert_eq!(line["clean_total"], 200);
    assert_eq!(line["more_takes_possible"], true);
    assert_eq!(line["takes"][0]["gap"]["ms"], 67);
    let count = line["takes"].as_array().unwrap().len();
    query.cursor = Some(body["next_cursor"].as_str().unwrap().to_owned());
    let bytes = crate::runtime::serialized_size(&success_structured(text, body)).unwrap();
    assert!(bytes < 64 * 1024, "{bytes}");
    let (text, next) = ask(&query, &statuses).unwrap();
    assert_eq!(next["lines"][0]["takes"][0]["take"], count + 1);
    assert!(crate::runtime::serialized_size(&success_structured(text, next)).unwrap() < 64 * 1024);
}

#[test]
fn a_cut_take_is_kept_apart_with_the_words_it_leaves_out() {
    let request = request("50 cents was left.\nThe crowd went home.");
    let statuses = [heard(
        1,
        "The dollar and 50 cents was left. Half the crowd went home early. The crowd went home.",
    )];
    let (text, body) = ask(&request, &statuses).unwrap();
    assert_eq!(
        text,
        "1 of 2 script lines have a clean take. Only uncertain takes: line 1."
    );
    assert_eq!(body["summary"]["only_uncertain_takes"], json!([1]));
    let cut = &body["lines"][0];
    assert_eq!(cut["state"], "only_uncertain_takes");
    assert_eq!(
        (&cut["takes_total"], &cut["clean_total"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(cut["takes"], Value::Null);
    assert_eq!(cut["near_misses_not_usable"], Value::Null);
    let take = &cut["uncertain_takes"][0];
    assert_eq!(take["reasons"], json!(["cut_from_longer_sentence"]));
    assert_eq!(
        take["before"],
        json!({"left_out": "The dollar and", "gap": 2})
    );
    assert_eq!(take["after"], json!({"word": "Half", "gap": 2}));

    // The clean take decides the state, and the other one stays visible.
    let found = &body["lines"][1];
    assert_eq!(found["state"], "takes_found");
    assert_eq!(found["takes"][0]["heard"], "The crowd went home.");
    assert_eq!(found["takes"][0]["reasons"], Value::Null);
    assert_eq!(found["takes"][0]["after"], Value::Null);
    let other = &found["uncertain_takes"][0];
    assert_eq!(
        (&other["take"], &other["later_takes"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(other["before"]["left_out"], "Half");
    assert_eq!(other["after"]["left_out"], "early.");
}

#[test]
fn cut_takes_with_long_words_stay_within_the_page_limit() {
    // Three bytes a character, and twelve such words on each side of a take.
    let long = "\u{6f22}".repeat(400);
    let side = [long.as_str(); 12].join(" ");
    let spoken = format!("{side} water the seeds ").repeat(200);
    let mut request = request("Water the seeds.");
    let statuses = [heard(1, &spoken)];
    let mut takes = Vec::new();
    loop {
        let (text, body) = ask(&request, &statuses).unwrap();
        assert!(text.len() + body.to_string().len() < 64 * 1024);
        for take in body["lines"][0]["uncertain_takes"].as_array().unwrap() {
            takes.push(take["take"].as_u64().unwrap());
            for side in ["before", "after"] {
                let left_out = take[side]["left_out"].as_str().unwrap_or_default();
                assert!(left_out.chars().count() <= NOTE_CHARACTERS + 1);
            }
        }
        let Some(cursor) = body["next_cursor"].as_str() else {
            break;
        };
        request.cursor = Some(cursor.to_owned());
    }
    assert_eq!(takes, (1..=200).collect::<Vec<_>>());
}

const SESSION_SCRIPT: &str = "Welcome back to the workshop.
Today we build a small oak table.
You need four boards and a good saw.
Each board is 60 centimeters long.
Cut the legs first.
Sand every edge before you glue it.
Let the glue dry for 12 hours.
Do not skip this step.
Two coats of oil are enough.
Thanks for watching.";

/// One person reads the ten lines, with false starts, repeats and asides, in
/// the punctuation and casing that the recognizers write.
const SESSION: &str = "Okay, is it on? Welcome back to the workshop. Um, welcome back to the workshop. \
    Today we build, today we build a small oak table. Let me do that again. Today we build a small \
    oak table. You need four boards and, uh, a good saw. Each board is 60 centimeters. No, sorry. \
    Each board is sixty centimeters long. Cut the legs first. Sand every edge before you, sand \
    every edge before you glue it. Let the glue dry for 12 hours, or overnight if you can. Let the \
    glue dry for twelve hours. That was better. Do not skip this step. Don't skip this step, I mean \
    it. Two coats, two coats of oil are enough. Thanks for watching. Okay, that's it.";

#[test]
fn a_natural_session_is_useful_with_and_without_punctuation() {
    let bare: String = SESSION
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '\''))
        .flat_map(char::to_lowercase)
        .collect();
    let states = |spoken: &str| {
        let (text, body) = ask(&request(SESSION_SCRIPT), &[heard(1, spoken)]).unwrap();
        println!("{text} {} bytes", body.to_string().len());
        assert!(body["next_cursor"].is_null());
        assert!(body.to_string().len() < 16 * 1024);
        for line in body["lines"].as_array().unwrap() {
            println!(
                "{} {}: {} of {} clean",
                line["line"], line["state"], line["clean_total"], line["takes_total"]
            );
            for take in line["uncertain_takes"].as_array().into_iter().flatten() {
                println!(
                    "    {} | {} | {}",
                    take["before"], take["heard"], take["after"]
                );
            }
        }
        body["summary"].clone()
    };
    let written = states(SESSION);
    assert_eq!(written["takes_found"], 8);
    // The only takes of these two follow a false start in the same sentence.
    assert_eq!(written["only_uncertain_takes"], json!([6, 9]));
    // Each line is still listed with the words around it, and none is missing.
    let spoken = states(&bare);
    assert_eq!(spoken["takes_found"], 0);
    assert_eq!(
        spoken["only_uncertain_takes"],
        json!((1..=10).collect::<Vec<_>>())
    );
}

#[test]
fn unclear_text_waits_for_the_answer_it_asks_for() {
    let statuses = [heard(1, "Stop here.")];
    let mut request = request("Stop here. [walk away]");
    let (_, body) = ask(&request, &statuses).unwrap();
    assert_eq!(body["summary"]["needs_answer"], json!([2]));
    let passage = body["lines"][1]["unclear"][0].clone();
    request.passages = serde_json::from_value(json!([{"text": passage, "role": "cue"}])).unwrap();
    let (_, body) = ask(&request, &statuses).unwrap();
    assert_eq!(body["summary"]["needs_answer"], json!([]));
    assert_eq!(
        body["lines"][0]["cues"],
        json!([{"kind": "direction", "text": "[walk away]", "after_words": 2}])
    );
}

#[test]
fn a_cursor_ends_when_the_words_change_and_a_line_range_keeps_its_numbers() {
    let script: String = (0..40)
        .flat_map(|n| ["Row ".to_owned(), n.to_string(), " is full.\n".to_owned()])
        .collect();
    let mut request = request(&script);
    let (_, body) = ask(&request, &[heard(1, "Row 1 is full.")]).unwrap();
    request.cursor = body["next_cursor"].as_str().map(str::to_owned);
    assert!(request.cursor.is_some());
    assert!(ask(&request, &[heard(1, "Row 1 is full.")]).is_ok());
    assert!(ask(&request, &[heard(1, "Row 2 is full.")]).is_err());

    request.cursor = None;
    request.lines = Some(LineRange { first: 2, last: 3 });
    let (_, body) = ask(&request, &[heard(1, "Row 1 is full.")]).unwrap();
    let numbers: Vec<_> = (body["lines"].as_array().unwrap().iter())
        .map(|line| line["line"].clone())
        .collect();
    assert_eq!(numbers, [2, 3]);
    assert_eq!(body["summary"]["no_complete_take"], json!([3]));
    // Line 2 is not asked for, and still shows that line 3 is not cut.
    request.lines = Some(LineRange { first: 3, last: 3 });
    let (_, body) = ask(&request, &[heard(1, "row 1 is full row 2 is full")]).unwrap();
    assert_eq!(body["summary"]["takes_found"], 1);
    assert_eq!(body["lines"].as_array().unwrap().len(), 1);
    assert_eq!(body["lines"][0]["takes"][0]["heard"], "row 2 is full");
    // The whole run is cut in front of line 2, whichever lines are asked for.
    let cut = [heard(1, "if row 1 is full row 2 is full")];
    for lines in [None, Some(LineRange { first: 3, last: 3 })] {
        request.lines = lines;
        let (_, body) = ask(&request, &cut).unwrap();
        assert_eq!(body["summary"]["takes_found"], 0);
    }
    request.lines = Some(LineRange { first: 3, last: 41 });
    assert!(ask(&request, &[heard(1, "Row 1 is full.")]).is_err());
}

#[test]
fn a_repeated_line_names_the_first_one_for_any_part_of_the_script() {
    let mut request = request("The crowd left.\nWe won ten.\nThe crowd left.\nThe crowd left.");
    let statuses = [heard(1, "The crowd left. We won ten. The crowd left.")];
    let mut same = |lines: Option<LineRange>| {
        request.lines = lines;
        let (_, body) = ask(&request, &statuses).unwrap();
        let lines = body["lines"].as_array().unwrap().iter();
        lines
            .map(|line| line["same_text_as_line"].as_u64())
            .collect::<Vec<_>>()
    };
    assert_eq!(same(None), [None, None, Some(1), Some(1)]);
    let part = same(Some(LineRange { first: 2, last: 4 }));
    assert_eq!(part, [None, Some(1), Some(1)]);
}

#[test]
fn the_number_of_assets_is_limited_before_transcripts_are_counted() {
    let many = vec![TranscriptStatus::NotRequested; 33];
    let error = ask(&request("Water the seeds."), &many).unwrap_err();
    assert!(error.contains("at most 32"), "{error}");
    assert!(ask(&request("Water the seeds."), &many[..32]).is_ok());
}

#[test]
fn a_cursor_ends_when_a_recording_becomes_searchable() {
    let mut request = request(&"Row 1 is full.\n".repeat(20));
    let ready = heard(1, "Row 1 is full.");
    let states = [TranscriptStatus::NotRequested, TranscriptStatus::NoSpeech];
    for (before, after) in [(0, 1), (1, 0)] {
        request.cursor = None;
        let (_, body) = ask(&request, &[ready.clone(), states[before].clone()]).unwrap();
        request.cursor = body["next_cursor"].as_str().map(str::to_owned);
        assert!(request.cursor.is_some());
        assert!(ask(&request, &[ready.clone(), states[before].clone()]).is_ok());
        assert!(ask(&request, &[ready.clone(), states[after].clone()]).is_err());
    }
}

#[test]
fn cues_after_the_last_line_are_given_once() {
    // The takes of the only line fill several pages.
    let mut request = request("Water the seeds.\n# The end");
    let statuses = [heard(1, &"Water the seeds. ".repeat(400))];
    let mut given = Vec::new();
    loop {
        let (_, body) = ask(&request, &statuses).unwrap();
        given.push(!body["cues_after_last_line"].is_null());
        let Some(cursor) = body["next_cursor"].as_str() else {
            break;
        };
        request.cursor = Some(cursor.to_owned());
    }
    assert!(given.len() > 1);
    assert!(given[0] && !given[1..].contains(&true), "{given:?}");
}
