use super::{FileEntry, Stats};
use std::cell::OnceCell;
use std::ops::{Index, IndexMut};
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

/// Sorting and filtering change only the mapping from display to storage.
#[derive(Debug, Default)]
pub struct Entries {
    rows: Arc<Vec<FileEntry>>,
    order: Order,
    stats: OnceCell<Stats>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Order {
    sorted: Option<Arc<Vec<u32>>>,
    single_key: Option<super::SortSpec>,
    filtered: Option<Arc<Vec<u32>>>,
}

impl Order {
    fn visible(&self) -> Option<&Arc<Vec<u32>>> {
        self.filtered.as_ref().or(self.sorted.as_ref())
    }

    pub(super) fn sort(&self, rows: &[FileEntry], spec: &super::vfs::SortOrder) -> Option<Self> {
        let sorted = spec.indices(rows, self.sorted.as_deref().cloned(), self.single_key)?;
        let filtered = self.filtered.as_ref().map(|old| {
            let mut keep = vec![false; rows.len()];
            for &i in old.iter() { keep[i as usize] = true; }
            Arc::new(sorted.iter().copied().filter(|&i| keep[i as usize]).collect())
        });
        let single_key = spec.secondary.is_empty().then_some(spec.primary);
        Some(Self { sorted: Some(Arc::new(sorted)), filtered, single_key })
    }
}

/// A weak identity detects replacement without retaining old listings.
pub(crate) struct Source {
    rows: std::sync::Weak<Vec<FileEntry>>,
    order: Option<std::sync::Weak<Vec<u32>>>,
}

impl From<Vec<FileEntry>> for Entries {
    fn from(rows: Vec<FileEntry>) -> Self {
        Self { rows: Arc::new(rows), order: Order::default(), stats: OnceCell::new() }
    }
}

impl FromIterator<FileEntry> for Entries {
    fn from_iter<I: IntoIterator<Item = FileEntry>>(iter: I) -> Self {
        Vec::from_iter(iter).into()
    }
}

impl Index<usize> for Entries {
    type Output = FileEntry;

    fn index(&self, i: usize) -> &FileEntry {
        &self.rows[self.physical(i)]
    }
}

impl IndexMut<usize> for Entries {
    fn index_mut(&mut self, i: usize) -> &mut FileEntry {
        let index = self.physical(i);
        &mut self.all_mut()[index]
    }
}

#[cfg(test)]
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
    fn physical(&self, i: usize) -> usize {
        self.order.visible().map_or(i, |map| map[i] as usize)
    }

    pub fn len(&self) -> usize {
        self.order.visible().map_or(self.rows.len(), |map| map.len())
    }

    pub fn is_empty(&self) -> bool { self.len() == 0 }

    pub fn get(&self, i: usize) -> Option<&FileEntry> {
        (i < self.len()).then(|| &self[i])
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &FileEntry> + ExactSizeIterator + Clone {
        (0..self.len()).map(|i| &self[i])
    }

    #[cfg(test)]
    pub fn as_ptr(&self) -> *const FileEntry { self.rows.as_ptr() }

    #[cfg(test)]
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, FileEntry> {
        assert!(self.order.filtered.is_none());
        self.ordered_mut().iter_mut()
    }

    pub fn swap(&mut self, a: usize, b: usize) {
        let (a, b) = (self.physical(a), self.physical(b));
        self.all_mut().swap(a, b);
    }

    pub fn set_selected(&mut self, index: usize, selected: bool) -> bool {
        if index >= self.len() { return false; }
        let entry = &self.rows[self.physical(index)];
        if entry.is_parent || entry.selected.get() == selected { return false; }
        entry.selected.0.store(selected, Ordering::Relaxed);
        if let Some(stats) = self.stats.get_mut() {
            let count = if entry.is_dir { &mut stats.sel_dirs } else { &mut stats.sel_files };
            if selected {
                *count += 1;
                stats.sel_bytes += entry.effective_size();
                stats.sel_incomplete += usize::from(entry.incomplete_size());
            } else {
                *count -= 1;
                stats.sel_bytes -= entry.effective_size();
                stats.sel_incomplete -= usize::from(entry.incomplete_size());
            }
        }
        true
    }

    /// None leaves a row unchanged. Return changed count and whether any row matched.
    pub fn mark(&mut self, mut change: impl FnMut(&FileEntry) -> Option<bool>) -> (usize, bool) {
        let mut changed = 0;
        let mut matched = false;
        for i in 0..self.len() {
            let entry = &self[i];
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

    pub(crate) fn source(&self) -> Source {
        Source { rows: Arc::downgrade(&self.rows), order: self.order.visible().map(Arc::downgrade) }
    }

    pub(crate) fn is_source(&self, source: &Source) -> bool {
        source.rows.as_ptr() == Arc::as_ptr(&self.rows)
            && source.order.as_ref().map(|o| o.as_ptr()) == self.order.visible().map(Arc::as_ptr)
    }

    pub(super) fn order(&self) -> Order { self.order.clone() }

    pub(crate) fn search_rows(&self, all: bool) -> Self {
        let order = if all { Order::default() } else { self.order.clone() };
        Self { rows: self.shared(), order, stats: OnceCell::new() }
    }

    pub(super) fn reorder(&mut self, order: Order, cursor: usize) -> usize {
        let focus = (cursor < self.len()).then(|| self.physical(cursor) as u32);
        self.order = order;
        focus.and_then(|id| self.order.visible()?.iter().position(|&i| i == id)).unwrap_or(0)
    }

    pub(crate) fn all(&self) -> &[FileEntry] {
        &self.rows
    }

    pub(super) fn all_mut(&mut self) -> &mut [FileEntry] {
        self.stats.take();
        self.order.single_key = None;
        Arc::make_mut(&mut self.rows).as_mut_slice()
    }

    pub(super) fn filter(&mut self, mut keep: impl FnMut(usize, &FileEntry) -> bool) {
        debug_assert!(self.order.filtered.is_none());
        self.stats.take();
        assert!(self.rows.len() <= u32::MAX as usize, "listing exceeds index capacity");
        let indices: Vec<_> = (0..self.rows.len())
            .map(|i| self.physical(i))
            .filter(|&i| keep(i, &self.rows[i]))
            .map(|i| i as u32)
            .collect();
        if indices.len() != self.rows.len() {
            self.order.filtered = Some(Arc::new(indices));
        }
    }

    pub(super) fn restore(&mut self) {
        if self.order.filtered.take().is_some() { self.stats.take(); }
    }

    pub(super) fn snapshot(&self) -> Vec<FileEntry> {
        match &self.order.sorted {
            Some(order) => order.iter().map(|&i| self.rows[i as usize].clone()).collect(),
            None => self.rows.as_ref().clone(),
        }
    }

    /// Only operations changing the actual listing need contiguous ordered rows.
    pub(super) fn ordered_mut(&mut self) -> &mut Vec<FileEntry> {
        self.restore();
        self.stats.take();
        self.order.single_key = None;
        let rows = Arc::make_mut(&mut self.rows);
        if let Some(order) = self.order.sorted.take() {
            super::vfs::apply_indices(rows, Arc::unwrap_or_clone(order));
        }
        rows
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&FileEntry) -> bool) {
        self.ordered_mut().retain(keep);
    }

    pub(super) fn stats(&self) -> Stats {
        *self.stats.get_or_init(|| {
            let mut s = Stats::default();
            for entry in self.iter().filter(|e| !e.is_parent) {
                s.total_dirs += usize::from(entry.is_dir);
                s.total_files += usize::from(!entry.is_dir);
                s.total_bytes += entry.effective_size();
                s.total_incomplete += usize::from(entry.incomplete_size());
                if entry.selected.get() {
                    s.sel_dirs += usize::from(entry.is_dir);
                    s.sel_files += usize::from(!entry.is_dir);
                    s.sel_bytes += entry.effective_size();
                    s.sel_incomplete += usize::from(entry.incomplete_size());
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
            dir_size: Some(crate::vfs::DirectorySize::Partial(123)),
            ..parent.clone()
        };
        let mut rows: Entries = vec![parent, folder].into();
        let reader = rows.shared();
        assert_eq!(rows.stats().total_bytes, 123);
        assert_eq!(rows.stats().total_incomplete, 1);
        assert!(!rows.set_selected(0, true));
        assert!(rows.set_selected(1, true));
        assert!(!rows.set_selected(1, true));
        let stats = rows.stats.get().unwrap();
        assert_eq!((stats.sel_dirs, stats.sel_files, stats.sel_bytes), (1, 0, 123));
        assert_eq!(stats.sel_incomplete, 1);
        let snapshot = rows.snapshot();
        assert!(rows.set_selected(1, false));
        assert_eq!(rows.as_ptr(), reader.as_ptr());
        assert_eq!((rows.stats().sel_dirs, rows.stats().sel_bytes), (0, 0));
        assert_eq!(rows.stats().sel_incomplete, 0);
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
            rows.filter(|_, e| included(e.size));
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
