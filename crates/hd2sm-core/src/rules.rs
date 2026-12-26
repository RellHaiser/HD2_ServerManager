//! What the game does with each numeric setting, and a check of a whole profile.
//!
//! The clamps mirror `ClampRule` in the HD2 source port's command processor
//! (`docs/01-reference-analysis.md` §3), unverified against the dedicated server binary. hd2sm sends values
//! as configured; [`check_profile`] warns when the game will use a different value.

use serde::{Deserialize, Serialize};

use crate::console::Keyword;
use crate::model::{Domain, Profile, ProfileField, Style};

/// Settings typed as `<keyword> <number>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumericSetting {
    MaxClients,
    PointLimit,
    RoundLimit,
    RoundCount,
    Warmup,
    RespawnTime,
    AllowRespawn,
    FriendlyFire,
    AutoTeamBalance,
    ThirdPersonView,
    SpawnProtection,
    InverseDamage,
    FallingDamage,
    AllowVehicles,
    AutoRestart,
    CoopDifficulty,
    CoopLives,
    AllowCrosshair,
    SpawnOnStart,
    TeamLives,
    MaxPing,
    MaxFreq,
    MaxInactivity,
    // OpenHD2's own.
    Compass,
    KnifeTakedowns,
    CarryBodies,
    CoopDisguise,
    SimulationFixes,
    ClimbVehicles,
    CheckTables,
}

/// What the game does with a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// The game stores this value (possibly clamped).
    Set(i32),
    /// The game ignores the command and keeps its current value.
    Ignored,
}

/// Highest respawn time and warmup the game accepts (`0x1734` seconds, about 99 minutes).
pub const MAX_TIMER: u16 = 0x1734;

impl NumericSetting {
    pub fn keyword(self) -> Keyword {
        match self {
            Self::MaxClients => Keyword::MAX_CLIENTS,
            Self::PointLimit => Keyword::POINT_LIMIT,
            Self::RoundLimit => Keyword::ROUND_LIMIT,
            Self::RoundCount => Keyword::ROUND_COUNT,
            Self::Warmup => Keyword::WARMUP,
            Self::RespawnTime => Keyword::RESPAWN_TIME,
            Self::AllowRespawn => Keyword::ALLOW_RESPAWN,
            Self::FriendlyFire => Keyword::FRIENDLY_FIRE,
            Self::AutoTeamBalance => Keyword::AUTO_TEAM_BALANCE,
            Self::ThirdPersonView => Keyword::THIRD_PERSON_VIEW,
            Self::SpawnProtection => Keyword::SPAWN_PROTECTION,
            Self::InverseDamage => Keyword::INVERSE_DAMAGE,
            Self::FallingDamage => Keyword::FALLING_DAMAGE,
            Self::AllowVehicles => Keyword::ALLOW_VEHICLES,
            Self::AutoRestart => Keyword::AUTO_RESTART,
            Self::CoopDifficulty => Keyword::COOP_DIFFICULTY,
            Self::CoopLives => Keyword::COOP_LIVES,
            Self::AllowCrosshair => Keyword::ALLOW_CROSSHAIR,
            Self::SpawnOnStart => Keyword::SPAWN_ON_START,
            Self::TeamLives => Keyword::TEAM_LIVES,
            Self::MaxPing => Keyword::MAX_PING,
            Self::MaxFreq => Keyword::MAX_FREQ,
            Self::MaxInactivity => Keyword::MAX_INACTIVITY,
            Self::Compass => Keyword::COMPASS,
            Self::KnifeTakedowns => Keyword::KNIFE_TAKEDOWNS,
            Self::CarryBodies => Keyword::CARRY_BODIES,
            Self::CoopDisguise => Keyword::COOP_DISGUISE,
            Self::SimulationFixes => Keyword::SIMULATION_FIXES,
            Self::ClimbVehicles => Keyword::CLIMB_VEHICLES,
            Self::CheckTables => Keyword::CHECK_TABLES,
        }
    }

    /// What the game does when this value is typed while `style` is the current style.
    pub fn effect(self, value: i32, style: Style) -> Effect {
        let coop = style.is_cooperative();
        Effect::Set(match self {
            // In co-op the server's own limit is 6; hd2sm lifts it to 32 on the builds it knows (see
            // `check_profile`), so 32 is what a co-op profile can ask for.
            Self::MaxClients => value.min(i32::from(crate::host::COOP_PLAYERS_LIFTED)),
            Self::RoundLimit if value < 100 => value.max(1),
            Self::RoundLimit => 99,
            Self::RespawnTime if value <= i32::from(MAX_TIMER) => value.max(3),
            Self::Warmup if value <= i32::from(MAX_TIMER) => value.max(1),
            Self::RespawnTime | Self::Warmup => i32::from(MAX_TIMER),
            Self::SpawnProtection => value.min(15),
            // -1 is "no limit", as the official launcher writes it; otherwise 0–99.
            Self::CoopLives => value.clamp(-1, 99),
            Self::CoopDifficulty if coop => value.clamp(1, 4),
            Self::MaxFreq if value == 0 => return Effect::Ignored,
            _ => value,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The profile cannot be used as it is.
    Error,
    /// Usable, but probably not what the admin meant.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub field: ProfileField,
    pub severity: Severity,
    pub message: String,
}

impl Issue {
    fn error(field: ProfileField, message: impl Into<String>) -> Self {
        Self {
            field,
            severity: Severity::Error,
            message: message.into(),
        }
    }

    fn warning(field: ProfileField, message: impl Into<String>) -> Self {
        Self {
            field,
            severity: Severity::Warning,
            message: message.into(),
        }
    }
}

pub const PROFILE_NAME_MAX: usize = 64;

/// Checks a profile. Console strings are already valid by type; this covers the rest.
pub fn check_profile(profile: &Profile) -> Vec<Issue> {
    let mut issues = Vec::new();

    if let Some(clan) = &profile.clan {
        if let Err(error) = clan.check() {
            issues.push(Issue::error(ProfileField::ClanMode, error.to_string()));
        }
        if profile.style.is_cooperative() {
            issues.push(Issue::warning(
                ProfileField::ClanMode,
                "clan mode has no effect in cooperative games (everyone is on one side)",
            ));
        }
    }

    let name = profile.name.trim();
    if name.is_empty() {
        issues.push(Issue::error(ProfileField::Name, "the profile needs a name"));
    } else if name.chars().count() > PROFILE_NAME_MAX {
        issues.push(Issue::error(
            ProfileField::Name,
            format!("at most {PROFILE_NAME_MAX} characters"),
        ));
    }

    if profile.rotation.is_empty() {
        issues.push(Issue::error(
            ProfileField::Rotation,
            "the server will not start without at least one map",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for map in &profile.rotation {
        if !seen.insert(map.as_str().to_ascii_lowercase()) {
            issues.push(Issue::warning(
                ProfileField::Rotation,
                format!("{} is in the rotation more than once", map.as_str()),
            ));
        }
    }

    if profile.max_clients == 0 {
        issues.push(Issue::error(
            ProfileField::MaxClients,
            "at least one player slot is needed",
        ));
    }

    // Seen on the real server (docs/04-live-check.md, run 12): in LAN mode it ignores `port`, hosts on UDP
    // 31567–31568 and answers no status query. hd2sm then sees it hosting from its process having 31567
    // open, and its players from its memory (known builds only).
    if profile.domain == Domain::Local {
        issues.push(Issue::warning(
            ProfileField::Domain,
            "a LAN server: it hosts on UDP 31567–31568 whatever the port (so only one can run on this \
             computer), is not listed on the master server and answers no status queries, so hd2sm shows \
             no map or game details for it",
        ));
    }

    for (field, setting, value) in profile.numeric_settings() {
        match setting.effect(value, profile.style) {
            Effect::Set(used) if used != value => issues.push(Issue::warning(
                field,
                format!("the game uses {used} instead of {value}"),
            )),
            Effect::Ignored => issues.push(Issue::warning(
                field,
                format!("{value} is ignored by the game; it keeps its own value"),
            )),
            Effect::Set(_) => {}
        }
    }

    if crate::host::wants_coop_lifted(profile)
        && profile.max_clients <= crate::host::COOP_PLAYERS_LIFTED
    {
        issues.push(Issue::warning(
            ProfileField::MaxClients,
            format!(
                "the game allows {} players in co-op: hd2sm lifts that to {} when it starts the server, on \
                 the 2004 server builds it recognises (another build keeps {})",
                crate::host::COOP_PLAYERS,
                crate::host::COOP_PLAYERS_LIFTED,
                crate::host::COOP_PLAYERS
            ),
        ));
    }

    if let (Some(password), Some(admin_pass)) = (&profile.password, &profile.admin_pass)
        && password == admin_pass
    {
        issues.push(Issue::warning(
            ProfileField::AdminPass,
            "the admin password is the same as the join password",
        ));
    }

    issues
}

pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.severity == Severity::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{MapName, Password, SessionName};

    fn profile(style: Style) -> Profile {
        Profile::new(
            "Main",
            SessionName::new("Test").unwrap(),
            style,
            vec![MapName::new("Alps3").unwrap()],
        )
    }

    #[test]
    fn clamps_follow_the_game() {
        use NumericSetting as N;
        let dm = Style::Deathmatch;
        let coop = Style::Cooperative;
        assert_eq!(N::MaxClients.effect(40, dm), Effect::Set(32));
        assert_eq!(N::MaxClients.effect(12, coop), Effect::Set(12));
        assert_eq!(N::MaxClients.effect(40, coop), Effect::Set(32));
        assert_eq!(N::RoundLimit.effect(0, dm), Effect::Set(1));
        assert_eq!(N::RoundLimit.effect(150, dm), Effect::Set(99));
        assert_eq!(N::RespawnTime.effect(0, dm), Effect::Set(3));
        assert_eq!(
            N::RespawnTime.effect(i32::from(MAX_TIMER), dm),
            Effect::Set(i32::from(MAX_TIMER))
        );
        assert_eq!(
            N::RespawnTime.effect(i32::from(MAX_TIMER) + 1, dm),
            Effect::Set(i32::from(MAX_TIMER))
        );
        assert_eq!(N::Warmup.effect(0, dm), Effect::Set(1));
        assert_eq!(
            N::Warmup.effect(i32::from(u16::MAX), dm),
            Effect::Set(i32::from(MAX_TIMER))
        );
        assert_eq!(N::SpawnProtection.effect(20, dm), Effect::Set(15));
        assert_eq!(N::CoopLives.effect(200, coop), Effect::Set(99));
        assert_eq!(N::CoopLives.effect(-1, coop), Effect::Set(-1), "no limit");
        assert_eq!(N::CoopLives.effect(-5, coop), Effect::Set(-1));
        assert_eq!(N::CoopDifficulty.effect(0, coop), Effect::Set(1));
        assert_eq!(N::CoopDifficulty.effect(9, coop), Effect::Set(4));
        assert_eq!(N::CoopDifficulty.effect(9, dm), Effect::Set(9));
        assert_eq!(N::MaxFreq.effect(0, dm), Effect::Ignored);
        assert_eq!(N::MaxFreq.effect(40, dm), Effect::Set(40));
        assert_eq!(N::PointLimit.effect(500, dm), Effect::Set(500));
    }

    #[test]
    fn default_profiles_have_only_the_max_freq_note() {
        for style in Style::ALL {
            let issues = check_profile(&profile(style));
            assert!(!has_errors(&issues), "{style:?}: {issues:?}");
            assert_eq!(issues.len(), 1, "{style:?}: {issues:?}");
            assert_eq!(issues[0].field, ProfileField::MaxFreq);
        }
    }

    #[test]
    fn lan_servers_are_allowed_with_a_warning() {
        let mut p = profile(Style::Objectives);
        p.domain = Domain::Local;
        let issues = check_profile(&p);
        assert!(!has_errors(&issues), "{issues:?}");
        assert!(
            issues
                .iter()
                .any(|i| i.field == ProfileField::Domain && i.message.contains("31567"))
        );
    }

    #[test]
    fn reports_errors_and_clamps() {
        let mut p = profile(Style::Cooperative);
        p.name = "  ".into();
        p.rotation.clear();
        p.max_clients = 32;
        p.max_freq = 50;
        let issues = check_profile(&p);
        assert!(has_errors(&issues));
        let fields: Vec<_> = issues.iter().map(|i| i.field).collect();
        assert_eq!(
            fields,
            [
                ProfileField::Name,
                ProfileField::Rotation,
                ProfileField::MaxClients
            ]
        );
        assert!(
            issues[2].message.contains("lifts that to 32"),
            "{}",
            issues[2].message
        );
        p.max_clients = 6;
        assert!(
            !check_profile(&p)
                .iter()
                .any(|i| i.field == ProfileField::MaxClients)
        );
    }

    #[test]
    fn warns_about_duplicate_maps_and_shared_passwords() {
        let mut p = profile(Style::Objectives);
        p.max_freq = 50;
        p.rotation.push(MapName::new("ALPS3").unwrap());
        p.password = Some(Password::new("same").unwrap());
        p.admin_pass = Some(Password::new("same").unwrap());
        let issues = check_profile(&p);
        assert!(!has_errors(&issues));
        let fields: Vec<_> = issues.iter().map(|i| i.field).collect();
        assert_eq!(fields, [ProfileField::Rotation, ProfileField::AdminPass]);
    }

    #[test]
    fn no_limit_on_coop_lives_is_not_a_warning() {
        let mut p = profile(Style::Cooperative);
        p.coop_lives = -1;
        assert!(
            !check_profile(&p)
                .iter()
                .any(|issue| format!("{issue:?}").contains("CoopLives")),
            "{:?}",
            check_profile(&p)
        );
    }
}
