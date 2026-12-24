//! Directory tree dialog (Alt+F10): pick a folder of the current drive.

use crate::icons::IconCache;
use crate::paint_icons::{self, Icon};
use crate::theme::Palette;
use crate::vfs::ListOptions;
use egui::{Key, Sense, Ui, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};

pub enum TreeResult {
    Open,
    Close,
    Go(PathBuf),
    Print(crate::printing::Document),
}

pub struct TreeDialog {
    root: PathBuf,
    children: HashMap<PathBuf, Vec<PathBuf>>,
    expanded: HashSet<PathBuf>,
    selected: PathBuf,
    /// The directory the dialog was opened from; its ancestors are always
    /// listed, even when hidden (e.g. AppData).
    current: PathBuf,
    visibility: ListOptions,
    /// Frames left in which to scroll the selection into view (the first
    /// frame of a modal is an invisible sizing pass).
    scroll_to_selected: u8,
    drives: Vec<crate::win::DriveInfo>,
    pattern: String,
    index: Option<Vec<PathBuf>>,
    reading: Option<mpsc::Receiver<TreeIndex>>,
    cancel: Arc<AtomicBool>,
    print_requested: bool,
    pub(crate) printing: Option<Box<crate::printing::State>>,
    use_everything: bool,
    pub(crate) everything_instance: String,
    index_error: Option<String>,
    indexed_children: bool,
}

struct TreeIndex {
    paths: Vec<PathBuf>,
    children: Option<HashMap<PathBuf, Vec<PathBuf>>>,
    error: Option<String>,
}

fn indexed_tree(root: &Path, candidates: Vec<PathBuf>) -> TreeIndex {
    use std::path::Component;
    let mut children: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for path in candidates {
        let mut parts = path.components();
        if !root.components().all(|part| parts.next().is_some_and(|other| other.as_os_str().eq_ignore_ascii_case(part.as_os_str()))) {
            continue;
        }
        let mut child = root.to_path_buf();
        if !parts.all(|part| match part {
            Component::Normal(name) => { child.push(name); true }
            _ => false,
        }) || child == root { continue; }
        let parent = child.parent().unwrap().to_path_buf();
        children.entry(parent).or_default().push(child);
    }
    for siblings in children.values_mut() {
        siblings.sort_unstable_by(|a, b| {
            crate::format::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()).then_with(|| a.cmp(b))
        });
        siblings.dedup();
    }
    let mut paths = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Some(kids) = children.get(&path) { stack.extend(kids.iter().rev().cloned()); }
        paths.push(path);
    }
    TreeIndex { paths, children: Some(children), error: None }
}

fn subdirs(dir: &Path, visibility: ListOptions) -> Vec<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.metadata().is_ok_and(|m| {
                        let a = m.file_attributes();
                        m.is_dir() && visibility.shows(a)
                    })
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| crate::format::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    out
}

fn scan(root: &Path, visibility: ListOptions, cancel: &AtomicBool) -> Vec<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let mut rows = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        if cancel.load(Ordering::Relaxed) { return Vec::new(); }
        let Ok(entries) = dir.read_dir() else { continue };
        let mut children = Vec::new();
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) { return Vec::new(); }
            if entry.metadata().is_ok_and(|metadata| metadata.is_dir()
                && !crate::safe_output::is_reparse(&metadata) && visibility.shows(metadata.file_attributes()))
            {
                children.push(entry.path());
            }
        }
        children.sort_unstable_by(|a, b| crate::format::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        pending.extend(children.into_iter().rev());
        rows.push(dir);
    }
    rows
}

impl TreeDialog {
    pub fn new(current: &Path, visibility: ListOptions) -> TreeDialog {
        let root = crate::vfs::root_of(current);
        let mut d = TreeDialog {
            root: root.clone(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: current.to_path_buf(),
            current: current.to_path_buf(),
            visibility,
            scroll_to_selected: 3,
            drives: crate::win::drives(),
            pattern: String::new(),
            index: None,
            reading: None,
            cancel: Arc::default(),
            print_requested: false,
            printing: None,
            use_everything: false,
            everything_instance: String::new(),
            index_error: None,
            indexed_children: false,
        };
        // Expand the path down to the current directory.
        for anc in current.ancestors() {
            d.expanded.insert(anc.to_path_buf());
        }
        d.expanded.insert(root);
        d
    }

    fn kids(&mut self, p: &Path) -> Vec<PathBuf> {
        if !self.children.contains_key(p) {
            let mut k = if self.indexed_children { Vec::new() } else { subdirs(p, self.visibility) };
            if let Some(next) = self.current.ancestors().find(|a| a.parent() == Some(p)) {
                if !k.iter().any(|c| c == next) {
                    k.push(next.to_path_buf());
                    k.sort_by(|a, b| crate::format::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
                }
            }
            self.children.insert(p.to_path_buf(), k);
        }
        self.children[p].clone()
    }

    /// Visible rows as (path, depth).
    fn rows(&mut self) -> Vec<(PathBuf, usize)> {
        let mut out = Vec::new();
        let mut stack = vec![(self.root.clone(), 0usize)];
        while let Some((p, depth)) = stack.pop() {
            out.push((p.clone(), depth));
            if self.expanded.contains(&p) {
                for k in self.kids(&p).into_iter().rev() {
                    stack.push((k, depth + 1));
                }
            }
        }
        out
    }

    fn scan_index(&mut self, ctx: &egui::Context) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let (sender, receiver) = mpsc::channel();
        self.reading = Some(receiver);
        self.index_error = None;
        let (root, visibility, cancel, ctx) = (self.root.clone(), self.visibility, self.cancel.clone(), ctx.clone());
        let everything_instance = self.use_everything.then(|| self.everything_instance.clone());
        std::thread::spawn(move || {
            let including = everything_instance.as_ref().map(|instance| {
                crate::search::everything_folders(&root, instance, visibility, &cancel)
            });
            let index = match including {
                Some(Ok(paths)) if !paths.is_empty() => indexed_tree(&root, paths),
                result => TreeIndex { paths: scan(&root, visibility, &cancel), children: None, error: result.map(|outcome| {
                    outcome.err().unwrap_or_else(|| "Everything returned no folders for this drive.".into())
                }) },
            };
            let _ = sender.send(index);
            ctx.request_repaint();
        });
    }

    fn select_drive(&mut self, root: PathBuf) {
        self.cancel.store(true, Ordering::Relaxed);
        self.reading = None;
        self.index = None;
        self.indexed_children = false;
        self.index_error = None;
        self.print_requested = false;
        self.children.clear();
        self.expanded.clear();
        self.selected = root.clone();
        self.current = root.clone();
        self.root = root;
        self.expanded.insert(self.root.clone());
        self.scroll_to_selected = 3;
    }

    fn match_folder(&mut self, direction: Option<bool>) {
        let Some(index) = &self.index else { return };
        if self.pattern.trim().is_empty() || index.is_empty() { return; }
        let mut mask = self.pattern.trim().to_owned();
        if !mask.ends_with('*') { mask.push('*'); }
        let selected = index.iter().position(|path| path == &self.selected).unwrap_or(0);
        let len = index.len();
        let first = usize::from(direction.is_some());
        let matched = (first..len + first).find_map(|step| {
            let offset = if direction == Some(false) { (selected + len - step % len) % len } else { (selected + step) % len };
            let path = &index[offset];
            let name = path.file_name()?.to_string_lossy();
            crate::mask::wildcard(&mask, &name).then_some(path)
        });
        if let Some(path) = matched {
            self.selected = path.clone();
            self.expanded.extend(path.ancestors().skip(1).map(Path::to_owned));
            self.scroll_to_selected = 3;
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, pal: &Palette, icons: &mut IconCache) -> TreeResult {
        let mut root = None;
        let mut dirty = false;
        let mut change_index = false;
        let (rescan, next, prev, choose_drive) = ui.input_mut(|input| (
            input.consume_key(egui::Modifiers::NONE, Key::F2),
            input.consume_key(egui::Modifiers::CTRL, Key::ArrowDown) || input.consume_key(egui::Modifiers::CTRL, Key::Enter),
            input.consume_key(egui::Modifiers::CTRL, Key::ArrowUp),
            input.consume_key(egui::Modifiers::ALT, Key::F1) || input.consume_key(egui::Modifiers::ALT, Key::F2),
        ));
        let quick = ui.make_persistent_id("tree-quick");
        if !ui.ctx().text_edit_focused() && !egui::Popup::is_any_open(ui.ctx()) {
            ui.input_mut(|input| {
                if input.modifiers.ctrl || input.modifiers.alt { return; }
                input.events.retain(|event| {
                    if let egui::Event::Text(text) = event && !text.is_empty() {
                        self.pattern.push_str(text);
                        dirty = true;
                        return false;
                    }
                    true
                });
            });
            if dirty { ui.memory_mut(|memory| memory.request_focus(quick)); }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Drive");
            if choose_drive {
                let drive = ui.make_persistent_id("tree-drive");
                egui::Popup::open_id(ui.ctx(), drive.with("popup"));
            }
            egui::ComboBox::from_id_salt("tree-drive").selected_text(self.root.to_string_lossy()).show_ui(ui, |ui| {
                for drive in &self.drives {
                    let destination = PathBuf::from(format!("{}:\\", drive.letter));
                    if ui.selectable_label(destination == self.root, destination.to_string_lossy()).clicked() { root = Some(destination); }
                }
            });
            ui.label("Quick search");
            dirty |= ui.add(crate::text_edit::field(&mut self.pattern, 185.0).id(quick).hint_text("Start of folder name")).changed();
            if self.reading.is_some() { ui.spinner(); }
            change_index = ui.checkbox(&mut self.use_everything, "Everything").changed();
        });
        if let Some(root) = root { self.select_drive(root); dirty = true; }
        if rescan || change_index || dirty && self.use_everything && self.index.is_none() && self.reading.is_none() {
            self.children.clear();
            self.index = None;
            self.indexed_children = false;
            self.scan_index(ui.ctx());
        }
        if let Some(index) = self.reading.as_ref().and_then(|receiver| receiver.try_recv().ok()) {
            self.reading = None;
            self.index = Some(index.paths);
            if let Some(children) = index.children {
                self.indexed_children = true;
                self.children = children;
            }
            self.index_error = index.error.map(|error| format!("{error} The folder tree was read from the drive."));
            dirty = true;
        }
        if let Some(error) = &self.index_error { ui.weak(error); }
        if self.print_requested && let Some(index) = &self.index {
            self.print_requested = false;
            let lines = print_lines(&self.root, index);
            return TreeResult::Print(crate::printing::Document::new(self.root.display().to_string(), lines));
        }
        if (dirty || next || prev) && !self.pattern.is_empty() {
            if self.index.is_none() && self.reading.is_none() { self.scan_index(ui.ctx()); }
            self.match_folder(if next { Some(true) } else if prev { Some(false) } else { None });
        }
        let rows = self.rows();
        let sel = rows.iter().position(|(p, _)| *p == self.selected).unwrap_or(0);
        let mut result = TreeResult::Open;
        let text_focused = ui.ctx().text_edit_focused();
        let (up, down, left, right) = ui.input(|i| {
            (
                i.modifiers.is_none() && i.key_pressed(Key::ArrowUp) && !text_focused,
                i.modifiers.is_none() && i.key_pressed(Key::ArrowDown) && !text_focused,
                i.modifiers.is_none() && i.key_pressed(Key::ArrowLeft) && !text_focused,
                i.modifiers.is_none() && i.key_pressed(Key::ArrowRight) && !text_focused,
            )
        });
        if up && sel > 0 {
            self.selected = rows[sel - 1].0.clone();
            self.scroll_to_selected = 2;
        }
        if down && sel + 1 < rows.len() {
            self.selected = rows[sel + 1].0.clone();
            self.scroll_to_selected = 2;
        }
        if right {
            self.expanded.insert(self.selected.clone());
        }
        if left {
            if self.expanded.remove(&self.selected) {
            } else if let Some(parent) = self.selected.parent().filter(|parent| parent.starts_with(&self.root)) {
                self.selected = parent.to_path_buf();
                self.scroll_to_selected = 2;
            }
        }
        // The tree handles arrows before any dialog button has keyboard focus.
        if (left || right) && ui.memory(|m| m.focused().is_none()) {
            ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft);
                i.consume_key(egui::Modifiers::NONE, Key::ArrowRight);
            });
        }
        let row_h = 18.0;
        egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border)).show(ui, |ui| {
            let height = crate::dialogs::list_height(ui, 420.0, 72.0);
            crate::dialogs::scroll_panel_with(ui, pal, "directory-tree", height, |area, ui| area.auto_shrink([false, false]).show(ui, |ui| {
                for (p, depth) in &rows {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                    if *p == self.selected {
                        ui.painter().rect_filled(r, 0.0, pal.cursor_fill);
                        if self.scroll_to_selected > 0 {
                            ui.scroll_to_rect(r, Some(egui::Align::Center));
                            self.scroll_to_selected -= 1;
                        }
                    }
                    let x = r.left() + 6.0 + *depth as f32 * 16.0;
                    let has_kids = self.children.get(p).is_none_or(|k| !k.is_empty());
                    let open = self.expanded.contains(p);
                    let tri = egui::Rect::from_min_size(pos2(x, r.top()), vec2(14.0, row_h));
                    if has_kids {
                        ui.painter().text(tri.center(), egui::Align2::CENTER_CENTER, if open { "\u{25BE}" } else { "\u{25B8}" }, egui::FontId::proportional(12.0), pal.text_dim);
                    }
                    let icon = egui::Rect::from_min_size(pos2(x + 15.0, r.center().y - 7.0), vec2(14.0, 14.0));
                    if ui.is_rect_visible(icon) {
                        if let Some(texture) = icons.for_folder(Some(p.clone())) {
                            let uv = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                            ui.painter().image(texture, icon, uv, egui::Color32::WHITE);
                        } else {
                            paint_icons::paint(ui.painter(), icon, Icon::Folder, pal.text);
                        }
                    }
                    let name = if p.parent().is_none() {
                        p.to_string_lossy().into_owned()
                    } else {
                        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    };
                    ui.painter().text(pos2(icon.right() + 5.0, r.center().y), egui::Align2::LEFT_CENTER, name, egui::FontId::proportional(12.5), pal.text);
                    if resp.clicked() {
                        if let Some(ptr) = resp.interact_pointer_pos() {
                            if tri.contains(ptr) && has_kids {
                                if open {
                                    self.expanded.remove(p);
                                } else {
                                    self.expanded.insert(p.clone());
                                }
                            }
                        }
                        self.selected = p.clone();
                    }
                    if resp.double_clicked() || (resp.has_focus() && crate::dialogs::enter(ui)) {
                        result = TreeResult::Go(p.clone());
                    }
                }
            }));
        });
        ui.add_space(6.0);
        ui.add(egui::Label::new(egui::RichText::new(self.selected.to_string_lossy()).weak()).truncate());
        match crate::dialogs::buttons(ui, &["OK", "Cancel", "Print…"], Some(0)) {
            Some(0) => TreeResult::Go(self.selected.clone()),
            Some(2) => {
                self.print_requested = true;
                if self.index.is_none() && self.reading.is_none() { self.scan_index(ui.ctx()); }
                ui.ctx().request_repaint();
                TreeResult::Open
            }
            Some(_) => TreeResult::Close,
            None => result,
        }
    }
}

fn print_lines(root: &Path, index: &[PathBuf]) -> Vec<String> {
    std::iter::once(root.display().to_string()).chain(index.iter().filter_map(|path| {
        let relative = path.strip_prefix(root).ok()?;
        let name = relative.file_name()?;
        Some(format!("{}{}", "  ".repeat(relative.components().count().saturating_sub(1)), name.to_string_lossy()))
    })).collect()
}

impl Drop for TreeDialog {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Relaxed); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_expansion() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a").join("deep")).unwrap();
        std::fs::create_dir_all(d.path().join("b")).unwrap();
        let mut t = TreeDialog::new(&d.path().join("a"), ListOptions { show_hidden: true, show_system: true, ..Default::default() });
        t.root = d.path().to_path_buf();
        let rows = t.rows();
        let names: Vec<String> = rows.iter().skip(1).map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a", "deep", "b"]);
        t.expanded.remove(&d.path().join("a"));
        assert_eq!(t.rows().len(), 3);
    }

    #[test]
    fn everything_tree_uses_only_reachable_folders_on_the_requested_drive() {
        let root = Path::new("C:\\Example");
        let index = indexed_tree(root, [
            "c:\\example\\Team\\Общие", "C:\\Example\\Team", "c:\\example\\Team",
            "C:\\Example\\Hidden\\Omitted", "C:\\ExampleElse\\Outside", "D:\\Example\\Outside",
            "C:\\Example\\..\\Outside", "C:\\Example\\Day 2", "C:\\Example\\Day 10",
        ].into_iter().map(PathBuf::from).collect());
        assert_eq!(print_lines(root, &index.paths), ["C:\\Example", "Day 2", "Day 10", "Team", "  Общие"]);
    }

    #[test]
    fn indexed_quick_search_wraps_across_collapsed_branches_and_rescans() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("a").join("Общие1"), dir.path().join("b").join("Общие2")];
        for path in &paths { std::fs::create_dir_all(path).unwrap(); }
        let mut tree = TreeDialog::new(dir.path(), ListOptions::default());
        tree.select_drive(dir.path().to_owned());
        tree.pattern = "Общи?".into();
        let ctx = egui::Context::default();
        tree.scan_index(&ctx);
        tree.index = Some(tree.reading.take().unwrap().recv_timeout(std::time::Duration::from_secs(3)).unwrap().paths);
        tree.match_folder(None);
        assert_eq!(tree.selected, paths[0]);
        assert!(tree.expanded.contains(paths[0].parent().unwrap()));
        tree.match_folder(Some(true));
        assert_eq!(tree.selected, paths[1]);
        let lines = print_lines(&tree.root, tree.index.as_deref().unwrap());
        assert_eq!(&lines[1..], ["a", "  Общие1", "b", "  Общие2"]);
        tree.match_folder(Some(true));
        assert_eq!(tree.selected, paths[0]);
        tree.match_folder(Some(false));
        assert_eq!(tree.selected, paths[1]);

        let late = dir.path().join("a").join("Новая");
        std::fs::create_dir(&late).unwrap();
        tree.scan_index(&ctx);
        tree.index = Some(tree.reading.take().unwrap().recv_timeout(std::time::Duration::from_secs(3)).unwrap().paths);
        tree.pattern = "Новая".into();
        tree.match_folder(None);
        assert_eq!(tree.selected, late);
    }
}
