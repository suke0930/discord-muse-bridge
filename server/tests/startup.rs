use std::process::Command;

#[test]
fn unsubscribe_is_local_exclusive_and_preserves_pending_work_and_history() {
    use muse_bridge_server::{protocol::Config, store::Store};
    use rusqlite::Connection;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = include_str!("../config.example.toml");
    std::fs::write(dir.path().join("config.toml"), config).unwrap();
    let seat = toml::from_str::<Config>(config).unwrap().seat;
    let parent = seat.channel_ids[0];
    let path = data.join("queue.sqlite3");
    let cancel = |id: &str| {
        Command::new(env!("CARGO_BIN_EXE_muse-bridge-server"))
            .current_dir(dir.path())
            .env_clear()
            .args(["--config", "config.toml", "unsubscribe", id])
            .output()
            .unwrap()
    };
    assert!(!cancel("17").status.success());
    assert!(!path.exists());
    drop(Store::open(&path, seat.clone()).unwrap());
    let db = Connection::open(&path).unwrap();
    db.execute(
        "INSERT INTO thread_subscriptions VALUES(17,?,20,1)",
        [parent],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO history VALUES(17,21);
        INSERT INTO messages(id,channel,post,status,reason) VALUES(20,17,'{}','open','human');",
    )
    .unwrap();
    for (table, clear) in [
        ("", "UPDATE messages SET status='outbox'"),
        ("", "UPDATE messages SET status='silent'"),
        (
            "INSERT INTO reactions VALUES(20,'a','sending',0)",
            "DELETE FROM reactions",
        ),
        (
            "INSERT INTO observe_pending(item) VALUES(20)",
            "DELETE FROM observe_pending",
        ),
    ] {
        db.execute_batch(table).unwrap();
        let denied = cancel("17");
        assert!(!denied.status.success());
        assert!(String::from_utf8_lossy(&denied.stderr).contains("pending work"));
        db.execute_batch(clear).unwrap();
    }
    drop(db);
    let live = Store::open(&path, seat).unwrap();
    assert!(!cancel("17").status.success());
    drop(live);
    assert!(!cancel("18").status.success());
    let result = cancel("17");
    assert!(result.status.success(), "{result:?}");
    assert!(!cancel("17").status.success());
    let db = Connection::open(&path).unwrap();
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, u64>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM thread_subscriptions"), 0);
    assert_eq!(count("SELECT count(*) FROM history WHERE channel=17"), 0);
    assert_eq!(
        count("SELECT count(*) FROM messages WHERE status='silent'"),
        1
    );
    assert!(count("SELECT through_id FROM thread_discovery WHERE channel=17") > 21);
}

#[test]
fn example_configuration_opens_an_isolated_seat() {
    use muse_bridge_server::store::{Head, Store};
    let dir = tempfile::tempdir().unwrap();
    let seat = toml::from_str::<muse_bridge_server::protocol::Config>(include_str!(
        "../config.example.toml"
    ))
    .unwrap()
    .seat;
    assert_eq!(seat.bot_loop_cap, 2_147_483_647);
    let omitted = include_str!("../config.example.toml").replace("bot_loop_cap = 2147483647", "");
    let default: muse_bridge_server::protocol::Config = toml::from_str(&omitted).unwrap();
    assert_eq!(default.seat.bot_loop_cap, seat.bot_loop_cap);
    let db = Store::open(dir.path().join("queue.sqlite3"), seat).unwrap();
    assert_eq!(db.head(0).unwrap(), Head::Empty);
}

#[test]
#[cfg(unix)]
fn rejects_a_public_env_before_reading_credentials() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, "DISCORD_TOKEN=sentinel\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_muse-bridge-server"))
        .current_dir(dir.path())
        .env_clear()
        .args(["--config", "config.toml"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("0600") && !stderr.contains("sentinel"));
}

#[test]
fn missing_token_does_not_create_state_or_start_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_muse-bridge-server"))
        .current_dir(dir.path())
        .env_clear()
        .arg("--config")
        .arg("config.toml")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("DISCORD_TOKEN"));
    assert!(!dir.path().join("data").exists());
}

#[test]
fn rejected_configuration_does_not_leak_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "secret = 'sentinel'").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_muse-bridge-server"))
        .current_dir(dir.path())
        .env_clear()
        .env("DISCORD_TOKEN", "sentinel")
        .arg("--config")
        .arg("config.toml")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("config"));
    assert!(!stderr.contains("sentinel"));
}
