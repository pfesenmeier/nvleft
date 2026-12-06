use winit::event::Modifiers;
use winit::keyboard::{Key, ModifiersKeyState, ModifiersState, NamedKey};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
    // macOS: the held Option key types characters (é, ∆, ...) instead of acting as Alt.
    pub option_text: bool,
}

impl From<ModifiersState> for Mods {
    fn from(m: ModifiersState) -> Self {
        Self {
            ctrl: m.control_key(),
            shift: m.shift_key(),
            alt: m.alt_key(),
            logo: m.super_key(),
            option_text: false,
        }
    }
}

// Which Option keys act as Alt (Meta) on macOS. The others type characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionAsAlt {
    None,
    Left,
    Right,
    Both,
}

impl OptionAsAlt {
    pub const NAMES: &[&str] = &["both", "left", "right", "none"];

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "none" => Self::None,
            "left" => Self::Left,
            "right" => Self::Right,
            "both" => Self::Both,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Left => "left",
            Self::Right => "right",
            Self::Both => "both",
        }
    }
}

impl Mods {
    pub fn new(m: &Modifiers, option_as_alt: OptionAsAlt) -> Self {
        let mut mods = Self::from(m.state());
        if cfg!(target_os = "macos") && mods.alt {
            let left = m.lalt_state() == ModifiersKeyState::Pressed;
            let right = m.ralt_state() == ModifiersKeyState::Pressed;
            mods.option_text = match option_as_alt {
                OptionAsAlt::None => true,
                OptionAsAlt::Left => !left,
                OptionAsAlt::Right => !right,
                OptionAsAlt::Both => false,
            };
        }
        mods
    }

    // The modifier of GUI shortcuts (zoom, paste, preview, links): Cmd on macOS, Ctrl elsewhere.
    pub fn primary(self) -> bool {
        if cfg!(target_os = "macos") {
            self.logo
        } else {
            self.ctrl
        }
    }

    // Only the primary modifier, possibly with Shift.
    pub fn primary_only(self) -> bool {
        self.primary()
            && !self.alt
            && if cfg!(target_os = "macos") {
                !self.ctrl
            } else {
                !self.logo
            }
    }

    // Typed text that goes to Neovim as is, despite the modifiers held.
    fn types_text(self) -> bool {
        let altgr = self.ctrl && self.alt && !self.logo;
        let option = self.option_text && !self.ctrl && !self.logo;
        altgr || option || !(self.ctrl || self.alt || self.logo)
    }

    fn prefix(self, with_shift: bool) -> String {
        let mut p = String::new();
        if self.ctrl {
            p.push_str("C-");
        }
        if self.shift && with_shift {
            p.push_str("S-");
        }
        if self.alt {
            p.push_str("A-");
        }
        if self.logo {
            p.push_str("D-");
        }
        p
    }

    pub fn mouse(self) -> String {
        let mut m = String::new();
        if self.ctrl {
            m.push('C');
        }
        if self.shift {
            m.push('S');
        }
        if self.alt {
            m.push('A');
        }
        m
    }
}

pub fn translate(key: &Key, text: Option<&str>, mods: Mods) -> Option<String> {
    match key {
        Key::Named(NamedKey::Space) => Some(character(' ', Some(" "), mods)),
        Key::Named(named) => {
            let name = named_key(*named)?;
            Some(format!("<{}{name}>", mods.prefix(true)))
        }
        Key::Character(s) => {
            let c = s.chars().next()?;
            Some(character(c, text, mods))
        }
        Key::Unidentified(_) => {
            let text = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))?;
            mods.types_text().then(|| escape_text(text))
        }
        _ => None,
    }
}

fn character(key_char: char, text: Option<&str>, mods: Mods) -> String {
    let printable = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
    if let Some(text) = printable
        && mods.types_text()
    {
        return escape_text(text);
    }
    let prefix = mods.prefix(key_char == ' ');
    if prefix.is_empty() {
        return escape_text(key_char.encode_utf8(&mut [0; 4]));
    }
    let name = match key_char {
        '<' => "lt".to_string(),
        '\\' => "Bslash".to_string(),
        '|' => "Bar".to_string(),
        ' ' => "Space".to_string(),
        c => c.to_string(),
    };
    format!("<{prefix}{name}>")
}

pub fn escape_text(text: &str) -> String {
    text.replace('<', "<lt>")
}

fn named_key(key: NamedKey) -> Option<&'static str> {
    use NamedKey::*;
    Some(match key {
        Enter => "CR",
        Tab => "Tab",
        Backspace => "BS",
        Escape => "Esc",
        Delete => "Del",
        Insert => "Insert",
        Home => "Home",
        End => "End",
        PageUp => "PageUp",
        PageDown => "PageDown",
        ArrowUp => "Up",
        ArrowDown => "Down",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        F1 => "F1",
        F2 => "F2",
        F3 => "F3",
        F4 => "F4",
        F5 => "F5",
        F6 => "F6",
        F7 => "F7",
        F8 => "F8",
        F9 => "F9",
        F10 => "F10",
        F11 => "F11",
        F12 => "F12",
        F13 => "F13",
        F14 => "F14",
        F15 => "F15",
        F16 => "F16",
        F17 => "F17",
        F18 => "F18",
        F19 => "F19",
        F20 => "F20",
        F21 => "F21",
        F22 => "F22",
        F23 => "F23",
        F24 => "F24",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
        logo: false,
        option_text: false,
    };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const ALTGR: Mods = Mods {
        ctrl: true,
        alt: true,
        ..NONE
    };

    fn ch(c: &str) -> Key {
        Key::Character(c.into())
    }

    fn t(key: Key, text: Option<&str>, mods: Mods) -> Option<String> {
        translate(&key, text, mods)
    }

    #[test]
    fn plain_text() {
        assert_eq!(t(ch("a"), Some("a"), NONE).as_deref(), Some("a"));
        assert_eq!(t(ch("A"), Some("A"), SHIFT).as_deref(), Some("A"));
        assert_eq!(t(ch("è"), Some("è"), NONE).as_deref(), Some("è"));
        assert_eq!(t(ch("<"), Some("<"), NONE).as_deref(), Some("<lt>"));
        assert_eq!(
            t(Key::Named(NamedKey::Space), Some(" "), NONE).as_deref(),
            Some(" ")
        );
    }

    #[test]
    fn ctrl_and_alt() {
        assert_eq!(t(ch("x"), Some("\u{18}"), CTRL).as_deref(), Some("<C-x>"));
        assert_eq!(t(ch("x"), None, CTRL).as_deref(), Some("<C-x>"));
        assert_eq!(
            t(
                ch("X"),
                None,
                Mods {
                    shift: true,
                    ..CTRL
                }
            )
            .as_deref(),
            Some("<C-X>")
        );
        assert_eq!(t(ch("j"), Some("j"), ALT).as_deref(), Some("<A-j>"));
        assert_eq!(t(ch("<"), None, CTRL).as_deref(), Some("<C-lt>"));
        assert_eq!(
            t(Key::Named(NamedKey::Space), Some(" "), CTRL).as_deref(),
            Some("<C-Space>")
        );
        assert_eq!(
            t(Key::Named(NamedKey::Space), Some(" "), SHIFT).as_deref(),
            Some(" ")
        );
    }

    #[test]
    fn altgr_produces_text() {
        assert_eq!(t(ch("@"), Some("@"), ALTGR).as_deref(), Some("@"));
        assert_eq!(t(ch("["), Some("["), ALTGR).as_deref(), Some("["));
        assert_eq!(t(ch("a"), None, ALTGR).as_deref(), Some("<C-A-a>"));
    }

    #[test]
    fn option_types_text_on_macos() {
        let option = Mods {
            option_text: true,
            ..ALT
        };
        assert_eq!(t(ch("∆"), Some("∆"), option).as_deref(), Some("∆"));
        assert_eq!(t(ch("j"), Some("j"), ALT).as_deref(), Some("<A-j>"));
        let cmd = Mods {
            logo: true,
            ..option
        };
        assert_eq!(t(ch("j"), Some("j"), cmd).as_deref(), Some("<A-D-j>"));
    }

    #[test]
    fn cmd_keys() {
        let cmd = Mods { logo: true, ..NONE };
        assert_eq!(t(ch("s"), Some("s"), cmd).as_deref(), Some("<D-s>"));
        assert_eq!(
            t(ch("Z"), Some("Z"), Mods { shift: true, ..cmd }).as_deref(),
            Some("<D-Z>")
        );
    }

    #[test]
    fn option_as_alt_names() {
        for name in OptionAsAlt::NAMES {
            assert_eq!(OptionAsAlt::parse(name).unwrap().name(), *name);
        }
        assert_eq!(OptionAsAlt::parse("meta"), None);
    }

    #[test]
    fn unidentified_keys_use_their_text() {
        use winit::keyboard::NativeKey;
        let packet = Key::Unidentified(NativeKey::Windows(0xE7));
        assert_eq!(t(packet.clone(), Some(" "), NONE).as_deref(), Some(" "));
        assert_eq!(t(packet.clone(), Some("<"), NONE).as_deref(), Some("<lt>"));
        assert_eq!(t(packet.clone(), None, NONE), None);
        assert_eq!(t(packet, Some("x"), CTRL), None);
    }

    #[test]
    fn named_keys() {
        assert_eq!(
            t(Key::Named(NamedKey::Enter), Some("\r"), NONE).as_deref(),
            Some("<CR>")
        );
        assert_eq!(
            t(Key::Named(NamedKey::Tab), None, SHIFT).as_deref(),
            Some("<S-Tab>")
        );
        assert_eq!(
            t(Key::Named(NamedKey::ArrowLeft), None, CTRL).as_deref(),
            Some("<C-Left>")
        );
        assert_eq!(
            t(Key::Named(NamedKey::Escape), None, NONE).as_deref(),
            Some("<Esc>")
        );
        assert_eq!(
            t(Key::Named(NamedKey::F5), None, NONE).as_deref(),
            Some("<F5>")
        );
        assert_eq!(t(Key::Named(NamedKey::Shift), None, SHIFT), None);
    }
}
