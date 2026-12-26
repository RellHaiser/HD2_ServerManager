# hd2sm operator guide

hd2sm runs and watches Hidden & Dangerous 2 dedicated servers on a Windows computer. Each server gets its
own game folder built from a clean copy of the game, its own settings and its own mods. You manage
everything from an admin website or with `hd2sm` commands at the host, and players can get an optional
public page.

This guide takes you from the release zip to running servers. Commands are typed in a Command Prompt or
PowerShell window in hd2sm's folder.

- [1. What you need](#1-what-you-need)
- [2. Install](#2-install)
- [3. Prepare Windows: `hd2sm setup`](#3-prepare-windows-hd2sm-setup)
- [4. First start and the first admin](#4-first-start-and-the-first-admin)
- [5. The admin site: certificates, reverse proxies, access from elsewhere](#5-the-admin-site-certificates-reverse-proxies-access-from-elsewhere)
- [6. Game files: base installs, servers, instances and mods](#6-game-files-base-installs-servers-instances-and-mods)
- [7. The public site](#7-the-public-site)
- [8. Start with Windows: autostart and auto-logon](#8-start-with-windows-autostart-and-auto-logon)
  - [Linux and FreeBSD: a system service](#linux-and-freebsd-a-system-service)
- [9. Backups and restore](#9-backups-and-restore)
- [10. Upgrades](#10-upgrades)
- [11. Privacy and retention](#11-privacy-and-retention)
- [12. Monitoring with Prometheus](#12-monitoring-with-prometheus)
- [13. Moving from ServerManager or spectre](#13-moving-from-servermanager-or-spectre)
- [14. Troubleshooting](#14-troubleshooting)
- [15. Security notes](#15-security-notes)
- [16. What has been tried on a real server](#16-what-has-been-tried-on-a-real-server)

---

## 1. What you need

- **Windows 10 (1809 or later) or Windows Server 2019 or later, 64-bit.**
- **The game's dedicated server**, `HD2DS_SabreSquadron.exe`, the Sabre Squadron build. hd2sm recognises
  the 2004 build; others run, but without reading players' addresses. Install the game the usual way:
  the server reads the CD key from the registry at start.
  [OpenHD2](https://github.com/RellHaiser/OpenHD2_game)'s server, `OpenHD2DS.exe`, runs too. Give
  it a base install of its own, a copy of the game folder with OpenHD2's server files copied in: its
  `LS3DRF.dll` and `rw_data.dll` have the names of the originals. Choose it when adding the server (Server
  program on the admin site, `--exe openhd2` with `hd2sm server add`), then run `hd2sm setup` again:
  DirectPlay has a setting for each program's name, and `OpenHD2DS.exe` gets both the 32-bit and the
  64-bit programs' one, as OpenHD2 comes as either.
- **DirectPlay**, a Windows feature under Legacy Components. `hd2sm setup` turns it on.
- **A Windows account that stays signed in.** The game servers crash in session 0, where Windows services
  run. hd2sm and its servers therefore run in a desktop session: an account that signs in by itself when
  the computer starts, with the screen locked (section 8). A dedicated account that is not an
  administrator is best.
- **One NTFS drive for the game files, hd2sm's instances and its mods.** Each server's folder is then
  made of hard links to the game files and costs almost no space. Across drives every file is copied.
- **Ports.** Each server uses four UDP ports from its game port (11001–11004 for game port 11001). The
  admin site uses TCP 8443 (loopback only by default), the optional public site the TCP port you choose.
  The control API uses 127.0.0.1:8730, on this computer only.

## 2. Install

1. Download `hd2sm-<version>-windows-x64.zip` from the release page. (The release also has archives for
   Linux and FreeBSD, `hd2sm-<version>-linux-x64.tar.gz`, `-linux-arm64.tar.gz` and
   `-freebsd-x64.tar.gz`; see [Linux and FreeBSD](#linux-and-freebsd-a-system-service).) Check its
   SHA-256 against the release notes or the `.sha256` file:

   ```bash
   certutil -hashfile hd2sm-0.1.0-windows-x64.zip SHA256
   ```

2. Unpack it into a folder of its own, for example `C:\hd2sm`. The zip holds:

   | File | What it is |
   |---|---|
   | `hd2sm.exe` | the program |
   | `hd2smw.exe` | starts `hd2sm.exe` without a console window, for the task at logon |
   | `hd2sm.example.toml` | the settings file, with every option explained |
   | `OPERATOR-GUIDE.md` | this guide |
   | `README.md`, `LICENSE-*`, `THIRD-PARTY-NOTICES.txt` | about hd2sm and its licences |
   | `SHA256SUMS` | the SHA-256 of each file in the zip |

3. Copy `hd2sm.example.toml` to `hd2sm.toml` in the same folder and read it through. The defaults are
   safe: the admin site answers only on this computer. Set `[setup] gamespy_host` if your servers are to
   be listed on the community master server (section 3).

4. The programs are not code-signed, so Windows SmartScreen may warn on first start ("Windows protected
   your PC"). After checking the SHA-256, choose More info, then Run anyway.

hd2sm finds its settings as `hd2sm.toml` in the current folder or, failing that, next to `hd2sm.exe`. Run
commands from hd2sm's folder, or give `--config C:\hd2sm\hd2sm.toml`. Its data (database, logs, backups,
certificate) goes to the `data` folder next to `hd2sm.toml` unless `[paths] data` says otherwise.

## 3. Prepare Windows: `hd2sm setup`

`hd2sm setup` lists what Windows still needs for the servers and changes nothing:

```bash
hd2sm setup
```

| Step | What `--apply` does |
|---|---|
| DirectPlay | turns on the DirectPlay feature (may ask for a restart of Windows) |
| DirectPlay IPv4 setting | sets the registry value DirectPlay needs for the server exe |
| GameSpy names in the hosts file | maps the master server names to `[setup] gamespy_host`. It keeps a copy of the old file in `data\setup`, and does nothing without that setting. |
| Firewall rules | one inbound rule per server (its four UDP ports, for its exe), plus one for the admin and public sites when they listen beyond this computer. Rules are in the group `hd2sm`; old ones are removed. |
| Folder permissions | lets only SYSTEM, Administrators and hd2sm's account into the data, instances and mods folders. The servers write their join password into their folders. |

Then make the changes from an elevated prompt (right-click, Run as administrator):

```bash
hd2sm setup --apply
```

Each change is checked again afterwards and the result printed. Notes:

- **Which account gets folder access.** It is the account running setup. If hd2sm runs as another
  account (recommended), set `[setup] account = "hd2sm"` (its name) first. Setup refuses to lock hd2sm's
  own account out of a database it owns.
- **Run it again** after adding servers, changing ports or opening a site to other computers: rules
  follow the servers.
- **Your own firewall:** set `[setup] firewall = false` if you manage it yourself, and allow each
  server's UDP block and the sites' TCP ports.

Then check everything:

```bash
hd2sm doctor
```

`doctor` reads only and prints a fix for anything wrong. The admin site has the same checks on its
Doctor page.

## 4. First start and the first admin

Start hd2sm in a terminal, signed in as the account it will run as:

```bash
hd2sm run
```

On the very first start there are no accounts. hd2sm prints a one-time setup token, valid for an hour,
and the address to open, such as `https://localhost:8443/admin/setup?token=…`. The token is also in
`data\setup-token.txt`, never in the log. Open the address on this computer and create the first
installation admin. hd2sm then asks you to set up two-step sign-in (an authenticator app): installation
admins must use it.

The browser warns about the certificate the first time: it is hd2sm's own, made on first start. The log
prints its SHA-256 fingerprint (`admin certificate SHA-256 …`); compare it with what the browser shows,
then accept it. To stop the warning, import `data\tls\admin.crt` as a trusted certificate.

Instead of the token, an admin account can also be made at the host, which prints a one-time link to set
its password:

```bash
hd2sm user create alice --admin
```

`hd2sm run` keeps running in that terminal; Ctrl+C or `hd2sm stop` (from another terminal) stops it. The
game servers keep running when hd2sm stops, and the next start takes them over. Section 8 makes hd2sm
start with Windows instead.

**Roles.** Installation admins can do everything. Server roles (server admin, server operator,
moderator, viewer) apply to all servers or one. Add people on the admin site's Users page, or with
`hd2sm user create <name> --role server_operator@alpha`. Each gets a one-time link to set a password.

**Lost two-step device.** Another installation admin can reset it on the Users page. If you are the only
one, make a second admin at the host (`hd2sm user create`), sign in with it and reset the first.

## 5. The admin site: certificates, reverse proxies, access from elsewhere

By default the admin site answers on `https://localhost:8443` only.

**From other computers.** Prefer a VPN or a remote desktop session to the host. If the site must be
reachable directly:

1. Set `[admin] bind = "0.0.0.0:8443"`.
2. Restrict who may connect: `[admin] allow_ips = ["192.0.2.0/24"]`.
3. Run `hd2sm setup --apply` again for the firewall rule.

Do not put the admin site on the open internet. It has had two short outside tests, but no full outside
review: see section 15.

**Certificate.**
- The self-signed one covers localhost, the loopback addresses, the computer name and
  `[admin] hostnames`. It is renewed 30 days before it expires.
- To use your own certificate (for example from win-acme), set `tls = "files"` with `cert` and `key` (PEM,
  relative to the data folder). hd2sm reloads them when they change.

**Behind a reverse proxy** (nginx, Caddy, IIS) that does HTTPS:
- Set `[admin] tls = "off"` with a loopback `bind`.
- List the proxy in `[admin] trusted_proxies` (for example `["127.0.0.1"]`). Without it, every visitor
  counts as the proxy: one person's wrong passwords lock everyone out, and `allow_ips` and the audit log
  only see the proxy.
- If the proxy changes the host name, add the public address to `[admin] extra_origins`.
- Configure the proxy not to log query strings: one-time setup links carry their token there.
- Let the proxy send HSTS, which makes browsers use HTTPS only. With `tls = "off"` hd2sm does not send it
  unless `[admin] hsts = true`, and it never does on the public site. In Caddy (the `>` replaces the header if hd2sm sends one too):

  ```caddy
  hd2.example.org {
      header >Strict-Transport-Security "max-age=31536000"
      reverse_proxy 127.0.0.1:8080
  }
  ```

  The value is in seconds, here a year; try `86400` (a day) first. More settings are separated by
  semicolons (`max-age=31536000; includeSubDomains`): with a comma, browsers ignore the whole header.
- Leave `Cache-Control` to hd2sm, which sets it for each page. A proxy that adds its own to every answer
  sends it twice and stops browsers from caching images and downloads.

Use a different host name for the admin site than for the public site.

## 6. Game files: base installs, servers, instances and mods

**Base install.** A clean game folder that servers are built from. Registering it lists and hashes every
file and protects it, so a server can never change it:

```bash
hd2sm base add Vanilla "D:\Games\HD2 Server"
```

Keep the base, `[paths] instances` and `[paths] mods` on one NTFS drive. `hd2sm base verify Vanilla`
checks the folder against what was registered.

The protection has two parts:
- the files are made read-only;
- the folder gets a permission entry, inherited by everything in it, that denies Everyone writing,
  appending and deleting.

The read-only attribute alone can be cleared by anyone; the entry cannot be got round by a program
running as hd2sm's account. It also covers the servers' instances, which share the base's files through
hard links. In Explorer it shows as a "Deny" entry for Everyone on the folder's Security tab.

To change a base yourself, take the protection off first (`hd2sm base remove <name> --unprotect`, then
add it again). Bases registered before this version have only the read-only part: `hd2sm base rescan
<name>` adds the entry, and `doctor` points it out.

Mod versions in the library are protected the same way, since instances link their files too:
- each version's folder gets the entry when the version is added;
- hd2sm takes it off again just before it deletes a version or a mod;
- versions added before this version get it the next time `hd2sm run` starts.

**Servers.** Add one on the admin site's dashboard (Add a server) or at the host:

```bash
hd2sm server add alpha --name "Alpha" --port 11001 --base Vanilla
```

- **Instance:** the server gets its own folder, `instances\alpha\game`, made of links to the base files,
  and a first profile (its game settings) to edit on the admin site.
- **Ports:** game ports must be at least four apart, since each server uses four.
- **Starting:** start the server on the admin site or with `hd2sm server start alpha`. The running hd2sm
  starts it within seconds and restarts it if it crashes or hangs, within the watchdog's limits.

**Profiles** hold the game settings: name, passwords, rotation, rules. Edit them on the server's
Profiles tab, or as TOML files (`hd2sm profile template`, then `hd2sm profile set alpha file.toml
--activate`). A profile with no admin password gets a random one each time the server starts.

**The rotation after a restart.** hd2sm follows the maps a server plays, and a restarted server starts
on the map it was on rather than the rotation's first: after an update, a scheduled restart, a hd2sm
restart, or a stop and start. When the server crashed, hung or failed to start, that map is recorded as
possibly to blame, and the restart begins on the next map instead, so a broken map is not loaded again
and again. The server page's **Map trouble** panel lists the maps with trouble in the last 30 days (how
often, what happened, how long the map had run), and the event log has a `map_trouble` entry for each.
Both behaviours can be switched off in the Watchdog settings. A LAN server reports no map, so none of this
applies to it.

**A LAN server** (domain Local) is possible, but only one per computer. Whatever its port, it hosts on UDP
31567–31568 and is not listed on the master server. It answers no status query, so hd2sm sees it running
from its open port and its players from the server's memory (bans and kicks work). The map and other game
details stay unknown, and its public page cannot offer next map.

**Co-op for more than 6 players.** The game allows only 6 players in a cooperative game. When a co-op
profile asks for more (up to 32), hd2sm changes that limit in the server's memory as it starts it, as
ServerManager did. This works on the 2004 server builds hd2sm recognises; another build keeps 6, and the
server's Events tab says why. Raising a running server above 6 takes effect at its next restart.

**Skip CD-key checks** (a checkbox in the profile editor, off by default). CD keys are no longer handed out,
and the shared key the current GOG and Steam releases install is the same for everyone, so the server
rejects a second player on it as "CD Key in use". With this on, hd2sm patches the server's key check out as
it starts it, and clients join without a valid key. Like the co-op change, it works on the 2004 builds hd2sm
recognises; another build keeps checking keys, with a note on the Events tab. Changing the setting takes
effect at the server's next restart. Leave it off if you run your own CD-key validation master and want keys
checked.

**OpenHD2's own settings.** A server that runs OpenHD2's program (`OpenHD2DS`) has seven settings the official
servers lack, in the profile editor:

| Setting | In a profile file | Command | Applies to | In a new profile |
|---|---|---|---|---|
| Compass | `compass` | `compass` | every style | `server` |
| Knife takedowns | `knife_takedowns` | `knifetakedowns` | cooperative | `on` |
| Carry bodies | `carry_bodies` | `carrybodies` | cooperative | `server` |
| Uniform disguise and stealth meter | `coop_disguise` | `coopdisguise` | cooperative | `server` |
| Simulation fixes | `simulation_fixes` | `simulationfixes` | every style | `on` |
| Climb onto vehicles | `climb_vehicles` | `climbvehicles` | every style | `on` |
| Matching mods only | `check_tables` | `checktables` | every style | `on` |

Each is `on`, `off` or `server`. With `server` hd2sm sends nothing, and the server's ini file
(`HD2_Improved.ini`, beside its program) decides, or OpenHD2's own defaults where it has none. Profiles made
before hd2sm turned knife takedowns, the simulation fixes, climbing onto vehicles and matching mods on keep
what they have. Turning the compass, climbing or matching mods on or off reaches a running server at once; the
others, and going back to `server`, take effect at its next restart. Typed in the console without a value,
each command shows what the server uses. Only soldiers who carry a compass see it, so the map has to allow
it: item 9 in the map's `ALLOWEDITEMS` in `mpmaplist.txt`.

The **simulation fixes** change AI, vehicles, physics and timing, which the server and each player's game
compute for themselves, so all of them need the same setting. OpenHD2 tells its players the server's, and
their games follow it.

**Climbing onto vehicles** was in the game's first version, and a patch took it out: players used it to reach
places a map keeps out of bounds. If that happens on a map, turn it off for the server; the players' games
follow, also in the middle of a map.

**Matching mods only** refuses players whose items, materials or tyres are not the server's, because each
player's game computes shots and driving with its own. Such a player is told what differs, and the server's
console names the player. A mod that changes one of these has to be on the server and on every player's
computer. Turn it off to let everybody in. It is no protection against cheating.

On Windows the server's program has to be **OpenHD2** (`--exe openhd2`). OpenHD2's server installed under
the official server's file name does not get these settings. An OpenHD2 version without one of these commands
ignores it. Before `simulationfixes` only the ini file sets the fixes, on each machine for itself; before
`climbvehicles` no one can climb onto vehicles; before `checktables`, which came last, no one's tables are
checked. The 1.12-compatible build has none of the seven commands: there each player's own game decides about
climbing, and no tables are checked.

**Mods.**
- **Adding:** upload a mod's server files as a zip on the Mods page. Executable content (`.exe`, `.dll`
  and similar) is refused from the web; add such mods at the host, where the files are listed:

  ```bash
  hd2sm mod add cmp 2.4.8 D:\mods\cmp-server.zip --name "CMP" --client server
  ```

- **Using:** choose a server's mods, in order, on its Instance tab (or `hd2sm instance mods alpha
  cmp@2.4.8`), then rebuild the instance. Rebuilding stops the server if it runs and starts it again
  after.
- **What players need:** `--client` says what to download: nothing, the same files, a zip of their own,
  or a link. The public site offers it.

**The map list.** `mpmaplist.txt` says which maps a server knows, with their equipment and objectives. A
server gets it from its base install, or from the last of its mods that has one. A server's
admins (the server admin role) can give it a list of its own on its **Map list** tab; no installation
rights are needed.

- **Editing:** change the text, or load a file into the editor, then save. hd2sm checks the list the way
  the game reads it and refuses one the game would stop reading half-way, naming the line. It also warns
  about profiles whose rotation has a map the list lacks.
- **Using it:** the server reads the list when it starts, so restart it after a change.
- **What it applies to:** only this server. The base install, the mods and other servers stay as they are,
  and rebuilding the instance keeps the list. It is in hd2sm's database, so backups have it.
- **New maps:** listing a map does not install it. Its files must come from the base install or a mod,
  which an installation admin adds.
- **When the base or a mod brings a newer list,** the server keeps its own. The tab says so and shows which
  maps differ; saving again, or going back to the other list, settles it.
- **Servers without an instance** (imported ones that run from their old game folder) need one first:
  hd2sm does not change folders it did not build.

## 7. The public site

The public site shows your servers, their players and map rotation, mod downloads, and two buttons
visitors may use when they are switched on:
- restart a server that hangs or has crashed;
- load the next map on an empty server.

It never shows addresses or bans. To turn it on:

```toml
[public]
bind = "0.0.0.0:8080"
address = "hd2.example.org"   # the host players connect to
title = "Our HD2 servers"
```

Then run `hd2sm setup --apply` again for the firewall rule. Each server's Public tab decides whether it
is listed and which buttons it offers, with their conditions and cooldowns. Visitors are limited per
address (`requests_per_minute`, `downloads_per_hour`; an IPv6 address counts by its /64).

The public site is plain HTTP by default. For HTTPS, put a reverse proxy in front (and list it in
`[public] trusted_proxies`), or use `tls = "files"`.

**Your own look.** The installation's Settings page has a "public site's look" section:
- a logo, shown in the header and as the browser tab's icon;
- a tagline next to the title, and a footer line in place of "Run with hd2sm." (the note that player
  addresses are never shown stays);
- up to four footer links (https only), for example to your website or Discord;
- colours for the accent, page background, panels, text and secondary text, as `#rrggbb`. Colours left
  empty keep hd2sm's, which follow each visitor's light or dark mode; colours you set apply in both.
  Text that would be hard to read on its background is refused.

Each server's Public page tab adds a banner at the top of its page and its own accent colour. Images are
PNG, JPEG or WebP, at most 512 KB and 4096 pixels a side; SVG is refused because it can carry scripts.
They are kept in `dataranding` and are not in backups, so keep your own copies. There is no free-form
CSS or HTML: the colour settings cannot hide or restyle the notices visitors rely on.

## 8. Start with Windows: autostart and auto-logon

The servers need a desktop session, so hd2sm starts when its account signs in, not as a service.

**1. The task.** Signed in as hd2sm's account, in hd2sm's folder:

```bash
hd2sm autostart install
```

This makes a Scheduled Task named `hd2sm`. When the account signs in, it runs `hd2smw.exe --config
"…\hd2sm.toml" run`:
- no console window;
- normal priority;
- no time limit;
- started again after an error: 10 s, doubling to 5 min.

No password is stored. Other commands:
- `hd2sm autostart status`: the task, its last result, and whether hd2sm answers;
- `hd2sm autostart start`: starts it now;
- `hd2sm autostart remove`: removes it;
- `hd2sm stop`: stops hd2sm; the task ends until the next sign-in or `autostart start`.

`hd2sm autostart install --dry-run` shows the task and has Windows check it without making it.

**2. Sign in by itself.** Let the account sign in when the computer starts. Sysinternals Autologon (from
Microsoft) keeps the password encrypted; the registry way (`AutoAdminLogon` under `Winlogon`) keeps it in
plain text and is not recommended. hd2sm never stores this password.

**3. Lock the screen** after signing in (Win+L), or let the screen lock by itself: the session, hd2sm and
the servers keep running. Do not sign out: that ends them. If you use Remote Desktop into that account,
disconnect instead of signing out.

### Linux and FreeBSD: a system service

On Linux and FreeBSD hd2sm runs the port's dedicated server, which uses stdin and stdout for its console,
so no desktop session is needed: hd2sm runs as a system service, from boot, as an account of its own.
`hd2sm setup` says what that needs and where each part stands; `hd2sm setup --apply`, as root, makes
it.

Each release has an archive for each: `hd2sm-<version>-linux-x64.tar.gz` (built on Ubuntu 24.04, so glibc
2.39 or later), `-linux-arm64.tar.gz` and `-freebsd-x64.tar.gz` (FreeBSD 14 or later). They hold `hd2sm`
and the same files as the zip, without `hd2smw.exe`. Check and unpack one with, for example:

```bash
sha256sum -c hd2sm-0.3.0-linux-x64.tar.gz.sha256
tar -xzf hd2sm-0.3.0-linux-x64.tar.gz
```

Unpack it where every account may enter, such as `/usr/local/hd2sm`: not in `/root` or a private home
folder, which hd2sm's account cannot reach, so the service could not start. Then, from there:

```bash
hd2sm setup
```

It writes the service file into the data folder's `setup` folder and prints the steps, to run as root,
then where each stands (`ok`, `change`, `skipped`). If hd2sm's account could not reach hd2sm, its config
file or its folders, it says so first, and `--apply` changes nothing until the installation is moved.

```bash
sudo ./hd2sm setup --apply
```

makes each change, then looks at each step again:
- the account (`useradd --system` on Linux, `pw useradd` on FreeBSD), with no shell;
- the GameSpy names in `/etc/hosts`, keeping the old file in the data folder's `setup` folder;
- on Linux with ufw on, `ufw allow` for each server's ports and the sites' that ufw does not let in yet
  (none with `[setup] firewall = false`).
  pf's rules on FreeBSD, and firewalld or your own nftables rules, are left to you: setup prints the
  rules to add;
- the folders, made, closed to others and given to the account (base install and mod files linked into
  instances stay their owner's);
- the service file installed, enabled and started, or restarted when it changed (the game servers keep
  running).

Running it again changes nothing that is already done. The steps it makes:

1. **An account** for hd2sm, not root: `hd2sm` unless `[setup] account` names another.
2. **Its folders** (data, instances, mods), owned by that account and closed to others (mode 700). The
   servers write their join passwords there.
3. **The service file**, installed and enabled:
   - Linux: a systemd unit, `/etc/systemd/system/hd2sm.service`, then `systemctl daemon-reload` and
     `systemctl enable --now hd2sm`.
   - FreeBSD: an rc.d script, `/usr/local/etc/rc.d/hd2sm`, then `sysrc hd2sm_enable=YES` and
     `service hd2sm start`. `hd2sm_user` and `hd2sm_config` in `/etc/rc.conf` change the account and
     the config file.
4. **The firewall**: each server's four UDP ports and the sites' TCP ports when they listen beyond this
   computer, with an example for ufw or pf.
5. **The GameSpy names** for `/etc/hosts`, when `[setup] gamespy_host` is set.
6. **hd2sm's other commands** (`server`, `user`, `base`, `backup` and the rest) run as hd2sm's account,
   so what they write stays its own: `runuser -u hd2sm -- <command>` on Linux, `su -m hd2sm -c
   '<command>'` on FreeBSD. As root they are refused once the data folder is the account's, with the
   command to type instead; `setup`, `doctor` and `stop` run as root too.

How the service behaves:
- it runs `hd2sm --config <file> run` with the paths of the hd2sm that wrote it, so run `hd2sm setup`
  from the installed copy. Paths with spaces are refused;
- it is started again 10 s after a failure (systemd's `Restart=on-failure`, FreeBSD's `daemon -r`);
- what hd2sm prints, such as why it could not start, goes to the journal on Linux (`journalctl -u hd2sm`)
  and to syslog on FreeBSD (`/var/log/messages`, tagged `hd2sm`); its own log is the daily files in the
  data folder's `logs`;
- stopping it stops hd2sm only: the game servers keep running, and the next start takes them over
  (systemd's `KillMode=process`);
- files are made private to the account (umask 077).

`hd2sm doctor` checks that the service file is installed, runs this hd2sm and is enabled, and that
hd2sm's account exists, can run hd2sm, read its config file and write in its folders and what is in them
(a file root made there, such as a database from a command run as root, shuts the service out). It also
checks the data folder, the key for stored passwords, the admin site's certificate and the GameSpy names
in `/etc/hosts`, and:
- **the firewall**: ufw on Linux, pf on FreeBSD, for each server's UDP ports and the sites' TCP ports
  (reading their rules needs root); firewalld and ipfw are named but not read;
- **the base installs**: that hd2sm's account can read them (instances are built from them as that
  account), and whether instances get hard links to their files or copies (below);
- **each server**: its instance, game folder, `OpenHD2DS`, map list, profile and ports.

**Links or copies.** An instance links only a base file that nobody may write: a link to a writable
file would let a server change the base install, and every other instance, through it. Writable files
are copied instead, which works but takes the space of a whole copy. A read-only file gets a hard link,
or a symbolic link to it where a hard link cannot be made: on another volume (another ZFS dataset, say),
or on Linux, where `fs.protected_hardlinks` (on in most systems) lets an account hard-link only files it
owns. The server's executable and the libraries beside it are always files of their own: the server
works in the folder its executable is really in, and the libraries read settings beside themselves.

So keep a base install owned by root and read-only:

```bash
chown -R root:wheel <folder>      # root:root on Linux
chmod -R a-w,a+rX <folder>
```

Then no server can make its files writable again, and every file but the server and its libraries is
linked. Rebuild the servers' instances afterwards (`hd2sm instance build <server>`). Doctor says what a
base install's instances get. Symbolic links lead to the base install's folder: moving it breaks them
(doctor says so; `hd2sm base remove` is refused while instances use it anyway).

From the command line it only reads the database (it never makes, updates or writes it, so it is safe to
run as root); the admin site's Doctor page has the same checks. `hd2sm autostart` is for Windows only.

**The game servers.** Only OpenHD2's server runs here, and only for Sabre Squadron (`--exe sabre`, the
default):
- **A base install** is a game folder with OpenHD2's server package copied in: `OpenHD2DS`,
  `libls3drf.so` and `librw_data.so`, beside the game's `.dta` archives (real files, not symbolic links),
  `Maps`, `Missions` and `mpmaplist.txt`. `hd2sm base add` knows it by `OpenHD2DS`, and passes over
  the Windows servers (`HD2DS_SabreSquadron.exe`, `HD2DS.exe`), which do not run here; instances are
  built from it with links (above). The server was called `HD2DS_Port` before: copy the new package into
  such a base install, then `hd2sm base rescan <name>` and `hd2sm instance build <server>` for each of its
  servers.
- **Started** in its game folder with hd2sm's start script, plus `-rpc 127.0.0.1:<game port>
  -rpctokenfile hd2sm_rpc_token.txt`: hd2sm manages it over the port's management protocol, on TCP
  `<game port>` and on this computer only (status, players, chat, kicks, next map, settings, quit). A new
  token is made for every start, in a file only hd2sm's account can read.
- **Its console** output goes to `hd2sm_console.log` in its game folder, made anew at each start. Lines
  typed in the admin site's console go over the management connection (`console.exec`); its standard
  input is the named pipe `hd2sm_console.fifo` in the same folder, which hd2sm uses when the management
  connection cannot be reached.
- **Stopping hd2sm** (`hd2sm stop`, the service's stop, Ctrl+C or SIGTERM) leaves the servers running.
  The next start takes them over (by process id, start time and executable) and reaches them with the
  token and the named pipe left in their folders.
- **Not here:** lifting the co-op limit and skipping the CD-key check (changes to the official Windows
  server's code; OpenHD2's server checks no CD keys), and the hung-window check. Players' addresses come
  from the server when it reports them.

**Stored passwords** (the servers' join and admin passwords, two-step keys, the certificate's key) are
sealed with a key in the data folder, `hd2sm.key`, made at the first start and readable by hd2sm's account
alone; hd2sm refuses a key file other accounts can read. Backups do not hold it: keep a copy somewhere
safe. A database without its key keeps everything but those secrets.

## 9. Backups and restore

`hd2sm run` backs up every day at `[backup] daily_at` (04:30) and keeps the newest `keep` (14). It also
makes a backup before a database update (a new version) and before a restore. Backups are zips in
`data\backups`. They hold:
- the database: servers, profiles, users, bans, history;
- `hd2sm.toml`;
- the exe profiles file.

They do not hold game folders or mod files: back up the mod library yourself if you cannot download the
mods again.

```bash
hd2sm backup
hd2sm backup list
```

To restore, stop hd2sm first (`hd2sm stop`), then:

```bash
hd2sm restore data\backups\daily-20261112-043000.zip
```

`--with-config` also puts back `hd2sm.toml` and the exe profiles.

**Restoring on another computer.** Stored secrets (game passwords, two-step keys, the certificate's key)
are sealed with Windows DPAPI for this computer. They cannot be opened elsewhere. On a new computer, set
the game passwords again, and users set up two-step sign-in again. On Linux and FreeBSD they are sealed
with the data folder's `hd2sm.key` instead: copy that file along (mode 600, owned by hd2sm's account) and
they open on the new computer too.

**Keep backups private:** they hold the password hashes and sealed secrets. Only restore backups you made
yourself.

## 10. Upgrades

1. Read the release notes.
2. `hd2sm stop`. The game servers keep running.
3. Replace `hd2sm.exe` and `hd2smw.exe` with the new ones (keep `hd2sm.toml` and `data`).
4. Start hd2sm again: `hd2sm autostart start`, or `hd2sm run` in a terminal.

At start the database is updated if needed (backed up first), and the running servers are taken over
without restarting them. Run `hd2sm doctor` afterwards.

## 11. Privacy and retention

**What hd2sm keeps about players:**
- each visit: name, address, slot, times;
- the event log: joins, kicks, chat sent by admins;
- bans.

Only users with the "view players' addresses" permission see addresses. The public site shows no
addresses and no bans. Visitors' self-service actions are stored with a hash of their address whose key
changes every day and is never written to disk.

**How long:** the installation's Settings page sets it per kind. The defaults:

| Kind | Kept |
|---|---|
| Visits | 90 days |
| Addresses in visits and events | as long as those |
| Events | 180 days |
| Public actions | 30 days |
| Audit log | 365 days |
| Metrics | 7 days per minute, 90 days per quarter-hour |

`hd2sm run` deletes what is older every hour.

**Forget a player** (Settings page) deletes everything recorded under a name or an address on every
server, for example on a deletion request. Bans are separate: revoke them on the Bans page.

## 12. Monitoring with Prometheus

The control API serves `http://127.0.0.1:8730/metrics` in Prometheus' text format. It covers each
server's state, players, query time, CPU, memory, restarts and crashes, public actions, bans, and the
host. There are no player names or addresses. It answers on this computer only, so run Prometheus (or an
agent that forwards to it) here:

```yaml
scrape_configs:
  - job_name: hd2sm
    scrape_interval: 15s
    static_configs:
      - targets: ["127.0.0.1:8730"]   # [api] bind in hd2sm.toml
```

The list of metrics is at the top of `crates/hd2sm-web/src/prometheus.rs` in the source.

## 13. Moving from ServerManager or spectre

hd2sm can read the old tools' settings: servers, game settings, announcements, bans, whitelists and
users. Users are created without passwords, and each gets a one-time link. Look first, then import:

```bash
hd2sm import servermanager "C:\ServerManager\config.txt" --dry-run
hd2sm import servermanager "C:\ServerManager\config.txt"
```

(`hd2sm import spectre hd2_server_config.json` for spectre.) Imported servers run from the old game
folder until you build them an instance: register that folder as a base install, then on the server's
Instance tab choose the base and build.

## 14. Troubleshooting

Start with `hd2sm doctor`: it checks everything hd2sm needs and says what to do.

- **Logs** are in `data\logs` (one file a day, 30 kept).
- **Events:** each server's Events tab, or `hd2sm events alpha`.

| Problem | What to do |
|---|---|
| A server stops within seconds | `doctor`: DirectPlay, the CD key, and the Windows session. Session 0 means hd2sm was started as a service or by a task with no one signed in. |
| Players cannot join | The firewall rules (`hd2sm setup`), the router's port forwarding for the server's four UDP ports, and that nothing else uses them (`doctor`, Ports). |
| Not listed on the master server | `[setup] gamespy_host`, then `hd2sm setup --apply`. The profile's domain must be internet. |
| "Too many failed attempts" on sign-in | Wait for the time shown (up to an hour after many failures). Behind a proxy, check `trusted_proxies`. |
| A command uses another data folder | It found another `hd2sm.toml`: run it from hd2sm's folder or give `--config`. |
| The task runs but the site does not answer | `hd2sm autostart status`, then the log. Run `hd2sm run` in a terminal to see errors at start. |
| Certificate warning in the browser | Expected with the self-signed certificate; compare the fingerprint (section 4). |

## 15. Security notes

The full review, with what was fixed and what stays open, is `docs/08-security-review.md` in the source.
In short:

- **Run hd2sm under its own account that is not an administrator**, and use `hd2sm setup` for its
  folders. The game servers run as that same account. The 2004 server program faces the internet and
  cannot be fixed. If someone took it over, they would have hd2sm's rights: its database, its secrets and
  its folders.
- **Use the computer for the game servers only.** Every account signed in on it can use hd2sm's control
  API on 127.0.0.1, which has no accounts of its own.
- **Keep the admin site private.** Use loopback, a VPN, or `allow_ips`. Two outside tests on 2026-12-23
  (a ZAP scan and a short automated pentest by Abacus.AI, of version 0.4.0) found only low-risk problems,
  fixed in later versions or covered in section 5. They did not test what a user with few rights can
  reach, or two-step sign-in, so they do not replace a full outside review.
- **Unknown server builds still run.** Add their exe profile (`[paths] exe_profiles`) so hd2sm can read
  players' addresses for bans.

## 16. What has been tried on a real server

**Not tried on a real server yet:** a server's own map list (section 6). The checks follow the game's own
reading code, and 28 of 29 real lists at hand pass them (the other is only part of a list).

**Tried** on the development computer, with the 2004 Sabre Squadron server and a real game client:
- running, watching and restarting servers: crashes, hangs, the crash-loop limit;
- start scripts and passwords, the console, chat and announcements, kicks and bans by address;
- instances from a base install, with and without mods, two servers side by side;
- the public site's restart and next-map buttons;
- the welcome message and restart when empty, run by the release program.

**Tried from the release zip in a fresh folder, with a stand-in server** (a test program that behaves like
the server's console):
- upgrades with the servers taken over, and the backup before a database update;
- servers created on the admin site from a base install and deleted;
- restart all, maintenance windows, daily backups and restore, the Prometheus endpoint;
- `hd2sm setup --apply`, which made the firewall rules and folder permissions on the development
  computer;
- the autostart task: made, started, stopped and removed.

**Tried on Windows Server 2022** by the owner: with DirectPlay removed in Server Manager, `hd2sm setup`
reported it off; `hd2sm setup --apply` turned it on, and a server then started (without DirectPlay it
crashes). `hd2sm setup --apply` also wrote the GameSpy hosts entries there. Both sites were reached from the
internet through Caddy, in the outside security tests (section 15).

**Not tried yet:**
- the autostart task at a real sign-in, and an auto-logon session that stays locked;
- a release built by the release workflow;
- a real Prometheus.
