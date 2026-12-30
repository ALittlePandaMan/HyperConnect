//! Explicit, interactive personal cloud sign-in. The only input from the
//! application is the user's choice of service. The account flow and the
//! cloud origin have separate clients and never share cookie jars.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{cookie::CookieStore, redirect::Policy};
use ring::digest;
use std::sync::Arc;

mod access;
pub mod find;
pub mod gallery;
pub mod interconnect;
pub mod notes;
pub mod profile;
mod renewal;
mod vault;
pub use vault::forget as forget_sessions;
#[cfg(test)]
mod tests;

pub(super) const RETURN: &str = "https://api.micloud.xiaomi.net/sts";
pub(super) const FIND_RETURN: &str = "https://i.mi.com/sts";

// Session-bound input from the fresh QR decision. Kept private to the cloud
// worker. Persistent copies use the current user's Windows vault.
struct SessionSecret(Zeroizing<String>);
impl<'de> Deserialize<'de> for SessionSecret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let value = Zeroizing::new(String::deserialize(d)?);
        if value.is_empty() || value.len() > 1024 || !value.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(serde::de::Error::custom("invalid cloud challenge"));
        }
        Ok(Self(value))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Nonce {
    Numeric(i64),
    Text(String),
}
impl Nonce {
    fn number(self) -> Result<i64> {
        match self {
            Self::Numeric(n) => Ok(n),
            Self::Text(s) => s
                .parse::<i64>()
                .ok()
                .filter(|n| n.to_string() == s)
                .ok_or(Failure::UnexpectedChallenge),
        }
    }
}

// Deliberately avoid deserializing any other account or device materials.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decision {
    code: i32,
    user_id: Option<Number>,
    security_status: Option<i32>,
    notification_url: Option<String>,
    second_validation: Option<bool>,
    sid: Option<String>,
    location: Option<String>,
    nonce: Option<Nonce>,
    #[serde(rename = "ssecurity")]
    challenge: Option<SessionSecret>,
}

struct CloudSession {
    account_client: Option<AccountContext>,
    identity: Identity,
    service: SessionClient,
    transport: access::Transport,
    account: uuid::Uuid,
}

fn notes_account(principal: &str) -> uuid::Uuid {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(b"HyperConnect-RS/cloud-notes/v1:");
    hash.update(principal.as_bytes());
    let mut profile = [0u8; 16];
    profile.copy_from_slice(&hash.finish().as_ref()[..16]);
    uuid::Uuid::from_bytes(profile)
}

impl Decision {
    fn owner(&self) -> Result<Zeroizing<String>> {
        Ok(Zeroizing::new(
            match self.user_id.as_ref().ok_or(Failure::Invalid)? {
                Number::Integer(value) => value.to_string(),
                Number::Digits(value) => value.clone(),
            },
        ))
    }
    #[cfg(test)]
    fn accept(self, now: Instant) -> Result<(Identity, Url, Option<SessionSecret>)> {
        self.confirm_service(now, Service::Cloud)
    }

    fn confirm_service(
        self,
        now: Instant,
        service: Service,
    ) -> Result<(Identity, Url, Option<SessionSecret>)> {
        self.confirm_return(now, service.name(), |raw| service_return(raw, service))
    }
    fn confirm_return(
        mut self,
        now: Instant,
        sid: &str,
        validate: impl FnOnce(&str) -> Result<Url>,
    ) -> Result<(Identity, Url, Option<SessionSecret>)> {
        if self.second_validation == Some(true) {
            return Err(Failure::VerificationRequired);
        }
        let location = Zeroizing::new(self.location.take().unwrap_or_default());
        let account = Confirmation {
            code: self.code,
            user_id: self.user_id,
            security_status: self.security_status,
            notification_url: self.notification_url,
        }
        .identity(now)?;
        if self.sid.as_deref().is_some_and(|v| v != sid) {
            return Err(Failure::UnexpectedChallenge);
        }
        let mut url = validate(&location)?;
        let has_proof = one_field(&url, "clientSign", None);
        let has_protection = one_field(&url, "_userIdNeedEncrypt", Some("true"));
        if !has_proof {
            // Xiaomi's per-attempt challenge response, also used by
            // mi-hyperconnect-lite (MIT, THIRD_PARTY_NOTICES.md). Never sign
            // caller input or expose a reusable signing operation.
            let nonce = self.nonce.ok_or(Failure::CloudUnavailable)?.number()?;
            let challenge = self.challenge.as_ref().ok_or(Failure::CloudUnavailable)?;
            let mut state = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
            state.update(format!("nonce={nonce}&").as_bytes());
            state.update(challenge.0.as_bytes());
            let proof = Zeroizing::new(STANDARD.encode(state.finish().as_ref()));
            url.query_pairs_mut().append_pair("clientSign", &proof);
        }
        if !has_protection {
            url.query_pairs_mut()
                .append_pair("_userIdNeedEncrypt", "true");
        }
        Ok((account, url, self.challenge))
    }
}

// Only the one-time return issued by the current confirmation may be
// consumed. Never repair, redirect, re-sign or retry a rejected return.
#[cfg(test)]
fn return_url(raw: &str) -> Result<Url> {
    service_return(raw, Service::Cloud)
}

fn service_return(raw: &str, service: Service) -> Result<Url> {
    let endpoint = match service {
        Service::Cloud => RETURN,
        Service::Find => FIND_RETURN,
        Service::Passport => return Err(Failure::UnexpectedChallenge),
    };
    checked_return(raw, endpoint, service.name())
}

fn checked_return(raw: &str, endpoint: &str, sid: &str) -> Result<Url> {
    let denied = Failure::CloudUnavailable;
    if raw.len() > 8192
        || !raw.starts_with(endpoint)
        || !raw[endpoint.len()..].starts_with('?')
        || !raw.is_ascii()
        || raw.bytes().any(|b| b <= b' ' || b == b'\\' || b == 127)
    {
        return Err(denied);
    }
    let url = Url::parse(raw).map_err(|_| denied)?;
    if url.as_str() != raw || url.fragment().is_some() || !one_field(&url, "ticket", None) {
        return Err(denied);
    }
    let mut names = std::collections::HashSet::new();
    for (key, value) in url.query_pairs() {
        let name = key.to_ascii_lowercase();
        if !names.insert(name.clone())
            || key.is_empty()
            || matches!(
                name.as_str(),
                "callback" | "redirect" | "redirect_uri" | "returnurl" | "target" | "next"
            )
            || (name == "sid" && value != sid)
            || (name == "clientsign" && (key != "clientSign" || value.is_empty()))
            || (name == "_useridneedencrypt" && (key != "_userIdNeedEncrypt" || value != "true"))
        {
            return Err(denied);
        }
    }
    Ok(url)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    code: Option<i32>,
    result: Option<String>,
    notification_url: Option<String>,
    security_status: Option<i32>,
}
impl Receipt {
    fn check(&self) -> Result<()> {
        if self.security_status.is_some_and(|s| s != 0)
            || self
                .notification_url
                .as_deref()
                .is_some_and(|s| !s.is_empty())
        {
            return Err(Failure::VerificationRequired);
        }
        if self.code.is_some_and(|code| code != 0)
            || self
                .result
                .as_deref()
                .is_some_and(|v| !matches!(v, "ok" | "success"))
        {
            return Err(Failure::CloudUnavailable);
        }
        Ok(())
    }
}

// Lives on the worker only. No API to access, export, or forward session data.
// Establishing this session alone must never open the photo data gate.
struct SessionClient {
    unauthorized: tokio::sync::Notify,
    client: Client,
    jar: Arc<vault::SessionJar>,
}

// Only our fixed same-account service login requests use this account
// context. The service clients never inherit the account cookie jar.
struct AccountContext {
    scope: SessionClient,
    owner: Zeroizing<String>,
    ceiling: Option<u64>,
    fresh: bool,
}

impl AccountContext {
    // Request a native Windows response under our own app name. Use only the
    // login context issued to this app by the account service. No hardware
    // identifier, additional device registration or cookie overrides.
    fn desktop_login(&self, sid: &'static str) -> reqwest::RequestBuilder {
        use reqwest::header::{ACCEPT, CACHE_CONTROL, USER_AGENT};
        const AGENT: &str = concat!(
            "miNative PC/Normalwin32 Windows_NT/10.0 SDKV/",
            env!("CARGO_PKG_VERSION"),
            " MK/ L/zh-CN DEVT/UEM= DEVS/V2luZG93cw== BRA/ APP/HyperConnect-RS APPV/",
            env!("CARGO_PKG_VERSION"),
            " GPUI/0.3.0"
        );
        self.scope
            .client
            .get(INIT)
            .header(ACCEPT, "application/json")
            .header(CACHE_CONTROL, "no-store")
            .header(USER_AGENT, AGENT)
            .query(&[("_locale", "zh_CN"), ("_snsNone", "true"), ("sid", sid)])
    }

    fn login_client() -> Result<SessionClient> {
        let jar = Arc::new(vault::SessionJar::new(Service::Passport));
        let client = session_client(jar.clone())?;
        Ok(SessionClient {
            client,
            jar,
            unauthorized: Default::default(),
        })
    }

    fn restore(vault: &vault::Vault, account: uuid::Uuid, cloud_end: u64) -> Option<Self> {
        Self::from_saved(vault.read(Service::Passport)?, account, cloud_end)
    }

    fn from_saved(saved: vault::Saved, account: uuid::Uuid, cloud_end: u64) -> Option<Self> {
        if notes_account(&saved.owner) != account {
            return None;
        }
        let ceiling = Some(saved.expires_at.min(cloud_end));
        let owner = Zeroizing::new(saved.owner.clone());
        let (_, scope, _) = saved.open(Service::Passport).ok()?;
        Some(Self {
            scope,
            owner,
            ceiling,
            fresh: false,
        })
    }

    fn remember(&self, vault: &vault::Vault, stop: &watch::Receiver<bool>) {
        if let Some(end) = self.ceiling {
            let saved = self
                .scope
                .jar
                .remember_account(vault, self.owner.clone(), stop, end);
            println!("micloud stage=account_continuity saved={saved}");
        }
    }
}

// Only a cookie issued in this login and scoped by the HTTP library to
// this exact destination qualifies. Never copy it to another domain.
fn session_for(jar: &impl CookieStore, url: &Url) -> bool {
    jar.cookies(url).is_some_and(|header| {
        header.as_bytes().split(|&b| b == b';').any(|part| {
            let mut pair = part.trim_ascii().splitn(2, |&b| b == b'=');
            matches!(
                pair.next(),
                Some(b"serviceToken" | b"micloud_serviceToken" | b"i.mi.com_serviceToken")
            ) && pair
                .next()
                .is_some_and(|v| !v.is_empty() && v != b"null" && v != b"deleted")
        })
    })
}

fn session_client(jar: Arc<vault::SessionJar>) -> Result<Client> {
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .cookie_provider(jar)
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| Failure::Network)
}

async fn finish(url: Url, service: Service) -> Result<SessionClient> {
    let mut origin = url.clone();
    origin.set_query(None);
    let jar = Arc::new(vault::SessionJar::new(service));
    let client = session_client(jar.clone())?;
    let response = get(&client, url.as_str())
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    drop(url);
    let status = response.status();
    println!("micloud stage=service_response http={}", status.as_u16());
    if status != reqwest::StatusCode::OK {
        return Err(Failure::CloudUnavailable);
    }
    let scoped = session_for(jar.as_ref(), &origin);
    // STS normally acknowledges through HTTP and the session jar. Reject
    // explicit JSON errors, security notices and invalid JSON content.
    let receipt = optional_receipt(response).await;
    println!(
        "micloud stage=service_check receipt={} scoped={scoped}",
        matches!(&receipt, Ok(Some(_)))
    );
    if let Some(receipt) = receipt? {
        receipt.check()?;
    }
    if !scoped {
        return Err(Failure::CloudUnavailable);
    }
    Ok(SessionClient {
        client,
        jar,
        unauthorized: Default::default(),
    })
}

async fn optional_receipt(mut response: reqwest::Response) -> Result<Option<Receipt>> {
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
        if body.len().saturating_add(chunk.len()) > 65536 {
            return Err(Failure::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    receipt_body(&body)
}

fn receipt_body(body: &[u8]) -> Result<Option<Receipt>> {
    let body = body
        .strip_prefix(b"&&&START&&&")
        .unwrap_or(body)
        .trim_ascii();
    if body.is_empty() || body.eq_ignore_ascii_case(b"ok") || body.eq_ignore_ascii_case(b"success")
    {
        return Ok(None);
    }
    if body.starts_with(b"{") {
        return serde_json::from_slice(body)
            .map(Some)
            .map_err(|_| Failure::Invalid);
    }
    Err(Failure::UnexpectedChallenge)
}

async fn attempt(
    tx: &watch::Sender<Status>,
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    allow_scan: bool,
) -> Result<Option<CloudSession>> {
    // Explicit sign-in must start a fresh, user-confirmed session. Restoration is silent
    // and never prompts. Keep any old grant intact until verification succeeds.
    if !allow_scan && let Some(saved) = store.read(Service::Cloud) {
        let ceiling = saved.expires_at;
        let owner = Zeroizing::new(saved.owner.clone());
        let account = notes_account(&saved.owner);
        let restored: Result<CloudSession> = (|| {
            let (identity, service, secret) = saved.open(Service::Cloud)?;
            let transport = access::Transport::new(secret.ok_or(Failure::Invalid)?)?;
            Ok(CloudSession {
                account_client: None,
                identity,
                service,
                transport,
                account,
            })
        })();
        match restored {
            Ok(mut session) => match session.service.verify_access(&session.transport).await {
                Ok(()) => {
                    session.account_client = AccountContext::restore(store, account, u64::MAX);
                    session.service.jar.remember(
                        store,
                        owner,
                        Some(session.transport.persistence_secret()),
                        stop,
                        ceiling,
                    );
                    println!("micloud stage=session_restored");
                    return Ok(Some(session));
                }
                Err(Failure::SessionExpired) => {
                    return renewal::restore(store, stop, Some(account)).await;
                }
                Err(error) => return Err(error),
            },
            Err(Failure::SessionExpired) => {
                return renewal::restore(store, stop, Some(account)).await;
            }
            Err(error) => return Err(error),
        }
    }
    if !allow_scan {
        return renewal::restore(store, stop, None).await;
    }
    let scope = AccountContext::login_client()?;
    let client = &scope.client;
    let Session {
        display,
        poll,
        until,
    } = request(client, Service::Cloud).await?;
    tx.send_replace(Status::Waiting {
        code: display,
        until,
    });
    println!("micloud stage=waiting");
    let decision: Decision = tokio::time::timeout_at(until.into(), confirm(client, &poll, until))
        .await
        .map_err(|_| Failure::Expired)??;
    drop(poll);
    if Instant::now() >= until {
        return Err(Failure::Expired);
    }
    let principal = decision.owner()?;
    let account = notes_account(&principal);
    tx.send_replace(Status::Verifying);
    let (mut identity, location, secret) =
        decision.confirm_service(Instant::now(), Service::Cloud)?;
    println!("micloud stage=phone_confirmed");
    if tx.is_closed() {
        return Err(Failure::Expired);
    }
    let service = tokio::time::timeout_at(until.into(), finish(location, Service::Cloud))
        .await
        .map_err(|_| Failure::Expired)??;
    let secret = secret.ok_or(Failure::CloudUnavailable)?;
    let saved_secret = Zeroizing::new(secret.0.to_string());
    let transport = access::Transport::new(secret)?;
    tokio::time::timeout_at(until.into(), service.verify_access(&transport))
        .await
        .map_err(|_| Failure::Expired)??;
    let mut context = AccountContext {
        scope,
        owner: principal,
        fresh: true,
        ceiling: None,
    };
    if let Some(deadline) =
        service
            .jar
            .save_verified(store, context.owner.clone(), Some(saved_secret), stop)
    {
        identity.deadline = deadline;
        // A successful explicit login replaces the previous account context.
        // Save only the issuer-scoped persistent cookies after the main cloud
        // grant is verified. Find requests still require their own decision.
        store.remove(Service::Passport);
        context.ceiling = vault::account_ceiling();
        context.remember(store, stop);
        println!("micloud stage=session_saved");
    }
    Ok(Some(CloudSession {
        account_client: Some(context),
        identity,
        service,
        transport,
        account,
    }))
}

async fn run_gallery_login(
    tx: watch::Sender<Status>,
    mut stop: watch::Receiver<bool>,
    gallery: Option<gallery::Channel>,
) {
    let vault = gallery
        .as_ref()
        .map(|channel| vault::Vault::for_root(&channel.account_root))
        .unwrap_or_default();
    let cancellation = stop.clone();
    let allow_scan = gallery.as_ref().is_none_or(|channel| channel.allow_scan);
    let result = tokio::select! {
        biased;
        _=stop.wait_for(|v|*v)=>return,
        _=tx.closed()=>return,
        result=async {
            let mut result=attempt(&tx,&vault,&cancellation,allow_scan).await;
            // A network interface may not yet be ready when Windows starts.
            if !allow_scan {
                for delay in [2,5] {
                    if !matches!(result,Err(Failure::Network)){break;}
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    result=attempt(&tx,&vault,&cancellation,false).await;
                }
            }
            result
        }=>result,
    };
    if *stop.borrow() || tx.is_closed() {
        return;
    }
    match result {
        Err(err) => {
            let reason = match err {
                Failure::CloudUnavailable => "service_unconfirmed",
                Failure::VerificationRequired => "verification_required",
                Failure::Expired => "expired",
                Failure::UnexpectedChallenge => "unexpected_challenge",
                Failure::Network => "network",
                Failure::Denied => "access_denied",
                _ => "not_confirmed",
            };
            println!("micloud stage=stopped reason={reason}");
            tx.send_replace(Status::Failed(err));
        }
        Ok(None) => {
            tx.send_replace(Status::SignedOut);
        }
        Ok(Some(CloudSession {
            identity: mut user,
            account_client,
            service: scope,
            transport,
            account,
        })) => {
            user.cloud_profile = Some(account);
            let deadline = user.deadline();
            let (grants, current) = watch::channel(Arc::new((scope, transport)));
            // The runtime can observe the login before serve() starts reading the cache.
            if let Some(channel) = &gallery {
                channel.begin_loading();
            }
            println!("micloud stage=service_confirmed");
            tx.send_replace(Status::Personal(user));
            let services_stop = cancellation.clone();
            tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=>(),
                _=tx.closed()=>(),
                reason=renewal::maintain(&tx,&vault,&cancellation,account,deadline,grants)=>{
                    tx.send_replace(Status::Failed(reason));
                },
                _=async move {
                    if let Some(channel) = gallery {
                        gallery::serve(current, account, channel, account_client, services_stop).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }=>(),
            }
        }
    }
}

#[cfg(all(windows, test))]
async fn live_fixture() -> (CloudSession, uuid::Uuid) {
    // Manual, explicitly requested round trips only. No account mutations,
    // login prompts or reads of other applications' profiles.
    let key = std::env::var("HC_RS_LIVE_FIXTURE").expect("set a new random fixture UUID");
    let uuid = uuid::Uuid::parse_str(&key).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    let root = hc_storage::data_dir().unwrap();
    let store = vault::Vault::for_root(&root);
    let saved = store.read(Service::Cloud).expect("sign in first");
    let account = notes_account(&saved.owner);
    let (identity, service, secret) = saved.open(Service::Cloud).unwrap();
    let transport = access::Transport::new(secret.unwrap()).unwrap();
    service.verify_access(&transport).await.unwrap();
    (
        CloudSession {
            identity,
            service,
            transport,
            account,
            account_client: None,
        },
        uuid,
    )
}
