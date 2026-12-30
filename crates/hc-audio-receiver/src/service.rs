//! Windows worker for a *host-authorized* phone. The host cancels the
//! worker on peer/account/adapter changes. No persisted login data is read.
use crate::{
    Endpoint, Receiver,
    channel::Channel,
    control::Frame,
    player::{Player, StreamToken},
    projection::{Action, Routing},
    wfd::Phase,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io::{self, Read},
    net::{SocketAddr, SocketAddrV4, TcpStream},
    os::windows::io::AsRawSocket,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Networking::WinSock::{POLLRDNORM, SOCKET, WSAPOLLFD, WSAPoll};

#[derive(Debug, Copy, Clone)]
pub enum Event {
    Listening,
    AlternatePort,
    Rebind,
    ProjectionSent,
    ProjectionReleased,
    Connected,
    ChallengeSent,
    Version,
    ResponseAccepted,
    Negotiating,
    Verified,
    Command(u16),
    CommandFailed(u16),
    SetupFailed(Phase),
    MediaFailed,
    PortsReady,
    Negotiated(Phase),
    Media,
    Submitted,
    Signal,
    StreamEnded,
    Closed,
    Failure(io::ErrorKind),
}

fn ipv4(address: SocketAddr) -> io::Result<SocketAddrV4> {
    match address {
        SocketAddr::V4(a) => Ok(a),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}
fn phone_socket(ep: &Endpoint, addr: SocketAddrV4) -> io::Result<TcpStream> {
    if addr.ip() != &ep.phone || addr.port() < 1024 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    sock.bind(&SocketAddrV4::new(ep.local, 0).into())?;
    sock.connect_timeout(&addr.into(), Duration::from_secs(3))?;
    sock.set_nonblocking(false)?;
    let s: TcpStream = sock.into();
    s.set_nodelay(true)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    Ok(s)
}
struct Links {
    rtsp: TcpStream,
    _image: TcpStream,
    audio: TcpStream,
    token: StreamToken,
    last: Instant,
}
impl Links {
    fn connect(
        ep: &Endpoint,
        token: StreamToken,
        player: &mut Player<Channel>,
        stop: &AtomicBool,
    ) -> io::Result<Self> {
        let connect = || {
            if stop.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            phone_socket(ep, token.peer())
        };
        let rtsp = connect()?;
        let image = connect()?;
        let audio = connect()?;
        player.set_ports(
            &token,
            image.local_addr()?.port(),
            audio.local_addr()?.port(),
        )?;
        Ok(Self {
            rtsp,
            _image: image,
            audio,
            token,
            last: Instant::now(),
        })
    }
}
fn pollfd(s: &TcpStream) -> WSAPOLLFD {
    WSAPOLLFD {
        fd: SOCKET(s.as_raw_socket() as usize),
        events: POLLRDNORM,
        ..Default::default()
    }
}
fn available(stream: &TcpStream, extra: Option<&Links>) -> io::Result<[bool; 3]> {
    let mut descriptors = [pollfd(stream), WSAPOLLFD::default(), WSAPOLLFD::default()];
    let count = if let Some(links) = extra {
        descriptors[1] = pollfd(&links.rtsp);
        descriptors[2] = pollfd(&links.audio);
        3
    } else {
        1
    };
    // SAFETY: the first count entries reference live streams throughout this call.
    if unsafe { WSAPoll(descriptors.as_mut_ptr(), count, 75) } < 0 {
        return Err(io::Error::other("poll failed"));
    }
    Ok(descriptors.map(|d| d.revents.0 != 0))
}
/// Windows may leave an in-flight blocking recv pending after shutdown on
/// another socket handle. Keep read_exact's partial data between short waits.
struct RecordReader<'a> {
    control: &'a mut TcpStream,
    stop: &'a AtomicBool,
    until: Instant,
}
impl Read for RecordReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if Instant::now() >= self.until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.control.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

fn session(
    ep: &Endpoint,
    mut control: TcpStream,
    signals: &Signals,
    id: u64,
    report: &Reporter,
) -> io::Result<()> {
    let stop = &signals.stop;
    let local = ipv4(control.local_addr()?)?;
    let remote = ipv4(control.peer_addr()?)?;
    if remote.ip() != &ep.phone || local.ip() != &ep.local {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    control.set_read_timeout(Some(Duration::from_millis(150)))?;
    report(Event::Connected);
    let mut channel = Channel::new(local, remote)?;
    channel.start(&mut control)?;
    report(Event::ChallengeSent);
    let mut links: Option<Links> = None;
    let mut player = Player::new(ep, channel)?;
    let mut buffer = [0; 8192];
    let mut deadline = Instant::now() + Duration::from_secs(8);
    let mut media = false;
    let mut submitted = false;
    let mut signal = false;
    while !player.closed() && !stop.load(Ordering::Acquire) {
        if Instant::now() > deadline
            || links
                .as_ref()
                .is_some_and(|l| l.last.elapsed() > Duration::from_secs(35))
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let [cmd, setup, packet] = available(&control, links.as_ref())?;
        if stop.load(Ordering::Acquire) {
            break;
        }
        if cmd {
            let frame = Frame::read_from(RecordReader {
                control: &mut control,
                stop,
                until: deadline.min(Instant::now() + Duration::from_secs(5)),
            })?;
            if stop.load(Ordering::Acquire) {
                break;
            }
            let code = frame.code;
            if code == 0x36 {
                report(Event::Version)
            }
            if code == 0x1400 {
                report(Event::Negotiating)
            }
            let trusted = player.authenticated();
            let open = player.command(frame, &mut control).inspect_err(|_| {
                if trusted {
                    report(Event::CommandFailed(code));
                }
            })?;
            if !trusted && code == 0x29 {
                report(Event::ResponseAccepted);
            }
            if player.closed() {
                break;
            }
            if player.authenticated() {
                if !trusted {
                    report(Event::Verified)
                } else if matches!(code, 0 | 12 | 14 | 20 | 30 | 52) {
                    if code == 20 {
                        signals.routing().register(id);
                    }
                    report(Event::Command(code))
                }
                deadline = Instant::now() + Duration::from_secs(60);
            }
            if let Some(token) = open {
                if !signals.routing().opened(id, Instant::now()) {
                    return Err(io::ErrorKind::ResourceBusy.into());
                }
                links = Some(Links::connect(ep, token, &mut player, stop)?);
                report(Event::PortsReady)
            }
        }
        if player.authenticated() {
            let (action, playing) = {
                let mut routing = signals.routing();
                (routing.next(id, Instant::now()), routing.playing())
            };
            if let Some(action) = action {
                player.project(action, &mut control)?;
                report(match action {
                    Action::Start => Event::ProjectionSent,
                    Action::Stop => Event::ProjectionReleased,
                });
            }
            if links.is_none() {
                player.companion(playing, &mut control)?;
            }
        }
        if let Some(link) = links.as_mut() {
            if setup {
                let len = link.rtsp.read(&mut buffer)?;
                if len == 0 {
                    break;
                }
                let phase = player.phase();
                player
                    .rtsp(&link.token, &buffer[..len], &mut link.rtsp, &mut control)
                    .inspect_err(|_| {
                        if let Some(stage) = phase {
                            report(Event::SetupFailed(stage))
                        }
                    })?;
                if player.closed() {
                    break;
                }
                if let Some(next) = player.phase()
                    && phase != Some(next)
                {
                    report(Event::Negotiated(next))
                }
            }
            if packet {
                let len = link.audio.read(&mut buffer)?;
                if len == 0 {
                    break;
                }
                link.last = Instant::now();
                if !media {
                    report(Event::Media);
                    media = true
                }
                player.media(&link.token, &buffer[..len], &mut control)?;
            }
            if let Some(stats) = player.activity() {
                if stats.rendered_samples != 0 && !submitted {
                    signals.routing().submitted(id);
                    report(Event::Submitted);
                    submitted = true
                }
                if stats.peak > 32 && stats.rendered_samples != 0 && !signal {
                    report(Event::Signal);
                    signal = true
                }
            }
        }
    }
    player.close()
}

type Reporter = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
struct Signals {
    stop: AtomicBool,
    refresh: AtomicBool,
    routing: Mutex<Routing>,
}
impl Signals {
    fn routing(&self) -> std::sync::MutexGuard<'_, Routing> {
        self.routing.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One account-scoped service, owned by the desktop's LAN session.
/// Shut down on a blocking worker before starting a replacement.
#[must_use = "dropping the service stops discovery and joins playback"]
pub struct Service {
    signals: Arc<Signals>,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}

impl Service {
    /// Repeat the announcement for this phone without creating a new identity.
    pub fn refresh_discovery(&self) {
        self.signals.refresh.store(true, Ordering::Release);
    }

    /// None until the phone installs its callback. False preserves manual playback.
    pub fn request_projection(&self) -> Option<bool> {
        self.signals.routing().request()
    }
    pub fn release_projection(&self) -> bool {
        self.signals.routing().release(Instant::now())
    }
    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }

    pub fn shutdown(mut self) -> io::Result<()> {
        self.join()
    }

    fn join(&mut self) -> io::Result<()> {
        self.signals.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(worker) => worker
                .join()
                .map_err(|_| io::Error::other("receiver worker failed"))?,
            None => Ok(()),
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

/// Start only after the host has verified the account and LAN route. The
/// callback runs on worker threads. Forward events to a nonblocking queue.
pub fn start(
    endpoint: Endpoint,
    report: impl Fn(Event) + Send + Sync + 'static,
) -> io::Result<Service> {
    endpoint.validate()?;
    if !endpoint.local.is_private() || !endpoint.phone.is_private() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let receiver = match Receiver::bind(endpoint.clone(), 8899, 5353) {
        Ok(r) => r,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ) =>
        {
            Receiver::bind(endpoint, 0, 5353)?
        }
        Err(e) => return Err(e),
    };
    spawn(receiver, Arc::new(report))
}

fn spawn(receiver: Receiver, report: Reporter) -> io::Result<Service> {
    let signals = Arc::new(Signals::default());
    let worker = signals.clone();
    let thread = thread::Builder::new()
        .name("hc-audio-listener".into())
        .spawn(move || serve(receiver, worker, report))?;
    Ok(Service {
        signals,
        thread: Some(thread),
    })
}

fn serve(mut receiver: Receiver, signals: Arc<Signals>, report: Reporter) -> io::Result<()> {
    let mut serial = 0u64;
    let alternate = !receiver.endpoint.local.is_loopback() && receiver.ports()?.1 != 8899;
    if alternate {
        report(Event::AlternatePort);
    }
    let mut probe = Instant::now() + Duration::from_secs(5);
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    report(Event::Listening);
    let result = (|| {
        while !signals.stop.load(Ordering::Acquire) {
            workers.retain(|worker| !worker.is_finished());
            if alternate && workers.is_empty() && Instant::now() >= probe {
                if std::net::TcpListener::bind((receiver.endpoint.local, 8899)).is_ok() {
                    report(Event::Rebind);
                    break;
                }
                probe = Instant::now() + Duration::from_secs(5);
            }
            if signals.refresh.swap(false, Ordering::AcqRel) {
                receiver.next_beacon = Instant::now();
            }
            if let Some(connection) = receiver.poll()?
                && workers.len() < 5
            {
                let ep = receiver.endpoint.clone();
                let cancel = signals.clone();
                serial = serial.wrapping_add(1);
                let id = serial;
                let publish = report.clone();
                let thread = thread::Builder::new()
                    .name("hc-audio".into())
                    .spawn(move || {
                        let result = session(&ep, connection, &cancel, id, &publish);
                        let failure = result.err().filter(|e| {
                            !cancel.stop.load(Ordering::Acquire)
                                && !matches!(
                                    e.kind(),
                                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                                )
                        });
                        if cancel.routing().disconnected(id) {
                            publish(if failure.is_some() {
                                Event::MediaFailed
                            } else {
                                Event::StreamEnded
                            });
                        }
                        if let Some(e) = failure {
                            publish(Event::Failure(e.kind()));
                        }
                        publish(Event::Closed)
                    })?;
                workers.push(thread);
            }
            thread::sleep(Duration::from_millis(12))
        }
        Ok(())
    })();
    signals.stop.store(true, Ordering::Release);
    drop(receiver);
    for worker in workers {
        let _ = worker.join();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::Ipv4Addr, sync::mpsc};
    fn local() -> Endpoint {
        Endpoint {
            local: Ipv4Addr::LOCALHOST,
            phone: Ipv4Addr::LOCALHOST,
            interface_mac: [2, 1, 2, 3, 4, 5],
            instance: "test-windows".into(),
            id_hash: *b"abc",
            computer_name: "Local test".into(),
        }
    }

    #[test]
    fn shutdown_interrupts_an_incomplete_control_record() {
        let server = Receiver::loopback(local()).unwrap();
        let (_, port) = server.ports().unwrap();
        let (tx, rx) = mpsc::channel();
        let service = spawn(
            server,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )
        .unwrap();
        let mut phone = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        phone
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(Frame::read_from(&mut phone).unwrap().code, 0x28);
        phone.write_all(b"$").unwrap();
        service.refresh_discovery();
        thread::sleep(Duration::from_millis(100));
        let before = Instant::now();
        service.shutdown().unwrap();
        assert!(before.elapsed() < Duration::from_secs(2));
        let events = rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(events.last(), Some(Event::Closed)));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::Verified | Event::Failure(_)))
        );
        assert!(!matches!(phone.read(&mut [0]), Ok(1..)));
    }
    #[test]
    fn partial_version_survives_a_short_receive_timeout() {
        let server = Receiver::loopback(local()).unwrap();
        let (_, port) = server.ports().unwrap();
        let service = spawn(server, Arc::new(|_| {})).unwrap();
        let mut phone = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        phone
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(Frame::read_from(&mut phone).unwrap().code, 0x28);
        let mut version = vec![];
        Frame {
            code: 0x36,
            sequence: 99,
            payload: b"2.1.5071614\0".to_vec(),
        }
        .write_to(&mut version)
        .unwrap();
        phone.write_all(&version[..10]).unwrap();
        thread::sleep(Duration::from_millis(360));
        phone.write_all(&version[10..]).unwrap();
        let reply = Frame::read_from(&mut phone).unwrap();
        assert_eq!((reply.code, reply.sequence), (0x37, 99));
        service.shutdown().unwrap();
    }

    #[test]
    fn dropping_service_releases_listener_and_joins_callbacks() {
        let server = Receiver::loopback(local()).unwrap();
        let (_, port) = server.ports().unwrap();
        let (tx, rx) = mpsc::channel();
        let service = spawn(
            server,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )
        .unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Event::Listening)
        ));
        drop(service);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        let _rebound = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    }
}
