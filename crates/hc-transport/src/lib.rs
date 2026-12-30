//! Async UDP + bounded KCP-framing & `ChannelProto` port-negotiation transport.
//!
//! Loopback integration tests use `EvidenceSource::LocalSimulation` and MUST NOT
//! be presented as live Xiaomi phone interoperability.

pub mod channel_sm;
pub mod udp_session;

pub use channel_sm::{ChannelEvent, ChannelState, PortNegotiator};
pub use udp_session::{
    DEFAULT_QUEUE_CAPACITY, MAX_UDP_DATAGRAM_BYTES, TransportError, UdpKcpSession,
};
