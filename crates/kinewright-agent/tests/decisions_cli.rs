use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
use kinewright_project::{
    discovery_path_for_project, journal_file_name, lockfile::acquire_gui_project_lock,
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::ffi::OsStrExt as _,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_kinewright");
const PROJECT: &[u8] = include_bytes!("fixtures/ja/writer-v1-empty.kinewright");

struct Fixture {
    dir: TempDirectory,
    project: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDirectory::new_in(&workspace_target_dir(), "decisions-cli");
        fs::create_dir(dir.path("tmp")).unwrap();
        let project = dir.path("turnover.kinewright");
        fs::write(&project, PROJECT).unwrap();
        let log = project.with_extension("kinewright-decisions.jsonl");
        Self { dir, project, log }
    }

    fn command(&self, bin: &str) -> Command {
        let mut cmd = Command::new(bin);
        for key in ["HOME", "XDG_STATE_HOME", "LOCALAPPDATA"] {
            cmd.env(key, self.dir.root());
        }
        cmd.env("TMPDIR", self.dir.path("tmp"));
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(BIN)
            .arg("decisions")
            .arg(&self.project)
            .args(args)
            .output()
            .unwrap()
    }

    fn read(&self, args: &[&str]) -> Value {
        let result = self.run(args);
        assert!(result.status.success(), "{result:?}");
        let line = std::str::from_utf8(&result.stdout).unwrap();
        assert_eq!(line.lines().count(), 1);
        serde_json::from_str(line).unwrap()
    }

    fn released(&self) {
        assert!(
            !discovery_path_for_project(Some(&self.project))
                .unwrap()
                .exists()
        );
    }

    // util-linux script gives the real binary a terminal and propagates its exit code.
    fn confirm(
        &self,
        request: &str,
        answer: &[u8],
        before: impl FnOnce(),
        success: bool,
    ) -> String {
        let mut child = self
            .command("timeout")
            .args([
                "15",
                "script",
                "-qefc",
                r#"exec "$BIN" decisions "$PROJECT" "$REQUEST""#,
                "/dev/null",
            ])
            .env("SHELL", "/bin/sh")
            .env("BIN", BIN)
            .env("PROJECT", &self.project)
            .env("REQUEST", request)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut review = String::new();
        while !review.contains("Type yes") {
            assert_ne!(output.read_line(&mut review).unwrap(), 0, "{review}");
        }
        before();
        child.stdin.take().unwrap().write_all(answer).unwrap();
        let code = child.wait().unwrap().code();
        self.released();
        assert_eq!(code, Some(i32::from(!success)), "{review}");
        review
    }
}

#[test]
fn only_the_exact_mode_skips_the_private_bootstrap_and_accepts_native_paths() {
    let mut fixture = Fixture::new();
    let input = fixture.dir.path("input");
    fs::write(&input, b"\xff\n").unwrap();
    let run = |args: &[&OsStr]| {
        fixture
            .command(BIN)
            .args(args)
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap()
    };
    let default = run(&[]);
    assert!(!default.status.success());
    for other in ["attach", "mcp-stdio", "host", "decisions-extra"] {
        let result = run(&[other.as_ref()]);
        assert!(!result.status.success());
        assert_eq!(result.stderr, default.stderr);
    }
    let path = fixture
        .dir
        .root()
        .join(OsStr::from_bytes(b"cut-\xff\n\x1b.kinewright"));
    fs::rename(&fixture.project, &path).unwrap();
    let result = run(&["decisions".as_ref(), path.as_os_str()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"[]\n");
    let bad = run(&[
        "decisions".as_ref(),
        path.as_os_str(),
        OsStr::from_bytes(b"goal \xff"),
    ]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("UTF-8"));
    fixture.project = path;
    let review = fixture.confirm("choice Keep moving", b"no\n", || {}, false);
    assert!(review.contains(r"cut-\xff\n\x1b.kinewright"), "{review}");
}

#[test]
fn piped_and_inexact_approvals_leave_no_decisions() {
    let fixture = Fixture::new();
    let (input, mut pipe) = std::io::pipe().unwrap();
    pipe.write_all(b"yes\n").unwrap();
    drop(pipe);
    let result = fixture
        .command(BIN)
        .arg("decisions")
        .arg(&fixture.project)
        .args(["choice", "Play through"])
        .stdin(input)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("terminal"));
    fixture.released();
    for answer in [b"yes \n".as_slice(), b"YES\n", b"\x04"] {
        fixture.confirm("choice Play through", answer, || {}, false);
    }
    assert!(!fixture.log.exists());
    assert_eq!(fs::read(&fixture.project).unwrap(), PROJECT);
}

#[test]
fn pending_recovery_and_failed_admission_leave_no_claim() {
    let fixture = Fixture::new();
    let recovery = fixture.dir.path("Kinewright/recovery");
    fs::create_dir_all(&recovery).unwrap();
    let journal = recovery.join(journal_file_name(&fixture.project));
    fs::write(&journal, b"pending").unwrap();
    let result = fixture.run(&[]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("recovery"));
    assert_eq!(fs::read(&journal).unwrap(), b"pending");
    fixture.released();
    fs::remove_file(journal).unwrap();
    fs::write(&fixture.project, b"broken").unwrap();
    assert!(!fixture.run(&[]).status.success());
    fixture.released();
    assert!(!fixture.log.exists());
}

#[test]
fn stale_and_unreadable_discoveries_report_typed_warnings_on_stderr() {
    let fixture = Fixture::new();
    let owner = acquire_gui_project_lock(&fixture.project).unwrap().handle;
    let discovery = owner.discovery.clone();
    drop(owner);
    let result = fixture.run(&[]);
    assert!(result.status.success(), "{result:?}");
    let warning: Value = serde_json::from_slice(&result.stderr).unwrap();
    assert_eq!(warning["code"], "lock_reclaimed");
    assert_eq!(warning["previous_pid"], std::process::id());
    fixture.released();
    let reader = acquire_gui_project_lock(&fixture.project).unwrap().handle;
    let admitted = kinewright_project::decisions::read_local_project(&reader).unwrap();
    let history = kinewright_project::decisions::Log::open(&reader, &admitted).unwrap();
    assert_eq!(
        history.warning().unwrap()["previous_pid"],
        std::process::id()
    );
    reader.release().unwrap();
    fs::write(discovery, b"unreadable").unwrap();
    let result = fixture.run(&[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"[]\n");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr).unwrap(),
        json!({"code":"lock_reclaimed", "previous_unreadable":true})
    );
    fixture.released();
}

#[test]
fn terminal_changes_reopen_page_and_require_the_reviewed_project_and_log() {
    let fixture = Fixture::new();
    let incident = fixture.project.with_extension("kinewright-incidents");
    fs::write(&incident, b"unchanged").unwrap();
    fixture.confirm("avoid A freeze | It hid the pass", b"yes\n", || {}, true);
    for version in 1..=8 {
        let review = fixture.confirm(
            &format!("revise d1.{version} Freeze {version} | Reason {version}"),
            b"yes\n",
            || {},
            true,
        );
        assert!(review.contains(fixture.project.to_str().unwrap()));
        assert!(review.contains(&format!("d1.{version}")));
        assert!(review.contains(&format!("Reason {version}")));
    }
    assert_eq!(
        fixture.read(&["list"]),
        json!([{"handle":"d1.9","kind":"avoid",
        "text":"Freeze 8","why":"Reason 8","via":"terminal"}])
    );
    let page = fixture.read(&["history", "d1"]);
    assert_eq!(page["next_offset"], 8);
    assert_eq!(page["events"][0]["handle"], "d1.9");
    assert!(page["events"][0]["unix_seconds"].as_u64().unwrap() > 0);
    let older = fixture.read(&["history", "d1", "8"]);
    assert_eq!(older["events"][0]["why"], "It hid the pass");
    assert_eq!(older["next_offset"], Value::Null);

    let bytes = fs::read(&fixture.log).unwrap();
    let replace = |path: &PathBuf, data: &[u8]| {
        let tmp = fixture.dir.path("replacement");
        fs::write(&tmp, data).unwrap();
        fs::rename(tmp, path).unwrap();
    };
    fixture.confirm(
        "goal Show the turnover",
        b"yes\n",
        || replace(&fixture.log, &bytes),
        false,
    );
    assert_eq!(fs::read(&fixture.log).unwrap(), bytes);
    fixture.confirm(
        "retire d1.9 | New cut",
        b"yes\n",
        || replace(&fixture.project, PROJECT),
        false,
    );
    assert_eq!(fs::read(&fixture.log).unwrap(), bytes);
    assert!(!fixture.run(&["list"]).status.success());
    let review = fixture.confirm("reattach", b"no\n", || {}, false);
    assert!(review.contains("It hid the pass") && review.contains("Reason 8"));
    assert_eq!(fs::read(&fixture.log).unwrap(), bytes);
    fixture.confirm(
        "reattach",
        b"yes\n",
        || replace(&fixture.project, PROJECT),
        false,
    );
    assert_eq!(fs::read(&fixture.log).unwrap(), bytes);
    assert!(!fixture.run(&["list"]).status.success());
    fixture.confirm("reattach", b"yes\n", || {}, true);
    assert_eq!(fixture.read(&["history", "d1"]), page);
    assert_eq!(fs::read(&fixture.project).unwrap(), PROJECT);
    assert_eq!(fs::read(incident).unwrap(), b"unchanged");
}

#[test]
fn asking_for_help_or_naming_a_missing_project_does_not_create_a_lock() {
    let fixture = Fixture::new();
    let top = fixture.command(BIN).arg("--help").output().unwrap();
    assert!(top.status.success());
    let help = String::from_utf8(top.stdout).unwrap();
    assert!(help.contains("decisions") && help.contains("mcp-stdio"));
    fs::write(fixture.dir.path("notes.txt"), b"notes").unwrap();
    fs::write(fixture.dir.path("broken.kinewright"), b"broken").unwrap();
    for arg in [
        "missing.kinewright",
        "tmp",
        "notes.txt",
        "broken.kinewright",
        "--help",
        "-h",
    ] {
        let output = fixture
            .command(BIN)
            .current_dir(fixture.dir.root())
            .args(["decisions", arg])
            .output()
            .unwrap();
        let path = fixture.dir.path(arg);
        assert!(
            !kinewright_project::lockfile::lockfile_path_for_project(Some(&path))
                .unwrap()
                .exists()
        );
        if arg.starts_with('-') {
            assert!(output.status.success(), "{output:?}");
            let usage = String::from_utf8(output.stdout).unwrap();
            assert!(
                usage.contains("reattach") && usage.contains("history"),
                "{usage}"
            );
        } else {
            assert!(!output.status.success());
        }
    }
}

#[test]
fn interrupting_a_confirmation_releases_the_project() {
    let fixture = Fixture::new();
    fixture.confirm("style Lower case", b"\x03", || {}, false);
    assert!(!fixture.log.exists());
    assert_eq!(fixture.read(&[]), json!([]));
    assert!(!fixture.log.exists());
}

#[test]
fn a_different_file_with_the_same_stem_cannot_consume_a_reclaim_notice() {
    let fixture = Fixture::new();
    let owner = acquire_gui_project_lock(&fixture.project).unwrap().handle;
    let discovery = owner.discovery.clone();
    let busy = fixture.run(&[]);
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("/decisions"));
    drop(owner);
    let saved = fs::read(&discovery).unwrap();
    for (extension, bytes) in [
        ("json", PROJECT),
        ("kinewright-incidents", &b"incidents"[..]),
    ] {
        let other = fixture.project.with_extension(extension);
        fs::write(&other, bytes).unwrap();
        let output = fixture
            .command(BIN)
            .arg("decisions")
            .arg(&other)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(fs::read(&discovery).unwrap(), saved);
        assert!(!fixture.log.exists());
    }
    let result = fixture.run(&[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr).unwrap()["previous_pid"],
        std::process::id()
    );
    fixture.released();
}

#[test]
fn opening_incidents_as_decisions_preserves_an_unreadable_discovery() {
    let fixture = Fixture::new();
    let discovery = discovery_path_for_project(Some(&fixture.project)).unwrap();
    fs::write(&discovery, b"interrupted claim").unwrap();
    let incidents = fixture.project.with_extension("kinewright-incidents");
    fs::write(&incidents, b"incidents").unwrap();
    let output = fixture
        .command(BIN)
        .arg("decisions")
        .arg(&incidents)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(&discovery).unwrap(), b"interrupted claim");
    assert!(!fixture.log.exists());
}

#[test]
fn a_live_editor_takes_precedence_over_a_partly_written_project() {
    let fixture = Fixture::new();
    let owner = acquire_gui_project_lock(&fixture.project).unwrap().handle;
    let claim = fs::read(&owner.discovery).unwrap();
    fs::write(&fixture.project, b"{").unwrap();
    let result = fixture.run(&[]);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("/decisions"),
        "{result:?}"
    );
    assert_eq!(fs::read(&owner.discovery).unwrap(), claim);
    assert!(!fixture.log.exists());
    owner.release().unwrap();
    let invalid = fixture.run(&[]);
    assert!(!invalid.status.success());
    fixture.released();
    assert!(!fixture.log.exists());
}

#[test]
fn an_ambiguous_unreadable_claim_is_left_for_the_editor() {
    let fixture = Fixture::new();
    let discovery = discovery_path_for_project(Some(&fixture.project)).unwrap();
    fs::write(&discovery, b"partial notice").unwrap();
    let other = fixture.project.with_extension("json");
    let custom = fixture.project.with_extension("cut");
    for (candidate, sibling, bytes) in [
        (&other, &fixture.project, PROJECT),
        (&fixture.project, &other, PROJECT),
        (&other, &fixture.project, b"{"),
        (&fixture.project, &other, b""),
        (&fixture.project, &custom, b"  {"),
    ] {
        fs::write(candidate, PROJECT).unwrap();
        fs::write(sibling, bytes).unwrap();
        let result = fixture
            .command(BIN)
            .arg("decisions")
            .arg(candidate)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("same name"),
            "{result:?}"
        );
        assert_eq!(fs::read(&discovery).unwrap(), b"partial notice");
        assert!(!fixture.log.exists());
        fs::remove_file(sibling).unwrap();
    }
    let incidents = kinewright_project::sidecar_path_for_project(Some(&fixture.project)).unwrap();
    let digest = kinewright_project::digest_bytes(PROJECT);
    let bytes = kinewright_project::build_sidecar_bytes(&[], &digest, &digest).unwrap();
    fs::write(&incidents, &bytes).unwrap();
    fs::write(fixture.project.with_extension("txt"), b"unrelated text").unwrap();
    let result = fixture.run(&[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr).unwrap()["previous_unreadable"],
        true
    );
    assert_eq!(fs::read(incidents).unwrap(), bytes);
    fixture.released();
}
