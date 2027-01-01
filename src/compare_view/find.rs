//! Match numbers follow the visible comparison, left then right on each aligned row.
use super::{
    Row,
    grid::Content,
    toolbar::{self, key, tool},
};
use crate::theme::Palette;
use egui::{Key, Modifiers, Ui};
use regex::{Regex, RegexBuilder};
use std::ops::Range;

fn search_bar(ui: &mut Ui, pal: &Palette, draw: impl FnOnce(&mut Ui)) {
    let mut bounds = ui.available_rect_before_wrap();
    bounds.min.x = bounds.left().max(bounds.right() - 784.);
    ui.scope_builder(egui::UiBuilder::new().max_rect(bounds), |ui| {
        ui.spacing_mut().interact_size.y = 28.;
        toolbar::bar(ui, pal, draw);
    });
}

#[derive(Default)]
pub(super) struct Find {
    pub open: bool,
    focus: bool,
    pub query: String,
    case: bool,
    word: bool,
    regex: bool,
    reverse: bool,
    changed: bool,
    pattern: Option<Regex>,
    error: Option<String>,
    // Cumulative totals per cell, independent of how many matches each line has.
    ends: Vec<u32>,
    pub current: usize,
}

impl Find {
    pub fn focused(&self, ui: &Ui) -> bool {
        let id = super::widget_id(ui.ctx(), "find-in-comparison");
        self.open && ui.memory(|m| m.has_focus(id))
    }

    pub fn button(&mut self, ui: &mut Ui) {
        if tool(ui, '\u{e721}', "Find", "Find in both panes  (Ctrl+F, F3)", true, self.open) {
            self.open = !self.open;
            self.focus = self.open;
        }
    }

    pub fn invalidate(&mut self) {
        self.changed = true;
    }

    pub fn count(&self) -> usize {
        self.ends.last().copied().unwrap_or(0) as usize
    }

    fn compile(&mut self) {
        self.error = None;
        self.pattern = None;
        if self.query.is_empty() {
            return;
        }
        let mut source = if self.regex { self.query.clone() } else { regex::escape(&self.query) };
        if self.word {
            source = format!(r"\b(?:{source})\b");
        }
        match RegexBuilder::new(&source).case_insensitive(!self.case).size_limit(2 << 20).build() {
            Ok(pattern) => self.pattern = Some(pattern),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn index(&mut self, rows: &[Row], content: &Content<'_>) {
        self.ends.clear();
        let Some(pattern) = &self.pattern else { return };
        let mut total = 0;
        let mut buf = [0; super::HEX_WIDTH * 3];
        self.ends.reserve(rows.len() * 2);
        for row in rows {
            for (side, index) in row.index.into_iter().enumerate() {
                if let Some(index) = index {
                    total += pattern.find_iter(content.line(side, index, &mut buf)).count() as u32;
                }
                self.ends.push(total);
            }
        }
        self.current = self.current.min(total.saturating_sub(1) as usize);
    }

    pub fn matches(&self, row: usize, side: usize, line: &str, mut mark: impl FnMut(Range<usize>, bool)) {
        let cell = row * 2 + side;
        if !self.open || self.ends.is_empty() {
            return;
        }
        let start = if cell == 0 { 0 } else { self.ends[cell - 1] };
        if start == self.ends[cell] {
            return;
        }
        let Some(pattern) = &self.pattern else { return };
        let mut byte = 0;
        let mut character = 0;
        for (i, m) in pattern.find_iter(line).enumerate() {
            character += line[byte..m.start()].chars().count();
            let end = character + m.as_str().chars().count();
            mark(character..end, start as usize + i == self.current);
            character = end;
            byte = m.end();
        }
    }

    /// Returns the row to reveal once, leaving manual scrolling alone on other frames.
    pub fn draw(&mut self, ui: &mut Ui, pal: &Palette, rows: &[Row], content: &Content<'_>) -> Option<usize> {
        let show = key(ui, Modifiers::CTRL, Key::F) || key(ui, Modifiers::NONE, Key::F7);
        let reverse_key = key(ui, Modifiers::CTRL, Key::F3);
        let previous = key(ui, Modifiers::SHIFT, Key::F3);
        let next = key(ui, Modifiers::NONE, Key::F3);
        if show || (previous || next || reverse_key) && !self.open {
            self.open = true;
            self.focus = true;
        }
        if !self.open {
            return None;
        }
        if !egui::Popup::is_any_open(ui.ctx()) && key(ui, Modifiers::NONE, Key::Escape) {
            self.open = false;
            return None;
        }
        let mut reveal = self.focus;
        search_bar(ui, pal, |ui| {
            let id = super::widget_id(ui.ctx(), "find-in-comparison");
            if self.focus {
                crate::dialogs::focus_select(ui, id, 0, self.query.chars().count());
                self.focus = false;
            }
            let focused = self.focused(ui);
            let back = focused && key(ui, Modifiers::SHIFT, Key::Enter);
            let forward = focused && key(ui, Modifiers::NONE, Key::Enter);
            let compact = ui.available_width() < 420.;
            if compact {
                ui.spacing_mut().item_spacing.x = 2.;
                ui.spacing_mut().button_padding.x = 4.;
            }
            let width = (ui.available_width() - if compact { 252. } else { 296. }).clamp(80., 480.);
            let paged = match content {
                Content::Hex(_, _, None) => true,
                Content::Text { docs, .. } => docs[0].page.is_some(),
                Content::Hex(_, _, Some(docs)) => docs[0].page.is_some(),
            };
            let hint = if compact {
                "Find"
            } else if paged {
                "Find on this page"
            } else {
                "Find in both panes"
            };
            let input = egui::TextEdit::singleline(&mut self.query)
                .desired_width(width)
                .min_size(egui::vec2(0., 28.))
                .align(egui::Align2::LEFT_CENTER);
            let mut changed = ui.add(crate::text_edit::custom(input).id(id).hint_text(hint)).changed();
            for (value, label, tip) in [
                (&mut self.case, "Aa", "Match case"),
                (&mut self.word, "ab", "Whole word"),
                (&mut self.regex, ".*", "Regular expression"),
            ] {
                let mut text = egui::RichText::new(label).strong();
                if label == "ab" {
                    text = text.underline();
                }
                if ui.selectable_label(*value, text).on_hover_text(tip).clicked() {
                    *value = !*value;
                    changed = true;
                }
            }
            if changed {
                self.compile();
            }
            if self.changed || changed {
                self.index(rows, content);
                self.changed = false;
            }
            let total = self.count();
            let prev_click = tool(ui, '\u{e76b}', "‹", "Previous match  (Shift+F3)", total > 0, false);
            let next_click = tool(ui, '\u{e76c}', "›", "Next match  (F3)", total > 0, false);
            let width = ui.available_size_before_wrap().x.max(104.);
            ui.allocate_ui_with_layout(
                egui::vec2(width, 28.),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if tool(ui, '\u{e711}', "×", "Close search  (Esc)", true, false) {
                        self.open = false;
                    }
                    let reverse_click =
                        tool(ui, '\u{e895}', "⇄", "Reverse search direction  (Ctrl+F3)", true, self.reverse);
                    let reverse = reverse_key || reverse_click;
                    if reverse {
                        self.reverse = !self.reverse;
                    }
                    if changed {
                        self.current = if self.reverse { total.saturating_sub(1) } else { 0 };
                        reveal = true;
                    }
                    if total > 0 && (reverse || previous || next || back || forward || prev_click || next_click) {
                        let backwards = prev_click || back || previous || !next_click && self.reverse;
                        self.current = (self.current + if backwards { total - 1 } else { 1 }) % total;
                        reveal = true;
                    }
                    let color =
                        if total == 0 && !self.query.is_empty() { ui.visuals().error_fg_color } else { pal.text };
                    if let Some(error) = &self.error {
                        ui.add(egui::Label::new(egui::RichText::new("Invalid pattern").color(color)).truncate())
                            .on_hover_text(error);
                    } else {
                        let count = format!("{} / {total}", if total == 0 { 0 } else { self.current + 1 });
                        ui.add(egui::Label::new(egui::RichText::new(count).color(color)).truncate());
                    }
                },
            );
        });
        (reveal && self.count() > 0).then(|| self.ends.partition_point(|&end| end as usize <= self.current) / 2)
    }
}
