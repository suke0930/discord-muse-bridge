use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

#[derive(Default)]
pub struct Monitor {
    unknown: u64,
    missing: u64,
    outage: Option<Instant>,
    alerted: bool,
    next_rearm: Option<Instant>,
    rearm_attempts: u8,
    pub processing: bool,
}

impl Monitor {
    pub fn armed(&mut self) {
        self.next_rearm = None;
        self.rearm_attempts = 0;
    }

    pub fn sample(&mut self, status: &Value, armed: bool, now: Instant) -> Value {
        let mut changes = json!({});
        let error = match status["error"].as_str() {
            Some(code @ ("gateway_unavailable" | "disconnected" | "store_unavailable")) => {
                Some(code)
            }
            None if status["unknown_count"].is_u64()
                && matches!(
                    status["head"].as_str(),
                    Some("empty" | "pending" | "leased")
                ) =>
            {
                None
            }
            _ => Some("invalid_status"),
        };
        if let Some(error) = error {
            let since = *self.outage.get_or_insert(now);
            let grace = if error == "gateway_unavailable" {
                120
            } else {
                0
            };
            if !self.alerted && now.duration_since(since).as_secs() >= grace {
                changes["unavailable"] = json!(error);
                self.alerted = true;
            }
        } else {
            self.outage = None;
            if self.alerted {
                changes["recovered"] = json!(true);
                self.alerted = false;
            }
        }
        // Missing counts during a disconnect must not clear an existing alert.
        if let Some(unknown) = status["unknown_count"].as_u64() {
            let missing = status["observe_missing"].as_u64().unwrap_or(0);
            for (key, old, new) in [
                ("unknown_count", &mut self.unknown, unknown),
                ("observe_missing", &mut self.missing, missing),
            ] {
                if *old != new {
                    changes[key] = json!(new);
                    *old = new;
                }
            }
        }
        let minute = Duration::from_secs(60);
        if matches!(status["head"].as_str(), Some("empty" | "pending")) {
            self.processing = false;
        }
        if armed || status["head"] == "leased" {
            self.armed();
        } else if now >= *self.next_rearm.get_or_insert(now + minute) {
            changes["rearm_wait"] = json!(true);
            self.rearm_attempts = (self.rearm_attempts + 1).min(3);
            self.next_rearm = Some(
                now + if self.rearm_attempts < 3 {
                    minute
                } else {
                    minute * 30
                },
            );
        }
        json!({"wake":changes != json!({}),"changes":changes,"waiting":armed,
            "processing":self.processing && status["head"] == "leased",
            "rearm_attempts":self.rearm_attempts})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_responses_never_recover_or_echo_untrusted_error_text() {
        let mut monitor = Monitor::default();
        let now = Instant::now();
        let report = monitor.sample(&json!({"error":"private"}), true, now);
        assert_eq!(report["changes"], json!({"unavailable":"invalid_status"}));
        assert_eq!(monitor.sample(&json!({}), true, now)["wake"], false);
    }

    #[test]
    fn monitor_debounces_gateway_outages_and_rearms_only_after_two_samples() {
        let mut monitor = Monitor::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let offline = json!({"error":"gateway_unavailable"});
        let online = json!({"head":"empty","unknown_count":0});
        assert_eq!(monitor.sample(&offline, true, start)["wake"], false);
        assert_eq!(monitor.sample(&offline, true, at(119))["wake"], false);
        assert_eq!(
            monitor.sample(&offline, true, at(120))["changes"]["unavailable"],
            "gateway_unavailable"
        );
        assert_eq!(monitor.sample(&offline, true, at(180))["wake"], false);
        assert_eq!(
            monitor.sample(&online, false, at(240))["changes"],
            json!({"recovered":true})
        );
        monitor.armed();
        assert_eq!(monitor.sample(&online, false, at(300))["wake"], false);
        assert_eq!(
            monitor.sample(&online, false, at(360))["changes"],
            json!({"rearm_wait":true})
        );
        assert_eq!(monitor.sample(&online, false, at(419))["wake"], false);
    }

    #[test]
    fn unconfirmed_wakes_retry_but_a_new_absence_has_its_own_budget() {
        let mut monitor = Monitor::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let empty = json!({"head":"empty","unknown_count":0});
        assert_eq!(monitor.sample(&empty, false, start)["wake"], false);
        for secs in [120, 240, 360] {
            assert_eq!(
                monitor.sample(&empty, false, at(secs))["changes"]["rearm_wait"],
                true
            );
        }
        assert_eq!(monitor.sample(&empty, false, at(480))["wake"], false);
        assert_eq!(monitor.sample(&empty, false, at(2160))["wake"], true);
        assert_eq!(monitor.sample(&empty, true, at(2170))["waiting"], true);
        assert_eq!(monitor.sample(&empty, false, at(2180))["wake"], false);
        let retry = monitor.sample(&empty, false, at(2240));
        assert_eq!(retry["waiting"], false);
        assert_eq!(retry["changes"]["rearm_wait"], true);
        monitor.armed();
        assert_eq!(monitor.sample(&empty, false, at(2250))["wake"], false);
        assert_eq!(monitor.sample(&empty, false, at(2310))["wake"], true);
    }

    #[test]
    fn an_active_lease_does_not_request_another_worker() {
        let mut monitor = Monitor::default();
        let start = Instant::now();
        let leased = json!({"head":"leased","unknown_count":0});
        assert_eq!(monitor.sample(&leased, false, start)["processing"], false);
        assert_eq!(
            monitor.sample(&leased, false, start + Duration::from_secs(120))["wake"],
            false
        );
    }
}
