//! Domain model and game rules for hd2sm.
//!
//! Pure logic: no I/O, no `unsafe`, builds and tests on every OS. Every other crate builds on the types
//! defined here. Section numbers refer to `docs/02-plan.md`.
//!
//! - [`model`] — ids, actors, game ports, styles, codecs, the [`model::Profile`] (§4.1).
//! - [`text`] — Windows-1252 decoding, which characters can be typed into the console.
//! - [`console`] — keyword table, the server's token reader, [`console::ConsoleCmd`], validated console
//!   values, `asay` lines and vetting of admin console lines (§5.2).
//! - [`rules`] — the game's clamps and [`rules::check_profile`] (§4.1).
//! - [`script`] — the start script for `-cmd -exec` (§5.1).
//! - [`diff`] — hot-apply vs restart-required profile changes (§6.2).
//! - [`doctor`] — `doctor` check results and the hosts-file check (§14).
//! - [`maplist`] — `mpmaplist.txt` reader for the per-instance map catalogue (§8.2).
//! - [`maplist_check`] — checking an edited `mpmaplist.txt` by the game's own reading rules (§8.5).
//! - [`metrics`] — metric points, recent history and minute / quarter-hour rollups (§5.5).
//! - [`bans`] — global and per-server bans by name and/or IP with expiry, the matcher, kick messages,
//!   legacy ban list entries (§7).
//! - [`access`] — the whitelist and clan mode, what enforces them besides bans (§6.4, §7).
//! - [`instance`] — base installs, file manifests and drift (§8).
//! - [`legacy`] — reading ServerManager and spectre configurations and planning their import (§14).
//! - [`rbac`] — permissions, built-in roles, scoped assignments, visibility, granting rules (§9).
//! - [`schedule`] — restart schedules, the restart countdown, maintenance windows (§6.3).
//! - [`host`] — the [`host::DsHost`] / [`host::DsProcess`] traits that `hd2sm-win` implements, so the
//!   supervisor never depends on Win32 directly (§3.1).
//! - [`management`] — the wire types of the management protocol a rewritten server speaks
//!   (`docs/10-management-protocol.md`).
//! - [`config`] — [`config::ServerSpec`], watch policy and announcements: what the store saves and the
//!   supervisor runs (§6).
//! - [`secrets`] — the [`secrets::Sealer`] trait for passwords at rest (§4.2).
//! - [`setup`] — what `hd2sm setup` changes on the host and how it checks it: DirectPlay, its IPv4
//!   setting, the GameSpy hosts entries, firewall rules, folder permissions (§14). The host is a trait
//!   that `hd2sm-win` implements.
//!
//! Written from the behaviour documented in `docs/01-reference-analysis.md`; no code is copied from the
//! reference projects (§3.3).

#![forbid(unsafe_code)]

pub mod access;
pub mod bans;
pub mod branding;
pub mod config;
pub mod console;
pub mod diff;
pub mod doctor;
pub mod host;
pub mod instance;
pub mod legacy;
pub mod management;
pub mod maplist;
pub mod maplist_check;
pub mod metrics;
pub mod model;
pub mod mods;
pub mod placeholders;
pub mod public;
pub mod rbac;
pub mod retention;
pub mod rotation;
pub mod rules;
pub mod schedule;
pub mod script;
pub mod secrets;
pub mod setup;
pub mod text;
