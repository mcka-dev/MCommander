//! Checksum files created by MCommander and compatible tools.

use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Algorithm {
    Crc32,
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Sha3_224,
    Sha3_256,
    Sha3_384,
    Sha3_512,
    Blake3,
}

impl Algorithm {
    pub(crate) const ALL: [Self; 12] = [Self::Crc32, Self::Md5, Self::Sha1, Self::Sha224, Self::Sha256,
        Self::Sha384, Self::Sha512, Self::Sha3_224, Self::Sha3_256, Self::Sha3_384, Self::Sha3_512, Self::Blake3];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Crc32 => "CRC32",
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha224 => "SHA-224",
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
            Self::Sha3_224 => "SHA3-224",
            Self::Sha3_256 => "SHA3-256",
            Self::Sha3_384 => "SHA3-384",
            Self::Sha3_512 => "SHA3-512",
            Self::Blake3 => "BLAKE3",
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Crc32 => "sfv",
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
            Self::Sha3_224 => "sha3_224",
            Self::Sha3_256 => "sha3_256",
            Self::Sha3_384 => "sha3_384",
            Self::Sha3_512 => "sha3_512",
            Self::Blake3 => "blake3",
        }
    }

    fn tagged_prefix(self) -> &'static str {
        match self {
            Self::Crc32 => "CRC32 (",
            Self::Md5 => "MD5 (",
            Self::Sha1 => "SHA1 (",
            Self::Sha224 => "SHA224 (",
            Self::Sha256 => "SHA256 (",
            Self::Sha384 => "SHA384 (",
            Self::Sha512 => "SHA512 (",
            Self::Sha3_224 => "SHA3-224 (",
            Self::Sha3_256 => "SHA3-256 (",
            Self::Sha3_384 => "SHA3-384 (",
            Self::Sha3_512 => "SHA3-512 (",
            Self::Blake3 => "BLAKE3 (",
        }
    }

    fn is_digest(self, value: &str) -> bool {
        let digits = match self {
            Self::Crc32 => 8,
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha224 | Self::Sha3_224 => 56,
            Self::Sha256 | Self::Sha3_256 | Self::Blake3 => 64,
            Self::Sha384 | Self::Sha3_384 => 96,
            Self::Sha512 | Self::Sha3_512 => 128,
        };
        value.len() == digits && value.bytes().all(|b| b.is_ascii_hexdigit())
    }

    pub(crate) fn from_manifest(path: &Path) -> Option<Self> {
        if let Some(ext) = path.extension()
            && let Some(algorithm) = Self::ALL.into_iter().find(|algorithm| {
                ext.eq_ignore_ascii_case(algorithm.extension()) || (algorithm.extension().contains('_')
                    && ext.eq_ignore_ascii_case(&algorithm.extension().replace('_', "-")))
            })
        {
            return Some(algorithm);
        }
        let name = path.file_name()?;
        if name.eq_ignore_ascii_case("md5sum.txt") { return Some(Self::Md5); }
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("b3")) { return Some(Self::Blake3); }
        Self::ALL.into_iter().find(|algorithm| algorithm != &Self::Crc32
            && name.eq_ignore_ascii_case(&format!("{}sums", algorithm.extension())))
    }

    pub(crate) fn manifest_line(self, name: &str, hash: &str) -> String {
        if self == Self::Crc32 {
            // A filename beginning with a comment marker needs a relative-path prefix.
            let prefix = if name.trim_start().starts_with([';', '#']) { ".\\" } else { "" };
            format!("{prefix}{name} {hash}")
        } else {
            format!("{hash} *{name}")
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    Missing,
    ReadError,
    Mismatch,
    Invalid,
}

impl Status {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Missing => "Not found",
            Self::ReadError => "Read error",
            Self::Mismatch => "Wrong checksum",
            Self::Invalid => "Invalid entry",
        }
    }
}

pub(crate) struct ManifestReport {
    pub title: String,
    pub rows: Vec<(Status, String)>,
}

#[derive(Default)]
pub(crate) struct Report {
    pub manifests: Vec<ManifestReport>,
    pub ok: usize,
    pub missing: usize,
    pub read_errors: usize,
    pub mismatches: usize,
    pub invalid: usize,
}

impl Report {
    pub(crate) fn errors(&self) -> usize {
        self.missing + self.read_errors + self.mismatches + self.invalid
    }
}

pub(crate) fn hash_file(algorithm: Algorithm, path: &Path, cancel: Option<&AtomicBool>) -> io::Result<String> {
    fn digest_sha2<D: Digest>(path: &Path, cancel: Option<&AtomicBool>) -> io::Result<String> {
        let mut hash = D::new();
        read_chunks(path, cancel, |bytes| hash.update(bytes))?;
        Ok(digest_to_hex(&hash.finalize()))
    }
    fn digest_sha3<D: sha3::Digest>(path: &Path, cancel: Option<&AtomicBool>) -> io::Result<String> {
        let mut hash = D::new();
        read_chunks(path, cancel, |bytes| hash.update(bytes))?;
        Ok(digest_to_hex(&hash.finalize()))
    }
    match algorithm {
        Algorithm::Crc32 => {
            let mut hash = crc32fast::Hasher::new();
            read_chunks(path, cancel, |bytes| hash.update(bytes))?;
            Ok(format!("{:08X}", hash.finalize()))
        }
        Algorithm::Md5 => {
            let mut hash = md5::Md5::new();
            read_chunks(path, cancel, |bytes| hash.update(bytes))?;
            Ok(format!("{:x}", hash.finalize()))
        }
        Algorithm::Sha1 => {
            use sha1::Digest as Sha1Digest;
            let mut hash = <sha1::Sha1 as Sha1Digest>::new();
            read_chunks(path, cancel, |bytes| Sha1Digest::update(&mut hash, bytes))?;
            let mut hex = String::with_capacity(40);
            for byte in Sha1Digest::finalize(hash) {
                write!(hex, "{byte:02x}").unwrap();
            }
            Ok(hex)
        }
        Algorithm::Sha224 => digest_sha2::<sha2::Sha224>(path, cancel),
        Algorithm::Sha256 => digest_sha2::<Sha256>(path, cancel),
        Algorithm::Sha384 => digest_sha2::<sha2::Sha384>(path, cancel),
        Algorithm::Sha512 => digest_sha2::<sha2::Sha512>(path, cancel),
        Algorithm::Sha3_224 => digest_sha3::<sha3::Sha3_224>(path, cancel),
        Algorithm::Sha3_256 => digest_sha3::<sha3::Sha3_256>(path, cancel),
        Algorithm::Sha3_384 => digest_sha3::<sha3::Sha3_384>(path, cancel),
        Algorithm::Sha3_512 => digest_sha3::<sha3::Sha3_512>(path, cancel),
        Algorithm::Blake3 => {
            let mut hash = blake3::Hasher::new();
            read_chunks(path, cancel, |bytes| { hash.update(bytes); })?;
            Ok(hash.finalize().to_hex().to_string())
        }
    }
}

fn digest_to_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes { write!(hex, "{byte:02x}").unwrap(); }
    hex
}

pub(crate) fn output_path(dir: &Path, files: &[PathBuf], algorithm: Algorithm) -> PathBuf {
    let base = if let [file] = files { file.file_name() } else { dir.file_name() };
    let mut name = base.unwrap_or(std::ffi::OsStr::new("checksums")).to_os_string();
    name.push(".");
    name.push(algorithm.extension());
    dir.join(name)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Group {
    #[default]
    Together,
    ByFile,
    ByDirectory,
}

#[derive(Default)]
pub(crate) struct CreateOptions {
    pub output: String,
    pub group: Group,
    pub unix: bool,
    pub bom: bool,
}

pub(crate) fn create_manifests(
    dir: &Path, inputs: &[PathBuf], algorithm: Algorithm, options: &CreateOptions, replace: bool, cancel: &AtomicBool,
) -> io::Result<(usize, usize)> {
    use std::collections::{BTreeMap, HashSet};
    let mut files = Vec::new();
    let mut pending = inputs.to_vec();
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        if !seen.insert(path.clone()) { continue; }
        let metadata = path.symlink_metadata().map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        if crate::safe_output::is_reparse(&metadata) {
            return Err(io::Error::other(format!("Cannot checksum a link: {}", path.display())));
        }
        if metadata.is_file() { files.push(path); }
        else if metadata.is_dir() {
            for entry in path.read_dir()? { pending.push(entry?.path()); }
        }
    }
    files.sort();
    if files.is_empty() { return Err(io::Error::other("No files to checksum")); }
    let mut plan = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
    let typed = options.output.trim().trim_matches('"');
    match options.group {
        Group::Together => {
            let output = if typed.is_empty() { output_path(dir, inputs, algorithm) } else { dir.join(typed) };
            plan.insert(output, files);
        }
        Group::ByFile => {
            let template = if typed.is_empty() { format!("*.*.{}", algorithm.extension()) } else { typed.to_owned() };
            let relative = Path::new(&template);
            let name = relative.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            if !name.contains('*') { return Err(io::Error::other("Use * or *.* in the output filename")); }
            let (pattern, extension) = name.strip_prefix("*.*.").map(|ext| (true, ext))
                .or_else(|| name.strip_prefix("*.").map(|ext| (false, ext)))
                .filter(|(_, ext)| !ext.is_empty() && !ext.contains(['*', '?']))
                .ok_or_else(|| io::Error::other("Use *.extension or *.*.extension"))?;
            for file in files {
                let part = if pattern { file.file_name() } else { file.file_stem() }.unwrap_or_default();
                let mut output_name = part.to_os_string();
                output_name.push(format!(".{extension}"));
                let parent = relative.parent().filter(|path| !path.as_os_str().is_empty())
                    .map_or_else(|| file.parent().unwrap().to_path_buf(), |path| dir.join(path));
                if plan.insert(parent.join(output_name), vec![file]).is_some() {
                    return Err(io::Error::other("The output template generates duplicate names"));
                }
            }
        }
        Group::ByDirectory => {
            for file in files {
                let parent = file.parent().unwrap();
                let output = output_path(parent, &[], algorithm);
                plan.entry(output).or_default().push(file);
            }
        }
    }
    let mut outputs = HashSet::new();
    let mut prepared = Vec::with_capacity(plan.len());
    let replace = replace && options.group == Group::Together;
    for (out, files) in plan {
        let parent = out.parent().ok_or_else(|| io::Error::other("The output needs a parent folder"))?.canonicalize()?;
        let leaf = out.file_name().ok_or_else(|| io::Error::other("Enter an output filename"))?;
        let out = parent.join(leaf);
        if !outputs.insert(out.to_string_lossy().to_lowercase()) {
            return Err(io::Error::other("The output template generates duplicate names"));
        }
        if !replace && !out.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Err(io::Error::other(format!("Output already exists or is inaccessible: {}", out.display())));
        }
        let canonical = files.iter().map(|file| file.canonicalize()).collect::<io::Result<Vec<_>>>()?;
        let (temp, count) = stage_manifest(&parent, &canonical, &out, algorithm, options, cancel)?;
        prepared.push((temp, out, count));
    }
    if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
    let total = prepared.len();
    let mut hashes = 0;
    for (index, (temp, out, count)) in prepared.into_iter().enumerate() {
        let result = if replace { crate::safe_output::replace(&temp, &out) }
            else { temp.persist_noclobber(&out).map_err(|error| error.error) };
        result.map_err(|error| io::Error::other(format!("Wrote {index} of {total} manifest(s). {}: {error}", out.display())))?;
        hashes += count;
    }
    Ok((hashes, total))
}

fn stage_manifest(
    dir: &Path, files: &[PathBuf], out: &Path, algorithm: Algorithm, options: &CreateOptions, cancel: &AtomicBool,
) -> io::Result<(tempfile::TempPath, usize)> {
    use std::io::Write;
    let (mut file, temp) = crate::archive::temp_output(dir)?;
    if options.bom || files.iter().filter_map(|path| path.strip_prefix(dir).ok()).any(|name| !name.to_string_lossy().is_ascii()) {
        file.write_all(b"\xef\xbb\xbf")?;
    }
    let out_canonical = out.canonicalize().ok();
    let mut count = 0;
    for path in files {
        if path == out || (out_canonical.is_some() && path.canonicalize().ok() == out_canonical) {
            continue;
        }
        let relative = path.strip_prefix(dir).map_err(|_| io::Error::other(format!("Outside the checksum folder: {}", path.display())))?;
        let hash = hash_file(algorithm, path, Some(cancel))
            .map_err(|e| if e.kind() == io::ErrorKind::Interrupted { e } else { io::Error::other(format!("{}: {e}", path.display())) })?;
        let name = relative.to_str().ok_or_else(|| io::Error::other(format!("Unsupported file name: {}", path.display())))?;
        let name = if options.unix { std::borrow::Cow::Owned(name.replace('\\', "/")) } else { std::borrow::Cow::Borrowed(name) };
        let line = algorithm.manifest_line(&name, &hash);
        if options.unix && let Some(suffix) = line.strip_prefix(".\\") { writeln!(file, "./{suffix}")?; }
        else if options.unix { writeln!(file, "{line}")?; }
        else { writeln!(file, "{line}\r")?; }
        count += 1;
    }
    if count == 0 {
        return Err(io::Error::other("No checksums were calculated"));
    }
    file.sync_all()?;
    drop(file);
    Ok((temp, count))
}

fn read_chunks(path: &Path, cancel: Option<&AtomicBool>, mut update: impl FnMut(&[u8])) -> io::Result<()> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular file"));
    }
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        update(&buf[..n]);
    }
}

#[cfg(test)]
#[test]
fn manifest_replacement_requires_complete_input_and_explicit_consent() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let missing = dir.path().join("missing");
    let target = dir.path().join("manifest.sfv");
    fs::write(&input, b"input").unwrap();
    fs::write(&target, b"original").unwrap();
    let cancel = AtomicBool::new(false);
    let inputs = [input.clone(), target.clone()];
    let options = CreateOptions { output: target.to_string_lossy().into_owned(), ..Default::default() };
    let create = |files: &[PathBuf], replace| create_manifests(dir.path(), files, Algorithm::Crc32, &options, replace, &cancel);
    let locked = fs::OpenOptions::new().read(true).share_mode(3).open(&target).unwrap();
    assert!(create(&inputs, true).is_err());
    drop(locked);
    assert!(create(&[input, missing], true).is_err());
    assert!(create(&inputs, false).is_err());
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(create(&inputs, true).unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    cancel.store(false, Ordering::Relaxed);
    assert_eq!(create(&inputs, true).unwrap(), (1, 1));
    assert!(fs::read_to_string(&target).unwrap().starts_with("input "));
}

#[test]
fn checksum_grouping_and_unicode_manifests_round_trip_with_unix_paths() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Данные");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("имя.txt");
    fs::write(&file, b"abc").unwrap();
    let cancel = AtomicBool::new(false);
    let inputs = [folder.clone()];
    let options = CreateOptions { output: "all.sha3_256".into(), unix: true, ..Default::default() };
    assert_eq!(create_manifests(dir.path(), &inputs, Algorithm::Sha3_256, &options, false, &cancel).unwrap(), (1, 1));
    let output = dir.path().join("all.sha3_256");
    let raw = fs::read_to_string(&output).unwrap();
    assert_eq!(raw, "\u{feff}3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532 *Данные/имя.txt\n");
    assert_eq!(verify(&[(output, Algorithm::Sha3_256)], &cancel).unwrap().ok, 1);

    let files = [file.clone()];
    let options = CreateOptions { output: "*.*.blake3".into(), group: Group::ByFile, ..Default::default() };
    assert_eq!(create_manifests(dir.path(), &files, Algorithm::Blake3, &options, false, &cancel).unwrap(), (1, 1));
    let output = folder.join("имя.txt.blake3");
    assert_eq!(Algorithm::from_manifest(&output), Some(Algorithm::Blake3));
    assert_eq!(verify(&[(output, Algorithm::Blake3)], &cancel).unwrap().ok, 1);
    assert_eq!(hash_file(Algorithm::Blake3, &file, None).unwrap(), "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85");

    let options = CreateOptions { group: Group::ByDirectory, ..Default::default() };
    assert_eq!(create_manifests(dir.path(), &files, Algorithm::Sha512, &options, false, &cancel).unwrap(), (1, 1));
    assert!(folder.join("Данные.sha512").is_file());
}

fn parse_line(algorithm: Algorithm, line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches([' ', '\t']);
    // GNU-style hash first, preserving spaces inside the filename.
    if algorithm != Algorithm::Crc32
        && let Some((hash, name)) = line.split_once([' ', '\t'])
        && algorithm.is_digest(hash)
    {
        let name = name.strip_prefix(['*', ' ']).unwrap_or(name);
        return (!name.is_empty()).then_some((name, hash));
    }
    // Tagged format, SFV, and other filename-first manifests.
    if let Some((name, hash)) = line.strip_prefix(algorithm.tagged_prefix()).and_then(|line| line.rsplit_once(") = ")) {
        return (!name.is_empty() && algorithm.is_digest(hash)).then_some((name, hash));
    }
    let (name, hash) = line.rsplit_once([' ', '\t'])?;
    let name = name.trim_end_matches([' ', '\t']);
    (!name.is_empty() && algorithm.is_digest(hash)).then_some((name, hash))
}

fn check_line(algorithm: Algorithm, dir: &Path, line: &str, number: usize, cancel: &AtomicBool) -> (Status, String) {
    let Some((name, expected)) = parse_line(algorithm, line) else {
        return (Status::Invalid, format!("Line {number}: expected a {} checksum and a filename", algorithm.label()));
    };
    let relative = Path::new(name);
    let relative_path = relative.components().all(|part| match part {
        // Win32 can normalize component names ending in spaces or dots.
        Component::Normal(segment) => !segment.to_string_lossy().ends_with([' ', '.']),
        Component::CurDir => true,
        _ => false,
    });
    if name.contains([':', '\0']) || !relative_path {
        return (Status::Invalid, format!("Line {number}: expected a relative filename in the checksum folder ({name})"));
    }
    match hash_file(algorithm, &dir.join(relative), Some(cancel)) {
        Ok(actual) if expected.eq_ignore_ascii_case(&actual) => (Status::Ok, name.into()),
        Ok(_) => (Status::Mismatch, name.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Status::Missing, name.into()),
        Err(e) => (Status::ReadError, format!("{name}: {e}")),
    }
}

/// Returns no report if the user closed the running check.
pub(crate) fn verify(manifests: &[(PathBuf, Algorithm)], cancel: &AtomicBool) -> Option<Report> {
    let mut report = Report::default();
    for (path, algorithm) in manifests {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let title = path.display().to_string();
        let mut rows = Vec::new();
        match fs::read(path) {
            Ok(bytes) => {
                let text = crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP);
                let dir = path.parent().unwrap_or_else(|| Path::new("."));
                for (i, line) in text.lines().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let start = line.trim_start();
                    if !start.is_empty() && !start.starts_with([';', '#']) {
                        rows.push(check_line(*algorithm, dir, line, i + 1, cancel));
                    }
                }
                if rows.is_empty() {
                    rows.push((Status::Invalid, "No checksum entries found".into()));
                }
            }
            Err(e) => rows.push((Status::ReadError, e.to_string())),
        }
        for (status, _) in &rows {
            match status {
                Status::Ok => report.ok += 1,
                Status::Missing => report.missing += 1,
                Status::ReadError => report.read_errors += 1,
                Status::Mismatch => report.mismatches += 1,
                Status::Invalid => report.invalid += 1,
            }
        }
        report.manifests.push(ManifestReport { title, rows });
    }
    (!cancel.load(Ordering::Relaxed)).then_some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn verifies_multiple_manifests_relative_to_their_own_directories() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        let file = dir.join("файл с пробелами.txt");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(hash_file(Algorithm::Sha256, &file, None).unwrap(), ABC);
        fs::write(sub.join("файл с пробелами.txt"), b"changed").unwrap();
        let first = dir.join("a.SHA256");
        let second = sub.join("SHA256SUMS");
        let upper = ABC.to_ascii_uppercase();
        fs::write(&first, format!("\u{feff}; Comment\r\n{upper} *файл с пробелами.txt\r\n{ABC}  missing file.txt\r\n{ABC} *sub\r\n")).unwrap();
        fs::write(&second, format!("файл с пробелами.txt {ABC}\n{ABC} *../файл с пробелами.txt\n{ABC} *.. /file.txt\ninvalid\n")).unwrap();

        assert_eq!(Algorithm::from_manifest(&first), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::from_manifest(&second), Some(Algorithm::Sha256));
        let report = verify(&[(first, Algorithm::Sha256), (second, Algorithm::Sha256)], &AtomicBool::new(false)).unwrap();
        assert_eq!((report.ok, report.missing, report.read_errors, report.mismatches, report.invalid), (1, 1, 1, 1, 3));
        assert_eq!(report.errors(), 6);
    }

    #[test]
    fn reports_empty_and_unreadable_manifests_and_honors_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty.sha256");
        let missing = temp.path().join("missing.sha256");
        fs::write(&empty, "# no entries\n").unwrap();
        let paths = [(empty, Algorithm::Sha256), (missing, Algorithm::Sha256)];
        let report = verify(&paths, &AtomicBool::new(false)).unwrap();
        assert_eq!((report.ok, report.invalid, report.read_errors), (0, 1, 1));
        assert!(verify(&paths, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn creates_and_verifies_each_algorithm_using_known_digests() {
        let temp = tempfile::tempdir().unwrap();
        let name = "; файл с пробелами.txt";
        let file = temp.path().join(name);
        fs::write(&file, b"abc").unwrap();
        let mut manifests = Vec::new();
        for (algorithm, expected) in [
            (Algorithm::Crc32, "352441C2"),
            (Algorithm::Md5, "900150983cd24fb0d6963f7d28e17f72"),
            (Algorithm::Sha1, "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (Algorithm::Sha256, ABC),
        ] {
            let actual = hash_file(algorithm, &file, None).unwrap();
            assert_eq!(actual, expected);
            let line = algorithm.manifest_line(name, &actual);
            if algorithm == Algorithm::Crc32 {
                assert_eq!(line, format!(".\\{name} 352441C2"));
            } else {
                assert_eq!(line, format!("{expected} *{name}"));
            }
            let manifest = file.with_extension(algorithm.extension());
            assert_eq!(Algorithm::from_manifest(&manifest), Some(algorithm));
            fs::write(&manifest, format!("{line}\r\n")).unwrap();
            manifests.push((manifest, algorithm));
        }
        let report = verify(&manifests, &AtomicBool::new(false)).unwrap();
        assert_eq!((report.ok, report.errors()), (4, 0));
        fs::write(&file, b"changed").unwrap();
        let report = verify(&manifests, &AtomicBool::new(false)).unwrap();
        assert_eq!((report.ok, report.mismatches), (0, 4));
    }

    #[test]
    fn parses_external_sfv_and_hash_manifests() {
        assert_eq!(parse_line(Algorithm::Crc32, "nested\\file name.txt   0352441c \t"), Some(("nested\\file name.txt", "0352441c")));
        assert_eq!(parse_line(Algorithm::Crc32, "file.txt 352441C"), None);
        assert_eq!(parse_line(Algorithm::Md5, "MD5 (with spaces.txt) = 900150983CD24FB0D6963F7D28E17F72"),
            Some(("with spaces.txt", "900150983CD24FB0D6963F7D28E17F72")));
        assert_eq!(parse_line(Algorithm::Sha1, "a9993e364706816aba3e25717850c26c9cd0d89d  with spaces.txt"),
            Some(("with spaces.txt", "a9993e364706816aba3e25717850c26c9cd0d89d")));
        assert_eq!(parse_line(Algorithm::Md5, &format!("{ABC} *file.txt")), None);
    }
}
