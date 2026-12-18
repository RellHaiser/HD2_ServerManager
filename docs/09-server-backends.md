# Server backends

_Started 2026-12-17. Step 1 of the server-backend plan: the existing code moved behind a backend trait,
with no change in what hd2sm does._

hd2sm manages the official `HD2DS*.exe`, which has no management interface: hd2sm types into its console
window, reads its player table from memory and asks its UDP status port. A rewritten server (the port of
`HD2DS_SabreSquadron.exe`) is to get a real management protocol (JSON-RPC 2.0), and will run on Windows,
Linux, FreeBSD and macOS. To support both, everything hd2sm asks of a game server now goes through one
trait, `ServerBackend` (`crates/hd2sm-supervisor/src/backend/`). Today there is one implementation,
`LegacyBackend`; a `NativeBackend` comes once the protocol is written down.

## Where the line is

| Concern | Goes through | Why |
|---|---|---|
| Launch, take over after a restart, notice the exit, CPU and memory samples, end the process | the host: `DsHost` / `DsProcess` (`hd2sm-core::host`, `hd2sm-win`) | About the process, whatever the server speaks. A native server on Linux still needs launching and watching; that will be a Unix host, not a backend. |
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
    fn attach(&mut self, process: Arc<Mutex<P>>);   // a process was started or taken over
    fn detach(&mut self);                           // it is gone
    fn status(&mut self, target: Target) -> impl Future<Output = Result<Option<QueryResult>, String>>;
    fn players(&mut self, status: Option<&ServerStatus>) -> impl Future<Output = PlayerRead>;
    fn send(&mut self, command: ServerCommand) -> impl Future<Output = Result<(), SendError>>;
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
- `Capabilities` says what a backend can do. Legacy's set is fixed (`LegacyBackend::CAPABILITIES`): local
  only, no pushed events, no chat, hd2sm's own bans, unanswered commands, slots and IPs available. A native
  backend will take its set from the server's handshake. Nothing reads the capabilities yet; pages can use
  them to grey out what a server cannot do.

Backends are chosen per server by the factory given to `Daemon::start` (`run.rs`: always
`LegacyBackend::new(UdpProbe::default())` for now). The factory is where the choice by exe hash, or "try
the native handshake, fall back to legacy", will go.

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

## Next

1. **Protocol spec**: the commands, events, capabilities, error codes, handshake, token auth and
   subscriptions of the native protocol, as its own document. `ServerCommand`, `Player` and `Capabilities`
   are its starting vocabulary.
2. **Native server side** in the port (`devel64`, never `main`): local-only first.
3. **`NativeBackend`** in hd2sm: connect, handshake, map requests and notifications onto this trait.
   Pushed events need a way into the actor (a stream the actor selects on beside its commands); joins and
   leaves from it should drive the same tracker the legacy polling drives.
4. **A Unix host** (`DsHost` for Linux, FreeBSD, macOS), so hd2sm can launch and watch native servers off
   Windows.
5. Show a server's backend and capabilities in its snapshot, so pages can grey out what it cannot do.

Open questions carried over: how to name-normalise for bans across both backends, how duplicate names
are handled on legacy servers, and which token scheme the native protocol uses.
