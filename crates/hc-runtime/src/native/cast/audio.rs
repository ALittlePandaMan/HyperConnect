//! Audio is optional in WFD. Keep parsing and bounded enqueueing on the RTP
//! task, and all Media Foundation / WASAPI calls off the video path.
use super::{Screen, trace};
use hc_mirror::decoder::audio::{Aac, Decoder, Output};
use mi_lan::protocol::messages::mirror::AudioFocusMsg;
use prost::Message;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

#[derive(Default)]
struct Owner {
    projected: Option<(u32, Instant)>,
    wfd_signal: Option<Instant>,
    miplay: bool,
}

#[derive(Default, Clone)]
pub(in crate::native) struct Route(Arc<Mutex<Owner>>, tokio::sync::watch::Sender<usize>);

/// Held only by an unlocked, unmuted projection with decoded video.
pub(super) struct Projection(tokio::sync::watch::Sender<usize>);

impl Drop for Projection {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

impl Route {
    pub(super) fn project(&self) -> Projection {
        self.1.send_modify(|count| *count += 1);
        Projection(self.1.clone())
    }

    pub(in crate::native) fn projections(&self) -> tokio::sync::watch::Receiver<usize> {
        self.1.subscribe()
    }

    pub(in crate::native) fn has_wfd_audio(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wfd_signal
            .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
    }

    pub(in crate::native) fn miplay(&self, playing: bool) {
        let mut owner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        owner.miplay = playing;
        if playing {
            owner.projected = None;
            owner.wfd_signal = None;
        }
    }

    fn owns(&self, screen: u32) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .projected
            .is_some_and(|(id, _)| id == screen)
    }

    // Multiple projected applications can carry the same system sound.
    // Prefer the main display, otherwise keep a single live application.
    fn claim(&self, screen: u32, now: Instant) -> bool {
        let mut owner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if owner.miplay {
            return false;
        }
        if let Some((id, last)) = owner.projected
            && id != screen
            && screen != 0
            && now.saturating_duration_since(last) < Duration::from_millis(350)
        {
            return false;
        }
        if owner.projected.is_none_or(|(id, _)| id != screen) {
            owner.wfd_signal = None;
        }
        owner.projected = Some((screen, now));
        true
    }

    // Receiving an AAC packet only reserves the decoder. Some phones send
    // continuous silent frames while the actual audio is still on the phone.
    fn rendered(&self, screen: u32, pcm: &[u8]) -> bool {
        if !pcm
            .chunks_exact(2)
            .any(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 8)
        {
            return false;
        }
        let mut owner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !owner.projected.is_some_and(|(id, _)| id == screen) {
            return false;
        }
        owner.wfd_signal = Some(Instant::now());
        true
    }

    fn release(&self, screen: u32) {
        let mut owner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if owner.projected.is_some_and(|(id, _)| id == screen) {
            owner.projected = None;
            owner.wfd_signal = None;
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Gate(Arc<AtomicU64>);

impl Gate {
    // Odd epochs are muted. Epoch changes also invalidate queued samples
    // when unlock follows lock before the worker wakes up.
    pub fn pause(&self, paused: bool) {
        let _ = self.0.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            ((n & 1 != 0) != paused).then(|| n.wrapping_add(1))
        });
    }
    fn epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

pub(super) fn focus(screen: Screen, bytes: &[u8]) -> Option<bool> {
    if bytes.len() > 4096 {
        return None;
    }
    let event = AudioFocusMsg::decode(bytes).ok()?;
    if event.channel_type.unwrap_or_default() != 0
        || event.update_flag.unwrap_or_default() != 0
        || event.screen_id.unwrap_or_default() != screen.id
        || event
            .session_id
            .is_some_and(|s| s != 0 && screen.session != 0 && s != screen.session)
    {
        return None;
    }
    // Android can leave a false scalar off the wire. Only an actual focus
    // update can clear mute; an empty or unrelated protobuf is not an update.
    event.muted.or_else(|| {
        (event.focus_gain.is_some() || event.usage.is_some() || event.channel_type.is_some())
            .then_some(false)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Aac(Aac),
    Pcm,
}

struct Packet {
    audio: Encoding,
    bytes: Vec<u8>,
    due: Instant,
    epoch: u64,
}

pub(super) struct Track {
    screen_id: u32,
    route: Route,
    gate: Gate,
    parser: Demux,
    sender: Option<mpsc::Sender<Packet>>,
}

impl Track {
    pub fn new(id: u32, route: Route, gate: Gate) -> Self {
        Self {
            screen_id: id,
            route,
            gate,
            parser: Demux::default(),
            sender: None,
        }
    }
    pub fn drop_partial(&mut self) {
        self.parser.drop_partial();
    }
    pub fn is_audio_packet(&self, ts: &[u8; 188]) -> bool {
        self.parser.map.and_then(AudioMap::pid) == Some(u16::from_be_bytes([ts[1] & 31, ts[2]]))
    }
    pub fn push(&mut self, ts: &[u8; 188]) {
        let Self {
            screen_id,
            route,
            gate,
            parser,
            sender,
        } = self;
        if gate.epoch() & 1 != 0 {
            parser.drop_partial();
            route.release(*screen_id);
            return;
        }
        parser.push(ts, |audio, bytes, due| {
            if !route.claim(*screen_id, Instant::now()) {
                return;
            }
            let sender = sender.get_or_insert_with(|| {
                let (tx, rx) = mpsc::channel(8);
                let gate = gate.clone();
                let route = route.clone();
                let id = *screen_id;
                trace("cast_audio_received");
                trace(match audio {
                    Encoding::Aac(Aac::Loas) => "cast_audio_loas",
                    Encoding::Aac(Aac::Adts) => "cast_audio_adts",
                    Encoding::Pcm => "cast_audio_pcm",
                });
                tokio::task::spawn_blocking(move || play(rx, gate, route, id));
                tx
            });
            let _ = sender.try_send(Packet {
                audio,
                bytes: bytes.to_vec(),
                due,
                epoch: gate.epoch(),
            });
        });
    }
}
impl Drop for Track {
    fn drop(&mut self) {
        self.gate.pause(true);
        self.route.release(self.screen_id);
    }
}

fn play(mut rx: mpsc::Receiver<Packet>, gate: Gate, route: Route, id: u32) {
    let mut decoder: Option<Decoder> = None;
    let mut output = None;
    let mut format = None;
    let mut retry = None;
    let mut reported = false;
    while let Some(packet) = rx.blocking_recv() {
        let stale = || gate.epoch() != packet.epoch || packet.epoch & 1 != 0 || !route.owns(id);
        if stale() || packet.due.elapsed() > Duration::from_millis(150) {
            output = None;
            decoder = None;
            continue;
        }
        if retry.is_some_and(|at| Instant::now() < at) {
            continue;
        }
        if format != Some((packet.audio, packet.epoch)) {
            decoder = None;
            output = None;
            format = Some((packet.audio, packet.epoch));
        }
        let result = (|| {
            let mut render = |pcm: &[u8]| {
                if stale() {
                    return Ok(());
                }
                if output.is_none() {
                    output = Some(Output::open()?);
                }
                // Account for shared-mode buffering; never stall the video clock.
                let wait = packet
                    .due
                    .saturating_duration_since(Instant::now())
                    .saturating_sub(Duration::from_millis(35));
                if !wait.is_zero() {
                    std::thread::sleep(wait.min(Duration::from_millis(100)));
                }
                output.as_mut().unwrap().play(pcm, stale)?;
                if !stale() && route.rendered(id, pcm) && !reported {
                    trace("cast_audio_playing");
                    reported = true;
                }
                Ok(())
            };
            match packet.audio {
                Encoding::Pcm => render(&packet.bytes),
                Encoding::Aac(kind) => {
                    if decoder.is_none() {
                        decoder = Some(Decoder::new(kind)?);
                    }
                    decoder.as_mut().unwrap().decode(&packet.bytes, render)
                }
            }
        })();
        if let Err(error) = result {
            if retry.is_none() {
                trace("cast_audio_retry");
            }
            if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
                eprintln!("cast_audio HRESULT={:08x}", error.code().0);
            }
            decoder = None;
            output = None;
            retry = Some(Instant::now() + Duration::from_millis(750));
        } else {
            retry = None;
        }
    }
}

const PTS_MASK: u64 = (1 << 33) - 1;
fn pts(pes: &[u8]) -> Option<u64> {
    if pes.len() < 14 || pes[7] & 128 == 0 || pes[8] < 5 {
        return None;
    }
    let b = &pes[9..14];
    if b[0] & b[2] & b[4] & 1 == 0 {
        return None;
    }
    Some(
        ((b[0] as u64 & 14) << 29)
            | ((b[1] as u64) << 22)
            | ((b[2] as u64 & 254) << 14)
            | ((b[3] as u64) << 7)
            | (b[4] as u64 >> 1),
    )
}

fn presentation(video: Option<(u64, Instant)>, audio: Option<u64>, now: Instant) -> Instant {
    if let (Some((v, at)), Some(a)) = (video, audio) {
        let delta = ((a.wrapping_sub(v).wrapping_add(1 << 32) & PTS_MASK) as i64) - (1 << 32);
        // Both PTSs are in 90 kHz units, including at the 33-bit rollover.
        // Do not extrapolate across a restart or a frozen video stream.
        if delta.abs() <= 18000 && now.saturating_duration_since(at) < Duration::from_millis(250) {
            let offset = Duration::from_micros(delta.unsigned_abs() * 100 / 9);
            return if delta >= 0 {
                at + offset
            } else {
                at.checked_sub(offset).unwrap_or(at)
            };
        }
    }
    now
}

// Xiaomi libmirror / ATSParser 0x2D489: stream type 0x83. This is
// signed little-endian PCM with Xiaomi's own big-endian framing, not
// Blu-ray LPCM. See dequeueAccessUnitPCMAudio (0x349E0) and the matching
// writer (0x836D0). Do not play unframed or unconfigured private PES data.
const MAX_PCM_BYTES: usize = 19200; // 100 ms, stereo 16 bit, 48 kHz
const MAX_PCM_EXTRA: usize = 4096;

enum PcmParse<'a> {
    Partial,
    Invalid,
    Complete { samples: &'a [u8], used: usize },
}

fn pcm_unit<'a>(data: &'a [u8], configured: &mut bool) -> PcmParse<'a> {
    let word = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    if data.len() < 2 {
        return PcmParse::Partial;
    }
    if data[0] != 0xff || !matches!(data[1], 2 | 3 | 6 | 7) {
        return PcmParse::Invalid;
    }
    let mut pos = 2;
    if data[1] & 1 != 0 {
        if data.len() < 16 {
            return PcmParse::Partial;
        }
        if word(2) != 14
            || data[6] != 2
            || data[7] != 16
            || word(8) != 48000
            || !(1..=MAX_PCM_BYTES / 4).contains(&word(12))
        {
            *configured = false;
            return PcmParse::Invalid;
        }
        pos += 14;
    } else if !*configured {
        return PcmParse::Invalid;
    }
    if data.len() < pos + 16 {
        return PcmParse::Partial;
    }
    let size = word(pos + 4);
    if word(pos) != 16 || size == 0 || size > MAX_PCM_BYTES || !size.is_multiple_of(4) {
        return PcmParse::Invalid;
    }
    pos += 16; // size and timestamp
    if data[1] & 4 != 0 {
        if data.len() < pos + 4 {
            return PcmParse::Partial;
        }
        let extra = word(pos);
        if !(4..=MAX_PCM_EXTRA).contains(&extra) {
            return PcmParse::Invalid;
        }
        pos += extra;
    }
    let Some(samples) = data.get(pos..pos + size) else {
        return PcmParse::Partial;
    };
    *configured = true;
    PcmParse::Complete {
        samples,
        used: pos + size,
    }
}

// WFD sends a small program map. The audio PID is authoritative even when
// the PES stream id is private. An incomplete map is only a missing hint;
// the decoder always validates the actual format header independently.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AudioMap {
    Pcm(u16),
    Aac(u16),
    Other,
    VideoOnly,
}

impl AudioMap {
    fn pid(self) -> Option<u16> {
        match self {
            Self::Pcm(pid) | Self::Aac(pid) => Some(pid),
            Self::Other | Self::VideoOnly => None,
        }
    }
}

fn audio_map(payload: &[u8]) -> Option<AudioMap> {
    let table = payload.get(1 + *payload.first()? as usize..)?;
    let length = |b: &[u8]| (usize::from(b[0] & 15) << 8) | b[1] as usize;
    if table.len() < 16 || table[0] != 2 || table[1] & 0xf0 != 0xb0 || table[5] & 1 == 0 {
        return None;
    }
    let end = (3 + length(&table[1..])).checked_sub(4)?;
    let mut streams = table.get(..end + 4)?.get(12 + length(&table[10..])..end)?;
    let mut map = AudioMap::VideoOnly;
    while streams.len() >= 5 {
        let next = streams.get(5 + length(&streams[3..])..)?;
        match streams[0] {
            0x83 => {
                let id = u16::from_be_bytes([streams[1] & 31, streams[2]]);
                return (0x10..0x1fff).contains(&id).then_some(AudioMap::Pcm(id));
            }
            0x0f | 0x11 if !matches!(map, AudioMap::Aac(_)) => {
                let id = u16::from_be_bytes([streams[1] & 31, streams[2]]);
                if (0x10..0x1fff).contains(&id) {
                    map = AudioMap::Aac(id);
                }
            }
            0x1b | 0x24 => (),
            _ if !matches!(map, AudioMap::Aac(_)) => map = AudioMap::Other,
            _ => (),
        }
        streams = next;
    }
    streams.is_empty().then_some(map)
}

#[derive(Default)]
struct Demux {
    pcm: bool,
    configured: bool,
    map: Option<AudioMap>,
    mapped_packet_seen: bool,
    invalid_pcm_reported: bool,
    pid: Option<u16>,
    counter: Option<u8>,
    remaining: usize,
    data: Vec<u8>,
    video: Option<(u64, Instant)>,
    due: Option<Instant>,
}

impl Demux {
    fn drop_partial(&mut self) {
        self.counter = None;
        self.remaining = 0;
        self.data.clear();
        self.due = None;
    }
    fn push(&mut self, ts: &[u8; 188], mut send: impl FnMut(Encoding, &[u8], Instant)) {
        let pid = u16::from_be_bytes([ts[1] & 31, ts[2]]);
        let start = ts[1] & 64 != 0;
        let mapped_audio = self.map.and_then(AudioMap::pid) == Some(pid);
        if mapped_audio && !self.mapped_packet_seen && ts[0] == 0x47 && ts[3] & 16 != 0 {
            self.mapped_packet_seen = true;
            trace(if ts[3] & 0xc0 != 0 {
                "cast_audio_pid_protected"
            } else if ts[1] & 128 != 0 {
                "cast_audio_pid_transport_error"
            } else {
                "cast_audio_pid_payload"
            });
        }
        if ts[0] != 0x47 || ts[1] & 128 != 0 || ts[3] & 0xc0 != 0 {
            if Some(pid) == self.pid {
                self.drop_partial();
            }
            return;
        }
        if ts[3] & 16 == 0 || (!start && Some(pid) != self.pid) {
            return;
        }
        let pos = if ts[3] & 32 == 0 {
            4
        } else {
            5 + ts[4] as usize
        };
        let Some(mut data) = ts.get(pos..) else {
            if Some(pid) == self.pid {
                self.drop_partial();
            }
            return;
        };
        if start {
            if let Some(map) = audio_map(data) {
                if self.map != Some(map) {
                    trace(match map {
                        AudioMap::Pcm(_) => "cast_audio_pcm_map",
                        AudioMap::Aac(_) => "cast_audio_aac_map",
                        AudioMap::Other => "cast_audio_other_map",
                        AudioMap::VideoOnly => "cast_video_only_map",
                    });
                    if self.map.is_some() || map.pid().is_some_and(|pid| self.pid != Some(pid)) {
                        self.drop_partial();
                        self.pid = None;
                        self.configured = false;
                    }
                    self.map = Some(map);
                    self.mapped_packet_seen = false;
                }
                return;
            }
            if data.len() < 9 || data[..3] != [0, 0, 1] {
                if Some(pid) == self.pid {
                    self.drop_partial();
                }
                return;
            }
            if !mapped_audio && data[3] & 0xf0 == 0xe0 {
                if let Some(t) = pts(data) {
                    self.video = Some((t, Instant::now()));
                }
                return;
            }
            let private = data[3] == 0xbd;
            if let Some(stream) = self.map.and_then(AudioMap::pid) {
                if pid != stream {
                    return;
                }
            } else if !private && !(0xc0..=0xdf).contains(&data[3]) {
                return;
            }
            if self.pid.is_none() {
                self.pcm = matches!(self.map, Some(AudioMap::Pcm(_)))
                    || (private && !matches!(self.map, Some(AudioMap::Aac(_))));
                trace(if private {
                    "cast_audio_private_pes"
                } else {
                    "cast_audio_pes"
                });
                self.pid = Some(pid);
            }
        }
        if self.pid != Some(pid) {
            return;
        }
        let cc = ts[3] & 15;
        if let Some(prev) = self.counter {
            if prev == cc {
                return;
            }
            if cc != (prev + 1) & 15 {
                self.drop_partial();
            }
        }
        if start {
            let header = 9 + data[8] as usize;
            let length = u16::from_be_bytes([data[4], data[5]]) as usize;
            if header > data.len() || (length != 0 && length + 6 <= header) {
                self.drop_partial();
                return;
            }
            if self.remaining > 0 && self.remaining != usize::MAX {
                self.drop_partial();
            }
            self.remaining = if length == 0 {
                usize::MAX
            } else {
                length + 6 - header
            };
            if self.data.is_empty() {
                self.due = Some(presentation(self.video, pts(data), Instant::now()));
            }
            data = &data[header..];
        }
        if self.remaining == 0 {
            return;
        }
        self.counter = Some(cc);
        let size = data.len().min(self.remaining);
        if self.remaining != usize::MAX {
            self.remaining -= size;
        }
        self.data.extend_from_slice(&data[..size]);
        if self.data.len() < 2 {
            return;
        }
        let mut offset = 0;
        if self.pcm || matches!(&self.data[..2], [0xff, 2 | 3 | 6 | 7]) {
            self.pcm = true;
            while offset < self.data.len() {
                match pcm_unit(&self.data[offset..], &mut self.configured) {
                    PcmParse::Partial => break,
                    PcmParse::Invalid => {
                        if !self.invalid_pcm_reported {
                            self.invalid_pcm_reported = true;
                            trace(
                                if !self.configured
                                    && self
                                        .data
                                        .get(offset + 1)
                                        .is_some_and(|flags| flags & 1 == 0)
                                {
                                    "cast_audio_pcm_no_config"
                                } else {
                                    "cast_audio_pcm_invalid"
                                },
                            );
                        }
                        self.drop_partial();
                        return;
                    }
                    PcmParse::Complete { samples, used } => {
                        let due = self.due.unwrap_or_else(Instant::now);
                        send(Encoding::Pcm, samples, due);
                        let nanos = samples.len() as u64 * 1_000_000_000 / (48000 * 4);
                        self.due = Some(due + Duration::from_nanos(nanos));
                        offset += used;
                    }
                }
            }
            self.data.drain(..offset);
            debug_assert!(self.data.len() <= MAX_PCM_BYTES + MAX_PCM_EXTRA + 32);
            return;
        }
        while self.data.len() - offset >= 3 {
            let b = &self.data[offset..];
            let (audio, len) = if b[0] == 0xff && b[1] & 0xf6 == 0xf0 {
                if b.len() < 7 {
                    break;
                }
                let n =
                    (((b[3] & 3) as usize) << 11) | ((b[4] as usize) << 3) | (b[5] as usize >> 5);
                if n <= 7 || b[2] & 0x3c != 0x0c || ((b[2] & 1) << 2 | b[3] >> 6) != 2 {
                    offset += 1;
                    continue;
                }
                (Aac::Adts, n)
            } else if b[0] == 0x56 && b[1] & 0xe0 == 0xe0 {
                let n = 3 + (((b[1] & 31) as usize) << 8) + b[2] as usize;
                if n == 3 {
                    offset += 1;
                    continue;
                }
                (Aac::Loas, n)
            } else {
                offset += 1;
                continue;
            };
            if len > b.len() {
                break;
            }
            let due = self.due.unwrap_or_else(Instant::now);
            send(Encoding::Aac(audio), &b[..len], due);
            self.due = Some(due + Duration::from_nanos(1024 * 1_000_000_000 / 48000));
            offset += len;
        }
        self.data.drain(..offset);
        // At most one incomplete ADTS/LOAS access unit survives a packet.
        debug_assert!(self.data.len() <= 8194);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADTS: &[u8] = &[
        0xff, 0xf1, 0x4c, 0x80, 1, 0xbf, 0xfc, 0x21, 0x10, 4, 0x60, 0x8c, 0x1c,
    ];
    fn packet(cc: u8, start: bool, bytes: &[u8]) -> [u8; 188] {
        let mut ts = [0; 188];
        ts[..4].copy_from_slice(&[0x47, if start { 0x41 } else { 1 }, 2, 0x30 | cc]);
        let length = bytes.len() + if start { 9 } else { 0 };
        ts[4] = (183 - length) as u8;
        if start {
            ts[188 - length..197 - length].copy_from_slice(&[
                0,
                0,
                1,
                0xc0,
                0,
                (length - 6) as u8,
                128,
                0,
                0,
            ]);
        }
        ts[188 - bytes.len()..].copy_from_slice(bytes);
        ts
    }
    #[test]
    fn split_frames_duplicates_gap_and_resync() {
        let mut decoder = Demux::default();
        let mut packets = vec![];
        let mut emit = |kind, bytes: &[u8], _| packets.push((kind, bytes.to_vec()));
        let mut split = packet(15, true, &ADTS[..5]);
        split[188 - 14 + 5] = (ADTS.len() + 3) as u8;
        decoder.push(&split, &mut emit);
        decoder.push(&packet(0, false, &ADTS[5..]), &mut emit);
        decoder.push(&packet(0, false, &ADTS[5..]), &mut emit);
        decoder.push(&packet(1, true, &ADTS[..9]), &mut emit);
        decoder.push(&packet(3, true, &ADTS[9..]), &mut emit);
        decoder.push(&packet(4, true, &ADTS.repeat(2)), &mut emit);
        decoder.push(&packet(5, true, &[0x56, 0xe0, 2, 1, 2]), &mut emit);
        assert_eq!(packets.len(), 4);
        assert!(
            packets[..3]
                .iter()
                .all(|(k, b)| *k == Encoding::Aac(Aac::Adts) && b == ADTS)
        );
        assert_eq!(packets[3].0, Encoding::Aac(Aac::Loas));
    }
    fn pcm_data(config: bool, extra: bool, samples: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xff, 2 | u8::from(config) | (u8::from(extra) << 2)];
        if config {
            bytes.extend([0, 0, 0, 14, 2, 16, 0, 0, 0xbb, 0x80, 0, 0, 4, 0]);
        }
        bytes.extend(16u32.to_be_bytes());
        bytes.extend((samples.len() as u32).to_be_bytes());
        bytes.extend([0; 8]);
        if extra {
            bytes.extend([0, 0, 0, 6, 12, 34]);
        }
        bytes.extend(samples);
        bytes
    }

    #[test]
    fn pcm_map_uses_descriptors_and_ignores_truncated_sections() {
        let mut pmt = [
            0, 2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 0, 0x1b, 0xe1, 1, 0xf0, 0, 0x83, 0xe1,
            2, 0xf0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(audio_map(&pmt), Some(AudioMap::Pcm(0x102)));
        for i in 0..pmt.len() {
            assert_eq!(audio_map(&pmt[..i]), None);
        }
        pmt[18] = 0x0f;
        assert_eq!(audio_map(&pmt), Some(AudioMap::Aac(0x102)));
        pmt[18] = 0x24;
        assert_eq!(audio_map(&pmt), Some(AudioMap::VideoOnly));
        pmt[17] = 255;
        assert_eq!(audio_map(&pmt), None);
    }
    #[test]
    fn mapped_pcm_requires_clear_payload_and_correct_pid_even_with_generic_pes_id() {
        let mut d = Demux {
            map: Some(AudioMap::Pcm(0x102)),
            ..Default::default()
        };
        let samples = [0; 16];
        let data = pcm_data(true, false, &samples);
        let mut ts = packet(0, true, &data);
        ts[188 - data.len() - 6] = 0xe0;
        let mut unrelated = ts;
        unrelated[2] = 1;
        d.push(&unrelated, |_, _, _| panic!("unrelated PID"));
        assert!(!d.mapped_packet_seen);
        let mut protected = ts;
        protected[3] |= 0x80;
        d.push(&protected, |_, _, _| panic!("protected audio"));
        assert!(d.mapped_packet_seen);
        assert!(!d.configured);
        let mut frame = None;
        d.push(&ts, |kind, bytes, _| frame = Some((kind, bytes.to_vec())));
        assert_eq!(frame, Some((Encoding::Pcm, samples.to_vec())));
    }

    #[test]
    fn native_pcm_handles_private_pes_fragmentation_and_repeated_units() {
        let mut demux = Demux::default();
        let samples = [0xff, 0xf1, 0x4c, 0x80, 0x56, 0xe0, 2, 3];
        let mut data = pcm_data(true, true, &samples);
        data.extend(pcm_data(false, false, &samples));
        let mut start = packet(1, true, &data[..1]);
        start[181] = 0xbd;
        start[183] = (data.len() + 3) as u8;
        let mut count = 0;
        let mut emit = |kind, b: &[u8], _| {
            assert_eq!(kind, Encoding::Pcm);
            assert_eq!(b, samples);
            count += 1;
        };
        demux.push(&start, &mut emit);
        demux.push(&packet(2, false, &data[1..24]), &mut emit);
        demux.push(&packet(3, false, &data[24..]), &mut emit);
        demux.push(&packet(3, false, &data[24..]), &mut emit);
        assert_eq!(count, 2);
    }

    #[test]
    fn aac_uses_the_program_map_pid_even_when_the_pes_uses_a_private_id() {
        let mut demux = Demux {
            map: Some(AudioMap::Aac(0x102)),
            ..Default::default()
        };
        let mut audio = packet(0, true, &ADTS);
        audio[1] = (audio[1] & 0xe0) | 1;
        audio[2] = 2;
        audio[188 - ADTS.len() - 6] = 0xbd;
        let mut unrelated = audio;
        unrelated[2] = 3;
        demux.push(&unrelated, |_, _, _| panic!("unrelated PID"));
        let mut frame = None;
        demux.push(&audio, |kind, bytes, _| {
            frame = Some((kind, bytes.to_vec()))
        });
        assert_eq!(frame, Some((Encoding::Aac(Aac::Adts), ADTS.to_vec())));
    }

    #[test]
    fn native_pcm_rejects_missing_config_bad_lengths_and_unsupported_formats() {
        let base = pcm_data(true, true, &[0; 16]);
        for n in 0..base.len() {
            assert!(matches!(
                pcm_unit(&base[..n], &mut false),
                PcmParse::Partial
            ));
        }
        for idx in [0, 1, 2, 6, 7, 8, 12, 16, 20, 23, 32] {
            let mut invalid = base.clone();
            invalid[idx] ^= 1 << if idx == 1 { 5 } else { 0 };
            assert!(
                matches!(pcm_unit(&invalid, &mut false), PcmParse::Invalid),
                "{idx}"
            );
        }
        let bare = pcm_data(false, false, &[0; 8]);
        assert!(matches!(pcm_unit(&bare, &mut false), PcmParse::Invalid));
        let mut d = Demux::default();
        let mut count = 0;
        let mut emit = |k, _: &[u8], _| {
            assert_eq!(k, Encoding::Pcm);
            count += 1;
        };
        d.push(&packet(1, true, &base), &mut emit);
        d.push(&packet(2, true, &bare), &mut emit);
        let mut bad_rate = base;
        bad_rate[11] = 0;
        d.push(&packet(3, true, &bad_rate), &mut emit);
        d.push(&packet(4, true, &bare), &mut emit);
        assert_eq!(count, 2);
    }

    #[test]
    fn loss_and_unsupported_audio_are_not_played() {
        let mut demux = Demux::default();
        let skip = |_, _: &[u8], _| panic!("invalid audio was accepted");
        demux.push(&packet(1, true, &ADTS[..6]), skip);
        demux.drop_partial();
        demux.push(&packet(2, true, &ADTS[6..]), skip);
        let mut mono = ADTS.to_vec();
        mono[3] = 0x40;
        demux.push(&packet(3, true, &mono), skip);
        let mut broken = packet(4, true, ADTS);
        broken[4] = 255;
        demux.push(&broken, skip);
        let mut scrambled = packet(5, true, ADTS);
        scrambled[3] |= 0x80;
        demux.push(&scrambled, skip);
    }
    #[test]
    fn focus_is_scoped_and_unlock_drops_old_audio() {
        let screen = Screen { session: 9, id: 2 };
        let msg = AudioFocusMsg {
            session_id: Some(9),
            screen_id: Some(2),
            muted: Some(true),
            ..Default::default()
        };
        assert_eq!(focus(screen, &msg.encode_to_vec()), Some(true));
        for other in [Screen { session: 8, id: 2 }, Screen { session: 9, id: 0 }] {
            assert_eq!(focus(other, &msg.encode_to_vec()), None);
        }
        let resume = AudioFocusMsg {
            muted: None,
            focus_gain: Some(1),
            ..msg
        };
        assert_eq!(focus(screen, &resume.encode_to_vec()), Some(false));
        assert_eq!(focus(Screen { session: 0, id: 0 }, &[]), None);
        let gate = Gate::default();
        let before = gate.epoch();
        gate.pause(true);
        gate.pause(true);
        assert_eq!(gate.epoch() & 1, 1);
        gate.pause(false);
        assert_ne!(gate.epoch(), before);
        assert_eq!(gate.epoch() & 1, 0);
    }
    #[test]
    fn one_output_per_phone_and_restore_active_window() {
        let at = Instant::now();
        let route = Route::default();
        assert!(route.claim(2, at));
        assert!(!route.claim(3, at));
        assert!(route.claim(0, at));
        assert!(!route.claim(2, at));
        route.release(0);
        assert!(route.claim(2, at));
        assert!(route.claim(3, at + Duration::from_secs(1)));
    }

    #[test]
    fn announced_wfd_audio_without_samples_keeps_the_fallback_available() {
        let route = Route::default();
        assert!(!route.has_wfd_audio());
        let mut map = [0xff; 188];
        map[..4].copy_from_slice(&[0x47, 0x40, 0x64, 0x10]);
        let pmt = [
            0, 2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 0, 0x1b, 0xe1, 1, 0xf0, 0, 0x0f, 0xe1,
            2, 0xf0, 0, 0, 0, 0, 0,
        ];
        map[4..4 + pmt.len()].copy_from_slice(&pmt);
        let mut first = Track::new(0, route.clone(), Gate::default());
        first.push(&map);
        assert!(matches!(first.parser.map, Some(AudioMap::Aac(0x102))));
        assert!(!route.has_wfd_audio());
        assert!(route.claim(0, Instant::now()));
        assert!(!route.has_wfd_audio());
        assert!(!route.rendered(0, &[0; 4096]));
        assert!(!route.has_wfd_audio());
        assert!(route.rendered(0, &[0, 128, 0, 0]));
        assert!(route.has_wfd_audio());
        drop(first);
        assert!(!route.has_wfd_audio());
    }

    #[test]
    fn delayed_pcm_from_previous_owner_does_not_block_fallback() {
        let route = Route::default();
        let signal = [20, 0, 0, 0];
        assert!(route.claim(2, Instant::now()));
        assert!(route.rendered(2, &signal));
        assert!(route.claim(0, Instant::now()));
        assert!(!route.rendered(2, &signal));
        assert!(!route.has_wfd_audio());
        assert!(route.rendered(0, &signal));
        route.miplay(true);
        assert!(!route.rendered(0, &signal));
        route.miplay(false);
        assert!(!route.has_wfd_audio());
    }

    #[test]
    fn independent_audio_survives_opening_and_closing_cast_windows() {
        let route = Route::default();
        let at = Instant::now();
        assert!(route.claim(0, at));
        route.miplay(true);
        assert!(!route.owns(0));
        route.release(0);
        assert!(!route.claim(0, at));
        assert!(!route.claim(2, at));
        route.miplay(false);
        assert!(route.claim(2, at));
    }
    #[test]
    fn video_clock_tolerates_wrap_and_restart() {
        let at = Instant::now();
        assert_eq!(
            presentation(Some((PTS_MASK - 449, at)), Some(450), at),
            at + Duration::from_millis(10)
        );
        assert_eq!(presentation(Some((1, at)), Some(1_000_000), at), at);
    }
    #[test]
    #[ignore = "set HC_WFD_SILENCE to a 1s 48kHz stereo AAC and H.264 MPEG-TS fixture"]
    fn local_transport_stream() {
        let data = std::fs::read(std::env::var_os("HC_WFD_SILENCE").unwrap()).unwrap();
        let mut video = super::super::ts::Video::default();
        let mut audio = Demux::default();
        let mut decoder = Decoder::new(Aac::Adts).unwrap();
        let (mut samples, mut pictures) = (0, 0);
        for packet in data.as_chunks::<188>().0 {
            video.push(packet, |_| {
                pictures += 1;
                true
            });
            audio.push(packet, |kind, frame, _| {
                assert_eq!(kind, Encoding::Aac(Aac::Adts));
                decoder
                    .decode(frame, |pcm| {
                        samples += pcm.len() / 4;
                        Ok(())
                    })
                    .unwrap();
            });
        }
        assert!(
            pictures >= 20 && (44000..52000).contains(&samples),
            "{pictures} video frames, {samples} audio samples"
        );
    }
}
