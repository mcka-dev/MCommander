//! RAR folder creation through the configured external packer profile.

use super::{AddItem, Format, PackSettings, external};
use crate::archive_edit::Stamp;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub(crate) fn add_directories(
    profiles: &external::Profiles,
    archive: &Path,
    names: &[AddItem],
    stamp: Stamp,
    cancel: &AtomicBool,
    check_destination: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let program = profiles.program(Format::Rar)?;
    external::update_checked(
        &program,
        archive,
        names,
        Some(stamp),
        &PackSettings::default(),
        cancel,
        check_destination,
    )
}

#[test]
#[ignore = "requires installed WinRAR in Program Files"]
fn archive_rar_folder_creation_preserves_existing_entries() {
    use super::ArchiveIndex;
    use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    let folder = tempfile::tempdir().unwrap();
    let rar = std::env::var_os("MCOMMANDER_TEST_RAR_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
                .join("WinRAR")
                .join("Rar.exe")
        });
    let archive = folder.path().join("fixture.rar");
    let file = folder.path().join("original.txt");
    std::fs::write(&file, b"preserve this").unwrap();
    let output = Command::new(&rar)
        .creation_flags(CREATE_NO_WINDOW.0)
        .current_dir(folder.path())
        .args(["a", "-cfg-", "fixture.rar", "original.txt"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let cancel = AtomicBool::new(false);
    let dirs = [super::AddItem {
        source: folder.path().into(),
        name: "новая папка/child".into(),
    }];
    let original = std::fs::read(&archive).unwrap();
    let profiles = external::Profiles {
        rar: rar.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let stamp = Stamp::read(&archive).unwrap();
    let reject = add_directories(&profiles, &archive, &dirs, stamp, &cancel, || {
        Err(io::Error::other("Archive changed."))
    });
    assert!(reject.is_err());
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    add_directories(&profiles, &archive, &dirs, stamp, &cancel, || Ok(())).unwrap();
    assert_eq!(super::test_archive(&archive).unwrap(), 1);
    let index = ArchiveIndex::open(&archive).unwrap();
    assert!(
        index
            .items
            .iter()
            .any(|item| item.path == "новая папка/child" && item.is_dir)
    );
    let recovered = folder.path().join("original-out.txt");
    super::extract_one(&index, "original.txt", &recovered).unwrap();
    assert_eq!(std::fs::read(recovered).unwrap(), b"preserve this");
}
