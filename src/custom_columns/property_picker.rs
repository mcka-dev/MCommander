use crate::{
    dialogs,
    plugins::{
        Kind, Plugin,
        content::{Reader, Reference},
    },
    theme::Palette,
};
use egui::{ComboBox, Context, Key, Sense, Ui, vec2};
use std::sync::mpsc::{self, Receiver, TryRecvError};

struct Property {
    name: String,
    units: Vec<String>,
    kind: &'static str,
}

struct Group {
    name: String,
    properties: Vec<Property>,
    error: Option<String>,
}

pub(super) enum Action {
    None,
    Back,
    Insert(Reference, bool),
}

pub(super) struct Picker {
    groups: Vec<Group>,
    loading: Option<Receiver<Vec<Group>>>,
    matches: Vec<(usize, usize)>,
    selected: usize,
    unit: usize,
    source: Option<usize>,
    filter: String,
    focus_filter: bool,
    reveal: bool,
}

impl Picker {
    pub(super) fn new(ctx: &Context, plugins: &[Plugin]) -> Self {
        let mut names = std::collections::HashSet::from(["tc".to_owned()]);
        let plugins: Vec<_> = plugins
            .iter()
            .filter(|plugin| plugin.enabled && plugin.kind == Kind::Content)
            .filter(|plugin| names.insert(plugin.name().to_ascii_lowercase()))
            .cloned()
            .collect();
        let loading = (!plugins.is_empty()).then(|| {
            let (send, receive) = mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let groups = plugins
                    .into_iter()
                    .map(|plugin| {
                        let name = plugin.name().to_owned();
                        match Reader::open(&plugin) {
                            Ok(mut reader) => Group {
                                name,
                                error: None,
                                properties: std::mem::take(&mut reader.fields)
                                    .into_iter()
                                    .map(|field| Property {
                                        name: field.name,
                                        units: field.units,
                                        kind: match field.kind {
                                            1..=3 => "Number",
                                            4 => "Date",
                                            5 => "Time",
                                            6 => "Yes/No",
                                            7 => "Choice",
                                            10 => "Date and time",
                                            _ => "Text",
                                        },
                                    })
                                    .collect(),
                            },
                            Err(error) => Group {
                                name,
                                properties: Vec::new(),
                                error: Some(error.to_string()),
                            },
                        }
                    })
                    .collect();
                let _ = send.send(groups);
                ctx.request_repaint();
            });
            receive
        });
        let builtin = Group {
            name: "tc".into(),
            properties: Reference::BUILTIN_FIELDS
                .iter()
                .map(|&(name, units)| Property {
                    name: name.into(),
                    units: units.iter().map(|unit| (*unit).into()).collect(),
                    kind: match name {
                        "size" => "Number",
                        "writedate" | "creationdate" | "accessdate" => "Date and time",
                        "hidden" | "system" | "readonly" | "archive" => "Yes/No",
                        _ => "Text",
                    },
                })
                .collect(),
            error: None,
        };
        let mut picker = Self {
            groups: vec![builtin],
            loading,
            matches: Vec::new(),
            selected: 0,
            unit: 0,
            source: None,
            filter: String::new(),
            focus_filter: true,
            reveal: true,
        };
        picker.update_matches();
        picker
    }

    fn update_matches(&mut self) {
        let previous = self.matches.get(self.selected).copied();
        let query = self.filter.to_lowercase();
        self.matches.clear();
        for (index, group) in self.groups.iter().enumerate() {
            if self.source.is_some_and(|source| source != index) {
                continue;
            }
            let name = group.name.to_lowercase();
            for (field, property) in group.properties.iter().enumerate() {
                let property = property.name.to_lowercase();
                if query
                    .split_whitespace()
                    .all(|word| name.contains(word) || property.contains(word))
                {
                    self.matches.push((index, field));
                }
            }
        }
        self.selected = previous
            .and_then(|row| self.matches.iter().position(|&item| item == row))
            .unwrap_or(0);
        if self.matches.get(self.selected).copied() != previous {
            self.unit = 0;
        }
        self.reveal = true;
    }

    fn selection(&self) -> Option<(Reference, bool)> {
        let &(group, field) = self.matches.get(self.selected)?;
        let group = &self.groups[group];
        let property = &group.properties[field];
        Some((
            Reference {
                plugin: group.name.clone(),
                field: property.name.clone(),
                unit: property.units.get(self.unit).cloned(),
            },
            property.kind == "Number",
        ))
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        add: bool,
        mut preview: impl FnMut(&mut Ui, Reference),
    ) -> Action {
        if let Some(loading) = &self.loading {
            match loading.try_recv() {
                Ok(groups) => {
                    self.groups.extend(groups);
                    self.loading = None;
                    self.update_matches();
                }
                Err(TryRecvError::Disconnected) => self.loading = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut insert = false;
        dialogs::scroll_above_actions(ui, pal, "property-picker-body", |ui| {
            let filter_id = ui.make_persistent_id("property-filter");
            dialogs::focus_select_modal(
                ui,
                filter_id,
                std::mem::take(&mut self.focus_filter),
                0,
                0,
            );
            let focused = ui.memory(|memory| memory.has_focus(filter_id));
            let key = if focused {
                ui.input_mut(|input| {
                    [Key::ArrowUp, Key::ArrowDown, Key::Enter]
                        .into_iter()
                        .find(|&key| input.consume_key(egui::Modifiers::NONE, key))
                })
            } else {
                None
            };
            let previous = self.source;
            let search_width = if ui.available_width() >= 472.0 {
                ui.available_width() - 208.0
            } else {
                ui.available_width()
            };
            let changed = ui
                .horizontal_wrapped(|ui| {
                    let filter = ui.add(
                        crate::text_edit::field(&mut self.filter, search_width)
                            .hint_text("Search properties or plugins")
                            .id(filter_id),
                    );
                    ComboBox::from_id_salt("property-source")
                        .width(192.0)
                        .truncate()
                        .selected_text(
                            self.source
                                .map_or("All sources", |index| group_label(&self.groups[index])),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.source, None, "All sources");
                            for (index, group) in self.groups.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.source,
                                    Some(index),
                                    group_label(group),
                                );
                            }
                        });
                    filter.changed()
                })
                .inner;
            if changed || self.source != previous {
                self.update_matches();
            }
            if !self.matches.is_empty() {
                match key {
                    Some(Key::ArrowUp) => self.select(self.selected.saturating_sub(1)),
                    Some(Key::ArrowDown) => {
                        self.select((self.selected + 1).min(self.matches.len() - 1))
                    }
                    Some(Key::Enter) => insert = true,
                    _ => {}
                }
            }
            ui.add_space(4.0);
            let row_height = ui.spacing().interact_size.y;
            let stride = row_height + ui.spacing().item_spacing.y;
            let height =
                dialogs::list_height(ui, 12.0 * stride - ui.spacing().item_spacing.y, 132.0);
            let mut next = None;
            super::editor::list_frame(ui, pal, |ui| {
                let width = ui.available_width() - crate::ui::COMPACT_SCROLL_W;
                let (_, header) = ui.allocate_space(egui::vec2(width, row_height));
                property_row(ui, header, ["Property", "Source", "Type"], true);
                ui.separator();
                ui.spacing_mut().scroll.fade.strength = 0.0;
                dialogs::scroll_panel_with(ui, pal, "property-list", height, |list, ui| {
                    let mut list = list.auto_shrink([false, false]).min_scrolled_height(height);
                    if std::mem::take(&mut self.reveal) {
                        let center = (height - row_height).max(0.0) * 0.5;
                        list = list.vertical_scroll_offset(
                            (self.selected as f32 * stride - center).max(0.0),
                        );
                    }
                    if self.matches.is_empty() {
                        return list.show(ui, |ui| {
                            if let Some(error) = self
                                .source
                                .and_then(|index| self.groups[index].error.as_deref())
                            {
                                ui.colored_label(
                                    pal.error,
                                    format!("Could not read the plugin properties. {error}"),
                                );
                            } else if self.loading.is_none() {
                                ui.label("No properties match. Try another source or search term.");
                            }
                        });
                    }
                    list.show_rows(ui, row_height, self.matches.len(), |ui, rows| {
                        for index in rows {
                            let (source, field) = self.matches[index];
                            let group = &self.groups[source];
                            let property = &group.properties[field];
                            let (_, rect) =
                                ui.allocate_space(vec2(ui.available_width(), row_height));
                            // Visible rows can enter the viewport at any index.
                            let id = ui.make_persistent_id(("property-row", source, field));
                            let row = ui.interact(rect, id, Sense::click());
                            let selected = index == self.selected;
                            row.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    ui.is_enabled(),
                                    selected,
                                    &property.name,
                                )
                            });
                            if selected || row.hovered() {
                                let fill = if selected { pal.cursor_fill } else { pal.hover };
                                ui.painter().rect_filled(rect, 4.0, fill);
                            }
                            if row.has_focus() {
                                ui.painter().rect_stroke(
                                    rect,
                                    4.0,
                                    (1.0, pal.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            property_row(
                                ui,
                                row.rect,
                                [&property.name, group_label(group), property.kind],
                                false,
                            );
                            if row.clicked() || row.double_clicked() {
                                next = Some(index);
                            }
                            insert |= row.double_clicked();
                        }
                    })
                });
            });
            if let Some(next) = next {
                self.select(next);
                self.reveal = false;
            }
            ui.add_space(4.0);
            let units = self
                .matches
                .get(self.selected)
                .map_or(&[][..], |&(group, field)| {
                    self.groups[group].properties[field].units.as_slice()
                });
            ui.horizontal_wrapped(|ui| {
                ui.label("Unit / format");
                ui.add_enabled_ui(!units.is_empty(), |ui| {
                    ComboBox::from_id_salt("property-unit")
                        .width(136.0)
                        .truncate()
                        .selected_text(units.get(self.unit).map_or("Default", String::as_str))
                        .show_ui(ui, |ui| {
                            for (index, unit) in units.iter().enumerate() {
                                ui.selectable_value(&mut self.unit, index, unit);
                            }
                        });
                });
                if self.loading.is_some() {
                    ui.spinner();
                    ui.label("Reading plugins…");
                }
            });
            if let Some((reference, _)) = self.selection() {
                preview(ui, reference);
            } else {
                ui.label("Preview");
                ui.label("No property selected");
            }
        });
        let chosen = self.selection();
        let confirm = if add { "Add column" } else { "Insert" };
        if let Some((reference, numeric)) = chosen {
            match (dialogs::buttons(ui, &[confirm, "Back"], Some(0)), insert) {
                (Some(1), _) => return Action::Back,
                (Some(0), _) | (_, true) => return Action::Insert(reference, numeric),
                _ => {}
            }
        } else if dialogs::buttons(ui, &["Back"], None).is_some() {
            return Action::Back;
        }
        Action::None
    }
    fn select(&mut self, index: usize) {
        if self.selected != index {
            self.selected = index;
            self.unit = 0;
            self.reveal = true;
        }
    }
}

fn group_label(group: &Group) -> &str {
    if group.name == "tc" {
        "Built-in (tc)"
    } else {
        &group.name
    }
}

fn property_row(ui: &mut Ui, rect: egui::Rect, cells: [&str; 3], header: bool) {
    let width = rect.width();
    let kind = (width * 0.28).clamp(72.0, 132.0);
    let source = (width * 0.28).clamp(68.0, 176.0);
    let start = [0.0, width - kind - source, width - kind, width];
    for (index, text) in cells.into_iter().enumerate() {
        let mut cell = rect;
        cell.min.x += start[index] + 8.0;
        cell.max.x = rect.left() + start[index + 1] - 4.0;
        let mut label = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(cell)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let text = egui::RichText::new(text);
        label.add(
            egui::Label::new(if header { text.strong() } else { text })
                .selectable(false)
                .truncate(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

    #[test]
    fn property_rows_keep_their_identity_and_spacing_during_wheel_and_thumb_scroll() {
        let ctx = Context::default();
        let pal = Palette::light();
        let mut picker = Picker::new(&ctx, &[]);
        picker.groups[0].properties = (0..80)
            .map(|index| Property {
                name: format!("Property {index:02}"),
                units: Vec::new(),
                kind: "Text",
            })
            .collect();
        picker.update_matches();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(580.0, 620.0));
        let mut frame = |events| {
            let mut input = RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(1.5);
            let mut output = ctx.run_ui(input, |ui| {
                picker.draw(ui, &pal, true, |ui, _| {
                    ui.label("Preview");
                });
            });
            output.textures_delta.clear();
            output
        };
        let text_position = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    Shape::Text(text)
                        if text.galley.text() == label && clipped.clip_rect.contains(text.pos) =>
                    {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {label}"))
        };
        let pointer = |pos, pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        frame(vec![]);
        let output = frame(vec![]);
        let heading = text_position(&output, "Property");
        let row = text_position(&output, "Property 08");
        frame(pointer(row, true));
        frame(pointer(row, false));
        let row_id = ctx
            .interaction_snapshot(|snapshot| snapshot.clicked)
            .expect("clicked row");
        let clicked = ctx.read_response(row_id).unwrap().rect;
        assert!(
            clicked.contains(row) && clicked.height() <= 32.0,
            "{row_id:?}: {clicked:?} for {row:?}"
        );
        frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -72.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        for _ in 0..16 {
            frame(vec![]);
        }
        let output = frame(vec![]);
        let moved_row = text_position(&output, "Property 08");
        assert!(moved_row.y < row.y, "wheel must move the list");
        assert_eq!(text_position(&output, "Property"), heading);
        let observed = ctx.read_response(row_id).map(|r| r.rect);
        assert!(
            observed.is_some_and(|rect| rect.contains(moved_row)),
            "row identity must follow the property: {row_id:?} originally {clicked:?}, now {observed:?}, text at {moved_row:?}"
        );
        assert!(
            !output
                .shapes
                .iter()
                .any(|clipped| matches!(clipped.shape, Shape::Mesh(_))),
            "scrolling should not overlay the list edges with a gradient"
        );

        let thumb = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Rect(shape) if shape.fill == pal.scrollbar_thumb => {
                    Some(shape.rect.center())
                }
                _ => None,
            })
            .expect("vertical scroll thumb");
        frame(pointer(thumb, true));
        let end = thumb + vec2(0.0, 110.0);
        frame(vec![Event::PointerMoved(end)]);
        frame(pointer(end, false));
        let output = frame(vec![]);
        assert_eq!(text_position(&output, "Property"), heading);
        let visible: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|clipped| {
                let Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                let index = text
                    .galley
                    .text()
                    .strip_prefix("Property ")?
                    .parse::<usize>()
                    .ok()?;
                clipped
                    .clip_rect
                    .contains(text.pos)
                    .then_some((index, text.pos.y))
            })
            .collect();
        assert!(visible.len() >= 10 && visible[0].0 > 8, "{visible:?}");
        let stride = visible[1].1 - visible[0].1;
        assert!(
            visible.windows(2).all(|pair| {
                pair[1].0 == pair[0].0 + 1 && (pair[1].1 - pair[0].1 - stride).abs() <= 1.0
            }),
            "{visible:?}"
        );
        assert_eq!(picker.selection().unwrap().0.field, "Property 08");
    }
}
