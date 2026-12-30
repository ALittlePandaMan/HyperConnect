//! Account-bound signing and peer checks for the native LAN library.
use super::*;
use anyhow::{Context, ensure};
use mi_lan::identity::{DeviceIdentity, VerifyingKey};
use std::sync::Mutex;
use std::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

struct Peer {
    short: String,
    leaf: Vec<u8>,
    device: [u8; 32],
}

// Only one remote identity is permitted per physical session. An eight-hex
// discovery suffix is never sufficient for trust or reconnect.
struct Signer {
    kind: PcKind,
    profile: Uuid,
    owner: Zeroizing<String>,
    issuer: Zeroizing<Vec<u8>>,
    leaf: Zeroizing<Vec<u8>>,
    device: [u8; 32],
    expected: Option<[u8; 32]>,
    peer: Mutex<Option<Peer>>,
    deadline: Instant,
}
impl Signer {
    fn sign(&self, msg: &[u8]) -> anyhow::Result<Vec<u8>> {
        ensure!(Instant::now() < self.deadline, "login expired");
        let key = PcKey::open(Some(self.profile), self.kind, false)?;
        check_leaf(&self.issuer, &self.leaf, &key, &self.owner)?;
        key.sign(msg)
            .map_err(|_| anyhow::anyhow!("PC signature unavailable"))
    }
    fn peer(
        &self,
        der: &[u8],
        ty: u32,
        expected: Option<&str>,
    ) -> anyhow::Result<(Peer, VerifyingKey)> {
        ensure!(
            Instant::now() < self.deadline
                && mi_lan::discovery::mobile_peer(ty)
                && der.len() <= 8192,
            "invalid phone session"
        );
        let authority = account_key(&self.issuer)?;
        let leaf = account_key(der)?;
        ensure!(
            !leaf.is_ca()
                && leaf.issuer() == authority.subject()
                && leaf.signature_algorithm == leaf.tbs_certificate.signature
                && leaf.signature_algorithm.algorithm
                    == x509_parser::oid_registry::OID_SIG_ECDSA_WITH_SHA256
                && leaf
                    .key_usage()?
                    .is_none_or(|k| k.value.digital_signature()),
            "unexpected phone issuer"
        );
        leaf.verify_signature(Some(authority.public_key()))?;
        let mut names = leaf.subject().iter_common_name();
        let cn = names.next().context("missing phone identity")?.as_str()?;
        let parts = cn.split('.').collect::<Vec<_>>();
        ensure!(
            names.next().is_none()
                && matches!(parts.len(), 4 | 5)
                && parts[0] == "lyra"
                && parts[3] == ty.to_string()
                && (parts.len() == 4 || parts[4].parse::<u32>()? & 1 == 0),
            "invalid phone subject"
        );
        let mut sha = ring::digest::Context::new(&SHA256);
        sha.update(parts[2].as_bytes());
        sha.update(self.owner.as_bytes());
        ensure!(
            parts[1] == URL_SAFE_NO_PAD.encode(sha.finish()),
            "different account"
        );
        let device: [u8; 32] = URL_SAFE_NO_PAD
            .decode(parts[2])?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid device id"))?;
        ensure!(
            self.expected.is_none_or(|d| d == device) && device != self.device,
            "different device"
        );
        let short = hex::encode_upper(&device[..4]);
        ensure!(expected == Some(short.as_str()), "wrong physical endpoint");
        let public = VerifyingKey::from_sec1_bytes(&leaf.public_key().subject_public_key.data)?;
        Ok((
            Peer {
                short,
                leaf: der.to_vec(),
                device,
            },
            public,
        ))
    }
}
impl DeviceIdentity for Signer {
    fn full_id(&self) -> String {
        hex::encode_upper(self.device)
    }
    fn account_id(&self) -> String {
        hex::encode_upper(digest(&SHA256, self.owner.as_bytes()))
    }
    fn uid_feature(&self) -> Vec<u8> {
        mi_lan::protocol::messages::lyra::uid_feature(&self.owner)
    }
    fn certificate(&self) -> Vec<u8> {
        self.leaf.to_vec()
    }
    fn sign_network(&self, msg: &[u8]) -> anyhow::Result<Vec<u8>> {
        ensure!(msg.len() == 32, "invalid networking challenge");
        self.sign(msg)
    }
    fn sign_pair(&self, msg: &[u8]) -> anyhow::Result<Vec<u8>> {
        ensure!(
            msg.len() == 130 && msg[..65] != msg[65..],
            "invalid pairing challenge"
        );
        for point in msg.as_chunks::<65>().0 {
            VerifyingKey::from_sec1_bytes(point)?;
        }
        self.sign(msg)
    }
    fn validate_peer_certificate(
        &self,
        der: &[u8],
        ty: u32,
        short: Option<&str>,
    ) -> anyhow::Result<(String, VerifyingKey)> {
        let (peer, key) = self.peer(der, ty, short)?;
        Ok((peer.short, key))
    }
    fn cache_peer_certificate(&self, der: &[u8], short: &str, ty: u32) -> anyhow::Result<()> {
        let (peer, _) = self.peer(der, ty, Some(short))?;
        let mut slot = self.peer.lock().map_err(|_| anyhow::anyhow!("closed"))?;
        ensure!(
            slot.as_ref()
                .is_none_or(|p| p.device == peer.device && p.leaf == peer.leaf),
            "phone changed"
        );
        *slot = Some(peer);
        Ok(())
    }
    fn load_peer_public_key(&self, short: &str, ty: u32) -> anyhow::Result<Option<VerifyingKey>> {
        let slot = self.peer.lock().map_err(|_| anyhow::anyhow!("closed"))?;
        slot.as_ref()
            .map(|p| self.peer(&p.leaf, ty, Some(short)).map(|(_, k)| k))
            .transpose()
    }
    fn verified_device(&self) -> Option<[u8; 32]> {
        self.peer.lock().ok()?.as_ref().map(|p| p.device)
    }
}

impl ServiceSession {
    /// Build a signer for *one* new session using this program's own PC key.
    /// Only invoke after the user has explicitly enrolled the PC.
    pub fn lan_account(
        &self,
        root: &Path,
        expected: Option<[u8; 32]>,
        deadline: Instant,
    ) -> Result<mi_lan::identity::Account> {
        let kind = self.pc_kind(root)?;
        if !self.has_service_scope() || deadline <= Instant::now() {
            return Err(Failure::SessionExpired);
        }
        let leaf = Vault::for_root(root)
            .pc_leaf(self.profile, kind)
            .ok_or(Failure::Configuration)?;
        let key = PcKey::open(Some(self.profile), kind, false)?;
        check_leaf(&self.issuer, &leaf, &key, &self.owner)?;
        let device = URL_SAFE_NO_PAD
            .decode(binding(&key, &self.owner).0)
            .map_err(|_| Failure::Invalid)?
            .try_into()
            .map_err(|_| Failure::Invalid)?;
        Ok(mi_lan::identity::Account::enrolled_pc(
            Signer {
                kind,
                profile: self.profile,
                owner: self.owner.clone(),
                issuer: self.issuer.clone(),
                leaf,
                device,
                expected,
                peer: Mutex::new(None),
                deadline,
            },
            kind,
        ))
    }
}
