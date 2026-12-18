//! How an actor talks to the game server it runs (`docs/09-server-backends.md`).
//!
//! The actor keeps everything that is about the *process*: launching and taking it over, noticing it exit,
//! CPU and memory samples, the hung-window check and ending it ([`hd2sm_core::host`]). Everything that is
//! about the *game server* goes through a [`ServerBackend`]: whether it is up and what it is playing,
//! who is on it, and the commands sent to it. The backend is written in terms of what the server can do,
//! not of how hd2sm reaches it, so a server that speaks a management protocol can replace the legacy one
//! without the actor, the enforcement or the web layer changing.
//!
//! - [`legacy`] — [`LegacyBackend`]: the official `HD2DS*.exe`, reached by typing into its console window,
//!   reading its player table from memory and the UDP status query. Windows only in practice: the console
//!   and the memory reads come from `hd2sm-win`'s `WinHost`.
//! - A native backend (JSON-RPC 2.0 to a rewritten server, on any OS) is still to come. Events it pushes
//!   (joins, leaves, chat) will feed the same paths the legacy backend's polling feeds today.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};

use hd2sm_core::console::{ConsoleCmd, ConsoleLine, KickName};
use hd2sm_core::host::SlotPlayer;
use hd2sm_core::model::GamePort;
use hd2sm_query::{QueryResult, ServerStatus};
use serde::Serialize;

use crate::enforcement::Observed;

pub mod legacy;

pub use legacy::LegacyBackend;

/// A player as a backend reports them; the same shape whichever backend read them.
pub type Player = Observed;

/// What a backend can do. The legacy backend's set is fixed; a native one will learn its set from the
/// server when it connects. Pages can grey out what a server's backend cannot do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// It can manage a server on another machine (legacy: only processes on this computer).
    pub remote: bool,
    /// The server tells hd2sm about joins, leaves and round ends as they happen. Without it, hd2sm finds
    /// them by comparing one player read with the last.
    pub native_events: bool,
    /// The server sees chat, and can report it.
    pub chat_events: bool,
    /// The server keeps the ban list and turns banned players away as they join. Without it, hd2sm kicks
    /// them once they are in.
    pub server_side_bans: bool,
    /// Commands are requests the server answers, rather than console text typed with no reply.
    pub structured_commands: bool,
    /// Players can come with their slot, which kicking by slot needs.
    pub player_slots: bool,
    /// Players can come with their IP address, which IP bans need.
    pub player_ips: bool,
}

/// Where the server is. Read from the server's settings at every call, so a change takes effect at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub port: GamePort,
    /// A LAN (`domain local`) server, which answers no status query.
    pub lan: bool,
}

/// Who is on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerRead {
    /// Everyone on the server, as enforcement and the event log see them.
    pub players: Vec<Player>,
    /// The table of occupied slots with addresses, or why there is none (the players then come from
    /// the status, without slots or addresses).
    pub slots: Result<Vec<SlotPlayer>, String>,
}

/// What can be asked of a game server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCommand {
    /// A message to everyone, from the admin. Any length: the backend splits it if it has to.
    Say(String),
    /// Removes a player: the one in `slot` when known, else by name.
    Kick {
        slot: Option<u8>,
        name: String,
    },
    NextMap,
    /// Restarts the round (not the process).
    RestartRound,
    /// Asks the server to end.
    Quit,
    /// A setting that takes effect while the server runs (a hot profile change).
    Setting(ConsoleCmd),
    /// Console text an admin typed, already vetted: the escape hatch.
    Console(ConsoleLine),
}

impl ServerCommand {
    /// How the command shows in the event log and in warnings: as its console line, with passwords
    /// hidden.
    pub fn log_text(&self) -> String {
        let line = match self {
            Self::Say(text) => return format!("asay {text}"),
            Self::Kick {
                slot: Some(slot), ..
            } => ConsoleCmd::KickSlot(*slot).to_line(),
            Self::Kick { slot: None, name } => match KickName::new(name.clone()) {
                Ok(name) => ConsoleCmd::KickName(name).to_line(),
                Err(_) => return format!("kickplayer {name:?}"),
            },
            Self::NextMap => ConsoleCmd::NextMap.to_line(),
            Self::RestartRound => ConsoleCmd::RestartRound.to_line(),
            Self::Quit => ConsoleCmd::Quit.to_line(),
            Self::Setting(command) => command.to_line(),
            Self::Console(line) => line.clone(),
        };
        line.redacted().into_owned()
    }
}

/// Why a command was not delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// The server cannot be reached (legacy: its console window was not found, or typing failed).
    Unreachable,
    /// The backend cannot express the command, with the reason (legacy: a name that cannot be typed).
    Refused(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("the server cannot be reached"),
            Self::Refused(reason) => f.write_str(reason),
        }
    }
}

/// One server's way to its game server. The actor owns it and calls it from its own task; calls may take
/// a while (a status query waits for its reply) but never block the runtime.
///
/// `P` is the host's process type: the legacy backend reaches the server through the process (its console
/// window and memory); a native one only needs to know when there is one.
pub trait ServerBackend<P>: Send + 'static {
    fn capabilities(&self) -> Capabilities;

    /// A process was started or taken over: talk to it from now on.
    fn attach(&mut self, process: Arc<Mutex<P>>);

    /// The process is gone or no longer hd2sm's.
    fn detach(&mut self);

    /// Whether the server is hosting and what it is playing. `Ok(None)`: hosting, but it gives no status
    /// (a LAN server). `Err`: no usable answer, with the reason. Also used without a process attached, for
    /// a status taken on demand.
    fn status(
        &mut self,
        target: Target,
    ) -> impl Future<Output = Result<Option<QueryResult>, String>> + Send;

    /// Who is on the server. `status` is the last status, for backends that complete or check their
    /// player read against it.
    fn players(&mut self, status: Option<&ServerStatus>)
    -> impl Future<Output = PlayerRead> + Send;

    fn send(
        &mut self,
        command: ServerCommand,
    ) -> impl Future<Output = Result<(), SendError>> + Send;

    /// Warnings raised by the calls since the last time this was called, oldest first; the actor reports
    /// them like its own.
    fn take_warnings(&mut self) -> Vec<String>;
}

#[cfg(test)]
mod tests {
    use hd2sm_core::console::Password;

    use super::*;

    #[test]
    fn log_text_is_the_console_line() {
        let kick = |slot, name: &str| ServerCommand::Kick {
            slot,
            name: name.to_owned(),
        };
        assert_eq!(kick(Some(3), "x").log_text(), "kickplayer 3");
        assert_eq!(kick(None, "Bob").log_text(), "kickplayer \"Bob\"");
        assert_eq!(ServerCommand::NextMap.log_text(), "nextmap");
        assert_eq!(ServerCommand::RestartRound.log_text(), "restart");
        assert_eq!(
            ServerCommand::Say("hi all".into()).log_text(),
            "asay hi all"
        );
        let secret = Password::new("hunter2").unwrap();
        assert_eq!(
            ServerCommand::Setting(ConsoleCmd::Password(secret)).log_text(),
            "password \"***\""
        );
    }
}
