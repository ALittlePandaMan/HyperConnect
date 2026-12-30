//! Inner RecentApps frames on an already authenticated and demultiplexed
//! channel.
use crate::wire::{ProtoError, WireField, decode_fields};
use thiserror::Error;

pub const SERVICE: &str = "com.xiaomi.mirror";
pub const CHANNEL: &str = "RecentApps";
const TYPE: u8 = 0x48;
const HEADER: usize = 5;
const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_ICON: usize = 512 * 1024;
const MAX_ROWS: usize = 64;

/// Field 2, command 1. No launch, display creation or interaction here.
pub const REQUEST: [u8; 7] = [TYPE, 2, 0, 0, 0, 0x10, 1];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    #[error(transparent)]
    Wire(#[from] ProtoError),
    #[error("invalid RecentApps frame or command")]
    Envelope,
    #[error("RecentApps value exceeds local limit")]
    Limit,
    #[error("invalid or ambiguous RecentApps record")]
    Record,
}

// No Debug output for private app names, icons or package names.
#[derive(PartialEq, Eq)]
pub struct App {
    pub package: String,
    pub name: Option<String>,
    pub icon: Vec<u8>,
}
/// Extension fields are hints, never permission to open an application.
/// Keep separate from the parallel app/name arrays until association is proven.
#[derive(Default)]
pub struct Extension {
    pub identifier: Option<String>,
    pub flag_2: Option<bool>,
    pub phone_type: Option<u32>,
    pub fold_state: Option<u32>,
    pub flag_5: Option<bool>,
}
pub struct Snapshot {
    pub apps: Vec<App>,
    pub extensions: Vec<Extension>,
}

fn single<T>(slot: &mut Option<T>, value: T) -> Result<(), Error> {
    if slot.replace(value).is_some() {
        return Err(Error::Record);
    }
    Ok(())
}
fn text(f: WireField<'_>) -> Result<String, Error> {
    let field = f.field_number;
    let b = f.expect_bytes()?;
    if b.len() > 512 {
        return Err(Error::Limit);
    }
    let s = std::str::from_utf8(b).map_err(|_| ProtoError::InvalidUtf8 { field })?;
    if s.chars().any(char::is_control) {
        return Err(Error::Record);
    }
    Ok(s.to_owned())
}

pub(crate) fn valid_package(package: &str) -> bool {
    package.len() <= 255
        && package.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

fn app(data: &[u8]) -> Result<App, Error> {
    let (mut package, mut icon) = (None, None);
    for f in decode_fields(data)? {
        match f.field_number {
            2 => single(&mut package, text(f)?)?,
            4 => {
                let b = f.expect_bytes()?;
                if b.len() > MAX_ICON {
                    return Err(Error::Limit);
                }
                single(&mut icon, b)?;
            }
            _ => {}
        }
    }
    let package = package.ok_or(Error::Record)?;
    if !valid_package(&package) {
        return Err(Error::Record);
    }
    Ok(App {
        package,
        name: None,
        icon: icon.unwrap_or_default().to_vec(),
    })
}

fn list(data: &[u8]) -> Result<Vec<App>, Error> {
    let mut apps = Vec::new();
    let mut names = Vec::new();
    for f in decode_fields(data)? {
        match f.field_number {
            2 if apps.len() >= MAX_ROWS => return Err(Error::Limit),
            3 if names.len() >= MAX_ROWS => return Err(Error::Limit),
            2 => apps.push(app(f.expect_bytes()?)?),
            3 => {
                let mut name = None;
                for n in decode_fields(f.expect_bytes()?)? {
                    if n.field_number == 2 {
                        single(&mut name, text(n)?)?;
                    }
                }
                names.push(name.filter(|s| !s.trim().is_empty()));
            }
            _ => {}
        }
    }
    // Never shift a later name onto an earlier application.
    if !names.is_empty() && names.len() != apps.len() {
        return Err(Error::Record);
    }
    for (app, name) in apps.iter_mut().zip(names) {
        app.name = name;
    }
    Ok(apps)
}

fn extension(data: &[u8]) -> Result<Extension, Error> {
    let mut e = Extension::default();
    for f in decode_fields(data)? {
        match f.field_number {
            1 => single(&mut e.identifier, text(f)?)?,
            2 => single(&mut e.flag_2, f.expect_varint()? != 0)?,
            3 => single(
                &mut e.phone_type,
                u32::try_from(f.expect_varint()?).map_err(|_| Error::Record)?,
            )?,
            4 => single(
                &mut e.fold_state,
                u32::try_from(f.expect_varint()?).map_err(|_| Error::Record)?,
            )?,
            5 => single(&mut e.flag_5, f.expect_varint()? != 0)?,
            _ => {}
        }
    }
    Ok(e)
}

fn snapshot(data: &[u8]) -> Result<Snapshot, Error> {
    let (mut clip, mut cmd) = (None, None);
    let mut extensions = Vec::new();
    for f in decode_fields(data)? {
        match f.field_number {
            1 => single(&mut clip, f.expect_bytes()?)?,
            2 => single(&mut cmd, f.expect_varint()?)?,
            3 if extensions.len() >= MAX_ROWS => return Err(Error::Limit),
            3 => extensions.push(extension(f.expect_bytes()?)?),
            _ => {}
        }
    }
    if cmd != Some(2) {
        return Err(Error::Envelope);
    }
    Ok(Snapshot {
        apps: list(clip.unwrap_or_default())?,
        extensions,
    })
}

#[derive(Default)]
pub struct Decoder {
    partial: Vec<u8>,
}
impl Decoder {
    /// Consume up to one frame. On success, process any remaining bytes with
    /// another call. On error, discard the channel. No speculative resync.
    pub fn next(&mut self, bytes: &mut &[u8]) -> Result<Option<Snapshot>, Error> {
        self.append_to(HEADER, bytes);
        if self.partial.len() < HEADER {
            return Ok(None);
        }
        let len = u32::from_le_bytes(self.partial[1..HEADER].try_into().unwrap()) as usize;
        if self.partial[0] != TYPE || len < 2 {
            self.partial.clear();
            return Err(Error::Envelope);
        }
        if len > MAX_BODY {
            self.partial.clear();
            return Err(Error::Limit);
        }
        self.append_to(HEADER + len, bytes);
        if self.partial.len() < HEADER + len {
            return Ok(None);
        }
        snapshot(&std::mem::take(&mut self.partial)[HEADER..]).map(Some)
    }
    fn append_to(&mut self, limit: usize, bytes: &mut &[u8]) {
        let size = bytes.len().min(limit.saturating_sub(self.partial.len()));
        self.partial.extend_from_slice(&bytes[..size]);
        *bytes = &bytes[size..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{encode_bytes_field as b, encode_varint_field as v};

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut buf = vec![TYPE];
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(payload);
        buf
    }
    fn fixture() -> Vec<u8> {
        let mut clip = vec![];
        for pkg in [b"org.one", b"org.two"] {
            let mut entry = vec![];
            b(2, pkg, &mut entry);
            b(4, &[1, 2, 3], &mut entry);
            b(2, &entry, &mut clip);
        }
        b(3, &[], &mut clip);
        let mut name = vec![];
        b(2, "第二个".as_bytes(), &mut name);
        b(3, &name, &mut clip);
        let mut ext = vec![];
        b(1, b"org.two", &mut ext);
        v(2, 1, &mut ext);
        v(3, 4, &mut ext);
        v(4, 1, &mut ext);
        v(5, 0, &mut ext);
        let mut payload = vec![];
        b(1, &clip, &mut payload);
        v(2, 2, &mut payload);
        b(3, &ext, &mut payload);
        v(14, 3, &mut payload);
        frame(&payload)
    }
    #[test]
    fn every_split_point_and_coalesced_replies() {
        let mut data = fixture();
        let first = data.len();
        data.extend_from_slice(&frame(&[16, 2]));
        for split in 0..first {
            let mut d = Decoder::default();
            assert!(d.next(&mut &data[..split]).unwrap().is_none());
            let mut rest = &data[split..];
            let s = d.next(&mut rest).unwrap().unwrap();
            assert_eq!(s.apps.len(), 2);
            assert_eq!(s.apps[0].name, None);
            assert_eq!(s.apps[1].name.as_deref(), Some("第二个"));
            assert_eq!(s.apps[1].package, "org.two");
            assert_eq!(s.apps[1].icon, [1, 2, 3]);
            assert_eq!(s.extensions[0].phone_type, Some(4));
            assert_eq!(s.extensions[0].flag_5, Some(false));
            assert!(d.next(&mut rest).unwrap().unwrap().apps.is_empty());
            assert!(rest.is_empty());
        }
    }
    #[test]
    fn rejects_untrusted_lengths_and_wrong_channel_or_command() {
        for bytes in [
            vec![TYPE, 255, 255, 255, 255],
            vec![0x49, 2, 0, 0, 0],
            REQUEST.to_vec(),
            frame(&[16, 2, 16, 2]),
            frame(&[16, 2, 10, 3, 18, 5, 1]),
        ] {
            assert!(Decoder::default().next(&mut bytes.as_slice()).is_err());
        }
    }
    #[test]
    fn rejects_ambiguous_entries_and_oversized_icons() {
        let mut entry = vec![];
        b(2, b"a.b", &mut entry);
        let mut clip = vec![];
        b(2, &entry, &mut clip);
        b(3, &[], &mut clip);
        b(3, &[], &mut clip);
        assert!(matches!(list(&clip), Err(Error::Record)));
        b(4, &vec![0; MAX_ICON + 1], &mut entry);
        assert!(matches!(app(&entry), Err(Error::Limit)));
        for record in [
            b"\x12\x00".as_slice(),
            b"\x12\x03a/b",
            b"\x12\x01x\x12\x01z",
        ] {
            assert!(matches!(app(record), Err(Error::Record)));
        }
    }
}
