<p align="center"><img src="assets/icon-256.png" alt="" width="64"></p>

<h1 align="center">Roadmap</h1>

<p align="center">What I'd like to do next, roughly in order.<br>
Nothing here is a promise, and anything that makes typing slower or text worse won't go in.</p>

## Soon

- [x] **Box drawing** – borders and block characters drawn by the GUI, so they
  stay joined with any `linespace`
- [x] **Images in Neovim** – snacks.image through kitty graphics placeholders,
  no ImageMagick
- [x] **Vulkan by default** – about half the memory of DX12 on my machine
- [x] **Images in markdown** – paste a screenshot or drop an image file and get
  a link
- [x] **New name: nvright** – right_editor said nothing about Neovim
- [x] **Releases** – a prebuilt `.exe` on GitHub Releases and `scoop install nvright`,
  no cross-compiling toolchain needed
- [x] **Scrollbar** – thin, drawn over the text while you scroll, with marks for
  search matches, diagnostics and git changes. You can drag it
- [x] **Floating window animation** – pickers, completion and hover fade in
  instead of just appearing
- [x] **Taskbar jump list** – recent files and folders on right click
- [x] **Any WSL distro** – a new window in Arch, Ubuntu or whatever else is
  installed, from a shortcut or the taskbar

## Later

- [x] Ctrl+click on URLs and `file:line` paths, `:terminal` output too
- [x] background image under the text
- [x] `:Nvright` changes settings from Neovim, live, and saves them to `config.toml`
- [ ] hollow cursor when the window isn't focused, blinking from `guicursor`
- [ ] startup errors shown in the window (the release build has no console)
- [x] dropping a folder does `:cd`, Ctrl while dropping opens a split
- [ ] a native `nvim.exe` when there is no WSL
- [ ] Neovim on another machine over ssh
- [ ] Windows paths as command line arguments
- [ ] "Open with nvright" in the Explorer menus of files and folders (`nvright --register`)
- [ ] a notification when a newer release is out
- [x] IME candidate window at the cursor
- [ ] the emoji panel (Win+.) at the cursor
- [ ] OpenType font features: stylistic sets, character variants, ligatures off
- [ ] title bar in the colorscheme's colors
- [x] `background` following the Windows light/dark mode (`system-background`)
- [ ] LSP and other progress on the taskbar button, red dot for errors
- [ ] file icons drawn as images: Symbols built in, or any VS Code icon theme

## Maybe

- [ ] PDF preview with SyncTeX, for LaTeX and Typst
- [ ] paste an image as text, with the OCR that ships with Windows

## Done

- [x] ClearType text through DirectWrite, ligatures, color emoji
- [x] cursor trail, smooth scrolling, fade-in of typed text
- [x] ext_multigrid with shadows under floats, `winblend`, backdrop
- [x] markdown preview with images, tables, highlighted code
- [x] LSP hover and plugin windows drawn as rendered Markdown
- [x] translucent window with acrylic blur
- [x] `:restart`
- [x] images from `vim.ui.img` (Neovim 0.13)
- [x] Neovim 0.13 multicursors drawn as real cursors

## Linux

I wrote "not planned" here, and I meant it. Then I ran it on my laptop out of
boredom and the window came up. Rough edges, no package yet.

## macOS

This fork builds a native `nvright.app`: Metal, the login shell's environment
when opened from the Finder, Cmd shortcuts, Option as Alt. Next, roughly in
order (compared with Neovide, MacVim and VimR):

- [x] **Open With, dropping on the Dock icon, `nvright://open?url=file://...&line=N`**
  (the TextMate/MacVim URL format, for stack traces and other tools)
- [x] **a menu bar** – app, File, Edit, View and Window menus; Quit from the
  menu, the Dock or logout goes through `:confirm qa`
- [x] **IME** – Japanese, Chinese and Korean input with preedit drawn at the
  cursor (Windows too)
- [x] **light/dark mode** – `g:nvright_appearance` and a `User NvrightAppearance`
  event, like MacVim's `OSAppearanceChanged`; `system-background` sets
  `'background'` (Windows too)
- [x] **title bar in the colorscheme's colors** – the title bar takes the
  default background when it matches the system's light or dark mode
- [x] **`nvright` on the PATH** from the app bundle, with a `--wait` mode for
  `$EDITOR` and git, like `mvim -f`
- [x] **recent files in the Dock menu** and Open Recent, through
  `NSDocumentController`, fed by the same events as the jump list
- [x] **Dock badge and bounce** for errors and LSP progress, and when a terminal job ends
- [x] text rasterized by Core Text (`font-smoothing`)
- [x] a Homebrew cask; notarization so Gatekeeper doesn't block the download
  (runs once the Developer ID secrets are set, see the release workflow)

Not planned on macOS: native window tabs (one process per window here),
Touch Bar, Services, ODB editor, Quick Look, Sparkle updates.

## Not planned

Tabs, file tree, command palette: plugins do these
better. A minimap.
