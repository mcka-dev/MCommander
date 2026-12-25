//! Shared presentation for application menus and egui context menus.

use crate::theme::Palette;
use egui::{Align2, Context, FontId, Frame, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

pub const INSET: f32 = 8.0;
const SHORTCUT_GAP: f32 = 32.0;

pub struct Layout {
    pub palette: Palette,
    pub font: FontId,
    pub column: f32,
}

impl Layout {
    pub fn new(ctx: &Context) -> Self {
        let style = ctx.global_style();
        let palette = if style.visuals.dark_mode { Palette::dark() } else { Palette::light() };
        let font = egui::TextStyle::Button.resolve(&style);
        let column = font.size.max(16.0) + 4.0;
        Self { palette, font, column }
    }

    pub fn frame(&self, ctx: &Context) -> Frame {
        Frame::popup(&ctx.global_style()).fill(self.palette.bar)
            .stroke(Stroke::new(1.0, self.palette.border)).inner_margin(3.0)
    }

    pub fn height(&self) -> f32 {
        (self.font.size + 8.0).round()
    }

    pub fn width<'a>(&self, ctx: &Context, rows: impl Iterator<Item = (&'a str, &'a str)>) -> f32 {
        let measure = |s: &str| ctx.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), self.font.clone(), self.palette.text)).size().x;
        let (label, detail) = rows.fold((0.0_f32, 0.0_f32), |(l, d), (text, hint)| {
            (l.max(measure(text)), d.max(measure(hint)))
        });
        2.0 * INSET + self.column + label + SHORTCUT_GAP + detail
    }

    pub fn highlight(&self, rect: Rect) -> egui::Shape {
        egui::Shape::rect_filled(rect, 2.0, self.palette.cursor_fill)
    }

    pub fn paint(&self, ui: &Ui, rect: Rect, row: &Row<'_>) {
        self.paint_with_mnemonic(ui, rect, row, None);
    }

    pub(crate) fn paint_with_mnemonic(&self, ui: &Ui, rect: Rect, row: &Row<'_>, mnemonic: Option<char>) {
        let pal = &self.palette;
        let color = if row.enabled { pal.text } else { pal.text_dim };
        let left = rect.left() + INSET;
        let y = rect.center().y;
        if row.checked {
            ui.painter().text(pos2(left + self.column * 0.5 - 2.0, y), Align2::CENTER_CENTER, "✔", self.font.clone(), color);
        }
        let mut clip = rect;
        if !row.detail.is_empty() {
            let hint = ui.painter().text(pos2(rect.right() - INSET, y), Align2::RIGHT_CENTER, row.detail, self.font.clone(), color);
            clip.max.x = hint.left() - INSET;
        }
        let painter = ui.painter().with_clip_rect(clip);
        if mnemonic.is_some() {
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(accel_title(row.label, mnemonic, &self.font, color)));
            painter.galley(pos2(left + self.column, y - galley.size().y * 0.5), galley, color);
        } else {
            painter.text(pos2(left + self.column, y), Align2::LEFT_CENTER, row.label, self.font.clone(), color);
        }
    }

    pub fn button(&self, ui: &mut Ui, enabled: bool, label: &str, detail: &str) -> Response {
        self.row_button(ui, Row { label, detail, enabled, checked: false })
    }

    pub fn row_button(&self, ui: &mut Ui, row: Row<'_>) -> Response {
        let width = self.width(ui.ctx(), std::iter::once((row.label, row.detail)));
        let sense = if row.enabled { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_at_least(vec2(width, self.height()), sense);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::MenuItem, row.enabled, row.label));
        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            if row.enabled && response.hovered() {
                response.request_focus();
            } else if response.has_focus() {
                response.surrender_focus();
            }
        }
        // A native child can hold keyboard focus while the pointer is over this menu.
        let highlighted = if ui.input(|input| input.focused) {
            response.has_focus()
        } else {
            response.hovered()
        };
        if row.enabled && highlighted {
            ui.painter().add(self.highlight(rect));
        }
        self.paint(ui, rect, &row);
        response
    }
}

pub(crate) fn accel_title(title: &str, mnemonic: Option<char>, font: &FontId, color: egui::Color32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let plain = TextFormat { font_id: font.clone(), color, ..Default::default() };
    let mut job = LayoutJob::default();
    if let Some((index, letter)) = title.char_indices().find(|(_, letter)| Some(letter.to_ascii_lowercase()) == mnemonic) {
        let underlined = TextFormat { underline: Stroke::new(1.0, color), ..plain.clone() };
        job.append(&title[..index], 0.0, plain.clone());
        job.append(&title[index..index + letter.len_utf8()], 0.0, underlined);
        job.append(&title[index + letter.len_utf8()..], 0.0, plain);
    } else {
        job.append(title, 0.0, plain);
    }
    job
}

pub struct Row<'a> {
    pub label: &'a str,
    pub detail: &'a str,
    pub enabled: bool,
    pub checked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Event, Pos2, RawInput, Shape};

    #[test]
    fn menu_highlights_enabled_row_when_the_window_lacks_keyboard_focus() {
        let ctx = Context::default();
        let frame = |pointer: Option<Pos2>| {
            let mut rows = [Rect::NOTHING; 2];
            let mut highlight_color = Color32::TRANSPARENT;
            let mut output = ctx.run_ui(
                RawInput {
                    focused: false,
                    events: pointer.into_iter().map(Event::PointerMoved).collect(),
                    ..Default::default()
                },
                |ui| {
                    let layout = Layout::new(ui.ctx());
                    highlight_color = layout.palette.cursor_fill;
                    rows[0] = layout.button(ui, true, "Binary (fixed width)", "2").rect;
                    rows[1] = layout.button(ui, false, "Image", "4").rect;
                },
            );
            output.textures_delta.clear();
            let highlights: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|clip| match &clip.shape {
                    Shape::Rect(shape) if shape.fill == highlight_color => Some(shape.rect),
                    _ => None,
                })
                .collect();
            (rows, highlights)
        };

        let (rows, _) = frame(None);
        assert_eq!(frame(Some(rows[0].center())).1, vec![rows[0]]);
        assert!(frame(Some(rows[1].center())).1.is_empty());
    }
}
