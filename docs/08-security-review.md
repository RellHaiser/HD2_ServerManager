# 08 — Security review (Phase 6j)

A review of hd2sm against the threat model and controls of `02-plan.md` §12, done 2026-11-12 on the code
at step 6i. Four areas were read in full, each by its own reviewer, and every finding was then checked
against the code before it was fixed or recorded here:

- **A**, the admin site: routes and their checks, sessions, CSRF, sign-in, sudo, roles;
- **B**, the public site and the loopback control API;
- **C**, file handling and secrets: uploads, zips, instances, backups, the store, logs;
- **D**, game server control and native code: typed console lines, the query, every `unsafe` block,
  the shell-outs.

Besides the reading:

- `cargo deny check` passes: advisories, bans, licences and sources. The one advisory ignored in
  `deny.toml` (an unmaintained build-time dependency of askama) is unchanged.
- Fuzz-style tests in the normal suite feed random and mutated input to every parser that reads
  outside data. They use a seeded generator, so a failure repeats, and need no new dependency:
  - `hd2sm-core/tests/fuzz.rs`: console lines, typed admin lines and `asay` text, `mpmaplist.txt`, both
    legacy configs, mod entry paths, public descriptions;
  - `hd2sm-query/tests/fuzz.rs`: the UDP status reply, with a round trip;
  - `hd2sm-win/tests/fuzz_zip.rs`: mutated zips, 15 hostile entry names, a case collision, executable
    content and a zip bomb, checking that nothing lands outside the folder and the limits hold.
- `hd2sm-win` now denies `unsafe` outside its `win` module, and `hd2smw.exe` forbids it.

**The external review** before the admin site is exposed to the internet (§12.2) stays the owner's
decision. This review does not replace it, and neither do the outside tests below.

## Outside tests (2026-12-23)

Two tests against a running hd2sm 0.4.0, on Windows Server 2022 behind Caddy with HTTPS, the public and admin
sites on one host name. Every finding was then checked against the code. The fixes are in the versions after
0.4.0.

- **ZAP** (Zed Attack Proxy), run by the owner from another computer, not signed in: no high alerts, one medium (a false positive) and one low.
- **Abacus.AI's pentest**, about 35 minutes by automated agents signed in as an installation admin: two low
  findings. The full text of the second was not available to the owner.

| # | Source | Severity | Finding | Result |
|---|---|---|---|---|
| E1 | ZAP | low (ZAP: informational) | The admin site's forms were sent only by htmx. With its script blocked or not loaded yet, the browser submitted them itself by GET, so a password went into the URL and the browser's history, and into a proxy's log if it keeps one. | **Fixed.** Every form with a password or a two-step code has `method="post"`. A test checks the templates. |
| E2 | Abacus.AI | low | A taken name was answered with SQLite's own message, which names tables and columns. | **Fixed.** Each unique value has its own plain message. Tested. |
| E3 | Abacus.AI | low | A missing security header: from what could be read, HSTS. hd2sm sends none on the public site, nor by default on the admin site with `tls = "off"`. The proxy's own header had a comma where a semicolon belongs, so browsers ignored it. | **Proxy setting.** The operator guide (section 5) now has a tested example. |
| E4 | ZAP | info | `Cache-Control` was sent twice: the proxy added `no-store` to every answer, next to hd2sm's own value. | **Proxy setting.** The operator guide says to leave this header to hd2sm. |

**Not problems:**
- "Absence of Anti-CSRF Tokens" (ZAP, medium): the public action forms carry a signed token that expires
  after 10 minutes, in a field ZAP does not know (`token`). Posts from other sites are refused as well.
- "Timestamp Disclosure" (ZAP, low): the time that token was issued.
- "Profile IDOR: exploitable" (a label on Abacus.AI's live map): its write-up is E2. Every profile route
  checks that the profile belongs to the server in the address, which a test covers.

**Tried by Abacus.AI without a finding:** console command injection, paths in mod uploads and downloads,
branding images and instances, XXE in map lists, SQL injection in bans and players, script injection in
logs and branding, the sudo step, set-password links, the visitors' action tokens, `doctor` and the
metrics, and the watchdog settings.

**Not covered:**
- What a user with few rights can reach: the only account used was an installation admin.
- Two-step sign-in, which was switched off for the test.
- The game servers' own ports, and so D2 below.
- Behind the sign-in, by ZAP. Over half of the answers it got were 4xx, so it may also have missed part of
  the public site.

## Fixed

| # | Severity | What was wrong | Fix |
|---|---|---|---|
| B1 | medium | No header timeout, no first-request timeout and no connection cap on the admin and public listeners: a slow client could hold connections open without end. | Headers and a connection's first request within 15 s. At most 2,048 connections per listener and 64 per address (an IPv6 address counted by its /64; a trusted proxy is not limited per address). `hd2sm-web::listener`. |
| B2 | medium | Every per-address limit used the full IPv6 address, so one /64 gave unlimited fresh addresses: page requests, downloads, self-service tries and actions, sign-in throttling. | An IPv6 address counts as its /64 (`session::limit_key`) for the public limits, the stored visitor hash and the admin throttle. |
| B3 | medium | Past 50,000 addresses the public limiter scanned its whole map on every request, under a lock; its 2-minute memory was shorter than the download window. | A sweep at most every 10 s that drops an address only once its own window has passed; at most 200,000 addresses, after which new ones wait. |
| D1 | medium | `%` was allowed in map names and typed admin lines. The server uses a typed map name as a printf-style format (found in the client's decompile), so `mapname %n…` could read or write memory in the server. | `%` is refused in map names and anywhere in a typed admin line. In `asay` text it becomes `?`, since nobody knows whether chat is formatted the same way and player names reach chat through welcome messages. |
| D3 | medium | `setup --apply` runs elevated over folders the hd2sm account can change. Its permission walk checked each entry, then set permissions by path: a folder swapped for a junction in between would have redirected it outside the tree. | Every entry is opened without following links. Its kind and link count come from that handle, its real location (`GetFinalPathNameByHandleW`) must be its expected place under the root, and the permissions are set on the handle. Tested with a junction in the tree. |
| D4 | medium | One control character in one player's name made hd2sm reject the whole player table and fall back to names without addresses, so IP bans and the IP whitelist stopped working while that player was on. | A table with odd names is still used when its players are exactly those the status query reports: garbage memory would not match them. |
| A1 | medium | A correct password cleared the account's failure count before the TOTP step, so guesses at the code never built up a lockout. | With TOTP on, the account's count is cleared only after the code is right. |
| A2 | medium | Sign-in checked the throttle, then ran Argon2 (about 19 MiB each). Hundreds of parallel requests all passed the check and ran at once. | At most 4 Argon2 runs at a time; the throttle is checked again when a request's turn comes. |
| A3 | medium | Extending, making permanent or revoking a ban returned the ban with its IP address, also to users who may not see addresses. | These answers hide the address as the ban list does. Tested. |
| C1 | medium | A mod version could end in `.`. Windows drops the dot, so `1.0.` was the folder of `1.0`: adding it deleted 1.0's files and put new ones in their place. Two adds of one version could also race. | Versions ending in `.` (and device names) are refused, and versions are added one at a time. |
| C2 | low–medium | Instances linked base files even when the base was not protected (writable), and the copy fallback could overwrite a file already placed, for example through an 8.3 short name, writing into the base. | Only read-only sources are linked; anything else is copied. A copy never replaces an existing file. |
| B4 | low | A visitor's restart that passed the site's check just before an admin pressed Stop started the server again, and a second Stop then did nothing. | The supervisor ignores a public restart unless the server is still meant to run and no maintenance is on. Tested. |
| B6 | low | The daily key that hashes visitors' addresses was stored in the database, so backups could link a day's records back to addresses. | The key is kept in memory only, and an old stored one is deleted. A restart starts a new key. |
| B8 | low | Error answers on the public site (429, 404, 503) were marked publicly cacheable for 3 s. | Errors are `no-store`. |
| A4 | low | A lockout running out also forgot the failure count, giving the free attempts back about every 10 failures. | The count is kept for a day after the last failure, and keeps escalating. Tested. |
| A5 | low | Re-entering the password (sudo, password change) shared the sign-in key, so anyone who knew a username could lock a signed-in admin out of sudo. Behind a proxy that is not in `admin.trusted_proxies`, every client counts as the proxy. | Re-authentication has its own key per account. `doctor`'s note on `admin.tls = "off"` now says to list the proxy in `trusted_proxies`. |
| A7 | low | The bans page suggested the most-used ban reasons from every server, also to users who only see one. | Only users who see all bans get those suggestions. Tested. |
| A9 | low | Moving TOTP to a new device or turning it off needed only the password, and kept other sessions signed in. | Both now need a code from the current device and end the other sessions. |
| A11 | low | A deleted server's metric history stayed, and a new server given the same id inherited it. | Deleting a server deletes its stored metrics. |
| C4 | low | The device-name check counted bytes, so `COM¹`–`LPT³` passed, and `COM0`/`LPT0` were not listed. Mod and server slugs were never checked. | Characters are counted, 0–9 and ¹²³ are covered, and slugs and versions are checked too. |
| C5 | low | Deleting a tree followed a junction at its top, and the upload sweep followed links. | A link or junction at the top is refused; the sweep removes links as links. Tested. |
| C9 | low | After a port change, a crash left the old port's `XDServer_<port>.txt`, with the join password. | The old port's file is deleted too. |
| D5 | low | `nextmap` takes an argument only while hosting; otherwise a second word ran as its own command (`nextmap quit` passed the checks). | A command word as an argument is refused. |
| D6 | low | Chat had no length limit; one long message held up kicks and password changes queued behind it for minutes. | At most 300 characters, as for announcements. |
| D8 | low | After hd2sm restarted and took over a running server, its renamed console window was no longer recognised as the console. | Titles starting `hd2sm - ` (hd2sm's own) count as the console. |
| D9 | low | With no admin password the server keeps a built-in default, according to the client's source port (not checked on the dedicated server). | A profile without one gets a random 20-character admin password at each start. Tested. |

## Recorded, not changed

| # | Severity | Finding | Why it stays, and what reduces it |
|---|---|---|---|
| D2 | high (design) | The game servers run as hd2sm's own account. The 2004 server is internet-facing C++. The client's source port shows it runs console lines that clients send, and indexes players by a number the client supplies. Code execution in a server would have hd2sm's rights: its database, its secrets (DPAPI machine scope) and its folders. | Running each server under its own low-privilege account, or with a restricted token in a job object and access to its own instance only, is a larger change for the owner to decide (it touches launching, adoption, typing into windows and folder permissions). Until then: run hd2sm under a dedicated account that is not an administrator, keep `setup`'s folder permissions, and treat the host as a game server only. |
| D10 | low | A server build hd2sm does not recognise is still launched, with memory reads off; §12.2 says only allow-listed builds run. The exe is hashed, then started by path. | Refusing unknown builds would stop custom builds that work today. Exe profiles can be added (`paths.exe_profiles`), `doctor` warns about unknown builds, and instances are built from checked base installs. An opt-in strict mode can come later. |
| B7 | low | The loopback control API trusts every local process: any account on the host can stop hd2sm, control servers, and read players' addresses and bans. | By design (§13): it serves scripts on the host and has no accounts. A host running game servers should have no other interactive users. A token file could be added if that changes. |
| A6 | low | Set-password and setup links carry their token in the URL query, which a reverse proxy may log. | hd2sm logs no request URLs; links last 24 h (setup: 1 h) and work once. Configure a proxy not to log query strings. |
| A8 | info | An open dashboard keeps its session alive (live updates count as activity) up to the 12-hour limit. | Intended for a status screen; the absolute limit still applies. Lock the screen or sign out. |
| A10 | info | Sudo covers user management and deleting servers only, not retention, global schedules or maintenance. | As decided in step 2b. Audit retention cannot go below 30 days, and every change is audited. |
| A12 | info | Internal errors return their text (which can contain a path) to the client. | Almost every route needs a signed-in user; the text helps admins without host access. |
| A13 | info | If the admin and public sites share a host name, the admin cookie is also sent to the public port. | Changes still need the CSRF token and an `Origin` matching host and port. Use a separate host name for the admin site. |
| B5 | low | Each download request runs a few uncached database queries before the download limit. | The general per-address limit (120 a minute) applies first; installs have a handful of servers and mods. |
| B9 | info | The public form check trusts `Host` and `X-Forwarded-Host`; no HSTS when the public site has TLS (E3 above: a proxy can add it); the public certificate is not reloaded while running. | Cross-site forms are still refused (`Sec-Fetch-Site`). A configured public origin, HSTS and reloading can come with the operator guide's TLS section. |
| B10 | info | Next map makes its live status query (up to 1.5 s) while holding the self-service lock, before the cheap checks. | Bounded by the query timeout; self-service is per visitor and rate limited. |
| C3 | low | The setup token and `backup --out` files rely on their folder's permissions; DPAPI (machine scope) does not protect secrets from other local accounts. | `setup --apply` protects the data folder and `doctor` checks it. Keep backups written elsewhere private. DPAPI protects copies taken off the machine. |
| C6 | low | A user with `mods.manage` can fill the disk: uploads and versions have per-item caps but no total. | `mods.manage` is an installation permission for trusted admins. |
| C7 | info | Restore trusts the backup's contents (the checksums catch damage, not tampering), and checks the run lock once. | Restore only your own backups; the current database is backed up first. |
| C8 | info | The `server.zip` players download is the upload as it was, not a zip of the checked files. The executable deny-list does not cover loader files such as `.manifest`. | Executables are refused from web uploads; only the host can add them. An allow-list of game-data extensions can come later. |
| D6 | low | The console queue has no priorities: announcements and chat go before kicks queued after them. | Chat is now capped (above), and announcements have their limits (at least 30 s apart, 50 × 300 characters). A priority queue is a later change. |
| D7 | low | A kick by slot is not tied to the player meant: the slot can be reused between the read and the typing. | Slots not seen in use, and players still loading, are refused. Sending the expected name with the kick is a later change. |
| D11 | info | The admin console accepts rule values the profile editor would refuse; `restart` or `listobjectives` with no game loaded may crash the server; a half-typed line is prepended to the next one. | Console access is a server-admin permission; the watchdog restarts a crashed server. |

## Checked and sound

**Admin site**
- Every per-server route finds the server through the user's visibility (404 otherwise), then checks the permission on that server. Installation routes need an installation scope, and event streams are filtered per update, re-checking the session.
- Granting rules apply to added and removed roles. The last installation admin is guarded inside store transactions.
- Sessions: 256-bit random ids stored as SHA-256; `__Host-` cookies, Secure, HttpOnly, SameSite=Strict; 30-minute idle and 12-hour absolute limits; a new id after the TOTP code, password, TOTP change and sudo.
- CSRF token on every change; the `Origin` check runs before routing, sign-in included.
- Security headers on every answer; JSON bodies at most 64 KiB.
- `X-Forwarded-For` is read from the right, from trusted proxies only; `allow_ips` is checked before any route.
- Sign-in has generic errors and equal-cost dummy checks. Each TOTP code works once. Tokens are stored hashed, expire, and work once.
- Askama escapes everything; the one `|safe` is a QR code built from module coordinates.

**Public site and API**
- No addresses, ban details or internal paths on public pages, in the JSON, in downloads or in `/metrics`. Hidden and unknown servers look alike.
- Form tokens are HMACs with expiry. The gates, cooldowns and per-visitor limits run under one lock and count only done actions. Forged result links show fixed texts only.
- Descriptions are plain text with `https://` links only. Downloads are built from validated names with bounds-checked ranges.
- The loopback API binds to loopback only, requires the exact `Host` (no DNS rebinding) and a custom header on changes (no browser CSRF).

**Files**
- Zip and folder entries are checked: `..`, absolute paths, `:`, device names, reserved and control characters, trailing dot or space, lengths, case collisions, links, encryption.
- Unpacking uses create-new and counts the bytes actually written. Executables are refused from the web.
- Deletion uses handles that do not follow links and never clears read-only. A server's folder is deleted only when its manifest names that server.
- Restore extracts three fixed names, size- and hash-checked.
- SQL binds every user value; `LIKE` patterns are escaped.
- Profile passwords, TOTP secrets and the TLS key are sealed. Session ids and tokens are hashed. Passwords print as `***` and console lines are redacted in logs. The start script is deleted once the server runs.

**Console and native code**
- The console tokenizer matches the server's for every allowed keyword.
- One command per line, printable ASCII, 49 characters; `kickplayer <number>` is refused. Values refuse quotes, leading digits and separators.
- `asay` takes the rest of the line, so names and placeholders cannot start a command.
- PID reuse is handled through owned handles plus creation time and image path.
- `ReadProcessMemory` lengths, record counts and offsets are checked.
- Win32 buffers are sized and aligned, and handles are freed by guards.
- Shell-outs use fixed scripts with values in environment variables.
- The query parser never panics and accepts replies only from the server's own query port with the matching id.
