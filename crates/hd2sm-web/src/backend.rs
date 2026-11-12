//! What the web layer needs from the running manager. `hd2sm run` implements it on its daemon (the
//! supervisor plus the store); tests use a stand-in.

use std::future::Future;
use std::pin::Pin;

use hd2sm_core::model::ServerId;
use hd2sm_store::Store;
use hd2sm_supervisor::{Command, ServerSnapshot, SupervisorError};
use jiff::Timestamp;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a status query taken just now says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshStatus {
    pub players: u32,
    pub map: String,
}

pub trait Backend: Send + Sync + 'static {
    fn store(&self) -> &Store;

    fn now(&self) -> Timestamp;

    /// Snapshots of every supervised server.
    fn snapshots(&self) -> BoxFuture<'_, Vec<ServerSnapshot>>;

    /// `None` when the server is not supervised (no active profile).
    fn snapshot(&self, id: ServerId) -> BoxFuture<'_, Option<ServerSnapshot>>;

    fn send(&self, id: ServerId, command: Command) -> BoxFuture<'_, Result<(), SupervisorError>>;

    /// The stored servers changed (a desired state, say): bring supervision in line now rather than at
    /// the next periodic check.
    fn servers_changed(&self) -> BoxFuture<'_, anyhow::Result<()>>;

    /// The ban list changed: enforce the new list now.
    fn bans_changed(&self) -> BoxFuture<'_, anyhow::Result<()>>;

    /// A status query taken now rather than the last polled one (the public "next map" gate); `None`
    /// when the server does not answer. By default the last snapshot's status.
    fn query_now(&self, id: ServerId) -> BoxFuture<'_, Option<FreshStatus>> {
        Box::pin(async move {
            self.snapshot(id)
                .await
                .and_then(|s| s.status)
                .map(|s| FreshStatus {
                    players: u32::from(s.num_players),
                    map: s.map,
                })
        })
    }
}

/// The host checks behind `GET /admin/api/doctor` (`hd2sm run` supplies them: they need the host, the
/// settings and the store).
pub trait Doctor: Send + Sync + 'static {
    fn run(&self) -> BoxFuture<'_, Vec<hd2sm_core::doctor::Check>>;
}
