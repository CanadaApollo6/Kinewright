use kinewright_project::{
    AcquiredLock, LockfileError, LockfileHandle,
    decisions::{Author, Log, Request, parse, read_local_project},
    default_recovery_directory,
    lockfile::acquire_decisions_lock,
    reclaim_warning_json, reclaim_warning_json_unreadable,
};
use std::{
    error::Error,
    ffi::OsString,
    io::{self, BufRead as _, IsTerminal as _, Read as _, Write},
    path::Path,
};

pub(super) const USAGE: &str = "Usage: kinewright decisions <project> [command]
  list
  history [dN] [offset]
  goal|style|choice <text> [| <reason>]
  avoid <text> | <reason>
  revise dN.V <text> | <reason>
  retire dN.V | <reason>
  reattach";

enum Command {
    Editor(Request),
    Reattach,
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn Error>> {
    let project = args.next().ok_or(USAGE)?;
    if project == "-h" || project == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let tail = args
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Use UTF-8 for the decisions command.")?
        .join(" ");
    let command = match tail.as_str() {
        "reattach" => Command::Reattach,
        _ => Command::Editor(parse(&tail)?),
    };

    let recovery = default_recovery_directory()?;
    let acquired = match acquire_decisions_lock(Path::new(&project), &recovery) {
        Ok(acquired) => acquired,
        Err(LockfileError::Contention { .. }) => {
            return Err("The project is open. Use /decisions in the editor.".into());
        }
        Err(error) => return Err(error.into()),
    };
    let result = execute(&acquired, command);
    let verified = acquired.handle.verify();
    let released = acquired.handle.release();
    result?;
    verified?;
    released?;
    Ok(())
}

fn execute(acquired: &AcquiredLock, command: Command) -> Result<(), Box<dyn Error>> {
    if acquired.reclaimed_unreadable {
        writeln!(io::stderr(), "{}", reclaim_warning_json_unreadable())?;
    } else if let Some(previous) = &acquired.reclaimed {
        writeln!(io::stderr(), "{}", reclaim_warning_json(previous))?;
    }

    let owner = &acquired.handle;
    let admission = read_local_project(owner)?;
    let log = Log::open(owner, &admission)?;
    let Command::Editor(request) = command else {
        let detached = log.detached_history(owner)?;
        confirm(owner, |out| {
            writeln!(out, "Detached history")?;
            out.write_all(&detached.encode())?;
            writeln!(out, "Reattach decisions {}", detached.standing())
        })?;
        log.reattach(owner, &admission)?;
        return Ok(());
    };

    let (_, history) = log.view(owner)?;
    match request {
        Request::List => writeln!(io::stdout(), "{}", history.standing())?,
        Request::History { id, offset } => writeln!(io::stdout(), "{}", history.page(id, offset)?)?,
        Request::Change(change) => {
            // Only Log::apply assigns the recorded time. Omit the preview's placeholder.
            let preview = history.apply(change.clone(), Author::Terminal, 1)?;
            let mut page = preview.page(None, 0)?;
            let proposed = &mut page["events"][0];
            proposed
                .as_object_mut()
                .ok_or("Cannot preview this decision.")?
                .remove("unix_seconds");
            confirm(owner, |out| {
                writeln!(out, "Current {}", history.standing())?;
                writeln!(out, "Proposed {proposed}")
            })?;
            log.apply(owner, &admission, change, Author::Terminal)?;
        }
    }
    Ok(())
}

fn confirm(
    owner: &LockfileHandle,
    review: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<(), Box<dyn Error>> {
    let input = io::stdin();
    let mut out = io::stderr().lock();
    if !input.is_terminal() || !out.is_terminal() {
        return Err("Confirm decision changes in an interactive terminal.".into());
    }
    let project = owner.resolved_identity();
    match project.to_str() {
        Some(path) => writeln!(out, "Project \"{}\"", path.escape_debug())?,
        None => writeln!(
            out,
            "Project \"{}\"",
            project.as_os_str().as_encoded_bytes().escape_ascii()
        )?,
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    runtime.block_on(async {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let mut terminate = signal(SignalKind::terminate())?;
        review(&mut out)?;
        rustix::termios::tcflush(&input, rustix::termios::QueueSelector::IFlush)?;
        writeln!(out, "Type yes to confirm.")?;
        out.flush()?;
        let (send, answer) = tokio::sync::oneshot::channel();
        std::thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let read = input.lock().take(4).read_until(b'\n', &mut bytes);
            let _ = send.send(read.map(|_| bytes == b"yes\n"));
        })?;
        let confirmed = tokio::select! {
            biased;
            _ = interrupt.recv() => false,
            _ = hangup.recv() => false,
            _ = terminate.recv() => false,
            value = answer => value??,
        };
        if !confirmed {
            return Err("Cancelled.".into());
        }
        Ok(())
    })
}
