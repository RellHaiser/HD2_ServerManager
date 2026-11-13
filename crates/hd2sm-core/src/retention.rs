//! How long hd2sm keeps what it records (`docs/02-plan.md` Phase 6f, open question 7). The installation's
//! settings; `hd2sm run` purges by them every hour.

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    /// Player visits (name, IP, slot, when): this many days after they ended.
    pub visits_days: u32,
    /// IP addresses in visits and the event log are removed after this many days, the rest staying
    /// (`None`: kept as long as the visits and events).
    pub ips_days: Option<u32>,
    /// The event log (starts, stops, joins, kicks…).
    pub events_days: u32,
    /// What visitors of the public site did (addresses only as daily hashes).
    pub public_actions_days: u32,
    /// The audit log of what admins did.
    pub audit_days: u32,
    /// Metrics at one point a minute.
    pub metrics_minute_days: u32,
    /// Metrics at one point a quarter hour.
    pub metrics_quarter_days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            visits_days: 90,
            ips_days: None,
            events_days: 180,
            public_actions_days: 30,
            audit_days: 365,
            metrics_minute_days: 7,
            metrics_quarter_days: 90,
        }
    }
}

/// Ten years: the longest anything is kept.
pub const MAX_DAYS: u32 = 3650;

impl Retention {
    /// The settings, or what is out of range.
    pub fn checked(self) -> Result<Self, String> {
        let ranges = [
            ("player visits", self.visits_days, 1, MAX_DAYS),
            ("the event log", self.events_days, 7, MAX_DAYS),
            ("public actions", self.public_actions_days, 1, 365),
            ("the audit log", self.audit_days, 30, MAX_DAYS),
            ("minute metrics", self.metrics_minute_days, 1, 90),
            (
                "quarter-hour metrics",
                self.metrics_quarter_days,
                7,
                MAX_DAYS,
            ),
        ];
        for (what, days, low, high) in ranges {
            if !(low..=high).contains(&days) {
                return Err(format!("{what} are kept {low}–{high} days"));
            }
        }
        if let Some(days) = self.ips_days
            && !(1..=MAX_DAYS).contains(&days)
        {
            return Err(format!("IP addresses are kept 1–{MAX_DAYS} days"));
        }
        if self.metrics_quarter_days < self.metrics_minute_days {
            return Err("quarter-hour metrics are kept at least as long as minute ones".into());
        }
        Ok(self)
    }
}

/// `days` as a duration.
pub fn days(days: u32) -> SignedDuration {
    SignedDuration::from_hours(i64::from(days) * 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_limits() {
        assert_eq!(Retention::default().checked(), Ok(Retention::default()));
        let partial: Retention = serde_json::from_str(r#"{"visits_days": 30}"#).unwrap();
        assert_eq!(partial.visits_days, 30);
        assert_eq!(partial.audit_days, 365, "the rest are defaults");
        for bad in [
            Retention {
                visits_days: 0,
                ..Retention::default()
            },
            Retention {
                public_actions_days: 400,
                ..Retention::default()
            },
            Retention {
                ips_days: Some(0),
                ..Retention::default()
            },
            Retention {
                metrics_minute_days: 30,
                metrics_quarter_days: 20,
                ..Retention::default()
            },
        ] {
            assert!(bad.checked().is_err(), "{bad:?}");
        }
        assert_eq!(days(2), SignedDuration::from_hours(48));
    }
}
