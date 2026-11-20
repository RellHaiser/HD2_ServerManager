# 06 — Legacy configuration formats: ServerManager `config.txt` and spectre `hd2_server_config.json`

Interface specification for `hd2sm import` (Phase 3d, `hd2sm-core::legacy`), written for the clean-room rules of
`02-plan.md` §3.3: the readers are implemented from this document, not from the old tools' code. It describes the file formats and how the two
reference programs interpret them. It was written from the code that reads and writes the files:

- ServerManager 2.9.1.x (Delphi 5): `HD2ServerService.pas` (load, save, start script, timer), `common.pas`
  (record layouts).
- spectre (Rust, serde): `spectre-core\src\server.rs` (schema), `ds_launch.rs` (start script),
  `spectre-ui\src\ds_helper.rs` and `main.rs` (runtime use), `server_utility_http.rs` and the web UI script
  (what the UI writes).

No configuration, ban list or log file was opened. Every example value is invented.

Labels used below:

- **(RTL)**: a behaviour of the Delphi runtime library, not of the program's own code. It is inferred and was
  not tested.
- **(?)**: could not be determined from the code.
- **Recommendation**: advice for the importer, not a fact about the legacy program.

---

## Part A — ServerManager `config.txt`

### A.1 Location and life cycle

- The file is `config.txt` in the folder of the ServerManager executable. There is no subfolder.
- It is read once, when the service starts.
- It is always rewritten in full, never patched in place. This happens after every change made through the
  remote configurator (global settings, users, servers, profiles, and start/stop/restart of a server) and
  again at service shutdown. There is no temporary file, no atomic rename and no backup.
- If the file is missing, the service builds a default configuration (A.7) and writes a new file.
- If a **fatal** parse error occurs (A.6), the service logs "parse error at line N", refuses to start and
  leaves the file as it is.

### A.2 Text encoding and line endings

- Delphi 5 classic text-file I/O with 8-bit strings. No transcoding is done anywhere, so the bytes are in the
  Windows ANSI code page of the machine that wrote the file. That is Windows-1252 on Western systems, but it
  may be another code page. Values reach the dedicated server as one `WM_CHAR` per byte, so they are ANSI
  there too.
- No BOM is written, and a BOM is not recognised. A UTF-8 BOM becomes part of the first line. That is harmless
  if the first line is a comment or text without `=`. If the first line is `<ServerManager>`, the marker is
  no longer recognised and the whole global section is lost (see A.4).
- Lines are written with CRLF. When reading, CRLF ends a line, and a bare LF probably does too **(RTL)**. A
  bare CR is not a reliable separator. A byte 0x1A (Ctrl-Z) may be taken as end of file **(RTL)**.
- There is no line-length limit in the code.
- **Recommendation:** decode as Windows-1252 by default and let the user choose another code page. Strip a
  UTF-8 BOM. If the bytes form valid UTF-8 that contains non-ASCII characters, offer UTF-8, because the file
  may have been hand-edited in a modern editor. Accept both CRLF and LF.

### A.3 How each line is processed

For each physical line, in this order:

1. Remove leading and trailing characters with code ≤ 0x20 (space, tab and other control characters).
2. Skip the line if it is empty or **starts** with `//`. Only full-line comments exist; a `//` later in a line
   is data.
3. Test for a section marker (A.4). Markers are case-insensitive prefix matches, so anything after the marker
   on the same line is ignored. A marker is recognised only in the right parser state; otherwise the line
   falls through to step 4.
4. If the line contains `=`, it is a key line:
   - The **key** is the text before the first `=`, trimmed and lower-cased (ASCII). Keys are therefore
     case-insensitive.
   - The **value** is the text after the first `=`, trimmed. It may contain more `=` characters.
   - The value is parsed as described in A.5 and handled according to the current section.
   - If the key is empty (the line starts with `=`), nothing happens.
5. Otherwise the line is logged as an "unknown section name" and ignored.

### A.4 Sections, nesting and block ends

| Marker (case-insensitive; writer spelling shown) | Recognised only in state | New state | Effect |
|---|---|---|---|
| `<ServerManager>` | top level | global | — |
| `</ServerManager>` | global | top level | — |
| `<Users>` | top level | users | — |
| `</Users>` | users | top level | — |
| `<Servers>` | top level | servers | — |
| `</Servers>` | servers | top level | — |
| `<Server>` | servers | server | Appends a new server record with every field zero, false or empty |
| `</Server>` | server | servers | Closes the server |
| `<config>` | server | profile | Appends a new profile to the current server, every field zero, false or empty |
| `</config>` | profile | server | Closes the profile |

Consequences:

- Nesting is strict: `<Servers>` contains `<Server>`, which contains `<config>`. `<ServerManager>`, `<Users>`
  and `<Servers>` are siblings at the top level and may appear in any order or repeat. A repeated `<Users>` or
  `<Servers>` appends; a repeated `<ServerManager>` overwrites the keys it sets.
- A block ends only at its closing marker. A marker that is not valid in the current state is logged and
  ignored. For example, if `</config>` is missing, the next `<config>` is ignored and its keys overwrite the
  profile that is still open; the following `</Server>` is also ignored, and so on.
- Missing closing markers at the end of the file are tolerated, because nothing is checked at EOF. Records
  that were opened are kept.
- Key lines at the top level, or directly inside `<Servers>` but outside any `<Server>`, are silently ignored
  and not logged.
- Because matching is by prefix, `<server>` and `<servers>` cannot be confused (their first 8 characters
  differ), and a line such as `<config> extra text` counts as `<config>`.
- **Recommendation:** reproduce this state machine exactly, so that imports match what ServerManager loaded,
  and turn every logged or ignored line into an importer warning.

### A.5 Value syntax

1. **Splitting.** If the value contains a comma anywhere, it is split at **every** comma into items. Quotes do
   **not** protect commas. Each item is trimmed (characters ≤ 0x20). A value without a comma is one item. An
   empty value gives zero items.
2. **Quote stripping.** For each item, if its first and its last character are both `"`, one character is
   removed from each end. There are no escape sequences and no doubled quotes. Inner quotes are kept, an
   unbalanced quote stays as a literal character, and spaces inside the quotes are kept.
3. **Typing** by key:
   - **string**: exactly one item is required. Zero items (`key =`) or two or more (a comma in the value) are
     logged as an "unknown command" and the key is ignored, so the field keeps its previous value or default.
   - **boolean**: exactly one item. The value is true only if the item, lower-cased, is `true` (quotes
     allowed). Anything else (`1`, `yes`, `on`, `false`, `""`) is false.
   - **integer**: exactly one item, converted with the Delphi string-to-integer routine: optional sign and
     decimal digits; a `$` hex prefix is also accepted **(RTL)**. Text that is not a number, an empty string
     such as `""`, or a value outside the signed 32-bit range is a **fatal** error. Values go into narrower
     fields (8 or 16 bits, see A.7). With Delphi's default compiler settings (no range checking) they wrap
     modulo 2^8 or 2^16; if range checking was enabled, they are fatal instead **(?)**.
   - **list**: any number of items, zero included. The list is replaced, not appended to, so a second line
     with the same key replaces the first.
4. **Fatal hazard:** an **unquoted empty item**, from `a,,b`, a trailing comma (`"a","b",`) or `a, ,b`,
   crashes the parser, and the whole load fails. A quoted empty item `""` is fine.

### A.6 Error handling summary

| Situation | Result |
|---|---|
| Unknown key inside `<ServerManager>`, `<Users>`, `<Server>` or `<config>` | Logged with the line number, ignored |
| Wrong number of items for a key (comma inside a scalar, empty scalar, `user` without exactly 3 items, `users` empty) | Logged, ignored |
| Line that is not a key line and not a valid marker | Logged, ignored |
| Key line outside any section, or between servers | Silently ignored |
| Duplicate key | The last one wins (lists are replaced) |
| Integer that does not parse (including `""`) | **Fatal**: the load is aborted and the service does not start |
| Unquoted empty list item | **Fatal** |

Unknown keys are tolerated, so the reader is forward-compatible.

### A.7 Keys

Key names are shown with the writer's capitalisation. The reader accepts any capitalisation.

#### A.7.1 Global section `<ServerManager>`

| Key | Type (storage) | Default if the key is missing | Default in a newly created file | Meaning and use |
|---|---|---|---|---|
| `ServerIP` | string (written unquoted) | empty | `127.0.0.1` | Informational. Sent to the configurator; not used for binding |
| `ServerPort` | integer (16-bit) | 2332 | 2332 | TCP listen port of the remote-administration service |
| `HD2DSPath` | string (written quoted) | empty | empty | Full path of the dedicated-server exe used by **every** server. The process runs in that folder, and `mpmaplist.txt` is read from it |
| `EnableWatchDog` | boolean | true | true | Global crash watchdog |
| `WatchdogInterval` | integer (32-bit unsigned), seconds | 90 | 90 | How often servers that are down are started again |
| `EnableMessaging` | boolean | true | true | Master switch for the periodic message burst, global and per profile |
| `MessagingInterval` | integer (32-bit unsigned), seconds | **300** | **180** | Interval between bursts |
| `EnableReboot` | boolean | false | false | Stored only; never acted on |
| `RebootInterval` | integer (signed 32-bit) | 48 | 48 | Stored only; the unit is unknown **(?)** (48 suggests hours) |
| `EnableForcedMessages` | boolean | false | false | Adds `ForcedMessages` to every server's burst. `EnableMessaging` must be on as well |
| `ForcedMessages` | list of strings | empty | empty | Global messages (A.9) |
| `EnableForcedBanList` | boolean | false | false | Enforces `ForcedBanList` on every server |
| `ForcedBanList` | list of ban entries | empty | empty | Global bans (A.9) |

#### A.7.2 Users section `<Users>`

- There is one key line per user. The key is `user` and the value has **exactly 3 items**: name, password,
  level. The writer produces `user = "<name>","<password>",<level>`, with name and password quoted and the
  level unquoted.
- The level is an integer (8-bit). 1 = user: may start, stop, restart and edit the servers they are granted.
  2 = admin: may also change global settings, users and the server list. The code tests for level > 0 and
  level > 1, so 0 grants nothing.
- Login compares the name case-insensitively and the password case-sensitively. Passwords are plaintext.
- A name or password that contains a comma makes the line have more than 3 items, so it is ignored.
- If no user was loaded at all, an in-memory user `Admin` with an empty password and level 2 is added. It is
  written to the file at the next save.

#### A.7.3 Server block `<Server>`

Missing keys keep the zero-filled defaults: `0`, `false` or empty.

| Key | Type (storage) | Meaning and use |
|---|---|---|
| `name` | string (quoted) | Server identity. It is a case-sensitive key in the remote protocol, appears in the console window title, and is part of the catalogue file name `mpmaplist_<name>.txt` next to the dedicated-server exe. For duplicate names, the first match wins |
| `running` | boolean | **Desired state.** Servers with `true` are started when the service starts. Start and restart set it to true, stop sets it to false, and it survives shutdown |
| `watchdog` | boolean | Per-server watchdog flag. It is stored and passed to the configurator, but the service's timer **never reads it**; only `EnableWatchDog` counts |
| `messages` | boolean | Per-server messages flag. Stored and passed on, but **never read** by the timer. Not to be confused with the `messages` **list** in `<config>` |
| `users` | list of user names | Users granted access to this server; matched case-insensitively. At least 1 item is required: an empty `users =` (which the writer produces for a server with no grants) logs a warning on every load, and the list stays empty |
| `port` | integer (16-bit) | Game port of the dedicated server, sent as `port <n>`. Status queries go to UDP port n+3 on 127.0.0.1 |
| `currentconfig` | string (quoted) | **Name** of the active profile, not an index. It is matched exactly and case-sensitively, after quote stripping, against the profiles' `name`; the first match wins. If nothing matches, the start script is empty (the server starts with only `server`) and the timer uses an uninitialised profile index for messages, bans and auto-kick (undefined behaviour). Because missing keys default to empty, a profile without `name` matches a server without `currentconfig` |

The block also contains zero or more `<config>` blocks. Key lines and profile blocks can come in any order.

#### A.7.4 Profile block `<config>`

**Missing keys default to 0, false or empty.** The ServerManager code has no other profile defaults. The
"Sent to the server as" column shows what the start script types into the dedicated-server console.

| Key | Type (storage) | Sent to the server as | Notes |
|---|---|---|---|
| `name` | string (quoted) | — | Profile name, referenced by `currentconfig` |
| `domain` | string (unquoted) | `domain <value>`, verbatim | Not validated (A.8) |
| `style` | string (unquoted) | `style <value>`, verbatim | Not validated (A.8). A change needs a restart |
| `sessionname` | string (quoted) | `sessionname "<value>"` | A change needs a restart |
| `maxclients` | integer (8-bit) | `maxclients <n>` | |
| `pointlimit` | integer (8-bit) | `pointlimit <n>` | |
| `roundlimit` | integer (8-bit) | `roundlimit <n>` | |
| `roundcount` | integer (8-bit) | `roundcount <n>` | |
| `respawntime` | integer (16-bit) | `respawntime <n>` | |
| `spawnprotection` | integer (8-bit) | `spawnprotection <n>` | |
| `warmup` | integer (8-bit) | `warmup <n>` | |
| `inversedamage` | integer (8-bit) | `inversedamage <n>` | |
| `friendlyfire` | boolean | `friendlyfire 1` or `0` | |
| `autoteambalance` | boolean | `autoteambalance 1` or `0` | |
| `3rdpersonview` | boolean | `3rdpersonview 1` or `0` | The key starts with a digit |
| `allowcrosshair` | boolean | `allowcrosshair 1` or `0` | |
| `fallingdmg` | boolean | `fallingdmg 1` or `0` | |
| `allowrespawn` | boolean | `allowrespawn 1` or `0` | |
| `allowvehicles` | boolean | `allowvehicles 1` or `0` | |
| `dificulty` | string (unquoted) | `coopdifficulty 1` to `4`, or nothing | **Legacy typo with one "f".** The spelling `difficulty` is *not* recognised and is logged as unknown. Mapping in A.8 |
| `respawnnumber` | integer (signed 32-bit) | `cooplives <n>`, verbatim | 0 is sent as 0 |
| `teamrespawn` | boolean | `teamlives 1` or `0` | |
| `password` | string (quoted) | `password "<value>"` | Sent even when empty |
| `adminpass` | string (quoted) | `adminpass "<value>"` | Sent even when empty |
| `maxping` | integer (16-bit) | `maxping <n>` | |
| `maxfreq` | integer (16-bit) | `maxfreq <n>` | |
| `maxinactivity` | integer (16-bit) | `maxinactivity <n>` | |
| `voicechat` | integer (8-bit codec code) | `voicechat <codec>`, or nothing | Code table in A.8. A change needs a restart |
| `maps` | list | one `mapname <entry>` per item, in order, unquoted | The rotation. A change needs a restart |
| `messages` | list | `asay <text>` per item in each burst | A.9 |
| `banlist` | list of ban entries | — | **Always enforced**; there is no enable switch (A.9) |
| `enableautokick` | boolean | — | Clan auto-kick switch |
| `clantag` | string (quoted) | — | Case-sensitive substring of a player name that marks a clan member. With an empty tag, no player counts as a member |
| `clanside` | `axis` or `allied` (unquoted) | — | Stored as 0 or 1 (A.8) |
| `clanreserve` | integer (8-bit) | — | Stored only; never used |

ServerManager also sends `dedicated 1`, `port <n>` (from the server block) and a final `server`. These are not
stored in the file. The full start order is: sessionname, domain, `dedicated 1`, port, password, adminpass,
style, maxclients, pointlimit, roundlimit, roundcount, respawntime, spawnprotection, warmup, inversedamage,
friendlyfire, autoteambalance, 3rdpersonview, allowcrosshair, fallingdmg, allowrespawn, allowvehicles,
cooplives, teamlives, coopdifficulty, maxping, maxfreq, maxinactivity, voicechat, the mapname lines, then
`server`.

### A.8 Enumerations

| Field | What the code accepts | Notes |
|---|---|---|
| `domain` | Any text; typed verbatim | The code does not validate it. The existing summary lists `Internet` and `Local` as the values in use; this cannot be confirmed from the code because the configurator client is not in the reference **(?)**. **Recommendation:** use spectre's rule: `local` or `lan` in any case means local, anything else means internet |
| `style` | Any text; typed verbatim | Not validated. The existing summary lists `Deathmatch`, `Occupation`, `Objectives` and `Cooperative` **(?)**. **Recommendation:** match these four case-insensitively; otherwise keep the value and warn |
| `dificulty` | Lower-cased, then `easy` → 1, `normal` → 2, `hard` → 3, `very hard` (one space) → 4 | Any other value sends no `coopdifficulty` line, so the server keeps its own default. Usually written `Easy`, `Normal`, `Hard`, `Very Hard` |
| `voicechat` | 0 `none`, 1 `vr12`, 2 `sc03`, 3 `sc06`, 4 `truespeech`, 5 `gsm`, 6 `adpcm`, 7 `pcm` | Any other number sends no `voicechat` line |
| `clanside` | Reading: `allied` in any case → 1; **anything else** (including `axis`, `allies`, `1` and empty) → 0. Writing: 0 → `axis`, otherwise `allied` | The stored number is compared with each player's team number from the server's status reply (`team_` field). Whether team 0 or 1 is axis cannot be told from the code, and the in-game messages ServerManager prints for an auto-kick contradict the comparison it makes **(?)** |
| user level | 1 = user, 2 = admin | — |

How auto-kick decides, for reference: a player is kicked when auto-kick is on, the player has not been kicked
already, the name does not contain `clantag`, the team number is below 2, and the team number differs from
`clanside`.

### A.9 Lists and entry formats

- **`maps`**: rotation order, duplicates allowed, no commas possible. The configurator chose the names from a
  catalogue that ServerManager built from `mpmaplist_<server>.txt`. That catalogue holds the `name="…"`
  values of `<MAP>` elements, plus group-header entries that are the lower-cased `type` of `<GAMESTYLE>`
  wrapped in angle brackets (for example `<sometype>`). Whether a header entry could end up in a profile's
  `maps` is unknown **(?)**. **Recommendation:** drop entries of the form `<…>` and warn.
- **`messages` and `ForcedMessages`**: free text. Each item is trimmed before it is sent as `asay <text>`, and
  items that are empty or only whitespace are skipped. Items cannot contain commas, because commas split them.
  ServerManager enforces no length limit (spectre uses 43 characters). Every message is sent at once in each
  burst: global messages first, then the active profile's.
- **`banlist` and `ForcedBanList` entries**: `<IPv4>:><comment>`.
  - Only the text before the **first** `:>` is used. It is compared by exact string equality, with no further
    trimming, against the player's IP written as dotted decimal without leading zeros (for example
    `192.0.2.5`).
  - An entry **without** `:>` has an empty IP part and **never matches**, so it does nothing in ServerManager.
  - The comment is free text and is not used for matching. The configurator's player list delivers
    `<ip>:><player name>`, so comments are usually player names.
  - There are no wildcards, ranges, CIDR, name bans, ports or expiry.
  - Only players on team 0 or 1 are checked. The global list is checked only when `EnableForcedBanList` is
    true; a profile's list is always checked.
- **`users`** (in the server block): user names.

### A.10 What the ServerManager writer produces

Use these points to recognise a file that ServerManager wrote, and to round-trip one.

- **Header:** five `//` lines, the first being `// HD2Server configurator service configuration file` (the
  others warn against editing by hand), then a blank line, a `// Part of service configuration` comment line
  and another blank line. `// Part of users configuration` comes before `<Users>`, and
  `// Dedicated servers configurations` before `<Servers>`.
- **Markers:** exactly `<ServerManager>`, `</ServerManager>`, `<Users>`, `</Users>` and `<Servers>`,
  `</Servers>` in column 0; `<Server>` and `</Server>` indented by 3 spaces; `<config>` and `</config>`
  indented by 6.
- **Indentation of key lines:** 3 spaces for global and user lines, 6 for server keys, 9 for profile keys.
  Keys are padded so that the `=` lines up: global keys to 21 columns, server keys to 14, profile keys to
  16. The one exception is `clanreserve`, which is padded to 15, so its `=` sits one column further left. Each
  `=` is surrounded by single spaces. Blank lines separate groups of keys.
- **Key order:**
  - Global: ServerIP, ServerPort, HD2DSPath, EnableWatchDog, WatchdogInterval, EnableMessaging,
    MessagingInterval, EnableReboot, RebootInterval, EnableForcedMessages, ForcedMessages,
    EnableForcedBanList, ForcedBanList.
  - Users: one `user` line per user.
  - Server: name, running, watchdog, messages, users, port, currentconfig, then the profiles.
  - Profile: name, domain, style, sessionname, maxclients, pointlimit, roundlimit, roundcount, respawntime,
    spawnprotection, warmup, inversedamage, friendlyfire, autoteambalance, 3rdpersonview, allowcrosshair,
    fallingdmg, allowrespawn, allowvehicles, dificulty, respawnnumber, teamrespawn, password, adminpass,
    maxping, maxfreq, maxinactivity, voicechat, maps, messages, banlist, enableautokick, clantag, clanside,
    clanreserve.
- **Always quoted:** HD2DSPath; every list item (ForcedMessages, ForcedBanList, users, maps, messages,
  banlist); the user name and password; the server name; currentconfig; and the profile's name,
  sessionname, password, adminpass and clantag.
- **Never quoted:** ServerIP, all numbers, booleans (always lower-case `true` or `false`), domain, style,
  dificulty, clanside (`axis` or `allied`) and the user level.
- **Empty lists:** nothing follows `= `, so the line ends with `=` and one trailing space.
- **No escaping:** a value containing `,` is written as it is and gets split when read back; a `"` is written
  raw.
- **Every key is always written,** including ones that are never used (`EnableReboot`, `clanreserve`, and so
  on).
- **End of file:** `</Servers>`, then a blank line. CRLF throughout.

### A.11 Surprises worth knowing

- `dificulty` has one "f", `3rdpersonview` starts with a digit, and `messages` is a boolean in `<Server>` but
  a list in `<config>`.
- Commas cannot appear in **any** value, quoted or not. A session name, path, password or message with a comma
  is dropped (scalars) or split into broken pieces (lists, which keep a stray `"`).
- An empty unquoted list item, or an integer that does not parse, prevents the service from starting.
- The per-server `watchdog` and `messages` flags, `EnableReboot`, `RebootInterval` and `clanreserve` are
  stored but have no effect.
- `currentconfig` is a profile name, matched case-sensitively, and there is no fallback when it matches
  nothing.
- Defaults differ between "key missing from an existing file" and "new file": `MessagingInterval` is 300
  versus 180, and `ServerIP` is empty versus `127.0.0.1`.
- Ban entries without `:>` do nothing. A profile's ban list cannot be switched off.
- Integer fields are 8 or 16 bits wide (A.7), so out-of-range values wrap or are fatal (A.5).
- User passwords, server passwords and admin passwords are plaintext.

### A.12 Example file the ServerManager reader accepts (invented values)

```text
// Invented example for importer tests.

<ServerManager>

   ServerIP             = 192.0.2.10
   ServerPort           = 2332
   HD2DSPath            = "C:\Games\HD2\HD2DS.exe"

   EnableWatchDog       = true
   WatchdogInterval     = 90

   EnableMessaging      = true
   MessagingInterval    = 300

   EnableReboot         = false
   RebootInterval       = 48

   EnableForcedMessages = true
   ForcedMessages       = "Welcome to Coop #1","Play fair"

   EnableForcedBanList  = true
   ForcedBanList        = "203.0.113.7:>Player1","203.0.113.8:>Player2"

</ServerManager>

<Users>

   user = "Admin","example-pass",2

</Users>

<Servers>

   <Server>

      name          = "Coop #1"
      running       = true
      watchdog      = true
      messages      = true

      users         = "Admin"
      port          = 11001

      currentconfig = "Coop hard"

      <config>

         name            = "Coop hard"

         domain          = Internet
         style           = Cooperative
         sessionname     = "Coop #1"
         maxclients      = 6
         pointlimit      = 0
         roundlimit      = 5
         roundcount      = 3
         respawntime     = 3
         spawnprotection = 5
         warmup          = 10
         inversedamage   = 100
         friendlyfire    = true
         autoteambalance = false
         3rdpersonview   = false
         allowcrosshair  = true
         fallingdmg      = true
         allowrespawn    = true
         allowvehicles   = true
         dificulty       = Hard
         respawnnumber   = 3
         teamrespawn     = true

         password        = ""
         adminpass       = "example-admin"

         maxping         = 0
         maxfreq         = 50
         maxinactivity   = 0
         voicechat       = 0

         maps            = "CoopMapA","CoopMapB"

         messages        = "Coop rules: stay together"
         banlist         = "198.51.100.23:>Player3"

         enableautokick  = false
         clantag         = ""
         clanside        = axis
         clanreserve    = 0

      </config>

      <config>

         name            = "Occupation night"

         domain          = Internet
         style           = Occupation
         sessionname     = "Coop #1 Occupation"
         maxclients      = 24
         pointlimit      = 50
         roundlimit      = 20
         roundcount      = 1
         respawntime     = 10
         spawnprotection = 5
         warmup          = 10
         inversedamage   = 100
         friendlyfire    = false
         autoteambalance = true
         3rdpersonview   = false
         allowcrosshair  = false
         fallingdmg      = true
         allowrespawn    = true
         allowvehicles   = true
         dificulty       = Normal
         respawnnumber   = 0
         teamrespawn     = false

         password        = "example-join"
         adminpass       = "example-admin"

         maxping         = 400
         maxfreq         = 50
         maxinactivity   = 300
         voicechat       = 2

         maps            = "OccMapA","OccMapB","OccMapC"

         messages        =
         banlist         =

         enableautokick  = true
         clantag         = "[TAG]"
         clanside        = allied
         clanreserve    = 0

      </config>

   </Server>

</Servers>
```

What the reader gets from this file:

- One user, `Admin`, at level 2.
- One server, `Coop #1`, on port 11001, granted to `Admin`, marked to autostart.
- Two profiles. `Coop hard` is active. `Occupation night` has empty `messages` and `banlist`, and
  `clanside` 1.
- The two global ban entries are active.

---

## Part B — spectre `hd2_server_config.json`

### B.1 Location and life cycle

- The server utility and web UI use `<folder of spectre exe>\content\server_utility\hd2_server_config.json`.
  The desktop (egui) module uses `content/server_utility/hd2_server_config.json` relative to the working
  directory, which is the same file when spectre is started from its own folder.
- A missing file gives the built-in document defaults (B.3), with no error.
- If the file cannot be read, is not valid JSON, or does not fit the schema, **every caller silently uses the
  built-in defaults instead**. The next save then overwrites the file with those defaults plus whatever is
  being saved. **That loses data.**
- spectre re-reads the file on every watchdog cycle (about 5 s) and writes it in full on every save.
- Related files in the same folder, which are not part of this format: `last_restart.txt` (Unix seconds of
  the last scheduled restart) and the script `spectre_ds_<sanitised server name>.txt`, which is written
  **next to the dedicated-server exe**. Live PIDs are kept elsewhere, in `spectre_config.json` under
  `server_pids` (port → PID).

### B.2 Serialisation rules

- The file must be valid UTF-8. No BOM is written. A leading BOM makes parsing fail, so spectre falls back to
  the defaults.
- spectre writes pretty-printed JSON: 2-space indentation, `"key": value`, LF line endings, no final newline,
  non-ASCII characters written literally, fields in the order of the tables below.
- Field names are the snake_case names shown; there is no rename rule. The only alias is `banList`, accepted
  for `ban_list` when reading.
- **Unknown fields are ignored** at every level.
- A **duplicate key** in one object is an error, so the whole file falls back to the defaults. This includes
  having both `ban_list` and `banList`.
- **`null` is rejected for every field**, because no field is optional-typed. A field may be missing, where
  the tables allow it, but it must not be null.
- Integers must be JSON integer literals within the stated range. `5.0`, `"5"`, negative values for unsigned
  types, or values out of range are errors.
- Booleans must be JSON `true` or `false`.
- There are **no Rust enums** in the schema. Categorical values are plain strings (`domain`, `style`,
  `difficulty`, `clan_side`) or integers (`voice_chat`).

### B.3 Schema

#### Top-level object

| Field | Type | Required | Notes |
|---|---|---|---|
| `server_manager` | object (B.3.1) | yes | |
| `users` | array of User (B.3.2) | yes | |
| `servers` | array of Server (B.3.3) | yes | |

When the file is missing, spectre uses these document defaults: `server_manager` with its built-in values
(see the note under B.3.1); `users` = one user `Admin` with an empty password and `privilege_level` 2;
`servers` = empty. The UI then adds a server `Server 1` on port 11001 with a single profile `Default`
(style `Occupation`), and that server's `current_config` is `Default`.

#### B.3.1 `server_manager`

| Field | Type | Required | If missing | Meaning |
|---|---|---|---|---|
| `enable_watchdog` | bool | **yes** | — | Restart a crashed server (checked about every 5 s) |
| `restart_interval_days` | u32 | no | 0 | Scheduled restart of **all** servers every N days; 0 turns it off. The UI caps it at 365 |
| `enable_forced_ban_list` | bool | **yes** | — | Enforce `forced_ban_list` |
| `forced_ban_list` | array of string | **yes** | — | Ban entries (B.5). The web UI never edits this list; it only passes it through |
| `log_rotation_days` | u32 | no | 0 | Clear the application log after N days; 0 turns it off |
| `enable_automated_announcements` | bool | no | false | Global announcement rotation on or off |
| `automated_announcements` | array of string | no | [] | Global rotation list. The UI limits each entry to 43 characters |
| `automated_announcement_interval_minutes` | u32 | no | **0** | Minutes between announcements. When the key is missing the value is 0, not 5; at runtime anything below 1 counts as 1. The UI writes 1 to 1440 and shows 5 when the value is null or missing |
| `enable_restart_announcements` | bool | no | false | Countdown messages (5 min, 1 min, 10 s) before a scheduled restart |
| `use_global_announcements` | bool | no | **true** | true: one global list for every server. false: each server uses its own list (B.3.3) |

Note: the built-in default object, which is used only when the whole file is missing, has
`enable_forced_ban_list` = true and an interval of 5. When individual keys are missing from an existing file,
the values in the "If missing" column apply instead.

#### B.3.2 `users[]`

| Field | Type | Required |
|---|---|---|
| `username` | string | yes |
| `password` | string (plaintext) | yes |
| `privilege_level` | u8 | yes |

spectre does not use these users for anything; they are kept for compatibility.

#### B.3.3 `servers[]`

| Field | Type | Required | If missing | Meaning and use |
|---|---|---|---|---|
| `name` | string | **yes** | — | Display name; also used in the script file name |
| `running` | bool | **yes** | — | **Not** a desired state and **not** used for autostart. When the file is served to the UI it is overwritten from the live PID map, so the saved value is a snapshot |
| `watchdog` | bool | **yes** | — | Not used |
| `messages` | bool | **yes** | — | Not used |
| `users` | array of string | **yes** | — | Not used |
| `port` | u16 | **yes** | — | Game port of the dedicated server. It is also the server's identity at runtime: the PID map, announcements and ban enforcement all look servers up by port, so duplicate ports collide. The UI gives new servers the highest existing port + 4 |
| `use_sabre_squadron` | bool | **yes** | — | true: start `hd2ds_sabresquadron_path`. false: start `hd2ds_path` |
| `hd2ds_path` | string | no | "" | Path to `HD2DS.exe`. Surrounding `"` are stripped before use |
| `hd2ds_sabresquadron_path` | string | no | "" | Path to `HD2DS_SabreSquadron.exe`. Same quote handling |
| `mpmaplist_path` | string | no | "" | Map catalogue the UI reads |
| `available_maps_by_style` | object: string → array of string | no | {} | **Derived cache**, left out when empty. Keys are `Objectives`, `Occupation`, `Deathmatch` and `Cooperative`, built from `mpmaplist.txt` (`hd2multiplayer`, `teamplay`, `deathmatch` and `cooperative` styles). It may appear in saved files. Ignore it on import |
| `current_config` | string | **yes** | — | **Name** of the active profile, not an index. See "Profile lookup" below |
| `configs` | array of ServerConfig (B.3.4) | **yes** | — | Profiles |
| `enable_automated_announcements` | bool | no | false | Per-server rotation; used only when `use_global_announcements` is false |
| `automated_announcements` | array of string | no | [] | Per-server rotation list |
| `automated_announcement_interval_minutes` | u32 | no | **0** | Anything below 1 counts as 1 |

Profile lookup: `current_config` is matched exactly and case-sensitively against `configs[].name`, and the
first match wins.

- If nothing matches, starting the server fails. Ban enforcement then falls back to the first profile.
- On load, the web UI resets `current_config` to the first profile's name if it matches nothing.
- The web UI also sets `current_config` to whichever profile was edited last.

Path rules of the web UI: when saving over HTTP, the UI rejects paths that are empty, longer than 2048
characters, contain NUL, start with a URL scheme, or use `..` to climb above their root. It also requires
the exe file names `HD2DS.exe` and `HD2DS_SabreSquadron.exe`, in any case. The desktop WebView save path does
not check paths. The file format itself accepts any string.

#### B.3.4 `configs[]` (ServerConfig)

**Every field is optional.** The whole object has a default, so any missing field takes the value in the
"Default" column. An empty object `{}` is a valid profile: its name is `""` and its rotation is `["Alps3"]`.

| Field | Type | Default | ServerManager key |
|---|---|---|---|
| `name` | string | `""` | `name` |
| `domain` | string | `"Internet"` | `domain` |
| `style` | string | `"Objectives"` | `style` |
| `session_name` | string | `"A Spectre Session"` | `sessionname` |
| `max_clients` | u8 | 32 | `maxclients` |
| `point_limit` | u8 | 0 | `pointlimit` |
| `round_limit` | u8 | 5 | `roundlimit` |
| `round_count` | u8 | 3 | `roundcount` |
| `respawn_time` | u16 | 3 | `respawntime` |
| `spawn_protection` | u8 | 5 | `spawnprotection` |
| `warmup` | u8 | 10 | `warmup` |
| `inverse_damage` | u8 | 100 | `inversedamage` |
| `friendly_fire` | bool | true | `friendlyfire` |
| `auto_team_balance` | bool | true | `autoteambalance` |
| `third_person_view` | bool | false | `3rdpersonview` |
| `allow_crosshair` | bool | true | `allowcrosshair` |
| `falling_dmg` | bool | true | `fallingdmg` |
| `allow_respawn` | bool | false | `allowrespawn` |
| `allow_vehicles` | bool | true | `allowvehicles` |
| `difficulty` | string | `"Hard"` | `dificulty` |
| `respawn_number` | i32 | 0 | `respawnnumber` |
| `team_respawn` | bool | true | `teamrespawn` |
| `password` | string | `""` | `password` |
| `admin_username` | string | `""` | — (spectre only; never sent to the server) |
| `admin_pass` | string | `""` | `adminpass` |
| `max_ping` | u16 | 0 | `maxping` |
| `max_freq` | u16 | 50 | `maxfreq` |
| `max_inactivity` | u16 | 0 | `maxinactivity` |
| `voice_chat` | u8 | 0 | `voicechat` |
| `maps` | array of string | `["Alps3"]` (**not** empty) | `maps` |
| `messages` | array of string | [] | `messages` (spectre never sends these) |
| `ban_list` (also read as `banList`) | array of string | [] | `banlist` |
| `enable_whitelist` | bool | false | — (spectre only) |
| `whitelist` | array of string | [] | — (spectre only) |
| `enable_auto_kick` | bool | false | `enableautokick` (stored, unused) |
| `clan_tag` | string | `""` | `clantag` (stored, unused) |
| `clan_side` | string | `"axis"` | `clanside` (stored, unused) |
| `clan_reserve` | u8 | 0 | `clanreserve` (stored, unused) |

The integer widths are the same as ServerManager's storage widths.

Constraints the web UI applies when a profile is edited and saved there. Hand-edited files may break them:

- `max_clients` 1 to 32, and at most 6 for `Cooperative`.
- `round_count` 1 to 20, `spawn_protection` at most 30, `warmup` at most 60, `inverse_damage` at most 200,
  `respawn_number` 0 to 99, `voice_chat` at most 6.
- Forced by style: `point_limit` is 0 for Cooperative and Objectives. In Deathmatch, `inverse_damage` is 100
  and `friendly_fire` is false. `auto_team_balance` is false in Cooperative and Deathmatch. `allow_respawn` is
  true in Cooperative, Deathmatch and Occupation.

### B.4 Spellings and how each field reaches the server

spectre writes the script to a file and starts the exe with `-cmd -exec <file>`. Its handling differs from
ServerManager's in these places:

| Setting | ServerManager | spectre |
|---|---|---|
| domain | `domain <value>`, verbatim | `local` or `lan` in any case → `domain local`; anything else (`Internet`, empty, …) → `domain internet`. The UI writes `Internet` or `local`. On load it turns the exact value `LAN` into `local` and shows any other unknown value as `Internet`, which it saves on the next edit |
| port, password, adminpass | Always sent | Sent **only for the internet domain**. `adminpass` is also skipped when empty |
| style | Verbatim | Lower-cased. The UI's values are `Deathmatch`, `Occupation`, `Objectives` and `Cooperative` (labelled "Coop") |
| difficulty | `easy`/`normal`/`hard`/`very hard` → 1 to 4, otherwise nothing sent | Same mapping, case-insensitive, otherwise **3**. The UI writes `Easy`, `Normal`, `Hard` and `Very hard` |
| respawn_number → `cooplives` | Verbatim | 0 is sent as `-1`, meaning unlimited, as the official server launcher writes "no limit"; the importer keeps it as -1 |
| voice_chat | 0 to 7 as in A.8, otherwise nothing | 0 to 7 with the same codec names, anything else → `none`. The UI offers 0 to 6, labelled "Not used" and codecs of 1.2, 3.2, 6.4, 8.0, 13.0 and 32.0 kbps, and the select is disabled |
| Extra lines | `dedicated 1`, `server` | Also sends `autorestart 0`, `spawnonstart 0`, `dedicated 1` and `server` |
| Script order | See A.7.4 | sessionname, style, mapname lines, maxclients, pointlimit, roundlimit, roundcount, allowrespawn, respawntime, spawnprotection, friendlyfire, inversedamage, warmup, autoteambalance, 3rdpersonview, fallingdmg, domain, [port, password, adminpass], allowvehicles, maxping, maxfreq, maxinactivity, voicechat, `autorestart 0`, coopdifficulty, cooplives, allowcrosshair, `spawnonstart 0`, teamlives, `dedicated 1`, `server` |
| Messages | Burst every `MessagingInterval` seconds: global messages, then the profile's | One message per interval, **rotating**. Either the global list or the per-server list, never both. The profile's `messages` are never sent |

### B.5 Ban list and whitelist entries (`forced_ban_list`, `ban_list`, `whitelist`)

- The format is `<IPv4>` or `<IPv4>:><comment>`.
- The IP part is the text before the first `:>`, or the whole entry when there is none, trimmed. It is
  compared by exact string equality with the player's IP written as dotted decimal without leading zeros.
  There are no wildcards and no CIDR.
- The comment is the trimmed text after `:>`. It appears in the kick message, cut to 21 characters. The UI
  limits a ban comment to 21 characters when it is entered; whitelist comments have no limit. A ban added
  from the UI's player list gets the comment `Unspecified ban`.
- Order of checks for each player: the forced list (if `enable_forced_ban_list` is on and the list is not
  empty), then the active profile's `ban_list` (always, when not empty), then the whitelist. With
  `enable_whitelist` on, anyone whose IP is not on the whitelist is kicked, which means **everyone** is kicked
  when the whitelist is empty.
- Compatibility with ServerManager: ServerManager entries (`IP:>comment`) are valid in spectre as they are. A
  bare IP **is** enforced by spectre but **ignored** by ServerManager.

### B.6 Fields spectre stores but does not act on

These fields are kept on round-trip but have no runtime effect in spectre: `users` (top level);
`servers[].running`, `watchdog`, `messages` and `users`; `configs[].messages`, `admin_username`,
`enable_auto_kick`, `clan_tag`, `clan_side` and `clan_reserve`. `use_sabre_squadron` chooses the exe, but ban
enforcement ignores it and assumes the same memory layout for both exes.

### B.7 How ServerManager values map to spectre

| ServerManager | spectre | Conversion notes |
|---|---|---|
| `ServerIP` | — | No equivalent |
| `ServerPort` (remote admin) | — | No equivalent. spectre's HTTP port is not stored in this file |
| `HD2DSPath` (one, global) | per-server `hd2ds_path` or `hd2ds_sabresquadron_path`, plus `use_sabre_squadron` | **Recommendation:** decide by the exe file name, `HD2DS_SabreSquadron.exe` versus `HD2DS.exe`, ignoring case |
| `EnableWatchDog` | `enable_watchdog` | Direct |
| `WatchdogInterval` (s) | — | spectre's interval is fixed at about 5 s |
| `EnableMessaging` + `EnableForcedMessages` + `ForcedMessages` | `enable_automated_announcements` + `automated_announcements` (with `use_global_announcements` true) | spectre rotates instead of sending a burst. Its UI caps entries at 43 characters |
| `MessagingInterval` (seconds) | `automated_announcement_interval_minutes` | Convert seconds to minutes and round up, with a minimum of 1 |
| `EnableReboot`, `RebootInterval` | (`restart_interval_days`) | Not equivalent. ServerManager's values are unused and the unit is unknown, so do not convert them automatically |
| `EnableForcedBanList`, `ForcedBanList` | `enable_forced_ban_list`, `forced_ban_list` | Direct |
| `user = "n","p",lvl` | `users[] {username, password, privilege_level}` | Direct |
| server `name`, `running`, `watchdog`, `messages`, `users`, `port`, `currentconfig` | `name`, `running`, `watchdog`, `messages`, `users`, `port`, `current_config` | Direct. Note the meaning of `running` differs (A.7.3 and B.3.3) |
| profile `messages` | `configs[].messages` | Stored but unused in spectre. Its nearest equivalent is the per-server announcement list |
| Profile keys | B.3.4 table | `dificulty` → `difficulty`; `3rdpersonview` → `third_person_view`; `clanside` `axis`/`allied` → `clan_side` string |

### B.8 Example JSON that spectre accepts (invented values)

The second profile shows the defaults filling in the missing fields.

```json
{
  "server_manager": {
    "enable_watchdog": true,
    "restart_interval_days": 0,
    "enable_forced_ban_list": true,
    "forced_ban_list": [
      "203.0.113.7:>Player1",
      "203.0.113.8"
    ],
    "log_rotation_days": 7,
    "enable_automated_announcements": true,
    "automated_announcements": [
      "Welcome to Coop #1",
      "Play fair"
    ],
    "automated_announcement_interval_minutes": 5,
    "enable_restart_announcements": false,
    "use_global_announcements": true
  },
  "users": [
    {
      "username": "Admin",
      "password": "example-pass",
      "privilege_level": 2
    }
  ],
  "servers": [
    {
      "name": "Coop #1",
      "running": false,
      "watchdog": true,
      "messages": true,
      "users": [
        "Admin"
      ],
      "port": 11001,
      "use_sabre_squadron": true,
      "hd2ds_path": "",
      "hd2ds_sabresquadron_path": "C:\\Games\\HD2\\HD2DS_SabreSquadron.exe",
      "mpmaplist_path": "C:\\Games\\HD2\\mpmaplist.txt",
      "current_config": "Coop hard",
      "configs": [
        {
          "name": "Coop hard",
          "domain": "Internet",
          "style": "Cooperative",
          "session_name": "Coop #1",
          "max_clients": 6,
          "point_limit": 0,
          "round_limit": 5,
          "round_count": 3,
          "respawn_time": 3,
          "spawn_protection": 5,
          "warmup": 10,
          "inverse_damage": 100,
          "friendly_fire": true,
          "auto_team_balance": false,
          "third_person_view": false,
          "allow_crosshair": true,
          "falling_dmg": true,
          "allow_respawn": true,
          "allow_vehicles": true,
          "difficulty": "Hard",
          "respawn_number": 3,
          "team_respawn": true,
          "password": "",
          "admin_username": "",
          "admin_pass": "example-admin",
          "max_ping": 0,
          "max_freq": 50,
          "max_inactivity": 0,
          "voice_chat": 0,
          "maps": [
            "CoopMapA",
            "CoopMapB"
          ],
          "messages": [],
          "ban_list": [
            "198.51.100.23:>Player3"
          ],
          "enable_whitelist": false,
          "whitelist": [],
          "enable_auto_kick": false,
          "clan_tag": "",
          "clan_side": "axis",
          "clan_reserve": 0
        },
        {
          "name": "Occupation night",
          "style": "Occupation",
          "session_name": "Coop #1 Occupation",
          "maps": [
            "OccMapA",
            "OccMapB"
          ]
        }
      ],
      "enable_automated_announcements": false,
      "automated_announcements": [],
      "automated_announcement_interval_minutes": 5
    }
  ]
}
```

---

## Part C — Open questions

1. **Domain and style spellings.** ServerManager's code does not validate or normalise them, and the
   configurator client that wrote them is not in the reference. The spellings come from the existing summary
   and spectre's UI only.
2. **Range checking.** Whether ServerManager was compiled with range checking decides whether out-of-range
   integers wrap or are fatal. The Delphi project options were not read.
3. **Runtime-library details.** Bare-LF line ends, Ctrl-Z as end of file and `$` hex integers come from the
   Delphi runtime library, not from the program's code.
4. **Code page.** ServerManager's code page is whatever the writing machine used.
5. **`RebootInterval` unit.** Unknown, and the setting is never used.
6. **`clanside` and team numbers.** The server's side is now known: `team_` 0 is Axis, 1 Allied and 2 a
   player still choosing ([04](04-live-check.md), run 5). So ServerManager's stored 0 (`axis`) and 1
   (`allied`) are the server's numbers for the same sides. Still unknown: its auto-kick messages
   contradict the comparison its code makes, so which side it really kept clear is open.
7. **Catalogue headers in `maps`.** Whether `<style>` header entries can occur in a rotation is unknown.
8. **`respawnnumber` 0.** ServerManager sends 0 and spectre sends -1; what the server does with 0 is not
   shown in either program.
9. **Unmatched `currentconfig`.** ServerManager's behaviour when it names no profile is undefined.
