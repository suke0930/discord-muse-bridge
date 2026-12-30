use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{
        Error,
        client::IntoClientRequest,
        http::{HeaderValue, StatusCode, header::AUTHORIZATION},
        protocol::WebSocketConfig,
    },
};
use url::Url;

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub async fn connect(endpoint: &str, secret: &str) -> Result<Socket> {
    connect_with(endpoint, secret, Duration::from_secs(10), |key| {
        std::env::var(key).ok()
    })
    .await
}

fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("invalid URL")?;
    ensure!(
        url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid URL: expected host without credentials, query or fragment"
    );
    Ok(url)
}

fn proxy_for(url: &Url, env: impl Fn(&str) -> Option<String>) -> Result<Option<Url>> {
    let get = |key: &str| env(key).or_else(|| env(&key.to_ascii_uppercase()));
    let host = url.host_str().unwrap();
    let port = format!(":{}", url.port_or_known_default().unwrap());
    for rule in get("no_proxy").unwrap_or_default().split(',') {
        let rule = rule.trim().to_ascii_lowercase();
        let name = rule
            .strip_suffix(&port)
            .unwrap_or(&rule)
            .trim_start_matches('.');
        if name == "*"
            || name == host
            || rule == host.trim_matches(['[', ']'])
            || (matches!(url.host(), Some(url::Host::Domain(_)))
                && !name.is_empty()
                && host.strip_suffix(name).is_some_and(|s| s.ends_with('.')))
        {
            return Ok(None);
        }
    }
    let key = if url.scheme() == "wss" {
        "https_proxy"
    } else {
        "http_proxy"
    };
    let Some(raw) = get(key).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let proxy = parse_url(&raw)?;
    ensure!(
        proxy.scheme() == "http" && proxy.path() == "/",
        "invalid HTTP proxy"
    );
    Ok(Some(proxy))
}

async fn tunnel(stream: &mut TcpStream, target: &Url) -> Result<()> {
    let authority = format!(
        "{}:{}",
        target.host_str().unwrap(),
        target.port_or_known_default().unwrap()
    );
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut reader = BufReader::new(stream.take(16 * 1024));
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        ensure!(
            reader.read_until(b'\n', &mut head).await? > 0,
            "invalid proxy response"
        );
    }
    let mut fields = head.split(|b| matches!(b, b' ' | b'\r'));
    ensure!(
        matches!(fields.next(), Some(b"HTTP/1.0" | b"HTTP/1.1"))
            && fields
                .next()
                .and_then(|s| StatusCode::from_bytes(s).ok())
                .is_some_and(|s| s.is_success()),
        "proxy CONNECT failed"
    );
    Ok(())
}

async fn connect_with(
    endpoint: &str,
    secret: &str,
    limit: Duration,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Socket> {
    let url = parse_url(endpoint)?;
    ensure!(
        matches!(url.scheme(), "ws" | "wss"),
        "invalid WebSocket scheme"
    );
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| anyhow!("invalid endpoint"))?;
    ensure!(!secret.is_empty(), "invalid empty secret");
    let mut auth = HeaderValue::from_str(&format!("Bearer {secret}")).context("invalid secret")?;
    auth.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, auth);
    let proxy = proxy_for(&url, env)?;
    let peer = proxy.as_ref().unwrap_or(&url);
    timeout(limit, async {
        let host = peer.host_str().unwrap().trim_matches(['[', ']']);
        let mut stream = TcpStream::connect((host, peer.port_or_known_default().unwrap())).await?;
        if proxy.is_some() {
            tunnel(&mut stream, &url).await?;
        }
        // Native roots respect SSL_CERT_FILE; a failed TLS handshake is terminal.
        let config = WebSocketConfig::default()
            .max_frame_size(Some(1 << 20))
            .max_message_size(Some(1 << 20));
        client_async_tls_with_config(request, stream, Some(config), None)
            .await
            .map(|(socket, _)| socket)
            .map_err(|error| match error {
                Error::Http(response) => {
                    anyhow!("WebSocket rejected: HTTP {}", response.status().as_u16())
                }
                _ => anyhow!("WebSocket handshake failed"),
            })
    })
    .await
    .context("connection timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_hdr_async, tungstenite::handshake::server::Request};

    const LIMIT: Duration = Duration::from_secs(2);

    #[test]
    fn selects_proxy_by_scheme_and_bypasses_only_matching_hosts() {
        let proxy = |target: &str| {
            proxy_for(&Url::parse(target).unwrap(), |key| {
                Some(
                    match key {
                        "http_proxy" => "http://one",
                        "HTTP_PROXY" => "http://two",
                        "HTTPS_PROXY" => "http://three",
                        "NO_PROXY" => "localhost, .Example.COM, [::1], direct.test:8080",
                        _ => return None,
                    }
                    .to_owned(),
                )
            })
            .unwrap()
            .map(|url| url.host_str().unwrap().to_owned())
        };
        assert_eq!(proxy("ws://badexample.com"), Some("one".into()));
        assert_eq!(proxy("wss://direct.test"), Some("three".into()));
        for url in [
            "wss://sub.example.com",
            "ws://localhost",
            "ws://[::1]",
            "ws://direct.test:8080",
        ] {
            assert_eq!(proxy(url), None);
        }
    }

    #[tokio::test]
    async fn rejects_credentials_and_invalid_headers_before_dialing() {
        for (url, secret, proxy) in [
            ("ws://user:private@127.0.0.1", "ok", None),
            ("ws://127.0.0.1", "private\r\nbad: header", None),
            ("wss://127.0.0.1", "ok", Some("http://private@127.0.0.1")),
        ] {
            let error = connect_with(url, secret, LIMIT, |key| {
                proxy.filter(|_| key == "https_proxy").map(String::from)
            })
            .await
            .unwrap_err();
            assert!(error.to_string().contains("invalid"));
            assert!(!format!("{error:?}").contains("private"));
        }
    }

    #[tokio::test]
    async fn sends_bearer_only_after_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let client = connect_with("ws://127.0.0.1:8765/path", "private", LIMIT, |key| {
            (key == "http_proxy").then(|| proxy.clone())
        });
        let server = async {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
            }
            assert!(headers.starts_with("CONNECT 127.0.0.1:8765 HTTP/1.1\r\n"));
            assert!(!headers.contains("private"));
            stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            accept_hdr_async(stream, |request: &Request, response| {
                assert_eq!(request.uri().path(), "/path");
                assert_eq!(request.headers()["authorization"], "Bearer private");
                Ok(response)
            })
            .await
            .unwrap()
        };
        let (socket, accepted) = tokio::join!(client, timeout(LIMIT, server));
        accepted.unwrap();
        socket.unwrap();
    }

    #[tokio::test]
    async fn redacts_rejections_and_never_sends_plaintext_for_wss() {
        for (scheme, first_byte) in [("ws", b'G'), ("wss", 0x16)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("{scheme}://{}", listener.local_addr().unwrap());
            let client = connect_with(&url, "private", LIMIT, |_| None);
            let server = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), first_byte);
                socket
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nX-Echo: private\r\n\r\n")
                    .await
                    .unwrap();
            };
            let (result, accepted) = tokio::join!(client, timeout(LIMIT, server));
            accepted.unwrap();
            let error = result.unwrap_err();
            assert!(!format!("{error:?}").contains("private"));
            assert!(!error.to_string().contains("timed out"));
        }
    }

    #[tokio::test]
    async fn timeout_drops_pending_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let error = connect_with(&url, "private", Duration::from_millis(100), |_| None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        timeout(LIMIT, async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.read_to_end(&mut Vec::new()).await.unwrap();
        })
        .await
        .unwrap();
    }
}
