//! The worker stays blocked on stdin until its own cgroup limits are in force.
use std::{
    fs,
    io::{self, Read, Write as _},
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::{Child, ExitStatus},
    thread::sleep,
    time::{Duration, Instant},
};

use rustix::fs::{OFlags, fcntl_setfl};

use super::command::user_tool;

const POLL: Duration = Duration::from_millis(40);
const START: Duration = Duration::from_secs(10);

fn number(group: &Path, name: &str) -> Option<u64> {
    fs::read_to_string(group.join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn limited(group: &Path) -> bool {
    number(group, "memory.max") == Some(6 << 30)
        && number(group, "memory.swap.max") == Some(0)
        && number(group, "memory.oom.group") == Some(1)
        && number(group, "pids.max") == Some(512)
}

fn empty(group: &Path) -> bool {
    match fs::read_to_string(group.join("cgroup.events")) {
        Ok(events) => events.lines().any(|line| line == "populated 0"),
        Err(e) => e.kind() == io::ErrorKind::NotFound && matches!(group.try_exists(), Ok(false)),
    }
}

#[derive(Debug)]
pub(super) struct Scope {
    child: Child,
    unit: String,
    group: Option<PathBuf>,
    drained: Option<bool>,
}

impl Scope {
    pub(super) fn new(child: Child, unit: String) -> Self {
        Self {
            child,
            unit,
            group: None,
            drained: None,
        }
    }

    fn attach(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
        let proc = PathBuf::from(format!("/proc/{}/cgroup", self.child.id()));
        let begin = Instant::now();
        while begin.elapsed() < START {
            if cancelled() {
                return Err("Blender cancelled.".into());
            }
            if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Err("Cannot start Blender in isolation. Check bubblewrap and the systemd user session.".into());
            }
            if let Ok(current) = fs::read_to_string(&proc)
                && let Some(path) = current.trim().strip_prefix("0::/")
                && Path::new(path)
                    .file_name()
                    .is_some_and(|v| v == self.unit.as_str())
            {
                let group = Path::new("/sys/fs/cgroup").join(path);
                self.group = Some(group.clone());
                if !limited(&group) {
                    return Err("Cannot apply Blender resource limits.".into());
                }
                if let Some(mut stdin) = self.child.stdin.take() {
                    stdin
                        .write_all(b"1\n")
                        .map_err(|_| "Blender isolation failed.")?;
                    return Ok(());
                }
                break;
            }
            sleep(Duration::from_millis(10));
        }
        Err("Cannot confirm the Blender scope.".into())
    }

    fn kill_unit(&self) {
        let _ = user_tool("/usr/bin/systemctl")
            .args([
                "--user",
                "--no-ask-password",
                "kill",
                "--signal=SIGKILL",
                "--kill-whom=all",
                &self.unit,
            ])
            .status();
    }

    fn stop(&mut self) {
        self.kill_unit();
        let _ = self.child.kill();
    }

    fn finish(&mut self, peak: &mut u64, oom: &mut bool) -> Result<(), String> {
        self.drained = Some(false);
        let group = self
            .group
            .as_ref()
            .ok_or("Cannot confirm the Blender scope.")?;
        let begin = Instant::now();
        let mut sent_stop = false;
        while !empty(group) {
            self.sample(peak, oom);
            if begin.elapsed() > Duration::from_secs(5) {
                return Err("Blender is still running. No files were imported.".into());
            }
            if !sent_stop && begin.elapsed() > Duration::from_millis(100) {
                self.kill_unit();
                sent_stop = true;
            }
            sleep(Duration::from_millis(10));
        }
        self.sample(peak, oom);
        self.drained = Some(true);
        Ok(())
    }

    pub(super) fn shutdown(&mut self) -> bool {
        if self.drained.is_none() {
            self.stop();
            let _ = self.child.wait();
            if self.group.is_some() {
                let _ = self.finish(&mut 0, &mut false);
            } else {
                self.drained = Some(true);
            }
            if self.drained == Some(true) && !self.collect_result(None) && self.group.is_none() {
                self.drained = Some(false);
            }
        }
        self.drained == Some(true)
    }

    fn sample(&self, peak: &mut u64, oom: &mut bool) {
        if let Some(group) = &self.group {
            *peak = (*peak).max(number(group, "memory.peak").unwrap_or_default());
            *oom |= fs::read_to_string(group.join("memory.events")).is_ok_and(|stats| {
                stats
                    .lines()
                    .any(|line| line.starts_with("oom_kill ") && line != "oom_kill 0")
            });
        }
    }

    // An empty cgroup can precede systemd recording the failure.
    fn collect_result(&self, report: Option<&mut Report>) -> bool {
        let started = Instant::now();
        let terminal = final_properties(
            report,
            || {
                let output = user_tool("/usr/bin/systemctl")
                    .args([
                        "--user",
                        "--no-ask-password",
                        "show",
                        "--property=ActiveState,Result,MemoryPeak",
                        &self.unit,
                    ])
                    .stdout(std::process::Stdio::piped())
                    .output()
                    .ok()?;
                output
                    .status
                    .success()
                    .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
            },
            || {
                if started.elapsed() >= Duration::from_secs(3) {
                    return false;
                }
                sleep(POLL);
                true
            },
        );
        if terminal
            .as_deref()
            .is_some_and(|p| p.lines().any(|line| line == "ActiveState=failed"))
        {
            self.reset_failure();
        }
        terminal.is_some()
    }

    fn reset_failure(&self) {
        let _ = user_tool("/usr/bin/systemctl")
            .args(["--user", "--no-ask-password", "reset-failed", &self.unit])
            .status();
    }

    pub(super) fn wait(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u32),
    ) -> Result<Report, String> {
        let mut stdout = Pipe::new(self.child.stdout.take(), true)?;
        let mut stderr = Pipe::new(self.child.stderr.take(), false)?;
        self.attach(cancelled)?;
        let mut peak = 0;
        let mut oom = false;
        let mut interrupted = false;
        let mut parser = Lines::default();
        let status = loop {
            self.sample(&mut peak, &mut oom);
            stdout.drain(|bytes| parser.feed(bytes, progress))?;
            stderr.drain(|_| {})?;
            if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            if cancelled() {
                interrupted = true;
                self.stop();
                break self.child.wait().map_err(|e| e.to_string())?;
            }
            sleep(POLL);
        };
        self.sample(&mut peak, &mut oom);
        self.finish(&mut peak, &mut oom)?;

        let mut report = Report {
            status,
            peak,
            oom,
            interrupted,
            output: String::new(),
            timed_out: false,
        };
        self.collect_result(Some(&mut report));
        while stdout.drain(|bytes| parser.feed(bytes, progress))? {}
        while stderr.drain(|_| {})? {}
        report.output = String::from_utf8_lossy(&stdout.prefix).into_owned();
        Ok(report)
    }
}

fn final_properties(
    mut report: Option<&mut Report>,
    mut query: impl FnMut() -> Option<String>,
    mut retry: impl FnMut() -> bool,
) -> Option<String> {
    loop {
        if let Some(properties) = query() {
            if let Some(info) = report.as_deref_mut() {
                info.include_unit(&properties);
            }
            if properties
                .lines()
                .any(|line| matches!(line, "ActiveState=inactive" | "ActiveState=failed"))
            {
                return Some(properties);
            }
        }
        if !retry() {
            return None;
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug)]
pub(in super::super) struct Report {
    pub status: ExitStatus,
    pub peak: u64,
    pub oom: bool,
    pub interrupted: bool,
    pub timed_out: bool,
    pub output: String,
}

impl Report {
    fn include_unit(&mut self, properties: &str) {
        for line in properties.lines() {
            if line == "Result=oom-kill" {
                self.oom = true;
            }
            if line == "Result=timeout" {
                self.timed_out = true;
            }
            if let Some(value) = line.strip_prefix("MemoryPeak=")
                && let Ok(peak) = value.parse::<u64>()
                && peak != u64::MAX
            {
                self.peak = self.peak.max(peak);
            }
        }
    }
}

struct Pipe<R> {
    source: R,
    prefix: Vec<u8>,
    capture: bool,
}

impl<R: Read + AsFd> Pipe<R> {
    fn new(pipe: Option<R>, capture: bool) -> Result<Self, String> {
        let pipe = pipe.ok_or("Missing Blender output pipe.")?;
        fcntl_setfl(&pipe, OFlags::NONBLOCK).map_err(|err| err.to_string())?;
        Ok(Self {
            source: pipe,
            prefix: Vec::new(),
            capture,
        })
    }

    fn drain(&mut self, mut visit: impl FnMut(&[u8])) -> Result<bool, String> {
        let mut buf = [0; 8192];
        for _ in 0..32 {
            match self.source.read(&mut buf) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    visit(&buf[..n]);
                    if self.capture {
                        let keep = n.min(65536 - self.prefix.len());
                        self.prefix.extend_from_slice(&buf[..keep]);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.to_string()),
            }
        }
        Ok(true)
    }
}

// Output can report progress. Only verified files count towards completion.
#[derive(Default)]
struct Lines(Vec<u8>);
impl Lines {
    fn feed(&mut self, bytes: &[u8], progress: &mut dyn FnMut(u32)) {
        for &byte in bytes {
            if byte == b'\n' {
                if let Some(number) = self.0.strip_prefix(b"frame ")
                    && let Ok(text) = std::str::from_utf8(number)
                    && let Some((text, _)) = text.split_once('/')
                    && let Ok(done @ 1..=100_000) = text.parse::<u32>()
                {
                    progress(done);
                }
                self.0.clear();
            } else if self.0.len() < 128 {
                self.0.push(byte);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Stage;
    use super::*;

    #[test]
    fn all_four_resource_controllers_are_required() {
        let tmp = Stage::at(&std::env::temp_dir()).unwrap();
        for (key, value) in [
            ("memory.max", "6442450944"),
            ("memory.swap.max", "0"),
            ("memory.oom.group", "1"),
            ("pids.max", "512"),
        ] {
            assert!(!limited(&tmp.dir));
            fs::write(tmp.dir.join(key), value).unwrap();
        }
        assert!(limited(&tmp.dir));
        for (key, invalid) in [
            ("memory.max", "max"),
            ("memory.swap.max", "1073741824"),
            ("memory.oom.group", "0"),
            ("pids.max", "max"),
        ] {
            let path = tmp.dir.join(key);
            let prev = fs::read(&path).unwrap();
            fs::write(&path, invalid).unwrap();
            assert!(!limited(&tmp.dir));
            fs::write(path, prev).unwrap();
        }
    }

    #[test]
    fn files_must_wait_for_an_empty_or_removed_scope() {
        let tmp = Stage::at(&std::env::temp_dir()).unwrap();
        assert!(!empty(&tmp.dir));
        let events = tmp.dir.join("cgroup.events");
        fs::write(&events, "populated 1\nfrozen 0\n").unwrap();
        assert!(!empty(&tmp.dir));
        fs::write(events, "populated 0\nfrozen 0\n").unwrap();
        assert!(empty(&tmp.dir));
        let path = tmp.dir.clone();
        drop(tmp);
        assert!(empty(&path));
    }

    #[test]
    fn a_failed_poll_or_deactivating_scope_is_not_final() {
        let final_reply = "ActiveState=failed\nResult=timeout";
        let mut replies = [
            None,
            Some(""),
            Some("ActiveState=active"),
            Some("ActiveState=deactivating"),
            Some(final_reply),
        ]
        .into_iter();
        let result = final_properties(None, || replies.next().unwrap().map(str::to_owned), || true);
        assert_eq!(result.as_deref(), Some(final_reply));
        assert!(
            final_properties(None, || Some("ActiveState=deactivating".into()), || false).is_none()
        );
        assert_eq!(
            final_properties(None, || Some("ActiveState=inactive".into()), || false).as_deref(),
            Some("ActiveState=inactive")
        );
    }

    #[test]
    fn final_unit_status_survives_a_missing_last_memory_sample() {
        use std::os::unix::process::ExitStatusExt as _;
        let mut report = Report {
            status: ExitStatus::from_raw(9),
            peak: 103,
            oom: false,
            interrupted: false,
            timed_out: false,
            output: String::new(),
        };
        assert!(
            final_properties(
                Some(&mut report),
                || Some("ActiveState=deactivating\nResult=timeout\nMemoryPeak=1234".into()),
                || false
            )
            .is_none()
        );
        assert!(report.timed_out);
        assert_eq!(report.peak, 1234);
        report.timed_out = false;
        report.include_unit("MemoryPeak=1073741824\nResult=oom-kill\n");
        assert!(report.oom && !report.timed_out);
        assert_eq!(report.peak, 1 << 30);
        report.oom = false;
        report.include_unit("MemoryPeak=18446744073709551615\nResult=timeout\n");
        assert!(report.timed_out && !report.oom);
        assert_eq!(report.peak, 1 << 30);
    }

    #[test]
    fn progress_is_bounded_and_handles_split_lines() {
        let mut lines = Lines::default();
        let mut done = Vec::new();
        for text in [
            b"header\nfra".as_slice(),
            b"me 23/50\nframe 100001/100002\nframe 0/2\nframe 42/80\n",
        ] {
            lines.feed(text, &mut |n| done.push(n));
        }
        lines.feed(&vec![b'x'; 1 << 20], &mut |_| panic!());
        assert_eq!(lines.0.len(), 128);
        assert_eq!(done, [23, 42]);
    }
}
