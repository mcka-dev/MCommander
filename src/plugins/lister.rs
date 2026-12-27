//! Host the native child window returned by Total Commander WLX plugins.
pub(super) mod detect;
mod native;

use super::{Kind, Plugin};
use egui::Rect;
use std::io;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

pub(crate) fn thumbnail(plugins: &[Plugin], ini: &Path, path: &Path, size: i32) -> Option<crate::win::IconImage> {
    use windows::Win32::Graphics::Gdi::HBITMAP;
    type Preview = unsafe extern "system" fn(*mut u16, i32, i32, *mut u8, i32) -> HBITMAP;
    let mut prefix = None;
    for plugin in enabled(plugins) {
        let Ok(module) = plugin.load() else { continue };
        let Some(symbol) = module.symbol(b"ListGetPreviewBitmapW\0") else { continue };
        module.set_defaults(b"ListSetDefaultParams\0", ini, 13);
        let bytes = prefix.get_or_insert_with(|| crate::viewer::read_head(path, 8192).ok()).as_mut()?;
        if let Some(f) = module.symbol(b"ListGetDetectString\0") {
            let get: unsafe extern "system" fn(*mut u8, i32) = unsafe { std::mem::transmute(f) };
            let mut buf = [0; 2048];
            unsafe { get(buf.as_mut_ptr(), buf.len() as i32) };
            if !detect::matches(&super::content::ansi_text(&buf), &Document { path, size: path.metadata().ok()?.len(), bytes }) { continue; }
        }
        let get: Preview = unsafe { std::mem::transmute(symbol) };
        let mut path = crate::win::wide_path(path);
        let bitmap = unsafe { get(path.as_mut_ptr(), size, size, bytes.as_mut_ptr(), bytes.len() as i32) };
        if let Some(img) = crate::win::take_thumbnail(bitmap) { return Some(img); }
    }
    None
}

#[derive(Clone, Copy)]
pub(crate) enum Input {
    Key(u16),
    DismissPopup,
}

#[derive(Default)]
pub(crate) struct View {
    host: Option<native::Host>,
    pub params: i32,
    pub percent: Option<u16>,
    pub searched: bool,
    attempted: bool,
    manual: bool,
    force_first: bool,
    active: Option<usize>,
    loaded_path: Option<PathBuf>,
    entries: Vec<Entry>,
    config: PathBuf,
}

struct Entry {
    plugin: Plugin,
    detect: Option<String>,
}

pub(crate) struct Document<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub bytes: &'a [u8],
}

pub(crate) fn enabled(plugins: &[Plugin]) -> impl Iterator<Item = &Plugin> {
    plugins
        .iter()
        .filter(|plugin| plugin.enabled && plugin.kind == Kind::Lister)
}

impl View {
    pub fn configure(&mut self, plugins: &[Plugin], config: &Path) {
        if self
            .entries
            .iter()
            .map(|entry| &entry.plugin)
            .eq(enabled(plugins))
            && self.config == config
        {
            return;
        }
        self.clear();
        self.config = config.to_owned();
        self.entries = enabled(plugins)
            .map(|plugin| Entry {
                plugin: plugin.clone(),
                detect: None,
            })
            .collect();
    }

    pub fn plugins(&self) -> impl Iterator<Item = &Plugin> {
        self.entries.iter().map(|entry| &entry.plugin)
    }

    pub fn available(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn active(&self) -> Option<usize> {
        self.active
            .filter(|_| self.host.as_ref().is_some_and(native::Host::alive))
    }

    pub fn host(&self) -> Option<&native::Host> {
        self.host.as_ref().filter(|h| h.alive())
    }

    pub fn internal(&mut self) {
        self.host = None;
        self.active = None;
        self.loaded_path = None;
        self.attempted = true;
        self.manual = true;
    }

    pub fn clear(&mut self) {
        self.host = None;
        self.active = None;
        self.loaded_path = None;
        self.attempted = false;
        self.manual = false;
        self.force_first = false;
    }

    pub(crate) fn force_first(&mut self) {
        self.force_first = true;
    }

    pub fn defer_document(&mut self) {
        self.loaded_path = None;
        if self.active().is_some() {
            self.hide();
        } else {
            self.clear();
        }
    }

    pub fn next_document(&mut self, doc: Document<'_>) {
        self.percent = None;
        self.searched = false;
        let reused = self.active.zip(self.host.as_ref()).is_some_and(|(index, host)| {
            let entry = &self.entries[index];
            entry.detect.as_ref().is_none_or(|expr| detect::matches(expr, &doc))
                && entry.plugin.load().is_ok_and(|module| host.next(&module, doc.path, self.params))
        });
        if reused {
            self.loaded_path = Some(doc.path.to_owned());
        } else {
            self.clear();
        }
    }

    pub fn hide(&mut self) {
        if let Some(host) = &mut self.host {
            host.hide();
        }
    }

    pub fn take_input(&self) -> Option<Input> {
        self.host.as_ref()?.take_input()
    }

    pub fn update(
        &mut self,
        parent: HWND,
        area: Rect,
        popup: Option<Rect>,
        ctx: &egui::Context,
        doc: Document<'_>,
        auto: bool,
        quick: bool,
    ) -> bool {
        if quick {
            self.params = 2 | 4 | if ctx.theme() == egui::Theme::Dark { 384 } else { 0 };
        }
        let bounds = native::bounds(area, ctx.pixels_per_point());
        if self.host.is_some() && self.loaded_path.as_deref() != Some(doc.path) {
            self.next_document(Document { path: doc.path, size: doc.size, bytes: doc.bytes });
        }
        if !self.attempted && (auto || self.force_first) && !self.manual {
            self.attempted = true;
            for index in 0..self.entries.len() {
                if self.open(index, parent, bounds, &doc, self.force_first, quick).is_ok() {
                    break;
                }
            }
        }
        if let Some(host) = &mut self.host
            && host.alive()
        {
            host.layout(bounds, ctx, popup);
            return true;
        }
        self.host = None;
        self.active = None;
        self.loaded_path = None;
        false
    }

    pub fn select(
        &mut self,
        index: usize,
        parent: HWND,
        area: Rect,
        scale: f32,
        doc: Document<'_>,
    ) -> io::Result<()> {
        self.open(
            index,
            parent,
            native::bounds(area, scale),
            &doc,
            true,
            false,
        )?;
        self.manual = true;
        self.attempted = true;
        if let Some(host) = &self.host {
            host.focus();
        }
        Ok(())
    }

    fn open(
        &mut self,
        index: usize,
        parent: HWND,
        bounds: [i32; 4],
        doc: &Document<'_>,
        force: bool,
        quick: bool,
    ) -> io::Result<()> {
        if !doc.path.is_absolute() {
            return Err(io::Error::other("This view needs a local file."));
        }
        let entry = self.entries.get_mut(index).ok_or(io::ErrorKind::NotFound)?;
        if !force
            && entry
                .detect
                .as_ref()
                .is_some_and(|expr| !detect::matches(expr, doc))
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let module = entry.plugin.load()?;
        let expression = entry.detect.get_or_insert_with(|| {
            let mut buffer = [0u8; 2048];
            if let Some(symbol) = module.symbol(b"ListGetDetectString\0") {
                let get: unsafe extern "system" fn(*mut u8, i32) =
                    unsafe { std::mem::transmute(symbol) };
                unsafe { get(buffer.as_mut_ptr(), buffer.len() as i32) };
            }
            super::content::ansi_text(&buffer)
        });
        if !force && !detect::matches(expression, doc) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let config = self.config.with_file_name("lsplugin.ini");
        let host = native::Host::open(parent, bounds, module, doc.path, &config, force, quick, self.params)?;
        self.percent = None;
        self.searched = false;
        self.host = Some(host);
        self.active = Some(index);
        self.loaded_path = Some(doc.path.to_owned());
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, FindWindowExW, GetClientRect, IsWindow, WINDOW_EX_STYLE,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::{PCWSTR, w};

    pub(crate) struct Parent(pub HWND);

    impl Parent {
        pub(crate) fn new() -> Self {
            Self(
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        w!("WLX test"),
                        WS_OVERLAPPEDWINDOW,
                        0,
                        0,
                        900,
                        600,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .unwrap(),
            )
        }

        pub(crate) fn container(&self) -> HWND {
            unsafe { FindWindowExW(Some(self.0), None, w!("STATIC"), PCWSTR::null()) }.unwrap()
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    pub(crate) fn fixture(dir: &Path) -> Plugin {
        let path = dir.join("fixture.wlx64");
        std::fs::copy(crate::plugins::tests::build_fixture(dir), &path).unwrap();
        Plugin::from_path(path, true).unwrap()
    }

    #[test]
    fn wlx_omitted_close_callback_uses_destroy_window() {
        let dir=tempfile::tempdir().unwrap();
        let dll=crate::plugins::tests::build_fixture_with(dir.path(),&["--cfg","no_close"]);
        let plugin=Plugin::new(dll,Kind::Lister,true);
        let path=dir.path().join("test.wlxtest");
        std::fs::write(&path,b"WLX").unwrap();
        let parent=Parent::new();
        let mut view=View::default();
        view.configure(&[plugin],&dir.path().join("host.ini"));
        let rect=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(320.,200.));
        assert!(view.update(parent.0,rect,None,&egui::Context::default(),Document{path:&path,size:3,bytes:b"WLX"},true,false));
        let child=unsafe{FindWindowExW(Some(parent.container()),None,PCWSTR::null(),PCWSTR::null())}.unwrap();
        view.clear();
        assert!(!unsafe{IsWindow(Some(child)).as_bool()});
    }

    #[test]
    fn wlx_load_next_reuses_the_child_and_falls_back_when_rejected() {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("первый.wlxtest");
        let second = dir.path().join("второй.wlxtest");
        let third = dir.path().join("третий.wlxtest");
        std::fs::write(&first, b"WLX").unwrap();
        std::fs::write(&second, b"WLX NEXT").unwrap();
        std::fs::write(&third, b"WLX").unwrap();
        let mut view = View::default();
        view.configure(&[fixture(dir.path())], &dir.path().join("host.ini"));
        let parent = Parent::new();
        let ctx = egui::Context::default();
        let area = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 320.0));
        let doc = |path, bytes: &'static [u8]| Document { path, size: bytes.len() as u64, bytes };
        assert!(view.update(parent.0, area, None, &ctx, doc(&first, b"WLX"), true, false));
        let host = parent.container();
        let child = unsafe { FindWindowExW(Some(host), None, PCWSTR::null(), PCWSTR::null()) }.unwrap();
        let actions = view.host().unwrap();
        assert!(actions.command(1, 0) && actions.command(2, 7) && actions.command(3, 0));
        assert!(actions.command(4, 67) && !actions.command(4, 100));
        assert!(!actions.dialog(false) && actions.dialog(true));
        assert!(actions.search("слово", 15) && !actions.search("слово", 0));
        assert!(actions.print(&first));
        use windows::Win32::{Foundation::{WPARAM, LPARAM}, UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND}};
        unsafe {
            assert_eq!(SendMessageW(host, WM_COMMAND, Some(WPARAM(23)), Some(LPARAM(42))).0, 71);
            for (item, value) in [(0xfffe, 65), (0xfffa, 0), (0xfffd, 12), (0xfffc, 1), (0xfffb, 3), (0xfff9, 1), (0xfff8, 0)] {
                SendMessageW(host, WM_COMMAND, Some(WPARAM(item << 16 | value)), Some(LPARAM(child.0 as isize)));
            }
        }
        let state = actions.take_updates();
        assert_eq!((state.percent, state.font, state.wrap, state.fit, state.center), (Some(65), Some(12), Some(true), Some(3), Some(true)));
        assert!(state.next && state.focus && !actions.take_updates().next);
        let file = dir.path().join("한글.wlxtest");
        std::fs::write(&file, [42u8; 10000]).unwrap();
        let image = thumbnail(&[view.entries[0].plugin.clone()], &view.config, &file, 96).unwrap();
        assert_eq!((image.width, image.height), (1, 1));
        view.defer_document();
        assert!(view.update(parent.0, area, None, &ctx, doc(&second, b"WLX NEXT"), true, true));
        let mut caption = [0; 64];
        let n = unsafe { GetWindowTextW(child, &mut caption) } as usize;
        assert_eq!(String::from_utf16_lossy(&caption[..n]), "WLX next document");
        assert_eq!(parent.container(), host);
        view.next_document(doc(&third, b"WLX"));
        assert!(!unsafe { IsWindow(Some(host)).as_bool() });
        assert!(view.update(parent.0, area, None, &ctx, doc(&third, b"WLX"), true, false));
    }

    #[test]
    fn hosts_a_unicode_file_filters_and_releases_the_plugin_window() {
        let dir = tempfile::tempdir().unwrap();
        let parent = Parent::new();
        let plugin = fixture(dir.path());
        let observer = plugin.load().unwrap();
        let count: unsafe extern "system" fn() -> u32 =
            unsafe { std::mem::transmute(observer.symbol(b"FixtureClosed\0").unwrap()) };
        let mut view = View::default();
        view.configure(&[plugin], &dir.path().join("mcommander.ini"));
        let path = dir.path().join("한글 папка.wlxtest");
        std::fs::write(&path, "WLX example").unwrap();
        let other = dir.path().join("wrong.txt");
        std::fs::write(&other, "normal text").unwrap();
        let (ctx, rect) = (
            egui::Context::default(),
            Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 340.0)),
        );
        let doc = |path| Document {
            path,
            size: 11,
            bytes: b"WLX example",
        };
        assert!(view.update(parent.0, rect, None, &ctx, doc(&path), true, false));
        assert_eq!(view.active(), Some(0));
        let host = parent.container();
        let child =
            unsafe { FindWindowExW(Some(host), None, w!("STATIC"), w!("WLX fixture")) }.unwrap();
        let mut dimensions = Default::default();
        unsafe { GetClientRect(child, &mut dimensions).unwrap() };
        assert_eq!((dimensions.right, dimensions.bottom), (480, 340));
        assert!(view.select(0, parent.0, rect, 1.0, doc(&other)).is_err());
        assert!(unsafe { IsWindow(Some(child)).as_bool() });
        view.internal();
        assert!(!unsafe { IsWindow(Some(child)).as_bool() });
        assert_eq!(unsafe { count() }, 1);
        assert!(!view.update(parent.0, rect, None, &ctx, doc(&path), true, false));
        view.clear();
        assert!(!view.update(parent.0, rect, None, &ctx, doc(&other), true, true));
    }

    pub(crate) fn copy_peviewer(installed: &Path, destination: &Path) -> Plugin {
        let source = installed.join(r"plugins\wlx\PEViewer");
        for name in ["PEViewer.wlx64", "Signs.txt", "UserDB.txt"] {
            std::fs::copy(source.join(name), destination.join(name)).unwrap();
        }
        Plugin::from_path(destination.join("PEViewer.wlx64"), true).unwrap()
    }

    #[test]
    #[ignore = "requires the local x64 PEViewer from Total Commander"]
    fn installed_peviewer_opens_dll_and_reopens_a_second_module() {
        let installed = Path::new(r"C:\Program Files\totalcmd");
        let dir = tempfile::tempdir().unwrap();
        let plugin = copy_peviewer(installed, dir.path());
        let parent = Parent::new();
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850.0, 520.0));
        let mut view = View::default();
        view.configure(&[plugin], &dir.path().join("mcommander.ini"));
        for name in ["WCMZIP64.DLL", "TOTALCMD64.EXE"] {
            let path = installed.join(name);
            let size = std::fs::metadata(&path).unwrap().len();
            let bytes = crate::viewer::read_head(&path, 8192).unwrap();
            assert!(
                view.update(
                    parent.0,
                    rect,
                    None,
                    &ctx,
                    Document {
                        path: &path,
                        bytes: &bytes,
                        size
                    },
                    true,
                    false
                ),
                "{name}"
            );
            let host = parent.container();
            let child =
                unsafe { FindWindowExW(Some(host), None, PCWSTR::null(), PCWSTR::null()) }.unwrap();
            assert!(
                unsafe { FindWindowExW(Some(child), None, PCWSTR::null(), PCWSTR::null()) }.is_ok()
            );
            view.clear();
            assert!(!unsafe { IsWindow(Some(host)).as_bool() });
        }
    }
}
