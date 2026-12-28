//! Both panes use one vertical coordinate system. Gaps never enter the text buffers.
use super::{Document, HEX_WIDTH, Hunk, Row, RowKind, find::Find, text_changes};
use crate::theme::Palette;
use egui::{Align2, Color32, FontId, Galley, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashMap;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
struct Ink {
    line: Color32,
    mark: Color32,
}

fn colors(pal: &Palette) -> [Ink; 3] {
    let c = Color32::from_rgb;
    if pal.dark {
        [
            Ink { line: c(65, 36, 41), mark: c(255, 151, 152) },
            Ink { line: c(25, 56, 45), mark: c(112, 225, 163) },
            Ink { line: c(58, 49, 32), mark: c(255, 204, 114) },
        ]
    } else {
        [
            Ink { line: c(255, 232, 232), mark: c(172, 37, 55) },
            Ink { line: c(222, 248, 232), mark: c(14, 112, 66) },
            Ink { line: c(255, 245, 214), mark: c(139, 84, 0) },
        ]
    }
}

fn stacked_footer(ui: &Ui) -> bool {
    ui.available_width() < 600.
}

fn body_height(ui: &Ui, row_height: f32) -> f32 {
    let footer_space = if stacked_footer(ui) { 72. } else { 44. };
    (ui.available_height() - footer_space - SCROLL).max(row_height * 2.)
}

pub(super) fn empty_body(ui: &mut Ui) {
    let row_height = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.).ceil().max(22.);
    ui.add_space(body_height(ui, row_height) + SCROLL);
}

pub(super) fn footer(ui: &mut Ui, pal: &Palette, status: &str) -> bool {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let inks = colors(pal);
    let legend = [("− Removed", inks[0]), ("+ Added", inks[1]), ("~ Changed", inks[2])]
        .map(|(label, ink)| ui.painter().layout_no_wrap(label.into(), font.clone(), ink.mark));
    let width = legend.iter().map(|g| g.size().x).sum::<f32>() + 24.;
    let stacked = stacked_footer(ui);
    let row = ui.text_style_height(&egui::TextStyle::Body).max(24.);
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), if stacked { row * 2. + 4. } else { row }), Sense::hover());
    let center = rect.bottom() - row * 0.5;
    let mut x = rect.center().x - width * 0.5;
    for item in legend {
        let next = x + item.size().x + 12.;
        let y = if stacked { rect.top() + row * 0.5 } else { center };
        ui.painter().galley(pos2(x, y - item.size().y * 0.5), item, pal.text);
        x = next;
    }
    let close = Rect::from_center_size(pos2(rect.right() - 42., center), vec2(84., row));
    if !status.is_empty() {
        let right = if stacked { close.left() } else { rect.center().x - width * 0.5 };
        let bounds = Rect::from_min_max(pos2(rect.left(), center - row * 0.5), pos2(right - 12., center + row * 0.5));
        ui.new_child(
            egui::UiBuilder::new()
                .id_salt("comparison-status")
                .max_rect(bounds)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        )
        .add(egui::Label::new(egui::RichText::new(status).color(pal.text)).truncate())
        .on_hover_text(status);
    }
    ui.place(close, egui::Button::new("Close").min_size(close.size())).clicked()
}

// Return character ranges, as used by egui rows. Keep clusters together and
// bound the inner LCS for minified files and other unusually long lines.
pub(super) fn inline_changes(left: &str, right: &str) -> Vec<Hunk> {
    let prefix = left
        .graphemes(true)
        .zip(right.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum::<usize>();
    let suffix = left[prefix..]
        .graphemes(true)
        .rev()
        .zip(right[prefix..].graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum::<usize>();
    let start = left[..prefix].chars().count();
    let parts = [left, right].map(|s| &s[prefix..s.len() - suffix]);
    if parts == ["", ""] {
        return Vec::new();
    }
    let whole = || {
        let [left, right] = parts.map(|s| start..start + s.chars().count());
        vec![Hunk { left, right }]
    };
    if parts.iter().any(|s| s.is_empty() || s.len() > 1024) {
        return whole();
    }
    let [a, b] = parts.map(|s| s.graphemes(true).collect::<Vec<_>>());
    if a.len() * b.len() > 32_768 {
        return whole();
    }
    let mut changes = text_changes(&a, &b, false);
    for (side, clusters) in [a, b].iter().enumerate() {
        let mut offsets = vec![start];
        for cluster in clusters {
            offsets.push(offsets.last().unwrap() + cluster.chars().count());
        }
        for change in &mut changes {
            let range = if side == 0 { &mut change.left } else { &mut change.right };
            *range = offsets[range.start]..offsets[range.end];
        }
    }
    changes
}

// Map normalized character boundaries back to the original editor rows.
fn normalized_line(text: &str, case_sensitive: bool, ignore_spaces: bool) -> (String, Vec<usize>) {
    let normalized = super::comparison_line(text, case_sensitive, ignore_spaces);
    let mut boundaries = Vec::with_capacity(normalized.len() + 1);
    let mut space = None;
    for (index, ch) in text.chars().enumerate() {
        if ignore_spaces && ch.is_whitespace() {
            if !boundaries.is_empty() {
                space.get_or_insert(index);
            }
            continue;
        }
        if let Some(start) = space.take() {
            boundaries.push(start);
        }
        let length = if case_sensitive { 1 } else { ch.to_lowercase().count() };
        boundaries.extend(std::iter::repeat_n(index, length));
    }
    boundaries.push(space.unwrap_or_else(|| text.chars().count()));
    (normalized, boundaries)
}
pub(super) fn text_highlights(lines: [&str; 2], case_sensitive: bool, ignore_spaces: bool) -> Vec<Hunk> {
    if (case_sensitive && !ignore_spaces) || lines.iter().any(|line| line.len() > 4096) {
        return inline_changes(lines[0], lines[1]);
    }
    let [(left, a), (right, b)] = lines.map(|s| normalized_line(s, case_sensitive, ignore_spaces));
    let mut edits = inline_changes(&left, &right);
    for edit in &mut edits {
        edit.left = a[edit.left.start]..a[edit.left.end];
        edit.right = b[edit.right.start]..b[edit.right.end];
    }
    edits
}

fn hex_highlights([a, b]: [&[u8]; 2]) -> Vec<Hunk> {
    (0..a.len().max(b.len()))
        .filter(|&j| a.get(j) != b.get(j))
        .map(|j| {
            let range = j * 3..j * 3 + 2;
            Hunk { left: range.clone(), right: range }
        })
        .collect()
}

pub(super) type HexBuffer = [u8; HEX_WIDTH * 3];

fn hex_line<'a>(bytes: &[u8], buf: &'a mut HexBuffer) -> &'a str {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    for (i, &byte) in bytes.iter().enumerate() {
        buf[i * 3] = DIGITS[(byte >> 4) as usize];
        buf[i * 3 + 1] = DIGITS[(byte & 15) as usize];
        buf[i * 3 + 2] = b' ';
    }
    std::str::from_utf8(&buf[..(bytes.len() * 3).saturating_sub(1)]).unwrap()
}

fn text_line<'a>(doc: &'a Document, starts: &[usize], line: usize) -> &'a str {
    let end = starts.get(line + 1).map_or(doc.text.len(), |next| next - 1);
    &doc.text[starts[line]..end]
}

pub(super) enum Content<'a> {
    Text { docs: &'a mut [Document; 2], starts: &'a [Vec<usize>; 2], case_sensitive: bool, ignore_spaces: bool },
    Hex([&'a [u8]; 2], u64, Option<&'a [Document; 2]>),
}

impl Content<'_> {
    pub fn line<'a>(&'a self, side: usize, index: usize, buf: &'a mut HexBuffer) -> &'a str {
        match self {
            Self::Text { docs, starts, .. } => text_line(&docs[side], &starts[side], index),
            Self::Hex(data, ..) => {
                let from = index * HEX_WIDTH;
                hex_line(&data[side][from..(from + HEX_WIDTH).min(data[side].len())], buf)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Grid {
    pub find: Find,
    pub(super) menu: super::context::Menu,
    swapped: bool,
    pub editors_initialized: bool,
    pub caret: Option<(usize, usize)>,
    pub target_byte: Option<(usize, usize)>,
    wheel_points: f32,
    divider_wheel: bool,
    x: [usize; 2],
    widths: [usize; 2],
    highlights: HashMap<usize, Vec<Hunk>>,
}

#[derive(Default)]
pub(super) struct Action {
    pub save: Option<usize>,
    pub swap: bool,
    pub resync: Option<[usize; 2]>,
    pub step: isize,
    pub select: Option<usize>,
    pub copy_to: Option<usize>,
    pub edits: [Vec<super::history::Patch>; 2],
}

const MIDDLE: f32 = 60.0;
const SCROLL: f32 = 12.0;

impl Grid {
    pub fn swap(&mut self, rows: &mut [Row], hunks: &mut [Hunk]) {
        for row in rows {
            row.index.swap(0, 1);
        }
        for hunk in hunks {
            std::mem::swap(&mut hunk.left, &mut hunk.right);
        }
        self.swapped = !self.swapped;
        self.x.swap(0, 1);
        self.widths.swap(0, 1);
        self.highlights.clear();
        self.find.invalidate();
        self.menu.side = 1 - self.menu.side;
        self.menu.lines.swap(0, 1);
        self.menu.cursors.swap(0, 1);
    }

    pub fn reset_widths(&mut self) {
        self.target_byte = None;
        self.menu = Default::default();
        self.find.invalidate();
        self.widths = [0; 2];
        self.highlights.clear();
    }

    pub fn reset_position(&mut self) {
        self.x = [0; 2];
        self.editors_initialized = false;
        self.caret = None;
        self.find.current = 0;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        rows: &[Row],
        current: Option<usize>,
        scroll_to: Option<usize>,
        mut content: Content<'_>,
        editing: bool,
        transfers: Option<&[Hunk]>,
    ) -> Action {
        let mut action = Action::default();
        let reveal = self.find.draw(ui, pal, rows, &content);
        // Consume Ctrl+U before TextEdit can interpret it as a deletion.
        action.swap =
            !egui::Popup::is_any_open(ui.ctx()) && super::toolbar::key(ui, egui::Modifiers::CTRL, egui::Key::U);
        let middle = if transfers.is_some() { MIDDLE } else { 16.0 };
        let files = match &content {
            Content::Text { docs, .. } => Some(&**docs),
            Content::Hex(_, _, docs) => *docs,
        };
        if let Some(files) = files {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = middle;
                ui.columns(2, |panes| {
                    for (side, (ui, file)) in panes.iter_mut().zip(files).enumerate() {
                        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
                        let title = if file.changed() { format!("* {name}") } else { name.into_owned() };
                        ui.spacing_mut().item_spacing.x = 8.;
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if transfers.is_some() && super::toolbar::save_button(ui, side, file) {
                                    action.save = Some(side);
                                }
                                if (ui.available_width() >= 168. || transfers.is_none())
                                    && let Some(bom) = file.bom_label()
                                {
                                    ui.weak(bom);
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(egui::RichText::new(title).strong()).truncate())
                                        .on_hover_text(file.path.to_string_lossy());
                                });
                            });
                        });
                    }
                });
            });
        }
        if let Some(i) = reveal
            && let RowKind::Difference(n) = rows[i].kind
        {
            action.select = Some(n);
        }
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let row_height = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.0).ceil().max(22.0);
        let height = body_height(ui, row_height);
        let cell = ui.painter().layout_no_wrap("0".into(), font.clone(), pal.text).size().x;
        let digits = match &content {
            Content::Hex(data, base, _) => {
                let last = base + data[0].len().max(data[1].len()).saturating_sub(1) as u64;
                (last.max(1).ilog(16) + 1).max(8)
            }
            Content::Text { starts, .. } => starts[0].len().max(starts[1].len()).ilog10().max(2) + 1,
        };
        let gutter = (digits as f32 * cell).ceil() + 28.0;
        let inks = colors(pal);
        let mut area = egui::ScrollArea::vertical()
            .id_salt("aligned-comparison")
            .min_scrolled_height(0.0)
            .max_height(height)
            .auto_shrink([false, false]);
        if let Some(row) = reveal.or(scroll_to) {
            area = area.vertical_scroll_offset(row.saturating_sub(2) as f32 * row_height);
        }
        let mut tracks = [Rect::NOTHING; 2];
        let menu_open = egui::Popup::is_id_open(ui.ctx(), super::context::Menu::popup_id(ui));
        let output = area.show_viewport(ui, |ui, viewport| {
            let width = ui.available_width();
            let top = ui.cursor().min;
            let surface = Rect::from_min_size(top, vec2(width, (rows.len() as f32 * row_height).max(height)));
            ui.set_min_size(surface.size());
            let center = surface.center().x;
            let divider = Rect::from_min_size(pos2(center - middle * 0.5, top.y), vec2(middle, surface.height()));
            if ui.is_enabled() {
                let over = ui.rect_contains_pointer(divider);
                let pending = &mut self.wheel_points;
                ui.input_mut(|input| {
                    for event in &input.events {
                        if let egui::Event::MouseWheel { unit, source, delta, modifiers, .. } = event
                            && delta.y != 0.
                            && modifiers.is_none()
                        {
                            self.divider_wheel = over;
                            if !over {
                                *pending = 0.;
                                continue;
                            }
                            match unit {
                                egui::MouseWheelUnit::Point if *source != egui::MouseWheelSource::Wheel => {
                                    if pending.signum() != delta.y.signum() {
                                        *pending = 0.;
                                    }
                                    *pending += delta.y;
                                    action.step -= ((*pending / 36.) as isize).clamp(-1, 1);
                                    *pending %= 36.;
                                }
                                _ => action.step -= delta.y.signum() as isize,
                            }
                        }
                    }
                    if self.divider_wheel || over {
                        input.smooth_scroll_delta.y = 0.;
                    }
                });
            }
            let mut panes = [surface; 2];
            panes[0].max.x = center - middle * 0.5;
            panes[1].min.x = center + middle * 0.5;
            let painter = ui.painter().clone();
            painter.rect_filled(surface, 0.0, pal.bar);
            for (side, pane) in panes.iter().enumerate() {
                if !editing {
                    ui.interact(*pane, ui.scope_id().with(("select", side)), Sense::click_and_drag())
                        .on_hover_cursor(egui::CursorIcon::Text);
                }
                painter.rect_filled(*pane, 0.0, pal.list_bg);
                let mut numbers = *pane;
                numbers.max.x = pane.left() + gutter;
                painter.rect_filled(numbers, 0.0, pal.face);
                painter.vline(numbers.right(), numbers.y_range(), Stroke::new(1.0, pal.col_sep));
                tracks[side] = *pane;
                tracks[side].min.x += gutter + 6.0;
                if ui.rect_contains_pointer(*pane) {
                    let delta = ui.input(|input| input.smooth_scroll_delta.x);
                    self.x[side] = (self.x[side] as f32 - delta).max(0.0) as usize;
                }
            }
            let start = ((viewport.top() / row_height).floor() as usize).min(rows.len());
            let end = ((viewport.bottom() / row_height).ceil() as usize).min(rows.len());
            if self.highlights.len() > 1024 {
                self.highlights.clear();
            }
            let mut buttons = Vec::new();
            let mut hex = [[0; HEX_WIDTH * 3]; 2];
            for i in start..end {
                let row = rows[i];
                let y = top.y + i as f32 * row_height;
                let band = Rect::from_min_size(pos2(top.x, y), vec2(width, row_height));
                if let RowKind::Folded(count) = row.kind {
                    painter.rect_filled(band, 0.0, pal.face);
                    let label =
                        if count == 1 { "1 unchanged line".to_owned() } else { format!("{count} unchanged lines") };
                    painter.text(band.center(), Align2::CENTER_CENTER, label, font.clone(), pal.text_dim);
                    continue;
                }
                let difference = match row.kind {
                    RowKind::Difference(n) => Some(n),
                    _ => None,
                };
                let active = difference.is_some() && difference == current;
                let kind = match row.index {
                    [Some(_), None] => 0,
                    [None, Some(_)] => 1,
                    _ => 2,
                };
                let ink = inks[kind];
                let pair = difference.is_some() && kind == 2;
                let lines: [&str; 2];
                let ranges: &[Hunk];
                match &content {
                    Content::Text { docs, starts, case_sensitive, ignore_spaces } => {
                        lines = std::array::from_fn(|side| {
                            row.index[side].map_or("", |n| text_line(&docs[side], &starts[side], n))
                        });
                        ranges = if pair {
                            self.highlights
                                .entry(i)
                                .or_insert_with(|| text_highlights(lines, *case_sensitive, *ignore_spaces))
                        } else {
                            &[]
                        };
                    }
                    Content::Hex(data, ..) => {
                        let bytes: [&[u8]; 2] = std::array::from_fn(|side| {
                            row.index[side].map_or(&[][..], |index| {
                                let from = index * HEX_WIDTH;
                                &data[side][from..(from + HEX_WIDTH).min(data[side].len())]
                            })
                        });
                        let [a, b] = &mut hex;
                        lines = [hex_line(bytes[0], a), hex_line(bytes[1], b)];
                        ranges =
                            if pair { self.highlights.entry(i).or_insert_with(|| hex_highlights(bytes)) } else { &[] };
                    }
                }
                for side in 0..2 {
                    let rect = band.intersect(panes[side]);
                    let clip = rect.intersect(tracks[side]);
                    if difference.is_some() {
                        if row.index[side].is_none() {
                            hatch(&painter, rect, pal);
                        } else {
                            painter.rect_filled(rect, 0.0, ink.line);
                            painter.text(
                                pos2(rect.left() + gutter - 12.0, rect.center().y),
                                Align2::CENTER_CENTER,
                                ["−", "+", "~"][kind],
                                font.clone(),
                                ink.mark,
                            );
                        }
                        if active {
                            painter.rect_filled(Rect::from_min_size(rect.min, vec2(3.0, row_height)), 0.0, pal.accent);
                        }
                    }
                    let Some(index) = row.index[side] else { continue };
                    let number = match &content {
                        Content::Hex(_, base, _) => format!("{:08X}", base + (index * HEX_WIDTH) as u64),
                        _ => (index + 1).to_string(),
                    };
                    painter.text(
                        pos2(rect.left() + gutter - 24.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        number,
                        font.clone(),
                        if difference.is_some() { ink.mark } else { pal.text_dim },
                    );
                    if !clip.is_positive() {
                        continue;
                    }
                    let galley = painter.layout_no_wrap(lines[side].into(), font.clone(), pal.text);
                    self.widths[side] = self.widths[side].max(galley.size().x.ceil() as usize + 8);
                    let mut origin = pos2(clip.left() - self.x[side] as f32, rect.center().y - galley.size().y * 0.5);
                    let clipped = painter.with_clip_rect(clip);
                    if let Some(line) = galley.rows.first() {
                        if ui.is_enabled()
                            && ui.rect_contains_pointer(rect)
                            && let Some(point) = ui.input(|i| i.pointer.interact_pos())
                        {
                            let column = line.char_at(point.x - origin.x).0;
                            self.menu.pointer(ui, side, i, index, column, editing);
                            let whole_line = ui.input(|i| {
                                i.pointer.button_triple_clicked(egui::PointerButton::Primary)
                                    || (point.x < clip.left() && i.pointer.primary_clicked())
                            });
                            if !editing
                                && (whole_line
                                    || ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary)))
                            {
                                self.menu.double_click(i, column, lines[side], whole_line);
                            }
                        }
                        if self.menu.lines[side] == Some(index) && matches!(content, Content::Text { .. }) {
                            painter.hline(
                                rect.left() + 4.0..=clip.left() - 8.0,
                                rect.bottom() - 2.,
                                Stroke::new(2., pal.accent),
                            );
                        }
                        let glyph = |n: usize| line.glyphs.get(n).map_or(line.size.x, |g| g.pos.x);
                        let target = self
                            .target_byte
                            .filter(|&(row, byte)| row == i && byte * 3 < line.glyphs.len())
                            .map(|(_, byte)| (byte * 3)..(byte * 3 + 2));
                        let mut focus = None;
                        if reveal == Some(i) {
                            self.find.matches(i, side, lines[side], |span, active| {
                                if active {
                                    focus = Some(span);
                                }
                            });
                        } else if reveal.is_none() && scroll_to == Some(i) && !editing {
                            focus = target
                                .clone()
                                .or_else(|| {
                                    ranges.first().map(|h| if side == 0 { h.left.clone() } else { h.right.clone() })
                                })
                                .or_else(|| difference.map(|_| 0..1));
                        }
                        if let Some(span) = focus {
                            let x = glyph(span.start);
                            let offset = self.x[side] as f32;
                            if x < offset || glyph(span.end) > offset + clip.width() {
                                let limit = (galley.size().x + 8. - clip.width()).max(0.);
                                self.x[side] = (x - clip.width() * 0.25).clamp(0., limit) as usize;
                                origin.x = clip.left() - self.x[side] as f32;
                            }
                        }
                        let x = |n: usize| origin.x + glyph(n);
                        if let Some(span) = target {
                            let region =
                                Rect::from_min_max(pos2(x(span.start), y + 1.), pos2(x(span.end), y + row_height - 1.));
                            clipped.rect_stroke(region, 2., Stroke::new(1.5, pal.accent), egui::StrokeKind::Inside);
                        }
                        for range in ranges {
                            let span = if side == 0 { &range.left } else { &range.right };
                            let left = x(span.start);
                            let right = x(span.end).max(left + 2.0);
                            let region = Rect::from_min_max(pos2(left, y + 2.0), pos2(right, y + row_height - 2.0));
                            let color = inks[side].mark;
                            clipped.rect_filled(region, 2.0, color.gamma_multiply(if pal.dark { 0.35 } else { 0.19 }));
                            clipped.hline(region.x_range(), region.bottom(), Stroke::new(1.5, color));
                        }
                        self.find.matches(i, side, lines[side], |span, active| {
                            let left = x(span.start);
                            let right = x(span.end).max(left + 2.);
                            let region = Rect::from_min_max(pos2(left, y + 1.), pos2(right, y + row_height - 1.));
                            let color = if active { pal.accent } else { Color32::from_rgb(240, 172, 12) };
                            clipped.rect_filled(region, 2., color.gamma_multiply(if active { 0.45 } else { 0.28 }));
                            if active {
                                clipped.rect_stroke(region, 2., Stroke::new(1.5, color), egui::StrokeKind::Inside);
                            }
                        });
                        if !editing && let Some(selection) = self.menu.range(side, i, line.glyphs.len()) {
                            let region =
                                Rect::from_min_max(pos2(x(selection.start), y), pos2(x(selection.end), y + row_height));
                            clipped.rect_filled(region, 0., pal.accent.gamma_multiply(0.5));
                        }
                    }
                    if !editing {
                        clipped.galley(origin, galley, pal.text);
                    }
                }
                if let Some(n) = difference {
                    if ui.is_enabled()
                        && ui.rect_contains_pointer(band)
                        && ui.input(|input| input.pointer.primary_clicked())
                    {
                        action.select = Some(n);
                    }
                    let bridge = Rect::from_min_max(pos2(panes[0].right(), y), pos2(panes[1].left(), y + row_height));
                    painter.rect_filled(bridge, 0.0, ink.line);
                    let first = i == 0 || rows[i - 1].kind != row.kind;
                    let last = rows.get(i + 1).is_none_or(|next| next.kind != row.kind);
                    let border = Stroke::new(1.0, if active { pal.accent } else { ink.mark.gamma_multiply(0.5) });
                    if first {
                        painter.hline(band.x_range(), band.top(), border);
                    }
                    if last {
                        painter.hline(band.x_range(), band.bottom(), border);
                    }
                    if let Some(hunks) = transfers
                        && (first || i == start)
                    {
                        let mut anchor = bridge;
                        if !last && anchor.top() < top.y + viewport.top() {
                            anchor = anchor.translate(vec2(0.0, top.y + viewport.top() - anchor.top()));
                        }
                        buttons.push((anchor, n, &hunks[n]));
                    }
                }
            }
            for (anchor, n, hunk) in buttons {
                if let Some(to) = arrows(ui, pal, anchor, n, hunk) {
                    action.select = Some(n);
                    action.copy_to = Some(to);
                }
            }
            if editing && let Content::Text { docs, .. } = &mut content {
                for (side, doc) in docs.iter_mut().enumerate() {
                    let mut bounds = tracks[side];
                    bounds.min.x -= self.x[side] as f32;
                    let mut editor = ui.new_child(
                        egui::UiBuilder::new().id_salt(("editor", side ^ self.swapped as usize)).max_rect(bounds),
                    );
                    editor.shrink_clip_rect(tracks[side]);
                    let mut layout = |ui: &Ui, buffer: &dyn egui::TextBuffer, _: f32| {
                        aligned_text(ui, buffer.as_str(), font.clone(), pal.text, rows, side, row_height)
                    };
                    let id = editor.make_persistent_id("compare-edit");
                    if !self.editors_initialized {
                        egui::text_edit::TextEditState::default().store(ui.ctx(), id);
                    }
                    if let Some((_, index)) = self.caret.filter(|(target, _)| *target == side) {
                        self.caret = None;
                        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                        state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(index))));
                        state.store(ui.ctx(), id);
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                    if self.menu.side == side
                        && let Some(paste) = self.menu.paste.take()
                    {
                        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                        state.cursor.set_char_range(self.menu.cursors[side]);
                        state.store(ui.ctx(), id);
                        ui.memory_mut(|m| m.request_focus(id));
                        ui.input_mut(|input| input.events.push(egui::Event::Paste(paste)));
                    }
                    let preserve = self.menu.cursors[side].is_some_and(|c| !c.is_empty())
                        && ui.input(|i| i.pointer.secondary_pressed());
                    let pointer = preserve.then(|| ui.input_mut(|i| std::mem::take(&mut i.pointer)));
                    let mut buffer = super::history::Buffer { text: &mut doc.text, patches: &mut action.edits[side] };
                    let mut result = egui::TextEdit::multiline(&mut buffer)
                        .id(id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .margin(0)
                        .desired_rows(1)
                        .desired_width(bounds.width())
                        .layouter(&mut layout)
                        .show(&mut editor);
                    if let Some(pointer) = pointer {
                        ui.input_mut(|i| i.pointer = pointer);
                    }
                    // TextEdit collapses its selection when a popup takes keyboard focus.
                    if !menu_open {
                        self.menu.cursors[side] = result.state.cursor.char_range();
                        if result.response.has_focus() && !ui.input(|i| i.pointer.secondary_pressed()) {
                            self.menu.side = side;
                        }
                    }
                    self.widths[side] = result.galley.size().x.ceil() as usize + 8;
                    if result.response.changed() {
                        result.state.clear_undoer();
                        result.state.clone().store(ui.ctx(), id);
                    }
                    if result.response.has_focus()
                        && (result.response.changed()
                            || ui.input(|input| {
                                input.events.iter().any(|event| matches!(event, egui::Event::Key { pressed: true, .. }))
                            }))
                        && let Some(cursor) = result.cursor_range
                    {
                        let position = result.galley.layout_from_cursor(cursor.primary);
                        self.menu.lines[side] = Some(position.row);
                        let caret = result.galley.pos_from_layout_cursor(&position).left();
                        let limit = (tracks[side].width() - 8.0).max(0.0);
                        self.x[side] = (self.x[side] as f32).clamp((caret - limit).max(0.0), caret.max(0.0)) as usize;
                    }
                }
                self.editors_initialized = true;
            }
        });
        if action.edits.iter().all(Vec::is_empty) {
            self.menu.show(ui, output.inner_rect, rows, &content, editing, &mut action);
        }
        let y = output.inner_rect.bottom();
        for (side, track) in tracks.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(track.left(), y), vec2(track.width(), SCROLL));
            let visible = rect.width().max(0.0) as usize;
            self.x[side] = self.x[side].min(self.widths[side].saturating_sub(visible));
            if self.widths[side] > visible
                && let Some(offset) = crate::ui::scroll_track_with_step(
                    ui,
                    pal,
                    ui.scope_id().with(("compare-x", side)),
                    rect,
                    self.widths[side],
                    visible,
                    false,
                    self.x[side],
                    cell.ceil() as usize,
                )
            {
                self.x[side] = offset;
                ui.ctx().request_repaint();
            }
        }
        ui.add_space(SCROLL);
        action
    }
}

fn arrows(ui: &mut Ui, pal: &Palette, bridge: Rect, n: usize, hunk: &Hunk) -> Option<usize> {
    let counts = [hunk.left.len(), hunk.right.len()];
    let mut clicked = None;
    for (to, side) in ["left", "right"].into_iter().enumerate() {
        let pos = bridge.center() + vec2([-14.0, 14.0][to], 0.0);
        let button = Rect::from_center_size(pos, vec2(26.0, bridge.height() - 2.0));
        let response = ui.interact(button, ui.scope_id().with(("transfer", n, to)), Sense::click());
        let hover = response.hovered() || response.has_focus();
        ui.painter().rect_filled(button, 3.0, if hover { pal.pressed } else { pal.bar });
        ui.painter().text(pos, Align2::CENTER_CENTER, ["«", "»"][to], FontId::proportional(19.0), pal.text);
        if response.clicked() {
            clicked = Some(to);
        }
        response.on_hover_ui(|ui| {
            let lines = |n| if n == 1 { "1 line".to_string() } else { format!("{n} lines") };
            ui.label(match (counts[to], counts[1 - to]) {
                (0, add) => format!("Insert {} on the {side}", lines(add)),
                (remove, 0) => format!("Remove {} on the {side}", lines(remove)),
                (old, new) => format!("Replace {} on the {side} with {}", lines(old), lines(new)),
            });
        });
    }
    clicked
}

fn hatch(painter: &egui::Painter, rect: Rect, pal: &Palette) {
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, pal.face);
    let mut x = rect.left() - rect.height();
    while x < rect.right() {
        painter
            .line_segment([pos2(x, rect.bottom()), pos2(x + rect.height(), rect.top())], Stroke::new(1.0, pal.col_sep));
        x += 8.0;
    }
}

fn aligned_text(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    rows: &[Row],
    side: usize,
    height: f32,
) -> Arc<Galley> {
    let mut galley = ui.painter().layout_no_wrap(text.into(), font, color);
    let layout = Arc::make_mut(&mut galley);
    let mut positions = rows.iter().enumerate().filter_map(|(i, row)| row.index[side].map(|_| i));
    let mut next = 0;
    for line in &mut layout.rows {
        let index = positions.next().unwrap_or(next);
        line.pos.y = index as f32 * height + (height - line.size.y) * 0.5;
        next = index + 1;
    }
    layout.rect.max.y = rows.len().max(next) as f32 * height;
    layout.mesh_bounds.max.y = layout.rect.max.y;
    galley
}
