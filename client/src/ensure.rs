use anyhow::{Context, Result, bail, ensure};
use muse_bridge_client::ipc;
use rustix::process::{Pid, PidfdFlags, Signal, geteuid, pidfd_open, pidfd_send_signal};
use serde_json::{Value, json};
use std::{
    fs::{self, File, TryLockError},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    net::UnixStream,
    time::{sleep, timeout},
};

const PROBE: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_millis(50);

async fn peer(socket: &Path) -> Result<(UnixStream, Pid)> {
    let stream = timeout(PROBE, UnixStream::connect(socket)).await??;
    let cred = stream.peer_cred()?;
    ensure!(cred.uid() == geteuid().as_raw(), "unsafe IPC peer");
    let pid = cred
        .pid()
        .and_then(Pid::from_raw)
        .context("missing IPC PID")?;
    Ok((stream, pid))
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn verify_run(pid: Pid, config: &Path, run: &File) -> Result<()> {
    let proc = Path::new("/proc").join(pid.to_string());
    ensure!(
        same_file(
            &fs::metadata(proc.join("exe"))?,
            &fs::metadata("/proc/self/exe")?
        ),
        "different client executable"
    );
    let args = fs::read(proc.join("cmdline"))?;
    let mut argv = args.split(|b| *b == 0).skip(1);
    ensure!(
        argv.next() == Some(b"--config")
            && argv.next() == Some(config.as_os_str().as_encoded_bytes())
            && argv.next() == Some(b"run")
            && argv.next() == Some(b"")
            && argv.next().is_none(),
        "different client arguments"
    );
    // A path can be replaced while a daemon still owns the old directory.
    let dir = run.metadata()?;
    for entry in fs::read_dir(proc.join("fd"))? {
        if fs::metadata(entry?.path()).is_ok_and(|m| same_file(&m, &dir)) {
            return Ok(());
        }
    }
    bail!("client does not hold this IPC directory")
}

async fn acquire(lock: &File) -> Result<()> {
    while let Err(e) = lock.try_lock() {
        match e {
            TryLockError::WouldBlock => sleep(RETRY).await,
            TryLockError::Error(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub async fn ensure(config: &Path) -> Result<Value> {
    let config = std::path::absolute(config)?;
    let dir = config
        .parent()
        .context("invalid config path")?
        .canonicalize()?;
    let config = dir.join(config.file_name().context("missing config name")?);
    // Serialize periodic invocations through startup; run owns a separate lock.
    let seat = File::open(&dir)?;
    timeout(Duration::from_secs(15), acquire(&seat)).await??;
    let run = ipc::open_run(&dir)?;
    let socket = ipc::socket_path(&dir, &run);
    let action = match run.try_lock() {
        Ok(()) => {
            // The child starts with stderr redirected to /dev/null.
            crate::load_config(&config)?;
            "started"
        }
        Err(TryLockError::Error(e)) => return Err(e.into()),
        Err(TryLockError::WouldBlock) => {
            let (mut stream, pid) = peer(&socket).await?;
            if let Ok(result) = timeout(PROBE, ipc::ping(&mut stream)).await {
                result?;
                return Ok(json!({"action":"running","pid":pid.as_raw_pid()}));
            }
            // Pin the process before checking identity and probing a second time.
            let fd = pidfd_open(pid, PidfdFlags::empty())?;
            verify_run(pid, &config, &run)?;
            let (mut retry, other) = peer(&socket).await?;
            ensure!(other == pid, "IPC peer changed");
            if let Ok(result) = timeout(PROBE, ipc::ping(&mut retry)).await {
                result?;
                return Ok(json!({"action":"running","pid":pid.as_raw_pid()}));
            }
            // Do not stop a hung client if its replacement cannot load the seat.
            crate::settings(&config, None)?;
            verify_run(pid, &config, &run)?;
            pidfd_send_signal(fd, Signal::KILL)?;
            timeout(PROBE, acquire(&run)).await??;
            "restarted"
        }
    };
    // Release the lock to the child, but keep the directory fd for the startup probe.
    run.unlock()?;
    let mut child = Command::new("/proc/self/exe")
        .arg("--config")
        .arg(config)
        .arg("run")
        .env_remove("BRIDGE_SECRET")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    timeout(PROBE, async {
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("client startup failed: {status}");
            }
            if let Ok((mut stream, pid)) = peer(&socket).await {
                ensure!(
                    pid.as_raw_pid() as u32 == child.id(),
                    "unexpected startup peer"
                );
                ipc::ping(&mut stream).await?;
                return Ok(json!({"action":action,"pid":child.id()}));
            }
            sleep(RETRY).await;
        }
    })
    .await?
}
