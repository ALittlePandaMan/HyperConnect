//! Persist only sessions acquired by this app, under the current Windows user.
use super::*;
use cookie::{Cookie, time::OffsetDateTime};
use cookie_store::{CookieDomain, CookieExpiration, CookieStore as Store};
use reqwest::header::HeaderValue;
use serde::Serialize;
use std::{
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroize;

const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
// A persistent account grant can outlive the individual cloud service.
// This is an upper bound only. The issuer's earlier expiry always wins.
fn retention(service: Service) -> Duration {
    match service {
        Service::Passport => Duration::from_secs(90 * 24 * 60 * 60),
        Service::Cloud | Service::Find => MAX_AGE,
    }
}

pub(super) fn account_ceiling() -> Option<u64> {
    unix_seconds()?.checked_add(retention(Service::Passport).as_secs())
}

const MAX_BYTES: usize = 2560;
const VERSION: u8 = 1;
static VAULT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Default)]
pub(super) struct Vault {
    enabled: bool,
}

fn unix_seconds() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

fn endpoint(service: Service) -> Option<Url> {
    Url::parse(match service {
        Service::Cloud => RETURN,
        Service::Find => FIND_RETURN,
        Service::Passport => INIT,
    })
    .ok()
}

fn target(service: Service) -> Option<&'static str> {
    match service {
        Service::Cloud => Some("HyperConnect-RS:Xiaomi:micloud:v1"),
        Service::Find => Some("HyperConnect-RS:Xiaomi:find:v1"),
        Service::Passport => Some("HyperConnect-RS:Xiaomi:account-sso:v1"),
    }
}

fn authorization_cookie(name: &str, service: Service) -> bool {
    match service {
        Service::Cloud => matches!(name, "serviceToken" | "micloud_serviceToken"),
        Service::Find => matches!(name, "serviceToken" | "i.mi.com_serviceToken"),
        Service::Passport => false,
    }
}

// This jar is only used for the client's own Xiaomi Account HTTP flow. Never
// send account cookies to a service callback, photo host or map request.
fn account_endpoint(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match (url.domain(), url.path()) {
        (Some("account.xiaomi.com"), "/pass/serviceLogin" | "/longPolling/loginUrl") => true,
        (Some(host), "/lp/s") => host
            .strip_suffix(".lp.account.xiaomi.com")
            .is_some_and(|dc| {
                (1..=16).contains(&dc.len()) && dc.bytes().all(|b| b.is_ascii_alphanumeric())
            }),
        _ => false,
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct SavedCookie {
    value: String,
    expiry: u64,
}

impl Drop for SavedCookie {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl SavedCookie {
    fn capture(stored: &cookie_store::Cookie<'_>) -> Option<Self> {
        let CookieExpiration::AtUtc(expiry) = stored.expires else {
            return None;
        };
        let expiry = expiry.unix_timestamp().try_into().ok()?;
        let mut cookie = Cookie::new(stored.name(), stored.value());
        cookie.set_path(String::from(stored.path.clone()));
        if let CookieDomain::Suffix(domain) = &stored.domain {
            cookie.set_domain(domain.as_str());
        }
        if let Some(http_only) = stored.http_only() {
            cookie.set_http_only(http_only);
        }
        Some(Self {
            value: cookie.to_string(),
            expiry,
        })
    }

    fn is_auth(&self, service: Service) -> bool {
        Cookie::parse(self.value.as_str()).is_ok_and(|c| {
            authorization_cookie(c.name(), service) && !matches!(c.value(), "" | "null" | "deleted")
        })
    }
}

/// One jar handles HTTP and persistence for an independently approved service.
pub(super) struct SessionJar {
    service: Service,
    inner: Mutex<JarState>,
}

#[derive(Default)]
struct JarState {
    cookies: Store,
    changed: bool,
    persistence: Option<Persistence>,
}

struct Persistence {
    vault: Vault,
    owner: Zeroizing<String>,
    secret: Option<Zeroizing<String>>,
    stop: watch::Receiver<bool>,
    ceiling: u64,
}

impl SessionJar {
    pub(super) fn new(service: Service) -> Self {
        Self {
            service,
            inner: Mutex::new(JarState::default()),
        }
    }

    fn insert(
        &self,
        store: &mut Store,
        origin: &Url,
        input: &str,
        ceiling: OffsetDateTime,
        restored_expiry: Option<OffsetDateTime>,
    ) -> bool {
        let Ok(mut cookie) = Cookie::parse(input) else {
            return false;
        };
        let domains: &[&str] = match self.service {
            Service::Cloud => &["micloud.xiaomi.net", "xiaomi.net"],
            Service::Find => &["mi.com"],
            Service::Passport => &["account.xiaomi.com", "xiaomi.com"],
        };
        if cookie.domain().is_some_and(|domain| {
            !origin
                .host_str()
                .is_some_and(|host| domain.eq_ignore_ascii_case(host))
                && !domains
                    .iter()
                    .any(|parent| domain.eq_ignore_ascii_case(parent))
        }) {
            return false;
        }
        cookie.set_secure(true);
        let Ok(mut parsed) = cookie_store::Cookie::try_from_raw_cookie(&cookie, origin) else {
            return false;
        };
        // An account session cookie without an explicit lifetime stays in
        // memory. Never promote it to a persistent SSO grant.
        if self.service == Service::Passport
            && restored_expiry.is_none()
            && matches!(parsed.expires, CookieExpiration::SessionEnd)
        {
            return store.insert(parsed.into_owned(), origin).is_ok();
        }
        let expiry = restored_expiry.unwrap_or_else(|| match parsed.expires {
            CookieExpiration::AtUtc(expiry) => expiry.min(ceiling),
            CookieExpiration::SessionEnd => ceiling,
        });
        parsed.expires = CookieExpiration::AtUtc(expiry.min(ceiling));
        store.insert(parsed.into_owned(), origin).is_ok()
    }

    pub(super) fn remember_account(
        &self,
        vault: &Vault,
        owner: Zeroizing<String>,
        stop: &watch::Receiver<bool>,
        ceiling: u64,
    ) -> bool {
        self.service == Service::Passport
            && self
                .start_persistence(vault, owner, None, stop, ceiling)
                .is_some()
    }

    pub(super) fn save_verified(
        &self,
        vault: &Vault,
        owner: Zeroizing<String>,
        secret: Option<Zeroizing<String>>,
        stop: &watch::Receiver<bool>,
    ) -> Option<Instant> {
        let ceiling = unix_seconds()?.checked_add(MAX_AGE.as_secs())?;
        self.start_persistence(vault, owner, secret, stop, ceiling)
    }

    pub(super) fn remember(
        &self,
        vault: &Vault,
        owner: Zeroizing<String>,
        secret: Option<Zeroizing<String>>,
        stop: &watch::Receiver<bool>,
        ceiling: u64,
    ) {
        self.start_persistence(vault, owner, secret, stop, ceiling);
    }

    fn start_persistence(
        &self,
        vault: &Vault,
        owner: Zeroizing<String>,
        secret: Option<Zeroizing<String>>,
        stop: &watch::Receiver<bool>,
        ceiling: u64,
    ) -> Option<Instant> {
        if !vault.enabled {
            return None;
        }
        let mut state = self.inner.lock().ok()?;
        state.persistence = Some(Persistence {
            vault: *vault,
            owner,
            secret,
            stop: stop.clone(),
            ceiling,
        });
        state.changed = true;
        state.checkpoint(self.service)
    }

    // Do not let a late response from a retired service overwrite a fresh grant.
    pub(super) fn retire(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.persistence = None;
        }
    }

    pub(super) fn checkpoint(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.checkpoint(self.service);
        }
    }
}

impl JarState {
    fn snapshot(&self, service: Service) -> Option<Vec<SavedCookie>> {
        if service == Service::Passport {
            // Only cookies actually eligible for serviceLogin. In particular,
            // host-only poll cookies and issue-path cookies cannot migrate.
            let url = endpoint(service)?;
            return Some(
                self.cookies
                    .matches(&url)
                    .into_iter()
                    .filter_map(SavedCookie::capture)
                    .collect(),
            );
        }
        self.cookies
            .iter_unexpired()
            .map(SavedCookie::capture)
            .collect()
    }
    fn checkpoint(&mut self, service: Service) -> Option<Instant> {
        let config = self.persistence.as_ref().filter(|_| self.changed)?;
        let cookies = self.snapshot(service)?;
        let deadline = config.vault.save(service, &cookies, config)?;
        self.changed = false;
        Some(deadline)
    }
}

impl CookieStore for SessionJar {
    fn set_cookies(&self, values: &mut dyn Iterator<Item = &HeaderValue>, origin: &Url) {
        let Some(endpoint) = endpoint(self.service) else {
            return;
        };
        let allowed = if self.service == Service::Passport {
            account_endpoint(origin)
        } else {
            origin.origin() == endpoint.origin()
        };
        if !allowed {
            return;
        }
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let ceiling = OffsetDateTime::now_utc() + retention(self.service);
        for value in values {
            if let Ok(input) = value.to_str() {
                let inserted = self.insert(&mut state.cookies, origin, input, ceiling, None);
                state.changed |= inserted;
            }
        }
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let endpoint = endpoint(self.service)?;
        if self.service == Service::Passport && !account_endpoint(url) {
            return None;
        }
        if self.service != Service::Passport
            && url.origin() != endpoint.origin()
            && !(self.service == Service::Cloud
                && url.scheme() == "https"
                && url.port_or_known_default() == Some(443)
                && (url.host_str() == Some(super::access::REGION_HOST)
                    || url.host_str() == Some(super::access::TODO_HOST)
                        && super::access::is_todo_path(url.path())
                    || url.host_str() == Some(super::access::NOTE_FILE_HOST)
                        && super::access::is_note_file_path(url.path())))
        {
            return None;
        }
        let state = self.inner.lock().ok()?;
        let mut matches = state.cookies.matches(url);
        if self.service == Service::Passport && url.path() == "/pass/serviceLogin" {
            // The QR issuer may set the same name at several domain/path
            // scopes. Prefer the longest matching path, then the most
            // specific domain, independently of hash-map iteration order.
            let specificity = |c: &cookie_store::Cookie<'_>| {
                (
                    c.path.len(),
                    c.domain.as_cow().map_or(0, |d| d.len()),
                    matches!(&c.domain, CookieDomain::HostOnly(_)),
                )
            };
            matches.sort_unstable_by(|a, b| {
                a.name()
                    .cmp(b.name())
                    .then_with(|| specificity(b).cmp(&specificity(a)))
            });
            matches.dedup_by(|a, b| a.name() == b.name());
        }
        let header = Zeroizing::new(
            matches
                .into_iter()
                .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
                .collect::<Vec<_>>()
                .join("; "),
        );
        if header.is_empty() {
            return None;
        }
        let mut header = HeaderValue::from_str(header.as_str()).ok()?;
        header.set_sensitive(true);
        Some(header)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Saved {
    version: u8,
    service: String,
    saved_at: u64,
    pub(super) expires_at: u64,
    pub(super) owner: String,
    secret: Option<String>,
    cookies: Vec<SavedCookie>,
}
impl Drop for Saved {
    fn drop(&mut self) {
        self.owner.zeroize();
        if let Some(secret) = self.secret.as_mut() {
            secret.zeroize();
        }
    }
}

impl Saved {
    fn remaining(&self, service: Service, now: u64) -> Option<Duration> {
        if self.version != VERSION
            || self.service != service.name()
            || now < self.saved_at
            || self.expires_at.saturating_sub(self.saved_at) > retention(service).as_secs()
            || self.expires_at <= now
            || self.cookies.len() > 20
            || !matches!(self.owner.parse::<u64>(),Ok(id) if id>=10000 && id.to_string()==self.owner)
            || (service == Service::Cloud) != self.secret.is_some()
        {
            return None;
        }
        Some(Duration::from_secs(self.expires_at - now))
    }

    pub(super) fn open(
        mut self,
        service: Service,
    ) -> Result<(Identity, SessionClient, Option<SessionSecret>)> {
        let now = unix_seconds().ok_or(Failure::SessionExpired)?;
        let remaining = self
            .remaining(service, now)
            .ok_or(Failure::SessionExpired)?;
        let origin = endpoint(service).ok_or(Failure::Invalid)?;
        let jar = Arc::new(SessionJar::new(service));
        let ceiling = OffsetDateTime::from_unix_timestamp(self.expires_at as i64)
            .map_err(|_| Failure::Invalid)?;
        let mut cookies = Store::default();
        let mut has_auth = false;
        for cookie in &self.cookies {
            if cookie.expiry > now {
                let expiry = OffsetDateTime::from_unix_timestamp(cookie.expiry as i64)
                    .map_err(|_| Failure::Invalid)?;
                if !jar.insert(&mut cookies, &origin, &cookie.value, ceiling, Some(expiry)) {
                    return Err(Failure::Invalid);
                }
                has_auth |= cookie.is_auth(service);
            }
        }
        if service == Service::Passport {
            // Even a valid persisted context only permits asking Xiaomi for a
            // new decision. It is never accepted as service authentication.
            if cookies.matches(&origin).is_empty() {
                return Err(Failure::SessionExpired);
            }
        } else if !has_auth {
            return Err(Failure::SessionExpired);
        }
        jar.inner.lock().map_err(|_| Failure::Invalid)?.cookies = cookies;
        let suffix = (self.owner.parse::<u64>().map_err(|_| Failure::Invalid)? % 1000) as u16;
        let user = Identity {
            cloud_profile: None,
            suffix,
            deadline: Instant::now() + remaining,
        };
        let session = SessionClient {
            unauthorized: Default::default(),
            client: session_client(jar.clone())?,
            jar,
        };
        let secret = self
            .secret
            .take()
            .map(|secret| SessionSecret(Zeroizing::new(secret)));
        Ok((user, session, secret))
    }
}

impl Vault {
    pub(super) fn for_root(root: &Path) -> Self {
        // Benchmarks and temporary profiles have no credentials.
        let enabled = cfg!(windows) && hc_storage::data_dir().is_ok_and(|path| path == root);
        Self { enabled }
    }

    // Only the certificate issued to this installation, never a session
    // credential. Re-validate against the live account key on every login.
    #[cfg(windows)]
    fn pc_slot(profile: uuid::Uuid, kind: mi_lan::identity::PcKind) -> String {
        use mi_lan::identity::PcKind;
        let label = match kind {
            PcKind::Pc => "PC.Certificate",
            PcKind::OtherPc => "OtherPC.Certificate",
        };
        format!("HyperConnect-RS.MiConnect.{label}.v1.{}", profile.simple())
    }

    #[cfg(windows)]
    fn pc_selection_slot(profile: uuid::Uuid) -> String {
        format!(
            "HyperConnect-RS.MiConnect.SelectedPC.v1.{}",
            profile.simple()
        )
    }

    #[cfg(windows)]
    pub(super) fn pc_selection(
        &self,
        profile: uuid::Uuid,
    ) -> Result<Option<mi_lan::identity::PcKind>> {
        use mi_lan::identity::PcKind;
        if !self.enabled || profile.is_nil() {
            return Err(Failure::Configuration);
        }
        let _guard = VAULT_LOCK.lock().map_err(|_| Failure::Configuration)?;
        match platform::read(&Self::pc_selection_slot(profile))
            .as_deref()
            .map(Vec::as_slice)
        {
            None => Ok(None),
            Some([4]) => Ok(Some(PcKind::Pc)),
            Some([21]) => Ok(Some(PcKind::OtherPc)),
            _ => Err(Failure::Invalid),
        }
    }

    #[cfg(windows)]
    pub(super) fn save_pc_selection(
        &self,
        profile: uuid::Uuid,
        kind: mi_lan::identity::PcKind,
    ) -> Result<()> {
        if !self.enabled || profile.is_nil() {
            return Err(Failure::Configuration);
        }
        let _guard = VAULT_LOCK.lock().map_err(|_| Failure::Configuration)?;
        if !platform::write(&Self::pc_selection_slot(profile), &[kind as u8]) {
            return Err(Failure::Configuration);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn pc_leaf(
        &self,
        profile: uuid::Uuid,
        kind: mi_lan::identity::PcKind,
    ) -> Option<Zeroizing<Vec<u8>>> {
        if !self.enabled || profile.is_nil() {
            return None;
        }
        let _guard = VAULT_LOCK.lock().ok()?;
        platform::read(&Self::pc_slot(profile, kind))
    }

    #[cfg(windows)]
    pub(super) fn save_pc_leaf(
        &self,
        profile: uuid::Uuid,
        kind: mi_lan::identity::PcKind,
        der: &[u8],
    ) -> bool {
        if !self.enabled || profile.is_nil() || der.is_empty() || der.len() > MAX_BYTES {
            return false;
        }
        VAULT_LOCK
            .lock()
            .is_ok_and(|_guard| platform::write(&Self::pc_slot(profile, kind), der))
    }

    pub(super) fn last_peer(&self) -> Option<[u8; 112]> {
        if !self.enabled {
            return None;
        }
        let _guard = VAULT_LOCK.lock().ok()?;
        platform::read(LAN_PEER)?.as_slice().try_into().ok()
    }
    pub(super) fn set_peer(&self, record: Option<&[u8; 112]>) -> bool {
        self.enabled
            && VAULT_LOCK.lock().is_ok_and(|_guard| match record {
                Some(bytes) => platform::write(LAN_PEER, bytes),
                None => platform::remove(LAN_PEER),
            })
    }
    pub(super) fn read(&self, service: Service) -> Option<Saved> {
        let name = target(service).filter(|_| self.enabled)?;
        let _guard = VAULT_LOCK.lock().ok()?;
        let bytes = platform::read(name)?;
        let saved = serde_json::from_slice::<Saved>(&bytes).ok();
        if saved
            .as_ref()
            .and_then(|s| s.remaining(service, unix_seconds()?))
            .is_none()
        {
            platform::remove(name);
            return None;
        }
        saved
    }

    pub(super) fn remove(&self, service: Service) -> bool {
        let Some(name) = target(service).filter(|_| self.enabled) else {
            return true;
        };
        VAULT_LOCK.lock().is_ok_and(|_guard| platform::remove(name))
    }

    fn save(
        &self,
        service: Service,
        cookies: &[SavedCookie],
        config: &Persistence,
    ) -> Option<Instant> {
        let target = target(service).filter(|_| self.enabled)?;
        let now = unix_seconds()?;
        let expiry = cookies
            .iter()
            .filter(|c| c.expiry > now && (service == Service::Passport || c.is_auth(service)))
            .map(|c| c.expiry)
            .max()?
            .min(config.ceiling);
        let saved = Saved {
            version: VERSION,
            service: service.name().into(),
            saved_at: now,
            expires_at: expiry,
            owner: config.owner.to_string(),
            secret: config.secret.as_ref().map(|secret| secret.to_string()),
            cookies: cookies
                .iter()
                .filter(|c| c.expiry > now)
                .map(|c| SavedCookie {
                    value: c.value.clone(),
                    expiry: c.expiry,
                })
                .collect(),
        };
        let remaining = saved.remaining(service, now)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&saved).ok()?);
        let _guard = VAULT_LOCK.lock().ok()?;
        if bytes.len() > MAX_BYTES || *config.stop.borrow() || !platform::write(target, &bytes) {
            return None;
        }
        Some(Instant::now() + remaining)
    }
}

const LAN_PEER: &str = "HyperConnect-RS.MiConnect.LastPeer.v1";

// Logout revokes directory consent. Keep only the account-scoped discovery
// hint and verified device fingerprint for a future login to the same account.
fn clear_peer_consent(record: &mut [u8]) -> bool {
    if record.len() != 112 {
        return false;
    }
    record[80..].fill(0);
    true
}

pub fn forget(root: &Path) -> bool {
    let vault = Vault::for_root(root);
    #[cfg(windows)]
    if vault.enabled {
        gallery::cache::clear(root);
    }
    let cloud = vault.remove(Service::Cloud);
    let find = vault.remove(Service::Find);
    let sso = vault.remove(Service::Passport);
    let peer = !vault.enabled
        || VAULT_LOCK.lock().is_ok_and(|_guard| {
            if let Some(mut record) = platform::read(LAN_PEER)
                && clear_peer_consent(&mut record)
                && platform::write(LAN_PEER, &record)
            {
                return true;
            }
            platform::remove(LAN_PEER)
        });
    cloud && find && sso && peer
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ptr;
    use windows_sys::Win32::Security::Credentials::*;

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(Some(0)).collect()
    }
    pub(super) fn read(name: &str) -> Option<Zeroizing<Vec<u8>>> {
        // The buffer returned by CredRead belongs to Credential Manager.
        let name = wide(name);
        let mut ptr = ptr::null_mut::<CREDENTIALW>();
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 || ptr.is_null()
        {
            return None;
        }
        unsafe {
            let row = &*ptr;
            let n = row.CredentialBlobSize as usize;
            let blob = row.CredentialBlob;
            let bytes = if !blob.is_null() && (1..=MAX_BYTES).contains(&n) {
                let contents = std::slice::from_raw_parts_mut(blob, n);
                let bytes = Zeroizing::new(contents.to_vec());
                contents.zeroize();
                Some(bytes)
            } else {
                None
            };
            CredFree(ptr.cast());
            bytes
        }
    }
    pub(super) fn write(name: &str, bytes: &[u8]) -> bool {
        let mut name = wide(name);
        let mut data = Zeroizing::new(bytes.to_vec());
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            CredentialBlobSize: data.len() as u32,
            CredentialBlob: data.as_mut_ptr(),
            ..Default::default()
        };
        unsafe { CredWriteW(&record, 0) != 0 }
    }
    pub(super) fn remove(name: &str) -> bool {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        let name = wide(name);
        unsafe {
            CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) != 0
                || GetLastError() == ERROR_NOT_FOUND
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logout_retains_only_scoped_phone_identity() {
        let mut record = [7; 112];
        assert!(clear_peer_consent(&mut record));
        assert_eq!(record[..80], [7; 80]);
        assert_eq!(record[80..], [0; 32]);
        assert!(!clear_peer_consent(&mut record[..79]));
    }

    #[cfg(windows)]
    #[test]
    fn notebook_profiles_have_distinct_stable_slots() {
        use mi_lan::identity::PcKind::{OtherPc, Pc};
        let a = uuid::Uuid::from_u128(1);
        let b = uuid::Uuid::from_u128(2);
        assert_eq!(
            Vault::pc_slot(a, OtherPc),
            format!(
                "HyperConnect-RS.MiConnect.OtherPC.Certificate.v1.{}",
                a.simple()
            )
        );
        assert_ne!(Vault::pc_slot(a, OtherPc), Vault::pc_slot(b, OtherPc));
        assert_ne!(Vault::pc_slot(a, Pc), Vault::pc_slot(a, OtherPc));
        assert_ne!(Vault::pc_selection_slot(a), Vault::pc_selection_slot(b));
        assert_ne!(Vault::pc_selection_slot(a), Vault::pc_slot(a, Pc));
    }

    fn receive(jar: &SessionJar, url: &Url, values: &[&str]) {
        let headers = values
            .iter()
            .map(|input| HeaderValue::from_str(input).unwrap())
            .collect::<Vec<_>>();
        jar.set_cookies(&mut headers.iter(), url);
    }

    fn snapshot(jar: &SessionJar) -> Vec<SavedCookie> {
        jar.inner
            .lock()
            .unwrap()
            .cookies
            .iter_unexpired()
            .map(|cookie| SavedCookie::capture(cookie).unwrap())
            .collect()
    }

    fn request_pairs(jar: &SessionJar, url: &Url) -> Vec<String> {
        let mut pairs: Vec<_> = jar
            .cookies(url)
            .iter()
            .flat_map(|header| header.to_str().unwrap().split("; ").map(str::to_owned))
            .collect();
        pairs.sort();
        pairs
    }

    #[test]
    fn passport_login_uses_the_most_specific_value_regardless_of_insertion_order() {
        let url = endpoint(Service::Passport).unwrap();
        let mut fields = [
            "deviceId=generic; Domain=.xiaomi.com; Path=/; Max-Age=300",
            "deviceId=desktop; Path=/pass/serviceLogin; Secure",
            "pass_ua=web; Path=/; Max-Age=300",
            "pass_ua=pc; Path=/pass/serviceLogin; Secure",
            "profile=parent; Domain=.xiaomi.com; Path=/",
            "profile=issuer; Path=/",
        ];
        for _ in 0..2 {
            let jar = SessionJar::new(Service::Passport);
            receive(&jar, &url, &fields);
            assert_eq!(
                request_pairs(&jar, &url),
                ["deviceId=desktop", "pass_ua=pc", "profile=issuer"]
            );
            assert_eq!(
                jar.inner
                    .lock()
                    .unwrap()
                    .snapshot(Service::Passport)
                    .unwrap()
                    .len(),
                2
            );
            fields.reverse();
        }
    }

    #[test]
    fn account_retention_does_not_lengthen_an_issuer_cookie() {
        let jar = SessionJar::new(Service::Passport);
        let login = endpoint(Service::Passport).unwrap();
        let now = unix_seconds().unwrap();
        receive(&jar, &login, &["account=ok; Path=/; Secure; Max-Age=90"]);
        let saved = jar
            .inner
            .lock()
            .unwrap()
            .snapshot(Service::Passport)
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert!((now + 89..=now + 92).contains(&saved[0].expiry));
        assert!(retention(Service::Passport) > retention(Service::Cloud));
    }

    #[test]
    fn only_the_issuers_persistent_login_context_survives_a_restart() {
        let jar = SessionJar::new(Service::Passport);
        let login = endpoint(Service::Passport).unwrap();
        let poll = Url::parse("https://cn1.lp.account.xiaomi.com/lp/s?k=test").unwrap();
        receive(
            &jar,
            &poll,
            &[
                "account=approved; Domain=.account.xiaomi.com; Path=/; Secure; HttpOnly; Max-Age=300",
                "poll=local; Path=/; Secure; Max-Age=300",
                "transient=local; Domain=.account.xiaomi.com; Path=/; Secure",
                "wrong=local; Domain=.xiaomi.com; Path=/longPolling; Max-Age=300",
            ],
        );
        receive(&jar, &login, &["expired=old; Max-Age=0; Path=/"]);
        assert_eq!(
            request_pairs(&jar, &login),
            ["account=approved", "transient=local"]
        );
        for bad in [
            RETURN,
            FIND_RETURN,
            "https://account.xiaomi.com/",
            "https://test.account.xiaomi.com/pass/serviceLogin",
            "http://account.xiaomi.com/pass/serviceLogin",
            "https://account.xiaomi.com:8443/pass/serviceLogin",
            "https://evilaccount.xiaomi.com/lp/s",
            "https://a.b.lp.account.xiaomi.com/lp/s",
        ] {
            let u = Url::parse(bad).unwrap();
            receive(
                &jar,
                &u,
                &["account=wrong; Domain=.xiaomi.com; Path=/; Max-Age=300"],
            );
            assert!(jar.cookies(&u).is_none());
        }
        let cookies = jar
            .inner
            .lock()
            .unwrap()
            .snapshot(Service::Passport)
            .unwrap();
        assert_eq!(cookies.len(), 1);
        let now = unix_seconds().unwrap();
        let saved = Saved {
            version: VERSION,
            service: Service::Passport.name().into(),
            saved_at: now,
            expires_at: now + 60,
            owner: "1234007".into(),
            secret: None,
            cookies,
        };
        assert!(saved.remaining(Service::Find, now).is_none());
        assert!(saved.remaining(Service::Cloud, now).is_none());
        assert!(saved.remaining(Service::Passport, now + 60).is_none());
        let (_, session, _) = saved.open(Service::Passport).unwrap();
        assert_eq!(request_pairs(&session.jar, &login), ["account=approved"]);
        assert!(!session_for(session.jar.as_ref(), &login));
        assert!(
            session
                .jar
                .cookies(&endpoint(Service::Find).unwrap())
                .is_none()
        );
        assert_eq!(snapshot(&session.jar)[0].expiry, now + 60);
    }

    #[test]
    fn restart_preserves_the_verified_session_instead_of_the_sts_receipt() {
        let now = unix_seconds().unwrap();
        let service = Service::Cloud;
        let sts = endpoint(service).unwrap();
        let privacy = sts.join("/mic/user/privacy/status/get").unwrap();
        let previous = SessionJar::new(service);
        receive(
            &previous,
            &sts,
            &[
                "serviceToken=initial; Max-Age=240; Path=/",
                "retired=old; Path=/",
            ],
        );
        receive(
            &previous,
            &privacy,
            &[
                "serviceToken=rotated; Max-Age=240; Path=/",
                "cloudSession=verification-cookie; HttpOnly",
                "retired=deleted; Max-Age=0; Path=/",
                "shared=parent-cookie; Domain=.xiaomi.net; Path=/",
                "foreign=refused; Domain=net",
            ],
        );
        let saved = Saved {
            version: VERSION,
            service: service.name().into(),
            saved_at: now,
            expires_at: now + 240,
            owner: "1234007".into(),
            secret: Some("test-only".into()),
            cookies: snapshot(&previous),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&saved).unwrap());
        let saved: Saved = serde_json::from_slice(&bytes).unwrap();
        let (_, session, _) = saved.open(service).unwrap();
        assert_eq!(
            request_pairs(&session.jar, &privacy),
            [
                "cloudSession=verification-cookie",
                "serviceToken=rotated",
                "shared=parent-cookie"
            ]
        );
        assert_eq!(
            request_pairs(&session.jar, &sts),
            ["serviceToken=rotated", "shared=parent-cookie"]
        );
        assert!(
            session
                .jar
                .cookies(&endpoint(Service::Find).unwrap())
                .is_none()
        );
    }

    #[test]
    fn sends_parent_domain_cookies_only_to_the_approved_cloud_hosts() {
        let origin = endpoint(Service::Cloud).unwrap();
        let jar = SessionJar::new(Service::Cloud);
        receive(
            &jar,
            &origin,
            &["session=synthetic; Domain=.xiaomi.net; Secure; Path=/"],
        );
        assert_eq!(request_pairs(&jar, &origin), ["session=synthetic"]);
        for blocked in [
            "https://account.xiaomi.net/",
            "https://arbitrary.micloud.xiaomi.net/",
            "https://api.micloud.xiaomi.net:8443/",
            "http://api.micloud.xiaomi.net/",
            "https://noteapi.micloud.xiaomi.net/mic/todo/pc/v1/user/records/1/redirect",
            "https://noteapi.micloud.xiaomi.net/",
            FIND_RETURN,
        ] {
            assert!(jar.cookies(&Url::parse(blocked).unwrap()).is_none());
        }
        receive(
            &jar,
            &origin,
            &["serviceToken=host-only-fixture; Secure; Path=/"],
        );
        let todo =
            Url::parse("https://noteapi.micloud.xiaomi.net/mic/todo/pc/v1/user/records").unwrap();
        assert_eq!(request_pairs(&jar, &todo), ["session=synthetic"]);
        assert!(!super::super::session_for(&jar, &todo));
    }

    #[test]
    fn saved_expiry_does_not_slide_across_restarts_and_scopes_stay_separate() {
        let now = unix_seconds().unwrap();
        let origin = endpoint(Service::Cloud).unwrap();
        let jar = SessionJar::new(Service::Cloud);
        receive(
            &jar,
            &origin,
            &["serviceToken=synthetic; Path=/; Max-Age=240"],
        );
        let saved = Saved {
            version: VERSION,
            service: Service::Cloud.name().into(),
            saved_at: now,
            expires_at: now + 240,
            owner: "1234007".into(),
            secret: Some("test-only".into()),
            cookies: snapshot(&jar),
        };
        assert!(saved.remaining(Service::Find, now).is_none());
        assert_eq!(
            saved.remaining(Service::Cloud, now + 100),
            Some(Duration::from_secs(140))
        );
        assert!(saved.remaining(Service::Cloud, now + 240).is_none());
        assert!(saved.remaining(Service::Cloud, now - 1).is_none());
        let (user, session, _) = saved.open(Service::Cloud).unwrap();
        assert_eq!(user.label(), "小米账号 · 尾号 007");
        assert!(session_for(session.jar.as_ref(), &origin));
        assert!(!session_for(
            session.jar.as_ref(),
            &endpoint(Service::Find).unwrap()
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_vault_round_trip_and_removal() {
        let target = format!("HyperConnect-RS:test:{}", uuid::Uuid::new_v4());
        assert!(platform::read(&target).is_none());
        let fixture = b"synthetic session data";
        assert!(platform::write(&target, fixture));
        let result = platform::read(&target);
        let removed = platform::remove(&target);
        assert!(removed);
        assert_eq!(
            result.as_ref().map(|value| value.as_slice()),
            Some(fixture.as_slice())
        );
        assert!(platform::read(&target).is_none());
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) fn read(_: &str) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
    pub(super) fn write(_: &str, _: &[u8]) -> bool {
        false
    }
    pub(super) fn remove(_: &str) -> bool {
        true
    }
}
