// Image residency for pictures drawn in the editor grid: kitty graphics from
// snacks.image and images from Neovim's vim.ui.img.
//
// The store owns an image from the moment nvim sends it until it is forgotten:
// the protocol state, the placements, decoding and fitting on a worker, and the
// fitted pictures. The renderer asks it for drawables. A lookup that misses asks
// the worker to fit, once. Each loaded picture gets a fresh serial, so a fit that
// arrives for a forgotten picture matches nothing and is dropped. Dropping a
// fitted picture is enough to evict it from the GPU atlas, which only holds weak
// references.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::mpsc::channel;

use image::RgbaImage;
use image::imageops::FilterType;

use crate::kitty::{self, Kitty, Placements, Source};
use crate::ui_img::{self, UiImage};

const MAX_FIT: u32 = 2000;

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
#[derive(Debug, PartialEq)]
pub enum Job {
    Load(Serial, Source),
    Fit(FitKey),
    Forget(Serial),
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
    next: Serial,
    // None while a fit is on its way.
    fits: RefCell<HashMap<FitKey, Option<Arc<Fitted>>>>,
    worker: Box<dyn Fn(Job)>,
    revision: u64,
}

impl ImageStore {
    // A store whose worker thread hands fitted pictures to `sink`, which passes
    // them back to `fitted` on the UI thread.
    pub fn spawn(sink: impl Fn(FitKey, Arc<Fitted>) + Send + 'static) -> Self {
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
            next: 0,
            fits: RefCell::new(HashMap::new()),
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

    // A fit from the worker. Returns whether it is still wanted.
    pub fn fitted(&mut self, key: FitKey, image: Arc<Fitted>) -> bool {
        let mut fits = self.fits.borrow_mut();
        let Some(entry @ None) = fits.get_mut(&key) else {
            return false;
        };
        *entry = Some(image);
        drop(fits);
        self.revision += 1;
        true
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
            .collect();
        for serial in serials {
            self.forget(serial);
        }
        self.kitty = Kitty::default();
        self.placements = Placements::default();
        self.revision += 1;
    }

    // The picture for a cell of kitty placement `placement` of image `id`, fitted
    // to the placement's box. None while it is not there yet.
    pub fn kitty(&self, id: u32, placement: u32, cell: (u32, u32)) -> Option<Arc<Fitted>> {
        let (cols, rows) = self.placements.get(id, placement)?;
        let serial = *self.kitty_ids.get(&id)?;
        self.get((serial, cols as u32 * cell.0, rows as u32 * cell.1))
    }

    // The vim.ui.img pictures that are ready, bottom first.
    pub fn ui(&self, cell: (f32, f32)) -> Vec<UiDrawable> {
        let mut imgs: Vec<_> = self.ui.values().collect();
        imgs.sort_by_key(|img| img.opts.zindex);
        imgs.into_iter()
            .filter_map(|img| {
                let (w, h) = img.box_px(cell)?;
                let image = self.get((img.serial, w, h))?;
                Some(UiDrawable {
                    x: (img.opts.col - 1) as f32 * cell.0 + image.x as f32,
                    y: (img.opts.row - 1) as f32 * cell.1 + image.y as f32,
                    image,
                })
            })
            .collect()
    }

    fn get(&self, key: FitKey) -> Option<Arc<Fitted>> {
        let mut fits = self.fits.borrow_mut();
        match fits.get(&key) {
            Some(entry) => entry.clone(),
            None => {
                fits.insert(key, None);
                (self.worker)(Job::Fit(key));
                None
            }
        }
    }

    fn load(&mut self, source: Source) -> Serial {
        self.next += 1;
        (self.worker)(Job::Load(self.next, source));
        self.next
    }

    fn forget(&mut self, serial: Serial) {
        self.fits.get_mut().retain(|key, _| key.0 != serial);
        (self.worker)(Job::Forget(serial));
        self.revision += 1;
    }
}

fn work(rx: std::sync::mpsc::Receiver<Job>, sink: impl Fn(FitKey, Arc<Fitted>)) {
    let mut images: HashMap<Serial, RgbaImage> = HashMap::new();
    while let Ok(job) = rx.recv() {
        match job {
            Job::Load(serial, source) => match decode(source) {
                Ok(image) => {
                    log::debug!("images: {serial} is {}x{}", image.width(), image.height());
                    images.insert(serial, image);
                }
                Err(err) => log::warn!("images: {serial}: {err}"),
            },
            Job::Forget(serial) => {
                images.remove(&serial);
            }
            Job::Fit(key) => {
                if let Some(image) = images.get(&key.0)
                    && let Some(fitted) = fit(image, key.1, key.2)
                {
                    sink(key, Arc::new(fitted));
                }
            }
        }
    }
}

fn decode(source: Source) -> Result<RgbaImage, String> {
    let bytes = match source {
        Source::File(path) => {
            std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?
        }
        Source::Data(bytes) => bytes,
    };
    let image = crate::preview::decode_image(&bytes, 0, 2.0, None)?;
    RgbaImage::from_raw(image.width, image.height, image.rgba)
        .ok_or_else(|| "bad image buffer".to_string())
}

fn fit(image: &RgbaImage, box_w: u32, box_h: u32) -> Option<Fitted> {
    if box_w == 0 || box_h == 0 || box_w > MAX_FIT || box_h > MAX_FIT {
        log::warn!("images: {box_w}x{box_h} is too large to draw");
        return None;
    }
    let (iw, ih) = (image.width() as f32, image.height() as f32);
    let scale = (box_w as f32 / iw).min(box_h as f32 / ih);
    let width = ((iw * scale).round() as u32).clamp(1, box_w);
    let height = ((ih * scale).round() as u32).clamp(1, box_h);
    let scaled = if (width, height) == image.dimensions() {
        image.clone()
    } else {
        image::imageops::resize(image, width, height, FilterType::CatmullRom)
    };
    Some(Fitted {
        x: (box_w - width) / 2,
        y: (box_h - height) / 2,
        width,
        height,
        rgba: scaled.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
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
        assert!(jobs.borrow().contains(&Job::Forget(first.0)));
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
            assert!(jobs.borrow().contains(&Job::Forget(key.0)));
            assert!(!store.fitted(*key, picture()));
        }
    }

    #[test]
    fn fit_centers() {
        let image = RgbaImage::new(100, 50);
        let f = fit(&image, 40, 40).unwrap();
        assert_eq!((f.x, f.y, f.width, f.height), (0, 10, 40, 20));
    }
}
