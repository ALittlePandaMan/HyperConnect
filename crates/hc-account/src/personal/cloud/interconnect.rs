//! Opt-in, in-memory account authorization for Mi Connect (mainland China).
//! Nothing here represents a device grant. No credential is loaded from the
//! installed client. For SSO use only the profile issued to HyperConnect-RS.
use super::*;
use reqwest::cookie::Jar;
use reqwest::header::HeaderValue;

mod binding;
mod idm;
pub use binding::PhoneBinding;

#[cfg(windows)]
pub mod enrollment;

const SID: &str = "miconnect";
const RETURN_TO: &str = "https://sts-idm.api.io.mi.com/sts";
// Dedicated native service grant, never read from a browser, shared jar or
// another app. Bind the returned account and encrypted user identifier to
// the *same* approval as the service challenge.
#[derive(Deserialize)]
struct NativeDecision {
    #[serde(flatten)]
    decision: Decision,
    #[serde(rename = "cUserId")]
    principal: Option<SessionSecret>,
}

pub struct Login {
    client: Client,
    qr: Session,
}
impl Login {
    pub async fn begin() -> Result<Self> {
        let client = http()?;
        let setup: Setup = json(get(&client, INIT).query(&[("sid", SID)])).await?;
        setup.check_fields(SID, setup.callback == RETURN_TO)?;
        let qr = issue(&client, setup).await?;
        Ok(Self { client, qr })
    }
    pub fn display(&self) -> (&LoginCode, Instant) {
        (&self.qr.display, self.qr.until)
    }
    /// Bind the confirmation to the entire signed-in profile. The numeric
    /// suffix displayed in the UI is never used as an account identifier.
    pub async fn confirm(self, profile: uuid::Uuid) -> Result<ServiceSession> {
        let deadline = self.qr.until;
        tokio::time::timeout_at(deadline.into(), async {
            let result: NativeDecision =
                super::confirm(&self.client, &self.qr.poll, deadline).await?;
            exchange(result, profile).await
        })
        .await
        .map_err(|_| Failure::Expired)?
    }
}

/// Request only the interconnect service, through this app's existing,
/// server-issued account context. No interactive fallback or registration.
pub async fn from_signed_in_profile(
    root: &std::path::Path,
    profile: uuid::Uuid,
) -> Result<ServiceSession> {
    let store = vault::Vault::for_root(root);
    let saved = store.read(Service::Cloud).ok_or(Failure::SessionExpired)?;
    if notes_account(&saved.owner) != profile {
        return Err(Failure::Denied);
    }
    let ceiling = saved.expires_at;
    let (cloud, ..) = saved.open(Service::Cloud)?;
    let context =
        AccountContext::restore(&store, profile, ceiling).ok_or(Failure::SessionExpired)?;
    tokio::time::timeout_at(cloud.deadline().into(), async {
        // Confirm Xiaomi's current routing for this specific native service
        // before using a saved account to request a new approval.
        let setup: Setup = json(get(&http()?, INIT).query(&[("sid", SID)])).await?;
        setup.check_fields(SID, setup.callback == RETURN_TO)?;
        let response = context
            .desktop_login(SID)
            .send()
            .await
            .map_err(|_| Failure::Network)?;
        #[cfg(test)]
        println!(
            "interconnect_sso stage=account http={}",
            response.status().as_u16()
        );
        let result: NativeDecision = crate::oidc::read_json(response).await?;
        let mut session = exchange(result, profile).await?;
        session.native.deadline = session.native.deadline.min(cloud.deadline());
        Ok(session)
    })
    .await
    .map_err(|_| Failure::Expired)?
}

async fn exchange(result: NativeDecision, profile: uuid::Uuid) -> Result<ServiceSession> {
    let (url, proof, owner) = approved(result.decision, profile)?;
    let principal = result.principal.ok_or(Failure::Invalid)?;
    // This isolated jar handles only this one fresh, authenticated response
    // from the native miconnect STS. Neither the account nor the cloud jar
    // can populate it. Do not follow an STS redirect.
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| Failure::Network)?;
    let response = get(&client, url.as_str())
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    if response.status() != reqwest::StatusCode::OK || response.url() != &url {
        return Err(Failure::Denied);
    }
    let issued = Jar::default();
    issued.set_cookies(
        &mut response
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter(),
        &url,
    );
    if let Some(receipt) = optional_receipt(response).await? {
        receipt.check()?;
    }
    let credential = ServiceCredential::from_approval(&issued, &url, principal)?;
    let native = NativeClient {
        client,
        proof,
        credential,
        deadline: Instant::now() + Duration::from_secs(120),
    };
    // Never promote an HTTP 200 or a successful account login into a
    // service authorization: only the matching IDM reply proves acceptance.
    let issuer = native.issuer().await?;
    #[cfg(windows)]
    enrollment::account_key(&issuer)?;
    #[cfg(not(windows))]
    if issuer.is_empty() {
        return Err(Failure::Invalid);
    }
    Ok(ServiceSession {
        profile,
        owner,
        native,
        issuer,
    })
}

struct ServiceCredential {
    token: Zeroizing<String>,
    principal: SessionSecret,
}
impl ServiceCredential {
    // Native IDM has a fixed token issuer (STS) and a fixed resource server.
    // Only the service-specific response to our own freshly approved ticket
    // is consumed. No changes to CookieStore scope or cookie forwarding.
    fn from_approval(jar: &Jar, url: &Url, principal: SessionSecret) -> Result<Self> {
        checked_return(url.as_str(), RETURN_TO, SID)?;
        let h = jar.cookies(url).ok_or(Failure::Denied)?;
        let mut token = None;
        for pair in h.to_str().map_err(|_| Failure::Invalid)?.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if !matches!(name, "miconnect_serviceToken" | "serviceToken") {
                continue;
            }
            if token.is_some_and(|s| s != value) || !Self::valid(value) {
                return Err(Failure::Denied);
            }
            token = Some(value);
        }
        if !Self::valid(&principal.0) {
            return Err(Failure::Invalid);
        }
        Ok(Self {
            token: Zeroizing::new(token.ok_or(Failure::Denied)?.to_owned()),
            principal,
        })
    }

    fn valid(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 4096
            && !matches!(s, "null" | "deleted" | "undefined")
            && s.bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\\'))
    }

    fn for_idm(&self) -> Result<HeaderValue> {
        let data = Zeroizing::new(format!(
            "serviceToken={}; cUserId={}",
            self.token.as_str(),
            self.principal.0.as_str()
        ));
        let mut h = HeaderValue::from_bytes(data.as_bytes()).map_err(|_| Failure::Invalid)?;
        h.set_sensitive(true);
        Ok(h)
    }
}

pub struct ServiceSession {
    profile: uuid::Uuid,
    owner: Zeroizing<String>,
    native: NativeClient,
    issuer: Zeroizing<Vec<u8>>,
}
struct NativeClient {
    client: Client,
    proof: SessionSecret,
    credential: ServiceCredential,
    deadline: Instant,
}
impl ServiceSession {
    /// Resume an already registered PC for non-interactive LAN diagnostics.
    /// No user arguments, browser state, device creation or QR fallback.
    #[cfg(windows)]
    pub async fn resume_registered(root: &std::path::Path) -> Result<Self> {
        let saved = vault::Vault::for_root(root)
            .read(Service::Cloud)
            .ok_or(Failure::SessionExpired)?;
        let profile = notes_account(&saved.owner);
        drop(saved);
        let service = from_signed_in_profile(root, profile).await?;
        if !service.pc_registered(root)? {
            return Err(Failure::Configuration);
        }
        Ok(service)
    }
    /// Use only an active service session and its own cloud profile. Does
    /// not grant a cloud login or extend any original session deadline.
    pub fn current_identity(&self, root: &std::path::Path) -> Result<Identity> {
        if !self.has_service_scope() {
            return Err(Failure::SessionExpired);
        }
        let saved = vault::Vault::for_root(root)
            .read(Service::Cloud)
            .ok_or(Failure::SessionExpired)?;
        if notes_account(&saved.owner) != self.profile {
            return Err(Failure::Denied);
        }
        let (mut user, ..) = saved.open(Service::Cloud)?;
        user.cloud_profile = Some(self.profile);
        user.deadline = user.deadline.min(self.native.deadline);
        Ok(user)
    }
    pub fn profile(&self) -> uuid::Uuid {
        self.profile
    }
    pub fn has_service_scope(&self) -> bool {
        notes_account(&self.owner) == self.profile
            && !self.issuer.is_empty()
            && Instant::now() < self.native.deadline
    }
}

fn approved(
    mut result: Decision,
    profile: uuid::Uuid,
) -> Result<(Url, SessionSecret, Zeroizing<String>)> {
    if result.second_validation == Some(true) {
        return Err(Failure::VerificationRequired);
    }
    if result.sid.as_deref().is_some_and(|sid| sid != SID) {
        return Err(Failure::UnexpectedChallenge);
    }
    let owner = result.owner().ok();
    Confirmation {
        code: result.code,
        user_id: result.user_id,
        notification_url: result.notification_url,
        security_status: result.security_status,
    }
    .identity(Instant::now())?;
    let owner = owner.ok_or(Failure::Invalid)?;
    if notes_account(&owner) != profile {
        return Err(Failure::Denied);
    }
    let raw = Zeroizing::new(result.location.take().ok_or(Failure::Invalid)?);
    let url = checked_return(&raw, RETURN_TO, SID).map_err(|_| Failure::UnexpectedChallenge)?;
    Ok((url, result.challenge.ok_or(Failure::Invalid)?, owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires HyperConnect-RS's own prior personal sign-in; no enrollment, no polling"]
    async fn own_profile_interconnect_sso_only() -> Result<()> {
        let root = hc_storage::data_dir().unwrap();
        let store = vault::Vault::for_root(&root);
        let Some(saved) = store.read(Service::Cloud) else {
            println!("interconnect_sso=unavailable no_cloud_profile");
            return Err(Failure::SessionExpired);
        };
        let profile = notes_account(&saved.owner);
        let session = from_signed_in_profile(&root, profile).await?;
        assert!(session.profile() == profile && session.has_service_scope());
        println!("interconnect_sso=service_confirmed");
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "manual Windows validation with HyperConnect-RS credentials only"]
    async fn check_own_pc_registration() -> Result<()> {
        let root = hc_storage::data_dir().map_err(|_| Failure::Configuration)?;
        let store = vault::Vault::for_root(&root);
        let saved = store.read(Service::Cloud).ok_or(Failure::SessionExpired)?;
        let profile = notes_account(&saved.owner);
        drop(saved);
        let session = from_signed_in_profile(&root, profile).await?;
        assert!(session.pc_registered(&root)?);
        let signer = session.lan_account(
            &root,
            None,
            Instant::now() + std::time::Duration::from_secs(20),
        )?;
        println!(
            "pc_identity=verified windows_signer=ready pc_type={}",
            signer.device_type()
        );
        Ok(())
    }

    fn fixture() -> Decision {
        Decision {
            code: 0,
            user_id: Some(Number::Integer(12345)),
            security_status: None,
            notification_url: None,
            second_validation: None,
            sid: Some(SID.into()),
            location: Some(format!("{RETURN_TO}?ticket=example&sid={SID}")),
            nonce: None,
            challenge: Some(SessionSecret(Zeroizing::new("example".into()))),
        }
    }
    #[test]
    fn only_current_profile_and_current_interconnect_return() {
        let profile = notes_account("12345");
        assert!(approved(fixture(), profile).is_ok());
        assert!(matches!(
            approved(fixture(), notes_account("92345")),
            Err(Failure::Denied)
        ));
        let mut second = fixture();
        second.second_validation = Some(true);
        assert!(matches!(
            approved(second, profile),
            Err(Failure::VerificationRequired)
        ));
        for location in [
            format!("{RETURN}?ticket=example"),
            format!("{RETURN_TO}?ticket=example&sid=micloud"),
            format!("{RETURN_TO}?ticket=a&ticket=b"),
            format!("{RETURN_TO}?ticket=a&next=https://example.com"),
        ] {
            let mut choice = fixture();
            choice.location = Some(location);
            assert!(approved(choice, profile).is_err());
        }
    }
    #[test]
    fn only_a_fresh_idm_approval_with_one_unambiguous_native_grant() {
        let jar = Jar::default();
        let at = Url::parse(&format!("{RETURN_TO}?ticket=test&sid=miconnect")).unwrap();
        let take = || {
            ServiceCredential::from_approval(
                &jar,
                &at,
                SessionSecret(Zeroizing::new("example".into())),
            )
        };
        jar.add_cookie_str("serviceToken=example; Secure; Path=/other", &at);
        jar.add_cookie_str("micloud_serviceToken=example; Secure; Path=/", &at);
        assert!(take().is_err());
        jar.add_cookie_str("serviceToken=example; Secure; Path=/sts", &at);
        let grant = take().unwrap();
        let h = grant.for_idm().unwrap();
        assert!(h.is_sensitive());
        assert!(!h.to_str().unwrap().contains("micloud"));
        jar.add_cookie_str("miconnect_serviceToken=other; Secure; Path=/sts", &at);
        assert!(take().is_err());
    }
    #[test]
    fn other_services_do_not_issue_native_approvals() {
        let jar = Jar::default();
        for u in [
            format!("{RETURN}?ticket=rejected"),
            format!("{RETURN_TO}?ticket=test&sid=micloud"),
            format!("{RETURN_TO}?ticket=a&ticket=b"),
        ] {
            let at = Url::parse(&u).unwrap();
            jar.add_cookie_str("serviceToken=example; Secure; Path=/", &at);
            assert!(
                ServiceCredential::from_approval(
                    &jar,
                    &at,
                    SessionSecret(Zeroizing::new("example".into()))
                )
                .is_err()
            );
        }
        for s in ["deleted", "", "a; b=x", "abc\r\n", "null"] {
            assert!(!ServiceCredential::valid(s));
        }
    }
    #[tokio::test]
    #[ignore = "live anonymous service QR, discarded without confirmation, polling or persistence"]
    async fn live_interconnect_challenge_only() {
        let login = Login::begin().await.unwrap();
        let (code, deadline) = login.display();
        assert!(code.width() > 20 && deadline > Instant::now());
    }
}
