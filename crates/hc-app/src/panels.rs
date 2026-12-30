//! Reversible transitions for panels and hover effects.
use std::time::Instant;

#[derive(Default)]
pub(super) struct Transition {
    start: Option<Instant>,
    from: f32,
    to: f32,
}

impl Transition {
    pub fn set_target(&mut self, active: bool) {
        self.sample(active, Instant::now(), false);
    }

    pub fn progress(&self, window: &mut gpui::Window) -> f32 {
        let value = self.value(Instant::now());
        if value != self.to {
            window.request_animation_frame();
        }
        value
    }

    fn value(&self, now: Instant) -> f32 {
        let Some(start) = self.start else {
            return self.to;
        };
        let duration = 0.22 * (self.to - self.from).abs().sqrt();
        if duration == 0. {
            return self.to;
        }
        let t = (now.saturating_duration_since(start).as_secs_f32() / duration).min(1.);
        self.to + (self.from - self.to) * (1. - t).powi(3)
    }

    fn sample(&mut self, open: bool, now: Instant, first: bool) -> f32 {
        let to = if open { 1. } else { 0. };
        if first {
            self.to = to;
        } else if self.to != to {
            self.from = self.value(now);
            self.start = Some(now);
            self.to = to;
        }
        let value = self.value(now);
        if value == to {
            self.start = None;
        }
        value
    }
}

#[derive(Default)]
pub(super) struct Panels {
    initialized: bool,
    dock: Transition,
    drawer: Transition,
    assistant: Transition,
}

impl Panels {
    pub fn frame(
        &mut self,
        dock: bool,
        drawer: bool,
        assistant: bool,
        window: &mut gpui::Window,
    ) -> (f32, f32, f32) {
        let now = Instant::now();
        let first = !self.initialized;
        self.initialized = true;
        let frame = (
            self.dock.sample(dock, now, first),
            self.drawer.sample(drawer, now, first),
            self.assistant.sample(assistant, now, first),
        );
        if self.dock.start.is_some()
            || self.drawer.start.is_some()
            || self.assistant.start.is_some()
        {
            window.request_animation_frame();
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn no_startup_animation_and_no_jump_on_reversal() {
        let mut slide = Transition::default();
        let start = Instant::now();
        assert_eq!(slide.sample(true, start, true), 1.);
        assert_eq!(slide.sample(false, start, false), 1.);
        let mid = start + Duration::from_millis(85);
        let value = slide.sample(false, mid, false);
        assert!(value > 0. && value < 1.);
        assert!((slide.sample(true, mid, false) - value).abs() < 1e-6);
        assert_eq!(
            slide.sample(true, mid + Duration::from_millis(230), false),
            1.
        );
        assert!(slide.start.is_none());
    }
}
