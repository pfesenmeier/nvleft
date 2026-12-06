mod animation;
mod atlas;
mod boxdraw;
mod cells;
pub mod font;
mod gpu;
mod image_pipeline;
mod pipeline;
pub mod raster;

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use cosmic_text::FontSystem;
use winit::window::Window;

use crate::config::Config;
use crate::editor::{CellText, EditorState, GridChange, Layer, MAIN_GRID, Overlays, Row};
use crate::geometry::{CellSize, Rect};
use crate::images::{Fitted, ImageStore};
use crate::latency::FrameTimings;
use crate::nvim::redraw::CursorShape;
use crate::nvim::redraw::{GridId, Mode};
use crate::preview::pane::Paint;
use animation::{CursorAnimation, Region, Scrolling};
use atlas::{Atlas, AtlasFull};
use cells::{RowBuilder, RowContext, RowInstances};
use font::{FontRequest, Fonts};
use gpu::{Frame, Gpu};
use image_pipeline::{ImagePipeline, ImageQuad, ImageTexture};
use pipeline::{
    CellPipeline, CursorPipeline, Instance, KIND_ROUNDED, KIND_SHADOW, KIND_SOLID, Segment,
    pack_rgb, pack_rgba,
};

type Placed = (GridId, i64, i64);

// Everything a frame shows, apart from what the renderer keeps itself.
pub struct Scene<'a> {
    pub editor: &'a EditorState,
    pub overlays: &'a Overlays,
    // What changed in the grids since the last frame, to animate.
    pub changes: Vec<GridChange>,
    pub images: &'a ImageStore,
    pub pane: Option<Paint<'a>>,
    // The scrollbar to highlight, by grid, and whether it is being dragged.
    pub bar_highlight: Option<(GridId, bool)>,
}

// Gives every row that has no cache entry an empty one, so a frame whose
// glyphs did not all fit in the atlas draws what it has instead of panicking.
// The entry is never marked as built, so the next frame builds it again.
fn cover_missing_rows(rows: &mut HashMap<u64, CachedRow>, ids: impl Iterator<Item = u64>) {
    for id in ids {
        rows.entry(id).or_default();
    }
}

#[derive(Default)]
struct CachedRow {
    // The frame that last drew the row.
    used: u64,
    // The row's revision when it was built.
    rev: u64,
    instances: Arc<RowInstances>,
}
use raster::Rasterizer;

pub struct Renderer {
    gpu: Gpu,
    fonts: Fonts,
    font_request: FontRequest,
    scale: f64,
    raster: Rasterizer,
    atlas: Atlas,
    pipeline: CellPipeline,
    builder: RowBuilder,
    // Drawn rows by row id.
    rows: HashMap<u64, CachedRow>,
    // The image store's revision the cached rows were built at.
    images_seen: u64,
    frame: u64,
    drawn: Drawn,
    style: Style,
    motion: Motion,
    background: u32,
    opacity: f32,
    snapshot: Option<std::path::PathBuf>,
    bars: HashMap<GridId, crate::scrollbar::Bar>,
    record: Option<crate::snapshot::Recorder>,
    cursor_pipeline: CursorPipeline,
    ui_images: Vec<Instance>,
    // Whether the last frame left an animation running.
    animating: bool,
    last_present: Option<Instant>,
    atlas_epoch: u64,
    preview: PreviewPaint,
    images: ImagePipeline,
    wallpaper: Option<Wallpaper>,
}

// How the renderer draws, from the options. Rebuilt whole when one changes.
#[derive(Debug, Clone, Copy)]
struct Style {
    cursor: Duration,
    cursor_trail: f32,
    scroll: Duration,
    text_fade: Duration,
    float_animation: Duration,
    text_slide: Duration,
    floating_shadow: bool,
    backdrop: f32,
    wallpaper_opacity: f32,
}

impl From<&Config> for Style {
    fn from(config: &Config) -> Self {
        let ms = Duration::from_millis;
        Self {
            cursor: ms(config.cursor_animation_ms),
            cursor_trail: config.cursor_trail,
            scroll: ms(config.scroll_animation_ms),
            text_fade: ms(config.text_fade_ms),
            float_animation: ms(config.float_animation_ms),
            text_slide: ms(config.text_slide_ms),
            floating_shadow: config.floating_shadow,
            backdrop: config.backdrop,
            wallpaper_opacity: config.background_image_opacity,
        }
    }
}

// What is moving on the screen, and since when. It carries over from frame
// to frame.
struct Motion {
    cursor: CursorAnimation,
    // Whether the cursor was last drawn in terminal mode, where it snaps.
    cursor_in_terminal: bool,
    scrolling: HashMap<GridId, Scrolling>,
    fades: Vec<TextFade>,
    slides: Vec<TextSlide>,
    // When each float started opening.
    float_since: HashMap<GridId, Instant>,
    // When the floats opening together started.
    float_group: Option<Instant>,
    floats_moving: bool,
    backdrop_since: Option<Instant>,
}

impl Motion {
    fn new() -> Self {
        Self {
            cursor: CursorAnimation::new(),
            cursor_in_terminal: false,
            scrolling: HashMap::new(),
            fades: Vec::new(),
            slides: Vec::new(),
            float_since: HashMap::new(),
            float_group: None,
            floats_moving: false,
            backdrop_since: None,
        }
    }

    // Stops the scrolls and the text animations, which would animate from
    // content that is no longer there.
    fn stop(&mut self) {
        self.scrolling.clear();
        self.fades.clear();
        self.slides.clear();
    }
}

// What a frame draws, built again each frame. Some of it is also read after
// the frame (the cursor's cell, for the input method).
#[derive(Default)]
struct Drawn {
    instances: Vec<Instance>,
    segments: Vec<Segment>,
    cursor_quad: Option<([[f32; 2]; 4], u32)>,
    cursor_text: std::ops::Range<u32>,
    mcursors: Vec<Instance>,
    ui_range: std::ops::Range<u32>,
    // Input method text over the cursor.
    preedit_range: std::ops::Range<u32>,
    // The cursor's cell: x, y, width, height.
    cursor_cell: Option<Rect>,
}

impl Drawn {
    fn clear(&mut self) {
        self.instances.clear();
        self.segments.clear();
        self.cursor_quad = None;
        self.cursor_text = 0..0;
        self.mcursors.clear();
        self.ui_range = 0..0;
        self.preedit_range = 0..0;
        self.cursor_cell = None;
    }
}

struct Wallpaper {
    texture: ImageTexture,
    size: (u32, u32),
    since: Instant,
    quad: Option<u32>,
}

const WALLPAPER_FADE: Duration = Duration::from_millis(250);

impl Wallpaper {
    fn fading(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < WALLPAPER_FADE
    }
}

#[derive(Default)]
struct PreviewPaint {
    key: Option<(usize, i64, [u32; 4], u64)>,
    rects: Vec<Instance>,
    glyphs: Vec<Instance>,
    quads: Vec<(String, ImageQuad)>,
    // Uploaded preview pictures, by the address of the store's fit, and when
    // they were last drawn.
    textures: HashMap<usize, PreviewTexture>,
    rect_range: std::ops::Range<u32>,
    glyph_range: std::ops::Range<u32>,
    panel: Option<[u32; 4]>,
}

struct PreviewTexture {
    image: Weak<Fitted>,
    texture: ImageTexture,
    used: Instant,
}

#[derive(Debug, Clone, Copy)]
struct TextSlide {
    row_id: u64,
    start: usize,
    end: usize,
    from: f32,
    since: Instant,
}

#[derive(Debug, Clone, Copy)]
struct TextFade {
    row_id: u64,
    start: usize,
    end: usize,
    since: Instant,
}

impl Renderer {
    pub fn new(
        window: Arc<Window>,
        config: &Config,
        font_system: JoinHandle<FontSystem>,
        font_request: FontRequest,
    ) -> Result<Self> {
        let scale = window.scale_factor();
        let transparent = config.opacity < 1.0;
        let gpu = Gpu::new(window, config.present_mode, transparent, config.hidden)?;
        let font_system = font_system
            .join()
            .map_err(|_| anyhow::anyhow!("loading the fonts failed"))?;
        let fonts = Fonts::new(font_system, &font_request, scale);
        let antialias = if transparent {
            raster::Antialias::Grayscale
        } else {
            config.antialias
        };
        let raster = Rasterizer::new(antialias, gpu.dual_source, config.font_smoothing);
        let atlas = Atlas::new(&gpu.device);
        let pipeline = CellPipeline::new(
            &gpu.device,
            gpu.surface_config.format,
            &atlas.view,
            gpu.dual_source,
            raster.params(),
        );
        let cursor_pipeline = CursorPipeline::new(&gpu.device, gpu.surface_config.format);
        let images = ImagePipeline::new(&gpu.device, gpu.surface_config.format);
        let [r, g, b] = config.background;
        Ok(Self {
            gpu,
            fonts,
            font_request,
            scale,
            raster,
            atlas,
            pipeline,
            builder: RowBuilder::default(),
            rows: HashMap::new(),
            images_seen: 0,
            frame: 0,
            drawn: Drawn::default(),
            style: Style::from(config),
            motion: Motion::new(),
            background: (r as u32) << 16 | (g as u32) << 8 | b as u32,
            opacity: config.opacity,
            snapshot: None,
            bars: HashMap::new(),
            record: crate::snapshot::Recorder::from_env(),
            cursor_pipeline,
            ui_images: Vec::new(),
            animating: false,
            last_present: None,
            atlas_epoch: 0,
            preview: PreviewPaint::default(),
            images,
            wallpaper: None,
        })
    }

    fn shadow_blur(&self) -> f32 {
        (self.fonts.metrics.height * 0.8).round()
    }

    pub fn last_present(&self) -> Option<Instant> {
        self.last_present
    }

    pub fn animating(&self) -> bool {
        self.animating
    }

    pub fn cell_size(&self) -> CellSize {
        CellSize {
            width: self.fonts.metrics.width,
            height: self.fonts.metrics.height,
        }
    }

    pub fn surface_size(&self) -> (u32, u32) {
        (
            self.gpu.surface_config.width,
            self.gpu.surface_config.height,
        )
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn text_size_px(&self) -> f32 {
        self.fonts.size_px()
    }

    pub fn mono_family(&self) -> Option<String> {
        self.fonts.family_name().map(str::to_string)
    }

    pub fn font_db(&self) -> (String, cosmic_text::fontdb::Database) {
        (
            self.fonts.system.locale().to_string(),
            self.fonts.system.db().clone(),
        )
    }

    pub fn set_font(&mut self, request: FontRequest) -> bool {
        if request == self.font_request {
            return false;
        }
        self.font_request = request;
        self.reload_font();
        true
    }

    pub fn set_scale(&mut self, scale: f64) {
        if scale != self.scale {
            self.scale = scale;
            self.reload_font();
        }
    }

    fn reload_font(&mut self) {
        self.fonts.set(&self.font_request, self.scale);
        self.clear_atlas();
        self.motion.scrolling.clear();
    }

    fn clear_atlas(&mut self) {
        self.atlas.clear();
        self.rows.clear();
        self.atlas_epoch += 1;
        self.preview.key = None;
    }

    pub fn reset_animations(&mut self) {
        self.motion.stop();
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.gpu.resize(width, height);
        self.motion.scrolling.clear();
    }

    fn process_changes(&mut self, changes: Vec<GridChange>, now: Instant) {
        for change in changes {
            match change {
                GridChange::Scroll {
                    grid,
                    top,
                    bot,
                    left,
                    right,
                    rows,
                    animate,
                } => {
                    let region = Region {
                        top,
                        bot,
                        left,
                        right,
                    };
                    let duration = if animate {
                        self.style.scroll
                    } else {
                        Duration::ZERO
                    };
                    self.motion
                        .scrolling
                        .entry(grid)
                        .or_default()
                        .scroll(region, rows, duration, now);
                }
                GridChange::Reset { grid } => {
                    self.motion.scrolling.remove(&grid);
                }
                GridChange::Slide {
                    row_id,
                    start,
                    end,
                    shift,
                } => {
                    if self.style.text_slide.is_zero() {
                        continue;
                    }
                    let mut from = shift as f32;
                    let duration = self.style.text_slide;
                    if let Some(i) = self.motion.slides.iter().position(|s| s.row_id == row_id) {
                        let old = self.motion.slides.swap_remove(i);
                        from += slide_offset(
                            old.from,
                            now.saturating_duration_since(old.since),
                            duration,
                        );
                    }
                    self.motion.slides.push(TextSlide {
                        row_id,
                        start,
                        end,
                        from,
                        since: now,
                    });
                }
                GridChange::Typed { row_id, start, end } => {
                    if !self.style.text_fade.is_zero() {
                        self.motion.fades.push(TextFade {
                            row_id,
                            start,
                            end,
                            since: now,
                        });
                    }
                }
            }
        }
    }

    pub fn render(&mut self, scene: Scene) -> Result<Option<FrameTimings>> {
        let Scene {
            editor: state,
            overlays,
            changes,
            images,
            pane,
            bar_highlight,
        } = scene;
        let start = Instant::now();
        // Without a frame the changes are dropped: there is nothing on the
        // screen to animate them from.
        let Frame::Ready(frame) = self.gpu.acquire()? else {
            self.motion.stop();
            self.animating = false;
            return Ok(None);
        };
        let acquired = Instant::now();
        self.frame += 1;
        log::trace!("frame {} (animation: {})", self.frame, self.animating);
        self.drawn.clear();
        if images.revision() != self.images_seen {
            self.images_seen = images.revision();
            self.rows.clear();
            self.atlas.drop_dead_images();
        }
        self.process_changes(changes, acquired);
        if !state.grids.is_empty() {
            self.background = state.hl.defaults().bg;
        }

        let order = state.draw_order();
        if self.prepare_preview(pane.as_ref()).is_err()
            || self.update_rows(&order, state, images).is_err()
            || self.prepare_ui_images(images).is_err()
        {
            log::info!("atlas full, rebuilding");
            self.clear_atlas();
            // Each step runs even if one before it failed, so as much as fits
            // is drawn.
            let preview = self.prepare_preview(pane.as_ref());
            let rows = self.update_rows(&order, state, images);
            let ui = self.prepare_ui_images(images);
            if preview.is_err() || rows.is_err() || ui.is_err() {
                log::error!("the visible glyphs do not fit in the atlas");
                cover_missing_rows(
                    &mut self.rows,
                    order
                        .iter()
                        .flat_map(|(id, _, _)| state.grids[id].rows.iter().map(|row| row.id)),
                );
            }
        }
        self.motion
            .scrolling
            .retain(|id, _| state.grids.contains_key(id));
        self.bars.retain(|id, _| state.grids.contains_key(id));
        let mut scrolling = false;
        for s in self.motion.scrolling.values_mut() {
            scrolling |= s.prune(acquired);
        }
        let fade = self.style.text_fade;
        self.motion
            .fades
            .retain(|f| acquired.saturating_duration_since(f.since) < fade);
        let slide = self.style.text_slide;
        self.motion
            .slides
            .retain(|s| acquired.saturating_duration_since(s.since) < slide);
        let cursor_moving = self.assemble(&order, state, overlays, bar_highlight, acquired);
        let ui_start = self.drawn.instances.len() as u32;
        self.drawn.instances.extend_from_slice(&self.ui_images);
        self.drawn.instances.extend_from_slice(&self.drawn.mcursors);
        self.drawn.ui_range = ui_start..self.drawn.instances.len() as u32;
        self.assemble_preview(pane.as_ref().map(|p| p.rect));
        if self.assemble_preedit(state, overlays, images) {
            self.drawn.cursor_quad = None;
            self.drawn.cursor_text = 0..0;
        }
        self.animating = scrolling
            || cursor_moving
            || !self.motion.fades.is_empty()
            || !self.motion.slides.is_empty()
            || self.motion.floats_moving
            || self.bars.values().any(|b| b.fading(acquired))
            || self.wallpaper.as_ref().is_some_and(|w| w.fading(acquired));
        let rows = &self.rows;
        for &(id, _, _) in &order {
            self.motion.scrolling.entry(id).or_default().set_snapshot(
                state.grids[&id]
                    .rows
                    .iter()
                    .map(|row| rows[&row.id].instances.clone()),
            );
        }
        let frame_id = self.frame;
        self.rows.retain(|_, row| row.used == frame_id);

        let screen = [
            self.gpu.surface_config.width as f32,
            self.gpu.surface_config.height as f32,
        ];
        self.pipeline.upload(
            &self.gpu.device,
            &self.gpu.queue,
            &self.drawn.instances,
            screen,
            self.shadow_blur(),
        );
        if let Some((corners, rgb)) = self.drawn.cursor_quad {
            self.cursor_pipeline
                .upload(&self.gpu.queue, corners, rgb, screen);
        }
        let image_textures = self.upload_preview_images(images, screen, acquired);

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(to_wgpu_color(self.background, self.opacity)),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let size = [
                self.gpu.surface_config.width,
                self.gpu.surface_config.height,
            ];
            match self
                .wallpaper
                .as_ref()
                .and_then(|w| Some((&w.texture, w.quad?)))
            {
                Some((texture, quad)) => {
                    self.images
                        .draw_one(&mut pass, texture, quad, [0, 0, size[0], size[1]], size);
                    for run in self.drawn.segments.split_inclusive(|s| s.replace) {
                        self.pipeline.draw(&mut pass, run, size);
                        if let Some(base) = run.last().filter(|s| s.replace)
                            && let Some(scissor) = base.scissor
                        {
                            self.images
                                .draw_one(&mut pass, texture, quad, scissor, size);
                        }
                    }
                }
                None => self.pipeline.draw(&mut pass, &self.drawn.segments, size),
            }
            let ui = Segment {
                range: self.drawn.ui_range.clone(),
                scissor: None,
                replace: false,
            };
            self.pipeline.draw(&mut pass, &[ui], size);
            if self.drawn.cursor_quad.is_some() {
                self.cursor_pipeline.draw(&mut pass, size);
                let text = Segment {
                    range: self.drawn.cursor_text.clone(),
                    scissor: None,
                    replace: false,
                };
                self.pipeline.draw(&mut pass, &[text], size);
            }
            let preedit = Segment {
                range: self.drawn.preedit_range.clone(),
                scissor: None,
                replace: false,
            };
            self.pipeline.draw(&mut pass, &[preedit], size);
            if let Some(panel) = self.preview.panel {
                let rects = Segment {
                    range: self.preview.rect_range.clone(),
                    scissor: Some(panel),
                    replace: false,
                };
                self.pipeline.draw(&mut pass, &[rects], size);
                let textures: Vec<&ImageTexture> = image_textures
                    .iter()
                    .filter_map(|id| self.preview.textures.get(id).map(|t| &t.texture))
                    .collect();
                self.images.draw(&mut pass, &textures, panel);
                let glyphs = Segment {
                    range: self.preview.glyph_range.clone(),
                    scissor: Some(panel),
                    replace: false,
                };
                self.pipeline.draw(&mut pass, &[glyphs], size);
            }
        }
        let snapshot = self.snapshot.take();
        let readback = (snapshot.is_some() || self.record.is_some())
            .then(|| self.copy_frame(&mut encoder, &frame.texture));
        self.gpu.queue.submit([encoder.finish()]);
        if let Some((buffer, stride)) = readback {
            self.save_frame(snapshot.as_deref(), &buffer, stride);
        }
        self.gpu.queue.present(frame);
        let presented = Instant::now();
        self.last_present = Some(presented);
        Ok(Some(FrameTimings {
            start,
            acquire: acquired - start,
            render: presented - acquired,
            presented,
        }))
    }

    // Where the cursor was drawn last frame, in window pixels: x, y, width, height.
    pub fn cursor_cell(&self) -> Option<Rect> {
        self.drawn.cursor_cell
    }

    // Draws the text an input method is composing over the cursor, underlined,
    // with a bar at its caret. Returns whether there was any.
    fn assemble_preedit(
        &mut self,
        state: &EditorState,
        overlays: &Overlays,
        images: &ImageStore,
    ) -> bool {
        let Some(preedit) = &overlays.preedit else {
            return false;
        };
        let Some(Rect { x, y, .. }) = self.drawn.cursor_cell else {
            return false;
        };
        let (width, caret_col) = (preedit.cells.len(), preedit.caret_col);
        let row = Row {
            id: u64::MAX,
            cells: preedit.cells.clone(),
            rev: 0,
        };
        let ctx = RowContext {
            hl: &state.hl,
            text: &state.text,
            metrics: self.fonts.metrics,
            queue: &self.gpu.queue,
            paint_default_bg: true,
            images,
        };
        let mut out = RowInstances::default();
        if self
            .builder
            .build(
                &row,
                &ctx,
                &mut self.fonts,
                &mut self.raster,
                &mut self.atlas,
                &mut out,
            )
            .is_err()
        {
            log::warn!("atlas full, input method text not drawn");
            return false;
        }
        let m = self.fonts.metrics;
        let fg = state.hl.defaults().fg;
        let start = self.drawn.instances.len() as u32;
        self.drawn
            .instances
            .extend(out.bg.iter().chain(&out.fg).map(|i| shifted(i, x, y)));
        self.drawn.instances.push(Instance::solid(
            x,
            y + m.underline_y,
            width as f32 * m.width,
            m.stroke,
            fg,
        ));
        if let Some(col) = caret_col {
            let bar = (self.scale as f32).round().max(1.0);
            self.drawn.instances.push(Instance::solid(
                x + col as f32 * m.width,
                y,
                bar,
                m.height,
                fg,
            ));
        }
        self.drawn.preedit_range = start..self.drawn.instances.len() as u32;
        true
    }

    fn prepare_ui_images(&mut self, images: &ImageStore) -> Result<(), AtlasFull> {
        self.ui_images.clear();
        let m = self.fonts.metrics;
        for img in images.ui((m.width, m.height)) {
            let ag = self.atlas.get_image(&img.image, &self.gpu.queue)?;
            self.ui_images.push(Instance {
                pos: [img.x, img.y],
                size: [img.image.width as f32, img.image.height as f32],
                uv: [ag.uv[0] as f32, ag.uv[1] as f32],
                color: u32::MAX,
                kind: pipeline::KIND_COLOR,
            });
        }
        Ok(())
    }

    pub fn apply_config(&mut self, config: &Config) {
        self.style = Style::from(config);
    }

    pub fn clear_wallpaper(&mut self) {
        if self.wallpaper.take().is_some() {
            self.rows.clear();
        }
    }

    pub fn monospace_families(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .fonts
            .system
            .db()
            .faces()
            .filter(|f| f.monospaced)
            .filter_map(|f| f.families.first().map(|(n, _)| n.clone()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    pub fn set_wallpaper(&mut self, image: &image::RgbaImage) {
        let (w, h) = image.dimensions();
        let texture = self
            .images
            .create_texture(&self.gpu.device, &self.gpu.queue, w, h, image);
        self.wallpaper = Some(Wallpaper {
            texture,
            size: (w, h),
            since: Instant::now(),
            quad: None,
        });
        self.rows.clear();
    }

    fn open_floats(&mut self, order: &[Placed], state: &EditorState, now: Instant) {
        let eligible: Vec<(GridId, CellRect)> = order
            .iter()
            .filter(|(id, _, _)| {
                state
                    .placements
                    .get(id)
                    .is_some_and(|p| p.shadow && p.mouse && matches!(p.layer, Layer::Float { .. }))
            })
            .filter_map(|&(id, row, col)| {
                let g = state.grids.get(&id)?;
                let (width, height) = (g.width() as i64, g.height() as i64);
                Some((
                    id,
                    CellRect {
                        row,
                        col,
                        width,
                        height,
                    },
                ))
            })
            .collect();
        self.motion
            .float_since
            .retain(|id, _| eligible.iter().any(|(e, _)| e == id));
        if eligible.is_empty() || self.style.float_animation.is_zero() {
            self.motion.float_group = None;
            return;
        }
        let done = now.checked_sub(self.style.float_animation).unwrap_or(now);
        let cursor = order
            .iter()
            .find(|(id, _, _)| *id == state.cursor.grid)
            .map(|&(_, row, col)| CellRect {
                row: row + state.cursor.row as i64,
                col: col + state.cursor.col as i64,
                width: 1,
                height: 1,
            });
        let open: Vec<CellRect> = eligible
            .iter()
            .filter(|(id, _)| self.motion.float_since.contains_key(id))
            .map(|&(_, r)| r)
            .collect();
        for (id, rect) in eligible {
            if self.motion.float_since.contains_key(&id) {
                continue;
            }
            let at_cursor = cursor.is_some_and(|c| rect.touches(&c) && !rect.contains(&c));
            let since = match self.motion.float_group {
                _ if at_cursor => done,
                Some(g) if now.saturating_duration_since(g) < self.style.float_animation => g,
                _ if open.iter().any(|o| o.touches(&rect)) => done,
                _ => *self.motion.float_group.insert(now),
            };
            self.motion.float_since.insert(id, since);
        }
    }

    pub fn request_snapshot(&mut self, path: std::path::PathBuf) {
        self.snapshot = Some(path);
    }

    fn copy_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
    ) -> (wgpu::Buffer, u32) {
        let (w, h) = (texture.width(), texture.height());
        let stride = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("snapshot"),
            size: (stride * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        (buffer, stride)
    }

    fn save_frame(&self, path: Option<&std::path::Path>, buffer: &wgpu::Buffer, stride: u32) {
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        let (w, h) = (
            self.gpu.surface_config.width,
            self.gpu.surface_config.height,
        );
        let data = match slice.get_mapped_range() {
            Ok(data) => data,
            Err(err) => return log::warn!("mapping the frame: {err:?}"),
        };
        if let Some(record) = &self.record {
            record.push(data.to_vec(), w, h, stride);
        }
        let Some(path) = path else { return };
        match crate::snapshot::save(path, &data, w, h, stride) {
            Ok(()) => log::info!("snapshot: {}", path.display()),
            Err(err) => log::warn!("snapshot: {err:#}"),
        }
    }

    fn update_rows(
        &mut self,
        order: &[Placed],
        state: &EditorState,
        images: &ImageStore,
    ) -> Result<(), AtlasFull> {
        for &(id, _, _) in order {
            let floating = state
                .placements
                .get(&id)
                .is_some_and(|p| matches!(p.layer, Layer::Float { .. }));
            let ctx = RowContext {
                hl: &state.hl,
                text: &state.text,
                metrics: self.fonts.metrics,
                queue: &self.gpu.queue,
                paint_default_bg: id != MAIN_GRID
                    && ((self.opacity >= 1.0 && self.wallpaper.is_none()) || floating),
                images,
            };
            for row in &state.grids[&id].rows {
                let cached = self.rows.entry(row.id).or_default();
                let fresh = cached.used != 0
                    && cached.rev == row.rev
                    && cached.instances.default_bg == ctx.paint_default_bg;
                cached.used = self.frame;
                if !fresh {
                    self.builder.build(
                        row,
                        &ctx,
                        &mut self.fonts,
                        &mut self.raster,
                        &mut self.atlas,
                        Arc::make_mut(&mut cached.instances),
                    )?;
                    cached.rev = row.rev;
                }
            }
        }
        Ok(())
    }

    fn assemble(
        &mut self,
        order: &[Placed],
        state: &EditorState,
        overlays: &Overlays,
        bar_highlight: Option<(GridId, bool)>,
        now: Instant,
    ) -> bool {
        let m = self.fonts.metrics;
        self.motion.floats_moving = false;
        self.open_floats(order, state, now);
        let cursor = state.cursor;
        let mut cursor_at: Option<(f32, f32, f32, Vec<Instance>)> = None;

        let main_size = state.grids.get(&MAIN_GRID).map(|g| (g.width(), g.height()));
        let is_plugin_backdrop = |id: GridId| {
            id != cursor.grid
                && state
                    .placements
                    .get(&id)
                    .is_some_and(|p| !p.mouse && matches!(p.layer, Layer::Float { .. }))
                && main_size == state.grids.get(&id).map(|g| (g.width(), g.height()))
        };
        let plugin_backdrop = order.iter().any(|&(id, _, _)| is_plugin_backdrop(id));
        let in_float = state
            .placements
            .get(&cursor.grid)
            .is_some_and(|p| p.shadow && !p.hidden);
        let (veil, fading) = self.backdrop_level(in_float && !plugin_backdrop, now);
        log::trace!(
            "backdrop: cursor g{} in_float={in_float} plugin={plugin_backdrop} veil={veil:.2} positions={:?}",
            cursor.grid,
            state.placements
        );
        let screen = [
            self.gpu.surface_config.width as f32,
            self.gpu.surface_config.height as f32,
        ];
        let veil_quad = |alpha: f32| Instance {
            color: pack_rgba(0x000000, (alpha * 255.0).round() as u8),
            ..Instance::solid(0.0, 0.0, screen[0], screen[1], 0)
        };
        let mut veil_drawn = false;

        let shadowed: Vec<(GridId, CellRect)> = if self.style.floating_shadow {
            order
                .iter()
                .filter(|&&(id, _, _)| {
                    state
                        .placements
                        .get(&id)
                        .is_some_and(|p| p.shadow && p.mouse && !is_plugin_backdrop(id))
                })
                .map(|&(id, row, col)| {
                    let g = &state.grids[&id];
                    let (width, height) = (g.width() as i64, g.height() as i64);
                    (
                        id,
                        CellRect {
                            row,
                            col,
                            width,
                            height,
                        },
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let shadow_groups = group_touching(&shadowed);

        for &(id, top, left) in order {
            let grid = &state.grids[&id];
            let floating = state
                .placements
                .get(&id)
                .is_some_and(|p| matches!(p.layer, Layer::Float { .. }));
            if floating && !veil_drawn && veil > 0.0 {
                let start = self.drawn.instances.len() as u32;
                self.drawn.instances.push(veil_quad(veil));
                self.drawn.segments.push(Segment {
                    range: start..self.drawn.instances.len() as u32,
                    scissor: None,
                    replace: false,
                });
                veil_drawn = true;
            }
            if is_plugin_backdrop(id) {
                if self.style.backdrop > 0.0 {
                    let start = self.drawn.instances.len() as u32;
                    self.drawn.instances.push(veil_quad(self.style.backdrop));
                    self.drawn.segments.push(Segment {
                        range: start..self.drawn.instances.len() as u32,
                        scissor: None,
                        replace: false,
                    });
                }
                continue;
            }
            let opening = self.motion.float_since.get(&id).is_some_and(|&since| {
                now.saturating_duration_since(since) < self.style.float_animation
            });
            let (inst_start, seg_start) = (self.drawn.instances.len(), self.drawn.segments.len());
            let (ox, oy) = (left as f32 * m.width, top as f32 * m.height);
            let (gw, gh) = (
                grid.width() as f32 * m.width,
                grid.height() as f32 * m.height,
            );
            let rows: Vec<&RowInstances> = grid
                .rows
                .iter()
                .map(|r| &*self.rows[&r.id].instances)
                .collect();
            if let Some(group) = shadow_groups.iter().find(|g| g[0].0 == id) {
                let blur = self.shadow_blur();
                let color = pack_rgba(0x000000, shadow_alpha(self.background));
                let start = self.drawn.instances.len() as u32;
                for &(_, r) in group {
                    let (x, y) = (r.col as f32 * m.width, r.row as f32 * m.height);
                    let (w, h) = (r.width as f32 * m.width, r.height as f32 * m.height);
                    self.drawn.instances.push(Instance {
                        pos: [x - blur, y - blur + blur * 0.4],
                        size: [w + 2.0 * blur, h + 2.0 * blur],
                        uv: [0.0; 2],
                        color,
                        kind: KIND_SHADOW,
                    });
                }
                self.drawn.segments.push(Segment {
                    range: start..self.drawn.instances.len() as u32,
                    scissor: None,
                    replace: false,
                });
            }
            if state
                .placements
                .get(&id)
                .is_some_and(|p| p.layer == Layer::Window)
            {
                push_base(
                    &mut self.drawn.instances,
                    &mut self.drawn.segments,
                    self.background,
                    self.opacity,
                    [ox, oy, gw, gh],
                );
            }
            let start = self.drawn.instances.len() as u32;
            let placed: Vec<(f32, &RowInstances)> = rows
                .iter()
                .enumerate()
                .map(|(i, r)| (oy + i as f32 * m.height, *r))
                .collect();
            push_rows(&mut self.drawn.instances, ox, &placed);
            if !self.motion.fades.is_empty() || !self.motion.slides.is_empty() {
                let total: usize = rows.iter().map(|r| r.fg.len()).sum();
                let mut at = self.drawn.instances.len() - total;
                for (row, instances) in grid.rows.iter().zip(&rows) {
                    let glyphs = &mut self.drawn.instances[at..at + instances.fg.len()];
                    at += instances.fg.len();
                    let cells = |start: usize, end: usize| {
                        ox + start as f32 * m.width..ox + end as f32 * m.width
                    };
                    let fades: Vec<_> = self
                        .motion
                        .fades
                        .iter()
                        .filter(|f| f.row_id == row.id)
                        .map(|f| {
                            let alpha = fade_alpha(
                                now.saturating_duration_since(f.since),
                                self.style.text_fade,
                            );
                            (cells(f.start, f.end), alpha)
                        })
                        .collect();
                    let slides: Vec<_> = self
                        .motion
                        .slides
                        .iter()
                        .filter(|s| s.row_id == row.id)
                        .map(|s| {
                            let elapsed = now.saturating_duration_since(s.since);
                            let offset = slide_offset(s.from, elapsed, self.style.text_slide);
                            (cells(s.start, s.end), -(offset * m.width).round())
                        })
                        .collect();
                    if fades.is_empty() && slides.is_empty() {
                        continue;
                    }
                    for g in glyphs.iter_mut() {
                        let center = g.pos[0] + g.size[0] / 2.0;
                        for (range, alpha) in &fades {
                            if range.contains(&center) {
                                g.color = scale_alpha(g.color, *alpha);
                            }
                        }
                        for (range, dx) in &slides {
                            if range.contains(&center) {
                                g.pos[0] += dx;
                            }
                        }
                    }
                }
            }
            self.drawn.segments.push(Segment {
                range: start..self.drawn.instances.len() as u32,
                scissor: (id != MAIN_GRID).then(|| scissor(ox, oy, gw, gh)),
                replace: false,
            });

            let mut row_offset = vec![0.0f32; grid.height()];
            for anim in self
                .motion
                .scrolling
                .get(&id)
                .map_or(&[][..], |s| &s.animations)
            {
                let offset = (anim.offset(now) * m.height).round();
                let Region {
                    top,
                    bot,
                    left,
                    right,
                } = anim.region;
                let (bot, right) = (bot.min(grid.height()), right.min(grid.width()));
                if offset == 0.0 || top >= bot || left >= right {
                    continue;
                }
                let (x0, x1) = (ox + left as f32 * m.width, ox + right as f32 * m.width);
                let (y0, y1) = (oy + top as f32 * m.height, oy + bot as f32 * m.height);
                let mut placed: Vec<(f32, &RowInstances)> = (top..bot)
                    .map(|i| (oy + i as f32 * m.height + offset, rows[i]))
                    .collect();
                for (k, row) in anim.above.iter().rev().enumerate() {
                    let y = y0 + offset - (k + 1) as f32 * m.height;
                    if y + m.height <= y0 {
                        break;
                    }
                    placed.push((y, row));
                }
                for (k, row) in anim.below.iter().enumerate() {
                    let y = y1 + offset + k as f32 * m.height;
                    if y >= y1 {
                        break;
                    }
                    placed.push((y, row));
                }
                push_base(
                    &mut self.drawn.instances,
                    &mut self.drawn.segments,
                    self.background,
                    self.opacity,
                    [x0, y0, x1 - x0, y1 - y0],
                );
                let start = self.drawn.instances.len() as u32;
                push_rows(&mut self.drawn.instances, ox, &placed);
                self.drawn.segments.push(Segment {
                    range: start..self.drawn.instances.len() as u32,
                    scissor: Some(scissor(x0, y0, x1 - x0, y1 - y0)),
                    replace: false,
                });
                row_offset[top..bot].fill(offset);
            }

            let mut oy = oy;
            if opening {
                let t = now.saturating_duration_since(self.motion.float_since[&id]);
                let p = t.as_secs_f32() / self.style.float_animation.as_secs_f32();
                let alpha = fade_alpha(t, self.style.float_animation);
                let dy = ((1.0 - p).powi(3) * m.height * 0.25).round();
                for inst in &mut self.drawn.instances[inst_start..] {
                    inst.color = scale_alpha(inst.color, alpha);
                    inst.pos[1] += dy;
                }
                for seg in &mut self.drawn.segments[seg_start..] {
                    if let Some(s) = &mut seg.scissor {
                        let y = (s[1] + dy as u32).min(screen[1] as u32);
                        s[3] = s[3].min(screen[1] as u32 - y);
                        s[1] = y;
                    }
                }
                oy += dy;
                self.motion.floats_moving = true;
            }
            if state
                .placements
                .get(&id)
                .is_some_and(|p| p.layer == Layer::Window && !p.hidden)
            {
                let bar = BarCtx {
                    hover: bar_highlight,
                    width: crate::geometry::bar_width(m.width),
                    min: 2.0 * m.height,
                };
                push_scrollbar(
                    &mut self.drawn.instances,
                    &mut self.drawn.segments,
                    &mut self.bars,
                    bar,
                    id,
                    [ox, oy, gw, gh],
                    state,
                    &overlays.marks,
                    now,
                );
            }

            if id == cursor.grid && cursor.row < grid.height() && cursor.col < grid.width() {
                let text = rows[cursor.row]
                    .fg
                    .iter()
                    .map(|i| shifted(i, ox, 0.0))
                    .collect();
                cursor_at = Some((ox, oy, row_offset[cursor.row], text));
            }
        }

        let Some((ox, oy, dy, cursor_row_text)) = cursor_at.filter(|_| !state.busy) else {
            return fading;
        };
        let row = &state.grids[&cursor.grid].rows[cursor.row];
        let cell = row.cells[cursor.col];
        let wide = row
            .cells
            .get(cursor.col + 1)
            .is_some_and(|c| c.text == CellText::EMPTY);
        let mode = state.cursor_mode();
        let attr = state.hl.attr(mode.attr_id);
        let (fg, bg) =
            if mode.attr_id == 0 || (attr.foreground.is_none() && attr.background.is_none()) {
                let c = state.hl.colors(cell.hl);
                (c.bg, c.fg)
            } else {
                let c = state.hl.colors(mode.attr_id);
                (c.fg, c.bg)
            };
        let x = ox + cursor.col as f32 * m.width;
        let y = oy + cursor.row as f32 * m.height;
        let w = m.width * if wide { 2.0 } else { 1.0 };
        self.drawn.cursor_cell = Some(Rect {
            x,
            y: y + dy,
            w,
            h: m.height,
        });
        let fraction = mode.cell_percentage as f32 / 100.0;
        let rect = match mode.cursor_shape {
            CursorShape::Block => [x, y, w, m.height],
            CursorShape::Vertical => [x, y, (m.width * fraction).round().max(1.0), m.height],
            CursorShape::Horizontal => {
                let ch = (m.height * fraction).round().max(1.0);
                [x, y + m.height - ch, w, ch]
            }
        };
        let in_terminal = state.mode == Mode::Terminal;
        let snap = in_terminal || in_terminal != self.motion.cursor_in_terminal;
        self.motion.cursor_in_terminal = in_terminal;
        self.motion.cursor.retarget(
            rect,
            [m.width, m.height],
            if snap {
                Duration::ZERO
            } else {
                self.style.cursor
            },
            self.style.cursor_trail,
            now,
        );
        let (corners, settled) = self.motion.cursor.update(now);
        self.drawn.cursor_quad = Some((corners.map(|[cx, cy]| [cx, cy + dy]), bg));
        for &(r, c) in &overlays.mcursors {
            let (x, y) = ((c as f32 - 1.0) * m.width, (r as f32 - 1.0) * m.height);
            match mode.cursor_shape {
                CursorShape::Vertical => {
                    let bw = (m.width * fraction).round().max(1.0);
                    self.drawn
                        .mcursors
                        .push(Instance::solid(x, y, bw, m.height, bg));
                }
                CursorShape::Horizontal => {
                    let ch = (m.height * fraction).round().max(1.0);
                    self.drawn.mcursors.push(Instance::solid(
                        x,
                        y + m.height - ch,
                        m.width,
                        ch,
                        bg,
                    ));
                }
                CursorShape::Block => {
                    let t = (m.width / 9.0).round().max(1.0);
                    self.drawn.mcursors.extend([
                        Instance::solid(x, y, m.width, t, bg),
                        Instance::solid(x, y + m.height - t, m.width, t, bg),
                        Instance::solid(x, y, t, m.height, bg),
                        Instance::solid(x + m.width - t, y, t, m.height, bg),
                    ]);
                }
            }
        }

        let start = self.drawn.instances.len() as u32;
        if settled && mode.cursor_shape == CursorShape::Block {
            let y = y + dy;
            let cell_rect = [x, y, x + w, y + m.height];
            for inst in &cursor_row_text {
                if inst.kind == KIND_SOLID {
                    continue;
                }
                if let Some(clipped) = clip(&shifted(inst, 0.0, y), cell_rect) {
                    self.drawn.instances.push(Instance {
                        color: pack_rgb(fg),
                        ..clipped
                    });
                }
            }
        }
        self.drawn.cursor_text = start..self.drawn.instances.len() as u32;
        !settled || fading
    }

    fn prepare_preview(&mut self, pane: Option<&Paint>) -> Result<(), AtlasFull> {
        let p = &mut self.preview;
        let Some(&Paint { rect, doc, scroll }) = pane else {
            p.key = None;
            p.rects.clear();
            p.glyphs.clear();
            p.quads.clear();
            return Ok(());
        };
        let Rect {
            x: px,
            y: py,
            w: pw,
            h: ph,
        } = rect;
        let scroll = scroll.round();

        let key = (
            Arc::as_ptr(doc) as usize,
            scroll as i64,
            [px as u32, py as u32, pw as u32, ph as u32],
            self.atlas_epoch,
        );
        if p.key == Some(key) {
            return Ok(());
        }
        p.key = None;
        p.rects.clear();
        p.glyphs.clear();
        p.quads.clear();
        let (top, bottom) = (scroll, scroll + ph);
        p.rects
            .push(Instance::solid(px, py, pw, ph, doc.background));
        for r in &doc.rects {
            if r.y + r.h >= top && r.y <= bottom && r.w > 0.0 && r.h > 0.0 {
                p.rects.push(Instance::solid(
                    px + r.x,
                    py + r.y - scroll,
                    r.w,
                    r.h,
                    r.color,
                ));
            }
        }
        let line = (self.scale as f32).round().max(1.0);
        p.rects.push(Instance::solid(px, py, line, ph, doc.divider));
        for img in &doc.images {
            if img.y + img.h >= top && img.y <= bottom {
                p.quads.push((
                    img.url.clone(),
                    ImageQuad {
                        pos: [px + img.x, py + img.y - scroll],
                        size: [img.w, img.h],
                        alpha: 1.0,
                    },
                ));
            }
        }
        let margin = self.fonts.size_px() * 3.0;
        for g in &doc.glyphs[doc.glyph_range(top - margin, bottom + margin)] {
            let Some(ag) =
                self.atlas
                    .get(g.key, &mut self.fonts, &mut self.raster, &self.gpu.queue)?
            else {
                continue;
            };
            self.preview.glyphs.push(Instance {
                pos: [px + g.x + ag.left as f32, py + g.y - scroll - ag.top as f32],
                size: [ag.size[0] as f32, ag.size[1] as f32],
                uv: [ag.uv[0] as f32, ag.uv[1] as f32],
                color: pack_rgb(g.color),
                kind: match ag.coverage {
                    raster::Coverage::Mask => pipeline::KIND_MASK,
                    raster::Coverage::Subpixel => pipeline::KIND_SUBPIXEL,
                    raster::Coverage::Color => pipeline::KIND_COLOR,
                },
            });
        }
        self.preview.key = Some(key);
        Ok(())
    }

    fn assemble_preview(&mut self, panel: Option<Rect>) {
        let p = &mut self.preview;
        p.panel = None;
        if p.key.is_none() {
            return;
        }
        let start = self.drawn.instances.len() as u32;
        self.drawn.instances.extend_from_slice(&p.rects);
        let mid = self.drawn.instances.len() as u32;
        self.drawn.instances.extend_from_slice(&p.glyphs);
        let end = self.drawn.instances.len() as u32;
        p.rect_range = start..mid;
        p.glyph_range = mid..end;
        p.panel = panel.map(|r| scissor(r.x, r.y, r.w, r.h));
    }

    // Uploads the preview's visible pictures and the wallpaper, and returns
    // the textures of the preview's quads, in order.
    fn upload_preview_images(
        &mut self,
        images: &ImageStore,
        screen: [f32; 2],
        now: Instant,
    ) -> Vec<usize> {
        const KEEP: Duration = Duration::from_secs(2);
        let p = &mut self.preview;
        let mut ids = Vec::new();
        let mut quads = Vec::new();
        for (url, quad) in &p.quads {
            let (w, h) = (quad.size[0].round() as u32, quad.size[1].round() as u32);
            let Some((image, exact)) = images.preview(url, w, h) else {
                continue;
            };
            let id = Arc::as_ptr(&image) as usize;
            match p.textures.get_mut(&id) {
                Some(t) => t.used = now,
                None => {
                    let texture = self.images.create_texture(
                        &self.gpu.device,
                        &self.gpu.queue,
                        image.width,
                        image.height,
                        &image.rgba,
                    );
                    p.textures.insert(
                        id,
                        PreviewTexture {
                            image: Arc::downgrade(&image),
                            texture,
                            used: now,
                        },
                    );
                }
            }
            ids.push(id);
            // A stale fit is stretched over the whole box.
            quads.push(if exact {
                ImageQuad {
                    pos: [quad.pos[0] + image.x as f32, quad.pos[1] + image.y as f32],
                    size: [image.width as f32, image.height as f32],
                    alpha: quad.alpha,
                }
            } else {
                *quad
            });
        }
        p.textures.retain(|_, t| {
            t.image.strong_count() > 0 && now.saturating_duration_since(t.used) < KEEP
        });
        if let Some(wp) = &mut self.wallpaper {
            let s = crate::wallpaper::cover_scale(wp.size, (screen[0] as u32, screen[1] as u32));
            let size = [wp.size.0 as f32 * s, wp.size.1 as f32 * s];
            let t = now.saturating_duration_since(wp.since).as_secs_f32()
                / WALLPAPER_FADE.as_secs_f32();
            wp.quad = Some(quads.len() as u32);
            quads.push(ImageQuad {
                pos: [
                    ((screen[0] - size[0]) / 2.0).round(),
                    ((screen[1] - size[1]) / 2.0).round(),
                ],
                size,
                alpha: self.style.wallpaper_opacity * t.min(1.0),
            });
        }
        self.images
            .upload(&self.gpu.device, &self.gpu.queue, &quads, screen);
        ids
    }

    fn backdrop_level(&mut self, active: bool, now: Instant) -> (f32, bool) {
        if !active || self.style.backdrop <= 0.0 {
            self.motion.backdrop_since = None;
            return (0.0, false);
        }
        let since = *self.motion.backdrop_since.get_or_insert(now);
        let t = now.saturating_duration_since(since).as_secs_f32() / 0.12;
        (self.style.backdrop * t.min(1.0), t < 1.0)
    }
}

#[derive(Clone, Copy)]
struct BarCtx {
    hover: Option<(GridId, bool)>,
    width: f32,
    min: f32,
}

#[allow(clippy::too_many_arguments)]
fn push_scrollbar(
    instances: &mut Vec<Instance>,
    segments: &mut Vec<Segment>,
    bars: &mut HashMap<GridId, crate::scrollbar::Bar>,
    ctx: BarCtx,
    id: GridId,
    [x, y, w, h]: [f32; 4],
    state: &EditorState,
    all_marks: &crate::scrollbar::Marks,
    now: Instant,
) {
    use crate::scrollbar::{Bar, mark_y, scrollable, thumb};

    let Some(view) = state.viewports.get(&id).copied() else {
        return;
    };
    let marks = all_marks.of(view.win);
    let digest = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        marks.hash(&mut hasher);
        hasher.finish()
    };
    let bar = bars.entry(id).or_insert(Bar {
        view,
        marks: digest,
        until: now,
    });
    if bar.view != view || bar.marks != digest {
        if bar.view.win == view.win && bar.view.lines != 0 {
            bar.poke(now);
        }
        bar.view = view;
        bar.marks = digest;
    }
    let (hover, dragging) = match ctx.hover {
        Some((g, d)) if g == id => (true, d),
        _ => (false, false),
    };
    if hover {
        bar.poke(now);
    }
    let alpha = bar.alpha(now);
    if alpha <= 0.0 || !(scrollable(&view) || !marks.is_empty()) {
        return;
    }
    let bw = ctx.width;
    let bx = x + w - bw - 2.0;
    let fg = state.hl.defaults().fg;
    let a = |v: f32| (v * alpha * 255.0).round() as u8;
    let start = instances.len() as u32;
    if hover {
        instances.push(Instance {
            color: pack_rgba(fg, a(0.06)),
            kind: KIND_ROUNDED,
            ..Instance::solid(bx, y + 2.0, bw, h - 4.0, 0)
        });
    }
    if scrollable(&view) {
        let (ty, th) = thumb(&view, h - 4.0, ctx.min);
        let level = if dragging {
            0.5
        } else if hover {
            0.4
        } else {
            0.28
        };
        instances.push(Instance {
            color: pack_rgba(fg, a(level)),
            kind: KIND_ROUNDED,
            ..Instance::solid(bx, y + 2.0 + ty, bw, th, 0)
        });
    }
    let mh = (bw / 2.0).round().max(2.0);
    for &(line, kind) in marks {
        let Some(rgb) = all_marks.color(kind) else {
            continue;
        };
        let my = y + 2.0 + mark_y(line, view.lines, h - 4.0 - mh);
        instances.push(Instance {
            color: pack_rgba(rgb, a(0.9)),
            ..Instance::solid(bx, my.round(), bw, mh, 0)
        });
    }
    segments.push(Segment {
        range: start..instances.len() as u32,
        scissor: Some(scissor(x, y, w, h)),
        replace: false,
    });
}

fn fade_alpha(elapsed: Duration, duration: Duration) -> f32 {
    const START: f32 = 0.3;
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32().max(f32::EPSILON)).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    START + (1.0 - START) * ease
}

fn slide_offset(from: f32, elapsed: Duration, duration: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32().max(f32::EPSILON)).clamp(0.0, 1.0);
    from * (1.0 - t).powi(2)
}

fn scale_alpha(color: u32, factor: f32) -> u32 {
    let alpha = ((color >> 24) as f32 * factor).round() as u32;
    (color & 0x00ff_ffff) | (alpha.min(255) << 24)
}

fn shifted(inst: &Instance, dx: f32, dy: f32) -> Instance {
    Instance {
        pos: [inst.pos[0] + dx, inst.pos[1] + dy],
        ..*inst
    }
}

fn push_rows(out: &mut Vec<Instance>, dx: f32, rows: &[(f32, &RowInstances)]) {
    for (y, row) in rows {
        out.extend(row.bg.iter().map(|inst| shifted(inst, dx, *y)));
    }
    for (y, row) in rows {
        out.extend(row.fg.iter().map(|inst| shifted(inst, dx, *y)));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellRect {
    row: i64,
    col: i64,
    width: i64,
    height: i64,
}

impl CellRect {
    fn touches(&self, other: &CellRect) -> bool {
        self.row <= other.row + other.height
            && other.row <= self.row + self.height
            && self.col <= other.col + other.width
            && other.col <= self.col + self.width
    }

    fn contains(&self, other: &CellRect) -> bool {
        other.row >= self.row
            && other.col >= self.col
            && other.row + other.height <= self.row + self.height
            && other.col + other.width <= self.col + self.width
    }
}

fn group_touching(rects: &[(GridId, CellRect)]) -> Vec<Vec<(GridId, CellRect)>> {
    let mut groups: Vec<Vec<(GridId, CellRect)>> = Vec::new();
    for &item in rects {
        let hits: Vec<usize> = (0..groups.len())
            .filter(|&i| groups[i].iter().any(|(_, r)| r.touches(&item.1)))
            .collect();
        match hits.split_first() {
            None => groups.push(vec![item]),
            Some((&first, rest)) => {
                for &i in rest.iter().rev() {
                    let moved = groups.remove(i);
                    groups[first].extend(moved);
                }
                groups[first].push(item);
            }
        }
    }
    let position = |id: GridId| rects.iter().position(|(r, _)| *r == id);
    for g in &mut groups {
        g.sort_by_key(|(id, _)| position(*id));
    }
    groups
}

fn shadow_alpha(background: u32) -> u8 {
    let c = |shift: u32| ((background >> shift) & 0xff) as f32 / 255.0;
    let lightness = 0.30 * c(16) + 0.59 * c(8) + 0.11 * c(0);
    if lightness < 0.35 { 190 } else { 110 }
}

fn push_base(
    instances: &mut Vec<Instance>,
    segments: &mut Vec<Segment>,
    background: u32,
    opacity: f32,
    [x, y, w, h]: [f32; 4],
) {
    let start = instances.len() as u32;
    instances.push(Instance {
        color: pack_rgba(background, (opacity * 255.0).round() as u8),
        ..Instance::solid(x, y, w, h, background)
    });
    segments.push(Segment {
        range: start..instances.len() as u32,
        scissor: Some(scissor(x, y, w, h)),
        replace: true,
    });
}

fn scissor(x: f32, y: f32, w: f32, h: f32) -> [u32; 4] {
    let (x0, y0) = (x.max(0.0), y.max(0.0));
    let (x1, y1) = ((x + w).max(x0), (y + h).max(y0));
    [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]
}

fn clip(inst: &Instance, [x0, y0, x1, y1]: [f32; 4]) -> Option<Instance> {
    let left = inst.pos[0].max(x0);
    let top = inst.pos[1].max(y0);
    let right = (inst.pos[0] + inst.size[0]).min(x1);
    let bottom = (inst.pos[1] + inst.size[1]).min(y1);
    (right > left && bottom > top).then(|| Instance {
        pos: [left, top],
        size: [right - left, bottom - top],
        uv: [
            inst.uv[0] + left - inst.pos[0],
            inst.uv[1] + top - inst.pos[1],
        ],
        ..*inst
    })
}

fn to_wgpu_color(rgb: u32, alpha: f32) -> wgpu::Color {
    let a = alpha as f64;
    let c = |shift: u32| ((rgb >> shift) & 0xff) as f64 / 255.0 * a;
    wgpu::Color {
        r: c(16),
        g: c(8),
        b: c(0),
        a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_that_did_not_fit_are_drawn_empty_and_built_again() {
        let mut rows = HashMap::new();
        rows.insert(
            1,
            CachedRow {
                used: 5,
                rev: 3,
                instances: Arc::new(RowInstances {
                    bg: vec![Instance::solid(0.0, 0.0, 1.0, 1.0, 0)],
                    ..RowInstances::default()
                }),
            },
        );
        cover_missing_rows(&mut rows, [1, 2].into_iter());
        assert_eq!(rows[&1].instances.bg.len(), 1);
        assert!(rows[&2].instances.bg.is_empty() && rows[&2].instances.fg.is_empty());
        // Never marked as built, so the next frame builds it.
        assert_eq!((rows[&2].used, rows[&2].rev), (0, 0));
    }

    fn rect(row: i64, col: i64, width: i64, height: i64) -> CellRect {
        CellRect {
            row,
            col,
            width,
            height,
        }
    }

    #[test]
    fn fade_starts_visible_and_ends_full() {
        let d = Duration::from_millis(70);
        assert_eq!(fade_alpha(Duration::ZERO, d), 0.3);
        assert_eq!(fade_alpha(d, d), 1.0);
        assert_eq!(fade_alpha(Duration::from_secs(1), d), 1.0);
        let mid = fade_alpha(Duration::from_millis(35), d);
        assert!(mid > 0.65 && mid < 1.0, "{mid}");
        assert_eq!(scale_alpha(0xff12_3456, 0.5), 0x8012_3456);
        assert_eq!(scale_alpha(0x8012_3456, 1.0), 0x8012_3456);
    }

    #[test]
    fn slide_goes_from_shift_to_zero() {
        let d = Duration::from_millis(120);
        assert_eq!(slide_offset(2.0, Duration::ZERO, d), 2.0);
        assert_eq!(slide_offset(2.0, d, d), 0.0);
        assert_eq!(slide_offset(-1.0, Duration::from_secs(1), d), 0.0);
        let mid = slide_offset(1.0, Duration::from_millis(60), d);
        assert!(mid > 0.0 && mid < 0.5, "{mid}");
    }

    #[test]
    fn touching_floats_share_shadows() {
        let input = (2, rect(5, 10, 40, 3));
        let list = (3, rect(8, 10, 40, 20));
        let preview = (4, rect(5, 50, 40, 23));
        let far = (5, rect(40, 0, 10, 2));
        let groups = group_touching(&[input, list, far, preview]);
        assert_eq!(groups, vec![vec![input, list, preview], vec![far]]);
        assert!(!rect(0, 0, 2, 2).touches(&rect(3, 0, 2, 2)));
    }

    #[test]
    fn chain_merges_groups_in_draw_order() {
        let a = (2, rect(0, 0, 5, 5));
        let b = (3, rect(0, 10, 5, 5));
        let bridge = (4, rect(0, 5, 5, 5));
        let groups = group_touching(&[a, b, bridge]);
        assert_eq!(groups, vec![vec![a, b, bridge]]);
    }

    #[test]
    fn clip_moves_uv_with_position() {
        let inst = Instance {
            pos: [8.0, 2.0],
            size: [20.0, 10.0],
            uv: [100.0, 50.0],
            color: 0,
            kind: 1,
        };
        let c = clip(&inst, [11.0, 0.0, 22.0, 21.0]).unwrap();
        assert_eq!(
            (c.pos, c.size, c.uv),
            ([11.0, 2.0], [11.0, 10.0], [103.0, 50.0])
        );
        assert!(clip(&inst, [30.0, 0.0, 41.0, 21.0]).is_none());
    }
}
