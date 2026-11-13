//! The Windows side of `hd2sm setup` ([`hd2sm_core::setup`], `docs/02-plan.md` §14): [`WinSetupHost`]
//! reads and changes what the game servers need.
//!
//! - DirectPlay: `SysWOW64\dpnet.dll`; turned on with `Dism.exe /Online /Enable-Feature
//!   /FeatureName:DirectPlay /All`.
//! - The DirectPlay IPv4 values: `RegGetValueW` / `RegCreateKeyExW` + `RegSetValueExW`.
//! - Firewall rules: read from the registry key Windows keeps them in (no elevation needed, so `doctor`
//!   can check them), made and removed with `New-NetFirewallRule` / `Remove-NetFirewallRule` in Windows
//!   PowerShell. The values are passed as environment variables, never pasted into the script.
//! - Accounts: the process token, `LookupAccountNameW` / `LookupAccountSidW`.
//! - Permissions: `GetFileSecurityW` / `SetFileSecurityW` on each folder and single-link file, never
//!   `SetNamedSecurityInfoW`, which would carry the change into hard-linked files and so into base installs.
//!
//! Off Windows every look answers "unknown" and every change fails.

use std::path::{Path, PathBuf};

use hd2sm_core::setup::{Account, FirewallRule, Security, SetupHost, StoredRule};

use crate::probes;

#[cfg(not(windows))]
const NOT_WINDOWS: &str = "only on Windows";

/// The real host.
#[derive(Debug, Clone, Copy, Default)]
pub struct WinSetupHost;

/// Whether this process runs with an administrator's full token (past UAC); `None` when not known.
pub fn is_elevated() -> Option<bool> {
    #[cfg(windows)]
    {
        crate::win::security::is_elevated()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn system32() -> Result<PathBuf, String> {
    probes::windows_dir()
        .map(|dir| dir.join("System32"))
        .ok_or_else(|| "no Windows folder".to_owned())
}

/// The last few lines of a program's output, for an error message.
fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..].join(" ")
}

/// Runs a fixed Windows PowerShell script with values in environment variables. The script prints its
/// error message and exits 1 on failure.
fn powershell(script: &str, values: &[(&str, &str)]) -> Result<(), String> {
    let exe = system32()?.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let wrapped = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
         try {{ {script}; exit 0 }} catch {{ [Console]::Out.WriteLine($_.Exception.Message); exit 1 }}"
    );
    let output = std::process::Command::new(&exe)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &wrapped,
        ])
        .envs(values.iter().copied())
        .output()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    if output.status.success() {
        Ok(())
    } else {
        let message = tail(&output.stdout);
        let message = if message.is_empty() {
            tail(&output.stderr)
        } else {
            message
        };
        Err(format!("PowerShell: {message}"))
    }
}

const ADD_RULE: &str = "New-NetFirewallRule -Name $env:HD2SM_RULE_NAME \
     -DisplayName $env:HD2SM_RULE_DISPLAY -Group $env:HD2SM_RULE_GROUP \
     -Description 'Made by hd2sm setup' -Direction Inbound -Action Allow \
     -Protocol $env:HD2SM_RULE_PROTOCOL -LocalPort $env:HD2SM_RULE_PORTS \
     -Program $env:HD2SM_RULE_PROGRAM -Profile Any -Enabled True | Out-Null";

const REMOVE_RULE: &str = "Remove-NetFirewallRule -Name $env:HD2SM_RULE_NAME";

impl SetupHost for WinSetupHost {
    fn directplay_installed(&self) -> Option<bool> {
        probes::directplay_installed()
    }

    fn dword(&self, key: &str, value: &str) -> Result<Option<u32>, String> {
        probes::hklm_dword(key, value)
    }

    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn firewall_rules(&self) -> Result<Vec<StoredRule>, String> {
        #[cfg(windows)]
        {
            let values = crate::win::system::hklm_strings(hd2sm_core::setup::FIREWALL_RULES_KEY)?;
            Ok(values
                .iter()
                .map(|(name, text)| StoredRule::parse(name, text))
                .collect())
        }
        #[cfg(not(windows))]
        {
            Err(NOT_WINDOWS.to_owned())
        }
    }

    fn account(&self, name: Option<&str>) -> Result<Account, String> {
        #[cfg(windows)]
        {
            let (name, sid) = match name {
                Some(name) => crate::win::security::lookup_account(name)?,
                None => crate::win::security::current_account()?,
            };
            Ok(Account { name, sid })
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Err(NOT_WINDOWS.to_owned())
        }
    }

    fn account_name(&self, sid: &str) -> Option<String> {
        #[cfg(windows)]
        {
            crate::win::security::account_name(sid)
        }
        #[cfg(not(windows))]
        {
            let _ = sid;
            None
        }
    }

    fn security(&self, path: &Path) -> Result<Security, String> {
        #[cfg(windows)]
        {
            let (owner, dacl) = crate::win::security::security(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(Security { owner, dacl })
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(NOT_WINDOWS.to_owned())
        }
    }

    fn canonical_dacl(&self, sddl: &str) -> Result<String, String> {
        #[cfg(windows)]
        {
            crate::win::security::Dacl::parse(sddl)?.text()
        }
        #[cfg(not(windows))]
        {
            let _ = sddl;
            Err(NOT_WINDOWS.to_owned())
        }
    }

    fn enable_directplay(&self) -> Result<String, String> {
        let dism = system32()?.join("Dism.exe");
        let output = std::process::Command::new(&dism)
            .args([
                "/Online",
                "/English",
                "/NoRestart",
                "/Enable-Feature",
                "/FeatureName:DirectPlay",
                "/All",
            ])
            .output()
            .map_err(|e| format!("{}: {e}", dism.display()))?;
        match output.status.code() {
            Some(0) => Ok("turned on".to_owned()),
            // ERROR_SUCCESS_REBOOT_REQUIRED
            Some(3010) => Ok("turned on; Windows asks for a restart to finish".to_owned()),
            code => Err(format!(
                "DISM failed (exit code {}): {}",
                code.map_or_else(|| "none".to_owned(), |c| c.to_string()),
                tail(&output.stdout)
            )),
        }
    }

    fn set_dword(&self, key: &str, value: &str, data: u32) -> Result<(), String> {
        #[cfg(windows)]
        {
            crate::win::system::hklm_set_dword(key, value, data)
        }
        #[cfg(not(windows))]
        {
            let _ = (key, value, data);
            Err(NOT_WINDOWS.to_owned())
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(folder) = path.parent()
            && !folder.as_os_str().is_empty()
        {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(path, bytes)
    }

    fn add_firewall_rule(&self, rule: &FirewallRule) -> Result<(), String> {
        let ports = rule.ports_text();
        let program = rule.program.to_string_lossy();
        powershell(
            ADD_RULE,
            &[
                ("HD2SM_RULE_NAME", &rule.name),
                ("HD2SM_RULE_DISPLAY", &rule.display_name),
                ("HD2SM_RULE_GROUP", hd2sm_core::setup::FIREWALL_GROUP),
                ("HD2SM_RULE_PROTOCOL", rule.protocol.name()),
                ("HD2SM_RULE_PORTS", &ports),
                ("HD2SM_RULE_PROGRAM", &program),
            ],
        )
    }

    fn remove_firewall_rule(&self, name: &str) -> Result<(), String> {
        powershell(REMOVE_RULE, &[("HD2SM_RULE_NAME", name)])
    }

    fn restrict_folder(&self, path: &Path, account_sid: &str) -> Result<String, String> {
        #[cfg(windows)]
        {
            let report = crate::win::security::restrict_tree(path, account_sid)?;
            let mut text = format!(
                "set on the folder, {} folders and {} files inside",
                report.folders, report.files
            );
            if report.linked > 0 {
                text.push_str(&format!(
                    "; {} hard-linked files keep the permissions of their base install or mod",
                    report.linked
                ));
            }
            if report.not_followed > 0 {
                text.push_str(&format!(
                    "; {} links or junctions not followed",
                    report.not_followed
                ));
            }
            match report.failed.first() {
                None => Ok(text),
                Some((path, error)) => Err(format!(
                    "{text}; {} failed, such as {}: {error}",
                    report.failed.len(),
                    path.display()
                )),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (path, account_sid);
            Err(NOT_WINDOWS.to_owned())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use hd2sm_core::setup::{
        FIREWALL_GROUP, Wanted, folder_dacl, inherited_file_dacl, inherited_folder_dacl, plan,
        same_protected_dacl,
    };

    use super::*;

    #[test]
    fn reads_the_host_without_changing_it() {
        let host = WinSetupHost;
        assert!(is_elevated().is_some());
        let account = host.account(None).unwrap();
        assert!(account.sid.starts_with("S-1-5-"), "{account:?}");
        assert!(account.name.contains('\\'), "{account:?}");
        assert_eq!(host.account_name(&account.sid), Some(account.name.clone()));
        assert!(host.account(Some("Administrators")).is_err(), "a group");
        let rules = host.firewall_rules().unwrap();
        assert!(!rules.is_empty(), "Windows has rules of its own");
        assert_eq!(
            host.canonical_dacl(&folder_dacl("S-1-5-18")).unwrap(),
            "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)"
        );
        // A rule that is not there, and nothing of hd2sm's on a test machine is assumed.
        assert!(!rules.iter().any(|r| r.name == "hd2sm-test-never-made"));
        let _ = FIREWALL_GROUP;
    }

    #[test]
    fn folder_permissions_on_a_scratch_folder() {
        let host = WinSetupHost;
        let account = host.account(None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(root.join("instances").join("game")).unwrap();
        std::fs::write(root.join("hd2sm.db"), b"db").unwrap();
        std::fs::write(root.join("instances/game/XDServer_11001.txt"), b"password").unwrap();
        // A base file outside, linked in: its permissions are shared with the base and stay.
        let base = dir.path().join("base.pak");
        std::fs::write(&base, b"base").unwrap();
        std::fs::hard_link(&base, root.join("instances/game/base.pak")).unwrap();
        let base_before = host.security(&base).unwrap().dacl;

        let wanted = Wanted {
            exes: Vec::new(),
            hosts_file: None,
            gamespy_host: None,
            hosts_backup: dir.path().join("hosts.bak"),
            firewall: None,
            folders: vec![root.clone()],
            account: None,
            database: root.join("hd2sm.db"),
        };
        let steps = plan(&host, &wanted);
        let step = steps.last().unwrap();
        assert_eq!(step.state.label(), "change", "{step:?}");

        let report = host.restrict_folder(&root, &account.sid).unwrap();
        assert_eq!(
            report,
            "set on the folder, 2 folders and 2 files inside; 1 hard-linked files keep the \
             permissions of their base install or mod"
        );
        let found = host.security(&root).unwrap();
        let expected = host.canonical_dacl(&folder_dacl(&account.sid)).unwrap();
        assert_eq!(found.dacl, expected, "read back as written");
        assert!(same_protected_dacl(&found.dacl, &expected));
        let inside = host.security(&root.join("instances")).unwrap().dacl;
        assert_eq!(
            inside,
            host.canonical_dacl(&inherited_folder_dacl(&account.sid))
                .unwrap()
        );
        let secret = host
            .security(&root.join("instances/game/XDServer_11001.txt"))
            .unwrap()
            .dacl;
        assert_eq!(
            secret,
            host.canonical_dacl(&inherited_file_dacl(&account.sid))
                .unwrap()
        );
        assert!(
            !secret.contains(";BU)") && !secret.contains(";AU)"),
            "{secret}"
        );
        assert_eq!(host.security(&base).unwrap().dacl, base_before);
        // A new file inside gets the folder's entries.
        std::fs::write(root.join("instances/game/log.txt"), b"log").unwrap();
        let fresh = host
            .security(&root.join("instances/game/log.txt"))
            .unwrap()
            .dacl;
        assert_eq!(fresh, secret);

        let steps = plan(&host, &wanted);
        assert_eq!(steps.last().unwrap().state.label(), "ok");
    }
}
