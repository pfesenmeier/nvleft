// Pointer routing: where a mouse press, move or wheel notch goes.
//
// A press is claimed, in order, by a scrollbar under the pointer, a link under
// a Ctrl+click (Cmd on macOS) or in a window drawn as Markdown, the preview
// panel, then nvim. The wheel zooms
// with the primary modifier held, scrolls the preview over the panel, and
// otherwise sends whole notches to nvim. `Pointer` keeps the gesture state, reads
// a `Layout` snapshot and returns `Intent`s, which App carries out.

use winit::event::{ElementState, MouseButton, MouseScrollDelta};

use crate::editor::{EditorState, Layer, MAIN_GRID};
use crate::geometry::{CellSize, Geometry, GridSize, Rect};
use crate::input::Mods;
use crate::links::Link;
use crate::markdown::layout::Document;

// What the pointer reads of the window, taken fresh for each event.
pub struct Layout<'a> {
    pub state: &'a EditorState,
    // The window's split into the grid sent to nvim and the preview panel.
    pub geometry: Geometry,
    pub multigrid: bool,
    pub panel: Panel<'a>,
    // The windows drawn as Markdown.
    pub docs: Vec<WindowDoc<'a>>,
}

// A window drawn as Markdown: its document drawn over `area` of the window,
// scrolled by `scroll` pixels.
pub struct WindowDoc<'a> {
    pub grid: u64,
    pub win: u64,
    pub area: Rect,
    pub scroll: f32,
    pub doc: &'a Document,
    // nvright scrolls it, not nvim: see `Intent::DocScroll`.
    pub own_scroll: bool,
}

// What is in the preview panel, when the geometry has one.
#[derive(Default)]
pub struct Panel<'a> {
    pub scroll: f32,
    pub text_px: f32,
    pub doc: Option<&'a Document>,
}

#[derive(Debug, PartialEq)]
pub enum Intent {
    // An nvim_input_mouse call. `grid` is 0 without multigrid.
    Mouse {
        button: &'static str,
        action: &'static str,
        modifier: String,
        grid: u64,
        row: u64,
        col: u64,
    },
    // Scroll an nvim window so that `top` is its first line.
    ScrollbarTo {
        win: u64,
        top: u64,
    },
    FollowLink {
        grid: u64,
        link: Link,
    },
    // A link of the document drawn over window `win`.
    FollowDocLink {
        win: u64,
        url: String,
    },
    // A click in the preview, in document coordinates.
    PreviewClick {
        x: f32,
        y: f32,
    },
    PreviewScroll {
        dy: f32,
    },
    // Scroll the document drawn over window `win`, which nvright scrolls
    // itself, by `rows` (up: negative).
    DocScroll {
        win: u64,
        rows: f32,
    },
    // Zoom in (positive) or out by whole steps.
    Zoom(i32),
    // The scrollbar highlight changed: see `Pointer::bar_highlight`.
    BarHighlight,
    // Show the hand cursor (over a link) or the default one.
    LinkCursor(bool),
    // Input to time for the latency report: kind and detail.
    Latency(&'static str, &'static str),
}

pub struct Pointer {
    pos: (f64, f64),
    // The nvim button held since its press went to nvim.
    pressed: Option<&'static str>,
    // The grid a multigrid press landed on, and its top-left cell on the screen.
    drag_grid: Option<(u64, i64, i64)>,
    last_cell: Option<(u64, u64)>,
    bar_hover: Option<u64>,
    bar_drag: Option<u64>,
    bar_sent: Option<u64>,
    // The press followed a link, so its release is ours too.
    link_click: bool,
    on_link: bool,
    scroll_accum: (f64, f64),
    zoom_accum: f64,
    // Columns and lines per wheel notch, from nvim's 'mousescroll'.
    wheel_lines: (f64, f64),
}

impl Default for Pointer {
    fn default() -> Self {
        Self {
            pos: (0.0, 0.0),
            pressed: None,
            drag_grid: None,
            last_cell: None,
            bar_hover: None,
            bar_drag: None,
            bar_sent: None,
            link_click: false,
            on_link: false,
            scroll_accum: (0.0, 0.0),
            zoom_accum: 0.0,
            wheel_lines: (1.0, 1.0),
        }
    }
}

fn button_name(button: MouseButton) -> Option<&'static str> {
    Some(match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        MouseButton::Back => "x1",
        MouseButton::Forward => "x2",
        MouseButton::Other(_) => return None,
    })
}

impl Pointer {
    // The scrollbar to highlight, by grid, and whether it is being dragged.
    pub fn bar_highlight(&self) -> Option<(u64, bool)> {
        self.bar_hover.map(|g| (g, self.bar_drag.is_some()))
    }

    pub fn set_wheel_lines(&mut self, cols: f64, lines: f64) {
        self.wheel_lines = (cols, lines);
    }

    // The pointer moved, without a layout to route against (no renderer yet).
    pub fn set_position(&mut self, pos: (f64, f64)) {
        self.pos = pos;
    }

    pub fn moved(&mut self, pos: (f64, f64), mods: Mods, layout: &Layout) -> Vec<Intent> {
        self.pos = pos;
        let mut out = Vec::new();
        if let Some(id) = self.bar_drag {
            self.drag_bar(id, layout, &mut out);
            return out;
        }
        if self.pressed.is_none() {
            let hover = self.bar_at(layout);
            self.set_bar_hover(hover, &mut out);
        }
        self.update_link_cursor(mods, layout, &mut out);
        if self.pressed.is_none() && self.over_panel(layout) {
            return out;
        }
        let cell = self.cell(layout);
        if cell.is_none() || cell == self.last_cell {
            return out;
        }
        self.last_cell = cell;
        match self.pressed {
            Some(button) => {
                out.push(Intent::Latency("mouse", "drag"));
                self.send(button, "drag", mods, layout, &mut out);
            }
            None => self.send("move", "", mods, layout, &mut out),
        }
        out
    }

    pub fn modifiers(&mut self, mods: Mods, layout: &Layout) -> Vec<Intent> {
        let mut out = Vec::new();
        self.update_link_cursor(mods, layout, &mut out);
        out
    }

    pub fn button(
        &mut self,
        state: ElementState,
        button: MouseButton,
        mods: Mods,
        layout: &Layout,
    ) -> Vec<Intent> {
        let mut out = Vec::new();
        let Some(name) = button_name(button) else {
            return out;
        };
        if button == MouseButton::Left {
            match state {
                ElementState::Pressed if self.pressed.is_none() => {
                    if let Some(id) = self.bar_at(layout) {
                        self.bar_drag = Some(id);
                        self.bar_sent = None;
                        // Hovering again tells the renderer the bar is now dragged.
                        self.bar_hover = None;
                        self.set_bar_hover(Some(id), &mut out);
                        self.drag_bar(id, layout, &mut out);
                        return out;
                    }
                    if mods.primary()
                        && !self.over_panel(layout)
                        && let Some((grid, link)) = self.link_at(layout)
                    {
                        self.link_click = true;
                        out.push(Intent::FollowLink { grid, link });
                        return out;
                    }
                    if !self.over_panel(layout)
                        && let Some((win, url)) = self.doc_link_at(layout)
                    {
                        self.link_click = true;
                        out.push(Intent::FollowDocLink { win, url });
                        return out;
                    }
                }
                ElementState::Released if self.link_click => {
                    self.link_click = false;
                    return out;
                }
                ElementState::Released if self.bar_drag.is_some() => {
                    self.bar_drag = None;
                    // Always tell the renderer: the bar it shows is no longer dragged.
                    self.bar_hover = self.bar_at(layout);
                    out.push(Intent::BarHighlight);
                    return out;
                }
                _ => {}
            }
        }
        match state {
            ElementState::Pressed if self.over_panel(layout) => {
                if button == MouseButton::Left
                    && let Some((x, y)) = self.preview_point(layout)
                    && layout.panel.doc.is_some()
                {
                    out.push(Intent::PreviewClick { x, y });
                }
            }
            ElementState::Released if self.pressed != Some(name) && self.over_panel(layout) => {}
            ElementState::Pressed => {
                out.push(Intent::Latency("mouse", name));
                self.pressed = Some(name);
                self.last_cell = self.cell(layout);
                self.send(name, "press", mods, layout, &mut out);
            }
            ElementState::Released => {
                self.send(name, "release", mods, layout, &mut out);
                if self.pressed == Some(name) {
                    self.pressed = None;
                }
            }
        }
        out
    }

    pub fn wheel(&mut self, delta: MouseScrollDelta, mods: Mods, layout: &Layout) -> Vec<Intent> {
        let mut out = Vec::new();
        if mods.primary() && !mods.alt {
            self.zoom_accum += match delta {
                MouseScrollDelta::LineDelta(_, y) => y as f64,
                MouseScrollDelta::PixelDelta(p) => p.y / 100.0,
            };
            let steps = self.zoom_accum.trunc();
            self.zoom_accum -= steps;
            if steps != 0.0 {
                out.push(Intent::Zoom(steps as i32));
            }
            return out;
        }
        if self.over_panel(layout) {
            let step = layout.panel.text_px * 1.5;
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => -y * 3.0 * step,
                MouseScrollDelta::PixelDelta(p) => -p.y as f32,
            };
            out.push(Intent::PreviewScroll { dy });
            return out;
        }
        let CellSize {
            width: cell_w,
            height: cell_h,
        } = layout.geometry.cell;
        if let Some(doc) = self.doc_under(layout).filter(|d| d.own_scroll) {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, y) => -y * self.wheel_lines.1 as f32,
                MouseScrollDelta::PixelDelta(p) => -p.y as f32 / cell_h,
            };
            if rows != 0.0 {
                out.push(Intent::DocScroll { win: doc.win, rows });
            }
            return out;
        }
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => {
                (x as f64 * self.wheel_lines.0, y as f64 * self.wheel_lines.1)
            }
            MouseScrollDelta::PixelDelta(p) => (p.x / cell_w as f64, p.y / cell_h as f64),
        };
        self.scroll_accum.0 += dx;
        self.scroll_accum.1 += dy;
        let cols = self.scroll_accum.0.trunc();
        let lines = self.scroll_accum.1.trunc();
        self.scroll_accum.0 -= cols;
        self.scroll_accum.1 -= lines;
        if lines != 0.0 || cols != 0.0 {
            out.push(Intent::Latency(
                "wheel",
                if lines < 0.0 { "down" } else { "up" },
            ));
        }
        for _ in 0..lines.abs() as u32 {
            self.send(
                "wheel",
                if lines > 0.0 { "up" } else { "down" },
                mods,
                layout,
                &mut out,
            );
        }
        for _ in 0..cols.abs() as u32 {
            self.send(
                "wheel",
                if cols > 0.0 { "left" } else { "right" },
                mods,
                layout,
                &mut out,
            );
        }
        out
    }

    fn cell(&self, layout: &Layout) -> Option<(u64, u64)> {
        let CellSize {
            width: cell_w,
            height: cell_h,
        } = layout.geometry.cell;
        let GridSize { cols, rows } = layout.geometry.grid_size();
        let col = (self.pos.0 / cell_w as f64).max(0.0) as u64;
        let row = (self.pos.1 / cell_h as f64).max(0.0) as u64;
        Some((
            row.min(rows.saturating_sub(1)),
            col.min(cols.saturating_sub(1)),
        ))
    }

    fn send(
        &mut self,
        button: &'static str,
        action: &'static str,
        mods: Mods,
        layout: &Layout,
        out: &mut Vec<Intent>,
    ) {
        let Some((row, col)) = self.cell(layout) else {
            return;
        };
        let (row, col) = (row as i64, col as i64);
        let (grid, row, col) = if !layout.multigrid {
            (0, row, col)
        } else if let (Some(_), "drag" | "release", Some((grid, top, left))) =
            (self.pressed, action, self.drag_grid)
        {
            // A drag stays on the grid it started on, even outside it.
            (grid, row - top, col - left)
        } else {
            let Some((grid, r, c)) = layout.state.grid_at(row, col) else {
                return;
            };
            if action == "press" {
                self.drag_grid = Some((grid, row - r, col - c));
            }
            (grid, r, c)
        };
        out.push(Intent::Mouse {
            button,
            action,
            modifier: mods.mouse(),
            grid,
            row: row.max(0) as u64,
            col: col.max(0) as u64,
        });
    }

    fn over_panel(&self, layout: &Layout) -> bool {
        layout
            .geometry
            .panel_rect()
            .is_some_and(|r| self.pos.0 >= r.x as f64)
    }

    fn preview_point(&self, layout: &Layout) -> Option<(f32, f32)> {
        let panel = layout.geometry.panel_rect()?;
        let (x, y) = (self.pos.0 as f32 - panel.x, self.pos.1 as f32 - panel.y);
        if x < 0.0 || y < 0.0 || x >= panel.w || y >= panel.h {
            return None;
        }
        Some((x, y + layout.panel.scroll))
    }

    // The right edge, top and height of a window grid, in pixels.
    fn window_rect(layout: &Layout, id: u64) -> Option<(f64, f64, f64)> {
        let CellSize {
            width: cw,
            height: ch,
        } = layout.geometry.cell;
        let p = layout.state.placements.get(&id)?;
        let g = layout.state.grids.get(&id)?;
        Some((
            (p.col as f64 + g.width() as f64) * cw as f64,
            p.row as f64 * ch as f64,
            g.height() as f64 * ch as f64,
        ))
    }

    // The window whose scrollbar is under the pointer.
    fn bar_at(&self, layout: &Layout) -> Option<u64> {
        let zone = (layout.geometry.bar_width() * 2.0).max(10.0) as f64;
        let (row, col) = self.cell(layout)?;
        let (id, _, _) = layout.state.grid_at(row as i64, col as i64)?;
        let p = layout.state.placements.get(&id)?;
        if p.layer != Layer::Window || id == MAIN_GRID {
            return None;
        }
        if !crate::scrollbar::scrollable(layout.state.viewports.get(&id)?) {
            return None;
        }
        let (x1, _, _) = Self::window_rect(layout, id)?;
        (self.pos.0 >= x1 - zone && self.pos.0 < x1).then_some(id)
    }

    fn set_bar_hover(&mut self, hover: Option<u64>, out: &mut Vec<Intent>) {
        if hover == self.bar_hover {
            return;
        }
        self.bar_hover = hover;
        out.push(Intent::BarHighlight);
    }

    fn drag_bar(&mut self, id: u64, layout: &Layout, out: &mut Vec<Intent>) {
        let (Some((_, y, h)), Some(view)) = (
            Self::window_rect(layout, id),
            layout.state.viewports.get(&id),
        ) else {
            return;
        };
        let frac = ((self.pos.1 - y) / h.max(1.0)) as f32;
        let top = crate::scrollbar::top_at(view, frac);
        if self.bar_sent == Some(top) {
            return;
        }
        self.bar_sent = Some(top);
        log::debug!("scrollbar: win {} to line {top} ({frac:.2})", view.win);
        out.push(Intent::ScrollbarTo { win: view.win, top });
    }

    fn link_at(&self, layout: &Layout) -> Option<(u64, Link)> {
        let (row, col) = self.cell(layout)?;
        let (grid, r, c) = layout.state.grid_at(row as i64, col as i64)?;
        let cells = layout
            .state
            .grids
            .get(&grid)?
            .row_cells(r as usize, &layout.state.text);
        Some((grid, crate::links::at(&cells, c as usize)?))
    }

    // The link under the pointer in a window drawn as Markdown, if that
    // window is the one drawn on top there.
    fn doc_link_at(&self, layout: &Layout) -> Option<(u64, String)> {
        let doc = self.doc_under(layout)?;
        let (x, y) = (
            self.pos.0 as f32 - doc.area.x,
            self.pos.1 as f32 - doc.area.y,
        );
        if x < 0.0 || y < 0.0 || x >= doc.area.w || y >= doc.area.h {
            return None;
        }
        let url = doc.doc.link_at(x, y + doc.scroll)?;
        Some((doc.win, url.to_string()))
    }

    // The window drawn as Markdown under the pointer, if it is the one drawn
    // on top there.
    fn doc_under<'l>(&self, layout: &'l Layout) -> Option<&'l WindowDoc<'l>> {
        if layout.docs.is_empty() {
            return None;
        }
        let (row, col) = self.cell(layout)?;
        let (row, col) = (row as i64, col as i64);
        let state = layout.state;
        // Whatever the pointer takes, a float that does not.
        let (top, ..) = state.draw_order().into_iter().rev().find(|&(id, r, c)| {
            let grid = &state.grids[&id];
            row >= r && col >= c && row < r + grid.height() as i64 && col < c + grid.width() as i64
        })?;
        layout.docs.iter().find(|d| d.grid == top)
    }

    fn update_link_cursor(&mut self, mods: Mods, layout: &Layout, out: &mut Vec<Intent>) {
        let on_link = self.pressed.is_none()
            && if self.over_panel(layout) {
                self.preview_point(layout).is_some_and(|(x, y)| {
                    layout
                        .panel
                        .doc
                        .is_some_and(|doc| doc.link_at(x, y).is_some())
                })
            } else {
                (mods.primary() && self.link_at(layout).is_some())
                    || self.doc_link_at(layout).is_some()
            };
        if on_link != self.on_link {
            self.on_link = on_link;
            out.push(Intent::LinkCursor(on_link));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nvim::redraw::{GridLineCell, RedrawEvent, Viewport};
    use winit::dpi::PhysicalPosition;

    const CELL: (f32, f32) = (10.0, 20.0);

    fn line(grid: u64, row: u64, text: &str) -> RedrawEvent {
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

    fn resize(grid: u64, width: u64, height: u64) -> RedrawEvent {
        RedrawEvent::GridResize {
            grid,
            width,
            height,
        }
    }

    fn win_pos(grid: u64, row: u64, col: u64, width: u64, height: u64) -> RedrawEvent {
        RedrawEvent::WinPos {
            grid,
            win: 0,
            row,
            col,
            width,
            height,
        }
    }

    // A 40x10 screen split in two windows side by side: grid 2 in columns
    // 0-19 and grid 3 in columns 20-39, each 10 rows. Grid 2 scrolls.
    fn split() -> EditorState {
        let mut s = EditorState::default();
        s.apply(&[
            resize(1, 40, 10),
            resize(2, 20, 10),
            resize(3, 20, 10),
            win_pos(2, 0, 0, 20, 10),
            win_pos(3, 0, 20, 20, 10),
            RedrawEvent::WinViewport {
                grid: 2,
                scroll_delta: 0,
                view: Viewport {
                    win: 1000,
                    top: 0,
                    bot: 10,
                    lines: 100,
                },
            },
            RedrawEvent::Flush,
        ]);
        s
    }

    fn layout(state: &EditorState, multigrid: bool) -> Layout<'_> {
        Layout {
            state,
            geometry: grid(40, 10),
            multigrid,
            panel: Panel::default(),
            docs: Vec::new(),
        }
    }

    // A window of `cols` by `rows` cells, without the preview.
    fn grid(cols: u32, rows: u32) -> Geometry {
        Geometry {
            surface: (cols * CELL.0 as u32, rows * CELL.1 as u32),
            cell: CellSize {
                width: CELL.0,
                height: CELL.1,
            },
            panel: 0.0,
        }
    }

    // The pixel at the centre of a screen cell.
    fn at(row: u64, col: u64) -> (f64, f64) {
        (
            (col as f64 + 0.5) * CELL.0 as f64,
            (row as f64 + 0.5) * CELL.1 as f64,
        )
    }

    fn mice(intents: &[Intent]) -> Vec<(&'static str, &'static str, u64, u64, u64)> {
        intents
            .iter()
            .filter_map(|i| match i {
                Intent::Mouse {
                    button,
                    action,
                    grid,
                    row,
                    col,
                    ..
                } => Some((*button, *action, *grid, *row, *col)),
                _ => None,
            })
            .collect()
    }

    fn no_mods() -> Mods {
        Mods::default()
    }

    fn primary() -> Mods {
        Mods {
            ctrl: !cfg!(target_os = "macos"),
            logo: cfg!(target_os = "macos"),
            ..Mods::default()
        }
    }

    #[test]
    fn a_drag_that_starts_on_the_scrollbar_never_sends_nvim_input() {
        let s = split();
        let l = layout(&s, true);
        let mut p = Pointer::default();
        // The right edge of grid 2 is at x = 200; the bar zone is 10 px wide.
        p.moved((195.0, 10.0), no_mods(), &l);
        let mut all = p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        assert_eq!(p.bar_highlight(), Some((2, true)));
        for y in [50.0, 100.0, 199.0] {
            all.extend(p.moved((150.0, y), no_mods(), &l));
        }
        all.extend(p.button(ElementState::Released, MouseButton::Left, no_mods(), &l));
        assert_eq!(mice(&all), []);
        let tops: Vec<u64> = all
            .iter()
            .filter_map(|i| match i {
                Intent::ScrollbarTo { win: 1000, top } => Some(*top),
                _ => None,
            })
            .collect();
        assert!(tops.len() >= 3, "{all:?}");
        assert!(tops.windows(2).all(|w| w[0] < w[1]), "{tops:?}");
        // Released away from the bar, nothing is highlighted.
        assert_eq!(all.last(), Some(&Intent::BarHighlight));
        assert_eq!(p.bar_highlight(), None);
    }

    #[test]
    fn hovering_the_scrollbar_highlights_it_once() {
        let s = split();
        let l = layout(&s, true);
        let mut p = Pointer::default();
        assert_eq!(
            p.moved((195.0, 10.0), no_mods(), &l)[0],
            Intent::BarHighlight
        );
        assert_eq!(p.bar_highlight(), Some((2, false)));
        let again = p.moved((196.0, 10.0), no_mods(), &l);
        assert!(!again.contains(&Intent::BarHighlight));
        // Grid 3 has no viewport, so no scrollbar either.
        assert!(
            p.moved(at(0, 39), no_mods(), &l)
                .contains(&Intent::BarHighlight)
        );
        assert_eq!(p.bar_highlight(), None);
    }

    #[test]
    fn wheel_fractions_add_up_to_a_whole_notch() {
        let s = split();
        let l = layout(&s, false);
        let mut p = Pointer::default();
        p.set_position(at(2, 3));
        let pixels = |y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, y));
        // Each event is a quarter of a 20 px line.
        for _ in 0..3 {
            assert_eq!(p.wheel(pixels(5.0), no_mods(), &l), []);
        }
        let notch = p.wheel(pixels(5.0), no_mods(), &l);
        assert_eq!(mice(&notch), [("wheel", "up", 0, 2, 3)]);
        assert_eq!(notch[0], Intent::Latency("wheel", "up"));
        // 'mousescroll' sets the lines per notch.
        p.set_wheel_lines(6.0, 3.0);
        let down = p.wheel(MouseScrollDelta::LineDelta(0.0, -1.0), no_mods(), &l);
        assert_eq!(mice(&down).len(), 3);
        assert!(mice(&down).iter().all(|m| m.1 == "down"));
    }

    #[test]
    fn primary_wheel_zooms_by_whole_steps() {
        let s = split();
        let l = layout(&s, false);
        let mut p = Pointer::default();
        assert_eq!(
            p.wheel(MouseScrollDelta::LineDelta(0.0, 0.5), primary(), &l),
            []
        );
        assert_eq!(
            p.wheel(MouseScrollDelta::LineDelta(0.0, 0.5), primary(), &l),
            [Intent::Zoom(1)]
        );
        assert_eq!(
            p.wheel(MouseScrollDelta::LineDelta(0.0, -2.0), primary(), &l),
            [Intent::Zoom(-2)]
        );
    }

    #[test]
    fn a_multigrid_drag_that_leaves_its_grid_keeps_the_offset_it_started_with() {
        let s = split();
        let l = layout(&s, true);
        let mut p = Pointer::default();
        p.set_position(at(4, 15));
        let press = p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        assert_eq!(mice(&press), [("left", "press", 2, 4, 15)]);
        // Into grid 3, which starts at column 20.
        let drag = p.moved(at(5, 25), no_mods(), &l);
        assert_eq!(mice(&drag), [("left", "drag", 2, 5, 25)]);
        assert!(drag.contains(&Intent::Latency("mouse", "drag")));
        let release = p.button(ElementState::Released, MouseButton::Left, no_mods(), &l);
        assert_eq!(mice(&release), [("left", "release", 2, 5, 25)]);
        // Once released, moves go to the grid under the pointer.
        let mv = p.moved(at(6, 25), no_mods(), &l);
        assert_eq!(mice(&mv), [("move", "", 3, 6, 5)]);
    }

    #[test]
    fn moves_within_a_cell_are_sent_once() {
        let s = split();
        let l = layout(&s, false);
        let mut p = Pointer::default();
        assert_eq!(
            mice(&p.moved((1.0, 1.0), no_mods(), &l)),
            [("move", "", 0, 0, 0)]
        );
        assert_eq!(mice(&p.moved((9.0, 19.0), no_mods(), &l)), []);
    }

    #[test]
    fn primary_click_on_a_url_follows_it_instead_of_clicking() {
        let mut s = EditorState::default();
        s.apply(&[
            resize(1, 40, 2),
            line(1, 0, "see https://example.com now"),
            RedrawEvent::Flush,
        ]);
        let l = Layout {
            geometry: grid(40, 2),
            ..layout(&s, false)
        };
        let mut p = Pointer::default();
        let hover = p.moved(at(0, 8), primary(), &l);
        assert!(hover.contains(&Intent::LinkCursor(true)), "{hover:?}");
        let mut all = p.button(ElementState::Pressed, MouseButton::Left, primary(), &l);
        assert!(matches!(
            &all[..],
            [Intent::FollowLink { grid: 1, link: Link::Url(u) }] if u == "https://example.com"
        ));
        all.extend(p.button(ElementState::Released, MouseButton::Left, primary(), &l));
        assert_eq!(mice(&all), []);
        // Letting go of the modifier puts the arrow back.
        assert_eq!(p.modifiers(no_mods(), &l), [Intent::LinkCursor(false)]);
        // Without it, the same click goes to nvim.
        let plain = p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        assert_eq!(mice(&plain), [("left", "press", 0, 0, 8)]);
    }

    #[test]
    fn the_preview_panel_takes_clicks_and_the_wheel() {
        let s = split();
        // 30 columns for nvim, and the panel from x = 300.
        let l = Layout {
            geometry: Geometry {
                panel: 0.25,
                ..grid(40, 10)
            },
            panel: Panel {
                scroll: 50.0,
                text_px: 10.0,
                doc: None,
            },
            ..layout(&s, false)
        };
        let panel = crate::geometry::Rect {
            x: 300.0,
            y: 0.0,
            w: 100.0,
            h: 200.0,
        };
        assert_eq!(l.geometry.panel_rect(), Some(panel));
        let mut p = Pointer::default();
        // Moves over the panel don't reach nvim.
        assert_eq!(mice(&p.moved((350.0, 20.0), no_mods(), &l)), []);
        // Without a document there is nothing to click.
        assert_eq!(
            p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l),
            []
        );
        assert_eq!(
            p.button(ElementState::Released, MouseButton::Left, no_mods(), &l),
            []
        );
        assert_eq!(
            p.wheel(MouseScrollDelta::LineDelta(0.0, -1.0), no_mods(), &l),
            [Intent::PreviewScroll { dy: 45.0 }]
        );
        // A drag that started in the editor still reaches nvim over the panel.
        p.set_position(at(1, 1));
        p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        let drag = p.moved((350.0, 30.0), no_mods(), &l);
        // It stops at nvim's last column, the one left of the panel.
        assert_eq!(mice(&drag), [("left", "drag", 0, 1, 29)]);
        let release = p.button(ElementState::Released, MouseButton::Left, no_mods(), &l);
        assert_eq!(mice(&release), [("left", "release", 0, 1, 29)]);
    }

    #[test]
    fn a_click_on_a_link_in_a_markdown_window_follows_it() {
        use crate::markdown::layout::Link as DocLink;
        let s = split();
        let doc = Document {
            links: vec![DocLink {
                x: 0.0,
                y: 40.0,
                w: 50.0,
                h: 20.0,
                url: "https://example.com".into(),
            }],
            ..Document::default()
        };
        // Grid 2 is the left half; its document starts a cell in, scrolled
        // by 20 pixels: the link is on screen row 2.
        let l = Layout {
            docs: vec![WindowDoc {
                grid: 2,
                win: 1000,
                area: Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 300.0,
                    h: 160.0,
                },
                scroll: 20.0,
                doc: &doc,
                own_scroll: false,
            }],
            ..layout(&s, true)
        };
        let mut p = Pointer::default();
        let moved = p.moved(at(2, 2), no_mods(), &l);
        assert!(moved.contains(&Intent::LinkCursor(true)), "{moved:?}");
        let out = p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        assert_eq!(
            out,
            [Intent::FollowDocLink {
                win: 1000,
                url: "https://example.com".into()
            }]
        );
        // Its release is not nvim's either.
        assert!(
            p.button(ElementState::Released, MouseButton::Left, no_mods(), &l)
                .is_empty()
        );
        // Elsewhere in the window, a click goes to nvim.
        p.moved(at(5, 5), no_mods(), &l);
        let out = p.button(ElementState::Pressed, MouseButton::Left, no_mods(), &l);
        assert!(!mice(&out).is_empty(), "{out:?}");
    }
}
