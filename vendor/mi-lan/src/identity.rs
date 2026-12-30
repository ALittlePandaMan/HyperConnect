//! Account capabilities supplied by the owner of a non-exportable key.
use crate::Result;
pub use p256::ecdsa::VerifyingKey;
use std::sync::Arc;

/// A device's type is part of its enrollment, not a per-packet preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PcKind {
    Pc = 4,
    OtherPc = 21,
}

pub trait DeviceIdentity: Send + Sync + 'static {
    fn verified_device(&self) -> Option<[u8; 32]>;
    fn full_id(&self) -> String;
    fn account_id(&self) -> String;
    fn uid_feature(&self) -> Vec<u8>;
    fn certificate(&self) -> Vec<u8>;
    fn sign_pair(&self, points: &[u8]) -> Result<Vec<u8>>;
    fn sign_network(&self, challenge: &[u8]) -> Result<Vec<u8>>;
    fn validate_peer_certificate(
        &self,
        leaf: &[u8],
        device_type: u32,
        expected: Option<&str>,
    ) -> Result<(String, VerifyingKey)>;
    fn cache_peer_certificate(&self, leaf: &[u8], short: &str, device_type: u32) -> Result<()>;
    fn load_peer_public_key(&self, short: &str, device_type: u32) -> Result<Option<VerifyingKey>>;
}
#[derive(Clone)]
pub struct Account {
    pub(crate) device_type: u32,
    inner: Arc<dyn DeviceIdentity>,
}
impl Account {
    pub fn enrolled_pc(identity: impl DeviceIdentity, kind: PcKind) -> Self {
        Self {
            device_type: kind as u32,
            inner: Arc::new(identity),
        }
    }
    pub fn device_type(&self) -> u32 {
        self.device_type
    }
    pub fn short_id(&self) -> String {
        self.inner.full_id().chars().take(8).collect()
    }
}
impl std::ops::Deref for Account {
    type Target = dyn DeviceIdentity;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref()
    }
}
