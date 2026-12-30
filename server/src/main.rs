use anyhow::{Context, Result, anyhow, bail, ensure};
use muse_bridge_server::{
    discord::Discord,
    health::{Health, PERIOD},
    protocol::{Config, handle_with_gateway as respond},
    store::{Head, Store},
    ws,
};
use std::{
    env, fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use twilight_gateway::{Event, EventTypeFlags, Intents, Shard, ShardId, StreamExt};

fn secret(dir: &Path, name: &str) -> Result<String> {
    if let Ok(token) = env::var(name) {
        return Ok(token);
    }
    let path = dir.join(".env");
    if path.try_exists()? {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                meta.is_file()
                    && meta.uid() == rustix::process::geteuid().as_raw()
                    && meta.mode() & 0o077 == 0,
                ".env must be private (0600) and owned by the server user"
            );
        }
        let invalid = |_| anyhow!("invalid .env");
        for entry in dotenvy::from_path_iter(path).map_err(invalid)? {
            let (key, value) = entry.map_err(invalid)?;
            if key == name {
                return Ok(value);
            }
        }
    }
    bail!("missing {name}")
}

fn prepare_data(data: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(data)?;
    let meta = fs::symlink_metadata(data)?;
    ensure!(meta.is_dir(), "data must be a directory, not a link");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
            "data must be owned by the server user and private (0700)"
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let config = match args.as_slice() {
        [flag, path] if flag == "--config" => Path::new(path),
        [flag, path, cmd, id] if flag == "--config" && cmd == "unsubscribe" => {
            let id = id
                .to_str()
                .and_then(|s| s.parse::<std::num::NonZeroU64>().ok())
                .context("invalid thread ID")?
                .get();
            let path = Path::new(path);
            let config: Config = toml::from_str(&fs::read_to_string(path)?)
                .map_err(|_| anyhow!("invalid seat config"))?;
            let data = path.parent().context("invalid config path")?.join("data");
            ensure!(data.exists(), "missing seat data");
            prepare_data(&data)?;
            Store::unsubscribe(&data.join("queue.sqlite3"), &config.seat, id)?;
            println!("{{\"unsubscribed\":{id}}}");
            return Ok(());
        }
        _ => bail!("usage: muse-bridge-server --config PATH [unsubscribe THREAD_ID]"),
    };
    let dir = config.parent().context("invalid config path")?;
    let token = secret(dir, "DISCORD_TOKEN")?;
    let Config { seat, bridge } =
        toml::from_str(&fs::read_to_string(config)?).map_err(|_| anyhow!("invalid seat config"))?;
    let key = secret(dir, "BRIDGE_SECRET")?;
    ensure!(
        key != token && key.len() >= 32 && key.bytes().all(|b| b.is_ascii_graphic()),
        "invalid BRIDGE_SECRET"
    );
    let tls = match bridge.tls {
        Some(files) => Some(ws::tls_acceptor(
            &dir.join(files.cert),
            &dir.join(files.key),
        )?),
        None => {
            eprintln!(
                "warning: ws:// sends credentials and messages in plaintext; use only on a trusted private link"
            );
            None
        }
    };
    let lease_ms = u64::from(bridge.lease_secs.get()) * 1000;
    let ops = bridge.ops_channel_id.map(|id| id.get());
    ensure!(
        ops.is_none_or(|id| !seat.channel_ids.contains(&id)),
        "ops_channel_id must be separate from channel_ids"
    );
    let mut api = Discord::new(&token)?;
    api.verify_bot(seat.bot_user_id).await?;
    for &channel in &seat.channel_ids {
        api.verify_channel(seat.guild_id, channel).await?;
    }
    let data = dir.join("data");
    prepare_data(&data)?;
    let listener = tokio::net::TcpListener::bind(bridge.listen).await?;
    let mut db = Store::open_seeded(data.join("queue.sqlite3"), seat, bridge.observe, &api).await?;
    let (calls, mut requests) = mpsc::channel(8);
    let (mut health, absent) =
        Health::start(&api, db.seat().guild_id, ops, data.join("send_disabled"));
    let mut sample = tokio::time::interval(PERIOD);
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut server = tokio::spawn(ws::serve_monitored(
        listener,
        key,
        tls,
        db.subscribe(),
        calls,
        absent,
    ));

    let intents = Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT;
    let mut shard = Shard::new(ShardId::ONE, token, intents);
    let wanted = EventTypeFlags::READY
        | EventTypeFlags::RESUMED
        | EventTypeFlags::MESSAGE_CREATE
        | EventTypeFlags::THREAD_CREATE
        | EventTypeFlags::THREAD_UPDATE
        | EventTypeFlags::THREAD_DELETE;
    // Keep Gateway heartbeats running during REST pagination and rate limits.
    let (tx, mut events) = mpsc::channel(256);
    tokio::spawn(async move {
        while let Some(event) = shard.next_event(wanted).await {
            if tx.send(event.ok()).await.is_err() {
                break;
            }
        }
    });

    let mut ready = false;
    let mut retry = None;
    let mut repair = None;
    let mut pending = None;
    loop {
        tokio::select! {
            result = &mut server => return result?,
            _ = sample.tick() => {
                let head = if ready && pending.is_none() {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
                    db.head(now).ok()
                } else { None };
                health.observe(head);
                continue;
            }
            Some(call) = requests.recv() => {
                if call.reply.is_closed() {continue;}
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
                let result = respond(&mut db,call.request,lease_ms,now,ready && pending.is_none());
                if result["items"].as_array().is_some_and(|items| !items.is_empty()) {
                    // A short lease may expire between samples.
                    health.observe(Some(Head::Leased(lease_ms)));
                }
                let accepted = result.get("accepted").is_some() || result["status"] == "outbox";
                let _ = call.reply.send(result);
                if accepted {
                    retry = api.flush(&mut db).await?;
                }
                continue;
            }
            // Preserve event order while a failed history page is awaiting retry.
            event = events.recv(), if repair.is_none() => match event.context("Discord Gateway closed")? {
                Some(Event::Ready(info)) => {
                    ensure!(info.user.id.get() == db.seat().bot_user_id, "unexpected Discord bot");
                }
                Some(Event::Resumed) => {}
                Some(Event::GatewayClose(_)) => {
                    health.observe(None);
                    ready = false;
                    retry = None;
                    continue;
                }
                Some(event @ (Event::MessageCreate(_) | Event::ThreadCreate(_) |
                    Event::ThreadUpdate(_) | Event::ThreadDelete(_))) => pending = Some(event),
                None if ready => eprintln!("Gateway event unavailable; checking history"),
                _ => continue,
            },
            _ = tokio::time::sleep_until(repair.unwrap_or_else(tokio::time::Instant::now)), if repair.is_some() => {}
            _ = tokio::time::sleep_until(retry.unwrap_or_else(tokio::time::Instant::now)), if retry.is_some() => {
                retry = api.flush(&mut db).await?;
                continue;
            }
        }
        if let Some(event) = pending.take() {
            let retrying = repair.take().is_some();
            match api.gateway_event(&mut db, &event).await {
                Ok(resume) if ready && (resume || retrying) => {}
                Ok(_) => continue,
                Err(err) => {
                    health.observe(None);
                    // Retain the first mention: it has no history cursor until the lookup succeeds.
                    repair = Some(Discord::retry_read(err)?);
                    pending = Some(event);
                    retry = None;
                    continue;
                }
            }
        }
        health.observe(None);
        repair = api.synchronize(&mut db).await?;
        ready = repair.is_none();
        if !ready {
            retry = None;
            continue;
        }
        retry = api.flush(&mut db).await?;
        eprintln!("Gateway synchronized");
    }
}

#[cfg(all(test, unix))]
#[test]
fn outage_exposes_delivery_state_but_never_an_empty_head_or_processing_rights() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
    let mut db = Store::open(dir.path().join("test.db"), config.seat).unwrap();
    for op in ["head", "read", "submit", "react"] {
        assert_eq!(
            respond(&mut db, json!({"op":op}), 100, 0, false),
            json!({"error":"gateway_unavailable"})
        );
    }
    assert_eq!(
        respond(&mut db, json!({"op":"status"}), 100, 0, false),
        json!({"error":"gateway_unavailable","send_disabled":false,"outbox_count":0,"unknown_count":0,"unknown_items":[]})
    );
    assert_eq!(
        respond(&mut db, json!({"op":"status","items":[10]}), 100, 0, false),
        json!({"results":[{"item":10,"status":null}]})
    );
    assert_eq!(
        respond(&mut db, json!({"op":"head"}), 100, 0, true),
        json!({"head":"empty"})
    );
}

#[cfg(all(test, unix))]
#[test]
fn data_must_be_private_even_if_it_already_exists() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    prepare_data(&data).unwrap();
    prepare_data(&data).unwrap();
    let link = dir.path().join("alias");
    symlink(&data, &link).unwrap();
    assert!(prepare_data(&link).is_err());
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(prepare_data(&data).is_err());
}
