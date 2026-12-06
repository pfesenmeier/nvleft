# Architecture review, December 2026

A survey of **deepening opportunities**: places where shallow modules could become deep ones. It was made at `9fec2e4` with Matt Pocock's `improve-codebase-architecture` skill. Later sessions can pick one candidate, then grill through it with the `grilling` and `domain-modeling` skills before changing any code.

Vocabulary (from the `codebase-design` skill):

- **Module**: anything with an interface and an implementation.
- **Interface**: everything a caller must know, including types, invariants, ordering and error modes.
- **Deep / shallow**: much behaviour behind a small interface, or an interface nearly as big as the implementation.
- **Seam**: where an interface lives.
- **Adapter**: a concrete thing that satisfies an interface at a seam.
- **Leverage**: what callers gain from depth.
- **Locality**: what maintainers gain from depth.

The rule for seams: one adapter makes a hypothetical seam, two adapters make a real one.

## Status

| # | Candidate | Strength | Status |
|---|---|---|---|
| 0 | Bug: `:Nvright set ui-img` / `multicursor` | — | fixed by 2 |
| 1 | One module per nvim-side extension | Strong | done |
| 2 | One option registry | Strong (top pick) | done |
| 3 | One image residency module | Strong | done (grid images; preview textures not yet) |
| 4 | Pointer routing out of App | Strong | done |
| 5 | Frame plan separate from GPU submission | Worth exploring | not started |
| 6 | Server lifecycle behind a port | Worth exploring | done (pure machine; no port) |
| 7 | Desktop-shell seam for platform behaviour | Speculative | done for app.rs/main.rs (pure rules; no recording adapter) |

A [second review](architecture-review-2026-12-b.md) at `d00611c` continues this one: candidates 8–13, and new evidence for 5.

Update this table as candidates are taken, rejected or done. If a candidate is rejected for a reason a future review would need to know, record it as an ADR in `docs/adr/`.

## Overall finding

`App` (`src/app.rs`, 1,852 lines, about 55 fields, 29 `cfg` blocks) is the only place where the nvim, editor, renderer, preview and kitty modules meet, so most features land in it as shotgun surgery. Of the commits that changed the busiest files, 11 changed `app.rs` together with `renderer/mod.rs`, `handler.rs` or `session.rs`. Tests exist only for pure helpers and parsers. `session.rs`, `handler.rs`, App's mouse handling and the stateful parts of `Renderer::render` have none. `EditorState` is the deepest module, with 12 tests, but every field is `pub` and App writes to `ui_images`, `images`, `marks`, `mcursors` and `preedit` directly.

Busiest files by commit count: `app.rs` 23, `renderer/mod.rs` 15, `config.rs` 15, `nvim/session.rs` 14, `main.rs` 14, `nvim/handler.rs` 11, `editor/mod.rs` 8.

## 0. Bug: two boolean options can't be set with `:Nvright set`

`settings::OPTIONS` declares `ui-img` and `multicursor` as `Kind::Bool`, and `Config::set_flag` handles both. But `Config::set_value` (`src/config.rs:335`) only sends a fixed list of keys to `set_flag`: `floating-shadow | multigrid | blur | system-background | titlebar-colors | font-smoothing`. Both keys therefore fall through to `Config::set`, which has no case for them and fails with `unknown option`. The path is `App::set_option` (`src/app.rs:429`) → `config.set_value`.

This was confirmed by reading the code, not by running the app. The test `every_option_has_a_value` only checks `get`.

Quick fix: add the two keys to the list. The fix that stops this class of bug is candidate 2.

## 1. One module per nvim-side extension (Strong)

**Files:**
- `nvim/session.rs` `install_lua`: 11 `exec_lua` calls, plus the consts `WHEEL`, `MCURSOR`, `DOCK` and `EXIT_WITH_*`
- `nvim/handler.rs` `handle_notify` (12 `nvright_*` arms) and `handle_request`
- `app.rs` `UserEvent` (26 variants) and `user_event` (around lines 1611–1733)
- the `LUA` and `parse_notification` items in `scrollbar.rs`, `jumplist.rs`, `ui_img.rs`, `kitty.rs`, `preview/mod.rs`, `distros.rs` and `settings.rs`
- the `*.lua` files

**Problem:** every nvim-side feature has its code in 4–5 places: the Lua source, its install call, a handler arm, a `UserEvent` variant and an App arm.
- Kitty graphics (8389151), the scrollbar (f8066dd), the jump list (1e9bf03), ui.img (6047bf1), multicursors (c34b177) and `:Nvright` (96363eb) each changed `handler.rs`, `session.rs` and `app.rs` together.
- The `:connect` commit (5a5816c) had to switch `vim.rpcnotify` to `pcall(vim.rpcnotify, ...)` by hand in kitty.lua, mcursor.lua and ui_img.lua. "Hooks survive the UI leaving" is one invariant, but nothing holds it in one place.

**Deepening:** each extension owns its Lua source, its install condition, the decoding of its notification and the domain event it produces. One shared Lua helper owns the channel and the safe-notify rule. The handler only routes a name to an extension, and App receives typed events.

**Dependency category:** decoding is in-process; nvim is local-substitutable (headless nvim).

**Tests:**
- for each extension, "notification args in → event out"
- every registered extension has a handler
- optionally, a headless-nvim test that each hook installs and survives detach

**Outcome:** `nvim/ext.rs` holds the `Extension` descriptor and the registry `ext::ALL`, in install order. Each extension states its name, its Lua, when it is installed (`enabled`, from `LuaFeatures`), extra install arguments, the notification and request names it sends, and how those decode into a `NvimEvent` or `NvimRequest`. The extensions with a module of their own declare `EXTENSION` there: `preview`, `scrollbar`, `jumplist`, `ui_img`, `kitty`, `distros` and `settings`. The wheel, multicursor and Dock extensions are declared in `ext.rs`, and the wheel Lua moved to `wheel.lua`.
- Every source runs after a one-line prelude that owns the channel and defines `rpc_notify` and `rpc_request`, which are `pcall`-wrapped. Sources no longer call `vim.rpcnotify` themselves. Line numbers in Lua errors still match the files.
- `install_lua` is a loop over `ext::installed`. `g:nvright_distros` is now set by the `:NvrightNew` Lua from an install argument, not by a separate `set_var`.
- `handle_notify` and `handle_request` look the name up and route it. They match on names only for `redraw` and `nvim_error_event`.
- The 11 per-feature `UserEvent` variants became one, `UserEvent::Nvim(NvimEvent)`, handled in `App::on_nvim`. `SettingsRequest` moved to `settings.rs`.
- Tests in `nvim::ext::tests`: each name is routed to exactly one extension; every name a Lua source sends is registered by that extension, and every registered name is sent; no source bypasses the helpers; features pick what is installed; decoding for the wheel, multicursors and badge. `kitty` and `settings` have their own decode tests. `installs_in_headless_nvim_without_a_ui` loads every extension in `nvim --headless` with a channel id that is not there. It is skipped when `nvim` is missing or older than 0.10.

## 2. One option registry (Strong, top pick)

**Files:**
- `settings.rs` `OPTIONS`
- `config.rs`: `set_flag` 316, `set_value` 335, `get` 349, `reset` 398, `set` 438
- `app.rs` `set_option` 429–501, which applies live side effects by matching on option names
- `Renderer::apply_config`

**Problem:** each option name is a string literal in up to 7 places. For example, `"blur"` appears at config.rs 324, 337, 378 and 416, settings.rs 41, and app.rs 469 and 472. Adding `:Nvright` touched 12 files, and the duplication produced bug 0.

**Deepening:** one descriptor per option that holds its kind, parsing, `get`, `reset` and TOML serialisation. `Config::set` returns a "what changed" set (font, wallpaper, panel, window chrome, renderer timings), and App applies that set in one place, with no string matching.

**Dependency category:** in-process.

**Tests:** a table test over every entry in `OPTIONS`: parse a sample value, read it back with `get`, reset it, and check the TOML line. Bug 0 fails this test.

**Outcome:** each `settings::Opt` now holds its parse, `get` and `reset` (through the `opt!` macro) and an `Effect`. `live` is derived from the effect (`Effect::Restart` means not live). `Config::set` and the boolean flags (`--x` / `--no-x`, TOML booleans) look options up in the registry, and only CLI-only keys (`log`, `bg`, `wsl`, `distro`, `cwd`, `latency`, `no-wsl`, `hidden`, `wait`) are matched by name. `App::apply_option` matches on `Effect`, not on names. The test is `settings::tests::every_option_round_trips`.

## 3. One image residency module (Strong)

**Files:**
- `kitty.rs` `Kitty` (`fit`, `load_bytes`, `forget`, `feed` → `Outcome`)
- `EditorState.images` / `.ui_images`
- `Renderer.kitty_images` (absent / pending / ready), `take_missing_images`, `add_image`, `forget_images`, `images_moved`, `atlas.forget_images`
- preview `take_wanted` / `take_uploaded`
- `app.rs`: `on_ui_img` 1015, `on_kitty` 1050, the `RedrawRequested` pull loop around 1556–1566, the `KittyFitted` arm, and the `NvimReattached` reset around 1624–1639

**Problem:** one image's life spans 3 owners. Forgetting an image takes `kitty.forget`, removing it from `state.ui_images`, and `renderer.forget_images`, and App repeats this by hand in two places. Fitting is a pull loop: render → `take_missing_images` → `kitty.fit` → worker → `KittyFitted` → `add_image` → `rows.clear()`. Preview textures use a second, parallel pull protocol, which e328858 had to change in both the renderer and App.

**Deepening:** an image store. Its interface takes image data, placements and forget-by-id or forget-all, and returns fitted drawables on demand. It owns decoding, fitting, residency and eviction. Only the GPU upload sits behind an adapter.

**Dependency category:** in-process plus a worker thread; GPU upload as an adapter.

**Tests:**
- a forgotten image is never drawn
- fitting is requested once
- reattach drops everything

None of these need a GPU.

**Outcome:** `src/images.rs` holds `ImageStore`, which owns grid images, meaning kitty graphics and `vim.ui.img`, from the notification until they are forgotten. That covers the kitty protocol state and placements, the ui.img images, decoding and fitting through a worker port, and the fitted pictures. App gives it events (`on_kitty`, `on_ui_img`, `fitted` from the worker, `reset` on reattach) and asks for a redraw when it says so. App no longer forgets anything by hand.
- The worker port is a `Fn(Job)` closure. `ImageStore::spawn` adapts it to the worker thread, and the tests record the jobs instead.
- Each load gets a fresh `Serial`, so a fit that arrives after its picture was replaced or deleted matches nothing and is dropped. `ui_img::image_key`, which shared the kitty id space, is gone.
- The renderer reads the store through `&ImageStore`: `kitty(id, placement, cell)` for placeholder cells and `ui(cell)` for ui.img pictures. A lookup that misses requests the fit itself, once, so the `take_missing_images` → `kitty.fit` → `add_image` pull loop is gone, along with `kitty_images`, `forget_images` and `images_moved`.
- `revision()` replaces the calls that cleared the row cache. The renderer clears its rows when the revision changes. Moving a ui.img picture doesn't change the revision, because those pictures are not drawn in rows.
- The atlas keys pictures by `Weak<Fitted>`, so a picture the store drops is evicted on the next revision change (`drop_dead_images`), with no forget call.
- `kitty::Kitty` is now only the protocol. `feed` returns the loads it found, and decoding and fitting moved to `images.rs`.
- Tests are in `images::tests`: fitting is requested once; a forgotten image is never drawn, and its late fit is dropped; the atlas lets go of forgotten pictures; moving a ui.img picture keeps its fit; reattaching drops everything. `kitty::tests::transmissions_become_loads` covers the protocol side.
- Preview images went into the store in a second step, so the `take_wanted` / `take_uploaded` handoff and `Preview`'s own loader thread are gone. `Preview` only lays out, resolves an image's url (`image_source`) and downloads web images (`PreviewMsg::Downloaded`). App feeds the store: `want_preview` once per url, then `load_preview` with the bytes or `fail_preview`, and `clear_preview` when the document changes or the preview closes. The worker reports each picture's natural size (`Done::Loaded`), and `preview_sizes()` supplies the layout's `Params::images`.
- The renderer asks `preview(url, w, h)` for the fit of each visible picture's box. While a new size is on its way, the lookup returns an older fit to stretch, so resizing doesn't flash. `end_frame()` then drops the fits that a drawn fit replaced. Preview fits don't change the revision, because they are not drawn in rows. Their textures stay in the image pipeline, not in the atlas, and are keyed by `Weak<Fitted>`, so a texture goes when the store drops its fit. Textures for pictures that are off screen are dropped after 2s, and coming back re-uploads them from the store without decoding again. A picture is decoded once per document, at full size, with SVGs drawn at 2x using the preview's fonts (`set_fonts`).
- Preview tests are in `images::tests` as well: sizes are reported, preview fits don't rebuild rows, a resized picture stretches its old fit until the new one replaces it, a picture drawn at two sizes keeps both fits, and clearing forgets everything.

## 4. Pointer routing out of App (Strong)

**Files:** `app.rs`
- `mouse_cell` 1072, `send_mouse` 1084, `window_rect`, `bar_at`, `set_bar_hover`, `drag_bar`, `link_under_mouse`, `follow`
- `on_mouse_button` 1194–1260, `on_mouse_move`, `update_pointer`, `on_wheel` 1312–1366
- about 14 fields: `mouse`, `dragging`, `drag_grid`, `bar_hover`, `bar_drag`, `bar_sent`, `link_click`, `pointer_on_link`, `scroll_accum`, `zoom_accum`, `wheel_lines`, `last_mouse_cell`, …

**Problem:** a press goes through five priority rules: scrollbar drag, Ctrl+click link, preview panel, nvim mouse with the multigrid `drag_grid` offset, and wheel/zoom accumulation. These rules read Renderer getters (`cell_size`, `bar_width`, `panel_rect`) and EditorState fields (`grid_at`, `placements`, `viewports`). Only `scrollbar::top_at` and `links::at` have tests; the routing between them has none.

**Deepening:** a pointer module. It takes pixel events plus a read-only layout snapshot and returns intents: `NvimMouse`, `ScrollbarTo`, `FollowLink`, `PreviewClick`, `Zoom` and `SetCursorIcon`. App carries out the intents.

**Dependency category:** in-process.

**Tests:** scripted gestures, for example:
- a drag that starts on the scrollbar never sends nvim input
- wheel fractions add up to a whole notch
- a multigrid drag that leaves its grid keeps the offset it started with

**Outcome:** `src/pointer.rs` holds `Pointer`, which owns the gesture state: the position, the held button, the multigrid drag grid and its offset, scrollbar hover, drag and last sent line, the link click, the link cursor, and the wheel and zoom remainders. App moved about 14 fields and 11 methods into it.
- Every event (`moved`, `button`, `wheel`, `modifiers`) takes the `Mods` and a `Layout` and returns `Intent`s. `Layout` is a read-only snapshot that App builds per event: `&EditorState`, the cell size, the grid size sent to nvim, multigrid, the scrollbar width, and the preview `Panel` (its rect, scroll, text size and document).
- The intents are `Mouse`, `ScrollbarTo`, `FollowLink`, `PreviewClick` (in document coordinates), `PreviewScroll`, `Zoom` (whole steps), `BarHover`, `LinkCursor` and `Latency`. `App::route` builds the layout and `App::carry_out` performs each intent. `follow` and `click_preview` stay in App, because they open URLs and files.
- Two bugs were fixed in the move:
  - With multigrid, the release that ends a drag was routed to the grid under the pointer, because the held button was cleared before the release was sent. It now keeps the drag grid's offset, as the drag events did.
  - Releasing a scrollbar drag away from the bar left the bar highlighted as dragged. The flag was cleared before the hover was compared, so no update was sent. The release now always tells the renderer.
- Tests are in `pointer::tests`, with no window or GPU: a drag that starts on the scrollbar sends no nvim input and scrolls monotonically; hovering a scrollbar highlights it once; wheel fractions add up to a whole notch, and `'mousescroll'` sets the lines per notch; the primary modifier with the wheel zooms by whole steps; a multigrid drag that leaves its grid keeps its offset through the release; moves within a cell are sent once; a primary click on a URL follows it and its release goes nowhere; the preview panel takes clicks and the wheel, but a drag from the editor still reaches nvim over it.

## 5. Frame plan separate from GPU submission (Worth exploring)

**Files:** `renderer/mod.rs`
- `Renderer`: about 55 fields, 35 pub methods
- `render` 414–616 mixes animation bookkeeping (`scrolling`, `fades`, `slides`, `float_since` / `float_group`, `backdrop_level`, bar fades) with wgpu passes
- `assemble` 948–1337
- `open_floats` 805

**Problem:** the behaviour users notice can only be exercised with a wgpu surface: the float fade, which skips floats that open at the cursor (82897db); the text fade and slide; scroll animation; and the `animating` flag that drives vsync. Only the leaf math in `animation.rs` has tests.

**Deepening:** a frame plan module. It takes editor changes and the current time, owns the animation clocks, and returns instances, segments and `animating`. The renderer keeps the atlas, pipelines, passes and readback.

**Dependency category:** in-process; GPU local-substitutable but not needed for most tests.

**Tests:** step a fake clock and check:
- the float alpha
- the slide offset ends at zero
- `animating` turns false
- a float that opens at the cursor is not animated

## 6. Server lifecycle behind a port (Worth exploring)

**Files:**
- `nvim/session.rs` `session` 36–190: loop state `first_server`, `bridged`, `tie_to_gui`, `leave_on_quit`; `Outcome`; `KeptServer::close`
- `handler.rs` `Handoff` / `detached`
- `app.rs` `NvimReattached` around 1624

**Problem:** the rules for start, `:restart`, `:connect`, leave and quit are a state machine of three booleans woven into async I/O. Neither file has tests, and the orphaned-server fix (916c7f2) was found by using the app. Reattaching resets 6 things in App by hand.

**Deepening:** a pure lifecycle machine (event → action) driven through a `ServerConn` port. nvim-rs plus the bridge is the production adapter, and a fake is the test adapter. One "reset for new server" call goes to the other modules.

**Dependency category:** ports & adapters.

**Tests:** scenario tables, for example:
- connect, connect back, close the window → the first server gets SIGTERM
- restart, then leave → untie and keep it running

**Outcome:** `nvim/lifecycle.rs` holds `Lifecycle`, a pure machine that `session.rs` drives. The three booleans became `Via` (`Start`, `Restart` or `Connect`: how the window reached its server) and `first_kept`.
- It answers `ties()` (exit with nvright's process, or with the last UI) and `leave_on_quit()` for the server just attached. `ended(Ended)` returns a `Step`: `Attach { release, via, addr }` or `Finish { release, close_first }`. `Ended` is `Left` or `Closed(next server)`.
- `Release` says what happens to the server being left: `Untie` (drop the exit-with-GUI hook and disconnect, so it keeps running), `Keep` (the first server after `:connect`) or `Reap` (wait for its process).
- The session loop starts processes, runs the I/O and carries out each step. It no longer decides anything, and the `unreachable!` for a `:connect` wake without an address is gone.
- No `ServerConn` port was added. The decisions are all in the machine, so the scenario tests need no fake connection, and the remaining loop is I/O only. A port would have one real adapter, which makes it a hypothetical seam.
- `NvimReattached` was already the single reset call in App, so it was left as it is.
- Tests in `nvim::lifecycle::tests` are scenario tables: quitting the first server waits for it; `:connect` keeps the first server and closing the window stops it (the orphaned-server bug, 916c7f2); connecting back to the first server and closing still stops it; `:restart` ties each new server to the window; `:restart` then `:connect` unties that server and leaves it running; a connected server that quits still stops the first; restarting a connected server keeps the first until the end; the first server is kept only once.

## 7. Desktop-shell seam for platform behaviour (Speculative)

**Files:**
- `app.rs`: 29 `cfg` blocks, including `init` 243–323, `on_badge`, `update_titlebar`, `exiting` 1594, the `Recent` arm, `ctrl_down` and `mac_option_as_alt`
- `window_state.rs`, `macos.rs`, `jumplist.rs`
- `clipboard.rs` (10 `cfg`), `nvim/launch.rs` (10 `cfg`)

**Problem:** the macOS port (75ed895) touched 16 files. Rules such as the titlebar colour (from colorscheme, dark mode and opacity) sit inside `#[cfg(macos)]` blocks, so they can't be tested on other platforms.

**Deepening:** one shell module whose pure decisions are shared, with one adapter per OS plus a recording adapter for tests.

**Dependency category:** ports & adapters.

**Outcome:** `platform/` holds the window and app-shell behaviour that differs by OS. `platform/mod.rs` is the only place with `cfg`s: each function exists on every OS and dispatches to `platform/windows.rs` or `platform/macos.rs` (the old `macos.rs`), or does the fallback inline. `app.rs` went from 17 `cfg` blocks to 5 (the `UserEvent` dead-code attributes and the WSL path rule); `main.rs` has only the subsystem attribute.
- Moved in: window attributes (icon, taskbar, transparency, Option as Alt), the menu bar, cloaking, blur, the saved placement, `ctrl_down`, recent items, the Dock badge, the title bar, `detach`, the event loop setup, and the preview font fallback.
- Pure rules compiled and tested on every OS: `titlebar_color` (enabled, opacity, drawn, background, dark mode), `badge_label`, `is_dark`. `App::update_titlebar` now runs everywhere; `set_titlebar` is a no-op off macOS.
- No recording adapter. The rules are plain functions, so their tests need no fake, and a trait over the system calls would have one real adapter per build.
- Left alone: `clipboard.rs`, `nvim/launch.rs`, `renderer/`, `snapshot.rs`. Each already holds one feature with its per-OS backends side by side, and `launch.rs` mostly uses `cfg!`, which compiles on every OS.

## Domain glossary (draft)

There is no `GLOSSARY.md` yet. These terms come from the code; promote them when a candidate is taken up.

- **grid**: a Neovim ext_linegrid surface (`GridId`, `MAIN_GRID` = 1). With multigrid there is one per window, float and message area.
- **cell / row**: `Cell{text, hl}`, `Row{id, cells, dirty}`.
- **redraw batch**: the `RedrawEvent`s up to `Flush`, sent as `UserEvent::Redraw`.
- **placement**: where a grid sits (row, col, layer = Window or Float). Different from a *kitty placement*.
- **float**: a floating window grid; it fades in and casts a shadow.
- **viewport / marks**: per-window scroll state; scrollbar marks for search, diagnostics and git.
- **session / server / bridge**: the nvim process the window is attached to. `:restart` and `:connect` hand off to a new server through the bridge.
- **first server**: the server this window started. It is kept after `:connect` (`KeptServer`).
- **handoff / detached**: the state shared between the handler and the session loop during `:connect`.
- **lifecycle / via / release**: `Lifecycle` decides what happens to each server. *Via* is how the window reached its server; a *release* is what happens to a server the window leaves (untie, keep or reap).
- **nvim-side Lua**: code installed by `install_lua`. It calls back through `nvright_*` notifications.
- **preview / panel**: the markdown preview pane on the right.
- **kitty graphics**: snacks.image pictures sent through the kitty protocol and fitted to cell boxes (`FitKey`, `Fitted`).
- **ui.img**: images from Neovim 0.13's `vim.ui.img`.
- **image store / serial / fit**: `ImageStore` owns grid images and the preview's images. A *serial* names one loaded picture. A *fit* is that picture scaled to a box of pixels (`FitKey` = serial, width, height).
- **wallpaper**: the background image under the text.
- **jump list / recent**: recent files in the OS jump list or Dock.
- **extension**: an entry in `nvim::ext::ALL`, nvim-side Lua plus the decoding of what it sends.
- **pointer / intent**: `Pointer` routes mouse events against a `Layout` snapshot and returns `Intent`s for App to carry out.
- **Nvright option**: an entry in `settings::OPTIONS`, editable live with `:Nvright`.
