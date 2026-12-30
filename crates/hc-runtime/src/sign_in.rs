use hc_account::{
    login::{Status, run},
    oidc::{Failure, Registration},
    personal::cloud::find::{FindCommand, FindLink, FindUpdate},
    personal::cloud::gallery::{self, GalleryCommand, GalleryLink, GalleryState},
};
use std::path::PathBuf;
use tokio::sync::watch;

#[derive(Default)]
pub(super) struct Login {
    session: Option<(watch::Sender<bool>, watch::Receiver<Status>)>,
    status: Status,
    gallery: Option<GalleryLink>,
    find: Option<FindLink>,
}

pub(super) enum LoginMethod {
    Registered,
    Personal,
    Cloud { allow_scan: bool },
}

impl Login {
    pub fn start(
        &mut self,
        method: LoginMethod,
        root: PathBuf,
        account_root: PathBuf,
    ) -> Result<Status, &'static str> {
        let switching = match method {
            LoginMethod::Cloud { .. } => self.gallery.is_none(),
            _ => false,
        };
        if self.signed_in() && !switching {
            return Err("请先退出当前账号。");
        }
        let registration = matches!(method, LoginMethod::Registered)
            .then(Registration::installed)
            .transpose()
            .map_err(|_| hc_account::LOGIN_BLOCKED)?;
        self.cancel();
        self.status = Status::Requesting;
        let (tx, rx) = watch::channel(self.status.clone());
        let (stop, cancelled) = watch::channel(false);
        self.session = Some((stop, rx));
        match method {
            LoginMethod::Registered => {
                let app = registration.ok_or(hc_account::LOGIN_BLOCKED)?;
                tokio::spawn(run(app, tx, cancelled));
            }
            LoginMethod::Cloud { allow_scan } => {
                let (gallery, find) =
                    gallery::connect(tx, cancelled, root, account_root, allow_scan);
                self.gallery = Some(gallery);
                self.find = Some(find);
            }
            LoginMethod::Personal => {
                tokio::spawn(hc_account::personal::run(tx, cancelled));
            }
        }
        Ok(self.status.clone())
    }
    pub fn signed_in(&self) -> bool {
        self.status.signed_in()
    }
    pub fn cancel(&mut self) {
        self.gallery = None;
        self.find = None;
        if let Some((stop, _)) = self.session.take() {
            stop.send_replace(true);
        }
        self.status = Status::SignedOut;
    }

    pub async fn gallery_update(&mut self) -> GalleryState {
        if self.signed_in()
            && let Some(link) = self.gallery.as_mut()
        {
            return link.next_update().await;
        }
        std::future::pending().await
    }

    pub fn find_status(&mut self) -> Option<Status> {
        if !self.signed_in() {
            return None;
        }
        self.find.as_mut()?.take_status()
    }
    pub fn verify_find(&self, start: bool) -> bool {
        self.signed_in() && self.find.as_ref().is_some_and(|link| link.verify(start))
    }
    pub fn retry_find(&self) -> bool {
        self.signed_in() && self.find.as_ref().is_some_and(FindLink::retry)
    }
    pub fn find_update(&mut self) -> Option<FindUpdate> {
        if !self.signed_in() {
            return None;
        }
        self.find.as_mut()?.take_update().map(FindUpdate)
    }
    pub fn find_command(&self, cmd: FindCommand) -> Option<bool> {
        self.find
            .as_ref()
            .filter(|_| self.signed_in())
            .map(|link| link.send(cmd))
    }

    pub fn gallery_command(&self, cmd: GalleryCommand) -> Option<bool> {
        // Every successful cloud login starts a full refresh. Coalesce only
        // that read while the login is pending, never queue writes before login.
        if matches!(cmd, GalleryCommand::Refresh) && self.status.pending() && self.gallery.is_some()
        {
            return Some(true);
        }
        self.gallery
            .as_ref()
            .filter(|link| self.signed_in() && link.available())
            .map(|link| link.send(cmd))
    }
    pub fn changed(&mut self) -> Option<Status> {
        if let Some((_, rx)) = &mut self.session {
            // A sender can close after publishing a final value. Read it even when closed.
            let closed = rx.has_changed().is_err();
            let mut latest = rx.borrow_and_update().at(std::time::Instant::now());
            if closed && latest.pending() {
                latest = Status::Failed(Failure::Network)
            }
            let changed = latest != self.status;
            // A cloud worker lives until logout. Only it owns the session.
            if !latest.pending() && (closed || !latest.signed_in()) {
                self.cancel();
            }
            if changed {
                self.status = latest;
                return Some(self.status.clone());
            }
        }
        if matches!(self.status, Status::SignedIn(_) | Status::Personal(_)) && !self.signed_in() {
            self.cancel();
            self.status = Status::Failed(Failure::SessionExpired);
            return Some(self.status.clone());
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn pending_cloud_login_coalesces_only_the_initial_refresh() {
        let root = tempfile::tempdir().unwrap();
        let mut worker = Login::default();
        let path = root.path().to_owned();
        worker
            .start(LoginMethod::Cloud { allow_scan: false }, path.clone(), path)
            .unwrap();
        for _ in 0..2 {
            assert_eq!(worker.gallery_command(GalleryCommand::Refresh), Some(true));
        }
        assert_eq!(worker.gallery_command(GalleryCommand::Next), None);
        assert_eq!(worker.gallery_command(GalleryCommand::Delete(1)), None);
        worker.cancel();
        assert_eq!(worker.gallery_command(GalleryCommand::Refresh), None);
    }

    #[test]
    fn expired_qr_is_removed_before_a_late_event() {
        let (tx, rx) = watch::channel(Status::Waiting {
            code: hc_account::login::LoginCode::encode("private challenge").unwrap(),
            until: std::time::Instant::now(),
        });
        let (stop, signal) = watch::channel(false);
        let mut worker = Login {
            gallery: None,
            find: None,
            session: Some((stop, rx)),
            status: Status::Requesting,
        };
        assert_eq!(worker.changed(), Some(Status::Failed(Failure::Expired)));
        assert!(*signal.borrow());
        assert!(tx.send(Status::Verifying).is_err());
        assert_eq!(worker.changed(), None);
    }
    #[test]
    fn terminal_callback_observed_after_close() {
        let (tx, rx) = watch::channel(Status::Waiting {
            code: hc_account::login::LoginCode::encode("hidden").unwrap(),
            until: std::time::Instant::now(),
        });
        let (stop, _) = watch::channel(false);
        let mut worker = Login {
            gallery: None,
            find: None,
            session: Some((stop, rx)),
            status: Status::Requesting,
        };
        tx.send_replace(Status::Failed(Failure::Denied));
        drop(tx);
        assert_eq!(worker.changed(), Some(Status::Failed(Failure::Denied)));
        assert_eq!(worker.changed(), None);
    }
    #[test]
    fn cancelled_receiver_is_detached() {
        let (tx, rx) = watch::channel(Status::Verifying);
        let (stop, signal) = watch::channel(false);
        let mut worker = Login {
            gallery: None,
            find: None,
            session: Some((stop, rx)),
            status: Status::Verifying,
        };
        worker.cancel();
        assert!(*signal.borrow());
        assert!(tx.send(Status::Failed(Failure::Denied)).is_err());
        assert_eq!(worker.changed(), None);
        assert!(!worker.signed_in());
    }
}
