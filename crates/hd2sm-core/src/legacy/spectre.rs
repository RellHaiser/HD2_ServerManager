//! Reads spectre's `hd2_server_config.json` (`docs/06-legacy-formats.md` part B).
//!
//! The schema follows spectre's: the same required fields, the same defaults for missing ones (a profile
//! may be `{}`; its rotation is then `["Alps3"]`), `banList` accepted for `ban_list`, unknown fields
//! ignored, `null` refused. Where spectre silently fell back to its defaults for a file it could not read,
//! this reader stops with the error instead.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use super::{LegacyConfig, LegacyProfile, LegacyServer, LegacyUser, Source, Switchable};
use crate::access::Side;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ParseError(pub String);

#[derive(Deserialize)]
struct File {
    server_manager: Manager,
    users: Vec<User>,
    servers: Vec<Server>,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct Manager {
    enable_watchdog: bool,
    enable_forced_ban_list: bool,
    forced_ban_list: Vec<String>,
    #[serde(default)]
    enable_automated_announcements: bool,
    #[serde(default)]
    automated_announcements: Vec<String>,
    #[serde(default)]
    automated_announcement_interval_minutes: u32,
    #[serde(default = "yes")]
    use_global_announcements: bool,
}

#[derive(Deserialize)]
struct User {
    username: String,
    #[allow(dead_code)]
    password: String,
    privilege_level: u8,
}

#[derive(Deserialize)]
struct Server {
    name: String,
    running: bool,
    #[allow(dead_code)]
    watchdog: bool,
    #[allow(dead_code)]
    messages: bool,
    users: Vec<String>,
    port: u16,
    use_sabre_squadron: bool,
    #[serde(default)]
    hd2ds_path: String,
    #[serde(default)]
    hd2ds_sabresquadron_path: String,
    current_config: String,
    configs: Vec<Config>,
    #[serde(default)]
    enable_automated_announcements: bool,
    #[serde(default)]
    automated_announcements: Vec<String>,
    #[serde(default)]
    automated_announcement_interval_minutes: u32,
}

#[derive(Deserialize)]
#[serde(default)]
struct Config {
    name: String,
    domain: String,
    style: String,
    session_name: String,
    max_clients: u8,
    point_limit: u8,
    round_limit: u8,
    round_count: u8,
    respawn_time: u16,
    spawn_protection: u8,
    warmup: u8,
    inverse_damage: u8,
    friendly_fire: bool,
    auto_team_balance: bool,
    third_person_view: bool,
    allow_crosshair: bool,
    falling_dmg: bool,
    allow_respawn: bool,
    allow_vehicles: bool,
    difficulty: String,
    respawn_number: i32,
    team_respawn: bool,
    password: String,
    admin_pass: String,
    max_ping: u16,
    max_freq: u16,
    max_inactivity: u16,
    voice_chat: u8,
    maps: Vec<String>,
    messages: Vec<String>,
    #[serde(alias = "banList")]
    ban_list: Vec<String>,
    enable_whitelist: bool,
    whitelist: Vec<String>,
    enable_auto_kick: bool,
    clan_tag: String,
    clan_side: String,
}

impl Default for Config {
    /// spectre's defaults for a profile.
    fn default() -> Self {
        Self {
            name: String::new(),
            domain: "Internet".into(),
            style: "Objectives".into(),
            session_name: "A Spectre Session".into(),
            max_clients: 32,
            point_limit: 0,
            round_limit: 5,
            round_count: 3,
            respawn_time: 3,
            spawn_protection: 5,
            warmup: 10,
            inverse_damage: 100,
            friendly_fire: true,
            auto_team_balance: true,
            third_person_view: false,
            allow_crosshair: true,
            falling_dmg: true,
            allow_respawn: false,
            allow_vehicles: true,
            difficulty: "Hard".into(),
            respawn_number: 0,
            team_respawn: true,
            password: String::new(),
            admin_pass: String::new(),
            max_ping: 0,
            max_freq: 50,
            max_inactivity: 0,
            voice_chat: 0,
            maps: vec!["Alps3".into()],
            messages: Vec::new(),
            ban_list: Vec::new(),
            enable_whitelist: false,
            whitelist: Vec::new(),
            enable_auto_kick: false,
            clan_tag: String::new(),
            clan_side: "axis".into(),
        }
    }
}

impl From<Config> for LegacyProfile {
    fn from(c: Config) -> Self {
        Self {
            name: c.name,
            domain: c.domain,
            style: c.style,
            session_name: c.session_name,
            max_clients: Some(c.max_clients.into()),
            point_limit: Some(c.point_limit.into()),
            round_limit: Some(c.round_limit.into()),
            round_count: Some(c.round_count.into()),
            respawn_time: Some(c.respawn_time.into()),
            spawn_protection: Some(c.spawn_protection.into()),
            warmup: Some(c.warmup.into()),
            inverse_damage: Some(c.inverse_damage.into()),
            friendly_fire: Some(c.friendly_fire),
            auto_team_balance: Some(c.auto_team_balance),
            third_person_view: Some(c.third_person_view),
            allow_crosshair: Some(c.allow_crosshair),
            falling_damage: Some(c.falling_dmg),
            allow_respawn: Some(c.allow_respawn),
            allow_vehicles: Some(c.allow_vehicles),
            difficulty: c.difficulty,
            coop_lives: Some(c.respawn_number.into()),
            team_lives: Some(c.team_respawn),
            password: c.password,
            admin_pass: c.admin_pass,
            max_ping: Some(c.max_ping.into()),
            max_freq: Some(c.max_freq.into()),
            max_inactivity: Some(c.max_inactivity.into()),
            voice_chat: Some(c.voice_chat.into()),
            maps: c.maps,
            messages: c.messages,
            ban_list: c.ban_list,
            auto_kick: c.enable_auto_kick,
            clan_tag: c.clan_tag,
            clan_side: if c.clan_side.trim().eq_ignore_ascii_case("allied") {
                Side::Allied
            } else {
                Side::Axis
            },
            whitelist: Switchable {
                enabled: c.enable_whitelist,
                items: c.whitelist,
            },
        }
    }
}

/// spectre's interval: anything below one minute counts as one.
fn minutes(value: u32) -> Duration {
    Duration::from_secs(u64::from(value.max(1)) * 60)
}

/// A path as spectre used it: surrounding quotes removed.
fn path(text: &str) -> Option<PathBuf> {
    let text = text.trim().trim_matches('"').trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Reads a whole `hd2_server_config.json`.
pub fn parse(text: &str) -> Result<LegacyConfig, ParseError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: File = serde_json::from_str(text).map_err(|e| {
        ParseError(format!(
            "not a spectre hd2_server_config.json spectre could read: {e}"
        ))
    })?;
    let mut config = LegacyConfig::new(Source::Spectre);
    let m = file.server_manager;
    config.watchdog = m.enable_watchdog;
    config.ban_list = Switchable {
        enabled: m.enable_forced_ban_list,
        items: m.forced_ban_list,
    };
    config.messages = Switchable {
        enabled: m.enable_automated_announcements && m.use_global_announcements,
        items: m.automated_announcements,
    };
    config.message_interval = Some(minutes(m.automated_announcement_interval_minutes));
    config.users = file
        .users
        .into_iter()
        .map(|u| LegacyUser {
            name: u.username,
            level: u.privilege_level,
        })
        .collect();
    for s in file.servers {
        let exe = if s.use_sabre_squadron {
            path(&s.hd2ds_sabresquadron_path)
        } else {
            path(&s.hd2ds_path)
        };
        config.servers.push(LegacyServer {
            name: s.name,
            running: s.running,
            port: Some(s.port.into()),
            exe_path: exe,
            users: s.users,
            messages: Switchable {
                enabled: s.enable_automated_announcements && !m.use_global_announcements,
                items: s.automated_announcements,
            },
            message_interval: (!m.use_global_announcements)
                .then(|| minutes(s.automated_announcement_interval_minutes)),
            profiles: s.configs.into_iter().map(LegacyProfile::from).collect(),
            current_name: s.current_config,
        });
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_aliases_and_refusals() {
        let text = r#"{
          "server_manager": { "enable_watchdog": true, "enable_forced_ban_list": false, "forced_ban_list": [], "unknown": 1 },
          "users": [],
          "servers": [{
            "name": "S", "running": true, "watchdog": false, "messages": false, "users": [], "port": 11001,
            "use_sabre_squadron": false, "hd2ds_path": "\"D:\\HD2\\HD2DS.exe\"",
            "current_config": "", "configs": [{}, { "name": "B", "banList": ["192.0.2.1"], "clan_side": "Allied" }]
          }]
        }"#;
        let config = parse(text).unwrap();
        assert_eq!(
            config.message_interval,
            Some(Duration::from_secs(60)),
            "a missing interval is 0, which spectre ran as 1 minute"
        );
        let server = &config.servers[0];
        assert_eq!(server.exe_path, Some(PathBuf::from("D:\\HD2\\HD2DS.exe")));
        let empty = &server.profiles[0];
        assert_eq!(empty.maps, ["Alps3"]);
        assert_eq!(empty.max_clients, Some(32));
        assert_eq!(empty.session_name, "A Spectre Session");
        assert_eq!(
            server.current(),
            Some(0),
            "an empty name matches the unnamed profile"
        );
        assert_eq!(server.profiles[1].ban_list, ["192.0.2.1"]);
        assert_eq!(server.profiles[1].clan_side, Side::Allied);

        let null = text.replace("\"port\": 11001", "\"port\": null");
        assert!(parse(&null).is_err(), "null is refused");
        let missing = text.replace("\"enable_watchdog\": true, ", "");
        assert!(parse(&missing).is_err(), "required fields");
        let both = text.replace(
            "\"banList\": [\"192.0.2.1\"]",
            "\"banList\": [], \"ban_list\": []",
        );
        assert!(parse(&both).is_err(), "both spellings at once");
    }
}
