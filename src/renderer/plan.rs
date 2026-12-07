// The frame plan: what a frame draws, and what is moving, from the editor
// state, the drawn rows and the time. It owns the animation clocks and needs
// no GPU, so the animations can be stepped with a fake clock in tests. The
// renderer builds the rows into the atlas before it, and uploads and draws
// what it returns.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use super::animation::{CursorAnimation, Region, Scrolling};
use super::cells::RowInstances;
use super::font::CellMetrics;
use super::pipeline::{
    Instance, KIND_ROUNDED, KIND_SHADOW, KIND_SOLID, Segment, pack_rgb, pack_rgba,
};
use super::rows::RowCache;
use crate::config::Config;
use crate::editor::{CellText, EditorState, GridChange, Layer, MAIN_GRID, Overlays};
use crate::geometry::Rect;
use crate::nvim::redraw::{CursorShape, GridId, Mode};
use crate::scrollbar::Bar;

pub type Placed = (GridId, i64, i64);

pub const WALLPAPER_FADE: Duration = Duration::from_millis(250);

// How the renderer draws, from the options. Rebuilt whole when one changes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Style {
    pub cursor: Duration,
    pub cursor_trail: f32,
    pub scroll: Duration,
    pub text_fade: Duration,
    pub float_animation: Duration,
    pub text_slide: Duration,
    pub floating_shadow: bool,
    pub backdrop: f32,
    pub wallpaper_opacity: f32,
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

// A Markdown document's instances, prepared by the renderer relative to its
// area's corner, and where it is drawn: right after grid `grid`, inside it,
// or with no grid, last of all (the preview pane). Its pictures are drawn
// between its rects and its glyphs.
pub struct DocInput<'a> {
    pub grid: Option<GridId>,
    pub rects: &'a [Instance],
    pub glyphs: &'a [Instance],
    pub area: Rect,
}

// Everything a frame is planned from.
pub struct Input<'a> {
    pub editor: &'a EditorState,
    pub overlays: &'a Overlays,
    // The grids in drawing order, with where each is placed.
    pub order: &'a [Placed],
    // What changed in the grids since the last frame, to animate.
    pub changes: Vec<GridChange>,
    // The scrollbar to highlight, by grid, and whether it is being dragged.
    pub bar_highlight: Option<(GridId, bool)>,
    // The drawn rows. A row missing from it (the atlas was full) is left out.
    pub rows: &'a RowCache,
    pub metrics: CellMetrics,
    pub screen: [f32; 2],
    pub scale: f32,
    pub background: u32,
    pub opacity: f32,
    // Pictures drawn over the grids.
    pub ui: &'a [Instance],
    // Markdown documents. A picture marker gives a document's index here.
    pub docs: &'a [DocInput<'a>],
    // The input method's text, drawn at the cursor.
    pub preedit: Option<&'a RowInstances>,
    // When the wallpaper was set, if there is one.
    pub wallpaper_since: Option<Instant>,
    pub now: Instant,
}

// What a frame draws, built again each frame. Some of it is also read after
// the frame (the cursor's cell, for the input method).
#[derive(Default)]
pub struct Drawn {
    pub instances: Vec<Instance>,
    pub segments: Vec<Segment>,
    pub cursor_quad: Option<([[f32; 2]; 4], u32)>,
    pub cursor_text: Range<u32>,
    mcursors: Vec<Instance>,
    pub ui_range: Range<u32>,
    // Input method text over the cursor.
    pub preedit_range: Range<u32>,
    // The cursor's cell: x, y, width, height.
    pub cursor_cell: Option<Rect>,
    // Drawn after everything else: the preview pane.
    pub last: Vec<Segment>,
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
        self.last.clear();
    }
}

static NO_ROW: RowInstances = RowInstances {
    bg: Vec::new(),
    fg: Vec::new(),
    default_bg: false,
};

pub struct Planner {
    pub style: Style,
    motion: Motion,
    bars: HashMap<GridId, Bar>,
    drawn: Drawn,
    // Whether the last frame left an animation running.
    animating: bool,
}

impl Planner {
    pub fn new(style: Style) -> Self {
        Self {
            style,
            motion: Motion::new(),
            bars: HashMap::new(),
            drawn: Drawn::default(),
            animating: false,
        }
    }

    pub fn animating(&self) -> bool {
        self.animating
    }

    pub fn drawn(&self) -> &Drawn {
        &self.drawn
    }

    // Stops the scrolls and the text animations.
    pub fn stop(&mut self) {
        self.motion.stop();
    }

    // Stops the scrolls, whose rows were drawn at another size.
    pub fn stop_scrolling(&mut self) {
        self.motion.scrolling.clear();
    }

    // There was no frame to draw: the changes are dropped, as there is
    // nothing on the screen to animate them from.
    pub fn skip(&mut self) {
        self.motion.stop();
        self.animating = false;
    }

    pub fn plan(&mut self, mut input: Input) -> &Drawn {
        let now = input.now;
        let state = input.editor;
        self.drawn.clear();
        self.process_changes(std::mem::take(&mut input.changes), now);
        self.motion
            .scrolling
            .retain(|id, _| state.grids.contains_key(id));
        self.bars.retain(|id, _| state.grids.contains_key(id));
        let mut scrolling = false;
        for s in self.motion.scrolling.values_mut() {
            scrolling |= s.prune(now);
        }
        let fade = self.style.text_fade;
        self.motion
            .fades
            .retain(|f| now.saturating_duration_since(f.since) < fade);
        let slide = self.style.text_slide;
        self.motion
            .slides
            .retain(|s| now.saturating_duration_since(s.since) < slide);
        let cursor_moving = self.assemble(&input);
        let ui_start = self.drawn.instances.len() as u32;
        self.drawn.instances.extend_from_slice(input.ui);
        self.drawn.instances.extend_from_slice(&self.drawn.mcursors);
        self.drawn.ui_range = ui_start..self.drawn.instances.len() as u32;
        for (i, doc) in input.docs.iter().enumerate() {
            if doc.grid.is_none() {
                push_doc(&mut self.drawn.instances, &mut self.drawn.last, i, doc);
            }
        }
        if self.place_preedit(&input) {
            self.drawn.cursor_quad = None;
            self.drawn.cursor_text = 0..0;
        }
        self.animating = scrolling
            || cursor_moving
            || !self.motion.fades.is_empty()
            || !self.motion.slides.is_empty()
            || self.motion.floats_moving
            || self.bars.values().any(|b| b.fading(now))
            || input
                .wallpaper_since
                .is_some_and(|since| now.saturating_duration_since(since) < WALLPAPER_FADE);
        for &(id, _, _) in input.order {
            self.motion.scrolling.entry(id).or_default().set_snapshot(
                state.grids[&id]
                    .rows
                    .iter()
                    .map(|row| input.rows.get(row.id).cloned().unwrap_or_default()),
            );
        }
        &self.drawn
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

    // Draws the text an input method is composing over the cursor, underlined,
    // with a bar at its caret. Returns whether there was any.
    fn place_preedit(&mut self, input: &Input) -> bool {
        let (Some(preedit), Some(out)) = (&input.overlays.preedit, input.preedit) else {
            return false;
        };
        let Some(Rect { x, y, .. }) = self.drawn.cursor_cell else {
            return false;
        };
        let (width, caret_col) = (preedit.cells.len(), preedit.caret_col);
        let m = input.metrics;
        let fg = input.editor.hl.defaults().fg;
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
            let bar = input.scale.round().max(1.0);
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

    fn open_floats(&mut self, order: &[Placed], state: &EditorState, now: Instant) {
        let eligible = decorated_floats(order, state);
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

    fn assemble(&mut self, input: &Input) -> bool {
        let (order, state, now) = (input.order, input.editor, input.now);
        let m = input.metrics;
        self.motion.floats_moving = false;
        self.open_floats(order, state, now);
        let cursor = state.cursor;
        let mut cursor_at: Option<(f32, f32, f32, Vec<Instance>)> = None;

        let is_plugin_backdrop = |id: GridId| is_plugin_backdrop(state, id);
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
        let screen = input.screen;
        let veil_quad = |alpha: f32| Instance {
            color: pack_rgba(0x000000, (alpha * 255.0).round() as u8),
            ..Instance::solid(0.0, 0.0, screen[0], screen[1], 0)
        };
        let mut veil_drawn = false;

        let shadowed: Vec<(GridId, CellRect)> = if self.style.floating_shadow {
            decorated_floats(order, state)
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
                    pictures: None,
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
                        pictures: None,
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
                .map(|r| input.rows.get(r.id).map_or(&NO_ROW, |r| &**r))
                .collect();
            if let Some(group) = shadow_groups.iter().find(|g| g[0].0 == id) {
                let blur = shadow_blur(m);
                let color = pack_rgba(0x000000, shadow_alpha(input.background));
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
                    pictures: None,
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
                    input.background,
                    input.opacity,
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
                pictures: None,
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
                    input.background,
                    input.opacity,
                    [x0, y0, x1 - x0, y1 - y0],
                );
                let start = self.drawn.instances.len() as u32;
                push_rows(&mut self.drawn.instances, ox, &placed);
                self.drawn.segments.push(Segment {
                    range: start..self.drawn.instances.len() as u32,
                    scissor: Some(scissor(x0, y0, x1 - x0, y1 - y0)),
                    replace: false,
                    pictures: None,
                });
                row_offset[top..bot].fill(offset);
            }

            let doc = (input.docs.iter().enumerate()).find(|(_, d)| d.grid == Some(id));
            if let Some((i, doc)) = doc {
                push_doc(&mut self.drawn.instances, &mut self.drawn.segments, i, doc);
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
                    hover: input.bar_highlight,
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
                    &input.overlays.marks,
                    now,
                );
            }

            // Neovim's cursor means nothing over a document.
            if id == cursor.grid
                && doc.is_none()
                && cursor.row < grid.height()
                && cursor.col < grid.width()
            {
                let text = rows[cursor.row]
                    .fg
                    .iter()
                    .map(|i| shifted(i, ox, 0.0))
                    .collect();
                cursor_at = Some((ox, oy, row_offset[cursor.row], text));
            }
        }

        // Nor under a document drawn over it, as a hover's.
        let under_doc = || {
            let at = order.iter().position(|&(id, _, _)| id == cursor.grid)?;
            let (_, top, left) = order[at];
            let (row, col) = (top + cursor.row as i64, left + cursor.col as i64);
            Some(order[at + 1..].iter().any(|&(id, r, c)| {
                let g = &state.grids[&id];
                input.docs.iter().any(|d| d.grid == Some(id))
                    && (r..r + g.height() as i64).contains(&row)
                    && (c..c + g.width() as i64).contains(&col)
            }))
        };
        let cursor_at = cursor_at.filter(|_| !state.busy && under_doc() != Some(true));
        let Some((ox, oy, dy, cursor_row_text)) = cursor_at else {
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
        for &(r, c) in &input.overlays.mcursors {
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

pub fn shadow_blur(m: CellMetrics) -> f32 {
    (m.height * 0.8).round()
}

// How far the wallpaper has faded in, from 0 to 1.
pub fn wallpaper_alpha(since: Instant, now: Instant) -> f32 {
    let t = now.saturating_duration_since(since).as_secs_f32() / WALLPAPER_FADE.as_secs_f32();
    t.min(1.0)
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
    bars: &mut HashMap<GridId, Bar>,
    ctx: BarCtx,
    id: GridId,
    [x, y, w, h]: [f32; 4],
    state: &EditorState,
    all_marks: &crate::scrollbar::Marks,
    now: Instant,
) {
    use crate::scrollbar::{mark_y, scrollable, thumb};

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
        pictures: None,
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

pub fn shifted(inst: &Instance, dx: f32, dy: f32) -> Instance {
    Instance {
        pos: [inst.pos[0] + dx, inst.pos[1] + dy],
        ..*inst
    }
}

// Draws a document over its area: its rects (the first covers the area in
// the document's background), a marker for its pictures, then its glyphs.
fn push_doc(
    instances: &mut Vec<Instance>,
    segments: &mut Vec<Segment>,
    index: usize,
    doc: &DocInput,
) {
    let Rect { x, y, w, h } = doc.area;
    let clip = Some(scissor(x, y, w, h));
    for (part, pictures) in [(doc.rects, Some(index as u32)), (doc.glyphs, None)] {
        let start = instances.len() as u32;
        instances.extend(part.iter().map(|i| shifted(i, x, y)));
        segments.push(Segment {
            range: start..instances.len() as u32,
            scissor: clip,
            replace: false,
            pictures: None,
        });
        if pictures.is_some() {
            let at = instances.len() as u32;
            segments.push(Segment {
                range: at..at,
                scissor: clip,
                replace: false,
                pictures,
            });
        }
    }
}

// A float the size of the editor that the mouse can't use, and without the
// cursor: a plugin darkening what is behind its window.
fn is_plugin_backdrop(state: &EditorState, id: GridId) -> bool {
    let size = |id: &GridId| state.grids.get(id).map(|g| (g.width(), g.height()));
    id != state.cursor.grid
        && state
            .placements
            .get(&id)
            .is_some_and(|p| !p.mouse && matches!(p.layer, Layer::Float { .. }))
        && size(&id) == size(&MAIN_GRID)
}

// The floats that get a shadow and fade in, in draw order: those the mouse
// can use, and those it can't that touch one, such as a border or title a
// plugin draws in a window of its own around the one with the text.
fn decorated_floats(order: &[Placed], state: &EditorState) -> Vec<(GridId, CellRect)> {
    let floats: Vec<(GridId, CellRect, bool)> = order
        .iter()
        .filter_map(|&(id, row, col)| {
            let p = state.placements.get(&id)?;
            if !p.shadow || !matches!(p.layer, Layer::Float { .. }) || is_plugin_backdrop(state, id)
            {
                return None;
            }
            let g = state.grids.get(&id)?;
            let rect = CellRect {
                row,
                col,
                width: g.width() as i64,
                height: g.height() as i64,
            };
            Some((id, rect, p.mouse))
        })
        .collect();
    floats
        .iter()
        .filter(|(_, rect, mouse)| *mouse || floats.iter().any(|(_, r, m)| *m && r.touches(rect)))
        .map(|&(id, rect, _)| (id, rect))
        .collect()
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
        pictures: None,
    });
}

pub fn scissor(x: f32, y: f32, w: f32, h: f32) -> [u32; 4] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nvim::redraw::{GridLineCell, RedrawEvent};
    use crate::renderer::pipeline::KIND_MASK;
    use crate::renderer::rows::RowKey;

    const FLOAT: GridId = 4;
    // The colour every cell of the float is drawn in, to find its instances.
    const FLOAT_RGB: u32 = 0x123456;

    fn rect(row: i64, col: i64, width: i64, height: i64) -> CellRect {
        CellRect {
            row,
            col,
            width,
            height,
        }
    }

    fn metrics() -> CellMetrics {
        CellMetrics {
            width: 10.0,
            height: 20.0,
            baseline: 15.0,
            underline_y: 17.0,
            strikeout_y: 10.0,
            stroke: 1.0,
            box_stroke: 1.0,
        }
    }

    fn line(grid: GridId, row: u64, text: &str) -> RedrawEvent {
        RedrawEvent::GridLine {
            grid,
            row,
            col_start: 0,
            cells: text
                .chars()
                .map(|c| GridLineCell {
                    text: c.to_string(),
                    hl_id: Some(0),
                    repeat: 1,
                })
                .collect(),
        }
    }

    // A 40x10 main grid with the cursor at `cursor`, and with `float` a
    // 20x5 float at row 3, column 10.
    fn editor(cursor: (u64, u64), float: bool) -> EditorState {
        let mut s = EditorState::default();
        let mut batch = vec![RedrawEvent::GridResize {
            grid: MAIN_GRID,
            width: 40,
            height: 10,
        }];
        batch.extend((0..10).map(|r| line(MAIN_GRID, r, "text")));
        if float {
            batch.push(RedrawEvent::GridResize {
                grid: FLOAT,
                width: 20,
                height: 5,
            });
            batch.extend((0..5).map(|r| line(FLOAT, r, "menu")));
            batch.push(RedrawEvent::WinFloatPos {
                grid: FLOAT,
                win: 0,
                row: 3,
                col: 10,
                zindex: 50,
                compindex: 1,
                mouse: true,
            });
        }
        batch.push(RedrawEvent::GridCursorGoto {
            grid: MAIN_GRID,
            row: cursor.0,
            col: cursor.1,
        });
        batch.push(RedrawEvent::Flush);
        assert!(s.apply(&batch).is_some());
        s
    }

    // Every row of the editor drawn as a background and one glyph per cell
    // of "text" or "menu", as the renderer would build them.
    fn drawn_rows(state: &EditorState) -> RowCache {
        let mut cache = RowCache::default();
        cache.start();
        for (&id, grid) in &state.grids {
            let rgb = if id == FLOAT { FLOAT_RGB } else { 0xabcdef };
            for row in &grid.rows {
                let key = RowKey {
                    rev: row.rev,
                    atlas: 0,
                    images: 0,
                    default_bg: true,
                };
                cache
                    .update(row.id, key, |out| {
                        out.bg = vec![Instance::solid(0.0, 0.0, 400.0, 20.0, rgb)];
                        out.fg = (0..4)
                            .map(|col| Instance {
                                kind: KIND_MASK,
                                ..Instance::solid(col as f32 * 10.0 + 2.0, 4.0, 6.0, 12.0, rgb)
                            })
                            .collect();
                        Ok::<_, ()>(())
                    })
                    .unwrap();
            }
        }
        cache
    }

    struct Frame {
        state: EditorState,
        overlays: Overlays,
        rows: RowCache,
        order: Vec<Placed>,
    }

    impl Frame {
        fn new(state: EditorState) -> Self {
            let rows = drawn_rows(&state);
            let order = state.draw_order();
            Self {
                state,
                overlays: Overlays::default(),
                rows,
                order,
            }
        }

        fn input(&self, changes: Vec<GridChange>, now: Instant) -> Input<'_> {
            Input {
                editor: &self.state,
                overlays: &self.overlays,
                order: &self.order,
                changes,
                bar_highlight: None,
                rows: &self.rows,
                metrics: metrics(),
                screen: [400.0, 200.0],
                scale: 1.0,
                background: 0,
                opacity: 1.0,
                ui: &[],
                docs: &[],
                preedit: None,
                wallpaper_since: None,
                now,
            }
        }
    }

    fn style() -> Style {
        Style {
            float_animation: Duration::from_millis(100),
            text_slide: Duration::from_millis(120),
            ..Style::default()
        }
    }

    // The alpha of the float's background instances.
    fn float_alpha(drawn: &Drawn) -> Vec<u32> {
        drawn
            .instances
            .iter()
            .filter(|i| {
                i.kind == KIND_SOLID && i.color & 0x00ff_ffff == pack_rgb(FLOAT_RGB) & 0x00ff_ffff
            })
            .map(|i| i.color >> 24)
            .collect()
    }

    #[test]
    fn float_fades_in_and_animation_stops() {
        let frame = Frame::new(editor((0, 0), true));
        let mut planner = Planner::new(style());
        let t0 = Instant::now();
        let alpha = float_alpha(planner.plan(frame.input(Vec::new(), t0)));
        assert_eq!(alpha.len(), 5);
        assert!(alpha.iter().all(|&a| a < 255), "{alpha:?}");
        assert!(planner.animating());

        let mid =
            float_alpha(planner.plan(frame.input(Vec::new(), t0 + Duration::from_millis(50))));
        assert!(mid.iter().all(|&a| a > alpha[0] && a < 255), "{mid:?}");

        let end = t0 + Duration::from_millis(150);
        let alpha = float_alpha(planner.plan(frame.input(Vec::new(), end)));
        assert!(alpha.iter().all(|&a| a == 255), "{alpha:?}");
        assert!(!planner.animating());
    }

    #[test]
    fn float_opening_at_the_cursor_is_not_animated() {
        // The cursor is on the row just above the float, as for a completion menu.
        let frame = Frame::new(editor((2, 10), true));
        let mut planner = Planner::new(style());
        let alpha = float_alpha(planner.plan(frame.input(Vec::new(), Instant::now())));
        assert_eq!(alpha.len(), 5);
        assert!(alpha.iter().all(|&a| a == 255), "{alpha:?}");
        assert!(!planner.animating());
    }

    #[test]
    fn slide_offset_ends_at_zero() {
        let frame = Frame::new(editor((0, 0), false));
        let row_id = frame.state.grids[&MAIN_GRID].rows[5].id;
        let mut planner = Planner::new(style());
        let first_glyph = |drawn: &Drawn| {
            drawn
                .instances
                .iter()
                .find(|i| i.kind == KIND_MASK && i.pos[1] == 5.0 * 20.0 + 4.0)
                .expect("a glyph on row 5")
                .pos
        };
        let slide = GridChange::Slide {
            row_id,
            start: 0,
            end: 4,
            shift: 2,
        };
        let t0 = Instant::now();
        let pos = first_glyph(planner.plan(frame.input(vec![slide], t0)));
        assert_eq!(pos, [2.0 - 20.0, 5.0 * 20.0 + 4.0]);
        assert!(planner.animating());

        let pos =
            first_glyph(planner.plan(frame.input(Vec::new(), t0 + Duration::from_millis(60))));
        assert!(pos[0] > -18.0 && pos[0] < 2.0, "{pos:?}");

        let end = t0 + Duration::from_millis(120);
        let pos = first_glyph(planner.plan(frame.input(Vec::new(), end)));
        assert_eq!(pos[0], 2.0);
        assert!(!planner.animating());
    }

    #[test]
    fn rows_missing_from_the_cache_are_left_out() {
        // The atlas was full: no row could be drawn. The frame is planned
        // with what there is, and nothing panics.
        let mut frame = Frame::new(editor((2, 10), true));
        frame.rows = RowCache::default();
        let mut planner = Planner::new(style());
        let drawn = planner.plan(frame.input(Vec::new(), Instant::now()));
        assert!(float_alpha(drawn).is_empty());
        assert!(drawn.cursor_cell.is_some());
        // The next frame scrolls from the snapshot of empty rows.
        let scroll = GridChange::Scroll {
            grid: MAIN_GRID,
            top: 0,
            bot: 10,
            left: 0,
            right: 40,
            rows: 2,
            animate: true,
        };
        planner.plan(frame.input(vec![scroll], Instant::now()));
    }

    #[test]
    fn a_document_is_drawn_over_its_grid_and_under_higher_floats() {
        const DOC_RGB: u32 = 0x00ff00;
        let frame = Frame::new(editor((0, 0), true));
        let rects = [Instance::solid(0.0, 0.0, 100.0, 40.0, DOC_RGB)];
        let glyphs = [Instance {
            kind: KIND_MASK,
            ..Instance::solid(5.0, 5.0, 6.0, 12.0, DOC_RGB)
        }];
        let area = Rect {
            x: 10.0,
            y: 20.0,
            w: 100.0,
            h: 40.0,
        };
        let docs = [
            DocInput {
                grid: Some(MAIN_GRID),
                rects: &rects,
                glyphs: &glyphs,
                area,
            },
            // The pane: last of all.
            DocInput {
                grid: None,
                rects: &rects,
                glyphs: &glyphs,
                area,
            },
        ];
        let mut planner = Planner::new(Style::default());
        let mut input = frame.input(Vec::new(), Instant::now());
        input.docs = &docs;
        let drawn = planner.plan(input);
        let rgb = |i: &Instance| i.color & 0x00ff_ffff;
        let segment_of = |color: u32| {
            drawn.segments.iter().position(|s| {
                (s.range.clone())
                    .any(|i| rgb(&drawn.instances[i as usize]) == pack_rgb(color) & 0x00ff_ffff)
            })
        };
        let main = segment_of(0xabcdef).unwrap();
        let doc = segment_of(DOC_RGB).unwrap();
        let float = segment_of(FLOAT_RGB).unwrap();
        assert!(main < doc && doc < float, "{main} {doc} {float}");
        // Moved to its area, and clipped to it.
        let first = &drawn.instances[drawn.segments[doc].range.start as usize];
        assert_eq!(first.pos, [10.0, 20.0]);
        assert_eq!(drawn.segments[doc].scissor, Some([10, 20, 100, 40]));
        // Its pictures go between its rects and its glyphs.
        let marker = (drawn.segments.iter())
            .position(|s| s.pictures == Some(0))
            .unwrap();
        assert!(doc < marker && marker < float);
        assert!(drawn.segments[marker].range.is_empty());
        assert_eq!(drawn.segments[marker].scissor, Some([10, 20, 100, 40]));
        // Nvim's cursor is not drawn over it.
        assert!(drawn.cursor_quad.is_none() && drawn.cursor_cell.is_none());
        // The pane's document is drawn after everything else.
        assert_eq!(drawn.last.len(), 3);
        assert_eq!(drawn.last[1].pictures, Some(1));
    }

    #[test]
    fn the_cursor_is_hidden_under_a_document_drawn_over_a_float() {
        // The float covers rows 3-7, columns 10-29 of the main grid.
        let frame = Frame::new(editor((4, 12), true));
        let rects = [Instance::solid(0.0, 0.0, 10.0, 10.0, 0x00ff00)];
        let docs = [DocInput {
            grid: Some(FLOAT),
            rects: &rects,
            glyphs: &[],
            area: Rect {
                x: 100.0,
                y: 60.0,
                w: 200.0,
                h: 100.0,
            },
        }];
        let mut planner = Planner::new(Style::default());
        let mut input = frame.input(Vec::new(), Instant::now());
        input.docs = &docs;
        let drawn = planner.plan(input);
        assert!(drawn.cursor_quad.is_none() && drawn.cursor_cell.is_none());
        // Beside it, drawn.
        let frame = Frame::new(editor((1, 12), true));
        let mut input = frame.input(Vec::new(), Instant::now());
        input.docs = &docs;
        assert!(planner.plan(input).cursor_quad.is_some());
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
    fn a_border_window_shares_the_shadow_of_its_float() {
        // A 40x10 editor with a backdrop over all of it, a border window
        // around the text window, and a float on its own away from both.
        // Only the text window takes the mouse.
        let mut s = EditorState::default();
        let mut batch = vec![RedrawEvent::GridResize {
            grid: MAIN_GRID,
            width: 40,
            height: 10,
        }];
        let floats = [
            (2, (40, 10), (0, 0), 45, false),
            (3, (20, 6), (2, 5), 49, false),
            (4, (16, 4), (3, 7), 50, true),
            (5, (4, 1), (9, 30), 50, false),
        ];
        for (grid, (width, height), (row, col), zindex, mouse) in floats {
            batch.push(RedrawEvent::GridResize {
                grid,
                width,
                height,
            });
            batch.push(RedrawEvent::WinFloatPos {
                grid,
                win: 0,
                row,
                col,
                zindex,
                compindex: grid as i64,
                mouse,
            });
        }
        batch.push(RedrawEvent::GridCursorGoto {
            grid: 4,
            row: 0,
            col: 0,
        });
        batch.push(RedrawEvent::Flush);
        assert!(s.apply(&batch).is_some());

        let ids: Vec<GridId> = decorated_floats(&s.draw_order(), &s)
            .iter()
            .map(|&(id, _)| id)
            .collect();
        assert_eq!(ids, vec![3, 4]);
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
