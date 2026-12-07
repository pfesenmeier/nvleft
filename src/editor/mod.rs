mod grid;
mod highlight;

use std::collections::HashMap;

pub use grid::{Cell, CellText, Grid, Row, TextInterner, current_rev};
pub use highlight::HlTable;

use crate::nvim::redraw::{GridId, Mode, ModeInfo, RedrawEvent, Viewport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridChange {
    Scroll {
        grid: GridId,
        top: usize,
        bot: usize,
        left: usize,
        right: usize,
        rows: i64,
        animate: bool,
    },
    Reset {
        grid: GridId,
    },
    Typed {
        row_id: u64,
        start: usize,
        end: usize,
    },
    Slide {
        row_id: u64,
        start: usize,
        end: usize,
        shift: i64,
    },
}

const MAX_TYPED: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub grid: GridId,
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Window,
    Float { zindex: i64, compindex: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    // The window's handle, 0 for the message grid.
    pub win: u64,
    pub row: i64,
    pub col: i64,
    pub layer: Layer,
    pub hidden: bool,
    pub mouse: bool,
    pub shadow: bool,
}

pub const MAIN_GRID: GridId = 1;

// Text an input method is composing, drawn at the cursor until it is committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preedit {
    pub text: String,
    // Byte offset of the input method's caret in `text`.
    pub caret: Option<usize>,
    // `text` as grid cells, a wide character taking two.
    pub cells: Vec<Cell>,
    // The cell the caret is before, if the input method shows one.
    pub caret_col: Option<usize>,
}

impl Preedit {
    // None for empty text, which means there is nothing being composed.
    pub fn new(text: String, caret: Option<usize>, interner: &mut TextInterner) -> Option<Self> {
        use unicode_segmentation::UnicodeSegmentation;
        use unicode_width::UnicodeWidthStr;

        if text.is_empty() {
            return None;
        }
        let mut cells = Vec::new();
        let mut caret_col = None;
        for (byte, grapheme) in text.grapheme_indices(true) {
            if caret == Some(byte) {
                caret_col = Some(cells.len());
            }
            cells.push(Cell {
                text: interner.intern(grapheme),
                hl: 0,
            });
            if grapheme.width() > 1 {
                cells.push(Cell {
                    text: CellText::EMPTY,
                    hl: 0,
                });
            }
        }
        if caret == Some(text.len()) {
            caret_col = Some(cells.len());
        }
        Some(Self {
            text,
            caret,
            cells,
            caret_col,
        })
    }
}

// What the GUI draws over the grids that Neovim didn't send as grid content:
// from the input method and from the nvim-side extensions.
#[derive(Debug, Default)]
pub struct Overlays {
    pub preedit: Option<Preedit>,
    // Extra cursors from the multicursor extension, 1-based (row, col) on the screen.
    pub mcursors: Vec<(u32, u32)>,
    pub marks: crate::scrollbar::Marks,
}

// What happened in the grids since the last flush, for whoever shows them.
#[derive(Debug, Default, PartialEq)]
pub struct Flushed {
    // Scrolls and edits for the renderer to animate.
    pub changes: Vec<GridChange>,
    // A new window title, if Neovim set one.
    pub title: Option<String>,
    // Neovim rang the bell.
    pub bell: bool,
}

// Neovim's UI state, as the `ui` protocol's redraw events have described it.
#[derive(Debug, Default)]
pub struct EditorState {
    pub grids: HashMap<GridId, Grid>,
    pub placements: HashMap<GridId, Placement>,
    pub hl: HlTable,
    pub text: TextInterner,
    pub cursor: Cursor,
    pub modes: Vec<ModeInfo>,
    pub mode_idx: usize,
    pub mode: Mode,
    pub busy: bool,
    pub guifont: Option<String>,
    pub linespace: i64,
    pub viewports: HashMap<GridId, Viewport>,
    // Gathered from the events since the last flush, handed out at the flush.
    pending: Flushed,
    changed_cells: Vec<(u64, usize)>,
    flushed_cursor: Cursor,
    flushed_row: Option<(u64, Vec<Cell>)>,
}

impl EditorState {
    // Applies a batch of redraw events. At a flush, returns what changed since
    // the last one.
    pub fn apply(&mut self, batch: &[RedrawEvent]) -> Option<Flushed> {
        let mut flushed = false;
        let mut viewport_scrolled = false;
        let first_change = self.pending.changes.len();
        for event in batch {
            match event {
                RedrawEvent::GridResize {
                    grid,
                    width,
                    height,
                } => {
                    let (w, h) = (*width as usize, *height as usize);
                    self.pending.changes.push(GridChange::Reset { grid: *grid });
                    self.grids
                        .entry(*grid)
                        .and_modify(|g| g.resize(w, h))
                        .or_insert_with(|| Grid::new(w, h));
                }
                RedrawEvent::GridLine {
                    grid,
                    row,
                    col_start,
                    cells,
                } => {
                    if let Some(g) = Self::grid_mut(&mut self.grids, *grid, "grid_line") {
                        g.line(
                            *row as usize,
                            *col_start as usize,
                            cells,
                            &mut self.text,
                            &mut self.changed_cells,
                        );
                    }
                }
                RedrawEvent::GridScroll {
                    grid,
                    top,
                    bot,
                    left,
                    right,
                    rows,
                } => {
                    // dbg!(grid, top, bot, rows);
                    self.pending.changes.push(GridChange::Scroll {
                        grid: *grid,
                        top: *top as usize,
                        bot: *bot as usize,
                        left: *left as usize,
                        right: *right as usize,
                        rows: *rows,
                        animate: false,
                    });
                    if let Some(g) = Self::grid_mut(&mut self.grids, *grid, "grid_scroll") {
                        g.scroll(
                            *top as usize,
                            *bot as usize,
                            *left as usize,
                            *right as usize,
                            *rows,
                        );
                    }
                }
                RedrawEvent::GridClear { grid } => {
                    self.pending.changes.push(GridChange::Reset { grid: *grid });
                    if let Some(g) = Self::grid_mut(&mut self.grids, *grid, "grid_clear") {
                        g.clear();
                    }
                }
                RedrawEvent::GridDestroy { grid } => {
                    self.pending.changes.push(GridChange::Reset { grid: *grid });
                    self.grids.remove(grid);
                    self.placements.remove(grid);
                    self.viewports.remove(grid);
                }
                RedrawEvent::WinPos {
                    grid,
                    win,
                    row,
                    col,
                    ..
                } => {
                    let at = (*row as i64, *col as i64);
                    self.place(*grid, *win, at, Layer::Window, true, false);
                }
                RedrawEvent::WinFloatPos {
                    grid,
                    win,
                    row,
                    col,
                    zindex,
                    compindex,
                    mouse,
                } => {
                    let layer = Layer::Float {
                        zindex: *zindex,
                        compindex: *compindex,
                    };
                    self.place(*grid, *win, (*row, *col), layer, *mouse, true);
                }
                RedrawEvent::MsgSetPos {
                    grid,
                    row,
                    zindex,
                    compindex,
                } => {
                    let layer = Layer::Float {
                        zindex: *zindex,
                        compindex: *compindex,
                    };
                    self.place(*grid, 0, (*row as i64, 0), layer, true, false);
                }
                RedrawEvent::WinHide { grid } => {
                    if let Some(p) = self.placements.get_mut(grid) {
                        p.hidden = true;
                    }
                }
                RedrawEvent::WinClose { grid } => {
                    self.placements.remove(grid);
                    self.viewports.remove(grid);
                }
                RedrawEvent::GridCursorGoto { grid, row, col } => {
                    self.cursor = Cursor {
                        grid: *grid,
                        row: *row as usize,
                        col: *col as usize,
                    };
                }
                RedrawEvent::HlAttrDefine { id, attr } => {
                    if self.hl.define(*id, attr.clone()) {
                        self.touch_all();
                    }
                }
                RedrawEvent::DefaultColorsSet { fg, bg, sp } => {
                    self.hl.set_defaults(*fg, *bg, *sp);
                    self.touch_all();
                }
                RedrawEvent::ModeInfoSet { modes, .. } => self.modes = modes.clone(),
                RedrawEvent::ModeChange { mode, mode_idx } => {
                    self.mode_idx = *mode_idx;
                    self.mode.clone_from(mode);
                }
                RedrawEvent::BusyStart => self.busy = true,
                RedrawEvent::BusyStop => self.busy = false,
                RedrawEvent::GuiFont(font) => {
                    self.guifont = (!font.is_empty()).then(|| font.clone())
                }
                RedrawEvent::LineSpace(px) => self.linespace = *px,
                RedrawEvent::SetTitle(title) => self.pending.title = Some(title.clone()),
                RedrawEvent::Bell => self.pending.bell = true,
                RedrawEvent::WinViewport {
                    grid,
                    scroll_delta,
                    view,
                } => {
                    viewport_scrolled |= *scroll_delta != 0;
                    self.viewports.insert(*grid, *view);
                }
                RedrawEvent::Flush => {
                    flushed = true;
                    self.detect_edits();
                }
                RedrawEvent::Restart(_) | RedrawEvent::Connect(_) | RedrawEvent::Unhandled(_) => {}
            }
        }
        if viewport_scrolled {
            for change in &mut self.pending.changes[first_change..] {
                if let GridChange::Scroll { animate, .. } = change {
                    *animate = true;
                }
            }
        }
        flushed.then(|| std::mem::take(&mut self.pending))
    }

    fn detect_edits(&mut self) {
        let (prev, cur) = (self.flushed_cursor, self.cursor);
        self.flushed_cursor = cur;
        let mut changed = std::mem::take(&mut self.changed_cells);
        let old = self.flushed_row.take();
        let Some(row) = self.grids.get(&cur.grid).and_then(|g| g.rows.get(cur.row)) else {
            return;
        };
        let same_row = prev.grid == cur.grid && prev.row == cur.row;
        if same_row && cur.col > prev.col && cur.col - prev.col <= MAX_TYPED {
            let cols = changed
                .iter()
                .filter(|&&(id, col)| id == row.id && (prev.col..cur.col).contains(&col))
                .map(|&(_, col)| col);
            if let (Some(first), Some(last)) = (cols.clone().min(), cols.max()) {
                self.pending.changes.push(GridChange::Typed {
                    row_id: row.id,
                    start: first,
                    end: last + 1,
                });
            }
        }
        if same_row
            && changed.iter().any(|&(id, _)| id == row.id)
            && cur.col != prev.col
            && cur.col.abs_diff(prev.col) <= MAX_TYPED
            && let Some((old_id, old_cells)) = &old
            && *old_id == row.id
        {
            let len = old_cells[prev.col.min(old_cells.len())..]
                .iter()
                .zip(&row.cells[cur.col.min(row.cells.len())..])
                .take_while(|(a, b)| a.text == b.text)
                .count();
            let tail = &row.cells[cur.col..cur.col + len];
            let len = tail
                .iter()
                .rposition(|c| c.text != CellText::SPACE)
                .map_or(0, |last| last + 1);
            if len > 0 {
                self.pending.changes.push(GridChange::Slide {
                    row_id: row.id,
                    start: cur.col,
                    end: cur.col + len,
                    shift: cur.col as i64 - prev.col as i64,
                });
            }
        }
        self.flushed_row = Some((row.id, row.cells.clone()));
        changed.clear();
        self.changed_cells = changed;
    }

    fn place(
        &mut self,
        grid: GridId,
        win: u64,
        (row, col): (i64, i64),
        layer: Layer,
        mouse: bool,
        shadow: bool,
    ) {
        let placement = Placement {
            win,
            row,
            col,
            layer,
            hidden: false,
            mouse,
            shadow,
        };
        if self.placements.insert(grid, placement) != Some(placement) {
            self.pending.changes.push(GridChange::Reset { grid });
        }
    }

    pub fn draw_order(&self) -> Vec<(GridId, i64, i64)> {
        let mut order = Vec::with_capacity(self.placements.len() + 1);
        if self.grids.contains_key(&MAIN_GRID) {
            order.push((MAIN_GRID, 0, 0));
        }
        let mut layered: Vec<(GridId, &Placement)> = self
            .placements
            .iter()
            .filter(|(id, p)| !p.hidden && **id != MAIN_GRID && self.grids.contains_key(id))
            .map(|(id, p)| (*id, p))
            .collect();
        layered.sort_by_key(|(id, p)| match p.layer {
            Layer::Window => (0, i64::MIN, i64::MIN, *id),
            Layer::Float { zindex, compindex } => (1, zindex, compindex, *id),
        });
        order.extend(layered.into_iter().map(|(id, p)| (id, p.row, p.col)));
        order
    }

    // The grid that shows window `win`, if it is placed.
    pub fn grid_for_win(&self, win: u64) -> Option<GridId> {
        if win == 0 {
            return None;
        }
        self.placements
            .iter()
            .find(|(id, p)| p.win == win && self.grids.contains_key(id))
            .map(|(id, _)| *id)
    }

    pub fn grid_at(&self, row: i64, col: i64) -> Option<(GridId, i64, i64)> {
        self.draw_order()
            .into_iter()
            .rev()
            .find_map(|(id, top, left)| {
                if self.placements.get(&id).is_some_and(|p| !p.mouse) {
                    return None;
                }
                let grid = &self.grids[&id];
                let (r, c) = (row - top, col - left);
                (r >= 0 && c >= 0 && r < grid.height() as i64 && c < grid.width() as i64)
                    .then_some((id, r, c))
            })
    }

    pub fn cursor_mode(&self) -> ModeInfo {
        self.modes.get(self.mode_idx).copied().unwrap_or_default()
    }

    fn grid_mut<'a>(
        grids: &'a mut HashMap<GridId, Grid>,
        id: GridId,
        event: &str,
    ) -> Option<&'a mut Grid> {
        let grid = grids.get_mut(&id);
        if grid.is_none() {
            log::warn!("{event} on missing grid {id}");
        }
        grid
    }

    fn touch_all(&mut self) {
        self.grids.values_mut().for_each(Grid::touch_all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nvim::redraw::GridLineCell;

    fn cell(text: &str, hl: Option<u64>, repeat: u64) -> GridLineCell {
        GridLineCell {
            text: text.into(),
            hl_id: hl,
            repeat,
        }
    }

    fn line(row: u64, col: u64, text: &str) -> RedrawEvent {
        RedrawEvent::GridLine {
            grid: 1,
            row,
            col_start: col,
            cells: text
                .chars()
                .map(|c| cell(&c.to_string(), Some(0), 1))
                .collect(),
        }
    }

    fn state(width: u64, rows: &[&str]) -> EditorState {
        let mut s = EditorState::default();
        let mut batch = vec![RedrawEvent::GridResize {
            grid: 1,
            width,
            height: rows.len() as u64,
        }];
        batch.extend(rows.iter().enumerate().map(|(i, r)| line(i as u64, 0, r)));
        batch.push(RedrawEvent::Flush);
        assert!(s.apply(&batch).is_some());
        s
    }

    fn texts(s: &EditorState) -> Vec<String> {
        let g = &s.grids[&1];
        (0..g.height()).map(|r| g.row_text(r, &s.text)).collect()
    }

    // Which rows of grid 1 changed since `since`, from `current_rev`.
    fn dirty(s: &EditorState, since: u64) -> Vec<bool> {
        s.grids[&1].rows.iter().map(|r| r.rev >= since).collect()
    }

    fn goto(row: u64, col: u64) -> RedrawEvent {
        RedrawEvent::GridCursorGoto { grid: 1, row, col }
    }

    fn typed(flushed: Option<Flushed>) -> Vec<(usize, usize)> {
        flushed
            .expect("a flush")
            .changes
            .into_iter()
            .filter_map(|c| match c {
                GridChange::Typed { start, end, .. } => Some((start, end)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn typed_text_is_what_the_cursor_passed_over() {
        let mut s = state(10, &["foo(bar)  "]);
        s.apply(&[goto(0, 4), RedrawEvent::Flush]);
        let flushed = s.apply(&[line(0, 4, "xbar)"), goto(0, 5), RedrawEvent::Flush]);
        assert_eq!(typed(flushed), [(4, 5)]);
        let flushed = s.apply(&[line(0, 5, "yzw"), goto(0, 8), RedrawEvent::Flush]);
        assert_eq!(typed(flushed), [(5, 8)]);
    }

    fn slides(flushed: Option<Flushed>) -> Vec<(usize, usize, i64)> {
        flushed
            .expect("a flush")
            .changes
            .into_iter()
            .filter_map(|c| match c {
                GridChange::Slide {
                    start, end, shift, ..
                } => Some((start, end, shift)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn text_right_of_the_cursor_slides() {
        let mut s = state(10, &["foo(bar)  "]);
        s.apply(&[goto(0, 4), RedrawEvent::Flush]);
        let flushed = s.apply(&[line(0, 4, "xbar)"), goto(0, 5), RedrawEvent::Flush]);
        assert_eq!(slides(flushed), [(5, 9, 1)]);
        let flushed = s.apply(&[line(0, 4, "bar) "), goto(0, 4), RedrawEvent::Flush]);
        assert_eq!(slides(flushed), [(4, 8, -1)]);
        s.apply(&[goto(0, 8), RedrawEvent::Flush]);
        let flushed = s.apply(&[line(0, 8, "z"), goto(0, 9), RedrawEvent::Flush]);
        assert_eq!(slides(flushed), []);
    }

    #[test]
    fn a_flush_hands_out_what_came_before_it_once() {
        let mut s = state(4, &["    "]);
        assert_eq!(s.apply(&[RedrawEvent::SetTitle("a".into())]), None);
        let flushed = s.apply(&[RedrawEvent::Bell, RedrawEvent::Flush]).unwrap();
        assert_eq!(flushed.title.as_deref(), Some("a"));
        assert!(flushed.bell);
        assert_eq!(s.apply(&[RedrawEvent::Flush]), Some(Flushed::default()));
    }

    #[test]
    fn preedit_cells_and_caret() {
        let mut text = TextInterner::default();
        assert_eq!(Preedit::new(String::new(), Some(0), &mut text), None);
        let p = Preedit::new("a界b".into(), Some(4), &mut text).unwrap();
        assert_eq!(p.cells.len(), 4);
        assert_eq!(p.cells[2].text, CellText::EMPTY);
        assert_eq!(p.caret_col, Some(3));
        let end = Preedit::new("ab".into(), Some(2), &mut text).unwrap();
        assert_eq!(end.caret_col, Some(2));
    }

    #[test]
    fn mode_follows_mode_change() {
        let mut s = state(4, &["    "]);
        let mode = |name: &str| RedrawEvent::ModeChange {
            mode: Mode::parse(name),
            mode_idx: 0,
        };
        s.apply(&[mode("terminal")]);
        assert_eq!(s.mode, Mode::Terminal);
        s.apply(&[mode("normal")]);
        assert_eq!(s.mode, Mode::Normal);
    }

    #[test]
    fn modes_that_take_text() {
        for name in [
            "insert",
            "replace",
            "terminal",
            "cmdline_normal",
            "cmdline_insert",
            "cmdline_replace",
        ] {
            assert!(Mode::parse(name).takes_text(), "{name}");
        }
        for name in ["normal", "visual", "operator", "cmdline_hover", "more"] {
            assert!(!Mode::parse(name).takes_text(), "{name}");
        }
        assert_eq!(Mode::parse("more"), Mode::Other("more".into()));
    }

    #[test]
    fn moves_without_new_text_are_not_typing() {
        let mut s = state(10, &["foo bar   "]);
        s.apply(&[goto(0, 0), RedrawEvent::Flush]);
        let flushed = s.apply(&[line(0, 0, "foo bar"), goto(0, 4), RedrawEvent::Flush]);
        assert_eq!(typed(flushed), []);
        let flushed = s.apply(&[line(0, 0, "fooxbar"), goto(0, 2), RedrawEvent::Flush]);
        assert_eq!(typed(flushed), []);
        assert_eq!(typed(s.apply(&[goto(0, 6), RedrawEvent::Flush])), []);
    }

    #[test]
    fn grid_line_repeat_hl_and_wide_chars() {
        let mut s = state(8, &["        "]);
        let since = current_rev();
        s.apply(&[RedrawEvent::GridLine {
            grid: 1,
            row: 0,
            col_start: 1,
            cells: vec![
                cell("a", Some(7), 1),
                cell("b", None, 2),
                cell("界", Some(2), 1),
                cell("", None, 1),
            ],
        }]);
        assert_eq!(texts(&s), [" abb界  "]);
        let cells = &s.grids[&1].rows[0].cells;
        assert_eq!(
            cells.iter().map(|c| c.hl).collect::<Vec<_>>(),
            [0, 7, 7, 7, 2, 2, 0, 0]
        );
        assert_eq!(cells[5].text, CellText::EMPTY);
        assert_eq!(dirty(&s, since), [true]);
    }

    #[test]
    fn multi_codepoint_clusters_are_interned() {
        let mut s = state(4, &["    "]);
        s.apply(&[RedrawEvent::GridLine {
            grid: 1,
            row: 0,
            col_start: 0,
            cells: vec![cell("e\u{301}", Some(0), 2)],
        }]);
        assert_eq!(texts(&s), ["e\u{301}e\u{301}  "]);
        let cells = &s.grids[&1].rows[0].cells;
        assert_eq!(cells[0].text, cells[1].text);
    }

    #[test]
    fn full_width_scroll_rotates_rows() {
        let mut s = state(3, &["aaa", "bbb", "ccc", "ddd"]);
        let ids: Vec<u64> = s.grids[&1].rows.iter().map(|r| r.id).collect();
        let since = current_rev();
        s.apply(&[RedrawEvent::GridScroll {
            grid: 1,
            top: 0,
            bot: 3,
            left: 0,
            right: 3,
            rows: 1,
        }]);
        assert_eq!(&texts(&s)[..2], ["bbb", "ccc"]);
        assert_eq!(texts(&s)[3], "ddd");
        assert_eq!(s.grids[&1].rows[0].id, ids[1]);
        assert_eq!(dirty(&s, since), [false, false, true, false]);

        s.apply(&[RedrawEvent::GridScroll {
            grid: 1,
            top: 1,
            bot: 4,
            left: 0,
            right: 3,
            rows: -2,
        }]);
        assert_eq!(texts(&s)[3], "ccc");
        assert_eq!(dirty(&s, since), [false, true, true, false]);
    }

    #[test]
    fn partial_scroll_copies_columns() {
        let mut s = state(4, &["a1b1", "a2b2", "a3b3"]);
        s.apply(&[RedrawEvent::GridScroll {
            grid: 1,
            top: 0,
            bot: 3,
            left: 2,
            right: 4,
            rows: 1,
        }]);
        assert_eq!(&texts(&s)[..2], ["a1b2", "a2b3"]);
        s.apply(&[RedrawEvent::GridScroll {
            grid: 1,
            top: 0,
            bot: 3,
            left: 0,
            right: 2,
            rows: -1,
        }]);
        assert_eq!(&texts(&s)[1..], ["a1b3", "a2b3"]);
    }

    #[test]
    fn resize_clear_and_destroy() {
        let mut s = state(3, &["abc", "def"]);
        s.apply(&[RedrawEvent::GridResize {
            grid: 1,
            width: 4,
            height: 3,
        }]);
        assert_eq!(texts(&s), ["abc ", "def ", "    "]);
        s.apply(&[RedrawEvent::GridResize {
            grid: 1,
            width: 2,
            height: 1,
        }]);
        assert_eq!(texts(&s), ["ab"]);
        s.apply(&[RedrawEvent::GridClear { grid: 1 }]);
        assert_eq!(texts(&s), ["  "]);
        s.apply(&[RedrawEvent::GridDestroy { grid: 1 }]);
        assert!(s.grids.is_empty());
        assert!(s.apply(&[line(0, 0, "x"), RedrawEvent::Flush]).is_some());
    }

    #[test]
    fn only_viewport_scrolls_are_animated() {
        let mut s = state(3, &["aaa", "bbb", "ccc", "ddd"]);
        let scroll = RedrawEvent::GridScroll {
            grid: 1,
            top: 1,
            bot: 4,
            left: 0,
            right: 3,
            rows: -1,
        };
        s.apply(&[
            scroll.clone(),
            RedrawEvent::WinViewport {
                grid: 2,
                scroll_delta: 0,
                view: Default::default(),
            },
        ]);
        let flushed = s.apply(&[
            scroll,
            RedrawEvent::WinViewport {
                grid: 2,
                scroll_delta: 1,
                view: Default::default(),
            },
            RedrawEvent::Flush,
        ]);
        let animated: Vec<bool> = flushed
            .expect("a flush")
            .changes
            .iter()
            .filter_map(|c| match c {
                GridChange::Scroll { animate, .. } => Some(*animate),
                _ => None,
            })
            .collect();
        assert_eq!(animated, [false, true]);
    }

    #[test]
    fn multigrid_draw_order_and_hit_testing() {
        let mut s = EditorState::default();
        let resize = |grid, width, height| RedrawEvent::GridResize {
            grid,
            width,
            height,
        };
        s.apply(&[
            resize(1, 80, 24),
            resize(2, 80, 22),
            resize(4, 20, 5),
            resize(5, 80, 1),
            RedrawEvent::WinPos {
                grid: 2,
                win: 1000,
                row: 1,
                col: 0,
                width: 80,
                height: 22,
            },
            RedrawEvent::WinFloatPos {
                grid: 4,
                win: 1001,
                row: 3,
                col: 10,
                zindex: 50,
                compindex: 2,
                mouse: true,
            },
            RedrawEvent::MsgSetPos {
                grid: 5,
                row: 23,
                zindex: 200,
                compindex: 3,
            },
        ]);
        assert_eq!(
            s.draw_order(),
            [(1, 0, 0), (2, 1, 0), (4, 3, 10), (5, 23, 0)]
        );
        assert_eq!(s.grid_at(4, 12), Some((4, 1, 2)));
        assert_eq!(s.grid_at(10, 40), Some((2, 9, 40)));
        assert_eq!(s.grid_at(0, 5), Some((1, 0, 5)));
        assert_eq!(s.grid_for_win(1000), Some(2));
        assert_eq!(s.grid_for_win(1001), Some(4));
        // The message grid has no window.
        assert_eq!(s.grid_for_win(0), None);
        s.apply(&[RedrawEvent::WinHide { grid: 4 }]);
        assert_eq!(s.grid_at(4, 12), Some((2, 3, 12)));
        assert_eq!(s.draw_order().len(), 3);
        // A hidden window still has its grid.
        assert_eq!(s.grid_for_win(1001), Some(4));
        s.apply(&[RedrawEvent::GridDestroy { grid: 4 }]);
        assert!(!s.placements.contains_key(&4));
        assert_eq!(s.grid_for_win(1001), None);
    }

    #[test]
    fn hl_redefinition_and_default_colors_dirty_everything() {
        let mut s = state(2, &["ab", "cd"]);
        let since = current_rev();
        s.apply(&[RedrawEvent::HlAttrDefine {
            id: 5,
            attr: Default::default(),
        }]);
        assert_eq!(dirty(&s, since), [false, false]);
        s.apply(&[RedrawEvent::HlAttrDefine {
            id: 5,
            attr: Default::default(),
        }]);
        assert_eq!(dirty(&s, since), [true, true]);
        let since = current_rev();
        s.apply(&[RedrawEvent::DefaultColorsSet {
            fg: 1,
            bg: 2,
            sp: 3,
        }]);
        assert_eq!(dirty(&s, since), [true, true]);
        assert_eq!(s.hl.defaults().bg, 2);
    }
}
