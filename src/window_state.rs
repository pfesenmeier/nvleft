use std::path::PathBuf;

use crate::config::config_dir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

fn path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("window.toml"))
}

impl WindowState {
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(path()?).ok()?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Option<Self> {
        let table: toml::Table = text.parse().ok()?;
        let int = |key: &str| table.get(key)?.as_integer();
        let state = Self {
            x: int("x")?.try_into().ok()?,
            y: int("y")?.try_into().ok()?,
            width: int("width")?.try_into().ok()?,
            height: int("height")?.try_into().ok()?,
            maximized: table.get("maximized")?.as_bool()?,
        };
        (state.width >= 100 && state.height >= 100).then_some(state)
    }

    pub fn save(&self) {
        let Some(path) = path() else { return };
        let text = format!(
            "# Written by nvright on exit: window position and size.\n\
             x = {}\ny = {}\nwidth = {}\nheight = {}\nmaximized = {}\n",
            self.x, self.y, self.width, self.height, self.maximized
        );
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        if let Err(err) = result {
            log::warn!("cannot save {}: {err}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_saved_state() {
        let s =
            WindowState::parse("x = -1200\ny = 40\nwidth = 1400\nheight = 900\nmaximized = true\n");
        assert_eq!(
            s,
            Some(WindowState {
                x: -1200,
                y: 40,
                width: 1400,
                height: 900,
                maximized: true
            })
        );
        assert_eq!(WindowState::parse("x = 1"), None);
        assert_eq!(
            WindowState::parse("x = 0\ny = 0\nwidth = 10\nheight = 10\nmaximized = false"),
            None
        );
    }
}
