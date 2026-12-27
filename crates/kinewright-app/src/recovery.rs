//! Crash recovery for the operation spine.
//!
//! Journals live in persistent per-user state. Saved projects journal to a name derived from their
//! path (`<stem>-<fnv64>.journal`, stable across builds so a crashed project
//! finds its journal again), unsaved projects to `unsaved-N.journal`. Each
//! file is a versioned preamble, a complete initial `Document` JSON line
//! (whose header also records the owning project's path), then one
//! `JournalCommand` JSON line per accepted Core change. A trailing newline is
//! the commit marker for each line.
//!
//! Startup offers readable journals individually and groups unreadable files
//! for discard. Each journal carries its own project identity. A journal that
//! would collide with an undecided pending file allocates a suffixed name
//! instead: pending crash data is never truncated by a new session.
//!
//! Every committed command is flushed and synced before the recorder accepts
//! another event. A process crash can therefore lose one or more of the newest
//! commands accepted by Core but still waiting in the subscriber queue. Every
//! event already processed by the recorder is durable subject to the storage
//! device honoring `sync_data`.

use std::{
    fs::{self, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui;
use kinewright_core::{
    Document, Event, IncidentCode, IncidentObservation, IncidentSubject, JournalCommand,
    LabelIncident, PROJECT_FORMAT_VERSION, TimelineRevision,
};
#[cfg(test)]
use kinewright_project::canonical_project_identity;
#[cfg(not(test))]
use kinewright_project::default_recovery_directory;
use kinewright_project::legacy_io::{JournalIdentity, LockedJournal, journal_removal_contended};
use kinewright_project::operation_actor::{
    ActorIdentity, Core, JournalDrain, JournalEntry, JournalSubscription, PortableHistory,
};
use kinewright_project::{JOURNAL_MAGIC as MAGIC, RecoveryDirectoryRefusal, allocate_journal_path};
use serde::{Deserialize, Serialize};

use crate::theme::{self, type_size};

const CORE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const JOURNAL_RETRY_DELAY: Duration = Duration::from_millis(100);
const JOURNAL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static TEST_DRAIN_TIMEOUT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    static FAIL_NEXT_HEADER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn at_drain_timeout<T>(duration: Duration, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<Duration>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_DRAIN_TIMEOUT.set(self.0);
        }
    }
    let _reset = Reset(TEST_DRAIN_TIMEOUT.replace(Some(duration)));
    run()
}

#[cfg(test)]
thread_local! {
    static JA_DIRECTORY: std::cell::RefCell<Option<Result<PathBuf, RecoveryDirectoryRefusal>>> = const { std::cell::RefCell::new(None) };
}

/// Bind the real GUI recorder to the fixture's private directory, on this
/// constructor thread only. No shipping path reads this override.
#[cfg(test)]
pub(crate) fn with_ja_directory<T>(directory: PathBuf, run: impl FnOnce() -> T) -> T {
    with_directory_result(Ok(directory), run)
}

#[cfg(test)]
pub(crate) fn with_directory_result<T>(
    directory: Result<PathBuf, RecoveryDirectoryRefusal>,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            JA_DIRECTORY.with_borrow_mut(|p| *p = None);
        }
    }
    JA_DIRECTORY.with_borrow_mut(|p| {
        assert!(p.is_none());
        *p = Some(directory);
    });
    let _reset = Reset;
    run()
}

/// Use the same recovery root for the GUI recorder and Studio activation.
#[cfg(not(test))]
pub(crate) fn directory() -> Result<PathBuf, RecoveryDirectoryRefusal> {
    default_recovery_directory()
}

#[cfg(test)]
pub(crate) fn directory() -> Result<PathBuf, RecoveryDirectoryRefusal> {
    JA_DIRECTORY.with_borrow_mut(|slot| match slot {
        Some(Ok(path)) => Ok(path.clone()),
        Some(Err(_)) => slot.take().expect("an explicit refusal is set"),
        None => panic!(
            "recovery test rule: supply an explicit recovery directory in the test's temp root"
        ),
    })
}

/// Give each test session a private journal folder unless its fixture supplied one.
#[cfg(test)]
pub(crate) fn with_test_directory(start: impl FnOnce() -> Recovery) -> Recovery {
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    if JA_DIRECTORY.with_borrow(Option::is_some) {
        return start();
    }
    let root = TempDirectory::new_in(&workspace_target_dir(), "app-recovery");
    let mut recovery = with_ja_directory(root.path("recovery"), start);
    recovery.test_directory = Some(root);
    recovery
}

fn create_recovery_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let missing = directory
        .ancestors()
        .take_while(|path| !path.exists())
        .count();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)?;
    #[cfg(unix)]
    for parent in directory.ancestors().skip(1).take(missing) {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalHeader {
    #[serde(deserialize_with = "kinewright_core::deserialize_format_version")]
    #[serde(rename = "format_version")]
    _format_version: u32,
    /// The owning project's save path; the writer omits it for unsaved projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_path: Option<PathBuf>,
    initial_document: Arc<Document>,
    /// Preserve the undo and redo stacks at the same actor revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_history: Option<PortableHistory>,
}

#[cfg(all(test, target_os = "linux"))]
type AppendHook = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

struct JournalWriter {
    #[cfg(all(test, target_os = "linux"))]
    append_hook: Option<AppendHook>,
    authority: Option<kinewright_project::LockfileHandle>,
    _directory: kinewright_project::legacy_io::PinnedDirectory,
    file: LockedJournal,
    sync_each_record: bool,
    committed_offset: u64,
    needs_rewind: bool,
}

impl JournalWriter {
    #[cfg(test)]
    fn create(
        path: &Path,
        project_path: Option<&Path>,
        initial_document: &Document,
    ) -> Result<Self, String> {
        Self::create_with_sync(path, project_path, initial_document, true)
    }

    #[cfg(test)]
    fn create_with_sync(
        path: &Path,
        project_path: Option<&Path>,
        initial_document: &Document,
        sync_each_record: bool,
    ) -> Result<Self, String> {
        let authority = project_path
            .map(|project| {
                kinewright_project::lockfile::acquire_gui_project_lock(project)
                    .map(|owner| owner.handle)
            })
            .transpose()
            .map_err(|e| e.to_string())?;
        Self::create_owned(
            path,
            project_path,
            Arc::new(initial_document.clone()),
            None,
            sync_each_record,
            authority,
            None,
        )
    }

    fn create_owned(
        path: &Path,
        project_path: Option<&Path>,
        initial_document: Arc<Document>,
        initial_history: Option<PortableHistory>,
        sync_each_record: bool,
        authority: Option<kinewright_project::LockfileHandle>,
        directory: Option<kinewright_project::legacy_io::PinnedDirectory>,
    ) -> Result<Self, String> {
        if let Some(writer) = &authority {
            writer.verify().map_err(|e| e.to_string())?;
        }
        if project_path.is_some() && authority.is_none() {
            return Err("named journal requires writer authority".into());
        }
        let directory = if let Some(directory) = directory {
            directory
        } else {
            let parent = path.parent().unwrap_or(Path::new("."));
            create_recovery_directory(parent).map_err(|e| e.to_string())?;
            kinewright_project::legacy_io::PinnedDirectory::open(parent)
                .map_err(|e| e.to_string())?
        };
        let owned_path = directory
            .io_path()
            .join(path.file_name().ok_or("journal filename")?);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // LockFileEx would prevent read-only journal inspection on Windows.
        // Deny deletion while the recorder lives; named writes also hold the project lock.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 3);
        let mut file = LockedJournal::lock(options.open(&owned_path).map_err(|error| {
            format!(
                "could not create recovery journal {}: {error}",
                path.display()
            )
        })?)
        .map_err(|error| error.to_string())?;
        #[cfg(all(test, target_os = "linux"))]
        if FAIL_NEXT_HEADER.replace(false) {
            return Err("fixture successor journal header write failed".into());
        }
        // G5: new headers persist the absolute canonical identity, so the
        // takeover scan never has to guess which spelling a relative header
        // meant — legacy relative headers stay readable but never claim.
        let header = JournalHeader {
            _format_version: PROJECT_FORMAT_VERSION,
            // H5: a path with no identity writes no header path (never claims).
            project_path: authority
                .as_ref()
                .map(|writer| writer.resolved_identity().to_path_buf()),

            initial_document,
            initial_history,
        };
        let mut buffer = io::BufWriter::new(&mut *file);
        buffer.write_all(MAGIC).map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut buffer, &header)
            .map_err(|error| format!("could not serialize recovery snapshot: {error}"))?;
        buffer
            .write_all(b"\n")
            .and_then(|()| buffer.flush())
            .map_err(|error| format!("could not initialize recovery journal: {error}"))?;
        drop(buffer);
        drop(header);
        file.sync_all()
            .map_err(|error| format!("could not sync recovery journal: {error}"))?;
        #[cfg(unix)]
        fs::File::open(directory.io_path())
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("could not sync recovery directory: {error}"))?;
        let committed_offset = file.stream_position().map_err(|error| error.to_string())?;
        Ok(Self {
            #[cfg(all(test, target_os = "linux"))]
            append_hook: None,
            authority,
            _directory: directory,
            file,
            sync_each_record,
            committed_offset,
            needs_rewind: false,
        })
    }

    #[cfg(test)]
    fn append(&mut self, command: &JournalCommand) -> Result<(), String> {
        let encoded = serde_json::to_vec(command)
            .map_err(|error| format!("could not serialize recovery command: {error}"))?;
        self.append_encoded(&encoded)
    }

    fn append_encoded(&mut self, encoded: &[u8]) -> Result<(), String> {
        if let Some(writer) = &self.authority {
            writer.verify().map_err(|e| e.to_string())?;
        }
        if self.needs_rewind {
            self.file
                .set_len(self.committed_offset)
                .and_then(|()| self.file.seek(SeekFrom::Start(self.committed_offset)))
                .map_err(|error| format!("could not rewind the failed recovery record: {error}"))?;
        }
        // An error can leave part or all of this record in the file, including
        // its newline. Rewind to the last synced boundary before retrying it.
        self.needs_rewind = true;
        self.file
            .write_all(encoded)
            .and_then(|()| self.file.write_all(b"\n"))
            .and_then(|()| self.file.flush())
            .and_then(|()| {
                #[cfg(all(test, target_os = "linux"))]
                if let Some(hook) = &self.append_hook {
                    hook()?;
                }
                if self.sync_each_record {
                    self.file.sync_data()
                } else {
                    Ok(())
                }
            })
            .map_err(|error| format!("could not persist recovery command: {error}"))?;
        self.committed_offset += encoded.len() as u64 + 1;
        self.needs_rewind = false;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Damage {
    offset: usize,
    ignored_bytes: usize,
    reason: String,
}

#[derive(Debug)]
struct ParsedCommand {
    command: JournalCommand,
    start: usize,
    #[cfg(test)]
    end: usize,
}

#[derive(Debug)]
struct ParsedJournal {
    project_path: Option<PathBuf>,
    initial_document: Arc<Document>,
    initial_history: Option<PortableHistory>,

    commands: Vec<ParsedCommand>,
    #[cfg(test)]
    header_end: usize,
    damage: Option<Damage>,
    byte_len: usize,
}

#[derive(Debug, Clone)]
struct RecoveryReport {
    project_path: Option<PathBuf>,
    document: Document,

    recovered_commands: usize,
    damage: Option<Damage>,
}

#[allow(clippy::large_enum_variant)]
enum Inspection {
    Missing,
    Recoverable(RecoveryReport),
    Unusable,
    Unchecked(String),
}

fn parse_journal(bytes: &[u8]) -> Result<ParsedJournal, Damage> {
    if !bytes.starts_with(MAGIC) {
        let reason = if MAGIC.starts_with(bytes) {
            "the journal preamble was truncated"
        } else {
            "the journal preamble or format version is invalid"
        };
        return Err(Damage {
            offset: 0,
            ignored_bytes: bytes.len(),
            reason: reason.to_owned(),
        });
    }

    let Some((header_line, header_end)) = complete_line(bytes, MAGIC.len()) else {
        return Err(Damage {
            offset: MAGIC.len(),
            ignored_bytes: bytes.len().saturating_sub(MAGIC.len()),
            reason: "the initial document snapshot was truncated".to_owned(),
        });
    };
    let header: JournalHeader = serde_json::from_slice(header_line).map_err(|error| Damage {
        offset: MAGIC.len(),
        ignored_bytes: bytes.len().saturating_sub(MAGIC.len()),
        reason: format!("the journal header could not be read: {error}"),
    })?;
    if let Err(error) = header.initial_document.validate() {
        return Err(Damage {
            offset: MAGIC.len(),
            ignored_bytes: bytes.len().saturating_sub(MAGIC.len()),
            reason: format!("the initial document snapshot is invalid: {error}"),
        });
    }

    let mut commands = Vec::new();
    let mut cursor = header_end;
    let mut damage = None;
    while cursor < bytes.len() {
        let start = cursor;
        let Some((line, end)) = complete_line(bytes, start) else {
            damage = Some(Damage {
                offset: start,
                ignored_bytes: bytes.len() - start,
                reason: "the last recovery command was truncated before its commit marker"
                    .to_owned(),
            });
            break;
        };
        match serde_json::from_slice::<JournalCommand>(line) {
            Ok(command) => commands.push(ParsedCommand {
                command,
                start,
                #[cfg(test)]
                end,
            }),
            Err(error) => {
                damage = Some(Damage {
                    offset: start,
                    ignored_bytes: bytes.len() - start,
                    reason: format!("a recovery command is corrupt: {error}"),
                });
                break;
            }
        }
        cursor = end;
    }

    Ok(ParsedJournal {
        project_path: header.project_path,
        initial_document: header.initial_document,
        initial_history: header.initial_history,

        commands,
        #[cfg(test)]
        header_end,
        damage,
        byte_len: bytes.len(),
    })
}

fn complete_line(bytes: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let relative_end = bytes.get(start..)?.iter().position(|byte| *byte == b'\n')?;
    let line_end = start + relative_end;
    Some((&bytes[start..line_end], line_end + 1))
}

fn inspect_bytes(bytes: &[u8]) -> Inspection {
    let Ok(parsed) = parse_journal(bytes) else {
        return Inspection::Unusable;
    };
    replay(parsed)
}

#[cfg(test)]
fn inspect_path(path: &Path) -> Inspection {
    match fs::read(path) {
        Ok(bytes) => inspect_bytes(&bytes),
        Err(error) => inspect_read_error(&error),
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn recovered_document_at(path: &Path) -> Document {
    let Inspection::Recoverable(report) = inspect_path(path) else {
        panic!("expected a readable recovery journal at {}", path.display());
    };
    assert!(report.damage.is_none());
    report.document
}

fn inspect_read_error(error: &io::Error) -> Inspection {
    if error.kind() == io::ErrorKind::NotFound {
        Inspection::Missing
    } else {
        Inspection::Unchecked(bounded_recovery_text(
            &format!("Couldn't read the recovery file: {error}"),
            160,
        ))
    }
}

#[cfg(test)]
thread_local! {
    static REFUSE_NEXT_REPLAY_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn replay(parsed: ParsedJournal) -> Inspection {
    use kinewright_project::operation_history::{HistoryPool, PoolLimits};

    let limits = PoolLimits::default();
    #[cfg(test)]
    let limits = if REFUSE_NEXT_REPLAY_SPAWN.replace(false) {
        PoolLimits {
            retained: [0; 3],
            ..limits
        }
    } else {
        limits
    };
    let pool = HistoryPool::new(limits);
    let mut document = parsed.initial_document;
    let core = match replay_core(&pool, &document, parsed.initial_history) {
        Ok(core) => core,
        Err(error) => {
            return Inspection::Unchecked(bounded_recovery_text(
                &format!("Couldn't start replaying the recovery file: {error}"),
                160,
            ));
        }
    };
    let project_path = parsed.project_path;
    let mut recovered_commands = 0;
    let mut damage = parsed.damage;
    for record in parsed.commands {
        let expected = record.command.clone();
        let event = match core.request(record.command.into()) {
            Ok(event) => event,
            Err(error) => {
                damage = Some(Damage {
                    offset: record.start,
                    ignored_bytes: parsed.byte_len - record.start,
                    reason: format!("Core stopped during recovery replay: {error}"),
                });
                break;
            }
        };
        match event {
            Event::DocumentChanged {
                doc,
                journal_command: Some(actual),
                ..
            } if actual == expected => {
                document = doc;
                recovered_commands += 1;
            }
            Event::OpRejected { error, .. } => {
                damage = Some(Damage {
                    offset: record.start,
                    ignored_bytes: parsed.byte_len - record.start,
                    reason: format!("a journaled operation was rejected during replay: {error}"),
                });
                break;
            }
            Event::BatchRejected { error, .. } => {
                damage = Some(Damage {
                    offset: record.start,
                    ignored_bytes: parsed.byte_len - record.start,
                    reason: format!("a journaled edit plan was rejected during replay: {error}"),
                });
                break;
            }
            _ => {
                damage = Some(Damage {
                    offset: record.start,
                    ignored_bytes: parsed.byte_len - record.start,
                    reason: "Core returned an unexpected event during recovery replay".to_owned(),
                });
                break;
            }
        }
    }
    drop(core);
    Inspection::Recoverable(RecoveryReport {
        project_path,
        document: Arc::unwrap_or_clone(document),

        recovered_commands,
        damage,
    })
}

fn replay_core(
    pool: &kinewright_project::operation_history::HistoryPool,
    document: &Arc<Document>,
    history: Option<PortableHistory>,
) -> Result<Core, kinewright_project::operation_actor::Error> {
    if let Some(history) = history {
        let branch = history.branch.clone();
        let revision = history.revision;
        let snapshot = history.validate(pool)?;
        if snapshot.document() != document.as_ref() {
            return Err(kinewright_project::operation_actor::Error::System(
                "recovery history does not match the checkpoint document".into(),
            ));
        }
        return Core::open(snapshot, branch, revision);
    }
    let origin = kinewright_project::operation_history::CreationOrigin {
        branch: kinewright_project::bundle_records::BranchId::fresh().expect("OS randomness"),
        batch: kinewright_project::bundle_records::BatchId::fresh().expect("OS randomness"),
    };
    Core::spawn(
        pool,
        kinewright_project::operation_history::Role::Ordinary,
        origin,
        Arc::clone(document),
    )
}

enum RecorderControl {
    #[cfg(all(test, target_os = "linux"))]
    AppendHook(AppendHook, Sender<()>),
    RetireCovered,
}

enum ControlOutcome {
    #[cfg(all(test, target_os = "linux"))]
    KeepWriting,
    Disconnect,
    Retire,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum RecorderPhase {
    Recording,
    Finishing,
    Stopped,
}

struct Recorder {
    identity: JournalIdentity,
    path: PathBuf,
    authority: Option<kinewright_project::LockfileHandle>,
    actor: ActorIdentity,
    subscription: JournalSubscription,
    control: Sender<RecorderControl>,
    finished: Receiver<()>,
    phase: RecorderPhase,
    write_error: Arc<Mutex<Option<String>>>,
}

impl Recorder {
    #[cfg(test)]
    fn start(
        core: &Core,
        path: &Path,
        project_path: Option<&Path>,
        runtime_error: Arc<Mutex<Option<String>>>,
    ) -> Result<Self, String> {
        let authority = project_path
            .map(|project| {
                kinewright_project::lockfile::acquire_gui_project_lock(project)
                    .map(|owner| owner.handle)
            })
            .transpose()
            .map_err(|e| e.to_string())?;
        Self::start_owned(core, path, project_path, runtime_error, authority, None)
    }

    fn start_owned(
        core: &Core,
        path: &Path,
        project_path: Option<&Path>,
        runtime_error: Arc<Mutex<Option<String>>>,
        authority: Option<kinewright_project::LockfileHandle>,
        directory: Option<kinewright_project::legacy_io::PinnedDirectory>,
    ) -> Result<Self, String> {
        let (baseline, subscription, entries) = core
            .subscribe_journal(CORE_RESPONSE_TIMEOUT)
            .map_err(|error| format!("could not subscribe recovery recorder to Core: {error}"))?;
        let io_path = path.to_path_buf();
        let project_path = project_path.map(Path::to_path_buf);
        let write_authority = authority.clone();
        #[cfg(all(test, target_os = "linux"))]
        let fail_header = FAIL_NEXT_HEADER.replace(false);
        let (control, controls) = unbounded();
        let write_error = Arc::clone(&runtime_error);
        let (finished, completion) = crossbeam_channel::bounded(1);
        let (registered, ready) = crossbeam_channel::bounded(1);
        thread::Builder::new()
            .name("kinewright-recovery".to_owned())
            .spawn(move || {
                #[cfg(all(test, target_os = "linux"))]
                FAIL_NEXT_HEADER.set(fail_header);
                let writer = (|| -> Result<_, String> {
                    let initial_history = baseline
                        .history
                        .map(kinewright_project::operation_actor::CapturedHistory::into_portable)
                        .transpose()
                        .map_err(|error| format!("could not encode recovery history: {error}"))?;
                    let writer = JournalWriter::create_owned(
                        &io_path,
                        project_path.as_deref(),
                        baseline.document,
                        initial_history,
                        true,
                        write_authority,
                        directory,
                    )?;
                    let identity = writer.file.identity().map_err(|error| error.to_string())?;
                    Ok((writer, identity))
                })();
                let (writer, identity) = match writer {
                    Ok(registered) => registered,
                    Err(error) => {
                        let _ = registered.send(Err(error));
                        return;
                    }
                };
                let _ = registered.send(Ok(identity));
                recorder_loop(writer, &entries, &controls, &runtime_error);
                let _ = finished.send(());
            })
            .map_err(|error| format!("could not start recovery recorder: {error}"))?;
        let identity = ready
            .recv_timeout(JOURNAL_DRAIN_TIMEOUT)
            .map_err(|error| {
                format!("Could not finish setting up the recovery journal: {error}")
            })??;
        Ok(Self {
            identity,
            path: path.to_path_buf(),
            authority,
            actor: core.actor_identity(),
            subscription,
            control,
            finished: completion,
            phase: RecorderPhase::Recording,
            write_error,
        })
    }

    /// Test barrier for all commands the actor has accepted so far.
    #[cfg(test)]
    fn flush(&self) -> Result<(), String> {
        let JournalDrain::Pending(drained) = self
            .subscription
            .drain(false)
            .map_err(|error| error.to_string())?
        else {
            return Err("recovery journal ended before flush".into());
        };
        loop {
            match drained.recv_timeout(JOURNAL_RETRY_DELAY) {
                Ok(()) => return Ok(()),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err("recovery recorder stopped before flush completed".into());
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if let Some(error) = lock_unpoisoned(&self.write_error).clone() {
                        return Err(error);
                    }
                }
            }
        }
    }

    fn drain_deadline() -> Instant {
        let timeout = JOURNAL_DRAIN_TIMEOUT;
        #[cfg(all(test, target_os = "linux"))]
        let timeout = TEST_DRAIN_TIMEOUT.get().unwrap_or(timeout);
        Instant::now() + timeout
    }

    #[cfg(test)]
    fn shutdown(&mut self) -> Result<(), String> {
        self.shutdown_before(Self::drain_deadline())
    }

    /// A synced successor covers this stream at the same paused actor cut.
    fn end_covered(&mut self) -> Result<(), String> {
        if self.phase == RecorderPhase::Recording {
            self.subscription
                .finish_in_background()
                .map_err(|error| error.to_string())?;
            self.phase = RecorderPhase::Finishing;
            // Only the synced successor at this same cut licenses stopping
            // the predecessor's redundant writes.
            let _ = self.control.send(RecorderControl::RetireCovered);
        }
        Ok(())
    }

    fn shutdown_before(&mut self, deadline: Instant) -> Result<(), String> {
        if self.finished.try_recv().is_ok() {
            self.phase = RecorderPhase::Stopped;
        }
        while self.phase == RecorderPhase::Recording {
            match self.subscription.drain(true) {
                Ok(JournalDrain::End) => {
                    self.phase = RecorderPhase::Finishing;
                }
                Ok(JournalDrain::Pending(drained)) => {
                    self.wait_for(&drained, deadline)?;
                }
                Err(kinewright_project::operation_actor::Error::Disconnected) => {
                    // A retired actor closes its stream. The worker still owns
                    // every queued record and acknowledges after its last sync.
                    self.wait_for(&self.finished, deadline)?;
                    self.phase = RecorderPhase::Stopped;
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        if self.phase == RecorderPhase::Finishing {
            self.wait_for(&self.finished, deadline)?;
            self.phase = RecorderPhase::Stopped;
        }
        Ok(())
    }

    fn wait_for(&self, receiver: &Receiver<()>, deadline: Instant) -> Result<(), String> {
        receiver.recv_deadline(deadline).map_err(|error| {
            lock_unpoisoned(&self.write_error).clone().unwrap_or_else(|| {
                format!("Recovery journal did not finish writing: {error}. Retry closing or save your project.")
            })
        })
    }
}

fn recorder_loop(
    mut writer: JournalWriter,
    entries: &Receiver<JournalEntry>,
    controls: &Receiver<RecorderControl>,
    runtime_error: &Mutex<Option<String>>,
) {
    let disconnected = crossbeam_channel::never();
    let mut controls = controls;
    'recording: loop {
        crossbeam_channel::select_biased! {
            recv(controls) -> message => match handle_recorder_control(&mut writer, message) {
                #[cfg(all(test, target_os = "linux"))]
                ControlOutcome::KeepWriting => {},
                ControlOutcome::Disconnect => controls = &disconnected,
                ControlOutcome::Retire => break,
            },
            recv(entries) -> entry => match entry {
                Ok(JournalEntry::Command(record)) => {
                    let mut failure = None;
                    while let Err(error) = writer.append_encoded(&record.bytes) {
                        *lock_unpoisoned(runtime_error) = Some(error.clone());
                        failure = Some(error);
                        match controls.recv_timeout(JOURNAL_RETRY_DELAY) {
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => controls = &disconnected,
                            Ok(message) => match handle_recorder_control(&mut writer, Ok(message)) {
                                #[cfg(all(test, target_os = "linux"))]
                                ControlOutcome::KeepWriting => {},
                                ControlOutcome::Disconnect => controls = &disconnected,
                                ControlOutcome::Retire => break 'recording,
                            },
                        }
                    }
                    if let Some(failure) = failure {
                        let mut warning = lock_unpoisoned(runtime_error);
                        if warning.as_ref() == Some(&failure) {
                            *warning = None;
                        }
                    }
                    record.persisted();
                }
                Ok(JournalEntry::Fence(reply)) => {
                    let _ = reply.send(());
                }
                Ok(JournalEntry::End) | Err(_) => break,
            }
        }
    }
}

fn handle_recorder_control(
    writer: &mut JournalWriter,
    message: Result<RecorderControl, crossbeam_channel::RecvError>,
) -> ControlOutcome {
    #[cfg(not(all(test, target_os = "linux")))]
    let _ = writer;
    match message.ok() {
        #[cfg(all(test, target_os = "linux"))]
        Some(RecorderControl::AppendHook(hook, acknowledged)) => {
            writer.append_hook = Some(hook);
            let _ = acknowledged.send(());
            ControlOutcome::KeepWriting
        }
        Some(RecorderControl::RetireCovered) => ControlOutcome::Retire,
        None => ControlOutcome::Disconnect,
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[allow(clippy::large_enum_variant)]
enum PendingState {
    Recoverable(RecoveryReport),
    Unusable,
    Unchecked(String),
}

/// One journal found on disk at startup, awaiting a restore/discard decision.
struct PendingJournal {
    directory: Option<kinewright_project::legacy_io::PinnedDirectory>,
    sha256: Option<String>,
    journal_path: PathBuf,
    project_path: Option<PathBuf>,
    state: PendingState,
}

/// Site-modal note 1 (`IN2B` §7 rule 6): modal 1's damage label over
/// the project. Pure: the app edges first-render-per-run, this fn only
/// shapes.
pub(crate) fn recovery_damage_observation(
    damage: &str,
    revision: TimelineRevision,
) -> IncidentObservation {
    let mut observation = IncidentObservation::plain(
        IncidentCode::Label(LabelIncident::RecoveryDamage),
        IncidentSubject::Project,
        format!("Recovery: {damage}"),
        revision,
    );
    observation.transient = true;
    observation
}

/// Site-modal note 2 (`IN2B` §7 rule 6): modal 2's message over the
/// project. Pure: the app edges first-render-per-run, this fn only
/// shapes.
pub(crate) fn recovery_unavailable_observation(
    message: &str,
    revision: TimelineRevision,
) -> IncidentObservation {
    let mut observation = IncidentObservation::plain(
        IncidentCode::Label(LabelIncident::RecoveryUnavailable),
        IncidentSubject::Project,
        format!("Recovery: {message}"),
        revision,
    );
    observation.transient = true;
    observation
}

enum PendingAction {
    Restore(usize),
    Discard(usize),
    DiscardUnreadable,
    DismissUnchecked,
    DismissRecording(usize),
}

const KEPT_RECORDING_EXTENSION: &str = "quit-kept";
const KEPT_RECORDING_DISPLAY_LIMIT: usize = 32;

struct KeptRecording {
    path: PathBuf,
    directory: kinewright_project::legacy_io::PinnedDirectory,
}

pub(crate) fn remember_quit_recording(path: &Path) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("recording has no parent"))?;
    let directory = kinewright_project::legacy_io::PinnedDirectory::open(directory)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("recording has no name"))?;
    let marker = directory
        .io_path()
        .join(name)
        .with_added_extension(KEPT_RECORDING_EXTENSION);
    match fs::File::create_new(marker) {
        Ok(file) => file.sync_all(),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// What one `show_dialog` frame decided and rendered.
pub(crate) struct RecoveryDialogOutcome {
    /// The restore the person chose, if any.
    pub(crate) restore: Option<RestoreRequest>,
    /// The first damage label modal 1 rendered this frame, if any
    /// (`IN2B` §7 rule 6).
    pub(crate) damage_rendered: Option<String>,
    /// The message modal 2 rendered this frame, if any (`IN2B` §7 rule 6).
    pub(crate) unavailable_rendered: Option<String>,
}

/// A restore the user chose from the recovery dialog. The pending file
/// survives until a synced replacement covers the restore.
pub(crate) struct RestoreRequest {
    pub(crate) document: Document,
    pub(crate) project_path: Option<PathBuf>,
    pub(crate) journal_path: PathBuf,
    pub(crate) damage: Option<Damage>,
}

#[derive(Default)]
enum JournalLifecycle {
    #[default]
    Idle,
    Recording(Box<Recorder>),
    Handoff {
        successor: Box<Recorder>,
        predecessor: Box<Recorder>,
    },
}

impl JournalLifecycle {
    fn recorder(&self) -> Option<&Recorder> {
        match self {
            Self::Idle => None,
            Self::Recording(recorder)
            | Self::Handoff {
                successor: recorder,
                ..
            } => Some(recorder),
        }
    }
}

/// App-owned recovery lifecycle. All filesystem and UI behavior stays here.
pub(crate) struct Recovery {
    authority: Option<kinewright_project::LockfileHandle>,
    directory_owner: Option<kinewright_project::legacy_io::PinnedDirectory>,
    directory: Option<PathBuf>,
    path: PathBuf,
    journal: JournalLifecycle,
    /// A stopped Studio copy journal, locked until its edit is safe elsewhere.
    studio_copy: Option<(LockedJournal, PathBuf)>,
    pending: Vec<PendingJournal>,
    kept_recordings: Vec<KeptRecording>,
    additional_kept_recordings: usize,
    pending_page: usize,
    runtime_error: Arc<Mutex<Option<String>>>,
    #[cfg(test)]
    test_data_owner: Option<kinewright_media::test_support::TempDirectory>,
    #[cfg(test)]
    test_directory: Option<kinewright_media::test_support::TempDirectory>,
}

#[cfg(all(test, target_os = "linux"))]
type CloseHook = (PathBuf, Box<dyn FnOnce()>);
#[cfg(all(test, target_os = "linux"))]
thread_local! { static CLOSE_HOOK: std::cell::RefCell<Option<CloseHook>> = const { std::cell::RefCell::new(None) }; }
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn at_close<T>(
    path: PathBuf,
    hook: impl FnOnce() + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CLOSE_HOOK.with_borrow_mut(|hook| *hook = None);
        }
    }
    CLOSE_HOOK.with_borrow_mut(|slot| {
        assert!(slot.is_none());
        *slot = Some((path, Box::new(hook)));
    });
    let _reset = Reset;
    run()
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static AFTER_RECORDER_STOP: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

impl Recovery {
    pub(crate) fn read_only() -> Self {
        Self {
            authority: None,
            directory_owner: None,
            directory: None,
            path: PathBuf::new(),
            journal: JournalLifecycle::Idle,
            studio_copy: None,
            pending: vec![],
            kept_recordings: vec![],
            additional_kept_recordings: 0,
            pending_page: 0,
            runtime_error: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            test_directory: None,
            #[cfg(test)]
            test_data_owner: None,
        }
    }

    pub(crate) fn start(core: &Core, project_path: Option<&Path>) -> Self {
        Self::start_resolved(core, project_path, true)
    }

    /// Start a per-project recorder without repeating the process-startup
    /// recovery scan. Only the startup session owns restore decisions.
    pub(crate) fn start_attached(core: &Core, project_path: Option<&Path>) -> Self {
        Self::start_resolved(core, project_path, false)
    }

    fn start_resolved(core: &Core, project_path: Option<&Path>, scan: bool) -> Self {
        match directory() {
            Ok(directory) if scan => Self::start_in(directory, core, project_path),
            Ok(directory) => Self::start_attached_in(directory, core, project_path),
            Err(reason) => {
                let mut recovery = Self::read_only();
                recovery.attach(core, project_path);
                let mut message = lock_unpoisoned(&recovery.runtime_error);
                let refusal = format!("Unsaved work will not survive a crash: {reason}.");
                *message = Some(match message.take() {
                    Some(lock_error) => format!("{refusal} {lock_error}"),
                    None => refusal,
                });
                drop(message);
                recovery
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_test_data(&mut self, owner: kinewright_media::test_support::TempDirectory) {
        self.test_data_owner = Some(owner);
    }

    #[cfg(test)]
    pub(crate) fn ja_observe(&self) -> Result<(Vec<u8>, serde_json::Value), String> {
        self.journal
            .recorder()
            .ok_or("GUI recorder unavailable")?
            .flush()?;
        if let Some(error) = self.runtime_warning() {
            return Err(error);
        }
        let bytes = kinewright_agent::ja_harness::protocol::read_bounded(
            &self
                .directory_owner
                .as_ref()
                .ok_or("journal directory unavailable")?
                .io_path()
                .join(self.path.file_name().ok_or("journal filename")?),
            64 * 1024 * 1024,
        )?;
        let parsed = parse_journal(&bytes).map_err(|e| e.reason)?;
        let observed = serde_json::json!({"path":self.path,
            "initial_document":parsed.initial_document,"commands":parsed.commands.iter().map(|c| &c.command).collect::<Vec<_>>(),
            "damage":parsed.damage.map(|d| d.reason),"gui_post_scan_exclusion":"pending_baseline_witness"});
        Ok((bytes, observed))
    }

    fn start_in(directory: PathBuf, core: &Core, project_path: Option<&Path>) -> Self {
        let pending = scan_directory(&directory);
        Self::start_with_pending(directory, core, project_path, pending)
    }

    fn start_attached_in(directory: PathBuf, core: &Core, project_path: Option<&Path>) -> Self {
        Self::start_with_pending(directory, core, project_path, Vec::new())
    }

    fn start_with_pending(
        directory: PathBuf,
        core: &Core,
        project_path: Option<&Path>,
        pending: Vec<PendingJournal>,
    ) -> Self {
        let runtime_error = Arc::new(Mutex::new(None));
        let mut recovery = Self {
            authority: None,
            directory_owner: None,
            path: directory.join("uninitialized.journal"),
            directory: Some(directory),
            journal: JournalLifecycle::Idle,
            studio_copy: None,
            pending,
            kept_recordings: vec![],
            additional_kept_recordings: 0,
            pending_page: 0,
            runtime_error,
            #[cfg(test)]
            test_directory: None,
            #[cfg(test)]
            test_data_owner: None,
        };
        recovery.attach(core, project_path);
        recovery
    }

    /// Finish the previous project's journal and begin from Core's authoritative
    /// current snapshot. Core's initial subscription event makes this race-free
    /// with edits from the agent server.
    pub(crate) fn attach(&mut self, core: &Core, project_path: Option<&Path>) {
        let writer = match self.writer_for(project_path) {
            Ok(writer) => writer,
            Err(error) => {
                *lock_unpoisoned(&self.runtime_error) = Some(error);
                return;
            }
        };
        self.attach_owned(core, project_path, writer);
    }

    pub(crate) fn writer(&self) -> Option<kinewright_project::LockfileHandle> {
        self.authority.clone()
    }

    /// A restored tab can journal without a project name when another tab owns
    /// the original path. Either recorder covers the restore after its header sync.
    pub(crate) fn protect_restore(&mut self, core: &Core) -> bool {
        if self.journal.recorder().is_none() && self.directory.is_some() {
            let named_authority = self.authority.take();
            self.attach(core, None);
            self.authority = named_authority;
        }
        self.journal.recorder().is_some()
    }

    pub(crate) fn writer_for(
        &self,
        path: Option<&Path>,
    ) -> Result<Option<kinewright_project::LockfileHandle>, String> {
        let Some(path) = path else {
            return Ok(None);
        };
        if let Some(writer) = &self.authority
            && writer.names_project(path)
        {
            writer.verify().map_err(|e| e.to_string())?;
            return Ok(Some(writer.clone()));
        }
        kinewright_project::lockfile::acquire_gui_project_lock(path)
            .map(|owner| Some(owner.handle))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn checkpoint_owned(
        &mut self,
        core: &Core,
        project_path: Option<&Path>,
        writer: Option<kinewright_project::LockfileHandle>,
    ) {
        self.attach_owned(core, project_path, writer);
    }

    fn attach_owned(
        &mut self,
        core: &Core,
        project_path: Option<&Path>,
        writer: Option<kinewright_project::LockfileHandle>,
    ) {
        if project_path.is_some() && writer.is_none() {
            *lock_unpoisoned(&self.runtime_error) =
                Some("named journal requires writer authority".into());
            return;
        }
        if writer
            .as_ref()
            .is_some_and(|writer| writer.verify().is_err())
        {
            *lock_unpoisoned(&self.runtime_error) =
                Some("journal writer authority was lost".into());
            return;
        }
        let Some(directory_path) = &self.directory else {
            self.authority = writer;
            return;
        };
        #[cfg(test)]
        if let Some(path) = project_path {
            kinewright_project::io_observer::mutation_attempt("journal_attach_enter", path);
        }
        let identity = writer
            .as_ref()
            .map(|writer| writer.resolved_identity().to_path_buf());
        let project_path = identity.as_deref().or(project_path);
        if self.directory_owner.is_none() {
            match create_recovery_directory(directory_path)
                .and_then(|()| fs::canonicalize(directory_path))
                .and_then(|path| kinewright_project::legacy_io::PinnedDirectory::open(&path))
            {
                Ok(directory) => self.directory_owner = Some(directory),
                Err(error) => {
                    self.authority = writer;
                    *lock_unpoisoned(&self.runtime_error) =
                        Some(format!("Unsaved work will not survive a crash: {error}."));
                    return;
                }
            }
        }
        // Save has established this project authority even when its successor
        // journal cannot be created. The predecessor retains its own authority.
        self.authority = writer;
        let result = self.handoff(core, project_path);
        if let Err(error) = result
            && !matches!(self.journal, JournalLifecycle::Handoff { .. })
        {
            *lock_unpoisoned(&self.runtime_error) = Some(error);
        }
    }

    fn handoff(&mut self, core: &Core, project_path: Option<&Path>) -> Result<(), String> {
        self.reap_handoff(Instant::now())?;
        let pause = if let Some(old) = self.journal.recorder() {
            if old.actor != core.actor_identity() {
                return Err("Recovery journal still belongs to a different editor. Keep it open until its edits are saved.".into());
            }
            Some(core.pause_unowned().map_err(|error| error.to_string())?)
        } else {
            None
        };
        // While Core is paused its latest snapshot and the predecessor's tail
        // are the same cut. Sync the successor header before fencing the old stream.
        let target = self.next_journal_path(project_path);
        let successor = Box::new(Recorder::start_owned(
            core,
            &target,
            project_path,
            Arc::default(),
            self.authority.clone(),
            self.directory_owner.clone(),
        )?);
        *lock_unpoisoned(&self.runtime_error) = None;
        self.path = target;
        let end = match std::mem::take(&mut self.journal) {
            JournalLifecycle::Idle => {
                self.journal = JournalLifecycle::Recording(successor);
                Ok(())
            }
            JournalLifecycle::Recording(mut predecessor) => {
                let end = predecessor.end_covered();
                self.journal = JournalLifecycle::Handoff {
                    successor,
                    predecessor,
                };
                end
            }
            JournalLifecycle::Handoff { .. } => unreachable!("earlier handoff already reaped"),
        };
        if let Some(pause) = pause {
            pause.resume().map_err(|error| error.to_string())?;
        }
        end?;
        self.reap_handoff(Recorder::drain_deadline())
    }

    fn next_journal_path(&self, project_path: Option<&Path>) -> PathBuf {
        let directory = self
            .directory_owner
            .as_ref()
            .expect("admitted journal directory");
        let io_directory = directory.io_path();
        let reserved_paths = self
            .pending
            .iter()
            .filter_map(|entry| {
                entry
                    .journal_path
                    .file_name()
                    .map(|name| io_directory.join(name))
            })
            .collect::<Vec<_>>();
        let reserved = reserved_paths
            .iter()
            .map(PathBuf::as_path)
            .collect::<Vec<_>>();
        let current = self
            .path
            .file_name()
            .map_or_else(PathBuf::new, |name| io_directory.join(name));
        // A refused retirement leaves the old name occupied. Allocate another
        // journal so the next baseline can record while the old file is held.
        let current = if current.try_exists().unwrap_or(true) {
            Path::new("")
        } else {
            &current
        };
        let target = allocate_journal_path(&io_directory, project_path, current, &reserved);
        self.directory
            .as_deref()
            .expect("admitted journal directory path")
            .join(target.file_name().expect("allocated journal filename"))
    }

    fn reap_handoff(&mut self, deadline: Instant) -> Result<(), String> {
        if let JournalLifecycle::Handoff { predecessor, .. } = &mut self.journal {
            predecessor.shutdown_before(deadline)?;
            if let JournalLifecycle::Handoff {
                successor,
                predecessor,
            } = std::mem::take(&mut self.journal)
            {
                self.journal = JournalLifecycle::Recording(successor);
                self.remove_journal(&predecessor);
                if let Some(previous) = predecessor.authority {
                    previous.release_if_last();
                }
            }
        }
        Ok(())
    }

    /// Saving establishes a new baseline (and, on first save or save-as,
    /// migrates the journal to the project's name), so a later crash only
    /// offers edits made after the successful save.
    #[cfg(test)]
    pub(crate) fn checkpoint(&mut self, core: &Core, project_path: Option<&Path>) {
        self.attach(core, project_path);
    }

    /// Render startup decisions. A restored file stays pending until the app
    /// confirms the restore landed.
    pub(crate) fn show_dialog(&mut self, ctx: &egui::Context) -> RecoveryDialogOutcome {
        let mut outcome = RecoveryDialogOutcome {
            restore: None,
            damage_rendered: None,
            unavailable_rendered: None,
        };
        if std::env::var_os("KINEWRIGHT_SCREENSHOT_TO").is_some() {
            self.pending.clear();
            return outcome;
        }
        let title = if self.pending.is_empty() {
            "Recordings kept at quit"
        } else {
            "Recover unsaved work?"
        };
        if (!self.pending.is_empty()
            || !self.kept_recordings.is_empty()
            || self.additional_kept_recordings > 0)
            && let Some(window) = egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .vscroll(true)
                .show(ctx, |ui| {
                    match self.additional_kept_recordings {
                        0 => {}
                        1 => {
                            ui.label("1 more kept recording");
                        }
                        count => {
                            ui.label(format!("{count} more kept recordings"));
                        }
                    }
                    for (index, recording) in self.kept_recordings.iter().enumerate() {
                        ui.label(format!("Recording kept at {}", recording.path.display()));
                        if ui
                            .push_id(index, |ui| ui.button("Dismiss recording notice").clicked())
                            .inner
                        {
                            return Some(PendingAction::DismissRecording(index));
                        }
                    }
                    if self.pending.is_empty() {
                        None
                    } else {
                        self.show_pending(ui, &mut outcome.damage_rendered)
                    }
                })
        {
            match window.inner.flatten() {
                Some(PendingAction::Restore(index)) => {
                    outcome.restore = pending_restore_request(&self.pending[index]);
                }
                Some(PendingAction::Discard(index)) => {
                    if self.remove_pending(&self.pending[index]) {
                        self.pending.remove(index);
                    }
                }
                Some(PendingAction::DiscardUnreadable) => {
                    let mut pending = std::mem::take(&mut self.pending);
                    pending.retain(|entry| {
                        !matches!(entry.state, PendingState::Unusable)
                            || !self.remove_pending(entry)
                    });
                    self.pending = pending;
                }
                Some(PendingAction::DismissUnchecked) => {
                    self.pending
                        .retain(|entry| !matches!(entry.state, PendingState::Unchecked(_)));
                }
                Some(PendingAction::DismissRecording(index)) => {
                    let recording = &self.kept_recordings[index];
                    let name = recording.path.file_name().expect("startup take has a name");
                    let marker = recording
                        .directory
                        .io_path()
                        .join(name)
                        .with_added_extension(KEPT_RECORDING_EXTENSION);
                    match fs::remove_file(marker) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => {
                            if let Ok(mut message) = self.runtime_error.lock() {
                                *message =
                                    Some(format!("Could not dismiss recording notice: {error}"));
                            }
                        }
                        _ => {
                            let removed = self.kept_recordings.remove(index);
                            if self.additional_kept_recordings > 0
                                && let Some(recordings) =
                                    removed.path.parent().and_then(Path::parent)
                            {
                                self.scan_quit_recordings(recordings);
                            }
                        }
                    }
                }
                None => {}
            }
        }
        outcome.unavailable_rendered = self.show_unavailable(ctx);
        outcome
    }

    fn show_pending(
        &mut self,
        ui: &mut egui::Ui,
        damage_rendered: &mut Option<String>,
    ) -> Option<PendingAction> {
        const PAGE_SIZE: usize = 6;

        ui.label("Kinewright closed unexpectedly with unsaved work.");
        let readable = self
            .pending
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let PendingState::Recoverable(report) = &entry.state else {
                    return None;
                };
                Some((index, entry, report))
            });
        let readable_count = readable.clone().count();
        let unreadable = self
            .pending
            .iter()
            .filter(|entry| matches!(entry.state, PendingState::Unusable))
            .count();
        let last_page = readable_count.saturating_sub(1) / PAGE_SIZE;
        self.pending_page = self.pending_page.min(last_page);

        let mut action = None;
        for (index, entry, report) in readable.skip(self.pending_page * PAGE_SIZE).take(PAGE_SIZE) {
            ui.separator();
            ui.label(
                egui::RichText::new(pending_project_label(entry.project_path.as_deref()))
                    .font(theme::semibold(type_size::BODY)),
            );
            let commands = report.recovered_commands;
            let plural = if commands == 1 { "" } else { "s" };
            ui.label(format!(
                "{commands} journaled command{plural} can be restored."
            ));
            if let Some(damage) = &report.damage {
                let description = damage_description(damage);
                ui.colored_label(egui::Color32::YELLOW, &description);
                if damage_rendered.is_none() {
                    *damage_rendered = Some(description);
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Restore").clicked() {
                    action = Some(PendingAction::Restore(index));
                }
                if ui.button("Discard").clicked() {
                    action = Some(PendingAction::Discard(index));
                }
            });
        }
        if last_page > 0 {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.pending_page > 0, egui::Button::new("Previous"))
                    .clicked()
                {
                    self.pending_page -= 1;
                }
                ui.label(format!(
                    "Page {} of {}",
                    self.pending_page + 1,
                    last_page + 1
                ));
                if ui
                    .add_enabled(self.pending_page < last_page, egui::Button::new("Next"))
                    .clicked()
                {
                    self.pending_page += 1;
                }
            });
        }
        if unreadable > 0 {
            ui.separator();
            let plural = if unreadable == 1 { "" } else { "s" };
            let description = format!("{unreadable} recovery file{plural} can't be read.");
            ui.colored_label(egui::Color32::YELLOW, &description);
            if damage_rendered.is_none() {
                *damage_rendered = Some(description);
            }
            if ui.button("Discard unreadable files").clicked() {
                action = Some(PendingAction::DiscardUnreadable);
            }
        }
        self.show_unchecked(ui).or(action)
    }

    fn show_unchecked(&self, ui: &mut egui::Ui) -> Option<PendingAction> {
        let unchecked = || {
            self.pending.iter().filter_map(|entry| match &entry.state {
                PendingState::Unchecked(reason) => {
                    Some((entry.journal_path.as_path(), reason.as_str()))
                }
                _ => None,
            })
        };
        let count = unchecked().count();
        if count == 0 {
            return None;
        }
        let (plural, pronoun) = if count == 1 {
            ("", "It is")
        } else {
            ("s", "They are")
        };
        ui.separator();
        let (dismiss, label) = ui
            .horizontal_top(|ui| {
                let dismiss = ui.button("OK").clicked();
                let label = ui.label(format!(
                    "{count} recovery file{plural} couldn't be checked this time. \
                 {pronoun} kept and will be checked again when Kinewright next starts."
                ));
                (dismiss, label)
            })
            .inner;

        // The default hover tooltip closes on wheel input. Keep this one open
        // while the pointer is on the row or over the file list itself.
        let region_id = label.id.with("unchecked_files");
        let tooltip_hovered = label.is_tooltip_open()
            && ui
                .data(|data| data.get_temp::<egui::Rect>(region_id))
                .is_some_and(|region| {
                    ui.input(|input| {
                        input
                            .pointer
                            .hover_pos()
                            .is_some_and(|pos| region.contains(pos))
                    })
                });
        if label.hovered() || tooltip_hovered {
            let entries: Vec<_> = unchecked().collect();
            if let Some(tooltip) = egui::Tooltip::for_widget(&label)
                .gap(0.0)
                .width(460.0)
                .show(|ui| show_unchecked_files(ui, &entries))
            {
                ui.data_mut(|data| data.insert_temp(region_id, tooltip.response.rect));
            }
        }
        dismiss.then_some(PendingAction::DismissUnchecked)
    }

    fn recorder_warning(&self) -> Option<String> {
        let current = self
            .journal
            .recorder()
            .and_then(|recorder| lock_unpoisoned(&recorder.write_error).clone());
        current.or_else(|| match &self.journal {
            JournalLifecycle::Handoff { predecessor, .. } => Some(lock_unpoisoned(&predecessor.write_error).clone()
                .unwrap_or_else(|| "Recovery is still finishing the previous journal. The new journal is recording.".into())),
            _ => None,
        })
    }

    pub(crate) fn runtime_warning(&self) -> Option<String> {
        self.recorder_warning()
            .or_else(|| lock_unpoisoned(&self.runtime_error).clone())
    }

    pub(crate) fn show_unavailable(&mut self, ctx: &egui::Context) -> Option<String> {
        let _ = self.reap_handoff(Instant::now());
        let write_error = self.recorder_warning();
        let ongoing = write_error.is_some();
        let runtime_message = write_error.or_else(|| lock_unpoisoned(&self.runtime_error).clone());
        let mut dismiss_runtime_error = false;
        if let Some(message) = &runtime_message {
            egui::Window::new("Crash recovery unavailable")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(message);
                    ui.label("Save your project to keep your edits.");
                    if !ongoing && ui.button("Dismiss").clicked() {
                        dismiss_runtime_error = true;
                    }
                });
        }
        if dismiss_runtime_error {
            *lock_unpoisoned(&self.runtime_error) = None;
        }

        runtime_message
    }

    /// A synced replacement covers the restore. Keep any unreplayed damaged suffix.
    pub(crate) fn consume_pending(&mut self, journal_path: &Path) {
        if let Some(index) = self
            .pending
            .iter()
            .position(|entry| entry.journal_path == journal_path)
            && (has_unrecovered_suffix(&self.pending[index])
                || self.remove_pending(&self.pending[index]))
        {
            self.pending.remove(index);
        }
    }

    /// Execute retirement at the actual active owner, retaining the scanned source identity.
    pub(crate) fn consume_pending_by(&mut self, journal_path: &Path, owner: &Self) {
        if let Some(index) = self
            .pending
            .iter()
            .position(|entry| entry.journal_path == journal_path)
            && (has_unrecovered_suffix(&self.pending[index])
                || owner.remove_pending(&self.pending[index]))
        {
            self.pending.remove(index);
        }
    }

    fn remove_pending(&self, entry: &PendingJournal) -> bool {
        match self.try_remove_pending(entry) {
            Ok(gone) => gone,
            Err(error) => {
                *lock_unpoisoned(&self.runtime_error) = Some(error);
                false
            }
        }
    }

    fn try_remove_pending(&self, entry: &PendingJournal) -> Result<bool, String> {
        if matches!(entry.state, PendingState::Unchecked(_)) {
            return Ok(false);
        }
        let directory = entry
            .directory
            .as_ref()
            .ok_or("journal directory identity is unavailable")?;
        let path = directory
            .io_path()
            .join(entry.journal_path.file_name().ok_or("journal filename")?);
        let file = match LockedJournal::open_for_removal(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) if journal_removal_contended(&error) => return Ok(false),
            Err(error) => return Err(error.to_string()),
        };
        let owner = self.writer_for(entry.project_path.as_deref())?;
        let result = Self::unlink_pending(entry, &path, file);
        if let Some(owner) = owner {
            owner.release_if_last();
        }
        result
    }

    fn unlink_pending(
        entry: &PendingJournal,
        path: &Path,
        mut file: LockedJournal,
    ) -> Result<bool, String> {
        use std::io::Read as _;
        let mut bytes = vec![];
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if entry.sha256.as_deref() != Some(&kinewright_media::sha256_bytes(&bytes)) {
            return Err(
                "journal changed after the recovery scan; scan it again before discarding".into(),
            );
        }
        match file.unlink(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) if journal_removal_contended(&error) => Ok(false),
            result => result.map_err(|e| e.to_string()),
        }
    }

    /// Retire journals that hold no work: nothing was journaled, nothing is
    /// damaged, and the starting document is one the person already has.
    /// `saved` answers with the document a project path would open as, or the
    /// blank project when there is no path. A journal that cannot be removed
    /// cleanly stays pending, so the person still decides.
    pub(crate) fn retire_untouched(&mut self, saved: impl Fn(Option<&Path>) -> Option<Document>) {
        for entry in std::mem::take(&mut self.pending) {
            let untouched = match &entry.state {
                PendingState::Recoverable(report) => {
                    report.recovered_commands == 0
                        && report.damage.is_none()
                        && saved(entry.project_path.as_deref())
                            .is_some_and(|document| document == report.document)
                }
                PendingState::Unusable | PendingState::Unchecked(_) => false,
            };
            if !(untouched && self.try_remove_pending(&entry) == Ok(true)) {
                self.pending.push(entry);
            }
        }
    }

    /// Preserve process-startup restore decisions when their owning project closes.
    pub(crate) fn move_pending_to(&mut self, target: &mut Self) {
        target.pending.append(&mut self.pending);
        target.kept_recordings.append(&mut self.kept_recordings);
        target.additional_kept_recordings += std::mem::take(&mut self.additional_kept_recordings);
    }

    pub(crate) fn load_quit_recordings(&mut self, data_dir: &Path) {
        self.scan_quit_recordings(&data_dir.join("recordings"));
    }

    fn scan_quit_recordings(&mut self, recordings: &Path) {
        use kinewright_project::legacy_io::PinnedDirectory;

        let Ok(root) = PinnedDirectory::open(recordings) else {
            return;
        };
        let Ok(projects) = fs::read_dir(root.io_path()) else {
            return;
        };
        self.kept_recordings.clear();
        self.additional_kept_recordings = 0;
        for project in projects.flatten() {
            let Ok(directory) = PinnedDirectory::open(&project.path()) else {
                continue;
            };
            let Ok(entries) = fs::read_dir(directory.io_path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let marker = entry.file_name();
                let marker = Path::new(&marker);
                if marker
                    .extension()
                    .is_none_or(|ext| ext != KEPT_RECORDING_EXTENSION)
                {
                    continue;
                }
                if let Some(name) = marker.file_stem()
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
                    && directory
                        .io_path()
                        .join(name)
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
                {
                    if self.kept_recordings.len() < KEPT_RECORDING_DISPLAY_LIMIT {
                        self.kept_recordings.push(KeptRecording {
                            path: recordings.join(project.file_name()).join(name),
                            directory: directory.clone(),
                        });
                    } else {
                        self.additional_kept_recordings += 1;
                    }
                }
            }
        }
    }

    fn stop_active(&mut self) -> Result<Option<Box<Recorder>>, String> {
        let deadline = Recorder::drain_deadline();
        self.reap_handoff(deadline)?;
        if let JournalLifecycle::Recording(recorder) = &mut self.journal {
            if let Err(error) = recorder.shutdown_before(deadline) {
                if recorder.phase == RecorderPhase::Recording {
                    return Err(error);
                }
                // Core ended the stream with zero pending bytes. An unfinished
                // file close leaves a durable, still-locked journal on disk.
                *lock_unpoisoned(&self.runtime_error) = Some(error);
                self.journal = JournalLifecycle::Idle;
                return Ok(None);
            }
            let JournalLifecycle::Recording(recorder) = std::mem::take(&mut self.journal) else {
                unreachable!("recording checked above");
            };
            return Ok(Some(recorder));
        }
        Ok(None)
    }

    #[cfg(test)]
    pub(crate) fn journal_path(&self) -> &Path {
        &self.path
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn set_append_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let (acknowledge, acknowledged) = unbounded();
        self.journal
            .recorder()
            .expect("fixture recorder is live")
            .control
            .send(RecorderControl::AppendHook(
                Arc::new(move || {
                    hook();
                    Ok(())
                }),
                acknowledge,
            ))
            .unwrap();
        acknowledged.recv_timeout(CORE_RESPONSE_TIMEOUT).unwrap();
    }

    /// Close finishes journal IO before relinquishing the project's writer capability.
    pub(crate) fn close_legacy(&mut self, covered: bool) -> bool {
        #[cfg(all(test, target_os = "linux"))]
        if let Some((_, hook)) = CLOSE_HOOK.with_borrow_mut(|slot| {
            if slot.as_ref().is_some_and(|(path, _)| path == &self.path) {
                slot.take()
            } else {
                None
            }
        }) {
            hook();
        }
        match self.stop_active() {
            Ok(Some(recorder)) => {
                if covered {
                    self.remove_journal(&recorder);
                }
                if let Some(previous) = recorder.authority {
                    previous.release_if_last();
                }
            }
            Ok(None) => {}
            Err(error) => {
                if self.recorder_warning().is_none() {
                    *lock_unpoisoned(&self.runtime_error) = Some(error);
                }
                return false;
            }
        }
        if let Some(writer) = self.authority.take() {
            let _ = writer.release();
        }
        self.path = PathBuf::new();
        true
    }

    #[cfg(test)]
    fn close(&mut self) -> bool {
        self.close_legacy(true)
    }

    #[cfg(test)]
    pub(crate) fn capture_pending_for_test(&mut self, journal_path: &Path) {
        let entries = scan_directory(journal_path.parent().expect("journal parent"));
        let entry = entries
            .into_iter()
            .find(|entry| entry.journal_path == journal_path)
            .expect("the real startup scan recognizes the fixture journal");
        self.pending.push(entry);
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pending_restore_for_test(&self, journal_path: &Path) -> RestoreRequest {
        self.pending
            .iter()
            .find(|entry| entry.journal_path == journal_path)
            .and_then(pending_restore_request)
            .expect("the real startup scan offers this recoverable prefix")
    }
    /// Studio uses the bundle's owner. Preserve any legacy journal for explicit recovery.
    pub(crate) fn stop_for_studio(&mut self) {
        if let Err(error) = self.stop_active() {
            *lock_unpoisoned(&self.runtime_error) = Some(error);
            return;
        }
        self.authority = None;
        self.path = PathBuf::new();
    }

    /// Stop recording a Studio copy and keep its journal. Until the copy has
    /// its own file, this may be the only recovery of the edit it was made
    /// from. The lock stops another Kinewright from discarding the journal.
    pub(crate) fn hold_for_studio_copy(&mut self) {
        let recorder = match self.stop_active() {
            Ok(Some(recorder)) => recorder,
            Ok(None) => return,
            Err(error) => {
                *lock_unpoisoned(&self.runtime_error) = Some(error);
                return;
            }
        };
        let (Some(directory), Some(name)) = (&self.directory_owner, recorder.path.file_name())
        else {
            return;
        };
        // Without the lock the journal stays on disk, and startup offers it.
        self.studio_copy = LockedJournal::open_for_removal(&directory.io_path().join(name))
            .ok()
            .filter(|file| {
                file.matches_identity(&recorder.identity)
                    .unwrap_or_default()
            })
            .map(|file| (file, recorder.path.clone()));
    }

    /// The Studio copy was saved to its own file, or the person discarded it.
    pub(crate) fn retire_studio_copy(&mut self) {
        let Some((file, path)) = self.studio_copy.take() else {
            return;
        };
        if let (Some(directory), Some(name)) = (&self.directory_owner, path.file_name())
            && let Err(error) = file.unlink(&directory.io_path().join(name))
            && error.kind() != io::ErrorKind::NotFound
        {
            *lock_unpoisoned(&self.runtime_error) = Some(format!(
                "could not remove recovery journal {}: {error}",
                path.display()
            ));
        }
    }

    pub(crate) fn preserve_at_process_exit(&mut self) {
        // Dropping a subscription orders End behind its queue. Its detached
        // worker owns the file and pending records until it can finish.
        if self.journal.recorder().is_some() {
            eprintln!(
                "Recovery journal kept at {} because shutdown could not finish writing it.",
                self.path.display()
            );
        }
        self.journal = JournalLifecycle::Idle;
    }

    fn remove_journal(&self, recorder: &Recorder) {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(hook) = AFTER_RECORDER_STOP.take() {
            hook();
        }
        if recorder
            .authority
            .as_ref()
            .is_some_and(|writer| writer.verify().is_err())
        {
            return;
        }
        if let Some(directory) = &self.directory_owner
            && let Some(name) = recorder.path.file_name()
        {
            let path = directory.io_path().join(name);
            let result = LockedJournal::open_for_removal(&path).and_then(|file| {
                if file.matches_identity(&recorder.identity)? {
                    file.unlink(&path)
                } else {
                    Ok(false)
                }
            });
            if let Err(error) = result
                && error.kind() != io::ErrorKind::NotFound
                && !journal_removal_contended(&error)
            {
                *lock_unpoisoned(&self.runtime_error) = Some(format!(
                    "could not remove recovery journal {}: {error}",
                    recorder.path.display()
                ));
            }
        }
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        // Destruction carries no saved or discarded revision. A healthy
        // worker can finish here, and a stalled worker keeps its queue and file.
        if self.stop_active().is_err() {
            self.preserve_at_process_exit();
        }
    }
}

/// Every journal found on disk, in deterministic name order.
fn scan_directory(directory: &Path) -> Vec<PendingJournal> {
    let Ok(resolved) = fs::canonicalize(directory) else {
        return vec![];
    };
    let Ok(owner) = kinewright_project::legacy_io::PinnedDirectory::open(&resolved) else {
        return vec![];
    };
    let Ok(entries) = fs::read_dir(owner.io_path()) else {
        return vec![];
    };
    let mut names = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "journal")
        })
        .collect::<Vec<_>>();
    names.sort();
    names
        .into_iter()
        .filter_map(|name| {
            let path = owner.io_path().join(&name);
            let (inspection, sha256) = match fs::read(&path) {
                Ok(bytes) => (
                    inspect_bytes(&bytes),
                    Some(kinewright_media::sha256_bytes(&bytes)),
                ),
                Err(error) => (inspect_read_error(&error), None),
            };
            let journal_path = directory.join(name);
            match inspection {
                Inspection::Missing => None,
                Inspection::Recoverable(report) => Some(PendingJournal {
                    directory: Some(owner.clone()),
                    sha256,
                    project_path: report.project_path.clone(),
                    journal_path,
                    state: PendingState::Recoverable(report),
                }),
                Inspection::Unusable => Some(PendingJournal {
                    directory: Some(owner.clone()),
                    sha256,
                    project_path: None,
                    journal_path,
                    state: PendingState::Unusable,
                }),
                Inspection::Unchecked(reason) => Some(PendingJournal {
                    directory: None,
                    sha256: None,
                    project_path: None,
                    journal_path,
                    state: PendingState::Unchecked(reason),
                }),
            }
        })
        .collect()
}

fn show_unchecked_files(ui: &mut egui::Ui, entries: &[(&Path, &str)]) {
    let folder = entries[0].0.parent().unwrap_or(Path::new("."));
    let row_height = ui.text_style_height(&egui::TextStyle::Body);
    ui.style_mut().interaction.selectable_labels = true;
    egui::ScrollArea::both()
        .max_width(460.0)
        .max_height(180.0)
        .show_rows(ui, row_height, entries.len() + 1, |ui, rows| {
            for row in rows {
                let text = if row == 0 {
                    format!("Recovery folder  {}", folder.display())
                } else {
                    let (path, reason) = entries[row - 1];
                    let name = if path.parent() == Some(folder) {
                        path.file_name().unwrap_or(path.as_os_str())
                    } else {
                        path.as_os_str()
                    };
                    let name = name
                        .to_string_lossy()
                        .replace('\n', "\\n")
                        .replace('\r', "\\r");
                    format!("{name}  {}", reason.replace(['\n', '\r'], " "))
                };
                ui.add(egui::Label::new(text).extend());
            }
        });
}

fn pending_project_label(project_path: Option<&Path>) -> String {
    project_path.and_then(Path::file_name).map_or_else(
        || "Unsaved project".to_owned(),
        |name| bounded_recovery_text(&name.to_string_lossy(), 100),
    )
}

fn has_unrecovered_suffix(entry: &PendingJournal) -> bool {
    matches!(&entry.state, PendingState::Recoverable(report) if report.damage.is_some())
}

fn pending_restore_request(entry: &PendingJournal) -> Option<RestoreRequest> {
    let PendingState::Recoverable(report) = &entry.state else {
        return None;
    };
    Some(RestoreRequest {
        document: report.document.clone(),
        project_path: report.project_path.clone(),
        journal_path: entry.journal_path.clone(),
        damage: report.damage.clone(),
    })
}

pub(crate) fn partial_restore_notice(damage: &Damage, journal: &Path) -> String {
    format!(
        "Recovered the successful prefix. Work after byte {} could not be replayed. The original journal, including {} unrecovered bytes, is retained at {}.",
        damage.offset,
        damage.ignored_bytes,
        journal.display()
    )
}

fn bounded_recovery_text(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut label: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

fn damage_description(damage: &Damage) -> String {
    format!(
        "Recovery stopped at byte {}: {}. {} trailing byte{} were ignored.",
        damage.offset,
        bounded_recovery_text(&damage.reason, 160),
        damage.ignored_bytes,
        if damage.ignored_bytes == 1 { "" } else { "s" }
    )
}

#[cfg(test)]
#[allow(
    clippy::items_after_test_module,
    reason = "architecture scans require test-only waiting helpers after this module"
)]
mod tests {
    use std::{
        path::PathBuf,
        process::{Command as ProcessCommand, Stdio},
        sync::atomic::{AtomicU64, Ordering},
    };

    use kinewright_core::{
        AssetId, ClipId, Command, Effect, EffectId, Event, Marker, MarkerId, MediaAsset, MediaKind,
        Operation, ParamValue, Rational, TimeCode, Title, Track, TrackId, TrackKind,
    };
    use kinewright_project::journal_file_name;
    use proptest::prelude::*;

    use super::*;

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(1);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "kinewright-recovery-{label}-{}-{}",
                std::process::id(),
                NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn journal(&self) -> PathBuf {
            self.0.join("active.journal")
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn asset(id: u64) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: PathBuf::from(format!("agent-import-{id}.mp4")),
            name: format!("Agent import {id}"),
            duration: TimeCode(300),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    fn representative_commands() -> Vec<JournalCommand> {
        vec![
            JournalCommand::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }),
            // These are the same operation shapes received from the MCP agent path.
            JournalCommand::Do(Operation::AddAsset { asset: asset(1) }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(20),
                source: TimeCode(10)..TimeCode(100),
            }),
            JournalCommand::Do(Operation::AddEffect {
                clip: ClipId(1),
                effect: Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(1),
                    name: "brightness".to_owned(),
                    parameters: std::collections::BTreeMap::default(),
                    keyframes: std::collections::BTreeMap::default(),
                },
            }),
            JournalCommand::Undo,
            JournalCommand::Redo,
            JournalCommand::Undo,
            JournalCommand::Do(Operation::MoveClip {
                clip: ClipId(1),
                to_track: TrackId(1),
                to: TimeCode(40),
            }),
        ]
    }

    fn execute(initial: &Document, commands: &[JournalCommand]) -> Document {
        let core = Core::for_test(initial.clone()).unwrap();
        let mut document = initial.clone();
        for command in commands {
            match core.request(command.clone().into()).unwrap() {
                Event::DocumentChanged { doc, .. } => document = (*doc).clone(),
                Event::OpRejected { error, .. } => panic!("fixture command was rejected: {error}"),
                Event::BatchRejected { error, .. } => {
                    panic!("fixture edit plan was rejected: {error}")
                }
                Event::RevisionConflict {
                    expected, actual, ..
                } => {
                    panic!("fixture revision conflict: expected {expected:?}, actual {actual:?}")
                }
                Event::MutationRefused { reason, .. } => {
                    panic!("recovery replay refused: {reason}")
                }
                Event::QueryResult(_) => panic!("unexpected query result"),
            }
        }
        document
    }

    fn encoded_journal_for(
        project_path: Option<&Path>,
        initial: &Document,
        commands: &[JournalCommand],
    ) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(
            serde_json::to_vec(&JournalHeader {
                _format_version: PROJECT_FORMAT_VERSION,
                project_path: project_path.map(Path::to_path_buf),

                initial_document: Arc::new(initial.clone()),
                initial_history: None,
            })
            .unwrap(),
        );
        bytes.push(b'\n');
        for command in commands {
            bytes.extend(serde_json::to_vec(command).unwrap());
            bytes.push(b'\n');
        }
        bytes
    }

    /// Encode the current unsaved-project journal, whose optional path is omitted.
    fn encoded_journal(initial: &Document, commands: &[JournalCommand]) -> Vec<u8> {
        encoded_journal_for(None, initial, commands)
    }

    #[test]
    #[should_panic(expected = "recovery test rule: supply an explicit recovery directory")]
    fn default_recovery_directory_requires_an_explicit_test_override() {
        let _ = directory();
    }

    #[test]
    fn journal_round_trip_preserves_agent_ops_and_undo_redo_history() {
        let directory = TestDirectory::new("round-trip");
        let initial = Document::default();
        let commands = representative_commands();
        let mut writer = JournalWriter::create(&directory.journal(), None, &initial).unwrap();
        for command in &commands {
            writer.append(command).unwrap();
        }
        drop(writer);

        let Inspection::Recoverable(report) = inspect_path(&directory.journal()) else {
            panic!("expected a recoverable journal");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert!(report.damage.is_none());
        assert_eq!(report.document, execute(&initial, &commands));
    }

    #[test]
    fn replayed_batch_is_one_history_entry() {
        let initial = Document::default();
        let batch = JournalCommand::DoBatch(vec![
            Operation::AddAsset { asset: asset(1) },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            },
        ]);
        let commands = vec![batch, JournalCommand::Undo];
        let Inspection::Recoverable(report) = inspect_bytes(&encoded_journal(&initial, &commands))
        else {
            panic!("complete batch journal must be recoverable");
        };
        assert_eq!(report.recovered_commands, 2);
        assert_eq!(report.document, initial);

        let once = execute(&Document::default(), &[commands[0].clone()]);
        assert!(once.asset(AssetId(1)).is_some());
        assert_eq!(once.tracks.len(), 1);
    }

    #[test]
    fn m13_operations_replay_to_the_exact_document() {
        let initial = Document::default();
        let commands = vec![
            JournalCommand::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }),
            JournalCommand::Do(Operation::AddAsset { asset: asset(1) }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(30),
            }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(60),
                source: TimeCode(30)..TimeCode(60),
            }),
            JournalCommand::Do(Operation::LinkClips {
                clips: vec![ClipId(1), ClipId(2)],
            }),
            JournalCommand::Do(Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(15),
                    label: "Review".to_owned(),
                    color_token: 0,
                },
            }),
            JournalCommand::Do(Operation::MoveMarker {
                marker: MarkerId(1),
                to: TimeCode(20),
            }),
            JournalCommand::Do(Operation::RippleInsertGap {
                track: TrackId(1),
                at: TimeCode(60),
                duration: TimeCode(10),
            }),
            JournalCommand::Do(Operation::UnlinkClips {
                clips: vec![ClipId(2)],
            }),
            JournalCommand::Do(Operation::RippleDeleteClip { clip: ClipId(1) }),
            JournalCommand::Do(Operation::RemoveMarker {
                marker: MarkerId(1),
            }),
        ];
        let expected = execute(&initial, &commands);
        let Inspection::Recoverable(report) = inspect_bytes(&encoded_journal(&initial, &commands))
        else {
            panic!("M13 journal must be recoverable");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, expected);
        assert!(report.damage.is_none());
    }

    #[test]
    fn m14_title_and_inspector_operations_replay_to_the_exact_document() {
        let initial = Document::default();
        let commands = vec![
            JournalCommand::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }),
            JournalCommand::Do(Operation::AddTitle {
                track: TrackId(1),
                at: TimeCode(30),
                duration: TimeCode(90),
                title: Title::default(),
            }),
            JournalCommand::Do(Operation::SetTitleParam {
                clip: ClipId(1),
                name: "text".to_owned(),
                value: ParamValue::Text("Recovered title".to_owned()),
            }),
            JournalCommand::Do(Operation::SetTitleParam {
                clip: ClipId(1),
                name: "fade_in_frames".to_owned(),
                value: ParamValue::Integer(12),
            }),
            JournalCommand::Do(Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(45),
                    label: "Review".to_owned(),
                    color_token: 0,
                },
            }),
            JournalCommand::Do(Operation::SetMarkerParam {
                marker: MarkerId(1),
                name: "label".to_owned(),
                value: ParamValue::Text("Approved".to_owned()),
            }),
            JournalCommand::Undo,
            JournalCommand::Redo,
        ];
        let expected = execute(&initial, &commands);
        let Inspection::Recoverable(report) = inspect_bytes(&encoded_journal(&initial, &commands))
        else {
            panic!("M14 journal must be recoverable");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, expected);
        assert!(report.damage.is_none());
    }

    #[test]
    fn m15_sync_lock_and_cross_track_ripple_replay_to_the_exact_document() {
        let initial = Document::default();
        let commands = vec![
            JournalCommand::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }),
            JournalCommand::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(2),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }),
            JournalCommand::Do(Operation::AddAsset { asset: asset(1) }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(30),
            }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(1),
                at: TimeCode(60),
                source: TimeCode(30)..TimeCode(60),
            }),
            JournalCommand::Do(Operation::AddClip {
                track: TrackId(2),
                asset: AssetId(1),
                at: TimeCode(60),
                source: TimeCode(60)..TimeCode(90),
            }),
            JournalCommand::Do(Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(60),
                    label: "Ripple marker".to_owned(),
                    color_token: 0,
                },
            }),
            JournalCommand::Do(Operation::SetTrackSyncLock {
                track: TrackId(2),
                locked: false,
            }),
            JournalCommand::Do(Operation::RippleInsertGap {
                track: TrackId(1),
                at: TimeCode(60),
                duration: TimeCode(10),
            }),
            JournalCommand::Do(Operation::SetTrackSyncLock {
                track: TrackId(2),
                locked: true,
            }),
            JournalCommand::Do(Operation::RippleDeleteClip { clip: ClipId(1) }),
        ];
        let expected = execute(&initial, &commands);
        let Inspection::Recoverable(report) = inspect_bytes(&encoded_journal(&initial, &commands))
        else {
            panic!("M15 journal must be recoverable");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, expected);
        assert_eq!(
            report.document.clip(ClipId(2)).unwrap().timeline_start,
            TimeCode(40)
        );
        assert_eq!(
            report.document.clip(ClipId(3)).unwrap().timeline_start,
            TimeCode(30)
        );
        assert_eq!(
            report.document.marker(MarkerId(1)).unwrap().position,
            TimeCode(40)
        );
        assert!(report.damage.is_none());
    }

    #[test]
    fn every_truncation_offset_recovers_exactly_the_committed_prefix() {
        let initial = Document::default();
        let commands = representative_commands();
        let bytes = encoded_journal(&initial, &commands);
        let full_parse = parse_journal(&bytes).unwrap();
        let header_end = full_parse.header_end;
        let command_ends: Vec<usize> = full_parse
            .commands
            .iter()
            .map(|command| command.end)
            .collect();

        for cut in 0..=bytes.len() {
            let inspection = inspect_bytes(&bytes[..cut]);
            if cut < header_end {
                assert!(
                    matches!(inspection, Inspection::Unusable),
                    "cut {cut} should not have a complete initial snapshot"
                );
                continue;
            }
            let committed = command_ends.iter().take_while(|end| **end <= cut).count();
            let Inspection::Recoverable(report) = inspection else {
                panic!("cut {cut} should recover its valid prefix");
            };
            assert_eq!(report.recovered_commands, committed, "cut {cut}");
            assert_eq!(
                report.document,
                execute(&initial, &commands[..committed]),
                "cut {cut}"
            );
        }
    }

    #[test]
    fn corruption_stops_at_the_bad_record_and_reports_ignored_bytes() {
        let initial = Document::default();
        let commands = representative_commands();
        let mut bytes = encoded_journal(&initial, &commands);
        let parsed = parse_journal(&bytes).unwrap();
        let corrupt_index = 3;
        let corrupt_offset = parsed.commands[corrupt_index].start;
        bytes[corrupt_offset] = b'!';

        let Inspection::Recoverable(report) = inspect_bytes(&bytes) else {
            panic!("a corrupt command must not hide the valid prefix");
        };
        assert_eq!(report.recovered_commands, corrupt_index);
        assert_eq!(
            report.document,
            execute(&initial, &commands[..corrupt_index])
        );
        let damage = report.damage.expect("corruption must be surfaced");
        assert_eq!(damage.offset, corrupt_offset);
        assert_eq!(damage.ignored_bytes, bytes.len() - corrupt_offset);
        assert!(damage.reason.contains("corrupt"));
    }

    #[test]
    fn recorder_subscribes_to_human_and_agent_core_events() {
        let directory = TestDirectory::new("events");
        let core = Core::for_test(Document::default()).unwrap();
        let runtime_error = Arc::new(Mutex::new(None));
        let mut recorder = Recorder::start(
            &core,
            &directory.journal(),
            None,
            Arc::clone(&runtime_error),
        )
        .unwrap();
        let commands = representative_commands();
        for command in &commands {
            let event = core.request(command.clone().into()).unwrap();
            assert!(matches!(event, Event::DocumentChanged { .. }));
        }
        recorder.flush().unwrap();
        recorder.shutdown().unwrap();

        assert!(lock_unpoisoned(&runtime_error).is_none());
        let Inspection::Recoverable(report) = inspect_path(&directory.journal()) else {
            panic!("expected recorded Core events");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, execute(&Document::default(), &commands));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stalled_journal_preserves_edits_without_retaining_old_documents() {
        use kinewright_core::undo::RoleBounds;

        let directory = TestDirectory::new("stalled");
        let core = Core::for_test_with_bounds(
            Document::default(),
            RoleBounds {
                checkpoint_documents: 0,
                ..RoleBounds::ORDINARY
            },
        )
        .unwrap();
        let runtime_error = Arc::new(Mutex::new(None));
        let mut recorder = Recorder::start(
            &core,
            &directory.journal(),
            None,
            Arc::clone(&runtime_error),
        )
        .unwrap();
        let (entered, at_append) = crossbeam_channel::bounded(1);
        let (resume, release) = crossbeam_channel::bounded::<()>(0);
        let (acknowledge, acknowledged) = crossbeam_channel::bounded(1);
        let hook = Mutex::new(Some(release));
        assert!(
            recorder
                .control
                .send(RecorderControl::AppendHook(
                    Arc::new(move || {
                        if let Some(release) = lock_unpoisoned(&hook).take() {
                            let _ = entered.send(());
                            let _ = release.recv();
                        }
                        Ok(())
                    }),
                    acknowledge,
                ))
                .is_ok()
        );
        acknowledged.recv().unwrap();

        let commands = (1..=80)
            .map(|id| {
                JournalCommand::Do(Operation::AddMarker {
                    marker: Marker {
                        id: MarkerId(id),
                        position: TimeCode(i64::try_from(id).unwrap()),
                        label: format!("marker {id}"),
                        color_token: 0,
                    },
                })
            })
            .collect::<Vec<_>>();
        let (sent, replies) = crossbeam_channel::bounded(1);
        let (revisions, answered_while_stalled) = thread::scope(|scope| {
            let edit = scope.spawn(|| {
                let revisions = commands
                    .iter()
                    .map(|command| {
                        let Event::DocumentChanged { doc, .. } =
                            core.request(command.clone().into()).unwrap()
                        else {
                            panic!("expected an accepted edit");
                        };
                        Arc::downgrade(&doc)
                    })
                    .collect::<Vec<_>>();
                sent.send(()).unwrap();
                revisions
            });
            at_append.recv().unwrap();
            let answered = replies.recv_timeout(CORE_RESPONSE_TIMEOUT).is_ok();
            drop(resume);
            (edit.join().unwrap(), answered)
        });
        let retained = revisions
            .iter()
            .filter(|doc| doc.strong_count() != 0)
            .count();
        recorder.shutdown().unwrap();

        assert!(lock_unpoisoned(&runtime_error).is_none());
        let parsed = parse_journal(&fs::read(directory.journal()).unwrap()).unwrap();
        assert!(parsed.damage.is_none());
        let persisted = parsed.commands.iter().map(|entry| &entry.command);
        assert!(persisted.eq(&commands));
        let Inspection::Recoverable(report) = replay(parsed) else {
            panic!("expected recorded Core events");
        };
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, execute(&Document::default(), &commands));
        println!(
            "stalled journal: {retained} live revisions for {} edits",
            commands.len()
        );
        assert_eq!(retained, 1, "only Core's current revision should be alive");
        assert!(
            answered_while_stalled,
            "Core must reply to every edit while journal IO is stalled"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorder_retries_failed_append_and_keeps_later_edits_ordered() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let directory = TestDirectory::new("failed-append");
        let core = Core::for_test(Document::default()).unwrap();
        let warning = Arc::new(Mutex::new(None));
        let mut recorder =
            Recorder::start(&core, &directory.journal(), None, Arc::clone(&warning)).unwrap();
        let failing = Arc::new(AtomicBool::new(true));
        let fail = Arc::clone(&failing);
        let (entered, at_fault) = crossbeam_channel::bounded(1);
        let (ack, acknowledged) = crossbeam_channel::bounded(1);
        recorder
            .control
            .send(RecorderControl::AppendHook(
                Arc::new(move || {
                    if fail.load(Ordering::Acquire) {
                        let _ = entered.try_send(());
                        return Err(io::Error::other(
                            "fixture sync failed after writing the line",
                        ));
                    }
                    Ok(())
                }),
                ack,
            ))
            .unwrap();
        acknowledged.recv().unwrap();
        let commands = representative_commands();
        core.request(commands[0].clone().into()).unwrap();
        at_fault.recv_timeout(CORE_RESPONSE_TIMEOUT).unwrap();
        let deadline = std::time::Instant::now() + CORE_RESPONSE_TIMEOUT;
        while lock_unpoisoned(&warning).is_none() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(lock_unpoisoned(&warning).is_some());
        let close_error = recorder.shutdown_before(Instant::now()).unwrap_err();
        assert!(close_error.contains("fixture sync failed"));
        for command in &commands[1..] {
            core.request(command.clone().into()).unwrap();
        }
        failing.store(false, Ordering::Release);
        recorder.shutdown().unwrap();
        let parsed = parse_journal(&fs::read(directory.journal()).unwrap()).unwrap();
        assert!(parsed.damage.is_none());
        assert!(
            parsed
                .commands
                .iter()
                .map(|entry| &entry.command)
                .eq(&commands),
            "failed and subsequent commands must be persisted exactly once and in order"
        );
        assert!(lock_unpoisoned(&warning).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorder_shutdown_waits_for_the_actor_to_publish_its_last_edit() {
        let directory = TestDirectory::new("last-journal-edit");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recorder =
            Recorder::start(&core, &directory.journal(), None, Arc::default()).unwrap();
        let resume = core.pause_for_test().unwrap();
        let command = representative_commands().remove(0);
        core.send(command.clone().into()).unwrap();

        let (started, starting) = crossbeam_channel::bounded(1);
        let (done, completed) = crossbeam_channel::bounded(1);
        let early = thread::scope(|scope| {
            scope.spawn(move || {
                started.send(()).unwrap();
                recorder.shutdown().unwrap();
                done.send(()).unwrap();
            });
            starting.recv().unwrap();
            let early = completed.recv_timeout(Duration::from_millis(250)).is_ok();
            drop(resume);
            early
        });
        let parsed = parse_journal(&fs::read(directory.journal()).unwrap()).unwrap();
        assert!(
            parsed
                .commands
                .iter()
                .map(|entry| &entry.command)
                .eq([&command])
        );
        assert!(
            !early,
            "shutdown acknowledged before Core processed the edit"
        );
    }

    #[test]
    #[ignore = "invoked as the deliberately crashing subprocess"]
    fn crash_child_process() {
        let Some(path) = std::env::var_os("KINEWRIGHT_TEST_CRASH_JOURNAL").map(PathBuf::from)
        else {
            return;
        };
        let core = Core::for_test(Document::default()).unwrap();
        let runtime_error = Arc::new(Mutex::new(None));
        let recorder = Recorder::start(&core, &path, None, runtime_error).unwrap();
        for command in representative_commands() {
            let Event::DocumentChanged { .. } = core.request(command.into()).unwrap() else {
                panic!("child command was rejected");
            };
        }
        recorder.flush().unwrap();
        std::process::exit(73);
    }

    #[test]
    fn stale_journal_from_crashed_child_is_detected_and_replayed() {
        let root = kinewright_media::test_support::TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "crash-recovery",
        );
        let state = root.path("state");
        let directory = kinewright_project::default_recovery_directory_with(
            |key| (key == "XDG_STATE_HOME").then(|| state.as_os_str().to_os_string()),
            &root.path("temp"),
        )
        .unwrap();
        let path = directory.join("crashed.journal");
        let output = ProcessCommand::new(std::env::current_exe().unwrap())
            .arg("recovery::tests::crash_child_process")
            .arg("--exact")
            .arg("--ignored")
            .arg("--nocapture")
            .env("KINEWRIGHT_TEST_CRASH_JOURNAL", &path)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(73),
            "crash child failed: stderr:\n{}\nstdout:\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );

        let Inspection::Recoverable(report) = inspect_path(&path) else {
            panic!("parent did not detect the stale journal");
        };
        let commands = representative_commands();
        assert_eq!(report.recovered_commands, commands.len());
        assert_eq!(report.document, execute(&Document::default(), &commands));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]

        #[test]
        fn arbitrary_do_undo_redo_journal_replays_to_exact_final_document(
            actions in prop::collection::vec(0_u8..10, 0..80),
        ) {
            let initial = Document::default();
            let mut commands = Vec::with_capacity(actions.len());
            let mut next_asset = 1_u64;
            let mut next_track = 1_u64;
            for action in actions {
                let command = match action {
                    0..=4 => {
                        let id = next_asset;
                        next_asset += 1;
                        JournalCommand::Do(Operation::AddAsset { asset: asset(id) })
                    }
                    5 => {
                        let id = next_track;
                        next_track += 1;
                        JournalCommand::Do(Operation::AddTrack {
                            track: Track {
                                id: TrackId(id),
                                kind: TrackKind::Video,
                                name: None,
                                sync_lock: true,
                                clips: Vec::new(),
                            },
                        })
                    }
                    6 | 7 => JournalCommand::Undo,
                    _ => JournalCommand::Redo,
                };
                commands.push(command);
            }
            let expected = execute(&initial, &commands);
            let bytes = encoded_journal(&initial, &commands);
            let Inspection::Recoverable(report) = inspect_bytes(&bytes) else {
                prop_assert!(false, "a complete generated journal must be recoverable");
                return Ok(());
            };
            prop_assert_eq!(report.recovered_commands, commands.len());
            prop_assert!(report.damage.is_none());
            prop_assert_eq!(report.document, expected);
        }
    }

    #[test]
    fn covered_close_removes_only_this_sessions_journal() {
        let directory = TestDirectory::new("covered-close");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_in(directory.0.clone(), &core, None);
        let path = recovery.path.clone();
        assert!(path.is_file());
        assert!(recovery.close_legacy(true));
        assert!(!path.exists());
    }

    /// A copy of the journal's descriptor, as a child holds between its fork
    /// and its `exec`, must not keep an ended recorder's journal locked.
    #[cfg(unix)]
    #[test]
    fn s4b_c6_ended_journal_unlocks_past_a_descriptor_copy() {
        let directory = TestDirectory::new("journal-dup");
        let path = directory.journal();
        let writer = JournalWriter::create(&path, None, &Document::default()).unwrap();
        let copy = writer.file.try_clone().unwrap();
        drop(writer);
        let next = kinewright_project::legacy_io::lock_journal(&fs::File::open(&path).unwrap());
        drop(copy);
        assert!(next.is_ok(), "C6_JOURNAL_HELD_BY_COPY: {next:?}");
    }

    #[test]
    fn a_stale_journal_goes_pending_while_the_new_session_journals_elsewhere() {
        let directory = TestDirectory::new("header-only");
        let stale = directory.0.join("unsaved-1.journal");
        drop(JournalWriter::create(&stale, None, &Document::default()).unwrap());
        let core = Core::for_test(Document::default()).unwrap();

        let recovery = Recovery::start_in(directory.0.clone(), &core, None);
        assert_eq!(recovery.pending.len(), 1);
        assert!(matches!(
            &recovery.pending[0].state,
            PendingState::Recoverable(RecoveryReport {
                recovered_commands: 0,
                ..
            })
        ));
        assert!(recovery.journal.recorder().is_some());
        assert_ne!(recovery.path, stale);
        assert!(stale.is_file());
        drop(recovery);
        assert!(stale.is_file(), "unresolved recovery must survive shutdown");
    }

    #[test]
    fn attached_session_does_not_duplicate_startup_restore_decisions() {
        let directory = TestDirectory::new("attached-no-scan");
        let stale = directory.0.join("unsaved-1.journal");
        drop(JournalWriter::create(&stale, None, &Document::default()).unwrap());
        let core = Core::for_test(Document::default()).unwrap();

        let recovery = Recovery::start_attached_in(directory.0.clone(), &core, None);
        assert!(recovery.pending.is_empty());
        assert_ne!(recovery.path, stale);
        assert!(stale.is_file());
    }

    #[test]
    fn startup_restore_decisions_can_move_to_the_next_session() {
        let directory = TestDirectory::new("pending-transfer");
        let stale = directory.0.join("unsaved-1.journal");
        drop(JournalWriter::create(&stale, None, &Document::default()).unwrap());
        let first_core = Core::for_test(Document::default()).unwrap();
        let next_core = Core::for_test(Document::default()).unwrap();
        let mut first = Recovery::start_in(directory.0.clone(), &first_core, None);
        let mut next = Recovery::start_attached_in(directory.0.clone(), &next_core, None);

        first.move_pending_to(&mut next);

        assert!(first.pending.is_empty());
        assert_eq!(next.pending.len(), 1);
        assert_eq!(next.pending[0].journal_path, stale);
    }

    #[test]
    fn successful_save_checkpoint_discards_pre_save_commands_and_adopts_the_name() {
        let directory = TestDirectory::new("checkpoint");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_in(directory.0.clone(), &core, None);
        let unsaved_path = recovery.path.clone();
        let first = JournalCommand::Do(Operation::AddAsset { asset: asset(1) });
        let _ = core.request(Command::from(first)).unwrap();
        recovery.journal.recorder().unwrap().flush().unwrap();
        let project = directory.0.join("My Video.kinewright");
        recovery.checkpoint(&core, Some(&project));

        assert_ne!(recovery.path, unsaved_path);
        assert!(!unsaved_path.exists());
        let second = JournalCommand::Do(Operation::AddAsset { asset: asset(2) });
        let _ = core.request(Command::from(second)).unwrap();
        recovery.journal.recorder().unwrap().flush().unwrap();
        let Inspection::Recoverable(report) = inspect_path(&recovery.path) else {
            panic!("expected checkpoint journal");
        };
        assert_eq!(report.recovered_commands, 1);
        // G5: new headers persist the absolute canonical identity.
        assert_eq!(
            report.project_path.as_deref(),
            Some(
                canonical_project_identity(&project)
                    .expect("the identity resolves")
                    .as_path()
            )
        );
        assert!(report.document.asset(AssetId(1)).is_some());
        assert!(report.document.asset(AssetId(2)).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_after_a_failed_journal_handoff_releases_both_project_claims() {
        for covered in [true, false] {
            let directory = TestDirectory::new("handoff-claims");
            let core = Core::for_test(Document::default()).unwrap();
            let first = directory.0.join("First.kinewright");
            let copy = directory.0.join("Copy.kinewright");
            let saved =
                kinewright_project::serialize_project_document(&Document::default()).unwrap();
            fs::write(&first, &saved).unwrap();
            fs::write(&copy, &saved).unwrap();
            let mut recovery =
                Recovery::start_attached_in(directory.0.clone(), &core, Some(&first));
            let journal = recovery.path.clone();
            let original = recovery.writer().unwrap();
            let first_claim = original.discovery.clone();
            FAIL_NEXT_HEADER.set(true);
            recovery.checkpoint(&core, Some(&copy));
            original.release_if_last();
            let copy_claim = recovery.writer().unwrap().discovery.clone();
            assert_ne!(first_claim, copy_claim);
            assert!(recovery.runtime_warning().is_some());
            assert!(first_claim.exists() && copy_claim.exists());
            assert!(recovery.close_legacy(covered));
            assert_eq!(journal.is_file(), !covered);
            assert!(!copy_claim.exists());
            assert!(
                !first_claim.exists(),
                "closing left a false reclaim for First"
            );
        }
    }

    #[test]
    fn jh_save_header_failure_keeps_recording_beyond_the_saved_cut() {
        let directory = TestDirectory::new("handoff-header");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_attached_in(directory.0.clone(), &core, None);
        let old = recovery.path.clone();
        let project = directory.0.join("Saved.kinewright");
        let saved = kinewright_project::serialize_project_document(&Document::default()).unwrap();
        fs::write(&project, saved).unwrap();
        core.request(Command::Do(Operation::AddAsset { asset: asset(1) }))
            .unwrap();
        FAIL_NEXT_HEADER.set(true);
        recovery.checkpoint(&core, Some(&project));
        assert!(recovery.runtime_warning().is_some());
        assert!(
            old.is_file(),
            "failed successor creation erased the only copy of an accepted edit"
        );
        core.request(Command::Do(Operation::AddAsset { asset: asset(2) }))
            .unwrap();
        recovery.journal.recorder().unwrap().flush().unwrap();
        let doc = recovered_document_at(&old);
        assert_eq!(doc.media_pool.len(), 2);
        assert!(doc.asset(AssetId(1)).is_some() && doc.asset(AssetId(2)).is_some());

        let (stalled, wait) = JournalPause::new();
        let wait = Mutex::new(Some(wait));
        recovery.set_append_hook(Arc::new(move || {
            if let Some(wait) = lock_unpoisoned(&wait).take() {
                wait();
            }
        }));
        core.request(Command::Do(Operation::AddAsset { asset: asset(3) }))
            .unwrap();
        stalled.wait();
        at_drain_timeout(Duration::from_millis(10), || {
            recovery.checkpoint(&core, Some(&project));
        });
        assert!(old.is_file());
        assert_ne!(recovery.path, old);
        let Event::DocumentChanged { doc: live, .. } = core
            .request(Command::Do(Operation::AddAsset { asset: asset(4) }))
            .unwrap()
        else {
            panic!("the successor must admit the next edit");
        };
        recovery.journal.recorder().unwrap().flush().unwrap();
        let successor = recovered_document_at(&recovery.path);
        assert_eq!(&successor, live.as_ref());
        assert_eq!(successor.media_pool.len(), 4);
        stalled.resume();
        recovery.stop_for_studio();
        assert!(!old.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn jh_studio_drain_timeout_returns_with_the_old_recorder_live() {
        let directory = TestDirectory::new("handoff-studio");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_attached_in(directory.0.clone(), &core, None);
        let journal = recovery.path.clone();
        let (stalled, wait) = JournalPause::new();
        let wait = Mutex::new(Some(wait));
        recovery.set_append_hook(Arc::new(move || {
            if let Some(wait) = lock_unpoisoned(&wait).take() {
                wait();
            }
        }));
        core.request(Command::Do(Operation::AddAsset { asset: asset(1) }))
            .unwrap();
        stalled.wait();

        let (send, stopped) = crossbeam_channel::bounded(1);
        let worker = thread::spawn(move || {
            at_drain_timeout(Duration::from_millis(10), || {
                recovery.stop_for_studio();
            });
            send.send(recovery)
                .unwrap_or_else(|_| panic!("missing recovery receiver"));
        });
        let timely = stopped.recv_timeout(Duration::from_millis(500));
        stalled.resume();
        worker.join().unwrap();
        let recovery =
            timely.expect("Studio must report a stalled journal without joining its writer");
        core.request(Command::Do(Operation::AddAsset { asset: asset(2) }))
            .unwrap();
        recovery.journal.recorder().unwrap().flush().unwrap();
        let doc = recovered_document_at(&journal);
        assert!(doc.asset(AssetId(1)).is_some() && doc.asset(AssetId(2)).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn jh_stalled_writer_refuses_before_mutation_when_pending_bytes_fill() {
        let directory = TestDirectory::new("handoff-budget");
        let core = Core::for_test(Document::default()).unwrap();
        let recovery = Recovery::start_attached_in(directory.0.clone(), &core, None);
        let (stalled, wait) = JournalPause::new();
        let wait = Mutex::new(Some(wait));
        recovery.set_append_hook(Arc::new(move || {
            if let Some(wait) = lock_unpoisoned(&wait).take() {
                wait();
            }
        }));
        core.request(Command::Do(Operation::AddMarker {
            marker: Marker {
                id: MarkerId(1),
                position: TimeCode::ZERO,
                label: String::new(),
                color_token: 0,
            },
        }))
        .unwrap();
        stalled.wait();
        let attempt = |index| {
            Command::Do(Operation::SetMarkerParam {
                marker: MarkerId(1),
                name: "label".into(),
                value: kinewright_core::ParamValue::Text(format!(
                    "{index:03}{}",
                    "x".repeat(128 * 1024)
                )),
            })
        };
        let mut refusal = None;
        for index in 1..=40 {
            let before = core.change_id().unwrap();
            if let Err(error) = core.request(attempt(index)) {
                refusal = Some((index, before, core.change_id().unwrap(), error.to_string()));
                break;
            }
        }
        stalled.resume();
        recovery.journal.recorder().unwrap().flush().unwrap();
        let (index, before, after, message) =
            refusal.expect("five MiB of undrained commands must fill the journal queue");
        println!(
            "Journal budget refused edit {index} after {} queued label edits",
            index - 1
        );
        assert_eq!(after, before);
        assert!(message.contains("journal"), "{message}");
        let doc = recovered_document_at(recovery.journal_path());
        assert!(
            doc.markers[0]
                .label
                .starts_with(&format!("{:03}", index - 1))
        );
        core.request(attempt(index)).unwrap();
        recovery.journal.recorder().unwrap().flush().unwrap();
        assert!(
            recovered_document_at(recovery.journal_path()).markers[0]
                .label
                .starts_with(&format!("{index:03}"))
        );
    }

    #[test]
    fn journal_names_are_stable_readable_and_collision_proof() {
        let first = journal_file_name(Path::new("C:/videos/My Video (final).kinewright"));
        let again = journal_file_name(Path::new("C:/videos/My Video (final).kinewright"));
        assert_eq!(first, again, "names must be deterministic across runs");
        assert!(first.starts_with("MyVideofinal-"));
        assert!(first.ends_with(".journal"));
        let elsewhere = journal_file_name(Path::new("D:/other/My Video (final).kinewright"));
        assert_ne!(
            first, elsewhere,
            "same stem, different path, different hash"
        );
    }

    #[test]
    fn allocation_never_truncates_pending_data_and_keeps_unsaved_names() {
        let directory = Path::new("recovery");
        let project = Path::new("C:/videos/cut.kinewright");
        let base = directory.join(journal_file_name(project));
        let placeholder = directory.join("uninitialized.journal");

        // Free name: taken directly.
        assert_eq!(
            allocate_journal_path(directory, Some(project), &placeholder, &[]),
            base
        );
        let reserved = [base.as_path()];
        let suffixed = allocate_journal_path(directory, Some(project), &placeholder, &reserved);
        assert_ne!(suffixed, base);
        assert!(suffixed.to_string_lossy().ends_with("-2.journal"));

        // An unsaved project keeps its current journal across baselines...
        let current = directory.join("unsaved-3.journal");
        assert_eq!(
            allocate_journal_path(directory, None, &current, &[]),
            current
        );
        // ...unless that name now belongs to pending crash data.
        let reserved = [current.as_path()];
        let moved = allocate_journal_path(directory, None, &current, &reserved);
        assert_ne!(moved, current);
        assert!(
            moved
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("unsaved-")
        );
    }

    #[test]
    fn saved_project_allocation_avoids_an_active_existing_journal() {
        let directory = TestDirectory::new("active-saved-collision");
        let project = directory.0.join("cut.kinewright");
        let base = directory.0.join(journal_file_name(&project));
        fs::write(&base, b"active").unwrap();
        let placeholder = directory.0.join("uninitialized.journal");

        let allocated = allocate_journal_path(&directory.0, Some(&project), &placeholder, &[]);
        assert_ne!(allocated, base);
        assert!(allocated.to_string_lossy().ends_with("-2.journal"));
    }

    #[test]
    fn scan_reads_identity_from_every_journal_and_restores_consume_them() {
        let directory = TestDirectory::new("scan");
        let project = directory.0.join("Interview.kinewright");
        let commands = representative_commands();
        fs::write(
            directory.0.join("Interview-abc.journal"),
            encoded_journal_for(Some(&project), &Document::default(), &commands),
        )
        .unwrap();
        drop(
            JournalWriter::create(
                &directory.0.join("unsaved-1.journal"),
                None,
                &Document::default(),
            )
            .unwrap(),
        );
        fs::write(directory.0.join("notes.txt"), b"not a journal").unwrap();

        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_in(directory.0.clone(), &core, None);
        assert_eq!(recovery.pending.len(), 2);
        let saved = recovery
            .pending
            .iter()
            .find(|entry| entry.project_path.is_some())
            .expect("the saved project's journal carries its identity");
        assert_eq!(saved.project_path.as_deref(), Some(project.as_path()));
        let PendingState::Recoverable(report) = &saved.state else {
            panic!("the saved project's journal must be recoverable");
        };
        assert_eq!(report.recovered_commands, commands.len());

        let journal_path = saved.journal_path.clone();
        recovery.consume_pending(&journal_path);
        assert_eq!(recovery.pending.len(), 1);
        assert!(!journal_path.exists());
        assert!(
            !kinewright_project::discovery_path_for_project(Some(&project))
                .unwrap()
                .exists(),
            "retiring a journal left a false reclaim"
        );
    }

    #[test]
    fn a_journal_changed_after_scan_keeps_its_contents_but_no_temporary_claim() {
        let directory = TestDirectory::new("changed-after-scan");
        let project = directory.0.join("Interview.kinewright");
        let journal = directory.journal();
        let bytes = encoded_journal_for(Some(&project), &Document::default(), &[]);
        fs::write(&journal, bytes).unwrap();
        let entries = scan_directory(&directory.0);
        let recovery = Recovery::read_only();
        fs::write(&journal, b"other data").unwrap();
        let error = recovery.try_remove_pending(&entries[0]).unwrap_err();
        assert!(error.contains("changed after the recovery scan"), "{error}");
        assert_eq!(fs::read(&journal).unwrap(), b"other data");
        assert!(
            !kinewright_project::discovery_path_for_project(Some(&project))
                .unwrap()
                .exists(),
            "refused retirement left a false reclaim"
        );
    }

    #[test]
    fn journals_that_hold_no_work_are_retired_and_the_rest_are_still_offered() {
        let directory = TestDirectory::new("retire-untouched");
        let project = directory.0.join("Interview.kinewright");
        let blank = Document::default();
        let imported = Document {
            markers: vec![Marker {
                id: kinewright_core::MarkerId(1),
                position: TimeCode(0),
                label: "Only in the journal".to_owned(),
                color_token: 0,
            }],
            ..Document::default()
        };
        let journal = |name: &str| directory.0.join(name);
        let create = |name: &str, path: Option<&Path>, document: &Document| {
            drop(JournalWriter::create(&journal(name), path, document).unwrap());
        };
        create("blank.journal", None, &blank);
        create("content-without-commands.journal", None, &imported);
        create("matches-its-file.journal", Some(&project), &blank);
        create("differs-from-its-file.journal", Some(&project), &imported);
        create(
            "file-is-gone.journal",
            Some(&directory.0.join("Gone.kinewright")),
            &blank,
        );
        fs::write(
            journal("edited.journal"),
            encoded_journal_for(None, &blank, &representative_commands()),
        )
        .unwrap();
        fs::write(journal("unreadable.journal"), b"not a journal").unwrap();

        let core = Core::for_test(blank.clone()).unwrap();
        let mut recovery = Recovery::start_in(directory.0.clone(), &core, None);
        assert_eq!(recovery.pending.len(), 7);
        recovery.retire_untouched(|path| match path {
            None => Some(blank.clone()),
            Some(path) => (path == project).then(|| blank.clone()),
        });

        let mut offered = recovery
            .pending
            .iter()
            .map(|entry| entry.journal_path.file_stem().unwrap().to_str().unwrap())
            .collect::<Vec<_>>();
        offered.sort_unstable();
        assert_eq!(
            offered,
            [
                "content-without-commands",
                "differs-from-its-file",
                "edited",
                "file-is-gone",
                "unreadable",
            ]
        );
        assert!(!journal("blank.journal").exists());
        assert!(!journal("matches-its-file.journal").exists());
        for name in offered {
            assert!(journal(&format!("{name}.journal")).exists(), "{name}");
        }
        assert_eq!(recovery.runtime_warning(), None);
    }

    fn recovery_frame(
        ctx: &egui::Context,
        recovery: &mut Recovery,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                recovery.show_dialog(ui.ctx());
            },
        )
    }

    fn painted_label_center(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        fn center(shape: &egui::epaint::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                egui::epaint::Shape::Vec(shapes) => {
                    shapes.iter().find_map(|shape| center(shape, label))
                }
                _ => None,
            }
        }
        output
            .shapes
            .iter()
            .find_map(|shape| center(&shape.shape, label))
            .unwrap_or_else(|| panic!("missing painted label {label:?}"))
    }

    #[test]
    fn astra_review2_startup_counts_kept_recordings_past_the_display_limit() {
        let root = kinewright_media::test_support::TempDirectory::new("quit-recording-overflow");
        let directory = root.path("recordings").join("Project 1");
        fs::create_dir_all(&directory).unwrap();
        for index in 1..=35 {
            let take = directory.join(format!("Recording {index}.wav"));
            fs::write(&take, [1]).unwrap();
            remember_quit_recording(&take).unwrap();
        }
        let mut recovery = Recovery::read_only();
        recovery.load_quit_recordings(root.root());
        let ctx = egui::Context::default();
        let _ = recovery_frame(&ctx, &mut recovery, vec![]);
        let output = recovery_frame(&ctx, &mut recovery, vec![]);
        painted_label_center(&output, "3 more kept recordings");
    }

    struct JournalPause {
        entered: Receiver<()>,
        release: Sender<()>,
    }

    impl JournalPause {
        const TIMEOUT: Duration = Duration::from_secs(30);

        fn new() -> (Self, impl Fn() + Send + 'static) {
            let (announce, entered) = crossbeam_channel::bounded(0);
            let (release, resume) = crossbeam_channel::bounded(0);
            (Self { entered, release }, move || {
                announce
                    .send_timeout((), Self::TIMEOUT)
                    .expect("the test awaits the hook");
                resume
                    .recv_timeout(Self::TIMEOUT)
                    .expect("the test releases the hook");
            })
        }

        fn wait(&self) {
            self.entered
                .recv_timeout(Self::TIMEOUT)
                .expect("the journal reached the hook");
        }

        fn resume(&self) {
            self.release
                .send_timeout((), Self::TIMEOUT)
                .expect("the journal is paused");
        }
    }

    fn click_journal_discard(recovery: &mut Recovery) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut frame = |events| recovery_frame(&ctx, recovery, events);
        let _ = frame(vec![]);
        let _ = frame(vec![]);
        let target = painted_label_center(&frame(vec![]), "Discard");
        let click = |pressed| egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(vec![egui::Event::PointerMoved(target), click(true)]);
        let _ = frame(vec![click(false)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recorder_cleanup_cannot_free_a_name_held_by_discard() {
        let dir = TestDirectory::new("discard-holds-journal");
        let core = Core::for_test(Document::default()).unwrap();
        let mut a = Recovery::start_attached_in(dir.0.clone(), &core, None);
        let path = dir.0.join("unsaved-1.journal");
        assert_eq!(a.journal_path(), path);
        let original = fs::read(&path).unwrap();
        let mut b = Recovery::read_only();
        b.capture_pending_for_test(&path);

        let (stopped, after_stop) = JournalPause::new();
        let (checked, before_unlink) = JournalPause::new();
        thread::scope(|scope| {
            let a = scope.spawn(move || {
                AFTER_RECORDER_STOP.set(Some(Box::new(after_stop)));
                a.close();
            });
            stopped.wait();
            let b_worker = scope.spawn(move || {
                kinewright_project::io_observer::at_barrier(
                    "journal_before_unlink",
                    before_unlink,
                    || click_journal_discard(&mut b),
                );
                b
            });
            checked.wait();
            stopped.resume();
            a.join().unwrap();
            let after_cleanup = fs::read(&path);
            let c = JournalWriter::create(&path, None, &Document::default());
            checked.resume();
            let b = b_worker.join().unwrap();

            assert_eq!(
                after_cleanup.ok().as_deref(),
                Some(original.as_slice()),
                "HX_T5_A_LEAVES_B_LOCKED_JOURNAL"
            );
            assert!(c.is_err(), "C cannot create A's name while B holds it");
            assert!(b.pending.is_empty());
            assert!(!path.exists(), "B removed A's file");
            let _successor = JournalWriter::create(&path, None, &Document::default()).unwrap();
            let successor = fs::read(&path).unwrap();
            drop(b);
            assert_eq!(
                fs::read(&path).unwrap(),
                successor,
                "B leaves C's later journal"
            );
        });
    }

    #[test]
    fn discard_keeps_its_row_while_recorder_cleanup_holds_the_journal() {
        let dir = TestDirectory::new("cleanup-holds-journal");
        let core = Core::for_test(Document::default()).unwrap();
        let mut a = Recovery::start_attached_in(dir.0.clone(), &core, None);
        let path = dir.0.join("unsaved-1.journal");
        let original = fs::read(&path).unwrap();
        let mut b = Recovery::read_only();
        b.capture_pending_for_test(&path);

        let (checked, before_unlink) = JournalPause::new();
        thread::scope(|scope| {
            let a = scope.spawn(move || {
                kinewright_project::io_observer::at_barrier(
                    "journal_before_unlink",
                    before_unlink,
                    || a.close(),
                );
            });
            checked.wait();
            click_journal_discard(&mut b);
            let during_cleanup = fs::read(&path);
            checked.resume();
            a.join().unwrap();

            assert_eq!(b.pending.len(), 1, "B's refused discard keeps the row");
            assert_eq!(during_cleanup.unwrap(), original);
            assert!(!path.exists(), "A removes its own journal");
            click_journal_discard(&mut b);
            assert!(
                b.pending.is_empty(),
                "an already gone journal clears silently"
            );
            assert!(lock_unpoisoned(&b.runtime_error).is_none());
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn delayed_recorder_cleanup_leaves_a_successor_at_the_same_name() {
        let dir = TestDirectory::new("cleanup-sees-successor");
        let core = Core::for_test(Document::default()).unwrap();
        let mut a = Recovery::start_attached_in(dir.0.clone(), &core, None);
        let path = dir.0.join("unsaved-1.journal");
        let mut b = Recovery::read_only();
        b.capture_pending_for_test(&path);

        let (stopped, after_stop) = JournalPause::new();
        thread::scope(|scope| {
            let a = scope.spawn(move || {
                AFTER_RECORDER_STOP.set(Some(Box::new(after_stop)));
                a.close();
            });
            stopped.wait();
            click_journal_discard(&mut b);
            let successor = Document {
                resolution: (800, 600),
                ..Document::default()
            };
            drop(JournalWriter::create(&path, None, &successor).unwrap());
            let bytes = fs::read(&path).unwrap();
            stopped.resume();
            a.join().unwrap();

            assert!(b.pending.is_empty());
            assert_eq!(
                fs::read(&path).unwrap(),
                bytes,
                "A's late cleanup leaves C's file"
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn checkpoint_records_to_a_fresh_name_if_retirement_is_contended() {
        let dir = TestDirectory::new("checkpoint-held-journal");
        let core = Core::for_test(Document::default()).unwrap();
        let mut recovery = Recovery::start_attached_in(dir.0.clone(), &core, None);
        let old = dir.0.join("unsaved-1.journal");
        let original = fs::read(&old).unwrap();

        let (stopped, after_stop) = JournalPause::new();
        let worker = thread::spawn(move || {
            AFTER_RECORDER_STOP.set(Some(Box::new(after_stop)));
            recovery.checkpoint(&core, None);
            (recovery, core)
        });
        stopped.wait();
        let _other_owner = LockedJournal::open_for_removal(&old).unwrap();
        stopped.resume();
        let (recovery, core) = worker.join().unwrap();

        assert_eq!(fs::read(&old).unwrap(), original);
        assert_eq!(recovery.journal_path(), dir.0.join("unsaved-2.journal"));
        let command = representative_commands().into_iter().next().unwrap();
        assert!(matches!(
            core.request(command.into()).unwrap(),
            Event::DocumentChanged { .. }
        ));
        recovery
            .journal
            .recorder()
            .expect("the new baseline records")
            .flush()
            .unwrap();
        assert!(lock_unpoisoned(&recovery.runtime_error).is_none());
        let Inspection::Recoverable(report) = inspect_path(recovery.journal_path()) else {
            panic!("the new baseline journal can be replayed");
        };
        assert_eq!(report.recovered_commands, 1);
    }

    #[test]
    fn spawn_refused_journal_survives_bulk_discard() {
        let dir = TestDirectory::new("unreadable-group");
        let readable = dir.0.join("readable.journal");
        let good = encoded_journal(&Document::default(), &[]);
        fs::write(&readable, &good).unwrap();
        // Scan this valid journal before the readable control so only its Core spawn is refused.
        let unchecked = dir.0.join("a-unchecked.journal");
        let unchecked_bytes = encoded_journal(&Document::default(), &representative_commands());
        fs::write(&unchecked, &unchecked_bytes).unwrap();
        let unreadable =
            ["old.journal", "empty.journal", "bad.journal"].map(|name| dir.0.join(name));
        for (path, bytes) in unreadable.iter().zip([b"OLD\n".as_slice(), b"", b"bad\n"]) {
            fs::write(path, bytes).unwrap();
        }
        let mut recovery = Recovery::read_only();
        REFUSE_NEXT_REPLAY_SPAWN.set(true);
        recovery.pending = scan_directory(&dir.0);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut frame = |events| recovery_frame(&ctx, &mut recovery, events);
        let _ = frame(vec![]);
        let _ = frame(vec![]);
        let output = frame(vec![]);
        let labels = crate::theme::painted_text(&output);
        let count = |label| labels.iter().filter(|item| item.as_str() == label).count();
        let target = painted_label_center(&output, "Discard unreadable files");
        let click = |pressed| egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(vec![egui::Event::PointerMoved(target), click(true)]);
        let _ = frame(vec![click(false)]);
        assert_eq!(
            fs::read(&unchecked).ok().as_deref(),
            Some(unchecked_bytes.as_slice()),
            "HX_T5_UNCHECKED_SURVIVES_BULK_DISCARD"
        );
        assert_eq!(count("Unsaved project"), 1);
        assert_eq!(count("3 recovery files can't be read."), 1);
        assert_eq!(
            count(
                "1 recovery file couldn't be checked this time. It is kept and will be checked again when Kinewright next starts."
            ),
            1
        );
        assert_eq!(count("Restore"), 1);
        assert_eq!(count("Discard"), 1);
        assert_eq!(count("Discard unreadable files"), 1);
        assert_eq!(recovery.pending.len(), 2);
        assert!(recovery.pending.iter().any(|entry| {
            entry.journal_path == unchecked
                && matches!(&entry.state, PendingState::Unchecked(reason)
                if reason.starts_with("Couldn't start replaying the recovery file: "))
        }));
        assert_eq!(fs::read(&readable).unwrap(), good);
        assert!(unreadable.iter().all(|path| !path.exists()));
    }

    #[test]
    fn ok_dismisses_unchecked_journals_for_this_session() {
        for keep_readable in [true, false] {
            let dir = TestDirectory::new("dismiss-unchecked");
            let unchecked = dir.0.join("a-unchecked.journal");
            let bytes = encoded_journal(&Document::default(), &representative_commands());
            fs::write(&unchecked, &bytes).unwrap();
            let readable = dir.0.join("readable.journal");
            if keep_readable {
                fs::write(&readable, encoded_journal(&Document::default(), &[])).unwrap();
            }

            let mut recovery = Recovery::read_only();
            REFUSE_NEXT_REPLAY_SPAWN.set(true);
            recovery.pending = scan_directory(&dir.0);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut frame = |events| recovery_frame(&ctx, &mut recovery, events);
            let _ = frame(vec![]);
            let _ = frame(vec![]);
            let target = painted_label_center(&frame(vec![]), "OK");
            let click = |pressed| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = frame(vec![egui::Event::PointerMoved(target), click(true)]);
            let _ = frame(vec![click(false)]);
            let labels = crate::theme::painted_text(&frame(vec![]));

            assert_eq!(
                recovery.pending.len(),
                usize::from(keep_readable),
                "HX_T5_OK_CLEARS_UNCHECKED"
            );
            assert_eq!(fs::read(&unchecked).unwrap(), bytes);
            assert!(!labels.iter().any(|label| label == "OK"));
            assert_eq!(
                labels.iter().any(|label| label == "Recover unsaved work?"),
                keep_readable
            );
            if keep_readable {
                let entry = &recovery.pending[0];
                assert_eq!(entry.journal_path, readable);
                assert!(matches!(entry.state, PendingState::Recoverable(_)));
                assert!(labels.iter().any(|label| label == "Restore"));
            }
        }
    }

    #[test]
    fn unchecked_hover_lists_files_and_reasons_in_the_recovery_folder() {
        let dir = TestDirectory::new("unchecked-hover");
        let mut recovery = Recovery::read_only();
        recovery.pending = (1..=16)
            .map(|n| PendingJournal {
                directory: None,
                sha256: None,
                journal_path: dir.0.join(format!("edit-{n:02}.journal")),
                project_path: None,
                state: PendingState::Unchecked(format!("Read failed ({n})")),
            })
            .collect();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut frame = |events| recovery_frame(&ctx, &mut recovery, events);
        let _ = frame(vec![]);
        let _ = frame(vec![]);
        let output = frame(vec![]);
        let row = painted_label_center(
            &output,
            "16 recovery files couldn't be checked this time. They are kept and will be checked again when Kinewright next starts.",
        );
        let _ = frame(vec![egui::Event::PointerMoved(row)]);
        let output = frame(vec![]);
        let labels = crate::theme::painted_text(&output);
        assert!(labels.contains(&format!("Recovery folder  {}", dir.0.display())));
        assert!(
            labels
                .iter()
                .any(|label| label == "edit-01.journal  Read failed (1)")
        );
        assert!(
            labels
                .iter()
                .all(|label| label != "edit-16.journal  Read failed (16)")
        );

        let first_file = painted_label_center(&output, "edit-01.journal  Read failed (1)");
        let _ = frame(vec![egui::Event::PointerMoved(first_file)]);
        for _ in 0..6 {
            let _ = frame(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -350.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let labels = crate::theme::painted_text(&frame(vec![]));
        assert!(
            labels
                .iter()
                .any(|label| label == "edit-16.journal  Read failed (16)"),
            "scroll did not reach the last unchecked file: {labels:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_refused_journal_is_unchecked_and_kept() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TestDirectory::new("read-refused");
        let journal = dir.journal();
        let bytes = encoded_journal(&Document::default(), &[]);
        fs::write(&journal, &bytes).unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o000)).unwrap();
        let Err(error) = fs::read(&journal) else {
            eprintln!("NOT RUN: this process can read a recovery file with mode 000");
            return;
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let mut recovery = Recovery::read_only();
        recovery.pending = scan_directory(&dir.0);
        let [entry] = recovery.pending.as_slice() else {
            panic!("expected one pending journal");
        };
        assert_eq!(entry.journal_path, journal);
        assert!(matches!(&entry.state, PendingState::Unchecked(reason)
            if reason.starts_with("Couldn't read the recovery file: ")));
        assert!(!recovery.remove_pending(entry));
        assert!(lock_unpoisoned(&recovery.runtime_error).is_none());
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&journal).unwrap(), bytes);
    }

    /// Item 23: both recovery modals note damage-only. The constructors
    /// shape code/subject/tag/transient; the headless dialog reports
    /// damage renders — and a clean prompt reports none, because the
    /// normal prompt has no constructor (`IN2B` §7 rule 6).
    #[test]
    fn in2b_both_recovery_modals_note_damage_only() {
        let revision = TimelineRevision(7);
        let damage = recovery_damage_observation("stopped at byte 12", revision);
        assert_eq!(
            damage.code,
            IncidentCode::Label(LabelIncident::RecoveryDamage)
        );
        assert_eq!(damage.subject, IncidentSubject::Project);
        assert_eq!(damage.observed, "Recovery: stopped at byte 12");
        assert!(damage.transient);
        let unavailable = recovery_unavailable_observation("no directory", revision);
        assert_eq!(
            unavailable.code,
            IncidentCode::Label(LabelIncident::RecoveryUnavailable)
        );
        assert_eq!(unavailable.subject, IncidentSubject::Project);
        assert_eq!(unavailable.observed, "Recovery: no directory");
        assert!(unavailable.transient);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        // One headless frame per dialog: the pass initialises the font
        // system the labels lay out against.
        let drive = |dialog: &mut Recovery| {
            ctx.begin_pass(egui::RawInput::default());
            let outcome = dialog.show_dialog(&ctx);
            let _ = ctx.end_pass();
            outcome
        };
        let idle = || Recovery {
            authority: None,
            directory_owner: None,
            directory: Some(PathBuf::from("recovery")),
            path: PathBuf::from("recovery").join("active.journal"),
            journal: JournalLifecycle::Idle,
            studio_copy: None,
            pending: Vec::new(),
            kept_recordings: vec![],
            additional_kept_recordings: 0,
            pending_page: 0,
            runtime_error: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            test_directory: None,
            test_data_owner: None,
        };
        let pending = |state| PendingJournal {
            directory: None,
            sha256: None,
            journal_path: PathBuf::from("pending.journal"),
            project_path: None,
            state,
        };
        let report = |damage| RecoveryReport {
            project_path: None,
            document: Document::default(),

            recovered_commands: 3,
            damage,
        };

        // The normal prompt: recoverable, no damage — nothing to note.
        let mut clean = idle();
        clean
            .pending
            .push(pending(PendingState::Recoverable(report(None))));
        let outcome = drive(&mut clean);
        assert!(outcome.restore.is_none(), "no click restores nothing");
        assert_eq!(
            outcome.damage_rendered, None,
            "the normal prompt has no constructor"
        );
        assert_eq!(outcome.unavailable_rendered, None);

        // A damaged recovery reports its damage string.
        let mut damaged = idle();
        damaged
            .pending
            .push(pending(PendingState::Recoverable(report(Some(Damage {
                offset: 12,
                ignored_bytes: 4,
                reason: "torn".to_owned(),
            })))));
        let outcome = drive(&mut damaged);
        assert_eq!(
            outcome.damage_rendered.as_deref(),
            Some("Recovery stopped at byte 12: torn. 4 trailing bytes were ignored."),
        );

        // An unreadable journal contributes only to the aggregate label.
        let mut unusable = idle();
        unusable.pending.push(pending(PendingState::Unusable));
        let outcome = drive(&mut unusable);
        assert_eq!(
            outcome.damage_rendered.as_deref(),
            Some("1 recovery file can't be read.")
        );

        // A broken runtime reports its message.
        let mut broken = idle();
        broken.runtime_error = Arc::new(Mutex::new(Some("no directory".to_owned())));
        let outcome = drive(&mut broken);
        assert_eq!(
            outcome.unavailable_rendered.as_deref(),
            Some("no directory"),
        );
    }
}

/// Actual `JournalWriter` observation, shared by the C7 witness and additive S0 fixture.
#[cfg(test)]
#[allow(
    clippy::too_many_lines,
    reason = "one GUI observation with a successful recorder control and three exclusion cases"
)]
pub(crate) fn g04_gui_journal_observation() -> Result<serde_json::Value, String> {
    use kinewright_media::test_support::TempDirectory;
    use kinewright_project::{LockMode, LockfileError, acquire_project_lock_with_policy};
    let root = kinewright_media::test_support::workspace_target_dir();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let temp = TempDirectory::new_in(&root, "c7-real-gui");
    let project = temp.path("project.kinewright");
    let document = Document::default();
    let bytes = kinewright_project::serialize_project_document(&document).unwrap();
    fs::write(&project, &bytes).unwrap();
    let directory = temp.path("recovery");
    fs::create_dir(&directory).unwrap();
    let core = Core::for_test(document).unwrap();
    let mut control = Recovery::start_attached_in(directory.clone(), &core, Some(&project));
    core.request(kinewright_core::Command::Undo).unwrap();
    control
        .journal
        .recorder()
        .ok_or("control recorder unavailable")?
        .flush()?;
    let parsed = parse_journal(&fs::read(&control.path).unwrap()).map_err(|e| e.reason)?;
    let control_appended = parsed.project_path.as_deref().is_some_and(|recorded| {
        canonical_project_identity(recorded).ok() == canonical_project_identity(&project).ok()
    }) && parsed.commands.len() == 1
        && parsed.commands[0].command == JournalCommand::Undo;
    let mut startup_pending = scan_directory(&directory);
    assert!(control.close_legacy(true));
    let mut excluded = true;
    for shape in ["base", "suffix", "alias"] {
        let attempted = Arc::new(Mutex::new(false));
        let observed = Arc::clone(&attempted);
        let named = if shape == "alias" {
            project
                .parent()
                .unwrap()
                .join(".")
                .join(project.file_name().unwrap())
        } else {
            project.clone()
        };
        let recovery_directory = directory.clone();
        let reserved = if shape == "suffix" {
            std::mem::take(&mut startup_pending)
        } else {
            vec![]
        };
        let pending_slot = Arc::new(Mutex::new(Some(reserved)));
        let owner = kinewright_project::io_observer::at_barrier(
            "after_flock_before_publish",
            move || {
                let named = named.clone();
                let directory = recovery_directory.clone();
                let pending_slot = Arc::clone(&pending_slot);
                let created = std::thread::spawn(move || {
                    let pending = pending_slot.lock().unwrap().take().unwrap();
                    let core = Core::for_test(Document::default()).unwrap();
                    let writer =
                        Recovery::start_with_pending(directory, &core, Some(&named), pending);
                    let created = writer.journal.recorder().is_some();
                    drop(writer);
                    created
                })
                .join()
                .unwrap();
                *observed.lock().unwrap() = created;
            },
            || {
                acquire_project_lock_with_policy(
                    &project,
                    LockMode::Headless,
                    "",
                    &directory,
                    1,
                    Duration::ZERO,
                )
            },
        )
        .map_err(|e| e.to_string())?;
        excluded &= !*attempted.lock().unwrap();
        let discovery = fs::read(&owner.handle.discovery).unwrap();
        assert!(matches!(
            acquire_project_lock_with_policy(
                &project,
                LockMode::Headless,
                "",
                &directory,
                1,
                Duration::ZERO
            ),
            Err(LockfileError::Contention { .. })
        ));
        assert_eq!(fs::read(&owner.handle.discovery).unwrap(), discovery);
        owner.handle.release().unwrap();
    }
    Ok(
        serde_json::json!({"control_appended": control_appended, "post_scan_excluded": excluded,
        "project_unchanged": fs::read(&project).unwrap() == bytes.as_bytes()}),
    )
}

#[cfg(all(test, unix))]
pub(crate) fn g04_gui_lost_authority() {
    use kinewright_media::test_support::TempDirectory;
    let root = kinewright_media::test_support::workspace_target_dir();
    fs::create_dir_all(&root).unwrap();
    let temp = TempDirectory::new_in(&root, "c7-gui-lost");
    let project = temp.path("project.kinewright");
    fs::write(
        &project,
        kinewright_project::serialize_project_document(&Document::default()).unwrap(),
    )
    .unwrap();
    let core = Core::for_test(Document::default()).unwrap();
    let mut recovery = Recovery::start_attached_in(temp.path("recovery"), &core, Some(&project));
    recovery.journal.recorder().unwrap().flush().unwrap();
    let journal = recovery.path.clone();
    let before = fs::read(&journal).unwrap();
    let lost = recovery.writer().unwrap();
    fs::remove_file(&lost.path).unwrap();
    let successor = kinewright_project::lockfile::acquire_gui_project_lock(&project).unwrap();
    let discovery = fs::read(&successor.handle.discovery).unwrap();
    core.request(kinewright_core::Command::Undo).unwrap();
    let _ = recovery.journal.recorder().unwrap().flush();
    assert!(recovery.runtime_warning().is_some());
    assert_eq!(
        fs::read(&journal).unwrap(),
        before,
        "lost journal authority cannot append or flush"
    );
    let files = |directory: &Path| {
        let mut files = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "journal"))
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let original = files(recovery.directory.as_deref().unwrap());
    recovery.pending.push(PendingJournal {
        directory: recovery.directory_owner.clone(),
        sha256: Some(kinewright_media::sha256_bytes(&before)),
        journal_path: journal.clone(),
        project_path: Some(project.clone()),
        state: PendingState::Unusable,
    });
    recovery.checkpoint_owned(&core, Some(&project), Some(lost));
    assert_eq!(
        files(recovery.directory.as_deref().unwrap()),
        original,
        "lost authority cannot create a successor journal"
    );
    recovery.consume_pending(&journal);
    assert_eq!(
        fs::read(&journal).unwrap(),
        before,
        "startup retirement requires the current project authority"
    );
    drop(recovery);
    assert_eq!(
        fs::read(&journal).unwrap(),
        before,
        "lost authority cannot retire the existing journal"
    );
    assert_eq!(fs::read(&successor.handle.discovery).unwrap(), discovery);
    successor.handle.release().unwrap();
}

#[cfg(all(test, unix))]
pub(crate) fn g04_gui_directory_stays_pinned() {
    use kinewright_media::test_support::TempDirectory;
    let root = kinewright_media::test_support::workspace_target_dir();
    fs::create_dir_all(&root).unwrap();
    let temp = TempDirectory::new_in(&root, "c7-gui-directory");
    let project = temp.path("project.kinewright");
    fs::write(
        &project,
        kinewright_project::serialize_project_document(&Document::default()).unwrap(),
    )
    .unwrap();
    let core = Core::for_test(Document::default()).unwrap();
    let directory = temp.path("recovery");
    let mut recovery = Recovery::start_attached_in(directory.clone(), &core, Some(&project));
    recovery.journal.recorder().unwrap().flush().unwrap();
    let held = temp.path("held-recovery");
    fs::rename(&directory, &held).unwrap();
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("sentinel"), b"unrelated directory").unwrap();
    core.request(kinewright_core::Command::Undo).unwrap();
    recovery.checkpoint(&core, Some(&project));
    recovery.journal.recorder().unwrap().flush().unwrap();
    let name = recovery.path.file_name().unwrap();
    assert!(
        held.join(name).exists(),
        "checkpoint remains beneath the original admitted directory"
    );
    assert!(
        !directory.join(name).exists(),
        "replacement recovery directory is never written"
    );
    assert!(recovery.close_legacy(true));
    assert_eq!(
        fs::read(directory.join("sentinel")).unwrap(),
        b"unrelated directory"
    );
    assert!(fs::read_dir(&held).unwrap().next().is_none());
}

#[cfg(all(test, unix))]
pub(crate) fn g04_startup_retirement_keeps_scanned_identity() {
    use kinewright_media::test_support::TempDirectory;
    let root = kinewright_media::test_support::workspace_target_dir();
    fs::create_dir_all(&root).unwrap();
    let temp = TempDirectory::new_in(&root, "c7-startup-pin");
    let project = temp.path("project.kinewright");
    fs::write(
        &project,
        kinewright_project::serialize_project_document(&Document::default()).unwrap(),
    )
    .unwrap();
    let directory = temp.path("recovery");
    fs::create_dir(&directory).unwrap();
    let journal = directory.join(kinewright_project::journal_file_name(&project));
    let control = JournalWriter::create(&journal, Some(&project), &Document::default()).unwrap();
    drop(control);
    let core = Core::for_test(Document::default()).unwrap();
    let mut recovery =
        Recovery::start_with_pending(directory.clone(), &core, None, scan_directory(&directory));
    let captured = fs::read(&journal).unwrap();
    let held = temp.path("held-recovery");
    fs::rename(&directory, &held).unwrap();
    fs::create_dir(&directory).unwrap();
    let replacement = directory.join(journal.file_name().unwrap());
    fs::write(&replacement, &captured).unwrap();
    recovery.consume_pending(&journal);
    assert_eq!(
        fs::read(&replacement).unwrap(),
        captured,
        "startup retirement stays in the scanned native directory"
    );
    assert!(!held.join(journal.file_name().unwrap()).exists());
    drop(recovery);

    // A later writer's changed journal cannot be discarded by an earlier decision.
    fs::remove_file(&replacement).unwrap();
    fs::write(&journal, &captured).unwrap();
    let mut recovery =
        Recovery::start_with_pending(directory.clone(), &core, None, scan_directory(&directory));
    let mut changed = captured;
    changed.extend_from_slice(b"null\n");
    fs::write(&journal, &changed).unwrap();
    recovery.consume_pending(&journal);
    assert_eq!(
        fs::read(&journal).unwrap(),
        changed,
        "changed bytes are preserved for a new explicit decision"
    );
    assert!(
        recovery
            .pending
            .iter()
            .any(|entry| entry.journal_path == journal)
    );
}
