//! SDK control packets exchanged inside a logical channel.
use crate::Result;
use crate::wire::{self, lyra as pb};
use anyhow::ensure;
use prost::Message as _;

pub const HEADER_LEN: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelBody {
    PeerPortRequest {
        id: u64,
        version: u64,
        full: u64,
        key: Vec<u8>,
    },
    PeerPortResponse {
        request_id: u64,
        sdk_id: u32,
        port: u16,
        version: u64,
    },
    Unknown(Vec<u8>),
}

/// Decode a raw `PeerPortRequest` protobuf embedded in the initial `UserInfo`.
pub fn decode_quick_peer_port(data: &[u8]) -> Result<(u64, Vec<u8>)> {
    let req = pb::PeerPortRequest::decode(data)?;
    Ok((req.id(), req.key.unwrap_or_default()))
}

/// Only report whether the optional Windows quick-connect extension is
/// present. Skip all field contents without copying or logging them.
pub fn peer_port_has_extension(mut data: &[u8]) -> Result<bool> {
    use prost::encoding::{DecodeContext, WireType, decode_key, skip_field};
    let mut present = false;
    while !data.is_empty() {
        let (tag, wire) = decode_key(&mut data)?;
        if tag == 5 && wire == WireType::LengthDelimited {
            let len = prost::decode_length_delimiter(&mut data)?;
            data = data
                .get(len..)
                .ok_or_else(|| anyhow::anyhow!("truncated port extension"))?;
            present = len != 0;
        } else {
            skip_field(wire, tag, &mut data, DecodeContext::default())?;
        }
    }
    Ok(present)
}

/// Mesh wrapper for one authenticated SDK control payload.
pub fn wrap(remote: u8, encrypted: &[u8]) -> Vec<u8> {
    wire::mesh(5, &[&[remote, 1], encrypted].concat())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelControl {
    pub kind: u8,
    pub body: ChannelBody,
}

impl ChannelControl {
    pub fn peer_port_request(id: u64, full: u32, key: Vec<u8>) -> Self {
        Self {
            kind: 2,
            body: ChannelBody::PeerPortRequest {
                id,
                version: 1,
                full: full as u64,
                key,
            },
        }
    }

    pub fn peer_port_response(request_id: u64, sdk_id: u32, port: u16) -> Self {
        Self {
            kind: 3,
            body: ChannelBody::PeerPortResponse {
                request_id,
                sdk_id,
                port,
                version: 1,
            },
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let body = match &self.body {
            ChannelBody::PeerPortRequest {
                id,
                version,
                full,
                key,
            } => pb::PeerPortRequest {
                id: Some(*id),
                version: Some(*version),
                full: Some(*full),
                key: Some(key.clone()),
            }
            .encode_to_vec(),
            ChannelBody::PeerPortResponse {
                request_id,
                sdk_id,
                port,
                version,
            } => pb::PeerPortResponse {
                request_id: Some(*request_id),
                sdk_id: Some(*sdk_id),
                port: Some(u32::from(*port)),
                version: Some(*version),
            }
            .encode_to_vec(),
            ChannelBody::Unknown(body) => body.clone(),
        };
        let mut out = vec![0u8; HEADER_LEN];
        out[0] = HEADER_LEN as u8;
        out[2] = self.kind;
        out[3] = HEADER_LEN as u8;
        out[4..6].copy_from_slice(&((body.len() + HEADER_LEN) as u16).to_be_bytes());
        out.extend(body);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= HEADER_LEN, "truncated SDK control header");
        let kind = data[2];
        let raw = &data[HEADER_LEN..];
        let body = match kind {
            2 => {
                let req = pb::PeerPortRequest::decode(raw)?;
                ChannelBody::PeerPortRequest {
                    id: req.id(),
                    version: req.version(),
                    full: req.full(),
                    key: req.key.unwrap_or_default(),
                }
            }
            3 => {
                let resp = pb::PeerPortResponse::decode(raw)?;
                ChannelBody::PeerPortResponse {
                    request_id: resp.request_id(),
                    sdk_id: resp.sdk_id(),
                    port: resp.port() as u16,
                    version: resp.version(),
                }
            }
            _ => ChannelBody::Unknown(raw.to_vec()),
        };
        Ok(Self { kind, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_port_extension_is_checked_only_at_the_top_level() {
        let ordinary = [8, 1, 0x22, 3, 0x2a, 1, 1];
        assert!(!peer_port_has_extension(&ordinary).unwrap());
        assert!(!peer_port_has_extension(&[0x2a, 0]).unwrap());
        assert!(peer_port_has_extension(&[0x2a, 1, 0, 8, 1]).unwrap());
        assert!(peer_port_has_extension(&[0x2a, 2, 0]).is_err());
    }

    #[test]
    fn wired_peer_port_reply_matches_windows_header_and_field_tags() {
        // Synthetic IDs and port. micont_rtm 2.0.6.644 RVAs 481c91,
        // 481e3a, 4825bb and 483b70. Body length is nine bytes.
        let reply = ChannelControl::peer_port_response(7, 9, 4096);
        let expected = [
            0x10, 0, 3, 0x10, 0, 25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 7, 16, 9, 24, 0x80, 0x20, 40,
            1,
        ];
        assert_eq!(reply.encode(), expected);
        assert_eq!(ChannelControl::decode(&expected).unwrap(), reply);
    }
}
