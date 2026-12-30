//! Excerpts from MiAirPlay protocol.rs (MIT). See ../ORIGIN.md.
use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest, Md5};
use sha1::Sha1;

pub fn legacy_challenge_response(challenge: &[u8]) -> Vec<u8> {
    let legacy_key = format!("{:x}", Md5::digest(b"0.0.0.0"));
    let mut mac =
        Hmac::<Sha1>::new_from_slice(legacy_key.as_bytes()).expect("hmac accepts any key length");
    mac.update(challenge);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .into_bytes()
}

pub const EMPTY_MEDIA_INFO_EX: [u8; 29] =
    *b"\x0bmediaInfoEx\x16\x00\x00\x00\x0c\x06mTitle\x14\x00\x00\x00\x00";
