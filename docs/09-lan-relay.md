# LAN relay — an internet server in the LAN browser

Status: **built and verified live (2026-11-13, `docs/04-live-check.md` run 15).** The connect-gate launch
patch and the relay process are both implemented and driven by the per-server `lan_relay` setting: when a
server with it on starts hosting, hd2sm opens the connect gate at launch and runs the forwarder. In run 15
hd2sm's own relay listed an internet server in the game's LAN browser and a client on another machine joined
through it. See `crates/hd2sm-supervisor/src/relay.rs`.

## What it is for

The game's **LAN** server browser finds hosts by a DirectPlay broadcast; its **internet** browser uses the
GameSpy master list. A LAN relay lets an *internet-mode* server show up in the **LAN** list for clients on the
relay's network, so people on a LAN (a hall, a VPN, a household) can join a public server without the internet
browser, and — once both CD-key patches are in — without a valid CD key.

## How it works

A small UDP forwarder on the LAN:

- **Listing.** It listens on UDP **31567** (DirectPlay's fixed LAN port) and **31568**. A client's LAN
  enumeration broadcast reaches the relay; the relay forwards it to the internet server's game port `P`, and
  sends the server's reply back from its own address. The client lists the server at the **relay's** address
  (the client reads the reply's sender, not any port inside it — `GetHostAddress(response->sender)` in the
  source port, `net_session.cpp`).
- **Joining.** A LAN-mode client always connects to the found address on **31567** (game) and opens a second
  channel on **31568**, *ignoring the advertised port* and running **no CD-key exchange** (`net_session.cpp`,
  `C_NetGame::Connect`: when the client's own listing is not internet it forces `server->port = 0x7B4F` and
  skips `StartKeyQuery`). So the relay only has to bridge two ports: `31567 ↔ P`, `31568 ↔ P+1`, like a tiny
  UDP NAT. DirectPlay already copes with NAT.

In hd2sm the forwarder is `crates/hd2sm-supervisor/src/relay.rs` (a pair of tokio tasks, one per listen port,
each NATing many clients; a `RelayHandle` aborts them on drop). The supervisor actor starts it in
`became_hosting()` when the profile's `lan_relay` is on, and drops the handle — stopping the relay — whenever
the server stops, crashes or is killed. The launcher is a trait (`RelayLauncher`) so the lifecycle is tested
with `MockRelay` and the real `UdpRelay` has a loopback test. The original throwaway prototype is kept at
`tools/spikes/relay/lan_relay.py` (the same logic, stdlib Python) for quick off-host experiments.

**Forward to the server's real LAN address, not loopback.** The server's DirectPlay host port `P` binds to the
machine's LAN address only (e.g. `192.168.1.29:11101`), while `P+1..P+3` bind `0.0.0.0`. Forwarding enumeration
to `127.0.0.1:P` gets no reply; the first live attempt failed exactly this way. `UdpRelay` finds the host's LAN
IPv4 by asking the OS which source address a packet to a TEST-NET address would use (no packet sent); this
assumes one primary LAN adapter.

**One relay per host.** The ports 31567/31568 are fixed, so only one server's relay can bind them. A second
`lan_relay` server simply fails to bind and runs without a relay, with a warning on its Events tab; `doctor`
flags the ports, and the relay cannot share a host with a `domain local` LAN server (which owns 31567 itself).

## The obstacle: the server's CD-key check (two parts)

An internet-mode server requires a passed CD-key check before it accepts a connection. There are **two**
places, because the shipped `skip_cdkey_check` patch only covers the first:

1. **The verdict** — `OnKeyChecked` (Sabre `0x78BB06`, HD2DS `0x78B6D6`): forced to KEY_GOOD by the
   `skip_cdkey_check` launch patch. This fixes *internet-mode* clients (including the shared GOG/Steam key),
   verified in [04](04-live-check.md) run 13. It does **nothing** for relay clients, because a LAN-mode client
   never runs the key exchange, so there is no verdict to change.
2. **The connect gate** — in `HandleServerMessage`'s `DPN_MSGID_INDICATE_CONNECT` case. The server branches on
   its own domain:

   ```
   if (settings.unknown174 != 1) {        // not internet → accept with no key
       player.keyQuery = -1;
       reply = slot;  return 0;           // accept
   }
   // internet → look for a passed key query; otherwise reply 5 (bad CD key) / 6 (in use)
   ```

   An internet-mode server behind the relay therefore refuses a relay (LAN) client with **"CD key not valid!"**.
   Forcing the `!= 1` branch always-taken makes it accept every connection with no key — what relay clients
   need. It still sets `keyQuery = -1` first, so nothing downstream expects a key.

### The connect-gate patch (built 2026-11-13)

The gate is a `cmp dword [settings+0x174], 1` followed by `JNZ accept`. Turning the `JNZ` into an
unconditional `JMP` (same target — the branch already lands on the `keyQuery = -1` store) makes the server
always take the keyless-accept path. The `JNZ` opcode `0f 85` becomes `90 e9` (`NOP` + `JMP near`); the 4-byte
displacement is unchanged. Same two bytes in both builds:

| Build | `JNZ` address | original | patched | target |
|---|---|---|---|---|
| `HD2DS_SabreSquadron.exe` | `0x0077e7c6` | `0f 85` | `90 e9` | `0x0077e993` |
| `HD2DS.exe`               | `0x0077e396` | `0f 85` | `90 e9` | `0x0077e563` |

Found by: in the client source port the gate is `net_messages.cpp`'s INDICATE_CONNECT case; in the server
exes it is the one `cmp [reg+0x174],1 ; jnz` whose jump lands on the `mov [player+0x70], -1` store
(`c7 44 0f 70 ff ff ff ff`). `tools/spikes/relay/find_connect_gate.py` locates it by that signature and
confirms the other `+0x174` compares are not it. Verified against both shipped exes; the Sabre site was also
read in Ghidra.

This is the same launch-patch mechanism as co-op (6m) and the verdict patch (6n): a `CodePatch` in the
built-in exe profiles, written while the server is suspended, read back, and reported. It is now implemented
(`RELAY_SABRE`/`RELAY_HD2` in `hd2sm-win::exe_profile`, `LaunchRequest::open_connect_gate`,
`DsProcess::connect_gate_opened`, event `connect_gate_opened`), driven by the per-server `lan_relay` setting
(`Profile::lan_relay`): there is no reason to patch the gate unless the relay is in use. Changing the setting
on a running server waits for a restart. The `original` bytes are byte-verified at both addresses in the
shipped exes by `builtin_profiles_match_real_exes`.

## Prototype results (live, 2026-11-13)

Server `live` in internet mode with the verdict patch on; the relay on the server's machine (`.29`) forwarding
to `127.0.0.1:11101`; a client on `.32` in the LAN browser.

- **Enumeration forwarding works.** After pointing the relay at the server's LAN address, the internet server
  appeared in the `.32` client's **LAN** list. The relay log showed the enumeration query forwarded and the
  server's reply returned.
- **The join is refused at the connect gate.** The client ran a full DirectPlay connect handshake through the
  relay (the 190-byte join request and the server's replies on 31567), but the server accepted no player and
  the client showed **"CD key not valid!"** — with the verdict patch on. That pins the connect gate, not the
  verdict, as the one remaining obstacle, exactly as the code predicted.

## Still to build

1. ~~The connect-gate launch patch, gated by the relay setting.~~ **Done 2026-11-13** (the `lan_relay` setting).
2. ~~The relay as a managed hd2sm component (Rust): the UDP forwarder, lifecycle alongside the server, and
   `doctor`/firewall notes.~~ **Done 2026-11-13** (`relay.rs`, the actor wiring, a `doctor` row, and a
   `setup` firewall rule).
3. ~~A live re-test: a `lan_relay` internet server on the hd2sm host, relay up and gate patched → the LAN
   client on another machine joins and plays.~~ **Done 2026-11-13** (`docs/04-live-check.md` run 15: the
   server appeared in the `.32` LAN browser through hd2sm's relay and the client joined). Not covered yet:
   more than one player through the relay at once. Multi-adapter LAN-IP selection and an off-host standalone
   relay remain out of scope.

## Limits (whichever way)

- Everyone joining through the relay shares the **relay's address** on the server: an IP ban hits them all, and
  hd2sm's player list shows the relay's address for each. (hd2sm's bans also match on name, which still works.)
- **One relay stands in for one server** — all LAN clients use 31567. It cannot run on a machine that is itself
  hosting a LAN server (that machine already owns 31567).
- Added latency should be small on the LAN but has not been measured.
