//! The wire types of the management protocol (`docs/10-management-protocol.md`): JSON-RPC 2.0, one JSON
//! value per line over TCP, between a manager (hd2sm's `NativeBackend`) and a server that can be managed.
//! Shared by the client and by `fake-ds`, the test server. Only data here; no sockets.
//!
//! Every struct tolerates missing and unknown fields, so a newer peer does not break an older one.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The protocol version this code speaks.
pub const PROTOCOL: u32 = 1;

/// A line (one message) is at most this many bytes, the line end included.
pub const MAX_LINE: usize = 65_536;

/// The token file hd2sm writes into a server's folder at each launch.
pub const TOKEN_FILE: &str = "hd2sm_rpc_token.txt";

/// The command-line switches of §2.
pub const ARG_LISTEN: &str = "-rpc";
pub const ARG_TOKEN_FILE: &str = "-rpctokenfile";

pub mod method {
    pub const HELLO: &str = "hello";
    pub const PING: &str = "ping";
    pub const STATUS_GET: &str = "status.get";
    pub const PLAYERS_LIST: &str = "players.list";
    pub const PLAYERS_KICK: &str = "players.kick";
    pub const CHAT_SAY: &str = "chat.say";
    pub const MAP_NEXT: &str = "map.next";
    pub const ROUND_RESTART: &str = "round.restart";
    pub const SERVER_QUIT: &str = "server.quit";
    pub const SETTINGS_SET: &str = "settings.set";
    pub const MAPS_ADD: &str = "maps.add";
    pub const MAPS_REMOVE: &str = "maps.remove";
    pub const CONSOLE_EXEC: &str = "console.exec";
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    pub const EVENTS_UNSUBSCRIBE: &str = "events.unsubscribe";
}

/// Event names, as subscribed to. On the wire a notification's method is [`event::PREFIX`] + name.
pub mod event {
    pub const PREFIX: &str = "event.";
    pub const PLAYER_JOINED: &str = "player_joined";
    pub const PLAYER_IN_GAME: &str = "player_in_game";
    pub const PLAYER_LEFT: &str = "player_left";
    pub const CHAT: &str = "chat";
    pub const MAP_CHANGED: &str = "map_changed";
    pub const ROUND_ENDED: &str = "round_ended";
    pub const SHUTDOWN: &str = "shutdown";
}

pub mod capability {
    pub const EVENTS: &str = "events";
    pub const CHAT: &str = "chat";
    pub const SLOTS: &str = "slots";
    pub const ADDRESSES: &str = "addresses";
    pub const BANS: &str = "bans";
}

pub mod error_code {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const UNKNOWN_METHOD: i64 = -32601;
    pub const BAD_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    pub const UNAUTHORIZED: i64 = -32001;
    pub const UNSUPPORTED_PROTOCOL: i64 = -32002;
    pub const HELLO_REQUIRED: i64 = -32003;
    pub const NO_SUCH_PLAYER: i64 = -32010;
    pub const NOT_HOSTING: i64 = -32011;
    pub const REFUSED: i64 = -32012;
    pub const UNKNOWN_SETTING: i64 = -32013;
    pub const INVALID_VALUE: i64 = -32014;
}

/// Whether text can be a token: 16 to 128 printable ASCII characters without spaces.
pub fn is_token(text: &str) -> bool {
    (16..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic())
}

/// A request, or a notification when `id` is absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Request {
    pub fn new(id: u64, method: &str, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id: Some(Value::from(id)),
            method: method.to_owned(),
            params,
        }
    }

    pub fn notification(method: &str, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id: None,
            method: method.to_owned(),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorObject>,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(ErrorObject {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorObject {
    pub code: i64,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloParams {
    /// The highest version the client speaks.
    pub protocol: u32,
    pub token: String,
    #[serde(default)]
    pub client: String,
}

impl std::fmt::Debug for HelloParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelloParams")
            .field("protocol", &self.protocol)
            .field("token", &"***")
            .field("client", &self.client)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HelloResult {
    /// The version this connection uses.
    pub protocol: u32,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub game_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Player {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
    /// `false` while the player is still loading the map.
    #[serde(default = "yes")]
    pub in_game: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<i32>,
    #[serde(default)]
    pub score: i32,
    #[serde(default)]
    pub deaths: i32,
    #[serde(default)]
    pub ping: u32,
}

fn yes() -> bool {
    true
}

/// `event.chat`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatEvent {
    pub name: String,
    pub text: String,
    #[serde(default)]
    pub team_only: bool,
}

/// `event.round_ended`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RoundEndedEvent {
    #[serde(default)]
    pub teams: Vec<Team>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Team {
    pub name: String,
    #[serde(default)]
    pub score: i32,
}

/// The fields of the UDP status query, plus `hosting`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub hosting: bool,
    pub hostname: String,
    pub version: String,
    pub map: String,
    pub game_type: String,
    pub game_mode: String,
    pub num_players: u16,
    pub max_players: u16,
    pub dedicated: bool,
    pub password: bool,
    pub voice_chat: String,
    pub expansion: bool,
    pub players: Vec<Player>,
    pub teams: Vec<Team>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlayerList {
    #[serde(default)]
    pub players: Vec<Player>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KickParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SayParams {
    /// `\n` starts a new chat line.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NextMapParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapParams {
    pub map: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingParams {
    /// The console variable's name.
    pub name: String,
    /// A number or a string.
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleParams {
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConsoleResult {
    #[serde(default)]
    pub output: Vec<String>,
}

/// Params of `events.subscribe` and `events.unsubscribe`, and their result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Events {
    #[serde(default)]
    pub events: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        assert!(is_token("0123456789abcdef"));
        assert!(!is_token("short"));
        assert!(!is_token("0123456789 abcdef"));
        assert!(!is_token(&"x".repeat(129)));
    }

    #[test]
    fn players_tolerate_missing_fields() {
        let player: Player = serde_json::from_str(r#"{"name":"Bob","extra":1}"#).unwrap();
        assert_eq!(player.name, "Bob");
        assert!(
            player.in_game,
            "in the game unless the server says otherwise"
        );
        assert_eq!(player.slot, None);
        let full: Player = serde_json::from_str(
            r#"{"name":"Bob","slot":3,"address":"198.51.100.9","in_game":false,"team":1}"#,
        )
        .unwrap();
        assert_eq!(full.slot, Some(3));
        assert_eq!(full.address, Some("198.51.100.9".parse().unwrap()));
        assert!(!full.in_game);
    }

    #[test]
    fn requests_and_notifications() {
        let request = Request::new(7, method::PING, Value::Null);
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#
        );
        let note: Request = serde_json::from_str(
            r#"{"jsonrpc":"2.0","method":"event.chat","params":{"name":"a"}}"#,
        )
        .unwrap();
        assert_eq!(note.id, None);
        assert_eq!(note.method.strip_prefix(event::PREFIX), Some(event::CHAT));
    }

    #[test]
    fn hello_debug_hides_the_token() {
        let hello = HelloParams {
            protocol: PROTOCOL,
            token: "secret-secret-secret".into(),
            client: "test".into(),
        };
        assert!(!format!("{hello:?}").contains("secret"));
    }
}
