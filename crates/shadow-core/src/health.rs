//! Per-host engine health. Failures at a light engine are remembered so the
//! next visit starts on the next engine instead of paying the failure twice.

use serde::{Deserialize, Serialize};

use crate::engine::EngineKind;

/// Number of failures within the cooldown window before an engine is skipped.
pub const FAILURE_THRESHOLD: u32 = 2;
/// How long a repeatedly failing engine stays disabled for a host (1 hour).
pub const COOLDOWN_SECS: i64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    ProcessCrash,
    Timeout,
    LoadError,
    Unsupported,
    Other,
}

impl FailureKind {
    pub fn label(self) -> &'static str {
        match self {
            FailureKind::ProcessCrash => "tiến trình nhân thoát bất thường",
            FailureKind::Timeout => "hết thời gian tải",
            FailureKind::LoadError => "lỗi tải trang",
            FailureKind::Unsupported => "trang không tương thích",
            FailureKind::Other => "lỗi khác",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostHealth {
    pub host: String,
    pub preferred: Option<EngineKind>,
    pub failures: [u32; 3],
    pub disabled_until: [i64; 3],
    pub updated_at: i64,
}

impl HostHealth {
    pub fn new(host: &str) -> Self {
        Self {
            host: host.to_ascii_lowercase(),
            preferred: None,
            failures: [0; 3],
            disabled_until: [0; 3],
            updated_at: 0,
        }
    }

    fn normalize(&mut self, now: i64) {
        for i in 0..3 {
            if self.disabled_until[i] > 0 && now >= self.disabled_until[i] {
                self.disabled_until[i] = 0;
                // Give the engine a fresh chance after the cooldown.
                self.failures[i] = 0;
            }
        }
    }

    pub fn failures(&self, engine: EngineKind) -> u32 {
        self.failures[engine.index()]
    }

    pub fn is_disabled(&self, engine: EngineKind, now: i64) -> bool {
        let i = engine.index();
        self.disabled_until[i] > now
    }

    /// When a disabled engine becomes eligible again, if it is disabled.
    pub fn next_retry_at(&self, engine: EngineKind, now: i64) -> Option<i64> {
        let until = self.disabled_until[engine.index()];
        (until > now).then_some(until)
    }

    /// Record a successful load. Resets that engine's failures and marks it as
    /// the host's preferred engine.
    pub fn record_success(&mut self, engine: EngineKind, now: i64) {
        self.normalize(now);
        let i = engine.index();
        self.failures[i] = 0;
        self.disabled_until[i] = 0;
        self.preferred = Some(engine);
        self.updated_at = now;
    }

    /// Record a failed load. Returns true when this failure trips the
    /// cooldown and disables the engine for this host.
    pub fn record_failure(&mut self, engine: EngineKind, now: i64) -> bool {
        self.normalize(now);
        let i = engine.index();
        self.failures[i] = self.failures[i].saturating_add(1);
        if self.preferred == Some(engine) {
            self.preferred = None;
        }
        self.updated_at = now;
        if self.failures[i] >= FAILURE_THRESHOLD {
            self.disabled_until[i] = now.saturating_add(COOLDOWN_SECS);
            true
        } else {
            false
        }
    }

    /// True when there is nothing worth persisting.
    pub fn is_empty(&self) -> bool {
        self.preferred.is_none()
            && self.updated_at == 0
            && self.failures.iter().all(|f| *f == 0)
            && self.disabled_until.iter().all(|d| *d == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_sets_preferred_and_resets_failures() {
        let mut h = HostHealth::new("Example.COM");
        assert_eq!(h.host, "example.com");
        h.record_failure(EngineKind::Servo, 10);
        assert_eq!(h.failures(EngineKind::Servo), 1);
        h.record_success(EngineKind::Servo, 11);
        assert_eq!(h.preferred, Some(EngineKind::Servo));
        assert_eq!(h.failures(EngineKind::Servo), 0);
        // After a success the failure counter starts over: one new failure
        // does not trip the cooldown.
        assert!(!h.record_failure(EngineKind::Servo, 12));
        assert_eq!(h.failures(EngineKind::Servo), 1);
        assert!(!h.is_disabled(EngineKind::Servo, 13));
        assert!(!h.is_empty());
    }

    #[test]
    fn second_failure_disables_for_cooldown() {
        let mut h = HostHealth::new("example.com");
        assert!(!h.record_failure(EngineKind::WebKit, 100));
        assert!(!h.is_disabled(EngineKind::WebKit, 101));
        assert!(h.record_failure(EngineKind::WebKit, 102));
        assert!(h.is_disabled(EngineKind::WebKit, 103));
        assert!(h.is_disabled(EngineKind::WebKit, 102 + COOLDOWN_SECS - 1));
        assert!(!h.is_disabled(EngineKind::WebKit, 102 + COOLDOWN_SECS));
        // Other engines are unaffected.
        assert!(!h.is_disabled(EngineKind::Servo, 103));
    }

    #[test]
    fn preferred_clears_when_that_engine_fails() {
        let mut h = HostHealth::new("example.com");
        h.record_success(EngineKind::Servo, 1);
        h.record_failure(EngineKind::Servo, 2);
        assert_eq!(h.preferred, None);
    }

    #[test]
    fn cooldown_expiry_resets_failure_count() {
        let mut h = HostHealth::new("example.com");
        h.record_failure(EngineKind::Chromium, 0);
        h.record_failure(EngineKind::Chromium, 1);
        let after = 1 + COOLDOWN_SECS + 10;
        assert!(!h.is_disabled(EngineKind::Chromium, after));
        h.record_success(EngineKind::Chromium, after);
        assert_eq!(h.failures(EngineKind::Chromium), 0);
        let first_after_cooldown = after + 1;
        assert!(!h.record_failure(EngineKind::Chromium, first_after_cooldown));
        assert_eq!(h.failures(EngineKind::Chromium), 1);
        assert!(h.record_failure(EngineKind::Chromium, first_after_cooldown + 1));
        assert!(h.is_disabled(EngineKind::Chromium, first_after_cooldown + 2));
    }
}
