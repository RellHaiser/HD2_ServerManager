//! Sealing secrets with Windows DPAPI (`docs/02-plan.md` §4.2).
//!
//! Machine scope: any account on this machine can open the data, so a CLI run by an administrator and the
//! service account read the same database; the database file's ACL is what keeps other accounts out. An
//! application-specific entropy value stops other programs' DPAPI calls from opening hd2sm's data by
//! accident. Data sealed here cannot be opened on another machine.

use std::ptr::{null, null_mut};

use hd2sm_core::secrets::{SealError, Sealer};
use windows_sys::Win32::Foundation::{FALSE, LocalFree};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};

const ENTROPY: &[u8] = b"hd2sm secrets v1";

#[derive(Debug, Clone, Copy, Default)]
pub struct DpapiSealer;

fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB, SealError> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| SealError("secret too large".into()))?,
        // DPAPI only reads input blobs.
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Copies a DPAPI output blob and frees it.
fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let data = if output.pbData.is_null() {
        Vec::new()
    } else {
        // SAFETY: on success DPAPI returns `cbData` readable bytes at `pbData`.
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    // SAFETY: the buffer was allocated by DPAPI with LocalAlloc and is not used after this.
    unsafe { LocalFree(output.pbData.cast()) };
    data
}

impl Sealer for DpapiSealer {
    fn scheme(&self) -> &'static str {
        "dpapi-machine"
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        let input = blob(plain)?;
        let entropy = blob(ENTROPY)?;
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: the input blobs point to live slices; `output` receives a LocalAlloc'd buffer that `take`
        // frees; no prompt is shown (UI_FORBIDDEN).
        let ok = unsafe {
            CryptProtectData(
                &input,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == FALSE {
            return Err(SealError(format!(
                "CryptProtectData failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(take(output))
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        let input = blob(sealed)?;
        let entropy = blob(ENTROPY)?;
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: as in `seal`; the description out-pointer is not requested.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == FALSE {
            return Err(SealError(format!(
                "CryptUnprotectData failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(take(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens() {
        let sealer = DpapiSealer;
        let sealed = sealer.seal(b"hunter2").unwrap();
        assert!(
            !sealed.windows(7).any(|w| w == b"hunter2"),
            "not stored in clear"
        );
        assert_eq!(sealer.open(&sealed).unwrap(), b"hunter2");
        assert_eq!(sealer.open(&sealer.seal(b"").unwrap()).unwrap(), b"");
    }

    #[test]
    fn tampered_data_does_not_open() {
        let sealer = DpapiSealer;
        let mut sealed = sealer.seal(b"secret").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;
        assert!(sealer.open(&sealed).is_err());
        assert!(sealer.open(b"not dpapi").is_err());
    }
}
