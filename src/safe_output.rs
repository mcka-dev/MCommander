//! Publish completed files from the destination volume.

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

pub(crate) fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & crate::format::ATTR_REPARSE != 0
}

/// Keep the old contents in place until the rename. Restore read-only if it fails.
pub(crate) fn replace(source: &Path, target: &Path) -> io::Result<()> {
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
    let result = fs::rename(source, target);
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
