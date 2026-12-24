<div align="center">

<img src="https://raw.githubusercontent.com/RellHaiser/OpenHD2_game/main/docs/images/logo.png" alt="OpenHD2" width="160">

# hd2sm

**A server manager for *Hidden & Dangerous 2: Sabre Squadron***

Keeps dedicated servers running, with instances and mods, bans, a secure admin website and a public site for players.<br>
Runs the original servers and those of [OpenHD2](https://github.com/RellHaiser/OpenHD2_game).

[![CI](https://img.shields.io/github/actions/workflow/status/RellHaiser/OpenHD2_ServerManager/ci.yml?branch=main-cdkey&style=flat-square&logo=githubactions&logoColor=white&label=build%20and%20tests)](https://github.com/RellHaiser/OpenHD2_ServerManager/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/RellHaiser/OpenHD2_ServerManager?style=flat-square)](https://github.com/RellHaiser/OpenHD2_ServerManager/releases/latest)
[![Last commit](https://img.shields.io/github/last-commit/RellHaiser/OpenHD2_ServerManager/main-cdkey?style=flat-square)](https://github.com/RellHaiser/OpenHD2_ServerManager/commits/main-cdkey)
[![Issues](https://img.shields.io/github/issues/RellHaiser/OpenHD2_ServerManager?style=flat-square)](https://github.com/RellHaiser/OpenHD2_ServerManager/issues)
[![Pull requests](https://img.shields.io/github/issues-pr/RellHaiser/OpenHD2_ServerManager?style=flat-square)](https://github.com/RellHaiser/OpenHD2_ServerManager/pulls)

![Windows](https://img.shields.io/badge/Windows-x64-0078D6?style=flat-square)
![Linux](https://img.shields.io/badge/Linux-x64%20%7C%20arm64-FCC624?style=flat-square&logo=linux&logoColor=black)
![FreeBSD](https://img.shields.io/badge/FreeBSD-x64-AB2B28?style=flat-square&logo=freebsd&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-1.100%2B-B7410E?style=flat-square&logo=rust&logoColor=white)
[![Licence](https://img.shields.io/badge/licence-MIT%20or%20Apache--2.0-3DA639?style=flat-square)](#license)
[![OpenHD2](https://img.shields.io/badge/runs-OpenHD2-4B5320?style=flat-square&logo=github&logoColor=white)](https://github.com/RellHaiser/OpenHD2_game)
![Needs the original game](https://img.shields.io/badge/needs-the%20original%20game-8B0000?style=flat-square)

[Highlights](#highlights) · [Getting it](#getting-it) · [Status](#status) · [Documents](#documents) · [Development](#development) · [License](#license)

</div>

---

> [!IMPORTANT]
> hd2sm has no game files in it. You need your own copy of *Hidden & Dangerous 2: Sabre Squadron* and a dedicated server
> for it: the original one on Windows, or OpenHD2's on Windows, Linux and FreeBSD.

## About

hd2sm runs and watches **Hidden & Dangerous 2 dedicated servers** on Windows, Linux and FreeBSD, with a secure admin
website and an optional public site for players. It replaces the older ServerManager (Pascal) and spectre (Rust)
tools; it is a new implementation, written in Rust.

## Highlights

- **Keeps servers up.** It starts each server with its settings and confirms it hosts. A watchdog restarts
  it after a crash, a hang, runaway CPU or a hung window, with backoff and a crash-loop limit. Restarts can
  be scheduled with a countdown, wait until nobody is playing, or hold off during maintenance windows.
- **Instances and mods.** Each server runs from its own game folder, built from a clean copy of the game
  with hard links, so it takes almost no disk space. Mods go on top, in order. A modded server and a
  vanilla one never share files.
- **Players and bans.** It records who played: names, addresses (visible only to admins who may see them),
  slots and times. Bans are global or per server, by name, address or range, timed or permanent, and
  enforced as players join. There is also a whitelist and a clan mode.
- **Admin site.**
  - Security: HTTPS, two-step sign-in, roles scoped to the installation, all servers or one server, and
    an audit log.
  - Per server: live status and charts, players, kicks, chat, a vetted console, profiles with a map
    rotation editor, announcements, a welcome message and schedules.
- **Public site.** Server overview, player lists, rotation and mod downloads, with your own logo, colours,
  tagline and footer links, and a banner and accent colour per server. Visitors can restart a hung
  server or load the next map on an empty one, where the admins allow it. It shows no player addresses.
- **Operations.**
  - Daily backups and restore.
  - Host setup: DirectPlay, the firewall, the GameSpy hosts entries, folder permissions.
  - Start at logon, retention settings and "forget a player".
  - A Prometheus endpoint, and `doctor` to check everything.

## Getting it

Download the archive for your system from the repository's [Releases](../../releases) page and follow
the [operator guide](docs/07-operator-guide.md) (also in the archive as `OPERATOR-GUIDE.md`). Each release
has 64-bit Windows (`windows-x64`, a zip), Linux (`linux-x64`, `linux-arm64`) and FreeBSD (`freebsd-x64`)
archives. On Linux and FreeBSD hd2sm runs [OpenHD2](https://github.com/RellHaiser/OpenHD2_game)'s dedicated
server, as a system service (see the operator guide). In short, on Windows:

```bash
hd2sm setup
```

```bash
hd2sm run
```

`hd2sm setup --apply`, from an elevated prompt, prepares Windows. The first `hd2sm run` prints a one-time
link to create the first admin. Requirements: Windows 10 1809 or later (or Server 2019), the Sabre
Squadron dedicated server, and an account that stays signed in, because the game servers cannot run as a
Windows service.

The programs are not code-signed yet, so Windows SmartScreen warns on first start; check the SHA-256 in
the release notes.

## Status

Version 0.4: all six phases are built, and the acceptance run from the release zip has passed. The
[plan](docs/02-plan.md) records each step and what was tried.
- **Tried on a real server with a game client:** the core (running and watching servers, the console,
  bans, instances and mods, the public site's buttons, the welcome message, restart when empty).
- **Tried from the release zip with a stand-in server:** upgrades with takeover, servers created and
  deleted on the admin site, restart all, maintenance, backups and restore, `hd2sm setup --apply`, and the
  start-at-logon task.
- **Tried from the internet:** both sites on Windows Server 2022 behind Caddy, in the outside tests below.
- **Not tried yet:** the task starting at a real sign-in. The
  [operator guide's last section](docs/07-operator-guide.md#16-what-has-been-tried-on-a-real-server) has
  the details.

A [security review](docs/08-security-review.md) was done before the first release. The largest open
item: the game servers run under hd2sm's own account.

On 2026-12-23 version 0.4.0 was also tested from outside, with a ZAP scan and a short automated pentest by
Abacus.AI. The real problems they found were all low risk: two in hd2sm, fixed in the versions after 0.4.0,
and two in the proxy's settings, now covered in the operator guide. The
[results](docs/08-security-review.md#outside-tests-2026-12-23) also list what was not tested. Keep the admin
site off the open internet until it has had a full outside review.

## Documents

| File | What it covers |
|---|---|
| [docs/07-operator-guide.md](docs/07-operator-guide.md) | Installing and running hd2sm: requirements, setup, the first admin, certificates and proxies, base installs, servers and mods, the public site, autostart, backups, upgrades, privacy, Prometheus, troubleshooting |
| [docs/08-security-review.md](docs/08-security-review.md) | The security review and the outside tests: what was checked, fixed and left open, and why |
| [docs/02-plan.md](docs/02-plan.md) | The design: architecture and crates, data model, server integration, supervisor, bans, instances and mods, roles, admin UI, public site, security, HTTP surface, operations, testing, the roadmap with every step as built, risks, open questions |
| [docs/01-reference-analysis.md](docs/01-reference-analysis.md) | How ServerManager and spectre work, console facts from the HD2 source port, the feature parity matrix |
| [docs/03-spike-s4-player-table.md](docs/03-spike-s4-player-table.md) | Where the server keeps its player records, per build, and what `listplayers` and `kickplayer` do with them |
| [docs/04-live-check.md](docs/04-live-check.md) | The sessions on the real server with a game client |
| [docs/05-spikes.md](docs/05-spikes.md) | The verification spikes: session 0, files and registry, hard-linked instances, ports, console limits, query replies, hangs |
| [docs/06-legacy-formats.md](docs/06-legacy-formats.md) | ServerManager's `config.txt` and spectre's `hd2_server_config.json`, as the importers read them |

## Development

| Path | Contents |
|---|---|
| `crates/hd2sm-core` | domain model, game rules, console and script builders, bans, roles, schedules, setup plan (pure logic) |
| `crates/hd2sm-query` | UDP status query client and parser |
| `crates/hd2sm-win` | Windows host layer (the only crate allowed `unsafe`, in its `win` module), with a mock for other systems |
| `crates/hd2sm-store` | SQLite storage |
| `crates/hd2sm-supervisor` | one actor per server: watchdog, schedules, enforcement, announcements |
| `crates/hd2sm-web` | admin site and API, public site, listeners, Prometheus |
| `crates/hd2sm` | the `hd2sm` and `hd2smw` programs |
| `tools/fake-ds` | a stand-in for the dedicated server, for tests |
| `tools/release/package.py` | builds the release zip (run by `.github/workflows/release.yml` on a `v*` tag) |
| `tools/spikes` | Python helpers from the verification spikes and live checks |

```bash
cargo build
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo deny check
```

CI (`.github/workflows/ci.yml`) runs these on Windows, Linux (x86-64 and ARM64) and FreeBSD; `cargo
deny` needs `cargo install cargo-deny` locally. `.github/workflows/package.yml` builds every release
archive (run it from the Actions tab for any branch), and `release.yml` publishes them for a `v*` tag. To
build this computer's archive yourself (`--platform` is `windows-x64`, `linux-x64`, `linux-arm64` or
`freebsd-x64`; it goes into `dist`; on Linux and FreeBSD set `CARGO_PROFILE_RELEASE_STRIP=debuginfo` for
the build, as the workflow does):

```bash
cargo build --release --locked -p hd2sm
```

```bash
python tools/release/package.py --platform windows-x64
```

hd2sm is a reimplementation: no code is copied from spectre (GPL-3.0) or ServerManager. The working rules
are in §3.3 of the plan, and the open questions in §19.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as
defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
