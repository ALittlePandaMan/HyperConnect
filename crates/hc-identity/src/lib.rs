//! Identity and peer authentication.
//!
//! No official Xiaomi credentials, cookies, embedded certificates, or private
//! keys are read, extracted, or simulated in production. Until an officially
//! supported issuance/pairing flow is verified, `UnavailableIdentityProvider`
//! fails closed with `AuthState::Unavailable`.

use thiserror::Error;

/// Separate answers to the three distinct questions required by C03.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityEvidenceMatrix {
    pub first_pairing_requires_cloud_cert: Option<bool>,
    pub offline_reuse_after_valid_identity: Option<bool>,
    pub lan_supports_alt_authorized_pairing: Option<bool>,
}

impl IdentityEvidenceMatrix {
    /// Reflects verified evidence as of 2026-12-22: none of the three paths
    /// have been proven by authorized live Xiaomi phone interoperability yet.
    pub const CURRENT_UNVERIFIED: Self = Self {
        first_pairing_requires_cloud_cert: None,
        offline_reuse_after_valid_identity: None,
        lan_supports_alt_authorized_pairing: None,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthState {
    Unavailable { reason: String },
    PendingPairing,
    Verified { peer_label: String },
    Expired,
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdentityError {
    #[error("authentication unavailable: {0}")]
    Unavailable(String),
    #[error("identity expired")]
    Expired,
    #[error("peer verification failed: {0}")]
    VerificationFailed(String),
}

/// Pairing approval and account authorization have independent lifetimes.
pub struct PeerGrant {
    pub device_key: String,
    pub expires: std::time::Instant,
}
impl PeerGrant {
    pub fn check(&self, device_key: &str, now: std::time::Instant) -> Result<(), IdentityError> {
        if self.expires <= now {
            return Err(IdentityError::Expired);
        }
        if device_key.is_empty() || device_key != self.device_key {
            return Err(IdentityError::VerificationFailed("device mismatch".into()));
        }
        Ok(())
    }
}
pub type Operation<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, IdentityError>> + Send + 'a>>;
pub trait IdentityProvider: Send + Sync {
    /// Look up an unexpired grant issued to this provider's own account and
    /// PC identity. This must never initiate pairing or ask for confirmation.
    fn restore<'a>(&'a self, _device: &'a str) -> Operation<'a, Option<PeerGrant>> {
        Box::pin(async { Ok(None) })
    }
    fn pair<'a>(&'a self, _device: &'a str) -> Operation<'a, PeerGrant> {
        Box::pin(async { Err(IdentityError::Unavailable("未配置配对提供方".into())) })
    }
    fn verify<'a>(
        &'a self,
        grant: &'a PeerGrant,
        device: &'a str,
        credential: &'a [u8],
    ) -> Operation<'a, ()> {
        Box::pin(async move {
            grant.check(device, std::time::Instant::now())?;
            self.verify_peer_credential(credential)
        })
    }
    fn revoke<'a>(&'a self, _device: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Err(IdentityError::Unavailable("未配置设备撤销服务".into())) })
    }

    fn status(&self) -> AuthState;
    fn evidence(&self) -> IdentityEvidenceMatrix {
        IdentityEvidenceMatrix::CURRENT_UNVERIFIED
    }
    /// Validate a peer handshake payload before advancing to `PeerIdentityVerified`.
    fn verify_peer_credential(&self, credential_bytes: &[u8]) -> Result<(), IdentityError>;
}

/// Fail-closed production provider used while legal Xiaomi device-certificate
/// issuance and pairing approval remain unconfirmed.
#[derive(Debug, Default)]
pub struct UnavailableIdentityProvider;

impl IdentityProvider for UnavailableIdentityProvider {
    fn status(&self) -> AuthState {
        AuthState::Unavailable {
            reason: "尚未获得可用的官方授权身份签发/配对途径（C01–C03 未验证），已按安全策略拒绝伪造凭据或读取官方存储".into(),
        }
    }

    fn verify_peer_credential(&self, _credential_bytes: &[u8]) -> Result<(), IdentityError> {
        Err(IdentityError::Unavailable(
            "no authorized Xiaomi identity provider configured".into(),
        ))
    }
}

/// Test-only identity for isolated localhost simulation and unit tests.
/// Guarded behind `#[cfg(any(test, feature = "test-utils"))]` so it can never
/// enter production builds.
#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug)]
pub struct LocalTestOnlyIdentity {
    shared_token: Vec<u8>,
}

#[cfg(any(test, feature = "test-utils"))]
impl LocalTestOnlyIdentity {
    pub fn new(shared_token: impl Into<Vec<u8>>) -> Self {
        Self {
            shared_token: shared_token.into(),
        }
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl IdentityProvider for LocalTestOnlyIdentity {
    fn status(&self) -> AuthState {
        AuthState::Verified {
            peer_label: "LOCAL_TEST_ONLY".into(),
        }
    }

    fn verify_peer_credential(&self, credential_bytes: &[u8]) -> Result<(), IdentityError> {
        if !self.shared_token.is_empty() && credential_bytes == self.shared_token.as_slice() {
            Ok(())
        } else {
            Err(IdentityError::VerificationFailed(
                "local test credential mismatch".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_provider_fails_closed() {
        let p = UnavailableIdentityProvider;
        assert!(matches!(p.status(), AuthState::Unavailable { .. }));
        assert!(matches!(
            p.verify_peer_credential(b"anything"),
            Err(IdentityError::Unavailable(_))
        ));
    }

    #[test]
    fn test_only_provider_checks_matching_token() {
        let p = LocalTestOnlyIdentity::new(b"test-token".to_vec());
        assert!(p.verify_peer_credential(b"test-token").is_ok());
        assert!(matches!(
            p.verify_peer_credential(b"wrong"),
            Err(IdentityError::VerificationFailed(_))
        ));
    }
}
