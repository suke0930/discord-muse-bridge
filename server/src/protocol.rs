use crate::store::{Head, Reply, Seat, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Deserialize)]
pub struct Config {
    #[serde(flatten)]
    pub seat: Seat,
    pub bridge: Bridge,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bridge {
    pub listen: SocketAddr,
    pub lease_secs: std::num::NonZeroU32,
    pub ops_channel_id: Option<std::num::NonZeroU64>,
    #[serde(default)]
    pub observe: bool,
    pub tls: Option<Tls>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Head {},
    Read {},
    Observe {},
    Submit {
        replies: Vec<Reply>,
    },
    React {
        item: u64,
        channel_id: u64,
        reply_nonce: String,
        emoji: String,
    },
    Status {
        items: Option<Vec<u64>>,
        before: Option<u64>,
    },
}

pub fn handle(db: &mut Store, request: Value, lease_ms: u64, now: u64) -> Value {
    handle_with_gateway(db, request, lease_ms, now, true)
}

pub fn handle_with_gateway(
    db: &mut Store,
    request: Value,
    lease_ms: u64,
    now: u64,
    ready: bool,
) -> Value {
    if !ready && request["op"] != "status" {
        return json!({"error":"gateway_unavailable"});
    }
    let Ok(req) = serde_json::from_value(request) else {
        return json!({"error":"invalid_request"});
    };
    respond(db, req, lease_ms, now, ready).unwrap_or_else(|error| {
        let code = match error.to_string().as_str() {
            "send_disabled" => "send_disabled",
            "observe_disabled" => "observe_disabled",
            "invalid_text" | "invalid batch size" | "stale_or_mismatched_reply" => "rejected",
            _ => "store_unavailable",
        };
        json!({"error":code})
    })
}

fn respond(
    db: &mut Store,
    req: Request,
    lease_ms: u64,
    now: u64,
    ready: bool,
) -> anyhow::Result<Value> {
    let head = || -> anyhow::Result<Value> {
        if !ready {
            return Ok(json!({"error":"gateway_unavailable"}));
        }
        Ok(match db.head(now)? {
            Head::Empty => json!({"head":"empty"}),
            Head::Pending(id) => json!({"head":"pending","item":id}),
            Head::Leased(ms) => json!({"head":"leased","remaining_ms":ms}),
        })
    };
    Ok(match req {
        Request::Head {} => head()?,
        Request::Observe {} => json!({"observations":db.observe()?}),
        Request::Read {} => {
            let mut items = Vec::new();
            for item in db.read(now, lease_ms, 16)? {
                let m = item.message;
                items.push(json!({
                    "item":m.id, "channel_id":m.channel_id, "reply_nonce":item.reply_nonce,
                    "message":{
                        "message_id":m.id, "author_id":m.author_id,
                        "author_kind":if m.is_bot {"proxy"} else {"human"},
                        "content":m.content, "created_at":m.created_at,
                        "reply_to_message_id":m.reply_to, "mentions_bot":m.mentions_bot
                    }
                }));
            }
            json!({"items":items})
        }
        Request::Submit { replies } => {
            db.submit(&replies)?;
            json!({"accepted":replies.iter().map(|r|r.item).collect::<Vec<_>>()})
        }
        Request::React {
            item,
            channel_id,
            reply_nonce,
            emoji,
        } => {
            let Some(emoji) = emojis::get(&emoji) else {
                return Ok(json!({"error":"invalid_emoji"}));
            };
            let status = db.react(item, channel_id, &reply_nonce, emoji)?;
            json!({"item":item,"emoji":emoji.as_str(),"status":status})
        }
        Request::Status {
            items: None,
            before,
        } => {
            let mut report = head()?;
            report["send_disabled"] = json!(db.send_disabled()?);
            report["outbox_count"] = json!(db.delivery_count("outbox")?);
            report["unknown_count"] = json!(db.delivery_count("unknown")?);
            report["unknown_items"] = json!(db.unknown_items(before)?);
            if let Some((pending, missing, ids)) = db.observation_counts()? {
                report["observe_pending"] = json!(pending);
                report["observe_missing"] = json!(missing);
                if missing > 0 {
                    report["observe_missing_items"] = json!(ids);
                }
            }
            report
        }
        Request::Status {
            items: Some(items),
            before,
        } => {
            if before.is_some() || !(1..=100).contains(&items.len()) {
                return Ok(json!({"error":"invalid_request"}));
            }
            let mut results = Vec::new();
            for item in items {
                let status = db.status(item)?;
                let mut row = json!({"item":item,"status":status});
                let reactions = db.reactions(item)?;
                if !reactions.is_empty() {
                    row["reactions"] = json!(reactions);
                }
                results.push(row);
            }
            json!({"results":results})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Post;

    #[test]
    fn only_read_grants_reply_rights_and_server_controls_time() {
        let dir = tempfile::tempdir().unwrap();
        let seat = toml::from_str::<Config>(include_str!("../config.example.toml"))
            .unwrap()
            .seat;
        let mut db = Store::open(dir.path().join("queue.sqlite3"), seat).unwrap();
        let seat = db.seat();
        db.ingest(&Post {
            id: 12,
            guild_id: seat.guild_id,
            channel_id: seat.channel_ids[0],
            author_id: seat.humans[0],
            is_bot: false,
            mentions_bot: false,
            reply_to: None,
            reply_author: None,
            content: "private".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        })
        .unwrap();
        let mut call = |request, now| handle(&mut db, request, 50, now);
        let head = json!({"op":"head"});
        assert_eq!(call(head.clone(), 0), json!({"head":"pending","item":12}));
        assert!(
            call(json!({"op":"read","lease_ms":1}), 1)
                .get("error")
                .is_some()
        );
        let items = call(json!({"op":"read"}), 1);
        let item = &items["items"][0];
        assert_eq!(item["message"]["content"], "private");
        assert_eq!(
            call(head.clone(), 11),
            json!({"head":"leased","remaining_ms":40})
        );
        assert_eq!(call(json!({"op":"read"}), 11), json!({"items":[]}));
        let request = json!({"op":"submit","replies":[{
            "item":12,"channel_id":item["channel_id"],"reply_nonce":item["reply_nonce"],"silent":true
        }]});
        assert_eq!(call(request.clone(), 11), json!({"accepted":[12]}));
        assert!(call(request, 12).get("error").is_some());
        assert_eq!(
            call(json!({"op":"status","items":[12]}), 12),
            json!({"results":[{"item":12,"status":"silent"}]})
        );
        assert_eq!(call(head, 13), json!({"head":"empty"}));
    }
}
