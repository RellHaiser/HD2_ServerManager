# Live check — the real server, with and without a player

Status: **done (2026-11-11): Part A in runs 1–2, Part B and C in run 3.** The ban-enforcement finding from
run 3 is fixed in hd2sm and passed a retest with the game client (run 4, at the end of "Run 3"). **Run 5
(2026-11-12)** is the Phase 3 acceptance (3e): bans by name, IP and both, a 2-minute ban, a name with a
space, and clan mode sides. All passed. **Run 6** (no client) tried Phase 4b's instances on the real server
and found DirectPlay's helper holding a game folder open. **Run 7** (no client) tried Phase 4d's mods on an
instance. **Run 8** is the Phase 4 acceptance (4e): a vanilla and a modded server side by side; passed.
**Run 9** is the Phase 5 acceptance (5e): the public site's self-service on the real server with a player;
passed. **Run 10** is the Phase 6 acceptance (6l), from the release zip in a fresh folder: passed after three
fixes it found. **Run 11** checked lifting the co-op limit to 32 players on the real server. **Run 12** ran a LAN server under hd2sm. **Run 13** patched out the server's CD-key check so two players on the shared GOG/Steam key could both join. **Run 14** proved the LAN-relay prototype: an internet server shown in the LAN browser, with the join refused at the connect gate (the remaining patch). **Run 15** verified the finished LAN relay: hd2sm's own relay listed the server in the LAN browser and a client joined through it.

## Run 15 (2026-11-13): the finished LAN relay ([09](09-lan-relay.md))

Setup: as run 14, but with the relay built into hd2sm (commit `0154ea1`) instead of the Python prototype. The
`live` profile had both `skip_cdkey_check` and `lan_relay` on; the release `hd2sm.exe` ran the server and the
relay on the host (`192.168.1.29`), listed publicly with your consent while it ran (~20:34–20:37 local). A
client on `.32` in the game's LAN browser.

| Check | What happened | Result |
|---|---|---|
| doctor | A **LAN relay** row: "UDP 31567–31568 free for the relay", alongside the recognised build and free game ports. | Pass |
| Launch | The server started with `cdkey_check_skipped`, `connect_gate_opened` and **`relay_started {game_port:31567, link_port:31568}`** all logged; the hd2sm process bound `0.0.0.0:31567` and `0.0.0.0:31568` (the in-process relay). | Pass |
| In the LAN browser | The internet server **appeared in the `.32` client's LAN list** through hd2sm's own relay (no prototype script). | Pass |
| Join | The client **joined** (password `live`): slot 0, `in_game`, a `player_joined` event at 20:35:48. The same join was refused in run 14; the connect-gate patch makes it succeed. | Pass |
| Relay address | The player's address read **`192.168.1.29`** (the relay's), not the client's `.32`: relayed players share the relay's IP, so an IP ban would hit them all (name bans still work) — the documented limit. | As expected |
| Stop | Stopped through the API: `quit`, exit 1, stopped at 20:37:15; hd2sm then stopped; the relay ports were released and no server, manager or relay process was left (your game client aside). | Pass |

So the whole LAN relay works live: hd2sm lists an internet server in the LAN browser and a LAN-browser client
joins it with no CD key. Not covered: more than one player through the relay at once, and a relay for a server
not on the hd2sm host (an off-host standalone relay, still out of scope).

## Run 14 (2026-11-13): LAN-relay prototype ([09](09-lan-relay.md))

Setup: server `live` in internet mode with the verdict patch (`skip_cdkey_check`) on, at `192.168.1.29:11101`,
listed publicly with your consent while it ran (~18:14–18:26 local). The prototype relay
(`tools/spikes/relay/lan_relay.py`) on the server's machine (`.29`), forwarding UDP `31567/31568` to the
server. A client on `.32` in the game's LAN browser.

| Check | What happened | Result |
|---|---|---|
| Relay forwards to loopback | First try forwarded enumeration to `127.0.0.1:11101`: no reply, server never appeared. The server's DirectPlay host port binds the LAN address (`192.168.1.29:11101`) only, not loopback. | Found the addressing rule |
| Enumeration forwarding | Relay re-pointed at `192.168.1.29:11101`. The internet server **appeared in the `.32` client's LAN list**. The relay log showed the enum query forwarded and the server's reply returned from the relay's address. | Pass (the risky unknown; can't be tested offline) |
| Join through the relay | The client ran a full DirectPlay connect handshake through the relay (the 190-byte join request and the server's replies on 31567), then a flood of unanswered packets on the 31568 channel. The server took **no player** (`num_players` 0) and the client showed **"CD key not valid!"** — with the verdict patch on. | Pass: the connect gate, not the verdict, is the obstacle |
| Stop | Server stopped (`quit`, exit 1), supervisor stopped, relay killed; the public listing ended; no server, manager or relay process left (your own game client aside). | Pass |

So the relay approach works and the one thing left is the connect-gate patch ([09](09-lan-relay.md): Sabre
`0x77e7c6`, HD2DS `0x77e396`, `0f 85` → `90 e9`). Not covered: the full chain with the gate patched (a LAN
client actually joining); that is the next live test once the patch and the hd2sm relay are built.

## Run 13 (2026-11-13): skip the CD-key check (6n), two players on the shared key

Setup: the run 8 base install (`H:\HD2_LiveCheck`, read-only) and its `live` instance
(`H:\hd2sm_instances_check\live\game`, Sabre Squadron, build 2004-10-18); hd2sm at commit `695dcc3` with a
throwaway data folder; the server on port 11101, `domain internet`, password, objectives (Alps3, Africa1),
listed publicly with your consent while it ran (16:46–16:55 local time). This machine's registry CD key is
the shared `1234-5678-9abc-dddf`. Two game clients joined: client 1 from `H:\HD2_Unmodified`
(`192.168.1.32`), client 2 (`192.168.1.29`), each reading the same shared key.

| Check | What happened | Result |
|---|---|---|
| One player, patch off | Client 1 joined the unpatched server with no trouble: slot 0, in game, a `player_joined` event. A single client on the shared key is fine. | As expected |
| A second player, patch off | Client 2 joined the same server on the same key and was **bounced with a CD-key message**. The server stayed at 1/32; no second slot, no `player_joined`. The breakage: the shared key is rejected for a second player. | Pass (breakage reproduced) |
| Patch on | `skip_cdkey_check` turned on, the profile reactivated, the server restarted (quit, exit 1, new process). The new process logged **`cdkey_check_skipped`**, which fires only after `WinHost` verified `74 16` at `0x78BB06` in the live process and read it back as `90 90`. Hosting again 3 s later. | Pass |
| Both players, patch on | Both clients rejoined on the shared key and **both got in**: slot 0 `Test` (`192.168.1.32`) and slot 1 `=RpR=RellHaiser` (`192.168.1.29`), both in game, two `player_joined` events (16:52:27, 16:52:58), read from the server's memory. The join a minute earlier had been refused. | Pass |
| Stop | Stopped through the API: `quit`, exit 1, stopped at 16:55:41; the public listing ended. hd2sm then stopped; no server or manager process left. | Pass |

So on the real 2004 Sabre build the patch does what the disassembly said: without it the server enforces the
key check and rejects a second player on the shared key; with it every verdict is KEY_GOOD and both players
join. The in-process byte verification (the `cdkey_check_skipped` event) ran on the live server, not just the
file on disk.

Note: client 2 was on a different LAN address (`192.168.1.29`), so if it is a second machine it presented its
own copy of the shared key; either way the server's key check refused the second join and the patch removed
that refusal. Not covered: a build other than the two 2004 ones (hd2sm leaves such a server checking keys with
a warning, tested only offline), and the `HD2DS.exe` patch site `0x78B6D6` on a real server (byte-verified in
the shipped exe offline; this run used the Sabre build).

## Run 12 (2026-11-13): a LAN server

Setup: the run 8 install (`live`), hd2sm at the LAN change; LAN only, so nothing listed on the internet.

| Check | What happened | Result |
|---|---|---|
| Which ports, and any status reply | Started by hand with `domain local`: with `port 11101` before it, as hd2sm writes it, the server still hosted on UDP 31567, bound to the computer's LAN address, and 31568 on all addresses. No reply on any of them, or on 11101/11104: not to hd2sm's status request, nor to GameSpy's `\status\` and `\info\` text queries. (So `docs/01-reference-analysis.md`'s "`port` before `domain local` keeps both" does not hold for the hosting port.) | Settled the design |
| Running under hd2sm | `live` given a LAN profile (`hd2sm profile set … --activate`: the LAN warning, saved). `doctor`: "UDP 31567–31568 free (a LAN server)". Started through the control API, marked running 2 s later from its open port, and still running 70 s on: no false "unresponsive", which would come at 60 s. | Pass |
| A player, with you | You joined from the game: one player in the table read from memory, in game, with an address, and a `player_joined` event. So bans and kicks work for LAN players. | Pass |
| Stop | Stopped through the API: `quit`, stopped. `live` put back on its internet profile. | Pass |

## Run 11 (2026-11-13): 32 players in co-op

Setup: the run 8 install; `live` (port 11101) given a co-op profile (Libya1, Libya2) with `maxclients 32`,
listed publicly with your consent while it ran (08:52–08:53 local time). No player joined.

| Check | What happened | Result |
|---|---|---|
| With the change | Started, then the status reply showed: `game_type` Cooperative, map Libya1, **`max_players` 32**. The event log has `coop_limit_lifted` (32). | Pass |
| Before the change | The same profile started by the previous release: Cooperative, Libya1, **`max_players` 6**. | As expected |

Not tried: more than 6 players actually in a co-op game.

## Run 10 (2026-11-12): Phase 6 acceptance (6l), from the release zip

Setup:
- the release zip built by `tools/release/package.py` from a release build, its SHA-256 and `SHA256SUMS`
  checked, unpacked into a fresh scratch folder;
- `hd2sm.toml` copied from `hd2sm.example.toml`, changed only to test ports, the public site on loopback, and
  two-step sign-in off for the test admin;
- the data: copies of two scratch databases. One holds the stand-in servers (fake-ds) `alpha` and `bravo`
  (schema 13); the other is the oldest one, schema 1, in a folder of its own;
- the real server for the player checks: the run 8 install (`live`, port 11101, listed publicly with your
  consent while it ran, 22:56–23:06 local time), run by the release program;
- you ran `hd2sm setup --apply` in an elevated prompt; everything else ran as your account.

| Check | What happened | Result |
|---|---|---|
| Pre-update backup | The release program opened the schema-1 copy: `pre-schema-1-….zip` written, then the schema updated 1 → 13. | Pass |
| Upgrade with the servers taken over | `alpha` started by the build from before 6k, which was then stopped (`hd2sm stop`; `alpha` kept running). The release program then took it over: same process, no restart. Two more upgrades the same way later in the run (programs swapped while stopped, the second time through the task). | Pass |
| A server created on the admin site and deleted | Through the admin API, as the test admin: `charlie` from the base install `Standin` (registered from a copy of the stand-in's folder, files made read-only). Built in under a second: 2 files, both hard links. Started; later stopped. Deleting was refused without sudo, then done with it. The instance folder was gone; the base files were still there and read-only. | Pass |
| Restart all, staggered | `alpha` and `charlie` running; restart all from the admin API: `alpha` restarted at 04:32:52 UTC, `charlie` 29.9 s later, both running again. | Pass |
| Prometheus | `GET /metrics` on the control API: 24 families, 52 samples; states, players, maintenance, and the two restarts counted as `requested`. | Pass |
| Maintenance holds off the watchdog and the public restart | `alpha`'s watchdog on, 3 minutes of maintenance, then `fake_crash`: crashed and not restarted (the watchdog restarts after 10 s otherwise). Its public page said "Under maintenance … about 2 minutes left", with both buttons off and the reason. A restart posted anyway was refused with `maintenance`. At the end of the maintenance `alpha` was started within 4 s. | Pass |
| Daily backups | A fresh folder takes a catch-up backup a minute after start (none in the last 26 h); the one set for 22:44 came at 22:44:00. | Pass |
| Restore | With hd2sm stopped, `hd2sm restore` of the 22:44 backup; the database it replaced was saved first. | Pass |
| `setup` | The change list: two firewall rules (one per stand-in server) and the data folder's permissions; DirectPlay and its setting already right; the hosts file skipped (no `gamespy_host`). **`--apply`, first try:** the permissions were set (4 folders, 10 files; `icacls` showed SYSTEM, Administrators and your account only), but both rules failed: the firewall refuses the stored game folder's `/` separators (bug 1). **Second try** with that fixed: the rules were made, but the check afterwards misread their ports (bug 2). With that fixed, `setup` found nothing left to change. | Pass after two fixes |
| Autostart | `autostart install` (task for your account, pointing at the test folder), `autostart start`: hd2sm answered within seconds and took `alpha` over. `hd2smw.exe` and `hd2sm.exe` ran with no window, at normal priority. `hd2sm stop`: the task went back to Ready, last result 0. Then `autostart remove`: no task left. Not tried: starting at a real sign-in. | Pass |
| Welcome message, with you | On `live`, the welcome "Welcome {name} to {server}: hd2sm acceptance test": you saw it in game once you were in. | Pass |
| Restart when empty, with you | Asked with a 10-minute limit while you played: waiting (`restart_waiting`, 1 player). You left at 05:00:47.6 UTC; the restart came at the same instant and the new process started 1 s later. You saw no message while it waited: by design the countdown starts 5 minutes before the limit (see below). | Pass |
| Stopping the real server afterwards | My stop request was mangled by the shell, and hd2sm was then stopped while `live` still ran. `hd2sm server stop live` and a new start took `live` over **but left it running** (bug 3). An explicit stop also changed nothing, because nothing stored changed. Stopped by setting it to run and then to stop: it quit cleanly. | Bug 3, fixed |

**Bugs found and fixed:**
1. **Firewall program path.** Firewall rules named the exe by the stored game folder joined with `\`. A folder
   stored with `/` gave `C:/…/game\HD2DS_SabreSquadron.exe`, which Windows Firewall refuses ("The application
   contains invalid characters"). A short name (`ABCDEF~1`) would also not match the running process's path.
   `setup::program_path` now gives the file's real full path: long names, `\`, no `\\?\`.
2. **Port ranges in stored rules.** Windows stores a port range as `LPort2_10=11101-11104` and a single port as
   `LPort=`. Only `LPort` was read, so a correct rule looked wrong. Both are read now; the test uses the string
   Windows 11 stored.
3. **A server set to stop while hd2sm was not running stayed running when taken over.** At start the actor
   only started servers meant to run. A server it had taken over that was meant to be stopped is now stopped
   with `quit`. Tested in the actor tests, and live with `alpha`: taken over, `quit`, exited in 1 s.

**Seen, not changed:** while a restart waits for players, nothing is said in game until the countdown, 5
minutes before the limit. With a 10-minute limit, a player who leaves within 5 minutes hears nothing. A
notice when the wait starts would help; it is a later change.

**Not covered:** the release workflow on GitHub (no tag pushed), the task starting at a real sign-in or in a
locked auto-logon session, and the test firewall rules' effect on traffic from outside.

## Run 9 (2026-11-12): Phase 5 acceptance (5e), self-service on the real server

Setup:
- the scratch install from run 8 (the read-only base and the instances on `H:`), hd2sm at commit `c2ab321`;
- the public site on 127.0.0.1:18080 only;
- `live`: port 11101, session "hd2sm 4e vanilla", vanilla, `domain internet` with a password, listed
  publicly with your consent while it ran (15:36–15:39 local time);
- its public page listed, both actions on: restart after 60 s unresponsive with a 15 min cooldown, next map
  after the map has run 60 s with a 1 min cooldown, and **1 action an hour per address** so that the
  limit could trip within the run.

| Check | What happened | Result |
|---|---|---|
| A responsive server refuses restart | Hosting Alps3 2 s after the start. The button was disabled ("The server is answering, so it does not need a restart."); the restart posted anyway was refused with `answering`. | Pass |
| A busy server refuses next map | You joined; the page showed 1/4 and "Someone is playing.", and next map posted was refused with `players` (1). | Pass |
| No IP in any public response | With you in the player table (your LAN address read from the server's memory, as the admin event log shows), none of `/`, `/s/live`, `/s/live?result=players&n=1`, `/api/public/servers` and `/api/public/servers/live` held an IPv4 address. | Pass |
| Next map on the empty server, from a browser | After you left, "Load next map" pressed in the browser pane (Chromium: a real form post, so the same-site check met a browser's headers). `nextmap` went in, the map changed Alps3 → Africa1 0.8 s later, and the request saw it: "The next map is loading."; the rotation showed Africa1 now, Alps3 next. | Pass |
| The limit trips | When the map had run 60 s and the cooldown had passed, the button was on again; pressed by the same address: refused with `limit`, "try again in 59 minutes". The map stayed. | Pass |
| An admin-stopped server is not started | `hd2sm server stop live`; a public restart posted while it was stopping was refused with `stopped_by_admin` (the store already said stopped), and the server stopped and stayed stopped: no game process afterwards. | Pass |
| What was kept | `public_actions`: 5 rows (answering, players, done "from Alps3", limit, stopped_by_admin), all with the same 32-character hash and no address; one audit entry `public.next_map` (actor `public`, the hash, no address). | Pass |

Not covered on the real server: a public restart of a hung or crashed server, which needs the server to
hang or crash. fake-ds covered it: a hung fake-ds restarted from the page in 5d's try, and a crashed one in
the 5e test (`tools/fake-ds/tests/public_site.rs`).

## Run 8 (2026-11-12): Phase 4 acceptance (4e), vanilla and modded side by side

Setup:
- the scratch base install from runs 6–7 (`H:\HD2_LiveCheck`, read-only), instances and mod library on `H:`;
- hd2sm at commit `a5738e7`;
- the mod: one of your released mods (pistol aiming: 75 model files, 2 table files and a readme), added at the
  host from its release zip;
- two servers:
  - `live`, port 11101, session "hd2sm 4e vanilla", vanilla;
  - `modded`, port 11201, session "hd2sm 4e modded", vanilla + the mod (663 files, all hard links);
  - both `domain internet` with a password, listed publicly with your consent while they ran (13:54–13:56
    local time).

| Check | What happened | Result |
|---|---|---|
| Both at once | `hd2sm run`, both started: hosting after 3 s and 2 s, both "Alps3, Objectives, 0/4" in the status query, player tables read, each process in its own instance folder. One DirectPlay helper, started by hd2sm, working directory `C:\WINDOWS\SysWOW64`. | Pass |
| Vanilla identical to the base | With both running: `instance verify live` all 585 files match; compared file by file (path, size, SHA-256) with the base install's manifest: 585 = 585, none missing, extra or different (runtime files aside). The modded folder is the base plus exactly the mod's 78 files. | Pass |
| Removing the mod restores vanilla | On the admin site (Instance tab of `modded`, while it ran): mods emptied, saved ("rebuild needed"), Rebuild. The job stopped the server at 13:55:55 (`quit`, exit code 1), built 585 links in 3 s, started it at 13:55:59; hosting again at 13:56:02. The vanilla server ran on untouched (same process) and so did the shared DirectPlay helper, the case that failed before run 6's fix. `modded` is now identical to the base, file by file; the base verifies unchanged. | Pass |
| Stop | Both stopped together at 13:56:32 (`quit`, exit code 1); no server, helper or hd2sm process left. | |

Not covered: a player joining the modded server (a client needs the same files; Phase 5 serves the download).

## Run 7 (2026-11-12): mods on an instance (Phase 4d, no client)

Setup: run 6's base install and instance (`H:\hd2sm_instances_check`), the mod library on the same volume
(`H:\hd2sm_mods_check`). Two scratch mods: CMP 2.4.8's `Maps_U` and `Text` folders zipped from the installed
CMP (1,009 files, 80 MB unpacked; read only), and one changed CMP text file, to make a conflict.

| Step | Result |
|---|---|
| `hd2sm mod add` | The zip in 3 s; the one-file mod at once. |
| `hd2sm instance mods live cmp-part@2.4.8 textfix@1`, `instance list` | "rebuild needed" |
| `hd2sm instance build live` | 13 s: 1,143 files (585 + 1,009 − 451 replaced), all hard links; 451 base files replaced; 1 file from two mods (a CMP text file, the later mod's), shown by `instance show`. |
| `instance verify`, doctor | All 1,143 files match; "Mod files in instances: hard links". |
| The real server from the modded folder | Started through `WinHost` (LAN, the `live_directplay` test), still up after 8 s, quit, folder renamed at once. |
| Back to vanilla (`instance mods live none`, build) | 3 s, 585 links; every file's path, size and hash equal to the base's (runtime files aside). The base verifies unchanged. |
| Instance tab (browser) | Plan saved from the form; Rebuild started a job whose box polled every 2 s and reloaded the page when done (2 s, the files cached); the conflict listed; "Check every file" reported all 1,143 files matching. The server stayed stopped throughout, so nothing was listed. |

Afterwards the instance was put back to vanilla and the two scratch mods were deleted.

## Run 6 (2026-11-12): instances on the real server (Phase 4b, no client)

Setup: the scratch copy `H:\HD2_LiveCheck` from run 5 (586 files including run 5's `log.txt`), registered
as base install `vanilla` (its files are now read-only); `paths.instances = H:\hd2sm_instances_check`, so on
the same NTFS volume; server `live` stopped. The server was started by hand in LAN mode (`domain local`,
never listed) wherever it had to run.

| Step | Result |
|---|---|
| `hd2sm base add` | 586 files, 2.9 GB hashed in 1 min 47 s with a debug build: SHA-256 was unoptimised in dev builds, now fixed. |
| `hd2sm doctor` | "Instances from vanilla: hard links: H:\hd2sm_instances_check is on the same NTFS volume". |
| `hd2sm instance build live --base vanilla` | 585 hard links (`log.txt` left out), every file re-read and matched, 95 s with the slow hash; the server's folder moved to `H:\hd2sm_instances_check\live\game`. |
| `hd2sm instance verify live` | All 585 files match, 5 s with the optimised hash (partly from the disk cache). |
| The real server from read-only links | `Creating H&D2 Server v1.12`, `Loading mission Alps3`, `Game running`; `quit` exits with code 1. It wrote only `log.txt`, which verify ignores; my start script showed as "added". |
| Rebuild right after the server quit | **Failed** three times out of three: "the process cannot access the file because it is being used by another process" when renaming `game` to `game.old`, even after 5 s of retries. It worked when run again a minute later. |
| Cause | The server starts DirectPlay's helper `C:\WINDOWS\SysWOW64\dpnsvr.exe` (command line `"dpnsvr.exe"`), whose working directory is the server's game folder, read from its process environment block: `H:\hd2sm_instances_check\live\game\`. It lives until about 20–25 s after the last DirectPlay program exits, is shared by all of them (a second server start reused the running one), and Windows cannot rename a folder that is a process's working directory. So with several servers, the folder of whichever started the helper stays locked while any runs. |
| Fix tried by hand | `dpnsvr.exe` started from `C:\Windows\SysWOW64` first (0.5 s or 1 s before the server): the server used it (one helper), hosted, and its folder could be renamed straight after `quit`. A helper with no clients exits by itself after about 20 s. |
| Fix in hd2sm | `WinHost` starts the helper from its own folder before each launch unless one runs. The ignored live test `live_directplay` (`HD2SM_LIVE_GAME_DIR`) launches the server through `WinHost`, quits it and renames the folder at once: **passed**. |
| Swap retries | Kept (5 s) for files held briefly by other programs; a failed swap now removes `game.new` and leaves the folder as it was. |
| Base after all this | `hd2sm base verify vanilla`: all 586 files match. Its files stay read-only; a file's link count goes back to 2 (base and instance) after each rebuild. |

Not covered here: running under `hd2sm run` from an instance (it needs `domain internet`, so a public
listing), a second volume (copies), mods (4c/4d) and two servers at once (4e).

## Run 5 (2026-11-12): Phase 3 acceptance (3e)

Setup:
- a fresh full copy of `H:\HD2_Unmodified` at `H:\HD2_LiveCheck` (585 files, 2.8 GB);
- hd2sm from this workspace (commit `a4431fa`) with a throwaway data folder: server `live` on port 11101,
  an objectives profile (Alps3, Africa1, password, 4 players, `auto_team_balance` off), `domain internet`,
  so it was listed publicly, with your consent, while it ran (09:38–09:59 local time);
- you joined from `H:\HD2_Unmodified\HD2_SabreSquadron.exe` on the same PC, seen at `<LAN address>`;
- a script polled the status query every 0.5 s and logged each change of the player rows.

Bans were added with the CLI, which hd2sm picks up within 30 s. Times are from hd2sm's event log.

| Check | What happened | Result |
|---|---|---|
| Sides | On Axis the status query gave **`team_` 0**. Switching to Allied counted as a death (score −1), then **`team_` 1**. On every join, `team_` was **2** for 7–13 s while you chose a side. | hd2sm's reading (an index into the team table: 0 Axis, 1 Allied) is right; 2 means "no side yet", which never counts as either side |
| Clan mode, wrong side | Clan mode turned on (Allied for tag `ZZ`, 30 s) while you were on Allied without the tag: profile applied 09:43:56, `clan_warned` 09:43:57 (you saw the warning), `player_kicked` rule `clan` 09:44:27, gone 7 s later. | Pass. You did not switch: the objectives game has no respawns, so switching would have cost your life and ended the round again |
| Clan mode, other side | Rejoined and chose Axis: `team_` 2 for 7 s, then 0; no warning. | Pass |
| IP-only ban (#1) | Added 09:47:19 while you were in the game; message and kick 09:47:47; gone 8 s later. | Pass |
| Name-only ban (#2, exact name) | Added before you joined. Joined 09:48:48 → `kick_deferred` while loading → message and kick 09:48:56 once in the game; gone 9 s later. | Pass |
| Combined, both required, other IP (#3: your name + 203.0.113.7) | Joined 09:50:17 and played; nothing happened, 0 hits. | Pass: no false match |
| Combined, both required (#4: your name + your address) | Added 09:51:32 while you were in the game; kick 09:51:49; gone 8 s later. | Pass |
| 2-minute ban (#5, name) | Added 09:52:18, ends 09:54:18. Joined 09:53:01 → deferred → kicked 09:53:09. `ban_expired` logged at **09:54:18**. Joined again 09:54:50 and stayed. | Pass |
| Name with a space (`hd2sm test`) | The memory read, the status query and the `player_joined` event all gave `hd2sm test` exactly, and the side lookup by name worked (`team_` 2 → 1). | Pass |
| `kickplayer "hd2sm test"` (typed through the admin console) | Sent 09:57:21; you were gone 7 s later. | Pass: **the quoted form works**, the S6 question left open in run 3 |
| Ban written `HD2SM  Test` (#6: capitals, two spaces) | Joined 09:58:32 → deferred → kicked 09:58:38; gone 8 s later. | Pass: names match ignoring case and extra spaces |
| Hits | #1, #2, #4, #5 and #6 one hit each; #3 none. | One hit per join, as designed |
| Stop | `quit` 09:59:08, exit code 1, stopped. The only new file in the copy is `log.txt`. | As in runs 1–4 |

You reported the ban message before the kick for bans #1, #2, #4 and #6 (for #5 you only reported the kick),
and you rejoined without trouble after all seven kicks.

Changed because of the run:
- No behaviour change was needed. The comments that called the side mapping unchecked now give the
  confirmed values. A test now also covers 1 → Allied and 2 → no side.
- The clan mode hint in the profile editor says players are checked once they have chosen a side, and that
  in games without respawns switching sides costs the player their life for the round.
- The ServerManager importer's clan note asks you to check that the side is the one the clan plays.
  ServerManager stored axis as 0 and allied as 1, the same numbers as the server, but how its code compared
  them is still unclear ([06](06-legacy-formats.md), open question 6).
- `hd2sm events --help` said "newest first", but it prints the latest events oldest first. The help now
  says so.

Not checked here:
- warned on the clan's side, then switching in time and staying: covered by the tracker tests only;
- the whitelist on a real server: it kicks through the same path as bans;
- bans added in the admin site, which reach the server at once instead of within 30 s.


## Run 3 (2026-11-11): Part B with a player, and Part C

Setup:
- the internet-mode server from run 2;
- you joined from `H:\HD2_Unmodified\HD2_SabreSquadron.exe` on the same PC, through the server lists;
- `dump_players.py --watch 0.5 --hex` logged every change to the table.

The player's name is written `<player>` here.

| Step | Result |
|---|---|
| B1 join | Joined over LAN from the same PC; the server saw the client at **`<LAN address>`** (the PC's own address on the LAN). |
| B2 record | Slot 0: id `0x14F9CB1A`; the IP's four bytes, in address order; name `<player>` at +8. hd2sm's `slots` showed the same, the status query listed the name (team 2, ping 5), and hd2sm logged `player_joined` with slot and IP. **S4 confirmed at runtime.** |
| B3 `listplayers` | Printed `0. <player>` in the server console: its number is hd2sm's slot. |
| B4 `asay` | Of an 80-character ruler, **44 characters** were visible ("…E123"). hd2sm splits at 43, which is safe. The cut may depend on character width (the ruler was mostly digits), so 43 stays. |
| B5 kick by slot | hd2sm refused `kick {slot: 5}` ("no player in slot 5 at the last read") and typed nothing. `kick {slot: 0}` took effect **about 6 s** after typing. The client showed "You were disconnected by admin", chat "`<player>` was disconnected by admin". Record afterwards: id 0, first name byte 0 (the rest stays in memory), IP kept, **+0xA2 = 1**, cleared about 20 s later. |
| B6 rejoin | Slot 0 reused with a new id (`0x1499CB1A`); still 1 record. |
| B7 kick by name | `kickplayer <player in lower case>` did nothing in 10 s (**case-sensitive**); the exact name kicked after about 8 s. A name starting with `=` is fine. The quoted form for names with spaces works (run 5). |
| B8 IP ban | Kicked on join; the ban counted hits. But **you saw no ban message**: hd2sm typed it the moment the record appeared, while the client was still loading. Kick 1 (typed while loading) did nothing; kick 2 (10 s later, after the player was in the game) took effect 7 s later. **2 hits for one join.** |
| B9 name ban (`contains "<clan tag>"`) | **Two joins, both kicked while still loading. Your client became unresponsive and crashed.** The first join: three kicks while loading, `kick_failed`, the client dropped about 2 min later. The second: three kicks, dropped after 27 s. Neither ever had +0x3C set. The ban was revoked at once. |
| B10 `nextmap` on an empty server | Works and advances the rotation (Africa1 → Alps3 → Africa1), 1–2 s per change. The map had also rotated by itself once during the session. |
| C stop | `quit`, exit code 1, state stopped. The watcher and hd2sm then ended; nothing left running. |
| C2 files | Across all three runs, compared with the file list taken first: **only `log.txt` is new** (plus my `manual_lan.txt`); `XDServer_<port>.txt` exists only while the server runs. No existing file (game data, `mpmaplist.txt`, configs) was modified by starts, play, map changes, kicks, quits or kills. |

**The finding: wait until the player is in the game before acting on a ban.**
- +0x3C is 0 while a player loads and becomes non-zero once they are in the game, 7–10 s after connecting
  in these runs.
- `kickplayer` sent while +0x3C is 0 never took effect, and these were the joins where the client hung and
  crashed. So hd2sm's current enforcement, which messages and kicks at the first read, can crash a banned
  player's game, fails to remove them, and sends a ban message nobody sees.
- Proposed change:
  - the player layout learns a "ready" field (`+0x3C` non-zero);
  - enforcement sends the ban message and the first kick only once the player is ready, with a long
    fallback (for example 90 s) for a client that never gets there;
  - a ban hit counts once per join, not once per kick attempt;
  - kicks are retried after about 15 s, since a kick takes 6–10 s to land.
- **Implemented after run 3:**
  - `PlayerLayout::in_game_offset` (0x3C on the real server) and `SlotPlayer::in_game`;
  - the ban tracker defers until in game, with a `kick_deferred` event and a 90 s fallback; a ban lifted
    meanwhile is dropped, and retries also wait;
  - `KICK_RETRY_AFTER` is 15 s, and ban hits count only the first kick attempt;
  - admin kicks by slot are refused while the player loads;
  - fake-ds models loading players (`fake_connect`, `fake_spawn`; kicks ignored meanwhile), and the
    end-to-end test checks the wait.
- **Retested with the client (run 4, 2026-11-11), passed.** IP ban #3 was set before you joined:

  | Time | |
  |---|---|
  | 19:46:46 | You connect, still loading (+0x3C = 0) |
  | 19:46:47 | `kick_deferred`, nothing typed |
  | 19:47:02 | You're in the game (+0x3C set), after 16 s of loading |
  | 19:47:04 | Ban message lines, then `kickplayer 0` (attempt 1), at the next enforcement read |
  | 19:47:10 | Kick landed 6 s later; record freed |
  | 19:47:12 | `player_left` |

  You saw the ban message, then the kick, and the client stayed responsive. One attempt, **one ban hit**.
  The ban was then revoked and everything stopped.

## Run 1 (2026-11-11): what happened

Setup:
- `H:\HD2_LiveCheck`, a full copy of `H:\HD2_Unmodified` (582 files).
- The server exe hash matched the built-in Sabre Squadron profile.
- hd2sm with a throwaway data folder, the server on port 11101 with `domain local`, as decision 2 below
  recommended.

**`domain local` does not work with hd2sm.**
- The server ran the whole start script but hosted DirectPlay on **31567** (on the LAN address, plus UDP
  31568 on all addresses) instead of 11101.
- **No port answered the GameSpy status query** (31567, 31568, 31570, 31571, 11101 and 11104 were tried).
- The code explains it: the console's `port` command sets the port *and switches the domain to internet*.
  With domain local, the server advertises the fixed port 0x7B4F = 31567. This is also why `port` must
  come before `domain`.
- hd2sm therefore never saw the server up. After 120 s it logged "start attempt 1 failed: not hosting" and
  started attempt 2, as designed, until stopped.
- → `check_profile` now rejects `domain local`, and plan §8.4 says why. Parts A2–A6 and B need
  `domain internet` (see "Next").

Checked without hd2sm (the server started by hand in LAN mode, typed into with the helper):

| Check | Result |
|---|---|
| Load address | `0x400000`, as the PE header says |
| Player table before anyone joins (A3) | start = end = a heap address (not null); capacity pointer 32 × 196 bytes further on; the reserved records read empty (id 0, empty name). [03](03-spike-s4-player-table.md) is corrected. |
| Typing into the real console | Works: posted `WM_CHAR` + Enter reaches the window titled "Hidden & Dangerous II Console" (class `WndConsole`). |
| `quit` | The server exits within 0.3 s with **exit code 1**. hd2sm's terminate also uses 1, but hd2sm records an exit during a stop as expected either way. |
| hd2sm stop while starting | `quit` typed, exit within 1 s, state stopped |
| A7 `kickplayer 0`, `31`, `255` on a fresh server | **No crash.** 0 and 31 hit reserved empty records. Past the reservation the "record" is unrelated memory: slot 32's id read 0x8B569E61, slot 255's was text. The server acts on that garbage (undefined; no crash in 3 s). The static "fault at address 0" prediction was wrong for a hosting server. |
| Console window (S7 glimpse) | The server shows its own console window even though hd2sm starts it with `SW_HIDE`. It is custom-drawn with no child controls, so `WM_GETTEXT` returns only the title. Reading its output needs memory reads or a screenshot. |
| Files the server wrote (S2) | `log.txt` (engine banner, CPU/OS detection; rewritten at each start) and **`XDServer_11101.txt`**, its effective settings including **the join password in plain text**. That file shows the server kept `maxfreq 50` where hd2sm typed `maxfreq 0`, as the rule check predicted. The server **deletes it on `quit` but leaves it behind when killed or crashed** (checked both ways). hd2sm removed its own `hd2sm_start.txt` on exit. |

Also changed because of the run:
- Comments and docs that claimed an address-0 fault are corrected.
- fake-ds now reserves its array when it starts hosting, like the real server.
- Plan §8.2 and §18 gained the password-in-a-file risk.

## Run 2 (2026-11-11): Part A in internet mode

You accepted a public listing for the session. Same profile, but `domain internet`, password "live" and
port 11101.

| Step | Result |
|---|---|
| A2 start | Running after 7–8 s. The status reply: hostname "hd2sm live check", version **1.12**, game type `Objectives`, map Alps3, 0/4 players, password and expansion flags set, extra key `hostport = 11101`. Sockets: DirectPlay on `<LAN address>:11101`, and UDP 11102, 11103 and 11104 on all addresses, with the query on 11104 (S5: the server uses the whole `port..port+3` block). |
| A3 through hd2sm | Build recognised; `slots: []` (not unavailable); CPU, memory, handles and threads sampled. The dump agreed: 32 reserved, 0 records. |
| A4 restart via the API | **First try failed:** the new process started without its script, never hosted and sat in "starting". **Cause, a bug in hd2sm:** the old process's exit deleted `hd2sm_start.txt` in a background task, and that deletion landed after the restart had written the new script. **Fixed:** the actor now waits for the deletion. A new actor test checks that every launch finds its script; it fails reliably on the old code. **After the fix**, three restarts in a row: `quit`, exit (code 1), relaunch, hosting again in 4–5 s each. |
| A5 kill the server | Unexpected exit, state "crashed", watchdog restart after the 10 s backoff, hosting again 14 s after the kill. The settings file was left behind by the kill and rewritten by the new process. |
| A6 kill hd2sm, start it again | The server kept running; the new hd2sm logged "took over the running server process 16740". One server process; status and player read working. |
| Stop | `quit`, exit code 1, state stopped; the server deleted `XDServer_11101.txt`. hd2sm then ended, so nothing is left running. |

With A2–A6 the plan's Phase 1 real-server acceptance items pass: start, stop, crash → restart, restart and
takeover.

## Part B — what is left

Part B needs you at the game client, with the server listed publicly while it runs (as agreed):
1. I start it, about 10 s.
2. You join.
3. I go through B2–B10, then stop it again.

How the client finds an internet-mode server on the same PC is still open. Possibilities: the LAN list, the
internet list (needs the router to loop back to your public address), or the client's join-by-address
option if it has one.

## Before run 2: the options considered

The rest of Part A (A2–A6 under hd2sm: recognition through hd2sm, restart, kill → watchdog, takeover) and
all of Part B need **`domain internet`**. The server then answers the status query on port + 3. But with
your hosts file it also sends heartbeats to the community master at 78.47.255.224, so it would be **listed
publicly** while it runs. Ways forward:

1. **Accept the listing** for the session: a password-protected "hd2sm live check" for about 30 minutes.
   Outward-facing, so only on your say-so.
2. **Keep it unlisted:** you temporarily block it from the master, either with an outbound firewall rule for
   `H:\HD2_LiveCheck\HD2DS_SabreSquadron.exe` to 78.47.255.224 or by commenting out the GameSpy lines in the
   hosts file. That is your change to make, not mine. Unknown until tried: whether the query responder still
   runs when the master is unreachable.
3. **Part B in LAN mode without hd2sm:** you join the LAN server; I check your record with
   `dump_players.py` and kick with `type_line.py`. This confirms S4 fully (id, IP, name, slot, reuse) and
   the S6 kick questions. hd2sm's own reading and its bans would wait for 1 or 2.

How the client finds an internet-mode server on the same PC is also open. Possibly the LAN list through
DirectPlay's enumeration service, or the internet list, which needs the router to loop back to the
public address.

## What it settles

| Item | Question | Part |
|---|---|---|
| S4 at runtime | Does a real server's record array look as [03](03-spike-s4-player-table.md) says? Expected: null until someone joins; then the id at +0, the IP at +4, the name at +8; slot 0; freed records reused. | A, B |
| hd2sm on a real server | Does hd2sm recognise the build and read slots, IPs and names? Do its bans kick a real player? | A, B |
| Phase 1 acceptance | Start, graceful stop, crash → watchdog restart, restart, takeover — on the real server | A |
| S6 (part) | `kickplayer <slot>`, `kickplayer <name>` (also with a space), visible `asay` length, `nextmap` on an empty server | B |
| S4 hazard (optional) | Does `kickplayer 0` on a server nobody has joined crash it, as the code says? | A |
| S2 (data point) | Which files does the server write in its folder during a session? | A–C |
| S7 (glimpse) | What does the console window print (`listplayers`, kicks, errors)? | B |

## Decisions for you

1. **Folder.** hd2sm writes `hd2sm_start.txt` into the server's game folder, and the files the server
   itself writes are unknown (that is S2).
   - **Recommended:** a full copy of `H:\HD2_Unmodified` to `H:\HD2_LiveCheck` (2.9 GB; H: has 41 GB free),
     deleted afterwards. The client runs from `H:\HD2_Unmodified`, so client and server have the same
     content. A file list before and after gives the S2 data point.
   - Hard links are not used: if the server writes into a linked file, it would change the original.
2. **Kept local.** Your hosts file points the GameSpy names at 78.47.255.224 (added by spectre), so a server
   with `domain internet` would be listed publicly. The test profile uses `domain local`, a password, port
   **11101** (clear of the default 11001 in case the client uses it) and `maxclients 4`. *Run 1 showed that
   hd2sm cannot supervise `domain local`; see "Next".*
3. **The crash test (A7, optional).** On a freshly started copy, I type `kickplayer 0` into the console
   window directly, bypassing hd2sm, which refuses it. If the server crashes as expected, that confirms
   the hazard and also tests crash → restart. It only touches the scratch copy. Recommended: yes.
4. **Firewall prompt.** Windows may ask whether `HD2DS_SabreSquadron.exe` in the new folder may use the
   network. Traffic on this PC (the client joining over loopback or the PC's own address) does not need
   it. Cancel, or allow private networks only.

## Tools

- `hd2sm` from this workspace with a throwaway data folder: its own config, API on `127.0.0.1:18730`.
- [`tools/spikes/live/dump_players.py <pid>`](../tools/spikes/live/dump_players.py) prints the raw records,
  read-only and independent of hd2sm: begin/end pointers, then each record's id, IP, name, the flags at
  +0xA1/+0xA2 and the join time at +0xA8. `--hex` adds bytes; `--watch 2` prints again on changes.
- [`tools/spikes/live/show_console.py <pid>`](../tools/spikes/live/show_console.py) shows or hides a
  server's console window. hd2sm starts it with `SW_HIDE`, but the real server shows its own window
  anyway (run 1).
- [`tools/spikes/live/type_line.py <pid> <line>`](../tools/spikes/live/type_line.py) types one raw line into
  the console, as hd2sm does but without its checks. For deliberate tests on the scratch copy only.
- [`tools/spikes/live/read_console.py <pid>`](../tools/spikes/live/read_console.py) prints the window texts
  of the server's windows. On the real server that is only the title (run 1).
- All four have been used on the real server in run 1, and the dump on `fake-ds` as well.

## Part A — without a client (me, about 10 minutes)

| Step | Action | Expected | If not |
|---|---|---|---|
| A1 | Copy the install to `H:\HD2_LiveCheck`; record a file list (path, size, time) | — | — |
| A2 | Throwaway hd2sm data folder: `server add live --port 11101 --game-dir H:\HD2_LiveCheck`, a profile from the template with `domain = "local"`, a password, `maxclients = 4`, two objective maps; `hd2sm run` in the background; `server start live` | Running within seconds; the status query answers with the session name and the first map | The server log/window and `hd2sm events` say why: DirectPlay missing (Windows feature, needs you as admin), port in use, script rejected |
| A3 | API snapshot and `dump_players.py` | Build recognised (no "unrecognised server build"); `slots: []`, not unavailable; dump: begin 0, "no record array yet" | A hash mismatch means the copy is not the profiled build; any read error is a finding for 03 |
| A4 | `POST /api/servers/live/restart` | A new process, running again | Supervisor bug or start problem on the real server |
| A5 | Kill the server process (`taskkill /F`) | Watchdog: crashed → restart after the backoff → running | — |
| A6 | Kill hd2sm, start it again | The same server pid is taken over, no second process | Takeover record or adoption problem |
| A7 | *(optional, decision 3)* Restart the server so nobody has joined; show its console; type `kickplayer 0` | The server faults (address 0); the watchdog restarts it | No crash: the read is guarded somewhere the analysis missed (write it up, keep the hd2sm guard anyway) |

## Part B — with you at the client (about 20 minutes)

| Step | Who | Action | Expected |
|---|---|---|---|
| B1 | you | Start `H:\HD2_Unmodified\HD2_SabreSquadron.exe`, Multiplayer, LAN, join "hd2sm live check" with the password; tell me your player name | You are in the game. If the server is not listed, try the client's join-by-address option with 127.0.0.1 if there is one. If neither works, a second PC is needed, so Part B stops here. |
| B2 | me | `dump_players.py --hex`, API snapshot, status query | One record, slot 0: id non-zero and not `0xFFFFFFFF`; IP = 127.0.0.1 or this PC's LAN address; name = yours; flag +0xA2 clear; join time set. hd2sm shows the same slot, IP and name; the query lists your name. |
| B3 | you | In the console window I show, type `listplayers` and read the line | `0. <your name>`; the number is the slot |
| B4 | me | `asay` with a numbered 80-character ruler (sent as one console line) | You tell me the last visible character, which gives the visible `asay` length (SM assumed 43) |
| B5 | me | `POST /kick {"slot": 0}` | You are kicked (tell me the message). Dump: the record is freed (id 0, name cleared) and stays in the array |
| B6 | you | Join again | Slot 0 reused, with a new id |
| B7 | me | Console `kickplayer <your name>`; if you rejoin with a name that has a space, `kickplayer "<name>"` | Kicked by exact name. The quoted form is the open S6 question. |
| B8 | me / you | `hd2sm ban add --ip <IP from B2> --minutes 10 --reason "live check"`; you join | hd2sm's ban messages (`asay`) then a kick within a few seconds, repeated on each join; the ban's hit count goes up; after `ban revoke` you can join |
| B9 | me / you | The same with `--name <your name>` | As B8, matched by name |
| B10 | you, me | You leave; with the server empty I send `next-map` | The query shows the second map: `nextmap` works on an empty server and advances the rotation |

## Part C — cleanup and write-up (me)

1. `hd2sm server stop live`. Expected: `quit` is typed and the process exits (it turned out to exit with
   code 1, not 0). Then remove the server from the throwaway store and stop hd2sm.
2. A second file list of `H:\HD2_LiveCheck`. The difference from A1 is the S2 data point: new and changed
   files, beyond `hd2sm_start.txt`.
3. Delete `H:\HD2_LiveCheck` only after you confirm. *(Done after the retest, on your confirmation.)*
4. Write the results into [03](03-spike-s4-player-table.md) (runtime section) and the plan's Phase 0
   progress. Fix anything the results contradict, in code and in the docs.

## Results

| Step | Result | Notes |
|---|---|---|
| A2 | Run 1 (LAN): no status query, so never "running". Run 2 (internet): running in 7–8 s | Profiles now reject `domain local` |
| A3 | Recognised build, base `0x400000`, 32 reserved, 0 records, by hand and through hd2sm | Runs 1 and 2 |
| A4 | Passed after fixing a start-script race in hd2sm (3 restarts, 4–5 s each) | Run 2 |
| A5 | Passed: crashed → 10 s backoff → hosting 14 s after the kill | Run 2 |
| A6 | Passed: takeover of the running process | Run 2 |
| A7 | No crash for 0, 31, 255; past 32 the server reads garbage | Run 1 |
| B2 | Record confirmed: id, IP (the LAN address), name, slot 0; hd2sm and the query agree | Run 3 |
| B3 | `0. <player>`: listplayers numbering = slot | Run 3 |
| B4 | 44 characters of `asay` visible; hd2sm's 43 is safe | Run 3 |
| B5–B6 | Kick by slot lands in about 6 s; slot guard works; slot reused after rejoin | Run 3 |
| B7 | Kick by exact name, case-sensitive, about 8 s; `kickplayer "<name with a space>"` works | Runs 3 and 5 |
| B8–B9 | Bans kick, but **kicks while loading do nothing and crashed the client**; ban message unseen | Run 3; enforcement change proposed |
| B10 | `nextmap` on an empty server advances the rotation | Run 3 |
| C2 (files written) | Only `log.txt` stays; `XDServer_<port>.txt` (password) exists while running, deleted on `quit`, left behind after a kill; nothing existing modified | Runs 1–3 |
