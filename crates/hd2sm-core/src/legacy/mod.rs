//! Importing ServerManager and spectre configurations (`docs/02-plan.md` §14, Phase 3d).
//!
//! Each format has a reader ([`servermanager`], [`spectre`]) that turns the file into a [`LegacyConfig`]:
//! what the old tool kept, in its own terms. [`plan`] then turns that into an [`ImportPlan`]: the
//! servers, profiles, announcements, bans, whitelists and accounts hd2sm would create, with a note for
//! everything changed, skipped or worth checking. `hd2sm import` prints the plan and, unless it is a dry
//! run, writes it.
//!
//! Reading the formats is interoperability (§3.3): the readers follow the formats as described in
//! `docs/06-legacy-formats.md` (written from the old tools' readers), not their code.
//!
//! The import keeps what the old tool did, not just what the file says:
//! - ServerManager: `running` is the desired state; ban entries need `IP:>comment` (a bare IP never
//!   matched there, so it is left out); clan auto-kick was enforced; the active profile's messages went
//!   out with the global ones, all at once, every `MessagingInterval` seconds.
//! - spectre: `running` is only a snapshot, so imported servers stay stopped; bare IPs were enforced;
//!   whitelists hold IP addresses; accounts, clan settings and profile messages were stored but never
//!   used, so they are not imported (a note says so).
//!
//! What is never imported: the old tools' passwords for their own accounts (accounts are created
//! without one and get a set-password link), the remote-admin listener settings, and ban lists that were
//! switched off (they are counted in a note).

pub mod servermanager;
pub mod spectre;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::access::{ClanMode, Side, WhitelistDraft};
use crate::bans::{BanDraft, BanScope, IpRange, parse_legacy_entry};
use crate::config::{AnnounceMode, Announcements};
use crate::console::{MapName, Password, SessionName};
use crate::model::{
    DesiredState, Difficulty, Domain, ExeKind, GamePort, Profile, Style, VoiceCodec,
};
use crate::rbac::Role;
use crate::rules::{Severity, check_profile};

/// Which tool a configuration came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    ServerManager,
    Spectre,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::ServerManager => "ServerManager",
            Self::Spectre => "spectre",
        }
    }
}

/// A list that the old tool could switch on and off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Switchable<T> {
    pub enabled: bool,
    pub items: Vec<T>,
}

/// An account of the old tool. Its password is never imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyUser {
    pub name: String,
    /// 1 = user, 2 = admin (both tools).
    pub level: u8,
}

/// One profile (ServerManager `<config>`, spectre `ServerConfig`), values as the file holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyProfile {
    pub name: String,
    pub domain: String,
    pub style: String,
    pub session_name: String,
    pub max_clients: Option<i64>,
    pub point_limit: Option<i64>,
    pub round_limit: Option<i64>,
    pub round_count: Option<i64>,
    pub respawn_time: Option<i64>,
    pub spawn_protection: Option<i64>,
    pub warmup: Option<i64>,
    pub inverse_damage: Option<i64>,
    pub friendly_fire: Option<bool>,
    pub auto_team_balance: Option<bool>,
    pub third_person_view: Option<bool>,
    pub allow_crosshair: Option<bool>,
    pub falling_damage: Option<bool>,
    pub allow_respawn: Option<bool>,
    pub allow_vehicles: Option<bool>,
    pub difficulty: String,
    pub coop_lives: Option<i64>,
    pub team_lives: Option<bool>,
    pub password: String,
    pub admin_pass: String,
    pub max_ping: Option<i64>,
    pub max_freq: Option<i64>,
    pub max_inactivity: Option<i64>,
    /// The old tools' voice chat number (0 = off).
    pub voice_chat: Option<i64>,
    pub maps: Vec<String>,
    pub messages: Vec<String>,
    /// `IP:>comment` (or bare `IP`) entries.
    pub ban_list: Vec<String>,
    pub auto_kick: bool,
    pub clan_tag: String,
    pub clan_side: Side,
    /// `IP:>comment` (or bare `IP`) entries (spectre).
    pub whitelist: Switchable<String>,
}

impl Default for LegacyProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            domain: String::new(),
            style: String::new(),
            session_name: String::new(),
            max_clients: None,
            point_limit: None,
            round_limit: None,
            round_count: None,
            respawn_time: None,
            spawn_protection: None,
            warmup: None,
            inverse_damage: None,
            friendly_fire: None,
            auto_team_balance: None,
            third_person_view: None,
            allow_crosshair: None,
            falling_damage: None,
            allow_respawn: None,
            allow_vehicles: None,
            difficulty: String::new(),
            coop_lives: None,
            team_lives: None,
            password: String::new(),
            admin_pass: String::new(),
            max_ping: None,
            max_freq: None,
            max_inactivity: None,
            voice_chat: None,
            maps: Vec::new(),
            messages: Vec::new(),
            ban_list: Vec::new(),
            auto_kick: false,
            clan_tag: String::new(),
            clan_side: Side::Axis,
            whitelist: Switchable::default(),
        }
    }
}

/// One server of the old tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyServer {
    pub name: String,
    /// ServerManager: the desired state (started with the service). spectre: a snapshot only.
    pub running: bool,
    pub port: Option<i64>,
    /// The server's exe, when the file says which (spectre).
    pub exe_path: Option<PathBuf>,
    /// Names of the old tool's accounts allowed on this server.
    pub users: Vec<String>,
    /// The server's own announcements (spectre, when it did not use the global list).
    pub messages: Switchable<String>,
    pub message_interval: Option<Duration>,
    pub profiles: Vec<LegacyProfile>,
    /// The active profile's name (matched exactly).
    pub current_name: String,
}

impl LegacyServer {
    /// The active profile: the first whose name matches exactly.
    pub fn current(&self) -> Option<usize> {
        self.profiles
            .iter()
            .position(|p| p.name == self.current_name)
    }
}

/// Everything an old configuration holds that hd2sm can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyConfig {
    pub source: Source,
    /// The one exe all servers used (ServerManager).
    pub exe_path: Option<PathBuf>,
    /// The global crash watchdog.
    pub watchdog: bool,
    pub ban_list: Switchable<String>,
    /// Announcements for every server (enabled only when the old tool sent them).
    pub messages: Switchable<String>,
    pub message_interval: Option<Duration>,
    /// The active profile's messages were sent too (ServerManager with messaging on).
    pub profile_messages: bool,
    pub users: Vec<LegacyUser>,
    pub servers: Vec<LegacyServer>,
    /// What the reader noticed (ignored lines, values it could not read).
    pub reader_notes: Vec<String>,
}

impl LegacyConfig {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            exe_path: None,
            watchdog: true,
            ban_list: Switchable::default(),
            messages: Switchable::default(),
            message_interval: None,
            profile_messages: false,
            users: Vec::new(),
            servers: Vec::new(),
            reader_notes: Vec::new(),
        }
    }
}

/// How much a note matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoteLevel {
    /// Changed on the way in, or worth knowing.
    Info,
    /// Probably needs a look after the import.
    Warning,
    /// Left out.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub level: NoteLevel,
    /// Where: "server Coop #1", "server Coop #1, profile Main", "global ban list".
    pub place: String,
    pub text: String,
}

/// A server as hd2sm would create it.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedServer {
    pub slug: String,
    pub name: String,
    pub port: GamePort,
    pub exe: ExeKind,
    pub game_dir: PathBuf,
    pub desired: DesiredState,
    pub watchdog: bool,
    pub announcements: Announcements,
    pub profiles: Vec<Profile>,
    /// Index into `profiles`.
    pub active: Option<usize>,
    /// The server's bans; their scope is set to the server when it is written.
    pub bans: Vec<BanDraft>,
    pub whitelist: Vec<WhitelistDraft>,
}

/// An account hd2sm would create (without a password).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedUser {
    pub username: String,
    /// Roles on servers of the plan (indexes into [`ImportPlan::servers`]).
    pub roles: Vec<(Role, usize)>,
}

/// What an import would create.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
    pub source: Source,
    pub servers: Vec<PlannedServer>,
    pub global_bans: Vec<BanDraft>,
    pub users: Vec<PlannedUser>,
    pub notes: Vec<Note>,
}

/// A URL name from a server name: lower-case letters and digits, other runs become one dash, at most 34
/// characters (room for a `-n` suffix); `server` if nothing is left. `taken` names get `-2`, `-3`, ….
pub fn slug_for(name: &str, taken: &BTreeSet<String>) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.truncate(34);
    let slug = slug.trim_end_matches('-').to_owned();
    let base = if slug.is_empty() {
        "server".to_owned()
    } else {
        slug
    };
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or(base)
}

/// Collects notes for one place.
struct Notes<'a> {
    notes: &'a mut Vec<Note>,
    place: String,
}

impl Notes<'_> {
    fn add(&mut self, level: NoteLevel, text: impl Into<String>) {
        self.notes.push(Note {
            level,
            place: self.place.clone(),
            text: text.into(),
        });
    }
}

fn number(value: Option<i64>, field: &str, n: &mut Notes<'_>) -> Option<u16> {
    let value = value?;
    match u16::try_from(value) {
        Ok(v) => Some(v),
        Err(_) => {
            n.add(
                NoteLevel::Warning,
                format!("{field} {value} is out of range; hd2sm's default kept"),
            );
            None
        }
    }
}

/// A profile from the old tool's values; `None` (with notes) when it cannot be used.
fn profile(source: Source, p: &LegacyProfile, n: &mut Notes<'_>) -> Option<Profile> {
    let style = match p.style.trim().to_ascii_lowercase().as_str() {
        "deathmatch" => Style::Deathmatch,
        "occupation" => Style::Occupation,
        "objectives" => Style::Objectives,
        "cooperative" | "coop" => Style::Cooperative,
        other => {
            n.add(
                NoteLevel::Skipped,
                format!("unknown style {other:?}; profile left out"),
            );
            return None;
        }
    };
    let session_name = match SessionName::new(p.session_name.trim()) {
        Ok(name) => name,
        Err(error) => {
            n.add(
                NoteLevel::Skipped,
                format!(
                    "session name {:?} cannot be typed into the server ({error}); profile left out",
                    p.session_name
                ),
            );
            return None;
        }
    };
    let mut rotation = Vec::new();
    for map in &p.maps {
        let map = map.trim();
        if map.starts_with('<') && map.ends_with('>') {
            n.add(
                NoteLevel::Warning,
                format!("{map:?} is a map list heading, not a map; left out of the rotation"),
            );
            continue;
        }
        match MapName::new(map) {
            Ok(map) => rotation.push(map),
            Err(error) => n.add(
                NoteLevel::Warning,
                format!("map {map:?} left out of the rotation ({error})"),
            ),
        }
    }
    let name = if p.name.trim().is_empty() {
        "Imported".to_owned()
    } else {
        p.name.trim().to_owned()
    };
    let mut profile = Profile::new(name, session_name, style, rotation);
    profile.domain = match p.domain.trim().to_ascii_lowercase().as_str() {
        "" | "internet" => Domain::Internet,
        "local" | "lan" => {
            n.add(
                NoteLevel::Warning,
                "domain local: a LAN server, hosting on UDP 31567–31568 whatever its port; only one can \
                 run on a computer",
            );
            Domain::Local
        }
        other => {
            n.add(
                NoteLevel::Warning,
                format!("unknown domain {other:?}; internet used"),
            );
            Domain::Internet
        }
    };
    let numbers: [(&str, Option<i64>, &mut u16); 11] = [
        ("max clients", p.max_clients, &mut profile.max_clients),
        ("point limit", p.point_limit, &mut profile.point_limit),
        ("round limit", p.round_limit, &mut profile.round_limit),
        ("round count", p.round_count, &mut profile.round_count),
        ("respawn time", p.respawn_time, &mut profile.respawn_time),
        (
            "spawn protection",
            p.spawn_protection,
            &mut profile.spawn_protection,
        ),
        ("warm-up", p.warmup, &mut profile.warmup),
        (
            "inverse damage",
            p.inverse_damage,
            &mut profile.inverse_damage,
        ),
        ("max ping", p.max_ping, &mut profile.max_ping),
        ("max freq", p.max_freq, &mut profile.max_freq),
        (
            "max inactivity",
            p.max_inactivity,
            &mut profile.max_inactivity,
        ),
    ];
    for (field, value, target) in numbers {
        if let Some(v) = number(value, field, n) {
            *target = v;
        }
    }
    match p.coop_lives {
        // No limit, as the official launcher writes it (`cooplives -1`).
        Some(lives) if lives < 0 => profile.coop_lives = -1,
        Some(0) if source == Source::Spectre && style == Style::Cooperative => {
            profile.coop_lives = -1;
            n.add(
                NoteLevel::Info,
                "cooperative lives 0: spectre meant no limit (it sent -1); kept as no limit",
            );
        }
        other => {
            if let Some(v) = number(other, "cooperative lives", n) {
                profile.coop_lives = i16::try_from(v).unwrap_or(i16::MAX);
            }
        }
    }
    let flags: [(Option<bool>, &mut bool); 8] = [
        (p.friendly_fire, &mut profile.friendly_fire),
        (p.auto_team_balance, &mut profile.auto_team_balance),
        (p.third_person_view, &mut profile.third_person_view),
        (p.allow_crosshair, &mut profile.allow_crosshair),
        (p.falling_damage, &mut profile.falling_damage),
        (p.allow_respawn, &mut profile.allow_respawn),
        (p.allow_vehicles, &mut profile.allow_vehicles),
        (p.team_lives, &mut profile.team_lives),
    ];
    for (value, target) in flags {
        if let Some(v) = value {
            *target = v;
        }
    }
    profile.coop_difficulty = match p
        .difficulty
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '_'], "")
        .as_str()
    {
        "" | "hard" => Difficulty::Hard,
        "easy" => Difficulty::Easy,
        "normal" => Difficulty::Normal,
        "veryhard" => Difficulty::VeryHard,
        other => {
            n.add(
                NoteLevel::Warning,
                format!("unknown difficulty {other:?}; hard used"),
            );
            Difficulty::Hard
        }
    };
    profile.voice_chat = match p.voice_chat.unwrap_or(0) {
        0 => VoiceCodec::None,
        code => match u8::try_from(code)
            .ok()
            .and_then(VoiceCodec::from_legacy_index)
        {
            Some(codec) => codec,
            None => {
                n.add(
                    NoteLevel::Warning,
                    format!("unknown voice chat setting {code}; off"),
                );
                VoiceCodec::None
            }
        },
    };
    for (value, target, label) in [
        (&p.password, &mut profile.password, "password"),
        (&p.admin_pass, &mut profile.admin_pass, "admin password"),
    ] {
        if value.is_empty() {
            continue;
        }
        match Password::new(value.clone()) {
            Ok(password) => *target = Some(password),
            Err(error) => n.add(
                NoteLevel::Warning,
                format!("the {label} cannot be typed into the server ({error}); left empty"),
            ),
        }
    }
    if p.auto_kick {
        match source {
            Source::Spectre => n.add(
                NoteLevel::Info,
                "clan auto-kick settings left out: spectre stored them but never used them",
            ),
            Source::ServerManager => {
                let clan = ClanMode {
                    tag: p.clan_tag.trim().to_owned(),
                    side: p.clan_side,
                    grace_seconds: crate::access::CLAN_GRACE_DEFAULT,
                };
                match clan.check() {
                    Ok(()) => {
                        n.add(
                            NoteLevel::Warning,
                            format!(
                                "clan mode imported ({} on {}, tag matched ignoring case, players warned before a kick); check that this is the side the clan plays: how ServerManager compared sides is unclear",
                                clan.tag,
                                clan.side.label()
                            ),
                        );
                        profile.clan = Some(clan);
                    }
                    Err(error) => n.add(
                        NoteLevel::Skipped,
                        format!("clan auto-kick left out ({error})"),
                    ),
                }
            }
        }
    }
    if p.whitelist.enabled {
        profile.whitelist_only = true;
    }
    let errors: Vec<String> = check_profile(&profile)
        .into_iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| format!("{:?}: {}", issue.field, issue.message))
        .collect();
    if !errors.is_empty() {
        n.add(
            NoteLevel::Skipped,
            format!(
                "profile left out; it breaks the game's rules: {}",
                errors.join("; ")
            ),
        );
        return None;
    }
    Some(profile)
}

/// The IP bans of a legacy ban list. ServerManager only matched `IP:>comment` entries, so a bare IP is
/// left out of its imports; spectre matched both.
fn bans(
    source: Source,
    entries: &[String],
    scope: BanScope,
    file: &str,
    n: &mut Notes<'_>,
) -> Vec<BanDraft> {
    let mut seen = BTreeSet::new();
    let mut drafts = Vec::new();
    let mut inert = 0;
    for entry in entries {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if source == Source::ServerManager && !entry.contains(":>") {
            inert += 1;
            continue;
        }
        match parse_legacy_entry(entry) {
            Some(parsed) => {
                if seen.insert(parsed.ip) {
                    drafts.push(BanDraft::from_legacy(&parsed, scope, file));
                }
            }
            None => n.add(
                NoteLevel::Skipped,
                format!("ban entry {entry:?} is not an IP address; left out"),
            ),
        }
    }
    if inert > 0 {
        n.add(
            NoteLevel::Skipped,
            format!(
                "{inert} ban entries without \":>\" left out: ServerManager never matched them"
            ),
        );
    }
    drafts
}

/// spectre whitelist entries: `IP` or `IP:>comment`.
fn whitelist(entries: &[String], n: &mut Notes<'_>) -> Vec<WhitelistDraft> {
    let mut drafts = Vec::new();
    for entry in entries {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match parse_legacy_entry(entry) {
            Some(parsed) => drafts.push(WhitelistDraft {
                name: None,
                ip: Some(IpRange::single(parsed.ip)),
                note: parsed
                    .comment
                    .unwrap_or_else(|| "imported".into())
                    .chars()
                    .take(crate::access::NOTE_MAX_LEN)
                    .collect(),
            }),
            None => n.add(
                NoteLevel::Skipped,
                format!("whitelist entry {entry:?} is not an IP address; left out"),
            ),
        }
    }
    drafts
}

/// An exe path's folder and file name. The old managers ran on Windows, so their files hold Windows
/// paths: where `Path` splits only on `/` (Unix), `\` separates too.
fn folder_and_file(exe: &Path) -> (Option<PathBuf>, Option<String>) {
    #[cfg(windows)]
    {
        (
            exe.parent().map(PathBuf::from),
            exe.file_name().map(|f| f.to_string_lossy().into_owned()),
        )
    }
    #[cfg(not(windows))]
    {
        let text = exe.to_string_lossy();
        let text = text.trim_end_matches(['\\', '/']);
        match text.rfind(['\\', '/']) {
            Some(at) => {
                // A root (`C:\`, `\`) keeps its separator, as `Path::parent` keeps it on Windows.
                let folder = &text[..at];
                let folder = if folder.is_empty() || folder.ends_with(':') {
                    &text[..=at]
                } else {
                    folder
                };
                (Some(PathBuf::from(folder)), Some(text[at + 1..].to_owned()))
            }
            None if text.is_empty() => (None, None),
            None => (Some(PathBuf::new()), Some(text.to_owned())),
        }
    }
}

/// Turns an old configuration into what hd2sm would create. `existing_slugs` and `existing_ports` (game
/// port blocks) are the servers hd2sm already has; an import never changes them. `file` names the source
/// in ban reasons.
pub fn plan(
    config: &LegacyConfig,
    file: &str,
    existing_slugs: &BTreeSet<String>,
    existing_ports: &[(u16, u16)],
) -> ImportPlan {
    let source = config.source;
    let mut notes: Vec<Note> = config
        .reader_notes
        .iter()
        .map(|text| Note {
            level: NoteLevel::Warning,
            place: "file".into(),
            text: text.clone(),
        })
        .collect();
    let mut taken = existing_slugs.clone();
    let mut ports: Vec<(u16, u16)> = existing_ports.to_vec();
    let mut servers = Vec::new();
    let mut index_of_old = Vec::new();

    let global_bans = {
        let mut n = Notes {
            notes: &mut notes,
            place: "global ban list".into(),
        };
        if config.ban_list.enabled {
            bans(
                source,
                &config.ban_list.items,
                BanScope::Global,
                file,
                &mut n,
            )
        } else {
            if !config.ban_list.items.is_empty() {
                n.add(
                    NoteLevel::Skipped,
                    format!(
                        "{} entries left out: the list was switched off",
                        config.ban_list.items.len()
                    ),
                );
            }
            Vec::new()
        }
    };

    for old in &config.servers {
        let mut n = Notes {
            notes: &mut notes,
            place: format!("server {}", old.name.trim()),
        };
        let port = old
            .port
            .and_then(|p| u16::try_from(p).ok())
            .and_then(|p| GamePort::new(p).ok());
        let Some(port) = port else {
            n.add(
                NoteLevel::Skipped,
                format!(
                    "port {:?} is not a usable game port; server left out",
                    old.port
                ),
            );
            index_of_old.push(None);
            continue;
        };
        let range = (port.get(), port.get().saturating_add(3));
        if ports.iter().any(|(a, b)| range.0 <= *b && *a <= range.1) {
            n.add(
                NoteLevel::Skipped,
                format!(
                    "ports {}-{} overlap a server hd2sm already has (or an earlier one in this file); server left out",
                    range.0, range.1
                ),
            );
            index_of_old.push(None);
            continue;
        }
        let exe_path = old.exe_path.clone().or_else(|| config.exe_path.clone());
        let (game_dir, exe_file) = match &exe_path {
            Some(path) => folder_and_file(path),
            None => (None, None),
        };
        let game_dir = game_dir.filter(|d| !d.as_os_str().is_empty());
        let Some(game_dir) = game_dir else {
            n.add(
                NoteLevel::Skipped,
                "the file does not say where the server's exe is; server left out (add it with `hd2sm server add`)",
            );
            index_of_old.push(None);
            continue;
        };
        let exe = match exe_file.map(|f| f.to_ascii_lowercase()) {
            Some(file) if file == "hd2ds.exe" => ExeKind::Hd2,
            _ => ExeKind::SabreSquadron,
        };
        let mut name: String = old.name.trim().chars().take(64).collect();
        if name.is_empty() {
            name = format!("Server {}", port.get());
        }
        let slug = slug_for(&name, &taken);
        taken.insert(slug.clone());
        ports.push(range);

        let current = old.current();
        if current.is_none() && !old.profiles.is_empty() {
            n.add(
                NoteLevel::Warning,
                format!(
                    "no profile is named {:?} (the active one); the first usable profile is made active",
                    old.current_name
                ),
            );
        }
        let mut profiles = Vec::new();
        let mut kept = Vec::new();
        let mut server_bans = Vec::new();
        let mut server_whitelist = Vec::new();
        let mut profile_names = BTreeSet::new();
        for (i, p) in old.profiles.iter().enumerate() {
            let mut n = Notes {
                notes: &mut notes,
                place: format!("server {name}, profile {}", p.name.trim()),
            };
            if let Some(mut profile) = profile(source, p, &mut n) {
                // Profile names are unique per server in hd2sm.
                let base = profile.name.clone();
                let mut k = 2;
                while !profile_names.insert(profile.name.to_lowercase()) {
                    profile.name = format!("{base} ({k})");
                    k += 1;
                }
                profiles.push(profile);
                kept.push(i);
            }
            // Every profile's ban list becomes the server's bans; whitelists merge into the server's.
            let before = server_bans.len();
            server_bans.extend(bans(source, &p.ban_list, BanScope::Global, file, &mut n));
            if server_bans.len() > before && Some(i) != current {
                n.add(
                    NoteLevel::Info,
                    "this profile's bans become the server's bans (the old tool enforced only the active profile's)",
                );
            }
            if source == Source::Spectre {
                server_whitelist.extend(whitelist(&p.whitelist.items, &mut n));
            }
            if source == Source::Spectre && !p.messages.is_empty() {
                n.add(
                    NoteLevel::Info,
                    "profile messages left out: spectre stored them but never sent them",
                );
            }
        }
        let mut n = Notes {
            notes: &mut notes,
            place: format!("server {name}"),
        };
        let active = current
            .and_then(|current| kept.iter().position(|i| *i == current))
            .or(if profiles.is_empty() { None } else { Some(0) });
        if profiles.is_empty() {
            n.add(
                NoteLevel::Warning,
                "no usable profile: the server is created stopped, without one",
            );
        }

        let mut announcements = Announcements {
            mode: match source {
                Source::ServerManager => AnnounceMode::Burst,
                Source::Spectre => AnnounceMode::Rotate,
            },
            ..Announcements::default()
        };
        let mut lists: Vec<&[String]> = Vec::new();
        if config.messages.enabled {
            lists.push(&config.messages.items);
        }
        if old.messages.enabled {
            lists.push(&old.messages.items);
        }
        if config.profile_messages
            && let Some(current) = current.and_then(|c| old.profiles.get(c))
        {
            lists.push(&current.messages);
        }
        for message in lists.into_iter().flatten() {
            let message = message.trim();
            if !message.is_empty() && !announcements.messages.iter().any(|m| m == message) {
                announcements.messages.push(message.to_owned());
            }
        }
        if let Some(interval) = old.message_interval.or(config.message_interval) {
            announcements.interval =
                interval.clamp(Duration::from_secs(60), Duration::from_secs(86_400));
        }

        let desired = if source == Source::ServerManager && old.running && active.is_some() {
            n.add(
                NoteLevel::Info,
                "was set to run: hd2sm starts it once `hd2sm run` is running (stop the old tool first)",
            );
            DesiredState::Running
        } else {
            DesiredState::Stopped
        };
        let mut unique = BTreeSet::new();
        server_bans.retain(|b: &BanDraft| unique.insert(b.ip.map(|ip| ip.to_string())));
        servers.push(PlannedServer {
            slug,
            name,
            port,
            exe,
            game_dir,
            desired,
            watchdog: config.watchdog,
            announcements,
            profiles,
            active,
            bans: server_bans,
            whitelist: server_whitelist,
        });
        index_of_old.push(Some(servers.len() - 1));
    }
    if source == Source::Spectre && !config.servers.is_empty() {
        notes.push(Note {
            level: NoteLevel::Info,
            place: "servers".into(),
            text: "imported stopped: spectre's `running` is a snapshot, not a setting; start them when ready"
                .into(),
        });
    }

    let mut users = Vec::new();
    match source {
        Source::Spectre => {
            if !config.users.is_empty() {
                notes.push(Note {
                    level: NoteLevel::Info,
                    place: "accounts".into(),
                    text: format!(
                        "{} accounts left out: spectre stored them but never used them",
                        config.users.len()
                    ),
                });
            }
        }
        Source::ServerManager => {
            for user in &config.users {
                let username = user.name.trim().to_owned();
                if username.is_empty() || user.level == 0 {
                    continue;
                }
                let role = if user.level >= 2 {
                    Role::ServerAdmin
                } else {
                    Role::ServerOperator
                };
                let roles: Vec<(Role, usize)> = config
                    .servers
                    .iter()
                    .zip(&index_of_old)
                    .filter(|(server, _)| {
                        server
                            .users
                            .iter()
                            .any(|u| u.trim().eq_ignore_ascii_case(&username))
                    })
                    .filter_map(|(_, index)| index.map(|i| (role, i)))
                    .collect();
                if roles.is_empty() {
                    notes.push(Note {
                        level: NoteLevel::Info,
                        place: format!("account {username}"),
                        text: "on no imported server: created without roles".into(),
                    });
                }
                users.push(PlannedUser { username, roles });
            }
            if !users.is_empty() {
                notes.push(Note {
                    level: NoteLevel::Info,
                    place: "accounts".into(),
                    text: "the old passwords are not imported: each account gets a one-time link to set one (admins become server admins of their servers, users server operators)"
                        .into(),
                });
            }
        }
    }
    // Only one LAN server can run on a computer (it hosts on a fixed port): the first one keeps LAN.
    let mut lan_kept = false;
    for server in &mut servers {
        let Some(active) = server.active.and_then(|i| server.profiles.get_mut(i)) else {
            continue;
        };
        if active.domain != Domain::Local {
            continue;
        }
        if lan_kept {
            active.domain = Domain::Internet;
            notes.push(Note {
                level: NoteLevel::Warning,
                place: format!("server {}", server.name),
                text:
                    "its LAN profile changed to internet: only one LAN server can run on a computer"
                        .into(),
            });
        }
        lan_kept = true;
    }
    ImportPlan {
        source,
        servers,
        global_bans,
        users,
        notes,
    }
}

#[cfg(test)]
mod tests;
