use super::{FileEntry, Stats};
use std::cell::OnceCell;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Only Entries writes marks. Sort and search workers share the rows but
/// never depend on marks, so the bit publishes no other data.
#[derive(Debug, Default)]
pub struct Mark(AtomicBool);

impl Mark {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl From<bool> for Mark {
    fn from(value: bool) -> Self {
        Self(AtomicBool::new(value))
    }
}

impl Clone for Mark {
    fn clone(&self) -> Self {
        self.get().into()
    }
}

/// Visible rows are a stable prefix. Keep hidden rows in the same allocation
/// and undo the swaps in reverse order when changing the filter.
#[derive(Debug, Default)]
pub struct Entries {
    rows: Arc<Vec<FileEntry>>,
    visible: usize,
    swaps: Vec<usize>,
    stats: OnceCell<Stats>,
}

impl From<Vec<FileEntry>> for Entries {
    fn from(rows: Vec<FileEntry>) -> Self {
        Self {
            visible: rows.len(),
            rows: Arc::new(rows),
            swaps: Vec::new(),
            stats: OnceCell::new(),
        }
    }
}

impl FromIterator<FileEntry> for Entries {
    fn from_iter<I: IntoIterator<Item = FileEntry>>(iter: I) -> Self {
        Vec::from_iter(iter).into()
    }
}

impl Deref for Entries {
    type Target = [FileEntry];

    fn deref(&self) -> &Self::Target {
        &self.rows[..self.visible]
    }
}

impl DerefMut for Entries {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stats.take();
        &mut Arc::make_mut(&mut self.rows)[..self.visible]
    }
}

impl<'a> IntoIterator for &'a Entries {
    type Item = &'a FileEntry;
    type IntoIter = std::slice::Iter<'a, FileEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut Entries {
    type Item = &'a mut FileEntry;
    type IntoIter = std::slice::IterMut<'a, FileEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        if self.rows.len() >= 65_536
            && let Some(rows) = Arc::into_inner(std::mem::take(&mut self.rows))
        {
            retire(rows);
        }
    }
}

/// Bound the backlog to one list even during rapid navigation.
pub(crate) fn retire(rows: Vec<FileEntry>) {
    use std::sync::{OnceLock, mpsc};
    static QUEUE: OnceLock<mpsc::SyncSender<Vec<FileEntry>>> = OnceLock::new();
    if rows.len() < 65_536 {
        return;
    }
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            while let Ok(rows) = rx.recv() {
                drop(rows);
            }
        });
        tx
    });
    let _ = queue.try_send(rows);
}

impl Entries {
    pub fn set_selected(&mut self, index: usize, selected: bool) -> bool {
        let Some(entry) = self.rows[..self.visible].get(index) else { return false };
        if entry.is_parent || entry.selected.get() == selected { return false; }
        entry.selected.0.store(selected, Ordering::Relaxed);
        if let Some(stats) = self.stats.get_mut() {
            let count = if entry.is_dir { &mut stats.sel_dirs } else { &mut stats.sel_files };
            if selected {
                *count += 1;
                stats.sel_bytes += entry.effective_size();
            } else {
                *count -= 1;
                stats.sel_bytes -= entry.effective_size();
            }
        }
        true
    }

    /// None leaves a row unchanged. Return changed count and whether any row matched.
    pub fn mark(&mut self, mut change: impl FnMut(&FileEntry) -> Option<bool>) -> (usize, bool) {
        let mut changed = 0;
        let mut matched = false;
        for i in 0..self.visible {
            let entry = &self.rows[i];
            if !entry.is_parent && let Some(state) = change(entry) {
                matched = true;
                changed += usize::from(self.set_selected(i, state));
            }
        }
        (changed, matched)
    }

    pub(crate) fn has_readers(&self) -> bool {
        Arc::strong_count(&self.rows) > 1
    }

    pub(crate) fn shared(&self) -> Arc<Vec<FileEntry>> {
        Arc::clone(&self.rows)
    }

    pub(crate) fn is_source(&self, source: &std::sync::Weak<Vec<FileEntry>>) -> bool {
        source.as_ptr() == Arc::as_ptr(&self.rows)
    }

    pub(super) fn restore_flags(&self, flags: &mut [bool]) {
        Self::undo(flags, self.visible, &self.swaps);
    }

    pub(super) fn original_indices(&self) -> Option<Vec<u32>> {
        if self.visible == self.rows.len() {
            return None;
        }
        let mut order: Vec<_> = (0..self.rows.len() as u32).collect();
        Self::undo(&mut order, self.visible, &self.swaps);
        Some(order)
    }

    pub(super) fn reorder(&mut self, order: Vec<u32>, cursor: usize) -> usize {
        let index = order
            .iter()
            .position(|&i| i as usize == cursor)
            .unwrap_or(0);
        let visible = self.visible;
        let flags = (visible < order.len()).then(|| {
            order
                .iter()
                .map(|&i| (i as usize) < visible)
                .collect::<Vec<_>>()
        });
        super::vfs::apply_indices(Arc::make_mut(&mut self.rows).as_mut_slice(), order);
        if let Some(flags) = flags {
            let cursor = flags[..index].iter().filter(|&&b| b).count();
            self.swaps.clear();
            self.visible = self.rows.len();
            let mut keep = flags.into_iter();
            self.filter(|_| keep.next().unwrap());
            cursor
        } else {
            index
        }
    }

    pub(super) fn all(&self) -> &[FileEntry] {
        &self.rows
    }

    pub(super) fn all_mut(&mut self) -> &mut [FileEntry] {
        self.stats.take();
        Arc::make_mut(&mut self.rows).as_mut_slice()
    }

    pub(super) fn filter(&mut self, mut keep: impl FnMut(&FileEntry) -> bool) {
        debug_assert_eq!(self.visible, self.rows.len());
        self.stats.take();
        let mut next = 0;
        let rows = Arc::make_mut(&mut self.rows);
        for i in 0..rows.len() {
            if keep(&rows[i]) {
                if next != i {
                    rows.swap(next, i);
                    self.swaps.push(i);
                }
                next += 1;
            }
        }
        self.visible = next;
    }

    fn undo<T>(rows: &mut [T], visible: usize, swaps: &[usize]) {
        // All retained rows after the first gap moved exactly once.
        for (next, &original) in (0..visible).rev().zip(swaps.iter().rev()) {
            rows.swap(next, original);
        }
    }

    pub(super) fn restore(&mut self) {
        if self.visible == self.rows.len() {
            return;
        }
        self.stats.take();
        Self::undo(
            Arc::make_mut(&mut self.rows).as_mut_slice(),
            self.visible,
            &self.swaps,
        );
        self.swaps.clear();
        self.visible = self.rows.len();
    }

    pub(super) fn snapshot(&self) -> Vec<FileEntry> {
        let mut rows = self.rows.as_ref().clone();
        Self::undo(&mut rows, self.visible, &self.swaps);
        rows
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&FileEntry) -> bool) {
        self.restore();
        self.stats.take();
        Arc::make_mut(&mut self.rows).retain(keep);
        self.visible = self.rows.len();
    }

    pub(super) fn stats(&self) -> Stats {
        *self.stats.get_or_init(|| {
            let mut s = Stats::default();
            for entry in self.iter().filter(|e| !e.is_parent) {
                s.total_dirs += usize::from(entry.is_dir);
                s.total_files += usize::from(!entry.is_dir);
                s.total_bytes += entry.effective_size();
                if entry.selected.get() {
                    s.sel_dirs += usize::from(entry.is_dir);
                    s.sel_files += usize::from(!entry.is_dir);
                    s.sel_bytes += entry.effective_size();
                }
            }
            s
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_marks_update_cached_directory_bytes_once_and_snapshots_stay_independent() {
        let parent = FileEntry::parent_entry(None, 0);
        let folder = FileEntry {
            name: "folder".into(),
            is_parent: false,
            dir_size: Some(123),
            ..parent.clone()
        };
        let mut rows: Entries = vec![parent, folder].into();
        let reader = rows.shared();
        assert_eq!(rows.stats().total_bytes, 123);
        assert!(!rows.set_selected(0, true));
        assert!(rows.set_selected(1, true));
        assert!(!rows.set_selected(1, true));
        let stats = rows.stats.get().unwrap();
        assert_eq!((stats.sel_dirs, stats.sel_files, stats.sel_bytes), (1, 0, 123));
        let snapshot = rows.snapshot();
        assert!(rows.set_selected(1, false));
        assert_eq!(rows.as_ptr(), reader.as_ptr());
        assert_eq!((rows.stats().sel_dirs, rows.stats().sel_bytes), (0, 0));
        assert!(snapshot[1].selected.get());
    }

    #[test]
    fn every_subset_restores_order_marks_and_allocation() {
        let mut rows: Entries = (0..8)
            .map(|size| FileEntry {
                name: format!("item{size}"),
                size,
                is_parent: false,
                is_dir: false,
                ..FileEntry::parent_entry(None, 0)
            })
            .collect();
        let base = rows.as_ptr();
        for mask in 0..256 {
            let included = |size| mask & (1u32 << size) != 0;
            rows.filter(|e| included(e.size));
            let expected: Vec<_> = (0..8).filter(|&size| included(size)).collect();
            assert_eq!(rows.iter().map(|e| e.size).collect::<Vec<_>>(), expected);
            assert_eq!(rows.stats().total_files, expected.len());
            assert_eq!(rows.stats().sel_files, 0);
            assert!(rows.stats.get().is_some());
            let reader = rows.shared();
            assert!(!rows.set_selected(expected.len(), true));
            rows.mark(|_| Some(true));
            assert_eq!(rows.as_ptr(), reader.as_ptr());
            drop(reader);
            assert_eq!(rows.stats().sel_files, expected.len());
            let snapshot = rows.snapshot();
            rows.restore();
            assert_eq!(rows.as_ptr(), base);
            assert_eq!(rows.stats().total_bytes, 28);
            for (i, entry) in rows.iter().enumerate() {
                assert_eq!(entry.size, i as u64);
                assert_eq!(snapshot[i].size, entry.size);
                assert_eq!(snapshot[i].selected.get(), included(entry.size));
                assert_eq!(entry.selected.get(), included(entry.size));
            }
            rows.mark(|_| Some(false));
        }
    }
}
