// Everything nvright does outside its own window: opening a URL in the
// browser, the Dock badge, drawing attention, recent files and the jump list,
// starting another window, and remembering the window's place in
// window.toml. `--hidden` means this run must not touch the desktop, and that
// rule lives here, in which adapter `new` picks, not at each call site.

use winit::event_loop::EventLoopProxy;
use winit::window::{UserAttentionType, Window};

use crate::app::UserEvent;
use crate::jumplist::{Recent, RecentEvent};
use crate::window_state::WindowState;

pub trait Desktop {
    // Opens a web or mailto link in the system's handler.
    fn open_url(&self, url: &str);
    // Shows Neovim's progress or error count on the Dock icon.
    fn set_badge(&self, errors: u64, percent: Option<u8>);
    // Bounces the Dock icon, or flashes the taskbar button, once.
    fn request_attention(&self, window: &Window);
    // Adds a file or folder to the recent items and the jump list.
    fn note_recent(&mut self, event: RecentEvent);
    // Drops recent items the user removed from the jump list.
    fn forget_recent(&mut self, removed: &[String]);
    // Starts another nvright window, in a WSL distro if one is given.
    fn spawn_window(&self, distro: &str);
    // The window's place saved by an earlier run, and saving it for the next.
    fn saved_place(&self) -> Option<WindowState>;
    fn save_place(&self, place: WindowState);
}

// The adapter for this run: the quiet one with `--hidden`.
pub fn new(hidden: bool, proxy: EventLoopProxy<UserEvent>) -> Box<dyn Desktop> {
    if hidden {
        Box::new(Quiet)
    } else {
        Box::new(Real {
            proxy,
            recent: None,
        })
    }
}

// Whether a new error count should draw attention: it rose while nvright
// isn't the focused app.
pub fn errors_want_attention(before: u64, now: u64, focused: bool) -> bool {
    now > before && !focused
}

pub struct Real {
    // For the jump list's answer, which comes from a worker thread.
    proxy: EventLoopProxy<UserEvent>,
    // Loaded on first use.
    recent: Option<Recent>,
}

impl Desktop for Real {
    fn open_url(&self, url: &str) {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            use windows::core::{HSTRING, w};
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
        #[cfg(not(windows))]
        {
            let opener = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            match std::process::Command::new(opener).arg(url).spawn() {
                // Reaped, so it doesn't linger as a zombie until nvright exits.
                Ok(mut child) => {
                    std::thread::spawn(move || child.wait());
                }
                Err(err) => log::warn!("{opener} {url}: {err}"),
            }
        }
    }

    fn set_badge(&self, errors: u64, percent: Option<u8>) {
        crate::platform::set_badge(errors, percent);
    }

    fn request_attention(&self, window: &Window) {
        window.request_user_attention(Some(UserAttentionType::Informational));
    }

    fn note_recent(&mut self, event: RecentEvent) {
        let (RecentEvent::File(e) | RecentEvent::Dir(e)) = &event;
        crate::platform::note_recent(&e.path);
        let recent = self.recent.get_or_insert_with(Recent::load);
        if recent.add(event) {
            recent.save();
            let proxy = self.proxy.clone();
            recent.publish(move |removed| {
                if !removed.is_empty() {
                    let _ = proxy.send_event(UserEvent::JumpListRemoved(removed));
                }
            });
        }
    }

    fn forget_recent(&mut self, removed: &[String]) {
        if let Some(recent) = &mut self.recent
            && recent.forget(removed)
        {
            recent.save();
        }
    }

    fn spawn_window(&self, distro: &str) {
        crate::distros::spawn(distro);
    }

    fn saved_place(&self) -> Option<WindowState> {
        WindowState::load()
    }

    fn save_place(&self, place: WindowState) {
        place.save();
    }
}

// For `--hidden` (automated tests): logs what it would have done.
pub struct Quiet;

impl Desktop for Quiet {
    fn open_url(&self, url: &str) {
        log::info!("hidden, not opening {url}");
    }

    fn set_badge(&self, _errors: u64, _percent: Option<u8>) {}

    fn request_attention(&self, _window: &Window) {
        log::info!("hidden, not asking for attention");
    }

    fn note_recent(&mut self, _event: RecentEvent) {}

    fn forget_recent(&mut self, _removed: &[String]) {}

    fn spawn_window(&self, distro: &str) {
        log::info!("hidden, not opening a window in {distro:?}");
    }

    fn saved_place(&self) -> Option<WindowState> {
        None
    }

    fn save_place(&self, _place: WindowState) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rising_errors_want_attention_only_when_unfocused() {
        assert!(errors_want_attention(0, 1, false));
        assert!(errors_want_attention(2, 5, false));
        assert!(!errors_want_attention(3, 3, false));
        assert!(!errors_want_attention(3, 1, false));
        assert!(!errors_want_attention(0, 1, true));
    }
}
