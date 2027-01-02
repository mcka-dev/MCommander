//! Shared bounds for panel textures, including failed lookups.
use crate::win::IconImage;
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::hash::Hash;

pub(crate) struct Entry<S> {
    pub texture: Option<TextureHandle>,
    pub state: S,
    used: u64,
    bytes: usize,
}

pub(crate) struct TextureCache<K, S = ()> {
    entries: HashMap<K, Entry<S>>,
    access: u64,
    bytes: usize,
}

pub(crate) fn upload(ctx: &egui::Context, image: Option<IconImage>, label: &'static str) -> Option<TextureHandle> {
    image.map(|i| {
        let pixels = ColorImage::from_rgba_unmultiplied([i.width, i.height], &i.rgba);
        ctx.load_texture(label, pixels, TextureOptions::LINEAR)
    })
}

impl<K, S> Default for TextureCache<K, S> {
    fn default() -> Self {
        Self { entries: HashMap::new(), access: 0, bytes: 0 }
    }
}

impl<K: Eq + Hash, S> TextureCache<K, S> {
    // A cached miss must not schedule another Shell request each frame.
    pub fn get(&mut self, key: &K) -> Option<&mut Entry<S>> {
        let entry = self.entries.get_mut(key)?;
        self.access += 1;
        entry.used = self.access;
        Some(entry)
    }

    pub fn insert(&mut self, key: K, texture: Option<TextureHandle>, state: S) {
        let bytes = texture.as_ref().map_or(0, TextureHandle::byte_size);
        self.access += 1;
        let old = self.entries.insert(key, Entry { texture, state, used: self.access, bytes });
        self.bytes += bytes;
        self.bytes -= old.map_or(0, |e| e.bytes);
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, entry| {
            if keep(key) { return true; }
            self.bytes -= entry.bytes;
            false
        });
    }

    // Sort only counters, never paths or texture handles.
    pub fn trim(&mut self, count: usize, limit: usize) {
        if self.entries.len() <= count && self.bytes <= limit { return; }
        let mut ages: Vec<_> = self.entries.values().map(|e| (e.used, e.bytes)).collect();
        ages.sort_unstable_by_key(|e| e.0);
        let mut remaining = self.bytes;
        let mut cutoff = 0;
        for (i, &(used, bytes)) in ages.iter().enumerate() {
            if ages.len() - i <= count * 3 / 4 && remaining <= limit * 3 / 4 { break; }
            remaining -= bytes;
            cutoff = used;
        }
        self.entries.retain(|_, entry| entry.used > cutoff);
        self.bytes = remaining;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_cache_counts_misses_and_replacements_and_obeys_smaller_limits() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::default();
        for i in 0..5000 {
            cache.insert(i, None, ());
            cache.trim(600, 1024);
        }
        assert!(cache.entries.len() <= 600);
        assert!(cache.get(&0).is_none());
        assert!(cache.get(&4999).unwrap().texture.is_none());
        let pixels = || Some(IconImage { width: 16, height: 16, rgba: vec![128; 1024] });
        for i in [1, 2, 3, 4, 4] {
            cache.insert(i, upload(&ctx, pixels(), "thumbnail"), ());
        }
        assert_eq!(cache.bytes, 4096);
        let id = cache.get(&1).unwrap().texture.as_ref().unwrap().id();
        cache.trim(600, 2048);
        assert_eq!(cache.bytes, 1024);
        assert_eq!(cache.get(&1).unwrap().texture.as_ref().unwrap().id(), id);
        cache.retain(|key| *key != 1);
        assert_eq!(cache.bytes, 0);
        ctx.tex_manager().write().take_delta().clear();
    }
}
