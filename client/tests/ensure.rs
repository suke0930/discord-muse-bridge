use rustix::process::{
    Pid, PidfdFlags, Signal, WaitOptions, getpid, pidfd_open, pidfd_send_signal,
    set_child_subreaper, waitpid,
};
use serde_json::Value;
use std::{
    fs,
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::Path,
    process::{Command, Output, Stdio},
};

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_muse-bridge-client"));
    cmd.env_clear()
        .current_dir(dir)
        .args(["--config", "config.toml", "ensure"]);
    cmd
}

fn seat(prefix: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        dir.path().join("config.toml"),
        "endpoint = 'ws://127.0.0.1:0'",
    )
    .unwrap();
    let secret = dir.path().join(".env");
    fs::write(&secret, "BRIDGE_SECRET=test-only-credential-32-bytes-long").unwrap();
    fs::set_permissions(secret, fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Run(Pid, OwnedFd);

impl Run {
    fn capture(dir: &Path, result: &Value) -> Self {
        let pid = Pid::from_raw(result["pid"].as_i64().unwrap().try_into().unwrap()).unwrap();
        let fd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
        let args = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
        assert!(
            args.ends_with(format!("\0--config\0{}/config.toml\0run\0", dir.display()).as_bytes())
        );
        Self(pid, fd)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = pidfd_send_signal(&self.1, Signal::KILL);
        let _ = waitpid(Some(self.0), WaitOptions::empty());
    }
}

#[test]
fn invalid_wait_timeout_reports_range_before_startup() {
    let dir = tempfile::tempdir().unwrap();
    for secs in [-1, 0, 59, 86401] {
        fs::write(
            dir.path().join("config.toml"),
            format!("endpoint = 'wss://bridge.example.org'\nwait_timeout_secs = {secs}"),
        )
        .unwrap();
        for cmd in ["run", "ensure", "wait"] {
            let output = Command::new(env!("CARGO_BIN_EXE_muse-bridge-client"))
                .env_clear()
                .current_dir(dir.path())
                .args(["--config", "config.toml", cmd])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("wait_timeout_secs") && error.contains("60..=86400"),
                "{cmd}: {error}"
            );
        }
    }
}

#[test]
fn concurrent_start_disconnected_hang_and_stale_socket() {
    exercise_recovery(seat("short-"));
}

#[test]
fn long_seat_path_supports_ensure_cli_and_verified_recovery() {
    let long = seat(&"長い席名".repeat(12));
    assert!(long.path().join("run/muse.sock").as_os_str().len() >= 108);
    exercise_recovery(long);
}

fn exercise_recovery(seat: tempfile::TempDir) {
    set_child_subreaper(Some(getpid())).unwrap();
    let dir = seat.path();
    let first = command(dir).stdout(Stdio::piped()).spawn().unwrap();
    let second = command(dir).output().unwrap();
    let a = success(first.wait_with_output().unwrap());
    let run = Run::capture(dir, &a);
    let b = success(second);
    assert_eq!(a["pid"], b["pid"]);
    assert_ne!(a["action"], b["action"]);
    let alive = success(command(dir).output().unwrap());
    assert_eq!(alive["action"], "running");
    assert_eq!(alive["pid"], a["pid"]);
    let status = Command::new(env!("CARGO_BIN_EXE_muse-bridge-client"))
        .env_clear()
        .arg("--config")
        .arg(dir.join("config.toml"))
        .arg("status")
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&status.stdout).unwrap()["error"],
        "disconnected"
    );

    pidfd_send_signal(&run.1, Signal::STOP).unwrap();
    let ipc = dir.join("run");
    let held = dir.join("held");
    fs::rename(&ipc, &held).unwrap();
    fs::create_dir(&ipc).unwrap();
    fs::set_permissions(&ipc, fs::Permissions::from_mode(0o700)).unwrap();
    let different = fs::File::open(&ipc).unwrap();
    different.try_lock().unwrap();
    fs::rename(held.join("muse.sock"), ipc.join("muse.sock")).unwrap();
    let wrong_dir = command(dir).output().unwrap();
    assert!(!wrong_dir.status.success());
    assert!(
        String::from_utf8_lossy(&wrong_dir.stderr)
            .contains("client does not hold this IPC directory")
    );
    drop(different);
    fs::rename(ipc.join("muse.sock"), held.join("muse.sock")).unwrap();
    fs::remove_dir(&ipc).unwrap();
    fs::rename(held, ipc).unwrap();
    fs::copy(dir.join("config.toml"), dir.join("other.toml")).unwrap();
    let wrong = Command::new(env!("CARGO_BIN_EXE_muse-bridge-client"))
        .env_clear()
        .current_dir(dir)
        .args(["--config", "other.toml", "ensure"])
        .output()
        .unwrap();
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("different client arguments"));
    let copy = dir.join("different-client");
    fs::copy(env!("CARGO_BIN_EXE_muse-bridge-client"), &copy).unwrap();
    let other_binary = Command::new(copy)
        .env_clear()
        .current_dir(dir)
        .args(["--config", "config.toml", "ensure"])
        .output()
        .unwrap();
    assert!(!other_binary.status.success());
    assert!(String::from_utf8_lossy(&other_binary.stderr).contains("different client executable"));
    fs::rename(dir.join(".env"), dir.join("saved.env")).unwrap();
    assert!(!command(dir).output().unwrap().status.success());
    fs::rename(dir.join("saved.env"), dir.join(".env")).unwrap();
    assert!(waitpid(Some(run.0), WaitOptions::NOHANG).unwrap().is_none());
    let restarted = success(command(dir).output().unwrap());
    let replacement = Run::capture(dir, &restarted);
    assert_eq!(restarted["action"], "restarted");
    assert_ne!(run.0, replacement.0);
    drop(replacement);
    let started = success(command(dir).output().unwrap());
    let _new = Run::capture(dir, &started);
    assert_eq!(started["action"], "started");
}

#[test]
fn refuses_unsafe_ipc_and_reports_start_failure() {
    let seat = seat("unsafe-");
    let dir = seat.path();
    let run = dir.join("run");
    fs::create_dir(&run).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    let output = command(dir).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsafe IPC directory"));
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(dir.join(".env")).unwrap();
    let output = command(dir)
        .env("BRIDGE_SECRET", "environment-credential-32-bytes-long")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!run.join("muse.sock").exists());
}
