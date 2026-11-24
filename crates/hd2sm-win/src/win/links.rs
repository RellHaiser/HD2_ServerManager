//! File operations for instances (`crate::instances`): deleting a link without clearing the read-only
//! attribute it shares with the base, link counts, and which volume a path is on.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileDispositionInfoEx, GetFileInformationByHandle, GetVolumeInformationW, GetVolumePathNameW,
    OPEN_EXISTING, SetFileInformationByHandle,
};

use crate::instances::Volume;

/// `FILE_SUPPORTS_HARD_LINKS` (winnt.h).
const SUPPORTS_HARD_LINKS: u32 = 0x0040_0000;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn open(path: &Path, access: u32) -> io::Result<Handle> {
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call; no security attributes or template.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(Handle(handle))
    }
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    let handle = open(path, DELETE)?;
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: `info` is a valid FILE_DISPOSITION_INFO_EX of the size passed.
    let ok = unsafe {
        SetFileInformationByHandle(
            handle.0,
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        // ERROR_INVALID_PARAMETER / ERROR_NOT_SUPPORTED: Windows before 10 1809.
        if matches!(error.raw_os_error(), Some(87 | 50)) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "{error}: deleting a link to a read-only file needs Windows 10 1809 or Server 2019 or later"
                ),
            ));
        }
        return Err(error);
    }
    Ok(())
}

pub fn link_count(path: &Path) -> io::Result<u32> {
    let handle = open(path, FILE_READ_ATTRIBUTES)?;
    // SAFETY: plain-old-data out parameter.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable and the handle is open.
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

pub fn volume(path: &Path) -> io::Result<Volume> {
    let name = wide(path);
    let mut root = [0u16; 1024];
    // SAFETY: `name` is NUL-terminated; `root` is writable for its length.
    if unsafe { GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut serial = 0u32;
    let mut flags = 0u32;
    let mut fs_name = [0u16; 64];
    // SAFETY: `root` is NUL-terminated by the previous call; the out buffers are writable.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            &mut flags,
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let text = |buffer: &[u16]| {
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    };
    Ok(Volume {
        id: format!("{}#{serial:08X}", text(&root).to_lowercase()),
        // WINE never sets the flag (8.0 to 11), though Linux file systems link: there the link is tried
        // and a refused one copied (`instances::place`, 7f).
        hard_links: flags & SUPPORTS_HARD_LINKS != 0 || crate::probes::platform().is_wine(),
        file_system: Some(text(&fs_name)),
    })
}
