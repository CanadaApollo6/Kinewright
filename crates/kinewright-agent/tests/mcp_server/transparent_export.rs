//! An agent exports one clip with its transparency.

use kinewright_core::{
    BlendMode, ClipContent, ClipId, CompositeId, Document, Operation, SolidColor, TimeCode, Title,
    TitlePosition, Track, TrackId, TrackKind,
};

use super::*;

/// A title over a solid in shot 1, which is on the timeline as one clip with
/// a blend mode of its own, and an adjustment above that.
fn project() -> (Document, ClipId) {
    let mut document = Document {
        resolution: (160, 90),
        ..Document::default()
    };
    let track = |id| Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    };
    let start = TimeCode::ZERO;
    let duration = TimeCode(4);
    for operation in [
        track(1),
        track(2),
        track(3),
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: start,
            duration,
            color: SolidColor {
                r: 240,
                g: 144,
                b: 48,
            },
        },
        Operation::AddTitle {
            track: TrackId(2),
            at: start,
            duration,
            title: Title {
                text: "Ada".to_owned(),
                position: TitlePosition::Center,
                ..Title::default()
            },
        },
        Operation::AddAdjustmentClip {
            track: TrackId(3),
            timeline_start: start,
            duration,
            effects: Vec::new(),
        },
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Card".to_owned(),
            clips: vec![ClipId(1), ClipId(2)],
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    let shot = (document.tracks.iter().flat_map(|track| &track.clips))
        .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .unwrap()
        .id;
    let operation = Operation::SetClipBlendMode {
        clip: shot,
        blend_mode: BlendMode::Screen,
    };
    operation.apply(&mut document).unwrap();
    (document, shot)
}

fn text(result: &CallToolResult) -> String {
    result.content[0].as_text().unwrap().text.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_exports_a_shot_and_a_title_inside_it() {
    let (document, shot) = project();
    let before = document.clone();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(document).unwrap();
    let server =
        McpServer::start_with_exporter(core.clone(), media.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let directory = kinewright_media::test_support::TempDirectory::new("agent-transparent");
    let (whole, title) = (directory.path("shot"), directory.path("title"));
    let queue = async |clip: u64, folder: &std::path::Path, revision: u64| {
        let arguments =
            json!({"expected_revision": revision, "clip_id": clip, "output_folder": folder});
        invoke_capability(&client, "queue_transparent_export", arguments).await
    };

    let stale = queue(shot.0, &whole, 7).await;
    assert_eq!(stale.is_error, Some(true));
    let adjustment = queue(3, &whole, 0).await;
    let refusal = adjustment.structured_content.as_ref().unwrap();
    assert_eq!(refusal["code"], "transparent_export_adjustment");
    assert!(text(&adjustment).contains("only changes the picture below it"));

    let queued = queue(shot.0, &whole, 0).await;
    assert_ne!(queued.is_error, Some(true), "{queued:?}");
    let said = text(&queued);
    assert!(said.contains("Blend mode not applied: screen"), "{said}");
    assert!(said.contains("Adjustments not applied: clip 3"), "{said}");
    let inside = queue(2, &title, 0).await;
    assert_ne!(inside.is_error, Some(true), "{inside:?}");

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let (jobs, lines) = loop {
        let listed = invoke_capability(&client, "get_export_jobs", json!({})).await;
        let jobs = listed.structured_content.as_ref().unwrap()["jobs"].clone();
        let done = |job: &serde_json::Value| job["state"] != "queued" && job["state"] != "running";
        if jobs.as_array().unwrap().iter().all(done) {
            break (jobs, text(&listed));
        }
        assert!(std::time::Instant::now() < deadline, "{jobs}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    for (job, folder) in jobs.as_array().unwrap().iter().zip([&whole, &title]) {
        assert_eq!(job["state"], "completed", "{job}");
        assert_eq!(job["transparent"]["report"]["frames"], 4, "{job}");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 4);
    }
    assert!(
        lines.contains("files=4 first=shot_00001.png size=160x90 bits=16"),
        "{lines}"
    );
    let corner = |path: std::path::PathBuf| {
        let image = image::open(path).unwrap().into_rgba16();
        image.get_pixel(0, 0).0[3]
    };
    // The solid fills the shot, and the title alone leaves the corner empty.
    assert_eq!(corner(whole.join("shot_00001.png")), u16::MAX);
    assert_eq!(corner(title.join("title_00004.png")), 0);
    // An export changes nothing in the project.
    assert_eq!(*core.export_history().unwrap().history().document, before);
}
