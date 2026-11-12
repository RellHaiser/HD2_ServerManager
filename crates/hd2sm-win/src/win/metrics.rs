//! Per-process counters (`docs/02-plan.md` §5.5).

use std::mem::size_of;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::time::Duration;

use hd2sm_core::host::{HostError, ProcessSample};
use windows_sys::Win32::Foundation::{FALSE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetProcessHandleCount, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
};

use super::util::{ZERO_FILETIME, filetime, os_error};

pub(crate) fn sample(process: HANDLE, pid: u32) -> Result<ProcessSample, HostError> {
    let (mut created, mut exited, mut kernel, mut user) =
        (ZERO_FILETIME, ZERO_FILETIME, ZERO_FILETIME, ZERO_FILETIME);
    // SAFETY: all four are valid FILETIME out pointers.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
        == FALSE
    {
        return Err(os_error("GetProcessTimes"));
    }
    // FILETIME counts 100 ns units.
    let cpu_time = Duration::from_nanos((filetime(&kernel) + filetime(&user)).saturating_mul(100));

    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
        PrivateUsage: 0,
    };
    // SAFETY: the EX structure starts with the basic one and `cb` tells the call its real size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            process,
            (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            memory.cb,
        )
    };
    if ok == FALSE {
        return Err(os_error("GetProcessMemoryInfo"));
    }

    let mut handles = 0u32;
    // SAFETY: `handles` is a valid out pointer.
    if unsafe { GetProcessHandleCount(process, &mut handles) } == FALSE {
        return Err(os_error("GetProcessHandleCount"));
    }

    let mut io = IO_COUNTERS {
        ReadOperationCount: 0,
        WriteOperationCount: 0,
        OtherOperationCount: 0,
        ReadTransferCount: 0,
        WriteTransferCount: 0,
        OtherTransferCount: 0,
    };
    // SAFETY: `io` is a valid out pointer.
    if unsafe { GetProcessIoCounters(process, &mut io) } == FALSE {
        return Err(os_error("GetProcessIoCounters"));
    }

    Ok(ProcessSample {
        cpu_time,
        working_set_bytes: memory.WorkingSetSize as u64,
        private_bytes: memory.PrivateUsage as u64,
        handles,
        threads: thread_count(pid).unwrap_or(0),
        io_read_bytes: io.ReadTransferCount,
        io_write_bytes: io.WriteTransferCount,
    })
}

/// Thread count from a process snapshot (`None` if the snapshot fails or the process is gone).
fn thread_count(pid: u32) -> Option<u32> {
    // SAFETY: plain call; the result is checked before use.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a successful snapshot returns a handle we own and must close.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    let handle = std::os::windows::io::AsRawHandle::as_raw_handle(&snapshot);
    // SAFETY: `entry` is a valid PROCESSENTRY32W with `dwSize` set, as both calls require.
    let mut found = unsafe { Process32FirstW(handle, &mut entry) } != FALSE;
    while found {
        if entry.th32ProcessID == pid {
            return Some(entry.cntThreads);
        }
        // SAFETY: as above.
        found = unsafe { Process32NextW(handle, &mut entry) } != FALSE;
    }
    None
}
