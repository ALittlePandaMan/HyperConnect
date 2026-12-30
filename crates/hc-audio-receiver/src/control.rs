//! Bounded control records, with an explicit trust boundary. Authentication
//! and protected record handling must be supplied together by the host.
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4},
};

const MAX_MESSAGE: usize = 64 * 1024;
fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

#[derive(PartialEq, Eq)]
pub struct Frame {
    pub code: u16,
    pub sequence: u16,
    pub payload: Vec<u8>,
}

impl Frame {
    /// Blocking reads run only on a timeout-bound connection worker. A short
    /// read, timeout or malformed length is terminal for that stream.
    pub fn read_from(mut stream: impl Read) -> io::Result<Self> {
        let mut header = [0; 9];
        stream.read_exact(&mut header)?;
        if header[0] != b'$' {
            return Err(bad());
        }
        let len = u32::from_be_bytes(header[5..].try_into().unwrap()) as usize;
        if len > MAX_MESSAGE {
            return Err(bad());
        }
        let mut payload = vec![0; len];
        stream.read_exact(&mut payload)?;
        Ok(Self {
            code: u16::from_be_bytes([header[1], header[2]]),
            sequence: u16::from_be_bytes([header[3], header[4]]),
            payload,
        })
    }
    pub fn write_to(&self, mut stream: impl Write) -> io::Result<()> {
        if self.payload.len() > MAX_MESSAGE {
            return Err(bad());
        }
        let mut packet = Vec::with_capacity(9 + self.payload.len());
        packet.push(b'$');
        packet.extend(self.code.to_be_bytes());
        packet.extend(self.sequence.to_be_bytes());
        packet.extend((self.payload.len() as u32).to_be_bytes());
        packet.extend(&self.payload);
        stream.write_all(&packet)
    }
}

/// An implementation must mutually authenticate this connection and bind it to
/// the account-approved device. No passthrough implementation is shipped.
pub trait Protection {
    /// Return true only when the remote proof is verified. Emit handshake
    /// responses on the supplied writer, not through the application handler.
    fn negotiate(
        &mut self,
        phone: Ipv4Addr,
        record: Frame,
        out: &mut dyn Write,
    ) -> io::Result<bool>;
    fn open(&mut self, wire: Frame) -> io::Result<Frame>;
    fn seal(&mut self, plain: Frame) -> io::Result<Frame>;
}

pub trait Target {
    fn device_info(&mut self) -> io::Result<Vec<u8>>;
    fn begin(&mut self, destination: SocketAddrV4) -> io::Result<()>;
    fn level(&mut self) -> io::Result<u8>;
    /// Must report the level actually accepted by the application mixer.
    fn set_level(&mut self, value: u8) -> io::Result<u8>;
    fn stop(&mut self) -> io::Result<()>;
}

#[derive(PartialEq, Eq)]
enum Stage {
    Negotiating,
    Ready,
    Streaming,
    Closed,
}

pub struct Session<P> {
    phone: Ipv4Addr,
    protection: P,
    stage: Stage,
    signalled: bool,
    event: u16,
    handshake_records: u8,
    version_seen: bool,
    companion_playing: bool,
}
impl<P: Protection> Session<P> {
    pub fn new(phone: Ipv4Addr, protection: P) -> Self {
        Self {
            phone,
            protection,
            stage: Stage::Negotiating,
            event: 0,
            signalled: false,
            handshake_records: 0,
            version_seen: false,
            companion_playing: false,
        }
    }
    pub fn authenticated(&self) -> bool {
        matches!(self.stage, Stage::Ready | Stage::Streaming)
    }
    pub fn is_streaming(&self) -> bool {
        self.stage == Stage::Streaming
    }
    pub fn closed(&self) -> bool {
        self.stage == Stage::Closed
    }
    pub fn handle(
        &mut self,
        wire: Frame,
        target: &mut impl Target,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let result = self.step(wire, target, out);
        if result.is_err() {
            if self.is_streaming() {
                let _ = target.stop();
            }
            self.stage = Stage::Closed;
        }
        result
    }

    fn notify(&mut self, key: &str, kind: u8, data: &[u8], out: &mut impl Write) -> io::Result<()> {
        let mut payload = Vec::with_capacity(key.len() + data.len() + 2);
        payload.push(key.len() as u8);
        payload.extend(key.bytes());
        payload.push(kind);
        payload.extend(data);
        self.event = self.event.wrapping_add(1);
        self.protection
            .seal(Frame {
                code: 34,
                sequence: self.event,
                payload,
            })?
            .write_to(out)
    }

    #[cfg(windows)]
    pub(crate) fn project(
        &mut self,
        action: crate::projection::Action,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if !self.authenticated() {
            return Err(denied());
        }
        match action {
            crate::projection::Action::Start => self.notify("mirror-open", 12, &[0, 1, b'0'], out),
            crate::projection::Action::Stop => self.notify("key-stop-one", 0, &[1], out),
        }
    }

    #[cfg(windows)]
    pub(crate) fn companion(&mut self, playing: bool, out: &mut impl Write) -> io::Result<()> {
        if self.stage == Stage::Ready && playing != self.companion_playing {
            self.notify("state", 3, &[if playing { 2 } else { 3 }], out)?;
            self.companion_playing = playing;
        }
        Ok(())
    }

    /// The audio worker calls this only after negotiated media has actually
    /// reached the output. Connecting TCP alone is not playback.
    pub fn rendered(&mut self, out: &mut impl Write) -> io::Result<()> {
        if !self.is_streaming() {
            return Err(denied());
        }
        if !self.signalled {
            self.notify("first-audiopcm", 3, &[1], out)?;
            self.notify("state", 3, &[2], out)?;
            self.signalled = true;
        }
        Ok(())
    }
    pub fn disconnect(&mut self, target: &mut impl Target) -> io::Result<()> {
        let running = self.is_streaming();
        self.stage = Stage::Closed;
        if running {
            target.stop()?
        }
        Ok(())
    }

    fn step(
        &mut self,
        wire: Frame,
        target: &mut impl Target,
        out: &mut impl Write,
    ) -> io::Result<()> {
        match self.stage {
            Stage::Closed => return Err(denied()),
            Stage::Negotiating => {
                self.handshake_records += 1;
                if self.handshake_records > 8 {
                    return Err(denied());
                }
                if wire.code == 0x36 {
                    if self.version_seen
                        || self.handshake_records > 2
                        || wire.payload.is_empty()
                        || wire.payload.len() > 48
                        || !wire
                            .payload
                            .iter()
                            .all(|b| b.is_ascii_digit() || *b == b'.' || *b == 0)
                    {
                        return Err(bad());
                    }
                    self.version_seen = true;
                    // Version exchange carries no authorization.
                    return Frame {
                        code: 0x37,
                        sequence: wire.sequence,
                        payload: b"2.1.5071614\0".to_vec(),
                    }
                    .write_to(out);
                }
                if self.protection.negotiate(self.phone, wire, out)? {
                    self.stage = Stage::Ready;
                    self.event = 8; // The channel has already sent initial notifications 5..=8.
                }
                return Ok(());
            }
            _ => {}
        }
        let msg = self.protection.open(wire)?;
        let body = msg.payload.as_slice();
        let mut notify = None;
        let reply = match msg.code {
            0x1e if body.is_empty() => target.device_info()?,
            // The Xiaomi 14 sends position and media state updates even
            // during ordinary live audio. They need empty acknowledgments.
            0x04 | 0x06 | 0x12 | 0x40 | 0x56 | 0x58 | 0x5e | 0x416 => vec![],
            0x10 if body.is_empty() => vec![0; 5],
            0x34 if body.is_empty() => vec![0, 0, 0, 0, 2],
            0x1c if body.is_empty() => vec![
                0,
                0,
                0,
                0,
                if self.signalled || self.companion_playing {
                    2
                } else {
                    3
                },
            ],
            0x00 if !self.is_streaming() => {
                let address = parse_wfd(body, self.phone)?;
                target.begin(address)?;
                self.stage = Stage::Streaming;
                vec![0; 5]
            }
            0x0c if body.len() == 4 => {
                let desired = u32::from_be_bytes(body.try_into().unwrap());
                if desired > 100 {
                    return Err(bad());
                }
                let actual = target.set_level(desired as u8)?;
                if actual > 100 {
                    return Err(bad());
                }
                notify = Some(actual);
                vec![]
            }
            0x0e if body.is_empty() => {
                let value = target.level()?;
                if value > 100 {
                    return Err(bad());
                }
                let mut data = vec![0];
                data.extend(u32::from(value).to_be_bytes());
                data
            }
            0x1a if body.is_empty() => vec![],
            0x14 if body.is_empty() => {
                // HyperOS installs the reverse control callback on a media
                // metadata notification. An empty ACK alone is insufficient.
                self.event = self.event.wrapping_add(1);
                return self
                    .protection
                    .seal(Frame {
                        code: 34,
                        sequence: self.event,
                        payload: mi_channel::handshake::EMPTY_MEDIA_INFO_EX.to_vec(),
                    })?
                    .write_to(out);
            }
            0x02 => return self.disconnect(target),
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        self.protection
            .seal(Frame {
                code: msg.code + 1,
                sequence: msg.sequence,
                payload: reply,
            })?
            .write_to(&mut *out)?;
        if let Some(value) = notify {
            self.notify("volume", 7, &u32::from(value).to_be_bytes(), out)?;
        }
        Ok(())
    }
}

/// Only connect back to this session's phone. No DNS, URL credentials, path
/// interpretation or cross-host redirects.
fn parse_wfd(bytes: &[u8], phone: Ipv4Addr) -> io::Result<SocketAddrV4> {
    let value =
        std::str::from_utf8(bytes.strip_suffix(&[0]).unwrap_or(bytes)).map_err(|_| bad())?;
    let address: SocketAddrV4 = value
        .strip_prefix("wfd://")
        .and_then(|v| {
            v.strip_suffix("?mirrorMode=1")
                .or_else(|| v.strip_suffix("?mirrorMode=2"))
        })
        .ok_or_else(bad)?
        .parse()
        .map_err(|_| bad())?;
    if address.ip() != &phone || address.port() < 1024 {
        return Err(denied());
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    struct Lab;
    impl Protection for Lab {
        fn negotiate(&mut self, _: Ipv4Addr, f: Frame, _: &mut dyn Write) -> io::Result<bool> {
            if f.code != 0xfeef {
                return Err(denied());
            }
            Ok(f.payload == b"test-only")
        }
        fn open(&mut self, f: Frame) -> io::Result<Frame> {
            Ok(f)
        }
        fn seal(&mut self, f: Frame) -> io::Result<Frame> {
            Ok(f)
        }
    }
    #[derive(Default)]
    struct Sink {
        connected: bool,
        volume: u8,
    }
    impl Target for Sink {
        fn device_info(&mut self) -> io::Result<Vec<u8>> {
            Ok(vec![])
        }
        fn begin(&mut self, _: SocketAddrV4) -> io::Result<()> {
            self.connected = true;
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            self.connected = false;
            Ok(())
        }
        fn level(&mut self) -> io::Result<u8> {
            Ok(self.volume)
        }
        fn set_level(&mut self, v: u8) -> io::Result<u8> {
            self.volume = v;
            self.level()
        }
    }
    fn f(code: u16, p: &[u8]) -> Frame {
        Frame {
            code,
            sequence: 45,
            payload: p.to_vec(),
        }
    }
    const LOCAL: &[u8] = b"wfd://127.0.0.1:7236?mirrorMode=2\0";
    #[cfg(windows)]
    #[test]
    fn silent_projection_requests_and_releases_only_its_own_stream() {
        use crate::projection::{Action, Routing};
        use std::time::Instant;

        let now = Instant::now();
        let mut route = Routing::default();
        let mut panel = Session::new(Ipv4Addr::LOCALHOST, Lab);
        let mut sink = Sink::default();
        let mut output = Vec::new();
        assert!(panel.project(Action::Start, &mut output).is_err());
        assert_eq!(route.request(), None);
        panel
            .handle(f(0xfeef, b"test-only"), &mut sink, &mut output)
            .unwrap();
        panel.handle(f(20, &[]), &mut sink, &mut output).unwrap();
        route.register(1);
        assert_eq!(route.request(), Some(true));
        assert_eq!(route.next(2, now), None);
        panel
            .project(route.next(1, now).unwrap(), &mut output)
            .unwrap();
        assert!(route.opened(2, now));
        route.submitted(2);
        for _ in 0..2 {
            panel.companion(route.playing(), &mut output).unwrap();
        }
        assert!(route.release(now));
        panel
            .project(route.next(1, now).unwrap(), &mut output)
            .unwrap();
        assert!(route.disconnected(2));
        panel.companion(route.playing(), &mut output).unwrap();

        // A later manual OPEN must survive an entire projection cycle.
        assert!(route.opened(3, now));
        assert_eq!(route.request(), Some(false));
        assert!(!route.release(now));
        assert_eq!(route.next(1, now), None);
        let mut input = &output[..];
        for expected in [
            &mi_channel::handshake::EMPTY_MEDIA_INFO_EX[..],
            b"\x0bmirror-open\x0c\x00\x010",
            b"\x05state\x03\x02",
            b"\x0ckey-stop-one\x00\x01",
            b"\x05state\x03\x03",
        ] {
            let frame = Frame::read_from(&mut input).unwrap();
            assert_eq!(frame.code, 34);
            assert_eq!(frame.payload, expected);
        }
        assert!(input.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn phone_version_and_first_reply_can_arrive_in_either_order() {
        use crate::channel::Channel;
        for version_first in [false, true] {
            let mut channel = Channel::new(
                "127.0.0.1:8899".parse().unwrap(),
                "127.0.0.1:50001".parse().unwrap(),
            )
            .unwrap();
            let mut hello = vec![];
            channel.start(&mut hello).unwrap();
            assert!(channel.start(&mut hello).is_err());
            let question = Frame::read_from(&hello[..]).unwrap();
            assert_eq!(question.code, 0x28);
            let response = Frame {
                code: 0x29,
                sequence: question.sequence,
                payload: mi_channel::handshake::legacy_challenge_response(&question.payload),
            };
            let version = f(0x36, b"2.1.5071614\0");
            let frames = if version_first {
                [version, response]
            } else {
                [response, version]
            };
            let mut session = Session::new(Ipv4Addr::LOCALHOST, channel);
            let mut sink = Sink::default();
            let mut output = vec![];
            for frame in frames {
                session.handle(frame, &mut sink, &mut output).unwrap();
                assert!(!session.authenticated());
            }
            let mut bytes = &output[..];
            let order = if version_first {
                [0x37, 34, 34, 34]
            } else {
                [34, 34, 34, 0x37]
            };
            for code in order {
                let ack = Frame::read_from(&mut bytes).unwrap();
                assert_eq!(ack.code, code);
                if code == 0x37 {
                    assert_eq!(ack.sequence, 45);
                }
            }
            assert!(bytes.is_empty());
            assert!(session.handle(f(0, LOCAL), &mut sink, &mut vec![]).is_err());
            assert!(session.closed() && !sink.connected);
        }
    }

    #[test]
    fn version_alone_never_authorizes_or_restarts_negotiation() {
        for code in [0x36, 0x00, 0x0c] {
            let mut session = Session::new(Ipv4Addr::LOCALHOST, Lab);
            let mut sink = Sink::default();
            session
                .handle(f(0x36, b"2.1\0"), &mut sink, &mut vec![])
                .unwrap();
            assert!(!session.authenticated());
            assert!(
                session
                    .handle(f(code, b"2.1\0"), &mut sink, &mut vec![])
                    .is_err()
            );
            assert!(session.closed() && !sink.connected && sink.volume == 0);
        }
    }

    #[test]
    fn missing_proof_and_invalid_destinations_do_not_play() {
        let mut sink = Sink::default();
        let mut session = Session::new(Ipv4Addr::LOCALHOST, Lab);
        session
            .handle(f(0xfeef, b""), &mut sink, &mut vec![])
            .unwrap();
        assert!(session.handle(f(0, LOCAL), &mut sink, &mut vec![]).is_err());
        assert!(session.closed() && !sink.connected);
        for url in [
            "wfd://127.0.0.2:7236?mirrorMode=2",
            "wfd://localhost:7236?mirrorMode=2",
            "wfd://127.0.0.1:22?mirrorMode=2",
            "wfd://127.0.0.1:7236?mirrorMode=3",
            "wfd://127.0.0.1:7236?mirrorMode=1&port=80",
            "wfd://127.0.0.2:7236?mirrorMode=1",
            "wfd://127.0.0.1:22?mirrorMode=1",
        ] {
            assert!(parse_wfd(url.as_bytes(), Ipv4Addr::LOCALHOST).is_err());
        }
    }
    #[test]
    fn open_accepts_both_phone_modes_with_optional_terminator() {
        for mode in [1, 2] {
            for end in ["", "\0"] {
                let mut sink = Sink::default();
                let mut session = Session::new(Ipv4Addr::LOCALHOST, Lab);
                let mut output = vec![];
                session
                    .handle(f(0xfeef, b"test-only"), &mut sink, &mut output)
                    .unwrap();
                let uri = format!("wfd://127.0.0.1:7236?mirrorMode={mode}{end}");
                session
                    .handle(f(0, uri.as_bytes()), &mut sink, &mut output)
                    .unwrap();
                let ack = Frame::read_from(&output[..]).unwrap();
                assert_eq!((ack.code, ack.sequence, ack.payload), (1, 45, vec![0; 5]));
                assert!(sink.connected && session.is_streaming());
            }
        }
    }
    #[test]
    fn request_ids_and_mixer_feedback_are_distinct() {
        let mut sink = Sink::default();
        let mut session = Session::new(Ipv4Addr::LOCALHOST, Lab);
        let mut output = vec![];
        session
            .handle(f(0xfeef, b"test-only"), &mut sink, &mut output)
            .unwrap();
        session.handle(f(0, LOCAL), &mut sink, &mut output).unwrap();
        assert!(sink.connected);
        session
            .handle(f(12, &42u32.to_be_bytes()), &mut sink, &mut output)
            .unwrap();
        session.handle(f(14, &[]), &mut sink, &mut output).unwrap();
        session.handle(f(26, &[]), &mut sink, &mut output).unwrap();
        assert!(session.is_streaming() && sink.connected);
        session.rendered(&mut output).unwrap();
        session.rendered(&mut output).unwrap();
        session.handle(f(2, &[]), &mut sink, &mut output).unwrap();
        let mut input = Cursor::new(output);
        for (op, id) in [
            (1, 45),
            (13, 45),
            (34, 9),
            (15, 45),
            (27, 45),
            (34, 10),
            (34, 11),
        ] {
            let frame = Frame::read_from(&mut input).unwrap();
            assert_eq!((frame.code, frame.sequence), (op, id));
            if op == 15 {
                assert_eq!(frame.payload, [0, 0, 0, 0, 42])
            }
            if op == 34 && id == 9 {
                assert_eq!(frame.payload, b"\x06volume\x07\0\0\0*")
            }
        }
        assert_eq!(input.position() as usize, input.get_ref().len());
        assert!(session.closed() && !sink.connected);
        assert_eq!(sink.volume, 42);
    }
    #[test]
    fn malformed_length_does_not_allocate() {
        assert!(Frame::read_from(&b"$\x00\x02\x00\x05\xff\xff\xff\xff"[..]).is_err());
        assert!(Frame::read_from(&b"$\x00\x02\x00\x05\0\0\0\x04x"[..]).is_err());
    }
}
