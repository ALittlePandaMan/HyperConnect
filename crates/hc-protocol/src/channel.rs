//! `ChannelProto` 16-byte business header and port-negotiation messages (P07-P09, H04).
//!
//! Covers Windows `2.0.6.644` fields that are missing in `HyperClix v1.0.0`:
//! - `RequestOfPeerPort`: includes `5/2`
//! - `ResponseOfPeerPort`: includes `4/0`, `6/0`, `7/2`
//! - `RequestOfReleasePeerPort`: `1/0`, `2/0`, `3/0`

use thiserror::Error;

use crate::wire::{
    ProtoError, UnknownField, decode_fields, encode_bytes_field, encode_varint_field,
};

pub const CHANNEL_HEADER_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChannelMsgKind {
    Request = 0x02,
    Response = 0x03,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChannelHeaderError {
    #[error("frame shorter than 16-byte channel business header")]
    HeaderTruncated,
    #[error("invalid channel header magic/version bytes")]
    InvalidMagic,
    #[error("unknown channel message kind 0x{0:02x}")]
    UnknownKind(u8),
    #[error("declared total length {declared} mismatches actual {actual}")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("compact TLV inside extension area overflows 10 bytes")]
    ExtensionOverflow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelCompactTlv {
    /// 4-bit tag (`0..=15`) written into high nibble of header byte.
    pub tag: u8,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelBusinessHeader {
    pub kind: ChannelMsgKind,
    pub ext: [u8; 10],
}

impl ChannelBusinessHeader {
    pub fn zero_ext(kind: ChannelMsgKind) -> Self {
        Self { kind, ext: [0; 10] }
    }

    pub fn with_compact_tlv(
        kind: ChannelMsgKind,
        tlv: &ChannelCompactTlv,
    ) -> Result<Self, ChannelHeaderError> {
        if tlv.tag > 0x0f || tlv.value.len() > 0x0f || 1 + tlv.value.len() > 10 {
            return Err(ChannelHeaderError::ExtensionOverflow);
        }
        let mut ext = [0u8; 10];
        ext[0] = (tlv.tag << 4) | (tlv.value.len() as u8);
        ext[1..1 + tlv.value.len()].copy_from_slice(&tlv.value);
        Ok(Self { kind, ext })
    }

    pub fn encode_frame(&self, body: &[u8]) -> Result<Vec<u8>, ChannelHeaderError> {
        let total = CHANNEL_HEADER_LEN.checked_add(body.len()).ok_or(
            ChannelHeaderError::LengthMismatch {
                declared: usize::MAX,
                actual: body.len(),
            },
        )?;
        let total_u16 = u16::try_from(total).map_err(|_| ChannelHeaderError::LengthMismatch {
            declared: total,
            actual: usize::from(u16::MAX),
        })?;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&[0x10, 0x00, self.kind as u8, 0x10]);
        out.extend_from_slice(&total_u16.to_be_bytes());
        out.extend_from_slice(&self.ext);
        out.extend_from_slice(body);
        Ok(out)
    }

    pub fn decode_frame(frame: &[u8]) -> Result<(Self, &[u8]), ChannelHeaderError> {
        if frame.len() < CHANNEL_HEADER_LEN {
            return Err(ChannelHeaderError::HeaderTruncated);
        }
        if frame[0] != 0x10 || frame[1] != 0x00 || frame[3] != 0x10 {
            return Err(ChannelHeaderError::InvalidMagic);
        }
        let kind = match frame[2] {
            0x02 => ChannelMsgKind::Request,
            0x03 => ChannelMsgKind::Response,
            other => return Err(ChannelHeaderError::UnknownKind(other)),
        };
        let declared = u16::from_be_bytes([frame[4], frame[5]]) as usize;
        if declared < CHANNEL_HEADER_LEN || declared != frame.len() {
            return Err(ChannelHeaderError::LengthMismatch {
                declared,
                actual: frame.len(),
            });
        }
        let mut ext = [0u8; 10];
        ext.copy_from_slice(&frame[6..16]);
        Ok((Self { kind, ext }, &frame[16..]))
    }
}

/// Windows `RequestOfPeerPort` (P07-P08): 1/0, 2/0, 3/0, 4/2, 5/2.
/// Fields 1 and 3 use `Option<i64>` to faithfully match Windows sign-extended
/// 32-bit varints without assuming `u64` semantics from third-party schemas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestOfPeerPort {
    pub field_1: Option<i64>,
    pub field_2: Option<i64>,
    pub field_3: Option<i64>,
    pub field_4: Option<Vec<u8>>,
    /// Present in Windows `2.0.6.644` (R `4834BA`), absent in HyperClix `v1.0.0`.
    pub field_5: Option<Vec<u8>>,
    pub unknown_fields: Vec<UnknownField>,
}

impl RequestOfPeerPort {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(v) = self.field_1 {
            encode_varint_field(1, v as u64, &mut out);
        }
        if let Some(v) = self.field_2 {
            encode_varint_field(2, v as u64, &mut out);
        }
        if let Some(v) = self.field_3 {
            encode_varint_field(3, v as u64, &mut out);
        }
        if let Some(b) = &self.field_4 {
            encode_bytes_field(4, b, &mut out);
        }
        if let Some(b) = &self.field_5 {
            encode_bytes_field(5, b, &mut out);
        }
        for u in &self.unknown_fields {
            u.encode(&mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut msg = Self::default();
        for f in decode_fields(buf)? {
            match f.field_number {
                1 => msg.field_1 = Some(f.expect_varint()? as i64),
                2 => msg.field_2 = Some(f.expect_varint()? as i64),
                3 => msg.field_3 = Some(f.expect_varint()? as i64),
                4 => msg.field_4 = Some(f.expect_bytes()?.to_vec()),
                5 => msg.field_5 = Some(f.expect_bytes()?.to_vec()),
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}

/// Windows `ResponseOfPeerPort` (P07-P08): 1/0, 2/0, 3/0, 4/0, 5/0, 6/0, 7/2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponseOfPeerPort {
    pub field_1: Option<i64>,
    pub field_2: Option<i64>,
    /// Peer port candidate (Windows R `481C61..481CA4`).
    pub port_field_3: Option<i64>,
    /// Present in Windows `2.0.6.644`, absent in HyperClix `v1.0.0`.
    pub field_4: Option<i64>,
    pub field_5: Option<i64>,
    /// Present in Windows `2.0.6.644`, absent in HyperClix `v1.0.0`.
    pub field_6: Option<i64>,
    /// Present in Windows `2.0.6.644` (R `481E17`), absent in HyperClix `v1.0.0`.
    pub field_7: Option<Vec<u8>>,
    pub unknown_fields: Vec<UnknownField>,
}

impl ResponseOfPeerPort {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (num, val) in [
            (1, self.field_1),
            (2, self.field_2),
            (3, self.port_field_3),
            (4, self.field_4),
            (5, self.field_5),
            (6, self.field_6),
        ] {
            if let Some(v) = val {
                encode_varint_field(num, v as u64, &mut out);
            }
        }
        if let Some(b) = &self.field_7 {
            encode_bytes_field(7, b, &mut out);
        }
        for u in &self.unknown_fields {
            u.encode(&mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut msg = Self::default();
        for f in decode_fields(buf)? {
            match f.field_number {
                1 => msg.field_1 = Some(f.expect_varint()? as i64),
                2 => msg.field_2 = Some(f.expect_varint()? as i64),
                3 => msg.port_field_3 = Some(f.expect_varint()? as i64),
                4 => msg.field_4 = Some(f.expect_varint()? as i64),
                5 => msg.field_5 = Some(f.expect_varint()? as i64),
                6 => msg.field_6 = Some(f.expect_varint()? as i64),
                7 => msg.field_7 = Some(f.expect_bytes()?.to_vec()),
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}

/// Windows `RequestOfReleasePeerPort` (P07): 1/0, 2/0, 3/0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestOfReleasePeerPort {
    pub field_1: Option<i64>,
    pub field_2: Option<i64>,
    pub field_3: Option<i64>,
    pub unknown_fields: Vec<UnknownField>,
}

impl RequestOfReleasePeerPort {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (num, val) in [(1, self.field_1), (2, self.field_2), (3, self.field_3)] {
            if let Some(v) = val {
                encode_varint_field(num, v as u64, &mut out);
            }
        }
        for u in &self.unknown_fields {
            u.encode(&mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut msg = Self::default();
        for f in decode_fields(buf)? {
            match f.field_number {
                1 => msg.field_1 = Some(f.expect_varint()? as i64),
                2 => msg.field_2 = Some(f.expect_varint()? as i64),
                3 => msg.field_3 = Some(f.expect_varint()? as i64),
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_header_and_windows_port_messages_roundtrip() {
        let req = RequestOfPeerPort {
            field_1: Some(77),
            field_2: Some(1),
            field_3: Some(5),
            field_4: Some(b"meta4".to_vec()),
            field_5: Some(b"win_extra_5".to_vec()),
            unknown_fields: vec![],
        };
        let body = req.encode();
        let hdr = ChannelBusinessHeader::with_compact_tlv(
            ChannelMsgKind::Request,
            &ChannelCompactTlv {
                tag: 1,
                value: 5555u16.to_be_bytes().to_vec(),
            },
        )
        .unwrap();
        let frame = hdr.encode_frame(&body).unwrap();
        let (dec_hdr, dec_body) = ChannelBusinessHeader::decode_frame(&frame).unwrap();
        assert_eq!(dec_hdr, hdr);
        assert_eq!(RequestOfPeerPort::decode(dec_body).unwrap(), req);

        // Response preserves Windows fields 4, 6, 7.
        let resp = ResponseOfPeerPort {
            field_1: Some(9),
            field_2: Some(77),
            port_field_3: Some(45678),
            field_4: Some(0),
            field_5: Some(1),
            field_6: Some(0),
            field_7: Some(b"extra7".to_vec()),
            unknown_fields: vec![],
        };
        assert_eq!(ResponseOfPeerPort::decode(&resp.encode()).unwrap(), resp);
    }
}
