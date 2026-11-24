//! `hd2sm setup` (`docs/02-plan.md` §14, step 6h): the changes to the host that the game servers need,
//! worked out from what the host has now. `hd2sm setup` lists them; `hd2sm setup --apply`, run by an
//! administrator, makes them and checks each one again. This module is the portable part: the host is
//! reached through [`SetupHost`] (on Windows `hd2sm_win::setup::WinSetupHost`), so the list, the
//! hosts-file editing, the firewall rules and the folder permissions are tested anywhere.
//!
//! | Step | Already done when | The change |
//! |---|---|---|
//! | DirectPlay | Windows reports the feature on (`Win32_OptionalFeature`) | the DirectPlay Windows feature (DISM) |
//! | DirectPlay IPv4 setting, per server exe | `HKLM\`[`DIRECTPLAY_KEY`]`\<exe name>` is the DWORD 2 | that value |
//! | GameSpy names | the `hosts` file gives each of [`GAMESPY_NAMES`] `[setup] gamespy_host` first | a marked block of entries at the end; other entries for those names are taken out (commented out, or the name removed from a shared line); a copy of the old file is kept. Without `gamespy_host` nothing is done: the address is never guessed. |
//! | Firewall rule per server, and per listener open to other machines | an enabled inbound allow rule with that id, for exactly that program, protocol and ports, every network profile and address | the rule made (or remade) in group [`FIREWALL_GROUP`]; rules of that group nothing needs are removed |
//! | Folder permissions: the data folder, and the instances and mod folders when outside it | the folder's DACL is protected and allows only SYSTEM, Administrators and the account hd2sm runs as | that DACL on the folder; every folder and every single-link file below it gets the same entries as inherited ones. Files with more than one link (base install and mod files in instances) keep theirs: a file's permissions are shared by all its links. |
//!
//! The servers write their settings, join password included, to `XDServer_<port>.txt` in their game
//! folder; the folder permissions keep other accounts from reading it.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

pub use crate::doctor::GAMESPY_NAMES;
use crate::doctor::gamespy_mappings;

/// Where DirectPlay looks for its per-program address family, under `HKEY_LOCAL_MACHINE` in the 32-bit
/// registry view (the servers are 32-bit). Read and written through that view, so the same path is right
/// on 64-bit Windows, 32-bit Windows and in a 32-bit WINE prefix, which has no `WOW6432Node`.
pub const DIRECTPLAY_KEY: &str = r"SOFTWARE\Microsoft\DirectPlay8\IPAddressFamilySettings";

/// [`DIRECTPLAY_KEY`] as `regedit` shows it on 64-bit Windows, for people setting it by hand.
pub const DIRECTPLAY_KEY_SHOWN: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\DirectPlay8\IPAddressFamilySettings";

/// The [`DIRECTPLAY_KEY`] value the servers need: IPv4 only. Without it hosting can fail on machines with
/// IPv6.
pub const DIRECTPLAY_IPV4: u32 = 2;

/// The firewall group (`EmbedCtxt`) of hd2sm's rules.
pub const FIREWALL_GROUP: &str = "hd2sm";

/// Where Windows keeps the local firewall rules, one `REG_SZ` per rule named by its id. Readable without
/// elevation.
pub const FIREWALL_RULES_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

/// The lines around hd2sm's block in the `hosts` file.
pub const HOSTS_BEGIN: &str = "# hd2sm: GameSpy names (begin)";
pub const HOSTS_END: &str = "# hd2sm: GameSpy names (end)";
/// Put in front of an entry hd2sm commented out.
pub const HOSTS_TAKEN_OUT: &str = "# hd2sm took out: ";

/// The [`DIRECTPLAY_KEY`] value name for a server exe: its file name without `.exe`.
pub fn directplay_value(exe_file: &str) -> &str {
    match exe_file.len().checked_sub(4) {
        Some(stem)
            if exe_file.is_char_boundary(stem) && exe_file[stem..].eq_ignore_ascii_case(".exe") =>
        {
            &exe_file[..stem]
        }
        _ => exe_file,
    }
}

// ---------------------------------------------------------------------------------------------------
// Firewall rules

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    /// The IANA number Windows stores.
    pub fn number(self) -> u8 {
        match self {
            Self::Tcp => 6,
            Self::Udp => 17,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

/// A firewall rule hd2sm wants: inbound, allow, for one program, every network profile and address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRule {
    /// The rule's id (`New-NetFirewallRule -Name`), also the registry value it is stored under.
    pub name: String,
    pub display_name: String,
    pub protocol: Protocol,
    /// First and last port.
    pub ports: (u16, u16),
    pub program: PathBuf,
}

impl FirewallRule {
    /// A game server's ports, the game port to the query port (game port + 3), UDP. `slug` is the server's
    /// URL name.
    pub fn server(slug: &str, game_port: u16, program: PathBuf) -> Self {
        Self::server_ports(slug, (game_port, game_port.saturating_add(3)), program)
    }

    /// A LAN server's ports: it hosts on [`crate::host::LAN_PORT`] and the next one, whatever its port.
    pub fn lan_server(slug: &str, program: PathBuf) -> Self {
        let lan = crate::host::LAN_PORT;
        Self::server_ports(slug, (lan, lan + 1), program)
    }

    fn server_ports(slug: &str, (first, last): (u16, u16), program: PathBuf) -> Self {
        Self {
            name: format!("hd2sm-server-{slug}"),
            display_name: format!("hd2sm server {slug} (UDP {first}-{last})"),
            protocol: Protocol::Udp,
            ports: (first, last),
            program,
        }
    }

    /// One of hd2sm's own listeners (`admin`, `public`), TCP.
    pub fn listener(which: &str, port: u16, program: PathBuf) -> Self {
        Self {
            name: format!("hd2sm-{which}"),
            display_name: format!("hd2sm {which} site (TCP {port})"),
            protocol: Protocol::Tcp,
            ports: (port, port),
            program,
        }
    }

    /// `11001-11004`, or one port.
    pub fn ports_text(&self) -> String {
        match self.ports {
            (first, last) if first == last => first.to_string(),
            (first, last) => format!("{first}-{last}"),
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "inbound {} {} for {}",
            self.protocol.name(),
            self.ports_text(),
            self.program.display()
        )
    }
}

/// A firewall rule as Windows stores it (`v2.30|Action=Allow|Active=TRUE|Dir=In|Protocol=17|LPort=…|`,
/// the grammar of MS-GPFAS 2.2.2.10), with its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRule {
    pub name: String,
    fields: Vec<(String, String)>,
}

impl StoredRule {
    pub fn parse(name: &str, text: &str) -> Self {
        let fields = text
            .split('|')
            .filter_map(|field| field.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Self {
            name: name.to_owned(),
            fields,
        }
    }

    /// The first value of a field.
    pub fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn values<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.fields
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The rule's group.
    pub fn group(&self) -> Option<&str> {
        self.field("EmbedCtxt")
    }

    /// Its local ports; `None` when one is not a number or range (a keyword such as `RPC`). Windows keeps
    /// single ports as `LPort=` and ranges as `LPort2_10=` (seen in the 6l acceptance).
    fn local_ports(&self) -> Option<BTreeSet<u16>> {
        let mut ports = BTreeSet::new();
        for value in self.values("LPort").chain(self.values("LPort2_10")) {
            let (first, last): (u16, u16) = match value.split_once('-') {
                Some((first, last)) => (first.trim().parse().ok()?, last.trim().parse().ok()?),
                None => {
                    let port = value.trim().parse().ok()?;
                    (port, port)
                }
            };
            if first > last {
                return None;
            }
            ports.extend(first..=last);
        }
        Some(ports)
    }

    /// How the rule differs from `wanted`; empty when it lets in exactly that traffic.
    pub fn differences(&self, wanted: &FirewallRule) -> Vec<String> {
        let mut differences = Vec::new();
        if !self
            .field("Active")
            .is_some_and(|v| v.eq_ignore_ascii_case("TRUE"))
        {
            differences.push("turned off".to_owned());
        }
        if self.field("Action") != Some("Allow") {
            differences.push("does not allow".to_owned());
        }
        if self.field("Dir") != Some("In") {
            differences.push("not inbound".to_owned());
        }
        if self.field("Protocol") != Some(wanted.protocol.number().to_string().as_str()) {
            differences.push(format!("not {}", wanted.protocol.name()));
        }
        let ports: BTreeSet<u16> = (wanted.ports.0..=wanted.ports.1).collect();
        if self.local_ports().as_ref() != Some(&ports) {
            differences.push(format!("other ports than {}", wanted.ports_text()));
        }
        if !self
            .field("App")
            .is_some_and(|app| same_program(app, &wanted.program))
        {
            differences.push(format!("not for {}", wanted.program.display()));
        }
        let profiles: Vec<&str> = self.values("Profile").collect();
        if !profiles.is_empty()
            && !["Domain", "Private", "Public"]
                .iter()
                .all(|p| profiles.iter().any(|q| q.eq_ignore_ascii_case(p)))
        {
            differences.push("only on some network profiles".to_owned());
        }
        if self
            .fields
            .iter()
            .any(|(key, _)| key.starts_with("RA") || key.starts_with("LA"))
        {
            differences.push("only for some addresses".to_owned());
        }
        if self.fields.iter().any(|(key, _)| key.starts_with("RPort")) {
            differences.push("only from some remote ports".to_owned());
        }
        differences
    }
}

/// Program paths compare without regard to case, separator style or the `\\?\` prefix.
fn same_program(stored: &str, wanted: &Path) -> bool {
    let normal = |text: &str| {
        let text = text.replace('/', "\\").to_lowercase();
        text.strip_prefix(r"\\?\")
            .map(str::to_owned)
            .unwrap_or(text)
    };
    normal(stored) == normal(&wanted.to_string_lossy())
}

/// The firewall part of the plan: each wanted rule, then the group's rules nothing needs.
pub fn firewall_steps(wanted: &[FirewallRule], stored: &[StoredRule]) -> Vec<Step> {
    let mut steps = Vec::new();
    for rule in wanted {
        let key = format!("firewall:{}", rule.name);
        let title = format!("Firewall rule {}", rule.name);
        let found = stored
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&rule.name));
        let state = match found {
            None => State::Needed {
                what: format!("add it: {}", rule.summary()),
                change: Change::AddRule(rule.clone()),
            },
            Some(found) => {
                let differences = found.differences(rule);
                if differences.is_empty() {
                    State::Done(rule.summary())
                } else {
                    State::Needed {
                        what: format!("remake it ({}): {}", differences.join(", "), rule.summary()),
                        change: Change::ReplaceRule(rule.clone()),
                    }
                }
            }
        };
        steps.push(Step { key, title, state });
    }
    for rule in stored {
        let ours = rule
            .group()
            .is_some_and(|g| g.eq_ignore_ascii_case(FIREWALL_GROUP));
        if ours
            && !wanted
                .iter()
                .any(|w| w.name.eq_ignore_ascii_case(&rule.name))
        {
            steps.push(Step {
                key: format!("firewall:{}", rule.name),
                title: format!("Firewall rule {}", rule.name),
                state: State::Needed {
                    what: "remove it: no server or listener needs it now".to_owned(),
                    change: Change::RemoveRule(rule.name.clone()),
                },
            });
        }
    }
    steps
}

// ---------------------------------------------------------------------------------------------------
// The hosts file

/// The bytes as text, one character per byte, so lines hd2sm does not touch are written back unchanged
/// whatever their encoding.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn from_latin1(text: &str) -> Vec<u8> {
    // Every character came from a byte, or from hd2sm's ASCII.
    text.chars()
        .map(|c| u8::try_from(c).unwrap_or(b'?'))
        .collect()
}

fn is_gamespy(name: &str) -> bool {
    GAMESPY_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// A line without GameSpy names: the same line when it has none, commented out when it has nothing else.
fn without_gamespy(line: &str) -> String {
    let (content, comment) = match line.find('#') {
        Some(at) => (&line[..at], &line[at..]),
        None => (line, ""),
    };
    let mut fields = content.split_whitespace();
    let Some(address) = fields.next() else {
        return line.to_owned();
    };
    let names: Vec<&str> = fields.collect();
    let kept: Vec<&str> = names.iter().copied().filter(|n| !is_gamespy(n)).collect();
    if kept.len() == names.len() {
        line.to_owned()
    } else if kept.is_empty() {
        format!("{HOSTS_TAKEN_OUT}{line}")
    } else {
        let mut line = format!("{address} {}", kept.join(" "));
        if !comment.is_empty() {
            line.push(' ');
            line.push_str(comment);
        }
        line
    }
}

/// A changed `hosts` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostsEdit {
    pub bytes: Vec<u8>,
    /// Other entries changed: commented out, or with the GameSpy names taken off.
    pub taken_out: usize,
}

/// The `hosts` file with every GameSpy name mapped to `address`, or `None` when it maps them all there
/// first already. hd2sm's block (between [`HOSTS_BEGIN`] and [`HOSTS_END`]) is replaced and put at the
/// end; other entries for those names are taken out; every other line stays as it was, byte for byte.
pub fn hosts_with_gamespy(bytes: &[u8], address: Ipv4Addr) -> Option<HostsEdit> {
    let text = latin1(bytes);
    let mapped = gamespy_mappings(&text);
    if mapped.len() == GAMESPY_NAMES.len()
        && mapped
            .iter()
            .all(|(_, a)| a.parse::<Ipv4Addr>().ok() == Some(address))
    {
        return None;
    }
    let newline = if text.contains("\r\n") || !text.contains('\n') {
        "\r\n"
    } else {
        "\n"
    };
    let lines: Vec<&str> = text.lines().collect();
    // The block: the first end line and the last begin line before it.
    let end = lines.iter().position(|l| l.trim() == HOSTS_END);
    let block = end.and_then(|end| {
        lines[..end]
            .iter()
            .rposition(|l| l.trim() == HOSTS_BEGIN)
            .map(|begin| begin..=end)
    });
    let mut out: Vec<String> = Vec::new();
    let mut taken_out = 0;
    for (index, line) in lines.iter().enumerate() {
        if block.as_ref().is_some_and(|block| block.contains(&index)) {
            continue;
        }
        let new = without_gamespy(line);
        if new != *line {
            taken_out += 1;
        }
        out.push(new);
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(HOSTS_BEGIN.to_owned());
    out.push(format!("{address} {}", GAMESPY_NAMES.join(" ")));
    out.push(HOSTS_END.to_owned());
    let mut text = out.join(newline);
    text.push_str(newline);
    Some(HostsEdit {
        bytes: from_latin1(&text),
        taken_out,
    })
}

// ---------------------------------------------------------------------------------------------------
// Folder permissions

/// The DACL hd2sm puts on its folders, in SDDL: protected (nothing inherited from above), full control for
/// SYSTEM, the Administrators group and the account hd2sm runs as, inherited by everything inside.
pub fn folder_dacl(account_sid: &str) -> String {
    format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{account_sid})")
}

/// The same entries as a folder inside gets them by inheritance.
pub fn inherited_folder_dacl(account_sid: &str) -> String {
    format!("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{account_sid})")
}

/// The same entries as a file inside gets them by inheritance.
pub fn inherited_file_dacl(account_sid: &str) -> String {
    format!("D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;{account_sid})")
}

/// The flags and entries of a DACL in SDDL (`D:PAI(…)(…)`).
fn split_dacl(sddl: &str) -> Option<(&str, Vec<&str>)> {
    let rest = sddl.trim().strip_prefix("D:")?;
    let open = rest.find('(').unwrap_or(rest.len());
    let aces = rest[open..]
        .split(')')
        .map(|ace| ace.trim_start_matches('('))
        .filter(|ace| !ace.is_empty())
        .collect();
    Some((&rest[..open], aces))
}

/// Whether `found` is `wanted`: both protected, the same entries in any order. Both should come from
/// Windows' own SDDL writer ([`SetupHost::canonical_dacl`]), which names well-known accounts its way.
pub fn same_protected_dacl(found: &str, wanted: &str) -> bool {
    match (split_dacl(found), split_dacl(wanted)) {
        (Some((found_flags, mut found)), Some((wanted_flags, mut wanted))) => {
            found.sort_unstable();
            wanted.sort_unstable();
            found_flags.contains('P') && wanted_flags.contains('P') && found == wanted
        }
        _ => false,
    }
}

/// A local or domain account's SID (not a group or a built-in principal).
fn is_account_sid(sid: &str) -> bool {
    sid.starts_with("S-1-5-21-")
}

// ---------------------------------------------------------------------------------------------------
// The host

/// A Windows account: `DOMAIN\name` and its SID (`S-1-5-21-…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub sid: String,
}

/// A file's or folder's owner (as a SID) and DACL (as SDDL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Security {
    pub owner: Option<String>,
    pub dacl: String,
}

/// What `setup` needs from the host: looks, then changes. Errors are messages for the operator.
pub trait SetupHost {
    /// Whether the 32-bit DirectPlay library is there; `None` off Windows.
    fn directplay_installed(&self) -> Option<bool>;
    /// A `REG_DWORD` under `HKEY_LOCAL_MACHINE`: `Ok(None)` when it is missing.
    fn dword(&self, key: &str, value: &str) -> Result<Option<u32>, String>;
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>>;
    fn is_dir(&self, path: &Path) -> bool;
    /// The local firewall rules.
    fn firewall_rules(&self) -> Result<Vec<StoredRule>, String>;
    /// The named account, or the one running this.
    fn account(&self, name: Option<&str>) -> Result<Account, String>;
    /// The `DOMAIN\name` of a SID.
    fn account_name(&self, sid: &str) -> Option<String>;
    fn security(&self, path: &Path) -> Result<Security, String>;
    /// A DACL as Windows writes it back.
    fn canonical_dacl(&self, sddl: &str) -> Result<String, String>;
    /// Under WINE, the Linux path of a Windows one (`/srv/hd2sm/data` for `Z:\srv\hd2sm\data`), for
    /// instructions to run outside WINE.
    fn unix_path(&self, _path: &Path) -> Option<String> {
        None
    }

    /// Turns on the DirectPlay feature; what it said (a restart may be needed).
    fn enable_directplay(&self) -> Result<String, String>;
    fn set_dword(&self, key: &str, value: &str, data: u32) -> Result<(), String>;
    /// Writes a file, making its folder first.
    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()>;
    fn add_firewall_rule(&self, rule: &FirewallRule) -> Result<(), String>;
    fn remove_firewall_rule(&self, name: &str) -> Result<(), String>;
    /// Puts [`folder_dacl`] on the folder and the inherited entries on everything below it but files with
    /// more than one link; what was done.
    fn restrict_folder(&self, path: &Path, account_sid: &str) -> Result<String, String>;
}

// ---------------------------------------------------------------------------------------------------
// The plan

/// What the host should have, from the settings and the servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// The server exe file names in use.
    pub exes: Vec<String>,
    pub hosts_file: Option<PathBuf>,
    /// `[setup] gamespy_host`.
    pub gamespy_host: Option<Ipv4Addr>,
    /// Where the old `hosts` file is copied before it is changed.
    pub hosts_backup: PathBuf,
    /// `None` when `[setup] firewall = false`.
    pub firewall: Option<Vec<FirewallRule>>,
    pub folders: Vec<PathBuf>,
    /// `[setup] account`; `None` for the account running this.
    pub account: Option<String>,
    /// The database: when no account is configured and it belongs to another account than the one running
    /// this, folder permissions are left alone (they would lock hd2sm out).
    pub database: PathBuf,
    /// hd2sm runs under WINE (`docs/02-plan.md`, step 7d): DirectPlay comes from winetricks, the GameSpy
    /// names go in Linux's `/etc/hosts`, and the firewall and who may read the folders are Linux's, so
    /// those steps say what to do instead of doing it.
    pub wine: bool,
}

/// One change, with what it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    EnableDirectPlay,
    SetDirectPlayValue {
        value: String,
    },
    WriteHosts {
        path: PathBuf,
        old: Vec<u8>,
        new: Vec<u8>,
    },
    AddRule(FirewallRule),
    ReplaceRule(FirewallRule),
    RemoveRule(String),
    RestrictFolder {
        path: PathBuf,
        sid: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Done(String),
    Needed {
        what: String,
        change: Change,
    },
    /// Checked and not right, but not something hd2sm can change (under WINE: Microsoft's DirectPlay,
    /// `/etc/hosts`): what to do.
    ByHand(String),
    /// Out of hd2sm's sight (under WINE: the Linux firewall, Unix permissions): what to set up there.
    Outside(String),
    Skipped(String),
    Unknown(String),
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Done(_) => "ok",
            Self::Needed { .. } => "change",
            Self::ByHand(_) => "by hand",
            Self::Outside(_) => "outside",
            Self::Skipped(_) => "skipped",
            Self::Unknown(_) => "unknown",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Done(text)
            | Self::ByHand(text)
            | Self::Outside(text)
            | Self::Skipped(text)
            | Self::Unknown(text) => text,
            Self::Needed { what, .. } => what,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Stable across plans: `directplay`, `directplay-ipv4:<exe>`, `hosts`, `firewall:<rule>`, `folder:<path>`.
    pub key: String,
    pub title: String,
    pub state: State,
}

/// Everything, in order: DirectPlay, its settings, the hosts file, the firewall, folder permissions.
pub fn plan(host: &dyn SetupHost, wanted: &Wanted) -> Vec<Step> {
    let mut steps = vec![directplay_step(host, wanted.wine)];
    for exe in &wanted.exes {
        steps.push(directplay_value_step(host, exe, wanted.wine));
    }
    steps.push(hosts_step(host, wanted));
    steps.extend(firewall_plan(host, wanted));
    steps.extend(folder_steps(host, wanted));
    steps
}

fn directplay_step(host: &dyn SetupHost, wine: bool) -> Step {
    let state = match host.directplay_installed() {
        Some(true) if wine => State::Done("Microsoft's DirectPlay is in the WINE prefix".to_owned()),
        Some(false) if wine => State::ByHand(
            "Microsoft's DirectPlay is not in the WINE prefix, and WINE's own cannot host the servers: run \
             `winetricks directplay` for this prefix"
                .to_owned(),
        ),
        Some(true) => State::Done("installed".to_owned()),
        Some(false) => State::Needed {
            what: "turn on the DirectPlay Windows feature (Legacy Components)".to_owned(),
            change: Change::EnableDirectPlay,
        },
        None => State::Unknown("only checked on Windows".to_owned()),
    };
    Step {
        key: "directplay".to_owned(),
        title: "DirectPlay".to_owned(),
        state,
    }
}

fn directplay_value_step(host: &dyn SetupHost, exe: &str, wine: bool) -> Step {
    let value = directplay_value(exe);
    // A 32-bit WINE prefix has the key itself; 64-bit Windows shows it under `WOW6432Node`.
    let shown = if wine {
        DIRECTPLAY_KEY
    } else {
        DIRECTPLAY_KEY_SHOWN
    };
    let change = Change::SetDirectPlayValue {
        value: value.to_owned(),
    };
    let state = match host.dword(DIRECTPLAY_KEY, value) {
        Ok(Some(DIRECTPLAY_IPV4)) => State::Done(format!("set ({DIRECTPLAY_IPV4})")),
        Ok(Some(other)) => State::Needed {
            what: format!("change HKLM\\{shown}\\{value} from {other} to {DIRECTPLAY_IPV4}"),
            change,
        },
        Ok(None) => State::Needed {
            what: format!("add the DWORD {value} = {DIRECTPLAY_IPV4} under HKLM\\{shown}"),
            change,
        },
        Err(error) => State::Unknown(error),
    };
    Step {
        key: format!("directplay-ipv4:{value}"),
        title: format!("DirectPlay IPv4 setting for {exe}"),
        state,
    }
}

fn hosts_step(host: &dyn SetupHost, wanted: &Wanted) -> Step {
    let state = match &wanted.hosts_file {
        None => State::Unknown("no Windows folder".to_owned()),
        Some(path) => match host.read(path) {
            Err(error) => State::Unknown(format!("{}: {error}", path.display())),
            Ok(bytes) => match wanted.gamespy_host {
                None => {
                    let now = crate::doctor::hosts_check(&latin1(&bytes), None).detail;
                    State::Skipped(format!(
                        "[setup] gamespy_host is not set, and hd2sm does not guess the master's address \
                         (now: {now})"
                    ))
                }
                Some(address) => match hosts_with_gamespy(&bytes, address) {
                    None => State::Done(format!("mapped to {address}")),
                    // WINE looks names up through Linux; only root may change its `/etc/hosts`.
                    Some(edit) if wanted.wine => State::ByHand(format!(
                        "as root, add this line to Linux's /etc/hosts{}: `{address} {}`",
                        if edit.taken_out > 0 {
                            ", and take out the other entries for these names"
                        } else {
                            ""
                        },
                        GAMESPY_NAMES.join(" ")
                    )),
                    Some(edit) => {
                        let taken = match edit.taken_out {
                            0 => String::new(),
                            1 => "; 1 other entry for them taken out".to_owned(),
                            n => format!("; {n} other entries for them taken out"),
                        };
                        State::Needed {
                            what: format!(
                                "map them to {address}{taken} (the old file is kept as {})",
                                wanted.hosts_backup.display()
                            ),
                            change: Change::WriteHosts {
                                path: path.clone(),
                                old: bytes,
                                new: edit.bytes,
                            },
                        }
                    }
                },
            },
        },
    };
    Step {
        key: "hosts".to_owned(),
        title: "GameSpy names in the hosts file".to_owned(),
        state,
    }
}

fn firewall_plan(host: &dyn SetupHost, wanted: &Wanted) -> Vec<Step> {
    let single = |state| {
        vec![Step {
            key: "firewall".to_owned(),
            title: "Firewall rules".to_owned(),
            state,
        }]
    };
    let Some(rules) = &wanted.firewall else {
        return single(State::Skipped(
            "[setup] firewall = false: the firewall is managed outside hd2sm".to_owned(),
        ));
    };
    if wanted.wine {
        return single(linux_firewall(rules));
    }
    match host.firewall_rules() {
        Ok(stored) => firewall_steps(rules, &stored),
        Err(error) => single(State::Unknown(error)),
    }
}

/// Under WINE: what the Linux firewall must let in (WINE has no firewall of its own).
fn linux_firewall(rules: &[FirewallRule]) -> State {
    if rules.is_empty() {
        return State::Done(
            "none needed: no servers, and the sites only listen on this computer".to_owned(),
        );
    }
    let ports: Vec<String> = rules
        .iter()
        .map(|r| {
            format!(
                "{} {} ({})",
                r.protocol.name(),
                r.ports_text(),
                r.display_name
            )
        })
        .collect();
    let ufw: Vec<String> = rules
        .iter()
        .map(|r| {
            format!(
                "sudo ufw allow {}/{}",
                r.ports_text().replace('-', ":"),
                r.protocol.name().to_lowercase()
            )
        })
        .collect();
    State::Outside(format!(
        "WINE has no firewall: let these in through the Linux firewall: {}; with ufw: {}",
        ports.join(", "),
        ufw.join("; ")
    ))
}

fn folder_steps(host: &dyn SetupHost, wanted: &Wanted) -> Vec<Step> {
    if wanted.wine {
        // Windows permissions mean nothing to Linux; WINE can neither check nor set the Unix ones.
        return wanted
            .folders
            .iter()
            .map(|path| {
                let shown = host
                    .unix_path(path)
                    .unwrap_or_else(|| path.display().to_string());
                Step {
                    key: format!("folder:{}", path.display()),
                    title: format!("Permissions on {}", path.display()),
                    state: State::Outside(format!(
                        "WINE cannot check who may read it: let only hd2sm's Linux user in, with \
                         `chmod -R go-rwx '{shown}'`"
                    )),
                }
            })
            .collect();
    }
    let account = host.account(wanted.account.as_deref());
    // With no account configured, the one running setup gets access; if hd2sm runs as another account,
    // that one would be locked out of its own data.
    let owner_elsewhere = match (&account, &wanted.account) {
        (Ok(account), None) => match host.security(&wanted.database) {
            Ok(Security {
                owner: Some(owner), ..
            }) if is_account_sid(&owner) && owner != account.sid => Some(owner),
            _ => None,
        },
        _ => None,
    };
    wanted
        .folders
        .iter()
        .map(|path| {
            let state = folder_state(host, path, &account, owner_elsewhere.as_deref());
            Step {
                key: format!("folder:{}", path.display()),
                title: format!("Permissions on {}", path.display()),
                state,
            }
        })
        .collect()
}

fn folder_state(
    host: &dyn SetupHost,
    path: &Path,
    account: &Result<Account, String>,
    owner_elsewhere: Option<&str>,
) -> State {
    let account = match account {
        Ok(account) => account,
        Err(error) => return State::Unknown(format!("the account: {error}")),
    };
    if !host.is_dir(path) {
        return State::Skipped("not there yet: run setup again once it is".to_owned());
    }
    let wanted = match host.canonical_dacl(&folder_dacl(&account.sid)) {
        Ok(wanted) => wanted,
        Err(error) => return State::Unknown(error),
    };
    let found = match host.security(path) {
        Ok(found) => found,
        Err(error) => return State::Unknown(error),
    };
    let only = format!("only SYSTEM, Administrators and {}", account.name);
    if same_protected_dacl(&found.dacl, &wanted) {
        return State::Done(only);
    }
    if let Some(owner) = owner_elsewhere {
        let name = host.account_name(owner).unwrap_or_else(|| owner.to_owned());
        return State::Skipped(format!(
            "the database belongs to {name}, not {}: set [setup] account to the account hd2sm runs as",
            account.name
        ));
    }
    let now = match split_dacl(&found.dacl) {
        Some((flags, _)) if !flags.contains('P') => "now it inherits from the folder above",
        _ => "now it has other entries",
    };
    State::Needed {
        what: format!(
            "allow {only} ({now}); the same for everything inside but hard-linked files, whose \
             permissions are shared with their base install or mod"
        ),
        change: Change::RestrictFolder {
            path: path.to_owned(),
            sid: account.sid.clone(),
        },
    }
}

// ---------------------------------------------------------------------------------------------------
// Applying

/// What became of one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub key: String,
    pub title: String,
    /// What making the change said, or why it failed.
    pub result: Result<String, String>,
    /// The step as checked again afterwards; `None` when it is gone (a removed rule).
    pub after: Option<State>,
}

impl Outcome {
    pub fn succeeded(&self) -> bool {
        self.result.is_ok() && matches!(self.after, None | Some(State::Done(_)))
    }
}

/// Makes each needed change in `steps`, then checks them all again.
pub fn apply(host: &dyn SetupHost, wanted: &Wanted, steps: &[Step]) -> Vec<Outcome> {
    let mut outcomes: Vec<Outcome> = steps
        .iter()
        .filter_map(|step| match &step.state {
            State::Needed { change, .. } => Some(Outcome {
                key: step.key.clone(),
                title: step.title.clone(),
                result: make(host, wanted, change),
                after: None,
            }),
            _ => None,
        })
        .collect();
    if !outcomes.is_empty() {
        let again = plan(host, wanted);
        for outcome in &mut outcomes {
            outcome.after = again
                .iter()
                .find(|step| step.key == outcome.key)
                .map(|step| step.state.clone());
        }
    }
    outcomes
}

fn make(host: &dyn SetupHost, wanted: &Wanted, change: &Change) -> Result<String, String> {
    match change {
        Change::EnableDirectPlay => host.enable_directplay(),
        Change::SetDirectPlayValue { value } => host
            .set_dword(DIRECTPLAY_KEY, value, DIRECTPLAY_IPV4)
            .map(|()| "set".to_owned()),
        Change::WriteHosts { path, old, new } => {
            let now = host
                .read(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if now != *old {
                return Err("the hosts file changed since it was read: run setup again".to_owned());
            }
            let backup = &wanted.hosts_backup;
            host.write(backup, old)
                .map_err(|e| format!("keeping the old file as {}: {e}", backup.display()))?;
            host.write(path, new)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(format!("the old file is kept as {}", backup.display()))
        }
        Change::AddRule(rule) => host.add_firewall_rule(rule).map(|()| "added".to_owned()),
        Change::ReplaceRule(rule) => {
            host.remove_firewall_rule(&rule.name)?;
            host.add_firewall_rule(rule)?;
            Ok("remade".to_owned())
        }
        Change::RemoveRule(name) => host
            .remove_firewall_rule(name)
            .map(|()| "removed".to_owned()),
        Change::RestrictFolder { path, sid } => host.restrict_folder(path, sid),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    const ACCOUNT: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";
    const MASTER: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);

    /// An in-memory host. Rules it adds are stored as Windows stores them.
    #[derive(Default)]
    struct Fake {
        directplay: Cell<Option<bool>>,
        dwords: RefCell<BTreeMap<String, u32>>,
        files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
        rules: RefCell<Vec<StoredRule>>,
        dirs: RefCell<BTreeMap<PathBuf, Security>>,
        owners: RefCell<BTreeMap<PathBuf, String>>,
        fail_firewall: Cell<bool>,
        restart_needed: Cell<bool>,
    }

    impl Fake {
        fn fresh() -> Self {
            let fake = Self::default();
            fake.directplay.set(Some(false));
            fake.files
                .borrow_mut()
                .insert(hosts(), b"127.0.0.1 localhost\r\n".to_vec());
            for dir in ["data", "instances"] {
                fake.dirs.borrow_mut().insert(
                    PathBuf::from(dir),
                    Security {
                        owner: Some(ACCOUNT.to_owned()),
                        dacl: "D:AI(A;OICIID;FA;;;BA)(A;OICIID;0x1200a9;;;BU)".to_owned(),
                    },
                );
            }
            fake.owners
                .borrow_mut()
                .insert(PathBuf::from("data/hd2sm.db"), ACCOUNT.to_owned());
            fake
        }
    }

    impl SetupHost for Fake {
        fn directplay_installed(&self) -> Option<bool> {
            self.directplay.get()
        }
        fn dword(&self, key: &str, value: &str) -> Result<Option<u32>, String> {
            assert_eq!(key, DIRECTPLAY_KEY);
            Ok(self.dwords.borrow().get(value).copied())
        }
        fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
            self.files
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.dirs.borrow().contains_key(path)
        }
        fn firewall_rules(&self) -> Result<Vec<StoredRule>, String> {
            Ok(self.rules.borrow().clone())
        }
        fn account(&self, name: Option<&str>) -> Result<Account, String> {
            match name {
                None => Ok(Account {
                    name: r"PC\runner".to_owned(),
                    sid: ACCOUNT.to_owned(),
                }),
                Some("hd2sm") => Ok(Account {
                    name: r"PC\hd2sm".to_owned(),
                    sid: OTHER.to_owned(),
                }),
                Some(other) => Err(format!("no account {other}")),
            }
        }
        fn account_name(&self, sid: &str) -> Option<String> {
            (sid == OTHER).then(|| r"PC\hd2sm".to_owned())
        }
        fn security(&self, path: &Path) -> Result<Security, String> {
            if let Some(owner) = self.owners.borrow().get(path) {
                return Ok(Security {
                    owner: Some(owner.clone()),
                    dacl: String::new(),
                });
            }
            self.dirs
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| "not found".to_owned())
        }
        fn canonical_dacl(&self, sddl: &str) -> Result<String, String> {
            Ok(sddl.to_owned())
        }
        fn enable_directplay(&self) -> Result<String, String> {
            if self.restart_needed.get() {
                return Ok("Windows needs a restart to finish".to_owned());
            }
            self.directplay.set(Some(true));
            Ok("turned on".to_owned())
        }
        fn set_dword(&self, key: &str, value: &str, data: u32) -> Result<(), String> {
            assert_eq!(key, DIRECTPLAY_KEY);
            self.dwords.borrow_mut().insert(value.to_owned(), data);
            Ok(())
        }
        fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
            self.files
                .borrow_mut()
                .insert(path.to_owned(), bytes.to_vec());
            Ok(())
        }
        fn add_firewall_rule(&self, rule: &FirewallRule) -> Result<(), String> {
            if self.fail_firewall.get() {
                return Err("access denied".to_owned());
            }
            // As Windows stores them: a range under `LPort2_10`, one port under `LPort`.
            let key = if rule.ports.0 == rule.ports.1 {
                "LPort"
            } else {
                "LPort2_10"
            };
            let text = format!(
                "v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol={}|{key}={}|App={}|Name={}|EmbedCtxt=hd2sm|",
                rule.protocol.number(),
                rule.ports_text(),
                rule.program.display(),
                rule.display_name
            );
            self.rules
                .borrow_mut()
                .push(StoredRule::parse(&rule.name, &text));
            Ok(())
        }
        fn remove_firewall_rule(&self, name: &str) -> Result<(), String> {
            if self.fail_firewall.get() {
                return Err("access denied".to_owned());
            }
            self.rules.borrow_mut().retain(|r| r.name != name);
            Ok(())
        }
        fn restrict_folder(&self, path: &Path, account_sid: &str) -> Result<String, String> {
            let mut dirs = self.dirs.borrow_mut();
            let dir = dirs.get_mut(path).ok_or("not found")?;
            dir.dacl = folder_dacl(account_sid);
            Ok("3 folders and 5 files".to_owned())
        }
    }

    fn hosts() -> PathBuf {
        PathBuf::from("etc/hosts")
    }

    fn wanted() -> Wanted {
        Wanted {
            exes: vec!["HD2DS_SabreSquadron.exe".to_owned(), "HD2DS.exe".to_owned()],
            hosts_file: Some(hosts()),
            gamespy_host: Some(MASTER),
            hosts_backup: PathBuf::from("data/setup/hosts-20261112-120000.txt"),
            firewall: Some(vec![
                FirewallRule::server(
                    "alpha",
                    11001,
                    PathBuf::from(r"D:\hd2sm\instances\alpha\game\HD2DS_SabreSquadron.exe"),
                ),
                FirewallRule::listener("admin", 8443, PathBuf::from(r"D:\hd2sm\hd2sm.exe")),
            ]),
            folders: vec![PathBuf::from("data"), PathBuf::from("instances")],
            account: None,
            database: PathBuf::from("data/hd2sm.db"),
            wine: false,
        }
    }

    fn summary(steps: &[Step]) -> Vec<(String, &'static str)> {
        steps
            .iter()
            .map(|s| (s.key.clone(), s.state.label()))
            .collect()
    }

    #[test]
    fn a_fresh_host_needs_everything_and_is_done_after_applying() {
        let host = Fake::fresh();
        let wanted = wanted();
        let steps = plan(&host, &wanted);
        let expected = [
            ("directplay", "change"),
            ("directplay-ipv4:HD2DS_SabreSquadron", "change"),
            ("directplay-ipv4:HD2DS", "change"),
            ("hosts", "change"),
            ("firewall:hd2sm-server-alpha", "change"),
            ("firewall:hd2sm-admin", "change"),
            ("folder:data", "change"),
            ("folder:instances", "change"),
        ];
        assert_eq!(
            summary(&steps),
            expected.map(|(k, l)| (k.to_owned(), l)).to_vec()
        );
        assert_eq!(
            steps[2].state.detail(),
            r"add the DWORD HD2DS = 2 under HKLM\SOFTWARE\WOW6432Node\Microsoft\DirectPlay8\IPAddressFamilySettings"
        );
        assert_eq!(
            steps[4].state.detail(),
            r"add it: inbound UDP 11001-11004 for D:\hd2sm\instances\alpha\game\HD2DS_SabreSquadron.exe"
        );
        assert!(
            steps[6]
                .state
                .detail()
                .starts_with(r"allow only SYSTEM, Administrators and PC\runner (now it inherits")
        );

        let outcomes = apply(&host, &wanted, &steps);
        assert_eq!(outcomes.len(), 8);
        for outcome in &outcomes {
            assert!(outcome.succeeded(), "{outcome:?}");
        }
        assert_eq!(
            outcomes[3].result.as_deref(),
            Ok(r"the old file is kept as data/setup/hosts-20261112-120000.txt")
        );
        assert_eq!(
            host.files.borrow()[&wanted.hosts_backup],
            b"127.0.0.1 localhost\r\n"
        );
        assert_eq!(
            String::from_utf8(host.files.borrow()[&hosts()].clone()).unwrap(),
            "127.0.0.1 localhost\r\n\r\n# hd2sm: GameSpy names (begin)\r\n\
             198.51.100.7 hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com\r\n\
             # hd2sm: GameSpy names (end)\r\n"
        );
        assert_eq!(host.dwords.borrow()["HD2DS"], 2);

        let again = plan(&host, &wanted);
        assert!(again.iter().all(|s| s.state.label() == "ok"), "{again:?}");
        assert!(apply(&host, &wanted, &again).is_empty(), "nothing to do");
        assert_eq!(again[3].state.detail(), "mapped to 198.51.100.7");
        assert_eq!(
            again[6].state.detail(),
            r"only SYSTEM, Administrators and PC\runner"
        );
    }

    #[test]
    fn failures_and_changes_that_do_not_take_are_reported() {
        let host = Fake::fresh();
        host.fail_firewall.set(true);
        host.restart_needed.set(true);
        let wanted = wanted();
        let steps = plan(&host, &wanted);
        let outcomes = apply(&host, &wanted, &steps);
        let directplay = &outcomes[0];
        assert_eq!(
            directplay.result.as_deref(),
            Ok("Windows needs a restart to finish")
        );
        assert_eq!(directplay.after.as_ref().unwrap().label(), "change");
        assert!(!directplay.succeeded());
        let firewall = outcomes
            .iter()
            .find(|o| o.key == "firewall:hd2sm-admin")
            .unwrap();
        assert_eq!(firewall.result, Err("access denied".to_owned()));
        assert!(!firewall.succeeded());
        assert!(
            outcomes
                .iter()
                .find(|o| o.key == "hosts")
                .unwrap()
                .succeeded()
        );

        // The hosts file changed between the plan and the change: left alone.
        let host = Fake::fresh();
        let steps = plan(&host, &wanted);
        host.files.borrow_mut().insert(
            hosts(),
            b"127.0.0.1 localhost\r\n::1 localhost\r\n".to_vec(),
        );
        let outcomes = apply(&host, &wanted, &steps);
        let hosts_outcome = outcomes.iter().find(|o| o.key == "hosts").unwrap();
        assert_eq!(
            hosts_outcome.result,
            Err("the hosts file changed since it was read: run setup again".to_owned())
        );
        assert!(!host.files.borrow().contains_key(&wanted.hosts_backup));
    }

    #[test]
    fn the_master_address_is_never_guessed() {
        let host = Fake::fresh();
        host.files.borrow_mut().insert(
            hosts(),
            b"203.0.113.9 hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com\n"
                .to_vec(),
        );
        let wanted = Wanted {
            gamespy_host: None,
            ..wanted()
        };
        let steps = plan(&host, &wanted);
        let step = steps.iter().find(|s| s.key == "hosts").unwrap();
        assert_eq!(
            step.state,
            State::Skipped(
                "[setup] gamespy_host is not set, and hd2sm does not guess the master's address \
                 (now: mapped to 203.0.113.9)"
                    .to_owned()
            )
        );
        let missing = Wanted {
            hosts_file: None,
            ..wanted.clone()
        };
        assert_eq!(plan(&host, &missing)[3].state.label(), "unknown");
    }

    #[test]
    fn hosts_file_editing() {
        let names = "hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com";
        // Other entries for the names are taken out; other names, comments and bytes stay.
        let before = "# Copyright (c) 1993-2009 Microsoft Corp.\n\
                      127.0.0.1 localhost\n\
                      203.0.113.9 master.gamespy.com other.example # mine \u{e9}\n\
                      203.0.113.9 hd2.master.gamespy.com HD2.Available.GameSpy.com\n\
                      \n\n";
        let before = latin1_bytes(before);
        let edit = hosts_with_gamespy(&before, MASTER).unwrap();
        assert_eq!(edit.taken_out, 2);
        let after = latin1(&edit.bytes);
        assert_eq!(
            after,
            format!(
                "# Copyright (c) 1993-2009 Microsoft Corp.\n\
                 127.0.0.1 localhost\n\
                 203.0.113.9 other.example # mine \u{e9}\n\
                 # hd2sm took out: 203.0.113.9 hd2.master.gamespy.com HD2.Available.GameSpy.com\n\
                 \n\
                 # hd2sm: GameSpy names (begin)\n\
                 198.51.100.7 {names}\n\
                 # hd2sm: GameSpy names (end)\n"
            ),
            "LF line ends stay LF"
        );
        assert_eq!(
            edit.bytes.iter().filter(|&&b| b == 0xe9).count(),
            1,
            "a byte that is not UTF-8 is written back as it was"
        );
        assert_eq!(hosts_with_gamespy(&edit.bytes, MASTER), None, "done once");

        // A new address replaces hd2sm's block; nothing else changes.
        let moved = hosts_with_gamespy(&edit.bytes, Ipv4Addr::new(192, 0, 2, 1)).unwrap();
        assert_eq!(moved.taken_out, 0);
        let moved = latin1(&moved.bytes);
        assert_eq!(moved.matches("# hd2sm: GameSpy names (begin)").count(), 1);
        assert!(moved.contains(&format!("\n192.0.2.1 {names}\n")));
        assert!(!moved.contains("198.51.100.7"));

        // A begin line without an end swallows nothing.
        let broken = format!("{HOSTS_BEGIN}\n127.0.0.1 localhost\n");
        let fixed = latin1(&hosts_with_gamespy(broken.as_bytes(), MASTER).unwrap().bytes);
        assert!(fixed.contains("127.0.0.1 localhost\n"));
        assert_eq!(fixed.matches(HOSTS_BEGIN).count(), 2);
        let again = latin1(
            &hosts_with_gamespy(fixed.as_bytes(), Ipv4Addr::new(192, 0, 2, 1))
                .unwrap()
                .bytes,
        );
        assert!(again.starts_with(&format!("{HOSTS_BEGIN}\n127.0.0.1 localhost\n")));
        assert!(again.ends_with(&format!(
            "\n{HOSTS_BEGIN}\n192.0.2.1 {names}\n{HOSTS_END}\n"
        )));

        // An empty file gets just the block, with Windows line ends.
        let empty = latin1(&hosts_with_gamespy(b"", MASTER).unwrap().bytes);
        assert_eq!(
            empty,
            format!("{HOSTS_BEGIN}\r\n198.51.100.7 {names}\r\n{HOSTS_END}\r\n")
        );

        // Mapped right but by other entries: nothing to do.
        let elsewhere = format!("198.51.100.7 {names}\r\n");
        assert_eq!(hosts_with_gamespy(elsewhere.as_bytes(), MASTER), None);
    }

    fn latin1_bytes(text: &str) -> Vec<u8> {
        from_latin1(text)
    }

    #[test]
    fn firewall_rules_and_their_differences() {
        let server = FirewallRule::server("alpha", 11001, PathBuf::from(r"C:\hd2\HD2DS.exe"));
        assert_eq!(server.name, "hd2sm-server-alpha");
        assert_eq!(server.display_name, "hd2sm server alpha (UDP 11001-11004)");
        assert_eq!(server.ports, (11001, 11004));
        let admin = FirewallRule::listener("admin", 8443, PathBuf::from(r"C:\hd2sm\hd2sm.exe"));
        assert_eq!(
            (
                admin.name.as_str(),
                admin.display_name.as_str(),
                admin.ports_text()
            ),
            (
                "hd2sm-admin",
                "hd2sm admin site (TCP 8443)",
                "8443".to_owned()
            )
        );

        let stored = |text: &str| StoredRule::parse("hd2sm-server-alpha", text);
        // As Windows 11 stored a rule made by `setup --apply`.
        let good = "v2.32|Action=Allow|Active=TRUE|Dir=In|Protocol=17|LPort2_10=11001-11004|\
                    App=c:\\HD2\\hd2ds.EXE|Name=hd2sm server alpha|EmbedCtxt=hd2sm|";
        assert_eq!(stored(good).differences(&server), Vec::<String>::new());
        assert_eq!(stored(good).group(), Some("hd2sm"));
        let split = "v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=17|LPort=11001|LPort=11002-11004|\
                     Profile=Domain|Profile=Private|Profile=Public|App=C:\\hd2\\HD2DS.exe|";
        assert!(stored(split).differences(&server).is_empty());
        let bad = "v2.33|Action=Block|Active=FALSE|Dir=Out|Protocol=6|LPort=11001-11003|\
                   Profile=Private|RA4=192.0.2.0/24|RPort=1000|App=C:\\other.exe|";
        assert_eq!(
            stored(bad).differences(&server),
            [
                "turned off",
                "does not allow",
                "not inbound",
                "not UDP",
                "other ports than 11001-11004",
                r"not for C:\hd2\HD2DS.exe",
                "only on some network profiles",
                "only for some addresses",
                "only from some remote ports",
            ]
        );
        let keyword =
            "v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=17|LPort=RPC|App=C:\\hd2\\HD2DS.exe|";
        assert_eq!(
            stored(keyword).differences(&server),
            ["other ports than 11001-11004"]
        );

        // Rules of the group nothing needs are removed; others' rules are left alone.
        let rules = [
            StoredRule::parse("hd2sm-server-old", "v2.33|Action=Allow|EmbedCtxt=hd2sm|"),
            StoredRule::parse("{someone-else}", "v2.33|Action=Allow|EmbedCtxt=Other|"),
            StoredRule::parse("hd2sm-server-alpha", bad),
        ];
        let steps = firewall_steps(std::slice::from_ref(&server), &rules);
        assert_eq!(
            summary(&steps),
            [
                ("firewall:hd2sm-server-alpha".to_owned(), "change"),
                ("firewall:hd2sm-server-old".to_owned(), "change"),
            ]
        );
        assert!(matches!(
            &steps[0].state,
            State::Needed { change: Change::ReplaceRule(r), .. } if *r == server
        ));
        assert_eq!(
            steps[1].state,
            State::Needed {
                what: "remove it: no server or listener needs it now".to_owned(),
                change: Change::RemoveRule("hd2sm-server-old".to_owned()),
            }
        );

        let host = Fake::fresh();
        let off = Wanted {
            firewall: None,
            ..wanted()
        };
        let step = plan(&host, &off)
            .into_iter()
            .find(|s| s.key == "firewall")
            .unwrap();
        assert_eq!(step.state.label(), "skipped");
    }

    #[test]
    fn folder_permissions() {
        assert_eq!(
            folder_dacl(ACCOUNT),
            "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)"
        );
        assert_eq!(
            inherited_folder_dacl(ACCOUNT),
            "D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;S-1-5-21-1-2-3-1001)"
        );
        assert_eq!(
            inherited_file_dacl(ACCOUNT),
            "D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;S-1-5-21-1-2-3-1001)"
        );
        let wanted_dacl = folder_dacl(ACCOUNT);
        assert!(same_protected_dacl(
            "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;SY)",
            &wanted_dacl
        ));
        assert!(!same_protected_dacl(
            "D:AI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)",
            &wanted_dacl
        ));
        assert!(!same_protected_dacl(
            "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FR;;;BU)",
            &wanted_dacl
        ));
        assert!(!same_protected_dacl("O:BA", &wanted_dacl));

        // The database belongs to another account than the one running setup: hands off.
        let host = Fake::fresh();
        host.owners
            .borrow_mut()
            .insert(PathBuf::from("data/hd2sm.db"), OTHER.to_owned());
        let steps = plan(&host, &wanted());
        let data = steps.iter().find(|s| s.key == "folder:data").unwrap();
        assert_eq!(
            data.state,
            State::Skipped(
                r"the database belongs to PC\hd2sm, not PC\runner: set [setup] account to the account hd2sm runs as"
                    .to_owned()
            )
        );
        // Named in the settings: that account gets access.
        let named = Wanted {
            account: Some("hd2sm".to_owned()),
            ..wanted()
        };
        let steps = plan(&host, &named);
        let data = steps.iter().find(|s| s.key == "folder:data").unwrap();
        assert!(matches!(
            &data.state,
            State::Needed { change: Change::RestrictFolder { sid, .. }, .. } if sid == OTHER
        ));
        // Owned by the Administrators group (made from an elevated prompt): no conflict.
        host.owners
            .borrow_mut()
            .insert(PathBuf::from("data/hd2sm.db"), "S-1-5-32-544".to_owned());
        assert_eq!(plan(&host, &wanted())[6].state.label(), "change");
        // Unknown account, missing folder.
        let unknown = Wanted {
            account: Some("nobody".to_owned()),
            folders: vec![PathBuf::from("data"), PathBuf::from("mods")],
            ..wanted()
        };
        let steps = plan(&host, &unknown);
        assert_eq!(
            steps[6].state,
            State::Unknown("the account: no account nobody".to_owned())
        );
        let missing = Wanted {
            folders: vec![PathBuf::from("mods")],
            ..wanted()
        };
        assert_eq!(plan(&host, &missing)[6].state.label(), "skipped");
    }

    #[test]
    fn under_wine_the_host_steps_say_what_to_do() {
        let host = Fake::fresh();
        let wanted = Wanted {
            wine: true,
            ..wanted()
        };
        let steps = plan(&host, &wanted);
        let labels: Vec<(String, &str)> = summary(&steps);
        assert_eq!(
            labels,
            [
                ("directplay", "by hand"),
                ("directplay-ipv4:HD2DS_SabreSquadron", "change"),
                ("directplay-ipv4:HD2DS", "change"),
                ("hosts", "by hand"),
                ("firewall", "outside"),
                ("folder:data", "outside"),
                ("folder:instances", "outside"),
            ]
            .map(|(k, l)| (k.to_owned(), l))
        );
        assert!(steps[0].state.detail().contains("winetricks directplay"));
        assert_eq!(
            steps[2].state.detail(),
            r"add the DWORD HD2DS = 2 under HKLM\SOFTWARE\Microsoft\DirectPlay8\IPAddressFamilySettings",
            "the prefix has the key itself"
        );
        assert_eq!(
            steps[3].state.detail(),
            "as root, add this line to Linux's /etc/hosts: `198.51.100.7 hd2.master.gamespy.com \
             hd2.available.gamespy.com master.gamespy.com`"
        );
        assert_eq!(
            steps[4].state.detail(),
            "WINE has no firewall: let these in through the Linux firewall: UDP 11001-11004 (hd2sm server \
             alpha (UDP 11001-11004)), TCP 8443 (hd2sm admin site (TCP 8443)); with ufw: sudo ufw allow \
             11001:11004/udp; sudo ufw allow 8443/tcp"
        );
        assert!(steps[5].state.detail().contains("chmod -R go-rwx 'data'"));

        // Only the registry values are made; the rest is left to the operator.
        let outcomes = apply(&host, &wanted, &steps);
        let made: Vec<&str> = outcomes.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(
            made,
            [
                "directplay-ipv4:HD2DS_SabreSquadron",
                "directplay-ipv4:HD2DS"
            ]
        );
        assert!(
            host.files.borrow().get(&wanted.hosts_backup).is_none(),
            "hosts untouched"
        );
        assert!(host.rules.borrow().is_empty(), "no Windows firewall rules");

        // DirectPlay from winetricks and the hosts lines in place: nothing left but the outside steps.
        host.directplay.set(Some(true));
        host.files.borrow_mut().insert(
            hosts(),
            b"198.51.100.7 hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com\n"
                .to_vec(),
        );
        let again = plan(&host, &wanted);
        assert_eq!(
            again[0].state,
            State::Done("Microsoft's DirectPlay is in the WINE prefix".to_owned())
        );
        assert_eq!(again[3].state.label(), "ok");
    }

    #[test]
    fn directplay_value_names() {
        assert_eq!(
            directplay_value("HD2DS_SabreSquadron.exe"),
            "HD2DS_SabreSquadron"
        );
        assert_eq!(directplay_value("HD2DS.EXE"), "HD2DS");
        assert_eq!(directplay_value("exe"), "exe");
        let host = Fake::fresh();
        host.dwords.borrow_mut().insert("HD2DS".to_owned(), 0);
        let steps = plan(&host, &wanted());
        assert_eq!(
            steps[2].state.detail(),
            r"change HKLM\SOFTWARE\WOW6432Node\Microsoft\DirectPlay8\IPAddressFamilySettings\HD2DS from 0 to 2"
        );
    }
}
