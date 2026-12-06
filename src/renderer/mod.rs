mod animation;
mod atlas;
mod boxdraw;
mod cells;
pub mod font;
mod gpu;
mod image_pipeline;
mod pipeline;
mod plan;
pub mod raster;
mod rows;

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use cosmic_text::FontSystem;
use winit::window::Window;

use crate::config::Config;
use crate::editor::{EditorState, GridChange, Layer, Overlays, Row};
use crate::geometry::{CellSize, Rect};
use crate::images::{Fitted, ImageStore};
use crate::latency::FrameTimings;
use crate::nvim::redraw::GridId;
use crate::preview::pane::Paint;
use atlas::{Atlas, AtlasFull};
use cells::{RowBuilder, RowContext, RowInstances};
use font::{FontRequest, Fonts};
use gpu::{Frame, Gpu};
use image_pipeline::{ImagePipeline, ImageQuad, ImageTexture};
use pipeline::{CellPipeline, CursorPipeline, Instance, Segment, pack_rgb};
use plan::{Placed, Planner, PreviewInput, Style};
use raster::Rasterizer;
use rows::{PreviewKey, RowCache, RowKey, paints_default_bg};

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

// Draws frames. Each frame is made in three steps: the rows, the preview and
// the pictures are built into the atlas (`prepare`); the frame is planned
// from them, the editor state and the time, which is where the animations
// are (`Planner`, no GPU); and the plan is uploaded and drawn.
pub struct Renderer {
    gpu: Gpu,
    fonts: Fonts,
    font_request: FontRequest,
    scale: f64,
    raster: Rasterizer,
    atlas: Atlas,
    pipeline: CellPipeline,
    builder: RowBuilder,
    rows: RowCache,
    // The image store's revision when the atlas last dropped dead images.
    images_seen: u64,
    planner: Planner,
    background: u32,
    opacity: f32,
    snapshot: Option<std::path::PathBuf>,
    record: Option<crate::snapshot::Recorder>,
    cursor_pipeline: CursorPipeline,
    ui_images: Vec<Instance>,
    last_present: Option<Instant>,
    preview: PreviewPaint,
    images: ImagePipeline,
    wallpaper: Option<Wallpaper>,
}

struct Wallpaper {
    texture: ImageTexture,
    size: (u32, u32),
    since: Instant,
    quad: Option<u32>,
}

#[derive(Default)]
struct PreviewPaint {
    // What `rects`, `glyphs` and `quads` were built from, if they are complete.
    key: Option<PreviewKey>,
    rects: Vec<Instance>,
    glyphs: Vec<Instance>,
    quads: Vec<(String, ImageQuad)>,
    // Uploaded preview pictures, by the address of the store's fit, and when
    // they were last drawn.
    textures: HashMap<usize, PreviewTexture>,
}

struct PreviewTexture {
    image: Weak<Fitted>,
    texture: ImageTexture,
    used: Instant,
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
            rows: RowCache::default(),
            images_seen: 0,
            planner: Planner::new(Style::from(config)),
            background: (r as u32) << 16 | (g as u32) << 8 | b as u32,
            opacity: config.opacity,
            snapshot: None,
            record: crate::snapshot::Recorder::from_env(),
            cursor_pipeline,
            ui_images: Vec::new(),
            last_present: None,
            preview: PreviewPaint::default(),
            images,
            wallpaper: None,
        })
    }

    pub fn last_present(&self) -> Option<Instant> {
        self.last_present
    }

    pub fn animating(&self) -> bool {
        self.planner.animating()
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

    // The glyphs are drawn again at the new size: clearing the atlas moves
    // its epoch, which is part of every cached row's key.
    fn reload_font(&mut self) {
        self.fonts.set(&self.font_request, self.scale);
        self.atlas.clear();
        self.planner.stop_scrolling();
    }

    pub fn reset_animations(&mut self) {
        self.planner.stop();
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.gpu.resize(width, height);
        self.planner.stop_scrolling();
    }

    fn screen(&self) -> [f32; 2] {
        [
            self.gpu.surface_config.width as f32,
            self.gpu.surface_config.height as f32,
        ]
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
        let Frame::Ready(frame) = self.gpu.acquire()? else {
            self.planner.skip();
            return Ok(None);
        };
        let acquired = Instant::now();
        log::trace!("frame (animation: {})", self.planner.animating());
        if images.revision() != self.images_seen {
            self.images_seen = images.revision();
            self.atlas.drop_dead_images();
        }
        if !state.grids.is_empty() {
            self.background = state.hl.defaults().bg;
        }

        let order = state.draw_order();
        if self.prepare(&order, state, images, pane.as_ref()).is_err() {
            log::info!("atlas full, rebuilding");
            self.atlas.clear();
            if self.prepare(&order, state, images, pane.as_ref()).is_err() {
                // The rows that didn't fit are left out of the frame.
                log::error!("the visible glyphs do not fit in the atlas");
            }
        }
        let preedit = self.prepare_preedit(state, overlays, images);
        let screen = self.screen();
        let preview = match (&pane, self.preview.key) {
            (Some(pane), Some(_)) => Some(PreviewInput {
                rects: &self.preview.rects,
                glyphs: &self.preview.glyphs,
                panel: pane.rect,
            }),
            _ => None,
        };
        self.planner.plan(plan::Input {
            editor: state,
            overlays,
            order: &order,
            changes,
            bar_highlight,
            rows: &self.rows,
            metrics: self.fonts.metrics,
            screen,
            scale: self.scale as f32,
            background: self.background,
            opacity: self.opacity,
            ui: &self.ui_images,
            preview,
            preedit: preedit.as_ref(),
            wallpaper_since: self.wallpaper.as_ref().map(|w| w.since),
            now: acquired,
        });
        self.rows.finish();

        let drawn = self.planner.drawn();
        self.pipeline.upload(
            &self.gpu.device,
            &self.gpu.queue,
            &drawn.instances,
            screen,
            plan::shadow_blur(self.fonts.metrics),
        );
        if let Some((corners, rgb)) = drawn.cursor_quad {
            self.cursor_pipeline
                .upload(&self.gpu.queue, corners, rgb, screen);
        }
        let image_textures = self.upload_preview_images(images, screen, acquired);

        let drawn = self.planner.drawn();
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
                    for run in drawn.segments.split_inclusive(|s| s.replace) {
                        self.pipeline.draw(&mut pass, run, size);
                        if let Some(base) = run.last().filter(|s| s.replace)
                            && let Some(scissor) = base.scissor
                        {
                            self.images
                                .draw_one(&mut pass, texture, quad, scissor, size);
                        }
                    }
                }
                None => self.pipeline.draw(&mut pass, &drawn.segments, size),
            }
            let ui = Segment {
                range: drawn.ui_range.clone(),
                scissor: None,
                replace: false,
            };
            self.pipeline.draw(&mut pass, &[ui], size);
            if drawn.cursor_quad.is_some() {
                self.cursor_pipeline.draw(&mut pass, size);
                let text = Segment {
                    range: drawn.cursor_text.clone(),
                    scissor: None,
                    replace: false,
                };
                self.pipeline.draw(&mut pass, &[text], size);
            }
            let preedit = Segment {
                range: drawn.preedit_range.clone(),
                scissor: None,
                replace: false,
            };
            self.pipeline.draw(&mut pass, &[preedit], size);
            if let Some(preview) = &drawn.preview {
                let rects = Segment {
                    range: preview.rects.clone(),
                    scissor: Some(preview.panel),
                    replace: false,
                };
                self.pipeline.draw(&mut pass, &[rects], size);
                let textures: Vec<&ImageTexture> = image_textures
                    .iter()
                    .filter_map(|id| self.preview.textures.get(id).map(|t| &t.texture))
                    .collect();
                self.images.draw(&mut pass, &textures, preview.panel);
                let glyphs = Segment {
                    range: preview.glyphs.clone(),
                    scissor: Some(preview.panel),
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
        self.planner.drawn().cursor_cell
    }

    // Builds what the frame draws into the atlas, in one pass of the row
    // cache. Each step runs even if one before it failed, so that after the
    // atlas was cleared as much as fits is drawn.
    fn prepare(
        &mut self,
        order: &[Placed],
        state: &EditorState,
        images: &ImageStore,
        pane: Option<&Paint>,
    ) -> Result<(), AtlasFull> {
        self.rows.start();
        let preview = self.prepare_preview(pane);
        let rows = self.update_rows(order, state, images);
        let ui = self.prepare_ui_images(images);
        preview.and(rows).and(ui)
    }

    // Builds the text an input method is composing, at the origin. The plan
    // puts it over the cursor.
    fn prepare_preedit(
        &mut self,
        state: &EditorState,
        overlays: &Overlays,
        images: &ImageStore,
    ) -> Option<RowInstances> {
        let preedit = overlays.preedit.as_ref()?;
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
            return None;
        }
        Some(out)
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
        self.planner.style = Style::from(config);
    }

    pub fn clear_wallpaper(&mut self) {
        self.wallpaper = None;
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
        let wallpaper = self.wallpaper.is_some();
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
                paint_default_bg: paints_default_bg(id, floating, self.opacity, wallpaper),
                images,
            };
            for row in &state.grids[&id].rows {
                let key = RowKey {
                    rev: row.rev,
                    atlas: self.atlas.epoch(),
                    images: images.revision(),
                    default_bg: ctx.paint_default_bg,
                };
                let (builder, fonts, raster, atlas) = (
                    &mut self.builder,
                    &mut self.fonts,
                    &mut self.raster,
                    &mut self.atlas,
                );
                self.rows.update(row.id, key, |out| {
                    builder.build(row, &ctx, fonts, raster, atlas, out)
                })?;
            }
        }
        Ok(())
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

        let key = PreviewKey {
            doc: Arc::as_ptr(doc) as usize,
            scroll: scroll as i64,
            rect: [px as u32, py as u32, pw as u32, ph as u32],
            atlas: self.atlas.epoch(),
        };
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
            wp.quad = Some(quads.len() as u32);
            quads.push(ImageQuad {
                pos: [
                    ((screen[0] - size[0]) / 2.0).round(),
                    ((screen[1] - size[1]) / 2.0).round(),
                ],
                size,
                alpha: self.planner.style.wallpaper_opacity * plan::wallpaper_alpha(wp.since, now),
            });
        }
        self.images
            .upload(&self.gpu.device, &self.gpu.queue, &quads, screen);
        ids
    }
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
