use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use cosmic_text::FontSystem;
use tokio::sync::mpsc::UnboundedSender;

use crate::clipboard::Clip;
use crate::config::Config;
use crate::desktop::{self, Desktop};
use crate::editor::{EditorState, GridChange, MAIN_GRID, Overlays, Preedit};
use crate::geometry::{CellSize, Geometry, GridSize, Rect};
use crate::images::{Done, ImageStore};
use crate::input::{self, Mods};
use crate::latency::Latency;
use crate::links::Link;
use crate::markdown::{self, DocKey, Engine, Look};
use crate::mdwin::MarkdownWindows;
use crate::nvim::redraw::RedrawEvent;
use crate::nvim::{NvimCommand, NvimEvent};
use crate::pacing::Pacing;
use crate::platform;
use crate::pointer::{self, Intent, Pointer};
use crate::preview::pane::{self, Pane};
use crate::renderer::Renderer;
use crate::renderer::font::FontRequest;
use crate::reveal::{self, Reveal};
use crate::settings::{Effect, SettingsRequest};
use crate::synced::Synced;
use crate::vsync::VSync;
use crate::window_state::WindowState;

const ZOOM_STEP: f32 = 1.1;
const ZOOM_RANGE: (f32, f32) = (0.4, 4.0);

#[derive(Debug)]
pub enum UserEvent {
    Redraw(Vec<RedrawEvent>, Instant),
    NvimExited(Result<String, String>),
    NvimReattached,
    VSync,
    // A notification from the nvim-side Lua.
    Nvim(NvimEvent),
    #[cfg_attr(not(windows), allow(dead_code))]
    Snapshot(u64),
    // A layout or a download from the Markdown core.
    Markdown(markdown::Msg),
    Images(Done),
    JumpListRemoved(Vec<String>),
    Wallpaper(Result<image::RgbaImage, String>),
    Settings(SettingsRequest, tokio::sync::oneshot::Sender<rmpv::Value>),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Open(Vec<crate::os_events::OpenRequest>),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Menu(crate::os_events::MenuAction),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quit,
}

pub struct App {
    config: Config,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    error: Option<anyhow::Error>,
    fonts: Option<JoinHandle<FontSystem>>,
    nvim: UnboundedSender<NvimCommand>,
    proxy: EventLoopProxy<UserEvent>,
    vsync: Option<VSync>,
    latency: Option<Latency>,
    // Everything outside the window; does nothing with --hidden.
    desktop: Box<dyn Desktop>,
    os: Os,
    reveal: Reveal,
    shown: Shown,
    // The window's place when it was last neither maximized nor fullscreen,
    // saved on exit.
    place: Option<WindowState>,
    zoom: f32,
    pane: Pane,
    // Neovim windows drawn as Markdown.
    windows: MarkdownWindows,
    images: ImageStore,
    session: Session,
    pacing: Pacing,
    flushes: u64,
    // The row revision the debug log last dumped changed rows up to.
    dumped_rev: u64,
}

// Facts about the window and the desktop, as winit last reported them.
struct Os {
    mods: Mods,
    focused: bool,
    appearance: Option<winit::window::Theme>,
    // The size that covers every monitor, for the wallpaper.
    cover: (u32, u32),
}

// What the window has been told, so that it is told again only on a change.
// It outlives a session: the window keeps what it was told.
#[derive(Default)]
struct Shown {
    // The title bar's colour, or None for the system's.
    titlebar: Synced<Option<u32>>,
    // Whether the input method may compose.
    ime: Synced<bool>,
    // Where the input method's candidate window goes.
    ime_area: Synced<Rect>,
    // Whether the mouse pointer is visible.
    pointer: Synced<bool>,
}

// What belongs to the nvim server the window is attached to. Replaced whole
// when the window moves to another one (:restart, :connect).
#[derive(Default)]
struct Session {
    state: EditorState,
    overlays: Overlays,
    // Grid changes flushed since the last frame was drawn.
    unrendered: Vec<GridChange>,
    pointer: Pointer,
    // The grid size and cell size nvim has been told.
    grid: Synced<GridSize>,
    cell: Synced<CellSize>,
    // The error count on the badge, to draw attention when it rises.
    errors: u64,
    // The colours of Markdown documents, from the colorscheme.
    markdown_colors: HashMap<String, u32>,
}

const DROP: &str = r#"
local path, dir, split = ...
if dir then
  vim.cmd('cd ' .. vim.fn.fnameescape(path) .. ' | pwd')
  return
end
if split then
  vim.cmd.split(vim.fn.fnameescape(path))
  return
end
local ext = (path:match('%.(%w+)$') or ''):lower()
local images = { png = 1, jpg = 1, jpeg = 1, gif = 1, webp = 1, svg = 1 }
if vim.bo.filetype ~= 'markdown' or not images[ext] then
  vim.cmd.drop(vim.fn.fnameescape(path))
  return
end
local file = vim.api.nvim_buf_get_name(0)
local dir = file ~= '' and vim.fs.dirname(file) or vim.fn.getcwd()
local from = vim.split(dir, '/', { trimempty = true })
local to = vim.split(path, '/', { trimempty = true })
local i = 1
while from[i] and from[i] == to[i] do
  i = i + 1
end
local link = path
if i > 1 then
  local parts = {}
  for _ = i, #from do
    parts[#parts + 1] = '..'
  end
  vim.list_extend(parts, to, i)
  link = table.concat(parts, '/')
end
if link:find(' ') then
  link = '<' .. link .. '>'
end
vim.api.nvim_put({ '![](' .. link .. ')' }, 'c', vim.fn.mode() ~= 'i', true)
"#;

impl App {
    pub fn new(
        config: Config,
        fonts: JoinHandle<FontSystem>,
        nvim: UnboundedSender<NvimCommand>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let latency = config.latency.then(Latency::default);
        let markdown_proxy = proxy.clone();
        let engine = Engine::new(Arc::new(move |msg| {
            let _ = markdown_proxy.send_event(UserEvent::Markdown(msg));
        }));
        let pane = Pane::new(engine.clone(), config.preview_width);
        let windows = MarkdownWindows::new(engine);
        let images_proxy = proxy.clone();
        let images = ImageStore::spawn(move |done| {
            let _ = images_proxy.send_event(UserEvent::Images(done));
        });
        let desktop = desktop::new(config.hidden, proxy.clone());
        let vsync = VSync::new(proxy.clone())
            .inspect_err(|err| log::warn!("vsync thread not started: {err}"))
            .ok();
        Self {
            config,
            window: None,
            renderer: None,
            error: None,
            fonts: Some(fonts),
            nvim,
            proxy,
            vsync,
            latency,
            desktop,
            os: Os {
                mods: Mods::default(),
                focused: true,
                appearance: crate::appearance::system(),
                cover: (0, 0),
            },
            reveal: Reveal::Hidden {
                since: Instant::now(),
                cloaked: false,
            },
            shown: Shown::default(),
            place: None,
            zoom: 1.0,
            pane,
            windows,
            images,
            session: Session::default(),
            pacing: Pacing::default(),
            flushes: 0,
            dumped_rev: 0,
        }
    }

    pub fn exit_result(self) -> Result<()> {
        if let Some(latency) = &self.latency {
            latency.summary();
        }
        self.error.map_or(Ok(()), Err)
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        self.os.cover = event_loop
            .available_monitors()
            .map(|m| m.size())
            .fold((0, 0), |(w, h), s| (w.max(s.width), h.max(s.height)));
        self.load_wallpaper();
        let mut attrs = Window::default_attributes()
            .with_title("nvright")
            .with_inner_size(LogicalSize::new(1024.0, 640.0))
            .with_visible(false)
            .with_active(!self.config.hidden);
        let mut maximized = false;
        if let Some(saved) = self.desktop.saved_place() {
            let visible = event_loop.available_monitors().any(|m| {
                let (p, s) = (m.position(), m.size());
                let (x, y) = (saved.x + 50, saved.y + 10);
                x >= p.x && y >= p.y && x < p.x + s.width as i32 && y < p.y + s.height as i32
            });
            attrs = attrs.with_inner_size(PhysicalSize::new(saved.width, saved.height));
            maximized = saved.maximized;
            if visible {
                attrs = attrs.with_position(PhysicalPosition::new(saved.x, saved.y));
            }
            self.place = Some(saved);
        }
        let attrs = platform::window_attributes(attrs, &self.config);
        let window = Arc::new(event_loop.create_window(attrs)?);
        platform::window_created(&self.config);
        if self.config.blur {
            if self.config.opacity < 1.0 {
                platform::set_blur(&window, true);
            } else {
                log::warn!("blur needs opacity < 1, nothing to see through");
            }
        }
        let cloaked = platform::set_cloaked(&window, true);
        self.reveal.set_cloaked(cloaked);
        if cloaked {
            if maximized {
                window.set_maximized(true);
            }
            window.set_visible(true);
        } else if maximized {
            window.set_maximized(true);
        }
        let fonts = self.fonts.take().context("fonts already taken")?;
        let request = self.font_request();
        let renderer = Renderer::new(window.clone(), &self.config, fonts, request)?;
        if platform::SHOW_BEFORE_FIRST_FRAME && !self.config.hidden {
            window.set_visible(true);
        }
        window.request_redraw();
        self.pacing.refresh = refresh_interval(&window);
        if let Some(vsync) = &self.vsync {
            vsync.set_interval(self.pacing.refresh);
        }
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.reconcile();
        Ok(())
    }

    fn show_when_ready(&mut self, presented: bool) {
        let (Reveal::Hidden { cloaked, .. }, Some(window), Some(renderer)) =
            (self.reveal, &self.window, &self.renderer)
        else {
            return;
        };
        let size = window.inner_size();
        let grid = self.session.state.grids.get(&MAIN_GRID).map(|g| GridSize {
            cols: g.width() as u64,
            rows: g.height() as u64,
        });
        let frame = reveal::Frame {
            presented,
            sized: renderer.surface_size() == (size.width, size.height),
            settled: grid.is_some() && grid.as_ref() == self.session.grid.get(),
        };
        let Some(waited) = self.reveal.after_frame(frame, Instant::now()) else {
            return;
        };
        if !self.config.hidden && !(cloaked && platform::set_cloaked(window, false)) {
            window.set_visible(true);
        }
        if frame.ready() {
            log::info!("window shown after {waited:?} (cloaked: {cloaked})");
        } else {
            log::warn!(
                "window shown after {waited:?} without a final frame ({frame:?}, grid {grid:?} / {:?})",
                self.session.grid.get()
            );
        }
        window.request_redraw();
    }

    fn load_wallpaper(&self) {
        let Some(path) = self.config.background_image.clone() else {
            return;
        };
        let proxy = self.proxy.clone();
        crate::wallpaper::spawn(path, self.os.cover, move |image| {
            let image = image.map_err(|e| format!("{e:#}"));
            let _ = proxy.send_event(UserEvent::Wallpaper(image));
        });
    }

    fn on_settings(&mut self, request: SettingsRequest) -> rmpv::Value {
        use crate::settings::{Kind, OPTIONS};
        use rmpv::Value;
        match request {
            SettingsRequest::List => {
                let fonts = self
                    .renderer
                    .as_ref()
                    .map(Renderer::monospace_families)
                    .unwrap_or_default();
                let list = OPTIONS
                    .iter()
                    .map(|o| {
                        let (kind, choices): (&str, Option<Vec<String>>) = match o.kind {
                            Kind::Bool => ("bool", None),
                            Kind::Number => ("number", None),
                            Kind::Text => ("text", None),
                            Kind::Path => ("path", None),
                            Kind::Font => ("font", Some(fonts.clone())),
                            Kind::Choice(c) => {
                                ("choice", Some(c.iter().map(|s| s.to_string()).collect()))
                            }
                        };
                        let mut map = vec![
                            ("name".into(), o.name.into()),
                            ("kind".into(), kind.into()),
                            ("value".into(), o.get(&self.config).into()),
                            ("live".into(), o.live().into()),
                            ("help".into(), o.help.into()),
                        ];
                        if let Some(choices) = choices.filter(|c| !c.is_empty()) {
                            let choices = choices.into_iter().map(Value::from).collect();
                            map.push(("choices".into(), Value::Array(choices)));
                        }
                        Value::Map(map)
                    })
                    .collect();
                Value::Array(list)
            }
            SettingsRequest::Set {
                name,
                value,
                distro,
            } => {
                let (ok, msg) = match self.set_option(&name, &value, &distro) {
                    Ok(msg) => (true, msg),
                    Err(err) => (false, format!("{err:#}")),
                };
                Value::Array(vec![ok.into(), msg.into()])
            }
        }
    }

    fn set_option(&mut self, name: &str, value: &str, distro: &str) -> Result<String> {
        let opt = crate::settings::find(name).with_context(|| format!("unknown option {name}"))?;
        let value = match opt.kind {
            crate::settings::Kind::Path if cfg!(windows) => {
                crate::settings::windows_path(distro, value)
            }
            _ => value.to_string(),
        };
        if opt.kind == crate::settings::Kind::Path
            && !value.is_empty()
            && !crate::wallpaper::expand(&value).is_file()
        {
            anyhow::bail!("{value}: no such file");
        }
        let mut config = self.config.clone();
        if value.is_empty() {
            opt.reset(&mut config);
        } else {
            opt.set(&mut config, &value)?;
        }
        let shown = opt.get(&config);
        if let Some(file) = &config.file {
            let saved = if value.is_empty() { "" } else { &shown };
            crate::settings::save(file, opt, saved)?;
        }
        self.config = config;
        self.apply_option(opt.effect);
        if !opt.live() {
            return Ok(format!("{name} = {shown}, restart nvright to apply"));
        }
        if opt.effect == Effect::Blur && self.config.opacity >= 1.0 {
            return Ok(format!("{name} = {shown}, but it needs opacity < 1"));
        }
        Ok(format!("{name} = {shown}"))
    }

    // Brings the window up to date after an option changed in `self.config`.
    fn apply_option(&mut self, effect: Effect) {
        if effect == Effect::Restart {
            return;
        }
        if let Some(renderer) = &mut self.renderer {
            renderer.apply_config(&self.config);
        }
        match effect {
            // Brought up to date below, with everything else derived.
            Effect::Restart
            | Effect::Renderer
            | Effect::Font
            | Effect::Preview
            | Effect::Ime
            | Effect::Titlebar => {}
            Effect::Wallpaper => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.clear_wallpaper();
                }
                self.load_wallpaper();
            }
            Effect::Blur => {
                if let Some(window) = &self.window
                    && self.config.opacity < 1.0
                {
                    platform::set_blur(window, self.config.blur);
                }
            }
            Effect::PanelWidth => {
                let effects = self.pane.set_width(self.config.preview_width);
                self.on_pane(effects);
            }
            Effect::Appearance => self.send_appearance(),
            Effect::OptionAsAlt => {
                if let Some(window) = &self.window {
                    platform::set_option_as_alt(window, self.config.option_as_alt);
                }
            }
        }
        self.reconcile();
        self.request_redraw();
    }

    fn font_request(&self) -> FontRequest {
        font_request(&self.config, &self.session.state, self.zoom)
    }

    // Brings what is derived from the config, Neovim's state, the window and
    // the zoom up to date, in the order each depends on the last, and pushes
    // what changed: the font (and with it the cell size), the split between
    // the grid and the preview, the grid and cell sizes nvim is told, the
    // preview's look, the title bar's colour and the input method.
    //
    // Cheap when nothing changed, so it runs after anything that might have.
    fn reconcile(&mut self) {
        let request = self.font_request();
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        let font_changed = renderer.set_font(request);
        let Some(geometry) = self.geometry() else {
            return;
        };
        self.pane.set_geometry(&geometry);
        if let Some(GridSize { cols, rows }) = self.session.grid.update(geometry.grid_size()) {
            self.send(NvimCommand::Resize { cols, rows });
        }
        if let Some(cell) = self.session.cell.update(geometry.cell) {
            self.send(NvimCommand::Lua(
                "vim.g.nvright_cell = { ... }".into(),
                vec![cell.width.into(), cell.height.into()],
            ));
        }
        self.update_markdown(geometry.cell);
        self.update_titlebar();
        self.update_ime();
        if font_changed {
            self.request_redraw();
        }
    }

    // Tells the preview pane and the Markdown windows how their text looks
    // now, and lets them lay their documents out again if that or anything
    // else they depend on changed.
    fn update_markdown(&mut self, cell: crate::geometry::CellSize) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        if !self.pane.is_open() && self.windows.is_empty() {
            return;
        }
        let scale = renderer.scale() as f32;
        let defaults = self.session.state.hl.defaults();
        let look = Look {
            scale: scale * self.zoom,
            size: match self.config.preview_font_size {
                Some(pt) => (pt * crate::renderer::font::PX_PER_PT * scale * self.zoom).round(),
                None => renderer.text_size_px(),
            },
            family: (self.config.preview_font.clone())
                .or_else(|| platform::PREVIEW_FONT.map(str::to_string)),
            mono: renderer.mono_family(),
            hinting: self.config.hinting,
            theme: markdown::theme(&self.session.markdown_colors, defaults.fg, defaults.bg),
        };
        if self.pane.is_open() {
            self.pane.set_look(look.clone());
            self.pane.layout(&self.images, || renderer.font_db());
        }
        if !self.windows.is_empty() {
            self.windows.set_look(look);
            let state = &self.session.state;
            (self.windows).layout(state, cell, &mut self.images, || renderer.font_db());
            for (win, rows) in self.windows.fits(&self.session.state, cell) {
                self.send(NvimCommand::Lua(
                    crate::mdwin::FIT.into(),
                    vec![win.into(), rows.into()],
                ));
            }
        }
    }

    fn on_pane(&mut self, effects: Vec<pane::Effect>) {
        for effect in effects {
            match effect {
                // Done below.
                pane::Effect::Resize => {}
                pane::Effect::Redraw => self.request_redraw(),
                pane::Effect::GotoLine(line) => self.send(NvimCommand::Lua(
                    "_G.nvright_preview.goto_line(...)".into(),
                    vec![line.into()],
                )),
                pane::Effect::OpenFile(path) => self.send(NvimCommand::Lua(
                    "_G.nvright_preview.open_file(...)".into(),
                    vec![path.into()],
                )),
                // Through the same code as a URL in the grid.
                pane::Effect::OpenUrl(url) => self.desktop.open_url(&url),
            }
        }
        self.reconcile();
    }

    fn on_nvim(&mut self, event: NvimEvent) {
        match event {
            NvimEvent::Preview(event) => {
                let effects = self.pane.on_nvim(event, &mut self.images);
                self.on_pane(effects);
            }
            NvimEvent::MarkdownTheme(colors) => {
                self.session.markdown_colors = colors;
                self.reconcile();
                self.request_redraw();
            }
            NvimEvent::MarkdownWindow(event) => {
                if self.windows.on_nvim(event, &mut self.images) {
                    self.reconcile();
                    self.request_redraw();
                }
            }
            NvimEvent::Kitty(event) => {
                if self.images.on_kitty(event) {
                    self.request_redraw();
                }
            }
            NvimEvent::UiImg(event) => {
                if self.images.on_ui_img(event) {
                    self.request_redraw();
                }
            }
            NvimEvent::MultiCursors(cells) => {
                self.session.overlays.mcursors = cells;
                self.request_redraw();
            }
            NvimEvent::Marks(event) => {
                let session = &mut self.session;
                let open = session.state.viewports.values().map(|v| v.win);
                session.overlays.marks.apply(event, open);
                self.request_redraw();
            }
            NvimEvent::Recent(event) => self.desktop.note_recent(event),
            NvimEvent::Spawn(distro) => self.desktop.spawn_window(&distro),
            NvimEvent::WheelLines(ver, hor) => {
                log::debug!("mousescroll: ver {ver}, hor {hor}");
                self.session.pointer.set_wheel_lines(hor, ver);
            }
            NvimEvent::Badge(errors, percent) => self.on_badge(errors, percent),
            NvimEvent::Attention => self.attention(),
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        self.reconcile();
    }

    fn shortcut(&mut self, key: &KeyEvent) -> bool {
        if key.state != ElementState::Pressed {
            return false;
        }
        let m = self.os.mods;
        let ctrl_only = m.primary_only();
        if ctrl_only && m.shift && key.physical_key == PhysicalKey::Code(KeyCode::KeyV) {
            self.paste_clipboard();
            return true;
        }
        if ctrl_only && m.shift && key.physical_key == PhysicalKey::Code(KeyCode::KeyM) {
            if !key.repeat {
                self.send(NvimCommand::Lua(crate::preview::TOGGLE.to_string(), vec![]));
            }
            return true;
        }
        if ctrl_only && m.shift && key.physical_key == PhysicalKey::Code(KeyCode::KeyN) {
            if !key.repeat {
                self.send(NvimCommand::Lua(crate::distros::NEW.to_string(), vec![]));
            }
            return true;
        }
        match &key.logical_key {
            Key::Character(c) if ctrl_only && (c == "+" || c == "=") => {
                self.set_zoom(self.zoom * ZOOM_STEP)
            }
            Key::Character(c) if ctrl_only && c == "-" => self.set_zoom(self.zoom / ZOOM_STEP),
            Key::Character(c) if ctrl_only && c == "0" => self.set_zoom(1.0),
            Key::Named(NamedKey::Enter) if m.alt && !m.ctrl && !m.logo && !key.repeat => {
                if let Some(window) = &self.window {
                    if window.fullscreen().is_some() {
                        window.set_fullscreen(None::<Fullscreen>);
                    } else {
                        window.set_maximized(!window.is_maximized());
                    }
                }
            }
            _ => return false,
        }
        true
    }

    // Lets the input method compose where Neovim takes text, per the `ime` setting.
    fn update_ime(&mut self) {
        let Some(window) = &self.window else { return };
        let wanted = match self.config.ime {
            crate::config::Ime::Always => true,
            crate::config::Ime::Never => false,
            crate::config::Ime::Insert => self.session.state.mode.takes_text(),
        };
        let Some(allowed) = self.shown.ime.update(wanted) else {
            return;
        };
        window.set_ime_allowed(allowed);
        self.shown.ime_area.forget();
        if !allowed && self.session.overlays.preedit.take().is_some() {
            self.request_redraw();
        }
    }

    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Preedit(text, caret) => {
                let caret = caret.map(|(start, _)| start);
                let session = &mut self.session;
                let preedit = Preedit::new(text, caret, &mut session.state.text);
                if preedit != session.overlays.preedit {
                    session.overlays.preedit = preedit;
                    self.request_redraw();
                }
            }
            Ime::Commit(text) => {
                self.session.overlays.preedit = None;
                if !text.is_empty() {
                    let keys = input::escape_text(&text);
                    if let Some(latency) = &mut self.latency {
                        latency.input("ime", &keys);
                    }
                    self.hide_pointer();
                    self.pacing.key_sent = Some(Instant::now());
                    self.send(NvimCommand::Input(keys));
                }
                self.request_redraw();
            }
            Ime::Enabled => {}
            Ime::Disabled => {
                if self.session.overlays.preedit.take().is_some() {
                    self.request_redraw();
                }
            }
        }
    }

    // Puts the input method's candidate window under the cursor.
    fn place_ime(&mut self) {
        if self.shown.ime.get() != Some(&true) {
            return;
        }
        let (Some(window), Some(renderer)) = (&self.window, &self.renderer) else {
            return;
        };
        let Some(cell) = renderer.cursor_cell() else {
            return;
        };
        if let Some(Rect { x, y, w, h }) = self.shown.ime_area.update(cell) {
            window.set_ime_cursor_area(
                PhysicalPosition::new(x as f64, y as f64),
                PhysicalSize::new(w as f64, h as f64),
            );
        }
    }

    // Bounces the Dock icon (flashes the taskbar button elsewhere) once, if
    // nvright isn't the focused app.
    fn attention(&self) {
        if !self.os.focused
            && let Some(window) = &self.window
        {
            self.desktop.request_attention(window);
        }
    }

    fn on_badge(&mut self, errors: u64, percent: Option<u8>) {
        self.desktop.set_badge(errors, percent);
        if desktop::errors_want_attention(self.session.errors, errors, self.os.focused) {
            self.attention();
        }
        self.session.errors = errors;
    }

    // Paints the title bar in Neovim's background, where the OS lets us.
    fn update_titlebar(&mut self) {
        let Some(window) = &self.window else { return };
        let state = &self.session.state;
        let wanted = platform::titlebar_color(platform::TitlebarInputs {
            enabled: self.config.titlebar,
            opacity: self.config.opacity,
            drawn: !state.grids.is_empty(),
            background: state.hl.defaults().bg,
            dark_mode: self.os.appearance == Some(winit::window::Theme::Dark),
        });
        if let Some(color) = self.shown.titlebar.update(wanted) {
            platform::set_titlebar(window, color);
        }
    }

    fn send_appearance(&mut self) {
        if let Some(theme) = self.os.appearance {
            let args = vec![
                crate::appearance::name(theme).into(),
                self.config.system_background.into(),
            ];
            self.send(NvimCommand::Lua(crate::appearance::CHANGED.into(), args));
        }
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn open_path(&mut self, path: &std::path::Path, split: bool) {
        let dir = path.is_dir();
        let path = crate::nvim::launch::nvim_path(&self.config.nvim, &path.to_string_lossy());
        self.send(NvimCommand::Lua(
            DROP.into(),
            vec![path.into(), dir.into(), split.into()],
        ));
    }

    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        if self.nvim.send(NvimCommand::Quit).is_err() {
            event_loop.exit();
        }
    }

    // Files and links from the Finder, the Dock or `open`.
    fn on_open(&mut self, requests: Vec<crate::os_events::OpenRequest>) {
        for request in requests {
            match request.line {
                None => self.open_path(std::path::Path::new(&request.path), false),
                Some(line) => self.send(NvimCommand::Lua(
                    crate::links::OPEN.into(),
                    vec![
                        0.into(),
                        request.path.into(),
                        line.into(),
                        request.column.map_or(rmpv::Value::Nil, Into::into),
                    ],
                )),
            }
        }
        if let Some(window) = &self.window {
            window.focus_window();
        }
    }

    fn on_menu(&mut self, action: crate::os_events::MenuAction) {
        use crate::os_events::MenuAction;
        match action {
            MenuAction::NewWindow => self.desktop.spawn_window(""),
            MenuAction::Settings => self.send(NvimCommand::Lua(
                "if _G.nvright_settings then _G.nvright_settings() end".into(),
                vec![],
            )),
            MenuAction::Preview => {
                self.send(NvimCommand::Lua(crate::preview::TOGGLE.to_string(), vec![]))
            }
            MenuAction::ZoomIn => self.set_zoom(self.zoom * ZOOM_STEP),
            MenuAction::ZoomOut => self.set_zoom(self.zoom / ZOOM_STEP),
            MenuAction::ZoomReset => self.set_zoom(1.0),
            MenuAction::Paste => self.paste_clipboard(),
            MenuAction::Keys(keys) => {
                self.pacing.key_sent = Some(Instant::now());
                self.send(NvimCommand::Input(keys.to_string()));
            }
        }
    }

    fn paste_clipboard(&mut self) {
        match crate::clipboard::read() {
            Some(Clip::Text(text)) => {
                self.hide_pointer();
                self.send(NvimCommand::Paste(text));
            }
            Some(Clip::Image(png)) => self.send(NvimCommand::Lua(
                crate::clipboard::SAVE_IMAGE.into(),
                vec![rmpv::Value::Binary(png)],
            )),
            None => log::debug!("nothing to paste"),
        }
    }

    fn track_geometry(&mut self) {
        let Some(window) = &self.window else { return };
        if window.is_maximized()
            || window.fullscreen().is_some()
            || window.is_minimized() == Some(true)
        {
            return;
        }
        if let Ok(pos) = window.outer_position() {
            let size = window.inner_size();
            self.place = Some(WindowState {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
                maximized: false,
            });
        }
    }

    // The window's split between the grid and the preview pane.
    fn geometry(&self) -> Option<Geometry> {
        let renderer = self.renderer.as_ref()?;
        Some(Geometry {
            surface: renderer.surface_size(),
            cell: renderer.cell_size(),
            panel: self.pane.fraction(),
        })
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        log::error!("{err:#}");
        self.error = Some(err);
        event_loop.exit();
    }

    fn on_redraw(&mut self, batch: Vec<RedrawEvent>) {
        self.pacing.key_sent = None;
        self.log_batch(&batch);
        let Some(flushed) = self.session.state.apply(&batch) else {
            return;
        };
        if flushed.bell {
            self.attention();
        }
        if log::log_enabled!(log::Level::Debug) {
            self.dump_changed_rows();
        }
        self.session.unrendered.extend(flushed.changes);
        self.reconcile();
        if let Some(window) = &self.window {
            if let Some(title) = flushed.title {
                window.set_title(if title.is_empty() { "nvright" } else { &title });
            }
            window.request_redraw();
        }
    }

    // Logs the rows that changed since the last time this ran.
    fn dump_changed_rows(&mut self) {
        let since = std::mem::replace(&mut self.dumped_rev, crate::editor::current_rev());
        let state = &self.session.state;
        let mut ids: Vec<_> = state.grids.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let grid = &state.grids[&id];
            for (r, row) in grid.rows.iter().enumerate() {
                if row.rev >= since {
                    log::debug!("g{id} {r:3}│{}│", grid.row_text(r, &state.text));
                }
            }
        }
        let c = state.cursor;
        log::debug!("cursor: g{} r{} c{}", c.grid, c.row, c.col);
    }

    fn send(&self, cmd: NvimCommand) {
        let _ = self.nvim.send(cmd);
    }

    // Route a pointer event against the current layout and carry out what it asks.
    fn route(&mut self, event: impl FnOnce(&mut Pointer, &pointer::Layout) -> Vec<Intent>) {
        let (Some(geometry), Some(renderer)) = (self.geometry(), &self.renderer) else {
            return;
        };
        let session = &mut self.session;
        let layout = pointer::Layout {
            state: &session.state,
            geometry,
            multigrid: self.config.multigrid,
            panel: pointer::Panel {
                scroll: self.pane.scroll(),
                text_px: renderer.text_size_px(),
                doc: self.pane.doc(),
            },
            docs: self.windows.hits(&session.state, geometry.cell),
        };
        for intent in event(&mut session.pointer, &layout) {
            self.carry_out(intent);
        }
    }

    fn carry_out(&mut self, intent: Intent) {
        match intent {
            Intent::Mouse {
                button,
                action,
                modifier,
                grid,
                row,
                col,
            } => self.send(NvimCommand::Mouse {
                button,
                action,
                modifier,
                grid,
                row,
                col,
            }),
            Intent::ScrollbarTo { win, top } => self.send(NvimCommand::Lua(
                crate::scrollbar::SCROLL_TO.into(),
                vec![win.into(), top.into()],
            )),
            Intent::FollowLink { grid, link } => self.follow(grid, link),
            Intent::FollowDocLink { win, url } => match markdown::link_target(&url) {
                markdown::LinkTarget::Web(url) => self.desktop.open_url(&url),
                markdown::LinkTarget::File(path) => self.send(NvimCommand::Lua(
                    crate::mdwin::OPEN_FILE.into(),
                    vec![win.into(), path.into()],
                )),
                markdown::LinkTarget::Anchor(anchor) => {
                    if let Some(line) = self.windows.anchor_line(win, &anchor) {
                        self.send(NvimCommand::Lua(
                            crate::mdwin::SHOW_LINE.into(),
                            vec![win.into(), line.into()],
                        ))
                    }
                }
                markdown::LinkTarget::Unsupported => log::info!("mdwin: link not followed: {url}"),
            },
            Intent::PreviewClick { x, y } => {
                let effects = self.pane.click(x, y);
                self.on_pane(effects);
            }
            Intent::DocScroll { win, rows } => {
                if self.windows.scroll(win, rows) {
                    self.reconcile();
                    self.request_redraw();
                }
            }
            Intent::PreviewScroll { dy } => {
                let effects = self.pane.wheel(dy);
                self.on_pane(effects);
            }
            Intent::Zoom(steps) => self.set_zoom(self.zoom * ZOOM_STEP.powi(steps)),
            Intent::BarHighlight => self.request_redraw(),
            Intent::LinkCursor(on_link) => {
                if let Some(window) = &self.window {
                    window.set_cursor(if on_link {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    });
                }
            }
            Intent::Latency(kind, detail) => {
                if let Some(latency) = &mut self.latency {
                    latency.input(kind, detail);
                }
            }
        }
    }

    fn follow(&self, grid: u64, link: Link) {
        match link {
            Link::Url(url) => self.desktop.open_url(&url),
            Link::File { path, line, col } => {
                let win = self.session.state.viewports.get(&grid).map_or(0, |v| v.win);
                let num = |n: Option<u32>| n.map_or(rmpv::Value::Nil, rmpv::Value::from);
                self.send(NvimCommand::Lua(
                    crate::links::OPEN.into(),
                    vec![win.into(), path.into(), num(line), num(col)],
                ));
            }
        }
    }

    fn hide_pointer(&mut self) {
        self.set_pointer_visible(false);
    }

    fn show_pointer(&mut self) {
        self.set_pointer_visible(true);
    }

    fn set_pointer_visible(&mut self, visible: bool) {
        if let Some(window) = &self.window
            && self.shown.pointer.update(visible).is_some()
        {
            window.set_cursor_visible(visible);
        }
    }

    fn log_batch(&mut self, batch: &[RedrawEvent]) {
        self.flushes += 1;
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        if log::log_enabled!(log::Level::Trace) {
            for ev in batch {
                log::trace!("  {ev}");
            }
        }
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for ev in batch {
            match counts.iter_mut().find(|(name, _)| *name == ev.name()) {
                Some((_, n)) => *n += 1,
                None => counts.push((ev.name(), 1)),
            }
        }
        let summary: Vec<String> = counts
            .iter()
            .map(|(name, n)| format!("{name}×{n}"))
            .collect();
        log::debug!(
            "flush #{}: {} events [{}]",
            self.flushes,
            batch.len(),
            summary.join(", ")
        );
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none()
            && let Err(err) = self.init(event_loop)
        {
            self.fail(event_loop, err);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::ModifiersChanged(m) => {
                self.os.mods = Mods::new(m, self.config.option_as_alt);
                let mods = self.os.mods;
                self.route(|p, layout| p.modifiers(mods, layout));
                return;
            }
            WindowEvent::KeyboardInput {
                event: key,
                is_synthetic,
                ..
            } => {
                let keys = (key.state == ElementState::Pressed)
                    .then(|| input::translate(&key.logical_key, key.text.as_deref(), self.os.mods))
                    .flatten();
                log::debug!(
                    target: "nvright::keys",
                    "{:?}{} {:?} physical={:?} text={:?} mod={:?} → {:?}",
                    key.state,
                    if key.repeat { " (repeat)" } else { "" },
                    key.logical_key,
                    key.physical_key,
                    key.text,
                    self.os.mods,
                    keys,
                );
                if *is_synthetic {
                    log::debug!(target: "nvright::keys", "  (synthetic event, ignored)");
                    return;
                }
                // Keys the input method is composing with are its own.
                if self.session.overlays.preedit.is_some() {
                    return;
                }
                if self.shortcut(key) {
                    return;
                }
                if let Some(keys) = keys {
                    if let Some(latency) = &mut self.latency {
                        latency.input("key", &keys);
                    }
                    self.hide_pointer();
                    self.pacing.key_sent = Some(Instant::now());
                    self.send(NvimCommand::Input(keys));
                }
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (pos, mods) = ((position.x, position.y), self.os.mods);
                self.show_pointer();
                self.session.pointer.set_position(pos);
                self.route(|p, layout| p.moved(pos, mods, layout));
                return;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (state, button, mods) = (*state, *button, self.os.mods);
                self.show_pointer();
                self.route(|p, layout| p.button(state, button, mods, layout));
                return;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (delta, mods) = (*delta, self.os.mods);
                self.route(|p, layout| p.wheel(delta, mods, layout));
                return;
            }
            WindowEvent::Focused(gained) => {
                self.os.focused = *gained;
                self.send(NvimCommand::Focus(*gained));
                if *gained && let Some(window) = &self.window {
                    window.request_redraw();
                }
                return;
            }
            // Frames are skipped while the window is hidden (another Space,
            // minimized, covered), so draw again once it can be seen.
            WindowEvent::Occluded(false) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                return;
            }
            WindowEvent::ThemeChanged(theme) => {
                if self.os.appearance != Some(*theme) {
                    self.os.appearance = Some(*theme);
                    self.send_appearance();
                    self.reconcile();
                }
                return;
            }
            WindowEvent::Ime(ime) => {
                self.on_ime(ime.clone());
                return;
            }
            WindowEvent::PinchGesture { delta, .. } => {
                self.set_zoom(self.zoom * (1.0 + *delta as f32));
                return;
            }
            WindowEvent::DroppedFile(path) => {
                let split = platform::ctrl_down(self.os.mods.primary());
                self.open_path(path, split);
            }
            WindowEvent::CloseRequested => {
                self.quit(event_loop);
                return;
            }
            _ => {}
        }

        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        match event {
            WindowEvent::Resized(size) => {
                // eprintln!("resized {}x{}", size.width, size.height);
                renderer.resize(size.width, size.height);
                self.reconcile();
                self.track_geometry();
                self.request_redraw();
            }
            WindowEvent::Moved(_) => {
                if let Some(window) = &self.window {
                    self.pacing.refresh = refresh_interval(window);
                    if let Some(vsync) = &self.vsync {
                        vsync.set_interval(self.pacing.refresh);
                    }
                }
                self.track_geometry();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                renderer.set_scale(scale_factor);
                self.reconcile();
            }
            WindowEvent::RedrawRequested => {
                let duration = Duration::from_millis(self.config.scroll_animation_ms);
                let scrolling = self.pane.tick(Instant::now(), duration);
                let session = &mut self.session;
                let mut docs = self.windows.paints(&session.state, renderer.cell_size());
                docs.extend(self.pane.paint());
                let result = renderer.render(crate::renderer::Scene {
                    editor: &session.state,
                    overlays: &session.overlays,
                    changes: std::mem::take(&mut session.unrendered),
                    images: &self.images,
                    docs,
                    bar_highlight: session.pointer.bar_highlight(),
                });
                self.pacing.animating = renderer.animating() || scrolling;
                self.images.end_frame();
                let busy = self.pacing.animating || self.reveal.is_hidden();
                match &self.vsync {
                    Some(vsync) => vsync.set_active(busy),
                    None if busy => {
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                    None => {}
                }
                let presented = matches!(result, Ok(Some(_)));
                match result {
                    Ok(Some(frame)) => {
                        if let Some(latency) = &mut self.latency {
                            latency.presented(frame);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => return self.fail(event_loop, err),
                }
                self.show_when_ready(presented);
                self.place_ime();
            }
            _ => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let Some(window) = &self.window else { return };
        if let Some(place) = platform::saved_geometry(window, self.place) {
            self.desktop.save_place(place);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Redraw(batch, flushed) => {
                if let Some(latency) = &mut self.latency {
                    latency.flushed(flushed);
                }
                self.on_redraw(batch)
            }
            UserEvent::NvimExited(Ok(reason)) => {
                log::info!("{reason}");
                event_loop.exit();
            }
            UserEvent::NvimExited(Err(err)) => self.fail(event_loop, anyhow::anyhow!(err)),
            UserEvent::NvimReattached => {
                log::info!("attached to the new server");
                self.session = Session::default();
                self.images.reset();
                if let Some(renderer) = &mut self.renderer {
                    renderer.reset_animations();
                }
                self.windows.reset(&mut self.images);
                let effects = self.pane.reset(&mut self.images);
                self.on_pane(effects);
            }
            UserEvent::Nvim(event) => self.on_nvim(event),
            UserEvent::Images(done) => {
                let loaded = matches!(done, Done::Loaded(..));
                if self.images.done(done) {
                    if loaded {
                        self.pane.image_sized();
                        self.reconcile();
                    }
                    self.request_redraw();
                }
            }
            UserEvent::Wallpaper(Ok(image)) => {
                if let (Some(renderer), Some(window)) = (&mut self.renderer, &self.window) {
                    renderer.set_wallpaper(&image);
                    window.request_redraw();
                }
            }
            UserEvent::Wallpaper(Err(err)) => log::warn!("{err}"),
            UserEvent::Settings(request, reply) => {
                let _ = reply.send(self.on_settings(request));
            }
            UserEvent::Snapshot(id) => {
                if let (Some(renderer), Some(window)) = (&mut self.renderer, &self.window) {
                    renderer.request_snapshot(crate::snapshot::path(id));
                    window.request_redraw();
                }
            }
            UserEvent::JumpListRemoved(removed) => self.desktop.forget_recent(&removed),
            UserEvent::Markdown(msg) => match msg.key() {
                DocKey::Pane => {
                    let effects = self.pane.on_msg(msg, &mut self.images);
                    self.on_pane(effects);
                }
                DocKey::Window(_) => {
                    if self.windows.on_msg(msg, &mut self.images) {
                        // A failed image changes the sizes a layout uses.
                        self.reconcile();
                        self.request_redraw();
                    }
                }
            },
            UserEvent::Open(requests) => self.on_open(requests),
            UserEvent::Menu(action) => self.on_menu(action),
            UserEvent::Quit => self.quit(event_loop),
            UserEvent::VSync => {
                let last_present = self.renderer.as_ref().and_then(Renderer::last_present);
                if self.pacing.frame_due(Instant::now(), last_present) {
                    self.request_redraw();
                }
            }
        }
    }
}

const NVIM_DEFAULT_GUIFONT: &str = "Source Code Pro,DejaVu Sans Mono,Courier New,monospace";

fn font_request(config: &Config, state: &EditorState, zoom: f32) -> FontRequest {
    let guifont = state
        .guifont
        .as_deref()
        .filter(|g| *g != NVIM_DEFAULT_GUIFONT)
        .map(FontRequest::parse_guifont)
        .unwrap_or_default();
    let defaults = FontRequest::default();
    FontRequest {
        families: config.font.clone().map_or(guifont.families, |f| vec![f]),
        size_pt: config
            .font_size
            .or(guifont.size)
            .unwrap_or(defaults.size_pt)
            * zoom,
        linespace: state.linespace as f32,
        weight: config
            .font_weight
            .or(guifont.weight)
            .unwrap_or(defaults.weight),
        hinting: config.hinting,
    }
}

fn refresh_interval(window: &Window) -> Duration {
    window
        .current_monitor()
        .and_then(|m| m.refresh_rate_millihertz())
        .filter(|&mhz| mhz > 0)
        .map_or(Duration::from_micros(16_667), |mhz| {
            Duration::from_nanos(1_000_000_000_000 / mhz as u64)
        })
}
