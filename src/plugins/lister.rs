//! Host the native child window returned by Total Commander WLX plugins.
mod detect;
mod native;

use super::{Kind, Plugin};
use egui::Rect;
use std::io;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

#[derive(Clone, Copy)]
pub(crate) enum Input {
    Key(u16),
    DismissPopup,
}

#[derive(Default)]
pub(crate) struct View {
    host: Option<native::Host>,
    attempted: bool,
    manual: bool,
    active: Option<usize>,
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

    pub fn internal(&mut self) {
        self.host = None;
        self.active = None;
        self.attempted = true;
        self.manual = true;
    }

    pub fn clear(&mut self) {
        self.host = None;
        self.active = None;
        self.attempted = false;
        self.manual = false;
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
        let bounds = native::bounds(area, ctx.pixels_per_point());
        if !self.attempted && auto && !self.manual {
            self.attempted = true;
            for index in 0..self.entries.len() {
                if self.open(index, parent, bounds, &doc, false, quick).is_ok() {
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
            let end = buffer
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(buffer.len());
            String::from_utf8_lossy(&buffer[..end]).into_owned()
        });
        if !force && !detect::matches(expression, doc) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let config = self.config.with_file_name("lsplugin.ini");
        let host = native::Host::open(parent, bounds, module, doc.path, &config, force, quick)?;
        self.host = Some(host);
        self.active = Some(index);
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
