use std::{fs::File, io::BufReader, path::Path, time::Duration};

use anyhow::{Result, anyhow, ensure};
use futures_util::{
    FutureExt, SinkExt, StreamExt,
    future::{Fuse, FusedFuture},
    stream::FuturesUnordered,
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Instant, sleep_until, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs},
};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request},
        http::{StatusCode, header::AUTHORIZATION},
        protocol::WebSocketConfig,
    },
};

const MAX_BYTES: usize = 1 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(45);

pub struct Call {
    pub request: Value,
    pub reply: oneshot::Sender<Value>,
}

pub fn tls_acceptor(cert: &Path, key: &Path) -> Result<TlsAcceptor> {
    let certs = rustls_pemfile::certs(&mut BufReader::new(File::open(cert)?))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|_| anyhow!("invalid TLS certificate"))?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(File::open(key)?))
        .ok()
        .flatten()
        .ok_or_else(|| anyhow!("invalid TLS key"))?;
    let config = ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| anyhow!("invalid TLS certificate or key"))?;
    Ok(TlsAcceptor::from(std::sync::Arc::new(config)))
}

pub async fn serve(
    listener: TcpListener,
    secret: String,
    tls: Option<TlsAcceptor>,
    arrivals: watch::Receiver<Option<u64>>,
    calls: mpsc::Sender<Call>,
) -> Result<()> {
    serve_monitored(
        listener,
        secret,
        tls,
        arrivals,
        calls,
        watch::channel(None).0,
    )
    .await
}

pub async fn serve_monitored(
    listener: TcpListener,
    secret: String,
    tls: Option<TlsAcceptor>,
    arrivals: watch::Receiver<Option<u64>>,
    calls: mpsc::Sender<Call>,
    absent: watch::Sender<Option<Instant>>,
) -> Result<()> {
    ensure!(
        secret.len() >= 32 && secret.bytes().all(|b| b.is_ascii_graphic()),
        "WebSocket secret must be at least 32 visible ASCII characters"
    );
    let expected = format!("Bearer {secret}");
    let seat = Mutex::new(());
    // Dropping serve cancels both pending handshakes and the active connection.
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            _ = connections.next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < 16 => {
                let (tcp, _) = accepted?;
                connections.push(async {
                    if let Some(tls) = &tls {
                        let stream = timeout(IO_TIMEOUT, tls.accept(tcp)).await??;
                        connection(stream, &expected, &seat, arrivals.clone(), &calls, &absent).await
                    } else {
                        connection(tcp, &expected, &seat, arrivals.clone(), &calls, &absent).await
                    }
                });
            }
        }
    }
}

async fn connection(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    expected: &str,
    seat: &Mutex<()>,
    mut arrivals: watch::Receiver<Option<u64>>,
    calls: &mpsc::Sender<Call>,
    absent: &watch::Sender<Option<Instant>>,
) -> Result<()> {
    let mut permit = None;
    let authorize = |request: &Request, response| {
        let mut headers = request.headers().get_all(AUTHORIZATION).iter();
        let reject = |status| {
            let mut error = ErrorResponse::new(None);
            *error.status_mut() = status;
            error
        };
        if !headers
            .next()
            .is_some_and(|v| bool::from(v.as_bytes().ct_eq(expected.as_bytes())))
            || headers.next().is_some()
        {
            return Err(reject(StatusCode::UNAUTHORIZED));
        }
        permit = Some(seat.try_lock().map_err(|_| reject(StatusCode::CONFLICT))?);
        arrivals.mark_unchanged();
        Ok(response)
    };
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_BYTES))
        .max_message_size(Some(MAX_BYTES));
    let handshake = accept_hdr_async_with_config(stream, authorize, Some(config));
    let ws = timeout(IO_TIMEOUT, handshake).await??;
    absent.send_replace(None);
    let result = session(ws, arrivals, calls).await;
    absent.send_replace(Some(Instant::now()));
    result
}

async fn session(
    mut ws: tokio_tungstenite::WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    mut arrivals: watch::Receiver<Option<u64>>,
    calls: &mpsc::Sender<Call>,
) -> Result<()> {
    let mut pending = Fuse::<oneshot::Receiver<Value>>::terminated();
    let mut deadline = Instant::now() + IDLE;
    loop {
        let outgoing = tokio::select! {
            _ = sleep_until(deadline) => break,
            changed = arrivals.changed() => {
                changed?;
                let Some(item) = *arrivals.borrow_and_update() else { continue };
                json!({"event":"arrival","item":item})
            }
            response = &mut pending => response?,
            message = ws.next() => {
                deadline = Instant::now() + IDLE;
                match message {
                    Some(Ok(Message::Text(text))) if pending.is_terminated() => {
                        let request = serde_json::from_str(&text)?;
                        let (reply, rx) = oneshot::channel();
                        calls.try_send(Call { request, reply }).map_err(|_| anyhow!("server busy"))?;
                        pending = rx.fuse();
                    }
                    // Tungstenite queues the corresponding Pong or Close on read.
                    Some(Ok(Message::Ping(_))) => timeout(IO_TIMEOUT, ws.flush()).await??,
                    Some(Ok(Message::Close(_))) => {
                        timeout(IO_TIMEOUT, ws.flush()).await??;
                        break;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    _ => break,
                }
                continue;
            }
        };
        let text = outgoing.to_string();
        ensure!(text.len() <= MAX_BYTES, "WebSocket response too large");
        timeout(IO_TIMEOUT, ws.send(Message::text(text))).await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;
    use tokio_tungstenite::{
        WebSocketStream, client_async,
        tungstenite::{Error, client::IntoClientRequest},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    async fn connect(
        addr: std::net::SocketAddr,
        headers: &[&str],
    ) -> Result<WebSocketStream<TcpStream>, Error> {
        let mut request = format!("ws://{addr}/").into_client_request()?;
        for header in headers {
            request
                .headers_mut()
                .append(AUTHORIZATION, header.parse().unwrap());
        }
        Ok(client_async(request, TcpStream::connect(addr).await?)
            .await?
            .0)
    }

    #[tokio::test]
    async fn rejects_invalid_server_secrets() {
        for secret in [
            "",
            &TOKEN[..31],
            &format!("{TOKEN} "),
            &format!("{TOKEN}あ"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let result = serve(
                listener,
                secret.into(),
                None,
                watch::channel(None).1,
                mpsc::channel(1).0,
            );
            assert!(
                timeout(Duration::from_secs(2), result)
                    .await
                    .unwrap()
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn authenticates_before_reserving_the_seat() {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (_tx, arrivals) = watch::channel(None);
            let (calls, _rx) = mpsc::channel(1);
            let (presence, mut absent) = watch::channel(Some(Instant::now()));
            let server = tokio::spawn(serve_monitored(
                listener,
                TOKEN.into(),
                None,
                arrivals,
                calls,
                presence,
            ));
            let _stalled = TcpStream::connect(addr).await.unwrap();
            let valid = format!("Bearer {TOKEN}");
            let wrong = format!("Bearer {}", "x".repeat(32));
            for headers in [&[][..], &[wrong.as_str()], &[&valid, &valid]] {
                assert!(matches!(connect(addr, headers).await,
                    Err(Error::Http(r)) if r.status() == StatusCode::UNAUTHORIZED));
            }
            assert!(!absent.has_changed().unwrap());
            let client = connect(addr, &[&valid]).await.unwrap();
            absent.changed().await.unwrap();
            assert!(absent.borrow().is_none());
            assert!(matches!(connect(addr, &[&valid]).await,
                Err(Error::Http(r)) if r.status() == StatusCode::CONFLICT));
            assert!(!absent.has_changed().unwrap());
            drop(client);
            absent.changed().await.unwrap();
            assert!(absent.borrow().is_some());
            server.abort();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn arrival_and_ping_during_call_then_reconnect() {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, arrivals) = watch::channel(None);
            let (calls, mut rx) = mpsc::channel(1);
            let server = tokio::spawn(serve(listener, TOKEN.into(), None, arrivals, calls));
            let valid = format!("Bearer {TOKEN}");
            let mut client = connect(addr, &[&valid]).await.unwrap();
            let request = json!({"op":"head"});
            client
                .send(Message::text(request.to_string()))
                .await
                .unwrap();
            let call = rx.recv().await.unwrap();
            assert_eq!(call.request, request);
            tx.send(Some(123)).unwrap();
            let text = client.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap(),
                json!({"event":"arrival","item":123})
            );
            client.send(Message::Ping("p".into())).await.unwrap();
            assert_eq!(
                client.next().await.unwrap().unwrap(),
                Message::Pong("p".into())
            );
            client.close(None).await.unwrap();
            assert!(matches!(client.next().await, Some(Ok(Message::Close(_)))));
            assert!(call.reply.send(json!({"old":true})).is_err());

            let mut client = connect(addr, &[&valid]).await.unwrap();
            client
                .send(Message::text(request.to_string()))
                .await
                .unwrap();
            let response = json!({"ok":true});
            rx.recv()
                .await
                .unwrap()
                .reply
                .send(response.clone())
                .unwrap();
            assert_eq!(
                client.next().await.unwrap().unwrap(),
                Message::text(response.to_string())
            );
            server.abort();
        })
        .await
        .unwrap();
    }
}
