//! The firewall on Linux and FreeBSD, for `hd2sm doctor` and `hd2sm setup --apply`: which one is on, and
//! whether it lets in what the game servers and the sites need. ufw on Linux and pf on FreeBSD are read;
//! firewalld and ipfw are named but not read. Reading ufw's or pf's rules needs root.
//!
//! The parsing is plain text work, tested everywhere; asking the system is Unix only.

use hd2sm_core::doctor::{Check, Status};
use hd2sm_core::host::LAN_PORT;
use hd2sm_core::model::{GamePort, ServerId};
use hd2sm_store::ServerRecord;

use crate::config::Settings;

const NAME: &str = "Firewall";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Udp,
    Tcp,
}

impl Proto {
    pub fn name(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
        }
    }
}

/// Ports something must be let in on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    /// For whom: a server's slug, or a site.
    pub what: String,
    pub proto: Proto,
    pub first: u16,
    pub last: u16,
}

impl Opening {
    /// The ports as ufw and pf write them: `11001` or `11001:11004`.
    pub fn ports(&self) -> String {
        if self.first == self.last {
            self.first.to_string()
        } else {
            format!("{}:{}", self.first, self.last)
        }
    }

    fn text(&self) -> String {
        format!("{}/{} ({})", self.ports(), self.proto.name(), self.what)
    }
}

/// What the servers and the sites need: each server's UDP block (its game port to the query port, or
/// the LAN ports for a LAN server) and the sites' TCP ports when they listen beyond this computer.
pub fn wanted(settings: &Settings, servers: &[ServerRecord], lan: &[ServerId]) -> Vec<Opening> {
    let mut openings = Vec::new();
    for server in servers {
        let slug = server.settings.slug.clone();
        if lan.contains(&server.id) {
            openings.push(Opening {
                what: format!("{slug}, a LAN server"),
                proto: Proto::Udp,
                first: LAN_PORT,
                last: LAN_PORT + 1,
            });
        } else {
            let port = server.settings.port;
            openings.push(Opening {
                what: slug,
                proto: Proto::Udp,
                first: port.get(),
                last: port.get() + GamePort::QUERY_OFFSET,
            });
        }
    }
    if !settings.admin.bind.ip().is_loopback() {
        openings.push(Opening {
            what: "the admin site".into(),
            proto: Proto::Tcp,
            first: settings.admin.bind.port(),
            last: settings.admin.bind.port(),
        });
    }
    if let Some(public) = &settings.public
        && !public.bind.ip().is_loopback()
    {
        openings.push(Opening {
            what: "the public site".into(),
            proto: Proto::Tcp,
            first: public.bind.port(),
            last: public.bind.port(),
        });
    }
    openings
}

/// Ports a rule lets in (`proto` `None`: both).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allow {
    pub proto: Option<Proto>,
    pub first: u16,
    pub last: u16,
}

impl Allow {
    const ALL: Self = Self {
        proto: None,
        first: 1,
        last: u16::MAX,
    };
}

/// Whether the rules let in every port of `opening`.
pub fn covered(opening: &Opening, allowed: &[Allow]) -> bool {
    (opening.first..=opening.last).all(|port| {
        allowed.iter().any(|allow| {
            allow.proto.is_none_or(|proto| proto == opening.proto)
                && (allow.first..=allow.last).contains(&port)
        })
    })
}

/// `ufw status`: whether it is active, and what its ALLOW rules let in from anywhere or anyone.
pub fn parse_ufw(status: &str) -> Option<(bool, Vec<Allow>)> {
    let state = status
        .lines()
        .find_map(|line| line.trim().strip_prefix("Status:"))?
        .trim();
    let active = state == "active";
    let mut allowed = Vec::new();
    for line in status.lines() {
        // "23000:23003/udp   ALLOW   Anywhere", "8443/tcp (v6)  ALLOW IN  Anywhere (v6)", "8443 ALLOW 1.2.3.4"
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(action) = words.iter().position(|w| *w == "ALLOW") else {
            continue;
        };
        if action == 0 || words.get(action + 1).is_some_and(|w| *w == "OUT") {
            continue;
        }
        let to = words[0];
        let (ports, proto) = match to.split_once('/') {
            Some((ports, "udp")) => (ports, Some(Proto::Udp)),
            Some((ports, "tcp")) => (ports, Some(Proto::Tcp)),
            Some(_) => continue,
            None => (to, None),
        };
        if ports == "Anywhere" {
            allowed.push(Allow {
                proto,
                ..Allow::ALL
            });
            continue;
        }
        for part in ports.split(',') {
            if let Some(allow) = range(part, ':', proto) {
                allowed.push(allow);
            }
        }
    }
    Some((active, allowed))
}

fn range(text: &str, separator: char, proto: Option<Proto>) -> Option<Allow> {
    let (first, last) = match text.split_once(separator) {
        Some((first, last)) => (first.parse().ok()?, last.parse().ok()?),
        None => {
            let port = text.parse().ok()?;
            (port, port)
        }
    };
    (first <= last).then_some(Allow { proto, first, last })
}

/// `pfctl -s rules`: whether any rule blocks, and what its inbound pass rules let in. pfctl prints one
/// rule a line with lists expanded: `pass in proto udp from any to any port 11001:11004 keep state`,
/// `pass in inet proto tcp from any to any port = 8443 flags S/SA keep state`.
pub fn parse_pf_rules(rules: &str) -> (bool, Vec<Allow>) {
    let mut blocks = false;
    let mut allowed = Vec::new();
    for line in rules.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first() {
            Some(&"block") => {
                blocks = true;
                continue;
            }
            Some(&"pass") => {}
            _ => continue,
        }
        if words.get(1) == Some(&"out") {
            continue;
        }
        let proto = match words
            .iter()
            .position(|w| *w == "proto")
            .and_then(|i| words.get(i + 1))
        {
            Some(&"udp") => Some(Proto::Udp),
            Some(&"tcp") => Some(Proto::Tcp),
            Some(_) => continue,
            None => None,
        };
        // The destination's port: the last "port" (a source port comes first).
        let Some(at) = words.iter().rposition(|w| *w == "port") else {
            allowed.push(Allow {
                proto,
                ..Allow::ALL
            });
            continue;
        };
        let allow = match words.get(at + 1) {
            Some(&"=") => words.get(at + 2).and_then(|p| range(p, ':', proto)),
            Some(ports) => range(ports, ':', proto),
            None => None,
        };
        if let Some(allow) = allow {
            allowed.push(allow);
        }
    }
    (blocks, allowed)
}

/// The check: the openings the firewall does not let in, with the commands that would.
fn missing_check(firewall: &str, openings: &[Opening], allowed: &[Allow], fix: Fix) -> Check {
    let missing: Vec<&Opening> = openings
        .iter()
        .filter(|opening| !covered(opening, allowed))
        .collect();
    if missing.is_empty() {
        return Check::new(
            "network",
            NAME,
            Status::Ok,
            if openings.is_empty() {
                format!("{firewall} is on; nothing needs letting in yet")
            } else {
                format!("{firewall} lets in what the servers and sites need")
            },
        );
    }
    let list = missing
        .iter()
        .map(|opening| opening.text())
        .collect::<Vec<_>>()
        .join(", ");
    Check::new(
        "network",
        NAME,
        Status::Warning,
        format!("{firewall} is on and does not let in {list}"),
    )
    .fix(match fix {
        Fix::Ufw => format!(
            "hd2sm setup --apply as root, or: {}",
            missing
                .iter()
                .map(|opening| {
                    ufw_command(opening)
                        .iter()
                        .map(|arg| crate::unix_service::shell_quote(arg))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join("; ")
        ),
        Fix::Pf => format!(
            "add to /etc/pf.conf, then pfctl -f /etc/pf.conf: {}",
            missing
                .iter()
                .map(|opening| pf_rule(opening))
                .collect::<Vec<_>>()
                .join("; ")
        ),
    })
}

enum Fix {
    Ufw,
    Pf,
}

/// The ufw command that lets `opening` in.
pub fn ufw_command(opening: &Opening) -> Vec<String> {
    vec![
        "ufw".into(),
        "allow".into(),
        format!("{}/{}", opening.ports(), opening.proto.name()),
        "comment".into(),
        format!("hd2sm: {}", opening.what),
    ]
}

/// The pf rule that lets `opening` in.
pub fn pf_rule(opening: &Opening) -> String {
    format!(
        "pass in proto {} to port {}",
        opening.proto.name(),
        opening.ports()
    )
}

/// Whether the firewall lets in `openings`: ufw (Linux) or pf (FreeBSD) read, others named.
pub fn check(openings: &[Opening]) -> Check {
    #[cfg(target_os = "linux")]
    {
        linux_check(openings)
    }
    #[cfg(target_os = "freebsd")]
    {
        freebsd_check(openings)
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        let _ = openings;
        Check::new(
            "network",
            NAME,
            Status::Unknown,
            "not checked on this system: let in each server's UDP ports and the sites' TCP ports",
        )
    }
}

/// A program's output, `None` if it is not there or failed to run.
#[cfg(unix)]
fn output(program: &str, args: &[&str]) -> Option<(bool, String)> {
    let output = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some((output.status.success(), text))
}

#[cfg(unix)]
fn needs_root(firewall: &str) -> Check {
    Check::new(
        "network",
        NAME,
        Status::Unknown,
        format!("{firewall}'s rules need root to read"),
    )
    .fix("run hd2sm doctor as root")
}

/// Whether ufw is active, and its rules (Linux).
#[cfg(unix)]
pub fn ufw() -> Option<Result<(bool, Vec<Allow>), Check>> {
    let (_, text) = output("ufw", &["status"])?;
    if text.contains("need to be root") || text.contains("must be root") {
        return Some(Err(needs_root("ufw")));
    }
    parse_ufw(&text).map(Ok)
}

#[cfg(target_os = "linux")]
fn linux_check(openings: &[Opening]) -> Check {
    match ufw() {
        Some(Err(check)) => return check,
        Some(Ok((true, allowed))) => {
            return missing_check("ufw", openings, &allowed, Fix::Ufw);
        }
        Some(Ok((false, _))) | None => {}
    }
    if output("firewall-cmd", &["--state"]).is_some_and(|(_, text)| text.trim() == "running") {
        return Check::new(
            "network",
            NAME,
            Status::Unknown,
            format!(
                "firewalld is running and hd2sm does not read its zones: let in {}",
                list(openings)
            ),
        );
    }
    Check::new(
        "network",
        NAME,
        Status::Ok,
        "neither ufw nor firewalld is on (nftables or iptables rules of your own are not read)",
    )
}

#[cfg(target_os = "freebsd")]
fn freebsd_check(openings: &[Opening]) -> Check {
    if let Some((ok, info)) = output("pfctl", &["-s", "info"]) {
        if info.contains("Permission denied") {
            return needs_root("pf");
        }
        if ok && info.contains("Status: Enabled") {
            return match output("pfctl", &["-s", "rules"]) {
                Some((true, rules)) => {
                    let (blocks, allowed) = parse_pf_rules(&rules);
                    if blocks {
                        missing_check("pf", openings, &allowed, Fix::Pf)
                    } else {
                        Check::new("network", NAME, Status::Ok, "pf is on and blocks nothing")
                    }
                }
                _ => needs_root("pf"),
            };
        }
    }
    if output("sysctl", &["-n", "net.inet.ip.fw.enable"])
        .is_some_and(|(ok, v)| ok && v.trim() == "1")
    {
        return Check::new(
            "network",
            NAME,
            Status::Unknown,
            format!(
                "ipfw is on and hd2sm does not read its rules: let in {}",
                list(openings)
            ),
        );
    }
    Check::new("network", NAME, Status::Ok, "neither pf nor ipfw is on")
}

#[cfg(unix)]
fn list(openings: &[Opening]) -> String {
    if openings.is_empty() {
        return "nothing yet".into();
    }
    openings
        .iter()
        .map(Opening::text)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn udp(what: &str, first: u16, last: u16) -> Opening {
        Opening {
            what: what.into(),
            proto: Proto::Udp,
            first,
            last,
        }
    }

    #[test]
    fn ufw_rules_are_read() {
        let status = "Status: active\n\nTo                         Action      From\n\
            --                         ------      ----\n\
            22/tcp                     ALLOW       Anywhere\n\
            23000:23003/udp            ALLOW       Anywhere\n\
            8443                       ALLOW       192.0.2.0/24\n\
            OpenSSH                    ALLOW       Anywhere\n\
            80,443/tcp                 ALLOW IN    Anywhere\n\
            9000/udp                   DENY        Anywhere\n\
            23000:23003/udp (v6)       ALLOW       Anywhere (v6)\n";
        let (active, allowed) = parse_ufw(status).unwrap();
        assert!(active);
        assert!(covered(&udp("alpha", 23000, 23003), &allowed));
        assert!(!covered(&udp("beta", 23004, 23007), &allowed));
        assert!(!covered(&udp("deny", 9000, 9000), &allowed));
        let tcp = |port| Opening {
            what: "site".into(),
            proto: Proto::Tcp,
            first: port,
            last: port,
        };
        assert!(covered(&tcp(8443), &allowed), "both protocols");
        assert!(covered(&tcp(443), &allowed));
        assert!(!covered(&tcp(8080), &allowed));
        assert_eq!(parse_ufw("Status: inactive\n"), Some((false, vec![])));
        assert_eq!(
            parse_ufw("ERROR: You need to be root to run this script"),
            None
        );
    }

    #[test]
    fn pf_rules_are_read() {
        let rules = "block drop in all\n\
            pass out all flags S/SA keep state\n\
            pass in proto udp from any to any port 23000:23003 keep state\n\
            pass in inet proto tcp from any to any port = 8443 flags S/SA keep state\n\
            pass in proto udp from any port = 53 to any port = 5353 keep state\n";
        let (blocks, allowed) = parse_pf_rules(rules);
        assert!(blocks);
        assert!(covered(&udp("alpha", 23000, 23003), &allowed));
        assert!(covered(&udp("mdns", 5353, 5353), &allowed));
        assert!(!covered(&udp("dns", 53, 53), &allowed), "a source port");
        assert!(!covered(&udp("beta", 23004, 23007), &allowed), "pass out");
        let (blocks, allowed) = parse_pf_rules("pass in all\n");
        assert!(!blocks);
        assert!(covered(&udp("anything", 1, 65535), &allowed));
    }

    #[test]
    fn missing_ports_come_with_the_commands_that_let_them_in() {
        let openings = [udp("alpha", 23000, 23003), udp("beta", 23004, 23007)];
        let allowed = [Allow {
            proto: Some(Proto::Udp),
            first: 23000,
            last: 23003,
        }];
        let check = missing_check("ufw", &openings, &allowed, Fix::Ufw);
        assert_eq!(check.status, Status::Warning);
        assert!(
            check
                .detail
                .ends_with("does not let in 23004:23007/udp (beta)"),
            "{}",
            check.detail
        );
        assert!(
            check
                .fix
                .as_deref()
                .unwrap()
                .contains("ufw allow 23004:23007/udp comment 'hd2sm: beta'"),
            "{:?}",
            check.fix
        );
        let check = missing_check("pf", &openings, &allowed, Fix::Pf);
        assert!(
            check
                .fix
                .unwrap()
                .contains("pass in proto udp to port 23004:23007")
        );
        let ok = missing_check("ufw", &openings[..1], &allowed, Fix::Ufw);
        assert_eq!(ok.status, Status::Ok);
    }
}
