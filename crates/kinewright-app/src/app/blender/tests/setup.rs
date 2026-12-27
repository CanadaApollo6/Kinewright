use super::*;
use kinewright_agent::BlenderSetup;
use kinewright_project::blender;
use rmcp::{
    ServiceExt as _, model::CallToolRequestParams, transport::StreamableHttpClientTransport,
};
use std::os::unix::fs::PermissionsExt as _;

fn isolated_settings() -> bool {
    const MARKER: &str = "KINEWRIGHT_TEST_BLENDER_SETUP";
    if std::env::var_os(MARKER).is_some()
        && std::env::var_os(MARKER) == std::env::var_os("XDG_DATA_HOME")
    {
        return true;
    }
    let dir = TempDirectory::new("blender-settings");
    let data = dir.path("data");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env("XDG_DATA_HOME", &data)
        .env(MARKER, &data)
        .output()
        .unwrap();
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    false
}

fn refused_script(app: &KinewrightApp) {
    refused_inspection(
        app,
        &serde_json::json!({"script": "pass", "expected_revision": 0}),
        "scripts_not_allowed",
    );
}

fn refused_inspection(app: &KinewrightApp, arguments: &serde_json::Value, code: &str) {
    let thread = &app.focused().threads[0];
    let endpoint = thread.mcp_server.as_ref().unwrap().endpoint().to_owned();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let client = ().serve(StreamableHttpClientTransport::from_uri(endpoint)).await.unwrap();
            let result = client
                .call_tool(
                    CallToolRequestParams::new("invoke_capability").with_arguments(
                        serde_json::json!({
                            "name": "inspect_blender_scene",
                            "arguments": arguments
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    ),
                )
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true), "{result:?}");
            let body = result.structured_content.unwrap();
            assert_eq!(body["code"], code, "{body}");
            assert_eq!(body["applied"], false);
            client.cancel().await.unwrap();
        });
    assert!(
        thread
            .branch
            .compare()
            .unwrap()
            .document
            .blender_scenes
            .is_empty()
    );
}

fn synthetic_installation(bench: &mut Bench, dir: &TempDirectory) -> blender::Installation {
    let path = dir.path("blender");
    let bytes = b"test executable identity only";
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let selected: blender::Installation = serde_json::from_value(serde_json::json!({
        "path": path, "version": {"version":"5.2.6", "build":"abcdef012345"},
        "digest": kinewright_media::sha256_bytes(bytes)
    }))
    .unwrap();
    let found = selected.clone();
    let analysis = bench.app.focused().analysis();
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |request, start, cancelled| {
        match (&request.action, &start) {
            (Action::Setup(_), Start::Discover(None)) if found.approved() => Ok(
                Output::Configured(blender::script_decision(&request.access.project)),
            ),
            (Action::Setup(_), Start::Discover(None)) => {
                Ok(Output::Setup(Err("Choose Blender".into())))
            }
            (Action::Setup(_), Start::Discover(Some(path))) => {
                assert_eq!(path, &found.path);
                Ok(Output::Setup(Ok(found.clone())))
            }
            (Action::Setup(_), Start::Approve(_)) | (Action::Scripts(None, _), _) => {
                request.execute(start, analysis.as_ref(), cancelled)
            }
            _ => panic!("Setup must not run a scene job"),
        }
    }));
    selected
}

fn pick_blender(bench: &mut Bench) {
    until(bench, "Choose Blender…");
    assert!(!bench.shows("Allow scripts"));
    bench.press("Choose Blender…", |app, ui| {
        let chosen = app
            .focused()
            .project_io_path()
            .unwrap()
            .with_file_name("blender");
        app.show_blender_jobs(ui.ctx(), |_, _| unreachable!(), || Some(chosen));
    });
    until(bench, "Use this Blender");
}

fn finish_setup(bench: &mut Bench) {
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.settle();
    bench.frame(Vec::new(), dialog);
    assert!(bench.app.focused().blender.pending.is_none());
    assert_eq!(bench.app.focused().blender.error, None);
    assert!(!bench.shows("Run scripts"));
}

#[test]
fn refused_script_opens_setup_only_after_the_current_job_finishes() {
    if !isolated_settings() {
        return;
    }
    let dir = TempDirectory::new("blender-first-scene");
    let mut bench = Bench::on(kinewright_core::Document::default());
    let path = dir.path("empty.kinewright");
    bench.app.write_project(&path).unwrap();
    let before = bench.document();
    let selected = synthetic_installation(&mut bench, &dir);
    let owner = bench.app.focused().legacy_media().unwrap().identity();
    bench.app.focused_mut().blender.active_job = Some((
        owner,
        super::super::Progress {
            id: 12,
            completed: 1,
            total: 2,
        },
    ));
    refused_script(&bench.app);
    bench.settle();
    assert!(bench.app.focused().blender.pending.is_none());
    bench.app.focused_mut().blender.active_job = None;
    bench.settle();
    assert!(bench.app.focused().blender.pending.is_some());
    pick_blender(&mut bench);
    assert!(!selected.approved());
    assert_eq!(blender::script_decision(&path), None);
    bench.press("Use this Blender", dialog);
    until(&mut bench, "Run scripts in the sandbox for this project?");
    assert!(selected.approved());
    assert_eq!(blender::script_decision(&path), None);
    bench.press("Render without them", dialog);
    finish_setup(&mut bench);
    assert_eq!(blender::script_decision(&path), Some(false));

    refused_script(&bench.app);
    bench.settle();
    finish_setup(&mut bench);
    assert_eq!(blender::script_decision(&path), Some(false));
    bench.press("Set up Blender…", KinewrightApp::media_bin);
    until(&mut bench, "Allow scripts…");
    bench.press("Allow scripts…", dialog);
    assert_eq!(blender::script_decision(&path), Some(false));
    bench.press("Allow scripts", dialog);
    finish_setup(&mut bench);
    assert_eq!(blender::script_decision(&path), Some(true));
    bench.press("Set up Blender…", KinewrightApp::media_bin);
    until(&mut bench, "Disable scripts");
    assert!(!bench.shows("Render without them"));
    assert!(
        bench
            .app
            .active_thread()
            .branch
            .compare()
            .unwrap()
            .operations
            .is_empty()
    );
    assert_eq!(bench.document(), before);
}

#[test]
fn the_bin_offers_setup_only_in_a_saved_local_editor() {
    let dir = TempDirectory::new("blender-setup-editor");
    let mut bench = Bench::on(kinewright_core::Document::default());
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(!bench.shows("Set up Blender…"));
    bench
        .app
        .write_project(&dir.path("empty.kinewright"))
        .unwrap();
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(bench.shows("Set up Blender…"));
    bench.app.focused_mut().studio.mode = crate::studio::Mode::Studio;
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(!bench.shows("Set up Blender…"));
    bench.app.focused_mut().studio.mode = crate::studio::Mode::Editor;
    bench.app.focused().source_admission.revoke_legacy_media();
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(!bench.shows("Set up Blender…"));
}

#[test]
fn setup_refusals_expire_on_save_as_revocation_or_entering_studio() {
    if !isolated_settings() {
        return;
    }
    for change in ["save as", "revoke", "studio"] {
        let dir = TempDirectory::new("blender-setup-stale");
        let mut bench = saved(&dir);
        bench.app.focused_mut().blender.refuse_spawn = true;
        refused_script(&bench.app);
        match change {
            "save as" => {
                bench
                    .app
                    .write_project(&dir.path("copy.kinewright"))
                    .unwrap();
            }
            "revoke" => bench.app.focused().source_admission.revoke_legacy_media(),
            _ => bench.app.focused_mut().studio.mode = crate::studio::Mode::Studio,
        }
        bench.settle();
        bench.app.focused_mut().studio.mode = crate::studio::Mode::Editor;
        bench.settle();
        let session = bench.app.focused();
        assert_eq!(session.blender.error, None, "{change}");
        assert!(session.blender.pending.is_none(), "{change}");
        assert_eq!(blender::script_decision(&dir.path("test.kinewright")), None);
    }
}

#[test]
fn installation_alone_does_not_ask_for_scripts_and_a_stale_prompt_cannot_allow_them() {
    if !isolated_settings() {
        return;
    }
    let dir = TempDirectory::new("blender-setup-install");
    let mut bench = saved(&dir);
    let selected = synthetic_installation(&mut bench, &dir);
    refused_inspection(
        &bench.app,
        &serde_json::json!({"path": "/synthetic/first.blend", "expected_revision": 0}),
        "blender_not_approved",
    );
    pick_blender(&mut bench);
    bench.press("Use this Blender", dialog);
    finish_setup(&mut bench);
    assert!(selected.approved());
    refused_script(&bench.app);
    until(&mut bench, "Render without them");
    bench.app.focused().source_admission.revoke_legacy_media();
    bench.press("Allow scripts", dialog);
    finish_setup(&mut bench);
    assert_eq!(blender::script_decision(&dir.path("test.kinewright")), None);
}

#[test]
fn chat_setup_never_probes_a_replacement_executable_before_the_person_chooses_it() {
    use super::super::{Access, Request, Setup};

    if !isolated_settings() {
        return;
    }
    let dir = TempDirectory::new("blender-setup-replacement");
    let mut bench = saved(&dir);
    let selected = synthetic_installation(&mut bench, &dir);
    selected.approve().unwrap();
    std::fs::write(&selected.path, b"replacement executable identity").unwrap();
    let session = bench.app.focused();
    for reason in [
        BlenderSetup::Scripts,
        BlenderSetup::Installation,
        BlenderSetup::Both,
    ] {
        let request = Request {
            access: Access::capture(session).unwrap(),
            action: Action::Setup(Setup::Agent(reason)),
        };
        let output = request
            .execute(Start::Discover(None), session.analysis().as_ref(), &|| {
                false
            })
            .unwrap();
        let Output::Setup(Err(message)) = output else {
            panic!("The person must choose the replacement");
        };
        assert_eq!(message, "Choose Blender 5.2 LTS or 5.3.");
    }
}

#[test]
fn a_declined_script_cannot_hide_a_pending_installation_choice() {
    use super::super::Setup;
    if !isolated_settings() {
        return;
    }
    let dir = TempDirectory::new("blender-setup-both");
    let bench = saved(&dir);
    blender::set_scripts_allowed(&dir.path("test.kinewright"), false).unwrap();
    for script_first in [true, false] {
        let inspect_file = || {
            refused_inspection(
                &bench.app,
                &serde_json::json!({"path": "/synthetic/first.blend", "expected_revision": 0}),
                "blender_not_approved",
            );
        };
        if script_first {
            refused_script(&bench.app);
            inspect_file();
        } else {
            inspect_file();
            refused_script(&bench.app);
        }
        let session = bench.app.focused();
        let request = session.take_blender_setup().unwrap();
        assert!(matches!(
            request.action,
            Action::Setup(Setup::Agent(BlenderSetup::Installation))
        ));
    }
}

#[test]
fn deciding_about_scripts_while_setup_waits_keeps_the_installation_choice() {
    if !isolated_settings() {
        return;
    }
    let dir = TempDirectory::new("blender-setup-late-choice");
    let bench = saved(&dir);
    refused_script(&bench.app);
    refused_inspection(
        &bench.app,
        &serde_json::json!({"path": "/synthetic/first.blend", "expected_revision": 0}),
        "blender_not_approved",
    );
    let session = bench.app.focused();
    let request = session.take_blender_setup().unwrap();
    blender::set_scripts_allowed(&request.access.project, false).unwrap();
    let output = request
        .execute(Start::Discover(None), session.analysis().as_ref(), &|| {
            false
        })
        .unwrap();
    assert!(matches!(output, Output::Setup(Err(_))));
    assert_eq!(
        blender::script_decision(&request.access.project),
        Some(false)
    );
}
