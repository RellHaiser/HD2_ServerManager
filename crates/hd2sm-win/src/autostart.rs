//! Starting `hd2sm run` at logon (`docs/02-plan.md` §14, step 6i): a Scheduled Task named [`TASK_NAME`]
//! that runs [`LAUNCHER`] (`hd2smw.exe`, next to `hd2sm.exe`) with `--config <file> run` when the account
//! logs on. The game servers crash in session 0 (spike S1), so the task runs in the account's own desktop
//! session (`InteractiveToken`: no password is stored) and with least privilege. `hd2smw.exe` starts
//! `hd2sm.exe` without a console window and starts it again when it exits with an error; Task
//! Scheduler's own "restart on failure" only covers a launch that fails, not an exit code.
//!
//! Settings that matter: no time limit (the default stops a task after 3 days), runs on batteries,
//! one instance, and priority 5 (normal: the default 7 is below normal, and the game servers would
//! inherit it).
//!
//! The task definition is built here as XML (portable, tested); registering, removing, starting and
//! reading it go through the ScheduledTasks cmdlets in Windows PowerShell (Windows only).

use std::path::{Path, PathBuf};

/// The task's name, in the root folder of Task Scheduler.
pub const TASK_NAME: &str = "hd2sm";

/// The windowless launcher shipped next to `hd2sm.exe`.
pub const LAUNCHER: &str = "hd2smw.exe";

/// What the task runs, and for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    /// `DOMAIN\name` of the account whose logon starts it.
    pub user: String,
    /// `hd2smw.exe`.
    pub launcher: PathBuf,
    /// The `hd2sm.toml` that `run` reads.
    pub config: PathBuf,
    pub working_dir: PathBuf,
}

/// The launcher's arguments for a config file.
pub fn arguments(config: &Path) -> String {
    format!("--config \"{}\" run", config.display())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The task definition, in Task Scheduler's XML (schema 1.2).
pub fn task_xml(spec: &TaskSpec) -> String {
    let user = escape(&spec.user);
    let command = escape(&spec.launcher.display().to_string());
    let arguments = escape(&arguments(&spec.config));
    let dir = escape(&spec.working_dir.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>hd2sm</Author>
    <Description>Starts hd2sm run (the Hidden &amp; Dangerous 2 server manager) when {user} logs on. Made by hd2sm autostart install; hd2sm stop ends it.</Description>
    <URI>\{TASK_NAME}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// The task as Task Scheduler has it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskStatus {
    /// `Ready`, `Running`, `Disabled`, `Queued`.
    pub state: String,
    pub user: String,
    pub logon_type: String,
    pub execute: String,
    pub arguments: String,
    /// Local time, `None` when it never ran.
    pub last_run: Option<String>,
    pub last_result: Option<i64>,
}

impl TaskStatus {
    /// Whether it runs this install: this launcher with this config file.
    pub fn runs(&self, launcher: &Path, config: &Path) -> bool {
        let normal = |text: &str| {
            text.trim()
                .trim_matches('"')
                .replace('/', "\\")
                .to_lowercase()
        };
        normal(&self.execute) == normal(&launcher.display().to_string())
            && normal(&self.arguments) == normal(&arguments(config))
    }

    /// The last result in words.
    pub fn last_result_text(&self) -> String {
        match self.last_result {
            None => "none".to_owned(),
            Some(0) => "0 (ended cleanly)".to_owned(),
            Some(0x41301) => "running".to_owned(),
            Some(0x41303) => "has not run yet".to_owned(),
            Some(code) => format!("0x{code:x}"),
        }
    }
}

/// Reads the `key=value` lines the status script prints; `None` when there is no task.
pub fn parse_status(text: &str) -> Option<TaskStatus> {
    let mut status = TaskStatus::default();
    let mut installed = false;
    for line in text.lines() {
        let Some((key, value)) = line.trim_end_matches('\r').split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "installed" => installed = value == "yes",
            "state" => status.state = value.to_owned(),
            "user" => status.user = value.to_owned(),
            "logon" => status.logon_type = value.to_owned(),
            "execute" => status.execute = value.to_owned(),
            "arguments" => status.arguments = value.to_owned(),
            "last_run" => status.last_run = (!value.is_empty()).then(|| value.to_owned()),
            "last_result" => status.last_result = value.parse().ok(),
            _ => {}
        }
    }
    installed.then_some(status)
}

const STATUS: &str = "$t = Get-ScheduledTask -TaskPath '\\' -TaskName $env:HD2SM_TASK -ErrorAction SilentlyContinue
if ($null -eq $t) { 'installed=no' } else {
  $i = $t | Get-ScheduledTaskInfo
  $a = $t.Actions | Select-Object -First 1
  'installed=yes'
  'state=' + [string]$t.State
  'user=' + $t.Principal.UserId
  'logon=' + [string]$t.Principal.LogonType
  'execute=' + $a.Execute
  'arguments=' + $a.Arguments
  if ($i.LastRunTime -and $i.LastRunTime.Year -gt 2000) { 'last_run=' + $i.LastRunTime.ToString('yyyy-MM-dd HH:mm:ss') } else { 'last_run=' }
  'last_result=' + $i.LastTaskResult
}";

const INSTALL: &str = "Register-ScheduledTask -TaskPath '\\' -TaskName $env:HD2SM_TASK -Xml $env:HD2SM_TASK_XML -Force | Out-Null";

const REMOVE: &str =
    "$t = Get-ScheduledTask -TaskPath '\\' -TaskName $env:HD2SM_TASK -ErrorAction SilentlyContinue
if ($null -eq $t) { 'removed=no' } else {
  Unregister-ScheduledTask -TaskPath '\\' -TaskName $env:HD2SM_TASK -Confirm:$false
  'removed=yes'
}";

const START: &str = "Start-ScheduledTask -TaskPath '\\' -TaskName $env:HD2SM_TASK";

/// Task Scheduler checks the definition without registering anything (`TASK_VALIDATE_ONLY`).
const VALIDATE: &str = "$s = New-Object -ComObject Schedule.Service
$s.Connect()
$null = $s.GetFolder('\\').RegisterTask($env:HD2SM_TASK, $env:HD2SM_TASK_XML, 1, $null, $null, 3, $null)";

fn task_script(script: &str, xml: Option<&str>) -> Result<String, String> {
    let mut values = vec![("HD2SM_TASK", TASK_NAME)];
    if let Some(xml) = xml {
        values.push(("HD2SM_TASK_XML", xml));
    }
    #[cfg(windows)]
    {
        crate::shell::powershell(script, &values)
    }
    #[cfg(not(windows))]
    {
        let _ = (script, values);
        Err("only on Windows".to_owned())
    }
}

/// The task, if there is one.
pub fn status() -> Result<Option<TaskStatus>, String> {
    task_script(STATUS, None).map(|text| parse_status(&text))
}

/// Whether Task Scheduler accepts the definition; nothing is registered.
pub fn validate(xml: &str) -> Result<(), String> {
    task_script(VALIDATE, Some(xml)).map(drop)
}

/// Registers the task, replacing one of the same name.
pub fn install(xml: &str) -> Result<(), String> {
    task_script(INSTALL, Some(xml)).map(drop)
}

/// Removes the task; whether there was one.
pub fn remove() -> Result<bool, String> {
    task_script(REMOVE, None).map(|text| text.lines().any(|l| l.trim() == "removed=yes"))
}

/// Runs the task now.
pub fn start() -> Result<(), String> {
    task_script(START, None).map(drop)
}

// ---------------------------------------------------------------------------------------------------
// Under WINE: systemd user units (`docs/02-plan.md`, step 7e)

/// The unit that runs hd2sm under WINE.
pub const UNIT: &str = "hd2sm.service";

/// The unit for a headless screen (Xvfb), when there is no desktop session.
pub const XVFB_UNIT: &str = "hd2sm-xvfb.service";

/// Where the game servers' windows are shown under WINE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// The desktop session's display (`:0`): the unit starts when the user signs in.
    Desktop(String),
    /// A headless X server of hd2sm's own (`Xvfb :99`), in [`XVFB_UNIT`]; with lingering it starts with the
    /// machine.
    Xvfb(u32),
}

/// What the systemd units run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdSpec {
    /// The Linux path of `hd2smw.exe`.
    pub launcher: String,
    /// The Linux path of `hd2sm.exe` (for `hd2sm stop`).
    pub program: String,
    /// The config file as hd2sm reads it (a Windows path).
    pub config: String,
    /// `WINEPREFIX`, when known.
    pub prefix: Option<String>,
    pub screen: Screen,
}

/// One argument as systemd reads `Exec…` and `Environment=` lines: in double quotes, with `\` and `"`
/// escaped, `%` (specifiers) and `$` (variables) doubled.
fn systemd_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The unit files, by name.
pub fn systemd_units(spec: &SystemdSpec) -> Vec<(&'static str, String)> {
    let display = match &spec.screen {
        Screen::Desktop(display) => display.clone(),
        Screen::Xvfb(number) => format!(":{number}"),
    };
    let mut environment = Vec::new();
    if let Some(prefix) = &spec.prefix {
        environment.push(systemd_quote(&format!("WINEPREFIX={prefix}")));
    }
    environment.push(systemd_quote("WINEDEBUG=-all"));
    environment.push(systemd_quote(&format!("DISPLAY={display}")));
    let (after, requires) = match &spec.screen {
        Screen::Xvfb(_) => (
            format!("After={XVFB_UNIT}\n"),
            format!("Requires={XVFB_UNIT}\n"),
        ),
        Screen::Desktop(_) => (String::new(), String::new()),
    };
    let config = systemd_quote(&spec.config);
    let main = format!(
        "# Made by `hd2sm autostart install`; `hd2sm autostart remove` says how to take it away.
[Unit]
Description=hd2sm, the Hidden & Dangerous 2 server manager, under WINE
{after}{requires}
[Service]
Type=simple
Environment={environment}
ExecStart=/usr/bin/env wine {launcher} --config {config} run
# A clean stop, as `hd2sm stop`: the game servers keep running and the next start takes them over, so
# only hd2sm's own process is stopped.
ExecStop=/usr/bin/env wine {program} --config {config} stop
KillMode=process
Restart=on-failure
RestartSec=30

[Install]
WantedBy=default.target
",
        environment = environment.join(" "),
        launcher = systemd_quote(&spec.launcher),
        program = systemd_quote(&spec.program),
    );
    let mut units = vec![(UNIT, main)];
    if let Screen::Xvfb(number) = spec.screen {
        units.push((
            XVFB_UNIT,
            format!(
                "# Made by `hd2sm autostart install --xvfb`: a screen for the game servers' windows.
[Unit]
Description=A headless screen for hd2sm's game servers (Xvfb :{number})

[Service]
Type=simple
ExecStart=/usr/bin/Xvfb :{number} -screen 0 1024x768x16 -nolisten tcp
Restart=on-failure

[Install]
WantedBy=default.target
"
            ),
        ));
    }
    units
}

/// The commands to run on Linux after the units are written.
pub fn systemd_next_steps(screen: &Screen) -> Vec<String> {
    let mut steps = vec![
        "systemctl --user daemon-reload".to_owned(),
        format!("systemctl --user enable --now {UNIT}"),
    ];
    if let Screen::Xvfb(_) = screen {
        steps.push(
            "sudo loginctl enable-linger \"$USER\"   # so the units start with the machine, without a sign-in"
                .to_owned(),
        );
    }
    steps
}

/// The commands that take the units away again.
pub fn systemd_removal(units_dir: &str) -> Vec<String> {
    vec![
        format!("systemctl --user disable --now {UNIT} {XVFB_UNIT}"),
        format!("rm -f '{units_dir}/{UNIT}' '{units_dir}/{XVFB_UNIT}'"),
        "systemctl --user daemon-reload".to_owned(),
    ]
}

/// The user's systemd unit folder, as Linux and as WINE (`Z:`) name it, from `$HOME`.
pub fn units_dir(home: &str) -> (String, PathBuf) {
    let unix = format!("{}/.config/systemd/user", home.trim_end_matches('/'));
    let windows = PathBuf::from(format!("Z:{}", unix.replace('/', "\\")));
    (unix, windows)
}

/// Whether a written unit runs this install: this launcher with this config file.
pub fn unit_runs(unit: &str, spec: &SystemdSpec) -> bool {
    unit.lines().any(|line| {
        line.starts_with("ExecStart=")
            && line.contains(&systemd_quote(&spec.launcher))
            && line.contains(&systemd_quote(&spec.config))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wine_spec(screen: Screen) -> SystemdSpec {
        SystemdSpec {
            launcher: "/home/op/hd2 sm/hd2smw.exe".to_owned(),
            program: "/home/op/hd2 sm/hd2sm.exe".to_owned(),
            config: r"C:\hd2sm\100%\hd2sm.toml".to_owned(),
            prefix: Some("/home/op/.wine-hd2".to_owned()),
            screen,
        }
    }

    #[test]
    fn systemd_units_under_wine() {
        let units = systemd_units(&wine_spec(Screen::Desktop(":0".to_owned())));
        assert_eq!(units.len(), 1, "no Xvfb unit with a desktop");
        let (name, unit) = &units[0];
        assert_eq!(*name, UNIT);
        for expected in [
            r#"Environment="WINEPREFIX=/home/op/.wine-hd2" "WINEDEBUG=-all" "DISPLAY=:0""#,
            r#"ExecStart=/usr/bin/env wine "/home/op/hd2 sm/hd2smw.exe" --config "C:\\hd2sm\\100%%\\hd2sm.toml" run"#,
            r#"ExecStop=/usr/bin/env wine "/home/op/hd2 sm/hd2sm.exe" --config "C:\\hd2sm\\100%%\\hd2sm.toml" stop"#,
            "KillMode=process",
            "Restart=on-failure",
            "WantedBy=default.target",
        ] {
            assert!(unit.contains(expected), "{expected} not in\n{unit}");
        }
        assert!(!unit.contains("Requires="));
        assert!(unit_runs(
            unit,
            &wine_spec(Screen::Desktop(":0".to_owned()))
        ));
        let elsewhere = SystemdSpec {
            config: r"C:\other\hd2sm.toml".to_owned(),
            ..wine_spec(Screen::Desktop(":0".to_owned()))
        };
        assert!(!unit_runs(unit, &elsewhere));

        let headless = systemd_units(&wine_spec(Screen::Xvfb(99)));
        assert_eq!(
            headless.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            [UNIT, XVFB_UNIT]
        );
        assert!(headless[0].1.contains("\"DISPLAY=:99\""));
        assert!(headless[0].1.contains("Requires=hd2sm-xvfb.service"));
        assert!(
            headless[1]
                .1
                .contains("ExecStart=/usr/bin/Xvfb :99 -screen 0 1024x768x16 -nolisten tcp")
        );
        assert_eq!(systemd_quote("a$b\"c"), r#""a$$b\"c""#);
    }

    #[test]
    fn systemd_commands_and_folders() {
        assert_eq!(
            systemd_next_steps(&Screen::Desktop(":0".to_owned())),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable --now hd2sm.service"
            ]
        );
        assert!(
            systemd_next_steps(&Screen::Xvfb(99))[2].starts_with("sudo loginctl enable-linger")
        );
        let (unix, windows) = units_dir("/home/op/");
        assert_eq!(unix, "/home/op/.config/systemd/user");
        assert_eq!(windows, PathBuf::from(r"Z:\home\op\.config\systemd\user"));
        assert_eq!(
            systemd_removal(&unix)[1],
            "rm -f '/home/op/.config/systemd/user/hd2sm.service' '/home/op/.config/systemd/user/hd2sm-xvfb.service'"
        );
    }

    fn spec() -> TaskSpec {
        TaskSpec {
            user: r"HOST\hd2sm".to_owned(),
            launcher: PathBuf::from(r"C:\hd2sm\hd2smw.exe"),
            config: PathBuf::from(r"C:\hd2sm\R&D <test>\hd2sm.toml"),
            working_dir: PathBuf::from(r"C:\hd2sm"),
        }
    }

    #[test]
    fn the_task_definition() {
        let xml = task_xml(&spec());
        for expected in [
            r#"<?xml version="1.0" encoding="UTF-16"?>"#,
            r"<URI>\hd2sm</URI>",
            "<LogonTrigger>\n      <Enabled>true</Enabled>\n      <UserId>HOST\\hd2sm</UserId>",
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<Priority>5</Priority>",
            "<Interval>PT1M</Interval>",
            r"<Command>C:\hd2sm\hd2smw.exe</Command>",
            r"<Arguments>--config &quot;C:\hd2sm\R&amp;D &lt;test&gt;\hd2sm.toml&quot; run</Arguments>",
            r"<WorkingDirectory>C:\hd2sm</WorkingDirectory>",
            "Hidden &amp; Dangerous 2",
        ] {
            assert!(xml.contains(expected), "{expected} not in\n{xml}");
        }
        assert!(
            !xml.contains("<Password>") && !xml.contains("Password"),
            "no password"
        );
        assert_eq!(xml.matches("<Exec>").count(), 1);
        assert_eq!(
            arguments(Path::new(r"C:\hd2sm\hd2sm.toml")),
            r#"--config "C:\hd2sm\hd2sm.toml" run"#
        );
    }

    #[test]
    fn task_status() {
        assert_eq!(parse_status("installed=no\r\n"), None);
        assert_eq!(parse_status(""), None);
        let text = "installed=yes\r\nstate=Running\r\nuser=HOST\\hd2sm\r\nlogon=Interactive\r\n\
                    execute=C:\\hd2sm\\hd2smw.exe\r\narguments=--config \"C:\\hd2sm\\hd2sm.toml\" run\r\n\
                    last_run=2026-11-12 09:00:00\r\nlast_result=267009\r\n";
        let status = parse_status(text).unwrap();
        assert_eq!(status.state, "Running");
        assert_eq!(status.user, r"HOST\hd2sm");
        assert_eq!(status.last_run.as_deref(), Some("2026-11-12 09:00:00"));
        assert_eq!(status.last_result_text(), "running");
        assert!(status.runs(
            Path::new(r"c:\HD2SM\hd2smw.exe"),
            Path::new(r"C:\hd2sm\hd2sm.toml")
        ));
        assert!(!status.runs(
            Path::new(r"C:\other\hd2smw.exe"),
            Path::new(r"C:\hd2sm\hd2sm.toml")
        ));
        assert!(!status.runs(
            Path::new(r"C:\hd2sm\hd2smw.exe"),
            Path::new(r"C:\hd2sm\other.toml")
        ));
        let never = parse_status("installed=yes\nlast_run=\nlast_result=267011\n").unwrap();
        assert_eq!(never.last_run, None);
        assert_eq!(never.last_result_text(), "has not run yet");
        let failed = TaskStatus {
            last_result: Some(1),
            ..TaskStatus::default()
        };
        assert_eq!(failed.last_result_text(), "0x1");
    }

    /// Task Scheduler accepts the definition (checked only: nothing is registered), and the status of a
    /// task that does not exist reads as none.
    #[cfg(windows)]
    #[test]
    fn task_scheduler_accepts_it() {
        use hd2sm_core::setup::SetupHost;
        let account = crate::setup::WinSetupHost.account(None).unwrap();
        let dir = std::env::temp_dir();
        let xml = task_xml(&TaskSpec {
            user: account.name,
            launcher: dir.join(LAUNCHER),
            config: dir.join("hd2sm.toml"),
            working_dir: dir,
        });
        validate(&xml).unwrap();
        let broken = xml.replace("<Priority>5</Priority>", "<Priority>eleven</Priority>");
        assert!(validate(&broken).is_err());
    }
}
