//! Authentication building blocks (`docs/02-plan.md` §12.2): password hashing and policy, random tokens
//! and their hashes, TOTP, and login throttling. No HTTP here; the admin router uses these.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use hd2sm_store::users::Hash;
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use totp_rs::{Builder, Totp};

/// Shortest password accepted unless `[admin] min_password_length` says otherwise.
pub const PASSWORD_MIN: usize = 12;
/// The minimum can never be set below this.
pub const PASSWORD_FLOOR: usize = 8;
/// Longest password accepted (Argon2 takes any length; this bounds the work per request).
pub const PASSWORD_MAX: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PasswordError {
    #[error("a password needs at least {0} characters")]
    TooShort(usize),
    #[error("a password can have at most {PASSWORD_MAX} characters")]
    TooLong,
    #[error("the password must not be the username")]
    IsUsername,
    #[error("the password could not be hashed: {0}")]
    Hashing(String),
}

/// The minimum length in force for a configured one: at least [`PASSWORD_FLOOR`], at most
/// [`PASSWORD_MAX`].
pub fn password_min(configured: usize) -> usize {
    configured.clamp(PASSWORD_FLOOR, PASSWORD_MAX)
}

/// The password policy: length only (as NIST SP 800-63B advises), and not the username itself. `min`
/// is the configured minimum, never taken below [`PASSWORD_FLOOR`].
pub fn check_password(password: &str, username: &str, min: usize) -> Result<(), PasswordError> {
    let min = password_min(min);
    let length = password.chars().count();
    if length < min {
        return Err(PasswordError::TooShort(min));
    }
    if length > PASSWORD_MAX {
        return Err(PasswordError::TooLong);
    }
    if password.eq_ignore_ascii_case(username) {
        return Err(PasswordError::IsUsername);
    }
    Ok(())
}

/// An Argon2id PHC string with a random salt (argon2's defaults: m = 19 MiB, t = 2, p = 1, the OWASP
/// recommendation).
pub fn hash_password(password: &str) -> Result<String, PasswordError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|e| PasswordError::Hashing(e.to_string()))
}

/// Whether `password` matches the stored PHC string. A malformed hash never matches.
pub fn verify_password(hash: &str, password: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

/// Spends about as long as a real check, for unknown users and users without a password, so response
/// times do not reveal which usernames exist.
pub fn verify_password_dummy(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let hash = DUMMY.get_or_init(|| hash_password("hd2sm dummy password").unwrap_or_default());
    let _ = verify_password(hash, password);
}

/// A random secret (session id, CSRF token, one-time link token): 256 bits, as 64 hex digits.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    to_hex(&bytes)
}

/// What the store keeps of a token: its SHA-256.
pub fn token_hash(token: &str) -> Hash {
    Sha256::digest(token.as_bytes()).into()
}

/// Constant-time comparison (CSRF tokens).
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// TOTP as authenticator apps expect it: SHA-1, 6 digits, 30-second steps, one step of clock skew either
/// way (RFC 6238).
pub struct TotpKey {
    totp: Totp,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid TOTP setup: {0}")]
pub struct TotpError(String);

impl TotpKey {
    /// A new random 160-bit secret.
    pub fn generate() -> Vec<u8> {
        let mut secret = vec![0u8; 20];
        rand::fill(secret.as_mut_slice());
        secret
    }

    pub fn new(secret: Vec<u8>, username: &str, issuer: &str) -> Result<Self, TotpError> {
        let totp = Builder::new()
            .with_secret(secret)
            .with_account_name(username.replace(':', "_"))
            .with_issuer(Some(issuer.replace(':', "_")))
            .build()
            .map_err(|e| TotpError(e.to_string()))?;
        Ok(Self { totp })
    }

    /// The `otpauth://` URL an authenticator app scans (as a QR code) or imports.
    pub fn url(&self) -> Result<String, TotpError> {
        self.totp.to_url().map_err(|e| TotpError(e.to_string()))
    }

    /// The time step the code belongs to, if it is valid now (± one step). The caller records the step
    /// so the same code cannot be used twice.
    pub fn check(&self, code: &str, now: Timestamp) -> Option<i64> {
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let seconds = u64::try_from(now.as_second()).ok()?;
        self.totp
            .check(&code, seconds)
            .and_then(|step| i64::try_from(step).ok())
    }

    /// The current code (tests and first-time confirmation screens).
    pub fn code_at(&self, now: Timestamp) -> String {
        self.totp
            .generate(u64::try_from(now.as_second()).unwrap_or(0))
            .to_string()
    }
}

/// A TOTP secret as authenticator apps take it by hand: base32 without padding.
pub fn secret_to_base32(secret: &[u8]) -> String {
    totp_rs::Secret::new(secret.to_vec().into_boxed_slice()).to_base32()
}

/// The secret from its base32 text (spaces, case and padding ignored).
pub fn secret_from_base32(text: &str) -> Option<Vec<u8>> {
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .collect::<String>()
        .to_ascii_uppercase();
    totp_rs::Secret::try_from_base32(cleaned)
        .ok()
        .map(|secret| secret.as_bytes().to_vec())
}

/// Failed-login throttling, per key (an IP address and a username are throttled separately). After
/// [`LoginThrottle::FREE_ATTEMPTS`] failures within the window, each further failure doubles a lockout,
/// from one minute up to an hour. The count is kept for [`LoginThrottle::FORGET`] after the last failure,
/// so a lockout running out does not give the free attempts back (security review A4). A success clears
/// the key. Kept in memory: a restart forgets it.
#[derive(Debug, Default)]
pub struct LoginThrottle {
    entries: Mutex<HashMap<String, Entry>>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    window_start: Timestamp,
    locked_until: Option<Timestamp>,
    last_failure: Timestamp,
}

impl LoginThrottle {
    pub const FREE_ATTEMPTS: u32 = 5;
    pub const WINDOW: Duration = Duration::from_secs(15 * 60);
    pub const FIRST_LOCKOUT: Duration = Duration::from_secs(60);
    pub const MAX_LOCKOUT: Duration = Duration::from_secs(60 * 60);
    pub const FORGET: Duration = Duration::from_secs(24 * 60 * 60);

    /// `Err(wait)` while the key is locked out.
    pub fn check(&self, key: &str, now: Timestamp) -> Result<(), Duration> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match entries.get(key).and_then(|e| e.locked_until) {
            Some(until) if until > now => {
                Err(Duration::try_from(until.duration_since(now)).unwrap_or_default())
            }
            _ => Ok(()),
        }
    }

    pub fn failed(&self, key: &str, now: Timestamp) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = SignedDuration::try_from(Self::WINDOW).unwrap_or(SignedDuration::ZERO);
        let entry = entries.entry(key.to_owned()).or_insert(Entry {
            failures: 0,
            window_start: now,
            locked_until: None,
            last_failure: now,
        });
        if entry.locked_until.is_none() && now.duration_since(entry.window_start) > window {
            *entry = Entry {
                failures: 0,
                window_start: now,
                locked_until: None,
                last_failure: now,
            };
        }
        entry.failures += 1;
        entry.last_failure = now;
        if entry.failures > Self::FREE_ATTEMPTS {
            let doublings = (entry.failures - Self::FREE_ATTEMPTS - 1).min(16);
            let lockout = Self::FIRST_LOCKOUT
                .saturating_mul(1 << doublings)
                .min(Self::MAX_LOCKOUT);
            entry.locked_until = now
                .checked_add(SignedDuration::try_from(lockout).unwrap_or_default())
                .ok();
        }
    }

    pub fn succeeded(&self, key: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }

    /// Drops entries with nothing left to remember (call now and then): a key that was never locked once
    /// its window is over, any key a day after its last failure.
    pub fn prune(&self, now: Timestamp) {
        let window = SignedDuration::try_from(Self::WINDOW).unwrap_or(SignedDuration::ZERO);
        let forget = SignedDuration::try_from(Self::FORGET).unwrap_or(SignedDuration::ZERO);
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, e| match e.locked_until {
                Some(_) => now.duration_since(e.last_failure) <= forget,
                None => now.duration_since(e.window_start) <= window,
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).unwrap()
    }

    #[test]
    fn password_policy_and_hashing() {
        assert_eq!(
            check_password("short", "alice", PASSWORD_MIN),
            Err(PasswordError::TooShort(12))
        );
        assert_eq!(
            check_password(&"x".repeat(129), "alice", PASSWORD_MIN),
            Err(PasswordError::TooLong)
        );
        assert_eq!(
            check_password("AliceAliceAl", "alicealiceal", PASSWORD_MIN),
            Err(PasswordError::IsUsername)
        );
        assert_eq!(
            check_password("correct horse battery", "alice", PASSWORD_MIN),
            Ok(())
        );
        // A configured minimum: 8 at the lowest, whatever is asked.
        assert_eq!(check_password("eightchr", "alice", 8), Ok(()));
        assert_eq!(
            check_password("sevench", "alice", 4),
            Err(PasswordError::TooShort(8))
        );
        assert_eq!(
            check_password("fifteen-chars-x", "alice", 16),
            Err(PasswordError::TooShort(16))
        );
        assert_eq!(password_min(0), 8);
        assert_eq!(password_min(20), 20);
        assert_eq!(password_min(1000), PASSWORD_MAX);

        let hash = hash_password("correct horse battery").unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(verify_password(&hash, "correct horse battery"));
        assert!(!verify_password(&hash, "correct horse batterY"));
        assert!(!verify_password("not a hash", "anything"));
        assert_ne!(
            hash,
            hash_password("correct horse battery").unwrap(),
            "salted"
        );
        verify_password_dummy("whatever");
    }

    #[test]
    fn tokens_are_random_and_hashed() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert_eq!(token_hash(&a), token_hash(&a));
        assert_ne!(token_hash(&a), token_hash(&b));
        assert!(same_secret(&a, &a.clone()));
        assert!(!same_secret(&a, &b));
        assert!(!same_secret(&a, &a[..63]));
    }

    #[test]
    fn totp_matches_rfc_6238_and_reports_the_step() {
        // RFC 6238 appendix B, SHA-1 secret "12345678901234567890": at 59 s the 8-digit code is 94287082,
        // so the 6-digit code is 287082 (step 1).
        let key = TotpKey::new(b"12345678901234567890".to_vec(), "alice", "hd2sm").unwrap();
        let at = Timestamp::from_second(59).unwrap();
        assert_eq!(key.code_at(at), "287082");
        assert_eq!(key.check("287082", at), Some(1));
        assert_eq!(key.check(" 287 082 ", at), Some(1), "spaces are ignored");
        assert_eq!(
            key.check("287082", Timestamp::from_second(59 + 30).unwrap()),
            Some(1),
            "one step late"
        );
        assert_eq!(
            key.check("287082", Timestamp::from_second(59 + 90).unwrap()),
            None
        );
        assert_eq!(key.check("28708", at), None);
        assert_eq!(key.check("abcdef", at), None);
        assert!(
            key.url()
                .unwrap()
                .starts_with("otpauth://totp/hd2sm:alice?secret=")
        );
        assert_eq!(TotpKey::generate().len(), 20);

        let secret = TotpKey::generate();
        let text = secret_to_base32(&secret);
        assert_eq!(text.len(), 32);
        assert_eq!(secret_from_base32(&text), Some(secret.clone()));
        assert_eq!(
            secret_from_base32(&format!(" {} ", text.to_lowercase())),
            Some(secret)
        );
        assert_eq!(secret_from_base32("not base32!"), None);
    }

    #[test]
    fn throttling_locks_out_and_backs_off() {
        let throttle = LoginThrottle::default();
        for i in 0..5 {
            assert!(throttle.check("ip:192.0.2.1", t(i)).is_ok());
            throttle.failed("ip:192.0.2.1", t(i));
        }
        assert!(
            throttle.check("ip:192.0.2.1", t(5)).is_ok(),
            "five free attempts"
        );
        throttle.failed("ip:192.0.2.1", t(5));
        assert_eq!(
            throttle.check("ip:192.0.2.1", t(6)),
            Err(Duration::from_secs(59))
        );
        assert!(throttle.check("ip:192.0.2.1", t(65)).is_ok());
        throttle.failed("ip:192.0.2.1", t(65));
        assert_eq!(
            throttle.check("ip:192.0.2.1", t(65)),
            Err(Duration::from_secs(120)),
            "doubles"
        );
        assert!(
            throttle.check("user:alice", t(65)).is_ok(),
            "keys are separate"
        );

        throttle.succeeded("ip:192.0.2.1");
        assert!(throttle.check("ip:192.0.2.1", t(66)).is_ok());

        // Failures spread beyond the window start over.
        let throttle = LoginThrottle::default();
        for i in 0..5 {
            throttle.failed("user:bob", t(i * 300));
        }
        throttle.failed("user:bob", t(5 * 300));
        assert!(throttle.check("user:bob", t(5 * 300)).is_ok());
        throttle.prune(t(10_000));
        assert!(throttle.entries.lock().unwrap().is_empty());

        // A lockout running out does not give the free attempts back until a day has passed.
        let throttle = LoginThrottle::default();
        for i in 0..6 {
            throttle.failed("user:carol", t(i));
        }
        throttle.prune(t(3600));
        assert!(
            throttle.check("user:carol", t(3600)).is_ok(),
            "the lockout ran out"
        );
        throttle.failed("user:carol", t(3600));
        assert_eq!(
            throttle.check("user:carol", t(3600)),
            Err(Duration::from_secs(120)),
            "still escalating"
        );
        throttle.prune(t(3600 + 86_401));
        assert!(throttle.entries.lock().unwrap().is_empty());
    }
}
