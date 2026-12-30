//! Separate interactive account confirmation from registered application grants.
pub mod login;
pub mod oidc;
pub mod personal;
use std::time::Instant;
use thiserror::Error;

pub const LOGIN_BLOCKED: &str = "尚未配置已登记的小米应用和授权回调服务，无法使用应用授权登录。";
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Phase {
    #[default]
    LoggedOut,
    Requesting,
    Waiting,
    Verifying,
    SignedIn,
    Expired,
}
#[derive(Debug, Error, PartialEq)]
pub enum LoginError {
    #[error("{LOGIN_BLOCKED}")]
    Unavailable,
    #[error("授权会话已失效")]
    Stale,
}
#[derive(Default)]
pub struct Account {
    generation: u64,
    phase: Phase,
    expires: Option<Instant>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Attempt(u64);
impl Account {
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = Phase::LoggedOut;
        self.expires = None;
    }
    pub fn begin(&mut self) -> Attempt {
        self.cancel();
        self.phase = Phase::Requesting;
        Attempt(self.generation)
    }
    pub fn phase(&mut self, now: Instant) -> Phase {
        if self.expires.is_some_and(|e| e <= now) {
            self.cancel();
            self.phase = Phase::Expired;
        }
        self.phase
    }
    fn transition(
        &mut self,
        id: Attempt,
        from: Phase,
        to: Phase,
        now: Instant,
        deadline: Option<Instant>,
    ) -> Result<(), LoginError> {
        if id.0 != self.generation || self.phase(now) != from || deadline.is_some_and(|t| t <= now)
        {
            return Err(LoginError::Stale);
        }
        self.phase = to;
        if deadline.is_some() {
            self.expires = deadline;
        }
        Ok(())
    }
    pub fn challenge(
        &mut self,
        id: Attempt,
        now: Instant,
        expires: Instant,
    ) -> Result<(), LoginError> {
        self.transition(id, Phase::Requesting, Phase::Waiting, now, Some(expires))
    }
    pub fn confirmed(&mut self, id: Attempt, now: Instant) -> Result<(), LoginError> {
        self.transition(id, Phase::Waiting, Phase::Verifying, now, None)
    }
    pub fn verified(
        &mut self,
        id: Attempt,
        now: Instant,
        expires: Instant,
    ) -> Result<(), LoginError> {
        self.transition(id, Phase::Verifying, Phase::SignedIn, now, Some(expires))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadlines_and_late_callbacks() {
        let mut a = Account::default();
        let n = Instant::now();
        let e = n + std::time::Duration::from_secs(1);
        let id = a.begin();
        a.challenge(id, n, e).unwrap();
        assert!(a.verified(id, n, e).is_err());
        assert_eq!(a.phase(e), Phase::Expired);
        let next = a.begin();
        a.challenge(next, n, e).unwrap();
        assert!(a.confirmed(id, n).is_err());
        a.confirmed(next, n).unwrap();
        a.cancel();
        assert!(a.verified(next, n, e).is_err());
    }
}
