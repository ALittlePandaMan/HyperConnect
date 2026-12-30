//! Inner control frames for com.xiaomi.mirror:cast. Cross-check with the
//! Windows screen handlers and HyperClix v1.1.0 mirror.proto.
//! This module does not accept network endpoints or open media sockets.
use crate::{
    recent_apps::valid_package,
    wire::{ProtoError, decode_fields, encode_bytes_field as bytes, encode_varint_field as number},
};
use thiserror::Error;

pub const CHANNEL: &str = "cast";
const SCREEN: u8 = 5;
const SCREEN_COMMAND: u8 = 12;
const APP_COMMAND: u8 = 62;
pub const VALUE_CHANGED: u8 = 15;

/// MiScreenShare ValueChanged. Only explicit lock booleans can change
/// the input gate. Ignore unrelated device status and malformed updates.
pub fn lock_change(payload: &[u8]) -> Option<(u32, bool)> {
    if payload.len() > 4096 {
        return None;
    }
    let mut kind = None;
    let mut value = None;
    for f in decode_fields(payload).ok()? {
        match f.field_number {
            1 if kind.is_none() => kind = Some(u32::try_from(f.expect_varint().ok()?).ok()?),
            6 if value.is_none() => {
                value = Some(match f.expect_varint().ok()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                })
            }
            1 | 3..=6 => return None,
            _ => {}
        }
    }
    Some((kind.filter(|k| matches!(*k, 2 | 6))?, value?))
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    #[error(transparent)]
    Wire(#[from] ProtoError),
    #[error("invalid cast control message")]
    Invalid,
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(payload.len() + 5);
    data.push(kind);
    data.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    data.extend_from_slice(payload);
    data
}
pub fn desktop() -> Vec<u8> {
    frame(SCREEN_COMMAND, &[0x18, 4])
}

/// MiScreenShare MainWindow::HandleCustomMessage sends ProtoCommand (9),
/// not ProtoKeyboard (4). Zero fields are omitted by the phone's wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigation {
    Home = 0,
    Back = 1,
    Recents = 2,
}
impl Navigation {
    pub fn encode(self, screen: u32, pressed: bool) -> Vec<u8> {
        let mut body = Vec::new();
        if screen != 0 {
            number(1, screen.into(), &mut body);
        }
        if pressed {
            number(2, 1, &mut body);
        }
        if self != Self::Home {
            number(3, self as u64, &mut body);
        }
        frame(9, &body)
    }
}
/// MiSmartShareDLL 2.0.6.644 ShowAppScreenMirror -> GenerateParallelScreenMessage
/// (RVA 1DC706, 275C5E, 27F2AB). Ask for a parallel display and let the
/// phone choose the app's orientation and initial dimensions.
pub fn application(package: &str) -> Result<Vec<u8>, Error> {
    if !valid_package(package) {
        return Err(Error::Invalid);
    }
    let mut body = Vec::new();
    number(1, 1, &mut body);
    bytes(4, package.as_bytes(), &mut body);
    Ok(frame(APP_COMMAND, &body))
}

/// Screen updates can be deltas. An absent dimension or port is not a zero.
#[derive(Default)]
pub struct ScreenUpdate {
    pub session: Option<u64>,
    pub screen: Option<u32>,
    pub configuration: Option<u32>,
    pub flags: Option<u64>,
    pub port: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub real_width: Option<u32>,
    pub real_height: Option<u32>,
    pub package: Option<String>,
    pub landscape: Option<bool>,
}
impl ScreenUpdate {
    /// Accept one complete control frame from the current authenticated channel.
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        if !(6..=65541).contains(&data.len())
            || data[0] != SCREEN
            || u32::from_le_bytes(data[1..5].try_into().unwrap()) as usize != data.len() - 5
        {
            return Err(Error::Invalid);
        }
        let mut fields = 0u32;
        let mut screen = Self::default();
        for f in decode_fields(&data[5..])? {
            let tag = f.field_number;
            if !matches!(tag, 1..=7 | 11 | 14 | 23 | 24) {
                continue;
            }
            if fields & (1 << tag) != 0 {
                return Err(Error::Invalid);
            }
            fields |= 1 << tag;
            if tag == 11 {
                let package = f.expect_string()?;
                if !package.is_empty() {
                    if !valid_package(&package) {
                        return Err(Error::Invalid);
                    }
                    screen.package = Some(package);
                }
                continue;
            }
            let value = f.expect_varint()?;
            let small = || u32::try_from(value).map_err(|_| Error::Invalid);
            match tag {
                1 => screen.session = Some(value),
                2 => screen.screen = Some(small()?),
                3 => screen.configuration = Some(small()?),
                4 => screen.flags = Some(value),
                5 => screen.port = Some(u16::try_from(value).map_err(|_| Error::Invalid)?),
                6 | 7 | 23 | 24 if value > 8192 => return Err(Error::Invalid),
                6 => screen.width = Some(small()?),
                7 => screen.height = Some(small()?),
                14 => screen.landscape = Some(value != 0),
                23 => screen.real_width = Some(small()?),
                24 => screen.real_height = Some(small()?),
                _ => unreachable!(),
            }
        }
        if fields == 0 {
            return Err(Error::Invalid);
        }
        Ok(screen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_uses_display_commands_and_retains_empty_home_release() {
        assert_eq!(Navigation::Home.encode(0, true), [9, 2, 0, 0, 0, 16, 1]);
        assert_eq!(Navigation::Home.encode(0, false), [9, 0, 0, 0, 0]);
        assert_eq!(
            Navigation::Back.encode(7, true),
            [9, 6, 0, 0, 0, 8, 7, 16, 1, 24, 1]
        );
        assert_eq!(
            Navigation::Back.encode(7, false),
            [9, 4, 0, 0, 0, 8, 7, 24, 1]
        );
        assert_eq!(
            Navigation::Recents.encode(0, true),
            [9, 4, 0, 0, 0, 16, 1, 24, 2]
        );
        assert_eq!(Navigation::Recents.encode(0, false), [9, 2, 0, 0, 0, 24, 2]);
    }
    #[test]
    fn device_lock_is_explicit_and_size_updates_are_bounded() {
        assert_eq!(lock_change(&[8, 6, 48, 1]), Some((6, true)));
        assert_eq!(lock_change(&[8, 2, 48, 0]), Some((2, false)));
        for invalid in [
            &[8, 6][..],
            &[8, 7, 48, 0],
            &[8, 6, 48, 0, 48, 1],
            &[8, 2, 48, 2],
        ] {
            assert_eq!(lock_change(invalid), None);
        }
        let mut fields = vec![];
        number(23, 1280, &mut fields);
        number(24, 720, &mut fields);
        let u = ScreenUpdate::parse(&frame(SCREEN, &fields)).unwrap();
        assert_eq!((u.real_width, u.real_height), (Some(1280), Some(720)));
    }
    #[test]
    fn applications_request_parallel_screen_without_forcing_phone_resolution() {
        assert_eq!(desktop(), [12, 2, 0, 0, 0, 24, 4]);
        assert_eq!(
            application("a.b").unwrap(),
            [62, 7, 0, 0, 0, 8, 1, 34, 3, 97, 46, 98]
        );
        assert!(application("a/b").is_err());
    }
    #[test]
    fn updates_preserve_missing_fields_and_reject_repeated_or_wrapped_values() {
        let update = ScreenUpdate::parse(&frame(SCREEN, &[8, 7, 16, 2, 48, 128, 10])).unwrap();
        assert_eq!(update.width, Some(1280));
        assert_eq!(update.height, None);
        assert_eq!(update.port, None);
        for raw in [
            vec![8, 1, 8, 2],
            vec![40, 128, 128, 4],
            vec![56, 129, 64],
            vec![10, 1, 2],
        ] {
            assert!(ScreenUpdate::parse(&frame(SCREEN, &raw)).is_err());
        }
        assert!(ScreenUpdate::parse(&desktop()).is_err());
    }
}
