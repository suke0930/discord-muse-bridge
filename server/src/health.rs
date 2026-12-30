use crate::{
    discord::{Discord, SendResult},
    store::{Head, Store},
};
use serde_json::json;
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep},
};

const THRESHOLD: Duration = Duration::from_secs(180);
pub const PERIOD: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) enum Notice {
    ClientOffline,
    ClientConnected,
    ProcessingStalled,
    ProcessingResumed,
}

impl Notice {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ClientOffline => "client_offline",
            Self::ClientConnected => "client_connected",
            Self::ProcessingStalled => "processing_stalled",
            Self::ProcessingResumed => "processing_resumed",
        }
    }
}

#[derive(Default)]
struct Alarm {
    item: Option<u64>,
    since: Option<Instant>,
    alerted: bool,
}

impl Alarm {
    fn sample(&mut self, since: Option<Instant>, now: Instant) -> Option<bool> {
        let active = since.is_some_and(|t| now.duration_since(t) >= THRESHOLD);
        if active == self.alerted {
            return None;
        }
        self.alerted = active;
        Some(active)
    }

    fn head(&mut self, head: Option<Head>, now: Instant) -> Option<bool> {
        let item = match head {
            Some(Head::Pending(id)) => Some(id),
            Some(Head::Empty | Head::Leased(_)) => None,
            None => {
                // Loss of Gateway/store visibility is not evidence of recovery.
                if !self.alerted {
                    self.since = None;
                }
                return None;
            }
        };
        if self.item != item || self.since.is_none() {
            self.item = item;
            self.since = item.map(|_| now);
        }
        self.sample(self.since, now)
    }
}

type Alerts = Option<(mpsc::Sender<Notice>, PathBuf)>;

fn report(alerts: &Alerts, notice: Notice) {
    eprintln!("{}", json!({"event":notice.name()}));
    let Some((tx, switch)) = alerts else { return };
    let reason = if Store::disabled_at(switch).unwrap_or(true) {
        "disabled"
    } else if tx.try_send(notice).is_err() {
        "queue_unavailable"
    } else {
        return;
    };
    eprintln!("{}", json!({"event":notice.name(),"delivery":reason}));
}

pub(crate) async fn deliver(
    api: Discord,
    guild: u64,
    channel: u64,
    switch: PathBuf,
    mut rx: mpsc::Receiver<Notice>,
) {
    while let Some(notice) = rx.recv().await {
        for attempt in 1..=3 {
            let result = api.notify(guild, channel, &switch, notice).await;
            let (state, retry) = match result {
                Some(SendResult::Replied(_)) => ("sent", None),
                Some(SendResult::RateLimited(delay)) => ("rate_limited", Some(delay)),
                Some(SendResult::Failed) => ("failed", Some(Duration::from_secs(30))),
                None => ("disabled", None),
                _ => ("unknown", None),
            };
            eprintln!(
                "{}",
                json!({"event":notice.name(),"delivery":state,"attempt":attempt})
            );
            let Some(delay) = retry else { break };
            if attempt < 3 {
                sleep(delay).await;
            }
        }
    }
}

pub struct Health {
    queue: Alarm,
    alerts: Alerts,
}

impl Health {
    pub fn start(
        api: &Discord,
        guild: u64,
        channel: Option<u64>,
        switch: PathBuf,
    ) -> (Self, watch::Sender<Option<Instant>>) {
        let alerts = channel.map(|channel| {
            let (tx, rx) = mpsc::channel(8);
            tokio::spawn(deliver(api.clone(), guild, channel, switch.clone(), rx));
            (tx, switch)
        });
        let health = Self {
            queue: Alarm::default(),
            alerts: alerts.clone(),
        };
        let (tx, mut absent) = watch::channel(Some(Instant::now()));
        // Discord history pagination can hold the main loop while the VM is offline.
        tokio::spawn(async move {
            let mut client = Alarm::default();
            loop {
                let since = *absent.borrow_and_update();
                if let Some(active) = client.sample(since, Instant::now()) {
                    report(
                        &alerts,
                        if active {
                            Notice::ClientOffline
                        } else {
                            Notice::ClientConnected
                        },
                    );
                }
                tokio::select! {
                    changed = absent.changed() => if changed.is_err() {break},
                    _ = sleep(PERIOD) => {}
                }
            }
        });
        (health, tx)
    }

    pub fn observe(&mut self, head: Option<Head>) {
        if let Some(active) = self.queue.head(head, Instant::now()) {
            report(
                &self.alerts,
                if active {
                    Notice::ProcessingStalled
                } else {
                    Notice::ProcessingResumed
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_timers_require_180_seconds_of_the_same_condition() {
        let mut client = Alarm::default();
        let mut queue = Alarm::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        assert_eq!(client.sample(Some(start), start), None);
        assert_eq!(queue.head(Some(Head::Pending(10)), at(1)), None);
        assert_eq!(client.sample(Some(start), at(179)), None);
        assert_eq!(client.sample(Some(start), at(180)), Some(true));
        assert_eq!(queue.head(Some(Head::Pending(10)), at(180)), None);
        assert_eq!(client.sample(None, at(181)), Some(false));
        assert_eq!(queue.head(Some(Head::Pending(10)), at(181)), Some(true));
        assert_eq!(queue.head(Some(Head::Pending(10)), at(210)), None);
        assert_eq!(queue.head(None, at(220)), None);
        assert_eq!(queue.head(Some(Head::Leased(600000)), at(221)), Some(false));
        assert_eq!(queue.head(Some(Head::Leased(1)), at(820)), None);
        assert_eq!(queue.head(Some(Head::Pending(10)), at(821)), None);
        assert_eq!(queue.head(Some(Head::Pending(11)), at(1001)), None);
        assert_eq!(queue.head(None, at(1180)), None);
        assert_eq!(queue.head(Some(Head::Pending(11)), at(1181)), None);
        assert_eq!(queue.head(Some(Head::Pending(11)), at(1361)), Some(true));
        assert_eq!(queue.head(Some(Head::Empty), at(1362)), Some(false));
        assert_eq!(client.sample(Some(at(182)), at(362)), Some(true));
    }
}
