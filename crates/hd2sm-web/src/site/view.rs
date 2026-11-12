//! What the public site shows, built from snapshots and the store only (`docs/02-plan.md` §11, Phase 5b).
//!
//! Nothing here reads the player table: that is where addresses are. Players come from the status query
//! (name, side, score, deaths, ping), and nothing else about a player is ever copied into these types.

use hd2sm_core::access::Side;
use hd2sm_core::metrics::Resolution;
use hd2sm_core::model::{Profile, ServerId};
use hd2sm_core::public::{Listing, Paragraph, PublicSettings, paragraphs};
use hd2sm_store::{ServerRecord, StoreError};
use hd2sm_supervisor::{ServerSnapshot, ServerState};
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;

use crate::backend::Backend;
use crate::live::server_series;

/// A server's state as visitors see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicStatus {
    Online,
    Starting,
    Unresponsive,
    Offline,
}

impl PublicStatus {
    pub fn of(state: ServerState) -> Self {
        match state {
            ServerState::Running => Self::Online,
            ServerState::Starting { .. } => Self::Starting,
            ServerState::Unresponsive => Self::Unresponsive,
            _ => Self::Offline,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Starting => "starting",
            Self::Unresponsive => "not answering",
            Self::Offline => "offline",
        }
    }

    /// The page's class for it.
    pub fn css(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Starting => "starting",
            Self::Unresponsive => "not-answering",
            Self::Offline => "offline",
        }
    }
}

/// One server on the overview.
#[derive(Debug, Clone, Serialize)]
pub struct PublicServer {
    pub slug: String,
    pub name: String,
    pub status: PublicStatus,
    pub map: Option<String>,
    pub style: Option<String>,
    pub players: u16,
    pub max_players: u16,
    pub password: bool,
    pub modded: bool,
    /// `host:port` players connect to, when the installation says which host that is.
    pub address: Option<String>,
    /// Hosting since (online or not answering).
    pub up_since: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RotationEntry {
    pub name: String,
    pub current: bool,
    pub next: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicPlayer {
    pub name: String,
    /// `axis` or `allied`, once the player has chosen.
    pub side: Option<&'static str>,
    pub score: i32,
    pub deaths: i32,
    pub ping: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicTeam {
    pub name: String,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rule {
    pub name: &'static str,
    pub value: String,
}

/// The highest player count of each quarter hour.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPoint {
    pub at: Timestamp,
    pub players: u16,
}

/// A server's own page.
#[derive(Debug, Clone, Serialize)]
pub struct PublicServerPage {
    #[serde(flatten)]
    pub server: PublicServer,
    pub description: Vec<Paragraph>,
    pub rotation: Vec<RotationEntry>,
    pub players_now: Vec<PublicPlayer>,
    pub teams: Vec<PublicTeam>,
    pub rules: Vec<Rule>,
    pub history: Vec<HistoryPoint>,
}

fn yes_no(value: bool) -> String {
    if value { "on" } else { "off" }.to_owned()
}

fn rules(profile: &Profile) -> Vec<Rule> {
    let p = profile;
    let mut rules = vec![
        Rule {
            name: "Style",
            value: p.style.display_name().to_owned(),
        },
        Rule {
            name: "Players",
            value: format!("up to {}", p.max_clients),
        },
    ];
    if p.style.is_cooperative() {
        rules.push(Rule {
            name: "Difficulty",
            value: match p.coop_difficulty {
                hd2sm_core::model::Difficulty::Easy => "easy",
                hd2sm_core::model::Difficulty::Normal => "normal",
                hd2sm_core::model::Difficulty::Hard => "hard",
                hd2sm_core::model::Difficulty::VeryHard => "very hard",
            }
            .to_owned(),
        });
    } else {
        rules.push(Rule {
            name: "Round",
            value: if p.round_limit == 0 {
                "no time limit".into()
            } else {
                format!("{} min", p.round_limit)
            },
        });
        rules.push(Rule {
            name: "Respawn",
            value: if p.allow_respawn {
                format!("after {} s", p.respawn_time)
            } else {
                "off".into()
            },
        });
        rules.push(Rule {
            name: "Friendly fire",
            value: yes_no(p.friendly_fire),
        });
    }
    rules.extend([
        Rule {
            name: "Third-person view",
            value: yes_no(p.third_person_view),
        },
        Rule {
            name: "Crosshair",
            value: yes_no(p.allow_crosshair),
        },
        Rule {
            name: "Vehicles",
            value: yes_no(p.allow_vehicles),
        },
    ]);
    rules
}

/// The current map's place in the rotation, and the one after it.
fn rotation(profile: &Profile, current: Option<&str>) -> Vec<RotationEntry> {
    let names: Vec<&str> = profile.rotation.iter().map(|m| m.as_str()).collect();
    let at = current.and_then(|map| names.iter().position(|n| n.eq_ignore_ascii_case(map)));
    let next = at.map(|i| (i + 1) % names.len().max(1));
    names
        .iter()
        .enumerate()
        .map(|(i, name)| RotationEntry {
            name: (*name).to_owned(),
            current: Some(i) == at,
            next: Some(i) == next && names.len() > 1,
        })
        .collect()
}

pub(crate) struct Context<'a> {
    pub backend: &'a dyn Backend,
    /// The host players connect to.
    pub address: Option<&'a str>,
}

impl Context<'_> {
    async fn active_profile(&self, server: &ServerRecord) -> Option<Profile> {
        let id = server.active_profile?;
        self.backend
            .store()
            .profile(id)
            .await
            .ok()
            .map(|p| p.profile)
    }

    async fn summary(
        &self,
        server: &ServerRecord,
        snapshot: Option<&ServerSnapshot>,
        profile: Option<&Profile>,
    ) -> Result<PublicServer, StoreError> {
        let state = snapshot.map_or(ServerState::Stopped, |s| s.state);
        let status = snapshot
            .filter(|_| state.is_up())
            .and_then(|s| s.status.as_ref());
        let modded = self
            .backend
            .store()
            .instance(server.id)
            .await?
            .is_some_and(|i| !i.mods.is_empty());
        Ok(PublicServer {
            slug: server.settings.slug.clone(),
            name: profile.map_or_else(
                || server.settings.name.clone(),
                |p| p.session_name.as_str().to_owned(),
            ),
            status: PublicStatus::of(state),
            map: status.map(|s| s.map.clone()),
            style: status
                .map(|s| s.game_type.clone())
                .or_else(|| profile.map(|p| p.style.display_name().to_owned())),
            players: status.map_or(0, |s| s.num_players),
            max_players: status
                .map(|s| s.max_players)
                .or_else(|| profile.map(|p| p.max_clients))
                .unwrap_or(0),
            password: status
                .map(|s| s.password)
                .unwrap_or_else(|| profile.is_some_and(|p| p.password.is_some())),
            modded,
            address: self
                .address
                .map(|host| format!("{host}:{}", server.settings.port.get())),
            up_since: snapshot
                .filter(|_| state.is_up())
                .and_then(|s| s.hosting_since),
        })
    }

    /// The listed servers, by name.
    pub async fn overview(&self) -> Result<Vec<PublicServer>, StoreError> {
        let store = self.backend.store();
        let listed: Vec<ServerId> = store
            .all_public_settings()
            .await?
            .into_iter()
            .filter(|(_, settings)| settings.listing == Listing::Listed)
            .map(|(id, _)| id)
            .collect();
        let snapshots = self.backend.snapshots().await;
        let mut out = Vec::new();
        for id in listed {
            let server = store.server(id).await?;
            let profile = self.active_profile(&server).await;
            let snapshot = snapshots.iter().find(|s| s.id == id);
            out.push(self.summary(&server, snapshot, profile.as_ref()).await?);
        }
        out.sort_by_key(|s| s.name.to_lowercase());
        Ok(out)
    }

    /// A listed or unlisted server's page; `None` for hidden or unknown servers.
    pub async fn page(
        &self,
        slug: &str,
        now: Timestamp,
    ) -> Result<Option<PublicServerPage>, StoreError> {
        let store = self.backend.store();
        let server = match store.server_by_slug(slug.to_owned()).await {
            Ok(server) => server,
            Err(StoreError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let settings: PublicSettings = store.public_settings(server.id).await?;
        if !settings.listing.has_page() {
            return Ok(None);
        }
        let snapshot = self.backend.snapshot(server.id).await;
        let profile = self.active_profile(&server).await;
        let summary = self
            .summary(&server, snapshot.as_ref(), profile.as_ref())
            .await?;
        let status = snapshot
            .as_ref()
            .filter(|s| s.state.is_up())
            .and_then(|s| s.status.as_ref());
        let players_now = status
            .map(|s| {
                s.players
                    .iter()
                    .map(|p| PublicPlayer {
                        name: p.name.clone(),
                        side: Side::from_team(p.team).map(|side| match side {
                            Side::Axis => "axis",
                            Side::Allied => "allied",
                        }),
                        score: p.score,
                        deaths: p.deaths,
                        ping: p.ping,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let teams = status
            .map(|s| {
                s.teams
                    .iter()
                    .map(|t| PublicTeam {
                        name: t.name.clone(),
                        score: t.score,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let from = now
            .checked_sub(SignedDuration::from_hours(24))
            .unwrap_or(now);
        let history = store
            .metrics(Resolution::QuarterHour, server_series(server.id), from, now)
            .await?
            .into_iter()
            .filter_map(|rollup| {
                rollup.values.get("players").map(|stat| HistoryPoint {
                    at: rollup.start,
                    players: stat.max.max(0.0).round() as u16,
                })
            })
            .collect();
        Ok(Some(PublicServerPage {
            description: paragraphs(&settings.description),
            rotation: profile
                .as_ref()
                .map(|p| rotation(p, summary.map.as_deref()))
                .unwrap_or_default(),
            rules: profile.as_ref().map(rules).unwrap_or_default(),
            server: summary,
            players_now,
            teams,
            history,
        }))
    }
}

#[cfg(test)]
mod tests {
    use hd2sm_core::console::{MapName, SessionName};
    use hd2sm_core::model::Style;

    use super::*;

    #[test]
    fn rotation_marks_current_and_next() {
        let profile = Profile::new(
            "Main",
            SessionName::new("x").unwrap(),
            Style::Objectives,
            ["Alps3", "Africa1", "Brest"]
                .map(|m| MapName::new(m).unwrap())
                .to_vec(),
        );
        let marks = |current| {
            rotation(&profile, current)
                .into_iter()
                .map(|e| (e.current, e.next))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            marks(Some("brest")),
            [(false, true), (false, false), (true, false)],
            "the next one wraps around"
        );
        assert_eq!(marks(None), [(false, false); 3]);
        assert_eq!(
            PublicStatus::of(ServerState::Crashed),
            PublicStatus::Offline
        );
        let named: Vec<&str> = rules(&profile).iter().map(|r| r.name).collect();
        assert!(named.contains(&"Respawn") && !named.contains(&"Difficulty"));
    }
}
