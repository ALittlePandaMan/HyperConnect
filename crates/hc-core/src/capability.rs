use serde::{Deserialize, Serialize};

/// Layered capability state for a peer device.
///
/// Discovery MUST NOT jump directly to verified, connected, or transfer-ready.
/// A peer may only advance through explicit protocol milestones backed by real
/// runtime observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PeerCapabilityState {
    ServiceDiscovered,
    DeviceInformationAvailable,
    PeerIdentityVerified,
    SessionConnected,
    ChannelReady,
    FileTransferCapable,
    TransferCompleted,
}

impl PeerCapabilityState {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ServiceDiscovered => "仅发现服务",
            Self::DeviceInformationAvailable => "已获取发现信息",
            Self::PeerIdentityVerified => "对端身份已验证",
            Self::SessionConnected => "会话已连接",
            Self::ChannelReady => "通道已就绪",
            Self::FileTransferCapable => "支持文件互传",
            Self::TransferCompleted => "传输已完成",
        }
    }

    pub fn allows_file_transfer(self) -> bool {
        self >= Self::FileTransferCapable
    }

    pub fn allows_business_session(self) -> bool {
        self >= Self::PeerIdentityVerified
    }
}

/// Origin/provenance label so simulated loopback peers are NEVER mixed into
/// real Xiaomi device lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EvidenceSource {
    /// Real LAN/system observation (remote peer, origin checked).
    RealNetwork,
    /// Origin could not be ruled out as local host (e.g., official service).
    UnverifiedLocalOrRemote,
    /// Isolated localhost/unit simulation only. Must not appear as a real device.
    LocalSimulation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MobileKind {
    Phone,
    Tablet,
}

/// High-level peer snapshot safe for UI display without leaking sensitive fields
/// to default logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRecord {
    pub internal_key: String,
    pub display_name: Option<String>,
    #[serde(default)]
    pub mobile_kind: Option<MobileKind>,
    pub state: PeerCapabilityState,
    pub source: EvidenceSource,
    pub interface_id: String,
    pub last_seen_ms: u64,
    pub mirror_available: bool,
}

impl PeerRecord {
    /// Only verified real-network peers may appear in the user-facing real device list.
    pub fn is_real_device(&self) -> bool {
        self.source == EvidenceSource::RealNetwork
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_does_not_allow_session_or_transfer() {
        assert!(!PeerCapabilityState::ServiceDiscovered.allows_business_session());
        assert!(!PeerCapabilityState::DeviceInformationAvailable.allows_file_transfer());
        assert!(PeerCapabilityState::PeerIdentityVerified.allows_business_session());
        assert!(!PeerCapabilityState::PeerIdentityVerified.allows_file_transfer());
        assert!(PeerCapabilityState::FileTransferCapable.allows_file_transfer());
    }

    #[test]
    fn simulated_peer_is_excluded_from_real_devices() {
        let sim = PeerRecord {
            internal_key: "loopback-1".into(),
            display_name: None,
            mobile_kind: None,
            state: PeerCapabilityState::FileTransferCapable,
            source: EvidenceSource::LocalSimulation,
            interface_id: "lo".into(),
            last_seen_ms: 0,
            mirror_available: false,
        };
        assert!(!sim.is_real_device());
    }
}
