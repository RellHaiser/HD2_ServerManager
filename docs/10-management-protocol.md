# The management protocol (version 1)

_Draft, 2026-12-17. hd2sm's side (`NativeBackend`) and the test server (`fake-ds -rpc`) implement it; the
port of `HD2DS_SabreSquadron.exe` does not yet. Change this document first, then the code._

How a management tool such as hd2sm talks to a dedicated server that can be managed: status, players,
commands and events, without typing into a window or reading the server's memory. The server is the
rewritten one (the port), on any OS it runs on. The official `HD2DS*.exe` never speaks this; hd2sm reaches
it through its `LegacyBackend` (`docs/09-server-backends.md`).

The wire types live in `hd2sm-core::management`, shared by the client and the test server.

## 1. Transport

- **TCP**, one connection per client. The server listens where it is told to (§2); nothing by default.
- **One JSON value per line**: UTF-8, ended by `\n` (a `\r` before it is ignored). A line is at most
  **65 536 bytes**; a longer one ends the connection. No line is ever split, and no message spans lines.
- **JSON-RPC 2.0**: requests (`id`, `method`, `params`), responses (`id`, `result` or `error`) and
  notifications (`method`, `params`, no `id`). `params` is always an object, and may be left out when a
  method takes none. Batches (arrays) are not used: the server answers one with error `-32600`.
- Requests go from the client to the server. The server sends only responses and, once asked (§6),
  notifications. Responses may arrive in any order; the `id` says which request each answers. A client
  must be ready for notifications between a request and its response.
- No TLS in the protocol. Away from the server's own computer, use an SSH tunnel or a TLS proxy.

## 2. Starting the server with it

| | |
|---|---|
| `-rpc <ip>:<port>` | Command line. Listen for management connections there: an IPv4 address (IPv6 is optional for a server). Without it the server does not listen. |
| `-rpctokenfile <path>` | Command line. The token is the first line of this file (relative paths are from the working directory). Read once, at start. |
| `rpctoken "<token>"` | Console variable, for the server's config file: a token set by hand, for a server no manager starts. |

- A server with `-rpc` and **no token** (neither a readable token file nor `rpctoken`) does not listen,
  and says so on its console. There is no mode without a token.
- With both, either token is accepted.
- A token is 16 to 128 printable ASCII characters without spaces. hd2sm makes one of 64 hex digits for
  every launch, writes it to `hd2sm_rpc_token.txt` in the server's folder and passes
  `-rpc 127.0.0.1:<game port> -rpctokenfile hd2sm_rpc_token.txt`. TCP and UDP ports are separate, so the
  TCP port with the game port's number is free by construction.
- Binding to `127.0.0.1` is the default to recommend. Any other address works, with the same token rule.

## 3. Hello

The first request on a connection must be `hello`. Until it succeeds every other method fails with
`-32003`. A connection that has not said hello within 10 seconds is closed.

```json
→ {"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":1,"token":"…","client":"hd2sm/0.2.3"}}
← {"jsonrpc":"2.0","id":1,"result":{"protocol":1,"server":"HD2DS_Port 1.12","game":"sabresquadron",
     "capabilities":["events","chat","slots","addresses"],"game_port":11001}}
```

- `protocol` (request): the highest version the client speaks. `protocol` (result): the version this
  connection uses, never higher than the client's. A server that cannot go that low answers `-32002`,
  with `data: {"min": n, "max": m}`.
- `token`: compared in constant time. A wrong one gets `-32001` and the connection is closed. A server
  may delay its answer after repeated failures.
- `client`: free text for the server's log.
- `capabilities`: what this server offers beyond the base methods (§4). Unknown names are ignored.

| Capability | Meaning |
|---|---|
| `events` | `events.subscribe` works and the server pushes the events of §6. |
| `chat` | The `chat` event exists. |
| `slots` | Players come with `slot`. |
| `addresses` | Players come with `address`. |
| `bans` | The server keeps a ban list and turns banned players away as they join (`bans.*`, reserved). |

## 4. Methods

All results are objects. `{}` means "done".

| Method | Params | Result | Notes |
|---|---|---|---|
| `ping` | – | `{}` | Liveness, and round-trip time. |
| `status.get` | – | Status | |
| `players.list` | – | `{"players": [Player]}` | Everyone connected, loading or in the game. |
| `players.kick` | `name`, `slot`?, `reason`? | `{}` | The player in `slot` if given and its name matches, else the first player named `name`. `-32010` if there is none. |
| `chat.say` | `text` | `{}` | To everyone, from the admin. `\n` starts a new chat line; the server wraps lines that are too long for the game. |
| `map.next` | `map`? | `{}` | The next map of the rotation, or the named one. |
| `round.restart` | – | `{}` | Restarts the round, not the process. |
| `server.quit` | – | `{}` | Answers, then ends the server as its `quit` command does. |
| `settings.set` | `name`, `value` | `{}` | A console variable (`maxclients`, `friendlyfire`, `password`, …): `value` is a number or a string. `-32013` for an unknown name, `-32014` for a value it cannot take. |
| `maps.add` | `map` | `{}` | Adds a map to the rotation. |
| `maps.remove` | `map` | `{}` | Takes a map out of the rotation. |
| `console.exec` | `line` | `{"output": [string]}` | Runs a console line: the escape hatch. `output` is what it printed, when the server can tell. |
| `events.subscribe` | `events` | `{"events": [string]}` | Needs `events`. Adds to this connection's subscriptions; the result is the whole set now. Unknown names are left out. |
| `events.unsubscribe` | `events` | `{"events": [string]}` | |

**Status**

```json
{"hosting":true,"hostname":"My server","version":"1.12","map":"Alps3","game_type":"Objectives",
 "game_mode":"0","num_players":1,"max_players":32,"dedicated":true,"password":false,
 "voice_chat":"0","expansion":true,"players":[Player],"teams":[{"name":"axis","score":2}]}
```

`hosting` is `false` until the server has started its session; the other fields may then be empty. The
fields are the UDP status query's, so a manager shows the same things for both kinds of server.

**Player**

```json
{"name":"Bob","slot":3,"address":"198.51.100.9","in_game":true,"team":1,"score":4,"deaths":2,"ping":35}
```

- `name` is the player's identity in this protocol: slots are reused, addresses change, and there are no
  account ids. A server should keep names unique (refuse or suffix a duplicate); where it does not (the
  port keeps the original's behaviour), a kick names the `slot` too.
- `slot` (with `slots`) and `address` (with `addresses`) are extras. `team` is the index the status
  query gives (0 Axis, 1 Allied, 2 not on a side yet).
- `in_game` is `false` while the player is still loading the map: from the join until their first
  spawn, and again for everyone when the next map begins. A manager waits for `true` before it messages
  or kicks a player it does not want.
- The texts of a status are the status query's own, as the game gives them (`Objectives`, `axis`).

A server may answer from its game loop, so an answer can take a frame, and none comes while a map loads
(a few seconds). A manager's timeout for one request may be shorter than that; it must not take a few
unanswered requests for a hung server.

## 5. Errors

Standard JSON-RPC codes: `-32700` not JSON, `-32600` not a request, `-32601` unknown method, `-32602`
bad params, `-32603` the server failed. The protocol's own:

| Code | Name | When |
|---|---|---|
| `-32001` | unauthorized | Wrong token. The connection is closed. |
| `-32002` | unsupported protocol | No common version. |
| `-32003` | hello required | A method before `hello`. |
| `-32010` | no such player | |
| `-32011` | not hosting | The method needs a running session. |
| `-32012` | refused | The server will not do it; `message` says why. |
| `-32013` | unknown setting | |
| `-32014` | invalid value | |

`message` is text for a log or an admin, never to be parsed.

## 6. Events

Notifications named `event.<name>`, sent only for names the connection subscribed to. Nothing is
replayed: a client that connects late asks `status.get` and `players.list` for where things stand.

| Event | Params | When |
|---|---|---|
| `player_joined` | `player` | A player connected (usually still loading). |
| `player_in_game` | `player` | They finished loading. |
| `player_left` | `name`, `slot`?, `reason`? | They left, timed out or were kicked. |
| `chat` | `name`, `text`, `team_only` | Needs `chat`. |
| `map_changed` | `from`, `to` | A new map began. |
| `round_ended` | `teams` | A round ended, with the team scores. |
| `shutdown` | `reason`? | The server is about to end. |

## 7. Versions

`protocol` rises when something existing changes its meaning. New methods, events, capabilities and
result fields do not raise it: clients ignore fields and events they do not know, and ask for what is
optional through `capabilities`.

## 8. What hd2sm does with it today

`NativeBackend` (`crates/hd2sm-supervisor/src/backend/native/`): `hello`, `status.get`, `players.list`,
`players.kick`, `chat.say`, `map.next`, `round.restart`, `server.quit`, `settings.set`, `maps.add`,
`maps.remove`, `console.exec`, and `events.subscribe` for the player and map events, which make it read
the player list or the status at once instead of at its next poll. It also subscribes to `round_ended`,
and to `chat` when the server has the `chat` capability: each goes into the event log (`round_ended`
with the scores, `chat` with the name, the text and whether it was for the team). It does not use `bans`
yet.
