//! Archive reader using the installed 7-Zip CLI.

use super::{ArchiveItem, Format, normalize_inner};
use std::io::{self, Read, Seek};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

pub(super) fn installed() -> io::Result<PathBuf> {
    std::env::var_os("ProgramFiles").map(PathBuf::from)
        .map(|dir| dir.join("7-Zip").join("7z.exe")).filter(|exe| exe.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Install 7-Zip to read this archive."))
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW.0).stdin(Stdio::null());
    command
}

fn archive_type(format: Format) -> io::Result<&'static str> {
    match format {
        Format::Legacy("ARJ") => Ok("-tarj"),
        Format::Legacy("LZH") => Ok("-tlzh"),
        Format::Windows("CAB") => Ok("-tcab"),
        Format::Windows("CPIO") => Ok("-tcpio"),
        Format::Windows("XAR") => Ok("-txar"),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

pub(super) fn list(program: &Path, path: &Path, format: Format) -> io::Result<Vec<ArchiveItem>> {
    let output = command(program).args(["l", "-ba", "-slt", "-sccUTF-8", archive_type(format)?, "--"]).arg(path).output()?;
    if !output.status.success() {
        return Err(io::Error::other("7-Zip could not list the archive."));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    parse_listing(text)
}

fn parse_listing(text: &str) -> io::Result<Vec<ArchiveItem>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid 7-Zip archive listing.");
    let mut items = Vec::new();
    let mut name = None;
    let mut size = None;
    let mut folder = false;
    let mut modified = None;
    let mut finish = |name: Option<&str>, size: Option<u64>, folder: bool, modified: Option<SystemTime>| -> io::Result<()> {
        let Some(name) = name else { return if size.is_none() { Ok(()) } else { Err(invalid()) }; };
        let norm = normalize_inner(name).ok_or_else(invalid)?;
        // Member arguments must be literal, relative to the archive and unable to name a separate stream.
        if norm != name.replace('\\', "/").trim_end_matches('/') || name.starts_with(['/', '\\', '@'])
            || name.chars().any(|c| c.is_control() || matches!(c, ':' | '*' | '?'))
        {
            return Err(invalid());
        }
        items.push(ArchiveItem { path: norm, is_dir: folder, size: size.ok_or_else(invalid)?, modified, index: items.len() });
        Ok(())
    };

    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            if !line.is_empty() { return Err(invalid()); }
            finish(name.take(), size.take(), std::mem::take(&mut folder), modified.take())?;
            continue;
        };
        match key {
            "Path" if name.is_none() => name = Some(value),
            "Size" if size.is_none() => size = Some(value.parse().map_err(|_| invalid())?),
            "Path" | "Size" => return Err(invalid()),
            "Folder" => folder |= value == "+",
            "Attributes" => folder |= value.starts_with('D'),
            "Method" => folder |= value.eq_ignore_ascii_case("-lhd-"),
            "Modified" => {
                use chrono::{Local, NaiveDateTime, TimeZone};
                modified = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").ok()
                    .and_then(|time| Local.from_local_datetime(&time).earliest()).map(SystemTime::from);
            }
            _ => {}
        }
    }
    finish(name, size, folder, modified)?;
    super::validate_tree(items.iter().map(|item| (item.path.as_str(), item.is_dir)))?;
    Ok(items)
}

pub(super) fn read(
    program: &Path,
    path: &Path,
    format: Format,
    items: &[ArchiveItem],
    wanted: &dyn Fn(&str) -> bool,
    f: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    for item in items.iter().filter(|item| !item.is_dir && wanted(&item.path)) {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut file = tempfile::tempfile()?;
        let mut child = command(program).args(["x", "-so", "-spd", archive_type(format)?, "--"]).arg(path).arg(&item.path)
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let result = crate::ops::extraction::write_entry(
            &mut child.stdout.take().expect("piped stdout"), &mut file, &mut [0; 65536], item.size,
            |_, _| !cancel.load(Ordering::Relaxed),
        );
        if result.is_err() { let _ = child.kill(); }
        let status = child.wait()?;
        result?;
        if !status.success() {
            return Err(io::Error::other("7-Zip could not extract the archive member."));
        }
        file.rewind()?;
        if !f(item, &mut file)? { break; }
    }
    Ok(())
}

#[test]
fn legacy_archive_listing_rejects_duplicate_and_unaddressable_members() {
    assert_eq!(parse_listing("Path = some folder\\a\nSize = 14\n").unwrap()[0].path, "some folder/a");
    for name in ["../escape", "C:\\outside", "@list", "literal?.txt"] {
        assert!(parse_listing(&format!("Path = {name}\nSize = 14\n")).is_err());
    }
    assert!(parse_listing("Path = a\nSize = 1\n\nPath = A\nSize = 2").is_err());
}

#[test]
#[ignore = "requires installed 7-Zip CLI"]
fn legacy_arj_archive_is_searchable_from_a_directory() {
    fn append_header(output: &mut Vec<u8>, mut header: [u8; 30], name: &[u8]) {
        header[0] = 30;
        header[1] = 11;
        header[2] = 1;
        let mut basic = header.to_vec();
        basic.extend_from_slice(name);
        basic.extend_from_slice(&[0, 0]);
        output.extend_from_slice(&[0x60, 0xea]);
        output.extend_from_slice(&(basic.len() as u16).to_le_bytes());
        output.extend_from_slice(&basic);
        output.extend_from_slice(&crc32fast::hash(&basic).to_le_bytes());
        output.extend_from_slice(&[0, 0]);
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("old archive.arj");
    let payload = b"legacy ARJ needle";
    let size = (payload.len() as u32).to_le_bytes();
    let mut archive = Vec::new();
    let mut main = [0; 30];
    main[6] = 2;
    append_header(&mut archive, main, b"old archive.arj");
    let mut file = [0; 30];
    file[12..16].copy_from_slice(&size);
    file[16..20].copy_from_slice(&size);
    file[20..24].copy_from_slice(&crc32fast::hash(payload).to_le_bytes());
    append_header(&mut archive, file, b"read me.txt");
    archive.extend_from_slice(payload);
    archive.extend_from_slice(&[0x60, 0xea, 0, 0]);
    std::fs::write(&path, archive).unwrap();
    let query = crate::search::Criteria {
        pattern: "*.txt".into(), use_text: true, text: "needle".into(), search_archives: true, ..Default::default()
    }.query().unwrap();
    let (hits, errors) = crate::search::scan_archive_members(
        &path, &query, &AtomicBool::new(false), &std::sync::atomic::AtomicU64::default(),
    );
    assert_eq!(errors, 0);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].member, Path::new("read me.txt"));
    assert_eq!(super::test_archive(&path).unwrap(), 1);
}


#[test]
#[ignore = "requires installed 7-Zip CLI"]
fn legacy_lzh_archive_is_searchable_from_a_directory() {
    let root = tempfile::tempdir().unwrap();
    let name = b"read me.txt";
    let data = b"legacy search needle";
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xa001 } else { 0 };
        }
    }
    let mut header = b"-lh0-".to_vec();
    header.extend_from_slice(&(data.len() as u32).to_le_bytes());
    header.extend_from_slice(&(data.len() as u32).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&[0x20, 0, name.len() as u8]);
    header.extend_from_slice(name);
    header.extend_from_slice(&crc.to_le_bytes());
    let checksum = header.iter().copied().fold(0u8, u8::wrapping_add);
    let mut archive = vec![header.len() as u8, checksum];
    archive.extend(header);
    archive.extend_from_slice(data);
    archive.push(0);
    let path = root.path().join("old archive.lzh");
    std::fs::write(&path, archive).unwrap();
    let query = crate::search::Criteria {
        pattern: "*.txt".into(), use_text: true, text: "needle".into(), search_archives: true, ..Default::default()
    }.query().unwrap();
    let (hits, errors) = crate::search::scan_archive_members(
        &path, &query, &AtomicBool::new(false), &std::sync::atomic::AtomicU64::default(),
    );
    assert_eq!(errors, 0);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].member, Path::new("read me.txt"));
    let index = super::ArchiveIndex::open(&path).unwrap();
    assert_eq!(super::test_archive(&path).unwrap(), 1);
    let output = root.path().join("text.txt");
    super::extract_one(&index, "read me.txt", &output).unwrap();
    assert_eq!(std::fs::read(output).unwrap(), data);
}
