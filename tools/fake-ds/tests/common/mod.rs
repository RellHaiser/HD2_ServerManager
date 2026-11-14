//! Shared by the fake-ds integration tests: a game folder holding fake-ds under the real exe name.

#![allow(dead_code)]

use std::net::Ipv4Addr;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::host::{DsHost, DsProcess, LaunchRequest, PlayerTable, ProcessRecord, SlotPlayer};
use hd2sm_core::model::{ExeKind, GamePort, Profile, Style};
use hd2sm_core::script::{START_SCRIPT_FILE, build_start_script};
use hd2sm_query::{QueryClient, ServerStatus, local_query_addr};
use hd2sm_supervisor::{Event, EventKind};
use hd2sm_win::exe_profile::sha256_file;
use hd2sm_win::{ExeProfile, ExeProfiles, PlayerLayout, WinHost, WinProcess};
use tokio::sync::broadcast;

pub const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Game {
    pub dir: tempfile::TempDir,
    pub port: GamePort,
}

impl Game {
    /// fake-ds copied in as `HD2DS_SabreSquadron.exe`, with a start script for a free port.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(
            env!("CARGO_BIN_EXE_fake-ds"),
            dir.path().join(ExeKind::SabreSquadron.exe_file_name()),
        )
        .unwrap();
        let game = Self {
            dir,
            port: free_game_port(),
        };
        let script = build_start_script(game.port, &game.profile()).unwrap();
        std::fs::write(
            game.dir.path().join(START_SCRIPT_FILE),
            script.file_contents(),
        )
        .unwrap();
        game
    }

    pub fn profile(&self) -> Profile {
        Profile::new(
            "Test",
            SessionName::new("Fake server").unwrap(),
            Style::Objectives,
            vec![
                MapName::new("Alps3").unwrap(),
                MapName::new("Africa1").unwrap(),
            ],
        )
    }

    pub fn exe(&self) -> PathBuf {
        self.dir.path().join(ExeKind::SabreSquadron.exe_file_name())
    }

    pub fn request(&self) -> LaunchRequest {
        LaunchRequest::with_start_script(
            self.dir.path().to_path_buf(),
            ExeKind::SabreSquadron,
            "Test 1",
        )
    }

    /// An exe profile for this copy of fake-ds, as spike S4 will write one for the real server.
    pub fn profiles(&self) -> ExeProfiles {
        let output = Command::new(self.exe()).arg("--layout").output().unwrap();
        let layout: PlayerLayout = serde_json::from_slice(&output.stdout).unwrap();
        ExeProfiles {
            profiles: vec![ExeProfile {
                name: "fake-ds".into(),
                kind: ExeKind::SabreSquadron,
                sha256: sha256_file(&self.exe()).unwrap(),
                players: Some(layout),
                writes: Vec::new(),
                coop_patch: Vec::new(),
                cdkey_patch: Vec::new(),
                relay_patch: Vec::new(),
            }],
        }
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("fake-ds.log")).unwrap_or_default()
    }

    /// A status query from a throwaway runtime (for synchronous tests).
    pub fn query(&self) -> Option<ServerStatus> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut client = QueryClient::bind_local(Duration::from_millis(300))
                .await
                .ok()?;
            client
                .query(local_query_addr(self.port))
                .await
                .ok()
                .map(|r| r.status)
        })
    }
}

fn free_game_port() -> GamePort {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    GamePort::new(socket.local_addr().unwrap().port() - GamePort::QUERY_OFFSET).unwrap()
}

pub fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Kills the process if a test fails half-way.
pub struct Running(pub WinProcess);

impl Deref for Running {
    type Target = WinProcess;
    fn deref(&self) -> &WinProcess {
        &self.0
    }
}

impl DerefMut for Running {
    fn deref_mut(&mut self) -> &mut WinProcess {
        &mut self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.poll_exit().is_none() {
            let _ = self.0.terminate();
        }
    }
}

pub fn slots(table: PlayerTable) -> Vec<SlotPlayer> {
    match table {
        PlayerTable::Slots(slots) => slots,
        PlayerTable::Unavailable(reason) => panic!("player table unavailable: {reason}"),
    }
}

/// Collects events as they arrive; on drop, ends every fake-ds this test started.
pub struct Watch {
    events: broadcast::Receiver<Event>,
    pub seen: Vec<EventKind>,
}

impl Watch {
    pub fn new(events: broadcast::Receiver<Event>) -> Self {
        Self {
            events,
            seen: Vec::new(),
        }
    }

    pub fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.seen.push(event.kind);
        }
    }

    pub fn records(&self) -> Vec<ProcessRecord> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                EventKind::ProcessStarted { record } => Some(record.clone()),
                _ => None,
            })
            .collect()
    }

    pub async fn until<T>(&mut self, what: &str, mut probe: impl FnMut(&Self) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            self.drain();
            if let Some(value) = probe(self) {
                return value;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.drain();
        let host = WinHost::new(ExeProfiles::builtin());
        for record in self.records() {
            if let Ok(Some(mut process)) = host.adopt(&record) {
                let _ = process.terminate();
            }
        }
    }
}
