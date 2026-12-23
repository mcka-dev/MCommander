//! Staged RAR directory creation through an installed WinRAR.

use super::{ArchiveIndex, Format, safe_join, verify};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

pub(crate) fn add_directories(
    archive: &Path,
    names: &[super::AddItem],
    cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let rar = std::env::var_os("ProgramFiles").map(PathBuf::from)
        .map(|dir| dir.join("WinRAR").join("Rar.exe")).filter(|exe| exe.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Install WinRAR to create directories in RAR archives."))?;
    add_with_rar(&rar, archive, names, cancel, check_destination)
}

fn add_with_rar(
    rar: &Path,
    archive: &Path,
    names: &[super::AddItem],
    cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let archive = std::path::absolute(archive)?;
    let parent = archive.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let stage = tempfile::Builder::new().prefix(".mcommander-rar-").tempdir_in(parent)?;
    let input = stage.path().join("folders");
    std::fs::create_dir(&input)?;
    let staged_archive = stage.path().join("update.rar");
    let original = ArchiveIndex::open_builtin(&archive, Format::Rar, None)?;
    std::fs::copy(&archive, &staged_archive)?;

    for item in names {
        let path = safe_join(&input, &item.name).ok_or_else(|| io::Error::other("Unsafe folder name."))?;
        std::fs::create_dir_all(path)?;
    }
    let mut command = Command::new(rar);
    command.creation_flags(CREATE_NO_WINDOW.0).current_dir(&input)
        .args(["a", "-cfg-", "-r", "-p-", "-inul", "--"]).arg(&staged_archive)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for name in names {
        command.arg(Path::new(".").join(name.name.replace('/', "\\")));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = command.spawn()?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(format!("WinRAR could not update the temporary archive (exit {status}).")));
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    let updated = ArchiveIndex::open_builtin(&staged_archive, Format::Rar, None)?;
    verify(&updated, cancel)?;
    let entries: std::collections::HashMap<_, _> = updated.items.iter().map(|item| (item.path.as_str(), item)).collect();
    if original.items.iter().any(|old| !entries.get(old.path.as_str()).is_some_and(|new| {
        new.is_dir == old.is_dir && new.size == old.size && (old.is_dir || new.modified == old.modified)
    })) || names.iter().any(|name| !entries.get(name.name.as_str()).is_some_and(|item| item.is_dir)) {
        return Err(io::Error::other("The updated RAR does not contain all expected entries."));
    }
    if original.items.iter().filter(|item| !item.is_dir).count() != updated.items.iter().filter(|item| !item.is_dir).count() {
        return Err(io::Error::other("The updated RAR contains unexpected files."));
    }
    std::fs::File::options().write(true).open(&staged_archive)?.sync_all()?;
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    check_destination()?;
    crate::safe_output::replace(&staged_archive, &archive)
}

#[test]
#[ignore = "requires installed WinRAR in Program Files"]
fn archive_rar_folder_creation_preserves_existing_entries() {
    let folder = tempfile::tempdir().unwrap();
    let rar = std::env::var_os("MCOMMANDER_TEST_RAR_EXE").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("WinRAR").join("Rar.exe")
    });
    let archive = folder.path().join("fixture.rar");
    let file = folder.path().join("original.txt");
    std::fs::write(&file, b"preserve this").unwrap();
    let output = Command::new(&rar).creation_flags(CREATE_NO_WINDOW.0).current_dir(folder.path())
        .args(["a", "-cfg-", "fixture.rar", "original.txt"]).output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    let cancel = AtomicBool::new(false);
    let dirs = [super::AddItem { source: folder.path().into(), name: "новая папка/child".into() }];
    let original = std::fs::read(&archive).unwrap();
    let reject = add_with_rar(&rar, &archive, &dirs, &cancel, || Err(io::Error::other("Archive changed.")));
    assert!(reject.is_err());
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    add_with_rar(&rar, &archive, &dirs, &cancel, || Ok(())).unwrap();
    assert_eq!(super::test_archive(&archive).unwrap(), 1);
    let index = ArchiveIndex::open(&archive).unwrap();
    assert!(index.items.iter().any(|item| item.path == "новая папка/child" && item.is_dir));
    let recovered = folder.path().join("original-out.txt");
    super::extract_one(&index, "original.txt", &recovered).unwrap();
    assert_eq!(std::fs::read(recovered).unwrap(), b"preserve this");
}
