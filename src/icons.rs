//! Shell icon cache. Icons are extracted on a background thread (SHGetFileInfo
//! can be slow for executables and network paths) and uploaded as textures.

use crate::vfs::FileEntry;
use crate::win::wsl::WslLink;
use crate::win::{IconImage, places::{self, Place, ShellId}};
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Extensions whose icon is embedded in the file itself.
const PER_FILE: [&str; 9] = ["exe", "ico", "lnk", "url", "cur", "ani", "scr", "msc", "appref-ms"];

#[derive(Clone, PartialEq, Eq, Hash)]
enum IconSource {
    File { path: PathBuf, is_dir: bool, generic: bool, large: bool },
    Resource { path: String, index: i32, size: u32 },
    Shell { id: ShellId, large: bool },
    Place(Place),
    Shield,
}

impl IconSource {
    fn load(&self) -> Option<IconImage> {
        match self {
            Self::File { path, is_dir, generic, large } => crate::win::shell_icon(path, *is_dir, *generic, *large),
            Self::Resource { path, index, size } => crate::win::extract_icon(path, *index, *size),
            Self::Shell { id, large } => id.icon(*large),
            Self::Place(place) => places::icon(*place),
            Self::Shield => crate::win::shield_icon(),
        }
    }

    fn upload(&self, image: IconImage, ctx: &egui::Context) -> TextureHandle {
        let label = match self {
            Self::File { path, .. } => path.to_string_lossy(),
            Self::Resource { path, .. } => path.as_str().into(),
            Self::Shell { .. } => "Shell item icon".into(),
            Self::Place(place) => places::title(*place).into(),
            Self::Shield => "Windows shield".into(),
        };
        let image = ColorImage::from_rgba_unmultiplied([image.width, image.height], &image.rgba);
        ctx.load_texture(label, image, TextureOptions::LINEAR)
    }
}

pub struct IconCache {
    textures: HashMap<IconSource, Option<TextureHandle>>,
    pending: HashSet<IconSource>,
    tx: Sender<IconSource>,
    rx: Receiver<(IconSource, Option<IconImage>)>,
}

impl IconCache {
    pub fn shield(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        let source = IconSource::Shield;
        self.textures.entry(source.clone()).or_insert_with(|| source.load().map(|image| source.upload(image, ctx)))
            .as_ref().map(TextureHandle::id)
    }

    pub fn new(ctx: egui::Context) -> IconCache {
        let (tx, req_rx) = channel::<IconSource>();
        let (res_tx, rx) = channel();
        std::thread::Builder::new()
            .name("icon-loader".into())
            .spawn(move || {
                // Shell icon extraction requires COM on this thread.
                use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
                let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                while let Ok(source) = req_rx.recv() {
                    let img = source.load();
                    if res_tx.send((source, img)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                if initialized {
                    unsafe { CoUninitialize() };
                }
            })
            .expect("spawn icon thread");
        IconCache { textures: HashMap::new(), pending: HashSet::new(), tx, rx }
    }

    /// Uploads finished icons; call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((source, img)) = self.rx.try_recv() {
            self.pending.remove(&source);
            let tex = img.map(|image| source.upload(image, ctx));
            self.textures.insert(source, tex);
        }
    }

    fn request(&mut self, source: IconSource) -> Option<egui::TextureId> {
        if let Some(t) = self.textures.get(&source) {
            return t.as_ref().map(|t| t.id());
        }
        if self.pending.insert(source.clone()) {
            let _ = self.tx.send(source);
        }
        None
    }

    /// Icon number `index` of an exe, dll or ico file at `size` pixels (the
    /// shell icon for other files); for button bars.
    pub fn for_resource(&mut self, path: &Path, index: i32, size: u32) -> Option<egui::TextureId> {
        self.request(IconSource::Resource { path: path.to_string_lossy().into_owned(), index, size })
    }

    /// The shell icon of a file type (`ext` with or without a dot).
    pub fn for_file_type(&mut self, ext: &str, size: u32) -> Option<egui::TextureId> {
        let ext = ext.trim_start_matches('.').to_ascii_lowercase();
        self.type_icon(&ext, size > 16)
    }

    fn type_icon(&mut self, ext: &str, large: bool) -> Option<egui::TextureId> {
        self.request(IconSource::File { path: format!("x.{ext}").into(), is_dir: false, generic: true, large })
    }

    /// Icon for a file list entry; `None` while loading or when unavailable.
    pub fn for_entry(&mut self, entry: &FileEntry, full: Option<PathBuf>) -> Option<egui::TextureId> {
        if let Some(id) = entry.shell_id()
            && let Some(icon) = self.request(IconSource::Shell { id: id.clone(), large: entry.is_dir })
        {
            return Some(icon);
        }
        if entry.is_dir {
            let path = match entry.wsl_link.as_deref() {
                Some(WslLink::Directory(target)) => Some(target.clone()),
                _ => full,
            };
            return self.for_folder(path);
        }
        let ext = entry.ext().to_ascii_lowercase();
        if let Some(path) = full.filter(|_| PER_FILE.contains(&ext.as_str()))
            && let Some(icon) = self.request(IconSource::File { path, is_dir: false, generic: false, large: false })
        {
            return Some(icon);
        }
        self.type_icon(&ext, false)
    }

    /// The folder's Windows icon, with the plain folder icon as a fallback.
    pub fn for_folder(&mut self, path: Option<PathBuf>) -> Option<egui::TextureId> {
        // Some Windows folders (e.g. Contacts) have custom artwork only at larger sizes.
        if let Some(path) = path
            && let Some(icon) = self.request(IconSource::File { path, is_dir: true, generic: false, large: true })
        {
            return Some(icon);
        }
        self.request(IconSource::File { path: "folder".into(), is_dir: true, generic: true, large: true })
    }

    pub fn for_drive(&mut self, letter: char) -> Option<egui::TextureId> {
        self.request(IconSource::File { path: format!("{letter}:\\").into(), is_dir: true, generic: false, large: false })
    }

    pub(crate) fn for_place(&mut self, place: Place) -> Option<egui::TextureId> {
        self.request(IconSource::Place(place)).or_else(|| self.for_folder(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{ListOptions, Location, list_fs};
    use std::{fs, time::Duration};
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW};
    use windows::core::PCWSTR;

    #[test]
    fn file_list_loads_custom_folder_icon() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Папка с иконкой");
        fs::create_dir(&folder).unwrap();
        let icon = folder.join("folder.ico");
        fs::write(&icon, include_bytes!("../res/mcommander.ico")).unwrap();
        let ini = folder.join("desktop.ini");
        let content: Vec<_> = format!("\u{feff}[.ShellClassInfo]\r\nIconResource={},0\r\n", icon.display())
            .encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(&ini, content).unwrap();
        for (path, attrs) in [(&folder, FILE_ATTRIBUTE_READONLY), (&ini, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)] {
            let path = crate::win::wide_path(path);
            unsafe { SetFileAttributesW(PCWSTR(path.as_ptr()), attrs).unwrap() };
        }

        let options = ListOptions { show_system: true, ..Default::default() };
        let entries = list_fs(temp.path(), options).unwrap();
        let entry = entries.iter().find(|e| !e.is_parent).unwrap();
        let mut cache = IconCache::new(egui::Context::default());
        cache.for_entry(entry, Location::fs(temp.path()).child_path(entry));

        let (source, custom_icon) = cache.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(source, IconSource::File { path, is_dir: true, generic: false, large: true } if path == folder));
        let (_, plain_icon) = cache.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(custom_icon.unwrap().rgba != plain_icon.unwrap().rgba, "custom and plain folder icons match");
    }
}
