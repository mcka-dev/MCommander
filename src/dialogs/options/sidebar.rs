use super::*;
use egui::{Align2, Atom, Button, CursorIcon, Modifiers, Response, Stroke, vec2};

impl State {
    pub(super) fn search_field(&mut self, ui: &mut Ui, id: egui::Id, width: f32) {
        let back = self.query.is_empty() && self.previous.is_some();
        let show_button = back || !self.query.is_empty();
        let edit_width = if show_button {
            width - 28. - ui.spacing().item_spacing.x
        } else {
            width
        };
        let edit = egui::TextEdit::singleline(&mut self.query)
            .desired_width(edit_width)
            .margin(egui::Margin {
                left: 28,
                right: 8,
                top: 6,
                bottom: 6,
            })
            .hint_text("Search settings…");
        let response = ui
            .add(crate::text_edit::custom(edit).id(id))
            .on_hover_text("Search settings  (Ctrl+F)");
        let color = ui.visuals().weak_text_color();
        let center = response.rect.left_center() + vec2(12., -1.);
        let stroke = Stroke::new(1.4, color);
        ui.painter().circle_stroke(center, 4., stroke);
        ui.painter()
            .line_segment([center + vec2(3., 3.), center + vec2(6., 6.)], stroke);
        if !show_button
            && self.query.is_empty()
            && !response.has_focus()
            && edit_width > ui.text_style_height(&egui::TextStyle::Body) * 11.
        {
            ui.painter().text(
                response.rect.right_center() - vec2(8., 0.),
                Align2::RIGHT_CENTER,
                "Ctrl+F",
                egui::TextStyle::Small.resolve(ui.style()),
                color,
            );
        }
        if show_button {
            let (symbol, tip) = if back {
                ("←", "Back to search results")
            } else {
                ("×", "Clear search")
            };
            if ui
                .add(Button::new(symbol).min_size(vec2(28., 28.)).frame_when_inactive(false))
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(tip)
                .clicked()
            {
                if back {
                    self.query = self.previous.take().unwrap();
                    self.results.reveal = true;
                } else {
                    self.query.clear();
                }
                response.request_focus();
            }
        }
    }

    pub(super) fn tree(&mut self, ui: &mut Ui, page: &mut OptionsPage) {
        let current = PAGES[page_index(*page)].group;
        if self.reveal_page && !self.expanded.contains(&current) {
            self.expanded.push(current);
        }
        ui.spacing_mut().item_spacing.y = 0.;
        let visuals = ui.visuals_mut();
        visuals.selection.bg_fill = visuals.text_color().gamma_multiply(0.13);
        visuals.widgets.hovered.weak_bg_fill = visuals.text_color().gamma_multiply(0.08);
        for pages in PAGES.chunk_by(|a, b| a.group == b.group) {
            let group = pages[0].group;
            ui.push_id(group, |ui| {
                let open = self.expanded.contains(&group);
                let header = tree_row(ui, group, !open && group == current, Some(open));
                let arrow = header.has_focus()
                    && ui.input_mut(|input| {
                        input.consume_key(Modifiers::NONE, if open { Key::ArrowLeft } else { Key::ArrowRight })
                    });
                if header.clicked() || arrow {
                    if open {
                        self.expanded.retain(|&s| s != group);
                    } else {
                        self.expanded.push(group);
                    }
                }
                if self.expanded.contains(&group) {
                    for p in pages {
                        let response = tree_row(ui, p.name, *page == p.route, None);
                        if self.reveal_page && *page == p.route && !ui.is_sizing_pass() {
                            self.reveal_page = false;
                            response.scroll_to_me(None);
                        }
                        if response.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
                            header.request_focus();
                            header.scroll_to_me(None);
                        }
                        if response.clicked() {
                            *page = p.route;
                            self.mark = None;
                            self.previous = None;
                        }
                    }
                }
            });
        }
    }
}

fn tree_row(ui: &mut Ui, label: &'static str, selected: bool, expanded: Option<bool>) -> Response {
    let indent = Atom {
        size: Some(vec2(if expanded.is_some() { 20. } else { 28. }, 0.)),
        ..Default::default()
    };
    let button = Button::selectable(selected, (indent, label))
        .gap(4.)
        .corner_radius(4)
        .stroke(Stroke::NONE)
        .truncate()
        .min_size(vec2(ui.available_width(), 28.));
    let response = ui.add(button).on_hover_cursor(CursorIcon::PointingHand);
    let center = response.rect.left_center() + vec2(12., 0.);
    if let Some(open) = expanded {
        crate::septree::chevron(ui.painter(), center, open, ui.visuals().text_color());
    } else {
        ui.painter().vline(center.x, response.rect.y_range(), divider(ui));
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            4.,
            ui.visuals().widgets.active.bg_stroke,
            egui::StrokeKind::Inside,
        );
    }
    response
}
