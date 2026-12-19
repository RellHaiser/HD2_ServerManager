//! Sealing stored secrets where there is no DPAPI (`docs/02-plan.md` §4.2): the servers' join and admin
//! passwords and the users' TOTP secrets must stay recoverable, so they are encrypted, not hashed.
//!
//! ChaCha20-Poly1305 (`ring`) with a random 96-bit nonce per value and a 256-bit key kept in [`KEY_FILE`] in
//! hd2sm's data folder, made at first use, readable and writable by its owner alone (mode 600; a key file
//! others can read is refused). Like DPAPI's machine scope, whoever can read hd2sm's data folder can open
//! the secrets: the folder's mode (700, `hd2sm setup`) is what keeps other accounts out. Unlike DPAPI the
//! key can be copied: a database moved to another computer opens there with its key file, and without it
//! its secrets are lost (the passwords have to be set again).

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use hd2sm_core::secrets::{SealError, Sealer};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

/// The key's file name, in hd2sm's data folder.
pub const KEY_FILE: &str = "hd2sm.key";

const SCHEME: &str = "keyfile-chacha20poly1305-v1";
/// Bound to every sealed value, so nothing sealed with this key for another purpose opens as a secret.
const AAD: &[u8] = b"hd2sm secrets v1";
const KEY_LEN: usize = 32;

/// Seals with a key from a file; see the module documentation.
pub struct KeyFileSealer {
    key: LessSafeKey,
    random: SystemRandom,
}

impl std::fmt::Debug for KeyFileSealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyFileSealer").finish_non_exhaustive()
    }
}

impl KeyFileSealer {
    /// The sealer with the key in `path`, made there first when there is none.
    pub fn open_or_create(path: &Path) -> Result<Self, SealError> {
        let random = SystemRandom::new();
        let key = match read_key(path) {
            Ok(key) => key,
            Err(error) if error.kind() == ErrorKind::NotFound => create_key(path, &random)?,
            Err(error) => {
                return Err(SealError(format!(
                    "cannot read the key for stored secrets, {}: {error}",
                    path.display()
                )));
            }
        };
        let key = UnboundKey::new(&CHACHA20_POLY1305, &key)
            .map_err(|_| SealError("the key for stored secrets cannot be used".into()))?;
        Ok(Self {
            key: LessSafeKey::new(key),
            random,
        })
    }
}

/// The key in `path`: 64 hex digits and an optional end of line.
fn read_key(path: &Path) -> std::io::Result<[u8; KEY_LEN]> {
    let text = std::fs::read_to_string(path)?;
    check_private(path)?;
    let digits = text.trim_end_matches(['\r', '\n']);
    let damaged = || {
        std::io::Error::new(
            ErrorKind::InvalidData,
            "it is not 64 hex digits (the file is damaged; with it lost, the stored passwords have to be set again)",
        )
    };
    if digits.len() != KEY_LEN * 2 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(damaged());
    }
    let mut key = [0u8; KEY_LEN];
    for (byte, pair) in key.iter_mut().zip(digits.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| damaged())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| damaged())?;
    }
    Ok(key)
}

/// A key file others can read gives the secrets away: refused, as ssh refuses such a private key.
#[cfg(unix)]
fn check_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "other accounts can use it (mode {:o}); make it hd2sm's account's alone: chmod 600 {}",
                mode & 0o777,
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Makes a key and puts it in `path` unless another process got there first, whose key is then used.
/// Written to a file of its own and linked in, so `path` is never seen half written.
fn create_key(path: &Path, random: &SystemRandom) -> Result<[u8; KEY_LEN], SealError> {
    let failed = |what: &str, error: &dyn std::fmt::Display| {
        SealError(format!(
            "cannot {what} the key for stored secrets, {}: {error}",
            path.display()
        ))
    };
    let mut key = [0u8; KEY_LEN];
    random
        .fill(&mut key)
        .map_err(|_| SealError("no random numbers for a key".into()))?;
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let draft = draft_path(path, random);
    let written = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&draft)?;
        writeln!(file, "{hex}")?;
        file.sync_all()?;
        #[cfg(unix)]
        give_to_folder_owner(&draft);
        Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&draft);
        return Err(failed("write", &error));
    }
    let linked = std::fs::hard_link(&draft, path);
    let _ = std::fs::remove_file(&draft);
    match linked {
        Ok(()) => Ok(key),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            read_key(path).map_err(|e| failed("read", &e))
        }
        Err(error) => Err(failed("write", &error)),
    }
}

/// A key made by root (a command run as root before hd2sm's service first started) goes to the data
/// folder's owner, hd2sm's account, which has to read it. Others cannot give files away: nothing
/// changes for them.
#[cfg(unix)]
fn give_to_folder_owner(file: &Path) {
    use std::os::unix::fs::MetadataExt;
    let folder = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if let (Ok(folder), Ok(made)) = (std::fs::metadata(folder), std::fs::metadata(file))
        && folder.uid() != made.uid()
    {
        let _ = std::os::unix::fs::chown(file, Some(folder.uid()), Some(folder.gid()));
    }
}

fn draft_path(path: &Path, random: &SystemRandom) -> PathBuf {
    let mut tag = [0u8; 8];
    let _ = random.fill(&mut tag);
    let tag: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{tag}.new"));
    path.with_file_name(name)
}

impl Sealer for KeyFileSealer {
    fn scheme(&self) -> &'static str {
        SCHEME
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        let mut nonce = [0u8; NONCE_LEN];
        self.random
            .fill(&mut nonce)
            .map_err(|_| SealError("no random numbers for a nonce".into()))?;
        let mut sealed = plain.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(AAD),
                &mut sealed,
            )
            .map_err(|_| SealError("sealing failed".into()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        let refused = || {
            SealError(
                "a stored secret does not open with this key (another computer's, or the key file was \
                 replaced)"
                    .into(),
            )
        };
        if sealed.len() < NONCE_LEN + CHACHA20_POLY1305.tag_len() {
            return Err(refused());
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| refused())?;
        let mut body = body.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(AAD), &mut body)
            .map_err(|_| refused())?;
        Ok(plain.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_with_the_same_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        let sealer = KeyFileSealer::open_or_create(&path).unwrap();
        let sealed = sealer.seal(b"join password").unwrap();
        assert!(!sealed.windows(4).any(|w| w == b"join"), "not in the clear");
        assert_ne!(
            sealer.seal(b"join password").unwrap(),
            sealed,
            "a nonce per value"
        );
        assert_eq!(sealer.open(&sealed).unwrap(), b"join password");
        assert_eq!(sealer.scheme(), "keyfile-chacha20poly1305-v1");

        // Another hd2sm (a CLI command, a restart) reads the same key.
        let again = KeyFileSealer::open_or_create(&path).unwrap();
        assert_eq!(again.open(&sealed).unwrap(), b"join password");
        assert_eq!(again.open(&again.seal(b"").unwrap()).unwrap(), b"");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [KEY_FILE], "no draft left behind");
    }

    #[test]
    fn another_key_or_a_changed_value_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let one = KeyFileSealer::open_or_create(&dir.path().join("one.key")).unwrap();
        let two = KeyFileSealer::open_or_create(&dir.path().join("two.key")).unwrap();
        let sealed = one.seal(b"secret").unwrap();
        assert!(two.open(&sealed).is_err());
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(one.open(&changed).is_err());
        assert!(one.open(&sealed[..10]).is_err(), "too short");
    }

    #[test]
    fn a_damaged_key_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        write_private(&path, "not a key\n");
        let error = KeyFileSealer::open_or_create(&path).unwrap_err();
        assert!(error.0.contains("64 hex digits"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not a key\n",
            "kept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        KeyFileSealer::open_or_create(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = KeyFileSealer::open_or_create(&path).unwrap_err();
        assert!(error.0.contains("chmod 600"), "{error}");
    }

    fn write_private(path: &Path, text: &str) {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
}
