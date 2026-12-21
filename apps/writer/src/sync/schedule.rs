//! Coalesce opening a vault, returning after inactivity, and periodic
//! handoff. Monotonic time measures editing delays, the wall clock also
//! detects sleep on platforms whose monotonic clock stops during suspend.
use super::{Duration, INTERVAL, Instant, SystemTime};
const AWAY: Duration = Duration::from_secs(5 * 60);
pub(super) const TICK: Duration = Duration::from_millis(750);

pub(crate) struct Schedule {
    activity: (Instant, SystemTime),
    last_tick: (Instant, SystemTime),
    poll: Instant,
    pending: bool,
}

impl Schedule {
    pub fn new() -> Self {
        let now = (Instant::now(), SystemTime::now());
        Self {
            activity: now,
            last_tick: now,
            poll: now.0 + INTERVAL,
            pending: true,
        }
    }
    pub fn request(&mut self) {
        self.pending = true;
    }
    pub fn activity(&mut self) {
        let now = (Instant::now(), SystemTime::now());
        self.observe(now, true);
    }
    fn elapsed(from: (Instant, SystemTime), now: (Instant, SystemTime)) -> Duration {
        now.0
            .saturating_duration_since(from.0)
            .max(now.1.duration_since(from.1).unwrap_or_default())
    }
    fn observe(&mut self, now: (Instant, SystemTime), active: bool) {
        if active {
            if Self::elapsed(self.activity, now) >= AWAY {
                self.request();
            }
            self.activity = now;
        } else {
            if Self::elapsed(self.last_tick, now) >= AWAY {
                self.request();
                self.activity = now;
            }
            self.last_tick = now;
        }
    }
    pub fn due(&mut self, events: bool, periodic: bool, retry: Option<Instant>) -> bool {
        self.observe((Instant::now(), SystemTime::now()), false);
        if let Some(at) = retry {
            return Instant::now() >= at;
        }
        (events && self.pending) || (periodic && Instant::now() >= self.poll)
    }
    pub fn checked(&mut self) {
        self.poll = Instant::now() + INTERVAL;
        self.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_resume_sleep_and_retry_are_coalesced() {
        let mut s = Schedule::new();
        assert!(!s.due(false, false, None));
        assert!(s.due(true, false, None));
        // A busy editor does not consume the request.
        assert!(s.due(true, false, None));
        s.checked();
        assert!(!s.due(true, true, None));
        s.activity.0 -= AWAY;
        s.activity();
        assert!(s.due(true, false, None));
        s.checked();
        s.activity();
        assert!(!s.due(true, false, None));
        s.last_tick.1 -= AWAY;
        assert!(s.due(true, false, None));
        assert!(!s.due(true, true, Some(Instant::now() + INTERVAL)));
        s.checked();
        assert!(s.due(true, false, Some(Instant::now())));
        s.poll -= INTERVAL;
        assert!(!s.due(true, false, None));
        assert!(s.due(false, true, None));
    }
}
