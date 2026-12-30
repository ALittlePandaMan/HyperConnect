//! Windows `AppData` TXT segmentation and binary header/TLV codec.
//!
//! AppData layout:
//! - `AppData=` prefix (8 B) + up to 192 Base64 bytes per TXT entry
//! - Common header (min 7 B):
//!   - `[0..2]` `flags` (u16 BE); low 3 bits select optional fields:
//!     - bit0: `opt_field_b0` (u16 BE, 2 B)
//!     - bit1: `opt_field_b1` (u16 BE, 2 B)
//!     - bit2: `opt_field_b2` (u24 BE, 3 B)
//!     - bit3: observed paired with TLV `T=2` (`flag_bit3_for_t2`)
//!   - `[2]` `byte2_raw` (u8; device-type candidate, enum unconfirmed)
//!   - `[3..7]` `field_u32_be` (u32 BE; identifier meaning unconfirmed)
//! - Remaining bytes: consecutive `T: u8, L: u8, V: [u8; L]` TLVs.
//!   All unconfirmed business meanings are left unnamed and raw bytes retained.

use thiserror::Error;

use crate::base64::{Base64Error, decode_base64_strict, encode_base64_standard};
use crate::mdns::TxtEntry;

pub const APPDATA_PREFIX: &str = "AppData=";
/// Windows `micont_rtm.dll` R `5D7575..5D76F1`: `200 - len("AppData=") == 192`.
pub const APPDATA_SEGMENT_PAYLOAD_MAX: usize = 192;
/// Defensive upper bound for concatenated Base64 payload within a single TXT RR.
pub const MAX_APPDATA_B64_LEN: usize = 4096;
/// Defensive upper bound for TLV count inside one AppData record.
pub const MAX_APPDATA_TLVS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppDataError {
    #[error("AppData base64 exceeds {MAX_APPDATA_B64_LEN} bytes")]
    LogicalPayloadTooLarge,
    #[error("AppData base64 decode failed: {0}")]
    InvalidBase64(#[from] Base64Error),
    #[error("AppData header truncated: expected at least {expected} bytes, got {actual}")]
    HeaderTruncated { expected: usize, actual: usize },
    #[error("AppData TLV truncated at offset {offset}")]
    TlvTruncated { offset: usize },
    #[error("AppData TLV count exceeds {MAX_APPDATA_TLVS}")]
    TooManyTlvs,
    #[error("AppData TLV T={tag} invalid value length {len}: {reason}")]
    InvalidTlvLength {
        tag: u8,
        len: usize,
        reason: &'static str,
    },
    #[error("AppData TLV T=2 byte length {len} exceeds u8")]
    ValueTooLong { len: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDataHeader {
    pub flags: u16,
    /// Raw byte at offset 2 (device-type candidate; enum values unconfirmed).
    pub byte2_raw: u8,
    /// Raw big-endian u32 at offset 3..7 (identifier meaning unconfirmed).
    pub field_u32_be: u32,
    /// Present iff `flags & 0x0001 != 0` (meaning unconfirmed).
    pub opt_b0: Option<u16>,
    /// Present iff `flags & 0x0002 != 0` (meaning unconfirmed).
    pub opt_b1: Option<u16>,
    /// Present iff `flags & 0x0004 != 0` (u24 big-endian, meaning unconfirmed).
    pub opt_b2: Option<[u8; 3]>,
}

impl AppDataHeader {
    pub fn has_bit3(&self) -> bool {
        (self.flags & 0x0008) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppDataTlv {
    /// T=0 (R `201050`): bitmask-driven compact structure; raw bytes preserved.
    Mask0 { raw: Vec<u8> },
    /// T=1 (R `2001A0`, `202B60`): 0..=4 B big-endian service-bitmap candidate.
    BitsU32 { value: u32, width: u8 },
    /// T=2 (R `2001A0`): non-empty raw byte string (name candidate; UTF-8 not mandated).
    NameCandidate { raw: Vec<u8> },
    /// T=3 (R `2001A0`, `202B60`): 0..=8 B big-endian service-bitmap candidate.
    BitsU64 { value: u64, width: u8 },
    /// T=10 (R `202B10`): optional BE u16 port candidate when `raw[0] & 0x01 != 0`.
    PortCandidate { port: Option<u16>, raw: Vec<u8> },
    /// Any other TLV type (T > 30 routes to service-data handler per R `203130 -> 202B60`).
    Raw { tag: u8, value: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAppData {
    pub header: AppDataHeader,
    pub tlvs: Vec<AppDataTlv>,
}

impl ParsedAppData {
    /// Advertised capability only. Never use a multicast record as authorization.
    pub fn advertises_sharing(&self) -> bool {
        let mut fields = self.tlvs.iter().filter_map(|item| match item {
            AppDataTlv::BitsU32 { value, .. } => Some(*value),
            _ => None,
        });
        fields.next().is_some_and(|n| n & 0x80 != 0) && fields.next().is_none()
    }

    pub fn share_port(&self) -> Option<u16> {
        let mut fields = self.tlvs.iter().filter_map(|item| match item {
            AppDataTlv::PortCandidate { port, .. } => Some(*port),
            _ => None,
        });
        let port = fields.next()??;
        (self.advertises_sharing() && port >= 1024 && port != 5353 && fields.next().is_none())
            .then_some(port)
    }

    pub fn port_candidate(&self) -> Option<u16> {
        self.tlvs.iter().find_map(|t| match t {
            AppDataTlv::PortCandidate { port, .. } => *port,
            _ => None,
        })
    }

    pub fn raw_name_candidate(&self) -> Option<&[u8]> {
        self.tlvs.iter().find_map(|t| match t {
            AppDataTlv::NameCandidate { raw } => Some(raw.as_slice()),
            _ => None,
        })
    }
}

/// Concatenate ordered `AppData=` segments from a SINGLE TXT RR only.
/// Returns `Ok(None)` if no `AppData=` segment is present in this TXT RR.
pub fn join_appdata_txt_segments(
    entries: &[TxtEntry],
) -> Result<Option<(usize, String)>, AppDataError> {
    let mut seg_count = 0usize;
    let mut combined = Vec::new();
    for entry in entries {
        if let Some(rest) = entry.raw.strip_prefix(APPDATA_PREFIX.as_bytes()) {
            seg_count += 1;
            if combined.len().saturating_add(rest.len()) > MAX_APPDATA_B64_LEN {
                return Err(AppDataError::LogicalPayloadTooLarge);
            }
            combined.extend_from_slice(rest);
        }
    }
    if seg_count == 0 {
        return Ok(None);
    }
    let b64 = String::from_utf8(combined).map_err(|e| {
        let idx = e.utf8_error().valid_up_to();
        let byte = e.into_bytes().get(idx).copied().unwrap_or(0);
        AppDataError::InvalidBase64(Base64Error::InvalidCharacter { index: idx, byte })
    })?;
    Ok(Some((seg_count, b64)))
}

/// Split encoded Base64 bytes into ordered `AppData=` TXT entries with at most
/// 192 encoded bytes per segment (matching Windows R `5D7575..5D76F1`).
pub fn split_appdata_txt_segments(raw_binary: &[u8]) -> Result<Vec<TxtEntry>, AppDataError> {
    let b64 = encode_base64_standard(raw_binary);
    if b64.len() > MAX_APPDATA_B64_LEN {
        return Err(AppDataError::LogicalPayloadTooLarge);
    }
    if b64.is_empty() {
        return Ok(vec![TxtEntry {
            raw: APPDATA_PREFIX.as_bytes().to_vec(),
        }]);
    }
    Ok(b64
        .as_bytes()
        .chunks(APPDATA_SEGMENT_PAYLOAD_MAX)
        .map(|chunk| {
            let mut raw = Vec::with_capacity(APPDATA_PREFIX.len() + chunk.len());
            raw.extend_from_slice(APPDATA_PREFIX.as_bytes());
            raw.extend_from_slice(chunk);
            TxtEntry { raw }
        })
        .collect())
}

fn validate_t0_mask(val: &[u8]) -> Result<(), AppDataError> {
    if val.is_empty() {
        return Err(AppDataError::InvalidTlvLength {
            tag: 0,
            len: 0,
            reason: "T=0 requires mask byte",
        });
    }
    let m0 = val[0];
    let mut need = 1usize;
    if m0 & 0x01 != 0 {
        need += 1;
    }
    if m0 & 0x02 != 0 {
        need += 1;
    }
    if m0 & 0x04 != 0 {
        need += 1;
    }
    if m0 & 0x08 != 0 {
        need += 2;
    }
    if m0 & 0x10 != 0 {
        need += 1;
    }
    if m0 & 0x40 != 0 {
        need += 1;
    }
    if m0 & 0x80 != 0 {
        if val.len() <= need {
            return Err(AppDataError::InvalidTlvLength {
                tag: 0,
                len: val.len(),
                reason: "T=0 bit7 set without secondary mask byte",
            });
        }
        let m1 = val[need];
        need += 1;
        if (m1 & 0x03) != 0 {
            need += 1;
        }
        if (m1 & 0x04) != 0 {
            need += 1;
        }
    }
    if val.len() < need {
        return Err(AppDataError::InvalidTlvLength {
            tag: 0,
            len: val.len(),
            reason: "T=0 truncated relative to mask bits",
        });
    }
    Ok(())
}

pub fn decode_appdata(raw: &[u8]) -> Result<ParsedAppData, AppDataError> {
    if raw.len() < 7 {
        return Err(AppDataError::HeaderTruncated {
            expected: 7,
            actual: raw.len(),
        });
    }
    let flags = u16::from_be_bytes([raw[0], raw[1]]);
    let byte2_raw = raw[2];
    let field_u32_be = u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]);
    let mut off = 7usize;

    let opt_b0 = if flags & 0x0001 != 0 {
        if raw.len() < off + 2 {
            return Err(AppDataError::HeaderTruncated {
                expected: off + 2,
                actual: raw.len(),
            });
        }
        let v = u16::from_be_bytes([raw[off], raw[off + 1]]);
        off += 2;
        Some(v)
    } else {
        None
    };

    let opt_b1 = if flags & 0x0002 != 0 {
        if raw.len() < off + 2 {
            return Err(AppDataError::HeaderTruncated {
                expected: off + 2,
                actual: raw.len(),
            });
        }
        let v = u16::from_be_bytes([raw[off], raw[off + 1]]);
        off += 2;
        Some(v)
    } else {
        None
    };

    let opt_b2 = if flags & 0x0004 != 0 {
        if raw.len() < off + 3 {
            return Err(AppDataError::HeaderTruncated {
                expected: off + 3,
                actual: raw.len(),
            });
        }
        let v = [raw[off], raw[off + 1], raw[off + 2]];
        off += 3;
        Some(v)
    } else {
        None
    };

    let mut tlvs = Vec::new();
    while off < raw.len() {
        if tlvs.len() >= MAX_APPDATA_TLVS {
            return Err(AppDataError::TooManyTlvs);
        }
        if off + 2 > raw.len() {
            return Err(AppDataError::TlvTruncated { offset: off });
        }
        let tag = raw[off];
        let len = raw[off + 1] as usize;
        let val_start = off + 2;
        let val_end = val_start
            .checked_add(len)
            .ok_or(AppDataError::TlvTruncated { offset: off })?;
        if val_end > raw.len() {
            return Err(AppDataError::TlvTruncated { offset: off });
        }
        let val = &raw[val_start..val_end];
        off = val_end;

        let tlv = match tag {
            0 => {
                validate_t0_mask(val)?;
                AppDataTlv::Mask0 { raw: val.to_vec() }
            }
            1 => {
                if len > 4 {
                    return Err(AppDataError::InvalidTlvLength {
                        tag,
                        len,
                        reason: "T=1 supports 0..=4 bytes",
                    });
                }
                let mut acc = 0u32;
                for &b in val {
                    acc = (acc << 8) | u32::from(b);
                }
                AppDataTlv::BitsU32 {
                    value: acc,
                    width: len as u8,
                }
            }
            2 => {
                if val.is_empty() {
                    return Err(AppDataError::InvalidTlvLength {
                        tag,
                        len,
                        reason: "T=2 must be non-empty",
                    });
                }
                AppDataTlv::NameCandidate { raw: val.to_vec() }
            }
            3 => {
                if len > 8 {
                    return Err(AppDataError::InvalidTlvLength {
                        tag,
                        len,
                        reason: "T=3 supports 0..=8 bytes",
                    });
                }
                let mut acc = 0u64;
                for &b in val {
                    acc = (acc << 8) | u64::from(b);
                }
                AppDataTlv::BitsU64 {
                    value: acc,
                    width: len as u8,
                }
            }
            10 => {
                if val.is_empty() {
                    return Err(AppDataError::InvalidTlvLength {
                        tag,
                        len,
                        reason: "T=10 requires flag byte",
                    });
                }
                let port = if val[0] & 0x01 != 0 {
                    if val.len() < 3 {
                        return Err(AppDataError::InvalidTlvLength {
                            tag,
                            len,
                            reason: "T=10 bit0 set requires >=3 bytes",
                        });
                    }
                    Some(u16::from_be_bytes([val[1], val[2]]))
                } else {
                    None
                };
                AppDataTlv::PortCandidate {
                    port,
                    raw: val.to_vec(),
                }
            }
            _ => AppDataTlv::Raw {
                tag,
                value: val.to_vec(),
            },
        };
        tlvs.push(tlv);
    }

    Ok(ParsedAppData {
        header: AppDataHeader {
            flags,
            byte2_raw,
            field_u32_be,
            opt_b0,
            opt_b1,
            opt_b2,
        },
        tlvs,
    })
}

pub fn encode_appdata(data: &ParsedAppData) -> Result<Vec<u8>, AppDataError> {
    let mut flags = data.header.flags & !0x0007;
    if data.header.opt_b0.is_some() {
        flags |= 0x0001;
    }
    if data.header.opt_b1.is_some() {
        flags |= 0x0002;
    }
    if data.header.opt_b2.is_some() {
        flags |= 0x0004;
    }

    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&flags.to_be_bytes());
    out.push(data.header.byte2_raw);
    out.extend_from_slice(&data.header.field_u32_be.to_be_bytes());
    if let Some(v) = data.header.opt_b0 {
        out.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = data.header.opt_b1 {
        out.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = data.header.opt_b2 {
        out.extend_from_slice(&v);
    }

    for tlv in &data.tlvs {
        match tlv {
            AppDataTlv::Mask0 { raw } => {
                validate_t0_mask(raw)?;
                if raw.len() > u8::MAX as usize {
                    return Err(AppDataError::ValueTooLong { len: raw.len() });
                }
                out.push(0);
                out.push(raw.len() as u8);
                out.extend_from_slice(raw);
            }
            AppDataTlv::BitsU32 { value, width } => {
                if *width > 4 {
                    return Err(AppDataError::InvalidTlvLength {
                        tag: 1,
                        len: usize::from(*width),
                        reason: "T=1 width must be 0..=4",
                    });
                }
                out.push(1);
                out.push(*width);
                let bytes = value.to_be_bytes();
                out.extend_from_slice(&bytes[4 - usize::from(*width)..]);
            }
            AppDataTlv::NameCandidate { raw } => {
                if raw.is_empty() || raw.len() > u8::MAX as usize {
                    return Err(AppDataError::ValueTooLong { len: raw.len() });
                }
                out.push(2);
                out.push(raw.len() as u8);
                out.extend_from_slice(raw);
            }
            AppDataTlv::BitsU64 { value, width } => {
                if *width > 8 {
                    return Err(AppDataError::InvalidTlvLength {
                        tag: 3,
                        len: usize::from(*width),
                        reason: "T=3 width must be 0..=8",
                    });
                }
                out.push(3);
                out.push(*width);
                let bytes = value.to_be_bytes();
                out.extend_from_slice(&bytes[8 - usize::from(*width)..]);
            }
            AppDataTlv::PortCandidate { port, raw } => {
                let bytes = if !raw.is_empty() {
                    if (raw[0] & 0x01 != 0) && raw.len() < 3 {
                        return Err(AppDataError::InvalidTlvLength {
                            tag: 10,
                            len: raw.len(),
                            reason: "T=10 bit0 set requires >=3 bytes",
                        });
                    }
                    raw.clone()
                } else if let Some(p) = port {
                    let mut v = vec![0x01];
                    v.extend_from_slice(&p.to_be_bytes());
                    v
                } else {
                    vec![0x00]
                };
                if bytes.len() > u8::MAX as usize {
                    return Err(AppDataError::ValueTooLong { len: bytes.len() });
                }
                out.push(10);
                out.push(bytes.len() as u8);
                out.extend_from_slice(&bytes);
            }
            AppDataTlv::Raw { tag, value } => {
                if value.len() > u8::MAX as usize {
                    return Err(AppDataError::ValueTooLong { len: value.len() });
                }
                out.push(*tag);
                out.push(value.len() as u8);
                out.extend_from_slice(value);
            }
        }
    }
    Ok(out)
}

pub fn decode_appdata_from_txt(
    entries: &[TxtEntry],
) -> Result<Option<(usize, usize, ParsedAppData)>, AppDataError> {
    let Some((seg_count, b64)) = join_appdata_txt_segments(entries)? else {
        return Ok(None);
    };
    let raw = decode_base64_strict(&b64)?;
    let parsed = decode_appdata(&raw)?;
    Ok(Some((seg_count, raw.len(), parsed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_header_optionals_and_tlvs() {
        let sample = ParsedAppData {
            header: AppDataHeader {
                flags: 0x000F,
                byte2_raw: 0x01,
                field_u32_be: 0xAABB_CCDD,
                opt_b0: Some(0x1122),
                opt_b1: Some(0x3344),
                opt_b2: Some([0x55, 0x66, 0x77]),
            },
            tlvs: vec![
                AppDataTlv::Mask0 {
                    raw: vec![0x89, 0xAA, 0xBB, 0x05, 0xCC, 0xDD],
                },
                AppDataTlv::BitsU32 {
                    value: 0x0001_0203,
                    width: 3,
                },
                AppDataTlv::NameCandidate {
                    raw: "TestPC".as_bytes().to_vec(),
                },
                AppDataTlv::BitsU64 {
                    value: 0x0001_0203_0405,
                    width: 5,
                },
                AppDataTlv::PortCandidate {
                    port: Some(45678),
                    raw: vec![0x01, 0xB2, 0x6E],
                },
                AppDataTlv::Raw {
                    tag: 35,
                    value: vec![1, 2, 3, 4],
                },
            ],
        };
        let wire = encode_appdata(&sample).unwrap();
        let decoded = decode_appdata(&wire).unwrap();
        assert_eq!(decoded, sample);
        assert_eq!(decoded.port_candidate(), Some(45678));
        assert!(decoded.header.has_bit3());
    }

    #[test]
    fn segmentation_handles_144_and_145_byte_payloads() {
        // 144 B -> 192 base64 chars -> 1 segment
        let b144: Vec<u8> = (0u8..144).collect();
        let segs144 = split_appdata_txt_segments(&b144).unwrap();
        assert_eq!(segs144.len(), 1);
        assert_eq!(segs144[0].raw.len() - APPDATA_PREFIX.len(), 192);
        let (cnt144, joined144) = join_appdata_txt_segments(&segs144).unwrap().unwrap();
        assert_eq!(cnt144, 1);
        assert_eq!(decode_base64_strict(&joined144).unwrap(), b144);

        // 145 B -> 196 base64 chars -> 2 segments (192 + 4)
        let b145: Vec<u8> = (0u8..145).collect();
        let segs145 = split_appdata_txt_segments(&b145).unwrap();
        assert_eq!(segs145.len(), 2);
        assert_eq!(segs145[0].raw.len() - APPDATA_PREFIX.len(), 192);
        assert_eq!(segs145[1].raw.len() - APPDATA_PREFIX.len(), 4);
        let (cnt145, joined145) = join_appdata_txt_segments(&segs145).unwrap().unwrap();
        assert_eq!(cnt145, 2);
        assert_eq!(decode_base64_strict(&joined145).unwrap(), b145);
    }

    #[test]
    fn rejects_truncated_headers_and_malformed_tlvs() {
        assert!(matches!(
            decode_appdata(&[0; 6]),
            Err(AppDataError::HeaderTruncated { .. })
        ));
        // flags bit0 set needs 9 bytes total
        assert!(matches!(
            decode_appdata(&[0x00, 0x01, 0, 0, 0, 0, 0, 0]),
            Err(AppDataError::HeaderTruncated { .. })
        ));
        // TLV length past end
        assert!(matches!(
            decode_appdata(&[0, 0, 0, 0, 0, 0, 0, 2, 5, b'a', b'b']),
            Err(AppDataError::TlvTruncated { .. })
        ));
        // T=10 bit0 set with only 2 bytes
        assert!(matches!(
            decode_appdata(&[0, 0, 0, 0, 0, 0, 0, 10, 2, 0x01, 0xAA]),
            Err(AppDataError::InvalidTlvLength { tag: 10, .. })
        ));
        // T=2 empty rejected
        assert!(matches!(
            decode_appdata(&[0, 0, 0, 0, 0, 0, 0, 2, 0]),
            Err(AppDataError::InvalidTlvLength { tag: 2, .. })
        ));
        // T=0 bit7 without secondary mask rejected
        assert!(matches!(
            decode_appdata(&[0, 0, 0, 0, 0, 0, 0, 0, 1, 0x80]),
            Err(AppDataError::InvalidTlvLength { tag: 0, .. })
        ));
    }
}

#[test]
fn advertised_share_port_is_unambiguous() {
    let mut wire = vec![0, 0, 1, 0, 0, 0, 0, 1, 1, 128, 10, 3, 1, 0x31, 0x23];
    assert_eq!(decode_appdata(&wire).unwrap().share_port(), Some(0x3123));
    wire[9] = 0;
    assert_eq!(decode_appdata(&wire).unwrap().share_port(), None);
    wire[9] = 128;
    wire.extend_from_slice(&[10, 3, 1, 0x31, 0x24]);
    assert_eq!(decode_appdata(&wire).unwrap().share_port(), None);
}
