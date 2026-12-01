//! Close composition uses real source readers, sidecar and recorder IO, and `SessionMedia`.
use super::*;
use kinewright_agent::writer_host::{
    ProtocolFixture, ProtocolFixtureMode, RecoveryPhase, SessionRoots,
};
use kinewright_project::{
    bundle_records::ProjectId, editing_session::Ja1EditingSession, storage_budget::StorageLimits,
};

fn jh_marker() -> Command {
    Command::Do(Operation::AddMarker {
        marker: kinewright_core::Marker {
            id: kinewright_core::MarkerId(91),
            position: TimeCode::ZERO,
            label: "Accepted outside the UI update".into(),
            color_token: 0,
        },
    })
}

fn jh2_checkpoint_replay(save_as: bool, redo: bool) {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "jh-checkpoint-history");
    let (mut app, _) = in1_tests::in1_harness(Document::default());
    let named = directory.path("project.kinewright");
    app.write_project(&named).unwrap();
    let core = app.focused().core.clone();
    core.request(jh_marker()).unwrap();
    if redo {
        core.request(Command::Undo).unwrap();
    }
    in1_tests::in1_drain_core(&mut app, 0);
    let target = if save_as {
        directory.path("copy.kinewright")
    } else {
        named
    };
    app.write_project(&target).unwrap();
    let saved = kinewright_project::load_document(&target).unwrap().0;
    let Event::DocumentChanged { doc, .. } = core
        .request(if redo { Command::Redo } else { Command::Undo })
        .unwrap()
    else {
        panic!("the live history must accept the edit");
    };
    assert_ne!(&saved, doc.as_ref());
    let recovery = &app.focused().recovery;
    recovery.ja_observe().unwrap();
    assert_eq!(
        &crate::recovery::recovered_document_at(recovery.journal_path()),
        doc.as_ref()
    );
    let aliases = directory.path("aliases");
    std::fs::create_dir(&aliases).unwrap();
    let alias = aliases.join("aliased.journal");
    std::fs::copy(recovery.journal_path(), &alias).unwrap();
    assert_eq!(
        kinewright_project::recovery::pending_journal_for_project(&aliases, &target).unwrap(),
        Some(alias)
    );
}

#[test]
fn jh2_undo_after_save_replays_live_document() {
    jh2_checkpoint_replay(false, false);
}

#[test]
fn jh2_redo_after_save_replays_live_document() {
    jh2_checkpoint_replay(false, true);
}

#[test]
fn jh2_undo_after_save_as_replays_live_document() {
    jh2_checkpoint_replay(true, false);
}

#[test]
fn jh2_redo_after_save_as_replays_live_document() {
    jh2_checkpoint_replay(true, true);
}

fn jh2_restore_over_open_project(replace: bool) {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "jh-restore-open-project");
    let recovery_directory = directory.path("recovery");
    let (mut app, _) = crate::recovery::with_ja_directory(recovery_directory.clone(), || {
        in1_tests::in1_harness(Document::default())
    });
    let project = directory.path("open.kinewright");
    app.write_project(&project).unwrap();
    let source = recovery_directory.join("crashed.journal");
    let mut bytes = kinewright_project::recovery::JOURNAL_MAGIC.to_vec();
    serde_json::to_writer(
        &mut bytes,
        &serde_json::json!({
            "format_version": kinewright_core::PROJECT_FORMAT_VERSION,
            "project_path": project,
            "initial_document": Document::default(),
        }),
    )
    .unwrap();
    let Command::Do(edit) = jh_marker() else {
        unreachable!()
    };
    bytes.push(b'\n');
    serde_json::to_writer(&mut bytes, &JournalCommand::Do(edit)).unwrap();
    bytes.push(b'\n');
    std::fs::write(&source, &bytes).unwrap();
    app.projects[0].recovery.capture_pending_for_test(&source);
    let request = app.projects[0].recovery.pending_restore_for_test(&source);
    let admission = if replace {
        Ok(recovery_directory)
    } else {
        Err(kinewright_project::RecoveryDirectoryRefusal::NoStateFolder)
    };
    crate::recovery::with_directory_result(admission, || app.apply_restore_request(request));
    assert_eq!(app.projects.len(), 2);
    let replacement = app.focused().recovery.journal_path().to_path_buf();
    let live = Arc::clone(&app.focused().document);
    drop(app);
    if replace {
        assert!(!source.exists(), "the synced replacement covers the source");
        assert_eq!(
            &crate::recovery::recovered_document_at(&replacement),
            live.as_ref()
        );
    } else {
        assert_eq!(
            std::fs::read(&source).expect("the only durable copy survives"),
            bytes
        );
        assert_eq!(
            &crate::recovery::recovered_document_at(&source),
            live.as_ref()
        );
    }
}

#[test]
fn jh2_restore_over_open_project_syncs_a_replacement() {
    jh2_restore_over_open_project(true);
}

#[test]
fn jh2_restore_without_a_replacement_keeps_the_source() {
    jh2_restore_over_open_project(false);
}

fn jh2_coalesced_marker(journal_charge: usize) -> Command {
    let Command::Do(edit) = jh_marker() else {
        unreachable!()
    };
    let mut record = JournalCommand::DoBatchCoalesced {
        operations: vec![edit],
        coalesce_key: String::new(),
    };
    let framing = serde_json::to_vec(&record).unwrap().len() + 128;
    let JournalCommand::DoBatchCoalesced { coalesce_key, .. } = &mut record else {
        unreachable!()
    };
    *coalesce_key = "k".repeat(journal_charge - framing);
    record.into()
}

#[test]
fn jh2_refused_card_edit_reconciles_its_token_and_can_retry() {
    let (mut app, _) = in1_tests::in1_harness(Document::default());
    let core = app.focused().core.clone();
    let stalled = Arc::new(Gate::default());
    let append = Arc::clone(&stalled);
    app.focused()
        .recovery
        .set_append_hook(Arc::new(move || append.hold()));
    core.request(jh2_coalesced_marker(4 << 20)).unwrap();
    stalled.entered();
    in1_tests::in1_drain_core(&mut app, 0);
    let incident = {
        let mut log = app.focused().incidents.write().unwrap();
        log.observe(IncidentObservation::plain(
            IncidentCode::Label(LabelIncident::Project),
            IncidentSubject::Project,
            "A marker label needs recovery",
            app.focused().revision,
        ));
        log.all().next().unwrap().id
    };
    let click = |app: &mut KinewrightApp| {
        app.send_incident_recovery(
            0,
            incident,
            Operation::SetMarkerParam {
                marker: MarkerId(91),
                name: "label".into(),
                value: ParamValue::Text("retried".into()),
            },
            IncidentOutcome::Applied,
        );
        core.change_id().unwrap();
        app.poll_background(&egui::Context::default());
    };
    click(&mut app);
    let (cleared, refused) = (
        app.pending_router_applies.is_empty(),
        app.status.contains("journal"),
    );
    stalled.release();
    let _ = app.focused().recovery.ja_observe();
    assert!(refused);
    assert!(cleared, "a refused card edit must release its token");
    click(&mut app);
    assert!(app.pending_router_applies.is_empty());
    let recovery = &app.focused().recovery;
    recovery.ja_observe().unwrap();
    let recovered = crate::recovery::recovered_document_at(recovery.journal_path());
    assert_eq!(recovered.markers[0].label, "retried");
}

#[test]
fn jh2_empty_journal_admits_one_oversized_coalesced_edit() {
    let (app, _) = in1_tests::in1_harness(Document::default());
    let project = app.focused();
    let stalled = Arc::new(Gate::default());
    let append = Arc::clone(&stalled);
    project
        .recovery
        .set_append_hook(Arc::new(move || append.hold()));
    project.core.request(jh2_coalesced_marker(5 << 20)).unwrap();
    stalled.entered();
    let refused = project.core.request(Command::Undo);
    stalled.release();
    assert_eq!(
        refused.unwrap_err().error,
        kinewright_project::operation_actor::Error::JournalBackpressure
    );
    project.recovery.ja_observe().unwrap();
    let restored = crate::recovery::recovered_document_at(project.recovery.journal_path());
    assert_eq!(restored.markers[0].id, MarkerId(91));
    project.core.request(Command::Undo).unwrap();
    project.recovery.ja_observe().unwrap();
    assert!(
        crate::recovery::recovered_document_at(project.recovery.journal_path())
            .markers
            .is_empty()
    );
}

#[test]
fn jh_clean_tab_close_does_not_unlink_an_edit_accepted_after_save() {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "jh-clean-close");
    let (mut app, _) = crate::recovery::with_ja_directory(directory.path("recovery"), || {
        in1_tests::in1_harness(Document::default())
    });
    app.write_project(&directory.path("saved.kinewright"))
        .unwrap();
    let journal = app.projects[0].recovery.journal_path().to_path_buf();
    app.new_project();
    assert!(!app.projects[0].is_dirty());
    app.projects[0].core.request(jh_marker()).unwrap();
    app.request_close_project(0);
    let recovered = crate::recovery::recovered_document_at(&journal);
    assert_eq!(recovered.markers[0].id, kinewright_core::MarkerId(91));
}

#[test]
fn jh_native_teardown_preserves_a_stalled_journal_without_joining() {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "jh-native-exit");
    let (app, _) = crate::recovery::with_ja_directory(directory.path("recovery"), || {
        in1_tests::in1_harness(Document::default())
    });
    let journal = app.projects[0].recovery.journal_path().to_path_buf();
    let project = &app.projects[0];
    project.core.request(jh_marker()).unwrap();
    project.recovery.ja_observe().unwrap();
    let stalled = Arc::new(Gate::default());
    let append = Arc::clone(&stalled);
    project
        .recovery
        .set_append_hook(Arc::new(move || append.hold()));
    let add = |id| {
        project
            .core
            .request(Command::Do(Operation::AddMarker {
                marker: kinewright_core::Marker {
                    id: kinewright_core::MarkerId(id),
                    position: TimeCode::ZERO,
                    label: format!("Accepted edit {id}"),
                    color_token: 0,
                },
            }))
            .unwrap();
    };
    add(92);
    stalled.entered();
    add(93);
    let returned = stalled.frame_before(Duration::from_secs(2), || {
        crate::recovery::at_drain_timeout(Duration::from_millis(10), || drop(app));
    });
    assert!(returned, "native shutdown joined a stalled writer");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match kinewright_project::legacy_io::LockedJournal::open_for_removal(&journal) {
            Ok(journal) => {
                drop(journal);
                break;
            }
            Err(error)
                if kinewright_project::legacy_io::journal_removal_contended(&error)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("native teardown did not leave a finished journal: {error}"),
        }
    }
    let recovered = crate::recovery::recovered_document_at(&journal);
    assert_eq!(recovered.markers.len(), 3);
    assert!(recovered.markers.iter().any(|marker| marker.id.0 == 93));
}

#[test]
fn jh_failed_close_keeps_journal_and_releases_the_studio_attachment_slot() {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "jh-close-owner");
    let (mut app, _) = in1_tests::in1_harness(Document::default());
    let project = &mut app.projects[0];
    let journal = project.recovery.journal_path().to_path_buf();
    let io = Arc::new(Gate::default());
    let hold = Arc::clone(&io);
    project
        .recovery
        .set_append_hook(Arc::new(move || hold.hold()));
    project.core.request(jh_marker()).unwrap();
    io.entered();
    let prepared = project.request_close("fixture Close");
    let closed = crate::recovery::at_drain_timeout(Duration::from_millis(10), || {
        project.finish_close(prepared, None)
    });
    io.release();
    assert!(!closed);
    let _ = project.recovery.ja_observe();
    assert_eq!(
        crate::recovery::recovered_document_at(&journal).markers[0].id,
        kinewright_core::MarkerId(91)
    );
    Ja1EditingSession::new(directory.root(), &project.core, StorageLimits::default())
        .unwrap_or_else(|error| panic!("Studio must acquire the actor after Close fails: {error}"));
}

fn keep_note(project: &mut ProjectSession, directory: &Path, identity: ProjectId) -> PathBuf {
    let file = directory.join(format!("{}.json", identity.as_str()));
    project
        .studio
        .feedback
        .open(Ok(identity), Ok(directory.to_path_buf()))
        .unwrap();
    let branch = kinewright_project::bundle_records::BranchId::fresh().unwrap();
    let history = project.core.export_history().unwrap();
    let cut = crate::studio_feedback::AcceptedCut::of(&branch, &history).unwrap();
    project.studio.feedback.drafts.push(Draft {
        comment: CommentId::fresh().unwrap(),
        text: "Saved before any host or acknowledgement wait".into(),
        strokes: vec![],
        state: DraftState::Editing,
        live: true,
        origin: Origin::Captured {
            proof: FrameProof {
                version: 1,
                shown: Shown::Cut { cut },
                frame: 0,
                fps: FrameRate {
                    numerator: 30,
                    denominator: 1,
                },
                raster: [16, 9],
                orientation: Orientation::Upright,
                pixels: None,
                bound: BoundIdentity {
                    frame_id: 1,
                    epoch: 1,
                    seq: 1,
                    stale: false,
                },
            },
            readback: None,
            snapshot: None,
            layers: vec![],
            layer: None,
        },
    });
    project.studio.feedback.changed = true;
    file
}
fn kept_note(path: &Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|value| {
            value["drafts"][0]["text"] == "Saved before any host or acknowledgement wait"
        })
}

#[expect(
    clippy::too_many_lines,
    reason = "one exit lifecycle preserves local text before joining pending ownership work"
)]
fn incomplete_quit(studio: bool) {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "exit-fix2-pending");
    let (mut app, _) = in1_tests::in1_harness(Document::default());
    let owner = Ja1EditingSession::new(
        directory.root(),
        &app.projects[0].core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut pending = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
    let transfer = pending.owner.prepare_host_attachment().unwrap();
    let descriptor = transfer.source.unwrap();
    let service = transfer.source_service.unwrap();
    let reader = service
        .open_borrowed_source(&descriptor, &transfer.inputs)
        .unwrap();
    drop(transfer.history);
    app.projects[0].ja1 = Some(pending);
    app.new_project();
    let healthy_id = app.projects[1].id;
    let named = if studio {
        let (temp, mut attachment) = crate::ja1_attachment::tests::named();
        let path = attachment.project_path().unwrap();
        let fixture = ProtocolFixture::new(temp.root(), ProtocolFixtureMode::Dormant);
        let writer = attachment
            .launch_protocol_fixture(
                SessionRoots {
                    read: vec![temp.root().into()],
                    write: vec![temp.root().into()],
                },
                temp.path("scheduler"),
                &fixture,
            )
            .unwrap();
        assert!(fixture.wait_recovery(RecoveryPhase::Completed, Duration::from_secs(5)));
        attachment.fixture_host = Some(writer);
        app.projects[1].ja1 = Some(attachment);
        app.projects[1].install_ja1_view();
        Some((temp, path, fixture))
    } else {
        app.focus_project(1);
        let path = directory.path("healthy.kinewright");
        app.write_project(&path).unwrap();
        None
    };
    let path = named.as_ref().map_or_else(
        || directory.path("healthy.kinewright"),
        |(_, path, _)| path.clone(),
    );
    let host = app.projects[1]
        .ja1
        .as_ref()
        .and_then(crate::ja1_attachment::Ja1Attachment::host_client);
    let expected = serde_json::to_value(app.projects[1].core.export_history().unwrap()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let identity = app.projects[1].ja1.as_ref().map_or_else(
        || ProjectId::fresh().unwrap(),
        |attachment| attachment.studio_project_id().unwrap(),
    );
    let note = keep_note(&mut app.projects[1], &directory.path("notes"), identity);
    app.discarded_close_revisions = app
        .projects
        .iter()
        .map(|project| (project.id, project.revision))
        .collect();
    app.request_exit(&egui::Context::default());
    assert!(!app.allow_close);
    assert!(
        !app.projects.iter().any(|project| project.id == healthy_id),
        "EXIT_FIX2_NO_DEAD_HEALTHY_TAB studio={studio}"
    );
    assert_eq!(app.projects.len(), 1);
    assert!(
        app.status.contains("readers") || app.status.contains("cleanup"),
        "{}",
        app.status
    );
    assert!(kept_note(&note));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    app.retirement.join();
    if studio {
        assert!(
            host.unwrap()
                .request(kinewright_agent::writer_host::HostCommand::Status)
                .is_err(),
            "EXIT_FIX2_COMPLETED_HOST_RETIRED"
        );
        let reopened = Ja1EditingSession::open(
            &path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(reopened.core().export_history().unwrap()).unwrap(),
            expected,
            "EXIT_FIX2_REOPEN_EXACT_STUDIO"
        );
    } else {
        assert_eq!(
            serde_json::to_value(kinewright_project::load_document(&path).unwrap().0).unwrap(),
            expected["history"]["document"],
            "EXIT_FIX2_REOPEN_EXACT_LEGACY"
        );
    }
    drop(reader);
    app.discarded_close_revisions = app
        .projects
        .iter()
        .map(|project| (project.id, project.revision))
        .collect();
    app.request_exit(&egui::Context::default());
    assert!(app.allow_close && app.projects.is_empty());
}
#[test]
fn exit_fix2_incomplete_quit_removes_healthy_legacy_project() {
    incomplete_quit(false);
}
#[test]
fn exit_fix2_incomplete_quit_removes_healthy_studio_project() {
    incomplete_quit(true);
}

fn acknowledgement_order(recorder: bool) {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "exit-fix2-ack");
    let (mut app, _) = in1_tests::in1_harness(Document::default());
    app.write_project(&directory.path("first.kinewright"))
        .unwrap();
    app.new_project();
    let (studio_directory, mut attachment) = crate::ja1_attachment::tests::named();
    let fixture = ProtocolFixture::new(studio_directory.root(), ProtocolFixtureMode::Dormant);
    let writer = attachment
        .launch_protocol_fixture(
            SessionRoots {
                read: vec![studio_directory.root().into()],
                write: vec![studio_directory.root().into()],
            },
            studio_directory.path("scheduler"),
            &fixture,
        )
        .unwrap();
    assert!(fixture.wait_recovery(RecoveryPhase::Completed, Duration::from_secs(5)));
    let identity = attachment.studio_project_id().unwrap();
    app.projects[1].ja1 = Some(attachment);
    app.projects[1].install_ja1_view();
    let note = keep_note(&mut app.projects[1], &directory.path("notes"), identity);
    let io = Arc::new(Gate::default());
    let closing = Arc::new(Gate::default());
    let append = Arc::clone(&io);
    if recorder {
        app.projects[0]
            .recovery
            .set_append_hook(Arc::new(move || append.hold()));
        app.projects[0]
            .core
            .request(Command::Do(Operation::AddTrack {
                track: Track {
                    name: None,
                    id: TrackId(333),
                    kind: TrackKind::Video,
                    sync_lock: true,
                    clips: vec![],
                },
            }))
            .unwrap();
        io.entered();
    } else {
        let sidecar = Arc::clone(&io);
        app.projects[0]
            .sidecar_writer
            .set_rename_hook(Arc::new(move || sidecar.hold()));
        app.focus_project(0);
        app.projects[0]
            .incidents
            .write()
            .unwrap()
            .observe(sidecar_write_failed_observation(
                "fixture sidecar write",
                app.projects[0].revision,
            ));
    }
    let journal = app.projects[0].recovery.journal_path().to_path_buf();
    let close_gate = Arc::clone(&closing);
    app.discarded_close_revisions = app
        .projects
        .iter()
        .map(|project| (project.id, project.revision))
        .collect();
    let observed = std::thread::scope(|scope| {
        let check = scope.spawn(|| {
            if recorder {
                closing.entered();
            } else {
                io.entered();
            }
            let preserved = kept_note(&note) && writer.shutdown_requested();
            closing.release();
            io.release();
            preserved
        });
        if recorder {
            crate::recovery::at_close(
                journal,
                move || close_gate.hold(),
                || app.request_exit(&egui::Context::default()),
            );
        } else {
            app.request_exit(&egui::Context::default());
        }
        check.join().unwrap()
    });
    assert!(
        observed,
        "EXIT_FIX2_ALL_SAVES_AND_HOST_STOPS_PRECEDE_ACK recorder={recorder}"
    );
    assert!(app.allow_close && app.projects.is_empty());
    assert!(fixture.observations().is_empty());
}
#[test]
fn exit_fix2_sidecar_ack_follows_other_projects_saves_and_host_stop() {
    acknowledgement_order(false);
}
#[test]
fn exit_fix2_recorder_io_follows_other_projects_saves_and_host_stop() {
    acknowledgement_order(true);
}

struct HeldSessionMedia {
    media: Arc<dyn Export>,
    gate: Arc<Gate>,
    first: std::sync::atomic::AtomicBool,
}
impl Export for HeldSessionMedia {
    fn export(
        &self,
        out: &Path,
        settings: ExportSettings,
        progress: ProgressSink,
    ) -> Result<(), MediaError> {
        if self.first.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.gate.hold();
        }
        self.media.export(out, settings, progress)
    }
}
#[test]
fn exit_fix2_studio_activation_preserves_running_and_queued_session_media_exports() {
    let directory = TempDirectory::new_in(&workspace_target_dir(), "exit-fix2-real-export");
    let mut document = renderable_document(3);
    document.resolution = (64, 64);
    document.tracks[0].clips[0].content = ClipContent::Solid(kinewright_core::SolidColor {
        r: 90,
        g: 70,
        b: 40,
    });
    let (mut app, _) = in1_tests::in1_harness(document);
    let media = app.projects[0].media();
    let gate = Arc::new(Gate::default());
    let exporter = Arc::new(HeldSessionMedia {
        media: media.exporter,
        gate: Arc::clone(&gate),
        first: std::sync::atomic::AtomicBool::new(true),
    });
    let queue = ExportQueue::with_lut_project_path(
        exporter,
        media.analysis,
        Arc::clone(&app.projects[0].agent_project_path),
    )
    .unwrap();
    app.projects[0].exports = Some(queue.clone());
    let request = |name| QueueExportRequest {
        output_path: directory.path(name),
        profile: DeliveryProfile::SourceMaster,
        focus_x_percent: 50,
        focus_y_percent: 50,
        overwrite: false,
        verify: false,
        delivery_bit_depth: DeliveryEncodeDepth::default(),
        normalize_loudness: false,
    };
    let first = queue
        .enqueue(&app.projects[0].document, request("first.mp4"))
        .unwrap()
        .id;
    gate.entered();
    let second = queue
        .enqueue(&app.projects[0].document, request("second.mp4"))
        .unwrap()
        .id;
    assert_eq!(queue.get(first).unwrap().state, ExportJobState::Running);
    assert_eq!(queue.get(second).unwrap().state, ExportJobState::Queued);
    let journal = app.projects[0].recovery.journal_path().to_path_buf();
    app.enable_ja1();
    let refused =
        app.status == "Wait for the export to finish, or cancel it, before turning on Studio";
    let unchanged = app.projects[0].ja1.is_none()
        && journal.is_file()
        && app.projects[0].legacy_media().is_some();
    gate.release();
    queue.close_admission();
    queue.join();
    assert!(
        refused && unchanged,
        "EXIT_FIX2_ACTIVATION_REFUSES_BEFORE_REVOCATION"
    );
    for (job, name) in [(first, "first.mp4"), (second, "second.mp4")] {
        assert_eq!(
            queue.get(job).unwrap().state,
            ExportJobState::Completed,
            "EXIT_FIX2_BOTH_ACCEPTED_OUTPUTS"
        );
        assert!(std::fs::metadata(directory.path(name)).unwrap().len() > 0);
        assert!(
            app.projects[0]
                .media()
                .analysis
                .probe(&directory.path(name))
                .is_ok()
        );
    }
}
