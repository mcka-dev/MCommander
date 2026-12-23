//! Collect denied archive outputs without elevating the archive reader.

use super::{Action, CopyItem};
use crate::archive;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::{TempDir, TempPath};

pub(crate) fn write_entry(
    input: &mut dyn Read, output: &mut dyn Write, buf: &mut [u8], size: u64,
    mut progress: impl FnMut(u64, usize) -> bool,
) -> io::Result<()> {
    let mut done = 0u64;
    loop {
        let n = input.read(buf)?;
        if n == 0 {
            break;
        }
        if n as u64 > size.saturating_sub(done) {
            return Err(io::Error::other("Archive entry is larger than its declared size"));
        }
        output.write_all(&buf[..n])?;
        done += n as u64;
        if !progress(done, n) {
            return Err(io::ErrorKind::Interrupted.into());
        }
    }
    if done != size {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete archive entry"));
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Extraction {
    // Each root is the first missing directory below an existing destination.
    roots: HashMap<PathBuf, TempDir>,
    directories: HashMap<PathBuf, PathBuf>,
    pub files: Vec<(TempPath, PathBuf)>,
    pub denied: Option<io::Error>,
}

impl Extraction {
    /// Return the staging directory only when the real directory cannot be created.
    pub fn directory(&mut self, target: &Path) -> io::Result<Option<PathBuf>> {
        let root = match target.ancestors().find(|p| self.roots.contains_key(*p)) {
            Some(root) => root,
            None => {
                if target.is_dir() {
                    return Ok(None);
                }
                match std::fs::create_dir_all(target) {
                    Ok(()) => return Ok(None),
                    Err(e) if Action::CreateDir(target).can_retry(&e) => {
                        self.denied.get_or_insert(e);
                    }
                    Err(e) => return Err(e),
                }
                let mut root = target;
                while let Some(parent) = root.parent() {
                    if parent.is_dir() {
                        break;
                    }
                    root = parent;
                }
                if root.parent().is_none() || root.try_exists()? {
                    return Err(io::Error::other(format!("Cannot create {}", target.display())));
                }
                self.roots.insert(root.to_owned(), tempfile::tempdir()?);
                root
            }
        };
        let base = self.roots[root].path();
        let staged = if target == root { base.to_owned() } else { base.join(target.strip_prefix(root).unwrap()) };
        if self.directories.contains_key(&staged) {
            return Ok(Some(staged));
        }
        std::fs::create_dir_all(&staged)?;
        for (dir, dest) in staged.ancestors().zip(target.ancestors()) {
            self.directories.insert(dir.to_owned(), dest.to_owned());
            if dir == base {
                break;
            }
        }
        Ok(Some(staged))
    }

    pub fn open(&mut self, target: &Path) -> io::Result<(File, TempPath, bool)> {
        let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if let Some(dir) = self.directory(parent)? {
            let path = dir.join(target.file_name().ok_or(io::ErrorKind::InvalidInput)?);
            let file = File::create_new(&path)?;
            return Ok((file, TempPath::try_from_path(path)?, false));
        }
        match archive::temp_output(parent) {
            Ok((out, temp)) => Ok((out, temp, true)),
            Err(e) if Action::Copy(&std::env::temp_dir(), target).can_retry(&e)
                && matches!(target.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound) =>
            {
                let (out, temp) = archive::temp_output(&std::env::temp_dir())?;
                self.denied.get_or_insert(e);
                Ok((out, temp, false))
            }
            Err(e) => Err(e),
        }
    }

    pub fn items(&self) -> Vec<CopyItem> {
        let mut items: Vec<_> = self.roots.iter().map(|(target, dir)| CopyItem {
            source: dir.path().to_owned(),
            target: target.clone(),
        }).collect();
        for (temp, target) in &self.files {
            if !target.ancestors().any(|p| self.roots.contains_key(p)) {
                items.push(CopyItem { source: temp.to_path_buf(), target: target.clone() });
            }
        }
        items
    }

    /// Only complete, newly staged subtrees may be submitted for recursive Shell copy.
    pub fn validate(&self) -> io::Result<()> {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let files: HashSet<&Path> = self.files.iter().map(|(temp, _)| temp.as_ref()).collect();
        for path in self.directories.keys().map(PathBuf::as_path).chain(files.iter().copied()) {
            let meta = std::fs::symlink_metadata(path)?;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || meta.is_dir() != self.directories.contains_key(path) {
                return Err(io::Error::other("Staged archive entry changed"));
            }
            if meta.is_dir() {
                for child in std::fs::read_dir(path)? {
                    let child = child?.path();
                    if !self.directories.contains_key(&child) && !files.contains(child.as_path()) {
                        return Err(io::Error::other("Unexpected entry in staged archive folder"));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn verify_directories(&self) -> io::Result<()> {
        for dest in self.directories.values() {
            if !dest.is_dir() {
                return Err(io::Error::other(format!("Missing extracted folder: {}", dest.display())));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_or_full_extraction_leaves_destination_untouched() {
        struct Full(File);
        impl Write for Full {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.0.write_all(&data[..1])?;
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> { self.0.flush() }
        }

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("keep.txt");
        std::fs::write(&target, b"original").unwrap();
        let mut batch = Extraction::default();
        for error in [io::ErrorKind::Interrupted, io::ErrorKind::StorageFull] {
            let (mut output, temp, local) = batch.open(&target).unwrap();
            assert!(local);
            let mut input = &b"new data"[..];
            let result = if error == io::ErrorKind::StorageFull {
                write_entry(&mut input, &mut Full(output), &mut [0; 2], 8, |_, _| true)
            } else {
                let result = write_entry(&mut input, &mut output, &mut [0; 2], 8, |_, _| false);
                drop(output);
                result
            };
            assert_eq!(result.unwrap_err().kind(), error);
            drop(temp);
            assert_eq!(std::fs::read(&target).unwrap(), b"original");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn one_shell_operation_restores_whole_branches_and_empty_dirs() {
        let dest = tempfile::tempdir().unwrap();
        let mut batch = Extraction::default();
        let root = dest.path().join("Новая папка");
        batch.roots.insert(root.clone(), tempfile::tempdir().unwrap());
        let empty = root.join("a/b/empty");
        batch.directory(&empty).unwrap();
        for rel in ["a/b/test.txt", "a/file.txt", "c/данные.txt"] {
            let target = root.join(rel);
            let (mut out, temp, local) = batch.open(&target).unwrap();
            assert!(!local);
            out.write_all(rel.as_bytes()).unwrap();
            batch.files.push((temp, target));
        }
        let items = batch.items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].target, root);
        batch.validate().unwrap();
        let action = Action::CopyBatch { archive: Some(Path::new("test.zip")), items: &items };
        action.perform(0, false).unwrap();
        batch.verify_directories().unwrap();
        assert!(empty.is_dir());
        for (temp, target) in &batch.files {
            assert_eq!(std::fs::read(temp).unwrap(), std::fs::read(target).unwrap());
        }
        std::fs::write(items[0].source.join("extra.txt"), b"unexpected").unwrap();
        assert!(batch.validate().is_err());
    }
}
