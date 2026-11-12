# Spike S4 — the dedicated server's player table

Question (plan §17, Phase 0): which dedicated server builds are in use, is the player table where both
reference managers read it (`0x009D6A4C + 4`, 32 × 196 bytes, IP at +4, name at +8) for
`HD2DS_SabreSquadron.exe` and `HD2DS.exe`, and what goes into each build's exe profile?

**Answer:** the address is right for every build found, but the table is not a fixed 32-slot array. It is
a growable array (a C++ `std::vector`) with an end pointer next to the start pointer. Records past the end
are not players. The name field is 52 bytes, not 188. A record is in use only while its player id is
non-zero. hd2sm now ships verified profiles for all three builds (`PlayerLayout::DEDICATED_SERVER`).

Done 2026-11-11 by static analysis: Ghidra decompiles plus byte-level comparison of the builds. Part A of the
live check ([04](04-live-check.md)) has since read a real server with nobody connected:
- the build is recognised;
- the exe loads at `0x400000`;
- the pointers read as described.

It also corrected two points, marked *(live check)* below. Part B then confirmed a connected player's
record:
- id non-zero at +0;
- the client's IPv4 address at +4, in address order;
- its name at +8;
- slot 0, which is also what `listplayers` printed (`0. <name>`);
- the same slot reused with a new id after a kick.

Part B also showed what +0x3C, +0xA2 and +0xA8 mean.

## Builds

Every copy of the server exes on this machine is one of three files. That covers the GOG install, the
unmodified copy, and the 14 mod and test installs on `H:`.

| File | SHA-256 | PE timestamp | Copies |
|---|---|---|---|
| `HD2DS_SabreSquadron.exe` | `276567d57ba5fee6a613901a3bccc995b3200dd3cc376353e814eeff98d31a6e` | 2004-10-18 10:58 UTC | 15 |
| `HD2DS.exe` | `48ba25814ab429fed4418d8610b2eca5aaeb594d83a29a0ca6b99fa152f1c152` | 2004-10-18 11:17 UTC | 14 |
| `HD2DS_SabreSquadron_LAA.exe` | `d73e3f640ab71f31636249f48e40666d55c564e705e928a4f27a67ef43861c0c` | as the first | 1 |

- All three are 32-bit, image base `0x00400000`, **no** dynamic-base flag, so Windows loads them at
  `0x00400000`. The section layout is identical (`.data` at RVA `0x472000`, `0x1777AC` bytes).
- The LAA file is the Sabre Squadron server with the large-address-aware flag set. It differs from it in
  exactly one byte (the PE characteristics), so its code and addresses are the same.
- `HD2DS.exe` is a separate compile: about 2.2 M bytes differ, and the code is shifted by a few hundred
  bytes. Its globals are at the same addresses.

## Method

- Ghidra (project `HD2`): `HD2DS_SabreSquadron.exe` was already analysed; `HD2DS.exe` was imported and
  auto-analysed for this spike. Ghidra's copies were checked against the files on `H:` by their bytes.
- The path in, as the server does it: the `listplayers` console command (the `"%d. %s"` format string, used
  once) → the object it locks and walks → who fills that object's records (the DirectPlay 8 message
  handler) → how the address is produced.
- Cross-build checks with scripts in [`tools/spikes/s4`](../tools/spikes/s4). Run them with any Python 3
  and no extra packages:
  - `locate_player_table.py <exe>` repeats the `listplayers` path on raw bytes and prints the pointer
    addresses. It is the quickest way to profile a new build.
  - `same_code.py` compares functions between builds, masking only what relocation moves.
  - `find_refs.py` and `pe_info.py` are helpers.

## Findings

### Where the table is

- A global **player manager** object lives at `0x009D6870`. It is the `this` of 276 `mov ecx, 0x9D6870` call
  sites in the Sabre build.
- At `+0x1DC` (`0x009D6A4C`) it holds a `std::vector` of player records:
  - **first record pointer at `0x009D6A50`**, which is exactly what both references read as `0x009D6A4C + 4`;
  - **end pointer at `0x009D6A54`**;
  - capacity end at `0x009D6A58`.
- A `CRITICAL_SECTION` at `+0x418` guards it. The `listplayers` handler calls a small method that enters it
  and returns `this + 0x1DC`.
- The constructor leaves all three pointers 0. *(Live check:)* once the server hosts, it has **reserved all
  32 records**: start = end (no records yet), and the capacity pointer is 32 × 196 bytes further on. The
  reserved records read as empty (id 0, empty name). With at most 32 records the array therefore never moves.
  The static reading had suggested the start pointer stays null until the first connection.
- Same addresses in both builds:

  | | Sabre Squadron | HD2DS |
  |---|---|---|
  | `listplayers` lock call (`mov ecx, 0x9D6870`) | `0x7A2D6A` | `0x7A293A` |
  | lock method | `0x789010` | `0x788BE0` |

  ServerManager's `Hook.txt` note `007A293A Case "listplayers"` is the `HD2DS.exe` address. Its notes were
  taken on that build.

### The record (196 bytes, both builds)

| Offset | Contents | Evidence |
|---|---|---|
| +0x00 | DirectPlay player id: 0 when free, `0xFFFFFFFF` while connecting | set in CREATE_PLAYER, matched by the find-by-id method, cleared on an aborted connect |
| +0x04 | IPv4 address, bytes in address order (like `inet_addr`) | written at connect from the player's DirectPlay address (below) |
| +0x08 | Name, NUL-terminated, in a **52-byte** field (to +0x3B) | client name converted into a 52-byte buffer, at most 50 characters; a duplicate gets a number appended (`"%s%i"`, so `Name2`) |
| +0x3C | *(Live check:)* **0 while the player is loading, then a pointer once they are in the game** (7–10 s after connecting in the runs). Never set for a client that hung while loading. | zeroed by the round reset; watched across four joins |
| +0x40… | Per-round statistics (nine dwords at +0x40, score-like value at +0x4C, …) | zeroed by the round-reset methods |
| +0x6C, +0x70 | Connection object, an index into a reservation list | DirectPlay handler |
| +0xA2 | *(Live check:)* set by a kick, cleared about 20 s later. The connect handler only reuses a record with id 0 **and** this flag clear. | watched after three kicks |
| +0xA8 | *(Live check:)* `timeGetTime` of the last message from the player: updated about every half second while connected. Not a join time. | watched |

How the address is produced: `FUN_0077c8a0` (Sabre) and `FUN_0077c470` (HD2DS) contain identical code.
1. They read the `hostname` component of the player's `IDirectPlay8Address` and convert it to ANSI.
2. They parse it with `sscanf("%d.%d.%d.%d")`.
3. They return `d<<24 | c<<16 | b<<8 | a`.

So the four bytes at +4 are `a b c d`. If the hostname were not a dotted IPv4 address, the parse would fail and
leave stale stack values, but DirectPlay over IPv4 always gives a dotted address.

### Life of a record (DirectPlay message handler)

- **INDICATE_CONNECT**:
  1. The handler takes the first record with id 0 (and flag +0xA2 clear). Failing that, it appends a new
     record.
  2. When the array already holds **32 records** it refuses the player with reply 3 ("server full").
  3. It sets the id to `0xFFFFFFFF` and writes the IP.
- **CREATE_PLAYER**: stores the real id at +0 and copies the name to +8.
- **INDICATED_CONNECT_ABORTED**: clears the id and the name.
- Nothing removes records, so the array never shrinks while the server runs. A slot number stays the same
  for as long as that player stays connected, and freed records are reused.
- The record logic (free-record rule, the 32 limit, the address, name and id writes) is the same in both
  builds. The handlers differ in 193 bytes, all of them elsewhere: a protocol check on the connect data
  (Sabre checks one more field) and the game-type number advertised in host enumeration (2 against 1).

### Console commands that use the table

- `listplayers`: under the lock, prints `"<index>. <name>"` for each record whose id is non-zero **and**
  whose name is not empty. The index is the record's position in the array.
- `kickplayer <number>` kicks the record at that position. It does **not check the number against the
  array size**: it reads `begin + n × 196` and acts if the id there is non-zero. *(Live check:)* the
  following were typed into a fresh server:
  - `kickplayer 0` and `kickplayer 31` land in the reserved, empty records and do nothing.
  - Past the reservation the bytes belong to something else. Slot 32's "id" read 0x8B569E61 and slot 255's
    was text, so the server acts on garbage. `kickplayer 255` did not crash it, but the outcome is
    undefined. The static reading had predicted a fault at address 0, which cannot happen on a hosting
    server.
- `kickplayer <name>` kicks the first record whose name equals the argument **exactly** (byte comparison,
  case-sensitive).
- The kick methods and the `listplayers` case are byte-identical between the builds, apart from relocated
  addresses.

## What this changes

What the references do:
- They read 32 × 196 bytes from the start pointer and ignore the end pointer. This works in practice only
  because the server reserves exactly 32 records *(live check)*, so the read stays inside the array and
  unused records read as empty.
- They allow a 188-byte name, which runs into the statistics fields.
- They treat a record with a name as occupied whatever its id.
- Their kicks by slot are not bounds-checked either.

What hd2sm now does (implemented with this spike):
- `PlayerLayout` gained `end_pointer_rva` (read only the records that exist) and `id_offset` (the server's
  own "in use" rule). After the live check it also gained `in_game_offset` (+0x3C), which ban enforcement
  and admin kicks wait for ([04](04-live-check.md)).
- `PlayerLayout::DEDICATED_SERVER` is the verified layout, and `ExeProfiles::builtin()` lists the three
  builds above.
- The memory reader:
  - treats a null start pointer as an empty table;
  - rejects bounds that are not whole records or exceed 32;
  - reads the start pointer again after the copy and discards a read that straddled a reallocation. A
    growable array moves when it outgrows its capacity; the real server's should not, since it reserves 32.
- The supervisor sends `kickplayer <slot>` only for a slot that the last player read showed in use. Kicks
  for ban enforcement already came from that read; this guards admin kicks by slot. Without a player table
  an admin kick by slot is refused.
- `fake-ds` keeps its records the same way, so the end-to-end tests exercise this path:
  - a growable array, null until the first join;
  - freed records reused;
  - an id at +0;
  - a 52-byte name field.

## Still open

- ~~Runtime confirmation~~: done in the live check, Part B ([04](04-live-check.md)).
- ~~`kickplayer "<name with spaces>"`~~: the quoted form works, checked with a player named `hd2sm test`
  ([04](04-live-check.md), run 5).
- Admin console lines no longer accept `kickplayer <number>` (`VetError::KickBySlot`): slot kicks go through
  the kick action, which checks the slot. `kickplayer <name>` is still accepted.
- **Other builds.** Any other build gets no memory reads until it is profiled. `locate_player_table.py`
  finds its addresses if its code follows the same path.
