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
-- Draw window `win` as rendered Markdown, until it closes or shows another
-- buffer. `path`: the file relative images and links are relative to;
-- default: the buffer's name. Calling it again on an attached window makes it
-- rendered again, as if just attached.
_G.nvright_markdown.attach(win, { path = nil })
```

An attached window is either **rendered** (drawn by the GUI) or **raw**
(Neovim's cells, as today). Three rules, kept in `mdwin.lua`:

1. It starts rendered.
2. The first time the cursor enters it after it's attached (`WinEnter`), it
   turns raw. A hover is entered with `K K`. A slide window has the cursor
   before it is attached, so it is never entered and stays rendered.
3. While the cursor is in it, `<Tab>` toggles rendered and raw. The mapping is
   buffer-local, Normal mode, set on `attach`.

Leaving the window changes nothing. Raw is plain Neovim, so selecting,
searching, yanking and `gx` on a link work as they do today; Neovim 0.12's
`gx` follows a Markdown link from its visible text (`vim.ui._get_urls` reads
the `url` that the `markdown_inline` highlight query sets on link labels).

A plugin uses it like this, and does nothing outside nvright:

```lua
local md = rawget(_G, 'nvright_markdown')
if md then md.attach(win, { path = file }) end
```

For an attached window, the Lua side:

- sends `nvright_mdwin 'attach' { win, path, lines, hl, inset }`,
  where `hl` reuses the preview's fenced-code highlighting and `inset` is the
  border width on each side, from `nvim_win_get_config(win).border`;
- attaches to the buffer and sends the text again on change, debounced like
  the preview;
- sends `view { win, topline, botline, lines }` on `WinScrolled`;
- sends `rendered { win, on }` when rule 2 or 3 switches it;
- sends `detach { win }` on `WinClosed`, or when the window shows another buffer
  (`BufWinEnter`).

The code highlighting and theme functions in `preview/preview.lua` move to a
shared chunk loaded by both extensions, so the theme is sent once.

Rows made only of `─` are sent as `---`. Neovim's LSP floats draw thematic
breaks that way, and such a row is almost never meant as Markdown.

**Hover.** With `markdown_hover = true` (config file) or `--markdown-hover`,
nvright attaches hover windows itself. See
[the consumers proposal](proposal-markdown-windows-consumers.md).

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
  The width is the window's inner width in pixels, and the text size is the
  preview's (`preview_font_size`, else the editor's), so Ctrl +/- zoom scales
  it like everything else;
- works out the scroll from the window's view, with the preview's
  `scroll_for_view`;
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
- A raw window is drawn as an ordinary grid. In a rendered one, the cursor is
  not drawn.

A higher float, such as the command line or a notification, still covers the
document. A backdrop below it (slidedeck's at zindex 45) still dims what is
underneath.

#### 5. Input

Hover documentation links to reference pages (Microsoft Learn, docs.rs,
MDN), and those must open. From the keyboard: enter the hover (raw, by rule
2) and use `gx`. With the mouse, in a rendered window, in `pointer.rs`:

- A plain left click on a link in a window document follows it, as a click in
  the side preview does (`Pane::click`, `src/preview/pane.rs:245`). The
  pointer becomes a hand over links (`update_link_cursor`). The click is not
  sent to Neovim, so the hover stays open and focus stays where it was.
- The target goes through `preview::link_target`: a web URL opens through
  `App::follow` and `Desktop::open_url`, like Ctrl+click on a URL in the grid,
  so it opens in the Windows browser from WSL and respects `--hidden`. A
  `#heading` scrolls the window to it, by asking Neovim to set the window's
  view. A relative file opens in Neovim, relative to `path`.
- Any other click, and the wheel, go to Neovim as now. Neovim scrolls the
  float, and the document follows the view.

The links' rects are already in `Document::links`, and `Document::link_at`
finds one under a point. What is new is finding the window document under
the pointer: the grid under the pointer (`EditorState::grid_at`), then that
grid's document, then the point relative to its inner area and scroll.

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
4. **The `mdwin` extension**: the Lua API, events and `MarkdownWindows`.
5. **Links** in window documents.
6. **Hover**, behind `markdown_hover`, and the opt-in in slidedeck.nvim. Hover
   ships only with step 5.

Steps 1 to 3 are refactors that make the side preview the first user of the
new path. User-visible work starts at step 4.

## Open questions

- **Text size in hover.** Neovim sizes hover floats for the raw text in the
  cell font. Proportional text at the same size is usually narrower, so it
  fits, but tables and code blocks can be wider; they scroll with the
  window.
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

