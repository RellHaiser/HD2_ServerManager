//! The installation's retention settings (`docs/02-plan.md` Phase 6f) and the purge by them, which
//! `hd2sm run` runs every hour: player visits, IP addresses (when asked to drop them sooner), the event
//! log, public actions, the audit log and metrics.

use hd2sm_core::retention::{Retention, days};
use hd2sm_store::{Store, StoreError};
use jiff::Timestamp;
use serde::Serialize;

/// The settings key.
pub const SETTING: &str = "retention";

/// The installation's settings (the defaults until changed).
pub async fn settings(store: &Store) -> Result<Retention, StoreError> {
    Ok(store.setting(SETTING).await?.unwrap_or_default())
}

/// What a purge removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Purged {
    pub visits: usize,
    pub ips_in_visits: usize,
    pub ips_in_events: usize,
    pub events: usize,
    pub public_actions: usize,
    pub audit: usize,
    pub metrics: usize,
}

impl Purged {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Removes what the settings no longer keep.
pub async fn purge(
    store: &Store,
    retention: &Retention,
    now: Timestamp,
) -> Result<Purged, StoreError> {
    let before = |kept: u32| now.checked_sub(days(kept)).unwrap_or(now);
    let (ips_in_visits, ips_in_events) = match retention.ips_days {
        Some(kept) => store.forget_ips_before(before(kept)).await?,
        None => (0, 0),
    };
    Ok(Purged {
        visits: store
            .purge_player_sessions(before(retention.visits_days))
            .await?,
        ips_in_visits,
        ips_in_events,
        events: store
            .purge_events_before(before(retention.events_days))
            .await?,
        public_actions: store
            .purge_public_actions_before(before(retention.public_actions_days))
            .await?,
        audit: store
            .purge_audit_before(before(retention.audit_days))
            .await?,
        metrics: crate::live::purge(
            store,
            now,
            days(retention.metrics_minute_days),
            days(retention.metrics_quarter_days),
        )
        .await?,
    })
}
