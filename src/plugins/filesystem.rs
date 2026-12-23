//! Explicit, read-only directory listing through the Unicode WFX interface.
use super::{Kind, Plugin};
use crate::ignore_list::IgnoreList;
use std::io;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, WIN32_FIND_DATAW};

type Progress = extern "system" fn(i32, *mut u16, *mut u16, i32) -> i32;
type Log = extern "system" fn(i32, i32, *mut u16);
type Request = extern "system" fn(i32, i32, *mut u16, *mut u16, *mut u16, i32) -> i32;
type Init = unsafe extern "system" fn(i32, Progress, Log, Request) -> i32;
type First = unsafe extern "system" fn(*mut u16, *mut WIN32_FIND_DATAW) -> HANDLE;
type Next = unsafe extern "system" fn(HANDLE, *mut WIN32_FIND_DATAW) -> i32;
type Close = unsafe extern "system" fn(HANDLE) -> i32;
extern "system" fn progress(_: i32, _: *mut u16, _: *mut u16, _: i32) -> i32 { 0 }
extern "system" fn log(_: i32, _: i32, _: *mut u16) {}
extern "system" fn decline(_: i32, _: i32, _: *mut u16, _: *mut u16, _: *mut u16, _: i32) -> i32 { 0 }

struct Search(HANDLE, Close);
impl Drop for Search {
    fn drop(&mut self) { unsafe { (self.1)(self.0); } }
}

type Listing = Vec<(String, bool)>;

fn list(plugin: &Plugin, dir: &str, ignore: &IgnoreList) -> io::Result<Listing> {
    if plugin.kind != Kind::FileSystem || ignore.hides_plugin(plugin.name(), dir, true) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let module = plugin.load()?;
    let symbol = |key| module.symbol(key).ok_or_else(|| io::Error::other("This view requires a Unicode WFX plugin."));
    // Signatures from fsplugin.h. The search handle is closed before unloading the module.
    let init = unsafe { std::mem::transmute::<_, Init>(symbol(b"FsInitW\0")?) };
    let first = unsafe { std::mem::transmute::<_, First>(symbol(b"FsFindFirstW\0")?) };
    let next = unsafe { std::mem::transmute::<_, Next>(symbol(b"FsFindNextW\0")?) };
    let close = unsafe { std::mem::transmute::<_, Close>(symbol(b"FsFindClose\0")?) };
    if unsafe { init(0, progress, log, decline) } != 0 { return Err(io::Error::other("WFX initialization failed.")); }
    let mut path = crate::win::wide(dir);
    if path.len() > 1024 { return Err(io::Error::other("WFX path too long.")); }
    path.resize(1024, 0);
    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe { first(path.as_mut_ptr(), &mut data) };
    if handle == INVALID_HANDLE_VALUE { return Err(io::Error::other("Cannot list this WFX directory.")); }
    let _search = Search(handle, close);
    let mut entries = Vec::new();
    for _ in 0..1_000_000 {
        let n = data.cFileName.iter().position(|&w| w == 0).ok_or(io::ErrorKind::InvalidData)?;
        let name = String::from_utf16(&data.cFileName[..n]).map_err(io::Error::other)?;
        let folder = data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        if !matches!(name.as_str(), "" | "." | "..") && !name.contains(['/', '\\'])
            && !ignore.hides_plugin(plugin.name(), &format!("{dir}{name}"), folder) {
            entries.push((name, folder));
        }
        data = WIN32_FIND_DATAW::default();
        if unsafe { next(handle, &mut data) } == 0 { return Ok(entries); }
    }
    Err(io::Error::other("Too many entries in the WFX directory."))
}

pub(super) struct Browser {
    plugin: Plugin,
    dir: String,
    result: std::sync::mpsc::Receiver<io::Result<Listing>>,
    listing: Option<io::Result<Listing>>,
}

impl Browser {
    pub fn open(plugin: Plugin, dir: String, ignore: std::sync::Arc<IgnoreList>, ctx: egui::Context) -> Self {
        let (sender, result) = std::sync::mpsc::channel();
        let state = Self { plugin: plugin.clone(), dir: dir.clone(), result, listing: None };
        std::thread::spawn(move || {
            let _ = sender.send(list(&plugin, &dir, &ignore));
            ctx.request_repaint();
        });
        state
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, ignore: &std::sync::Arc<IgnoreList>) {
        ui.label(format!("{}:{} (read only)", self.plugin.name(), self.dir));
        if self.listing.is_none() { self.listing = self.result.try_recv().ok(); }
        let mut go = None;
        match &self.listing {
            None => { ui.spinner(); return; }
            Some(result) => {
                if self.dir != "\\" && ui.button("[..]").clicked() {
                    go = self.dir.trim_end_matches('\\').rfind('\\').map(|i| self.dir[..=i].to_owned());
                }
                match result {
                    Err(e) => { ui.label(e.to_string()); }
                    Ok(rows) => {
                        egui::ScrollArea::vertical().id_salt("wfx-browser").max_height(160.0)
                            .show_rows(ui, 20.0, rows.len(), |ui, range| {
                                for (name, folder) in &rows[range] {
                                    if *folder {
                                        if ui.button(format!("[{name}]")).clicked() { go = Some(format!("{}{name}\\", self.dir)); }
                                    } else { ui.label(name); }
                                }
                            });
                    }
                }
            }
        }
        if let Some(dir) = go { *self = Self::open(self.plugin.clone(), dir, ignore.clone(), ui.ctx().clone()); }
    }
}

#[test]
fn wfx_listing_filters_plugin_specific_global_and_inherited_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sample.wfx64");
    std::fs::copy(super::tests::build_fixture(dir.path()), &path).unwrap();
    let plugin = Plugin::from_path(path, true).unwrap();
    assert_eq!(list(&plugin, "\\", &IgnoreList::default()).unwrap().len(), 4);
    let ignore = IgnoreList::parse("sample:*.tmp\n*:*secret*\nSample:cache\\\nother:*.txt");
    assert_eq!(list(&plugin, "\\", &ignore).unwrap(), [("данные.txt".into(), false)]);
    assert!(list(&plugin, "\\cache\\", &ignore).is_err());
    assert!(!ignore.hides(std::path::Path::new("C:\\file.tmp"), false));
}
