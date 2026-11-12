//! The admin listener's certificate (`docs/02-plan.md` §12.2).
//!
//! - **Self-signed** (the default): made on first run and kept in the data folder's `tls` folder:
//!   `self-signed.crt` (PEM, to import into a browser or OS trust store), `self-signed.key` (the private key,
//!   sealed with the store's sealer: DPAPI on Windows) and `self-signed.json` (its names and expiry). It is
//!   made again when missing or unreadable, when it expires within [`RENEW_BEFORE`], or when it does not
//!   cover the configured host names. Browsers warn about it until it is trusted; compare the SHA-256
//!   fingerprint hd2sm logs at start.
//! - **Provided files**: a PEM certificate chain and key (from a CA, win-acme, certbot …), re-read when
//!   they change.
//!
//! TLS itself is rustls with the *ring* provider: TLS 1.2 and 1.3, ALPN `h2` and `http/1.1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use hd2sm_core::secrets::Sealer;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How long a self-signed certificate is made for.
pub const SELF_SIGNED_VALID: SignedDuration = SignedDuration::from_hours(2 * 365 * 24);
/// A self-signed certificate is made again when it expires within this.
pub const RENEW_BEFORE: SignedDuration = SignedDuration::from_hours(30 * 24);

const CERT_FILE: &str = "self-signed.crt";
const KEY_FILE: &str = "self-signed.key";
const META_FILE: &str = "self-signed.json";

/// A certificate chain with its key, ready for the listener.
#[derive(Clone)]
pub struct Identity {
    pub chain_pem: String,
    key_pem: String,
    /// SHA-256 of the leaf certificate, as `AB:CD:…`.
    pub fingerprint: String,
    /// Known for self-signed certificates.
    pub not_after: Option<Timestamp>,
    pub names: Vec<String>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            .field("not_after", &self.not_after)
            .field("names", &self.names)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Meta {
    names: Vec<String>,
    not_after: Timestamp,
    /// The sealer that sealed the key.
    scheme: String,
}

/// `AB:CD:…` SHA-256 of a DER certificate, as browsers show it.
pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// The names every self-signed certificate covers, plus the configured ones: `localhost`, the loopback
/// addresses and the computer name.
pub fn self_signed_names(configured: &[String]) -> Vec<String> {
    let mut names: Vec<String> = ["localhost", "127.0.0.1", "::1"]
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
    if let Ok(computer) = std::env::var("COMPUTERNAME") {
        names.push(computer.to_lowercase());
    }
    for name in configured {
        let name = name.trim().to_lowercase();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names.dedup();
    names
}

/// The chain's leaf in DER, from PEM.
fn leaf(chain_pem: &str) -> anyhow::Result<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .next()
        .ok_or_else(|| anyhow!("no certificate in the PEM"))?
        .context("unreadable certificate PEM")
}

/// Year, month and day in UTC, as `rcgen::date_time_ymd` takes them.
fn ymd(at: Timestamp) -> (i32, u8, u8) {
    let date = at.to_zoned(TimeZone::UTC).date();
    (
        i32::from(date.year()),
        u8::try_from(date.month()).unwrap_or(1),
        u8::try_from(date.day()).unwrap_or(1),
    )
}

/// The self-signed certificate in `dir`, made (again) if needed. `true` with it when it was just made.
pub fn self_signed(
    dir: &Path,
    names: &[String],
    sealer: &dyn Sealer,
    now: Timestamp,
) -> anyhow::Result<(Identity, bool)> {
    match load_self_signed(dir, sealer) {
        Ok(identity) => {
            let fresh = identity
                .not_after
                .is_some_and(|end| end.duration_since(now) > RENEW_BEFORE);
            let covers = names.iter().all(|n| identity.names.contains(n));
            if fresh && covers {
                return Ok((identity, false));
            }
            if fresh {
                tracing::info!(
                    "the self-signed certificate lacks a configured name: making a new one"
                );
            } else {
                tracing::info!("the self-signed certificate expires soon: making a new one");
            }
        }
        Err(error) if dir.join(CERT_FILE).exists() => {
            tracing::warn!("the self-signed certificate is unusable ({error:#}): making a new one");
        }
        Err(_) => {}
    }
    let identity = make_self_signed(names, now)?;
    save_self_signed(dir, &identity, sealer)?;
    Ok((identity, true))
}

fn make_self_signed(names: &[String], now: Timestamp) -> anyhow::Result<Identity> {
    let mut params = rcgen::CertificateParams::new(names.to_vec())
        .context("a host name for the certificate is not valid")?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "hd2sm admin");
    params
        .distinguished_name
        .push(rcgen::DnType::OrganizationName, "hd2sm (self-signed)");
    let not_after = now.checked_add(SELF_SIGNED_VALID)?;
    let (y, m, d) = ymd(now.checked_sub(SignedDuration::from_hours(24))?);
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let (y, m, d) = ymd(not_after);
    params.not_after = rcgen::date_time_ymd(y, m, d);
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let key = rcgen::KeyPair::generate().context("cannot make a key")?;
    let cert = params
        .self_signed(&key)
        .context("cannot sign the certificate")?;
    Ok(Identity {
        fingerprint: fingerprint(cert.der()),
        chain_pem: cert.pem(),
        key_pem: key.serialize_pem(),
        not_after: Some(not_after),
        names: names.to_vec(),
    })
}

fn save_self_signed(dir: &Path, identity: &Identity, sealer: &dyn Sealer) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let sealed = sealer
        .seal(identity.key_pem.as_bytes())
        .context("cannot seal the private key")?;
    let meta = Meta {
        names: identity.names.clone(),
        not_after: identity.not_after.unwrap_or_default(),
        scheme: sealer.scheme().to_owned(),
    };
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).with_context(|| format!("cannot write {}", path.display()))
    };
    write(KEY_FILE, &sealed)?;
    write(META_FILE, serde_json::to_string_pretty(&meta)?.as_bytes())?;
    write(CERT_FILE, identity.chain_pem.as_bytes())
}

fn load_self_signed(dir: &Path, sealer: &dyn Sealer) -> anyhow::Result<Identity> {
    let read = |name: &str| {
        let path = dir.join(name);
        std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))
    };
    let meta: Meta = serde_json::from_slice(&read(META_FILE)?).context("unreadable metadata")?;
    if meta.scheme != sealer.scheme() {
        bail!(
            "the key is sealed with {}, not {}",
            meta.scheme,
            sealer.scheme()
        );
    }
    let key_pem = String::from_utf8(sealer.open(&read(KEY_FILE)?)?).context("unreadable key")?;
    let chain_pem = String::from_utf8(read(CERT_FILE)?).context("unreadable certificate")?;
    let identity = Identity {
        fingerprint: fingerprint(&leaf(&chain_pem)?),
        chain_pem,
        key_pem,
        not_after: Some(meta.not_after),
        names: meta.names,
    };
    server_config(&identity)?;
    Ok(identity)
}

/// The stored self-signed certificate's expiry and names, read without making or changing anything (for
/// `doctor`).
pub fn self_signed_info(dir: &Path) -> Option<(Timestamp, Vec<String>)> {
    let text = std::fs::read(dir.join(META_FILE)).ok()?;
    let meta: Meta = serde_json::from_slice(&text).ok()?;
    Some((meta.not_after, meta.names))
}

/// Where the self-signed certificate (for importing into a trust store) is.
pub fn self_signed_cert_path(dir: &Path) -> PathBuf {
    dir.join(CERT_FILE)
}

/// A provided PEM certificate chain and key.
pub fn from_files(cert: &Path, key: &Path) -> anyhow::Result<Identity> {
    let chain_pem = std::fs::read_to_string(cert)
        .with_context(|| format!("cannot read the certificate {}", cert.display()))?;
    let key_pem = std::fs::read_to_string(key)
        .with_context(|| format!("cannot read the key {}", key.display()))?;
    let identity = Identity {
        fingerprint: fingerprint(&leaf(&chain_pem)?),
        chain_pem,
        key_pem,
        not_after: None,
        names: Vec::new(),
    };
    server_config(&identity).with_context(|| {
        format!(
            "{} and {} do not work together",
            cert.display(),
            key.display()
        )
    })?;
    Ok(identity)
}

/// The rustls server configuration for an identity.
pub fn server_config(identity: &Identity) -> anyhow::Result<Arc<rustls::ServerConfig>> {
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(identity.chain_pem.as_bytes())
            .collect::<Result<_, _>>()
            .context("unreadable certificate PEM")?;
    if chain.is_empty() {
        bail!("no certificate in the PEM");
    }
    let key = PrivateKeyDer::from_pem_slice(identity.key_pem.as_bytes())
        .context("unreadable private key PEM")?;
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .context("the key does not match the certificate")?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use hd2sm_core::secrets::PlainSealer;

    use super::*;

    fn now() -> Timestamp {
        "2026-11-11T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn self_signed_certificates_are_made_once_and_renewed() {
        let dir = tempfile::tempdir().unwrap();
        let names = self_signed_names(&["hd2.example.org".into()]);
        assert!(names.contains(&"localhost".to_owned()) && names.contains(&"::1".to_owned()));
        let (first, made) = self_signed(dir.path(), &names, &PlainSealer, now()).unwrap();
        assert!(made);
        assert_eq!(first.fingerprint.len(), 32 * 3 - 1);
        assert!(first.chain_pem.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(server_config(&first).is_ok());

        let (again, made) = self_signed(dir.path(), &names, &PlainSealer, now()).unwrap();
        assert!(!made, "kept");
        assert_eq!(again.fingerprint, first.fingerprint);

        let mut more = names.clone();
        more.push("other.example.org".into());
        let (renamed, made) = self_signed(dir.path(), &more, &PlainSealer, now()).unwrap();
        assert!(made, "a new name");
        assert_ne!(renamed.fingerprint, first.fingerprint);

        let late = now()
            .checked_add(SELF_SIGNED_VALID - SignedDuration::from_hours(24))
            .unwrap();
        let (renewed, made) = self_signed(dir.path(), &more, &PlainSealer, late).unwrap();
        assert!(made, "expiring");
        assert_ne!(renewed.fingerprint, renamed.fingerprint);

        std::fs::write(dir.path().join(KEY_FILE), b"garbage").unwrap();
        let (replaced, made) = self_signed(dir.path(), &more, &PlainSealer, late).unwrap();
        assert!(made, "unreadable key");
        assert_ne!(replaced.fingerprint, renewed.fingerprint);
        let key_file = std::fs::read(dir.path().join(KEY_FILE)).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&key_file),
            replaced.key_pem,
            "PlainSealer"
        );
    }

    #[test]
    fn provided_files_must_match() {
        let dir = tempfile::tempdir().unwrap();
        let a = make_self_signed(&["a.test".into()], now()).unwrap();
        let b = make_self_signed(&["b.test".into()], now()).unwrap();
        let (cert, key, other_key) = (
            dir.path().join("a.crt"),
            dir.path().join("a.key"),
            dir.path().join("b.key"),
        );
        std::fs::write(&cert, &a.chain_pem).unwrap();
        std::fs::write(&key, &a.key_pem).unwrap();
        std::fs::write(&other_key, &b.key_pem).unwrap();
        let loaded = from_files(&cert, &key).unwrap();
        assert_eq!(loaded.fingerprint, a.fingerprint);
        assert!(from_files(&cert, &other_key).is_err(), "mismatched key");
        assert!(from_files(&dir.path().join("missing.crt"), &key).is_err());
        assert!(
            from_files(&key, &key).is_err(),
            "a key is not a certificate"
        );
    }

    #[test]
    fn fingerprints_look_like_browsers_show_them() {
        assert_eq!(
            fingerprint(b"abc"),
            "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
        );
    }
}
