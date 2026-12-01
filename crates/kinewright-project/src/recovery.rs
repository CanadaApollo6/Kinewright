//! Recovery-journal naming, allocation, and retire (AW1 §2, S7), moved
//! from the app in AW1 S1. Replay, the recorder, and the dialog stay in the
//! app — headless never replays journals.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use kinewright_core::{
    IncidentCode, IncidentObservation, IncidentSubject, LabelIncident, TimelineRevision,
};
use serde::Deserialize;

use crate::project::canonical_project_identity;

/// The recovery-journal magic, shared with the app's writer/inspector.
pub const JOURNAL_MAGIC: &[u8] = b"KINEWRIGHT-JOURNAL\n";

/// Why no durable per-user directory can hold crash-recovery state.
#[derive(Debug)]
pub enum RecoveryDirectoryRefusal {
    NoStateFolder,
    Temporary(PathBuf),
    InMemory(PathBuf),
    NoExistingAncestor(PathBuf),
    Inspect { path: PathBuf, error: io::Error },
}

impl std::fmt::Display for RecoveryDirectoryRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStateFolder => f.write_str(
                "no per-user state folder is set (LOCALAPPDATA, XDG_STATE_HOME or HOME)",
            ),
            Self::Temporary(path) => write!(f, "{} is inside the temporary folder", path.display()),
            Self::InMemory(path) => {
                write!(f, "{} is in memory and is lost on restart", path.display())
            }
            Self::NoExistingAncestor(path) => {
                write!(f, "no folder above {} exists", path.display())
            }
            Self::Inspect { path, error } => {
                write!(f, "cannot inspect {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for RecoveryDirectoryRefusal {}

/// Resolve the persistent per-user crash-recovery folder without creating it.
///
/// # Errors
/// Returns the reason a durable per-user folder could not be resolved.
#[cfg(not(test))]
pub fn default_recovery_directory() -> Result<PathBuf, RecoveryDirectoryRefusal> {
    default_recovery_directory_with(|name| std::env::var_os(name), &std::env::temp_dir())
}

/// The unit-test build requires the explicit resolver seam.
///
/// # Errors
/// The test guard panics before a resolution can return.
///
/// # Panics
/// Always panics with the recovery test isolation rule.
#[cfg(test)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "matches the shipping resolver signature"
)]
pub fn default_recovery_directory() -> Result<PathBuf, RecoveryDirectoryRefusal> {
    panic!("recovery test rule: use the explicit recovery directory resolver with a fixture root");
}

/// Resolve a crash-recovery folder from an explicit environment.
///
/// # Errors
/// Returns the same refusal as [`default_recovery_directory`].
pub fn default_recovery_directory_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    temp: &Path,
) -> Result<PathBuf, RecoveryDirectoryRefusal> {
    let directory = state_directory_with(env, temp, "recovery")?;
    refuse_volatile(&directory)?;
    Ok(directory)
}

/// Where Studio feedback recovery state lives (S3 C3 fix 2): persistent
/// per-user app state, never the temporary directory. `LOCALAPPDATA` wins
/// when set (Windows, and the test harness); otherwise `XDG_STATE_HOME`, then
/// `~/.local/state`.
///
/// # Errors
/// The reason no persistent location is available.
pub fn feedback_state_directory() -> Result<PathBuf, String> {
    let directory =
        feedback_state_directory_with(|name| std::env::var_os(name), &std::env::temp_dir())?;
    refuse_volatile(&directory).map_err(|error| error.to_string())?;
    Ok(directory)
}

/// The environment-only half of [`feedback_state_directory`], separate so
/// tests can drive it without changing the process environment.
///
/// # Errors
/// The reason no persistent location is available.
pub fn feedback_state_directory_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    temp: &Path,
) -> Result<PathBuf, String> {
    state_directory_with(env, temp, "feedback").map_err(|error| error.to_string())
}

fn state_directory_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    temp: &Path,
    name: &str,
) -> Result<PathBuf, RecoveryDirectoryRefusal> {
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let directory = if let Some(base) = absolute("LOCALAPPDATA") {
        base.join("Kinewright").join(name)
    } else if let Some(base) = absolute("XDG_STATE_HOME") {
        base.join("kinewright").join(name)
    } else if let Some(home) = absolute("HOME") {
        home.join(".local")
            .join("state")
            .join("kinewright")
            .join(name)
    } else {
        return Err(RecoveryDirectoryRefusal::NoStateFolder);
    };
    let resolved_temp = fs::canonicalize(temp).unwrap_or_else(|_| temp.to_path_buf());
    if directory.starts_with(temp)
        || nearest_existing(&directory).is_some_and(|found| found.starts_with(&resolved_temp))
    {
        return Err(RecoveryDirectoryRefusal::Temporary(directory));
    }
    Ok(directory)
}

fn nearest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find_map(|ancestor| fs::canonicalize(ancestor).ok())
}

#[cfg(target_os = "linux")]
fn refuse_volatile(directory: &Path) -> Result<(), RecoveryDirectoryRefusal> {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const RAMFS_MAGIC: u64 = 0x8584_58f6;
    let Some(existing) = nearest_existing(directory) else {
        return Err(RecoveryDirectoryRefusal::NoExistingAncestor(
            directory.to_path_buf(),
        ));
    };
    let stat =
        rustix::fs::statfs(&existing).map_err(|error| RecoveryDirectoryRefusal::Inspect {
            path: existing,
            error: error.into(),
        })?;
    #[allow(
        clippy::cast_sign_loss,
        reason = "f_type is a magic number, not a count"
    )]
    let kind = stat.f_type as u64;
    if kind == TMPFS_MAGIC || kind == RAMFS_MAGIC {
        return Err(RecoveryDirectoryRefusal::InMemory(directory.to_path_buf()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "matches the Linux signature, which can refuse"
)]
fn refuse_volatile(_directory: &Path) -> Result<(), RecoveryDirectoryRefusal> {
    Ok(())
}

/// Exclusive ownership of one project's feedback state file (S3 C3 fix 3). Two
/// copies of a project share a `ProjectId`, so they share the file: only the
/// holder of this lock reads, merges or writes it. The lock is `flock` (or
/// `LockFileEx` on Windows) on a handle of its own, so a second owner in the
/// same process conflicts too. Dropping it releases it; the lock file is never
/// removed, so no unlink can race a new owner.
#[derive(Debug)]
pub struct FeedbackStateLock {
    file: fs::File,
}

/// Unlock before the close: the lock belongs to the open file description,
/// which a child being forked or spawned on another thread holds a copy of
/// until its `exec`. A bare close would keep the notes owned through that
/// window and refuse the next owner with `Held`.
impl Drop for FeedbackStateLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Why a feedback state lock was not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum FeedbackStateRefusal {
    /// Another live session owns this project's notes.
    Held,
    /// The lock file could not be opened or locked.
    Failed(String),
}

/// Take the exclusive lock on `<project>.lock` in `directory`, creating the
/// folder (`0700`) and the lock file (`0600`) when needed. Never waits.
///
/// # Errors
/// [`FeedbackStateRefusal::Held`] while another owner holds it; otherwise why
/// the lock could not be taken.
pub fn lock_feedback_state(
    directory: &Path,
    project: &str,
) -> Result<FeedbackStateLock, FeedbackStateRefusal> {
    use fs2::FileExt as _;
    let failed = |error: io::Error| FeedbackStateRefusal::Failed(error.to_string());
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(directory).map_err(failed)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(directory.join(format!("{project}.lock")))
        .map_err(failed)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(FeedbackStateLock { file }),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Err(FeedbackStateRefusal::Held)
        }
        Err(error) => Err(failed(error)),
    }
}

/// FNV-1a, chosen over the standard hasher because journal names must stay
/// stable across builds and Rust versions to find their project again.
///
/// Shared with the sidecar pairing digest (`IN2B` §0.4 d2), which needs the
/// same stability for the same reason: one implementation, two callers.
#[must_use]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// `MyVideo-1a2b3c4d5e6f7081.journal` - readable stem, collision-proof hash.
fn journal_name_for(path: &Path) -> String {
    let stem: String = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(24)
        .collect();
    let stem = if stem.is_empty() {
        "project".to_owned()
    } else {
        stem
    };
    let hash = fnv1a_64(path.to_string_lossy().as_bytes());
    format!("{stem}-{hash:016x}.journal")
}

/// `MyVideo-1a2b3c4d5e6f7081.journal` - readable stem, collision-proof hash.
/// Both halves derive from the canonical identity (F4): one file, one name.
/// A path with no identity (H5) names by its raw spelling — it can never
/// be locked or scanned (both refuse typed), so the name owns nothing.
#[must_use]
pub fn journal_file_name(project_path: &Path) -> String {
    let identity = canonical_project_identity(project_path);
    journal_name_for(identity.as_deref().unwrap_or(project_path))
}

/// The journal path for a project, never colliding with a reserved (pending)
/// file: undecided crash data must not be truncated by a new session. An
/// unsaved project keeps its current `unsaved-N` file across baselines.
#[must_use]
pub fn allocate_journal_path(
    directory: &Path,
    project_path: Option<&Path>,
    current: &Path,
    reserved: &[&Path],
) -> PathBuf {
    let is_reserved = |candidate: &Path| reserved.contains(&candidate);
    if let Some(project_path) = project_path {
        let base = journal_file_name(project_path);
        let first = directory.join(&base);
        if !is_reserved(&first) && (first == current || !first.exists()) {
            return first;
        }
        let stem = base.trim_end_matches(".journal");
        for suffix in 2.. {
            let candidate = directory.join(format!("{stem}-{suffix}.journal"));
            if !is_reserved(&candidate) && (candidate == current || !candidate.exists()) {
                return candidate;
            }
        }
        unreachable!("an unreserved journal suffix always exists");
    }
    let keeps_current = current
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("unsaved-"))
        && !is_reserved(current);
    if keeps_current {
        return current.to_path_buf();
    }
    for number in 1.. {
        let candidate = directory.join(format!("unsaved-{number}.journal"));
        if !is_reserved(&candidate) && !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("an unreserved unsaved journal name always exists");
}

/// The status line a finished crash-recovery restore writes, and the
/// observation a failed one opens (`IN1b` §5.7, Appendix B row 28).
///
/// The success arm returns its string as it always did. The `Err` arm returns
/// **no** string: it used to compose *"Could not restore unsaved work: …"*
/// straight into `self.status` with no log write on the path at all, which is
/// the third of the three sinks that reached a person without touching
/// `ErrorLog`. The caller queues the observation and `note_incident` writes
/// the status line. The observation is boxed because it is much larger than
/// the success string and `clippy::result_large_err` is part of the house
/// `-D warnings` gate.
/// # Errors
/// Returns the boxed failure observation when the restore failed.
pub fn restore_status(result: Result<(), String>) -> Result<String, Box<IncidentObservation>> {
    match result {
        Ok(()) => Ok("Recovered unsaved work".to_owned()),
        Err(error) => Err(Box::new(IncidentObservation::plain(
            IncidentCode::Label(LabelIncident::Project),
            IncidentSubject::Project,
            format!("Could not restore unsaved work: {error}"),
            TimelineRevision::default(),
        ))),
    }
}

/// Whether a name is the identity's base or a `-N` suffix.
fn journal_name_matches_for(identity_base: &str, file_name: &str) -> bool {
    if file_name == identity_base {
        return true;
    }
    let stem = identity_base.trim_end_matches(".journal");
    file_name
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".journal"))
        .is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The takeover check reads one header field: the owning project.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalIdentityHeader {
    #[serde(
        rename = "format_version",
        deserialize_with = "kinewright_core::deserialize_format_version"
    )]
    _format_version: u32,
    #[serde(rename = "initial_document")]
    _initial_document: serde::de::IgnoredAny,
    #[serde(rename = "initial_history")]
    _initial_history: Option<serde::de::IgnoredAny>,
    project_path: Option<PathBuf>,
}

/// Open for reading without ever blocking (race N-c): Unix opens
/// `O_NONBLOCK` (a FIFO opens at once; regular files ignore the flag), and
/// the fd itself must be a regular file (`fstat`) — `None` otherwise.
/// `follow: false` (discovery reads, N5) adds Unix `O_NOFOLLOW`: a link
/// swapped in since the caller's `symlink_metadata` check fails the open.
/// # Errors
/// The open or `fstat` IO error.
pub(crate) fn open_regular(path: &Path, follow: bool) -> io::Result<Option<fs::File>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | if follow { 0 } else { libc::O_NOFOLLOW },
    );
    #[cfg(not(unix))]
    let _ = follow;
    let file = options.open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// The generous ceiling on one header value (H3). The parse streams, so
/// memory stays O(path) whatever the header size; this only bounds the
/// time one scan can take. A header reaching it is refused typed
/// (`FileTooLarge`, fail closed) — never ignored.
const JOURNAL_HEADER_CEILING: u64 = 1 << 30;

/// Whether a journal's header names the project (F5's alias arm). Only an
/// absolute header path claims, by canonical identity (G5): a relative
/// header is ambiguous — never rebound to the current cwd — and torn,
/// missing, or uncommitted headers never match, so a non-name-matched
/// journal with one is ignored, never blocking an unrelated project.
/// Name-matched journals refuse without consulting the header at all.
/// Vanished reads as gone.
fn journal_header_names(journal: &Path, identity: &Path) -> Result<bool, io::Error> {
    // N-c: an entry swapped to a FIFO (or anything non-regular) since the
    // type check is skipped like any other non-regular entry, never opened
    // blocking.
    #[cfg(any(test, feature = "test-util"))]
    crate::test_hook("journal_before_open");
    let file = match open_regular(journal, true) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    header_names_from(file, identity, JOURNAL_HEADER_CEILING)
}

/// The streaming header parse (H3), over any reader (the IO tests inject
/// one): one magic read, then a single JSON value parsed in place —
/// `project_path` is captured while the document and optional history are
/// skipped as `IgnoredAny`, never buffered — then the
/// byte right after the value must be `\n`, the writer's commit mark
/// (anything else, or EOF, is uncommitted: no claim). Torn or malformed
/// data is merely unmatched; any other IO error propagates (fail closed).
fn header_names_from(
    reader: impl io::Read,
    identity: &Path,
    ceiling: u64,
) -> Result<bool, io::Error> {
    use std::io::{BufReader, Read as _};
    let mut reader = BufReader::new(reader);
    let mut magic = [0u8; JOURNAL_MAGIC.len()];
    match reader.read_exact(&mut magic) {
        Ok(()) if magic.as_slice() == JOURNAL_MAGIC => {}
        Err(error) if error.kind() != io::ErrorKind::UnexpectedEof => return Err(error),
        _ => return Ok(false),
    }
    let mut body = reader.take(ceiling);
    let parsed =
        JournalIdentityHeader::deserialize(&mut serde_json::Deserializer::from_reader(&mut body));
    let mut next = [0u8; 1];
    let committed = match parsed {
        Err(error) if error.is_io() => return Err(error.into()),
        Err(_) => None,
        Ok(header) => match body.read_exact(&mut next) {
            Ok(()) => (next == *b"\n").then_some(header),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => None,
            Err(error) => return Err(error),
        },
    };
    if body.limit() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("a recovery journal header reaches the {ceiling}-byte ceiling"),
        ));
    }
    let Some(JournalIdentityHeader {
        project_path: Some(project),
        ..
    }) = committed
    else {
        return Ok(false);
    };
    if !project.is_absolute() {
        return Ok(false);
    }
    Ok(crate::same_project_file(&project, identity))
}

/// Pending journal (AW1 §5/S7): canonical names and current headers,
/// every `-N` allocator suffix of each, and header-matched aliases — first
/// in name order. Name matches refuse first, whatever the entry type (H4);
/// only regular non-matched files header-scan (anything else is skipped
/// unopened).
/// Missing dir means none pending.
/// # Errors
/// Returns the lookup IO error (fail-closed).
pub fn pending_journal_for_project(
    recovery_dir: &Path,
    project_path: &Path,
) -> Result<Option<PathBuf>, io::Error> {
    let identity = canonical_project_identity(project_path).map_err(io::Error::other)?;
    pending_journal_for_identity(recovery_dir, &identity)
}

/// [`pending_journal_for_project`] for an identity the caller resolved
/// once (J2: the acquire's single resolution).
pub(crate) fn pending_journal_for_identity(
    recovery_dir: &Path,
    identity: &Path,
) -> Result<Option<PathBuf>, io::Error> {
    let base = journal_name_for(identity);
    let entries = match fs::read_dir(recovery_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut pending = Vec::new();
    for entry in entries {
        let entry = entry?;
        let journal = entry.path();
        if journal
            .extension()
            .is_none_or(|extension| extension != "journal")
        {
            continue;
        }
        let named = journal
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| journal_name_matches_for(&base, name));
        // H4: a name match refuses whatever the entry is (symlink, FIFO,
        // dir) — checked first, without opening it.
        if named {
            pending.push(journal);
            continue;
        }
        // G6/N1: only regular files header-scan — a non-matched directory,
        // symlink, FIFO or other entry is skipped before any open (a FIFO
        // would block), never blocking an unrelated project.
        // Indeterminate metadata fails closed.
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if kind.is_file() && journal_header_names(&journal, identity)? {
            pending.push(journal);
        }
    }
    #[cfg(any(test, feature = "test-util"))]
    crate::test_hook("journal_after_scan");
    // Reopen the directory after the scan and directly probe every matching
    // allocator suffix. The held writer lock excludes legitimate new writers.
    for entry in fs::read_dir(recovery_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| journal_name_matches_for(&base, name))
        {
            match fs::symlink_metadata(entry.path()) {
                Ok(_) => pending.push(entry.path()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    // N1: `read_dir` can miss an entry renamed in mid-scan, so the exact
    // names are probed directly too — any type refuses, as in H4.
    {
        let journal = recovery_dir.join(base);
        match fs::symlink_metadata(&journal) {
            Ok(_) => pending.push(journal),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(pending.into_iter().min())
}

/// Retire a base journal you own (F5): only data your session replayed
/// and superseded. Headless never calls this.
/// # Errors
/// Any removal IO error other than absence or contention.
pub fn retire_journal_for_project(recovery_dir: &Path, project_path: &Path) -> io::Result<bool> {
    use crate::legacy_io::{LockedJournal, journal_removal_contended};

    let candidate = recovery_dir.join(journal_file_name(project_path));
    match LockedJournal::open_for_removal(&candidate).and_then(|file| file.unlink(&candidate)) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound || journal_removal_contended(&error) =>
        {
            Ok(false)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use kinewright_media::test_support::TempDirectory;

    use super::*;

    /// A copy of the lock's descriptor, as a child holds between its fork and
    /// its `exec`, must not keep a released feedback lock held.
    #[test]
    fn s4b_c6_released_feedback_lock_passes_a_descriptor_copy() {
        let dir = TempDirectory::new("s4b-c6-feedback-dup");
        let owner = lock_feedback_state(&dir.path("feedback"), "p1").expect("the lock is taken");
        let copy = owner.file.try_clone().expect("the descriptor copies");
        drop(owner);
        let next = lock_feedback_state(&dir.path("feedback"), "p1");
        drop(copy);
        assert!(next.is_ok(), "C6_FEEDBACK_LOCK_HELD_BY_COPY: {next:?}");
    }

    /// A relative header cannot claim an unrelated same-named project.
    #[test]
    fn g5_relative_header_never_claims() {
        let dir = TempDirectory::new("aw1-g5-relative-header");
        let recovery = dir.path("recovery");
        fs::create_dir(&recovery).expect("the recovery dir creates");
        let journal = recovery.join("unrelated-0123456789abcdef.journal");
        let document = serde_json::to_string(&kinewright_core::Document::default())
            .expect("the document serialises");
        let header = format!(
            "KINEWRIGHT-JOURNAL\n{{\"format_version\":4,\
             \"project_path\":\"edit.kinewright\",\"initial_document\":{document}}}\n"
        );
        fs::write(&journal, header).expect("the malformed journal writes");
        // The same-named path under the CURRENT cwd: resolving the header
        // against the cwd would falsely block it. (No chdir — the cwd is
        // process-global — the test constructs the collision instead.)
        let same_named = std::env::current_dir()
            .expect("the cwd reads")
            .join("edit.kinewright");
        assert_eq!(
            pending_journal_for_project(&recovery, &same_named).expect("the lookup lands"),
            None,
            "a relative header never blocks an unrelated same-named project"
        );
    }

    /// G6: the streamed scan claims an alias header past a big body — the
    /// tail is never materialised to find it.
    #[test]
    fn g6_alias_header_with_big_body_claims() {
        let dir = TempDirectory::new("aw1-g6-big-body");
        let recovery = dir.path("recovery");
        fs::create_dir(&recovery).expect("the recovery dir creates");
        let project = dir.path("edit.kinewright");
        fs::write(&project, b"{}").expect("the project writes");
        let journal = recovery.join("elsewhere-0123456789abcdef.journal");
        let document = serde_json::to_string(&kinewright_core::Document::default())
            .expect("the document serialises");
        let header = format!(
            "KINEWRIGHT-JOURNAL\n{{\"format_version\":4,\
             \"project_path\":{},\"initial_document\":{document}}}\n",
            serde_json::to_string(&project).expect("the path serialises")
        );
        let mut body = header.into_bytes();
        body.extend(vec![b'x'; 8 * 1024 * 1024]);
        fs::write(&journal, body).expect("the big journal writes");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            Some(journal),
            "an alias header past a big body claims"
        );
    }

    /// H3 (race SW2): a big alias header is parsed in full and IDENTIFIED
    /// — no 1 MiB cut-off ignores big projects — while a header reaching
    /// the ceiling refuses typed (fail closed) and a name match still
    /// refuses without any header read.
    #[test]
    fn h3_big_header_identifies_and_the_ceiling_refuses() {
        let dir = TempDirectory::new("aw1-h3-big-header");
        let recovery = dir.path("recovery");
        fs::create_dir(&recovery).expect("the recovery dir creates");
        let project = dir.path("edit.kinewright");
        fs::write(&project, b"{}").expect("the project writes");
        let big = "x".repeat(2 * 1024 * 1024);
        let header = format!(
            "KINEWRIGHT-JOURNAL\n{{\"format_version\":4,\
             \"initial_document\":{},\"project_path\":{}}}\n",
            serde_json::to_string(&big).expect("the body serialises"),
            serde_json::to_string(&project).expect("the path serialises")
        );
        let alias = recovery.join("elsewhere-0123456789abcdef.journal");
        fs::write(&alias, &header).expect("the alias journal writes");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            Some(alias.clone()),
            "a 2 MiB alias header identifies its project"
        );
        let identity = canonical_project_identity(&project).expect("the identity");
        let refused = header_names_from(header.as_bytes(), &identity, 1024)
            .expect_err("a header reaching the ceiling refuses");
        assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
        fs::remove_file(&alias).expect("the alias goes");
        let matched = recovery.join(journal_file_name(&project));
        fs::write(&matched, b"KINEWRIGHT-JOURNAL\n{ torn").expect("the matched journal writes");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            Some(matched),
            "a name match refuses without a header read"
        );
    }

    /// A reader that fails (not EOF) once its bytes run out: an in-process
    /// IO seam, no interposition (R2 B1's probe).
    struct FailingReader(std::io::Cursor<Vec<u8>>);

    impl io::Read for FailingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match io::Read::read(&mut self.0, buf)? {
                0 => Err(io::Error::other("injected reader failure")),
                read => Ok(read),
            }
        }
    }

    /// H3 (R1 S1 / R2 B1): an IO error during the magic read propagates —
    /// never "no journal".
    #[test]
    fn rr2_g6_magic_io_fails_closed() {
        let failing = FailingReader(std::io::Cursor::new(b"KINEWRIGHT".to_vec()));
        assert!(
            header_names_from(failing, Path::new("/p"), JOURNAL_HEADER_CEILING).is_err(),
            "magic read IO must propagate"
        );
    }

    /// H3: an IO error inside the header value propagates too.
    #[test]
    fn rr2_g6_json_io_fails_closed() {
        let mut bytes = JOURNAL_MAGIC.to_vec();
        bytes.extend_from_slice(b"{\"project_path\":");
        let failing = FailingReader(std::io::Cursor::new(bytes));
        assert!(
            header_names_from(failing, Path::new("/p"), JOURNAL_HEADER_CEILING).is_err(),
            "JSON read IO must propagate"
        );
    }

    /// J5 (Astra R2 S2): the production journal entry point opens through
    /// `open_regular` — a directory at the journal name is rejected as a
    /// non-regular fd, never read (a plain `File::open` reads it as
    /// `IsADirectory`).
    #[cfg(unix)]
    #[test]
    fn rr3_journal_entry_rejects_nonregular_fd() {
        let dir = TempDirectory::new("rr3-journal-entry");
        let result = journal_header_names(dir.root(), Path::new("/p"));
        assert!(
            matches!(result, Ok(false)),
            "the entry point rejects the non-regular fd before reading: {result:?}"
        );
    }

    /// J5 (race N-c, journal side): a FIFO at the journal name returns
    /// promptly through the entry point — the open never blocks.
    #[cfg(unix)]
    #[test]
    fn j5_journal_entry_fifo_never_blocks() {
        let dir = TempDirectory::new("j5-journal-fifo");
        let fifo = dir.path("x.journal");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo runs")
                .success()
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let probe = fifo.clone();
        std::thread::spawn(move || {
            let _ = sender.send(format!(
                "{:?}",
                journal_header_names(&probe, Path::new("/p"))
            ));
        });
        let verdict = receiver.recv_timeout(std::time::Duration::from_secs(5));
        if verdict.is_err() {
            // Unblock a regressed open: a writer opens and closes — EOF.
            drop(fs::OpenOptions::new().write(true).open(&fifo));
        }
        assert_eq!(
            verdict.as_deref(),
            Ok("Ok(false)"),
            "the FIFO is skipped unopened"
        );
    }

    /// H3 (R1 S2 / R2 S1): only a committed header line claims — the value
    /// followed immediately by `\n`. No newline, or trailing garbage before
    /// it, is uncommitted and never blocks.
    #[test]
    fn rr2_g6_committed_header() {
        let dir = TempDirectory::new("aw1-rr2-committed");
        let recovery = dir.path("recovery");
        fs::create_dir(&recovery).expect("the recovery dir creates");
        let project = dir.path("p.kinewright");
        let value = serde_json::json!({
            "format_version": kinewright_core::PROJECT_FORMAT_VERSION,

            "project_path": project,
            "initial_document": kinewright_core::Document::default(),
        });
        let journal = recovery.join("alias.journal");
        for (tail, claims) in [
            ("\n", true),
            ("", false),
            ("garbage\n", false),
            (" \n", false),
        ] {
            let text = format!(
                "{}{value}{tail}",
                std::str::from_utf8(JOURNAL_MAGIC).expect("the magic is text")
            );
            fs::write(&journal, text).expect("the journal writes");
            assert_eq!(
                pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
                claims.then(|| journal.clone()),
                "tail {tail:?}"
            );
        }
    }

    #[test]
    fn retire_removes_the_base_journal_and_tolerates_absence() {
        let dir = TempDirectory::new("aw1-retire-journal");
        let recovery = dir.path("recovery");
        fs::create_dir(&recovery).expect("the recovery dir creates");
        let project = dir.path("edit.kinewright");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            None,
            "no journal pends"
        );
        assert!(
            !retire_journal_for_project(&recovery, &project).expect("absence retires"),
            "absent retires to false"
        );
        let journal = recovery.join(journal_file_name(&project));
        fs::write(&journal, b"stale crash bytes").expect("the stale journal writes");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            Some(journal.clone()),
            "the stale journal pends"
        );
        #[cfg(unix)]
        {
            let locked = crate::legacy_io::LockedJournal::lock(fs::File::open(&journal).unwrap())
                .expect("the competing recorder locks its journal");
            assert!(
                !retire_journal_for_project(&recovery, &project)
                    .expect("contention leaves the file"),
            );
            assert_eq!(fs::read(&journal).unwrap(), b"stale crash bytes");
            drop(locked);
        }
        assert!(
            retire_journal_for_project(&recovery, &project).expect("the retire lands"),
            "a present journal retires to true"
        );
        assert!(!journal.exists(), "the stale journal is gone");
        assert_eq!(
            pending_journal_for_project(&recovery, &project).expect("the lookup lands"),
            None,
            "nothing pends after the retire"
        );
    }

    #[test]
    #[should_panic(expected = "recovery test rule: use the explicit recovery directory resolver")]
    fn default_recovery_directory_requires_an_explicit_test_override() {
        let _ = default_recovery_directory();
    }

    #[test]
    fn recovery_directory_uses_absolute_persistent_state_in_order() {
        let root = TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "recovery-directory",
        );
        let temp = root.path("temp");
        let local = root.path("local");
        let xdg = root.path("xdg");
        let home = root.path("home");
        let resolve = |vars: &[(&str, &Path)]| {
            default_recovery_directory_with(
                |key| {
                    vars.iter()
                        .find(|(name, _)| *name == key)
                        .map(|(_, path)| path.as_os_str().to_os_string())
                },
                &temp,
            )
        };
        assert_eq!(
            resolve(&[
                ("LOCALAPPDATA", &local),
                ("XDG_STATE_HOME", &xdg),
                ("HOME", &home)
            ])
            .unwrap(),
            local.join("Kinewright/recovery"),
        );
        assert_eq!(
            resolve(&[("XDG_STATE_HOME", &xdg), ("HOME", &home)]).unwrap(),
            xdg.join("kinewright/recovery"),
        );
        let home_recovery = home.join(".local/state/kinewright/recovery");
        assert_eq!(resolve(&[("HOME", &home)]).unwrap(), home_recovery);

        let relative = Path::new("relative");
        assert_eq!(
            resolve(&[
                ("LOCALAPPDATA", relative),
                ("XDG_STATE_HOME", relative),
                ("HOME", &home)
            ])
            .unwrap(),
            home_recovery,
        );
        for vars in [&[][..], &[("HOME", relative)][..]] {
            assert!(matches!(
                resolve(vars),
                Err(RecoveryDirectoryRefusal::NoStateFolder)
            ));
        }
        assert!(matches!(
            resolve(&[("LOCALAPPDATA", &temp), ("HOME", &home)]),
            Err(RecoveryDirectoryRefusal::Temporary(path)) if path == temp.join("Kinewright/recovery")
        ));
        assert!(fs::read_dir(root.root()).unwrap().next().is_none());
    }

    /// S3 C3 fix 2, invariant 1: with `LOCALAPPDATA` unset, feedback state
    /// goes to per-user state, never under the temporary folder, and a
    /// home inside the temporary folder is refused rather than used.
    #[test]
    fn s3_fix2_feedback_state_never_under_temp() {
        let dir = TempDirectory::new("s3-fix2-state");
        let temp = dir.path("tmp");
        let home = dir.path("home");
        fs::create_dir_all(&temp).expect("the temp stand-in creates");
        fs::create_dir_all(&home).expect("the home stand-in creates");
        let env = |pairs: Vec<(&'static str, PathBuf)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone().into_os_string())
            }
        };
        let found = feedback_state_directory_with(env(vec![("HOME", home.clone())]), &temp)
            .expect("a home gives a state folder");
        assert_eq!(found, home.join(".local/state/kinewright/feedback"));
        assert!(
            !found.starts_with(&temp),
            "never under the temporary folder"
        );
        let xdg = dir.path("xdg");
        assert_eq!(
            feedback_state_directory_with(
                env(vec![
                    ("HOME", home.clone()),
                    ("XDG_STATE_HOME", xdg.clone())
                ]),
                &temp
            )
            .expect("XDG state wins over home"),
            xdg.join("kinewright/feedback")
        );
        let refused = feedback_state_directory_with(env(vec![("HOME", temp.join("me"))]), &temp)
            .expect_err("a home under temp refuses");
        assert!(refused.contains("temporary"), "{refused}");
        let refused = feedback_state_directory_with(env(vec![]), &temp)
            .expect_err("no per-user folder refuses");
        assert!(refused.contains("no per-user state folder"), "{refused}");
        let relative = feedback_state_directory_with(
            env(vec![
                ("LOCALAPPDATA", PathBuf::from("relative")),
                ("HOME", home.clone()),
            ]),
            &temp,
        )
        .expect("a relative LOCALAPPDATA is ignored");
        assert!(relative.starts_with(&home));
        assert!(!temp.join("me").exists(), "nothing was written under temp");
    }
}
