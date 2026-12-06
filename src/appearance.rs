// The system's light or dark mode, for Neovim: g:nvright_appearance, a
// `User NvrightAppearance` event when it changes, and 'background' with the
// `system-background` setting.

use winit::window::Theme;

pub fn name(theme: Theme) -> &'static str {
    match theme {
        Theme::Light => "light",
        Theme::Dark => "dark",
    }
}

// The mode at startup, before there is a window to ask.
pub fn system() -> Option<Theme> {
    #[cfg(target_os = "macos")]
    return macos();
    #[cfg(windows)]
    return windows();
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}

#[cfg(target_os = "macos")]
fn macos() -> Option<Theme> {
    use objc2_foundation::{NSUserDefaults, ns_string};
    // Only set in dark mode.
    let style = unsafe {
        NSUserDefaults::standardUserDefaults().stringForKey(ns_string!("AppleInterfaceStyle"))
    };
    Some(match style {
        Some(s) if s.to_string().eq_ignore_ascii_case("dark") => Theme::Dark,
        _ => Theme::Light,
    })
}

#[cfg(windows)]
fn windows() -> Option<Theme> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut light = 0u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    Some(if light == 0 {
        Theme::Dark
    } else {
        Theme::Light
    })
}

// Vim script for --cmd, before the user's config, so a colorscheme chosen
// there can look at it.
pub fn startup_cmd(theme: Theme, set_background: bool) -> String {
    let name = name(theme);
    let mut cmd = format!("let g:nvright_appearance = '{name}'");
    if set_background {
        cmd.push_str(&format!(" | set background={name}"));
    }
    cmd
}

// Run on a change, with the mode's name and whether to set 'background'.
pub const CHANGED: &str = r#"
local mode, set_background = ...
vim.g.nvright_appearance = mode
if set_background and vim.o.background ~= mode then
  vim.o.background = mode
end
vim.api.nvim_exec_autocmds('User', {
  pattern = 'NvrightAppearance',
  modeline = false,
  data = { appearance = mode },
})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_cmd_sets_background_when_asked() {
        assert_eq!(
            startup_cmd(Theme::Dark, false),
            "let g:nvright_appearance = 'dark'"
        );
        assert_eq!(
            startup_cmd(Theme::Light, true),
            "let g:nvright_appearance = 'light' | set background=light"
        );
    }
}
