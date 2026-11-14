//! An in-memory [`DsHost`] for supervisor tests on any OS. Tests launch "servers", then script what
//! happens to them (exit, hang, players) and check what was typed.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hd2sm_core::console::ConsoleLine;
use hd2sm_core::host::{
    ConsoleSink, DsHost, DsProcess, ExitInfo, HostError, LaunchRequest, PlayerTable, ProcessRecord,
    ProcessSample,
};
use hd2sm_core::script::START_SCRIPT_FILE;

/// One simulated server, as tests see and change it.
#[derive(Debug, Clone)]
pub struct MockServer {
    pub request: LaunchRequest,
    pub record: ProcessRecord,
    pub exit: Option<ExitInfo>,
    /// Every line typed into its console, in order.
    pub typed: Vec<String>,
    pub players: PlayerTable,
    pub sample: ProcessSample,
    pub responding: Option<bool>,
    /// Whether its console window can be found.
    pub window: bool,
    pub terminated: bool,
    /// The start script as it was in the game folder at launch (`None`: missing), which is what a real
    /// server would have read.
    pub script_at_launch: Option<String>,
    /// What [`DsProcess::coop_limit_lifted`] says: lifted when the launch asked for it.
    pub coop_lifted: Result<bool, String>,
    /// What [`DsProcess::cdkey_check_skipped`] says: skipped when the launch asked for it.
    pub cdkey_skipped: Result<bool, String>,
    /// What [`DsProcess::connect_gate_opened`] says: open when the launch asked for it.
    pub connect_gate_opened: Result<bool, String>,
    /// What [`DsProcess::udp_ports`] says: a LAN start script (`domain local`) opens 31567–31568, as the
    /// real server does.
    pub udp_ports: Vec<u16>,
}

type LineHandler = Box<dyn FnMut(&mut MockServer, &str) + Send>;

#[derive(Default)]
struct State {
    next_pid: u32,
    servers: BTreeMap<u32, MockServer>,
    launch_failures: Vec<HostError>,
    coop_refusal: Option<String>,
    cdkey_refusal: Option<String>,
    relay_refusal: Option<String>,
    line_handler: Option<LineHandler>,
}

#[derive(Clone, Default)]
pub struct MockHost {
    state: Arc<Mutex<State>>,
}

impl MockHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lifting the co-op limit fails from now on, for `reason` (an unknown build, say).
    pub fn refuse_coop_lift(&self, reason: &str) {
        self.lock().coop_refusal = Some(reason.to_owned());
    }

    /// Skipping the CD-key check fails from now on, for `reason` (an unknown build, say).
    pub fn refuse_cdkey_skip(&self, reason: &str) {
        self.lock().cdkey_refusal = Some(reason.to_owned());
    }

    /// Opening the connect gate fails from now on, for `reason` (an unknown build, say).
    pub fn refuse_connect_gate(&self, reason: &str) {
        self.lock().relay_refusal = Some(reason.to_owned());
    }

    /// The next launch fails with `error`.
    pub fn fail_next_launch(&self, error: HostError) {
        self.lock().launch_failures.push(error);
    }

    /// Called for every typed line, after it is recorded (`quit` already ends the server).
    pub fn on_line(&self, handler: impl FnMut(&mut MockServer, &str) + Send + 'static) {
        self.lock().line_handler = Some(Box::new(handler));
    }

    pub fn server(&self, pid: u32) -> Option<MockServer> {
        self.lock().servers.get(&pid).cloned()
    }

    /// Changes a server, e.g. `host.update(pid, |s| s.exit = Some(ExitInfo { code: Some(3) }))`.
    pub fn update(&self, pid: u32, change: impl FnOnce(&mut MockServer)) {
        if let Some(server) = self.lock().servers.get_mut(&pid) {
            change(server);
        }
    }

    /// Every launched pid, oldest first.
    pub fn pids(&self) -> Vec<u32> {
        self.lock().servers.keys().copied().collect()
    }

    /// Pids that have not exited.
    pub fn running(&self) -> Vec<u32> {
        self.lock()
            .servers
            .iter()
            .filter(|(_, s)| s.exit.is_none())
            .map(|(pid, _)| *pid)
            .collect()
    }
}

impl DsHost for MockHost {
    type Process = MockProcess;

    fn launch(&self, request: &LaunchRequest) -> Result<MockProcess, HostError> {
        let mut state = self.lock();
        if let Some(error) = state.launch_failures.pop() {
            return Err(error);
        }
        state.next_pid += 4;
        let pid = 1000 + state.next_pid;
        let record = ProcessRecord {
            pid,
            creation_time: u64::from(pid) * 1_000,
            exe_path: request.exe_path(),
        };
        let coop_lifted = match (&state.coop_refusal, request.lift_coop_limit) {
            (Some(reason), true) => Err(reason.clone()),
            (_, lift) => Ok(lift),
        };
        let connect_gate_opened = match (&state.relay_refusal, request.open_connect_gate) {
            (Some(reason), true) => Err(reason.clone()),
            (_, open) => Ok(open),
        };
        let cdkey_skipped = match (&state.cdkey_refusal, request.skip_cdkey_check) {
            (Some(reason), true) => Err(reason.clone()),
            (_, skip) => Ok(skip),
        };
        state.servers.insert(
            pid,
            MockServer {
                request: request.clone(),
                record: record.clone(),
                exit: None,
                typed: Vec::new(),
                players: PlayerTable::Slots(Vec::new()),
                sample: ProcessSample::default(),
                responding: Some(true),
                window: true,
                terminated: false,
                udp_ports: match std::fs::read_to_string(request.game_dir.join(START_SCRIPT_FILE)) {
                    Ok(script) if script.lines().any(|l| l == "domain local") => {
                        vec![hd2sm_core::host::LAN_PORT, hd2sm_core::host::LAN_PORT + 1]
                    }
                    _ => Vec::new(),
                },
                script_at_launch: std::fs::read_to_string(request.game_dir.join(START_SCRIPT_FILE))
                    .ok(),
                coop_lifted,
                cdkey_skipped,
                connect_gate_opened,
            },
        );
        Ok(MockProcess {
            record,
            state: self.state.clone(),
        })
    }

    fn adopt(&self, record: &ProcessRecord) -> Result<Option<MockProcess>, HostError> {
        let state = self.lock();
        let alive = state
            .servers
            .get(&record.pid)
            .is_some_and(|s| s.exit.is_none() && &s.record == record);
        Ok(alive.then(|| MockProcess {
            record: record.clone(),
            state: self.state.clone(),
        }))
    }
}

pub struct MockProcess {
    record: ProcessRecord,
    state: Arc<Mutex<State>>,
}

impl MockProcess {
    fn with<T>(&self, f: impl FnOnce(&mut MockServer) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let server = state
            .servers
            .get_mut(&self.record.pid)
            .expect("mock processes are never removed");
        f(server)
    }
}

impl DsProcess for MockProcess {
    type Console = MockConsole;

    fn record(&self) -> &ProcessRecord {
        &self.record
    }

    fn console(&mut self) -> Result<MockConsole, HostError> {
        self.with(|s| {
            if s.exit.is_some() {
                Err(HostError::Exited)
            } else if !s.window {
                Err(HostError::NoWindow)
            } else {
                Ok(())
            }
        })?;
        Ok(MockConsole {
            pid: self.record.pid,
            state: self.state.clone(),
        })
    }

    fn poll_exit(&mut self) -> Option<ExitInfo> {
        self.with(|s| s.exit)
    }

    fn players(&mut self) -> Result<PlayerTable, HostError> {
        self.with(|s| match s.exit {
            Some(_) => Err(HostError::Exited),
            None => Ok(s.players.clone()),
        })
    }

    fn sample(&mut self) -> Result<ProcessSample, HostError> {
        self.with(|s| match s.exit {
            Some(_) => Err(HostError::Exited),
            None => Ok(s.sample),
        })
    }

    fn window_responding(&mut self) -> Option<bool> {
        self.with(|s| if s.exit.is_some() { None } else { s.responding })
    }

    fn coop_limit_lifted(&mut self) -> Result<bool, String> {
        self.with(|s| s.coop_lifted.clone())
    }

    fn cdkey_check_skipped(&mut self) -> Result<bool, String> {
        self.with(|s| s.cdkey_skipped.clone())
    }

    fn connect_gate_opened(&mut self) -> Result<bool, String> {
        self.with(|s| s.connect_gate_opened.clone())
    }

    fn udp_ports(&mut self) -> Result<Vec<u16>, HostError> {
        self.with(|s| match s.exit {
            Some(_) => Err(HostError::Exited),
            None => Ok(s.udp_ports.clone()),
        })
    }

    fn terminate(&mut self) -> Result<(), HostError> {
        self.with(|s| {
            if s.exit.is_none() {
                s.exit = Some(ExitInfo { code: Some(1) });
                s.terminated = true;
            }
        });
        Ok(())
    }
}

pub struct MockConsole {
    pid: u32,
    state: Arc<Mutex<State>>,
}

impl ConsoleSink for MockConsole {
    fn type_line(&mut self, line: &ConsoleLine) -> Result<(), HostError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut handler = state.line_handler.take();
        let server = state
            .servers
            .get_mut(&self.pid)
            .expect("mock processes are never removed");
        let result = deliver(server, line.as_str(), handler.as_mut());
        state.line_handler = handler;
        result
    }
}

fn deliver(
    server: &mut MockServer,
    line: &str,
    handler: Option<&mut LineHandler>,
) -> Result<(), HostError> {
    if server.exit.is_some() {
        return Err(HostError::Exited);
    }
    server.typed.push(line.to_owned());
    if server.responding == Some(false) {
        // A hung window still accepts posted messages; nothing reads them.
        return Ok(());
    }
    if line == "quit" {
        server.exit = Some(ExitInfo { code: Some(0) });
    }
    if let Some(handler) = handler {
        handler(server, line);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hd2sm_core::console::ConsoleCmd;
    use hd2sm_core::host::SlotPlayer;
    use hd2sm_core::model::ExeKind;

    use super::*;

    fn request() -> LaunchRequest {
        LaunchRequest::with_start_script(PathBuf::from("game"), ExeKind::SabreSquadron, "Test")
    }

    #[test]
    fn launch_type_and_quit() {
        let host = MockHost::new();
        let mut process = host.launch(&request()).unwrap();
        let pid = process.record().pid;
        let mut console = process.console().unwrap();
        console.type_line(&ConsoleCmd::NextMap.to_line()).unwrap();
        assert_eq!(process.poll_exit(), None);
        console.type_line(&ConsoleCmd::Quit.to_line()).unwrap();
        assert_eq!(process.poll_exit(), Some(ExitInfo { code: Some(0) }));
        assert_eq!(host.server(pid).unwrap().typed, ["nextmap", "quit"]);
        assert!(console.type_line(&ConsoleCmd::NextMap.to_line()).is_err());
        assert!(host.running().is_empty());
    }

    #[test]
    fn scripted_changes_and_handlers() {
        let host = MockHost::new();
        host.on_line(|server, line| {
            if line == "kickplayer 0" {
                server.players = PlayerTable::Slots(Vec::new());
            }
        });
        let mut process = host.launch(&request()).unwrap();
        let pid = process.record().pid;
        let alpha = SlotPlayer {
            slot: 0,
            name: "Alpha".into(),
            ip: None,
            in_game: true,
        };
        host.update(pid, |s| s.players = PlayerTable::Slots(vec![alpha.clone()]));
        assert_eq!(process.players().unwrap(), PlayerTable::Slots(vec![alpha]));
        process
            .console()
            .unwrap()
            .type_line(&ConsoleCmd::KickSlot(0).to_line())
            .unwrap();
        assert_eq!(process.players().unwrap(), PlayerTable::Slots(Vec::new()));

        host.update(pid, |s| s.responding = Some(false));
        assert_eq!(process.window_responding(), Some(false));
        process.terminate().unwrap();
        assert_eq!(process.poll_exit(), Some(ExitInfo { code: Some(1) }));
        assert!(host.server(pid).unwrap().terminated);
        assert_eq!(process.players(), Err(HostError::Exited));
    }

    #[test]
    fn adoption_needs_a_matching_live_record() {
        let host = MockHost::new();
        let mut process = host.launch(&request()).unwrap();
        let record = process.record().clone();
        assert!(host.adopt(&record).unwrap().is_some());
        let mut wrong = record.clone();
        wrong.creation_time += 1;
        assert!(host.adopt(&wrong).unwrap().is_none());
        process.terminate().unwrap();
        assert!(host.adopt(&record).unwrap().is_none());
    }

    #[test]
    fn launch_failures_and_missing_windows() {
        let host = MockHost::new();
        host.fail_next_launch(HostError::NotFound("HD2DS_SabreSquadron.exe".into()));
        assert!(host.launch(&request()).is_err());
        let mut process = host.launch(&request()).unwrap();
        host.update(process.record().pid, |s| s.window = false);
        assert_eq!(process.console().err(), Some(HostError::NoWindow));
        assert_eq!(host.pids().len(), 1);
    }
}
