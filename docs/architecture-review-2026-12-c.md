# Architecture and data modeling review, December 2026 (third pass)

A third survey, made at `d6a8852`, after the [data modeling audit](data-modeling-audit-2026-12.md) was carried out. It uses the vocabulary of the [first review](architecture-review-2026-12.md) (module, interface, deep/shallow, seam, adapter, leverage, locality) and its rule for seams: one adapter makes a hypothetical seam, two make a real one. Numbering continues from the [second review](architecture-review-2026-12-b.md).

## Status

| # | Candidate | Strength | Status |
|---|---|---|---|
| 8 | Bug: a full atlas crashes the renderer (from the second review) | — | done (see the second review); with 5, the frame plan leaves out rows missing from the cache, and the test it asked for is in `renderer::plan::tests` |
| 14 | Bug: preview links don't open on macOS, and ignore `--hidden` | — | done |
| 15 | Desktop side effects behind one port, with a quiet adapter for `--hidden` | Strong (top pick) | done |
| 16 | The server's file system as one session value | Worth doing | not started |
| 17 | The renderer's cache keys as values | Worth exploring (do with 5) | done, with 5 |
| 18 | Which server an event or command belongs to | Speculative | not started |

Update this table as candidates are taken, rejected or done.

Status of the earlier candidates that are still open:

| # | Candidate | Status now |
|---|---|---|
| 5 | Frame plan separate from GPU submission | done, with 17. See the outcome under 17. |
| 11 | Frame pacing as a pure policy | partly done: `pacing::Pacing::frame_due` and `reveal::Reveal` are pure and tested. Starting and stopping the vsync thread is still in the `RedrawRequested` arm. |
| 12 | Typed calls into nvim | not started. Still 13 `NvimCommand::Lua` sites in `app.rs`. |
| 13 | GUI overlays out of `EditorState` | done by the audit (`editor::Overlays`). |

## What changed since the second review

`App` went from 1,454 to 1,365 lines. Its state is grouped by lifetime (`Session`, `Shown`, `Os`, `Reveal`, `Pacing`), a server change is `self.session = Session::default()`, and everything derived is pushed from one `reconcile()`. `EditorState::apply` returns a `Flushed` value and the renderer reads a `Scene`, so the editor state no longer has two writers. There are 163 `#[test]`s, up from 143.

The middle of the program, which the audit called a bag of fields, now has the same shape as its edges: inputs as a value, a function, outputs as a value. What is left is at the **outer edge, where nvright touches the desktop and the file system**. There, one fact is still decided in several places:

- whether this run may touch the desktop (`config.hidden`, checked at 13 sites);
- how a URL is opened (two functions);
- where the server's files are on this machine (four functions, and the WSL distro sent by four extensions).

Both bugs below come from that duplication.

## 14. Bug: preview links don't open on macOS, and ignore `--hidden`

There are two `open_url` functions:

- `links::open_url` (`src/links.rs:73`), used for Ctrl+click on a URL in the grid: `ShellExecuteW` on Windows, `open` on macOS, `xdg-open` elsewhere.
- `preview::open_url` (`src/preview/mod.rs:550`), used for a click on a link in the preview (`pane::Effect::OpenUrl` → `App::on_pane`, `app.rs:550`): `rundll32.exe` on Windows and `xdg-open` on **every** other platform, macOS included.

macOS has no `xdg-open`, so clicking a link in the preview on a Mac fails with only a `preview: … not opened` warning in the log. It has been like this since the first commit (`222195d`).

The two paths also differ on `--hidden`. `App::follow` (`app.rs:1005`) checks `config.hidden` before opening a URL. `App::on_pane` doesn't, so a test run with `--hidden` that clicks a preview link opens a real browser.

This was found by reading the code, not by running it on a Mac.

Quick fix: delete `preview::open_url` and send `pane::Effect::OpenUrl` through the same code as `Link::Url` in `App::follow`. The fix that stops this class of bug is candidate 15.

## 15. Desktop side effects behind one port (Strong, top pick)

**Files:**
- `app.rs`: `config.hidden` at lines 242, 244, 280, 313, 582, 600, 732, 740, 1005 and 1249; `attention`, `on_badge`, `follow`, the `Recent` and `Spawn` arms of `on_nvim`, `exiting`, `on_pane` (`OpenUrl`)
- `platform/mod.rs`: `set_badge`, `note_recent`, and the `hidden` checks at lines 46 and 81 and in `window_attributes`
- `links::open_url`, `preview::open_url`, `distros::spawn`, `jumplist::Recent::{save, publish}`, `WindowState::save`
- `platform/macos.rs:449` (`config.hidden` decides whether to detach)

**Problem:** `--hidden` is "for automated tests: never shown or focused, no window.toml". It actually means *this run must not touch the desktop*, but nothing holds that rule in one place. Each side effect that reaches outside the window checks it on its own:

| Side effect | Checks `hidden`? |
|---|---|
| open a URL from the grid | yes (`follow`) |
| open a URL from the preview | **no** (bug 14) |
| Dock badge | yes (`on_badge`) |
| bounce the Dock icon / flash the taskbar | yes (`attention`) |
| recent files and the jump list | yes (the `Recent` arm) |
| open a new window in a distro | yes (the `Spawn` arm) |
| open a new window from the menu (`MenuAction::NewWindow`) | **no** (no menu in a hidden run, so harmless today) |
| save `window.toml` | yes (`exiting`) |

Each new feature that talks to the OS is one more place to remember the check, and bug 14 is what forgetting looks like. None of these rules are tested: `App` can only run with a window and a GPU, and the effects happen at the call site.

The same functions are also where nvright differs by platform, which is why `platform/mod.rs` exists. The first review's candidate 7 moved the *rules* into `platform` ("pure rules; no recording adapter"). The effects themselves are still free functions.

**Deepening:** a `Desktop` port that owns every effect outside the window:

```rust
pub trait Desktop {
    fn open_url(&self, url: &str);
    fn set_badge(&self, errors: u64, percent: Option<u8>);
    fn request_attention(&self, window: &Window);
    fn note_recent(&self, event: &RecentEvent);
    fn spawn_window(&self, distro: &str);
    fn save_place(&self, place: WindowState);
}
```

Adapters:
- `Real`: today's code, with the platform differences inside it (one `open_url`).
- `Quiet`, for `--hidden`: logs each call and does nothing.
- a recorder in tests.

`App` holds a `Box<dyn Desktop>`, chosen once in `App::new` from `config.hidden`. Every `if !self.config.hidden` around an effect is deleted. Only window creation (whether to show or focus it) still reads the flag, because that is about the window, not the desktop.

The real and quiet adapters already exist in practice, spread over the `if`s, so this seam is real by the rule above. It also gives the "when to draw attention" rule (the error count rose, the window isn't focused) a place to be tested: today it is split between `on_badge` and `attention`.

**Dependency category:** in-process; the OS behind an adapter.

**Tests:**
- with the quiet adapter, no call reaches the OS: by construction, not by checking each site
- a rising error count asks for attention once, a falling or equal one doesn't, and neither does a rising one while focused
- a preview link and a grid link both arrive at `open_url` (bug 14)

**Cost:** about 60 lines moved, one trait, one `Box`. By the deletion test it is deep enough: deleting `Desktop` puts 10 checks back into 8 call sites.

**Outcome:** bug 14 was fixed first, on its own (`preview::open_url` deleted; a preview link goes through the grid's code). Then `src/desktop.rs` took every effect outside the window:

- `Desktop` has `open_url`, `set_badge`, `request_attention`, `note_recent`, `forget_recent`, `spawn_window`, `saved_place` and `save_place`. Reading `window.toml` joined the list, because "no window.toml" covers loading it too, and the jump list's answer (`JumpListRemoved`) became `forget_recent`, because the recent-items list is now held by the adapter instead of `App`.
- `Real` holds today's code: `links::open_url` moved into it (one `open_url`, which now reaps the opener on macOS and Linux as the preview's did), and so did the recent-items bookkeeping from the `Recent` arm. The per-OS calls still go through `platform`.
- `Quiet` logs and does nothing. `desktop::new(hidden, proxy)` picks the adapter once, in `App::new`.
- `App` lost `recent` and every `config.hidden` check around an effect: `follow`, `on_badge`, `attention`, the `Recent` and `Spawn` arms, `exiting`, and the `WindowState::load` filter in `init`. `MenuAction::NewWindow` now goes through the port too. What still reads `hidden` is about the window: `with_active`, showing it (`init`, `show_when_ready`), `platform::window_attributes`, `window_created` (the menu bar), `configure_event_loop` (the snapshot hook) and `macos::detach`.
- The attention rule is `desktop::errors_want_attention(before, now, focused)`, tested in `desktop::tests`.

Not done: a recording adapter. The tests the candidate listed for it (a preview link and a grid link both reach `open_url`) need `App` without a window, which nothing provides yet. Both call sites call the same method, and there is one `open_url`, so bug 14 can't come back in the same form.

## 16. The server's file system as one session value (Worth doing)

**Files:**
- `kitty::host_path` (`kitty.rs:314`), used for kitty images and the `nvright_image_size` request
- `settings::windows_path` (`settings.rs:465`), used by `App::set_option` for `Kind::Path` options
- `preview::resolve_file` (`preview/mod.rs:576`), used for the preview's images
- `nvim::launch::nvim_path` and `parse_wsl_unc` (`nvim/launch.rs`), the other direction, for dropped files and `Open` requests
- the distro, sent separately by `kitty.lua` (a `distro` notification, and as an argument of every `nvright_image_size` request), `preview.lua` (a field of every preview event), and the settings request (`SettingsRequest::Set { distro }`)

**Problem:** on Windows, nvim usually runs in WSL, and a path from nvim has to be turned into one this process can open. That is one fact about the attached server (which distro, if any), and one pair of functions (server path → host path, host path → server path). nvright has four functions, with different rules:

| Function | `/mnt/c/...` | `/home/...` | Only on Windows? |
|---|---|---|---|
| `settings::windows_path` | `C:\...` | `\\wsl.localhost\<distro>\home\...` | caller checks `cfg!(windows)` |
| `kitty::host_path` | `\\wsl.localhost\<distro>\mnt\c\...` | `\\wsl.localhost\<distro>\home\...` | no |
| `preview::resolve_file` | `\\wsl.localhost\<distro>\mnt\c\...` | `\\wsl.localhost\<distro>\home\...` | yes, `cfg!(windows)` |
| `launch::nvim_path` (reverse) | from `C:\...` | from `\\wsl.localhost\...` | uses `NvimLaunch::no_wsl` |

The UNC form of `/mnt/c` works but goes through the 9P server, so an image on a Windows drive loads more slowly from the preview or kitty than the same path given as a setting. Nothing tests that the forward and reverse functions agree.

The distro itself is state held three times: in `kitty::Kitty::distro` (inside `ImageStore`), in `Preview::distro` (inside `Pane`), and nowhere at all for settings, which get it with each request. It belongs to the session: `:connect` to a server in another distro changes it. Today that works only because each extension sends it again.

**Deepening:** `ServerFs` (or `Host`), a small value in `Session`:

```rust
pub enum ServerFs { Native, Wsl { distro: String } }
impl ServerFs {
    pub fn to_host(&self, server_path: &str) -> PathBuf;
    pub fn to_server(&self, host_path: &Path) -> String;
}
```

It is learned once per server: one notification sent when the extensions are installed, or from `NvimLaunch` where the distro was given on the command line. `kitty`, `preview` and `settings` take a `&ServerFs` (or get host paths from App) instead of a distro string, and `kitty.lua` and `preview.lua` stop sending it.

**Dependency category:** in-process.

**Tests:**
- `to_server(to_host(p)) == p` for `/home/me/a.png`, `/mnt/c/Users/me/a.png` and a path with spaces, for both variants
- `/mnt/c/x` becomes `C:\x`, not a UNC path
- relative resolution against a markdown file (moved from `preview::tests`)
- after a reattach, a kitty load and a preview image both resolve with the new server's distro

## 17. The renderer's cache keys as values (Worth exploring, do with 5)

**Files:** `renderer/mod.rs`: `rows`, `images_seen`, `atlas_epoch`, `preview.key`; `clear_atlas` 378, `clear_wallpaper` 776, `set_wallpaper` 796, the revision check in `render` 488, the `fresh` test in `update_rows` 940

**Problem:** a cached row is right if nothing it was drawn from has changed. Those inputs are the row's revision, the atlas (font, scale, eviction), the image store's revision, whether a wallpaper is shown, and whether the row paints its default background. They are checked in two ways:

- by comparison: `cached.rev == row.rev` and `instances.default_bg == ctx.paint_default_bg`
- by clearing the whole cache: from `clear_atlas`, `clear_wallpaper`, `set_wallpaper`, and when `images.revision()` moves

The preview has a third way: a tuple key `(usize, i64, [u32; 4], u64)` that includes `atlas_epoch`.

Adding an input means finding which of the three to use. The audit made `Look` a compared value for the preview pane, and that works better: a stale input can't be forgotten, because it is part of the key.

**Deepening:** a `RowKey { rev, atlas: u64, images: u64, default_bg: bool }` stored with each `CachedRow` and compared, and a named `PreviewKey` in place of the tuple. The cache is then cleared only to free memory, never to be correct.

**Dependency category:** in-process.

**Tests:** only once candidate 5 separates the frame plan from the GPU; for example, "a row drawn before a wallpaper was set is drawn again after".

By the deletion test this is weak alone, which is why it should go with 5.

**Outcome (with candidate 5):**
- `renderer/plan.rs` holds `Planner`, the frame plan. It owns `Style`, `Motion` (the cursor, scrolls, fades, slides, opening floats, the backdrop), the scrollbar fades and `Drawn`. `Planner::plan` takes an `Input` (the editor state and overlays, the draw order, the changes, the drawn rows, the cell metrics, the screen size, the prepared preview, UI pictures and preedit, when the wallpaper was set, and the time) and returns what to draw, with `animating`. It needs no GPU.
- `Renderer::render` is now three steps: `prepare` builds the rows, the preview and the pictures into the atlas (again after clearing it if it was full), `Planner::plan`, then upload and draw. The preedit is built into the atlas in `prepare_preedit` and placed at the cursor by the plan.
- `renderer/rows.rs` holds `RowCache`, keyed by `RowKey { rev, atlas, images, default_bg }`, and `PreviewKey` in place of the tuple. The atlas has an `epoch` that moves on each `clear`, so a font or scale change needs no other invalidation. `clear_wallpaper` and `set_wallpaper` no longer clear the row cache: the wallpaper reaches a row only through `default_bg`, which is in the key (`paints_default_bg`). The image store's revision now only decides when the atlas drops dead pictures.
- Each attempt at building a frame is a pass of the cache: only rows built or confirmed in the current pass are given to the plan. A row built against an atlas that was then cleared, or one whose build failed, is left out of the frame. This replaces `cover_missing_rows` from bug 8's fix: the plan draws an empty row for a row that isn't ready. `prepare` keeps that fix's other half, running each of its steps even if one before failed.
- Tests in `renderer::plan::tests` step a fake clock: an opening float fades in and `animating` turns false; a float opening at the cursor is not animated; a slide's offset ends at zero; a frame with no drawn rows (the atlas was full) is planned without a panic, and the next scroll animates from it. `renderer::rows::tests`: a row is built again only when its key changes; a row drawn before a wallpaper was set is drawn again after; only rows of the current pass are given out; a failed build is not.

## 18. Which server an event or command belongs to (Speculative)

**Files:** `app.rs` `UserEvent`, the `NvimReattached` arm; `nvim/session.rs` `command_loop`; `nvim/handler.rs` `Handoff::detached`

**Problem:** replacing `Session` on `NvimReattached` is correct as long as every event from the old server is handled before `NvimReattached` and every event from the new one after. That holds today because of the order things happen in `session.rs`: the old handler is finished, or `detached` (after `:connect`), before `NvimReattached` is sent, and the new handler starts after it. Nothing in the types says so.

Commands go the other way without a guard. A command App queued for the old server and not yet executed when its channel closed (`command_loop` stops reading) is executed against the new one. For keys and resizes that is what a user wants. For `ScrollbarTo { win }`, `links::OPEN` with a window id, or the preview's `goto_line`, it names a window or document of the old server and fails with a logged error.

The workers already guard against this: `ImageStore` gives each load a `Serial`, and `Pane` drops a layout or download for an old document. The nvim boundary is the one place without it.

The task also keeps its own copy of the grid size (`size` in `session`, updated by sniffing `Resize` commands, and `INITIAL_GRID` in `main.rs`), which App's `Session::grid` mirrors. After a reattach App forgets its copy and sends the same size again.

**Deepening:** a `ServerId` counter in `session.rs`. `NvimReattached` carries the new id and the size it attached with. Events carry the id, and commands that name a window or document carry the id they were made for, so the task can drop a command from an older server. `Session::grid` starts from the attach size.

Take it only if a bug turns up. The ordering argument is sound today, and the failure is a logged error.

## Smaller things noticed

- `Preedit::new` interns its graphemes into `EditorState::text` (`app.rs:681`), so `Overlays` holds `CellText`s that only that `EditorState` can read. It is consistent because both live in `Session` and are replaced together. A comment on `Session` should say that they must be.
- Row ids and revisions are process-wide atomics (`editor/grid.rs`), so a row id never repeats, even across a `Session` swap. That is what lets the renderer keep its row cache, fades and slides keyed by row id when the editor state is replaced. It is a contract between `editor` and `renderer` that only shows in a `static`. It is worth a line in the doc comment of `Row::id`.
- `Overlays::mcursors` are "1-based (row, col) on the screen", while the cursor, `grid_at` and every `GridChange` are 0-based grid coordinates. A `ScreenCell` type, or converting at decode time in `ext.rs`, would make the mismatch impossible to miss. (This is the audit's finding 8, which `GridSize`, `CellSize` and `Rect` didn't reach.)
- `app.rs` has a `request_redraw` helper, but 9 places still write `if let Some(window) = &self.window { window.request_redraw(); }` (down from 18).
- `NvimCommand::Lua` is still built at 13 sites; candidate 12 stands as written. With candidate 15, `MenuAction::Settings`'s inline Lua and the `DROP` constant would be the last Lua in `app.rs`.

## Suggested order

1. **Bug 14.** A few lines; do it now, or as the first commit of 15.
2. **Bug 8.** Still open. The quick fix in the second review (skip rows missing from the cache; clamp fits to the atlas size) needs no refactoring.
3. **Candidate 15.** It removes a class of bugs, and the second adapter already exists.
4. **Candidate 16.** Independent of 15. Best done on a Windows machine with WSL, where it can be checked by hand.
5. **Candidate 5, with 17.** Still the largest one left. Bug 8's regression test needs it.

12 and 18 wait for a reason: a new call into nvim for 12, a bug for 18.

## Domain glossary additions

- **desktop**: what nvright touches outside its window: the browser, the Dock or taskbar, recent files and the jump list, other windows it starts, and `window.toml`. `--hidden` means not touching it.
- **server file system**: where the attached server's paths are on this machine: the same paths, or under `\\wsl.localhost\<distro>` for a server in WSL.
- **server path / host path**: a path as nvim sees it, and the same file as this process opens it.
