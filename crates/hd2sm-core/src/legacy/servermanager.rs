//! Reads ServerManager's `config.txt` (`docs/06-legacy-formats.md` part A).
//!
//! The text is already decoded (the caller decodes Windows-1252). Lines are read as ServerManager read
//! them: trimmed of spaces and control characters, `//` lines skipped, section markers matched as
//! case-insensitive prefixes and only where they are valid, `key = value` lines with case-insensitive
//! keys. A value is split at **every** comma (quotes do not protect commas), each item trimmed and one
//! pair of surrounding quotes removed.
//!
//! Where ServerManager refused to start (an integer that does not parse, an empty unquoted list item),
//! this reader goes on and records a note instead, so an import can still show what it found.

use std::path::PathBuf;
use std::time::Duration;

use super::{LegacyConfig, LegacyProfile, LegacyServer, LegacyUser, Source, Switchable};
use crate::access::Side;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ParseError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Top,
    Global,
    Users,
    Servers,
    Server,
    Profile,
}

/// The global section's values, with ServerManager's defaults for missing keys.
struct Global {
    exe: String,
    watchdog: bool,
    messaging: bool,
    interval_seconds: i64,
    forced_messages: bool,
    messages: Vec<String>,
    forced_bans: bool,
    bans: Vec<String>,
}

impl Default for Global {
    fn default() -> Self {
        Self {
            exe: String::new(),
            watchdog: true,
            messaging: true,
            interval_seconds: 300,
            forced_messages: false,
            messages: Vec::new(),
            forced_bans: false,
            bans: Vec::new(),
        }
    }
}

/// A value split into items: at every comma, each trimmed, one pair of surrounding quotes removed.
/// `None` items are empty and unquoted (ServerManager could not load those).
fn items(value: &str) -> Vec<Option<String>> {
    if value.is_empty() {
        return Vec::new();
    }
    value
        .split(',')
        .map(|item| {
            let item = trim(item);
            if item.is_empty() {
                return None;
            }
            let unquoted = if item.len() >= 2 && item.starts_with('"') && item.ends_with('"') {
                &item[1..item.len() - 1]
            } else if item == "\"" {
                ""
            } else {
                item
            };
            Some(unquoted.to_owned())
        })
        .collect()
}

/// Trims spaces and control characters (code ≤ 0x20), as ServerManager did.
fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c <= ' ')
}

/// Decimal, with an optional sign, or `$` hex; within 32 bits.
fn integer(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let value = match digits.strip_prefix('$') {
        Some(hex) => i64::from_str_radix(hex, 16).ok()?,
        None => digits.parse::<i64>().ok()?,
    };
    let value = if negative { -value } else { value };
    i32::try_from(value).ok().map(i64::from)
}

struct Reader {
    notes: Vec<String>,
    line: usize,
}

impl Reader {
    fn note(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.notes.push(format!("line {}: {text}", self.line));
    }

    /// The items of a list value; empty unquoted items are noted and left out.
    fn list(&mut self, key: &str, value: &str) -> Vec<String> {
        let all = items(value);
        if all.iter().any(Option::is_none) {
            self.note(format!(
                "{key}: an empty item without quotes (ServerManager would not have started with this file); left out"
            ));
        }
        all.into_iter().flatten().collect()
    }

    /// Exactly one item, or `None` with a note.
    fn single(&mut self, key: &str, value: &str) -> Option<String> {
        let all = items(value);
        match all.as_slice() {
            [Some(item)] => Some(item.clone()),
            [] | [None] => {
                self.note(format!("{key} has no value; ignored"));
                None
            }
            _ => {
                self.note(format!(
                    "{key} has a comma in its value (ServerManager split it and ignored the key); ignored"
                ));
                None
            }
        }
    }

    fn boolean(&mut self, key: &str, value: &str) -> Option<bool> {
        self.single(key, value)
            .map(|v| v.eq_ignore_ascii_case("true"))
    }

    fn number(&mut self, key: &str, value: &str) -> Option<i64> {
        let text = self.single(key, value)?;
        match integer(&text) {
            Some(n) => Some(n),
            None => {
                self.note(format!(
                    "{key} = {text:?} is not a number (ServerManager would not have started with this file); ignored"
                ));
                None
            }
        }
    }
}

/// Reads a whole `config.txt`.
pub fn parse(text: &str) -> Result<LegacyConfig, ParseError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // A Ctrl-Z ends the file for the old runtime library.
    let text = text.split('\u{1a}').next().unwrap_or("");
    let mut reader = Reader {
        notes: Vec::new(),
        line: 0,
    };
    let mut state = State::Top;
    let mut global = Global::default();
    let mut users = Vec::new();
    let mut servers: Vec<LegacyServer> = Vec::new();
    let mut saw_any_section = false;

    for (index, raw) in text.split('\n').enumerate() {
        reader.line = index + 1;
        let line = trim(raw);
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let marker = |m: &str| lower.starts_with(m);
        let next = match state {
            State::Top if marker("<servermanager>") => Some(State::Global),
            State::Top if marker("<users>") => Some(State::Users),
            State::Top if marker("<servers>") => Some(State::Servers),
            State::Global if marker("</servermanager>") => Some(State::Top),
            State::Users if marker("</users>") => Some(State::Top),
            State::Servers if marker("</servers>") => Some(State::Top),
            State::Servers if marker("<server>") => {
                servers.push(LegacyServer::default());
                Some(State::Server)
            }
            State::Server if marker("</server>") => Some(State::Servers),
            State::Server if marker("<config>") => {
                if let Some(server) = servers.last_mut() {
                    // A missing clanside was 0, which ServerManager wrote as axis.
                    server.profiles.push(LegacyProfile::default());
                }
                Some(State::Profile)
            }
            State::Profile if marker("</config>") => Some(State::Server),
            _ => None,
        };
        if let Some(next) = next {
            saw_any_section = true;
            state = next;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            if line.starts_with('<') {
                reader.note(format!("{line:?} is not valid here; ignored"));
            } else {
                reader.note(format!("{line:?} is not a setting; ignored"));
            }
            continue;
        };
        let key = trim(key).to_ascii_lowercase();
        let value = trim(value);
        if key.is_empty() {
            continue;
        }
        match state {
            State::Top | State::Servers => {}
            State::Global => global_key(&mut reader, &mut global, &key, value),
            State::Users => {
                if key != "user" {
                    reader.note(format!("unknown setting {key:?} among the users; ignored"));
                    continue;
                }
                let all = items(value);
                match all.as_slice() {
                    [Some(name), Some(_password), Some(level)] => match integer(level) {
                        Some(level) => users.push(LegacyUser {
                            name: name.clone(),
                            level: u8::try_from(level.clamp(0, 255)).unwrap_or(0),
                        }),
                        None => reader.note(format!(
                            "user {name:?}: level {level:?} is not a number; ignored"
                        )),
                    },
                    _ => reader
                        .note("a user line needs exactly a name, a password and a level; ignored"),
                }
            }
            State::Server => {
                let Some(server) = servers.last_mut() else {
                    continue;
                };
                match key.as_str() {
                    "name" => {
                        if let Some(v) = reader.single(&key, value) {
                            server.name = v;
                        }
                    }
                    "running" => {
                        if let Some(v) = reader.boolean(&key, value) {
                            server.running = v;
                        }
                    }
                    // Stored by ServerManager but never used.
                    "watchdog" | "messages" => {}
                    "users" => server.users = reader.list(&key, value),
                    "port" => server.port = reader.number(&key, value),
                    "currentconfig" => {
                        if let Some(v) = reader.single(&key, value) {
                            server.current_name = v;
                        }
                    }
                    other => reader.note(format!("unknown server setting {other:?}; ignored")),
                }
            }
            State::Profile => {
                let Some(profile) = servers.last_mut().and_then(|s| s.profiles.last_mut()) else {
                    continue;
                };
                profile_key(&mut reader, profile, &key, value);
            }
        }
    }
    if !saw_any_section {
        return Err(ParseError(
            "this does not look like a ServerManager config.txt (no <ServerManager>, <Users> or <Servers> section)"
                .into(),
        ));
    }

    let mut config = LegacyConfig::new(Source::ServerManager);
    config.exe_path = (!global.exe.trim().is_empty()).then(|| PathBuf::from(global.exe.trim()));
    config.watchdog = global.watchdog;
    config.ban_list = Switchable {
        enabled: global.forced_bans,
        items: global.bans,
    };
    config.messages = Switchable {
        enabled: global.messaging && global.forced_messages,
        items: global.messages,
    };
    config.message_interval = u64::try_from(global.interval_seconds)
        .ok()
        .filter(|s| *s > 0)
        .map(Duration::from_secs);
    config.profile_messages = global.messaging;
    config.users = users;
    config.servers = servers;
    config.reader_notes = reader.notes;
    Ok(config)
}

fn global_key(reader: &mut Reader, global: &mut Global, key: &str, value: &str) {
    match key {
        "hd2dspath" => {
            if let Some(v) = reader.single(key, value) {
                global.exe = v;
            }
        }
        "enablewatchdog" => {
            if let Some(v) = reader.boolean(key, value) {
                global.watchdog = v;
            }
        }
        "enablemessaging" => {
            if let Some(v) = reader.boolean(key, value) {
                global.messaging = v;
            }
        }
        "messaginginterval" => {
            if let Some(v) = reader.number(key, value) {
                global.interval_seconds = v;
            }
        }
        "enableforcedmessages" => {
            if let Some(v) = reader.boolean(key, value) {
                global.forced_messages = v;
            }
        }
        "forcedmessages" => global.messages = reader.list(key, value),
        "enableforcedbanlist" => {
            if let Some(v) = reader.boolean(key, value) {
                global.forced_bans = v;
            }
        }
        "forcedbanlist" => global.bans = reader.list(key, value),
        // The remote-admin listener, the check interval and the never-used reboot settings.
        "serverip" | "serverport" | "watchdoginterval" | "enablereboot" | "rebootinterval" => {}
        other => reader.note(format!("unknown global setting {other:?}; ignored")),
    }
}

fn profile_key(reader: &mut Reader, p: &mut LegacyProfile, key: &str, value: &str) {
    let number_fields: [(&str, &mut Option<i64>); 13] = [
        ("maxclients", &mut p.max_clients),
        ("pointlimit", &mut p.point_limit),
        ("roundlimit", &mut p.round_limit),
        ("roundcount", &mut p.round_count),
        ("respawntime", &mut p.respawn_time),
        ("spawnprotection", &mut p.spawn_protection),
        ("warmup", &mut p.warmup),
        ("inversedamage", &mut p.inverse_damage),
        ("respawnnumber", &mut p.coop_lives),
        ("maxping", &mut p.max_ping),
        ("maxfreq", &mut p.max_freq),
        ("maxinactivity", &mut p.max_inactivity),
        ("voicechat", &mut p.voice_chat),
    ];
    for (name, target) in number_fields {
        if key == name {
            if let Some(v) = reader.number(key, value) {
                *target = Some(v);
            }
            return;
        }
    }
    let bool_fields: [(&str, &mut Option<bool>); 8] = [
        ("friendlyfire", &mut p.friendly_fire),
        ("autoteambalance", &mut p.auto_team_balance),
        ("3rdpersonview", &mut p.third_person_view),
        ("allowcrosshair", &mut p.allow_crosshair),
        ("fallingdmg", &mut p.falling_damage),
        ("allowrespawn", &mut p.allow_respawn),
        ("allowvehicles", &mut p.allow_vehicles),
        ("teamrespawn", &mut p.team_lives),
    ];
    for (name, target) in bool_fields {
        if key == name {
            if let Some(v) = reader.boolean(key, value) {
                *target = Some(v);
            }
            return;
        }
    }
    let text_fields: [(&str, &mut String); 8] = [
        ("name", &mut p.name),
        ("domain", &mut p.domain),
        ("style", &mut p.style),
        ("sessionname", &mut p.session_name),
        ("dificulty", &mut p.difficulty),
        ("password", &mut p.password),
        ("adminpass", &mut p.admin_pass),
        ("clantag", &mut p.clan_tag),
    ];
    for (name, target) in text_fields {
        if key == name {
            if let Some(v) = reader.single(key, value) {
                *target = v;
            }
            return;
        }
    }
    match key {
        "maps" => p.maps = reader.list(key, value),
        "messages" => p.messages = reader.list(key, value),
        "banlist" => p.ban_list = reader.list(key, value),
        "enableautokick" => {
            if let Some(v) = reader.boolean(key, value) {
                p.auto_kick = v;
            }
        }
        "clanside" => {
            if let Some(v) = reader.single(key, value) {
                p.clan_side = if v.eq_ignore_ascii_case("allied") {
                    Side::Allied
                } else {
                    Side::Axis
                };
            }
        }
        "clanreserve" => {}
        "difficulty" => reader.note(
            "\"difficulty\" is not a ServerManager setting (it is spelt \"dificulty\"); ignored",
        ),
        other => reader.note(format!("unknown profile setting {other:?}; ignored")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_split_at_every_comma_and_lose_one_pair_of_quotes() {
        assert_eq!(
            items(r#" "a b" , c,"d" "#),
            [Some("a b".into()), Some("c".into()), Some("d".into())]
        );
        assert_eq!(
            items(r#""one, two""#),
            [Some("\"one".into()), Some("two\"".into())],
            "quotes do not protect commas"
        );
        assert_eq!(items(r#""""#), [Some(String::new())]);
        assert_eq!(items("a,,b"), [Some("a".into()), None, Some("b".into())]);
        assert!(items("").is_empty());
        assert_eq!(integer("$1F"), Some(31));
        assert_eq!(integer("-3"), Some(-3));
        assert_eq!(integer("12x"), None);
        assert_eq!(integer("99999999999"), None);
    }

    #[test]
    fn sections_follow_the_old_state_machine() {
        let text = "\u{feff}// comment\r\n\
            <SERVERMANAGER> trailing text\r\n\
            HD2DSPath = \"D:\\HD2\\HD2DS_SabreSquadron.exe\"\r\n\
            EnableMessaging = false\r\n\
            MessagingInterval = abc\r\n\
            Mystery = 1\r\n\
            </ServerManager>\r\n\
            <Users>\r\n\
            user = \"Admin\",\"secret\",2\r\n\
            user = \"Comma, name\",\"x\",1\r\n\
            </Users>\r\n\
            stray = 1\r\n\
            <Servers>\r\n\
            <Server>\r\n\
            NAME = \"Coop #1\"\r\n\
            port = 11001\r\n\
            currentconfig = \"B\"\r\n\
            <config>\r\n\
            name = \"A\"\r\n\
            difficulty = Hard\r\n\
            <config>\r\n\
            style = Cooperative\r\n\
            </config>\r\n\
            <config>\r\n\
            name = \"B\"\r\n\
            maps = \"MapA\",,\"MapB\"\r\n\
            clanside = Allied\r\n\
            </config>\r\n\
            </Server>\r\n\
            </Servers>\r\n";
        let config = parse(text).unwrap();
        assert_eq!(
            config.exe_path,
            Some(PathBuf::from("D:\\HD2\\HD2DS_SabreSquadron.exe"))
        );
        assert!(!config.profile_messages);
        assert_eq!(config.users.len(), 1, "the comma split the second user");
        let server = &config.servers[0];
        assert_eq!(server.name, "Coop #1");
        assert_eq!(server.port, Some(11001));
        assert_eq!(
            server.profiles.len(),
            2,
            "a <config> inside <config> is ignored"
        );
        assert_eq!(server.profiles[0].name, "A");
        assert_eq!(server.profiles[0].style, "Cooperative");
        assert_eq!(server.profiles[1].maps, ["MapA", "MapB"]);
        assert_eq!(server.profiles[1].clan_side, Side::Allied);
        assert_eq!(server.current(), Some(1));
        let notes = config.reader_notes.join("\n").to_lowercase();
        for expected in [
            "messaginginterval",
            "\"mystery\"",
            "exactly a name",
            "spelt \"dificulty\"",
            "<config>",
            "empty item",
        ] {
            assert!(notes.contains(expected), "{expected} in {notes}");
        }
        assert!(
            !notes.contains("stray"),
            "top-level keys are ignored silently"
        );
        assert!(parse("just text\n").is_err());
    }
}
