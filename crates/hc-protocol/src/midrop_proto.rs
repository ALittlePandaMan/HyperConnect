//! `midrop.proto` (`duo.screen.MiDrop`, P01) kept strictly separate from
//! `FileSendProtocol` (`P02`). No static evidence proves P01 wraps P02.

use crate::wire::{ProtoError, UnknownField, decode_fields, encode_varint_field};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MiDropSignal {
    pub port: u32,
    pub task_id: u32,
    pub file_count: u32,
    pub unknown_fields: Vec<UnknownField>,
}

impl MiDropSignal {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.port != 0 {
            encode_varint_field(1, u64::from(self.port), &mut out);
        }
        if self.task_id != 0 {
            encode_varint_field(2, u64::from(self.task_id), &mut out);
        }
        if self.file_count != 0 {
            encode_varint_field(3, u64::from(self.file_count), &mut out);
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
                1 => msg.port = f.expect_varint()? as u32,
                2 => msg.task_id = f.expect_varint()? as u32,
                3 => msg.file_count = f.expect_varint()? as u32,
                _ => msg.unknown_fields.push(f.into_unknown()),
            }
        }
        Ok(msg)
    }
}
