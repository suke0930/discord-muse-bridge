use crate::discord::SendResult;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seat {
    pub guild_id: u64,
    pub bot_user_id: u64,
    pub channel_ids: Vec<u64>,
    pub humans: Vec<u64>,
    pub proxies: Vec<u64>,
    #[serde(default = "default_loop_cap")]
    pub bot_loop_cap: u32,
}

fn default_loop_cap() -> u32 {
    2_147_483_647
}

#[derive(Serialize, Deserialize)]
pub struct Post {
    pub id: u64,
    pub guild_id: u64,
    pub channel_id: u64,
    pub author_id: u64,
    pub is_bot: bool,
    pub mentions_bot: bool,
    pub reply_to: Option<u64>,
    pub reply_author: Option<u64>,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Head {
    Empty,
    Pending(u64),
    Leased(u64),
}

pub struct Item {
    pub message: Post,
    pub reply_nonce: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub item: u64,
    pub channel_id: u64,
    pub reply_nonce: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub silent: bool,
}

pub struct Outgoing {
    pub item: u64,
    pub channel_id: u64,
    pub text: String,
}

pub enum Dispatch {
    Idle,
    Wait(u64),
    CheckThread {
        channel: u64,
        parent: u64,
    },
    Send(Outgoing),
    React {
        item: u64,
        channel_id: u64,
        emoji: String,
    },
}

pub struct Store {
    db: Connection,
    seat: Seat,
    observe_enabled: bool,
    switch: PathBuf,
    arrivals: tokio::sync::watch::Sender<Option<u64>>,
}

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{20,}").unwrap()
});

impl Store {
    // Last possible Discord snowflake in the current millisecond.
    fn thread_cutoff() -> Result<u64> {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let elapsed = ms
            .checked_sub(1_420_070_400_000)
            .context("invalid server clock")?;
        Ok(((elapsed << 22) | 0x3f_ffff).try_into()?)
    }

    pub fn unsubscribe(path: &Path, seat: &Seat, channel: u64) -> Result<()> {
        let mut db =
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)
            .context("stop the server before unsubscribing")?;
        let parent: u64 = tx
            .query_row(
                "SELECT parent FROM thread_subscriptions, seat WHERE channel=?1
             AND json_extract(config,'$.guild_id')=?2 AND json_extract(config,'$.bot_user_id')=?3",
                params![channel, seat.guild_id, seat.bot_user_id],
                |r| r.get(0),
            )
            .optional()?
            .context("thread not subscribed on this seat")?;
        ensure!(
            seat.channel_ids.contains(&parent),
            "thread parent not configured"
        );
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE channel=? AND
              (status IN ('open','outbox','sending')
               OR id IN (SELECT item FROM reactions WHERE status IN ('outbox','sending'))
               OR id IN (SELECT item FROM observe_pending)))",
            [channel],
            |r| r.get(0),
        )?;
        ensure!(!pending, "thread has pending work");
        let saved = tx.execute(
            "INSERT OR REPLACE INTO thread_discovery(channel,parent,through_id)
             SELECT channel,?2,max(through_id,?3) FROM history WHERE channel=?1",
            params![channel, parent, Self::thread_cutoff()?],
        )?;
        ensure!(saved == 1, "missing thread cursor");
        tx.execute("DELETE FROM history WHERE channel=?", [channel])?;
        tx.execute(
            "DELETE FROM thread_subscriptions WHERE channel=?",
            [channel],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn open(path: impl AsRef<Path>, seat: Seat) -> Result<Self> {
        Self::open_with_observation(path, seat, false)
    }

    pub fn open_with_observation(
        path: impl AsRef<Path>,
        seat: Seat,
        observe_enabled: bool,
    ) -> Result<Self> {
        Self::begin_open(path.as_ref(), seat, observe_enabled)?.commit_open()
    }

    pub async fn open_seeded(
        path: impl AsRef<Path>,
        seat: Seat,
        observe_enabled: bool,
        api: &crate::discord::Discord,
    ) -> Result<Self> {
        let mut store = Self::begin_open(path.as_ref(), seat, observe_enabled)?;
        // A parent row bounds discovery even for threads that are currently invisible.
        let cutoff = Self::thread_cutoff()?;
        for parent in &store.seat.channel_ids {
            store.db.execute(
                "INSERT OR IGNORE INTO thread_discovery(channel,parent,through_id) VALUES(?1,?1,?2)",
                params![parent, cutoff],
            )?;
        }
        api.seed(&mut store).await?;
        store.commit_open()
    }

    fn begin_open(path: &Path, mut seat: Seat, observe_enabled: bool) -> Result<Self> {
        ensure!(
            seat.guild_id != 0 && seat.bot_user_id != 0 && !seat.channel_ids.is_empty(),
            "invalid seat"
        );
        for ids in [&mut seat.channel_ids, &mut seat.humans, &mut seat.proxies] {
            ids.sort_unstable();
            ids.dedup();
            ensure!(!ids.contains(&0), "invalid Discord id");
        }
        let db = Connection::open(path)?;
        // A second process must not interpret a live sender's reservation as a crash.
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL;")?;
        // Closing this connection before commit_open rolls back both policy and seeds.
        db.execute_batch("BEGIN EXCLUSIVE")?;
        db.execute_batch(include_str!("schema.sql"))?;
        let binding = serde_json::to_string(&seat)?;
        db.execute(
            "INSERT OR IGNORE INTO seat(id, config) VALUES (1, ?)",
            [&binding],
        )?;
        let existing: String =
            db.query_row("SELECT config FROM seat WHERE id=1", [], |r| r.get(0))?;
        if existing != binding {
            let previous: Seat = serde_json::from_str(&existing)?;
            ensure!(
                previous.guild_id == seat.guild_id && previous.bot_user_id == seat.bot_user_id,
                "database belongs to a different seat configuration"
            );
            // Never leave pending work outside the new channel or actor policy.
            let mut pending = db.prepare(
                "SELECT reason,json_extract(post,'$.author_id'),
                    coalesce((SELECT parent FROM thread_subscriptions WHERE channel=messages.channel),channel)
                 FROM messages
                 WHERE status IN ('open','outbox','sending')
                    OR id IN (SELECT item FROM reactions WHERE status IN ('outbox','sending'))
                    OR id IN (SELECT item FROM observe_pending)",
            )?;
            let mut rows = pending.query([])?;
            while let Some(row) = rows.next()? {
                ensure!(
                    seat.channel_ids.contains(&row.get(2)?),
                    "removed channel has pending work; restore previous configuration"
                );
                let author = row.get::<_, u64>(1)?;
                let allowed = match row.get::<_, String>(0)?.as_str() {
                    "human" => seat.humans.contains(&author),
                    "proxy" => seat.proxies.contains(&author),
                    _ => false,
                };
                ensure!(
                    allowed,
                    "removed actor has pending work; restore previous configuration"
                );
            }
            // Rejoining starts at the latest post, skipping the excluded interval.
            for channel in previous.channel_ids {
                if !seat.channel_ids.contains(&channel) {
                    db.execute(
                        "DELETE FROM history WHERE channel IN
                        (SELECT channel FROM thread_subscriptions WHERE parent=?)",
                        [channel],
                    )?;
                    db.execute("DELETE FROM thread_subscriptions WHERE parent=?", [channel])?;
                    db.execute("DELETE FROM thread_discovery WHERE parent=?", [channel])?;
                    db.execute("DELETE FROM history WHERE channel=?", [channel])?;
                }
            }
            db.execute("UPDATE seat SET config=? WHERE id=1", [&binding])?;
        }
        db.execute(
            "UPDATE messages SET status='unknown', reply=NULL WHERE status='sending'",
            [],
        )?;
        db.execute(
            "UPDATE reactions SET status='unknown' WHERE status='sending'",
            [],
        )?;
        Ok(Self {
            db,
            seat,
            observe_enabled,
            switch: path.with_file_name("send_disabled"),
            arrivals: tokio::sync::watch::Sender::new(None),
        })
    }

    fn commit_open(self) -> Result<Self> {
        let unknown = self.delivery_count("unknown")?;
        self.db.execute_batch("COMMIT")?;
        if unknown > 0 {
            eprintln!("status=unknown count={unknown}");
        }
        Ok(self)
    }

    pub fn seat(&self) -> &Seat {
        &self.seat
    }

    /// Arrivals may coalesce. Subscribers reconcile against `head` after a change.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<Option<u64>> {
        self.arrivals.subscribe()
    }

    pub(crate) fn cursor(&self, channel: u64) -> Result<Option<u64>> {
        ensure!(
            self.seat.channel_ids.contains(&channel) || self.thread(channel)?.is_some(),
            "unexpected history channel"
        );
        Ok(self
            .db
            .query_row(
                "SELECT through_id FROM history WHERE channel=?",
                [channel],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn thread(&self, channel: u64) -> Result<Option<(u64, u64, bool)>> {
        Ok(self
            .db
            .query_row(
                "SELECT parent,first_id,paused FROM thread_subscriptions WHERE channel=?",
                [channel],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    pub(crate) fn discovery_after(&self, parent: u64, thread: u64) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT coalesce(max(through_id),0) FROM thread_discovery
             WHERE parent=?1 AND channel IN (?1,?2)",
            params![parent, thread],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn checkpoint_thread(
        &mut self,
        parent: u64,
        thread: u64,
        through: u64,
    ) -> Result<()> {
        if self.thread(thread)?.is_some() {
            return self.checkpoint(thread, through);
        }
        self.db.execute(
            "INSERT INTO thread_discovery(channel,parent,through_id) VALUES(?,?,?)
             ON CONFLICT(channel) DO UPDATE SET through_id=max(through_id,excluded.through_id)",
            params![thread, parent, through],
        )?;
        Ok(())
    }

    pub(crate) fn threads(&self) -> Result<Vec<(u64, u64)>> {
        let mut rows = self
            .db
            .prepare("SELECT channel,parent FROM thread_subscriptions ORDER BY channel")?;
        Ok(rows
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn pause_thread(&self, channel: u64, paused: bool) -> Result<()> {
        if self.db.execute(
            "UPDATE thread_subscriptions SET paused=?1 WHERE channel=?2 AND paused<>?1",
            params![paused, channel],
        )? > 0
        {
            eprintln!("thread={channel} paused={paused}");
        }
        Ok(())
    }

    pub(crate) fn checkpoint(&mut self, channel: u64, through: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO history(channel,through_id) VALUES (?,?)
            ON CONFLICT(channel) DO UPDATE SET through_id=max(through_id,excluded.through_id)",
            [channel, through],
        )?;
        Ok(())
    }

    pub(crate) fn author(&self, channel: u64, id: u64) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT json_extract(post,'$.author_id') FROM messages WHERE id=? AND channel=?",
                [id, channel],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn status(&self, item: u64) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT status FROM messages WHERE id=?", [item], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub(crate) fn send_disabled(&self) -> Result<bool> {
        Self::disabled_at(&self.switch)
    }

    pub(crate) fn disabled_at(switch: &Path) -> Result<bool> {
        match switch.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn delivery_count(&self, status: &str) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT (SELECT count(*) FROM messages WHERE status=?1)
                  + (SELECT count(*) FROM reactions WHERE status=?1)",
            [status],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn unknown_items(&self, before: Option<u64>) -> Result<Vec<u64>> {
        let mut query = self.db.prepare(
            "SELECT id FROM messages WHERE status='unknown' AND (?1 IS NULL OR id < ?1)
             UNION SELECT item FROM reactions WHERE status='unknown' AND (?1 IS NULL OR item < ?1)
             ORDER BY 1 DESC LIMIT 20",
        )?;
        Ok(query
            .query_map([before], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn reactions(
        &self,
        item: u64,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut query = self
            .db
            .prepare("SELECT emoji,status FROM reactions WHERE item=?")?;
        let rows = query.query_map([item], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn react(
        &mut self,
        item: u64,
        channel: u64,
        nonce: &str,
        emoji: &emojis::Emoji,
    ) -> Result<String> {
        ensure!(!self.send_disabled()?, "send_disabled");
        let tx = self.db.transaction()?;
        // Check the current read capability even when returning a previous result.
        let authorized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages
             WHERE id=? AND channel=? AND status='open' AND nonce=?)",
            params![item, channel, nonce],
            |r| r.get(0),
        )?;
        ensure!(authorized, "stale_or_mismatched_reply");
        let key = params![item, emoji.as_str()];
        tx.execute(
            "INSERT INTO reactions(item,emoji,status) VALUES (?,?,'outbox')
            ON CONFLICT(item,emoji) DO NOTHING",
            key,
        )?;
        let status = tx.query_row(
            "SELECT status FROM reactions WHERE item=? AND emoji=?",
            key,
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(status)
    }

    fn epoch(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT coalesce(max(id),0) FROM messages WHERE reason='human'",
            [],
            |r| r.get(0),
        )?)
    }

    fn capped(&self, epoch: u64) -> Result<bool> {
        let used: u32 = self.db.query_row(
            "SELECT count(*) FROM messages WHERE epoch=? AND status IN ('sending','replied','unknown')",
            [epoch], |r| r.get(0))?;
        Ok(used >= self.seat.bot_loop_cap)
    }

    /// True only after a new actionable item has been durably recorded.
    pub fn ingest(&mut self, p: &Post) -> Result<bool> {
        self.ingest_with_parent(p, None)
    }

    pub(crate) fn ingest_with_parent(&mut self, p: &Post, invitation: Option<u64>) -> Result<bool> {
        let seat = &self.seat;
        if p.guild_id != seat.guild_id {
            return Ok(false);
        }
        if let Some(parent) = invitation {
            ensure!(
                seat.channel_ids.contains(&parent)
                    && !seat.channel_ids.contains(&p.channel_id)
                    && p.mentions_bot
                    && !p.is_bot
                    && seat.humans.contains(&p.author_id)
                    && p.author_id != seat.bot_user_id,
                "invalid thread invitation"
            );
            if p.id <= self.discovery_after(parent, p.channel_id)? {
                return Ok(false);
            }
        } else if !seat.channel_ids.contains(&p.channel_id)
            && !self
                .thread(p.channel_id)?
                .is_some_and(|(parent, first, paused)| {
                    !paused && seat.channel_ids.contains(&parent) && p.id >= first
                })
        {
            return Ok(false);
        }
        let (status, reason) = if p.author_id == seat.bot_user_id {
            ("record_only", "self")
        } else if !p.is_bot && seat.humans.contains(&p.author_id) {
            ("open", "human")
        } else if p.is_bot && seat.proxies.contains(&p.author_id) {
            if !(p.mentions_bot || p.reply_to.is_some() && p.reply_author == Some(seat.bot_user_id))
            {
                ("record_only", "not_addressed")
            } else if self.capped(self.epoch()?)? {
                ("loop_capped", "loop_cap")
            } else {
                ("open", "proxy")
            }
        } else {
            ("record_only", "other_author")
        };
        let tx = self.db.transaction()?;
        let added = tx.execute(
            "INSERT INTO messages(id,channel,post,status,reason) VALUES (?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
            params![p.id, p.channel_id, serde_json::to_string(p)?, status, reason])?;
        let queued = added == 1 && status == "open";
        if queued && let Some(parent) = invitation {
            tx.execute(
                "DELETE FROM thread_discovery WHERE channel=?",
                [p.channel_id],
            )?;
            tx.execute(
                "INSERT INTO thread_subscriptions(channel,parent,first_id) VALUES (?,?,?)",
                params![p.channel_id, parent, p.id],
            )?;
            tx.execute(
                "INSERT INTO history(channel,through_id) VALUES (?,?)",
                params![p.channel_id, p.id],
            )?;
        }
        if queued && self.observe_enabled && reason == "human" {
            tx.execute("INSERT INTO observe_pending(item) VALUES (?)", [p.id])?;
        }
        tx.commit()?;
        if queued {
            self.arrivals.send_replace(Some(p.id));
        }
        Ok(queued)
    }

    pub(crate) fn observation_counts(&self) -> Result<Option<(u64, u64, Vec<u64>)>> {
        let pending: u64 = self
            .db
            .query_row("SELECT count(*) FROM observe_pending", [], |r| r.get(0))?;
        if pending == 0 && !self.observe_enabled {
            return Ok(None);
        }
        let mut missing = self.db.prepare(
            "SELECT p.item,count(*) OVER () FROM observe_pending p
             LEFT JOIN messages m ON m.id=p.item AND m.reason='human'
             WHERE m.id IS NULL ORDER BY p.seq LIMIT 20",
        )?;
        let mut rows = missing.query([])?;
        let mut ids = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count = row.get(1)?;
            ids.push(row.get(0)?);
        }
        Ok(Some((pending, count, ids)))
    }

    pub(crate) fn observe(&mut self) -> Result<Vec<serde_json::Value>> {
        ensure!(self.observe_enabled, "observe_disabled");
        let tx = self.db.transaction()?;
        let mut items = Vec::new();
        {
            let mut query = tx.prepare(
                "SELECT m.id,m.post FROM observe_pending p JOIN messages m ON m.id=p.item
                 WHERE m.reason='human' ORDER BY p.seq LIMIT 16",
            )?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let post: Post = serde_json::from_str(&row.get::<_, String>(1)?)?;
                ensure!(
                    post.id == row.get::<_, u64>(0)?
                        && !post.is_bot
                        && self.seat.humans.contains(&post.author_id),
                    "invalid observation"
                );
                items.push(serde_json::json!({
                    "message_id":post.id, "author_id":post.author_id,
                    "content":post.content, "ts":post.created_at
                }));
            }
        }
        // A lost response must not redeliver the observation or touch the reply lease.
        for item in &items {
            tx.execute(
                "DELETE FROM observe_pending WHERE item=?",
                [item["message_id"].as_u64()],
            )?;
        }
        tx.commit()?;
        Ok(items)
    }

    pub fn head(&self, now_ms: u64) -> Result<Head> {
        Ok(self
            .db
            .query_row(
                "SELECT id, lease_until FROM messages WHERE status='open' ORDER BY seq LIMIT 1",
                [],
                |r| {
                    let until: u64 = r.get(1)?;
                    Ok(if until > now_ms {
                        Head::Leased(until - now_ms)
                    } else {
                        Head::Pending(r.get(0)?)
                    })
                },
            )
            .optional()?
            .unwrap_or(Head::Empty))
    }

    pub fn read(&mut self, now_ms: u64, lease_ms: u64, limit: u32) -> Result<Vec<Item>> {
        ensure!(
            lease_ms > 0 && (1..=100).contains(&limit),
            "invalid lease or batch size"
        );
        let until = now_ms.checked_add(lease_ms).context("lease overflow")?;
        let tx = self.db.transaction()?;
        let mut items = Vec::new();
        {
            let mut query = tx.prepare(
                "SELECT post,lease_until FROM messages WHERE status='open' ORDER BY seq LIMIT ?",
            )?;
            let mut rows = query.query([limit])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, u64>(1)? > now_ms {
                    break;
                }
                let message = serde_json::from_str(&row.get::<_, String>(0)?)?;
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes)?;
                let nonce = u128::from_be_bytes(bytes);
                items.push(Item {
                    message,
                    reply_nonce: format!("{nonce:032x}"),
                });
            }
        }
        for item in &items {
            tx.execute(
                "UPDATE messages SET lease_until=?,nonce=? WHERE id=?",
                params![until, item.reply_nonce, item.message.id],
            )?;
        }
        tx.commit()?;
        Ok(items)
    }

    pub fn submit(&mut self, replies: &[Reply]) -> Result<()> {
        ensure!(!self.send_disabled()?, "send_disabled");
        ensure!((1..=100).contains(&replies.len()), "invalid batch size");
        let tx = self.db.transaction()?;
        for entry in replies {
            let valid = entry.text.chars().count() <= 2000
                && (entry.silent || !entry.text.trim().is_empty());
            let (status, text) = if entry.silent {
                ("silent", None)
            } else if SECRET.is_match(&entry.text) {
                ("blocked", None)
            } else {
                ("outbox", Some(&entry.text))
            };
            // Expiry permits a new read. Only that read rotates the credential.
            if !valid
                || tx.execute(
                    "UPDATE messages SET status=?,reply=?,nonce=NULL,lease_until=0
                 WHERE id=? AND channel=? AND status='open' AND nonce=?",
                    params![
                        status,
                        text,
                        entry.item,
                        entry.channel_id,
                        entry.reply_nonce
                    ],
                )? != 1
            {
                tx.rollback()?;
                let reason = if valid {
                    "stale_or_mismatched_reply"
                } else {
                    "invalid_text"
                };
                self.db.execute(
                    "INSERT INTO rejected(item,reason) VALUES (?,?)",
                    params![entry.item, reason],
                )?;
                anyhow::bail!(reason);
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn next_send(&mut self, now_ms: u64) -> Result<Dispatch> {
        self.next_checked(now_ms, None)
    }

    pub(crate) fn next_checked(&mut self, now_ms: u64, checked: Option<u64>) -> Result<Dispatch> {
        // Stop both queues together, including work waiting for a Discord retry.
        if self.send_disabled()? {
            let tx = self.db.transaction()?;
            tx.execute(
                "UPDATE messages SET status='blocked',reply=NULL WHERE status='outbox'",
                [],
            )?;
            tx.execute(
                "UPDATE reactions SET status='blocked' WHERE status='outbox'",
                [],
            )?;
            tx.commit()?;
            return Ok(Dispatch::Idle);
        }
        let retry_at: u64 = self.db.query_row(
            "SELECT max(coalesce((SELECT max(retry_at) FROM messages WHERE status IN ('outbox','blocked')),0),
                        coalesce((SELECT max(retry_at) FROM reactions WHERE status IN ('outbox','blocked')),0))",
            [],
            |r| r.get(0),
        )?;
        if retry_at > now_ms {
            return Ok(if self.delivery_count("outbox")? == 0 {
                Dispatch::Idle
            } else {
                Dispatch::Wait(retry_at - now_ms)
            });
        }
        loop {
            let row = self
                .db
                .query_row(
                    "SELECT id,channel,reply,reason='proxy'
                 FROM messages WHERE status='outbox'
                   AND channel NOT IN (SELECT channel FROM thread_subscriptions WHERE paused)
                 ORDER BY seq LIMIT 1",
                    [],
                    |r| {
                        Ok((
                            Outgoing {
                                item: r.get(0)?,
                                channel_id: r.get(1)?,
                                text: r.get(2)?,
                            },
                            r.get::<_, bool>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((out, proxy)) = row else {
                return self.next_reaction(checked);
            };
            if checked != Some(out.channel_id)
                && let Some((parent, _, _)) = self.thread(out.channel_id)?
            {
                return Ok(Dispatch::CheckThread {
                    channel: out.channel_id,
                    parent,
                });
            }
            let epoch = if proxy { Some(self.epoch()?) } else { None };
            let status = if self.send_disabled()? {
                "blocked"
            } else if let Some(epoch) = epoch
                && self.capped(epoch)?
            {
                "loop_capped"
            } else {
                "sending"
            };
            self.db.execute("UPDATE messages SET status=?1,epoch=?2,reply=CASE WHEN ?1='sending' THEN reply END WHERE id=?3",
                params![status,epoch,out.item])?;
            if status == "sending" {
                return Ok(Dispatch::Send(out));
            }
        }
    }

    fn next_reaction(&mut self, checked: Option<u64>) -> Result<Dispatch> {
        let row = self
            .db
            .query_row(
                "SELECT r.item,m.channel,r.emoji FROM reactions r JOIN messages m ON m.id=r.item
             WHERE r.status='outbox' AND m.channel NOT IN
               (SELECT channel FROM thread_subscriptions WHERE paused)
             ORDER BY r.rowid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?;
        let Some((item, channel_id, emoji)) = row else {
            // Paused threads can still have work. Keep checking the stop flag without sending.
            return Ok(if self.delivery_count("outbox")? > 0 {
                Dispatch::Wait(1000)
            } else {
                Dispatch::Idle
            });
        };
        if checked != Some(channel_id)
            && let Some((parent, _, _)) = self.thread(channel_id)?
        {
            return Ok(Dispatch::CheckThread {
                channel: channel_id,
                parent,
            });
        }
        if self.send_disabled()? {
            self.db.execute(
                "UPDATE reactions SET status='blocked' WHERE status='outbox'",
                [],
            )?;
            return Ok(Dispatch::Idle);
        }
        self.db.execute(
            "UPDATE reactions SET status='sending' WHERE item=? AND emoji=?",
            params![item, emoji],
        )?;
        Ok(Dispatch::React {
            item,
            channel_id,
            emoji,
        })
    }

    pub fn finish_send(&mut self, item: u64, result: SendResult, now_ms: u64) -> Result<()> {
        ensure!(result != SendResult::Reacted, "invalid reply result");
        let (status, sent_id, retry_at) = Self::outcome(result, now_ms)?;
        ensure!(self.db.execute(
            "UPDATE messages SET status=?1,sent_id=?2,retry_at=?3,reply=CASE WHEN ?1='outbox' THEN reply END
             WHERE id=?4 AND status='sending'", params![status, sent_id, retry_at, item])? == 1, "not sending");
        Ok(())
    }

    pub fn finish_reaction(
        &mut self,
        item: u64,
        emoji: &str,
        result: SendResult,
        now_ms: u64,
    ) -> Result<()> {
        ensure!(
            !matches!(result, SendResult::Replied(_)),
            "invalid reaction result"
        );
        let (status, _, retry_at) = Self::outcome(result, now_ms)?;
        let changed = self.db.execute(
            "UPDATE reactions SET status=?,retry_at=? WHERE item=? AND emoji=? AND status='sending'",
            params![status, retry_at, item, emoji],
        )?;
        ensure!(changed == 1, "reaction not sending");
        Ok(())
    }

    fn outcome(result: SendResult, now_ms: u64) -> Result<(&'static str, Option<u64>, u64)> {
        Ok(match result {
            SendResult::Replied(id) => ("replied", Some(id), 0),
            SendResult::Reacted => ("reacted", None, 0),
            SendResult::Failed => ("failed", None, 0),
            SendResult::Unknown => ("unknown", None, 0),
            SendResult::RateLimited(delay) => {
                let ms = u64::try_from(delay.as_nanos().div_ceil(1_000_000))?.max(1);
                (
                    "outbox",
                    None,
                    now_ms.checked_add(ms).context("retry overflow")?,
                )
            }
        })
    }
}
