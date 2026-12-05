<p align="center"><img src="assets/icon-256.png" alt="nvright icon" width="96"></p>

<h1 align="center">nvright</h1>

A Neovim GUI for macOS, built for low input latency and sharp text. It's a
native app in Rust (winit, wgpu on Metal, Core Text for the glyphs) that starts
`nvim --embed` with your usual config and plugins.

This is a fork of [johnright/nvright](https://github.com/johnright/nvright),
a Windows GUI for Neovim in WSL. The fork adds macOS. The Windows build still
works, see [Windows](#windows).

![Demo: cursor trail, smooth scrolling, typing, multicursors, the file picker, the markdown preview and an image in a buffer](assets/screenshots/demo.gif)

![Code view](assets/screenshots/code.png)

![The markdown preview, next to this README](assets/screenshots/preview.png)

## Install

Neovim goes on the Mac itself: `brew install neovim` (0.12.5 or newer).

Build it on the Mac, with [Rust](https://rustup.rs) installed:

```sh
scripts/build-mac.sh --install   # ~/Applications/nvright.app and ~/.local/bin/nvright
```

Or, once a release is published, from the cask in this repository:

```sh
brew tap pfesenmeier/nvleft https://github.com/pfesenmeier/nvleft
brew install --cask nvright      # nvright.app and the nvright command
```

Both give you `nvright.app` and an `nvright` command. From a terminal,
`nvright file` opens the window and gives the shell back at once, like `open`.
`nvright --wait` (or `-f`) stays until the window closes, for
`export EDITOR="nvright --wait"` and `git commit`.

## Requirements

- macOS 11 or newer, Apple silicon or Intel.
- Neovim 0.12.5 or newer (tested with 0.12.6 and the 0.13 nightly).
- A Nerd Font if your config uses icons.

## Features

- **Text** rasterized by Core Text, so it looks as in other Mac apps.
  `font-smoothing = false` gives the thinner strokes of smoothing turned off
  in System Settings. Ligatures are shaped per segment but stay anchored to
  the grid. Font weight and size come from `guifont` (Neovide syntax), and
  sizes use the Mac's 72 dpi, so `h12` is the size Terminal shows for 12pt.
  Color emoji, synthetic bold and italic, and variable fonts at another
  weight go through swash.
- Redraws only on Neovim `flush`, or during animations, paced to the display
  refresh. Per-row instance caching, nothing done on idle frames.
- Animations, all optional: Neovide-style cursor trail, smooth scrolling
  per window, fade-in of typed characters, the text right of the cursor
  sliding over when you type mid-line, and floats fading in as they open.
- **Markdown preview** in a panel next to Neovim, drawn by the GUI
  (Cmd+Shift+M or `:NvrightPreview`). Proportional text, headings in
  the colorscheme's colors, lists, task lists, quotes, GitHub alerts,
  footnotes, tables, code blocks highlighted with Neovim's treesitter parsers,
  the HTML you find in READMEs (centered logos, `<kbd>`, ...), and local or
  remote images in PNG/JPEG/GIF/WebP/SVG, badges side by side. It updates as
  you type and scrolls with the Neovim window. Clicking a link opens it (web,
  `#heading`, or another file in Neovim); clicking anywhere else moves the
  cursor to that line. Parsing and layout run on a separate thread and don't
  affect typing latency. Pasting an image (a screenshot, say) saves it as a
  PNG next to the file and inserts the link; dropping an image file on a
  markdown buffer inserts a relative link.
- Images in Neovim: [snacks.image](https://github.com/folke/snacks.nvim/blob/main/docs/image.md)
  works. nvright speaks the part of the kitty graphics protocol it uses
  (unicode placeholders), so images scroll, split and sit under floats like
  any other text. PNG, JPEG, GIF, WebP and SVG are decoded by the GUI, no
  ImageMagick needed. On Neovim 0.13, images from `vim.ui.img` show up too.
- Neovim 0.13 multicursors are drawn as real cursors: bars in insert mode,
  hollow blocks in normal mode, in the cursor's color.
- A scrollbar over the right edge of each window, shown while scrolling or
  under the mouse, with marks for search matches, diagnostics and gitsigns
  hunks. Drag it or click the track to jump.
- **Box drawing** characters and block elements are drawn by the GUI to fill
  the cell, so borders, tree guides and the Neovim logo stay joined with any
  `linespace`.
- ext_multigrid, one grid per Neovim window. Floating windows get soft
  shadows, `winblend`/`pumblend` transparency and a dimmed backdrop when
  focused.
- `:restart` works: the window stays open and reattaches to the new server.
- `:Nvright` changes settings from Neovim, live, and saves them to
  `config.toml`.

### On the Mac

- A menu bar with the usual items: Settings (Cmd+,, the `:Nvright` picker),
  Hide, Quit, New Window (Cmd+N), Save, Undo/Redo, Cut/Copy/Paste, Select All,
  Markdown Preview (Cmd+Shift+M), zoom (Cmd+=/-/0, or pinch), Minimize, Full
  Screen (Cmd+Ctrl+F). Quit, from the menu, the Dock or logout, asks Neovim
  with `:confirm qa` instead of closing on unsaved buffers.
- Paste (Cmd+V) is the GUI's, for text or an image. Save, Undo, Redo, Cut,
  Copy and Select All send `<D-s>`, `<D-z>`, `<D-Z>`, `<D-x>`, `<D-c>` and
  `<D-a>` to Neovim, mapped by default to `:update`, undo, redo, `"+d`,
  `"+y` and `ggVG`. These mappings are made before your config loads, so you
  can remap them. Every other Cmd key reaches Neovim as `<D-...>`.
- Both Option keys are Alt, so `<A-j>` mappings work. With
  `option-as-alt = "left"` the right Option key types characters like é again
  (`right` and `none` work too).
- The title bar takes the colorscheme's background when it is light in light
  mode or dark in dark mode (`titlebar-colors = false` to keep the system's).
- The Dock icon shows the number of errors in diagnostics, or the progress of
  an LSP job, and bounces once when a terminal job ends while nvright is in
  the background. Call `_G.nvright_attention()` from your config to bounce it
  yourself, e.g. when a long build finishes.
- Files you open show in the Dock menu and in File > Open Recent.
- Files opened from the Finder (Open With, or double-click once nvright is
  the default app for a type) or dropped on the Dock icon or the window open
  in nvright; a folder becomes the working directory, Cmd while dropping
  opens a split. `scripts/build-mac.sh --install` registers the file types, at
  a low rank so no other app's defaults change.
- `nvright://open?url=file:///path/to/file&line=12&column=3` opens a file at
  a line, the URL format of TextMate and MacVim (the file URL's own escapes
  are escaped again, `%2520` for a space). Tools that link to an editor, like
  error pages or stack traces, can use it. `url` can also be a plain path.
- Opened from the Finder or the Dock, nvright reads your login shell's
  environment first (`$SHELL -l -c '/usr/bin/env -0'`, which works in zsh,
  bash, fish and nu), so Neovim gets Homebrew's `PATH` and whatever your
  shell config sets, and starts in your home folder. Started from a
  terminal, it inherits the terminal's environment and folder.
- Input methods (Japanese, Chinese, Korean, and dead keys like Option+E then
  E for é) compose at the cursor: the text being composed is drawn
  underlined over it, the candidate window opens under it, and Neovim gets
  the finished text. By default (`ime = "insert"`) they are on only in Insert
  and Replace mode, on the command line and in terminal mode, so a Japanese
  input source doesn't eat `j` in Normal mode. `ime = "always"` or `"never"`
  change that.
- Light and dark mode: `g:nvright_appearance` is `'light'` or `'dark'`, set
  before your config runs. When the mode changes, nvright updates it and fires
  `User NvrightAppearance`. With `system-background = true` it also sets
  `'background'`, which reloads your colorscheme in its light or dark variant:

  ```lua
  vim.api.nvim_create_autocmd('User', {
    pattern = 'NvrightAppearance',
    callback = function(ev) vim.cmd.colorscheme(ev.data.appearance == 'dark' and 'tokyonight' or 'dayfox') end,
  })
  ```

- `opacity` and `blur` work, the blur is the system's.

## Usage

```
nvright [options] [file...] [-- arguments for nvim]
```

Neovim opens in the current folder. Options marked Windows only apply to the
[Windows](#windows) build.

### Options

| Option | Default | |
|---|---|---|
| `--font <family>` | from `guifont`, then Menlo, Cascadia Mono on Windows | font family |
| `--font-size <pt>` | from `guifont`, then 12 | font size |
| `--font-weight <100-900>` | from `guifont` (`:w500`), then 400 | text weight |
| `--antialias <subpixel\|grayscale>` | subpixel if ClearType is on | Windows: text antialiasing |
| `--hinting <none\|full>` | none | Windows: glyph hinting |
| `--cursor-animation <ms>` | 60 | cursor animation, 0 = off |
| `--cursor-trail <0-1>` | 0.4 | how far the leading corners run ahead |
| `--scroll-animation <ms>` | 120 | smooth scrolling, 0 = off |
| `--text-fade <ms>` | 70 | fade-in of typed characters, 0 = off |
| `--text-slide <ms>` | 0 | slide of the text after the cursor when typing mid-line |
| `--float-animation <ms>` | 100 | floats fade in and rise a few pixels, 0 = off |
| `--backdrop <0-1>` | 0.3 | dimming behind a focused floating window |
| `--opacity <0.1-1>` | 1 | opacity of the default background, text stays opaque |
| `--blur` | | blur behind a translucent window (macOS, Windows 11) |
| `--preview-width <0.2-0.8>` | 0.45 | share of the window taken by the markdown preview |
| `--preview-font <family>` | Helvetica Neue, Segoe UI on Windows | font of the markdown preview |
| `--preview-font-size <pt>` | the editor font size | text size of the markdown preview |
| `--wait`, `-f` | | macOS: stay until the window closes (`$EDITOR`) |
| `--system-background` | | set `'background'` from the system's light/dark mode |
| `--no-titlebar-colors` | | macOS: keep the system's title bar colors |
| `--no-font-smoothing` | | macOS: thinner text, without font smoothing |
| `--no-floating-shadow` | | no shadows under floating windows |
| `--no-ui-img` | | leave `vim.ui.img` to Neovim (0.13+) |
| `--no-multicursor` | | draw Neovim 0.13 multicursors as plain highlights, not as cursors |
| `--no-multigrid` | | single grid, Neovim composes the windows |
| `--present-mode <mode>` | mailbox, else fifo | `fifo`, `fifo-relaxed`, `mailbox`, `immediate` |
| `--bg <#rrggbb>` | | background color before Neovim sends its own |
| `--latency` | | log the latency of every input |
| `--log <filter>` | `warn,nvright=info` | `env_logger` filter |
| `--cwd <path>` | the current directory | where to start Neovim |
| `--distro <name>` | from the current directory | Windows: WSL distro |
| `--nvim <path>` | `nvim` | Neovim executable |
| `--wsl <path>` | `wsl.exe` | Windows: WSL executable |
| `--shell <path>` | | start Neovim through a login shell (for its `PATH`) |
| `--no-wsl` | | Windows: run `nvim` directly, without WSL |
| `--config <path>` | see below | configuration file |

### Configuration file

Every option can also go in `~/.config/nvright/config.toml`
(`%APPDATA%\nvright\config.toml` on Windows), with the same name and no
`--`. `:Nvright` edits it from Neovim. The command line wins over the file.

```toml
font = "FiraCode Nerd Font"
font-size = 13.5
font-weight = 500
text-fade = 120
text-slide = 120
# args = ["-u", "~/.config/nvim/minimal.lua"]
```

The window position, size and maximized state are saved in `window.toml` in the
same folder.

### Neovim side

`g:nvright = 1` is set before your config loads, for GUI-only settings:

```lua
if vim.g.nvright then
  vim.o.guifont = 'CaskaydiaCove\\ Nerd\\ Font:h13.5:w500'
end
```

It's worth turning off plugins that animate inside the grid (`snacks.scroll`,
`smear-cursor`, ...) when `vim.g.nvright` is set. nvright animates the
cursor and scrolling itself, without holding back the real update.

For images, enable snacks.image only here. With `doc` off markdown stays plain
text and its images show up in the preview instead:

```lua
require('snacks').setup {
  image = { enabled = vim.g.nvright ~= nil, doc = { enabled = false } },
}
```

### Shortcuts

These are handled by the GUI and never reach Neovim. Cmd on the Mac is Ctrl
on Windows.

- Cmd + `+` / `-` / `0`, Cmd + mouse wheel, pinch: zoom;
- Cmd + V or Cmd + Shift + V: paste the clipboard in any mode. In a
  `:terminal` it is a bracketed paste, so multi-line commands are not run.
  An image is saved next to the current file and linked;
- Cmd + Shift + M: show / hide the markdown preview (same as
  `:NvrightPreview`, `:NvrightPreview!` hides it). It follows the
  current markdown buffer and keeps the last one while you edit other files.
  The mouse wheel over the panel scrolls it on its own until Neovim scrolls.
  A click on a link follows it, anywhere else it moves the cursor to that line;
- Cmd + click on a URL opens it in the browser, on a path opens the file,
  at the line if there is one (`src/main.rs:12:5`, `app.ts(40,7)`). Works on
  compiler output in a `:terminal` too: relative paths are looked up from the
  shell's current folder.

## Measuring latency

With `--latency` every input logs its timeline: `nvim` (round trip plus
Neovim's work up to `flush`), `queue`, `wait`, `vsync` and `render`. A
p50/p90/p99 summary is printed every 20 samples and on exit. Run it with
`--wait` so it stays in the terminal and you see the log:

```sh
nvright --wait --latency some_file.ts
```

## Windows

nvright started as a Windows app for people who run Neovim inside WSL, and
that build still works: DirectWrite with real ClearType for the text, wgpu on
Vulkan, and `nvim --embed` started through `wsl.exe` in the distro and folder
taken from the current directory.

On the original author's machine, with a full config (treesitter, LSP,
completion), key press to presented frame is about **3 ms median, 5 ms p90**,
and nearly all of that is Neovim itself: drawing a frame takes about half a
millisecond. It sits at around 70 MB in Task Manager, almost all of it
graphics driver. The longer story is
[on their blog](https://johnright.github.io/posts/nvright-latency/).

### Install on Windows

Upstream releases come with [Scoop](https://scoop.sh):

```
scoop bucket add nvright https://github.com/johnright/nvright
scoop install nvright
```

Or take the zip from
[Releases](https://github.com/johnright/nvright/releases). These are
upstream builds, without the macOS changes. Neovim 0.12.5 or newer goes in
your WSL distro, and you need a Vulkan or DX12 GPU.

### Building for Windows

Developed in WSL and cross-compiled with
[cargo-xwin](https://github.com/rust-cross/cargo-xwin). One-time toolchain
setup (in WSL):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --component llvm-tools,clippy,rustfmt
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
```

The first build downloads the MSVC CRT and SDK into `~/.cache/cargo-xwin`; the
linker is `rust-lld`.

```sh
scripts/build-win.sh --release   # build, install and create the Start menu shortcut
scripts/run-win.sh --release     # same, then launch it with logs in the terminal
scripts/build-win.sh             # debug build with a console window
```

The release build is installed to `%LOCALAPPDATA%\nvright\bin\`, plus a
`nvright` entry in the Start menu that starts Neovim in your WSL home.
Launch that copy. An `.exe` run from the WSL filesystem is sometimes a stale
cached version. Installing fails while an instance is running, since Windows
locks the file. For latency logs, run
`scripts/run-win.sh --release -- --latency some_file.ts` from a WSL terminal.

### Windows features

- Text: DirectWrite + ClearType subpixel AA, gamma/contrast correction in
  the shader via dual-source blending (`--antialias`, `--hinting`).
- Paced to the monitor refresh with `DwmFlush`, mailbox presentation.
- Native title bar and icon, Start menu shortcut, remembered window geometry
  (maximized too), no white flash on startup, AltGr and IME-composed text,
  Alt+Enter to maximize. Optional translucent background with acrylic blur.
- Files dropped on the window open in Neovim, Windows paths turned into WSL
  ones. Recent files and folders in the taskbar jump list (right click the
  icon), kept in `recent` next to the config.
- Ctrl+Shift+N opens a new window in a WSL distro, picked from a list (same
  as `:NvrightNew`, `:NvrightNew Ubuntu` skips the list). The taskbar jump
  list has one entry per distro too.
- `:restart` reattaches to the new server through a small bridge run by
  `nvim -l` in WSL.

## Development

```sh
cargo check && cargo test && cargo clippy --all-targets
```

Tagging `v*` runs `.github/workflows/release-macos.yml`, which builds both Mac
architectures and attaches them to the release. With the Developer ID secrets
listed at its top, it also signs and notarizes the app; without them the app
is ad-hoc signed and the cask clears the quarantine flag. After a release, set
`version` and the `sha256` values in `Casks/nvright.rb`.

## How it works

- `src/nvim/`: launches `nvim --embed` (via `wsl.exe` on Windows, inside a Job
  object so it dies with the window) and parses the `ext_linegrid` redraw
  events.
- `src/editor/`: grid state with stable row ids, highlights, multigrid layout,
  and the change log that drives the animations.
- `src/renderer/`: one instanced pipeline for backgrounds, glyphs and
  decorations, a glyph atlas, per-row instance caching, Core Text (macOS),
  DirectWrite (Windows) or swash rasterization, box drawing done by hand, and the
  cursor/scroll/text animations.
- `src/kitty.rs`: kitty graphics for snacks.image. A Lua shim reroutes what
  snacks writes to the terminal, images are decoded and fitted on a thread and
  end up in the glyph atlas, one slice per placeholder cell.
- `src/preview/`: the markdown preview. A small Lua module installed at attach
  time sends the buffer text (debounced), the treesitter highlights of its code
  blocks (cached per block), the visible lines and the theme colors;
  `pulldown-cmark` parses it and `cosmic-text` lays it out into glyphs,
  rectangles and images on a background thread, drawn by the same pipeline as
  the grid (plus a textured quad per image). Images are decoded with `image`
  and `resvg` (SVG); remote ones are downloaded with the system `curl`.
- `src/app.rs`: the winit event loop, input translation and window management.
- `src/macos.rs`: the menu bar, Dock badge and bounce, Finder opens,
  `nvright://` links and recent items.

To regenerate the icon after editing `assets/icon.svg`:

```sh
cargo run --release --manifest-path tools/icon/Cargo.toml
```

## Support

nvright is free and stays that way. If it saves you time you can
[sponsor its author on GitHub](https://github.com/sponsors/johnright).

## Roadmap

Next up: a hollow cursor when the window isn't focused, and errors shown in
the window. More in
[ROADMAP.md](ROADMAP.md). If something breaks on your setup, open an issue.

## License

MIT, see [LICENSE](LICENSE).
