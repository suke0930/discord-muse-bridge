use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Head {
    Unknown,
    Empty,
    Pending(u64),
    LeasedUntil(Instant),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Reconcile,
    Idle,
    RetryAfter(Duration),
    Wake(u64),
}

/// One per seat in the running client. Both `wait` and the hook use this owner.
pub struct WakeGate {
    head: Head,
    notified: Option<(u64, Instant)>,
    retry: Duration,
}

impl WakeGate {
    pub fn new(retry: Duration) -> Self {
        assert!(!retry.is_zero(), "retry must be positive");
        Self {
            head: Head::Unknown,
            notified: None,
            retry,
        }
    }

    pub fn update(&mut self, head: Head) {
        if matches!(head, Head::Empty | Head::LeasedUntil(_)) {
            self.notified = None;
        }
        self.head = head;
    }

    /// Reserve before returning Wake. Only the server can confirm processing.
    #[must_use]
    pub fn check(&mut self, now: Instant) -> Decision {
        match self.head {
            Head::Unknown => Decision::Reconcile,
            Head::Empty => Decision::Idle,
            Head::LeasedUntil(expiry) if now < expiry => Decision::RetryAfter(expiry - now),
            Head::LeasedUntil(_) => Decision::Reconcile,
            Head::Pending(id) => {
                if let Some((previous, sent)) = self.notified {
                    let elapsed = now.saturating_duration_since(sent);
                    if previous == id && elapsed < self.retry {
                        return Decision::RetryAfter(self.retry - elapsed);
                    }
                }
                self.notified = Some((id, now));
                Decision::Wake(id)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Decision::*, Head::*, *};

    const RETRY: Duration = Duration::from_secs(10);

    #[test]
    #[should_panic(expected = "retry must be positive")]
    fn zero_retry_cannot_disable_duplicate_suppression() {
        WakeGate::new(Duration::ZERO);
    }

    #[test]
    fn reconnecting_to_the_same_pending_item_keeps_its_reservation() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        gate.update(Pending(1));
        assert_eq!(gate.check(now), Wake(1));
        gate.update(Unknown);
        assert_eq!(gate.check(now), Reconcile);
        gate.update(Pending(1));
        assert_eq!(gate.check(now), RetryAfter(RETRY));
    }

    #[test]
    fn wait_finds_existing_work_and_hook_recovers_a_lost_handoff() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        gate.update(Pending(7));
        assert_eq!(gate.check(now), Wake(7));
        assert_eq!(gate.check(now), RetryAfter(RETRY));
        gate.update(Pending(7));
        let second = Duration::from_secs(1);
        assert_eq!(gate.check(now + second), RetryAfter(RETRY - second));
        assert_eq!(gate.check(now + RETRY), Wake(7));
    }

    #[test]
    fn a_new_head_does_not_inherit_the_previous_notification() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        gate.update(Pending(7));
        assert_eq!(gate.check(now), Wake(7));
        gate.update(Pending(8));
        assert_eq!(gate.check(now), Wake(8));
        gate.update(Empty);
        assert_eq!(gate.check(now + RETRY), Idle);
    }

    #[test]
    fn a_read_replaces_the_notification_deadline_with_the_processing_lease() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        let expiry = now + RETRY * 2;
        gate.update(Pending(7));
        assert_eq!(gate.check(now), Wake(7));
        gate.update(LeasedUntil(expiry));
        assert_eq!(gate.check(now + RETRY), RetryAfter(RETRY));
        assert_eq!(gate.check(expiry), Reconcile);
        gate.update(Pending(7));
        assert_eq!(gate.check(expiry), Wake(7));
    }

    #[test]
    fn a_released_lease_can_wake_again_before_the_old_retry_deadline() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        gate.update(Pending(7));
        assert_eq!(gate.check(now), Wake(7));
        gate.update(LeasedUntil(now + RETRY));
        gate.update(Pending(7));
        assert_eq!(gate.check(now), Wake(7));
    }

    #[test]
    fn a_missing_or_stale_snapshot_requires_reconciliation() {
        let mut gate = WakeGate::new(RETRY);
        let now = Instant::now();
        assert_eq!(gate.check(now), Reconcile);
        gate.update(Empty);
        assert_eq!(gate.check(now), Idle);
        gate.update(Unknown);
        assert_eq!(gate.check(now), Reconcile);
        gate.update(Pending(9));
        assert_eq!(gate.check(now), Wake(9));
    }
}
