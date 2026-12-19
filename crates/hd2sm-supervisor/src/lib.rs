//! Server supervision (`docs/02-plan.md` §3.2, §6).
//!
//! One tokio actor per game server owns its process; everything that touches a server goes through the
//! actor's command queue, readers get a [`ServerSnapshot`] from a `watch` channel, and events go out on a
//! `broadcast` bus. Host calls (Win32 in production, [`hd2sm_win::mock`](../hd2sm_win/mock/index.html) in
//! tests) run on the blocking pool; each server has one console writer so typed lines never interleave.
//!
//! - [`actor`] — the per-server state machine: start with confirmation and retries, graceful stop,
//!   watchdog (crash backoff, crash loop, unresponsive, runaway CPU, hung window), adoption, profile
//!   changes (hot vs restart-required), admin console and chat, ban enforcement, announcements, scheduled
//!   restarts with countdown.
//! - [`backend`] — [`ServerBackend`], how an actor reaches its game server (status, players,
//!   commands), [`LegacyBackend`] for the official server (console window, memory, UDP query) and
//!   [`NativeBackend`] for a server that speaks the management protocol (`docs/09-server-backends.md`,
//!   `docs/10-management-protocol.md`).
//! - [`supervisor`] — all actors of an installation, shared ban list and event bus.
//! - [`watchdog`], [`announcer`], [`enforcement`] — the pure logic the actor drives.
//! - [`probe`] — the legacy backend's status source (UDP query, or a stand-in in tests); [`clock`] — wall-clock time
//!   (system, or tokio's for paused-time tests).
//!
//! The tracker in [`enforcement`] also enforces the whitelist and clan mode (`hd2sm-core::access`).
//! Metric history lives in `hd2sm-core::metrics` and `hd2sm-web::live`.
//!
//! Still to come: instance building (§8), maintenance windows.

#![forbid(unsafe_code)]

pub mod actor;
pub mod announcer;
pub mod backend;
pub mod clock;
pub mod config;
pub mod enforcement;
pub mod probe;
pub mod state;
pub mod supervisor;
pub mod watchdog;

pub use actor::{Command, Environment, PlannedRestart, Reply, ServerHandle};
pub use backend::{
    AutoBackend, BackendEvent, BuildCheck, Capabilities, LegacyBackend, NativeBackend,
    NativeConfig, Player, PlayerRead, SendError, ServerBackend, ServerCommand, Target,
};
pub use clock::{Clock, SystemClock, TokioClock};
pub use config::{
    AnnounceMode, Announcements, CpuRunaway, CrashLoopLimit, ServerSpec, WatchPolicy,
};
pub use probe::{StatusProbe, UdpProbe};
pub use state::{
    Event, EventKind, PendingRestartView, RestartReason, ServerSnapshot, ServerState, TroubleCause,
};
pub use supervisor::{Supervisor, SupervisorError};
