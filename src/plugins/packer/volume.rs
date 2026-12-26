use crate::archive;
use crate::archive_edit::Stamp;
use crate::safe_output::{is_reparse, move_new};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    External,
    Single,
    Write,
    Check,
}

pub(super) fn alias(path: &Path) -> Option<PathBuf> {
    let (_, ext) = path.extension()?.to_str()?.rsplit_once('_')?;
    let alternate = path.with_extension(ext);
    alternate
        .to_str()
        .is_some_and(archive::is_archive_name)
        .then_some(alternate)
}

pub(super) fn numbered(path: &Path) -> Option<(&OsStr, usize)> {
    let suffix = path.extension()?.to_str()?;
    if suffix.len() < 3
        || !suffix.bytes().all(|byte| byte.is_ascii_digit())
        || suffix.len() > 3 && suffix.starts_with('0')
    {
        return None;
    }
    let number: usize = suffix.parse().ok()?;
    (number != 0).then_some((path.file_stem()?, number))
}

pub(super) fn first(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(".001");
    path.with_file_name(name)
}

fn belongs(base: &OsStr, requested: &Path, alternate: Option<&Path>) -> bool {
    [Some(requested), alternate]
        .into_iter()
        .flatten()
        .any(|path| {
            path.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(base))
        })
}

pub(super) fn answer(access: Access, requested: &Path, hint: &Path) -> Option<PathBuf> {
    let folder = requested.parent()?;
    let name = Path::new(hint.file_name()?);
    if hint != name && (!hint.is_absolute() || hint.parent()? != folder) {
        return None;
    }
    let (base, index) = numbered(name)?;
    let path = folder.join(name);
    if access == Access::Write {
        let alternate = alias(requested);
        if !belongs(base, requested, alternate.as_deref()) {
            return None;
        }
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(path),
            Ok(meta) if regular_volume(&meta) => {
                // During packing the SDK can pass the current volume, rather than a next name.
                let mut next = base.to_os_string();
                next.push(format!(".{:03}", index.checked_add(1)?));
                let next = folder.join(next);
                matches!(next.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
                    .then_some(next)
            }
            _ => None,
        }
    } else {
        let (first_base, _) = numbered(requested)?;
        (first_base.eq_ignore_ascii_case(base)
            && path
                .symlink_metadata()
                .is_ok_and(|meta| regular_volume(&meta)))
        .then_some(path)
    }
}

fn regular_volume(meta: &Metadata) -> bool {
    meta.is_file() && !is_reparse(meta) && meta.len() != 0
}

#[derive(PartialEq, Eq)]
pub(super) struct Set(Vec<(usize, PathBuf, Stamp)>);

impl Set {
    pub(super) fn collect(requested: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        let folder = requested.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let metadata = folder.symlink_metadata()?;
        if !metadata.is_dir() || is_reparse(&metadata) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let alternate = alias(requested);
        let mut parts = Vec::new();
        for item in folder.read_dir()? {
            running(cancel)?;
            let path = item?.path();
            let Some((base, number)) = numbered(&path) else {
                return Err(io::Error::other(
                    "The packer must create numbered volumes starting at .001.",
                ));
            };
            if !belongs(base, requested, alternate.as_deref())
                || !regular_volume(&path.symlink_metadata()?)
            {
                return Err(io::Error::other(
                    "The packer produced a file outside the requested volume set.",
                ));
            }
            let stamp = Stamp::read(&path)?;
            parts.push((number, path, stamp));
        }
        parts.sort_unstable_by_key(|(index, ..)| *index);
        if parts.len() < 2 {
            return Err(io::Error::other(
                "The packer must create at least two volumes. Set the volume size in the packer.",
            ));
        }
        let base = numbered(&parts[0].1).unwrap().0;
        for (index, (number, path, _)) in parts.iter().enumerate() {
            if *number != index + 1 || !numbered(path).unwrap().0.eq_ignore_ascii_case(base) {
                return Err(io::Error::other(
                    "The numbered WCX volume set is incomplete or contains mixed names.",
                ));
            }
        }
        Ok(Self(parts))
    }

    pub(super) fn primary(&self) -> &Path {
        &self.0[0].1
    }

    pub(super) fn publish(
        self,
        requested: &Path,
        target: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        self.flush(requested, cancel)?;
        running(cancel)?;
        // A single same-volume rename publishes the complete set without replacing anything.
        move_new(requested.parent().unwrap(), target)
    }

    pub(super) fn into_parts(
        self,
        requested: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<Vec<(usize, PathBuf, Stamp)>> {
        self.flush(requested, cancel)?;
        Ok(self.0)
    }

    fn flush(&self, requested: &Path, cancel: &AtomicBool) -> io::Result<()> {
        for (_, part, _) in &self.0 {
            running(cancel)?;
            let file = File::options()
                .write(true)
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(part)
                .map_err(|error| {
                    io::Error::new(error.kind(), format!("{}: {error}", part.display()))
                })?;
            if !regular_volume(&file.metadata()?) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            file.sync_all().map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", part.display()))
            })?;
        }
        if &Self::collect(requested, cancel)? != self {
            return Err(io::Error::other(
                "The volume set changed after verification.",
            ));
        }
        Ok(())
    }
}

fn running(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}
