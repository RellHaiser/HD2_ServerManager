//! The ban list (`docs/02-plan.md` §7): bans for all servers or one server, by player name and/or IP
//! address, with a reason, permanent or until a point in time. An expired ban stops matching at that
//! instant; nothing has to clean it up.
//!
//! The server has no ban command, so bans are enforced by kicking (`asay` + `kickplayer`) within a couple of
//! seconds of a player appearing. Name bans are spoofable; IP bans need the player table from the
//! server's memory (a recognised exe build).

use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::console::{AsayLine, asay_line};
use crate::model::{Actor, BanId, ServerId};

pub const REASON_MAX_LEN: usize = 200;
/// Shortest name part a "contains" ban may use; shorter parts match far too many players.
pub const CONTAINS_MIN_LEN: usize = 3;
/// Widest IP range a ban may cover (`/8`).
pub const MIN_PREFIX: u8 = 8;
/// Reasons offered when banning (the admin site adds the reasons used most). Short enough to fit the
/// in-game ban message.
pub const COMMON_REASONS: [&str; 6] = [
    "Cheating",
    "Team killing",
    "Abusive language",
    "Spawn killing",
    "Impersonating an admin",
    "Ignoring admin warnings",
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BanError {
    #[error("a ban needs a player name, an IP address or both")]
    NoMatcher,
    #[error("the player name is empty")]
    EmptyName,
    #[error("a name part must be at least {CONTAINS_MIN_LEN} characters")]
    NameTooShort,
    #[error("a reason is required")]
    EmptyReason,
    #[error("the reason is longer than {REASON_MAX_LEN} characters")]
    ReasonTooLong,
    #[error("the end of the ban must be in the future")]
    NotInFuture,
    #[error("the ban has already been revoked")]
    AlreadyRevoked,
    #[error("the ban is already permanent")]
    AlreadyPermanent,
    #[error("the extension must be longer than zero")]
    NotPositive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "server")]
pub enum BanScope {
    Global,
    Server(ServerId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameMode {
    /// The whole name, ignoring case and extra spaces.
    Exact,
    /// Any name containing this text (a clan tag, for example).
    Contains,
}

/// Matches player names. Comparison ignores letter case and collapses runs of whitespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NameMatcherFields", into = "NameMatcherFields")]
pub struct NameMatcher {
    mode: NameMode,
    value: String,
    normalized: String,
}

#[derive(Serialize, Deserialize)]
struct NameMatcherFields {
    mode: NameMode,
    value: String,
}

impl NameMatcher {
    pub fn new(mode: NameMode, value: impl Into<String>) -> Result<Self, BanError> {
        let value = value.into();
        let normalized = normalize_name(&value);
        if normalized.is_empty() {
            return Err(BanError::EmptyName);
        }
        if mode == NameMode::Contains && normalized.chars().count() < CONTAINS_MIN_LEN {
            return Err(BanError::NameTooShort);
        }
        Ok(Self {
            mode,
            value: value.trim().to_owned(),
            normalized,
        })
    }

    pub fn mode(&self) -> NameMode {
        self.mode
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn matches(&self, player_name: &str) -> bool {
        let name = normalize_name(player_name);
        match self.mode {
            NameMode::Exact => name == self.normalized,
            NameMode::Contains => name.contains(&self.normalized),
        }
    }
}

impl TryFrom<NameMatcherFields> for NameMatcher {
    type Error = BanError;
    fn try_from(fields: NameMatcherFields) -> Result<Self, BanError> {
        Self::new(fields.mode, fields.value)
    }
}

impl From<NameMatcher> for NameMatcherFields {
    fn from(matcher: NameMatcher) -> Self {
        Self {
            mode: matcher.mode,
            value: matcher.value,
        }
    }
}

/// A player name as bans and the player history compare it: whitespace collapsed, lower case.
pub fn normalize_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IpRangeError {
    #[error("not an IPv4 address, CIDR range (a.b.c.0/24) or wildcard (a.b.c.*)")]
    Invalid,
    #[error("the prefix length must be 0–32")]
    BadPrefix,
    #[error("ranges wider than /{MIN_PREFIX} are not allowed")]
    TooBroad,
}

/// An IPv4 address or range. Accepts `a.b.c.d`, `a.b.c.d/n` (host bits are cleared) and trailing
/// wildcards `a.b.c.*`, `a.b.*.*`, `a.*.*.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IpRange {
    network: Ipv4Addr,
    prefix: u8,
}

impl IpRange {
    pub fn single(address: Ipv4Addr) -> Self {
        Self {
            network: address,
            prefix: 32,
        }
    }

    pub fn new(address: Ipv4Addr, prefix: u8) -> Result<Self, IpRangeError> {
        if prefix > 32 {
            return Err(IpRangeError::BadPrefix);
        }
        if prefix < MIN_PREFIX {
            return Err(IpRangeError::TooBroad);
        }
        Ok(Self {
            network: Ipv4Addr::from(u32::from(address) & mask(prefix)),
            prefix,
        })
    }

    pub fn network(self) -> Ipv4Addr {
        self.network
    }

    pub fn prefix(self) -> u8 {
        self.prefix
    }

    pub fn contains(self, address: Ipv4Addr) -> bool {
        u32::from(address) & mask(self.prefix) == u32::from(self.network)
    }
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

impl FromStr for IpRange {
    type Err = IpRangeError;

    fn from_str(text: &str) -> Result<Self, IpRangeError> {
        let text = text.trim();
        if let Some((address, prefix)) = text.split_once('/') {
            let address: Ipv4Addr = address.parse().map_err(|_| IpRangeError::Invalid)?;
            let prefix: u8 = prefix.parse().map_err(|_| IpRangeError::BadPrefix)?;
            return Self::new(address, prefix);
        }
        if !text.contains('*') {
            return text
                .parse()
                .map(Self::single)
                .map_err(|_| IpRangeError::Invalid);
        }
        let parts: Vec<&str> = text.split('.').collect();
        if parts.len() != 4 {
            return Err(IpRangeError::Invalid);
        }
        let fixed = parts.iter().take_while(|p| **p != "*").count();
        if parts[fixed..].iter().any(|p| *p != "*") {
            return Err(IpRangeError::Invalid);
        }
        let mut octets = [0u8; 4];
        for (octet, part) in octets.iter_mut().zip(&parts[..fixed]) {
            *octet = part.parse().map_err(|_| IpRangeError::Invalid)?;
        }
        let prefix = u8::try_from(fixed * 8).map_err(|_| IpRangeError::Invalid)?;
        Self::new(Ipv4Addr::from(octets), prefix)
    }
}

impl fmt::Display for IpRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prefix == 32 {
            write!(f, "{}", self.network)
        } else {
            write!(f, "{}/{}", self.network, self.prefix)
        }
    }
}

impl TryFrom<String> for IpRange {
    type Error = IpRangeError;
    fn try_from(text: String) -> Result<Self, IpRangeError> {
        text.parse()
    }
}

impl From<IpRange> for String {
    fn from(range: IpRange) -> String {
        range.to_string()
    }
}

/// How a ban with both a name and an IP matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Combine {
    /// The name or the IP.
    Any,
    /// The name and the IP.
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum BanSource {
    Manual,
    /// Created from the live player list.
    FromPlayer {
        server: ServerId,
        slot: u8,
    },
    /// Imported from a ServerManager or spectre configuration file.
    Imported {
        file: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub by: Actor,
    pub at: Timestamp,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BanStatus {
    Active,
    Expired,
    Revoked,
}

/// A stored ban. Bans are revoked, never deleted, so the audit trail keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ban {
    pub id: BanId,
    pub scope: BanScope,
    pub name: Option<NameMatcher>,
    pub ip: Option<IpRange>,
    pub combine: Combine,
    pub reason: String,
    pub created_by: Actor,
    pub created_at: Timestamp,
    /// `None` = permanent.
    pub expires_at: Option<Timestamp>,
    pub revoked: Option<Revocation>,
    pub source: BanSource,
}

/// Who is being checked: the name from the status query or player table, the IP when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerIdentity<'a> {
    pub name: &'a str,
    pub ip: Option<Ipv4Addr>,
}

impl Ban {
    pub fn status(&self, now: Timestamp) -> BanStatus {
        if self.revoked.is_some() {
            BanStatus::Revoked
        } else if self.expires_at.is_some_and(|end| end <= now) {
            BanStatus::Expired
        } else {
            BanStatus::Active
        }
    }

    pub fn is_active(&self, now: Timestamp) -> bool {
        self.status(now) == BanStatus::Active
    }

    pub fn applies_to(&self, server: ServerId) -> bool {
        match self.scope {
            BanScope::Global => true,
            BanScope::Server(id) => id == server,
        }
    }

    /// Whether the player matches, ignoring status and scope.
    pub fn matches(&self, player: &PlayerIdentity<'_>) -> bool {
        let ip = player.ip.filter(|ip| !ip.is_unspecified());
        let name_hit = self.name.as_ref().map(|m| m.matches(player.name));
        let ip_hit = self.ip.map(|range| ip.is_some_and(|ip| range.contains(ip)));
        match (name_hit, ip_hit) {
            (Some(name), Some(ip)) => match self.combine {
                Combine::Any => name || ip,
                Combine::All => name && ip,
            },
            (Some(hit), None) | (None, Some(hit)) => hit,
            (None, None) => false,
        }
    }

    /// Extend, shorten or make permanent (`None`).
    pub fn set_expiry(
        &mut self,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<(), BanError> {
        if self.revoked.is_some() {
            return Err(BanError::AlreadyRevoked);
        }
        if expires_at.is_some_and(|end| end <= now) {
            return Err(BanError::NotInFuture);
        }
        self.expires_at = expires_at;
        Ok(())
    }

    /// Moves the end of a timed ban `by` later: from its current end, or from `now` if it has already
    /// expired (which makes it active again). Returns the new end.
    pub fn extend(&mut self, by: SignedDuration, now: Timestamp) -> Result<Timestamp, BanError> {
        if self.revoked.is_some() {
            return Err(BanError::AlreadyRevoked);
        }
        let Some(end) = self.expires_at else {
            return Err(BanError::AlreadyPermanent);
        };
        if !by.is_positive() {
            return Err(BanError::NotPositive);
        }
        let new_end = end
            .max(now)
            .checked_add(by)
            .map_err(|_| BanError::NotInFuture)?;
        self.expires_at = Some(new_end);
        Ok(new_end)
    }

    /// Makes a timed ban permanent (an expired one becomes active again).
    pub fn make_permanent(&mut self) -> Result<(), BanError> {
        if self.revoked.is_some() {
            return Err(BanError::AlreadyRevoked);
        }
        if self.expires_at.is_none() {
            return Err(BanError::AlreadyPermanent);
        }
        self.expires_at = None;
        Ok(())
    }

    pub fn revoke(
        &mut self,
        by: Actor,
        at: Timestamp,
        reason: impl Into<String>,
    ) -> Result<(), BanError> {
        if self.revoked.is_some() {
            return Err(BanError::AlreadyRevoked);
        }
        self.revoked = Some(Revocation {
            by,
            at,
            reason: reason.into(),
        });
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BanLength {
    Permanent,
    For(SignedDuration),
    Until(Timestamp),
}

/// A ban as entered, before it has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BanDraft {
    pub scope: BanScope,
    pub name: Option<NameMatcher>,
    pub ip: Option<IpRange>,
    pub combine: Combine,
    pub reason: String,
    pub length: BanLength,
    pub source: BanSource,
}

impl BanDraft {
    pub fn into_ban(self, id: BanId, created_by: Actor, now: Timestamp) -> Result<Ban, BanError> {
        if self.name.is_none() && self.ip.is_none() {
            return Err(BanError::NoMatcher);
        }
        let reason = self.reason.trim();
        if reason.is_empty() {
            return Err(BanError::EmptyReason);
        }
        if reason.chars().count() > REASON_MAX_LEN {
            return Err(BanError::ReasonTooLong);
        }
        let expires_at = match self.length {
            BanLength::Permanent => None,
            BanLength::For(length) if length.is_positive() => {
                Some(now.checked_add(length).map_err(|_| BanError::NotInFuture)?)
            }
            BanLength::For(_) => return Err(BanError::NotInFuture),
            BanLength::Until(end) if end > now => Some(end),
            BanLength::Until(_) => return Err(BanError::NotInFuture),
        };
        Ok(Ban {
            id,
            scope: self.scope,
            name: self.name,
            ip: self.ip,
            combine: self.combine,
            reason: reason.to_owned(),
            created_by,
            created_at: now,
            expires_at,
            revoked: None,
            source: self.source,
        })
    }

    /// A permanent IP ban for one entry of a legacy ban list. The comment becomes part of the reason,
    /// never a name matcher (comments are free text and would ban too widely).
    pub fn from_legacy(entry: &LegacyEntry, scope: BanScope, file: &str) -> Self {
        let reason = match &entry.comment {
            Some(comment) => format!("Imported: {comment}"),
            None => format!("Imported from {file}"),
        };
        Self {
            scope,
            name: None,
            ip: Some(IpRange::single(entry.ip)),
            combine: Combine::Any,
            reason: reason.chars().take(REASON_MAX_LEN).collect(),
            length: BanLength::Permanent,
            source: BanSource::Imported {
                file: file.to_owned(),
            },
        }
    }
}

/// One entry of ServerManager's or spectre's ban list: `IP:>comment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyEntry {
    pub ip: Ipv4Addr,
    pub comment: Option<String>,
}

/// Parses `IP`, `IP:>comment` (and the `IP::>comment` typo found in real files).
pub fn parse_legacy_entry(entry: &str) -> Option<LegacyEntry> {
    let (ip, comment) = match entry.split_once(":>") {
        Some((ip, comment)) => (ip, Some(comment.trim())),
        None => (entry, None),
    };
    let ip = ip.trim().trim_end_matches(':').parse().ok()?;
    Some(LegacyEntry {
        ip,
        comment: comment.filter(|c| !c.is_empty()).map(str::to_owned),
    })
}

/// The bans in force, ready to check players against. Rebuild it when bans change; checks also take
/// `now`, so a ban stops matching the moment it expires even before the rebuild.
#[derive(Debug, Clone, Default)]
pub struct BanMatcher {
    /// Global bans first, then server bans; each by id.
    bans: Vec<Ban>,
}

impl BanMatcher {
    pub fn new(bans: impl IntoIterator<Item = Ban>, now: Timestamp) -> Self {
        let mut bans: Vec<Ban> = bans
            .into_iter()
            .filter(|ban| ban.is_active(now) && (ban.name.is_some() || ban.ip.is_some()))
            .collect();
        bans.sort_by_key(|ban| (matches!(ban.scope, BanScope::Server(_)), ban.id));
        Self { bans }
    }

    /// The first ban in force on `server` that matches the player.
    pub fn check(
        &self,
        server: ServerId,
        player: &PlayerIdentity<'_>,
        now: Timestamp,
    ) -> Option<&Ban> {
        self.bans
            .iter()
            .find(|ban| ban.applies_to(server) && ban.is_active(now) && ban.matches(player))
    }

    /// When the next ban expires: the supervisor rebuilds then and records "ban expired" events.
    pub fn next_expiry(&self) -> Option<Timestamp> {
        self.bans.iter().filter_map(|ban| ban.expires_at).min()
    }

    /// Bans that were in force when the matcher was built and have expired by `now`.
    pub fn expired_since_built(&self, now: Timestamp) -> impl Iterator<Item = &Ban> {
        self.bans.iter().filter(move |ban| !ban.is_active(now))
    }

    pub fn len(&self) -> usize {
        self.bans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bans.is_empty()
    }
}

/// The in-game lines sent before kicking a banned player: who and why, how long, and an optional
/// appeal hint. Each line is cut to the `asay` width.
pub fn kick_messages(
    ban: &Ban,
    player_name: &str,
    now: Timestamp,
    appeal_hint: Option<&str>,
) -> Vec<AsayLine> {
    let length = match ban.expires_at {
        None => "Ban is permanent".to_owned(),
        Some(end) => format!("Ban ends in {}", remaining(end.duration_since(now))),
    };
    [
        Some(format!("{} banned: {}", player_name.trim(), ban.reason)),
        Some(length),
        appeal_hint.map(str::to_owned),
    ]
    .into_iter()
    .flatten()
    .filter_map(|text| asay_line(&text))
    .collect()
}

/// `2d 3h`, `5h 20m`, `12m`; at least one minute.
fn remaining(duration: SignedDuration) -> String {
    let secs = duration.as_secs().max(60);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    match (days, hours, minutes) {
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Documentation address ranges only (RFC 5737).
    fn ip(text: &str) -> Ipv4Addr {
        text.parse().unwrap()
    }

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    const NOW: &str = "2026-11-11T12:00:00Z";

    fn draft() -> BanDraft {
        BanDraft {
            scope: BanScope::Global,
            name: None,
            ip: None,
            combine: Combine::Any,
            reason: "Team killing".into(),
            length: BanLength::Permanent,
            source: BanSource::Manual,
        }
    }

    fn ban(id: i64, scope: BanScope, name: Option<&str>, ip_range: Option<&str>) -> Ban {
        BanDraft {
            scope,
            name: name.map(|n| NameMatcher::new(NameMode::Exact, n).unwrap()),
            ip: ip_range.map(|r| r.parse().unwrap()),
            ..draft()
        }
        .into_ban(BanId(id), Actor::System, ts(NOW))
        .unwrap()
    }

    #[test]
    fn ip_ranges() {
        let r: IpRange = "192.0.2.77".parse().unwrap();
        assert_eq!(r.prefix(), 32);
        assert!(r.contains(ip("192.0.2.77")));
        assert!(!r.contains(ip("192.0.2.78")));
        assert_eq!(
            "192.0.2.77/24".parse::<IpRange>().unwrap().to_string(),
            "192.0.2.0/24"
        );
        assert_eq!(
            "198.51.100.*".parse::<IpRange>().unwrap().to_string(),
            "198.51.100.0/24"
        );
        assert_eq!(
            "198.51.*.*".parse::<IpRange>().unwrap().to_string(),
            "198.51.0.0/16"
        );
        assert_eq!(
            "10.*.*.*".parse::<IpRange>().unwrap().to_string(),
            "10.0.0.0/8"
        );
        assert!(
            "203.0.113.0/24"
                .parse::<IpRange>()
                .unwrap()
                .contains(ip("203.0.113.200"))
        );
        assert_eq!("*.*.*.*".parse::<IpRange>(), Err(IpRangeError::TooBroad));
        assert_eq!(
            "192.0.2.1/7".parse::<IpRange>(),
            Err(IpRangeError::TooBroad)
        );
        assert_eq!(
            "192.0.2.1/33".parse::<IpRange>(),
            Err(IpRangeError::BadPrefix)
        );
        assert_eq!("192.0.2".parse::<IpRange>(), Err(IpRangeError::Invalid));
        assert_eq!("192.*.2.*".parse::<IpRange>(), Err(IpRangeError::Invalid));
        assert_eq!("player".parse::<IpRange>(), Err(IpRangeError::Invalid));
    }

    #[test]
    fn name_matching() {
        let exact = NameMatcher::new(NameMode::Exact, "  [CZ]  Tomas ").unwrap();
        assert_eq!(exact.value(), "[CZ]  Tomas");
        assert!(exact.matches("[cz] tomas"));
        assert!(!exact.matches("[CZ] Tomas2"));
        let tag = NameMatcher::new(NameMode::Contains, "[occ]").unwrap();
        assert!(tag.matches("-[OCC]-Someone"));
        assert!(!tag.matches("Someone"));
        assert_eq!(
            NameMatcher::new(NameMode::Contains, "ab"),
            Err(BanError::NameTooShort)
        );
        assert_eq!(
            NameMatcher::new(NameMode::Exact, "   "),
            Err(BanError::EmptyName)
        );
    }

    #[test]
    fn drafts_are_validated() {
        let now = ts(NOW);
        assert_eq!(
            draft().into_ban(BanId(1), Actor::System, now),
            Err(BanError::NoMatcher)
        );
        let with_ip = BanDraft {
            ip: Some(IpRange::single(ip("192.0.2.1"))),
            ..draft()
        };
        let no_reason = BanDraft {
            reason: "  ".into(),
            ..with_ip.clone()
        };
        assert_eq!(
            no_reason.into_ban(BanId(1), Actor::System, now),
            Err(BanError::EmptyReason)
        );
        let long_reason = BanDraft {
            reason: "x".repeat(REASON_MAX_LEN + 1),
            ..with_ip.clone()
        };
        assert_eq!(
            long_reason.into_ban(BanId(1), Actor::System, now),
            Err(BanError::ReasonTooLong)
        );
        for length in [
            BanLength::For(SignedDuration::ZERO),
            BanLength::For(SignedDuration::from_hours(-1)),
            BanLength::Until(now),
        ] {
            let past = BanDraft {
                length,
                ..with_ip.clone()
            };
            assert_eq!(
                past.into_ban(BanId(1), Actor::System, now),
                Err(BanError::NotInFuture)
            );
        }
        let week = BanDraft {
            length: BanLength::For(SignedDuration::from_hours(24 * 7)),
            ..with_ip
        }
        .into_ban(BanId(1), Actor::System, now)
        .unwrap();
        assert_eq!(week.expires_at, Some(ts("2026-11-18T12:00:00Z")));
        assert_eq!(week.created_at, now);
    }

    #[test]
    fn bans_expire_and_can_be_revoked() {
        let now = ts(NOW);
        let mut b = ban(1, BanScope::Global, Some("Griefer"), None);
        b.set_expiry(Some(ts("2026-11-11T12:02:00Z")), now).unwrap();
        assert_eq!(b.status(ts("2026-11-11T12:01:59Z")), BanStatus::Active);
        assert_eq!(b.status(ts("2026-11-11T12:02:00Z")), BanStatus::Expired);
        assert_eq!(b.set_expiry(Some(now), now), Err(BanError::NotInFuture));
        b.set_expiry(None, now).unwrap();
        assert_eq!(b.status(ts("2030-01-01T00:00:00Z")), BanStatus::Active);
        b.revoke(Actor::User(crate::model::UserId(7)), now, "appeal accepted")
            .unwrap();
        assert_eq!(b.status(now), BanStatus::Revoked);
        assert_eq!(
            b.revoke(Actor::System, now, "again"),
            Err(BanError::AlreadyRevoked)
        );
        assert_eq!(b.set_expiry(None, now), Err(BanError::AlreadyRevoked));
    }

    #[test]
    fn bans_extend_and_become_permanent() {
        let now = ts(NOW);
        let mut b = ban(1, BanScope::Global, Some("Griefer"), None);
        assert_eq!(
            b.extend(SignedDuration::from_hours(1), now),
            Err(BanError::AlreadyPermanent)
        );
        b.set_expiry(Some(ts("2026-11-11T13:00:00Z")), now).unwrap();
        assert_eq!(
            b.extend(SignedDuration::from_hours(24), now),
            Ok(ts("2026-11-12T13:00:00Z")),
            "from the current end"
        );
        assert_eq!(
            b.extend(SignedDuration::ZERO, now),
            Err(BanError::NotPositive)
        );
        // Expired: extending starts from now and makes it active again.
        let later = ts("2026-11-20T00:00:00Z");
        assert_eq!(b.status(later), BanStatus::Expired);
        assert_eq!(
            b.extend(SignedDuration::from_hours(2), later),
            Ok(ts("2026-11-20T02:00:00Z"))
        );
        assert_eq!(b.status(later), BanStatus::Active);
        b.make_permanent().unwrap();
        assert_eq!(b.expires_at, None);
        assert_eq!(b.make_permanent(), Err(BanError::AlreadyPermanent));
        b.revoke(Actor::System, now, "appeal").unwrap();
        assert_eq!(b.make_permanent(), Err(BanError::AlreadyRevoked));
        assert_eq!(
            b.extend(SignedDuration::from_hours(1), now),
            Err(BanError::AlreadyRevoked)
        );
        assert!(COMMON_REASONS.iter().all(|r| r.len() <= 30));
    }

    #[test]
    fn combining_name_and_ip() {
        let mut b = ban(1, BanScope::Global, Some("Griefer"), Some("192.0.2.0/24"));
        let griefer_elsewhere = PlayerIdentity {
            name: "Griefer",
            ip: Some(ip("198.51.100.9")),
        };
        let other_same_net = PlayerIdentity {
            name: "Friend",
            ip: Some(ip("192.0.2.9")),
        };
        let griefer_unknown_ip = PlayerIdentity {
            name: "griefer",
            ip: None,
        };
        assert!(b.matches(&griefer_elsewhere));
        assert!(b.matches(&other_same_net));
        assert!(b.matches(&griefer_unknown_ip));
        b.combine = Combine::All;
        assert!(!b.matches(&griefer_elsewhere));
        assert!(!b.matches(&other_same_net));
        assert!(!b.matches(&griefer_unknown_ip));
        assert!(b.matches(&PlayerIdentity {
            name: "GRIEFER",
            ip: Some(ip("192.0.2.200"))
        }));
        let ip_only = ban(2, BanScope::Global, None, Some("0.0.0.0/8"));
        assert!(!ip_only.matches(&PlayerIdentity {
            name: "x",
            ip: Some(Ipv4Addr::UNSPECIFIED)
        }));
    }

    #[test]
    fn matcher_scopes_order_and_expiry() {
        let now = ts(NOW);
        let server_a = ServerId(1);
        let server_b = ServerId(2);
        let mut expiring = ban(5, BanScope::Global, Some("Temp"), None);
        expiring.expires_at = Some(ts("2026-11-11T13:00:00Z"));
        let mut revoked = ban(6, BanScope::Global, Some("Forgiven"), None);
        revoked.revoke(Actor::System, now, "ok").unwrap();
        let matcher = BanMatcher::new(
            [
                ban(9, BanScope::Server(server_a), Some("Both"), None),
                ban(3, BanScope::Global, Some("Both"), None),
                ban(4, BanScope::Server(server_a), Some("OnlyA"), None),
                expiring,
                revoked,
            ],
            now,
        );
        assert_eq!(matcher.len(), 4);
        let check = |server, name: &str, at: &str| {
            matcher
                .check(server, &PlayerIdentity { name, ip: None }, ts(at))
                .map(|b| b.id.0)
        };
        assert_eq!(check(server_a, "Both", NOW), Some(3), "global wins");
        assert_eq!(check(server_a, "OnlyA", NOW), Some(4));
        assert_eq!(check(server_b, "OnlyA", NOW), None);
        assert_eq!(check(server_b, "Forgiven", NOW), None);
        assert_eq!(check(server_b, "Temp", "2026-11-11T12:59:59Z"), Some(5));
        assert_eq!(
            check(server_b, "Temp", "2026-11-11T13:00:00Z"),
            None,
            "lifted on time"
        );
        assert_eq!(matcher.next_expiry(), Some(ts("2026-11-11T13:00:00Z")));
        let expired: Vec<_> = matcher
            .expired_since_built(ts("2026-11-11T13:00:00Z"))
            .map(|b| b.id.0)
            .collect();
        assert_eq!(expired, [5]);
    }

    #[test]
    fn kick_message_lines() {
        let now = ts(NOW);
        let mut b = ban(1, BanScope::Global, Some("x"), None);
        b.reason = "Team killing on spawn, repeatedly, after warnings".into();
        let lines = kick_messages(&b, "[CZ] Tomas", now, Some("Appeal: example.org/hd2"));
        let texts: Vec<_> = lines.iter().map(AsayLine::as_str).collect();
        assert_eq!(
            texts,
            [
                "[CZ] Tomas banned: Team killing on spawn, r",
                "Ban is permanent",
                "Appeal: example.org/hd2"
            ]
        );
        b.expires_at = Some(ts("2026-11-13T15:30:00Z"));
        let lines = kick_messages(&b, "\u{160}vejk", now, None);
        assert_eq!(
            lines[0].as_str(),
            "?vejk banned: Team killing on spawn, repeat"
        );
        assert_eq!(lines[1].as_str(), "Ban ends in 2d 3h");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn remaining_time_text() {
        let h = |h: i64, m: i64| SignedDuration::from_secs(h * 3600 + m * 60);
        assert_eq!(remaining(SignedDuration::from_secs(5)), "1m");
        assert_eq!(remaining(h(0, 12)), "12m");
        assert_eq!(remaining(h(5, 0)), "5h");
        assert_eq!(remaining(h(5, 20)), "5h 20m");
        assert_eq!(remaining(h(48, 0)), "2d");
        assert_eq!(remaining(h(51, 59)), "2d 3h");
    }

    #[test]
    fn legacy_entries() {
        assert_eq!(
            parse_legacy_entry("192.0.2.10:>Some Player"),
            Some(LegacyEntry {
                ip: ip("192.0.2.10"),
                comment: Some("Some Player".into())
            })
        );
        assert_eq!(
            parse_legacy_entry("192.0.2.11::>Typo").map(|e| e.ip),
            Some(ip("192.0.2.11"))
        );
        assert_eq!(
            parse_legacy_entry(" 192.0.2.12 "),
            Some(LegacyEntry {
                ip: ip("192.0.2.12"),
                comment: None
            })
        );
        assert_eq!(parse_legacy_entry("192.0.2.13:>  ").unwrap().comment, None);
        assert_eq!(parse_legacy_entry("not an ip:>x"), None);

        let entry = parse_legacy_entry("192.0.2.10:>Some Player").unwrap();
        let b = BanDraft::from_legacy(&entry, BanScope::Server(ServerId(3)), "config.txt")
            .into_ban(BanId(1), Actor::System, ts(NOW))
            .unwrap();
        assert_eq!(b.reason, "Imported: Some Player");
        assert_eq!(b.name, None);
        assert_eq!(b.ip, Some(IpRange::single(ip("192.0.2.10"))));
        assert_eq!(b.expires_at, None);
        assert_eq!(
            b.source,
            BanSource::Imported {
                file: "config.txt".into()
            }
        );
    }

    #[test]
    fn bans_round_trip_through_json() {
        let mut b = ban(
            1,
            BanScope::Server(ServerId(2)),
            Some("Griefer"),
            Some("192.0.2.0/24"),
        );
        b.expires_at = Some(ts("2026-12-01T00:00:00Z"));
        let json = serde_json::to_string(&b).unwrap();
        assert!(json.contains("\"192.0.2.0/24\""), "{json}");
        let back: Ban = serde_json::from_str(&json).unwrap();
        assert_eq!(back, b);
        let broad = json.replace("192.0.2.0/24", "0.0.0.0/0");
        assert!(serde_json::from_str::<Ban>(&broad).is_err());
    }
}
