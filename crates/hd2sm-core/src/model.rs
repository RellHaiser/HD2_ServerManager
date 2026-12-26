//! Core domain types (`docs/02-plan.md` §4.1).

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::console::{MapName, Password, SessionName};
use crate::rules::NumericSetting;

macro_rules! id_type {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub i64);
    )*};
}

id_type! {
    /// A managed game server.
    ServerId;
    /// A named configuration profile of one server.
    ProfileId;
    /// An hd2sm account.
    UserId;
    /// A ban list entry.
    BanId;
}

/// Who did something, for bans, events and the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "user")]
pub enum Actor {
    User(UserId),
    /// An anonymous visitor of the public site (self-service actions).
    Public,
    /// hd2sm itself (watchdog, schedules, imports).
    System,
    /// Someone at the host's command line (`hd2sm` CLI commands).
    Host,
}

/// Which dedicated server executable an instance runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExeKind {
    /// Sabre Squadron's: the official server on Windows, OpenHD2's elsewhere.
    #[default]
    SabreSquadron,
    /// OpenHD2's server beside the official ones, on Windows only: elsewhere it is [`Self::SabreSquadron`].
    OpenHd2,
    Hd2,
}

impl ExeKind {
    /// Its name in the database and the admin API.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SabreSquadron => "sabre_squadron",
            Self::OpenHd2 => "open_hd2",
            Self::Hd2 => "hd2",
        }
    }

    /// Every kind, in the order to prefer them.
    pub const ALL: [Self; 3] = [Self::SabreSquadron, Self::OpenHd2, Self::Hd2];

    /// The server's file name in a game folder: what hd2sm starts and what marks a base install.
    ///
    /// On Windows the official servers' names, or OpenHD2's. They must stay unchanged in instance folders:
    /// the DirectPlay registry fix is keyed by them. Elsewhere only OpenHD2's server (the port) runs, and
    /// only for Sabre Squadron: `OpenHD2DS`, its name in OpenHD2's packages.
    pub fn exe_file_name(self) -> &'static str {
        match self {
            #[cfg(windows)]
            Self::SabreSquadron => "HD2DS_SabreSquadron.exe",
            #[cfg(not(windows))]
            Self::SabreSquadron => "OpenHD2DS",
            #[cfg(windows)]
            Self::OpenHd2 => "OpenHD2DS.exe",
            #[cfg(not(windows))]
            Self::OpenHd2 => "OpenHD2DS",
            Self::Hd2 => "HD2DS.exe",
        }
    }

    /// Whether this computer can run it: off Windows only OpenHD2's server runs, so the official
    /// servers a game folder also holds are ordinary files there.
    pub const fn runs_here(self) -> bool {
        cfg!(windows) || matches!(self, Self::SabreSquadron)
    }

    /// Whether it is OpenHD2's server, which is managed over its management protocol: it needs no exe
    /// profile.
    pub const fn is_openhd2(self) -> bool {
        matches!(self, Self::OpenHd2) || !cfg!(windows)
    }
}

/// Whether an admin wants the server up. Persisted; the supervisor works towards it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesiredState {
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PortError {
    #[error("port 0 cannot be used")]
    Zero,
    #[error("the query port is the game port + 3, so the game port must be at most {max}")]
    TooHigh { max: u16 },
}

/// A server's game port. The status query answers on `port + 3`, and hd2sm reserves the whole range
/// `port ..= port + 3` for the server (spike S5 confirms the exact set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct GamePort(u16);

impl GamePort {
    pub const QUERY_OFFSET: u16 = 3;
    pub const MAX: u16 = u16::MAX - Self::QUERY_OFFSET;

    pub fn new(port: u16) -> Result<Self, PortError> {
        match port {
            0 => Err(PortError::Zero),
            p if p > Self::MAX => Err(PortError::TooHigh { max: Self::MAX }),
            p => Ok(Self(p)),
        }
    }

    pub fn get(self) -> u16 {
        self.0
    }

    pub fn query_port(self) -> u16 {
        self.0 + Self::QUERY_OFFSET
    }

    pub fn reserved(self) -> RangeInclusive<u16> {
        self.0..=self.query_port()
    }

    /// Two servers conflict when their reserved ranges overlap.
    pub fn overlaps(self, other: GamePort) -> bool {
        self.0 <= other.query_port() && other.0 <= self.query_port()
    }
}

impl TryFrom<u16> for GamePort {
    type Error = PortError;
    fn try_from(port: u16) -> Result<Self, PortError> {
        Self::new(port)
    }
}

impl From<GamePort> for u16 {
    fn from(port: GamePort) -> u16 {
        port.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Local,
    Internet,
}

impl Domain {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Internet => "internet",
        }
    }
}

/// Game style. The order matches the console's style keywords (`deathmatch` .. `cooperative`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    Deathmatch,
    Occupation,
    Objectives,
    Cooperative,
}

impl Style {
    pub const ALL: [Style; 4] = [
        Self::Deathmatch,
        Self::Occupation,
        Self::Objectives,
        Self::Cooperative,
    ];

    pub fn keyword(self) -> &'static str {
        match self {
            Self::Deathmatch => "deathmatch",
            Self::Occupation => "occupation",
            Self::Objectives => "objectives",
            Self::Cooperative => "cooperative",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Deathmatch => "Deathmatch",
            Self::Occupation => "Occupation",
            Self::Objectives => "Objectives",
            Self::Cooperative => "Cooperative",
        }
    }

    /// The `type` attribute of `<GAMESTYLE>` in `mpmaplist.txt` (analysis §2.7).
    pub fn from_mpmaplist_tag(tag: &str) -> Option<Style> {
        match tag.trim().to_ascii_lowercase().as_str() {
            "deathmatch" => Some(Self::Deathmatch),
            "teamplay" => Some(Self::Occupation),
            "hd2multiplayer" => Some(Self::Objectives),
            "cooperative" => Some(Self::Cooperative),
            _ => None,
        }
    }

    pub fn is_cooperative(self) -> bool {
        self == Self::Cooperative
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Easy,
    Normal,
    Hard,
    VeryHard,
}

impl Difficulty {
    /// The `coopdifficulty` value.
    pub fn console_value(self) -> u16 {
        match self {
            Self::Easy => 1,
            Self::Normal => 2,
            Self::Hard => 3,
            Self::VeryHard => 4,
        }
    }
}

/// One of OpenHD2's own on/off settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOption {
    /// Not sent: the setting in the server's ini file decides.
    #[default]
    Server,
    On,
    Off,
}

impl HostOption {
    /// The value to send, if any.
    pub fn console_value(self) -> Option<i32> {
        match self {
            Self::Server => None,
            Self::On => Some(1),
            Self::Off => Some(0),
        }
    }
}

/// Voice chat codec, in the order of the console's codec keywords (`vr12` .. `pcm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCodec {
    None,
    Vr12,
    Sc03,
    Sc06,
    TrueSpeech,
    Gsm,
    Adpcm,
    Pcm,
}

impl VoiceCodec {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Vr12 => "vr12",
            Self::Sc03 => "sc03",
            Self::Sc06 => "sc06",
            Self::TrueSpeech => "truespeech",
            Self::Gsm => "gsm",
            Self::Adpcm => "adpcm",
            Self::Pcm => "pcm",
        }
    }

    /// The 0–7 index ServerManager and spectre store (0 = none).
    pub fn from_legacy_index(index: u8) -> Option<VoiceCodec> {
        Some(match index {
            0 => Self::None,
            1 => Self::Vr12,
            2 => Self::Sc03,
            3 => Self::Sc06,
            4 => Self::TrueSpeech,
            5 => Self::Gsm,
            6 => Self::Adpcm,
            7 => Self::Pcm,
            _ => return None,
        })
    }
}

/// Every editable field of a [`Profile`], for validation messages and change lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileField {
    Name,
    SessionName,
    Domain,
    Style,
    MaxClients,
    PointLimit,
    RoundLimit,
    RoundCount,
    RespawnTime,
    SpawnProtection,
    Warmup,
    InverseDamage,
    FriendlyFire,
    AutoTeamBalance,
    ThirdPersonView,
    AllowCrosshair,
    FallingDamage,
    AllowRespawn,
    AllowVehicles,
    CoopDifficulty,
    CoopLives,
    TeamLives,
    Password,
    AdminPass,
    MaxPing,
    MaxFreq,
    MaxInactivity,
    VoiceChat,
    Rotation,
    WhitelistOnly,
    ClanMode,
    SkipCdKeyCheck,
    Compass,
    KnifeTakedowns,
    CarryBodies,
    CoopDisguise,
    SimulationFixes,
    ClimbVehicles,
    CheckTables,
}

/// A named set of game settings for one server (ServerManager's `<config>`, spectre's `ServerConfig`).
///
/// Values are stored as configured; the game clamps some of them (see [`crate::rules`]). Passwords are
/// kept recoverable because they are typed into the server; the store encrypts them at rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// The profile's label in hd2sm; never sent to the server.
    pub name: String,
    pub session_name: SessionName,
    pub domain: Domain,
    pub style: Style,
    pub max_clients: u16,
    pub point_limit: u16,
    pub round_limit: u16,
    pub round_count: u16,
    /// Seconds.
    pub respawn_time: u16,
    /// Seconds.
    pub spawn_protection: u16,
    /// Seconds.
    pub warmup: u16,
    /// Percent.
    pub inverse_damage: u16,
    pub friendly_fire: bool,
    pub auto_team_balance: bool,
    pub third_person_view: bool,
    pub allow_crosshair: bool,
    pub falling_damage: bool,
    pub allow_respawn: bool,
    pub allow_vehicles: bool,
    pub coop_difficulty: Difficulty,
    /// Sent as-is. Negative values cannot be typed into the console, so there is no `-1`; what `0`
    /// means in game is to be checked in spike S6.
    /// Respawns in a cooperative game, 0–99; -1 for no limit.
    pub coop_lives: i16,
    pub team_lives: bool,
    pub password: Option<Password>,
    pub admin_pass: Option<Password>,
    pub max_ping: u16,
    /// `0` is ignored by the game (its own value stays).
    pub max_freq: u16,
    /// Seconds.
    pub max_inactivity: u16,
    pub voice_chat: VoiceCodec,
    /// Map rotation, in order. The server will not start with an empty rotation.
    pub rotation: Vec<MapName>,
    /// Only players on the server's whitelist may stay (Phase 3c; not sent to the server).
    #[serde(default)]
    pub whitelist_only: bool,
    /// Clan mode: one side is for a clan (Phase 3c; not sent to the server).
    #[serde(default)]
    pub clan: Option<crate::access::ClanMode>,
    /// Patch out the server's CD-key check at launch, so clients join without a valid CD key (on the 2004
    /// builds hd2sm recognises). CD keys are no longer distributed, and the shared key the current stores
    /// ship is rejected as "in use" for a second player. hd2sm-side; not sent to the server.
    #[serde(default)]
    pub skip_cdkey_check: bool,
    /// The compass in every style, for soldiers who carry one. Like the next six, a setting only
    /// OpenHD2's server has and is sent.
    #[serde(default)]
    pub compass: HostOption,
    /// Knife takedowns in cooperative games. On in a new profile, as in OpenHD2 itself; a profile saved
    /// before the setting existed leaves it to the server.
    #[serde(default)]
    pub knife_takedowns: HostOption,
    /// Carrying bodies in cooperative games.
    #[serde(default)]
    pub carry_bodies: HostOption,
    /// Enemy uniforms as a disguise, and the stealth meter, in cooperative games.
    #[serde(default)]
    pub coop_disguise: HostOption,
    /// The simulation fixes (AI, vehicles, physics, timing) in every style. OpenHD2's players follow the
    /// server's. On in a new profile, as in OpenHD2 itself.
    #[serde(default)]
    pub simulation_fixes: HostOption,
    /// Players' soldiers climb onto vehicles, in every style. OpenHD2's players follow the server's. On in a
    /// new profile, as in OpenHD2 itself.
    #[serde(default)]
    pub climb_vehicles: HostOption,
    /// Only players whose items, materials and tyres are the server's get in, in every style. On in a new
    /// profile, as in OpenHD2 itself.
    #[serde(default)]
    pub check_tables: HostOption,
}

impl Profile {
    /// A profile with hd2sm's defaults for everything not given.
    pub fn new(
        name: impl Into<String>,
        session_name: SessionName,
        style: Style,
        rotation: Vec<MapName>,
    ) -> Self {
        Self {
            name: name.into(),
            session_name,
            domain: Domain::Internet,
            style,
            max_clients: if style.is_cooperative() { 6 } else { 32 },
            point_limit: 0,
            round_limit: 5,
            round_count: 3,
            respawn_time: 10,
            spawn_protection: 5,
            warmup: 10,
            inverse_damage: 0,
            friendly_fire: true,
            auto_team_balance: true,
            third_person_view: false,
            allow_crosshair: true,
            falling_damage: true,
            allow_respawn: false,
            allow_vehicles: true,
            coop_difficulty: Difficulty::Hard,
            coop_lives: 0,
            team_lives: true,
            password: None,
            admin_pass: None,
            max_ping: 0,
            max_freq: 0,
            max_inactivity: 0,
            voice_chat: VoiceCodec::None,
            rotation,
            whitelist_only: false,
            clan: None,
            skip_cdkey_check: false,
            compass: HostOption::Server,
            knife_takedowns: HostOption::On,
            carry_bodies: HostOption::Server,
            coop_disguise: HostOption::Server,
            simulation_fixes: HostOption::On,
            climb_vehicles: HostOption::On,
            check_tables: HostOption::On,
        }
    }

    /// The settings only OpenHD2's server has. The server takes the compass, climbing and the
    /// tables' check at any time, the others only before it hosts.
    pub fn openhd2_settings(&self) -> [(ProfileField, NumericSetting, HostOption); 7] {
        use NumericSetting as N;
        use ProfileField as F;
        [
            (F::Compass, N::Compass, self.compass),
            (F::KnifeTakedowns, N::KnifeTakedowns, self.knife_takedowns),
            (F::CarryBodies, N::CarryBodies, self.carry_bodies),
            (F::CoopDisguise, N::CoopDisguise, self.coop_disguise),
            (
                F::SimulationFixes,
                N::SimulationFixes,
                self.simulation_fixes,
            ),
            (F::ClimbVehicles, N::ClimbVehicles, self.climb_vehicles),
            (F::CheckTables, N::CheckTables, self.check_tables),
        ]
    }

    /// The settings typed as `<keyword> <number>`, with the value the profile holds.
    pub fn numeric_settings(&self) -> [(ProfileField, NumericSetting, i32); 21] {
        use NumericSetting as N;
        use ProfileField as F;
        [
            (F::MaxClients, N::MaxClients, i32::from(self.max_clients)),
            (F::PointLimit, N::PointLimit, i32::from(self.point_limit)),
            (F::RoundLimit, N::RoundLimit, i32::from(self.round_limit)),
            (F::RoundCount, N::RoundCount, i32::from(self.round_count)),
            (F::RespawnTime, N::RespawnTime, i32::from(self.respawn_time)),
            (
                F::SpawnProtection,
                N::SpawnProtection,
                i32::from(self.spawn_protection),
            ),
            (F::Warmup, N::Warmup, i32::from(self.warmup)),
            (
                F::InverseDamage,
                N::InverseDamage,
                i32::from(self.inverse_damage),
            ),
            (
                F::FriendlyFire,
                N::FriendlyFire,
                i32::from(flag(self.friendly_fire)),
            ),
            (
                F::AutoTeamBalance,
                N::AutoTeamBalance,
                i32::from(flag(self.auto_team_balance)),
            ),
            (
                F::ThirdPersonView,
                N::ThirdPersonView,
                i32::from(flag(self.third_person_view)),
            ),
            (
                F::AllowCrosshair,
                N::AllowCrosshair,
                i32::from(flag(self.allow_crosshair)),
            ),
            (
                F::FallingDamage,
                N::FallingDamage,
                i32::from(flag(self.falling_damage)),
            ),
            (
                F::AllowRespawn,
                N::AllowRespawn,
                i32::from(flag(self.allow_respawn)),
            ),
            (
                F::AllowVehicles,
                N::AllowVehicles,
                i32::from(flag(self.allow_vehicles)),
            ),
            (
                F::CoopDifficulty,
                N::CoopDifficulty,
                i32::from(self.coop_difficulty.console_value()),
            ),
            (F::CoopLives, N::CoopLives, i32::from(self.coop_lives)),
            (F::TeamLives, N::TeamLives, i32::from(flag(self.team_lives))),
            (F::MaxPing, N::MaxPing, i32::from(self.max_ping)),
            (F::MaxFreq, N::MaxFreq, i32::from(self.max_freq)),
            (
                F::MaxInactivity,
                N::MaxInactivity,
                i32::from(self.max_inactivity),
            ),
        ]
    }
}

fn flag(on: bool) -> u16 {
    u16::from(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_port_reserves_four_ports() {
        let port = GamePort::new(11001).unwrap();
        assert_eq!(port.query_port(), 11004);
        assert_eq!(port.reserved(), 11001..=11004);
        assert!(port.overlaps(GamePort::new(11004).unwrap()));
        assert!(port.overlaps(GamePort::new(10998).unwrap()));
        assert!(!port.overlaps(GamePort::new(11005).unwrap()));
        assert!(!port.overlaps(GamePort::new(10997).unwrap()));
    }

    #[test]
    fn game_port_limits() {
        assert_eq!(GamePort::new(0), Err(PortError::Zero));
        assert_eq!(GamePort::new(65532).unwrap().query_port(), 65535);
        assert!(matches!(
            GamePort::new(65533),
            Err(PortError::TooHigh { .. })
        ));
    }

    #[test]
    fn mpmaplist_style_tags() {
        assert_eq!(
            Style::from_mpmaplist_tag("teamplay"),
            Some(Style::Occupation)
        );
        assert_eq!(
            Style::from_mpmaplist_tag("HD2Multiplayer"),
            Some(Style::Objectives)
        );
        assert_eq!(Style::from_mpmaplist_tag("ctf"), None);
    }

    #[test]
    fn legacy_voice_index() {
        assert_eq!(VoiceCodec::from_legacy_index(0), Some(VoiceCodec::None));
        assert_eq!(VoiceCodec::from_legacy_index(7), Some(VoiceCodec::Pcm));
        assert_eq!(VoiceCodec::from_legacy_index(8), None);
    }

    #[test]
    fn profile_round_trips_through_json() {
        let mut profile = Profile::new(
            "Main",
            SessionName::new("Test server").unwrap(),
            Style::Objectives,
            vec![MapName::new("Alps3").unwrap()],
        );
        profile.password = Some(Password::new("secret").unwrap());
        let json = serde_json::to_string(&profile).unwrap();
        let back: Profile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, profile);
    }

    #[test]
    fn profiles_saved_before_openhd2s_settings_leave_them_to_the_server() {
        let mut profile = Profile::new(
            "Main",
            SessionName::new("Test server").unwrap(),
            Style::Cooperative,
            vec![MapName::new("Brest").unwrap()],
        );
        let mut json = serde_json::to_value(&profile).unwrap();
        let fields = json.as_object_mut().unwrap();
        for (key, default) in [
            ("compass", "server"),
            ("knife_takedowns", "on"),
            ("carry_bodies", "server"),
            ("coop_disguise", "server"),
            ("simulation_fixes", "on"),
            ("climb_vehicles", "on"),
            ("check_tables", "on"),
        ] {
            assert_eq!(fields.remove(key).unwrap(), default, "{key}");
        }
        let old: Profile = serde_json::from_value(json).unwrap();
        assert_ne!(old, profile, "only a new profile turns these on");
        profile.knife_takedowns = HostOption::Server;
        profile.simulation_fixes = HostOption::Server;
        profile.climb_vehicles = HostOption::Server;
        profile.check_tables = HostOption::Server;
        assert_eq!(old, profile);
        profile.compass = HostOption::On;
        assert_ne!(old, profile);
    }

    #[test]
    fn json_with_an_invalid_console_value_is_rejected() {
        let profile = Profile::new(
            "Main",
            SessionName::new("Test server").unwrap(),
            Style::Objectives,
            vec![MapName::new("Alps3").unwrap()],
        );
        let json = serde_json::to_string(&profile)
            .unwrap()
            .replace("Test server", "x\\\" quit \\\"");
        assert!(serde_json::from_str::<Profile>(&json).is_err());
    }
}
