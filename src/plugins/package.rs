use super::{Kind, Plugin};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::TempDir;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

const MANIFEST: &str = "pluginst.inf";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_FILES: usize = 4096;
const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
type Zip = zip::ZipArchive<BufReader<File>>;

pub(crate) struct Package {
    zip: Zip,
    manifest: usize,
    pub(crate) path: PathBuf,
    pub(crate) description: String,
    pub(crate) version: String,
    pub(crate) module: PathBuf,
    pub(crate) kind: Kind,
    folder: String,
    extensions: String,
}

pub(super) struct Prepared {
    pub(super) plugin: Plugin,
    pub(super) files: TempDir,
}

impl Package {
    pub(crate) fn is_manifest(name: &str) -> bool {
        name.eq_ignore_ascii_case(MANIFEST)
    }

    pub(crate) fn is_zip(path: &Path) -> bool {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    }

    pub(crate) fn inspect(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)?;
        let mut zip = Zip::new(BufReader::new(file)).map_err(io::Error::other)?;
        let mut manifests = (0..zip.len()).filter(|&index| {
            zip.name_for_index(index)
                .and_then(Result::ok)
                .is_some_and(|name| Self::is_manifest(&name))
        });
        let Some(manifest) = manifests.next() else {
            return Ok(None);
        };
        if manifests.next().is_some() || zip.len() > MAX_FILES {
            return Err(io::Error::other(
                "The plugin archive contains duplicate manifests or too many entries.",
            ));
        }
        let mut bytes = Vec::new();
        zip.by_index(manifest)
            .map_err(io::Error::other)?
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(io::Error::other("The plugin manifest exceeds 64 KiB."));
        }
        let ini = crate::ini::Ini::parse(&crate::ini::decode_text(&bytes));
        let value = |key| {
            ini.get("plugininstall", key)
                .map(str::trim)
                .unwrap_or_default()
        };
        let kind = match value("type").to_ascii_lowercase().as_str() {
            "wcx" => Kind::Packer,
            "wfx" => Kind::FileSystem,
            "wlx" => Kind::Lister,
            "wdx" => Kind::Content,
            _ => {
                return Err(io::Error::other(
                    "The package must contain a WCX, WFX, WLX or WDX plugin.",
                ));
            }
        };
        let module = member_path(value("file"))?;
        if Kind::from_path(&module) != Some(kind) {
            return Err(io::Error::other(
                "The module extension does not match the plugin type.",
            ));
        }
        let folder = value("defaultdir");
        if !crate::vfs::valid_file_name(folder) {
            return Err(io::Error::other(
                "The plugin manifest has an invalid installation folder.",
            ));
        }
        let mut plugin = Plugin::new(module.clone(), kind, true);
        if kind == Kind::Packer {
            plugin.archive_extension = value("defaultextension").into();
        }
        let extensions = plugin.archive_extensions().collect::<Vec<_>>().join(",");
        Ok(Some(Self {
            zip,
            manifest,
            path: path.into(),
            module,
            kind,
            extensions,
            description: value("description").to_owned(),
            version: value("version").to_owned(),
            folder: folder.into(),
        }))
    }

    fn destination(&self, config: &Path) -> PathBuf {
        config
            .with_extension("plugins")
            .join(self.kind.label().to_ascii_lowercase())
            .join(&self.folder)
    }

    pub(super) fn prepare(mut self, config: &Path, cancel: &AtomicBool) -> io::Result<Prepared> {
        check_cancel(cancel)?;
        let destination = self.destination(config);
        let plugin_root = config.with_extension("plugins");
        let kind_root = destination.parent().unwrap();
        if let Some(parent) = config.parent().filter(|path| !path.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        for dir in [&plugin_root, kind_root, &destination] {
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let meta = dir.symlink_metadata()?;
            if !meta.is_dir() || meta.file_attributes() & crate::format::ATTR_REPARSE != 0 {
                return Err(io::Error::other(
                    "The plugin folder must be a regular directory.",
                ));
            }
        }
        let files = tempfile::Builder::new()
            .prefix("package-")
            .tempdir_in(&destination)?;
        let mut remaining = MAX_EXPANDED;
        let mut buffer = vec![0; 64 * 1024];
        for index in 0..self.zip.len() {
            check_cancel(cancel)?;
            if index == self.manifest {
                continue;
            }
            let mut item = self.zip.by_index(index).map_err(io::Error::other)?;
            let is_dir = item.is_dir();
            let name = item.name().map_err(io::Error::other)?;
            let path = files.path().join(member_path(if is_dir {
                name.strip_suffix(['/', '\\']).unwrap_or(&name)
            } else {
                &name
            })?);
            if let Some(mode) = item.unix_mode() {
                let expected = if is_dir { 0o040000 } else { 0o100000 };
                if mode & 0o170000 != 0 && mode & 0o170000 != expected {
                    return Err(io::Error::other(
                        "The plugin archive contains a link or a special file.",
                    ));
                }
            }
            if is_dir {
                fs::create_dir_all(&path)?;
                continue;
            }
            let size = item.size();
            remaining = remaining
                .checked_sub(size)
                .ok_or_else(|| io::Error::other("The unpacked plugin exceeds 512 MiB."))?;
            fs::create_dir_all(path.parent().unwrap())?;
            let mut output = OpenOptions::new().write(true).create_new(true).open(path)?;
            let mut reader = item.by_ref().take(size + 1);
            let mut copied = 0;
            loop {
                check_cancel(cancel)?;
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                output.write_all(&buffer[..count])?;
                copied += count as u64;
            }
            if copied != size {
                return Err(io::Error::other(
                    "The plugin archive contains an incorrect file size.",
                ));
            }
        }
        let mut plugin = Plugin::from_path(files.path().join(&self.module), true)?;
        // Prefer the x64 member when the manifest names the x86 sibling.
        if let Some(ext) = plugin
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| !ext.ends_with("64"))
        {
            let wide = plugin.path.with_extension(format!("{ext}64"));
            if wide.is_file() {
                plugin.path = wide;
            }
        }
        plugin.path = plugin.checked_path()?;
        plugin.archive_extension = self.extensions;
        check_cancel(cancel)?;
        let module = plugin.load()?;
        let unicode: &[&[u8]] = match plugin.kind {
            Kind::Packer => &[b"OpenArchiveW\0", b"ReadHeaderExW\0", b"ProcessFileW\0"],
            Kind::FileSystem => &[b"FsInitW\0", b"FsFindFirstW\0", b"FsFindNextW\0"],
            Kind::Lister => &[b"ListLoadW\0"],
            Kind::Content => &[b"ContentGetValueW\0"],
        };
        if !unicode.iter().all(|symbol| module.symbol(symbol).is_some())
            && !(plugin.kind == Kind::Lister && module.symbol(b"ListGetPreviewBitmapW\0").is_some())
        {
            return Err(io::Error::other("The package needs a Unicode plugin."));
        }
        Ok(Prepared { plugin, files })
    }
}

fn member_path(name: &str) -> io::Result<PathBuf> {
    let parts = name.split(['/', '\\']);
    if !parts.clone().all(crate::vfs::valid_file_name) {
        return Err(io::Error::other(
            "The plugin archive contains an invalid Windows path.",
        ));
    }
    Ok(parts.collect())
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::other("Plugin installation cancelled."));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::plugins::packer::Packers;
    use zip::write::SimpleFileOptions;

    pub(crate) fn write_package(path: &Path, module: &[u8], extra: Option<&str>) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = SimpleFileOptions::default();
        for (name, data) in [
            ("PLUGINST.INF", b"[plugininstall]\r\ndescription=Test packer\r\nversion=2\r\ntype=WCX\r\nfile=sample.wcx\r\ndefaultdir=sample\r\ndefaultextension=mcd, .mce, xz\r\n".as_slice()),
            ("sample.wcx", b"x86"),
            ("sample.wcx64", module),
            ("docs/Инструкция.txt", b"package documentation"),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        if let Some(name) = extra {
            if name == "link" {
                zip.add_symlink("link", "docs", options).unwrap();
            } else {
                zip.start_file(name, options).unwrap();
                zip.write_all(b"unexpected member").unwrap();
            }
        }
        zip.finish().unwrap();
    }

    #[test]
    fn plugin_package_loads_x64_module_preserves_dependencies_and_associates_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = super::super::tests::build_fixture(dir.path());
        let path = dir.path().join("archive.zip");
        let config = dir.path().join("mcommander.ini");
        write_package(&path, &fs::read(fixture).unwrap(), None);
        let package = Package::inspect(&path).unwrap().unwrap();
        assert_eq!(package.version, "2");
        let prepared = package.prepare(&config, &AtomicBool::new(false)).unwrap();
        assert!(prepared.plugin.path.ends_with("sample.wcx64"));
        let destination = prepared.files.path().to_owned();
        assert!(destination.starts_with(config.with_extension("plugins")));
        assert_eq!(
            fs::read(destination.join("docs/Инструкция.txt")).unwrap(),
            b"package documentation"
        );
        assert!(!destination.join(MANIFEST).exists());
        let packers = Packers::new(std::slice::from_ref(&prepared.plugin), &config);
        assert_eq!(packers.extensions().collect::<Vec<_>>(), ["mcd", "mce"]);
        assert!(packers.handles(Path::new("one.mcd")));
        assert!(packers.handles(Path::new("two.MCE")));
        assert!(!packers.handles(Path::new("three.xz")));
        drop(prepared);
        assert!(!destination.exists());
        assert!(!config.exists());
    }

    #[test]
    fn plugin_package_rejects_bad_members_and_rolls_back_partial_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.zip");
        let config = dir.path().join("mcommander.ini");
        for name in [
            "../outside.txt",
            "docs\\..\\outside.txt",
            "C:/outside.txt",
            "copy:stream",
            "CON.txt",
            "SAMPLE.WCX64",
            "link",
        ] {
            write_package(&path, b"not loaded", Some(name));
            let package = Package::inspect(&path).unwrap().unwrap();
            let destination = package.destination(&config);
            assert!(
                package.prepare(&config, &AtomicBool::new(false)).is_err(),
                "{name}"
            );
            assert!(destination.read_dir().unwrap().next().is_none(), "{name}");
            assert!(!dir.path().join("outside.txt").exists());
        }
        write_package(&path, b"not loaded", None);
        let package = Package::inspect(&path).unwrap().unwrap();
        let destination = package.destination(&config);
        assert!(package.prepare(&config, &AtomicBool::new(false)).is_err());
        assert!(destination.read_dir().unwrap().next().is_none());
        let package = Package::inspect(&path).unwrap().unwrap();
        assert!(package.prepare(&config, &AtomicBool::new(true)).is_err());
        assert!(destination.read_dir().unwrap().next().is_none());
    }

    #[test]
    #[ignore = "requires a local wcx_xz13.zip package"]
    fn plugin_package_installs_real_xz_and_tests_unicode_wcx_reading() {
        let path = std::env::var_os("MCOMMANDER_TEST_XZ_PACKAGE").expect("path to wcx_xz13.zip");
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("mcommander.ini");
        let prepared = Package::inspect(Path::new(&path))
            .unwrap()
            .unwrap()
            .prepare(&config, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(prepared.plugin.archive_extension, "xz");
        assert!(prepared.files.path().join("liblzma64.dll").is_file());
        let archive = temp.path().join("Образец.txt.xz");
        let mut writer = lzma_rust2::XzWriter::new(
            File::create(&archive).unwrap(),
            lzma_rust2::XzOptions::with_preset(1),
        )
        .unwrap();
        writer.write_all(b"Unicode WCX fixture").unwrap();
        drop(writer.finish().unwrap());
        let index = crate::archive::ArchiveIndex::open_wcx(
            &archive,
            prepared.plugin,
            config.with_file_name("wcx.ini"),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(index.items.len(), 1);
        let out = temp.path().join("извлечено.txt");
        crate::archive::extract_one(&index, &index.items[0].path, &out).unwrap();
        assert_eq!(fs::read(out).unwrap(), b"Unicode WCX fixture");
    }
}
