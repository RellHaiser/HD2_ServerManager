//! Test double of the HD2 dedicated server (`docs/02-plan.md` §3.1, §16).
//!
//! Behaves like the real server where hd2sm touches it:
//!
//! - started as `HD2DS_SabreSquadron.exe -cmd -exec <file>` in the game folder, runs the start script;
//! - owns a hidden top-level window titled "... Console" that takes typed lines (`WM_CHAR` + Enter);
//! - after `server`, answers status queries on the game port + 3;
//! - keeps its player records like the real server (spike S4 and the live check): 196-byte records (id
//!   at +0, IP at +4, name at +8, in-game flag at +0x3C) in a growable array whose first and
//!   past-the-last pointers live in its image, both 0 until it hosts and then equal until the first
//!   player joins, freed records reused, at most 32; read with `ReadProcessMemory`; `fake-ds --layout`
//!   prints where, as an exe-profile layout;
//! - understands `sessionname`, `style`, `port`, `mapname`, `maxclients`, `server`, `nextmap`,
//!   `kickplayer` (slot or exact name), `asay`, `quit`.
//!
//! Extra commands for tests: `fake_join <name> <ip>` (straight into the game), `fake_connect <name> <ip>`
//! (still loading: kicks are ignored, as on the real server, until `fake_spawn <name>`), `fake_leave
//! <name>`, `fake_crash` (exit code 3), `fake_hang` (stops answering queries and window messages), and for
//! management connections `fake_chat <name> <text>` and `fake_round_end` (their events). Every line goes
//! to `fake-ds.log` in the working directory.
//!
//! With `-rpc <ip>:<port> -rpctokenfile <file>` it also is a server that can be managed: it speaks the
//! management protocol (`docs/10-management-protocol.md`) there, acting on the same fake server.

#[cfg(windows)]
mod fake;
#[cfg(windows)]
mod rpc;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    fake::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("fake-ds only runs on Windows");
    std::process::ExitCode::from(2)
}
