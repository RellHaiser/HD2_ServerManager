//! Starting, taking over, watching and ending the port's dedicated server on Linux, FreeBSD and macOS
//! (`docs/09-server-backends.md`).
//!
//! The port's server runs without a window: its console is standard input (one command a line) and
//! standard output. hd2sm starts it:
//!
//! - in its game folder, with the start script's switches and the management switches the backend adds;
//! - in a process group of its own, so a Ctrl+C at hd2sm's terminal, or a service stop that ends hd2sm,
//!   leaves it running for the next hd2sm to take over (as the console windows do on Windows);
//! - with standard input the named pipe [`CONSOLE_FIFO`](crate::CONSOLE_FIFO) in its game folder, opened
//!   for reading and writing: [`UnixConsole`] types lines into it, and as the server holds a writing end
//!   itself its input never ends. The next hd2sm opens the same pipe to type into a server it takes
//!   over. Where no named pipe can be made, an anonymous pipe as before, which ends with this hd2sm;
//! - with standard output and error in [`CONSOLE_LOG`](crate::CONSOLE_LOG), made anew at each launch (a
//!   pipe would end the server at its next line once hd2sm is gone).
//!
//! A server is taken over by pid, start time and executable, like on Windows; one taken over has its
//! console through the named pipe (its commands go over the management protocol anyway) and no exit
//! code. There is no player table to
//! read and no code to patch: those are the official Windows server's.

use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use hd2sm_core::console::ConsoleLine;
use hd2sm_core::host::{
    ConsoleSink, DsHost, DsProcess, ExitInfo, HostError, LaunchRequest, PlayerTable, ProcessRecord,
    ProcessSample,
};
use sysinfo::{
    Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal, System, UpdateKind,
};

use crate::{CONSOLE_FIFO, CONSOLE_LOG};

/// Why the co-op limit and the CD-key check are not changed here.
const NO_PATCHES: &str =
    "hd2sm changes that only in the code of the official Windows server, not in this one";

/// Starts and finds dedicated servers on this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnixHost;

impl UnixHost {
    pub fn new() -> Self {
        Self
    }
}

fn os_error(operation: &'static str) -> impl FnOnce(std::io::Error) -> HostError {
    move |error| HostError::Os {
        operation,
        message: error.to_string(),
    }
}

impl DsHost for UnixHost {
    type Process = UnixProcess;

    fn launch(&self, request: &LaunchRequest) -> Result<UnixProcess, HostError> {
        let exe = request.exe_path();
        if !exe.is_file() {
            return Err(HostError::NotFound(exe.display().to_string()));
        }
        // Absolute: a relative program path is taken from the parent's folder on some systems and from
        // the child's on others.
        let exe = std::fs::canonicalize(&exe).map_err(os_error("finding the server"))?;
        let system = new_system()?;
        let log = File::create(request.game_dir.join(CONSOLE_LOG))
            .map_err(os_error("creating the console log"))?;
        let errors = log
            .try_clone()
            .map_err(os_error("creating the console log"))?;
        let fifo = make_fifo(&request.game_dir.join(CONSOLE_FIFO));
        let stdin = match &fifo {
            Some(fifo) => Stdio::from(
                fifo.try_clone()
                    .map_err(os_error("opening the console's pipe"))?,
            ),
            None => Stdio::piped(),
        };
        let mut child = Command::new(&exe)
            .args(&request.args)
            .current_dir(&request.game_dir)
            .stdin(stdin)
            .stdout(log)
            .stderr(errors)
            .process_group(0)
            .spawn()
            .map_err(os_error("starting the server"))?;
        let input = fifo.or_else(|| {
            child
                .stdin
                .take()
                .map(|stdin| File::from(OwnedFd::from(stdin)))
        });
        let record = ProcessRecord {
            pid: child.id(),
            creation_time: 0,
            exe_path: exe,
        };
        let mut process = UnixProcess::new(record, Some(child), input, system);
        process.record.creation_time = process.start_time().unwrap_or(0);
        Ok(process)
    }

    fn adopt(&self, record: &ProcessRecord) -> Result<Option<UnixProcess>, HostError> {
        let input = record
            .exe_path
            .parent()
            .and_then(|game_dir| open_fifo(&game_dir.join(CONSOLE_FIFO)));
        let mut process = UnixProcess::new(record.clone(), None, input, new_system()?);
        if process.start_time() != Some(record.creation_time) {
            return Ok(None);
        }
        let kind = ProcessRefreshKind::nothing().with_exe(UpdateKind::Always);
        let Some(found) = process.refresh(kind) else {
            return Ok(None);
        };
        if found.status() == ProcessStatus::Zombie {
            return Ok(None);
        }
        let same = match found.exe().filter(|exe| !exe.as_os_str().is_empty()) {
            Some(exe) => same_path(exe, &record.exe_path),
            // Some systems do not always say (FreeBSD, for a file no longer in its name cache): the
            // process's name, which they keep cut to 15 or 19 characters, against the file's.
            None => name_matches(&found.name().to_string_lossy(), &record.exe_path),
        };
        Ok(same.then_some(process))
    }
}

/// Makes the console's named pipe afresh (only hd2sm's account may use it) and opens it for reading and
/// writing, which neither waits for the other end nor lets the server's input end; `None` if it cannot.
fn make_fifo(path: &Path) -> Option<File> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let made = Command::new("mkfifo")
        .arg("-m")
        .arg("600")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if made { open_fifo(path) } else { None }
}

/// The console's named pipe of a running server, if it is one: a pipe of this account's, not some other
/// file put in its place.
fn open_fifo(path: &Path) -> Option<File> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_fifo() || metadata.uid() != crate::access::effective_uid() {
        return None;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .ok()
}

fn new_system() -> Result<System, HostError> {
    System::new().map_err(|error| HostError::Os {
        operation: "reading the system's processes",
        message: error.to_string(),
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn name_matches(name: &str, exe: &Path) -> bool {
    let Some(file) = exe.file_name().map(|f| f.to_string_lossy()) else {
        return false;
    };
    !name.is_empty() && (file == name || (name.len() >= 15 && file.starts_with(name)))
}

/// One dedicated server process.
#[derive(Debug)]
pub struct UnixProcess {
    record: ProcessRecord,
    pid: Pid,
    /// The process, when this hd2sm started it (and must collect its exit).
    child: Option<Child>,
    /// Its standard input, when this hd2sm started it.
    input: Option<File>,
    /// Once seen ended.
    exited: Option<ExitInfo>,
    system: System,
}

impl UnixProcess {
    fn new(
        record: ProcessRecord,
        child: Option<Child>,
        input: Option<File>,
        system: System,
    ) -> Self {
        Self {
            pid: Pid::from_u32(record.pid),
            record,
            child,
            input,
            exited: None,
            system,
        }
    }

    /// The process as the system sees it now, with `kind` read; `None` once it is gone.
    fn refresh(&mut self, kind: ProcessRefreshKind) -> Option<&sysinfo::Process> {
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::Some(&[self.pid]), true, kind);
        self.system.process(self.pid)
    }

    /// When the process with this pid started, in a unit that never changes for it: on Linux the clock
    /// ticks from boot to its start (`/proc/<pid>/stat`; the seconds since 1970 move with the boot time
    /// Linux reports, which the clock's corrections shift); elsewhere the seconds since 1970 the system
    /// keeps for it.
    fn start_time(&mut self) -> Option<u64> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.record.pid)).ok()?;
            // After the name, which is in parentheses and may hold anything: the state is field 3, the
            // start time field 22.
            let fields = &stat[stat.rfind(')')? + 1..];
            fields.split_whitespace().nth(19)?.parse().ok()
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            self.refresh(ProcessRefreshKind::nothing())
                .map(sysinfo::Process::start_time)
        }
    }

    /// Whether the recorded process still runs (for one taken over, whose exit is not collected here).
    fn still_running(&mut self) -> bool {
        let started = self.record.creation_time;
        self.start_time() == Some(started)
            && self
                .refresh(ProcessRefreshKind::nothing())
                .is_some_and(|p| p.status() != ProcessStatus::Zombie)
    }
}

fn exit_info(status: ExitStatus) -> ExitInfo {
    // `None` when a signal ended it.
    ExitInfo {
        code: status.code().and_then(|code| u32::try_from(code).ok()),
    }
}

impl DsProcess for UnixProcess {
    type Console = UnixConsole;

    fn record(&self) -> &ProcessRecord {
        &self.record
    }

    fn console(&mut self) -> Result<UnixConsole, HostError> {
        if self.poll_exit().is_some() {
            return Err(HostError::Exited);
        }
        let input = self.input.as_ref().ok_or_else(|| HostError::Os {
            operation: "reaching the server's console",
            message:
                "its input was the hd2sm that started it, which has ended (an older hd2sm, or \
                      a folder where no named pipe could be made)"
                    .into(),
        })?;
        Ok(UnixConsole {
            input: input
                .try_clone()
                .map_err(os_error("reaching the server's console"))?,
        })
    }

    fn poll_exit(&mut self) -> Option<ExitInfo> {
        if self.exited.is_none() {
            self.exited = match &mut self.child {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some(exit_info(status)),
                    Ok(None) => None,
                    Err(_) => Some(ExitInfo { code: None }),
                },
                None => (!self.still_running()).then_some(ExitInfo { code: None }),
            };
            if self.exited.is_some() {
                self.input = None;
            }
        }
        self.exited
    }

    fn players(&mut self) -> Result<PlayerTable, HostError> {
        Ok(PlayerTable::Unavailable(
            "there is no player table to read in this server's memory: its players come over the \
             management protocol"
                .into(),
        ))
    }

    fn sample(&mut self) -> Result<ProcessSample, HostError> {
        if self.poll_exit().is_some() {
            return Err(HostError::Exited);
        }
        let kind = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_disk_usage()
            .with_tasks();
        let process = self.refresh(kind).ok_or(HostError::Exited)?;
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let resident = process.memory();
        let disk = process.disk_usage();
        Ok(ProcessSample {
            cpu_time: Duration::from_millis(process.accumulated_cpu_time()),
            working_set_bytes: resident,
            // (No such count here: the resident size stands in.)
            private_bytes: resident,
            handles: process.open_files().map_or(0, count),
            // (Linux only; 0 elsewhere.)
            threads: process.tasks().map_or(0, |tasks| count(tasks.len())),
            io_read_bytes: disk.total_read_bytes,
            io_write_bytes: disk.total_written_bytes,
        })
    }

    fn window_responding(&mut self) -> Option<bool> {
        None
    }

    fn udp_ports(&mut self) -> Result<Vec<u16>, HostError> {
        Err(HostError::Os {
            operation: "listing the server's UDP ports",
            message: "not done on this system (a server here says over the management protocol \
                      whether it hosts)"
                .into(),
        })
    }

    fn coop_limit_lifted(&mut self) -> Result<bool, String> {
        Err(NO_PATCHES.into())
    }

    fn cdkey_check_skipped(&mut self) -> Result<bool, String> {
        Err(NO_PATCHES.into())
    }

    fn terminate(&mut self) -> Result<(), HostError> {
        if self.poll_exit().is_some() {
            return Ok(());
        }
        if let Some(child) = &mut self.child {
            child.kill().map_err(os_error("ending the server"))?;
            return Ok(());
        }
        let Some(process) = self.refresh(ProcessRefreshKind::nothing()) else {
            return Ok(());
        };
        match process.kill_with(Signal::Kill) {
            Some(true) => Ok(()),
            _ if !self.still_running() => Ok(()),
            _ => Err(HostError::Os {
                operation: "ending the server",
                message: "the system refused the kill signal".into(),
            }),
        }
    }
}

/// Types lines into a server's standard input.
#[derive(Debug)]
pub struct UnixConsole {
    input: File,
}

impl ConsoleSink for UnixConsole {
    fn type_line(&mut self, line: &ConsoleLine) -> Result<(), HostError> {
        let mut bytes = Vec::with_capacity(line.as_str().len() + 1);
        bytes.extend_from_slice(line.as_str().as_bytes());
        bytes.push(b'\n');
        self.input
            .write_all(&bytes)
            .map_err(os_error("typing into the server's console"))
    }
}

#[cfg(test)]
mod tests;
