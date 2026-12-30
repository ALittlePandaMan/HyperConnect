//! Phone-initiated full-desktop requests on an authenticated CAST channel.
use super::{
    CastShared, Channel, ChannelEvent, ChannelInner, Session, SessionEvent, SessionInner,
    SessionState,
};
use crate::{
    Result,
    protocol::messages::mirror::{self, FrameDecoder},
};
use anyhow::{Context, ensure};
use std::{
    fmt,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::broadcast::error::RecvError, time};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_INTERVAL: Duration = Duration::from_millis(250);

/// One short-lived request, bound to the exact verified session and CAST channel.
/// Clones share the same one-use acceptance state.
#[derive(Clone)]
pub struct PhoneCastRequest(Arc<RequestInner>);

struct RequestInner {
    received_at: Instant,
    mirror_session_id: u64,
    channel: Weak<ChannelInner>,
    accepted: AtomicBool,
}

impl fmt::Debug for PhoneCastRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneCastRequest")
            .field("received_at", &self.received_at())
            .finish_non_exhaustive()
    }
}

impl PhoneCastRequest {
    pub fn received_at(&self) -> Instant {
        self.0.received_at
    }
}

pub(super) struct PhoneCastIngress {
    session: Weak<SessionInner>,
    decoder: FrameDecoder,
    last_request: Option<Instant>,
}

impl PhoneCastIngress {
    pub(super) fn new(session: &Session) -> Self {
        Self {
            session: Arc::downgrade(&session.inner),
            decoder: FrameDecoder::default(),
            last_request: None,
        }
    }

    /// Consumes application data only after the CAST SDK association completes.
    pub(super) fn receive(&mut self, channel: &Weak<ChannelInner>, data: &[u8]) {
        let Some(inner) = self.session.upgrade() else {
            return;
        };
        let session = Session { inner };
        if !session.phone_cast_allowed() {
            return;
        }
        let mirror_session_id = match self.decoder.desktop_prepare(data) {
            Ok(Some(id)) => id,
            Ok(None) => return,
            Err(_) => {
                self.decoder = FrameDecoder::default();
                return;
            }
        };
        let received_at = Instant::now();
        if self
            .last_request
            .is_some_and(|last| received_at - last < REQUEST_INTERVAL)
        {
            return;
        }
        let request = PhoneCastRequest(Arc::new(RequestInner {
            received_at,
            mirror_session_id,
            channel: channel.clone(),
            accepted: AtomicBool::new(false),
        }));
        if session
            .inner
            .events
            .send(SessionEvent::MirrorRequested(request))
            .is_ok()
        {
            self.last_request = Some(received_at);
        }
    }
}

impl Session {
    pub(super) fn phone_cast_allowed(&self) -> bool {
        self.inner.options.publish_cast
            && !self.inner.commands.is_closed()
            && matches!(
                self.state(),
                SessionState::Active {
                    kind: super::LinkKind::Lan | super::LinkKind::Direct
                }
            )
            && self.account().verified_device().is_some()
    }

    /// Refresh the signed-in desktop record on the authenticated control link.
    pub async fn sync_desktop(&self, radios: super::DesktopRadios) -> Result<()> {
        ensure!(self.phone_cast_allowed(), "desktop receiver inactive");
        let (reply, wait) = tokio::sync::oneshot::channel();
        self.inner
            .commands
            .send(super::Command::SyncDesktop { radios, reply })
            .await
            .context("Networking is closed")?;
        wait.await?
    }

    pub fn peer_desktop_services(&self) -> (bool, bool, bool) {
        (
            self.peer_service_data("com.milink.service:FusionDevice")
                .is_some(),
            self.peer_service_data(super::CAST_SERVICE).is_some(),
            self.peer_service_data(crate::protocol::service::SHARED_CHANNEL)
                .is_some(),
        )
    }

    /// Accept the desktop request and obtain a lease for its source CAST channel.
    pub async fn accept_phone_cast(&self, request: PhoneCastRequest) -> Result<Channel> {
        let deadline = request.received_at() + REQUEST_TIMEOUT;
        ensure!(Instant::now() < deadline, "phone CAST request expired");
        time::timeout_at(deadline.into(), async {
            ensure!(self.phone_cast_allowed(), "phone CAST unavailable");
            let inner = request
                .0
                .channel
                .upgrade()
                .context("phone CAST channel ended")?;
            ensure!(
                inner.control.same_channel(&self.inner.commands)
                    && inner.service == super::CAST_SERVICE,
                "phone CAST request from another session"
            );
            let channel = Channel { inner, lease: None };
            let mut current = self.inner.cast.current.lock().await;
            ensure!(
                self.phone_cast_allowed() && Instant::now() < deadline,
                "phone CAST request no longer valid"
            );
            ensure!(
                !channel.is_closed() && !channel.inner.commands.is_closed(),
                "phone CAST channel ended"
            );
            ensure!(
                current.as_ref().is_none_or(|shared| {
                    Arc::ptr_eq(&shared.channel.inner, &channel.inner)
                        || shared.users.load(Ordering::Acquire) == 0
                        || shared.channel.is_closed()
                }),
                "another CAST channel is in use"
            );
            ensure!(
                !request.0.accepted.swap(true, Ordering::AcqRel),
                "phone CAST request already accepted"
            );
            let lease = match current
                .as_ref()
                .filter(|shared| Arc::ptr_eq(&shared.channel.inner, &channel.inner))
            {
                Some(shared) => shared.acquire(),
                None => {
                    let shared = Arc::new(CastShared {
                        channel,
                        users: AtomicUsize::new(0),
                    });
                    let lease = shared.acquire();
                    if let Some(previous) = current.replace(shared) {
                        let previous = &previous.channel;
                        if previous.id() != lease.id()
                            && !previous.inner.closed.swap(true, Ordering::AcqRel)
                        {
                            let previous = previous.clone();
                            tokio::spawn(async move {
                                let _ = previous.close_transport().await;
                            });
                        }
                    }
                    lease
                }
            };
            drop(current);
            ensure!(self.phone_cast_allowed(), "phone CAST unavailable");
            lease
                .send(&mirror::desktop_prepare_ack(request.0.mirror_session_id))
                .await?;
            Ok(lease)
        })
        .await
        .context("phone CAST request expired")?
    }

    // PC Manager accepts a phone-created presence channel next to CAST. Its
    // packets are not screen commands. Don't retain payloads, send synthetic
    // input or interpret a channel coming online as permission to open a screen.
    async fn accept_presence(&self) {
        use crate::protocol::service::SHARED_CHANNEL;
        while !self.is_closed() && self.inner.options.publish_cast {
            let Ok(channel) = self.accept_channel(SHARED_CHANNEL).await else {
                time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            if !self.phone_cast_allowed() {
                let _ = channel.close().await;
                continue;
            }
            self.report_phase("desktop: shared channel ready");
            let mut events = channel.subscribe();
            let mut first = true;
            while !channel.is_closed() {
                match events.recv().await {
                    Ok(ChannelEvent::Data(_)) if first => {
                        first = false;
                        self.report_phase("desktop: shared channel active");
                    }
                    Ok(ChannelEvent::Data(_)) | Err(RecvError::Lagged(_)) => {}
                    Ok(ChannelEvent::Closed(_)) | Err(RecvError::Closed) => break,
                }
            }
            self.report_phase("desktop: shared channel closed");
        }
    }

    async fn serve_hardware_metadata(&self) {
        use crate::protocol::service::CAMERA_METADATA;
        while !self.is_closed() && self.inner.options.publish_cast {
            let Ok(channel) = self.accept_channel(CAMERA_METADATA).await else {
                time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            if !self.phone_cast_allowed() {
                let _ = channel.close().await;
                continue;
            }
            // Single consumer of the initial SDK receiver, including packets
            // buffered between association and delivery to accept_channel().
            self.report_phase("desktop: metadata ready");
            let mut events = channel.subscribe();
            while self.phone_cast_allowed() && !channel.is_closed() {
                match events.recv().await {
                    Ok(ChannelEvent::Data(data)) => {
                        if let Some(response) = metadata_reply(
                            &data,
                            &self.account().short_id(),
                            self.account().device_type as u64,
                        ) {
                            if channel.send(&response).await.is_err() {
                                break;
                            }
                            self.report_phase("desktop: metadata replied");
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Ok(ChannelEvent::Closed(_)) | Err(RecvError::Closed) => break,
                }
            }
            if !channel.is_closed() {
                let _ = channel.close().await;
            }
        }
    }

    pub async fn maintain_phone_cast(&self) {
        tokio::join!(
            self.accept_presence(),
            self.keep_cast_ready(),
            self.serve_hardware_metadata()
        );
    }

    /// Keep an idle CAST channel available for phones that send prepares on a
    /// PC-opened channel. The regular pool serves both this reader and viewers.
    async fn keep_cast_ready(&self) {
        loop {
            if !self.inner.options.publish_cast || self.is_closed() {
                std::future::pending::<()>().await;
            }
            // A short background attempt leaves time for a phone-opened channel
            // to claim a lease if both sides initiate CAST at once.
            if self.phone_cast_allowed()
                && let Ok(Ok(channel)) =
                    time::timeout(Duration::from_secs(3), self.open_cast()).await
            {
                // Leave the initial frames available to the first viewer.
                let mut events = channel.inner.events.subscribe();
                let _ = channel.close().await;
                while matches!(
                    events.recv().await,
                    Ok(ChannelEvent::Data(_)) | Err(RecvError::Lagged(_))
                ) {}
            }
            time::sleep(Duration::from_secs(3)).await;
        }
    }
}

pub(super) fn metadata_reply(data: &[u8], own_id: &str, device_type: u64) -> Option<Vec<u8>> {
    use crate::protocol::messages::camera::{CameraEnvelope, METADATA_CATEGORY, metadata_response};
    use prost::Message;
    if data.len() > 64 * 1024 {
        return None;
    }
    let envelope = CameraEnvelope::decode(data).ok()?;
    let body = envelope.body.as_ref()?;
    if envelope.category() != METADATA_CATEGORY
        || envelope.packet_type() == 2
        || body.service_name() != "HardwareService"
        || body.code() != 3000011
    {
        return None;
    }
    let (action, status) = match body.action() {
        3 => (4, 0),
        5 | 7 | 11 => (body.action() + 1, 4),
        _ => return None,
    };
    Some(metadata_response(
        own_id,
        envelope.seq_id(),
        device_type,
        action,
        status,
    ))
}

#[cfg(test)]
mod tests {
    use super::metadata_reply;
    use crate::protocol::messages::camera::{CameraEnvelope, metadata_request};
    use prost::Message;

    #[test]
    fn metadata_replies_require_a_recognized_request() {
        let mut req = CameraEnvelope::decode(metadata_request("phone", 1).as_slice()).unwrap();
        let rejected = |packet: &CameraEnvelope| {
            assert!(metadata_reply(&packet.encode_to_vec(), "pc", 21).is_none());
        };
        req.packet_type = Some(2);
        rejected(&req);
        req.packet_type = Some(1);
        req.body.as_mut().unwrap().service_name = Some("OtherService".into());
        rejected(&req);
        req.body.as_mut().unwrap().service_name = Some("HardwareService".into());
        req.body.as_mut().unwrap().code = Some(0);
        rejected(&req);
        req.body.as_mut().unwrap().code = Some(3000011);
        req.body.as_mut().unwrap().action = Some(4);
        rejected(&req);
        req.body = None;
        rejected(&req);
    }

    #[test]
    fn metadata_queries_never_share_hardware_or_answer_other_protocols() {
        let mut req = CameraEnvelope::decode(metadata_request("phone", 1).as_slice()).unwrap();
        for action in [3, 5, 7, 11] {
            req.body.as_mut().unwrap().action = Some(action);
            let raw = metadata_reply(&req.encode_to_vec(), "pc", 21).unwrap();
            let reply = CameraEnvelope::decode(raw.as_slice()).unwrap();
            assert_eq!(reply.seq_id(), req.seq_id());
            let body = reply.body.unwrap();
            assert!(body.hardware.is_empty());
            assert_eq!(body.action(), action + 1);
            assert_eq!(body.status(), if action == 3 { 0 } else { 4 });
            assert!(metadata_reply(&raw, "pc", 21).is_none());
        }
        req.category = Some("other".into());
        assert!(metadata_reply(&req.encode_to_vec(), "pc", 21).is_none());
        assert!(metadata_reply(&[255; 64 * 1024 + 1], "pc", 21).is_none());
    }
}
