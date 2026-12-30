//! Strict RFC 4648 standard Base64 codec (no whitespace tolerance, canonical pad bits).

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Base64Error {
    #[error("base64 input length must be a multiple of 4")]
    InvalidLength,
    #[error("invalid base64 byte 0x{byte:02x} at index {index}")]
    InvalidCharacter { index: usize, byte: u8 },
    #[error("invalid base64 padding")]
    InvalidPadding,
    #[error("non-zero trailing pad bits")]
    NonZeroTrailingBits,
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64_standard(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn decode_base64_strict(input: &str) -> Result<Vec<u8>, Base64Error> {
    fn sextet(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength);
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut i = 0;
    while i < bytes.len() {
        let is_last = i + 4 == bytes.len();
        let (b0, b1, b2, b3) = (bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]);
        if b0 == b'=' || b1 == b'=' {
            return Err(Base64Error::InvalidPadding);
        }
        let v0 = sextet(b0).ok_or(Base64Error::InvalidCharacter { index: i, byte: b0 })?;
        let v1 = sextet(b1).ok_or(Base64Error::InvalidCharacter {
            index: i + 1,
            byte: b1,
        })?;
        match (b2 == b'=', b3 == b'=') {
            (false, false) => {
                let v2 = sextet(b2).ok_or(Base64Error::InvalidCharacter {
                    index: i + 2,
                    byte: b2,
                })?;
                let v3 = sextet(b3).ok_or(Base64Error::InvalidCharacter {
                    index: i + 3,
                    byte: b3,
                })?;
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
                out.push((v2 << 6) | v3);
            }
            (false, true) => {
                if !is_last {
                    return Err(Base64Error::InvalidPadding);
                }
                let v2 = sextet(b2).ok_or(Base64Error::InvalidCharacter {
                    index: i + 2,
                    byte: b2,
                })?;
                if (v2 & 0x03) != 0 {
                    return Err(Base64Error::NonZeroTrailingBits);
                }
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
            }
            (true, true) => {
                if !is_last {
                    return Err(Base64Error::InvalidPadding);
                }
                if (v1 & 0x0f) != 0 {
                    return Err(Base64Error::NonZeroTrailingBits);
                }
                out.push((v0 << 2) | (v1 >> 4));
            }
            (true, false) => return Err(Base64Error::InvalidPadding),
        }
        i += 4;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_strict_rejection() {
        for raw in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
        ] {
            let enc = encode_base64_standard(raw);
            assert_eq!(decode_base64_strict(&enc).unwrap(), raw);
        }
        assert_eq!(
            decode_base64_strict("Zg==!"),
            Err(Base64Error::InvalidLength)
        );
        assert_eq!(decode_base64_strict("Zm8"), Err(Base64Error::InvalidLength));
        assert_eq!(
            decode_base64_strict("Zg==Zm9v"),
            Err(Base64Error::InvalidPadding)
        );
        assert_eq!(
            decode_base64_strict("A==="),
            Err(Base64Error::InvalidPadding)
        );
        assert_eq!(
            decode_base64_strict("Zh=="),
            Err(Base64Error::NonZeroTrailingBits)
        );
        assert_eq!(
            decode_base64_strict("Zm9="),
            Err(Base64Error::NonZeroTrailingBits)
        );
        assert!(matches!(
            decode_base64_strict("Zg \n"),
            Err(Base64Error::InvalidCharacter { .. })
        ));
    }
}
