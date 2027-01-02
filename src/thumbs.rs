//! Thumbnail cache for the thumbnails view (Ctrl+Shift+F1). Thumbnails come
//! from Explorer's thumbnail providers on a worker thread; the most recently
//! requested (= visible) items are produced first.

use crate::texture_cache::{TextureCache, upload};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

mod disk;
use disk::DiskCache;

/// A file and its modification time: a changed file gets a new thumbnail.
type Key = (PathBuf, Option<SystemTime>, i32);

/// Thumbnail edge in physical pixels.
pub(crate) const DEFAULT_EDGE: usize = 128;
pub(crate) const ZOOM_RANGE: std::ops::RangeInclusive<u16> = 10..=200;
pub(crate) const ZOOM_STEP: u16 = 10;
/// At most this many requests wait; older ones (scrolled away) are dropped.
const MAX_QUEUE: usize = 256;
/// Textures kept before least-recently used ones are released.
const MAX_TEXTURES: usize = 600;

/// Bound decoded images both in transit and uploaded per frame.
const MAX_READY: usize = 4;

#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub width: usize,
    pub height: usize,
    pub zoom_percent: u16,
    pub labels_enabled: bool,
    pub labels: String,
    pub memory_mib: usize,
    pub cache_directory: String,
    pub disk_mib: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { width: DEFAULT_EDGE, height: DEFAULT_EDGE, zoom_percent: 100, labels_enabled: false, labels: String::new(), memory_mib: 64,
            cache_directory: String::new(), disk_mib: 128 }
    }
}

impl Settings {
    pub fn stepped_zoom(&self, steps: i32) -> u16 {
        Self::bounded_zoom(i64::from(self.zoom_percent) + i64::from(steps) * i64::from(ZOOM_STEP))
    }

    pub fn bounded_zoom(percent: i64) -> u16 {
        percent.clamp(i64::from(*ZOOM_RANGE.start()), i64::from(*ZOOM_RANGE.end())) as u16
    }

    pub fn apply(&mut self, ini: &crate::ini::Ini) {
        let section = "Configuration";
        if let Some(width) = ini.get_i64(section, "ThumbWidthNoCache") { self.width = width.clamp(48, 384) as usize; }
        if let Some(height) = ini.get_i64(section, "ThumbHeightNoCache") { self.height = height.clamp(48, 384) as usize; }
        if let Some(zoom) = ini.get_i64(section, "ThumbScaleFactor") { self.zoom_percent = Self::bounded_zoom(zoom); }
        if let Some(limit) = ini.get_i64(section, "ThumbnailSizeLimit") { self.memory_mib = limit.clamp(8, 256) as usize; }
        if let Some(labels) = ini.get(section, "ThumbsCustomField") { self.labels = labels.chars().take(1023).collect(); }
        self.labels_enabled = ini.get_bool(section, "ThumbsCustomFieldsEnabled", self.labels_enabled);
        if let Some(path) = ini.get(section, "MCommanderThumbCacheDirectory") { self.cache_directory = path.to_owned(); }
        if let Some(limit) = ini.get_i64(section, "MCommanderThumbCacheMiB") { self.disk_mib = limit.clamp(16, 512) as usize; }
    }

    pub fn write(&self, ini: &mut crate::ini::Ini) {
        ini.set("Configuration", "ThumbWidthNoCache", self.width);
        ini.set("Configuration", "ThumbHeightNoCache", self.height);
        ini.set("Configuration", "ThumbScaleFactor", self.zoom_percent);
        ini.set("Configuration", "ThumbnailSizeLimit", self.memory_mib);
        ini.set("Configuration", "ThumbsCustomField", &self.labels);
        ini.set("Configuration", "ThumbsCustomFieldsEnabled", u8::from(self.labels_enabled));
        ini.set("Configuration", "MCommanderThumbCacheDirectory", &self.cache_directory);
        ini.set("Configuration", "MCommanderThumbCacheMiB", self.disk_mib);
    }

    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.labels.split("\\n").filter(|line| self.labels_enabled && !line.trim().is_empty()).take(3)
    }
}

pub(crate) fn caption_field(entry: &crate::vfs::FileEntry, path: Option<&Path>, field: &crate::plugins::content::Reference,
    formats: &crate::panel_format::Settings) -> Option<String> {
    let flag = |mask| Some((entry.attrs & mask != 0).to_string());
    match field.field.to_ascii_lowercase().as_str() {
        "name" => Some(crate::format::split_ext(entry.name_shown(), entry.is_dir).0.to_owned()),
        "ext" => Some(entry.ext().to_owned()),
        "fullname" => Some(entry.name_shown().to_owned()),
        "path" => Some(path?.parent()?.to_string_lossy().into_owned()),
        "size" if !entry.is_dir => {
            let unit = field.unit.as_deref().unwrap_or("bytes");
            let index = ["bytes", "kbytes", "mbytes", "gbytes"].iter().position(|name| name.eq_ignore_ascii_case(unit))?;
            if index == 0 { Some(entry.size.to_string()) }
            else { Some(format!("{:.2}", entry.size as f64 / 1024_u64.pow(index as u32) as f64)) }
        }
        "writedate" => Some(formats.date(entry.modified?)),
        "creationdate" => Some(formats.date(entry.created?)),
        "attributes" => Some(entry.attr_text()),
        "hidden" => flag(crate::format::ATTR_HIDDEN),
        "system" => flag(crate::format::ATTR_SYSTEM),
        "readonly" => flag(crate::format::ATTR_READONLY),
        "archive" => flag(crate::format::ATTR_ARCHIVE),
        _ => None,
    }
}

#[derive(Default)]
struct Queue {
    stack: Vec<(u64, Key)>,
    plugins: Arc<[crate::plugins::Plugin]>,
    ini: Arc<PathBuf>,
    closed: bool,
    disk: Option<DiskCache>,
    clear_disk: Option<DiskCache>,
    reload: HashSet<PathBuf>,
}

enum Message {
    Image(u64, Key, Option<crate::win::IconImage>),
    Cleared(std::io::Result<()>),
}

pub struct ThumbCache {
    entries: TextureCache<Key>,
    pending: HashSet<Key>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<Message>,
    generation: u64,
}

impl ThumbCache {
    pub fn new(ctx: egui::Context) -> ThumbCache {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_READY);
        let q = queue.clone();
        std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || {
                use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
                let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                let mut last_disk = None;
                let mut writes = 0;
                'worker: loop {
                    let (request, disk, clear, plugins, ini, reload) = {
                        let (lock, cv) = &*q;
                        let mut guard = lock.lock().unwrap();
                        loop {
                            if guard.closed { break 'worker; }
                            if let Some(clear) = guard.clear_disk.take() { break (None, Some(clear), true, Arc::default(), Arc::default(), false); }
                            if let Some(p) = guard.stack.pop() {
                                let reload = guard.reload.remove(&p.1.0);
                                break (Some(p), guard.disk.clone(), false, guard.plugins.clone(), guard.ini.clone(), reload);
                            }
                            guard = cv.wait(guard).unwrap();
                        }
                    };
                    if clear {
                        if tx.send(Message::Cleared(disk.unwrap().trim(true))).is_err() { break; }
                        ctx.request_repaint();
                        continue;
                    }
                    let (generation, key) = request.unwrap();
                    if disk != last_disk {
                        if let Some(cache) = &disk { let _ = cache.trim(false); }
                        last_disk.clone_from(&disk);
                        writes = 0;
                    }
                    let stamp = disk.as_ref().filter(|_| plugins.is_empty()).zip(key.1);
                    if reload && let Some((cache, time)) = stamp { cache.remove(&key.0, time, key.2); }
                    let img = stamp.filter(|_| !reload).and_then(|(cache, time)| cache.read(&key.0, time, key.2)).or_else(|| {
                        let img = crate::plugins::lister::thumbnail(&plugins, &ini, &key.0, key.2)
                            .or_else(|| crate::win::shell_thumbnail(&key.0, key.2))?;
                        if let Some((cache, time)) = stamp && cache.write(&key.0, time, key.2, &img).is_ok() {
                            writes += 1;
                            if writes >= 16 { let _ = cache.trim(false); writes = 0; }
                        }
                        Some(img)
                    });
                    if tx.send(Message::Image(generation, key, img)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                if initialized { unsafe { CoUninitialize(); } }
            })
            .expect("spawn thumbnail thread");
        ThumbCache { entries: TextureCache::default(), pending: HashSet::new(), queue, rx, generation: 0 }
    }

    /// Uploads finished thumbnails and releases old ones; call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context, memory_mib: usize) -> Option<std::io::Result<()>> {
        let mut cleared = None;
        for (i, message) in self.rx.try_iter().take(MAX_READY).enumerate() {
            if i + 1 == MAX_READY { ctx.request_repaint(); }
            match message {
                Message::Image(generation, key, img) if generation == self.generation => {
                    self.pending.remove(&key);
                    self.entries.insert(key, upload(ctx, img, "Thumbnail"), ());
                }
                Message::Cleared(result) => cleared = Some(result),
                _ => {}
            }
        }
        self.entries.trim(MAX_TEXTURES, memory_mib * 1024 * 1024);
        cleared
    }

    pub fn set_plugins(&mut self, plugins: &[crate::plugins::Plugin], config: &Path) {
        self.clear();
        let mut queue = self.queue.0.lock().unwrap();
        queue.plugins = crate::plugins::lister::enabled(plugins).cloned().collect();
        queue.ini = Arc::new(config.with_file_name("lsplugin.ini"));
    }

    pub fn configure(&self, settings: &Settings, file: &Path) {
        let directory = settings.cache_directory.trim();
        let disk = (!directory.is_empty()).then(|| {
            let base = file.parent().unwrap_or_else(|| Path::new("."));
            DiskCache::new(crate::vfs::resolve_input_path(base, directory), settings.disk_mib)
        });
        let mut queue = self.queue.0.lock().unwrap();
        if queue.disk != disk { queue.reload.clear(); }
        queue.disk = disk;
    }

    pub fn clear_disk(&self) -> bool {
        let (lock, wake) = &*self.queue;
        let mut queue = lock.lock().unwrap();
        let Some(disk) = queue.disk.clone() else { return false };
        queue.clear_disk = Some(disk);
        wake.notify_one();
        true
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries = TextureCache::default();
        self.pending.clear();
        let mut queue = self.queue.0.lock().unwrap();
        queue.stack.clear();
        queue.reload.clear();
    }

    pub(crate) fn reload(&mut self, paths: HashSet<PathBuf>) {
        if paths.is_empty() { return; }
        self.generation = self.generation.wrapping_add(1);
        self.entries.retain(|(path, _, _)| !paths.contains(path));
        self.pending.clear();
        let mut queue = self.queue.0.lock().unwrap();
        queue.stack.clear();
        if queue.disk.is_some() && queue.plugins.is_empty() {
            queue.reload.extend(paths);
        }
    }

    /// The thumbnail for `path` with its pixel size, or `None` while loading.
    pub fn get(&mut self, path: &Path, modified: Option<SystemTime>, resolution: i32) -> Option<(egui::TextureId, egui::Vec2)> {
        let key: Key = (path.to_path_buf(), modified, resolution);
        if let Some(entry) = self.entries.get(&key) {
            return entry.texture.as_ref().map(|t| (t.id(), t.resolution_vec2()));
        }
        // Keep the key pending until poll, including the time spent in the reply queue.
        if self.pending.contains(&key) { return None; }
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if q.stack.len() == MAX_QUEUE {
            self.pending.remove(&q.stack.remove(0).1);
        }
        q.stack.push((self.generation, key.clone()));
        self.pending.insert(key);
        cv.notify_one();
        None
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap().closed = true;
        wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_cache_bounds_pending_thumbnails_and_rejects_late_replies() {
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_READY);
        let mut cache = ThumbCache {
            entries: Default::default(), pending: HashSet::new(), queue: Arc::default(), rx, generation: 0,
        };
        for i in 0..MAX_QUEUE * 10 {
            cache.get(Path::new(&format!("{i}.png")), None, 128);
        }
        assert_eq!(cache.pending.len(), MAX_QUEUE);
        let (generation, key) = cache.queue.0.lock().unwrap().stack.pop().unwrap();
        tx.send(Message::Image(generation, key.clone(), None)).unwrap();
        cache.get(&key.0, None, 128);
        assert_eq!(cache.queue.0.lock().unwrap().stack.len(), MAX_QUEUE - 1);
        cache.reload(HashSet::from([key.0.clone()]));
        assert!(cache.queue.0.lock().unwrap().reload.is_empty());
        cache.get(&key.0, None, 128);
        cache.poll(&ctx, 8);
        assert!(cache.pending.contains(&key));
        assert!(cache.entries.get(&key).is_none());
        tx.send(Message::Image(cache.generation, key.clone(), None)).unwrap();
        cache.poll(&ctx, 8);
        assert!(cache.pending.is_empty());
        assert!(cache.entries.get(&key).unwrap().texture.is_none());
    }
}
