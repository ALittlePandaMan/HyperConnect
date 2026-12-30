//! Cross-platform LAN transport layer (mDNS-SD, TCP, KCP, P-256 ECDH Auth, direct sockets).
pub mod auth;

pub mod kcp;
pub mod lan;
pub mod link;
pub mod local;
pub mod p2p_win {
    pub const DEFAULT_P2P_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(14);
}

/// Placeholder for Wi-Fi Direct group state (used on Linux P2P builds).
pub mod upgrade {
    #[derive(Clone, Debug, Default)]
    pub struct DirectGroup;

    impl DirectGroup {
        pub async fn close(&self) -> crate::Result<()> {
            Ok(())
        }
    }
}
