use super::{CompareView, Document, Loaded, large};
use crate::theme::Palette;
use egui::{Context, Ui};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

#[cfg(test)]
mod tests;

#[derive(PartialEq)]
enum Change {
    Modified(Option<large::FileId>, u64, Option<SystemTime>),
    Unavailable(io::ErrorKind),
}

impl Change {
    fn label(&self) -> &'static str {
        match self {
            Self::Modified(..) => "Changed on disk",
            Self::Unavailable(io::ErrorKind::NotFound) => "Missing or moved",
            Self::Unavailable(_) => "Cannot read file",
        }
    }
}

enum Baseline {
    Bytes(Arc<Vec<u8>>),
    // Large files stay open without write sharing. Only a replacement can differ.
    Locked(large::FileId),
}

impl Baseline {
    fn check(&self, path: &Path) -> io::Result<Option<Change>> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let same = match self {
            Self::Locked(id) => large::identity(&file)? == *id,
            Self::Bytes(original) => {
                let mut buf = [0; 65536];
                let mut same = meta.len() == original.len() as u64;
                if same {
                    for chunk in original.chunks(buf.len()) {
                        file.read_exact(&mut buf[..chunk.len()])?;
                        if &buf[..chunk.len()] != chunk {
                            same = false;
                            break;
                        }
                    }
                    same &= file.read(&mut buf[..1])? == 0;
                }
                same
            }
        };
        Ok((!same).then(|| Change::Modified(large::identity(&file).ok(), meta.len(), meta.modified().ok())))
    }

    fn current(&self, doc: &Document) -> bool {
        match self {
            Self::Bytes(bytes) => Arc::ptr_eq(bytes, &doc.original),
            Self::Locked(id) => doc.page.as_ref().is_some_and(|p| p.id == *id),
        }
    }
}

impl Loaded {
    fn path(&self, side: usize) -> &Path {
        match self {
            Self::Standard(view) => &view.files[side].path,
            Self::Large(view) => &view.sources[side].0,
        }
    }

    fn baseline(&self, side: usize) -> Baseline {
        match self {
            Self::Standard(view) => {
                let doc = &view.files[side];
                match &doc.page {
                    Some(page) => Baseline::Locked(page.id),
                    None => Baseline::Bytes(doc.original.clone()),
                }
            }
            Self::Large(view) => Baseline::Locked(view.sources[side].1),
        }
    }
}

type Check = [(Baseline, Option<Change>); 2];

#[derive(Default)]
pub(super) struct Watch {
    away: bool,
    requested: bool,
    checking: Option<mpsc::Receiver<Check>>,
    changes: [Option<Change>; 2],
    pub(super) open: bool,
    discard: bool,
    retain_side: Option<usize>,
    copy: Option<(usize, mpsc::Receiver<io::Result<PathBuf>>)>,
    copies: [Option<io::Result<PathBuf>>; 2],
}

impl Watch {
    pub(super) fn copying(&self) -> bool {
        self.copy.is_some()
    }

    pub(super) fn loaded(&mut self) {
        *self = Self { away: self.away, requested: self.requested, ..Default::default() };
    }

    pub(super) fn swap(&mut self) {
        self.changes.swap(0, 1);
        self.requested |= self.checking.take().is_some();
    }

    pub(super) fn banner(&mut self, ui: &mut Ui) {
        if !self.open && self.changes.iter().any(Option::is_some) {
            ui.horizontal_wrapped(|ui| {
                ui.label("The comparison may be out of date.");
                if ui.button("Review changes").clicked() {
                    self.open = true;
                }
            });
        }
    }

    fn save_copy(&mut self, ctx: &Context, side: usize, doc: &Document) -> io::Result<()> {
        let mut page = doc.page.as_ref().map(large::TextPage::snapshot).transpose()?;
        let original = doc.original.clone();
        let path = doc.path.clone();
        let bytes = doc.encoded()?;
        let (tx, rx) = mpsc::channel();
        let viewport = ctx.viewport_id();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let (mut output, temp) = crate::archive::temp_output(path.parent().unwrap())?;
                if let Some(page) = &mut page {
                    page.write_to(&mut output, &original, &bytes)?;
                } else {
                    output.write_all(&bytes)?;
                }
                output.sync_all()?;
                drop(output);
                let target = crate::ops::unique_name(&path);
                crate::safe_output::move_new(&temp, &target)?;
                Ok(target)
            })();
            let _ = tx.send(result);
            ctx.request_repaint_of(viewport);
        });
        self.copy = Some((side, rx));
        Ok(())
    }
}

impl CompareView {
    pub(super) fn finish_reload(&mut self, result: Result<Loaded, String>) -> Result<Loaded, String> {
        let Some(side) = self.external.retain_side.take() else {
            return result;
        };
        let mut loaded = result?;
        let message = "Could not reload safely. Your edits are still open.";
        let (Some(Loaded::Standard(previous)), Loaded::Standard(next)) = (&mut self.current, &mut loaded) else {
            return Err(message.into());
        };
        let old = &previous.files[side];
        let fresh = &next.files[side];
        if !next.editable
            || old.original != fresh.original
            || old.page.as_ref().map(|p| p.id) != fresh.page.as_ref().map(|p| p.id)
        {
            self.external.requested = true;
            return Err(message.into());
        }
        std::mem::swap(&mut previous.files[side], &mut next.files[side]);
        // Only patches for the retained document still refer to valid offsets.
        for history in [&mut previous.undo, &mut previous.redo] {
            history.retain(|entry| entry.side == side);
            for entry in history {
                entry.anchor = None;
            }
        }
        next.undo = std::mem::take(&mut previous.undo);
        next.redo = std::mem::take(&mut previous.redo);
        next.editing = previous.editing;
        next.case_sensitive = previous.case_sensitive;
        next.ignore_spaces = previous.ignore_spaces;
        next.ignore_frequent = previous.ignore_frequent;
        next.rebuild();
        Ok(loaded)
    }

    pub(super) fn check_external(&mut self, ctx: &Context) {
        let watch = &mut self.external;
        let (focused, returned) = ctx.input(|i| (i.focused, i.events.contains(&egui::Event::WindowFocused(true))));
        watch.requested |= returned || (focused && watch.away);
        watch.away = !focused;
        if let Some((side, rx)) = &watch.copy {
            match rx.try_recv() {
                Ok(result) => watch.copies[*side] = Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    watch.copies[*side] = Some(Err(io::Error::other("Copy stopped.")))
                }
                Err(mpsc::TryRecvError::Empty) => return,
            }
            watch.copy = None;
        }
        if self.loading.is_some() {
            return;
        }
        let Some(current) = &self.current else {
            return;
        };
        if let Some(rx) = &watch.checking {
            let results = match rx.try_recv() {
                Ok(results) => Some(results),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            watch.checking = None;
            if let Some(results) = results {
                // A save can finish while the worker is reading the previous version.
                if let Loaded::Standard(view) = current
                    && results.iter().zip(&view.files).any(|((base, _), doc)| !base.current(doc))
                {
                    watch.requested = true;
                } else {
                    let changes = results.map(|(_, change)| change);
                    if changes != watch.changes {
                        watch.open = changes.iter().any(Option::is_some);
                        if !watch.open {
                            watch.copies = Default::default();
                        }
                        watch.discard = false;
                        watch.changes = changes;
                    }
                }
            }
        }
        if focused && watch.requested {
            watch.requested = false;
            let sources = [0, 1].map(|side| (current.path(side).to_owned(), current.baseline(side)));
            let (tx, rx) = mpsc::channel();
            watch.checking = Some(rx);
            let viewport = ctx.viewport_id();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let results = sources.map(|(path, baseline)| {
                    let change = baseline.check(&path).unwrap_or_else(|e| Some(Change::Unavailable(e.kind())));
                    (baseline, change)
                });
                let _ = tx.send(results);
                ctx.request_repaint_of(viewport);
            });
        }
    }

    pub(super) fn external_dialog(&mut self, ctx: &Context, pal: &Palette, width: f32) {
        let Some(current) = &self.current else {
            return;
        };
        let dirty = self.dirty();
        let watch = &mut self.external;
        let edited = [0, 1].map(|side| matches!(current, Loaded::Standard(view) if view.files[side].changed()));
        let conflict = (0..2).any(|side| edited[side] && watch.changes[side].is_some());
        let retain = (0..2).find(|&side| edited[side] && watch.changes[side].is_none());
        let action = match watch.changes {
            [Some(_), None] => "Reload left",
            [None, Some(_)] => "Reload right",
            _ => "Reload both",
        };
        let mut reload = false;
        let (keep, esc) =
            crate::dialogs::modal(ctx, &super::modal_key(ctx, "compare-external"), "Files changed outside MCommander", pal, width, |ui| {
                for (side, label) in ["Left", "Right"].into_iter().enumerate() {
                    let edited = match current {
                        Loaded::Standard(view) => Some(&view.files[side]).filter(|d| d.changed()),
                        _ => None,
                    };
                    if edited.is_none() && watch.changes[side].is_none() {
                        continue;
                    }
                    let state = watch.changes[side].as_ref().map_or("Unchanged on disk", Change::label);
                    let suffix = if edited.is_some() { " · Unsaved edits" } else { "" };
                    ui.strong(format!("{label} · {state}{suffix}"));
                    ui.label(current.path(side).to_string_lossy());
                    if let Some(doc) = edited {
                        match &watch.copies[side] {
                            Some(Ok(path)) => {
                                ui.label(format!("Copy saved to {}", path.display()));
                            }
                            _ => {
                                if let Some(Err(error)) = &watch.copies[side] {
                                    ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                                }
                                if ui
                                    .add_enabled(!watch.copying(), egui::Button::new("Save a copy"))
                                    .on_hover_text(
                                        "Create a numbered copy beside the original without overwriting any file.",
                                    )
                                    .clicked()
                                    && let Err(error) = watch.save_copy(ctx, side, doc)
                                {
                                    watch.copies[side] = Some(Err(error));
                                }
                            }
                        }
                    }
                    ui.add_space(8.);
                }
                if watch.copying() {
                    ui.label("Saving a copy…");
                    return false;
                }
                if retain.is_some() {
                    ui.label("Edits on the unchanged side will be kept.");
                }
                if conflict {
                    let warning = match (edited, &watch.changes) {
                        ([true, true], [Some(_), Some(_)]) => "Discard my edits on both sides when reloading",
                        ([true, _], [Some(_), _]) => "Discard my edits on the left when reloading",
                        _ => "Discard my edits on the right when reloading",
                    };
                    ui.checkbox(&mut watch.discard, warning);
                }
                ui.separator();
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 24.),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        let size = egui::vec2(128., 24.);
                        let keep = ui
                            .add_sized(size, egui::Button::new(if dirty { "Keep editing" } else { "Keep open" }))
                            .clicked();
                        reload = ui
                            .add_enabled(!conflict || watch.discard, egui::Button::new(action).min_size(size))
                            .clicked();
                        keep || crate::dialogs::default_enter(ui)
                    },
                )
                .inner
            });
        if !watch.copying() && (keep || esc || reload) {
            watch.open = false;
            watch.discard = false;
            watch.copies = Default::default();
            if reload && !esc && !keep {
                watch.retain_side = retain;
                // Use the displayed documents, even if a different path was typed into a field.
                self.paths = [0, 1].map(|side| current.path(side).to_string_lossy().into_owned());
                self.text_page = match current {
                    Loaded::Standard(view) => view.files[0].page.as_ref().map(|p| p.index),
                    _ => None,
                };
                self.compare(ctx);
            }
            ctx.request_repaint();
        }
    }
}
