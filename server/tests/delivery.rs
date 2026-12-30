use muse_bridge_server::protocol::handle;
use muse_bridge_server::{
    discord::SendResult,
    store::{Dispatch, Head, Item, Post, Reply, Seat, Store},
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn seat() -> Seat {
    Seat {
        guild_id: 1,
        bot_user_id: 2,
        channel_ids: vec![3, 4],
        humans: vec![5],
        proxies: vec![6],
        bot_loop_cap: 1,
    }
}

fn open(dir: &TempDir) -> Store {
    Store::open(dir.path().join("queue.sqlite3"), seat()).unwrap()
}

fn post(id: u64) -> Post {
    Post {
        id,
        guild_id: 1,
        channel_id: 3,
        author_id: 5,
        is_bot: false,
        mentions_bot: false,
        reply_to: None,
        reply_author: None,
        content: format!("post {id}"),
        created_at: "2026-12-28T00:00:00Z".into(),
    }
}

fn proxy(id: u64) -> Post {
    Post {
        author_id: 6,
        is_bot: true,
        mentions_bot: true,
        ..post(id)
    }
}

fn reply(item: &Item) -> Reply {
    Reply {
        item: item.message.id,
        channel_id: item.message.channel_id,
        reply_nonce: item.reply_nonce.clone(),
        text: "了解".into(),
        silent: false,
    }
}

#[test]
fn policy_changes_preserve_rights_and_reject_unsafe_removals_atomically() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    db.ingest(&proxy(11)).unwrap();
    let items = db.read(1, 50, 2).unwrap();
    db.submit(&[reply(&items[1])]).unwrap();
    drop(db);
    for changed in [
        Seat {
            guild_id: 99,
            ..seat()
        },
        Seat {
            bot_user_id: 99,
            ..seat()
        },
        Seat {
            channel_ids: vec![4],
            ..seat()
        },
        Seat {
            humans: vec![],
            ..seat()
        },
        Seat {
            proxies: vec![],
            ..seat()
        },
    ] {
        assert!(Store::open(&path, changed).is_err());
    }
    let mut updated = seat();
    updated.bot_loop_cap = 2_147_483_647;
    updated.proxies.push(7);
    updated.humans.push(8);
    let mut db = Store::open(&path, updated).unwrap();
    assert_eq!(db.head(2).unwrap(), Head::Leased(49));
    assert!(matches!(db.next_send(2).unwrap(),Dispatch::Send(out) if out.item == 11));
    db.finish_send(11, SendResult::Unknown, 3).unwrap();
    db.submit(&[Reply {
        silent: true,
        ..reply(&items[0])
    }])
    .unwrap();
    assert!(
        db.ingest(&Post {
            author_id: 7,
            ..proxy(12)
        })
        .unwrap()
    );
    assert!(
        db.ingest(&Post {
            author_id: 8,
            ..post(13)
        })
        .unwrap()
    );
    let batch = db.read(4, 50, 2).unwrap();
    react(&mut db, &batch[0], "👍");
    db.submit(
        &batch
            .iter()
            .map(|i| Reply {
                silent: true,
                ..reply(i)
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    drop(db);
    assert!(Store::open(&path, seat()).is_err());
    let mut db = Store::open(
        &path,
        Seat {
            proxies: vec![6, 7],
            ..seat()
        },
    )
    .unwrap();
    assert!(matches!(
        db.next_send(5).unwrap(),
        Dispatch::React { item: 12, .. }
    ));
    db.finish_reaction(12, "👍", SendResult::Reacted, 6)
        .unwrap();
    drop(db);
    let mut db = open(&dir);
    assert!(matches!(db.next_send(7).unwrap(), Dispatch::Idle));
    assert_eq!(db.status(11).unwrap().as_deref(), Some("unknown"));
    assert!(
        !db.ingest(&Post {
            author_id: 7,
            ..proxy(14)
        })
        .unwrap()
    );
    assert_eq!(
        handle(&mut db, json!({"op":"status","items":[12]}), 50, 7)["results"][0]["reactions"]["👍"],
        "reacted"
    );
}

#[test]
fn channel_removal_checks_each_pending_delivery_and_preserves_results() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let removed = Seat {
        channel_ids: vec![4],
        ..seat()
    };
    let check_removal = || {
        let err = Store::open(&path, removed.clone()).err().unwrap();
        assert!(err.to_string().contains("removed channel has pending work"));
    };
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    db.ingest(&post(10)).unwrap();
    let item = db.read(1, 50, 1).unwrap().remove(0);
    drop(db);
    check_removal();
    let mut db = open(&dir);
    assert_eq!(db.head(2).unwrap(), Head::Leased(49));
    assert!(
        db.submit(&[Reply {
            channel_id: 4,
            ..reply(&item)
        }])
        .is_err()
    );
    assert_eq!(react(&mut db, &item, "👍")["status"], "outbox");
    db.submit(&[reply(&item)]).unwrap();
    drop(db);
    check_removal();
    let mut db = open(&dir);
    assert!(matches!(db.next_send(3).unwrap(), Dispatch::Send(out) if out.channel_id == 3));
    drop(db);
    check_removal();
    let mut db = open(&dir);
    assert_eq!(db.status(10).unwrap().as_deref(), Some("unknown"));
    assert!(matches!(
        db.next_send(4).unwrap(),
        Dispatch::React { channel_id: 3, .. }
    ));
    db.finish_reaction(10, "👍", SendResult::Reacted, 5)
        .unwrap();
    drop(db);
    check_removal();
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    let observed = handle(&mut db, json!({"op":"observe"}), 50, 6);
    assert_eq!(observed["observations"][0]["message_id"], 10);
    db.ingest(&Post {
        channel_id: 4,
        ..post(11)
    })
    .unwrap();
    let kept = db.read(7, 50, 1).unwrap().remove(0);
    drop(db);
    let mut db = Store::open(&path, removed).unwrap();
    assert!(!db.ingest(&post(12)).unwrap());
    assert_eq!(db.status(12).unwrap(), None);
    assert!(matches!(db.next_send(8).unwrap(), Dispatch::Idle));
    db.submit(&[reply(&kept)]).unwrap();
    assert!(matches!(db.next_send(9).unwrap(), Dispatch::Send(out) if out.channel_id == 4));
    let result = handle(&mut db, json!({"op":"status","items":[10]}), 50, 10);
    assert_eq!(result["results"][0]["status"], "unknown");
    assert_eq!(result["results"][0]["reactions"]["👍"], "reacted");
}

#[test]
fn channel_removal_blocks_outbox_and_sending_even_without_open_work() {
    for reaction in [false, true] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("queue.sqlite3");
        let mut db = open(&dir);
        db.ingest(&post(10)).unwrap();
        let item = db.read(1, 50, 1).unwrap().remove(0);
        if reaction {
            assert_eq!(react(&mut db, &item, "👍")["status"], "outbox");
        }
        db.submit(&[Reply {
            silent: reaction,
            ..reply(&item)
        }])
        .unwrap();
        drop(db);
        for sending in [false, true] {
            if sending {
                let mut db = open(&dir);
                assert!(matches!(
                    db.next_send(2).unwrap(),
                    Dispatch::Send(_) | Dispatch::React { .. }
                ));
            }
            let reduced = Seat {
                channel_ids: vec![4],
                ..seat()
            };
            let err = Store::open(&path, reduced).err().unwrap();
            assert!(err.to_string().contains("removed channel has pending work"));
        }
    }
}

#[test]
fn cap_changes_are_applied_to_pending_sends_without_resetting_the_epoch() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let mut db = Store::open(
        &path,
        Seat {
            bot_loop_cap: 3,
            ..seat()
        },
    )
    .unwrap();
    db.ingest(&proxy(10)).unwrap();
    db.ingest(&proxy(11)).unwrap();
    let items = db.read(0, 50, 2).unwrap();
    db.submit(&[reply(&items[0]), reply(&items[1])]).unwrap();
    assert!(matches!(db.next_send(1).unwrap(), Dispatch::Send(_)));
    db.finish_send(10, SendResult::Replied(90), 2).unwrap();
    drop(db);
    let mut db = open(&dir);
    assert!(matches!(db.next_send(3).unwrap(), Dispatch::Idle));
    assert_eq!(db.status(11).unwrap().as_deref(), Some("loop_capped"));
    drop(db);
    let mut db = Store::open(
        &path,
        Seat {
            bot_loop_cap: 2_147_483_647,
            ..seat()
        },
    )
    .unwrap();
    assert!(db.ingest(&proxy(12)).unwrap());
    assert_eq!(db.head(4).unwrap(), Head::Pending(12));
}

fn react(db: &mut Store, item: &Item, emoji: &str) -> Value {
    handle(
        db,
        json!({"op":"react","item":item.message.id,"channel_id":item.message.channel_id,
        "reply_nonce":item.reply_nonce,"emoji":emoji}),
        50,
        11,
    )
}

#[test]
fn observation_is_opt_in_fifo_once_and_never_grants_or_changes_reply_rights() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let mut db = open(&dir);
    let observe = json!({"op":"observe"});
    db.ingest(&post(9)).unwrap();
    let before = db.read(1, 10, 1).unwrap().remove(0);
    db.submit(&[Reply {
        silent: true,
        ..reply(&before)
    }])
    .unwrap();
    assert_eq!(
        handle(&mut db, observe.clone(), 50, 1),
        json!({"error":"observe_disabled"})
    );
    drop(db);
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    assert!(db.ingest(&post(20)).unwrap());
    assert!(!db.ingest(&post(20)).unwrap());
    assert!(db.ingest(&proxy(21)).unwrap());
    assert!(
        !db.ingest(&Post {
            author_id: 99,
            ..post(22)
        })
        .unwrap()
    );
    assert!(db.ingest(&post(19)).unwrap());
    let item = db.read(10, 50, 1).unwrap().remove(0);
    let status = handle(&mut db, json!({"op":"status"}), 50, 11);
    assert_eq!(status["observe_pending"], 2);
    assert_eq!(status["observe_missing"], 0);
    assert_eq!(
        handle(&mut db, json!({"op":"observe","item":20}), 50, 11)["error"],
        "invalid_request"
    );
    drop(db);
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    let result = handle(&mut db, observe.clone(), 50, 12);
    assert_eq!(
        result,
        json!({"observations":[
            {"message_id":20,"author_id":5,"content":"post 20","ts":"2026-12-28T00:00:00Z"},
            {"message_id":19,"author_id":5,"content":"post 19","ts":"2026-12-28T00:00:00Z"}
        ]})
    );
    assert_eq!(db.head(12).unwrap(), Head::Leased(48));
    db.submit(&[reply(&item)]).unwrap();
    drop(db);
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    assert!(!db.ingest(&post(20)).unwrap());
    assert_eq!(handle(&mut db, observe, 50, 13), json!({"observations":[]}));
    assert_eq!(db.head(13).unwrap(), Head::Pending(21));
}

#[test]
fn missing_observation_remains_visible_without_stalling_or_losing_other_items() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    db.ingest(&post(10)).unwrap();
    db.ingest(&post(11)).unwrap();
    drop(db);
    let fixture = rusqlite::Connection::open(&path).unwrap();
    fixture
        .execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM messages WHERE id=10;")
        .unwrap();
    drop(fixture);
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    let observed = handle(&mut db, json!({"op":"observe"}), 50, 11);
    assert_eq!(observed["observations"][0]["message_id"], 11);
    let report = handle(&mut db, json!({"op":"status"}), 50, 12);
    assert_eq!(report["observe_pending"], 1);
    assert_eq!(report["observe_missing"], 1);
    assert_eq!(report["observe_missing_items"], json!([10]));
}

#[test]
fn pending_observations_survive_disable_and_prevent_removal_even_after_silent() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("queue.sqlite3");
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    for id in 1..=17 {
        db.ingest(&post(id)).unwrap();
        let item = db.read(1, 50, 1).unwrap().remove(0);
        db.submit(&[Reply {
            silent: true,
            ..reply(&item)
        }])
        .unwrap();
    }
    drop(db);
    let mut db = open(&dir);
    assert_eq!(
        handle(&mut db, json!({"op":"observe"}), 50, 11)["error"],
        "observe_disabled"
    );
    drop(db);
    assert!(
        Store::open(
            &path,
            Seat {
                humans: vec![],
                ..seat()
            }
        )
        .is_err()
    );
    let mut db = Store::open_with_observation(&path, seat(), true).unwrap();
    for count in [16, 1, 0] {
        let report = handle(&mut db, json!({"op":"observe"}), 50, 12);
        assert_eq!(report["observations"].as_array().unwrap().len(), count);
    }
    drop(db);
    assert!(
        Store::open(
            &path,
            Seat {
                humans: vec![],
                ..seat()
            }
        )
        .is_ok()
    );
}

#[test]
fn reactions_require_current_rights_and_leave_the_lease_and_silent_intact() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let mut old = db.read(10, 50, 1).unwrap().remove(0);
    for invalid in ["", "👍👍", "abc", "1", "<:test:123>", ":wave:", "👍/../@me"] {
        assert_eq!(react(&mut db, &old, invalid)["error"], "invalid_emoji");
    }
    old.message.channel_id = 4;
    assert_eq!(react(&mut db, &old, "👍")["error"], "rejected");
    old.message.channel_id = 3;
    assert_eq!(
        handle(
            &mut db,
            json!({"op":"react","item":10,"channel_id":3,
        "reply_nonce":old.reply_nonce,"emoji":"👍","message_id":11}),
            50,
            11
        )["error"],
        "invalid_request"
    );
    assert!(matches!(db.next_send(11).unwrap(), Dispatch::Idle));
    assert_eq!(react(&mut db, &old, "👩🏽‍💻")["status"], "outbox");
    assert_eq!(db.head(40).unwrap(), Head::Leased(20));
    let current = db.read(60, 50, 1).unwrap().remove(0);
    assert_eq!(react(&mut db, &old, "👩🏽‍💻")["error"], "rejected");
    assert_eq!(react(&mut db, &old, "👍")["error"], "rejected");
    assert_eq!(react(&mut db, &current, "👍")["status"], "outbox");
    db.submit(&[Reply {
        silent: true,
        ..reply(&current)
    }])
    .unwrap();
    assert_eq!(react(&mut db, &current, "👍")["error"], "rejected");
    assert_eq!(db.status(10).unwrap().as_deref(), Some("silent"));
}

#[test]
fn c1_database_keeps_its_lease_and_reaction_retry_survives_restart() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let item = db.read(10, 50, 1).unwrap().remove(0);
    drop(db);
    // C1 has the same seat, messages and history tables, but no reactions table.
    rusqlite::Connection::open(dir.path().join("queue.sqlite3"))
        .unwrap()
        .execute_batch("DROP TABLE reactions;")
        .unwrap();
    let mut db = open(&dir);
    assert_eq!(db.head(11).unwrap(), Head::Leased(49));
    assert_eq!(react(&mut db, &item, "👍")["status"], "outbox");
    assert!(matches!(db.next_send(11).unwrap(), Dispatch::React { .. }));
    db.finish_reaction(
        10,
        "👍",
        SendResult::RateLimited(std::time::Duration::from_millis(10)),
        11,
    )
    .unwrap();
    drop(db);
    let mut db = open(&dir);
    assert!(matches!(db.next_send(20).unwrap(), Dispatch::Wait(1)));
    assert!(matches!(db.next_send(21).unwrap(), Dispatch::React { .. }));
    db.finish_reaction(10, "👍", SendResult::Reacted, 21)
        .unwrap();
    assert_eq!(db.head(21).unwrap(), Head::Leased(39));
    db.submit(&[Reply {
        silent: true,
        ..reply(&item)
    }])
    .unwrap();
    assert!(matches!(db.next_send(22).unwrap(), Dispatch::Idle));
    let status = handle(&mut db, json!({"op":"status","items":[10]}), 50, 22);
    assert_eq!(
        status["results"][0],
        json!({"item":10,"status":"silent","reactions":{"👍":"reacted"}})
    );
}

#[test]
fn interrupted_and_blocked_reactions_do_not_consume_or_retry_a_reply() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let item = db.read(10, 50, 1).unwrap().remove(0);
    assert_eq!(
        react(&mut db, &item, "❤"),
        json!({"item":10,"emoji":"❤️","status":"outbox"})
    );
    assert!(matches!(
        db.next_send(11).unwrap(),
        Dispatch::React {
            item: 10,
            channel_id: 3,
            ..
        }
    ));
    drop(db);
    let mut db = open(&dir);
    assert_eq!(react(&mut db, &item, "❤️")["status"], "unknown");
    assert!(matches!(db.next_send(12).unwrap(), Dispatch::Idle));
    assert_eq!(react(&mut db, &item, "👍")["status"], "outbox");
    let switch = dir.path().join("send_disabled");
    std::fs::write(&switch, "").unwrap();
    assert_eq!(react(&mut db, &item, "👌")["error"], "send_disabled");
    assert!(matches!(db.next_send(13).unwrap(), Dispatch::Idle));
    std::fs::remove_file(switch).unwrap();
    let status = handle(&mut db, json!({"op":"status","items":[10]}), 50, 14);
    assert_eq!(
        status["results"][0],
        json!({"item":10,"status":"open","reactions":{"❤️":"unknown","👍":"blocked"}})
    );
    db.submit(&[reply(&item)]).unwrap();
    assert!(matches!(db.next_send(15).unwrap(), Dispatch::Send(_)));
}

#[test]
fn only_new_persisted_work_notifies_the_client() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    let mut arrivals = db.subscribe();
    db.ingest(&post(10)).unwrap();
    assert!(arrivals.has_changed().unwrap());
    assert_eq!(*arrivals.borrow_and_update(), Some(10));
    assert_eq!(db.head(0).unwrap(), Head::Pending(10));
    db.ingest(&post(10)).unwrap();
    db.ingest(&Post {
        author_id: 9,
        ..post(11)
    })
    .unwrap();
    assert!(!arrivals.has_changed().unwrap());
}

#[test]
fn summary_finds_unknown_replies_and_reactions_after_restart_without_a_nonce_or_body() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    db.ingest(&post(11)).unwrap();
    let items = db.read(10, 50, 2).unwrap();
    react(&mut db, &items[1], "👍");
    assert!(matches!(db.next_send(11).unwrap(), Dispatch::React { .. }));
    db.finish_reaction(11, "👍", SendResult::Unknown, 12)
        .unwrap();
    db.submit(&[reply(&items[0])]).unwrap();
    assert!(matches!(db.next_send(13).unwrap(), Dispatch::Send(_)));
    drop(db);
    let mut db = open(&dir);
    for _ in 0..2 {
        let report = handle(&mut db, json!({"op":"status"}), 50, 14);
        assert_eq!(
            report,
            json!({"head":"leased","remaining_ms":46,
            "send_disabled":false,"outbox_count":0,"unknown_count":2,"unknown_items":[11,10]})
        );
        assert!(matches!(db.next_send(15).unwrap(), Dispatch::Idle));
    }
    assert_eq!(
        handle(&mut db, json!({"op":"head"}), 50, 14),
        json!({"head":"leased","remaining_ms":46})
    );
    let results = handle(&mut db, json!({"op":"status","items":[10,11]}), 50, 14);
    assert_eq!(results["results"][0]["status"], "unknown");
    assert_eq!(results["results"][1]["reactions"]["👍"], "unknown");
}

#[test]
fn unknown_items_page_by_distinct_id_even_when_a_reply_and_reaction_both_failed() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    for id in 10..=30 {
        db.ingest(&post(id)).unwrap();
        let item = db.read(10, 50, 1).unwrap().remove(0);
        if id == 30 {
            react(&mut db, &item, "👍");
            assert!(matches!(db.next_send(11).unwrap(), Dispatch::React { .. }));
            db.finish_reaction(id, "👍", SendResult::Unknown, 12)
                .unwrap();
        }
        db.submit(&[reply(&item)]).unwrap();
        assert!(matches!(db.next_send(13).unwrap(), Dispatch::Send(_)));
        db.finish_send(id, SendResult::Unknown, 14).unwrap();
    }
    let first = handle(&mut db, json!({"op":"status"}), 50, 15);
    assert_eq!(first["unknown_count"], 22);
    assert_eq!(
        first["unknown_items"],
        json!((11..=30).rev().collect::<Vec<_>>())
    );
    let older = handle(&mut db, json!({"op":"status","before":11}), 50, 15);
    assert_eq!(older["unknown_items"], json!([10]));
    assert_eq!(older["unknown_count"], 22);
    assert_eq!(
        handle(
            &mut db,
            json!({"op":"status","before":11,"items":[10]}),
            50,
            15
        )["error"],
        "invalid_request"
    );
}

#[test]
fn emergency_stop_blocks_both_outboxes_even_during_rate_limit_and_keeps_receiving() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let item = db.read(10, 50, 1).unwrap().remove(0);
    react(&mut db, &item, "👍");
    db.submit(&[reply(&item)]).unwrap();
    assert!(matches!(db.next_send(11).unwrap(), Dispatch::Send(_)));
    db.finish_send(
        10,
        SendResult::RateLimited(std::time::Duration::from_secs(30)),
        12,
    )
    .unwrap();
    let switch = dir.path().join("send_disabled");
    std::fs::write(&switch, "").unwrap();
    assert!(matches!(db.next_send(13).unwrap(), Dispatch::Idle));
    let mut arrivals = db.subscribe();
    assert!(db.ingest(&post(11)).unwrap());
    assert_eq!(*arrivals.borrow_and_update(), Some(11));
    let summary = handle(&mut db, json!({"op":"status"}), 50, 14);
    assert_eq!(summary["send_disabled"], true);
    assert_eq!(summary["outbox_count"], 0);
    assert_eq!(summary["item"], 11);
    let new = db.read(15, 50, 1).unwrap().remove(0);
    assert!(db.submit(&[reply(&new)]).is_err());
    assert!(
        db.submit(&[Reply {
            silent: true,
            ..reply(&new)
        }])
        .is_err()
    );
    assert_eq!(react(&mut db, &new, "👍")["error"], "send_disabled");
    std::fs::remove_file(switch).unwrap();
    drop(db);
    let mut db = open(&dir);
    assert!(matches!(db.next_send(20).unwrap(), Dispatch::Idle));
    assert_eq!(
        handle(&mut db, json!({"op":"status","items":[10]}), 50, 40000)["results"][0],
        json!({"item":10,"status":"blocked","reactions":{"👍":"blocked"}})
    );
    db.submit(&[reply(&new)]).unwrap();
    assert!(matches!(db.next_send(21).unwrap(), Dispatch::Wait(29991)));
    assert!(matches!(db.next_send(40001).unwrap(),Dispatch::Send(out) if out.item==11));
}

#[test]
fn fifo_lease_survives_restart_and_reconciliation_never_extends_it() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    assert_eq!(db.head(0).unwrap(), Head::Empty);
    assert!(db.ingest(&post(10)).unwrap());
    assert!(!db.ingest(&post(10)).unwrap());
    assert!(db.ingest(&post(11)).unwrap());
    assert_eq!(db.head(0).unwrap(), Head::Pending(10));
    let old = db.read(100, 50, 1).unwrap().remove(0);
    assert_eq!(old.message.content, "post 10");
    assert_eq!(db.head(115).unwrap(), Head::Leased(35));
    drop(db);
    let mut db = open(&dir);
    assert_eq!(db.head(149).unwrap(), Head::Leased(1));
    assert!(db.read(149, 50, 2).unwrap().is_empty());
    assert_eq!(db.head(150).unwrap(), Head::Pending(10));
    let items = db.read(150, 50, 2).unwrap();
    assert_eq!(
        items.iter().map(|x| x.message.id).collect::<Vec<_>>(),
        [10, 11]
    );
    assert_ne!(old.reply_nonce, items[0].reply_nonce);
    assert!(db.submit(&[reply(&items[1]), reply(&old)]).is_err());
    assert!(
        db.submit(&[Reply {
            silent: true,
            ..reply(&old)
        }])
        .is_err()
    );
    assert_eq!(db.status(11).unwrap().as_deref(), Some("open"));
    db.submit(&[reply(&items[0]), reply(&items[1])]).unwrap();
    assert_eq!(db.head(300).unwrap(), Head::Empty);
}

#[test]
fn a_late_reply_can_win_before_reacquisition_and_is_queued_once() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let old = db.read(1, 20, 1).unwrap().remove(0);
    drop(db);
    let mut db = open(&dir);
    assert_eq!(db.head(30).unwrap(), Head::Pending(10));
    db.submit(&[reply(&old)]).unwrap();
    assert!(db.read(31, 20, 1).unwrap().is_empty());
    assert!(db.submit(&[reply(&old)]).is_err());
    drop(db);
    let mut db = open(&dir);
    let Dispatch::Send(out) = db.next_send(32).unwrap() else {
        panic!()
    };
    assert_eq!(
        (out.item, out.channel_id, out.text.as_str()),
        (10, 3, "了解")
    );
    assert_eq!(db.status(10).unwrap().as_deref(), Some("sending"));
    drop(db);
    let mut db = open(&dir);
    assert_eq!(db.status(10).unwrap().as_deref(), Some("unknown"));
    assert!(matches!(db.next_send(99).unwrap(), Dispatch::Idle));
    assert_eq!(db.head(99).unwrap(), Head::Empty);
}

#[test]
fn input_validation_and_send_switch_apply_to_the_whole_batch() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let item = db.read(1, 20, 1).unwrap().remove(0);
    for invalid in [
        Reply {
            channel_id: 4,
            ..reply(&item)
        },
        Reply {
            reply_nonce: "wrong".into(),
            ..reply(&item)
        },
        Reply {
            text: " \n".into(),
            ..reply(&item)
        },
        Reply {
            text: "日".repeat(2001),
            ..reply(&item)
        },
    ] {
        assert!(db.submit(&[invalid]).is_err());
    }
    assert!(db.submit(&[reply(&item), reply(&item)]).is_err());
    let switch = dir.path().join("send_disabled");
    std::fs::write(&switch, "").unwrap();
    assert!(db.submit(&[reply(&item)]).is_err());
    assert!(db.ingest(&post(11)).unwrap());
    std::fs::remove_file(&switch).unwrap();
    db.submit(&[reply(&item)]).unwrap();
    std::fs::write(&switch, "").unwrap();
    assert!(matches!(db.next_send(3).unwrap(), Dispatch::Idle));
    assert_eq!(db.status(10).unwrap().as_deref(), Some("blocked"));
    assert_eq!(db.head(3).unwrap(), Head::Pending(11));
}

#[test]
fn secrets_are_blocked_and_silent_never_reaches_discord() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    db.ingest(&post(11)).unwrap();
    let items = db.read(1, 20, 2).unwrap();
    db.submit(&[
        Reply {
            text: format!("{}.abcde.{}", "x".repeat(24), "y".repeat(26)),
            ..reply(&items[0])
        },
        Reply {
            silent: true,
            text: String::new(),
            ..reply(&items[1])
        },
    ])
    .unwrap();
    assert_eq!(db.status(10).unwrap().as_deref(), Some("blocked"));
    assert_eq!(db.status(11).unwrap().as_deref(), Some("silent"));
    assert!(matches!(db.next_send(1).unwrap(), Dispatch::Idle));
}

#[test]
fn channel_scope_author_and_loop_cap_are_checked_on_intake_and_send() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    for p in [
        Post {
            guild_id: 9,
            ..post(1)
        },
        Post {
            channel_id: 9,
            ..post(2)
        },
    ] {
        assert!(!db.ingest(&p).unwrap());
        assert_eq!(db.status(p.id).unwrap(), None);
    }
    for p in [
        Post {
            author_id: 2,
            ..proxy(3)
        },
        Post {
            mentions_bot: false,
            ..proxy(4)
        },
        Post {
            author_id: 5,
            ..proxy(5)
        },
        Post {
            author_id: 9,
            ..post(6)
        },
    ] {
        assert!(!db.ingest(&p).unwrap());
        assert_eq!(db.status(p.id).unwrap().as_deref(), Some("record_only"));
    }
    assert!(
        db.ingest(&Post {
            mentions_bot: false,
            reply_to: Some(3),
            reply_author: Some(2),
            ..proxy(10)
        })
        .unwrap()
    );
    assert!(db.ingest(&proxy(11)).unwrap());
    let items = db.read(1, 20, 2).unwrap();
    db.submit(&[reply(&items[0]), reply(&items[1])]).unwrap();
    assert!(matches!(db.next_send(1).unwrap(), Dispatch::Send(_)));
    db.finish_send(10, SendResult::Unknown, 1).unwrap();
    assert!(matches!(db.next_send(2).unwrap(), Dispatch::Idle));
    assert_eq!(db.status(11).unwrap().as_deref(), Some("loop_capped"));
    assert!(!db.ingest(&proxy(12)).unwrap());
    assert!(db.ingest(&post(13)).unwrap());
    assert!(db.ingest(&proxy(14)).unwrap());
}

#[test]
fn only_an_explicit_rate_limit_allows_retry_and_the_deadline_survives_restart() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    let item = db.read(0, 20, 1).unwrap().remove(0);
    db.submit(&[reply(&item)]).unwrap();
    assert!(matches!(db.next_send(1).unwrap(), Dispatch::Send(_)));
    db.finish_send(
        10,
        SendResult::RateLimited(std::time::Duration::from_millis(100)),
        1,
    )
    .unwrap();
    drop(db);
    let mut db = open(&dir);
    assert!(matches!(db.next_send(100).unwrap(), Dispatch::Wait(1)));
    assert!(matches!(db.next_send(101).unwrap(), Dispatch::Send(_)));
    db.finish_send(10, SendResult::Replied(88), 102).unwrap();
    assert!(db.finish_send(10, SendResult::Failed, 103).is_err());
    assert_eq!(db.status(10).unwrap().as_deref(), Some("replied"));
    assert!(matches!(db.next_send(104).unwrap(), Dispatch::Idle));
}

#[test]
fn a_newly_submitted_earlier_item_does_not_bypass_a_rate_limit() {
    let dir = TempDir::new().unwrap();
    let mut db = open(&dir);
    db.ingest(&post(10)).unwrap();
    db.ingest(&post(11)).unwrap();
    let batch = db.read(0, 20, 2).unwrap();
    db.submit(&[reply(&batch[1])]).unwrap();
    assert!(matches!(db.next_send(1).unwrap(), Dispatch::Send(_)));
    db.finish_send(
        11,
        SendResult::RateLimited(std::time::Duration::from_secs(2)),
        1,
    )
    .unwrap();
    db.submit(&[reply(&batch[0])]).unwrap();
    assert!(matches!(db.next_send(1001).unwrap(), Dispatch::Wait(1000)));
}
