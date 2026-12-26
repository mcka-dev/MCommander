//! Configuration and compatibility checks for native Total Commander modules.

pub(crate) mod content;
pub(crate) mod filesystem;
pub(crate) mod lister;
pub(crate) mod packer;
mod credentials;
#[cfg(test)]
mod official_tests;

use crate::ini::Ini;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows::core::{PCSTR, PCWSTR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Packer,
    FileSystem,
    Lister,
    Content,
}

impl Kind {
    fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.trim_end_matches("64") {
            "wcx" => Some(Self::Packer),
            "wfx" => Some(Self::FileSystem),
            "wlx" => Some(Self::Lister),
            "wdx" => Some(Self::Content),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Packer => "WCX",
            Self::FileSystem => "WFX",
            Self::Lister => "WLX",
            Self::Content => "WDX",
        }
    }

    fn required(self) -> &'static [&'static [&'static [u8]]] {
        match self {
            Self::Packer => &[
                &[b"OpenArchiveW\0", b"OpenArchive\0"],
                &[b"ReadHeaderExW\0", b"ReadHeaderEx\0", b"ReadHeader\0"],
                &[b"ProcessFileW\0", b"ProcessFile\0"],
                &[b"CloseArchive\0"],
            ],
            Self::FileSystem => &[
                &[b"FsInitW\0", b"FsInit\0"],
                &[b"FsFindFirstW\0", b"FsFindFirst\0"],
                &[b"FsFindNextW\0", b"FsFindNext\0"],
                &[b"FsFindClose\0"],
            ],
            Self::Lister => &[&[b"ListLoadW\0", b"ListLoad\0", b"ListGetPreviewBitmapW\0"]],
            Self::Content => &[
                &[b"ContentGetSupportedField\0"],
                &[b"ContentGetValueW\0", b"ContentGetValue\0"],
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plugin {
    pub path: PathBuf,
    pub kind: Kind,
    pub enabled: bool,
    pub archive_extension: String,
}

impl Plugin {
    pub(crate) fn new(path: PathBuf, kind: Kind, enabled: bool) -> Self {
        Self { path, kind, enabled, archive_extension: String::new() }
    }

    fn from_path(path: PathBuf, enabled: bool) -> io::Result<Self> {
        let kind = Kind::from_path(&path)
            .ok_or_else(|| io::Error::other("Choose a WCX, WFX, WLX or WDX module."))?;
        if !path.is_absolute() {
            return Err(io::Error::other("Enter the full path to the plugin."));
        }
        Ok(Self::new(path, kind, enabled))
    }

    pub fn name(&self) -> &str {
        self.path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    }

    pub(crate) fn load(&self) -> io::Result<Module> {
        if !self.enabled {
            return Err(io::Error::other("The plugin is disabled."));
        }
        let path = self.checked_path()?.canonicalize()?;
        let wide = crate::win::wide_path(&path);
        let module = Module(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
            }
            .map_err(io::Error::other)?,
        );
        for required in self.kind.required() {
            if required
                .iter()
                .all(|symbol| module.symbol(symbol).is_none())
            {
                let symbol = String::from_utf8_lossy(&required[0][..required[0].len() - 1]);
                return Err(io::Error::other(format!(
                    "{} module is missing the {symbol} entry point",
                    self.kind.label()
                )));
            }
        }
        Ok(module)
    }

    fn checked_path(&self) -> io::Result<PathBuf> {
        match check_header(&self.path) {
            Ok(()) => Ok(self.path.clone()),
            Err(error) => {
                let extension = self.kind.label().to_ascii_lowercase();
                if self.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(&extension)) {
                    let x64 = self.path.with_extension(format!("{extension}64"));
                    check_header(&x64).map(|()| x64).map_err(|fallback| {
                        if fallback.kind() == io::ErrorKind::NotFound { error } else { fallback }
                    })
                } else {
                    Err(error)
                }
            }
        }
    }
}

pub(crate) struct Module(HMODULE);

impl Module {
    fn identity(&self) -> usize {
        self.0.0 as usize
    }

    pub(crate) fn symbol(&self, name: &[u8]) -> windows::Win32::Foundation::FARPROC {
        assert_eq!(name.last(), Some(&0));
        unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr())) }
    }

    fn set_defaults(&self, symbol: &'static [u8], path: &Path, low: u32) {
        #[repr(C)]
        struct Params {
            size: i32,
            low: u32,
            high: u32,
            ini: [u8; 260],
        }
        let Some(symbol) = self.symbol(symbol) else { return };
        let text = path.to_string_lossy();
        let encoded = crate::params::legacy_encode(&text, false);
        if encoded.len() >= 260 || encoded.contains(&0) || content::ansi_text(&encoded) != text {
            return;
        }
        let mut params = Params { size: size_of::<Params>() as i32, low, high: 2, ini: [0; 260] };
        params.ini[..encoded.len()].copy_from_slice(&encoded);
        let set: unsafe extern "system" fn(*mut Params) = unsafe { std::mem::transmute(symbol) };
        unsafe { set(&mut params) };
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

fn check_header(path: &Path) -> io::Result<()> {
    let mut file = std::fs::File::open(path)?;
    let invalid = || io::Error::other("The plugin is not a Windows DLL.");
    let mut dos = [0; 64];
    file.read_exact(&mut dos).map_err(|_| invalid())?;
    if dos[..2] != *b"MZ" {
        return Err(invalid());
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap());
    if offset < 64 {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut pe = [0; 26];
    file.read_exact(&mut pe).map_err(|_| invalid())?;
    if pe[..4] != *b"PE\0\0" || u16::from_le_bytes(pe[22..24].try_into().unwrap()) & 0x2000 == 0 {
        return Err(invalid());
    }
    if u16::from_le_bytes(pe[4..6].try_into().unwrap()) != 0x8664
        || u16::from_le_bytes(pe[24..26].try_into().unwrap()) != 0x020b
    {
        return Err(io::Error::other("MCommander requires an x64 plugin."));
    }
    Ok(())
}

pub(crate) fn read(ini: &Ini) -> Vec<Plugin> {
    (0..256)
        .map_while(|i| {
            let section = format!("Plugin{i}");
            let path = ini.get(&section, "Path")?;
            Some(Plugin::from_path(
                PathBuf::from(path),
                ini.get_bool(&section, "Enabled", true),
            ).map(|mut plugin| {
                if plugin.kind == Kind::Packer {
                    plugin.archive_extension = ini.get(&section, "ArchiveExtension").unwrap_or_default().into();
                }
                plugin
            }))
        })
        .filter_map(Result::ok)
        .collect()
}

pub(crate) fn write(ini: &mut Ini, plugins: &[Plugin]) {
    for (i, plugin) in plugins.iter().enumerate() {
        let section = format!("Plugin{i}");
        ini.set(&section, "Path", plugin.path.to_string_lossy());
        ini.set(&section, "Enabled", u8::from(plugin.enabled));
        if plugin.kind == Kind::Packer {
            ini.set(&section, "ArchiveExtension", &plugin.archive_extension);
        }
    }
}

pub(crate) struct Editor {
    pub pending: Vec<Plugin>,
    path: String,
    status: String,
    browser: Option<filesystem::Browser>,
}

impl Editor {
    pub fn new(pending: Vec<Plugin>, source: Option<&Path>) -> Self {
        Self {
            pending,
            path: source
                .filter(|path| Kind::from_path(path).is_some())
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into_owned(),
            status: String::new(),
            browser: None,
        }
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, ignore: &std::sync::Arc<crate::ignore_list::IgnoreList>,
        runtime: &filesystem::Runtime, config: &Path,
    ) -> Option<usize> {
        ui.horizontal(|ui| {
            ui.add(crate::text_edit::field(&mut self.path, 410.0).hint_text("Full path to plugin"));
            if ui.button("Browse…").clicked() {
                let initial = self.pending.last().map_or_else(
                    || std::env::current_dir().unwrap_or_default(),
                    |plugin| plugin.path.clone(),
                );
                match crate::win::file_dialog::pick(&initial, false) {
                    Ok(Some(path)) => self.path = path.to_string_lossy().into_owned(),
                    Ok(None) => {}
                    Err(error) => self.status = error.message(),
                }
            }
            if ui.button("Add").clicked() {
                let path =
                    PathBuf::from(crate::vfs::expand_env(self.path.trim().trim_matches('"')));
                match Plugin::from_path(path, true).and_then(|mut plugin| {
                    plugin.path = plugin.checked_path()?;
                    if self.pending.iter().any(|existing| {
                        existing
                            .path
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&plugin.path.to_string_lossy())
                    }) {
                        return Err(io::Error::other("This plugin is already listed"));
                    }
                    Ok(plugin)
                }) {
                    Ok(plugin) => {
                        self.pending.push(plugin);
                        self.path.clear();
                        self.status.clear();
                    }
                    Err(error) => self.status = error.to_string(),
                }
            }
        });
        let mut remove = None;
        egui::ScrollArea::vertical()
            .max_height(280.0)
            .show(ui, |ui| {
                for (i, plugin) in self.pending.iter_mut().enumerate() {
                    ui.push_id(i, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut plugin.enabled, "Enabled");
                            ui.label(plugin.kind.label());
                            ui.label(plugin.name())
                                .on_hover_text(plugin.path.display().to_string());
                            if plugin.kind == Kind::Lister {
                                ui.label("F3 / Ctrl+Q")
                                    .on_hover_text("Save with OK, select a supported file, and press F3 or Ctrl+Q.");
                            }
                            if plugin.kind == Kind::Packer {
                                ui.add(crate::text_edit::field(&mut plugin.archive_extension, 92.0).hint_text("Extension"))
                                    .on_hover_text("Archive extension, for example lst. Built-in formats take precedence.");
                                if plugin.enabled && ui.button("Configure...").clicked() {
                                    self.status=packer::configure(plugin,config).err().map(|e|e.to_string()).unwrap_or_default();
                                }
                            }
                            if ui
                                .add_enabled(plugin.enabled, egui::Button::new("Check interface"))
                                .on_hover_text("Load this module to check its required exports")
                                .clicked()
                            {
                                self.status = match plugin.load() {
                                    Ok(_) if plugin.kind == Kind::Lister =>
                                        "WLX interface available. Click OK, then press F3 on a supported file.".into(),
                                    Ok(_) => match crate::win::file_version(&plugin.path) {
                                        Some((hi, lo)) => format!(
                                            "Interface available. File version {}.{}.{}.{}",
                                            hi >> 16,
                                            hi & 0xffff,
                                            lo >> 16,
                                            lo & 0xffff
                                        ),
                                        None => {
                                            "Interface available. No file version resource.".into()
                                        }
                                    },
                                    Err(error) => error.to_string(),
                                };
                            }
                            if plugin.kind == Kind::FileSystem && plugin.enabled
                                && ui.add_enabled(self.browser.is_none(), egui::Button::new("Browse")).clicked() {
                                self.browser = Some(filesystem::Browser::open(
                                    plugin.clone(), "\\".into(), ignore.clone(), ui.ctx().clone(), runtime.clone(), config.to_owned(),
                                ));
                            }
                            if ui.button("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                    });
                }
            });
        if let Some(i) = remove {
            self.pending.remove(i);
        }
        if let Some(browser) = &mut self.browser {
            browser.draw(ui, ignore);
            if ui.button("Close listing").clicked() { self.browser = None; }
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        crate::dialogs::buttons(ui, &["OK", "Cancel"], Some(0))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn build_fixture(dir: &Path) -> PathBuf {
        build_fixture_with(dir, &[])
    }

    pub(crate) fn build_fixture_with(dir: &Path, args: &[&str]) -> PathBuf {
        let output = dir.join("fixture.dll");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/tc_plugin.rs");
        let source = super::official_tests::trace_fixture(source,dir);
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let result = std::process::Command::new(rustc)
            .args(["--crate-type=cdylib", "--edition=2024"])
            .args(args)
            .arg(source)
            .arg("-o")
            .arg(&output)
            .output()
            .expect("run rustc");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        output
    }

    #[test]
    fn plugin_paths_with_legacy_extensions_find_the_matching_x64_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = build_fixture(dir.path());
        for extension in ["wcx", "wfx", "wlx", "wdx"] {
            let original = dir.path().join(format!("demo.{extension}"));
            let x64 = original.with_extension(format!("{extension}64"));
            std::fs::write(&original, b"wrong architecture").unwrap();
            std::fs::copy(&fixture, &x64).unwrap();
            let plugin = Plugin::from_path(original, true).unwrap();
            assert_eq!(plugin.checked_path().unwrap(), x64);
            assert!(plugin.load().is_ok(), "{extension}");
        }
    }

    #[test]
    fn loads_and_persists_each_x64_plugin_kind_and_reports_disabled_or_invalid_modules() {
        let dir = tempfile::tempdir().unwrap();
        let sample = build_fixture(dir.path());
        let mut plugins = Vec::new();
        for (extension, kind) in [
            ("wcx64", Kind::Packer),
            ("wfx64", Kind::FileSystem),
            ("wlx64", Kind::Lister),
            ("wdx64", Kind::Content),
        ] {
            let path = dir.path().join(format!("пример.{extension}"));
            std::fs::copy(&sample, &path).unwrap();
            let plugin = Plugin::from_path(path, true).unwrap();
            assert_eq!(plugin.kind, kind);
            assert!(plugin.load().is_ok());
            plugins.push(plugin);
        }
        plugins[0].enabled = false;
        assert!(
            plugins[0]
                .load()
                .err()
                .unwrap()
                .to_string()
                .contains("disabled")
        );
        let mut ini = Ini::default();
        write(&mut ini, &plugins);
        assert_eq!(read(&ini), plugins);

        let invalid = dir.path().join("wrong.wdx");
        let mut header = [0; 90];
        header[..2].copy_from_slice(b"MZ");
        header[60..64].copy_from_slice(&64u32.to_le_bytes());
        header[64..68].copy_from_slice(b"PE\0\0");
        header[68..70].copy_from_slice(&0x14cu16.to_le_bytes());
        header[86..88].copy_from_slice(&0x2000u16.to_le_bytes());
        std::fs::write(&invalid, header).unwrap();
        assert!(
            Plugin::from_path(invalid, true)
                .unwrap()
                .load()
                .err()
                .unwrap()
                .to_string()
                .contains("x64")
        );
        let missing = Plugin::from_path(dir.path().join("missing.wdx64"), true).unwrap();
        assert_eq!(
            missing.load().err().unwrap().kind(),
            io::ErrorKind::NotFound
        );
    }
}
