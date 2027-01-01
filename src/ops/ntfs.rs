use super::{
    CANCELLED, Dest, OpRequest, Publication, R, Resolution, Source, TransferRules, Worker,
    is_inside, publish_copy, same_path, set_dir_mtime,
};
use crate::win::ntfs_security as security;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

type PlannedFile = (PathBuf, PathBuf, bool, u64, Option<SystemTime>);
type PlannedDirectory = (PathBuf, PathBuf, bool, bool);

pub(super) struct Selection {
    paths: HashSet<PathBuf>,
}

struct Stage {
    temporary: tempfile::TempDir,
    private: security::Descriptor,
    changed: Vec<File>,
    skipped: bool,
}

impl Stage {
    fn new(parent: &Path) -> io::Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("mc-ntfs-copy-")
            .tempdir_in(parent)?;
        let root = security::open_staged(temporary.path(), false)?;
        let private = security::Descriptor::private_directory(&root)?;
        Ok(Self {
            temporary,
            private,
            changed: Vec::new(),
            skipped: false,
        })
    }

    fn apply(&mut self, source: &security::Source, target: &Path) -> io::Result<()> {
        let (file, audit) = source.open_for_copy(target)?;
        // Keep access for cleanup and rename, even when the copied DACL denies it.
        self.changed.push(file);
        source.copy_security_to(self.changed.last().unwrap(), audit)
    }

    fn publish(
        &mut self,
        staged: &Path,
        target: &Path,
        directory: bool,
        mode: Publication,
    ) -> io::Result<()> {
        let root = self.changed.pop().unwrap();
        if directory {
            // NTFS can block a directory rename while handles to children are open.
            self.changed.clear();
        }
        let result = publish_copy(target, mode, |replace| {
            crate::safe_output::rename_open(&root, target, replace)
        });
        if result.is_err() && directory {
            let _ = self.private.restore_access(&root);
            self.restore_children(staged);
        }
        self.changed.push(root);
        result
    }

    fn restore_children(&self, parent: &Path) {
        let Ok(entries) = parent.read_dir() else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(file) = security::open_staged(&path, false) {
                let _ = self.private.restore_access(&file);
                if file.metadata().is_ok_and(|meta| meta.is_dir()) {
                    self.restore_children(&path);
                }
            }
        }
    }

    fn finish(mut self, result: io::Result<()>) -> io::Result<()> {
        if let Err(error) = result {
            let mut rollback_error = None;
            for file in &self.changed {
                if let Err(error) = self.private.restore_access(file) {
                    rollback_error.get_or_insert(error);
                }
            }
            self.changed.clear();
            let staging = self.temporary.path().to_owned();
            if let Err(cleanup) = self.temporary.close() {
                let rollback = rollback_error.map_or_else(String::new, |error| {
                    format!(" Restoring temporary access failed: {error}.")
                });
                return Err(io::Error::other(format!(
                    "{error}. Temporary files may remain at {}: {cleanup}.{rollback}",
                    staging.display()
                )));
            }
            return Err(error);
        }
        Ok(())
    }
}

impl Worker {
    pub(super) fn run_secure_transfer(
        &mut self,
        request: &OpRequest,
        rules: Option<&TransferRules>,
    ) -> R<()> {
        let Some(Dest::Dir(dest)) = &request.dest else {
            return Err("Copying NTFS permissions requires a file-system destination.".into());
        };
        if !request
            .sources
            .iter()
            .all(|source| matches!(source, Source::Fs(_)))
        {
            return Err("Copying NTFS permissions requires file-system sources.".into());
        }
        let root = dest
            .ancestors()
            .find(|path| path.is_dir())
            .ok_or("The destination drive is unavailable.")?;
        let root_handle = security::existing_directory(
            &fs::canonicalize(root).map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("{}: {error}", root.display()))?;
        security::check_volume(&root_handle)
            .map_err(|error| format!("{}: {error}", root.display()))?;
        let audit = security::AuditPrivilege::enable();
        self.copy_audit = audit.as_ref().is_some_and(|scope| scope.audit);
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        if let Some(rules) = rules {
            self.run_filtered_transfer(request, false, rules)
        } else {
            self.run_transfer(request, false)
        }
    }

    pub(super) fn copy_secure_selection(
        &mut self,
        dest: &Path,
        files: Vec<PlannedFile>,
        directories: Vec<PlannedDirectory>,
    ) -> R<()> {
        let mut paths = HashSet::new();
        for path in files.iter().map(|(path, _, _, _, _)| path).chain(
            directories
                .iter()
                .filter(|(_, _, _, empty)| *empty)
                .map(|(path, _, _, _)| path),
        ) {
            for ancestor in path.ancestors() {
                if !paths.insert(ancestor.to_owned()) {
                    break;
                }
            }
        }
        let selection = Selection { paths };
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        fs::create_dir_all(dest).map_err(|error| format!("{}: {error}", dest.display()))?;
        let canonical =
            fs::canonicalize(dest).map_err(|error| format!("{}: {error}", dest.display()))?;
        let selected = directories
            .iter()
            .filter(|(path, _, top, _)| *top && selection.paths.contains(path))
            .map(|(path, relative, _, _)| (path, relative))
            .chain(
                files
                    .iter()
                    .filter(|(_, _, top, _, _)| *top)
                    .map(|(path, relative, _, _, _)| (path, relative)),
            );
        self.deferred = Some(Vec::new());
        for (src, relative) in selected {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let target = crate::archive::safe_join(&canonical, &relative.to_string_lossy())
                .ok_or("Unsafe filtered destination.")?;
            let mut directory = canonical.clone();
            let mut parents = Vec::new();
            if let Some(parent) = relative.parent() {
                for part in parent.components() {
                    directory.push(part.as_os_str());
                    match fs::create_dir(&directory) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(format!("{}: {error}", directory.display())),
                    }
                    parents.push(
                        security::existing_directory(&directory)
                            .map_err(|error| format!("{}: {error}", directory.display()))?,
                    );
                }
            }
            let before = self.deferred.as_ref().map(Vec::len);
            let complete = self.copy_secure_item(src, &target, Some(&selection))?;
            let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if let Some(queue) = &mut self.deferred && before != Some(queue.len()) {
                queue.push(super::deferred::Transfer::FinishRoot { name, complete, admin: false });
            } else if complete {
                self.update(|p| p.done_sources.push(name));
            }
        }
        self.finish_deferred(false, &mut Vec::new(), Some(&selection))
    }

    pub(super) fn copy_secure_item(
        &mut self,
        src: &Path,
        target: &Path,
        selection: Option<&Selection>,
    ) -> R<bool> {
        self.hold_transfer(0);
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        if self.copy_policy.transfer.skip_unreadable {
            let Some(meta) = self.source_read(src, 0, src.symlink_metadata())? else { return Ok(false); };
            if !self.source_readable(src, &meta)? { return Ok(false); }
        }
        let input = self.secure_io(src, security::Source::open(src, self.copy_audit))?;
        self.secure_io(src, security::check_volume(&input.file))?;
        let meta = self.secure_io(src, input.file.metadata())?;
        if let Some(result) = self.before_transfer(src, target, &meta, false)? {
            return Ok(result);
        }
        let mut target = target.to_owned();
        if same_path(src, &target) {
            return Err(format!("Cannot copy {} onto itself", src.display()));
        }
        let parent = target.parent().unwrap_or(Path::new("."));
        let resolved = self.secure_io(parent, fs::canonicalize(parent))?;
        if meta.is_dir() {
            let source = self.secure_io(src, fs::canonicalize(src))?;
            if is_inside(&resolved, &source) {
                return Err(format!(
                    "Cannot copy {} into its own subdirectory",
                    src.display()
                ));
            }
        }
        target = resolved.join(
            target
                .file_name()
                .ok_or("The copy destination has no name.")?,
        );
        let existing = match target.symlink_metadata() {
            Ok(meta) if crate::safe_output::is_reparse(&meta) => {
                return Err(format!(
                    "The copy destination is a link: {}",
                    target.display()
                ));
            }
            Ok(meta) => Some(meta),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return self.secure_io(&target, Err(error)),
        };
        if let Some(existing) = &existing
            && existing.is_dir() != meta.is_dir()
        {
            return Err(format!(
                "A different type of item already exists at {}",
                target.display()
            ));
        }
        if meta.is_dir() && existing.is_some() {
            let guard = self.secure_io(&target, security::existing_directory(&target))?;
            self.secure_io(&target, security::check_volume(&guard))?;
            let mut complete = true;
            let children = self.secure_io(src, children(src, selection))?;
            for child in children {
                let dest = target.join(child.file_name().unwrap());
                if self.copy_policy.copy_file_comments && crate::comments::is_sidecar(&dest) && dest.is_file() {
                    self.skip_file(child.metadata().map_or(0, |info| info.len()));
                    continue;
                }
                complete &= self.copy_secure_item(&child, &dest, selection)?;
            }
            // Changing an existing directory ACL could affect children outside the selection.
            return Ok(complete);
        }
        let publish = if meta.is_dir() || existing.is_none() {
            Publication::New
        } else {
            match self.resolve_local(Some((src, &meta)), &target, meta.len(), meta.modified().ok(), false) {
                Resolution::Write(expected) => Publication::for_destination(expected),
                Resolution::Skip => {
                    self.skip_file(meta.len());
                    return Ok(false);
                }
                Resolution::RenameTo(path) => {
                    target = path;
                    Publication::New
                }
                Resolution::Displace(previous) => Publication::KeepPrevious(previous),
                Resolution::Cancel | Resolution::Append => return Err(CANCELLED.into()),
            }
        };
        if matches!(publish, Publication::Replace | Publication::ReplaceChecked(_)) {
            self.secure_io(
                &target,
                security::check_file_replacement(&input.file, &target),
            )?;
        }
        let parent = target.parent().unwrap_or(Path::new("."));
        let comment = self.transfer_comment(src, self.copy_policy.copy_file_comments && meta.is_file());
        let mut stage = self.secure_io(parent, Stage::new(parent))?;
        let staged = stage.temporary.path().join("item");
        let mut count = 0;
        let result = self
            .stage_secure_item(
                src, &input, &staged, &target, selection, &mut stage, &mut count,
            )
            .and_then(|()| {
                self.check_secure_cancel()?;
                stage.publish(&staged, &target, meta.is_dir(), publish)
            });
        let complete = !stage.skipped;
        self.secure_io(&target, stage.finish(result))?;
        self.finish_comment(comment, &target, false);
        self.update(|p| p.files_done += count);
        Ok(complete)
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_secure_item(
        &mut self,
        source: &Path,
        input: &security::Source,
        staged: &Path,
        target: &Path,
        selection: Option<&Selection>,
        stage: &mut Stage,
        count: &mut u64,
    ) -> io::Result<()> {
        self.check_secure_cancel()?;
        let meta = input.file.metadata()?;
        if meta.is_dir() {
            fs::create_dir(staged)?;
            for child in children(source, selection)? {
                self.check_secure_cancel()?;
                if self.copy_policy.transfer.skip_unreadable {
                    let Some(info) = self.source_read(&child, 0, child.symlink_metadata()).map_err(io::Error::other)? else { continue; };
                    if !self.source_readable(&child, &info).map_err(io::Error::other)? { continue; }
                }
                let name = child.file_name().unwrap();
                let input = security::Source::open(&child, self.copy_audit)?;
                let info = input.file.metadata()?;
                if self.source_needs_consent(&info) {
                    match self.confirm_change(super::Change::Copy, &child, &info) {
                        Ok(true) => {}
                        Ok(false) => {
                            stage.skipped = true;
                            if info.is_file() { self.skip_file(info.len()); }
                            continue;
                        }
                        Err(error) if error == CANCELLED => return Err(io::ErrorKind::Interrupted.into()),
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                self.stage_secure_item(
                    &child,
                    &input,
                    &staged.join(name),
                    &target.join(name),
                    selection,
                    stage,
                    count,
                )?;
            }
            if self.copy_policy.preserve_folder_times
                && let Ok(time) = meta.modified()
            {
                set_dir_mtime(staged, time)?;
            }
        } else {
            let base = self.sh.progress.lock().unwrap().bytes_done;
            self.copy_data(source, staged, target, meta.len(), base)?;
            *count += 1;
        }
        self.check_secure_cancel()?;
        stage.apply(input, staged)
    }

    fn check_secure_cancel(&self) -> io::Result<()> {
        if self.cancelled() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }

    fn secure_io<T>(&self, path: &Path, result: io::Result<T>) -> R<T> {
        result.map_err(|error| {
            if error.kind() == io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                format!("{}: {error}", path.display())
            }
        })
    }
}

fn children(source: &Path, selection: Option<&Selection>) -> io::Result<Vec<PathBuf>> {
    let mut list = Vec::new();
    for entry in source.read_dir()? {
        let child = entry?.path();
        if selection.is_none_or(|selected| selected.paths.contains(&child)) {
            list.push(child);
        }
    }
    list.sort_unstable();
    Ok(list)
}

#[cfg(test)]
mod tests;
