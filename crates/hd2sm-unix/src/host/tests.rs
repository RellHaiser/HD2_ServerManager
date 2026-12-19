//! `UnixHost` with stand-in servers: copies of `cat` (it types back what it is sent) and `sleep` (it runs
//! on with no input), put in a game folder under the server's name.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hd2sm_core::console::ConsoleCmd;
use hd2sm_core::model::ExeKind;

use super::*;

/// Held while a stand-in is copied and while one is started: a file being written as another test's
/// process starts would be open in that process for a moment, and could not be run ("text file busy").
static SPAWNING: Mutex<()> = Mutex::new(());

struct Game {
    dir: tempfile::TempDir,
}

impl Game {
    /// A game folder with `program` (found on `PATH`) in it as the server.
    fn with(program: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let found = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(program))
                    .find(|path| path.is_file())
            })
            .unwrap_or_else(|| panic!("no {program} on PATH"));
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::copy(
            found,
            dir.path().join(ExeKind::SabreSquadron.exe_file_name()),
        )
        .unwrap();
        Self { dir }
    }

    fn request(&self, args: &[&str]) -> LaunchRequest {
        LaunchRequest {
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            ..LaunchRequest::with_start_script(
                self.dir.path().to_path_buf(),
                ExeKind::SabreSquadron,
                "Test",
            )
        }
    }

    fn launch(&self, args: &[&str]) -> UnixProcess {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        UnixHost::new().launch(&self.request(args)).unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join(CONSOLE_LOG)).unwrap()
    }
}

fn wait_for_exit(process: &mut UnixProcess) -> ExitInfo {
    let start = Instant::now();
    loop {
        if let Some(exit) = process.poll_exit() {
            return exit;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "it did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_launched_server_takes_console_lines_and_its_exit_is_seen() {
    let game = Game::with("cat");
    let mut process = game.launch(&[]);
    let record = process.record().clone();
    assert!(record.pid > 0);
    assert_ne!(record.creation_time, 0);
    assert!(record.exe_path.is_absolute());
    assert!(same_path(
        &record.exe_path,
        &game.dir.path().join(ExeKind::SabreSquadron.exe_file_name())
    ));
    assert_eq!(process.poll_exit(), None);

    let mut console = process.console().unwrap();
    console.type_line(&ConsoleCmd::NextMap.to_line()).unwrap();
    console.type_line(&ConsoleCmd::Quit.to_line()).unwrap();
    // The input's end (hd2sm gone) ends `cat`; the port's server would run on.
    drop(console);
    process.input = None;
    assert_eq!(wait_for_exit(&mut process), ExitInfo { code: Some(0) });
    assert_eq!(game.log(), "nextmap\nquit\n");
    assert!(matches!(process.console(), Err(HostError::Exited)));
    assert!(matches!(process.sample(), Err(HostError::Exited)));
    assert!(process.terminate().is_ok(), "already ended");
}

#[test]
fn a_server_runs_on_without_hd2sm_and_is_taken_over() {
    let game = Game::with("sleep");
    let process = game.launch(&["30"]);
    let record = process.record().clone();
    // hd2sm ends: the process is left running, its input closed.
    drop(process);

    let host = UnixHost::new();
    let mut adopted = host.adopt(&record).unwrap().expect("taken over");
    assert_eq!(adopted.record(), &record);
    assert_eq!(adopted.poll_exit(), None);
    let sample = adopted.sample().unwrap();
    assert!(sample.working_set_bytes > 0, "{sample:?}");
    assert!(adopted.console().is_err(), "no input to type into");
    assert!(matches!(adopted.players(), Ok(PlayerTable::Unavailable(_))));
    assert!(adopted.coop_limit_lifted().is_err());
    assert!(adopted.cdkey_check_skipped().is_err());
    assert_eq!(adopted.window_responding(), None);

    // A record that is not this process is not taken over.
    let later = ProcessRecord {
        creation_time: record.creation_time + 1,
        ..record.clone()
    };
    assert!(host.adopt(&later).unwrap().is_none(), "another start time");
    let elsewhere = ProcessRecord {
        exe_path: game.dir.path().join("elsewhere").join("HD2DS_Port"),
        ..record.clone()
    };
    assert!(host.adopt(&elsewhere).unwrap().is_none(), "another exe");

    adopted.terminate().unwrap();
    assert_eq!(wait_for_exit(&mut adopted), ExitInfo { code: None });
    assert!(host.adopt(&record).unwrap().is_none(), "gone");
}

#[test]
fn terminate_ends_a_launched_server() {
    let game = Game::with("sleep");
    let mut process = game.launch(&["30"]);
    let sample = process.sample().unwrap();
    assert!(sample.working_set_bytes > 0, "{sample:?}");
    process.terminate().unwrap();
    assert_eq!(wait_for_exit(&mut process), ExitInfo { code: None });
}

#[test]
fn a_missing_server_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let request =
        LaunchRequest::with_start_script(dir.path().to_path_buf(), ExeKind::SabreSquadron, "Test");
    assert!(matches!(
        UnixHost::new().launch(&request),
        Err(HostError::NotFound(_))
    ));
}

#[test]
fn names_cut_by_the_system_still_match() {
    let exe = Path::new("/srv/game/HD2DS_Port");
    assert!(name_matches("HD2DS_Port", exe));
    assert!(!name_matches("HD2DS", exe));
    assert!(!name_matches("", exe));
    let long = Path::new("/srv/game/a_very_long_server_name");
    assert!(name_matches("a_very_long_ser", long), "Linux keeps 15");
    assert!(!name_matches("a_very_long_sex", long));
}
