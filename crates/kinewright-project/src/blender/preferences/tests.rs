use super::*;
use crate::blender::{Job, active_job, cancel_job, source_changed};
use kinewright_core::{Analysis, BlenderScene, BlenderSceneId};
use kinewright_media::{FfmpegMediaEngine, test_support::TempDirectory};
use std::{env, fs, process::Command};

#[test]
fn machine_choice_project_consent_and_active_job_ownership() {
    const MARKER: &str = "KINEWRIGHT_BLENDER_PREFERENCE_TEST";
    if env::var_os(MARKER).is_none() || env::var_os(MARKER) != env::var_os("XDG_DATA_HOME") {
        let temp = TempDirectory::new("blender-preferences");
        let data = temp.path("data");
        let name =
            "blender::preferences::tests::machine_choice_project_consent_and_active_job_ownership";
        let output = Command::new(env::current_exe().unwrap())
            .arg(name)
            .arg("--exact")
            .arg("--nocapture")
            .env("XDG_DATA_HOME", &data)
            .env(MARKER, &data)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let temp = TempDirectory::new("blender-account");
    let project = temp.path("edit.kinewright");
    let other = temp.path("new.kinewright");
    assert!(set_scripts_allowed(&project, true).is_err());
    for path in [&project, &other] {
        fs::write(path, b"{}").unwrap();
    }
    assert!(!scripts_allowed(&project));
    assert_eq!(script_decision(&project), None);
    set_scripts_allowed(&project, true).unwrap();
    assert!(scripts_allowed(&project));
    assert!(!scripts_allowed(&other));
    set_scripts_allowed(&project, false).unwrap();
    assert!(!scripts_allowed(&project));
    assert_eq!(script_decision(&project), Some(false));
    assert_eq!(script_decision(&other), None);
    let program = temp.path("blender");
    fs::write(&program, b"test executable identity only").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let installation = Installation {
        path: program.clone(),
        version: Version {
            version: "5.2.6".into(),
            build: "1234567".into(),
        },
        digest: executable(&program, &|| false).unwrap(),
    };
    assert!(!installation.approved());
    assert!(Installation::confirmed(&|| false).unwrap().is_none());
    installation.approve().unwrap();
    assert!(installation.approved());
    let mut changed = installation.clone();
    changed.version.build = "0123456".into();
    assert!(!changed.approved());
    check_job(&project, &installation);
    check_source(&project, &other, &temp);
    check_update(&project, &installation, &temp);
    fs::write(&program, b"different").unwrap();
    assert!(installation.verify(&|| false).is_err());
    assert!(installation.approve().is_err());
    assert!(Installation::confirmed(&|| false).unwrap().is_none());
}

fn check_source(project: &Path, other: &Path, temp: &TempDirectory) {
    let source = temp.path("original.blend");
    fs::write(&source, b"old file").unwrap();
    let scene = BlenderScene {
        id: BlenderSceneId(1),
        title: "Test".into(),
        source_path: source.to_str().unwrap().into(),
        sha256: sha256_bytes(b"old file"),
        byte_len: 8,
    };
    remember(project, &source, &scene.sha256).unwrap();
    assert!(!source_changed(project, &scene, &|| false));
    let mut watcher = crate::blender::SourceChecks::default();
    let polls = std::cell::Cell::new(0);
    let keep_going = || {
        polls.set(polls.get() + 1);
        false
    };
    let stamp = fs::metadata(&source).unwrap().modified().unwrap();
    let later = stamp + std::time::Duration::from_secs(5);
    let mut check = |time| {
        polls.set(0);
        assert!(!watcher.changed_at(project, &scene, &keep_going, time));
        polls.get()
    };
    let first = check(stamp);
    assert_eq!(check(stamp), first, "same-tick changes need another read");
    assert_eq!(check(later), first);
    assert!(
        check(later) < first,
        "a repeated check hashed the same file"
    );
    let another = temp.path("duplicate.blend");
    fs::copy(&source, &another).unwrap();
    fs::write(&source, b"").unwrap();
    assert!(!watcher.changed(project, &scene, &|| false));
    fs::write(&source, b"new file").unwrap();
    assert!(watcher.changed(project, &scene, &|| false));
    assert!(!watcher.changed(other, &scene, &|| false));
    assert!(!watcher.changed(project, &scene, &|| true));
    assert!(source_changed(project, &scene, &|| false));
    assert!(!source_changed(other, &scene, &|| false));
    assert!(!source_changed(project, &scene, &|| true));
    fs::rename(another, &source).unwrap();
    assert!(!watcher.changed(project, &scene, &|| false));
}

fn check_update(project: &Path, installation: &Installation, temp: &TempDirectory) {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let job = Job::start(project, installation, &media, &|| false).unwrap();
    let path = temp.path("update.blend");
    fs::write(&path, b"same").unwrap();
    let scene = BlenderScene {
        id: BlenderSceneId(2),
        title: "Test".into(),
        source_path: path.to_str().unwrap().into(),
        sha256: sha256_bytes(b"same"),
        byte_len: 4,
    };
    let skipped = job
        .import_if(&path, |digest| {
            assert_eq!(digest, scene.sha256);
            None
        })
        .unwrap();
    assert!(skipped.is_none());
    assert!(
        !job.root
            .join("scenes")
            .join(format!("{}.blend", scene.sha256))
            .exists()
    );
    assert!(
        job.update(&scene)
            .unwrap_err()
            .contains("Import this Blender scene")
    );
    remember(project, &path, &scene.sha256).unwrap();
    assert!(job.update(&scene).unwrap_err().contains("has not changed"));
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(temp.path("original.blend"), &path).unwrap();
    let problem = job.update(&scene).unwrap_err();
    assert_eq!(problem, files::source(&path, files::MAX_SCENE).unwrap_err());
}

fn check_job(project: &Path, installation: &Installation) {
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let owner = media.visual_cache_identity().unwrap();
    let other = FfmpegMediaEngine::legacy_fixture()
        .unwrap()
        .visual_cache_identity()
        .unwrap();
    assert_ne!(owner, other);
    let make = || Job::start(project, installation, &media, &|| false);
    let job = make().unwrap();
    assert!(make().is_err());
    let progress = job.with_progress(10, || {
        job.progress(3);
        job.progress(2);
        let progress = active_job(owner).unwrap();
        assert_eq!((progress.completed, progress.total), (3, 10));
        progress
    });
    let idle = active_job(owner).unwrap();
    assert_eq!((idle.completed, idle.total), (0, 0));
    assert!(active_job(other).is_none());
    assert!(!cancel_job(other, progress.id));
    assert!(!job.cancelled());
    assert!(cancel_job(owner, progress.id));
    assert!(job.cancelled());
    drop(job);
    assert!(active_job(owner).is_none());
    let replacement = make().unwrap();
    assert!(!cancel_job(owner, progress.id));
    assert!(!replacement.cancelled());
}
