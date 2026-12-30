use futures_util::{SinkExt, StreamExt};
use muse_bridge_server::{
    protocol,
    store::{Dispatch, Post, Store},
    ws,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};

const KEY: &str = "test-only-credential-32-bytes-long";

fn command(dir: &Path, cmd: &str) -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_muse-bridge-client"));
    process
        .env_clear()
        .current_dir(dir)
        .args(["--config", "config.toml", cmd]);
    process
}

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn invoke(dir: &Path, cmd: &str, data: Value) -> Value {
    invoke_with_exit(dir, cmd, data, 0).await
}

async fn invoke_with_exit(dir: &Path, cmd: &str, data: Value, exit: i32) -> Value {
    let mut process = command(dir, cmd);
    let output = tokio::task::spawn_blocking(move || {
        let mut child = process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !data.is_null() {
            write!(child.stdin.take().unwrap(), "{data}").unwrap();
        }
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{cmd}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn launch(dir: &Path, port: u16) -> Daemon {
    fs::write(
        dir.join("config.toml"),
        format!("endpoint = \"ws://127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    let child = command(dir, "run")
        .env("BRIDGE_SECRET", KEY)
        .spawn()
        .unwrap();
    Daemon(child)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_read_reply_and_confirm_over_real_websocket_and_cli() {
    timeout(Duration::from_secs(12), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1",0)).await.unwrap();
        let config:protocol::Config = toml::from_str(include_str!("../../server/config.example.toml")).unwrap();
        let mut db = Store::open_with_observation(dir.join("test.db"),config.seat,true).unwrap();
        let seat = db.seat();
        let post = Post {
            id:12,guild_id:seat.guild_id, channel_id:seat.channel_ids[0], author_id:seat.humans[0],
            content:"private".into(), created_at:"2026-01-01T00:00:00Z".into(),
            mentions_bot:false,is_bot:false,reply_to:None,reply_author:None
        };
        let (calls, mut requests) = mpsc::channel(8);
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(ws::serve(listener,KEY.into(),None,db.subscribe(),calls));
        let _daemon = launch(dir,port);
        let first = requests.recv().await.unwrap();
        assert_eq!(first.request, json!({"op":"head"}));
        first.reply.send(json!({"head":"empty"})).unwrap();
        let (armed, ready) = tokio::sync::oneshot::channel();
        let flow = async {
            let wait = invoke(dir,"wait",Value::Null);
            let hook = async {
                ready.await.unwrap();
                assert_eq!(invoke(dir,"monitor",Value::Null).await["waiting"],true);
                invoke(dir,"check",Value::Null).await
            };
            let (wake,check) = tokio::join!(wait,hook);
            assert_eq!(wake,json!({"wake":true,"count":1,"items":[12]}));
            assert_eq!(check,json!({"wake":false}));
            assert_eq!(invoke(dir,"monitor",Value::Null).await["waiting"],false);
            let observation = invoke(dir,"observe",Value::Null).await;
            assert_eq!(observation["observations"][0]["content"],"private");
            assert!(!observation.to_string().contains("nonce"));
            assert_eq!(invoke(dir,"observe",Value::Null).await,json!({"observations":[]}));
            let read = invoke(dir,"read", Value::Null).await;
            let item = &read["items"][0];
            assert_eq!(item["message"]["content"], "private");
            assert_eq!(invoke(dir,"monitor",Value::Null).await["processing"],true);
            let reaction = json!({"item":12,"channel_id":item["channel_id"],
                "reply_nonce":item["reply_nonce"],"emoji":"❤"});
            for _ in 0..2 {
                assert_eq!(invoke(dir,"react",reaction.clone()).await,
                    json!({"item":12,"emoji":"❤️","status":"reacted"}));
            }
            assert_eq!(invoke(dir,"status",Value::Null).await,json!({"head":"leased","remaining_ms":60000,
                "send_disabled":false,"outbox_count":0,"unknown_count":0,"unknown_items":[],
                "observe_pending":0,"observe_missing":0}));
            let sent = invoke(dir,"reply",json!({
                "item":12,"channel_id":item["channel_id"],"reply_nonce":item["reply_nonce"],"text":"ok"
            })).await;
            assert_eq!(sent,json!({"ack":true,"results":[{"item":12,"status":"replied","reactions":{"❤️":"reacted"}}]}));
            assert_eq!(invoke(dir,"check",Value::Null).await,json!({"wake":false}));
            assert_eq!(invoke(dir,"monitor",Value::Null).await["processing"],false);
        };
        let drive = async {
            // Once wait is armed, race check with the first arrival.
            let waiting = requests.recv().await.unwrap();
            assert_eq!(waiting.request, json!({"op":"head"}));
            waiting.reply.send(json!({"head":"empty"})).unwrap();
            armed.send(()).unwrap();
            let sample = requests.recv().await.unwrap();
            assert_eq!(sample.request,json!({"op":"status"}));
            sample.reply.send(protocol::handle(&mut db,sample.request,60000,1000)).unwrap();
            let checking = requests.recv().await.unwrap();
            assert_eq!(checking.request, json!({"op":"head"}));
            assert!(db.ingest(&post).unwrap());
            checking.reply.send(protocol::handle(&mut db,checking.request,60000,1000)).unwrap();
            let mut reacted = false;
            while let Some(call) = requests.recv().await {
                let result = protocol::handle(&mut db,call.request,60000,1000);
                let _ = call.reply.send(result);
                use muse_bridge_server::discord::SendResult;
                match db.next_send(1000).unwrap() {
                    Dispatch::React{item,channel_id,emoji} => {
                        assert!(!reacted);
                        assert_eq!((item,channel_id,emoji.as_str()),(post.id,post.channel_id,"❤️"));
                        db.finish_reaction(item,&emoji,SendResult::Reacted,1000).unwrap();
                        reacted = true;
                    }
                    Dispatch::Send(out) => {
                        assert!(reacted);
                        assert_eq!(out.text,"ok");
                        db.finish_send(out.item,SendResult::Replied(42),1000).unwrap();
                    }
                    _ => {}
                }
            }
        };
        tokio::select! { _ = flow => (), _ = drive => panic!("server stopped") }
        server.abort();
    }).await.unwrap();
}

// The reconnect timer and the CLI's first status retry can become ready together.
async fn confirm_after_reconnect(
    rx: &mut mpsc::Receiver<ws::Call>,
    head: Value,
    items: Value,
    results: Value,
) {
    let mut head = Some(head);
    let mut status = Some(json!({"results":results}));
    for _ in 0..2 {
        let call = rx.recv().await.unwrap();
        let response = if call.request == json!({"op":"head"}) {
            head.take().expect("duplicate head")
        } else {
            assert_eq!(call.request, json!({"op":"status","items":items}));
            status.take().expect("duplicate status")
        };
        call.reply.send(response).unwrap();
    }
}

#[tokio::test]
async fn react_uses_the_open_item_and_confirms_without_resubmitting() {
    timeout(Duration::from_secs(10), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (_tx, arrivals) = tokio::sync::watch::channel(None);
        let (calls, mut rx) = mpsc::channel(2);
        let _daemon = launch(dir, listener.local_addr().unwrap().port());
        let server = tokio::spawn(ws::serve(listener, KEY.into(), None, arrivals, calls));
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(json!({"head":"leased","remaining_ms":60000}))
            .unwrap();
        let data = json!({"item":15,"channel_id":7,"reply_nonce":"test","emoji":"👍"});
        let peer = async {
            let call = rx.recv().await.unwrap();
            assert_eq!(
                call.request,
                json!({"op":"react","item":15,"channel_id":7,"reply_nonce":"test","emoji":"👍"})
            );
            drop(call.reply);
            confirm_after_reconnect(
                &mut rx,
                json!({"head":"leased","remaining_ms":58000}),
                json!([15]),
                json!([{"item":15,"status":"open","reactions":{"👍":"reacted"}}]),
            )
            .await;
        };
        let (result, ()) = tokio::join!(invoke(dir, "react", data), peer);
        assert_eq!(result, json!({"item":15,"emoji":"👍","status":"reacted"}));
        server.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn monitor_reports_unknown_and_missing_changes_once_without_payloads() {
    timeout(Duration::from_secs(6), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (_tx, arrivals) = tokio::sync::watch::channel(None);
        let (calls, mut rx) = mpsc::channel(4);
        let _daemon = launch(dir, listener.local_addr().unwrap().port());
        let server = tokio::spawn(ws::serve(listener, KEY.into(), None, arrivals, calls));
        rx.recv()
            .await
            .unwrap()
            .reply
            .send(json!({"head":"empty"}))
            .unwrap();
        for (count, expected) in [(1, true), (1, false), (2, true), (0, true), (0, false)] {
            let peer = async {
                let query = rx.recv().await.unwrap();
                assert_eq!(query.request, json!({"op":"status"}));
                query
                    .reply
                    .send(json!({"head":"empty","unknown_count":count,
                    "observe_missing":count,"content":"private","reply_nonce":"private"}))
                    .unwrap();
            };
            let (report, ()) = tokio::join!(invoke(dir, "monitor", Value::Null), peer);
            assert_eq!(report["wake"], expected);
            assert!(!report.to_string().contains("private"));
            if expected {
                assert_eq!(report["changes"]["unknown_count"], count);
                assert_eq!(report["changes"]["observe_missing"], count);
            }
        }
        server.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn gateway_outage_keeps_status_available_without_reporting_an_empty_queue() {
    timeout(Duration::from_secs(5), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (_tx, arrivals) = tokio::sync::watch::channel(None);
        let (calls, mut rx) = mpsc::channel(2);
        let _daemon = launch(dir, listener.local_addr().unwrap().port());
        let server = tokio::spawn(ws::serve(listener, KEY.into(), None, arrivals, calls));
        let first = rx.recv().await.unwrap();
        let unavailable = json!({"error":"gateway_unavailable"});
        first.reply.send(unavailable.clone()).unwrap();
        let peer = async {
            for op in ["head", "status"] {
                let call = rx.recv().await.unwrap();
                assert_eq!(call.request["op"], op);
                let value = if op == "head" {
                    unavailable.clone()
                } else {
                    json!({"results":[{"item":32,"status":"unknown"}]})
                };
                call.reply.send(value).unwrap();
            }
            let page = rx.recv().await.unwrap();
            assert_eq!(page.request, json!({"op":"status","before":33}));
            page.reply
                .send(json!({"error":"gateway_unavailable","unknown_items":[32]}))
                .unwrap();
        };
        let local = async {
            let check = muse_bridge_client::ipc::request(dir, "check", Value::Null)
                .await
                .unwrap();
            assert_eq!(check, unavailable);
            let status = muse_bridge_client::ipc::request(dir, "status", json!([32]))
                .await
                .unwrap();
            assert_eq!(status["results"][0]["status"], "unknown");
            let mut cmd = command(dir, "status");
            let output =
                tokio::task::spawn_blocking(move || cmd.args(["--before", "33"]).output().unwrap())
                    .await
                    .unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap()["unknown_items"],
                json!([32])
            );
        };
        tokio::join!(peer, local);
        server.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn wait_survives_disconnect_and_ignores_a_snapshot_overtaken_by_arrival() {
    timeout(Duration::from_secs(8), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let _daemon = launch(dir, listener.local_addr().unwrap().port());
        let mut old = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let head = Message::text(r#"{"op":"head"}"#);
        assert_eq!(old.next().await.unwrap().unwrap(), head);
        old.send(Message::text(r#"{"head":"empty"}"#))
            .await
            .unwrap();
        let peer = async {
            assert_eq!(old.next().await.unwrap().unwrap(), head);
            old.send(Message::Close(None)).await.unwrap();
            let mut new = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert_eq!(new.next().await.unwrap().unwrap(), head);
            new.send(Message::text(r#"{"event":"arrival","item":24}"#))
                .await
                .unwrap();
            new.send(Message::text(r#"{"head":"pending","item":23}"#))
                .await
                .unwrap();
            assert_eq!(new.next().await.unwrap().unwrap(), head);
            new.send(Message::text(r#"{"head":"pending","item":24}"#))
                .await
                .unwrap();
        };
        let (wake, ()) = tokio::join!(invoke(dir, "wait", Value::Null), peer);
        assert_eq!(wake, json!({"wake":true,"count":1,"items":[24]}));
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "runs a full 60-second reconciliation period with the real daemon"]
async fn missing_arrival_is_recovered_on_the_same_socket() {
    timeout(Duration::from_secs(70), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let _daemon = launch(dir, listener.local_addr().unwrap().port());
        let mut ws = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let head = Message::text(r#"{"op":"head"}"#);
        assert_eq!(ws.next().await.unwrap().unwrap(), head);
        ws.send(Message::text(r#"{"head":"empty"}"#)).await.unwrap();
        let peer = async {
            assert_eq!(ws.next().await.unwrap().unwrap(), head);
            ws.send(Message::text(r#"{"head":"empty"}"#)).await.unwrap();
            let start = tokio::time::Instant::now();
            // No arrival frame and no hook. Keep this connection alive.
            loop {
                match ws.next().await.unwrap().unwrap() {
                    Message::Ping(_) => ws.flush().await.unwrap(),
                    frame => {
                        assert_eq!(frame, head);
                        break;
                    }
                }
            }
            let elapsed = start.elapsed();
            eprintln!("periodic head after {elapsed:?}");
            assert!((59..=65).contains(&elapsed.as_secs()));
            ws.send(Message::text(r#"{"head":"pending","item":25}"#))
                .await
                .unwrap();
        };
        let (wake, ()) = tokio::join!(invoke(dir, "wait", Value::Null), peer);
        assert_eq!(wake, json!({"wake":true,"count":1,"items":[25]}));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn lease_expiry_wakes_wait_and_stop_rejects_cli_writes_without_consuming_rights() {
    timeout(Duration::from_secs(10), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1",0)).await.unwrap();
        let config:protocol::Config = toml::from_str(include_str!("../../server/config.example.toml")).unwrap();
        let mut db = Store::open(dir.join("test.db"),config.seat).unwrap();
        let seat = db.seat();
        let channel = seat.channel_ids[0];
        let post = Post {
            id:13,guild_id:seat.guild_id, channel_id:channel, author_id:seat.humans[0],
            content:"private".into(), created_at:"2026-01-01T00:00:00Z".into(),
            mentions_bot:false,is_bot:false,reply_to:None,reply_author:None
        };
        let (calls, mut requests) = mpsc::channel(8);
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(ws::serve(listener,KEY.into(),None,db.subscribe(),calls));
        let _daemon = launch(dir,port);
        let first = requests.recv().await.unwrap();
        first.reply.send(json!({"head":"empty"})).unwrap();
        let switch = dir.join("send_disabled");
        fs::write(&switch,"").unwrap();
        assert!(db.ingest(&post).unwrap());
        let flow = async {
            let rights = |read: Value| json!({"item":13,"channel_id":channel,"reply_nonce":read["items"][0]["reply_nonce"]});
            assert_eq!(invoke(dir,"wait",Value::Null).await["items"],json!([13]));
            let old = rights(invoke(dir,"read",Value::Null).await);
            assert_eq!(invoke(dir,"status",Value::Null).await["send_disabled"],true);
            for cmd in ["reply","silent","react"] {
                let mut data = old.clone();
                if cmd == "reply" {data["text"] = json!("test");}
                if cmd == "react" {data["emoji"] = json!("👍");}
                assert_eq!(invoke_with_exit(dir,cmd,data,1).await,json!({"error":"send_disabled"}));
            }
            fs::remove_file(&switch).unwrap();
            assert_eq!(invoke(dir,"read",Value::Null).await,json!({"items":[]}));
            assert_eq!(invoke(dir,"wait",Value::Null).await["items"],json!([13]));
            let new = rights(invoke(dir,"read",Value::Null).await);
            assert_ne!(old,new);
            assert_eq!(invoke_with_exit(dir,"silent",old,1).await,json!({"error":"rejected"}));
            assert_eq!(invoke(dir,"silent",new).await["results"][0]["status"],"silent");
            assert_eq!(invoke(dir,"status",Value::Null).await["head"],"empty");
        };
        let drive = async {
            let start = tokio::time::Instant::now();
            while let Some(call) = requests.recv().await {
                let now = start.elapsed().as_millis() as u64;
                let result = protocol::handle(&mut db,call.request,2000,now);
                assert!(matches!(db.next_send(now).unwrap(),Dispatch::Idle));
                call.reply.send(result).unwrap();
            }
        };
        tokio::select! { _ = flow => (), _ = drive => panic!("server stopped") }
        server.abort();
    }).await.unwrap();
}

#[tokio::test]
async fn disconnected_silent_never_reaches_server_and_original_lease_survives_restart() {
    timeout(Duration::from_secs(10), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("test.db");
        let config: protocol::Config =
            toml::from_str(include_str!("../../server/config.example.toml")).unwrap();
        let mut seat = config.seat;
        seat.channel_ids.push(7);
        let mut db = Store::open(&path, seat.clone()).unwrap();
        db.ingest(&Post {
            id: 13,
            guild_id: seat.guild_id,
            channel_id: 7,
            author_id: seat.humans[0],
            content: "test".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            mentions_bot: false,
            is_bot: false,
            reply_to: None,
            reply_author: None,
        })
        .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (calls, mut requests) = mpsc::channel(8);
        let server = tokio::spawn(ws::serve(listener, KEY.into(), None, db.subscribe(), calls));
        let _daemon = launch(dir, addr.port());
        let first = requests.recv().await.unwrap();
        first
            .reply
            .send(protocol::handle(&mut db, first.request, 600000, 1))
            .unwrap();
        let serve_read = async {
            let call = requests.recv().await.unwrap();
            assert_eq!(call.request["op"], "read");
            call.reply
                .send(protocol::handle(&mut db, call.request, 600000, 2))
                .unwrap();
        };
        let (read, ()) = tokio::join!(invoke(dir, "read", Value::Null), serve_read);
        let rights =
            json!({"item":13,"channel_id":7,"reply_nonce":read["items"][0]["reply_nonce"]});
        server.abort();
        let _ = server.await;
        drop(db);
        let mut removed = seat.clone();
        removed.channel_ids.pop();
        assert!(Store::open(&path, removed).is_err());
        let mut db = Store::open(&path, seat).unwrap();
        let listener = TcpListener::bind(addr).await.unwrap();
        // Hold the new handshake until the local client has reported the unsent request.
        let (tcp, _) = listener.accept().await.unwrap();
        let offline = invoke_with_exit(dir, "silent", rights.clone(), 1).await;
        assert_eq!(offline, json!({"error":"disconnected","submitted":false}));
        drop(tcp);
        let (calls, mut requests) = mpsc::channel(8);
        let server = tokio::spawn(ws::serve(listener, KEY.into(), None, db.subscribe(), calls));
        let head = requests.recv().await.unwrap();
        let leased = protocol::handle(&mut db, head.request, 600000, 300);
        assert_eq!(leased["head"], "leased");
        head.reply.send(leased).unwrap();
        let drive = async {
            let mut submitted = false;
            while let Some(call) = requests.recv().await {
                if call.request["op"] == "submit" {
                    assert!(!submitted);
                    submitted = true;
                }
                let _ = call
                    .reply
                    .send(protocol::handle(&mut db, call.request, 600000, 400));
            }
        };
        tokio::select! {
            result = invoke(dir, "silent", rights) => assert_eq!(result["ack"], true),
            _ = drive => panic!("server stopped"),
        }
        assert_eq!(db.status(13).unwrap().as_deref(), Some("silent"));
        server.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn lost_submit_response_only_queries_status_until_every_item_is_final() {
    timeout(Duration::from_secs(12), async {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let listener = TcpListener::bind(("127.0.0.1",0)).await.unwrap();
        let (_tx, arrivals) = tokio::sync::watch::channel(None);
        let (calls,mut rx) = mpsc::channel(4);
        let _daemon = launch(dir,listener.local_addr().unwrap().port());
        let server = tokio::spawn(ws::serve(listener,KEY.into(),None,arrivals,calls));
        let first = rx.recv().await.unwrap();
        first.reply.send(json!({"head":"empty"})).unwrap();
        let batch = json!([{"item":18,"channel_id":7,"reply_nonce":"test1"},
                           {"item":19,"channel_id":7,"reply_nonce":"test2"}]);
        let peer = async {
            let submit = rx.recv().await.unwrap();
            assert_eq!(submit.request["op"], "submit");
            assert_eq!(submit.request["replies"][0]["silent"],true);
            drop(submit.reply);
            confirm_after_reconnect(
                &mut rx, json!({"head":"empty"}), json!([18,19]),
                json!([{"item":18,"status":"silent"},{"item":19,"status":"outbox"}]),
            ).await;
            let query = rx.recv().await.unwrap();
            assert_eq!(query.request,json!({"op":"status","items":[18,19]}));
            query.reply.send(json!({"results":[{"item":18,"status":"silent"},{"item":19,"status":"silent"}]})).unwrap();
        };
        let (response,()) = tokio::join!(invoke(dir,"silent",batch),peer);
        assert_eq!(response["ack"],true);
        assert_eq!(response["results"][1]["status"],"silent");
        server.abort();
    }).await.unwrap();
}

#[tokio::test]
async fn wss_requires_a_trusted_certificate_and_honors_ssl_cert_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    let result = Command::new("openssl")
        .current_dir(dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let tls = ws::tls_acceptor(&cert, &key).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    fs::write(
        dir.join("config.toml"),
        format!("endpoint = \"wss://{}\"\n", listener.local_addr().unwrap()),
    )
    .unwrap();
    timeout(Duration::from_secs(8), async {
        let mut run = command(dir, "run");
        run.env("BRIDGE_SECRET", KEY);
        let untrusted = Daemon(run.spawn().unwrap());
        let socket = listener.accept().await.unwrap().0;
        assert!(tls.accept(socket).await.is_err());
        drop(untrusted);
        let (_tx, arrivals) = tokio::sync::watch::channel(None);
        let (calls, mut requests) = mpsc::channel(1);
        let server = tokio::spawn(ws::serve(listener, KEY.into(), Some(tls), arrivals, calls));
        let _trusted = Daemon(run.env("SSL_CERT_FILE", cert).spawn().unwrap());
        let call = requests.recv().await.unwrap();
        assert_eq!(call.request, json!({"op":"head"}));
        server.abort();
    })
    .await
    .unwrap();
}
