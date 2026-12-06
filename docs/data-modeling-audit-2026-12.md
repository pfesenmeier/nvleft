# Data modeling audit, December 2026

An audit of how far nvright structures its problem as **data** (types that name
the domain, values passed between pure functions and effectful shells) versus
**state scattered** across long-lived structs and kept consistent by hand. Made
at `4c74873`. It complements the two architecture reviews in this folder and
links to their candidates where they overlap instead of repeating them.

## Status

All eight findings are done on `claude/clever-wright-692pph`, one commit
per group:

| Finding | Done as |
|---|---|
| 3 | `Mode` enum parsed in `nvim/redraw.rs`; `takes_text` is a method on it. |
| 2 | `EditorState::apply` returns `Option<Flushed>`; rows carry a revision instead of a dirty flag; `Overlays` holds preedit (shaped into cells where it is set), multicursors and `scrollbar::Marks`; the renderer reads a `Scene` and never writes editor state. |
| 1, 4, 6, 7 | `App` is grouped into `Session` (replaced whole on `:restart`/`:connect`), `Shown`, `Os`, `Reveal` and `Pacing`. Every "last value sent" cache is a `Synced<T>`, and `reconcile()` derives font → geometry → grid/cell size → preview look → title bar → IME in one order. The renderer reads the scrollbar highlight from `Pointer` through the `Scene`. |
| 5 | `Renderer` fields grouped into `Style` (`From<&Config>`), `Motion` (with `stop()`) and `Drawn` (with `clear()`); `animating` is set from one expression per frame. |
| 8 | `GridSize`, `CellSize` and `Rect` in `geometry.rs`, used across module boundaries. |

Decisions made along the way:

- `ImageStore` and `Pane` stay outside `Session`: they own worker threads
  and have their own `reset`, which the reattach handler still calls.
- Pointer visibility went into `Shown`, not `Pointer`: it is the window's
  state, and it must survive a session change.
- The preview's open/closed flag stays mirrored from Lua, which is the
  source of truth.

## Verdict

The edges of the system are modeled well; the middle is not.

- Where data **enters** (the redraw protocol, Lua notifications, OS events,
  options) and where policy is **decided** (server lifecycle, pointer routing,
  the preview pane, window geometry), the code uses typed values and pure
  functions that return effect enums. These parts are easy to read and test.
- Where those decisions are **combined** (`App`, `EditorState`, `Renderer`),
  state is a flat bag of fields grouped by who happens to own them, not by what
  they mean or how long they live. Consistency between them depends on call
  order in `App`, on manual resets, and on "last value sent" caches each written
  differently.

The recurring smell is not a missing type here or there, it is **missing
groupings by lifetime and by direction** (inbound mirror vs outbound sync vs
per-frame scratch).

## What is modeled well (keep doing this)

| Where | Pattern |
|---|---|
| `nvim/redraw.rs` `RedrawEvent` | The whole `ui` protocol parsed once into a typed enum at the boundary. Nothing downstream touches msgpack. |
| `EditorState::apply` (`editor/mod.rs:112`) | A single reducer over a batch of events. |
| `GridChange` (`editor/mod.rs:12`) | Changes the renderer must animate are an explicit log, not inferred by diffing. |
| `nvim/lifecycle.rs` `Lifecycle` → `Step` | Pure state machine; `session.rs` only executes steps. The best module in the repo for this concern. |
| `pointer.rs` `Pointer` → `Vec<Intent>` | Pointer logic is pure over a borrowed `Layout`; App carries out intents. |
| `preview/pane.rs` `Pane` → `Vec<Effect>`, `Look`, `Paint` | Same shape; `Look` is a value compared for staleness instead of a dirty flag per input. |
| `geometry.rs` `Geometry`, `platform::TitlebarInputs` | Derived facts computed from inputs as a value. |
| `settings.rs` `OPTIONS` + `Effect` | Table-driven option registry; each option declares its effect. |

These all share one shape: **inputs as a value → pure function → outputs as a
value**. The findings below are the places that don't follow it yet.

## Findings

Ranked by how much they would simplify the code and remove a class of bugs.

### 1. State isn't grouped by lifetime, so resets are hand-written (Strong)

`App` has 37 fields (`app.rs:62`). Sorted by how long each is valid:

| Lifetime | Fields |
|---|---|
| Process | `config`, `window`, `renderer`, `fonts`, `nvim`, `jump_proxy`, `vsync`, `latency`, `recent`, `cover`, `geometry` (saved `WindowState`), `zoom` |
| OS window facts | `mods`, `focused`, `appearance`, `refresh`, `hidden_since`, `cloaked` |
| **Attached nvim server** | `state`, `images`, `pane` (document part), `pointer`, `requested_grid`, `cell_sent`, `errors`, `titlebar`, `ime_allowed`, `ime_area` |
| Frame / pacing | `animating`, `key_sent`, `flushes` |

Nothing in the type says which row a field is in. So `NvimReattached`
(`app.rs:1281`) resets the server-lifetime row by hand: `state`, `images`,
`cell_sent`, renderer animations, `requested_grid`, `pane`. It misses
`pointer` (noted in review B as harmless), `errors` (a badge count from the old
server is compared against the new one's in `on_badge`), `titlebar`,
`ime_allowed`/`ime_area`. Every new server-scoped field is a new chance to
forget one.

**Shape to aim for:**

```rust
struct App {
    shell: Shell,          // window, renderer, vsync, config, OS facts
    session: Session,      // everything valid for one attached server
    pacing: Pacing,        // review B #11
}
// NvimReattached:
self.session = Session::new(&self.shell);
```

Reset becomes a constructor call, and "did I forget to reset X" stops being a
question.

### 2. `EditorState` is three things, and the renderer mutates it (Strong)

`EditorState` (`editor/mod.rs:84`) holds:

1. **The nvim mirror**: `grids`, `placements`, `hl`, `text`, `cursor`,
   `modes`, `viewports`, `guifont`, `linespace`, `busy`.
2. **GUI overlays from elsewhere**: `preedit` (IME, written by App),
   `mcursors`, `marks`, `mark_colors` (Lua extensions, written by App). Review B
   #13 covers moving these out.
3. **A per-flush outbox**: `changes`, `changed_cells`, `flushed_cursor`,
   `flushed_row`, and `title: Option<String>` used as a one-shot message.

The outbox is why `Renderer::render` takes `&mut EditorState`
(`renderer/mod.rs:383`): it drains `state.changes`, and on a skipped frame
clears them. App consumes `title` with `.take()` (`app.rs:901`). The bool that
`apply` returns, plus `Bell` scanned separately in `on_redraw`, are a third
channel for the same information. So "what happened in this flush" is spread
over a return value, a re-scan of the batch, and two fields drained by two
different owners.

Also, the mirror's invariants are maintained by App reaching in: pruning
`marks` to open windows happens in `App::on_nvim` (`app.rs:534`), not next to
`viewports`.

**Shape to aim for:** `apply` returns a value and the mirror stays a mirror.

```rust
pub struct Flushed {
    pub changes: Vec<GridChange>,
    pub title: Option<String>,
    pub bell: bool,
    pub font_inputs_changed: bool,   // guifont / linespace
}
impl EditorState { pub fn apply(&mut self, batch: &[RedrawEvent]) -> Option<Flushed>; }
impl Renderer   { pub fn render(&mut self, state: &EditorState, changes: Vec<GridChange>, ...); }
```

`render` then reads the editor state instead of writing it, and the
renderer's "drop changes on a skipped frame" becomes an explicit choice in
App.

### 3. Mode is stored four ways, stringly (Worth doing, small)

`modes: Vec<ModeInfo>`, `mode_idx`, `mode_name: String`, and
`terminal_mode: bool` (derived from `mode_name`, `editor/mod.rs:243`).
`takes_text` re-parses the string with `starts_with` on every call, and the
renderer keeps a fifth copy, `cursor_in_terminal`, to detect the edge
(`renderer/mod.rs:1238`).

Parse the mode name once at the protocol boundary into an enum
(`Normal | Insert | Replace | Visual | Cmdline(CmdKind) | Terminal | Other(String)`),
store `mode: Mode` plus the `ModeInfo` it selects, and make `takes_text` and
`is_terminal` methods on `Mode`. The renderer's edge detection can compare the
previous `Mode` it drew.

### 4. Outbound sync is reimplemented per field (Strong)

App keeps a "what I last told X" cache for each thing it pushes outward, each
with its own compare-and-send code:

| Cache | Pushed to | Code |
|---|---|---|
| `requested_grid` | nvim `ui_try_resize` | `sync_grid_size`, `app.rs:863` |
| `cell_sent` | nvim `vim.g.nvright_cell` | `sync_cell_size`, `app.rs:923` |
| `titlebar: Option<Option<u32>>` | OS titlebar | `update_titlebar`, `app.rs:716` |
| `ime_allowed`, `ime_area` | winit IME | `update_ime`, `place_ime` |
| `pointer_visible` | winit cursor | `hide_pointer` / `show_pointer` |
| `errors` | dock badge | `on_badge` |
| font request (inside Renderer) | renderer | `refresh_font` |
| `Look` (inside Pane) | pane layout | `refresh_preview` |

`on_redraw` (`app.rs:882`) then calls a fixed sequence of these
(`update_ime`, `update_titlebar`, `refresh_font`, `sync_cell_size`,
`refresh_preview`), and resize, scale change, option change and zoom each call
their own subset. Ordering matters (font before cell size before preview) but
is only encoded by call order at five sites.

`TitlebarInputs` and `Look` already show the better shape: compute the
desired value from inputs, compare, apply. Generalize it:

```rust
struct Desired {            // pure: fn desired(config, state, shell) -> Desired
    grid: (u64, u64),
    cell: (f32, f32),
    titlebar: Option<u32>,
    ime: bool,
    font: FontRequest,
    look: Option<Look>,
}
fn reconcile(&mut self) {   // one place, one order, called after any input changes
    let want = desired(&self.config, &self.session.state, &self.shell);
    // diff `want` against `self.session.applied` field by field, push changes
}
```

This also kills `Option<Option<u32>>` (the outer `Option` means "never sent",
which `applied: Option<Desired>` expresses directly).

### 5. Renderer mixes config copies, animation state, frame scratch and UI state (Worth doing)

`Renderer` has ~50 fields (`renderer/mod.rs:41`):

- **Config copies**: `cursor_duration`, `cursor_trail`, `scroll_duration`,
  `floating_shadow`, `backdrop`, `text_fade`, `float_animation`, `text_slide`,
  `wallpaper_opacity`, refreshed by `apply_config` (`renderer/mod.rs:705`).
  A second source of truth for `Config`; `scroll_animation_ms` is also read
  straight from `config` by App for the pane (`app.rs`, `RedrawRequested`).
- **Animation state**: `cursor`, `scrolling`, `fades`, `slides`,
  `float_since`, `float_group`, `floats_moving`, `backdrop_since`, and
  `animating`, which is OR-ed together from six places during a frame
  (`renderer/mod.rs:454`, `:1457`, ...).
- **Per-frame scratch**: `instances`, `segments`, `cursor_quad`,
  `cursor_text`, `preedit_range`, `ui_range`, `cursor_cell`, `mcursors`.
- **UI state owned elsewhere**: `bar_hover` (a copy of `Pointer`'s, pushed
  via `Intent::BarHover`).

Suggested groupings: a `Motion` value built from `Config` (durations and
toggles, `From<&Config>`); an `Animations` struct owning all in-flight
animations with `fn active(&self, now) -> bool` instead of a mutated flag; and a
`FrameScratch` cleared in one call. Review A/B #5 (frame plan separate from GPU
submission) is the larger version of this; the groupings are a cheap first
step toward it.

### 6. Duplicated facts across modules (Worth doing, small each)

- **Scrollbar hover**: `Pointer::{bar_hover, bar_drag}` and
  `Renderer::bar_hover: Option<(GridId, bool)>`. The renderer could read hover
  from a value passed to `render` (like `Paint` for the pane) instead of
  holding a copy.
- **Pointer over link**: `Pointer::on_link` decides, App sets the cursor icon;
  fine, but `pointer_visible` lives in App rather than with the rest of the
  pointer's state.
- **Zoom** lives in `App::zoom` and is folded into both `FontRequest`
  (`font_request`) and `Look` (`refresh_preview`) by separate code; it belongs
  in the `Desired` derivation from finding 4.
- **Preview open/closed** is held in Lua and mirrored in `Preview::open`.
  That's an acceptable mirror (Lua is authoritative, Rust follows events), but
  it's the one boolean in the pane that isn't derived.

### 7. Window reveal is an implicit state machine (Worth exploring)

`hidden_since: Option<Instant>`, `cloaked: bool`, `config.hidden`, and the
`presented && sized && settled` test in `show_when_ready` (`app.rs:267`)
together encode `Hidden { since, cloaked } → Shown`. An enum makes the states
and the one transition explicit and pairs naturally with review B #11 (frame
pacing as a pure policy), since `hidden_since.is_some()` also feeds pacing.

### 8. Primitive types where a name would help (Nit)

`(u64, u64)` grid size vs `(f32, f32)` cell size vs `[f32; 4]` rects (cursor
cell, IME area, pane rect, preview panel) are all positional tuples with
different units (cells, pixels). `Vec<(u32, u32)>` multicursors and
`HashMap<u64, Vec<(u32, u8)>>` scrollbar marks likewise. `Geometry` already
shows the fix; a `Rect` and `CellSize` type would catch a pixels-vs-cells mixup
at compile time. Low priority.

### Already covered elsewhere

- Stringly typed Lua calls (`NvimCommand::Lua(String, Vec<Value>)`, 13 sites
  in `app.rs`): review B #12.
- Frame pacing fields (`animating`, `key_sent`, `refresh`, vsync activity):
  review B #11.

## Suggested order

1. **Finding 2** (`apply` returns `Flushed`, `render` takes `&EditorState`).
   Local to two modules, removes the shared-mutation path, and its tests
   already exist around `apply`.
2. **Finding 3** (`Mode` enum). Small and independent; good warm-up.
3. **Finding 1** (`Session` by lifetime). Mechanical once 2 lands; fixes the
   reset-omission class.
4. **Finding 4** (`Desired` + `reconcile`). The biggest simplification of
   `App`; easier after 1 because `applied` lives in `Session`.
5. **Finding 5**, then review #5.

Findings 6–8 can ride along with whichever of these touches the same code.
