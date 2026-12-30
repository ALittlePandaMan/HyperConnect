//! WFD RTP framing and video elementary stream. Audio is handled by the separate PCM/AAC sink.
const LIMIT: usize = 4 * 1024 * 1024;
pub(super) fn rtp(packet: &[u8]) -> Option<(u16, &[u8])> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let mut offset = 12 + 4 * (packet[0] & 15) as usize;
    if packet[0] & 16 != 0 {
        let ext = packet.get(offset..offset + 4)?;
        offset += 4 + 4 * u16::from_be_bytes([ext[2], ext[3]]) as usize;
    }
    let pad = if packet[0] & 32 != 0 {
        let n = *packet.last()?;
        if n == 0 {
            return None;
        }
        n as usize
    } else {
        0
    };
    let data = packet.get(offset..packet.len().checked_sub(pad)?)?;
    if data.first() != Some(&0x47) || !data.len().is_multiple_of(188) {
        return None;
    }
    Some((u16::from_be_bytes([packet[2], packet[3]]), data))
}

#[derive(Default)]
pub(super) struct Video {
    pid: Option<u16>,
    counter: Option<u8>,
    packet: Option<Vec<u8>>,
    remaining: Option<usize>,
    pub lost: bool,
    pub recovering: bool,
}
impl Video {
    pub fn drop_partial(&mut self) {
        self.packet = None;
        self.counter = None;
        self.remaining = None;
        self.lost = true;
        self.recovering = true;
    }
    // A subsequent P slice can reference the lost picture. Keep displaying
    // the last intact frame until an Annex B IDR reaches the decoder. Allow
    // standalone parameter sets, which may arrive in a separate PES.
    fn submit(&mut self, bytes: Vec<u8>, send: &mut impl FnMut(Vec<u8>) -> bool) {
        let mut resume = false;
        if self.recovering {
            let mut headers = false;
            for nalu in bytes.windows(4).filter(|s| s[..3] == [0, 0, 1]) {
                match nalu[3] & 31 {
                    1..=4 => return,
                    5 => {
                        resume = true;
                        break;
                    }
                    7 | 8 => headers = true,
                    _ => {}
                }
            }
            if !headers && !resume {
                return;
            }
        }
        if !send(bytes) {
            self.recovering = true;
            self.lost = true;
        } else if resume {
            self.recovering = false;
        }
    }

    pub fn push(&mut self, ts: &[u8], mut send: impl FnMut(Vec<u8>) -> bool) {
        if ts.len() != 188 || ts[0] != 0x47 || ts[1] & 128 != 0 {
            self.drop_partial();
            return;
        }
        let pid = u16::from_be_bytes([ts[1] & 31, ts[2]]);
        if self.pid.is_some_and(|p| p != pid) || ts[3] & 16 == 0 {
            return;
        }
        let offset = if ts[3] & 32 != 0 {
            5 + ts[4] as usize
        } else {
            4
        };
        let Some(mut d) = ts.get(offset..) else {
            self.drop_partial();
            return;
        };
        let start = ts[1] & 64 != 0;
        let cc = ts[3] & 15;
        if let Some(last) = self.counter {
            if cc == last {
                return;
            }
            if cc != (last + 1) & 15 {
                self.drop_partial()
            }
        }
        if start {
            if d.len() < 9 || d[..3] != [0, 0, 1] || d[3] & 0xf0 != 0xe0 {
                if self.pid.is_some() {
                    self.drop_partial()
                }
                return;
            }
            self.pid = Some(pid);
            if let Some(prev) = self.packet.take().filter(|p| !p.is_empty()) {
                if self.remaining.is_none() {
                    self.submit(prev, &mut send)
                } else {
                    self.drop_partial();
                }
            }
            let header = 9 + d[8] as usize;
            let length = u16::from_be_bytes([d[4], d[5]]) as usize;
            if header > d.len() || (length != 0 && length + 6 <= header) {
                self.drop_partial();
                return;
            }
            self.remaining = (length != 0).then(|| length + 6 - header);
            d = &d[header..];
            self.packet = Some(Vec::new());
        }
        let Some(packet) = self.packet.as_mut() else {
            return;
        };
        self.counter = Some(cc);
        let size = self.remaining.unwrap_or(d.len()).min(d.len());
        if packet.len() + size > LIMIT {
            self.drop_partial();
            return;
        }
        packet.extend_from_slice(&d[..size]);
        if let Some(n) = self.remaining.as_mut() {
            *n -= size;
            if *n == 0
                && let Some(packet) = self.packet.take()
            {
                self.submit(packet, &mut send)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ts(cc: u8, start: bool) -> [u8; 188] {
        let mut p = [1; 188];
        p[..4].copy_from_slice(&[0x47, if start { 0x41 } else { 1 }, 2, 16 + cc]);
        if start {
            p[4..13].copy_from_slice(&[0, 0, 1, 0xe0, 0, 0, 128, 0, 0]);
        }
        p
    }
    #[test]
    fn bounded_pes_gap_duplicate_and_wrap() {
        let mut v = Video::default();
        let mut lengths = vec![];
        for p in [
            ts(15, true),
            ts(0, false),
            ts(0, false),
            ts(1, true),
            ts(3, false),
            ts(4, true),
        ] {
            v.push(&p, |buf| {
                lengths.push(buf.len());
                true
            })
        }
        assert_eq!(lengths, [359]);
        assert!(v.lost);
        let mut v = Video::default();
        let mut p = ts(4, true);
        p[9] = 7;
        v.push(&p, |b| {
            lengths.push(b.len());
            true
        });
        assert_eq!(lengths, [359, 4]);
        p[3] = 0x35;
        p[4] = 255;
        v.push(&p, |_| panic!());
        assert!(v.lost);
    }
    #[test]
    fn loss_or_queue_pressure_skips_dependent_pictures_until_accepted_idr() {
        let mut video = Video::default();
        let p = vec![0, 0, 1, 0x41, 20];
        let idr = vec![0, 0, 0, 1, 0x67, 0, 0, 1, 0x65, 42];
        video.drop_partial();
        video.submit(p.clone(), &mut |_| panic!());
        video.submit(vec![0, 0, 1, 0x68], &mut |_| true);
        assert!(video.recovering);
        video.submit(idr.clone(), &mut |_| false);
        video.submit(p.clone(), &mut |_| panic!());
        video.submit(idr, &mut |_| true);
        assert!(!video.recovering);
        video.submit(p.clone(), &mut |_| false);
        assert!(video.recovering);
        video.submit(p, &mut |_| panic!());
    }

    #[test]
    fn rtp_checks_padding_and_extension() {
        let mut packet = vec![0; 20];
        packet[0] = 0xb1;
        packet.extend_from_slice(&ts(0, true));
        packet.push(1);
        assert_eq!(rtp(&packet).unwrap().1.len(), 188);
        for n in 0..packet.len() {
            assert!(rtp(&packet[..n]).is_none())
        }
        packet[19] = 255;
        assert!(rtp(&packet).is_none());
    }
}
