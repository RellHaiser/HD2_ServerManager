//! Running Windows' own tools for `setup` and `autostart`: Windows PowerShell with a fixed script whose
//! values come in environment variables (never pasted into the script), and the System32 folder.

use std::path::PathBuf;

use crate::probes;

pub(crate) fn system32() -> Result<PathBuf, String> {
    probes::windows_dir()
        .map(|dir| dir.join("System32"))
        .ok_or_else(|| "no Windows folder".to_owned())
}

/// The last few lines of a program's output, for an error message.
pub(crate) fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..].join(" ")
}

/// Runs a fixed Windows PowerShell script with values in environment variables; what it printed (UTF-8).
/// On failure the script prints the error message and exits 1.
pub(crate) fn powershell(script: &str, values: &[(&str, &str)]) -> Result<String, String> {
    let exe = system32()?.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let wrapped = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
         [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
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
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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
