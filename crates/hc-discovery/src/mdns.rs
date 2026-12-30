//! RFC 6762 mDNS packet parser & query builder with strict bounds validation.
//!
//! Addresses `p1-protocol-facts.md` Q01, Q03, Q04, Q09:
//! - Three distinct query modes: `Qm5353`, `Qu5353`, and `LegacyUnicastEphemeral`
//! - Raw DNS labels preserved (no lossy dot-string ambiguity)
//! - Exact RDATA length checks for known RR types (A=4, AAAA=16, PTR/SRV exact end)
//! - Compression pointer loop & forward-jump rejection
//! - Distinguishes unknown RR types from malformed known RR types

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use thiserror::Error;

pub const MDNS_GROUP_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const LYRA_MDNS_SERVICE: &str = "_lyra-mdns._udp.local";
pub const MI_CONNECT_SERVICE: &str = "_mi-connect._udp.local";
pub const DNS_SD_META_SERVICE: &str = "_services._dns-sd._udp.local";
/// Defensive cap above standard 9000-byte jumbo UDP frames.
pub const MAX_MDNS_PACKET_BYTES: usize = 9000;
pub const RR_CLASS_IN: u16 = 0x0001;
pub const RR_CLASS_FLUSH_BIT: u16 = 0x8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    /// Bound to shared UDP/5353, TX ID = 0 (RFC 6762 §18.1), QCLASS = IN (0x0001).
    Qm5353,
    /// Bound to shared UDP/5353, TX ID = 0, QCLASS = IN | QU (0x8001).
    Qu5353,
    /// Bound to an ephemeral port (!= 5353), non-zero TX ID, QCLASS = IN (legacy unicast).
    LegacyUnicastEphemeral,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DnsName {
    /// Raw labels without trailing empty root label. Preserves label boundaries.
    pub labels: Vec<Vec<u8>>,
}

impl DnsName {
    pub fn from_ascii_dotted(name: &str) -> Result<Self, &'static str> {
        let trimmed = name.trim_end_matches('.');
        if trimmed.is_empty() {
            return Ok(Self { labels: Vec::new() });
        }
        let mut labels = Vec::new();
        let mut wire_len = 1usize;
        for part in trimmed.split('.') {
            let b = part.as_bytes();
            if b.is_empty() || b.len() > 63 {
                return Err("DNS label length must be 1..=63 bytes");
            }
            wire_len += 1 + b.len();
            if wire_len > 255 {
                return Err("DNS name exceeds 255 wire bytes");
            }
            labels.push(b.to_vec());
        }
        Ok(Self { labels })
    }

    pub fn canonical_lowercase(&self) -> Self {
        Self {
            labels: self
                .labels
                .iter()
                .map(|l| l.iter().map(u8::to_ascii_lowercase).collect())
                .collect(),
        }
    }

    pub fn eq_ignore_ascii_case(&self, other: &DnsName) -> bool {
        self.labels.len() == other.labels.len()
            && self
                .labels
                .iter()
                .zip(&other.labels)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    pub fn eq_service(&self, dotted: &str) -> bool {
        DnsName::from_ascii_dotted(dotted).is_ok_and(|other| self.eq_ignore_ascii_case(&other))
    }

    /// True ONLY for a concrete `<instance>._lyra-mdns._udp.local` (4+ labels with
    /// non-empty instance prefix), NOT the bare 3-label service type.
    pub fn is_lyra_instance(&self) -> bool {
        self.labels.len() == 4
            && !self.labels[0].is_empty()
            && self.labels[1].eq_ignore_ascii_case(b"_lyra-mdns")
            && self.labels[2].eq_ignore_ascii_case(b"_udp")
            && self.labels[3].eq_ignore_ascii_case(b"local")
    }

    pub fn to_lossy_dotted(&self) -> String {
        self.labels
            .iter()
            .map(|l| String::from_utf8_lossy(l))
            .collect::<Vec<_>>()
            .join(".")
    }
}

pub fn is_valid_lyra_instance_name(name: &DnsName) -> bool {
    name.is_lyra_instance()
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("packet exceeds {MAX_MDNS_PACKET_BYTES} bytes")]
    PacketTooLarge,
    #[error("packet shorter than 12-byte DNS header")]
    PacketTooShort,
    #[error("DNS name exceeds 255 bytes")]
    NameTooLong,
    #[error("DNS name truncated")]
    NameTruncated,
    #[error("compression pointer out of bounds or forward jump")]
    CompressionPointerOutOfBounds,
    #[error("compression pointer loop detected")]
    CompressionPointerLoop,
    #[error("DNS question truncated")]
    QuestionTruncated,
    #[error("DNS record header truncated")]
    RecordTruncated,
    #[error("DNS RDATA truncated")]
    RdataTruncated,
    #[error("known RR type {rtype} has invalid RDATA length {rdlen}")]
    MalformedRecordLength { rtype: u16, rdlen: usize },
    #[error("DNS PTR/SRV RDATA contains {trailing} trailing bytes")]
    TrailingRdataBytes { trailing: usize },
    #[error("TXT entry truncated")]
    TxtTruncated,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TxtEntry {
    pub raw: Vec<u8>,
}

impl TxtEntry {
    /// RFC 6763 §6.4 key lookup (case-insensitive matching available via `key_eq_ignore_case`).
    pub fn key(&self) -> Option<&str> {
        let eq = self.raw.iter().position(|&b| b == b'=')?;
        std::str::from_utf8(&self.raw[..eq]).ok()
    }

    pub fn key_eq_ignore_case(&self, target: &str) -> bool {
        self.key().is_some_and(|k| k.eq_ignore_ascii_case(target))
    }

    pub fn value_bytes(&self) -> Option<&[u8]> {
        let eq = self.raw.iter().position(|&b| b == b'=')?;
        Some(&self.raw[eq + 1..])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParsedRecordData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ptr(DnsName),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: DnsName,
    },
    Txt(Vec<TxtEntry>),
}

impl ParsedRecordData {
    pub fn rtype_code(&self) -> u16 {
        match self {
            Self::A(_) => 1,
            Self::Ptr(_) => 12,
            Self::Txt(_) => 16,
            Self::Aaaa(_) => 28,
            Self::Srv { .. } => 33,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub name: DnsName,
    pub rtype: u16,
    /// Full RRCLASS including cache-flush bit (`0x8000`).
    pub raw_class: u16,
    pub ttl: u32,
    pub data: ParsedRecordData,
}

impl DnsRecord {
    pub fn class_no_flush(&self) -> u16 {
        self.raw_class & !RR_CLASS_FLUSH_BIT
    }

    pub fn is_cache_flush(&self) -> bool {
        (self.raw_class & RR_CLASS_FLUSH_BIT) != 0
    }

    pub fn is_in_class(&self) -> bool {
        self.class_no_flush() == RR_CLASS_IN
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPacket {
    pub tx_id: u16,
    pub is_response: bool,
    pub queries_mi_connect: bool,
    pub truncated: bool,
    pub records: Vec<DnsRecord>,
    pub skipped_unknown_types: usize,
}

pub fn encode_dns_name(name: &str, out: &mut Vec<u8>) -> Result<(), &'static str> {
    let parsed = DnsName::from_ascii_dotted(name)?;
    for label in parsed.labels {
        out.push(label.len() as u8);
        out.extend_from_slice(&label);
    }
    out.push(0);
    Ok(())
}

pub fn build_ptr_query(
    tx_id: u16,
    service: &str,
    mode: QueryMode,
) -> Result<Vec<u8>, &'static str> {
    let effective_tx = match mode {
        QueryMode::Qm5353 | QueryMode::Qu5353 => 0, // RFC 6762 §18.1
        QueryMode::LegacyUnicastEphemeral => tx_id.max(1),
    };
    let qclass: u16 = match mode {
        QueryMode::Qu5353 => RR_CLASS_IN | RR_CLASS_FLUSH_BIT, // QU bit = 0x8000
        QueryMode::Qm5353 | QueryMode::LegacyUnicastEphemeral => RR_CLASS_IN,
    };

    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&effective_tx.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    encode_dns_name(service, &mut pkt)?;
    pkt.extend_from_slice(&12u16.to_be_bytes()); // PTR
    pkt.extend_from_slice(&qclass.to_be_bytes());
    Ok(pkt)
}

pub fn read_dns_name(pkt: &[u8], start: usize) -> Result<(DnsName, usize), ParseError> {
    if start >= pkt.len() {
        return Err(ParseError::NameTruncated);
    }
    let mut off = start;
    let mut end_off = start;
    let mut jumped = false;
    let mut visited_ptrs = BTreeSet::new();
    let mut labels = Vec::new();
    let mut wire_len = 1usize;

    loop {
        if off >= pkt.len() {
            return Err(ParseError::NameTruncated);
        }
        let len = pkt[off] as usize;
        if len == 0 {
            if !jumped {
                end_off = off + 1;
            }
            return Ok((DnsName { labels }, end_off));
        }
        match len & 0xC0 {
            0xC0 => {
                if off + 1 >= pkt.len() {
                    return Err(ParseError::NameTruncated);
                }
                let ptr = ((len & 0x3F) << 8) | (pkt[off + 1] as usize);
                if ptr == off {
                    return Err(ParseError::CompressionPointerLoop);
                }
                if ptr >= pkt.len() || ptr > off {
                    return Err(ParseError::CompressionPointerOutOfBounds);
                }
                if !visited_ptrs.insert(ptr) {
                    return Err(ParseError::CompressionPointerLoop);
                }
                if !jumped {
                    end_off = off + 2;
                    jumped = true;
                }
                off = ptr;
            }
            0x00 => {
                off += 1;
                if off + len > pkt.len() {
                    return Err(ParseError::NameTruncated);
                }
                wire_len += 1 + len;
                if wire_len > 255 {
                    return Err(ParseError::NameTooLong);
                }
                labels.push(pkt[off..off + len].to_vec());
                off += len;
            }
            _ => return Err(ParseError::NameTruncated),
        }
    }
}

fn parse_txt_rdata(rdata: &[u8]) -> Result<Vec<TxtEntry>, ParseError> {
    let mut entries = Vec::new();
    let mut i = 0;
    while i < rdata.len() {
        let len = rdata[i] as usize;
        i += 1;
        if i + len > rdata.len() {
            return Err(ParseError::TxtTruncated);
        }
        entries.push(TxtEntry {
            raw: rdata[i..i + len].to_vec(),
        });
        i += len;
    }
    Ok(entries)
}

pub fn parse_dns_packet(pkt: &[u8]) -> Result<ParsedPacket, ParseError> {
    if pkt.len() > MAX_MDNS_PACKET_BYTES {
        return Err(ParseError::PacketTooLarge);
    }
    if pkt.len() < 12 {
        return Err(ParseError::PacketTooShort);
    }
    let tx_id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let is_response = (pkt[2] & 0x80) != 0;
    let truncated = (pkt[2] & 0x02) != 0;
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let nscount = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let arcount = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;

    let mut off = 12usize;
    let mut queries_mi_connect = false;
    for _ in 0..qdcount {
        let (name, next) = read_dns_name(pkt, off)?;
        off = next.checked_add(4).ok_or(ParseError::QuestionTruncated)?;
        if off > pkt.len() {
            return Err(ParseError::QuestionTruncated);
        }
        let qtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
        let class = u16::from_be_bytes([pkt[next + 2], pkt[next + 3]]);
        queries_mi_connect |= !is_response
            && matches!(qtype, 12 | 255)
            && class & !RR_CLASS_FLUSH_BIT == RR_CLASS_IN
            && name.eq_service(MI_CONNECT_SERVICE);
    }

    let total_rr = ancount.saturating_add(nscount).saturating_add(arcount);
    let mut records = Vec::new();
    let mut skipped_unknown_types = 0usize;

    for _ in 0..total_rr {
        let (name, next) = read_dns_name(pkt, off)?;
        let header_end = next.checked_add(10).ok_or(ParseError::RecordTruncated)?;
        if header_end > pkt.len() {
            return Err(ParseError::RecordTruncated);
        }
        let rtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
        let raw_class = u16::from_be_bytes([pkt[next + 2], pkt[next + 3]]);
        let ttl = u32::from_be_bytes([pkt[next + 4], pkt[next + 5], pkt[next + 6], pkt[next + 7]]);
        let rdlen = u16::from_be_bytes([pkt[next + 8], pkt[next + 9]]) as usize;
        let rdata_off = header_end;
        let rdata_end = rdata_off
            .checked_add(rdlen)
            .ok_or(ParseError::RdataTruncated)?;
        if rdata_end > pkt.len() {
            return Err(ParseError::RdataTruncated);
        }
        let rdata = &pkt[rdata_off..rdata_end];
        off = rdata_end;

        let data = match rtype {
            1 => {
                if rdlen != 4 {
                    return Err(ParseError::MalformedRecordLength { rtype, rdlen });
                }
                ParsedRecordData::A(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]))
            }
            12 => {
                let (ptr, end) = read_dns_name(pkt, rdata_off)?;
                if end != rdata_end {
                    return Err(ParseError::TrailingRdataBytes {
                        trailing: rdata_end.saturating_sub(end),
                    });
                }
                ParsedRecordData::Ptr(ptr)
            }
            16 => ParsedRecordData::Txt(parse_txt_rdata(rdata)?),
            28 => {
                if rdlen != 16 {
                    return Err(ParseError::MalformedRecordLength { rtype, rdlen });
                }
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(rdata);
                ParsedRecordData::Aaaa(Ipv6Addr::from(bytes))
            }
            33 => {
                if rdlen < 7 {
                    return Err(ParseError::MalformedRecordLength { rtype, rdlen });
                }
                let priority = u16::from_be_bytes([rdata[0], rdata[1]]);
                let weight = u16::from_be_bytes([rdata[2], rdata[3]]);
                let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                let (target, end) = read_dns_name(pkt, rdata_off + 6)?;
                if end != rdata_end {
                    return Err(ParseError::TrailingRdataBytes {
                        trailing: rdata_end.saturating_sub(end),
                    });
                }
                ParsedRecordData::Srv {
                    priority,
                    weight,
                    port,
                    target,
                }
            }
            _ => {
                skipped_unknown_types += 1;
                continue;
            }
        };

        records.push(DnsRecord {
            name,
            rtype,
            raw_class,
            ttl,
            data,
        });
    }

    Ok(ParsedPacket {
        tx_id,
        is_response,
        queries_mi_connect,
        truncated,
        records,
        skipped_unknown_types,
    })
}
