use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use cosmic_text::FontSystem;
use tokio::sync::mpsc::UnboundedSender;

use crate::config::Config;
use crate::editor::{EditorState, Layer, MAIN_GRID};
use crate::input::{self, Mods};
use crate::latency::Latency;
use crate::links::Link;
use crate::nvim::NvimCommand;
use crate::nvim::redraw::RedrawEvent;
use crate::preview::layout::{Document, Params};
use crate::clipboard::Clip;
use crate::kitty::{FitKey, Fitted, Kitty};
use crate::preview::{LinkTarget, Preview, PreviewEvent, PreviewMsg};
use crate::renderer::Renderer;
use crate::renderer::font::FontRequest;
use crate::settings::Effect;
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
    Preview(PreviewEvent),
    WheelLines(f64, f64),
    #[cfg_attr(not(windows), allow(dead_code))]
    Snapshot(u64),
    PreviewMsg(PreviewMsg),
    KittyData(Vec<u8>),
    KittyDistro(String),
    UiImg(crate::ui_img::Event),
    MultiCursors(Vec<(u32, u32)>),
    KittyFitted(FitKey, Arc<Fitted>),
    Marks(crate::scrollbar::MarksEvent),
    Recent(crate::jumplist::RecentEvent),
    JumpListRemoved(Vec<String>),
    Wallpaper(Result<image::RgbaImage, String>),
    Spawn(String),
    Settings(SettingsRequest, tokio::sync::oneshot::Sender<rmpv::Value>),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Open(Vec<crate::os_events::OpenRequest>),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Menu(crate::os_events::MenuAction),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quit,
    // Errors in all buffers, and the lowest LSP progress percentage if any.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Badge(u64, Option<u8>),
    Attention,
}

#[derive(Debug)]
pub enum SettingsRequest {
    List,
    Set {
        name: String,
        value: String,
        distro: String,
    },
}

pub struct App {
    config: Config,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    error: Option<anyhow::Error>,
    state: EditorState,
    flushes: u64,
    fonts: Option<JoinHandle<FontSystem>>,
    nvim: UnboundedSender<NvimCommand>,
    requested_grid: Option<(u64, u64)>,
    mods: Mods,
    ime_allowed: bool,
    appearance: Option<winit::window::Theme>,
    focused: bool,
    errors: u64,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    titlebar: Option<Option<u32>>,
    ime_area: Option<[f32; 4]>,
    mouse: (f64, f64),
    pointer_on_link: bool,
    link_click: bool,
    scroll_accum: (f64, f64),
    wheel_lines: (f64, f64),
    zoom_accum: f64,
    dragging: Option<&'static str>,
    drag_grid: Option<(u64, i64, i64)>,
    bar_hover: Option<u64>,
    bar_drag: Option<u64>,
    bar_sent: Option<u64>,
    recent: Option<crate::jumplist::Recent>,
    jump_proxy: EventLoopProxy<UserEvent>,
    cover: (u32, u32),
    last_mouse_cell: Option<(u64, u64)>,
    pointer_visible: bool,
    latency: Option<Latency>,
    animating: bool,
    vsync: Option<VSync>,
    refresh: Duration,
    key_sent: Option<Instant>,
    zoom: f32,
    geometry: Option<WindowState>,
    hidden_since: Option<Instant>,
    cloaked: bool,
    preview: Preview,
    kitty: Kitty,
    cell_sent: Option<(f32, f32)>,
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

const MAX_HIDDEN: Duration = Duration::from_millis(1500);

impl App {
    pub fn new(
        config: Config,
        fonts: JoinHandle<FontSystem>,
        nvim: UnboundedSender<NvimCommand>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let latency = config.latency.then(Latency::default);
        let preview_proxy = proxy.clone();
        let preview = Preview::new(Arc::new(move |msg| {
            let _ = preview_proxy.send_event(UserEvent::PreviewMsg(msg));
        }));
        let kitty_proxy = proxy.clone();
        let kitty = Kitty::new(move |key, image| {
            let _ = kitty_proxy.send_event(UserEvent::KittyFitted(key, image));
        });
        let jump_proxy = proxy.clone();
        let vsync = VSync::new(proxy)
            .inspect_err(|err| log::warn!("vsync thread not started: {err}"))
            .ok();
        Self {
            config,
            window: None,
            renderer: None,
            error: None,
            state: EditorState::default(),
            flushes: 0,
            fonts: Some(fonts),
            nvim,
            requested_grid: None,
            mods: Mods::default(),
            ime_allowed: false,
            appearance: crate::appearance::system(),
            focused: true,
            errors: 0,
            titlebar: None,
            ime_area: None,
            mouse: (0.0, 0.0),
            pointer_on_link: false,
            link_click: false,
            scroll_accum: (0.0, 0.0),
            wheel_lines: (1.0, 1.0),
            zoom_accum: 0.0,
            dragging: None,
            drag_grid: None,
            bar_hover: None,
            bar_drag: None,
            bar_sent: None,
            recent: None,
            jump_proxy,
            cover: (0, 0),
            last_mouse_cell: None,
            pointer_visible: true,
            latency,
            animating: false,
            vsync,
            refresh: Duration::from_micros(16_667),
            key_sent: None,
            zoom: 1.0,
            geometry: None,
            hidden_since: Some(Instant::now()),
            cloaked: false,
            preview,
            kitty,
            cell_sent: None,
        }
    }

    pub fn exit_result(self) -> Result<()> {
        if let Some(latency) = &self.latency {
            latency.summary();
        }
        self.error.map_or(Ok(()), Err)
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        self.cover = event_loop
            .available_monitors()
            .map(|m| m.size())
            .fold((0, 0), |(w, h), s| (w.max(s.width), h.max(s.height)));
        self.load_wallpaper();
        let mut attrs = Window::default_attributes()
            .with_title("nvright")
            .with_inner_size(LogicalSize::new(1024.0, 640.0))
            .with_visible(false)
            .with_active(!self.config.hidden);
        #[cfg(windows)]
        if self.config.hidden {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_skip_taskbar(true);
        }
        let mut maximized = false;
        if let Some(saved) = WindowState::load().filter(|_| !self.config.hidden) {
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
            self.geometry = Some(saved);
        }
        #[cfg(windows)]
        if self.config.opacity < 1.0 {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_no_redirection_bitmap(true);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs
                .with_transparent(self.config.opacity < 1.0)
                .with_option_as_alt(mac_option_as_alt(self.config.option_as_alt));
        }
        let window = Arc::new(event_loop.create_window(with_icon(attrs))?);
        #[cfg(target_os = "macos")]
        if !self.config.hidden {
            crate::macos::set_menu();
        }
        if self.config.blur {
            if self.config.opacity < 1.0 {
                crate::window_state::set_blur(&window, true);
            } else {
                log::warn!("blur needs opacity < 1, nothing to see through");
            }
        }
        self.cloaked = crate::window_state::set_cloaked(&window, true);
        if self.cloaked {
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
        // macOS sends no redraw events to a hidden window, so waiting for the
        // first frame before showing it would keep it hidden forever.
        #[cfg(target_os = "macos")]
        if !self.config.hidden {
            window.set_visible(true);
        }
        window.request_redraw();
        self.refresh = refresh_interval(&window);
        if let Some(vsync) = &self.vsync {
            vsync.set_interval(self.refresh);
        }
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.sync_grid_size();
        Ok(())
    }

    fn show_when_ready(&mut self, presented: bool) {
        let (Some(since), Some(window), Some(renderer)) =
            (self.hidden_since, &self.window, &self.renderer)
        else {
            return;
        };
        let size = window.inner_size();
        let sized = renderer.surface_size() == (size.width, size.height);
        let grid = self
            .state
            .grids
            .get(&MAIN_GRID)
            .map(|g| (g.width() as u64, g.height() as u64));
        let settled = grid.is_some() && grid == self.requested_grid;
        let waited = since.elapsed();
        if !(presented && sized && settled) && waited < MAX_HIDDEN {
            return;
        }
        if !self.config.hidden
            && !(self.cloaked && crate::window_state::set_cloaked(window, false))
        {
            window.set_visible(true);
        }
        if presented && sized && settled {
            log::info!(
                "window shown after {waited:?} (cloaked: {})",
                self.cloaked
            );
        } else {
            log::warn!(
                "window shown after {waited:?} without a final frame \
                 (presented {presented}, sized {sized}, grid {grid:?} / {:?})",
                self.requested_grid
            );
        }
        window.request_redraw();
        self.hidden_since = None;
    }

    fn load_wallpaper(&self) {
        let Some(path) = self.config.background_image.clone() else {
            return;
        };
        let proxy = self.jump_proxy.clone();
        crate::wallpaper::spawn(path, self.cover, move |image| {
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
            Effect::Restart | Effect::Renderer => {}
            Effect::Font => self.refresh_font(),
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
                    crate::window_state::set_blur(window, self.config.blur);
                }
            }
            Effect::PanelWidth => {
                if self.preview.open {
                    if let Some(renderer) = &mut self.renderer {
                        renderer.set_panel(self.config.preview_width);
                    }
                    self.sync_grid_size();
                    self.refresh_preview();
                }
            }
            Effect::Preview => self.refresh_preview(),
            Effect::Ime => self.update_ime(),
            Effect::Titlebar => self.update_titlebar(),
            Effect::Appearance => self.send_appearance(),
            Effect::OptionAsAlt => {
                #[cfg(target_os = "macos")]
                {
                    use winit::platform::macos::WindowExtMacOS;
                    if let Some(window) = &self.window {
                        window.set_option_as_alt(mac_option_as_alt(self.config.option_as_alt));
                    }
                }
            }
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn font_request(&self) -> FontRequest {
        font_request(&self.config, &self.state, self.zoom)
    }

    fn refresh_font(&mut self) {
        let request = self.font_request();
        if let Some(renderer) = &mut self.renderer
            && renderer.set_font(request)
        {
            self.sync_grid_size();
            self.refresh_preview();
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    fn refresh_preview(&mut self) {
        if !self.preview.open {
            return;
        }
        let Some(renderer) = &self.renderer else {
            return;
        };
        let Some([_, _, width, _]) = renderer.panel_rect() else {
            return;
        };
        let scale = renderer.scale() as f32;
        let defaults = self.state.hl.defaults();
        let params = Params {
            width,
            scale: scale * self.zoom,
            size: match self.config.preview_font_size {
                Some(pt) => (pt * crate::renderer::font::PX_PER_PT * scale * self.zoom).round(),
                None => renderer.text_size_px(),
            },
            family: self
                .config
                .preview_font
                .clone()
                .or_else(|| {
                    if cfg!(windows) {
                        Some("Segoe UI".to_string())
                    } else if cfg!(target_os = "macos") {
                        Some("Helvetica Neue".to_string())
                    } else {
                        None
                    }
                }),
            mono: renderer.mono_family(),
            hinting: self.config.hinting,
            theme: self.preview.theme(defaults.fg, defaults.bg),
            images: Default::default(),
        };
        self.preview.request_layout(params, || renderer.font_db());
    }

    fn over_panel(&self) -> bool {
        self.renderer
            .as_ref()
            .and_then(Renderer::panel_rect)
            .is_some_and(|[x, ..]| self.mouse.0 >= x as f64)
    }

    fn preview_point(&self) -> Option<(f32, f32, Arc<Document>)> {
        let renderer = self.renderer.as_ref()?;
        let [px, py, pw, ph] = renderer.panel_rect()?;
        let (x, y) = (self.mouse.0 as f32 - px, self.mouse.1 as f32 - py);
        if x < 0.0 || y < 0.0 || x >= pw || y >= ph {
            return None;
        }
        let doc = self.preview.doc.clone()?;
        Some((x, y + renderer.preview_scroll(), doc))
    }

    fn click_preview(&mut self) {
        let Some((x, y, doc)) = self.preview_point() else {
            return;
        };
        let Some(url) = doc.link_at(x, y) else {
            let line = doc.line_at(y) + 1;
            self.send(NvimCommand::Lua(
                "_G.nvright_preview.goto_line(...)".into(),
                vec![line.into()],
            ));
            return;
        };
        match crate::preview::link_target(url) {
            LinkTarget::Anchor(anchor) => {
                if let Some(target) = doc.target(&anchor) {
                    let margin = self.renderer.as_ref().map_or(0.0, Renderer::text_size_px);
                    self.preview.manual_scroll = Some((target - margin).max(0.0));
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            LinkTarget::Web(url) => crate::preview::open_url(&url),
            LinkTarget::File(path) => self.send(NvimCommand::Lua(
                "_G.nvright_preview.open_file(...)".into(),
                vec![path.into()],
            )),
            LinkTarget::Unsupported => log::info!("preview: unsupported link: {url}"),
        }
    }

    fn on_preview(&mut self, event: PreviewEvent) {
        if self.preview.apply(event) {
            let fraction = if self.preview.open {
                self.config.preview_width
            } else {
                0.0
            };
            if let Some(renderer) = &mut self.renderer {
                renderer.set_panel(fraction);
            }
            self.sync_grid_size();
        }
        self.refresh_preview();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn on_preview_msg(&mut self, msg: PreviewMsg) {
        match msg {
            PreviewMsg::Laid(generation, doc) => {
                let max_width = self
                    .renderer
                    .as_ref()
                    .and_then(Renderer::panel_rect)
                    .map_or(0, |[_, _, w, _]| w as u32);
                let scale = self
                    .renderer
                    .as_ref()
                    .map_or(1.0, |r| r.scale() as f32 * self.zoom);
                if !self.preview.laid(generation, doc, max_width, scale) {
                    return;
                }
            }
            PreviewMsg::Image(url, result) => {
                self.preview.image_loaded(url, result);
                self.refresh_preview();
            }
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        self.refresh_font();
    }

    fn shortcut(&mut self, key: &KeyEvent) -> bool {
        if key.state != ElementState::Pressed {
            return false;
        }
        let m = self.mods;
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
        let wanted = match self.config.ime {
            crate::config::Ime::Always => true,
            crate::config::Ime::Never => false,
            crate::config::Ime::Insert => self.state.takes_text(),
        };
        if wanted == self.ime_allowed {
            return;
        }
        self.ime_allowed = wanted;
        if let Some(window) = &self.window {
            window.set_ime_allowed(wanted);
            self.ime_area = None;
        }
        if !wanted && self.state.preedit.take().is_some() {
            self.request_redraw();
        }
    }

    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Preedit(text, caret) => {
                let preedit = (!text.is_empty()).then(|| crate::editor::Preedit {
                    caret: caret.map(|(start, _)| start),
                    text,
                });
                if preedit != self.state.preedit {
                    self.state.preedit = preedit;
                    self.request_redraw();
                }
            }
            Ime::Commit(text) => {
                self.state.preedit = None;
                if !text.is_empty() {
                    let keys = input::escape_text(&text);
                    if let Some(latency) = &mut self.latency {
                        latency.input("ime", &keys);
                    }
                    self.hide_pointer();
                    self.key_sent = Some(Instant::now());
                    self.send(NvimCommand::Input(keys));
                }
                self.request_redraw();
            }
            Ime::Enabled => {}
            Ime::Disabled => {
                if self.state.preedit.take().is_some() {
                    self.request_redraw();
                }
            }
        }
    }

    // Puts the input method's candidate window under the cursor.
    fn place_ime(&mut self) {
        if !self.ime_allowed {
            return;
        }
        let (Some(window), Some(renderer)) = (&self.window, &self.renderer) else {
            return;
        };
        let Some(cell) = renderer.cursor_cell() else {
            return;
        };
        if self.ime_area == Some(cell) {
            return;
        }
        self.ime_area = Some(cell);
        let [x, y, w, h] = cell;
        window.set_ime_cursor_area(
            PhysicalPosition::new(x as f64, y as f64),
            PhysicalSize::new(w as f64, h as f64),
        );
    }

    // Bounces the Dock icon (flashes the taskbar button elsewhere) once, if
    // nvright isn't the focused app.
    fn attention(&self) {
        if !self.focused
            && !self.config.hidden
            && let Some(window) = &self.window
        {
            window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    fn on_badge(&mut self, errors: u64, percent: Option<u8>) {
        #[cfg(target_os = "macos")]
        if !self.config.hidden {
            crate::macos::set_badge(&badge_label(errors, percent));
        }
        if errors > self.errors {
            self.attention();
        }
        self.errors = errors;
    }

    // Paints the macOS title bar in Neovim's background, when its text stays
    // readable: a dark background in dark mode, a light one in light mode.
    fn update_titlebar(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let Some(window) = &self.window else { return };
            let bg = self.state.hl.defaults().bg;
            let dark_mode = self.appearance == Some(winit::window::Theme::Dark);
            let wanted = (self.config.titlebar
                && self.config.opacity >= 1.0
                && !self.state.grids.is_empty()
                && is_dark(bg) == dark_mode)
                .then_some(bg);
            if self.titlebar != Some(wanted) {
                self.titlebar = Some(wanted);
                crate::macos::set_titlebar(window, wanted);
            }
        }
    }

    fn send_appearance(&mut self) {
        if let Some(theme) = self.appearance {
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
        self.send(NvimCommand::Lua(DROP.into(), vec![path.into(), dir.into(), split.into()]));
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
            MenuAction::NewWindow => crate::distros::spawn(""),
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
                self.key_sent = Some(Instant::now());
                self.send(NvimCommand::Input(keys.to_string()));
            }
        }
    }

    fn animation_frame_due(&self) -> bool {
        let now = Instant::now();
        let key_pending = self
            .key_sent
            .is_some_and(|sent| now.saturating_duration_since(sent) < MAX_KEY_WAIT);
        let just_presented = self
            .renderer
            .as_ref()
            .and_then(Renderer::last_present)
            .is_some_and(|t| now.saturating_duration_since(t) < self.refresh / 2);
        !key_pending && !just_presented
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
            self.geometry = Some(WindowState {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
                maximized: false,
            });
        }
    }

    fn sync_grid_size(&mut self) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        let size = renderer.grid_size();
        if self.requested_grid != Some(size) {
            self.requested_grid = Some(size);
            let (cols, rows) = size;
            let _ = self.nvim.send(NvimCommand::Resize { cols, rows });
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        log::error!("{err:#}");
        self.error = Some(err);
        event_loop.exit();
    }

    fn on_redraw(&mut self, batch: Vec<RedrawEvent>) {
        self.key_sent = None;
        self.log_batch(&batch);
        let applied = self.state.apply(&batch);
        self.update_ime();
        if batch.iter().any(|e| matches!(e, RedrawEvent::Bell)) {
            self.attention();
        }
        self.update_titlebar();
        if !applied {
            return;
        }
        if log::log_enabled!(log::Level::Debug) {
            self.dump_dirty_rows();
        }
        self.refresh_font();
        self.sync_cell_size();
        self.refresh_preview();
        if let Some(window) = &self.window {
            if let Some(title) = self.state.title.take() {
                window.set_title(if title.is_empty() {
                    "nvright"
                } else {
                    &title
                });
            }
            window.request_redraw();
        }
    }

    fn dump_dirty_rows(&self) {
        let mut ids: Vec<_> = self.state.grids.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let grid = &self.state.grids[&id];
            for (r, row) in grid.rows.iter().enumerate() {
                if row.dirty {
                    log::debug!("g{id} {r:3}│{}│", grid.row_text(r, &self.state.text));
                }
            }
        }
        let c = self.state.cursor;
        log::debug!("cursor: g{} r{} c{}", c.grid, c.row, c.col);
    }

    fn sync_cell_size(&mut self) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        let cell = renderer.cell_size();
        if self.cell_sent == Some(cell) {
            return;
        }
        self.cell_sent = Some(cell);
        self.send(NvimCommand::Lua(
            "vim.g.nvright_cell = { ... }".into(),
            vec![cell.0.into(), cell.1.into()],
        ));
    }

    fn on_ui_img(&mut self, event: crate::ui_img::Event) {
        use crate::ui_img::{Event, UiImage, image_key};
        let mut gone = Vec::new();
        match event {
            Event::Set { id, opts, data: Some(data) } => {
                let key = image_key(id);
                let natural = crate::ui_img::natural_size(&data);
                if natural.is_none() {
                    log::warn!("vim.ui.img: image {id} has no readable size");
                }
                self.kitty.load_bytes(key, data);
                self.state.ui_images.insert(id, UiImage { key, opts, natural });
            }
            Event::Set { id, opts, data: None } => {
                if let Some(img) = self.state.ui_images.get_mut(&id) {
                    img.opts = opts;
                }
            }
            Event::Del(Some(id)) => gone.extend(self.state.ui_images.remove(&id)),
            Event::Del(None) => gone.extend(std::mem::take(&mut self.state.ui_images).into_values()),
        }
        for img in &gone {
            self.kitty.forget(img.key);
        }
        if let Some(renderer) = &mut self.renderer
            && !gone.is_empty()
        {
            let keys: Vec<u32> = gone.iter().map(|img| img.key).collect();
            renderer.forget_images(Some(&keys));
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn on_kitty(&mut self, data: &[u8]) {
        let outcome = self.kitty.feed(data, &mut self.state.images);
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        if !outcome.forget.is_empty() {
            renderer.forget_images(Some(&outcome.forget));
        }
        if outcome.placements_changed {
            renderer.images_moved();
        }
        if let Some(window) = &self.window
            && (outcome.placements_changed || !outcome.forget.is_empty())
        {
            window.request_redraw();
        }
    }

    fn send(&self, cmd: NvimCommand) {
        let _ = self.nvim.send(cmd);
    }

    fn mouse_cell(&self) -> Option<(u64, u64)> {
        let renderer = self.renderer.as_ref()?;
        let (cell_w, cell_h) = renderer.cell_size();
        let (cols, rows) = self.requested_grid?;
        let col = (self.mouse.0 / cell_w as f64).max(0.0) as u64;
        let row = (self.mouse.1 / cell_h as f64).max(0.0) as u64;
        Some((
            row.min(rows.saturating_sub(1)),
            col.min(cols.saturating_sub(1)),
        ))
    }

    fn send_mouse(&mut self, button: &'static str, action: &'static str) {
        let Some((row, col)) = self.mouse_cell() else {
            return;
        };
        let (row, col) = (row as i64, col as i64);
        let (grid, row, col) = if !self.config.multigrid {
            (0, row, col)
        } else if let (Some(_), "drag" | "release", Some((grid, top, left))) =
            (self.dragging, action, self.drag_grid)
        {
            (grid, row - top, col - left)
        } else {
            let Some((grid, r, c)) = self.state.grid_at(row, col) else {
                return;
            };
            if action == "press" {
                self.drag_grid = Some((grid, row - r, col - c));
            }
            (grid, r, c)
        };
        self.send(NvimCommand::Mouse {
            button,
            action,
            modifier: self.mods.mouse(),
            grid,
            row: row.max(0) as u64,
            col: col.max(0) as u64,
        });
    }

    fn window_rect(&self, id: u64) -> Option<(f64, f64, f64)> {
        let (cw, ch) = self.renderer.as_ref()?.cell_size();
        let p = self.state.placements.get(&id)?;
        let g = self.state.grids.get(&id)?;
        Some((
            (p.col as f64 + g.width() as f64) * cw as f64,
            p.row as f64 * ch as f64,
            g.height() as f64 * ch as f64,
        ))
    }

    fn bar_at(&self) -> Option<u64> {
        let zone = (self.renderer.as_ref()?.bar_width() * 2.0).max(10.0) as f64;
        let (row, col) = self.mouse_cell()?;
        let (id, _, _) = self.state.grid_at(row as i64, col as i64)?;
        // log::debug!("bar_at: {:?} cell {row},{col} grid {id}", self.mouse);
        let p = self.state.placements.get(&id)?;
        if p.layer != Layer::Window || id == MAIN_GRID {
            return None;
        }
        if !crate::scrollbar::scrollable(self.state.viewports.get(&id)?) {
            return None;
        }
        let (x1, _, _) = self.window_rect(id)?;
        (self.mouse.0 >= x1 - zone && self.mouse.0 < x1).then_some(id)
    }

    fn set_bar_hover(&mut self, hover: Option<u64>) {
        if hover == self.bar_hover {
            return;
        }
        self.bar_hover = hover;
        if let Some(renderer) = &mut self.renderer {
            renderer.set_bar_hover(hover.map(|g| (g, self.bar_drag.is_some())));
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn drag_bar(&mut self, id: u64) {
        let (Some((_, y, h)), Some(view)) = (self.window_rect(id), self.state.viewports.get(&id))
        else {
            return;
        };
        let frac = ((self.mouse.1 - y) / h.max(1.0)) as f32;
        let top = crate::scrollbar::top_at(view, frac);
        if self.bar_sent == Some(top) {
            return;
        }
        self.bar_sent = Some(top);
        log::debug!("scrollbar: win {} to line {top} ({frac:.2})", view.win);
        self.send(NvimCommand::Lua(
            crate::scrollbar::SCROLL_TO.into(),
            vec![view.win.into(), top.into()],
        ));
    }

    fn link_under_mouse(&self) -> Option<(u64, Link)> {
        let (row, col) = self.mouse_cell()?;
        let (grid, r, c) = self.state.grid_at(row as i64, col as i64)?;
        let cells = self.state.grids.get(&grid)?.row_cells(r as usize, &self.state.text);
        Some((grid, crate::links::at(&cells, c as usize)?))
    }

    fn follow(&self, grid: u64, link: Link) {
        match link {
            Link::Url(url) if self.config.hidden => log::info!("hidden, not opening {url}"),
            Link::Url(url) => crate::links::open_url(&url),
            Link::File { path, line, col } => {
                let win = self.state.viewports.get(&grid).map_or(0, |v| v.win);
                let num = |n: Option<u32>| n.map_or(rmpv::Value::Nil, rmpv::Value::from);
                self.send(NvimCommand::Lua(
                    crate::links::OPEN.into(),
                    vec![win.into(), path.into(), num(line), num(col)],
                ));
            }
        }
    }

    fn on_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let name = match button {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
            MouseButton::Back => "x1",
            MouseButton::Forward => "x2",
            MouseButton::Other(_) => return,
        };
        self.show_pointer();
        if button == MouseButton::Left {
            match state {
                ElementState::Pressed if self.dragging.is_none() => {
                    if let Some(id) = self.bar_at() {
                        self.bar_drag = Some(id);
                        self.bar_sent = None;
                        self.bar_hover = None;
                        self.set_bar_hover(Some(id));
                        self.drag_bar(id);
                        return;
                    }
                    if self.mods.primary()
                        && !self.over_panel()
                        && let Some((grid, link)) = self.link_under_mouse()
                    {
                        self.link_click = true;
                        self.follow(grid, link);
                        return;
                    }
                }
                ElementState::Released if self.link_click => {
                    self.link_click = false;
                    return;
                }
                ElementState::Released if self.bar_drag.is_some() => {
                    self.bar_drag = None;
                    self.bar_hover = None;
                    let hover = self.bar_at();
                    self.set_bar_hover(hover);
                    return;
                }
                _ => {}
            }
        }
        match state {
            ElementState::Pressed if self.over_panel() => {
                if button == MouseButton::Left {
                    self.click_preview();
                }
            }
            ElementState::Released if self.dragging != Some(name) && self.over_panel() => {}
            ElementState::Pressed => {
                if let Some(latency) = &mut self.latency {
                    latency.input("mouse", name);
                }
                self.dragging = Some(name);
                self.last_mouse_cell = self.mouse_cell();
                self.send_mouse(name, "press");
            }
            ElementState::Released => {
                if self.dragging == Some(name) {
                    self.dragging = None;
                }
                self.send_mouse(name, "release");
            }
        }
    }

    fn on_mouse_move(&mut self) {
        self.show_pointer();
        if let Some(id) = self.bar_drag {
            self.drag_bar(id);
            return;
        }
        if self.dragging.is_none() {
            let hover = self.bar_at();
            self.set_bar_hover(hover);
        }
        self.update_pointer();
        if self.dragging.is_none() && self.over_panel() {
            return;
        }
        let cell = self.mouse_cell();
        if cell.is_none() || cell == self.last_mouse_cell {
            return;
        }
        self.last_mouse_cell = cell;
        match self.dragging {
            Some(button) => {
                if let Some(latency) = &mut self.latency {
                    latency.input("mouse", "drag");
                }
                self.send_mouse(button, "drag");
            }
            None => self.send_mouse("move", ""),
        }
    }

    fn update_pointer(&mut self) {
        let on_link = self.dragging.is_none()
            && if self.over_panel() {
                self.preview_point()
                    .is_some_and(|(x, y, doc)| doc.link_at(x, y).is_some())
            } else {
                self.mods.primary() && self.link_under_mouse().is_some()
            };
        if on_link != self.pointer_on_link
            && let Some(window) = &self.window
        {
            window.set_cursor(if on_link {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            });
            self.pointer_on_link = on_link;
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        if self.mods.primary() && !self.mods.alt {
            self.zoom_accum += match delta {
                MouseScrollDelta::LineDelta(_, y) => y as f64,
                MouseScrollDelta::PixelDelta(p) => p.y / 100.0,
            };
            let steps = self.zoom_accum.trunc();
            self.zoom_accum -= steps;
            if steps != 0.0 {
                self.set_zoom(self.zoom * ZOOM_STEP.powi(steps as i32));
            }
            return;
        }
        let Some(renderer) = &self.renderer else {
            return;
        };
        if let Some([_, _, _, panel_h]) = renderer.panel_rect().filter(|_| self.over_panel()) {
            let step = renderer.text_size_px() * 1.5;
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => -y * 3.0 * step,
                MouseScrollDelta::PixelDelta(p) => -p.y as f32,
            };
            let current = renderer.preview_scroll();
            self.preview.scroll_by(current, dy, panel_h);
            if let Some(window) = &self.window {
                window.request_redraw();
            }
            return;
        }
        let (cell_w, cell_h) = renderer.cell_size();
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (
                x as f64 * self.wheel_lines.0,
                y as f64 * self.wheel_lines.1,
            ),
            MouseScrollDelta::PixelDelta(p) => (p.x / cell_w as f64, p.y / cell_h as f64),
        };
        self.scroll_accum.0 += dx;
        self.scroll_accum.1 += dy;
        let cols = self.scroll_accum.0.trunc();
        let lines = self.scroll_accum.1.trunc();
        self.scroll_accum.0 -= cols;
        self.scroll_accum.1 -= lines;
        if (lines != 0.0 || cols != 0.0)
            && let Some(latency) = &mut self.latency
        {
            latency.input("wheel", if lines < 0.0 { "down" } else { "up" });
        }
        for _ in 0..lines.abs() as u32 {
            self.send_mouse("wheel", if lines > 0.0 { "up" } else { "down" });
        }
        for _ in 0..cols.abs() as u32 {
            self.send_mouse("wheel", if cols > 0.0 { "left" } else { "right" });
        }
    }

    fn hide_pointer(&mut self) {
        if self.pointer_visible
            && let Some(window) = &self.window
        {
            window.set_cursor_visible(false);
            self.pointer_visible = false;
        }
    }

    fn show_pointer(&mut self) {
        if !self.pointer_visible
            && let Some(window) = &self.window
        {
            window.set_cursor_visible(true);
            self.pointer_visible = true;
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
                self.mods = Mods::new(m, self.config.option_as_alt);
                self.update_pointer();
                return;
            }
            WindowEvent::KeyboardInput {
                event: key,
                is_synthetic,
                ..
            } => {
                let keys = (key.state == ElementState::Pressed)
                    .then(|| input::translate(&key.logical_key, key.text.as_deref(), self.mods))
                    .flatten();
                log::debug!(
                    target: "nvright::keys",
                    "{:?}{} {:?} physical={:?} text={:?} mod={:?} → {:?}",
                    key.state,
                    if key.repeat { " (repeat)" } else { "" },
                    key.logical_key,
                    key.physical_key,
                    key.text,
                    self.mods,
                    keys,
                );
                if *is_synthetic {
                    log::debug!(target: "nvright::keys", "  (synthetic event, ignored)");
                    return;
                }
                // Keys the input method is composing with are its own.
                if self.state.preedit.is_some() {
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
                    self.key_sent = Some(Instant::now());
                    self.send(NvimCommand::Input(keys));
                }
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x, position.y);
                self.on_mouse_move();
                return;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_button(*state, *button);
                return;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_wheel(*delta);
                return;
            }
            WindowEvent::Focused(gained) => {
                self.focused = *gained;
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
                if self.appearance != Some(*theme) {
                    self.appearance = Some(*theme);
                    self.send_appearance();
                    self.update_titlebar();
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
                let split = ctrl_down(self.mods.primary());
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
                self.sync_grid_size();
                self.refresh_preview();
                self.track_geometry();
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::Moved(_) => {
                if let Some(window) = &self.window {
                    self.refresh = refresh_interval(window);
                    if let Some(vsync) = &self.vsync {
                        vsync.set_interval(self.refresh);
                    }
                }
                self.track_geometry();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                renderer.set_scale(scale_factor);
                self.sync_grid_size();
                self.refresh_preview();
            }
            WindowEvent::RedrawRequested => {
                let result = renderer.render(&mut self.state, &self.preview);
                self.animating = renderer.animating();
                for key in renderer.take_missing_images() {
                    self.kitty.fit(key);
                }
                self.preview.uploaded(renderer.take_uploaded());
                let wanted = renderer.take_wanted();
                if !wanted.is_empty() {
                    self.preview.reload(wanted);
                }
                let busy = self.animating || self.hidden_since.is_some();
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
        if self.config.hidden {
            return;
        }
        #[cfg(windows)]
        let geometry = crate::window_state::normal_placement(window);
        #[cfg(not(windows))]
        let geometry = self.geometry.map(|g| WindowState {
            maximized: window.is_maximized(),
            ..g
        });
        if let Some(geometry) = geometry {
            geometry.save();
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
                for img in self.state.ui_images.values() {
                    self.kitty.forget(img.key);
                }
                self.state = EditorState::default();
                self.preview.reset();
                self.cell_sent = None;
                if let Some(renderer) = &mut self.renderer {
                    renderer.forget_images(None);
                    renderer.reset_animations();
                    renderer.set_panel(0.0);
                }
                self.requested_grid = None;
                self.sync_grid_size();
            }
            UserEvent::Preview(event) => self.on_preview(event),
            UserEvent::KittyData(data) => self.on_kitty(&data),
            UserEvent::KittyDistro(distro) => self.kitty.set_distro(distro),
            UserEvent::UiImg(event) => self.on_ui_img(event),
            UserEvent::MultiCursors(cells) => {
                self.state.mcursors = cells;
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::KittyFitted(key, image) => {
                if let (Some(renderer), Some(window)) = (&mut self.renderer, &self.window) {
                    renderer.add_image(key, image);
                    window.request_redraw();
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
            UserEvent::Marks(event) => {
                match event {
                    crate::scrollbar::MarksEvent::Colors(colors) => self.state.mark_colors = colors,
                    crate::scrollbar::MarksEvent::Window(win, marks) => {
                        let open: Vec<u64> = self.state.viewports.values().map(|v| v.win).collect();
                        self.state.marks.retain(|w, _| open.contains(w));
                        self.state.marks.insert(win, marks);
                    }
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            UserEvent::Recent(event) if !self.config.hidden => {
                #[cfg(target_os = "macos")]
                {
                    let (crate::jumplist::RecentEvent::File(e) | crate::jumplist::RecentEvent::Dir(e)) =
                        &event;
                    crate::macos::note_recent(&e.path);
                }
                let recent = self.recent.get_or_insert_with(crate::jumplist::Recent::load);
                if recent.add(event) {
                    recent.save();
                    let proxy = self.jump_proxy.clone();
                    recent.publish(move |removed| {
                        if !removed.is_empty() {
                            let _ = proxy.send_event(UserEvent::JumpListRemoved(removed));
                        }
                    });
                }
            }
            UserEvent::Recent(_) => {}
            UserEvent::Spawn(distro) if !self.config.hidden => crate::distros::spawn(&distro),
            UserEvent::Spawn(distro) => log::info!("hidden, not opening a window in {distro}"),
            UserEvent::JumpListRemoved(removed) => {
                if let Some(recent) = &mut self.recent
                    && recent.forget(&removed)
                {
                    recent.save();
                }
            }
            UserEvent::WheelLines(ver, hor) => {
                log::debug!("mousescroll: ver {ver}, hor {hor}");
                self.wheel_lines = (hor, ver);
            }
            UserEvent::PreviewMsg(msg) => self.on_preview_msg(msg),
            UserEvent::Open(requests) => self.on_open(requests),
            UserEvent::Menu(action) => self.on_menu(action),
            UserEvent::Quit => self.quit(event_loop),
            UserEvent::Badge(errors, percent) => self.on_badge(errors, percent),
            UserEvent::Attention => self.attention(),
            UserEvent::VSync => {
                if self.animating
                    && self.animation_frame_due()
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }
        }
    }
}

const MAX_KEY_WAIT: Duration = Duration::from_millis(50);

#[cfg(windows)]
fn ctrl_down(_tracked: bool) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 }
}

#[cfg(not(windows))]
fn ctrl_down(tracked: bool) -> bool {
    tracked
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

#[cfg(windows)]
fn with_icon(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
    use winit::window::Icon;

    match (Icon::from_resource(1, None), Icon::from_resource(1, None)) {
        (Ok(window_icon), Ok(taskbar_icon)) => attrs
            .with_window_icon(Some(window_icon))
            .with_taskbar_icon(Some(taskbar_icon)),
        (Err(err), _) | (_, Err(err)) => {
            log::warn!("icon not loaded: {err}");
            attrs
        }
    }
}

#[cfg(not(windows))]
fn with_icon(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    attrs
}

#[cfg(target_os = "macos")]
fn mac_option_as_alt(keys: crate::input::OptionAsAlt) -> winit::platform::macos::OptionAsAlt {
    use crate::input::OptionAsAlt as Keys;
    use winit::platform::macos::OptionAsAlt;
    match keys {
        Keys::None => OptionAsAlt::None,
        Keys::Left => OptionAsAlt::OnlyLeft,
        Keys::Right => OptionAsAlt::OnlyRight,
        Keys::Both => OptionAsAlt::Both,
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn badge_label(errors: u64, percent: Option<u8>) -> String {
    match (percent, errors) {
        (Some(p), _) => format!("{p}%"),
        (None, 0) => String::new(),
        (None, n) => n.to_string(),
    }
}

// Relative luminance below the middle grey.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_dark(rgb: u32) -> bool {
    let c = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.0;
    0.2126 * c(16) + 0.7152 * c(8) + 0.0722 * c(0) < 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_shows_progress_then_errors() {
        assert_eq!(badge_label(3, Some(40)), "40%");
        assert_eq!(badge_label(3, None), "3");
        assert_eq!(badge_label(0, None), "");
    }

    #[test]
    fn dark_backgrounds() {
        assert!(is_dark(0x1e1e2e));
        assert!(!is_dark(0xeff1f5));
        assert!(is_dark(0x707070));
        assert!(!is_dark(0x909090));
    }
}
