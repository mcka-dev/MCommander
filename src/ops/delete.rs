//! A folder confirmation authorizes its ordinary contents. Protected items
//! from all approved trees share one queue, drained after the ordinary work.
use super::*;
use std::collections::VecDeque;
use std::fs;
use std::io;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Ordinary,
    Nonempty,
    Protected,
}

struct Item {
    path: PathBuf,
    stamp: FileStamp,
    parent: Option<usize>,
}

struct Folder {
    item: Item,
    remaining: usize,
}

struct Batch<'a> {
    worker: &'a mut Worker,
    recycle: bool,
    protected: VecDeque<Item>,
    // Only directories with pending children need individual cleanup.
    folders: Vec<Folder>,
}

fn read_dir(path: &Path) -> R<fs::ReadDir> {
    path.read_dir()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn nonempty(path: &Path) -> R<bool> {
    read_dir(path)?
        .next()
        .transpose()
        .map(|e| e.is_some())
        .map_err(|e| format!("{}: {e}", path.display()))
}

impl Item {
    fn protection(&self) -> u32 {
        self.stamp.3 & deferred::PROTECTED
    }

    fn directory(&self) -> bool {
        use crate::format::{ATTR_DIRECTORY, ATTR_REPARSE};
        self.stamp.3 & (ATTR_DIRECTORY | ATTR_REPARSE) == ATTR_DIRECTORY
    }

    fn check(&self, parent: bool) -> R<()> {
        if let Ok(meta) = self.path.symlink_metadata() {
            let now = file_stamp(&meta);
            // Deleting an approved sibling changes its parent's modification time.
            if now == self.stamp || parent && now.1 == self.stamp.1 && now.3 == self.stamp.3 {
                return Ok(());
            }
        }
        Err(format!(
            "The item changed and was kept: {}",
            self.path.display()
        ))
    }
}

impl Worker {
    pub(super) fn delete_local(&mut self, paths: Vec<PathBuf>, recycle: bool) -> R<()> {
        let mut batch = Batch {
            worker: self,
            recycle,
            protected: VecDeque::new(),
            folders: Vec::new(),
        };
        let mut nonempty_roots = Vec::new();
        for path in paths {
            if batch.worker.cancelled() {
                return Err(CANCELLED.into());
            }
            let meta = match path.symlink_metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    batch.worker.error(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            let item = Item {
                path,
                stamp: file_stamp(&meta),
                parent: None,
            };
            if batch.worker.copy_policy.confirm_nonempty_delete && item.directory() {
                match nonempty(&item.path) {
                    Ok(true) => {
                        nonempty_roots.push(item);
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        batch.worker.error(error);
                        continue;
                    }
                }
            }
            batch.process(item, Pass::Ordinary)?;
        }
        for item in nonempty_roots {
            batch.process(item, Pass::Nonempty)?;
        }
        while let Some(item) = batch.protected.pop_front() {
            let approved = batch.worker.approved.len();
            let protection = item.protection();
            batch.process(item, Pass::Protected)?;
            if approved != batch.worker.approved.len() {
                // "All" unblocks matching items even beyond the next prompt.
                batch
                    .protected
                    .make_contiguous()
                    .sort_by_key(|i| i.protection() != protection);
            }
        }
        Ok(())
    }
}

impl Batch<'_> {
    fn process(&mut self, item: Item, pass: Pass) -> R<()> {
        if self.worker.cancelled() {
            return Err(CANCELLED.into());
        }
        let result = self.try_process(item, pass);
        self.worker.item_done(result).map(|_| ())
    }

    fn check_parents(&self, item: &Item) -> R<()> {
        let mut parent = item.parent;
        while let Some(index) = parent {
            let folder = &self.folders[index].item;
            folder.check(true)?;
            parent = folder.parent;
        }
        Ok(())
    }

    fn try_process(&mut self, mut item: Item, pass: Pass) -> R<()> {
        if pass != Pass::Ordinary {
            self.check_parents(&item)?;
            item.check(false)?;
            let change = Change::Delete {
                recycle: self.recycle,
                nonempty: pass == Pass::Nonempty,
            };
            let Some(stamp) = self.worker.confirm_stamp(change, &item.path, item.stamp)? else {
                return Ok(());
            };
            item.stamp = stamp;
            self.check_parents(&item)?;
        }
        if self.worker.copy_policy.confirm_protected_delete {
            if pass != Pass::Protected && item.protection() != 0 {
                self.protected.push_back(item);
                return Ok(());
            }
            if item.directory() {
                let mixed = self.mixed_folders(&item.path)?;
                if !mixed.is_empty() {
                    return self.split(item, &mixed);
                }
            }
        }
        self.remove(item)
    }

    // Ordinary trees stay intact in the Recycle Bin. Split only paths leading
    // to protected items, never following a directory link.
    fn mixed_folders(&self, root: &Path) -> R<HashSet<PathBuf>> {
        let mut mixed = HashSet::new();
        let mut stack = vec![root.to_owned()];
        while let Some(path) = stack.pop() {
            for entry in read_dir(&crate::vfs::exact_path(path.clone()))? {
                if self.worker.cancelled() {
                    return Err(CANCELLED.into());
                }
                let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
                let meta = entry
                    .metadata()
                    .map_err(|e| format!("{}: {e}", entry.path().display()))?;
                if file_stamp(&meta).3 & deferred::PROTECTED != 0 {
                    for folder in path.ancestors() {
                        if !mixed.insert(crate::vfs::exact_path(folder.to_owned()))
                            || folder == root
                        {
                            break;
                        }
                    }
                } else if meta.is_dir() && !crate::safe_output::is_reparse(&meta) {
                    stack.push(path.join(entry.file_name()));
                }
            }
        }
        Ok(mixed)
    }

    fn split(&mut self, root: Item, mixed: &HashSet<PathBuf>) -> R<()> {
        let mut stack = vec![root];
        while let Some(item) = stack.pop() {
            if self.worker.cancelled() {
                return Err(CANCELLED.into());
            }
            item.check(false)?;
            let parent = self.folders.len();
            let mut children = Vec::new();
            for entry in read_dir(&item.path)? {
                if self.worker.cancelled() {
                    return Err(CANCELLED.into());
                }
                let entry = entry.map_err(|e| format!("{}: {e}", item.path.display()))?;
                let path = crate::vfs::exact_path(entry.path());
                if self.recycle && crate::vfs::needs_exact_path(&path) {
                    return Err(format!("Windows cannot safely recycle {}", path.display()));
                }
                let meta = entry
                    .metadata()
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                children.push(Item {
                    path,
                    stamp: file_stamp(&meta),
                    parent: Some(parent),
                });
            }
            if self.recycle {
                self.worker
                    .update(|p| p.files_total += children.len() as u64);
            }
            self.folders.push(Folder {
                item,
                remaining: children.len(),
            });
            for child in children {
                if child.protection() != 0 {
                    let change = Change::Delete {
                        recycle: self.recycle,
                        nonempty: false,
                    };
                    if self.worker.approved.contains(&(change, child.protection())) {
                        self.protected.push_front(child);
                    } else {
                        self.protected.push_back(child);
                    }
                } else if child.directory() && mixed.contains(&child.path) {
                    stack.push(child);
                } else {
                    let result = self.remove(child);
                    self.worker.item_done(result)?;
                }
            }
        }
        Ok(())
    }

    fn remove(&mut self, mut item: Item) -> R<()> {
        let mut cleanup = false;
        loop {
            if self.worker.cancelled() {
                return Err(CANCELLED.into());
            }
            let path = &item.path;
            let check = || -> R<()> {
                item.check(cleanup)?;
                if cleanup && nonempty(path)? {
                    return Err(format!(
                        "The folder changed and was kept: {}",
                        path.display()
                    ));
                }
                Ok(())
            };
            check()?;
            self.worker
                .update(|p| p.current = path.to_string_lossy().into_owned());
            let action = Action::Delete(path, self.recycle);
            let result = if self.recycle {
                action.perform(self.worker.owner, false)
            } else if cleanup {
                clear_readonly(path);
                fs::remove_dir(path)
            } else {
                self.worker.remove_tree(path)
            };
            self.worker
                .retry_checked(result, action, || check().map_err(io::Error::other))?;
            if self.recycle {
                self.worker.update(|p| p.files_done += 1);
            }
            let Some(index) = item.parent else {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                self.worker.update(|p| p.done_sources.push(name));
                return Ok(());
            };
            let folder = &mut self.folders[index];
            folder.remaining -= 1;
            if folder.remaining != 0 {
                return Ok(());
            }
            // Only the last successful child can release its parent. Never
            // recursively delete a skipped child or a newly arrived file.
            item = Item {
                path: std::mem::take(&mut folder.item.path),
                ..folder.item
            };
            cleanup = true;
        }
    }
}
