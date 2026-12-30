//! Last explicitly connected phone. A discovery id is only a lookup hint.
//! Reconnect always verifies the full device identity on a fresh connection.
use super::{Identity, vault::Vault};
use ring::digest::{SHA256, digest};
use std::path::Path;

#[derive(Clone, PartialEq, Eq)]
pub struct PhoneBinding([u8; 112]);

impl PhoneBinding {
    pub fn load(root: &Path, user: &Identity) -> Option<Self> {
        let record = Vault::for_root(root).last_peer()?;
        let profile = user.cloud_profile()?;
        (record[..16] == profile.as_bytes()[..]).then_some(Self(record))
    }

    pub fn discovery_id(&self) -> String {
        hex::encode(&self.0[16..48])
    }
    pub fn expected_phone(&self) -> [u8; 32] {
        self.0[48..80].try_into().unwrap()
    }
    pub fn allows(&self, dir: &Path) -> bool {
        self.0[80..] == digest(&SHA256, dir.as_os_str().as_encoded_bytes()).as_ref()[..]
    }
    pub fn new(user: &Identity, id: &str, verified: [u8; 32]) -> Option<Self> {
        let mut record = [0; 112];
        record[..16].copy_from_slice(user.cloud_profile()?.as_bytes());
        hex::decode_to_slice(id, &mut record[16..48]).ok()?;
        record[48..80].copy_from_slice(&verified);
        Some(Self(record))
    }
    pub fn trust_directory(&mut self, dir: &Path) {
        self.0[80..].copy_from_slice(digest(&SHA256, dir.as_os_str().as_encoded_bytes()).as_ref());
    }
    pub fn save(&self, root: &Path, user: &Identity) -> bool {
        user.cloud_profile()
            .is_some_and(|id| id.as_bytes()[..] == self.0[..16])
            && Vault::for_root(root).set_peer(Some(&self.0))
    }
    pub fn forget(root: &Path) -> bool {
        Vault::for_root(root).set_peer(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trust_is_scoped_to_folder_and_full_peer() {
        let mut record = PhoneBinding([0; 112]);
        record.0[48..80].fill(7);
        assert_eq!(record.expected_phone(), [7; 32]);
        let dir = Path::new("Downloads");
        assert!(!record.allows(dir));
        record.trust_directory(dir);
        assert!(record.allows(dir));
        assert!(!record.allows(Path::new("Documents")));
        assert_eq!(record.expected_phone(), [7; 32]);
    }
}
