//! One server's actor (`docs/02-plan.md` §3.2, §6): it owns the server process and is the only thing that
//! talks to it. Blocking host calls run on tokio's blocking pool; console lines go through one writer task
//! per server, so they never interleave. Everything else reads the published [`ServerSnapshot`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hd2sm_core::bans::{Ban, BanMatcher};
use hd2sm_core::console::{ConsoleCmd, ConsoleLine, KickName, split_asay};
use hd2sm_core::diff::diff_profiles;
use hd2sm_core::host::{
    COOP_PLAYERS, COOP_PLAYERS_LIFTED, ConsoleSink, DsHost, DsProcess, ExitInfo, LAN_PORT,
    LaunchRequest, PlayerTable, ProcessRecord, is_plausible, matches_query, wants_cdkey_skipped,
    wants_coop_lifted,
};
use hd2sm_core::model::{DesiredState, Domain, Profile, ProfileField, ServerId};
use hd2sm_core::placeholders::{Values, fill, next_in_rotation};
use hd2sm_core::rotation::{RotationPosition, find_index, resume_index, starting_at};
use hd2sm_core::schedule::{COUNTDOWN, PendingRestart, RestartSchedule};
use hd2sm_core::script::{START_SCRIPT_FILE, build_start_script};
use hd2sm_query::QueryResult;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::MissedTickBehavior;

use crate::announcer::Announcer;
use crate::clock::{Clock, after, before, since};
use crate::config::{Announcements, ServerSpec, WatchPolicy};
use crate::enforcement::{Action, Observed, PlayerTracker};
use crate::probe::StatusProbe;
use crate::state::{Event, EventKind, RestartReason, ServerSnapshot, ServerState, TroubleCause};
use crate::watchdog::{Backoff, CpuWatch, CrashLoop};

const TICK: Duration = Duration::from_secs(1);

/// What can be asked of a server actor.
#[derive(Debug, Clone)]
pub enum Command {
    Start,
    /// Graceful: `quit`, then terminate after the grace period.
    Stop,
    Restart,
    /// A restart a visitor of the public site asked for (logged with that reason); the public site has
    /// checked that the server is meant to run.
    PublicRestart,
    /// The stored configuration changed: apply what differs (profile, policy, announcements,
    /// schedules, desired state; port, exe and folder on the next start).
    UpdateSpec(Box<ServerSpec>),
    ApplyProfile(Box<Profile>),
    SetPolicy(Box<WatchPolicy>),
    SetAnnouncements(Announcements),
    SetSchedules(Vec<RestartSchedule>),
    SetBans(Arc<[Ban]>),
    /// A vetted admin console line.
    Console(ConsoleLine),
    Chat(String),
    /// Kick the player in a slot; refused unless the last player read showed that slot in use.
    Kick(u8),
    NextMap,
    RestartRound,
    /// Restart from a given time on as soon as the server is empty (waiting up to a limit, with the
    /// countdown for players still on). Replaces a pending restart. Only while it runs a game.
    PlanRestart(PlannedRestart),
    /// Call off the pending restart, or skip the next scheduled one.
    CancelRestart,
    /// End the actor and leave the server process running (hd2sm is shutting down).
    Detach,
}

/// A restart to happen later or once the server is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedRestart {
    /// From this time on it happens as soon as nobody is playing (`now` for "when empty").
    pub at: Timestamp,
    /// How long after `at` to wait at most for the server to empty; `None`: restart at `at`.
    pub wait_for_empty: Option<Duration>,
    /// Count down to players still on (5 min, 1 min, 10 s, now).
    pub announce: bool,
    pub reason: RestartReason,
}

/// A restart waiting for its time or for the server to empty.
#[derive(Debug, Clone)]
struct Pending {
    restart: PendingRestart,
    reason: RestartReason,
    /// From a schedule (cleared when the schedules change; cancelling skips that occurrence).
    scheduled: bool,
    /// The `restart_waiting` event was sent.
    waiting_reported: bool,
}

impl Pending {
    fn view(&self) -> crate::state::PendingRestartView {
        crate::state::PendingRestartView {
            reason: self.reason,
            at: self.restart.scheduled_at(),
            deadline: self.restart.deadline(),
            scheduled: self.scheduled,
            announced: self.restart.announced(),
        }
    }
}

/// What every actor shares.
pub struct Environment<H> {
    pub host: Arc<H>,
    pub clock: Arc<dyn Clock>,
    /// For wall-clock schedules ("daily at 04:00").
    pub time_zone: TimeZone,
    pub events: broadcast::Sender<Event>,
}

impl<H> Clone for Environment<H> {
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            clock: self.clock.clone(),
            time_zone: self.time_zone.clone(),
            events: self.events.clone(),
        }
    }
}

/// The supervisor's way to one actor.
#[derive(Debug)]
pub struct ServerHandle {
    id: ServerId,
    commands: mpsc::UnboundedSender<Command>,
    snapshot: watch::Receiver<ServerSnapshot>,
    task: JoinHandle<()>,
}

impl ServerHandle {
    pub fn id(&self) -> ServerId {
        self.id
    }

    /// `false` if the actor has ended.
    pub fn send(&self, command: Command) -> bool {
        self.commands.send(command).is_ok()
    }

    pub fn snapshot(&self) -> ServerSnapshot {
        self.snapshot.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<ServerSnapshot> {
        self.snapshot.clone()
    }

    /// Ends the actor, leaving the server process running.
    pub async fn detach(self) {
        let _ = self.commands.send(Command::Detach);
        let _ = self.task.await;
    }
}

/// Starts an actor for `spec`. With `adopt`, it first tries to take over a process started before hd2sm
/// restarted.
pub fn spawn_server<H: DsHost, Q: StatusProbe>(
    spec: ServerSpec,
    env: Environment<H>,
    probe: Q,
    bans: Arc<[Ban]>,
    adopt: Option<ProcessRecord>,
) -> ServerHandle {
    let id = spec.id;
    let (commands, receiver) = mpsc::unbounded_channel();
    let view = ServerSnapshot::new(id, spec.name.clone(), spec.desired);
    let (snapshot, snapshot_receiver) = watch::channel(view.clone());
    let now = env.clock.now();
    let policy = spec.policy.clone();
    let rotation_at = spec.rotation_resume.clone();
    let mut actor = Actor {
        bans: BanMatcher::new(bans.iter().cloned(), now),
        announcer: Announcer::new(spec.announcements.clone()),
        backoff: Backoff::new(policy.backoff_initial, policy.backoff_max),
        crash_loop: CrashLoop::new(policy.crash_loop),
        cpu: CpuWatch::new(policy.cpu_runaway),
        spec,
        env,
        probe,
        snapshot,
        view,
        process: None,
        console: None,
        attempt_started: None,
        last_query_ok: None,
        next_query: now,
        next_players: now,
        next_sample: now,
        next_window_check: now,
        window_hung_since: None,
        stop_deadline: None,
        start_after_stop: false,
        killed_for: None,
        next_start: None,
        tracker: PlayerTracker::default(),
        scheduled: None,
        pending: None,
        maintenance_until: None,
        start_after_maintenance: false,
        implausible_reported: false,
        rotation_at,
        start_index: None,
        coop_lifted: None,
        cdkey_skipped: None,
        previous_port: None,
        foreign_reply_reported: false,
    };
    actor.tracker.set_access(actor.spec.access());
    let task = tokio::spawn(actor.run(receiver, adopt));
    ServerHandle {
        id,
        commands,
        snapshot: snapshot_receiver,
        task,
    }
}

/// Types lines one after another on the blocking pool. Ends (dropping queued lines) when typing fails;
/// the actor then finds the window again.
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

struct Actor<H: DsHost, Q> {
    spec: ServerSpec,
    env: Environment<H>,
    probe: Q,
    snapshot: watch::Sender<ServerSnapshot>,
    /// The snapshot being worked on; published after every tick and command.
    view: ServerSnapshot,
    process: Option<Arc<Mutex<H::Process>>>,
    console: Option<mpsc::UnboundedSender<ConsoleLine>>,
    attempt_started: Option<Timestamp>,
    last_query_ok: Option<Timestamp>,
    next_query: Timestamp,
    next_players: Timestamp,
    next_sample: Timestamp,
    next_window_check: Timestamp,
    window_hung_since: Option<Timestamp>,
    stop_deadline: Option<Timestamp>,
    start_after_stop: bool,
    /// Set when the watchdog kills the process, so its exit is not counted as a plain crash.
    killed_for: Option<RestartReason>,
    /// When to start, and which attempt it is.
    next_start: Option<(Timestamp, u32)>,
    backoff: Backoff,
    crash_loop: CrashLoop,
    cpu: CpuWatch,
    tracker: PlayerTracker,
    bans: BanMatcher,
    announcer: Announcer,
    /// The next scheduled restart and the schedule it comes from.
    scheduled: Option<(Timestamp, usize)>,
    pending: Option<Pending>,
    /// Under maintenance until then.
    maintenance_until: Option<Timestamp>,
    /// It stopped during maintenance while meant to run: start it when the maintenance ends.
    start_after_maintenance: bool,
    implausible_reported: bool,
    /// The map the server is on (or was last on) and its place in the rotation.
    rotation_at: Option<RotationPosition>,
    /// Where in the rotation the last start began, until the server hosts.
    start_index: Option<usize>,
    /// Whether the co-op limit is lifted in the running process (`None`: not known).
    coop_lifted: Option<bool>,
    /// Whether the CD-key check is patched out in the running process (`None`: not known).
    cdkey_skipped: Option<bool>,
    /// The port the running process was started with, when the spec's port changed since: its
    /// `XDServer_<port>.txt` is deleted after it exits too.
    previous_port: Option<u16>,
    /// A reply from another server's query port was reported (once per process).
    foreign_reply_reported: bool,
}

/// Why a status query gave nothing usable.
#[derive(Debug)]
enum QueryProblem {
    NoReply(hd2sm_query::QueryError),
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

impl<H: DsHost, Q: StatusProbe> Actor<H, Q> {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        adopt: Option<ProcessRecord>,
    ) {
        if let Some(record) = adopt {
            self.adopt(record).await;
        }
        if self.process.is_none() && self.spec.desired == DesiredState::Running {
            self.next_start = Some((self.now(), 1));
        }
        // Set to stop while hd2sm was not running (`hd2sm server stop`): a server taken over is stopped,
        // as a running hd2sm would have done (found in the 6l acceptance: it was left running, and a
        // second stop changed nothing stored, so it sent nothing).
        if self.process.is_some() && self.spec.desired == DesiredState::Stopped {
            self.begin_stop(false).await;
        }
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None | Some(Command::Detach) => break,
                    Some(command) => self.command(command).await,
                },
                _ = tick.tick() => self.tick().await,
            }
            self.publish();
        }
    }

    fn now(&self) -> Timestamp {
        self.env.clock.now()
    }

    fn emit(&self, kind: EventKind) {
        let _ = self.env.events.send(Event {
            server: self.spec.id,
            at: self.now(),
            kind,
        });
    }

    fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.view.last_error = Some(message.clone());
        self.emit(EventKind::Warning { message });
    }

    fn set_state(&mut self, to: ServerState) {
        let from = self.view.state;
        if from != to {
            self.view.state = to;
            self.emit(EventKind::StateChanged { from, to });
        }
    }

    fn publish(&mut self) {
        self.view.desired = self.spec.desired;
        self.view.next_start = self.next_start.map(|(at, _)| at);
        self.view.next_restart = self.scheduled.map(|(at, _)| at);
        self.view.pending_restart = self.pending.as_ref().map(Pending::view);
        self.snapshot.send_replace(self.view.clone());
    }

    fn script_path(&self) -> PathBuf {
        self.spec.game_dir.join(START_SCRIPT_FILE)
    }

    /// Runs `f` on the process on the blocking pool; `None` without a process. The future only holds the
    /// process handle, not the actor.
    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut H::Process) -> T + Send + 'static,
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

    async fn send_command(&mut self, command: ConsoleCmd) -> bool {
        self.type_line(command.to_line()).await
    }

    /// What the placeholders stand for now (`name`: the player being welcomed).
    fn placeholder_values(&self, name: &str) -> Values {
        let status = self.view.status.as_ref();
        let map = status.map(|s| s.map.clone()).unwrap_or_default();
        Values {
            server: status
                .map(|s| s.hostname.clone())
                .filter(|h| !h.trim().is_empty())
                .unwrap_or_else(|| self.spec.profile.session_name.as_str().to_owned()),
            next_map: next_in_rotation(&self.spec.profile.rotation, &map),
            map,
            players: status.map(|_| self.view.player_count()),
            max_players: status.map(|s| u32::from(s.max_players)),
            name: name.to_owned(),
        }
    }

    async fn say(&mut self, text: &str) {
        for line in split_asay(text) {
            self.send_command(ConsoleCmd::Asay(line)).await;
        }
    }

    /// Deletes the start script (it holds the passwords). Awaited: a deletion left running in the
    /// background could land after the next start had written a new script, and the server would then
    /// start without one (seen on the real server: a restart came up with no settings and never hosted).
    /// The future does not borrow the actor.
    fn remove_script(&self) -> impl Future<Output = ()> + Send + 'static {
        let path = self.script_path();
        async move {
            let _ = spawn_blocking(move || std::fs::remove_file(path)).await;
        }
    }

    /// The server writes its settings, join password included, to `XDServer_<port>.txt` while it runs
    /// and deletes the file on `quit`; a crash or a kill leaves it behind (`docs/02-plan.md` §18). Deleted
    /// after every exit; a file that cannot be deleted is a warning.
    async fn remove_leftover_settings(&mut self) {
        let mut ports = vec![self.spec.port.get()];
        ports.extend(self.previous_port.take());
        for port in ports {
            self.remove_settings_file(port).await;
        }
    }

    async fn remove_settings_file(&mut self, port: u16) {
        let file = format!("XDServer_{port}.txt");
        let path = self.spec.game_dir.join(&file);
        let result = spawn_blocking(move || std::fs::remove_file(path)).await;
        if let Ok(Err(error)) = result
            && error.kind() != std::io::ErrorKind::NotFound
        {
            self.warn(format!(
                "could not delete the {file} the server left behind, which holds its join password: {error}"
            ));
        }
    }

    fn attach(&mut self, process: H::Process, now: Timestamp) {
        self.view.pid = Some(process.record().pid);
        self.view.process_started_at = Some(now);
        self.view.hosting_since = None;
        self.view.status = None;
        self.view.map_since = None;
        self.view.status_at = None;
        self.view.rtt = None;
        self.view.slots = None;
        self.view.slots_unavailable = None;
        self.view.cpu_percent = None;
        self.view.process = None;
        self.view.restart_required.clear();
        self.view.settings_need_restart = false;
        self.coop_lifted = None;
        self.cdkey_skipped = None;
        self.process = Some(Arc::new(Mutex::new(process)));
        self.console = None;
        self.last_query_ok = None;
        self.foreign_reply_reported = false;
        self.window_hung_since = None;
        self.killed_for = None;
        self.stop_deadline = None;
        self.next_query = now;
        self.next_players = now;
        self.next_sample = now;
        self.next_window_check = now;
        self.tracker.reset();
        self.cpu.reset();
        self.pending = None;
        self.scheduled = None;
    }

    async fn adopt(&mut self, record: ProcessRecord) {
        let host = self.env.host.clone();
        match spawn_blocking(move || host.adopt(&record)).await {
            Ok(Ok(Some(process))) => {
                let now = self.now();
                let pid = process.record().pid;
                self.attach(process, now);
                self.attempt_started = Some(now);
                self.set_state(ServerState::Starting { attempt: 1 });
                self.emit(EventKind::Warning {
                    message: format!("took over the running server process {pid}"),
                });
                self.check_coop(false).await;
                self.check_cdkey(false).await;
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => self.warn(format!("could not take over the old process: {error}")),
            Err(_) => {}
        }
    }

    async fn start(&mut self, attempt: u32) {
        self.next_start = None;
        if self.process.is_some() {
            return;
        }
        let now = self.now();
        let mut profile = self.spec.profile.clone();
        if profile.admin_pass.is_none() {
            // Without `adminpass` the server keeps a built-in default (the client's source port shows
            // one), which players could know: give it one nobody knows (security review D9).
            profile.admin_pass = Some(random_admin_pass());
        }
        let start_index = self.resume_point();
        if start_index != 0 {
            profile.rotation = starting_at(&profile.rotation, start_index);
        }
        self.start_index = Some(start_index);
        let script = match build_start_script(self.spec.port, &profile) {
            Ok(script) => script,
            Err(error) => return self.give_up(format!("cannot start: {error}")).await,
        };
        let path = self.script_path();
        let contents = script.file_contents();
        match spawn_blocking(move || std::fs::write(path, contents)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return self
                    .give_up(format!("cannot write the start script: {error}"))
                    .await;
            }
            Err(_) => return,
        }
        let mut request = LaunchRequest::with_start_script(
            self.spec.game_dir.clone(),
            self.spec.exe,
            &self.spec.name,
        );
        request.lift_coop_limit = wants_coop_lifted(&profile);
        request.skip_cdkey_check = wants_cdkey_skipped(&profile);
        let host = self.env.host.clone();
        match spawn_blocking(move || host.launch(&request)).await {
            Ok(Ok(process)) => {
                let record = process.record().clone();
                self.attach(process, now);
                self.attempt_started = Some(now);
                self.set_state(ServerState::Starting { attempt });
                self.emit(EventKind::ProcessStarted { record });
                self.check_coop(true).await;
                self.check_cdkey(true).await;
            }
            Ok(Err(error)) => {
                self.attempt_failed(attempt, format!("launch failed: {error}"))
                    .await;
            }
            Err(_) => {}
        }
    }

    /// Whether the co-op limit is lifted in the process just started (`launched`) or taken over, and a
    /// warning when the profile needs it and it is not.
    async fn check_coop(&mut self, launched: bool) {
        let Some(result) = self.call(|p| p.coop_limit_lifted()).await else {
            return;
        };
        let wanted = wants_coop_lifted(&self.spec.profile);
        self.coop_lifted = result.as_ref().ok().copied();
        match result {
            Ok(true) if launched => self.emit(EventKind::CoopLimitLifted {
                players: COOP_PLAYERS_LIFTED,
            }),
            Ok(true) => {}
            Ok(false) if wanted => self.warn(format!(
                "co-op is limited to {COOP_PLAYERS} players in this process: restart the server to lift it \
                 to {COOP_PLAYERS_LIFTED}"
            )),
            Err(reason) if wanted => self.warn(format!(
                "co-op stays limited to {COOP_PLAYERS} players: {reason}"
            )),
            _ => {}
        }
    }

    /// Whether the CD-key check is patched out in the process just started (`launched`) or taken over, and
    /// a warning when the profile asks for it and it is not.
    async fn check_cdkey(&mut self, launched: bool) {
        let Some(result) = self.call(|p| p.cdkey_check_skipped()).await else {
            return;
        };
        let wanted = wants_cdkey_skipped(&self.spec.profile);
        self.cdkey_skipped = result.as_ref().ok().copied();
        match result {
            Ok(true) if launched => self.emit(EventKind::CdKeyCheckSkipped),
            Ok(true) => {}
            Ok(false) if wanted => self.warn(
                "the CD-key check is not patched out in this process: restart the server to skip it"
                    .to_owned(),
            ),
            Err(reason) if wanted => {
                self.warn(format!("the CD-key check stays in force: {reason}"))
            }
            _ => {}
        }
    }

    /// Ends the process without waiting for it.
    async fn kill(&mut self) {
        if self.process.is_some() {
            let _ = self.call(|p| p.terminate()).await;
        }
        self.process = None;
        self.console = None;
        self.view.pid = None;
        self.view.hosting_since = None;
        self.remove_script().await;
    }

    /// Where a start begins in the rotation: where the server left off (the map after it, when it had
    /// trouble there), see [`hd2sm_core::rotation`]. Recorded in the event log.
    fn resume_point(&mut self) -> usize {
        let policy = &self.spec.policy;
        let Some(saved) = self.rotation_at.clone().filter(|_| policy.resume_rotation) else {
            return 0;
        };
        let rotation = &self.spec.profile.rotation;
        let index = resume_index(rotation, &saved, policy.skip_trouble_map);
        let Some(map) = rotation.get(index).map(|m| m.as_str().to_owned()) else {
            return 0;
        };
        let skipped =
            (saved.trouble && policy.skip_trouble_map && !saved.map.eq_ignore_ascii_case(&map))
                .then(|| saved.map.clone());
        if let Some(skipped) = &skipped {
            self.warn(format!(
                "the server had trouble on {skipped} last time: starting on {map}, the next map"
            ));
        }
        self.emit(EventKind::RotationResumed {
            map,
            index,
            skipped,
        });
        index
    }

    /// A map began: its place in the rotation, looked for from the place after the last map (or from
    /// where this start began).
    fn map_started(&mut self, map: &str) {
        let first = self.view.status.is_none();
        let from = if first {
            self.start_index
                .take()
                .or_else(|| self.rotation_at.as_ref().map(|r| r.index))
                .unwrap_or(0)
        } else {
            self.rotation_at.as_ref().map_or(0, |r| r.index + 1)
        };
        let index = find_index(&self.spec.profile.rotation, map, from);
        if let Some(index) = index {
            self.rotation_at = Some(RotationPosition {
                map: map.to_owned(),
                index,
                trouble: false,
            });
        }
        self.emit(EventKind::MapStarted {
            map: map.to_owned(),
            index,
        });
    }

    /// The server crashed, hung or failed to start: the map it was on (or starting on) is recorded as
    /// possibly to blame.
    fn note_trouble(
        &mut self,
        cause: TroubleCause,
        map: Option<String>,
        map_since: Option<Timestamp>,
        players: Option<u32>,
    ) {
        let now = self.now();
        let rotation = &self.spec.profile.rotation;
        let (map, index) = match map.filter(|m| !m.is_empty()) {
            Some(map) => {
                let index = self
                    .rotation_at
                    .as_ref()
                    .filter(|r| r.map.eq_ignore_ascii_case(&map))
                    .map(|r| r.index)
                    .or_else(|| find_index(rotation, &map, 0));
                (map, index)
            }
            // Not hosting yet: the map it was starting on.
            None => match self
                .start_index
                .and_then(|i| rotation.get(i).map(|m| (m.as_str().to_owned(), Some(i))))
            {
                Some(found) => found,
                None => return,
            },
        };
        if let Some(index) = index {
            self.rotation_at = Some(RotationPosition {
                map: map.clone(),
                index,
                trouble: true,
            });
        }
        self.emit(EventKind::MapTrouble {
            map,
            index,
            cause,
            map_seconds: map_since.map(|t| since(now, t).as_secs()),
            players,
        });
    }

    async fn attempt_failed(&mut self, attempt: u32, reason: String) {
        self.kill().await;
        self.warn(format!("start attempt {attempt} failed: {reason}"));
        if attempt < self.spec.policy.start_attempts {
            self.next_start = Some((self.now(), attempt + 1));
        } else {
            self.give_up(format!("{attempt} start attempts failed; last: {reason}"))
                .await;
        }
    }

    async fn give_up(&mut self, reason: String) {
        self.kill().await;
        self.next_start = None;
        self.pending = None;
        self.scheduled = None;
        self.view.last_error = Some(reason.clone());
        self.set_state(ServerState::Failed);
        self.emit(EventKind::GaveUp { reason });
    }

    async fn begin_stop(&mut self, start_after: bool) {
        let now = self.now();
        self.pending = None;
        self.scheduled = None;
        if self.process.is_none() {
            if self.view.state != ServerState::Failed || start_after {
                self.set_state(ServerState::Stopped);
            }
            if start_after {
                self.next_start = Some((now, 1));
            }
            return;
        }
        self.start_after_stop = start_after;
        self.set_state(ServerState::Stopping);
        self.stop_deadline = Some(after(now, self.spec.policy.stop_grace));
        if !self.send_command(ConsoleCmd::Quit).await {
            // No window to type into: do not wait for a quit that cannot arrive.
            self.stop_deadline = Some(now);
        }
    }

    /// The watchdog ends a hung or runaway server; the exit is handled on the next tick.
    async fn kill_for(&mut self, reason: RestartReason) {
        self.killed_for = Some(reason);
        self.warn(format!("ending the server process: {reason:?}"));
        let _ = self.call(|p| p.terminate()).await;
    }

    async fn on_exit(&mut self, exit: ExitInfo) {
        let now = self.now();
        let killed = self.killed_for.take();
        let state = self.view.state;
        let last_status = self.view.status.take();
        let trouble = match state {
            ServerState::Stopping => None,
            ServerState::Starting { .. } if killed.is_none() => Some(TroubleCause::StartFailed),
            _ => trouble_of(killed),
        };
        if let Some(cause) = trouble {
            let players = last_status.as_ref().map(|s| u32::from(s.num_players));
            self.note_trouble(
                cause,
                last_status.map(|s| s.map),
                self.view.map_since,
                players,
            );
        }
        self.process = None;
        self.console = None;
        self.view.pid = None;
        self.view.hosting_since = None;
        self.view.status = None;
        self.view.map_since = None;
        self.view.slots = None;
        self.view.cpu_percent = None;
        self.pending = None;
        self.scheduled = None;
        self.stop_deadline = None;
        self.remove_script().await;
        self.remove_leftover_settings().await;
        self.emit(EventKind::ProcessExited {
            code: exit.code,
            expected: state == ServerState::Stopping || killed.is_some(),
        });
        match state {
            ServerState::Stopping => {
                self.set_state(ServerState::Stopped);
                if std::mem::take(&mut self.start_after_stop) {
                    self.next_start = Some((now, 1));
                }
            }
            ServerState::Starting { attempt } if killed.is_none() => {
                self.attempt_failed(
                    attempt,
                    format!("the server exited while starting (code {:?})", exit.code),
                )
                .await;
            }
            _ if self.maintenance_until.is_some() => {
                self.set_state(ServerState::Crashed);
                // Only what the watchdog would have done anyway, done later.
                if self.spec.policy.watchdog && self.spec.desired == DesiredState::Running {
                    self.start_after_maintenance = true;
                    self.warn(
                        "the server stopped during maintenance: it is started again when the maintenance ends",
                    );
                }
            }
            _ => {
                let reason = killed.unwrap_or(RestartReason::Crashed);
                if self.crash_loop.record(now) {
                    let limit = self.spec.policy.crash_loop;
                    return self
                        .give_up(format!(
                            "{} crashes or forced restarts within {} minutes",
                            limit.crashes,
                            limit.within.as_secs() / 60
                        ))
                        .await;
                }
                self.set_state(ServerState::Crashed);
                if self.spec.policy.watchdog && self.spec.desired == DesiredState::Running {
                    let delay = self.backoff.next_delay();
                    self.next_start = Some((after(now, delay), 1));
                    self.emit(EventKind::Restarting { reason, delay });
                }
            }
        }
    }

    /// Starts or ends maintenance as the windows and the end set by hand say.
    fn check_maintenance(&mut self, now: Timestamp) {
        let until = self.spec.maintenance.open_until(now, &self.env.time_zone);
        match (self.maintenance_until, until) {
            (None, Some(until)) => self.emit(EventKind::MaintenanceStarted { until }),
            (Some(_), None) => {
                self.emit(EventKind::MaintenanceEnded);
                if std::mem::take(&mut self.start_after_maintenance)
                    && self.spec.desired == DesiredState::Running
                    && self.process.is_none()
                    && self.next_start.is_none()
                {
                    self.emit(EventKind::Restarting {
                        reason: RestartReason::Crashed,
                        delay: Duration::ZERO,
                    });
                    self.next_start = Some((now, 1));
                }
            }
            _ => {}
        }
        self.maintenance_until = until;
        self.view.maintenance_until = until;
    }

    async fn tick(&mut self) {
        let now = self.now();
        self.check_maintenance(now);
        if self.process.is_some()
            && let Some(Some(exit)) = self.call(|p| p.poll_exit()).await
        {
            self.on_exit(exit).await;
        }
        let now = self.now();
        if let Some((at, attempt)) = self.next_start
            && now >= at
            && self.process.is_none()
        {
            self.start(attempt).await;
        }
        let now = self.now();
        match self.view.state {
            ServerState::Starting { attempt } => self.tick_starting(now, attempt).await,
            ServerState::Running | ServerState::Unresponsive => self.tick_up(now).await,
            // The grace period for `quit` is over.
            ServerState::Stopping if self.stop_deadline.is_some_and(|deadline| now >= deadline) => {
                self.stop_deadline = None;
                let _ = self.call(|p| p.terminate()).await;
            }
            _ => {}
        }
        self.view.crashes_recent = self.crash_loop.count(self.now());
    }

    /// Queries the server. A reply that names another game port (`hostport`) belongs to another server and
    /// counts as no reply: a server whose ports were taken moves its query port, so port + 3 can be someone
    /// else's (spike S5).
    async fn query(&mut self) -> Result<QueryResult, QueryProblem> {
        let expected = self.spec.port.get();
        let result = self
            .probe
            .query(self.spec.port)
            .await
            .map_err(QueryProblem::NoReply)?;
        match result.status.host_port() {
            Some(port) if port != expected => {
                if !self.foreign_reply_reported {
                    self.foreign_reply_reported = true;
                    self.warn(format!(
                        "the reply on query port {} comes from the server on game port {port}, not \
                         {expected}: another program holds this server's ports",
                        self.spec.port.query_port()
                    ));
                }
                Err(QueryProblem::ForeignReply(port))
            }
            _ => Ok(result),
        }
    }

    /// A LAN (`domain local`) server: it answers no status query, so it is watched through its port.
    fn lan(&self) -> bool {
        self.spec.profile.domain == Domain::Local
    }

    /// Whether a LAN server's process has its hosting port open.
    async fn lan_port_open(&mut self) -> bool {
        matches!(self.call(|p| p.udp_ports()).await, Some(Ok(ports)) if ports.contains(&LAN_PORT))
    }

    /// The server's status: the query's reply, or for a LAN server `None` when its port is open.
    async fn check_alive(&mut self) -> Result<Option<QueryResult>, String> {
        if self.lan() {
            if self.lan_port_open().await {
                Ok(None)
            } else {
                Err(format!(
                    "UDP {LAN_PORT} is not open (a LAN server answers no status query)"
                ))
            }
        } else {
            self.query().await.map(Some).map_err(|e| e.to_string())
        }
    }

    async fn tick_starting(&mut self, now: Timestamp, attempt: u32) {
        if self.process.is_none() {
            return;
        }
        if now >= self.next_query {
            self.next_query = after(now, self.spec.policy.query_every);
            match self.check_alive().await {
                Ok(None) => return self.became_hosting(now, None).await,
                Ok(Some(result)) if result.status.is_hosting() => {
                    return self.became_hosting(now, Some(result)).await;
                }
                _ => {}
            }
        }
        let started = self.attempt_started.unwrap_or(now);
        if since(now, started) >= self.spec.policy.start_timeout {
            let timeout = self.spec.policy.start_timeout.as_secs();
            let status = self.view.status.clone();
            let players = status.as_ref().map(|s| u32::from(s.num_players));
            self.note_trouble(
                TroubleCause::StartFailed,
                status.map(|s| s.map),
                self.view.map_since,
                players,
            );
            self.attempt_failed(attempt, format!("not hosting after {timeout} s"))
                .await;
        }
    }

    async fn became_hosting(&mut self, now: Timestamp, result: Option<QueryResult>) {
        self.set_state(ServerState::Running);
        self.view.hosting_since = Some(now);
        self.view.last_error = None;
        self.last_query_ok = Some(now);
        if let Some(result) = result {
            self.record_status(now, result);
        }
        // The start script holds the passwords.
        self.remove_script().await;
        self.announcer.restart(now);
        self.plan_schedule(now);
    }

    fn record_status(&mut self, now: Timestamp, result: QueryResult) {
        let new_map = !result.status.map.is_empty()
            && self
                .view
                .status
                .as_ref()
                .is_none_or(|previous| !previous.map.eq_ignore_ascii_case(&result.status.map));
        if new_map {
            self.map_started(&result.status.map);
        }
        if let Some(previous) = &self.view.status
            && !previous.map.is_empty()
            && !result.status.map.is_empty()
            && previous.map != result.status.map
        {
            self.emit(EventKind::MapChanged {
                from: previous.map.clone(),
                to: result.status.map.clone(),
            });
        }
        let same_map = self
            .view
            .status
            .as_ref()
            .is_some_and(|previous| previous.map == result.status.map);
        if !same_map || self.view.map_since.is_none() {
            self.view.map_since = Some(now);
        }
        self.view.status = Some(result.status);
        self.view.status_at = Some(now);
        self.view.rtt = Some(result.rtt);
    }

    async fn tick_up(&mut self, now: Timestamp) {
        let policy = self.spec.policy.clone();
        // During maintenance the watchdog only watches.
        let watching = policy.watchdog && self.maintenance_until.is_none();

        if now >= self.next_query {
            self.next_query = after(now, policy.query_every);
            match self.check_alive().await {
                Ok(result) => {
                    self.last_query_ok = Some(now);
                    if let Some(result) = result {
                        self.record_status(now, result);
                    }
                    if self.view.state == ServerState::Unresponsive {
                        self.set_state(ServerState::Running);
                    }
                }
                Err(error) => {
                    let silent = since(now, self.last_query_ok.unwrap_or(now));
                    if self.view.state == ServerState::Running
                        && silent >= policy.unresponsive_after
                    {
                        self.set_state(ServerState::Unresponsive);
                        self.warn(format!(
                            "no status reply for {} s: {error}",
                            silent.as_secs()
                        ));
                    }
                    if watching
                        && policy
                            .hang_restart_after
                            .is_some_and(|limit| silent >= limit)
                    {
                        return self.kill_for(RestartReason::Unresponsive).await;
                    }
                }
            }
        }

        if now >= self.next_players {
            self.next_players = after(now, policy.players_every);
            self.poll_players(now).await;
        }

        if now >= self.next_sample {
            self.next_sample = after(now, policy.sample_every);
            if let Some(Ok(sample)) = self.call(|p| p.sample()).await {
                let (percent, runaway) = self.cpu.observe(now, sample.cpu_time);
                self.view.cpu_percent = percent;
                self.view.process = Some(sample);
                if runaway && watching {
                    return self.kill_for(RestartReason::CpuRunaway).await;
                }
            }
        }

        if now >= self.next_window_check {
            self.next_window_check = after(now, policy.window_check_every);
            match self.call(|p| p.window_responding()).await {
                Some(Some(false)) => {
                    let hung_since = *self.window_hung_since.get_or_insert(now);
                    if watching
                        && policy
                            .window_hang_after
                            .is_some_and(|limit| since(now, hung_since) >= limit)
                    {
                        return self.kill_for(RestartReason::WindowHung).await;
                    }
                }
                _ => self.window_hung_since = None,
            }
        }

        if self
            .view
            .hosting_since
            .is_some_and(|since_| since(now, since_) >= policy.stable_after)
        {
            self.backoff.reset();
        }

        if self.view.state == ServerState::Running {
            let players = self.view.player_count();
            let due = self.announcer.due(now, players);
            if !due.is_empty() {
                let values = self.placeholder_values("");
                for text in due {
                    let text = fill(&text, &values);
                    self.say(&text).await;
                    self.emit(EventKind::Announced { text });
                }
            }
            self.tick_schedule(now, players).await;
        }
    }

    async fn poll_players(&mut self, now: Timestamp) {
        let table = self.call(|p| p.players()).await;
        let query_names: Vec<String> = self
            .view
            .status
            .iter()
            .flat_map(|s| &s.players)
            .map(|p| p.name.clone())
            .collect();
        let query_names: Vec<&str> = query_names.iter().map(String::as_str).collect();
        let observed: Vec<Observed> = match table {
            Some(Ok(PlayerTable::Slots(slots)))
                if is_plausible(&slots) || matches_query(&slots, &query_names) =>
            {
                self.implausible_reported = false;
                self.view.slots_unavailable = None;
                let teams: std::collections::HashMap<&str, i32> = self
                    .view
                    .status
                    .iter()
                    .flat_map(|s| &s.players)
                    .map(|p| (p.name.as_str(), p.team))
                    .collect();
                let observed = slots
                    .iter()
                    .map(|s| Observed {
                        slot: Some(s.slot),
                        name: s.name.clone(),
                        ip: s.ip,
                        in_game: s.in_game,
                        team: teams.get(s.name.as_str()).copied(),
                    })
                    .collect();
                self.view.slots = Some(slots);
                observed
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
                self.view.slots = None;
                self.view.slots_unavailable = Some(reason);
                self.view
                    .status
                    .iter()
                    .flat_map(|s| &s.players)
                    .map(|p| Observed {
                        slot: None,
                        name: p.name.clone(),
                        ip: None,
                        // The status query cannot tell a loading player apart.
                        in_game: true,
                        team: Some(p.team),
                    })
                    .collect()
            }
        };
        let actions = self.tracker.update(
            now,
            self.spec.id,
            &observed,
            &self.bans,
            self.spec.appeal_hint.as_deref(),
        );
        for action in actions {
            self.act(action).await;
        }
    }

    async fn act(&mut self, action: Action) {
        match action {
            Action::Welcome(player) => {
                let text = self.spec.announcements.welcome.trim().to_owned();
                if !text.is_empty() {
                    let filled = fill(&text, &self.placeholder_values(&player.name));
                    self.say(&filled).await;
                }
            }
            Action::Joined(player) => self.emit(EventKind::PlayerJoined {
                slot: player.slot,
                name: player.name,
                ip: player.ip,
            }),
            Action::Left(player) => self.emit(EventKind::PlayerLeft {
                name: player.name,
                ip: player.ip,
            }),
            Action::KickDeferred { player, cause } => self.emit(EventKind::KickDeferred {
                name: player.name,
                ip: player.ip,
                rule: cause.rule(),
                ban: cause.ban_id(),
            }),
            Action::ClanWarn {
                player,
                clan,
                messages,
            } => {
                for line in messages {
                    self.send_command(ConsoleCmd::Asay(line)).await;
                }
                self.emit(EventKind::ClanWarned {
                    name: player.name,
                    side: clan.side,
                });
            }
            Action::Kick {
                player,
                cause,
                messages,
                attempt,
            } => {
                for line in messages {
                    self.send_command(ConsoleCmd::Asay(line)).await;
                }
                let kick = match player.slot {
                    Some(slot) => Some(ConsoleCmd::KickSlot(slot)),
                    None => KickName::new(player.name.clone())
                        .ok()
                        .map(ConsoleCmd::KickName),
                };
                match kick {
                    Some(kick) => {
                        if self.send_command(kick).await {
                            self.emit(EventKind::PlayerKicked {
                                name: player.name,
                                ip: player.ip,
                                rule: cause.rule(),
                                ban: cause.ban_id(),
                                attempt,
                            });
                        } else {
                            self.warn(format!(
                                "could not reach the console to kick {}",
                                player.name
                            ));
                        }
                    }
                    None => self.warn(format!(
                        "cannot kick {:?}: the name cannot be typed and the slot is unknown",
                        player.name
                    )),
                }
            }
            Action::KickFailed { player, cause } => self.emit(EventKind::KickFailed {
                name: player.name,
                rule: cause.rule(),
                ban: cause.ban_id(),
            }),
        }
    }

    fn plan_schedule(&mut self, now: Timestamp) {
        let anchor = self.view.hosting_since.unwrap_or(now);
        self.scheduled = self
            .spec
            .schedules
            .iter()
            .enumerate()
            .filter_map(|(index, schedule)| {
                schedule
                    .next(anchor, now, &self.env.time_zone)
                    .map(|at| (at, index))
            })
            .min();
    }

    async fn tick_schedule(&mut self, now: Timestamp, players: u32) {
        // Scheduled restarts wait for the end of maintenance; one an admin asked for does not.
        if self.maintenance_until.is_some()
            && self
                .pending
                .as_ref()
                .is_none_or(|p| p.reason == RestartReason::Scheduled)
        {
            return;
        }
        let first_warning = Duration::from_secs(COUNTDOWN[0].0.unsigned_abs());
        if self.pending.is_none()
            && let Some((at, index)) = self.scheduled
            && now >= before(at, first_warning)
        {
            self.pending = Some(Pending {
                restart: self.spec.schedules[index].pending(at),
                reason: RestartReason::Scheduled,
                scheduled: true,
                waiting_reported: false,
            });
        }
        let Some(pending) = &mut self.pending else {
            return;
        };
        let tick = pending.restart.tick(now, players);
        let reason = pending.reason;
        let waiting = (!tick.restart
            && !pending.waiting_reported
            && players > 0
            && now >= pending.restart.scheduled_at())
        .then(|| {
            pending.waiting_reported = true;
            pending.restart.deadline()
        });
        if let Some(message) = tick.announce {
            self.say(message).await;
        }
        if let Some(deadline) = waiting {
            self.emit(EventKind::RestartWaiting {
                reason,
                players,
                deadline,
            });
        }
        if tick.restart {
            self.emit(EventKind::Restarting {
                reason,
                delay: Duration::ZERO,
            });
            self.begin_stop(true).await;
        }
    }

    fn plan_restart(&mut self, plan: PlannedRestart) {
        if self.view.state != ServerState::Running {
            self.warn("a restart for later was not planned: the server is not running a game");
            return;
        }
        let wait = plan
            .wait_for_empty
            .map(|d| jiff::SignedDuration::try_from(d).unwrap_or(jiff::SignedDuration::MAX));
        let restart = PendingRestart::new(plan.at, wait, plan.announce);
        self.emit(EventKind::RestartPlanned {
            reason: plan.reason,
            at: restart.scheduled_at(),
            deadline: restart.deadline(),
        });
        self.pending = Some(Pending {
            restart,
            reason: plan.reason,
            scheduled: false,
            waiting_reported: false,
        });
    }

    async fn cancel_restart(&mut self, now: Timestamp) {
        let skipped = match self.pending.take() {
            Some(pending) => {
                if pending.restart.announced() && self.view.state.is_up() {
                    self.say("Restart cancelled.").await;
                }
                self.emit(EventKind::RestartCancelled {
                    reason: pending.reason,
                    at: pending.restart.scheduled_at(),
                });
                pending.scheduled.then(|| pending.restart.scheduled_at())
            }
            None => match self.scheduled {
                Some((at, _)) => {
                    self.emit(EventKind::RestartCancelled {
                        reason: RestartReason::Scheduled,
                        at,
                    });
                    Some(at)
                }
                None => {
                    self.warn("no restart is pending");
                    None
                }
            },
        };
        // Skip that occurrence: plan the one after it.
        if let Some(at) = skipped {
            let after_it = at
                .checked_add(jiff::SignedDuration::from_secs(1))
                .unwrap_or(at);
            self.scheduled = self
                .spec
                .schedules
                .iter()
                .enumerate()
                .filter_map(|(index, schedule)| {
                    schedule
                        .next(after_it, after_it.max(now), &self.env.time_zone)
                        .map(|at| (at, index))
                })
                .min();
        }
    }

    async fn apply_profile(&mut self, profile: Profile) {
        let mut diff = diff_profiles(&self.spec.profile, &profile);
        // More than 6 co-op players needs the limit lifted, which happens only when the server starts.
        if wants_coop_lifted(&profile)
            && self.process.is_some()
            && self.coop_lifted != Some(true)
            && !diff.restart_required.contains(&ProfileField::MaxClients)
        {
            diff.restart_required.push(ProfileField::MaxClients);
        }
        self.spec.profile = profile;
        self.tracker.set_access(self.spec.access());
        if self.view.state.is_up() {
            for (_, command) in &diff.hot {
                self.send_command(command.clone()).await;
            }
            for field in &diff.restart_required {
                if !self.view.restart_required.contains(field) {
                    self.view.restart_required.push(*field);
                }
            }
        }
        self.emit(EventKind::ProfileApplied {
            hot: diff.hot.iter().map(|(field, _)| *field).collect(),
            restart_required: diff.restart_required.clone(),
        });
        // ServerManager's rule: a configuration change lifts a permanent error.
        if self.view.state == ServerState::Failed && self.spec.desired == DesiredState::Running {
            self.crash_loop.clear();
            self.backoff.reset();
            self.next_start = Some((self.now(), 1));
        }
    }

    async fn admin_line(&mut self, command: ConsoleCmd) {
        let line = command.to_line();
        let text = line.redacted().into_owned();
        if self.view.state.is_up() && self.type_line(line).await {
            self.emit(EventKind::ConsoleSent { line: text });
        } else {
            self.warn(format!("not sent ({text}): the server is not running"));
        }
    }

    async fn want_running(&mut self) {
        self.spec.desired = DesiredState::Running;
        self.crash_loop.clear();
        self.backoff.reset();
        if self.view.state == ServerState::Stopping {
            self.start_after_stop = true;
        } else if self.process.is_none() {
            self.start(1).await;
        }
    }

    async fn want_stopped(&mut self) {
        self.spec.desired = DesiredState::Stopped;
        self.next_start = None;
        self.start_after_stop = false;
        if self.process.is_some() {
            if self.view.state != ServerState::Stopping {
                self.begin_stop(false).await;
            }
        } else {
            self.set_state(ServerState::Stopped);
        }
    }

    fn set_policy(&mut self, policy: WatchPolicy) {
        self.backoff = Backoff::new(policy.backoff_initial, policy.backoff_max);
        self.crash_loop = CrashLoop::new(policy.crash_loop);
        self.cpu = CpuWatch::new(policy.cpu_runaway);
        self.spec.policy = policy;
    }

    fn set_schedules(&mut self, schedules: Vec<RestartSchedule>, now: Timestamp) {
        self.spec.schedules = schedules;
        if self.pending.as_ref().is_some_and(|p| p.scheduled) {
            self.pending = None;
        }
        if self.view.state == ServerState::Running {
            self.plan_schedule(now);
        }
    }

    /// Brings the actor in line with a changed stored configuration: profile changes go through the
    /// usual hot/restart split, port, exe and folder changes wait for the next start, and a changed
    /// desired state starts or stops the server.
    async fn update_spec(&mut self, spec: ServerSpec, now: Timestamp) {
        if spec.profile != self.spec.profile {
            self.apply_profile(spec.profile.clone()).await;
        }
        if spec.policy != self.spec.policy {
            self.set_policy(spec.policy.clone());
        }
        if spec.announcements != self.spec.announcements {
            self.announcer.set(spec.announcements.clone());
            self.spec.announcements = spec.announcements.clone();
        }
        if spec.schedules != self.spec.schedules {
            self.set_schedules(spec.schedules.clone(), now);
        }
        let needs_restart = spec.port != self.spec.port
            || spec.exe != self.spec.exe
            || spec.game_dir != self.spec.game_dir;
        if needs_restart && self.process.is_some() {
            self.view.settings_need_restart = true;
        }
        if spec.port != self.spec.port {
            if self.process.is_some() {
                self.previous_port.get_or_insert(self.spec.port.get());
            } else {
                let old = self.spec.port.get();
                self.remove_settings_file(old).await;
            }
        }
        self.spec.port = spec.port;
        self.spec.exe = spec.exe;
        self.spec.game_dir = spec.game_dir;
        self.spec.appeal_hint = spec.appeal_hint;
        if spec.whitelist != self.spec.whitelist {
            self.spec.whitelist = spec.whitelist;
            self.tracker.set_access(self.spec.access());
        }
        self.spec.maintenance = spec.maintenance;
        self.spec.name = spec.name.clone();
        self.view.name = spec.name;
        if spec.desired != self.spec.desired {
            match spec.desired {
                DesiredState::Running => self.want_running().await,
                DesiredState::Stopped => self.want_stopped().await,
            }
        }
    }

    async fn command(&mut self, command: Command) {
        let now = self.now();
        match command {
            Command::Start => self.want_running().await,
            Command::Stop => self.want_stopped().await,
            Command::UpdateSpec(spec) => self.update_spec(*spec, now).await,
            Command::PublicRestart
                if self.spec.desired != DesiredState::Running
                    || self.maintenance_until.is_some() =>
            {
                // The site's gate read an older state: an admin has stopped the server, or maintenance
                // began, since. A visitor never starts a server an admin wants stopped (review B4).
            }
            command @ (Command::Restart | Command::PublicRestart) => {
                let reason = if matches!(command, Command::PublicRestart) {
                    RestartReason::Public
                } else {
                    RestartReason::Requested
                };
                self.spec.desired = DesiredState::Running;
                if self.process.is_some() {
                    self.emit(EventKind::Restarting {
                        reason,
                        delay: Duration::ZERO,
                    });
                    self.begin_stop(true).await;
                } else {
                    self.start(1).await;
                }
            }
            Command::ApplyProfile(profile) => self.apply_profile(*profile).await,
            Command::SetPolicy(policy) => self.set_policy(*policy),
            Command::SetAnnouncements(announcements) => {
                self.announcer.set(announcements.clone());
                self.spec.announcements = announcements;
            }
            Command::SetSchedules(schedules) => self.set_schedules(schedules, now),
            Command::PlanRestart(plan) => self.plan_restart(plan),
            Command::CancelRestart => self.cancel_restart(now).await,
            Command::SetBans(bans) => self.bans = BanMatcher::new(bans.iter().cloned(), now),
            Command::Console(line) => {
                let text = line.redacted().into_owned();
                if self.view.state.is_up() && self.type_line(line).await {
                    self.emit(EventKind::ConsoleSent { line: text });
                } else {
                    self.warn(format!("not sent ({text}): the server is not running"));
                }
            }
            Command::Chat(text) => {
                if self.view.state.is_up() {
                    self.say(&text).await;
                    self.emit(EventKind::ConsoleSent {
                        line: format!("asay {text}"),
                    });
                } else {
                    self.warn("chat not sent: the server is not running");
                }
            }
            Command::Kick(slot) => {
                // The server does not check the number in `kickplayer <n>`: past the 32 records it reserves
                // it reads unrelated memory and acts on it (spike S4, docs/04-live-check.md). Only kick a
                // slot the last player read showed in use; records are never removed, so it stays valid.
                // Nor while that player is still loading: the kick does nothing then and crashed the
                // client in the live check.
                let occupant = self
                    .view
                    .slots
                    .as_ref()
                    .map(|slots| slots.iter().find(|p| p.slot == slot).map(|p| p.in_game));
                match occupant {
                    Some(Some(true)) => self.admin_line(ConsoleCmd::KickSlot(slot)).await,
                    Some(Some(false)) => self.warn(format!(
                        "not sent (kickplayer {slot}): the player in slot {slot} is still loading; a \
                         kick now does nothing and can crash their game, so try again once they are in"
                    )),
                    Some(None) => self.warn(format!(
                        "not sent (kickplayer {slot}): no player in slot {slot} at the last read"
                    )),
                    None => self.warn(format!(
                        "not sent (kickplayer {slot}): kicking by slot needs the player table, which \
                         is not available for this server"
                    )),
                }
            }
            Command::NextMap => self.admin_line(ConsoleCmd::NextMap).await,
            Command::RestartRound => self.admin_line(ConsoleCmd::RestartRound).await,
            Command::Detach => {}
        }
    }
}

/// A random admin password for a profile without one: letters and digits, starting with a letter.
fn random_admin_pass() -> hd2sm_core::console::Password {
    use rand::RngExt;
    const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ";
    const ALL: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    let mut text = String::with_capacity(20);
    text.push(char::from(LETTERS[rng.random_range(0..LETTERS.len())]));
    for _ in 0..19 {
        text.push(char::from(ALL[rng.random_range(0..ALL.len())]));
    }
    hd2sm_core::console::Password::new(text).expect("letters and digits fit a password")
}

/// The watchdog's reason for ending a server, as map trouble; `None` for a restart someone asked for.
fn trouble_of(killed: Option<RestartReason>) -> Option<TroubleCause> {
    match killed {
        None | Some(RestartReason::Crashed) => Some(TroubleCause::Crashed),
        Some(RestartReason::Unresponsive) => Some(TroubleCause::Unresponsive),
        Some(RestartReason::CpuRunaway) => Some(TroubleCause::CpuRunaway),
        Some(RestartReason::WindowHung) => Some(TroubleCause::WindowHung),
        Some(RestartReason::Scheduled | RestartReason::Requested | RestartReason::Public) => None,
    }
}
