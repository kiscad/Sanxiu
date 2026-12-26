//! Hybrid Logical Clock (HLC) for total, monotonic causal ordering across
//! peer devices without requiring tightly synchronized system clocks.
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum allowed forward wall-clock drift from a remote peer (24 hours).
pub const MAX_DRIFT_MS: u64 = 24 * 60 * 60 * 1000;

/// A Hybrid Logical Clock timestamp: strictly totally ordered by `(wall_ms, counter, device_id)`.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
    pub device_id: String,
}

impl Hlc {
    pub fn zero() -> Self {
        Self::default()
    }

    pub fn is_zero(&self) -> bool {
        self.wall_ms == 0 && self.counter == 0 && self.device_id.is_empty()
    }

    /// Advance this clock for a local event on `device_id`.
    pub fn tick(&mut self, device_id: &str) -> Hlc {
        let now_ms = physical_now_ms();
        if now_ms > self.wall_ms {
            self.wall_ms = now_ms;
            self.counter = 0;
        } else {
            self.counter = self.counter.saturating_add(1);
        }
        self.device_id = device_id.to_owned();
        self.clone()
    }

    /// Merge a remote HLC timestamp into this local clock so subsequent local
    /// events are strictly causally after `remote`.
    /// Clamps extreme forward clock skew to `now_ms + MAX_DRIFT_MS` so one
    /// misconfigured peer cannot poison the cluster's HLC or tombstone retention.
    pub fn observe(&mut self, remote: &Hlc, local_device_id: &str) -> Hlc {
        let now_ms = physical_now_ms();
        let max_allowed_wall = now_ms.saturating_add(MAX_DRIFT_MS);
        let remote_wall = remote.wall_ms.min(max_allowed_wall);
        let max_wall = now_ms.max(self.wall_ms).max(remote_wall);
        if max_wall == self.wall_ms && max_wall == remote_wall {
            self.counter = self.counter.max(remote.counter).saturating_add(1);
        } else if max_wall == self.wall_ms {
            self.counter = self.counter.saturating_add(1);
        } else if max_wall == remote_wall {
            self.counter = remote.counter.saturating_add(1);
        } else {
            self.counter = 0;
        }
        self.wall_ms = max_wall;
        self.device_id = local_device_id.to_owned();
        self.clone()
    }
}

pub fn physical_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlc_is_monotonic_and_merges_skewed_clocks() {
        let mut a = Hlc::zero();
        let t1 = a.tick("dev-a");
        let t2 = a.tick("dev-a");
        assert!(t2 > t1);

        let future = Hlc {
            wall_ms: t2.wall_ms + 60_000,
            counter: 5,
            device_id: "dev-b".into(),
        };
        let t3 = a.observe(&future, "dev-a");
        assert!(t3 > future);
        assert!(t3 > t2);
        assert_eq!(t3.device_id, "dev-a");
    }
}
