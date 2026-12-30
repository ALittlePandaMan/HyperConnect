//! Incremental RTSP interleaved RTP (MP2T) to AAC access units.
//! Keeps only an incomplete TCP record and an incomplete audio frame.
use std::io;
const TS: usize = 188;
const MAX_RTP: usize = 32 * TS + 1024;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Adts,
    Loas,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Counters {
    pub packets: u64,
    pub missing: u64,
    pub frames: u64,
    pub discontinuities: u64,
}

#[derive(Default)]
pub struct Media {
    tcp: Vec<u8>,
    next: Option<u16>,
    ssrc: Option<u32>,
    audio: Elementary,
    counts: Counters,
}
impl Media {
    pub fn counters(&self) -> Counters {
        self.counts
    }

    pub fn push(
        &mut self,
        mut input: &[u8],
        mut emit: impl FnMut(Encoding, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        while !input.is_empty() {
            if self.tcp.len() < 4 {
                let n = (4 - self.tcp.len()).min(input.len());
                self.tcp.extend(&input[..n]);
                input = &input[n..];
                if self.tcp.len() < 4 {
                    break;
                }
            }
            if self.tcp[0] != b'$' || self.tcp[1] > 1 {
                return Err(invalid());
            }
            let size = u16::from_be_bytes([self.tcp[2], self.tcp[3]]) as usize;
            if !(4..=MAX_RTP).contains(&size) {
                return Err(invalid());
            }
            let n = (size + 4 - self.tcp.len()).min(input.len());
            self.tcp.extend(&input[..n]);
            input = &input[n..];
            if self.tcp.len() < size + 4 {
                break;
            }
            if self.tcp[1] == 0 {
                let (seq, ssrc, payload) = rtp(&self.tcp[4..])?;
                if self.ssrc != Some(ssrc) {
                    self.next = None;
                    self.ssrc = Some(ssrc);
                    self.audio = Elementary::default();
                }
                if let Some(next) = self.next {
                    let gap = seq.wrapping_sub(next);
                    if gap >= 0x8000 {
                        self.tcp.clear();
                        continue;
                    }
                    if gap > 0 {
                        self.audio.reset();
                        self.counts.missing += u64::from(gap);
                    }
                }
                self.next = Some(seq.wrapping_add(1));
                self.counts.packets += 1;
                for ts in payload.as_chunks::<TS>().0 {
                    self.audio.consume(ts, &mut self.counts, &mut emit)?;
                }
            }
            self.tcp.clear();
        }
        Ok(())
    }
}

fn rtp(packet: &[u8]) -> io::Result<(u16, u32, &[u8])> {
    if packet.len() < 12 || packet[0] >> 6 != 2 || packet[1] & 127 != 33 {
        return Err(invalid());
    }
    let seq = u16::from_be_bytes([packet[2], packet[3]]);
    let ssrc = u32::from_be_bytes(packet[8..12].try_into().unwrap());
    let mut offset = 12 + 4 * usize::from(packet[0] & 15);
    if packet[0] & 16 != 0 {
        let ext = packet.get(offset..offset + 4).ok_or_else(invalid)?;
        offset += 4 + 4 * usize::from(u16::from_be_bytes([ext[2], ext[3]]));
    }
    let mut end = packet.len();
    if packet[0] & 32 != 0 {
        let pad = usize::from(packet[end - 1]);
        if pad == 0 {
            return Err(invalid());
        }
        end = end.checked_sub(pad).ok_or_else(invalid)?;
    }
    let payload = packet.get(offset..end).ok_or_else(invalid)?;
    if payload.is_empty() || payload.len() % TS != 0 {
        return Err(invalid());
    }
    Ok((seq, ssrc, payload))
}

/// Select the first audio PES stream. MiPlay can join mid-program without PAT
/// or PMT. Video, private data and null TS packets never reach the decoder.
#[derive(Default)]
struct Elementary {
    pid: Option<u16>,
    cc: Option<u8>,
    active: bool,
    header: Vec<u8>,
    remaining: Option<usize>,
    aac: Vec<u8>,
}
impl Elementary {
    fn reset(&mut self) {
        self.cc = None;
        self.active = false;
        self.header.clear();
        self.aac.clear();
        self.remaining = None;
    }

    fn consume(
        &mut self,
        ts: &[u8],
        counts: &mut Counters,
        emit: &mut impl FnMut(Encoding, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if ts[0] != 0x47 {
            return Err(invalid());
        }
        let pid = u16::from_be_bytes([ts[1] & 31, ts[2]]);
        if !(0x10..0x1fff).contains(&pid) || self.pid.is_some_and(|x| x != pid) {
            return Ok(());
        }
        let has_adapt = ts[3] & 0x20 != 0;
        if ts[1] & 0x80 != 0 || ts[3] & 0xc0 != 0 {
            if self.pid == Some(pid) {
                self.reset();
                counts.discontinuities += 1;
            }
            return Ok(());
        }
        if has_adapt && ts[4] > 0 && ts[5] & 128 != 0 && self.pid == Some(pid) {
            self.reset();
            counts.discontinuities += 1;
        }
        if ts[3] & 0x10 == 0 {
            return Ok(());
        }
        let mut buf = ts
            .get(if has_adapt { 5 + usize::from(ts[4]) } else { 4 }..)
            .ok_or_else(invalid)?;
        let first = ts[1] & 64 != 0;
        let audio = matches!(buf, [0, 0, 1, 0xc0..=0xdf, ..]);
        if self.pid.is_none() {
            if !first || !audio {
                return Ok(());
            }
            self.pid = Some(pid);
        }
        let cc = ts[3] & 15;
        if let Some(last) = self.cc {
            if last == cc {
                return Ok(());
            }
            if (last + 1) & 15 != cc {
                self.reset();
                counts.discontinuities += 1;
            }
        }
        self.cc = Some(cc);
        if first {
            if !audio {
                self.reset();
                self.pid = None;
                return Ok(());
            }
            if self.remaining.is_some_and(|r| r != 0) || !self.header.is_empty() {
                self.aac.clear();
                counts.discontinuities += 1;
            }
            self.active = true;
            self.remaining = None;
            self.header.clear();
        }
        if !self.active {
            return Ok(());
        }
        if first || !self.header.is_empty() {
            loop {
                let target = if self.header.len() < 9 {
                    9
                } else {
                    9 + self.header[8] as usize
                };
                let n = (target - self.header.len()).min(buf.len());
                self.header.extend(&buf[..n]);
                buf = &buf[n..];
                if self.header.len() < target {
                    return Ok(());
                }
                if self.header.len() >= 9 && self.header.len() == 9 + self.header[8] as usize {
                    break;
                }
            }
            let pes_len = usize::from(u16::from_be_bytes([self.header[4], self.header[5]]));
            if pes_len != 0 {
                self.remaining = Some(
                    pes_len
                        .checked_sub(self.header.len() - 6)
                        .ok_or_else(invalid)?,
                );
            }
            self.header.clear();
        }
        if let Some(left) = &mut self.remaining {
            buf = &buf[..buf.len().min(*left)];
            *left -= buf.len();
            self.active = *left != 0;
        }
        self.aac.extend(buf);
        let mut at = 0;
        while self.aac.len() - at >= 7 {
            let b = &self.aac[at..];
            let (kind, n) = if b[0] == 0xff && b[1] & 0xf6 == 0xf0 {
                // AAC-LC, 48 kHz, stereo. Never feed a mismatched stream to the fixed MFT.
                if b[2] >> 6 != 1
                    || (b[2] >> 2) & 15 != 3
                    || ((b[2] & 1) << 2 | b[3] >> 6) != 2
                    || b[6] & 3 != 0
                {
                    at += 1;
                    continue;
                }
                let len = (usize::from(b[3] & 3) << 11)
                    | (usize::from(b[4]) << 3)
                    | usize::from(b[5] >> 5);
                if len < if b[1] & 1 == 0 { 10 } else { 8 } {
                    at += 1;
                    continue;
                }
                (Encoding::Adts, len)
            } else if b[0] == 0x56 && b[1] & 0xe0 == 0xe0 {
                (
                    Encoding::Loas,
                    3 + usize::from(u16::from_be_bytes([b[1] & 31, b[2]])),
                )
            } else {
                at += 1;
                continue;
            };
            if n > b.len() {
                break;
            }
            emit(kind, &b[..n])?;
            counts.frames += 1;
            at += n;
        }
        self.aac.drain(..at);
        Ok(())
    }
}
