//! Display data only. A disk entry can never select a package or start a session.
use super::{Identity, PhoneBinding};
use hc_mirror::desktop::{Badge, Dock, Entry};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

const FILE: &str = "recent-apps-v1.dpapi";
const LIMIT: usize = 640 * 1024;

pub(super) fn scope(user: &Identity, binding: &PhoneBinding) -> Option<[u8; 32]> {
    Some(
        Sha256::new()
            .chain_update(b"HC-RS/recent-apps/v1")
            .chain_update(user.cloud_profile()?.as_bytes())
            .chain_update(binding.expected_phone())
            .finalize()
            .into(),
    )
}

fn transform(data: &[u8], scope: &[u8; 32], protect: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: b.len() as u32,
            pbData: b.as_ptr().cast_mut(),
        }
    }
    if data.is_empty() || data.len() > LIMIT {
        return None;
    }
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input slices are valid for this synchronous call, DPAPI only reads
    // their contents. The OS allocates the result, which we copy and LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &blob(data),
                null(),
                &blob(scope),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &blob(data),
                null_mut(),
                &blob(scope),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let len = out.cbData as usize;
        let result = (1..=LIMIT)
            .contains(&len)
            .then(|| std::slice::from_raw_parts(out.pbData, len).to_vec());
        LocalFree(out.pbData.cast());
        result
    }
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}
fn label(s: &str) -> bool {
    (1..=512).contains(&s.len()) && !s.chars().any(char::is_control)
}
fn encode(dock: &Dock, stamp: u64) -> Option<Vec<u8>> {
    fn text(out: &mut Vec<u8>, s: &str) -> Option<()> {
        if !label(s) {
            return None;
        }
        out.extend_from_slice(&(s.len() as u16).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        Some(())
    }
    if !(2..=5).contains(&dock.entries.len()) {
        return None;
    }
    let mut buf = stamp.to_le_bytes().to_vec();
    text(&mut buf, &dock.phone)?;
    buf.push((dock.entries.len() - 1) as u8);
    for app in &dock.entries[1..] {
        text(&mut buf, &app.name)?;
        if let Some(icon) = &app.icon {
            if !(1..=192).contains(&icon.edge)
                || icon.bgra.len() != (icon.edge * icon.edge * 4) as usize
            {
                return None;
            }
            buf.push(icon.edge as u8);
            buf.extend_from_slice(&icon.bgra);
        } else {
            buf.push(0);
        }
    }
    Some(buf)
}
fn decode(mut input: &[u8], at: u64) -> Option<Dock> {
    fn text(b: &mut &[u8]) -> Option<String> {
        let n = u16::from_le_bytes(b.split_off(..2)?.try_into().ok()?) as usize;
        let s = std::str::from_utf8(b.split_off(..n)?).ok()?;
        label(s).then(|| s.to_owned())
    }
    let stamp = u64::from_le_bytes(input.split_off(..8)?.try_into().ok()?);
    // This is only the last known display, not a launch capability. Retain it
    // across days offline until sign-out, forgetting or replacing the phone.
    if stamp > at {
        return None;
    }
    let phone = text(&mut input)?;
    let count = *input.split_off_first()?;
    if !(1..=4).contains(&count) {
        return None;
    }
    let mut entries = vec![Entry {
        name: "妙享桌面".into(),
        icon: None,
        enabled: true,
    }];
    for _ in 0..count {
        let name = text(&mut input)?;
        let edge = *input.split_off_first()? as u32;
        if edge > 192 {
            return None;
        }
        let icon = if edge == 0 {
            None
        } else {
            Some(Badge {
                edge,
                bgra: input.split_off(..(edge * edge * 4) as usize)?.to_vec(),
            })
        };
        entries.push(Entry {
            name,
            icon,
            enabled: true,
        });
    }
    input.is_empty().then_some(Dock { phone, entries })
}

pub(crate) fn clear(root: &Path) {
    let _ = std::fs::remove_file(root.join(FILE));
}
pub(super) fn load(root: &Path, key: &[u8; 32]) -> Option<Dock> {
    let mut sealed = Vec::new();
    std::fs::File::open(root.join(FILE))
        .ok()?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut sealed)
        .ok()?;
    decode(&transform(&sealed, key, false)?, now()?)
}
pub(super) fn save(root: &Path, key: &[u8; 32], dock: &Dock) -> Option<()> {
    if dock.entries.len() <= 1 {
        // A locked or reconnecting phone can report just the desktop.
        // It must not destroy the most recent usable offline snapshot.
        return None;
    }
    let sealed = transform(&encode(dock, now()?)?, key, true)?;
    let mut f = tempfile::NamedTempFile::new_in(root).ok()?;
    f.write_all(&sealed).ok()?;
    f.persist(root.join(FILE)).ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_scoped_bounded_and_display_only() {
        let root = tempfile::tempdir().unwrap();
        let d = Dock {
            phone: "Test".into(),
            entries: vec![
                Entry {
                    name: "妙享桌面".into(),
                    icon: None,
                    enabled: true,
                },
                Entry {
                    name: "应用".into(),
                    icon: Some(Badge {
                        edge: 4,
                        bgra: vec![111; 64],
                    }),
                    enabled: true,
                },
            ],
        };
        let data = encode(&d, 101).unwrap();
        for i in 0..data.len() {
            assert!(decode(&data[..i], 102).is_none());
        }
        assert!(decode(&data, 100).is_none());
        assert!(decode(&data, 101 + 7 * 86400).as_ref() == Some(&d));
        assert!(decode(&data, 102).as_ref() == Some(&d));
        save(root.path(), &[3; 32], &d).unwrap();
        let mut empty = d.clone();
        empty.entries.truncate(1);
        assert!(save(root.path(), &[3; 32], &empty).is_none());
        assert!(load(root.path(), &[4; 32]).is_none());
        assert!(load(root.path(), &[3; 32]).as_ref() == Some(&d));
        clear(root.path());
        assert!(load(root.path(), &[3; 32]).is_none());
    }

    #[test]
    fn reopening_restores_all_four_large_icons_without_an_active_session() {
        let root = tempfile::tempdir().unwrap();
        let key = [9; 32];
        let d = Dock {
            phone: "Test phone".into(),
            entries: (0..5)
                .map(|i| Entry {
                    name: if i == 0 {
                        "妙享桌面".into()
                    } else {
                        format!("应用 {i}")
                    },
                    enabled: true,
                    icon: (i != 0).then(|| Badge {
                        edge: 192,
                        bgra: vec![i; 192 * 192 * 4],
                    }),
                })
                .collect(),
        };
        save(root.path(), &key, &d).unwrap();
        assert!(load(root.path(), &key).as_ref() == Some(&d));
        let mut updated = d;
        updated.entries.swap(1, 4);
        save(root.path(), &key, &updated).unwrap();
        assert!(load(root.path(), &key).as_ref() == Some(&updated));
        std::fs::write(root.path().join(FILE), b"not a sealed cache").unwrap();
        assert!(load(root.path(), &key).is_none());
    }
}
