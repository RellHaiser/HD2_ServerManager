//! What a reply says about the server, with the keys ServerManager reads (`docs/01-reference-analysis.md`
//! §1.7). Values are kept as sent. A player's `team_` is an index into the team table (axis, allied): on
//! a real server 0 is Axis, 1 Allied and 2 a player still choosing a side (`docs/04-live-check.md`, run 5).
//! The meaning of `gamemode` and `voicechat` is not confirmed yet.

use serde::{Deserialize, Serialize};

use crate::protocol::{RawReply, RequestId, Table};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPlayer {
    pub name: String,
    pub score: i32,
    pub deaths: i32,
    pub ping: u32,
    /// As sent. ServerManager treats values below 2 as playing sides and 2 or more as not on a side.
    pub team: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamScore {
    pub name: String,
    pub score: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub hostname: String,
    pub version: String,
    pub map: String,
    /// The style as the server names it.
    pub game_type: String,
    /// As sent.
    pub game_mode: String,
    pub num_players: u16,
    pub max_players: u16,
    pub dedicated: bool,
    pub password: bool,
    /// As sent.
    pub voice_chat: String,
    pub expansion: bool,
    pub players: Vec<QueryPlayer>,
    pub teams: Vec<TeamScore>,
    /// Keys not listed above, in the order sent.
    pub other: Vec<(String, String)>,
}

const PLAYER_FIELDS: [&str; 5] = ["player_", "score_", "deaths_", "ping_", "team_"];
const TEAM_FIELDS: [&str; 2] = ["team_t", "score_t"];

impl ServerStatus {
    pub fn from_reply(reply: &RawReply) -> Self {
        let mut status = Self::default();
        for (key, value) in &reply.info {
            match key.to_ascii_lowercase().as_str() {
                "hostname" => status.hostname = value.clone(),
                "gamever" => status.version = value.clone(),
                "mapname" => status.map = value.clone(),
                "gametype" => status.game_type = value.clone(),
                "gamemode" => status.game_mode = value.clone(),
                "numplayers" => status.num_players = number(value),
                "maxplayers" => status.max_players = number(value),
                "isdedicated" => status.dedicated = flag(value),
                "password" => status.password = flag(value),
                "voicechat" => status.voice_chat = value.clone(),
                "expansion" => status.expansion = flag(value),
                _ => status.other.push((key.clone(), value.clone())),
            }
        }
        if let Some(table) = &reply.players {
            let [name, score, deaths, ping, team] = PLAYER_FIELDS.map(|field| table.column(field));
            status.players = table
                .rows
                .iter()
                .map(|row| QueryPlayer {
                    name: cell(row, name).to_owned(),
                    score: number(cell(row, score)),
                    deaths: number(cell(row, deaths)),
                    ping: number(cell(row, ping)),
                    team: number(cell(row, team)),
                })
                .collect();
        }
        if let Some(table) = &reply.teams {
            let [name, score] = TEAM_FIELDS.map(|field| table.column(field));
            status.teams = table
                .rows
                .iter()
                .map(|row| TeamScore {
                    name: cell(row, name).to_owned(),
                    score: number(cell(row, score)),
                })
                .collect();
        }
        status
    }

    /// The game port the replying server reports (`hostport`), if it sent one. Lets a manager check that
    /// the reply on a query port really comes from the server it asked: a server whose ports are taken
    /// moves its query port elsewhere (spike S5).
    pub fn host_port(&self) -> Option<u16> {
        self.other
            .iter()
            .find(|(key, _)| key == "hostport")
            .and_then(|(_, value)| value.trim().parse().ok())
    }

    /// ServerManager's test for "the server is up": hostname, version, map and game type all present.
    pub fn is_hosting(&self) -> bool {
        [&self.hostname, &self.version, &self.map, &self.game_type]
            .iter()
            .all(|value| !value.trim().is_empty())
    }

    /// The reply the fake responder sends for this status.
    pub fn to_reply(&self, request_id: RequestId) -> RawReply {
        let bool_text = |on: bool| if on { "1" } else { "0" }.to_owned();
        let mut info = vec![
            ("hostname".to_owned(), self.hostname.clone()),
            ("gamever".to_owned(), self.version.clone()),
            ("mapname".to_owned(), self.map.clone()),
            ("numplayers".to_owned(), self.num_players.to_string()),
            ("maxplayers".to_owned(), self.max_players.to_string()),
            ("gamemode".to_owned(), self.game_mode.clone()),
            ("gametype".to_owned(), self.game_type.clone()),
            ("isdedicated".to_owned(), bool_text(self.dedicated)),
            ("password".to_owned(), bool_text(self.password)),
            ("voicechat".to_owned(), self.voice_chat.clone()),
            ("expansion".to_owned(), bool_text(self.expansion)),
        ];
        info.extend(self.other.iter().cloned());
        let players = Table {
            fields: PLAYER_FIELDS.map(str::to_owned).to_vec(),
            rows: self
                .players
                .iter()
                .map(|p| {
                    vec![
                        p.name.clone(),
                        p.score.to_string(),
                        p.deaths.to_string(),
                        p.ping.to_string(),
                        p.team.to_string(),
                    ]
                })
                .collect(),
        };
        let teams = Table {
            fields: TEAM_FIELDS.map(str::to_owned).to_vec(),
            rows: self
                .teams
                .iter()
                .map(|t| vec![t.name.clone(), t.score.to_string()])
                .collect(),
        };
        RawReply {
            request_id,
            info,
            players: Some(players),
            teams: Some(teams),
        }
    }
}

fn cell(row: &[String], column: Option<usize>) -> &str {
    column.and_then(|i| row.get(i)).map_or("", String::as_str)
}

/// Lenient number: surrounding spaces ignored, anything unreadable (or out of range) is 0.
fn number<T: std::str::FromStr + Default>(text: &str) -> T {
    text.trim().parse().unwrap_or_default()
}

fn flag(text: &str) -> bool {
    number::<i64>(text) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{encode_reply, parse_reply};

    fn fixture_status() -> ServerStatus {
        let reply = parse_reply(&crate::protocol::tests::fixture()).unwrap();
        ServerStatus::from_reply(&reply)
    }

    #[test]
    fn reads_the_fixture() {
        let status = fixture_status();
        assert_eq!(status.hostname, "Coop #1");
        assert_eq!(status.version, "1.1");
        assert_eq!(status.map, "Libya1");
        assert_eq!(status.game_type, "cooperative");
        assert_eq!((status.num_players, status.max_players), (2, 6));
        assert!(status.dedicated && status.expansion && !status.password);
        assert_eq!(
            status.players,
            [
                QueryPlayer {
                    name: "Alpha".into(),
                    score: 5,
                    deaths: 1,
                    ping: 45,
                    team: 0
                },
                QueryPlayer {
                    name: "\u{160}vejk".into(),
                    score: 0,
                    deaths: 3,
                    ping: 120,
                    team: 1
                },
            ]
        );
        assert_eq!(
            status.teams,
            [
                TeamScore {
                    name: "Axis".into(),
                    score: 5
                },
                TeamScore {
                    name: "Allied".into(),
                    score: 2
                }
            ]
        );
        assert!(status.other.is_empty());
        assert!(status.is_hosting());
    }

    #[test]
    fn hosting_needs_the_four_keys() {
        let mut status = fixture_status();
        status.map = " ".into();
        assert!(!status.is_hosting());
        assert!(!ServerStatus::default().is_hosting());
    }

    #[test]
    fn fields_in_another_order_or_missing() {
        let reply = RawReply {
            request_id: *b"abcd",
            info: vec![
                ("NumPlayers".into(), " 3 ".into()),
                ("hostport".into(), "11001".into()),
            ],
            players: Some(Table {
                fields: vec!["ping_".into(), "player_".into()],
                rows: vec![vec!["x".into(), "Bravo".into()]],
            }),
            teams: None,
        };
        let status = ServerStatus::from_reply(&reply);
        assert_eq!(status.num_players, 3);
        assert_eq!(status.other, [("hostport".to_owned(), "11001".to_owned())]);
        assert_eq!(status.players[0].name, "Bravo");
        assert_eq!(status.players[0].ping, 0, "unreadable numbers are 0");
        assert_eq!(status.players[0].team, 0);
    }

    #[test]
    fn status_round_trips_through_the_wire() {
        let status = fixture_status();
        let bytes = encode_reply(&status.to_reply(*b"wxyz"));
        let reply = parse_reply(&bytes).unwrap();
        assert_eq!(reply.request_id, *b"wxyz");
        assert_eq!(ServerStatus::from_reply(&reply), status);
    }
}
