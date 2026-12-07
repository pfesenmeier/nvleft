// Neovim windows drawn as rendered Markdown.
//
// A window stays an ordinary Neovim window: Neovim owns its buffer, size,
// position, border, focus and keys. Once Lua attaches it
// (`_G.nvright_markdown.attach`), nvright draws its buffer as a document over
// its grid, inside its border, at the grid's depth: a float above it still
// covers it. The documents go through the shared core in `crate::markdown`.

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::fontdb::Database;
use rmpv::Value;

use crate::editor::EditorState;
use crate::geometry::{CellSize, Rect};
use crate::images::ImageStore;
use crate::markdown::layout::Params;
use crate::markdown::parse::Highlight;
use crate::markdown::{self, Doc, DocKey, Engine, Look, Msg, Paint, Place};
use crate::nvim::redraw::GridId;
use crate::pointer::WindowDoc;

pub const EXTENSION: crate::nvim::Extension = crate::nvim::Extension {
    name: "markdown windows",
    lua: include_str!("mdwin.lua"),
    notifications: &["nvright_mdwin"],
    decode: |_, args| parse_notification(args).map(crate::nvim::NvimEvent::MarkdownWindow),
    ..crate::nvim::Extension::NONE
};

// Turns the drawing of LSP hover as Markdown on or off. The extension may be
// installed after this runs: it reads the global when it is.
pub const SET_HOVER: &str = "local on = ... vim.g.nvright_markdown_hover = on \
    if _G.nvright_markdown then _G.nvright_markdown.set_hover(on) end";

// Opens a file a link of window `win`'s document points to.
pub const OPEN_FILE: &str = "_G.nvright_markdown.open_file(...)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    // Follow the window's view of its buffer.
    Scroll,
    // Make the text smaller until the whole buffer fits.
    Shrink,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub fit: Fit,
    // The text size in points: None for the preview's.
    pub size: Option<f32>,
    // Whether the window shows its cells while it has the cursor, so that
    // they can be selected and edited.
    pub raw_when_focused: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            fit: Fit::Scroll,
            size: None,
            raw_when_focused: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Attach {
        win: u64,
        options: Options,
    },
    Text {
        win: u64,
        path: String,
        distro: String,
        text: Arc<str>,
        highlights: Arc<[Highlight]>,
        // The border's cells on each side: top, right, bottom, left.
        inset: [u16; 4],
    },
    Detach {
        win: u64,
    },
}

pub fn parse_notification(args: Vec<Value>) -> Option<Event> {
    let mut args = args.into_iter();
    let kind = args.next()?;
    let data = args.next().unwrap_or(Value::Nil);
    let get = |key: &str| -> Option<&Value> {
        data.as_map()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    };
    let string = |key: &str| get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let win = get("win").and_then(Value::as_u64)?;
    Some(match kind.as_str()? {
        "attach" => Event::Attach {
            win,
            options: Options {
                fit: match get("fit").and_then(Value::as_str) {
                    Some("shrink") => Fit::Shrink,
                    _ => Fit::Scroll,
                },
                size: get("size")
                    .and_then(Value::as_f64)
                    .filter(|s| *s > 0.0)
                    .map(|s| s as f32),
                raw_when_focused: get("focused").and_then(Value::as_str) == Some("raw"),
            },
        },
        "text" => {
            let mut inset = [0u16; 4];
            if let Some(values) = get("inset").and_then(Value::as_array) {
                for (i, v) in values.iter().take(4).enumerate() {
                    inset[i] = v.as_u64().unwrap_or(0).min(u16::MAX as u64) as u16;
                }
            }
            Event::Text {
                win,
                path: string("path"),
                distro: string("distro"),
                text: markdown::join_lines(get("lines").and_then(Value::as_array)?).into(),
                highlights: get("hl")
                    .and_then(Value::as_array)
                    .map(|hl| markdown::parse_highlights(hl))
                    .unwrap_or_default()
                    .into(),
                inset,
            }
        }
        "detach" => Event::Detach { win },
        _ => return None,
    })
}

struct Window {
    doc: Doc,
    options: Options,
    inset: [u16; 4],
    // Whether its grid was seen: once it is gone, so is the document.
    placed: bool,
}

// The attached windows and their documents.
pub struct MarkdownWindows {
    engine: Engine,
    windows: HashMap<u64, Window>,
    look: Option<Look>,
}

impl MarkdownWindows {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            windows: HashMap::new(),
            look: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn set_look(&mut self, look: Look) {
        self.look = Some(look);
    }

    // A notification from the nvim-side Lua. Returns whether to redraw.
    pub fn on_nvim(&mut self, event: Event, images: &mut ImageStore) -> bool {
        match event {
            Event::Attach { win, options } => {
                let window = self.windows.entry(win).or_insert_with(|| Window {
                    doc: Doc::new(DocKey::Window(win)),
                    options,
                    inset: [0; 4],
                    placed: false,
                });
                window.options = options;
                true
            }
            Event::Text {
                win,
                path,
                distro,
                text,
                highlights,
                inset,
            } => {
                let Some(window) = self.windows.get_mut(&win) else {
                    return false;
                };
                if window.doc.set_text(path, distro, text, highlights) {
                    images.clear_preview(DocKey::Window(win));
                }
                window.inset = inset;
                true
            }
            Event::Detach { win } => {
                images.clear_preview(DocKey::Window(win));
                self.windows.remove(&win).is_some()
            }
        }
    }

    // A layout or a download for a window document. Returns whether to
    // redraw.
    pub fn on_msg(&mut self, msg: Msg, images: &mut ImageStore) -> bool {
        let DocKey::Window(win) = msg.key() else {
            return false;
        };
        let Some(window) = self.windows.get_mut(&win) else {
            return false;
        };
        window.doc.on_msg(&self.engine, msg, images).is_some()
    }

    // Drops the documents whose window was seen and is gone, and asks for
    // the layouts whose inputs changed: the text, the look, the size of the
    // window or of an image. `fonts` gives the font database, the first time
    // only.
    pub fn layout(
        &mut self,
        state: &EditorState,
        cell: CellSize,
        images: &mut ImageStore,
        fonts: impl FnOnce() -> (String, Database),
    ) {
        let mut fonts = Some(fonts);
        let mut gone = Vec::new();
        for (&win, window) in &mut self.windows {
            let Some(grid) = state.grid_for_win(win) else {
                if window.placed {
                    gone.push(win);
                }
                continue;
            };
            window.placed = true;
            let Some(look) = &self.look else { continue };
            let Some((width, height)) = inner_size(state, grid, window.inset, cell) else {
                continue;
            };
            let size = match window.options.size {
                Some(pt) => (pt * crate::renderer::font::PX_PER_PT * look.scale).round(),
                None => look.size,
            };
            let params = Params {
                width,
                scale: look.scale,
                size,
                family: look.family.clone(),
                mono: look.mono.clone(),
                hinting: look.hinting,
                theme: look.theme,
                images: images.preview_sizes(DocKey::Window(win)),
                compact: true,
                fit_height: (window.options.fit == Fit::Shrink).then_some(height),
            };
            let engine = &self.engine;
            // The engine asks for the fonts once, when it starts.
            window.doc.request_layout(engine, params, || {
                (fonts.take().expect("fonts are asked for once"))()
            });
        }
        for win in gone {
            log::debug!("mdwin: window {win} is gone");
            self.windows.remove(&win);
            images.clear_preview(DocKey::Window(win));
        }
    }

    // What the renderer draws over the grids.
    pub fn paints<'a>(&'a self, state: &EditorState, cell: CellSize) -> Vec<Paint<'a>> {
        let mut out = Vec::new();
        for (&win, window) in &self.windows {
            let (Some(grid), Some(doc)) = (state.grid_for_win(win), &window.doc.laid) else {
                continue;
            };
            if window.options.raw_when_focused && state.cursor.grid == grid {
                continue;
            }
            let scroll = match window.options.fit {
                Fit::Shrink => 0.0,
                Fit::Scroll => {
                    let Some((_, height)) = inner_size(state, grid, window.inset, cell) else {
                        continue;
                    };
                    let max = (doc.height - height).max(0.0);
                    match state.viewports.get(&grid) {
                        Some(v) if v.win == win && v.lines > 0 => {
                            let top = v.top as u32 + 1;
                            let bot = (v.bot as u32).max(top);
                            markdown::scroll_for_view(doc, (top, bot, v.lines as u32), max)
                        }
                        _ => 0.0,
                    }
                }
            };
            out.push(Paint {
                key: DocKey::Window(win),
                place: Place::Grid {
                    grid,
                    inset: window.inset,
                },
                doc,
                scroll,
            });
        }
        out
    }

    // Where the documents are, for the pointer.
    pub fn hits<'a>(&'a self, state: &EditorState, cell: CellSize) -> Vec<WindowDoc<'a>> {
        self.paints(state, cell)
            .into_iter()
            .filter_map(|paint| {
                let (DocKey::Window(win), Place::Grid { grid, inset }) = (paint.key, paint.place)
                else {
                    return None;
                };
                let placement = state.placements.get(&grid)?;
                let (w, h) = inner_size(state, grid, inset, cell)?;
                let area = Rect {
                    x: (placement.col + inset[3] as i64) as f32 * cell.width,
                    y: (placement.row + inset[0] as i64) as f32 * cell.height,
                    w,
                    h,
                };
                Some(WindowDoc {
                    grid,
                    win,
                    area,
                    scroll: paint.scroll,
                    doc: paint.doc,
                })
            })
            .collect()
    }

    // Drops every document, for a new server.
    pub fn reset(&mut self, images: &mut ImageStore) {
        for win in self.windows.keys() {
            images.clear_preview(DocKey::Window(*win));
        }
        self.windows.clear();
    }
}

// The size in pixels of a grid inside its border.
fn inner_size(
    state: &EditorState,
    grid: GridId,
    [top, right, bottom, left]: [u16; 4],
    cell: CellSize,
) -> Option<(f32, f32)> {
    let g = state.grids.get(&grid)?;
    let cols = g.width().checked_sub(left as usize + right as usize)?;
    let rows = g.height().checked_sub(top as usize + bottom as usize)?;
    (cols > 0 && rows > 0).then_some((cols as f32 * cell.width, rows as f32 * cell.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::layout::{Document, Theme};
    use crate::nvim::redraw::{RedrawEvent, Viewport};

    const WIN: u64 = 1000;
    const GRID: GridId = 4;

    fn engine() -> Engine {
        Engine::new(Arc::new(|_| {}))
    }

    fn store() -> ImageStore {
        ImageStore::new(|_| {})
    }

    fn look() -> Look {
        Look {
            scale: 1.0,
            size: 16.0,
            family: None,
            mono: None,
            hinting: false,
            theme: Theme::default(),
        }
    }

    fn cell() -> CellSize {
        CellSize {
            width: 10.0,
            height: 20.0,
        }
    }

    // A 40x10 float for window `WIN`, its viewport showing lines `top`..`bot`
    // (0-based, exclusive) of 100.
    fn editor(top: u64, bot: u64) -> EditorState {
        let mut s = EditorState::default();
        s.apply(&[
            RedrawEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            RedrawEvent::GridResize {
                grid: GRID,
                width: 40,
                height: 10,
            },
            RedrawEvent::WinFloatPos {
                grid: GRID,
                win: WIN,
                row: 2,
                col: 3,
                zindex: 50,
                compindex: 1,
                mouse: true,
            },
            RedrawEvent::WinViewport {
                grid: GRID,
                scroll_delta: 0,
                view: Viewport {
                    win: WIN,
                    top,
                    bot,
                    lines: 100,
                },
            },
            RedrawEvent::Flush,
        ]);
        s
    }

    fn text(inset: [u16; 4]) -> Event {
        Event::Text {
            win: WIN,
            path: String::new(),
            distro: String::new(),
            text: "# a\n".into(),
            highlights: Arc::new([]),
            inset,
        }
    }

    fn attach(fit: Fit) -> Event {
        Event::Attach {
            win: WIN,
            options: Options {
                fit,
                ..Options::default()
            },
        }
    }

    fn laid(windows: &mut MarkdownWindows, doc: Document, images: &mut ImageStore) {
        let generation = windows.windows[&WIN].doc.generation;
        windows.on_msg(
            Msg::Laid {
                key: DocKey::Window(WIN),
                generation,
                doc: Arc::new(doc),
            },
            images,
        );
    }

    fn fonts() -> (String, Database) {
        ("en-US".into(), Database::new())
    }

    #[test]
    fn parses_notifications() {
        let map = |pairs: Vec<(&str, Value)>| {
            Value::Map(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
        };
        let attach = parse_notification(vec![
            "attach".into(),
            map(vec![
                ("win", 1000.into()),
                ("fit", "shrink".into()),
                ("size", 14.into()),
                ("focused", "raw".into()),
            ]),
        ]);
        assert_eq!(
            attach,
            Some(Event::Attach {
                win: 1000,
                options: Options {
                    fit: Fit::Shrink,
                    size: Some(14.0),
                    raw_when_focused: true,
                },
            })
        );
        let text = parse_notification(vec![
            "text".into(),
            map(vec![
                ("win", 1000.into()),
                ("path", "/a.md".into()),
                ("lines", Value::Array(vec!["# a".into()])),
                (
                    "inset",
                    Value::Array(vec![1.into(), 1.into(), 1.into(), 0.into()]),
                ),
            ]),
        ]);
        assert_eq!(
            text,
            Some(Event::Text {
                win: 1000,
                path: "/a.md".into(),
                distro: String::new(),
                text: "# a\n".into(),
                highlights: Arc::new([]),
                inset: [1, 1, 1, 0],
            })
        );
        assert_eq!(
            parse_notification(vec!["detach".into(), map(vec![("win", 7.into())])]),
            Some(Event::Detach { win: 7 })
        );
        // No window, no event.
        assert_eq!(parse_notification(vec!["detach".into()]), None);
    }

    #[test]
    fn lays_out_inside_the_border_once_per_input() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        let state = editor(0, 10);
        w.set_look(look());
        w.on_nvim(attach(Fit::Scroll), &mut images);
        // No text yet.
        w.layout(&state, cell(), &mut images, fonts);
        assert_eq!(w.windows[&WIN].doc.generation, 0);
        w.on_nvim(text([1, 1, 1, 1]), &mut images);
        w.layout(&state, cell(), &mut images, fonts);
        w.layout(&state, cell(), &mut images, fonts);
        assert_eq!(w.windows[&WIN].doc.generation, 1);
        let (_, params) = w.windows[&WIN].doc_params();
        assert_eq!(params.width, 38.0 * 10.0);
        assert!(params.compact);
        assert_eq!(params.fit_height, None);
        // A new size, or shrinking: a new layout, fitted to the inner height.
        w.on_nvim(attach(Fit::Shrink), &mut images);
        w.layout(&state, cell(), &mut images, fonts);
        assert_eq!(w.windows[&WIN].doc.generation, 2);
        let (_, params) = w.windows[&WIN].doc_params();
        assert_eq!(params.fit_height, Some(8.0 * 20.0));
    }

    #[test]
    fn scroll_follows_the_view_and_shrink_does_not_scroll() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(Fit::Scroll), &mut images);
        w.on_nvim(text([0; 4]), &mut images);
        w.set_look(look());
        w.layout(&editor(0, 10), cell(), &mut images, fonts);
        let doc = Document {
            height: 1000.0,
            anchors: vec![(0, 0.0), (100, 1000.0)],
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);

        let paints = w.paints(&editor(0, 10), cell());
        assert_eq!(paints.len(), 1);
        assert_eq!(paints[0].scroll, 0.0);
        assert_eq!(
            paints[0].place,
            Place::Grid {
                grid: GRID,
                inset: [0; 4]
            }
        );
        // Lines 41 to 50 shown: the document follows, short of its end.
        let scroll = w.paints(&editor(40, 50), cell())[0].scroll;
        assert!(scroll > 300.0 && scroll < 800.0, "{scroll}");
        // At the end, the end of the document: 1000 - 200 pixels.
        assert_eq!(w.paints(&editor(90, 100), cell())[0].scroll, 800.0);

        w.on_nvim(attach(Fit::Shrink), &mut images);
        assert_eq!(w.paints(&editor(90, 100), cell())[0].scroll, 0.0);
    }

    #[test]
    fn raw_when_focused_leaves_the_cells_while_the_cursor_is_in() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(
            Event::Attach {
                win: WIN,
                options: Options {
                    raw_when_focused: true,
                    ..Options::default()
                },
            },
            &mut images,
        );
        w.on_nvim(text([0; 4]), &mut images);
        w.set_look(look());
        let mut state = editor(0, 10);
        w.layout(&state, cell(), &mut images, fonts);
        laid(&mut w, Document::default(), &mut images);
        assert_eq!(w.paints(&state, cell()).len(), 1);
        state.apply(&[
            RedrawEvent::GridCursorGoto {
                grid: GRID,
                row: 0,
                col: 0,
            },
            RedrawEvent::Flush,
        ]);
        assert!(w.paints(&state, cell()).is_empty());
    }

    #[test]
    fn documents_go_with_their_window() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(Fit::Scroll), &mut images);
        w.on_nvim(text([0; 4]), &mut images);
        // Not placed yet: kept, the redraw may come after the attach.
        w.layout(&EditorState::default(), cell(), &mut images, fonts);
        assert!(!w.is_empty());
        let mut state = editor(0, 10);
        w.layout(&state, cell(), &mut images, fonts);
        assert!(!w.is_empty());
        state.apply(&[RedrawEvent::WinClose { grid: GRID }, RedrawEvent::Flush]);
        w.layout(&state, cell(), &mut images, fonts);
        assert!(w.is_empty());

        // Detach drops it at once; text for a window not attached is ignored.
        w.on_nvim(attach(Fit::Scroll), &mut images);
        assert!(w.on_nvim(Event::Detach { win: WIN }, &mut images));
        assert!(!w.on_nvim(text([0; 4]), &mut images));
        assert!(w.is_empty());
    }

    #[test]
    fn an_old_layout_is_dropped() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(Fit::Scroll), &mut images);
        w.on_nvim(text([0; 4]), &mut images);
        w.set_look(look());
        w.layout(&editor(0, 10), cell(), &mut images, fonts);
        let stale = Msg::Laid {
            key: DocKey::Window(WIN),
            generation: 0,
            doc: Arc::new(Document::default()),
        };
        assert!(!w.on_msg(stale, &mut images));
        let other = Msg::Laid {
            key: DocKey::Pane,
            generation: 1,
            doc: Arc::new(Document::default()),
        };
        assert!(!w.on_msg(other, &mut images));
        assert!(w.paints(&editor(0, 10), cell()).is_empty());
    }

    impl Window {
        fn doc_params(&self) -> (Arc<str>, Params) {
            self.doc.last_job().expect("a layout was asked for")
        }
    }
}
