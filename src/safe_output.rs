//! Publish completed files from the destination volume.

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

pub(crate) fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & crate::format::ATTR_REPARSE != 0
}

pub(crate) fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;
    let (source, target) = (crate::win::wide_path(source), crate::win::wide_path(target));
    unsafe { MoveFileExW(PCWSTR(source.as_ptr()), PCWSTR(target.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|error| io::Error::from_raw_os_error((error.code().0 & 0xFFFF) as i32))
}

/// Keep the old contents in place until the rename. Restore read-only if it fails.
pub(crate) fn replace(source: &Path, target: &Path) -> io::Result<()> {
    replace_with(target, || fs::rename(source, target))
}

pub(crate) fn replace_with(target: &Path, rename: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let restore = match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_dir() => return Err(io::ErrorKind::IsADirectory.into()),
        Ok(meta) if !is_reparse(&meta) && meta.permissions().readonly() => {
            let original = meta.permissions();
            let mut writable = original.clone();
            writable.set_readonly(false);
            fs::set_permissions(target, writable)?;
            Some(original)
        }
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let result = rename();
    if let (Err(error), Some(original)) = (&result, restore) {
        fs::set_permissions(target, original).map_err(|restore| {
            io::Error::other(format!(
                "{error}. Cannot restore attributes of {}: {restore}",
                target.display()
            ))
        })?;
    }
    result
}
