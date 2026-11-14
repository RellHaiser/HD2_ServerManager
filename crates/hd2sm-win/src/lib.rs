//! Windows host layer (`docs/02-plan.md` §5): the only crate allowed to use `unsafe`, confined to the
//! `win` module, where every block carries a `// SAFETY:` comment (enforced by
//! `clippy::undocumented_unsafe_blocks`).
//!
//! - [`exe_profile`] — recognising server builds by SHA-256 and where their player table is (portable).
//! - [`files`] — listing and hashing a game folder, the read-only protection of base installs (portable).
//! - [`mock`] — an in-memory host for supervisor tests on any OS.
//! - `WinHost` / `WinProcess` / `WinConsole` (Windows only) — the real implementation of
//!   [`hd2sm_core::host::DsHost`]: start with `-cmd -exec`, adopt by pid + creation time + image path,
//!   find and retitle the console window, type with posted `WM_CHAR`, read the player table with
//!   `ReadProcessMemory` relative to the exe's load address, sample CPU/memory/handles/threads/I/O,
//!   check the window answers, terminate. Before a launch it starts DirectPlay's helper `dpnsvr.exe` from
//!   its own folder, so the helper does not hold a server's game folder open (`win::directplay`).
//! - `DpapiSealer` (Windows only) — seals stored passwords with DPAPI, machine scope.
//!
//! - [`host_metrics`] — host CPU, memory, disk and network samples (`sysinfo`, portable).
//! - [`probes`] — read-only looks at the host for `doctor`: session, registry values, DirectPlay, hosts.
//! - [`instances`] — building a server's instance folder from a base install with hard links (§8.2), and
//!   deleting links without unprotecting the base (Windows part in `win::links`).
//! - [`packages`] — mod packages: unpacking a zip or copying a folder with every entry checked, writing a
//!   zip for players (portable).
//! - [`autostart`] — the Scheduled Task that starts `hd2sm run` at logon through `hd2smw.exe`: its XML
//!   (portable) and registering, removing, starting and reading it (§14).
//! - [`setup`] — `WinSetupHost`, what [`hd2sm_core::setup`] reads and changes on the host: DirectPlay
//!   (DISM), the registry, the `hosts` file, firewall rules (read from the registry, made with the
//!   NetSecurity cmdlets), accounts and folder permissions (§14).

#![deny(unsafe_code)]

pub mod autostart;
pub mod exe_profile;
pub mod files;
pub mod host_metrics;
pub mod instances;
pub mod mock;
pub mod packages;
pub mod probes;
pub mod setup;
mod shell;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

pub use exe_profile::{ExeProfile, ExeProfiles, PlayerLayout};
#[cfg(windows)]
pub use win::{DpapiSealer, WinConsole, WinHost, WinProcess};
