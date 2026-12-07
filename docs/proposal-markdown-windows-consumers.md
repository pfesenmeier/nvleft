# Proposal: using Markdown windows from LSP hover and plugins

Status: implemented. LSP hover (step 1) is here; slidedeck.nvim (step 2) is
in its own repository, with an `H.attach_gui()` helper called at the end of
`Slidedeck.open()`. Its README also shows how to keep render-markdown.nvim
off the slide buffer in nvright, with render-markdown's `ignore` option. Follows [Markdown drawn in Neovim windows](proposal-markdown-windows.md),
which covers the GUI side. This one covers the two callers: LSP hover, which
nvright attaches itself, and slidedeck.nvim.

There is one call and three rules. It doesn't cover everything (see
[Left out](#left-out)).

Neovim references are to `runtime/lua/vim/lsp/util.lua` and `buf.lua` on
`master` (December 2026). The parts used here are the same on `release-0.12`.

## The contract

```lua
local md = rawget(_G, 'nvright_markdown')
if md then md.attach(win, { path = file }) end
```

- `attach(win, opts)` hands `win` to the GUI until the window closes or
  shows another buffer. There is no `detach`. Calling it again on an attached
  window makes it rendered again, as if just attached.
- `opts.path`, the only option: the file that relative images and links are
  relative to. Default: the buffer's name.
- The window is **rendered** (drawn by the GUI) or **raw** (Neovim's cells,
  as today):
  1. It starts rendered.
  2. The first time you enter it after it's attached, it turns raw.
  3. While you're in it, `<Tab>` toggles rendered and raw (buffer-local,
     Normal mode).
- Raw is plain Neovim: select, search, yank and `gx` work as today.
- Rendered text is the preview's size, scrolled with the window's view.
  Ctrl +/- zoom scales it. The cursor is not drawn. Clicking a link opens it;
  other clicks and the wheel go to Neovim.
- The GUI reads the buffer and follows its changes, so callers keep filling
  the buffer as they do now. Without nvright, `md` is `nil` and nothing
  changes.

Callers look the table up when they open the window, not at setup: nvright
installs its extensions when it attaches, which can be after a plugin's
setup, and again after `:restart`.

## LSP hover (in nvright)

### Where

- `src/mdwin/hover.lua`, and `pub const HOVER: Extension` in
  `src/mdwin/mod.rs`, with `enabled: |f| f.markdown_hover`, listed in
  `ext::ALL` after `mdwin`'s extension.
- `nvim::LuaFeatures` (`src/nvim/ext.rs:25`) gets `markdown_hover: bool`,
  from a new `markdown_hover` config key and `--markdown-hover` /
  `--no-markdown-hover` in `config.rs`. Default on.
- `features_choose_what_is_installed` (`src/nvim/ext.rs`) covers the new flag.

### Finding hover windows

`vim.lsp.buf.hover()` calls `vim.lsp.util.open_floating_preview(contents,
'markdown', { focus_id = 'textDocument/hover', ... })`, which, in this order:

1. opens the float without entering it;
2. sets `vim.w[win]['textDocument/hover']`;
3. sets the buffer's filetype to `markdown`, when the contents are Markdown
   and `vim.g.syntax_on` is set.

So a `FileType markdown` autocmd finds hover windows without wrapping any
Neovim function:

```lua
api.nvim_create_autocmd('FileType', {
  group = api.nvim_create_augroup('nvright_markdown_hover', { clear = true }),
  pattern = 'markdown',
  callback = function(ev)
    for _, win in ipairs(vim.fn.win_findbuf(ev.buf)) do
      if vim.w[win]['textDocument/hover'] ~= nil then
        _G.nvright_markdown.attach(win)
      end
    end
  end,
})
```

It catches hover however it was started (`K`, or a mapping or plugin calling
`vim.lsp.buf.hover()`), and leaves out:

- **signature help** (`focus_id = 'textDocument/signatureHelp'`), which marks
  the active parameter with buffer highlights that a rendered document would
  lose;
- **plain-text hovers**, which get no `markdown` filetype;
- **diagnostic floats**, which use other `focus_id`s.

Neovim's `_normalize_markdown` turns each `---` into a row of `─`. `mdwin`
sends such rows back as `---` for every attached window (see the first
proposal), so hover needs nothing of its own for it.

### Links

Opening the links in hover documentation (Microsoft Learn, docs.rs, MDN) is
required, and both ways come from the rules:

- **Keyboard.** `K K` enters the hover, which turns raw (rule 2). Move to the
  link and press `gx`. In Neovim 0.12, `gx` follows a Markdown link from its
  visible text: `vim.ui._get_urls` reads the `url` that the `markdown_inline`
  highlight query sets on link labels. In WSL, `vim.ui.open` uses `wslview` or
  `explorer.exe` when `xdg-open` isn't installed.
- **Mouse.** Clicking a link in the rendered hover opens it, with no
  modifier, in the browser on the GUI's side, through the same code as
  Ctrl+click on a URL in the grid. The click doesn't reach Neovim, so the
  hover stays open. See "Input" in the first proposal.

### Size

Neovim sizes the float for the raw text in the cell font. Rendered text at
the same size is usually narrower (proportional, no backticks or `**`), so
it fits. A long code line or a wide table scrolls with the window.

## slidedeck.nvim

In `lua/slidedeck.lua`, at the end of `Slidedeck.open()`, after `H.render()`
(line 258). That covers both of its cases: a new window, and an open one it
moves the cursor into with `nvim_set_current_win`. That move is an enter, so
without the second `attach` the slide would turn raw:

```lua
-- In nvright, the slides are drawn by the GUI as rendered Markdown
local md = rawget(_G, 'nvright_markdown')
if md then pcall(md.attach, state.win, { path = state.file }) end
```

Nothing else changes:

- `H.render` keeps putting each slide in the buffer, and the GUI follows.
- When the deck closes, its window closes and nvright lets it go.
- `path` makes `![](img/x.png)` relative to the presentation, not to the
  buffer `slidedeck://slides`.
- The `heading_gap` lines are virtual (extmarks), so they are not sent. The
  layout spaces headings itself.
- The backdrop and the frame with its title are ordinary floats, drawn by
  Neovim as today.
- The cursor is already in the slide window when it is attached, so it is
  never entered and stays rendered. `<Tab>` shows the slide's Markdown and
  back. slidedeck doesn't use `<Tab>` itself.
- Going to another float while presenting (a picker, say) and back counts as
  entering, so the slide turns raw. `<Tab>` brings it back. Accepted, to keep
  rule 2 one sentence.
- Going to a non-floating window closes the deck (slidedeck's `WinEnter`
  autocmd), and its buffer is wiped. `:Slidedeck` again opens a new window on
  the same slide, attached afresh, so it is rendered.
- For a room: fullscreen, then Ctrl + in nvright to make the text bigger.

Tests in `tests/test_slidedeck.lua`:

- With a stub `_G.nvright_markdown` that records calls, opening the deck
  attaches the slide window once, with the file's path.
- Without the stub, or with an `attach` that raises, opening and moving
  through slides work as today.

The README's Rendering section gets one sentence: "In nvright, slides are
drawn by the GUI as rendered Markdown."

## Left out

- **Selecting on the rendered text.** Selecting needs raw (`<Tab>`, or
  entering a hover).
- **Fitting a slide to the window.** A slide that is too long scrolls with the
  window like any other.
- **Options** for text size, the toggle key or rewriting the text.
- **Other plugins** (completion docs, noice.nvim, ...). They can call
  `attach` the same way.

## Plan

1. `hover.lua`, `HOVER`, `LuaFeatures::markdown_hover` and the config key.
   Needs steps 1–5 of the first proposal, links included. A test in `ext.rs`,
   like `installs_in_headless_nvim_without_a_ui`, runs a fake hover in a
   headless Neovim and checks that `attach` is called and that entering the
   hover turns it raw, so a change in Neovim shows up in CI.
2. slidedeck.nvim: the two lines, the tests and the README sentence.
