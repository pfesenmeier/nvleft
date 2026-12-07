# Proposal: using Markdown windows from LSP hover and plugins

Status: proposed. Follows [Markdown drawn in Neovim windows](proposal-markdown-windows.md),
which covers the GUI side. This one covers the code that calls it: LSP hover,
which nvright attaches itself, and plugins that opt in, with slidedeck.nvim as
the first.

Neovim references are to `runtime/lua/vim/lsp/util.lua` and `buf.lua` on
`master` (December 2026). The parts used here are the same on `release-0.12`.

## The contract

Everything below depends only on this Lua table, installed by the `mdwin`
extension:

```lua
_G.nvright_markdown = {
  version = 1,

  -- Draws window `win` as rendered Markdown, until the window closes, shows
  -- another buffer, or `detach(win)`. Calling it again updates the options.
  -- Returns false when `win` is not valid.
  attach = function(win, opts) end,
  detach = function(win) end,
  is_attached = function(win) end,
}
```

`opts`, all optional. `path`, `focused` and `transform` are new since the
first proposal, which had only `fit` and `size`:

| Field | Values | Default | Why a caller sets it |
| --- | --- | --- | --- |
| `fit` | `'scroll'`, `'shrink'` | `'scroll'` | `'shrink'` for slides: the whole buffer always fits. |
| `size` | points | `preview_font_size`, else the editor's | A caller that wants bigger or smaller text. |
| `path` | file path | the buffer's name | The file that relative images and links are relative to, when the buffer is a scratch buffer (slidedeck's is `slidedeck://slides`). |
| `focused` | `'raw'`, `'rendered'` | `'raw'` | What to draw while the cursor is in the window. `'raw'` shows Neovim's cells, so Visual mode, search and yanking work. Slides want `'rendered'`. |
| `transform` | `function(lines) -> lines` | none | Rewrites the lines before they are sent, Lua side only. Hover uses it (see below). |

Rules for callers:

- **Look the table up when the window opens**, not at `setup()`. nvright
  installs its extensions when it attaches, which can be after a plugin's
  setup, and again after `:restart`.
- **Guard every call**: `local md = rawget(_G, 'nvright_markdown')`. In a
  terminal, or another GUI, it is `nil` and nothing changes.
- **Keep filling the buffer as before.** The GUI reads the buffer's lines (it
  attaches with `nvim_buf_attach`), so the window looks right without nvright,
  and nvright needs no extra calls on later changes.
- **Leave out `detach` when the window is closing anyway.** nvright detaches
  on `WinClosed`.

`version` is for later changes to `opts`. A caller that needs a newer field
checks `md.version >= n`.

## LSP hover (in nvright)

### Where

A second extension, separate from `mdwin` so it can be turned off on its
own:

- `src/mdwin/hover.lua`, the Lua.
- `src/mdwin/mod.rs`: `pub const HOVER: Extension`, with `enabled: |f|
  f.markdown_hover`, listed in `ext::ALL` after `mdwin`'s extension.
- `nvim::LuaFeatures` (`src/nvim/ext.rs:25`) gets `markdown_hover: bool`,
  filled from a new `markdown_hover` config key and a `--markdown-hover` /
  `--no-markdown-hover` flag in `config.rs`. Default on.
- `features_choose_what_is_installed` (`src/nvim/ext.rs`) gets the new flag.

### Finding hover windows

Hover goes through `vim.lsp.buf.hover()` → `vim.lsp.util.open_floating_preview(contents,
'markdown', { focus_id = 'textDocument/hover', ... })`. Inside
`open_floating_preview`, in this order:

1. `nvim_open_win(floating_bufnr, false, ...)`, so the float is not entered;
2. `nvim_win_set_var(floating_winnr, opts.focus_id, bufnr)`, which sets
   `vim.w[win]['textDocument/hover']`;
3. `vim.bo[floating_bufnr].filetype = 'markdown'`, only when the contents are
   Markdown and `vim.g.syntax_on` is set.

So `hover.lua` needs no wrapping of Neovim functions: a `FileType markdown`
autocmd runs at step 3, when the window variable is already there.

```lua
local md = _G.nvright_markdown
api.nvim_create_autocmd('FileType', {
  group = api.nvim_create_augroup('nvright_markdown_hover', { clear = true }),
  pattern = 'markdown',
  callback = function(ev)
    for _, win in ipairs(vim.fn.win_findbuf(ev.buf)) do
      if vim.w[win]['textDocument/hover'] ~= nil
        and api.nvim_win_get_config(win).relative ~= '' then
        md.attach(win, { fit = 'scroll', focused = 'raw', transform = from_lsp })
      end
    end
  end,
})
```

This finds hover however it was started (`K`, a mapping that calls
`vim.lsp.buf.hover({ border = ... })`, or a plugin that calls it), and only
hover:

- **Signature help** uses `focus_id = 'textDocument/signatureHelp'`, so it is
  left alone. It shows the active parameter with `vim.hl.range` on the float's
  buffer (`buf.lua`, around line 520). Buffer highlights are not part of the
  rendered document, so the active parameter would disappear.
- **Plain-text hovers** (one server, `PlainText` markup) get no `markdown`
  filetype, so they are left alone too.
- **Diagnostic floats** use other `focus_id`s.

Replacements for hover (noice.nvim, lspsaga, ...) make their own windows,
without this variable. They opt in as plugins, below.

### Undoing Neovim's normalisation

Before it fills the buffer, `open_floating_preview` calls
`_normalize_markdown`, which replaces every thematic break (`---`) with a row
of `─` the width of the float (`replace_separators`). Hover puts `---`
between the results of different servers, and servers use it inside their
docs. Sent as is, these would be paragraphs of box-drawing characters.
`from_lsp` turns them back:

```lua
local function from_lsp(lines)
  local out = {}
  for _, line in ipairs(lines) do
    if line:match('^─+$') then
      out[#out + 1], out[#out + 2], out[#out + 3] = '', '---', ''
    else
      out[#out + 1] = line
    end
  end
  return out
end
```

The other two steps of `_normalize_markdown` (removing carriage returns,
collapsing blank lines) don't change how the Markdown renders.

The `# <client name>` headings that hover adds when several servers answer
are real Markdown. They render as headings, which is what they are meant to
be.

### Size

Neovim sizes the float for the raw lines in the cell font, then makes it
shorter by the lines that conceal hides (`nvim_win_text_height`). The
rendered text is in the same size by default and usually narrower:
proportional text, no backticks, no `**`. So it normally fits, with some space
left at the right. When it doesn't (a long code line, a wide table), `fit =
'scroll'` follows the window's view, so `<C-d>`/`<C-u>` in the hover still
work, and the wheel scrolls it once the GUI handles input (step 7 of the
first proposal).

Shrinking the float to the rendered size would need nvright to resize a
window Neovim owns. Leave that out.

### Focus

`K K` enters the hover. With `focused = 'raw'`, the GUI draws Neovim's cells
while the cursor is in it, so selecting and yanking text work as they do
today, and draws the rendered Markdown again on `WinLeave`. `mdwin.lua` already
needs `WinEnter`/`WinLeave` to follow focus, so the hover code doesn't
handle it.

## Plugins: slidedeck.nvim

### Where

All in `lua/slidedeck.lua`:

- **`H.attach_gui(win)`**, new:

  ```lua
  --- Has a GUI that draws Markdown windows (nvright) draw the slides.
  H.attach_gui = function(win)
    if not H.get_config().gui then return end
    local md = rawget(_G, 'nvright_markdown')
    if type(md) ~= 'table' or type(md.attach) ~= 'function' then return end
    pcall(md.attach, win, {
      fit = 'shrink',
      focused = 'rendered',
      path = H.state.file,
    })
  end
  ```

- **`Slidedeck.open()`** calls it right after the slide window is opened
  (`state.win = vim.api.nvim_open_win(...)`, line 240).
- **The config** gets `gui = true`: "Let a GUI that can (nvright) draw the
  slides as rendered Markdown". It is the off switch for anyone who prefers
  the cells.
- Nothing else changes. `H.render` keeps filling the buffer, and the GUI
  follows it. On close, the window goes away and nvright detaches.

### Why this works without anything else

- **Size and fullscreen.** The slide window has no border of its own (the
  border is the separate frame window), so the inner area is the whole grid.
  When `H.resize` or fullscreen changes the window, the grid changes and
  nvright lays the slide out again at the new size.
- **Headings and `heading_gap`.** The gaps are virtual lines (extmarks), not
  buffer lines, so they are not sent. The layout spaces headings itself.
- **Images and links.** `path = H.state.file` makes `![](img/x.png)` relative
  to the presentation's file, not to `slidedeck://slides`.
- **Keys.** The window keeps focus and its mappings: `h`/`l`, remotes, `q`.
  With `focused = 'rendered'` the cursor is not drawn.
- **The backdrop** (zindex 45) and the frame with its title are ordinary
  floats, drawn by Neovim as today.

### Tests (`tests/test_slidedeck.lua`)

- With a stub `_G.nvright_markdown` that records calls: opening the deck
  attaches the slide window once, with `fit = 'shrink'`, `focused =
  'rendered'` and the file's path.
- With `gui = false`: no call.
- Without `_G.nvright_markdown`, or with one whose `attach` raises: opening and
  moving through slides work as today.

### Docs

The README's Rendering section gets a short paragraph: "In nvright, slides
are drawn by the GUI as rendered Markdown, with proportional text and images.
Turn it off with `gui = false`." Whether to remove the render-markdown.nvim
support at the same time is a separate change.

## Other plugins

The same few lines work for any plugin whose float holds Markdown, and the
README of the `mdwin` extension should show them:

- **Completion documentation** (blink.cmp, nvim-cmp): attach the docs window
  with `fit = 'scroll'`. This is likely the most-seen Markdown float after
  hover, and a good second plugin to try.
- **Hover replacements** (noice.nvim, lspsaga): attach their hover window. They
  can apply their own `transform`, if they change the text the way Neovim
  does.
- **Notes or help in a float**: `fit = 'scroll'` and `focused = 'raw'`, so
  editing still works.

nvright makes no pull requests to these plugins. The `version`-guarded
contract is the stable surface they can rely on.

## Plan

1. `hover.lua`, `HOVER`, `LuaFeatures::markdown_hover` and the config key.
   Needs steps 1–4 of the first proposal.
2. `focused = 'raw'` in `mdwin.lua` (switching on `WinEnter`/`WinLeave`).
3. slidedeck.nvim: `H.attach_gui`, the `gui` option, tests and docs. Needs
   `fit = 'shrink'` (step 6 of the first proposal) to look right, but is
   harmless before: it just shows slides that may need scrolling.

## Open questions

- **Checking `release-0.12`.** The order of steps 1–3 in
  `open_floating_preview` was read on `master` and `release-0.12`. A Neovim
  test in `ext.rs` (`installs_in_headless_nvim_without_a_ui` shows how) should
  run a fake hover and check that `attach` is called, so a change in Neovim
  shows up in CI.
- **`transform` and live updates.** `transform` runs on every change to the
  buffer. For hover the buffer never changes, so that's fine. A plugin that
  updates often should keep it cheap.
- **Signature help.** It could be rendered too, if the GUI drew the buffer's
  highlights over the document (mapping buffer positions to glyphs). Not
  proposed now.
