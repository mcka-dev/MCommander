use super::{Execution, Session, cancelled};
use crate::{mask::MaskSet, ops::OverwriteMode, vfs::{FileEntry, Location}};
use std::{io, os::windows::fs::{MetadataExt, OpenOptionsExt}, path::{Path, PathBuf}, sync::Arc};

#[derive(Clone, Default)]
pub(crate) struct TransferOptions {
    pub overwrite: Option<OverwriteMode>,
    pub overwrite_protected: bool,
    pub skip_unreadable: bool,
    pub verify: bool,
    pub filter: Option<MaskSet>,
    pub mask: Option<String>,
    pub background: Option<u8>,
    pub selected_targets: bool,
    pub relative: bool,
    pub additional_targets: Vec<Location>,
}

enum Collision {
    Write,
    Skip,
    RenameIncoming,
    RenameExisting,
}

impl TransferOptions {
    fn collision(&self, session: &Session, source: &FileEntry, size: u64,
        modified: Option<std::time::SystemTime>, attrs: u32, target: &str,
    ) -> io::Result<Collision> {
        use OverwriteMode as Mode;
        let age = source.modified.zip(modified).map(|(from, to)| from.cmp(&to));
        let write_if = |allowed| if allowed { Collision::Write } else { Collision::Skip };
        let result = match self.overwrite.unwrap_or_default() {
            Mode::Ask | Mode::KeepQueueChoice => write_if(session.confirm_transfer(format!("Replace {target}?"))?),
            Mode::Replace => Collision::Write,
            Mode::Skip => Collision::Skip,
            Mode::Older => write_if(age.is_some_and(|age| age.is_gt())),
            Mode::OlderOrEqual => write_if(age.is_some_and(|age| age.is_ge())),
            Mode::Larger => write_if(source.size > size),
            Mode::Smaller => write_if(source.size < size),
            Mode::RenameCopied => Collision::RenameIncoming,
            Mode::RenameTarget => Collision::RenameExisting,
            Mode::RenameOlder if age.is_some_and(|age| age.is_gt()) => Collision::RenameExisting,
            Mode::RenameOlder => Collision::Skip,
        };
        use crate::format::{ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
        if matches!(result, Collision::Write | Collision::RenameExisting)
            && !self.overwrite_protected && attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM) != 0
            && !session.confirm_transfer(format!("Change the protected file {target}?"))?
        {
            Ok(Collision::Skip)
        } else {
            Ok(result)
        }
    }

    fn excludes(&self, entry: &FileEntry) -> bool {
        self.filter.as_ref().is_some_and(|filter| !filter.matches(&entry.name, entry.is_dir))
    }
}

pub struct Transfer {
    pub(crate) source: Location,
    pub(crate) target: Location,
    pub(crate) entries: Vec<FileEntry>,
    pub(crate) moving: bool,
    pub(crate) ignore: Arc<crate::ignore_list::IgnoreList>,
    pub(crate) options: TransferOptions,
}

impl Transfer {
    pub(crate) fn module(&self) -> Option<Arc<PathBuf>> {
        match (&self.source, &self.target) {
            (Location::Wfx { module: left, .. }, Location::Wfx { module: right, .. }) if left != right => {
                None
            }
            (Location::Wfx { module, .. }, Location::Wfx { .. }) => Some(module.clone()),
            (Location::Wfx { module, .. }, target) if target.fs_path().is_some() => Some(module.clone()),
            (source, Location::Wfx { module, .. }) if source.fs_path().is_some() => Some(module.clone()),
            _ => None,
        }
    }

    pub(crate) fn background_mode(&self, flags: i32) -> Option<bool> {
        let bit = match (&self.source, &self.target) {
            (Location::Wfx { .. }, loc) if loc.fs_path().is_some() => 1,
            (loc, Location::Wfx { .. }) if loc.fs_path().is_some() => 2,
            _ => return None,
        };
        (flags & bit != 0).then_some(flags & 4 == 0)
    }

    pub(crate) fn start(self, session: &Session, background: bool) -> io::Result<Execution> {
        if background && self.background_mode(session.info.background).is_some() {
            let module = self.module().ok_or(io::ErrorKind::Unsupported)?;
            let plugin =
                crate::plugins::Plugin::new((*module).clone(), crate::plugins::Kind::FileSystem, true);
            return session.background(plugin, self);
        }
        self.run(session)
    }

    pub(crate) fn run(mut self, session: &Session) -> io::Result<Execution> {
        let targets = std::mem::take(&mut self.options.additional_targets);
        if targets.is_empty() {
            return self.run_target(session);
        }
        let mut skipped = false;
        for target in std::iter::once(self.target.clone()).chain(targets) {
            let transfer = Self {
                target, source: self.source.clone(), entries: self.entries.clone(),
                moving: false, ignore: self.ignore.clone(), options: self.options.clone(),
            };
            skipped |= matches!(transfer.run_target(session)?, Execution::TransferSkipped);
        }
        Ok(if skipped { Execution::TransferSkipped } else { Execution::RefreshBoth })
    }

    fn run_target(self, session: &Session) -> io::Result<Execution> {
        let Self {
            source,
            target,
            entries,
            moving,
            ignore,
            options,
        } = self;
        if source == target && options.mask.is_none() {
            return Err(io::Error::other("Choose a different destination."));
        }
        let within_plugin = matches!((&source, &target), (Location::Wfx { .. }, Location::Wfx { .. }));
        if !within_plugin && entries.iter().any(FileEntry::is_link) {
            return Err(io::Error::other(
                "Cannot transfer links between WFX and a local folder.",
            ));
        }
        let _batch = if session.background || entries.len() > 1 || entries.iter().any(|e| e.is_dir) {
            match (&source, &target) {
                (Location::Wfx { dir, .. }, Location::Wfx { .. }) => session.status(dir, 7),
                (Location::Wfx { dir, .. }, _) => {
                    session.status(dir, if session.background { 19 } else { 3 })
                }
                (_, Location::Wfx { dir, .. }) => {
                    session.status(dir, if session.background { 20 } else { 5 })
                }
                _ => None,
            }
        } else {
            None
        };
        let mut skipped = false;
        for entry in entries {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let name = &entry.name;
            if options.excludes(&entry) {
                skipped = true;
                continue;
            }
            if moving && entry.is_dir && (options.filter.is_some() || options.skip_unreadable) {
                return Err(io::Error::other("Filtered WFX folder moves require selecting individual files."));
            }
            let target_name = match &options.mask {
                Some(mask) if !entry.is_dir => crate::mask::apply_rename_mask(mask, name),
                _ => name.clone(),
            };
            if !crate::vfs::valid_file_name(&target_name) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let result = match (&source, &target) {
                (Location::Wfx { dir: from, module, .. }, Location::Wfx { dir: to, .. }) => {
                    if to
                        .to_lowercase()
                        .starts_with(&format!("{from}{name}\\").to_lowercase())
                    {
                        return Err(io::Error::other("Cannot transfer a folder into itself."));
                    }
                    let from = format!("{from}{name}");
                    let to = format!("{to}{target_name}");
                    if from.eq_ignore_ascii_case(&to) {
                        return Err(io::Error::other("Choose a different destination."));
                    }
                    if entry.is_dir || options.overwrite.is_none() && !options.verify && !options.skip_unreadable {
                        session.rename(&from, &to, &entry, moving)
                    } else {
                        let plugin = module.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
                        let written = write_plugin_file(session, plugin, &to, &entry, &options, |target| {
                            session.rename(&from, target, &entry, false)?;
                            if moving || options.verify {
                                let stage = tempfile::tempdir()?;
                                let data = stage.path().join("source");
                                session.fetch(&from, &entry, &data)?;
                                verify_remote(session, target, &entry, &data)?;
                            }
                            Ok(())
                        })?;
                        skipped |= !written;
                        if moving && written { check_depth(0)?; session.delete(&from, false)?; }
                        Ok(())
                    }
                }
                (Location::Wfx { dir, module, .. }, target) if target.fs_path().is_some() => {
                    let target = target.fs_path().unwrap();
                    if options.selected_targets && !target.canonicalize().is_ok_and(|path| crate::vfs::normalize_dir(&path) == target) {
                        return Err(io::Error::other("The selected WFX destination folder changed."));
                    }
                    let stage = tempfile::Builder::new().prefix("mc-wfx-").tempdir_in(target)?;
                    let local =
                        crate::archive::safe_join(stage.path(), name).ok_or(io::ErrorKind::InvalidInput)?;
                    let mut final_path = target.join(target_name);
                    let mut existing = None;
                    match final_path.symlink_metadata() {
                        Ok(meta) if options.overwrite.is_some() && meta.is_file() && !entry.is_dir
                            && !crate::safe_output::is_reparse(&meta) => {
                            let choice = options.collision(session, &entry, meta.len(), meta.modified().ok(),
                                meta.file_attributes(), &final_path.display().to_string())?;
                            match choice {
                                Collision::Skip => { skipped = true; continue; }
                                Collision::RenameIncoming => final_path = crate::ops::unique_name(&final_path),
                                Collision::Write | Collision::RenameExisting => existing = Some((meta, choice)),
                            }
                        }
                        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                    let remote = format!("{dir}{name}");
                    let plugin = module
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or_default();
                    let mut remove = moving.then(Vec::new);
                    let mut omitted = false;
                    download(
                        session,
                        plugin,
                        &ignore,
                        remote,
                        &entry,
                        local.clone(),
                        0,
                        &mut remove,
                        &options,
                        &mut omitted,
                    )?;
                    skipped |= omitted;
                    if !local.exists() { continue; }
                    if cancelled() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    publish_local(&local, &final_path, existing)?;
                    if let Some(remove) = remove {
                        for (remote, downloaded, entry) in remove {
                            check_depth(0)?;
                            let out =
                                final_path.join(downloaded.strip_prefix(&local).map_err(io::Error::other)?);
                            let out = if downloaded == local { &final_path } else { &out };
                            if !entry.is_dir {
                                verify_remote(session, &remote, &entry, out)?;
                            }
                            check_depth(0)?;
                            session.delete(&remote, entry.is_dir)?;
                        }
                    }
                    Ok(())
                }
                (source, Location::Wfx { dir, module, .. }) if source.fs_path().is_some() => {
                    let local = source.child_path(&entry).ok_or(io::ErrorKind::NotFound)?;
                    let plugin = module
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or_default();
                    let mut remove = moving.then(Vec::new);
                    let base = if options.relative && entry.full_path.is_some() {
                        let relative = local.strip_prefix(source.fs_path().unwrap()).map_err(io::Error::other)?;
                        let mut base = dir.clone();
                        for item in relative.parent().into_iter().flat_map(Path::components) {
                            let name = item.as_os_str().to_str().filter(|name| crate::vfs::valid_file_name(name))
                                .ok_or(io::ErrorKind::InvalidInput)?;
                            let listing = super::list_session(session, plugin, &base, &Default::default())?;
                            base.push_str(name);
                            if !listing.iter().any(|entry| entry.is_dir && !entry.is_link() && entry.name == name) {
                                session.mkdir(&base)?;
                            }
                            base.push('\\');
                        }
                        base
                    } else { dir.clone() };
                    upload(
                        session,
                        plugin,
                        &ignore,
                        &local,
                        &format!("{base}{target_name}"),
                        0,
                        &mut remove,
                        &options,
                        &mut skipped,
                    )?;
                    if let Some(remove) = remove {
                        for item in remove {
                            check_depth(0)?;
                            item.remove_unchanged().map_err(io::Error::other)?;
                        }
                    }
                    Ok(())
                }
                _ => Err(io::ErrorKind::Unsupported.into()),
            };
            result.map_err(|error| io::Error::new(error.kind(), format!("{name}: {error}")))?;
        }
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(if skipped { Execution::TransferSkipped } else { Execution::RefreshBoth })
    }
}

fn write_plugin_file(
    session: &Session, plugin: &str, path: &str, source: &FileEntry, options: &TransferOptions,
    mut write: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<bool> {
    let write_to = |write: &mut dyn FnMut(&str) -> io::Result<()>, path: &str| match write(path) {
        Err(error) if options.skip_unreadable && error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result.map(|()| true),
    };
    if options.overwrite.is_none() {
        return write_to(&mut write, path);
    }
    let (parent, name) = path.rsplit_once('\\').ok_or(io::ErrorKind::InvalidInput)?;
    let directory = format!("{parent}\\");
    let listed = super::list_session(session, plugin, &directory, &Default::default())?;
    let Some(existing) = listed.iter().find(|entry| entry.name == name)
        .or_else(|| listed.iter().find(|entry| entry.name.eq_ignore_ascii_case(name)))
    else { return write_to(&mut write, path); };
    if existing.is_dir || existing.is_link() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let choice = options.collision(session, source, existing.size, existing.modified, existing.attrs, path)?;
    if matches!(choice, Collision::Skip) { return Ok(false); }
    let names = listed.iter().map(|entry| entry.name.to_lowercase()).collect();
    let renamed = format!("{directory}{}", crate::ops::auto_rename_inner(name, &names));
    if matches!(choice, Collision::RenameIncoming) { return write_to(&mut write, &renamed); }
    let nonce = tempfile::Builder::new().prefix("mc-wfx-").tempdir()?;
    let suffix = nonce.path().file_name().and_then(|name| name.to_str()).ok_or(io::ErrorKind::InvalidInput)?;
    let staged = format!("{directory}{suffix}-{name}");
    let previous = if matches!(choice, Collision::RenameExisting) { renamed }
        else { format!("{directory}{suffix}-previous-{name}") };
    let original = format!("{directory}{}", existing.name);
    let incoming = match write_to(&mut write, &staged) {
        Ok(true) => true,
        Ok(false) => false,
        Err(error) => {
            if error.kind() != io::ErrorKind::AlreadyExists { let _ = session.delete(&staged, false); }
            return Err(error);
        }
    };
    if !incoming { let _ = session.delete(&staged, false); return Ok(false); }
    let check = (|| {
        check_depth(0)?;
        let current = super::list_session(session, plugin, &directory, &Default::default())?;
        if !current.iter().any(|entry| entry.name == existing.name && entry.size == existing.size
            && entry.modified == existing.modified && entry.attrs == existing.attrs && entry.is_dir == existing.is_dir)
        {
            return Err(io::Error::other("The WFX destination changed and was kept."));
        }
        session.rename(&original, &previous, existing, true).map_err(|error|
            io::Error::other(format!("{error}. Check the previous file at {original} or {previous}.")))
    })();
    if let Err(error) = check { let _ = session.delete(&staged, false); return Err(error); }
    let publish = check_depth(0).and_then(|()| session.rename(&staged, path, source, true));
    if let Err(error) = publish {
        let restore = session.rename(&previous, &original, existing, true);
        let _ = session.delete(&staged, false);
        restore.map_err(|restore| io::Error::other(format!("{error}. Previous file saved at {previous}: {restore}")))?;
        return Err(error);
    }
    if matches!(choice, Collision::Write) {
        session.delete(&previous, false).map_err(|error|
            io::Error::other(format!("The new file was saved. Previous file remains at {previous}: {error}")))?;
    }
    Ok(true)
}

fn publish_local(source: &Path, target: &Path, conflict: Option<(std::fs::Metadata, Collision)>) -> io::Result<()> {
    let Some((before, choice)) = conflict else { return crate::safe_output::move_new(source, target); };
    let current = target.symlink_metadata()?;
    if current.file_size() != before.file_size() || current.last_write_time() != before.last_write_time()
        || current.creation_time() != before.creation_time() || current.file_attributes() != before.file_attributes()
    {
        return Err(io::Error::other("The WFX destination changed and was kept."));
    }
    if matches!(choice, Collision::Write) {
        return crate::safe_output::replace(source, target);
    }
    let previous = crate::ops::unique_name(target);
    crate::safe_output::move_new(target, &previous)?;
    if cancelled() {
        return crate::safe_output::move_new(&previous, target)
            .and(Err(io::ErrorKind::Interrupted.into()));
    }
    if let Err(error) = crate::safe_output::move_new(source, target) {
        crate::safe_output::move_new(&previous, target).map_err(|restore|
            io::Error::other(format!("{error}. Previous file saved at {}: {restore}", previous.display())))?;
        return Err(error);
    }
    Ok(())
}

// Never ask a plugin to remove a folder with excluded children. Some WFXs delete recursively.
fn children(
    session: &Session,
    plugin: &str,
    dir: &str,
    ignore: &crate::ignore_list::IgnoreList,
    removing: bool,
) -> io::Result<Vec<FileEntry>> {
    if !removing {
        return super::list_session(session, plugin, dir, ignore);
    }
    if ignore.hides_plugin(plugin, dir, true) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let children = super::list_session(session, plugin, dir, &Default::default())?;
    if children
        .iter()
        .any(|e| ignore.hides_plugin(plugin, &format!("{dir}{}", e.name), e.is_dir))
    {
        return Err(io::Error::other(
            "The folder contains excluded items. The source folder was kept.",
        ));
    }
    Ok(children)
}

impl Session {
    pub(crate) fn delete_tree(
        &self,
        plugin: &str,
        dir: &str,
        entry: &FileEntry,
        ignore: &crate::ignore_list::IgnoreList,
        depth: usize,
    ) -> io::Result<()> {
        check_depth(depth)?;
        if entry.is_parent
            || matches!(entry.name.as_str(), "" | "." | "..")
            || entry.name.contains(['\\', '/', '\0'])
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = format!("{dir}{}", entry.name);
        let folder = entry.is_dir && !entry.is_link();
        if ignore.hides_plugin(plugin, &path, folder) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if folder {
            let child_dir = format!("{path}\\");
            for child in children(self, plugin, &child_dir, ignore, true)? {
                self.delete_tree(plugin, &child_dir, &child, ignore, depth + 1)?;
            }
        }
        check_depth(depth)?;
        self.delete(&path, folder)
    }
}

fn verify_remote(
    session: &Session,
    remote: &str,
    entry: &FileEntry,
    local: &std::path::Path,
) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let check = dir.path().join("verify");
    session.fetch(remote, entry, &check)?;
    if crate::ops::compare_files_while(local, &check, || !cancelled())?.is_some() {
        return Err(io::Error::other("Verification failed. The source was kept."));
    }
    Ok(())
}

fn check_depth(depth: usize) -> io::Result<()> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if depth > 128 {
        return Err(io::Error::other("The WFX directory nesting limit was exceeded."));
    }
    Ok(())
}

fn download(
    session: &Session,
    plugin: &str,
    ignore: &crate::ignore_list::IgnoreList,
    remote: String,
    entry: &FileEntry,
    local: PathBuf,
    depth: usize,
    remove: &mut Option<Vec<(String, PathBuf, FileEntry)>>,
    options: &TransferOptions,
    skipped: &mut bool,
) -> io::Result<()> {
    check_depth(depth)?;
    if options.excludes(entry) {
        *skipped = true;
        return Ok(());
    }
    if entry.is_link() {
        return Err(io::Error::other("A WFX link cannot be copied to a local folder."));
    }
    if !entry.is_dir {
        match session.fetch(&remote, entry, &local) {
            Err(error) if options.skip_unreadable && error.kind() == io::ErrorKind::NotFound => {
                if local.try_exists()? { std::fs::remove_file(&local)?; }
                *skipped = true;
                return Ok(());
            }
            result => result?,
        }
        if local.metadata()?.len() != entry.size {
            return Err(io::Error::other(
                "The downloaded file size does not match the listing.",
            ));
        }
        if let Some(list) = remove {
            list.push((remote, local, entry.clone()));
        } else if options.verify {
            verify_remote(session, &remote, entry, &local)?;
        }
        return Ok(());
    }
    std::fs::create_dir(&local)?;
    let remote = format!("{remote}\\");
    for child in children(session, plugin, &remote, ignore, remove.is_some())? {
        let path = crate::archive::safe_join(&local, &child.name).ok_or(io::ErrorKind::InvalidInput)?;
        download(
            session,
            plugin,
            ignore,
            format!("{remote}{}", child.name),
            &child,
            path,
            depth + 1,
            remove,
            options,
            skipped,
        )?;
    }
    if let Some(list) = remove {
        list.push((remote.trim_end_matches('\\').into(), local, entry.clone()));
    }
    Ok(())
}

fn upload(
    session: &Session,
    plugin: &str,
    ignore: &crate::ignore_list::IgnoreList,
    local: &std::path::Path,
    remote: &str,
    depth: usize,
    remove: &mut Option<Vec<crate::ops::MoveSource>>,
    options: &TransferOptions,
    skipped: &mut bool,
) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    check_depth(depth)?;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(local) {
            Err(_) if options.skip_unreadable => { *skipped = true; return Ok(()); }
            result => result?,
        };
    let metadata = file.metadata()?;
    if let Some(filter) = &options.filter
        && !local.file_name().and_then(|name| name.to_str()).is_some_and(|name| filter.matches(name, metadata.is_dir()))
    {
        *skipped = true;
        return Ok(());
    }
    if ignore.hides(local, metadata.is_dir()) || ignore.hides_plugin(plugin, remote, metadata.is_dir()) {
        return Ok(());
    }
    if crate::safe_output::is_reparse(&metadata) {
        return Err(io::Error::other("A local link cannot be copied to a WFX folder."));
    }
    if metadata.is_file() {
        let stamp = remove
            .is_some()
            .then(|| crate::ops::MoveSource::capture(local).map_err(io::Error::other))
            .transpose()?;
        let mut entry = FileEntry::parent_entry(metadata.modified().ok(), metadata.file_attributes());
        entry.is_parent = false;
        entry.is_dir = false;
        entry.size = metadata.len();
        let written = write_plugin_file(session, plugin, remote, &entry, options, |target| {
            session.put(local, target)?;
            if options.verify || stamp.is_some() {
                verify_remote(session, target, &entry, local)?;
            }
            Ok(())
        })?;
        if !written {
            *skipped = true;
        } else if let Some((list, stamp)) = remove.as_mut().zip(stamp) {
            list.push(stamp);
        }
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    session.mkdir(remote)?;
    for child in std::fs::read_dir(local)? {
        let child = child?;
        let name = child.file_name();
        let name = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        upload(
            session,
            plugin,
            ignore,
            &child.path(),
            &format!("{remote}\\{name}"),
            depth + 1,
            remove,
            options,
            skipped,
        )?;
    }
    if let Some(list) = remove {
        list.push(crate::ops::MoveSource::capture(local).map_err(io::Error::other)?);
    }
    Ok(())
}

#[test]
fn wfx_download_does_not_replace_an_existing_local_file() {
    use crate::plugins::{Kind, Plugin, filesystem::Runtime, tests::build_fixture};

    let fixture = tempfile::tempdir().unwrap();
    let module = fixture.path().join("Transfer.wfx64");
    std::fs::copy(build_fixture(fixture.path()), &module).unwrap();
    let plugin = Plugin::new(module.clone(), Kind::FileSystem, true);
    let runtime = Runtime::default();
    let config = fixture.path().join("mcommander.ini");
    let target = tempfile::tempdir().unwrap();
    let dir = target.path().to_owned();
    runtime
        .run(plugin, config, None, move |session| {
            let rows = super::list_session(session, "Transfer", "\\", &Default::default())?;
            let copy = |entry: FileEntry| {
                Transfer {
                    source: Location::Wfx {
                        module: Arc::new(module.clone()),
                        title: Arc::from("Transfer"),
                        dir: "\\".into(),
                    },
                    target: Location::fs(&dir),
                    entries: vec![entry],
                    moving: false,
                    ignore: Arc::default(),
                    options: Default::default(),
                }
                .run(session)
            };
            let entry = rows.iter().find(|row| row.name == "данные.txt").unwrap();
            let local = dir.join(&entry.name);
            std::fs::write(&local, b"preserve")?;
            assert!(
                matches!(copy(entry.clone()), Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
            );
            assert_eq!(std::fs::read(&local)?, b"preserve");
            std::fs::remove_file(&local)?;
            assert!(matches!(copy(entry.clone()), Ok(Execution::RefreshBoth)));
            assert_eq!(std::fs::read(&local)?, b"fixture");
            let folder = rows.into_iter().find(|row| row.name == "cache").unwrap();
            assert!(matches!(copy(folder), Ok(Execution::RefreshBoth)));
            assert_eq!(
                std::fs::read(dir.join("cache").join("вложенный.txt"))?,
                b"fixture"
            );
            let upload_dir = dir.join("New connection");
            std::fs::create_dir(&upload_dir)?;
            std::fs::write(upload_dir.join("received.txt"), b"upload")?;
            let mut entry = FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY);
            entry.name = "New connection".into();
            entry.is_parent = false;
            Transfer {
                source: Location::fs(&dir),
                target: Location::Wfx {
                    module: Arc::new(module),
                    title: Arc::from("Transfer"),
                    dir: "\\".into(),
                },
                entries: vec![entry],
                moving: false,
                ignore: Arc::default(),
                options: Default::default(),
            }
            .run(session)?;
            assert_eq!(std::fs::read(upload_dir.join("received.txt"))?, b"upload");
            Ok(())
        })
        .unwrap();
}

#[test]
fn parameterized_wfx_download_publishes_both_versions_and_reports_skips() -> io::Result<()> {
    use crate::plugins::{Kind, Plugin, filesystem::Runtime, tests::build_fixture};
    use std::time::{Duration, UNIX_EPOCH};

    let root = tempfile::tempdir()?;
    let module = root.path().join("Transfer.wfx64");
    std::fs::copy(build_fixture(root.path()), &module)?;
    let plugin = Plugin::new(module.clone(), Kind::FileSystem, true);
    let config = root.path().join("mcommander.ini");
    let target = root.path().join("target");
    std::fs::create_dir(&target)?;
    Runtime::default().run(plugin, config, None, move |session| {
        let source = Location::Wfx { module: Arc::new(module), title: Arc::from("Transfer"), dir: "\\".into() };
        let rows = super::list_session(session, "Transfer", "\\", &Default::default())?;
        let mut entry = rows.iter().find(|row| row.name == "данные.txt").unwrap().clone();
        let old = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let downloaded = target.join("копия.out");
        std::fs::write(&downloaded, b"previous")?;
        std::fs::File::options().write(true).open(&downloaded)?.set_modified(old)?;
        let run = |entry: FileEntry, overwrite| Transfer {
            source: source.clone(), target: Location::fs(&target), entries: vec![entry],
            moving: false, ignore: Arc::default(),
            options: TransferOptions { overwrite: Some(overwrite), mask: Some("копия.out".into()),
                verify: true, ..Default::default() },
        }.run(session);
        entry.modified = Some(old);
        assert!(matches!(run(entry.clone(), OverwriteMode::RenameOlder)?, Execution::TransferSkipped));
        assert_eq!(std::fs::read(&downloaded)?, b"previous");
        entry.modified = Some(old + Duration::from_secs(60));
        assert!(matches!(run(entry.clone(), OverwriteMode::RenameOlder)?, Execution::RefreshBoth));
        assert_eq!(std::fs::read(&downloaded)?, b"fixture");
        assert_eq!(std::fs::read(target.join("копия(1).out"))?, b"previous");
        assert!(matches!(run(entry, OverwriteMode::Skip)?, Execution::TransferSkipped));
        assert!(!target.join("копия(2).out").exists());
        Ok(())
    })
}
