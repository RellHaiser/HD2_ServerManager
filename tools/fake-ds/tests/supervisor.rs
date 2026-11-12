//! The whole stack without mocks: supervisor → Windows host layer → fake-ds, with the real UDP status
//! query. A second window handle plays a joining player.

#![cfg(windows)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::Game;
use hd2sm_core::bans::{BanDraft, BanLength, BanScope, BanSource, Combine, IpRange};
use hd2sm_core::host::{DsHost, DsProcess, ProcessRecord};
use hd2sm_core::model::{Actor, BanId, DesiredState, ExeKind, ServerId};
use hd2sm_supervisor::{
    Announcements, Command, Event, EventKind, ServerSpec, ServerState, Supervisor, SystemClock,
    UdpProbe, WatchPolicy,
};
use hd2sm_win::{ExeProfiles, WinHost};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::broadcast;

const SERVER: ServerId = ServerId(1);

/// Collects events as they arrive; on drop, ends every fake-ds this test started.
struct Watch {
    events: broadcast::Receiver<Event>,
    seen: Vec<EventKind>,
}

impl Watch {
    fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.seen.push(event.kind);
        }
    }

    fn records(&self) -> Vec<ProcessRecord> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                EventKind::ProcessStarted { record } => Some(record.clone()),
                _ => None,
            })
            .collect()
    }

    async fn until<T>(&mut self, what: &str, mut probe: impl FnMut(&Self) -> Option<T>) -> T {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervises_fake_ds_end_to_end() {
    let game = Game::new();
    let mut supervisor = Supervisor::new(
        Arc::new(WinHost::new(game.profiles())),
        Arc::new(SystemClock),
        TimeZone::UTC,
    );
    let mut watch = Watch {
        events: supervisor.events(),
        seen: Vec::new(),
    };
    let policy = WatchPolicy {
        backoff_initial: Duration::from_secs(1),
        start_timeout: Duration::from_secs(15),
        ..WatchPolicy::default()
    };
    let spec = ServerSpec {
        id: SERVER,
        name: "E2E".into(),
        port: game.port,
        exe: ExeKind::SabreSquadron,
        game_dir: game.dir.path().to_path_buf(),
        profile: game.profile(),
        desired: DesiredState::Running,
        policy,
        announcements: Announcements::default(),
        schedules: Vec::new(),
        appeal_hint: Some("Appeal: example.org".into()),
        whitelist: Vec::new(),
    };
    supervisor.add(spec, UdpProbe::default(), None).unwrap();
    let snapshots = supervisor.server(SERVER).unwrap().watch();
    let snapshot = || snapshots.borrow().clone();

    let running = watch
        .until("the server to run", |_| {
            let s = snapshot();
            (s.state == ServerState::Running).then_some(s)
        })
        .await;
    assert_eq!(running.status.unwrap().hostname, "Fake server");
    let first = watch.until("the start record", |w| w.records().pop()).await;

    // A player connects and is still loading (typed through a second handle on the same window).
    let host = WinHost::new(ExeProfiles::builtin());
    let mut side = host.adopt(&first).unwrap().expect("same process");
    let mut console = side.console().unwrap();
    console
        .type_raw("fake_connect Griefer 198.51.100.9")
        .unwrap();
    watch
        .until("the loading player in the table", |_| {
            let slots = snapshot().slots?;
            slots
                .iter()
                .any(|p| p.name == "Griefer" && !p.in_game)
                .then_some(())
        })
        .await;

    // An IP ban waits while they load (a kick then does nothing and crashed the client in the live check),
    // then kicks them by slot once they are in the game, with the reason shown first.
    let ban = BanDraft {
        scope: BanScope::Global,
        name: None,
        ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
        combine: Combine::Any,
        reason: "Griefing".into(),
        length: BanLength::Permanent,
        source: BanSource::Manual,
    }
    .into_ban(BanId(9), Actor::System, Timestamp::now())
    .unwrap();
    supervisor.set_bans(vec![ban]);
    watch
        .until("the deferral", |w| {
            w.seen
                .iter()
                .any(|e| matches!(e, EventKind::KickDeferred { name, .. } if name == "Griefer"))
                .then_some(())
        })
        .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let log = game.log();
    assert!(!log.contains("kickplayer"), "kicked while loading: {log}");
    assert!(!log.contains("banned"), "messaged while loading: {log}");
    console.type_raw("fake_spawn Griefer").unwrap();
    watch
        .until("the kick", |w| {
            let kicked = w
                .seen
                .iter()
                .any(|e| matches!(e, EventKind::PlayerKicked { name, .. } if name == "Griefer"));
            let gone = snapshot().slots.is_some_and(|s| s.is_empty());
            (kicked && gone && game.log().contains("LINE: kickplayer 0")).then_some(())
        })
        .await;
    let log = game.log();
    assert!(log.contains("ADMIN: Griefer banned: Griefing"), "{log}");
    assert!(log.contains("ADMIN: Appeal: example.org"), "{log}");

    // A crash is restarted by the watchdog.
    console.type_raw("fake_crash").unwrap();
    let second = watch
        .until("the restarted server", |w| {
            let s = snapshot();
            let records = w.records();
            (records.len() == 2 && s.state == ServerState::Running).then(|| records[1].clone())
        })
        .await;
    assert_ne!(second.pid, first.pid);
    assert!(watch.seen.contains(&EventKind::ProcessExited {
        code: Some(3),
        expected: false
    }));

    // Stop is graceful: quit, exit code 0.
    supervisor.send(SERVER, Command::Stop).unwrap();
    watch
        .until("the server to stop", |_| {
            (snapshot().state == ServerState::Stopped).then_some(())
        })
        .await;
    assert!(watch.seen.contains(&EventKind::ProcessExited {
        code: Some(0),
        expected: true
    }));
    assert!(game.log().ends_with("LINE: quit\n"), "{}", game.log());
    supervisor.detach_all().await;
}
