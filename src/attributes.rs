use crate::format;
use chrono::TimeZone;
use std::io;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, SetFileInformationByHandle,
};

pub(crate) const BITS: [(u32, &str); 4] = [
    (format::ATTR_READONLY, "Read only"),
    (format::ATTR_ARCHIVE, "Archive"),
    (format::ATTR_HIDDEN, "Hidden"),
    (format::ATTR_SYSTEM, "System"),
];

#[derive(Default)]
pub(crate) struct Report {
    pub changed: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

pub(crate) fn parse_time(text: &str) -> Result<i64, String> {
    let dt = chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M"))
        .map_err(|_| format!("Invalid date/time: {text}"))?;
    chrono::Local
        .from_local_datetime(&dt)
        .earliest()
        .and_then(|dt| dt.timestamp().checked_add(11_644_473_600))
        .and_then(|s| s.checked_mul(10_000_000))
        .filter(|&t| t > 0)
        .ok_or_else(|| format!("Invalid local time: {text}"))
}

pub(crate) fn apply(
    paths: Vec<PathBuf>,
    flags: [Option<bool>; 4],
    time: Option<i64>,
    recursive: bool,
    cancel: &AtomicBool,
) -> Report {
    let mut report = Report::default();
    for path in paths {
        visit(&path, flags, time, recursive, cancel, &mut report);
        if report.cancelled {
            break;
        }
    }
    report
}

fn visit(
    path: &Path,
    flags: [Option<bool>; 4],
    time: Option<i64>,
    recursive: bool,
    cancel: &AtomicBool,
    report: &mut Report,
) {
    report.cancelled = cancel.load(Ordering::Relaxed);
    if report.cancelled {
        return;
    }
    if let Err(e) = update(path, flags, time, recursive, cancel, report) {
        report.errors.push(format!("{}: {e}", path.display()));
    }
}

fn update(
    path: &Path,
    flags: [Option<bool>; 4],
    time: Option<i64>,
    recursive: bool,
    cancel: &AtomicBool,
    report: &mut Report,
) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0)
        // Keep this directory from being redirected by a concurrent rename during traversal.
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = file.metadata()?;
    if crate::safe_output::is_reparse(&meta) {
        report.skipped += 1;
        return Ok(());
    }
    if recursive && meta.is_dir() {
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => visit(&entry.path(), flags, time, true, cancel, report),
                        Err(e) => report.errors.push(format!("{}: {e}", path.display())),
                    }
                    if report.cancelled {
                        return Ok(());
                    }
                }
            }
            Err(e) => report.errors.push(format!("{}: {e}", path.display())),
        }
    }
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(());
    }
    let original = meta.file_attributes();
    let mut attrs = original & !FILE_ATTRIBUTE_NORMAL.0;
    for ((bit, _), value) in BITS.into_iter().zip(flags) {
        match value {
            Some(true) => attrs |= bit,
            Some(false) => attrs &= !bit,
            None => {}
        }
    }
    if attrs == 0 {
        attrs = FILE_ATTRIBUTE_NORMAL.0;
    }
    if attrs != original || time.is_some() {
        let info = FILE_BASIC_INFO {
            LastWriteTime: time.unwrap_or(0),
            FileAttributes: if attrs == original { 0 } else { attrs },
            ..Default::default()
        };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileBasicInfo,
                (&raw const info).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .map_err(|e| io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32))?;
        report.changed += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_walk_skips_external_junction_and_cycle_and_reports_missing_item() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("chosen");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let local = root.join("file");
        let external = outside.join("keep");
        std::fs::write(&local, b"local").unwrap();
        std::fs::write(&external, b"external").unwrap();
        for (link, target) in [(root.join("jump"), &outside), (root.join("loop"), &root)] {
            let output = std::process::Command::new("cmd.exe")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let previous = external.metadata().unwrap().modified().unwrap();
        let time = 132_223_104_000_000_000;
        std::fs::remove_file(root.join("missing")).ok();
        let report = apply(
            vec![root.clone(), root.join("missing")],
            [None, None, Some(true), None],
            Some(time),
            true,
            &AtomicBool::new(false),
        );
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].contains("missing"));
        assert_eq!((report.changed, report.skipped), (2, 2));
        assert_eq!(root.metadata().unwrap().last_write_time(), time as u64);
        assert_eq!(local.metadata().unwrap().last_write_time(), time as u64);
        assert_ne!(
            local.metadata().unwrap().file_attributes() & format::ATTR_HIDDEN,
            0
        );
        assert_eq!(external.metadata().unwrap().modified().unwrap(), previous);
        assert_eq!(
            external.metadata().unwrap().file_attributes() & format::ATTR_HIDDEN,
            0
        );
        let cancelled = apply(
            vec![root],
            [None, None, Some(false), None],
            None,
            true,
            &AtomicBool::new(true),
        );
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.changed, 0);
        assert_ne!(
            local.metadata().unwrap().file_attributes() & format::ATTR_HIDDEN,
            0
        );
    }
}
