//! Interactive, local Xiaomi Account confirmation. The default passport
//! flow never follows a login redirect or keeps a reusable session.
//! The opt-in cloud attempt uses a separate service-bound request and worker.
//! QR lifecycle reference: Aurum807/mi-hyperconnect-lite (MIT, see notices).
use crate::{
    Account,
    login::{LoginCode, Status},
    oidc::{Failure, Result, TTL, http, json},
};
use reqwest::Client;
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use url::Url;
use zeroize::Zeroizing;

pub mod cloud;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Service {
    Passport,
    Cloud,
    Find,
}
impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Passport => "passport",
            Self::Cloud => "micloud",
            Self::Find => "i.mi.com",
        }
    }
}

const ACCOUNT: &str = "https://account.xiaomi.com";
const INIT: &str = "https://account.xiaomi.com/pass/serviceLogin?_json=true";
const ISSUE: &str = "https://account.xiaomi.com/longPolling/loginUrl";
const AGENT: &str = "HyperConnect-RS/0.1 (Windows; personal account sign-in)";
const MAX_LOCAL_AGE: Duration = Duration::from_secs(8 * 3600);

/// Only valid for the current process. The suffix is for display, never a
/// comparison key for pairing, cloud access, or selecting a storage profile.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    cloud_profile: Option<uuid::Uuid>,
    suffix: u16,
    deadline: Instant,
}
impl Identity {
    /// Set only by a fully verified cloud login, never from a display label.
    pub fn cloud_profile(&self) -> Option<uuid::Uuid> {
        self.cloud_profile
            .filter(|_| self.deadline > Instant::now())
    }
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    pub fn label(&self) -> String {
        format!("小米账号 · 尾号 {:03}", self.suffix)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    sid: String,
    qs: String,
    callback: String,
    service_param: String,
    #[serde(rename = "_sign")]
    sign: String,
}
impl Setup {
    fn validate(&self, service: Service) -> Result<()> {
        let expected = match service {
            Service::Passport => self.callback.trim_end_matches('/') == ACCOUNT,
            Service::Cloud => self.callback == cloud::RETURN,
            Service::Find => self.callback == cloud::FIND_RETURN,
        };
        self.check_fields(service.name(), expected)
    }
    fn check_fields(&self, sid: &str, expected: bool) -> Result<()> {
        if self.sid != sid
            || !expected
            || [&self.qs, &self.service_param, &self.sign]
                .iter()
                .any(|v| v.is_empty() || v.len() > 2048)
        {
            return Err(Failure::UnexpectedChallenge);
        }
        Ok(())
    }
}

fn get(client: &Client, url: &str) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header(reqwest::header::USER_AGENT, AGENT)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CACHE_CONTROL, "no-store")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Challenge {
    code: i32,
    login_url: Option<String>,
    lp: Option<String>,
    timeout: Option<u64>,
}
struct Session {
    display: LoginCode,
    poll: Zeroizing<String>,
    until: Instant,
}

fn endpoint(raw: &str, path: &str) -> Result<Url> {
    let err = Failure::UnexpectedChallenge;
    if raw.len() > 1024 || !raw.is_ascii() || raw.bytes().any(|ch| ch <= b' ' || ch == b'\\') {
        return Err(err);
    }
    let u = Url::parse(raw).map_err(|_| err)?;
    if u.scheme() != "https"
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.path() != path
        || u.fragment().is_some()
        || u.as_str() != raw
        || u.query().is_none_or(str::is_empty)
    {
        return Err(err);
    }
    Ok(u)
}
fn one_field(url: &Url, name: &str, expected: Option<&str>) -> bool {
    let mut matches = url.query_pairs().filter(|(k, _)| k == name);
    matches
        .next()
        .is_some_and(|(_, v)| !v.is_empty() && expected.is_none_or(|s| s == v))
        && matches.next().is_none()
}
impl Challenge {
    fn session(self, started: Instant, sid: &str) -> Result<Session> {
        if self.code != 0 {
            return Err(Failure::AccountResponse(self.code));
        }
        let err = Failure::UnexpectedChallenge;
        let scan = Zeroizing::new(self.login_url.ok_or(err)?);
        let poll = Zeroizing::new(self.lp.ok_or(err)?);
        let url = endpoint(&scan, "/longPolling/login")?;
        let lp = endpoint(&poll, "/lp/s")?;
        // A single datacenter label must bind both ends of this one attempt.
        let dc = url
            .domain()
            .and_then(|h| h.strip_suffix(".account.xiaomi.com"))
            .ok_or(err)?;
        if dc.is_empty()
            || dc.len() > 16
            || !dc.bytes().all(|b| b.is_ascii_alphanumeric())
            || lp.domain() != Some(format!("{dc}.lp.account.xiaomi.com").as_str())
            || !one_field(&url, "sid", Some(sid))
            || !one_field(&url, "ticket", None)
            || !one_field(&url, "dc", Some(dc))
            || !one_field(&lp, "k", None)
        {
            return Err(err);
        }
        let duration = Duration::from_secs(self.timeout.ok_or(err)?).min(TTL);
        let until = started + duration;
        if until <= Instant::now() {
            return Err(Failure::Expired);
        }
        Ok(Session {
            display: LoginCode::encode(&scan)?,
            poll,
            until,
        })
    }
}

async fn request(client: &Client, service: Service) -> Result<Session> {
    // No caller-supplied callback or arbitrary service name. All challenge
    // fields originate in a fresh response over verified HTTPS.
    let init = get(client, INIT);
    let setup: Setup = json(match service {
        Service::Passport => init,
        Service::Cloud | Service::Find => init.query(&[("sid", service.name())]),
    })
    .await?;
    setup.validate(service)?;
    issue(client, setup).await
}

async fn issue(client: &Client, setup: Setup) -> Result<Session> {
    let request = get(client, ISSUE).query(&[
        ("sid", setup.sid.as_str()),
        ("qs", &setup.qs),
        ("callback", &setup.callback),
        ("serviceParam", &setup.service_param),
        ("_sign", &setup.sign),
        ("_locale", "zh_CN"),
        ("_qrsize", "400"),
        ("_hasLogo", "false"),
    ]);
    let started = Instant::now();
    json::<Challenge>(request)
        .await?
        .session(started, &setup.sid)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Number {
    Digits(String),
    Integer(u64),
}

// Parse a minimal identity projection. Other fields are skipped by serde.
// The caller wipes its bounded input buffer and never logs the response.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Confirmation {
    code: i32,
    user_id: Option<Number>,
    notification_url: Option<String>,
    security_status: Option<i32>,
}
impl Confirmation {
    fn identity(self, now: Instant) -> Result<Identity> {
        if self.notification_url.is_some_and(|s| !s.is_empty())
            || self.security_status.is_some_and(|v| v != 0)
        {
            return Err(Failure::VerificationRequired);
        }
        if self.code != 0 {
            return Err(Failure::AccountResponse(self.code));
        }
        let number = match self.user_id.ok_or(Failure::Invalid)? {
            Number::Integer(n) => n,
            Number::Digits(s) => {
                let s = Zeroizing::new(s);
                if s.len() > 20 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Failure::Invalid);
                }
                s.parse().map_err(|_| Failure::Invalid)?
            }
        };
        if number < 10000 {
            return Err(Failure::Invalid);
        }
        Ok(Identity {
            cloud_profile: None,
            suffix: (number % 1000) as u16,
            deadline: now + MAX_LOCAL_AGE,
        })
    }
}

async fn confirm<T: serde::de::DeserializeOwned>(
    client: &Client,
    poll: &str,
    until: Instant,
) -> Result<T> {
    let mut transient_failures = 0;
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::Expired);
        }
        match get(client, poll)
            // The account service can keep a single long poll open until
            // phone confirmation. Dropping it every 50 seconds interrupts
            // that wait even though the one-time QR code is still valid.
            .timeout(remaining)
            .send()
            .await
        {
            Ok(resp) => match resp.status().as_u16() {
                200 => return crate::oidc::read_json(resp).await,
                204 => {
                    transient_failures = 0;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
                status @ (401 | 403) => {
                    println!("xiaomi_qr poll_http={status}");
                    return Err(Failure::Denied);
                }
                404 | 410 => return Err(Failure::Expired),
                408 | 502 | 503 | 504 => {
                    println!("xiaomi_qr poll_http={}", resp.status().as_u16());
                }
                status => {
                    println!("xiaomi_qr poll_http={status}");
                    return Err(Failure::Network);
                }
            },
            Err(e) if e.is_timeout() && !e.is_connect() => {
                transient_failures = 0;
                continue;
            }
            Err(e) if e.is_connect() || e.is_request() => {
                println!("xiaomi_qr poll_transport_interrupted=true");
            }
            Err(_) => return Err(Failure::Network),
        };
        if transient_failures == 3 {
            return Err(Failure::Network);
        }
        transient_failures += 1;
        tokio::time::sleep(Duration::from_millis(500 * transient_failures)).await;
    }
}
async fn attempt(tx: &watch::Sender<Status>) -> Result<Identity> {
    let mut account = Account::default();
    let id = account.begin();
    let client = http()?;
    let Session {
        display,
        poll,
        until,
    } = request(&client, Service::Passport).await?;
    account
        .challenge(id, Instant::now(), until)
        .map_err(|_| Failure::Expired)?;
    tx.send_replace(Status::Waiting {
        code: display,
        until,
    });
    let response: Confirmation =
        tokio::time::timeout_at(until.into(), confirm(&client, &poll, until))
            .await
            .map_err(|_| Failure::Expired)??;
    account
        .confirmed(id, Instant::now())
        .map_err(|_| Failure::Expired)?;
    tx.send_replace(Status::Verifying);
    let user = response.identity(Instant::now())?;
    account
        .verified(id, Instant::now(), user.deadline())
        .map_err(|_| Failure::Expired)?;
    Ok(user)
}

pub async fn run(tx: watch::Sender<Status>, mut stop: watch::Receiver<bool>) {
    tokio::select! {
        biased;
        _ = stop.wait_for(|v| *v) => (),
        _ = tx.closed() => (),
        result = attempt(&tx) => {
            tx.send_replace(match result {
                Ok(user)=>Status::Personal(user),
                Err(err)=>Status::Failed(err),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Challenge {
        Challenge {
            code: 0,
            timeout: Some(300),
            login_url: Some(
                "https://a1.account.xiaomi.com/longPolling/login?dc=a1&sid=passport&ticket=example"
                    .into(),
            ),
            lp: Some("https://a1.lp.account.xiaomi.com/lp/s?k=example".into()),
        }
    }
    #[test]
    fn bind_regions_and_reject_redirects_and_other_services() {
        let now = Instant::now();
        for alt in [
            "http://a1.lp.account.xiaomi.com/lp/s?k=test",
            "https://a2.lp.account.xiaomi.com/lp/s?k=test",
            "https://a1.lp.account.xiaomi.com.example.org/lp/s?k=test",
            "https://something@a1.lp.account.xiaomi.com/lp/s?k=test",
            "https://a1.lp.account.xiaomi.com/lp/s?k=test&k=other",
            "https://a1.lp.account.xiaomi.com/lp/s?k=test#x",
            "https://a1.lp.account.xiaomi.com/lp/s",
        ] {
            let mut c = fixture();
            c.lp = Some(alt.into());
            assert!(matches!(
                c.session(now, Service::Passport.name()),
                Err(Failure::UnexpectedChallenge)
            ));
        }
        for s in ["other", "passport&sid=passport", ""] {
            let mut c = fixture();
            c.login_url = c.login_url.map(|val| val.replace("passport", s));
            assert!(c.session(now, Service::Passport.name()).is_err());
        }
    }

    #[test]
    fn enforce_qr_expiry_and_keep_challenge_out_of_debug() {
        let now = Instant::now();
        let mut c = fixture();
        c.timeout = Some(0);
        assert!(matches!(
            c.session(now, Service::Passport.name()),
            Err(Failure::Expired)
        ));
        let mut c = fixture();
        c.timeout = Some(u64::MAX);
        let temp = c.session(now, Service::Passport.name()).unwrap();
        assert_eq!(temp.until, now + TTL);
        let waiting = Status::Waiting {
            code: temp.display,
            until: temp.until,
        };
        assert!(!format!("{waiting:?}").contains("example"));
        assert!(!waiting.signed_in());
        assert_eq!(waiting.at(now + TTL), Status::Failed(Failure::Expired));
    }

    #[test]
    fn only_positive_confirmation_with_account_counts() {
        for body in [
            r#"{"code":0}"#,
            r#"{"code":0,"userId":null}"#,
            r#"{"code":0,"userId":0}"#,
            r#"{"code":0,"userId":"1234x"}"#,
            r#"{"code":17,"userId":"1234567"}"#,
            r#"{"code":0,"userId":1234567,"securityStatus":1}"#,
            r#"{"code":0,"userId":"1234567","notificationUrl":"https://example.invalid"}"#,
        ] {
            assert!(
                serde_json::from_str::<Confirmation>(body)
                    .unwrap()
                    .identity(Instant::now())
                    .is_err()
            );
        }
    }

    #[test]
    fn local_confirmation_only_keeps_suffix_and_expires() {
        for body in [
            r#"{"code":0,"userId":1234007,"unused":"sensitive"}"#,
            r#"{"code":0,"userId":"1234007"}"#,
        ] {
            let now = Instant::now();
            let user = serde_json::from_str::<Confirmation>(body)
                .unwrap()
                .identity(now)
                .unwrap();
            assert_eq!(user.label(), "小米账号 · 尾号 007");
            let signed = Status::Personal(user);
            assert!(signed.signed_in());
            assert!(!format!("{signed:?}").contains("007"));
            assert_eq!(
                signed.at(now + MAX_LOCAL_AGE),
                Status::Failed(Failure::SessionExpired)
            );
        }
    }

    #[tokio::test]
    async fn already_cancelled_never_sends_a_request() {
        let (tx, mut updates) = watch::channel(Status::Requesting);
        let (_stop, rx) = watch::channel(true);
        run(tx, rx).await;
        assert!(updates.changed().await.is_err());
        assert_eq!(*updates.borrow(), Status::Requesting);
    }
    #[tokio::test]
    #[ignore = "requests an anonymous one-time login code, never exports it or waits for a user"]
    async fn live_anonymous_challenge_and_cancel() {
        let (tx, mut updates) = watch::channel(Status::Requesting);
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(run(tx, rx));
        updates.changed().await.unwrap();
        {
            let status = updates.borrow_and_update();
            match &*status {
                Status::Waiting { code, until } => {
                    assert!(code.width() > 20 && *until > Instant::now());
                    println!(
                        "challenge_ready=true modules={} remaining_seconds={}",
                        code.width(),
                        until.saturating_duration_since(Instant::now()).as_secs()
                    );
                }
                Status::Failed(err) => panic!("no active challenge ({err})"),
                _ => panic!("unexpected state"),
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(updates.changed().await.is_err());
        assert!(!updates.borrow().signed_in());
    }
}
