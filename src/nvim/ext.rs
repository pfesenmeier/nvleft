// The nvim-side extensions: Lua that nvright installs in the server it is
// attached to, and the `nvright_*` messages that Lua sends back.
//
// Each extension owns its Lua source, when it is installed, the names it
// sends and how they decode into a typed event or request. The handler only
// routes a name to its extension, and App receives `NvimEvent`s.
//
// Every source runs after `PRELUDE`, which owns the channel and the rule that
// hooks survive the UI leaving: `rpc_notify` and `rpc_request` never raise
// once the channel is gone (after :connect, or once the window has closed and
// the server keeps running). Sources never call `vim.rpcnotify` themselves.

use std::path::PathBuf;

use rmpv::Value;

use crate::settings::SettingsRequest;

// One line, so that line numbers in Lua errors match the source file.
const PRELUDE: &str = "local chan = ... \
local function rpc_notify(name, ...) return pcall(vim.rpcnotify, chan, name, ...) end \
local function rpc_request(name, ...) return pcall(vim.rpcrequest, chan, name, ...) end\n";

#[derive(Debug, Clone, Copy)]
pub struct LuaFeatures {
    pub ui_img: bool,
    pub multicursor: bool,
    pub markdown_hover: bool,
}

// A notification from an extension, decoded.
#[derive(Debug)]
pub enum NvimEvent {
    Preview(crate::preview::PreviewEvent),
    // The colours of Markdown documents, from the colorscheme.
    MarkdownTheme(std::collections::HashMap<String, u32>),
    MarkdownWindow(crate::mdwin::Event),
    Marks(crate::scrollbar::MarksEvent),
    Recent(crate::jumplist::RecentEvent),
    UiImg(crate::ui_img::Event),
    Kitty(crate::kitty::Event),
    // Screen cells (row, col) of the extra cursors.
    MultiCursors(Vec<(u32, u32)>),
    // The 'mousescroll' multipliers: vertical, horizontal.
    WheelLines(f64, f64),
    Spawn(String),
    // Errors in all buffers, and the lowest LSP progress percentage if any.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Badge(u64, Option<u8>),
    Attention,
}

// A request from an extension, decoded. Nvim waits for the answer.
#[derive(Debug)]
pub enum NvimRequest {
    ImageSize(PathBuf),
    Settings(SettingsRequest),
}

pub struct Extension {
    // For logs.
    pub name: &'static str,
    pub lua: &'static str,
    pub enabled: fn(LuaFeatures) -> bool,
    // Arguments passed to the Lua after the channel id.
    pub args: fn() -> Vec<Value>,
    pub notifications: &'static [&'static str],
    pub decode: fn(&str, Vec<Value>) -> Option<NvimEvent>,
    pub requests: &'static [&'static str],
    pub decode_request: fn(&str, Vec<Value>) -> Option<NvimRequest>,
}

impl Extension {
    // The defaults for an extension that is always installed and sends
    // nothing back.
    pub const NONE: Self = Self {
        name: "",
        lua: "",
        enabled: |_| true,
        args: Vec::new,
        notifications: &[],
        decode: |_, _| None,
        requests: &[],
        decode_request: |_, _| None,
    };

    pub fn source(&self) -> String {
        format!("{PRELUDE}{}", self.lua)
    }

    pub fn install_args(&self, chan: i64) -> Vec<Value> {
        let mut args = vec![Value::from(chan)];
        args.extend((self.args)());
        args
    }
}

// In install order.
pub const ALL: &[&Extension] = &[
    &WHEEL,
    // Before the preview and Markdown windows, which use it.
    &crate::markdown::EXTENSION,
    &crate::preview::EXTENSION,
    &crate::mdwin::EXTENSION,
    // After the Markdown windows, which it uses.
    &crate::mdwin::HOVER,
    &MULTICURSOR,
    &crate::scrollbar::EXTENSION,
    &crate::distros::EXTENSION,
    &crate::settings::EXTENSION,
    &crate::jumplist::EXTENSION,
    &crate::kitty::EXTENSION,
    &DOCK,
    &crate::ui_img::EXTENSION,
];

pub fn for_notification(name: &str) -> Option<&'static Extension> {
    ALL.iter()
        .copied()
        .find(|e| e.notifications.contains(&name))
}

pub fn for_request(name: &str) -> Option<&'static Extension> {
    ALL.iter().copied().find(|e| e.requests.contains(&name))
}

pub fn installed(features: LuaFeatures) -> impl Iterator<Item = &'static Extension> {
    ALL.iter().copied().filter(move |e| (e.enabled)(features))
}

// Keeps the wheel multiplier on our side: Neovim gets one line per notch and
// nvright multiplies, so fractional notches from touchpads add up.
const WHEEL: Extension = Extension {
    name: "wheel setup",
    lua: include_str!("../wheel.lua"),
    notifications: &["nvright_wheel"],
    decode: |_, args| {
        let n = |i: usize| args.get(i).and_then(Value::as_u64).unwrap_or(0) as f64;
        Some(NvimEvent::WheelLines(n(0), n(1)))
    },
    ..Extension::NONE
};

// Draws the extra cursors of Neovim 0.13's multicursor as real cursors.
const MULTICURSOR: Extension = Extension {
    name: "multicursor drawing",
    lua: include_str!("../mcursor.lua"),
    enabled: |f| f.multicursor,
    notifications: &["nvright_mcursors"],
    decode: |_, args| {
        let flat: Vec<u32> = match args.first() {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_u64)
                .map(|n| n as u32)
                .collect(),
            _ => Vec::new(),
        };
        let cells = flat
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[r, c]| (r, c))
            .collect();
        Some(NvimEvent::MultiCursors(cells))
    },
    ..Extension::NONE
};

const DOCK: Extension = Extension {
    name: "Dock badge",
    lua: include_str!("../dock.lua"),
    enabled: |_| cfg!(target_os = "macos"),
    notifications: &["nvright_badge", "nvright_attention"],
    decode: |name, args| match name {
        "nvright_badge" => {
            let n = |i: usize| args.get(i).and_then(Value::as_i64).unwrap_or(-1);
            Some(NvimEvent::Badge(
                n(0).max(0) as u64,
                u8::try_from(n(1)).ok(),
            ))
        }
        _ => Some(NvimEvent::Attention),
    },
    ..Extension::NONE
};

#[cfg(test)]
mod tests {
    use super::*;

    // The names a Lua source passes to `rpc_notify` or `rpc_request`.
    fn sent(lua: &str, call: &str) -> Vec<String> {
        let pattern = format!("{call}('");
        lua.match_indices(&pattern)
            .map(|(i, _)| {
                let rest = &lua[i + pattern.len()..];
                rest[..rest.find('\'').unwrap()].to_string()
            })
            .collect()
    }

    #[test]
    fn names_are_routed_to_one_extension() {
        let mut seen = Vec::new();
        for ext in ALL {
            for name in ext.notifications.iter().chain(ext.requests) {
                assert!(!seen.contains(name), "{name} is registered twice");
                assert!(name.starts_with("nvright_"), "{name}");
                seen.push(*name);
            }
        }
    }

    #[test]
    fn every_name_the_lua_sends_is_registered_by_its_extension() {
        for ext in ALL {
            let notified = sent(ext.lua, "rpc_notify");
            let requested = sent(ext.lua, "rpc_request");
            for name in &notified {
                assert!(
                    ext.notifications.contains(&name.as_str()),
                    "{}: {name}",
                    ext.name
                );
            }
            for name in &requested {
                assert!(
                    ext.requests.contains(&name.as_str()),
                    "{}: {name}",
                    ext.name
                );
            }
            for name in ext.notifications {
                assert!(
                    notified.iter().any(|n| n == name),
                    "{}: {name} is never sent",
                    ext.name
                );
            }
            for name in ext.requests {
                assert!(
                    requested.iter().any(|n| n == name),
                    "{}: {name} is never sent",
                    ext.name
                );
            }
        }
    }

    #[test]
    fn lua_goes_through_the_safe_helpers() {
        for ext in ALL {
            assert!(!ext.name.is_empty());
            assert!(!ext.lua.contains("vim.rpcnotify"), "{}", ext.name);
            assert!(!ext.lua.contains("vim.rpcrequest"), "{}", ext.name);
            assert!(!ext.lua.contains("local chan = ..."), "{}", ext.name);
            assert!(ext.source().starts_with(PRELUDE));
        }
        assert_eq!(PRELUDE.lines().count(), 1);
    }

    #[test]
    fn features_choose_what_is_installed() {
        let names = |on| -> Vec<&str> {
            installed(LuaFeatures {
                ui_img: on,
                multicursor: on,
                markdown_hover: on,
            })
            .map(|e| e.name)
            .collect()
        };
        let (all, none) = (names(true), names(false));
        let optional = [
            "multicursor drawing",
            "vim.ui.img backend",
            "markdown hover",
        ];
        for name in optional {
            assert!(all.contains(&name) && !none.contains(&name), "{name}");
        }
        assert!(none.contains(&"markdown preview") && none.contains(&"markdown windows"));
    }

    // Installs every extension in a headless nvim, with the id of a channel
    // that is not there: what nvim has once the UI has left. Neither the
    // install nor the hooks it sets off may raise. Skipped without nvim.
    // Whether a headless nvim 0.`min` or newer is there.
    fn nvim_is_usable(min: u32) -> bool {
        let Ok(out) = std::process::Command::new("nvim").arg("--version").output() else {
            eprintln!("nvim not found, skipped");
            return false;
        };
        let version = String::from_utf8_lossy(&out.stdout);
        let minor = version
            .strip_prefix("NVIM v0.")
            .and_then(|v| v.split('.').next())
            .and_then(|m| m.parse::<u32>().ok());
        if minor.is_some_and(|m| m < min) {
            eprintln!(
                "{} is older than 0.{min}, skipped",
                version.lines().next().unwrap_or("")
            );
            return false;
        }
        true
    }

    #[test]
    fn installs_in_headless_nvim_without_a_ui() {
        // The extensions use vim.uv and the LspProgress event.
        if !nvim_is_usable(10) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("nvright-ext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, ext) in ALL.iter().enumerate() {
            let file = dir.join(format!("{i}.lua"));
            std::fs::write(&file, ext.source()).unwrap();
            // The extensions before it are installed too: some use them.
            let earlier: String = (0..i)
                .map(|j| {
                    format!(
                        "assert(loadfile([[{}]]))(9999, {{ 'Ubuntu' }}) ",
                        dir.join(format!("{j}.lua")).display()
                    )
                })
                .collect();
            let script = format!(
                "lua local ok, err = pcall(function() \
                   {earlier} \
                   assert(loadfile([[{}]]))(9999, {{ 'Ubuntu' }}) \
                   vim.o.mousescroll = 'ver:5,hor:2' \
                   vim.cmd('edit {}') \
                   vim.cmd('doautoall BufEnter') \
                   vim.cmd('colorscheme default') \
                 end) \
                 if not ok then io.stderr:write(tostring(err)) vim.cmd('cquit 1') end",
                file.display(),
                file.display(),
            );
            let out = std::process::Command::new("nvim")
                .args(["--headless", "--clean", "-c", &script, "-c", "qa!"])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}: {}",
                ext.name,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A hover the way vim.lsp.buf.hover() opens it, in a headless nvim with
    // every extension installed: nvright attaches it, and entering it turns
    // it raw. Here so that a change in Neovim shows up. Skipped without nvim.
    #[test]
    fn attaches_lsp_hover_in_headless_nvim() {
        // Hover floats get the markdown filetype after their window variable
        // from 0.12 on, as docs/proposal-markdown-windows-consumers.md says.
        if !nvim_is_usable(12) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("nvright-hover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut script = String::new();
        let features = LuaFeatures {
            ui_img: true,
            multicursor: true,
            markdown_hover: true,
        };
        for (i, ext) in installed(features).enumerate() {
            let file = dir.join(format!("{i}.lua"));
            std::fs::write(&file, ext.source()).unwrap();
            script += &format!(
                "assert(loadfile([[{}]]))(9999, {{ 'Ubuntu' }})\n",
                file.display()
            );
        }
        script += r#"
vim.cmd('syntax on')
local md = _G.nvright_markdown
local attach, calls = md.attach, {}
md.attach = function(win, ...)
  calls[#calls + 1] = win
  return attach(win, ...)
end
local util = vim.lsp.util
util.open_floating_preview({ 'f(a)' }, 'markdown', { focus_id = 'textDocument/signatureHelp' })
assert(#calls == 0, 'signature help was attached')
local _, win = util.open_floating_preview(
  { '# Title', '', '---', '', 'text' }, 'markdown', { focus_id = 'textDocument/hover' })
assert(#calls == 1 and calls[1] == win, 'hover was not attached')
assert(md.wins[win].rendered, 'hover does not start rendered')
vim.api.nvim_set_current_win(win)
assert(not md.wins[win].rendered, 'entering the hover did not turn it raw')
vim.api.nvim_feedkeys(vim.keycode('<Tab>'), 'x', false)
assert(md.wins[win].rendered, '<Tab> did not toggle')
md.attach(win)
assert(md.wins[win].rendered, 'attached again, not rendered')
vim.api.nvim_win_close(win, true)
assert(md.wins[win] == nil, 'a closed hover is kept')
"#;
        let file = dir.join("test.lua");
        std::fs::write(&file, script).unwrap();
        let run = format!(
            "lua local ok, err = pcall(dofile, [[{}]]) \
             if not ok then io.stderr:write(tostring(err)) vim.cmd('cquit 1') end",
            file.display()
        );
        let out = std::process::Command::new("nvim")
            .args(["--headless", "--clean", "-c", &run, "-c", "qa!"])
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn decodes_wheel() {
        let ext = for_notification("nvright_wheel").unwrap();
        assert!(matches!(
            (ext.decode)("nvright_wheel", vec![3.into(), 6.into()]),
            Some(NvimEvent::WheelLines(3.0, 6.0))
        ));
    }

    #[test]
    fn decodes_multicursors() {
        let ext = for_notification("nvright_mcursors").unwrap();
        let flat = Value::Array(vec![1.into(), 2.into(), 5.into(), 0.into(), 9.into()]);
        let Some(NvimEvent::MultiCursors(cells)) = (ext.decode)("nvright_mcursors", vec![flat])
        else {
            panic!()
        };
        assert_eq!(cells, [(1, 2), (5, 0)]);
    }

    #[test]
    fn decodes_badge() {
        let ext = for_notification("nvright_badge").unwrap();
        let badge = |args: Vec<Value>| match (ext.decode)("nvright_badge", args) {
            Some(NvimEvent::Badge(errors, percent)) => (errors, percent),
            other => panic!("{other:?}"),
        };
        assert_eq!(badge(vec![4.into(), 30.into()]), (4, Some(30)));
        assert_eq!(badge(vec![0.into(), (-1).into()]), (0, None));
        assert!(matches!(
            (ext.decode)("nvright_attention", vec![]),
            Some(NvimEvent::Attention)
        ));
    }
}
