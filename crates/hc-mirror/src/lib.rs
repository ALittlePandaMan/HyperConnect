//! Post-decode BGRA handoff and viewport mapping. No guessed phone wire format.
use std::sync::Mutex;
use thiserror::Error;
#[derive(Debug, Error, PartialEq)]
pub enum FrameError {
    #[error("invalid BGRA dimensions or stride")]
    InvalidFrame,
    #[error("inactive or stale display stream")]
    Inactive,
    #[error("media fragment missing or oversized")]
    Fragment,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Rotation {
    R0,
    R90,
    R180,
    R270,
}
/// Inverse aspect-fit transform, excluding the letterbox and pillarbox regions.
pub fn map_touch(
    window: (f32, f32),
    video: (u32, u32),
    rot: Rotation,
    mouse: (f32, f32),
) -> Option<(u32, u32)> {
    let (w, h) = window;
    let (vw, vh) = (video.0 as f32, video.1 as f32);
    if ![w, h, vw, vh].iter().all(|v| v.is_finite() && *v > 0.) {
        return None;
    }
    let (a, b) = match rot {
        Rotation::R90 | Rotation::R270 => (vh, vw),
        _ => (vw, vh),
    };
    let scale = (w / a).min(h / b);
    let x = ((mouse.0 - (w - a * scale) / 2.) / scale).floor();
    let y = ((mouse.1 - (h - b * scale) / 2.) / scale).floor();
    if !(0.0..a).contains(&x) || !(0.0..b).contains(&y) {
        return None;
    }
    let (x, y) = (x as u32, y as u32);
    Some(match rot {
        Rotation::R0 => (x, y),
        Rotation::R90 => (y, video.1 - 1 - x),
        Rotation::R180 => (video.0 - 1 - x, video.1 - 1 - y),
        Rotation::R270 => (video.0 - 1 - y, x),
    })
}
#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}
#[derive(Default)]
struct Slot {
    generation: u64,
    playing: bool,
    frame: Option<Frame>,
    skipped: u64,
}
#[derive(Default)]
pub struct LatestFrame(Mutex<Slot>);
impl LatestFrame {
    /// Called by the session owner only after authorization. Changing visibility
    /// also invalidates any decoder callbacks still in flight.
    pub fn reset(&self, playing: bool) -> u64 {
        let mut slot = self.0.lock().unwrap();
        slot.generation = slot.generation.wrapping_add(1);
        slot.playing = playing;
        slot.frame = None;
        slot.generation
    }
    pub fn publish(&self, generation: u64, frame: Frame) -> Result<(), FrameError> {
        if frame.width == 0
            || frame.height == 0
            || frame.width > 8192
            || frame.height > 8192
            || frame.bgra.len() != frame.width as usize * frame.height as usize * 4
        {
            return Err(FrameError::InvalidFrame);
        }
        let mut slot = self.0.lock().unwrap();
        if !slot.playing || generation != slot.generation {
            return Err(FrameError::Inactive);
        }
        if slot.frame.replace(frame).is_some() {
            slot.skipped += 1;
        }
        Ok(())
    }
    pub fn take(&self) -> Option<Frame> {
        self.0.lock().unwrap().frame.take()
    }
    pub fn skipped(&self) -> u64 {
        self.0.lock().unwrap().skipped
    }
}
/// Assemble one codec access unit after demultiplexing; reject gaps and bound memory.
#[derive(Default)]
pub struct AccessUnit {
    next: usize,
    pending: Vec<u8>,
}
impl AccessUnit {
    pub fn push(
        &mut self,
        index: usize,
        end: bool,
        bytes: &[u8],
    ) -> Result<Option<Vec<u8>>, FrameError> {
        if index == 0 {
            self.next = 0;
            self.pending.clear();
        }
        if index != self.next
            || bytes.is_empty()
            || self.pending.len().saturating_add(bytes.len()) > 8 * 1024 * 1024
        {
            *self = Self::default();
            return Err(FrameError::Fragment);
        }
        self.pending.extend_from_slice(bytes);
        self.next += 1;
        if end {
            self.next = 0;
            Ok(Some(std::mem::take(&mut self.pending)))
        } else {
            Ok(None)
        }
    }
}

#[cfg(windows)]
pub mod decoder;
#[cfg(windows)]
pub mod desktop;
pub mod wireless;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_generation_only() {
        let slot = LatestFrame::default();
        let id = slot.reset(true);
        let f = |c| Frame {
            width: 1,
            height: 1,
            bgra: vec![c; 4],
        };
        slot.publish(id, f(1)).unwrap();
        slot.publish(id, f(2)).unwrap();
        assert_eq!(slot.take().unwrap().bgra, vec![2; 4]);
        assert_eq!(slot.skipped(), 1);
        slot.reset(false);
        assert_eq!(slot.publish(id, f(3)), Err(FrameError::Inactive));
    }
    #[test]
    fn letterbox_and_rotation() {
        let map = |x| map_touch((300., 100.), (100, 200), Rotation::R90, (x, 99.));
        assert_eq!(map(49.), None);
        assert_eq!(map(50.), Some((99, 199)));
        assert_eq!(map(249.), Some((99, 0)));
        assert_eq!(map(250.), None);
    }
    #[test]
    fn drop_gap() {
        let mut decoder = AccessUnit::default();
        decoder.push(0, false, b"abc").unwrap();
        assert_eq!(decoder.push(2, true, b"def"), Err(FrameError::Fragment));
        assert_eq!(decoder.push(0, true, b"g").unwrap().unwrap(), b"g");
    }
}
