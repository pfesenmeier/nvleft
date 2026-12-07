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
use crate::markdown::layout::{Document, Params};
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

// LSP hover drawn as Markdown: nvright attaches hover windows itself.
pub const HOVER: crate::nvim::Extension = crate::nvim::Extension {
    name: "markdown hover",
    lua: include_str!("hover.lua"),
    enabled: |f| f.markdown_hover,
    ..crate::nvim::Extension::NONE
};

// Opens a file a link of window `win`'s document points to.
pub const OPEN_FILE: &str = "_G.nvright_markdown.open_file(...)";

// Scrolls window `win` to a line (1-based): a link to one of its headings.
pub const SHOW_LINE: &str = "_G.nvright_markdown.show_line(...)";

// Sets the height of window `win`, attached with `fit`, to the rows its
// document needs.
pub const FIT: &str = "_G.nvright_markdown.fit(...)";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    // Attached, or attached again: rendered. `fit`: the window's height
    // follows its document, as for hover.
    Attach {
        win: u64,
        fit: bool,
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
    // Drawn by nvright (`on`), or as Neovim's cells.
    Rendered {
        win: u64,
        on: bool,
    },
    Detach {
        win: u64,
    },
    // Scroll the document of a window attached with `fit` by `rows` (up:
    // negative): nvright scrolls it, as its height isn't the raw text's.
    Scroll {
        win: u64,
        rows: f32,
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
            fit: get("fit").and_then(Value::as_bool).unwrap_or(false),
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
        "rendered" => Event::Rendered {
            win,
            on: get("on").and_then(Value::as_bool)?,
        },
        "detach" => Event::Detach { win },
        "scroll" => Event::Scroll {
            win,
            rows: get("rows").and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)))?
                as f32,
        },
        _ => return None,
    })
}

struct Window {
    doc: Doc,
    // Drawn by nvright, not as Neovim's cells.
    rendered: bool,
    inset: [u16; 4],
    // Whether its grid was seen: once it is gone, so is the document.
    placed: bool,
    // Its height follows its document, and the rows asked for last.
    fit: bool,
    asked: Option<u32>,
    // With `fit`: how far its document is scrolled, in pixels, and the rows
    // to scroll it by once its size is known.
    scroll: f32,
    pending: f32,
}

// The attached windows and their documents.
pub struct MarkdownWindows {
    engine: Engine,
    windows: HashMap<u64, Window>,
    look: Option<Look>,
    // Drawn over a rendered window until its first layout, so its raw cells
    // don't show and then jump to the document.
    blank: Option<Arc<Document>>,
}

impl MarkdownWindows {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            windows: HashMap::new(),
            look: None,
            blank: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn set_look(&mut self, look: Look) {
        self.blank = Some(Arc::new(Document {
            background: look.theme.bg,
            divider: look.theme.rule,
            ..Document::default()
        }));
        self.look = Some(look);
    }

    // A notification from the nvim-side Lua. Returns whether to redraw.
    pub fn on_nvim(&mut self, event: Event, images: &mut ImageStore) -> bool {
        match event {
            Event::Attach { win, fit } => {
                let window = self.windows.entry(win).or_insert_with(|| Window {
                    doc: Doc::new(DocKey::Window(win)),
                    rendered: true,
                    inset: [0; 4],
                    placed: false,
                    fit,
                    asked: None,
                    scroll: 0.0,
                    pending: 0.0,
                });
                window.rendered = true;
                window.fit = fit;
                window.asked = None;
                window.scroll = 0.0;
                window.pending = 0.0;
                true
            }
            Event::Rendered { win, on } => match self.windows.get_mut(&win) {
                Some(window) if window.rendered != on => {
                    window.rendered = on;
                    true
                }
                _ => false,
            },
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
            Event::Scroll { win, rows } => self.scroll(win, rows),
        }
    }

    // Scrolls the document of window `win`, attached with `fit`, by `rows`
    // (up: negative), once `fits` knows how far it can go. Returns whether
    // there was one.
    pub fn scroll(&mut self, win: u64, rows: f32) -> bool {
        match self.windows.get_mut(&win) {
            Some(window) if window.fit && window.rendered => {
                window.pending += rows;
                true
            }
            _ => false,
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
            let Some((width, _)) = inner_size(state, grid, window.inset, cell) else {
                continue;
            };
            let params = Params {
                width,
                scale: look.scale,
                size: look.size,
                family: look.family.clone(),
                mono: look.mono.clone(),
                hinting: look.hinting,
                theme: look.theme,
                images: images.preview_sizes(DocKey::Window(win)),
                compact: true,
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

    // The windows attached with `fit` whose height isn't what their
    // document needs, with the rows it needs. Each height is asked for once.
    // Scrolls their documents by the rows asked for, as far as they go.
    pub fn fits(&mut self, state: &EditorState, cell: CellSize) -> Vec<(u64, u32)> {
        let mut out = Vec::new();
        for (&win, window) in &mut self.windows {
            if !(window.fit && window.rendered) {
                continue;
            }
            let (Some(grid), Some(doc)) = (state.grid_for_win(win), &window.doc.laid) else {
                continue;
            };
            let Some(g) = state.grids.get(&grid) else {
                continue;
            };
            let [top, _, bottom, _] = window.inset;
            let rows = g.height().saturating_sub(top as usize + bottom as usize) as u32;
            let max = (doc.height - rows as f32 * cell.height).max(0.0);
            window.scroll = (window.scroll + window.pending * cell.height).clamp(0.0, max);
            window.pending = 0.0;
            let wanted = ((doc.height / cell.height).ceil() as u32).max(1);
            if wanted != rows && window.asked != Some(wanted) {
                window.asked = Some(wanted);
                out.push((win, wanted));
            }
        }
        out
    }

    // What the renderer draws over the grids.
    pub fn paints<'a>(&'a self, state: &EditorState, cell: CellSize) -> Vec<Paint<'a>> {
        let mut out = Vec::new();
        for (&win, window) in &self.windows {
            let Some(grid) = state.grid_for_win(win) else {
                continue;
            };
            let Some(doc) = window.doc.laid.as_ref().or(self.blank.as_ref()) else {
                continue;
            };
            // A raw window is drawn as an ordinary grid.
            if !window.rendered {
                continue;
            }
            let Some((_, height)) = inner_size(state, grid, window.inset, cell) else {
                continue;
            };
            let max = (doc.height - height).max(0.0);
            let scroll = match state.viewports.get(&grid) {
                // Its height isn't the raw text's: nvright scrolls it.
                _ if window.fit => window.scroll.min(max),
                Some(v) if v.win == win && v.lines > 0 => {
                    let top = v.top as u32 + 1;
                    let bot = (v.bot as u32).max(top);
                    markdown::scroll_for_view(doc, (top, bot, v.lines as u32), max)
                }
                _ => 0.0,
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
                let fit = self.windows.get(&win).is_some_and(|w| w.fit);
                Some(WindowDoc {
                    grid,
                    win,
                    area,
                    scroll: paint.scroll,
                    doc: paint.doc,
                    own_scroll: fit,
                })
            })
            .collect()
    }

    // The line (1-based) of the heading `anchor` names in window `win`'s
    // document.
    pub fn anchor_line(&self, win: u64, anchor: &str) -> Option<u32> {
        let doc = self.windows.get(&win)?.doc.laid.as_ref()?;
        Some(doc.line_at(doc.target(anchor)?) + 1)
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

    fn attach() -> Event {
        Event::Attach {
            win: WIN,
            fit: false,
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
        let attach = parse_notification(vec!["attach".into(), map(vec![("win", 1000.into())])]);
        assert_eq!(
            attach,
            Some(Event::Attach {
                win: 1000,
                fit: false
            })
        );
        let fit = parse_notification(vec![
            "attach".into(),
            map(vec![("win", 1000.into()), ("fit", true.into())]),
        ]);
        assert_eq!(
            fit,
            Some(Event::Attach {
                win: 1000,
                fit: true
            })
        );
        let raw = parse_notification(vec![
            "rendered".into(),
            map(vec![("win", 1000.into()), ("on", false.into())]),
        ]);
        assert_eq!(
            raw,
            Some(Event::Rendered {
                win: 1000,
                on: false
            })
        );
        // Rendered or raw, never a guess.
        assert_eq!(
            parse_notification(vec!["rendered".into(), map(vec![("win", 1000.into())])]),
            None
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
        assert_eq!(
            parse_notification(vec![
                "scroll".into(),
                map(vec![("win", 7.into()), ("rows", (-4).into())]),
            ]),
            Some(Event::Scroll { win: 7, rows: -4.0 })
        );
        // No window, no event.
        assert_eq!(parse_notification(vec!["detach".into()]), None);
    }

    #[test]
    fn lays_out_inside_the_border_once_per_input() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        let state = editor(0, 10);
        w.set_look(look());
        w.on_nvim(attach(), &mut images);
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
        // At the preview's size, which zoom scales.
        assert_eq!(params.size, 16.0);
        w.set_look(Look {
            size: 20.0,
            ..look()
        });
        w.layout(&state, cell(), &mut images, fonts);
        assert_eq!(w.windows[&WIN].doc.generation, 2);
        assert_eq!(w.windows[&WIN].doc_params().1.size, 20.0);
    }

    #[test]
    fn scroll_follows_the_view() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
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
    }

    #[test]
    fn a_raw_window_is_drawn_as_cells_until_attached_again() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
        w.on_nvim(text([0; 4]), &mut images);
        w.set_look(look());
        let state = editor(0, 10);
        w.layout(&state, cell(), &mut images, fonts);
        laid(&mut w, Document::default(), &mut images);
        assert_eq!(w.paints(&state, cell()).len(), 1);
        let raw = Event::Rendered {
            win: WIN,
            on: false,
        };
        assert!(w.on_nvim(raw.clone(), &mut images));
        assert!(!w.on_nvim(raw, &mut images), "no change, no redraw");
        assert!(w.paints(&state, cell()).is_empty());
        assert!(w.hits(&state, cell()).is_empty());
        // Toggled back, or attached again: rendered, with the same document.
        w.on_nvim(Event::Rendered { win: WIN, on: true }, &mut images);
        assert_eq!(w.paints(&state, cell()).len(), 1);
        w.on_nvim(
            Event::Rendered {
                win: WIN,
                on: false,
            },
            &mut images,
        );
        w.on_nvim(attach(), &mut images);
        assert_eq!(w.paints(&state, cell()).len(), 1);
        // Not attached: ignored.
        assert!(!w.on_nvim(Event::Rendered { win: 7, on: true }, &mut images));
    }

    #[test]
    fn a_rendered_window_is_blank_until_its_first_layout() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
        w.on_nvim(text([1; 4]), &mut images);
        let state = editor(0, 10);
        // No look yet, nothing to draw it with: the cells show.
        assert!(w.paints(&state, cell()).is_empty());
        w.set_look(look());
        w.layout(&state, cell(), &mut images, fonts);
        // Laid out on another thread: a blank page in the meantime.
        let paints = w.paints(&state, cell());
        assert_eq!(paints.len(), 1);
        assert!(paints[0].doc.glyphs.is_empty());
        assert_eq!(paints[0].doc.background, look().theme.bg);
        // Raw: the cells, even before the layout.
        w.on_nvim(
            Event::Rendered {
                win: WIN,
                on: false,
            },
            &mut images,
        );
        assert!(w.paints(&state, cell()).is_empty());
        w.on_nvim(Event::Rendered { win: WIN, on: true }, &mut images);
        let doc = Document {
            height: 10.0,
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        assert_eq!(w.paints(&state, cell())[0].doc.height, 10.0);
    }

    #[test]
    fn a_fit_window_asks_once_for_the_rows_its_document_needs() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(
            Event::Attach {
                win: WIN,
                fit: true,
            },
            &mut images,
        );
        w.on_nvim(text([1; 4]), &mut images);
        w.set_look(look());
        let state = editor(0, 10);
        w.layout(&state, cell(), &mut images, fonts);
        // Not laid out yet: nothing to fit.
        assert!(w.fits(&state, cell()).is_empty());
        // 8 rows inside the border; the document needs 250 / 20 -> 13.
        let doc = Document {
            height: 250.0,
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        assert_eq!(w.fits(&state, cell()), vec![(WIN, 13)]);
        assert!(w.fits(&state, cell()).is_empty(), "asked once");
        // A document that fits the 8 rows asks for nothing.
        let doc = Document {
            height: 160.0,
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        assert!(w.fits(&state, cell()).is_empty());
        // Without `fit`, as for slides: never.
        w.on_nvim(attach(), &mut images);
        let doc = Document {
            height: 250.0,
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        assert!(w.fits(&state, cell()).is_empty());
    }

    #[test]
    fn nvright_scrolls_a_fit_window_as_far_as_its_document_goes() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        let fit = Event::Attach {
            win: WIN,
            fit: true,
        };
        w.on_nvim(fit.clone(), &mut images);
        w.on_nvim(text([1; 4]), &mut images);
        w.set_look(look());
        // Lines 1 to 8 of 100 shown: the view would put the document's end
        // past the middle; the float's own scroll starts at its top.
        let state = editor(0, 8);
        w.layout(&state, cell(), &mut images, fonts);
        let doc = Document {
            height: 400.0,
            anchors: vec![(0, 0.0), (100, 400.0)],
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        w.fits(&state, cell());
        assert_eq!(w.paints(&state, cell())[0].scroll, 0.0);
        assert!(w.hits(&state, cell())[0].own_scroll);
        // 3 rows down, then far past the end: 400 - 8 rows of 20.
        let down = Event::Scroll {
            win: WIN,
            rows: 3.0,
        };
        assert!(w.on_nvim(down, &mut images));
        w.fits(&state, cell());
        assert_eq!(w.paints(&state, cell())[0].scroll, 60.0);
        assert!(w.scroll(WIN, 100.0));
        w.fits(&state, cell());
        assert_eq!(w.paints(&state, cell())[0].scroll, 240.0);
        // Back up, not past the top.
        w.scroll(WIN, -1.0);
        w.fits(&state, cell());
        assert_eq!(w.paints(&state, cell())[0].scroll, 220.0);
        w.scroll(WIN, -100.0);
        w.fits(&state, cell());
        assert_eq!(w.paints(&state, cell())[0].scroll, 0.0);
        // Attached again: at the top.
        w.scroll(WIN, 2.0);
        w.fits(&state, cell());
        w.on_nvim(fit, &mut images);
        assert_eq!(w.paints(&state, cell())[0].scroll, 0.0);
        // Not fit, or raw: nvim scrolls it.
        w.on_nvim(attach(), &mut images);
        assert!(!w.scroll(WIN, 1.0));
        assert!(!w.hits(&state, cell())[0].own_scroll);
    }

    #[test]
    fn finds_the_line_of_a_heading() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
        w.on_nvim(text([0; 4]), &mut images);
        w.set_look(look());
        w.layout(&editor(0, 10), cell(), &mut images, fonts);
        assert_eq!(w.anchor_line(WIN, "usage"), None, "not laid out yet");
        let doc = Document {
            height: 1000.0,
            anchors: vec![(0, 0.0), (40, 400.0), (100, 1000.0)],
            targets: vec![("usage".into(), 400.0)],
            ..Document::default()
        };
        laid(&mut w, doc, &mut images);
        assert_eq!(w.anchor_line(WIN, "Usage"), Some(41));
        assert_eq!(w.anchor_line(WIN, "nowhere"), None);
        assert_eq!(w.anchor_line(7, "usage"), None);
    }

    #[test]
    fn documents_go_with_their_window() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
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
        w.on_nvim(attach(), &mut images);
        assert!(w.on_nvim(Event::Detach { win: WIN }, &mut images));
        assert!(!w.on_nvim(text([0; 4]), &mut images));
        assert!(w.is_empty());
    }

    #[test]
    fn an_old_layout_is_dropped() {
        let (mut w, mut images) = (MarkdownWindows::new(engine()), store());
        w.on_nvim(attach(), &mut images);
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
        // Neither kept: still the blank page.
        assert!(w.windows[&WIN].doc.laid.is_none());
    }

    impl Window {
        fn doc_params(&self) -> (Arc<str>, Params) {
            self.doc.last_job().expect("a layout was asked for")
        }
    }
}
