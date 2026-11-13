//! Accounts, elevation and file permissions for `hd2sm setup` (`crate::setup`).

use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr;

use hd2sm_core::setup::{folder_dacl, inherited_file_dacl, inherited_folder_dacl};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorOwner, GetTokenInformation,
    LookupAccountNameW, LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SID_NAME_USE, SetKernelObjectSecurity, SidTypeUser, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileInformationByHandle, GetFinalPathNameByHandleW, OPEN_EXISTING,
    READ_CONTROL, VOLUME_NAME_DOS, WRITE_DAC,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::PWSTR;

use super::util::wide;

fn last_error() -> String {
    io::Error::last_os_error().to_string()
}

/// Memory Windows allocated with `LocalAlloc` for the caller to free.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a Win32 call that allocates with LocalAlloc, and is freed once.
            unsafe { LocalFree(self.0) };
        }
    }
}

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcessToken and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// # Safety
/// `text` points to a NUL-terminated UTF-16 string.
unsafe fn from_wide_ptr(text: *const u16) -> String {
    let mut len = 0;
    // SAFETY: the string is NUL-terminated (the caller's promise), so each unit up to the NUL is readable.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

fn process_token() -> Result<Token, String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the current-process pseudo handle needs no closing; `token` receives a handle that `Token`
    // closes.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    Ok(Token(token))
}

/// Token information in a buffer aligned for the `TOKEN_*` structures.
fn token_info(token: &Token, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<u64>, String> {
    let mut needed = 0u32;
    // SAFETY: with no buffer the call only reports the size it needs into `needed`.
    unsafe { GetTokenInformation(token.0, class, ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(last_error());
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: the buffer has at least `needed` writable bytes, 8-byte aligned.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            class,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(buffer)
}

/// Whether this process runs with an administrator's full token (past UAC).
pub(crate) fn is_elevated() -> Option<bool> {
    let token = process_token().ok()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0u32;
    // SAFETY: `elevation` is a writable TOKEN_ELEVATION of the size passed.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    (ok != 0).then_some(elevation.TokenIsElevated != 0)
}

fn sid_string(sid: PSID) -> Result<String, String> {
    let mut text: PWSTR = ptr::null_mut();
    // SAFETY: `sid` is a valid SID; on success `text` is a LocalAlloc'd string that `Local` frees.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(last_error());
    }
    let _free = Local(text.cast());
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated string.
    Ok(unsafe { from_wide_ptr(text) })
}

/// `DOMAIN\name` and the kind of account.
fn sid_name(sid: PSID) -> Option<(String, SID_NAME_USE)> {
    let mut name = [0u16; 257];
    let mut domain = [0u16; 257];
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: both buffers are writable for the lengths passed (in characters); `sid` is valid.
    let ok = unsafe {
        LookupAccountSidW(
            ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    if ok == 0 {
        return None;
    }
    let name = String::from_utf16_lossy(&name[..name_len as usize]);
    let domain = String::from_utf16_lossy(&domain[..domain_len as usize]);
    let full = if domain.is_empty() {
        name
    } else {
        format!("{domain}\\{name}")
    };
    Some((full, kind))
}

/// The account running this process: `DOMAIN\name` and SID.
pub(crate) fn current_account() -> Result<(String, String), String> {
    let token = process_token()?;
    let buffer = token_info(&token, TokenUser)?;
    // SAFETY: GetTokenInformation(TokenUser) filled the aligned buffer with a TOKEN_USER whose SID points
    // into the same buffer, which lives until the end of this function.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let sid = sid_string(user.User.Sid)?;
    let name = sid_name(user.User.Sid)
        .map(|(name, _)| name)
        .unwrap_or_else(|| sid.clone());
    Ok((name, sid))
}

/// A user account by name: `DOMAIN\name` and SID. Groups are refused.
pub(crate) fn lookup_account(name: &str) -> Result<(String, String), String> {
    let account = wide(name);
    let (mut sid_len, mut domain_len) = (0u32, 0u32);
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: with no buffers the call only reports the sizes it needs.
    unsafe {
        LookupAccountNameW(
            ptr::null(),
            account.as_ptr(),
            ptr::null_mut(),
            &mut sid_len,
            ptr::null_mut(),
            &mut domain_len,
            &mut kind,
        )
    };
    if sid_len == 0 {
        return Err(format!("no account {name:?}: {}", last_error()));
    }
    let mut sid = vec![0u64; (sid_len as usize).div_ceil(8)];
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    domain_len = domain.len() as u32;
    // SAFETY: the buffers have the sizes the first call asked for (the SID buffer 8-byte aligned).
    let ok = unsafe {
        LookupAccountNameW(
            ptr::null(),
            account.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    if ok == 0 {
        return Err(format!("no account {name:?}: {}", last_error()));
    }
    if kind != SidTypeUser {
        return Err(format!("{name:?} is not a user account"));
    }
    let psid: PSID = sid.as_mut_ptr().cast();
    let text = sid_string(psid)?;
    let full = sid_name(psid)
        .map(|(full, _)| full)
        .unwrap_or_else(|| name.to_owned());
    Ok((full, text))
}

/// `DOMAIN\name` for a SID in text form.
pub(crate) fn account_name(sid: &str) -> Option<String> {
    let text = wide(sid);
    let mut psid: PSID = ptr::null_mut();
    // SAFETY: `text` is NUL-terminated; on success `psid` is LocalAlloc'd and `Local` frees it.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut psid) } == 0 {
        return None;
    }
    let _free = Local(psid);
    sid_name(psid).map(|(name, _)| name)
}

/// A file's or folder's owner SID and its DACL in SDDL.
pub(crate) fn security(path: &Path) -> Result<(Option<String>, String), String> {
    let name = wide(path);
    let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut needed = 0u32;
    // SAFETY: with no buffer the call only reports the size it needs.
    unsafe { GetFileSecurityW(name.as_ptr(), info, ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(last_error());
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: the buffer has at least `needed` writable bytes.
    let ok = unsafe {
        GetFileSecurityW(
            name.as_ptr(),
            info,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let descriptor: PSECURITY_DESCRIPTOR = buffer.as_mut_ptr().cast();
    let mut owner: PSID = ptr::null_mut();
    let mut defaulted = 0;
    // SAFETY: `descriptor` is the self-relative descriptor just read; `owner` ends up pointing into it.
    let has_owner =
        unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) } != 0;
    let owner = (has_owner && !owner.is_null())
        .then(|| sid_string(owner).ok())
        .flatten();
    Ok((owner, dacl_text(descriptor)?))
}

fn dacl_text(descriptor: PSECURITY_DESCRIPTOR) -> Result<String, String> {
    let mut text: PWSTR = ptr::null_mut();
    // SAFETY: `descriptor` is a valid security descriptor; on success `text` is LocalAlloc'd and `Local`
    // frees it.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let _free = Local(text.cast());
    // SAFETY: the call returns a NUL-terminated string.
    Ok(unsafe { from_wide_ptr(text) })
}

/// A security descriptor built from SDDL, to set as a DACL.
pub(crate) struct Dacl(Local);

impl Dacl {
    pub(crate) fn parse(sddl: &str) -> Result<Self, String> {
        let text = wide(sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `text` is NUL-terminated; on success `descriptor` is LocalAlloc'd and `Local` frees it.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("{sddl}: {}", last_error()));
        }
        Ok(Self(Local(descriptor)))
    }

    /// The DACL as Windows writes it.
    pub(crate) fn text(&self) -> Result<String, String> {
        dacl_text(self.0.0)
    }

    /// Sets this DACL on the object behind `handle`, without touching anything inside.
    fn set_on(&self, handle: &Opened) -> io::Result<()> {
        // SAFETY: the handle is open with WRITE_DAC and the descriptor is valid for the call.
        if unsafe { SetKernelObjectSecurity(handle.handle, DACL_SECURITY_INFORMATION, self.0.0) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// A file or folder opened without following a link or junction, with what Windows says about it.
struct Opened {
    handle: HANDLE,
    info: BY_HANDLE_FILE_INFORMATION,
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

impl Opened {
    fn open(path: &Path) -> io::Result<Self> {
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and outlives the call; no security attributes or template.
        // OPEN_REPARSE_POINT opens a link or junction itself, never what it points to.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // The handle is owned (and closed) by `opened` from here on, also on the error path.
        let mut opened = Self {
            handle,
            // SAFETY: plain-old-data, filled in below.
            info: unsafe { std::mem::zeroed() },
        };
        // SAFETY: the handle is open and `opened.info` is writable.
        if unsafe { GetFileInformationByHandle(opened.handle, &mut opened.info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(opened)
    }

    fn is_link(&self) -> bool {
        self.info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    fn is_dir(&self) -> bool {
        self.info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// Where the opened object really is (`\\?\C:\…`), however the path that opened it went.
    fn final_path(&self) -> io::Result<String> {
        let mut buffer = vec![0u16; 1024];
        loop {
            // SAFETY: the buffer is writable for the length passed, in characters.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    self.handle,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            if len < buffer.len() {
                return Ok(String::from_utf16_lossy(&buffer[..len]));
            }
            buffer.resize(len + 1, 0);
        }
    }
}

/// Paths compare as Windows does: case-insensitively.
fn same_place(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// What [`restrict_tree`] did.
#[derive(Debug, Default)]
pub(crate) struct TreeReport {
    pub folders: usize,
    pub files: usize,
    /// Files with more than one link, left alone.
    pub linked: usize,
    /// Links and junctions, not followed.
    pub not_followed: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// The DACL to set for one that should read back as `sddl`: `SetFileSecurityW` keeps the protected flag
/// but drops "auto-inherited" (`AI`) unless the descriptor also has "auto-inherit requested" (`AR`). With
/// it the entries read back as inherited ones, as Explorer and `icacls` expect, and new files get the
/// same list (tried on NTFS, Windows 11).
fn with_auto_inherit_request(sddl: &str) -> String {
    sddl.replacen("AI(", "ARAI(", 1)
}

/// Puts hd2sm's folder DACL on `root` and the inherited entries on every folder and single-link file
/// below it.
///
/// `setup --apply` runs this elevated over folders the hd2sm account can change, so it must not be led
/// elsewhere (security review D3): every entry is opened without following links, its link count and
/// kind are read from that handle, its real location (`GetFinalPathNameByHandleW`) must be its expected
/// place under the root, and the DACL is set on the handle. A folder swapped for a junction during the
/// walk then shows up as somewhere else, and is left alone.
pub(crate) fn restrict_tree(root: &Path, sid: &str) -> Result<TreeReport, String> {
    let top = Dacl::parse(&with_auto_inherit_request(&folder_dacl(sid)))?;
    let folder = Dacl::parse(&with_auto_inherit_request(&inherited_folder_dacl(sid)))?;
    let file = Dacl::parse(&with_auto_inherit_request(&inherited_file_dacl(sid)))?;
    let at = |e: io::Error| format!("{}: {e}", root.display());
    let opened = Opened::open(root).map_err(at)?;
    if opened.is_link() || !opened.is_dir() {
        return Err(format!(
            "{} is a link, a junction or not a folder: give the folder itself",
            root.display()
        ));
    }
    top.set_on(&opened).map_err(at)?;
    let root_place = opened.final_path().map_err(at)?;
    drop(opened);
    let mut report = TreeReport::default();
    let mut pending = vec![(root.to_path_buf(), root_place)];
    while let Some((dir, place)) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                report.failed.push((dir, error.to_string()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    report.failed.push((dir.clone(), error.to_string()));
                    continue;
                }
            };
            let path = entry.path();
            let expected = format!("{place}\\{}", entry.file_name().to_string_lossy());
            let opened = match Opened::open(&path) {
                Ok(opened) => opened,
                Err(error) => {
                    report.failed.push((path, error.to_string()));
                    continue;
                }
            };
            if opened.is_link() {
                report.not_followed += 1;
                continue;
            }
            if !opened.is_dir() && opened.info.nNumberOfLinks != 1 {
                report.linked += 1;
                continue;
            }
            match opened.final_path() {
                Ok(real) if same_place(&real, &expected) => {}
                Ok(real) => {
                    report.failed.push((
                        path,
                        format!("it is really at {real}: moved during the walk, left alone"),
                    ));
                    continue;
                }
                Err(error) => {
                    report.failed.push((path, error.to_string()));
                    continue;
                }
            }
            let dacl = if opened.is_dir() { &folder } else { &file };
            match dacl.set_on(&opened) {
                Ok(()) if opened.is_dir() => {
                    report.folders += 1;
                    pending.push((path, expected));
                }
                Ok(()) => report.files += 1,
                Err(error) => report.failed.push((path, error.to_string())),
            }
        }
    }
    Ok(report)
}
