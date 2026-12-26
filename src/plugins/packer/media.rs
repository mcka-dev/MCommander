use super::{volume, write::fingerprint};
use crate::{archive_edit::Stamp, safe_output};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ,
};

#[derive(Clone, Debug)]
pub(crate) struct VolumePrompt {
    pub number: usize,
    pub total: usize,
    pub suggested: PathBuf,
    pub error: Option<String>,
}

pub(super) type ChooseFolder<'a> = dyn FnMut(VolumePrompt) -> io::Result<PathBuf> + 'a;

pub(super) struct Destinations<'a> {
    pub choose: &'a mut ChooseFolder<'a>,
    pub written: &'a mut usize,
}

pub(super) fn publish(
    set: volume::Set,
    staged_archive: &Path,
    first_folder: &Path,
    cancel: &AtomicBool,
    destinations: Destinations<'_>,
) -> io::Result<PathBuf> {
    let parts = set.into_parts(staged_archive, cancel)?;
    let total = parts.len();
    let mut folder = first_folder.to_owned();
    let mut first = None;
    for (number, source, stamp) in parts {
        let name = source.file_name().unwrap();
        let mut failure = None;
        loop {
            check(cancel)?;
            folder = (destinations.choose)(VolumePrompt {
                number,
                total,
                suggested: folder.join(name),
                error: failure.take(),
            })?;
            check(cancel)?;
            if !folder.is_absolute() {
                return Err(io::Error::other(
                    "Choose an absolute path for the volume folder.",
                ));
            }
            let target = folder.join(name);
            match write_volume(&source, stamp, &target, cancel) {
                Ok(()) => {
                    if number == 1 {
                        first = Some(target);
                    }
                    *destinations.written += 1;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                Err(error) => failure = Some(format!("{}: {error}", target.display())),
            }
        }
    }
    first.ok_or(io::ErrorKind::InvalidData.into())
}

fn write_volume(source: &Path, stamp: Stamp, target: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let folder = target
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    let target = folder.join(name);
    check_new(&target)?;
    let mut input = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(source)?;
    if safe_output::is_reparse(&input.metadata()?) || Stamp::read(source)? != stamp {
        return Err(io::Error::other(
            "The staged volume changed after verification.",
        ));
    }
    let mut pending = Pending::new(&folder)?;
    let mut hash = blake3::Hasher::new();
    let mut block = [0; 65536];
    loop {
        check(cancel)?;
        let read = input.read(&mut block)?;
        if read == 0 {
            break;
        }
        let bytes = &block[..read];
        pending.file.write_all(bytes)?;
        hash.update(bytes);
    }
    pending.file.sync_all()?;
    pending.file.rewind()?;
    if fingerprint(&mut pending.file, cancel)? != hash.finalize() {
        return Err(io::Error::other(
            "The saved volume differs from the verified volume.",
        ));
    }
    check(cancel)?;
    pending.commit(&target)
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn check_new(target: &Path) -> io::Result<()> {
    match target.symlink_metadata() {
        Ok(_) => Err(conflict()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "The volume already exists.")
}

struct Pending {
    file: File,
    published: bool,
}

impl Pending {
    fn new(folder: &Path) -> io::Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("mc-wcx-part-")
            .disable_cleanup(true)
            .make_in(folder, |path| {
                File::options()
                    .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0)
                    .share_mode(FILE_SHARE_READ.0)
                    .create_new(true)
                    .write(true)
                    .open(path)
            })?;
        Ok(Self {
            file: temporary.into_file(),
            published: false,
        })
    }

    fn commit(mut self, target: &Path) -> io::Result<()> {
        safe_output::rename_open(&self.file, target, false).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                conflict()
            } else {
                error
            }
        })?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.published {
            // The drive letter may now point to a different medium. Delete only our open file.
            let _ = safe_output::remove_open(&self.file);
        }
    }
}

#[cfg(test)]
#[test]
fn wcx_media_late_conflict_does_not_replace_the_new_destination() -> io::Result<()> {
    let folder = tempfile::tempdir()?;
    let target = folder.path().join("archive.7z.002");
    let mut pending = Pending::new(folder.path())?;
    pending.file.write_all(b"new part")?;
    pending.file.sync_all()?;
    std::fs::write(&target, b"concurrent data")?;
    assert_eq!(
        pending.commit(&target).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(target)?, b"concurrent data");
    assert_eq!(folder.path().read_dir()?.count(), 1);
    Ok(())
}
