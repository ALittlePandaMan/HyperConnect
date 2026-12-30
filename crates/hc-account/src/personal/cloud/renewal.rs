//! Refresh only the cloud grant, using the app's own issuer-scoped account
//! session. A refresh is never an instruction to repeat a file or note write.
use super::*;

pub(super) type Grant = Arc<(SessionClient, access::Transport)>;

pub(super) async fn restore(
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    expected: Option<uuid::Uuid>,
) -> Result<Option<CloudSession>> {
    let Some(saved) = store.read(Service::Passport) else {
        return Ok(None);
    };
    let account = notes_account(&saved.owner);
    if expected.is_some_and(|id| id != account) {
        return Err(Failure::Denied);
    }
    let Some(context) = AccountContext::from_saved(saved, account, u64::MAX) else {
        return Ok(None);
    };
    if *stop.borrow() || stop.has_changed().is_err() {
        return Err(Failure::SessionExpired);
    }
    let response = context
        .desktop_login(Service::Cloud.name())
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err(Failure::Denied);
    }
    let decision: Decision = crate::oidc::read_json(response).await?;
    if decision.second_validation == Some(true)
        || decision.security_status.is_some_and(|s| s != 0)
        || decision
            .notification_url
            .as_deref()
            .is_some_and(|url| !url.is_empty())
        || decision.code == 11009
    {
        return Err(Failure::VerificationRequired);
    }
    if decision.code != 0 || decision.location.is_none() {
        return Ok(None);
    }
    if decision.owner()?.as_str() != context.owner.as_str() {
        return Err(Failure::Denied);
    }
    let (mut identity, location, secret) =
        decision.confirm_service(Instant::now(), Service::Cloud)?;
    let transport = access::Transport::new(secret.ok_or(Failure::CloudUnavailable)?)?;
    let service = finish(location, Service::Cloud).await?;
    service.verify_access(&transport).await?;
    if *stop.borrow() || stop.has_changed().is_err() {
        return Err(Failure::SessionExpired);
    }
    identity.deadline = service
        .jar
        .save_verified(
            store,
            context.owner.clone(),
            Some(transport.persistence_secret()),
            stop,
        )
        .ok_or(Failure::CloudUnavailable)?;
    context.remember(store, stop);
    Ok(Some(CloudSession {
        account_client: Some(context),
        identity,
        service,
        transport,
        account,
    }))
}

fn renew_at(deadline: Instant, now: Instant) -> Instant {
    let remaining = deadline.saturating_duration_since(now);
    deadline - (remaining / 5).min(Duration::from_secs(300))
}

// One owner serializes refreshes across notes, gallery and background reads.
// In-flight operations keep their original credential pair until completion.
pub(super) async fn maintain(
    status: &watch::Sender<Status>,
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    account: uuid::Uuid,
    mut deadline: Instant,
    grants: watch::Sender<Grant>,
) -> Failure {
    let mut next = renew_at(deadline, Instant::now());
    let mut earliest = Instant::now();
    loop {
        let current = grants.borrow().clone();
        let unauthorized = tokio::select! {
            biased;
            _=tokio::time::sleep_until(deadline.into())=>return Failure::SessionExpired,
            _=current.0.unauthorized.notified()=>true,
            _=tokio::time::sleep_until(next.into())=>false,
        };
        // Coalesce a burst of failures, including requests already queued
        // during a transient outage. Never run past the verified deadline.
        if Instant::now() < earliest {
            tokio::time::sleep_until(earliest.min(deadline).into()).await;
            if Instant::now() >= deadline {
                return Failure::SessionExpired;
            }
        }
        current.0.jar.retire();
        let result =
            tokio::time::timeout_at(deadline.into(), restore(store, stop, Some(account))).await;
        let now = Instant::now();
        earliest = now + Duration::from_secs(60);
        match result {
            Ok(Ok(Some(mut session))) => {
                deadline = session.identity.deadline();
                session.identity.cloud_profile = Some(account);
                next = renew_at(deadline, now).max(earliest);
                grants.send_replace(Arc::new((session.service, session.transport)));
                status.send_replace(Status::Personal(session.identity));
            }
            Ok(Err(Failure::Network)) => next = earliest,
            _ if unauthorized => return Failure::SessionExpired,
            // A refused proactive refresh does not shorten a still valid grant.
            _ => next = deadline,
        }
    }
}
