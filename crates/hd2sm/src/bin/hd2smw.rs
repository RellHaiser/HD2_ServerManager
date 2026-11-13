//! `hd2smw.exe`: runs `hd2sm.exe` (next to it) with the same arguments and no console window, for the
//! Scheduled Task that `hd2sm autostart install` makes (`docs/02-plan.md` §14, step 6i). When hd2sm exits
//! with an error (or cannot be started) it is started again after a pause: 10 s, doubling up to 5 minutes,
//! and 10 s again after a run of 10 minutes or more. A clean exit (`hd2sm stop`) ends the launcher, so the
//! task ends with it.
//!
//! The game servers hd2sm starts open their own windows; only hd2sm's console is hidden.

#![cfg_attr(windows, windows_subsystem = "windows")]
#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FIRST_PAUSE: Duration = Duration::from_secs(10);
const LONGEST_PAUSE: Duration = Duration::from_secs(300);
/// A run this long counts as having worked: the next pause starts from the first again.
const STEADY: Duration = Duration::from_secs(600);

/// The pause before the next start, after a run that lasted `ran`.
fn next_pause(previous: Option<Duration>, ran: Duration) -> Duration {
    match previous {
        Some(previous) if ran < STEADY => (previous * 2).min(LONGEST_PAUSE),
        _ => FIRST_PAUSE,
    }
}

fn main() {
    let Ok(launcher) = std::env::current_exe() else {
        std::process::exit(2);
    };
    let hd2sm = launcher.with_file_name("hd2sm.exe");
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut pause = None;
    loop {
        let started = Instant::now();
        let mut command = Command::new(&hd2sm);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            /// `CREATE_NO_WINDOW`: a console without a window.
            const NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(NO_WINDOW);
        }
        if let Ok(status) = command.status()
            && status.success()
        {
            return;
        }
        let next = next_pause(pause, started.elapsed());
        pause = Some(next);
        std::thread::sleep(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_between_starts() {
        let quick = Duration::from_secs(1);
        let mut pause = None;
        let mut seen = Vec::new();
        for _ in 0..7 {
            let next = next_pause(pause, quick);
            seen.push(next.as_secs());
            pause = Some(next);
        }
        assert_eq!(seen, [10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(next_pause(pause, STEADY).as_secs(), 10, "after a long run");
    }
}
