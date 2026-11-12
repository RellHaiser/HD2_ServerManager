//! Live check of the DirectPlay helper fix (`win::directplay`), against the real server. Ignored unless
//! asked for, and only runs with `HD2SM_LIVE_GAME_DIR` set to a game folder of hd2sm's own (an instance
//! or a scratch copy, never an install in use):
//!
//! ```text
//! set HD2SM_LIVE_GAME_DIR=H:\hd2sm_instances_check\live\game
//! cargo test -p hd2sm-win --test live_directplay -- --ignored --nocapture
//! ```
//!
//! It starts the server there in LAN mode (`domain local`, which no master server lists), lets it host,
//! types `quit`, and renames the folder at once: before the fix, DirectPlay's helper kept the folder as
//! its working directory and the rename failed for about 20 s, or for as long as any server ran.
#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use hd2sm_core::console::ConsoleCmd;
use hd2sm_core::host::{ConsoleSink, DsHost, DsProcess, LaunchRequest};
use hd2sm_core::model::ExeKind;
use hd2sm_core::script::START_SCRIPT_FILE;
use hd2sm_win::{ExeProfiles, WinHost};

#[test]
#[ignore = "starts the real server; needs HD2SM_LIVE_GAME_DIR"]
fn a_stopped_servers_folder_can_be_renamed_at_once() {
    let Some(dir) = std::env::var_os("HD2SM_LIVE_GAME_DIR").map(PathBuf::from) else {
        eprintln!("HD2SM_LIVE_GAME_DIR is not set; nothing to do");
        return;
    };
    let script = dir.join(START_SCRIPT_FILE);
    std::fs::write(
        &script,
        "sessionname \"hd2sm live check\"\r\nstyle objectives\r\nmapname Alps3\r\nmaxclients 2\r\n\
         port 11101\r\ndomain local\r\ndedicated 1\r\nserver\r\n",
    )
    .unwrap();
    let host = WinHost::new(ExeProfiles::builtin());
    let request =
        LaunchRequest::with_start_script(dir.clone(), ExeKind::SabreSquadron, "live check");
    let mut process = host.launch(&request).unwrap();
    std::thread::sleep(Duration::from_secs(8));
    assert!(process.poll_exit().is_none(), "the server is still running");
    let mut console = process.console().unwrap();
    console.type_line(&ConsoleCmd::Quit.to_line()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while process.poll_exit().is_none() {
        assert!(Instant::now() < deadline, "the server did not quit");
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_file(&script);

    let moved = dir.with_extension("moved");
    let renamed = std::fs::rename(&dir, &moved);
    if renamed.is_ok() {
        std::fs::rename(&moved, &dir).unwrap();
    }
    renamed.expect("the folder can be renamed right after the server quits");
}
