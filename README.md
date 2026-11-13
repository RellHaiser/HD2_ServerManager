# hd2sm — Hidden & Dangerous 2 server manager (planning stage)

A planned replacement for the Pascal **ServerManager** and the Rust **spectre** server utility
(both in `..\references`), written in Rust, managed through a secure web UI, with a public site for players.

**Status: Phases 0 to 5 are done; Phase 6, hardening and release, has started** (steps 6a–6l in
`docs/02-plan.md`, Phase 6: backups and restore, restart when empty and restart all, maintenance windows,
announcement placeholders and a welcome message, servers on the admin site, retention settings, a
Prometheus endpoint, host setup, start at logon, a security review, the release zip and an operator
guide). Phase 2 built the admin site in steps 2a–2f:

- **Step 2a, accounts:** the store has accounts, role assignments, sessions, one-time tokens and an audit
  log. `hd2sm user …` manages accounts from the host.
- **Step 2b, admin API:** the authenticated JSON admin API under `/admin/api`. It covers:
  - sign-in with TOTP and first-run setup;
  - set-password links and re-authentication;
  - server control, players, events, bans, users and the audit log.

  Every route checks the user's roles. A server-scoped admin cannot see other servers, and every change is
  audited. Details are in `docs/02-plan.md` §12.2 and §13.
- **Step 2c, HTTPS:** `hd2sm run` serves the admin site on its own HTTPS listener (`[admin]` in
  `hd2sm.toml`, default `https://127.0.0.1:8443`), separate from the loopback control API.
  - Certificate: a self-signed one made on first run (key sealed with DPAPI), or provided PEM files.
  - Also: HSTS, an optional IP allow-list, and trusted reverse proxies.
- **Step 2d, admin pages:** the admin site has pages for:
  - sign-in with TOTP and first-run setup;
  - your account;
  - a server dashboard and a page per server (live status, players, kick, chat, console, events);
  - bans, users and roles, and the audit log.

  Open `https://127.0.0.1:8443/admin/`. The pages are rendered on the server with htmx (vendored, with
  its licence) and work under a strict CSP. Every change goes through the API's checks.
- **Step 2e, configuration:** each server has Profiles and Settings tabs:
  - profiles with a map rotation editor fed by the server's `mpmaplist.txt`;
  - announcements, scheduled restarts and the watchdog.

  Saving the profile a running server uses tells which changes went in live and which wait for a
  restart. Game passwords are never shown.
- **Step 2f, metrics and doctor:**
  - The dashboard shows host CPU, memory, disk and network, with charts.
  - Each server page charts players, CPU, memory and query time over 1 hour to 90 days. History is
    kept as 1-minute and 15-minute rollups.
  - Pages update live through a per-user event stream.
  - `hd2sm doctor` (also a Doctor page) checks DirectPlay, the CD key, the GameSpy hosts entries, the
    session, certificates, server builds and ports, without changing anything.

**Phase 3, players and bans, is done** (steps in `docs/02-plan.md`, Phase 3):

- **Step 3a, player history:** `hd2sm run` records every visit (name, IP, slot, when, and how it ended:
  left, kicked by a ban, server stopped). The Players page searches it by name or IP and shows the other
  names seen from a player's IPs. IPs and IP searches need `players.view_ip`. Visits are kept 90 days.
  A Ban… button on the live player list and in the history opens the ban form already filled in.
- **Step 3b, ban workflow:** bans can be extended or made permanent (admin site, API and CLI), listed as
  "ending within a day", and given an end date and time. The ban form offers common reasons and the
  ones in use. When a timed ban ends, an event records it.
- **Step 3c, whitelist and clan mode:** each server has a whitelist (names, clan tags, IP ranges). A
  profile can let only whitelisted players in, and can turn on clan mode: a player without the clan tag
  on the clan's side is warned, then kicked.
- **Step 3d, importers:** `hd2sm import servermanager <config.txt>` and `hd2sm import spectre
  <hd2_server_config.json>` (try `--dry-run` first) bring over servers, profiles, announcements, bans,
  whitelists and accounts, and say what they changed or left out. Old passwords are never imported:
  each account gets a one-time link to set one.
- **Step 3e, checked on a real server** with a game client: bans by name, IP and both, a 2-minute ban
  lifting on its own, a name with a space, and clan mode on both sides all worked
  (`docs/04-live-check.md`, run 5).

**Phase 6, hardening and release, has started** (steps in `docs/02-plan.md`, Phase 6):

- **Step 6a, backups, restore and stop:** `hd2sm run` writes a backup every day (`[backup] daily_at`,
  default 04:30; the newest 14 are kept) and `hd2sm backup` writes one by hand: a zip in the data
  folder's `backups` with the database, `hd2sm.toml`, the exe profiles and a manifest with checksums.
  Opening a database whose schema is about to be updated backs it up first. `hd2sm backup list` shows
  them; `hd2sm restore <file>` (with `run` stopped) puts one back after backing up what it replaces.
  `hd2sm stop` stops a running `hd2sm run` as Ctrl+C does: the game servers keep running and the next
  start takes them over. Only one `run` may use a data folder.
- **Step 6b, restart when empty and restart all:** a server's controls offer "Restart when empty":
  the restart waits until nobody is playing (up to the minutes you give), counting down to players still
  on, and can be called off; a scheduled restart can be skipped. A rebuild can wait the same way. The
  dashboard restarts every running server one after another, 30 seconds apart, now or each once it is
  empty, and installation admins can schedule that.
- **Step 6c, maintenance windows:** put a server under maintenance for a while from its page, or every
  week at set times (its Settings tab); the dashboard does the same for every server. Meanwhile the
  watchdog only watches (a crashed server is started again when the maintenance ends), scheduled
  restarts wait, and the public site says it is under maintenance and turns its buttons off.
- **Step 6d, placeholders and a welcome message:** announcements may say `{server}`, `{map}`,
  `{next_map}`, `{players}` and `{max_players}`, filled in when they are sent; a welcome message
  (Settings tab) greets each player by `{name}` once they are in the game, once a visit. A mistyped
  placeholder is refused when saved.
- **Step 6e, servers on the admin site:** "Add a server" on the dashboard creates a stopped server
  built from a base install, with a first profile (and `hd2sm server add … --base <name>` does the same
  at the host). A stopped server's port changes on its Settings tab, where it can also be deleted
  (password again, its name typed again), with its instance folder.
- **Step 6f, retention settings:** a Settings page says how long hd2sm keeps player visits, their IP
  addresses (optionally removed sooner than the rest), the event log, public actions, the audit log and
  metrics; `hd2sm run` deletes what is older every hour. "Forget a player" deletes a name's or an
  address's visits and events on every server.
- **Step 6g, Prometheus:** `GET /metrics` on the control API (`http://127.0.0.1:8730/metrics` by
  default) gives each server's state, players, query time, CPU, memory, restarts and crashes, public
  actions, bans and the host's figures in Prometheus' text format, for a Prometheus on the same computer.
  No player names or addresses.
- **Step 6h, host setup:** `hd2sm setup` lists what this computer still needs for the servers:
  DirectPlay, its IPv4 setting for each server exe, the GameSpy names in the hosts file (only when
  `[setup] gamespy_host` gives the master's address), a firewall rule per server and per site open to
  other machines, and folder permissions that keep other accounts out of the data, instance and mod
  folders (the servers write their join password there). `hd2sm setup --apply`, from an elevated prompt,
  makes the changes and checks each one; `doctor` shows the same checks. Not yet run with `--apply` on a
  real host.
- **Step 6i, start at logon:** `hd2sm autostart install` makes a Scheduled Task that starts
  `hd2sm run` with this config when the account logs on, in its desktop session (the game servers need
  one), without a console window and started again after an error (through `hd2smw.exe`, which comes
  with `hd2sm.exe`). `autostart status` shows it, `remove` and `start` do what they say, `hd2sm stop`
  stops hd2sm, and `install --dry-run` shows the task and has Task Scheduler check it. The real task has
  not been created on this PC yet.
- **Step 6j, security review:** `docs/08-security-review.md`. 27 findings fixed (among them listener
  timeouts and connection caps, IPv6 limits, `%` in map names, the elevated permission walk, TOTP
  brute-force and Argon2 floods, a mod version folder clash), 19 recorded with reasons. The largest open
  item: the game servers run as hd2sm's own account. Fuzz-style tests cover every parser of outside data.
  The external review before exposing the admin site to the internet is still yours to decide.
- **Next:** 6k, the release zip and operator guide.

**Phase 5, the public site, is done** (steps in `docs/02-plan.md`, Phase 5):

- **Step 5a, public settings:** each server's *Public page* tab says whether the public site lists it
  (listed, unlisted: page by link only, or hidden, the default), its description, and whether visitors
  may restart it when it hangs or load the next map when it is empty (both off by default), with the
  thresholds, cooldowns and per-visitor limit.
- **Step 5b, the public site:** set `[public] bind` (and `address`, the host players connect to) in
  `hd2sm.toml` and `hd2sm run` serves it: an overview of the listed servers, a page per server (players,
  rotation, rules, description, the last 24 hours) and the same as JSON for community sites at
  `/api/public/servers`. It never shows a player's address, runs no scripts, and limits each visitor to
  120 requests a minute.
- **Step 5c, mod downloads:** a server's page lists the mods it runs with and what players need of each;
  packages stored in the library download from `/mods/<mod>/<version>/download` (resumable, with the
  SHA-256 shown), packages hosted elsewhere are links. Only mods a listed or unlisted server uses are
  offered, and each visitor may start 30 downloads an hour (`[public] downloads_per_hour`).
- **Step 5d, self-service:** where a server's admins switch them on, its page has a *What you can do*
  box: **Restart server** for a server meant to run that has stopped answering for a minute or crashed,
  and **Load next map** when nobody is playing and the map has run a while. Every condition is checked
  again when the button is pressed (next map takes a fresh status query), with cooldowns per server and
  a few actions per visitor an hour; a disabled button says why. Each action is in the audit log; visitor
  addresses are only kept as a hash whose key changes daily.
- **Step 5e, checked on a real server** with a game client: restart refused while the server answered,
  next map refused while a player was in and done from a browser once they left, the per-visitor limit
  tripping, no public restart of a server an admin stopped, and no player address in any public page or
  JSON (`docs/04-live-check.md`, run 9). Restarting a hung or crashed server was only tried with fake-ds.

**Phase 4, instances and mods, is done** (steps in `docs/02-plan.md`, Phase 4):

- **Step 4a, base installs:** `hd2sm base add <name> <folder>` registers a pristine game folder: every
  file is listed with its SHA-256, the server exes and their builds are recorded, and the files are set
  read-only. `hd2sm base verify` shows what changed since; `rescan` and `remove` do the rest. The admin
  site lists them (Base installs page).
- **Step 4b, instances:** `hd2sm instance build <server> --base <name>` gives a stopped server its own
  game folder: hard links to the base install's files (no extra disk space; copies when the folder is on
  another drive), with `instance.json` listing every file. The server then runs from it. `hd2sm instance
  verify` re-reads every file and shows what changed; a rebuild puts the folder back as the base has it.
  Set `[paths] instances` in `hd2sm.toml` to a folder on the same drive as the base installs.
- **Step 4c, mod library:** mods and their versions, uploaded on the admin site's Mods page (a zip) or added
  at the host with `hd2sm mod add <mod> <version> <folder or zip> --client …`. Every file is checked first
  (no paths outside the game folder, no Windows device names or alternate streams, size and file-count
  limits); programs and libraries are refused from the web and only accepted at the host, where they are
  listed. Each version says what players need: nothing, the same files, a package of their own, or a link.
- **Step 4d, mods on servers:** each server's Instance tab (or `hd2sm instance mods <server> MOD@VERSION …`)
  says which base install and mods, in order, its game folder is built from. A rebuild stops the server if it
  runs, builds the new folder (later mods win where two provide the same file; those files are listed),
  starts it again, and warns about rotation maps the new `mpmaplist.txt` lacks. Mods and base installs a
  server uses cannot be deleted.
- **Step 4e, checked on this PC:** a vanilla and a modded server ran at the same time, the vanilla one
  identical to its base; taking the mod out on the admin site rebuilt the modded server (stopped, rebuilt,
  started again in 7 s) back to exactly vanilla while the other kept running (`docs/04-live-check.md`, run 8).

**Phase 1:** `hd2sm-core` is complete for now: profile model, game-rule checks, console
command builder and line vetting, start script, profile diff, `mpmaplist.txt` reader, bans, roles and
permissions, restart schedules and the host interface, all unit-tested. `hd2sm-query` has the status query
client, reply parser and a stand-in responder, tested over loopback UDP. `hd2sm-win` starts, adopts, types
into, reads the memory of, samples and stops server processes, with a mock for portable tests; it is
tested end to end against `tools/fake-ds`, a stand-in server. `hd2sm-supervisor` runs one actor per
server: start with confirmation and retries, graceful stop, watchdog (crash backoff, crash loop, unresponsive,
runaway CPU, hung window), adoption, live profile changes, ban enforcement, announcements and scheduled
restarts. `hd2sm-store` keeps servers, profiles (passwords sealed with DPAPI), process records, events, bans
and settings in SQLite. The `hd2sm` binary ties them together: `hd2sm run` supervises the stored servers and
serves a loopback-only JSON API, and CLI commands manage servers, profiles, bans, the event log and backups.

**Phase 0 (verification on the real server):**
- the player table, from Ghidra and then live with a player;
- start, stop, crash, restart and takeover on the real server;
- bans and kicks with a game client;
- session 0, files, instances, ports, console limits, console output, query replies and hangs.

The findings are in `docs/03`–`05`, and hd2sm was changed where they required it. Servers must run in an
interactive session: they crash in session 0.

## Documents

| File | What it covers |
|---|---|
| [docs/01-reference-analysis.md](docs/01-reference-analysis.md) | How ServerManager and spectre work (config, DS launch, console typing, status query, memory reads, bans, watchdog, web/TCP admin and their security flaws), console facts from the HD2 source port, the feature parity matrix, licence note |
| [docs/02-plan.md](docs/02-plan.md) | The design: architecture and crates, data model, DS integration, supervisor state machine, bans, instances and mods, roles and permissions, admin UI, public site and self-service actions, security, HTTP surface, operations, testing, phased roadmap, risks, open questions |
| [docs/03-spike-s4-player-table.md](docs/03-spike-s4-player-table.md) | Spike S4: the server builds in use, where and how the server keeps its player records, what `listplayers`/`kickplayer` do with them, and what that changed in hd2sm |
| [docs/04-live-check.md](docs/04-live-check.md) | The first real-server sessions: the player table with a game client joined, start/stop/crash/restart/takeover under hd2sm, kicks and bans, and the ban-while-loading fix with its retest |
| [docs/05-spikes.md](docs/05-spikes.md) | Spikes S1–S3 and S5–S9: session 0, files and registry, hard-linked instances, ports, console limits and output, real query replies, hangs, and what each changed in hd2sm |
| [docs/06-legacy-formats.md](docs/06-legacy-formats.md) | ServerManager's `config.txt` and spectre's `hd2_server_config.json` as the importers read them, written from the old tools' readers without opening a data file |

## The plan in brief

- One Rust process (`hd2sm.exe`): an actor per game server supervises its `HD2DS_SabreSquadron.exe`
  (start via `-cmd -exec`, runtime commands typed into the console through one ordered writer per server,
  status from the GameSpy-style UDP query on `port + 3`, player IPs from the process memory where the exe
  build is known).
- Watchdog for crashes and hangs (query silence, runaway CPU, window not responding) with backoff and a
  crash-loop limit; scheduled restarts with countdown; announcements; live apply of hot-changeable rules.
- **Bans**: global or per server, by name and/or IP (CIDR allowed), with a reason, permanent or expiring;
  expiry lifts the ban automatically; enforcement by `asay` + `kickplayer <slot>`.
- **Instances**: each server runs from its own game folder built from a pristine base install with NTFS hard
  links plus mod overlays, so modded and vanilla servers never share files.
- **Admin web UI**: HTTPS, Argon2id passwords, TOTP, CSRF protection, audit log, roles scoped to the whole
  installation, all servers, or single servers; live metrics for the host and every server.
- **Public site**: server overview, a page per server with players, rotation and mod downloads, and two
  self-service actions — restart a server that has stopped answering, load the next map when nobody is
  playing — each gated, rate limited and logged.
- Roadmap starts with nine verification spikes on a real DS (service/session 0, files the DS writes, memory
  addresses per exe, ports, console limits, `nextmap` on an empty server) before any feature work. They are
  done; see `docs/03`–`05`.

## Development

| Path | Contents |
|---|---|
| `crates/hd2sm-core` | domain model, validation, script/diff/console builders, bans, RBAC (pure logic) |
| `crates/hd2sm-query` | UDP status query client and parser |
| `crates/hd2sm-win` | Windows host layer (the only crate allowed `unsafe`) plus a mock for other OSes |
| `crates/hd2sm-store` | SQLite storage |
| `crates/hd2sm-supervisor` | per-server actors, watchdog, scheduler, enforcement, instances |
| `crates/hd2sm-web` | admin UI/API and public site |
| `crates/hd2sm` | the `hd2sm` binary (CLI) |
| `tools/fake-ds` | test double of the dedicated server |
| `tools/spikes/s4` | Python scripts (standard library only) that locate the player table in a server build and compare builds |
| `tools/spikes/live` | Python helpers for live checks: dump a running server's player records, read its console output, type or probe console lines, show or hide its window, capture query replies, freeze a test server |
| `tools/spikes/s2`, `tools/spikes/s3` | Summarize a Process Monitor trace of the server; build or check a hard-linked instance |

Each crate's `lib.rs` lists its planned modules with references into `docs/02-plan.md`. Dependency versions
are pinned once in the root `Cargo.toml` (`[workspace.dependencies]`); crates opt in when they need them.

```bash
cargo build
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo deny check
```

`cargo deny` needs `cargo install cargo-deny`; CI (`.github/workflows/ci.yml`) runs it along with the rest on
Windows and Linux.

### Trying it (Phase 1)

Without a config file, hd2sm keeps its database and logs in `data` next to where `--config` points
(default `hd2sm.toml` in the current folder). Details: [docs/02-plan.md §14.1](docs/02-plan.md).

```bash
hd2sm server add coop --name "Coop #1" --port 11001 --game-dir "D:/hd2/coop"
```

```bash
hd2sm profile template > coop.toml
```

```bash
hd2sm profile set coop coop.toml
```

```bash
hd2sm server start coop
```

```bash
hd2sm run
```

While `run` is running, the other commands still work (it picks up changes within seconds), and the API
answers on `http://127.0.0.1:8730`:

```bash
curl http://127.0.0.1:8730/api/servers
```

```bash
curl -X POST -H "X-Hd2sm-Request: 1" -H "Content-Type: application/json" -d "{\"text\":\"Map change in 5 minutes\"}" http://127.0.0.1:8730/api/servers/coop/chat
```

Player IPs, and so IP bans, need an exe profile for the server build. The three builds found in spike S4
(the 2004-10-18 `HD2DS_SabreSquadron.exe` and `HD2DS.exe`, and a large-address-aware copy of the former) are
built in. Another build needs a profile file (`[paths] exe_profiles` in `hd2sm.toml`); see
`docs/03-spike-s4-player-table.md` for how to find its addresses. Without a profile, name bans are matched
against the player names in the status reply and kicked by name. The server's code accepts `kickplayer
<name>` for an exact, case-sensitive match; that has not been tried on a running server yet (spike S6).

## Decisions

Decided: hd2sm is a **reimplementation**. No code is copied from spectre (GPL-3.0) or ServerManager; the
working rules are in §3.3 of the plan. The remaining questions are in §19.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as
defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
