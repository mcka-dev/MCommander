//! Archives as browsable directories. ZIP is read and written in place
//! (add / delete by rebuilding the archive); 7z, tar (plain, gz, xz, bz2,
//! zst) and RAR are read, and 7z/tar archives can be created.

mod shell;
mod sevenzip_cli;
pub(crate) mod external;
pub(crate) mod rar_write;

use crate::format::{ATTR_ARCHIVE, ATTR_DIRECTORY};
use crate::vfs::FileEntry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};
use std::time::SystemTime;
use zip::write::SimpleFileOptions;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Xz,
    Bzip2,
    Zstd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar(Compression),
    Stream(Compression),
    Rar,
    Windows(&'static str),
    Legacy(&'static str),
    Wcx,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Encryption {
    #[default]
    None,
    Aes128,
    Aes192,
    Aes256,
}

impl Encryption {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Aes128 => "AES-128",
            Self::Aes192 => "AES-192",
            Self::Aes256 => "AES-256",
        }
    }

    fn zip(self) -> Option<zip::AesMode> {
        match self {
            Self::None => None,
            Self::Aes128 => Some(zip::AesMode::Aes128),
            Self::Aes192 => Some(zip::AesMode::Aes192),
            Self::Aes256 => Some(zip::AesMode::Aes256),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Method { #[default] Lzma2, Lzma, Ppmd, Bzip2 }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WcxOutput {
    #[default]
    Archive,
    Volumes,
    Media,
    Sfx,
}

impl WcxOutput {
    pub fn destination(self, archive: &Path) -> PathBuf {
        match self {
            Self::Sfx => archive.with_extension("exe"),
            _ => archive.to_path_buf(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackSettings {
    pub level: u8,
    pub method: Method,
    pub word_size: Option<u32>,
    pub dictionary_mib: Option<u16>,
    pub threads: u8,
    pub solid_mib: Option<u32>,
    pub newest_date: bool,
    pub encryption: Encryption,
    pub password: crate::remote::Secret,
    pub encrypt_headers: bool,
    pub plugin_encrypt: bool,
    pub external: bool,
    pub wcx_output: WcxOutput,
}

impl Default for PackSettings {
    fn default() -> Self {
        Self { level: 6, method: Method::default(), word_size: None, dictionary_mib: None, threads: 1, solid_mib: None, newest_date: false, encryption: Encryption::None,
            password: crate::remote::Secret::default(), encrypt_headers: false, plugin_encrypt: false, external: false, wcx_output: WcxOutput::Archive }
    }
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::SevenZ => "7z",
            Format::Tar(Compression::None) => "TAR",
            Format::Tar(Compression::Gzip) => "TAR.GZ",
            Format::Tar(Compression::Xz) => "TAR.XZ",
            Format::Tar(Compression::Bzip2) => "TAR.BZ2",
            Format::Tar(Compression::Zstd) => "TAR.ZST",
            Format::Stream(c) => match c {
                Compression::Gzip => "GZ", Compression::Bzip2 => "BZ2", Compression::Xz => "XZ",
                Compression::Zstd => "ZST", Compression::None => "Raw",
            },
            Format::Rar => "RAR",
            Format::Windows(ext) | Format::Legacy(ext) => ext,
            Format::Wcx => "WCX",
        }
    }

    /// Only ZIP archives can be modified in place.
    pub fn writable(self) -> bool {
        self == Format::Zip
    }
}

/// Archive format by file name, `None` for anything that is not an archive.
pub fn format_of(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();
    let ends = |exts: &[&str]| exts.iter().any(|e| lower.ends_with(e));
    Some(if ends(&[".zip", ".jar", ".war", ".ear", ".apk", ".nupkg", ".vsix", ".xpi", ".cbz", ".epub"]) {
        Format::Zip
    } else if ends(&[".7z", ".cb7"]) {
        Format::SevenZ
    } else if ends(&[".rar", ".cbr"]) {
        Format::Rar
    } else if ends(&[".tar.gz", ".tgz"]) {
        Format::Tar(Compression::Gzip)
    } else if ends(&[".tar.xz", ".txz"]) {
        Format::Tar(Compression::Xz)
    } else if ends(&[".tar.bz2", ".tbz", ".tbz2"]) {
        Format::Tar(Compression::Bzip2)
    } else if ends(&[".tar.zst", ".tzst"]) {
        Format::Tar(Compression::Zstd)
    } else if ends(&[".tar", ".cbt"]) {
        Format::Tar(Compression::None)
    } else if ends(&[".gz"]) {
        Format::Stream(Compression::Gzip)
    } else if ends(&[".bz2"]) {
        Format::Stream(Compression::Bzip2)
    } else if ends(&[".xz"]) {
        Format::Stream(Compression::Xz)
    } else if ends(&[".zst"]) {
        Format::Stream(Compression::Zstd)
    } else if let Some(ext) = ["CAB", "CPIO", "XAR"].into_iter()
        .find(|ext| lower.rsplit_once('.').is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(ext))) {
        Format::Windows(ext)
    } else if ends(&[".arj"]) {
        Format::Legacy("ARJ")
    } else if ends(&[".lzh", ".lha"]) {
        Format::Legacy("LZH")
    } else {
        return None;
    })
}

/// Extensions opened as directories with Enter.
pub fn is_archive_name(name: &str) -> bool {
    format_of(name).is_some()
}

#[derive(Clone, Debug)]
pub struct ArchiveItem {
    /// Normalized path with `/` separators, no leading or trailing slash.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Position in the archive (ZIP central directory index).
    pub index: usize,
}

#[derive(Debug)]
pub struct ArchiveIndex {
    pub path: PathBuf,
    pub format: Format,
    pub items: Vec<ArchiveItem>,
    pub modified: Option<SystemTime>,
    native: bool,
    cli: Option<PathBuf>,
    password: Option<crate::remote::Secret>,
    packer: Option<(crate::plugins::Plugin, PathBuf)>,
}

struct UnlockedArchive {
    path: PathBuf,
    stamp: crate::archive_edit::Stamp,
    password: crate::remote::Secret,
}

static UNLOCKED_ARCHIVES: Mutex<Vec<UnlockedArchive>> = Mutex::new(Vec::new());

fn archive_password(path: &Path) -> Option<crate::remote::Secret> {
    if UNLOCKED_ARCHIVES.lock().unwrap().is_empty() { return None; }
    let path = path.canonicalize().ok()?;
    let stamp = crate::archive_edit::Stamp::read(&path).ok()?;
    let mut entries = UNLOCKED_ARCHIVES.lock().unwrap();
    entries.retain(|entry| entry.path != path || entry.stamp == stamp);
    entries.iter().find(|entry| entry.path == path).map(|entry| entry.password.clone())
}

pub(crate) fn unlock(path: &Path, password: crate::remote::Secret, cancel: &AtomicBool) -> io::Result<()> {
    let path = path.canonicalize()?;
    let stamp = crate::archive_edit::Stamp::read(&path)?;
    let index = ArchiveIndex::open_with_password(&path, Some(password.clone()), None)?;
    let copy_checked = |reader: &mut dyn Read| -> io::Result<()> {
        let mut buffer = vec![0; 128 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
            if reader.read(&mut buffer)? == 0 { return Ok(()); }
        }
    };
    match index.format {
        Format::Windows(_) | Format::Legacy(_) | Format::Stream(_) | Format::Wcx => return Err(io::ErrorKind::Unsupported.into()),
        Format::Zip => {
            let mut reader = open_archive(&path)?;
            let mut encrypted = None;
            for i in 0..reader.len() {
                if reader.by_index_raw(i).map_err(other)?.encrypted() { encrypted = Some(i); break; }
            }
            let item = encrypted.ok_or_else(|| io::Error::other("This ZIP contains no password-protected files."))?;
            copy_checked(&mut reader.by_index_decrypt(item, password.0.as_bytes()).map_err(other)?)?;
        }
        Format::SevenZ => {
            // A plain or empty first entry says nothing about the password.
            // Encrypted headers were already checked when opening the index.
            if let Ok(archive) = sevenz_rust2::Archive::open(&path) {
                let encrypted = archive.blocks.iter().position(|block| block.coders.iter()
                    .any(|coder| coder.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256))
                    .ok_or_else(|| io::Error::other("This 7z contains no password-protected files."))?;
                let mut checked = false;
                for_each_entry(&index, &|_| true, &mut |item, reader| {
                    if archive.stream_map.file_block_index.get(item.index) != Some(&Some(encrypted)) || item.size == 0 {
                        return Ok(true);
                    }
                    copy_checked(reader)?;
                    checked = true;
                    Ok(false)
                }, cancel)?;
                if !checked { return Err(io::Error::other("No encrypted stream to check.")); }
            }
        }
        Format::Rar => {
            let mut encrypted = false;
            for entry in rar_archive(&path, Some(&password)).open_for_listing().map_err(other)? {
                if entry.map_err(other)?.is_encrypted() {
                    encrypted = true;
                    break;
                }
            }
            if !encrypted { return Err(io::Error::other("This RAR contains no password-protected files.")); }
            verify(&index, cancel)?;
        }
        _ => return Err(io::Error::other("Password entry is available for ZIP, 7z and RAR archives.")),
    }
    if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
    if crate::archive_edit::Stamp::read(&path)? != stamp {
        return Err(io::Error::other("The archive changed while checking the password."));
    }
    let mut unlocked = UNLOCKED_ARCHIVES.lock().unwrap();
    unlocked.retain(|entry| entry.path != path);
    if unlocked.len() == 16 { unlocked.remove(0); }
    unlocked.push(UnlockedArchive { path, stamp, password });
    Ok(())
}

pub fn normalize_inner(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

pub fn open_archive(path: &Path) -> io::Result<zip::ZipArchive<BufReader<File>>> {
    let file = File::open(path)?;
    zip::ZipArchive::new(BufReader::new(file)).map_err(io::Error::other)
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn rar_archive<'a>(path: &'a Path, password: Option<&'a crate::remote::Secret>) -> unrar::Archive<'a> {
    match password {
        Some(password) => unrar::Archive::with_password(path, password.0.as_bytes()),
        None => unrar::Archive::new(path),
    }
}

/// Decompressing reader for a tar archive.
fn tar_reader(path: &Path, c: Compression) -> io::Result<tar::Archive<Box<dyn Read>>> {
    let mut tar = tar::Archive::new(decompressed(path, c)?);
    // Read through the end markers so the decoder checks its trailer.
    tar.set_ignore_zeros(true);
    Ok(tar)
}

fn decompressed(path: &Path, c: Compression) -> io::Result<Box<dyn Read>> {
    let file = BufReader::new(File::open(path)?);
    let reader: Box<dyn Read> = match c {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(file, true)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        Compression::Zstd => Box::new(ruzstd::decoding::StreamingDecoder::new(file).map_err(other)?),
    };
    Ok(reader)
}

pub(crate) fn dos_time(dos: u32) -> Option<SystemTime> {
    zip::DateTime::try_from_msdos((dos >> 16) as u16, (dos & 0xFFFF) as u16).ok().and_then(zip_time_to_system)
}

impl ArchiveIndex {
    pub(crate) fn open_wcx(path: &Path, plugin: crate::plugins::Plugin, ini: PathBuf, cancel: &AtomicBool) -> io::Result<Self> {
        let items = crate::plugins::packer::list_with_cancel(&plugin, &ini, path, cancel)?;
        validate_tree(items.iter().map(|item| (item.path.as_str(), item.is_dir)))?;
        Ok(Self {
            path: path.to_owned(), format: Format::Wcx, items,
            modified: path.metadata().and_then(|meta| meta.modified()).ok(),
            native: false, cli: None, password: None, packer: Some((plugin, ini)),
        })
    }

    /// Opens an archive by its extension; unknown extensions are tried as ZIP
    /// (Ctrl+PgDn on a self-extracting or renamed archive).
    pub fn open(path: &Path) -> io::Result<ArchiveIndex> {
        Self::open_with_password(path, archive_password(path), None)
    }

    fn open_with_password(path: &Path, password: Option<crate::remote::Secret>, cli: Option<&Path>) -> io::Result<ArchiveIndex> {
        let format = format_of(&path.to_string_lossy()).unwrap_or(Format::Zip);
        if password.is_none() && matches!(format, Format::Windows(_) | Format::Rar | Format::SevenZ) {
            match shell::list(path) {
                Ok(items) => {
                    let modified = path.metadata().and_then(|meta| meta.modified()).ok();
                    return Ok(ArchiveIndex { path: path.to_owned(), format, items, modified, native: true, cli: None, password, packer: None });
                }
                Err(shell_error) if matches!(format, Format::Windows(_)) => {
                    return Self::open_cli(path, format, cli).map_err(|error| {
                        if cli.is_none() && error.kind() == io::ErrorKind::NotFound { shell_error } else { error }
                    });
                }
                Err(_) => {}
            }
        }
        if matches!(format, Format::Legacy(_)) { return Self::open_cli(path, format, cli); }
        Self::open_builtin(path, format, password)
    }

    pub(crate) fn for_unpack(path: &Path, code_page: Option<u32>, cli: Option<&Path>) -> io::Result<ArchiveIndex> {
        if code_page.is_some() && format_of(&path.to_string_lossy()).unwrap_or(Format::Zip) == Format::Zip {
            return Self::open_encoded(path, Format::Zip, archive_password(path), code_page);
        }
        Self::open_with_password(path, archive_password(path), cli)
    }

    fn open_builtin(path: &Path, format: Format, password: Option<crate::remote::Secret>) -> io::Result<ArchiveIndex> {
        Self::open_encoded(path, format, password, None)
    }

    fn open_cli(path: &Path, format: Format, program: Option<&Path>) -> io::Result<ArchiveIndex> {
        let program = program.map_or_else(sevenzip_cli::installed, |program| {
            if program.is_absolute() && program.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
                program.canonicalize()
            } else {
                Err(io::Error::new(io::ErrorKind::InvalidInput, "Choose an absolute path to the 7-Zip executable."))
            }
        })?;
        let items = sevenzip_cli::list(&program, &std::path::absolute(path)?, format)?;
        let modified = path.metadata().and_then(|meta| meta.modified()).ok();
        Ok(ArchiveIndex { path: path.to_owned(), format, items, modified, native: false, cli: Some(program), password: None, packer: None })
    }

    fn open_encoded(path: &Path, format: Format, password: Option<crate::remote::Secret>, code_page: Option<u32>) -> io::Result<ArchiveIndex> {
        let mut items = Vec::new();
        match format {
            Format::Windows(_) | Format::Wcx => return Err(io::ErrorKind::Unsupported.into()),
            Format::Legacy(_) => return Self::open_cli(path, format, None),
            Format::Zip => {
                let mut zip = open_archive(path)?;
                for i in 0..zip.len() {
                    let f = zip.by_index_raw(i).map_err(other)?;
                    let name = match code_page {
                        Some(cp) => crate::viewer::decode_forced(f.name_raw(), cp),
                        None => f.name().map_err(other)?,
                    };
                    if f.is_dir() && matches!(name.as_ref(), "./" | ".\\") { continue; }
                    let norm = normalize_inner(&name).ok_or_else(|| io::Error::other("Invalid ZIP entry name."))?;
                    items.push(ArchiveItem {
                        path: norm,
                        is_dir: f.is_dir(),
                        size: f.size(),
                        modified: f.last_modified().and_then(zip_time_to_system),
                        index: i,
                    });
                }
            }
            Format::SevenZ => {
                let archive = match &password {
                    Some(password) => sevenz_rust2::Archive::open_with_password(path, &password.0.as_str().into()),
                    None => sevenz_rust2::Archive::open(path),
                }.map_err(|error| {
                    if matches!(error, sevenz_rust2::Error::PasswordRequired) {
                        io::Error::other("This archive requires a password. Use Files > Unlock Archive.")
                    } else {
                        other(error)
                    }
                })?;
                for (i, f) in archive.files.iter().enumerate() {
                    let Some(norm) = normalize_inner(f.name()) else { continue };
                    items.push(ArchiveItem {
                        path: norm,
                        is_dir: f.is_directory(),
                        size: f.size(),
                        modified: f.has_last_modified_date.then(|| SystemTime::from(f.last_modified_date())),
                        index: i,
                    });
                }
            }
            Format::Stream(c) => {
                let name = path.file_stem().and_then(|n| n.to_str()).and_then(normalize_inner)
                    .ok_or_else(|| io::Error::other("Invalid compressed file name."))?;
                let size = io::copy(&mut decompressed(path, c)?, &mut io::sink())?;
                items.push(ArchiveItem { path: name, is_dir: false, size, modified: path.metadata()?.modified().ok(), index: 0 });
            }
            Format::Tar(c) => {
                let mut tar = tar_reader(path, c)?;
                for (i, entry) in tar.entries()?.enumerate() {
                    let entry = entry?;
                    let Some(norm) = normalize_inner(&entry.path()?.to_string_lossy()) else { continue };
                    let header = entry.header();
                    items.push(ArchiveItem {
                        path: norm,
                        is_dir: header.entry_type().is_dir(),
                        size: header.size().unwrap_or(0),
                        modified: header.mtime().ok().and_then(|s| SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(s))),
                        index: i,
                    });
                }
            }
            Format::Rar => {
                let listing = rar_archive(path, password.as_ref()).open_for_listing().map_err(other)?;
                for (i, header) in listing.enumerate() {
                    let header = header.map_err(other)?;
                    let Some(norm) = normalize_inner(&header.filename.to_string_lossy()) else { continue };
                    items.push(ArchiveItem {
                        path: norm,
                        is_dir: header.is_directory(),
                        size: header.unpacked_size,
                        modified: dos_time(header.file_time),
                        index: i,
                    });
                }
            }
        }
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        Ok(ArchiveIndex { path: path.to_path_buf(), format, items, modified, native: false, cli: None, password, packer: None })
    }

    /// Direct children of `inner` (empty = root), including directories that
    /// only exist implicitly as path prefixes.
    pub fn children(&self, inner: &str) -> Vec<FileEntry> {
        let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
        let mut dirs: BTreeMap<String, Option<SystemTime>> = BTreeMap::new();
        let mut files = Vec::new();
        for item in &self.items {
            let Some(rest) = item.path.strip_prefix(&prefix) else { continue };
            if rest.is_empty() {
                continue;
            }
            match rest.split_once('/') {
                Some((dir, _)) => {
                    dirs.entry(dir.to_string()).or_insert(None);
                }
                None if item.is_dir => {
                    dirs.insert(rest.to_string(), item.modified);
                }
                None => files.push(FileEntry {
                    name: rest.to_string(),
                    is_dir: false,
                    is_parent: false,
                    size: item.size,
                    modified: item.modified,
                    created: None,
                    attrs: ATTR_ARCHIVE,
                    selected: Default::default(),
                    dir_size: None,
                    shell: None,
                    wsl_link: None,
                    full_path: None,
                    display: None,
                    mode: None,
                }),
            }
        }
        let mut out: Vec<FileEntry> = dirs
            .into_iter()
            .map(|(name, modified)| FileEntry {
                name,
                is_dir: true,
                is_parent: false,
                size: 0,
                modified,
                created: None,
                attrs: ATTR_DIRECTORY,
                selected: Default::default(),
                dir_size: None,
                shell: None,
                wsl_link: None,
                full_path: None,
                display: None,
                mode: None,
            })
            .collect();
        out.extend(files);
        out
    }

    /// All file items at or below the given inner paths ("" = everything).
    pub fn files_under<'a>(&'a self, paths: &[String]) -> Vec<&'a ArchiveItem> {
        self.items.iter().filter(|it| !it.is_dir && paths.iter().any(|p| within(&it.path, p))).collect()
    }
}

/// True when `path` is `sel` or lies below it (`sel` "" selects everything).
pub fn within(path: &str, sel: &str) -> bool {
    sel.is_empty() || path == sel || (path.len() > sel.len() && path.starts_with(sel) && path.as_bytes()[sel.len()] == b'/')
}

/// Streams the files of an archive for which `wanted` is true, in storage
/// order (solid 7z/RAR archives can only be read front to back). `f` gets the
/// item and its data; returning `Ok(false)` stops early.
pub fn for_each_entry(
    index: &ArchiveIndex,
    wanted: &dyn Fn(&str) -> bool,
    f: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    if let Some((plugin, ini)) = &index.packer {
        return crate::plugins::packer::read(plugin, ini, &index.path, &index.items, wanted, f, cancel);
    }
    if index.native {
        return shell::read(&index.path, &index.items, wanted, f, cancel);
    }
    if let Some(program) = &index.cli {
        return sevenzip_cli::read(program, &std::path::absolute(&index.path)?, index.format, &index.items, wanted, f, cancel);
    }
    let by_path: HashMap<&str, &ArchiveItem> = index.items.iter().filter(|i| !i.is_dir).map(|i| (i.path.as_str(), i)).collect();
    let stopped = || io::Error::new(io::ErrorKind::Interrupted, "cancelled");
    match index.format {
        Format::Windows(_) | Format::Wcx | Format::Legacy(_) => return Err(io::ErrorKind::Unsupported.into()),
        Format::Zip => {
            let mut zip = open_archive(&index.path)?;
            for item in index.items.iter().filter(|i| !i.is_dir && wanted(&i.path)) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(stopped());
                }
                let encrypted = zip.by_index_raw(item.index).map_err(other)?.encrypted();
                let mut entry = if encrypted {
                    let password = index.password.as_ref().ok_or_else(|| io::Error::other("Choose Files > Unlock archive to enter the ZIP password."))?;
                    zip.by_index_decrypt(item.index, password.0.as_bytes()).map_err(other)?
                } else {
                    zip.by_index(item.index).map_err(other)?
                };
                if !f(item, &mut entry)? {
                    break;
                }
            }
        }
        Format::SevenZ => {
            let password = index.password.as_ref().map_or_else(sevenz_rust2::Password::empty, |password| password.0.as_str().into());
            let mut reader = sevenz_rust2::ArchiveReader::open(&index.path, password).map_err(other)?;
            let mut failure: Option<io::Error> = None;
            let result = reader.for_each_entries(|entry, data| {
                if cancel.load(Ordering::Relaxed) {
                    failure = Some(stopped());
                    return Ok(false);
                }
                let item = normalize_inner(entry.name()).and_then(|p| by_path.get(p.as_str()).copied());
                match item {
                    Some(item) if !entry.is_directory() && wanted(&item.path) => match f(item, data) {
                        Ok(go_on) => Ok(go_on),
                        Err(e) => {
                            failure = Some(e);
                            Ok(false)
                        }
                    },
                    // Skipped entries of a solid block must still be read through.
                    _ => io::copy(data, &mut io::sink()).map(|_| true).map_err(Into::into),
                }
            });
            if let Some(e) = failure {
                return Err(e);
            }
            result.map_err(other)?;
        }
        Format::Stream(c) => {
            if cancel.load(Ordering::Relaxed) { return Err(stopped()); }
            let item = &index.items[0];
            if wanted(&item.path) { f(item, &mut decompressed(&index.path, c)?)?; }
        }
        Format::Tar(c) => {
            let mut tar = tar_reader(&index.path, c)?;
            for entry in tar.entries()? {
                if cancel.load(Ordering::Relaxed) {
                    return Err(stopped());
                }
                let mut entry = entry?;
                if entry.header().entry_type().is_dir() {
                    continue;
                }
                let path = normalize_inner(&entry.path()?.to_string_lossy());
                if let Some(item) = path.and_then(|p| by_path.get(p.as_str()).copied()) {
                    if wanted(&item.path) && !f(item, &mut entry)? {
                        break;
                    }
                }
            }
        }
        Format::Rar => {
            // unrar extracts to files: go through a temporary file per entry.
            let tmp_dir = tempfile::Builder::new().prefix("mc-rar-").tempdir()?;
            let tmp = tmp_dir.path().join("entry.bin");
            let mut archive = rar_archive(&index.path, index.password.as_ref()).open_for_processing().map_err(other)?;
            let result = (|| -> io::Result<()> {
                while let Some(header) = archive.read_header().map_err(other)? {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(stopped());
                    }
                    let entry = header.entry();
                    let item = normalize_inner(&entry.filename.to_string_lossy()).and_then(|p| by_path.get(p.as_str()).copied());
                    match item {
                        Some(item) if entry.is_file() && wanted(&item.path) => {
                            archive = header.extract_to(&tmp).map_err(other)?;
                            let mut file = File::open(&tmp)?;
                            let go_on = f(item, &mut file)?;
                            drop(file);
                            let _ = std::fs::remove_file(&tmp);
                            if !go_on {
                                break;
                            }
                        }
                        _ => archive = header.skip().map_err(other)?,
                    }
                }
                Ok(())
            })();
            result?;
        }
    }
    Ok(())
}

pub(crate) fn stage_renamed_members(
    index: &ArchiveIndex,
    renames: &HashMap<String, String>,
    staging: &Path,
    cancel: &AtomicBool,
) -> io::Result<Vec<AddItem>> {
    let mut entries = Vec::with_capacity(renames.len());
    let mut buffer = vec![0; 64 * 1024];
    for_each_entry(index, &|name| renames.contains_key(name), &mut |item, reader| {
        let name = &renames[&item.path];
        let source = safe_join(staging, name)
            .filter(|_| name.split('/').all(crate::vfs::valid_file_name))
            .ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(source.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let mut file = File::create_new(&source)?;
        crate::ops::extraction::write_entry(reader, &mut file, &mut buffer, item.size,
            |_, _| !cancel.load(Ordering::Relaxed))?;
        if let Some(time) = item.modified { file.set_modified(time)?; }
        entries.push(AddItem { source, name: name.clone() });
        Ok(true)
    }, cancel)?;
    if entries.len() != renames.len() {
        return Err(io::Error::other("The previous archive members could not all be saved under new names."));
    }
    Ok(entries)
}

/// Extracts one file of an archive to `target`.
pub fn extract_one(index: &ArchiveIndex, inner: &str, target: &Path) -> io::Result<()> {
    let mut completed = None;
    for_each_entry(
        index,
        &|p| p == inner,
        &mut |item, data| {
            let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let (mut out, temp) = temp_output(parent)?;
            crate::ops::extraction::write_entry(data, &mut out, &mut [0; 65536], item.size, |_, _| true)?;
            out.sync_all()?;
            completed = Some(temp);
            Ok(false)
        },
        &AtomicBool::new(false),
    )?;
    let temp = completed.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{inner} not found in archive")))?;
    crate::safe_output::replace(&temp, target)
}

/// Reads every file of the archive, verifying checksums. Returns the file count.
pub fn test_archive(path: &Path) -> io::Result<usize> {
    let format = format_of(&path.to_string_lossy()).unwrap_or(Format::Zip);
    let index = if matches!(format, Format::Windows(_)) { ArchiveIndex::open(path)? }
        else { ArchiveIndex::open_builtin(path, format, archive_password(path))? };
    verify(&index, &AtomicBool::new(false))
}

pub(crate) fn verify(index: &ArchiveIndex, cancel: &AtomicBool) -> io::Result<usize> {
    if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
    validate_tree(index.items.iter().map(|item| (item.path.as_str(), item.is_dir)))?;
    let mut n = 0;
    let mut buffer = vec![0; 128 * 1024];
    for_each_entry(
        index,
        &|_| true,
        &mut |item, data| {
            crate::ops::extraction::write_entry(data, &mut io::sink(), &mut buffer, item.size, |_, _| !cancel.load(Ordering::Relaxed))?;
            n += 1;
            Ok(true)
        },
        cancel,
    )?;
    if n != index.items.iter().filter(|item| !item.is_dir).count() {
        return Err(io::Error::other("Some archive members could not be verified."));
    }
    Ok(n)
}

pub(crate) fn verify_staged(path: &Path, format: Format, settings: &PackSettings, cancel: &AtomicBool) -> io::Result<()> {
    let password = (settings.encryption != Encryption::None).then(|| settings.password.clone());
    let index = ArchiveIndex::open_builtin(path, format, password)?;
    verify(&index, cancel)?;
    if settings.newest_date && let Some(time) = index.items.iter().filter(|i| !i.is_dir).filter_map(|i| i.modified).max() {
        File::options().write(true).open(path)?.set_modified(time)?;
    }
    Ok(())
}

pub fn zip_time_to_system(dt: zip::DateTime) -> Option<SystemTime> {
    use chrono::{Local, NaiveDate, TimeZone};
    let date = NaiveDate::from_ymd_opt(dt.year() as i32, dt.month() as u32, dt.day() as u32)?;
    let naive = date.and_hms_opt(dt.hour() as u32, dt.minute() as u32, dt.second() as u32)?;
    Local.from_local_datetime(&naive).earliest().map(SystemTime::from)
}

pub fn system_to_zip_time(t: SystemTime) -> zip::DateTime {
    use chrono::{Datelike, Timelike};
    let dt: chrono::DateTime<chrono::Local> = t.into();
    zip::DateTime::from_date_and_time(
        dt.year().clamp(1980, 2107) as u16,
        dt.month() as u8,
        dt.day() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
        dt.second() as u8,
    )
    .unwrap_or_default()
}

/// Builds the destination path for an archive member relative to `base`,
/// refusing anything that would escape `dest` (zip-slip).
pub fn safe_join(dest: &Path, rel: &str) -> Option<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let rel = normalize_inner(rel)?;
    let mut out = dest.to_path_buf();
    for part in rel.split('/') {
        if !crate::vfs::valid_file_name(part) {
            return None;
        }
        out.push(part);
        // A junction or symlink below the chosen folder can redirect a privileged write.
        match std::fs::symlink_metadata(&out) {
            Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => return None,
            Err(e) if e.kind() != io::ErrorKind::NotFound => return None,
            _ => {}
        }
    }
    Some(out)
}

/// A file or directory to add to an archive.
#[derive(Clone, Debug)]
pub struct AddItem {
    pub source: PathBuf,
    /// Name inside the archive (normalized, `/` separated).
    pub name: String,
}

/// Recursively expands sources into archive items under `prefix`.
pub fn expand_sources(sources: &[PathBuf], prefix: &str) -> io::Result<Vec<AddItem>> {
    let mut out = Vec::new();
    for src in sources {
        let name = src.file_name().ok_or_else(|| io::Error::other(format!("Cannot pack {}", src.display())))?;
        let base = if prefix.is_empty() {
            name.to_string_lossy().into_owned()
        } else {
            format!("{prefix}/{}", name.to_string_lossy())
        };
        walk_add(src, &base, &mut out)?;
    }
    Ok(out)
}

fn walk_add(path: &Path, name: &str, out: &mut Vec<AddItem>) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if crate::safe_output::is_reparse(&metadata) {
        return Err(io::Error::other(format!("Cannot pack a link or reparse point: {}", path.display())));
    }
    out.push(AddItem { source: path.to_path_buf(), name: name.to_string() });
    if metadata.is_dir() {
        // A partial listing cannot be treated as a successful move into an archive.
        let mut children = std::fs::read_dir(path)
            .and_then(|rd| rd.collect::<io::Result<Vec<_>>>())
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        children.sort_by_key(|e| e.file_name());
        for c in children {
            walk_add(&c.path(), &format!("{name}/{}", c.file_name().to_string_lossy()), out)?;
        }
    }
    Ok(())
}

/// Progress callback: (current name, bytes just processed). Returns false to abort.
pub type ProgressFn<'a> = dyn FnMut(&str, u64) -> bool + 'a;

/// Reads a source file in chunks, reporting progress and honouring cancel.
struct ProgressReader<'a, 'b, R> {
    inner: R,
    name: &'a str,
    progress: &'a mut ProgressFn<'b>,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for ProgressReader<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if (n > 0 && !(self.progress)(self.name, n as u64)) || self.cancel.load(Ordering::Relaxed) {
            // io::copy retries Interrupted, including when a cancellation is permanent.
            return Err(io::Error::other("cancelled"));
        }
        Ok(n)
    }
}

struct SolidInput<'a, 'b, 'c> {
    item: &'a AddItem,
    file: Option<File>,
    finished: bool,
    callback: &'a std::cell::RefCell<&'b mut ProgressFn<'c>>,
    cancel: &'a AtomicBool,
}

impl Read for SolidInput<'_, '_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() { return Ok(0); }
        if self.file.is_none() { self.file = Some(File::open(&self.item.source)?); }
        let n = ProgressReader {
            inner: self.file.as_mut().unwrap(), name: &self.item.name, progress: *self.callback.borrow_mut(), cancel: self.cancel,
        }.read(buf)?;
        if n == 0 {
            self.file = None;
            self.finished = true;
        }
        Ok(n)
    }
}

/// Use a unique file with normal attributes, including when the Shell will copy it.
pub fn temp_output(dir: &Path) -> io::Result<(File, tempfile::TempPath)> {
    let tmp = tempfile::Builder::new().prefix("mc-").suffix(".tmp").make_in(dir, |path| File::create_new(path))?;
    Ok(tmp.into_parts())
}

/// Rewrites a ZIP `archive` keeping every entry for which `keep` returns true
/// and appending `add`. Creates the archive when it does not exist. Existing
/// entries are copied raw (no recompression), so this is fast.
#[cfg(test)]
pub fn rebuild(
    archive: &Path,
    keep: &dyn Fn(&str) -> bool,
    add: &[AddItem],
    progress: &mut ProgressFn,
    cancel: &AtomicBool,
) -> io::Result<()> {
    rebuild_checked(archive, keep, add, progress, cancel, || Ok(()))
}

pub(crate) fn rebuild_checked(
    archive: &Path,
    keep: &dyn Fn(&str) -> bool,
    add: &[AddItem],
    progress: &mut ProgressFn,
    cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let (out, tmp) = temp_output(archive.parent().unwrap_or(Path::new(".")))?;
    let result = write_zip(out, archive, keep, add, &HashMap::new(), progress, cancel, &PackSettings::default());
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    result?;
    verify_staged(&tmp, Format::Zip, &PackSettings::default(), cancel)?;
    check_destination()?;
    std::fs::rename(tmp, archive)
}

pub(crate) fn append_tar_directories(archive: &Path, compression: Compression, directories: &[AddItem], cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let (out, temp) = temp_output(archive.parent().unwrap_or(Path::new(".")))?;
    write_tar(out, compression, 6, |writer| {
        let mut input = tar_reader(archive, compression)?;
        for entry in input.entries()?.raw(true) {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let entry = entry?;
            let header = entry.header().clone();
            if header.entry_type().is_gnu_sparse() {
                return Err(io::Error::other("This TAR archive contains GNU sparse entries and cannot be changed safely."));
            }
            let expected = header.entry_size()?;
            let mut copied = 0;
            let mut progress = |_: &str, bytes: u64| {
                copied += bytes;
                !cancel.load(Ordering::Relaxed)
            };
            let result = writer.append(&header, ProgressReader { inner: entry, name: "", progress: &mut progress, cancel });
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            result?;
            if copied != expected {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete TAR entry"));
            }
        }
        for directory in directories {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            writer.append_dir(&directory.name, &directory.source)?;
        }
        Ok(())
    })?;
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    verify_staged(&temp, Format::Tar(compression), &PackSettings::default(), cancel)?;
    check_destination()?;
    crate::safe_output::replace(&temp, archive)
}

fn write_tar(out: File, compression: Compression, level: u8,
    add: impl FnOnce(&mut tar::Builder<&mut dyn Write>) -> io::Result<()>) -> io::Result<()> {
    let write = |sink: &mut dyn Write| {
        let mut archive = tar::Builder::new(sink);
        add(&mut archive)?;
        archive.finish()
    };
    let out = io::BufWriter::new(out);
    let mut out = match compression {
        Compression::None => {
            let mut out = out;
            write(&mut out)?;
            out
        }
        Compression::Gzip => {
            let mut sink = flate2::write::GzEncoder::new(out, flate2::Compression::new(u32::from(level.min(9))));
            write(&mut sink)?;
            sink.finish()?
        }
        Compression::Xz => {
            let mut sink = lzma_rust2::XzWriter::new(out, lzma_rust2::XzOptions::with_preset(u32::from(level.min(9)))).map_err(other)?;
            write(&mut sink)?;
            sink.finish()?
        }
        Compression::Bzip2 => {
            let mut sink = bzip2::write::BzEncoder::new(out, bzip2::Compression::new(u32::from(level.clamp(1, 9))));
            write(&mut sink)?;
            sink.finish()?
        }
        Compression::Zstd => {
            use ruzstd::encoding::{CompressionLevel, compress};
            use std::io::Seek;
            // ruzstd unwraps I/O failures. Record the first error and discard the temporary output.
            struct Source(File, Option<io::Error>);
            impl Read for Source {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    if self.1.is_some() { return Ok(0); }
                    Ok(self.0.read(buf).unwrap_or_else(|e| { self.1 = Some(e); 0 }))
                }
            }
            struct Sink(io::BufWriter<File>, Option<io::Error>);
            impl Write for Sink {
                fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                    if self.1.is_none() { self.1 = self.0.write_all(data).err(); }
                    Ok(data.len())
                }
                fn flush(&mut self) -> io::Result<()> { Ok(()) }
            }
            let mut raw = tempfile::tempfile()?;
            write(&mut raw)?;
            raw.rewind()?;
            let mut source = Source(raw, None);
            let mut sink = Sink(out, None);
            compress(&mut source, &mut sink, if level == 0 { CompressionLevel::Uncompressed } else { CompressionLevel::Fastest });
            if let Some(error) = source.1.or(sink.1) { return Err(error); }
            sink.0
        }
    };
    out.flush()?;
    out.get_ref().sync_all()
}

// A file must not shadow a directory, including implicit parent directories.
pub(crate) fn validate_tree<'a>(members: impl Iterator<Item = (&'a str, bool)>) -> io::Result<()> {
    let mut names = HashMap::new();
    for (name, dir) in members {
        if names.insert(name.to_lowercase(), dir).is_some() {
            return Err(io::Error::other(format!("Ambiguous archive entry: {name}")));
        }
    }
    for path in names.keys() {
        for (i, _) in path.match_indices('/') {
            if names.get(&path[..i]) == Some(&false) {
                return Err(io::Error::other(format!("File blocks an archive directory: {path}")));
            }
        }
    }
    Ok(())
}

fn write_zip(
    out: File,
    archive: &Path,
    keep: &dyn Fn(&str) -> bool,
    add: &[AddItem],
    renames: &HashMap<String, String>,
    progress: &mut ProgressFn,
    cancel: &AtomicBool,
    settings: &PackSettings,
) -> io::Result<()> {
    let mut writer = zip::ZipWriter::new(io::BufWriter::new(out));
    let replaced: HashMap<_,_> = add.iter().map(|a| (a.name.as_str(), a.source.is_dir())).collect();
    let mut originals = HashSet::new();
    if archive.try_exists()? {
        let mut zip = open_archive(archive)?;
        for i in 0..zip.len() {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let f = zip.by_index_raw(i).map_err(other)?;
            if f.encrypted() {
                return Err(io::Error::other("This protected ZIP cannot be modified in place. Choose a new archive."));
            }
            let name = f.name().map_err(other)?.into_owned();
            if f.is_dir() && matches!(name.as_str(), "./" | ".\\") { continue; }
            let norm = normalize_inner(&name).ok_or_else(|| io::Error::other("Invalid ZIP path."))?;
            if !originals.insert(norm.to_lowercase()) || replaced.get(norm.as_str()).is_some_and(|dir| *dir != f.is_dir()) {
                return Err(io::Error::other(format!("Ambiguous ZIP entry: {norm}")));
            }
            if let Some(new_name) = renames.get(&norm) {
                writer.raw_copy_file_rename(f, new_name).map_err(other)?;
                continue;
            }
            if !keep(&norm) || replaced.contains_key(norm.as_str()) {
                continue;
            }
            writer.raw_copy_file(f).map_err(other)?;
        }
    }
    for item in add {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let meta = std::fs::metadata(&item.source)?;
        let mtime = meta.modified().map(system_to_zip_time).unwrap_or_default();
        let mut opts = SimpleFileOptions::default()
            .compression_method(if settings.level == 0 { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated })
            .compression_level((settings.level != 0).then_some(i64::from(settings.level.min(9))))
            .last_modified_time(mtime)
            .large_file(meta.len() > u32::MAX as u64);
        if meta.is_dir() {
            writer.add_directory(format!("{}/", item.name), opts).map_err(other)?;
            continue;
        }
        if let Some(mode) = settings.encryption.zip() {
            opts = opts.with_aes_encryption(mode, &settings.password.0);
        }
        writer.start_file(item.name.as_str(), opts).map_err(other)?;
        let mut reader = ProgressReader { inner: File::open(&item.source)?, name: &item.name, progress, cancel };
        io::copy(&mut reader, &mut writer)?;
    }
    let mut output = writer.finish().map_err(other)?;
    output.flush()?;
    output.get_ref().sync_all()
}

/// Write into a staging file while reading existing ZIP entries from the real destination.
#[cfg(test)]
pub fn write_pack(out: File, archive: &Path, add: &[AddItem], progress: &mut ProgressFn, cancel: &AtomicBool) -> io::Result<()> {
    write_pack_with(out, archive, add, progress, cancel, &PackSettings::default())
}

pub(crate) fn write_pack_with(out: File, archive: &Path, add: &[AddItem], progress: &mut ProgressFn,
    cancel: &AtomicBool, settings: &PackSettings) -> io::Result<()> {
    write_pack_with_renames(out, archive, add, &HashMap::new(), progress, cancel, settings)
}

pub(crate) fn write_pack_with_renames(out: File, archive: &Path, add: &[AddItem], renames: &HashMap<String, String>,
    progress: &mut ProgressFn, cancel: &AtomicBool, settings: &PackSettings,
) -> io::Result<()> {
    let format = format_of(&archive.to_string_lossy()).unwrap_or(Format::Zip);
    if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
    let mut names = HashSet::new();
    for item in add {
        if normalize_inner(&item.name).as_deref() != Some(&item.name) || !names.insert(item.name.to_lowercase()) {
            return Err(io::Error::other(format!("Invalid or duplicate archive name: {}", item.name)));
        }
    }
    if settings.encryption != Encryption::None && (settings.password.0.is_empty()
        || !matches!(format, Format::Zip | Format::SevenZ) || format == Format::SevenZ && settings.encryption != Encryption::Aes256)
    {
        return Err(io::Error::other("Select encryption supported by the archive format and enter a password."));
    }
    match format {
        Format::Zip => write_zip(out, archive, &|_| true, add, renames, progress, cancel, settings),
        Format::Windows(_) | Format::Legacy(_) | Format::Stream(_) | Format::Wcx => Err(io::Error::other("This archive format is read-only.")),
        Format::Rar => Err(io::Error::other("RAR archives can only be read, not created.")),
        Format::SevenZ => {
            use sevenz_rust2::{EncoderConfiguration, EncoderMethod, encoder_options::{AesEncoderOptions, EncoderOptions, Lzma2Options}};
            let mut writer = sevenz_rust2::ArchiveWriter::new(out).map_err(other)?;
            let level = u32::from(settings.level.min(9));
            let method = if level == 0 {
                EncoderConfiguration::new(EncoderMethod::COPY)
            } else if settings.method == Method::Bzip2 {
                EncoderConfiguration::new(EncoderMethod::BZIP2)
                    .with_options(EncoderOptions::Bzip2(sevenz_rust2::encoder_options::Bzip2Options::from_level(level)))
            } else if settings.method == Method::Ppmd {
                EncoderConfiguration::new(EncoderMethod::PPMD)
                    .with_options(EncoderOptions::Ppmd(sevenz_rust2::encoder_options::PpmdOptions::from_level(level)))
            } else if settings.method == Method::Lzma {
                let mut options = sevenz_rust2::encoder_options::LzmaOptions::from_level(level);
                if let Some(size) = settings.dictionary_mib {
                    options.set_dictionary_size(u32::from(size.clamp(1, 64)) * 1024 * 1024);
                }
                if let Some(n) = settings.word_size { options.set_nice_len(n.clamp(5, 273)); }
                EncoderConfiguration::new(EncoderMethod::LZMA).with_options(EncoderOptions::Lzma(options))
            } else {
                let mut options = Lzma2Options::from_level_mt(u32::from(settings.level.min(9)), u32::from(settings.threads.clamp(1, 8)), 16 * 1024 * 1024);
                if let Some(size) = settings.dictionary_mib {
                    options.set_dictionary_size(u32::from(size.clamp(1, 64)) * 1024 * 1024);
                }
                if let Some(n) = settings.word_size { options.set_nice_len(n.clamp(5, 273)); }
                EncoderConfiguration::new(EncoderMethod::LZMA2).with_options(EncoderOptions::Lzma2(options))
            };
            let mut methods = Vec::new();
            if settings.encryption == Encryption::Aes256 {
                writer.set_encrypt_header(settings.encrypt_headers);
                methods.push(EncoderConfiguration::new(EncoderMethod::AES256_SHA256)
                    .with_options(AesEncoderOptions::new(settings.password.0.as_str().into()).into()));
            }
            methods.push(method);
            writer.set_content_methods(methods);
            let solid_limit = settings.solid_mib.filter(|_| level > 0).map_or(0, |mib| u64::from(mib) << 20);
            let mut pending = add;
            while let Some((item, rest)) = pending.split_first() {
                if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
                let mut count = 0;
                let mut remaining = solid_limit;
                if remaining > 0 {
                    for member in pending {
                        let meta = member.source.metadata()?;
                        if !meta.is_file() || meta.len() == 0 || meta.len() > remaining { break; }
                        remaining -= meta.len();
                        count += 1;
                    }
                }
                if count > 1 {
                    // Open each source only when the sequential encoder reaches it.
                    let block = &pending[..count];
                    let entries = block.iter().map(|m| sevenz_rust2::ArchiveEntry::from_path(&m.source, m.name.clone())).collect();
                    let callback = std::cell::RefCell::new(&mut *progress);
                    let readers = block.iter().map(|item| sevenz_rust2::SourceReader::from(
                        SolidInput { item, file: None, finished: false, callback: &callback, cancel }
                    )).collect();
                    writer.push_archive_entries(entries, readers).map_err(other)?;
                    pending = &pending[count..];
                    continue;
                }
                pending = rest;
                let mut entry = sevenz_rust2::ArchiveEntry::from_path(&item.source, item.name.clone());
                if item.source.is_dir() {
                    entry.is_directory = true;
                    writer.push_archive_entry::<File>(entry, None).map_err(other)?;
                } else {
                    let reader = ProgressReader { inner: File::open(&item.source)?, name: &item.name, progress, cancel };
                    writer.push_archive_entry(entry, Some(reader)).map_err(other)?;
                }
            }
            let file = writer.finish().map_err(other)?;
            file.sync_all()
        }
        Format::Tar(c) => write_tar(out, c, settings.level, |builder| {
                for item in add {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    if item.source.is_dir() {
                        builder.append_dir(&item.name, &item.source)?;
                    } else {
                        let file = File::open(&item.source)?;
                        let mut header = tar::Header::new_gnu();
                        header.set_metadata(&file.metadata()?);
                        let reader = ProgressReader { inner: file, name: &item.name, progress, cancel };
                        builder.append_data(&mut header, &item.name, reader)?;
                    }
                }
                Ok(())
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_rejects_bad_gzip_crc_after_tar_end_markers() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input");
        let path = dir.path().join("test.tar.gz");
        std::fs::write(&source, b"data").unwrap();
        write_pack(File::create(&path).unwrap(), &path, &[AddItem { source, name: "input".into() }],
            &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        assert_eq!(test_archive(&path).unwrap(), 1);
        let mut bytes = std::fs::read(&path).unwrap();
        let crc = bytes.len() - 8;
        bytes[crc] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(test_archive(&path).is_err());
    }

    #[test]
    fn archive_zip_root_marker_keeps_member_index_on_read_and_rebuild() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.add_directory("./", SimpleFileOptions::default()).unwrap();
        zip.start_file("./member", SimpleFileOptions::default()).unwrap();
        zip.write_all(b"kept").unwrap();
        drop(zip.finish().unwrap());
        for i in 0..2 {
            let index = ArchiveIndex::open(&path).unwrap();
            assert_eq!(index.items.len(), 1);
            let out = dir.path().join(i.to_string());
            extract_one(&index, "member", &out).unwrap();
            assert_eq!(std::fs::read(out).unwrap(), b"kept");
            rebuild(&path, &|_| true, &[], &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        }
    }

    #[test]
    fn compressed_tar_folder_creation_preserves_the_original_long_named_entry() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.txt");
        let folder = dir.path().join("new folder");
        std::fs::write(&source, b"preserve me").unwrap();
        std::fs::create_dir(&folder).unwrap();
        let name = format!("{}/Данные.txt", "a".repeat(155));
        let cancel = AtomicBool::new(false);
        for (extension, compression) in [("gz", Compression::Gzip), ("xz", Compression::Xz), ("bz2", Compression::Bzip2), ("zst", Compression::Zstd)] {
            let path = dir.path().join(format!("archive.tar.{extension}"));
            write_pack(File::create(&path).unwrap(), &path, &[AddItem { source: source.clone(), name: name.clone() }],
                &mut |_, _| true, &cancel).unwrap();
            let stamp = crate::archive_edit::Stamp::read(&path).unwrap();
            append_tar_directories(&path, compression, &[AddItem { source: folder.clone(), name: "new folder".into() }],
                &cancel, || {
                    assert_eq!(crate::archive_edit::Stamp::read(&path)?, stamp);
                    Ok(())
                }).unwrap();
            let index = ArchiveIndex::open(&path).unwrap();
            assert!(index.items.iter().any(|entry| entry.path == "new folder" && entry.is_dir));
            let mut original = Vec::new();
            for_each_entry(&index, &|entry| entry == name, &mut |_, reader| {
                reader.read_to_end(&mut original)?;
                Ok(true)
            }, &cancel).unwrap();
            assert_eq!(original, b"preserve me");
        }
    }

    #[test]
    fn archive_unlock_does_not_cache_a_password_for_plain_7z() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input");
        let path = dir.path().join("plain.7z");
        std::fs::write(&source, b"plain").unwrap();
        let cancel = AtomicBool::new(false);
        write_pack(File::create(&path).unwrap(), &path, &[AddItem { source, name: "input".into() }],
            &mut |_, _| true, &cancel).unwrap();
        assert!(unlock(&path, crate::remote::Secret("unused".into()), &cancel).is_err());
        assert!(archive_password(&path).is_none());
        assert_eq!(test_archive(&path).unwrap(), 1);
    }

    #[test]
    fn encrypted_zip_and_7z_reject_an_incorrect_password_and_open_after_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Данные.txt");
        let payload = b"encrypted archive test content";
        std::fs::write(&source, payload).unwrap();
        let items = [AddItem { source, name: "Данные.txt".into() }];
        let cancel = AtomicBool::new(false);
        for (name, encryption, encrypt_headers) in [
            ("128.zip", Encryption::Aes128, false),
            ("192.zip", Encryption::Aes192, false),
            ("256.zip", Encryption::Aes256, false),
            ("private.7z", Encryption::Aes256, true),
            ("public-names.7z", Encryption::Aes256, false),
        ] {
            let path = dir.path().join(name);
            let password = crate::remote::Secret("Пароль test 123".into());
            let settings = PackSettings { encryption, password: password.clone(), encrypt_headers, ..Default::default() };
            let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            write_pack_with(temporary.reopen().unwrap(), &path, &items, &mut |_, _| true, &cancel, &settings).unwrap();
            temporary.persist(&path).unwrap();
            let read = || -> io::Result<Vec<u8>> {
                let mut result = Vec::new();
                for_each_entry(&ArchiveIndex::open(&path)?, &|_| true, &mut |item, reader| {
                    assert_eq!(item.path, "Данные.txt");
                    reader.read_to_end(&mut result)?;
                    Ok(true)
                }, &cancel)?;
                Ok(result)
            };
            assert!(read().is_err(), "{name}");
            assert!(unlock(&path, crate::remote::Secret("wrong".into()), &cancel).is_err(), "{name}");
            assert!(read().is_err(), "{name}");
            unlock(&path, password, &cancel).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(read().unwrap(), payload, "{name}");
            assert!(unlock(&path, crate::remote::Secret("wrong".into()), &cancel).is_err(), "{name}");
            assert_eq!(read().unwrap(), payload, "{name}");
            if name.ends_with(".zip") {
                let original = std::fs::read(&path).unwrap();
                assert!(rebuild(&path, &|_| false, &[], &mut |_, _| true, &cancel).is_err());
                assert_eq!(std::fs::read(&path).unwrap(), original);
            }
        }
    }

    #[test]
    #[ignore = "requires 7-Zip installed in Program Files"]
    fn encrypted_archives_are_interoperable_with_7_zip_in_both_directions() {
        let exe = PathBuf::from(std::env::var_os("ProgramFiles").expect("Program Files"))
            .join("7-Zip").join("7z.exe");
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Данные.txt");
        let payload = b"interoperability fixture";
        std::fs::write(&source, payload).unwrap();
        let items = [AddItem { source: source.clone(), name: "Данные.txt".into() }];
        let cancel = AtomicBool::new(false);
        let password = crate::remote::Secret("archive-interop-test".into());
        for ext in ["zip", "7z"] {
            let run = |operation: &str, path: &Path, args: &[&str]| {
                let result = std::process::Command::new(&exe)
                    .current_dir(dir.path()).arg(operation).arg(path)
                    .arg(format!("-p{}", password.0)).args(args).output().unwrap();
                assert!(result.status.success(), "7-Zip {operation} {ext}: {}", String::from_utf8_lossy(&result.stderr));
            };
            let path = dir.path().join(format!("created-by-mc.{ext}"));
            let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            let settings = PackSettings { encryption: Encryption::Aes256, password: password.clone(),
                encrypt_headers: ext == "7z", ..Default::default() };
            write_pack_with(temp.reopen().unwrap(), &path, &items, &mut |_, _| true, &cancel, &settings).unwrap();
            temp.persist(&path).unwrap();
            run("t", &path, &[]);
            let path = dir.path().join(format!("created-by-7z.{ext}"));
            let method = if ext == "zip" { "-mem=AES256" } else { "-mhe=on" };
            run("a", &path, &[method, "Данные.txt"]);
            unlock(&path, password.clone(), &cancel).unwrap();
            let index = ArchiveIndex::open(&path).unwrap();
            let mut found = Vec::new();
            for_each_entry(&index, &|_| true, &mut |item, reader| {
                assert_eq!(item.path, "Данные.txt");
                reader.read_to_end(&mut found)?;
                Ok(true)
            }, &cancel).unwrap();
            assert_eq!(found, payload);
        }
    }

    #[test]
    #[ignore = "requires installed Total Commander x64 and 7-Zip CLI"]
    fn archive_exchange_with_total_commander_7z_codec() {
        let programs = PathBuf::from(std::env::var_os("ProgramFiles").unwrap());
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("7z.exe");
        // Host the installed TC codec through its compatible 7-Zip CLI interface.
        std::fs::copy(programs.join("7-Zip/7z.exe"), &exe).unwrap();
        std::fs::copy(programs.join("totalcmd/TC7Z64.DLL"), root.path().join("7z.dll")).unwrap();
        let run = |args: &[&str]| {
            let result = std::process::Command::new(&exe).current_dir(root.path()).args(args).output().unwrap();
            assert!(result.status.success(), "{args:?} {} {}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            result.stdout
        };
        let items = ["первый файл.txt", "second.txt"].map(|name| {
            let source = root.path().join(name);
            std::fs::write(&source, name.repeat(512)).unwrap();
            AddItem { source, name: name.into() }
        });
        let cancel = AtomicBool::new(false);
        for method in [Method::Lzma2, Method::Lzma, Method::Ppmd, Method::Bzip2] {
            let name = format!("{method:?}.7z");
            let path = root.path().join(&name);
            let settings = PackSettings { method, level: 2, solid_mib: Some(1), encryption: Encryption::Aes256,
                password: crate::remote::Secret("interop".into()), encrypt_headers: true, ..Default::default() };
            write_pack_with(File::create(&path).unwrap(), &path, &items, &mut |_, _| true, &cancel, &settings).unwrap();
            run(&["t", "-pinterop", &name]);
            assert_eq!(run(&["x", "-so", "-pinterop", &name, &items[1].name]), items[1].name.repeat(512).as_bytes());
        }
        run(&["a", "-pinterop", "-mhe=on", "-ms=on", "tc.7z", &items[0].name, &items[1].name]);
        let path = root.path().join("tc.7z");
        unlock(&path, crate::remote::Secret("interop".into()), &cancel).unwrap();
        let index = ArchiveIndex::open(&path).unwrap();
        assert_eq!(test_archive(&path).unwrap(), 2);
        for item in &items {
            let output = root.path().join("output");
            extract_one(&index, &item.name, &output).unwrap();
            assert_eq!(std::fs::read(output).unwrap(), item.name.repeat(512).as_bytes());
        }
    }

    #[test]
    fn pack_settings_write_stored_zip_and_configurable_7z_without_altering_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("Данные.txt");
        let payload = vec![b'x'; 200_000];
        std::fs::write(&original, &payload).unwrap();
        let items = [AddItem { source: original.clone(), name: "Данные.txt".into() }];
        let cancelled = AtomicBool::new(false);
        for (name, settings) in [
            ("store.zip", PackSettings { level: 0, ..Default::default() }),
            ("bzip.7z", PackSettings { method: Method::Bzip2, ..Default::default() }),
            ("ppmd.7z", PackSettings { method: Method::Ppmd, level: 2, ..Default::default() }),
            ("lzma1.7z", PackSettings { method: Method::Lzma, word_size: Some(32), ..Default::default() }),
            ("lzma.7z", PackSettings { level: 3, dictionary_mib: Some(2), threads: 2, ..Default::default() }),
        ] {
            let path = dir.path().join(name);
            let temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            write_pack_with(temporary.reopen().unwrap(), &path, &items, &mut |_, _| true, &cancelled, &settings).unwrap();
            temporary.persist(&path).unwrap();
            if name.ends_with(".zip") {
                assert_eq!(open_archive(&path).unwrap().by_index(0).unwrap().compression(), zip::CompressionMethod::Stored);
            }
            let index = ArchiveIndex::open(&path).unwrap();
            let mut found = Vec::new();
            for_each_entry(&index, &|_| true, &mut |_, reader| {
                reader.read_to_end(&mut found)?;
                Ok(true)
            }, &cancelled).unwrap();
            assert_eq!(found, payload);
        }
        assert_eq!(std::fs::read(original).unwrap(), payload);
    }

    #[test]
    fn solid_7z_blocks_preserve_names_empty_files_and_selected_contents() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("данные");
        std::fs::create_dir(&data).unwrap();
        for (i, size) in [300_000, 300_000, 300_000, 300_000, 300_000, 0].into_iter().enumerate() {
            std::fs::write(data.join(format!("{i}.txt")), vec![i as u8; size]).unwrap();
        }
        let items = expand_sources(&[data], "").unwrap();
        let cancel = AtomicBool::new(false);
        for encryption in [Encryption::None, Encryption::Aes256] {
            let path = root.path().join(format!("{encryption:?}.7z"));
            let settings = PackSettings { level: 2, solid_mib: Some(1), encryption,
                password: crate::remote::Secret("solid-test".into()), encrypt_headers: true, ..Default::default() };
            write_pack_with(File::create(&path).unwrap(), &path, &items, &mut |_, _| true, &cancel, &settings).unwrap();
            verify_staged(&path, Format::SevenZ, &settings, &cancel).unwrap();
            let index = ArchiveIndex::open_builtin(&path, Format::SevenZ, (encryption != Encryption::None).then_some(settings.password)).unwrap();
            assert_eq!(index.items.len(), 7);
            for (file, size) in [(2, 300_000), (4, 300_000), (5, 0)] {
                let output = root.path().join("out");
                extract_one(&index, &format!("данные/{file}.txt"), &output).unwrap();
                assert_eq!(std::fs::read(output).unwrap(), vec![file; size]);
            }
        }
    }

    #[test]
    fn archive_pack_cancellation_and_duplicate_names_preserve_inputs_in_every_format() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("файл.txt");
        std::fs::write(&input, vec![b'a'; 128 * 1024]).unwrap();
        let item = AddItem { source: input.clone(), name: "folder/file".into() };
        for ext in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"] {
            let path = dir.path().join(format!("saved.{ext}"));
            for duplicate in [false, true] {
                let (out, temp) = temp_output(dir.path()).unwrap();
                let mut entries = vec![AddItem { source: item.source.clone(), name: item.name.clone() }];
                if duplicate { entries.push(AddItem { source: input.clone(), name: "Folder/File".into() }); }
                let mut calls = 0;
                let result = write_pack(out, &path, &entries, &mut |_, _| { calls += 1; false }, &AtomicBool::new(false));
                assert!(result.is_err(), "{ext}");
                assert_eq!(calls > 0, !duplicate, "{ext}");
                drop(temp);
                assert!(!path.exists());
                assert_eq!(std::fs::read(&input).unwrap(), vec![b'a'; 128 * 1024]);
            }
        }
    }

    #[test]
    fn archive_unpack_legacy_zip_name_and_newest_timestamp() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("input");
        std::fs::write(&data, b"payload").unwrap();
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        File::options().write(true).open(&data).unwrap().set_modified(time).unwrap();
        let item = AddItem { source: data, name: "file.txt".into() };
        let cancel = AtomicBool::new(false);
        let path = root.path().join("legacy.zip");
        let (out, temp) = temp_output(root.path()).unwrap();
        let settings = PackSettings { newest_date: true, ..Default::default() };
        write_pack_with(out, &path, &[item], &mut |_, _| true, &cancel, &settings).unwrap();
        verify_staged(&temp, Format::Zip, &settings, &cancel).unwrap();
        assert_eq!(std::fs::metadata(&temp).unwrap().modified().unwrap(), time);
        let mut bytes = std::fs::read(&temp).unwrap();
        let offsets: Vec<_> = bytes.windows(8).enumerate().filter_map(|(i, v)| (v == b"file.txt").then_some(i)).collect();
        assert_eq!(offsets.len(), 2);
        for i in offsets { bytes[i..i+4].copy_from_slice(&[0xf2, 0xe5, 0xf1, 0xf2]); }
        std::fs::write(&path, bytes).unwrap();
        let index = ArchiveIndex::for_unpack(&path, Some(1251), None).unwrap();
        let output = root.path().join("out");
        extract_one(&index, "тест.txt", &output).unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"payload");
    }

    #[test]
    fn zip_rejects_file_directory_collisions_without_replacing_archive() {
        let root = tempfile::tempdir().unwrap();
        let zip = root.path().join("test.zip");
        let src = root.path().join("input");
        std::fs::write(&src, b"preserve").unwrap();
        let cancel = AtomicBool::new(false);
        let write = |source: &Path, name: &str| rebuild(&zip, &|_| true,
            &[AddItem { source: source.into(), name: name.into() }], &mut |_, _| true, &cancel);
        write(&src, "folder/file").unwrap();
        let bytes = std::fs::read(&zip).unwrap();
        for name in ["folder", "folder/file/child", "Folder/File"] {
            assert!(write(&src, name).is_err(), "{name}");
            assert_eq!(std::fs::read(&zip).unwrap(), bytes);
        }
        assert!(write(root.path(), "folder/file").is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), bytes);
    }

    #[test]
    fn staged_archive_validation_rejects_truncation_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        std::fs::write(&input, b"preserve").unwrap();
        for ext in ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"] {
            let path = dir.path().join(format!("out.{ext}"));
            let (out, temp) = temp_output(dir.path()).unwrap();
            let item = AddItem { source: input.clone(), name: "file".into() };
            write_pack(out, &path, &[item], &mut |_, _| true, &AtomicBool::new(false)).unwrap();
            let verify = |cancelled| verify_staged(&temp, format_of(&path.to_string_lossy()).unwrap(),
                &PackSettings::default(), &AtomicBool::new(cancelled));
            verify(false).unwrap();
            assert!(verify(true).is_err(), "{ext}");
            std::fs::OpenOptions::new().write(true).open(&temp).unwrap().set_len(12).unwrap();
            assert!(verify(false).is_err(), "{ext}");
        }
    }

    #[test]
    fn checked_archive_rebuild_never_publishes_over_a_changed_destination() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("archive.zip");
        let initial = zip::ZipWriter::new(File::create(&target).unwrap());
        drop(initial.finish().unwrap());
        let stamp = crate::archive_edit::Stamp::read(&target).unwrap();
        let source = dir.path().join("new directory");
        std::fs::create_dir(&source).unwrap();
        let additions = [AddItem { source, name: "new directory".into() }];
        let result = rebuild_checked(&target, &|_| true, &additions, &mut |_, _| true, &AtomicBool::new(false), || {
            std::fs::write(&target, b"replacement by another process")?;
            if crate::archive_edit::Stamp::read(&target)? != stamp {
                return Err(io::Error::other("The archive changed"));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"replacement by another process");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn normalizes_and_rejects_traversal() {
        assert_eq!(normalize_inner("a\\b/c/").as_deref(), Some("a/b/c"));
        assert_eq!(normalize_inner("/./x"), Some("x".to_string()));
        assert_eq!(normalize_inner("../evil"), None);
        assert!(safe_join(Path::new("c:\\t"), "a/b.txt").is_some());
        assert!(safe_join(Path::new("c:\\t"), "a/../../b.txt").is_none());
        assert!(safe_join(Path::new("c:\\t"), "c:/windows/x").is_none());
        assert!(safe_join(Path::new("c:\\t"), "file.txt:stream").is_none());
        assert!(safe_join(Path::new("c:\\t"), "dir/.. /other").is_none());
        for name in ["NUL.txt", "folder/Aux", "dir/COM1.bin", "LPT²", "file|name", "test<bad>"] {
            assert!(safe_join(Path::new("c:\\t"), name).is_none());
        }
        assert!(within("a/b", "a"));
        assert!(!within("ab/c", "a"));
        assert!(within("x", ""));
    }

    #[test]
    fn formats_by_extension() {
        assert_eq!(format_of("a.ZIP"), Some(Format::Zip));
        assert_eq!(format_of("a.7z"), Some(Format::SevenZ));
        assert_eq!(format_of("a.tar.gz"), Some(Format::Tar(Compression::Gzip)));
        assert_eq!(format_of("a.tgz"), Some(Format::Tar(Compression::Gzip)));
        assert_eq!(format_of("a.tar.xz"), Some(Format::Tar(Compression::Xz)));
        assert_eq!(format_of("a.tar"), Some(Format::Tar(Compression::None)));
        assert_eq!(format_of("a.rar"), Some(Format::Rar));
        assert_eq!(format_of("a.txt"), None);
    }

    #[test]
    fn pack_list_and_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"beta!").unwrap();
        let zip = dir.path().join("t.zip");
        let cancel = AtomicBool::new(false);
        let items = expand_sources(&[src.join("a.txt"), src.join("sub")], "").unwrap();
        rebuild(&zip, &|_| true, &items, &mut |_, _| true, &cancel).unwrap();

        let idx = ArchiveIndex::open(&zip).unwrap();
        let root = idx.children("");
        assert!(root.iter().any(|e| e.name == "a.txt" && e.size == 5));
        assert!(root.iter().any(|e| e.name == "sub" && e.is_dir));
        let sub = idx.children("sub");
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].name, "b.txt");
        assert_eq!(idx.files_under(&["sub".into()]).len(), 1);

        // Delete "sub" and add a file into a nested folder.
        let extra = dir.path().join("c.md");
        std::fs::write(&extra, b"gamma").unwrap();
        let add = expand_sources(&[extra], "docs").unwrap();
        rebuild(&zip, &|p| !(p == "sub" || p.starts_with("sub/")), &add, &mut |_, _| true, &cancel).unwrap();
        let idx = ArchiveIndex::open(&zip).unwrap();
        let names: Vec<_> = idx.children("").into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["docs", "a.txt"]);
        assert_eq!(idx.children("docs")[0].name, "c.md");

        let out = dir.path().join("a.out");
        extract_one(&idx, "a.txt", &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"alpha");
    }

    /// Creates each writable non-ZIP format, then lists, reads and tests it.
    #[test]
    fn create_and_read_7z_and_tar_formats() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("data");
        std::fs::create_dir_all(src.join("sub").join("empty")).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("sub").join("\u{e5}\u{e4}\u{f6} \u{20ac} \u{65e5}\u{672c}.txt"), b"unicode name").unwrap();
        std::fs::write(src.join("zero.bin"), b"").unwrap();
        let cancel = AtomicBool::new(false);
        let add = expand_sources(std::slice::from_ref(&src), "").unwrap();
        for name in ["t.7z", "t.tar", "t.tar.gz", "t.tar.xz", "t.tar.bz2", "t.tar.zst"] {
            let path = dir.path().join(name);
            write_pack(File::create_new(&path).unwrap(), &path, &add, &mut |_, _| true, &cancel).unwrap_or_else(|e| panic!("{name}: {e}"));
            let idx = ArchiveIndex::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(idx.format, format_of(name).unwrap());
            let root: Vec<_> = idx.children("data").into_iter().map(|e| e.name).collect();
            assert!(root.contains(&"a.txt".to_string()), "{name}: {root:?}");
            assert!(root.contains(&"sub".to_string()), "{name}: {root:?}");
            let sub: Vec<_> = idx.children("data/sub").into_iter().map(|e| e.name).collect();
            assert!(sub.iter().any(|n| n.contains('\u{65e5}')), "{name}: unicode name lost: {sub:?}");
            let out = dir.path().join(format!("{name}.out"));
            let inner = format!("data/sub/\u{e5}\u{e4}\u{f6} \u{20ac} \u{65e5}\u{672c}.txt");
            extract_one(&idx, &inner, &out).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(std::fs::read(&out).unwrap(), b"unicode name", "{name}");
            assert!(test_archive(&path).unwrap() >= 3, "{name}");
        }
    }

    #[test]
    fn reads_rar_fixtures() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures");
        for name in ["unicode.rar", "solid.rar"] {
            let path = fixtures.join(name);
            let idx = ArchiveIndex::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(idx.format, Format::Rar);
            let files = idx.files_under(&[String::new()]);
            assert!(!files.is_empty(), "{name}");
            let builtin = ArchiveIndex::open_builtin(&path, Format::Rar, None).unwrap();
            let dir = tempfile::tempdir().unwrap();
            for item in &files {
                let out = dir.path().join("selected");
                let reference = dir.path().join("reference");
                extract_one(&idx, &item.path, &out).unwrap_or_else(|e| panic!("{name}: {e}"));
                extract_one(&builtin, &item.path, &reference).unwrap();
                assert_eq!(std::fs::metadata(&out).unwrap().len(), item.size, "{name}");
                assert_eq!(std::fs::read(out).unwrap(), std::fs::read(reference).unwrap(), "{name}");
            }
            assert_eq!(test_archive(&path).unwrap(), files.len(), "{name}");
        }
    }
}
