//! Clean-room wire models for Xiaomi HyperConnect 2.0.6.644 P1 interconnect.
//!
//! Unconfirmed fields and unknown protobuf
//! tags are preserved losslessly without guessing semantics.

pub mod cast;
pub mod channel;
pub mod file_transfer;
pub mod kcp;
pub mod midrop_proto;
pub mod recent_apps;
pub mod wire;

pub use channel::{
    CHANNEL_HEADER_LEN, ChannelBusinessHeader, ChannelCompactTlv, ChannelMsgKind,
    RequestOfPeerPort, RequestOfReleasePeerPort, ResponseOfPeerPort,
};
pub use file_transfer::{
    FileInfo, FileSendCancel, FileSendCancelResponse, FileSendComplete, FileSendCompleteResponse,
    FileSendProtocol, FileSendRequestResponse, FileSendTag, MiDropFileSendRequest,
};
pub use kcp::{
    FirstSegmentDecision, KCP_HEADER_LEN, KcpCmd, KcpSegment, LYRA_KCP_CONV, MCTL_HEADER_LEN,
    MctlDisconnectNotify, validate_new_session_first_segment,
};
pub use midrop_proto::MiDropSignal;
pub use wire::{ProtoError, UnknownField, UnknownValue};
