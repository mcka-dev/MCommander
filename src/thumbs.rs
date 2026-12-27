//! Thumbnail cache for the thumbnails view (Ctrl+Shift+F1). Thumbnails come
//! from Explorer's thumbnail providers on a worker thread; the most recently
//! requested (= visible) items are produced first.

use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

mod disk;
use disk::DiskCache;

/// A file and its modification time: a changed file gets a new thumbnail.
type Key = (PathBuf, Option<SystemTime>, i32);

/// Thumbnail edge in physical pixels.
pub(crate) const DEFAULT_EDGE: usize = 128;
/// At most this many requests wait; older ones (scrolled away) are dropped.
const MAX_QUEUE: usize = 256;
/// Textures kept before least-recently used ones are released.
const MAX_TEXTURES: usize = 600;

struct Entry {
    texture: Option<TextureHandle>,
    last_used: u64,
    bytes: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub width: usize,
    pub height: usize,
    pub labels_enabled: bool,
    pub labels: String,
    pub memory_mib: usize,
    pub cache_directory: String,
    pub disk_mib: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { width: DEFAULT_EDGE, height: DEFAULT_EDGE, labels_enabled: false, labels: String::new(), memory_mib: 64,
            cache_directory: String::new(), disk_mib: 128 }
    }
}

impl Settings {
    pub fn apply(&mut self, ini: &crate::ini::Ini) {
        let section = "Configuration";
        if let Some(width) = ini.get_i64(section, "ThumbWidthNoCache") { self.width = width.clamp(48, 384) as usize; }
        if let Some(height) = ini.get_i64(section, "ThumbHeightNoCache") { self.height = height.clamp(48, 384) as usize; }
        if let Some(limit) = ini.get_i64(section, "ThumbnailSizeLimit") { self.memory_mib = limit.clamp(8, 256) as usize; }
        if let Some(labels) = ini.get(section, "ThumbsCustomField") { self.labels = labels.chars().take(1023).collect(); }
        self.labels_enabled = ini.get_bool(section, "ThumbsCustomFieldsEnabled", self.labels_enabled);
        if let Some(path) = ini.get(section, "MCommanderThumbCacheDirectory") { self.cache_directory = path.to_owned(); }
        if let Some(limit) = ini.get_i64(section, "MCommanderThumbCacheMiB") { self.disk_mib = limit.clamp(16, 512) as usize; }
    }

    pub fn write(&self, ini: &mut crate::ini::Ini) {
        ini.set("Configuration", "ThumbWidthNoCache", self.width);
        ini.set("Configuration", "ThumbHeightNoCache", self.height);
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
    loading: Option<(u64, Key)>,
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
    entries: HashMap<Key, Entry>,
    pending: HashMap<Key, u64>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<Message>,
    frame: u64,
    generation: u64,
    bytes: usize,
}

impl ThumbCache {
    pub fn new(ctx: egui::Context) -> ThumbCache {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, rx) = channel();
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
                                guard.loading = Some(p.clone());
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
                    q.0.lock().unwrap().loading = None;
                    if tx.send(Message::Image(generation, key, img)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                if initialized { unsafe { CoUninitialize(); } }
            })
            .expect("spawn thumbnail thread");
        ThumbCache { entries: HashMap::new(), pending: HashMap::new(), queue, rx, frame: 0, generation: 0, bytes: 0 }
    }

    /// Uploads finished thumbnails and releases old ones; call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context, memory_mib: usize) -> Option<std::io::Result<()>> {
        self.frame += 1;
        let mut cleared = None;
        while let Ok(message) = self.rx.try_recv() {
            let (generation, key, img) = match message {
                Message::Image(generation, key, img) => (generation, key, img),
                Message::Cleared(result) => { cleared = Some(result); continue; }
            };
            if generation != self.generation { continue; }
            self.pending.remove(&key);
            let bytes = img.as_ref().map_or(0, |img| img.rgba.len());
            let texture = img.map(|i| {
                let image = ColorImage::from_rgba_unmultiplied([i.width, i.height], &i.rgba);
                ctx.load_texture(format!("thumb:{}", key.0.display()), image, TextureOptions::LINEAR)
            });
            let replaced = self.entries.insert(key, Entry { texture, last_used: self.frame, bytes });
            self.bytes += bytes;
            self.bytes -= replaced.map_or(0, |entry| entry.bytes);
        }
        let limit = memory_mib * 1024 * 1024;
        if self.entries.len() > MAX_TEXTURES || self.bytes > limit {
            let mut newest: Vec<_> = self.entries.iter().map(|(key, entry)| (entry.last_used, key.clone())).collect();
            newest.sort_unstable_by_key(|(frame, _)| std::cmp::Reverse(*frame));
            let mut keep = MAX_TEXTURES / 2;
            let mut remaining = limit * 3 / 4;
            for (_, key) in newest {
                let bytes = self.entries[&key].bytes;
                if keep > 0 && bytes <= remaining {
                    keep -= 1;
                    remaining -= bytes;
                } else {
                    self.entries.remove(&key);
                    self.bytes -= bytes;
                }
            }
        }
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
        self.queue.0.lock().unwrap().disk = disk;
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
        self.entries.clear();
        self.pending.clear();
        self.bytes = 0;
        let mut queue = self.queue.0.lock().unwrap();
        queue.stack.clear();
        queue.reload.clear();
    }

    pub(crate) fn reload(&mut self, paths: &HashSet<PathBuf>) {
        if paths.is_empty() { return; }
        self.generation = self.generation.wrapping_add(1);
        self.entries.retain(|(path, _, _), entry| {
            if paths.contains(path) { self.bytes -= entry.bytes; false } else { true }
        });
        self.pending.clear();
        let mut queue = self.queue.0.lock().unwrap();
        queue.stack.clear();
        queue.reload.extend(paths.iter().cloned());
    }

    /// The thumbnail for `path` with its pixel size, or `None` while loading.
    pub fn get(&mut self, path: &Path, modified: Option<SystemTime>, resolution: i32) -> Option<(egui::TextureId, egui::Vec2)> {
        let key: Key = (path.to_path_buf(), modified, resolution);
        if let Some(e) = self.entries.get_mut(&key) {
            e.last_used = self.frame;
            return e.texture.as_ref().map(|t| (t.id(), t.resolution_vec2()));
        }
        // (Re-)queue on top so visible items are produced first.
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if q.loading.as_ref().is_some_and(|(generation, current)| *generation == self.generation && *current == key) {
            return None;
        }
        if self.pending.get(&key) != Some(&self.frame) {
            q.stack.retain(|(_, k)| *k != key);
            q.stack.push((self.generation, key.clone()));
            self.pending.insert(key, self.frame);
            if q.stack.len() > MAX_QUEUE {
                let drop_n = q.stack.len() - MAX_QUEUE;
                for (_, p) in q.stack.drain(..drop_n) {
                    self.pending.remove(&p);
                }
            }
            cv.notify_one();
        }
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
