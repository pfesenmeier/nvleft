use std::path::Path;

use anyhow::{Context, Result};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Number,
    Text,
    Path,
    Font,
    Choice(&'static [&'static str]),
}

pub struct Opt {
    pub name: &'static str,
    pub kind: Kind,
    pub live: bool,
    pub help: &'static str,
}

const fn opt(name: &'static str, kind: Kind, live: bool, help: &'static str) -> Opt {
    Opt { name, kind, live, help }
}

pub const OPTIONS: &[Opt] = &[
    opt("font", Kind::Font, true, "font family, empty = from guifont"),
    opt("font-size", Kind::Number, true, "points, empty = from guifont"),
    opt("font-weight", Kind::Number, true, "100-900"),
    opt("hinting", Kind::Choice(&["none", "full"]), true, "glyph hinting"),
    opt("cursor-animation", Kind::Number, true, "ms, 0 = off"),
    opt("cursor-trail", Kind::Number, true, "0-1"),
    opt("scroll-animation", Kind::Number, true, "ms, 0 = off"),
    opt("text-fade", Kind::Number, true, "fade-in of typed text, ms"),
    opt("text-slide", Kind::Number, true, "text sliding right when typing mid-line, ms"),
    opt("float-animation", Kind::Number, true, "floats fading in, ms"),
    opt("floating-shadow", Kind::Bool, true, "shadow under floats"),
    opt("backdrop", Kind::Number, true, "dimming behind a focused float, 0-1"),
    opt("background-image", Kind::Path, true, "image under the text, empty = none"),
    opt("background-image-opacity", Kind::Number, true, "0-1"),
    opt("blur", Kind::Bool, true, "acrylic behind the window, needs opacity < 1"),
    opt("opacity", Kind::Number, false, "of the default background, 0.1-1"),
    opt("antialias", Kind::Choice(&["subpixel", "grayscale"]), false, "text antialiasing"),
    opt(
        "present-mode",
        Kind::Choice(&["mailbox", "fifo", "fifo-relaxed", "immediate"]),
        false,
        "empty = mailbox if available",
    ),
    opt("multigrid", Kind::Bool, false, "ext_multigrid"),
    opt("ui-img", Kind::Bool, false, "images from vim.ui.img, Neovim 0.13+"),
    opt("multicursor", Kind::Bool, false, "Neovim 0.13 multicursors drawn as real cursors"),
    opt("preview-width", Kind::Number, true, "markdown preview, 0.2-0.8"),
    opt("preview-font", Kind::Font, true, "markdown preview font"),
    opt("preview-font-size", Kind::Number, true, "points, empty = the editor's"),
    opt(
        "ime",
        Kind::Choice(crate::config::Ime::NAMES),
        true,
        "when an input method composes: insert, always, never",
    ),
    opt(
        "system-background",
        Kind::Bool,
        true,
        "'background' follows the system's light/dark mode",
    ),
    opt(
        "font-smoothing",
        Kind::Bool,
        false,
        "macOS: the system's heavier text strokes (Core Text)",
    ),
    opt(
        "titlebar-colors",
        Kind::Bool,
        true,
        "macOS: title bar in the colorscheme's background",
    ),
    opt(
        "option-as-alt",
        Kind::Choice(crate::input::OptionAsAlt::NAMES),
        true,
        "macOS: Option keys that are Alt, the others type characters",
    ),
    opt("shell", Kind::Text, false, "login shell nvim starts from"),
    opt("nvim", Kind::Text, false, "nvim to run, e.g. a nightly build"),
];

pub fn find(name: &str) -> Option<&'static Opt> {
    OPTIONS.iter().find(|o| o.name == name)
}

pub fn windows_path(distro: &str, path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/mnt/")
        && let Some((drive, rest)) = rest.split_once('/').or(Some((rest, "")))
        && drive.len() == 1
    {
        return format!("{}:\\{}", drive.to_ascii_uppercase(), rest.replace('/', "\\"));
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
    let line = (!value.is_empty()).then(|| format!("{} = {}", opt.name, toml_value(opt.kind, value)));
    let text = update_toml(&text, opt.name, line.as_deref());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))
}

pub const LUA: &str = r#"
local chan = ...
local function list()
  local ok, l = pcall(vim.rpcrequest, chan, 'nvright_settings')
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
  local ok, res = pcall(vim.rpcrequest, chan, 'nvright_set', name, value, vim.env.WSL_DISTRO_NAME or '')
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
    fn toml_lines() {
        let text = "# fade\ntext-fade = 0\nshell = \"/bin/zsh\"\n";
        assert_eq!(
            update_toml(text, "text-fade", Some("text-fade = 120")),
            "# fade\ntext-fade = 120\nshell = \"/bin/zsh\"\n"
        );
        assert_eq!(update_toml(text, "text-fade", None), "# fade\nshell = \"/bin/zsh\"\n");
        assert_eq!(
            update_toml(text, "blur", Some("blur = true")),
            "# fade\ntext-fade = 0\nshell = \"/bin/zsh\"\nblur = true\n"
        );
        assert_eq!(update_toml("", "blur", Some("blur = true")), "blur = true\n");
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
        assert_eq!(windows_path("arch", "/mnt/c/Users/me/a.jpg"), r"C:\Users\me\a.jpg");
        assert_eq!(windows_path("arch", "/home/me/a.png"), r"\\wsl.localhost\arch\home\me\a.png");
        assert_eq!(windows_path("arch", r"D:\x.png"), r"D:\x.png");
        assert_eq!(windows_path("", "/home/me/a.png"), "/home/me/a.png");
    }

    #[test]
    fn every_option_has_a_value() {
        let config = crate::config::Config::default();
        for o in OPTIONS {
            assert!(config.get(o.name).is_some(), "{}", o.name);
        }
    }
}
