// When to draw a frame while something animates. Frames are drawn on a flush
// from nvim and, while an animation runs, on vsync ticks; but a tick does not
// draw while a key is on its way to nvim (its flush will, soon) or right after
// a frame was presented.

use std::time::{Duration, Instant};

// How long a key may keep vsync frames back while nvim answers it.
const MAX_KEY_WAIT: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub struct Pacing {
    // Whether the last frame had an animation still running.
    pub animating: bool,
    // When the last key went to nvim, until its flush comes back.
    pub key_sent: Option<Instant>,
    // The display's refresh interval.
    pub refresh: Duration,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            animating: false,
            key_sent: None,
            refresh: Duration::from_micros(16_667),
        }
    }
}

impl Pacing {
    // Whether a vsync tick at `now` should draw an animation frame.
    pub fn frame_due(&self, now: Instant, last_present: Option<Instant>) -> bool {
        let key_pending = self
            .key_sent
            .is_some_and(|sent| now.saturating_duration_since(sent) < MAX_KEY_WAIT);
        let just_presented =
            last_present.is_some_and(|t| now.saturating_duration_since(t) < self.refresh / 2);
        self.animating && !key_pending && !just_presented
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_draw_only_while_animating_and_not_waiting() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut p = Pacing::default();
        assert!(!p.frame_due(now, None));
        p.animating = true;
        assert!(p.frame_due(now, None));
        assert!(!p.frame_due(now, Some(now - ms(2))));
        assert!(p.frame_due(now, Some(now - ms(10))));
        p.key_sent = Some(now - ms(10));
        assert!(!p.frame_due(now, None));
        p.key_sent = Some(now - ms(60));
        assert!(p.frame_due(now, None));
    }
}
