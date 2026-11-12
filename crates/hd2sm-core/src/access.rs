//! Who may play on a server besides the ban list (`docs/02-plan.md` §6.4, §7): the whitelist and clan
//! mode.
//!
//! - **Whitelist**: a server keeps a list of entries (a whole name or a part of one such as a clan tag,
//!   and/or an IP range). A profile with `whitelist_only` set lets only matching players stay; the others
//!   are told so and kicked once they are in the game. An entry with both a name and an IP needs both.
//! - **Clan mode** (ServerManager's auto-kick): one side belongs to a clan. A player on that side whose name
//!   lacks the clan tag is warned, and kicked if still there after a grace period.
//!
//! Enforcement order (§6.4): bans first, then the whitelist, then clan mode.
//!
//! Sides come from the status reply: a player's `team_` value, an index into the reply's team table, which
//! lists axis then allied (spike S8). Checked on a real server with a player on each side (Phase 3e,
//! `docs/04-live-check.md` run 5): 0 is Axis, 1 is Allied, and 2 while the player is still choosing.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::bans::{IpRange, NameMatcher, PlayerIdentity, normalize_name};
use crate::console::{AsayLine, asay_line};
use crate::model::Actor;

/// Longest whitelist note.
pub const NOTE_MAX_LEN: usize = 200;
/// Clan tags: at least this many characters (after collapsing spaces)…
pub const CLAN_TAG_MIN_LEN: usize = 2;
/// …and at most this many.
pub const CLAN_TAG_MAX_LEN: usize = 16;
/// Default seconds between a clan-side warning and the kick.
pub const CLAN_GRACE_DEFAULT: u16 = 30;
/// Shortest and longest grace period.
pub const CLAN_GRACE_RANGE: std::ops::RangeInclusive<u16> = 10..=300;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AccessError {
    #[error("a whitelist entry needs a player name, an IP address or both")]
    NoMatcher,
    #[error("the note is longer than {NOTE_MAX_LEN} characters")]
    NoteTooLong,
    #[error("the clan tag must be {CLAN_TAG_MIN_LEN} to {CLAN_TAG_MAX_LEN} characters")]
    BadClanTag,
    #[error("the warning time must be between 10 and 300 seconds")]
    BadGrace,
}

/// Why hd2sm removed a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KickRule {
    Ban,
    /// Not on the whitelist of a server whose profile allows only whitelisted players.
    Whitelist,
    /// On the clan's side without the clan tag.
    Clan,
}

impl KickRule {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ban => "ban",
            Self::Whitelist => "not on the whitelist",
            Self::Clan => "clan side",
        }
    }
}

/// One of a server's whitelist entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhitelistEntry {
    pub id: i64,
    pub name: Option<NameMatcher>,
    pub ip: Option<IpRange>,
    pub note: String,
    pub added_by: Actor,
    pub added_at: Timestamp,
}

impl WhitelistEntry {
    /// Whether the player matches: the name, the IP, or both when the entry has both.
    pub fn matches(&self, player: &PlayerIdentity<'_>) -> bool {
        let name = self.name.as_ref().map(|n| n.matches(player.name));
        let ip = self
            .ip
            .map(|range| player.ip.is_some_and(|ip| range.contains(ip)));
        match (name, ip) {
            (Some(name), Some(ip)) => name && ip,
            (Some(only), None) | (None, Some(only)) => only,
            (None, None) => false,
        }
    }
}

/// A whitelist entry as entered, before it has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhitelistDraft {
    pub name: Option<NameMatcher>,
    pub ip: Option<IpRange>,
    pub note: String,
}

impl WhitelistDraft {
    pub fn into_entry(
        self,
        id: i64,
        added_by: Actor,
        now: Timestamp,
    ) -> Result<WhitelistEntry, AccessError> {
        if self.name.is_none() && self.ip.is_none() {
            return Err(AccessError::NoMatcher);
        }
        let note = self.note.trim();
        if note.chars().count() > NOTE_MAX_LEN {
            return Err(AccessError::NoteTooLong);
        }
        Ok(WhitelistEntry {
            id,
            name: self.name,
            ip: self.ip,
            note: note.to_owned(),
            added_by,
            added_at: now,
        })
    }
}

/// A side of a team game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Axis,
    Allied,
}

impl Side {
    /// The side of a player's `team_` value in the status reply: 0 Axis, 1 Allied (checked on a real
    /// server, see the module notes). Other values give `None`: 2 is a player who has not chosen yet.
    pub fn from_team(team: i32) -> Option<Self> {
        match team {
            0 => Some(Self::Axis),
            1 => Some(Self::Allied),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Axis => "Axis",
            Self::Allied => "Allied",
        }
    }
}

fn default_grace() -> u16 {
    CLAN_GRACE_DEFAULT
}

/// Clan mode: `side` is for players whose name contains `tag`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClanMode {
    pub tag: String,
    pub side: Side,
    /// Seconds between the warning and the kick.
    #[serde(default = "default_grace")]
    pub grace_seconds: u16,
}

impl ClanMode {
    pub fn check(&self) -> Result<(), AccessError> {
        let length = normalize_name(&self.tag).chars().count();
        if !(CLAN_TAG_MIN_LEN..=CLAN_TAG_MAX_LEN).contains(&length) {
            return Err(AccessError::BadClanTag);
        }
        if !CLAN_GRACE_RANGE.contains(&self.grace_seconds) {
            return Err(AccessError::BadGrace);
        }
        Ok(())
    }

    /// The name carries the tag (case and extra spaces ignored).
    pub fn is_member(&self, name: &str) -> bool {
        normalize_name(name).contains(&normalize_name(&self.tag))
    }

    /// The player is on the clan's side without the tag. An unknown side never violates.
    pub fn violated_by(&self, name: &str, team: Option<i32>) -> bool {
        team.and_then(Side::from_team) == Some(self.side) && !self.is_member(name)
    }
}

/// What a server enforces besides bans, from its spec: the whitelist (when the profile allows only
/// whitelisted players) and clan mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessRules {
    /// `Some` when only whitelisted players may stay.
    pub whitelist: Option<Vec<WhitelistEntry>>,
    pub clan: Option<ClanMode>,
}

impl AccessRules {
    /// The player is shut out by the whitelist.
    pub fn excludes(&self, player: &PlayerIdentity<'_>) -> bool {
        self.whitelist
            .as_ref()
            .is_some_and(|entries| !entries.iter().any(|e| e.matches(player)))
    }
}

fn lines(texts: impl IntoIterator<Item = Option<String>>) -> Vec<AsayLine> {
    texts
        .into_iter()
        .flatten()
        .filter_map(|text| asay_line(&text))
        .collect()
}

/// What a player not on the whitelist is told before the kick.
pub fn whitelist_messages(player_name: &str, appeal_hint: Option<&str>) -> Vec<AsayLine> {
    lines([
        Some(format!("{}: whitelisted players only", player_name.trim())),
        appeal_hint.map(str::to_owned),
    ])
}

/// The warning to a player on the clan's side without the tag.
pub fn clan_warning(player_name: &str, clan: &ClanMode) -> Vec<AsayLine> {
    lines([
        Some(format!(
            "{}: {} is for {} only",
            player_name.trim(),
            clan.side.label(),
            clan.tag.trim()
        )),
        Some(format!(
            "Switch sides within {}s or be kicked",
            clan.grace_seconds
        )),
    ])
}

/// What is said when a player is kicked for staying on the clan's side.
pub fn clan_kick_messages(player_name: &str, clan: &ClanMode) -> Vec<AsayLine> {
    lines([Some(format!(
        "{} kicked: {} is for {}",
        player_name.trim(),
        clan.side.label(),
        clan.tag.trim()
    ))])
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::bans::NameMode;

    fn now() -> Timestamp {
        "2026-11-12T12:00:00Z".parse().unwrap()
    }

    fn entry(name: Option<(NameMode, &str)>, ip: Option<&str>) -> WhitelistEntry {
        WhitelistDraft {
            name: name.map(|(mode, n)| NameMatcher::new(mode, n).unwrap()),
            ip: ip.map(|r| r.parse().unwrap()),
            note: " member ".into(),
        }
        .into_entry(1, Actor::System, now())
        .unwrap()
    }

    fn who(name: &str, ip: Option<[u8; 4]>) -> PlayerIdentity<'_> {
        PlayerIdentity {
            name,
            ip: ip.map(Ipv4Addr::from),
        }
    }

    #[test]
    fn whitelist_entries_match_name_ip_or_both() {
        let by_name = entry(Some((NameMode::Exact, "Ace  Pilot")), None);
        assert_eq!(by_name.note, "member");
        assert!(by_name.matches(&who("ace pilot", None)));
        assert!(!by_name.matches(&who("Ace Pilot2", None)));
        let by_tag = entry(Some((NameMode::Contains, "[TAG]")), None);
        assert!(by_tag.matches(&who("[tag] Rookie", Some([192, 0, 2, 1]))));
        let by_ip = entry(None, Some("192.0.2.0/24"));
        assert!(by_ip.matches(&who("Anyone", Some([192, 0, 2, 9]))));
        assert!(
            !by_ip.matches(&who("Anyone", None)),
            "an unknown IP never matches"
        );
        let both = entry(Some((NameMode::Exact, "Ace")), Some("192.0.2.1"));
        assert!(both.matches(&who("Ace", Some([192, 0, 2, 1]))));
        assert!(!both.matches(&who("Ace", Some([192, 0, 2, 2]))));
        assert!(!both.matches(&who("Ace", None)));
        assert_eq!(
            WhitelistDraft {
                name: None,
                ip: None,
                note: String::new()
            }
            .into_entry(1, Actor::System, now()),
            Err(AccessError::NoMatcher)
        );

        let rules = AccessRules {
            whitelist: Some(vec![by_tag]),
            clan: None,
        };
        assert!(rules.excludes(&who("Stranger", None)));
        assert!(!rules.excludes(&who("[TAG]Member", None)));
        assert!(!AccessRules::default().excludes(&who("Stranger", None)));
        assert!(
            AccessRules {
                whitelist: Some(Vec::new()),
                clan: None
            }
            .excludes(&who("Anyone", None)),
            "an empty enforced whitelist lets nobody in"
        );
    }

    #[test]
    fn clan_mode_checks_side_and_tag() {
        let clan = ClanMode {
            tag: "=XX=".into(),
            side: Side::Allied,
            grace_seconds: 30,
        };
        clan.check().unwrap();
        assert!(clan.violated_by("Rookie", Some(1)));
        assert!(
            !clan.violated_by("=xx= Rookie", Some(1)),
            "members are fine"
        );
        assert!(
            !clan.violated_by("Rookie", Some(0)),
            "the other side is fine"
        );
        assert!(!clan.violated_by("Rookie", Some(5)), "no side yet");
        assert!(!clan.violated_by("Rookie", None));
        assert_eq!(Side::from_team(0), Some(Side::Axis));
        assert_eq!(Side::from_team(1), Some(Side::Allied));
        assert_eq!(Side::from_team(2), None, "still choosing a side");
        assert!(
            !clan.violated_by("Rookie", Some(2)),
            "still choosing a side"
        );
        for bad in [
            ClanMode {
                tag: " x ".into(),
                ..clan.clone()
            },
            ClanMode {
                tag: "A".repeat(17),
                ..clan.clone()
            },
        ] {
            assert_eq!(bad.check(), Err(AccessError::BadClanTag));
        }
        assert_eq!(
            ClanMode {
                grace_seconds: 5,
                ..clan.clone()
            }
            .check(),
            Err(AccessError::BadGrace)
        );
        let warning: Vec<String> = clan_warning("Rookie", &clan)
            .iter()
            .map(|l| l.as_str().to_owned())
            .collect();
        assert_eq!(
            warning,
            [
                "Rookie: Allied is for =XX= only",
                "Switch sides within 30s or be kicked"
            ]
        );
        assert_eq!(
            clan_kick_messages("Rookie", &clan)[0].as_str(),
            "Rookie kicked: Allied is for =XX="
        );
        assert_eq!(
            whitelist_messages("Rookie", Some("Ask on discord.example"))
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>(),
            ["Rookie: whitelisted players only", "Ask on discord.example"]
        );
        let parsed: ClanMode = serde_json::from_str(r#"{"tag":"=XX=","side":"axis"}"#).unwrap();
        assert_eq!(parsed.grace_seconds, CLAN_GRACE_DEFAULT);
    }
}
