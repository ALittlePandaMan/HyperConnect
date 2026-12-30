//! Cache one complete metadata index, never photo/video bytes. Only the
//! active Windows user with the same account and cloud session can resume.
use super::{PhotoCatalog, Transport};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};
const FILE: &str = "gallery-v1.dpapi";
const LIMIT: usize = 32 * 1024 * 1024;
const TTL: u64 = 4 * 60 * 60;

pub(in crate::personal::cloud) fn clear(root: &Path) {
    let _ = std::fs::remove_file(root.join(FILE));
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) struct Cache {
    root: PathBuf,
    key: Zeroizing<[u8; 32]>,
    created: u64,
}

impl Cache {
    pub fn new(root: &Path, account: uuid::Uuid, transport: &Transport) -> Self {
        let secret = transport.persistence_secret();
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let mut scope = ring::hmac::Context::with_key(&key);
        scope.update(b"HC-RS/gallery/v1");
        scope.update(account.as_bytes());
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(scope.sign().as_ref());
        Self {
            root: root.to_owned(),
            key,
            created: now(),
        }
    }

    pub fn load(&mut self) -> Option<PhotoCatalog> {
        let mut bytes = Vec::new();
        std::fs::File::open(self.root.join(FILE))
            .ok()?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        let plain = Zeroizing::new(transform(&bytes, &self.key, false)?);
        let timestamp = u64::from_le_bytes(plain.get(..8)?.try_into().ok()?);
        if now().checked_sub(timestamp)? > TTL {
            return None;
        }
        let catalog = PhotoCatalog::from_snapshot(&plain[8..])?;
        self.created = timestamp;
        Some(catalog)
    }

    pub fn save(&self, catalog: &PhotoCatalog) -> Option<()> {
        let data = Zeroizing::new(catalog.snapshot()?);
        if data.len() + 8 > LIMIT {
            return None;
        }
        let mut plain = Zeroizing::new(self.created.to_le_bytes().to_vec());
        plain.extend_from_slice(&data);
        let encrypted = transform(&plain, &self.key, true)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.root).ok()?;
        file.write_all(&encrypted).ok()?;
        file.persist(self.root.join(FILE)).ok()?;
        Some(())
    }
    pub fn reset(&mut self) {
        self.created = now();
        clear(&self.root);
    }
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
        std::slice::from_raw_parts_mut(out.pbData, len).zeroize();
        LocalFree(out.pbData.cast());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_bound_to_the_session_and_tamper_evident() {
        let key = [9; 32];
        let mut bytes = transform(b"metadata", &key, true).unwrap();
        assert_eq!(transform(&bytes, &key, false).unwrap(), b"metadata");
        assert!(transform(&bytes, &[8; 32], false).is_none());
        bytes[32] ^= 1;
        assert!(transform(&bytes, &key, false).is_none());
    }
}
