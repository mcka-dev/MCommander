use crate::{app::Preview, ops::Source, plugins::packer::Packers, remote::{Cancellation, JobSession}, vfs::FileEntry};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::SystemTime;

const TEXT_LIMIT: usize = 64 * 1024;
const IMAGE_LIMIT: usize = 8 * 1024 * 1024;

pub(crate) struct QuickPreview {
    source: Source,
    modified: Option<SystemTime>,
    receiver: mpsc::Receiver<Snapshot>,
    result: Arc<Snapshot>,
    cancel: Arc<Cancellation>,
}

struct Snapshot {
    body: Preview,
    prefix: Option<Vec<u8>>,
    size: u64,
}

impl QuickPreview {
    pub fn is_current(&self, source: &Source, modified: Option<SystemTime>) -> bool {
        self.source == *source && self.modified == modified
    }

    pub fn start(ctx: &egui::Context, source: Source, entry: FileEntry, ignored: Arc<crate::ignore_list::IgnoreList>, native: bool,
        packers: Packers,
    ) -> Self {
        let modified = entry.modified;
        let cancel = Arc::new(Cancellation::default());
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        let active = cancel.clone();
        let worker_source = source.clone();
        std::thread::spawn(move || {
            let mut prefix = None;
            let body = load(&ctx, &worker_source, &entry, &active, &ignored, native.then_some(&mut prefix), &packers)
                .unwrap_or_else(|e| Preview::Info(format!("{}\n\nCould not preview the item: {e}", entry.name)));
            if !active.is_cancelled() {
                let _ = sender.send(Snapshot { body, prefix, size: entry.size });
                ctx.request_repaint();
            }
        });
        let result = Arc::new(Snapshot { body: Preview::Info("Loading preview…".into()), prefix: None, size: 0 });
        Self { source, modified, receiver, cancel, result }
    }

    pub fn get(&mut self) -> &Preview {
        self.update();
        &self.result.body
    }

    pub fn native_document(&mut self) -> Option<crate::plugins::lister::Document<'_>> {
        self.update();
        let Source::Fs(path) = &self.source else { return None };
        Some(crate::plugins::lister::Document { path, size: self.result.size, bytes: self.result.prefix.as_deref()? })
    }

    fn update(&mut self) {
        if let Ok(result) = self.receiver.try_recv() {
            self.result = Arc::new(result);
        }
    }
}

#[derive(Default)]
pub(crate) struct SeparateWindow {
    view: Arc<Mutex<WindowState>>,
    pub(crate) builtin_only: bool,
}

#[derive(Default)]
pub(crate) struct WindowState {
    closed: bool,
    find: String,
    find_visible: bool,
    previous: Option<std::ops::Range<usize>>,
    shown: Option<Arc<Snapshot>>,
    pub(crate) wlx: crate::plugins::lister::View,
}

impl SeparateWindow {
    pub(crate) fn reload(&self) {
        self.view.lock().unwrap().reset();
    }

    pub(crate) fn show(&self, ctx: &egui::Context, name: &str, preview: Option<&mut QuickPreview>,
        plugins: &[crate::plugins::Plugin], config: &Path) -> bool {
        let id = egui::ViewportId::from_hash_of("separate-quick-view");
        if self.view.lock().unwrap().closed { return false; }
        let content = preview.map(|preview| {
            preview.update();
            let path = if let Source::Fs(path) = &preview.source { Some(path.clone()) } else { None };
            (preview.result.clone(), path)
        });
        let title = format!("Lister * - [{name}]");
        let builder = egui::ViewportBuilder::default().with_title(title.clone())
            .with_inner_size([720.0, 480.0]).with_min_inner_size([320.0, 240.0]);
        let state = self.view.clone();
        self.view.lock().unwrap().wlx.configure(if self.builtin_only { &[] } else { plugins }, config);
        ctx.show_viewport_deferred(id, builder, move |ui, class| {
            let mut view = state.lock().unwrap();
            if view.wlx.take_input().is_some() || ui.input(|input| input.viewport().close_requested() || input.key_pressed(egui::Key::Escape)
                || input.modifiers.ctrl && input.modifiers.shift && !input.modifiers.alt && input.key_pressed(egui::Key::Q)) {
                view.closed = true;
                view.wlx.clear();
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                return;
            }
            if match (&view.shown, &content) {
                (Some(old), Some((new, _))) => !Arc::ptr_eq(old, new),
                (None, None) => false,
                _ => true,
            } {
                if content.is_some() { view.advance(); } else { view.reset(); }
                view.shown = content.as_ref().map(|(snapshot, _)| snapshot.clone());
            }
            egui::CentralPanel::default().show(ui, |ui| {
                let Some((snapshot, path)) = content.as_ref() else {
                    ui.label("No item under cursor");
                    return;
                };
                if class == egui::ViewportClass::Deferred && view.wlx.available()
                    && let (Some(path), Some(bytes)) = (path, &snapshot.prefix)
                    && let Some(parent) = crate::win::owned_window(&title)
                    && view.wlx.update(parent, ui.max_rect(), None, ui.ctx(),
                        crate::plugins::lister::Document { path, size: snapshot.size, bytes }, true, true)
                {
                    return;
                }
                match &snapshot.body {
                    Preview::Image(texture, size) => {
                        ui.add(egui::Image::new((texture.id(), egui::vec2(size[0] as f32, size[1] as f32)))
                            .max_size(ui.available_size()).shrink_to_fit());
                    }
                    Preview::Info(info) => { ui.label(info); }
                    Preview::Text(text) => view.text(ui, text),
                }
            });
        });
        true
    }
}

impl WindowState {
    pub(crate) fn ids(viewport: egui::ViewportId) -> (egui::Id, egui::Id) {
        (egui::Id::unique(("quick-view-text", viewport)), egui::Id::unique(("quick-view-find", viewport)))
    }

    pub(crate) fn focused(ctx: &egui::Context) -> bool {
        let (body, find) = Self::ids(ctx.viewport_id());
        ctx.memory(|memory| memory.has_focus(body) || memory.has_focus(find))
    }

    pub(crate) fn reset(&mut self) {
        self.previous = None;
        self.wlx.clear();
    }

    pub(crate) fn advance(&mut self) {
        self.previous = None;
        self.wlx.defer_document();
    }

    pub(crate) fn text(&mut self, ui: &mut egui::Ui, mut text: &str) {
        let viewport = ui.ctx().viewport_id();
        let (body, find) = Self::ids(viewport);
        let has_focus = viewport != egui::ViewportId::ROOT || Self::focused(ui.ctx());
        let focus_find = has_focus && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::F)
            || input.consume_key(egui::Modifiers::NONE, egui::Key::F7));
        let mut next = has_focus && ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F7)
            || input.consume_key(egui::Modifiers::NONE, egui::Key::F3)
            || input.consume_key(egui::Modifiers::NONE, egui::Key::F5));
        self.find_visible |= focus_find;
        if self.find_visible {
            ui.horizontal(|ui| {
                let edit = ui.add(crate::text_edit::field(&mut self.find, 280.0).id(find).hint_text("Find text"));
                if focus_find { edit.request_focus(); }
                if edit.changed() { self.previous = None; }
                next |= ui.button("Find next").clicked()
                    || edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            });
        }
        if next && !self.find.is_empty() {
            let start = self.previous.as_ref().map_or(0, |hit| hit.end);
            self.previous = regex::RegexBuilder::new(&regex::escape(&self.find)).case_insensitive(true).build().ok()
                .and_then(|regex| regex.find_at(text, start).or_else(|| regex.find(text)).map(|hit| hit.range()));
            if let Some(hit) = &self.previous {
                let mut state = egui::TextEdit::load_state(ui.ctx(), body).unwrap_or_default();
                let cursor = |index| egui::text::CCursor::new(text[..index].chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(cursor(hit.start), cursor(hit.end))));
                state.store(ui.ctx(), body);
                ui.memory_mut(|mem| mem.request_focus(body));
            } else {
                ui.label("Text not found");
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            let output = egui::TextEdit::multiline(&mut text).id(body).font(egui::TextStyle::Monospace)
                .desired_width(ui.available_width()).show(ui);
            if next && let Some(hit) = &self.previous {
                let cursor = egui::text::CCursor::new(text[..hit.start].chars().count());
                let row = output.galley.pos_from_cursor(cursor).translate(output.galley_pos.to_vec2());
                ui.scroll_to_rect(row, Some(egui::Align::Center));
            }
        });
    }
}

impl Drop for QuickPreview {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn load(ctx: &egui::Context, source: &Source, entry: &FileEntry, cancel: &Arc<Cancellation>,
    ignored: &crate::ignore_list::IgnoreList, prefix: Option<&mut Option<Vec<u8>>>, packers: &Packers,
) -> io::Result<Preview> {
    if entry.is_dir {
        let bytes = match source {
            Source::Fs(path) => crate::vfs::dir_size(path, cancel.flag(), ignored).0,
            Source::Archive { archive, inner, .. } => packers.open(archive, None)?.items.iter()
                .filter(|item| !item.is_dir && crate::archive::within(&item.path, inner)).map(|item| item.size).sum(),
            Source::Remote { conn, path, .. } => crate::remote::directory_bytes(
                &mut JobSession::open_cancellable(conn, cancel.clone())?, conn, path, ignored)?,
        };
        return Ok(Preview::Info(format!("{}\n\nFolder\n{} bytes", entry.name, crate::format::thousands(bytes))));
    }
    let image = crate::viewer::is_image(Path::new(&entry.name)) && entry.size <= IMAGE_LIMIT as u64;
    let bytes = read_sample(source, if image { IMAGE_LIMIT } else { TEXT_LIMIT }, cancel, packers)?;
    if let Some(prefix) = prefix && matches!(source, Source::Fs(_)) {
        *prefix = Some(bytes[..bytes.len().min(8192)].to_vec());
    }
    if image && let Ok(decoded) = image::load_from_memory(&bytes) {
        let decoded = if decoded.width() > 1600 || decoded.height() > 1600 { decoded.thumbnail(1600, 1600) } else { decoded }.to_rgba8();
        let size = [decoded.width() as usize, decoded.height() as usize];
        let tex = ctx.load_texture("quickview", egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw()), egui::TextureOptions::LINEAR);
        return Ok(Preview::Image(tex, size));
    }
    if !crate::viewer::looks_binary(&bytes) {
        Ok(Preview::Text(crate::viewer::decode(&bytes)))
    } else {
        Ok(Preview::Info(format!(
            "{}\n\n{}\n{} bytes\nModified {}",
            entry.name,
            crate::win::type_name(&entry.name, false),
            crate::format::thousands(entry.size),
            entry.modified.map(crate::format::datetime_secs).unwrap_or_default(),
        )))
    }
}

pub(crate) fn read_sample(source: &Source, limit: usize, cancel: &Arc<Cancellation>, packers: &Packers) -> io::Result<Vec<u8>> {
    cancel.check()?;
    let mut bytes = Vec::new();
    match source {
        Source::Fs(path) => crate::viewer::read_head(path, limit as u64),
        Source::Archive { archive, inner, .. } => {
            let index = packers.open(archive, None)?;
            let mut found = false;
            crate::archive::for_each_entry(&index, &|p| p == inner, &mut |_, reader| {
                reader.take(limit as u64).read_to_end(&mut bytes)?;
                found = true;
                Ok(false)
            }, cancel.flag())?;
            if found { Ok(bytes) } else { Err(io::ErrorKind::NotFound.into()) }
        }
        Source::Remote { conn, path, .. } => {
            let mut sess = JobSession::open_cancellable(conn, cancel.clone())?;
            let mut writer = PrefixWriter { bytes, limit };
            let result = sess.call_once(|fs| fs.download(path, &mut writer, &mut |_| !cancel.is_cancelled()));
            cancel.check()?;
            if writer.bytes.len() < limit {
                result?;
            }
            Ok(writer.bytes)
        }
    }
}

struct PrefixWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for PrefixWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let size = data.len().min(self.limit - self.bytes.len());
        if size == 0 && !data.is_empty() { return Err(io::Error::other("Preview limit reached")); }
        self.bytes.extend_from_slice(&data[..size]);
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_preview_reads_the_same_member_and_stops_at_the_preview_limit() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        writer.start_file("nested/test.txt", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(b"hello from archive").unwrap();
        drop(writer.finish().unwrap());
        let source = Source::Archive { archive, inner: "nested/test.txt".into(), is_dir: false };
        let cancel = Arc::default();
        assert_eq!(read_sample(&source, 5, &cancel, &Packers::default()).unwrap(), b"hello");
        cancel.cancel();
        assert!(read_sample(&source, 5, &cancel, &Packers::default()).is_err());
    }

    #[test]
    fn prefix_writer_never_exceeds_limit() {
        let mut writer = PrefixWriter { bytes: Vec::new(), limit: 3 };
        assert!(writer.write_all(b"abcdef").is_err());
        assert_eq!(writer.bytes, b"abc");
    }

    #[test]
    fn replacing_preview_rejects_late_results_after_cursor_changes() {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(Cancellation::default());
        let first = Source::Fs("old".into());
        let second = Source::Fs("new".into());
        let preview = QuickPreview {
            source: first.clone(), modified: None, receiver, cancel: cancel.clone(),
            result: Arc::new(Snapshot { body: Preview::Info("Loading".into()), prefix: None, size: 0 }),
        };
        assert!(preview.is_current(&first, None) && !preview.is_current(&second, None));
        drop(preview);
        assert!(cancel.is_cancelled());
        assert!(sender.send(Snapshot { body: Preview::Text("Late response".into()), prefix: None, size: 0 }).is_err());
    }
}
