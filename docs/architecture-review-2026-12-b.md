# Architecture review, December 2026 (second pass)

A second survey of **deepening opportunities**, made at `d00611c`, after candidates 0–4, 6 and 7 of the [first review](architecture-review-2026-12.md) were done. It uses the same vocabulary (module, interface, deep/shallow, seam, adapter, leverage, locality) and the same rule for seams: one adapter makes a hypothetical seam, two make a real one.

Numbering continues from the first review, so "candidate 5" still means the frame plan.

## Status

| # | Candidate | Strength | Status |
|---|---|---|---|
| 8 | Bug: a full atlas crashes the renderer | — | done |
| 9 | One preview pane module | Strong (top pick) | done |
| 10 | Window geometry as a value | Worth exploring (do with 9) | done |
| 5 | Frame plan separate from GPU submission (from the first review) | Strong (was: worth exploring) | not started |
| 11 | Frame pacing as a pure policy | Worth exploring | partly done by the audit (`pacing.rs`, `reveal.rs`) |
| 12 | Typed calls into nvim | Worth exploring | not started |
| 13 | GUI overlays out of `EditorState` | Speculative | done by the audit (`editor::Overlays`) |

Update this table as candidates are taken, rejected or done.

A [third review](architecture-review-2026-12-c.md) at `d6a8852` continues this one: candidates 14–18.

## What changed since the first review

`App` went from 1,852 to 1,454 lines and from 29 `cfg` lines to 5. Extensions, options, grid images, the pointer, the server lifecycle and platform behaviour each have one module with tests. The number of `#[test]`s went from 101 to 143, and CI runs them on Linux, macOS and Windows.

What is left in `App` falls into three groups:

- **Preview orchestration**, about 200 lines: `refresh_preview`, `click_preview`, `on_preview`, `on_preview_msg`, `load_preview_images`, the `PreviewScroll` intent and `Effect::PanelWidth`.
- **Frame pacing and showing the window**: the `animating`, `vsync`, `refresh`, `key_sent` and `hidden_since` fields, `animation_frame_due`, `show_when_ready`, and the `RedrawRequested` and `VSync` arms.
- **Outgoing calls to nvim**: 13 `NvimCommand::Lua(...)` sites with Lua source or `_G.nvright_*` names in strings.

`Renderer` (`src/renderer/mod.rs`, 1,846 lines, 52 fields) is now the largest file and the one the first review's candidate 5 is about. It also owns the window's geometry (the panel split, grid size, panel rect, scrollbar width) and the preview's scroll easing, which is why candidates 9 and 10 touch it.

## 8. Bug: a full atlas crashes the renderer

`Renderer::render` (`src/renderer/mod.rs:456`) prepares the frame in three steps joined by `||`: `prepare_preview`, `update_rows`, `prepare_ui_images`. If one returns `AtlasFull`, it calls `clear_atlas` (which also empties `self.rows`) and tries the three again. If the second try fails too, it logs "the visible glyphs do not fit in the atlas" and carries on to `assemble`.

`assemble` then indexes the row cache with `self.rows[&r.id]` (line 1052), and so does the snapshot loop at line 504. A row is in the cache only if `update_rows` reached it:

- If `prepare_preview` fails on the second try, `||` skips `update_rows` entirely, and every row is missing.
- If `update_rows` fails part way, the rows of every later grid (and later rows of the same grid) are missing.

Either way the `HashMap` index panics and the window goes away.

The second try fails every time for a kitty graphics picture larger than the atlas: `Atlas::allocate` (`atlas.rs:188`) refuses anything 2,048 px or more in either direction, and `images::fit` clamps a fit only to its cell box. A snacks.image picture in a large float on a 4K or Retina screen (or a normal one at a high zoom) has a box that big. It can also happen when the visible text plus the preview's glyphs really don't fit, for example with CJK text at a high zoom.

This was found by reading the code, not by running it.

Quick fix, both parts:

- On a failed second try, draw what is there: skip rows that are not in the cache instead of indexing (or present the previous frame), so a full atlas never panics.
- Don't put pictures larger than the atlas in it: clamp the fit to the atlas size in `images::fit`, or draw large kitty pictures through `ImagePipeline` like preview pictures.

**Fixed:** on a failed second try, the three steps each run (no `||`), and `cover_missing_rows` gave every row left out of the cache an empty entry that the next frame builds again, so the frame draws what fit and nothing panics. (Candidate 5 later replaced `cover_missing_rows`: the frame plan draws a row that isn't in the cache as empty.) The second part was already in place: `images::MAX_FIT` (2,000 px) keeps fits smaller than the atlas.

A test that would have caught it needs candidate 5: with the frame plan apart from the GPU, "a picture larger than the atlas is not drawn and nothing panics" is a plain unit test.

## 9. One preview pane module (Strong, top pick)

**Files:**
- `app.rs`: `refresh_preview` 463, `click_preview` 493, `on_preview` 585, `on_preview_msg` 608, `load_preview_images` 637, `Intent::PreviewScroll` 1064, `Effect::PanelWidth` 422, the `UserEvent::Images` arm 1370, and the `set_panel(0.0)` in `NvimReattached`
- `preview/mod.rs` `Preview`: the `pub` fields `open`, `view`, `doc`, `manual_scroll` and `image_epoch`
- `renderer/mod.rs`: `panel_fraction`, `set_panel`, `panel_rect`, `preview_scroll`, and the scroll easing in `prepare_preview` 1354–1369
- `pointer.rs` `Panel`

**Problem:** the preview pane has four owners, and App moves state between them by hand.
- **Scroll** has two: `Preview` holds the target (`view`, `manual_scroll`, `target_scroll`), and `Renderer` holds the eased position (`PreviewPaint.scroll`). To scroll with the wheel, App reads the renderer's position and passes it to `preview.scroll_by`. An anchor click writes `preview.manual_scroll` directly.
- **Open** has two: `Preview.open`, and the renderer's `panel_fraction`, which App sets from `on_preview`, `apply_option(PanelWidth)` and `NvimReattached`, each followed by `sync_grid_size`.
- **Images:** App notices a new document by comparing `image_epoch` before and after `apply`, then clears the store's preview images. It also decides when an image result needs a new layout (`Done::Loaded` → `refresh_preview`, a failed download → `refresh_preview`).
- **Layout parameters** are put together in App from the renderer (panel width, scale, text size, mono family, font db), the config, the zoom, the highlight defaults and the image store.

None of this is tested. The tests in `preview::tests` cover parsing, layout and link targets, and `images::tests` covers the store, but not the rules in between. The last two preview changes each touched App, the renderer and the preview together: 08f8478 (`app.rs`, `images.rs`, `preview/mod.rs`, `renderer/mod.rs`) and e328858.

**Deepening:** a `PreviewPane` that owns whether the pane is open and how wide, the document, the scroll target and its easing, the layout requests and the loading of the document's images (through `&mut ImageStore`). It takes events: nvim `PreviewEvent`s, `PreviewMsg`s, image results, a change of fonts, zoom or width, wheel and click intents, and a tick with the time. It returns effects for App to carry out: the grid needs resizing, a redraw, a call into nvim (go to line, open file), open a URL. The renderer only paints a document at a rect and a scroll it is given.

**Dependency category:** in-process, with the layout worker and the downloads behind the `Sink` port that already exists (two adapters: the event loop proxy, and a recorder in tests).

**Tests:**
- opening the pane asks for a grid resize, and closing it asks again and clears the preview images
- a new path clears images and the manual scroll; the same path keeps both
- the wheel scrolls from the eased position and clamps at the end of the document
- a click on `#anchor` scrolls to the heading less one line; a click on text sends go-to-line
- layout is requested once per (text, parameters), and again when an image's size arrives
- reattaching closes the pane and drops everything

**Outcome:** `src/preview/pane.rs` holds `Pane`, App's only handle on the preview. `Preview` is now private to `preview`, with no `pub` fields.
- `Pane` owns whether the pane is open and its width (`set_width`, `fraction`), the panel rect (`set_geometry`), the document, the scroll target and its easing (`tick`, `scroll`), when to lay out again, and the loading of the document's images into the `ImageStore`.
- Its inputs are `on_nvim` (with `&mut ImageStore`), `on_msg`, `image_sized`, `set_look`, `wheel`, `click` and `reset`. It returns `Effect`s: `Resize`, `Redraw`, `GotoLine`, `OpenFile` and `OpenUrl`. `App::on_pane` carries them out, then calls `refresh_preview`.
- `Look` holds the layout inputs that come from outside the pane: scale, text size, families, hinting and the editor's default colours. The pane builds `Params` only when an input changed (a `stale` flag), so a flush with nothing new no longer builds the image-size map. That covers the second item under "Smaller things noticed".
- The renderer lost `panel_fraction`, `set_panel`, `panel_rect`, `grid_size`, `preview_scroll` and the scroll easing. `render` takes `Option<pane::Paint>` (rect, document, scroll), and `App` combines `Pane::tick` with `Renderer::animating`.
- `Intent::PreviewScroll` lost its `height`, because the pane knows its own rect.
- One behaviour change: an anchor click now stops one line of the preview's text above the heading. Before, it used the editor's text size.
- Tests are in `preview::pane::tests`: opening and closing resize the grid; closing clears the preview images; a new width resizes only while open; a new path clears images and the manual scroll, and the same path keeps both; the wheel scrolls from the eased position and clamps; easing ends at the target; clicks scroll to an anchor less one line, open URLs and files, or send go-to-line; layout is requested once per input, and again for a new look, width or image size; an old layout or download is dropped; reattaching closes the pane and drops everything.

## 10. Window geometry as a value (Worth exploring, do with 9)

**Files:**
- `renderer/mod.rs`: `grid_size` 257, `panel_rect` 275, `cell_size`, `bar_width` 852, `surface_size`, `panel_fraction`
- `app.rs`: `requested_grid`, `cell_sent`, `sync_grid_size` 940, `sync_cell_size` 999, `route` 1019 (which builds `pointer::Layout` from five renderer getters)

**Problem:** how the window is split into the editor grid and the preview panel is plain arithmetic on the surface size, the font metrics and the panel fraction. It lives in `Renderer`, so it can only run with a wgpu surface. `pointer::Layout` copies the results, and its tests build them by hand, so nothing checks that the grid size nvim is sent and the panel rect the pointer routes against agree (for example, that the column right of the last grid column belongs to the panel).

**Deepening:** a small `Geometry` value (surface size, cell size, scale, panel fraction) with `grid_size`, `panel_rect`, `bar_width` and `scissor`. The renderer keeps one and the pointer's `Layout` holds one. With candidate 9 the pane owns the panel fraction and gives it to the geometry.

**Dependency category:** in-process.

**Tests:** the panel starts where the grid ends; a grid never has zero columns or rows; the bar width follows the cell width.

This is small, and by the deletion test it mostly moves code. It is worth it as part of 9, which needs the panel rect without a renderer, and of 5.

**Outcome:** `src/geometry.rs` holds `Geometry { surface, cell, panel }` with `grid_size`, `panel_rect` and `bar_width`. `scissor` stayed in the renderer, and `scale` was left out because no rule needs it.
- `App::geometry` builds it from the renderer's surface and cell size and the pane's `fraction()`. `sync_grid_size` sends nvim its grid size and gives the pane its panel rect, both from the same value.
- `pointer::Layout` holds a `Geometry` in place of `cell`, `grid` and `bar_width`. The panel rect comes from it, and `Panel` keeps only the scroll, the text size and the document. The pointer test for the panel now uses a geometry with a panel. The drag test, which had sent column 35 to a grid with 30 columns, now stops at column 29, nvim's last column.
- Tests in `geometry::tests`: the panel starts where the grid ends, for a range of widths and fractions; without a panel the grid takes the whole width; a grid never has zero columns or rows; the bar width follows the cell width.

## 5. Frame plan separate from GPU submission (from the first review; now Strong)

The candidate stands as written in the first review. Since then:

- `animating` comes from nine sources: scrolling, the cursor, text fades, text slides, the preview scroll easing, floats opening, scrollbar fades, the backdrop fade, and the wallpaper fade-in. The last one is set inside `upload_preview_images` (line 1520), a function about uploading textures.
- `render` takes `&mut EditorState`: it drains `state.changes`, clears the dirty flags and interns the preedit's graphemes into `state.text`. The editor state is part of the frame's input and part of its output.
- Bug 8 can't be tested without it.

**Additional test:** a frame with more glyphs or a bigger picture than the atlas holds is planned without a panic.

## 11. Frame pacing as a pure policy (Worth exploring)

**Files:**
- `app.rs`: the fields `animating`, `vsync`, `refresh`, `key_sent` and `hidden_since`; `animation_frame_due` 893, `show_when_ready` 264, the `RedrawRequested` arm 1302–1327, the `VSync` arm 1406, the `Moved` arm (refresh rate), `MAX_KEY_WAIT` and `MAX_HIDDEN`
- `renderer/mod.rs` `last_present`
- `vsync.rs`

**Problem:** the rules behind the latency claim in the README are spread over App, the renderer and the vsync thread:
- an animation frame is skipped while a key is on its way to nvim (up to 50 ms), so the frame with the key's result isn't delayed by one
- a vsync tick right after a present is skipped
- the vsync thread runs while animating or while the window is still hidden, and without one App requests redraws in a loop
- the window is shown when a frame was presented at the window's size with the grid nvim was asked for, or after 1.5 s whatever happened

None of them are tested. A change to one of them shows up only as a number from `--latency`.

**Deepening:** a `Pacer` that takes what happened with the time (key sent, flush received, frame presented with whether it animates, vsync tick, refresh rate, window sized) and answers what to do (draw now, start or stop the vsync thread, show the window). App feeds it and carries out its answers. `VSync` stays as the adapter that produces ticks.

**Dependency category:** in-process, with a fake clock in tests.

**Tests:**
- a tick within 50 ms of a key does not draw; a flush clears the wait
- a tick within half a refresh of a present does not draw
- the vsync thread stops when nothing animates and the window is shown
- the window is shown after the first settled frame, or after 1.5 s without one

## 12. Typed calls into nvim (Worth exploring)

**Files:**
- `app.rs`: 13 `NvimCommand::Lua(...)` sites, and `DROP` (lines 98–135, the dropped-file and image-link Lua)
- the consts `links::OPEN`, `scrollbar::SCROLL_TO`, `clipboard::SAVE_IMAGE`, `appearance::CHANGED`, `preview::TOGGLE` and `distros::NEW`
- strings in `app.rs`: `"_G.nvright_preview.goto_line(...)"`, `"_G.nvright_preview.open_file(...)"`, `"if _G.nvright_settings then _G.nvright_settings() end"`, `"vim.g.nvright_cell = { ... }"`

**Problem:** candidate 1 made the messages nvim sends to nvright typed, routed and tested. The calls nvright makes into nvim are still Lua in strings, built in App.
- Several call a global that an extension defines when it is installed (`_G.nvright_preview`, `_G.nvright_new`, `_G.nvright_settings`). Nothing checks that the name matches, and only the settings call guards against the global being absent.
- `DROP` builds markdown image links in `app.rs`, while pasting an image as a link is in `clipboard.rs`: one feature ("images into markdown") in two places.
- The argument order of each chunk (`...`) is a contract between a Rust call site and a Lua string in another file.

**Deepening:** each extension also declares the calls it accepts. A typed `Call` (toggle preview, go to line, open file, scroll window to, open path at line, drop path, save pasted image, appearance changed, cell size, new window, open settings) turns itself into Lua and arguments in `nvim::ext`. App sends `NvimCommand::Call(call)`.

**Dependency category:** in-process; nvim is local-substitutable (headless nvim, as in `installs_in_headless_nvim_without_a_ui`).

**Tests:**
- every `_G.nvright_*` a call uses is defined by the source of an extension that is always installed, a string check like the existing one for notification names
- in headless nvim, after installing the extensions, each call runs without a Lua error

By the deletion test this is weaker than 9: the calls are one-liners, and the gain is mostly the contract test. Take it when the next feature adds a call.

## 13. GUI overlays out of `EditorState` (Speculative)

**Files:** `editor/mod.rs` `EditorState`; `app.rs` `on_nvim` (`Marks`, `MultiCursors`) and `on_ime`; `renderer/mod.rs` `assemble_preedit` 641, `push_scrollbar` 1546, `assemble` 1295

**Problem:** `EditorState` is the model of Neovim's UI that `apply` builds from redraw events. It also holds state that never comes from a redraw batch: the IME preedit, the multicursor cells, the scrollbar marks and their colours. App writes these `pub` fields directly. The marks of closed windows are pruned in App when the next marks event arrives.

**Deepening:** a separate `Overlays` value for what the GUI draws over the grids, with its own small interface (`set_preedit`, `set_mcursors`, `set_marks` that prunes), passed to the renderer next to the editor state. `EditorState` would then change only through `apply`.

**Dependency category:** in-process.

This mainly helps locality. Take it only together with 5, when the frame plan's inputs are defined anyway.

## Smaller things noticed

- `app.rs` has a `request_redraw` helper, but 18 places still write `if let Some(window) = &self.window { window.request_redraw(); }`.
- (Done with 9.) While the preview is open, `refresh_preview` runs on every flush and builds a new `Params`, including a `HashMap` of image sizes and the font family strings, just to compare it with the last one. It is cheap, but it is on the typing path. Candidate 9 can keep the parameters and update them when an input changes.
- `NvimReattached` resets App's state by hand (state, images, preview, cell size, animations, panel, grid). `Pointer` is not reset, so a drag held across `:restart` keeps the old grid's id. This is harmless in practice.

## Domain glossary additions

- **atlas**: the 2,048 × 2,048 texture that holds glyphs and kitty/ui.img pictures. `AtlasFull` makes the renderer clear it and try again once.
- **preview pane**: the preview's place in the window: open or not, its width fraction, the document drawn in it and its scroll. Different from **preview** (the markdown document and its layout).
- **geometry**: the window's split into the editor grid and the preview panel, in pixels and cells.
- **pacing**: when a frame is drawn: on a flush, on a vsync tick while animating, and not while a key is on its way.
- **overlay**: what the GUI draws over the grids that Neovim didn't send as grid content: preedit, multicursors, scrollbar marks.
