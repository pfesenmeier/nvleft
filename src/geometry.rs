// How the window is split between the editor grid and the preview panel.
//
// Plain arithmetic on the surface size, the cell size and the panel's share of
// the width, so the grid size sent to nvim, the panel rect the pointer routes
// against and the one the renderer paints all come from one place.

// A grid's size, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u64,
    pub rows: u64,
}

// One cell's size, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellSize {
    pub width: f32,
    pub height: f32,
}

// A rectangle in window pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    // The drawable surface, in pixels.
    pub surface: (u32, u32),
    pub cell: CellSize,
    // The preview panel's share of the width: 0 when it is closed.
    pub panel: f32,
}

impl Geometry {
    // The editor grid, in columns and rows. Never zero in either direction.
    pub fn grid_size(&self) -> GridSize {
        let (w, h) = (self.surface.0 as f32, self.surface.1 as f32);
        let width = w * (1.0 - self.panel.clamp(0.0, 1.0));
        let cols = (width / self.cell.width).floor().max(1.0);
        let rows = (h / self.cell.height).floor().max(1.0);
        GridSize {
            cols: cols as u64,
            rows: rows as u64,
        }
    }

    // The preview panel, when it is open. It starts where the grid's last
    // column ends.
    pub fn panel_rect(&self) -> Option<Rect> {
        if self.panel <= 0.0 {
            return None;
        }
        let x = self.grid_size().cols as f32 * self.cell.width;
        let (w, h) = (self.surface.0 as f32, self.surface.1 as f32);
        Some(Rect {
            x,
            y: 0.0,
            w: (w - x).max(0.0),
            h,
        })
    }

    // The width of a scrollbar.
    pub fn bar_width(&self) -> f32 {
        bar_width(self.cell.width)
    }
}

pub fn bar_width(cell_width: f32) -> f32 {
    (cell_width * 0.55).round().max(4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(surface: (u32, u32), panel: f32) -> Geometry {
        Geometry {
            surface,
            cell: cell(9.0, 19.0),
            panel,
        }
    }

    fn cell(width: f32, height: f32) -> CellSize {
        CellSize { width, height }
    }

    fn grid(cols: u64, rows: u64) -> GridSize {
        GridSize { cols, rows }
    }

    #[test]
    fn the_panel_starts_where_the_grid_ends() {
        for width in [400, 401, 517, 1000, 1919, 3840] {
            for panel in [0.25, 0.4, 0.5, 0.75] {
                let g = geometry((width, 600), panel);
                let cols = g.grid_size().cols;
                let Rect { x, y, w, h } = g.panel_rect().unwrap();
                assert_eq!(x, cols as f32 * g.cell.width, "{width} {panel}");
                assert_eq!(x + w, width as f32);
                assert_eq!((y, h), (0.0, 600.0));
            }
        }
    }

    #[test]
    fn without_a_panel_the_grid_takes_the_width() {
        let g = geometry((900, 190), 0.0);
        assert_eq!(g.grid_size(), grid(100, 10));
        assert_eq!(g.panel_rect(), None);
    }

    #[test]
    fn a_grid_never_has_zero_columns_or_rows() {
        assert_eq!(geometry((0, 0), 0.0).grid_size(), grid(1, 1));
        assert_eq!(geometry((5, 5), 0.0).grid_size(), grid(1, 1));
        assert_eq!(geometry((100, 100), 1.0).grid_size(), grid(1, 5));
        assert_eq!(geometry((100, 100), 2.0).grid_size(), grid(1, 5));
    }

    #[test]
    fn the_bar_width_follows_the_cell_width() {
        assert_eq!(geometry((100, 100), 0.0).bar_width(), 5.0);
        let wide = Geometry {
            cell: cell(20.0, 40.0),
            ..geometry((100, 100), 0.0)
        };
        assert_eq!(wide.bar_width(), 11.0);
        let narrow = Geometry {
            cell: cell(4.0, 8.0),
            ..geometry((100, 100), 0.0)
        };
        assert_eq!(narrow.bar_width(), 4.0);
    }
}
