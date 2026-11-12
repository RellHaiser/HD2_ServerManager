//! Sealing secrets at rest (`docs/02-plan.md` §4.2): DS join and admin passwords must stay recoverable
//! because they are typed into the server, so the store keeps them sealed with a key the host protects.
//! `hd2sm-win` provides the DPAPI sealer used in production; [`PlainSealer`] is for tests only.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct SealError(pub String);

pub trait Sealer: Send + Sync + 'static {
    /// Stored next to sealed data; data sealed by one scheme is never handed to another.
    fn scheme(&self) -> &'static str;
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError>;
}

/// Stores secrets as they are. Only for tests and throwaway development databases.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlainSealer;

impl Sealer for PlainSealer {
    fn scheme(&self) -> &'static str {
        "plain"
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        Ok(plain.to_vec())
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        Ok(sealed.to_vec())
    }
}
