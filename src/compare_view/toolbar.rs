use super::Comparison;
use crate::theme::Palette;
use egui::{Button, FontFamily, FontId, Key, Modifiers, RichText, Ui, vec2};

pub(super) fn key(ui: &Ui, modifiers: Modifiers, key: Key) -> bool {
    ui.is_enabled() && ui.input_mut(|input| input.consume_key(modifiers, key))
}

pub(super) fn icon(ui: &Ui, glyph: char, fallback: &'static str) -> RichText {
    let font = FontId::new(16., FontFamily::Name(crate::fonts::ICON_FAMILY.into()));
    if ui.fonts_mut(|f| f.definitions().families.contains_key(&font.family) && f.has_glyph(&font, glyph)) {
        RichText::new(glyph).font(font)
    } else {
        RichText::new(fallback)
    }
}

fn flat_button<'a>(content: impl egui::IntoAtoms<'a>, height: f32) -> Button<'a> {
    Button::new(content).frame(true).frame_when_inactive(false).corner_radius(4).min_size(vec2(32., height))
}

pub(super) fn tool(ui: &mut Ui, glyph: char, fallback: &'static str, tip: &str, enabled: bool, selected: bool) -> bool {
    let text = icon(ui, glyph, fallback);
    let response = ui.add_enabled(enabled, flat_button(text, 28.).selected(selected).frame_when_inactive(selected));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    response.on_hover_text(tip).clicked()
}

// Keep the whole navigation group together when the left tools wrap.
pub(super) fn navigation(
    ui: &mut Ui,
    find: &mut super::find::Find,
    prev: bool,
    next: bool,
    counter: Option<&str>,
) -> isize {
    let count_width = counter.map_or(0., |text| {
        ui.painter()
            .layout_no_wrap(text.into(), egui::TextStyle::Body.resolve(ui.style()), ui.visuals().text_color())
            .size()
            .x
            .ceil()
            + 8.
    });
    let reserved = 124. + count_width;
    if ui.available_size_before_wrap().x < reserved {
        ui.end_row();
    }
    let size = vec2(ui.available_size_before_wrap().x, 28.);
    ui.allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if let Some(text) = counter {
            ui.label(text).on_hover_text("Current difference / total differences");
        }
        let down = tool(ui, '\u{e74b}', "↓", "Next difference  (Alt+Down)", next, false);
        let up = tool(ui, '\u{e74a}', "↑", "Previous difference  (Alt+Up)", prev, false);
        ui.separator();
        find.button(ui);
        if up || key(ui, Modifiers::ALT, Key::ArrowUp) {
            -1
        } else if down || key(ui, Modifiers::ALT, Key::ArrowDown) {
            1
        } else {
            0
        }
    })
    .inner
}

fn copy_button(ui: &mut Ui, to: usize, enabled: bool) -> bool {
    let tip = ["Copy block to left  (Alt+Left in edit mode)", "Copy block to right  (Alt+Right in edit mode)"][to];
    ui.add_enabled_ui(enabled, |ui| {
        let response = ui.add(flat_button("", 28.));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
        let painter = ui.painter();
        let stroke = egui::Stroke::new(1.7, ui.style().interact(&response).fg_stroke.color);
        let direction: f32 = if to == 0 { -1. } else { 1. };
        let point = |x, y| response.rect.center() + vec2(direction * x, y);
        for x in [-8., -2.] {
            painter.add(egui::Shape::line(vec![point(x, -5.), point(x + 5., 0.), point(x, 5.)], stroke));
        }
        painter.line_segment([point(8., -7.), point(8., 7.)], stroke);
        response.on_hover_text(tip).clicked()
    })
    .inner
}

pub(super) fn save_button(ui: &mut Ui, side: usize, file: &super::Document) -> bool {
    let label = ["Save left", "Save right"][side];
    ui.add_enabled_ui(file.changed(), |ui| {
        let mut job = egui::text::LayoutJob::default();
        let symbol = icon(ui, '\u{e74e}', "↓");
        symbol.append_to(&mut job, ui.style(), egui::FontSelection::Default, egui::Align::Center);
        if ui.available_width() >= 200. {
            job.append(
                label,
                6.,
                egui::TextFormat::simple(egui::TextStyle::Button.resolve(ui.style()), ui.visuals().text_color()),
            );
        }
        let response = ui.add(flat_button(job, 24.));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, file.changed(), label));
        response
            .on_hover_ui(|ui| {
                ui.label(label);
                ui.label(file.path.to_string_lossy());
            })
            .clicked()
    })
    .inner
}

pub(super) fn bar(ui: &mut Ui, pal: &Palette, draw: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE.fill(pal.bar).inner_margin(4).corner_radius(4).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.visuals_mut().button_frame = false;
        ui.spacing_mut().item_spacing = vec2(4., 4.);
        ui.horizontal_wrapped(draw);
    });
}

impl Comparison {
    pub(super) fn toolbar(&mut self, ui: &mut Ui, pal: &Palette, status: &mut String, editable: bool) {
        bar(ui, pal, |ui| {
            let mut rebuild = false;
            if editable {
                ui.add_enabled_ui(!self.binary, |ui| {
                    self.history_tools(ui, status);
                    ui.separator();
                    if tool(ui, '\u{e70f}', "Edit", "Edit text  (F6)", true, self.editing)
                        || key(ui, Modifiers::NONE, Key::F6)
                    {
                        self.editing = !self.editing;
                        rebuild |= self.show_changed;
                    }
                    for (to, arrow) in [Key::ArrowLeft, Key::ArrowRight].into_iter().enumerate() {
                        if copy_button(ui, to, !self.hunks.is_empty()) || self.editing && key(ui, Modifiers::ALT, arrow)
                        {
                            self.copy_hunk(to);
                            status.clear();
                        }
                    }
                });
                ui.separator();
            }
            if self.files[0].page.is_none() {
                let blocked = if !self.can_decode() {
                    Some("These files require binary mode")
                } else if self.editable && self.files.iter().any(super::Document::changed) {
                    Some("Save or undo edits before switching to binary mode")
                } else {
                    None
                };
                let mut binary = self.binary;
                let toggle = ui
                    .add_enabled(blocked.is_none(), egui::Checkbox::new(&mut binary, "Binary"))
                    .on_disabled_hover_text(blocked.unwrap_or_default())
                    .on_hover_text("Compare exact bytes, including BOM and line endings  (Ctrl+B)");
                if blocked.is_none() && (toggle.changed() || key(ui, Modifiers::CTRL, Key::B)) {
                    self.binary = !self.binary;
                    self.editing = false;
                    self.current = 0;
                    self.grid.reset_position();
                    status.clear();
                    rebuild = true;
                    ui.ctx().request_repaint();
                }
            }
            if !self.editing {
                if tool(ui, '\u{e71c}', "≡", "Only differences", true, self.show_changed) {
                    self.show_changed = !self.show_changed;
                    rebuild = true;
                }
                if self.show_changed {
                    rebuild |= ui
                        .add(egui::DragValue::new(&mut self.context_lines).range(0..=50).suffix(" context lines"))
                        .changed();
                }
            }
            if !self.binary {
                let mut settings = icon(ui, '\u{e713}', "Options");
                if !self.case_sensitive || self.ignore_spaces || self.ignore_frequent {
                    settings = settings.color(pal.accent);
                }
                let (response, _) =
                    egui::containers::menu::MenuButton::from_button(flat_button(settings, 28.)).ui(ui, |ui| {
                        rebuild |= ui.checkbox(&mut self.case_sensitive, "Case sensitive").changed();
                        rebuild |= ui.checkbox(&mut self.ignore_spaces, "Ignore repeated spaces").changed();
                        rebuild |= ui.checkbox(&mut self.ignore_frequent, "Ignore frequent lines").changed();
                    });
                response.on_hover_text("Comparison options");
            }
            if rebuild {
                self.rebuild();
                self.jump(0);
                self.scroll_to.get_or_insert(0);
            }
            let counter = (!self.hunks.is_empty()).then(|| format!("{} / {}", self.current + 1, self.hunks.len()));
            let step = navigation(
                ui,
                &mut self.grid.find,
                self.current > 0,
                self.current + 1 < self.hunks.len(),
                counter.as_deref(),
            );
            if step != 0 {
                self.jump(step);
            }
        });
    }

    fn history_tools(&mut self, ui: &mut Ui, status: &mut String) {
        let undo = tool(ui, '\u{e7a7}', "↶", "Undo  (Ctrl+Z)", !self.undo.is_empty(), false);
        let redo = tool(ui, '\u{e7a6}', "↷", "Redo  (Ctrl+Shift+Z)", !self.redo.is_empty(), false);
        let paths = [0, 1].map(|side| super::path_id(ui.ctx(), side));
        let shortcuts = !self.grid.find.focused(ui)
            && !ui.memory(|m| paths.into_iter().any(|id| m.has_focus(id)));
        // egui accepts extra Shift on Ctrl+Z, so match Redo first.
        let command =
            |ui: &mut Ui, extra, k| key(ui, Modifiers::CTRL | extra, k) || key(ui, Modifiers::COMMAND | extra, k);
        let repeat =
            redo || shortcuts && (command(ui, Modifiers::SHIFT, Key::Z) || command(ui, Modifiers::NONE, Key::Y));
        if repeat
            || undo
            || shortcuts && (command(ui, Modifiers::NONE, Key::Z) || key(ui, Modifiers::ALT, Key::Backspace))
        {
            self.apply_history(repeat);
            status.clear();
            ui.ctx().request_repaint();
        }
    }
}
