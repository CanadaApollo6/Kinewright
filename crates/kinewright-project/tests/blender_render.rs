//! Run with `KINEWRIGHT_TEST_BLENDER` set to an absolute Blender executable and
//! `cargo test -p kinewright-project --test blender_render -- --ignored`.
use kinewright_core::{Analysis, BlenderSceneId, MediaKind, Rational, TimeCode};
use kinewright_media::{FfmpegMediaEngine, LutStore, test_support::TempDirectory};
use kinewright_project::blender::{
    Engine, Installation, Job, RenderSettings, active_job, cancel_job, preview, scripts_allowed,
    set_scripts_allowed, source_changed,
};
use std::{
    env, fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

const MARKER: &str = "KINEWRIGHT_TEST_BLENDER_DATA";
const CUBE: &str = r"
scene = bpy.context.scene
scene.camera.name = 'Hero'
scene.frame_end = 10
scene.render.fps = 24
scene.render.fps_base = 1.001
scene.render.film_transparent = True
cube = bpy.data.objects['Cube']
for frame, x in [(1,-1.5), (8,1.5)]:
    cube.location.x = x
    cube.keyframe_insert(data_path='location',frame=frame)
";

#[test]
#[ignore = "requires an explicitly selected Blender and a user systemd session"]
fn resume_and_rerender() {
    let binary =
        PathBuf::from(env::var_os("KINEWRIGHT_TEST_BLENDER").expect("Choose a test Blender"));
    assert!(binary.is_absolute());
    let temp = TempDirectory::new("blender-local-test");
    if env::var_os(MARKER).is_none() || env::var_os(MARKER) != env::var_os("XDG_DATA_HOME") {
        let data = temp.path("data");
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "resume_and_rerender", "--ignored", "--nocapture"])
            .env("XDG_DATA_HOME", &data)
            .env(MARKER, &data)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let (project, media, install, scene, mut settings) = import_cube(&temp, &binary);
    let store = LutStore::for_project(&project).unwrap();
    let identity = media.visual_cache_identity().unwrap();
    settings.end = 8;
    let stopped = AtomicBool::new(false);
    let cancel = || {
        if let Some(active) = active_job(identity)
            && active.completed >= 1
            && !stopped.swap(true, Ordering::Relaxed)
        {
            assert!(cancel_job(identity, active.id));
        }
        false
    };
    let job = Job::start(&project, &install, &media, &cancel).unwrap();
    let failure = job.render(&scene, &settings, false).unwrap_err();
    assert!(failure.contains("cancel"), "{failure}");
    drop(job);
    assert!(active_job(identity).is_none());
    let saved = fs::read_dir(store.root().join("renders"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|e| e.path().is_dir())
        .flat_map(|e| fs::read_dir(e.path()).unwrap().map(Result::unwrap))
        .filter(|e| e.path().extension().is_some_and(|x| x == "frame"))
        .count();
    assert!((1..8).contains(&saved), "{saved} saved");
    let job = Job::start(&project, &install, &media, &|| false).unwrap();
    let movie = job.render(&scene, &settings, false).unwrap();
    assert!(!movie.cached);
    assert_eq!(movie.asset.kind, MediaKind::Video);
    assert_eq!(movie.asset.duration, TimeCode(8));
    assert_eq!(movie.asset.fps, Rational::new(24_000, 1001).unwrap());
    let original = fs::read(&movie.asset.path).unwrap();
    let hit = job.render(&scene, &settings, false).unwrap();
    assert!(hit.cached);
    assert_eq!(hit.asset.path, movie.asset.path);
    let fresh = job.render(&scene, &settings, true).unwrap();
    assert_ne!(fresh.asset.path, movie.asset.path);
    assert_eq!(original, fs::read(&movie.asset.path).unwrap());
    fs::write(&movie.asset.path, b"damaged").unwrap();
    assert!(
        job.render(&scene, &settings, false)
            .unwrap_err()
            .contains("changed")
    );
}

fn import_cube(
    temp: &TempDirectory,
    binary: &std::path::Path,
) -> (
    PathBuf,
    kinewright_media::SessionMedia,
    Installation,
    kinewright_core::BlenderScene,
    RenderSettings,
) {
    let project = temp.path("test.kinewright");
    fs::write(&project, b"{}").unwrap();
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();

    let install = Installation::discover(Some(binary), &|| false).unwrap();

    assert!(!install.approved());
    assert!(Installation::confirmed(&|| false).unwrap().is_none());
    assert!(Job::start(&project, &install, &media, &|| false).is_err());
    install.approve().unwrap();
    assert_eq!(
        Installation::confirmed(&|| false).unwrap().as_ref(),
        Some(&install)
    );
    let store = LutStore::for_project(&project).unwrap();
    let job = Job::start(&project, &install, &media, &|| false).unwrap();
    assert!(!scripts_allowed(&project));
    assert!(job.create(CUBE, BlenderSceneId(1)).is_err());
    set_scripts_allowed(&project, true).unwrap();
    let generated = job.create(CUBE, BlenderSceneId(1)).unwrap();
    let revised = job
        .create(&format!("{CUBE}\nscene.frame_end = 12"), BlenderSceneId(3))
        .unwrap();
    set_scripts_allowed(&project, false).unwrap();
    let input = temp.path("Cube.blend");
    fs::copy(
        store
            .root()
            .join("scenes")
            .join(format!("{}.blend", generated.scene.sha256)),
        &input,
    )
    .unwrap();
    let inspected = job.import(&input, BlenderSceneId(2)).unwrap();
    assert_eq!(inspected.info.camera.as_deref(), Some("Hero"));
    let scene = inspected.scene;
    assert_eq!(scene.sha256, generated.scene.sha256);
    assert!(!source_changed(&project, &scene, &|| false));
    assert!(job.update(&scene).unwrap_err().contains("has not changed"));
    fs::copy(
        store
            .root()
            .join("scenes")
            .join(format!("{}.blend", revised.scene.sha256)),
        &input,
    )
    .unwrap();
    assert!(source_changed(&project, &scene, &|| false));
    let update = job.update(&scene).unwrap();
    assert_eq!(update.scene.id, scene.id);
    assert_eq!(update.scene.sha256, revised.scene.sha256);
    assert_eq!(update.info.end, 12);
    assert!(!source_changed(&project, &update.scene, &|| false));
    assert_eq!(job.inspect(&scene).unwrap().end, 10);
    let scene = update.scene;
    fs::remove_file(&input).unwrap();
    let settings = RenderSettings {
        camera: "Hero".into(),
        width: 320,
        height: 180,
        start: 1,
        end: 1,
        samples: 2,
        engine: Engine::CyclesCpu,
    };
    let still = job.render(&scene, &settings, false).unwrap();
    assert_eq!(still.asset.kind, MediaKind::Image);
    assert_eq!(still.asset.duration, TimeCode(1));
    let pic = preview(&still.asset, &media).unwrap();
    assert!(pic.width > 0 && pic.width <= 512);
    assert_eq!(
        active_job(media.visual_cache_identity().unwrap())
            .unwrap()
            .total,
        0
    );
    drop(job);

    (project, media, install, scene, settings)
}
