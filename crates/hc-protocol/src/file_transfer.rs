//! Lyra file-transfer business messages (M06a, P02-P06, H03a-H03b).
//!
//! Preserves exact Windows `2.0.6.644` fields alongside HyperClix `v1.0.0`
//! compatibility differences (e.g. optional `version` on `FileSendProtocol`,
//! Windows `field_4` on request, `field_6`/`field_7` on `FileInfo`, `task_id`
//! field `2` on responses/cancel, and unknown-field retention).

use crate::wire::{
    ProtoError, UnknownField, decode_fields, encode_bytes_field, encode_varint_field,
};

pub const MAX_FILES_PER_REQUEST: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSendTag {
    Request,
    RequestResponse,
    Cancel,
    CancelResponse,
    Complete,
    CompleteResponse,
    Unknown(u32),
}

impl FileSendTag {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Request,
            2 => Self::RequestResponse,
            3 => Self::Cancel,
            4 => Self::CancelResponse,
            7 => Self::Complete,
            8 => Self::CompleteResponse,
            other => Self::Unknown(other),
        }
    }

    pub fn to_u32(self) -> u32 {
        match self {
            Self::Request => 1,
            Self::RequestResponse => 2,
            Self::Cancel => 3,
            Self::CancelResponse => 4,
            Self::Complete => 7,
            Self::CompleteResponse => 8,
            Self::Unknown(v) => v,
        }
    }
}

/// P02: `FileSendProtocol` (1/0 tag, 2/2 body, 3/0 optional version).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSendProtocol {
    pub tag: FileSendTag,
    pub body: Vec<u8>,
    /// Windows R `DBA14..DBA2B` omits field 3 when 0; HyperClix v1.0.0 writes `Some(1)`.
    pub version: Option<i64>,
    pub unknown_fields: Vec<UnknownField>,
}

impl FileSendProtocol {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint_field(1, u64::from(self.tag.to_u32()), &mut out);
        encode_bytes_field(2, &self.body, &mut out);
        if let Some(v) = self.version {
            encode_varint_field(3, v as u64, &mut out);
        }
        for u in &self.unknown_fields {
            u.encode(&mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut tag = FileSendTag::Unknown(0);
        let mut body = Vec::new();
        let mut version = None;
        let mut unknown_fields = Vec::new();
        for f in decode_fields(buf)? {
            match f.field_number {
                1 => tag = FileSendTag::from_u32(f.expect_varint()? as u32),
                2 => body = f.expect_bytes()?.to_vec(),
                3 => version = Some(f.expect_varint()? as i64),
                _ => unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(Self {
            tag,
            body,
            version,
            unknown_fields,
        })
    }
}

/// P04: `FileInfo` (1/2 name, 2/0 size, 3/2 id, 4/2 hash, 5/2 mime_type, 6/0 & 7/0 Windows extra).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    pub id: String,
    /// Opaque hash string/bytes as carried on the wire (algorithm not inferred from name).
    pub hash: Vec<u8>,
    pub mime_type: String,
    /// Windows `2.0.6.644` field 6/0 (absent in HyperClix `v1.0.0`).
    pub field_6: Option<i64>,
    /// Windows `2.0.6.644` field 7/0 (absent in HyperClix `v1.0.0`).
    pub field_7: Option<i64>,
    pub unknown_fields: Vec<UnknownField>,
}

impl FileInfo {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.name.is_empty() {
            encode_bytes_field(1, self.name.as_bytes(), &mut out);
        }
        if self.size != 0 {
            encode_varint_field(2, self.size, &mut out);
        }
        if !self.id.is_empty() {
            encode_bytes_field(3, self.id.as_bytes(), &mut out);
        }
        if !self.hash.is_empty() {
            encode_bytes_field(4, &self.hash, &mut out);
        }
        if !self.mime_type.is_empty() {
            encode_bytes_field(5, self.mime_type.as_bytes(), &mut out);
        }
        if let Some(v) = self.field_6 {
            encode_varint_field(6, v as u64, &mut out);
        }
        if let Some(v) = self.field_7 {
            encode_varint_field(7, v as u64, &mut out);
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
                1 => msg.name = f.expect_string()?,
                2 => msg.size = f.expect_varint()?,
                3 => msg.id = f.expect_string()?,
                4 => msg.hash = f.expect_bytes()?.to_vec(),
                5 => msg.mime_type = f.expect_string()?,
                6 => msg.field_6 = Some(f.expect_varint()? as i64),
                7 => msg.field_7 = Some(f.expect_varint()? as i64),
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}

/// P03: `MiDropFileSendRequest` (1/0 request_id, 2/2 device_name, 3/2 task_id, 4/2 unknown, 5/2 repeated FileInfo).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MiDropFileSendRequest {
    pub request_id: u64,
    pub device_name: String,
    pub task_id: String,
    /// Windows `2.0.6.644` field 4/2 (absent in HyperClix `v1.0.0`).
    pub field_4_raw: Option<Vec<u8>>,
    pub files: Vec<FileInfo>,
    pub unknown_fields: Vec<UnknownField>,
}

impl MiDropFileSendRequest {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_varint_field(1, self.request_id, &mut out);
        if !self.device_name.is_empty() {
            encode_bytes_field(2, self.device_name.as_bytes(), &mut out);
        }
        if !self.task_id.is_empty() {
            encode_bytes_field(3, self.task_id.as_bytes(), &mut out);
        }
        if let Some(b) = &self.field_4_raw {
            encode_bytes_field(4, b, &mut out);
        }
        for file in &self.files {
            let encoded = file.encode();
            encode_bytes_field(5, &encoded, &mut out);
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
                1 => msg.request_id = f.expect_varint()?,
                2 => msg.device_name = f.expect_string()?,
                3 => msg.task_id = f.expect_string()?,
                4 => msg.field_4_raw = Some(f.expect_bytes()?.to_vec()),
                5 => {
                    if msg.files.len() >= MAX_FILES_PER_REQUEST {
                        return Err(ProtoError::TooManyFields);
                    }
                    msg.files.push(FileInfo::decode(f.expect_bytes()?)?);
                }
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}

macro_rules! define_req_task_code_msg {
    ($name:ident) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        pub struct $name {
            pub request_id: u64,
            /// Present in Windows `2.0.6.644` (P05), absent in HyperClix `v1.0.0` (H03b).
            pub task_id: Option<String>,
            pub code: Option<i64>,
            pub unknown_fields: Vec<UnknownField>,
        }

        impl $name {
            pub fn encode(&self) -> Vec<u8> {
                let mut out = Vec::new();
                encode_varint_field(1, self.request_id, &mut out);
                if let Some(t) = &self.task_id {
                    encode_bytes_field(2, t.as_bytes(), &mut out);
                }
                if let Some(c) = self.code {
                    encode_varint_field(3, c as u64, &mut out);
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
                        1 => msg.request_id = f.expect_varint()?,
                        2 => msg.task_id = Some(f.expect_string()?),
                        3 => msg.code = Some(f.expect_varint()? as i64),
                        _ => msg.unknown_fields.push(f.into_unknown()),
                    }
                }
                Ok(msg)
            }
        }
    };
}

define_req_task_code_msg!(FileSendRequestResponse);
define_req_task_code_msg!(FileSendCancel);

macro_rules! define_req_task_msg {
    ($name:ident) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        pub struct $name {
            pub request_id: u64,
            pub task_id: String,
            pub unknown_fields: Vec<UnknownField>,
        }

        impl $name {
            pub fn encode(&self) -> Vec<u8> {
                let mut out = Vec::new();
                encode_varint_field(1, self.request_id, &mut out);
                if !self.task_id.is_empty() {
                    encode_bytes_field(2, self.task_id.as_bytes(), &mut out);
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
                        1 => msg.request_id = f.expect_varint()?,
                        2 => msg.task_id = f.expect_string()?,
                        _ => msg.unknown_fields.push(f.into_unknown()),
                    }
                }
                Ok(msg)
            }
        }
    };
}

define_req_task_msg!(FileSendCancelResponse);
define_req_task_msg!(FileSendComplete);
define_req_task_msg!(FileSendCompleteResponse);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::UnknownValue;

    #[test]
    fn windows_vs_hyperclix_shapes_both_roundtrip_without_loss() {
        // Windows shape: omits FileSendProtocol.version, includes field_4, field_6, field_7.
        let req = MiDropFileSendRequest {
            request_id: 101,
            device_name: "TestPC".into(),
            task_id: "task-win-1".into(),
            field_4_raw: Some(vec![0xAA, 0xBB]),
            files: vec![FileInfo {
                name: "照片.png".into(),
                size: 4096,
                id: "f1".into(),
                hash: b"opaque-hash".to_vec(),
                mime_type: "image/png".into(),
                field_6: Some(1),
                field_7: Some(2),
                unknown_fields: vec![],
            }],
            unknown_fields: vec![],
        };
        let win_outer = FileSendProtocol {
            tag: FileSendTag::Request,
            body: req.encode(),
            version: None,
            unknown_fields: vec![],
        };
        let dec_win = FileSendProtocol::decode(&win_outer.encode()).unwrap();
        assert_eq!(dec_win.version, None);
        assert_eq!(MiDropFileSendRequest::decode(&dec_win.body).unwrap(), req);

        // HyperClix shape: includes version=1, CompleteResponse includes field 3/2 action.
        let hc_outer = FileSendProtocol {
            tag: FileSendTag::CompleteResponse,
            body: FileSendCompleteResponse {
                request_id: 101,
                task_id: "task-win-1".into(),
                unknown_fields: vec![UnknownField {
                    field_number: 3,
                    value: UnknownValue::LengthDelimited(b"done".to_vec()),
                }],
            }
            .encode(),
            version: Some(1),
            unknown_fields: vec![],
        };
        let dec_hc = FileSendProtocol::decode(&hc_outer.encode()).unwrap();
        assert_eq!(dec_hc.version, Some(1));
        let dec_comp = FileSendCompleteResponse::decode(&dec_hc.body).unwrap();
        assert_eq!(dec_comp.unknown_fields.len(), 1);
    }

    #[test]
    fn midrop_three_field_signal_stays_distinct() {
        let sig = crate::MiDropSignal {
            port: 12345,
            task_id: 99,
            file_count: 3,
            unknown_fields: vec![],
        };
        assert_eq!(crate::MiDropSignal::decode(&sig.encode()).unwrap(), sig);
    }
}
