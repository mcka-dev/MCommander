use crate::{app::App, archive, dialogs::Dialog};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub(crate) struct Edit {
    packers: crate::plugins::packer::Packers,
    pub archive: PathBuf,
    pub inner: String,
    pub local: PathBuf,
    pub archive_stamp: Stamp,
    pub local_stamp: Stamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp(u64, SystemTime);

impl Stamp {
    pub fn read(path: &Path) -> io::Result<Self> {
        let m = path.metadata()?;
        Ok(Self(m.len(), m.modified()?))
    }
}

impl App {
    pub(crate) fn edit_archive_entry(&mut self, archive: PathBuf, inner: String, create: bool) {

        let result = (|| -> Result<Edit, String> {
            self.zips.packers.require_standard_names(&archive).map_err(|error| error.to_string())?;
            let archive_stamp = Stamp::read(&archive).map_err(|e| e.to_string())?;
            let index = self.zips.packers.open(&archive,None).map_err(|e| e.to_string())?;
            if !index.format.writable() && !self.zips.packers.writable(&archive) {
                return Err("This archive can only be read. Copy the file to a folder before editing it.".into());
            }
            let name = inner.rsplit('/').next().unwrap_or(&inner);
            let stage = tempfile::Builder::new().prefix("mc-archive-edit-").tempdir().map_err(|e| e.to_string())?;
            let local = archive::safe_join(stage.path(), name).ok_or("Invalid archive entry name")?;
            if create && !index.items.iter().any(|entry| entry.path == inner) {
                std::fs::File::create_new(&local).map_err(|e| e.to_string())?;
            } else {
                archive::extract_one(&index, &inner, &local).map_err(|e| e.to_string())?;
            }
            let local_stamp = Stamp::read(&local).map_err(|e| e.to_string())?;
            let editor = self.cfg.file_program(name, false);
            if editor.trim().is_empty() || editor.eq_ignore_ascii_case("none") {
                return Err("Configure an editor before editing archive files.".into());
            }
            crate::associations::launch(editor, &local).map_err(|e| e.to_string())?;
            let _ = stage.keep();
            Ok(Edit { packers:self.zips.packers.clone(), archive, inner, local, archive_stamp, local_stamp })
        })();
        match result {
            Ok(edit) => self.dialog = Some(Dialog::ArchiveEdit(edit)),
            Err(error) => self.error(error),
        }
    }
}

pub(crate) fn save_edit(edit: &Edit, cancel: &std::sync::atomic::AtomicBool) -> io::Result<()> {
    if Stamp::read(&edit.archive)? != edit.archive_stamp {
        return Err(io::Error::other(format!("The archive changed. Edited file remains at {}", edit.local.display())));
    }
    let add = archive::AddItem { source: edit.local.clone(), name: edit.inner.clone() };
    if edit.packers.handles(&edit.archive) {
        edit.packers.update(&edit.archive,&[add],None,Some(edit.archive_stamp),false,cancel)
    }else{archive::rebuild_checked(&edit.archive, &|name| name != edit.inner, &[add], &mut |_, _| true, cancel, || {
        if Stamp::read(&edit.archive)? != edit.archive_stamp {
            return Err(io::Error::other("The archive changed"));
        }
        Ok(())
    })}
        .map_err(|e| io::Error::other(format!("{e}. Edited file remains at {}", edit.local.display())))?;
    // A successful save is the only point where the working file is disposable.
    let _ = std::fs::remove_file(&edit.local);
    if let Some(dir) = edit.local.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn save_edit_replaces_one_member_and_keeps_work_when_archive_changed() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        for (name, data) in [("a.txt", b"one"), ("b.txt", b"two")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        drop(zip.finish().unwrap());
        let stage = tempfile::tempdir().unwrap();
        let local = stage.path().join("a.txt");
        std::fs::write(&local, b"edited").unwrap();
        let edit = Edit {
            packers:Default::default(),
            archive: archive.clone(), inner: "a.txt".into(), local: local.clone(),
            archive_stamp: Stamp::read(&archive).unwrap(), local_stamp: Stamp::read(&local).unwrap(),
        };
        let mut stale = edit.clone();
        stale.archive_stamp.0 = 0;
        assert!(save_edit(&stale, &AtomicBool::new(false)).is_err());
        assert!(local.is_file());
        save_edit(&edit, &AtomicBool::new(false)).unwrap();
        let index = archive::ArchiveIndex::open(&archive).unwrap();
        assert_eq!(index.items.len(), 2);
        for (name, bytes) in [("a.txt", &b"edited"[..]), ("b.txt", &b"two"[..])] {
            let out = dir.path().join(name);
            archive::extract_one(&index, name, &out).unwrap();
            assert_eq!(std::fs::read(out).unwrap(), bytes);
        }
    }
}
