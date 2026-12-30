use crate::monitor::Monitor;
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use muse_bridge_client::{
    ipc::Call,
    transport::{self, Socket},
    wake::{Decision, Head, WakeGate},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::tungstenite::Message;

const PERIOD: Duration = Duration::from_secs(60);
const PING: Duration = Duration::from_secs(15);
type Reply = oneshot::Sender<Value>;

struct Seat {
    gate: WakeGate,
    monitor: Monitor,
    waiter: Option<Reply>,
    calls: mpsc::Receiver<Call>,
}

impl Seat {
    fn sample(&mut self, report: Value, reply: Reply) {
        if !reply.is_closed() {
            let armed = self.waiter.as_ref().is_some_and(|w| !w.is_closed());
            let _ = reply.send(self.monitor.sample(&report, armed, Instant::now()));
        }
    }

    fn wait(&mut self, reply: Reply) {
        if self.waiter.as_ref().is_some_and(|r| !r.is_closed()) {
            let _ = reply.send(json!({"error":"already_waiting"}));
        } else {
            self.monitor.armed();
            self.waiter = Some(reply);
        }
    }

    fn reconcile(&mut self, response: Value, check: Option<Reply>) -> Result<Instant> {
        let now = Instant::now();
        let mut next = now + PERIOD;
        let head = match response["head"].as_str() {
            Some("pending") => Head::Pending(response["item"].as_u64().context("invalid item")?),
            Some("empty") => Head::Empty,
            Some("leased") => {
                let ms = response["remaining_ms"].as_u64().context("invalid lease")?;
                ensure!(ms > 0, "invalid lease");
                let expiry = now
                    .checked_add(Duration::from_millis(ms))
                    .context("invalid lease")?;
                next = next.min(expiry);
                Head::LeasedUntil(expiry.into_std())
            }
            _ if matches!(
                response["error"].as_str(),
                Some("gateway_unavailable" | "store_unavailable")
            ) =>
            {
                self.gate.update(Head::Unknown);
                if let Some(reply) = check {
                    let _ = reply.send(json!({"error":response["error"]}));
                }
                // Keep the authenticated socket for status queries during a Gateway outage.
                return Ok(now + Duration::from_secs(5));
            }
            _ => bail!("invalid snapshot"),
        };
        if matches!(head, Head::Empty | Head::Pending(_)) {
            self.monitor.processing = false;
        }
        self.gate.update(head);
        let mut check = check.filter(|r| !r.is_closed());
        self.waiter = self.waiter.take().filter(|r| !r.is_closed());
        if self.waiter.is_some() || check.is_some() {
            match self.gate.check(now.into_std()) {
                Decision::Wake(item) => {
                    let reply = self.waiter.take().or_else(|| check.take()).unwrap();
                    let _ = reply.send(json!({"wake":true,"count":1,"items":[item]}));
                }
                Decision::RetryAfter(delay) => next = next.min(now + delay),
                Decision::Idle => {}
                Decision::Reconcile => bail!("expired snapshot"),
            }
        }
        if let Some(reply) = check {
            let _ = reply.send(json!({"wake":false}));
        }
        Ok(next)
    }
}

enum Pending {
    Head,
    Command(Reply),
    Monitor(Reply),
}

async fn send(ws: &mut Socket, message: Message) -> Result<()> {
    timeout(Duration::from_secs(5), ws.send(message)).await??;
    Ok(())
}

// Only one request is in flight. Its response and timeout belong to this socket.
async fn session(seat: &mut Seat, mut ws: Socket, backoff: &mut u64) -> Result<()> {
    let mut refresh = Instant::now();
    let mut ping = refresh + PING;
    let mut awaiting_pong = false;
    let mut pending = None;
    let mut deadline = refresh;
    let mut check = None;
    let mut changed = false;
    loop {
        let (request, kind) = tokio::select! {
            _ = sleep_until(deadline), if pending.is_some() => bail!("request timeout"),
            _ = sleep_until(ping) => {
                ensure!(!awaiting_pong,"pong timeout");
                send(&mut ws, Message::Ping(Default::default())).await?;
                awaiting_pong = true;
                ping = Instant::now() + PING;
                continue;
            }
            frame = ws.next() => {
                match frame.context("closed")?? {
                    Message::Pong(_) => awaiting_pong = false,
                    Message::Ping(_) => timeout(Duration::from_secs(5),ws.flush()).await??,
                    Message::Text(text) => {
                        let value:Value = serde_json::from_str(&text)?;
                        if value["event"] == "arrival" {
                            changed = true;
                            refresh = Instant::now();
                            continue;
                        }
                        match pending.take().context("unexpected response")? {
                            Pending::Head if changed => refresh = Instant::now(),
                            Pending::Head => {
                                refresh = seat.reconcile(value,check.take())?;
                                *backoff = 1;
                            }
                            Pending::Monitor(reply) => seat.sample(value,reply),
                            Pending::Command(reply) => {
                                if value.get("items").is_some() || value.get("accepted").is_some() {
                                    refresh = Instant::now();
                                }
                                // A lease left by an earlier VM does not prove this run resumed work.
                                let read = value["items"].as_array().is_some_and(|items| !items.is_empty());
                                if reply.send(value).is_ok() && read {
                                    seat.monitor.processing = true;
                                }
                            }
                        }
                    }
                    _ => bail!("unexpected frame"),
                }
                continue;
            }
            _ = sleep_until(refresh), if pending.is_none() => {
                changed = false;
                (json!({"op":"head"}), Pending::Head)
            }
            Some(call) = seat.calls.recv(), if pending.is_none() && check.is_none() => {
                if call.reply.is_closed() {continue;}
                let request = match call.cmd.as_str() {
                    "wait" => {
                        seat.wait(call.reply);
                        refresh = Instant::now();
                        continue;
                    }
                    "check" => {
                        check = Some(call.reply);
                        refresh = Instant::now();
                        continue;
                    }
                    "read" => json!({"op":"read"}),
                    "monitor" => json!({"op":"status"}),
                    "observe" if call.data.is_null() => json!({"op":"observe"}),
                    "react" if call.data.is_object() && call.data.get("op").is_none() => {
                        let mut request = call.data;
                        request["op"] = json!("react");
                        request
                    }
                    "reply" | "silent" => json!({"op":"submit","replies":call.data}),
                    "status" if call.data.is_null() => json!({"op":"status"}),
                    "status" if call.data.is_u64() => json!({"op":"status","before":call.data}),
                    "status" => json!({"op":"status","items":call.data}),
                    _ => {
                        let _ = call.reply.send(json!({"error":"invalid_command"}));
                        continue;
                    }
                };
                let kind = if call.cmd == "monitor" { Pending::Monitor(call.reply) } else { Pending::Command(call.reply) };
                (request, kind)
            }
        };
        send(&mut ws, Message::text(request.to_string())).await?;
        pending = Some(kind);
        deadline = Instant::now() + Duration::from_secs(30);
    }
}

pub async fn run(endpoint: &str, secret: &str, calls: mpsc::Receiver<Call>) -> Result<()> {
    let mut seat = Seat {
        gate: WakeGate::new(Duration::from_secs(30)),
        monitor: Monitor::default(),
        waiter: None,
        calls,
    };
    let mut backoff = 1;
    let mut delay = Duration::ZERO;
    loop {
        let connect = async move {
            sleep(delay).await;
            transport::connect(endpoint, secret).await
        };
        tokio::pin!(connect);
        let result = loop {
            tokio::select! {
                result = &mut connect => break result,
                Some(call) = seat.calls.recv() => {
                    if call.cmd == "wait" {
                        seat.wait(call.reply);
                    } else if call.cmd == "monitor" {
                        seat.sample(json!({"error":"disconnected"}),call.reply);
                    } else if matches!(call.cmd.as_str(), "reply" | "silent" | "react") {
                        // No WebSocket exists here, so this request definitely did not leave the client.
                        let _ = call.reply.send(json!({"error":"disconnected","submitted":false}));
                    } else {
                        let _ = call.reply.send(json!({"error":"disconnected"}));
                    }
                }
            }
        };
        if let Ok(ws) = result {
            let _ = session(&mut seat, ws, &mut backoff).await;
        }
        seat.gate.update(Head::Unknown);
        eprintln!("bridge unavailable; reconnecting in {backoff}s");
        delay = Duration::from_secs(backoff);
        backoff = (backoff * 2).min(30);
    }
}
