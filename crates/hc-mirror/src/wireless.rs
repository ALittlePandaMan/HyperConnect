//! Single authenticated peer, independent of the Windows desktop adapter.
//! The caller owns one instance per signed-in account and full device key.
//! No Android application or screen is opened automatically.
use hc_identity::{IdentityError, IdentityProvider, PeerGrant};
use hc_protocol::{cast, recent_apps};
use std::{sync::Arc, time::Instant};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("different account or peer")]
    Mismatch,
    #[error("device pairing required")]
    PairingRequired,
    #[error("inactive or stale connection")]
    Inactive,
    #[error("service unavailable or invalid selection")]
    Unavailable,
    #[error(transparent)]
    Recent(#[from] recent_apps::Error),
    #[error(transparent)]
    Cast(#[from] cast::Error),
}

/// A handle is minted only after the provider verifies this particular link.
/// Pointer identity prevents late callbacks from another peer or connection.
#[derive(Clone)]
pub struct Connection(Arc<()>);

#[derive(Default, Clone, Copy)]
pub struct Services {
    pub cast: bool,
    pub recent_apps: bool,
}

struct Link {
    connection: Connection,
    services: Services,
    decoder: recent_apps::Decoder,
    current: Option<Arc<recent_apps::Snapshot>>,
}

pub struct Wireless<P> {
    provider: P,
    account: Uuid,
    device: String,
    grant: Option<Arc<PeerGrant>>,
    link: Option<Link>,
}

impl<P: IdentityProvider> Wireless<P> {
    /// Provider instances must be scoped to the current account and PC.
    /// Supply a stable peer key, never a discovery name, IP or list index.
    pub fn new(provider: P, account: Uuid, device: String) -> Result<Self, Error> {
        if account.is_nil() || device.trim().is_empty() {
            return Err(Error::Mismatch);
        }
        Ok(Self {
            provider,
            account,
            device,
            grant: None,
            link: None,
        })
    }
    /// Only called by an explicit user request. Pair completion is not
    /// authorization for a particular network connection.
    pub async fn pair(&mut self) -> Result<(), Error> {
        self.link = None;
        self.grant = None;
        let grant = self.provider.pair(&self.device).await?;
        grant.check(&self.device, Instant::now())?;
        self.grant = Some(Arc::new(grant));
        Ok(())
    }
    /// On a new transport connection, authenticate even a previously paired
    /// phone. The provider must bind the proof to the fresh handshake.
    pub async fn on_online(
        &mut self,
        account: Uuid,
        device: &str,
        proof: &[u8],
    ) -> Result<Connection, Error> {
        if self.account != account || self.device != device {
            return Err(Error::Mismatch);
        }
        self.link = None;
        if self.grant.is_none() {
            self.grant = self.provider.restore(&self.device).await?.map(Arc::new);
        }
        let grant = self.grant.as_ref().ok_or(Error::PairingRequired)?;
        grant.check(device, Instant::now())?;
        if proof.is_empty() {
            return Err(Error::Inactive);
        }
        self.provider.verify(grant, device, proof).await?;
        grant.check(device, Instant::now())?;
        let connection = Connection(Arc::new(()));
        self.link = Some(Link {
            connection: connection.clone(),
            services: Services::default(),
            decoder: recent_apps::Decoder::default(),
            current: None,
        });
        Ok(connection)
    }

    /// A given approval can back several fresh, authenticated file channels.
    /// Grant identity is retained on reconnect, never inferred from mDNS.
    pub fn active_grant(&mut self, id: &Connection) -> Result<Arc<PeerGrant>, Error> {
        self.active(id)?;
        self.grant.clone().ok_or(Error::PairingRequired)
    }
    fn active(&mut self, id: &Connection) -> Result<&mut Link, Error> {
        if let Err(error) = self
            .grant
            .as_ref()
            .ok_or(Error::PairingRequired)?
            .check(&self.device, Instant::now())
        {
            self.link = None;
            return Err(error.into());
        }
        self.link
            .as_mut()
            .filter(|link| Arc::ptr_eq(&link.connection.0, &id.0))
            .ok_or(Error::Inactive)
    }

    /// Accept only authenticated service-directory events. A service becoming
    /// available triggers a read request, never a screen creation.
    pub fn services(
        &mut self,
        id: &Connection,
        services: Services,
    ) -> Result<Option<&'static [u8]>, Error> {
        let link = self.active(id)?;
        let request = services.recent_apps && !link.services.recent_apps;
        if !services.recent_apps {
            link.current = None;
            link.decoder = recent_apps::Decoder::default();
        }
        link.services = services;
        Ok(request.then_some(&recent_apps::REQUEST))
    }

    /// Take the newest complete reply. An invalid message closes this
    /// service, and discards previously selectable apps.
    pub fn recent(
        &mut self,
        id: &Connection,
        mut input: &[u8],
    ) -> Result<Option<Arc<recent_apps::Snapshot>>, Error> {
        let link = self.active(id)?;
        if !link.services.recent_apps {
            return Err(Error::Unavailable);
        }
        let mut update = None;
        while !input.is_empty() {
            match link.decoder.next(&mut input) {
                Ok(Some(snapshot)) => update = Some(Arc::new(snapshot)),
                Ok(None) => break,
                Err(e) => {
                    link.services.recent_apps = false;
                    link.current = None;
                    link.decoder = recent_apps::Decoder::default();
                    return Err(e.into());
                }
            }
        }
        if update.is_some() {
            link.current.clone_from(&update);
        }
        Ok(update)
    }

    /// Build inner command bytes for the active cast channel on user click.
    pub fn desktop(&mut self, id: &Connection) -> Result<Vec<u8>, Error> {
        if !self.active(id)?.services.cast {
            return Err(Error::Unavailable);
        }
        Ok(cast::desktop())
    }

    pub fn open_app(
        &mut self,
        id: &Connection,
        selection: &Arc<recent_apps::Snapshot>,
        index: usize,
    ) -> Result<Vec<u8>, Error> {
        let link = self.active(id)?;
        let current = link
            .current
            .as_ref()
            .filter(|s| Arc::ptr_eq(s, selection))
            .ok_or(Error::Inactive)?;
        let app = current.apps.get(index).ok_or(Error::Unavailable)?;
        if !link.services.cast
            || !link.services.recent_apps
            || current
                .apps
                .iter()
                .filter(|a| a.package == app.package)
                .count()
                != 1
        {
            return Err(Error::Unavailable);
        }
        Ok(cast::application(&app.package)?)
    }

    pub fn offline(&mut self, id: &Connection) {
        if self
            .link
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(&l.connection.0, &id.0))
        {
            self.link = None;
        }
    }
    /// Consume the account context even if remote revocation fails.
    pub async fn revoke(self) -> Result<(), Error> {
        self.provider.revoke(&self.device).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hc_identity::{AuthState, Operation, UnavailableIdentityProvider};
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    #[derive(Default)]
    struct Fixture {
        calls: AtomicUsize,
        restored: bool,
    }
    const PROFILE: Uuid = Uuid::from_u128(1);
    fn grant() -> PeerGrant {
        PeerGrant {
            device_key: "phone".into(),
            expires: Instant::now() + Duration::from_secs(60),
        }
    }
    impl IdentityProvider for Fixture {
        fn pair<'a>(&'a self, _: &'a str) -> Operation<'a, PeerGrant> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(grant()) })
        }
        fn restore<'a>(&'a self, _: &'a str) -> Operation<'a, Option<PeerGrant>> {
            Box::pin(async { Ok(self.restored.then(grant)) })
        }
        fn status(&self) -> AuthState {
            AuthState::PendingPairing
        }
        fn verify_peer_credential(&self, proof: &[u8]) -> Result<(), IdentityError> {
            if proof == b"valid" {
                Ok(())
            } else {
                Err(IdentityError::VerificationFailed("fixture".into()))
            }
        }
    }
    const BOTH: Services = Services {
        cast: true,
        recent_apps: true,
    };
    const APPS: &[u8] = &[
        72, 11, 0, 0, 0, 16, 2, 10, 7, 18, 5, 18, 3, b'a', b'.', b'b',
    ];
    #[tokio::test]
    async fn discovery_does_not_auto_pair_or_allow_unavailable_provider() {
        let mut w = Wireless::new(UnavailableIdentityProvider, PROFILE, "phone".into()).unwrap();
        assert!(w.pair().await.is_err());
        assert!(matches!(
            w.on_online(PROFILE, "phone", b"valid").await,
            Err(Error::PairingRequired)
        ));
    }
    #[tokio::test]
    async fn one_approval_then_recheck_every_connection() {
        let mut w = Wireless::new(Fixture::default(), PROFILE, "phone".into()).unwrap();
        assert!(matches!(
            w.on_online(PROFILE, "phone", b"valid").await,
            Err(Error::PairingRequired)
        ));
        w.pair().await.unwrap();
        let old = w.on_online(PROFILE, "phone", b"valid").await.unwrap();
        assert!(w.desktop(&old).is_err());
        assert_eq!(
            w.services(&old, BOTH).unwrap(),
            Some(recent_apps::REQUEST.as_slice())
        );
        assert!(w.services(&old, BOTH).unwrap().is_none());
        assert!(w.recent(&old, &APPS[..6]).unwrap().is_none());
        let first = w.active_grant(&old).unwrap();
        w.offline(&old);
        assert!(w.active_grant(&old).is_err());
        assert!(w.on_online(PROFILE, "other", b"valid").await.is_err());
        assert!(
            w.on_online(Uuid::from_u128(2), "phone", b"valid")
                .await
                .is_err()
        );
        assert!(w.on_online(PROFILE, "phone", b"bad").await.is_err());
        let id = w.on_online(PROFILE, "phone", b"valid").await.unwrap();
        w.offline(&old);
        assert!(Arc::ptr_eq(&first, &w.active_grant(&id).unwrap()));
        assert!(w.services(&old, BOTH).is_err());
        w.services(&id, BOTH).unwrap();
        assert!(w.recent(&old, &APPS[6..]).is_err());
        let list = w.recent(&id, APPS).unwrap().unwrap();
        assert!(w.open_app(&id, &list, 0).is_ok());
        assert_eq!(w.provider.calls.load(Ordering::Relaxed), 1);
    }
    #[tokio::test]
    async fn restored_grant_still_requires_current_services_and_selection() {
        let mut w = Wireless::new(
            Fixture {
                restored: true,
                ..Fixture::default()
            },
            PROFILE,
            "phone".into(),
        )
        .unwrap();
        let id = w.on_online(PROFILE, "phone", b"valid").await.unwrap();
        w.services(
            &id,
            Services {
                recent_apps: true,
                cast: false,
            },
        )
        .unwrap();
        let list = w.recent(&id, APPS).unwrap().unwrap();
        assert!(w.desktop(&id).is_err());
        assert!(w.open_app(&id, &list, 0).is_err());
        w.services(&id, BOTH).unwrap();
        assert!(w.desktop(&id).is_ok());
        assert!(w.open_app(&id, &list, 1).is_err());
        let next = w.recent(&id, APPS).unwrap().unwrap();
        assert!(w.open_app(&id, &list, 0).is_err());
        assert!(w.open_app(&id, &next, 0).is_ok());
        assert!(w.recent(&id, &recent_apps::REQUEST).is_err());
        assert!(w.open_app(&id, &next, 0).is_err());
        Arc::get_mut(w.grant.as_mut().unwrap()).unwrap().expires = Instant::now();
        assert!(matches!(
            w.desktop(&id),
            Err(Error::Identity(IdentityError::Expired))
        ));
        assert!(w.link.is_none());
        assert_eq!(w.provider.calls.load(Ordering::Relaxed), 0);
    }
}
