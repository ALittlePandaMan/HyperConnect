//! Bounded async UDP + KCP segment framing session with backpressure & cancel.
//!
//! Authentication is strictly enforced via `IdentityProvider` before any session
//! transitions to `PeerIdentityVerified` or `SessionConnected`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hc_core::PeerCapabilityState;
use hc_identity::{IdentityError, IdentityProvider};
use hc_protocol::{LYRA_KCP_CONV, MctlDisconnectNotify};
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub const DEFAULT_QUEUE_CAPACITY: usize = 64;
pub const MAX_UDP_DATAGRAM_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("authentication failed: {0}")]
    Auth(#[from] IdentityError),
    #[error("session cancelled")]
    Cancelled,
    #[error("operation timed out")]
    Timeout,
    #[error("queue full (backpressure)")]
    Backpressure,
    #[error("invalid KCP frame: {0}")]
    InvalidFrame(String),
    #[error("peer rejected first segment with code 0x{0:04x}")]
    FirstSegmentRejected(u16),
    #[error("peer disconnected via MCTL notify")]
    PeerDisconnected,
}

/// Adapters must authenticate every datagram and bind it to the negotiated peer.
/// Plain UDP is confined to loopback in the test target.
pub trait DatagramProtection: Send + Sync {
    fn protect(&self, data: &[u8]) -> Result<Vec<u8>, TransportError>;
    fn unprotect(&self, data: &[u8]) -> Result<Vec<u8>, TransportError>;
    fn verify_control(&self, _data: &[u8]) -> bool {
        false
    }
}
#[cfg(test)]
struct Loopback;
#[cfg(test)]
impl DatagramProtection for Loopback {
    fn protect(&self, b: &[u8]) -> Result<Vec<u8>, TransportError> {
        Ok(b.to_vec())
    }
    fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>, TransportError> {
        Ok(b.to_vec())
    }
    fn verify_control(&self, _: &[u8]) -> bool {
        true
    }
}

#[derive(Clone, Default)]
struct Output(Arc<std::sync::Mutex<Vec<Vec<u8>>>>);
impl std::io::Write for Output {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let mut q = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("send queue closed"))?;
        if q.len() >= 512 {
            return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        }
        q.push(b.to_vec());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub struct UdpKcpSession {
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    cancelled: AtomicBool,
    state: PeerCapabilityState,
    tx: mpsc::Sender<Vec<u8>>,
    pending: tokio::sync::Mutex<mpsc::Receiver<Vec<u8>>>,
    engine: mpsc::Sender<Vec<u8>>,
    input: Option<mpsc::Receiver<Vec<u8>>>,
    received: tokio::sync::Mutex<mpsc::Receiver<Result<Vec<u8>, TransportError>>>,
    output: Option<mpsc::Sender<Result<Vec<u8>, TransportError>>>,
    pump: Option<tokio::task::JoinHandle<()>>,
    wake: tokio::sync::Notify,
}
impl Drop for UdpKcpSession {
    fn drop(&mut self) {
        self.cancel();
    }
}
impl UdpKcpSession {
    pub async fn bind(
        local: SocketAddr,
        peer: SocketAddr,
        queue_cap: usize,
    ) -> Result<Self, TransportError> {
        let socket = Arc::new(UdpSocket::bind(local).await?);
        if peer.port() != 0 {
            socket.connect(peer).await?;
        }
        let capacity = queue_cap.clamp(1, 128);
        let (tx, pending) = mpsc::channel(capacity);
        let (engine, input) = mpsc::channel(capacity);
        let (output, received) = mpsc::channel(capacity);
        Ok(Self {
            socket,
            peer,
            cancelled: AtomicBool::new(false),
            state: PeerCapabilityState::ServiceDiscovered,
            tx,
            pending: pending.into(),
            engine,
            input: Some(input),
            received: received.into(),
            output: Some(output),
            pump: None,
            wake: Default::default(),
        })
    }
    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.socket.local_addr()?)
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(task) = &self.pump {
            task.abort()
        }
        self.wake.notify_one();
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub fn state(&self) -> PeerCapabilityState {
        self.state
    }
    #[cfg(test)]
    fn verify_peer(&mut self, p: &dyn IdentityProvider, c: &[u8]) -> Result<(), TransportError> {
        if !self.peer.ip().is_loopback() || !self.local_addr()?.ip().is_loopback() {
            return Err(TransportError::InvalidFrame("test loopback only".into()));
        }
        self.establish(p, c, Arc::new(Loopback))
    }
    pub fn establish(
        &mut self,
        p: &dyn IdentityProvider,
        c: &[u8],
        guard: Arc<dyn DatagramProtection>,
    ) -> Result<(), TransportError> {
        if self.is_cancelled() || self.peer.port() == 0 {
            return Err(TransportError::Cancelled);
        }
        p.verify_peer_credential(c)?;
        let rx = self.input.take().ok_or(TransportError::Backpressure)?;
        let tx = self.output.take().ok_or(TransportError::Backpressure)?;
        self.state = PeerCapabilityState::SessionConnected;
        let socket = self.socket.clone();
        self.pump = Some(tokio::spawn(async move {
            if let Err(err) = run(socket, guard, rx, &tx).await {
                let _ = tx.send(Err(err)).await;
            }
        }));
        Ok(())
    }
    fn check(&self) -> Result<(), TransportError> {
        if self.is_cancelled() {
            return Err(TransportError::Cancelled);
        }
        if self.state != PeerCapabilityState::SessionConnected {
            return Err(IdentityError::Unavailable(
                "missing authenticated datagram channel".into(),
            )
            .into());
        }
        Ok(())
    }
    pub fn try_enqueue_payload(&self, payload: Vec<u8>) -> Result<(), TransportError> {
        self.check()?;
        if payload.is_empty() || payload.len() > MAX_UDP_DATAGRAM_BYTES {
            return Err(TransportError::InvalidFrame(
                "invalid message length".into(),
            ));
        }
        self.tx
            .try_send(payload)
            .map_err(|_| TransportError::Backpressure)
    }
    pub async fn flush_one(&self) -> Result<bool, TransportError> {
        self.check()?;
        let mut q = self.pending.lock().await;
        if q.is_empty() {
            return Ok(false);
        }
        let permit = self
            .engine
            .reserve()
            .await
            .map_err(|_| TransportError::PeerDisconnected)?;
        if let Ok(p) = q.try_recv() {
            permit.send(p);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub async fn recv_payload(&self, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        self.check()?;
        tokio::select! {
         _=self.wake.notified()=>Err(TransportError::Cancelled),
         res=tokio::time::timeout(timeout,async{self.received.lock().await.recv().await})=>res.map_err(|_|TransportError::Timeout)?.ok_or(TransportError::PeerDisconnected)?
        }
    }
    #[cfg(test)]
    async fn send_raw_datagram(&self, data: &[u8]) -> Result<(), TransportError> {
        self.socket.send(data).await?;
        Ok(())
    }
}
async fn run(
    socket: Arc<UdpSocket>,
    guard: Arc<dyn DatagramProtection>,
    mut rx: mpsc::Receiver<Vec<u8>>,
    tx: &mpsc::Sender<Result<Vec<u8>, TransportError>>,
) -> Result<(), TransportError> {
    let out = Output::default();
    let mut k = kcp::Kcp::new(LYRA_KCP_CONV, out.clone());
    let invalid = |e: kcp::Error| TransportError::InvalidFrame(e.to_string());
    k.set_mtu(1200).map_err(invalid)?;
    k.set_wndsize(128, 128);
    k.set_nodelay(true, 15, 2, false);
    let mut buf = vec![0; MAX_UDP_DATAGRAM_BYTES];
    let start = tokio::time::Instant::now();
    let mut timer = tokio::time::interval(Duration::from_millis(15));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
          _=timer.tick()=>{},
          p=rx.recv(),if k.wait_snd()<128=>{let Some(p)=p else{return Ok(())};k.send(&p).map_err(invalid)?;},
          n=socket.recv(&mut buf)=>{
            let msg=guard.unprotect(&buf[..n?])?;
            // A protection adapter may discard a datagram without delivering a payload.
            if msg.is_empty(){continue;}
            if MctlDisconnectNotify::is_mctl_prefix(&msg){
             if guard.verify_control(&msg)&&MctlDisconnectNotify::decode(&msg).is_ok(){return Err(TransportError::PeerDisconnected)}
             continue;
            }
            k.input(&msg).map_err(invalid)?;
          }
        }
        k.update(start.elapsed().as_millis() as u32)
            .map_err(invalid)?;
        if k.is_dead_link() {
            return Err(TransportError::Timeout);
        }
        let batch = std::mem::take(&mut *out.0.lock().map_err(|_| TransportError::Cancelled)?);
        for b in batch {
            socket.send(&guard.protect(&b)?).await?;
        }
        while tx.capacity() > 0 {
            let Ok(size) = k.peeksize() else { break };
            if size == 0 || size > MAX_UDP_DATAGRAM_BYTES {
                return Err(TransportError::InvalidFrame(
                    "invalid KCP message length".into(),
                ));
            }
            let mut b = vec![0; size];
            k.recv(&mut b).map_err(invalid)?;
            tx.try_send(Ok(b)).map_err(|_| TransportError::Cancelled)?;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use hc_identity::{LocalTestOnlyIdentity, UnavailableIdentityProvider};

    #[tokio::test]
    async fn unverified_session_cannot_send_business_payload() {
        let mut s = UdpKcpSession::bind(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:9".parse().unwrap(),
            2,
        )
        .await
        .unwrap();
        assert!(matches!(
            s.try_enqueue_payload(b"hi".to_vec()),
            Err(TransportError::Auth(_))
        ));
        assert!(matches!(
            s.verify_peer(&UnavailableIdentityProvider, b"x"),
            Err(TransportError::Auth(IdentityError::Unavailable(_)))
        ));
    }

    #[tokio::test]
    async fn localhost_loopback_kcp_roundtrip_backpressure_and_cancel() {
        // Explicit LOCAL SIMULATION only (not Xiaomi phone interoperability).
        // Reserve both ephemeral ports until the end of the test. Windows
        // can reissue the same port immediately after a probe is dropped.
        let mut client = UdpKcpSession::bind(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
            1,
        )
        .await
        .unwrap();
        let mut server = UdpKcpSession::bind(
            "127.0.0.1:0".parse().unwrap(),
            client.local_addr().unwrap(),
            1,
        )
        .await
        .unwrap();
        client.peer = server.local_addr().unwrap();
        client.socket.connect(client.peer).await.unwrap();
        let id = LocalTestOnlyIdentity::new(b"sim-only-token".to_vec());
        client.verify_peer(&id, b"sim-only-token").unwrap();
        server.verify_peer(&id, b"sim-only-token").unwrap();

        client.try_enqueue_payload(b"hello-kcp".to_vec()).unwrap();
        assert!(matches!(
            client.try_enqueue_payload(b"overflow".to_vec()),
            Err(TransportError::Backpressure)
        ));
        assert!(client.flush_one().await.unwrap());
        let got = server.recv_payload(Duration::from_secs(2)).await.unwrap();
        assert_eq!(got, b"hello-kcp");

        let big = vec![0x5a; 65536];
        client.try_enqueue_payload(big.clone()).unwrap();
        client.flush_one().await.unwrap();
        assert_eq!(
            server.recv_payload(Duration::from_secs(6)).await.unwrap(),
            big
        );
        // MCTL disconnect handling.
        let mctl = MctlDisconnectNotify {
            version: 1,
            msg_type: 1,
            body_len: 12,
            param0_be: 1,
            param1_be: 0,
            checksum_raw: [0; 4],
        };
        client.send_raw_datagram(&mctl.encode()).await.unwrap();
        assert!(matches!(
            server.recv_payload(Duration::from_secs(2)).await,
            Err(TransportError::PeerDisconnected)
        ));

        client.cancel();
        assert!(matches!(
            client.try_enqueue_payload(b"after-cancel".to_vec()),
            Err(TransportError::Cancelled)
        ));
    }
}
