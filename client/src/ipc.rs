use anyhow::{Result, anyhow, ensure};
use rustix::process::geteuid;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt},
            net::SocketAddr,
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};

const MAX: usize = 1024 * 1024;
const IO_LIMIT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Request {
    cmd: String,
    data: Value,
}

pub struct Call {
    pub cmd: String,
    pub data: Value,
    pub reply: oneshot::Sender<Value>,
}

fn checked_run(run: &Path) -> Result<fs::File> {
    let meta = run.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == geteuid().as_raw() && meta.mode() & 0o077 == 0,
        "unsafe IPC directory"
    );
    let file = fs::File::open(run)?;
    let opened = file.metadata()?;
    ensure!(
        (opened.dev(), opened.ino()) == (meta.dev(), meta.ino()),
        "IPC directory changed"
    );
    Ok(file)
}

pub fn socket_path(dir: &Path, run: &fs::File) -> PathBuf {
    let path = dir.join("run/muse.sock");
    if SocketAddr::from_pathname(&path).is_ok() {
        return path;
    }
    // Keep run open while using this short Linux alias for the same socket.
    format!("/proc/self/fd/{}/muse.sock", run.as_raw_fd()).into()
}

fn same_user(stream: &UnixStream) -> bool {
    stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == geteuid().as_raw())
}

pub fn open_run(dir: &Path) -> Result<fs::File> {
    let run = dir.join("run");
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&run)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    checked_run(&run)
}

pub async fn serve(dir: &Path, tx: mpsc::Sender<Call>) -> Result<()> {
    let lock = open_run(dir)?;
    lock.try_lock()
        .map_err(|_| anyhow!("cannot lock IPC directory"))?;
    let path = socket_path(dir, &lock);
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.file_type().is_socket() && meta.uid() == geteuid().as_raw(),
            "unsafe IPC socket"
        );
        ensure!(
            matches!(timeout(IO_LIMIT, UnixStream::connect(&path)).await, Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused),
            "IPC socket in use"
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            conn = listener.accept() => {
                let (stream, _) = conn?;
                if same_user(&stream) {
                    tasks.spawn(handle(stream, tx.clone()));
                }
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

async fn read<T: DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    let len = stream.read_u32().await? as usize;
    ensure!(len <= MAX, "IPC message too large");
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid IPC message"))
}

async fn write(stream: &mut UnixStream, value: Value) -> Result<()> {
    let bytes = serde_json::to_vec(&value).map_err(|_| anyhow!("invalid IPC message"))?;
    ensure!(bytes.len() <= MAX, "IPC message too large");
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

pub fn wait_timeout(secs: Option<i64>) -> Result<Duration> {
    let secs = secs.unwrap_or(3600);
    ensure!(
        (60..=86400).contains(&secs),
        "wait_timeout_secs must be in 60..=86400 seconds"
    );
    Ok(Duration::from_secs(secs as u64))
}

fn limit(cmd: &str, data: &Value) -> Result<Duration> {
    if cmd == "wait" {
        // Both ends use the same deadline length. Older callers send null.
        wait_timeout(Option::<i64>::deserialize(data)?)
    } else {
        Ok(Duration::from_secs(90))
    }
}

async fn handle(mut stream: UnixStream, tx: mpsc::Sender<Call>) -> Result<()> {
    let Request { cmd, data } = timeout(IO_LIMIT, read(&mut stream)).await??;
    // Probe the local event loop even while the WebSocket is reconnecting.
    if cmd == "ping" {
        return timeout(IO_LIMIT, write(&mut stream, json!({"pong":true}))).await?;
    }
    let wait = cmd == "wait";
    let (reply, rx) = oneshot::channel();
    let result = tokio::select! {
        _ = stream.read_u8() => return Ok(()),
        result = timeout(limit(&cmd, &data)?, async move {
            tx.send(Call {cmd, data, reply}).await.map_err(|_| anyhow!("IPC unavailable"))?;
            Ok::<_, anyhow::Error>(rx.await?)
        }) => result,
    };
    let response = match result {
        Err(_) if wait => json!({"timeout": true}),
        other => other??,
    };
    timeout(IO_LIMIT, write(&mut stream, response)).await?
}

pub async fn ping(stream: &mut UnixStream) -> Result<()> {
    ensure!(same_user(stream), "unsafe IPC peer");
    write(stream, json!({"cmd":"ping","data":null})).await?;
    ensure!(
        read::<Value>(stream).await? == json!({"pong":true}),
        "invalid IPC pong"
    );
    Ok(())
}

pub async fn request(dir: &Path, cmd: &str, data: Value) -> Result<Value> {
    let deadline = limit(cmd, &data)?;
    let run = checked_run(&dir.join("run"))?;
    let exchange = async {
        let mut stream = timeout(IO_LIMIT, UnixStream::connect(socket_path(dir, &run))).await??;
        ensure!(same_user(&stream), "unsafe IPC peer");
        timeout(
            IO_LIMIT,
            write(&mut stream, json!({"cmd": cmd, "data": data})),
        )
        .await??;
        // Keep the write half open: EOF cancels the pending call on the server.
        read(&mut stream).await
    };
    match timeout(deadline, exchange).await {
        Err(_) if cmd == "wait" => Ok(json!({"timeout": true})),
        other => other?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn wait_deadline_defaults_and_honors_configured_seconds() {
        assert_eq!(limit("wait", &Value::Null).unwrap().as_secs(), 3600);
        for secs in [60, 7200, 86400] {
            assert_eq!(limit("wait", &json!(secs)).unwrap().as_secs(), secs);
        }
        for secs in [-1, 0, 59, 86401] {
            assert!(limit("wait", &json!(secs)).is_err());
        }
        assert_eq!(limit("check", &Value::Null).unwrap().as_secs(), 90);
    }

    #[tokio::test]
    async fn rejects_oversize_and_redacts_invalid_json() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_u32(MAX as u32 + 1).await.unwrap();
        assert!(read::<Value>(&mut b).await.is_err());
        write(&mut a, json!("private")).await.unwrap();
        assert_eq!(
            read::<Request>(&mut b).await.err().unwrap().to_string(),
            "invalid IPC message"
        );
    }

    #[tokio::test]
    async fn wait_allows_check_and_detects_disconnect() {
        timeout(Duration::from_secs(3), async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_owned();
            let (tx, mut rx) = mpsc::channel(1);
            let server = tokio::spawn(async move { serve(&path, tx).await });
            let path = dir.path();
            while !path.join("run/muse.sock").exists() {
                assert!(!server.is_finished());
                tokio::task::yield_now().await;
            }
            assert_eq!(
                fs::metadata(path.join("run")).unwrap().mode() & 0o777,
                0o700
            );
            assert!(serve(path, mpsc::channel(1).0).await.is_err());
            let seat = path.to_owned();
            let wait = tokio::spawn(async move { request(&seat, "wait", Value::Null).await });
            let mut pending = rx.recv().await.unwrap();
            assert_eq!(pending.cmd, "wait");
            let (result, ()) = tokio::join!(request(path, "check", json!(42)), async {
                let call = rx.recv().await.unwrap();
                assert_eq!(call.cmd, "check");
                call.reply.send(call.data).unwrap();
            });
            assert_eq!(result.unwrap(), json!(42));
            wait.abort();
            pending.reply.closed().await;
            server.abort();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn only_reclaims_stale_socket_in_private_directory() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let socket = run.join("muse.sock");
        fs::create_dir(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, _rx) = mpsc::channel(1);
        assert!(serve(dir.path(), tx.clone()).await.is_err());
        fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&socket, b"keep").unwrap();
        assert!(serve(dir.path(), tx.clone()).await.is_err());
        assert_eq!(fs::read(&socket).unwrap(), b"keep");
        fs::remove_file(&socket).unwrap();
        drop(UnixListener::bind(&socket).unwrap());
        tokio::select! {
            result = serve(dir.path(), tx) => panic!("{result:?}"),
            result = timeout(Duration::from_secs(2), async {
                while UnixStream::connect(&socket).await.is_err() {
                    tokio::task::yield_now().await;
                }
            }) => result.unwrap(),
        }
    }
}
