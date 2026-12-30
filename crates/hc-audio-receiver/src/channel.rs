//! Rust bridge to the MIT-licensed MiAirPlay modern channel.
//! One authenticated channel per accepted peer, never shared across sockets.
use crate::control::{Frame, Protection};
use ctutils::CtEq;
use mi_channel::{
    handshake::{EMPTY_MEDIA_INFO_EX, legacy_challenge_response},
    protocol::CommandFrame,
    safety::ModernSafetyReceiver,
};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

enum Progress {
    New,
    AwaitingResponse(Vec<u8>),
    AwaitingInfo,
    Mutual,
    Verified,
}

pub struct Channel {
    session: ModernSafetyReceiver,
    peer: Ipv4Addr,
    deadline: Instant,
    progress: Progress,
}

impl Channel {
    pub fn new(local: SocketAddrV4, peer: SocketAddrV4) -> io::Result<Self> {
        let session = ModernSafetyReceiver::new(
            (&local.ip().to_string(), local.port()),
            (&peer.ip().to_string(), peer.port()),
        )
        .map_err(|_| denied())?;
        Ok(Self {
            session,
            peer: *peer.ip(),
            deadline: Instant::now() + Duration::from_secs(8),
            progress: Progress::New,
        })
    }
    /// The receiver speaks first, independently of the peer's version query.
    /// A successful response is required *in addition to* mutual authentication.
    #[cfg(windows)]
    pub(crate) fn start(&mut self, out: &mut impl Write) -> io::Result<()> {
        use windows::Win32::Security::Cryptography::{
            BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        if !matches!(self.progress, Progress::New) {
            return Err(denied());
        }
        let mut digits = Vec::with_capacity(16);
        while digits.len() < 16 {
            let mut buf = [0u8; 32];
            // SAFETY: system RNG with no algorithm handle, writing only into buf.
            unsafe {
                BCryptGenRandom(
                    BCRYPT_ALG_HANDLE::default(),
                    &mut buf,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            }
            .ok()
            .map_err(|_| io::Error::other("system RNG unavailable"))?;
            let remaining = 16 - digits.len();
            digits.extend(
                buf.into_iter()
                    .filter(|&b| b < 250)
                    .take(remaining)
                    .map(|b| b'0' + b % 10),
            );
        }
        let expected = legacy_challenge_response(&digits);
        Frame {
            code: 0x28,
            sequence: 0,
            payload: digits,
        }
        .write_to(out)?;
        self.progress = Progress::AwaitingResponse(expected);
        Ok(())
    }

    fn require_auth(&self) -> io::Result<()> {
        if matches!(self.progress, Progress::Verified) && self.session.mutual_auth_complete() {
            Ok(())
        } else {
            Err(denied())
        }
    }
}
fn command(wire: Frame) -> CommandFrame {
    CommandFrame {
        command: wire.code,
        sequence: wire.sequence,
        payload: wire.payload,
    }
}
impl Protection for Channel {
    fn negotiate(&mut self, phone: Ipv4Addr, wire: Frame, out: &mut dyn Write) -> io::Result<bool> {
        if phone != self.peer || Instant::now() > self.deadline {
            return Err(denied());
        }
        let reply = match (&self.progress, wire.code) {
            (Progress::AwaitingResponse(expected), 0x29) => {
                if wire.sequence != 0
                    || !bool::from(expected.as_slice().ct_eq(wire.payload.as_slice()))
                {
                    return Err(denied());
                }
                // Only static presence data goes out at this stage. No device
                // info, mixer operation or OPEN until the secure channel is ready.
                for (sequence, data) in [
                    (5, &b"\x04mode\x03\x02"[..]),
                    (6, &EMPTY_MEDIA_INFO_EX[..]),
                    (7, &b"\x05state\x03\x00"[..]),
                ] {
                    Frame {
                        code: 34,
                        sequence,
                        payload: data.to_vec(),
                    }
                    .write_to(&mut *out)?;
                }
                self.progress = Progress::AwaitingInfo;
                return Ok(false);
            }
            (Progress::AwaitingInfo, 0x1400) => {
                self.progress = Progress::Mutual;
                self.session.accept_info(&command(wire))
            }
            (Progress::Mutual, 0x1402 | 0x1403) => self.session.process(&command(wire)),
            _ => return Err(denied()),
        }
        .map_err(|_| denied())?;
        if reply.plaintext.is_some() {
            return Err(denied());
        }
        for bytes in reply.writes {
            out.write_all(&bytes)?
        }
        if !self.session.mutual_auth_complete() {
            return Ok(false);
        }
        self.progress = Progress::Verified;
        self.seal(Frame {
            code: 34,
            sequence: 8,
            payload: EMPTY_MEDIA_INFO_EX.to_vec(),
        })?
        .write_to(out)?;
        Ok(true)
    }
    fn open(&mut self, wire: Frame) -> io::Result<Frame> {
        self.require_auth()?;
        if wire.code >= 0x1400 || matches!(wire.code, 0x28 | 0x29 | 0x36 | 0x37) {
            return Err(denied());
        }
        let result = self.session.process(&command(wire)).map_err(|_| denied())?;
        if !result.writes.is_empty() {
            return Err(denied());
        }
        let ready = result.plaintext.ok_or_else(denied)?;
        Ok(Frame {
            code: ready.command,
            sequence: ready.sequence,
            payload: ready.payload,
        })
    }
    fn seal(&mut self, plain: Frame) -> io::Result<Frame> {
        self.require_auth()?;
        let mut record = Vec::new();
        plain.write_to(&mut record)?;
        let messages = self.session.wrap_writes(&[record]).map_err(|_| denied())?;
        let [message] = messages.as_slice() else {
            return Err(denied());
        };
        let mut bytes = message.as_slice();
        let result = Frame::read_from(&mut bytes)?;
        if !bytes.is_empty() || result.code != plain.code || result.sequence != plain.sequence {
            return Err(denied());
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_channel_denies_commands_before_confirmation() {
        let mut session = Channel::new(
            "127.0.0.1:8899".parse().unwrap(),
            "127.0.0.1:50001".parse().unwrap(),
        )
        .unwrap();
        let msg = || Frame {
            code: 14,
            sequence: 0,
            payload: vec![],
        };
        assert!(session.open(msg()).is_err());
        assert!(session.seal(msg()).is_err());
        assert!(
            session
                .negotiate(Ipv4Addr::LOCALHOST, msg(), &mut vec![])
                .is_err()
        );
    }
}
