use crate::Result;
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
#[derive(Default, Clone)]
struct Output(Arc<Mutex<Vec<Vec<u8>>>>);
impl Write for Output {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut out = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("queue closed"))?;
        if out.len() >= 8192 {
            return Err(std::io::Error::other("output queue full"));
        }
        out.push(data.to_vec());
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub struct Kcp {
    core: kcp::Kcp<Output>,
    output: Output,
    failed: bool,
}
const KCP_CONV: u32 = 0x1234_5678;
const KCP_HEADER_LEN: usize = 24;
const KCP_MAX_SEGMENT_LEN: usize = 1500;
const KCP_MAX_SEGMENTS_PER_DATAGRAM: usize = 64;
const KCP_MAX_DATAGRAM_LEN: usize = 65_535;

/// Validate the entire message before advancing Rust KCP.
pub fn is_valid_kcp_datagram(packet: &[u8]) -> bool {
    if packet.len() < KCP_HEADER_LEN || packet.len() > KCP_MAX_DATAGRAM_LEN {
        return false;
    }
    let mut offset = 0usize;
    let mut segments = 0usize;
    while offset < packet.len() {
        segments += 1;
        if segments > KCP_MAX_SEGMENTS_PER_DATAGRAM {
            return false;
        }
        let Some(header_end) = offset.checked_add(KCP_HEADER_LEN) else {
            return false;
        };
        if header_end > packet.len() {
            return false;
        }
        let header = &packet[offset..header_end];
        let conv = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let cmd = header[4];
        let seg_len = u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as usize;
        if conv != KCP_CONV || !matches!(cmd, 81..=84) || seg_len > KCP_MAX_SEGMENT_LEN {
            return false;
        }
        if cmd != 81 && seg_len != 0 {
            return false;
        }
        let Some(next_offset) = header_end.checked_add(seg_len) else {
            return false;
        };
        if next_offset > packet.len() || next_offset <= offset {
            return false;
        }
        offset = next_offset;
    }
    offset == packet.len()
}

impl Kcp {
    pub fn new() -> Result<Self> {
        let output = Output::default();
        let mut core = kcp::Kcp::new(KCP_CONV, output.clone());
        core.set_wndsize(4096, 4096);
        core.set_nodelay(true, 10, 2, true);
        Ok(Self {
            core,
            output,
            failed: false,
        })
    }
    pub fn send(&mut self, d: &[u8]) -> Result<()> {
        anyhow::ensure!(
            !self.failed && self.core.send(d)? == d.len(),
            "KCP send failed"
        );
        Ok(())
    }
    pub fn input(&mut self, d: &[u8]) -> Result<()> {
        anyhow::ensure!(
            !self.failed && is_valid_kcp_datagram(d),
            "invalid KCP packet"
        );
        self.core.input(d)?;
        Ok(())
    }
    pub fn update(&mut self, t: u32) {
        self.failed |= self.core.update(t).is_err();
    }
    pub fn check(&self, t: u32) -> u32 {
        t.wrapping_add(self.core.check(t))
    }
    pub fn flush(&mut self) {
        self.failed |= self.core.flush().is_err();
    }
    pub fn wait_snd(&self) -> usize {
        self.core.wait_snd()
    }
    pub fn output(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.output.0.lock().expect("output"))
    }
    pub fn receive(&mut self) -> Result<Option<Vec<u8>>> {
        anyhow::ensure!(!self.failed, "KCP transport closed");
        let Ok(n) = self.core.peeksize() else {
            return Ok(None);
        };
        anyhow::ensure!(n <= 1024 * 1024, "frame too large");
        let mut data = vec![0; n];
        let len = self.core.recv(&mut data)?;
        data.truncate(len);
        Ok(Some(data))
    }
}
#[cfg(test)]
mod tests {
    use super::{KCP_CONV, KCP_HEADER_LEN, KCP_MAX_SEGMENT_LEN, Kcp, is_valid_kcp_datagram};

    fn make_segment(conv: u32, cmd: u8, payload: &[u8], advertised_len: u32) -> Vec<u8> {
        let mut seg = Vec::with_capacity(KCP_HEADER_LEN + payload.len());
        seg.extend_from_slice(&conv.to_le_bytes());
        seg.push(cmd);
        seg.push(0); // frg
        seg.extend_from_slice(&128u16.to_le_bytes()); // wnd
        seg.extend_from_slice(&0u32.to_le_bytes()); // ts
        seg.extend_from_slice(&0u32.to_le_bytes()); // sn
        seg.extend_from_slice(&0u32.to_le_bytes()); // una
        seg.extend_from_slice(&advertised_len.to_le_bytes()); // len
        seg.extend_from_slice(payload);
        seg
    }

    #[test]
    fn kcp_roundtrips_payload_across_move() {
        let tx = Kcp::new().unwrap();
        let mut rx = Kcp::new().unwrap();
        let mut moved_tx = tx;
        moved_tx.send(b"hello-kcp").unwrap();
        moved_tx.update(10);
        moved_tx.flush();
        let packets = moved_tx.output();
        assert!(!packets.is_empty());
        for pkt in packets {
            rx.input(&pkt).unwrap();
        }
        rx.update(20);
        assert_eq!(
            rx.receive().unwrap().as_deref(),
            Some(b"hello-kcp".as_slice())
        );
    }

    #[test]
    fn validates_all_segments_in_multi_segment_datagram() {
        let mut rx = Kcp::new().unwrap();

        // 32 valid zero-length ACK segments pass validation and `ikcp_input`.
        let mut valid_32 = Vec::with_capacity(32 * KCP_HEADER_LEN);
        for _ in 0..32 {
            valid_32.extend_from_slice(&make_segment(KCP_CONV, 82, &[], 0));
        }
        assert!(is_valid_kcp_datagram(&valid_32));
        assert!(rx.input(&valid_32).is_ok());

        // 1 valid PUSH segment + 31 invalid segments (~768B attack) rejected before `ikcp_input`.
        let mut spray = make_segment(KCP_CONV, 81, b"ok", 2);
        for _ in 0..31 {
            spray.extend_from_slice(&make_segment(0xdead_beef, 99, &[], 0));
        }
        assert!(!is_valid_kcp_datagram(&spray));
        assert!(rx.input(&spray).is_err());
        assert_eq!(rx.receive().unwrap(), None);

        // 1 valid + 1 bad conv rejected.
        let mut bad_conv = make_segment(KCP_CONV, 82, &[], 0);
        bad_conv.extend_from_slice(&make_segment(KCP_CONV ^ 1, 82, &[], 0));
        assert!(!is_valid_kcp_datagram(&bad_conv));
        assert!(rx.input(&bad_conv).is_err());

        // 1 valid + 1 bad cmd (80 and 85) rejected.
        for bad_cmd in [80u8, 85u8] {
            let mut pkt = make_segment(KCP_CONV, 82, &[], 0);
            pkt.extend_from_slice(&make_segment(KCP_CONV, bad_cmd, &[], 0));
            assert!(!is_valid_kcp_datagram(&pkt));
            assert!(rx.input(&pkt).is_err());
        }

        // 1 valid + 1 truncated segment rejected.
        let mut truncated = make_segment(KCP_CONV, 82, &[], 0);
        truncated.extend_from_slice(&make_segment(KCP_CONV, 81, &[1, 2, 3, 4, 5], 10));
        assert!(!is_valid_kcp_datagram(&truncated));
        assert!(rx.input(&truncated).is_err());

        // 1 valid + 1 oversized segment (> 1500 bytes) rejected even when bytes are present.
        let mut oversized = make_segment(KCP_CONV, 82, &[], 0);
        let big = vec![0x42u8; KCP_MAX_SEGMENT_LEN + 1];
        oversized.extend_from_slice(&make_segment(KCP_CONV, 81, &big, big.len() as u32));
        assert!(!is_valid_kcp_datagram(&oversized));
        assert!(rx.input(&oversized).is_err());

        // Segment of exact cap (1500 bytes) is accepted.
        let exact = make_segment(
            KCP_CONV,
            81,
            &vec![0x11u8; KCP_MAX_SEGMENT_LEN],
            KCP_MAX_SEGMENT_LEN as u32,
        );
        assert!(is_valid_kcp_datagram(&exact));

        // Trailing garbage bytes after a valid segment are rejected.
        let mut trailing = make_segment(KCP_CONV, 82, &[], 0);
        trailing.push(0);
        assert!(!is_valid_kcp_datagram(&trailing));
        assert!(rx.input(&trailing).is_err());

        // Control commands (ACK=82, WASK=83, WINS=84) must have zero payload length.
        for ctrl_cmd in 82u8..=84 {
            let bad_ctrl = make_segment(KCP_CONV, ctrl_cmd, &[1], 1);
            assert!(!is_valid_kcp_datagram(&bad_ctrl));
            assert!(rx.input(&bad_ctrl).is_err());
        }

        // More than 64 segments in one datagram are rejected.
        let mut too_many = Vec::with_capacity(65 * KCP_HEADER_LEN);
        for _ in 0..65 {
            too_many.extend_from_slice(&make_segment(KCP_CONV, 82, &[], 0));
        }
        assert!(!is_valid_kcp_datagram(&too_many));
        assert!(rx.input(&too_many).is_err());
    }
}
