use super::{
    Row,
    grid::{Action, Content},
    toolbar::key,
};
use egui::{Event, Key, Modifiers, Popup, Pos2, Rect, Ui, text::CCursorRange};

// Visual row and character column. A selection always belongs to a single pane.
type Point = (usize, usize);

#[derive(Default)]
pub(super) struct Menu {
    pub lines: [Option<usize>; 2],
    pub side: usize,
    selection: Option<[Point; 2]>,
    dragging: bool,
    position: Pos2,
    keyboard: bool,
    pub cursors: [Option<CCursorRange>; 2],
    pub paste: Option<String>,
}

impl Menu {
    pub fn popup_id(ui: &Ui) -> egui::Id {
        ui.make_persistent_id("comparison-menu").with("popup")
    }

    pub fn pointer(&mut self, ui: &Ui, side: usize, row: usize, index: usize, column: usize, editing: bool) {
        let (primary, secondary) =
            ui.input(|input| (input.pointer.primary_pressed(), input.pointer.secondary_pressed()));
        if primary {
            self.side = side;
            self.lines[side] = Some(index);
            self.selection = None;
            self.dragging = !editing;
            if !editing {
                self.selection = Some([(row, column); 2]);
            }
        }
        if self.dragging
            && self.side == side
            && let Some(points) = &mut self.selection
        {
            points[1] = (row, column);
        }
        if secondary {
            self.lines[side].get_or_insert(index);
        }
    }

    pub fn range(&self, side: usize, row: usize, length: usize) -> Option<std::ops::Range<usize>> {
        let [a, b] = self.selection?;
        let (start, end) = (a.min(b), a.max(b));
        if side != self.side || row < start.0 || row > end.0 || a == b {
            return None;
        }
        let left = if row == start.0 { start.1.min(length) } else { 0 };
        let right = if row == end.0 { end.1.min(length) } else { length };
        Some(left..right)
    }

    pub fn double_click(&mut self, row: usize, column: usize, text: &str, whole_line: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let mut start = 0;
        let mut end = text.chars().count();
        if !whole_line {
            for word in text.split_word_bounds() {
                end = start + word.chars().count();
                if column < end {
                    break;
                }
                start = end;
            }
        }
        self.selection = Some([(row, start), (row, end)]);
    }

    fn copy(&self, ui: &Ui, rows: &[Row], content: &Content<'_>, editing: bool) {
        if editing {
            if let Content::Text { docs, .. } = content
                && let Some(cursor) = self.cursors[self.side]
            {
                ui.ctx().copy_text(cursor.slice_str(&docs[self.side].text).to_owned());
            }
            return;
        }
        let Some([a, b]) = self.selection else { return };
        let mut text = String::new();
        let mut first = true;
        let mut buf = [0; super::HEX_WIDTH * 3];
        for i in a.0.min(b.0)..=a.0.max(b.0) {
            let Some(index) = rows[i].index[self.side] else {
                continue;
            };
            let line = content.line(self.side, index, &mut buf);
            if let Some(range) = self.range(self.side, i, line.chars().count()) {
                if !first {
                    text.push('\n');
                }
                text.extend(line.chars().skip(range.start).take(range.len()));
                first = false;
            }
        }
        if !text.is_empty() {
            ui.ctx().copy_text(text);
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        rows: &[Row],
        content: &Content<'_>,
        editing: bool,
        action: &mut Action,
    ) {
        if !ui.input(|i| i.pointer.primary_down()) {
            self.dragging = false;
        }
        if !ui.is_enabled() {
            return;
        }
        let response = ui.interact(rect, ui.make_persistent_id("comparison-menu"), egui::Sense::hover());
        let id = Self::popup_id(ui);
        let open = Popup::is_id_open(ui.ctx(), id);
        let keyboard = key(ui, Modifiers::SHIFT, Key::F10) || key(ui, Modifiers::NONE, Key::Menu);
        let mouse = ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.secondary_clicked());
        if mouse && let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
            // Gaps and empty space below the last line also belong to a pane.
            let side = usize::from(pos.x > rect.center().x);
            if self.side != side {
                self.selection = None;
            }
            self.side = side;
        }
        let selected = if editing {
            self.cursors[self.side].is_some_and(|c| !c.is_empty())
        } else {
            self.selection.is_some_and(|[a, b]| a != b)
        };
        if !open && !Popup::is_any_open(ui.ctx()) {
            if !editing
                && selected
                && !ui.ctx().egui_wants_keyboard_input()
                && ui.input(|i| i.events.contains(&Event::Copy))
            {
                self.copy(ui, rows, content, false);
            }
        }
        if !mouse && !keyboard && !open {
            return;
        }
        if mouse || keyboard {
            self.keyboard = keyboard;
            self.position =
                if keyboard { rect.center() } else { ui.input(|i| i.pointer.interact_pos()).unwrap_or(rect.center()) };
        }
        let layout = crate::menu::Layout::new(ui.ctx());
        let anchor = self.lines[0].zip(self.lines[1]).filter(|_| matches!(content, Content::Text { .. }));
        let popup = Popup::menu(&response)
            .id(id)
            .anchor(self.position)
            .open_memory((mouse || keyboard).then_some(egui::SetOpenCommand::Bool(true)))
            .frame(layout.frame(ui.ctx()));
        popup.show(|ui| {
            let mut first = !ui.is_sizing_pass() && std::mem::take(&mut self.keyboard);
            let mut item = |ui: &mut Ui, enabled, title, shortcut| {
                let r = layout.button(ui, enabled, title, shortcut);
                if enabled && std::mem::take(&mut first) {
                    r.request_focus();
                }
                r
            };
            if item(ui, selected, "Copy selection to clipboard", "Ctrl+C").clicked() {
                self.copy(ui, rows, content, editing);
                ui.close();
            }
            if editing && item(ui, crate::win::clipboard_has_text(), "Paste here", "Ctrl+V").clicked() {
                self.paste = crate::win::clipboard_text().map(|text| text.replace("\r\n", "\n").replace('\r', "\n"));
                ui.ctx().request_repaint();
                ui.close();
            }
            let sync = item(ui, anchor.is_some(), "Resync comparison from here", "");
            if let Some((l, r)) = anchor {
                if sync.on_hover_text(format!("Align left line {} with right line {}", l + 1, r + 1)).clicked() {
                    action.resync = Some([l, r]);
                    ui.close();
                }
            } else {
                sync.on_hover_text("Select a line in each text pane first.");
            }
            if item(ui, true, "Swap panels", "Ctrl+U").clicked() {
                action.swap = true;
                ui.close();
            }
        });
    }
}
