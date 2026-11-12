//! Status query of an HD2 dedicated server over UDP (`docs/02-plan.md` §5.3).
//!
//! The server answers on `game port + 3`. The query is the primary source for map, players, scores,
//! pings and teams, and doubles as the liveness probe: a server that stops answering is unresponsive.
//! It carries no IP addresses (those come from the server's memory, `hd2sm-win`).
//!
//! - [`protocol`] — request and reply bytes; a reply parser that never panics.
//! - [`status`] — [`ServerStatus`]: what a reply says, with ServerManager's "is hosting" test.
//! - [`client`] — [`QueryClient`]: async query with request ids, timeout and round-trip time.
//! - [`responder`] — a stand-in query port for tests and `tools/fake-ds`.
//!
//! The format follows ServerManager's reader; replies captured from a real server (spike S8) are still
//! needed as fixtures.

#![forbid(unsafe_code)]

pub mod client;
pub mod protocol;
pub mod responder;
pub mod status;

pub use client::{DEFAULT_TIMEOUT, QueryClient, QueryError, QueryResult, local_query_addr};
pub use status::{QueryPlayer, ServerStatus, TeamScore};
