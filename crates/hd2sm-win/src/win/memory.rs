//! Reading the player table out of the server's memory (`docs/02-plan.md` §5.4).

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::ptr::null_mut;

use hd2sm_core::host::{HostError, PlayerTable};
use windows_sys::Win32::Foundation::{FALSE, HANDLE, HMODULE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, ReadProcessMemory, WriteProcessMemory,
};
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, VirtualProtectEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleFileNameExW, LIST_MODULES_ALL,
};

use super::util::{os_error, path_from_wide};
use crate::exe_profile::{CodePatch, PlayerLayout};

/// Load address of the process's exe module (works for a 32-bit server from 64-bit hd2sm). Modules are
/// matched by file name: the loader may report the path in another form (8.3 short names, `\\?\`) than the
/// image path, and only one module of a process can carry the exe's name. May fail while the process is
/// still starting; callers retry.
pub(crate) fn image_base(process: HANDLE, exe: &Path) -> Result<u64, HostError> {
    let exe_name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let mut modules: Vec<HMODULE> = vec![null_mut(); 1024];
    let mut needed = 0u32;
    let capacity = u32::try_from(modules.len() * size_of::<HMODULE>()).unwrap_or(u32::MAX);
    // SAFETY: `modules` holds `capacity` bytes of HMODULE slots; `needed` is a valid out pointer.
    let ok = unsafe {
        EnumProcessModulesEx(
            process,
            modules.as_mut_ptr(),
            capacity,
            &mut needed,
            LIST_MODULES_ALL,
        )
    };
    if ok == FALSE {
        return Err(os_error("EnumProcessModulesEx"));
    }
    let count = (needed as usize / size_of::<HMODULE>()).min(modules.len());
    for &module in &modules[..count] {
        let mut name = [0u16; 1024];
        // SAFETY: `name` is writable for the length passed; the call writes at most that many units.
        let len =
            unsafe { GetModuleFileNameExW(process, module, name.as_mut_ptr(), name.len() as u32) };
        let len = (len as usize).min(name.len());
        let module_name = path_from_wide(&name[..len])
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase());
        if len > 0 && module_name.is_some() && module_name == exe_name {
            return Ok(module as u64);
        }
    }
    Err(HostError::NotFound("the server's exe module".into()))
}

fn read(process: HANDLE, address: u64, buffer: &mut [u8]) -> Result<(), HostError> {
    let address = usize::try_from(address).map_err(|_| HostError::Os {
        operation: "ReadProcessMemory",
        message: format!("address {address:#x} is out of range"),
    })?;
    let mut read = 0usize;
    // SAFETY: `buffer` is writable for its length and the call writes at most that many bytes; the address
    // is in the other process and only read by the kernel.
    let ok = unsafe {
        ReadProcessMemory(
            process,
            address as *const c_void,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut read,
        )
    };
    if ok == FALSE || read != buffer.len() {
        return Err(os_error("ReadProcessMemory"));
    }
    Ok(())
}

fn read_pointer(process: HANDLE, image_base: u64, rva: u64, size: u8) -> Result<u64, HostError> {
    let at = image_base
        .checked_add(rva)
        .ok_or_else(|| HostError::NotFound("the player table pointer".into()))?;
    let mut pointer = [0u8; 8];
    read(process, at, &mut pointer[..usize::from(size)])?;
    Ok(u64::from_le_bytes(pointer))
}

/// Reads the player records. With an end pointer (the real server's growable array) only the records that
/// exist are read: memory past the end belongs to something else and can look like players. A growable
/// array can move when it grows (the real server reserves all 32 records once it hosts, so it should not),
/// so the start pointer is read again afterwards and a read that straddled a move is reported as
/// unavailable (the next read gets the new array).
pub(crate) fn read_players(
    process: HANDLE,
    image_base: u64,
    layout: &PlayerLayout,
) -> Result<PlayerTable, HostError> {
    let begin = read_pointer(process, image_base, layout.pointer_rva, layout.pointer_size)?;
    let count = match layout.end_pointer_rva {
        Some(end_rva) => {
            let end = read_pointer(process, image_base, end_rva, layout.pointer_size)?;
            if begin == 0 {
                // The array is not allocated yet (the server's constructor state, before it hosts).
                return Ok(PlayerTable::Slots(Vec::new()));
            }
            match layout.record_count(begin, end) {
                Some(count) => count,
                None => {
                    return Ok(PlayerTable::Unavailable(format!(
                        "the player table's bounds look wrong ({begin:#x}..{end:#x})"
                    )));
                }
            }
        }
        None if begin == 0 => {
            return Ok(PlayerTable::Unavailable(
                "the player table is not allocated yet".into(),
            ));
        }
        None => usize::from(layout.slots),
    };
    let mut table = vec![0u8; count * layout.stride as usize];
    if !table.is_empty() {
        read(process, begin, &mut table)?;
    }
    if layout.end_pointer_rva.is_some()
        && read_pointer(process, image_base, layout.pointer_rva, layout.pointer_size)? != begin
    {
        return Ok(PlayerTable::Unavailable(
            "the player table moved while it was read".into(),
        ));
    }
    Ok(PlayerTable::Slots(layout.parse_slots(&table)))
}

/// Whether every change of `patches` is in the process: `Some(true)` all patched, `Some(false)` all as
/// shipped, `None` anything else.
pub(crate) fn patch_state(
    process: HANDLE,
    patches: &[CodePatch],
) -> Result<Option<bool>, HostError> {
    let (mut patched, mut original) = (0, 0);
    for patch in patches {
        let mut now = vec![0u8; patch.original.len()];
        read(process, u64::from(patch.address), &mut now)?;
        if now == patch.patched {
            patched += 1;
        } else if now == patch.original {
            original += 1;
        }
    }
    Ok(if patched == patches.len() {
        Some(true)
    } else if original == patches.len() {
        Some(false)
    } else {
        None
    })
}

/// Writes `patches` into a process that has not run yet (created suspended), once every one of them has
/// found the bytes it expects, then reads them back.
pub(crate) fn apply_patches(process: HANDLE, patches: &[CodePatch]) -> Result<(), String> {
    match patch_state(process, patches).map_err(|e| e.to_string())? {
        Some(true) => return Ok(()),
        Some(false) => {}
        None => {
            return Err(
                "the server's code is not as expected there, so it was left unchanged".into(),
            );
        }
    }
    for patch in patches {
        write_code(process, patch.address, patch.patched).map_err(|e| e.to_string())?;
    }
    // SAFETY: flushes the other process's instruction cache (all of it: no base address, size 0).
    unsafe { FlushInstructionCache(process, std::ptr::null(), 0) };
    match patch_state(process, patches).map_err(|e| e.to_string())? {
        Some(true) => Ok(()),
        _ => Err("the change did not take".into()),
    }
}

fn write_code(process: HANDLE, address: u32, bytes: &[u8]) -> Result<(), HostError> {
    let address = address as usize as *const c_void;
    let mut old: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: changes the protection of the other process's pages that hold `bytes.len()` bytes at
    // `address`; `old` receives what it was.
    if unsafe {
        VirtualProtectEx(
            process,
            address,
            bytes.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        )
    } == FALSE
    {
        return Err(os_error("VirtualProtectEx"));
    }
    let mut written = 0usize;
    // SAFETY: `bytes` is readable for its length; the kernel writes them into the other process.
    let ok = unsafe {
        WriteProcessMemory(
            process,
            address,
            bytes.as_ptr().cast(),
            bytes.len(),
            &mut written,
        )
    };
    let result = if ok == FALSE || written != bytes.len() {
        Err(os_error("WriteProcessMemory"))
    } else {
        Ok(())
    };
    let mut ignored: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: as above, putting the old protection back.
    unsafe { VirtualProtectEx(process, address, bytes.len(), old, &mut ignored) };
    result
}
