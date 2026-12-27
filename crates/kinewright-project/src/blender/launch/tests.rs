use super::*;

fn argv(device: Option<(Device, bool)>) -> Vec<String> {
    let cmd = command(
        Path::new("/usr/bin/blender"),
        Path::new("/tmp/test"),
        device,
        "kw-test.scope",
    )
    .unwrap();
    assert_eq!(cmd.get_program(), "/usr/bin/systemd-run");
    cmd.get_args()
        .map(|arg| arg.to_str().unwrap().to_string())
        .collect()
}

#[test]
fn every_invocation_is_isolated_including_version() {
    for device in [
        None,
        Some((Device::Inspect, false)),
        Some((Device::Cpu, false)),
        Some((Device::Eevee, false)),
        Some((Device::Compute, true)),
    ] {
        let args = argv(device);
        for needed in [
            "--scope",
            "--user",
            "MemoryMax=6G",
            "MemorySwapMax=0",
            "TasksMax=512",
            "OOMPolicy=kill",
            "/usr/bin/bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--factory-startup",
            "--offline-mode",
        ] {
            assert!(args.iter().any(|v| v == needed), "{needed}");
        }
        assert!(args.iter().any(|v| v.starts_with("RuntimeMaxSec=")));
        assert!(args.iter().any(|v| v
            == if device.is_some_and(|(_, scripts)| scripts) {
                "--enable-autoexec"
            } else {
                "--disable-autoexec"
            }));
        assert_eq!(args.iter().any(|v| v == "--version"), device.is_none());
        assert_eq!(
            args.iter().any(|v| v == "/run/scene.blend"),
            device.is_some()
        );
        assert!(
            !args
                .iter()
                .any(|v| v.contains("DISPLAY") || v.contains("DBUS") || v.starts_with("/dev/snd"))
        );
        if device.is_none_or(|(which, _)| matches!(which, Device::Cpu | Device::Inspect)) {
            assert!(!args.iter().any(|v| v == "--dev-bind" || v == "/sys"));
        }
    }
}

#[test]
fn version_and_render_commands_never_bind_the_install_parent() {
    let cmd = command(
        Path::new("/opt/my-install/blender"),
        Path::new("/tmp/test"),
        None,
        "kw-test.scope",
    )
    .unwrap();
    assert!(!cmd.get_args().any(|a| a == "/opt/my-install"));
    assert!(cmd.get_args().any(|a| a == "/opt/my-install/blender"));
}

#[test]
fn executable_selection_cannot_supply_a_command_or_directory() {
    for name in ["blender", "/usr/bin/python", "/tmp/blender/../blender", ""] {
        assert!(
            command(
                Path::new(name),
                Path::new("/tmp/test"),
                None,
                "kw-test.scope"
            )
            .is_err()
        );
    }
}

#[test]
fn only_regular_single_link_outputs_inside_the_limit_are_read() {
    use std::os::unix::process::ExitStatusExt as _;
    let stage = Stage::new().unwrap();
    let out = stage.dir.join("out");
    fs::write(out.join("frame"), b"1234").unwrap();
    fs::write(out.join("empty"), b"").unwrap();
    fs::create_dir(out.join("folder")).unwrap();
    std::os::unix::fs::symlink("frame", out.join("link")).unwrap();
    let done = Stopped {
        stage,
        report: Report {
            status: std::process::ExitStatus::from_raw(0),
            oom: false,
            interrupted: false,
            output: String::new(),
            peak: 0,
        },
    };
    assert_eq!(done.read("frame", 4).unwrap(), b"1234");
    for bad in ["empty", "folder", "link", "../request.json", "/out/frame"] {
        assert!(done.read(bad, 10).is_err());
    }
    assert!(done.read("frame", 3).is_err());
    fs::hard_link(out.join("frame"), out.join("alias")).unwrap();
    assert!(done.read("frame", 4).is_err());
}
