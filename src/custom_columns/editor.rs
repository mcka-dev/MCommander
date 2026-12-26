use super::{Column, FIELDS, MAX_COLUMNS, MAX_SETS, Set, property_picker::Picker};
use crate::{
    dialogs,
    plugins::{
        Plugin,
        content::{Cache, Reference},
    },
    theme::Palette,
    vfs::SortColumn,
};
use egui::{Button, ComboBox, DragValue, Key, Ui};

enum Preview<'a> {
    Property(Reference),
    Column(&'a Column),
}

pub(crate) struct Editor {
    pub(crate) sets: Vec<Set>,
    /// Old index of each draft set. Deleted sets are cleared from open tabs.
    pub(crate) original: Vec<Option<usize>>,
    selected: usize,
    // Row zero is always the file name.
    column: usize,
    reveal: bool,
    rename: bool,
    manual: bool,
    picker: Option<(Picker, bool)>,
}

impl Editor {
    pub(crate) fn new(sets: Vec<Set>, selected: usize) -> Self {
        Self {
            original: (0..sets.len()).map(Some).collect(),
            selected: selected.min(sets.len().saturating_sub(1)),
            sets,
            column: 1,
            reveal: true,
            rename: false,
            manual: false,
            picker: None,
        }
    }

    pub(crate) fn is_picking(&self) -> bool {
        self.picker.is_some()
    }

    pub(crate) fn close_picker(&mut self) {
        self.picker = None;
    }

    pub(crate) fn draw(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        plugins: &[Plugin],
        tab: &crate::panel::Tab,
        cache: &mut Cache,
    ) -> Option<usize> {
        let mut preview = |ui: &mut Ui, source: Preview| {
            let Some(entry) = tab.cursor_entry().filter(|entry| !entry.is_parent) else {
                ui.label("Preview");
                ui.add(
                    egui::Label::new("Select a file in the panel to preview its value.").truncate(),
                );
                return;
            };
            ui.add(egui::Label::new(format!("Preview · {}", entry.name)).truncate());
            let mut status = None;
            let mut read = |field| {
                status = Some(match tab.loc.child_path(entry) {
                    None => "Choose a local file to preview properties.".to_owned(),
                    Some(path) => match cache.value(ui.ctx(), plugins, &path, entry, field) {
                        Some(Ok(value)) => return value,
                        Some(Err(error)) => error,
                        None => "Reading…".to_owned(),
                    },
                });
                None
            };
            let value = match source {
                Preview::Property(reference) => read(reference).unwrap_or_default(),
                Preview::Column(column) => column.value(entry, &mut read),
            };
            let value = status.as_deref().unwrap_or(if value.is_empty() {
                "No value for this file"
            } else {
                &value
            });
            ui.add(egui::Label::new(value).truncate());
        };
        if let Some((picker, add)) = &mut self.picker {
            let add = *add;
            match picker.draw(ui, pal, add, |ui, field| {
                preview(ui, Preview::Property(field))
            }) {
                super::property_picker::Action::Insert(reference, right) => {
                    self.insert_property(reference, right, add);
                    self.close_picker();
                }
                super::property_picker::Action::Back => self.close_picker(),
                super::property_picker::Action::None => {}
            }
            return None;
        }
        dialogs::scroll_above_actions(ui, pal, "custom-column-editor", |ui| {
            self.select_set(ui);
            let Some(set) = self.sets.get(self.selected) else {
                ui.add_space(8.0);
                ui.label("Create a set to add columns for file details and plugin properties.");
                return;
            };
            self.column = self.column.min(set.columns.len());
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
            ui.push_id(self.selected, |ui| {
                let mut open_picker = None;
                if ui.available_width() >= 560.0 {
                    let height = dialogs::list_height(ui, 212.0, 112.0).max(144.0);
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.columns(2, |panes| {
                        self.column_list(&mut panes[0], pal, height, &mut open_picker);
                        self.edit_column(&mut panes[1], &mut open_picker, &mut preview);
                    });
                } else {
                    self.column_list(ui, pal, 92.0, &mut open_picker);
                    ui.add_space(8.0);
                    self.edit_column(ui, &mut open_picker, &mut preview);
                }
                ui.add_space(4.0);
                ui.separator();
                ui.checkbox(
                    &mut self.sets[self.selected].scroll,
                    "Show horizontal scrollbar",
                );
                if let Some(add) = open_picker {
                    self.picker = Some((Picker::new(ui.ctx(), plugins), add));
                    ui.ctx().request_repaint();
                }
            });
        });
        if self.picker.is_some() {
            return None;
        }
        dialogs::buttons(ui, &["OK", "Cancel"], Some(0))
    }

    fn select_set(&mut self, ui: &mut Ui) {
        let previous = self.selected;
        ui.horizontal_wrapped(|ui| {
            if self.rename {
                let name = &mut self.sets[self.selected].name;
                ui.label("Set name");
                let id = ui.make_persistent_id("set-name");
                if ui.ctx().read_response(id).is_none() {
                    dialogs::focus_select(ui, id, 0, name.chars().count());
                }
                ui.add(
                    crate::text_edit::field(name, (ui.available_width() - 72.0).clamp(96.0, 320.0))
                        .id(id),
                );
                if ui.button("Done").clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
                {
                    self.rename = false;
                }
                return;
            }
            if let Some(set) = self.sets.get(self.selected) {
                let label = |index: usize, set: &Set| {
                    let name = if set.name.trim().is_empty() {
                        "Unnamed set"
                    } else {
                        &set.name
                    };
                    format!("{}. {name}", index + 1)
                };
                ui.label("Column set");
                ComboBox::from_id_salt("column-set")
                    .width((ui.available_width() - 288.0).clamp(144.0, 296.0))
                    .truncate()
                    .selected_text(label(self.selected, set))
                    .show_ui(ui, |ui| {
                        for (index, set) in self.sets.iter().enumerate() {
                            ui.selectable_value(&mut self.selected, index, label(index, set));
                        }
                    });
            }
            let room = self.sets.len() < MAX_SETS;
            if ui.add_enabled(room, Button::new("New set")).clicked() {
                self.selected = self.sets.len();
                self.sets.push(Set::default());
                self.original.push(None);
                self.column = 1;
            }
            if self.sets.is_empty() {
                return;
            }
            if ui.add_enabled(room, Button::new("Copy set")).clicked() {
                let mut copy = self.sets[self.selected].clone();
                copy.name.push_str(" copy");
                self.selected = self.sets.len();
                self.sets.push(copy);
                self.original.push(None);
            }
            if ui.button("Rename").clicked() {
                self.rename = true;
            }
            if ui.button("Delete set").clicked() {
                self.sets.remove(self.selected);
                self.original.remove(self.selected);
                self.selected = self.selected.min(self.sets.len().saturating_sub(1));
                self.select_column(1);
            }
        });
        if previous != self.selected {
            self.select_column(1);
        }
    }

    fn select_column(&mut self, index: usize) {
        self.column = index;
        self.manual = false;
        self.reveal = true;
    }

    fn column_list(&mut self, ui: &mut Ui, pal: &Palette, height: f32, picker: &mut Option<bool>) {
        ui.strong("Columns");
        ui.add_enabled_ui(self.sets[self.selected].columns.len() < MAX_COLUMNS, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.menu_button("Add column", |ui| {
                    for (field, title, width) in FIELDS {
                        if ui.button(title).clicked() {
                            let set = &mut self.sets[self.selected];
                            set.columns.push(Column::new(field, title, width));
                            let index = set.columns.len();
                            self.select_column(index);
                            ui.close();
                        }
                    }
                });
                if ui.button("Add from property…").clicked() {
                    *picker = Some(true);
                }
            });
        });
        let set = &mut self.sets[self.selected];
        let count = set.columns.len();
        let reveal = std::mem::take(&mut self.reveal);
        list_frame(ui, pal, |ui| {
            dialogs::scroll_panel_with(ui, pal, "columns", height, |area, ui| {
                area.auto_shrink([false, false])
                    .min_scrolled_height(height)
                    .show(ui, |ui| {
                        for index in 0..=count {
                            let (label, width) = if index == 0 {
                                ("Name", (!set.stretch).then_some(set.name_width))
                            } else {
                                let column = &set.columns[index - 1];
                                let title = if column.title.trim().is_empty() {
                                    "Unnamed column"
                                } else {
                                    &column.title
                                };
                                (title, Some(column.width))
                            };
                            let width = width.map_or_else(
                                || "Auto".to_owned(),
                                |value| format!("{value:.0} px"),
                            );
                            let row = ui.add_sized(
                                [ui.available_width(), ui.spacing().interact_size.y],
                                Button::selectable(index == self.column, "")
                                    .left_text(label)
                                    .right_text(width)
                                    .truncate(),
                            );
                            if row.clicked() {
                                self.column = index;
                                self.manual = false;
                            }
                            if reveal && index == self.column {
                                row.scroll_to_me(None);
                            }
                        }
                    })
            });
        });
        let shortcut = |key| {
            !egui::Popup::is_any_open(ui.ctx())
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, key))
        };
        let up = shortcut(Key::PageUp);
        let down = shortcut(Key::PageDown);
        ui.horizontal_wrapped(|ui| {
            let i = self.column;
            let can_up = i > 1;
            let can_down = i > 0 && i < count;
            let move_up = ui
                .add_enabled(can_up, Button::new("Move up"))
                .on_hover_text("Ctrl+Page Up")
                .clicked();
            let move_down = ui
                .add_enabled(can_down, Button::new("Move down"))
                .on_hover_text("Ctrl+Page Down")
                .clicked();
            let remove = ui.add_enabled(i > 0, Button::new("Remove")).clicked();
            if can_up && (move_up || up) {
                set.columns.swap(i - 1, i - 2);
                self.column -= 1;
            } else if can_down && (move_down || down) {
                set.columns.swap(i - 1, i);
                self.column += 1;
            } else if remove {
                set.columns.remove(i - 1);
                self.column = i.min(count - 1);
                self.manual = false;
            } else {
                return;
            }
            self.reveal = true;
        });
    }

    fn edit_column(
        &mut self,
        ui: &mut Ui,
        picker: &mut Option<bool>,
        preview: &mut impl FnMut(&mut Ui, Preview),
    ) {
        let set = &mut self.sets[self.selected];
        ui.strong("Column settings");
        if self.column == 0 {
            ui.label("Name is always the first column.");
            ui.checkbox(&mut set.stretch, "Fit name to available space");
            ui.horizontal(|ui| {
                ui.label("Width");
                ui.add_enabled(
                    !set.stretch,
                    DragValue::new(&mut set.name_width)
                        .range(60.0..=1600.0)
                        .suffix(" px"),
                );
            });
            return;
        }
        let column = &mut set.columns[self.column - 1];
        ui.push_id(("column-details", self.column), |ui| {
            ui.label("Caption");
            ui.add(crate::text_edit::field(
                &mut column.title,
                ui.available_width(),
            ));
            ui.horizontal_wrapped(|ui| {
                ui.label("Width");
                ui.add(
                    DragValue::new(&mut column.width)
                        .range(20.0..=1600.0)
                        .suffix(" px"),
                );
                ui.checkbox(&mut column.right, "Align right");
            });
            ui.add_space(8.0);
            if column.expression.is_empty() && !self.manual {
                let previous = column.field;
                let caption = FIELDS.iter().find(|f| f.0 == previous).map_or("", |f| f.1);
                ui.label("Source field");
                ComboBox::from_id_salt("source")
                    .width(ui.available_width())
                    .selected_text(caption)
                    .show_ui(ui, |ui| {
                        for &(field, text, _) in &FIELDS {
                            ui.selectable_value(&mut column.field, field, text);
                        }
                    });
                if previous != column.field
                    && column.title == caption
                    && let Some(field) = FIELDS.iter().find(|f| f.0 == column.field)
                {
                    column.title = field.1.into();
                }
            } else {
                ui.label("Field expression");
                ui.add(
                    crate::text_edit::field(&mut column.expression, ui.available_width())
                        .hint_text("[=plugin.field.unit]"),
                );
            }
            ui.horizontal_wrapped(|ui| {
                let append = !column.expression.is_empty();
                if ui
                    .button(if append {
                        "Append property…"
                    } else {
                        "Choose property…"
                    })
                    .clicked()
                {
                    *picker = Some(false);
                }
                if !append {
                    if ui
                        .button(if self.manual {
                            "Use standard field"
                        } else {
                            "Enter expression"
                        })
                        .clicked()
                    {
                        self.manual = !self.manual;
                    }
                } else {
                    self.manual = true;
                }
            });
            ui.add_space(8.0);
            ui.separator();
            preview(ui, Preview::Column(column));
        });
    }

    fn insert_property(&mut self, reference: Reference, right: bool, add: bool) {
        let set = &mut self.sets[self.selected];
        let expression = reference.expression();
        if add {
            let mut column = Column::new(SortColumn::Ext, &reference.field, 128.0);
            column.expression = expression;
            column.right = right;
            set.columns.push(column);
            let index = set.columns.len();
            self.select_column(index);
        } else {
            let column = &mut set.columns[self.column - 1];
            if column.expression.is_empty() {
                if column.title.trim().is_empty()
                    || FIELDS
                        .iter()
                        .any(|f| f.0 == column.field && f.1 == column.title)
                {
                    column.title = reference.field;
                }
                column.right = right;
            }
            column.expression.push_str(&expression);
        }
    }
}

pub(super) fn list_frame(ui: &mut Ui, pal: &Palette, add: impl FnOnce(&mut Ui)) {
    let frame = egui::Frame::new()
        .fill(pal.list_bg)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(4)
        .inner_margin(egui::Margin::same(4));
    let width = ui.available_width() - frame.total_margin().sum().x;
    frame.show(ui, |ui| {
        ui.set_width(width);
        add(ui);
    });
}
