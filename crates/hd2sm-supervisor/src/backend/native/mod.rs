//! A server that speaks the management protocol (`docs/10-management-protocol.md`): the rewritten
//! dedicated server, on any OS. Status, players and commands are requests over one TCP connection; the
//! server's events tell hd2sm to look again at once rather than at its next poll.
//!
//! - **Launch**: hd2sm makes a token for every launch, writes it to [`TOKEN_FILE`] in the server's folder
//!   and adds `-rpc <address> -rpctokenfile <file>` to the command line. A token set by hand
//!   ([`NativeConfig::token`]) is used as it is, for a server whose config holds the same one.
//! - **Connection**: made when first needed and again after it breaks; every connection starts with
//!   `hello`. A server taken over after hd2sm restarted is reached with the token still in its folder.
//! - **Process**: launching, watching and ending it stay with the host, as for the legacy backend.

mod rpc;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hd2sm_core::console::ConsoleCmd;
use hd2sm_core::host::{LaunchRequest, SlotPlayer};
use hd2sm_core::management::{
    self as wire, ARG_LISTEN, ARG_TOKEN_FILE, PROTOCOL, TOKEN_FILE, capability, event, method,
};
use hd2sm_core::placeholders::BREAK;
use hd2sm_query::{QueryPlayer, QueryResult, ServerStatus, TeamScore};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;
use tokio::time::Instant;

use self::rpc::{Connection, RpcError};
use super::{
    BackendEvent, Capabilities, Player, PlayerRead, SendError, ServerBackend, ServerCommand, Target,
};

/// How to reach a native server.
#[derive(Clone, PartialEq, Eq)]
pub struct NativeConfig {
    /// Where the server listens for management connections; hd2sm tells a server it launches to listen
    /// there.
    pub host: IpAddr,
    /// The TCP port; `None`: the game port's number (TCP and UDP ports are separate).
    pub port: Option<u16>,
    /// A token set by hand, the same as `rpctoken` in the server's config. `None`: hd2sm makes one for
    /// every launch and hands it over in [`TOKEN_FILE`].
    pub token: Option<String>,
    /// How long to wait for a connection and for each answer.
    pub timeout: Duration,
    /// How hd2sm names itself in `hello`.
    pub client: String,
}

impl NativeConfig {
    /// A server on this computer, launched by hd2sm, with a token per launch.
    pub fn local() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            token: None,
            timeout: hd2sm_query::DEFAULT_TIMEOUT,
            client: format!("hd2sm/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    fn address(&self, target: Target) -> SocketAddr {
        SocketAddr::new(self.host, self.port.unwrap_or(target.port.get()))
    }
}

impl std::fmt::Debug for NativeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("timeout", &self.timeout)
            .field("client", &self.client)
            .finish()
    }
}

/// A server reached through the management protocol.
pub struct NativeBackend {
    config: NativeConfig,
    /// The server's folder, where the token file is.
    game_dir: Option<PathBuf>,
    /// The token made for the running process (`None`: taken over, or not started by this backend).
    launch_token: Option<String>,
    /// Where the server was last asked for its status; commands go to the same place.
    target: Option<Target>,
    connection: Option<Connection>,
    /// A management server answered a `hello` (even with a refusal) since the process was attached.
    answered: bool,
    capabilities: Capabilities,
    events: Vec<BackendEvent>,
    warnings: Vec<String>,
}

impl NativeBackend {
    /// What every native server offers; the rest comes with its `hello`.
    pub const BASE_CAPABILITIES: Capabilities = Capabilities {
        remote: true,
        native_events: false,
        chat_events: false,
        server_side_bans: false,
        structured_commands: true,
        player_slots: false,
        player_ips: false,
    };

    pub fn new(config: NativeConfig) -> Self {
        Self {
            config,
            game_dir: None,
            launch_token: None,
            target: None,
            connection: None,
            answered: false,
            capabilities: Self::BASE_CAPABILITIES,
            events: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Whether a management server has answered since the process was attached: with a welcome or with a
    /// refusal, but not with silence or a closed port. Tells a native server from one that only looks
    /// like it might be.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// The token to say hello with: the one set by hand, the one made at launch, or the one a previous
    /// hd2sm left in the server's folder.
    async fn token(&mut self) -> Result<String, RpcError> {
        if let Some(token) = self.config.token.clone().or(self.launch_token.clone()) {
            return Ok(token);
        }
        let Some(path) = self.game_dir.as_ref().map(|dir| dir.join(TOKEN_FILE)) else {
            return Err(RpcError::Transport(
                "no management token: the server was not started by hd2sm and none is set"
                    .to_owned(),
            ));
        };
        let read = spawn_blocking(move || std::fs::read_to_string(path)).await;
        let token = match read {
            Ok(Ok(text)) => text.lines().next().unwrap_or("").trim().to_owned(),
            Ok(Err(error)) => {
                return Err(RpcError::Transport(format!(
                    "cannot read the management token ({TOKEN_FILE}): {error}"
                )));
            }
            Err(_) => {
                return Err(RpcError::Transport(
                    "reading the token was cut short".to_owned(),
                ));
            }
        };
        if !wire::is_token(&token) {
            return Err(RpcError::Transport(format!(
                "{TOKEN_FILE} does not hold a management token"
            )));
        }
        self.launch_token = Some(token.clone());
        Ok(token)
    }

    /// Connects and says hello, by `deadline`.
    async fn connect(&mut self, target: Target, deadline: Instant) -> Result<Connection, RpcError> {
        let token = self.token().await?;
        let mut connection = Connection::connect(self.config.address(target), deadline).await?;
        let wait = deadline.saturating_duration_since(Instant::now());
        let greeting = wire::HelloParams {
            protocol: PROTOCOL,
            token,
            client: self.config.client.clone(),
        };
        let hello: wire::HelloResult = match connection.call(method::HELLO, greeting, wait).await {
            Ok(hello) => hello,
            Err(error) => {
                self.answered |= matches!(error, RpcError::Remote { .. });
                return Err(error);
            }
        };
        self.answered = true;
        if hello.protocol != PROTOCOL {
            return Err(RpcError::Transport(format!(
                "the server speaks management protocol {}, hd2sm speaks {PROTOCOL}",
                hello.protocol
            )));
        }
        let has = |name: &str| hello.capabilities.iter().any(|c| c == name);
        self.capabilities = Capabilities {
            native_events: has(capability::EVENTS),
            chat_events: has(capability::CHAT),
            server_side_bans: has(capability::BANS),
            player_slots: has(capability::SLOTS),
            player_ips: has(capability::ADDRESSES),
            ..Self::BASE_CAPABILITIES
        };
        if self.capabilities.native_events {
            let mut events = vec![
                event::PLAYER_JOINED,
                event::PLAYER_IN_GAME,
                event::PLAYER_LEFT,
                event::MAP_CHANGED,
                event::ROUND_ENDED,
            ];
            if self.capabilities.chat_events {
                events.push(event::CHAT);
            }
            let wanted = wire::Events {
                events: events.into_iter().map(str::to_owned).collect(),
            };
            let wait = deadline.saturating_duration_since(Instant::now());
            let _: wire::Events = connection
                .call(method::EVENTS_SUBSCRIBE, wanted, wait)
                .await?;
        }
        Ok(connection)
    }

    /// One request, connecting first if needed. A broken connection is dropped, to be made again at the
    /// next request.
    async fn request<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<T, RpcError> {
        let Some(target) = self.target else {
            return Err(RpcError::Transport(
                "the server has not been asked for its status yet".to_owned(),
            ));
        };
        let deadline = Instant::now() + self.config.timeout;
        let mut connection = match self.connection.take() {
            Some(connection) => connection,
            None => self.connect(target, deadline).await?,
        };
        let wait = deadline.saturating_duration_since(Instant::now());
        let result = connection.call(method, params, wait).await;
        self.note(&mut connection);
        if result
            .as_ref()
            .map_or_else(RpcError::connection_usable, |_| true)
        {
            self.connection = Some(connection);
        }
        result
    }

    /// Turns the events a connection received into what the actor should do about them: a fresh look
    /// once however many arrived, and every chat line and round end, in order. An event with
    /// parameters it cannot read is dropped.
    fn note(&mut self, connection: &mut Connection) {
        for notification in connection.take_notifications() {
            let event = match notification.event.as_str() {
                event::PLAYER_JOINED | event::PLAYER_IN_GAME | event::PLAYER_LEFT => {
                    BackendEvent::PlayersChanged
                }
                event::MAP_CHANGED => BackendEvent::StatusChanged,
                event::CHAT => match serde_json::from_value::<wire::ChatEvent>(notification.params)
                {
                    Ok(chat) => BackendEvent::Chat {
                        name: chat.name,
                        text: chat.text,
                        team_only: chat.team_only,
                    },
                    Err(_) => continue,
                },
                event::ROUND_ENDED => {
                    match serde_json::from_value::<wire::RoundEndedEvent>(notification.params) {
                        Ok(round) => BackendEvent::RoundEnded { teams: round.teams },
                        Err(_) => continue,
                    }
                }
                _ => continue,
            };
            let fresh_look = matches!(
                event,
                BackendEvent::PlayersChanged | BackendEvent::StatusChanged
            );
            if !fresh_look || !self.events.contains(&event) {
                self.events.push(event);
            }
        }
    }

    async fn command(&mut self, method: &str, params: impl Serialize) -> Result<(), SendError> {
        match self.request::<Value>(method, params).await {
            Ok(_) => Ok(()),
            Err(RpcError::Remote { message, .. }) => Err(SendError::Refused(message)),
            Err(RpcError::Transport(_) | RpcError::Closed) => Err(SendError::Unreachable),
        }
    }
}

fn status_from(status: wire::Status) -> ServerStatus {
    ServerStatus {
        hostname: status.hostname,
        version: status.version,
        map: status.map,
        game_type: status.game_type,
        game_mode: status.game_mode,
        num_players: status.num_players,
        max_players: status.max_players,
        dedicated: status.dedicated,
        password: status.password,
        voice_chat: status.voice_chat,
        expansion: status.expansion,
        players: status
            .players
            .into_iter()
            .map(|p| QueryPlayer {
                name: p.name,
                score: p.score,
                deaths: p.deaths,
                ping: p.ping,
                // The status query's value for a player not on a side yet.
                team: p.team.unwrap_or(2),
            })
            .collect(),
        teams: status
            .teams
            .into_iter()
            .map(|t| TeamScore {
                name: t.name,
                score: t.score,
            })
            .collect(),
        other: Vec::new(),
    }
}

fn ipv4(address: Option<IpAddr>) -> Option<Ipv4Addr> {
    match address? {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(ip) => ip.to_ipv4_mapped(),
    }
}

/// The names of the last status, when the player list cannot be had: as the legacy backend does.
fn players_of(status: Option<&ServerStatus>) -> Vec<Player> {
    status
        .iter()
        .flat_map(|s| &s.players)
        .map(|p| Player {
            slot: None,
            name: p.name.clone(),
            ip: None,
            in_game: true,
            team: Some(p.team),
        })
        .collect()
}

/// A token nobody can guess: 64 hex digits.
fn new_token() -> String {
    use rand::RngExt;
    let bytes: [u8; 32] = rand::rng().random();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Writes the token where the server reads it; only the owner may read it where the OS has file modes.
fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    writeln!(file, "{token}")
}

impl<P: Send + 'static> ServerBackend<P> for NativeBackend {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    async fn prepare_launch(
        &mut self,
        target: Target,
        request: &mut LaunchRequest,
    ) -> Result<(), String> {
        self.connection = None;
        self.launch_token = None;
        self.answered = false;
        request.args.push(ARG_LISTEN.to_owned());
        request.args.push(self.config.address(target).to_string());
        if self.config.token.is_some() {
            return Ok(());
        }
        let token = new_token();
        let path = request.game_dir.join(TOKEN_FILE);
        let contents = token.clone();
        match spawn_blocking(move || write_token(&path, &contents)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(format!(
                    "cannot write the management token ({TOKEN_FILE}): {error}"
                ));
            }
            Err(_) => return Err("writing the management token was cut short".to_owned()),
        }
        request.args.push(ARG_TOKEN_FILE.to_owned());
        request.args.push(TOKEN_FILE.to_owned());
        self.launch_token = Some(token);
        Ok(())
    }

    fn attach(&mut self, _process: Arc<Mutex<P>>, game_dir: &Path, target: Target) {
        self.game_dir = Some(game_dir.to_path_buf());
        self.target = Some(target);
        self.connection = None;
        self.answered = false;
        self.events.clear();
    }

    fn detach(&mut self) {
        self.connection = None;
        self.launch_token = None;
        self.answered = false;
        self.events.clear();
        self.capabilities = Self::BASE_CAPABILITIES;
    }

    async fn status(&mut self, target: Target) -> Result<Option<QueryResult>, String> {
        self.target = Some(target);
        let asked = Instant::now();
        let status: wire::Status = self
            .request(method::STATUS_GET, json!({}))
            .await
            .map_err(|error| error.to_string())?;
        if !status.hosting {
            return Err("the server answers but is not hosting yet".to_owned());
        }
        Ok(Some(QueryResult {
            status: status_from(status),
            rtt: asked.elapsed(),
        }))
    }

    async fn players(&mut self, status: Option<&ServerStatus>) -> PlayerRead {
        let list: wire::PlayerList = match self.request(method::PLAYERS_LIST, json!({})).await {
            Ok(list) => list,
            Err(error) => {
                return PlayerRead {
                    players: players_of(status),
                    slots: Err(format!("the player list could not be had: {error}")),
                };
            }
        };
        let players = list
            .players
            .iter()
            .map(|p| Player {
                slot: p.slot,
                name: p.name.clone(),
                ip: ipv4(p.address),
                in_game: p.in_game,
                team: p.team,
            })
            .collect();
        let mut slots: Vec<SlotPlayer> = list
            .players
            .iter()
            .filter_map(|p| {
                Some(SlotPlayer {
                    slot: p.slot?,
                    name: p.name.clone(),
                    ip: ipv4(p.address),
                    in_game: p.in_game,
                })
            })
            .collect();
        slots.sort_by_key(|p| p.slot);
        let slots = if slots.len() == list.players.len() {
            Ok(slots)
        } else {
            Err("this server does not give its players' slots".to_owned())
        };
        PlayerRead { players, slots }
    }

    async fn send(&mut self, command: ServerCommand) -> Result<(), SendError> {
        match command {
            ServerCommand::Say(text) => {
                let text = text.replace(BREAK, "\n");
                self.command(method::CHAT_SAY, wire::SayParams { text })
                    .await
            }
            ServerCommand::Kick { slot, name } => {
                let params = wire::KickParams {
                    name,
                    slot,
                    reason: None,
                };
                self.command(method::PLAYERS_KICK, params).await
            }
            ServerCommand::NextMap => {
                self.command(method::MAP_NEXT, wire::NextMapParams::default())
                    .await
            }
            ServerCommand::RestartRound => self.command(method::ROUND_RESTART, json!({})).await,
            ServerCommand::Quit => {
                let result = self.request::<Value>(method::SERVER_QUIT, json!({})).await;
                self.connection = None;
                match result {
                    // A server that ended before its answer got out has still quit.
                    Ok(_) | Err(RpcError::Closed) => Ok(()),
                    Err(RpcError::Remote { message, .. }) => Err(SendError::Refused(message)),
                    Err(RpcError::Transport(_)) => Err(SendError::Unreachable),
                }
            }
            ServerCommand::Setting(setting) => {
                let set = |name: &str, value: Value| wire::SettingParams {
                    name: name.to_owned(),
                    value,
                };
                let map = |map: &hd2sm_core::console::MapName| wire::MapParams {
                    map: map.as_str().to_owned(),
                };
                match &setting {
                    ConsoleCmd::Set(which, value) => {
                        let params = set(which.keyword().name(), json!(value));
                        self.command(method::SETTINGS_SET, params).await
                    }
                    ConsoleCmd::Password(password) => {
                        let params = set("password", json!(password.as_str()));
                        self.command(method::SETTINGS_SET, params).await
                    }
                    ConsoleCmd::AdminPass(password) => {
                        let params = set("adminpass", json!(password.as_str()));
                        self.command(method::SETTINGS_SET, params).await
                    }
                    ConsoleCmd::AddMap(name) => self.command(method::MAPS_ADD, map(name)).await,
                    ConsoleCmd::RemoveMap(name) => {
                        self.command(method::MAPS_REMOVE, map(name)).await
                    }
                    // Anything else has no request of its own yet: as console text.
                    other => {
                        let line = other.to_line().as_str().to_owned();
                        self.command(method::CONSOLE_EXEC, wire::ConsoleParams { line })
                            .await
                    }
                }
            }
            ServerCommand::Console(line) => {
                let line = line.as_str().to_owned();
                self.command(method::CONSOLE_EXEC, wire::ConsoleParams { line })
                    .await
            }
        }
    }

    fn take_events(&mut self) -> Vec<BackendEvent> {
        if let Some(mut connection) = self.connection.take() {
            let alive = connection.poll().is_ok();
            self.note(&mut connection);
            if alive {
                self.connection = Some(connection);
            }
        }
        std::mem::take(&mut self.events)
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }
}

#[cfg(test)]
pub(crate) mod tests;
