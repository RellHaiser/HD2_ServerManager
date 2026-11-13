//! The UDP ports a process has open, from the system's UDP table (`GetExtendedUdpTable`): how a LAN
//! server, which answers no status query, is seen hosting.

use std::ptr;

use hd2sm_core::host::HostError;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedUdpTable, MIB_UDPROW_OWNER_PID, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;

/// The IPv4 UDP ports `pid` has open, sorted, without repeats.
pub(crate) fn udp_ports(pid: u32) -> Result<Vec<u16>, HostError> {
    let mut size = 0u32;
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..4 {
        // SAFETY: the buffer has `size` writable bytes (none on the first call, which only asks for the
        // size), 8-byte aligned for the table.
        let status = unsafe {
            GetExtendedUdpTable(
                if buffer.is_empty() {
                    ptr::null_mut()
                } else {
                    buffer.as_mut_ptr().cast()
                },
                &mut size,
                0,
                u32::from(AF_INET),
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        match status {
            NO_ERROR if !buffer.is_empty() => {
                return Ok(rows(&buffer, size as usize, pid));
            }
            NO_ERROR | ERROR_INSUFFICIENT_BUFFER => {
                // Room for the table and a few more rows, as it can grow between the calls.
                buffer = vec![0u64; (size as usize + 1024).div_ceil(8)];
                size = (buffer.len() * 8) as u32;
            }
            code => {
                return Err(HostError::Os {
                    operation: "GetExtendedUdpTable",
                    message: std::io::Error::from_raw_os_error(code as i32).to_string(),
                });
            }
        }
    }
    Err(HostError::Os {
        operation: "GetExtendedUdpTable",
        message: "the table kept growing".into(),
    })
}

fn rows(buffer: &[u64], filled: usize, pid: u32) -> Vec<u16> {
    let bytes = filled.min(buffer.len() * 8);
    if bytes < 4 {
        return Vec::new();
    }
    // SAFETY: the buffer is 8-byte aligned and holds at least 4 bytes: the row count.
    let count = unsafe { *buffer.as_ptr().cast::<u32>() } as usize;
    let row_size = size_of::<MIB_UDPROW_OWNER_PID>();
    // The rows start after the count, at the row's alignment (4).
    let room = (bytes - 4) / row_size;
    let mut ports: Vec<u16> = (0..count.min(room))
        .map(|i| {
            // SAFETY: row `i` lies within the filled bytes (checked against `room`); the rows are
            // 4-byte aligned plain data.
            unsafe {
                *buffer
                    .as_ptr()
                    .cast::<u8>()
                    .add(4 + i * row_size)
                    .cast::<MIB_UDPROW_OWNER_PID>()
            }
        })
        .filter(|row| row.dwOwningPid == pid)
        // The port is in network byte order in the low 16 bits.
        .map(|row| u16::from_be(row.dwLocalPort as u16))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}
