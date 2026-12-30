//! Clean-room Xiaomi Lyra mDNS discovery & `AppData` TLV codec.
//!
//! Discovery fields:
//! - Service name: `_lyra-mdns._udp.local` (R `962FF8`)
//! - `AppData=` TXT segmentation: up to 192 Base64 payload bytes per segment
//!   inside a single TXT RR (R `5D7575..5D76F1`, `5D7C60`)
//! - Common header: 7-byte minimum big-endian header + optional b0/b1/b2 fields
//!   + sequential T:u8 / L:u8 / V:[u8; L] TLVs (R `200AD0`, `2001A0`, `202B10`,
//!     `203130`, `202B60`, `201050`)
//! - Unconfirmed field semantics stay typed by wire layout only and retain raw bytes.

pub mod app_data;
pub mod base64;
pub mod cache;
pub mod mdns;
pub mod netif;

pub use app_data::{
    APPDATA_PREFIX, APPDATA_SEGMENT_PAYLOAD_MAX, AppDataError, AppDataHeader, AppDataTlv,
    ParsedAppData, decode_appdata, encode_appdata, join_appdata_txt_segments,
    split_appdata_txt_segments,
};
pub use base64::{Base64Error, decode_base64_strict, encode_base64_standard};
pub use cache::{
    AppDataStatus, CacheIngestStats, InstanceSnapshot, PacketOrigin, RecordLevelCache,
};
pub use mdns::{
    DNS_SD_META_SERVICE, DnsName, DnsRecord, LYRA_MDNS_SERVICE, MAX_MDNS_PACKET_BYTES,
    MDNS_GROUP_V4, MDNS_PORT, ParseError, ParsedPacket, ParsedRecordData, QueryMode, TxtEntry,
    build_ptr_query, encode_dns_name, is_valid_lyra_instance_name, parse_dns_packet,
};
pub use netif::{InterfaceKind, LocalInterface, enumerate_active_interfaces, is_eligible_ipv4};
