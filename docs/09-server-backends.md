# Server backends

_Started 2026-12-17. The existing code moved behind a backend trait, with no change in what hd2sm does
for the official server; then a second backend for servers that speak the management protocol._

hd2sm manages the official `HD2DS*.exe`, which has no management interface: hd2sm types into its console
window, reads its player table from memory and asks its UDP status port. A rewritten server (the port of
`HD2DS_SabreSquadron.exe`) is to get a real management protocol (JSON-RPC 2.0), and will run on Windows,
Linux, FreeBSD and macOS. To support both, everything hd2sm asks of a game server now goes through one
trait, `ServerBackend` (`crates/hd2sm-supervisor/src/backend/`), with two implementations:
`LegacyBackend` for the official exe and `NativeBackend` for the management protocol
(`docs/10-management-protocol.md`). `AutoBackend` picks between them by the server's executable.

## Where the line is

| Concern | Goes through | Why |
|---|---|---|
| Launch, take over after a restart, notice the exit, CPU and memory samples, end the process | the host: `DsHost` / `DsProcess` (`hd2sm-core::host`; `WinHost` in `hd2sm-win`, `UnixHost` in `hd2sm-unix`) | About the process, whatever the server speaks. A native server on Linux still needs launching and watching: that is `UnixHost`, not a backend. |
| The hung-window check, lifting the co-op limit at launch | the host | Specific to the official exe's process; they stay where they were. |
| Is it hosting, and what is it playing (status, liveness) | `ServerBackend::status` | Legacy: the UDP query (or, for a LAN server, its open port). Native: the protocol. |
| Who is on it | `ServerBackend::players` | Legacy: the memory player table, checked against the query, or the query's names alone. |
| Say, kick, next map, restart the round, quit, hot settings, admin console text | `ServerBackend::send` with a `ServerCommand` | Legacy: typed console lines. Native: requests. |
| Joins, leaves, bans, whitelist, clan mode, welcome messages, announcements, schedules, watchdog | the actor and `enforcement` | Policy, the same for both backends. |

The web layer, the API and the CLI never touched any of these mechanisms: they go through the supervisor's
`Command`s and `ServerSnapshot`s, which did not change. The actor (`actor.rs`) was the only place that
did, and it now holds a backend instead of a status probe, a console writer and the player-table checks.

## The trait

```rust
pub trait ServerBackend<P>: Send + 'static {
    fn capabilities(&self) -> Capabilities;
    fn prepare_launch(&mut self, target: Target, request: &mut LaunchRequest)
        -> impl Future<Output = Result<(), String>>; // its command line, its files
    fn attach(&mut self, process: Arc<Mutex<P>>, game_dir: &Path); // started or taken over
    fn detach(&mut self);                           // it is gone
    fn status(&mut self, target: Target) -> impl Future<Output = Result<Option<QueryResult>, String>>;
    fn players(&mut self, status: Option<&ServerStatus>) -> impl Future<Output = PlayerRead>;
    fn send(&mut self, command: ServerCommand) -> impl Future<Output = Result<(), SendError>>;
    fn take_events(&mut self) -> Vec<BackendEvent>; // what the server pushed; never waits
    fn take_warnings(&mut self) -> Vec<String>;     // reported by the actor like its own
}
```

- `P` is the host's process type. The legacy backend needs it (the console window and memory are reached
  through the process); a native one only needs to know a process is there.
- `Target` (game port, LAN or not) is read from the settings at every call, so a changed port takes
  effect as it did before.
- `Player` is the shape enforcement already used (`Observed`): name, optional slot, optional IP,
  in-game or loading, optional team. Identity is the **name**; slots and IPs are extras some backends have.
- `ServerCommand::log_text` gives the console form for the event log, so logs read as before.
- `BackendEvent` is what a server's pushed events ask of the actor: read the players now, or ask for
  the status now, instead of at the next poll. Joins, leaves and kicks still come out of the same
  tracker; events only make it run sooner. The legacy backend has none.
- `Capabilities` says what a backend can do. Legacy's set is fixed (`LegacyBackend::CAPABILITIES`): local
  only, no pushed events, no chat, hd2sm's own bans, unanswered commands, slots and IPs available. The
  native backend takes its set from the server's `hello`. Nothing reads the capabilities yet; pages can
  use them to grey out what a server cannot do.

Backends are made per server by the factory given to `Daemon::start`; `run.rs` gives every server an
`AutoBackend`.

## Choosing the backend

`AutoBackend` (`backend/auto.rs`) holds one backend of each kind and decides for every process, by its
executable, before it is launched (or, for a process taken over, before it is first talked to):

1. **A build in the exe profiles** (the built-in official builds, plus the host's own profile file) is an
   official server: the legacy backend, and nothing about its launch changes.
2. **Any other build** is tried as a native server: it is launched with `-rpc` and `-rpctokenfile` and
   asked over the management protocol.
3. **If no management server answers while the status query shows the server hosting**, it is an
   official build hd2sm has no profile for (a patched exe, say). hd2sm asks once more, then manages it
   through the legacy backend, warns once, and launches that build without the switches from then on
   (remembered until hd2sm restarts).

Any answer from a management server settles it for that process, a refusal included: a native server
with the wrong token is reported as refusing, not taken for an official one. While an unknown build is
still starting, a command (a `quit`, say) that the management side cannot take goes to the console too.

The official exe finds its switches by searching its whole command line for them (`-cmd`, `-exec`,
`-autorestart`, `-c`, `-join`), as the port's source shows, so the two extra switches mean nothing to it.
That has not been tried on the real exe yet.

## LegacyBackend

`crates/hd2sm-supervisor/src/backend/legacy.rs`. Moved, not rewritten, from the actor:

- the console writer task and the "find the window again" retry;
- the status query, with the check that a reply naming another game port belongs to another server;
- the LAN rule (up while UDP 31567 is open);
- the player-table read, the plausibility checks against the query, and the fallback to the query's names;
- `asay` line wrapping, and the choice between `kickplayer <slot>` and `kickplayer "<name>"`.

Its code is portable and its tests run on any OS with the mock host, but the console and memory it relies
on exist only in `hd2sm-win`'s `WinHost`, so in practice it is Windows-only.

The handover that planned this work expected hd2sm to scrape console output from memory and to lack bans
and join detection. It does neither scraping nor need it: joins and leaves come from comparing player reads
(`enforcement::PlayerTracker`), and the ban list, the whitelist and clan mode are already enforced by kicks.
Nothing reads chat on the legacy server, so `chat_events` is off.

## Behaviour

Unchanged, with one exception: the public site's "next map" gate (`Daemon::query_now`) now asks through
the backend, so a reply on the query port that comes from *another* server (one that names a different
game port) counts as no reply, as it already did for the watchdog. Before, the gate would have used that
other server's player count and map.

The supervisor tests (`crates/hd2sm-supervisor/tests/actor.rs`), the daemon tests (`crates/hd2sm/src/tests.rs`)
and the `fake-ds` tests (a stand-in server with a real console window and query port, through `WinHost`)
pass unchanged apart from building a `LegacyBackend` where they passed a probe.

## NativeBackend

`crates/hd2sm-supervisor/src/backend/native/`, for a server that speaks the management protocol. The wire
types are in `hd2sm-core::management`; `rpc.rs` is the client end of one connection.

- **Launch.** `prepare_launch` makes a token of 64 hex digits, writes it to `hd2sm_rpc_token.txt` in the
  server's folder and adds `-rpc 127.0.0.1:<game port> -rpctokenfile hd2sm_rpc_token.txt` to the command
  line. The TCP port has the game port's number (TCP and UDP ports are separate). With a token set by
  hand (`NativeConfig::token`, the same as `rpctoken` in the server's config) only `-rpc` is added.
- **The token file stays** in the server's folder while the server runs, and after. It is how an hd2sm
  that restarts gets back to a server it left running, and it is rewritten at every launch, so an old one
  opens nothing. It is protected like the rest of the instance folder (and owner-only where the OS has
  file modes). The token is not in hd2sm's store, in events or on the command line.
- **Connection.** One TCP connection, made at the first status request and again after it breaks; each
  starts with `hello`, then `events.subscribe` when the server has events. Every request waits at most
  `NativeConfig::timeout` (1.5 s, like the status query), so a hung server shows as "no status reply" and
  the watchdog treats it as it does a legacy server.
- **Status** is `status.get`, turned into the same `ServerStatus` the UDP query gives. A server that
  answers but is not hosting yet counts as no status, as a legacy server that does not answer yet does.
- **Players** are `players.list`. The slot table is given when every player has a slot; when the list
  cannot be had, the last status's names are used, as the legacy backend does.
- **Commands** are requests (`chat.say`, `players.kick`, `map.next`, `round.restart`, `server.quit`,
  `settings.set`, `maps.add`, `maps.remove`, `console.exec`). A server's refusal comes back as
  `SendError::Refused` with its message; a broken connection as `Unreachable`.
- **Process.** Launching, taking over, watching and ending the process stay with the host. On Windows
  that is `WinHost`, which works for any exe; on Linux, FreeBSD and macOS it is `UnixHost` (below).

Tests: `backend/native/tests.rs` (a stand-in server in the test's process, any OS) and
`tools/fake-ds/tests/native.rs` (fake-ds started with `-rpc` by the real supervisor and `WinHost`: launch
with a token, status, a loading player, a ban's message and kick, next map, quit).

### With the port's server

`tools/fake-ds/tests/port_server.rs` does the same with the real thing, the port's dedicated server
(`HD2DS_Port.exe`, management protocol in its branch `claude/awesome-dhawan-9f1029` on 2026-12-17). It is
not run by default: it needs `HD2SM_PORT_GAME_DIR`, a game folder with the server in it. Run on Windows
with the 64-bit build, no player connected: chosen as native by its hash, hosting after 4 s, status and
an empty player list read over the protocol, a chat line and "next map" sent as requests, the map change
seen, and a stop by `server.quit`.

What it showed and what to know:

- **The exe's name.** hd2sm then started `HD2DS_SabreSquadron.exe` (or `HD2DS.exe`) only, so the port's
  server had to be there under that name. Since the port became OpenHD2, `OpenHD2DS.exe` is a kind of its
  own (`ExeKind::OpenHd2`). Either way its hash is what makes it a native server.
- **Exit code.** The port's server ends with code 1 after `server.quit`, as the original does after
  `quit`; the stop was asked for, so hd2sm does not take it for a crash.
- **Map loads.** The server answers from its game loop: nothing is answered while a map loads, as with
  the status query of the official server. The watchdog's patience is the same for both.
- **`autorestart`.** The server's own watchdog restarts it without the management switches. hd2sm's
  start script sets `autorestart 0`.
- Not tried: players (joins, `in_game`, kicks, bans, chat events), which need a game client.

### On FreeBSD

The same test, and `hd2sm run` end to end, on FreeBSD 14.5 with the port's server built from `devel64`
at `4dde68c3` (2026-12-18; a build from before the management protocol takes `-rpc …` as part of the
start script's file name): hosting after 3 s, status, the token, chat, next map, a takeover by a second
supervisor, and a stop by `server.quit`. With `hd2sm run`: a base install, a built instance, the server
running 3 s after the start, SIGTERM leaving it running, a second `run` refused by the lock, the next
`run` taking it over within a second, and `hd2sm server stop`. The server holds none of hd2sm's files or
sockets (`procstat fds`): only its input pipe, the console log, the archives and its own sockets.

What it showed:

- **Line ends.** The port's server off Windows keeps a CR as part of each script line (`style
  objectives\r` is an unknown command, `mapname Africa1\r` no map), so start scripts end their lines with
  LF there (`script::LINE_END`); Windows keeps CRLF. A `ServerConfigs` file with CRLF is misread the same
  way by the port's server on its own.
- **Copies.** An instance file that is copied rather than linked (a writable base install, a mod, a volume
  without links) is made with the source's mode bits, so `OpenHD2DS` and its libraries stay runnable.
- **The service's account.** Installed as `hd2sm setup` directed, from a release unpacked in `/root` (mode
  750 on FreeBSD), the rc.d service never started: its account could not enter `/root`, and `daemon -f`
  sent the error to `/dev/null`, so `daemon` restarted it every 10 s without a word. A database opened by
  a command run as root was root's too. Now setup and doctor say what stops the account
  (`hd2sm_unix::access`), the rc.d script sends hd2sm's output to syslog (`daemon -S -T hd2sm`), and
  commands run as root are refused once the data folder is the account's, with the `su`/`runuser` line
  to type instead.

## UnixHost

`crates/hd2sm-unix` (no `unsafe`: the standard library and `sysinfo`), what `hd2sm run` uses off Windows,
where only the port's server runs. `ExeKind::exe_file_name` is `OpenHD2DS` there for Sabre Squadron, the
name in OpenHD2's packages (`HD2DS_Port` before), so base installs, instances, doctor and launches all look
for that file. On Windows `ExeKind::OpenHd2` is `OpenHD2DS.exe`, beside the official servers' kinds.

- **Launch**: the exe (made absolute) in the game folder with the request's switches, in a process group
  of its own: Ctrl+C at hd2sm's terminal, or a service stop (systemd's `KillMode=process`, FreeBSD's
  `daemon`, which signals hd2sm alone) leaves it running, as a console window does on Windows.
- **Console**: standard input is the named pipe `hd2sm_console.fifo` in the game folder (mode 600, made
  anew at each launch with `mkfifo`), opened for reading and writing, and `UnixConsole` writes one line
  per command. As the server holds a writing end itself, its input never ends when hd2sm does; the next
  hd2sm opens the same pipe for a server it takes over, if it is a pipe of its own account's. Where none
  can be made it is an anonymous pipe, as before: the server then reads the input's end when that hd2sm
  ends, and runs on without it. Lines typed on the admin site go over `console.exec` anyway; the pipe
  carries the fallback (a quit before the management connection answered). Standard output and error go to `hd2sm_console.log` in the game folder,
  made anew at each launch: a pipe would end the server with SIGPIPE at its next line once hd2sm is gone.
- **Record and takeover**: pid, start time and the canonical exe path. The start time is the one unit
  that never changes for a process: on Linux the clock ticks from boot (`/proc/<pid>/stat`, field 22),
  since the seconds since 1970 that `sysinfo` gives move with the boot time Linux reports; elsewhere the
  seconds the kernel keeps for it. The exe must match too, or, where the system cannot say (FreeBSD can
  lose a path from its name cache), the process's name, cut as the system cuts it. A zombie is gone.
- **Exit**: for a process it started, `try_wait` (the exit code, or none after a signal); for one taken
  over, the pid with that start time gone (no code: not its parent).
- **Samples**: `sysinfo` for the one pid: CPU time, resident size (also given as private bytes, which
  has no equivalent here), open files as handles, threads (Linux only), bytes read and written.
- **End**: SIGKILL, like `TerminateProcess`; a stop asks the server to quit first, as on Windows.
- **Not here**: the player table in memory (`PlayerTable::Unavailable`: players come over the protocol),
  the co-op and CD-key patches (an error, so the actor warns only when a profile asks for them), the
  window check (`None`) and the UDP port list (an error; only the legacy backend's LAN rule needs it).

Its tests (`host/tests.rs`) use copies of `cat` and `sleep` as the server: console lines, the exit code,
a server left running and taken over, records that must not match, SIGKILL. `tools/fake-ds/tests/
port_server.rs` now runs with the host of the system it is built on, and also stops and starts the
supervisor in the middle to check a takeover reaches the server with the token left in its folder.

**Sealing.** DPAPI has no counterpart here, so `hd2sm_unix::KeyFileSealer` seals with ChaCha20-Poly1305
(`ring`, already built for rustls) and a key in the data folder's `hd2sm.key`: 64 hex digits, made at
first use (written aside, then hard-linked in, so two commands starting at once agree on one key), mode
600, given to the data folder's owner when root made it, and refused when other accounts can read it.
**Run lock**: `flock` on the lock file (`File::try_lock`); Windows keeps its no-sharing open. **SIGTERM**
stops `hd2sm run` as Ctrl+C does.

## Next

1. **Players on the port's server**: joins, `in_game`, a ban's kick and chat, with a game client
   connected, on Windows and on Linux or FreeBSD.
2. **Try an unknown official build for real**: a patched `HD2DS*.exe` without a profile, started with
   the extra switches, to see it ignore them and fall back as described above.
3. **`hd2sm setup --apply` on Linux and FreeBSD with a real install**: the account, folders, service,
   `/etc/hosts` and ufw steps were applied on FreeBSD (an existing install: the rc.d script replaced and
   the service started), but not yet on Linux, nor from a machine with no account or folders yet.
4. **Server-side bans** once the port's server has them, and a page that greys out what a server's
   backend cannot do (its capabilities are in its snapshot now).

Done since: doctor's server, base and firewall checks off Windows (the database read only); a console
for a server taken over after hd2sm restarted (a named pipe in its folder, `hd2sm_console.fifo`); chat
and round ends in the event log; each server's capabilities in its snapshot; the public site's next-map
gate asks the server's actor. A token set by hand was dropped: hd2sm only manages servers it starts.

Open questions carried over: how to name-normalise for bans across both backends, and how duplicate
names are handled on legacy servers.
