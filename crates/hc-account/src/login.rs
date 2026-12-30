//! One interactive attempt. Control and credentials remain on the worker.
use crate::{Account, oidc::*};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use zeroize::Zeroizing;

/// Only the temporary display bitmap crosses the worker boundary.
#[derive(Clone)]
pub struct LoginCode {
    side: usize,
    cells: Arc<Zeroizing<Vec<u8>>>,
}
impl PartialEq for LoginCode {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cells, &other.cells)
    }
}
impl Eq for LoginCode {}
impl LoginCode {
    pub fn encode(value: &str) -> Result<Self> {
        if value.is_empty() || value.len() > 1024 {
            return Err(Failure::UnexpectedChallenge);
        }
        let qr = qrcode::QrCode::new(value.as_bytes()).map_err(|_| Failure::UnexpectedChallenge)?;
        let side = qr.width();
        let cells = qr
            .into_colors()
            .into_iter()
            .map(|c| u8::from(c == qrcode::Color::Dark))
            .collect();
        Ok(Self {
            side,
            cells: Arc::new(Zeroizing::new(cells)),
        })
    }
    pub fn width(&self) -> usize {
        self.side
    }
    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.side && y < self.side && self.cells[y * self.side + x] != 0
    }
}

#[derive(Default, Clone, PartialEq, Eq)]
pub enum Status {
    #[default]
    SignedOut,
    Cancelling,
    Requesting,
    Waiting {
        code: LoginCode,
        until: Instant,
    },
    Verifying,
    SignedIn(Verified),
    Personal(crate::personal::Identity),
    Failed(Failure),
}
impl std::fmt::Debug for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}
impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Self::SignedOut => "未登录",
            Self::Cancelling => "正在取消登录",
            Self::Requesting => "申请二维码中",
            Self::Waiting { .. } => "等待扫码确认",
            Self::Verifying => "正在验证身份",
            Self::Personal(user) if user.deadline() > Instant::now() => "小米账号已登录",
            Self::SignedIn(user) if user.deadline() > Instant::now() => "小米账号已验证",
            Self::SignedIn(_) | Self::Personal(_) | Self::Failed(Failure::SessionExpired) => {
                "登录已过期"
            }
            Self::Failed(Failure::Expired) => "二维码已过期",
            Self::Failed(_) => "登录未完成",
        }
    }
    pub fn pending(&self) -> bool {
        matches!(
            self,
            Self::Requesting | Self::Waiting { .. } | Self::Verifying | Self::Cancelling
        )
    }
    pub fn signed_in(&self) -> bool {
        matches!(self,Self::SignedIn(user) if user.deadline()>Instant::now())
            || matches!(self,Self::Personal(user) if user.deadline()>Instant::now())
    }
    /// Reduce stale events before publishing, even when a network task or
    /// the UI thread was suspended at the deadline.
    pub fn at(&self, now: Instant) -> Self {
        match self {
            Self::Waiting { until, .. } if *until <= now => Self::Failed(Failure::Expired),
            Self::SignedIn(user) if user.deadline() <= now => Self::Failed(Failure::SessionExpired),
            Self::Personal(user) if user.deadline() <= now => Self::Failed(Failure::SessionExpired),
            _ => self.clone(),
        }
    }
}

pub async fn run(reg: Registration, tx: watch::Sender<Status>, mut stop: watch::Receiver<bool>) {
    let result = attempt(reg, &tx, &mut stop).await;
    if *stop.borrow() {
        return;
    }
    tx.send_replace(match result {
        Ok(user) => Status::SignedIn(user),
        Err(e) => Status::Failed(e),
    });
}
async fn attempt(
    reg: Registration,
    tx: &watch::Sender<Status>,
    stop: &mut watch::Receiver<bool>,
) -> Result<Verified> {
    let mut account = Account::default();
    let id = account.begin();
    let nonce = random()?;
    let client = http()?;
    tokio::select! {
        biased;
        _=stop.wait_for(|v| *v)=>return Err(Failure::Expired),
        result=provider(&client)=>{result?;}
    }
    if *stop.borrow() {
        return Err(Failure::Expired);
    }
    let until = Instant::now() + TTL;
    let request = Begin {
        nonce: nonce.clone(),
        client_id: reg.client_id().into(),
    };
    let ch: Challenge = json(client.post(reg.endpoint("/v1/session")).json(&request)).await?;
    if !valid_random(&ch.poll) || ch.poll == ch.state || ch.poll == nonce {
        return Err(Failure::Invalid);
    }
    let url = Zeroizing::new(reg.authorization(&ch.state, &nonce)?);
    let check = Check { poll: ch.poll };
    let run = async {
        account
            .challenge(id, Instant::now(), until)
            .map_err(|_| Failure::Expired)?;
        tx.send_replace(Status::Waiting {
            code: LoginCode::encode(&url)?,
            until,
        });
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let response: Reply = json(client.post(reg.endpoint("/v1/poll")).json(&check)).await?;
            match response {
                Reply::Waiting => continue,
                Reply::Denied => return Err(Failure::Denied),
                Reply::Failed => return Err(Failure::Invalid),
                Reply::Expired => return Err(Failure::Expired),
                Reply::Ready { id_token } => {
                    let token = Zeroizing::new(id_token);
                    account
                        .confirmed(id, Instant::now())
                        .map_err(|_| Failure::Expired)?;
                    tx.send_replace(Status::Verifying);
                    let jwks = provider(&client).await?;
                    let verified = verify(&token, &reg, &nonce, &jwks)?;
                    let now = Instant::now();
                    account
                        .verified(id, now, verified.deadline())
                        .map_err(|_| Failure::Expired)?;
                    return Ok(verified);
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        _=stop.wait_for(|v|*v)=>Err(Failure::Expired),
        _=tokio::time::sleep_until(until.into())=>Err(Failure::Expired),
        outcome=run=>outcome,
    };
    if result.is_err() {
        let _ = client
            .post(reg.endpoint("/v1/cancel"))
            .timeout(Duration::from_secs(2))
            .json(&check)
            .send()
            .await;
    }
    result
}
