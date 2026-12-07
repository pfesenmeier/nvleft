use std::path::Path;

use anyhow::{Context, Result, bail};

use rmpv::Value;

use crate::config::{Config, Ime};
use crate::input::OptionAsAlt;
use crate::nvim::{Extension, NvimRequest};
use crate::renderer::raster::Antialias;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Number,
    Text,
    Path,
    Font,
    Choice(&'static [&'static str]),
}

// What has to happen after an option changes while nvright runs. Every live
// option also goes through `Renderer::apply_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    // Read only at startup.
    Restart,
    // Nothing more than `Renderer::apply_config`.
    Renderer,
    Font,
    Wallpaper,
    Blur,
    PanelWidth,
    Preview,
    Ime,
    Titlebar,
    Appearance,
    OptionAsAlt,
}

// One option, editable with `:Nvright`, in config.toml and on the command line.
pub struct Opt {
    pub name: &'static str,
    pub kind: Kind,
    pub effect: Effect,
    pub help: &'static str,
    get: fn(&Config) -> String,
    set: fn(&mut Config, &str) -> Result<()>,
    reset: fn(&mut Config, &Config),
}

impl Opt {
    pub fn live(&self) -> bool {
        self.effect != Effect::Restart
    }

    pub fn get(&self, config: &Config) -> String {
        (self.get)(config)
    }

    pub fn set(&self, config: &mut Config, value: &str) -> Result<()> {
        (self.set)(config, value).with_context(|| format!("invalid {}: {value}", self.name))
    }

    pub fn reset(&self, config: &mut Config) {
        (self.reset)(config, &Config::default())
    }
}

// opt!(name, kind, effect, help, field.path, parse, show): `parse` turns the
// text into the field's value, `show` turns a reference to it back into text.
macro_rules! opt {
    ($name:literal, $kind:expr, $effect:ident, $help:literal, $($field:ident).+, $parse:expr, $show:expr $(,)?) => {
        Opt {
            name: $name,
            kind: $kind,
            effect: Effect::$effect,
            help: $help,
            get: |c| ($show)(&c.$($field).+),
            set: |c, v| {
                c.$($field).+ = ($parse)(v)?;
                Ok(())
            },
            reset: |c, d| c.$($field).+ = d.$($field).+.clone(),
        }
    };
}

fn show<T: ToString>(v: &T) -> String {
    v.to_string()
}

fn show_opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map(T::to_string).unwrap_or_default()
}

fn text(v: &str) -> Result<String> {
    Ok(v.to_string())
}

fn some_text(v: &str) -> Result<Option<String>> {
    Ok(Some(v.to_string()))
}

pub fn parse_bool(v: &str) -> Result<bool> {
    Ok(match v {
        "true" | "on" | "yes" | "1" => true,
        "false" | "off" | "no" | "0" => false,
        _ => bail!("expected true or false"),
    })
}

fn ranged(v: &str, lo: f32, hi: f32) -> Result<f32> {
    v.parse()
        .ok()
        .filter(|n: &f32| (lo..=hi).contains(n))
        .with_context(|| format!("expected {lo}-{hi}"))
}

fn size(v: &str) -> Result<Option<f32>> {
    let n = v
        .parse()
        .ok()
        .filter(|s: &f32| *s > 0.0)
        .context("expected a size > 0")?;
    Ok(Some(n))
}

fn ms(v: &str) -> Result<u64> {
    v.parse()
        .ok()
        .filter(|ms| *ms <= 2000)
        .context("expected milliseconds, 0-2000")
}

const HINTING: &[&str] = &["none", "full"];
const ANTIALIAS: &[&str] = &["subpixel", "grayscale"];
const PRESENT_MODES: &[&str] = &["mailbox", "fifo", "fifo-relaxed", "immediate"];

fn parse_present_mode(v: &str) -> Result<Option<wgpu::PresentMode>> {
    Ok(Some(match v {
        "fifo" => wgpu::PresentMode::Fifo,
        "fifo-relaxed" => wgpu::PresentMode::FifoRelaxed,
        "mailbox" => wgpu::PresentMode::Mailbox,
        "immediate" => wgpu::PresentMode::Immediate,
        _ => bail!("expected one of {}", PRESENT_MODES.join(", ")),
    }))
}

fn show_present_mode(v: &Option<wgpu::PresentMode>) -> String {
    match v {
        None => String::new(),
        Some(wgpu::PresentMode::Fifo) => "fifo".into(),
        Some(wgpu::PresentMode::FifoRelaxed) => "fifo-relaxed".into(),
        Some(wgpu::PresentMode::Mailbox) => "mailbox".into(),
        Some(wgpu::PresentMode::Immediate) => "immediate".into(),
        Some(other) => format!("{other:?}"),
    }
}

pub const OPTIONS: &[Opt] = &[
    opt!(
        "font",
        Kind::Font,
        Font,
        "font family, empty = from guifont",
        font,
        some_text,
        show_opt
    ),
    opt!(
        "font-size",
        Kind::Number,
        Font,
        "points, empty = from guifont",
        font_size,
        size,
        show_opt
    ),
    opt!(
        "font-weight",
        Kind::Number,
        Font,
        "100-900",
        font_weight,
        |v: &str| -> Result<Option<u16>> {
            let w: u16 = v
                .parse()
                .ok()
                .filter(|w| (100..=900).contains(w))
                .context("expected 100-900")?;
            Ok(Some(w))
        },
        show_opt,
    ),
    opt!(
        "hinting",
        Kind::Choice(HINTING),
        Font,
        "glyph hinting",
        hinting,
        |v| match v {
            "full" => Ok(true),
            "none" => Ok(false),
            _ => bail!("expected none or full"),
        },
        |h: &bool| HINTING[*h as usize].to_string(),
    ),
    opt!(
        "cursor-animation",
        Kind::Number,
        Renderer,
        "ms, 0 = off",
        cursor_animation_ms,
        ms,
        show
    ),
    opt!(
        "cursor-trail",
        Kind::Number,
        Renderer,
        "0-1",
        cursor_trail,
        |v| ranged(v, 0.0, 1.0),
        show
    ),
    opt!(
        "scroll-animation",
        Kind::Number,
        Renderer,
        "ms, 0 = off",
        scroll_animation_ms,
        ms,
        show
    ),
    opt!(
        "text-fade",
        Kind::Number,
        Renderer,
        "fade-in of typed text, ms",
        text_fade_ms,
        ms,
        show
    ),
    opt!(
        "text-slide",
        Kind::Number,
        Renderer,
        "text sliding right when typing mid-line, ms",
        text_slide_ms,
        ms,
        show,
    ),
    opt!(
        "float-animation",
        Kind::Number,
        Renderer,
        "floats fading in, ms",
        float_animation_ms,
        ms,
        show
    ),
    opt!(
        "floating-shadow",
        Kind::Bool,
        Renderer,
        "shadow under floats",
        floating_shadow,
        parse_bool,
        show
    ),
    opt!(
        "backdrop",
        Kind::Number,
        Renderer,
        "dimming behind a focused float, 0-1",
        backdrop,
        |v| ranged(v, 0.0, 1.0),
        show,
    ),
    opt!(
        "background-image",
        Kind::Path,
        Wallpaper,
        "image under the text, empty = none",
        background_image,
        some_text,
        show_opt,
    ),
    opt!(
        "background-image-opacity",
        Kind::Number,
        Renderer,
        "0-1",
        background_image_opacity,
        |v| ranged(v, 0.0, 1.0),
        show,
    ),
    opt!(
        "blur",
        Kind::Bool,
        Blur,
        "acrylic behind the window, needs opacity < 1",
        blur,
        parse_bool,
        show
    ),
    opt!(
        "opacity",
        Kind::Number,
        Restart,
        "of the default background, 0.1-1",
        opacity,
        |v| ranged(v, 0.1, 1.0),
        show,
    ),
    opt!(
        "antialias",
        Kind::Choice(ANTIALIAS),
        Restart,
        "text antialiasing",
        antialias,
        |v| match v {
            "subpixel" => Ok(Antialias::Subpixel),
            "grayscale" => Ok(Antialias::Grayscale),
            _ => bail!("expected subpixel or grayscale"),
        },
        |a: &Antialias| match a {
            Antialias::Subpixel => "subpixel".to_string(),
            Antialias::Grayscale => "grayscale".to_string(),
        },
    ),
    opt!(
        "present-mode",
        Kind::Choice(PRESENT_MODES),
        Restart,
        "empty = mailbox if available",
        present_mode,
        parse_present_mode,
        show_present_mode,
    ),
    opt!(
        "multigrid",
        Kind::Bool,
        Restart,
        "ext_multigrid",
        multigrid,
        parse_bool,
        show
    ),
    opt!(
        "ui-img",
        Kind::Bool,
        Restart,
        "images from vim.ui.img, Neovim 0.13+",
        ui_img,
        parse_bool,
        show
    ),
    opt!(
        "multicursor",
        Kind::Bool,
        Restart,
        "Neovim 0.13 multicursors drawn as real cursors",
        multicursor,
        parse_bool,
        show,
    ),
    opt!(
        "preview-width",
        Kind::Number,
        PanelWidth,
        "markdown preview, 0.2-0.8",
        preview_width,
        |v| ranged(v, 0.2, 0.8),
        show,
    ),
    opt!(
        "preview-font",
        Kind::Font,
        Preview,
        "markdown preview font",
        preview_font,
        some_text,
        show_opt
    ),
    opt!(
        "preview-font-size",
        Kind::Number,
        Preview,
        "points, empty = the editor's",
        preview_font_size,
        size,
        show_opt,
    ),
    opt!(
        "markdown-hover",
        Kind::Bool,
        Preview,
        "LSP hover drawn as rendered Markdown",
        markdown_hover,
        parse_bool,
        show
    ),
    opt!(
        "ime",
        Kind::Choice(Ime::NAMES),
        Ime,
        "when an input method composes: insert, always, never",
        ime,
        |v| Ime::parse(v).context("expected insert, always or never"),
        |i: &Ime| i.name().to_string(),
    ),
    opt!(
        "system-background",
        Kind::Bool,
        Appearance,
        "'background' follows the system's light/dark mode",
        system_background,
        parse_bool,
        show,
    ),
    opt!(
        "font-smoothing",
        Kind::Bool,
        Restart,
        "macOS: the system's heavier text strokes (Core Text)",
        font_smoothing,
        parse_bool,
        show,
    ),
    opt!(
        "titlebar-colors",
        Kind::Bool,
        Titlebar,
        "macOS: title bar in the colorscheme's background",
        titlebar,
        parse_bool,
        show,
    ),
    opt!(
        "option-as-alt",
        Kind::Choice(OptionAsAlt::NAMES),
        OptionAsAlt,
        "macOS: Option keys that are Alt, the others type characters",
        option_as_alt,
        |v| OptionAsAlt::parse(v).context("expected both, left, right or none"),
        |o: &OptionAsAlt| o.name().to_string(),
    ),
    opt!(
        "shell",
        Kind::Text,
        Restart,
        "login shell nvim starts from",
        nvim.shell,
        some_text,
        show_opt
    ),
    opt!(
        "nvim",
        Kind::Text,
        Restart,
        "nvim to run, e.g. a nightly build",
        nvim.nvim,
        text,
        show
    ),
];

pub fn find(name: &str) -> Option<&'static Opt> {
    OPTIONS.iter().find(|o| o.name == name)
}

pub fn windows_path(distro: &str, path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/mnt/")
        && let Some((drive, rest)) = rest.split_once('/').or(Some((rest, "")))
        && drive.len() == 1
    {
        return format!(
            "{}:\\{}",
            drive.to_ascii_uppercase(),
            rest.replace('/', "\\")
        );
    }
    if path.starts_with('/') && !distro.is_empty() {
        return format!(r"\\wsl.localhost\{distro}{}", path.replace('/', "\\"));
    }
    path.to_string()
}

fn toml_value(kind: Kind, value: &str) -> String {
    match kind {
        Kind::Bool | Kind::Number => value.to_string(),
        _ if !value.contains(['\'', '\n']) => format!("'{value}'"),
        _ => format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
    }
}

pub fn update_toml(text: &str, key: &str, line: Option<&str>) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    let table_start = lines
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    let at = lines[..table_start].iter().position(|l| {
        l.trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    });
    match (at, line) {
        (Some(i), Some(line)) => lines[i] = line,
        (Some(i), None) => {
            lines.remove(i);
        }
        (None, Some(line)) => lines.insert(table_start, line),
        (None, None) => {}
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn save(file: &Path, opt: &Opt, value: &str) -> Result<()> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let line =
        (!value.is_empty()).then(|| format!("{} = {}", opt.name, toml_value(opt.kind, value)));
    let text = update_toml(&text, opt.name, line.as_deref());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))
}

// :Nvright, which lists and sets these options from Neovim.
pub const EXTENSION: Extension = Extension {
    name: ":Nvright",
    lua: LUA,
    requests: &["nvright_settings", "nvright_set"],
    decode_request: |name, args| {
        let arg = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(NvimRequest::Settings(match name {
            "nvright_settings" => SettingsRequest::List,
            _ => SettingsRequest::Set {
                name: arg(0),
                value: arg(1),
                distro: arg(2),
            },
        }))
    },
    ..Extension::NONE
};

#[derive(Debug, PartialEq)]
pub enum SettingsRequest {
    List,
    Set {
        name: String,
        value: String,
        distro: String,
    },
}

const LUA: &str = r#"
local function list()
  local ok, l = rpc_request('nvright_settings')
  return ok and l or {}
end
local function find(name)
  for _, o in ipairs(list()) do
    if o.name == name then
      return o
    end
  end
end
local function set(name, value)
  local o = find(name)
  if o and o.kind == 'path' and value ~= '' and not value:match('^%a:[\\/]') and not value:match('^\\\\') then
    value = vim.fn.fnamemodify(vim.fn.expand(value), ':p')
  end
  local ok, res = rpc_request('nvright_set', name, value, vim.env.WSL_DISTRO_NAME or '')
  if not ok then
    return vim.notify('nvright: ' .. tostring(res), vim.log.levels.ERROR)
  end
  vim.notify('nvright: ' .. res[2], res[1] and vim.log.levels.INFO or vim.log.levels.ERROR)
end
local function ask(o)
  if o.kind == 'bool' then
    return set(o.name, o.value == 'true' and 'false' or 'true')
  end
  if o.choices then
    return vim.ui.select(o.choices, { prompt = o.name }, function(c)
      if c then
        set(o.name, c)
      end
    end)
  end
  vim.ui.input({ prompt = o.name .. ': ', default = o.value, completion = o.kind == 'path' and 'file' or nil }, function(v)
    if v then
      set(o.name, vim.trim(v))
    end
  end)
end
_G.nvright_settings = function()
  local items = list()
  vim.ui.select(items, {
    prompt = 'nvright',
    format_item = function(o)
      local v = o.value == '' and '-' or o.value
      if vim.fn.strchars(v) > 14 then
        v = '…' .. vim.fn.strcharpart(v, vim.fn.strchars(v) - 13)
      end
      return string.format('%-25s %-14s %s%s', o.name, v, o.help, o.live and '' or ' (restart)')
    end,
  }, function(o)
    if o then
      ask(o)
    end
  end)
end
vim.api.nvim_create_user_command('Nvright', function(c)
  local name, value = c.args:match('^(%S+)%s*(.-)%s*$')
  if not name then
    return _G.nvright_settings()
  end
  if value ~= '' then
    return set(name, value)
  end
  local o = find(name)
  if not o then
    return vim.notify('nvright: unknown option ' .. name, vim.log.levels.ERROR)
  end
  ask(o)
end, {
  nargs = '*',
  desc = 'nvright: settings',
  complete = function(lead, line)
    local before = line:sub(1, #line - #lead)
    local name = before:match('^%S+%s+(%S+)%s+$')
    if not name then
      return vim.tbl_filter(function(n)
        return vim.startswith(n, lead)
      end, vim.tbl_map(function(o)
        return o.name
      end, list()))
    end
    local o = find(name)
    if not o then
      return {}
    end
    if o.kind == 'path' then
      return vim.fn.getcompletion(lead, 'file')
    end
    local choices = o.kind == 'bool' and { 'true', 'false' } or o.choices or {}
    return vim.tbl_filter(function(c)
      return vim.startswith(c, lead) and not c:find(' ')
    end, choices)
  end,
})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_requests() {
        let decode = |name, args| match (EXTENSION.decode_request)(name, args) {
            Some(NvimRequest::Settings(request)) => request,
            other => panic!("{other:?}"),
        };
        assert_eq!(decode("nvright_settings", vec![]), SettingsRequest::List);
        assert_eq!(
            decode(
                "nvright_set",
                vec!["blur".into(), "true".into(), "Ubuntu".into()]
            ),
            SettingsRequest::Set {
                name: "blur".into(),
                value: "true".into(),
                distro: "Ubuntu".into(),
            }
        );
    }

    #[test]
    fn toml_lines() {
        let text = "# fade\ntext-fade = 0\nshell = \"/bin/zsh\"\n";
        assert_eq!(
            update_toml(text, "text-fade", Some("text-fade = 120")),
            "# fade\ntext-fade = 120\nshell = \"/bin/zsh\"\n"
        );
        assert_eq!(
            update_toml(text, "text-fade", None),
            "# fade\nshell = \"/bin/zsh\"\n"
        );
        assert_eq!(
            update_toml(text, "blur", Some("blur = true")),
            "# fade\ntext-fade = 0\nshell = \"/bin/zsh\"\nblur = true\n"
        );
        assert_eq!(
            update_toml("", "blur", Some("blur = true")),
            "blur = true\n"
        );
        assert_eq!(
            update_toml("text-fade-x = 1\n", "text-fade", Some("text-fade = 2")),
            "text-fade-x = 1\ntext-fade = 2\n"
        );
    }

    #[test]
    fn values() {
        assert_eq!(toml_value(Kind::Path, r"C:\me\a.jpg"), r"'C:\me\a.jpg'");
        assert_eq!(toml_value(Kind::Text, "it's"), "\"it's\"");
        assert_eq!(toml_value(Kind::Number, "0.2"), "0.2");
    }

    #[test]
    fn paths() {
        assert_eq!(
            windows_path("arch", "/mnt/c/Users/me/a.jpg"),
            r"C:\Users\me\a.jpg"
        );
        assert_eq!(
            windows_path("arch", "/home/me/a.png"),
            r"\\wsl.localhost\arch\home\me\a.png"
        );
        assert_eq!(windows_path("arch", r"D:\x.png"), r"D:\x.png");
        assert_eq!(windows_path("", "/home/me/a.png"), "/home/me/a.png");
    }

    // A value `opt` accepts that isn't its default.
    fn sample(opt: &Opt, default: &str) -> String {
        let candidates: Vec<String> = match opt.kind {
            Kind::Bool => vec![(default != "true").to_string()],
            Kind::Choice(c) => c.iter().map(|s| s.to_string()).collect(),
            Kind::Number => ["0.5", "500", "1"].map(String::from).to_vec(),
            Kind::Text | Kind::Path | Kind::Font => vec!["some thing".into()],
        };
        candidates
            .into_iter()
            .find(|v| v != default && opt.set(&mut Config::default(), v).is_ok())
            .unwrap_or_else(|| panic!("{}: no sample value", opt.name))
    }

    #[test]
    fn every_option_round_trips() {
        let default = Config::default();
        for o in OPTIONS {
            let name = o.name;
            assert_eq!(
                find(name).map(|f| f.name),
                Some(name),
                "{name} is listed twice"
            );
            let before = o.get(&default);
            let value = sample(o, &before);

            // :Nvright set
            let mut c = Config::default();
            c.set(name, &value).unwrap_or_else(|e| panic!("{e:#}"));
            assert_eq!(o.get(&c), value, "{name}");

            // config.toml, written as :Nvright saves it
            let line = format!("{name} = {}", toml_value(o.kind, &value));
            let mut from_file = Config::default();
            from_file
                .apply_file(&line)
                .unwrap_or_else(|e| panic!("{line}: {e:#}"));
            assert_eq!(o.get(&from_file), value, "{line}");

            // :Nvright set <name> with an empty value
            o.reset(&mut c);
            assert_eq!(o.get(&c), before, "{name} reset");
        }
    }

    #[test]
    fn rejects_bad_values() {
        let mut c = Config::default();
        for (name, value) in [
            ("ui-img", "maybe"),
            ("font-weight", "50"),
            ("cursor-trail", "2"),
            ("hinting", "some"),
            ("cursor-animation", "5000"),
        ] {
            assert!(c.set(name, value).is_err(), "{name} = {value}");
        }
        assert!(c.set("no-such-option", "1").is_err());
    }
}
