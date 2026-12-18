//! The official dedicated server (`HD2DS*.exe`), which has no management interface of its own
//! (`docs/09-server-backends.md`):
//!
//! - commands are typed into its console window, one line at a time, by a writer task per server so
//!   lines never interleave;
//! - players come from its player table in memory (slots and IPs), checked against the status query, or
//!   from the status query alone when the table cannot be read;
//! - status and liveness come from the UDP status query, the same one game clients use; a LAN server
//!   answers none, so it counts as up while its process has the LAN port open.
//!
//! Joins and leaves are found by comparing player reads (`crate::enforcement`), and bans are enforced by
//! kicking. The console window and the memory reads exist only in `hd2sm-win`'s `WinHost`, so in practice
//! this backend runs on Windows only; with the mock host it runs in tests anywhere.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use hd2sm_core::console::{ConsoleCmd, ConsoleLine, KickName, split_asay};
use hd2sm_core::host::{
    ConsoleSink, DsProcess, LAN_PORT, LaunchRequest, PlayerTable, is_plausible, matches_query,
};
use hd2sm_query::{QueryError, QueryResult, ServerStatus};
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

use super::{Capabilities, Player, PlayerRead, SendError, ServerBackend, ServerCommand, Target};
use crate::probe::StatusProbe;

/// The official server through its console window, its memory and the status query.
pub struct LegacyBackend<P, Q> {
    probe: Q,
    process: Option<Arc<Mutex<P>>>,
    console: Option<mpsc::UnboundedSender<ConsoleLine>>,
    /// A reply from another server's query port was reported (once per process).
    foreign_reply_reported: bool,
    implausible_reported: bool,
    warnings: Vec<String>,
}

impl<P, Q> LegacyBackend<P, Q> {
    /// What the official server allows: commands without replies, no events, hd2sm's own bans.
    pub const CAPABILITIES: Capabilities = Capabilities {
        remote: false,
        native_events: false,
        chat_events: false,
        server_side_bans: false,
        structured_commands: false,
        player_slots: true,
        player_ips: true,
    };

    pub fn new(probe: Q) -> Self {
        Self {
            probe,
            process: None,
            console: None,
            foreign_reply_reported: false,
            implausible_reported: false,
            warnings: Vec::new(),
        }
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
}

/// Why a status query gave nothing usable.
#[derive(Debug)]
enum QueryProblem {
    NoReply(QueryError),
    /// The reply names this game port: it belongs to another server.
    ForeignReply(u16),
}

impl std::fmt::Display for QueryProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoReply(error) => write!(f, "{error}"),
            Self::ForeignReply(port) => {
                write!(f, "the reply came from the server on game port {port}")
            }
        }
    }
}

/// Types lines one after another on the blocking pool. Ends (dropping queued lines) when typing fails;
/// the backend then finds the window again.
fn spawn_writer<C: ConsoleSink>(console: C) -> mpsc::UnboundedSender<ConsoleLine> {
    let (sender, mut lines) = mpsc::unbounded_channel::<ConsoleLine>();
    let console = Arc::new(Mutex::new(console));
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            let console = console.clone();
            let typed = spawn_blocking(move || {
                console
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .type_line(&line)
            })
            .await;
            if !matches!(typed, Ok(Ok(()))) {
                break;
            }
        }
    });
    sender
}

impl<P: DsProcess, Q: StatusProbe> LegacyBackend<P, Q> {
    /// Runs `f` on the process on the blocking pool; `None` without a process. The future only holds the
    /// process handle, not the backend.
    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut P) -> T + Send + 'static,
    ) -> impl Future<Output = Option<T>> + Send + 'static {
        let process = self.process.clone();
        async move {
            let process = process?;
            spawn_blocking(move || f(&mut process.lock().unwrap_or_else(PoisonError::into_inner)))
                .await
                .ok()
        }
    }

    /// Queues a line for the console writer, finding the window first if needed.
    async fn type_line(&mut self, line: ConsoleLine) -> bool {
        for _ in 0..2 {
            if self.console.is_none() {
                match self.call(|p| p.console()).await {
                    Some(Ok(console)) => self.console = Some(spawn_writer(console)),
                    _ => return false,
                }
            }
            if let Some(console) = &self.console {
                if console.send(line.clone()).is_ok() {
                    return true;
                }
                self.console = None;
            }
        }
        false
    }

    async fn type_command(&mut self, command: ConsoleCmd) -> Result<(), SendError> {
        if self.type_line(command.to_line()).await {
            Ok(())
        } else {
            Err(SendError::Unreachable)
        }
    }

    /// Queries the server. A reply that names another game port (`hostport`) belongs to another server and
    /// counts as no reply: a server whose ports were taken moves its query port, so port + 3 can be someone
    /// else's (spike S5).
    async fn query(&mut self, target: Target) -> Result<QueryResult, QueryProblem> {
        let expected = target.port.get();
        let result = self
            .probe
            .query(target.port)
            .await
            .map_err(QueryProblem::NoReply)?;
        match result.status.host_port() {
            Some(port) if port != expected => {
                if !self.foreign_reply_reported {
                    self.foreign_reply_reported = true;
                    self.warn(format!(
                        "the reply on query port {} comes from the server on game port {port}, not \
                         {expected}: another program holds this server's ports",
                        target.port.query_port()
                    ));
                }
                Err(QueryProblem::ForeignReply(port))
            }
            _ => Ok(result),
        }
    }

    /// Whether a LAN server's process has its hosting port open.
    async fn lan_port_open(&mut self) -> bool {
        matches!(self.call(|p| p.udp_ports()).await, Some(Ok(ports)) if ports.contains(&LAN_PORT))
    }
}

impl<P: DsProcess, Q: StatusProbe> ServerBackend<P> for LegacyBackend<P, Q> {
    fn capabilities(&self) -> Capabilities {
        Self::CAPABILITIES
    }

    /// The official server takes nothing more than its start script.
    async fn prepare_launch(
        &mut self,
        _target: Target,
        _request: &mut LaunchRequest,
    ) -> Result<(), String> {
        Ok(())
    }

    fn attach(&mut self, process: Arc<Mutex<P>>, _game_dir: &Path, _target: Target) {
        self.process = Some(process);
        self.console = None;
        self.foreign_reply_reported = false;
    }

    fn detach(&mut self) {
        self.process = None;
        self.console = None;
    }

    /// The query's reply, or for a LAN server `None` when its port is open.
    async fn status(&mut self, target: Target) -> Result<Option<QueryResult>, String> {
        if target.lan {
            if self.lan_port_open().await {
                Ok(None)
            } else {
                Err(format!(
                    "UDP {LAN_PORT} is not open (a LAN server answers no status query)"
                ))
            }
        } else {
            self.query(target)
                .await
                .map(Some)
                .map_err(|e| e.to_string())
        }
    }

    /// The player table when it looks like player data (or names the same players as the status), else
    /// the status's names without slots or addresses.
    async fn players(&mut self, status: Option<&ServerStatus>) -> PlayerRead {
        let table = self.call(|p| p.players()).await;
        let query_names: Vec<&str> = status
            .iter()
            .flat_map(|s| &s.players)
            .map(|p| p.name.as_str())
            .collect();
        match table {
            Some(Ok(PlayerTable::Slots(slots)))
                if is_plausible(&slots) || matches_query(&slots, &query_names) =>
            {
                self.implausible_reported = false;
                let teams: HashMap<&str, i32> = status
                    .iter()
                    .flat_map(|s| &s.players)
                    .map(|p| (p.name.as_str(), p.team))
                    .collect();
                let players = slots
                    .iter()
                    .map(|s| Player {
                        slot: Some(s.slot),
                        name: s.name.clone(),
                        ip: s.ip,
                        in_game: s.in_game,
                        team: teams.get(s.name.as_str()).copied(),
                    })
                    .collect();
                PlayerRead {
                    players,
                    slots: Ok(slots),
                }
            }
            other => {
                let reason = match other {
                    Some(Ok(PlayerTable::Unavailable(reason))) => reason,
                    Some(Ok(PlayerTable::Slots(_))) => {
                        if !self.implausible_reported {
                            self.implausible_reported = true;
                            self.warn("the player table does not look like player data; using names from the status query");
                        }
                        "the player table read looks wrong".to_owned()
                    }
                    Some(Err(error)) => error.to_string(),
                    None => "the process is gone".to_owned(),
                };
                let players = status
                    .iter()
                    .flat_map(|s| &s.players)
                    .map(|p| Player {
                        slot: None,
                        name: p.name.clone(),
                        ip: None,
                        // The status query cannot tell a loading player apart.
                        in_game: true,
                        team: Some(p.team),
                    })
                    .collect();
                PlayerRead {
                    players,
                    slots: Err(reason),
                }
            }
        }
    }

    async fn send(&mut self, command: ServerCommand) -> Result<(), SendError> {
        match command {
            ServerCommand::Say(text) => {
                // Like the actor always did: every line is tried, and the result is the last line's.
                let mut result = Ok(());
                for line in split_asay(&text) {
                    result = self.type_command(ConsoleCmd::Asay(line)).await;
                }
                result
            }
            ServerCommand::Kick {
                slot: Some(slot), ..
            } => self.type_command(ConsoleCmd::KickSlot(slot)).await,
            ServerCommand::Kick { slot: None, name } => match KickName::new(name) {
                Ok(name) => self.type_command(ConsoleCmd::KickName(name)).await,
                Err(_) => Err(SendError::Refused(
                    "the name cannot be typed and the slot is unknown".to_owned(),
                )),
            },
            ServerCommand::NextMap => self.type_command(ConsoleCmd::NextMap).await,
            ServerCommand::RestartRound => self.type_command(ConsoleCmd::RestartRound).await,
            ServerCommand::Quit => self.type_command(ConsoleCmd::Quit).await,
            ServerCommand::Setting(command) => self.type_command(command).await,
            ServerCommand::Console(line) => {
                if self.type_line(line).await {
                    Ok(())
                } else {
                    Err(SendError::Unreachable)
                }
            }
        }
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }
}
