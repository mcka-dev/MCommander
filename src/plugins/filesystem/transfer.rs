use super::{Execution, Session, cancelled};
use crate::vfs::{FileEntry, Location};
use std::{io, os::windows::fs::OpenOptionsExt, path::PathBuf, sync::Arc};

pub struct Transfer {
    pub(crate) source: Location,
    pub(crate) target: Location,
    pub(crate) entries: Vec<FileEntry>,
    pub(crate) moving: bool,
    pub(crate) ignore: Arc<crate::ignore_list::IgnoreList>,
}

impl Transfer {
    pub(crate) fn module(&self) -> Option<Arc<PathBuf>> {
        match (&self.source, &self.target) {
            (Location::Wfx { module: left, .. }, Location::Wfx { module: right, .. }) if left != right => None,
            (Location::Wfx { module, .. }, Location::Wfx { .. }) => Some(module.clone()),
            (Location::Wfx { module, .. }, target) if target.fs_path().is_some() => Some(module.clone()),
            (source, Location::Wfx { module, .. }) if source.fs_path().is_some() => Some(module.clone()),
            _ => None,
        }
    }

    pub(crate) fn run(self, session: &Session) -> io::Result<Execution> {
        let Self { source, target, entries, moving, ignore } = self;
        if source == target { return Err(io::Error::other("Choose a different destination.")); }
        let within_plugin = matches!((&source, &target), (Location::Wfx { .. }, Location::Wfx { .. }));
        if !within_plugin && (moving || entries.iter().any(FileEntry::is_link)) {
            return Err(io::Error::other("Use Copy for files and directories between WFX and a local folder."));
        }
        for entry in entries {
            if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
            let name = &entry.name;
            let result = match (&source, &target) {
                (Location::Wfx { dir: from, .. }, Location::Wfx { dir: to, .. }) => {
                    if to.to_lowercase().starts_with(&format!("{from}{name}\\").to_lowercase()) {
                        return Err(io::Error::other("Cannot transfer a folder into itself."));
                    }
                    session.rename(&format!("{from}{name}"), &format!("{to}{name}"), &entry, moving)
                }
                (Location::Wfx { dir, module, .. }, target) if target.fs_path().is_some() => {
                    let target = target.fs_path().unwrap();
                    let stage = tempfile::Builder::new().prefix("mc-wfx-").tempdir_in(target)?;
                    let local = crate::archive::safe_join(stage.path(), name).ok_or(io::ErrorKind::InvalidInput)?;
                    let final_path = crate::archive::safe_join(target, name).ok_or(io::ErrorKind::InvalidInput)?;
                    if final_path.symlink_metadata().is_ok() { return Err(io::ErrorKind::AlreadyExists.into()); }
                    let remote = format!("{dir}{name}");
                    let plugin = module.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
                    download(session, plugin, &ignore, remote, &entry, local.clone(), 0)?;
                    if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
                    crate::safe_output::move_new(&local, &final_path)?;
                    Ok(())
                }
                (source, Location::Wfx { dir, module, .. }) if source.fs_path().is_some() => {
                    let source = source.child_path(&entry).ok_or(io::ErrorKind::NotFound)?;
                    let plugin = module.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
                    upload(session, plugin, &ignore, &source, &format!("{dir}{name}"), 0)
                }
                _ => Err(io::ErrorKind::Unsupported.into()),
            };
            result.map_err(|error| io::Error::new(error.kind(), format!("{name}: {error}")))?;
        }
        if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
        Ok(Execution::RefreshBoth)
    }
}

fn check_depth(depth: usize) -> io::Result<()> {
    if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
    if depth > 128 { return Err(io::Error::other("The WFX directory nesting limit was exceeded.")); }
    Ok(())
}

fn download(session: &Session, plugin: &str, ignore: &crate::ignore_list::IgnoreList, remote: String,
    entry: &FileEntry, local: PathBuf, depth: usize,
) -> io::Result<()> {
    check_depth(depth)?;
    if entry.is_link() { return Err(io::Error::other("A WFX link cannot be copied to a local folder.")); }
    if !entry.is_dir {
        session.fetch(&remote, entry, &local)?;
        if local.metadata()?.len() != entry.size {
            return Err(io::Error::other("The downloaded file size does not match the listing."));
        }
        return Ok(());
    }
    std::fs::create_dir(&local)?;
    let remote = format!("{remote}\\");
    for child in super::list_session(session, plugin, &remote, ignore)? {
        let path = crate::archive::safe_join(&local, &child.name).ok_or(io::ErrorKind::InvalidInput)?;
        download(session, plugin, ignore, format!("{remote}{}", child.name), &child, path, depth + 1)?;
    }
    Ok(())
}

fn upload(session: &Session, plugin: &str, ignore: &crate::ignore_list::IgnoreList, local: &std::path::Path,
    remote: &str, depth: usize,
) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    check_depth(depth)?;
    let file = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(local)?;
    let metadata = file.metadata()?;
    if ignore.hides(local, metadata.is_dir()) || ignore.hides_plugin(plugin, remote, metadata.is_dir()) {
        return Ok(());
    }
    if crate::safe_output::is_reparse(&metadata) {
        return Err(io::Error::other("A local link cannot be copied to a WFX folder."));
    }
    if metadata.is_file() {
        return session.put(local, remote);
    }
    if !metadata.is_dir() { return Err(io::ErrorKind::InvalidInput.into()); }
    session.mkdir(remote)?;
    for child in std::fs::read_dir(local)? {
        let child = child?;
        let name = child.file_name();
        let name = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        upload(session, plugin, ignore, &child.path(), &format!("{remote}\\{name}"), depth + 1)?;
    }
    Ok(())
}

#[test]
fn wfx_download_does_not_replace_an_existing_local_file() {
    use crate::plugins::{Kind, Plugin, filesystem::Runtime, tests::build_fixture};

    let fixture = tempfile::tempdir().unwrap();
    let module = fixture.path().join("Transfer.wfx64");
    std::fs::copy(build_fixture(fixture.path()), &module).unwrap();
    let plugin = Plugin { path: module.clone(), kind: Kind::FileSystem, enabled: true };
    let runtime = Runtime::default();
    let config = fixture.path().join("mcommander.ini");
    let target = tempfile::tempdir().unwrap();
    let dir = target.path().to_owned();
    runtime.run(plugin, config, None, move |session| {
        let rows = super::list_session(session, "Transfer", "\\", &Default::default())?;
        let copy = |entry: FileEntry| Transfer {
            source: Location::Wfx { module: Arc::new(module.clone()), title: Arc::from("Transfer"), dir: "\\".into() },
            target: Location::fs(&dir), entries: vec![entry], moving: false, ignore: Arc::default(),
        }.run(session);
        let entry = rows.iter().find(|row| row.name == "данные.txt").unwrap();
        let local = dir.join(&entry.name);
        std::fs::write(&local, b"preserve")?;
        assert!(matches!(copy(entry.clone()), Err(error) if error.kind() == io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&local)?, b"preserve");
        std::fs::remove_file(&local)?;
        assert!(matches!(copy(entry.clone()), Ok(Execution::RefreshBoth)));
        assert_eq!(std::fs::read(&local)?, b"fixture");
        let folder = rows.into_iter().find(|row| row.name == "cache").unwrap();
        assert!(matches!(copy(folder), Ok(Execution::RefreshBoth)));
        assert_eq!(std::fs::read(dir.join("cache").join("вложенный.txt"))?, b"fixture");
        let upload_dir = dir.join("New connection");
        std::fs::create_dir(&upload_dir)?;
        std::fs::write(upload_dir.join("received.txt"), b"upload")?;
        let mut entry = FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY);
        entry.name = "New connection".into();
        entry.is_parent = false;
        Transfer {
            source: Location::fs(&dir),
            target: Location::Wfx { module: Arc::new(module), title: Arc::from("Transfer"), dir: "\\".into() },
            entries: vec![entry], moving: false, ignore: Arc::default(),
        }.run(session)?;
        assert_eq!(std::fs::read(upload_dir.join("received.txt"))?, b"upload");
        Ok(())
    }).unwrap();
}
