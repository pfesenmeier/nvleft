// Everything that differs between Windows, macOS and the rest, behind one set
// of functions that exist on every OS. The `cfg`s live here; callers don't
// branch on the OS. Rules that decide what to do (the title bar colour, the
// badge text) are plain functions, so their tests run on any OS; only the
// system calls they feed are per OS.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use winit::event_loop::{EventLoop, EventLoopBuilder};
use winit::window::{Window, WindowAttributes};

use crate::app::UserEvent;
use crate::config::Config;
use crate::window_state::WindowState;

// The family for the preview panel's text when none is configured.
pub const PREVIEW_FONT: Option<&str> = if cfg!(windows) {
    Some("Segoe UI")
} else if cfg!(target_os = "macos") {
    Some("Helvetica Neue")
} else {
    None
};

// macOS sends no redraw events to a hidden window, so waiting for the first
// frame before showing it would keep it hidden forever.
pub const SHOW_BEFORE_FIRST_FRAME: bool = cfg!(target_os = "macos");

// Hands over to a background copy of this process when started from a
// terminal; true means this one should exit. macOS only.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn detach(config: &Config, child: bool) -> anyhow::Result<bool> {
    #[cfg(target_os = "macos")]
    if !child {
        return macos::detach(config);
    }
    Ok(false)
}

#[cfg_attr(not(windows), allow(unused_variables))]
pub fn configure_event_loop(builder: &mut EventLoopBuilder<UserEvent>, config: &Config) {
    #[cfg(windows)]
    if config.hidden {
        crate::snapshot::install(builder);
    }
    // winit's default menu quits with Cmd+Q right away, unsaved buffers or not.
    // Without it Cmd+Q reaches the window and asks Neovim with `:confirm qa`.
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
    }
}

// Call after the event loop is built and before it runs.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_variables))]
pub fn install(event_loop: &EventLoop<UserEvent>) {
    #[cfg(windows)]
    crate::snapshot::set_proxy(event_loop.create_proxy());
    #[cfg(target_os = "macos")]
    macos::install(event_loop.create_proxy());
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_variables))]
pub fn window_attributes(attrs: WindowAttributes, config: &Config) -> WindowAttributes {
    #[cfg(windows)]
    return windows::window_attributes(attrs, config.hidden, config.opacity);
    #[cfg(target_os = "macos")]
    return macos::window_attributes(attrs, config.opacity, config.option_as_alt);
    #[cfg(not(any(windows, target_os = "macos")))]
    attrs
}

// Once the window exists: the menu bar on macOS.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn window_created(config: &Config) {
    #[cfg(target_os = "macos")]
    if !config.hidden {
        macos::set_menu();
    }
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn set_option_as_alt(window: &Window, keys: crate::input::OptionAsAlt) {
    #[cfg(target_os = "macos")]
    macos::set_option_as_alt(window, keys);
}

// Hides a window that is on screen but not painted yet, without hiding it
// from the system. False when the OS can't, and the window stays as it was.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_cloaked(window: &Window, cloaked: bool) -> bool {
    #[cfg(windows)]
    return windows::set_cloaked(window, cloaked);
    #[cfg(not(windows))]
    false
}

pub fn set_blur(window: &Window, on: bool) {
    #[cfg(windows)]
    windows::set_blur(window, on);
    #[cfg(not(windows))]
    window.set_blur(on);
}

// The window's position and size to restore next time. Windows knows the
// normal (unmaximized) placement; elsewhere the last one seen is used.
#[cfg_attr(windows, allow(unused_variables))]
pub fn saved_geometry(window: &Window, last_seen: Option<WindowState>) -> Option<WindowState> {
    #[cfg(windows)]
    return windows::normal_placement(window);
    #[cfg(not(windows))]
    last_seen.map(|g| WindowState {
        maximized: window.is_maximized(),
        ..g
    })
}

// Whether Ctrl is held, for a file dropped on the window: Windows asks the
// keyboard, elsewhere the modifiers winit reported are used.
#[cfg_attr(windows, allow(unused_variables))]
pub fn ctrl_down(tracked: bool) -> bool {
    #[cfg(windows)]
    return windows::ctrl_down();
    #[cfg(not(windows))]
    tracked
}

// Adds a file or folder to the system's recent items.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn note_recent(path: &str) {
    #[cfg(target_os = "macos")]
    macos::note_recent(path);
}

// Shows Neovim's progress or error count on the Dock icon.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn set_badge(errors: u64, percent: Option<u8>) {
    #[cfg(target_os = "macos")]
    macos::set_badge(&badge_label(errors, percent));
}

// Paints the title bar in `rgb`, or gives it back to the system with None.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn set_titlebar(window: &Window, rgb: Option<u32>) {
    #[cfg(target_os = "macos")]
    macos::set_titlebar(window, rgb);
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn badge_label(errors: u64, percent: Option<u8>) -> String {
    match (percent, errors) {
        (Some(p), _) => format!("{p}%"),
        (None, 0) => String::new(),
        (None, n) => n.to_string(),
    }
}

pub struct TitlebarInputs {
    pub enabled: bool,
    pub opacity: f32,
    pub drawn: bool,
    pub background: u32,
    pub dark_mode: bool,
}

// The title bar takes Neovim's background when its text stays readable: a
// dark background in dark mode, a light one in light mode. Not before the
// first grid, nor through a see-through window.
pub fn titlebar_color(t: TitlebarInputs) -> Option<u32> {
    (t.enabled && t.opacity >= 1.0 && t.drawn && is_dark(t.background) == t.dark_mode)
        .then_some(t.background)
}

// Relative luminance below the middle grey.
fn is_dark(rgb: u32) -> bool {
    let c = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.0;
    0.2126 * c(16) + 0.7152 * c(8) + 0.0722 * c(0) < 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_shows_progress_then_errors() {
        assert_eq!(badge_label(3, Some(40)), "40%");
        assert_eq!(badge_label(3, None), "3");
        assert_eq!(badge_label(0, None), "");
    }

    #[test]
    fn dark_backgrounds() {
        assert!(is_dark(0x1e1e2e));
        assert!(!is_dark(0xeff1f5));
        assert!(is_dark(0x707070));
        assert!(!is_dark(0x909090));
    }

    fn inputs(background: u32, dark_mode: bool) -> TitlebarInputs {
        TitlebarInputs {
            enabled: true,
            opacity: 1.0,
            drawn: true,
            background,
            dark_mode,
        }
    }

    #[test]
    fn titlebar_matches_background_when_readable() {
        assert_eq!(titlebar_color(inputs(0x1e1e2e, true)), Some(0x1e1e2e));
        assert_eq!(titlebar_color(inputs(0xeff1f5, false)), Some(0xeff1f5));
        assert_eq!(titlebar_color(inputs(0x1e1e2e, false)), None);
        assert_eq!(titlebar_color(inputs(0xeff1f5, true)), None);
    }

    #[test]
    fn titlebar_stays_system_when_off_see_through_or_undrawn() {
        let off = TitlebarInputs {
            enabled: false,
            ..inputs(0x1e1e2e, true)
        };
        let see_through = TitlebarInputs {
            opacity: 0.9,
            ..inputs(0x1e1e2e, true)
        };
        let undrawn = TitlebarInputs {
            drawn: false,
            ..inputs(0x1e1e2e, true)
        };
        assert_eq!(titlebar_color(off), None);
        assert_eq!(titlebar_color(see_through), None);
        assert_eq!(titlebar_color(undrawn), None);
    }
}
