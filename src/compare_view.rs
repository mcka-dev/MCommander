use crate::theme::Palette;
use egui::Ui;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
mod external;
mod large;
mod grid;
mod find;
mod toolbar;
mod context;
mod history;
mod window;
pub(crate) use window::CompareWindow;

const READ_LIMIT: u64 = 8 * 1024 * 1024;
const EDIT_LIMIT: usize = 1024 * 1024;
const HEX_WIDTH: usize = 16;

pub(crate) fn panel_files(active: &crate::panel::Tab, other: &crate::panel::Tab) -> Option<[PathBuf; 2]> {
    let mut marked = active.entries.iter().filter(|e| e.selected.get() && !e.is_dir);
    let selected = marked.next();
    let first = selected.or_else(|| active.cursor_entry().filter(|e| !e.is_dir))?;
    let left = active.loc.child_path(first)?;
    if let Some(second) = marked.next() {
        return Some([left, active.loc.child_path(second)?]);
    }
    let explicit = selected.and_then(|_| other.entries.iter().find(|e| e.selected.get() && !e.is_dir));
    let right = explicit.or_else(|| {
        let candidate = &other.entries[other.index_of(&first.name)?];
        (!candidate.is_dir && other.loc.child_path(candidate)? != left).then_some(candidate)
    }).or_else(|| other.cursor_entry().filter(|e| !e.is_dir))?;
    Some([left, other.loc.child_path(right)?])
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    left: Range<usize>,
    right: Range<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RowKind {
    Equal,
    Difference(usize),
    Folded(usize),
}

#[derive(Clone, Copy, Debug)]
struct Row {
    index: [Option<usize>; 2],
    kind: RowKind,
}

#[derive(Clone, Copy)]
enum Encoding { Utf8(bool), Utf16(bool), Windows }

struct Document {
    page: Option<large::TextPage>,
    path: PathBuf,
    original: Arc<Vec<u8>>,
    encoding: Option<Encoding>,
    newline: &'static str,
    baseline: String,
    text: String,
}

impl Document {
    fn open(path: PathBuf) -> io::Result<Self> {
        let original = read_bounded(&path)?;
        Self::from_bytes(path, original, None)
    }

    fn from_bytes(path: PathBuf, original: Vec<u8>, page: Option<large::TextPage>) -> io::Result<Self> {
        let (encoding, text) = decode(&original);
        Ok(Self::decoded(path, original, page, encoding, text))
    }

    fn decoded(path: PathBuf, original: Vec<u8>, page: Option<large::TextPage>, encoding: Option<Encoding>, text: String) -> Self {
        let pairs = text.match_indices("\r\n").count();
        let cr = text.match_indices('\r').count().saturating_sub(pairs);
        let lf = text.match_indices('\n').count().saturating_sub(pairs);
        let newline = if pairs > 0 && pairs >= cr.max(lf) { "\r\n" } else if cr > lf { "\r" } else { "\n" };
        let text = if pairs > 0 { text.replace("\r\n", "\n") } else { text };
        let text = if cr > 0 { text.replace('\r', "\n") } else { text };
        Self { page, path, original: Arc::new(original), encoding, newline, baseline: text.clone(), text }
    }

    fn changed(&self) -> bool { self.text != self.baseline }

    fn bom_label(&self) -> Option<&'static str> {
        if self.page.as_ref().is_some_and(|page| page.index != 0) { return None; }
        match self.original.as_slice() {
            [0xEF, 0xBB, 0xBF, ..] => Some("UTF-8 BOM"),
            [0xFF, 0xFE, ..] => Some("UTF-16 LE BOM"),
            [0xFE, 0xFF, ..] => Some("UTF-16 BE BOM"),
            _ => None,
        }
    }

    fn encoded(&self) -> io::Result<Vec<u8>> {
        let rendered = self.text.replace('\n', self.newline);
        let new_bytes = match self.encoding.ok_or_else(|| io::Error::other("Binary files cannot be edited in this view"))? {
            Encoding::Utf8(bom) => {
                let mut bytes = if bom { vec![0xEF, 0xBB, 0xBF] } else { Vec::new() };
                bytes.extend_from_slice(rendered.as_bytes());
                bytes
            }
            Encoding::Utf16(big_endian) => {
                let mut bytes = if big_endian { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
                bytes.extend(rendered.encode_utf16().flat_map(|ch| if big_endian { ch.to_be_bytes() } else { ch.to_le_bytes() }));
                bytes
            }
            Encoding::Windows => {
                let (bytes, _, replaced) = encoding_rs::WINDOWS_1252.encode(&rendered);
                if replaced { return Err(io::Error::other("The file encoding cannot represent the new text")); }
                bytes.into_owned()
            }
        };
        Ok(new_bytes)
    }

    fn save(&mut self) -> io::Result<()> {
        if !self.changed() { return Ok(()); }
        let new_bytes = self.encoded()?;
        if let Some(page) = &mut self.page {
            page.replace(&self.path, &self.original, &new_bytes)?;
            self.baseline.clone_from(&self.text);
            self.original = Arc::new(new_bytes);
            return Ok(());
        }
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let (mut file, temp) = crate::archive::temp_output(dir)?;
        file.write_all(&new_bytes)?;
        let meta = self.path.symlink_metadata()?;
        if !meta.is_file() || crate::safe_output::is_reparse(&meta) {
            return Err(io::Error::other("The file has changed since comparison. Your edits are still open."));
        }
        file.set_permissions(meta.permissions())?;
        file.sync_all()?;
        drop(file);
        if read_bounded(&self.path)? != *self.original {
            return Err(io::Error::other("The file has changed since comparison. Your edits are still open."));
        }
        crate::safe_output::replace(&temp, &self.path)?;
        self.baseline.clone_from(&self.text);
        self.original = Arc::new(new_bytes);
        Ok(())
    }
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(READ_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > READ_LIMIT {
        return Err(io::Error::other("Files larger than 8 MiB cannot be edited or compared in this window yet"));
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> (Option<Encoding>, String) {
    for (bom, encoding, big_endian) in [(&[0xFF, 0xFE][..], encoding_rs::UTF_16LE, false), (&[0xFE, 0xFF][..], encoding_rs::UTF_16BE, true)] {
        if let Some(text) = bytes.strip_prefix(bom) {
            let (decoded, malformed) = encoding.decode_without_bom_handling(text);
            return if malformed { (None, String::new()) } else { (Some(Encoding::Utf16(big_endian)), decoded.into_owned()) };
        }
    }
    if crate::viewer::looks_binary(bytes) { return (None, String::new()); }
    let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let text = if bom { &bytes[3..] } else { bytes };
    if let Ok(text) = std::str::from_utf8(text) {
        (Some(Encoding::Utf8(bom)), text.to_owned())
    } else if bom {
        (None, String::new())
    } else {
        (Some(Encoding::Windows), encoding_rs::WINDOWS_1252.decode_without_bom_handling(text).0.into_owned())
    }
}

struct Comparison {
    files: [Document; 2],
    hunks: Vec<Hunk>,
    rows: Vec<Row>,
    offsets: [Vec<usize>; 2],
    binary: bool,
    same_bytes: bool,
    editable: bool,
    current: usize,
    show_changed: bool,
    context_lines: usize,
    case_sensitive: bool,
    ignore_spaces: bool,
    ignore_frequent: bool,
    editing: bool,
    scroll_to: Option<usize>,
    undo: Vec<history::Change>,
    redo: Vec<history::Change>,
    grid: grid::Grid,
    anchor: Option<[usize; 2]>,
}

impl Comparison {
    fn open(paths: [PathBuf; 2], force_binary: bool) -> io::Result<Self> {
        let [left, right] = paths;
        Self::from_files([Document::open(left)?, Document::open(right)?], force_binary)
    }

    fn from_files(files: [Document; 2], force_binary: bool) -> io::Result<Self> {
        let text = files.iter().all(|file| file.encoding.is_some());
        let binary = force_binary || !text;
        let same_bytes = files[0].original == files[1].original;
        // Saving a document that grew past the opening limit must not disable its history.
        let editable = text && files.iter().all(|f| f.original.len() <= EDIT_LIMIT);
        let mut comparison = Self {
            files, binary, same_bytes, editable, hunks: Vec::new(), rows: Vec::new(), offsets: [Vec::new(), Vec::new()],
            current: 0, show_changed: false, editing: false, scroll_to: None, undo: Vec::new(), redo: Vec::new(),
            context_lines: 0, case_sensitive: true, ignore_spaces: false, ignore_frequent: false,
            grid: grid::Grid::default(), anchor: None,
        };
        comparison.rebuild();
        Ok(comparison)
    }

    fn can_decode(&self) -> bool {
        self.files.iter().all(|file| file.encoding.is_some())
    }

    fn save_side(&mut self, side: usize) -> io::Result<()> {
        self.files[side].save()?;
        self.same_bytes = self.files[0].original == self.files[1].original;
        Ok(())
    }

    fn rebuild(&mut self) {
        let filtered = self.show_changed && !self.editing;
        self.grid.reset_widths();
        if self.binary {
            let data = self.files.each_ref().map(|file| file.original.as_slice());
            self.hunks = hex_changes(data);
            self.rows = aligned_rows(&self.hunks, data.map(|bytes| bytes.len().div_ceil(HEX_WIDTH)), filtered, self.context_lines);
        } else {
            self.offsets = self.files.each_ref().map(|file| {
                std::iter::once(0).chain(file.text.match_indices('\n').map(|(index, _)| index + 1)).collect()
            });
            let [a, b] = self.files.each_ref().map(|file| lines(&file.text));
            self.hunks = if self.case_sensitive && !self.ignore_spaces {
                self.compare_lines(&a, &b)
            } else {
                let normalized = [&a, &b].map(|lines| lines.iter()
                    .map(|line| comparison_line(line, self.case_sensitive, self.ignore_spaces)).collect::<Vec<_>>());
                let [left, right] = normalized.each_ref().map(|lines| lines.iter().map(String::as_str).collect::<Vec<_>>());
                self.compare_lines(&left, &right)
            };
            self.rows = aligned_rows(&self.hunks, [a.len(), b.len()], filtered, self.context_lines);
        }
        self.current = self.current.min(self.hunks.len().saturating_sub(1));
    }

    fn compare_lines(&self, a: &[&str], b: &[&str]) -> Vec<Hunk> {
        let Some([l, r]) = self.anchor.filter(|[l,r]| *l < a.len() && *r < b.len()) else {
            return text_changes(a, b, self.ignore_frequent);
        };
        let mut blocks = text_changes(&a[..l], &b[..r], self.ignore_frequent);
        if a[l] != b[r] {
            blocks.push(Hunk { left: l..l+1, right: r..r+1 });
        }
        for block in text_changes(&a[l+1..], &b[r+1..], self.ignore_frequent) {
            let shift = |range: Range<usize>, offset| range.start + offset..range.end + offset;
            blocks.push(Hunk { left: shift(block.left, l + 1), right: shift(block.right, r + 1) });
        }
        blocks
    }

    fn resync(&mut self, anchor: [usize; 2]) {
        self.anchor = Some(anchor);
        self.grid.editors_initialized = false;
        self.show_changed = false;
        self.rebuild();
        self.scroll_to = self.rows.iter().position(|row| row.index == anchor.map(Some));
        self.current = self.hunks.iter().position(|h| h.left.start >= anchor[0] && h.right.start >= anchor[1])
            .unwrap_or(self.hunks.len().saturating_sub(1));
    }

    fn swap(&mut self) {
        self.files.swap(0, 1);
        self.offsets.swap(0, 1);
        if let Some(anchor) = &mut self.anchor { anchor.swap(0, 1); }
        for undo in self.undo.iter_mut().chain(&mut self.redo) {
            undo.side = 1 - undo.side;
            if let Some(anchor) = &mut undo.anchor { anchor.swap(0, 1); }
        }
        self.grid.swap(&mut self.rows, &mut self.hunks);
    }

    fn copy_hunk(&mut self, to: usize) {
        let Some(hunk) = self.hunks.get(self.current) else { return; };
        // Include the following newline, or the preceding one for a block at EOF.
        let bytes = |side: usize, lines: &Range<usize>| {
            let offsets = &self.offsets[side];
            let length = self.files[side].text.len();
            if lines.is_empty() {
                let at = offsets.get(lines.start).copied().unwrap_or(length);
                at..at
            } else if let Some(&end) = offsets.get(lines.end) {
                offsets[lines.start]..end
            } else {
                offsets[lines.start].saturating_sub(1)..length
            }
        };
        let [left, right] = [bytes(0, &hunk.left), bytes(1, &hunk.right)];
        let [a, b] = &mut self.files;
        let (target, range, replacement) = if to == 0 {
            (&mut a.text, left, &b.text[right])
        } else {
            (&mut b.text, right, &a.text[left])
        };
        let patch = history::Patch::replace(target, range, replacement);
        self.record(to, vec![patch]);
        self.rebuild();
        self.jump(0);
    }

    fn jump(&mut self, step: isize) {
        self.current = self.current.saturating_add_signed(step).min(self.hunks.len().saturating_sub(1));
        self.scroll_to = self.rows.iter().position(|row| row.kind == RowKind::Difference(self.current));
    }
}

fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() { Vec::new() } else { text.split('\n').collect() }
}

fn hex_changes(data: [&[u8]; 2]) -> Vec<Hunk> {
    let [mut left, mut right] = data.map(|bytes| bytes.chunks(HEX_WIDTH));
    let [a, b] = [left.len(), right.len()];
    let mut changes = Vec::new();
    let mut start = None;
    for i in 0..=a.max(b) {
        if left.next() != right.next() {
            start.get_or_insert(i);
        } else if let Some(start) = start.take() {
            changes.push(Hunk { left: start.min(a)..i.min(a), right: start.min(b)..i.min(b) });
        }
    }
    changes
}

fn comparison_line(line: &str, case_sensitive: bool, ignore_spaces: bool) -> String {
    let line = if ignore_spaces {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        line.to_owned()
    };
    if case_sensitive { line } else { line.to_lowercase() }
}

fn text_changes(left: &[&str], right: &[&str], ignore_frequent: bool) -> Vec<Hunk> {
    let prefix = left.iter().zip(right).take_while(|(a, b)| a == b).count();
    let suffix = left[prefix..].iter().rev().zip(right[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
    let a = &left[prefix..left.len() - suffix];
    let b = &right[prefix..right.len() - suffix];
    if a.is_empty() && b.is_empty() { return Vec::new(); }
    let end = (prefix + a.len(), prefix + b.len());
    if a.is_empty() || b.is_empty() {
        return vec![Hunk { left: prefix..end.0, right: prefix..end.1 }];
    }
    if a.len().saturating_mul(b.len()) > 2_000_000 || ignore_frequent {
        return anchored_changes(a, b, prefix);
    }
    let cols = b.len() + 1;
    let mut table = vec![0u32; (a.len() + 1) * cols];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * cols + j] = if a[i] == b[j] { 1 + table[(i + 1) * cols + j + 1] }
                else { table[(i + 1) * cols + j].max(table[i * cols + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut changes = Vec::new();
    let mut unmatched = (prefix, prefix);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            push_hunk(&mut changes, unmatched, (prefix + i, prefix + j));
            i += 1;
            j += 1;
            unmatched = (prefix + i, prefix + j);
        } else if table[(i + 1) * cols + j] >= table[i * cols + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    push_hunk(&mut changes, unmatched, end);
    changes
}

fn anchored_changes(left: &[&str], right: &[&str], prefix: usize) -> Vec<Hunk> {
    use std::collections::HashMap;
    let mut positions = HashMap::new();
    for (i, &line) in right.iter().enumerate() {
        positions.entry(line).and_modify(|position| *position = None).or_insert(Some(i));
    }
    let mut changes = Vec::new();
    let mut start = (prefix, prefix);
    for (i, line) in left.iter().enumerate() {
        if let Some(j) = positions.get(line).copied().flatten().filter(|j| prefix + *j >= start.1) {
            push_hunk(&mut changes, start, (prefix + i, prefix + j));
            start = (prefix + i + 1, prefix + j + 1);
        }
    }
    push_hunk(&mut changes, start, (prefix + left.len(), prefix + right.len()));
    changes
}

fn push_hunk(changes: &mut Vec<Hunk>, from: (usize, usize), to: (usize, usize)) {
    if from != to { changes.push(Hunk { left: from.0..to.0, right: from.1..to.1 }); }
}

fn aligned_rows(changes: &[Hunk], ends: [usize; 2], only_changes: bool, context: usize) -> Vec<Row> {
    let mut rows = if only_changes { Vec::new() } else { Vec::with_capacity(ends[0].max(ends[1])) };
    let mut at = [0, 0];
    let unchanged = |rows: &mut Vec<Row>, at: [usize; 2], count: usize, before: bool, after: bool| {
        let head = if only_changes { if before { count.min(context) } else { 0 } } else { count };
        let tail = if after { context.min(count - head) } else { 0 };
        let equal = |i| Row { index: at.map(|start| Some(start + i)), kind: RowKind::Equal };
        rows.extend((0..head).map(equal));
        if head + tail < count {
            rows.push(Row { index: [None, None], kind: RowKind::Folded(count - head - tail) });
        }
        rows.extend((count - tail..count).map(equal));
    };
    for (number, hunk) in changes.iter().enumerate() {
        unchanged(&mut rows, at, hunk.left.start - at[0], number > 0, true);
        for offset in 0..hunk.left.len().max(hunk.right.len()) {
            rows.push(Row {
                index: [(offset < hunk.left.len()).then_some(hunk.left.start + offset),
                        (offset < hunk.right.len()).then_some(hunk.right.start + offset)],
                kind: RowKind::Difference(number),
            });
        }
        at = [hunk.left.end, hunk.right.end];
    }
    unchanged(&mut rows, at, ends[0] - at[0], !changes.is_empty(), false);
    rows
}

#[derive(Clone, Copy, PartialEq)]
enum Pending { Compare, Close, Save }

fn widget_id(ctx: &egui::Context, name: &'static str) -> egui::Id {
    egui::Id::unique((ctx.viewport_id(), name))
}

fn path_id(ctx: &egui::Context, side: usize) -> egui::Id {
    widget_id(ctx, "compare-path").with(side)
}

fn modal_key(ctx: &egui::Context, name: &str) -> String {
    format!("{name}-{}", ctx.viewport_id().0.value())
}

pub(crate) struct CompareView {
    external: external::Watch,
    paths: [String; 2],
    current: Option<Loaded>,
    loading: Option<Receiver<Result<Loaded, String>>>,
    status: String,
    confirm: Option<Pending>,
    read_only: bool,
    text_page: Option<u64>,
}

enum Loaded {
    Standard(Comparison),
    Large(large::View),
}

impl CompareView {
    #[cfg(test)]
    fn new(ctx: &egui::Context, paths: [PathBuf; 2]) -> Self {
        Self::new_in(ctx, paths, ctx.viewport_id())
    }

    fn new_in(ctx: &egui::Context, paths: [PathBuf; 2], viewport: egui::ViewportId) -> Self {
        let mut view = Self {
            external: Default::default(),
            paths: paths.each_ref().map(|path| path.to_string_lossy().into_owned()),
            current: None, loading: None, status: String::new(), confirm: None, read_only: false, text_page: None,
        };
        view.compare_in(ctx, viewport);
        view
    }

    fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    fn compare(&mut self, ctx: &egui::Context) {
        self.compare_in(ctx, ctx.viewport_id());
    }

    fn compare_in(&mut self, ctx: &egui::Context, viewport: egui::ViewportId) {
        let paths = self.paths.each_ref().map(|path| PathBuf::from(path.trim().trim_matches('"')));
        let page = self.text_page;
        let force_binary = matches!(&self.current, Some(Loaded::Standard(view)) if view.binary && view.can_decode());
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        self.loading = Some(receiver);
        self.status.clear();
        std::thread::spawn(move || {
            let oversized = paths.iter().any(|path| path.metadata().is_ok_and(|info| info.len() > READ_LIMIT));
            let result = if let Some(page) = page { large::text_comparison(paths, page).map(Loaded::Standard) }
                else if oversized { large::View::open(paths).map(Loaded::Large) }
                else { Comparison::open(paths, force_binary).map(Loaded::Standard) }.map_err(|error| error.to_string());
            let _ = sender.send(result);
            ctx.request_repaint_of(viewport);
        });
    }

    fn dirty(&self) -> bool {
        matches!(&self.current, Some(Loaded::Standard(comparison)) if comparison.files.iter().any(Document::changed))
    }

    fn close_requested(&mut self) -> bool {
        if self.external.copying() || (self.loading.is_some() && self.dirty()) { return false; }
        if self.dirty() {
            self.confirm = Some(Pending::Close);
            false
        } else {
            true
        }
    }

    fn show(&mut self, ui: &mut Ui, pal: &Palette, window_close: bool) -> bool {
        let ctx = ui.ctx().clone();
        self.check_external(&ctx);
        if window_close && self.close_requested() {
            return true;
        }
        let popup_open = egui::Popup::is_any_open(&ctx);
        let close = self.draw_content(ui, pal);
        let width = (ctx.content_rect().width() - 48.0).max(300.);
        if self.external.open && self.confirm.is_none() {
            self.external_dialog(&ctx, pal, width.min(520.));
            return false;
        }
        let esc = self.confirm.is_none() && !window_close && !popup_open && ui.is_enabled()
            && toolbar::key(ui, egui::Modifiers::NONE, egui::Key::Escape);
        if self.confirm.is_none() && (close || esc) {
            if self.close_requested() { return true; }
            ctx.request_repaint();
            return false;
        }
        let Some(pending) = self.confirm else { return false; };
        let (choice, cancel) = crate::dialogs::modal(&ctx, &modal_key(&ctx, "compare-save"), "Save changes?", pal, width.min(420.), |ui| {
            if let Some(Loaded::Standard(comp)) = &self.current {
                for (side, doc) in ["Left", "Right"].into_iter().zip(&comp.files).filter(|(_, file)| file.changed()) {
                    let name = doc.path.file_name().unwrap_or_default().to_string_lossy();
                    ui.add(egui::Label::new(egui::RichText::new(format!("{side}  ·  {name}")).strong()).truncate())
                        .on_hover_text(doc.path.to_string_lossy());
                }
            }
            if pending == Pending::Save {
                crate::dialogs::buttons(ui, &["Save changes", "Cancel"], Some(0))
            } else {
                ui.label("Unsaved changes will be lost if you discard them.");
                crate::dialogs::buttons(ui, &["Save changes", "Discard changes", "Cancel"], Some(2))
            }
        });
        if choice.is_none() && !cancel { return false; }
        self.confirm = None;
        ctx.request_repaint();
        if cancel || choice == Some(2) { return false; }
        if choice == Some(0) && let Some(Loaded::Standard(comp)) = &mut self.current {
            for side in 0..2 {
                if let Err(error) = comp.save_side(side) {
                    self.status = format!("{} · {error}", comp.files[side].path.display());
                    return false;
                }
            }
        }
        match pending {
            Pending::Save => {
                if choice == Some(0) { self.status = "Saved".into(); }
                false
            }
            Pending::Compare => {
                self.text_page = None;
                self.compare(&ctx);
                false
            }
            Pending::Close => true,
        }
    }

    fn draw_content(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        let viewport = ui.ctx().viewport_id();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal.face).inner_margin(egui::Margin::same(12)))
            .show(ui, |ui| ui.push_id(viewport, |ui| self.draw(ui, pal)).inner).inner
    }

    fn draw(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        let result = self.loading.as_ref().and_then(|receiver| match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("The comparison stopped early.".into())),
        });
        if let Some(result) = result {
            self.loading = None;
            ui.ctx().request_repaint();
            match self.finish_reload(result) {
                Ok(mut comparison) => {
                    self.status.clear();
                    match &mut comparison {
                        Loaded::Standard(view) => view.jump(0),
                        Loaded::Large(view) => view.find_first(ui.ctx()),
                    }
                    self.current = Some(comparison);
                    self.external.loaded();
                }
                Err(error) => self.status = error,
            }
        }
        if ui.is_enabled() && self.confirm.is_none() && !self.external.open && self.loading.is_none() && !self.read_only
            && self.dirty() && toolbar::key(ui, egui::Modifiers::CTRL, egui::Key::S) {
            self.confirm = Some(Pending::Save);
        }
        if self.confirm.is_some() || self.external.open {
            ui.disable();
            ui.set_opacity(1.);
        }
        if self.loading.is_none() { self.external.banner(ui); }
        let compare = ui.horizontal(|ui| {
            let width = ((ui.available_width() - 88.0) * 0.5 - ui.spacing().item_spacing.x).max(64.0);
            ui.add(crate::text_edit::field(&mut self.paths[0], width).id(path_id(ui.ctx(), 0)))
                .on_hover_text(&self.paths[0]);
            let clicked = ui.add_enabled(self.loading.is_none(), egui::Button::new("Compare").min_size(egui::vec2(88.0, 24.0))).clicked();
            ui.add(crate::text_edit::field(&mut self.paths[1], width).id(path_id(ui.ctx(), 1)))
                .on_hover_text(&self.paths[1]);
            clicked
        }).inner;
        if compare {
            if self.dirty() { self.confirm = Some(Pending::Compare); } else {
                self.text_page = None;
                self.compare(ui.ctx());
            }
        }
        if !self.dirty() {
            let switch = ui.add_enabled_ui(self.loading.is_none(), |ui| match self.current.as_ref() {
                Some(Loaded::Large(view)) => {
                    let text = ui.button("Compare text at this offset").on_hover_text("Switch to text  (Ctrl+B)");
                    (text.clicked() || toolbar::key(ui, egui::Modifiers::CTRL, egui::Key::B)).then(|| Some(view.text_index()))
                }
                Some(Loaded::Standard(view)) if view.files[0].page.is_some() => {
                    let page = view.files[0].page.as_ref().unwrap().index;
                    ui.horizontal(|ui| {
                        ui.label(format!("Text page {}", page + 1));
                        if ui.add_enabled(page > 0, egui::Button::new("Previous page")).clicked() { Some(Some(page - 1)) }
                        else if ui.add_enabled(view.files.iter().any(|d| d.page.as_ref().is_some_and(|p| p.has_next())),
                            egui::Button::new("Next page")).clicked() { Some(Some(page + 1)) }
                        else if ui.button("Binary").on_hover_text("Compare the complete files in HEX  (Ctrl+B)").clicked()
                            || toolbar::key(ui, egui::Modifiers::CTRL, egui::Key::B) { Some(None) }
                        else { None }
                    }).inner
                }
                _ => None,
            }).inner;
            if let Some(page) = switch {
                self.text_page = page;
                self.compare(ui.ctx());
            }
        }
        let loading = self.loading.is_some();
        if let Some(comp) = self.current.as_mut() {
            let swapped = ui.scope(|ui| {
                if loading {
                    ui.disable();
                    ui.set_opacity(1.);
                }
                match comp {
                    Loaded::Standard(view) => view.draw(ui, pal, &mut self.status, self.read_only),
                    Loaded::Large(view) => view.draw(ui, pal),
                }
            }).inner;
            if swapped && !loading {
                self.paths.swap(0, 1);
                self.external.swap();
            }
        } else {
            grid::empty_body(ui);
        }
        let summary = match self.current.as_ref() {
            Some(Loaded::Standard(view)) => match view.hunks.len() {
                0 if view.editable && view.files.iter().any(Document::changed) => "Text matches · Unsaved edits".into(),
                0 if !view.same_bytes => "Text matches · Bytes differ".into(),
                0 if view.files[0].page.is_some() => "Pages are identical".into(),
                0 => "Files are identical".into(),
                1 => "1 difference".into(),
                count => format!("{count} differences"),
            },
            Some(Loaded::Large(view)) if view.identical => "Files are identical".into(),
            _ => String::new(),
        };
        let footer = if loading { "Comparing files…" } else if !self.status.is_empty() { &self.status } else { &summary };
        grid::footer(ui, pal, footer)
    }
}

impl Comparison {
    fn draw(&mut self, ui: &mut Ui, pal: &Palette, status: &mut String, read_only: bool) -> bool {
        let editable = !read_only && self.editable;
        self.toolbar(ui, pal, status, editable);
        let content = if self.binary {
            grid::Content::Hex(self.files.each_ref().map(|file| file.original.as_slice()), 0, Some(&self.files))
        } else {
            grid::Content::Text {
                docs: &mut self.files, starts: &self.offsets,
                case_sensitive: self.case_sensitive, ignore_spaces: self.ignore_spaces,
            }
        };
        let transfers = (editable && !self.binary).then_some(self.hunks.as_slice());
        let action = self.grid.show(ui, pal, &self.rows, Some(self.current), self.scroll_to.take(), content, self.editing, transfers);
        if let Some(block) = action.select { self.current = block; }
        let edited = action.edits.iter().any(|edits| !edits.is_empty());
        if edited {
            for (side, patches) in action.edits.into_iter().enumerate() {
                self.record(side, patches);
            }
            status.clear();
            self.rebuild();
        } else if let Some(side) = action.copy_to {
            self.copy_hunk(side);
            status.clear();
        }
        if action.step != 0 && !self.hunks.is_empty() {
            self.jump(action.step);
        }
        if let Some(lines) = action.resync { self.resync(lines); }
        if let Some(side) = action.save {
            *status = self.save_side(side).err().map_or_else(|| "Saved".into(), |error| error.to_string());
            ui.ctx().request_repaint();
        }
        if action.swap { self.swap(); }
        if edited || action.select.is_some() || action.step != 0 || action.swap || action.resync.is_some() { ui.ctx().request_repaint(); }
        action.swap
    }
}

#[cfg(test)]
mod grid_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_insertions_and_separate_binary_differences() {
        let text = text_changes(&["one", "two", "three", "four"], &["one", "inserted", "two", "three", "replaced"], false);
        assert_eq!(text, [Hunk { left: 1..1, right: 1..2 }, Hunk { left: 3..4, right: 4..5 }]);
        let a = [0; 3 * HEX_WIDTH];
        let mut b = a;
        b[0] = 1;
        b[2 * HEX_WIDTH] = 2;
        assert_eq!(hex_changes([&a, &b]).len(), 2);
    }

    #[test]
    fn comparison_options_match_case_and_spacing_but_keep_the_original_context() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("left.txt"), dir.path().join("right.txt")];
        std::fs::write(&paths[0], "header\n  TeSt   текст  \nfirst\nend\nfooter").unwrap();
        std::fs::write(&paths[1], "header\ntest текст\nsecond\nend\nfooter").unwrap();
        let mut comparison = Comparison::open(paths, false).unwrap();
        assert_eq!(comparison.hunks, [Hunk { left: 1..3, right: 1..3 }]);
        comparison.case_sensitive = false;
        comparison.ignore_spaces = true;
        comparison.show_changed = true;
        comparison.context_lines = 1;
        comparison.rebuild();
        assert_eq!(comparison.hunks, [Hunk { left: 2..3, right: 2..3 }]);
        assert_eq!(comparison.rows.iter().map(|row| row.kind).collect::<Vec<_>>(), [
            RowKind::Folded(1), RowKind::Equal, RowKind::Difference(0), RowKind::Equal, RowKind::Folded(1),
        ]);
        assert_eq!(comparison.rows[1].index, [Some(1), Some(1)]);
        assert!(!comparison.files[0].changed() && !comparison.files[1].changed());
    }

    #[test]
    fn copies_and_saves_a_difference_with_original_utf16_and_rejects_stale_edits() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left.txt");
        let right = dir.path().join("right.txt");
        let utf16 = |text: &str| [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect::<Vec<_>>();
        std::fs::write(&left, utf16("unchanged\r\nСлева\r\n")).unwrap();
        std::fs::write(&right, utf16("unchanged\r\nСправа\r\n")).unwrap();
        let mut comp = Comparison::open([left.clone(), right.clone()], false).unwrap();
        comp.copy_hunk(1);
        comp.files[1].save().unwrap();
        assert_eq!(std::fs::read(&right).unwrap(), std::fs::read(left).unwrap());

        comp.files[1].text.push_str("edited");
        std::fs::write(&right, b"external").unwrap();
        assert!(comp.files[1].save().is_err());
        assert_eq!(std::fs::read(&right).unwrap(), b"external");
        assert!(comp.files[1].changed());
    }
}
