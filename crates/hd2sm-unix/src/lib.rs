//! hd2sm's host layer off Windows: Linux, FreeBSD and macOS (`docs/09-server-backends.md`). No `unsafe`:
//! the standard library, `sysinfo` and `rustix` do the system calls.
//!
//! - `UnixHost` / `UnixProcess` / `UnixConsole` (Unix only) — [`hd2sm_core::host::DsHost`] for the port's
//!   dedicated server (`HD2DS_Port`), which hd2sm manages over the management protocol: started in the
//!   game folder in a process group of its own (so a Ctrl+C or a service stop that ends hd2sm leaves it
//!   running), its standard input a pipe that takes console lines, its standard output and error the
//!   game folder's [`CONSOLE_LOG`]; adopted by pid, start time and executable; sampled and ended through
//!   `sysinfo` and the standard library. There is no console window and no player table in memory: those
//!   are the official Windows server's.
//! - [`KeyFileSealer`] — seals stored passwords and TOTP secrets where there is no DPAPI: ChaCha20-Poly1305
//!   with a key in a file of its own in hd2sm's data folder, readable by hd2sm's account alone. Portable
//!   (its tests run everywhere); `hd2sm` uses it off Windows.
//! - [`access`] (Unix only) — whether hd2sm's account can reach its files, for `hd2sm setup` and
//!   `hd2sm doctor`, and the user id hd2sm runs with (`rustix`).

#![deny(unsafe_code)]

#[cfg(unix)]
pub mod access;
#[cfg(unix)]
mod host;
mod sealer;

#[cfg(unix)]
pub use host::{UnixConsole, UnixHost, UnixProcess};
pub use sealer::{KEY_FILE, KeyFileSealer};

/// The file the port's server writes its console to, in its game folder (`UnixHost`). Made anew at each
/// launch.
pub const CONSOLE_LOG: &str = "hd2sm_console.log";

/// The named pipe the port's server reads its console from, in its game folder (`UnixHost`, Unix only).
/// Made anew at each launch, for hd2sm's account alone.
pub const CONSOLE_FIFO: &str = "hd2sm_console.fifo";
