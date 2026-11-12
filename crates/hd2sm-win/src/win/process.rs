//! Starting, re-attaching to and stopping dedicated server processes (`docs/02-plan.md` §5.1).

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::Arc;

use hd2sm_core::host::{
    DsHost, DsProcess, ExitInfo, HostError, LaunchRequest, PlayerTable, ProcessRecord,
    ProcessSample,
};
use windows_sys::Win32::Foundation::{FALSE, HANDLE, HWND, STILL_ACTIVE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_INFORMATION,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW,
    STARTF_USESHOWWINDOW, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::console::WinConsole;
use super::util::{ZERO_FILETIME, filetime, os_error, path_from_wide, same_path, wide};
use super::{memory, metrics, window};
use crate::exe_profile::{ExeProfiles, PlayerLayout, sha256_file, to_hex};

/// Starts and finds dedicated servers on this machine.
#[derive(Debug, Clone, Default)]
pub struct WinHost {
    profiles: Arc<ExeProfiles>,
}

impl WinHost {
    pub fn new(profiles: ExeProfiles) -> Self {
        Self {
            profiles: Arc::new(profiles),
        }
    }

    /// The player-table layout for this exe, or why there is none.
    fn layout_for(&self, exe: &Path) -> Result<PlayerLayout, String> {
        let hash = sha256_file(exe).map_err(|e| format!("cannot hash {}: {e}", exe.display()))?;
        match self.profiles.identify(&hash) {
            Some(profile) => profile
                .players
                .ok_or_else(|| format!("no player table is known for {}", profile.name)),
            None => Err(format!(
                "unrecognised server build (SHA-256 {}); add an exe profile to read its players",
                to_hex(&hash)
            )),
        }
    }
}

impl DsHost for WinHost {
    type Process = WinProcess;

    fn launch(&self, request: &LaunchRequest) -> Result<WinProcess, HostError> {
        let exe = request.exe_path();
        if !exe.is_file() {
            return Err(HostError::NotFound(exe.display().to_string()));
        }
        let layout = self.layout_for(&exe);
        // Before the server can start DirectPlay's helper with its game folder as working directory,
        // which would keep that folder from being rebuilt while any server runs (`directplay`).
        super::directplay::ensure_helper();
        let application = wide(&exe);
        let directory = wide(&request.game_dir);
        let mut command_line = wide(format!("\"{}\" {}", exe.display(), request.args.join(" ")));
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            // The server hides its own window once it hosts; this keeps it from flashing up first.
            wShowWindow: SW_HIDE as u16,
            ..STARTUPINFOW::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: every string is NUL-terminated and outlives the call; `command_line` is mutable as the
        // call requires; `startup` and `info` are valid for reading and writing respectively.
        let ok = unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                FALSE,
                0,
                null(),
                directory.as_ptr(),
                &startup,
                &mut info,
            )
        };
        if ok == FALSE {
            return Err(os_error("CreateProcessW"));
        }
        // SAFETY: CreateProcessW succeeded, so both handles are open and ours to close.
        let (process, _thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(info.hProcess),
                OwnedHandle::from_raw_handle(info.hThread),
            )
        };
        let record = ProcessRecord {
            pid: info.dwProcessId,
            creation_time: creation_time(raw(&process))?,
            exe_path: image_path(raw(&process)).unwrap_or(exe),
        };
        Ok(WinProcess::new(
            process,
            record,
            layout,
            request.window_title.clone(),
        ))
    }

    fn adopt(&self, record: &ProcessRecord) -> Result<Option<WinProcess>, HostError> {
        let access = PROCESS_QUERY_INFORMATION
            | PROCESS_QUERY_LIMITED_INFORMATION
            | PROCESS_VM_READ
            | PROCESS_TERMINATE
            | PROCESS_SYNCHRONIZE;
        // SAFETY: plain call; a null result (no such process, or not ours to open) is handled.
        let handle = unsafe { OpenProcess(access, FALSE, record.pid) };
        if handle.is_null() {
            return Ok(None);
        }
        // SAFETY: OpenProcess succeeded, so the handle is open and ours to close.
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        if exit_info(raw(&process)).is_some()
            || creation_time(raw(&process))? != record.creation_time
        {
            return Ok(None);
        }
        let path = image_path(raw(&process))?;
        if !same_path(&path, &record.exe_path) {
            return Ok(None);
        }
        let layout = self.layout_for(&path);
        Ok(Some(WinProcess::new(
            process,
            record.clone(),
            layout,
            String::new(),
        )))
    }
}

/// One dedicated server process.
#[derive(Debug)]
pub struct WinProcess {
    process: OwnedHandle,
    record: ProcessRecord,
    layout: Result<PlayerLayout, String>,
    /// Empty for adopted processes (their window already has a title).
    window_title: String,
    /// The console window, once found (kept as an integer so the type stays `Send`).
    window: Option<usize>,
    image_base: Option<u64>,
}

impl WinProcess {
    fn new(
        process: OwnedHandle,
        record: ProcessRecord,
        layout: Result<PlayerLayout, String>,
        window_title: String,
    ) -> Self {
        Self {
            process,
            record,
            layout,
            window_title,
            window: None,
            image_base: None,
        }
    }

    fn handle(&self) -> HANDLE {
        raw(&self.process)
    }

    fn console_window(&mut self) -> Option<HWND> {
        let known = self
            .window
            .map(|w| w as HWND)
            .filter(|&w| window::is_window(w));
        let hwnd = known.or_else(|| window::find_console_window(self.record.pid))?;
        self.window = Some(hwnd as usize);
        Some(hwnd)
    }
}

impl DsProcess for WinProcess {
    type Console = WinConsole;

    fn record(&self) -> &ProcessRecord {
        &self.record
    }

    fn console(&mut self) -> Result<WinConsole, HostError> {
        if self.poll_exit().is_some() {
            return Err(HostError::Exited);
        }
        let hwnd = self.console_window().ok_or(HostError::NoWindow)?;
        if !self.window_title.is_empty() {
            window::set_title(hwnd, &self.window_title);
        }
        Ok(WinConsole::new(hwnd))
    }

    fn poll_exit(&mut self) -> Option<ExitInfo> {
        exit_info(self.handle())
    }

    fn players(&mut self) -> Result<PlayerTable, HostError> {
        let layout = match &self.layout {
            Ok(layout) => *layout,
            Err(reason) => return Ok(PlayerTable::Unavailable(reason.clone())),
        };
        if self.poll_exit().is_some() {
            return Err(HostError::Exited);
        }
        let base = match self.image_base {
            Some(base) => base,
            None => {
                let base = memory::image_base(self.handle(), &self.record.exe_path)?;
                self.image_base = Some(base);
                base
            }
        };
        memory::read_players(self.handle(), base, &layout)
    }

    fn sample(&mut self) -> Result<ProcessSample, HostError> {
        if self.poll_exit().is_some() {
            return Err(HostError::Exited);
        }
        metrics::sample(self.handle(), self.record.pid)
    }

    fn window_responding(&mut self) -> Option<bool> {
        if self.poll_exit().is_some() {
            return None;
        }
        window::responds(self.console_window()?)
    }

    fn terminate(&mut self) -> Result<(), HostError> {
        // SAFETY: the handle is open with terminate rights for as long as `self` lives.
        let ok = unsafe { TerminateProcess(self.handle(), 1) };
        if ok == FALSE && self.poll_exit().is_none() {
            return Err(os_error("TerminateProcess"));
        }
        Ok(())
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn exit_info(process: HANDLE) -> Option<ExitInfo> {
    // SAFETY: a zero timeout only asks whether the process handle is signalled (exited).
    if unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0 {
        return None;
    }
    let mut code = 0u32;
    // SAFETY: `code` is a valid out pointer.
    let ok = unsafe { GetExitCodeProcess(process, &mut code) } != FALSE;
    Some(ExitInfo {
        code: (ok && code != STILL_ACTIVE as u32).then_some(code),
    })
}

fn creation_time(process: HANDLE) -> Result<u64, HostError> {
    let (mut created, mut exited, mut kernel, mut user) =
        (ZERO_FILETIME, ZERO_FILETIME, ZERO_FILETIME, ZERO_FILETIME);
    // SAFETY: all four are valid FILETIME out pointers.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
        == FALSE
    {
        return Err(os_error("GetProcessTimes"));
    }
    Ok(filetime(&created))
}

fn image_path(process: HANDLE) -> Result<PathBuf, HostError> {
    let mut buffer = vec![0u16; 32_768];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` holds `len` units; on success `len` is set to the length written.
    let ok = unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len)
    };
    if ok == FALSE {
        return Err(os_error("QueryFullProcessImageNameW"));
    }
    Ok(path_from_wide(&buffer[..(len as usize).min(buffer.len())]))
}
