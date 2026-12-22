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
    Sha256,
}

impl Algorithm {
    pub(crate) const ALL: [Self; 4] = [Self::Crc32, Self::Md5, Self::Sha1, Self::Sha256];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Crc32 => "CRC32",
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Crc32 => "sfv",
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }

    fn tagged_prefix(self) -> &'static str {
        match self {
            Self::Crc32 => "CRC32 (",
            Self::Md5 => "MD5 (",
            Self::Sha1 => "SHA1 (",
            Self::Sha256 => "SHA256 (",
        }
    }

    fn is_digest(self, value: &str) -> bool {
        let digits = match self {
            Self::Crc32 => 8,
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        };
        value.len() == digits && value.bytes().all(|b| b.is_ascii_hexdigit())
    }

    pub(crate) fn from_manifest(path: &Path) -> Option<Self> {
        if let Some(ext) = path.extension()
            && let Some(algorithm) = Self::ALL.into_iter().find(|algorithm| ext.eq_ignore_ascii_case(algorithm.extension()))
        {
            return Some(algorithm);
        }
        let name = path.file_name()?;
        [("MD5SUMS", Self::Md5), ("md5sum.txt", Self::Md5), ("SHA1SUMS", Self::Sha1), ("SHA256SUMS", Self::Sha256)]
            .into_iter().find_map(|(candidate, algorithm)| name.eq_ignore_ascii_case(candidate).then_some(algorithm))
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
        Algorithm::Sha256 => {
            let mut hash = Sha256::new();
            read_chunks(path, cancel, |bytes| hash.update(bytes))?;
            Ok(format!("{:x}", hash.finalize()))
        }
    }
}

pub(crate) fn output_path(dir: &Path, files: &[PathBuf], algorithm: Algorithm) -> PathBuf {
    let base = if let [file] = files { file.file_name() } else { dir.file_name() };
    let mut name = base.unwrap_or(std::ffi::OsStr::new("checksums")).to_os_string();
    name.push(".");
    name.push(algorithm.extension());
    dir.join(name)
}

pub(crate) fn create_manifest(
    dir: &Path, files: &[PathBuf], out: &Path, algorithm: Algorithm, replace: bool, cancel: &AtomicBool,
) -> io::Result<usize> {
    use std::io::Write;
    let (mut file, temp) = crate::archive::temp_output(dir)?;
    let out_canonical = out.canonicalize().ok();
    let mut count = 0;
    for path in files {
        if path == out || (out_canonical.is_some() && path.canonicalize().ok() == out_canonical) {
            continue;
        }
        let relative = path.strip_prefix(dir).map_err(|_| io::Error::other(format!("Outside the checksum folder: {}", path.display())))?;
        let hash = hash_file(algorithm, path, Some(cancel))
            .map_err(|e| if e.kind() == io::ErrorKind::Interrupted { e } else { io::Error::other(format!("{}: {e}", path.display())) })?;
        writeln!(file, "{}\r", algorithm.manifest_line(&relative.to_string_lossy(), &hash))?;
        count += 1;
    }
    if count == 0 {
        return Err(io::Error::other("No checksums were calculated"));
    }
    file.sync_all()?;
    drop(file);
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if replace {
        crate::safe_output::replace(&temp, out)?;
    } else {
        temp.persist_noclobber(out).map_err(|e| e.error)?;
    }
    Ok(count)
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
    let locked = fs::OpenOptions::new().read(true).share_mode(3).open(&target).unwrap();
    assert!(create_manifest(dir.path(), &inputs, &target, Algorithm::Crc32, true, &cancel).is_err());
    drop(locked);
    assert!(create_manifest(dir.path(), &[input, missing], &target, Algorithm::Crc32, true, &cancel).is_err());
    assert!(create_manifest(dir.path(), &inputs, &target, Algorithm::Crc32, false, &cancel).is_err());
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(create_manifest(dir.path(), &inputs, &target, Algorithm::Crc32, true, &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    cancel.store(false, Ordering::Relaxed);
    assert_eq!(create_manifest(dir.path(), &inputs, &target, Algorithm::Crc32, true, &cancel).unwrap(), 1);
    assert!(fs::read_to_string(&target).unwrap().starts_with("input "));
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
