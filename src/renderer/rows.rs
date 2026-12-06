// The renderer's caches of drawn rows and of the preview's instances, keyed
// by everything they were drawn from. An entry is right if its key equals the
// key of the frame being drawn, so a cache is never cleared to be correct,
// only to free memory: adding an input to what a row is drawn from means
// adding a field to its key.

use std::collections::HashMap;
use std::sync::Arc;

use super::cells::RowInstances;
use crate::editor::MAIN_GRID;
use crate::nvim::redraw::GridId;

// What a row's instances depend on, apart from its cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowKey {
    // The row's revision: its cells and their highlights.
    pub rev: u64,
    // The atlas's epoch: where its glyphs are, which also moves when the font
    // or the scale changes.
    pub atlas: u64,
    // The image store's revision, for kitty placeholders.
    pub images: u64,
    // Whether cells with the default background are painted.
    pub default_bg: bool,
}

// Whether a grid paints the cells that have the default background. Where it
// doesn't, the window's background (or the wallpaper, or the desktop behind a
// transparent window) shows through.
pub fn paints_default_bg(grid: GridId, floating: bool, opacity: f32, wallpaper: bool) -> bool {
    grid != MAIN_GRID && ((opacity >= 1.0 && !wallpaper) || floating)
}

#[derive(Default)]
struct CachedRow {
    // The pass that last built or confirmed the row.
    used: u64,
    // None while the row is being built, or after building it failed.
    key: Option<RowKey>,
    instances: Arc<RowInstances>,
}

// Drawn rows by row id. A frame is built in one or more passes (a second one
// after the atlas filled up and was cleared). Only the rows built or confirmed
// in the current pass are given out, so a row built against an atlas that has
// since been cleared is never drawn.
#[derive(Default)]
pub struct RowCache {
    rows: HashMap<u64, CachedRow>,
    pass: u64,
}

impl RowCache {
    // Starts a pass.
    pub fn start(&mut self) {
        self.pass += 1;
    }

    // Makes the row ready for this pass: confirms it if its key is unchanged,
    // or builds it again with `build`.
    pub fn update<E>(
        &mut self,
        id: u64,
        key: RowKey,
        build: impl FnOnce(&mut RowInstances) -> Result<(), E>,
    ) -> Result<(), E> {
        let row = self.rows.entry(id).or_default();
        if row.key != Some(key) {
            row.key = None;
            build(Arc::make_mut(&mut row.instances))?;
            row.key = Some(key);
        }
        row.used = self.pass;
        Ok(())
    }

    // The row's instances, if it is ready for this pass.
    pub fn get(&self, id: u64) -> Option<&Arc<RowInstances>> {
        self.rows
            .get(&id)
            .filter(|row| row.used == self.pass && row.key.is_some())
            .map(|row| &row.instances)
    }

    // Frees the rows this pass didn't use.
    pub fn finish(&mut self) {
        let pass = self.pass;
        self.rows.retain(|_, row| row.used == pass);
    }
}

// What the preview's instances depend on: the document, how far it is
// scrolled, where the pane is, and the atlas's epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewKey {
    // The document's address: a new layout is a new document.
    pub doc: usize,
    pub scroll: i64,
    pub rect: [u32; 4],
    pub atlas: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::pipeline::Instance;

    fn key(rev: u64, default_bg: bool) -> RowKey {
        RowKey {
            rev,
            atlas: 0,
            images: 0,
            default_bg,
        }
    }

    // Updates row 7 with `key` and returns whether it was built.
    fn built(cache: &mut RowCache, key: RowKey) -> bool {
        let mut built = false;
        cache
            .update(7, key, |out| {
                built = true;
                out.default_bg = key.default_bg;
                out.bg = vec![Instance::solid(0.0, 0.0, 1.0, 1.0, 0)];
                Ok::<_, ()>(())
            })
            .unwrap();
        built
    }

    #[test]
    fn row_is_built_again_only_when_its_key_changes() {
        let mut cache = RowCache::default();
        cache.start();
        assert!(built(&mut cache, key(1, true)));
        cache.start();
        assert!(!built(&mut cache, key(1, true)));
        assert!(built(&mut cache, key(2, true)));
        let moved = RowKey {
            atlas: 1,
            ..key(2, true)
        };
        assert!(built(&mut cache, moved));
        let images = RowKey { images: 1, ..moved };
        assert!(built(&mut cache, images));
    }

    #[test]
    fn row_drawn_before_a_wallpaper_is_drawn_again_after() {
        let before = paints_default_bg(2, false, 1.0, false);
        let after = paints_default_bg(2, false, 1.0, true);
        assert!(before && !after);
        // A float keeps its background over the wallpaper.
        assert!(paints_default_bg(3, true, 1.0, true));
        assert!(!paints_default_bg(MAIN_GRID, false, 1.0, false));

        let mut cache = RowCache::default();
        cache.start();
        assert!(built(&mut cache, key(1, before)));
        cache.start();
        assert!(built(&mut cache, key(1, after)));
        assert!(!cache.get(7).unwrap().default_bg);
    }

    #[test]
    fn only_rows_of_this_pass_are_given_out() {
        let mut cache = RowCache::default();
        cache.start();
        built(&mut cache, key(1, true));
        assert!(cache.get(7).is_some());
        // A second pass after the atlas was cleared: until the row is
        // confirmed or built again, it isn't drawn.
        cache.start();
        assert!(cache.get(7).is_none());
        built(&mut cache, key(1, true));
        assert!(cache.get(7).is_some());
    }

    #[test]
    fn a_failed_build_is_not_given_out() {
        let mut cache = RowCache::default();
        cache.start();
        built(&mut cache, key(1, true));
        cache.start();
        assert_eq!(cache.update(7, key(2, true), |_| Err(())), Err(()));
        assert!(cache.get(7).is_none());
        cache.start();
        // Nor is it confirmed by the old key.
        assert!(built(&mut cache, key(1, true)));
    }

    #[test]
    fn finish_frees_unused_rows() {
        let mut cache = RowCache::default();
        cache.start();
        built(&mut cache, key(1, true));
        cache.start();
        cache.finish();
        cache.start();
        assert!(built(&mut cache, key(1, true)));
    }
}
