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
    assert_eq!(uncertain["state"], "number_uncertain");
    assert_eq!(uncertain["takes"], Value::Null);
    assert_eq!(
        uncertain["uncertain_takes"][0]["heard"],
        "We picked eighteen"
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
    request.lines = Some(LineRange { first: 3, last: 41 });
    assert!(ask(&request, &[heard(1, "Row 1 is full.")]).is_err());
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
