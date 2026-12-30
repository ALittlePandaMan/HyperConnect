//! One phone can open two separate control connections. Commands must travel
//! on the connection where the phone installed its media callback. The media
//! stream itself can belong to the other connection.
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Action {
    Start,
    Stop,
}

#[derive(Debug, PartialEq, Eq, Default)]
enum Projection {
    #[default]
    Idle,
    Queued,
    Waiting(Instant),
    Active,
    Releasing,
}

#[derive(Default)]
pub(crate) struct Routing {
    // Most recent callback registration comes last.
    callbacks: Vec<u64>,
    stream: Option<u64>,
    cast: Projection,
    rendered: bool,
}

impl Routing {
    pub fn register(&mut self, id: u64) {
        self.callbacks.retain(|&peer| peer != id);
        self.callbacks.push(id);
    }

    pub fn request(&mut self) -> Option<bool> {
        if self.stream.is_some() {
            return Some(false);
        }
        if self.callbacks.is_empty() || self.cast == Projection::Releasing {
            return None;
        }
        if self.cast == Projection::Idle {
            self.cast = Projection::Queued;
        }
        Some(true)
    }

    pub fn release(&mut self, now: Instant) -> bool {
        match self.cast {
            Projection::Queued => self.cast = Projection::Idle,
            Projection::Waiting(deadline) if now >= deadline => {
                self.cast = Projection::Idle;
                return false;
            }
            Projection::Waiting(_) | Projection::Active => self.cast = Projection::Releasing,
            _ => return false,
        }
        true
    }

    pub fn next(&mut self, id: u64, now: Instant) -> Option<Action> {
        if self.callbacks.last().copied().or(self.stream) != Some(id) {
            return None;
        }
        match self.cast {
            Projection::Queued => {
                self.cast = Projection::Waiting(now + Duration::from_secs(12));
                Some(Action::Start)
            }
            Projection::Releasing => {
                self.cast = Projection::Idle;
                Some(Action::Stop)
            }
            _ => None,
        }
    }

    pub fn opened(&mut self, id: u64, now: Instant) -> bool {
        if self.stream.is_some() {
            return false;
        }
        self.stream = Some(id);
        // An OPEN before our command was delivered, or long after it expired,
        // is manual. Never stop it when the last projection closes.
        self.cast = match self.cast {
            Projection::Waiting(deadline) if now < deadline => Projection::Active,
            Projection::Releasing => Projection::Releasing,
            _ => Projection::Idle,
        };
        true
    }

    pub fn submitted(&mut self, id: u64) {
        if self.stream == Some(id) {
            self.rendered = true;
        }
    }

    pub fn playing(&self) -> bool {
        self.rendered
    }

    pub fn disconnected(&mut self, id: u64) -> bool {
        self.callbacks.retain(|&peer| peer != id);
        if self.stream == Some(id) {
            self.stream = None;
            self.cast = Projection::Idle;
            self.rendered = false;
            return true;
        }
        if self.callbacks.is_empty() && self.stream.is_none() {
            self.cast = Projection::Idle;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_cast_preserves_existing_manual_stream() {
        let mut state = Routing::default();
        let now = Instant::now();
        state.register(3);
        assert!(state.opened(1, now));
        assert_eq!(state.request(), Some(false));
        assert!(!state.release(now));
        assert_eq!(state.next(3, now), None);
        assert!(!state.opened(4, now));
        state.submitted(1);
        assert!(!state.disconnected(4));
        assert!(state.playing());
        assert!(state.disconnected(1));
        assert!(!state.playing());
    }

    #[test]
    fn callback_and_stream_can_belong_to_different_sockets() {
        let mut state = Routing::default();
        let now = Instant::now();
        assert_eq!(state.request(), None);
        state.register(1);
        state.register(2);
        assert_eq!(state.request(), Some(true));
        assert_eq!(state.next(1, now), None);
        assert_eq!(state.next(2, now), Some(Action::Start));
        assert_eq!(state.next(2, now), None);
        assert!(state.opened(1, now));
        assert!(!state.disconnected(2));
        assert!(state.release(now));
        assert_eq!(state.next(1, now), Some(Action::Stop));
        assert_eq!(state.next(1, now), None);
        assert!(!state.release(now));
    }

    #[test]
    fn cancel_before_and_after_delivery_and_protect_late_manual_playback() {
        let mut state = Routing::default();
        let now = Instant::now();
        state.register(5);
        state.request();
        assert!(state.release(now));
        assert_eq!(state.next(5, now), None);
        state.request();
        assert_eq!(state.next(5, now), Some(Action::Start));
        assert!(state.release(now));
        assert_eq!(state.next(5, now), Some(Action::Stop));
        state.request();
        state.next(5, now);
        let later = now + Duration::from_secs(30);
        assert!(state.opened(1, later));
        assert!(!state.release(later));
        assert_eq!(state.next(5, later), None);
    }
}
