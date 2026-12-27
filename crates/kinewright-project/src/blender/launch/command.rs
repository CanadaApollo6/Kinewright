use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path},
    process::{Command, Stdio},
};

use super::Device;

pub(super) fn user_tool(name: &str) -> Command {
    let mut command = Command::new(name);
    command
        .env_clear()
        .current_dir("/")
        .env("PATH", "/usr/bin")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::null());
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        command.env("XDG_RUNTIME_DIR", runtime);
    }
    command
}

fn installation(cmd: &mut Command, path: &Path) -> Result<&'static str, String> {
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path.file_name() != Some(OsStr::new("blender"))
    {
        return Err("Choose a Blender executable.".into());
    }
    if path == Path::new("/usr/bin/blender") {
        return Ok("/usr/bin/blender");
    }
    let parent = path
        .parent()
        .ok_or("Missing Blender installation directory.")?;
    cmd.arg("--ro-bind").arg(path).arg("/opt/blender/blender");
    for entry in ["lib", "5.2", "5.3"] {
        let dir = parent.join(entry);
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            cmd.arg("--ro-bind")
                .arg(dir)
                .arg(format!("/opt/blender/{entry}"));
        }
    }
    Ok("/opt/blender/blender")
}

fn graphics(cmd: &mut Command, device: Device) {
    if matches!(device, Device::Cpu | Device::Inspect) {
        return;
    }
    cmd.args(["--ro-bind", "/sys", "/sys"]);
    for n in 128..=191 {
        let node = format!("/dev/dri/renderD{n}");
        if Path::new(&node).exists() {
            cmd.arg("--dev-bind").arg(&node).arg(&node);
        }
    }
    for node in ["/dev/nvidiactl", "/dev/nvidia-uvm"] {
        cmd.args(["--dev-bind-try", node, node]);
    }
    for n in 0..16 {
        let node = format!("/dev/nvidia{n}");
        if Path::new(&node).exists() {
            cmd.arg("--dev-bind").arg(&node).arg(&node);
        }
    }
}

fn sandbox(unit: &str, render: Option<(Device, bool)>) -> Command {
    let mut cmd = user_tool("/usr/bin/systemd-run");
    let timeout = match render {
        None => "RuntimeMaxSec=30s",
        Some((Device::Inspect, _)) => "RuntimeMaxSec=300s",
        Some(_) => "RuntimeMaxSec=21600s",
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--no-ask-password",
            "--unit",
            unit,
            "-p",
            "MemoryMax=6G",
            "-p",
            "MemorySwapMax=0",
            "-p",
            "TasksMax=512",
            "-p",
            "OOMPolicy=kill",
            "-p",
            "TimeoutStopSec=2s",
            "-p",
            timeout,
            "--",
            "/usr/bin/bwrap",
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--new-session",
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
            "--dir",
            "/home/blender",
            "--perms",
            "0700",
            "--dir",
            "/tmp/private",
            "--chdir",
            "/tmp",
            "--ro-bind-try",
            "/etc/fonts",
            "/etc/fonts",
            "--ro-bind-try",
            "/etc/ld.so.cache",
            "/etc/ld.so.cache",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "HOME",
            "/home/blender",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/tmp/private",
            "--setenv",
            "OMP_NUM_THREADS",
            "2",
            "--setenv",
            "OPENBLAS_NUM_THREADS",
            "1",
        ]);
    cmd
}

pub(super) fn command(
    program: &Path,
    stage: &Path,
    render: Option<(Device, bool)>,
    unit: &str,
) -> Result<Command, String> {
    if render == Some((Device::Inspect, true)) {
        return Err("Scene inspection cannot run scripts.".into());
    }
    let mut cmd = sandbox(unit, render);
    let binary = installation(&mut cmd, program)?;
    if let Some((device, _)) = render {
        graphics(&mut cmd, device);
        for file in ["driver.py", "request.json", "scene.blend"] {
            cmd.arg("--ro-bind")
                .arg(stage.join(file))
                .arg(format!("/run/{file}"));
        }
        cmd.arg("--bind").arg(stage.join("out")).arg("/out");
    }
    // EOF is not consent to start. Only fixed code is passed to the shell.
    // Blender and all of its arguments remain positional parameters.
    cmd.args([
        "--",
        "/usr/bin/sh",
        "-c",
        r#"IFS= read -r ready && [ "$ready" = 1 ] && exec "$@""#,
        "blender-start",
        binary,
        "--background",
        "--factory-startup",
        "--offline-mode",
    ]);
    cmd.arg(if render.is_some_and(|(_, scripts)| scripts) {
        "--enable-autoexec"
    } else {
        "--disable-autoexec"
    });
    if let Some((device, _)) = render {
        if device == Device::Eevee {
            cmd.args(["--gpu-backend", "vulkan"]);
        }
        cmd.args([
            "--threads",
            "2",
            "--python-exit-code",
            "4",
            "--python",
            "/run/driver.py",
        ]);
    } else {
        cmd.arg("--version");
    }
    Ok(cmd)
}
