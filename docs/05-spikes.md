# Phase 0 spikes S1–S3 and S5–S9 — results

Run on 2026-11-11 against the real 2004-10-18 `HD2DS_SabreSquadron.exe`. S4 has its own report
([03](03-spike-s4-player-table.md)); the first live check is in [04](04-live-check.md). The servers ran from
**hard-linked instances** under `H:\hd2sm_spikes` (S3):
- **vanilla:** from `H:\HD2_Unmodified`;
- **cmp:** from `H:\HD2_CMP2.4.8`.

Most runs used a scratch hd2sm, internet mode, a password and ports 113xx, listed publicly while they ran
(agreed). Two runs needed elevation (UAC, agreed): Process Monitor for S2, and PsExec for S1.

The helper scripts are in `tools/spikes`. They use standard-library Python and only touch the process or
folder given.

## Summary

| Spike | Question | Answer |
|---|---|---|
| **S1** | Does the server run as a service (session 0) or a task with nobody logged on? | **No.** As SYSTEM in session 0 it crashed within 2 s (null-pointer read in game code, no sockets bound). As SYSTEM in the interactive session it works fully. **The servers need an interactive session.** |
| **S2** | Which files does it write? | Only `log.txt` (rewritten at each start) and `XDServer_<port>.txt` (its settings, **password in plain text**; deleted on `quit`, left behind after a kill or crash) in its working folder. No existing file is written. No registry values of its own. It reads the **CD key** from `HKLM\SOFTWARE\WOW6432Node\Illusion Softworks\Hidden & Dangerous 2\key`. |
| **S3** | Do hard-linked copies run independently, two with different mods at once? | **Yes.** Vanilla and CMP instances ran side by side and read nothing from the original installs. Afterwards no linked file had been replaced. |
| **S5** | Which ports, and how far apart can servers be? | Game port P (DirectPlay, bound to **one** LAN address) plus P+1, P+2 and P+3 on all addresses; the query is on P+3. Servers 4 apart work. **If ports are taken, it starts anyway and moves its sockets to free ports**, the query port included. |
| **S6** | Console limits | **Typed lines are cut at 49 characters.** Start-script lines of about 108+ characters **crash the server**. Several commands per line work. Negative numbers work. cp1252 text arrives intact. `mapname` works while running, `removemap` does not. `kickplayer "name with spaces"` works. Typed commands are echoed. |
| **S7** | Can console output be read? | **Yes, from memory:** the console object behind `0x009E7EAC` keeps the last 100 lines. The window itself has no readable text. |
| **S8** | Real query replies | Three captured as test fixtures: empty with a password, empty coop, and objectives with one player (name masked). hd2sm's parser reads all three. |
| **S9** | What does a hung server look like? | A frozen server (all threads suspended) is caught by hd2sm's **window-hung** check. It was killed at +38 s and hosting again at +49 s. A hang that keeps the window responsive is untested. |

## S1 — session 0

| Run | Session | Account | Result |
|---|---|---|---|
| `PsExec -s` | 0 | SYSTEM | Crash report `HD2DS_SabreSquadron.RPT` 1–2 s after start. `ACCESS_VIOLATION` at `0x004C0778` (`EAX = 0`), in `FUN_004c0760`, game code doing matrix and vector math, on the main thread. No UDP sockets. `XDServer_<port>.txt` left behind. |
| `PsExec -s -i 1` | 1 (interactive) | SYSTEM | All four sockets bound, query answered. `asay` and `quit` typed from the same session worked. |

- The account is not the problem; session 0 (no interactive desktop or display) is. The likely cause is
  something the engine sets up from the screen, but that wasn't investigated further.
- A scheduled task set to run "whether the user is logged on or not" also runs in session 0. Expected to
  fail the same way; not run.
- A process in another session cannot post keystrokes to the server's window. So the manager, or a helper
  of it, must run in the same session as its servers.
- **Decision for the plan:** run hd2sm and its servers in an interactive session, for example an auto-logon
  user that starts hd2sm at logon. A pure Windows service is out unless it uses a helper process in the
  user's session. See plan §14 and §18.

## S2 — files and registry (Process Monitor)

Trace: one internet-mode session from start to `quit`. It hosted, then `nextmap`.

| Kind | Activity |
|---|---|
| Files written | `log.txt` (overwrite plus 4 writes), `XDServer_11301.txt` (created; deleted at `quit`) |
| Files read outside the instance | Only `C:\Windows\…` (SysWOW64, apppatch, WinSxS, Fonts) |
| Registry values set | None by the game; only Windows' own background-activity record of the exe |
| Registry read (non-Windows) | `HKLM\SOFTWARE\WOW6432Node\Illusion Softworks\Hidden & Dangerous 2\key` (the CD key) |
| Network | 2 UDP packets to 78.47.255.224:27900 (GameSpy, via your hosts file), plus its own ports |

- Across all the runs in [04](04-live-check.md) and here, the base installs' files were never replaced
  (`tools/spikes/s3/make_instance.py --check`).
- **Hard-linked instances are safe for this build.** The two files it writes are new files, not links.
- The CD key is per machine, not per instance.
- About the trace:
  - It used your Procmon. Its saved filter (client only, drop filtered events) was backed up, relaxed for
    the run and restored.
  - Procmon's "last log file" setting now points at the trace.
  - The trace covered the whole machine for a minute and was deleted after summarising.

## S3 — instances

- `tools/spikes/s3/make_instance.py <base> <instance>` hard-links every file. It made 585 links for vanilla
  and 30,634 for CMP, in seconds and using no extra space.
- Both servers ran at once from their instances, on ports 11301 and 11305, and both were supervised by
  hd2sm. The player table was read for both, since they run the same exe build.
- `--check` afterwards: no replaced files. The only new files were `log.txt`, the settings file of a
  crashed or killed run, and my test scripts.

## S5 — ports

- One server binds P on the LAN address only. With several adapters (this PC has three) DirectPlay picks
  one; that needs watching on multi-homed hosts.
- It binds P+1, P+2 and P+3 on all addresses, and the GameSpy query answers on P+3.
- A server started on 11303, inside another's 11301–11304 block, **started and hosted anyway**. It took
  `<LAN address>:11303`, which coexists with the other server's all-address socket, and moved its others to
  11305 and **11309**. Its query answered on 11309, not 11306.
- A manager querying P+3 would get **another server's reply, or none at all**.
- Every reply carries `hostport` (the game port), which shows whose reply it is.
- hd2sm already reserves the full block and rejects overlapping servers. **New:** a reply whose `hostport`
  differs from the server's port no longer counts as that server's (warned once per process).
- Still to add: `doctor` checks that the block is free before a start.

## S6 — console

Measured by typing (posted `WM_CHAR`, as hd2sm does) and reading the console output (S7).

| Probe | Result |
|---|---|
| Line length | 47, 48, 49 characters arrive whole; 50+ arrive as the first 49. **No error.** |
| `exec` line length | 49, 60, 80, 99, 100, 120 characters all ran whole, then the server **crashed** with an access violation at an address made of the 120-character line's text (a stack buffer overflow; about 108+ characters is enough) |
| `maxping 100 maxfreq 30` | both set |
| `maxping -5` | -5; the source port's "negatives cannot be typed" is wrong for the server |
| `maxping 007` | 7 |
| `asay café Šárka ü ß` | arrives as typed (cp1252) |
| `mapname` (no argument) | prints `maps:` and the rotation |
| `mapname Africa4` while running | added to the rotation |
| `removemap Alps3` while running | **no effect** |
| `nextmap` | `Loading mission  Africa1` … `Game running` |
| `kickplayer "Test Player"` | kicked the player named `Test Player` after about 8 s |
| unknown keyword | `Unrecognised command` |

Changes made in hd2sm:
- `MAX_TYPED_LINE_LEN = 49` for everything typed at runtime. Admin console lines over 49 characters are
  refused.
- `MAX_SCRIPT_LINE_LEN = 99` for the start script; it now guards against a crash, not just a limit.
- Passwords are limited to 37 characters, since `adminpass "…"` is typed when a profile changes. Kick-by-name
  names are limited to 36, and map names to 39.
- The tokenizer accepts negative numbers.

## S7 — console output

- The console singleton is at `0x009E7EAC`, and `FUN_007a5570` prints a line.
- Under a critical section at +0x48, it copies the text to the heap and adds it to the **front** of a
  `std::list` at +0x30, with nodes `{next, prev, char *line}` and the count at +0x34.
- It drops the oldest line beyond **100**, then repaints the window.
- `tools/spikes/live/read_console_output.py` reads it from outside.
- Seen lines:
  - startup: `Creating H&D2 Server v1.12`, `Loading mission  Alps3`, `Game running`;
  - echoes: `>command`;
  - replies: `maxping:  100`, `Unrecognised command`;
  - player events: `<name> connected`, `<name> was disconnected by admin`, `<name> disconnected`;
  - round results: `Axis win!`, `Axis wins:2 Allied wins:0`.
- The window is custom-drawn (`WndConsole`) with no child controls, so `WM_GETTEXT` gives only the title.
  The server shows it even when hd2sm starts it with `SW_HIDE`.
- **Possible use (not implemented):** confirm that typed commands arrived, read responses, and take join,
  leave, kick and round events without polling.

## S8 — query replies

The captures are in `crates/hd2sm-query/tests/fixtures`, with tests in `tests/real_replies.rs`:
- `real_objectives_empty_password.bin`;
- `real_coop_empty.bin`;
- `real_objectives_one_player.bin`, with the name replaced by a same-length placeholder.

Keys in order: `hostname`, `gamever` (`1.12`), `hostport`, `mapname`, `numplayers`, `maxplayers`,
`gamemode` (`0`), `gametype` (`Objectives`, `Cooperative`), `isdedicated`, `password`, `voicechat`,
`expansion` (`2`). Then the player table (`player_ score_ deaths_ ping_ team_`) and the team table
(`team_t score_t`: axis, allied).

## S9 — hangs

| Time after freezing every thread | hd2sm |
|---|---|
| +38 s | `ending the server process: WindowHung` |
| +39 s | crashed, restart after the 10 s backoff |
| +49 s | new process hosting |

- With the default policy, query silence alone would have taken 60 s (unresponsive) plus 120 s (restart).
- Not seen: a hang where the game thread spins but the window keeps responding. That would go through
  query silence, or through the runaway-CPU check if it burns CPU.

## Left open

- `doctor` should check that a server's port block is free before starting it. Today it is only enforced
  between hd2sm's own servers.
- Use the console output (S7) for command confirmation and events.
- A spinning-hang test (S9), if one can be provoked.
- `HD2DS.exe` was not run; these results are for the Sabre Squadron build.
- The scratch instances under `H:\hd2sm_spikes` are still there.
