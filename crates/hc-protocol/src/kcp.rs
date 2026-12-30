//! KCP 24-byte segment header & `MCTL` disconnect control frame (K03-K05).
//!
//! Segment format:
//! - KCP segment (R `3DA6DC..3DA813`): 24 B header, LE integers, `len <= remaining`
//! - New session first-segment check (R `3D0830`, `3D539B`, `3D560F`):
//!   `conv = 0x12345678` (session field, NOT an identity credential), `cmd = 0x51`
//!   `sn == 0` -> accept; `1..=16` -> `0x80F3`; `> 16` -> `0x80FD`
//! - `MCTL` disconnect notify (R `3D8630`, `3D80D0`): ASCII `"MCTL"`, ver 1, type 1,
//!   BE u16 len 12, total >= 20 B (checksum algorithm intentionally NOT fabricated).

use thiserror::Error;

pub const KCP_HEADER_LEN: usize = 24;
pub const LYRA_KCP_CONV: u32 = 0x1234_5678;
pub const MCTL_MAGIC: &[u8; 4] = b"MCTL";
pub const MCTL_HEADER_LEN: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum KcpCmd {
    Push = 0x51,
    Ack = 0x52,
    Wask = 0x53,
    Wins = 0x54,
}

impl KcpCmd {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x51 => Some(Self::Push),
            0x52 => Some(Self::Ack),
            0x53 => Some(Self::Wask),
            0x54 => Some(Self::Wins),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KcpFrameError {
    #[error("KCP segment shorter than 24 bytes")]
    HeaderTruncated,
    #[error("unknown KCP command 0x{0:02x}")]
    UnknownCommand(u8),
    #[error("KCP payload length {declared} exceeds remaining {remaining}")]
    PayloadTruncated { declared: usize, remaining: usize },
    #[error("MCTL control frame invalid or shorter than 20 bytes")]
    InvalidMctl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KcpSegment {
    pub conv: u32,
    pub cmd: KcpCmd,
    pub frg: u8,
    pub wnd: u16,
    pub ts: u32,
    pub sn: u32,
    pub una: u32,
    pub payload: Vec<u8>,
}

impl KcpSegment {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(KCP_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.conv.to_le_bytes());
        out.push(self.cmd as u8);
        out.push(self.frg);
        out.extend_from_slice(&self.wnd.to_le_bytes());
        out.extend_from_slice(&self.ts.to_le_bytes());
        out.extend_from_slice(&self.sn.to_le_bytes());
        out.extend_from_slice(&self.una.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, KcpFrameError> {
        if buf.len() < KCP_HEADER_LEN {
            return Err(KcpFrameError::HeaderTruncated);
        }
        let conv = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let cmd = KcpCmd::from_byte(buf[4]).ok_or(KcpFrameError::UnknownCommand(buf[4]))?;
        let frg = buf[5];
        let wnd = u16::from_le_bytes([buf[6], buf[7]]);
        let ts = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let sn = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let una = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let declared = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]) as usize;
        let remaining = buf.len() - KCP_HEADER_LEN;
        if declared > remaining {
            return Err(KcpFrameError::PayloadTruncated {
                declared,
                remaining,
            });
        }
        Ok(Self {
            conv,
            cmd,
            frg,
            wnd,
            ts,
            sn,
            una,
            payload: buf[KCP_HEADER_LEN..KCP_HEADER_LEN + declared].to_vec(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstSegmentDecision {
    Accept,
    RejectOutOfOrder(u16),
    RejectDisconnect(u16),
    NotFirstPushSegment,
}

/// Apply the exact Windows R `3D0830` / `3D5580` first-segment guard (K03).
pub fn validate_new_session_first_segment(
    raw: &[u8],
) -> Result<FirstSegmentDecision, KcpFrameError> {
    if raw.len() <= KCP_HEADER_LEN {
        return Ok(FirstSegmentDecision::NotFirstPushSegment);
    }
    let seg = KcpSegment::decode(raw)?;
    if seg.conv != LYRA_KCP_CONV || seg.cmd != KcpCmd::Push {
        return Ok(FirstSegmentDecision::NotFirstPushSegment);
    }
    Ok(match seg.sn {
        0 => FirstSegmentDecision::Accept,
        1..=16 => FirstSegmentDecision::RejectOutOfOrder(0x80F3),
        _ => FirstSegmentDecision::RejectDisconnect(0x80FD),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MctlDisconnectNotify {
    pub version: u8,
    pub msg_type: u8,
    pub body_len: u16,
    pub param0_be: u32,
    pub param1_be: u32,
    /// Trailing 4-byte checksum verbatim (algorithm not derived in static evidence K05).
    pub checksum_raw: [u8; 4],
}

impl MctlDisconnectNotify {
    pub fn is_mctl_prefix(buf: &[u8]) -> bool {
        buf.len() >= 4 && &buf[..4] == MCTL_MAGIC
    }

    pub fn decode(buf: &[u8]) -> Result<Self, KcpFrameError> {
        if buf.len() < MCTL_HEADER_LEN || &buf[..4] != MCTL_MAGIC {
            return Err(KcpFrameError::InvalidMctl);
        }
        let version = buf[4];
        let msg_type = buf[5];
        let body_len = u16::from_be_bytes([buf[6], buf[7]]);
        if version != 1 || msg_type != 1 || body_len != 12 {
            return Err(KcpFrameError::InvalidMctl);
        }
        let param0_be = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let param1_be = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let checksum_raw = [buf[16], buf[17], buf[18], buf[19]];
        Ok(Self {
            version,
            msg_type,
            body_len,
            param0_be,
            param1_be,
            checksum_raw,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MCTL_HEADER_LEN);
        out.extend_from_slice(MCTL_MAGIC);
        out.push(self.version);
        out.push(self.msg_type);
        out.extend_from_slice(&self.body_len.to_be_bytes());
        out.extend_from_slice(&self.param0_be.to_be_bytes());
        out.extend_from_slice(&self.param1_be.to_be_bytes());
        out.extend_from_slice(&self.checksum_raw);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kcp_roundtrip_and_first_segment_guard() {
        for (sn, expected) in [
            (0, FirstSegmentDecision::Accept),
            (1, FirstSegmentDecision::RejectOutOfOrder(0x80F3)),
            (16, FirstSegmentDecision::RejectOutOfOrder(0x80F3)),
            (17, FirstSegmentDecision::RejectDisconnect(0x80FD)),
        ] {
            let seg = KcpSegment {
                conv: LYRA_KCP_CONV,
                cmd: KcpCmd::Push,
                frg: 0,
                wnd: 128,
                ts: 1000,
                sn,
                una: 0,
                payload: vec![1, 2, 3],
            };
            let wire = seg.encode();
            assert_eq!(KcpSegment::decode(&wire).unwrap(), seg);
            assert_eq!(validate_new_session_first_segment(&wire).unwrap(), expected);
        }
    }

    #[test]
    fn kcp_rejects_truncated_payload() {
        let mut wire = KcpSegment {
            conv: LYRA_KCP_CONV,
            cmd: KcpCmd::Push,
            frg: 0,
            wnd: 64,
            ts: 0,
            sn: 0,
            una: 0,
            payload: vec![1, 2, 3, 4],
        }
        .encode();
        wire.pop();
        assert!(matches!(
            KcpSegment::decode(&wire),
            Err(KcpFrameError::PayloadTruncated { .. })
        ));
    }

    #[test]
    fn mctl_header_roundtrip_and_rejects_bad_version() {
        let frame = MctlDisconnectNotify {
            version: 1,
            msg_type: 1,
            body_len: 12,
            param0_be: 0x0102_0304,
            param1_be: 0x0000_0007,
            checksum_raw: [0xDE, 0xAD, 0xBE, 0xEF],
        };
        let wire = frame.encode();
        assert_eq!(MctlDisconnectNotify::decode(&wire).unwrap(), frame);
        let mut bad = wire;
        bad[4] = 2;
        assert_eq!(
            MctlDisconnectNotify::decode(&bad),
            Err(KcpFrameError::InvalidMctl)
        );
    }
}
