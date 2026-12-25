//! One Shell operation per request. The file manager itself stays asInvoker.

use super::{pcwstr, wide_path};
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, E_INVALIDARG, ERROR_CANCELLED, HANDLE, HWND};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetDriveTypeW};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_CANCELLED, COPYENGINE_E_REQUIRES_ELEVATION,
    COPYENGINE_E_USER_CANCELLED, FILEOPERATION_FLAGS, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOCOPYSECURITYATTRIBS, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOFX_REQUIREELEVATION, FOFX_SHOWELEVATIONPROMPT, FileOperation,
    IFileOperation, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::{HRESULT, PCWSTR};

pub struct CopyItem {
    pub source: PathBuf,
    pub target: PathBuf,
}

#[derive(Clone, Copy)]
pub enum Action<'a> {
    CreateDir(&'a Path),
    Copy(&'a Path, &'a Path),
    SaveArchive(&'a Path, &'a Path),
    CopyBatch { archive: Option<&'a Path>, items: &'a [CopyItem] },
    Move(&'a Path, &'a Path),
    Delete(&'a Path, bool),
}

pub(super) fn local(path: &Path) -> bool {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else { return false };
    if parts.next() != Some(Component::RootDir)
        || path.file_name().is_none()
        || !parts.all(|c| {
            matches!(c, Component::Normal(name) if name.to_str().is_some_and(|s|
            !s.contains(['\0', ':', '*', '?']) && !s.ends_with(['.', ' '])))
        })
    {
        return false;
    }
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    matches!(
        unsafe { GetDriveTypeW(pcwstr(&root)) },
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
    )
}

pub(super) fn running_unelevated() -> bool {
    process_elevated() == Some(false)
}

pub(crate) fn process_elevated() -> Option<bool> {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut 0,
        );
        let _ = CloseHandle(token);
        result.ok().map(|()| elevation.TokenIsElevated != 0)
    }
}

impl Action<'_> {
    pub fn can_retry(self, error: &io::Error) -> bool {
        if error.kind() != io::ErrorKind::PermissionDenied || !running_unelevated() {
            return false;
        }
        match self {
            Self::CreateDir(p) | Self::Delete(p, _) => local(p),
            Self::SaveArchive(src, dst) => local(src) && local(dst) && crate::archive::is_archive_name(&dst.to_string_lossy()),
            Self::CopyBatch { items, .. } => !items.is_empty() && items.iter().all(|f| local(&f.source) && local(&f.target)),
            Self::Copy(src, dst) | Self::Move(src, dst) => local(src) && local(dst),
        }
    }

    pub fn description(self) -> String {
        match self {
            Self::CreateDir(p) => format!("Create folder:\n{}", p.display()),
            Self::Copy(a, b) => format!("Copy:\n{}\nTo:\n{}", a.display(), b.display()),
            Self::SaveArchive(_, dst) => format!("Save archive:\n{}", dst.display()),
            Self::CopyBatch { archive, items } => {
                let mut text = match archive {
                    Some(path) => format!("Extract from:\n{}\nTo:", path.display()),
                    None => "Copy:".to_string(),
                };
                for file in items.iter().take(8) {
                    text.push('\n');
                    if archive.is_none() {
                        text.push_str(&format!("{}\nTo: ", file.source.display()));
                    }
                    text.push_str(&file.target.to_string_lossy());
                }
                if items.len() > 8 {
                    text.push_str(&format!("\n... and {} more items", items.len() - 8));
                }
                text
            }
            Self::Move(a, b) => format!("Move or rename:\n{}\nTo:\n{}", a.display(), b.display()),
            Self::Delete(p, true) => format!("Move to the recycle bin:\n{}", p.display()),
            Self::Delete(p, false) => format!("Permanently delete:\n{}", p.display()),
        }
    }

    fn flags(self, approved: bool) -> FILEOPERATION_FLAGS {
        let mut flags = FOF_NO_CONNECTED_ELEMENTS | FOF_NOERRORUI | FOFX_EARLYFAILURE;
        if approved {
            flags |= FOFX_SHOWELEVATIONPROMPT | FOFX_REQUIREELEVATION;
        } else {
            flags |= FOF_SILENT;
        }
        if matches!(self, Self::SaveArchive(..) | Self::CopyBatch { archive: Some(_), .. }) {
            flags |= FOF_NOCOPYSECURITYATTRIBS;
        }
        // Never answer overwrite prompts automatically on a privileged retry.
        if let Self::Delete(_, recycle) = self {
            flags |= FOF_NOCONFIRMATION;
            if recycle {
                flags |= FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
            }
        }
        flags
    }

    /// The caller is a job thread. Release all Shell interfaces before leaving the STA.
    pub fn perform(self, owner: isize, approved: bool) -> io::Result<()> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(shell_error)?;
        let result = self.run(owner, approved);
        unsafe { CoUninitialize() };
        result.map_err(shell_error)
    }

    fn run(self, owner: isize, approved: bool) -> windows::core::Result<()> {
        if let Self::CreateDir(path) = self {
            // NewItem takes one leaf name and an existing parent.
            let mut missing = Vec::new();
            for dir in path.ancestors() {
                if dir.is_dir() {
                    break;
                }
                missing.push(dir);
            }
            for dir in missing.into_iter().rev() {
                Self::CreateDir(dir).one(owner, approved)?;
            }
            return Ok(());
        }
        self.one(owner, approved)
    }

    fn one(self, owner: isize, approved: bool) -> windows::core::Result<()> {
        fn item(path: &Path) -> windows::core::Result<IShellItem> {
            unsafe { SHCreateItemFromParsingName(pcwstr(&wide_path(path)), None) }
        }
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            if owner != 0 {
                op.SetOwnerWindow(HWND(owner as _))?;
            }
            op.SetOperationFlags(self.flags(approved))?;
            match self {
                Self::Delete(path, _) => op.DeleteItem(&item(path)?, None)?,
                Self::CopyBatch { items, .. } => {
                    for file in items {
                        let parent = file.target.parent().ok_or(E_INVALIDARG)?;
                        let name = wide_path(Path::new(file.target.file_name().ok_or(E_INVALIDARG)?));
                        op.CopyItem(&item(&file.source)?, &item(parent)?, pcwstr(&name), None)?;
                    }
                }
                Self::CreateDir(dst) | Self::Copy(_, dst) | Self::SaveArchive(_, dst) | Self::Move(_, dst) => {
                    let parent = dst.parent().ok_or(E_INVALIDARG)?;
                    let name = wide_path(Path::new(dst.file_name().ok_or(E_INVALIDARG)?));
                    let name = pcwstr(&name);
                    match self {
                        Self::CreateDir(_) => op.NewItem(&item(parent)?, FILE_ATTRIBUTE_DIRECTORY.0, name, PCWSTR::null(), None)?,
                        Self::Copy(src, _) | Self::SaveArchive(src, _) => op.CopyItem(&item(src)?, &item(parent)?, name, None)?,
                        Self::Move(src, _) if src.parent() == Some(parent) => op.RenameItem(&item(src)?, name, None)?,
                        Self::Move(src, _) => op.MoveItem(&item(src)?, &item(parent)?, name, None)?,
                        Self::Delete(..) | Self::CopyBatch { .. } => unreachable!(),
                    }
                }
            }
            let result = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted();
            result?;
            if aborted?.as_bool() {
                return Err(COPYENGINE_E_CANCELLED.into());
            }
            Ok(())
        }
    }
}

fn shell_error(error: windows::core::Error) -> io::Error {
    match error.code() {
        E_ACCESSDENIED | COPYENGINE_E_ACCESS_DENIED_SRC | COPYENGINE_E_ACCESS_DENIED_DEST | COPYENGINE_E_REQUIRES_ELEVATION => {
            io::Error::new(io::ErrorKind::PermissionDenied, error)
        }
        COPYENGINE_E_CANCELLED | COPYENGINE_E_USER_CANCELLED => io::ErrorKind::Interrupted.into(),
        code if code == HRESULT::from_win32(ERROR_CANCELLED.0) => io::ErrorKind::Interrupted.into(),
        _ => io::Error::other(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_operations_use_exact_unicode_paths() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("Новая папка").join("sub dir");
        Action::CreateDir(&dir).perform(0, false).unwrap();
        assert!(dir.is_dir());
        let source = temp.path().join("исходный файл.txt");
        std::fs::write(&source, b"sentinel").unwrap();
        let copy = dir.join("другое имя.txt");
        Action::Copy(&source, &copy).perform(0, false).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"sentinel");
        let renamed = dir.join("rename.txt");
        Action::Move(&copy, &renamed).perform(0, false).unwrap();
        assert!(!copy.exists());
        let moved = temp.path().join("move.txt");
        Action::Move(&renamed, &moved).perform(0, false).unwrap();
        assert!(!renamed.exists());
        assert_eq!(std::fs::read(&moved).unwrap(), b"sentinel");
        Action::Delete(&moved, false).perform(0, false).unwrap();
        assert!(!moved.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"sentinel");
    }

    #[test]
    fn shell_copies_only_the_selected_extracted_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("Пример.zip");
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dir.path().join("unrelated.txt"), b"unrelated").unwrap();
        let mut files = Vec::new();
        for name in ["Первый файл.txt", "second.bin"] {
            let source = dir.path().join(name);
            std::fs::write(&source, name.as_bytes()).unwrap();
            files.push(CopyItem { source, target: dest.join(name) });
        }
        let action = Action::CopyBatch { archive: Some(&archive), items: &files };
        assert!(action.flags(true).contains(FOFX_SHOWELEVATIONPROMPT));
        assert!(!action.flags(true).contains(FOF_NOCONFIRMATION));
        action.perform(0, false).unwrap();
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), files.len());
        for f in files {
            assert_eq!(std::fs::read(&f.target).unwrap(), std::fs::read(&f.source).unwrap());
        }
    }

    #[test]
    fn shell_saves_staged_archive_with_requested_name() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Файл.txt");
        std::fs::write(&src, b"payload").unwrap();
        let archive = dir.path().join("Проверка 1.zip");
        let (out, tmp) = crate::archive::temp_output(dir.path()).unwrap();
        let add = crate::archive::expand_sources(&[src], "").unwrap();
        crate::archive::write_pack(out, &archive, &add, &mut |_, _| true, &false.into()).unwrap();
        let action = Action::SaveArchive(&tmp, &archive);
        assert!(!action.flags(true).contains(FOF_NOCONFIRMATION));
        action.perform(0, false).unwrap();
        assert_eq!(std::fs::read(&archive).unwrap(), std::fs::read(&tmp).unwrap());
        assert_eq!(crate::archive::test_archive(&archive).unwrap(), 1);
    }

    #[test]
    fn only_approved_retries_enable_elevation_and_retain_delete_mode() {
        let path = Path::new(r"C:\test.txt");
        for recycle in [false, true] {
            let action = Action::Delete(path, recycle);
            for approved in [false, true] {
                let flags = action.flags(approved);
                assert_eq!(flags.contains(FOFX_SHOWELEVATIONPROMPT), approved);
                assert_eq!(flags.contains(FOFX_REQUIREELEVATION), approved);
                assert_eq!(flags.contains(FOFX_RECYCLEONDELETE), recycle);
                assert_eq!(flags.contains(FOF_WANTNUKEWARNING), recycle);
            }
        }
        assert!(!Action::Copy(path, path).flags(true).contains(FOF_NOCONFIRMATION));
    }

    #[test]
    fn denial_is_distinct_from_cancellation_or_an_invalid_target() {
        for code in [
            COPYENGINE_E_USER_CANCELLED,
            COPYENGINE_E_CANCELLED,
            HRESULT::from_win32(ERROR_CANCELLED.0),
        ] {
            assert_eq!(shell_error(code.into()).kind(), io::ErrorKind::Interrupted);
        }
        for code in [E_ACCESSDENIED, COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_REQUIRES_ELEVATION] {
            assert_eq!(shell_error(code.into()).kind(), io::ErrorKind::PermissionDenied);
        }
        for path in [
            r"\\host\share\dir",
            r"dir",
            r"C:\",
            r"C:\dir\..\other",
            r"\\.\C:\file",
            r"C:\a:b",
            r"C:\f.",
        ] {
            assert!(!local(Path::new(path)), "{path}");
        }
        assert!(!Action::CreateDir(Path::new(r"C:\test")).can_retry(&io::ErrorKind::AlreadyExists.into()));
    }
}
