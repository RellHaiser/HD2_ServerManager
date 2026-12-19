//! The running manager (`hd2sm run`): the store is the source of truth, the supervisor runs it.
//!
//! - The **reconciler** compares each stored server's configuration with what its actor was last given
//!   and sends only the difference (`Command::UpdateSpec`), adds actors for new servers (taking over a
//!   process left running by a previous hd2sm), and detaches actors of deleted servers. It runs every
//!   five seconds (picking up CLI changes) and right after the API changes something, so the CLI and
//!   the API both work by editing the store.
//! - The **recorder** writes supervisor events to the store's event log, keeps the process records used
//!   for takeover current, counts ban hits, and keeps the player history (visits open on a join, are
//!   marked by a kick, and close when the player leaves or the server stops; visits left open by a
//!   previous run close when hd2sm starts, since what happened meanwhile is unknown).
//! - Bans in force are reloaded on a timer and after every ban change. When a timed ban ends, a
//!   `ban_expired` event is written (once per ban, within one reconcile tick) and the bans are reloaded;
//!   the matcher itself stops matching at the exact end.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use hd2sm_core::bans::BanScope;
use hd2sm_core::config::ServerSpec;
use hd2sm_core::host::DsHost;
use hd2sm_core::model::ServerId;
use hd2sm_core::rotation::RotationPosition;
use hd2sm_store::{NewEvent, Store, StoreError, VisitEnd};
use hd2sm_supervisor::{
    Clock, Command, Event, EventKind, ServerBackend, ServerSnapshot, Supervisor, SupervisorError,
};
use hd2sm_web::{Backend, BoxFuture};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;

const RECONCILE_EVERY: Duration = Duration::from_secs(5);
const BANS_EVERY: Duration = Duration::from_secs(30);
const EVENT_BATCH: usize = 256;
/// How long the public "next map" gate waits for a server's status.
const QUERY_NOW_WAIT: Duration = Duration::from_secs(5);

/// Makes the backend a server is reached through (today always the legacy one).
type BackendFactory<B> = Arc<dyn Fn() -> B + Send + Sync>;

struct Fleet<H: DsHost> {
    supervisor: Option<Supervisor<H>>,
    /// What each actor was last given.
    applied: HashMap<ServerId, ServerSpec>,
    /// Servers already reported as not runnable (no active profile), to log once.
    reported: HashSet<ServerId>,
}

pub struct Daemon<H: DsHost, B: ServerBackend<H::Process>> {
    store: Store,
    clock: Arc<dyn Clock>,
    backends: BackendFactory<B>,
    fleet: Mutex<Fleet<H>>,
    worker: std::sync::Mutex<Option<JoinHandle<()>>>,
    recorder: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl<H: DsHost, B: ServerBackend<H::Process>> Daemon<H, B> {
    pub async fn start(
        store: Store,
        host: Arc<H>,
        clock: Arc<dyn Clock>,
        time_zone: TimeZone,
        backends: impl Fn() -> B + Send + Sync + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        let closed = store
            .close_visits(None, clock.now(), VisitEnd::Unknown)
            .await?;
        if closed > 0 {
            tracing::info!("closed {closed} player visits left open by the previous run");
        }
        let supervisor = Supervisor::new(host, clock.clone(), time_zone);
        let recorder = tokio::spawn(record(store.clone(), supervisor.events()));
        let daemon = Arc::new(Self {
            store,
            clock,
            backends: Arc::new(backends),
            fleet: Mutex::new(Fleet {
                supervisor: Some(supervisor),
                applied: HashMap::new(),
                reported: HashSet::new(),
            }),
            worker: std::sync::Mutex::new(None),
            recorder: std::sync::Mutex::new(Some(recorder)),
        });
        daemon.reload_bans().await?;
        daemon.reconcile().await?;
        let worker = tokio::spawn(Self::work(Arc::downgrade(&daemon)));
        *lock(&daemon.worker) = Some(worker);
        Ok(daemon)
    }

    async fn work(daemon: std::sync::Weak<Self>) {
        let mut last_bans = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(RECONCILE_EVERY).await;
            let Some(daemon) = daemon.upgrade() else {
                return;
            };
            if let Err(error) = daemon.reconcile().await {
                tracing::error!("reconciling with the store failed: {error:#}");
            }
            if let Err(error) = daemon.note_expired_bans().await {
                tracing::error!("noting ended bans failed: {error:#}");
            }
            if last_bans.elapsed() >= BANS_EVERY {
                last_bans = tokio::time::Instant::now();
                if let Err(error) = daemon.reload_bans().await {
                    tracing::error!("reloading bans failed: {error:#}");
                }
            }
        }
    }

    /// Brings the supervisor in line with the store.
    pub async fn reconcile(&self) -> anyhow::Result<()> {
        let records = self.store.servers().await?;
        let mut specs = Vec::new();
        let mut fleet = self.fleet.lock().await;
        if fleet.supervisor.is_none() {
            return Ok(());
        }
        for record in &records {
            match self.store.server_spec(record.id).await {
                Ok(spec) => {
                    fleet.reported.remove(&record.id);
                    specs.push(spec);
                }
                Err(StoreError::Invalid(reason)) => {
                    if fleet.reported.insert(record.id) {
                        tracing::warn!(server = %record.settings.slug, "not run: {reason}");
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        let wanted: HashSet<ServerId> = specs.iter().map(|s| s.id).collect();
        for spec in specs {
            let id = spec.id;
            match fleet.applied.get(&id) {
                None => {
                    let adopt = self.store.process(id).await?;
                    let supervisor = fleet.supervisor.as_mut().expect("checked above");
                    supervisor.add(spec.clone(), (self.backends)(), adopt)?;
                    tracing::info!(server = id.0, name = %spec.name, "supervising");
                    fleet.applied.insert(id, spec);
                }
                // The saved rotation position changes with every map; it only matters when a server
                // is taken on, so it is no reason to send the spec again.
                Some(applied) if !same_but_rotation(applied, &spec) => {
                    let supervisor = fleet.supervisor.as_ref().expect("checked above");
                    supervisor.send(id, Command::UpdateSpec(Box::new(spec.clone())))?;
                    fleet.applied.insert(id, spec);
                }
                Some(_) => {}
            }
        }
        let gone: Vec<ServerId> = fleet
            .applied
            .keys()
            .filter(|id| !wanted.contains(id))
            .copied()
            .collect();
        for id in gone {
            fleet.applied.remove(&id);
            let supervisor = fleet.supervisor.as_mut().expect("checked above");
            match supervisor.remove(id).await {
                Ok(()) | Err(SupervisorError::Unknown(_)) => {}
                Err(error) => return Err(error.into()),
            }
            tracing::info!(server = id.0, "no longer supervised");
        }
        Ok(())
    }

    /// Writes a `ban_expired` event for each timed ban that has ended since the last call (on its server,
    /// or installation-wide for a global ban) and reloads the bans. Returns how many ended.
    pub async fn note_expired_bans(&self) -> anyhow::Result<usize> {
        let now = self.clock.now();
        let ended = self.store.note_expired_bans(now).await?;
        if ended.is_empty() {
            return Ok(0);
        }
        let events = ended
            .iter()
            .map(|ban| {
                tracing::info!(ban = ban.id.0, "ban ended: {}", ban.reason);
                NewEvent {
                    server: match ban.scope {
                        BanScope::Server(id) => Some(id),
                        BanScope::Global => None,
                    },
                    at: ban.expires_at.unwrap_or(now),
                    kind: "ban_expired".to_owned(),
                    data: serde_json::json!({
                        "ban": ban.id,
                        "name": ban.name.as_ref().map(|n| n.value().to_owned()),
                        "ip": ban.ip.map(|ip| ip.to_string()),
                        "reason": ban.reason,
                    }),
                }
            })
            .collect();
        self.store.append_events(events).await?;
        self.reload_bans().await?;
        Ok(ended.len())
    }

    pub async fn reload_bans(&self) -> anyhow::Result<()> {
        let bans = self.store.bans_in_force(self.clock.now()).await?;
        let mut fleet = self.fleet.lock().await;
        if let Some(supervisor) = fleet.supervisor.as_mut() {
            supervisor.set_bans(bans);
        }
        Ok(())
    }

    /// The supervisor's events from now on (`None` after shutdown).
    pub async fn events(&self) -> Option<broadcast::Receiver<Event>> {
        let fleet = self.fleet.lock().await;
        fleet.supervisor.as_ref().map(Supervisor::events)
    }

    pub async fn snapshots(&self) -> Vec<ServerSnapshot> {
        let fleet = self.fleet.lock().await;
        fleet
            .supervisor
            .as_ref()
            .map(Supervisor::snapshots)
            .unwrap_or_default()
    }

    pub async fn snapshot(&self, id: ServerId) -> Option<ServerSnapshot> {
        let fleet = self.fleet.lock().await;
        fleet.supervisor.as_ref()?.server(id).map(|h| h.snapshot())
    }

    pub async fn send(&self, id: ServerId, command: Command) -> Result<(), SupervisorError> {
        let fleet = self.fleet.lock().await;
        match fleet.supervisor.as_ref() {
            Some(supervisor) => supervisor.send(id, command),
            None => Err(SupervisorError::Unknown(id)),
        }
    }

    /// Ends supervision, leaving every server process running for the next hd2sm to take over, and
    /// waits for the event log to be written.
    pub async fn shutdown(&self) {
        let worker = lock(&self.worker).take();
        if let Some(worker) = worker {
            worker.abort();
            let _ = worker.await;
        }
        let supervisor = self.fleet.lock().await.supervisor.take();
        if let Some(supervisor) = supervisor {
            supervisor.detach_all().await;
        }
        // The recorder ends once the last event sender (in the actors) is gone.
        let recorder = lock(&self.recorder).take();
        if let Some(recorder) = recorder {
            let _ = recorder.await;
        }
    }
}

/// The web layer's view of the daemon.
impl<H: DsHost, B: ServerBackend<H::Process>> Backend for Daemon<H, B> {
    fn store(&self) -> &Store {
        &self.store
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn snapshots(&self) -> BoxFuture<'_, Vec<ServerSnapshot>> {
        Box::pin(Daemon::snapshots(self))
    }

    fn snapshot(&self, id: ServerId) -> BoxFuture<'_, Option<ServerSnapshot>> {
        Box::pin(Daemon::snapshot(self, id))
    }

    fn send(&self, id: ServerId, command: Command) -> BoxFuture<'_, Result<(), SupervisorError>> {
        Box::pin(Daemon::send(self, id, command))
    }

    fn servers_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(self.reconcile())
    }

    fn bans_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(self.reload_bans())
    }

    fn query_now(&self, id: ServerId) -> BoxFuture<'_, Option<hd2sm_web::backend::FreshStatus>> {
        Box::pin(async move {
            // Asked of the server's actor, through its backend: a status query for the official
            // server, `status.get` over the management connection for the port's (a LAN server
            // answers none, so gives `None`).
            let (reply, answer) = hd2sm_supervisor::Reply::new();
            self.send(id, Command::QueryStatus(reply)).await.ok()?;
            let reply = tokio::time::timeout(QUERY_NOW_WAIT, answer)
                .await
                .ok()?
                .ok()
                .flatten()?;
            Some(hd2sm_web::backend::FreshStatus {
                players: u32::from(reply.status.num_players),
                map: reply.status.map,
            })
        })
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Writes events to the store and keeps process records and ban hits current.
/// Whether two specs differ only in the saved rotation position.
fn same_but_rotation(a: &ServerSpec, b: &ServerSpec) -> bool {
    let strip = |spec: &ServerSpec| ServerSpec {
        rotation_resume: None,
        ..spec.clone()
    };
    strip(a) == strip(b)
}

async fn record(store: Store, mut events: broadcast::Receiver<Event>) {
    loop {
        let first = match events.recv().await {
            Ok(event) => event,
            Err(broadcast::error::RecvError::Lagged(missed)) => {
                tracing::warn!("the event log missed {missed} events");
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let mut batch = vec![first];
        while batch.len() < EVENT_BATCH {
            match events.try_recv() {
                Ok(event) => batch.push(event),
                Err(_) => break,
            }
        }
        for event in &batch {
            apply(&store, event).await;
        }
        let rows = batch
            .iter()
            .map(|event| NewEvent {
                server: Some(event.server),
                at: event.at,
                kind: event.kind.name().to_owned(),
                data: event_data(&event.kind),
            })
            .collect();
        if let Err(error) = store.append_events(rows).await {
            tracing::error!("writing the event log failed: {error}");
        }
    }
}

/// The event's fields without the `kind` tag, which the row stores in its own column.
fn event_data(kind: &EventKind) -> serde_json::Value {
    let mut data = serde_json::to_value(kind).unwrap_or_default();
    if let Some(fields) = data.as_object_mut() {
        fields.remove("kind");
    }
    data
}

async fn apply(store: &Store, event: &Event) {
    let server = event.server;
    let detail = serde_json::to_string(&event.kind).unwrap_or_default();
    let result = match &event.kind {
        EventKind::Warning { message } => {
            tracing::warn!(server = server.0, "{message}");
            Ok(())
        }
        EventKind::GaveUp { reason } => {
            tracing::error!(server = server.0, "gave up: {reason}");
            Ok(())
        }
        EventKind::ProcessStarted { record } => {
            tracing::info!(server = server.0, "{detail}");
            store.save_process(server, record.clone()).await
        }
        EventKind::ProcessExited { .. } => {
            tracing::info!(server = server.0, "{detail}");
            match store.clear_process(server).await {
                Ok(()) => store
                    .close_visits(Some(server), event.at, VisitEnd::ServerStopped)
                    .await
                    .map(drop),
                Err(error) => Err(error),
            }
        }
        EventKind::PlayerJoined { slot, name, ip } => {
            tracing::info!(server = server.0, "{detail}");
            store
                .player_joined(server, name.clone(), *ip, *slot, event.at)
                .await
                .map(drop)
        }
        EventKind::PlayerLeft { name, ip } => {
            tracing::info!(server = server.0, "{detail}");
            store
                .player_left(server, name.clone(), *ip, event.at)
                .await
                .map(drop)
        }
        // One hit per visit: retries of the same kick are not new hits.
        EventKind::PlayerKicked {
            name,
            ip,
            rule,
            ban,
            attempt,
        } => {
            tracing::info!(server = server.0, "{detail}");
            if *attempt == 1 {
                let hit = match ban {
                    Some(ban) => store.record_ban_hit(*ban, server, event.at).await,
                    None => Ok(()),
                };
                match hit {
                    Ok(()) => store
                        .player_kicked(server, name.clone(), *ip, *rule, *ban)
                        .await
                        .map(drop),
                    Err(error) => Err(error),
                }
            } else {
                Ok(())
            }
        }
        EventKind::MapStarted {
            map,
            index: Some(index),
        } => {
            tracing::info!(server = server.0, "{detail}");
            let position = RotationPosition {
                map: map.clone(),
                index: *index,
                trouble: false,
            };
            store.set_rotation_position(server, position).await
        }
        EventKind::MapTrouble {
            map,
            index,
            cause,
            map_seconds,
            players,
        } => {
            let ran = map_seconds.map_or_else(String::new, |s| format!(" after {s} s on it"));
            let players = players.map_or_else(String::new, |p| format!(", {p} players"));
            tracing::warn!(
                server = server.0,
                "map {map} may have caused trouble: the server {}{ran}{players}",
                cause.label()
            );
            match index {
                Some(index) => {
                    let position = RotationPosition {
                        map: map.clone(),
                        index: *index,
                        trouble: true,
                    };
                    store.set_rotation_position(server, position).await
                }
                None => Ok(()),
            }
        }
        _ => {
            tracing::info!(server = server.0, "{detail}");
            Ok(())
        }
    };
    if let Err(error) = result {
        tracing::error!(
            server = server.0,
            "recording {} failed: {error}",
            event.kind.name()
        );
    }
}
