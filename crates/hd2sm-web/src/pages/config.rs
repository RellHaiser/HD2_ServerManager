//! The configuration pages of a server (`server.config`): its profiles, a profile's editor with the
//! map rotation, and its settings (name, appeal hint, announcements, restart schedules, watchdog). The
//! forms post to the configuration API (`crate::admin::config`).

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;
use hd2sm_core::access::Side;
use hd2sm_core::config::AnnounceMode;
use hd2sm_core::console::{Password, SessionName};
use hd2sm_core::model::{Difficulty, Domain, HostOption, Profile, Style, VoiceCodec};
use hd2sm_core::schedule::ScheduleRule;
use hd2sm_store::ServerRecord;
use serde::Serialize;

use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::config::{IssueView, catalog, check, configurable};
use crate::admin::session::SignedIn;
use crate::error::ApiError;

/// The serialized name of an enum value (`very_hard`).
fn key<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub(crate) struct Choice {
    pub value: String,
    pub label: &'static str,
    pub selected: bool,
}

fn choices<T: Serialize + Copy + PartialEq>(
    options: &[(T, &'static str)],
    current: T,
) -> Vec<Choice> {
    options
        .iter()
        .map(|(value, label)| Choice {
            value: key(*value),
            label,
            selected: *value == current,
        })
        .collect()
}

#[derive(Template)]
#[template(path = "profiles.html")]
struct ProfilesPage {
    page: PageMeta,
    slug: String,
    tabs: super::Tabs,
    rows: Vec<ProfileRow>,
}

pub(crate) struct ProfileRow {
    pub id: i64,
    pub name: String,
    pub active: bool,
    pub style: &'static str,
    pub maps: usize,
    pub max_clients: u16,
    pub password: bool,
}

pub(crate) async fn profiles(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let rows = async {
        let server = configurable(&admin, &me, &slug).await?;
        let records = admin.store().profiles(server.id).await?;
        Ok::<_, ApiError>((server, records))
    };
    match rows.await {
        Ok((server, records)) => render(&ProfilesPage {
            page: PageMeta::signed_in(&me, &server.settings.name, "/admin/"),
            slug: server.settings.slug.clone(),
            tabs: super::Tabs::of(&me, server.id),
            rows: records
                .into_iter()
                .map(|r| ProfileRow {
                    id: r.id.0,
                    active: server.active_profile == Some(r.id),
                    style: r.profile.style.display_name(),
                    maps: r.profile.rotation.len(),
                    max_clients: r.profile.max_clients,
                    password: r.profile.password.is_some(),
                    name: r.profile.name,
                })
                .collect(),
        }),
        Err(error) => error_page(Some(&me), error),
    }
}

pub(crate) struct NumberField {
    pub key: &'static str,
    pub label: &'static str,
    pub value: i32,
    /// The lowest value the form takes.
    pub min: i32,
    pub hint: &'static str,
}

pub(crate) struct BoolField {
    pub key: &'static str,
    pub label: &'static str,
    pub checked: bool,
}

/// One of OpenHD2's own on/off settings.
pub(crate) struct OptionField {
    pub key: &'static str,
    pub label: &'static str,
    pub choices: Vec<Choice>,
}

fn option(key: &'static str, label: &'static str, current: HostOption) -> OptionField {
    OptionField {
        key,
        label,
        choices: choices(
            &[
                (HostOption::Server, "Server's ini file"),
                (HostOption::On, "On"),
                (HostOption::Off, "Off"),
            ],
            current,
        ),
    }
}

pub(crate) struct CatalogEntry {
    pub style: String,
    pub name: String,
}

#[derive(Template)]
#[template(path = "profile_edit.html")]
struct ProfileEditPage {
    page: PageMeta,
    slug: String,
    tabs: super::Tabs,
    /// `None` for a new profile.
    id: Option<i64>,
    active: bool,
    name: String,
    session_name: String,
    session_max: usize,
    password_max: usize,
    has_password: bool,
    has_admin_pass: bool,
    styles: Vec<Choice>,
    domains: Vec<Choice>,
    difficulties: Vec<Choice>,
    codecs: Vec<Choice>,
    numbers: Vec<NumberField>,
    coop_numbers: Vec<NumberField>,
    /// OpenHD2's own settings, on a server that runs it: the compass, climbing onto vehicles, the
    /// check of the players' tables, the simulation fixes, and those of a cooperative game.
    compass: Option<OptionField>,
    climb_vehicles: Option<OptionField>,
    check_tables: Option<OptionField>,
    simulation_fixes: Option<OptionField>,
    coop_options: Vec<OptionField>,
    /// Shared respawns in a cooperative game (`teamlives`).
    team_lives: bool,
    limits: Vec<NumberField>,
    flags: Vec<BoolField>,
    rotation: Vec<String>,
    catalog: Vec<CatalogEntry>,
    catalog_found: bool,
    issues: Vec<IssueView>,
    whitelist_only: bool,
    whitelist_count: usize,
    skip_cdkey_check: bool,
    clan_on: bool,
    clan_tag: String,
    clan_sides: Vec<Choice>,
    clan_grace: u16,
}

fn number(key: &'static str, label: &'static str, value: u16, hint: &'static str) -> NumberField {
    NumberField {
        key,
        label,
        value: i32::from(value),
        min: 0,
        hint,
    }
}

fn flag(key: &'static str, label: &'static str, checked: bool) -> BoolField {
    BoolField {
        key,
        label,
        checked,
    }
}

async fn edit_page(
    admin: &Admin,
    me: &SignedIn,
    server: &ServerRecord,
    id: Option<i64>,
    profile: &Profile,
) -> ProfileEditPage {
    let catalog = catalog(server).await;
    let whitelist_count = admin
        .store()
        .whitelist(server.id)
        .await
        .map(|w| w.len())
        .unwrap_or_default();
    let issues = if id.is_some() {
        check(profile, catalog.as_ref()).unwrap_or_default()
    } else {
        Vec::new()
    };
    let p = profile;
    let openhd2 = server.settings.exe.is_openhd2();
    let title = match id {
        Some(_) => format!("{} · {}", p.name, server.settings.name),
        None => format!("New profile · {}", server.settings.name),
    };
    ProfileEditPage {
        page: PageMeta::signed_in(me, &title, "/admin/"),
        slug: server.settings.slug.clone(),
        tabs: super::Tabs::of(me, server.id),
        id,
        active: id.is_some() && server.active_profile.map(|a| a.0) == id,
        name: p.name.clone(),
        session_name: p.session_name.as_str().to_owned(),
        session_max: SessionName::MAX_LEN,
        password_max: Password::MAX_LEN,
        has_password: p.password.is_some(),
        has_admin_pass: p.admin_pass.is_some(),
        styles: choices(
            &[
                (Style::Deathmatch, "Deathmatch"),
                (Style::Occupation, "Occupation"),
                (Style::Objectives, "Objectives"),
                (Style::Cooperative, "Cooperative"),
            ],
            p.style,
        ),
        domains: choices(
            &[
                (Domain::Internet, "Internet (listed)"),
                (Domain::Local, "Local (LAN: port 31567, one per computer)"),
            ],
            p.domain,
        ),
        difficulties: choices(
            &[
                (Difficulty::Easy, "Easy"),
                (Difficulty::Normal, "Normal"),
                (Difficulty::Hard, "Hard"),
                (Difficulty::VeryHard, "Very hard"),
            ],
            p.coop_difficulty,
        ),
        codecs: choices(
            &[
                (VoiceCodec::None, "Off"),
                (VoiceCodec::Vr12, "VR12"),
                (VoiceCodec::Sc03, "SC03"),
                (VoiceCodec::Sc06, "SC06"),
                (VoiceCodec::TrueSpeech, "TrueSpeech"),
                (VoiceCodec::Gsm, "GSM"),
                (VoiceCodec::Adpcm, "ADPCM"),
                (VoiceCodec::Pcm, "PCM"),
            ],
            p.voice_chat,
        ),
        numbers: vec![
            number(
                "max_clients",
                "Players",
                p.max_clients,
                "up to 32; cooperative up to 6",
            ),
            number("point_limit", "Point limit", p.point_limit, "0: none"),
            number("round_limit", "Round limit", p.round_limit, "minutes, 1–99"),
            number("round_count", "Rounds per map", p.round_count, ""),
            number(
                "respawn_time",
                "Respawn time",
                p.respawn_time,
                "seconds, at least 3",
            ),
            number(
                "spawn_protection",
                "Spawn protection",
                p.spawn_protection,
                "seconds, up to 15",
            ),
            number("warmup", "Warm-up", p.warmup, "seconds"),
            number(
                "inverse_damage",
                "Inverse damage",
                p.inverse_damage,
                "percent",
            ),
        ],
        coop_numbers: vec![NumberField {
            key: "coop_lives",
            label: "Cooperative lives",
            value: i32::from(p.coop_lives),
            min: -1,
            hint: "respawns, 0–99; -1: no limit",
        }],
        compass: openhd2.then(|| option("compass", "Compass", p.compass)),
        climb_vehicles: openhd2
            .then(|| option("climb_vehicles", "Climb onto vehicles", p.climb_vehicles)),
        check_tables: openhd2.then(|| option("check_tables", "Matching mods only", p.check_tables)),
        simulation_fixes: openhd2
            .then(|| option("simulation_fixes", "Simulation fixes", p.simulation_fixes)),
        coop_options: if openhd2 {
            vec![
                option("knife_takedowns", "Knife takedowns", p.knife_takedowns),
                option("carry_bodies", "Carry bodies", p.carry_bodies),
                option(
                    "coop_disguise",
                    "Uniform disguise and stealth meter",
                    p.coop_disguise,
                ),
            ]
        } else {
            Vec::new()
        },
        team_lives: p.team_lives,
        limits: vec![
            number("max_ping", "Highest ping", p.max_ping, "ms; 0: no limit"),
            number(
                "max_freq",
                "Max frequency",
                p.max_freq,
                "0: the game's own value",
            ),
            number(
                "max_inactivity",
                "Kick idle after",
                p.max_inactivity,
                "seconds; 0: never",
            ),
        ],
        flags: vec![
            flag("friendly_fire", "Friendly fire", p.friendly_fire),
            flag("auto_team_balance", "Balance teams", p.auto_team_balance),
            flag(
                "third_person_view",
                "Third-person view",
                p.third_person_view,
            ),
            flag("allow_crosshair", "Crosshair", p.allow_crosshair),
            flag("falling_damage", "Falling damage", p.falling_damage),
            flag("allow_respawn", "Respawn", p.allow_respawn),
            flag("allow_vehicles", "Vehicles", p.allow_vehicles),
        ],
        rotation: p.rotation.iter().map(|m| m.as_str().to_owned()).collect(),
        whitelist_only: p.whitelist_only,
        whitelist_count,
        skip_cdkey_check: p.skip_cdkey_check,
        clan_on: p.clan.is_some(),
        clan_tag: p.clan.as_ref().map(|c| c.tag.clone()).unwrap_or_default(),
        clan_sides: choices(
            &[(Side::Axis, "Axis"), (Side::Allied, "Allied")],
            p.clan.as_ref().map_or(Side::Axis, |c| c.side),
        ),
        clan_grace: p
            .clan
            .as_ref()
            .map_or(hd2sm_core::access::CLAN_GRACE_DEFAULT, |c| c.grace_seconds),
        catalog_found: catalog.is_some(),
        catalog: catalog
            .map(|c| {
                Style::ALL
                    .iter()
                    .flat_map(|style| {
                        c.maps(*style).iter().map(|m| CatalogEntry {
                            style: key(*style),
                            name: m.name.clone(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        issues,
    }
}

pub(crate) async fn profile(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let page = async {
        let server = configurable(&admin, &me, &slug).await?;
        if id == "new" {
            let profile = crate::admin::config::new_profile(&server);
            return Ok(edit_page(&admin, &me, &server, None, &profile).await);
        }
        let number: i64 = id
            .parse()
            .map_err(|_| ApiError::not_found(format!("no profile {id:?}")))?;
        let record = match admin
            .store()
            .profile(hd2sm_core::model::ProfileId(number))
            .await
        {
            Ok(record) if record.server == server.id => record,
            Ok(_) | Err(hd2sm_store::StoreError::NotFound(_)) => {
                return Err(ApiError::not_found(format!("no profile {number}")));
            }
            Err(error) => return Err(error.into()),
        };
        Ok::<_, ApiError>(edit_page(&admin, &me, &server, Some(number), &record.profile).await)
    };
    match page.await {
        Ok(page) => render(&page),
        Err(error) => error_page(Some(&me), error),
    }
}

pub(crate) struct ScheduleRow {
    pub index: usize,
    pub text: String,
}

pub(crate) struct DayChoice {
    pub value: &'static str,
    pub label: &'static str,
}

pub(crate) fn day_choices() -> Vec<DayChoice> {
    [
        ("monday", "Mon"),
        ("tuesday", "Tue"),
        ("wednesday", "Wed"),
        ("thursday", "Thu"),
        ("friday", "Fri"),
        ("saturday", "Sat"),
        ("sunday", "Sun"),
    ]
    .into_iter()
    .map(|(value, label)| DayChoice { value, label })
    .collect()
}

/// The watchdog form; optional limits are empty when off.
pub(crate) struct WatchdogForm {
    pub on: bool,
    pub start_attempts: u32,
    pub start_timeout: u64,
    pub unresponsive_after: u64,
    pub hang_restart: String,
    pub cpu_percent: String,
    pub cpu_seconds: String,
    pub window_hang: String,
    pub crashes: u32,
    pub crash_minutes: u64,
    pub stop_grace: u64,
    pub resume_rotation: bool,
    pub skip_trouble_map: bool,
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage {
    page: PageMeta,
    slug: String,
    tabs: super::Tabs,
    name: String,
    appeal_hint: String,
    rotate: bool,
    interval_minutes: u64,
    messages: String,
    skip_when_empty: bool,
    welcome: String,
    schedules: Vec<ScheduleRow>,
    days: Vec<DayChoice>,
    w: WatchdogForm,
    whitelist: Vec<WhitelistRow>,
    /// The server's weekly maintenance windows.
    maintenance: Vec<ScheduleRow>,
    port: u16,
    /// May delete it (`servers.delete`).
    can_delete: bool,
    sudo_active: bool,
    sudo_needs_code: bool,
}

pub(crate) struct WhitelistRow {
    pub id: i64,
    pub name: String,
    pub ip: String,
    pub ip_hidden: bool,
    pub note: String,
    pub added: String,
}

pub(crate) fn schedule_text(schedule: &hd2sm_core::schedule::RestartSchedule) -> String {
    let mut text = match &schedule.rule {
        ScheduleRule::Every { hours } => format!("Every {hours} h after the last start"),
        ScheduleRule::Daily { at, days } => {
            let names: Vec<String> = Vec::<String>::from(*days)
                .iter()
                .map(|d| {
                    let mut chars = d.chars();
                    chars
                        .next()
                        .map(|c| c.to_uppercase().chain(chars.take(2)).collect())
                        .unwrap_or_default()
                })
                .collect();
            let days = if names.len() == 7 {
                "every day".to_owned()
            } else {
                names.join(", ")
            };
            format!("At {} ({days})", at.strftime("%H:%M"))
        }
    };
    if let Some(minutes) = schedule.wait_for_empty_minutes {
        text.push_str(&format!(
            "; waits up to {minutes} min for the server to empty"
        ));
    }
    if schedule.announce {
        text.push_str("; warns the players");
    }
    text
}

pub(crate) async fn settings(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let server = match configurable(&admin, &me, &slug).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let whitelist = match admin.store().whitelist(server.id).await {
        Ok(entries) => entries
            .into_iter()
            .map(|entry| {
                let view = crate::admin::access::entry_view(&me, server.id, entry);
                let e = view.entry;
                WhitelistRow {
                    id: e.id,
                    name: e
                        .name
                        .as_ref()
                        .map(|n| match n.mode() {
                            hd2sm_core::bans::NameMode::Exact => n.value().to_owned(),
                            hd2sm_core::bans::NameMode::Contains => format!("*{}*", n.value()),
                        })
                        .unwrap_or_default(),
                    ip: e.ip.map(|ip| ip.to_string()).unwrap_or_default(),
                    ip_hidden: view.ip_hidden,
                    note: e.note,
                    added: super::format::when(e.added_at),
                }
            })
            .collect(),
        Err(error) => return error_page(Some(&me), error.into()),
    };
    let maintenance = match admin.store().server_maintenance(server.id).await {
        Ok(maintenance) => maintenance
            .windows
            .iter()
            .enumerate()
            .map(|(index, window)| ScheduleRow {
                index,
                text: crate::admin::maintenance::window_text(window),
            })
            .collect(),
        Err(error) => return error_page(Some(&me), error.into()),
    };
    let s = &server.settings;
    let optional =
        |d: Option<std::time::Duration>| d.map(|d| d.as_secs().to_string()).unwrap_or_default();
    let policy = &s.policy;
    render(&SettingsPage {
        maintenance,
        port: s.port.get(),
        can_delete: me.can(
            hd2sm_core::rbac::Permission::ServersDelete,
            hd2sm_core::rbac::On::Installation,
        ),
        sudo_active: me
            .session
            .sudo_until
            .is_some_and(|until| until > admin.now()),
        sudo_needs_code: me.user.totp_enabled,
        page: PageMeta::signed_in(&me, &s.name, "/admin/"),
        slug: s.slug.clone(),
        tabs: super::Tabs::of(&me, server.id),
        name: s.name.clone(),
        appeal_hint: s.appeal_hint.clone().unwrap_or_default(),
        rotate: s.announcements.mode == AnnounceMode::Rotate,
        interval_minutes: (s.announcements.interval.as_secs() / 60).max(1),
        messages: s.announcements.messages.join("\n"),
        skip_when_empty: s.announcements.skip_when_empty,
        welcome: s.announcements.welcome.clone(),
        schedules: s
            .schedules
            .iter()
            .enumerate()
            .map(|(index, schedule)| ScheduleRow {
                index,
                text: schedule_text(schedule),
            })
            .collect(),
        days: day_choices(),
        w: WatchdogForm {
            on: policy.watchdog,
            start_attempts: policy.start_attempts,
            start_timeout: policy.start_timeout.as_secs(),
            unresponsive_after: policy.unresponsive_after.as_secs(),
            hang_restart: optional(policy.hang_restart_after),
            cpu_percent: policy
                .cpu_runaway
                .map(|c| format!("{:.0}", c.percent))
                .unwrap_or_default(),
            cpu_seconds: optional(policy.cpu_runaway.map(|c| c.lasting)),
            window_hang: optional(policy.window_hang_after),
            crashes: policy.crash_loop.crashes,
            crash_minutes: (policy.crash_loop.within.as_secs() / 60).max(1),
            stop_grace: policy.stop_grace.as_secs(),
            resume_rotation: policy.resume_rotation,
            skip_trouble_map: policy.skip_trouble_map,
        },
        whitelist,
    })
}
