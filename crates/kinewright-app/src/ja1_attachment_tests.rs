#![allow(clippy::too_many_lines)]
use super::*;
#[cfg(target_os = "linux")]
use kinewright_core::{Operation, Track, TrackId, TrackKind};
#[cfg(target_os = "linux")]
use kinewright_media::test_support::TempDirectory;
#[cfg(target_os = "linux")]
use kinewright_project::{
    bundle::{BundleSaveReport, BundleWriteAdmission, LoadedBundle, ProjectBundle},
    bundle_rescue::RescueOutcome,
    namespace::DestinationInspection,
};

#[test]
fn c9_fix1_manual_gate_controls_the_save_requirement_message() {
    let attached = manual_status_message("Studio writer host attached.", false);
    assert!(attached.contains("Save once to keep editing here"));
    assert!(attached.contains("timeline is read-only"));
    assert!(!attached.contains("Your manual edit stays"));
    assert_eq!(
        manual_status_message(&attached, true),
        "Studio writer host attached."
    );
    assert_eq!(manual_status_message(&attached, false), attached);
    assert_eq!(
        manual_status_message("Saved the current edit.", true),
        "Saved the current edit."
    );
    let refused = manual_status_message("The destination could not be saved.", false);
    assert!(refused.starts_with("The destination could not be saved."));
    assert!(refused.contains("Save once"));
}

#[cfg(target_os = "linux")]
#[test]
fn s3_fix1_import_lost_first_commit_recovers() {
    s3_fix1_lost_first_commit(false);
}

#[cfg(target_os = "linux")]
#[test]
fn s3_fix1_colour_lost_first_commit_recovers() {
    s3_fix1_lost_first_commit(true);
}

#[cfg(target_os = "linux")]
fn s3_fix1_lost_first_commit(colour: bool) {
    let (temp, mut app, path) = s2h_fix3_app(false);
    let source = temp.path("accepted.wav");
    std::fs::write(
        &source,
        kinewright_media::test_support::wav_f32(&vec![0.25; 4800], 48_000, 1),
    )
    .unwrap();
    if colour {
        app.apply(Action::ImportMedia(source.clone())).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.is_dirty() && std::time::Instant::now() < deadline {
            app.poll_host();
            std::thread::yield_now();
        }
        assert!(!app.is_dirty());
    }
    let proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("commit_history", true);
    if colour {
        let history = app.owner.core().export_history().unwrap();
        let operation =
            crate::color_ui::assume_sdr_rec709_operation(&history.history().document.media_pool[0]);
        app.apply(Action::ChangeMediaInterpretation(Box::new(operation)))
            .unwrap();
    } else {
        app.apply(Action::ImportMedia(source.clone())).unwrap();
    }
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !app.read_only() && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
    assert!(app.read_only());
    assert_continuity_owner(
        app.owner.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    std::fs::remove_file(source).unwrap();
    app.apply(Action::Retry).unwrap();
    s2h_fix3_wait(&mut app);
    assert!(!app.read_only(), "C0_FIX1_ACCEPTED_SUFFIX: {}", app.message);
    app.apply(Action::Save).unwrap();
    assert!(!app.is_dirty(), "{}", app.message);
    let restored = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_continuity_owner(
        &restored,
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s3_owned_colour_reply_loss_preserves_prior_interpretation_for_undo() {
    let (temp, mut app, path) = s2h_fix3_app(false);
    let source = temp.path("colour.wav");
    std::fs::write(
        &source,
        kinewright_media::test_support::wav_f32(&vec![0.25; 4800].into_boxed_slice(), 48_000, 1),
    )
    .unwrap();
    app.apply(Action::ImportMedia(source)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.is_dirty() && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::yield_now();
    }
    assert!(!app.is_dirty(), "import setup must commit");
    let before = app.owner.core().export_history().unwrap();
    let asset = &before.history().document.media_pool[0];
    let operation = crate::color_ui::assume_sdr_rec709_operation(asset);
    let mut expected = (*before.history().document).clone();
    operation.apply(&mut expected).unwrap();
    let before = serde_json::to_value(before).unwrap();
    let proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("prepare_media_interpretation", false);
    assert!(
        app.apply(Action::ChangeMediaInterpretation(Box::new(operation)))
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        before
    );
    assert!(app.read_only());
    let _ = app.poll_host();
    assert!(
        app.read_only(),
        "Status cannot thaw an unconfirmed interpretation grant"
    );
    app.apply(Action::Retry).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.is_dirty() && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::yield_now();
    }
    assert!(
        !app.is_dirty(),
        "interpretation must commit after exact replay"
    );
    assert_eq!(
        *app.owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document,
        expected
    );
    app.send_manual(Command::Undo).unwrap();
    app.settle_manual_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while (app.is_dirty()
        || app
            .owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document
            .as_ref()
            != &serde_json::from_value::<Document>(before["history"]["document"].clone()).unwrap())
        && std::time::Instant::now() < deadline
    {
        app.poll_host();
        std::thread::yield_now();
    }
    assert_eq!(
        *app.owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document,
        serde_json::from_value::<Document>(before["history"]["document"].clone()).unwrap()
    );
    assert!(
        !app.is_dirty(),
        "old interpretation must remain saveable after undo"
    );
    let restored = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(
        restored.export_history().unwrap(),
        app.owner.core().export_history().unwrap()
    );
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s3_owned_import_lost_reply_refreshes_the_gui_lease_once() {
    let (project_directory, mut app, path) = s2h_fix3_app(false);
    let external = TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "s3-chosen-external-input",
    );
    assert!(!external.root().starts_with(project_directory.root()));
    let source = external.path("owned.wav");
    std::fs::write(
        &source,
        kinewright_media::test_support::wav_f32(
            &kinewright_media::test_support::tone(523.25, 0.2, 48_000, 48_000),
            48_000,
            1,
        ),
    )
    .unwrap();
    let before = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("prepare_owned_media", false);
    assert!(app.apply(Action::ImportMedia(source.clone())).is_err());
    assert!(app.read_only());
    assert!(!app.retention_lost);
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        before
    );
    std::fs::remove_file(source).unwrap();
    let _ = app.poll_host();
    assert!(
        app.read_only(),
        "Status cannot thaw an unconfirmed input grant"
    );
    app.apply(Action::Retry).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.is_dirty() && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::yield_now();
    }
    let history = app.owner.core().export_history().unwrap();
    assert_eq!(history.history().document.media_pool.len(), 1);
    assert!(!app.read_only(), "{}", app.message);
    assert!(!app.is_dirty(), "{}", app.message);
    let restored = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(restored.export_history().unwrap(), history);
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s3_owned_pending_import_host_death_preserves_both_gui_contexts() {
    use kinewright_agent::writer_host::SessionRoots;
    for named in [false, true] {
        let (temp, mut app, project_path) = if named {
            s2h_fix3_app(false)
        } else {
            let temp = temp();
            let core = Core::for_test(doc()).unwrap();
            let owner = kinewright_project::editing_session::Ja1EditingSession::new(
                temp.root(),
                &core,
                StorageLimits::default(),
            )
            .unwrap();
            let mut app = Ja1Attachment::new(owner).unwrap();
            app.launch_host_at(
                &host::executable(),
                "s3-unsaved-host-death".into(),
                SessionRoots {
                    read: vec![temp.root().into()],
                    write: vec![temp.root().into()],
                },
            )
            .unwrap();
            let path = temp.path("unused.kinewright");
            (temp, app, path)
        };
        let source = temp.path("pending.wav");
        std::fs::write(
            &source,
            kinewright_media::test_support::wav_f32(
                &vec![0.25; 4800].into_boxed_slice(),
                48_000,
                1,
            ),
        )
        .unwrap();
        let retained_source = app.owner.source().map(|source| {
            let store = source.store();
            (
                store.usage_handle(),
                store
                    .resolved_root()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .to_path_buf(),
            )
        });
        let proxy = app.host.as_mut().unwrap().drop_http_reply(
            if named {
                "prepare_owned_media"
            } else {
                "refresh_unsaved_inputs"
            },
            false,
        );
        assert!(app.apply(Action::ImportMedia(source)).is_err());
        let retained = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
        let persisted_root = named.then(|| std::fs::read(&project_path).unwrap());
        let charged = retained_source.as_ref().map(|(usage, _)| usage().unwrap());
        if let Some(charged) = &charged {
            assert!(charged.physical_bytes > 0);
        }
        app.host.as_mut().unwrap().kill_owned_child();
        let _ = app.poll_host();
        assert!(app.read_only());
        assert!(
            app.retention_lost,
            "confirmed host death must retain the freeze"
        );
        assert!(app.apply(Action::Retry).is_err());
        let destination = temp.path("refused-rescue.kinewright");
        assert!(app.apply(Action::SaveAs(destination.clone())).is_err());
        assert!(!destination.exists());
        assert_eq!(
            serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
            retained
        );
        if let Some((usage, source_root)) = retained_source {
            assert!(source_root.exists());
            assert_eq!(
                usage().unwrap().physical_bytes,
                charged.unwrap().physical_bytes
            );
            assert!(!usage().unwrap().damaged_accounting);
        }
        if let Some(persisted_root) = persisted_root {
            assert_eq!(std::fs::read(&project_path).unwrap(), persisted_root);
            let restored = LoadedBundle::read(
                &project_path,
                &kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default(),
                ),
            )
            .unwrap()
            .open_manual()
            .unwrap();
            assert_eq!(
                serde_json::to_value(restored.export_history().unwrap()).unwrap(),
                retained
            );
        }
        drop(proxy);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s3_owned_unsaved_host_import_transfers_its_new_manifest_on_first_save() {
    use kinewright_agent::writer_host::{
        HostCommand, HostSnapshot, HostSourceBinding, SessionRoots, SourceServer,
    };
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    app.launch_host_at(
        &host::executable(),
        "s3-unsaved-import".into(),
        SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
    )
    .unwrap();
    let foreign_core = Core::for_test(doc()).unwrap();
    let mut foreign = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &foreign_core,
        StorageLimits::default(),
    )
    .unwrap();
    let transfer = foreign.prepare_host_attachment().unwrap();
    let foreign_server = SourceServer::start(transfer.source_service.unwrap()).unwrap();
    let refused = app
        .host_client()
        .unwrap()
        .request(HostCommand::RefreshUnsavedInputs {
            binding: HostSourceBinding {
                source: transfer.source,
                inputs: Some(transfer.inputs),
                callback: foreign_server.bootstrap(),
            },
            snapshot: HostSnapshot::from_history(transfer.history).unwrap(),
        })
        .unwrap();
    assert_eq!(
        refused.error.as_ref().map(|error| error.code.as_str()),
        Some("unsaved_input_context")
    );
    drop(foreign_server);
    assert!(foreign.close_originating_source().unwrap());
    let source = temp.path("unsaved.wav");
    std::fs::write(
        &source,
        kinewright_media::test_support::wav_f32(
            &kinewright_media::test_support::tone(659.25, 0.2, 48_000, 48_000),
            48_000,
            1,
        ),
    )
    .unwrap();
    let proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("refresh_unsaved_inputs", false);
    assert!(app.apply(Action::ImportMedia(source.clone())).is_err());
    assert!(
        app.read_only(),
        "unsaved import cannot bypass first-save manual gating"
    );
    assert_eq!(
        core.export_history()
            .unwrap()
            .history()
            .document
            .media_pool
            .len(),
        1
    );
    std::fs::remove_file(source).unwrap();
    app.apply(Action::Retry).unwrap();
    assert!(app.read_only());
    assert!(app.imported_media.is_some());
    let destination = temp.path("imported.kinewright");
    app.apply(Action::FirstSave(destination.clone())).unwrap();
    assert!(!app.read_only(), "{}", app.message);
    let restored = LoadedBundle::read(
        &destination,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(
        restored.export_history().unwrap(),
        core.export_history().unwrap()
    );
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn c9_fix1_unsaved_studio_activation_requires_first_save_before_manual_edit() {
    crate::app::ja_c9_bootstrap_save_witness(false);
}

#[cfg(target_os = "linux")]
#[test]
fn c9_fix1_dirty_named_studio_activation_requires_save_before_manual_edit() {
    crate::app::ja_c9_bootstrap_save_witness(true);
}

/// Shared C5 independent history/byte oracles, driven through the actual App actions.
#[cfg(target_os = "linux")]
struct AppSession(Ja1Attachment);
#[cfg(target_os = "linux")]
type Ja1EditingSession = AppSession;
#[cfg(target_os = "linux")]
impl std::ops::Deref for AppSession {
    type Target = kinewright_project::editing_session::Ja1EditingSession;
    fn deref(&self) -> &Self::Target {
        &self.0.owner
    }
}
#[cfg(target_os = "linux")]
impl std::ops::DerefMut for AppSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.owner
    }
}
#[cfg(target_os = "linux")]
impl AppSession {
    fn new(parent: &Path, core: &Core, limits: StorageLimits) -> Result<Self, BundleError> {
        Ok(Self(Ja1Attachment::new(
            kinewright_project::editing_session::Ja1EditingSession::new(parent, core, limits)?,
        )?))
    }
    fn open(
        path: &Path,
        pool: &kinewright_project::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        Ok(Self(Ja1Attachment::open(path, pool)?))
    }
    fn from_bundle(
        bundle: ProjectBundle,
        core: &Core,
        input: ObjectRef,
    ) -> Result<Self, BundleError> {
        Ok(Self(Ja1Attachment::new(
            kinewright_project::editing_session::Ja1EditingSession::from_bundle(
                bundle, core, input,
            )?,
        )?))
    }
    fn activate(
        path: &Path,
        admission: BundleWriteAdmission,
        core: &Core,
        input: Option<&ObjectRef>,
    ) -> Result<Self, BundleError> {
        Ok(Self(Ja1Attachment::new(
            kinewright_project::editing_session::Ja1EditingSession::activate(
                path, admission, core, input,
            )?,
        )?))
    }
    fn save_active(&mut self) -> Result<BundleSaveReport, BundleError> {
        self.0.apply(Action::Save)?;
        if matches!(self.0.choice, Some(Choice::SuccessorSave(_))) {
            assert!(rendered(&self.0).contains("omits that effect"));
            self.0.apply(Action::ConfirmSuccessorSave)?;
        }
        Ok(self.0.last_save.take().unwrap())
    }
    #[allow(
        clippy::unnecessary_wraps,
        reason = "same driver signature as the project owner"
    )]
    fn reconcile_active(&mut self) -> Result<Option<BundleSaveReport>, BundleError> {
        self.0.apply(Action::Retry)?;
        Ok(None)
    }
    fn reconcile_retained_destination(
        &mut self,
        path: &Path,
    ) -> Result<PublicationState, BundleError> {
        self.0.apply(Action::Reconcile(path.to_path_buf()))?;
        if !self.0.owner.is_capture_destination(path) {
            assert!(!rendered(&self.0).contains("holds a copy as of capture"));
        }
        self.0
            .owner
            .retained_destinations()?
            .into_iter()
            .find(|(p, _)| p == path)
            .map(|(_, state)| state)
            .ok_or(BundleError::HistoryBarrierInvariant)
    }
    fn prepare_recovery(&mut self, target: RecoverySelection) -> Result<(), BundleError> {
        self.0.apply(Action::PreviewRecovery(target))
    }
    fn select_local(&mut self) -> ProjectSelectionResult {
        self.0.apply(Action::OpenRecovery).unwrap();
        if matches!(self.0.last_selection, Some(ProjectSelectionResult::Unknown)) {
            let text = rendered(&self.0);
            assert!(text.contains("read-only"));
            if self.0.owner.preliminary_save_pending() {
                assert!(
                    text.contains("Your current save outcome is unknown"),
                    "{text}"
                );
                assert!(!text.contains("Saved "), "no early Saved: {text}");
            }
        }
        self.0.last_selection.take().unwrap()
    }
    #[allow(
        clippy::unnecessary_wraps,
        reason = "same driver signature as the project owner"
    )]
    fn retirement_candidates(&self) -> Result<Vec<BranchId>, BundleError> {
        Ok(self.0.candidates.clone())
    }
    fn rescue(
        &mut self,
        selection: RescueSelection,
        consent: &RescueConsent,
        destination: &DestinationInspection,
    ) -> Result<RescueOutcome, BundleError> {
        let choices = selection.omission_consent_probe(consent);
        let fresh = if choices.is_ok() {
            selection.consent()
        } else {
            consent.clone()
        };
        let omission = choices.unwrap_or(false);
        self.0.message = rescue_preview(&selection);
        let omitted = !selection.omissions().is_empty();
        self.0.choice = Some(Choice::Rescue {
            selection: Box::new(selection),
            consent: fresh,
            omission: false,
        });
        if omitted {
            assert!(
                rendered(&self.0)
                    .contains("Older recovery points from A are not in the rescue copy")
            );
        }
        if omission {
            self.0.apply(Action::ConsentOmission)?;
        }
        self.0.rescue_with_inspection(destination)?;
        self.0.refresh();
        if self.0.owner.has_prepared_selection()
            && matches!(
                self.0.last_rescue.as_ref().unwrap().status,
                CopyStatus::DurabilityUnknown
            )
        {
            assert!(rendered(&self.0).contains("Editing remains read-only"));
        }
        Ok(self.0.last_rescue.take().unwrap())
    }
    fn retire_rescue_recovery_point(
        &mut self,
        point: &ObjectRef,
        root: &str,
        confirmed: bool,
    ) -> Result<BundleSaveReport, BundleError> {
        if !confirmed {
            return self
                .0
                .owner
                .retire_rescue_recovery_point(point, root, false);
        }
        self.0.apply(Action::PreviewForget)?;
        let Some(Choice::Forget {
            point: selected,
            root: expected,
        }) = &mut self.0.choice
        else {
            return Err(BundleError::HistoryChanged);
        };
        if selected != point {
            return Err(BundleError::HistoryChanged);
        }
        root.clone_into(expected);
        assert!(rendered(&self.0).contains("Forget the older recovery point from A"));
        self.0.apply(Action::Forget)?;
        Ok(self.0.last_retirement.take().unwrap())
    }
    fn retire_working_branch(
        &mut self,
        id: &BranchId,
        root: &str,
        confirmed: bool,
    ) -> Result<BundleSaveReport, BundleError> {
        if !confirmed {
            return self.0.owner.retire_working_branch(id, root, false);
        }
        self.0.apply(Action::PreviewRetirement(id.clone()))?;
        if let Some(Choice::Remove { root: expected, .. }) = &mut self.0.choice {
            root.clone_into(expected);
        }
        self.0.apply(Action::RemoveBranch)?;
        Ok(self.0.last_retirement.take().unwrap())
    }
    fn abandon_recovery(&mut self) -> Result<String, BundleError> {
        self.0.apply(Action::Abandon)?;
        Ok(self.0.message.clone())
    }
}

#[path = "../../kinewright-project/tests/support/ja_s2_c6_admission.rs"]
mod admission;
#[cfg(target_os = "linux")]
#[path = "../../kinewright-project/tests/support/ja_s2_c5_pressure.rs"]
mod pressure_cases;
#[cfg(target_os = "linux")]
#[path = "../../kinewright-project/tests/support/ja_s2_c5_recovery.rs"]
mod recovery_cases;
#[cfg(target_os = "linux")]
#[path = "../../kinewright-project/tests/support/ja_s2_c5_rescue.rs"]
mod rescue_cases;

fn durable_test_root() -> &'static Path {
    static ROOT: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/c6-test-roots");
        std::fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    });
    &ROOT
}
#[cfg(target_os = "linux")]
fn temp() -> TempDirectory {
    TempDirectory::new_in(durable_test_root(), "c6-app")
}
#[cfg(target_os = "linux")]
fn doc() -> Document {
    Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    }
}
#[cfg(target_os = "linux")]
fn edit(core: &Core, locked: bool) {
    assert!(matches!(
        core.request(Command::Do(Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked
        }))
        .unwrap(),
        Event::DocumentChanged { .. }
    ));
}
#[cfg(target_os = "linux")]
fn rendered(attachment: &Ja1Attachment) -> String {
    let context = egui::Context::default();
    let output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 3000.0),
            )),
            ..Default::default()
        },
        |ui| {
            attachment.show(ui);
        },
    );
    painted_text(&output)
}
#[cfg(target_os = "linux")]
pub(crate) fn painted_text(output: &egui::FullOutput) -> String {
    fn text(shape: &egui::epaint::Shape, out: &mut String) {
        match shape {
            egui::epaint::Shape::Text(t) => {
                out.push_str(&t.galley.job.text);
                out.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for s in shapes {
                    text(s, out);
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    for shape in &output.shapes {
        text(&shape.shape, &mut out);
    }
    out
}
#[test]
fn w14_unsupported_rescue_refuses_before_session_mutation() {
    admission::matrix(|path| {
        let mut app = Ja1Attachment::open(
            path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )?;
        app.apply(Action::Save)?;
        Ok(())
    });
}
#[cfg(target_os = "linux")]
fn assert_continuity_owner(core: &Core, before: &serde_json::Value, marker: &str) {
    let actual = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let epoch = actual["history"]["epoch"].as_u64().unwrap();
    let previous = before["history"]["epoch"].as_u64().unwrap();
    assert!(epoch >= previous, "{marker}: epoch never goes backwards");
    let mut expected = before.clone();
    if epoch > previous {
        expected["history"]["epoch"] = serde_json::json!(epoch);
        for command in expected["ledger"]["commands"].as_array_mut().unwrap() {
            if command["fate"] == "Redone" {
                command["fate"] = serde_json::json!("Applied");
            }
            command["install_epoch"] = serde_json::json!(epoch);
        }
    }
    assert_eq!(
        actual, expected,
        "{marker}: document, both stacks, original keys and digests, ledger, lineage, resources and creation descriptor"
    );
}

#[cfg(target_os = "linux")]
fn assert_recovered_task_owner(core: &Core, mut expected: serde_json::Value, marker: &str) {
    let mut actual = serde_json::to_value(core.export_history().unwrap()).unwrap();
    assert_eq!(
        actual["role"], "Ordinary",
        "{marker}: person recovery uses ordinary retention"
    );
    assert_eq!(
        actual["sizing"]["kind"], "Ordinary",
        "{marker}: fresh immutable sizing"
    );
    assert_eq!(
        actual["history"]["policy"], "Fold",
        "{marker}: product retention policy"
    );
    if expected["role"] == "Ordinary" {
        assert_eq!(
            actual["sizing"], expected["sizing"],
            "{marker}: ordinary creation sizing is preserved"
        );
    }
    let epoch = actual["history"]["epoch"].as_u64().unwrap();
    assert!(
        epoch > expected["history"]["epoch"].as_u64().unwrap(),
        "{marker}: fresh install epoch"
    );
    expected["history"]["epoch"] = serde_json::json!(epoch);
    for command in expected["ledger"]["commands"].as_array_mut().unwrap() {
        if command["fate"] == "Redone" {
            command["fate"] = serde_json::json!("Applied");
        }
        command["install_epoch"] = serde_json::json!(epoch);
    }
    // Reprofiling changes only admission and future retention. Every native
    // document, stack, command identity, owner fact and resource stays exact.
    for value in [&mut actual, &mut expected] {
        let object = value.as_object_mut().unwrap();
        object.remove("role");
        object.remove("sizing");
        value["history"].as_object_mut().unwrap().remove("policy");
    }
    assert_eq!(actual, expected, "{marker}");
}

#[cfg(target_os = "linux")]
pub(crate) fn named() -> (TempDirectory, Ja1Attachment) {
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    owner
        .first_save(&temp.path("drive/a.kinewright"), StorageLimits::default())
        .unwrap();
    (temp, Ja1Attachment::new(owner).unwrap())
}
#[cfg(target_os = "linux")]
pub(crate) fn unknown_selection(app: &mut Ja1Attachment, temp: &TempDirectory, landed: bool) {
    use kinewright_project::io_observer;
    for value in [false, true, false] {
        edit(app.owner.core(), value);
        app.apply(Action::Save).unwrap();
    }
    let target = app
        .owner
        .list_recovery_points()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    edit(app.owner.core(), true);
    app.apply(Action::PreviewRecovery(target)).unwrap();
    let preview = rendered(app);
    assert!(
        preview.contains("Saving your current work will remove this recovery point"),
        "{preview}"
    );
    assert!(
        !preview.contains("oldest Undo"),
        "SAVE_PRESERVES_EXECUTOR_UNDO: {preview}"
    );
    let trigger = if landed {
        "root_parent_sync"
    } else {
        "root_rename_io"
    };
    io_observer::fail_nth(trigger, 2, || app.apply(Action::OpenRecovery)).unwrap();
    assert_eq!(
        app.owner.core().attachment_state().unwrap(),
        AttachmentState::Frozen
    );
    assert!(rendered(app).contains("read-only"));
    std::fs::rename(temp.path("drive"), temp.path("hidden-drive")).unwrap();
    app.apply(Action::Retry).unwrap();
    assert!(rendered(app).lines().any(|line| line == "Save rescue copy"));
}
#[test]
#[cfg(target_os = "linux")]
fn w13_checkpoint_recovery_preserves_dirty_b_before_activation() {
    recovery_cases::w13_checkpoint_recovery_preserves_dirty_b_before_activation();
}
#[test]
#[cfg(target_os = "linux")]
fn w01_immediate_rescue_switches_and_ordinary_saves_continue() {
    rescue_cases::w01_first_save_rescue_is_independent();
}
#[test]
#[cfg(target_os = "linux")]
fn w05_capture_races_and_infallible_handoff() {
    let (temp, mut app) = named();
    app.apply(Action::Save).unwrap();
    let target = app
        .owner
        .list_recovery_points()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    let before = app.owner.core().clone();
    edit(&before, false);
    app.apply(Action::PreviewRecovery(target)).unwrap();
    app.apply(Action::OpenRecovery).unwrap();
    let prepared = app.view.take().unwrap();
    assert_ne!(before.actor_identity(), prepared.core.actor_identity());
    assert_eq!(before.attachment_state().unwrap(), AttachmentState::Sealed);
    assert_eq!(
        prepared.core.actor_identity(),
        app.owner.core().actor_identity()
    );
    assert_eq!(
        prepared.document,
        app.owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document
    );
    assert!(matches!(
        before.request(Command::Undo),
        Err(kinewright_project::operation_actor::Refusal {
            error: kinewright_project::operation_actor::Error::MutationRefused(reason),
            ..
        }) if reason == kinewright_core::CoreMutationRefusal::Sealed
    ));
    drop(app);
    LoadedBundle::read(
        &temp.path("drive/a.kinewright"),
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
}
#[test]
#[cfg(target_os = "linux")]
fn w03_choices_never_supply_implicit_consent() {
    let (temp, mut app) = named();
    unknown_selection(&mut app, &temp, true);
    let before = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let slots = app.owner.rescue_slots();
    app.apply(Action::PreviewRescue).unwrap();
    assert_eq!(app.owner.rescue_slots(), slots);
    assert!(!temp.path("b.kinewright").exists());
    app.apply(Action::Cancel).unwrap();
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        before
    );
    assert_eq!(
        app.owner.core().attachment_state().unwrap(),
        AttachmentState::Frozen
    );
    assert_eq!(app.owner.rescue_slots(), slots);
}
#[test]
#[cfg(target_os = "linux")]
fn w03_native_rescue_keeps_all_undo_without_requesting_trim_consent() {
    use kinewright_project::io_observer;
    let temp = temp();
    let document = Document {
        tracks: (1..=200)
            .map(|id| Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            })
            .collect(),
        ..Document::default()
    };
    let core = Core::for_test(document).unwrap();
    for i in 0..40 {
        edit(&core, i % 2 == 0);
    }
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    assert!(matches!(
        io_observer::fail_once("root_parent_sync", || owner
            .first_save(&temp.path("drive/a.kinewright"), StorageLimits::default()))
        .unwrap(),
        CopyStatus::DurabilityUnknown
    ));
    std::fs::rename(temp.path("drive"), temp.path("hidden-drive")).unwrap();
    let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    assert!(
        app.apply(Action::ConsentOmission).is_err(),
        "UNSELECTED_OMISSION_CONSENT_IS_REFUSED"
    );
    app.apply(Action::PreviewRescue).unwrap();
    let text = rendered(&app);
    assert!(
        text.contains("all Undo and Redo kept"),
        "NATIVE_RESCUE_KEEPS_THE_FULL_EXECUTOR_HISTORY: {text}"
    );
    assert!(!text.contains("Remove this older Undo history"));
    assert!(text.contains("Save rescue copy to…"));
    app.apply(Action::RescueTo(temp.path("b.kinewright")))
        .unwrap();
    assert!(
        matches!(
            core.export_history(),
            Err(kinewright_project::operation_actor::Error::Retired)
        ),
        "COMPLETE_RESCUE_CAPTURE_RELEASES_THE_OLD_LIVE_HOLDER"
    );
    assert_eq!(core.attachment_state().unwrap(), AttachmentState::Sealed);
    assert_recovered_task_owner(
        app.owner.core(),
        expected,
        "NATIVE_RESCUE_KEEPS_ALL_FORTY_STEPS",
    );
}

#[test]
#[cfg(target_os = "linux")]
fn w15_late_rescue_is_capture_only_and_release_is_explicit() {
    let (temp, mut app) = named();
    unknown_selection(&mut app, &temp, true);
    app.apply(Action::PreviewRescue).unwrap();
    let handoff = rendered(&app);
    assert!(
        handoff.contains("no longer in the project's automatic list"),
        "{handoff}"
    );
    assert!(handoff.contains("not in B"), "{handoff}");
    assert!(
        handoff.contains("A keeps it only if the selection completed"),
        "{handoff}"
    );
    app.apply(Action::RescueTo(temp.path("b.kinewright")))
        .unwrap();
    let b = app.owner.core().clone();
    edit(&b, false);
    let history = serde_json::to_value(b.export_history().unwrap()).unwrap();
    let dirty = app.owner.dirty().unwrap();
    std::fs::rename(temp.path("hidden-drive"), temp.path("drive")).unwrap();
    app.apply(Action::Reconcile(temp.path("drive/a.kinewright")))
        .unwrap();
    assert_eq!(
        serde_json::to_value(b.export_history().unwrap()).unwrap(),
        history
    );
    assert_eq!(app.owner.dirty().unwrap(), dirty);
    assert_eq!(app.owner.core().actor_identity(), b.actor_identity());
    app.apply(Action::Save).unwrap();
    drop(app);
    let reopened = LoadedBundle::read(
        &temp.path("b.kinewright"),
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(
        serde_json::to_value(reopened.export_history().unwrap()).unwrap(),
        history
    );
}
#[test]
#[cfg(target_os = "linux")]
fn w13_preview_close_and_every_destination_disclose_session_pin_loss() {
    let (temp, mut app) = named();
    unknown_selection(&mut app, &temp, false);
    let before = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let close = app.close_text();
    assert!(
        close.contains("no longer in the project's automatic list"),
        "{close}"
    );
    assert!(close.contains("Closing abandons the selection"));
    assert!(close.contains("A keeps it only if the selection completed"));
    assert!(close.contains("only accessible copy"));
    assert!(!close.contains("Closing is safe"));
    for attempt in [
        app.owner
            .save_as(&temp.path("else.kinewright"), StorageLimits::default())
            .map(|_| ()),
        app.owner
            .open_project(&temp.path("other.kinewright"))
            .map(|_| ()),
        app.destination_change(),
    ] {
        let text = attempt.err().unwrap().to_string();
        assert!(text.contains("Abandon this selection explicitly"), "{text}");
        assert!(
            text.contains("no longer in the project's automatic list"),
            "{text}"
        );
    }
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        before
    );
    assert!(app.apply(Action::Abandon).is_err());
    std::fs::rename(temp.path("hidden-drive"), temp.path("drive")).unwrap();
    app.apply(Action::Retry).unwrap();
    app.apply(Action::Abandon).unwrap();
    assert!(app.message.contains("lets it go"));
    app.destination_change().unwrap();
}
#[test]
#[cfg(target_os = "linux")]
fn w13_actual_destination_controls_and_background_freeze() {
    crate::app::ja1_destination_witness();
}
#[test]
#[cfg(target_os = "linux")]
fn w13_owner_reported_blockers_render_save_and_close_routes() {
    let (_temp, mut app) = named();
    let guard = app
        .owner
        .fork_durable_branch(
            "Color session",
            kinewright_project::editing_session::DurableBranchRole::Session,
        )
        .unwrap();
    edit(guard.core(), false);
    app.refresh();
    let text = rendered(&app);
    assert!(text.contains("Color session / specialist base"), "{text}");
    assert!(text.contains("Save this session: Color session"), "{text}");
    assert!(text.contains("Close this session: Color session"), "{text}");
    assert!(!app.candidates.contains(guard.branch_id()));
    app.apply(Action::SaveSession(guard.branch_id().clone()))
        .unwrap();
    assert!(!app.candidates.contains(guard.branch_id()));
    app.apply(Action::CloseSession(guard.branch_id().clone()))
        .unwrap();
    assert!(app.candidates.contains(guard.branch_id()));
}
#[test]
#[cfg(target_os = "linux")]
fn w08_focus_and_status_close_preserve_originating_context() {
    crate::app::ja1_focus_witness();
}

#[test]
#[cfg(target_os = "linux")]
fn retry_local_voice_take_shows_the_saved_cut_and_allows_save() {
    use kinewright_core::{ClipId, MAIN_TIMELINE};
    use kinewright_media::voice_take::wav;
    use kinewright_project::io_observer;

    let temp = temp();
    let mut audio = doc();
    audio.tracks[0].kind = TrackKind::Audio;
    let core = Core::for_test(audio).unwrap();
    let mut app = AppSession::activate(
        &temp.path("take.kinewright"),
        BundleWriteAdmission::new_document(),
        &core,
        None,
    )
    .unwrap()
    .0;
    app.apply(Action::Save).unwrap();
    let path = temp.path("recording.wav");
    std::fs::write(&path, wav(&vec![0.25; 19_200]).unwrap()).unwrap();
    app.apply(Action::ImportMedia(path)).unwrap();
    let source = app.imported_media.take().unwrap();
    let fingerprint = app.view.take().unwrap().document.media_pool[0]
        .source_fingerprint
        .clone();
    let frames = 101..4902;
    assert!(matches!(
        core.request(Command::Do(Operation::AddSampleAudio {
            track: TrackId(1),
            asset: source,
            at: 3203,
            source: frames.clone(),
            decoded_frames: 9600,
        }))
        .unwrap(),
        Event::DocumentChanged { .. }
    ));
    app.apply(Action::Save).unwrap();
    let previous = app.last_save.take().unwrap();
    let action = Action::ApplyVoiceTake {
        target: VoiceTakeTarget {
            revision: core.change_id().unwrap().revision,
            timeline: MAIN_TIMELINE,
            clip: ClipId(1),
            source,
            frames,
            fingerprint,
        },
        wav: Arc::new(wav(&vec![-0.125; 9602]).unwrap()),
    };
    assert!(matches!(
        io_observer::fail_once("root_parent_sync", || app.apply(action)),
        Err(BundleError::DurabilityUnknown)
    ));
    app.apply(Action::Retry).unwrap();
    let saved = app.owner.association().unwrap();
    assert_ne!(saved.saved_position(), Some(previous.position));
    assert_eq!(
        saved.saved_position(),
        Some(core.change_id().unwrap().position)
    );
    assert!(!app.is_dirty());
    let retry_message = app.message.clone();
    let recovered_view = app.view.take();
    app.apply(Action::Save).unwrap();
    assert!(app.last_save.is_some(), "{retry_message} {}", app.message);
    assert!(retry_message.starts_with("Saved "), "{retry_message}");
    let view = recovered_view.expect("Retry must show the saved take");
    assert_ne!(view.document.clip(ClipId(1)).unwrap().asset, source);
    assert_eq!(
        view.document,
        core.export_history().unwrap().history().document
    );
    assert!(app.imported_media.is_none());
    assert!(app.close());
}

#[test]
#[cfg(target_os = "linux")]
fn retry_local_import_shows_the_saved_media_without_an_agent_warning() {
    let (temp, mut app) = named();
    let path = temp.path("recording.wav");
    std::fs::write(
        &path,
        kinewright_media::voice_take::wav(&vec![0.25; 19_200]).unwrap(),
    )
    .unwrap();
    app.view.take();
    assert!(matches!(
        kinewright_project::io_observer::fail_once("root_parent_sync", || app
            .apply(Action::ImportMedia(path))),
        Err(BundleError::DurabilityUnknown)
    ));
    kinewright_project::io_observer::fail_once("directory_sync_native", || {
        app.apply(Action::Retry)
    })
    .unwrap();
    assert!(!app.is_dirty());
    assert!(app.message.starts_with("Saved "), "{}", app.message);
    assert_eq!(app.view.take().unwrap().document.media_pool.len(), 1);
    app.apply(Action::SaveAs(temp.path("copy.kinewright")))
        .unwrap();
    assert_eq!(app.project_path(), Some(temp.path("copy.kinewright")));
    assert!(app.close());
}

#[test]
#[cfg(target_os = "linux")]
fn retry_agent_edit_still_requires_confirmation_before_save() {
    use kinewright_project::receipts::{CommandEnvelope, CommandId};

    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let mut bundle = ProjectBundle::activate(
        &temp.path("agent.kinewright"),
        BundleWriteAdmission::new_document(),
        core.history_pool(),
    )
    .unwrap();
    let inputs = bundle.empty_inputs().unwrap().reference.clone();
    bundle.save(&core, &inputs).unwrap();
    let issuer = bundle.issue_issuer(&core, &inputs, 1).unwrap();
    let envelope = CommandEnvelope {
        version: 1,
        action: "edit".into(),
        id: CommandId {
            issuer,
            sequence: 1,
        },
        project_id: bundle.project_id().clone(),
        target_branch: bundle.manual_branch_id().clone(),
        owner_epoch: bundle.store().owner_epoch(),
        expected_head: bundle.manual_head().cloned(),
        expected_revision: core.change_id().unwrap().revision,
        command: Some(kinewright_core::JournalCommand::Do(
            Operation::SetTrackSyncLock {
                track: TrackId(1),
                locked: false,
            },
        )),
        switch: None,
        context: None,
        lease: None,
        comment_text: None,
        comment_strokes: None,
        evidence: vec![],
    };
    assert!(
        kinewright_project::io_observer::fail_once("root_parent_sync", || bundle.command(
            &envelope,
            &core,
            &inputs,
            &[]
        ))
        .is_err()
    );
    let mut app = AppSession::from_bundle(bundle, &core, inputs).unwrap().0;
    app.apply(Action::Retry).unwrap();
    assert!(app.message.contains("agent command"), "{}", app.message);
    app.apply(Action::Save).unwrap();
    assert!(rendered(&app).contains("omits that effect"));
    assert!(app.last_save.is_none());
    app.apply(Action::ConfirmSuccessorSave).unwrap();
    assert!(app.last_save.is_some());
    assert!(app.close());
}

#[test]
#[cfg(target_os = "linux")]
fn w10_reconciliation_preserves_live_and_sealed_edits() {
    rescue_cases::w10_pending_command_exclusion_and_original_id_lookup();
}

#[test]
#[cfg(target_os = "linux")]
fn w15_completed_capture_release_keeps_sources_and_active_c_exact() {
    use kinewright_project::io_observer;
    for move_to_c in [false, true] {
        let (temp, mut app) = named();
        let original = app.owner.core().clone();
        edit(&original, false);
        assert!(io_observer::fail_once("root_parent_sync", || app.apply(Action::Save)).is_err());
        std::fs::rename(temp.path("drive"), temp.path("hidden-drive")).unwrap();
        app.apply(Action::PreviewRescue).unwrap();
        io_observer::fail_once("root_parent_sync", || {
            app.apply(Action::RescueTo(temp.path("b.kinewright")))
        })
        .unwrap();
        assert_eq!(original.attachment_state().unwrap(), AttachmentState::Live);
        edit(&original, true);
        if move_to_c {
            app.apply(Action::PreviewRescue).unwrap();
            app.apply(Action::RescueTo(temp.path("c.kinewright")))
                .unwrap();
        }
        let actor = app.owner.core().actor_identity();
        let history = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
        let dirty = app.owner.dirty().unwrap();
        let slots = app.owner.rescue_slots();
        assert!(
            kinewright_project::editing_session::Ja1EditingSession::open(
                &temp.path("b.kinewright"),
                &kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default()
                )
            )
            .is_err()
        );
        app.apply(Action::PreviewRelease(temp.path("b.kinewright")))
            .unwrap();
        assert!(app.apply(Action::Release).is_err());
        app.apply(Action::Reconcile(temp.path("b.kinewright")))
            .unwrap();
        let text = rendered(&app);
        assert!(text.contains("as of capture"));
        assert!(text.contains("separately read-only"));
        assert_eq!(app.owner.core().actor_identity(), actor);
        assert_eq!(
            serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
            history
        );
        assert_eq!(app.owner.dirty().unwrap(), dirty);
        app.apply(Action::PreviewRelease(temp.path("b.kinewright")))
            .unwrap();
        if app
            .owner
            .completed_capture_backs_recovery(&temp.path("b.kinewright"))
            .unwrap()
        {
            assert!(
                app.message.contains("archived recovery states"),
                "COLD_ARCHIVE_OWNER_IS_DISCLOSED_BEFORE_RELEASE: {}",
                app.message
            );
            assert!(app.apply(Action::Release).is_err());
            assert!(
                kinewright_project::editing_session::Ja1EditingSession::open(
                    &temp.path("b.kinewright"),
                    &kinewright_project::operation_history::HistoryPool::new(
                        kinewright_project::operation_history::PoolLimits::default()
                    ),
                )
                .is_err(),
                "COLD_ARCHIVE_CANNOT_LOSE_ITS_ACTUAL_NAMESPACE_OWNER"
            );
        } else {
            app.apply(Action::Release).unwrap();
            let mut separate = kinewright_project::editing_session::Ja1EditingSession::open(
                &temp.path("b.kinewright"),
                &kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default(),
                ),
            )
            .expect("INDEPENDENTLY_ARCHIVED_COPY_CAN_BE_RELEASED");
            separate.save_active().unwrap();
        }
        assert_eq!(app.owner.rescue_slots(), slots);
        assert_eq!(
            serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
            history
        );
        std::fs::rename(temp.path("hidden-drive"), temp.path("drive")).unwrap();
        assert!(
            kinewright_project::editing_session::Ja1EditingSession::open(
                &temp.path("drive/a.kinewright"),
                &kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default()
                )
            )
            .is_err()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn n2_sealed_a_discloses_committed_b_and_offers_open() {
    let (temp, mut app) = named();
    let original = app.owner.core().clone();
    edit(&original, false);
    assert!(
        kinewright_project::io_observer::fail_once("root_parent_sync", || app.apply(Action::Save))
            .is_err()
    );
    std::fs::rename(temp.path("drive"), temp.path("hidden-drive")).unwrap();
    app.apply(Action::PreviewRescue).unwrap();
    let Some(Choice::Rescue {
        selection, consent, ..
    }) = app.choice.take()
    else {
        panic!("rescue choice")
    };
    let loss = rescue_preview(&selection);
    let path = temp.path("b.kinewright");
    let inspection = app.owner.inspect_rescue_destination(&path).unwrap();
    let binder = ProjectBundle::activate(
        &temp.path("cut-authority.kinewright"),
        BundleWriteAdmission::new_document(),
        app.owner.core().history_pool(),
    )
    .unwrap();
    let outcome = app
        .owner
        .rescue_with_activation(*selection, &consent, &inspection, |core| {
            let authority = binder.attach_core(core)?;
            let cut = authority.capture().unwrap();
            authority.resume(&cut).unwrap();
            edit(core, true);
            authority.freeze().unwrap();
            Ok(())
        })
        .unwrap();
    app.finish_rescue(&outcome, None, &path, &loss);
    app.refresh();
    let text = rendered(&app);
    assert!(text.contains("A remains intact; B is retained"), "{text}");
    assert!(text.contains("Committed"), "{text}");
    assert!(text.contains(&path.display().to_string()), "{text}");
    assert!(
        !text.contains("Editing continues in the original session"),
        "{text}"
    );
    assert!(!text.contains("B's save outcome is unknown"), "{text}");
    let action = click_control(&app, &format!("Open B read-only: {}", path.display()));
    assert!(matches!(action, Action::OpenCapture(ref p) if p == &path));
    assert_eq!(original.attachment_state().unwrap(), AttachmentState::Live);
    assert!(app.owner.is_capture_destination(&path));
}

#[cfg(target_os = "linux")]
pub(crate) fn observe_s2(revised: bool) -> serde_json::Value {
    let (temp, mut app) = named();
    let control = LoadedBundle::read(
        &temp.path("drive/a.kinewright"),
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .admission()
    .inspection_document()
        == Some(&doc());
    if !revised {
        return serde_json::json!({"control_reopened":control,"surface":"pending_baseline_witness"});
    }
    unknown_selection(&mut app, &temp, true);
    app.apply(Action::PreviewRescue).unwrap();
    let text = rendered(&app);
    let original = app.owner.core().clone();
    let captured = original.export_history().unwrap();
    app.apply(Action::RescueTo(temp.path("b.kinewright")))
        .unwrap();
    let fresh = LoadedBundle::read(
        &temp.path("b.kinewright"),
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    serde_json::json!({"control_reopened":control,"app_rescue":original.attachment_state().unwrap() == AttachmentState::Sealed && original.actor_identity() != app.owner.core().actor_identity() && fresh.export_history().unwrap() == captured && text.contains("not in B") && text.contains("A keeps it only if the selection completed")})
}

#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn rescue_complete_app_lifecycle_stress() {
    #[cfg(target_os = "linux")]
    for _ in 0..4 {
        w15_late_rescue_is_capture_only_and_release_is_explicit();
        w15_completed_capture_release_keeps_sources_and_active_c_exact();
        rescue_cases::w13_one_level_rescue_recopy_and_explicit_ack_retirement();
    }
    #[cfg(not(target_os = "linux"))]
    w14_unsupported_rescue_refuses_before_session_mutation();
}

#[cfg(target_os = "linux")]
fn click_control(app: &Ja1Attachment, label: &str) -> Action {
    fn locate(shape: &egui::epaint::Shape, label: &str) -> Option<egui::Pos2> {
        match shape {
            egui::epaint::Shape::Text(t) if t.galley.job.text == label => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| locate(s, label)),
            _ => None,
        }
    }
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 3000.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run_ui(input.clone(), |ui| {
        app.show(ui);
    });
    let output = ctx.run_ui(input.clone(), |ui| {
        app.show(ui);
    });
    let at = output
        .shapes
        .iter()
        .find_map(|s| locate(&s.shape, label))
        .unwrap_or_else(|| {
            panic!(
                "missing rendered control {label}: {}",
                painted_text(&output)
            )
        });
    let mut pressed = input.clone();
    pressed.events = vec![
        egui::Event::PointerMoved(at),
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
    ];
    let _ = ctx.run_ui(pressed, |ui| {
        app.show(ui);
    });
    let mut released = input;
    released.events = vec![
        egui::Event::PointerMoved(at),
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
    ];
    let mut action = None;
    let _ = ctx.run_ui(released, |ui| {
        action = app.show(ui);
    });
    action.unwrap_or_else(|| panic!("rendered control {label} did not dispatch"))
}
#[test]
#[cfg(target_os = "linux")]
fn r3_rendered_ordinary_first_and_prepared_retry_offer_preview() {
    use kinewright_project::io_observer;
    for mode in ["ordinary", "first", "prepared"] {
        let (temp, mut app) = if mode == "first" {
            let temp = temp();
            let core = Core::for_test(doc()).unwrap();
            let owner = kinewright_project::editing_session::Ja1EditingSession::new(
                temp.root(),
                &core,
                StorageLimits::default(),
            )
            .unwrap();
            (temp, Ja1Attachment::new(owner).unwrap())
        } else {
            named()
        };
        let path = temp.path("drive/a.kinewright");
        if mode == "prepared" {
            unknown_selection(&mut app, &temp, true);
            app.offer = None;
        } else {
            edit(app.owner.core(), false);
            let action = if mode == "first" {
                Action::FirstSave(path)
            } else {
                Action::Save
            };
            let result = io_observer::fail_once("root_parent_sync", || app.apply(action));
            if mode == "ordinary" {
                assert!(result.is_err());
            } else {
                result.unwrap();
            }
            std::fs::rename(temp.path("drive"), temp.path("hidden-drive")).unwrap();
            assert!(app.offer.is_none());
        }
        assert!(app.choice.is_none());
        let retry = click_control(&app, "Retry A / selection");
        let result = app.apply(retry);
        if mode != "prepared" {
            assert!(result.is_err(), "preserve the ordinary Retry error");
        }
        assert!(
            app.offer
                .as_ref()
                .is_some_and(|p| p.eligibility == RescueEligibility::Eligible),
            "failed Retry must retain an eligible offer for {mode}"
        );
        let preview = click_control(&app, "Save rescue copy");
        app.apply(preview).unwrap();
        assert!(matches!(app.choice, Some(Choice::Rescue { .. })));
        assert!(rendered(&app).contains("rescue"));
        if mode == "prepared" {
            assert_eq!(
                app.owner.core().attachment_state().unwrap(),
                AttachmentState::Frozen
            );
        }
    }
}
#[test]
#[cfg(target_os = "linux")]
fn r1_app_worker_save_suffix_warns_at_close() {
    crate::app::ja1_review_save_suffix_witness();
}
#[test]
#[cfg(target_os = "linux")]
fn r2_studio_dirty_polls_cache_authoritative_history_changes() {
    crate::app::ja1_review_dirty_poll_witness();
}
#[test]
#[cfg(target_os = "linux")]
fn r8_worker_panic_status_matches_dropped_attachment() {
    crate::app::ja1_review_worker_panic_witness();
}

#[test]
fn g04_real_gui_journal_cannot_appear_after_owner_scan() {
    let observed = crate::recovery::g04_gui_journal_observation().unwrap();
    assert_eq!(
        observed["control_appended"], true,
        "real named GUI journal control must append"
    );
    assert_eq!(observed["project_unchanged"], true);
    assert_eq!(
        observed["post_scan_excluded"], true,
        "a real GUI writer must not create any base, suffix or alias-header journal after the owner's scan"
    );
}

#[cfg(unix)]
#[test]
fn g04_gui_journal_lost_authority_refuses_create_append_and_retire() {
    crate::recovery::g04_gui_lost_authority();
}

#[cfg(unix)]
#[test]
fn g04_gui_journal_directory_remains_pinned_across_checkpoint() {
    crate::recovery::g04_gui_directory_stays_pinned();
}

#[cfg(unix)]
#[test]
fn g04_startup_journal_retirement_uses_scanned_parent_and_bytes() {
    crate::recovery::g04_startup_retirement_keeps_scanned_identity();
}

/// App-level L2 fence: a real GUI source admission, exact history and all action routes.
/// Process kill/exit/unwind transport witnesses are owned by the parent's host gate.
#[cfg(target_os = "linux")]
#[test]
fn c8_retention_loss_fences_every_action_and_keeps_actual_source_until_close() {
    use std::io::Read as _;
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    edit(&core, false);
    core.request(Command::Undo).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let transfer = app.owner.prepare_host_attachment().unwrap();
    let descriptor = transfer.source.unwrap();
    let service = transfer.source_service.unwrap();
    let input = transfer.inputs;
    drop(transfer.history);
    let source = app.owner.source().unwrap();
    let source_root = source
        .store()
        .resolved_root()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(
        source_root.is_dir(),
        "setup: the actual private session directory exists"
    );
    let source_bytes = admission::tree(&source_root);
    assert!(
        !source_bytes.is_empty(),
        "setup: retained source data exists before failure"
    );
    assert!(
        source_bytes
            .values()
            .any(|bytes| kinewright_media::sha256_bytes(bytes) == input.sha256),
        "setup: the admitted input bytes really exist"
    );
    let usage = source.store().usage_handle();
    let pins = source.store().retention_probe().unwrap();
    let charged = usage().unwrap();
    assert!(charged.physical_bytes > 0);
    assert!(charged.reserved_bytes > 0);
    assert!(!pins.1.is_empty());
    let mut reader = service.open_borrowed_source(&descriptor, &input).unwrap();
    let mut exact = Vec::new();
    reader.read_to_end(&mut exact).unwrap();
    assert_eq!(kinewright_media::sha256_bytes(&exact), input.sha256);

    let history = serde_json::to_value(core.export_history().unwrap()).unwrap();
    app.operation_panicked();
    assert!(app.read_only());
    assert_eq!(core.attachment_state(), Ok(AttachmentState::Frozen));
    let branch = BranchId::fresh().unwrap();
    let destination = temp.path("fresh/never-created.kinewright");
    let actions = vec![
        Action::Save,
        Action::ConfirmSuccessorSave,
        Action::SaveAs(destination.clone()),
        Action::FirstSave(destination.clone()),
        Action::Retry,
        Action::PreviewRecovery(RecoverySelection::WorkingBranch(branch.clone())),
        Action::OpenRecovery,
        Action::Abandon,
        Action::PreviewRescue,
        Action::ConsentOmission,
        Action::RescueTo(destination.clone()),
        Action::Cancel,
        Action::PreviewRetirement(branch.clone()),
        Action::RemoveBranch,
        Action::PreviewForget,
        Action::Forget,
        Action::Reconcile(destination.clone()),
        Action::PreviewRelease(destination.clone()),
        Action::Release,
        Action::SaveSession(branch.clone()),
        Action::CloseSession(branch),
    ];
    for action in actions {
        assert!(app.apply(action).is_err());
        assert!(
            !destination.parent().unwrap().exists(),
            "refused before parent creation"
        );
        assert_continuity_owner(&core, &history, "RETENTION_LOSS_REFUSES_EVERY_ACTION");
        assert_eq!(admission::tree(&source_root), source_bytes);
        assert_eq!(
            app.owner
                .source()
                .unwrap()
                .store()
                .retention_probe()
                .unwrap(),
            pins
        );
        let now = usage().unwrap();
        assert_eq!(now.physical_bytes, charged.physical_bytes);
        assert_eq!(now.reserved_bytes, charged.reserved_bytes);
        assert_eq!(now.reserved_copy_bytes, charged.reserved_copy_bytes);
    }
    assert!(matches!(
        core.request(Command::Query(Query::Snapshot)).unwrap(),
        Event::QueryResult(_)
    ));
    assert!(matches!(
        core.request(Command::Redo),
        Err(kinewright_project::operation_actor::Refusal { .. })
    ));
    assert!(rendered(&app).contains("retained data"));
    assert!(
        app.close_text()
            .contains("Close this editing context explicitly")
    );
    assert!(app.destination_change().is_err());
    let mut after = vec![0; exact.len()];
    assert_eq!(
        service
            .read_borrowed_source(&descriptor, &input, 0, &mut after)
            .unwrap(),
        exact.len()
    );
    assert_eq!(after, exact);

    assert!(!app.close());
    assert!(!app.close());
    assert!(
        service
            .read_borrowed_source(&descriptor, &input, 0, &mut [])
            .is_err()
    );
    assert!(
        source_root.exists(),
        "an actual reader still holds the source namespace"
    );
    assert_eq!(usage().unwrap().reserved_bytes, charged.reserved_bytes);
    assert_eq!(admission::tree(&source_root), source_bytes);
    drop(reader);
    assert!(
        app.close(),
        "same actual owner retries explicit Close after reader retirement"
    );
    assert!(app.close(), "completed Close is idempotent");
    assert!(!source_root.exists());
    assert_eq!(usage().unwrap().reserved_bytes, 0);
    drop(app);
}

/// A successful real loopback first Save precedes the App's host-loss refusal control.
#[cfg(target_os = "linux")]
#[test]
fn c8_app_host_first_save_then_orderly_exit_preserves_gui_source_and_history() {
    use kinewright_agent::writer_host::{HostCommand, SessionRoots};
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let test_binary = std::env::current_exe().unwrap();
    let executable = test_binary
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("kinewright");
    assert!(
        executable.is_file(),
        "setup: build the shipping kinewright host first"
    );
    app.launch_host_at(
        &executable,
        "app-c8-owner".into(),
        SessionRoots {
            read: vec![temp.root().to_path_buf()],
            write: vec![temp.root().to_path_buf()],
        },
    )
    .expect("the exact GUI snapshot must reach the shipping host bootstrap");
    let attached = app
        .host_client()
        .unwrap()
        .request(HostCommand::ReadHistory)
        .unwrap();
    assert!(attached.error.is_none());
    assert_eq!(
        attached.history.unwrap().identity(),
        core.snapshot_identity().unwrap()
    );
    let source_root = app
        .owner
        .source()
        .unwrap()
        .store()
        .resolved_root()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(
        source_root.is_dir(),
        "setup: actual GUI source directory exists before first Save"
    );
    let source_bytes = admission::tree(&source_root);
    assert!(
        !source_bytes.is_empty(),
        "setup: actual retained source bytes exist"
    );
    assert!(source_bytes.values().any(|bytes| !bytes.is_empty()));
    let path = temp.path("a.kinewright");
    // Regression: attachment precedes edits; FirstSave must grow the real owner's
    // source overlap for this exact foreground cut, not rely on the initial empty history.
    assert_eq!(core.attachment_state(), Ok(AttachmentState::Frozen));
    app.apply(Action::FirstSave(path.clone())).unwrap();
    assert!(
        !app.is_dirty(),
        "only the publisher digest marks this exact history Saved"
    );
    assert_eq!(app.project_path().as_deref(), Some(path.as_path()));
    let reopened = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(
        reopened.export_history().unwrap(),
        core.export_history().unwrap()
    );
    assert!(
        source_root.exists(),
        "first Save keeps the original GUI source owner"
    );
    assert_eq!(admission::tree(&source_root), source_bytes);
    let pins = app
        .owner
        .source()
        .unwrap()
        .store()
        .retention_probe()
        .unwrap();
    let usage = app.owner.source().unwrap().store().usage_handle();
    edit_attachment(&mut app, false);
    let unsaved = core.export_history().unwrap();
    assert!(app.is_dirty());
    // The next save must admit this larger exact cut even if transport then fails.
    // Measure retained ownership after that admission, before the host Drop path.
    let cut = app.owner.freeze_host_cut().unwrap();
    app.host.as_mut().unwrap().cut = Some(cut);
    let retained = usage().unwrap();

    let host_pid = app.host.as_ref().unwrap().child_id().unwrap();
    app.host.as_mut().unwrap().close(); // the real shipping child exits and is reaped
    assert!(
        !Path::new(&format!("/proc/{host_pid}")).exists(),
        "orderly host exit must reap its actual child, including a zombie"
    );
    let elsewhere = temp.path("fresh/b.kinewright");
    assert!(app.apply(Action::SaveAs(elsewhere.clone())).is_err());
    assert!(app.apply(Action::FirstSave(elsewhere.clone())).is_err());
    assert!(app.apply(Action::PreviewRescue).is_err());
    assert!(!elsewhere.parent().unwrap().exists());
    assert_eq!(core.export_history().unwrap(), unsaved);
    assert_eq!(core.attachment_state(), Ok(AttachmentState::Frozen));
    assert_eq!(
        app.owner
            .source()
            .unwrap()
            .store()
            .retention_probe()
            .unwrap(),
        pins
    );
    let now = usage().unwrap();
    assert_eq!(now.physical_bytes, retained.physical_bytes);
    assert_eq!(now.reserved_copy_bytes, retained.reserved_copy_bytes);
    assert_eq!(now.reserved_bytes, retained.reserved_bytes);
    assert!(source_root.exists());
    assert_eq!(admission::tree(&source_root), source_bytes);
    assert!(app.close_text().contains("Saving and rescue are paused"));
    app.close();
    drop(app);
    assert!(!source_root.exists());
}

/// S3 C11: after a host First Save, the Current edit's inputs come from a host
/// lease on the saved project, and ending the host stops those reads.
#[cfg(target_os = "linux")]
#[test]
fn c11_host_first_save_then_current_edit_reads_through_the_lease() {
    use kinewright_agent::writer_host::SessionRoots;
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let executable = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("kinewright");
    assert!(
        executable.is_file(),
        "setup: build the shipping kinewright host first"
    );
    app.launch_host_at(
        &executable,
        "app-c11-first-save".into(),
        SessionRoots {
            read: vec![temp.root().to_path_buf()],
            write: vec![temp.root().to_path_buf()],
        },
    )
    .unwrap();
    let path = temp.path("a.kinewright");
    app.apply(Action::FirstSave(path.clone())).unwrap();
    assert_eq!(app.project_path().as_deref(), Some(path.as_path()));
    let scope = app.studio_playback_scope().expect("C11_FIRST_SAVE_SCOPE");
    let Event::QueryResult(kinewright_core::QueryResult::Document(document)) = core
        .request(Command::Query(kinewright_core::Query::Document))
        .unwrap()
    else {
        panic!("current playback document")
    };
    let inputs = app
        .studio_current_reader(&scope)
        .expect("C11_FIRST_SAVE_LEASE")
        .playback_inputs(Arc::clone(&document))
        .expect("C11_FIRST_SAVE_PLAYS");
    assert!(inputs.with_document(Arc::clone(&document)).is_ok());
    let host_pid = app.host.as_ref().unwrap().child_id().unwrap();
    app.host.as_mut().unwrap().close();
    assert!(!Path::new(&format!("/proc/{host_pid}")).exists());
    // C9's lease cache authorizes reads for at most 250 ms after a good probe.
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        inputs.with_document(document).is_err(),
        "C11_FIRST_SAVE_HOST_END_STOPS"
    );
    drop(inputs);
    app.close();
    drop(app);
}

#[cfg(target_os = "linux")]
#[test]
fn c8_failed_host_launch_keeps_source_and_restores_local_editing() {
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    edit(&core, false);
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let virtual_root = app.owner.source().unwrap().store().resolved_root().unwrap();
    let root = virtual_root.parent().unwrap().to_path_buf();
    assert!(
        root.is_dir(),
        "setup: actual source directory exists before launch"
    );
    let source_bytes = admission::tree(&root);
    assert!(
        !source_bytes.is_empty(),
        "setup: actual source data exists before launch"
    );
    assert!(source_bytes.values().any(|bytes| !bytes.is_empty()));
    let initial_physical = app
        .owner
        .source()
        .unwrap()
        .store()
        .usage()
        .unwrap()
        .physical_bytes;
    assert!(initial_physical > 0);
    let history = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let roots = kinewright_agent::writer_host::SessionRoots {
        read: vec![temp.root().to_path_buf()],
        write: vec![temp.root().to_path_buf()],
    };
    assert!(
        app.launch_host_at(
            &temp.path("absent-host-binary"),
            "launch-failure".into(),
            roots
        )
        .is_err()
    );
    let source = app.owner.source().unwrap();
    assert_eq!(source.store().resolved_root().unwrap(), virtual_root);
    assert_eq!(admission::tree(&root), source_bytes);
    assert_eq!(
        source.store().usage().unwrap().physical_bytes,
        initial_physical
    );
    assert!(root.exists());
    assert!(source.has_borrowed_sources());
    assert!(source.store().usage().unwrap().reserved_copy_bytes > 0);
    assert!(!app.read_only());
    assert_eq!(core.attachment_state(), Ok(AttachmentState::Live));
    assert_continuity_owner(&core, &history, "FAILED_LAUNCH_PRESERVES_SOURCE_WORK");
    let fresh = temp.path("elsewhere/new.kinewright");
    app.apply(Action::FirstSave(fresh.clone())).unwrap();
    let reopened = LoadedBundle::read(
        &fresh,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_continuity_owner(
        &reopened,
        &history,
        "FIRST_SAVE_PRESERVES_FAILED_LAUNCH_WORK",
    );
    assert_eq!(admission::tree(&root), source_bytes);
    app.close();
    drop(app);
    assert!(!root.exists());
}

/// Completion adapter: exact publisher-written snapshots stay on the existing GUI actor;
/// an explicit committed recovery activation creates a fresh actor even for equal content.
#[cfg(target_os = "linux")]
#[test]
fn c8_app_publisher_floor_keeps_actor_and_committed_recovery_activates_fresh_actor() {
    use kinewright_agent::writer_host::{
        HostConfig, HostOrigin, HostSourceBinding, SessionRoots, SourceServer, WriterHost,
    };
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    for n in 0..10 {
        edit(&core, n % 2 == 0);
    }
    let before = core.snapshot_identity().unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let transfer = app.owner.prepare_host_attachment().unwrap();
    let server = SourceServer::start(transfer.source_service.unwrap()).unwrap();
    let writer = WriterHost::start(HostConfig {
        data_dir: Some((temp.path("scheduler")).with_extension("voice-data")),
        desktop_notifications: false,
        scheduler_settings: Some(temp.path("scheduler")),
        project: "app-c8-floor-activation".into(),
        path: None,
        roots: SessionRoots {
            read: vec![temp.root().to_path_buf()],
            write: vec![temp.root().to_path_buf()],
        },
        origin: HostOrigin::Gui {
            initial_snapshot: Some(
                kinewright_agent::writer_host::HostSnapshot::from_history(transfer.history.clone())
                    .unwrap(),
            ),
            retention: HostSourceBinding {
                source: transfer.source.clone(),
                inputs: Some(transfer.inputs.clone()),
                callback: server.bootstrap(),
            },
            expected_root_sha256: None,
            expected_project_id: None,
        },
    })
    .unwrap();
    let initial = app.owner.freeze_host_cut().unwrap();
    app.owner.complete_host_cut(&initial, None, None).unwrap();
    drop(transfer.history);
    app.host = Some(
        host::HostAttachment::connected(
            writer.client(),
            transfer.source,
            transfer.inputs,
            server,
            Arc::downgrade(&app.originating_context),
        )
        .unwrap(),
    );
    app.frozen = false;

    let actor = core.actor_identity();
    app.apply(Action::FirstSave(temp.path("host-a.kinewright")))
        .unwrap();
    assert_eq!(
        app.owner.core().actor_identity(),
        actor,
        "FIRST_SAVE_INSTALL_PRESERVES_GUI_ACTOR"
    );
    assert_ne!(
        core.snapshot_identity().unwrap(),
        before,
        "FIRST_SAVE_SELECTS_A_NEW_INSTALL_EPOCH"
    );
    assert_eq!(app.owner.retained_host_actor_count(), 0);
    assert!(!app.is_dirty());

    for value in [true, false, true] {
        edit_attachment(&mut app, value);
        app.apply(Action::Save).unwrap();
    }
    let target = app
        .host
        .as_ref()
        .unwrap()
        .status
        .recovery_points
        .last()
        .unwrap()
        .clone();
    app.apply(Action::PreviewRecovery(target.into())).unwrap();
    let prior = app.owner.core().clone();
    app.apply(Action::OpenRecovery).unwrap();
    assert_ne!(app.owner.core().actor_identity(), prior.actor_identity());
    assert_eq!(prior.attachment_state(), Ok(AttachmentState::Sealed));
    assert_eq!(
        app.owner.core().attachment_state(),
        Ok(AttachmentState::Live)
    );
    assert_eq!(
        app.owner.retained_host_actor_count(),
        0,
        "recovery retains no hidden old GUI actor"
    );
    assert!(
        app.owner.source().is_some(),
        "the exact originating source stays with the same owner"
    );
    assert!(!app.is_dirty());
    app.close();
    writer.shutdown().unwrap();
}

/// The existing file-picker action authorizes a destination outside initial roots;
/// forwarded roots without that exact GUI admission still refuse before mutation.
#[cfg(target_os = "linux")]
#[test]
fn c8_person_picked_external_first_save_and_save_as_keep_source_and_narrowed_authority() {
    use kinewright_agent::writer_host::{
        HostCommand, HostConfig, HostOrigin, HostSnapshot, HostSourceBinding, SessionRoots,
        SourceServer, WriterHost,
    };
    let temp = temp();
    let allowed = temp.path("initial-root");
    let external = temp.path("external-root");
    let other = temp.path("other-root");
    for directory in [&allowed, &external, &other] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let core = Core::for_test(doc()).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::new(
        &allowed,
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let source_directory = app
        .owner
        .source()
        .unwrap()
        .store()
        .resolved_root()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(source_directory.is_dir());
    let original_bytes = admission::tree(&source_directory);
    assert!(!original_bytes.is_empty());
    let transfer = app.owner.prepare_host_attachment().unwrap();
    let server = SourceServer::start(transfer.source_service.unwrap()).unwrap();
    let initial_roots = SessionRoots {
        read: vec![allowed.clone()],
        write: vec![allowed.clone()],
    };
    let writer = WriterHost::start(HostConfig {
        data_dir: Some((temp.path("scheduler")).with_extension("voice-data")),
        desktop_notifications: false,
        scheduler_settings: Some(temp.path("scheduler")),
        project: "app-person-destination".into(),
        path: None,
        roots: initial_roots,
        origin: HostOrigin::Gui {
            initial_snapshot: Some(
                kinewright_agent::writer_host::HostSnapshot::from_history(transfer.history.clone())
                    .unwrap(),
            ),
            retention: HostSourceBinding {
                source: transfer.source.clone(),
                inputs: Some(transfer.inputs.clone()),
                callback: server.bootstrap(),
            },
            expected_root_sha256: None,
            expected_project_id: None,
        },
    })
    .unwrap();
    let cut = app.owner.freeze_host_cut().unwrap();
    app.owner.complete_host_cut(&cut, None, None).unwrap();
    drop(transfer.history);
    app.host = Some(
        host::HostAttachment::connected(
            writer.client(),
            transfer.source,
            transfer.inputs,
            server,
            Arc::downgrade(&app.originating_context),
        )
        .unwrap(),
    );
    app.frozen = false;
    edit(&core, false); // larger history than the attachment's initial snapshot
    let first = external.join("a.kinewright");
    app.apply(Action::FirstSave(first.clone())).unwrap();
    assert!(!app.is_dirty());
    assert_eq!(app.project_path().as_deref(), Some(first.as_path()));
    assert_eq!(admission::tree(&source_directory), original_bytes);

    let refused = other.join("unapproved.kinewright");
    let widened_forwarding = writer.client().with_roots(SessionRoots {
        read: vec![allowed.clone(), external.clone(), other.clone()],
        write: vec![allowed, external.clone(), other.clone()],
    });
    let reply = widened_forwarding
        .request(HostCommand::SaveAs {
            destination: refused.clone(),
            snapshot: HostSnapshot::capture(&core).unwrap(),
        })
        .unwrap();
    assert!(
        reply.error.is_some(),
        "forwarded roots alone never authorize an external destination"
    );
    assert!(!refused.exists());
    assert!(admission::tree(&other).is_empty());

    edit_attachment(&mut app, true);
    let second = other.join("person-picked.kinewright");
    app.apply(Action::SaveAs(second.clone())).unwrap();
    assert_eq!(app.project_path().as_deref(), Some(second.as_path()));
    assert!(!app.is_dirty());
    let reopened = LoadedBundle::read(
        &second,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .open_manual()
    .unwrap();
    assert_eq!(
        reopened.export_history().unwrap(),
        core.export_history().unwrap()
    );
    assert_eq!(admission::tree(&source_directory), original_bytes);
    app.apply(Action::Save).unwrap(); // later IO uses only the host-admitted current scope
    let pins = app
        .owner
        .source()
        .unwrap()
        .store()
        .retention_probe()
        .unwrap();
    let usage = app.owner.source().unwrap().store().usage().unwrap();
    app.operation_panicked();
    let never = temp.path("never-admitted/new.kinewright");
    assert!(app.apply(Action::FirstSave(never.clone())).is_err());
    assert!(app.apply(Action::SaveAs(never.clone())).is_err());
    assert!(app.apply(Action::RescueTo(never.clone())).is_err());
    assert!(!never.parent().unwrap().exists());
    assert_eq!(admission::tree(&source_directory), original_bytes);
    assert_eq!(
        app.owner
            .source()
            .unwrap()
            .store()
            .retention_probe()
            .unwrap(),
        pins
    );
    let retained = app.owner.source().unwrap().store().usage().unwrap();
    assert_eq!(retained.physical_bytes, usage.physical_bytes);
    assert_eq!(retained.reserved_bytes, usage.reserved_bytes);
    assert!(app.close());
    writer.shutdown().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn g05l_live_coalesced_preview_precedes_disk_ack() {
    use kinewright_agent::ja_harness::protocol::Mode;
    let temp = temp();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../kinewright-agent/tests/fixtures/ja/s2-manual-stream.json");
    // This App-private bridge runs the same additive fixture through the real
    // producer, Core, media engine, presenter callback, shipping child and publisher.
    for (mode, name) in [(Mode::Baseline, "baseline"), (Mode::Revised, "revised")] {
        let output = std::env::var_os("JA_MANUAL_APP_OUTPUT")
            .map_or_else(|| temp.path(name), |root| PathBuf::from(root).join(name));
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        assert_eq!(
            crate::ja_harness::run(&fixture, &output, mode).unwrap(),
            0,
            "{}",
            output.display()
        );
        let observation: serde_json::Value = serde_json::from_slice(
            &std::fs::read(output.join("artifacts/observation-1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            observation["center_rgba"],
            serde_json::json!([255, 0, 0, 255])
        );
        if mode == Mode::Revised {
            assert_eq!(observation["manual_stream"]["complete"], true);
            assert_eq!(
                observation["manual_stream"]["painted_frames"][0]["center_rgba"],
                serde_json::json!([0, 255, 0, 255])
            );
            assert_eq!(
                observation["manual_stream"]["painted_frames"][1]["center_rgba"],
                serde_json::json!([255, 0, 0, 255])
            );

            assert_eq!(
                observation["manual_stream"]["accepted"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn edit_attachment(app: &mut Ja1Attachment, locked: bool) {
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked,
    }))
    .unwrap();
    app.settle_manual_for_test();
    assert_eq!(
        app.owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document
            .tracks[0]
            .sync_lock,
        locked
    );
}

#[cfg(target_os = "linux")]
#[test]
fn g05l_w05_all_manual_producers_respect_the_actor_cut() {
    crate::app::ja_c9_manual_producer_gate_witness();
}

#[cfg(target_os = "linux")]
#[test]
fn g05l_every_producer_stays_frozen_until_equivalence() {
    for first_save in [false, true] {
        observe_c10(first_save);
    }
}

#[cfg(target_os = "linux")]
fn assert_recovery_install(
    before: &serde_json::Value,
    after: &kinewright_project::operation_history::OwnerSnapshot,
) {
    assert_eq!(
        after.history().epoch,
        before["history"]["epoch"].as_u64().unwrap() + 1,
        "RECOVERY_SELECTS_EXACTLY_ONE_NEW_EPOCH"
    );
    let mut expected = before.clone();
    expected["history"]["epoch"] = serde_json::json!(after.history().epoch);
    assert!(
        expected == serde_json::to_value(after).unwrap(),
        "RECOVERY_PRESERVES_DOCUMENT_STACKS_LEDGER_LINEAGE_AND_RESOURCES"
    );
}

#[cfg(target_os = "linux")]
pub(crate) fn observe_c10(first_save: bool) -> serde_json::Value {
    use kinewright_agent::writer_host::{HostCommand, SessionRoots};
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let path = temp.path("c10.kinewright");
    if !first_save {
        owner.first_save(&path, StorageLimits::default()).unwrap();
    }
    let mut app = Ja1Attachment::new(owner).unwrap();
    app.launch_host_at(
        &host::executable(),
        "c10-gui".into(),
        SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
    )
    .unwrap();
    if first_save {
        app.apply(Action::FirstSave(path.clone())).unwrap();
    }
    let source_usage = app.owner.source().map(|s| s.store().usage().unwrap());
    let gate = app
        .host
        .as_ref()
        .unwrap()
        .manual
        .as_ref()
        .unwrap()
        .permit
        .clone();
    let operation = Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    };
    gate.send(Command::Do(operation.clone())).unwrap();
    // The actor barrier drains the submitted send; it cannot become a post-cut edit.
    let cut = app.owner.freeze_host_cut().unwrap();
    let before = serde_json::to_value(core.export_history().unwrap()).unwrap();
    assert_eq!(before["history"]["undo"].as_array().unwrap().len(), 1);
    app.host.as_mut().unwrap().cut = Some(cut);
    let commands = [
        Command::Do(operation.clone()),
        Command::DoBatch(vec![operation.clone()]),
        Command::DoBatchCoalesced {
            operations: vec![operation.clone()],
            coalesce_key: "live-control".into(),
        },
        Command::Undo,
        Command::Redo,
        Command::DoIfRevision {
            expected: cut.change().revision,
            operation: operation.clone(),
            token: None,
        },
        Command::DoBatchIfRevision {
            expected: cut.change().revision,
            operations: vec![operation],
        },
    ];
    let producer_count = commands.len();
    let mut refused = 0;
    for command in commands {
        assert!(app.read_only());
        app.send_manual(command.clone()).unwrap();
        app.settle_manual_for_test();
        assert!(
            matches!(
                gate.request(command.clone()),
                Err(kinewright_project::operation_actor::Refusal {
                    error: kinewright_project::operation_actor::Error::MutationRefused(
                        kinewright_core::CoreMutationRefusal::Frozen
                    ),
                    ..
                })
            ),
            "{command:?}"
        );
        refused += 1;
        core.send(command).unwrap();
        assert_eq!(core.snapshot_identity().unwrap(), cut.identity());
    }
    assert!(
        app.owner
            .install_host_snapshot(core.portable_history().unwrap())
            .is_err()
    );
    let client = app.host_client().unwrap();
    assert!(
        client
            .request(HostCommand::ReadHistory)
            .unwrap()
            .error
            .is_none()
    );
    app.host.as_mut().unwrap().kill_owned_child();
    app.host
        .as_mut()
        .unwrap()
        .begin_manual_recovery(&mut app.owner)
        .unwrap();
    assert!(app.apply(Action::Save).is_err());
    assert!(
        !app.retention_lost,
        "a refused action during recovery cannot discard proven source ownership"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        app.poll_host();
        if !app.read_only() {
            break;
        }
        assert!(
            app.host.as_ref().unwrap().recovery_running(),
            "recovery finished without equivalence: {}",
            app.message
        );
        assert!(std::time::Instant::now() < deadline, "{}", app.message);
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    assert!(matches!(
        gate.request(Command::Undo),
        Err(kinewright_project::operation_actor::Refusal { .. })
    ));
    assert_eq!(
        *core.export_history().unwrap().history().document,
        serde_json::from_value::<Document>(before["history"]["document"].clone()).unwrap()
    );
    assert!(!app.is_dirty());
    if let Some(before) = source_usage {
        let after = app.owner.source().unwrap().store().usage().unwrap();
        assert_eq!(after.physical_bytes, before.physical_bytes);
        assert!(after.reserved_copy_bytes >= before.reserved_copy_bytes);
    }
    let actual = core.export_history().unwrap();
    assert_recovery_install(&before, &actual);
    let observed = serde_json::json!({"query": matches!(core.request(Command::Query(Query::Snapshot)).unwrap(), Event::QueryResult(_)), "recovery": {
        "exact": actual.identity().unwrap() == core.snapshot_identity().unwrap(), "frozen_producers": refused == producer_count,
        "fresh_lease": !app.read_only(), "saved": !app.is_dirty(), "stacks_preserved": serde_json::to_value(&actual.history().undo).unwrap() == before["history"]["undo"] && serde_json::to_value(&actual.history().redo).unwrap() == before["history"]["redo"],
    }});
    assert!(app.close());
    observed
}

#[cfg(target_os = "linux")]
#[test]
fn g05a_first_edit_undo_and_exact_switch_back() {
    observe_c11(false);
    observe_c11(true);
}

#[cfg(target_os = "linux")]
pub(crate) fn observe_c11(reply_drop: bool) -> serde_json::Value {
    observe_c11_fault(reply_drop.then_some(("switch", false)))
}

#[cfg(target_os = "linux")]
fn observe_c11_fault(fault: Option<(&'static str, bool)>) -> serde_json::Value {
    use kinewright_agent::writer_host::{HostCommand, SessionRoots};
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    let path = temp.path("c11.kinewright");
    owner.first_save(&path, StorageLimits::default()).unwrap();
    edit(&core, false);
    owner.save_active().unwrap();
    edit(&core, true);
    core.request(Command::Undo).unwrap();
    owner.save_active().unwrap();
    let mut old_history = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    app.launch_host_at(
        &host::executable(),
        "c11-app".into(),
        SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
    )
    .unwrap();
    let old_branch = app
        .host
        .as_ref()
        .unwrap()
        .client
        .request(HostCommand::CurrentAttachment)
        .unwrap()
        .switch_attachment
        .unwrap()
        .current
        .branch;
    let old_permit = app
        .host
        .as_ref()
        .unwrap()
        .manual
        .as_ref()
        .unwrap()
        .permit
        .clone();
    // Pick a recovery point the writer currently offers after continuity and
    // stream authority have been published; an automatic point is not pinned.
    let target = app.host.as_ref().unwrap().status.recovery_points[0]
        .clone()
        .into();
    app.apply(Action::PreviewRecovery(target)).unwrap();
    let staged_actor = app
        .host
        .as_ref()
        .unwrap()
        .prepared_switch_probe()
        .expect("GUI resources must be staged before the selection publication");
    assert_eq!(
        staged_actor.attachment_state().unwrap(),
        AttachmentState::Frozen
    );
    let frozen = app.read_only()
        && matches!(
            old_permit.request(Command::Undo),
            Err(kinewright_project::operation_actor::Refusal { .. })
        );
    assert!(frozen);
    let proxy =
        fault.map(|(command, before)| app.host.as_mut().unwrap().drop_http_reply(command, before));
    if let Some(proxy) = &proxy {
        assert!(
            app.apply(Action::OpenRecovery).is_err(),
            "the real App must see the transport error"
        );
        assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!app.retention_lost, "reply loss is not confirmed host loss");
        assert!(app.read_only());
        app.apply(Action::Retry).unwrap();
    } else {
        app.apply(Action::OpenRecovery).unwrap();
    }
    assert!(!app.read_only());
    let selected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let selected_actor = app.owner.core().actor_identity();
    assert_eq!(selected_actor, staged_actor.actor_identity());
    let fresh = app
        .host
        .as_ref()
        .unwrap()
        .manual
        .as_ref()
        .unwrap()
        .permit
        .clone();
    fresh
        .request(Command::Do(Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: !selected["history"]["document"]["tracks"][0]["sync_lock"]
                .as_bool()
                .unwrap(),
        }))
        .unwrap();
    fresh.request(Command::Undo).unwrap();
    let first_undo = *app
        .owner
        .core()
        .export_history()
        .unwrap()
        .history()
        .document
        == serde_json::from_value::<Document>(selected["history"]["document"].clone()).unwrap();
    assert!(first_undo);
    app.apply(Action::PreviewRecovery(RecoverySelection::WorkingBranch(
        old_branch.clone(),
    )))
    .unwrap();
    app.apply(Action::OpenRecovery).unwrap();
    let restored = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    assert!(
        restored["history"]["epoch"].as_u64().unwrap()
            > old_history["history"]["epoch"].as_u64().unwrap()
    );
    old_history["history"]["epoch"] = restored["history"]["epoch"].clone();
    let exact = restored == old_history;
    assert!(exact);
    assert_ne!(app.owner.core().actor_identity(), selected_actor);
    let stale = matches!(
        old_permit.request(Command::Redo),
        Err(kinewright_project::operation_actor::Refusal { .. })
    );
    assert!(stale);
    let attachment = app
        .host
        .as_ref()
        .unwrap()
        .client
        .request(HostCommand::CurrentAttachment)
        .unwrap()
        .switch_attachment
        .unwrap();
    assert_eq!(attachment.current.branch, old_branch);
    let saved = !app.is_dirty();
    assert!(saved);
    let query = matches!(
        app.owner
            .core()
            .request(Command::Query(Query::Snapshot))
            .unwrap(),
        Event::QueryResult(_)
    );
    assert!(app.close());
    drop(app);
    let mut reopened = Ja1Attachment::open(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    reopened
        .launch_host_at(
            &host::executable(),
            "c11-app-reopened".into(),
            SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
        )
        .unwrap();
    assert!(!reopened.read_only());
    assert_eq!(
        reopened.view.as_ref().unwrap().core.actor_identity(),
        reopened.owner.core().actor_identity()
    );
    reopened
        .host
        .as_ref()
        .unwrap()
        .manual
        .as_ref()
        .unwrap()
        .permit
        .request(Command::Undo)
        .unwrap();
    assert!(
        reopened
            .view
            .as_ref()
            .unwrap()
            .events
            .try_iter()
            .any(|event| matches!(event, Ok(Event::DocumentChanged { .. }))),
        "the actual restored view must receive the first edit's Core event"
    );
    assert!(reopened.close());
    serde_json::json!({"query": query, "switch": { "exact": exact, "frozen": frozen, "first_undo": first_undo, "stale": stale, "saved": saved, "generation": attachment.switch_generation == 2 }})
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_confirm_reply_loss_retries_installed_b_without_reinstallation() {
    observe_c11_fault(Some(("confirm_switch", false)));
    observe_c11_fault(Some(("confirm_switch", true)));
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_legacy_unsaved_activation_keeps_local_save_and_exact_reopen() {
    crate::app::ja_s2h_legacy_activation_witness();
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_unlaunchable_host_restores_local_writer_and_both_saves() {
    use kinewright_agent::writer_host::SessionRoots;
    for corrupt in [false, true] {
        let temp = temp();
        let path = temp.path("a.kinewright");
        let core = Core::for_test(doc()).unwrap();
        let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
            temp.root(),
            &core,
            StorageLimits::default(),
        )
        .unwrap();
        owner.first_save(&path, StorageLimits::default()).unwrap();
        edit(&core, false);
        let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
        let executable = temp.path("broken-host");
        if corrupt {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&executable, b"invalid executable\0").unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut app = Ja1Attachment::new(owner).unwrap();
        assert!(
            app.launch_host_at(
                &executable,
                "s2h-launch".into(),
                SessionRoots {
                    read: vec![temp.root().into()],
                    write: vec![temp.root().into()]
                }
            )
            .is_err()
        );
        assert!(
            !app.retention_lost,
            "pre-acquisition failure must restore local authority"
        );
        assert!(!app.read_only());
        assert_eq!(core.attachment_state(), Ok(AttachmentState::Live));
        app.apply(Action::Save).unwrap();
        let copy = temp.path("b.kinewright");
        app.apply(Action::SaveAs(copy.clone())).unwrap();
        assert!(app.close());
        drop(app);
        for destination in [&path, &copy] {
            let reopened = kinewright_project::editing_session::Ja1EditingSession::open(
                destination,
                &kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default(),
                ),
            )
            .unwrap();
            assert_continuity_owner(
                reopened.core(),
                &expected,
                "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_manual_and_save_reply_loss_reconcile_originals_and_kill_is_l2() {
    use kinewright_agent::writer_host::SessionRoots;
    for command in ["commit_history", "save"] {
        let temp = temp();
        let path = temp.path("a.kinewright");
        let core = Core::for_test(doc()).unwrap();
        let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
            temp.root(),
            &core,
            StorageLimits::default(),
        )
        .unwrap();
        owner.first_save(&path, StorageLimits::default()).unwrap();
        let mut app = Ja1Attachment::new(owner).unwrap();
        app.launch_host_at(
            &host::executable(),
            "s2h-reply".into(),
            SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
        )
        .unwrap();
        let permit = app
            .host
            .as_ref()
            .unwrap()
            .manual
            .as_ref()
            .unwrap()
            .permit
            .clone();
        assert!(matches!(
            permit
                .request(Command::Do(Operation::SetTrackSyncLock {
                    track: TrackId(1),
                    locked: false
                }))
                .unwrap(),
            Event::DocumentChanged { .. }
        ));
        let accepted = permit.pending().unwrap();
        let original = accepted[0].decode().unwrap();
        let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
        let proxy = app.host.as_mut().unwrap().drop_http_reply(command, false);
        assert!(app.apply(Action::Save).is_err());
        assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!app.retention_lost);
        assert!(app.read_only());
        let child = app.host.as_ref().unwrap().child_id();
        let recovery_proxy = app
            .host
            .as_mut()
            .unwrap()
            .drop_http_reply("publish_barrier", false);
        app.apply(Action::Retry).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.host.as_ref().unwrap().recovery_running() && std::time::Instant::now() < deadline
        {
            app.poll_host();
            std::thread::park_timeout(std::time::Duration::from_millis(5));
        }
        assert!(
            recovery_proxy
                .dropped
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(app.read_only());
        assert!(!app.retention_lost);
        assert_eq!(
            app.host.as_ref().unwrap().child_id(),
            child,
            "recovery reply loss must retain the same owned host for another Retry"
        );
        assert!(!app.host.as_mut().unwrap().confirmed_lost());
        app.apply(Action::Retry).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.read_only() && std::time::Instant::now() < deadline {
            app.poll_host();
            std::thread::park_timeout(std::time::Duration::from_millis(5));
        }
        assert!(!app.read_only(), "{}", app.message);
        assert!(!app.retention_lost);
        // Recovery-close may close the gesture; it cannot add or replay an edit.
        let after = core.export_history().unwrap();
        assert_eq!(
            *after.history().document,
            serde_json::from_value::<Document>(expected["history"]["document"].clone()).unwrap()
        );
        assert_recovery_install(&expected, &after);
        app.host.as_mut().unwrap().kill_owned_child();
        app.poll_host();
        assert!(
            app.retention_lost,
            "confirmed host death must still reach L2"
        );
        assert!(
            app.apply(Action::SaveAs(temp.path("forbidden.kinewright")))
                .is_err()
        );
        assert!(app.close());
        drop(app);
        let writer = LoadedBundle::read(
            &path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap()
        .into_writer()
        .unwrap();
        let install = writer
            .checkpoint(writer.manual_branch_id())
            .unwrap()
            .install
            .as_ref()
            .unwrap();
        let receipt = install
            .stream
            .as_ref()
            .unwrap()
            .lookup(&original)
            .unwrap()
            .expect("RECOVERY_RETAINS_ORIGINAL_NATIVE_RECEIPT");
        assert_eq!(receipt.command, original.digest().unwrap());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_direct_legacy_handoff_keeps_exact_history_until_local_studio_save() {
    use kinewright_agent::writer_host::SessionRoots;
    let temp = temp();
    let path = temp.path("legacy.kinewright");
    let document = doc();
    std::fs::write(
        &path,
        kinewright_project::serialize_project_document(&document).unwrap(),
    )
    .unwrap();
    let core = Core::for_test(document).unwrap();
    edit(&core, false);
    let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let admission = BundleWriteAdmission::read(&path).unwrap();
    let owner = kinewright_project::editing_session::Ja1EditingSession::activate(
        &path, admission, &core, None,
    )
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    assert!(
        app.launch_host_at(
            &host::executable(),
            "s2h-direct-legacy".into(),
            SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()]
            }
        )
        .is_err()
    );
    assert!(!app.retention_lost);
    assert!(!app.read_only());
    assert_continuity_owner(&core, &expected, "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER");
    app.apply(Action::Save).unwrap();
    assert!(app.close());
    drop(app);
    let reopened = kinewright_project::editing_session::Ja1EditingSession::open(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    assert_continuity_owner(
        reopened.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
}

#[cfg(target_os = "linux")]
fn s2h_fix3_app(dirty: bool) -> (TempDirectory, Ja1Attachment, PathBuf) {
    use kinewright_agent::writer_host::SessionRoots;
    let temp = temp();
    let path = temp.path("fix3.kinewright");
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    owner.first_save(&path, StorageLimits::default()).unwrap();
    if dirty {
        edit(&core, false);
    }
    let mut app = Ja1Attachment::new(owner).unwrap();
    app.launch_host_at(
        &host::executable(),
        "fix3-app".into(),
        SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
    )
    .unwrap();
    (temp, app, path)
}

#[cfg(target_os = "linux")]
fn s2h_fix3_wait(app: &mut Ja1Attachment) {
    // HX-T9: this only guards against a hang. Recovery of the HX-T2 barrier
    // fixtures (snapshots at the barrier size) took over 20 s in loaded CI shards.
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs(120);
    while app.host.as_ref().unwrap().recovery_running() && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    assert!(
        !app.host.as_ref().unwrap().recovery_running(),
        "recovery timed out after {:?}",
        started.elapsed()
    );
    if started.elapsed() > std::time::Duration::from_secs(20) {
        eprintln!("HX_T9_SLOW_RECOVERY {:?}", started.elapsed());
    }
}

#[cfg(target_os = "linux")]
fn s2h_fix3_barrier_reply(command: &'static str, explicit_recovery: bool) {
    use kinewright_agent::writer_host::HostCommand;
    let (_temp, mut app, path) = s2h_fix3_app(false);
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: true,
    }))
    .unwrap();
    app.settle_manual_for_test();
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let actor = app.owner.core().actor_identity();
    let proxy = app.host.as_mut().unwrap().drop_http_reply("save", false);
    assert!(app.apply(Action::Save).is_err());
    assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
    let barrier_proxy = app.host.as_mut().unwrap().drop_http_reply(command, false);
    if explicit_recovery {
        app.host
            .as_mut()
            .unwrap()
            .begin_manual_recovery(&mut app.owner)
            .unwrap();
    } else {
        app.apply(Action::Retry).unwrap();
    }
    s2h_fix3_wait(&mut app);
    assert!(
        barrier_proxy
            .dropped
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(app.read_only());
    assert!(!app.retention_lost);
    app.apply(Action::Retry).unwrap();
    s2h_fix3_wait(&mut app);
    assert!(
        !app.read_only(),
        "Retry must complete recovery: {}; host={}",
        app.message,
        app.host.as_ref().unwrap().status.message
    );
    assert_eq!(app.owner.core().actor_identity(), actor);
    let installed = app.owner.core().export_history().unwrap();
    assert_recovery_install(&expected, &installed);
    let exact = installed.identity().unwrap();
    drop(installed);
    drop(expected);
    let host_history = app
        .host_client()
        .unwrap()
        .request(HostCommand::ReadHistory)
        .unwrap()
        .history
        .unwrap();
    assert_eq!(host_history.identity(), exact);
    assert!(app.close());
    drop(app);
    let mut loaded = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    let restored = loaded.open_manual().unwrap();
    assert_eq!(restored.snapshot_identity().unwrap(), exact);
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_begin_recovery_reply_loss_retries_original_plan() {
    s2h_fix3_barrier_reply("begin_recovery", false);
}

#[cfg(target_os = "linux")]
fn hx_t2_barrier_capacity_ui(cap: u64) {
    use kinewright_agent::writer_host::{
        HostCommand, HostConfig, HostOrigin, SessionRoots, WriterHost,
    };
    use kinewright_core::{Marker, MarkerId, TimeCode};
    let temp = temp();
    let path = temp.path("hx-t2.kinewright");
    let mut document = doc();
    document.markers.push(Marker {
        id: MarkerId(1),
        position: TimeCode::ZERO,
        // One tab takes three wire bytes in both the baseline and current document.
        label: "\t".repeat(usize::try_from(cap / 6 + 1).unwrap()),
        color_token: 0,
    });
    let core = Core::for_test(document).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    owner.first_save(&path, StorageLimits::default()).unwrap();
    drop(owner.prepare_host_attachment().unwrap());

    let writer = WriterHost::start(HostConfig {
        data_dir: Some(temp.path("data")),
        desktop_notifications: false,
        scheduler_settings: Some(temp.path("scheduler")),
        project: "hx-t2-ui".into(),
        path: Some(path.clone()),
        roots: SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
        origin: HostOrigin::Headless,
    })
    .unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let initial = app.owner.freeze_host_cut().unwrap();
    app.owner.complete_host_cut(&initial, None, None).unwrap();
    let context = Arc::downgrade(&app.originating_context);
    let server = kinewright_agent::writer_host::SourceServer::start_context(|| Ok(())).unwrap();
    app.host = Some(
        host::HostAttachment::connected(
            writer.client(),
            None,
            app.owner.current_inputs_ref().clone(),
            server,
            context,
        )
        .unwrap(),
    );
    app.start_host_manual().unwrap();

    // Hold publication so the edit stays pending and triggers barrier recovery.
    app.host.as_mut().unwrap().manual_publication_hold = true;
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    app.host.as_mut().unwrap().manual_publication_hold = false;
    app.host.as_mut().unwrap().unknown_operation = true;
    app.host
        .as_mut()
        .unwrap()
        .begin_manual_recovery(&mut app.owner)
        .unwrap();
    s2h_fix3_wait(&mut app);

    assert!(app.read_only());
    assert_eq!(app.message, RECOVERY_REOPEN_TEXT);
    assert_eq!(app.manual_refusal_reason(), RECOVERY_REOPEN_TEXT);
    assert_eq!(
        app.manual_persistent_status().as_deref(),
        Some(RECOVERY_REOPEN_TEXT)
    );
    assert!(
        !app.close_text().contains("it is not Saved"),
        "HX_T2_CLOSE_TEXT_CONTRADICTION: {}",
        app.close_text()
    );
    let ui_text = rendered(&app);
    assert!(
        ui_text.contains(RECOVERY_REOPEN_TEXT),
        "HX_T2_UI_MESSAGE: {ui_text}"
    );
    assert!(
        !ui_text.contains("are not Saved yet"),
        "HX_T2_UI_CONTRADICTION: {ui_text}"
    );
    for forbidden in ["barrier", "snapshot", "capacity", "escaped bytes", "!"] {
        assert!(
            !app.message.to_ascii_lowercase().contains(forbidden),
            "HX_T2_INTERNAL_TERM {forbidden}: {}",
            app.message
        );
    }

    // A later Status heartbeat must keep the reopen instruction visible.
    let heartbeat = app
        .host_client()
        .unwrap()
        .request(HostCommand::Status)
        .unwrap();
    app.accept_host_reply(heartbeat).unwrap();
    assert_eq!(app.message, RECOVERY_REOPEN_TEXT);
    assert!(rendered(&app).contains(RECOVERY_REOPEN_TEXT));

    assert!(app.close());
    drop(app);
    writer.shutdown().unwrap();

    let pool = kinewright_project::operation_history::HistoryPool::new(
        kinewright_project::operation_history::PoolLimits::default(),
    );
    let reopened =
        kinewright_project::editing_session::Ja1EditingSession::open(&path, &pool).unwrap();
    let Event::QueryResult(QueryResult::Document(restored)) = reopened
        .core()
        .request(Command::Query(Query::Document))
        .unwrap()
    else {
        unreachable!();
    };
    assert!(!restored.tracks[0].sync_lock);
}

#[cfg(target_os = "linux")]
#[test]
fn hx_t2_publish_barrier_capacity_refusal_shows_close_and_reopen_message() {
    hx_t2_barrier_capacity_ui(kinewright_agent::writer_host::PUBLISH_BARRIER_SNAPSHOT_BYTES);
}

#[cfg(target_os = "linux")]
#[test]
fn hx_t2_confirm_barrier_capacity_refusal_shows_close_and_reopen_message() {
    hx_t2_barrier_capacity_ui(kinewright_agent::writer_host::CONFIRM_BARRIER_SNAPSHOT_BYTES);
}

#[path = "ja1_s3_attachment_tests.rs"]
mod s3;

#[cfg(target_os = "linux")]
#[test]
fn s2h_floor_confirm_reply_loss_adopts_recorded_close_plan() {
    s2h_fix3_barrier_reply("confirm_barrier", true);
}
#[cfg(target_os = "linux")]
#[test]
fn s2h_close_confirm_reply_loss_reuses_delivered_authority() {
    s2h_fix3_barrier_reply("confirm_barrier", false);
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_completed_switch_then_lost_save_uses_c10_on_same_actor() {
    use kinewright_agent::writer_host::HostCommand;
    let (_temp, mut app, _path) = s2h_fix3_app(false);
    let target = app.host.as_ref().unwrap().status.recovery_points[0].clone();
    app.apply(Action::PreviewRecovery(target.into())).unwrap();
    app.apply(Action::OpenRecovery).unwrap();
    assert!(
        app.host.as_ref().unwrap().switch_envelope.is_none(),
        "completed switch envelope must retire"
    );
    let actor = app.owner.core().actor_identity();
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    // Drain the acknowledgement before losing the later Save response.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.host.as_ref().unwrap().pending_count() > 0 && std::time::Instant::now() < deadline {
        app.poll_host();
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.host.as_ref().unwrap().pending_count(), 0);
    let proxy = app.host.as_mut().unwrap().drop_http_reply("save", false);
    assert!(app.apply(Action::Save).is_err());
    app.apply(Action::Retry).unwrap();
    s2h_fix3_wait(&mut app);
    assert!(!app.read_only(), "{}", app.message);
    assert_eq!(app.owner.core().actor_identity(), actor);
    let installed = app.owner.core().export_history().unwrap();
    assert_recovery_install(&expected, &installed);
    let exact = installed.identity().unwrap();
    drop(installed);
    drop(expected);
    assert_eq!(
        app.host_client()
            .unwrap()
            .request(HostCommand::ReadHistory)
            .unwrap()
            .history
            .unwrap()
            .identity(),
        exact,
        "COMPLETED_SWITCH_RETAINS_LATER_RECOVERY_IDENTITY"
    );
    assert!(matches!(
        app.host
            .as_ref()
            .unwrap()
            .manual
            .as_ref()
            .unwrap()
            .permit
            .request(Command::Undo)
            .unwrap(),
        Event::DocumentChanged { .. }
    ));
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_status_heartbeat_never_thaws_unknown_save_with_or_without_permit() {
    for dirty in [false, true] {
        let (_temp, mut app, _path) = s2h_fix3_app(dirty);
        assert_eq!(app.host.as_ref().unwrap().manual.is_none(), dirty);
        let before = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
        let status_proxy = app.host.as_mut().unwrap().drop_http_reply("status", false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1300);
        while std::time::Instant::now() < deadline {
            app.poll_host();
            assert!(
                !app.host.as_ref().unwrap().unknown_operation,
                "a lost read-only heartbeat creates no unknown publication"
            );
            std::thread::park_timeout(std::time::Duration::from_millis(5));
        }
        assert!(
            status_proxy
                .dropped
                .load(std::sync::atomic::Ordering::Acquire)
        );
        let proxy = app.host.as_mut().unwrap().drop_http_reply("save", false);
        assert!(app.apply(Action::Save).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1300);
        let mut replies = 0;
        while std::time::Instant::now() < deadline {
            replies += usize::from(app.poll_host());
            assert!(app.read_only(), "Status cannot resolve an unknown Save");
            assert_eq!(
                app.owner.core().attachment_state(),
                Ok(AttachmentState::Frozen),
                "heartbeat must keep producers fenced"
            );
            assert_eq!(
                serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
                before
            );
            assert!(matches!(
                app.owner.core().request(Command::Undo),
                Err(kinewright_project::operation_actor::Refusal { .. })
            ));
            std::thread::park_timeout(std::time::Duration::from_millis(5));
        }
        assert!(replies > 0, "normal heartbeat must actually complete");
        app.apply(Action::Retry).unwrap();
        s2h_fix3_wait(&mut app);
        assert!(!app.read_only(), "{}", app.message);
        assert!(!app.retention_lost);
        assert!(app.close());
        drop(proxy);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_lost_save_as_and_preview_replies_replay_original_results() {
    use kinewright_agent::writer_host::HostCommand;
    let (temp, mut app, _path) = s2h_fix3_app(false);
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let actor = app.owner.core().actor_identity();
    let proxy = app.host.as_mut().unwrap().drop_http_reply("save_as", false);
    let destination = temp.path("saved-as.kinewright");
    assert!(app.apply(Action::SaveAs(destination.clone())).is_err());
    assert!(app.host.as_ref().unwrap().manual.is_none());
    app.apply(Action::Retry).unwrap();
    assert!(
        !app.read_only(),
        "Save As Retry must install its exact result: {}",
        app.message
    );
    assert_eq!(app.owner.core().actor_identity(), actor);
    assert_continuity_owner(
        app.owner.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    let target = app.host.as_ref().unwrap().status.recovery_points[0].clone();
    let preview_proxy = app
        .host
        .as_mut()
        .unwrap()
        .drop_http_reply("preview_recovery", false);
    assert!(app.apply(Action::PreviewRecovery(target.into())).is_err());
    app.apply(Action::Retry).unwrap();
    assert!(app.host.as_ref().unwrap().pending_switch());
    app.apply(Action::OpenRecovery).unwrap();
    assert!(!app.read_only());
    assert!(
        app.host_client()
            .unwrap()
            .request(HostCommand::Status)
            .unwrap()
            .error
            .is_none()
    );
    assert!(app.close());
    drop(app);
    let mut loaded = LoadedBundle::read(
        &destination,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    let restored = loaded.open_manual().unwrap();
    assert_eq!(
        *restored.export_history().unwrap().history().document,
        serde_json::from_value::<Document>(expected["history"]["document"].clone()).unwrap()
    );
    drop((proxy, preview_proxy));
}

#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn s2h_lost_save_floor_stays_frozen_until_exact_publisher_result() {
    use kinewright_agent::writer_host::{HostCommand, SessionRoots};
    let temp = temp();
    let path = temp.path("floor.kinewright");
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    owner.first_save(&path, StorageLimits::default()).unwrap();
    // Keep the original 12,000-step cut. A lost Save must preserve it exactly
    // while producers remain frozen until the recorded publisher result wins.
    for index in 0..12_000 {
        edit(&core, index % 2 == 0);
    }
    let before = core.export_history().unwrap();
    assert_eq!(
        before.history().undo.len(),
        12_000,
        "TWELVE_THOUSAND_RETAINED_EXECUTOR_STEPS"
    );
    let mut before = {
        let value = serde_json::to_value(&before).unwrap();
        drop(before);
        value
    };
    let mut app = Ja1Attachment::new(owner).unwrap();
    app.launch_host_at(
        &host::executable(),
        "fix3-save-floor".into(),
        SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        },
    )
    .unwrap();
    assert!(app.host.as_ref().unwrap().manual.is_none());
    // Handover starts a fresh attachment epoch before the Save request. The
    // frozen cut below must preserve that complete state until its exact reply.
    let handed = core.export_history().unwrap();
    let handed_json = serde_json::to_value(&handed).unwrap();
    assert_eq!(
        handed_json["history"]["epoch"].as_u64(),
        before["history"]["epoch"].as_u64().map(|epoch| epoch + 1),
        "SAVE_FLOOR_HANDOVER_ADVANCES_ONLY_INSTALL_EPOCH"
    );
    before["history"]["epoch"] = handed_json["history"]["epoch"].clone();
    assert_eq!(
        handed_json, before,
        "SAVE_FLOOR_HANDOVER_PRESERVES_ALL_RETAINED_WORK"
    );
    let before = handed.identity().unwrap();
    drop(handed);
    let proxy = app.host.as_mut().unwrap().drop_http_reply("save", false);
    assert!(app.apply(Action::Save).is_err());
    let remote = app
        .host_client()
        .unwrap()
        .request(HostCommand::ReadHistory)
        .unwrap()
        .history
        .unwrap();
    let peer = Core::peer_for_test(remote.clone()).unwrap();
    assert_eq!(
        peer.export_history().unwrap().history().undo.len(),
        12_000,
        "SAVE_CANNOT_FOLD_A_RETAINED_EXECUTOR_SUFFIX"
    );
    drop(peer);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1400);
    let mut replies = 0;
    while std::time::Instant::now() < deadline {
        replies += usize::from(app.poll_host());
        assert!(
            app.read_only(),
            "heartbeat must not thaw the cut before publisher confirmation"
        );
        assert_eq!(core.snapshot_identity().unwrap(), before);
        std::thread::park_timeout(std::time::Duration::from_millis(5));
    }
    assert!(replies > 0);
    app.apply(Action::Retry).unwrap();
    assert!(!app.read_only(), "{}", app.message);
    assert_eq!(core.snapshot_identity().unwrap(), remote.identity());
    assert!(app.close());
    drop(app);
    let mut loaded = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    let restored = loaded.open_manual().unwrap();
    assert_eq!(restored.snapshot_identity().unwrap(), remote.identity());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_lost_destination_admission_and_manual_grant_replies_retry_in_context() {
    for command in ["admit_destination", "acquire_manual", "first_save"] {
        use kinewright_agent::writer_host::SessionRoots;
        let temp = temp();
        let core = Core::for_test(doc()).unwrap();
        let owner = kinewright_project::editing_session::Ja1EditingSession::new(
            temp.root(),
            &core,
            StorageLimits::default(),
        )
        .unwrap();
        let mut app = Ja1Attachment::new(owner).unwrap();
        app.launch_host_at(
            &host::executable(),
            "fix3-first-save".into(),
            SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
        )
        .unwrap();
        let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
        let proxy = app.host.as_mut().unwrap().drop_http_reply(command, false);
        assert!(
            app.apply(Action::FirstSave(temp.path("first.kinewright")))
                .is_err()
        );
        assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
        app.apply(Action::Retry)
            .unwrap_or_else(|error| panic!("{command}: {error}"));
        assert!(!app.read_only(), "{command}: {}", app.message);
        assert_continuity_owner(&core, &expected, "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER");
        assert!(!app.retention_lost);
        assert!(app.close());
        drop(proxy);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_lost_initial_attach_reply_keeps_owned_host_and_retries() {
    for dirty in [false, true] {
        let ((_temp, mut app, _path), proxy) =
            host::transport_tests::drop_launch_reply("attach", || s2h_fix3_app(dirty));
        assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
        assert!(app.read_only());
        assert!(
            !app.retention_lost,
            "an initial lost read reply must retain the live host"
        );
        let child = app.host.as_ref().unwrap().child_id();
        let actor = app.owner.core().actor_identity();
        let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
        app.apply(Action::Retry).unwrap();
        if dirty {
            assert!(app.read_only());
            app.apply(Action::Save).unwrap();
        }
        assert!(
            !app.read_only(),
            "Attach Retry must recover in context: {}",
            app.message
        );
        assert_eq!(app.host.as_ref().unwrap().child_id(), child);
        assert_eq!(app.owner.core().actor_identity(), actor);
        assert_continuity_owner(
            app.owner.core(),
            &expected,
            "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
        );
        assert!(app.close());
        drop(proxy);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_lost_initial_manual_grant_keeps_original_request_for_retry() {
    use kinewright_agent::writer_host::SessionRoots;
    let temp = temp();
    let core = Core::for_test(doc()).unwrap();
    let mut owner = kinewright_project::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        StorageLimits::default(),
    )
    .unwrap();
    owner
        .first_save(
            &temp.path("initial-grant.kinewright"),
            StorageLimits::default(),
        )
        .unwrap();
    let expected = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let mut app = Ja1Attachment::new(owner).unwrap();
    let (launched, proxy) = host::transport_tests::drop_launch_reply("acquire_manual", || {
        app.launch_host_at(
            &host::executable(),
            "fix3-initial-grant".into(),
            SessionRoots {
                read: vec![temp.root().into()],
                write: vec![temp.root().into()],
            },
        )
    });
    assert!(launched.is_err());
    assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
    assert!(
        app.host.as_ref().unwrap().unknown_operation,
        "initial manual grant loss must be pending"
    );
    assert!(app.read_only());
    assert!(!app.retention_lost);
    let child = app.host.as_ref().unwrap().child_id();
    app.apply(Action::Retry).unwrap();
    assert!(
        !app.read_only(),
        "initial lease Retry must complete: {}",
        app.message
    );
    assert_eq!(app.host.as_ref().unwrap().child_id(), child);
    assert_continuity_owner(&core, &expected, "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER");
    assert!(app.close());
    drop(proxy);
}

#[cfg(target_os = "linux")]
#[test]
fn s2h_foreground_identity_refusal_cannot_thaw_unknown_operation() {
    use kinewright_agent::writer_host::SessionRoots;
    let (_temp, mut app, _path) = s2h_fix3_app(false);
    let actor = app.owner.core().actor_identity();
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let proxy = app.host.as_mut().unwrap().drop_http_reply("cancel", false);
    assert!(app.apply(Action::Cancel).is_err());
    assert!(proxy.dropped.load(std::sync::atomic::Ordering::Acquire));
    let original = app.host.as_ref().unwrap().client.clone();
    let roots = original.bootstrap().roots;
    app.host.as_mut().unwrap().client = original.with_roots(SessionRoots {
        read: roots.read,
        write: vec![],
    });
    assert!(app.apply(Action::Retry).is_err());
    assert!(
        app.host.as_ref().unwrap().unknown_operation,
        "identity refusal cannot resolve the original operation"
    );
    assert_eq!(
        app.owner.core().attachment_state(),
        Ok(AttachmentState::Frozen)
    );
    assert_continuity_owner(
        app.owner.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    app.host.as_mut().unwrap().client = original;
    app.apply(Action::Retry).unwrap();
    assert!(
        !app.read_only(),
        "exact original result must resolve the retained cut: {}",
        app.message
    );
    assert_eq!(app.owner.core().actor_identity(), actor);
    assert_continuity_owner(
        app.owner.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    assert!(app.close());
    drop(proxy);
}

include!("ja1_hooks_tests.rs");

#[cfg(target_os = "linux")]
#[allow(
    clippy::too_many_lines,
    reason = "a persisted H1 retained history drives both real Studio modes"
)]
fn te13_fix1_retained_app(
    hosted: bool,
    completion: bool,
) -> (TempDirectory, Ja1Attachment, BranchId, serde_json::Value) {
    te13_fix2_retained_app(hosted, completion, false)
}
#[cfg(target_os = "linux")]
#[allow(
    clippy::too_many_lines,
    reason = "independent retained tasks exercise real standalone and hosted Studio"
)]
fn te13_fix2_retained_app(
    hosted: bool,
    completion: bool,
    bad_history: bool,
) -> (TempDirectory, Ja1Attachment, BranchId, serde_json::Value) {
    te13_fix3_retained_app(
        hosted,
        completion,
        if bad_history { "bad" } else { "plain" },
    )
}
#[cfg(target_os = "linux")]
#[allow(
    clippy::too_many_lines,
    reason = "persisted task states drive both real Studio modes"
)]
fn te13_fix3_retained_app(
    hosted: bool,
    completion: bool,
    scenario: &str,
) -> (TempDirectory, Ja1Attachment, BranchId, serde_json::Value) {
    use kinewright_agent::orchestration::{machine, orchestration_records::*};
    use kinewright_project::{
        orchestration_commit::{CommandDecision, ValidatedRunUpdate, commit_orchestration},
        receipts::CommandId,
    };
    let temp = temp();
    let path = temp.path("retained.kinewright");
    let core = Core::for_test(doc()).unwrap();
    let mut owner = Ja1EditingSession::new(temp.root(), &core, StorageLimits::default()).unwrap();
    owner.first_save(&path, StorageLimits::default()).unwrap();
    let mut candidate = owner
        .fork_durable_branch(
            "candidate",
            kinewright_project::editing_session::DurableBranchRole::RunCandidate,
        )
        .unwrap();
    let candidate_base_ref = owner.persist_durable_branch(&mut candidate).unwrap();
    let base = owner.candidate_binding(candidate.branch_id()).unwrap();
    let mut source = owner
        .fork_registered_from_candidate(&base, "retained task")
        .unwrap();
    edit(source.core(), false);
    edit(source.core(), true);
    source.core().request(Command::Undo).unwrap();
    let expected = serde_json::to_value(source.core().export_history().unwrap()).unwrap();
    let base_ref = owner.persist_durable_branch(&mut source).unwrap();
    let source = owner.candidate_binding(source.branch_id()).unwrap();
    assert_eq!(
        owner
            .store()
            .unwrap()
            .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(&source.checkpoint)
            .unwrap()
            .role,
        kinewright_project::operation_history::Role::Task,
        "RETAINED_SOURCE_IS_A_NATIVE_TASK"
    );
    let mut other_base_ref = None;
    let bad_source = if matches!(scenario, "bad" | "shared-bad" | "two") {
        let mut bad_source = owner
            .fork_registered_from_candidate(&base, "unreadable task")
            .unwrap();
        edit(bad_source.core(), true);
        other_base_ref = Some(owner.persist_durable_branch(&mut bad_source).unwrap());
        Some(if scenario == "shared-bad" {
            source.clone()
        } else {
            owner.candidate_binding(bad_source.branch_id()).unwrap()
        })
    } else {
        None
    };
    let evidence = owner
        .admit_host_grant(b"retained fixture evidence")
        .unwrap();
    let (issuer, grant_ref) = owner
        .issue_metadata_authority("retained-fixture", None, b"retained fixture authority")
        .unwrap();
    let brief = TaskBrief {
        plan: evidence.clone(),
        script: evidence.clone(),
        assignment: evidence,
        inputs: owner.current_inputs_ref().clone(),
        role: Role::Director,
        provider: ProviderSelectionRecord {
            connector: "scripted".into(),
            model: "fixture".into(),
            options: vec![],
        },
        scope: kinewright_agent::orchestration::policy::director_scope(&doc(), base.clone())
            .unwrap(),
    };
    let mut envelope = OrchestrationEnvelope {
        id: CommandId {
            issuer,
            sequence: 1,
        },
        digest: serde_json::from_value(serde_json::json!("0".repeat(64))).unwrap(),
        project: owner.project_id().unwrap(),
        expected_generation: owner.metadata_generation().unwrap(),
        authority: AuthorityBinding {
            grant_ref,
            owner_epoch: owner.store().unwrap().owner_epoch(),
            endpoint: None,
            attempt: None,
        },
        command: OrchestrationCommand::StartRun(Box::new(StartRun { director: brief })),
    };
    envelope.digest = envelope.computed_digest().unwrap();
    let initial = machine::prepare(
        None,
        &envelope.project,
        envelope.expected_generation,
        &envelope,
        None,
    )
    .unwrap();
    let mut state = initial.projection().clone();
    let task = state.tasks[0].id.clone();
    let finish = FinishTask {
        task: task.clone(),
        expected_revision: TimelineRevision(0),
    };
    let attempt: AttemptId = serde_json::from_value(serde_json::json!("a".repeat(32))).unwrap();
    state.tasks[0].progress.completion = completion.then(|| {
        Box::new(CompletionIntent {
            id: envelope.id.clone(),
            digest: task_command_digest(&OrchestrationCommand::FinishTask(finish.clone())).unwrap(),
            attempt: attempt.clone(),
            request: finish,
        })
    });
    let history = TaskHistoryRecord {
        edit_coverage: kinewright_project::edit_audit::KeptEditCoverage::default(),
        project: envelope.project.clone(),
        run: state.run.clone(),
        task,
        attempt,
        base,
        source: source.clone(),
        base_ref,
        candidate_base_ref,
        frozen: !matches!(scenario, "plain" | "bad" | "shared-bad" | "two"),
        merge_envelope: None,
        merge_authority: None,
        frozen_result: None,
    };
    let reference = owner
        .admit_scheduler_record(OrchestrationRecord {
            retention: kinewright_project::orchestration_retention::Retention::Complete,
            version: 1,
            payload: OrchestrationPayload::TaskHistory(Box::new(history.clone())),
        })
        .unwrap()
        .reference;
    state.tasks[0].progress.decisions.push(reference);
    if let Some(bad_source) = bad_source {
        let mut bad = state.tasks[0].clone();
        bad.id = TaskId(kinewright_project::bundle_records::SessionId::fresh().unwrap());
        bad.parent = Some(state.tasks[0].id.clone());
        bad.brief.role = Role::Editor;
        bad.progress = TaskProgress::default();
        let mut mismatched = history.clone();
        // A real admitted record with the wrong task scope; its source remains
        // a distinct branch so only that task's action must be refused.
        mismatched.source = bad_source;
        if scenario == "two" {
            mismatched.task = bad.id.clone();
            mismatched.base_ref = other_base_ref.unwrap();
        }
        let reference = owner
            .admit_scheduler_record(OrchestrationRecord {
                retention: kinewright_project::orchestration_retention::Retention::Complete,
                version: 1,
                payload: OrchestrationPayload::TaskHistory(Box::new(mismatched)),
            })
            .unwrap()
            .reference;
        bad.progress.decisions.push(reference);
        state.tasks.push(bad);
    }
    if matches!(scenario, "root" | "observed" | "completed-parent" | "live") {
        let result = TaskResult {
            outcome: AttemptOutcome::Completed,
            base: Some(history.base.clone()),
            head: Some(source.clone()),
            delta_ref: None,
            artifacts: vec![],
            evidence: vec![],
            usage_ref: history.base_ref.clone(),
            explanation: history.base_ref.clone(),
        };
        let result_ref = owner
            .admit_scheduler_record(OrchestrationRecord {
                retention: kinewright_project::orchestration_retention::Retention::Complete,
                version: 1,
                payload: OrchestrationPayload::Result(Box::new(result)),
            })
            .unwrap()
            .reference;
        state.results.push(result_ref.clone());
        state.tasks[0].state = TaskState::Terminal(result_ref.clone());
        if scenario != "root" {
            let mut parent = state.tasks[0].clone();
            parent.id = TaskId(kinewright_project::bundle_records::SessionId::fresh().unwrap());
            parent.progress = TaskProgress::default();
            parent.state = if scenario == "completed-parent" {
                TaskState::Terminal(result_ref.clone())
            } else {
                TaskState::Queued
            };
            state.tasks[0].parent = Some(parent.id.clone());
            state.tasks[0].brief.role = Role::Editor;
            state.deliveries.push(DeliveryRecord {
                id: DeliveryId(kinewright_project::bundle_records::SessionId::fresh().unwrap()),
                task: state.tasks[0].id.clone(),
                result: result_ref,
                generation: 1,
                wake: EffectId(kinewright_project::bundle_records::SessionId::fresh().unwrap()),
                message: StableMessageId(
                    kinewright_project::bundle_records::SessionId::fresh().unwrap(),
                ),
                state: DeliveryState::Observed(state.run.clone()),
            });
            state.tasks.insert(0, parent);
        }
    }
    state.phase = RunPhase::Finished;
    state.outcome = RunOutcome::Cancelled(OutcomeDetail {
        code: "stopped_by_person".into(),
        detail_ref: None,
    });
    if scenario == "completed-parent" {
        state.outcome = RunOutcome::Ready;
    }
    if scenario == "live" {
        state.outcome = RunOutcome::Pending;
        state.phase = RunPhase::Reviewing;
    }
    state.effects.clear();
    let mut segment = initial.segment().clone();
    segment.events.last_mut().unwrap().projection = state.clone();
    let update = ValidatedRunUpdate::new(
        &envelope.project,
        envelope.expected_generation,
        &envelope,
        state,
        segment,
        CommandDecision::Applied,
    )
    .unwrap();
    commit_orchestration(&mut owner, update, None).unwrap();
    // Reopen removes runtime-only registrations; the retained task records remain.
    drop(owner);
    let mut app = Ja1Attachment::open(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    if hosted {
        use kinewright_agent::writer_host::{
            HostCommand, ProtocolFixture, ProtocolFixtureMode, RecoveryPhase, SessionRoots,
        };
        let roots = SessionRoots {
            read: vec![temp.root().into()],
            write: vec![temp.root().into()],
        };
        if scenario == "live" {
            let fixture = ProtocolFixture::new(temp.root(), ProtocolFixtureMode::Dormant);
            let writer = app
                .launch_protocol_fixture(roots, temp.path("settings"), &fixture)
                .unwrap();
            app.fixture_host = Some(writer);
            // Completed is emitted after recover_on_open finishes its MachineClaim
            // and RecoveryExit publishes the settled startup status.
            assert!(
                fixture.wait_recovery(RecoveryPhase::Completed, std::time::Duration::from_secs(5))
            );
            let reply = app
                .host
                .as_ref()
                .unwrap()
                .client
                .request(HostCommand::Status)
                .unwrap();
            app.accept_host_reply(reply).unwrap();
            app.start_host_manual().unwrap();
        } else {
            app.launch_host_at(&host::executable(), "te13-fix1-app".into(), roots)
                .unwrap();
        }
    }
    (temp, app, source.branch, expected)
}

#[cfg(target_os = "linux")]
fn te13_fix1_studio_recovery(hosted: bool, completion: bool) {
    let (_temp, mut app, branch, expected) = te13_fix1_retained_app(hosted, completion);
    let label = format!("Save current edit, then open {}", branch.as_str());
    let text = rendered(&app);
    assert!(
        text.contains("work is kept on working branch") && text.contains(&label),
        "TE13_FIX1_STUDIO_DISCLOSURE {hosted}: {text}"
    );
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    let manual = app.owner.core().snapshot_identity().unwrap();
    let path = app.project_path().unwrap();
    let manual_branch = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .manual_checkpoint()
    .unwrap()
    .branch_id
    .clone();
    let action = click_control(&app, &label);
    assert!(
        matches!(action, Action::PreviewRecovery(_)),
        "TE13_FIX1_STUDIO_REAL_BUTTON"
    );
    app.apply(action).unwrap();
    let action = click_control(&app, "Save current work, then open recovery point");
    app.apply(action).unwrap();
    assert_recovered_task_owner(app.owner.core(), expected, "TE13_FIX1_STUDIO_TASK_EXACT");
    assert!(
        app.message.contains("open") || app.message.contains("Opened"),
        "TE13_FIX1_STUDIO_CONFIRMATION {}",
        app.message
    );
    assert!(
        rendered(&app).contains("work was opened for review on working branch"),
        "TE13_FIX1_STUDIO_OPEN_DISCLOSURE hosted={hosted} completion={completion} {:?}: {}",
        app.owner.retained_task_discovery(),
        rendered(&app)
    );
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: true,
    }))
    .unwrap();
    app.settle_manual_for_test();
    app.apply(Action::Save).unwrap();
    assert!(!app.read_only(), "TE13_FIX1_STUDIO_CONTINUES_EDITING");
    assert!(app.close());
    drop(app);
    let bundle = LoadedBundle::read(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    assert!(
        bundle.branches_probe().contains_key(&manual_branch),
        "TE13_FIX1_STUDIO_PERSON_BRANCH"
    );
    let saved = bundle.branch_history(&manual_branch).unwrap();
    assert_eq!(
        saved.identity().unwrap(),
        manual,
        "TE13_FIX1_STUDIO_PERSON_HISTORY"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn te13_fix1_standalone_studio_opens_retained_task_work() {
    for completion in [true, false] {
        te13_fix1_studio_recovery(false, completion);
    }
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix1_host_studio_opens_retained_task_work() {
    for completion in [true, false] {
        te13_fix1_studio_recovery(true, completion);
    }
}

#[cfg(target_os = "linux")]
fn te13_fix2_bad_history_studio(hosted: bool) {
    let (_temp, mut app, branch, expected) = te13_fix2_retained_app(hosted, true, true);
    let text = rendered(&app);
    let label = format!("Save current edit, then open {}", branch.as_str());
    assert!(
        text.contains("could not be inspected"),
        "TE13_FIX2_STUDIO_INSPECTION_FAILURE {hosted}: {text}"
    );
    assert!(
        text.contains("work is kept on working branch") && text.lines().any(|line| line == label),
        "TE13_FIX2_HEALTHY_TASK_VISIBLE {hosted}: {text}"
    );
    let failures = if let Some(host) = &app.host {
        &host.status.retained_task_failures
    } else {
        &app.retained_task_failures
    };
    assert_eq!(failures.len(), 1, "TE13_FIX2_FAILURE_ISOLATED");
    let failed_branch = failures[0].branch.clone().unwrap();
    if let Some(host) = &app.host {
        let run = failures[0].run.clone().unwrap();
        let observed = host
            .client
            .request(kinewright_agent::writer_host::HostCommand::ObserveRun {
                run,
                after_sequence: 0,
            })
            .unwrap();
        assert!(
            observed.error.is_none() && observed.run_view.is_some(),
            "TE13_FIX2_BAD_HISTORY_RUN_READABLE {observed:?}"
        );
    }
    assert!(
        !text.contains(&format!(
            "Save current edit, then open {}",
            failed_branch.as_str()
        )),
        "TE13_FIX2_BAD_TASK_NO_BUTTON"
    );
    let before = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    assert!(
        app.apply(Action::PreviewRecovery(RecoverySelection::WorkingBranch(
            failed_branch.clone()
        )))
        .is_err(),
        "TE13_FIX2_BAD_SELECTION_REFUSED"
    );
    assert!(
        app.apply(Action::PreviewRetirement(failed_branch)).is_err(),
        "TE13_FIX2_BAD_REMOVAL_REFUSED"
    );
    assert_eq!(
        serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap(),
        before
    );
    let action = click_control(&app, &label);
    app.apply(action)
        .unwrap_or_else(|error| panic!("TE13_FIX2_HEALTHY_TASK_RECOVERY {error}"));
    let action = click_control(&app, "Save current work, then open recovery point");
    app.apply(action).unwrap();
    assert_recovered_task_owner(
        app.owner.core(),
        expected,
        "TE13_FIX2_HEALTHY_TASK_RECOVERED",
    );
    assert!(app.close());
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_standalone_studio_isolates_bad_history() {
    te13_fix2_bad_history_studio(false);
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_host_studio_isolates_bad_history() {
    te13_fix2_bad_history_studio(true);
}

#[cfg(target_os = "linux")]
fn te13_fix2_reviewed_studio(hosted: bool) {
    let (_temp, mut app, branch, _) = te13_fix1_retained_app(hosted, true);
    let label = format!("Save current edit, then open {}", branch.as_str());
    assert!(
        rendered(&app).contains(&label),
        "TE13_FIX2_UNREVIEWED_OFFER"
    );
    let action = click_control(&app, &label);
    app.apply(action).unwrap();
    let action = click_control(&app, "Save current work, then open recovery point");
    app.apply(action).unwrap();
    app.send_manual(Command::Do(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }))
    .unwrap();
    app.settle_manual_for_test();
    app.apply(Action::Save).unwrap();
    let expected = serde_json::to_value(app.owner.core().export_history().unwrap()).unwrap();
    let path = app.project_path().unwrap();
    let text = rendered(&app);
    assert!(
        text.contains("work was opened for review") && !text.contains(&label),
        "TE13_FIX2_REVIEWED_NO_REOFFER {hosted}: {text}"
    );
    assert!(app.close());
    drop(app);
    let app = Ja1Attachment::open(
        &path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    assert_continuity_owner(
        app.owner.core(),
        &expected,
        "CONTINUITY_PRESERVES_THE_COMPLETE_OWNER",
    );
    let text = rendered(&app);
    assert!(
        text.contains("work was opened for review") && !text.contains(&label),
        "TE13_FIX2_REVIEW_LINK_REOPEN {text}"
    );
    drop(app);
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_standalone_studio_keeps_review_provenance() {
    te13_fix2_reviewed_studio(false);
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_host_studio_keeps_review_provenance() {
    te13_fix2_reviewed_studio(true);
}

#[cfg(target_os = "linux")]
fn te13_fix2_removed_studio(hosted: bool) {
    let (_temp, mut app, branch, _) = te13_fix1_retained_app(hosted, false);
    let label = format!("Save current edit, then open {}", branch.as_str());
    assert!(rendered(&app).contains(&label));
    let action = click_control(
        &app,
        &format!("Remove this working branch {}", branch.as_str()),
    );
    app.apply(action).unwrap();
    let action = click_control(&app, "Confirm working branch loss");
    app.apply(action).unwrap();
    let text = rendered(&app);
    assert!(
        !text.contains(branch.as_str()),
        "TE13_FIX2_REMOVED_BRANCH_NO_DISCLOSURE {hosted}: {text}"
    );
    assert!(app.close());
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_standalone_studio_hides_removed_task_branch() {
    te13_fix2_removed_studio(false);
}
#[cfg(target_os = "linux")]
#[test]
fn te13_fix2_host_studio_hides_removed_task_branch() {
    te13_fix2_removed_studio(true);
}

include!("ja1_te13_fix3_tests.rs");

/// JA-1 S6 C3 fix 1 (GLM M1, Neon B1): a close inside the window before a
/// heartbeat reports the review detaches; the review finishes in the host.
#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn ja1_s6_c3_fix1_close_in_the_stale_status_window_detaches_a_running_review() {
    use kinewright_agent::writer_host::SessionRoots;
    use kinewright_core::{SolidColor, TimeCode};
    use kinewright_project::review_job::{ReviewControl, ReviewPhase};

    let (root, mut app) = named();
    let clip = Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(12),
        color: SolidColor {
            r: 36,
            g: 56,
            b: 92,
        },
    };
    assert!(matches!(
        app.owner.core().request(Command::Do(clip)).unwrap(),
        Event::DocumentChanged { .. }
    ));
    app.apply(Action::Save).unwrap();
    let project = app.owner.project_id().unwrap();
    let key = crate::studio::tests::publish(app.owner.review_source_bundle_mut(&project).unwrap());
    app.launch_host(
        "s6c3-fix1-close".into(),
        SessionRoots {
            read: vec![root.root().into()],
            write: vec![root.root().into()],
        },
    )
    .unwrap();
    let path = app.project_path().expect("S6C3F_SAVED_PROJECT");
    let review = |app: &mut Ja1Attachment, control| {
        app.studio_review(crate::studio_review::ReviewAction {
            control,
            version: None,
        })
    };
    let queued = review(&mut app, ReviewControl::QueueDefault(key));
    if let Err(error) = &queued {
        assert!(app.close(), "baseline child reaped");
        panic!("S6C3F_QUEUE: {error}");
    }
    // The queue reply's status lands at once, before any heartbeat.
    assert!(
        app.host.as_ref().unwrap().status.review_active,
        "S6C3F_QUEUE_STATUS_AT_ONCE"
    );
    let token = app
        .studio_review_ready
        .take()
        .and_then(|refresh| refresh.0)
        .expect("S6C3F_QUEUED_STATUS")
        .token;
    review(&mut app, ReviewControl::Resume(token)).unwrap();
    // The stale-status window: this view has not seen the review yet, so
    // close asks for Shutdown. The host refuses; close detaches at once.
    app.host.as_mut().unwrap().status.review_active = false;
    assert!(!app.request_close(), "S6C3F_FIRST_CLOSE_WAITS");
    assert!(
        app.host.as_ref().unwrap().detach_requested(),
        "S6C3F_REFUSED_SHUTDOWN_DETACHES"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app.close() {
        assert!(
            std::time::Instant::now() < deadline,
            "S6C3F_CLOSE_NEVER_DETACHED"
        );
        let _ = app.poll_host();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // The detached host encodes, finds no Reviewer and pauses, then exits.
    let pool = kinewright_project::operation_history::HistoryPool::new(
        kinewright_project::operation_history::PoolLimits::default(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let reopened = loop {
        match kinewright_project::editing_session::Ja1EditingSession::open(&path, &pool) {
            Ok(session) => break session,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => panic!("S6C3F_DETACHED_HOST_NEVER_EXITED: {error}"),
        }
    };
    let phase = reopened
        .review_bundle()
        .unwrap()
        .review_job()
        .unwrap()
        .map(|job| job.phase.clone());
    let Some(ReviewPhase::Paused { reason, .. }) = &phase else {
        panic!("S6C3F_THE_REVIEW_RAN_ON: {phase:?}");
    };
    assert!(
        reason.contains("No Reviewer is left"),
        "S6C3F_PAUSE_REASON: {reason}"
    );
}
