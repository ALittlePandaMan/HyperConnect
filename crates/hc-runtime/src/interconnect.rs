//! Own-PC identity checks. No phone grant is created here.
use hc_account::{
    login::Status,
    oidc::Failure,
    personal::{Identity, cloud::interconnect},
};
use std::path::Path;
use tokio::task::JoinSet;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum PcStatus {
    #[default]
    Idle,
    Checking,
    AccountReady,
    Registering,
    Legacy,
    Upgrading,
    Registered,
    VerificationRequired,
    Failed,
    NeedsReview,
    StorageError,
}
impl PcStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle | Self::Checking => "正在检查本机登记",
            Self::AccountReady => "登记本机后，可连接同账号手机，使用妙享桌面和小米妙播。",
            Self::Registering => "正在登记本机",
            Self::Legacy => "升级本机登记后，可从支持的手机打开融合设备中心发起投屏。",
            Self::Upgrading => "正在升级本机登记",
            Self::Registered => "本机身份已验证。",
            Self::VerificationRequired => "小米互联需要重新验证账号，现有云服务不受影响。",
            Self::Failed => "暂时无法验证互联账号，请稍后再试。",
            Self::NeedsReview => "本机身份未能通过核验，已停止连接。请勿重复登记。",
            Self::StorageError => "无法保存本机身份，请检查 Windows 凭据管理器。",
        }
    }
    pub fn registered(self) -> bool {
        matches!(self, Self::Registered | Self::Legacy)
    }
    pub fn can_enable(self) -> bool {
        matches!(self, Self::AccountReady | Self::Legacy)
    }
    pub fn action(self) -> Option<&'static str> {
        match self {
            Self::AccountReady => Some("登记本机"),
            Self::Legacy => Some("升级登记"),
            s if s.can_retry() => Some("重新检查"),
            _ => None,
        }
    }
    pub fn can_retry(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::VerificationRequired | Self::StorageError | Self::NeedsReview
        )
    }
}

#[derive(Default)]
pub(super) struct PcWorker {
    user: Option<Identity>,
    jobs: JoinSet<PcStatus>,
    state: PcStatus,
    retry_at: Option<std::time::Instant>,
}
impl PcWorker {
    pub(super) fn reset(&mut self) {
        // Drop the entire previous queue, including completed but unobserved
        // results. Never publish an old account's result into a new login.
        *self = Self::default();
    }
    // Updating a cloud grant is not a new PC enrollment or a new peer.
    pub(super) fn renew(&mut self, user: &Identity) -> bool {
        if let Some(profile) = user.cloud_profile()
            && self.user.as_ref().and_then(Identity::cloud_profile) == Some(profile)
        {
            self.user = Some(user.clone());
            return true;
        }
        false
    }

    pub(super) fn on_login(&mut self, status: &Status, root: &Path) {
        self.reset();
        if let Status::Personal(user) = status
            && user.cloud_profile().is_some()
        {
            self.user = Some(user.clone());
            self.start(root, false);
        }
    }
    pub(super) fn can_enable(&self, profile: [u8; 16], expected: PcStatus) -> bool {
        !self.busy()
            && self.state == expected
            && expected.can_enable()
            && self
                .user
                .as_ref()
                .and_then(Identity::cloud_profile)
                .is_some_and(|id| id.as_bytes() == &profile)
    }
    pub(super) fn start(&mut self, root: &Path, register: bool) -> PcStatus {
        let Some(profile) = self.user.as_ref().and_then(Identity::cloud_profile) else {
            self.reset();
            return PcStatus::Idle;
        };
        if self.busy() || register && !self.state.can_enable() {
            return self.state;
        }
        let root = root.to_owned();
        self.retry_at = None;
        let upgrade = register && self.state == PcStatus::Legacy;
        self.state = if upgrade {
            PcStatus::Upgrading
        } else if register {
            PcStatus::Registering
        } else {
            PcStatus::Checking
        };
        self.jobs.spawn(async move {
            let service = match interconnect::from_signed_in_profile(&root, profile).await {
                Ok(session) => session,
                Err(Failure::VerificationRequired | Failure::SessionExpired | Failure::Denied) => {
                    return PcStatus::VerificationRequired;
                }
                Err(_) => return PcStatus::Failed,
            };
            #[cfg(windows)]
            {
                use interconnect::enrollment::PcKind;
                let result = match service.registered_pc_kind(&root) {
                    Ok(Some(PcKind::Pc)) => return PcStatus::Registered,
                    Ok(Some(PcKind::OtherPc)) if !upgrade => return PcStatus::Legacy,
                    Ok(Some(PcKind::OtherPc)) => service.select_pc(&root, PcKind::Pc, true).await,
                    Ok(None) if !register => return PcStatus::AccountReady,
                    Ok(None) if !upgrade => service.register_pc(&root).await,
                    Ok(None) | Err(_) => return PcStatus::NeedsReview,
                };
                // Only restore a legacy connection after validating the active
                // enrollment again. Never repeat a write on a network retry.
                match (result, service.registered_pc_kind(&root)) {
                    (Ok(()), Ok(Some(PcKind::Pc))) => PcStatus::Registered,
                    (_, Ok(Some(PcKind::OtherPc))) if upgrade => PcStatus::Legacy,
                    (error, _) => match error {
                        Err(Failure::Configuration) => PcStatus::StorageError,
                        Err(
                            Failure::VerificationRequired
                            | Failure::SessionExpired
                            | Failure::Denied,
                        ) => PcStatus::VerificationRequired,
                        _ => PcStatus::NeedsReview,
                    },
                }
            }
            #[cfg(not(windows))]
            {
                let _ = service;
                PcStatus::Failed
            }
        });
        self.state
    }
    pub(super) fn registered(&self) -> Option<Identity> {
        self.user
            .clone()
            .filter(|user| self.state.registered() && user.cloud_profile().is_some())
    }
    pub(super) fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }
    pub(super) fn retry_if_due(&mut self, root: &Path) {
        if self
            .retry_at
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.start(root, false);
        }
    }
    pub(super) async fn completed(&mut self) -> PcStatus {
        let result = self.jobs.join_next().await;
        if self
            .user
            .as_ref()
            .and_then(Identity::cloud_profile)
            .is_none()
        {
            self.reset();
        } else {
            self.state = result.and_then(Result::ok).unwrap_or(PcStatus::Failed);
            // Repeat only the read-only status check, never enrollment or a
            // denied request for phone/account authorization.
            self.retry_at = (self.state == PcStatus::Failed)
                .then(|| std::time::Instant::now() + std::time::Duration::from_secs(30));
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enrollment_is_explicit_and_legacy_users_can_still_connect() {
        for state in [
            PcStatus::Idle,
            PcStatus::Checking,
            PcStatus::Registering,
            PcStatus::Upgrading,
            PcStatus::Failed,
            PcStatus::NeedsReview,
            PcStatus::VerificationRequired,
            PcStatus::StorageError,
        ] {
            assert!(!state.registered());
            assert!(!state.can_enable());
        }
        assert!(PcStatus::AccountReady.can_enable());
        assert!(!PcStatus::AccountReady.registered());
        assert!(PcStatus::Legacy.registered() && PcStatus::Legacy.can_enable());
        assert!(PcStatus::Registered.registered() && !PcStatus::Registered.can_enable());
        assert!(PcStatus::Registered.action().is_none());
    }
    #[tokio::test]
    async fn neither_an_unverified_session_nor_a_delayed_result_can_register() {
        let mut worker = PcWorker::default();
        worker.on_login(&Status::SignedOut, Path::new("test"));
        assert!(!worker.can_enable([1; 16], PcStatus::AccountReady));
        assert_eq!(worker.start(Path::new("test"), true), PcStatus::Idle);
        assert!(!worker.busy());
        worker.jobs.spawn(async { PcStatus::Registered });
        tokio::task::yield_now().await;
        worker.reset();
        assert!(!worker.busy());
        assert_eq!(worker.state, PcStatus::Idle);
    }
}
