//! Public nearby service discovery and addressed offers. No trust is inferred
//! from an unverified radio name or short device id.
use anyhow::{Context, Result, ensure};

pub fn session_id() -> u16 {
    loop {
        let id = uuid::Uuid::new_v4().as_u128() as u16;
        if id != 0 {
            return id;
        }
    }
}
pub fn ability(name: &str, id: u16) -> Result<Vec<u8>> {
    ensure!(
        id != 0 && !name.is_empty() && name.len() <= 11 && !name.chars().any(char::is_control),
        "invalid display name"
    );
    let mut out = vec![
        12 + name.len() as u8,
        17,
        0,
        17,
        18,
        ((name.len() as u8) << 4) | 3,
    ];
    out.extend(name.as_bytes());
    out.push(0x24);
    out.extend(id.to_le_bytes());
    out.extend([0x38, 0x40, 0x1c, 0x30]);
    Ok(out)
}
#[derive(Clone, PartialEq, Eq)]
pub enum Message {
    Device {
        id: u16,
        name: String,
        caps: [u8; 3],
    },
    Offer {
        sender: u16,
        target: u16,
        task: u16,
        count: u8,
        direct: bool,
    },
    Response {
        sender: u16,
        target: u16,
        task: u16,
        code: u8,
    },
}
fn le(raw: &[u8]) -> u16 {
    u16::from_le_bytes([raw[0], raw[1]])
}
pub fn parse(data: &[u8]) -> Option<Message> {
    if data.len() < 9 || data.len() > 64 || data[1..4] != [17, 0, 17] || !matches!(data[4], 2 | 18)
    {
        return None;
    }
    let end = 1 + data[0] as usize;
    // HyperOS uses a base length excluding the optional type-15 extension.
    let extended = data[4] == 2 && end + 3 == data.len() && data[end] == 0x2f;
    if data.len() != end && !extended {
        return None;
    }
    let mut tlv = [None; 16];
    let mut bytes = &data[5..];
    while let Some((&tag, tail)) = bytes.split_first() {
        let kind = usize::from(tag & 15);
        let n = usize::from(tag >> 4);
        if kind <= 2 {
            bytes = tail;
            continue;
        }
        let (v, rest) = tail.split_at_checked(n)?;
        if tlv[kind].replace(v).is_some() {
            return None;
        }
        bytes = rest;
    }
    let id = tlv[4]?;
    if id.len() != 2 {
        return None;
    }
    let sender = le(id);
    if sender == 0 {
        return None;
    }
    let payload = tlv[8]?;
    if extended && (payload.first()? & 7 != 1 || payload.len() != 15 || tlv[15]?.len() != 2) {
        return None;
    }
    match payload.first()? & 7 {
        0 if payload.len() == 3 => {
            let name = String::from_utf8_lossy(tlv[3].unwrap_or_default())
                .trim_matches([' ', '\0'])
                .chars()
                .filter(|c| {
                    !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                })
                .collect();
            Some(Message::Device {
                id: sender,
                name,
                caps: payload.try_into().ok()?,
            })
        }
        1 if payload.len() >= 9 && le(&payload[3..]) != 0 && le(&payload[3..]) != sender => {
            Some(Message::Offer {
                sender,
                target: le(&payload[3..]),
                task: le(&payload[5..]),
                count: payload[1],
                direct: payload[0] & 16 != 0,
            })
        }
        3 if payload.len() >= 5 => Some(Message::Response {
            sender,
            target: le(&payload[1..]),
            task: le(&payload[3..]),
            code: payload[0] >> 3,
        }),
        _ => None,
    }
}
pub fn addressed(data: &[u8], our: u16) -> Result<Message> {
    let offer = parse(data).context("unknown message")?;
    ensure!(
        matches!(offer,Message::Offer{target,sender,..} if target==our&&sender!=our&&our!=0),
        "not addressed to us"
    );
    Ok(offer)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_short_display_name() {
        assert!(
            matches!(parse(&ability("HC-PC",5).unwrap()),Some(Message::Device{id:5,name,..}) if name=="HC-PC")
        );
        assert!(ability("123456789012", 1).is_err());
        assert!(ability("HC-PC", 0).is_err());
    }
    #[test]
    fn addressed_request_extension_only() {
        let mut wire = vec![23, 17, 0, 17, 2, 0x24, 3, 0, 0xf8, 17, 1, 0, 8, 0, 2, 0];
        wire.resize(24, 0);
        wire.extend([0x2f, 0, 0]);
        assert!(matches!(
            addressed(&wire, 8),
            Ok(Message::Offer {
                sender: 3,
                target: 8,
                task: 2,
                direct: true,
                count: 1
            })
        ));
        assert!(addressed(&wire, 3).is_err());
        for i in 0..wire.len() {
            if i != 24 {
                assert!(parse(&wire[..i]).is_none());
            }
        }
        wire[24] = 0x2a;
        assert!(parse(&wire).is_none());
        wire[24] = 0x2f;
        wire[4] = 18;
        assert!(parse(&wire).is_none());
    }
}
