// The Markdown core: text and code highlights in, a laid-out `Document` out.
//
// It parses and lays documents out on one worker thread, resolves and
// downloads their images, and turns the colorscheme into a `Theme`. Two
// adapters use it: the side preview pane (`crate::preview`) and the Neovim
// windows drawn as Markdown (`crate::mdwin`). Each of their documents has a
// `DocKey`, and the worker keeps only the newest job of each key.

pub mod layout;
pub mod parse;

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use cosmic_text::FontSystem;
use cosmic_text::fontdb::Database;
use rmpv::Value;

use crate::images::ImageStore;
use crate::kitty::Source;
use layout::{Document, Params, Theme};
use parse::Highlight;

// The Lua shared by the preview and by Markdown windows: fenced code
// highlighting and the theme. Installed before both.
pub const EXTENSION: crate::nvim::Extension = crate::nvim::Extension {
    name: "markdown core",
    lua: include_str!("markdown.lua"),
    notifications: &["nvright_md_theme"],
    decode: |_, args| {
        let colors = args
            .first()?
            .as_map()?
            .iter()
            .filter_map(|(k, v)| Some((k.as_str()?.to_string(), v.as_u64()? as u32)))
            .collect();
        Some(crate::nvim::NvimEvent::MarkdownTheme(colors))
    },
    ..crate::nvim::Extension::NONE
};

// How documents' text looks: from the fonts, the zoom, the config and the
// colours. App gives it again whenever one of those may have changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub scale: f32,
    // The text size, in pixels.
    pub size: f32,
    pub family: Option<String>,
    pub mono: Option<String>,
    pub hinting: bool,
    pub theme: Theme,
}

// Which document a job, a layout or an image belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocKey {
    // The side preview pane.
    Pane,
    // A Neovim window, by handle.
    Window(u64),
}

#[derive(Debug)]
pub enum Msg {
    Laid {
        key: DocKey,
        generation: u64,
        doc: Arc<Document>,
    },
    // The bytes of image `url` of document `key`, for its image epoch `epoch`.
    Downloaded {
        key: DocKey,
        epoch: u64,
        url: String,
        bytes: Result<Vec<u8>, String>,
    },
}

impl Msg {
    pub fn key(&self) -> DocKey {
        match self {
            Msg::Laid { key, .. } | Msg::Downloaded { key, .. } => *key,
        }
    }
}

#[derive(Debug)]
pub struct ImageData {
    pub natural: (u32, u32),
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    File(PathBuf),
    Web(String),
}

pub type Sink = Arc<dyn Fn(Msg) + Send + Sync>;

// Where a document is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    // In the side pane, at this rect of the window, after everything else.
    Pane(crate::geometry::Rect),
    // Over a grid, right above it, inside its border: cells to leave on each
    // side, top, right, bottom and left.
    Grid {
        grid: crate::nvim::redraw::GridId,
        inset: [u16; 4],
    },
}

// What the renderer draws: `doc` at `place`, scrolled by `scroll` pixels.
pub struct Paint<'a> {
    pub key: DocKey,
    pub place: Place,
    pub doc: &'a Arc<Document>,
    pub scroll: f32,
}

// Parses `values`, flat groups of six numbers, into code highlights.
pub fn parse_highlights(values: &[Value]) -> Vec<Highlight> {
    let nums: Vec<u32> = values
        .iter()
        .map(|v| v.as_u64().unwrap_or(0) as u32)
        .collect();
    nums.as_chunks::<6>()
        .0
        .iter()
        .map(|&[r0, c0, r1, c1, color, flags]| Highlight {
            start: (r0, c0),
            end: (r1, c1),
            color,
            bold: flags & 1 != 0,
            italic: flags & 2 != 0,
        })
        .collect()
}

// Joins buffer lines sent by Lua into text, one newline after each.
pub fn join_lines(lines: &[Value]) -> String {
    let mut text = String::new();
    for line in lines {
        match line {
            Value::String(s) => text.push_str(&String::from_utf8_lossy(s.as_bytes())),
            Value::Binary(b) => text.push_str(&String::from_utf8_lossy(b)),
            _ => {}
        }
        text.push('\n');
    }
    text
}

// The colours of a document, from those the colorscheme gave and the
// editor's default colours for the rest.
pub fn theme(colors: &HashMap<String, u32>, default_fg: u32, default_bg: u32) -> Theme {
    let c = |name: &str, fallback: u32| colors.get(name).copied().unwrap_or(fallback);
    let fg = c("fg", default_fg);
    let bg = c("bg", default_bg);
    let muted = c("muted", mix(fg, bg, 0.55));
    let heading = c("heading", fg);
    let link = c("link", fg);
    Theme {
        fg,
        bg,
        headings: std::array::from_fn(|i| c(&format!("heading{}", i + 1), heading)),
        link,
        code: c("code", fg),
        code_bg: c("code_bg", mix(fg, bg, 0.08)),
        quote: c("quote", muted),
        muted,
        rule: c("rule", mix(fg, bg, 0.2)),
        alerts: [
            c("note", link),
            c("tip", link),
            c("important", link),
            c("warning", link),
            c("caution", link),
        ],
    }
}

struct Job {
    key: DocKey,
    generation: u64,
    text: Arc<str>,
    highlights: Arc<[Highlight]>,
    params: Params,
}

struct Started {
    worker: Sender<Job>,
    // The fonts for text in SVG images.
    svg_fonts: Arc<Database>,
}

// The layout worker, started on first use, and where its results go. Cheap
// to clone: the clones share the worker.
#[derive(Clone)]
pub struct Engine {
    sink: Sink,
    started: Rc<OnceCell<Started>>,
}

impl Engine {
    pub fn new(sink: Sink) -> Self {
        Self {
            sink,
            started: Rc::new(OnceCell::new()),
        }
    }

    fn start(&self, fonts: impl FnOnce() -> (String, Database)) -> &Started {
        self.started.get_or_init(|| {
            let (locale, db) = fonts();
            let mut svg_fonts = db.clone();
            if cfg!(windows) {
                svg_fonts.set_sans_serif_family("Arial");
                svg_fonts.set_serif_family("Times New Roman");
                svg_fonts.set_monospace_family("Consolas");
            } else if cfg!(target_os = "macos") {
                svg_fonts.set_sans_serif_family("Helvetica");
                svg_fonts.set_serif_family("Times");
                svg_fonts.set_monospace_family("Menlo");
            }
            Started {
                worker: spawn_worker(locale, db, self.sink.clone()),
                svg_fonts: Arc::new(svg_fonts),
            }
        })
    }

    // The fonts for text in SVG images, once the layout worker runs.
    pub fn svg_fonts(&self) -> Option<Arc<Database>> {
        self.started.get().map(|s| s.svg_fonts.clone())
    }

    // Downloads image `url` from `web` on a thread of its own, and hands the
    // bytes back as `Msg::Downloaded`.
    pub fn download(&self, key: DocKey, epoch: u64, url: String, web: String) {
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("download".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                let bytes = download(&web);
                log::debug!("markdown: {url} downloaded in {:?}", started.elapsed());
                sink(Msg::Downloaded {
                    key,
                    epoch,
                    url,
                    bytes,
                });
            });
        if let Err(err) = spawned {
            log::error!("markdown: download not started: {err}");
        }
    }
}

// One document: its text, its layout on the worker and where its images come
// from. The pane and each Markdown window own one.
pub struct Doc {
    pub key: DocKey,
    pub path: String,
    pub distro: String,
    text: Option<Arc<str>>,
    highlights: Arc<[Highlight]>,
    pub laid: Option<Arc<Document>>,
    // Changes when the document's images are another document's.
    pub image_epoch: u64,
    pub generation: u64,
    last_job: Option<(Arc<str>, Params)>,
}

impl Doc {
    pub fn new(key: DocKey) -> Self {
        Self {
            key,
            path: String::new(),
            distro: String::new(),
            text: None,
            highlights: Arc::new([]),
            laid: None,
            image_epoch: 0,
            generation: 0,
            last_job: None,
        }
    }

    // Forgets everything. Images on their way are dropped when they arrive.
    pub fn reset(&mut self) {
        let epoch = self.image_epoch + 1;
        *self = Self::new(self.key);
        self.image_epoch = epoch;
    }

    // New text. Returns whether it is another file's, whose images are not
    // this one's.
    pub fn set_text(
        &mut self,
        path: String,
        distro: String,
        text: Arc<str>,
        highlights: Arc<[Highlight]>,
    ) -> bool {
        let moved = path != self.path;
        if moved {
            self.image_epoch += 1;
        }
        self.path = path;
        self.distro = distro;
        self.text = Some(text);
        self.highlights = highlights;
        moved
    }

    // Lays the document out on the worker, unless it already was with
    // `params`. `params.images` holds the sizes of the images loaded so far.
    // `fonts` gives the font database, the first time only.
    pub fn request_layout(
        &mut self,
        engine: &Engine,
        params: Params,
        fonts: impl FnOnce() -> (String, Database),
    ) {
        let Some(text) = self.text.clone() else {
            return;
        };
        if self
            .last_job
            .as_ref()
            .is_some_and(|(t, p)| Arc::ptr_eq(t, &text) && *p == params)
        {
            return;
        }
        let started = engine.start(fonts);
        self.generation += 1;
        self.last_job = Some((text.clone(), params.clone()));
        let _ = started.worker.send(Job {
            key: self.key,
            generation: self.generation,
            text,
            highlights: self.highlights.clone(),
            params,
        });
    }

    // The text and parameters of the last layout asked for.
    #[cfg(test)]
    pub fn last_job(&self) -> Option<(Arc<str>, Params)> {
        self.last_job.clone()
    }

    // A layout from the worker. Returns whether it is the newest asked for.
    pub fn laid(&mut self, generation: u64, doc: Arc<Document>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.laid = Some(doc);
        true
    }

    // Where image `url` of the document comes from.
    pub fn image_source(&self, url: &str) -> Option<ImageSource> {
        resolve_image(&self.path, url, &self.distro)
    }

    // Starts loading the document's images that the store does not have yet.
    // Returns whether one of them failed at once, which needs a new layout.
    pub fn load_images(&self, engine: &Engine, urls: Vec<String>, images: &mut ImageStore) -> bool {
        images.set_fonts(|| engine.svg_fonts());
        let mut failed = false;
        for url in urls {
            if !images.want_preview(self.key, &url) {
                continue;
            }
            match self.image_source(&url) {
                Some(ImageSource::File(path)) => {
                    images.load_preview(self.key, &url, Source::File(path))
                }
                Some(ImageSource::Web(web)) => {
                    engine.download(self.key, self.image_epoch, url, web)
                }
                None => {
                    log::info!("markdown: unsupported image: {url}");
                    images.fail_preview(self.key, &url);
                    failed = true;
                }
            }
        }
        failed
    }

    // A message from the worker or a download, for this document. Returns
    // None if it is out of date, else whether the document needs laying out
    // again.
    pub fn on_msg(&mut self, engine: &Engine, msg: Msg, images: &mut ImageStore) -> Option<bool> {
        match msg {
            Msg::Laid {
                generation, doc, ..
            } => {
                let missing = doc.missing_images.clone();
                if !self.laid(generation, doc) {
                    return None;
                }
                Some(self.load_images(engine, missing, images))
            }
            Msg::Downloaded {
                epoch, url, bytes, ..
            } => {
                if epoch != self.image_epoch {
                    return None;
                }
                match bytes {
                    Ok(bytes) => {
                        images.load_preview(self.key, &url, Source::Data(bytes));
                        Some(false)
                    }
                    Err(err) => {
                        log::warn!("markdown: image {url} not downloaded: {err}");
                        images.fail_preview(self.key, &url);
                        Some(true)
                    }
                }
            }
        }
    }
}

pub fn scroll_for_view(
    doc: &Document,
    (topline, botline, lines): (u32, u32, u32),
    max: f32,
) -> f32 {
    let aligned = doc
        .y_of_line(topline.saturating_sub(1) as f32)
        .clamp(0.0, max);
    let visible = botline.saturating_sub(topline) + 1;
    let below = lines.saturating_sub(botline);
    let toward_end = (1.0 - below as f32 / visible as f32).clamp(0.0, 1.0);
    if topline <= 1 {
        return max * toward_end;
    }
    aligned + (max - aligned) * toward_end
}

pub fn mix(fg: u32, bg: u32, t: f32) -> u32 {
    let c = |shift: u32| {
        let (f, b) = (((fg >> shift) & 0xff) as f32, ((bg >> shift) & 0xff) as f32);
        ((b + (f - b) * t).round() as u32) << shift
    };
    c(16) | c(8) | c(0)
}

fn spawn_worker(locale: String, db: Database, sink: Sink) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    let spawned = std::thread::Builder::new()
        .name("markdown".into())
        .spawn(move || worker(locale, db, rx, sink));
    if let Err(err) = spawned {
        log::error!("markdown: layout thread not started: {err}");
    }
    tx
}

// Adds `job` to `pending`, in place of an older job for the same document.
fn queue(pending: &mut Vec<Job>, job: Job) {
    pending.retain(|j| j.key != job.key);
    pending.push(job);
}

fn worker(locale: String, db: Database, rx: Receiver<Job>, sink: Sink) {
    let mut fs = FontSystem::new_with_locale_and_db(locale, db);
    let mut pending: Vec<Job> = Vec::new();
    loop {
        if pending.is_empty() {
            match rx.recv() {
                Ok(job) => pending.push(job),
                Err(_) => return,
            }
        }
        while let Ok(newer) = rx.try_recv() {
            queue(&mut pending, newer);
        }
        let job = pending.remove(0);
        let started = std::time::Instant::now();
        let parsed = parse::parse(&job.text, &job.highlights);
        let doc = fitted_layout(&mut fs, &parsed, &job.params);
        log::debug!(
            "markdown: layout of {} bytes in {:?} ({} glyphs)",
            job.text.len(),
            started.elapsed(),
            doc.glyphs.len()
        );
        sink(Msg::Laid {
            key: job.key,
            generation: job.generation,
            doc: Arc::new(doc),
        });
    }
}

// Lays the document out at `params.size`, or with `fit_height`, at the
// largest size no larger than that at which it fits, down to a floor.
fn fitted_layout(fs: &mut FontSystem, parsed: &parse::Parsed, params: &Params) -> Document {
    let doc = layout::layout(fs, parsed, params);
    let Some(height) = params.fit_height else {
        return doc;
    };
    fit(params.size, height, doc, |size| {
        let params = Params {
            size,
            ..params.clone()
        };
        layout::layout(fs, parsed, &params)
    })
}

// The search behind `fitted_layout`: `full` was laid out at `size`.
fn fit(size: f32, height: f32, full: Document, mut lay: impl FnMut(f32) -> Document) -> Document {
    if full.height <= height {
        return full;
    }
    let floor = (size * 0.3).max(6.0).min(size);
    let smallest = lay(floor);
    if smallest.height > height {
        return smallest;
    }
    // The largest size known to fit, and the smallest known not to.
    let (mut lo, mut hi, mut best) = (floor, size, smallest);
    while hi - lo > 0.5 {
        let mid = ((lo + hi) / 2.0 * 2.0).round() / 2.0;
        if mid <= lo || mid >= hi {
            break;
        }
        let doc = lay(mid);
        if doc.height <= height {
            (lo, best) = (mid, doc);
        } else {
            hi = mid;
        }
    }
    best
}

const MAX_DOWNLOAD: u64 = 20 << 20;

fn download(url: &str) -> Result<Vec<u8>, String> {
    let mut cmd = std::process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    cmd.args(["-sSfL", "--max-time", "20", "--max-filesize"])
        .arg(MAX_DOWNLOAD.to_string())
        .arg("--")
        .arg(url)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn is_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let head = String::from_utf8_lossy(head);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with('<') && (head.contains("<svg") || head.starts_with("<?xml"))
}

pub fn decode_image(
    bytes: &[u8],
    max_width: u32,
    scale: f32,
    fonts: Option<&Arc<Database>>,
) -> Result<ImageData, String> {
    if is_svg(bytes) {
        return decode_svg(bytes, max_width, scale, fonts);
    }
    let image = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let natural = (image.width(), image.height());
    let image = if max_width > 0 && image.width() > max_width {
        let h = (image.height() as u64 * max_width as u64 / image.width() as u64).max(1) as u32;
        image.resize_exact(max_width, h, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgba = image.to_rgba8();
    Ok(ImageData {
        natural,
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn decode_svg(
    bytes: &[u8],
    max_width: u32,
    scale: f32,
    fonts: Option<&Arc<Database>>,
) -> Result<ImageData, String> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    if let Some(fonts) = fonts {
        options.fontdb = fonts.clone();
    }
    let tree = usvg::Tree::from_data(bytes, &options).map_err(|e| e.to_string())?;
    let size = tree.size();
    let natural = (
        size.width().ceil().max(1.0) as u32,
        size.height().ceil().max(1.0) as u32,
    );
    let mut k = scale.max(0.1);
    if max_width > 0 && size.width() * k > max_width as f32 {
        k = max_width as f32 / size.width();
    }
    let (w, h) = (
        (size.width() * k).ceil().clamp(1.0, 8192.0) as u32,
        (size.height() * k).ceil().clamp(1.0, 8192.0) as u32,
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("SVG too large")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(k, k),
        &mut pixmap.as_mut(),
    );
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Ok(ImageData {
        natural,
        width: w,
        height: h,
        rgba,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Anchor(String),
    Web(String),
    File(String),
    Unsupported,
}

pub fn link_target(url: &str) -> LinkTarget {
    let url = url.trim();
    if let Some(anchor) = url.strip_prefix('#') {
        return LinkTarget::Anchor(percent_decode(anchor));
    }
    let lower = url.to_ascii_lowercase();
    if ["http://", "https://", "mailto:"]
        .iter()
        .any(|s| lower.starts_with(s))
    {
        return LinkTarget::Web(url.to_string());
    }
    if url.is_empty() || lower.contains("://") || lower.starts_with("data:") {
        return LinkTarget::Unsupported;
    }
    let path = url.split(['#', '?']).next().unwrap_or(url);
    match path.is_empty() {
        true => LinkTarget::Unsupported,
        false => LinkTarget::File(percent_decode(path)),
    }
}

pub fn resolve_image(md_path: &str, url: &str, distro: &str) -> Option<ImageSource> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(ImageSource::Web(url.to_string()));
    }
    resolve_file(md_path, url, distro).map(ImageSource::File)
}

fn resolve_file(md_path: &str, url: &str, distro: &str) -> Option<PathBuf> {
    let url = url.strip_prefix("file://").unwrap_or(url);
    if url.is_empty() || url.contains("://") || url.starts_with("data:") {
        return None;
    }
    let url = percent_decode(url.split(['?', '#']).next().unwrap_or(url));
    if distro.is_empty() {
        let path = std::path::Path::new(&url);
        return Some(if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::path::Path::new(md_path).parent()?.join(path)
        });
    }
    let joined = if url.starts_with('/') {
        url
    } else {
        let dir = md_path.rsplit_once('/').map_or("", |(d, _)| d);
        format!("{dir}/{url}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let linux = format!("/{}", parts.join("/"));
    Some(if cfg!(windows) {
        PathBuf::from(format!(
            r"\\wsl.localhost\{distro}{}",
            linux.replace('/', "\\")
        ))
    } else {
        PathBuf::from(linux)
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_keeps_the_newest_job_of_each_document() {
        let job = |key, generation| Job {
            key,
            generation,
            text: "".into(),
            highlights: Arc::new([]),
            params: Params {
                width: 0.0,
                scale: 1.0,
                size: 1.0,
                family: None,
                mono: None,
                hinting: false,
                theme: Theme::default(),
                images: HashMap::new(),
                compact: false,
                fit_height: None,
            },
        };
        let mut pending = Vec::new();
        queue(&mut pending, job(DocKey::Pane, 1));
        queue(&mut pending, job(DocKey::Window(1000), 1));
        queue(&mut pending, job(DocKey::Pane, 2));
        queue(&mut pending, job(DocKey::Window(1001), 1));
        let left: Vec<_> = pending.iter().map(|j| (j.key, j.generation)).collect();
        assert_eq!(
            left,
            [
                (DocKey::Window(1000), 1),
                (DocKey::Pane, 2),
                (DocKey::Window(1001), 1)
            ]
        );
    }

    #[test]
    fn fit_finds_the_largest_size_that_fits() {
        // A document whose height is ten times its text size.
        let at = |size: f32| Document {
            height: size * 10.0,
            ..Document::default()
        };
        let tries = std::cell::Cell::new(0);
        let lay = |size: f32| {
            tries.set(tries.get() + 1);
            at(size)
        };
        // Fits already.
        assert_eq!(fit(20.0, 300.0, at(20.0), lay).height, 200.0);
        assert_eq!(tries.get(), 0);
        // 120 pixels high: 12 pixels of text, at most.
        let doc = fit(20.0, 120.0, at(20.0), lay);
        assert!(doc.height <= 120.0 && doc.height >= 115.0, "{}", doc.height);
        assert!(tries.get() < 8, "{}", tries.get());
        // Too small for the floor: the floor.
        assert_eq!(fit(20.0, 10.0, at(20.0), at).height, 60.0);
    }

    #[test]
    fn decodes_highlights_in_groups_of_six() {
        let values: Vec<Value> = [1, 2, 1, 6, 0xff0000, 3, 9]
            .into_iter()
            .map(Value::from)
            .collect();
        let hl = parse_highlights(&values);
        assert_eq!(hl.len(), 1);
        assert_eq!(
            (hl[0].start, hl[0].end, hl[0].color),
            ((1, 2), (1, 6), 0xff0000)
        );
        assert!(hl[0].bold && hl[0].italic);
    }

    #[test]
    fn resolves_image_paths() {
        let r = |md: &str, url: &str, distro: &str| match resolve_image(md, url, distro)? {
            ImageSource::File(p) => Some(p.to_string_lossy().into_owned()),
            ImageSource::Web(u) => Some(u),
        };
        let wsl = |linux: &str| {
            if cfg!(windows) {
                format!(r"\\wsl.localhost\cachyos{}", linux.replace('/', "\\"))
            } else {
                linux.to_string()
            }
        };
        assert_eq!(
            r("/home/j/docs/a.md", "img/b.png", "cachyos"),
            Some(wsl("/home/j/docs/img/b.png"))
        );
        assert_eq!(
            r("/home/j/docs/a.md", "../x%20y.png", "cachyos"),
            Some(wsl("/home/j/x y.png"))
        );
        assert_eq!(
            r("/home/j/docs/a.md", "/tmp/c.png", "cachyos"),
            Some(wsl("/tmp/c.png"))
        );
        assert_eq!(
            r("/home/j/a.md", "https://x.org/a.png", "cachyos"),
            Some("https://x.org/a.png".into())
        );
        assert_eq!(r("/home/j/a.md", "ftp://x.org/a.png", "cachyos"), None);
        assert_eq!(
            r("/home/j/a.md", "pic.png", ""),
            // No distro: a native path, joined with the platform's separator.
            Some(
                std::path::Path::new("/home/j")
                    .join("pic.png")
                    .to_string_lossy()
                    .into_owned()
            )
        );
    }

    #[test]
    fn scroll_follows_the_top_line_then_reaches_the_end() {
        let doc = Document {
            height: 3000.0,
            anchors: vec![(0, 0.0), (100, 1000.0), (200, 2000.0), (300, 3000.0)],
            ..Document::default()
        };
        let max = 2000.0;
        assert_eq!(scroll_for_view(&doc, (101, 150, 300), max), 1000.0);
        assert_eq!(scroll_for_view(&doc, (1, 50, 300), max), 0.0);
        assert_eq!(scroll_for_view(&doc, (251, 300, 300), max), max);
        let mid = scroll_for_view(&doc, (226, 275, 300), max);
        assert!(mid > 2000.0 * 0.5 && mid <= max, "{mid}");
        assert_eq!(scroll_for_view(&doc, (1, 10, 10), 0.0), 0.0);
    }

    #[test]
    fn link_targets() {
        assert_eq!(
            link_target("#My%20Title"),
            LinkTarget::Anchor("My Title".into())
        );
        assert_eq!(
            link_target("https://x.org/a?b#c"),
            LinkTarget::Web("https://x.org/a?b#c".into())
        );
        assert_eq!(
            link_target("docs/a%20b.md#intro"),
            LinkTarget::File("docs/a b.md".into())
        );
        assert_eq!(link_target("ftp://x"), LinkTarget::Unsupported);
    }

    #[test]
    fn decodes_svg_with_text() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="20">
            <rect width="90" height="20" fill="#4c1"/>
            <text x="5" y="14" font-family="sans-serif" font-size="11">build</text></svg>"##;
        assert!(is_svg(svg));
        let img = decode_image(svg, 1000, 2.0, None).unwrap();
        assert_eq!(img.natural, (90, 20));
        assert_eq!((img.width, img.height), (180, 40));
        assert_eq!(img.rgba.len(), 180 * 40 * 4);
        assert_eq!(&img.rgba[..4], &[0x44, 0xcc, 0x11, 0xff]);
        let small = decode_image(svg, 45, 2.0, None).unwrap();
        assert_eq!((small.width, small.height), (45, 10));
    }

    #[test]
    fn mixes_colors() {
        assert_eq!(mix(0xffffff, 0x000000, 0.5), 0x808080);
        assert_eq!(mix(0x102030, 0x102030, 0.3), 0x102030);
    }
}
