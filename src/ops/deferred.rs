//! Keep the transfer order stable within each pass. Only work needing input is queued.
use super::*;
use crate::format::{ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use std::os::windows::fs::MetadataExt;

#[cfg(test)]
mod tests;

pub(super) const PROTECTED: u32 = ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM;

pub(super) fn mark_parents(trees: &mut HashSet<PathBuf>, path: &Path) {
    for parent in path.ancestors().skip(1) {
        if !trees.insert(parent.to_owned()) {
            break;
        }
    }
}

pub(super) enum Transfer {
    Item {
        src: PathBuf,
        dest: PathBuf,
        stamp: FileStamp,
        existing: Option<FileStamp>,
    },
    FinishDir {
        src: PathBuf,
        dest: PathBuf,
        modified: Option<SystemTime>,
        complete: bool,
        first: usize,
    },
    FinishRoot {
        name: String,
        complete: bool,
        admin: bool,
    },
}

impl Worker {
    pub(super) fn source_needs_consent(&self, meta: &std::fs::Metadata) -> bool {
        self.confirm_sources && meta.file_attributes() & (ATTR_HIDDEN | ATTR_SYSTEM) != 0
    }

    pub(super) fn may_prompt(
        &self,
        src: &std::fs::Metadata,
        dest: Option<&std::fs::Metadata>,
    ) -> bool {
        self.source_needs_consent(src)
            || dest.is_some_and(|dst| {
                !src.is_dir()
                    && (matches!(
                        self.overwrite_mode,
                        OverwriteMode::Ask | OverwriteMode::KeepQueueChoice
                    ) || self.copy_policy.confirm_protected_overwrite
                        && !self.copy_policy.transfer.overwrite_protected
                        && dst.file_attributes() & PROTECTED != 0)
            })
    }

    pub(super) fn before_transfer(
        &mut self,
        src: &Path,
        dest: &Path,
        meta: &std::fs::Metadata,
        moving: bool,
    ) -> R<Option<bool>> {
        if self.deferred.is_some() {
            let existing = dest.symlink_metadata().ok();
            let stage_tree =
                self.copy_permissions && existing.is_none() && self.protected_trees.contains(src);
            if (stage_tree || self.may_prompt(meta, existing.as_ref()))
                && let Some(queue) = &mut self.deferred
            {
                queue.push(Transfer::Item {
                    src: src.into(),
                    dest: dest.into(),
                    stamp: file_stamp(meta),
                    existing: existing.as_ref().map(file_stamp),
                });
                return Ok(Some(true));
            }
        }
        if self.source_needs_consent(meta)
            && !self.confirm_change(if moving { Change::Move } else { Change::Copy }, src, meta)?
        {
            if meta.is_file() {
                self.skip_file(meta.len());
            }
            return Ok(Some(false));
        }
        Ok(None)
    }

    pub(super) fn finish_deferred(
        &mut self,
        moving: bool,
        admin_names: &mut Vec<String>,
        selection: Option<&ntfs::Selection>,
    ) -> R<()> {
        let mut failed = None;
        let mut pending = self.pending_copies.as_ref().map(Vec::len);
        for (index, task) in self
            .deferred
            .take()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            match task {
                Transfer::Item {
                    src,
                    dest,
                    stamp,
                    existing,
                } => {
                    let unchanged = src
                        .symlink_metadata()
                        .is_ok_and(|meta| file_stamp(&meta) == stamp)
                        && match dest.symlink_metadata() {
                            Ok(meta) => existing == Some(file_stamp(&meta)),
                            Err(error) => {
                                existing.is_none() && error.kind() == std::io::ErrorKind::NotFound
                            }
                        };
                    if !unchanged {
                        self.error(format!(
                            "Source or destination changed. Transfer skipped: {} -> {}",
                            src.display(),
                            dest.display()
                        ));
                        failed = Some(index);
                        continue;
                    }
                    let done = if moving {
                        self.move_item(&src, &dest)?
                    } else if selection.is_some() {
                        self.copy_secure_item(&src, &dest, selection)?
                    } else {
                        self.copy_item(&src, &dest)?
                    };
                    if !done {
                        failed = Some(index);
                    }
                }
                Transfer::FinishDir {
                    src,
                    dest,
                    modified,
                    complete,
                    first,
                } => {
                    if !complete {
                        failed = Some(index);
                    }
                    if failed.is_none_or(|last| last < first) {
                        self.finish_directory(&src, &dest, moving, modified)?;
                    }
                }
                Transfer::FinishRoot {
                    name,
                    complete: first_pass,
                    admin,
                } => {
                    let now = self.pending_copies.as_ref().map(Vec::len);
                    if failed.is_none() && first_pass {
                        if admin || pending != now {
                            admin_names.push(name);
                        } else {
                            self.update(|p| p.done_sources.push(name));
                        }
                    }
                    failed = None;
                    pending = now;
                }
            }
        }
        Ok(())
    }
}
