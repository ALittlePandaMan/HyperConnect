//! In-process receiver. The desktop owns account verification and adapter
//! selection. No network activity takes place on library load.
mod discovery;
#[cfg(any(windows, test))]
mod projection;
#[cfg(windows)]
pub mod service;
pub use discovery::Endpoint;
#[cfg(windows)]
pub mod render;

use discovery::Discovery;
use std::{
    io,
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

/// Drive from a worker owned by one account session. Drop on logout or before
/// changing interfaces. A transport connection never implies authentication.
pub struct Receiver {
    socket: TcpListener,
    discovery: Discovery,
    endpoint: Endpoint,
    next_beacon: Instant,
    published: bool,
}

impl Receiver {
    /// Uses ephemeral local ports without announcements.
    pub fn loopback(endpoint: Endpoint) -> io::Result<Self> {
        if !endpoint.local.is_loopback() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Self::bind(endpoint, 0, 0)
    }
    fn bind(endpoint: Endpoint, control: u16, mdns: u16) -> io::Result<Self> {
        endpoint.validate()?;
        let socket = TcpListener::bind((endpoint.local, control))?;
        socket.set_nonblocking(true)?;
        let discovery = Discovery::new(endpoint.clone(), socket.local_addr()?.port(), mdns)?;
        Ok(Self {
            socket,
            discovery,
            endpoint,
            next_beacon: Instant::now(),
            published: false,
        })
    }
    pub fn ports(&self) -> io::Result<(u16, u16)> {
        Ok((self.discovery.port()?, self.socket.local_addr()?.port()))
    }
    /// Nonblocking. The owner drives this periodically and handles a returned
    /// stream on a worker. Limit datagrams per tick so TCP cannot starve.
    pub fn poll(&mut self) -> io::Result<Option<TcpStream>> {
        if self.next_beacon <= Instant::now() {
            self.discovery.announce(true)?;
            self.published = true;
            self.next_beacon = Instant::now() + Duration::from_secs(8);
        }
        for _ in 0..16 {
            match self.discovery.answer() {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        match self.socket.accept() {
            Ok((stream, peer)) if peer.ip() == self.endpoint.phone => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                stream.set_nodelay(true)?;
                Ok(Some(stream))
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        if self.published {
            let _ = self.discovery.announce(false);
        }
    }
}
pub mod control;
pub mod media;
#[cfg(windows)]
pub mod player;
pub mod wfd;

pub mod channel;
