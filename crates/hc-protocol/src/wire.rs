//! Strictly-bounded Protobuf wire-format encoder/decoder with lossless unknown
//! field preservation and zero external `protoc` dependency.

use thiserror::Error;

pub const MAX_PROTO_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PROTO_FIELDS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtoError {
    #[error("message exceeds {MAX_PROTO_MESSAGE_BYTES} bytes")]
    MessageTooLarge,
    #[error("field count exceeds {MAX_PROTO_FIELDS}")]
    TooManyFields,
    #[error("truncated varint")]
    TruncatedVarint,
    #[error("varint overflow (>10 bytes)")]
    VarintOverflow,
    #[error("field number outside Protobuf's 29-bit range")]
    InvalidFieldNumber,
    #[error("unsupported wire type {0}")]
    UnsupportedWireType(u8),
    #[error("truncated field payload")]
    TruncatedPayload,
    #[error("expected wire type {expected} for field {field}, got {actual}")]
    UnexpectedWireType {
        field: u32,
        expected: u8,
        actual: u8,
    },
    #[error("invalid UTF-8 string in field {field}")]
    InvalidUtf8 { field: u32 },
    #[error("length overflow in field {field}")]
    LengthOverflow { field: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnknownValue {
    Varint(u64),
    Fixed64([u8; 8]),
    LengthDelimited(Vec<u8>),
    Fixed32([u8; 4]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownField {
    pub field_number: u32,
    pub value: UnknownValue,
}

impl UnknownField {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match &self.value {
            UnknownValue::Varint(v) => {
                encode_key(self.field_number, 0, out);
                encode_varint(*v, out);
            }
            UnknownValue::Fixed64(b) => {
                encode_key(self.field_number, 1, out);
                out.extend_from_slice(b);
            }
            UnknownValue::LengthDelimited(bytes) => {
                encode_key(self.field_number, 2, out);
                encode_varint(bytes.len() as u64, out);
                out.extend_from_slice(bytes);
            }
            UnknownValue::Fixed32(b) => {
                encode_key(self.field_number, 5, out);
                out.extend_from_slice(b);
            }
        }
    }
}

pub fn encode_varint(mut val: u64, out: &mut Vec<u8>) {
    while val >= 0x80 {
        out.push(((val as u8) & 0x7f) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

pub fn encode_key(field_number: u32, wire_type: u8, out: &mut Vec<u8>) {
    encode_varint((u64::from(field_number) << 3) | u64::from(wire_type), out);
}

pub fn encode_bytes_field(field_number: u32, data: &[u8], out: &mut Vec<u8>) {
    encode_key(field_number, 2, out);
    encode_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

pub fn encode_varint_field(field_number: u32, val: u64, out: &mut Vec<u8>) {
    encode_key(field_number, 0, out);
    encode_varint(val, out);
}

pub fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, ProtoError> {
    let mut result = 0u64;
    for shift in (0..70).step_by(7) {
        if *pos >= buf.len() {
            return Err(ProtoError::TruncatedVarint);
        }
        let byte = buf[*pos];
        *pos += 1;
        if shift == 63 && byte > 0x01 {
            return Err(ProtoError::VarintOverflow);
        }
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
    }
    Err(ProtoError::VarintOverflow)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireField<'a> {
    pub field_number: u32,
    pub wire_type: u8,
    pub data: WireFieldData<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireFieldData<'a> {
    Varint(u64),
    Fixed64([u8; 8]),
    LengthDelimited(&'a [u8]),
    Fixed32([u8; 4]),
}

impl<'a> WireField<'a> {
    pub fn into_unknown(self) -> UnknownField {
        let value = match self.data {
            WireFieldData::Varint(v) => UnknownValue::Varint(v),
            WireFieldData::Fixed64(b) => UnknownValue::Fixed64(b),
            WireFieldData::LengthDelimited(s) => UnknownValue::LengthDelimited(s.to_vec()),
            WireFieldData::Fixed32(b) => UnknownValue::Fixed32(b),
        };
        UnknownField {
            field_number: self.field_number,
            value,
        }
    }

    pub fn expect_varint(self) -> Result<u64, ProtoError> {
        match self.data {
            WireFieldData::Varint(v) => Ok(v),
            _ => Err(ProtoError::UnexpectedWireType {
                field: self.field_number,
                expected: 0,
                actual: self.wire_type,
            }),
        }
    }

    pub fn expect_bytes(self) -> Result<&'a [u8], ProtoError> {
        match self.data {
            WireFieldData::LengthDelimited(b) => Ok(b),
            _ => Err(ProtoError::UnexpectedWireType {
                field: self.field_number,
                expected: 2,
                actual: self.wire_type,
            }),
        }
    }

    pub fn expect_string(self) -> Result<String, ProtoError> {
        let field = self.field_number;
        let bytes = self.expect_bytes()?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProtoError::InvalidUtf8 { field })
    }
}

pub fn decode_fields(buf: &[u8]) -> Result<Vec<WireField<'_>>, ProtoError> {
    if buf.len() > MAX_PROTO_MESSAGE_BYTES {
        return Err(ProtoError::MessageTooLarge);
    }
    let mut pos = 0usize;
    let mut fields = Vec::new();
    while pos < buf.len() {
        if fields.len() >= MAX_PROTO_FIELDS {
            return Err(ProtoError::TooManyFields);
        }
        let key = read_varint(buf, &mut pos)?;
        let wire_type = (key & 0x07) as u8;
        if !(1..=0x1fff_ffff).contains(&(key >> 3)) {
            return Err(ProtoError::InvalidFieldNumber);
        }
        let field_number = (key >> 3) as u32;
        let data = match wire_type {
            0 => WireFieldData::Varint(read_varint(buf, &mut pos)?),
            1 => {
                let end = pos.checked_add(8).ok_or(ProtoError::TruncatedPayload)?;
                if end > buf.len() {
                    return Err(ProtoError::TruncatedPayload);
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&buf[pos..end]);
                pos = end;
                WireFieldData::Fixed64(arr)
            }
            2 => {
                let len = usize::try_from(read_varint(buf, &mut pos)?).map_err(|_| {
                    ProtoError::LengthOverflow {
                        field: field_number,
                    }
                })?;
                let end = pos.checked_add(len).ok_or(ProtoError::LengthOverflow {
                    field: field_number,
                })?;
                if end > buf.len() {
                    return Err(ProtoError::TruncatedPayload);
                }
                let slice = &buf[pos..end];
                pos = end;
                WireFieldData::LengthDelimited(slice)
            }
            5 => {
                let end = pos.checked_add(4).ok_or(ProtoError::TruncatedPayload)?;
                if end > buf.len() {
                    return Err(ProtoError::TruncatedPayload);
                }
                let mut arr = [0u8; 4];
                arr.copy_from_slice(&buf[pos..end]);
                pos = end;
                WireFieldData::Fixed32(arr)
            }
            other => return Err(ProtoError::UnsupportedWireType(other)),
        };
        fields.push(WireField {
            field_number,
            wire_type,
            data,
        });
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_field_numbers_cannot_alias_known_fields() {
        for field in [1_u64 << 29, (1_u64 << 32) + 2] {
            let mut data = Vec::new();
            encode_varint(field << 3, &mut data);
            data.push(2);
            assert_eq!(decode_fields(&data), Err(ProtoError::InvalidFieldNumber));
        }
    }

    #[test]
    fn rejects_malformed_varint_field_zero_wire_type_and_truncation() {
        // Truncated varint
        assert_eq!(decode_fields(&[0x80]), Err(ProtoError::TruncatedVarint));
        // >10-byte varint overflow (10 bytes with high bit set on 10th)
        let mut overflow = vec![0x08]; // field 1, varint
        overflow.extend_from_slice(&[0x80; 9]);
        overflow.push(0x02); // shift=63, byte > 0x01
        assert_eq!(decode_fields(&overflow), Err(ProtoError::VarintOverflow));
        // Field number 0 is invalid
        assert_eq!(decode_fields(&[0x00]), Err(ProtoError::InvalidFieldNumber));
        // Unsupported wire type 3 (start group)
        assert_eq!(
            decode_fields(&[0x0B]),
            Err(ProtoError::UnsupportedWireType(3))
        );
        // Truncated length-delimited payload
        assert_eq!(
            decode_fields(&[0x12, 0x05, 0x01, 0x02]),
            Err(ProtoError::TruncatedPayload)
        );
        // Truncated fixed32 / fixed64
        assert_eq!(
            decode_fields(&[0x0D, 0x01, 0x02]),
            Err(ProtoError::TruncatedPayload)
        );
        assert_eq!(
            decode_fields(&[0x09, 0x01, 0x02]),
            Err(ProtoError::TruncatedPayload)
        );
    }
}
