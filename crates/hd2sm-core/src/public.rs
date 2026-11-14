//! What the public site shows of a server and lets visitors do (`docs/02-plan.md` §11, Phase 5).
//!
//! Every server is **hidden** until an admin lists it: the public site shows nothing an admin did not
//! choose to show. Self-service actions are off until switched on per server, and their thresholds follow
//! §11.1.

use serde::{Deserialize, Serialize};

pub const PUBLIC_DESCRIPTION_MAX: usize = 4000;

/// Whether the public site shows a server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Listing {
    /// On the overview and at its own page.
    Listed,
    /// Only at its own page, for those who have the link.
    Unlisted,
    /// Not at all.
    #[default]
    Hidden,
}

impl Listing {
    pub fn label(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Unlisted => "unlisted (page by link only)",
            Self::Hidden => "hidden",
        }
    }

    /// The server has a public page.
    pub fn has_page(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

/// What visitors may do, and when (§11.1). The backend checks every condition again at request time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelfService {
    /// "Restart server": only for a server meant to run that is unresponsive or has crashed.
    pub restart: bool,
    /// "Load next map": only on an empty server.
    pub next_map: bool,
    /// How long the server must have been unresponsive before visitors may restart it.
    pub unresponsive_seconds: u32,
    /// Between two public restarts of the server.
    pub restart_cooldown_minutes: u32,
    /// Between two public map changes of the server.
    pub next_map_cooldown_minutes: u32,
    /// How long the current map must have run before visitors may skip it.
    pub min_map_seconds: u32,
    /// Public actions one address may take per hour (across servers).
    pub per_ip_per_hour: u32,
}

impl Default for SelfService {
    fn default() -> Self {
        Self {
            restart: false,
            next_map: false,
            unresponsive_seconds: 60,
            restart_cooldown_minutes: 15,
            next_map_cooldown_minutes: 2,
            min_map_seconds: 60,
            per_ip_per_hour: 3,
        }
    }
}

/// A server's public page settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublicSettings {
    pub listing: Listing,
    /// Plain text: paragraphs are separated by blank lines, `https://` links become links.
    pub description: String,
    pub self_service: SelfService,
    /// Its page's own banner and accent colour.
    pub branding: crate::branding::ServerBranding,
}

impl PublicSettings {
    /// Trims the description and checks the ranges.
    pub fn checked(mut self) -> Result<Self, String> {
        self.description = self.description.trim().replace("\r\n", "\n");
        if self.description.chars().count() > PUBLIC_DESCRIPTION_MAX {
            return Err(format!(
                "the description is at most {PUBLIC_DESCRIPTION_MAX} characters"
            ));
        }
        let s = &self.self_service;
        for (value, range, what) in [
            (
                s.unresponsive_seconds,
                30..=600,
                "unresponsive time (seconds)",
            ),
            (
                s.restart_cooldown_minutes,
                1..=1440,
                "restart cooldown (minutes)",
            ),
            (
                s.next_map_cooldown_minutes,
                1..=120,
                "next-map cooldown (minutes)",
            ),
            (
                s.min_map_seconds,
                0..=3600,
                "time a map must have run (seconds)",
            ),
            (s.per_ip_per_hour, 1..=60, "actions per address per hour"),
        ] {
            if !range.contains(&value) {
                return Err(format!(
                    "the {what} must be {}–{}",
                    range.start(),
                    range.end()
                ));
            }
        }
        Ok(self)
    }
}

/// One paragraph of a description: text runs and links, never markup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Paragraph {
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Link { url: String },
    LineBreak,
}

/// Splits a description into paragraphs (blank lines), line breaks and `https://` links. Nothing in it is
/// ever taken as HTML: the page escapes every text part.
pub fn paragraphs(description: &str) -> Vec<Paragraph> {
    let normalized = description.replace("\r\n", "\n");
    normalized
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|paragraph| {
            let mut parts = Vec::new();
            for (n, line) in paragraph.lines().enumerate() {
                if n > 0 {
                    parts.push(Part::LineBreak);
                }
                let mut rest = line;
                while let Some(at) = rest.find("https://") {
                    if at > 0 {
                        parts.push(Part::Text {
                            text: rest[..at].to_owned(),
                        });
                    }
                    let tail = &rest[at..];
                    let end = tail
                        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                        .unwrap_or(tail.len());
                    let mut url = &tail[..end];
                    // A sentence's full stop or closing bracket is not part of the link.
                    while url.ends_with(['.', ',', ')', ';', ':', '!', '?']) {
                        url = &url[..url.len() - 1];
                    }
                    if crate::mods::check_https_url(url).is_ok() {
                        parts.push(Part::Link {
                            url: url.to_owned(),
                        });
                    } else {
                        parts.push(Part::Text {
                            text: url.to_owned(),
                        });
                    }
                    rest = &tail[url.len()..];
                }
                if !rest.is_empty() {
                    parts.push(Part::Text {
                        text: rest.to_owned(),
                    });
                }
            }
            Paragraph { parts }
        })
        .collect()
}

/// A server's condition as the self-service gates need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Running,
    /// Alive but not answering status queries.
    Unresponsive,
    Crashed,
    /// hd2sm gave up restarting it.
    Failed,
    Starting,
    Stopping,
    Stopped,
}

/// The two public actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicAction {
    Restart,
    NextMap,
}

impl PublicAction {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Restart => "restart",
            Self::NextMap => "next_map",
        }
    }

    pub fn from_keyword(text: &str) -> Option<Self> {
        match text {
            "restart" => Some(Self::Restart),
            "next_map" | "next-map" => Some(Self::NextMap),
            _ => None,
        }
    }
}

/// Why a visitor may not take an action now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The server's admins have not switched it on.
    Off,
    /// An admin stopped the server: visitors never start it.
    NotMeantToRun,
    /// It answers: nothing to restart.
    Answering,
    /// It has not been unresponsive long enough yet.
    NotLongEnough { seconds_left: u64 },
    /// Starting or stopping already.
    Busy,
    /// The server's cooldown for this action.
    Cooldown { seconds_left: u64 },
    /// Not hosting a game.
    NotRunning,
    /// Someone is playing.
    Players { count: u32 },
    /// The map started too recently.
    MapJustStarted { seconds_left: u64 },
    /// This visitor's actions for the hour are used up.
    Limit { seconds_left: u64 },
    /// The server did not answer the check made for this request.
    NoAnswer,
    /// Under maintenance: its admins are working on it.
    Maintenance { seconds_left: u64 },
}

fn wait(seconds: u64) -> String {
    if seconds >= 120 {
        format!("{} minutes", seconds.div_ceil(60))
    } else {
        format!("{seconds} seconds")
    }
}

impl Refusal {
    /// What the page says.
    pub fn message(&self) -> String {
        match self {
            Self::Off => "Not offered on this server.".into(),
            Self::NotMeantToRun => "The server was stopped by its admins.".into(),
            Self::Answering => "The server is answering, so it does not need a restart.".into(),
            Self::NotLongEnough { seconds_left } => format!(
                "The server has not been unresponsive for long enough yet: try again in {}.",
                wait(*seconds_left)
            ),
            Self::Busy => "The server is starting or stopping right now.".into(),
            Self::Cooldown { seconds_left } => {
                format!(
                    "This was done recently: try again in {}.",
                    wait(*seconds_left)
                )
            }
            Self::NotRunning => "The server is not running a game.".into(),
            Self::Players { count: 1 } => "Someone is playing.".into(),
            Self::Players { count } => format!("{count} people are playing."),
            Self::MapJustStarted { seconds_left } => format!(
                "The map has only just started: try again in {}.",
                wait(*seconds_left)
            ),
            Self::Limit { seconds_left } => format!(
                "You have used your actions for now: try again in {}.",
                wait(*seconds_left)
            ),
            Self::NoAnswer => "The server did not answer: try again in a moment.".into(),
            Self::Maintenance { seconds_left } => format!(
                "The server is under maintenance: try again in {}.",
                wait(*seconds_left)
            ),
        }
    }

    /// The number a refusal carries (seconds to wait, or players), for a link back to the page.
    pub fn number(&self) -> Option<u64> {
        match self {
            Self::NotLongEnough { seconds_left }
            | Self::Cooldown { seconds_left }
            | Self::MapJustStarted { seconds_left }
            | Self::Limit { seconds_left }
            | Self::Maintenance { seconds_left } => Some(*seconds_left),
            Self::Players { count } => Some(u64::from(*count)),
            _ => None,
        }
    }

    /// The refusal again from its [`code`](Self::code) and [`number`](Self::number) (a link back to the
    /// page); `None` for codes this does not make. Numbers are kept to a day and 64 players.
    pub fn from_code(code: &str, number: Option<u64>) -> Option<Self> {
        let seconds_left = number.unwrap_or(0).clamp(1, 24 * 3600);
        Some(match code {
            "off" => Self::Off,
            "stopped_by_admin" => Self::NotMeantToRun,
            "answering" => Self::Answering,
            "not_long_enough" => Self::NotLongEnough { seconds_left },
            "busy" => Self::Busy,
            "cooldown" => Self::Cooldown { seconds_left },
            "not_running" => Self::NotRunning,
            "players" => Self::Players {
                count: number.unwrap_or(1).clamp(1, 64) as u32,
            },
            "map_just_started" => Self::MapJustStarted { seconds_left },
            "limit" => Self::Limit { seconds_left },
            "no_answer" => Self::NoAnswer,
            "maintenance" => Self::Maintenance { seconds_left },
            _ => return None,
        })
    }

    /// A short code for logs and JSON.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::NotMeantToRun => "stopped_by_admin",
            Self::Answering => "answering",
            Self::NotLongEnough { .. } => "not_long_enough",
            Self::Busy => "busy",
            Self::Cooldown { .. } => "cooldown",
            Self::NotRunning => "not_running",
            Self::Players { .. } => "players",
            Self::MapJustStarted { .. } => "map_just_started",
            Self::Limit { .. } => "limit",
            Self::NoAnswer => "no_answer",
            Self::Maintenance { .. } => "maintenance",
        }
    }
}

/// What the restart gate looks at.
#[derive(Debug, Clone, Copy)]
pub struct RestartFacts {
    /// Seconds of maintenance left (`None`: not under maintenance).
    pub maintenance: Option<u64>,
    pub desired_running: bool,
    pub condition: Condition,
    /// Seconds since the last status reply, when unresponsive.
    pub unresponsive_for: u64,
    /// Seconds since the last public restart of this server.
    pub since_last: Option<u64>,
}

/// "Restart server" (§11.1): only for a server meant to run that hangs or has crashed.
pub fn restart_gate(settings: &SelfService, facts: &RestartFacts) -> Result<(), Refusal> {
    if !settings.restart {
        return Err(Refusal::Off);
    }
    if let Some(seconds_left) = facts.maintenance {
        return Err(Refusal::Maintenance { seconds_left });
    }
    if !facts.desired_running {
        return Err(Refusal::NotMeantToRun);
    }
    match facts.condition {
        Condition::Running => return Err(Refusal::Answering),
        Condition::Starting | Condition::Stopping => return Err(Refusal::Busy),
        Condition::Unresponsive => {
            let threshold = u64::from(settings.unresponsive_seconds);
            if facts.unresponsive_for < threshold {
                return Err(Refusal::NotLongEnough {
                    seconds_left: threshold - facts.unresponsive_for,
                });
            }
        }
        Condition::Crashed | Condition::Failed | Condition::Stopped => {}
    }
    let cooldown = u64::from(settings.restart_cooldown_minutes) * 60;
    if let Some(since) = facts.since_last
        && since < cooldown
    {
        return Err(Refusal::Cooldown {
            seconds_left: cooldown - since,
        });
    }
    Ok(())
}

/// What the next-map gate looks at.
#[derive(Debug, Clone, Copy)]
pub struct NextMapFacts {
    /// Seconds of maintenance left (`None`: not under maintenance).
    pub maintenance: Option<u64>,
    pub condition: Condition,
    /// Players in a status query taken for this request (`None`: no answer).
    pub players_now: Option<u32>,
    /// Players in the player table, when the server's build allows reading it.
    pub players_in_table: Option<u32>,
    /// Seconds the current map has been running, as far as hd2sm saw.
    pub map_for: Option<u64>,
    /// Seconds since the last public map change of this server.
    pub since_last: Option<u64>,
}

/// "Load next map" (§11.1): only on a running, empty server whose map has run for a while.
pub fn next_map_gate(settings: &SelfService, facts: &NextMapFacts) -> Result<(), Refusal> {
    if !settings.next_map {
        return Err(Refusal::Off);
    }
    if let Some(seconds_left) = facts.maintenance {
        return Err(Refusal::Maintenance { seconds_left });
    }
    if facts.condition != Condition::Running {
        return Err(Refusal::NotRunning);
    }
    let Some(players) = facts.players_now else {
        return Err(Refusal::NoAnswer);
    };
    let count = players.max(facts.players_in_table.unwrap_or(0));
    if count > 0 {
        return Err(Refusal::Players { count });
    }
    let min = u64::from(settings.min_map_seconds);
    let ran = facts.map_for.unwrap_or(0);
    if ran < min {
        return Err(Refusal::MapJustStarted {
            seconds_left: min - ran,
        });
    }
    let cooldown = u64::from(settings.next_map_cooldown_minutes) * 60;
    if let Some(since) = facts.since_last
        && since < cooldown
    {
        return Err(Refusal::Cooldown {
            seconds_left: cooldown - since,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> SelfService {
        SelfService {
            restart: true,
            next_map: true,
            ..SelfService::default()
        }
    }

    #[test]
    fn restart_only_for_a_hung_or_crashed_server_meant_to_run() {
        let facts = |desired_running, condition, unresponsive_for, since_last| RestartFacts {
            maintenance: None,
            desired_running,
            condition,
            unresponsive_for,
            since_last,
        };
        let s = on();
        assert_eq!(
            restart_gate(
                &SelfService::default(),
                &facts(true, Condition::Crashed, 0, None)
            ),
            Err(Refusal::Off)
        );
        assert_eq!(
            restart_gate(&s, &facts(false, Condition::Crashed, 0, None)),
            Err(Refusal::NotMeantToRun),
            "never start a server an admin stopped"
        );
        assert_eq!(
            restart_gate(&s, &facts(false, Condition::Stopped, 0, None)),
            Err(Refusal::NotMeantToRun)
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Running, 0, None)),
            Err(Refusal::Answering)
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Starting, 0, None)),
            Err(Refusal::Busy)
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Unresponsive, 20, None)),
            Err(Refusal::NotLongEnough { seconds_left: 40 })
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Unresponsive, 60, None)),
            Ok(())
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Failed, 0, None)),
            Ok(())
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Crashed, 0, Some(600))),
            Err(Refusal::Cooldown { seconds_left: 300 })
        );
        assert_eq!(
            restart_gate(&s, &facts(true, Condition::Crashed, 0, Some(900))),
            Ok(())
        );
        assert_eq!(
            restart_gate(
                &s,
                &RestartFacts {
                    maintenance: Some(1200),
                    ..facts(true, Condition::Crashed, 0, None)
                }
            ),
            Err(Refusal::Maintenance { seconds_left: 1200 }),
            "not during maintenance"
        );
    }

    #[test]
    fn next_map_only_on_an_empty_running_server() {
        let facts = |condition, players_now, players_in_table, map_for, since_last| NextMapFacts {
            maintenance: None,
            condition,
            players_now,
            players_in_table,
            map_for,
            since_last,
        };
        let s = on();
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Unresponsive, Some(0), None, Some(600), None)
            ),
            Err(Refusal::NotRunning)
        );
        assert_eq!(
            next_map_gate(&s, &facts(Condition::Running, None, None, Some(600), None)),
            Err(Refusal::NoAnswer)
        );
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Running, Some(1), None, Some(600), None)
            ),
            Err(Refusal::Players { count: 1 })
        );
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Running, Some(0), Some(2), Some(600), None)
            ),
            Err(Refusal::Players { count: 2 }),
            "the player table counts too (someone still loading)"
        );
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Running, Some(0), Some(0), Some(30), None)
            ),
            Err(Refusal::MapJustStarted { seconds_left: 30 })
        );
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Running, Some(0), Some(0), Some(90), Some(60))
            ),
            Err(Refusal::Cooldown { seconds_left: 60 })
        );
        assert_eq!(
            next_map_gate(
                &s,
                &facts(Condition::Running, Some(0), None, Some(90), None)
            ),
            Ok(())
        );
        assert_eq!(
            Refusal::Cooldown { seconds_left: 600 }.message(),
            "This was done recently: try again in 10 minutes."
        );
        assert_eq!(
            Refusal::Players { count: 3 }.message(),
            "3 people are playing."
        );
        assert_eq!(
            PublicAction::from_keyword("next-map"),
            Some(PublicAction::NextMap)
        );
        for refusal in [
            Refusal::Off,
            Refusal::NotMeantToRun,
            Refusal::Answering,
            Refusal::NotLongEnough { seconds_left: 5 },
            Refusal::Busy,
            Refusal::Cooldown { seconds_left: 600 },
            Refusal::NotRunning,
            Refusal::Players { count: 2 },
            Refusal::MapJustStarted { seconds_left: 30 },
            Refusal::Limit { seconds_left: 3599 },
            Refusal::NoAnswer,
            Refusal::Maintenance { seconds_left: 1800 },
        ] {
            assert_eq!(
                Refusal::from_code(refusal.code(), refusal.number()),
                Some(refusal.clone()),
                "{refusal:?}"
            );
        }
        assert_eq!(Refusal::from_code("nonsense", None), None);
        assert_eq!(
            Refusal::from_code("cooldown", Some(u64::MAX)),
            Some(Refusal::Cooldown {
                seconds_left: 86_400
            })
        );
    }

    #[test]
    fn hidden_and_off_until_said_otherwise() {
        let settings = PublicSettings::default();
        assert_eq!(settings.listing, Listing::Hidden);
        assert!(!settings.listing.has_page());
        assert!(!settings.self_service.restart && !settings.self_service.next_map);
        let partial: PublicSettings = serde_json::from_str(r#"{"listing":"listed"}"#).unwrap();
        assert_eq!(partial.self_service, SelfService::default());
        assert!(Listing::Unlisted.has_page());
    }

    #[test]
    fn checks_ranges_and_length() {
        let mut settings = PublicSettings {
            description: "  Welcome!\r\n".into(),
            ..PublicSettings::default()
        };
        assert_eq!(settings.clone().checked().unwrap().description, "Welcome!");
        settings.self_service.per_ip_per_hour = 0;
        assert!(
            settings
                .clone()
                .checked()
                .unwrap_err()
                .contains("per address")
        );
        settings.self_service.per_ip_per_hour = 3;
        settings.self_service.unresponsive_seconds = 5;
        assert!(settings.clone().checked().is_err());
        settings.self_service.unresponsive_seconds = 60;
        settings.description = "x".repeat(PUBLIC_DESCRIPTION_MAX + 1);
        assert!(settings.checked().is_err());
    }

    #[test]
    fn descriptions_become_paragraphs_with_links_only() {
        let text = "Welcome to <b>our</b> server.\nRules: https://example.org/rules.\n\n\nDiscord (https://discord.example/x) or http://plain.example";
        let parsed = paragraphs(text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0].parts,
            [
                Part::Text {
                    text: "Welcome to <b>our</b> server.".into()
                },
                Part::LineBreak,
                Part::Text {
                    text: "Rules: ".into()
                },
                Part::Link {
                    url: "https://example.org/rules".into()
                },
                Part::Text { text: ".".into() },
            ]
        );
        assert_eq!(
            parsed[1].parts,
            [
                Part::Text {
                    text: "Discord (".into()
                },
                Part::Link {
                    url: "https://discord.example/x".into()
                },
                Part::Text {
                    text: ") or http://plain.example".into()
                },
            ]
        );
        assert!(paragraphs("  \n\n ").is_empty());
    }
}
