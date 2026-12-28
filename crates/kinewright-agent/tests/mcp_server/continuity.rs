//! A pass that plays twice across a camera change, judged from the decoded bytes.
use super::*;
use kinewright_core::{
    AssetTranscript, MediaCatalog, SyncGroup, SyncGroupId, SyncGroupMember, TranscriptWord,
};

const CUT: usize = 36;
const WINDOW: std::ops::Range<usize> = 24..48;
const SAMPLES_PER_FRAME: usize = 2_000;
const WIDE: (u64, u8) = (42, 40);
const CLOSE: (u64, u8) = (57, 110);
const COMMENTARY: u64 = 91;

/// Four seconds of one camera. A white bar moves two pixels per event frame,
/// and the camera starts recording at event frame `offset`.
fn camera(background: u8, offset: i64) -> GeneratedMedia {
    let video = format!(
        "color=black:s=160x90:r=24:d=4,format=yuv420p,geq=lum='if(between(X-2*(N+{offset}-20),0,7)*between(Y,30,59),235,{background})':cb=128:cr=128"
    );
    let mut args = vec!["-f", "lavfi", "-i", &video];
    args.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    GeneratedMedia::ffmpeg("continuity-camera", &args, "mp4")
}

/// The camera and event frame a viewer can read from one delivered picture.
fn seen(block: &rmcp::model::ContentBlock) -> (u64, usize) {
    let image = block.as_image().unwrap();
    assert_eq!(image.mime_type, "image/jpeg");
    let luma = image::load_from_memory(&BASE64.decode(&image.data).unwrap())
        .unwrap()
        .into_luma8();
    assert_eq!(luma.dimensions(), (160, 90));
    let bar: Vec<_> = (0..160)
        .filter(|&x| luma.get_pixel(x, 45).0[0] > 190)
        .collect();
    assert!((6..=10).contains(&bar.len()), "marker columns {bar:?}");
    let asset = if luma.get_pixel(4, 8).0[0] < 70 {
        WIDE.0
    } else {
        CLOSE.0
    };
    let left = usize::try_from(bar[0]).unwrap();
    (asset, left.div_ceil(2) + 20)
}

struct Take {
    manifest: serde_json::Value,
    seen: Vec<(u64, usize)>,
    wav: Vec<u8>,
}

/// Split a motion reply into its takes, checking every label against its frame.
fn takes(reply: &CallToolResult) -> Vec<Take> {
    assert_eq!(reply.is_error, Some(false), "{:?}", reply.content[0]);
    let details = &reply.content.last().unwrap().as_text().unwrap().text;
    let manifest: serde_json::Value = serde_json::from_str(details).unwrap();
    assert_eq!(manifest["covered"], json!({"start":24,"end":48}));
    let manifests = match manifest.get("takes") {
        Some(both) => vec![("A ", both["A"].clone()), ("B ", both["B"].clone())],
        None => vec![("", manifest.clone())],
    };
    let stride = 2 * WINDOW.len() + 2;
    assert_eq!(reply.content.len(), 2 + stride * manifests.len());
    let blocks = reply.content[1..].chunks(stride);
    manifests
        .into_iter()
        .zip(blocks)
        .map(|((label, manifest), blocks)| {
            let seen = WINDOW
                .zip(blocks.chunks(2))
                .map(|(frame, pair)| {
                    let at = (frame - WINDOW.start) * SAMPLES_PER_FRAME;
                    assert_eq!(
                        pair[0].as_text().unwrap().text,
                        format!("{label}frame {frame} at WAV sample {at}")
                    );
                    seen(&pair[1])
                })
                .collect();
            let audio = blocks[stride - 1].as_audio().unwrap();
            assert_eq!(audio.mime_type, "audio/wav");
            let wav = BASE64.decode(&audio.data).unwrap();
            Take {
                manifest,
                seen,
                wav,
            }
        })
        .collect()
}

/// Close starts at `source_in`, on the cut, ten event frames into its group.
fn assert_picture(take: &Take, source_in: usize) {
    for (frame, &seen) in WINDOW.zip(&take.seen) {
        let (clip, asset, source, event) = if frame < CUT {
            (11, WIDE.0, frame, frame)
        } else {
            let source = source_in + frame - CUT;
            (12, CLOSE.0, source, source + 10)
        };
        assert_eq!(seen, (asset, event), "picture at frame {frame}");
        assert_eq!(
            take.manifest["landmarks"][frame - WINDOW.start]["layers"],
            json!([{"clip_id":clip,"asset_id":asset,"source_frame":source,"track_id":7}]),
            "landmark at frame {frame}"
        );
    }
}

/// One tone and one word run through the cut from frame 32 to frame 40.
fn assert_commentary(take: &Take) {
    let samples = take.wav[44..].as_chunks::<4>().0;
    assert_eq!(samples.len(), WINDOW.len() * SAMPLES_PER_FRAME);
    let loud = |s: &[u8; 4]| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 980;
    let first = samples.iter().position(loud).unwrap();
    let last = samples.iter().rposition(loud).unwrap();
    assert!(first.abs_diff(16_000) < 128, "tone starts at {first}");
    assert!(last.abs_diff(32_000) < 128, "tone ends at {last}");
    let longest_dip = samples[first..=last]
        .split(loud)
        .map(<[_]>::len)
        .max()
        .unwrap();
    assert!(longest_dip < 48, "tone drops out for {longest_dip} samples");
    let inputs = take.manifest["audio"]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert_eq!(inputs[0]["asset_id"], COMMENTARY);
    assert_eq!(inputs[0]["track_id"], 9);
    assert_eq!(inputs[0]["clip_path"], json!([13]));
    assert_eq!(
        inputs[0]["project_samples"],
        json!({"start":48_000,"end":96_000})
    );
    assert_eq!(inputs[0]["source_samples"], json!(48_000..96_000));
    assert_eq!(take.manifest["cached_words"]["truncated"], false);
    let words = take.manifest["cached_words"]["words"].as_array().unwrap();
    assert_eq!(words.len(), 1, "{words:?}");
    assert_eq!(words[0]["text"], "through");
    assert_eq!(words[0]["start"], 32);
    assert_eq!(words[0]["end"], 40);
    assert_eq!(words[0]["partial"], false);
}

/// The last Wide frame meets the first Close frame on the saved camera clock.
fn expected_joins(source_in: usize) -> serde_json::Value {
    let compare = (source_in == 16).then(|| {
        json!({
            "first":{"start":26,"end":36}, "again":{"start":36,"end":46}
        })
    });
    json!({"examined":WINDOW, "truncated": false, "joins": [{
        "outgoing_reviewed": true, "compare":compare,
        "cut": CUT,
        "outgoing": {"clip_id": 11, "track_id": 7, "asset_id": WIDE.0, "source_frame": CUT - 1},
        "incoming": {"clip_id": 12, "track_id": 7, "asset_id": CLOSE.0, "source_frame": source_in},
        "clock": {"basis": "sync_group", "sync_group_id": 5, "rate_conversion":false},
        "step_back_frames": CUT - 10 - source_in,
    }]})
}

/// The word under the tone.
fn spoken(sound: &MediaAsset) -> AssetTranscript {
    // Sound alone is counted at 30 fps, so these are project frames 32 and 40.
    assert_eq!(sound.fps, Rational::new(30, 1).unwrap());
    AssetTranscript {
        asset: sound.id,
        content_sha256: kinewright_media::sha256_file(&sound.path).unwrap(),
        source_fps: sound.fps,
        words: vec![TranscriptWord {
            text: "through".into(),
            source_start: TimeCode(40),
            source_end: TimeCode(50),
            speaker: None,
        }],
    }
}

/// Wide 0..36, then Close 16..64 ten frames early, over one uncut commentary.
fn synced_match(wide: MediaAsset, close: MediaAsset, sound: MediaAsset) -> Document {
    let mut doc = single_clip_document(wide);
    let clip = |id, asset, source: std::ops::Range<i64>, start| {
        let mut clip = doc.tracks[0].clips[0].clone();
        clip.id = ClipId(id);
        clip.asset = AssetId(asset);
        clip.source_range = TimeCode(source.start)..TimeCode(source.end);
        clip.timeline_start = TimeCode(start);
        clip
    };
    let shots = vec![clip(11, WIDE.0, 0..36, 0), clip(12, CLOSE.0, 16..64, 36)];
    let line = clip(13, COMMENTARY, 0..sound.duration.0, 0);
    doc.tracks[0].id = TrackId(7);
    doc.tracks[0].clips = shots;
    let mut commentary = doc.tracks[0].clone();
    commentary.id = TrackId(9);
    commentary.kind = TrackKind::Audio;
    commentary.clips = vec![line];
    doc.tracks.push(commentary);
    doc.media_pool.extend([close, sound]);
    doc.duration = TimeCode(84);
    let member = |asset, offset, name: &str| SyncGroupMember {
        asset: AssetId(asset),
        offset: TimeCode(offset),
        angle_name: name.into(),
    };
    doc.catalog = MediaCatalog {
        sync_groups: vec![SyncGroup {
            id: SyncGroupId(5),
            name: "Match".into(),
            members: vec![member(WIDE.0, 0, "Wide"), member(CLOSE.0, 10, "Close")],
        }],
        ..MediaCatalog::default()
    };
    doc
}

async fn check_tail(client: &RunningService<RoleClient, ()>, mut tail: serde_json::Value) {
    tail["range"] = json!(80..84);
    let reply = invoke_capability(client, "get_review_range", tail).await;
    assert_eq!(reply.is_error, Some(false));
    let details = &reply.content.last().unwrap().as_text().unwrap().text;
    let tail: serde_json::Value = serde_json::from_str(details).unwrap();
    let frames = reply
        .content
        .iter()
        .filter(|b| b.as_image().is_some())
        .map(seen)
        .collect::<Vec<_>>();
    assert_eq!(frames.len(), 8);
    for (take, last, picture) in [("A", 63, frames[3]), ("B", 73, frames[7])] {
        let frame = &tail["takes"][take]["landmarks"][3]["layers"][0];
        assert_eq!(frame["clip_id"], 12);
        assert_eq!(frame["source_frame"], last);
        assert_eq!(picture, (CLOSE.0, last + 10));
    }
}

async fn check_controls(client: &RunningService<RoleClient, ()>, revision: u64, original: &[u8]) {
    let proposed = |ops| async move {
        let plan = prepare_plan(client, revision, ops).await;
        assert_eq!(plan.is_error, Some(false), "{plan:?}");
        let args = json!({
            "expected_revision":revision, "range":WINDOW, "format":"motion",
            "plan_id":plan.structured_content.unwrap()["plan_id"]
        });
        takes(&invoke_capability(client, "get_review_range", args).await).remove(0)
    };
    let muted = proposed(json!([{
        "op":"set_track_mix","track":9,"gain_tenth_db":0,"pan_percent":0,"mute":true,"solo":false
    }]))
    .await;
    assert_eq!(muted.manifest["audio"]["inputs"], json!([]));
    assert_eq!(muted.manifest["cached_words"]["words"], json!([]));
    assert_eq!(muted.wav.len(), 44 + WINDOW.len() * SAMPLES_PER_FRAME * 4);
    assert!(muted.wav[44..].iter().all(|&byte| byte == 0));
    assert_eq!(muted.manifest["picture_joins"], expected_joins(16));

    // Neither boundary falls on a whole 30 fps source frame. Rounding down
    // used to leave a hole at 37 and rounding up skipped samples at 38.
    for at in [37, 38] {
        let split = proposed(json!([{"op":"split_clip","clip":13,"at":at}])).await;
        let spans = split.manifest["audio"]["inputs"].as_array().unwrap();
        assert_eq!(spans.len(), 2);
        let seam = at * SAMPLES_PER_FRAME;
        for clock in ["project_samples", "source_samples"] {
            assert_eq!(spans[0][clock], json!(48_000..seam));
            assert_eq!(spans[1][clock], json!(seam..96_000));
        }
        assert!(
            split.wav == original,
            "split at {at} changed the commentary"
        );
    }

    // Butt the two sides of "through" together at the camera change. The
    // clip edges meet, but the entire word is missing, with no partial word.
    let missing = proposed(json!([
        {"op":"trim_clip","clip":13,"new_source":{"start":0,"end":40}},
        {"op":"move_clip","clip":13,"to_track":9,"to":4},
        {"op":"add_clip","track":9,"asset":COMMENTARY,"at":36,"source":{"start":50,"end":100}}
    ]))
    .await;
    let inputs = missing.manifest["audio"]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 2);
    for span in inputs {
        assert_eq!(span["asset_id"], COMMENTARY);
        assert_eq!(span["track_id"], 9);
        assert_eq!(span["transcript"], "ready");
    }
    assert_eq!(inputs[0]["project_samples"], json!(48_000..72_000));
    assert_eq!(inputs[1]["project_samples"], json!(72_000..96_000));
    assert_eq!(inputs[0]["source_samples"], json!(40_000..64_000));
    assert_eq!(inputs[1]["source_samples"], json!(80_000..104_000));
    assert_eq!(missing.manifest["cached_words"]["words"], json!([]));
    assert_eq!(missing.manifest["cached_words"]["truncated"], false);
    assert!(
        missing.wav == muted.wav,
        "the removed word is still audible"
    );
    assert_eq!(missing.manifest["picture_joins"], expected_joins(16));

    let rolled = proposed(json!([{"op":"roll_edit","left_clip":11,"right_clip":12,"to":48}])).await;
    assert!(rolled.seen.iter().all(|&(asset, _)| asset == WIDE.0));
    assert_eq!(
        rolled.manifest["picture_joins"],
        json!({
            "examined": WINDOW, "truncated":false, "joins":[]
        })
    );
    assert_commentary(&rolled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_change_that_replays_the_pass_carries_its_clock_evidence_in_every_take() {
    let wide = camera(WIDE.1, 0);
    let close = camera(CLOSE.1, 10);
    let voice = GeneratedMedia::ffmpeg(
        "continuity-voice",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=660:duration=0.333334:sample_rate=48000,volume=4,adelay=64000S,apad=whole_dur=3.5",
            "-c:a",
            "pcm_s16le",
        ],
        "wav",
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let import = |input: &GeneratedMedia, id| {
        let mut asset = media.probe(input.path()).unwrap();
        asset.id = AssetId(id);
        asset
    };
    let sound = import(&voice, COMMENTARY);
    media.register_transcript(&sound, spoken(&sound)).unwrap();

    let doc = synced_match(import(&wide, WIDE.0), import(&close, CLOSE.0), sound);
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let motion = |revision| json!({"expected_revision":revision,"range":{"start":24,"end":48},"format":"motion"});
    let review = |args| invoke_capability(&client, "get_review_range", args);

    let program = takes(&review(motion(0)).await).remove(0);
    let plan = prepare_plan(
        &client,
        0,
        json!([{"op":"slip_clip","clip":12,"new_source_in":26}]),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{plan:?}");
    let mut compare = motion(0);
    compare["format"] = json!("compare_motion");
    compare["plan_id"] = plan.structured_content.as_ref().unwrap()["plan_id"].clone();
    let mut both = takes(&review(compare.clone()).await);
    let (b, a) = (both.pop().unwrap(), both.pop().unwrap());
    assert_eq!(a.manifest["target"], "program");
    assert_eq!(b.manifest["target"], "prepared_plan");
    check_tail(&client, compare.clone()).await;
    assert_eq!(query_document(&core), doc, "reviewing changes nothing");
    assert_eq!(cc7_revision(&client).await, 0);

    let commit = client.call_tool(commit_request(0, &plan)).await.unwrap();
    assert_eq!(commit.is_error, Some(false), "{commit:?}");
    assert_eq!(cc7_revision(&client).await, 1);
    let mut slipped = doc.clone();
    slipped.tracks[0].clips[1].source_range = TimeCode(26)..TimeCode(74);
    assert_eq!(query_document(&core), slipped);
    for old in [compare, motion(0)] {
        let stale = review(old).await;
        assert_eq!(stale.is_error, Some(true));
        let reason = &stale.content[0].as_text().unwrap().text;
        assert!(reason.contains("revision conflict"), "{reason}");
    }
    let committed = takes(&review(motion(1)).await).remove(0);
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), doc, "one undo restores the shot");
    let undone = takes(&review(motion(cc7_revision(&client).await)).await).remove(0);

    // Before the slip, frames 36..46 show the event of frames 26..36 again.
    for frame in CUT..CUT + 10 {
        let [first, again] = [frame - 10, frame].map(|at| program.seen[at - WINDOW.start]);
        assert_eq!((first.0, again.0), (WIDE.0, CLOSE.0));
        assert_eq!(first.1, again.1, "frames {} and {frame}", frame - 10);
    }
    let reviewed = [
        ("program", &program, 16),
        ("A", &a, 16),
        ("B", &b, 26),
        ("committed", &committed, 26),
        ("undone", &undone, 16),
    ];
    for (name, take, source_in) in reviewed {
        assert_picture(take, source_in);
        assert_commentary(take);
        assert!(take.wav == program.wav, "{name} changed the commentary");
        assert_eq!(
            take.manifest["picture_joins"],
            expected_joins(source_in),
            "{name}"
        );
    }
    check_controls(&client, cc7_revision(&client).await, &program.wav).await;
    assert_eq!(query_document(&core), doc);
    client.cancel().await.unwrap();
    server.shutdown();
}
