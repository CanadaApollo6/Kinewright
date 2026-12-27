use kinewright_project::{
    AcquiredLock, LockMode, LockfileError, LockfileHandle, acquire_project_lock,
    decisions::{Author, Log, Request, parse, read_local_project},
    default_recovery_directory, reclaim_warning_json, reclaim_warning_json_unreadable,
};
use std::{
    error::Error,
    ffi::OsString,
    io::{self, BufRead as _, IsTerminal as _, Read as _, Write},
    path::Path,
};

enum Command {
    Editor(Request),
    Reattach,
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn Error>> {
    let project = args
        .next()
        .ok_or("Usage: kinewright decisions <project> [command]")?;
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
    let acquired =
        match acquire_project_lock(Path::new(&project), LockMode::Headless, "", &recovery) {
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
    review(&mut out)?;
    writeln!(out, "Type yes to confirm.")?;
    out.flush()?;
    let mut answer = Vec::new();
    input.lock().take(4).read_until(b'\n', &mut answer)?;
    if answer != b"yes\n" {
        return Err("Cancelled.".into());
    }
    Ok(())
}
