//! One bidirectional transfer per negotiated channel. The wire adapter decides
//! framing, file id and integrity encoding. No unverified fallback is selected.
use crate::AppEvent;
use anyhow::{Context, Result, ensure};
use hc_protocol::FileInfo;
use hc_storage::new_id;
use hc_transfer::{STREAM_CHUNK_BYTES, TransferSession};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tokio::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub id: String,
    pub peer: String,
    pub device: String,
    pub file_kind: FileKind,
    pub count: usize,
    pub bytes: u64,
    pub incoming: bool,
}

/// Final paths can differ from the offer if a name was sanitized or already exists.
/// Only the directory is retained in the transfer history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedFiles {
    pub directory: PathBuf,
    pub first: PathBuf,
    pub kind: FileKind,
}
impl ReceivedFiles {
    pub(crate) fn from_paths<'a>(mut paths: impl Iterator<Item = &'a PathBuf>) -> Option<Self> {
        let first = paths.next()?;
        let directory = first.parent()?.to_owned();
        let classify =
            |path: &Path| FileKind::of(&path.file_name().unwrap_or_default().to_string_lossy());
        let mut kind = classify(first);
        for path in paths {
            if classify(path) != kind {
                kind = FileKind::File;
                break;
            }
        }
        Some(Self {
            directory,
            first: first.clone(),
            kind,
        })
    }

    pub fn thumbnail(&self) -> Option<image::RgbaImage> {
        #[cfg(windows)]
        if self.kind == FileKind::Picture {
            return hc_clipboard::preview_image(&self.first);
        }
        None
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub id: String,
    pub done: u64,
    pub bytes: u64,
    pub bytes_per_second: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileKind {
    Picture,
    Video,
    Music,
    Word,
    Excel,
    Presentation,
    Pdf,
    Archive,
    Text,
    #[default]
    File,
}
impl FileKind {
    pub fn of(name: &str) -> Self {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Self::File;
        };
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "heic" | "ico" | "tiff"
            | "tif" => Self::Picture,
            "mp4" | "mov" | "avi" | "mkv" | "flv" | "webm" | "m4v" | "wmv" => Self::Video,
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "aac" | "wma" => Self::Music,
            "doc" | "docx" => Self::Word,
            "xls" | "xlsx" | "csv" => Self::Excel,
            "ppt" | "pptx" => Self::Presentation,
            "pdf" => Self::Pdf,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => Self::Archive,
            "txt" | "md" => Self::Text,
            _ => Self::File,
        }
    }
}
/// Adapters run on a blocking worker, must enforce finite I/O timeouts,
/// and return exactly one bounded file stream per file.
pub trait FileLane: Send {
    fn send_control(&mut self, control: &[u8]) -> Result<()>;
    fn receive_control(&mut self) -> Result<Vec<u8>>;
    fn open_stream(&mut self, index: usize, size: u64) -> Result<Box<dyn Read + '_>>;
    fn send_chunk(&mut self, index: usize, chunk: &[u8]) -> Result<()>;
    fn metadata(&mut self, index: usize, path: &Path) -> Result<FileInfo>;
}
pub struct NegotiatedLane {
    key: String,
    label: String,
    grant: Arc<hc_identity::PeerGrant>,
    adapter: Box<dyn FileLane>,
}
impl NegotiatedLane {
    pub fn new(
        peer: &hc_core::PeerRecord,
        grant: Arc<hc_identity::PeerGrant>,
        session: &hc_transport::UdpKcpSession,
        port: &hc_transport::PortNegotiator,
        adapter: Box<dyn FileLane>,
    ) -> Result<Self> {
        grant.check(&peer.internal_key, Instant::now())?;
        ensure!(
            peer.is_real_device()
                && peer.state.allows_file_transfer()
                && session.state().allows_business_session()
                && !session.is_cancelled(),
            "session not established"
        );
        ensure!(
            matches!(port.state,hc_transport::ChannelState::Ready{peer_port} if peer_port!=0),
            "channel not ready"
        );
        Ok(Self {
            key: peer.internal_key.clone(),
            label: peer
                .display_name
                .clone()
                .unwrap_or_else(|| "已验证设备".into()),
            grant,
            adapter,
        })
    }
    pub fn device(&self) -> &str {
        &self.key
    }
}
/// Consent is valid only for this exact, live grant and destination directory.
/// Two devices with the same label or discovery hash do not share a grant.
/// Weak references never keep authorizations alive after disconnect/logout.
#[derive(Default)]
pub(crate) struct ReceiveConsent {
    allowed: Vec<(std::sync::Weak<hc_identity::PeerGrant>, PathBuf)>,
}
impl ReceiveConsent {
    pub fn allows(&mut self, job: &Job) -> bool {
        self.allowed
            .retain(|(key, _)| key.upgrade().is_some_and(|g| g.expires > Instant::now()));
        self.allowed.iter().any(|(key, dir)| {
            job.directory.as_ref() == Some(dir)
                && key.ptr_eq(&Arc::downgrade(&job.channel.grant))
                && job
                    .channel
                    .grant
                    .check(job.channel.device(), Instant::now())
                    .is_ok()
        })
    }
    pub fn remember(&mut self, job: &Job) {
        let Some(dir) = &job.directory else { return };
        if self.allows(job)
            || job
                .channel
                .grant
                .check(job.channel.device(), Instant::now())
                .is_err()
        {
            return;
        }
        if self.allowed.len() >= 16 {
            self.allowed.remove(0);
        }
        self.allowed
            .push((Arc::downgrade(&job.channel.grant), dir.clone()));
    }
}

pub(crate) struct Job {
    pub(crate) offer: Offer,
    pub(crate) abort: Arc<AtomicBool>,
    channel: NegotiatedLane,
    directory: Option<PathBuf>,
    session: TransferSession,
    paths: Vec<PathBuf>,
}
impl Job {
    pub(crate) fn incoming(lane: NegotiatedLane, control: &[u8], dir: PathBuf) -> Result<Self> {
        ensure!(Instant::now() < lane.grant.expires, "expired");
        let mut session = TransferSession::new_receiver();
        session.handle_offer(control, &dir)?;
        Ok(Self::create(lane, session, Some(dir), vec![]))
    }
    pub(crate) fn outgoing(mut lane: NegotiatedLane, paths: Vec<PathBuf>) -> Result<Self> {
        ensure!(
            !paths.is_empty() && paths.len() <= 1024 && Instant::now() < lane.grant.expires,
            "invalid send"
        );
        let mut files = vec![];
        let mut total = 0u64;
        for (i, path) in paths.iter().enumerate() {
            let meta = std::fs::symlink_metadata(path)?;
            ensure!(meta.is_file(), "not a regular file");
            let file = lane.adapter.metadata(i, path)?;
            ensure!(
                file.size == meta.len()
                    && path.file_name().and_then(|v| v.to_str()) == Some(&file.name),
                "file changed"
            );
            hc_core::sanitize_file_name(&file.name)?;
            total = total.checked_add(file.size).context("overflow")?;
            files.push(file);
        }
        let session = TransferSession::new_sender(
            new_id().parse::<u128>()? as u64 & i64::MAX as u64,
            new_id(),
            files,
        );
        Ok(Self::create(lane, session, None, paths))
    }
    fn create(
        lane: NegotiatedLane,
        session: TransferSession,
        directory: Option<PathBuf>,
        paths: Vec<PathBuf>,
    ) -> Self {
        let offer = Offer {
            id: new_id(),
            peer: lane.label.clone(),
            device: lane.key.clone(),
            file_kind: session
                .files
                .first()
                .map(|f| FileKind::of(&f.name))
                .unwrap_or_default(),
            count: session.files.len(),
            bytes: session.files.iter().map(|f| f.size).sum(),
            incoming: directory.is_some(),
        };
        Self {
            offer,
            session,
            paths,
            directory,
            abort: Default::default(),
            channel: lane,
        }
    }
    pub(crate) fn run(mut self, accept: bool, events: &mpsc::Sender<AppEvent>) -> AppEvent {
        let outcome = self.exchange(accept, events);
        let status = match outcome {
            Ok(true) => "已完成",
            Ok(false) => "已拒绝",
            Err(_) => {
                if let Some(cancel) = self.session.build_cancel(1) {
                    let _ = self.channel.adapter.send_control(&cancel);
                }
                if self.abort.load(Ordering::Acquire) {
                    "已取消"
                } else {
                    "传输失败"
                }
            }
        };
        let received = if status == "已完成" && self.offer.incoming {
            ReceivedFiles::from_paths(self.session.incoming.iter().map(|slot| &slot.final_path))
        } else {
            None
        };
        AppEvent::Finished(self.offer, status, received)
    }
    fn exchange(&mut self, accept: bool, events: &mpsc::Sender<AppEvent>) -> Result<bool> {
        let abort = &self.abort;
        let deadline = self.channel.grant.expires;
        let cancelled = || abort.load(Ordering::Acquire) || Instant::now() >= deadline;
        ensure!(!cancelled(), "expired");
        let lane = &mut self.channel.adapter;
        let s = &mut self.session;
        if self.offer.incoming {
            let response = s.respond_consent(accept)?;
            lane.send_control(&response)?;
            if !accept {
                return Ok(false);
            }
        } else {
            let request = s.build_offer(&crate::computer_name())?;
            lane.send_control(&request)?;
            if !s.handle_offer_response(&lane.receive_control()?)? {
                return Ok(false);
            }
        }
        let start = Instant::now();
        let mut last = start;
        let mut base = 0u64;
        for i in 0..s.files.len() {
            ensure!(!cancelled(), "interrupted");
            let size = s.files[i].size;
            let mut report = |n: u64| {
                if last.elapsed().as_millis() >= 150 || base + n == self.offer.bytes {
                    last = Instant::now();
                    let _ = events.try_send(AppEvent::Progress(Progress {
                        id: self.offer.id.clone(),
                        done: base + n,
                        bytes: self.offer.bytes,
                        bytes_per_second: ((base + n) as f64
                            / start.elapsed().as_secs_f64().max(0.001))
                            as u64,
                    }));
                }
            };
            if self.offer.incoming {
                let stream = lane.open_stream(i, size)?;
                let reader = Cancellable {
                    inner: stream,
                    check: &cancelled,
                };
                s.receive_file_streaming(i, reader, |p| report(p.bytes_done))?;
            } else {
                let mut reader = std::fs::File::open(&self.paths[i])?;
                let mut buf = [0u8; STREAM_CHUNK_BYTES];
                let mut done = 0;
                loop {
                    ensure!(!cancelled(), "interrupted");
                    let count = reader.read(&mut buf)?;
                    if count == 0 {
                        break;
                    }
                    done += count as u64;
                    ensure!(done <= size, "source grew");
                    lane.send_chunk(i, &buf[..count])?;
                    report(done)
                }
                ensure!(done == size, "source truncated");
            }
            base += size;
        }
        ensure!(!cancelled(), "interrupted");
        if self.offer.incoming {
            let ack = s
                .handle_complete(&lane.receive_control()?)?
                .context("no acknowledgement")?;
            lane.send_control(&ack)?;
        } else {
            lane.send_control(&s.build_complete()?)?;
            s.handle_complete_response(&lane.receive_control()?)?;
        }
        Ok(true)
    }
}
struct Cancellable<'a> {
    inner: Box<dyn Read + 'a>,
    check: &'a dyn Fn() -> bool,
}
impl Read for Cancellable<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if (self.check)() {
            return Err(std::io::Error::other("cancelled"));
        }
        self.inner.read(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppCommand, Backend};
    use hc_transport::{TransportError, UdpKcpSession, udp_session::DatagramProtection};
    use std::time::Duration;
    use tokio::runtime::Handle;

    #[test]
    fn notification_uses_final_path_and_classifies_the_whole_batch() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let paths = [
            root.join("photo (1).png"),
            root.join("IMG.JPG"),
            root.join("notes.txt"),
        ];
        assert!(ReceivedFiles::from_paths(paths[..0].iter()).is_none());
        let photos = ReceivedFiles::from_paths(paths[..2].iter()).unwrap();
        assert_eq!(photos.directory, root);
        assert_eq!(photos.first, paths[0]);
        assert_eq!(photos.kind, FileKind::Picture);
        assert_eq!(
            ReceivedFiles::from_paths(paths.iter()).unwrap().kind,
            FileKind::File
        );
    }

    // Strictly test-only plain KCP with a single deliberately lost packet.
    // These adapters are never compiled into the desktop app.
    struct Local(AtomicBool);
    impl DatagramProtection for Local {
        fn protect(&self, b: &[u8]) -> Result<Vec<u8>, TransportError> {
            Ok(b.to_owned())
        }
        fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>, TransportError> {
            if b.len() > 1000 && self.0.swap(false, Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            Ok(b.to_owned())
        }
    }
    #[derive(Clone)]
    struct Wire(Handle, Arc<UdpKcpSession>);
    struct Stream<'a> {
        wire: &'a mut Wire,
        remaining: u64,
    }
    impl Read for Stream<'_> {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let msg = self.wire.receive_control().map_err(std::io::Error::other)?;
            if msg.len() > b.len() || msg.len() as u64 > self.remaining {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            b[..msg.len()].copy_from_slice(&msg);
            self.remaining -= msg.len() as u64;
            Ok(msg.len())
        }
    }
    impl FileLane for Wire {
        fn metadata(&mut self, i: usize, path: &Path) -> Result<FileInfo> {
            Ok(FileInfo {
                name: path.file_name().unwrap().to_str().unwrap().into(),
                id: (i + 1).to_string(),
                size: path.metadata()?.len(),
                hash: hc_transfer::sha256_file_hex(path)?.into_bytes(),
                mime_type: "application/octet-stream".into(),
                field_6: None,
                field_7: None,
                unknown_fields: vec![],
            })
        }
        fn send_control(&mut self, b: &[u8]) -> Result<()> {
            self.1.try_enqueue_payload(b.to_vec())?;
            ensure!(self.0.block_on(self.1.flush_one())?, "send");
            Ok(())
        }
        fn receive_control(&mut self) -> Result<Vec<u8>> {
            Ok(self
                .0
                .block_on(self.1.recv_payload(Duration::from_secs(10)))?)
        }
        fn send_chunk(&mut self, _: usize, b: &[u8]) -> Result<()> {
            self.send_control(b)
        }
        fn open_stream(&mut self, _: usize, size: u64) -> Result<Box<dyn Read + '_>> {
            Ok(Box::new(Stream {
                wire: self,
                remaining: size,
            }))
        }
    }
    fn next(app: &mut Backend) -> AppEvent {
        loop {
            let evt = app.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(30), app.events.recv())
                    .await
                    .unwrap()
                    .unwrap()
            });
            if !matches!(evt, AppEvent::Progress(_)) {
                return evt;
            }
        }
    }
    fn lane(wire: &Wire) -> NegotiatedLane {
        NegotiatedLane {
            key: "loopback".into(),
            label: "LOCAL_TEST_ONLY".into(),
            grant: Arc::new(hc_identity::PeerGrant {
                device_key: "loopback".into(),
                expires: Instant::now() + Duration::from_secs(60),
            }),
            adapter: Box::new(wire.clone()),
        }
    }
    #[test]
    fn two_backends_udp_kcp_drop_retransmit_consent_and_receipt() {
        let root = tempfile::tempdir().unwrap();
        let (mut sender, _) = Backend::start(&root.path().join("one"), false).unwrap();
        let (mut receiver, _) = Backend::start(&root.path().join("two"), false).unwrap();
        let dir = root.path().join("received");
        std::fs::create_dir(&dir).unwrap();
        let (mut a, mut b) = sender.runtime.block_on(async {
            let local = "127.0.0.1:0".parse().unwrap();
            let addr = std::net::UdpSocket::bind(local)
                .unwrap()
                .local_addr()
                .unwrap();
            let mut one = UdpKcpSession::bind(local, addr, 8).await.unwrap();
            let mut two = UdpKcpSession::bind(addr, one.local_addr().unwrap(), 8)
                .await
                .unwrap();
            let identity = hc_identity::LocalTestOnlyIdentity::new(b"test-only".to_vec());
            for socket in [&mut one, &mut two] {
                socket
                    .establish(
                        &identity,
                        b"test-only",
                        Arc::new(Local(AtomicBool::new(true))),
                    )
                    .unwrap();
            }
            let handle = Handle::current();
            (
                Wire(handle.clone(), Arc::new(one)),
                Wire(handle, Arc::new(two)),
            )
        });
        let path = root.path().join("旅行🦀.bin");
        let data = vec![0xa7; STREAM_CHUNK_BYTES * 3 + 42];
        std::fs::write(&path, &data).unwrap();
        let grant = lane(&b).grant;
        let alt = dir.join("other");
        std::fs::create_dir(&alt).unwrap();
        // Same label and key with a new grant, a changed directory, or a
        // logout must never inherit a previous decision.
        for (i, accept, automatic) in [
            (0, false, false),
            (1, true, false),
            (2, true, true),
            (3, false, false),
            (4, false, false),
            (5, false, false),
            (6, true, false),
        ] {
            if i == 5 {
                assert!(receiver.send(AppCommand::CancelLogin));
                assert!(matches!(next(&mut receiver), AppEvent::Login(_)));
            }
            assert!(sender.send(AppCommand::RegisterOutgoing(lane(&a))));
            assert!(sender.send(AppCommand::SendFiles("loopback".into(), vec![path.clone()])));
            assert!(matches!(next(&mut sender), AppEvent::Started(_)));
            let msg = b.receive_control().unwrap();
            let mut inbound = lane(&b);
            if i != 3 && i != 6 {
                inbound.grant = grant.clone();
            }
            let destination = if i == 4 { alt.clone() } else { dir.clone() };
            assert!(receiver.send(AppCommand::Incoming(inbound, msg, destination)));
            if !automatic {
                let AppEvent::Offer(offer) = next(&mut receiver) else {
                    panic!("missing consent at {i}")
                };
                assert!(receiver.send(if accept {
                    AppCommand::AcceptTransfer(offer.id)
                } else {
                    AppCommand::RejectTransfer(offer.id)
                }));
            }
            assert!(matches!(next(&mut receiver), AppEvent::Started(_)));
            for backend in [&mut receiver, &mut sender] {
                let result = next(backend);
                if let AppEvent::Finished(offer, _, receipt) = &result {
                    assert_eq!(receipt.is_some(), accept && offer.incoming);
                    if let Some(files) = receipt {
                        assert_eq!(std::fs::read(&files.first).unwrap(), data);
                        assert_eq!(files.first.parent(), Some(files.directory.as_path()));
                    }
                }
                assert!(
                    matches!(result,AppEvent::Finished(_,status,_) if status==if accept{"已完成"}else{"已拒绝"}),
                    "{result:?}"
                );
            }
            if i == 0 {
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            }
            if i == 5 {
                std::mem::swap(&mut a, &mut b);
                std::mem::swap(&mut sender, &mut receiver);
            }
        }
        assert!(std::fs::read_dir(&alt).unwrap().next().is_none());
        assert_eq!(std::fs::read(dir.join("旅行🦀 (2).bin")).unwrap(), data);
        assert_eq!(std::fs::read(dir.join("旅行🦀.bin")).unwrap(), data);
        assert_eq!(std::fs::read(dir.join("旅行🦀 (1).bin")).unwrap(), data);
    }
}
