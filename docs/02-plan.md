# 02 — Plan: a Rust HD2 server manager with a web UI

Working name **hd2sm** (rename freely). This plan builds on `01-reference-analysis.md`. Parity item numbers
(#1–#31) refer to the matrix in §4 of that document.

---

## 1. Goals and non-goals

**Goals**

1. Everything the two reference managers do on the backend (parity matrix rows marked Keep/Improve).
2. A secure, authenticated **admin web UI** instead of the Windows GUI / TCP 2332 protocol / token-in-page HTTP.
3. **Performance metrics** for the host and each server, live and historical.
4. **Roles**: installation-wide admins and admins limited to specific servers.
5. **Ban list**, global and per server: by player name and/or IP, with a reason, permanent or time-limited
   with automatic lifting.
6. **Per-server game folders** ("instances") so modded servers never touch vanilla ones.
7. A **public, unauthenticated site**: overview of all servers, a page per server (info, players, rotation,
   mod downloads), and two self-service actions: restart an unresponsive server, load the next map on an empty
   server.

**Non-goals (for now)**: controlling several Windows hosts from one manager (designed for, not built — §15);
the 64-player memory patch; spectre's DTA/inventory/gamedata editors; a native desktop client.

---

## 2. Key decisions

| Decision | Choice | Why |
|---|---|---|
| Host OS | Windows x64 only for the backend | The DS is a 32-bit Win32 DirectPlay program driven by window messages and `ReadProcessMemory`. Core crates stay portable so they can be tested anywhere. |
| Process model | One `hd2sm.exe` process: supervisor + web server. Runs as a console app; spike S1 ruled out a Windows service, so it starts at logon from a Scheduled Task through the windowless `hd2smw.exe` (6i). | DS processes survive a manager restart and are re-adopted, so one process is enough. |
| Start script delivery | `-cmd -exec <file>` (spectre) from the instance folder | No 8 s typing per start, no focus issues, script visible on disk for debugging. |
| Runtime commands | `PostMessageW(WM_CHAR)` typing (both references), through **one ordered writer per server** | Fixes spectre's interleaving bug. Every line is built and validated by a typed builder (§5.2). |
| Status source | GameSpy v2 UDP query on `port + 3` (SM) as the primary source and liveness probe; `ReadProcessMemory` player table only for IPs and slot ids | The query needs no addresses and carries map, players, scores, pings, teams. |
| Memory features | Gated by **exe profiles**: known SHA-256 → addresses. Unknown exe → IP features off, warning shown | References hard-code `0x009D6A4C` for both exes. Spike S4 found that address right for both builds in use; the table is a vector (32 reserved) with an end pointer the references ignore. |
| Mod isolation | One materialised game folder per server, built from a pristine base install with **NTFS hard links** + mod overlays (copies) + manifest | Near-zero disk cost, full isolation, keeps the original exe name (the DirectPlay registry fix is keyed by exe name). |
| Storage | SQLite (via `rusqlite` with SQLite compiled in, numbered migrations) for everything mutable; a small `hd2sm.toml` for bootstrap (listeners, TLS, paths) | Atomic, concurrent, backup-friendly; replaces SM's text file and spectre's re-read-the-JSON-every-5-s loop. (`sqlx` was the first choice; `rusqlite` replaced it: `sqlx` 0.9 needs Rust 1.94 and is much heavier to compile, and for SQLite it runs a worker thread per connection anyway.) |
| Web stack | `axum` + `askama` server-rendered templates + `htmx` + `uPlot` (vendored, no CDN), SSE for live data | Small attack surface, strict CSP with no inline script, no Node toolchain, one binary with embedded assets. |
| Auth | Local accounts, Argon2id, server-side sessions, CSRF tokens, optional/required TOTP, rate-limited login | Fixes plaintext passwords (SM) and the effectively unauthenticated spectre UI. |
| Authorisation | Permission-based RBAC with built-in roles assigned at installation / all-servers / single-server scope | Generalises SM's "level + granted users" model. |
| Launch safety | The manager only ever launches an exe whose SHA-256 is in the exe-profile table; paths are generated, never taken from the web | A compromised admin account cannot turn the manager into "run any program". |
| Code provenance | **Reimplement** (decided 2026-11-11): no code copied from spectre (GPL-3.0) or ServerManager; rules in §3.3 | Keeps hd2sm free to choose its own licence. |
| Licence | **MIT OR Apache-2.0** (decided 2026-11-11), the usual Rust dual licence; `LICENSE-MIT` and `LICENSE-APACHE` are in the project root | Permissive; dependencies must stay compatible (§12.2). |

---

## 3. Architecture

```
                         ┌───────────────────────────── hd2sm.exe ─────────────────────────────┐
 Internet ──► public ───►│ hd2sm-web (axum)                                                     │
  players     listener   │   public pages + public JSON + self-service actions (rate limited)   │
                         │   admin pages + admin JSON + SSE (authn, CSRF, RBAC, audit)          │
 Admins ───► admin ─────►│        │ reads snapshots (watch)        │ sends commands (mpsc)       │
  (HTTPS)    listener    │        ▼                                ▼                             │
                         │ hd2sm-supervisor: one actor per server ─────────────┐                │
                         │   state machine · watchdog · scheduler · announcer  │ event bus      │
                         │   ban/whitelist/clan enforcement · metrics sampler  │ (broadcast)    │
                         │   instance builder                                  ▼                │
                         │        │                                    hd2sm-store (SQLite)     │
                         │        ▼                                                             │
                         │ hd2sm-win (DsHost trait)        hd2sm-query (UDP)                    │
                         │   spawn/adopt/stop · console writer thread · RPM player table        │
                         │   process metrics · hard links · prerequisite checks                 │
                         └────────┬───────────────────────────────┬─────────────────────────────┘
                                  │ CreateProcess / PostMessage /  │ UDP 127.0.0.1:port+3
                                  │ ReadProcessMemory              │
                       instances\<server>\game\HD2DS_SabreSquadron.exe  (one per server)
```

### 3.1 Workspace layout (scaffolded 2026-11-11)

```
Cargo.toml                 workspace
crates/
  hd2sm-core/        domain types, validation + game clamps, start-script builder, hot-apply diff,
                     console line builder/tokenizer, mpmaplist parser, ban matcher, RBAC model,
                     schedule maths. #![forbid(unsafe_code)], no I/O, cross-platform.
  hd2sm-query/       GameSpy v2 query client + parser, fake responder for tests.
  hd2sm-win/         the only crate with `unsafe`: process spawn/adopt/terminate, window lookup, console
                     writer thread, ReadProcessMemory, exe profiles, process + host metrics, hard links,
                     file attributes, prerequisite checks. Implements `DsHost`; a `mock` impl for tests.
  hd2sm-store/       schema, migrations, repositories, metric rollups, backup.
  hd2sm-supervisor/  server actors, watchdog, scheduler, announcer, enforcement, instance builder, events.
  hd2sm-web/         routers, auth, CSRF, rate limits, templates, embedded static assets, SSE.
  hd2sm/             binary: CLI + config + wiring.
tools/fake-ds/       Win32 test double of the DS (window that logs typed lines, GameSpy responder,
                     simulated player table, scriptable crash/hang/slow start).
tools/spikes/s4/     Python scripts (standard library) that locate the player table in a DS build.
tools/spikes/live/   Python helpers for live checks: dump a running DS's player records, show its console.
docs/
```

Crates to use (pin current versions when scaffolding): `tokio`, `axum`, `axum-extra`, `tower`, `tower-http`,
`tower_governor`, `rustls` + `axum-server` (or `tokio-rustls`), `rcgen`, optionally `rustls-acme`; `askama`,
`rust-embed`; `rusqlite` (bundled SQLite); `serde`, `serde_json`, `toml`; `argon2`, `totp-rs`, `rand`, `sha2`, `hmac`,
`subtle`, `ammonia`, `pulldown-cmark`, `zip`, `ipnet`; `windows-sys` (raw Win32 bindings: plain C signatures
and a much lighter compile than `windows`), `sysinfo`; `tracing`,
`tracing-subscriber`, `tracing-appender`; `clap`; `jiff` (time zones with daylight saving for "daily at
04:00" schedules; replaced `time`, which only has fixed offsets); `thiserror`/`anyhow`.

### 3.2 Concurrency model

- Each server is a tokio task (**actor**) owning its state, its `DsProcess` and its console writer. Everything
  that touches a DS goes through the actor's `mpsc` command queue, so start/stop/kick/announce/next-map never
  race.
- Each actor publishes a `ServerSnapshot` through `tokio::sync::watch`. Public and admin pages read snapshots;
  **no web request ever talks to a DS directly** (a flood of public page views cannot flood the game server).
- The console writer is a dedicated OS thread per server (blocking `PostMessageW` + sleeps), fed by a channel,
  returning an ack per line.
- A `broadcast` event bus carries events (state changes, joins/leaves, kicks, map changes, public actions) to
  the store, SSE streams and future notifiers (Discord webhook).

### 3.3 Reimplementation rules

hd2sm is written from scratch; neither reference's code is ported.

- Implement from `01-reference-analysis.md`, the Phase 0 spike findings and the source port, not with a
  reference source file open as a template. No copy-paste from `references\`, including tests, fixtures and
  the web UI's HTML/CSS/JS.
- Interface facts are inputs to the design, not code to copy: console keywords and their order, the query
  packet layout, memory offsets, registry values, `mpmaplist.txt` tags. Where a reference's behaviour is
  matched, the plan or a code comment cites the analysis section, not the reference file.
- Test fixtures are our own: query replies captured from a real DS (spike S8), `mpmaplist.txt` samples taken
  from the game's own files or written by hand, our own ServerManager/spectre config samples for the importers.
  (The `config.txt` in `references\` also holds real player IPs and must not be used as a fixture.)
- Golden tests for the start script compare against what the analysis says the references emit, written
  independently.
- The legacy importers read ServerManager and spectre **file formats**, which is interoperability, not reuse.
- hd2sm is licensed **MIT OR Apache-2.0**; every crate's `Cargo.toml` says `license = "MIT OR Apache-2.0"`
  (set once in `[workspace.package]`).

---

## 4. Domain and storage

### 4.1 Core types (sketch)

```rust
struct Server {
    id: ServerId, slug: String, name: String,
    port: u16,                       // game port; the manager reserves port..=port+3
    exe_kind: ExeKind,               // SabreSquadron | Hd2
    instance: InstanceId,
    active_profile: ProfileId,
    desired: DesiredState,           // Running | Stopped  (SM's persisted `running` flag)
    watchdog: WatchdogPolicy, schedules: Vec<RestartSchedule>,
    announce: AnnounceSettings,
    public: PublicSettings,          // visibility, description, self-service toggles + thresholds
}

struct Profile {                     // SM <config> / spectre ServerConfig
    name: String, session_name: String, domain: Domain, style: Style,
    max_clients: u8, point_limit: u8, round_limit: u8, round_count: u8,
    respawn_time: u16, spawn_protection: u8, warmup: u16, inverse_damage: u8,
    friendly_fire: bool, auto_team_balance: bool, third_person_view: bool, allow_crosshair: bool,
    falling_damage: bool, allow_respawn: bool, allow_vehicles: bool,
    coop_difficulty: Difficulty, coop_lives: u16 /* no -1: negatives cannot be typed */, team_lives: bool,
    password: Secret, admin_pass: Secret,
    max_ping: u16, max_freq: u16, max_inactivity: u16, voice_chat: VoiceCodec,
    rotation: Vec<MapName>,
    clan: Option<ClanMode>,          // tag, side, auto_kick, reserve_slots
}
```

As built (3c): the profile has `whitelist_only: bool` and `clan: Option<ClanMode>` (tag, side, warning time);
reserved slots are not done. The whitelist entries belong to the server (`whitelist` table).

Validation lives in `hd2sm-core` and mirrors the game's clamps (01 §3): e.g. `max_clients` 1–32 (≤ 6 for
cooperative), `respawn_time` 3–5940, `spawn_protection` ≤ 15, `coop_lives` ≤ 99. Values the game would
clamp produce warnings, not errors. Strings sent to the console (`session_name`, passwords, map names) are
validated types: printable ASCII, no `"`, not starting with a digit or `-` (the server would read a number),
no leading/trailing spaces, and short enough that the whole console line stays ≤ 99 characters (the `exec`
line limit). Map names are typed bare, so they also may not contain spaces or start with `>`.

### 4.2 SQLite tables

| Table | Contents |
|---|---|
| `users`, `recovery_codes` | username, Argon2id hash, encrypted TOTP secret, disabled, must-change-password |
| `sessions` | SHA-256 of session id, user, created/last-seen/expires, IP, UA, CSRF token, `sudo_until` |
| `role_assignments` | user, role, scope (`installation` / `all_servers` / `server` + id) |
| `servers`, `profiles` | as above; profile rules stored as versioned JSON |
| `announcements` | scope (global/server), position, text, enabled |
| `bans` | §7 |
| `whitelist` | server, name and/or IP/CIDR, note |
| `base_installs`, `exe_profiles` | registered pristine installs; known exe hashes → addresses |
| `mods`, `mod_versions` | metadata, server overlay zip, client package (file or https URL), hashes, sizes |
| `instances`, `instance_mods`, `map_catalog` | per-server game folder, mod order, parsed `mpmaplist.txt`. As built (4b, 4d): `instances`, `instance_plans` + `plan_mods` (what to build from) and `instance_mods` (what was built); no `map_catalog` table, the instance's `mpmaplist.txt` is read when needed |
| `player_sessions` | server, name, IP, slot, joined/left, kick reason (retention configurable). As built (3a): also the name's ban-style key, how the visit ended (`left`, `kicked`, `server_stopped`, `unknown`) and the ban it was kicked for; kept 90 days (a constant for now) |
| `events` | per-server event log (state changes, crashes, kicks, map changes …) |
| `audit_log` | who (user / public / system), from where, action, target, before/after JSON |
| `public_actions` | server, action, hashed IP, result (for cooldowns and abuse review) |
| `metrics_1m`, `metrics_15m` | rollups (avg/max) per server and host |
| `settings` | global settings (watchdog defaults, announcements, retention, …) |

DS `password`/`admin_pass` must be stored recoverably (they are sent to the DS). They and TOTP secrets are
encrypted with a key protected by Windows DPAPI (machine scope), and are only shown to users with
`server.config` on that server.

Implemented in `hd2sm-store` so far: `settings`, `servers` (with watch policy, announcements and schedules as
JSON, the active profile and the desired state), `profiles`, `process_records`, `events` and `bans` (the ban
as JSON plus the columns queries filter on, hit counts). One connection behind a mutex, calls on tokio's
blocking pool, WAL mode, foreign keys on, migrations tracked with `PRAGMA user_version` (a newer database is
refused), online backup with `VACUUM INTO`. Profile passwords are split from the profile and stored sealed
by a `Sealer` (`hd2sm-core::secrets`) together with the scheme's name; data sealed by one scheme is never
handed to another. Production uses `hd2sm-win::DpapiSealer`: DPAPI machine scope (so an admin's CLI and the
service account read the same database; the file's ACL keeps other accounts out) with an hd2sm-specific
entropy value.

Schema 2 (Phase 2, step 2a) adds the account tables:
- **`users`:** the Argon2id PHC string; the TOTP secret, sealed, plus the last used TOTP step against
  replays; disabled; must-change-password.
- **`role_assignments`:** role plus scope `installation` / `all_servers` / `server` with a server id; rows
  for a deleted server go with it.
- **`sessions`:** keyed by the SHA-256 of the session id, with stage (`awaiting_totp` / `full`), CSRF token,
  created / last-seen / absolute expiry, `sudo_until`, IP and user agent.
- **`user_tokens`:** SHA-256 of one-time setup and set-password tokens, with expiry and used-at; each works
  once.
- **`audit_log`:** append-only; actor (user / public / system / host CLI), name, source, action, target and
  JSON detail.

The store refuses any change that would leave **no enabled installation admin** while one exists. Metric
rollups, mods and instances come with their phases.

---

## 5. DS integration layer (`hd2sm-win`, `hd2sm-query`)

### 5.1 Launch, adopt, stop

- **Start**: write `hd2sm_start.txt` into the instance's `game\` folder (CRLF lines, no leading blank line,
  trailing `\r\n\r\n`), then `CreateProcessW` on `game\HD2DS_SabreSquadron.exe` with arguments
  `-cmd -exec hd2sm_start.txt`, working directory `game\`, window shown hidden (`SW_HIDE`; the DS still needs
  its window to receive typed commands). Keep the process handle, not just the PID. Find the console window
  (EnumWindows by PID, prefer a "Console" title as spectre does) and retitle it `hd2sm - <server>` like SM.
- **Start script** (`hd2sm-core::script`, implemented): spectre's known-working order (01 §2.3) including
  `autorestart 0`, `spawnonstart 0`, `dedicated 1`, `server`; `port` always, **before** `domain` (the `port`
  keyword forces internet, so local servers keep their port this way); `password`/`adminpass` only when set
  (an empty `password ""` still flags the session as protected). The script file holds passwords, so
  `hd2sm-win` deletes it once the server is Running.
- **Started** = first valid query reply with non-empty hostname/version/map/game type (SM rule). Timeout
  configurable (default 120 s, SM used 300 s), 3 attempts, then `Failed`.
- **Stop**: queue `quit`, wait up to 10 s on the process handle, then `TerminateProcess` (SM). spectre's
  immediate kill is only the fallback.
- **Adopt** after a manager restart: persisted `{pid, creation_time, exe_path}` per server; re-open the PID
  and accept it only if creation time and image path match (spectre only checks "alive", which can adopt an
  unrelated process after PID reuse).
- No `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` — servers must outlive the manager. An optional job object can apply
  CPU-rate/memory limits per server.

### 5.2 Console channel

```rust
enum ConsoleCmd {             // the only way to produce a line for the DS
    Asay(AsayText),           // ≤ 43 chars per line; longer text split on word boundaries
    KickSlot(u8), KickName(PlayerName /* no '"' */),
    NextMap, RestartRound, Quit,
    SetRule(Rule, i32), SetPassword(Secret), SetAdminPass(Secret), SetDomain(Domain),
    AddMap(MapName), RemoveMap(MapName),
    Raw(RawLine),             // admin console only, see below
}
```

- Lines are typed with `PostMessageW(WM_CHAR)` + `VK_RETURN`; per-char and per-line delays configurable
  (defaults 5 ms / 30 ms). Spike S6 ([05](05-spikes.md)):
  - **The server keeps only the first 49 characters of a typed line**, silently. Every runtime command fits
    `MAX_TYPED_LINE_LEN`: passwords up to 37 characters, kick-by-name names up to 36, admin lines up to 49.
  - Start-script lines stay within 99 characters, because about 108+ crashes the server.
  - cp1252 text arrives intact, but hd2sm still types printable ASCII only.
  - Typed lines are echoed into the console output as `>line`.
- `Raw` lines from the admin console are tokenised with a port of the DS's own `ReadConsoleToken` (01 §3), and
  **every** keyword on the line is checked against an allow-list (`exec` and `port` never allowed from the web;
  `quit` only with `server.control`). This closes the "one line, several commands" injection.
- Output capture: not available in either reference. **Spike S7: it is possible.** The console keeps its last
  100 lines in a `std::list` behind the global `0x009E7EAC`, readable with `ReadProcessMemory` (details in
  [05](05-spikes.md)). A later phase uses it for:
  - the admin console page;
  - confirming typed commands (their echo);
  - join, leave, kick and round-result events.

### 5.3 Status query (`hd2sm-query`)

Implemented:

- `tokio::net::UdpSocket` on `127.0.0.1:0`, one client per server; request `FE FD 00 <4-byte id> FF FF FF` to
  `port + 3`; the reply must come from that address and echo the id (late replies to earlier requests are
  dropped); 1.5 s timeout; RTT recorded.
- Errors are told apart: **Timeout** (something may be listening but did not answer — a hung server),
  **Unreachable** (nothing listening on the query port — not hosting yet, or gone), **Parse** (an unreadable
  reply). On Windows a closed port is reported as Unreachable immediately (confirmed on the dev machine), so
  the supervisor does not have to wait for the timeout to know a starting server is not listening yet.
- Parser follows SM's `DSDataReader` layout (01 §1.7): server info, then a player table and a team table, each
  optional at the end. It never panics (every truncation and 20,000 random mutations are tested). Text is
  Windows-1252. Fixtures are hand-built from the documented layout; replies captured from a real DS (spike
  S8) still have to be added.
- Result: hostname, version, map, players/max, game type, game mode and voice (kept as sent until S8),
  password/dedicated/expansion flags, players (name, score, deaths, ping, team), team scores, other keys,
  RTT; `is_hosting()` is SM's started test (hostname, version, map and game type present).
- A responder answers like the server's query port, for tests and `tools/fake-ds` (silent while its status
  is `None`, to simulate a hung or starting server).

### 5.4 Player table (`ReadProcessMemory`)

Implemented in `hd2sm-win` (`exe_profile`, `win::memory`):

- `ExeProfile { name, kind, sha256, players: Option<PlayerLayout>, writes }` with `PlayerLayout { pointer_rva,
  end_pointer_rva?, pointer_size, slots, stride, id_offset?, ip_offset, name_offset, name_len }`, built in
  for the known builds and extendable only via a file on the host, not the web UI. An unrecognised build
  reports "unrecognised server build (SHA-256 …)" and its memory is never read.
- **Built-in builds (spike S4, [03-spike-s4-player-table.md](03-spike-s4-player-table.md))**: the 2004-10-18
  `HD2DS_SabreSquadron.exe` and `HD2DS.exe`, plus a large-address-aware copy of the former, all with
  `PlayerLayout::DEDICATED_SERVER`. The server keeps its players in a `std::vector` of 196-byte records owned
  by the global player manager at `0x009D6870`: start pointer `0x009D6A50`, end pointer `0x009D6A54`, at
  most 32 records. Each record holds the player id at +0 (in use while non-zero), the IPv4 at +4 and a 52-byte
  name at +8. Only the records between the two pointers are read. A hosting server has already reserved all
  32 (seen on the live check: start = end until someone joins). A null start pointer (before hosting) reads
  as an empty table, and a read that straddles the array moving is discarded.
- The pointers are stored **relative to the exe's load address**, found at run time with
  `EnumProcessModulesEx` (matched by file name; works for the 32-bit server from 64-bit hd2sm). The real
  builds load at their fixed base `0x400000`. `fake-ds`, which Windows loads at a random address, uses the
  same code path.
- `pointer_size` is 4 for the 32-bit server, 8 for the 64-bit `fake-ds`.
- The slot is the record's position, the number the server's `listplayers` shows and `kickplayer <n>` takes.
  The server does not bounds-check that number: past its 32 reserved records it reads unrelated memory and acts
  on it. The live check did not crash with `kickplayer 255`, but the outcome is undefined. So hd2sm sends
  `kickplayer <slot>` only for a slot the last read showed in use, and the admin console refuses
  `kickplayer <number>`.
- Reads use the handle kept from `CreateProcess`/adoption.
- Sanity checks (pointer range, decodable names, plausible IPs, names agree with the query list). Repeated
  failures switch IP features off for that server and raise an alert ("exe profile mismatch").
- Slots are joined with query players by name to give `{slot, name, ip, team, score, deaths, ping}`.

### 5.5 Metrics

| Scope | Metrics (every 5 s) |
|---|---|
| Per DS process | CPU % (of one core, SM's unit, and of the whole machine), working set, private bytes, handles, threads, I/O read/write B/s (`GetProcessIoCounters`), uptime |
| Per server (game) | players / max, query RTT, query success rate, current map, map changes, restarts and crashes (24 h), state |
| Host | CPU total and per core, memory used/total, disk free on the data volume, network rx/tx B/s (`sysinfo`), manager's own CPU/RAM |

Stored in a 1-hour in-memory ring buffer at 5 s resolution for live charts, rolled up to `metrics_1m` (kept
7 days) and `metrics_15m` (kept 90 days), both configurable. Optional Prometheus `/metrics` on loopback or with a
bearer token.

As built (step 2f):
- **Storage:** one `metrics` table with a resolution column (minute, quarter-hour) instead of two tables.
  Keeping times are constants for now.
- **Server values:** up, players, slots, query time, CPU and working set.
- **Host values:** CPU, memory, free space on the data volume, network in/out, hd2sm's own CPU and memory.
  Per-core CPU, handles, I/O rates, success rates and Prometheus are not done yet.

---

## 6. Supervisor (`hd2sm-supervisor`)

### 6.1 Server state machine

```
Stopped ──start──► Starting ──first valid query──► Running ◄──query recovers── Unresponsive
   ▲                  │ timeout / exit                │ exit                       ▲   │
   │                  ▼                               ▼                            │   │ hang policy
   │            retry (≤3) ──► Failed            Crashed ──watchdog (backoff)──► Restarting
   │                             ▲                                                     │
   └──── Stopping ◄──stop──── any running state      crash loop (N in M min) ─► Failed ◄┘
```

- `Running → Unresponsive`: no valid query reply for `unresponsive_after` (default 60 s) while the process is
  alive. A query port that is closed (Unreachable) while the process lives is logged distinctly from one that
  is silent (Timeout); both count as unresponsive.
- **Hang policy** (any of, each configurable): unresponsive longer than `hang_restart_after` (default 120 s);
  CPU above 80 % of one core for more than 40 s (SM's rule); window not answering
  `SendMessageTimeout(WM_NULL)`.
- **Watchdog**: restarts crashed/hung servers whose desired state is `Running`, with exponential backoff
  (10 s → 5 min) and a crash-loop limit (default 5 crashes in 15 min → `Failed`). `Failed` clears on an admin
  action or a config change (SM's `ConfigChanged` rule).
- Desired state is persisted; on manager start, servers that should run are adopted or started (SM autostart,
  spectre persistence).

Implemented in `hd2sm-supervisor` (`actor`, `watchdog`, `enforcement`, `announcer`), as designed above, with
these specifics:

- A failed start attempt is retried at once (SM did the same); after the last attempt the server is Failed.
- Backoff doubles from `backoff_initial` to `backoff_max` and resets after `stable_after` (default 10 min)
  of hosting. Watchdog kills for hangs, runaway CPU and hung windows count toward the crash loop like crashes.
- A hung server is terminated directly (a `quit` it cannot read is not waited for); a stop without a reachable
  console window also terminates at once instead of waiting out the grace period.
- A manual Start clears the crash loop and backoff; a profile change lifts Failed (SM's `ConfigChanged`).
- The process record is published as an event (`ProcessStarted`) for the store to persist; adoption takes the
  record back and waits for a hosting status reply within the start timeout.
- Done since: maintenance windows (6c), whitelist and clan mode (3c), metric history (2f),
  persistence (`hd2sm run` records the event stream), and "restart when empty" for admin restarts with a
  staggered global "restart all" (6b).

### 6.2 Config changes

`hd2sm-core::diff(old, new)` classifies changes like SM's `RebuildScriptForServer`:

- **Hot** (typed into the running server): max clients, point/round limits, round count, respawn time, spawn
  protection, warmup, inverse damage, friendly fire, auto team balance, 3rd person, crosshair, falling damage,
  respawn, vehicles, coop lives (-1: no limit), team lives, coop difficulty, max ping/freq/inactivity, password, admin pass.
- **Restart required**: session name, style, voice codec, domain, map rotation, active profile switch, port,
  instance change. (SM typed `domain` live; it stays restart-required here until spike S6 shows the change
  reaches an already-hosted session.) The server gets a "restart required" badge and the admin chooses *now*, *when empty*, or
  *at next scheduled restart*.
- Later, once spike S6 confirms `mapname`/`removemap` behave at runtime, rotation edits can become hot.

### 6.3 Schedules and announcements

- **Restart schedules** per server and a global "restart all" (spectre parity): interval (hours/days) or daily
  at a time on chosen weekdays; optional *wait for empty* (with a maximum wait); countdown messages at
  T-5 min, T-1 min, T-10 s and "Restarting now" (spectre); global restarts staggered by 30 s.
  (`hd2sm-core::schedule`: an empty server restarts at the scheduled time without messages; with players
  on, the countdown runs to the deadline = scheduled time + maximum wait; if ticks were missed only the
  most imminent message is sent. Daily times use the manager's time zone; a time skipped by daylight saving
  runs at the first valid time after it, a time that happens twice runs the first time.)
- **Maintenance windows** suppress the watchdog and public actions. *As built (6c):* weekly windows and
  maintenance for a while from now, per server and for every server; scheduled restarts wait too.
- **Announcements**: global list and per-server list; per server use global, own, or both; mode *rotate*
  (one per interval, spectre) or *burst* (all per interval, SM); skipped when the server is empty (default);
  > 43 chars split into several `asay` lines; optional placeholders `{server} {map} {next_map} {players}`.
- Optional welcome message on join (cheap once join events exist). *As built (6d):* placeholders
  `{server} {map} {next_map} {players} {max_players}`, and a welcome message with `{name}` once a player is
  in the game. `{br}` (added after 0.2.3, a tester's request) starts a new chat line even when
  the text would fit in one.

### 6.4 Enforcement loop (every 2 s per running server)

1. Read the player table (or the query list if memory features are off), diff with the last read → join/leave
   events → `player_sessions`.
2. For players not already being kicked: global bans, then server bans (§7), then whitelist, then clan mode
   (SM's auto-kick; reserved slots optional, later). As built (3c): a player shut out by the whitelist is
   handled like a banned one (wait until in the game, message, kick, retries). Clan mode warns first and
   kicks only if the player is still on the clan's side after the warning time. A player's side is their
   `team_` value in the status reply, an index into the reply's team table: 0 Axis, 1 Allied, and 2 while the
   player is still choosing, which counts as neither (checked on a real server in 3e).
3. On a hit, **wait until the player is in the game** (live check: the record's +0x3C is 0 while they load).
   A kick sent while they load does nothing and crashed the client in the test; a message sent then is never
   seen. A `kick_deferred` event records the wait. A player still loading after 90 s is handled anyway, and a
   ban lifted during the wait is not carried out. Without a player table there is no in-game signal, so
   players from the query list count as in the game.
4. Then send the `asay` reason line(s) and `kickplayer <slot>` (by slot so names with spaces work; SM did
   this, spectre's unquoted name kick breaks); fall back to `kickplayer "<name>"` when no slot is known. The
   real server's kick lands 6–10 s later, while the reason is on screen.
5. Remember `(slot, name)` until the player is gone (both references); if still present after 15 s, retry
   (again only once in the game) up to 3 times, then raise an alert. A ban counts one hit per visit, not
   per kick attempt.
6. Admin kicks by slot get the same checks: the slot must be in use at the last read, and its player must be
   in the game.

---

## 7. Bans

### 7.1 Model

Implemented in `hd2sm-core::bans`:

```rust
struct Ban {
    id: BanId,
    scope: BanScope,                     // Global | Server(ServerId)
    name: Option<NameMatcher>,           // Exact | Contains (≥ 3 chars), case-insensitive, whitespace-normalised
    ip: Option<IpRange>,                 // a.b.c.d, a.b.c.d/n or a.b.c.* (stored as CIDR); nothing wider than /8
    combine: Combine,                    // Any (default) | All — only used when both name and ip are set
    reason: String,                      // required, ≤ 200 chars; full text in the UI, cut to 43 in game
    created_by: Actor, created_at: Timestamp,
    expires_at: Option<Timestamp>,       // None = permanent
    revoked: Option<Revocation>,         // by, at, why
    source: BanSource,                   // Manual | FromPlayer{server, slot} | Imported{file}
}
```

At least one of `name` / `ip` is required. Status is derived: **Active** (not revoked, not expired),
**Expired**, **Revoked**. Bans are never hard-deleted (audit), only revoked; a purge of old expired/revoked bans
is a retention setting. Hit counts and the last hit are operational data kept by the store, not part of the
core type.

### 7.2 Behaviour

- **Automatic lifting**: the enforcement engine keeps a compiled in-memory matcher of active bans and a timer
  for the earliest `expires_at`; at that instant the matcher is rebuilt, the ban becomes Expired and a
  "ban expired" event is written. No polling, no manual cleanup.
- Durations offered in the UI: 1 h, 1 day, 7 days, 30 days, custom date/time, permanent; "extend" and "make
  permanent" actions on existing bans. As built (3b): the `ban_expired` event is written within 5 seconds
  of the end by the reconcile tick rather than by a timer (the matcher itself stops at the exact end).
- **Ban from the live player list** pre-fills name, IP, server scope and a reason picker; **player history**
  (search by name or IP) shows every name/IP pair seen, to catch alias changes. As built (3a): name, IP
  and server are pre-filled from the live list, the history and the alias list; the reason picker comes
  with 3b.
- In-game message: `<name> banned: <reason>` cut to 43 chars, optional second line with the expiry ("until
  12 Nov 18:00" / "permanent") and a configurable appeal hint ("Appeal: discord.gg/…").
- Limitation (stated in the UI): the DS has no native ban command, so a banned player is kicked within ~2 s of
  joining rather than refused at connect. Name bans are spoofable; IP bans need a recognised exe profile.
- Changing bans triggers an immediate re-check of everyone online.
- Import: SM `IP:>comment` and spectre ban/forced-ban lists → permanent IP bans with reason
  "Imported: <comment>" (the comment is **not** turned into a name matcher, to avoid over-broad bans).

### 7.3 Who can do what

Global bans: `bans.global.manage`. Server bans: `bans.server.manage` on that server, or
`bans.global.manage` (decided in step 2b: a moderator who may ban from every server may also ban from one).
Listing: `bans.view` lists every ban; without it, a user lists the bans of the servers they manage. Seeing IPs:
`players.view_ip`. Public pages never show bans or IPs.

---

## 8. Instances and mods

### 8.1 Layout

```
<data>\base\<id>\                     (or a registered external path) pristine install, files set read-only
<mods>\<mod>\<version>\               paths.mods, default <data>\mods: files\ (unpacked, read-only),
                                      mod.json, server.zip or client.zip when players download one
<instances>\<server-slug>\          paths.instances in hd2sm.toml, default <data>\instances
    game\                             HD2DS_SabreSquadron.exe + data (hard links + overlay copies)
    game\hd2sm_start.txt              generated per start
    instance.json                     manifest: the base as it was, every file → source, hash, link or copy
```

### 8.2 Building an instance (server must be stopped)

1. Create `game.new\`. For each base file: a hard link if the instances folder is on the same volume and
   the file system can link (checked by `doctor`), otherwise a copy. Each placed file is read again and
   compared with the base's manifest; if the base changed since it was scanned, the build stops and
   nothing changes. Files the server writes while it runs are **not taken from the base** at all (a base
   may hold them from an earlier run) and verify ignores them. Seen so far (live checks), in the game folder:
   - `log.txt`: the engine log, rewritten at each start.
   - `XDServer_<port>.txt`: its settings with the password, present while it runs, deleted on `quit`, left
     behind after a kill or crash.
   - `hd2sm_start.txt`: hd2sm's start script.
2. Apply each mod in the server's order. As built (4d): mod versions are kept unpacked and read-only in the
   mod library, already checked when they were added (§8.3), so they are linked like base files. Which source
   each path comes from is decided first (the last mod providing a path wins), so every path is placed once
   and nothing is ever written through a hard link. Files more than one mod provides are recorded as
   conflicts and shown on the Instance tab.
3. Swap `game.new` → `game` (renames; `game` becomes `game.old` until the new folder is in place, then
   `game.old` is deleted), write the manifest. A rename that Windows refuses because a file inside is in use
   is retried for 5 s (a virus scanner may hold a file the server just wrote); if it still fails, `game.new`
   is removed and the server's folder is as it was.
4. Read the instance's `mpmaplist.txt` and check every profile's rotation against it; missing maps are reported
   with the build and on the Instance tab. A rebuild from the admin site is a job: the server is stopped first
   if it runs and started again afterwards; starts are refused meanwhile.

Protection: base files carry the read-only attribute (shared by all links), so a DS that tries to modify a
linked file in place fails loudly instead of corrupting the base and every other instance. The real server
runs from read-only links (Phase 4b, `docs/04-live-check.md` run 6). Because the attribute belongs to the
file, not the link, old instances are deleted with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`
(Windows 10 1809 / Server 2019 or later), never by clearing the attribute. `verify` re-hashes an instance
against its manifest (drift detection). Vanilla servers get an instance with no mods.

The read-only attribute alone does not make a base immutable: anyone may clear it (owner's finding,
2026-11-13). A protected base's folder therefore also gets a permission entry, inherited by every file,
that denies Everyone write data, append data, delete and delete child (`hd2sm_win::files::deny_changes`,
`*S-1-1-0:(OI)(CI)(WD,AD,DE,DC)`). Permissions belong to the file, so the instances' links carry it too.
Tried on NTFS:
- refused: writing or appending through a link, writing, adding, deleting or renaming in the base;
- still working: reading, hashing, making links, and deleting an instance's links (its own folder
  grants deleting children).

`base add` and `base rescan` add it, and `base remove --unprotect` takes it off. `doctor` flags a
protected base without it.

Mod versions carry the same entry on their folder (`hd2sm_web::mods`):
- it goes on once a version is in place;
- it is lifted just before a version or a mod is deleted (no server uses it by then);
- `hd2sm run` adds it at start to versions added before it existed;
- `doctor` counts versions without it.

Tests use `hd2sm_win::testing::Scratch` (feature `testing`), a temporary folder that lifts these entries
before it deletes itself.

**DirectPlay's helper** (run 6): a hosting server starts `dpnsvr.exe` when none runs, and the helper inherits
the server's working directory, its game folder. The helper is shared by all DirectPlay programs and stays
until about 20 s after the last one leaves, so that server's instance could not be renamed or rebuilt while
any server ran. hd2sm starts the helper itself, from its own system folder, before each server launch
(unless one runs already); the servers then use that one.

### 8.3 Mod packages

- Uploaded zip (web, `mods.manage`) or a folder or zip at the host (`hd2sm mod add`). Metadata: name, version,
  description (Markdown), author, homepage, notes per version, what players need (nothing, the same files as
  `server.zip`, a `client.zip` of their own, or an https URL), SHA-256 and size of each file.
- Web uploads take two steps: the zip is streamed to `.uploads` (at most `[mods] max_upload_mb`, default
  1024), then a JSON request adds it as a version, unpacking and checking it in `.staging` before it is moved
  into place and recorded. Unused uploads are swept after a day.
- Every entry is checked before anything is written: relative, no `..`, no `:` (drives, alternate streams), no
  Windows device names, no trailing dot or space, no characters Windows refuses, at most 160 characters (the
  2004 server has no long-path support), no two paths that differ only in case, no links, no encryption.
  Stored, Deflate and Deflate64 entries are read.
- **Executable content** (`.exe .dll .asi .bat .cmd .com .cpl .ocx .sys .drv .msi .ps1 .psm1 .vbs .vbe .js
  .jse .wsf .hta .lnk`, or any file starting with `MZ`) is rejected from web uploads: a replaced DLL in an
  instance is code execution on the host. Such mods can only be added at the host, where the files are listed,
  stored with the version and written to the audit log. **Not `.scr`** (the plan's first list had it): the
  game's mission scripts use that extension (18,334 of CMP 2.4.8's files); a real screensaver starts with
  `MZ` and is caught by that.
- Zip-bomb guard: at most 100,000 files and 8 GiB, counted from the bytes actually unpacked, not from what the
  zip claims.

### 8.4 Ports

Each server reserves `port ..= port + 3` (game port and the `+3` query port; spike S5 confirms the full set).
Overlaps between servers are rejected; `doctor` also checks the OS for other processes on those ports and for
matching firewall rules.

**LAN servers** (`domain local`, for parity with spectre; `docs/04-live-check.md`, run 12). The server then
ignores `port` (also when `port` comes first) and hosts on UDP 31567, bound to the computer's LAN address,
and 31568. It answers no status query on any port, neither hd2sm's request nor GameSpy's text queries. So:
- **one LAN server per computer:** the store refuses a LAN profile as a server's active one, whether
  activated or saved, while another server's active profile is LAN;
- **watching:** the supervisor sees a LAN server hosting, and still up, when its process has UDP 31567
  open (`DsProcess::udp_ports`, the system's UDP table). The window check still catches hangs, and
  players come from the server's memory (known builds), so bans and kicks work. The map and other status
  details are unknown, and next map from the public site is refused;
- **firewall and doctor:** `setup` makes its firewall rule for 31567–31568, and `doctor` checks those
  ports;
- **import:** keeps a LAN server LAN, the first one only.

`check_profile` warns about all this.

---

## 9. Users, roles and permissions

### 9.1 Permissions

| Area | Permission | Scope |
|---|---|---|
| Installation | `install.settings`, `install.users`, `install.audit`, `install.base_installs`, `mods.manage`, `servers.create`, `servers.delete` | installation |
| Server | `server.view`, `server.control` (start/stop/restart/next map/restart round), `server.config` (profiles, rotation, announcements, schedules, watchdog), `server.instance` (mods, rebuild), `server.console` (raw console), `server.chat` (asay), `server.public` (description, visibility, self-service toggles), `server.logs`, `server.metrics` | server / all servers |
| Players | `players.kick`, `players.view_ip`, `bans.server.manage` | server / all servers |
| Moderation | `bans.global.manage`, `bans.view` | installation |

### 9.2 Built-in roles

| Role | Grants | Typical scope |
|---|---|---|
| Installation admin | everything | installation |
| Server admin | all `server.*`, `players.*`, `bans.server.manage` | one or more servers, or all servers |
| Server operator | `server.view/control/chat/logs/metrics`, `players.kick`, `bans.server.manage` | servers |
| Moderator | `bans.global.manage`, `bans.view`, `players.kick`, `players.view_ip`, `server.view` | all servers |
| Viewer | `server.view/logs/metrics` | servers or all servers |

A user can hold several assignments (e.g. server admin on #2 and #5, viewer on all). "All servers" covers
servers created later. Custom roles can come later; the check is always on permissions, never on role names.
Installation admin can only be assigned at installation scope, and moderator only at all-servers or
installation scope (its permissions are global); `hd2sm-core::rbac` rejects other combinations.

Guard rails: the last installation admin cannot be removed or demoted; nobody can grant a permission they do
not hold; role changes take effect on the next request; a server-scoped user cannot see other servers at all
(lists, events, metrics, SSE are filtered). SM's mapping on import: level 2 → installation admin; level 1 +
granted servers → server admin on those servers.

---

## 10. Admin web UI

All pages server-rendered (askama) with htmx for partial updates and SSE for live data; charts with uPlot.

**Built in step 2d (2026-11-12),** in `crates/hd2sm-web/src/pages`, `templates/` and `assets/`:
- **Pages:** sign-in (password, then TOTP), first-run setup, set-password, the own account (password, TOTP
  with a QR code, sessions), the dashboard, the server page, events, bans, users and roles (with sudo), and
  the audit log.
- **Reading and changing:** pages only read. Their forms and buttons send JSON to the API through our own
  `assets/admin.js`, so the API's checks and audit cover everything a page does. Pages show only the
  buttons the user's permissions allow and apply the API's visibility and IP rules.
- **Live parts:** htmx fragments refresh every 5–10 s until SSE arrives (2f).
- **CSP:** no inline script, style or event handler, so the strict policy of §12.2 stays unchanged. htmx
  runs with `allowEval: false`.
- **Not yet:** host tiles and charts (2f); profiles, rotation, announcements and schedules (2e); player
  history, whitelist, instance and public-page tabs (later phases).

- **Dashboard**: host tiles (CPU, RAM, disk, network) and a card per visible server: state, map, players,
  CPU, RAM, query RTT sparkline, uptime, restart-required badge, buttons allowed by the user's permissions.
- **Server** (tabs): *Overview* (live status; players with slot, team, score, ping and — with permission — IP;
  kick, ban, chat box; start/stop/restart/next map/restart round), *Metrics* (1 h / 24 h / 7 d / 90 d),
  *Profiles* (list, duplicate, activate, edit form showing which changes are hot and which need a restart),
  *Rotation* (catalogue from the instance; drag to reorder, shuffle, sort, add random N — spectre's tools),
  *Announcements*, *Schedules & watchdog*, *Bans* (server scope), *Whitelist & clan mode*, *Instance* (base,
  mods and order, rebuild, disk use, drift check), *Public page* (description, visibility, self-service
  toggles and thresholds), *Console* (raw command box with allow-list, history), *Events & logs* (filter, live
  tail).
- **Global**: Bans (all scopes; search; filter by status/scope/server; expiring soon; import), Player history,
  Mods, Base installs, Users & roles, Settings, Audit log, Doctor (prerequisites and port/firewall status,
  read-only).

---

## 11. Public site

Separate router, no session, read-only from snapshots, cached for 2–5 s.

- **`/` overview**: every *listed* server — name, status (online / starting / unresponsive / offline), map and
  style, players/max, password lock, "modded" badge, `ip:port` with copy button, uptime. Refreshes itself
  every 10 s (works without JS on reload).
- **`/s/<slug>` server page**: description (Markdown, sanitised with `ammonia`), address, current map, map
  rotation with current and next highlighted, players (name, team, score, deaths, ping — never IPs), team
  scores, rules summary, 24 h player-count chart, **required mods with download links** (version, size,
  SHA-256, install notes), and the **maintenance box**.
- **`/api/public/servers[/<slug>]`**: the same data as JSON (CORS open for GET) for community sites and bots.
- **Mod downloads** `/mods/<mod>/<version>/download`: streamed with `Content-Disposition`, ETag, rate limits;
  external URLs are shown as links instead.
- Visibility per server: *listed*, *unlisted* (page by link only), *hidden*.

### 11.1 Self-service actions

Both are `POST`s, toggleable per server, and the backend re-checks every condition at request time — the page
only explains why a button is disabled.

| Action | Allowed only when | Then |
|---|---|---|
| **Restart server** | desired state is Running (the public can never start a server an admin stopped) **and** the server is Unresponsive for ≥ the threshold (default 60 s) or Crashed/Failed; not starting; not in a maintenance window; server cooldown passed (default 15 min since the last public restart); per-IP limit (default 3/h) | queue `Restart { initiator: Public }`; page shows progress from the SSE snapshot |
| **Load next map** | state Running; a **fresh** query (taken during the request) shows 0 players **and** the player table (if available) is empty; current map has run ≥ 60 s; server cooldown (default 2 min); per-IP limit | queue `NextMap`; confirm success by watching the map name change; report the new map |

Anti-abuse: `Origin` must match the configured public origin; each form carries an HMAC-signed token (server
id + time, 10 min) to stop cross-site auto-submits; `tower_governor` limits per IP and globally; optional
CAPTCHA provider hook (off by default). Every public action writes `public_actions` + `audit_log` (IP hashed
with a rotating salt, retention configurable) and an admin-visible event.

---

## 12. Security design

### 12.1 Threat model (short)

| Actor | Can reach | Main threats | Key controls |
|---|---|---|---|
| Anonymous internet user | public listener | DoS via page views, griefing via self-service actions, scraping player data | snapshot-only reads, rate limits, gated actions + cooldowns, no IPs/bans on public pages |
| Player in game | DS only | name tricks (spoofing, quotes/spaces in names) | kick by slot, validated console lines, ban limitations documented |
| Server-scoped admin | admin listener | seeing/affecting other servers, escalating to host | RBAC on every route and SSE stream, no arbitrary paths/exes, console keyword allow-list |
| Stolen admin credentials | admin listener | full takeover | Argon2id, TOTP (required for installation admins by default), login throttling, sudo re-auth for sensitive actions, session list + revoke, audit log |
| Local user on the host | files | reading secrets | data dir ACLs, DPAPI-encrypted secrets, no passwords in logs |

### 12.2 Controls checklist

The review of these controls in step 6j, with its findings, fixes and what stays open, is
[08](08-security-review.md).

- TLS on the admin listener always (self-signed generated on first run, or provided cert, or ACME); plain
  HTTP only when bound to loopback behind a reverse proxy. HSTS on admin. Public listener may be HTTP or HTTPS.
- Separate listeners for admin and public by default (admin can be firewalled or bound to a VPN address);
  optional admin IP allow-list; `X-Forwarded-For` honoured only from configured trusted proxies.
- Cookies `__Host-` prefixed, `Secure`, `HttpOnly`, `SameSite=Strict`; session id 256-bit random, stored
  hashed; idle 30 min / absolute 12 h; rotated on login and privilege change.
- CSRF token on every state-changing admin request (htmx header) plus `Origin` check.
- Headers: CSP `default-src 'self'` with no inline script, `frame-ancestors 'none'`, `nosniff`,
  `Referrer-Policy: same-origin`.
- Login: generic errors, per-IP and per-account throttling with backoff, failed attempts audited **without**
  the password (SM logged it).
- First run: no default account (SM shipped `Admin` with an empty password). A one-time setup token is
  printed to the console and written to an ACL'd file; it expires after 1 hour. `hd2sm user create --admin`
  as the CLI alternative.

- Process: the manager runs as a dedicated low-privilege Windows account; elevated changes (DirectPlay,
  registry, hosts file, firewall) are only done by `hd2sm setup` run by a host administrator, never from the
  web UI (spectre did this via UAC from its GUI).
- Only hash-allow-listed exes are launched; instance paths are generated; uploads are validated (§8.3).
- `#![forbid(unsafe_code)]` everywhere except `hd2sm-win`; `cargo deny` / `cargo audit` in CI; fuzzing of all
  parsers; an external review before exposing the admin listener to the internet.
- Licence hygiene: `cargo deny` licence allow-list limited to permissive licences compatible with
  MIT OR Apache-2.0 (no GPL/AGPL dependencies); vendored web assets (htmx, uPlot) have their licences checked
  and their notices shipped with the binary. Done in 2d: htmx 2.0.11 (0BSD) and uPlot 1.6.32 (MIT) in
  `crates/hd2sm-web/assets/vendor`, with their sources, integrity hashes and SHA-256s in its README. The
  licence texts are served at `/admin/assets/licenses.txt`.

**Implemented in step 2b (2026-11-11):**
- **Sessions:** `__Host-hd2sm_session` cookie and session timeouts as above. A new session id comes after
  the TOTP code, a password or TOTP change, and sudo.
- **Requests:** an `X-CSRF-Token` header on every change. The `Origin` check refuses changes whose
  `Origin` (or `Sec-Fetch-Site`) names another site; login is included. Bodies are JSON only, at most
  64 KiB.
- **Headers:** CSP, `nosniff`, `X-Frame-Options`, `Referrer-Policy`, COOP/CORP and `Cache-Control:
  no-store` on every answer.
- **Sign-in:** generic failures with an equal-time dummy check. Throttling per address and per username
  (5 free attempts, then 1 min doubling to 1 h, `Retry-After`). Failures are audited with the reason only.
- **TOTP:** each code works once. Installation admins must enrol before anything else
  (`[admin] require_totp_for_admins`, default on).
- **Sudo:** the password (and code) again, valid 10 minutes, for user management.
- **First run:** the setup token is written to `data\setup-token.txt` and the console only, never the log.
  The file is deleted once setup is done.

**Implemented in step 2c (2026-11-11):**
- **Own listener:** the admin site has its own listener, `[admin] bind`, separate from the loopback control
  API.
- **Default address:** `127.0.0.1:8443`. Opening it to other machines is a deliberate `bind = "0.0.0.0:8443"`
  plus a firewall rule, in keeping with the external review planned before internet exposure.
- **TLS** (rustls with *ring*; TLS 1.2 and 1.3; ALPN `h2` and `http/1.1`), with `[admin] tls` as one of:
  - `self-signed` (default): made on first run for `localhost`, the loopback addresses, the computer name
    and `[admin] hostnames`. Kept in `data\tls`: the certificate as PEM (to import as trusted), the key
    sealed with DPAPI, and its names and expiry. Valid two years, remade 30 days before expiry or when a
    configured name is missing.
  - `files`: a provided PEM chain and key, for example from win-acme or a CA.
  - `off`: refused unless bound to loopback, for a reverse proxy that does HTTPS.
- **Certificate checks:** the certificate is checked hourly and swapped in without a restart when it
  changes. Its SHA-256 fingerprint is logged at start, so the self-signed one can be checked against the
  browser's warning.
- **HSTS:** on by default with TLS (one year). Browsers ignore it while they show a certificate warning, so
  it takes effect once the certificate is trusted.
- **Clients:** `[admin] allow_ips` (addresses or ranges) refuses others before any route runs.
  `[admin] trusted_proxies` makes `X-Forwarded-For` believed from those peers only, read from the right,
  skipping trusted hops. The resolved address feeds throttling, the allow-list and the audit log.
- **Startup:** a taken port or an unusable certificate stops `hd2sm run` at start.
- **ACME:** later (§15). It needs a public name and an open port 80 or 443.
- **ACLs** (step 6h): `hd2sm setup --apply` gives the data folder (and the instances and mod folders when outside it) a protected DACL for SYSTEM, Administrators and hd2sm's account; `doctor` checks it.

---

## 13. HTTP surface (sketch)

**Implemented in step 2b** (the route table with permissions is at the top of
`crates/hd2sm-web/src/admin/mod.rs`). Since 2c it is served on its own HTTPS listener. JSON under
`/admin/api` for:
- signing in: `login`, `login/totp`, `logout`;
- first-run `setup`;
- `set-password` links;
- the own account: `me`, `me/password`, `me/totp…`, `me/sessions…`;
- `sudo`;
- servers: list, show, start, stop, restart, next map, restart round, chat, console, players, kick, events;
- `events`, bans, users, `audit`.

Servers are addressed by their URL name (`{slug}`) rather than the numeric id, like the CLI and the
loopback API. Chat is `…/chat` (not `/asay`). Step 2e added the configuration routes: profiles, maps,
settings, `PATCH` of name and appeal hint, announcements, watchdog and schedules (table at the top of
`crates/hd2sm-web/src/admin/config.rs`).

Step 2f added the event stream, metrics and doctor routes; step 3a the player history
(`GET /admin/api/players`, `GET /admin/api/players/aliases`; table at the top of
`crates/hd2sm-web/src/admin/players.rs`).

Since 6e the site creates servers (from a base install), changes a stopped server's port and deletes
servers; the exe and a server's own game folder stay with the CLI.

The sketch:

| Method & path | Permission |
|---|---|
| `POST /admin/login`, `/admin/login/totp`, `/admin/logout` | — |
| `GET /admin/api/stream` (SSE: snapshots, events, metric points — filtered by scope) | `server.view` per server |
| `GET/POST /admin/api/servers`, `GET/PATCH/DELETE /admin/api/servers/{id}` | view / `servers.create` / `server.config` / `servers.delete` |
| `POST /admin/api/servers/{id}/{start,stop,restart,next-map,restart-round}` | `server.control` |
| `POST /admin/api/servers/{id}/console`, `/asay` | `server.console`, `server.chat` |
| `GET /admin/api/servers/{id}/players`, `POST …/players/{slot}/kick` | `server.view` (+`players.view_ip` for IPs), `players.kick` |
| `GET /admin/api/servers/{id}/metrics?range=`, `…/events` | `server.metrics`, `server.logs` |
| `…/servers/{id}/profiles[/{pid}][/activate,/duplicate]` | `server.config` |
| `GET/POST/PATCH /admin/api/bans`, `POST /admin/api/bans/{id}/revoke` | `bans.view` / scope-dependent manage |
| `/admin/api/mods…`, `/admin/api/base-installs…`, `…/servers/{id}/instance[/rebuild,/verify]` | `mods.manage`, `install.base_installs`, `server.instance` |
| `/admin/api/users…`, `/admin/api/roles…`, `/admin/api/settings`, `/admin/api/audit`, `/admin/api/doctor` | `install.*` |

Public: `GET /`, `GET /s/{slug}`, `GET /api/public/servers[/{slug}]`, `GET /mods/{mod}/{ver}/download`,
`POST /s/{slug}/actions/restart`, `POST /s/{slug}/actions/next-map`, `GET /events` (public SSE, coarse).

---

## 14. Operations

- **Install**: unpack the release zip (6k; the operator guide is `docs/07-operator-guide.md`), copy
  `hd2sm.example.toml` to `hd2sm.toml`; `hd2sm setup` lists what the host needs and `hd2sm setup
  --apply` (elevated) makes it: DirectPlay feature, DirectPlay `IPAddressFamilySettings`, GameSpy hosts
  entries (`[setup] gamespy_host`), firewall rules, folder ACLs (step 6h); `hd2sm doctor` to verify.
  **Spike S1: the servers crash in session 0**, so `hd2sm` and its servers run in an interactive session:
  an auto-logon user whose logon starts `hd2sm run` (`hd2sm autostart install`, step 6i). A Windows service would need a helper in that session,
  since only a process in the same session can type into the servers' windows.
- **Config file** (`hd2sm.toml`): listeners (`public.bind`, `admin.bind`, TLS mode/paths/ACME domains,
  `admin.allow_ips`, `trusted_proxies`), `paths.data`, logging level. Everything else is in the database and
  edited in the UI. As built (2c): `[paths]`, `[api] bind` (loopback only), `[admin]` (`bind`, `tls`,
  `hostnames`, `cert`, `key`, `hsts`, `allow_ips`, `trusted_proxies`, `require_totp_for_admins`,
  `extra_origins`) and `[log]`, documented at the top of `crates/hd2sm/src/config.rs`.
- **Logs**: `tracing` text to the terminal and to daily rolling files (`<data>/logs/hd2sm.<date>.log`, 30
  kept; SM's daily files, spectre's rotation); level from `hd2sm.toml` or `RUST_LOG`. Events and audit in
  SQLite, viewable in the UI (`hd2sm events` until then).
- **Backups**: `hd2sm backup` (SQLite online backup + config + mod/base manifests), scheduled daily with
  retention; automatic backup before each schema migration. *As built (6a):* zips with a manifest in
  `<data>\backups` (daily at `[backup] daily_at`, the newest `keep` kept; by hand; before a schema
  update; before a restore), `hd2sm backup list`, `hd2sm restore <file> [--with-config]` with `run`
  stopped, and `hd2sm stop` for a running `run`. The base, instance and mod records are in the database;
  the mod files and game folders themselves are not backed up.
- **Upgrade**: replace the exe; migrations run at start; running DS processes are re-adopted.
- **Legacy import**: `hd2sm import servermanager <config.txt>` (Windows-1252) and
  `hd2sm import spectre <hd2_server_config.json>` with `--dry-run`: servers, profiles, announcements, bans,
  whitelists, users (accounts created without passwords, each gets a one-time set-password link). The exe
  directory from the old config can be registered as a base install. As built (3d): the formats are in
  [06](06-legacy-formats.md); imported servers run from the old exe folder until Phase 4 gives them
  instances.

### 14.1 What Phase 1 ships (implemented 2026-11-11)

Until the admin UI exists, the manager is driven from the host's command line and a loopback JSON API.

- **`hd2sm.toml`** (optional; missing means defaults): `[paths] data` (default `data` next to the file),
  `exe_profiles` (extra builds, relative to the data folder); `[api] bind` (loopback only, default
  `127.0.0.1:8730`); `[log] level`. Unknown keys are errors.
- **`hd2sm run`**: supervises every stored server in the foreground and serves the API until Ctrl+C.
  Stopping hd2sm (Ctrl+C or a crash) leaves the game servers running; the next `run` takes them over from
  the stored process records.
- **The store is the source of truth.** A reconciler compares each stored server with what its actor was last
  given and sends only the difference; it runs every 5 s, so store edits made by the CLI while `run` is
  running are picked up within seconds (bans within 30 s), and right after each API change. Changes to the
  port, exe or game folder mark the server `settings_need_restart` instead of restarting it.
- **CLI** (works with or without a running `run`): `server add|list|start|stop|remove`,
  `profile template|set|list|activate` (TOML files, checked by the game-rule checks; passwords sealed),
  `ban add|list|revoke` (`--ip` address/CIDR/wildcard, `--name` with `--contains`, `--match-all`,
  `--server`, `--minutes|--hours|--days`), `events [server]`, `backup [--out]`. `doctor`, `setup`,
  `service`, `user` and `import` say which phase brings them.
- **Loopback API** (`crates/hd2sm/src/api.rs` lists the routes): server snapshots (state, status reply,
  slots, CPU and memory), start/stop/restart (stored), next map, restart round, kick, chat, vetted console
  lines, the event log, and ban list/create/revoke. The `Host` header must name the loopback listener and
  every POST needs `X-Hd2sm-Request`, so web pages in a browser on the host cannot drive it (no CORS
  preflight is ever approved). Commands typed into the game return 409 unless the server is up, rather than
  being accepted and dropped.
- **Event recorder**: every supervisor event goes to the event log (kind plus JSON fields) and the log file;
  process starts and exits keep the takeover records current; kicks count as ban hits.

---

## 15. Later / optional

Console output capture (if S7 succeeds); hot rotation edits; clan reserved slots; custom roles; OIDC / Discord
sign-in; Discord webhook notifications; player-facing vote-to-change-map; multi-host "agent" mode (the
`DsHost` trait already separates the supervisor from the Windows layer, so an agent could expose it over mTLS).

---

## 16. Testing

- **Unit** (`hd2sm-core`, any OS): start-script golden files (checked against what spectre/SM would emit for
  the same profiles), hot-diff classification table, console tokenizer incl. injection cases (`"` in values,
  several commands per line), game clamps, `mpmaplist.txt` parser, ban matcher (name/IP/CIDR/Any/All,
  expiry edges with a fake clock), RBAC: an exhaustive role × permission × scope table, schedule maths.
- **Fuzz**: query reply parser, `mpmaplist.txt` parser, console tokenizer, legacy config parser, zip validator.
- **Integration** (Windows CI) with `tools/fake-ds`. Done for the host layer (`tools/fake-ds/tests/win_host.rs`):
  launch with the start script, console window found and retitled, typed lines arrive, player table read
  from process memory, status query, kick by slot, `asay`, `nextmap`, process counters, adoption (and refusal
  of a stale record or exited process), hang detected through the window, terminate, crash exit code,
  unknown build left unread. Supervisor: actor tests against the mock host on tokio's paused clock (start/
  confirm/stop, crash backoff and crash loop, start timeouts, unresponsive and runaway-CPU restarts, live vs
  restart-required profile changes, ban kicks by slot and by name with expiry, announcements, scheduled
  restart countdown, adoption, admin commands) and `tools/fake-ds/tests/supervisor.rs` end to end (start,
  IP-ban kick through real process memory, crash → watchdog restart, graceful stop). Still to come:
  public next-map gating, adoption across a real hd2sm restart (store-backed), instance build (hard links,
  overlay conflicts, read-only protection, atomic swap).
- **Web**: route × role → expected status table for every admin route; CSRF, session expiry, login throttling;
  public action gating and cooldowns; no IPs in any public response.
- **Real DS acceptance**: a checklist run on a real host per phase, recorded as *verified on a real DS* vs
  *tested against fake-ds only* — the docs never claim the former without the run.

---

## 17. Roadmap

Sizes are rough single-developer estimates (S ≈ 1 week, M ≈ 2–3 weeks, L ≈ 4+ weeks).

### Phase 0 — Verification spikes (S–M), on a real Windows host with the real DS

| Spike | Question | Decides |
|---|---|---|
| S1 ✔ ([05](05-spikes.md)) | Does `HD2DS_SabreSquadron.exe` start, host and answer queries when launched from a Windows service (session 0)? From a scheduled task with no logged-on user? | Service vs interactive-session deployment |
| S2 ✔ ([05](05-spikes.md)) | Which files does the DS create/modify during start, play, map change, shutdown? (Process Monitor) | Link-vs-copy list per exe profile |
| S3 ✔ ([05](05-spikes.md)) | Does a hard-linked copy of the game folder run independently of the original path and registry? Two copies with different mods at once? | Instance design (§8) |
| S4 ✔ ([03](03-spike-s4-player-table.md)) | SHA-256 of each DS build in use; is the player table at `0x009D6A4C + 4` (32 × 196, IP +4, name +8) correct for `HD2DS_SabreSquadron.exe` and for `HD2DS.exe`, and what is each exe's image base (→ `pointer_rva`)? (Ghidra on the DS exe; SM's `listplayers` note at `0x007A293A`) — **answered statically, see [03](03-spike-s4-player-table.md); runtime read pending** | Exe profile entries (built into `hd2sm-win`) |
| S5 ✔ ([05](05-spikes.md)) | Which ports does one DS use (game port, `+3` query, others)? Minimum spacing between two servers? | Port reservation rule |
| S6 ✔ ([05](05-spikes.md)) | Typed console: max line length; non-ASCII; ~~does `kickplayer <n>` use the memory slot index~~ (yes: S4 and the live check); `kickplayer <name>` with spaces/quotes (exact, case-sensitive name works; quoting untested); ~~does `nextmap` work on an empty server and advance the rotation~~ (yes, live check); ~~visible `asay` length~~ (44 characters seen, live check); do `mapname`/`removemap` work while running? | Console builder limits, hot rotation |
| S7 ✔ ([05](05-spikes.md)) | Can console output be read (window text or the console line buffer via `ReadProcessMemory`)? | Output capture feature |
| S8 ✔ ([05](05-spikes.md)) | Capture real query replies (empty, busy, coop, password) | Parser fixtures |
| S9 ✔ ([05](05-spikes.md)) | What does a hung DS look like (query silence, CPU, window not responding)? | Hang detector defaults |

Exit: findings written up in `docs/`, exe profile table committed, deployment mode chosen.

Progress (2026-11-11): **S4 answered statically** ([03-spike-s4-player-table.md](03-spike-s4-player-table.md)).
There are three builds on the host (Sabre Squadron, HD2DS, an LAA copy), all with the same addresses. The
reference address is right but the table is a vector with an end pointer, a 52-byte name and an id field.
The built-in profiles are committed in `hd2sm-win`. Left for S4: one runtime read with a game client
connected, planned with parts of S6, S2, S7 and the real-server acceptance runs in
[04-live-check.md](04-live-check.md).
- **Run 1 of the live check** (Part A, no client) confirmed on the real server:
  - the load address and the pointers;
  - that 32 records are reserved once it hosts;
  - that typing works and `quit` exits with code 1.
- It also found three things:
  - `domain local` ignores `port`, hosts on 31567 and has no status query, so hd2sm rejects it now (§8.4);
  - the server writes `log.txt` and `XDServer_<port>.txt` (with the password) into its folder (§8.2,
    §18);
  - out-of-range `kickplayer` does not crash a hosting server but acts on unrelated memory.
- **Run 2** (internet mode, publicly listed with a password, by agreement) passed the rest of Part A:
  - hosting in 7–8 s;
  - the build is recognised through hd2sm;
  - API restart, kill → watchdog restart, and takeover all work;
  - the server uses all four ports `port..port+3`, with the query on +3 (S5).
- It exposed a start-script race in the supervisor, now fixed with a regression test.
- **Run 3** (Part B, a player joined from this PC) confirmed the S4 record at runtime and answered part of
  S6:
  - `listplayers` numbering = slot;
  - kick by slot lands in about 6 s;
  - kick by name is exact and case-sensitive;
  - about 44 characters of `asay` are visible;
  - `nextmap` works on an empty server and advances the rotation.

  It also showed:
  - +0x3C marks a player as in the game (0 while loading);
  - **a kick sent while the player is still loading does nothing and crashed the client** in the test.
    Ban enforcement now waits for that flag (§6.4), and a retest with the client passed: deferred while
    loading, message and kick once in, client fine, one hit.
  - S2 data point: the server only adds `log.txt` (and `XDServer_<port>.txt` while running) to its
    folder; it modified no existing file.
- **S1, S2, S3, S5, S6, S7, S8, S9 answered** (2026-11-11, [05-spikes.md](05-spikes.md)):
  - **S1:** servers crash in session 0; they need an interactive session (§14).
  - **S2:** they write only `log.txt` and `XDServer_<port>.txt` in their folder, and read the CD key from the
    registry.
  - **S3:** hard-linked instances run side by side, including a modded one, and stay independent.
  - **S5:** a block of 4 ports; a server whose ports are taken moves its query port, so replies are now
    checked by `hostport`.
  - **S6:** typed lines are cut at 49 characters, now enforced. Start-script lines over about 108 crash the
    server. Negative numbers and quoted names with spaces work. `removemap` does nothing while running.
  - **S7:** console output is readable from memory.
  - **S8:** three real replies are parser fixtures.
  - **S9:** a frozen server is caught by the window-hung check, back up in about 50 s.
- Still open:
  - a port-block check in `doctor`;
  - using the console output;
  - a spinning-hang test;
  - running `HD2DS.exe`.

Phase 0 exit: findings are written up (03–05), the exe profile table is committed, and the deployment mode is
chosen (an interactive auto-logon session, §14).

### Phase 1 — Headless backend with parity (L)

Workspace scaffold; `hd2sm-core` types/validation/script/diff/tokenizer/mpmaplist; `hd2sm-query`;
`hd2sm-win` launch/adopt/stop/console writer/player table/metrics; supervisor actors with the state machine,
watchdog (crash, hang, CPU), start confirmation and retries, announcements, scheduled restarts with countdown,
enforcement of IP bans (legacy-style, to keep parity early); SQLite store; CLI and a loopback-only JSON API for
control; `fake-ds`.
*Done when*: parity rows #1–14, #17, #21–22, #25 pass against fake-ds **and** start/stop/crash/restart pass on
a real DS.

Progress (2026-11-11): done — scaffold, `hd2sm-core`, `hd2sm-query`, `hd2sm-win` (+ mock), `fake-ds`,
`hd2sm-supervisor` (actor tests on paused time, plus an end-to-end test supervisor → `WinHost` → UDP query →
fake-ds), `hd2sm-store` (servers, profiles with sealed passwords, process records, events, bans, settings,
backups; DPAPI sealer), and the `hd2sm` binary (§14.1): `run` with the store ↔ supervisor reconciler, event
recorder and ban refresh, the loopback JSON API, the CLI, and rolling log files (#25). Smoke-tested by hand
with fake-ds as the game server: start through the CLI, API commands typed into the game, takeover by a
second `run` after the first was killed, graceful stop. Not yet exercised: the Ctrl+C path of `run` (the
shutdown it triggers is covered by tests).

**Real-server acceptance passed** (live check run 2, [04](04-live-check.md)): start, graceful stop,
restart, crash → watchdog restart, and takeover, on the 2004-10-18 Sabre Squadron server.

With a player (run 3): player IPs read, admin kicks by slot and name, and IP and name bans all work. Kicks
during loading did nothing and crashed the test client, so ban enforcement and admin slot kicks now **wait
until the player is in the game** (§6.4). Tested against fake-ds, which now models loading players, and
retested with the game client (live check run 4). Left: the remaining Phase 0 spikes and parity rows not
yet exercised on the real server.

### Phase 2 — Security foundation and admin UI (L)

TLS listeners, first-run bootstrap, accounts/sessions/CSRF/TOTP/throttling, RBAC + built-in roles, audit log;
admin pages: dashboard with live metrics and charts, server overview/control, profiles and rotation editor,
announcements, schedules/watchdog, events/logs, users & roles, settings, doctor; metric rollups.
*Done when*: route × role tests green; a server-scoped admin cannot see or act on other servers; charts live.

**Done 2026-11-12** (all three conditions hold; see the steps). Not covered by tests: the Ctrl+C path of
`hd2sm run` (the last metric buckets are flushed there), mouse input in the browser on the configuration
pages, and browsers other than the app's built-in one.

Steps:

| Step | Contents | State |
|---|---|---|
| 2a Accounts | Store schema 2 (users, role assignments, sessions, one-time tokens, audit log; last-admin guard). `hd2sm-web::auth`: Argon2id hashing with a length-only policy (12–128) and a timing-equal dummy check, 256-bit tokens kept as SHA-256, TOTP (RFC 6238, ±1 step, returns the step so a code works once), login throttle (5 free attempts per 15 min, then 1 min doubling to 1 h, per IP and per username). `hd2sm user create/list/roles/link/disable/enable/delete`, with roles as `ROLE[@SERVER]`, one-time set-password links (24 h) and every change audited as `host`/`cli`. | **done 2026-11-11** |
| 2b Admin API | JSON admin API in `hd2sm-web::admin` (§12.2, §13): sign-in with password then TOTP, `__Host-` session cookie (idle 30 min, absolute 12 h, new id on each privilege change), CSRF token and `Origin` check, security headers, first-run setup token (console + `data\setup-token.txt`), set-password links, TOTP enrolment, sudo for user management, RBAC on every route with servers the user may not see answering 404 and IPs left out without `players.view_ip`, audit entries for every change. A `Backend` trait between the web layer and the daemon; the loopback control API now shares its server and ban actions (`hd2sm-web::control`). `hd2sm run` serves both on the loopback listener. Tests: a route × role matrix (all 46 route cases × 7 roles, each on a fresh installation, also checking that refused calls change and audit nothing) and 8 scenario tests; smoke-tested with `hd2sm run` and a script (setup, sign-in, TOTP enrolment, code replay refused, sudo, audit, cross-site refusal). Pages for setup and set-password come with 2d. | **done 2026-11-11** |
| 2c Listeners | The admin site on its own HTTPS listener (§12.2): `[admin]` config (`bind`, `tls` = `self-signed` / `files` / `off`, `hostnames`, `cert`, `key`, `hsts`, `allow_ips`, `trusted_proxies`); self-signed certificate made on first run with its key sealed by DPAPI, checked hourly and swapped without a restart; `X-Forwarded-For` from trusted proxies only; IP allow-list; ports and certificate checked at start. Tests: certificate making, renewal and provided files; proxy address resolution; config validation; HTTPS end to end on a socket (trusted client over HTTP/1.1 and h2, untrusting client refused, plain HTTP gets no answer, allow-list). Smoke-tested with `hd2sm run`: TLS 1.3 with h2, served fingerprint matches the logged one, key not stored in the clear, setup, sign-in and TOTP over HTTPS, same certificate after a restart, a second instance refused on the taken port. Not tried: `files` and `off` modes in the running binary, the hourly swap, a real proxy, a browser. | **done 2026-11-11** |
| 2d Admin pages | askama + htmx pages (§10): sign-in and TOTP step, first-run setup, set-password, own account (password, TOTP enrolment with a QR code, sessions), dashboard, server page (live status, players with kick, chat, console, events), events, bans (list, filter, ban, lift), users and roles (sudo, role grid, links, disable, reset TOTP, delete), audit log. Pages only read; forms post JSON to the API (`assets/admin.js`). htmx and uPlot vendored with the owner's agreement. Role text `ROLE@SERVER` shared by CLI, API and pages (`hd2sm-web::roles`). Fixed on the way: `restart` of an unsupervised server no longer sets it to run before refusing. Tests: pages × 7 roles (status, buttons, IPs, nav), CSP compliance of every page, escaping, pending-step redirects, assets with ETag. Tried in a browser against `hd2sm run` with fake-ds as the game server: setup, sign-in, TOTP enrolment, dashboard, next map, chat, refused console line, sudo, creating a user and setting its password through the link, the operator's restricted view, a server ban. | **done 2026-11-12** |
| 2e Configuration pages | Configuration API (`hd2sm-web::admin::config`, `server.config`): profiles (list, create, edit, activate, duplicate, delete; rules check, errors refuse and warnings come back; rotation checked against `mpmaplist.txt`; saving or activating the profile a running server uses reports which changes went in live and which wait for a restart), game passwords never shown (empty keeps, `remove_*` clears), map catalogue, name and appeal hint, announcements, restart schedules, watchdog limits; port, exe and folder stay with the CLI. Pages: Profiles and Settings tabs, a profile editor with a map rotation editor in `admin.js` (catalogue by style, add, random without repeats, move, sort, shuffle), announcement, schedule and watchdog forms. Tests: matrix now 74 routes × 7 roles, 5 configuration scenarios, page tests per role. Tried in the browser against `hd2sm run` with fake-ds and a copy of the real `mpmaplist.txt` (47 maps): a live change reached the server (players 32 → 12), the rotation change was flagged as needing a restart, announcements, a schedule and the watchdog saved. The pane was hidden, so the editor was driven with synthetic clicks. | **done 2026-11-12** |
| 2f Metrics | Metric series (`hd2sm-core::metrics`: an hour of 5 s points in memory, minute and quarter-hour rollups with average and maximum; store schema 3, one `metrics` table with a resolution column, kept 7 and 90 days, purged hourly); host sampler (`hd2sm-win::host_metrics`, sysinfo: CPU, memory, data-volume free space, network, hd2sm's own CPU and memory); server values from snapshots (up, players, slots, query time, CPU, memory); `hd2sm-web::live` hub fed every 5 s by `hd2sm run`, with supervisor events. Scoped event stream `GET /admin/api/stream` (metric points per `server.metrics`, server events per `server.logs`, session and roles checked again at every sample, `signed_out` when the session ends); history `…/metrics?range=1h\|24h\|7d\|90d` as columns. Pages: host tiles and charts on the dashboard, a History panel on the server page (uPlot, live on the 1-hour range), fragments refreshed by the stream with slow polling as a fallback. Doctor (`hd2sm doctor`, `GET /admin/api/doctor`, Doctor page; read-only): Windows session, DirectPlay and its IPv4 setting per exe, CD key present, GameSpy hosts entries, data folder, admin address and certificate, and per server its folder, build (by hash), map list, profile and UDP ports. Firewall rules are not checked yet (Phase 6, with `hd2sm setup`). Prometheus export not done. Tests: rollups, store, sampler, stream scoping and sign-out, history, doctor, pages per role; matrix 77 routes. Tried in the browser against `hd2sm run` with fake-ds: tiles and charts live, 24 h range from stored rollups, an event refreshing the event list within seconds, the Doctor page. | **done 2026-11-12** |

### Phase 3 — Players and bans (M)

Player list (slots + query), kick, chat, player history; the new ban model (global/server, name and/or IP,
Any/All, reason, expiry, revoke, extend) with expiry timers; whitelist; clan mode; ban import; legacy config
importers.
*Done when*: name-only, IP-only and combined bans kick on a real DS; a 2-minute ban lifts on its own; names
with spaces are kicked correctly. **Done 2026-11-12** (3e).

Steps:

| Step | Contents | State |
|---|---|---|
| 3a Player history | Store schema 4: `player_sessions` (one row per visit: server, name and its ban-style key, IP, slot, joined, left, how it ended, the ban it was kicked for), indexed by name, IP, time and open visits; search by part of a name or a whole IP, paging, aliases (the names and IPs linked to a name through the IPs it used), purge of visits that ended over 90 days ago (hourly, in `hd2sm run`). The recorder in `hd2sm run` opens a visit on a join (a repeated join keeps the open one), marks it on the first kick (the visit ends when the player is gone, since a kick can fail), ends it on a leave, closes every open visit of a server when its process exits, and closes visits left open by a previous run when hd2sm starts (as "unknown"). API: `GET /admin/api/players?search=&server=&before=&limit=` (visits on the servers the user can see; IPs only with `players.view_ip`; an IP search only looks where the user sees IPs) and `GET /admin/api/players/aliases?name=` (`players.view_ip`, on those servers). Pages: Players (search, server filter, older visits, "other names", how each visit ended); a Ban… link on the live player list, the history and the alias list opens the bans page with the form filled in (name, the IP where the user sees it, the server); `/admin/bans?ban_name=&ban_ip=&ban_server=`. Tests: store, recorder against the mock host (joins, leaves, kick then leave, server stop, restart), API scoping, pages per role; matrix 84 routes. Tried in the browser against `hd2sm run` with fake-ds and an exe profile for it: visits with slots and IPs, the restart closing an open visit, aliases through a shared IP, a ban from the pre-filled form kicking the player and the visit ending "kicked (ban #2)", a server stop ending the last visit. | **done 2026-11-12** |
| 3b Ban workflow | Core: `Ban::extend` (from the current end, or from now for an expired ban, which makes it active again) and `Ban::make_permanent`; `COMMON_REASONS`. Store schema 5: `bans.expiry_noted`, set once per ended timed ban (bans already ended when the migration runs count as noted; changing the end clears it); `note_expired_bans`, an `ends_by` filter (soonest first), `ban_reasons` (most used, imported ones left out). `hd2sm run` writes a `ban_expired` event (on the ban's server, or installation-wide) within one 5-second tick of the end and reloads the bans; the matcher already stops at the exact end. API: `POST /admin/api/bans/{id}/extend` `{minutes}` (1 minute to 10 years) and `…/permanent`, with the same rights as revoking, audited; `status=expiring` (active, ending within 24 hours); `until` on new bans (RFC 3339 or the host's local date and time; wins over `minutes`). CLI: `hd2sm ban extend <id> --minutes/--hours/--days`, `hd2sm ban permanent <id>`, `ban add --until`, `ban list --status expiring`. Bans page: Extend (+1 hour to +30 days) and Permanent on active timed bans the user manages, an "ending within a day" filter, a reason picker (common reasons, then those in use) and an end date and time field. Tests: core, store, a 2-minute ban lifting on its own against the mock host (event once, no kick after), API and page, matrix 91 routes. Tried in the browser against `hd2sm run`: a ban ending at a local time chosen in the form, Extend, Permanent, the expiring filter, and the `ban_expired` event written at the ban's end. | **done 2026-11-12** |
| 3c Whitelist and clan mode | Core `access`: whitelist entries (a whole name or a part such as a clan tag, and/or an IP range; with both, both must match), `ClanMode` (tag, side, warning time 10–300 s, default 30), `KickRule` (ban, whitelist, clan), the in-game messages. The profile gained `whitelist_only` and `clan` (both applied at once, nothing typed; the rules check refuses a bad tag and warns in cooperative games). Store schema 6: a `whitelist` table per server (at most 1000 entries), passed to the supervisor in the server spec; `player_sessions.kick_rule`. Supervisor: the tracker enforces bans, then the whitelist (kicked like a ban, after loading), then clan mode (a warning, then a kick if the player is still on the clan's side after the warning time); teams come from the status reply. Events: `player_kicked`, `kick_deferred` and `kick_failed` now carry `rule` and an optional `ban`; new `clan_warned`. API: `GET/POST /admin/api/servers/{slug}/whitelist`, `DELETE …/whitelist/{id}` (`server.config`, audited); the profile routes take `whitelist_only` and `clan` (the form sends flat `clan_*` fields). Pages: a "Who may play" section in the profile editor, a Whitelist panel on the Settings tab, kick reasons in the player history. Tests: core, tracker (whitelist, clan warning and kick, switching sides), the whitelist against the mock host, store, API and pages; matrix 97 routes. Tried in the browser against `hd2sm run` with fake-ds: an entry added, a stranger told and kicked while a member stayed, then clan mode warning a player without the tag and kicking them 10 s later. Not checked on a real server: which `team_` value is which side (fake-ds reports 0 for everyone); 3e. | **done 2026-11-12** |
| 3d Importers | The two formats written up as an interface document, [06](06-legacy-formats.md), from the old tools' readers (no data file opened), so the readers follow the document, not their code. `hd2sm-core::legacy`: a reader per format into one `LegacyConfig` (ServerManager: its line state machine, commas splitting every value, `dificulty`, `currentconfig` by name; problems that stopped ServerManager become notes; spectre: its schema, defaults and `banList` alias, `null` refused), then a plan with a note for everything changed or left out. The plan keeps what the old tool did: ServerManager's `running` is the desired state, its bare-IP ban entries never matched (left out), its clan auto-kick was enforced (imported, with a warning to check the side), its messages went out as a burst (`burst` mode); spectre's `running` is a snapshot (servers imported stopped), its bare IPs were enforced, its whitelists hold IPs, and its accounts, clan settings and profile messages were never used (left out). Profiles go through the rules check (`domain local` becomes internet, values that cannot be typed are left out with a note); ban lists of every profile become the server's bans; switched-off lists are left out; accounts get roles on their servers (admins server admin, users operator) and a set-password link, never the old password. `hd2sm import servermanager\|spectre <file> [--dry-run]` prints the plan, writes it unless a dry run, never changes existing servers (clashing URL names get a suffix, clashing ports leave the server out) and audits the import. Tests: both readers' quirks, the plan, hand-written fixtures for both formats (`hd2sm-core/tests/fixtures/legacy`, invented values), an import into a store. Tried from the command line on both fixtures. Base installs from the old exe folder come with Phase 4. | **done 2026-11-12** |
| 3e Real-server acceptance | With a game client on the real server (`docs/04-live-check.md`, run 5): IP-only, name-only and combined bans kicked after the ban message (deferred while loading), a combined ban with another IP did not match, a 2-minute ban lifted on its own (`ban_expired` on the second, the next join stayed), a name with a space was read, matched by a ban written with capitals and two spaces, and kicked by `kickplayer "<name>"`. Clan mode: `team_` 0 is Axis, 1 Allied, 2 while choosing; a player on the clan's side without the tag was warned and kicked 30 s later; the other side was left alone. One hit per join. Changed: comments and the clan hint (switching sides costs a life in games without respawns), the importer's clan note, `hd2sm events` help text. Not checked live: switching sides in time after a warning, the whitelist, bans from the admin site. | **done 2026-11-12** |

### Phase 4 — Instances and mods (M–L)

Base install registry with exe profiles, instance builder (links + overlays + manifest + atomic swap + verify),
mod library (upload, validation, versions, client packages), per-instance map catalogue, rebuild workflow and
UI.
*Done when*: a vanilla and a modded server run at the same time on a real host; the vanilla instance verifies
identical to the base; removing the mod and rebuilding restores vanilla. **Done 2026-11-12** (4e).

Steps:

| Step | Contents | State |
|---|---|---|
| 4a Base installs | Core `instance`: file entries (relative `/` path, size, SHA-256), the base install record, the exes found and their builds, `drift` (missing, changed, added; paths compared without case). `hd2sm-win::files`: scanning a folder (every file hashed, links refused), setting and clearing read-only. Store schema 7: `base_installs` and `base_files`. `hd2sm base add <name> <folder>` (refuses folders inside the data folder or another base, needs a server exe at the top, sets the files read-only unless `--no-protect`), `list`, `verify` (drift, changes nothing), `rescan` (records the folder as it is), `remove` (refused while a server runs from it; `--unprotect` clears the attribute). Audited as done at the host. API `GET /admin/api/base-installs` and a Base installs page (`install.base_installs`), read-only: registering scans the host's disk, so it stays with the CLI for now. Tests: drift, scanning and read-only, store, page and API, matrix 98 routes. Tried on a scratch copy of fake-ds: registered, read-only enforced, drift reported, rescan, remove with `--unprotect`. | **done 2026-11-12** |
| 4b Instances | Core `instance`: the `instance.json` manifest (format 1: the base as it was, every file with its source, hash and whether it is a link), the files a server writes while it runs (`log.txt`, `XDServer_*.txt`, `hd2sm_start.txt`: never taken from the base, ignored by verify). `hd2sm-win::instances`: build into `game.new` with hard links (copies across volumes or with `--copy`), every placed file re-read and checked against the base's manifest, swap via `game.old` (renames retried for 5 s), deleting links without clearing the shared read-only attribute, volume and link-count checks. `win::directplay`: DirectPlay's helper `dpnsvr.exe` is started from its own folder before each server launch (found on the real server: it kept the first server's game folder open). Store schema 8: `instances` (a server's base, folder, counts, build time); a base install with instances cannot be removed (also no longer unprotected first). `hd2sm instance build <server> [--base <name>] [--copy]` (server stopped; the server's folder moves to the instance), `verify`, `list`; `[paths] instances` in `hd2sm.toml`. Doctor: per base, whether instances can be links; per server, its instance. SHA-256 optimised in dev builds. Times in `base`/`instance` output are local. Tests: core, build/rebuild/remove keeping the base protected, a changed base refused, a held file during the swap, store, the CLI flow; an ignored live test (`HD2SM_LIVE_GAME_DIR`). Tried on the real install (run 6): 585 links, the real server ran from them, verify and rebuild. | **done 2026-11-12** |
| 4c Mod library | Core `mods`: mod details, versions, what players need (`ClientPackage`), the package rules (paths, executables, limits, case collisions), `mod.json`. `hd2sm-win::packages`: unzip (or only check) and folder copy with every entry checked, sizes counted from what is unpacked, zip writing for players; `zip` 9.5 with Deflate (zlib-rs) and Deflate64 only. `hd2sm-web::mods`: the library on disk (staging, `files` read-only, `server.zip`/`client.zip`, uploads swept after a day), shared by the API and the CLI. Store schema 9: `mods`, `mod_versions`, `mod_files`. API (`mods.manage`): list, two-step upload, add, edit details, delete a version or a mod; audited. Mods page with an upload form (progress bar), details editor and delete buttons. `hd2sm mod add|list|show|remove` (executables allowed and listed). `[paths] mods`, `[mods] max_upload_mb`. Tests: core rules, packages (traversal, streams, collisions, executables, file and size caps, a compressible bomb), store, API (three kinds of player package, bad packages, permissions, no library), page, CLI; matrix 102 routes. Tried in the browser (upload, refusal of a DLL, details, delete) and at the host with CMP 2.4.8's `Scripts` (18,343 files: 31 s warm, 2 min 18 s from a cold hard disk; removal 11 s), which showed the `.scr` clash. | **done 2026-11-12** |
| 4d Mods on servers | Core `instance`: `plan_files` (base files, then each mod version in order, a later one replacing an earlier file of the same path; every path placed once, so nothing is written through a link), `FileSource::Mod`, conflicts between mods and base files replaced, recorded in `instance.json`. `hd2sm-win::instances::build` takes sources from the base or a mod version's read-only `files` (linked like base files; copied across volumes). Store schema 10: `instance_plans` (a server's base), `plan_mods` and `instance_mods` (mods in order, planned and built); base installs and mod versions in use cannot be deleted (checked before any file is). `hd2sm-web::instances::Builder` (shared by the CLI and the admin site): builds from the plan, swaps, records, then checks every profile's rotation against the new `mpmaplist.txt` (read when needed: no `map_catalog` table). Jobs (`hd2sm-web::jobs`): a rebuild stops the server if it runs, builds, starts it again; a check re-reads every file; one job per server, starts and restarts refused meanwhile. API (`server.instance`): `GET …/instance`, `PUT …/instance/plan`, `POST …/instance/rebuild|verify` (202); Instance tab (plan form, built state, conflicts, map warnings, a job box that polls and reloads the page when done). CLI: `hd2sm instance mods <server> MOD@VERSION…|none`, `instance show`, `build` from the plan. Doctor: mod library on the instances' volume; a plan changed since the last build. Tests: planning, store, builder (CLI flow: vanilla, with a mod, back to vanilla, map warnings), jobs, API (a rebuild that stops and starts the server, a check finding a stray file, refusals), pages; matrix 110 cases. Tried on the real install (run 7): vanilla + 1,009 CMP files + a conflicting mod, 1,143 links in 13 s, the real server started from it, back to vanilla identical to the base; the Instance tab rebuilt and checked it in the browser. | **done 2026-11-12** |
| 4e Real-host acceptance | On this PC (`docs/04-live-check.md`, run 8), with a released pistol-aiming mod: a vanilla and a modded server ran at the same time, each from its own instance, one DirectPlay helper started by hd2sm; with both running the vanilla instance was identical to the base file by file; on the admin site the mod was taken out of the modded server's plan and its rebuild job stopped it, rebuilt it (3 s) and started it again (hosting 7 s after the stop) while the vanilla server ran on; it was then identical to the base. | **done 2026-11-12** |

### Phase 5 — Public site (M)

Overview, server pages, public JSON, mod downloads, self-service restart and next map with all gates,
cooldowns, limits and auditing.
*Done when*: a busy server refuses next map, a responsive server refuses restart, an admin-stopped server
cannot be started publicly, limits trip as configured, and no public response contains an IP. **Done
2026-11-12** (5e).

Steps:

| Step | Contents | State |
|---|---|---|
| 5a Public settings | Core `public`: `Listing` (`listed`, `unlisted`, `hidden`, the default), the description (plain text: paragraphs, line breaks and https links only, never markup; replaces the Markdown + `ammonia` of §11 to keep HTML out entirely), `SelfService` (both actions off by default; §11.1 thresholds with ranges). Store schema 11: `server_public` (servers without a row are hidden). API `GET/PUT /admin/api/servers/{slug}/public` (`server.public`; fields left out keep their value; audited as `server.public`) and a *Public page* tab; the server tabs are one `Tabs` value now. Tests: core (defaults, ranges, description parsing), store, API and page, pages by role, matrix 114 cases. | **done 2026-11-12** |
| 5b Public site | `hd2sm-web::site`: its own router, no sessions, nothing that changes anything. `/` (listed servers: name from the active profile's session name, status online / starting / not answering / offline, map and style, players, password and modded badges, `host:port` when `[public] address` is set, uptime; `<meta refresh>` every 10 s, no script), `/s/{slug}` (listed or unlisted; hidden and unknown are 404: description as paragraphs with https links and everything else escaped text, players from the status query only, team scores, rotation with now/next, rules summary, 24 h peak players per quarter hour as a server-drawn SVG), `/api/public/servers[/{slug}]` (CORS `*`), `/assets/site.css` (light/dark). Built from snapshots and the store only, cached 3 s; per-address token bucket (`requests_per_minute`, default 120; `Retry-After`); CSP `default-src 'none'` with styles from the site, no scripts; `nosniff`, `no-referrer`, `DENY`. `[public]` in `hd2sm.toml` (`bind`, off without it; `address`, `title`, `tls` off or files, `trusted_proxies`, `requests_per_minute`); `hd2sm run` serves it. Tests: view (rotation, status), limiter, site (listed / unlisted / hidden, JSON, CORS, headers, chart, a scan of every response for anything shaped like an IPv4 address while the player table holds one), config. Tried in the browser against `hd2sm run` with fake-ds: listed from the Public page tab, two fake players with test addresses shown by name, side and ping, no address in any response. Differences from §11: no Markdown (plain paragraphs and links, so no `ammonia`), no public SSE (`/events`): the overview reloads itself. | **done 2026-11-12** |
| 5c Mod downloads | Server pages and their JSON list the mods the built instance runs with, in load order: name (linked to the homepage), version, notes, and what players need (`download` from this site with size and SHA-256, `link` to a package hosted elsewhere, or `none`). `GET /mods/{mod}/{version}/download` only for a mod version a listed or unlisted server runs with (the library is not exposed): its `server.zip` or `client.zip` streamed in 64 KiB chunks with `Content-Disposition` (`<mod>-<version>.zip`), `ETag` (the recorded SHA-256; `If-None-Match` → 304), `Accept-Ranges` and single byte ranges (`If-Range` honoured; 206 / 416), `Cache-Control` a day; a package hosted elsewhere redirects (302) to its https link; server-only, hidden, unused and unknown versions are 404. Per-address limit of downloads (`[public] downloads_per_hour`, default 30) besides the request limit. Tests: ranges, the page and JSON, full and partial downloads, 304, the redirect, the 404s, the limit. Tried with the user's pistol-aiming release on the scratch install (servers stopped, site on 127.0.0.1): the download is identical to the release zip and its SHA-256 matches; a resumed range is right. | **done 2026-11-12** |
| 5d Self-service | Core `public`: `Condition`, `PublicAction`, `Refusal` (text, code and number; `from_code` for result links), and the gates `restart_gate` and `next_map_gate` as pure functions. Supervisor: `Command::PublicRestart` (restart reason `public` in the event log) and `ServerSnapshot.map_since` (when hd2sm first saw the current map). `Backend::query_now`: the daemon takes a status query during the request. Store schema 12: `public_actions` (server, action, address hash, outcome `done` or `refused:<code>`, detail, time; kept 30 days). `POST /s/{slug}/actions/restart` and `…/next-map` with a form field `token`: `Sec-Fetch-Site: same-origin`, or else an `Origin` naming the request's `Host` (or `X-Forwarded-Host`), or 403 (clients that send neither are not browsers); the token is `issued.HMAC-SHA256(key, server|action|issued)`, good for 10 min, with a key made on first use and kept in the settings table. Every gate is checked again during the request. Restart: meant to run in both the store and the supervisor; Unresponsive for the threshold since the last reply, or Crashed, Failed or Stopped; not starting or stopping; the 15 min cooldown. Next map: Running; a status query taken for the request and the player table both empty; the map seen for at least the minimum; the 2 min cooldown. Then the visitor's limit across servers (actions done in the last hour). On top, each address gets 10 tries a minute, so refusals cannot flood the table. Actions are taken one at a time, and audited as `public.restart` / `public.next_map` (actor `public`, with the address hash, never the address). Next map waits up to 8 s for the snapshot to show another map. The answer is always a 303 to `/s/{slug}?result=<code>[&n=<number>]#actions`, and the page turns only known codes into fixed text. The page's *What you can do* box has a button for each action that is on, disabled with the reason when its gate refuses (judged from the snapshot; the request checks again); the JSON has `actions` (no tokens). Addresses are stored as HMAC-SHA256 with a key replaced every UTC day (first 16 bytes). `Referrer-Policy` is `same-origin` now: with `no-referrer`, browsers send `Origin: null` with the forms. Tests: the gates, result codes, the same-site check, the store, and the routes. Next map: done, cooldown, players in the query or only in the table, a new map, not running. Restart: answering, not long enough, done, cooldown, stopped by an admin in the snapshot or in the store. Tokens: none, forged, for another action or server, too old. Cross-site and `Origin: null` get 403. The limit across servers and after an hour, the daily hash key, switched off, hidden, unknown, the page and the JSON. Tried against `hd2sm run` with fake-ds (site on 127.0.0.1 only): the box, refusals (answering, map just started) with their notes, cross-site posts refused, next map typed `nextmap` and stored with a hash and audited, and a hung fake-ds restarted from the page. Differences from §11.1: no maintenance windows yet (Phase 6); the result does not name the new map (the link would have to carry text; the page shows the map), and a rotation whose next entry is the same map answers "asked"; no CAPTCHA hook; the site's own buckets instead of `tower_governor` (as in 5b); no restart progress on the page (no script): it says the server is restarting, and a reload shows its state. | **done 2026-11-12** |
| 5e Acceptance | With fake-ds (`tools/fake-ds/tests/public_site.rs`): the public site over a real supervisor, an in-memory store and fake-ds, with real status queries and the player table read from process memory. A responsive server refuses restart. A player in the game, and then one only still loading, each block next map, and no public response carries an address while the table holds one. Next map on the empty server is seen to change the map. With a limit of 1 an hour, the visitor who loaded the map is refused a restart of the crashed server while another visitor restarts it. An admin-stopped server is not started. Then on the real server with you as the player (`docs/04-live-check.md`, run 9): restart refused while answering, next map refused while you played, no address in any public response while you were in the player table, next map from the browser on the empty server (the map changed in 0.8 s and the request saw it), the limit tripping, and a public restart of a server an admin was stopping refused; only hashes stored. Not on the real server: restarting a hung or crashed one (fake-ds only). | **done 2026-11-12** |

### Phase 6 — Hardening and release (L)

Operations (backups, restore, a clean stop, start at logon, host setup), the scheduling and announcement
features still missing (restart when empty, restart all, maintenance windows, placeholders, a welcome
message), servers created and deleted on the admin site, retention settings, a Prometheus endpoint, a
security review with fixes, and a release zip with an operator guide. Planned 2026-11-12 with the owner's
choices: hd2sm starts with Windows through a **Scheduled Task at logon** (S1 rules out a service; the
`service` command gives way to `autostart`); a release is a **zip** built by CI on a version tag, with
`hd2sm setup` doing the host changes (no MSI); the Prometheus endpoint is on the **loopback control API**
only; and the four extras below (servers on the admin site, restart all, retention, welcome message) are in.
*Done when*: a fresh folder goes from the release zip to running servers with the operator guide alone;
hd2sm starts at logon and survives an upgrade with its servers taken over; backups run daily, before
migrations, and restore; a maintenance window holds off the watchdog and the public actions; and every
finding of the security review is fixed or recorded with a reason.

Steps:

| Step | Contents | State |
|---|---|---|
| 6a Backups, restore and stop | `crates/hd2sm/src/backups.rs`: a backup is a zip of the SQLite online copy, `hd2sm.toml` and the exe profiles file (when there are), with `manifest.json` (format, kind, time, hd2sm version, schema, the computer it was made on, each file's size and SHA-256); written as `.zip.partial` and renamed. In `<data>\backups`, by local time: `daily-…` (by `run` at `[backup] daily_at`, default 04:30, `"off"` for none, and a minute after a start when the newest is over 26 h old; the newest `keep`, default 14, are kept), `manual-…` (`hd2sm backup`, or `--out`), `pre-schema-<n>-…` (opening a database at an older schema backs it up first: store `schema_version_of` and `copy_database`, no migration; a failed backup leaves the database as it was), `replaced-…` (what a restore replaced); only daily ones are ever deleted. `hd2sm backup list`. `hd2sm restore <file> [--with-config]`: refused while `run` runs; checks the manifest (format, a schema it knows) and every file's size and SHA-256 while extracting, backs up the current database, puts the copy in place (schema updated, after a backup, at the next open), says when it was made on another computer (DPAPI-sealed values only open there). `run` holds `<data>\hd2sm.lock` (exclusive), so a second `run` on the same data is refused. `hd2sm stop`: `POST /api/shutdown` on the loopback API (marked, loopback `Host`), then waits for the lock and the port to be free; the same path as Ctrl+C (listeners close, the last metrics are stored, the servers keep running). Tests: the zip and its manifest, daily rotation, the next daily time (and a daylight-saving gap), a pre-migration backup and its restore, restores (with and without the config; refusals: newer schema, damaged, foreign, no manifest, not a zip; nothing changed), the lock, `[backup]` settings, the shutdown route (403 unmarked, 202 and the signal), `stop`'s request. Tried: copies of two old scratch databases (schema 9, and schema 1 from Phase 1) were backed up and brought to 12 on first open; on smoke2d with fake-ds running, a second `run` was refused, `backup`, `backup list`, restore refused while running, the start-up daily backup a minute after start, `hd2sm stop` (0.8 s; fake-ds kept running), takeover by the next `run`, Ctrl+C in a terminal (fake-ds kept running), a restore with `run` stopped and the takeover after it, and a daily backup at its set time with the older one pruned (`keep = 1`). | **done 2026-11-12** |
| 6b Restart when empty, restart all | Supervisor: `Command::PlanRestart(PlannedRestart {at, wait_for_empty, announce, reason})` (only while it runs a game; replaces a pending one) and `Command::CancelRestart` (the pending restart, or skips the next scheduled one: the occurrence after it is planned); the actor keeps one pending restart, from a schedule or asked for, ticked by core `PendingRestart` (from `at` on as soon as nobody plays, the countdown to the deadline for players still on); changing the schedules drops only a scheduled one; `ServerSnapshot.pending_restart`; events `restart_planned`, `restart_waiting` (once, when its time has come with players on), `restart_cancelled` ("Restart cancelled." in game when players had been warned) and `restarting` with the reason. Admin API (table in `admin/mod.rs`): `POST …/restart-when-empty {max_wait_minutes}` (1–240) and `POST …/cancel-restart` (`server.control`; refused while a job runs); `POST /admin/api/restart-all {when_empty_minutes?}` (`server.control` on every server): every server running a game, by id, 30 s apart, each through its own pending restart, servers with a job left out; global schedules `GET/POST /admin/api/restart-all/schedules` · `DELETE …/{index}` (`install.settings`, at most 8, the settings key `restart_all`), which `hd2sm run` checks every 10 s with core `RestartAllTimer`: each occurrence once, set going 5 min early so the countdown can run, `Every` counting from the last one, missed ones skipped. Rebuilds: `POST …/instance/rebuild {when_empty_minutes?}` makes the job wait (`waiting`, with the countdown sent as chat) until nobody plays or the limit, then stop, build, start; `POST …/instance/cancel` calls it off before anything changed (`cancelled`). The loopback API has `restart-when-empty`, `cancel-restart` and `restart-all` too. Pages: "Restart when empty" (minutes) and "Call off the restart" / "Skip the scheduled restart" in the server controls, the pending restart as a note, "Rebuild when empty" and "Call off the rebuild" on the Instance tab, a "Restart every server" panel on the dashboard (buttons; the schedules for `install.settings`); the schedule form is one macro now. Tests: actor (waits for players, the countdown to the limit, calling off with and without warnings, skipping a scheduled one, a restart for later, not when stopped), `RestartAllTimer`, the API (refusals, what reaches the supervisor, the stagger, servers left out, permissions, the scheduled tick once), the waiting rebuild (countdown, call-off, going ahead when empty), pages, matrix 122 cases. Tried with fake-ds through the loopback API: a joined fake player kept a restart waiting (5-minute warning in game), calling off said so in game, the restart came 2 s after the player left; restart all, and a scheduled restart all set going 74 s ahead and restarting the server at its minute. Not tried in a browser (the scratch account's password could not be read back) and not with a real player. | **done 2026-11-12** |
| 6c Maintenance windows | Core `schedule`: `Maintenance {windows, until}` (at most 16 weekly windows of days, start and minutes, and an end set by hand), `MaintenanceWindow::open_until`, `Maintenance::open_until` following windows (and the end set by hand) that run into one another, `with` for a server's own plus the installation's; `Refusal::Maintenance {seconds_left}` checked first by both public gates. Store schema 13 `server_maintenance` (the installation's is the setting `maintenance`); a server's spec carries both together, so the reconciler delivers changes within seconds (and at once after an API change). Supervisor: `maintenance_until` in the snapshot, events `maintenance_started` and `maintenance_ended`; during maintenance the watchdog only watches (no kills for hangs, runaway CPU or hung windows; a crash is recorded, not counted towards a crash loop and not restarted, and a server meant to run is started when the maintenance ends if its watchdog is on), scheduled restarts (including a scheduled restart all) wait for its end while one an admin asked for goes ahead. Admin API (table in `admin/maintenance.rs`): `GET …/maintenance` and the weekly windows (`server.config`), maintenance for 1–1440 minutes from now and ending it (`server.control`), and the same for every server under `/admin/api/maintenance` (`install.settings`); all audited. Pages: the Settings tab's "Maintenance windows", "Start maintenance" (minutes) / "End maintenance" in the server controls with an "Under maintenance until …" note, a "Maintenance on every server" panel on the dashboard. Public site: a "maintenance" badge on the overview, "Under maintenance … about N minutes left" on the server page (no clock times for visitors anywhere), `maintenance_until` in the JSON, and both actions refused with the time left. Tests: window maths (overlaps, a chain into the next window, the end set by hand, a midnight window on the night daylight saving ends, the limits), the gates, the store and spec, the actor (a crash waits for the end, a hung server is ended only after it, scheduled restarts wait while asked ones do not), the API, pages, the public site, matrix 137 cases. Tried with fake-ds (smoke2d, whose database went from schema 12 to 13 after a `pre-schema-12` backup): maintenance set in the store started 3 s later; a crash during it stayed down (the warning in the log) while the public JSON and page showed it; when it ended the server was started at once and hosted 3 s later. Found in 6g: that server's watchdog was off, so it should have stayed down; fixed (the start after maintenance now needs the watchdog on, as a restart outside maintenance does) with a test. | **done 2026-11-12** |
| 6d Announcement placeholders and welcome message | Core `placeholders`: `fill` replaces `{server}`, `{map}`, `{next_map}`, `{players}`, `{max_players}` (and `{name}` in the welcome message) in one pass, so a value is never read as a placeholder itself; a value not known yet is left out and the spaces are joined when the text is split into 43-character `asay` lines; `unknown` finds placeholders a text may not use; `next_in_rotation`. The actor fills announcements from the last status reply (the server's name from it, else the session name), the rotation and the player count before splitting, and logs the filled text. `Announcements.welcome` (in the stored announcements, no schema change): the player tracker emits `Welcome` once a player is in the game (not while loading), not about to be kicked, once a visit (leaving and coming back is a new visit), and never for players already there when hd2sm takes over a running server; the actor says it, cleaned and split like any `asay`. API: `PUT …/announcements` takes `welcome` (at most 300 characters) and refuses unknown placeholders (`{name}` only in the welcome); the Settings tab has the welcome field and lists the placeholders. Differences: the restart countdown's messages are built in and not editable, so they have none; a welcome is not logged as an event (`player_joined` is). Tests: filling once, braces and unknown keys left as written, left-out values and splitting, unknown placeholders, the next map wrapping, the tracker (loading, once a visit, a return, someone banned, players there at a takeover), the actor (filled announcements, a welcome for a name with quotes once in the game, none when off), the API and the form. Tried with fake-ds: a joining fake player was welcomed with their name and the server's name, and the minute's announcement came with the map, next map and player count filled in and split into two lines. | **done 2026-11-12** |
| 6e Servers on the admin site | `hd2sm-web::lifecycle`, shared by the site and the CLI. Creating: the slug and name checked by the store, the port's four-port block free among the servers (the store) and on this computer (UDP binds, as the doctor checks), a registered base install; the server is stored stopped with its game folder where its instance will be, the base as its plan, and a first profile "Main" (its name as the session name, else the template's; Objectives; the base's first Objectives map from `mpmaplist.txt`, else Alps3, with a note); a later step failing undoes it. Deleting: refused while it is set to run (the site also while its process runs or a job runs); its instance folder goes first (only a folder inside the instances folder whose `instance.json` names the server; links are deleted, never the base's files), then its records (profiles, events, server bans, public, maintenance, plan and instance rows). API (table in `admin/lifecycle.rs`): `POST /admin/api/servers {slug, name, port, base}` (`servers.create`; starts the build job), `DELETE /admin/api/servers/{slug}?confirm=<slug>` (`servers.delete` + sudo; the name typed again), and `PATCH …/{slug}` takes `port`, only while stopped (`server.config`); all audited. CLI: `hd2sm server add … --base <name>` (or `--game-dir` as before) builds the instance at once; `server remove` deletes the instance folder too. Pages: "Add a server" on the dashboard (a free port suggested, the base installs to choose from), the port on the Settings tab, and "Delete this server" there behind sudo with the name typed again. Tests: the first profile, a held port, creation refusals (bad slug, unknown base, overlapping port, taken slug, a port another program holds, nothing left behind), create → build → the folder, the port change only while stopped, delete refusals (wrong name, set to run, process running, no sudo, no permission) and the folder going, pages, the CLI options, matrix 138 cases. Tried with the CLI on the live-check scratch install: a server added from the real base (585 hard links in 14 s, a first profile with a map from its map list), then removed with its folder; the base and the `live` instance built from it still verify file by file. Not tried in a browser, and the new server was not started (it would be listed publicly). | **done 2026-11-12** |
| 6f Retention settings | Core `retention::Retention` (the setting `retention`): player visits 90 days after they ended (1–3650), IP addresses dropped sooner if set (`ips_days`, else kept as long as the rest), the event log 180 (7–3650), public actions 30 (1–365), the audit log 365 (30–3650), metrics 7 and 90 (minute 1–90, quarter-hour at least as long). `hd2sm-web::retention::purge` runs hourly in `hd2sm run` by those settings and logs what it removed; before this the event log was never purged, and the audit log, public actions (30 days on each new row) and metrics had fixed times. Store: `forget_ips_before` (visits' IP set to null, `ip` removed from events' JSON with SQLite's `json_remove`), `purge_audit_before`, `purge_public_actions_before`, and `forget_player` by name (matched as names are: case and extra spaces aside) and/or IP: every visit and the events naming them (joins, leaves, kicks, warnings); bans stay. API (table in `admin/retention.rs`): `GET/PUT /admin/api/settings/retention` (`install.settings`; left-out fields take their default), `POST /admin/api/players/forget {name?, ip?}` (`install.settings` and `players.view_ip` on every server; audited with the counts, never the address). Pages: an Installation settings page (Settings in the menu) with the retention form and "Forget a player"; the Players page says how long visits are kept. Tests: the settings' ranges, the store (IPs gone with visits and events kept, forgetting by name and by IP, the audit purge), the purge by settings (defaults keep, IPs after N days, shorter keeping deletes), the API (checks, permissions, no address in the audit), the page, matrix 141 cases. Tried with `hd2sm run` on a copy of the smoke2d scratch data with its times moved back three days and IPs kept 1 day, visits 2: the first hourly purge removed the IPs from 25 events and 12 visits and deleted the 13 visits, and said so in the log. The privacy section of the operator guide comes with 6k. | **done 2026-11-12** |
| 6g Prometheus endpoint | `hd2sm-web::prometheus`: `GET /metrics` on the loopback control API (its Host check applies), the text format 0.0.4 written by hd2sm, label values escaped; the metric list and a sample scrape configuration are at the top of the module. Build info and uptime; per server (`server` = URL name): supervised, state (1 for the current of seven), desired running, maintenance, players and slots, query round trip, CPU and working set; `hd2sm_server_restarts_total{reason}` and `hd2sm_server_crashes_total` counted from the event stream since `run` started; `hd2sm_public_actions_24h{action,outcome}` (a gauge over the last day, not a counter); bans in force and their kicks (store `ban_totals`); the latest host sample and `run`'s own CPU and memory. Never a player's name or address. Differences: public actions as a 24 h gauge, as the store has them. Tests: the text (escaping, every line a comment or a sample, families only with samples), the figures over the stand-in backend (states, players, counters, store gauges, and neither the name nor the address of the player in the table), the store counts, the route (content type, a foreign Host refused). Tried against `hd2sm run` with fake-ds: scraped with a joined fake player (24 families, 35 samples, every line valid, the player's name and address absent) and after a crash (the crash counted). That server's watchdog was off, which showed that the 6c start after maintenance ignored it: fixed in its own commit. Not tried with Prometheus itself (not installed here). | **done 2026-11-12** |
| 6h Host setup | Core `setup`: the plan as steps (`ok`, `change`, `skipped`, `unknown`), each with a stable key, worked out through a `SetupHost` trait (`hd2sm-win::setup::WinSetupHost` on Windows, an in-memory one in the tests); `apply` makes each change and plans again to check it. Steps: the DirectPlay feature (its state from `Win32_OptionalFeature`; at first `SysWOW64\dpnet.dll`, which Windows also ships as a stand-in while the feature is off, so a fresh Windows Server 2022 looked ready; DISM `/Enable-Feature /FeatureName:DirectPlay /All`, a restart request reported; both tried by the owner on Windows Server 2022: the feature removed in Server Manager was reported off, `--apply` turned it on and a server then ran); the `IPAddressFamilySettings` DWORD 2 for each server exe in use; the GameSpy names in `hosts` mapped to `[setup] gamespy_host` (IPv4, never guessed: without it the step is skipped and shows what the file has now) in a marked block at the end, other entries for those names commented out or the name taken off a shared line, every other line kept byte for byte, the old file copied to `data\setup\hosts-<UTC>Z.txt` first and the change refused if the file changed since it was read (applied by the owner on Windows Server 2022); a firewall rule `hd2sm-server-<slug>` per server (inbound UDP port to port + 3, for its exe) and `hd2sm-admin` / `hd2sm-public` when that listener is not on loopback (TCP, for `hd2sm.exe`), group `hd2sm`, any profile, remade when it differs (off, not allow, not inbound, protocol, ports, program, some profiles, some addresses or remote ports), rules of the group nothing needs removed, `[setup] firewall = false` to leave the firewall alone; folder permissions on the data folder and on the instances and mod folders when outside it: a protected DACL, full control for SYSTEM, Administrators and the account (`[setup] account`, default the one running setup), the same entries as inherited ones on every folder and single-link file inside, set one object at a time with `SetFileSecurityW` (`SetNamedSecurityInfoW` would carry them through hard links into base installs; with `AR` in the descriptor Windows keeps the auto-inherited flag); with no account configured and a database owned by another account the step is skipped, as it would lock hd2sm out. Firewall rules are read from the registry key Windows keeps them in (no elevation needed) and made with `New-NetFirewallRule` / `Remove-NetFirewallRule`, the values passed in environment variables. `hd2sm setup` lists the steps; `--apply` refuses without an elevated token, then prints each change as done or failed (with what the check found) and writes `host.setup` to the audit log. `doctor` shows the firewall and folder steps as checks, and every fix setup covers (DirectPlay, its setting, the hosts entries against `gamespy_host`, rules, permissions) points at `hd2sm setup --apply`. The supervisor deletes `XDServer_<port>.txt` after every exit (the server deletes it itself on `quit`; a crash or kill left it); one it cannot delete is a warning event. Tests: the plan and apply against the in-memory host (a fresh host, failures, a restart needed, the hosts file changing in between), hosts-file editing (line ends, a non-UTF-8 byte, shared lines, a replaced block, a begin line without an end, an empty file), rule names and differences from stored rule strings, the DACLs, the database-owner guard; on Windows the account, elevation, rules and a scratch folder's permissions (a linked file's left as they were, a new file inheriting); the `[setup]` section; doctor's mapping; the actor deleting the file. Tried on this PC: `hd2sm setup` and `hd2sm doctor` against the scratch install with two servers (5 changes listed: two rules and three folders; DirectPlay and its setting already right; the hosts file skipped). **`--apply` not run here**: it changes the firewall, the registry, the hosts file and folder permissions, so it waits for the owner's go-ahead or a VM (6l). | **done 2026-11-12** |
| 6i Start at logon | `hd2sm autostart status|install [--user <account>] [--dry-run]|remove|start` (replacing `service`; `hd2sm-win::autostart`): a Scheduled Task `\hd2sm` with a logon trigger for the account (default the one running it, looked up as a user account), `InteractiveToken` (its desktop session, which the servers need; no password stored), least privilege, one instance, no time limit (the default ends a task after 3 days), runs on batteries, priority 5 (the default 7 is below normal and the game servers would inherit it). It runs `hd2smw.exe --config "<file>" run`: a second, windowless binary next to `hd2sm.exe` that starts it with `CREATE_NO_WINDOW` and starts it again after an error exit or a failed launch (10 s, doubling to 5 min, back to 10 s after 10 minutes of running), because Task Scheduler's restart on failure only covers a launch that fails, not an exit code; a clean exit (`hd2sm stop`, 6a) ends it and the task. Registering, removing, starting and reading the task go through the ScheduledTasks cmdlets with the values in environment variables; `--dry-run` prints the XML and has Task Scheduler check it with `TASK_VALIDATE_ONLY` (nothing registered). `status` shows the task, its last run and result, whether `run` answers on the control API, and says so when the task runs another install or config file; install and remove are audited; `doctor` has a "Start at logon" check. Not built: the operator guide's auto-logon and session-lock section (6k). Tests: the XML (logon trigger, principal, settings, escaping, no password), status parsing and matching, the doctor check, the launcher's pauses, the CLI; on Windows Task Scheduler accepting the definition and refusing a broken one (validate only). Tried on this PC: `autostart status` (no task), `install --dry-run` (accepted, nothing registered), `doctor`; the launcher with a stand-in `hd2sm.exe` that fails (started at 0, 10 and 30 s) and one that exits cleanly (the launcher ended at once). **The real task was not created here**: that waits for the owner's go-ahead (6l). | **done 2026-11-12** |
| 6j Security review and fixes | `docs/08-security-review.md`: the admin site, the public site and loopback API, file handling and secrets, and console control and native code, each read in full and every finding checked against the code; `cargo deny` passes. Fixed (27): listener header and first-request timeouts and connection caps; IPv6 limits by /64; the public limiter's sweep and bound; `%` refused in map names and typed lines (the server formats map names with printf) and turned into `?` in chat; the elevated permission walk on handles that do not follow links, checked by real path; a player table with odd names kept when it matches the status query; TOTP failures not cleared by the password; at most 4 Argon2 runs with the throttle re-checked; ban addresses hidden in change answers; mod versions ending in `.` refused and adds serialised; only read-only files linked into instances and copies that never overwrite; public restarts never undoing a stop; the visitor-hash key in memory only; errors not cacheable; throttle escalation kept a day; re-authentication with its own key; scoped ban reasons; TOTP changes needing the current code and ending other sessions; metrics deleted with a server; device names by character and for slugs; no deleting through a top-level junction; the old port's settings file deleted; command words refused as arguments; chat capped at 300 characters; the renamed console window recognised after a takeover; a random admin password when none is set; `unsafe` denied outside `hd2sm-win::win`. Recorded with reasons (19), the largest being D2: the game servers run as hd2sm's own account (a separate account or restricted token is the owner's decision). Fuzz-style tests (seeded, no new dependency) for the console, `mpmaplist.txt`, legacy configs, mod paths, descriptions, the query reply and zips. Tests for the fixes where they are testable without a game (the TOTP and listener changes are covered by unit tests of their parts, not end to end). The external review before exposing the admin site stays the owner's decision. | **done 2026-11-12** |
| 6k Release and operator guide | `.github/workflows/release.yml` on tags `v*` (Windows runner): tests, `cargo build --release --locked -p hd2sm`, then `tools/release/package.py` (standard-library Python): the tag must be `v` plus the workspace version; the zip `hd2sm-<version>-windows-x64.zip` holds `hd2sm.exe`, `hd2smw.exe`, `hd2sm.example.toml`, `README.md`, `OPERATOR-GUIDE.md`, the licences, `THIRD-PARTY-NOTICES.txt` (every crate built into the Windows program, from `cargo metadata`, with the licence and notice files each ships, a repeated text referred to rather than repeated, plus the vendored htmx and uPlot) and `SHA256SUMS`; beside it `<zip>.sha256` and the release notes (the SHA-256, the unsigned-exe SmartScreen note); `gh release create --verify-tag` attaches them, the values passed in environment variables. `hd2sm.example.toml` at the root, every option explained, checked by a test to load and match the defaults. `--config` now defaults to `hd2sm.toml` in the current folder if there is one, else next to `hd2sm.exe`, so commands run from elsewhere use the installation's data. `docs/07-operator-guide.md`: requirements, install and the SHA-256, `setup`, first start and the setup token, certificates and reverse proxies, base installs, servers and mods, the public site, autostart and auto-logon, backups and restore (DPAPI ties sealed secrets to the computer), upgrades, privacy and retention, Prometheus, importing, troubleshooting, the security notes from 08, and what has and has not been tried on a real server. The README is the project's front page. Tried on this PC: the release build and the script (9.6 MB zip, notices for 230 crates, the one without a notice a compile-time macro crate; a wrong tag refused); unpacked into a fresh folder, `SHA256SUMS` and the zip's SHA-256 check, `--version` says 0.1.0, `doctor` run from another folder used the `hd2sm.toml` next to the exe and made `data` there, and `autostart install --dry-run` was accepted for the unpacked `hd2smw.exe`. **The release workflow has not run**: pushing a tag publishes a release, which waits for the owner (6l). The exes are not code-signed. | **done 2026-11-12** |
| 6l Acceptance | `docs/04-live-check.md`, run 10: the release zip in a fresh folder with copies of the scratch databases. Passed: the pre-update backup (schema 1 → 13), three upgrades with the servers taken over, a server created on the admin site from a base install and deleted (sudo), restart all 29.9 s apart, a Prometheus scrape, maintenance holding off the watchdog and the public restart, the catch-up and the scheduled daily backup, a restore, `setup` and `setup --apply` (run by the owner, elevated), the autostart task (made, run without a window, stopped by `hd2sm stop`, removed), and on the real server with the owner playing the welcome message and restart when empty. Found and fixed: firewall rules got the exe path with `/` (now the real full path, `setup::program_path`); rules' port ranges are stored as `LPort2_10` (now read); a server set to stop while hd2sm was not running was taken over and left running (now stopped). Seen: no notice in game while a restart waits, until the countdown 5 minutes before its limit. Not covered: the release workflow (no tag pushed), the task at a real sign-in. | **done 2026-11-12** |
| 6n Skip CD-key checks | A per-server setting (`Profile::skip_cdkey_check`, off by default) that patches the server's CD-key check out at launch, found while testing v0.1.0. CD keys are no longer distributed, and the shared key the current GOG/Steam releases ship (`1234-5678-9abc-dddf`) is rejected as "in use" for a second player, so internet co-op with more than one player is otherwise impossible; only fan-run GameSpy master lists make internet play work at all. The server's `OnKeyChecked` writes the verdict KEY_GOOD on its `test eax, eax` / `jz` fall-through and KEY_IN_USE / KEY_BAD down the jump (same code in both 2004 builds: Sabre Squadron at `0x78BB06`, `HD2DS.exe` at `0x78B6D6`; no ASLR, so the addresses are fixed). Turning the two-byte `jz` into two `nop`s makes every verdict KEY_GOOD, so a bad key, the shared key, or a validation timeout all pass. The built-in exe profiles carry the change (`hd2sm-win::exe_profile::CodePatch`, the same mechanism as 6m; a profile file cannot add one). When the setting is on, the supervisor sets `LaunchRequest::skip_cdkey_check`; `WinHost` starts the server suspended, verifies the expected bytes, writes them, reads them back and resumes. If the bytes are not as expected or the build is unknown, the server starts checking keys with a warning. `DsProcess::cdkey_check_skipped` reads the bytes, also after a takeover; event `cdkey_check_skipped`. Changing the setting on a running server waits for a restart. Tests: the built-in profiles (one patch each, `original != patched`, and the `original` bytes verified at their addresses in the real exes when `HD2SM_TEST_DS_DIR` is set), the diff (restart required), the actor (asked, the event, the warning, restart required), the web form round-trip. **Not yet tried on the real server.** | **done 2026-11-13** |
| 6m 32 players in co-op | ServerManager's feature, which the plan had missed: the server cuts `maxclients` to 32, then in co-op to 6 (`cmp eax, 6` / `jle` / `mov eax, 6`, the same code in both 2004 builds: Sabre Squadron at `0x7A2A0A`, `HD2DS.exe` at `0x7A25E0`; no ASLR, so the addresses are fixed). The built-in exe profiles carry the change (both 6s become 32, `hd2sm-win::exe_profile::CodePatch`; a profile file cannot add one). When a co-op profile asks for more than 6, the supervisor sets `LaunchRequest::lift_coop_limit`; `WinHost` starts the server suspended, checks every expected byte, writes (`VirtualProtectEx`, `WriteProcessMemory`, the old protection back, `FlushInstructionCache`), reads it back and resumes it. If the bytes are not as expected or the build is unknown, the server starts with its own limit and a warning. `DsProcess::coop_limit_lifted` reads the bytes, also after a takeover; event `coop_limit_lifted`. Raising a running server above 6 without the change waits for a restart. The profile check allows 32 in co-op with a note. 32, not ServerManager's 64: the player table has 32 records. Tests: rules, the built-in profiles (no patch from a file), the actor (asked only above 6, the event, the warning, restart required). Tried on the real server (`docs/04-live-check.md` run 11): status `max_players` 32 in co-op, 6 with the previous release. | **done 2026-11-13** |

Phases 2 and 4 are independent once Phase 1 is in, and could be developed in parallel.

### Phase 7 — Running under 32-bit WINE (M–L, planned 2026-11-22)

hd2sm and its servers on a Linux host, in a 32-bit WINE prefix (`WINEARCH=win32`). Asked for by the owner
for the admin of another community's servers, who already hosts them under WINE. Worked on in the branch
`wine-support`, and merged into `main` only once the acceptance (7h) passes.

What is known before starting:
- **hd2sm builds as 32-bit with no change.** `cargo build --release --target i686-pc-windows-msvc` builds
  both programs, and the whole suite passes when run as 32-bit programs on 64-bit Windows: 424 passed,
  checked 2026-11-16. A 32-bit prefix cannot run the 64-bit release, so a 32-bit build is the first need.
- **The game server hosts under WINE with Microsoft's DirectPlay**, installed with winetricks (`directplay`),
  by report (2026-11-23): another community's admin runs his servers that way. The WINE version and
  distribution he uses are not known yet. WINE's own DirectPlay is not expected to host.
- **What assumes real Windows**, found by reading the code:

| Area | Now | Under WINE |
|---|---|---|
| Registry | `SOFTWARE\WOW6432Node\…` for the CD key and the DirectPlay IPv4 setting | no `WOW6432Node` in a 32-bit prefix (nor on 32-bit Windows) |
| DirectPlay check and setup | PowerShell `Get-CimInstance Win32_OptionalFeature`; DISM to turn it on | no PowerShell, no DISM; DirectPlay is built in or added with winetricks |
| GameSpy names | `C:\Windows\System32\drivers\etc\hosts` | ignored: WINE resolves names through Linux (`/etc/hosts`) |
| Firewall | Windows Firewall rules (registry, NetSecurity cmdlets) | none in WINE; the Linux firewall (nftables, ufw) decides |
| Folder permissions | protected DACLs; base and mod files also carry an entry denying Everyone changes | WINE keeps DACLs only in part and Linux does not enforce them; Unix modes protect |
| Start at logon | Scheduled Task through `hd2smw.exe` | no logon tasks; a systemd unit runs `wine hd2smw.exe … run` |
| Session check | session 0 is a problem (spike S1) | does not apply; the servers need a display (X, Xvfb or a WINE virtual desktop) to have windows to type into |
| Deleting links | `FileDispositionInfoEx` with POSIX semantics and "ignore read-only" | to check: not every WINE version has those flags |
| Hard links | `CreateHardLinkW`, and the volume's `FILE_SUPPORTS_HARD_LINKS` flag | links are Unix links; to check whether the flag is reported (else every instance is copied) |
| Secrets | DPAPI, machine scope | to check that WINE seals and opens them across runs |
| LAN servers seen hosting | `GetExtendedUdpTable` with owning process ids | to check that WINE fills in the process ids |
| Player table | `ReadProcessMemory`, module base from the module list | to check (wineserver serves these) |
| Metrics | `sysinfo`, process counters | to check; partial figures are acceptable |

*Done when*: the 32-bit zip, unpacked into a fresh WINE prefix on Linux and set up with the operator
guide's WINE section alone, runs a vanilla and a modded server that players join and are listed. hd2sm
takes them over after a restart, enforces an IP ban, backs up, and starts with the machine through its
systemd unit. `doctor` says nothing false about the host. Windows behaviour is unchanged, and the Windows
suite still passes.

Steps:

| Step | Contents | State |
|---|---|---|
| 7a Spike W1: the server under WINE | **Settled by report** (2026-11-23): the server hosts in a WINE prefix with Microsoft's DirectPlay installed through winetricks, and players join; another community's admin hosts his servers so. Not seen by us; the WINE version and distribution are to be asked for. 7b on a Linux machine also starts the server by hand first, which confirms it, and records `quit` typed into its window. | settled by report |
| 7b Spike W2: hd2sm's Windows calls under WINE | Needs a Linux machine: the owner's when prepared, or the WINE admin's. Ubuntu or Linux Mint, a 32-bit prefix, Microsoft's DirectPlay through winetricks. First the server alone (as W1), then the 32-bit test programs (built on Windows: `cargo test --no-run --target i686-pc-windows-msvc`) and a 32-bit fake-ds, copied to the Linux box and run under WINE; then `hd2sm doctor` and `hd2sm run` with fake-ds. For each row of the table above marked "to check": works, fails, or works differently, with the error. The result fixes what 7f has to do. | planned |
| 7c Platform and the 32-bit build | `probes::platform()`: Windows, WINE with its version and host system (`wine_get_version` and `wine_get_host_version` looked up in `ntdll`; Windows' has neither), or not Windows; found once. `doctor` starts with a Platform check: "Windows, as a 64-bit program" (or 32-bit), and under WINE a warning that its host checks are still Windows' until 7d. The CD key and the DirectPlay IPv4 setting are read and written through the plain `SOFTWARE\\…` path in the 32-bit registry view (`RRF_SUBKEY_WOW6432KEY`, `KEY_WOW64_32KEY`), which is `WOW6432Node` on 64-bit Windows and the key itself in a 32-bit prefix; messages for setting it by hand still name the `WOW6432Node` path `regedit` shows (`DIRECTPLAY_KEY_SHOWN`). `package.py --arch x64|x86` (x86: `i686-pc-windows-msvc`, notices for that target) makes `hd2sm-<version>-windows-x86.zip`, and the release notes list every zip with its SHA-256; `SHA256SUMS` is back inside the zip (the file list had been taken before it was written). The release workflow builds and packages both; CI has a `test-x86` job running the suite as 32-bit. Tried on this PC: 429 tests pass as 64-bit and as 32-bit; clippy clean for both targets; both zips packaged; `doctor` from both builds found the CD key and the DirectPlay setting through the 32-bit view. Not tried: writing the value through that view (`setup --apply`, elevated), the release workflow, and anything under WINE (7b). | **done 2026-11-23** |
| 7d Doctor and setup in WINE mode | Setup's plan gains two states, which `--apply` never acts on and which the output counts as things for the operator: `by hand` (checked, not right, and only the operator can fix it) and `outside` (beyond what hd2sm can check or set from inside WINE). `Wanted.wine` (from `probes::platform()`) switches the WINE branches: DirectPlay is `by hand` until Microsoft's is in the prefix (`winetricks directplay`); its IPv4 value is still made, through the prefix's registry, and shown without `WOW6432Node`; the GameSpy names are read from `Z:\\etc\\hosts` and, when wrong, `by hand` with the `/etc/hosts` line to add as root; the firewall is `outside`, listing each server's and site's ports with `ufw` commands; each folder is `outside` with a `chmod -R go-rwx` on its Linux path (from `kernel32`'s `wine_get_unix_file_name`). `--apply` asks for no elevation under WINE. Microsoft's DirectPlay counts as there when `system32\\dpnet.dll` is not one of WINE's stand-ins (they carry "Wine builtin DLL" or "Wine placeholder DLL") and `HKCU\\Software\\Wine\\DllOverrides` has `dpnet` as `native` first. `doctor` under WINE: a Display check (`DISPLAY` or `WAYLAND_DISPLAY`, else a warning naming `xvfb-run`) instead of the session check; the DirectPlay check and fix as above; the hosts fix for `/etc/hosts`; base installs and the mod library say the read-only attribute is their protection, since `files::deny_changes` stands aside under WINE (Windows permissions are not enforced there) and `changes_denied` answers `None`; `outside` steps show as "not checked". Tests: the WINE plan against the in-memory host (states, texts, `--apply` touching only the registry values, a fixed prefix showing `ok`), the stand-in DLL and override rules, doctor's mapping. Tried on this PC: 431 tests pass as 64- and as 32-bit, clippy clean for both, and `doctor` and `setup` say what they said before. **Nothing tried under WINE**: how WINE answers the DLL, override, Unix path and display questions is for 7b. | **done 2026-11-23, untried under WINE** |
| 7e Start with the machine on WINE | Under WINE, `hd2sm autostart install` writes `hd2sm.service` (and, with `--xvfb`, `hd2sm-xvfb.service`) to `~/.config/systemd/user`, which it finds through Linux's `$HOME` and `Z:`; `--dry-run` prints the units instead. The unit runs `/usr/bin/env wine "<hd2smw.exe>" --config "…" run` with `WINEPREFIX` (from where `C:` is on Linux), `WINEDEBUG=-all` and `DISPLAY` (this session's, or `:99` for Xvfb); `ExecStop` is `hd2sm stop`, with `KillMode=process`, so the game servers keep running and the next start takes them over; `Restart=on-failure`. Values are quoted as systemd reads them (`%` and `$` doubled). hd2sm cannot run Linux commands from inside WINE, so `install`, `remove` and `start` print the `systemctl --user` commands to run, plus `loginctl enable-linger` for headless. Without a `DISPLAY`, `install` asks for `--xvfb`. `--user` is refused under WINE, and `--xvfb` on Windows. `status` and doctor's "Start with the machine" check read the unit and say whether it runs this install and config file; whether it is enabled is left to `systemctl`. Tests: the units' text, quoting, commands, the folder and prefix paths. Tried on this PC: 434 tests pass as 64- and as 32-bit, and clippy is clean for both. **Nothing tried under WINE or systemd** (7b, 7h). | **done 2026-11-23, untried under WINE** |
| 7f File handling and the rest from W2 | Whatever W2 found failing, fixed behind the platform check: for example deleting read-only links without the extended disposition flags, sealing secrets if DPAPI misbehaves, LAN-server detection if the UDP table has no process ids. Each with a test that runs on Windows and, where it can, under WINE. **Part 1 (2026-11-24), from the WINE admin's first trial:** (1) hd2sm did not start under WINE 8.0 (`bcryptprimitives.dll`): WINE 9 or later is required, see the decisions below. (2) `hd2sm base add gog_hd2 C:\\HD2` typed in bash reached hd2sm as `C:HD2`, which Windows reads inside the current folder: every path on the command line and in `hd2sm.toml` now goes through `probes::host_path`, which refuses a drive with no `\\` after it and says to quote Windows paths in a Linux shell, and under WINE takes a Linux path (`/home/…`) as WINE names it (`kernel32!wine_get_dos_file_name`, else `Z:`). (3) instances were copied, not linked: WINE never reports `FILE_SUPPORTS_HARD_LINKS` (8.0 to now), so under WINE the link is tried, and one Linux refuses (`ERROR_ACCESS_DENIED` from EPERM, `ERROR_GEN_FAILURE`) is copied instead. Tested on Windows; untried under WINE. If links still fail there, symbolic links are to be explored before copying (owner, 2026-11-24): what WINE makes of `CreateSymbolicLinkW`, whether the server reads through them, and whether security review C2 (a server must not be able to change the base through its instance) still holds. **Part 2 (2026-11-24), from the WINE admin's second trial** (WINE 11.0, Debian 12; all 584 files of an instance linked): `doctor` called DirectPlay missing although his servers host with it, and found no `$HOME`. The override is now read as `*dpnet` (as winetricks is thought to write it) or `dpnet`, and the home folder from `WINEHOME` (as WINE is thought to pass `HOME` on) or `HOME`. Both are untried until his next run. | part 2 done 2026-11-24 |
| 7g Operator guide: Linux with WINE | Section 17 of `07-operator-guide.md`, with a pointer in section 1 and "anything under WINE" in section 16's not-tried list. It covers the packages (`wine`, `wine32`, `winetricks`, `xvfb`, with i386 multiarch) and the x86 zip; a Linux user of its own; a 32-bit prefix (`WINEARCH=win32`, `wineboot`) and `winetricks directplay`; installing the game with its installer, for the CD key; hd2sm inside the prefix, with `--config` in WINE's terms; setup's `by hand` and `outside` steps (DirectPlay, the `/etc/hosts` line, `ufw` commands, `chmod`); a display or Xvfb; the systemd units, with lingering and `machinectl shell` for a user nobody signs in as; and what differs from Windows, what is not supported, and what 7b still has to check. It says at the top that nothing has been tried under WINE; 7b and 7h are to correct it. | **done 2026-11-23, untried under WINE** |
| 7h Acceptance (owner, Linux) | The *done when* list on the owner's Linux machine, from the 32-bit release zip, written up in `04-live-check.md`. The Windows acceptance checks from 6l that touch changed code are run again on Windows. | planned |

Decided by the owner (2026-11-23):
- **Distribution:** Ubuntu or Linux Mint (Ubuntu-based) first. The WINE version is open until 7b; the
  guide names the one tested, and the versions the other admin reports.
- **Reported by the WINE admin (2026-11-24):** Debian 12 (kernel 6.1), first with WINE 8.0, now WINE 11.
  His first trial found three problems, see 7f.
- **WINE 9 or later (2026-11-24):** programs from Rust 1.78 on import `ProcessPrng` from
  `bcryptprimitives.dll` before `main`, and WINE has it from the 8.x development series, so from 9.0 in a
  stable release. Debian 12's own WINE (8.0) cannot start hd2sm. Its operators use WineHQ's packages; Ubuntu
  24.04 and Mint 22 ship 9.0. The alternative was the 32-bit Windows 7 target (`i686-win7-windows-msvc`,
  tier 3, nightly), which is not taken.
- **Display:** both headless (Xvfb) and a desktop session are supported.
- **DirectPlay:** Microsoft's, through winetricks, may be downloaded; the guide tells operators to do so.
- **32-bit Windows:** not a target. 7c's changes are expected to make it work, but it is not tested.
- **CI:** no WINE job for now. W2 (7b) and the acceptance (7h) run on a Linux machine by hand.

Order: 7c, 7d (except what needs W2), 7e and 7g can be done on Windows before a Linux machine is ready;
7b, 7f and 7h need one.

---

## 18. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| DS will not run in session 0 (**confirmed by S1**: crash within 2 s; fine as SYSTEM in an interactive session) | Service mode impossible | Run hd2sm and the servers under a dedicated auto-logon account (§14) |
| A server whose ports are taken starts anyway and moves its query port (S5) | hd2sm would read another server's reply or none | Reserve and check the whole port block; replies are accepted only if `hostport` matches (done) |
| Player-table address wrong for some DS builds | No IPs → no IP bans | Exe profiles + sanity checks; name bans still work via the query; `tools/spikes/s4/locate_player_table.py` profiles a new build; ask on the community for other builds |
| `kickplayer <n>` is not bounds-checked by the DS (S4) | A slot number past the 32 reserved records makes the server act on unrelated memory (no crash seen in the live check, outcome undefined) | Kick only slots the last player read showed in use; the admin console refuses `kickplayer <number>` |
| The DS saves its settings, **password included in plain text**, to `XDServer_<port>.txt` in its game folder while it runs; a killed or crashed DS leaves it behind (live check) | Anyone who can read the instance folder reads the join password | Instance folders readable only by the service account and admins (ACLs set by `setup`); the file is never linked; hd2sm deletes a leftover one after every exit (6h) |
| Typed commands dropped or mangled under load | Missed kicks/messages | One writer per server, delays tuned in S6, effect checks (player gone, map changed) with retries |
| Kick-based bans | Banned player is in the game for about 10–20 s: the server's kick takes 6–10 s to land, and it does nothing while the player is still loading. A kick sent during loading crashed the client in the live check. | Done: act only once the player is in the game (+0x3C set), with a 90 s fallback (§6.4); retested with the client; nothing better without patching the DS |
| DS writes into hard-linked files | Base and other instances corrupted | Read-only base files, S2 copy list, `verify` |
| Public actions used for griefing | Map cycling, restart spam | Strict gates, cooldowns, per-IP limits, per-server toggles, audit + admin events |
| Reference code creeping in during implementation | Licence contamination (GPL-3.0) | Reimplementation rules (§3.3); review new modules against them |
| DirectPlay removed from future Windows | DS stops working | Out of the manager's control; `doctor` reports it clearly |
| The server hosts under WINE only with Microsoft's DirectPlay DLLs (Phase 7) | Each operator downloads them through winetricks; WINE updates could break hosting | Reported working (W1); the guide says how to install them and names the WINE versions tried; doctor checks they are in the prefix |

---

## 19. Open questions for the project owner

1. ~~Reuse spectre's GPL-3.0 code or reimplement? Which licence?~~ **Decided 2026-11-11: reimplement**
   (§3.3), licensed **MIT OR Apache-2.0** (`LICENSE-MIT`, `LICENSE-APACHE`).
2. ~~**Hosting**: S1 ruled out a service (the servers crash in session 0). Is the host a VPS or dedicated box
   where an auto-logon session is acceptable?~~ **Decided 2026-11-12:** an auto-logon session, with hd2sm
   started by a Scheduled Task at logon (Phase 6i).
3. **Exes**: Sabre Squadron DS only, or also the original `HD2DS.exe`?
4. **Self-service defaults**: thresholds and cooldowns in §11.1 OK? Should "next map" ever let the visitor pick
   a map from the rotation? Is a third-party CAPTCHA acceptable if abuse appears?
5. **Mod hosting**: serve client downloads from the manager (bandwidth) or link to external hosting? Upload size
   cap? *As built in 4c:* both (a version's players' package is a stored zip or an https link); uploads are
   capped at 1 GiB by default (`[mods] max_upload_mb`), larger mods are added at the host.
6. **Sign-in**: local accounts only, or Discord/OIDC sign-in for clan admins later?
7. **Privacy**: how long to keep player IP history and public-action logs (EU players → GDPR)? *Built in
   6f:* configurable (Installation settings), defaults 90 days for visits and IPs, 30 for public actions,
   180 for events and 365 for the audit log, IPs optionally dropped sooner, and "forget a player".
8. **Metrics retention**: 7 days at 1 min and 90 days at 15 min — enough? *Configurable since 6f.*
9. **Name**: keep "hd2sm" or choose another.
