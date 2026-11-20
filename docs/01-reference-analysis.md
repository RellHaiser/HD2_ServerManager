# 01 — Reference analysis

What the two existing Hidden & Dangerous 2 server managers in `..\references` do, how they do it, and what
the new manager has to replicate. Every fact here is tagged with where it came from:

- **[SM]** ServerManager (Object Pascal / Delphi 5, v2.9.1.x, `references\ServerManager`)
- **[SP]** spectre (Rust, GPL‑3.0, `references\spectre`, last commit 2026‑06‑07)
- **[PORT]** the HD2 source port (`G:\Programming\HD2 Source Port\C++\src`). It is a port of the **client**
  exe (`HD2_SabreSquadron.exe`), not of `HD2DS_SabreSquadron.exe`. The dedicated server almost certainly shares
  the console command processor, but nothing tagged [PORT] has been checked against the DS binary yet.

Nothing in this document has been verified against a running dedicated server as part of this planning work.

---

## 1. ServerManager [SM]

### 1.1 Shape

| File | Role |
|---|---|
| `common.pas` | Remote-protocol command ids, packed records `TServerInfo`, `TUserInfo`, `TServerConfig`, `TServer` |
| `Server\HD2ServerService.pas` (3,250 lines) | Everything: config file, TCP remote-admin server, 1 s timer (watchdog/bans/messages), process start/stop, console typing |
| `Server\DSDataReader.pas` | UDP status query of each DS (GameSpy v2 style) |
| `Server\WSockets.pas` | Small UDP/TCP socket wrapper |
| `Server\TestMain.pas`, `Tester.dpr` | Host window: Start/Stop service, Show/Hide DS consoles, tray menu (`Triconsi.pas`) |
| `Server\config.txt` | Live config (contains real player IPs in its ban list — do not copy into fixtures) |
| `Hook.txt`, `Memdump.txt`, `capture.txt` | Reverse-engineering notes (addresses, a player-table dump, captured join packets) |

Despite the "service" naming it is a normal GUI process (`Tester.exe`) that starts the service object from a
form. The remote "configurator" GUI that admins used is **not** in the reference — only the server side of its
protocol is. That client plus the host form is the "Windows GUI" being replaced.

### 1.2 Configuration (`config.txt`)

Hand-rolled sectioned text format: `<ServerManager>`, `<Users>`, `<Servers>` → `<Server>` → `<config>`;
`key = value`, comma-separated lists, `"…"` quoting, `//` comments.

- **Global**: `ServerIP`, `ServerPort` (remote admin TCP, default 2332), `HD2DSPath` (**one** DS exe for all
  servers), `EnableWatchDog`/`WatchdogInterval` (90 s), `EnableMessaging`/`MessagingInterval`,
  `EnableReboot`/`RebootInterval` (parsed, **never acted on**), `EnableForcedMessages`/`ForcedMessages`
  (global announcements), `EnableForcedBanList`/`ForcedBanList` (global bans).
- **Users**: `user = "name","password",level` — plaintext passwords; level 1 = user, 2 = admin.
- **Server**: `name`, `running` (desired state, persisted → autostart on service start), `watchdog`,
  `messages`, `users` (names granted access to this server), `port`, `currentconfig`, then any number of
  `<config>` profiles.
- **Profile (`<config>`)**: `name, domain (Internet/Local), style (Deathmatch/Occupation/Objectives/Cooperative),
  sessionname, maxclients, pointlimit, roundlimit, roundcount, respawntime, spawnprotection, warmup,
  inversedamage, friendlyfire, autoteambalance, 3rdpersonview, allowcrosshair, fallingdmg, allowrespawn,
  allowvehicles, dificulty (Easy/Normal/Hard/Very Hard), respawnnumber, teamrespawn, password, adminpass,
  maxping, maxfreq, maxinactivity, voicechat (0–7), maps (rotation), messages (per-profile announcements),
  banlist, enableautokick, clantag, clanside, clanreserve`.
- Ban entries (global and per profile) are strings `IP:>comment` (comment is usually the player name).

### 1.3 Remote admin protocol (TCP 2332) — to be dropped

- Frame = 2-byte little-endian total length + command byte + payload; NUL-terminated strings; some payloads
  are raw `memcpy` of packed Delphi records (19 bytes of `TServerInfo`, 31 bytes of `TServerConfig`).
- On connect the server sends a random 16-byte "encryption key", but decryption is commented out: **all
  traffic, including passwords, is plaintext**. `ListUsers` returns every user's password to admins. Failed
  logins are written to the log **with the attempted password**.
- Commands: Login(0), Get/PutConfig(1/2), List/Add/Update/DeleteUser(3–6), List/Add/Update/DeleteServer(7–10),
  Get/PutServerConfig(11/12), Start/Stop/RestartServer(13–15), GetStatistic(16, unimplemented),
  PutServerStatus(17, server push), DuplicateServerConfig(19, commented out), ListServerPlayers(20).
- Authorisation: level ≥ 1 for server operations **and** the user must be in that server's `users` list;
  level ≥ 2 for global config, users, add/update/delete server.
- Server status pushed to clients: 0 stopped, 1 starting, 2 running, 3 permanent error, 4 down.

### 1.4 Starting a dedicated server

1. `CreateProcess(HD2DSPath)`, working dir = exe dir, `SW_HIDE`.
2. `WaitForInputIdle` (30 s), find the console window with `EnumThreadWindows`, retitle it
   `HD2 Server Console - <name>`.
3. Type the start script into the window: `PostMessage(WM_CHAR)` per character (10 ms apart), then
   `WM_KEYDOWN VK_RETURN` (25 ms). Script (`BuildScriptForServer`):
   `sessionname "…"`, `domain …`, `dedicated 1`, `port N`, `password "…"`, `adminpass "…"`, `style …`,
   `maxclients`, `pointlimit`, `roundlimit`, `roundcount`, `respawntime`, `spawnprotection`, `warmup`,
   `inversedamage`, `friendlyfire 0|1`, `autoteambalance`, `3rdpersonview`, `allowcrosshair`, `fallingdmg`,
   `allowrespawn`, `allowvehicles`, `cooplives N`, `teamlives 0|1`, `coopdifficulty 1–4`, `maxping`,
   `maxfreq`, `maxinactivity`, `voicechat none|vr12|sc03|sc06|truespeech|gsm|adpcm|pcm`, one `mapname X` per
   rotation entry, then `server`.
4. Sleep 8 s. The server counts as **started** once a UDP status reply has non-empty hostname, version, map
   and game type. Startup timeout 300 s; 3 attempts; then **permanent error** (only retried after a config
   change).

Stop: type `quit`, poll the exit code for up to 10 s, then `TerminateProcess`.

### 1.5 The 1-second timer

- **Crash detection**: `GetExitCodeProcess` every tick → marks the server down.
- **Watchdog**: every `WatchdogInterval` seconds, start servers that are down.
- **Runaway CPU**: kernel+user time delta; if above 80 % of one core continuously for more than 40 s,
  `TerminateProcess` (the watchdog then restarts it). This is ServerManager's only hang detector.
- **Messages**: every `MessagingInterval`, send **every** global and every current-profile message as
  `asay <text>` (a burst, not a rotation).
- **Player table** (on each new status reply): `ReadProcessMemory` the pointer at `0x009D6A4C + 4`, read
  32 slots × 196 bytes; slot +4 = IPv4 (4 bytes), slot +8 = NUL-terminated name. The slot index is used as the
  `kickplayer` id. Spike S4 ([03](03-spike-s4-player-table.md)) found the address right, but the table is a
  vector with an end pointer. The fixed 32-record read stays inside it only because the server reserves
  exactly 32 records (live check). The name field is 52 bytes, and a record is in use only while its id at +0
  is non-zero.
- **Bans**: for each player with side < 2 not already kicked, compare their IP with the global list
  (if enabled) and the current profile's list. On a hit: three `asay` lines ("… is banned", "contact admins",
  "will be kicked"), `kickplayer <slot>`, remember the name in `KickedPlayers` until the player disappears.
  **IP only — no name bans, no expiry, no reason beyond the free-text comment.**
- **Clan auto-kick** (`enableautokick`): judging by its messages ("is non clan side player", "please select
  non-clan side"), a player whose name lacks `clantag` and who joins the clan's side gets `asay` warnings then
  `kickplayer "<name>"`. The code tests `team <> clanside`, so how team numbers map to `clanside` values must be
  confirmed before porting (the server's own numbers are 0 Axis, 1 Allied: [04](04-live-check.md), run 5).
  `clanreserve` (reserved slots) is a comment, never implemented.

### 1.6 Live config changes

`PutServerConfig` diffs the new profile against the old (`RebuildScriptForServer`). For the **current**
profile, changed values are typed into the running server immediately:
`maxclients, pointlimit, roundlimit, roundcount, respawntime, spawnprotection, warmup, inversedamage,
friendlyfire, autoteambalance, 3rdpersonview, allowcrosshair, fallingdmg, allowrespawn, allowvehicles,
cooplives, teamlives, maxping, maxfreq, maxinactivity, domain, coopdifficulty, password, adminpass`.
Changes to `sessionname`, `style`, `voicechat`, the map rotation, or switching profile return
"server needs restart" instead.

### 1.7 Status query (`DSDataReader.pas`)

- UDP to `127.0.0.1:(port + 3)`; request `FE FD 00 43 4F 52 59 FF FF FF` (GameSpy v2 "all info" with request id
  `CORY`).
- Reply after a 5-byte header: NUL-separated key/value pairs until an empty key — `hostname, gamever, mapname,
  numplayers, maxplayers, gamemode, gametype, isdedicated, password, voicechat, expansion`; then a player
  section (count byte, field names `player_ score_ deaths_ ping_ team_`, values); then a team section (count
  byte, `team_t score_t`, values `axis`/`allied` scores).
- This is the cheapest source for map, player names, scores, pings and teams, and it doubles as the
  "is the server responsive" probe. It carries no IPs.

### 1.8 Other

- Daily log files `hd2serverlog_dd-mm-yyyy.txt`.
- `mpmaplist.txt` parsing for the map picker; `Save_maplist_names` writes a trimmed
  `mpmaplist_<server>.txt` per server — but every server still runs from the single shared install, so this
  only affects the picker, not what the DS loads.
- Commented-out memory patches to raise the 32-player cap: SS DS at `0x007A29F0`/`0x007A2A0A`
  (`cmp eax,6`), HD2DS at `0x007A25C6` (`cmp eax,0x20`). The per-exe addresses suggest the **two DS exes have
  different code layouts**, so the player-table address should not be assumed to be the same for both.

### 1.9 Defects not to port

Plaintext/logged passwords; unused encryption; single shared install; `DeleteServer` shift loop indexes `[a]`
instead of `[b]` (corrupts the list); timer status broadcast indexes `Threads[a]` instead of `[b]`; CPU sample
adds the kernel-time high word into user time; 300 s startup timeout; `RebootInterval` never implemented;
everything runs on one UI-thread timer with `Sleep` calls inside (8 s per start blocks all other servers).

---

## 2. spectre [SP]

### 2.1 Shape

Cargo workspace: `spectre-core` (data model, DS script builder, `mpmaplist.txt` parser),
`spectre-ui` (egui desktop app; the server utility backend lives here: watchdog loop, DS helper, HTTP server,
prerequisites wizard), `spectre-web` (embedded HTML/CSS/JS for the server utility, shown in WebView2 or
served over HTTP). The DTA unpacker and editors are placeholders (2-byte files).

### 2.2 Data model (`spectre-core\src\server.rs`, JSON `content\server_utility\hd2_server_config.json`)

- `ServerManager` (global): `enable_watchdog`, `restart_interval_days`, `enable_forced_ban_list`,
  `forced_ban_list`, `log_rotation_days`, `enable_automated_announcements`, `automated_announcements`,
  `automated_announcement_interval_minutes`, `enable_restart_announcements`, `use_global_announcements`.
- `User` { username, password, privilege_level } — kept for compatibility, **not used for any auth**.
- `Server`: name, running, watchdog, messages, users, port, `use_sabre_squadron`, **per-server**
  `hd2ds_path` / `hd2ds_sabresquadron_path` / `mpmaplist_path`, `available_maps_by_style` (derived),
  current_config, configs, per-server announcement list/interval.
- `ServerConfig` = SM's profile fields plus `admin_username` (never sent to the DS — the console has
  `adminpass` and `adminlogin` only [PORT]), `enable_whitelist`, `whitelist`.

### 2.3 Starting a dedicated server (`ds_launch.rs`)

Writes the script to `spectre_ds_<name>.txt` **next to the DS exe** and starts
`<exe> -cmd -exec <file>` (cwd = exe dir) — no typing. The script order is described as "matches known working
scripts": `sessionname, style (lower-case), mapname…, maxclients, pointlimit, roundlimit, roundcount,
allowrespawn, respawntime, spawnprotection, friendlyfire, inversedamage, warmup, autoteambalance,
3rdpersonview, fallingdmg, domain, [port, password, adminpass — internet only], allowvehicles, maxping,
maxfreq, maxinactivity, voicechat, autorestart 0, coopdifficulty, cooplives (0 → -1), allowcrosshair,
spawnonstart 0, teamlives, dedicated 1, server`. File ends with `\r\n\r\n`.

Why `port` is skipped for local games: in [PORT] the `port` command also forces the domain to internet
(`settings->unknown174 = 1`). Sending `port` after `domain local` would silently flip the server to internet.

Two servers sharing one install write two script files into the same folder — isolation is per script name
only. Mods cannot differ between servers.

### 2.4 Runtime (`main.rs` watchdog loop, `ds_helper.rs`)

Runs inside the egui frame loop every 5 s, re-reading the JSON config from disk each time:

- **Crash watchdog**: PID not alive → start again (no backoff, no attempt limit, no hang detection).
- **Scheduled restart**: if `restart_interval_days > 0` and `last_restart.txt` is older, restart **all**
  servers; optionally announce T-5 min / T-1 min / T-10 s / "Restarting now" first.
- **Announcements**: one message per interval, cycling through the list (rotation, unlike SM's burst);
  global list for all servers or a per-server list. `asay` is truncated to **43 characters** (empirical limit,
  presumably the in-game chat width; the console buffer itself is 0x104 bytes [PORT]).
- **Ban / whitelist enforcement** (`enforce_player_lists`): same memory table as SM (`0x009D6A4C + 4`,
  32 × 196, IP +4, name +8), **used for both HD2DS and SS exes** (the `_use_sabre_squadron` flag is ignored).
  Global list, then profile list, then whitelist (kick anyone not on it). On a hit: one `asay`
  `"<name> is banned. Reason: <comment ≤ 21 chars>"`, then `kickplayer <name>` **unquoted** — this breaks for
  names containing spaces. Join/leave events are logged by diffing slots.
- **Console input**: `PostMessageW(WM_CHAR)` per UTF-16 unit, 2 ms apart, then `VK_RETURN`; the window is
  found by `EnumWindows` + PID, preferring a title containing "CONSOLE". Announcements to several servers are
  sent from ad-hoc threads, so two senders to the same window can interleave characters.
- **PID persistence**: `{port: pid}` saved to `spectre_config.json`; on start, PIDs that are still alive are
  re-adopted (no check that the PID still belongs to a DS — PID reuse risk).
- **Logs**: `spectre_app.log` plus `spectre_app_<port>.log`, timestamped, truncated after
  `log_rotation_days`; HTTP request log capped by size.
- **Player count / list** for the UI: from the memory table, not the UDP query.

### 2.5 Web UI and its security (`server_utility_http.rs`)

- axum on `0.0.0.0:<port>` (default 8765). `GET /` serves the single-page UI with the initial config
  **and the IPC token embedded in the page**. `POST /api/ipc` requires header `X-Spectre-Token`.
- The token is `SHA-256("spectre-server-utility-ipc-v1:" + MachineGuid)` — deterministic per machine. Anyone
  who can reach the port can `GET /` and read it, so on `0.0.0.0` there is effectively **no authentication**.
  No TLS, no users, no roles.
- Actions: `save` (the browser posts the **entire** server list; the backend overwrites the config),
  `start`, `stop`, `start_all`, `stop_all`, `get_running`, `get_players`, `get_log_content`,
  `refresh_mpmaplist`. Exe paths are checked for file name (`HD2DS.exe` / `HD2DS_SabreSquadron.exe`) and
  traversal.
- `stop` is `TerminateProcess` straight away (no `quit` first).

### 2.6 Prerequisites wizard (`server_prereqs.rs`) — worth keeping as a "doctor" check

- DirectPlay Windows feature (DISM / PowerShell detection, DISM enable; elevated via UAC).
- Registry `HKLM\SOFTWARE\WOW6432Node\Microsoft\DirectPlay8\IPAddressFamilySettings`: DWORD 2 for
  `HD2DS`, `HD2DS_SabreSquadron`, `HD2_SabreSquadron`, `hd2`. **Keyed by exe name** — instance copies must
  keep the original exe file name.
- `hosts` entries pointing the GameSpy host names at the community master (78.47.255.224) so Internet servers
  get listed.

### 2.7 Map catalogue (`mpmaplist.rs`)

Parses `mpmaplist.txt` `<GAMESTYLE type="…">` / `<MAP name="…">` (multi-line and multi-map-per-line tolerant,
with tests). Style tags: `hd2multiplayer` → Objectives, `teamplay` → Occupation, `deathmatch`, `cooperative`.

---

## 3. Console facts from the source port [PORT]

`net_console_commands.cpp` holds the keyword table and processor. Relevant to the new manager:

| Keyword | Behaviour |
|---|---|
| `nextmap [name]` | Server, after hosting: change to the next rotation map (or the named one). **This is the command for the public "load next map" action.** |
| `restart` | Server, after hosting: `StartNextRound()` (restarts the round, not the process). |
| `kickplayer <n>` / `kickplayer <name>` | Number → kick that player index; word (quotes allowed) → kick by name. |
| `listplayers` | Prints `"%d. %s"` for each connected player (index and name). |
| `asay <rest of line>` | Admin chat to everyone; buffer 0x104 bytes. |
| `mapname <name>` / `removemap <name>` | Add / remove a rotation map; both work while a game is running (possible hot rotation edits). |
| `listmaps` | Prints the maps per style. |
| `exec <file>` | Runs a file; lines are read as `%99[^\n]` (**99-char line limit**); a last line without a newline is not run; a file starting with an empty line runs nothing. |
| `quit` | Graceful exit. |
| `vote`, `voteyes`, `adminpass`, `adminlogin`, `svcmd`, `listobjectives`, `floodprotect`, `dumpentity` | Present; not needed by the manager. |

- One console line can hold **several commands**: the processor loops over tokens until the end of the line.
  Quoted values end at the next `"` with no escaping. A session name such as `x" quit "` would therefore run
  `quit`. Every value sent to the console must be validated, not just quoted.
- The token reader (`ReadConsoleToken`) skips spaces, tabs, `>`, and a `-` that is directly followed by a
  letter or digit. Consequences found while implementing `hd2sm-core::console`:
  - ~~**Negative numbers cannot be typed**: `cooplives -1` reads as `cooplives 1`.~~ Wrong for the dedicated
    server: spike S6 found `maxping -5` sets -5, and the official server launcher writes `cooplives -1` for
    "no limit" in cooperative games. hd2sm offers -1 as "no limit" (and spectre's 0 = no limit → -1 works).
  - A token whose first character is a digit or `-` is a **number even inside quotes**. A password, admin
    password, session name or map name starting that way is never set — the command just prints the current
    value.
  - `password ""` sets the session's password flag even though the password is empty; both references send
    it for servers without a password.
  - The empty token `""` matches the empty keyword in the table, whose id is 0, so it acts as `maxclients`.
  - An unterminated quote makes the original read past the end of its buffer.
- `port` also switches the domain to internet. ServerManager typed `domain local` and then `port`, so its
  local servers ended up on the internet domain; spectre skipped `port` for local servers, leaving them on the
  default port. Sending `port` before `domain local` keeps both.
- `exec` reads lines with `%99[^\n]`: the rest of a longer line runs as the next command line.
- Roles: `GAME_ROLE_SERVER = 1`, `CLIENT = 2`, `LOCAL = 7`. While the start script runs everything is local;
  once hosting, the DS is server-only, so `sessionname`/`style`/`domain` no longer apply and `asay` takes the
  rest of the line as text.
- Rule clamps applied by the game: `maxclients` ≤ 32 (≤ 6 in cooperative), `roundlimit` 1–99,
  `respawntime` 3–5940, `warmup` 1–5940, `spawnprotection` ≤ 15, `cooplives` ≤ 99, `coopdifficulty` 1–4
  (cooperative only). `sessionname` and `style` only take effect before hosting (so they need a restart, as SM
  assumed).
- The client exe derives its game directory from its own module path and `SetCurrentDirectory`s to it; the
  registry holds only `LS3D_setup`, the CD key and language. If the DS behaves the same, a copy of the game
  folder with its own exe is a self-contained instance. **To be verified for the DS.**

---

## 4. Feature inventory and parity matrix

"Keep" means the new manager must do it; "Improve" means keep the behaviour but fix the listed weakness.

| # | Feature | SM | SP | New manager |
|---|---|---|---|---|
| 1 | Multiple servers, each with named config profiles, one active | ✔ | ✔ | Keep |
| 2 | All profile rules (§1.2) incl. voice codec, coop difficulty/lives | ✔ | ✔ | Keep, validate against game clamps (§3) |
| 3 | Map rotation editor from `mpmaplist.txt` catalogue | ✔ | ✔ (+shuffle, sort, random add) | Keep, per instance (modded maps appear) |
| 4 | Start / stop / restart, start all / stop all | ✔ | ✔ | Keep; graceful `quit` first |
| 5 | Desired-state autostart on manager start (`running` flag) | ✔ | — | Keep |
| 6 | Re-adopt running DS processes after manager restart | — | ✔ | Improve: verify PID + creation time + exe path |
| 7 | Script delivery | typing | `-cmd -exec` file | `-exec` file per instance; typing only for runtime commands |
| 8 | Start confirmation via status query, retry ×3, permanent error | ✔ | — | Keep, configurable timeout |
| 9 | Crash watchdog | ✔ (interval) | ✔ (5 s) | Improve: backoff, crash-loop limit |
| 10 | Hang detection (CPU runaway > 80 % for 40 s) | ✔ | — | Keep + query-timeout and window-hung signals |
| 11 | Scheduled restart | config only | ✔ (days, all servers) | Improve: per-server schedule, optional "wait until empty" |
| 12 | Restart countdown announcements | — | ✔ | Keep |
| 13 | Announcements: global + per server/profile | ✔ (burst) | ✔ (rotate) | Keep both modes, split > 43 chars |
| 14 | Live apply of hot-changeable rules, restart-required flag for others | ✔ | — | Keep |
| 15 | Global ban list | ✔ (IP) | ✔ (IP) | Improve: name and/or IP, reason, expiry |
| 16 | Per-server ban list | ✔ (per profile) | ✔ (per profile) | Improve: per server (not per profile) |
| 17 | Kick with in-game reason message | ✔ (3 lines) | ✔ (1 line) | Keep, kick by slot index |
| 18 | Whitelist | — | ✔ | Keep |
| 19 | Clan auto-kick by tag/side | ✔ | fields only | Keep |
| 20 | Clan reserved slots | comment | field only | Optional (later phase) |
| 21 | Player list with IPs | ✔ | ✔ | Keep (admin only) |
| 22 | Join/leave events | — | ✔ (log) | Keep, store as player sessions |
| 23 | Users with levels and per-server grants | ✔ | stored, unused | Replace with RBAC (global / per-server roles) |
| 24 | Remote management | TCP 2332, plaintext | HTTP, token leak | Replace with authenticated HTTPS web UI |
| 25 | Daily / per-server logs, rotation | ✔ | ✔ | Keep (structured + event DB) |
| 26 | Show / hide DS console windows | ✔ | — | Drop for the web UI; local debug flag only |
| 27 | Prerequisite checks and fixes (DirectPlay, registry, hosts) | — | ✔ | Keep as `doctor` (read-only in web UI) + elevated CLI `setup` |
| 28 | Per-server DS exe path | — | ✔ | Replace with per-server **instance folders** |
| 29 | HD2DS vs Sabre Squadron exe choice | — | ✔ | Keep via exe profiles (hash-identified) |
| 30 | Raise player cap by patching memory | commented | — | Out of scope |
| 31 | DTA unpacker / editors | — | placeholders | Out of scope |

New requirements with no equivalent in either reference: performance metrics in the UI, time-limited bans with
auto-lift, name bans, per-instance mod folders, mod download links, public overview and server pages, public
self-service restart and next-map.

---

## 5. Licence note

spectre is **GPL-3.0**. Porting its code (script builder, `mpmaplist.txt` parser, DS helper) into the new
project would make the new project a derivative work that must also be GPL-3.0. ServerManager's licence is not
stated in the reference.

**Decision (2026-11-11): reimplement.** hd2sm copies no code from spectre or ServerManager. It is written from
the behaviour described in this document, the spike findings and the source port. The working rules are in
`02-plan.md` §3.3.
