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
        ui.painter().with_clip_rect(clip).text(pos2(left + self.column, y), Align2::LEFT_CENTER, row.label, self.font.clone(), color);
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
        if row.enabled && response.has_focus() {
            ui.painter().add(self.highlight(rect));
        }
        self.paint(ui, rect, &row);
        response
    }
}

pub struct Row<'a> {
    pub label: &'a str,
    pub detail: &'a str,
    pub enabled: bool,
    pub checked: bool,
}
