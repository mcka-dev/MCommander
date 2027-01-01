use crate::theme::Palette;
use egui::Ui;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

const TEXT_WIDTH: u64 = 64 * 1024;

pub(super) struct TextPage {
    pub index: u64,
    pub id: FileId,
    offset: u64,
    end: u64,
    size: u64,
    bom: usize,
    file: File,
}

impl TextPage {
    pub fn has_next(&self) -> bool { self.end < self.size }

    fn open(path: PathBuf, index: u64) -> io::Result<super::Document> {
        use super::Encoding;
        let mut file = locked(&path)?;
        let size = file.metadata()?.len();
        let (_, prefix) = crate::viewer::read_aligned_page(&mut file, size, 0, 65001, TEXT_WIDTH)?;
        // A UTF-8-aligned probe can end halfway through a UTF-16 surrogate pair.
        let cp = match prefix.as_slice() {
            [0xfe, 0xff, ..] => 1201,
            [0xff, 0xfe, ..] => 1200,
            bytes if crate::viewer::looks_binary(bytes) => return Err(io::Error::other("Binary file. Use Hex.")),
            [0xef, 0xbb, 0xbf, ..] => 65001,
            bytes if std::str::from_utf8(bytes).is_ok() => 65001,
            _ => 1252,
        };
        let (offset, mut bytes) = crate::viewer::read_aligned_page(&mut file, size, index, cp, TEXT_WIDTH)?;
        let end = offset + bytes.len() as u64;
        let bom = if index > 0 && matches!(cp, 1200 | 1201) {
            bytes.splice(..0, prefix[..2].iter().copied());
            2
        } else { 0 };
        let id = identity(&file)?;
        let (encoding, text) = match cp {
            1252 => {
                let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&bytes);
                (Some(Encoding::Windows), text.into_owned())
            }
            65001 if index > 0 => match std::str::from_utf8(&bytes) {
                Ok(text) => (Some(Encoding::Utf8(false)), text.to_owned()),
                Err(_) => (None, String::new()),
            },
            _ => super::decode(&bytes),
        };
        if encoding.is_none() {
            return Err(io::Error::other("Page cannot be decoded without loss. Use Hex."));
        }
        let page = Self { index, offset, end, size, file, bom, id };
        Ok(super::Document::decoded(path, bytes, Some(page), encoding, text))
    }

    pub fn snapshot(&self) -> io::Result<Self> {
        Ok(Self { file: self.file.try_clone()?, ..*self })
    }

    pub fn write_to(&mut self, mut output: &mut File, old: &[u8], new: &[u8]) -> io::Result<(u64, u64)> {
        use std::io::Write;
        self.file.rewind()?;
        if io::copy(&mut (&mut self.file).take(self.offset), &mut output)? != self.offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut current = vec![0; old.len() - self.bom];
        self.file.read_exact(&mut current)?;
        if current != old[self.bom..] { return Err(io::Error::other("Page has changed.")); }
        output.write_all(&new[self.bom..])?;
        let end = output.stream_position()?;
        io::copy(&mut self.file, &mut output)?;
        let size = output.stream_position()?;
        Ok((end, size))
    }

    pub fn replace(&mut self, path: &std::path::Path, old: &[u8], new: &[u8]) -> io::Result<()> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.permissions().readonly() || crate::safe_output::is_reparse(&meta)
            || self.id != identity(&locked(path)?)? {
            return Err(io::Error::other("File changed or is read-only. Edits are still open."));
        }
        let (mut output, temp) = crate::archive::temp_output(path.parent().unwrap())?;
        let (end, size) = self.write_to(&mut output, old, new)?;
        output.sync_all()?;
        drop(output);
        let replacement = locked(&temp)?;
        let id = identity(&replacement)?;
        if self.id != identity(&locked(path)?)? { return Err(io::Error::other("File changed.")); }
        crate::safe_output::replace(&temp, path)?;
        self.id = id;
        self.file = replacement;
        self.size = size;
        self.end = end;
        Ok(())
    }
}

fn locked(path: &std::path::Path) -> io::Result<File> {
    use windows::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    OpenOptions::new().read(true).share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0).open(path)
}

pub(super) type FileId = (u32, u32, u32);
pub(super) fn identity(file: &File) -> io::Result<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::GetFileInformationByHandle};
    let mut info = Default::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)?; }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

pub(super) fn text_comparison(paths: [PathBuf;2], index: u64) -> io::Result<super::Comparison> {
    let [a,b] = paths;
    super::Comparison::from_files([TextPage::open(a,index)?, TextPage::open(b,index)?], false)
}

#[test]
fn text_page_edit_keeps_neighbors_and_rejects_replaced_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source");
    let other = dir.path().join("other");
    let mut data = "a".repeat(TEXT_WIDTH as usize - 1);
    data.push_str("Яhello");
    data.push_str(&"b".repeat(TEXT_WIDTH as usize * 2));
    std::fs::write(&path, &data).unwrap();
    std::fs::write(&other, data.replace("hello","world")).unwrap();
    let mut comparison = text_comparison([path.clone(),other.clone()], 1).unwrap();
    assert!(!comparison.hunks.is_empty());
    let doc = &mut comparison.files[0];
    doc.text = doc.text.replacen("hello","текст",1);
    doc.save().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), data.replace("hello","текст"));
    std::fs::rename(&path, dir.path().join("old")).unwrap();
    std::fs::write(&path, "changed").unwrap();
    doc.text.clear();
    assert!(doc.save().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"changed");
}

const WIDTH: u64 = super::HEX_WIDTH as u64;
const PAGE: u64 = 256;
const SCAN_BLOCK: u64 = 64 * 1024;
type Readers = Arc<Mutex<[File; 2]>>;

struct Scan {
    full: bool,
    result: mpsc::Receiver<io::Result<Option<u64>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct View {
    pub sources: [(PathBuf, FileId); 2],
    grid: super::grid::Grid,
    aligned: Vec<super::Row>,
    changes: Vec<super::Hunk>,
    files: Readers,
    lengths: [u64; 2],
    page: u64,
    at: Option<u64>,
    pub identical: bool,
    selected: Option<u64>,
    scroll_to: Option<u64>,
    data: [Vec<u8>; 2],
    swapped: bool,
    input: String,
    status: String,
    scan: Option<Scan>,
}

impl View {
    pub fn open(paths: [PathBuf; 2]) -> io::Result<Self> {
        let [left, right] = paths;
        let files = [locked(&left)?, locked(&right)?];
        let sources = [(left, identity(&files[0])?), (right, identity(&files[1])?)];
        let lengths = [files[0].metadata()?.len(), files[1].metadata()?.len()];
        let files = Arc::new(Mutex::new(files));
        let mut view = Self {
            sources,
            grid: super::grid::Grid::default(),
            aligned: Vec::new(), changes: Vec::new(), swapped: false,
            files, lengths, page: 0, at: None, identical: false, selected: None, scroll_to: None, data: Default::default(),
            input: String::new(), status: String::new(), scan: None,
        };
        view.set_page(0)?;
        Ok(view)
    }

    pub fn text_index(&self) -> u64 { self.selected.unwrap_or(self.page) * WIDTH / TEXT_WIDTH }

    fn rows(&self) -> u64 {
        self.lengths[0].max(self.lengths[1]).div_ceil(WIDTH)
    }

    fn set_page(&mut self, row: u64) -> io::Result<()> {
        let page = row.min(self.rows().saturating_sub(1)) / PAGE * PAGE;
        let mut data = Default::default();
        read_block(&self.files, self.lengths, page * WIDTH, PAGE * WIDTH, &mut data)?;
        self.data = data;
        if self.swapped { self.data.swap(0, 1); }
        self.page = page;
        self.grid.reset_widths();
        let data = self.data.each_ref().map(Vec::as_slice);
        self.changes = super::hex_changes(data);
        self.aligned = super::aligned_rows(&self.changes, data.map(|bytes| bytes.len().div_ceil(super::HEX_WIDTH)), false, 0);
        self.input = format!("0x{:X}", row * WIDTH);
        self.at = None;
        self.scroll_to = Some(row.saturating_sub(self.page).min(PAGE - 1));
        Ok(())
    }

    fn start(&mut self, ctx: &egui::Context, backwards: bool) {
        let last = self.rows().saturating_sub(1);
        let start = self.selected.or(self.at).unwrap_or(if backwards && self.page == 0 { last } else { self.page });
        let (sender, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = cancel.clone();
        let viewport = ctx.viewport_id();
        let ctx = ctx.clone();
        let files = self.files.clone();
        let lengths = self.lengths;
        let skip = self.selected.is_some();
        let full = !skip && start == if backwards { last } else { 0 };
        self.scan = Some(Scan { result, cancel, full });
        self.status = "Scanning for the next difference…".into();
        std::thread::spawn(move || {
            let _ = sender.send(find_difference(&files, lengths, start, backwards, skip, &active));
            ctx.request_repaint_of(viewport);
        });
    }

    pub fn find_first(&mut self, ctx: &egui::Context) {
        self.start(ctx, false);
    }

    fn poll(&mut self) {
        let Some(scan) = &self.scan else { return };
        let result = match scan.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("The comparison stopped early.")),
        };
        let full = scan.full;
        self.scan = None;
        match result {
            Ok(Some(row)) => {
                self.selected = Some(row);
                self.status = match self.set_page(row) {
                    Ok(()) => {
                        let [a, b] = self.data.each_ref().map(|data| row_bytes(data, (row - self.page) * WIDTH));
                        let byte = a.iter().zip(b).take_while(|(a, b)| a == b).count();
                        self.input = format!("0x{:X}", row * WIDTH + byte as u64);
                        format!("Difference at byte offset {}", self.input)
                    }
                    Err(error) => error.to_string(),
                };
            }
            Ok(None) if full => {
                self.identical = true;
                self.status.clear();
            }
            Ok(None) => self.status = "No further difference".into(),
            Err(error) => self.status = error.to_string(),
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        if ui.is_enabled() { self.poll(); }
        super::toolbar::bar(ui, pal, |ui| {
            let button = |label: &'static str| egui::Button::new(label).frame(true).min_size(egui::vec2(0., 24.));
            if ui.add_enabled(self.scan.is_some(), button("Cancel scan")).clicked() {
                self.scan = None;
                self.status = "Scan cancelled".into();
            }
            let mut page = None;
            if ui.add_enabled(self.page > 0, button("Previous page")).clicked() {
                page = Some(self.page.saturating_sub(PAGE));
            }
            if ui.add_enabled(self.page + PAGE < self.rows(), button("Next page")).clicked() {
                page = Some(self.page + PAGE);
            }
            let input = ui.add(crate::text_edit::field(&mut self.input, 116.0).hint_text("Hex offset"));
            let mut target = None;
            if ui.add(button("Go to offset")).clicked() || (input.lost_focus() && crate::dialogs::enter(ui)) {
                let value = self.input.trim();
                let value = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
                match u64::from_str_radix(value, 16) {
                    Ok(offset) if offset < self.lengths[0].max(self.lengths[1]) => {
                        page = Some(offset / WIDTH);
                        target = Some(offset);
                    }
                    _ => self.status = "Enter a hexadecimal offset within the files.".into(),
                }
            }
            if let Some(page) = page {
                self.scan = None;
                self.selected = None;
                self.status = match self.set_page(page) {
                    Ok(()) => {
                        if let Some(offset) = target {
                            self.at = Some(page);
                            self.input = format!("0x{offset:X}");
                            self.grid.target_byte = Some(((page - self.page) as usize, (offset % WIDTH) as usize));
                        }
                        String::new()
                    }
                    Err(error) => error.to_string(),
                };
            }
            let step = super::toolbar::navigation(ui, &mut self.grid.find, true, true, None);
            if step != 0 { self.start(ui.ctx(), step < 0); }
        });
        let status = if self.status.is_empty() { " " } else { &self.status };
        ui.add(egui::Label::new(status).truncate());
        let selected = self.selected.and_then(|row| row.checked_sub(self.page))
            .and_then(|i| self.aligned.get(i as usize))
            .and_then(|row| match row.kind { super::RowKind::Difference(n) => Some(n), _ => None });
        let content = super::grid::Content::Hex(self.data.each_ref().map(Vec::as_slice), self.page * WIDTH, None);
        let action = self.grid.show(ui, pal, &self.aligned, selected, self.scroll_to.take().map(|r| r as usize), content, false, None);
        if action.step != 0 && self.scan.is_none() { self.start(ui.ctx(), action.step < 0); }
        if let Some(n) = action.select {
            self.grid.target_byte = None;
            self.at = None;
            self.selected = Some(self.page + self.changes[n].left.start.max(self.changes[n].right.start) as u64);
            ui.ctx().request_repaint();
        }
        if action.swap {
            self.swapped = !self.swapped;
            self.sources.swap(0, 1);
            self.data.swap(0, 1);
            self.grid.swap(&mut self.aligned, &mut self.changes);
            ui.ctx().request_repaint();
        }
        action.swap
    }
}

fn row_bytes(data: &[u8], offset: u64) -> &[u8] {
    let start = (offset as usize).min(data.len());
    &data[start..(start + WIDTH as usize).min(data.len())]
}

fn read_block(files: &Readers, lengths: [u64; 2], offset: u64, size: u64, data: &mut [Vec<u8>; 2]) -> io::Result<()> {
    let mut files = files.lock().unwrap();
    for (side, file) in files.iter_mut().enumerate() {
        let len = lengths[side].saturating_sub(offset).min(size);
        data[side].resize(len as usize, 0);
        if len != 0 {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data[side])?;
        }
    }
    Ok(())
}

fn find_difference(files: &Readers, lengths: [u64; 2], start: u64, backwards: bool, mut skip: bool, cancel: &AtomicBool)
    -> io::Result<Option<u64>> {
    let total = lengths[0].max(lengths[1]).div_ceil(WIDTH);
    let mut row = start;
    let mut current = u64::MAX;
    let mut data = [Vec::new(), Vec::new()];
    while row < total {
        if cancel.load(Ordering::Relaxed) { return Err(io::ErrorKind::Interrupted.into()); }
        let offset = row * WIDTH;
        let block = offset / SCAN_BLOCK * SCAN_BLOCK;
        if current != block {
            read_block(files, lengths, block, SCAN_BLOCK, &mut data)?;
            if data[0] == data[1] {
                skip = false;
                let first = block / WIDTH;
                row = if backwards { first.checked_sub(1).unwrap_or(total) } else { first + SCAN_BLOCK / WIDTH };
                continue;
            }
            current = block;
        }
        if row_bytes(&data[0], offset - block) == row_bytes(&data[1], offset - block) {
            skip = false;
        } else if !skip {
            return Ok(Some(row));
        }
        row = if backwards { row.checked_sub(1).unwrap_or(total) } else { row + 1 };
    }
    Ok(None)
}

#[cfg(test)]
mod load_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn equal_blocks_end_a_change_and_empty_reads_clear_the_shorter_side() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("a"), dir.path().join("b")];
        let rows = SCAN_BLOCK / WIDTH;
        File::create(&paths[0]).unwrap().set_len(2 * SCAN_BLOCK).unwrap();
        let mut right = File::create(&paths[1]).unwrap();
        right.set_len(3 * SCAN_BLOCK).unwrap();
        right.seek(SeekFrom::Start(SCAN_BLOCK - 1)).unwrap();
        right.write_all(&[1]).unwrap();
        drop(right);
        let view = View::open(paths).unwrap();
        let cancel = AtomicBool::new(false);
        let scan = |row, backward| find_difference(&view.files, view.lengths, row, backward, true, &cancel).unwrap();
        assert_eq!(scan(rows - 1, false), Some(2 * rows));
        assert_eq!(scan(3 * rows - 1, true), Some(rows - 1));
        assert_eq!(scan(rows - 1, true), None);
    }

    #[test]
    fn scans_large_files_in_both_directions_and_finds_an_unmatched_tail() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("left"), dir.path().join("right")];
        let length = 9 * 1024 * 1024;
        let difference = length - 49;
        File::create(&paths[0]).unwrap().set_len(length).unwrap();
        let mut right = File::create(&paths[1]).unwrap();
        right.set_len(length + 1).unwrap();
        right.seek(SeekFrom::Start(difference)).unwrap();
        right.write_all(&[1]).unwrap();
        drop(right);

        let mut view = View::open(paths).unwrap();
        let cancel = AtomicBool::new(false);
        let find = |row, backward, skip| find_difference(&view.files, view.lengths, row, backward, skip, &cancel).unwrap();
        let first = difference / WIDTH;
        let tail = length / WIDTH;
        assert_eq!(find(0, false, false), Some(first));
        assert_eq!(find(first, false, true), Some(tail));
        assert_eq!(find(tail, true, true), Some(first));
        assert_eq!(find(first, true, true), None);
        view.set_page(first).unwrap();
        assert_eq!(view.scroll_to, Some(first % PAGE));
        view.swapped = true;
        view.set_page(tail).unwrap();
        assert_eq!(view.data[0].len(), view.data[1].len() + 1);
        assert_eq!(view.aligned.last().unwrap().index[1], None);
        view.set_page(first).unwrap();
        assert_eq!(view.data[0][(difference % (PAGE * WIDTH)) as usize], 1);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(find_difference(&view.files, view.lengths, 0, false, false, &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
