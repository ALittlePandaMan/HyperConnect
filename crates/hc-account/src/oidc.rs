//! Xiaomi's published OIDC issuer. No endpoints are read from inbound JWTs.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{AlgorithmParameters, EllipticCurve, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;
use zeroize::Zeroizing;

const ISSUER: &str = "https://account.xiaomi.com/oauth2";
const AUTHORIZE: &str = "https://account.xiaomi.com/oauth2/authorize";
const CONFIG: &str = "https://account.xiaomi.com/oauth2/.well-known/openid-configuration";
const JWKS: &str = "https://account.xiaomi.com/oauth2/v1/certs";
const TOKEN: &str = "https://account.xiaomi.com/oauth2/auth/token";
pub const TTL: Duration = Duration::from_secs(300);
pub const CALLBACK: &str = "/v1/xiaomi/callback";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Failure {
    #[error("{}", crate::LOGIN_BLOCKED)]
    Configuration,
    #[error("无法连接小米账号服务或应用授权服务，请检查网络后重试。")]
    Network,
    #[error("小米账号服务的公开接口或签名配置发生变化。")]
    Metadata,
    #[error("授权失败或身份校验不通过，未登录。")]
    Invalid,
    #[error("登录请求已被拒绝。")]
    Denied,
    #[error("二维码已过期，请重新申请。")]
    Expired,
    #[error("账号授权已过期，请重新扫码。")]
    SessionExpired,
    #[error("小米账号需要额外验证，请先在手机上完成安全验证后重试。")]
    VerificationRequired,
    #[error("小米账号未确认本次登录（返回码 {0}），请在手机上核对后重试。")]
    AccountResponse(i32),
    #[error("小米账号返回的扫码信息不符合预期，已停止本次登录。")]
    UnexpectedChallenge,
    #[error("手机已确认，云服务尚未授权。")]
    CloudUnavailable,
}
pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone)]
pub struct Registration {
    client_id: String,
    origin: Url,
}
impl Registration {
    pub fn new(client_id: &str, origin: &str) -> Result<Self> {
        let url = Url::parse(origin).map_err(|_| Failure::Configuration)?;
        if client_id.is_empty()
            || client_id.len() > 64
            || !client_id.bytes().all(|b| b.is_ascii_digit())
            || url.scheme() != "https"
            || url.domain().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || origin.len() > 180
        {
            return Err(Failure::Configuration);
        }
        Ok(Self {
            client_id: client_id.into(),
            origin: url,
        })
    }
    pub fn installed() -> Result<Self> {
        Self::new(
            option_env!("HC_XIAOMI_CLIENT_ID").unwrap_or(""),
            option_env!("HC_LOGIN_ORIGIN").unwrap_or(""),
        )
    }
    pub fn client_id(&self) -> &str {
        &self.client_id
    }
    pub fn endpoint(&self, path: &str) -> Url {
        let mut url = self.origin.clone();
        url.set_path(path);
        url
    }
    pub fn authorization(&self, state: &str, nonce: &str) -> Result<String> {
        if !valid_random(state) || !valid_random(nonce) || state == nonce {
            return Err(Failure::Invalid);
        }
        let mut url = Url::parse(AUTHORIZE).map_err(|_| Failure::Metadata)?;
        // Xiaomi's OIDC guide (pId=1835) spells this parameter redirect_url
        // on the consent request and redirect_uri at the token endpoint.
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", self.client_id()),
            ("redirect_url", self.endpoint(CALLBACK).as_str()),
            ("scope", "openid"),
            ("state", state),
            ("oidc_nonce", nonce),
        ]);
        Ok(url.into())
    }
}

pub fn random() -> Result<String> {
    let mut b = [0; 32];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| Failure::Invalid)?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}
pub fn valid_random(s: &str) -> bool {
    s.len() == 43 && URL_SAFE_NO_PAD.decode(s).is_ok_and(|b| b.len() == 32)
}
pub fn http() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| Failure::Network)
}
pub async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let response = request.send().await.map_err(|_| Failure::Network)?;
    read_json(response).await
}
pub(crate) async fn read_json<T: DeserializeOwned>(mut response: reqwest::Response) -> Result<T> {
    if !response.status().is_success() {
        return Err(Failure::Network);
    }
    let mut buf = Zeroizing::new(Vec::new());
    while let Some(b) = response.chunk().await.map_err(|_| Failure::Network)? {
        if buf.len().saturating_add(b.len()) > 65536 {
            return Err(Failure::Invalid);
        }
        buf.extend_from_slice(&b);
    }
    serde_json::from_slice(buf.strip_prefix(b"&&&START&&&").unwrap_or(&buf))
        .map_err(|_| Failure::Invalid)
}
#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    grant_types_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Vec<String>,
    id_token_signing_alg_values_supported: Vec<String>,
}
impl Discovery {
    fn check(&self) -> Result<()> {
        if self.issuer == ISSUER
            && self.authorization_endpoint == AUTHORIZE
            && self.token_endpoint == TOKEN
            && self.jwks_uri == JWKS
            && self
                .grant_types_supported
                .iter()
                .any(|s| s == "authorization_code")
            && self
                .token_endpoint_auth_methods_supported
                .iter()
                .any(|s| s == "client_secret_post")
            && self
                .id_token_signing_alg_values_supported
                .iter()
                .any(|s| matches!(s.as_str(), "RS256" | "ES256"))
        {
            Ok(())
        } else {
            Err(Failure::Metadata)
        }
    }
}
pub async fn provider(client: &Client) -> Result<JwkSet> {
    let doc: Discovery = json(client.get(CONFIG)).await?;
    doc.check()?;
    let set: JwkSet = json(client.get(JWKS)).await?;
    if set.keys.is_empty()
        || set.keys.len() > 64
        || !set
            .keys
            .iter()
            .any(|k| k.common.key_id.is_some() && DecodingKey::from_jwk(k).is_ok())
    {
        return Err(Failure::Metadata);
    }
    Ok(set)
}
/// Called only by the confidential client on the registered callback host.
pub async fn exchange(
    client: &Client,
    registration: &Registration,
    code: &str,
    secret: &str,
) -> Result<Zeroizing<String>> {
    #[derive(Deserialize)]
    struct Reply {
        id_token: String,
    }
    let body = client.post(TOKEN).form(&[
        ("client_id", registration.client_id()),
        ("client_secret", secret),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", registration.endpoint(CALLBACK).as_str()),
    ]);
    let reply: Reply = json(body).await?;
    if !(10..=16384).contains(&reply.id_token.len()) {
        return Err(Failure::Invalid);
    }
    Ok(Zeroizing::new(reply.id_token))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Begin {
    pub client_id: String,
    pub nonce: String,
}
#[derive(Serialize, Deserialize)]
pub struct Challenge {
    pub state: String,
    pub poll: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub poll: String,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Waiting,
    Denied,
    Expired,
    Failed,
    Ready { id_token: String },
}
#[derive(Deserialize)]
struct Claims {
    sub: String,
    aud: String,
    iat: u64,
    exp: u64,
    #[serde(alias = "oidc_nonce")]
    nonce: String,
    azp: Option<String>,
}
/// Kept in memory only. This identifies one subject within this application,
/// without exposing the raw subject to the UI or granting any cloud rights.
#[derive(Clone, PartialEq, Eq)]
pub struct Verified {
    subject: [u8; 32],
    deadline: std::time::Instant,
}
impl Verified {
    pub fn deadline(&self) -> std::time::Instant {
        self.deadline
    }
    /// Short label for humans only. Never compare this label to authorize a device.
    pub fn label(&self) -> String {
        format!(
            "{} · {:02X}{:02X}{:02X}{:02X}",
            "本应用账号标识", self.subject[0], self.subject[1], self.subject[2], self.subject[3]
        )
    }
    pub fn same_subject(&self, other: &Self) -> bool {
        self.subject == other.subject
    }
}

pub fn verify(
    token: &str,
    registration: &Registration,
    nonce: &str,
    keys: &JwkSet,
) -> Result<Verified> {
    if !valid_random(nonce) || token.len() > 16384 {
        return Err(Failure::Invalid);
    }
    let h = decode_header(token).map_err(|_| Failure::Invalid)?;
    let kid = h
        .kid
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or(Failure::Invalid)?;
    let mut matching = keys
        .keys
        .iter()
        .filter(|k| k.common.key_id.as_deref() == Some(kid));
    let key = matching.next().ok_or(Failure::Invalid)?;
    if matching.next().is_some()
        || key
            .common
            .key_operations
            .as_ref()
            .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
        || key
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|u| u != &PublicKeyUse::Signature)
    {
        return Err(Failure::Invalid);
    }
    let alg = match (&key.algorithm, h.alg) {
        (AlgorithmParameters::RSA(_), Algorithm::RS256) => KeyAlgorithm::RS256,
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES256)
            if ec.curve == EllipticCurve::P256 =>
        {
            KeyAlgorithm::ES256
        }
        _ => return Err(Failure::Invalid),
    };
    if key.common.key_algorithm.is_some_and(|a| a != alg) {
        return Err(Failure::Invalid);
    }
    let mut validation = Validation::new(h.alg);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[registration.client_id()]);
    validation.set_required_spec_claims(&["iss", "aud", "sub", "exp"]);
    validation.validate_nbf = true;
    validation.leeway = 0;
    let decoding = DecodingKey::from_jwk(key).map_err(|_| Failure::Invalid)?;
    let claims = decode::<Claims>(token, &decoding, &validation)
        .map_err(|_| Failure::Invalid)?
        .claims;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Invalid)?
        .as_secs();
    if claims.nonce != nonce
        || claims.sub.trim().is_empty()
        || claims.aud != registration.client_id()
        || claims.azp.is_some_and(|s| s != registration.client_id())
        || claims.iat > now + 60
        || claims.iat.saturating_add(360) < now
        || claims.exp <= now
        || claims.exp <= claims.iat
    {
        return Err(Failure::Invalid);
    }
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for value in [ISSUER, registration.client_id(), &claims.sub] {
        digest.update(&(value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    let mut subject = [0; 32];
    subject.copy_from_slice(digest.finish().as_ref());
    Ok(Verified {
        subject,
        deadline: std::time::Instant::now() + Duration::from_secs((claims.exp - now).min(86400)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;
    fn app() -> Registration {
        Registration::new("934", "https://example.invalid").unwrap()
    }

    #[test]
    fn never_accept_arbitrary_origins() {
        for url in [
            "http://example.org",
            "file:///etc",
            "https://a@b.invalid",
            "https://example.invalid/a",
            "https://example.invalid/?x",
            "https://example.invalid/#h",
        ] {
            assert!(Registration::new("12", url).is_err());
        }
        assert!(Registration::new("", "https://example.invalid").is_err());
    }
    #[test]
    fn consent_is_one_time_and_minimal() {
        let state = random().unwrap();
        let nonce = random().unwrap();
        let url = app().authorization(&state, &nonce).unwrap();
        assert_ne!(state, nonce);
        assert!(url.starts_with(&format!("{AUTHORIZE}?")));
        let parsed = Url::parse(&url).unwrap();
        let fields: std::collections::HashMap<_, _> = parsed.query_pairs().collect();
        assert_eq!(fields.len(), 6);
        assert_eq!(
            fields["redirect_url"],
            format!("https://example.invalid{CALLBACK}")
        );
        assert_eq!(fields["scope"], "openid");
        assert_eq!(fields["state"], state);
        assert_eq!(fields["oidc_nonce"], nonce);
        assert!(
            !format!(
                "{:?}",
                crate::login::Status::Waiting {
                    code: crate::login::LoginCode::encode(&url).unwrap(),
                    until: std::time::Instant::now()
                }
            )
            .contains(&nonce)
        );
        assert!(app().authorization(&state, &state).is_err());
    }
    #[test]
    fn verifies_fresh_issuer_bound_session() {
        let rng = SystemRandom::new();
        let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let ephemeral = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let signer = EcdsaKeyPair::from_pkcs8(alg, ephemeral.as_ref(), &rng).unwrap();
        let public = signer.public_key().as_ref();
        let b64 = |v: &[u8]| URL_SAFE_NO_PAD.encode(v);
        let keys:JwkSet=serde_json::from_value(json!({"keys":[{
            "kid":"local-test","use":"sig","alg":"ES256","kty":"EC","crv":"P-256","x":b64(&public[1..33]),"y":b64(&public[33..])
        }]})).unwrap();
        let nonce = random().unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let issue = |changes: serde_json::Value| {
            let mut claims = json!({"aud":"934","sub":"fixture","iss":ISSUER,"iat":now,"exp":now+180,"nonce":nonce});
            for (k, v) in changes.as_object().unwrap() {
                claims[k] = v.clone();
            }
            let head = b64(br#"{"alg":"ES256","kid":"local-test"}"#);
            let body = b64(claims.to_string().as_bytes());
            let raw = format!("{head}.{body}");
            let sig = signer.sign(&rng, raw.as_bytes()).unwrap();
            format!("{raw}.{}", b64(sig.as_ref()))
        };
        let token = issue(json!({}));
        let one = verify(&token, &app(), &nonce, &keys).unwrap();
        let refreshed = verify(&issue(json!({"exp":now+600})), &app(), &nonce, &keys).unwrap();
        let other = verify(&issue(json!({"sub":"second"})), &app(), &nonce, &keys).unwrap();
        assert!(one.same_subject(&refreshed));
        assert!(!one.same_subject(&other));
        assert!(!one.label().contains("fixture"));
        let status = crate::login::Status::SignedIn(one.clone());
        assert!(status.signed_in());
        assert!(!format!("{status:?}").contains(&one.label()));
        assert!(matches!(
            status.at(one.deadline()),
            crate::login::Status::Failed(Failure::SessionExpired)
        ));
        assert!(matches!(
            status.at(one.deadline() - Duration::from_secs(1)),
            crate::login::Status::SignedIn(_)
        ));
        assert!(verify(&token, &app(), &random().unwrap(), &keys).is_err());
        for changes in [
            json!({"iss":"https://example.invalid"}),
            json!({"aud":"12"}),
            json!({"sub":""}),
            json!({"exp":now-1}),
            json!({"iat":now+90}),
            json!({"nonce":null}),
            json!({"azp":"10"}),
        ] {
            assert!(verify(&issue(changes), &app(), &nonce, &keys).is_err());
        }
    }
}
