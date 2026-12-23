use crate::theme::Palette;
use egui::{Key, Modifiers, RichText, Ui};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
mod large;

const READ_LIMIT: u64 = 8 * 1024 * 1024;
const EDIT_LIMIT: usize = 1024 * 1024;
const HEX_WIDTH: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    left: Range<usize>,
    right: Range<usize>,
}

#[derive(Clone, Copy)]
struct Row {
    index: [Option<usize>; 2],
    changed: bool,
}

#[derive(Clone, Copy)]
enum Encoding { Utf8(bool), Utf16(bool), Windows }

struct Document {
    page: Option<large::TextPage>,
    path: PathBuf,
    original: Vec<u8>,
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
        let pairs = text.match_indices("\r\n").count();
        let cr = text.match_indices('\r').count().saturating_sub(pairs);
        let lf = text.match_indices('\n').count().saturating_sub(pairs);
        let newline = if pairs > 0 && pairs >= cr.max(lf) { "\r\n" } else if cr > lf { "\r" } else { "\n" };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        Ok(Self { page, path, original, encoding, newline, baseline: text.clone(), text })
    }

    fn changed(&self) -> bool { self.text != self.baseline }

    fn save(&mut self) -> io::Result<()> {
        if !self.changed() { return Ok(()); }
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
        if let Some(page) = &mut self.page {
            page.replace(&self.path, &self.original, &new_bytes)?;
            self.baseline.clone_from(&self.text);
            self.original = new_bytes;
            return Ok(());
        }
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let (mut file, temp) = crate::archive::temp_output(dir)?;
        file.write_all(&new_bytes)?;
        let meta = self.path.symlink_metadata()?;
        if !meta.is_file() || crate::safe_output::is_reparse(&meta) || read_bounded(&self.path)? != self.original {
            return Err(io::Error::other("The file has changed since comparison. Your edits are still open."));
        }
        file.set_permissions(meta.permissions())?;
        file.sync_all()?;
        drop(file);
        crate::safe_output::replace(&temp, &self.path)?;
        self.baseline.clone_from(&self.text);
        self.original = new_bytes;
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
    current: usize,
    show_changed: bool,
    context_lines: usize,
    case_sensitive: bool,
    ignore_spaces: bool,
    ignore_frequent: bool,
    editing: bool,
    scroll_to: Option<usize>,
    undo: Vec<(usize, String)>,
}

impl Comparison {
    fn open(paths: [PathBuf; 2]) -> io::Result<Self> {
        let [left, right] = paths;
        Self::from_files([Document::open(left)?, Document::open(right)?])
    }

    fn from_files(files: [Document; 2]) -> io::Result<Self> {
        let binary = files.iter().any(|file| file.encoding.is_none());
        let mut comparison = Self {
            files, binary, hunks: Vec::new(), rows: Vec::new(), offsets: [Vec::new(), Vec::new()],
            current: 0, show_changed: false, editing: false, scroll_to: None, undo: Vec::new(),
            context_lines: 0, case_sensitive: true, ignore_spaces: false, ignore_frequent: false,
        };
        comparison.rebuild();
        Ok(comparison)
    }

    fn can_edit(&self) -> bool {
        !self.binary && self.files.iter().all(|f| f.original.len() <= EDIT_LIMIT)
    }

    fn rebuild(&mut self) {
        if self.binary {
            let a = self.files[0].original.chunks(HEX_WIDTH).collect::<Vec<_>>();
            let b = self.files[1].original.chunks(HEX_WIDTH).collect::<Vec<_>>();
            self.hunks = hex_changes(&a, &b);
            self.rows = aligned_rows(&self.hunks, [a.len(), b.len()], self.show_changed, self.context_lines);
        } else {
            self.offsets = self.files.each_ref().map(|file| {
                std::iter::once(0).chain(file.text.match_indices('\n').map(|(index, _)| index + 1)).collect()
            });
            let a: Vec<_> = self.files[0].text.split('\n').collect();
            let b: Vec<_> = self.files[1].text.split('\n').collect();
            self.hunks = if self.case_sensitive && !self.ignore_spaces {
                text_changes(&a, &b, self.ignore_frequent)
            } else {
                let normalized = [&a, &b].map(|lines| lines.iter()
                    .map(|line| comparison_line(line, self.case_sensitive, self.ignore_spaces)).collect::<Vec<_>>());
                let [left, right] = normalized.each_ref().map(|lines| lines.iter().map(String::as_str).collect::<Vec<_>>());
                text_changes(&left, &right, self.ignore_frequent)
            };
            self.rows = aligned_rows(&self.hunks, [a.len(), b.len()], self.show_changed, self.context_lines);
        }
        self.current = self.current.min(self.hunks.len().saturating_sub(1));
    }

    fn copy_hunk(&mut self, to: usize) {
        let Some(hunk) = self.hunks.get(self.current) else { return; };
        let ranges = [&hunk.left, &hunk.right];
        let from = 1 - to;
        let lines: Vec<_> = self.files[from].text.split('\n').skip(ranges[from].start).take(ranges[from].len()).collect();
        let mut target: Vec<_> = self.files[to].text.split('\n').collect();
        target.splice(ranges[to].clone(), lines);
        self.undo.push((to, self.files[to].text.clone()));
        self.files[to].text = target.join("\n");
        self.rebuild();
        self.jump(0);
    }

    fn jump(&mut self, step: isize) {
        self.current = self.current.saturating_add_signed(step).min(self.hunks.len().saturating_sub(1));
        if let Some(hunk) = self.hunks.get(self.current) {
            self.scroll_to = self.rows.iter().position(|row| row.changed
                && (row.index[0] == Some(hunk.left.start) || row.index[1] == Some(hunk.right.start)));
        }
    }

    fn line(&self, side: usize, row: usize) -> String {
        if self.binary {
            let start = row * HEX_WIDTH;
            let bytes = &self.files[side].original[start..(start + HEX_WIDTH).min(self.files[side].original.len())];
            format!("{start:08X}  {}", bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "))
        } else {
            let start = self.offsets[side][row];
            let text = &self.files[side].text;
            let end = self.offsets[side].get(row + 1).map_or(text.len(), |next| next - 1);
            format!("{:6}  {}", row + 1, &text[start..end])
        }
    }
}

fn hex_changes(left: &[&[u8]], right: &[&[u8]]) -> Vec<Hunk> {
    let mut changes = Vec::new();
    let mut start = None;
    for i in 0..=left.len().max(right.len()) {
        if left.get(i) != right.get(i) {
            start.get_or_insert(i);
        } else if let Some(start) = start.take() {
            changes.push(Hunk { left: start.min(left.len())..i.min(left.len()), right: start.min(right.len())..i.min(right.len()) });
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
    let mut rows = Vec::new();
    let mut at = [0, 0];
    for hunk in changes {
        for (i, (l, r)) in (at[0]..hunk.left.start).zip(at[1]..hunk.right.start).enumerate() {
            let near_previous = at != [0, 0] && i < context;
            let near_next = hunk.left.start - l <= context;
            if !only_changes || near_previous || near_next {
                rows.push(Row { index: [Some(l), Some(r)], changed: false });
            }
        }
        for offset in 0..hunk.left.len().max(hunk.right.len()) {
            rows.push(Row {
                index: [(offset < hunk.left.len()).then_some(hunk.left.start + offset),
                        (offset < hunk.right.len()).then_some(hunk.right.start + offset)],
                changed: true,
            });
        }
        at = [hunk.left.end, hunk.right.end];
    }
    let after = (at[0]..ends[0]).zip(at[1]..ends[1]);
    let limit = if !only_changes { usize::MAX } else if changes.is_empty() { 0 } else { context };
    for (l, r) in after.take(limit) {
        rows.push(Row { index: [Some(l), Some(r)], changed: false });
    }
    rows
}

pub(crate) struct CompareView {
    paths: [String; 2],
    current: Option<Loaded>,
    loading: Option<Receiver<Result<Loaded, String>>>,
    status: String,
    confirm: Option<bool>,
    read_only: bool,
    text_page: Option<u64>,
}

enum Loaded {
    Standard(Comparison),
    Large(large::View),
}

impl CompareView {
    pub fn new(ctx: &egui::Context, paths: [PathBuf; 2]) -> Self {
        let mut view = Self {
            paths: paths.each_ref().map(|path| path.to_string_lossy().into_owned()),
            current: None, loading: None, status: String::new(), confirm: None, read_only: false, text_page: None,
        };
        view.compare(ctx);
        view
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    fn compare(&mut self, ctx: &egui::Context) {
        let paths = self.paths.each_ref().map(|path| PathBuf::from(path.trim().trim_matches('"')));
        let page = self.text_page;
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        self.loading = Some(receiver);
        self.status = "Comparing files…".into();
        std::thread::spawn(move || {
            let oversized = paths.iter().any(|path| path.metadata().is_ok_and(|info| info.len() > READ_LIMIT));
            let result = if let Some(page) = page { large::text_comparison(paths, page).map(Loaded::Standard) }
                else if oversized { large::View::open(paths).map(Loaded::Large) }
                else { Comparison::open(paths).map(Loaded::Standard) }.map_err(|error| error.to_string());
            let _ = sender.send(result);
            ctx.request_repaint();
        });
    }

    fn dirty(&self) -> bool {
        matches!(&self.current, Some(Loaded::Standard(comparison)) if comparison.files.iter().any(Document::changed))
    }

    pub fn close_requested(&mut self) -> bool {
        if self.dirty() {
            self.confirm = Some(true);
            false
        } else {
            true
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, pal: &Palette) -> bool {
        if let Some(result) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.loading = None;
            match result {
                Ok(mut comparison) => {
                    self.status.clear();
                    match &mut comparison {
                        Loaded::Standard(view) => view.jump(0),
                        Loaded::Large(view) => view.find_first(ui.ctx()),
                    }
                    self.current = Some(comparison);
                }
                Err(error) => self.status = error,
            }
        }
        if let Some(close) = self.confirm {
            ui.label("The comparison has unsaved changes.");
            match crate::dialogs::buttons(ui, &["Save changes", "Discard changes", "Cancel"], Some(2)) {
                Some(0) => {
                    self.confirm = None;
                    if let Some(Loaded::Standard(comp)) = &mut self.current {
                        for doc in &mut comp.files {
                            if let Err(error) = doc.save() {
                                self.status = format!("{} · {error}", doc.path.display());
                                return false;
                            }
                        }
                    }
                    if close { return true; }
                    self.compare(ui.ctx());
                }
                Some(1) => {
                    self.confirm = None;
                    if close { return true; }
                    self.current = None;
                    self.compare(ui.ctx());
                }
                Some(_) => self.confirm = None,
                None => {}
            }
            return false;
        }
        ui.columns(2, |cols| {
            for (ui, path) in cols.iter_mut().zip(&mut self.paths) {
                ui.add(crate::text_edit::field(path, ui.available_width()));
            }
        });
        if ui.add_enabled(self.loading.is_none(), egui::Button::new("Compare")).clicked() {
            self.text_page = None;
            if self.dirty() { self.confirm = Some(false); } else { self.compare(ui.ctx()); }
        }
        if self.loading.is_none() && !self.dirty() {
            let switch = match self.current.as_ref() {
                Some(Loaded::Large(view)) => ui.button("Compare text at this offset").clicked().then(|| Some(view.text_index())),
                Some(Loaded::Standard(view)) if view.files[0].page.is_some() => {
                    let page = view.files[0].page.as_ref().unwrap().index;
                    ui.horizontal(|ui| {
                        ui.label(format!("Text page {}", page + 1));
                        if ui.add_enabled(page > 0, egui::Button::new("Previous page")).clicked() { Some(Some(page - 1)) }
                        else if ui.add_enabled(view.files.iter().any(|d| d.page.as_ref().is_some_and(|p| p.has_next())),
                            egui::Button::new("Next page")).clicked() { Some(Some(page + 1)) }
                        else if ui.button("Hex").clicked() { Some(None) }
                        else { None }
                    }).inner
                }
                _ => None,
            };
            if let Some(page) = switch {
                self.text_page = page;
                self.compare(ui.ctx());
            }
        }
        if !self.status.is_empty() { ui.label(&self.status); }
        if let Some(comp) = self.current.as_mut().filter(|_| self.loading.is_none()) {
            match comp {
                Loaded::Standard(view) => view.draw(ui, pal, &mut self.status, self.read_only),
                Loaded::Large(view) => view.draw(ui, pal),
            }
        }
        crate::dialogs::buttons(ui, &["Close"], None).is_some() && self.close_requested()
    }
}

impl Comparison {
    fn draw(&mut self, ui: &mut Ui, pal: &Palette, status: &mut String, read_only: bool) {
        let enabled = !self.hunks.is_empty();
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(enabled, egui::Button::new("Previous difference")).clicked()
                || ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowUp)) { self.jump(-1); }
            if ui.add_enabled(enabled, egui::Button::new("Next difference")).clicked()
                || ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowDown)) { self.jump(1); }
            let editable = !read_only && self.can_edit();
            let edit = ui.add_enabled(editable, egui::Checkbox::new(&mut self.editing, "Edit (F6)"));
            if !edit.changed() && editable && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F6)) {
                self.editing = !self.editing;
            }
            if !self.editing {
                let only = ui.checkbox(&mut self.show_changed, "Only differences").changed();
                let context = self.show_changed && ui.add(egui::DragValue::new(&mut self.context_lines)
                    .range(0..=50).suffix(" context lines")).changed();
                if only || context { self.rebuild(); self.jump(0); }
            }
            ui.label(if enabled { format!("{} of {} differences", self.current + 1, self.hunks.len()) } else if self.files[0].page.is_some() { "Pages are identical".into() } else { "Files are identical".into() });
        });
        if !self.binary {
            ui.horizontal_wrapped(|ui| {
                let case = ui.checkbox(&mut self.case_sensitive, "Case sensitive").changed();
                let spaces = ui.checkbox(&mut self.ignore_spaces, "Ignore repeated spaces").changed();
                let frequent = ui.checkbox(&mut self.ignore_frequent, "Ignore frequent lines").changed();
                if case || spaces || frequent { self.rebuild(); self.jump(0); }
            });
        }
        let height = (ui.available_height() - 112.0).clamp(128.0, 620.0);
        if self.editing {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copy difference →").clicked() { self.copy_hunk(1); }
                if ui.button("Copy difference ←").clicked() { self.copy_hunk(0); }
                if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo block copy")).clicked()
                    && let Some((side, text)) = self.undo.pop()
                {
                    self.files[side].text = text;
                    self.rebuild();
                }
                for side in 0..2 {
                    let label = if side == 0 { "Save left" } else { "Save right" };
                    if ui.add_enabled(self.files[side].changed(), egui::Button::new(label)).clicked() {
                        *status = self.files[side].save().err().map_or_else(|| "Saved".into(), |error| error.to_string());
                    }
                }
            });
            let mut changed = false;
            ui.columns(2, |columns| {
                for (side, (ui, document)) in columns.iter_mut().zip(&mut self.files).enumerate() {
                    egui::ScrollArea::vertical().id_salt(("compare-editor", side)).max_height(height).show(ui, |ui| {
                        changed |= ui.add(egui::TextEdit::multiline(&mut document.text).code_editor()
                            .desired_width(ui.available_width()).desired_rows(12)).changed();
                    });
                }
            });
            if changed { self.undo.clear(); self.rebuild(); }
            return;
        }
        let mut scroll = egui::ScrollArea::both().id_salt("comparison-rows").max_height(height).auto_shrink([false, false]);
        let row_height = 18.0;
        if let Some(row) = self.scroll_to.take() { scroll = scroll.vertical_scroll_offset(row as f32 * row_height); }
        scroll.show_rows(ui, row_height, self.rows.len(), |ui, visible| {
            for row in &self.rows[visible] {
                ui.columns(2, |columns| {
                    for (side, column) in columns.iter_mut().enumerate() {
                        if let Some(line) = row.index[side] {
                            let mut label = RichText::new(self.line(side, line)).monospace();
                            if row.changed { label = label.background_color(pal.hover); }
                            column.add(egui::Label::new(label).extend());
                        } else {
                            column.weak(" ");
                        }
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_insertions_and_separate_binary_differences() {
        let text = text_changes(&["one", "two", "three", "four"], &["one", "inserted", "two", "three", "replaced"], false);
        assert_eq!(text, [Hunk { left: 1..1, right: 1..2 }, Hunk { left: 3..4, right: 4..5 }]);
        let a = [b"a".as_slice(), b"b".as_slice(), b"c".as_slice()];
        let b = [b"y".as_slice(), b"b".as_slice(), b"z".as_slice()];
        assert_eq!(hex_changes(&a, &b).len(), 2);
    }

    #[test]
    fn comparison_options_match_case_and_spacing_but_keep_the_original_context() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("left.txt"), dir.path().join("right.txt")];
        std::fs::write(&paths[0], "header\n  TeSt   текст  \nfirst\nend\nfooter").unwrap();
        std::fs::write(&paths[1], "header\ntest текст\nsecond\nend\nfooter").unwrap();
        let mut comparison = Comparison::open(paths).unwrap();
        assert_eq!(comparison.hunks, [Hunk { left: 1..3, right: 1..3 }]);
        comparison.case_sensitive = false;
        comparison.ignore_spaces = true;
        comparison.show_changed = true;
        comparison.context_lines = 1;
        comparison.rebuild();
        assert_eq!(comparison.hunks, [Hunk { left: 2..3, right: 2..3 }]);
        assert_eq!(comparison.rows.iter().map(|row| row.changed).collect::<Vec<_>>(), [false, true, false]);
        assert!(comparison.line(0, 1).ends_with("  TeSt   текст  "));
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
        let mut comp = Comparison::open([left.clone(), right.clone()]).unwrap();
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
