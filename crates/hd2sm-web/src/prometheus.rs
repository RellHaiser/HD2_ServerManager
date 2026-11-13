//! The Prometheus endpoint (`docs/02-plan.md` Phase 6g): `GET /metrics` on the loopback control API, in
//! the Prometheus text format (version 0.0.4), written here without a client library. Servers are
//! labelled by their URL name; nothing carries a player's name or address.
//!
//! | Metric | Type | |
//! |---|---|---|
//! | `hd2sm_build_info{version}` | gauge | always 1 |
//! | `hd2sm_uptime_seconds` | gauge | since `hd2sm run` started |
//! | `hd2sm_server_supervised{server}` | gauge | 1 when it has an active profile |
//! | `hd2sm_server_state{server,state}` | gauge | 1 for the current state, 0 for the others |
//! | `hd2sm_server_desired_running{server}` | gauge | set to run |
//! | `hd2sm_server_maintenance{server}` | gauge | under maintenance |
//! | `hd2sm_server_players{server}` · `hd2sm_server_max_players{server}` | gauge | from the last status reply |
//! | `hd2sm_server_query_seconds{server}` | gauge | the last status query's round trip |
//! | `hd2sm_server_cpu_percent{server}` · `hd2sm_server_memory_bytes{server}` | gauge | the server process |
//! | `hd2sm_server_restarts_total{server,reason}` · `hd2sm_server_crashes_total{server}` | counter | since `hd2sm run` started |
//! | `hd2sm_public_actions_24h{server,action,outcome}` | gauge | public site actions in the last day (`refused:<code>` outcomes too) |
//! | `hd2sm_bans_active` · `hd2sm_ban_hits_total` | gauge · counter | bans in force; kicks they caused |
//! | `hd2sm_host_cpu_percent` · `hd2sm_host_memory_used_bytes` · `hd2sm_host_memory_total_bytes` · `hd2sm_host_disk_free_bytes` · `hd2sm_host_network_receive_bytes_per_second` · `hd2sm_host_network_transmit_bytes_per_second` | gauge | the latest host sample |
//! | `hd2sm_process_cpu_percent` · `hd2sm_process_memory_bytes` | gauge | `hd2sm run` itself |
//!
//! The control API listens on loopback only, so Prometheus (or an agent that forwards to it) runs on the
//! same computer:
//!
//! ```yaml
//! scrape_configs:
//!   - job_name: hd2sm
//!     scrape_interval: 15s
//!     static_configs:
//!       - targets: ["127.0.0.1:8730"]   # [api] bind in hd2sm.toml
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use hd2sm_core::model::{DesiredState, ServerId};
use hd2sm_store::StoreError;
use hd2sm_supervisor::{Event, EventKind, ServerState};
use jiff::{SignedDuration, Timestamp};

use crate::backend::Backend;
use crate::live::{HOST, Live};

/// The content type of the text format.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const STATES: [&str; 7] = [
    "stopped",
    "starting",
    "running",
    "unresponsive",
    "stopping",
    "crashed",
    "failed",
];

/// Counters kept from the event stream since `hd2sm run` started.
#[derive(Debug, Default)]
pub struct Counters {
    restarts: Mutex<BTreeMap<(ServerId, String), u64>>,
    crashes: Mutex<BTreeMap<ServerId, u64>>,
}

impl Counters {
    pub fn observe(&self, event: &Event) {
        match &event.kind {
            EventKind::Restarting { reason, .. } => {
                let reason = serde_json::to_value(reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into());
                *self
                    .restarts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .entry((event.server, reason))
                    .or_default() += 1;
            }
            EventKind::ProcessExited {
                expected: false, ..
            } => {
                *self
                    .crashes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .entry(event.server)
                    .or_default() += 1;
            }
            _ => {}
        }
    }
}

/// The text being written: families and their samples.
struct Text(String);

/// A label value escaped as the text format wants: backslash, double quote and newline.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

impl Text {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
    }

    fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.0.push_str(name);
        if !labels.is_empty() {
            let inner: Vec<String> = labels
                .iter()
                .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
                .collect();
            let _ = write!(self.0, "{{{}}}", inner.join(","));
        }
        let value = if value.is_finite() {
            format!("{value}")
        } else if value.is_nan() {
            "NaN".into()
        } else if value > 0.0 {
            "+Inf".into()
        } else {
            "-Inf".into()
        };
        let _ = writeln!(self.0, " {value}");
    }
}

/// One server as exported.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerFigures {
    pub slug: String,
    pub supervised: bool,
    pub state: Option<&'static str>,
    pub desired_running: bool,
    pub maintenance: bool,
    pub players: Option<u32>,
    pub max_players: Option<u32>,
    pub query_seconds: Option<f64>,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
}

/// Everything the endpoint shows, gathered.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Figures {
    pub version: String,
    pub uptime_seconds: f64,
    pub servers: Vec<ServerFigures>,
    pub restarts: Vec<(String, String, u64)>,
    pub crashes: Vec<(String, u64)>,
    pub public_actions: Vec<(String, String, String, u64)>,
    pub bans_active: u64,
    pub ban_hits: u64,
    pub host: BTreeMap<String, f64>,
}

/// The text format of `figures`.
pub fn render(figures: &Figures) -> String {
    let mut t = Text(String::new());
    t.family("hd2sm_build_info", "gauge", "hd2sm's version.");
    t.sample("hd2sm_build_info", &[("version", &figures.version)], 1.0);
    t.family(
        "hd2sm_uptime_seconds",
        "gauge",
        "Seconds since hd2sm run started.",
    );
    t.sample("hd2sm_uptime_seconds", &[], figures.uptime_seconds);

    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    let servers = &figures.servers;
    t.family(
        "hd2sm_server_supervised",
        "gauge",
        "1 when the server has an active profile and is supervised.",
    );
    for s in servers {
        t.sample(
            "hd2sm_server_supervised",
            &[("server", &s.slug)],
            flag(s.supervised),
        );
    }
    t.family(
        "hd2sm_server_state",
        "gauge",
        "1 for the server's current state.",
    );
    for s in servers.iter().filter(|s| s.state.is_some()) {
        for state in STATES {
            t.sample(
                "hd2sm_server_state",
                &[("server", &s.slug), ("state", state)],
                flag(s.state == Some(state)),
            );
        }
    }
    t.family(
        "hd2sm_server_desired_running",
        "gauge",
        "1 when the server is set to run.",
    );
    for s in servers {
        t.sample(
            "hd2sm_server_desired_running",
            &[("server", &s.slug)],
            flag(s.desired_running),
        );
    }
    t.family(
        "hd2sm_server_maintenance",
        "gauge",
        "1 while the server is under maintenance.",
    );
    for s in servers {
        t.sample(
            "hd2sm_server_maintenance",
            &[("server", &s.slug)],
            flag(s.maintenance),
        );
    }
    let optional =
        |t: &mut Text, name: &str, help: &str, get: &dyn Fn(&ServerFigures) -> Option<f64>| {
            t.family(name, "gauge", help);
            for s in servers {
                if let Some(value) = get(s) {
                    t.sample(name, &[("server", &s.slug)], value);
                }
            }
        };
    optional(
        &mut t,
        "hd2sm_server_players",
        "Players in the last status reply.",
        &|s| s.players.map(f64::from),
    );
    optional(
        &mut t,
        "hd2sm_server_max_players",
        "Player slots in the last status reply.",
        &|s| s.max_players.map(f64::from),
    );
    optional(
        &mut t,
        "hd2sm_server_query_seconds",
        "Round trip of the last status query.",
        &|s| s.query_seconds,
    );
    optional(
        &mut t,
        "hd2sm_server_cpu_percent",
        "CPU use of the server process (100 = one core).",
        &|s| s.cpu_percent,
    );
    optional(
        &mut t,
        "hd2sm_server_memory_bytes",
        "Working set of the server process.",
        &|s| s.memory_bytes.map(|b| b as f64),
    );

    t.family(
        "hd2sm_server_restarts_total",
        "counter",
        "Restarts since hd2sm run started, by reason.",
    );
    for (slug, reason, count) in &figures.restarts {
        t.sample(
            "hd2sm_server_restarts_total",
            &[("server", slug), ("reason", reason)],
            *count as f64,
        );
    }
    t.family(
        "hd2sm_server_crashes_total",
        "counter",
        "Unexpected exits since hd2sm run started.",
    );
    for (slug, count) in &figures.crashes {
        t.sample(
            "hd2sm_server_crashes_total",
            &[("server", slug)],
            *count as f64,
        );
    }
    t.family(
        "hd2sm_public_actions_24h",
        "gauge",
        "Public site actions in the last 24 hours, by action and outcome.",
    );
    for (slug, action, outcome, count) in &figures.public_actions {
        t.sample(
            "hd2sm_public_actions_24h",
            &[("server", slug), ("action", action), ("outcome", outcome)],
            *count as f64,
        );
    }
    t.family("hd2sm_bans_active", "gauge", "Bans in force.");
    t.sample("hd2sm_bans_active", &[], figures.bans_active as f64);
    t.family(
        "hd2sm_ban_hits_total",
        "counter",
        "Kicks caused by the stored bans.",
    );
    t.sample("hd2sm_ban_hits_total", &[], figures.ban_hits as f64);

    let host = |key: &str| figures.host.get(key).copied();
    const MIB: f64 = 1024.0 * 1024.0;
    for (name, help, value) in [
        (
            "hd2sm_host_cpu_percent",
            "CPU use of the host (all cores).",
            host("cpu"),
        ),
        (
            "hd2sm_host_memory_used_bytes",
            "Memory in use on the host.",
            host("memory_used_mb").map(|v| v * MIB),
        ),
        (
            "hd2sm_host_memory_total_bytes",
            "Memory of the host.",
            host("memory_total_mb").map(|v| v * MIB),
        ),
        (
            "hd2sm_host_disk_free_bytes",
            "Free space on the volume of the data folder.",
            host("disk_free_gb").map(|v| v * MIB * 1024.0),
        ),
        (
            "hd2sm_host_network_receive_bytes_per_second",
            "Bytes received per second by the host.",
            host("net_rx_kbps").map(|v| v * 1024.0),
        ),
        (
            "hd2sm_host_network_transmit_bytes_per_second",
            "Bytes sent per second by the host.",
            host("net_tx_kbps").map(|v| v * 1024.0),
        ),
        (
            "hd2sm_process_cpu_percent",
            "CPU use of hd2sm run itself.",
            host("hd2sm_cpu"),
        ),
        (
            "hd2sm_process_memory_bytes",
            "Memory of hd2sm run itself.",
            host("hd2sm_memory_mb").map(|v| v * MIB),
        ),
    ] {
        if let Some(value) = value {
            t.family(name, "gauge", help);
            t.sample(name, &[], value);
        }
    }
    t.0
}

/// What `GET /metrics` reads from.
pub struct Exporter {
    backend: Arc<dyn Backend>,
    live: Option<Arc<Live>>,
    counters: Arc<Counters>,
    started: Timestamp,
}

impl Exporter {
    pub fn new(
        backend: Arc<dyn Backend>,
        live: Option<Arc<Live>>,
        counters: Arc<Counters>,
    ) -> Arc<Self> {
        let started = backend.now();
        Arc::new(Self {
            backend,
            live,
            counters,
            started,
        })
    }

    /// Everything, now.
    pub async fn figures(&self) -> Result<Figures, StoreError> {
        let store = self.backend.store();
        let now = self.backend.now();
        let servers = store.servers().await?;
        let snapshots = self.backend.snapshots().await;
        let slug = |id: ServerId| {
            servers
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.settings.slug.clone())
        };
        let mut figures = Figures {
            version: env!("CARGO_PKG_VERSION").into(),
            uptime_seconds: now.duration_since(self.started).as_secs_f64().max(0.0),
            ..Figures::default()
        };
        for server in &servers {
            let snapshot = snapshots.iter().find(|s| s.id == server.id);
            let up = snapshot.is_some_and(|s| s.state.is_up());
            let status = snapshot.and_then(|s| s.status.as_ref()).filter(|_| up);
            figures.servers.push(ServerFigures {
                slug: server.settings.slug.clone(),
                supervised: snapshot.is_some(),
                state: snapshot.map(|s| state_name(s.state)),
                desired_running: server.settings.desired == DesiredState::Running,
                maintenance: snapshot
                    .and_then(|s| s.maintenance_until)
                    .is_some_and(|until| until > now),
                players: snapshot.filter(|_| up).map(|s| s.player_count()),
                max_players: status.map(|s| u32::from(s.max_players)),
                query_seconds: snapshot
                    .filter(|_| up)
                    .and_then(|s| s.rtt)
                    .map(|rtt| rtt.as_secs_f64()),
                cpu_percent: snapshot.and_then(|s| s.cpu_percent),
                memory_bytes: snapshot
                    .and_then(|s| s.process.as_ref())
                    .map(|p| p.working_set_bytes),
            });
        }
        let restarts = self
            .counters
            .restarts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        figures.restarts = restarts
            .into_iter()
            .filter_map(|((id, reason), n)| Some((slug(id)?, reason, n)))
            .collect();
        let crashes = self
            .counters
            .crashes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        figures.crashes = crashes
            .into_iter()
            .filter_map(|(id, n)| Some((slug(id)?, n)))
            .collect();
        let day_ago = now
            .checked_sub(SignedDuration::from_hours(24))
            .unwrap_or(now);
        figures.public_actions = store
            .public_action_counts(day_ago)
            .await?
            .into_iter()
            .filter_map(|(id, action, outcome, n)| Some((slug(id)?, action, outcome, n)))
            .collect();
        let (active, hits) = store.ban_totals(now).await?;
        figures.bans_active = active;
        figures.ban_hits = hits;
        if let Some(values) = self.live.as_ref().and_then(|live| live.latest(HOST)) {
            figures.host = values;
        }
        Ok(figures)
    }

    pub async fn text(&self) -> Result<String, StoreError> {
        Ok(render(&self.figures().await?))
    }
}

fn state_name(state: ServerState) -> &'static str {
    state.name()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_format() {
        let figures = Figures {
            version: "0.1.0".into(),
            uptime_seconds: 42.5,
            servers: vec![ServerFigures {
                slug: "al\"pha\\x".into(),
                supervised: true,
                state: Some("running"),
                desired_running: true,
                players: Some(3),
                max_players: Some(16),
                query_seconds: Some(0.012),
                ..ServerFigures::default()
            }],
            restarts: vec![("alpha".into(), "crashed".into(), 2)],
            bans_active: 4,
            ban_hits: 9,
            host: BTreeMap::from([("memory_used_mb".to_owned(), 2.0)]),
            ..Figures::default()
        };
        let text = render(&figures);
        assert!(text.contains("# TYPE hd2sm_uptime_seconds gauge\nhd2sm_uptime_seconds 42.5\n"));
        assert!(text.contains(r#"hd2sm_server_state{server="al\"pha\\x",state="running"} 1"#));
        assert!(text.contains(r#"hd2sm_server_state{server="al\"pha\\x",state="stopped"} 0"#));
        assert!(text.contains(r#"hd2sm_server_players{server="al\"pha\\x"} 3"#));
        assert!(text.contains(r#"hd2sm_server_restarts_total{server="alpha",reason="crashed"} 2"#));
        assert!(text.contains("hd2sm_host_memory_used_bytes 2097152\n"));
        assert!(
            !text.contains("hd2sm_host_cpu_percent"),
            "no sample, no family"
        );
        // Every line is a comment or `name{labels} value`.
        for line in text.lines() {
            assert!(
                line.starts_with("# HELP ")
                    || line.starts_with("# TYPE ")
                    || line.starts_with("hd2sm_"),
                "{line}"
            );
        }
        assert_eq!(escape("a\nb"), "a\\nb");
    }
}
