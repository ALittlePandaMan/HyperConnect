//! Drives control, WFD and the shared Windows mixer on a single worker.
//! Each worker owns one authenticated phone session. Drop it on disconnect.
use crate::{
    control::{Frame, Protection, Session, Target},
    render::{Activity, Output, Pipeline},
    wfd::{Phase, Wfd},
};
use std::{
    io::{self, Write},
    net::SocketAddrV4,
    sync::Arc,
};

/// A media delivery token belongs to exactly one OPEN. The identity check
/// also rejects old queued data after the same phone reconnects.
#[derive(Clone)]
pub struct StreamToken(Arc<SocketAddrV4>);
impl StreamToken {
    pub fn peer(&self) -> SocketAddrV4 {
        *self.0
    }
}
struct Stream {
    token: StreamToken,
    wfd: Wfd,
    audio: Pipeline,
    pending: Vec<u8>,
}

struct WindowsTarget {
    descriptor: Vec<u8>,
    output: Option<Output>,
    stream: Option<Stream>,
}
impl WindowsTarget {
    fn output(&mut self) -> io::Result<&mut Output> {
        if self.output.is_none() {
            self.output = Some(Output::open().map_err(io::Error::other)?)
        }
        Ok(self.output.as_mut().unwrap())
    }
    fn check(&self, token: &StreamToken) -> io::Result<()> {
        if self
            .stream
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(&s.token.0, &token.0))
        {
            Ok(())
        } else {
            Err(io::ErrorKind::NotConnected.into())
        }
    }
}
impl Target for WindowsTarget {
    fn device_info(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.descriptor.clone())
    }
    fn begin(&mut self, address: SocketAddrV4) -> io::Result<()> {
        self.output()?;
        self.stream = Some(Stream {
            token: StreamToken(Arc::new(address)),
            wfd: Wfd::new(address),
            audio: Pipeline::default(),
            pending: Vec::new(),
        });
        Ok(())
    }
    fn level(&mut self) -> io::Result<u8> {
        self.output()?.volume().map_err(io::Error::other)
    }
    fn set_level(&mut self, value: u8) -> io::Result<u8> {
        self.output()?.set_volume(value).map_err(io::Error::other)
    }
    fn stop(&mut self) -> io::Result<()> {
        self.stream = None;
        self.output = None;
        Ok(())
    }
}

pub struct Player<P> {
    session: Session<P>,
    target: WindowsTarget,
}

impl<P: Protection> Player<P> {
    /// Discovery and control use a single host-provided installation identity.
    pub fn new(endpoint: &crate::Endpoint, protection: P) -> io::Result<Self> {
        let descriptor = endpoint.device_info()?;
        Ok(Self {
            session: Session::new(endpoint.phone, protection),
            target: WindowsTarget {
                descriptor,
                output: None,
                stream: None,
            },
        })
    }

    /// On a new OPEN, return exactly one token for the host's WFD transport.
    pub fn command(
        &mut self,
        frame: Frame,
        control: &mut impl Write,
    ) -> io::Result<Option<StreamToken>> {
        let active = self.session.is_streaming();
        self.session.handle(frame, &mut self.target, control)?;
        if !active && self.session.is_streaming() {
            return Ok(self.target.stream.as_ref().map(|s| s.token.clone()));
        }
        Ok(None)
    }

    pub(crate) fn project(
        &mut self,
        action: crate::projection::Action,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.session.project(action, out)
    }
    pub(crate) fn companion(&mut self, playing: bool, out: &mut impl Write) -> io::Result<()> {
        self.session.companion(playing, out)
    }
    pub fn set_ports(&mut self, token: &StreamToken, image: u16, media: u16) -> io::Result<()> {
        self.target.check(token)?;
        self.target
            .stream
            .as_mut()
            .unwrap()
            .wfd
            .set_ports(image, media)
    }
    pub fn counters(&self) -> Option<crate::media::Counters> {
        self.target.stream.as_ref().map(|s| s.audio.counters())
    }
    pub fn authenticated(&self) -> bool {
        self.session.authenticated()
    }
    pub fn phase(&self) -> Option<Phase> {
        self.target.stream.as_ref().map(|s| s.wfd.phase())
    }
    pub fn closed(&self) -> bool {
        self.session.closed()
    }
    pub fn activity(&self) -> Option<Activity> {
        self.target.stream.as_ref().map(|s| s.audio.activity())
    }

    pub fn rtsp(
        &mut self,
        token: &StreamToken,
        bytes: &[u8],
        rtsp: &mut impl Write,
        control: &mut impl Write,
    ) -> io::Result<()> {
        self.target.check(token)?;
        let stream = self.target.stream.as_mut().unwrap();
        if let Err(e) = stream.wfd.push(bytes, rtsp) {
            self.close()?;
            return Err(e);
        }
        match stream.wfd.phase() {
            Phase::Playing if !stream.pending.is_empty() => self.media(token, &[], control),
            Phase::Ended => self.close(),
            _ => Ok(()),
        }
    }
    pub fn media(
        &mut self,
        token: &StreamToken,
        bytes: &[u8],
        control: &mut impl Write,
    ) -> io::Result<()> {
        self.target.check(token)?;
        let result = self.feed(bytes, control);
        if result.is_err() {
            self.close()?
        }
        result
    }
    fn feed(&mut self, bytes: &[u8], control: &mut impl Write) -> io::Result<()> {
        let stream = self.target.stream.as_mut().unwrap();
        if stream.wfd.phase() != Phase::Playing {
            // The first RTP record may race the PLAY response on a separate socket.
            if bytes.len() > 64 * 1024 - stream.pending.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            stream.pending.extend(bytes);
            return Ok(());
        }
        let output = self
            .target
            .output
            .as_mut()
            .ok_or(io::ErrorKind::NotConnected)?;
        let old = stream.audio.activity().rendered_samples;
        if !stream.pending.is_empty() {
            stream
                .audio
                .play(&std::mem::take(&mut stream.pending), output, || false)?;
        }
        stream.audio.play(bytes, output, || false)?;
        if old == 0 && stream.audio.activity().rendered_samples > 0 {
            self.session.rendered(control)?;
        }
        Ok(())
    }
    pub fn close(&mut self) -> io::Result<()> {
        self.session.disconnect(&mut self.target)?;
        self.target.output = None;
        Ok(())
    }
}
