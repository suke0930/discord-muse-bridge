use std::{
    collections::HashSet,
    fmt::Write as _,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::store::{Dispatch, Post, Store};
use anyhow::{Result, anyhow, ensure};
use reqwest::{
    Client, Response, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use twilight_gateway::Event;
use twilight_model::channel::{Message, message::MessageType};

#[derive(Clone)]
pub struct Discord {
    client: Client,
    api: String,
    forums: HashSet<u64>,
}

#[derive(Debug)]
struct TemporaryGetFailure;

impl std::fmt::Display for TemporaryGetFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("temporary Discord GET failure")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendResult {
    Replied(u64),
    Reacted,
    Failed,
    Unknown,
    RateLimited(Duration),
}

impl Discord {
    pub async fn flush(&self, db: &mut Store) -> Result<Option<tokio::time::Instant>> {
        let now_ms = || -> Result<u64> {
            Ok(SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?)
        };
        let mut checked = None;
        loop {
            match db.next_checked(now_ms()?, checked.take())? {
                // A POST can unarchive a thread. Keep the work in outbox until the GET succeeds.
                Dispatch::CheckThread { channel, parent } => {
                    match self.active_parent(channel, db.seat().guild_id).await {
                        Ok(Some(id)) if id == parent => checked = Some(channel),
                        Ok(_) => db.pause_thread(channel, true)?,
                        Err(err) => return Self::retry_read(err).map(Some),
                    }
                }
                Dispatch::Idle => return Ok(None),
                Dispatch::Wait(ms) => {
                    return Ok(Some(
                        // Recheck send_disabled during long cooldowns. SQLite owns the retry deadline.
                        tokio::time::Instant::now() + Duration::from_millis(ms.min(1000)),
                    ));
                }
                Dispatch::Send(out) => {
                    let result = self.send(out.channel_id, out.item, &out.text).await;
                    if result == SendResult::Unknown {
                        eprintln!("item={} status=unknown", out.item);
                    }
                    db.finish_send(out.item, result, now_ms()?)?;
                }
                Dispatch::React {
                    item,
                    channel_id,
                    emoji,
                } => {
                    let result = self.react(channel_id, item, &emoji).await;
                    if result == SendResult::Unknown {
                        eprintln!("item={item} reaction=unknown");
                    }
                    db.finish_reaction(item, &emoji, result, now_ms()?)?;
                }
            }
        }
    }

    pub async fn seed(&self, db: &mut Store) -> Result<()> {
        for channel in db.seat().channel_ids.clone() {
            if self.forums.contains(&channel) || db.cursor(channel)?.is_some() {
                continue;
            }
            let latest = self.history(db, channel, None).await?;
            ensure!(
                latest.iter().all(|m| m.channel_id.get() == channel),
                "invalid seed channel"
            );
            db.checkpoint(channel, latest.first().map_or(0, |m| m.id.get()))?;
        }
        Ok(())
    }

    pub fn retry_read(error: anyhow::Error) -> Result<tokio::time::Instant> {
        if !error.is::<TemporaryGetFailure>() {
            return Err(error);
        }
        eprintln!("Discord GET unavailable; retrying history in 5s");
        Ok(tokio::time::Instant::now() + Duration::from_secs(5))
    }

    pub async fn synchronize(&self, db: &mut Store) -> Result<Option<tokio::time::Instant>> {
        match self.repair_all(db).await {
            Ok(()) => Ok(None),
            Err(error) => Self::retry_read(error).map(Some),
        }
    }

    pub async fn repair_all(&self, db: &mut Store) -> Result<()> {
        let seat = db.seat();
        let guild = seat.guild_id;
        let mut channels: Vec<_> = seat
            .channel_ids
            .iter()
            .copied()
            .filter(|id| !self.forums.contains(id))
            .map(|id| (id, None))
            .collect();
        if !seat.humans.is_empty() {
            let active: Value =
                decode(self.get(format!("/guilds/{guild}/threads/active")).await?).await?;
            for thread in active["threads"]
                .as_array()
                .ok_or_else(|| anyhow!("missing active threads"))?
            {
                let Some(id) = snowflake(&thread["id"]) else {
                    continue;
                };
                if let Some(parent) = thread_parent(thread, id, guild)
                    && seat.channel_ids.contains(&parent)
                    && db.thread(id)?.is_none()
                {
                    channels.push((id, Some(parent)));
                }
            }
        }
        for (thread, parent) in db.threads()? {
            let active = db.seat().channel_ids.contains(&parent)
                && self.active_parent(thread, guild).await? == Some(parent);
            db.pause_thread(thread, !active)?;
            if active {
                channels.push((thread, None));
            }
        }
        self.repair(db, channels).await
    }

    async fn repair(&self, db: &mut Store, channels: Vec<(u64, Option<u64>)>) -> Result<()> {
        // The loop cap is seat-wide. Merge by snowflake, buffering one page per channel.
        let mut pages = Vec::new();
        for (channel, parent) in channels {
            let after = match parent {
                Some(id) => db.discovery_after(id, channel)?,
                None => db
                    .cursor(channel)?
                    .ok_or_else(|| anyhow!("missing history cursor"))?,
            };
            let page = self.history(db, channel, Some(after)).await?;
            pages.push((channel, parent, after, page.len() == 100, page.into_iter()));
        }
        while let Some((channel, parent, after, more, page)) = pages
            .iter_mut()
            .filter(|(_, _, _, _, p)| p.len() > 0)
            .min_by_key(|(_, _, _, _, p)| p.as_slice()[0].id)
        {
            let m = page.next().expect("nonempty history page");
            ensure!(
                m.channel_id.get() == *channel
                    && m.id.get() > *after
                    && m.guild_id.is_none_or(|g| g.get() == db.seat().guild_id),
                "invalid Discord history page"
            );
            self.record_from(db, &m, *parent).await?;
            *after = m.id.get();
            if page.len() == 0 {
                match *parent {
                    Some(id) => db.checkpoint_thread(id, *channel, *after)?,
                    None => db.checkpoint(*channel, *after)?,
                }
                if *more {
                    *page = self.history(db, *channel, Some(*after)).await?.into_iter();
                    *more = page.len() == 100;
                }
            }
        }
        Ok(())
    }

    /// Returns true when a paused subscription needs history repair before delivery resumes.
    pub async fn gateway_event(&self, db: &mut Store, event: &Event) -> Result<bool> {
        let guild = db.seat().guild_id;
        if event.guild_id().map(|id| id.get()) != Some(guild) {
            return Ok(false);
        }
        let thread = match event {
            Event::MessageCreate(event) => {
                if db
                    .thread(event.channel_id.get())?
                    .is_some_and(|(_, _, paused)| paused)
                {
                    return Ok(true);
                }
                self.record(db, &event.message).await?;
                return Ok(false);
            }
            Event::ThreadDelete(event) => {
                db.pause_thread(event.id.get(), true)?;
                return Ok(false);
            }
            Event::ThreadUpdate(event) => &event.0,
            Event::ThreadCreate(event) => &event.0,
            _ => return Ok(false),
        };
        let id = thread.id.get();
        let parent = thread.parent_id.map(|id| id.get());
        let Some(parent) = parent.filter(|id| db.seat().channel_ids.contains(id)) else {
            return Ok(false);
        };
        if !thread.kind.is_thread() {
            return Ok(false);
        }
        if let Some((expected, _, paused)) = db.thread(id)? {
            if parent != expected || thread.thread_metadata.as_ref().is_some_and(|t| t.archived) {
                db.pause_thread(id, true)?;
                return Ok(false);
            }
            return Ok(paused);
        }
        if thread.thread_metadata.as_ref().is_none_or(|t| t.archived) || db.seat().humans.is_empty()
        {
            return Ok(false);
        }
        // A thread archived during downtime only becomes discoverable on reopening.
        if !matches!(event, Event::ThreadCreate(_)) || thread.newly_created != Some(true) {
            self.repair(db, vec![(id, Some(parent))]).await?;
        } else if self.forums.contains(&parent) {
            let response = self.get(format!("/channels/{id}/messages/{id}")).await?;
            if matches!(
                response.status(),
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ) {
                return Ok(false);
            }
            let mut starter: Message = decode(response).await?;
            ensure!(
                starter.id.get() == id
                    && starter.channel_id == thread.id
                    && starter.guild_id.is_none_or(|g| g.get() == guild),
                "invalid forum starter"
            );
            starter.guild_id = thread.guild_id;
            self.record(db, &starter).await?;
        }
        Ok(false)
    }

    pub async fn record(&self, db: &mut Store, m: &Message) -> Result<bool> {
        self.record_from(db, m, None).await
    }

    // Only history from a verified active thread may supply a missing REST guild.
    async fn record_from(
        &self,
        db: &mut Store,
        m: &Message,
        verified_parent: Option<u64>,
    ) -> Result<bool> {
        let seat = db.seat();
        let channel = m.channel_id.get();
        if matches!(
            m.kind,
            MessageType::ThreadCreated | MessageType::ThreadStarterMessage
        ) || self.forums.contains(&channel)
            || m.guild_id.is_some_and(|g| g.get() != seat.guild_id)
            || db.status(m.id.get())?.is_some()
        {
            return Ok(false);
        }
        let mentions_bot = m.mentions.iter().any(|u| u.id.get() == seat.bot_user_id);
        let mut invitation = None;
        if !seat.channel_ids.contains(&channel) {
            match db.thread(channel)? {
                Some((parent, first, paused)) => {
                    if paused || m.id.get() < first || !seat.channel_ids.contains(&parent) {
                        return Ok(false);
                    }
                }
                None => {
                    if (m.guild_id.is_none() && verified_parent.is_none())
                        || m.author.bot
                        || m.webhook_id.is_some()
                        || m.author.id.get() == seat.bot_user_id
                        || !mentions_bot
                        || !seat.humans.contains(&m.author.id.get())
                    {
                        return Ok(false);
                    }
                    invitation = match verified_parent {
                        Some(parent) => Some(parent),
                        None => self.active_parent(channel, seat.guild_id).await?,
                    };
                    if !invitation.is_some_and(|id| seat.channel_ids.contains(&id)) {
                        return Ok(false);
                    }
                }
            }
        }
        let reply_to = m
            .reference
            .as_ref()
            .filter(|r| m.kind == MessageType::Reply && r.channel_id == Some(m.channel_id))
            .and_then(|r| r.message_id)
            .map(|id| id.get());
        let mut reply_author = None;
        if let Some(id) = reply_to
            && m.author.bot
            && !mentions_bot
            && seat.proxies.contains(&m.author.id.get())
        {
            reply_author = m
                .referenced_message
                .as_ref()
                .filter(|parent| parent.id.get() == id && parent.channel_id == m.channel_id)
                .map(|parent| parent.author.id.get());
            if reply_author.is_none() {
                reply_author = db.author(channel, id)?;
            }
            if reply_author.is_none() {
                reply_author = self.author(channel, id).await?;
            }
        }
        db.ingest_with_parent(
            &Post {
                id: m.id.get(),
                guild_id: seat.guild_id,
                channel_id: channel,
                author_id: m.author.id.get(),
                is_bot: m.author.bot,
                mentions_bot,
                reply_to,
                reply_author,
                content: m.content.clone(),
                created_at: m.timestamp.iso_8601().to_string(),
            },
            invitation,
        )
    }

    pub fn new(token: &str) -> Result<Self> {
        ensure!(!token.trim().is_empty(), "missing Discord token");
        let mut auth = HeaderValue::from_str(&format!("Bot {token}"))
            .map_err(|_| anyhow!("invalid Discord token"))?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let client = Client::builder()
            .default_headers(headers)
            .user_agent(concat!(
                "DiscordBot (https://github.com/suke0930/discord-muse-bridge, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| anyhow!("Discord client initialization failed"))?;
        Ok(Self {
            client,
            api: "https://discord.com/api/v10".into(),
            forums: HashSet::new(),
        })
    }

    async fn get(&self, path: String) -> Result<Response> {
        let url = format!("{}{path}", self.api);
        loop {
            let response = self
                .client
                .get(&url)
                .send()
                .await
                .map_err(|_| anyhow::Error::msg(TemporaryGetFailure))?;
            if response.status().is_server_error()
                || response.status() == StatusCode::REQUEST_TIMEOUT
            {
                return Err(anyhow::Error::msg(TemporaryGetFailure));
            }
            if response.status() != StatusCode::TOO_MANY_REQUESTS {
                return Ok(response);
            }
            tokio::time::sleep(retry_after(response).await).await;
        }
    }

    pub async fn verify_bot(&self, id: u64) -> Result<()> {
        let data: Value = decode(self.get("/users/@me".into()).await?).await?;
        ensure!(
            data["bot"] == true && snowflake(&data["id"]) == Some(id),
            "unexpected Discord bot"
        );
        Ok(())
    }

    pub async fn verify_channel(&mut self, guild: u64, channel: u64) -> Result<()> {
        let data = self.channel(guild, channel).await?;
        match data["type"].as_u64() {
            Some(15) => {
                self.forums.insert(channel);
            }
            Some(10..=12) => anyhow::bail!("configure the thread parent instead of a thread ID"),
            _ => {}
        }
        Ok(())
    }

    async fn channel(&self, guild: u64, channel: u64) -> Result<Value> {
        let response = self.get(format!("/channels/{channel}")).await?;
        let data: Value = decode(response).await?;
        ensure!(
            snowflake(&data["id"]) == Some(channel) && snowflake(&data["guild_id"]) == Some(guild),
            "Discord channel or guild mismatch"
        );
        Ok(data)
    }

    pub(crate) async fn notify(
        &self,
        guild: u64,
        channel: u64,
        switch: &std::path::Path,
        notice: crate::health::Notice,
    ) -> Option<SendResult> {
        if Store::disabled_at(switch).unwrap_or(true) {
            return None;
        }
        let target =
            tokio::time::timeout(Duration::from_secs(30), self.channel(guild, channel)).await;
        if !matches!(target, Ok(Ok(data)) if data["type"] == 0) {
            return Some(SendResult::Failed);
        }
        if Store::disabled_at(switch).unwrap_or(true) {
            return None;
        }
        let request = self
            .client
            .post(format!("{}/channels/{channel}/messages", self.api))
            .json(&json!({"content":format!("Muse Bridge: {}",notice.name()),
                "allowed_mentions":{"parse":[]}}));
        Some(Self::deliver(request, false).await)
    }

    async fn active_parent(&self, channel: u64, guild: u64) -> Result<Option<u64>> {
        let response = self.get(format!("/channels/{channel}")).await?;
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            return Ok(None);
        }
        let data: Value = decode(response).await?;
        Ok(thread_parent(&data, channel, guild))
    }

    async fn history(&self, db: &Store, channel: u64, after: Option<u64>) -> Result<Vec<Message>> {
        let query = match after {
            None => "limit=1".to_owned(),
            Some(id) => format!("after={id}&limit=100"),
        };
        let response = self
            .get(format!("/channels/{channel}/messages?{query}"))
            .await?;
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) && !db.seat().channel_ids.contains(&channel)
        {
            db.pause_thread(channel, true)?;
            return Ok(Vec::new());
        }
        let mut messages: Vec<Message> = decode(response).await?;
        messages.sort_unstable_by_key(|m| m.id);
        Ok(messages)
    }

    async fn author(&self, channel: u64, message: u64) -> Result<Option<u64>> {
        let response = self
            .get(format!("/channels/{channel}/messages/{message}"))
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let data: Value = decode(response).await?;
        let id =
            snowflake(&data["author"]["id"]).ok_or_else(|| anyhow!("invalid Discord author"))?;
        Ok(Some(id))
    }

    async fn react(&self, channel: u64, message: u64, emoji: &str) -> SendResult {
        let mut url = reqwest::Url::parse(&format!(
            "{}/channels/{channel}/messages/{message}/reactions",
            self.api
        ))
        .expect("fixed Discord URL");
        url.path_segments_mut()
            .expect("HTTP URL")
            .push(emoji)
            .push("@me");
        Self::deliver(self.client.put(url), true).await
    }

    async fn send(&self, channel: u64, message: u64, text: &str) -> SendResult {
        let digest = Sha256::digest(message.to_string());
        let mut nonce = String::with_capacity(26);
        for byte in &digest[..13] {
            write!(nonce, "{byte:02x}").expect("writing to String cannot fail");
        }
        let request = self
            .client
            .post(format!("{}/channels/{channel}/messages", self.api))
            .json(&json!({
                "content": text,
                "message_reference": {
                    "message_id": message.to_string(),
                    "channel_id": channel.to_string(),
                    "fail_if_not_exists": true,
                },
                "allowed_mentions": {"parse": [], "replied_user": false},
                "nonce": &nonce[..25],
                "enforce_nonce": true,
            }));
        Self::deliver(request, false).await
    }

    async fn deliver(request: reqwest::RequestBuilder, reaction: bool) -> SendResult {
        use SendResult::*;
        let Ok(response) = request.send().await else {
            return Unknown;
        };
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => RateLimited(retry_after(response).await),
            StatusCode::REQUEST_TIMEOUT => Unknown,
            status if status.is_client_error() => Failed,
            StatusCode::NO_CONTENT if reaction => Reacted,
            _ if reaction => Unknown,
            status if status.is_success() => response
                .json::<Value>()
                .await
                .ok()
                .and_then(|data| snowflake(&data["id"]))
                .map_or(Unknown, Replied),
            _ => Unknown,
        }
    }
}

async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    let status = response.status();
    ensure!(
        status.is_success(),
        "Discord GET returned {}",
        status.as_u16()
    );
    response.json().await.map_err(|err| {
        if err.is_timeout() || err.is_body() {
            anyhow::Error::msg(TemporaryGetFailure)
        } else {
            anyhow!("invalid Discord response")
        }
    })
}

fn thread_parent(data: &Value, channel: u64, guild: u64) -> Option<u64> {
    if snowflake(&data["id"]) != Some(channel)
        || snowflake(&data["guild_id"]) != Some(guild)
        || !matches!(data["type"].as_u64(), Some(10..=12))
        || data["thread_metadata"]["archived"] != false
    {
        return None;
    }
    snowflake(&data["parent_id"])
}

fn snowflake(value: &Value) -> Option<u64> {
    match value {
        Value::String(s) if !s.starts_with(['0', '+']) => s.parse().ok(),
        _ => value.as_u64().filter(|&id| id > 0),
    }
}

async fn retry_after(response: Response) -> Duration {
    let duration = |seconds| {
        Duration::try_from_secs_f64(seconds)
            .ok()
            .filter(|d| !d.is_zero())
    };
    if let Some(delay) = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|h| h.to_str().ok()?.parse().ok())
        .and_then(duration)
    {
        return delay;
    }
    response
        .json::<Value>()
        .await
        .ok()
        .and_then(|data| data["retry_after"].as_f64())
        .and_then(duration)
        .unwrap_or(Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use super::{SendResult::*, *};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    fn mock(responses: Vec<(u16, &str, String)>) -> (Discord, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut discord = Discord::new("test-token").unwrap();
        discord.api = format!("http://{}", listener.local_addr().unwrap());
        let responses: Vec<_> = responses.into_iter().map(|(status, headers, body)| {
            format!("HTTP/1.1 {status} Test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        }).collect();
        let requests = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                }
                let len = request
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |s| s.parse().unwrap());
                reader.take(len).read_to_string(&mut request).unwrap();
                requests.push(request);
                stream.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        (discord, requests)
    }

    #[tokio::test]
    async fn reaction_put_is_encoded_deduplicated_and_independent_from_reply() {
        use crate::protocol::handle;
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, requests) = mock(vec![
            (429, "Retry-After: 0.05\r\n", "".into()),
            (204, "", "".into()),
            (403, "", "".into()),
            (503, "", "".into()),
            (200, "", r#"{"id":"77"}"#.into()),
        ]);
        api.record(&mut db, &serde_json::from_value(message("10")).unwrap())
            .await
            .unwrap();
        let item = db.read(1, 50, 1).unwrap().remove(0);
        let request = |emoji: &str| {
            json!({"op":"react","item":10,"channel_id":7,
            "reply_nonce":item.reply_nonce,"emoji":emoji})
        };
        for (emoji, expected) in [("👍", "reacted"), ("👋", "failed"), ("❤️", "unknown")] {
            assert_eq!(handle(&mut db, request(emoji), 50, 2)["status"], "outbox");
            if let Some(deadline) = api.flush(&mut db).await.unwrap() {
                assert_eq!(emoji, "👍");
                tokio::time::sleep_until(deadline).await;
                assert_eq!(api.flush(&mut db).await.unwrap(), None);
            }
            assert_eq!(handle(&mut db, request(emoji), 50, 3)["status"], expected);
            assert_eq!(api.flush(&mut db).await.unwrap(), None);
        }
        let reply = json!({"op":"submit","replies":[{"item":10,"channel_id":7,
            "reply_nonce":item.reply_nonce,"text":"ok"}]});
        assert_eq!(handle(&mut db, reply, 50, 4), json!({"accepted":[10]}));
        assert_eq!(api.flush(&mut db).await.unwrap(), None);
        let sent = requests.join().unwrap();
        for (request, code) in sent.iter().zip([
            "%F0%9F%91%8D",
            "%F0%9F%91%8D",
            "%F0%9F%91%8B",
            "%E2%9D%A4%EF%B8%8F",
        ]) {
            assert!(request.starts_with(&format!(
                "PUT /channels/7/messages/10/reactions/{code}/@me HTTP/"
            )));
            assert!(!request.contains(&item.reply_nonce));
        }
        assert!(sent[4].starts_with("POST /channels/7/messages HTTP/"));
        assert_eq!(db.status(10).unwrap().as_deref(), Some("replied"));
    }

    #[tokio::test]
    async fn ops_notices_only_reach_a_verified_text_channel_and_respect_the_switch() {
        use crate::health::Notice;
        let dir = tempfile::tempdir().unwrap();
        let switch = dir.path().join("send_disabled");
        let ok = r#"{"id":"7","guild_id":"2","type":0}"#;
        let (api, requests) = mock(vec![
            (200, "", r#"{"id":"7","guild_id":"3","type":0}"#.into()),
            (200, "", r#"{"id":"7","guild_id":"2","type":11}"#.into()),
            (200, "", ok.into()),
            (403, "", "".into()),
            (200, "", ok.into()),
            (200, "", r#"{"id":"123"}"#.into()),
            (200, "", ok.into()),
            (503, "", "".into()),
        ]);
        let send = || api.notify(2, 7, &switch, Notice::ClientOffline);
        std::fs::write(&switch, "").unwrap();
        assert_eq!(send().await, None);
        std::fs::remove_file(&switch).unwrap();
        for _ in 0..3 {
            assert_eq!(send().await, Some(Failed));
        }
        assert_eq!(send().await, Some(Replied(123)));
        assert_eq!(send().await, Some(Unknown));
        let sent = requests.join().unwrap();
        assert_eq!(sent.iter().filter(|r| r.starts_with("POST ")).count(), 3);
        let (header, body) = sent[5].split_once("\r\n\r\n").unwrap();
        assert!(header.starts_with("POST /channels/7/messages HTTP/"));
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({"content":"Muse Bridge: client_offline","allowed_mentions":{"parse":[]}})
        );
    }

    #[tokio::test]
    async fn ops_worker_retries_rate_limit_then_moves_past_unknown_without_reposting() {
        use crate::health::{Notice, deliver};
        let dir = tempfile::tempdir().unwrap();
        let channel = (200, "", r#"{"id":"7","guild_id":"2","type":0}"#.to_string());
        let (api, requests) = mock(vec![
            channel.clone(),
            (429, "Retry-After: 0.01\r\n", "".into()),
            channel.clone(),
            (200, "", r#"{"id":"123"}"#.into()),
            channel.clone(),
            (503, "", "".into()),
            channel,
            (200, "", r#"{"id":"124"}"#.into()),
        ]);
        let (tx, rx) = tokio::sync::mpsc::channel(3);
        for event in [
            Notice::ClientOffline,
            Notice::ClientConnected,
            Notice::ProcessingStalled,
        ] {
            tx.try_send(event).unwrap();
        }
        drop(tx);
        tokio::time::timeout(
            Duration::from_secs(3),
            deliver(api, 2, 7, dir.path().join("send_disabled"), rx),
        )
        .await
        .unwrap();
        let sent = requests.join().unwrap();
        for (post, event) in sent.iter().skip(1).step_by(2).zip([
            "client_offline",
            "client_offline",
            "client_connected",
            "processing_stalled",
        ]) {
            assert!(post.contains(event));
        }
    }

    #[tokio::test]
    async fn replies_to_original_with_stable_nonce_and_no_mentions() {
        let (discord, requests) = mock(vec![(200, "", r#"{"id":"123"}"#.into())]);
        assert_eq!(discord.send(7, 101, "@everyone").await, Replied(123));
        let requests = requests.join().unwrap();
        let (head, body) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /channels/7/messages HTTP/"));
        assert!(head.contains("authorization: Bot test-token"));
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({
                "content": "@everyone",
                "message_reference": {"channel_id": "7", "message_id": "101", "fail_if_not_exists": true},
                "allowed_mentions": {"parse": [], "replied_user": false},
                "nonce": "16dc368a89b428b2485484313",
                "enforce_nonce": true
            })
        );
    }

    #[tokio::test]
    async fn only_known_rejections_are_safe_to_classify_as_failures() {
        for (status, headers, body, expected) in [
            (400, "", "", Failed),
            (403, "", "", Failed),
            (408, "", "", Unknown),
            (503, "", "", Unknown),
            (200, "", "invalid", Unknown),
            (200, "", r#"{"id":"0"}"#, Unknown),
            (
                429,
                "Retry-After: 3\r\n",
                "",
                RateLimited(Duration::from_secs(3)),
            ),
            (
                429,
                "",
                r#"{"retry_after":0.25}"#,
                RateLimited(Duration::from_millis(250)),
            ),
        ] {
            let (discord, _) = mock(vec![(status, headers, body.into())]);
            assert_eq!(discord.send(7, 101, "test").await, expected);
        }
    }

    #[tokio::test]
    async fn redirect_is_not_followed_and_post_is_not_repeated() {
        let (mut discord, requests) = mock(vec![
            (307, "Location: /other\r\n", String::new()),
            (200, "", r#"{"id":"7","guild_id":"2"}"#.into()),
        ]);
        assert_eq!(discord.send(7, 101, "test").await, Unknown);
        discord.verify_channel(2, 7).await.unwrap();
        assert!(requests.join().unwrap()[1].starts_with("GET /channels/7 HTTP/"));
    }

    #[tokio::test]
    async fn refuses_to_use_another_bot_for_history() {
        let (discord, requests) = mock(vec![
            (200, "", r#"{"id":"8","bot":true}"#.into()),
            (200, "", r#"{"id":"7","bot":true}"#.into()),
        ]);
        assert!(discord.verify_bot(7).await.is_err());
        discord.verify_bot(7).await.unwrap();
        assert!(requests.join().unwrap()[0].starts_with("GET /users/@me "));
    }

    #[tokio::test]
    async fn verifies_channel_and_guild_and_redacts_bad_responses() {
        for body in [
            r#"{"id":"8","guild_id":"2"}"#,
            r#"{"id":"7","guild_id":"3"}"#,
            r#"{"id":"7"}"#,
            r#"{"id":"private","guild_id":"2"}"#,
        ] {
            let (mut discord, _) = mock(vec![(200, "", body.into())]);
            let error = discord.verify_channel(2, 7).await.unwrap_err();
            assert!(!format!("{error:?}").contains("private"));
        }
    }

    #[tokio::test]
    async fn author_retries_rate_limit_and_only_treats_404_as_missing() {
        let (discord, requests) = mock(vec![
            (429, "Retry-After: 0.01\r\n", String::new()),
            (200, "", r#"{"author":{"id":"8"}}"#.into()),
            (404, "", String::new()),
            (403, "", "private".into()),
        ]);
        let start = std::time::Instant::now();
        assert_eq!(discord.author(7, 101).await.unwrap(), Some(8));
        assert!(start.elapsed() >= Duration::from_millis(10));
        assert_eq!(discord.author(7, 101).await.unwrap(), None);
        let error = discord.author(7, 101).await.unwrap_err();
        assert!(!format!("{error:?}").contains("private"));
        for request in requests.join().unwrap() {
            assert!(request.starts_with("GET /channels/7/messages/101 HTTP/"));
        }
    }

    fn message(id: &str) -> Value {
        json!({
            "id": id, "channel_id": "7", "type": 0, "content": "",
            "author": {"id":"8", "username":"test", "discriminator":"0"},
            "timestamp": "2020-01-01T00:00:00.000000+00:00",
            "attachments": [], "embeds": [], "mention_roles": [], "mentions": [],
            "mention_everyone": false, "pinned": false, "tts": false
        })
    }

    #[tokio::test]
    async fn history_seeds_from_latest_then_reads_one_page_in_ascending_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(&dir);
        let (discord, requests) = mock(vec![
            (200, "", json!([message("9")]).to_string()),
            (200, "", json!([message("11"), message("10")]).to_string()),
        ]);
        assert_eq!(discord.history(&db, 7, None).await.unwrap()[0].id.get(), 9);
        let page = discord.history(&db, 7, Some(9)).await.unwrap();
        assert_eq!(
            page.iter().map(|m| m.id.get()).collect::<Vec<_>>(),
            [10, 11]
        );
        let requests = requests.join().unwrap();
        assert!(requests[0].starts_with("GET /channels/7/messages?limit=1 HTTP/"));
        assert!(requests[1].starts_with("GET /channels/7/messages?after=9&limit=100 HTTP/"));
    }

    fn database(dir: &tempfile::TempDir) -> Store {
        let seat = crate::store::Seat {
            guild_id: 2,
            bot_user_id: 5,
            channel_ids: vec![7],
            humans: vec![8],
            proxies: vec![9],
            bot_loop_cap: 3,
        };
        Store::open(dir.path().join("state.db"), seat).unwrap()
    }

    #[tokio::test]
    async fn human_mention_starts_public_private_and_forum_threads_with_first_message() {
        use crate::protocol::handle;
        for (parent_kind, kind) in [(0, 11), (0, 12), (15, 11)] {
            let dir = tempfile::tempdir().unwrap();
            let mut db = database(&dir);
            let parent = json!({"id":"7","guild_id":"2","type":parent_kind});
            let thread = json!({"id":"17","guild_id":"2","parent_id":"7","type":kind,
                "thread_metadata":{"archived":false}});
            let (mut api, requests) = mock(vec![
                (200, "", parent.to_string()),
                (200, "", thread.to_string()),
                (200, "", thread.to_string()),
                (200, "", r#"{"id":"90"}"#.into()),
                (200, "", thread.to_string()),
                (204, "", String::new()),
            ]);
            api.verify_channel(2, 7).await.unwrap();
            let mention = thread_message("20", true);
            assert!(
                !api.record(&mut db, &thread_message("19", false))
                    .await
                    .unwrap()
            );
            assert!(api.record(&mut db, &mention).await.unwrap());
            assert!(!api.record(&mut db, &mention).await.unwrap());
            assert!(
                !api.record(&mut db, &thread_message("19", false))
                    .await
                    .unwrap()
            );
            assert_eq!(db.status(19).unwrap(), None);
            assert!(
                api.record(&mut db, &thread_message("21", false))
                    .await
                    .unwrap()
            );
            let items = handle(&mut db, json!({"op":"read"}), 60000, 1);
            assert_eq!(items["items"].as_array().unwrap().len(), 2);
            let first = &items["items"][0];
            assert_eq!(first["item"], 20);
            assert_eq!(first["channel_id"], 17);
            let nonce = &first["reply_nonce"];
            for (channel, accepted) in [(7, false), (17, true)] {
                let react = handle(
                    &mut db,
                    json!({"op":"react","item":20,"channel_id":channel,
                    "reply_nonce":nonce,"emoji":"👍"}),
                    60000,
                    2,
                );
                assert_eq!(react["status"] == "outbox", accepted);
                let reply = handle(
                    &mut db,
                    json!({"op":"submit","replies":[{"item":20,
                    "channel_id":channel,"reply_nonce":nonce,"text":"ok"}]}),
                    60000,
                    3,
                );
                assert_eq!(reply["accepted"] == json!([20]), accepted);
            }
            api.flush(&mut db).await.unwrap();
            let requests = requests.join().unwrap();
            assert!(requests[3].starts_with("POST /channels/17/messages "));
            assert!(requests[5].starts_with("PUT /channels/17/messages/20/reactions/"));
        }
    }

    fn thread_message(id: &str, mention: bool) -> Message {
        let mut m = message(id);
        m["guild_id"] = json!("2");
        m["channel_id"] = json!("17");
        if mention {
            m["mentions"] = json!([{"id":"5","username":"bot","discriminator":"0","bot":true,"public_flags":0}]);
        }
        serde_json::from_value(m).unwrap()
    }

    fn active_threads(kind: u8) -> String {
        let mut thread = json!({"guild_id":"2", "parent_id":"7", "type":11,
            "thread_metadata":{"archived":false}});
        let mut threads = Vec::new();
        for (id, guild, parent, kind) in [
            ("14", "3", "7", 11),
            ("15", "2", "8", 11),
            ("16", "2", "7", 0),
            ("17", "2", "7", kind),
        ] {
            thread["id"] = json!(id);
            thread["guild_id"] = json!(guild);
            thread["parent_id"] = json!(parent);
            thread["type"] = json!(kind);
            threads.push(thread.clone());
        }
        json!({"threads":threads}).to_string()
    }

    fn no_threads() -> (u16, &'static str, String) {
        (200, "", r#"{"threads":[]}"#.into())
    }

    #[tokio::test]
    async fn discovery_merges_first_mention_and_followups_without_storing_earlier_posts() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let mut first = thread_message("21", true);
        first.guild_id = None; // REST history may omit it.
        let mut unregistered = thread_message("18", true);
        unregistered.author.id = twilight_model::id::Id::new(42);
        let mut webhook = thread_message("19", true);
        webhook.webhook_id = Some(twilight_model::id::Id::new(42));
        let (api, requests) = mock(vec![
            (200, "", active_threads(12)),
            (200, "", json!([message("22")]).to_string()),
            (
                200,
                "",
                json!([
                    thread_message("23", false),
                    first,
                    thread_message("20", false),
                    webhook,
                    unregistered
                ])
                .to_string(),
            ),
        ]);
        api.repair_all(&mut db).await.unwrap();
        for id in 18..=20 {
            assert_eq!(db.status(id).unwrap(), None);
        }
        assert_eq!(db.thread(17).unwrap(), Some((7, 21, false)));
        assert_eq!(db.cursor(17).unwrap(), Some(23));
        assert!(
            !api.record(&mut db, &thread_message("21", true))
                .await
                .unwrap()
        );
        let items = db.read(1, 100, 16).unwrap();
        assert_eq!(
            items.iter().map(|i| i.message.id).collect::<Vec<_>>(),
            [21, 22, 23]
        );
        let calls = requests.join().unwrap();
        assert!(calls[0].starts_with("GET /guilds/2/threads/active "));
        assert!(calls[2].starts_with("GET /channels/17/messages?after="));
    }

    #[tokio::test]
    async fn discovery_pages_survive_restart_before_forum_invitation() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let page: Vec<_> = (17..117)
            .map(|i| thread_message(&i.to_string(), false))
            .collect();
        let (mut api, requests) = mock(vec![
            (200, "", active_threads(11)),
            (200, "", json!(page).to_string()),
            (503, "", "".into()),
            (200, "", active_threads(11)),
            (200, "", json!([thread_message("117", true)]).to_string()),
        ]);
        api.forums.insert(7);
        assert!(api.synchronize(&mut db).await.unwrap().is_some());
        assert!(db.thread(17).unwrap().is_none());
        drop(db);
        let mut db = database(&dir);
        assert!(api.synchronize(&mut db).await.unwrap().is_none());
        assert_eq!(db.status(116).unwrap(), None);
        assert_eq!(db.thread(17).unwrap(), Some((7, 117, false)));
        let calls = requests.join().unwrap();
        assert!(calls[2].contains("after=116&"));
        assert_eq!(calls[2], calls[4]);
    }

    #[tokio::test]
    async fn unsubscribe_blocks_old_invitations_but_allows_a_new_one_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let path = dir.path().join("state.db");
        let metadata = json!({"id":"17","guild_id":"2","parent_id":"7","type":11,
            "thread_metadata":{"archived":false}})
        .to_string();
        let (mut api, requests) = mock(vec![
            (200, "", metadata.clone()),
            (200, "", metadata),
            (200, "", active_threads(11)),
            (
                200,
                "",
                json!([thread_message("8000000000000000000", true)]).to_string(),
            ),
        ]);
        api.forums.insert(7);
        api.record(&mut db, &thread_message("20", true))
            .await
            .unwrap();
        let item = db.read(1, 50, 1).unwrap().remove(0);
        db.submit(&[crate::store::Reply {
            item: 20,
            channel_id: 17,
            reply_nonce: item.reply_nonce,
            text: String::new(),
            silent: true,
        }])
        .unwrap();
        let seat = db.seat().clone();
        drop(db);
        Store::unsubscribe(&path, &seat, 17).unwrap();
        let mut db = database(&dir);
        assert!(
            !api.record(&mut db, &thread_message("21", true))
                .await
                .unwrap()
        );
        api.repair_all(&mut db).await.unwrap();
        assert_eq!(
            db.thread(17).unwrap(),
            Some((7, 8_000_000_000_000_000_000, false))
        );
        assert_eq!(db.status(20).unwrap().as_deref(), Some("silent"));
        let calls = requests.join().unwrap();
        assert!(!calls[3].contains("after=0&"));
    }

    #[tokio::test]
    async fn discovery_starts_at_upgrade_and_resets_only_the_readded_parent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mut seat = database(&dir).seat().clone();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("DROP TABLE thread_discovery")
            .unwrap();
        let (mut api, _) = mock(vec![]);
        api.forums.extend([7, 8]);
        seat.channel_ids.push(8);
        let mut db = Store::open_seeded(&path, seat.clone(), false, &api)
            .await
            .unwrap();
        let first = db.discovery_after(7, 17).unwrap();
        assert!(first > 0);
        db.checkpoint_thread(7, 17, first + 1).unwrap();
        db.checkpoint_thread(8, 18, first + 2).unwrap();
        drop(db);
        seat.channel_ids = vec![8];
        let db = Store::open_seeded(&path, seat.clone(), false, &api)
            .await
            .unwrap();
        assert_eq!(db.discovery_after(7, 17).unwrap(), 0);
        assert_eq!(db.discovery_after(8, 18).unwrap(), first + 2);
        drop(db);
        seat.channel_ids.push(7);
        let mut db = Store::open_seeded(&path, seat, false, &api).await.unwrap();
        let boundary = db.discovery_after(7, 17).unwrap();
        assert!(boundary >= first);
        assert!(
            !api.record_from(
                &mut db,
                &thread_message(&boundary.to_string(), true),
                Some(7)
            )
            .await
            .unwrap()
        );
        assert!(
            api.record_from(
                &mut db,
                &thread_message(&(boundary + 1).to_string(), true),
                Some(7)
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn discovery_defers_inaccessible_forum_until_reopen_and_reads_starter_once() {
        use twilight_model::gateway::payload::incoming::ThreadUpdate;
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let mut starter = thread_message("17", true);
        starter.guild_id = None;
        let (mut api, requests) = mock(vec![
            (200, "", active_threads(11)),
            (403, "", "".into()),
            (200, "", json!([starter]).to_string()),
        ]);
        api.forums.insert(7);
        api.repair_all(&mut db).await.unwrap();
        let update = |archived| {
            Event::ThreadUpdate(Box::new(ThreadUpdate(
                serde_json::from_value(json!({"id":"17","guild_id":"2","parent_id":"7","type":11,
            "thread_metadata":{"archived":archived,"auto_archive_duration":60,
            "archive_timestamp":"2026-01-01T00:00:00.000000+00:00"}}))
                .unwrap(),
            )))
        };
        api.gateway_event(&mut db, &update(true)).await.unwrap();
        assert!(db.thread(17).unwrap().is_none());
        api.gateway_event(&mut db, &update(false)).await.unwrap();
        assert_eq!(db.thread(17).unwrap(), Some((7, 17, false)));
        assert!(
            !api.record(&mut db, &thread_message("17", true))
                .await
                .unwrap()
        );
        assert_eq!(db.read(0, 1, 16).unwrap().len(), 1);
        let calls = requests.join().unwrap();
        assert_eq!(calls[1], calls[2]);
    }

    #[tokio::test]
    async fn thread_system_messages_do_not_wake_or_subscribe() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, _) = mock(vec![]);
        for (id, channel, kind) in [
            ("19", 7, MessageType::ThreadCreated),
            ("20", 17, MessageType::ThreadStarterMessage),
        ] {
            let mut m = thread_message(id, true);
            m.kind = kind;
            m.channel_id = twilight_model::id::Id::new(channel);
            assert!(!api.record(&mut db, &m).await.unwrap());
            assert_eq!(db.status(m.id.get()).unwrap(), None);
        }
    }

    #[tokio::test]
    async fn thread_invitation_requires_allowed_parent_guild_and_registered_human() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, _) = mock(vec![(503, "", String::new())]);
        let mut proxy = thread_message("21", true);
        proxy.author.bot = true;
        proxy.author.id = twilight_model::id::Id::new(9);
        assert!(!api.record(&mut db, &proxy).await.unwrap());
        proxy.author.bot = false;
        assert!(!api.record(&mut db, &proxy).await.unwrap());
        for (id, guild, parent, kind) in [
            ("18", "2", "7", 11),
            ("17", "1", "7", 11),
            ("17", "2", "8", 12),
            ("17", "2", "7", 0),
        ] {
            let metadata = json!({"id":id,"guild_id":guild,"parent_id":parent,"type":kind,
                "thread_metadata":{"archived":false}});
            let (api, _) = mock(vec![(200, "", metadata.to_string())]);
            assert!(
                !api.record(&mut db, &thread_message("21", true))
                    .await
                    .unwrap()
            );
            assert_eq!(db.status(21).unwrap(), None);
        }
        assert!(
            api.record(&mut db, &thread_message("21", true))
                .await
                .is_err()
        );
        assert_eq!(db.status(21).unwrap(), None);
    }

    #[tokio::test]
    async fn archived_or_inaccessible_thread_never_auto_reopens_and_does_not_block_other_sends() {
        use crate::store::Reply;
        for (code, body) in [
            (
                200,
                r#"{"id":"17","guild_id":"2","parent_id":"7","type":12,"thread_metadata":{"archived":true}}"#,
            ),
            (403, ""),
            (404, ""),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut db = database(&dir);
            let active = r#"{"id":"17","guild_id":"2","parent_id":"7","type":12,"thread_metadata":{"archived":false}}"#;
            let (api, requests) = mock(vec![
                (200, "", active.into()),
                (code, "", body.into()),
                (200, "", r#"{"id":"45"}"#.into()),
            ]);
            assert!(
                api.record(&mut db, &thread_message("20", true))
                    .await
                    .unwrap()
            );
            assert!(
                api.record(&mut db, &serde_json::from_value(message("21")).unwrap())
                    .await
                    .unwrap()
            );
            for item in db.read(1, 50, 16).unwrap() {
                db.submit(&[Reply {
                    item: item.message.id,
                    channel_id: item.message.channel_id,
                    reply_nonce: item.reply_nonce,
                    text: "ok".into(),
                    silent: false,
                }])
                .unwrap();
            }
            assert!(api.flush(&mut db).await.unwrap().is_some());
            assert_eq!(db.status(20).unwrap().as_deref(), Some("outbox"));
            assert_eq!(db.status(21).unwrap().as_deref(), Some("replied"));
            assert!(requests.join().unwrap()[2].starts_with("POST /channels/7/messages "));
            std::fs::write(dir.path().join("send_disabled"), "").unwrap();
            assert!(api.flush(&mut db).await.unwrap().is_none());
            assert_eq!(db.status(20).unwrap().as_deref(), Some("blocked"));
        }
    }

    #[tokio::test]
    async fn forum_create_recovers_starter_once_and_resumes_after_archive_or_lost_access() {
        use twilight_model::gateway::payload::incoming::{
            MessageCreate, ThreadCreate, ThreadUpdate,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let metadata = |archived| {
            json!({"id":"17","guild_id":"2","parent_id":"7","type":11,
            "newly_created":true, "thread_metadata":{"archived":archived,"auto_archive_duration":60,
            "archive_timestamp":"2026-01-01T00:00:00.000000+00:00"}})
        };
        let mut starter = thread_message("17", true);
        starter.guild_id = None;
        let active = metadata(false).to_string();
        let (mut api, requests) = mock(vec![
            (
                200,
                "",
                json!({"id":"7","guild_id":"2","type":15}).to_string(),
            ),
            (200, "", json!(starter).to_string()),
            (200, "", active.clone()),
            no_threads(),
            (200, "", active.clone()),
            (403, "", String::new()),
            no_threads(),
            (200, "", active),
            (200, "", json!([thread_message("18", false)]).to_string()),
        ]);
        api.verify_channel(2, 7).await.unwrap();
        let create = Event::ThreadCreate(Box::new(ThreadCreate(
            serde_json::from_value(metadata(false)).unwrap(),
        )));
        let update = |archived| {
            Event::ThreadUpdate(Box::new(ThreadUpdate(
                serde_json::from_value(metadata(archived)).unwrap(),
            )))
        };
        let message = |id, mention| {
            Event::MessageCreate(Box::new(MessageCreate {
                channel_type: None,
                message: thread_message(id, mention),
            }))
        };
        assert!(!api.gateway_event(&mut db, &create).await.unwrap());
        assert_eq!(db.status(17).unwrap().as_deref(), Some("open"));
        api.gateway_event(&mut db, &message("17", true))
            .await
            .unwrap();
        api.gateway_event(&mut db, &update(true)).await.unwrap();
        api.gateway_event(&mut db, &message("18", false))
            .await
            .unwrap();
        assert_eq!(db.status(18).unwrap(), None);
        assert!(api.gateway_event(&mut db, &update(false)).await.unwrap());
        api.repair_all(&mut db).await.unwrap();
        assert_eq!(db.thread(17).unwrap(), Some((7, 17, true)));
        assert_eq!(db.cursor(17).unwrap(), Some(17));
        api.repair_all(&mut db).await.unwrap();
        assert_eq!(db.read(1, 50, 16).unwrap().len(), 2);
        let calls = requests.join().unwrap();
        assert!(calls[1].starts_with("GET /channels/17/messages/17 "));
        assert_eq!(calls[5], calls[8]);
    }

    #[tokio::test]
    async fn thread_preflight_failure_preserves_outbox_across_restart_and_honors_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, _) = mock(vec![
            (200,"",r#"{"id":"17","guild_id":"2","parent_id":"7","type":11,"thread_metadata":{"archived":false}}"#.into()),
            (503,"",String::new()),
        ]);
        api.record(&mut db, &thread_message("20", true))
            .await
            .unwrap();
        let item = db.read(1, 50, 1).unwrap().remove(0);
        db.submit(&[crate::store::Reply {
            item: 20,
            channel_id: 17,
            reply_nonce: item.reply_nonce,
            silent: false,
            text: "ok".into(),
        }])
        .unwrap();
        assert!(api.flush(&mut db).await.unwrap().is_some());
        drop(db);
        let mut db = database(&dir);
        assert_eq!(db.status(20).unwrap().as_deref(), Some("outbox"));
        std::fs::write(dir.path().join("send_disabled"), "").unwrap();
        api.flush(&mut db).await.unwrap();
        assert_eq!(db.status(20).unwrap().as_deref(), Some("blocked"));
    }

    #[tokio::test]
    async fn subscribed_forum_repairs_from_mention_and_guards_parent_removal() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let parent = json!({"id":"7","guild_id":"2","type":15});
        let thread = json!({"id":"17","guild_id":"2","parent_id":"7","type":11,
            "thread_metadata":{"archived":false}});
        let (mut api, requests) = mock(vec![
            (200, "", parent.to_string()),
            (200, "", thread.to_string()),
            no_threads(),
            (200, "", thread.to_string()),
            (200, "", json!([thread_message("21", false)]).to_string()),
        ]);
        api.verify_channel(2, 7).await.unwrap();
        api.seed(&mut db).await.unwrap();
        assert!(
            api.record(&mut db, &thread_message("20", true))
                .await
                .unwrap()
        );
        let mut changed = db.seat().clone();
        changed.channel_ids.push(8);
        drop(db);
        let path = dir.path().join("state.db");
        let db = Store::open(&path, changed.clone()).unwrap();
        drop(db);
        changed.channel_ids = vec![8];
        assert!(Store::open(&path, changed.clone()).is_err());
        let mut db = database(&dir);
        api.repair_all(&mut db).await.unwrap();
        assert!(requests.join().unwrap()[4].contains("/channels/17/messages?after=20&"));
        let items = db.read(1, 50, 16).unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            db.submit(&[crate::store::Reply {
                item: item.message.id,
                channel_id: 17,
                reply_nonce: item.reply_nonce,
                silent: true,
                text: String::new(),
            }])
            .unwrap();
        }
        drop(db);
        drop(Store::open(&path, changed).unwrap());
        let mut db = database(&dir);
        assert!(
            !api.record(&mut db, &thread_message("22", false))
                .await
                .unwrap()
        );
        assert_eq!(db.status(20).unwrap().as_deref(), Some("silent"));
    }

    #[tokio::test]
    async fn policy_change_does_not_reseed_the_history_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let mut seat = db.seat().clone();
        drop(db);
        seat.proxies.push(42);
        seat.bot_loop_cap = 2_147_483_647;
        let mut db = Store::open(dir.path().join("state.db"), seat).unwrap();
        let (api, requests) = mock(vec![
            no_threads(),
            (200, "", json!([message("11")]).to_string()),
        ]);
        api.seed(&mut db).await.unwrap();
        api.repair_all(&mut db).await.unwrap();
        assert!(requests.join().unwrap()[1].contains("after=10&"));
        drop(db);
        assert_eq!(database(&dir).cursor(7).unwrap(), Some(11));
    }

    #[tokio::test]
    async fn failed_channel_swap_preserves_old_cursor_and_discards_partial_seeds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let mut changed = db.seat().clone();
        changed.channel_ids = vec![8, 9];
        drop(db);
        let (api, _) = mock(vec![(200, "", "[]".into()), (503, "", "private".into())]);
        assert!(
            Store::open_seeded(&path, changed.clone(), false, &api)
                .await
                .is_err()
        );
        let fixture = rusqlite::Connection::open(&path).unwrap();
        let channels: String = fixture
            .query_row(
                "SELECT json_extract(config,'$.channel_ids') FROM seat",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(channels, "[7]");
        drop(fixture);
        let db = database(&dir);
        assert_eq!(db.cursor(7).unwrap(), Some(10));
        drop(db);
        assert_eq!(Store::open(path, changed).unwrap().cursor(8).unwrap(), None);
    }

    #[tokio::test]
    async fn channel_changes_seed_only_added_ids_and_skip_the_removed_interval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let mut both = db.seat().clone();
        both.channel_ids = vec![8, 7, 8];
        drop(db);
        let other = |id| {
            let mut m = message(id);
            m["channel_id"] = json!("8");
            m
        };
        let (api, requests) = mock(vec![
            (200, "", json!([other("12")]).to_string()),
            no_threads(),
            (200, "", json!([message("11")]).to_string()),
            (200, "", "[]".into()),
            (200, "", json!([other("14")]).to_string()),
            no_threads(),
            (200, "", json!([message("16")]).to_string()),
            (200, "", json!([other("15")]).to_string()),
        ]);
        let mut db = Store::open_seeded(&path, both.clone(), false, &api)
            .await
            .unwrap();
        api.repair_all(&mut db).await.unwrap();
        assert_eq!(db.cursor(8).unwrap(), Some(12));
        assert_eq!(db.status(12).unwrap(), None);
        assert_eq!(db.status(11).unwrap().as_deref(), Some("open"));
        drop(db);
        let mut db = database(&dir);
        assert!(
            !api.record(&mut db, &serde_json::from_value(other("13")).unwrap())
                .await
                .unwrap()
        );
        drop(db);
        let mut db = Store::open_seeded(&path, both, false, &api).await.unwrap();
        api.repair_all(&mut db).await.unwrap();
        for id in 12..=14 {
            assert_eq!(db.status(id).unwrap(), None);
        }
        let ids: Vec<_> = db
            .read(1, 50, 16)
            .unwrap()
            .into_iter()
            .map(|i| (i.message.id, i.message.channel_id))
            .collect();
        assert_eq!(ids, [(11, 7), (15, 8), (16, 7)]);
        let requests = requests.join().unwrap();
        for (req, query) in requests.iter().zip([
            "8/messages?limit=1",
            "guilds/2/threads/active",
            "7/messages?after=10&",
            "8/messages?after=12&",
            "8/messages?limit=1",
            "guilds/2/threads/active",
            "7/messages?after=11&",
            "8/messages?after=14&",
        ]) {
            assert!(req.contains(query));
        }
    }

    #[tokio::test]
    async fn seeding_preserves_existing_history_until_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let (api, _) = mock(vec![(200, "", json!([message("11")]).to_string())]);
        api.seed(&mut db).await.unwrap();
        assert_eq!(db.cursor(7).unwrap(), Some(10));
        assert_eq!(db.status(11).unwrap(), None);
    }

    #[tokio::test]
    async fn gap_repair_merges_channels_before_applying_the_loop_cap() {
        use crate::store::{Dispatch, Reply, Seat};
        let dir = tempfile::tempdir().unwrap();
        let seat = Seat {
            guild_id: 2,
            bot_user_id: 5,
            channel_ids: vec![7, 8],
            humans: vec![8],
            proxies: vec![9],
            bot_loop_cap: 1,
        };
        let mut db = Store::open(dir.path().join("state.db"), seat).unwrap();
        let mut proxy = message("20");
        proxy["author"]["id"] = json!("9");
        proxy["author"]["bot"] = json!(true);
        proxy["type"] = json!(19);
        proxy["message_reference"] = json!({"channel_id":"7", "message_id":"15"});
        let mut human = message("21");
        human["channel_id"] = json!("8");
        let mut later = proxy.clone();
        later["id"] = json!("22");
        let (api, _) = mock(vec![
            (200, "", r#"{"author":{"id":"5"}}"#.into()),
            no_threads(),
            (200, "", json!([later]).to_string()),
            (200, "", json!([human]).to_string()),
        ]);
        // Resolve the later reply locally, independent of REST request order.
        let mut parent = message("15");
        parent["author"]["id"] = json!("5");
        api.record(&mut db, &serde_json::from_value(proxy).unwrap())
            .await
            .unwrap();
        api.record(&mut db, &serde_json::from_value(parent).unwrap())
            .await
            .unwrap();
        let first = db.read(0, 20, 1).unwrap().remove(0);
        db.submit(&[Reply {
            item: 20,
            channel_id: 7,
            text: "ok".into(),
            silent: false,
            reply_nonce: first.reply_nonce,
        }])
        .unwrap();
        assert!(matches!(db.next_send(0).unwrap(), Dispatch::Send(_)));
        db.finish_send(20, Replied(100), 1).unwrap();
        db.checkpoint(7, 20).unwrap();
        db.checkpoint(8, 0).unwrap();
        api.repair_all(&mut db).await.unwrap();
        assert_eq!(db.status(22).unwrap().as_deref(), Some("open"));
        assert_eq!(db.head(5).unwrap(), crate::store::Head::Pending(21));
    }

    #[tokio::test]
    async fn temporary_history_outage_resumes_from_checkpoint_without_reopening_db() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        db.checkpoint(7, 10).unwrap();
        let (api, requests) = mock(vec![
            no_threads(),
            (503, "", "private".into()),
            no_threads(),
            (200, "", json!([message("11")]).to_string()),
            no_threads(),
            (403, "", "private".into()),
        ]);
        let start = tokio::time::Instant::now();
        let retry = api.synchronize(&mut db).await.unwrap().unwrap();
        assert!(retry >= start + Duration::from_secs(5));
        assert_eq!(db.cursor(7).unwrap(), Some(10));
        tokio::time::sleep_until(retry).await;
        assert_eq!(api.synchronize(&mut db).await.unwrap(), None);
        assert_eq!(db.cursor(7).unwrap(), Some(11));
        assert_eq!(db.head(0).unwrap(), crate::store::Head::Pending(11));
        let err = api.synchronize(&mut db).await.unwrap_err();
        assert!(!format!("{err:?}").contains("private"));
        let requests = requests.join().unwrap();
        assert_eq!(requests[1], requests[3]);
        assert!(requests[5].contains("after=11&"));
    }

    #[tokio::test]
    async fn repair_replays_a_failed_page_and_deduplicates_gateway_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let page: Vec<_> = (11..=110)
            .rev()
            .map(|id| message(&id.to_string()))
            .collect();
        let (api, requests) = mock(vec![
            (200, "", json!([message("10")]).to_string()),
            no_threads(),
            (503, "", String::new()),
            no_threads(),
            (200, "", json!(page).to_string()),
            (200, "", json!([message("111")]).to_string()),
            no_threads(),
            (200, "", "[]".into()),
        ]);
        api.seed(&mut db).await.unwrap();
        assert_eq!(db.status(10).unwrap(), None);
        assert!(api.repair_all(&mut db).await.is_err());
        drop(db);
        let mut db = database(&dir);
        api.repair_all(&mut db).await.unwrap();
        let duplicate = serde_json::from_value(message("111")).unwrap();
        assert!(!api.record(&mut db, &duplicate).await.unwrap());
        assert_eq!(db.head(0).unwrap(), crate::store::Head::Pending(11));
        assert_eq!(db.status(111).unwrap().as_deref(), Some("open"));
        api.repair_all(&mut db).await.unwrap();
        let requests = requests.join().unwrap();
        for (request, after) in requests[1..]
            .iter()
            .filter(|r| r.contains("/messages?"))
            .zip([10, 10, 110, 111])
        {
            assert!(request.contains(&format!("after={after}&")));
        }
    }

    #[tokio::test]
    async fn addressed_proxy_reply_resolves_an_uncached_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, requests) = mock(vec![(200, "", r#"{"author":{"id":"5"}}"#.into())]);
        let mut data = message("20");
        data["author"]["id"] = json!("9");
        data["author"]["bot"] = json!(true);
        data["type"] = json!(19);
        data["message_reference"] = json!({"channel_id":"7", "message_id":"15"});
        let received = serde_json::from_value(data).unwrap();
        assert!(api.record(&mut db, &received).await.unwrap());
        assert!(requests.join().unwrap()[0].starts_with("GET /channels/7/messages/15 "));
        assert_eq!(db.read(10, 5, 1).unwrap()[0].message.reply_author, Some(5));
    }

    #[tokio::test]
    async fn accepted_reply_is_sent_once_and_reconciled_even_if_response_is_ambiguous() {
        use crate::store::Reply;
        let dir = tempfile::tempdir().unwrap();
        let mut db = database(&dir);
        let (api, requests) = mock(vec![
            (503, "", String::new()),
            (200, "", r#"{"id":"200"}"#.into()),
        ]);
        for id in ["10", "11"] {
            let m = serde_json::from_value(message(id)).unwrap();
            api.record(&mut db, &m).await.unwrap();
        }
        let replies: Vec<_> = db
            .read(10, 100, 2)
            .unwrap()
            .into_iter()
            .map(|i| Reply {
                item: i.message.id,
                channel_id: i.message.channel_id,
                reply_nonce: i.reply_nonce,
                text: "test".into(),
                silent: false,
            })
            .collect();
        db.submit(&replies).unwrap();
        assert_eq!(api.flush(&mut db).await.unwrap(), None);
        assert_eq!(db.status(10).unwrap().as_deref(), Some("unknown"));
        assert_eq!(db.status(11).unwrap().as_deref(), Some("replied"));
        assert_eq!(requests.join().unwrap().len(), 2);
    }
}
