// Whether the window has been shown yet. It starts hidden, or cloaked where
// the OS can draw a window without showing it, so that the first thing seen is
// a whole frame at the right size, not a blank window that then resizes.

use std::time::{Duration, Instant};

// Show the window after this long even without that frame.
const MAX_HIDDEN: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reveal {
    Hidden {
        since: Instant,
        // Shown to the OS but cloaked, rather than not shown at all.
        cloaked: bool,
    },
    Shown,
}

// How a frame stood when it was drawn, for deciding whether to show it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub presented: bool,
    // The surface is the window's size.
    pub sized: bool,
    // Neovim's grid is the size it was asked to be.
    pub settled: bool,
}

impl Frame {
    pub fn ready(&self) -> bool {
        self.presented && self.sized && self.settled
    }
}

impl Reveal {
    pub fn is_hidden(&self) -> bool {
        matches!(self, Self::Hidden { .. })
    }

    pub fn set_cloaked(&mut self, value: bool) {
        if let Self::Hidden { cloaked, .. } = self {
            *cloaked = value;
        }
    }

    // After a frame: whether to show the window now, and how long it was
    // hidden. Moves to `Shown` if so.
    pub fn after_frame(&mut self, frame: Frame, now: Instant) -> Option<Duration> {
        let Self::Hidden { since, .. } = *self else {
            return None;
        };
        let waited = now.saturating_duration_since(since);
        if !frame.ready() && waited < MAX_HIDDEN {
            return None;
        }
        *self = Self::Shown;
        Some(waited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_on_a_ready_frame_or_after_waiting_too_long() {
        let start = Instant::now();
        let hidden = Reveal::Hidden {
            since: start,
            cloaked: true,
        };
        let partial = Frame {
            presented: true,
            sized: true,
            settled: false,
        };
        let ready = Frame {
            settled: true,
            ..partial
        };
        let mut r = hidden;
        assert_eq!(r.after_frame(partial, start), None);
        assert!(r.is_hidden());
        assert_eq!(r.after_frame(ready, start), Some(Duration::ZERO));
        assert_eq!(r, Reveal::Shown);
        assert_eq!(r.after_frame(ready, start), None);
        let mut r = hidden;
        let late = start + MAX_HIDDEN;
        assert_eq!(r.after_frame(partial, late), Some(MAX_HIDDEN));
    }
}
