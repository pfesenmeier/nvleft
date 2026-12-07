# Proposal: Markdown drawn in Neovim windows

Status: implemented (steps 1 to 7, apart from the wheel in step 7). Written at
`c6ddd9b`. Line numbers are from that commit. See "As built" at the end for
where the implementation differs from this proposal.

## Summary

Let a Neovim window be drawn by nvright as rendered Markdown, instead of as
its grid cells. The window stays an ordinary Neovim window: Neovim still owns
its buffer, size, position, border, focus and keys. nvright only changes what
is painted inside it, using the layout the side preview already has
(proportional text, tables, alerts, highlighted code, images).

It is turned on per window, by an nvright Lua call. Two users justify it:

1. **LSP hover**, on by default behind a setting: hover text is Markdown in a
   float, and today it is drawn as concealed raw text in the cell font.
2. **Plugins that show Markdown in a float**, such as slidedeck.nvim. They opt
   in with one guarded line and keep working unchanged in a terminal.

Nothing in nvright knows about slides or about any particular plugin.

## What is there already

- **Where windows are.** nvright runs with `ext_multigrid`. Every window is a
  grid with a placement, layer and z-order (`editor::Placement`,
  `src/editor/mod.rs:54`; `EditorState::draw_order`, around line 395).
- **Markdown to a document.** `preview::parse` and `preview::layout` turn text
  plus code highlights into a `layout::Document` of glyphs, rects, images and
  links, on a worker thread (`preview::spawn_worker`, `src/preview/mod.rs`).
- **Drawing a document at a rect.** `Renderer::prepare_preview`
  (`src/renderer/mod.rs:635`) and the end of `Planner::plan`
  (`src/renderer/plan.rs:267`) draw one document inside a scissor rect.
- **Getting text and colours from Neovim.** `preview/preview.lua` sends buffer
  lines, tree-sitter highlights of fenced code and the theme over
  `rpc_notify`.

What is missing: the side pane is the document's only user, it is drawn after
everything else, and the GUI cannot tell which grid is which Neovim window
(`win_float_pos` and `win_pos` drop the window handle,
`src/nvim/redraw.rs:299`).

## Design

### The Neovim side: one Lua API

A new extension, `src/mdwin/mdwin.lua`, installs:

```lua
-- Draw window `win` as rendered Markdown until it closes or detach is called.
_G.nvright_markdown.attach(win, {
  fit = 'scroll',  -- 'scroll': follow the window's view; 'shrink': scale the
                   -- text down until the whole buffer fits
  size = nil,      -- text size in points; nil: preview_font_size, else the editor's
})
_G.nvright_markdown.detach(win)
```

A plugin uses it like this, and does nothing outside nvright:

```lua
if _G.nvright_markdown then _G.nvright_markdown.attach(win, { fit = 'shrink' }) end
```

For an attached window, the Lua side:

- sends `nvright_mdwin 'attach' { win, path, lines, hl, fit, size, inset }`,
  where `hl` reuses the preview's fenced-code highlighting and `inset` is the
  border width on each side, from `nvim_win_get_config(win).border`;
- attaches to the buffer and sends the text again on change, debounced like
  the preview;
- sends `view { win, topline, botline, lines }` on `WinScrolled`, for `fit =
  'scroll'`;
- sends `detach { win }` on `WinClosed`, or when the window shows another buffer
  (`BufWinEnter`).

The code highlighting and theme functions in `preview/preview.lua` move to a
shared chunk loaded by both extensions, so the theme is sent once.

**Hover.** With `markdown_hover = true` (config file) or `--markdown-hover`,
`mdwin.lua` attaches to the floats made by `vim.lsp.util.open_floating_preview`
when their filetype is `markdown`, by wrapping that function. How to detect
these floats needs checking against Neovim 0.12 and 0.13 when this is built.

### The GUI side

#### 1. A shared Markdown core

Move the parts of `src/preview/` that do not concern the side pane into
`src/markdown/`:

| Moves to `markdown/` | Stays in `preview/` |
| --- | --- |
| `parse.rs`, `layout.rs` | `pane.rs` (the panel, its width, its scroll) |
| the worker, `request_layout`, `laid` | `preview.lua`'s buffer tracking |
| `Theme` and `Preview::theme` | the panel's `GotoLine` / `OpenFile` effects |
| image sources, downloads, image epochs | |

The worker gets jobs keyed by document (`DocKey::Pane` or `DocKey::Window(win)`)
and keeps only the newest job **per key**, instead of the newest job overall.
Today `worker` drops every job but the last (`src/preview/mod.rs`, the
`try_recv` loop), which is right for one document and wrong for several.

This step changes no behaviour. In the vocabulary of the architecture reviews,
it turns a hypothetical seam into a real one: the side pane and window
documents are two adapters on the same core.

#### 2. Knowing which grid a window is

- `redraw.rs`: keep the `win` argument of `win_pos` and `win_float_pos`
  instead of skipping it (`src/nvim/redraw.rs:288` and 299).
- `editor/mod.rs`: store it on `Placement`, and add
  `EditorState::grid_for_win(win) -> Option<GridId>`.

#### 3. Window documents

`src/mdwin/mod.rs` holds `MarkdownWindows`: for each attached window its text,
highlights, options, view and laid-out `Document`. It:

- decodes `nvright_mdwin` notifications into `NvimEvent::MarkdownWindow`
  (registered in `ext::ALL`, `src/nvim/ext.rs:95`);
- asks the core for a layout when the text, theme, look or window size changes.
  The width is the window's inner width in pixels. With `fit = 'shrink'` the
  worker lays out at a few sizes (a short binary search), down to a floor, and
  keeps the largest that fits the inner height;
- works out the scroll: for `scroll`, from the view, with the preview's
  `scroll_for_view`; for `shrink`, 0;
- drops a document when its grid is destroyed, as well as on `detach`.

`App::on_nvim` (`src/app.rs:560`) routes the events, and `reconcile()` hands
the renderer one `Paint` per visible attached grid.

#### 4. Drawing at the window's depth

This is the main change, in `renderer/plan.rs` and `renderer/mod.rs`.

- `Input` takes `docs: &[(GridId, DocInstances)]` in place of the single
  `preview`. The side pane becomes one more entry, drawn last as it is today.
- In `Planner::assemble`, right after a grid's rows are pushed (the `push_rows`
  calls at `src/renderer/plan.rs:619` and 722), and if that grid has a document:
  1. Push a solid rect in the document's background over the inner area, the
     grid minus `inset`. This covers Neovim's text, and the border cells stay
     as Neovim drew them.
  2. Push the document's rects, then a picture marker, then its glyphs, each
     as a `Segment` scissored to the inner area. Use the same `ox`, `oy` as
     the grid, so floats that are fading or moving in carry their document
     with them.
- `Segment` gets a way to say "draw document N's pictures here", so pictures
  are drawn between the rects and the glyphs at the right depth. Today they
  are only drawn after everything else, for the side pane
  (`src/renderer/mod.rs:388`).
- `Renderer::prepare_preview` becomes `prepare_docs`: one cache entry per
  document, keyed as it is now by document address, scroll and rect.
- The cursor is not drawn on a grid that has a document.

A higher float, such as the command line or a notification, still covers the
document. A backdrop below it (slidedeck's at zindex 45) still dims what is
underneath.

#### 5. Input

At first, none: wheel events and clicks go to Neovim as they do now. Next
step: in `pointer.rs`, a click on a link in a window document opens it like a
link in the preview, and the wheel over a `scroll` document that is not
focusable scrolls it in the GUI, using the pane's `manual_scroll`.

## Plan

Each step can be merged on its own.

1. **Extract `src/markdown/`** from `src/preview/`, with the worker keyed per
   document. No change in behaviour; the existing preview tests pass.
2. **Window handles on placements**, and `grid_for_win`, with tests in
   `redraw.rs` and `editor/mod.rs`.
3. **Draw documents at grid depth.** Generalise the renderer and planner from
   one preview to a list, and draw the side pane through it. Add a planner
   test: a document attached to grid 3 is drawn after grid 3 and before a
   higher float.
4. **The `mdwin` extension**: the Lua API, events, `MarkdownWindows`, and
   `fit = 'scroll'`.
5. **Hover**, behind `markdown_hover`.
6. **`fit = 'shrink'`**, and the one-line opt-in in slidedeck.nvim.
7. **Links and the wheel** in window documents.

Steps 1 to 3 are refactors that make the side preview the first user of the
new path. User-visible work starts at step 4.

## Open questions

- **Text size in hover.** Neovim sizes hover floats for the raw text in the
  cell font. Proportional text at the same size is usually narrower, so it
  fits, but tables and code blocks can be wider. Start with `scroll` and the
  editor's text size, and see whether hover needs `shrink` too.
- **Hover detection.** Wrapping `open_floating_preview` is the least magic
  approach, but it depends on Neovim's internals. Check what 0.12 and 0.13
  leave on the float (window or buffer variables) before choosing.
- **Focused documents.** For a focused window (slides, or hover entered with
  `K K`), Visual mode and the cursor mean nothing on the rendered text. Hiding
  the cursor is enough for slides. For hover it may be better to show the raw
  cells while the window has focus.
- **Several large documents at once.** The layout is fast for a hover or a
  slide. A plugin that attaches many big windows would queue work on the one
  worker. Revisit if it happens.

## Not in scope

- Anything specific to slides. slidedeck.nvim calls `attach`, and nothing in
  nvright depends on it.
- Rendering non-Markdown filetypes.
- Changing the side preview's behaviour. It only moves onto the shared code
  in steps 1 and 3.

## As built

- **The view comes from the redraw events.** The scroll of a `fit = 'scroll'`
  window follows the `win_viewport` events nvright already receives for every
  window (`EditorState::viewports`), so the Lua sends no `view` message.
- **Shared Lua as its own extension.** `src/markdown/markdown.lua` is the
  "markdown core" extension, installed before the preview and `mdwin`. It sends
  the theme as `nvright_md_theme` at install and on `ColorScheme` (and again
  when the preview opens); the preview no longer sends `theme` itself. The
  colours live in the session, and both adapters receive a `Theme` in their
  `Look`.
- **Images are kept per document.** The image store keys Markdown images by
  `(DocKey, url)`, so the pane and each window load, size and forget their own.
- **Compact layout.** Window documents use narrow margins
  (`Params::compact`), since Neovim sized the window for the raw text.
- **Focus (open question).** `attach` takes `focused = 'raw'`: while the cursor
  is in the window its cells are drawn instead of the document. Hover attaches
  with it, so `K K` shows text that can be selected. Without it, the cursor is
  hidden over the document.
- **Hover detection (open question).** `vim.lsp.util.open_floating_preview` is
  wrapped once hover is turned on (`set_hover`, sent by the GUI from the
  `markdown-hover` option), and a float opened with `syntax == 'markdown'` is
  attached. Only checked with Neovim 0.9 headless so far; 0.12 and 0.13 still
  need checking.
- **Not done:** the wheel over a document in a float that takes no focus
  (step 7's second half); such a float is scrolled by Neovim only. Pictures
  in a float that is fading in do not rise with it.

