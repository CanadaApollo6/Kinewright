use super::super::{Progress, STALE};
use super::*;
use tests::wait_for_signal;

#[test]
fn tab_switch_keeps_setup_in_the_owning_project() {
    let dir = TempDirectory::new("blender-tabs");
    let mut bench = saved(&dir);
    bench.app.focused_mut().blender.responder = Some(Arc::new(|_, _, _| {
        Ok(Output::Setup(Err("Choose Blender".into())))
    }));
    bench.app.import_media_path(scene().source_path.into());
    until(&mut bench, "Choose Blender");
    bench.app.new_project();
    bench.settle();
    bench.frame(Vec::new(), dialog);
    assert!(!bench.shows("Choose Blender"));
    bench.app.focus_project(0);
    bench.settle();
    bench.frame(Vec::new(), dialog);
    assert!(bench.shows("Choose Blender"));
    assert!(!bench.shows("scene changed"));
}

#[test]
fn tab_switch_after_sending_the_edit_resumes_the_panel_without_republishing() {
    let dir = TempDirectory::new("blender-published");
    let mut bench = saved(&dir);
    bench.app.new_project();
    assert_eq!(bench.app.focused_project, 1, "{}", bench.app.status);
    bench.app.focus_project(0);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.settle();
    assert!(bench.app.focused().media_placement_pending());
    bench.app.focus_project(1);
    bench.settle();
    assert!(bench.document().blender_scenes.is_empty());
    bench.app.focus_project(0);
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [scene()]);
    assert_eq!(bench.app.focused().blender.error, None);
    bench.frame(Vec::new(), dialog);
    bench.frame(Vec::new(), dialog);
    assert!(bench.shows("Test frame"));
    bench.app.undo();
    bench.settle();
    assert!(bench.document().blender_scenes.is_empty());
}

#[test]
fn render_keeps_running_in_another_tab_and_publishes_only_on_return() {
    let dir = TempDirectory::new("blender-background");
    let mut bench = saved(&dir);
    let path = dir.path("take.mov");
    let take = path.clone();
    let (started, ready) = crossbeam_channel::bounded(1);
    let (finish, waiting) = crossbeam_channel::bounded(1);
    import(
        &mut bench,
        Arc::new(move |request, _, cancelled| match request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), None)),
            Action::Render(..) => {
                started.send(()).unwrap();
                wait_for_signal(&waiting);
                assert!(!cancelled());
                Ok(Output::Asset(asset(&take), false, false))
            }
            _ => panic!("Unexpected job"),
        }),
    );
    bench.press("Render", dialog);
    wait_for_signal(&ready);
    bench.app.new_project();
    finish.send(()).unwrap();
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.settle();
    assert!(bench.document().media_pool.is_empty());
    assert!(bench.app.projects[0].document.media_pool.is_empty());
    bench.app.focus_project(0);
    bench.settle();
    bench.settle();
    assert_eq!(bench.app.focused().blender.error, None);
    assert_eq!(bench.document().media_pool[0].path, path);
    bench.frame(Vec::new(), dialog);
    assert!(bench.shows("Test frame"));
}

#[test]
fn studio_waits_for_the_first_import_even_before_there_are_scenes() {
    let dir = TempDirectory::new("blender-studio");
    let mut bench = saved(&dir);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    crate::recovery::with_ja_directory(dir.path("recovery"), || bench.app.enable_ja1());
    assert!(bench.app.studio_copy.is_none());
    assert!(bench.app.status.contains("Blender"));
    until(&mut bench, "Test frame");
    assert_eq!(bench.document().blender_scenes, [scene()]);
}

#[test]
fn simultaneous_video_probe_and_blender_import_keep_both_edits_and_place_only_video() {
    let dir = TempDirectory::new("blender-mixed");
    let mut bench = saved(&dir);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    drop(std::mem::take(&mut bench.app.media_workers));
    let path = dir.path("footage.mov");
    bench
        .app
        .probe_tx
        .send((
            bench.app.focused().id,
            path.clone(),
            Ok(*asset(&path)),
            crate::app::ImportSource::External,
        ))
        .unwrap();
    for _ in 0..4 {
        bench.settle();
    }
    let doc = bench.document();
    assert_eq!(doc.media_pool[0].path, path);
    assert_eq!(doc.every_clip().count(), 2);
    assert_eq!(doc.blender_scenes, [scene()]);
    bench.app.undo();
    bench.settle();
    assert!(bench.document().blender_scenes.is_empty());
    assert_eq!(bench.document().every_clip().count(), 2);
}

#[test]
fn moving_a_clip_does_not_invalidate_an_import_or_update() {
    let dir = TempDirectory::new("blender-move");
    let mut bench = saved(&dir);
    let mut changed = scene();
    changed.sha256 = "b".repeat(64);
    let replacement = changed.clone();
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |request, _, _| {
        Ok(Output::Scene(
            match request.action {
                Action::Import(..) => scene(),
                Action::Update(_) => replacement.clone(),
                _ => panic!("Unexpected job"),
            },
            info(),
            None,
        ))
    }));
    for (to, expected) in [(5, scene()), (10, changed)] {
        if to == 5 {
            bench.app.import_media_path(scene().source_path.into());
        } else {
            bench.app.start_blender(Action::Update(scene()));
        }
        bench.app.send_operation(Operation::MoveClip {
            clip: crate::shapes_ui::tests::PLATE,
            to_track: kinewright_core::TrackId(1),
            to: TimeCode(to),
        });
        drop(std::mem::take(&mut bench.app.media_workers));
        bench.settle();
        bench.settle();
        assert_eq!(
            bench.document().tracks[0].clips[0].timeline_start,
            TimeCode(to)
        );
        assert_eq!(bench.document().blender_scenes, [expected]);
    }
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [scene()]);
    assert_eq!(
        bench.document().tracks[0].clips[0].timeline_start,
        TimeCode(10)
    );
}

#[test]
fn replacing_a_branch_after_save_keeps_its_running_job_reachable() {
    let dir = TempDirectory::new("blender-retire");
    let mut bench = saved(&dir);
    let running = bench.app.focused().blender.owners[0].upgrade().unwrap();
    let owner = running.visual_cache_identity().unwrap();
    let progress = Progress {
        id: 42,
        completed: 1,
        total: 9,
    };
    bench.app.focused_mut().blender.active_job = Some((owner, progress));
    bench.app.exit_fix1_branch_action("refresh");
    assert_ne!(
        bench.app.focused().analysis().visual_cache_identity(),
        Some(owner)
    );
    assert_eq!(
        bench.app.focused().blender_progress(),
        Some((owner, progress))
    );
    crate::recovery::with_ja_directory(dir.path("recovery"), || bench.app.enable_ja1());
    assert!(bench.app.studio_copy.is_none());
    assert!(bench.app.status.contains("Blender"));
    bench.press("Cancel", chat_job);
    assert!(bench.shows("1 / 9"));
    assert_eq!(bench.app.status, "cancel sent");
}

#[test]
fn a_taken_id_or_changed_scene_cannot_be_overwritten_by_a_late_result() {
    let dir = TempDirectory::new("blender-collision");
    let mut bench = saved(&dir);
    let mut competing = scene();
    competing.title = "Other".into();
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    bench.app.send_operation(Operation::SetBlenderScene {
        scene: competing.clone(),
        previous_sha256: None,
    });
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [competing.clone()]);
    assert_eq!(bench.app.focused().blender.error.as_deref(), Some(STALE));

    bench.app.start_blender(Action::Update(competing.clone()));
    competing.source_path = "/synthetic/new.blend".into();
    bench.app.send_operation(Operation::SetBlenderScene {
        scene: competing.clone(),
        previous_sha256: Some(competing.sha256.clone()),
    });
    bench.settle();
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [competing]);
    assert_eq!(bench.app.focused().blender.error.as_deref(), Some(STALE));
    assert!(bench.app.focused().blender.panel.is_none());
}

#[test]
fn closing_an_unfocused_project_stops_its_worker() {
    let dir = TempDirectory::new("blender-close");
    let mut bench = saved(&dir);
    let owner = bench.app.focused().id;
    let (started, ready) = crossbeam_channel::bounded(1);
    let (finish, wait) = crossbeam_channel::bounded(1);
    let (stopped, result) = crossbeam_channel::bounded(1);
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |_, _, cancelled| {
        started.send(()).unwrap();
        wait_for_signal(&wait);
        stopped.send(cancelled()).unwrap();
        Ok(Output::Scene(scene(), info(), None))
    }));
    bench.app.import_media_path(scene().source_path.into());
    wait_for_signal(&ready);
    bench.app.new_project();
    bench.app.close_project(owner);
    finish.send(()).unwrap();
    assert!(wait_for_signal(&result));
    bench.settle();
    assert_eq!(bench.app.projects.len(), 1);
    assert!(bench.document().blender_scenes.is_empty());
}

#[test]
fn a_failed_source_check_waits_five_seconds_before_another_attempt() {
    let dir = TempDirectory::new("blender-sources");
    let mut bench = saved(&dir);
    import(
        &mut bench,
        Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))),
    );
    bench.app.focused_mut().blender.refuse_spawn = true;
    let start = Instant::now();
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert_eq!(bench.app.status, "Blender worker unavailable");
    let retry = bench.app.focused().blender.sources.next.unwrap();
    assert!(retry >= start + Duration::from_secs(5));
    assert!(retry <= Instant::now() + Duration::from_secs(5));
    bench.app.status.clear();
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(bench.app.status.is_empty());
    bench.app.focused_mut().blender.sources.next = Some(Instant::now());
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert_eq!(bench.app.status, "Blender worker unavailable");
}

#[test]
fn save_as_keeps_a_cancelling_ui_job_visible_until_the_worker_exits() {
    let dir = TempDirectory::new("blender-save-as-cancel");
    let mut bench = saved(&dir);
    let owner = bench.app.focused().legacy_media().unwrap().identity();
    let (started, ready) = crossbeam_channel::bounded(1);
    let (finish, wait) = crossbeam_channel::bounded(1);
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |_, _, cancelled| {
        started.send(()).unwrap();
        wait_for_signal(&wait);
        assert!(cancelled());
        Err("Blender cancelled.".into())
    }));
    bench.app.import_media_path(scene().source_path.into());
    wait_for_signal(&ready);
    bench.app.focused_mut().blender.active_job = Some((
        owner,
        Progress {
            id: 19,
            completed: 3,
            total: 7,
        },
    ));
    bench
        .app
        .write_project(&dir.path("copy.kinewright"))
        .unwrap();
    assert!(bench.app.focused().blender.pending.is_none());
    bench.press("Cancel", chat_job);
    assert!(bench.shows("3 / 7"));
    assert_eq!(bench.app.status, "cancel sent");
    crate::recovery::with_ja_directory(dir.path("recovery"), || bench.app.enable_ja1());
    assert!(bench.app.studio_copy.is_none());
    assert!(bench.app.status.contains("Blender"));
    finish.send(()).unwrap();
    drop(std::mem::take(&mut bench.app.media_workers));
    assert!(!bench.app.focused().blender_busy());
    assert!(bench.document().blender_scenes.is_empty());
}

fn move_plate(to: i64) -> Operation {
    Operation::MoveClip {
        clip: crate::shapes_ui::tests::PLATE,
        to_track: kinewright_core::TrackId(1),
        to: TimeCode(to),
    }
}

#[test]
fn queued_edits_preserve_a_finished_import_and_render_as_one_undo_step_each() {
    let dir = TempDirectory::new("blender-revision");
    let mut bench = saved(&dir);
    let take = dir.path("take.mov");
    let path = take.clone();
    let jobs = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&jobs);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(move |request, _, _| match request.action {
            Action::Import(..) => {
                seen.lock().unwrap().push("import");
                Ok(Output::Scene(scene(), info(), None))
            }
            Action::Render(..) => {
                seen.lock().unwrap().push("render");
                Ok(Output::Asset(asset(&path), false, false))
            }
            _ => panic!("unexpected job"),
        }));
    bench.app.import_media_path(scene().source_path.into());
    for to in [5, 10] {
        if to == 10 {
            bench.press("Render", dialog);
        }
        drop(std::mem::take(&mut bench.app.media_workers));
        bench.app.send_operation(move_plate(to));
        bench.app.poll_blender(&egui::Context::default());
        bench.settle();
        bench.settle();
        assert_eq!(bench.app.focused().blender.error, None);
        assert_eq!(
            bench.document().tracks[0].clips[0].timeline_start,
            TimeCode(to)
        );
        assert_eq!(bench.document().blender_scenes, [scene()]);
    }
    assert_eq!(bench.document().media_pool.len(), 1);
    assert_eq!(bench.document().media_pool[0].path, take);
    assert_eq!(*jobs.lock().unwrap(), ["import", "render"]);
    bench.app.undo();
    bench.settle();
    assert!(bench.document().media_pool.is_empty());
    assert_eq!(
        bench.document().tracks[0].clips[0].timeline_start,
        TimeCode(10)
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [scene()]);
    bench.app.undo();
    bench.settle();
    assert!(bench.document().blender_scenes.is_empty());
    assert_eq!(
        bench.document().tracks[0].clips[0].timeline_start,
        TimeCode(5)
    );
}

#[test]
fn a_completed_import_waits_for_the_queued_undo() {
    let dir = TempDirectory::new("blender-history");
    let mut bench = saved(&dir);
    let before = bench.document();
    bench.app.send_operation(move_plate(5));
    bench.settle();
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.app.undo();
    bench.app.poll_blender(&egui::Context::default());
    assert!(!bench.app.focused().media_placement_pending());
    bench.settle();
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [scene()]);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn a_conflicting_scene_edit_invalidates_the_finished_render_even_with_the_same_digest() {
    let dir = TempDirectory::new("blender-conflict-scene");
    let mut bench = saved(&dir);
    let take = dir.path("take.mov");
    import(
        &mut bench,
        Arc::new(move |request, _, _| match request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), None)),
            Action::Render(..) => Ok(Output::Asset(asset(&take), false, false)),
            _ => panic!("unexpected job"),
        }),
    );
    bench.press("Render", dialog);
    drop(std::mem::take(&mut bench.app.media_workers));
    let mut changed = scene();
    changed.source_path = "/synthetic/Elsewhere.blend".into();
    bench.app.send_operation(Operation::SetBlenderScene {
        previous_sha256: Some(changed.sha256.clone()),
        scene: changed.clone(),
    });
    bench.app.poll_blender(&egui::Context::default());
    assert!(bench.app.focused().media_placement_pending());
    bench.settle();
    bench.settle();
    assert_eq!(bench.document().blender_scenes, [changed]);
    assert!(bench.document().media_pool.is_empty());
    assert_eq!(bench.app.focused().blender.error.as_deref(), Some(STALE));
}

#[test]
fn repeated_conflicts_stop_publishing_without_changing_the_timeline() {
    let dir = TempDirectory::new("blender-conflict-limit");
    let mut bench = saved(&dir);
    bench.app.new_project();
    bench.app.focus_project(0);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    drop(std::mem::take(&mut bench.app.media_workers));
    for to in [1, 2, 3, 4] {
        bench.app.send_operation(move_plate(to));
        bench.app.poll_blender(&egui::Context::default());
        assert!(bench.app.focused().media_placement_pending());
        // Drain the conflict in the background. The next move will be queued
        // before this project is polled for publication again.
        bench
            .app
            .focused()
            .core
            .request(kinewright_core::Command::Query(
                kinewright_core::Query::Document,
            ))
            .unwrap();
        bench.app.focus_project(1);
        bench.settle();
        bench.app.focus_project(0);
        assert_eq!(
            bench.document().tracks[0].clips[0].timeline_start,
            TimeCode(to)
        );
    }
    bench.settle();
    bench.settle();
    assert!(bench.app.focused().blender.pending.is_none());
    assert_eq!(bench.app.focused().blender.error.as_deref(), Some(STALE));
    assert!(bench.document().blender_scenes.is_empty());
    bench.app.undo();
    bench.settle();
    assert_eq!(
        bench.document().tracks[0].clips[0].timeline_start,
        TimeCode(3)
    );
}

#[cfg(test)]
mod tests {
    #[track_caller]
    pub(super) fn wait_for_signal<T>(receiver: &crossbeam_channel::Receiver<T>) -> T {
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("Blender test worker signal within 10 seconds")
    }
}
