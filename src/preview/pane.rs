// The preview pane: the markdown preview's place in the window.
//
// `Pane` owns whether the pane is open and how wide, the document drawn in it,
// its scroll (the target and the eased position), when it is laid out again,
// and the loading of the document's images into the `ImageStore`. App feeds it
// events and carries out the `Effect`s it returns; the renderer paints what
// `paint` gives it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cosmic_text::fontdb::Database;

use super::layout::{Document, Params};
use super::{ImageSource, LinkTarget, Preview, PreviewEvent, PreviewMsg, Sink};
use crate::geometry::{Geometry, Rect};
use crate::images::ImageStore;
use crate::kitty::Source;

// How the preview's text looks: from the fonts, the zoom, the config and the
// editor's colours. App gives it again whenever one of those may have changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub scale: f32,
    // The preview's text size, in pixels.
    pub size: f32,
    pub family: Option<String>,
    pub mono: Option<String>,
    pub hinting: bool,
    // The editor's default colours, for those the colorscheme leaves out.
    pub fg: u32,
    pub bg: u32,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    // The pane opened, closed or changed width: the grid needs resizing.
    Resize,
    Redraw,
    // Moves nvim's cursor to `line` of the previewed buffer, 1-based.
    GotoLine(u32),
    // Opens a file a link points to, relative to the previewed file.
    OpenFile(String),
    OpenUrl(String),
}

// What the renderer draws: `doc` at `rect`, scrolled by `scroll` pixels.
pub struct Paint<'a> {
    pub rect: Rect,
    pub doc: &'a Arc<Document>,
    pub scroll: f32,
}

pub struct Pane {
    preview: Preview,
    // The pane's share of the window's width while it is open.
    width: f32,
    rect: Option<Rect>,
    look: Option<Look>,
    // Whether the layout's inputs changed since it was last asked for.
    stale: bool,
    // The eased scroll position, and when it was last stepped.
    scroll: f32,
    tick: Option<Instant>,
}

impl Pane {
    pub fn new(sink: Sink, width: f32) -> Self {
        Self {
            preview: Preview::new(sink),
            width,
            rect: None,
            look: None,
            stale: true,
            scroll: 0.0,
            tick: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.preview.open
    }

    // The pane's share of the window's width: 0 while it is closed.
    pub fn fraction(&self) -> f32 {
        if self.preview.open { self.width } else { 0.0 }
    }

    pub fn doc(&self) -> Option<&Document> {
        self.preview.doc.as_deref().filter(|_| self.is_open())
    }

    // The eased scroll position, in pixels from the document's top.
    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    pub fn paint(&self) -> Option<Paint<'_>> {
        let doc = self.preview.doc.as_ref().filter(|_| self.is_open())?;
        Some(Paint {
            rect: self.rect?,
            doc,
            scroll: self.scroll,
        })
    }

    // The `preview-width` option.
    pub fn set_width(&mut self, width: f32) -> Vec<Effect> {
        if width == self.width {
            return vec![];
        }
        self.width = width;
        match self.is_open() {
            true => vec![Effect::Resize, Effect::Redraw],
            false => vec![],
        }
    }

    // The window's split, after a resize or a change of font, scale or width.
    pub fn set_geometry(&mut self, geometry: &Geometry) {
        let rect = geometry.panel_rect().filter(|_| self.is_open());
        if rect == self.rect {
            return;
        }
        if rect.map(|r| r.w) != self.rect.map(|r| r.w) {
            self.stale = true;
        }
        self.rect = rect;
        // Jump to the new position rather than ease to it.
        self.tick = None;
    }

    pub fn set_look(&mut self, look: Look) {
        if self.look.as_ref() != Some(&look) {
            self.look = Some(look);
            self.stale = true;
        }
    }

    // A notification from the preview's nvim-side Lua.
    pub fn on_nvim(&mut self, event: PreviewEvent, images: &mut ImageStore) -> Vec<Effect> {
        if !matches!(event, PreviewEvent::View { .. }) {
            self.stale = true;
        }
        let epoch = self.preview.image_epoch;
        let toggled = self.preview.apply(event);
        if epoch != self.preview.image_epoch || !self.is_open() {
            images.clear_preview();
        }
        let mut out = vec![Effect::Redraw];
        if toggled {
            self.tick = None;
            out.insert(0, Effect::Resize);
        }
        out
    }

    // A layout or a download, from the preview's threads.
    pub fn on_msg(&mut self, msg: PreviewMsg, images: &mut ImageStore) -> Vec<Effect> {
        match msg {
            PreviewMsg::Laid(generation, doc) => {
                let missing = doc.missing_images.clone();
                if !self.preview.laid(generation, doc) {
                    return vec![];
                }
                self.load_images(missing, images);
            }
            PreviewMsg::Downloaded { epoch, url, bytes } => {
                if epoch != self.preview.image_epoch {
                    return vec![];
                }
                match bytes {
                    Ok(bytes) => images.load_preview(&url, Source::Data(bytes)),
                    Err(err) => {
                        log::warn!("preview: image {url} not downloaded: {err}");
                        images.fail_preview(&url);
                        self.stale = true;
                    }
                }
            }
        }
        vec![Effect::Redraw]
    }

    // The image store learnt the size of one of the document's images.
    pub fn image_sized(&mut self) {
        self.stale = true;
    }

    // Starts loading the document's images that the store does not have yet.
    fn load_images(&mut self, urls: Vec<String>, images: &mut ImageStore) {
        images.set_fonts(|| self.preview.svg_fonts());
        for url in urls {
            if !images.want_preview(&url) {
                continue;
            }
            match self.preview.image_source(&url) {
                Some(ImageSource::File(path)) => images.load_preview(&url, Source::File(path)),
                Some(ImageSource::Web(web)) => self.preview.download(url, web),
                None => {
                    log::info!("preview: unsupported image: {url}");
                    images.fail_preview(&url);
                    self.stale = true;
                }
            }
        }
    }

    // Asks for a new layout if one of its inputs changed. `fonts` gives the
    // font database, the first time only.
    pub fn layout(&mut self, images: &ImageStore, fonts: impl FnOnce() -> (String, Database)) {
        if !self.stale || !self.is_open() {
            return;
        }
        let (Some(look), Some(Rect { w: width, .. })) = (&self.look, self.rect) else {
            return;
        };
        let params = Params {
            width,
            scale: look.scale,
            size: look.size,
            family: look.family.clone(),
            mono: look.mono.clone(),
            hinting: look.hinting,
            theme: self.preview.theme(look.fg, look.bg),
            images: images.preview_sizes(),
        };
        self.preview.request_layout(params, fonts);
        self.stale = false;
    }

    // Scrolls by `dy` pixels, from where the pane is headed or, if it follows
    // nvim, from where it is now.
    pub fn wheel(&mut self, dy: f32) -> Vec<Effect> {
        let Some(Rect { h: height, .. }) = self.rect else {
            return vec![];
        };
        self.preview.scroll_by(self.scroll, dy, height);
        vec![Effect::Redraw]
    }

    // A click at a point of the document.
    pub fn click(&mut self, x: f32, y: f32) -> Vec<Effect> {
        let Some(doc) = self.doc() else {
            return vec![];
        };
        let Some(url) = doc.link_at(x, y) else {
            return vec![Effect::GotoLine(doc.line_at(y) + 1)];
        };
        match super::link_target(url) {
            LinkTarget::Anchor(anchor) => {
                let Some(target) = doc.target(&anchor) else {
                    return vec![];
                };
                let line = self.look.as_ref().map_or(0.0, |l| l.size);
                self.preview.manual_scroll = Some((target - line).max(0.0));
                vec![Effect::Redraw]
            }
            LinkTarget::Web(url) => vec![Effect::OpenUrl(url)],
            LinkTarget::File(path) => vec![Effect::OpenFile(path)],
            LinkTarget::Unsupported => {
                log::info!("preview: unsupported link: {url}");
                vec![]
            }
        }
    }

    // Moves the scroll position toward its target, easing over `duration`.
    // Returns whether it is still on its way.
    pub fn tick(&mut self, now: Instant, duration: Duration) -> bool {
        let (Some(Rect { h: height, .. }), true) = (self.rect, self.doc().is_some()) else {
            self.tick = None;
            return false;
        };
        let target = self.preview.target_scroll(height);
        let tau = duration.as_secs_f32() / 3.0;
        let mut animating = false;
        match self.tick {
            Some(tick) if tau > 0.0 => {
                let dt = now.saturating_duration_since(tick).as_secs_f32();
                self.scroll += (target - self.scroll) * (1.0 - (-dt / tau).exp());
                if (target - self.scroll).abs() < 0.5 {
                    self.scroll = target;
                } else {
                    animating = true;
                }
            }
            _ => self.scroll = target,
        }
        self.tick = Some(now);
        animating
    }

    // Closes the pane and drops its document and images, for a new server.
    pub fn reset(&mut self, images: &mut ImageStore) -> Vec<Effect> {
        self.preview.reset();
        images.clear_preview();
        self.rect = None;
        self.stale = true;
        self.scroll = 0.0;
        self.tick = None;
        vec![Effect::Resize, Effect::Redraw]
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::images::{Done, Job};
    use crate::preview::layout::Link;

    const MS: Duration = Duration::from_millis(1);
    const EASE: Duration = Duration::from_millis(300);

    struct Fixture {
        pane: Pane,
        images: ImageStore,
        jobs: Rc<RefCell<Vec<Job>>>,
    }

    fn fixture() -> Fixture {
        let jobs = Rc::new(RefCell::new(Vec::new()));
        let log = jobs.clone();
        Fixture {
            // The tests hand layouts to the pane themselves.
            pane: Pane::new(Arc::new(|_| {}), 0.5),
            images: ImageStore::new(move |job| log.borrow_mut().push(job)),
            jobs,
        }
    }

    fn geometry(panel: f32) -> Geometry {
        Geometry {
            surface: (800, 200),
            cell: crate::geometry::CellSize {
                width: 10.0,
                height: 20.0,
            },
            panel,
        }
    }

    fn look() -> Look {
        Look {
            scale: 1.0,
            size: 20.0,
            family: None,
            mono: None,
            hinting: false,
            fg: 0xffffff,
            bg: 0,
        }
    }

    fn text(path: &str, text: &str) -> PreviewEvent {
        PreviewEvent::Text {
            path: path.into(),
            distro: String::new(),
            text: text.into(),
            highlights: Arc::new([]),
        }
    }

    fn view(topline: u32, botline: u32, lines: u32) -> PreviewEvent {
        PreviewEvent::View {
            topline,
            botline,
            lines,
        }
    }

    // A document 1000 pixels high, 100 lines of 10 pixels.
    fn doc() -> Document {
        Document {
            height: 1000.0,
            anchors: vec![(0, 0.0), (100, 1000.0)],
            targets: vec![("intro".into(), 500.0)],
            links: vec![
                link(0.0, 100.0, "#intro"),
                link(0.0, 200.0, "https://example.com"),
                link(0.0, 300.0, "other.md#x"),
            ],
            missing_images: vec!["a.png".into()],
            ..Document::default()
        }
    }

    fn link(x: f32, y: f32, url: &str) -> Link {
        Link {
            x,
            y,
            w: 50.0,
            h: 10.0,
            url: url.into(),
        }
    }

    fn fonts() -> (String, Database) {
        ("en-US".into(), Database::new())
    }

    impl Fixture {
        fn nvim(&mut self, event: PreviewEvent) -> Vec<Effect> {
            let out = self.pane.on_nvim(event, &mut self.images);
            if out.contains(&Effect::Resize) {
                self.pane.set_geometry(&geometry(self.pane.fraction()));
            }
            out
        }

        fn layout(&mut self) {
            self.pane.layout(&self.images, fonts);
        }

        fn layouts(&self) -> u64 {
            self.pane.preview.generation
        }

        // Opens `path` with the document `doc` laid out.
        fn open(&mut self, path: &str) {
            self.pane.set_look(look());
            self.nvim(PreviewEvent::Open(true));
            self.nvim(text(path, "# a\n"));
            self.nvim(view(1, 10, 100));
            self.layout();
            let generation = self.layouts();
            self.pane.on_msg(
                PreviewMsg::Laid(generation, Arc::new(doc())),
                &mut self.images,
            );
        }

        fn loads(&self) -> Vec<u64> {
            self.jobs
                .borrow()
                .iter()
                .filter_map(|job| match job {
                    Job::Load(serial, _) => Some(*serial),
                    _ => None,
                })
                .collect()
        }

        fn forgot(&self) -> usize {
            (self.jobs.borrow().iter())
                .filter(|job| matches!(job, Job::Forget(_)))
                .count()
        }
    }

    #[test]
    fn opening_and_closing_resize_the_grid() {
        let mut f = fixture();
        assert_eq!(f.pane.fraction(), 0.0);
        assert!(f.nvim(PreviewEvent::Open(true)).contains(&Effect::Resize));
        assert_eq!(f.pane.fraction(), 0.5);
        // Opening again changes nothing.
        assert!(!f.nvim(PreviewEvent::Open(true)).contains(&Effect::Resize));
        assert!(f.nvim(PreviewEvent::Open(false)).contains(&Effect::Resize));
        assert_eq!(f.pane.fraction(), 0.0);
        assert!(f.pane.paint().is_none());
    }

    #[test]
    fn closing_clears_the_preview_images() {
        let mut f = fixture();
        f.open("/docs/a.md");
        assert_eq!(f.loads().len(), 1);
        assert!(f.pane.paint().is_some());
        f.nvim(PreviewEvent::Open(false));
        assert_eq!(f.forgot(), 1);
        assert!(f.images.want_preview("a.png"), "the image is not known");
    }

    #[test]
    fn a_new_width_resizes_only_while_open() {
        let mut f = fixture();
        assert_eq!(f.pane.set_width(0.4), []);
        f.nvim(PreviewEvent::Open(true));
        // Opening uses the width set while closed.
        assert_eq!(f.pane.fraction(), 0.4);
        assert_eq!(f.pane.set_width(0.3), [Effect::Resize, Effect::Redraw]);
        assert_eq!(f.pane.fraction(), 0.3);
        assert_eq!(f.pane.set_width(0.3), []);
    }

    #[test]
    fn a_new_path_clears_images_and_the_manual_scroll() {
        let mut f = fixture();
        f.open("/docs/a.md");
        f.pane.tick(Instant::now(), EASE);
        f.pane.wheel(100.0);
        assert_eq!(f.pane.preview.manual_scroll, Some(100.0));

        // The same file, edited: both stay.
        f.nvim(text("/docs/a.md", "# a\nb\n"));
        assert_eq!(f.pane.preview.manual_scroll, Some(100.0));
        assert_eq!(f.forgot(), 0);

        // Another file: both go.
        f.nvim(text("/docs/b.md", "# b\n"));
        assert_eq!(f.pane.preview.manual_scroll, None);
        assert_eq!(f.forgot(), 1);
        assert!(f.images.want_preview("a.png"));
    }

    #[test]
    fn the_wheel_scrolls_from_the_eased_position_and_clamps() {
        let mut f = fixture();
        f.open("/docs/a.md");
        let t0 = Instant::now();
        // The first step jumps to the top line.
        assert!(!f.pane.tick(t0, EASE));
        assert_eq!(f.pane.scroll(), 0.0);

        // Following nvim down eases toward line 50.
        f.nvim(view(50, 59, 100));
        assert!(f.pane.tick(t0 + 16 * MS, EASE));
        let eased = f.pane.scroll();
        assert!(eased > 0.0 && eased < 490.0, "{eased}");

        // The wheel starts from where the pane is, not where it is headed.
        f.pane.wheel(20.0);
        assert_eq!(f.pane.preview.manual_scroll, Some(eased + 20.0));

        // The end of the document is 1000 - 200 pixels down.
        f.pane.wheel(10_000.0);
        assert_eq!(f.pane.preview.manual_scroll, Some(800.0));
        f.pane.wheel(-10_000.0);
        assert_eq!(f.pane.preview.manual_scroll, Some(0.0));

        // Easing ends at the target.
        f.pane.wheel(300.0);
        let mut t = t0 + 16 * MS;
        while f.pane.tick(t, EASE) {
            t += 16 * MS;
        }
        assert_eq!(f.pane.scroll(), 300.0);
    }

    #[test]
    fn clicks_follow_links_or_move_the_cursor() {
        let mut f = fixture();
        f.open("/docs/a.md");
        // An anchor scrolls to its heading, less one line.
        assert_eq!(f.pane.click(5.0, 105.0), [Effect::Redraw]);
        assert_eq!(f.pane.preview.manual_scroll, Some(480.0));
        assert_eq!(
            f.pane.click(5.0, 205.0),
            [Effect::OpenUrl("https://example.com".into())]
        );
        assert_eq!(
            f.pane.click(5.0, 305.0),
            [Effect::OpenFile("other.md".into())]
        );
        // Text sends nvim to its line.
        assert_eq!(f.pane.click(200.0, 425.0), [Effect::GotoLine(43)]);
    }

    #[test]
    fn layout_is_asked_for_once_per_input() {
        let mut f = fixture();
        f.pane.set_look(look());
        f.nvim(PreviewEvent::Open(true));
        // No text yet.
        f.layout();
        assert_eq!(f.layouts(), 0);

        f.nvim(text("/docs/a.md", "# a\n"));
        f.layout();
        f.layout();
        assert_eq!(f.layouts(), 1);

        // The same look, the same window, or a scroll in nvim: nothing new.
        f.pane.set_look(look());
        f.pane.set_geometry(&geometry(0.5));
        f.nvim(view(5, 10, 100));
        f.layout();
        assert_eq!(f.layouts(), 1);

        // Another look or width: a new layout.
        f.pane.set_look(Look {
            size: 24.0,
            ..look()
        });
        f.layout();
        assert_eq!(f.layouts(), 2);
        f.pane.set_width(0.25);
        f.pane.set_geometry(&geometry(0.25));
        f.layout();
        assert_eq!(f.layouts(), 3);

        // An image's size arrives: a new layout makes room for it.
        f.pane
            .on_msg(PreviewMsg::Laid(3, Arc::new(doc())), &mut f.images);
        let serial = f.loads()[0];
        assert!(f.images.done(Done::Loaded(serial, Ok((40, 30)))));
        f.pane.image_sized();
        f.layout();
        assert_eq!(f.layouts(), 4);
        f.layout();
        assert_eq!(f.layouts(), 4);
    }

    #[test]
    fn an_old_layout_or_download_is_dropped() {
        let mut f = fixture();
        f.open("/docs/a.md");
        assert_eq!(
            f.pane.on_msg(
                PreviewMsg::Laid(0, Arc::new(Document::default())),
                &mut f.images
            ),
            []
        );
        assert_eq!(f.pane.doc().map(|d| d.height), Some(1000.0));
        f.nvim(text("/docs/b.md", "# b\n"));
        let late = PreviewMsg::Downloaded {
            epoch: 0,
            url: "https://example.com/a.png".into(),
            bytes: Ok(vec![1, 2, 3]),
        };
        assert_eq!(f.pane.on_msg(late, &mut f.images), []);
    }

    #[test]
    fn reattaching_closes_the_pane_and_drops_everything() {
        let mut f = fixture();
        f.open("/docs/a.md");
        f.pane.wheel(100.0);
        assert_eq!(
            f.pane.reset(&mut f.images),
            [Effect::Resize, Effect::Redraw]
        );
        assert!(!f.pane.is_open());
        assert_eq!(f.pane.fraction(), 0.0);
        assert!(f.pane.doc().is_none());
        assert_eq!(f.pane.preview.manual_scroll, None);
        assert_eq!(f.forgot(), 1);
        // Opening again needs the text again.
        f.nvim(PreviewEvent::Open(true));
        assert!(f.pane.paint().is_none());
    }
}
