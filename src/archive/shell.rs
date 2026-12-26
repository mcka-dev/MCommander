//! Windows ArchiveFolder and CABFolder. Extract only into private staging directories.
use super::{ArchiveItem, normalize_inner};
use std::io::{self, Read};
use std::path::Path;
use windows::Win32::{
    Foundation::PROPERTYKEY,
    System::{Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, IStream},
        SystemServices::{SFGAO_FOLDER, SFGAO_STREAM}},
    UI::Shell::{BHID_EnumItems, BHID_Stream, IEnumShellItems, IShellItem, IShellItem2,
        SHCreateItemFromParsingName, SIGDN_PARENTRELATIVEPARSING},
};
use windows_core::{Interface, PCWSTR, GUID};

const SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
const MODIFIED: PROPERTYKEY = PROPERTYKEY { pid: 14, ..SIZE };

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

struct Stream(IStream);
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        unsafe { self.0.Read(buf.as_mut_ptr().cast(), buf.len().min(u32::MAX as usize) as u32, Some(&mut read)).ok()?; }
        Ok(read as usize)
    }
}

fn visit(path: &Path, mut callback: impl FnMut(ArchiveItem, &IShellItem) -> io::Result<bool>) -> io::Result<()> {
    let path = crate::win::wide_path(&std::path::absolute(path)?);
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let root: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        let mut pending = vec![(String::new(), root, 0usize)];
        let mut index = 0;
        while let Some((parent, folder, depth)) = pending.pop() {
            if depth > 128 { return Err(io::Error::other("Archive folder nesting limit exceeded.")); }
            let children: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut next = [None];
                children.Next(&mut next, None)?;
                let [Some(child)] = next else { break };
                let raw = child.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?;
                let name = raw.to_string();
                CoTaskMemFree(Some(raw.0.cast()));
                let name = name.map_err(io::Error::other)?;
                if name.contains(['/', '\\', ':']) || normalize_inner(&name).as_ref() != Some(&name) || name.is_empty() {
                    return Err(io::Error::other("Invalid Windows archive member name."));
                }
                let path = format!("{parent}{name}");
                let flags = child.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM)?;
                let is_dir = flags.contains(SFGAO_FOLDER) && !flags.contains(SFGAO_STREAM);
                let info: IShellItem2 = child.cast()?;
                let size = if is_dir { 0 } else { info.GetUInt64(&SIZE)? };
                let modified = info.GetFileTime(&MODIFIED).ok().and_then(|ft| {
                    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
                    let unix = ticks.checked_sub(116444736000000000)?;
                    std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(unix.checked_mul(100)?))
                });
                if is_dir { pending.push((format!("{path}/"), child.clone(), depth + 1)); }
                if !callback(ArchiveItem { path, size, is_dir, modified, index }, &child)? { return Ok(()); }
                index += 1;
            }
        }
        Ok(())
    }
}

pub(super) fn list(path: &Path) -> io::Result<Vec<ArchiveItem>> {
    let mut items = Vec::new();
    visit(path, |entry, _| { items.push(entry); Ok(true) })?;
    if items.is_empty() { return Err(io::Error::other("Windows returned no archive entries.")); }
    Ok(items)
}

fn copy_member(child: &IShellItem, item: &ArchiveItem) -> io::Result<(tempfile::TempDir, std::fs::File)> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation, FOF_NO_UI, FOFX_EARLYFAILURE, FOF_NO_CONNECTED_ELEMENTS};
    let temp = tempfile::tempdir()?;
    let leaf = item.path.rsplit('/').next().unwrap();
    let output = super::safe_join(temp.path(), leaf).ok_or_else(|| io::Error::other("Unsafe archive member name."))?;
    let path = crate::win::wide_path(temp.path());
    unsafe {
        let target: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(FOF_NO_UI | FOFX_EARLYFAILURE | FOF_NO_CONNECTED_ELEMENTS)?;
        op.CopyItem(child, &target, PCWSTR::null(), None)?;
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() { return Err(io::ErrorKind::Interrupted.into()); }
    }
    let path = output;
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || crate::safe_output::is_reparse(&meta) || meta.len() != item.size {
        return Err(io::Error::other("Incomplete Windows archive stream."));
    }
    Ok((temp, std::fs::File::open(path)?))
}

// CABFolder lists the members but does not implement stream binding on all builds.
// bsdtar emits just the requested member to stdout. Never let it create file names.
fn read_cab(path: &Path, item: &ArchiveItem, cancel: &std::sync::atomic::AtomicBool) -> io::Result<std::fs::File> {
    use std::{io::Seek, os::windows::{process::CommandExt, ffi::OsStringExt}, process::{Command, Stdio}};
    use windows::Win32::System::{SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW};
    let mut system = [0; 32768];
    let len = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
    if len == 0 || len >= system.len() || item.path.contains(['*','?','[',']']) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let exe = std::path::PathBuf::from(std::ffi::OsString::from_wide(&system[..len])).join("tar.exe");
    let mut temp = tempfile::tempfile()?;
    let mut child = Command::new(exe).creation_flags(CREATE_NO_WINDOW.0)
        .arg("-xOf").arg(std::path::absolute(path)?).args(["--", &item.path])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let result = crate::ops::extraction::write_entry(&mut child.stdout.take().unwrap(), &mut temp,
        &mut vec![0;128*1024], item.size, |_,_| !cancel.load(std::sync::atomic::Ordering::Relaxed));
    if result.is_err() { let _ = child.kill(); }
    let status = child.wait()?;
    result?;
    if !status.success() { return Err(io::Error::other("Windows could not extract the CAB member.")); }
    temp.rewind()?;
    Ok(temp)
}

pub(super) fn read(path: &Path, entries: &[ArchiveItem], wanted: &dyn Fn(&str) -> bool,
    f: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>, cancel: &std::sync::atomic::AtomicBool) -> io::Result<()> {
    let mut expected: std::collections::HashMap<_,_> = entries.iter()
        .filter(|item| !item.is_dir && wanted(&item.path)).map(|item| (item.path.as_str(), item)).collect();
    let mut stopped = false;
    visit(path, |item, child| {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        let Some(entry) = expected.remove(item.path.as_str()) else { return Ok(true); };
        if item.is_dir || item.size != entry.size { return Err(io::Error::other("Archive changed.")); }
        stopped = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cab")) {
            !f(entry, &mut read_cab(path, entry, cancel)?)?
        } else if let Ok(stream) = unsafe { child.BindToHandler(None, &BHID_Stream) } {
            !f(entry, &mut Stream(stream))?
        } else {
            let (_dir, mut file) = copy_member(child, &item)?;
            !f(entry, &mut file)?
        };
        Ok(!stopped && !expected.is_empty())
    })?;
    if !stopped && !expected.is_empty() { return Err(io::Error::other("Archive members disappeared.")); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires Windows ArchiveFolder, CABFolder, makecab, bsdtar and 7-Zip"]
    fn native_archive_cab_cpio_and_compressed_streams() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"standalone content";
        std::fs::write(dir.path().join("input.txt"), data).unwrap();
        for (program, args, name) in [
            ("tar.exe", &["-cf", "test.cpio", "--format=cpio", "input.txt"][..], "test.cpio"),
            ("makecab.exe", &["input.txt", "test.cab"], "test.cab"),
            ("tar.exe", &["-cf", "test.xar", "--format=xar", "input.txt"], "test.xar"),
            ("tar.exe", &["-czf", "input.txt.gz","--format=raw","input.txt"], "input.txt.gz"),
            ("tar.exe", &["-cjf", "input.txt.bz2","--format=raw","input.txt"], "input.txt.bz2"),
            ("tar.exe", &["-cJf", "input.txt.xz","--format=raw","input.txt"], "input.txt.xz"),
            ("tar.exe", &["--zstd","-cf", "input.txt.zst","--format=raw","input.txt"], "input.txt.zst"),
        ] {
            let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join(program);
            let result = std::process::Command::new(exe).current_dir(dir.path()).args(args).output().unwrap();
            assert!(result.status.success(), "{name}: {}", String::from_utf8_lossy(&result.stderr));
            let path = dir.path().join(name);
            let index = crate::archive::ArchiveIndex::open(&path).unwrap_or_else(|e| panic!("{name} list: {e}"));
            assert_eq!(index.native, matches!(index.format, crate::archive::Format::Windows(_)));
            assert_eq!(index.items.len(), 1, "{name}");
            let output = dir.path().join(format!("{name}.out"));
            crate::archive::extract_one(&index, &index.items[0].path, &output).unwrap_or_else(|e| panic!("{name} read: {e}"));
            assert_eq!(std::fs::read(output).unwrap(), data, "{name}");
            assert_eq!(crate::archive::test_archive(&path).unwrap(), 1);
            if matches!(index.format, crate::archive::Format::Windows(_)) {
                let fallback = crate::archive::ArchiveIndex::open_cli(&path, index.format, None)
                    .unwrap_or_else(|e| panic!("{name} CLI list: {e}"));
                assert!(fallback.cli.is_some() && !fallback.native);
                let output = dir.path().join(format!("{name}.cli"));
                crate::archive::extract_one(&fallback, &fallback.items[0].path, &output)
                    .unwrap_or_else(|e| panic!("{name} CLI read: {e}"));
                assert_eq!(std::fs::read(output).unwrap(), data);
            }
        }
    }

    #[test]
    #[ignore = "requires Windows ArchiveFolder"]
    fn native_archive_streams_rar_and_7z() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("input");
        std::fs::write(&data, b"Windows stream").unwrap();
        let seven = dir.path().join("test.7z");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        crate::archive::write_pack(std::fs::File::create(&seven).unwrap(), &seven,
            &[crate::archive::AddItem { source: data, name: "folder/тест.txt".into() }], &mut |_,_| true, &cancel).unwrap();
        for path in [seven, Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/solid.rar")] {
            let entries = list(&path).unwrap();
            let mut count = 0;
            read(&path, &entries, &|_| true, &mut |item, stream| {
                let mut bytes = vec![];
                stream.read_to_end(&mut bytes)?;
                assert_eq!(bytes.len() as u64, item.size);
                if path.ends_with("test.7z") {
                    assert_eq!(item.path, "folder/тест.txt");
                    assert_eq!(bytes, b"Windows stream");
                }
                count += 1;
                Ok(true)
            }, &cancel).unwrap();
            assert!(count > 0);
        }
    }
}
