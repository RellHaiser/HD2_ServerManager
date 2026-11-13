//! `doctor` results (`docs/02-plan.md` §14): read-only checks of what the servers need from the host, each
//! with a status and, when something is wrong, what fixes it. The checks themselves are gathered by the
//! `hd2sm` binary (they need the host, the store and the settings); this module has their types and the
//! parts that are plain text processing.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Works, but something is off or unverified.
    Warning,
    /// Servers will not work (or not fully) until it is fixed.
    Problem,
    /// Could not be checked here.
    Unknown,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Problem => "problem",
            Self::Unknown => "not checked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// What the check is about: `host`, `game`, `network`, `hd2sm`, or a server's URL name.
    pub area: String,
    pub name: String,
    pub status: Status,
    pub detail: String,
    /// What to do about it.
    pub fix: Option<String>,
}

impl Check {
    pub fn new(area: &str, name: &str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            area: area.to_owned(),
            name: name.to_owned(),
            status,
            detail: detail.into(),
            fix: None,
        }
    }

    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

/// The GameSpy names an Internet server contacts to be listed (spike S2 saw it reach the master); the
/// community master replaces the closed GameSpy service through the `hosts` file.
pub const GAMESPY_NAMES: [&str; 3] = [
    "hd2.master.gamespy.com",
    "hd2.available.gamespy.com",
    "master.gamespy.com",
];

/// The address the `hosts` file gives each GameSpy name: the first entry naming it, as Windows reads it.
pub fn gamespy_mappings(text: &str) -> Vec<(&'static str, String)> {
    let mut mapped: Vec<(&'static str, String)> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        let mut fields = line.split_whitespace();
        let Some(address) = fields.next() else {
            continue;
        };
        for name in fields {
            if let Some(known) = GAMESPY_NAMES
                .iter()
                .find(|known| known.eq_ignore_ascii_case(name))
                && !mapped.iter().any(|(n, _)| n == known)
            {
                mapped.push((known, address.to_owned()));
            }
        }
    }
    mapped
}

/// What the `hosts` file maps the GameSpy names to; `wanted` is `[setup] gamespy_host`.
pub fn hosts_check(text: &str, wanted: Option<Ipv4Addr>) -> Check {
    let mapped = gamespy_mappings(text);
    let missing: Vec<&str> = GAMESPY_NAMES
        .iter()
        .filter(|name| !mapped.iter().any(|(n, _)| n == *name))
        .copied()
        .collect();
    let mut addresses: Vec<&str> = Vec::new();
    for (_, address) in &mapped {
        if !addresses.contains(&address.as_str()) {
            addresses.push(address);
        }
    }
    let fix = match wanted {
        Some(_) => {
            "hd2sm setup --apply (from an elevated prompt) maps them to [setup] gamespy_host"
        }
        None => {
            "set [setup] gamespy_host in hd2sm.toml to the community master's address, then run \
             hd2sm setup --apply (from an elevated prompt)"
        }
    };
    let elsewhere = wanted.filter(|wanted| {
        mapped
            .iter()
            .any(|(_, address)| address.parse::<Ipv4Addr>().ok() != Some(*wanted))
    });
    if missing.is_empty() {
        match elsewhere {
            Some(wanted) => Check::new(
                "network",
                "GameSpy names in the hosts file",
                Status::Warning,
                format!(
                    "mapped to {}, not to [setup] gamespy_host {wanted}",
                    addresses.join(", ")
                ),
            )
            .fix(fix),
            None => Check::new(
                "network",
                "GameSpy names in the hosts file",
                Status::Ok,
                format!("mapped to {}", addresses.join(", ")),
            ),
        }
    } else if mapped.is_empty() {
        Check::new(
            "network",
            "GameSpy names in the hosts file",
            Status::Problem,
            "no entries: Internet servers are not listed",
        )
        .fix(fix)
    } else {
        Check::new(
            "network",
            "GameSpy names in the hosts file",
            Status::Warning,
            format!("missing: {}", missing.join(", ")),
        )
        .fix(fix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_entries() {
        let full = "# comment\n198.51.100.1 hd2.master.gamespy.com hd2.available.gamespy.com\n\
                    198.51.100.1\tMASTER.gamespy.com # trailing\n";
        let check = hosts_check(full, None);
        assert_eq!(check.status, Status::Ok);
        assert_eq!(check.detail, "mapped to 198.51.100.1");
        let partial = hosts_check("198.51.100.1 hd2.master.gamespy.com\n", None);
        assert_eq!(partial.status, Status::Warning);
        assert!(partial.detail.contains("master.gamespy.com"));
        let commented = hosts_check(
            "# 198.51.100.1 hd2.master.gamespy.com\n127.0.0.1 localhost\n",
            None,
        );
        assert_eq!(commented.status, Status::Problem);
        assert!(commented.fix.unwrap().contains("[setup] gamespy_host"));
    }

    #[test]
    fn hosts_entries_against_the_configured_master() {
        let full =
            "198.51.100.1 hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com\n";
        let same = hosts_check(full, Some(Ipv4Addr::new(198, 51, 100, 1)));
        assert_eq!(same.status, Status::Ok);
        let other = hosts_check(full, Some(Ipv4Addr::new(203, 0, 113, 5)));
        assert_eq!(other.status, Status::Warning);
        assert_eq!(
            other.detail,
            "mapped to 198.51.100.1, not to [setup] gamespy_host 203.0.113.5"
        );
        assert!(other.fix.unwrap().starts_with("hd2sm setup --apply"));
        // The first entry for a name is the one Windows uses.
        let shadowed = "198.51.100.1 master.gamespy.com\n\
                        203.0.113.5 hd2.master.gamespy.com hd2.available.gamespy.com master.gamespy.com\n";
        let check = hosts_check(shadowed, Some(Ipv4Addr::new(203, 0, 113, 5)));
        assert_eq!(check.status, Status::Warning);
        assert_eq!(
            check.detail,
            "mapped to 198.51.100.1, 203.0.113.5, not to [setup] gamespy_host 203.0.113.5"
        );
    }
}
