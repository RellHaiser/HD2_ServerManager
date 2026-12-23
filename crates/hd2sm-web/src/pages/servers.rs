//! The dashboard (a card per visible server), the server page (live status, players, chat, console,
//! events) and the events page. Live parts are htmx fragments that refresh themselves.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;
use hd2sm_core::instance::BaseInstall;
use hd2sm_core::model::{DesiredState, ExeKind, ServerId};
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::EventQuery;
use hd2sm_supervisor::{ServerSnapshot, ServerState};
use jiff::Timestamp;

use super::format::{bytes, detail, duration, when_exact, words};
use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::servers::{ServerView, redact_events, server_for, view, visible_views};
use crate::admin::session::SignedIn;
use crate::control::{self, EventView};
use crate::error::ApiResult;

/// A server as the dashboard and the server page show it.
pub(crate) struct Card {
    pub slug: String,
    pub name: String,
    pub port: u16,
    /// The port, and how hd2sm reaches the server there.
    pub port_text: String,
    /// CSS class: a state name, or `unsupervised`.
    pub state: &'static str,
    pub state_text: String,
    pub desired_running: bool,
    pub up: bool,
    pub map: String,
    pub style: String,
    pub players: String,
    pub uptime: String,
    pub cpu: String,
    pub memory: String,
    pub notes: Vec<String>,
    pub can_control: bool,
    /// Hosting a game (players possible): "restart when empty" is offered.
    pub running_game: bool,
    /// The call-off button's label, when a restart is pending or scheduled.
    pub cancel: Option<&'static str>,
    /// Under maintenance now.
    pub in_maintenance: bool,
}

/// A pending restart in words.
fn pending_text(p: &hd2sm_supervisor::PendingRestartView, now: Timestamp) -> String {
    let what = if p.scheduled || p.reason == hd2sm_supervisor::RestartReason::Scheduled {
        "Scheduled restart"
    } else {
        "Restart"
    };
    let when = super::format::when;
    if p.at > now && p.deadline > p.at {
        format!(
            "{what} from {} once nobody is playing, by {} at the latest",
            when(p.at),
            when(p.deadline)
        )
    } else if p.at > now {
        format!("{what} at {}", when(p.at))
    } else if p.deadline > now {
        format!(
            "{what} as soon as nobody is playing, by {} at the latest",
            when(p.deadline)
        )
    } else {
        format!("{what} now")
    }
}

fn state_text(state: ServerState) -> String {
    match state {
        ServerState::Starting { attempt } if attempt > 1 => format!("Starting (attempt {attempt})"),
        ServerState::Unresponsive => "Not answering".into(),
        other => {
            let name = other.name();
            let mut chars = name.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

fn field_names(snapshot: &ServerSnapshot) -> String {
    snapshot
        .restart_required
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .filter_map(|v| v.as_str().map(words))
        .collect::<Vec<_>>()
        .join(", ")
}

fn card(me: &SignedIn, server: &ServerView, now: Timestamp) -> Card {
    let mut card = Card {
        slug: server.slug.clone(),
        name: server.name.clone(),
        port: server.port,
        port_text: format!("{} (query {})", server.port, u32::from(server.port) + 3),
        state: "unsupervised",
        state_text: "Not supervised: it has no active profile".into(),
        desired_running: server.desired == DesiredState::Running,
        up: false,
        map: String::new(),
        style: String::new(),
        players: String::new(),
        uptime: String::new(),
        cpu: String::new(),
        memory: String::new(),
        notes: Vec::new(),
        can_control: me.can(Permission::ServerControl, On::Server(server.id)),
        running_game: false,
        cancel: None,
        in_maintenance: false,
    };
    let Some(live) = &server.live else {
        card.can_control = false;
        card.notes.push(format!(
            "Give it a profile to run it: hd2sm profile set {} <file.toml>",
            server.slug
        ));
        return card;
    };
    if live.capabilities.structured_commands {
        card.port_text = format!(
            "{}, managed over the management protocol (TCP {} on this computer)",
            server.port, server.port
        );
    }
    card.state = live.state.name();
    card.running_game = live.state == ServerState::Running;
    card.state_text = state_text(live.state);
    card.up = live.state.is_up();
    if let Some(status) = live.status.as_ref().filter(|_| card.up) {
        card.map = status.map.clone();
        card.style = status.game_type.clone();
        card.players = format!("{} / {}", status.num_players, status.max_players);
    }
    if let Some(since) = live.hosting_since.filter(|_| card.up) {
        card.uptime = duration(now.duration_since(since));
    }
    if let Some(cpu) = live.cpu_percent {
        card.cpu = format!("{cpu:.0} %");
    }
    if let Some(process) = &live.process {
        card.memory = bytes(process.working_set_bytes);
    }
    if !live.restart_required.is_empty() {
        card.notes
            .push(format!("A restart applies: {}", field_names(live)));
    }
    if live.settings_need_restart {
        card.notes
            .push("Port, exe or game folder changes apply at the next start".into());
    }
    if live.crashes_recent > 0 {
        card.notes
            .push(format!("{} crash(es) recently", live.crashes_recent));
    }
    if let Some(error) = &live.last_error {
        card.notes.push(error.clone());
    }
    if let Some(until) = live.maintenance_until.filter(|until| *until > now) {
        card.in_maintenance = true;
        card.notes.push(format!(
            "Under maintenance until {}: the watchdog and scheduled restarts wait, and the public site's \
             actions are off",
            super::format::when(until)
        ));
    }
    match &live.pending_restart {
        Some(pending) => {
            card.notes.push(pending_text(pending, now));
            card.cancel = Some("Call off the restart");
        }
        None => {
            if let Some(at) = live.next_restart {
                card.notes
                    .push(format!("Scheduled restart at {}", super::format::when(at)));
                card.cancel = Some("Skip the scheduled restart");
            }
        }
    }
    card
}

async fn cards(admin: &Admin, me: &SignedIn) -> ApiResult<Vec<Card>> {
    let now = admin.now();
    Ok(visible_views(admin, me)
        .await?
        .iter()
        .map(|s| card(me, s, now))
        .collect())
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct Dashboard {
    page: PageMeta,
    cards: Vec<Card>,
    /// May restart every server.
    restart_all: bool,
    /// The global restart schedules, for those who may change them.
    all_schedules: Option<Vec<super::config::ScheduleRow>>,
    /// Maintenance for every server, for those who may change it.
    every_maintenance: Option<EveryMaintenance>,
    /// The form to add a server, for those who may (and when instances can be built).
    add_server: Option<AddServer>,
    days: Vec<super::config::DayChoice>,
    /// The host's tiles, for users with `server.metrics` on every server.
    host: Option<HostTiles>,
}

/// The latest host sample as text (the stream updates it).
pub(crate) struct HostTiles {
    pub cpu: String,
    pub memory: String,
    pub disk: String,
    pub network: String,
}

impl HostTiles {
    fn from(values: Option<&hd2sm_core::metrics::Values>) -> Self {
        let get = |name: &str| values.and_then(|v| v.get(name).copied());
        let dash = || "–".to_owned();
        Self {
            cpu: get("cpu").map_or_else(dash, |v| format!("{v:.0} %")),
            memory: match (get("memory_used_mb"), get("memory_total_mb")) {
                (Some(used), Some(total)) => {
                    format!("{:.1} / {:.1} GiB", used / 1024.0, total / 1024.0)
                }
                _ => dash(),
            },
            disk: get("disk_free_gb").map_or_else(dash, |v| format!("{v:.0} GiB")),
            network: match (get("net_rx_kbps"), get("net_tx_kbps")) {
                (Some(rx), Some(tx)) => format!("↓ {rx:.0} ↑ {tx:.0} KiB/s"),
                _ => dash(),
            },
        }
    }
}

pub(crate) struct AddServer {
    /// Base installs to build from.
    bases: Vec<String>,
    /// (value, file name) of the servers in them, when there is a choice.
    exes: Vec<(&'static str, &'static str)>,
    /// A free port to suggest: ten above the highest in use.
    port: u16,
}

/// The servers a new one can run, when the base installs have more than one kind.
fn exe_choice(bases: &[BaseInstall]) -> Vec<(&'static str, &'static str)> {
    let found: Vec<_> = ExeKind::ALL
        .into_iter()
        .filter(|kind| bases.iter().any(|b| b.exes.iter().any(|e| e.kind == *kind)))
        .map(|kind| (kind.as_str(), kind.exe_file_name()))
        .collect();
    if found.len() > 1 { found } else { Vec::new() }
}

pub(crate) struct EveryMaintenance {
    windows: Vec<super::config::ScheduleRow>,
    /// The end set by hand, while ahead.
    until: Option<String>,
}

pub(crate) async fn dashboard(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    let every_maintenance = if me.can(Permission::InstallSettings, On::Installation) {
        match admin.store().global_maintenance().await {
            Ok(every) => Some(EveryMaintenance {
                windows: every
                    .windows
                    .iter()
                    .enumerate()
                    .map(|(index, window)| super::config::ScheduleRow {
                        index,
                        text: crate::admin::maintenance::window_text(window),
                    })
                    .collect(),
                until: every
                    .until
                    .filter(|until| *until > admin.now())
                    .map(super::format::when),
            }),
            Err(error) => return error_page(Some(&me), error.into()),
        }
    } else {
        None
    };
    let all_schedules = if me.can(Permission::InstallSettings, On::Installation) {
        match crate::admin::restart_all::settings(admin.store()).await {
            Ok(settings) => Some(
                settings
                    .schedules
                    .iter()
                    .enumerate()
                    .map(|(index, schedule)| super::config::ScheduleRow {
                        index,
                        text: super::config::schedule_text(schedule),
                    })
                    .collect(),
            ),
            Err(error) => return error_page(Some(&me), error.into()),
        }
    } else {
        None
    };
    let add_server =
        if me.can(Permission::ServersCreate, On::Installation) && admin.builder().is_some() {
            let bases: Vec<BaseInstall> = match admin.store().base_installs().await {
                Ok(bases) => bases,
                Err(error) => return error_page(Some(&me), error.into()),
            };
            let highest = admin
                .store()
                .servers()
                .await
                .unwrap_or_default()
                .iter()
                .map(|s| s.settings.port.get())
                .max();
            Some(AddServer {
                exes: exe_choice(&bases),
                bases: bases.into_iter().map(|b| b.name).collect(),
                port: highest.map_or(11001, |p| p.saturating_add(10).min(65532)),
            })
        } else {
            None
        };
    match cards(&admin, &me).await {
        Ok(cards) => render(&Dashboard {
            page: PageMeta::signed_in(&me, "Servers", "/admin/"),
            add_server,
            cards,
            restart_all: me.can(Permission::ServerControl, On::EveryServer),
            all_schedules,
            every_maintenance,
            days: super::config::day_choices(),
            host: me
                .can(Permission::ServerMetrics, On::EveryServer)
                .then(|| HostTiles::from(admin.live().latest(crate::live::HOST).as_ref())),
        }),
        Err(error) => error_page(Some(&me), error),
    }
}

#[derive(Template)]
#[template(path = "f_cards.html")]
struct CardsFragment {
    cards: Vec<Card>,
}

pub(crate) async fn cards_fragment(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    match cards(&admin, &me).await {
        Ok(cards) => render(&CardsFragment { cards }),
        Err(error) => error_page(Some(&me), error),
    }
}

pub(crate) struct PlayerRow {
    pub slot: String,
    pub name: String,
    pub team: String,
    pub score: String,
    pub deaths: String,
    pub ping: String,
    pub ip: String,
    pub loading: bool,
    /// The slot, when the user may kick and the player is in the game.
    pub kick: Option<u8>,
    /// The bans page filled in for this player, when the user may ban on this server.
    pub ban: Option<String>,
}

/// The live part of the server page.
pub(crate) struct Live {
    pub c: Card,
    pub rows: Vec<PlayerRow>,
    pub show_ips: bool,
    pub note: String,
    pub facts: Vec<(String, String)>,
}

fn live(me: &SignedIn, server: &ServerView, now: Timestamp) -> Live {
    let c = card(me, server, now);
    let show_ips = me.can(Permission::PlayersViewIp, On::Server(server.id));
    let can_kick = me.can(Permission::PlayersKick, On::Server(server.id));
    let can_ban = crate::admin::bans::manages(me, server.id);
    let ban =
        |name: &str, ip: &str| can_ban.then(|| super::format::ban_link(name, ip, &server.slug));
    let mut out = Live {
        c,
        rows: Vec::new(),
        show_ips,
        note: String::new(),
        facts: Vec::new(),
    };
    let Some(snapshot) = server.live.as_ref() else {
        return out;
    };
    let status = snapshot.status.as_ref().filter(|_| out.c.up);
    if let Some(status) = status {
        out.facts = vec![
            ("Session".into(), status.hostname.clone()),
            ("Version".into(), status.version.clone()),
            (
                "Password".into(),
                if status.password { "yes" } else { "no" }.into(),
            ),
        ];
        for team in &status.teams {
            out.facts
                .push((format!("Team {}", team.name), team.score.to_string()));
        }
        if let Some(rtt) = snapshot.rtt {
            out.facts
                .push(("Query time".into(), format!("{} ms", rtt.as_millis())));
        }
    }
    let queried = |name: &str| status.and_then(|s| s.players.iter().find(|p| p.name == name));
    match (&snapshot.slots, status) {
        (Some(slots), _) => {
            for slot in slots {
                let query = queried(&slot.name);
                out.rows.push(PlayerRow {
                    slot: slot.slot.to_string(),
                    name: slot.name.clone(),
                    team: query.map(|p| p.team.to_string()).unwrap_or_default(),
                    score: query.map(|p| p.score.to_string()).unwrap_or_default(),
                    deaths: query.map(|p| p.deaths.to_string()).unwrap_or_default(),
                    ping: query.map(|p| p.ping.to_string()).unwrap_or_default(),
                    ip: slot.ip.map(|ip| ip.to_string()).unwrap_or_default(),
                    loading: !slot.in_game,
                    kick: (can_kick && slot.in_game).then_some(slot.slot),
                    ban: ban(
                        &slot.name,
                        &slot
                            .ip
                            .filter(|_| show_ips)
                            .map(|ip| ip.to_string())
                            .unwrap_or_default(),
                    ),
                });
            }
        }
        (None, Some(status)) => {
            out.note = snapshot
                .slots_unavailable
                .clone()
                .unwrap_or_else(|| "Slots and IPs are not known for this server build".into());
            for player in &status.players {
                out.rows.push(PlayerRow {
                    slot: String::new(),
                    name: player.name.clone(),
                    team: player.team.to_string(),
                    score: player.score.to_string(),
                    deaths: player.deaths.to_string(),
                    ping: player.ping.to_string(),
                    ip: String::new(),
                    loading: false,
                    kick: None,
                    ban: ban(&player.name, ""),
                });
            }
        }
        (None, None) => {}
    }
    out
}

pub(crate) struct EventRow {
    pub at: String,
    pub server: String,
    pub kind: String,
    pub detail: String,
}

async fn event_rows(admin: &Admin, me: &SignedIn, query: EventQuery) -> ApiResult<Vec<EventRow>> {
    let slugs = crate::roles::server_slugs(admin.store()).await?;
    let events: Vec<EventView> = redact_events(me, control::events(admin.backend(), query).await?);
    Ok(events
        .into_iter()
        .map(|e| EventRow {
            at: when_exact(e.at),
            server: e
                .server
                .and_then(|id| slugs.get(&id).cloned())
                .unwrap_or_default(),
            kind: words(&e.kind),
            detail: detail(&e.data),
        })
        .collect())
}

#[derive(Template)]
#[template(path = "server.html")]
struct ServerPage {
    page: PageMeta,
    live: Live,
    can_chat: bool,
    can_console: bool,
    can_logs: bool,
    tabs: super::Tabs,
    can_metrics: bool,
    /// The server's metric series (`server:<id>`) and history route.
    series: String,
    metrics_url: String,
    events: Vec<EventRow>,
    /// Maps the server crashed, hung or failed to start on in the last 30 days.
    map_trouble: Vec<MapTroubleRow>,
}

struct MapTroubleRow {
    map: String,
    count: u32,
    causes: String,
    last: String,
    ran: String,
}

/// How far back the map trouble panel looks.
const MAP_TROUBLE_DAYS: i64 = 30;

async fn map_trouble_rows(admin: &Admin, server: ServerId) -> ApiResult<Vec<MapTroubleRow>> {
    let since = admin
        .now()
        .checked_sub(jiff::SignedDuration::from_hours(24 * MAP_TROUBLE_DAYS))
        .unwrap_or(admin.now());
    Ok(admin
        .store()
        .map_trouble(server, since)
        .await?
        .into_iter()
        .map(|t| MapTroubleRow {
            causes: t
                .causes
                .iter()
                .map(|(cause, n)| format!("{} × {n}", super::format::words(cause)))
                .collect::<Vec<_>>()
                .join(", "),
            last: super::format::when(t.last_at),
            ran: t.last_map_seconds.map_or_else(
                || "–".to_owned(),
                |s| super::format::duration(jiff::SignedDuration::from_secs(s as i64)),
            ),
            map: t.map,
            count: t.count,
        })
        .collect())
}

async fn server_view(admin: &Admin, me: &SignedIn, slug: &str) -> ApiResult<ServerView> {
    let record = server_for(admin, me, slug, Permission::ServerView).await?;
    let snapshot = admin.backend().snapshot(record.id).await;
    Ok(view(me, &record, snapshot))
}

pub(crate) async fn server(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let server = match server_view(&admin, &me, &slug).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let on = On::Server(server.id);
    let can_logs = me.can(Permission::ServerLogs, on);
    let events = if can_logs {
        let query = EventQuery {
            server: Some(server.id),
            limit: 30,
            ..EventQuery::default()
        };
        match event_rows(&admin, &me, query).await {
            Ok(rows) => rows,
            Err(error) => return error_page(Some(&me), error),
        }
    } else {
        Vec::new()
    };
    let map_trouble = if can_logs {
        match map_trouble_rows(&admin, server.id).await {
            Ok(rows) => rows,
            Err(error) => return error_page(Some(&me), error),
        }
    } else {
        Vec::new()
    };
    render(&ServerPage {
        page: PageMeta::signed_in(&me, &server.name, "/admin/"),
        can_chat: me.can(Permission::ServerChat, on),
        can_console: me.can(Permission::ServerConsole, on),
        tabs: super::Tabs::of(&me, server.id),
        can_metrics: me.can(Permission::ServerMetrics, on),
        series: crate::live::server_series(server.id),
        metrics_url: format!("/admin/api/servers/{}/metrics", server.slug),
        can_logs,
        events,
        map_trouble,
        live: live(&me, &server, admin.now()),
    })
}

#[derive(Template)]
#[template(path = "f_live.html")]
struct LiveFragment {
    live: Live,
}

pub(crate) async fn live_fragment(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    match server_view(&admin, &me, &slug).await {
        Ok(server) => render(&LiveFragment {
            live: live(&me, &server, admin.now()),
        }),
        Err(error) => error_page(Some(&me), error),
    }
}

#[derive(Template)]
#[template(path = "f_events.html")]
struct EventsFragment {
    events: Vec<EventRow>,
}

pub(crate) async fn events_fragment(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let rows = async {
        let record = server_for(&admin, &me, &slug, Permission::ServerLogs).await?;
        let query = EventQuery {
            server: Some(record.id),
            limit: 30,
            ..EventQuery::default()
        };
        event_rows(&admin, &me, query).await
    };
    match rows.await {
        Ok(events) => render(&EventsFragment { events }),
        Err(error) => error_page(Some(&me), error),
    }
}

#[derive(Template)]
#[template(path = "events.html")]
struct EventsPage {
    page: PageMeta,
    events: Vec<EventRow>,
    with_server: bool,
}

/// Every server's events: needs `server.logs` on every server.
pub(crate) async fn events_page(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    let rows = async {
        me.require(Permission::ServerLogs, On::EveryServer)?;
        let query = EventQuery {
            limit: 200,
            ..EventQuery::default()
        };
        event_rows(&admin, &me, query).await
    };
    match rows.await {
        Ok(events) => render(&EventsPage {
            page: PageMeta::signed_in(&me, "Events", "/admin/events"),
            events,
            with_server: true,
        }),
        Err(error) => error_page(Some(&me), error),
    }
}
