use crate::theme::Palette;
use egui::{Key, Modifiers, RichText, Ui};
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
        let cp = match super::decode(&prefix).0 {
            Some(Encoding::Utf16(true)) => 1201,
            Some(Encoding::Utf16(false)) => 1200,
            Some(Encoding::Utf8(_)) => 65001,
            Some(Encoding::Windows) => 1252,
            None => return Err(io::Error::other("Binary file. Use Hex.")),
        };
        let (offset, mut bytes) = crate::viewer::read_aligned_page(&mut file, size, index, cp, TEXT_WIDTH)?;
        let end = offset + bytes.len() as u64;
        let bom = if index > 0 && matches!(cp, 1200 | 1201) {
            bytes.splice(..0, prefix[..2].iter().copied());
            2
        } else { 0 };
        let mut doc = super::Document::from_bytes(path, bytes, Some(Self { index, offset, end, size, file, bom }))?;
        if doc.encoding.is_none() || cp == 65001 && matches!(doc.encoding, Some(Encoding::Windows)) {
            return Err(io::Error::other("Page cannot be decoded without loss. Use Hex."));
        }
        if cp == 1252 { doc.encoding = Some(Encoding::Windows); }
        Ok(doc)
    }

    pub fn replace(&mut self, path: &std::path::Path, old: &[u8], new: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.permissions().readonly() || crate::safe_output::is_reparse(&meta)
            || identity(&self.file)? != identity(&locked(path)?)? {
            return Err(io::Error::other("File changed or is read-only. Edits are still open."));
        }
        let (mut output, temp) = crate::archive::temp_output(path.parent().unwrap())?;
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
        output.sync_all()?;
        drop(output);
        let replacement = locked(&temp)?;
        if identity(&self.file)? != identity(&locked(path)?)? { return Err(io::Error::other("File changed.")); }
        crate::safe_output::replace(&temp, path)?;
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

fn identity(file: &File) -> io::Result<(u32,u32,u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::GetFileInformationByHandle};
    let mut info = Default::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)?; }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

pub(super) fn text_comparison(paths: [PathBuf;2], index: u64) -> io::Result<super::Comparison> {
    let [a,b] = paths;
    super::Comparison::from_files([TextPage::open(a,index)?, TextPage::open(b,index)?])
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

const WIDTH: u64 = 16;
const PAGE: u64 = 256;
const SCAN_BLOCK: u64 = 64 * 1024;
type Readers = Arc<Mutex<[File; 2]>>;

struct Scan {
    result: mpsc::Receiver<io::Result<Option<u64>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct View {
    files: Readers,
    lengths: [u64; 2],
    page: u64,
    first: Option<u64>,
    selected: Option<u64>,
    scroll_to: Option<u64>,
    data: [Vec<u8>; 2],
    input: String,
    status: String,
    scan: Option<Scan>,
}

impl View {
    pub fn open(paths: [PathBuf; 2]) -> io::Result<Self> {
        let [left, right] = paths;
        let files = [locked(&left)?, locked(&right)?];
        let lengths = [files[0].metadata()?.len(), files[1].metadata()?.len()];
        let files = Arc::new(Mutex::new(files));
        let mut view = Self {
            files, lengths, page: 0, first: None, selected: None, scroll_to: None, data: Default::default(),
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
        self.page = row.min(self.rows().saturating_sub(1)) / PAGE * PAGE;
        self.data = read_block(&self.files, self.lengths, self.page * WIDTH, PAGE * WIDTH)?;
        self.input = format!("{:X}", self.page * WIDTH);
        self.scroll_to = Some(row.saturating_sub(self.page).min(PAGE - 1));
        Ok(())
    }

    fn start(&mut self, ctx: &egui::Context, backwards: bool) {
        let start = self.selected.unwrap_or_else(|| if backwards && self.page == 0 { self.rows().saturating_sub(1) } else { self.page });
        let (sender, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = cancel.clone();
        let ctx = ctx.clone();
        let files = self.files.clone();
        let lengths = self.lengths;
        let skip = self.selected.is_some();
        self.scan = Some(Scan { result, cancel });
        self.status = "Scanning for the next difference…".into();
        std::thread::spawn(move || {
            let _ = sender.send(find_difference(&files, lengths, start, backwards, skip, &active));
            ctx.request_repaint();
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
        self.scan = None;
        match result {
            Ok(Some(row)) => {
                if self.first.is_none() { self.first = Some(row); }
                self.selected = Some(row);
                self.status = self.set_page(row).err().map_or_else(
                    || format!("Difference at byte offset {:X}", row * WIDTH),
                    |error| error.to_string(),
                );
            }
            Ok(None) if self.first.is_none() && self.page == 0 => self.status = "Files are identical".into(),
            Ok(None) => self.status = "No further difference".into(),
            Err(error) => self.status = error.to_string(),
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, pal: &Palette) {
        self.poll();
        ui.horizontal_wrapped(|ui| {
            let previous = ui.button("Previous difference").clicked()
                || ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowUp));
            let next = ui.button("Next difference").clicked()
                || ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowDown));
            if previous || next { self.start(ui.ctx(), previous); }
            if ui.add_enabled(self.scan.is_some(), egui::Button::new("Cancel scan")).clicked() {
                self.scan = None;
                self.status = "Scan cancelled".into();
            }
            let mut page = None;
            if ui.add_enabled(self.page > 0, egui::Button::new("Previous page")).clicked() {
                page = Some(self.page.saturating_sub(PAGE));
            }
            if ui.add_enabled(self.page + PAGE < self.rows(), egui::Button::new("Next page")).clicked() {
                page = Some(self.page + PAGE);
            }
            ui.add(crate::text_edit::field(&mut self.input, 116.0).hint_text("Hex offset"));
            if ui.button("Go to offset").clicked() {
                match u64::from_str_radix(self.input.trim().trim_start_matches("0x"), 16) {
                    Ok(offset) if offset / WIDTH < self.rows() => page = Some(offset / WIDTH),
                    _ => self.status = "Enter a hexadecimal offset within the files.".into(),
                }
            }
            if let Some(page) = page {
                self.scan = None;
                self.selected = None;
                self.status = self.set_page(page).err().map_or_else(String::new, |error| error.to_string());
            }
        });
        if !self.status.is_empty() { ui.label(&self.status); }
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
        let count = self.rows().saturating_sub(self.page).min(PAGE) as usize;
        let mut area = egui::ScrollArea::both().max_height((ui.available_height() - 34.0).max(64.0));
        if let Some(row) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(row as f32 * (row_height + ui.spacing().item_spacing.y));
        }
        area.show_rows(ui, row_height, count, |ui, visible| {
            for index in visible {
                let offset = self.page + index as u64;
                let [left, right] = self.data.each_ref().map(|bytes| row_bytes(bytes, index as u64 * WIDTH));
                let color = if left != right { pal.accent } else { pal.text };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{:012X}", offset * WIDTH)).monospace().color(color));
                    for bytes in [left, right] {
                        let text = (0..WIDTH as usize).map(|i| bytes.get(i).map_or("  ".into(), |byte| format!("{byte:02X}")))
                            .collect::<Vec<_>>().join(" ");
                        ui.label(RichText::new(text).monospace().color(color));
                    }
                });
            }
        });
    }
}

fn row_bytes(data: &[u8], offset: u64) -> &[u8] {
    let start = (offset as usize).min(data.len());
    &data[start..(start + WIDTH as usize).min(data.len())]
}

fn read_block(files: &Readers, lengths: [u64; 2], offset: u64, size: u64) -> io::Result<[Vec<u8>; 2]> {
    let mut files = files.lock().unwrap();
    let mut data = [Vec::new(), Vec::new()];
    for (side, file) in files.iter_mut().enumerate() {
        let len = lengths[side].saturating_sub(offset).min(size);
        if len != 0 {
            data[side].resize(len as usize, 0);
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data[side])?;
        }
    }
    Ok(data)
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
            data = read_block(files, lengths, block, SCAN_BLOCK)?;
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
mod tests {
    use super::*;
    use std::io::Write;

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
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(find_difference(&view.files, view.lengths, 0, false, false, &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
