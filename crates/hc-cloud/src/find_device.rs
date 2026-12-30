//! Find Device authorization-gated state model (no fake coordinates, no auto-retry
//! on side-effecting commands, no map requests without explicit authorization).

use serde::{Deserialize, Serialize};

mod reader;
mod response;

pub use reader::{
    Access, Confirmation, FindReader, FindSource, LocationCheck, LocationResult, Sound,
};
pub use response::{Battery, Device, Location};
use thiserror::Error;

/// Never include a device, location, identifier, cursor or response body.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum FindError {
    #[error("device access unavailable or revoked")]
    NoAccess,
    #[error("additional verification required")]
    Verification,
    #[error("device session expired or changed")]
    Expired,
    #[error("invalid device service response")]
    Invalid,
    #[error("device service returned an error")]
    Service,
    #[error("incomplete device list")]
    Incomplete,
    #[error("device is no longer available")]
    StaleTarget,
    #[error("requested capability unavailable")]
    Unsupported,
    #[error("device confirmation expired or superseded")]
    StaleConfirmation,
    #[error("device operation outcome unknown")]
    Uncertain,
    #[error("device request deadline reached")]
    Timeout,
}

type Result<T> = std::result::Result<T, FindError>;

/// Check the first page with the reader's owner and verification rules
/// before persisting a newly issued Find session.
pub fn validate_list_page(bytes: &[u8], owner: &str) -> Result<()> {
    response::list(bytes, owner).map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceLocationState {
    Unauthorized,
    Unavailable,
    Unverified,
    LastKnown { timestamp_ms: u64, summary: String },
    Live { timestamp_ms: u64, summary: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteAction {
    RefreshLocation,
    Ring,
    StopRing,
    EnableLostMode,
}

impl RemoteAction {
    /// Side-effecting remote operations require explicit user confirmation and
    /// must NEVER be retried automatically.
    pub fn requires_explicit_confirmation(self) -> bool {
        !matches!(self, Self::RefreshLocation)
    }

    pub fn allow_auto_retry(self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_requires_a_device_page_and_distinguishes_expiry_from_refusal() {
        let validate = |body: &str| validate_list_page(body.as_bytes(), "12345123");
        assert_eq!(validate(r#"{"code":0,"data":{"deviceList":[]}}"#), Ok(()));
        assert_eq!(validate(r#"{"code":0}"#), Err(FindError::Invalid));
        assert_eq!(validate(r#"{"code":401}"#), Err(FindError::Expired));
        assert_eq!(validate(r#"{"code":403}"#), Err(FindError::NoAccess));
        assert_eq!(validate(r#"{"code":11009}"#), Err(FindError::Verification));
    }
}
