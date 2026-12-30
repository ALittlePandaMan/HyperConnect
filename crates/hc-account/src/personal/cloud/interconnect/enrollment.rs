//! Per-user Windows PC enrollment. Never export the key, install an account
//! trust root or treat registration as proof that a phone has paired.
mod lan;
use super::vault::Vault;
use super::{Failure, Result, ServiceSession};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
pub use mi_lan::identity::PcKind;
use rcgen::{CertificateParams, DistinguishedName, DnType, PublicKeyData, SigningKey};
use ring::digest::{SHA256, digest};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::{Foundation::NTE_BAD_KEYSET, Security::Cryptography::*};

// A fresh installation enrolls as PC. Older installations have no selector,
// so the presence of their original certificate keeps them on that identity.
fn resolve_kind(selected: Option<PcKind>, legacy: impl FnOnce() -> bool) -> PcKind {
    selected.unwrap_or_else(|| {
        if legacy() {
            PcKind::OtherPc
        } else {
            PcKind::Pc
        }
    })
}

/// An application verification key bound to this user's freshly authenticated
/// IDM response, never installed as a CA or used in the TLS trust store.
pub(super) fn account_key(der: &[u8]) -> Result<x509_parser::certificate::X509Certificate<'_>> {
    use x509_parser::oid_registry::{OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY};
    let (remaining, cert) =
        x509_parser::parse_x509_certificate(der).map_err(|_| Failure::Invalid)?;
    let pk = cert.public_key();
    let curve = pk
        .algorithm
        .parameters
        .as_ref()
        .and_then(|v| v.as_oid().ok());
    if !remaining.is_empty()
        || !cert.validity().is_valid()
        || cert.subject().iter().next().is_none()
        || pk.algorithm.algorithm != OID_KEY_TYPE_EC_PUBLIC_KEY
        || curve.as_ref() != Some(&OID_EC_P256)
        || pk.subject_public_key.unused_bits != 0
        || pk.subject_public_key.data.len() != 65
        || pk.subject_public_key.data[0] != 4
        || cert
            .key_usage()
            .map_err(|_| Failure::Invalid)?
            .is_some_and(|v| !v.value.key_cert_sign() && !v.value.digital_signature())
    {
        return Err(Failure::Invalid);
    }
    Ok(cert)
}

struct Handle(usize);
impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: owns a live provider or key handle exactly once.
            unsafe {
                NCryptFreeObject(self.0);
            }
        }
    }
}

struct PcKey {
    kind: PcKind,
    key: Handle,
    _provider: Handle,
    point: [u8; 65],
}
impl PcKey {
    fn for_profile(profile: Option<uuid::Uuid>, kind: PcKind) -> Result<Self> {
        Self::open(profile, kind, true)
    }
    fn open(profile: Option<uuid::Uuid>, kind: PcKind, create: bool) -> Result<Self> {
        let name = profile.map(|p| {
            let namespace = match kind {
                PcKind::Pc => "PC",
                PcKind::OtherPc => "OtherPC",
            };
            format!("HyperConnect-RS.MiConnect.{namespace}.v1.{}\0", p.simple())
                .encode_utf16()
                .collect::<Vec<_>>()
        });
        // A null name is the ephemeral Windows KSP mode, used only by tests.
        let key_name = name.as_ref().map_or(ptr::null(), |n| n.as_ptr());
        let mut provider = Handle(0);
        let mut key = Handle(0);
        let mut blob = [0u8; 72];
        let mut used = 0;
        // SAFETY: named buffers live throughout the calls. Handles are scoped
        // to this user, with neither overwrite nor machine-wide flags.
        unsafe {
            check(NCryptOpenStorageProvider(
                &mut provider.0,
                MS_KEY_STORAGE_PROVIDER,
                0,
            ))?;
            let status = if name.is_some() {
                NCryptOpenKey(provider.0, &mut key.0, key_name, 0, NCRYPT_SILENT_FLAG)
            } else {
                NTE_BAD_KEYSET
            };
            if create && status == NTE_BAD_KEYSET {
                check(NCryptCreatePersistedKey(
                    provider.0,
                    &mut key.0,
                    NCRYPT_ECDSA_P256_ALGORITHM,
                    key_name,
                    0,
                    0,
                ))?;
                check(NCryptFinalizeKey(key.0, 0))?;
            } else {
                check(status)?;
            }
            let mut policy = [0u8; 4];
            check(NCryptGetProperty(
                key.0,
                NCRYPT_EXPORT_POLICY_PROPERTY,
                policy.as_mut_ptr(),
                4,
                &mut used,
                0,
            ))?;
            if used != 4 || policy != [0; 4] {
                return Err(Failure::Invalid);
            }
            check(NCryptExportKey(
                key.0,
                0,
                BCRYPT_ECCPUBLIC_BLOB,
                ptr::null(),
                blob.as_mut_ptr(),
                blob.len() as u32,
                &mut used,
                0,
            ))?;
        }
        if used != 72
            || blob[..4] != BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes()
            || blob[4..8] != 32u32.to_le_bytes()
        {
            return Err(Failure::Invalid);
        }
        let mut point = [0; 65];
        point[0] = 4;
        point[1..].copy_from_slice(&blob[8..]);
        Ok(Self {
            kind,
            key,
            _provider: provider,
            point,
        })
    }
}
fn check(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Failure::Invalid)
    }
}
impl PublicKeyData for PcKey {
    fn der_bytes(&self) -> &[u8] {
        &self.point
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}
impl SigningKey for PcKey {
    fn sign(&self, msg: &[u8]) -> std::result::Result<Vec<u8>, rcgen::Error> {
        let hash = digest(&SHA256, msg);
        let mut signature = [0u8; 64];
        let mut used = 0;
        // SAFETY: The KSP signs the SHA-256 digest using the previously
        // validated P-256 key. Its ECDSA signature consists of two 32-byte integers.
        let status = unsafe {
            NCryptSignHash(
                self.key.0,
                ptr::null(),
                hash.as_ref().as_ptr(),
                32,
                signature.as_mut_ptr(),
                signature.len() as u32,
                &mut used,
                NCRYPT_SILENT_FLAG,
            )
        };
        if status != 0 || used != 64 {
            return Err(rcgen::Error::RemoteKeyError);
        }
        Ok(yasna::construct_der(|w| {
            w.write_sequence(|seq| {
                seq.next().write_bigint_bytes(&signature[..32], true);
                seq.next().write_bigint_bytes(&signature[32..], true);
            })
        }))
    }
}

/// Public CSR for this installation. Keep account-derived identifiers and
/// request bytes out of Debug output, logs and the UI.
pub struct Enrollment {
    kind: PcKind,
    request: Vec<u8>,
    device_id: String,
}
impl Enrollment {
    pub(super) fn device_type(&self) -> u32 {
        self.kind as u32
    }
    pub fn csr_der(&self) -> &[u8] {
        &self.request
    }
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
}
impl ServiceSession {
    /// Explicit opt-in only. Never invoke as a side effect of cloud login.
    /// The caller should run this on a blocking worker.
    pub fn prepare_pc(&self) -> Result<Enrollment> {
        if !self.has_service_scope() {
            return Err(Failure::Denied);
        }
        let root = hc_storage::data_dir().map_err(|_| Failure::Configuration)?;
        let key = PcKey::for_profile(Some(self.profile), self.pc_kind(&root)?)?;
        prepare(&key, &self.owner)
    }
}

fn binding(key: &PcKey, account: &str) -> (String, String) {
    fn hashed(input: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(digest(&SHA256, input).as_ref())
    }
    // Stable, unique to this program's own key, unrelated to any installed
    // client identifier. Subject convention from the public Linux implementation.
    let local = format!("hyperconnect-rs-{}", hashed(&key.point));
    let device_id = hashed(local.as_bytes());
    let mut hash = ring::digest::Context::new(&SHA256);
    hash.update(device_id.as_bytes());
    hash.update(account.as_bytes());
    let account_tag = URL_SAFE_NO_PAD.encode(hash.finish().as_ref());
    let subject = format!("lyra.{account_tag}.{device_id}.{}", key.kind as u32);
    (device_id, subject)
}

fn prepare(key: &PcKey, account: &str) -> Result<Enrollment> {
    let (device_id, subject) = binding(key, account);
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, subject);
    let mut params = CertificateParams::default();
    params.distinguished_name = name;
    let csr = params
        .serialize_request(key)
        .map_err(|_| Failure::Invalid)?;
    Ok(Enrollment {
        kind: key.kind,
        request: csr.der().to_vec(),
        device_id,
    })
}

// Verify the application-level signature with the account verification
// key returned by the authenticated account request. It is never a web CA.
fn check_leaf(issuer: &[u8], der: &[u8], key: &PcKey, owner: &str) -> Result<()> {
    use x509_parser::oid_registry::OID_SIG_ECDSA_WITH_SHA256;
    let authority = account_key(issuer)?;
    let cert = account_key(der)?;
    let mut names = cert.subject().iter_common_name();
    let expected = binding(key, owner).1;
    if cert.issuer() != authority.subject()
        || names.next().and_then(|n| n.as_str().ok()) != Some(expected.as_str())
        || names.next().is_some()
        || cert.public_key().subject_public_key.data.as_ref() != key.point
        || cert.is_ca()
        || cert.signature_algorithm.algorithm != OID_SIG_ECDSA_WITH_SHA256
        || cert.signature_algorithm != cert.tbs_certificate.signature
        || cert
            .key_usage()
            .map_err(|_| Failure::Invalid)?
            .is_some_and(|u| !u.value.digital_signature())
    {
        return Err(Failure::Invalid);
    }
    cert.verify_signature(Some(authority.public_key()))
        .map_err(|_| Failure::Invalid)
}

impl ServiceSession {
    fn pc_kind(&self, root: &Path) -> Result<PcKind> {
        let vault = Vault::for_root(root);
        Ok(resolve_kind(vault.pc_selection(self.profile)?, || {
            vault.pc_leaf(self.profile, PcKind::OtherPc).is_some()
        }))
    }

    /// Restore without making a new key or registering anything. Account
    /// authentication always precedes this check. A missing key cannot be
    /// silently replaced under a certificate that was issued to another key.
    pub fn pc_registered(&self, root: &Path) -> Result<bool> {
        Ok(self.registered_pc_kind(root)?.is_some())
    }

    pub fn registered_pc_kind(&self, root: &Path) -> Result<Option<PcKind>> {
        let kind = self.pc_kind(root)?;
        if self.registered_as(root, kind)? {
            Ok(Some(kind))
        } else if Vault::for_root(root).pc_selection(self.profile)?.is_some() {
            // A selected credential disappeared. Never silently replace it.
            Err(Failure::Configuration)
        } else {
            Ok(None)
        }
    }

    fn registered_as(&self, root: &Path, kind: PcKind) -> Result<bool> {
        if !self.has_service_scope() {
            return Err(Failure::SessionExpired);
        }
        let store = Vault::for_root(root);
        let Some(leaf) = store.pc_leaf(self.profile, kind) else {
            return Ok(false);
        };
        let key = PcKey::open(Some(self.profile), kind, false)?;
        check_leaf(&self.issuer, &leaf, &key, &self.owner)?;
        Ok(true)
    }

    /// Called only by an explicit enrollment action. One request, no retry.
    /// Keep only this PC's verified public leaf in our own Windows vault.
    pub async fn register_pc(&self, root: &Path) -> Result<()> {
        if self.registered_pc_kind(root)?.is_some() {
            return Ok(());
        }
        self.register_as(root, PcKind::Pc).await
    }

    /// Explicit migration only. Keep the old enrollment intact, and select the
    /// new one only after verifying its key, account and issued certificate.
    pub async fn select_pc(&self, root: &Path, kind: PcKind, enroll: bool) -> Result<()> {
        self.current_identity(root)?;
        if !self.pc_registered(root)? {
            return Err(Failure::Configuration);
        }
        if enroll {
            self.register_as(root, kind).await?;
        }
        self.current_identity(root)?;
        if !self.registered_as(root, kind)? {
            return Err(Failure::Configuration);
        }
        Vault::for_root(root).save_pc_selection(self.profile, kind)
    }

    async fn register_as(&self, root: &Path, kind: PcKind) -> Result<()> {
        if self.registered_as(root, kind)? {
            return Ok(());
        }
        if !hc_storage::data_dir().is_ok_and(|p| p == root) {
            return Err(Failure::Configuration);
        }
        let profile = self.profile;
        let owner = self.owner.clone();
        let request = tokio::task::spawn_blocking(move || {
            prepare(&PcKey::for_profile(Some(profile), kind)?, &owner)
        })
        .await
        .map_err(|_| Failure::Invalid)??;
        self.current_identity(root)?;
        let leaf = self.native.request_pc(&request).await?;
        if !self.has_service_scope() {
            return Err(Failure::SessionExpired);
        }
        let key = PcKey::open(Some(self.profile), kind, false)?;
        check_leaf(&self.issuer, &leaf, &key, &self.owner)?;
        let vault = Vault::for_root(root);
        if !vault.save_pc_leaf(self.profile, kind, &leaf) {
            return Err(Failure::Configuration);
        }
        let readback = vault
            .pc_leaf(self.profile, kind)
            .ok_or(Failure::Configuration)?;
        if readback != leaf {
            return Err(Failure::Configuration);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_installations_use_pc_without_switching_existing_accounts() {
        assert_eq!(resolve_kind(None, || false), PcKind::Pc);
        assert_eq!(resolve_kind(None, || true), PcKind::OtherPc);
        for selected in [PcKind::Pc, PcKind::OtherPc] {
            assert_eq!(
                resolve_kind(Some(selected), || panic!("unexpected lookup")),
                selected
            );
        }
    }
    use x509_parser::{certification_request::X509CertificationRequest, prelude::FromDer};

    #[test]
    fn device_certificate_requires_current_authority_key_and_account() {
        let k = PcKey::for_profile(None, PcKind::Pc).unwrap();
        let k2 = PcKey::for_profile(None, PcKind::Pc).unwrap();
        let ca = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let other = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let attrs = CertificateParams::default();
        let unsupported = attrs
            .self_signed(&rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap())
            .unwrap();
        assert!(account_key(unsupported.der()).is_err());
        let root = attrs.self_signed(&ca).unwrap();
        let wrong = attrs.self_signed(&other).unwrap();
        let mut attrs2 = CertificateParams::default();
        attrs2.distinguished_name = DistinguishedName::new();
        attrs2
            .distinguished_name
            .push(DnType::CommonName, binding(&k, "10101").1);
        let signer = rcgen::Issuer::from_params(&attrs, &ca);
        let leaf = attrs2.signed_by(&k, &signer).unwrap();
        let (root, leaf) = (root.der().as_ref(), leaf.der().as_ref());
        let authority = account_key(root).expect("account");
        let cert = account_key(leaf).expect("pc");
        assert!(cert.issuer() == authority.subject(), "issuer");
        assert!(
            cert.subject()
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap()
                == binding(&k, "10101").1,
            "name"
        );
        assert!(
            cert.public_key().subject_public_key.data.as_ref() == k.point,
            "public point"
        );
        cert.verify_signature(Some(authority.public_key()))
            .expect("signature");
        check_leaf(root, leaf, &k, "10101").unwrap();
        assert!(check_leaf(wrong.der(), leaf, &k, "10101").is_err());
        assert!(check_leaf(root, leaf, &k2, "10101").is_err());
        assert!(check_leaf(root, leaf, &k, "10102").is_err());
        assert!(check_leaf(root, &leaf[..leaf.len() - 1], &k, "10101").is_err());
    }
    #[test]
    fn windows_ephemeral_signer_produces_verifiable_profile_bound_requests() {
        let key = PcKey::for_profile(None, PcKind::Pc).unwrap();
        let first = prepare(&key, "10101").unwrap();
        let second = prepare(&key, "10102").unwrap();
        let other = prepare(&PcKey::for_profile(None, PcKind::OtherPc).unwrap(), "10101").unwrap();
        assert_eq!(first.device_type(), 4);
        assert_eq!(other.device_type(), 21);
        let (_, csr) = X509CertificationRequest::from_der(other.csr_der()).unwrap();
        csr.verify_signature().unwrap();
        assert!(
            csr.certification_request_info
                .subject
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap()
                .ends_with(".21")
        );
        assert_eq!(first.device_id, second.device_id);
        assert_ne!(first.device_id, other.device_id);
        let read_name = |record: &Enrollment| {
            let (remaining, csr) = X509CertificationRequest::from_der(record.csr_der()).unwrap();
            assert!(remaining.is_empty());
            csr.verify_signature().unwrap();
            let info = &csr.certification_request_info;
            assert_eq!(info.subject_pki.subject_public_key.data.as_ref(), key.point);
            let name = info
                .subject
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap();
            assert!(name.starts_with("lyra.") && name.ends_with(".4"));
            name.to_owned()
        };
        assert_ne!(read_name(&first), read_name(&second));
    }
}
