// Image residency: kitty graphics from snacks.image and images from Neovim's
// vim.ui.img, drawn in the editor grid, and the markdown preview's images.
//
// The store owns an image from the moment nvim sends it until it is forgotten:
// the protocol state, the placements, decoding and fitting on a worker, and the
// fitted pictures. The renderer asks it for drawables. A lookup that misses asks
// the worker to fit, once. Each loaded picture gets a fresh serial, so a fit that
// arrives for a forgotten picture matches nothing and is dropped. Dropping a
// fitted picture is enough to evict it from the GPU atlas, which only holds weak
// references.
//
// Markdown images are keyed by document and url. Their natural size comes back from the
// worker, for layout. While a preview image waits for a fit at a new size, the
// lookup hands out an older fit of it to stretch, and once the new fit is drawn
// the older one is dropped.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::channel;

use cosmic_text::fontdb::Database;
use image::RgbaImage;
use image::imageops::FilterType;

use crate::kitty::{self, Kitty, Placements, Source};
use crate::markdown::DocKey;
use crate::markdown::layout::ImageSize;
use crate::ui_img::{self, UiImage};

// The largest box a grid picture is fitted to.
const MAX_FIT: u32 = 2000;
// The largest box a preview image is fitted to: a texture's limit.
const MAX_TEXTURE: u32 = 8192;

// One loaded picture. A new load under the same id gets a new serial.
pub type Serial = u64;

// A picture fitted to a box of pixels.
pub type FitKey = (Serial, u32, u32);

#[derive(Debug)]
pub struct Fitted {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

// Work for the worker port.
#[derive(Debug)]
pub enum Job {
    Load(Serial, Source),
    Fit(FitKey),
    Forget(Serial),
    // The fonts for text in SVG pictures.
    Fonts(Arc<Database>),
}

// What the worker hands back to the UI thread.
#[derive(Debug)]
pub enum Done {
    // A picture was decoded, with its natural size, or was not.
    Loaded(Serial, Result<(u32, u32), String>),
    Fitted(FitKey, Arc<Fitted>),
}

// A markdown preview image.
#[derive(Debug, Default)]
struct PreviewImage {
    // None while its bytes are on their way, or when it has none.
    serial: Option<Serial>,
    // None until the worker has decoded it.
    size: Option<ImageSize>,
}

// A vim.ui.img picture ready to draw, in pixels from the grid's origin.
pub struct UiDrawable {
    pub x: f32,
    pub y: f32,
    pub image: Arc<Fitted>,
}

pub struct ImageStore {
    kitty: Kitty,
    placements: Placements,
    kitty_ids: HashMap<u32, Serial>,
    ui: BTreeMap<u32, UiImage>,
    preview: HashMap<(DocKey, String), PreviewImage>,
    next: Serial,
    // None while a fit is on its way, or for a box too large to fit to.
    fits: RefCell<HashMap<FitKey, Option<Arc<Fitted>>>>,
    // The preview fits asked for since the last `end_frame`.
    preview_used: RefCell<HashSet<FitKey>>,
    fonts: bool,
    worker: Box<dyn Fn(Job)>,
    revision: u64,
}

impl ImageStore {
    // A store whose worker thread hands its results to `sink`, which passes
    // them back to `done` on the UI thread.
    pub fn spawn(sink: impl Fn(Done) + Send + 'static) -> Self {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new()
            .name("images".into())
            .spawn(move || work(rx, sink));
        if let Err(err) = spawned {
            log::error!("images: thread not started: {err}");
        }
        Self::new(move |job| {
            let _ = tx.send(job);
        })
    }

    pub fn new(worker: impl Fn(Job) + 'static) -> Self {
        Self {
            kitty: Kitty::default(),
            placements: Placements::default(),
            kitty_ids: HashMap::new(),
            ui: BTreeMap::new(),
            preview: HashMap::new(),
            next: 0,
            fits: RefCell::new(HashMap::new()),
            preview_used: RefCell::new(HashSet::new()),
            fonts: false,
            worker: Box::new(worker),
            revision: 0,
        }
    }

    // Changes whenever cells that show kitty pictures may draw differently.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    // Returns whether the window needs a redraw.
    pub fn on_kitty(&mut self, event: kitty::Event) -> bool {
        match event {
            kitty::Event::Distro(distro) => {
                self.kitty.set_distro(distro);
                false
            }
            kitty::Event::Data(data) => {
                let outcome = self.kitty.feed(&data, &mut self.placements);
                let changed = outcome.placements_changed || !outcome.loads.is_empty();
                for (id, source) in outcome.loads {
                    let serial = self.load(source);
                    if let Some(old) = self.kitty_ids.insert(id, serial) {
                        self.forget(old);
                    }
                }
                if changed {
                    self.revision += 1;
                }
                changed
            }
        }
    }

    // Returns whether the window needs a redraw.
    pub fn on_ui_img(&mut self, event: ui_img::Event) -> bool {
        use ui_img::Event;
        match event {
            Event::Set {
                id,
                opts,
                data: Some(data),
            } => {
                let natural = ui_img::natural_size(&data);
                if natural.is_none() {
                    log::warn!("vim.ui.img: image {id} has no readable size");
                }
                let serial = self.load(Source::Data(data));
                let img = UiImage {
                    serial,
                    opts,
                    natural,
                };
                if let Some(old) = self.ui.insert(id, img) {
                    self.forget(old.serial);
                }
            }
            Event::Set {
                id,
                opts,
                data: None,
            } => {
                if let Some(img) = self.ui.get_mut(&id) {
                    img.opts = opts;
                }
            }
            Event::Del(Some(id)) => {
                if let Some(old) = self.ui.remove(&id) {
                    self.forget(old.serial);
                }
            }
            Event::Del(None) => {
                for old in std::mem::take(&mut self.ui).into_values() {
                    self.forget(old.serial);
                }
            }
        }
        true
    }

    // A result from the worker. Returns whether the window needs a redraw.
    pub fn done(&mut self, done: Done) -> bool {
        match done {
            Done::Loaded(serial, result) => self.loaded(serial, result),
            Done::Fitted(key, image) => self.fitted(key, image),
        }
    }

    // Returns whether a preview image changed size, and needs a new layout.
    fn loaded(&mut self, serial: Serial, result: Result<(u32, u32), String>) -> bool {
        let Some(((_, url), img)) = self
            .preview
            .iter_mut()
            .find(|(_, img)| img.serial == Some(serial))
        else {
            return false;
        };
        img.size = Some(match result {
            Ok((w, h)) => ImageSize::Ready(w, h),
            Err(err) => {
                log::warn!("preview: image {url} not loaded: {err}");
                ImageSize::Failed
            }
        });
        true
    }

    // A fit from the worker. Returns whether it is still wanted.
    fn fitted(&mut self, key: FitKey, image: Arc<Fitted>) -> bool {
        let mut fits = self.fits.borrow_mut();
        let Some(entry @ None) = fits.get_mut(&key) else {
            return false;
        };
        *entry = Some(image);
        drop(fits);
        if !self.is_preview(key.0) {
            self.revision += 1;
        }
        true
    }

    // Asks for preview image `url`, once. Returns whether this is the first
    // time: the caller then gives its bytes to `load_preview` or calls
    // `fail_preview`.
    pub fn want_preview(&mut self, doc: DocKey, url: &str) -> bool {
        let key = (doc, url.to_string());
        if self.preview.contains_key(&key) {
            return false;
        }
        self.preview.insert(key, PreviewImage::default());
        true
    }

    // The bytes of a preview image that was wanted.
    pub fn load_preview(&mut self, doc: DocKey, url: &str, source: Source) {
        let key = (doc, url.to_string());
        if !self
            .preview
            .get(&key)
            .is_some_and(|img| img.serial.is_none())
        {
            return;
        }
        let serial = self.load(source);
        if let Some(img) = self.preview.get_mut(&key) {
            img.serial = Some(serial);
        }
    }

    // A preview image that was wanted and that has no bytes.
    pub fn fail_preview(&mut self, doc: DocKey, url: &str) {
        if let Some(img) = self.preview.get_mut(&(doc, url.to_string())) {
            img.size = Some(ImageSize::Failed);
        }
    }

    // Forgets the images of document `doc`, for another file or a closed
    // document.
    pub fn clear_preview(&mut self, doc: DocKey) {
        let mut serials = Vec::new();
        self.preview.retain(|(d, _), img| {
            if *d != doc {
                return true;
            }
            serials.extend(img.serial);
            false
        });
        let used = self.preview_used.get_mut();
        used.retain(|key| !serials.contains(&key.0));
        for serial in serials {
            self.forget(serial);
        }
    }

    // The sizes of document `doc`'s images known so far, for layout.
    pub fn preview_sizes(&self, doc: DocKey) -> HashMap<String, ImageSize> {
        self.preview
            .iter()
            .filter(|((d, _), _)| *d == doc)
            .filter_map(|((_, url), img)| Some((url.clone(), img.size?)))
            .collect()
    }

    // Fonts for text in SVG pictures. Only the first ones are kept.
    pub fn set_fonts(&mut self, fonts: impl FnOnce() -> Option<Arc<Database>>) {
        if self.fonts {
            return;
        }
        if let Some(fonts) = fonts() {
            self.fonts = true;
            (self.worker)(Job::Fonts(fonts));
        }
    }

    // Preview image `url` for a box of `w` x `h` pixels: the fit for that box,
    // or while it is on its way, an older fit to stretch. The bool tells which.
    pub fn preview(&self, doc: DocKey, url: &str, w: u32, h: u32) -> Option<(Arc<Fitted>, bool)> {
        let img = self.preview.get(&(doc, url.to_string()))?;
        let serial = img
            .serial
            .filter(|_| matches!(img.size, Some(ImageSize::Ready(..))))?;
        let key = (serial, w.min(MAX_TEXTURE), h.min(MAX_TEXTURE));
        self.preview_used.borrow_mut().insert(key);
        if let Some(image) = self.get(key, MAX_TEXTURE) {
            return Some((image, true));
        }
        let fits = self.fits.borrow();
        let (stale, image) = fits
            .iter()
            .filter(|(k, _)| k.0 == serial)
            .filter_map(|(k, image)| Some((*k, image.clone()?)))
            .max_by_key(|(k, _)| (k.1 as u64 * k.2 as u64, k.1, k.2))?;
        self.preview_used.borrow_mut().insert(stale);
        Some((image, false))
    }

    // Drops the fits of preview images that were drawn since the last call
    // and that a fit drawn or asked for since then replaces: the fits of an
    // image at its old sizes, and requests for sizes that are gone.
    pub fn end_frame(&mut self) {
        let used = std::mem::take(self.preview_used.get_mut());
        let fits = self.fits.get_mut();
        let drawn: HashSet<Serial> = used
            .iter()
            .filter(|key| fits.get(key).is_some_and(Option::is_some))
            .map(|key| key.0)
            .collect();
        if drawn.is_empty() {
            return;
        }
        fits.retain(|key, _| !drawn.contains(&key.0) || used.contains(key));
    }

    // Drops everything, for a new server.
    pub fn reset(&mut self) {
        let serials: Vec<Serial> = self
            .kitty_ids
            .drain()
            .map(|(_, s)| s)
            .chain(
                std::mem::take(&mut self.ui)
                    .into_values()
                    .map(|img| img.serial),
            )
            .chain(self.preview.drain().filter_map(|(_, img)| img.serial))
            .collect();
        for serial in serials {
            self.forget(serial);
        }
        self.preview_used.get_mut().clear();
        self.kitty = Kitty::default();
        self.placements = Placements::default();
        self.revision += 1;
    }

    // The picture for a cell of kitty placement `placement` of image `id`, fitted
    // to the placement's box. None while it is not there yet.
    pub fn kitty(&self, id: u32, placement: u32, cell: (u32, u32)) -> Option<Arc<Fitted>> {
        let (cols, rows) = self.placements.get(id, placement)?;
        let serial = *self.kitty_ids.get(&id)?;
        self.get(
            (serial, cols as u32 * cell.0, rows as u32 * cell.1),
            MAX_FIT,
        )
    }

    // The vim.ui.img pictures that are ready, bottom first.
    pub fn ui(&self, cell: (f32, f32)) -> Vec<UiDrawable> {
        let mut imgs: Vec<_> = self.ui.values().collect();
        imgs.sort_by_key(|img| img.opts.zindex);
        imgs.into_iter()
            .filter_map(|img| {
                let (w, h) = img.box_px(cell)?;
                let image = self.get((img.serial, w, h), MAX_FIT)?;
                Some(UiDrawable {
                    x: (img.opts.col - 1) as f32 * cell.0 + image.x as f32,
                    y: (img.opts.row - 1) as f32 * cell.1 + image.y as f32,
                    image,
                })
            })
            .collect()
    }

    // A fit, asked of the worker on the first miss. A box larger than `limit`
    // is never fitted.
    fn get(&self, key: FitKey, limit: u32) -> Option<Arc<Fitted>> {
        let mut fits = self.fits.borrow_mut();
        match fits.get(&key) {
            Some(entry) => entry.clone(),
            None => {
                fits.insert(key, None);
                let (_, w, h) = key;
                if w == 0 || h == 0 || w > limit || h > limit {
                    log::warn!("images: {w}x{h} is too large to draw");
                } else {
                    (self.worker)(Job::Fit(key));
                }
                None
            }
        }
    }

    fn is_preview(&self, serial: Serial) -> bool {
        self.preview.values().any(|img| img.serial == Some(serial))
    }

    fn load(&mut self, source: Source) -> Serial {
        self.next += 1;
        (self.worker)(Job::Load(self.next, source));
        self.next
    }

    fn forget(&mut self, serial: Serial) {
        self.fits.get_mut().retain(|key, _| key.0 != serial);
        (self.worker)(Job::Forget(serial));
        // Lets the atlas drop the forgotten picture.
        self.revision += 1;
    }
}

fn work(rx: std::sync::mpsc::Receiver<Job>, sink: impl Fn(Done)) {
    let mut images: HashMap<Serial, RgbaImage> = HashMap::new();
    let mut fonts = None;
    while let Ok(job) = rx.recv() {
        match job {
            Job::Load(serial, source) => {
                let started = std::time::Instant::now();
                let result = decode(source, fonts.as_ref()).map(|(natural, image)| {
                    log::debug!(
                        "images: {serial} is {}x{}, decoded in {:?}",
                        image.width(),
                        image.height(),
                        started.elapsed()
                    );
                    images.insert(serial, image);
                    natural
                });
                if let Err(err) = &result {
                    log::debug!("images: {serial}: {err}");
                }
                sink(Done::Loaded(serial, result));
            }
            Job::Forget(serial) => {
                images.remove(&serial);
            }
            Job::Fit(key) => {
                if let Some(image) = images.get(&key.0) {
                    sink(Done::Fitted(key, Arc::new(fit(image, key.1, key.2))));
                }
            }
            Job::Fonts(db) => fonts = Some(db),
        }
    }
}

// The picture, with its natural size. SVGs are drawn at twice their size.
fn decode(
    source: Source,
    fonts: Option<&Arc<Database>>,
) -> Result<((u32, u32), RgbaImage), String> {
    let bytes = match source {
        Source::File(path) => {
            std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?
        }
        Source::Data(bytes) => bytes,
    };
    let image = crate::markdown::decode_image(&bytes, 0, 2.0, fonts)?;
    let rgba = RgbaImage::from_raw(image.width, image.height, image.rgba)
        .ok_or_else(|| "bad image buffer".to_string())?;
    Ok((image.natural, rgba))
}

fn fit(image: &RgbaImage, box_w: u32, box_h: u32) -> Fitted {
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    let scale = (box_w as f32 / iw).min(box_h as f32 / ih);
    let width = ((iw * scale).round() as u32).clamp(1, box_w);
    let height = ((ih * scale).round() as u32).clamp(1, box_h);
    let scaled = if (width, height) == image.dimensions() {
        image.clone()
    } else {
        image::imageops::resize(image, width, height, FilterType::CatmullRom)
    };
    Fitted {
        x: (box_w - width) / 2,
        y: (box_h - height) / 2,
        width,
        height,
        rgba: scaled.into_raw(),
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    const P: DocKey = DocKey::Pane;
    use crate::ui_img::{Event as UiEvent, Opts};

    const CELL: (u32, u32) = (10, 20);

    fn store() -> (ImageStore, Rc<RefCell<Vec<Job>>>) {
        let jobs = Rc::new(RefCell::new(Vec::new()));
        let log = jobs.clone();
        (ImageStore::new(move |job| log.borrow_mut().push(job)), jobs)
    }

    fn fits(jobs: &RefCell<Vec<Job>>) -> Vec<FitKey> {
        jobs.borrow()
            .iter()
            .filter_map(|job| match job {
                Job::Fit(key) => Some(*key),
                _ => None,
            })
            .collect()
    }

    fn forgot(jobs: &RefCell<Vec<Job>>, serial: Serial) -> bool {
        jobs.borrow()
            .iter()
            .any(|job| matches!(job, Job::Forget(s) if *s == serial))
    }

    fn picture() -> Arc<Fitted> {
        Arc::new(Fitted {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        })
    }

    // Transmits kitty image `id` and places it virtually over 4x2 cells.
    fn transmit(store: &mut ImageStore, id: u32) -> bool {
        let seq = format!("\x1b_Ga=T,U=1,i={id},f=100,t=d,c=4,r=2;AAEC\x1b\\");
        store.on_kitty(kitty::Event::Data(seq.into_bytes()))
    }

    fn set_ui(store: &mut ImageStore, id: u32) {
        let opts = Opts {
            width: Some(4),
            height: Some(2),
            ..Opts::default()
        };
        store.on_ui_img(UiEvent::Set {
            id,
            opts,
            data: Some(vec![1, 2, 3]),
        });
    }

    #[test]
    fn fitting_is_requested_once() {
        let (mut store, jobs) = store();
        assert!(transmit(&mut store, 7));
        assert!(store.kitty(7, 0, CELL).is_none());
        assert!(store.kitty(7, 0, CELL).is_none());
        let keys = fits(&jobs);
        assert_eq!(keys.len(), 1);
        assert_eq!((keys[0].1, keys[0].2), (40, 40));

        let before = store.revision();
        assert!(store.fitted(keys[0], picture()));
        assert!(store.revision() > before);
        assert!(store.kitty(7, 0, CELL).is_some());
        assert_eq!(fits(&jobs).len(), 1);
    }

    #[test]
    fn a_forgotten_image_is_never_drawn() {
        let (mut store, jobs) = store();
        transmit(&mut store, 7);
        store.kitty(7, 0, CELL);
        let first = fits(&jobs)[0];
        store.fitted(first, picture());

        // Sending id 7 again replaces the picture.
        transmit(&mut store, 7);
        assert!(forgot(&jobs, first.0));
        assert!(store.kitty(7, 0, CELL).is_none());
        // A late fit of the old picture is dropped.
        assert!(!store.fitted(first, picture()));
        assert!(store.kitty(7, 0, CELL).is_none());

        set_ui(&mut store, 1);
        assert!(store.ui((10.0, 20.0)).is_empty());
        let key = *fits(&jobs).last().unwrap();
        assert!(store.fitted(key, picture()));
        assert_eq!(store.ui((10.0, 20.0)).len(), 1);
        store.on_ui_img(UiEvent::Del(Some(1)));
        assert!(store.ui((10.0, 20.0)).is_empty());
        assert!(!store.fitted(key, picture()));
    }

    #[test]
    fn the_atlas_lets_go_of_forgotten_pictures() {
        let (mut store, jobs) = store();
        transmit(&mut store, 7);
        store.kitty(7, 0, CELL);
        let image = picture();
        let weak = Arc::downgrade(&image);
        store.fitted(fits(&jobs)[0], image);
        transmit(&mut store, 7);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn moving_a_ui_image_keeps_its_fit() {
        let (mut store, jobs) = store();
        set_ui(&mut store, 1);
        store.ui((10.0, 20.0));
        store.fitted(fits(&jobs)[0], picture());
        let before = store.revision();
        let opts = Opts {
            row: 3,
            width: Some(4),
            height: Some(2),
            ..Opts::default()
        };
        store.on_ui_img(UiEvent::Set {
            id: 1,
            opts,
            data: None,
        });
        assert_eq!(store.revision(), before, "rows are not rebuilt for a move");
        let drawn = store.ui((10.0, 20.0));
        assert_eq!((drawn[0].x, drawn[0].y), (0.0, 40.0));
        assert_eq!(fits(&jobs).len(), 1);
    }

    #[test]
    fn reattach_drops_everything() {
        let (mut store, jobs) = store();
        transmit(&mut store, 7);
        set_ui(&mut store, 1);
        store.kitty(7, 0, CELL);
        store.ui((10.0, 20.0));
        let keys = fits(&jobs);
        for key in &keys {
            store.fitted(*key, picture());
        }
        store.reset();
        assert!(store.kitty(7, 0, CELL).is_none());
        assert!(store.ui((10.0, 20.0)).is_empty());
        for key in &keys {
            assert!(forgot(&jobs, key.0));
            assert!(!store.fitted(*key, picture()));
        }
    }

    // Wants preview image `url`, loads it and reports it decoded.
    fn load_preview(store: &mut ImageStore, jobs: &RefCell<Vec<Job>>, url: &str) -> Serial {
        assert!(store.want_preview(P, url));
        assert!(!store.want_preview(P, url), "asked for once");
        store.load_preview(P, url, Source::Data(vec![1, 2, 3]));
        let serial = jobs
            .borrow()
            .iter()
            .rev()
            .find_map(|job| match job {
                Job::Load(serial, _) => Some(*serial),
                _ => None,
            })
            .unwrap();
        assert!(store.preview(P, url, 10, 10).is_none(), "no size yet");
        assert!(store.done(Done::Loaded(serial, Ok((40, 20)))));
        serial
    }

    #[test]
    fn preview_images_report_their_size() {
        let (mut store, jobs) = store();
        load_preview(&mut store, &jobs, "a.png");
        assert!(store.want_preview(P, "b.png"));
        store.fail_preview(P, "b.png");
        assert!(store.want_preview(P, "c.png"));
        let sizes = store.preview_sizes(P);
        assert_eq!(sizes.get("a.png"), Some(&ImageSize::Ready(40, 20)));
        assert_eq!(sizes.get("b.png"), Some(&ImageSize::Failed));
        assert_eq!(sizes.get("c.png"), None, "still on its way");
    }

    #[test]
    fn preview_fits_do_not_rebuild_rows() {
        let (mut store, jobs) = store();
        load_preview(&mut store, &jobs, "a.png");
        assert!(store.preview(P, "a.png", 80, 40).is_none());
        let before = store.revision();
        assert!(store.done(Done::Fitted(fits(&jobs)[0], picture())));
        assert_eq!(store.revision(), before);
        assert!(matches!(store.preview(P, "a.png", 80, 40), Some((_, true))));
    }

    #[test]
    fn a_resized_preview_image_stretches_its_old_fit() {
        let (mut store, jobs) = store();
        load_preview(&mut store, &jobs, "a.png");
        store.preview(P, "a.png", 80, 40);
        let old = picture();
        let weak = Arc::downgrade(&old);
        store.done(Done::Fitted(fits(&jobs)[0], old));
        store.end_frame();

        // The panel grows: the old fit stands in until the new one comes.
        let (image, exact) = store.preview(P, "a.png", 100, 50).unwrap();
        assert!(!exact && Arc::ptr_eq(&image, &weak.upgrade().unwrap()));
        drop(image);
        store.end_frame();
        assert!(weak.upgrade().is_some());
        let new = *fits(&jobs).last().unwrap();
        assert_eq!((new.1, new.2), (100, 50));
        store.done(Done::Fitted(new, picture()));
        assert!(matches!(
            store.preview(P, "a.png", 100, 50),
            Some((_, true))
        ));
        store.end_frame();
        assert!(
            weak.upgrade().is_none(),
            "the old fit is dropped once replaced"
        );
    }

    #[test]
    fn an_image_drawn_at_two_sizes_keeps_both() {
        let (mut store, jobs) = store();
        load_preview(&mut store, &jobs, "a.png");
        store.preview(P, "a.png", 80, 40);
        store.preview(P, "a.png", 40, 20);
        for key in fits(&jobs) {
            store.done(Done::Fitted(key, picture()));
        }
        for _ in 0..2 {
            assert!(matches!(store.preview(P, "a.png", 80, 40), Some((_, true))));
            assert!(matches!(store.preview(P, "a.png", 40, 20), Some((_, true))));
            store.end_frame();
        }
        assert_eq!(fits(&jobs).len(), 2, "never fitted again");
    }

    #[test]
    fn clearing_the_preview_forgets_its_images() {
        let (mut store, jobs) = store();
        let serial = load_preview(&mut store, &jobs, "a.png");
        store.preview(P, "a.png", 80, 40);
        let key = fits(&jobs)[0];
        store.clear_preview(P);
        assert!(forgot(&jobs, serial));
        assert!(!store.done(Done::Fitted(key, picture())));
        assert!(!store.done(Done::Loaded(serial, Ok((1, 1)))));
        assert!(store.preview_sizes(P).is_empty());
        // Bytes that arrive for an image nobody wants are dropped.
        store.load_preview(P, "a.png", Source::Data(vec![]));
        assert_eq!(
            jobs.borrow()
                .iter()
                .filter(|job| matches!(job, Job::Load(..)))
                .count(),
            1
        );
    }

    #[test]
    fn oversized_boxes_are_not_fitted() {
        let (mut store, jobs) = store();
        assert!(transmit(&mut store, 7));
        assert!(store.kitty(7, 0, (1000, 1000)).is_none());
        assert!(store.kitty(7, 0, (1000, 1000)).is_none());
        assert!(fits(&jobs).is_empty());
    }

    #[test]
    fn fit_centers() {
        let image = RgbaImage::new(100, 50);
        let f = fit(&image, 40, 40);
        assert_eq!((f.x, f.y, f.width, f.height), (0, 10, 40, 20));
    }

    #[test]
    fn documents_keep_their_own_images() {
        let (mut store, jobs) = store();
        let serial = load_preview(&mut store, &jobs, "a.png");
        let window = DocKey::Window(1000);
        assert!(store.want_preview(window, "a.png"), "another document's");
        store.load_preview(window, "a.png", Source::Data(vec![4]));
        store.clear_preview(window);
        assert!(store.preview_sizes(window).is_empty());
        assert_eq!(store.preview_sizes(P).len(), 1);
        assert!(
            !jobs
                .borrow()
                .iter()
                .any(|j| matches!(j, Job::Forget(s) if *s == serial))
        );
    }
}
