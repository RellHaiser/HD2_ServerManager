//! All server actors of one hd2sm installation.

use std::collections::BTreeMap;
use std::sync::Arc;

use hd2sm_core::bans::Ban;
use hd2sm_core::host::{DsHost, ProcessRecord};
use hd2sm_core::model::ServerId;
use jiff::tz::TimeZone;
use thiserror::Error;
use tokio::sync::broadcast;

use crate::actor::{Command, Environment, ServerHandle, spawn_server};
use crate::clock::Clock;
use crate::config::ServerSpec;
use crate::probe::StatusProbe;
use crate::relay::{DisabledRelay, RelayLauncher};
use crate::state::{Event, ServerSnapshot};

const EVENT_BUFFER: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SupervisorError {
    #[error("server {0:?} is already supervised")]
    Duplicate(ServerId),
    #[error("server {0:?} is not supervised")]
    Unknown(ServerId),
}

pub struct Supervisor<H: DsHost> {
    env: Environment<H>,
    bans: Arc<[Ban]>,
    servers: BTreeMap<ServerId, ServerHandle>,
}

impl<H: DsHost> Supervisor<H> {
    pub fn new(host: Arc<H>, clock: Arc<dyn Clock>, time_zone: TimeZone) -> Self {
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        Self {
            env: Environment {
                host,
                clock,
                time_zone,
                events,
                relay: Arc::new(DisabledRelay),
            },
            bans: Arc::from(Vec::new()),
            servers: BTreeMap::new(),
        }
    }

    /// Set the LAN-relay launcher (the real [`crate::relay::UdpRelay`] in production, a mock in tests).
    /// Call before adding servers; each actor is given a clone of the environment when it is spawned.
    #[must_use]
    pub fn with_relay(mut self, relay: Arc<dyn RelayLauncher>) -> Self {
        self.env.relay = relay;
        self
    }

    /// Every server's events. A receiver that falls behind by more than the buffer skips ahead.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.env.events.subscribe()
    }

    pub fn add<Q: StatusProbe>(
        &mut self,
        spec: ServerSpec,
        probe: Q,
        adopt: Option<ProcessRecord>,
    ) -> Result<&ServerHandle, SupervisorError> {
        let id = spec.id;
        if self.servers.contains_key(&id) {
            return Err(SupervisorError::Duplicate(id));
        }
        let handle = spawn_server(spec, self.env.clone(), probe, self.bans.clone(), adopt);
        Ok(self.servers.entry(id).or_insert(handle))
    }

    pub fn server(&self, id: ServerId) -> Option<&ServerHandle> {
        self.servers.get(&id)
    }

    pub fn send(&self, id: ServerId, command: Command) -> Result<(), SupervisorError> {
        let handle = self.servers.get(&id).ok_or(SupervisorError::Unknown(id))?;
        handle
            .send(command)
            .then_some(())
            .ok_or(SupervisorError::Unknown(id))
    }

    pub fn snapshots(&self) -> Vec<ServerSnapshot> {
        self.servers.values().map(ServerHandle::snapshot).collect()
    }

    /// The ban list for every server (global and per-server bans together; each actor applies the ones
    /// in scope).
    pub fn set_bans(&mut self, bans: Vec<Ban>) {
        self.bans = Arc::from(bans);
        for handle in self.servers.values() {
            handle.send(Command::SetBans(self.bans.clone()));
        }
    }

    /// Ends an actor, leaving its process running.
    pub async fn remove(&mut self, id: ServerId) -> Result<(), SupervisorError> {
        let handle = self
            .servers
            .remove(&id)
            .ok_or(SupervisorError::Unknown(id))?;
        handle.detach().await;
        Ok(())
    }

    /// Ends every actor, leaving the server processes running for the next hd2sm to adopt.
    pub async fn detach_all(self) {
        for handle in self.servers.into_values() {
            handle.detach().await;
        }
    }
}
