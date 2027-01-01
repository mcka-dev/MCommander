use super::{FileEntry, Stats};
use std::cell::OnceCell;
use std::ops::{Deref, DerefMut};

/// Visible rows are a stable prefix. Keep hidden rows in the same allocation
/// and undo the swaps in reverse order when changing the filter.
#[derive(Clone, Debug, Default)]
pub struct Entries {
    rows: Vec<FileEntry>,
    visible: usize,
    swaps: Vec<usize>,
    stats: OnceCell<Stats>,
}

impl From<Vec<FileEntry>> for Entries {
    fn from(rows: Vec<FileEntry>) -> Self {
        Self {
            visible: rows.len(),
            rows,
            ..Self::default()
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
        &mut self.rows[..self.visible]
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

impl Entries {
    pub(super) fn retire(self, background_listing: bool) {
        if background_listing && self.rows.len() >= 65_536 {
            // Releasing many filenames can stall the UI after a refresh.
            std::thread::spawn(move || drop(self));
        }
    }

    pub(super) fn all(&self) -> &[FileEntry] {
        &self.rows
    }

    pub(super) fn all_mut(&mut self) -> &mut [FileEntry] {
        self.stats.take();
        &mut self.rows
    }

    pub(super) fn filter(&mut self, keep: impl Fn(&FileEntry) -> bool) {
        debug_assert_eq!(self.visible, self.rows.len());
        self.stats.take();
        let mut next = 0;
        for i in 0..self.rows.len() {
            if keep(&self.rows[i]) {
                if next != i {
                    self.rows.swap(next, i);
                    self.swaps.push(i);
                }
                next += 1;
            }
        }
        self.visible = next;
    }

    fn undo(rows: &mut [FileEntry], visible: usize, swaps: &[usize]) {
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
        Self::undo(&mut self.rows, self.visible, &self.swaps);
        self.swaps.clear();
        self.visible = self.rows.len();
    }

    pub(super) fn snapshot(&self) -> Vec<FileEntry> {
        let mut rows = self.rows.clone();
        Self::undo(&mut rows, self.visible, &self.swaps);
        rows
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&FileEntry) -> bool) {
        self.restore();
        self.stats.take();
        self.rows.retain(keep);
        self.visible = self.rows.len();
    }

    pub(super) fn stats(&self) -> Stats {
        *self.stats.get_or_init(|| {
            let mut s = Stats::default();
            for entry in self.iter().filter(|e| !e.is_parent) {
                s.total_dirs += usize::from(entry.is_dir);
                s.total_files += usize::from(!entry.is_dir);
                s.total_bytes += entry.effective_size();
                if entry.selected {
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
            for entry in &mut rows {
                entry.selected = true;
            }
            assert_eq!(rows.stats().sel_files, expected.len());
            let snapshot = rows.snapshot();
            rows.restore();
            assert_eq!(rows.as_ptr(), base);
            assert_eq!(rows.stats().total_bytes, 28);
            for (i, entry) in rows.iter_mut().enumerate() {
                assert_eq!(entry.size, i as u64);
                assert_eq!(snapshot[i].size, entry.size);
                assert_eq!(snapshot[i].selected, included(entry.size));
                assert_eq!(entry.selected, included(entry.size));
                entry.selected = false;
            }
        }
    }
}
