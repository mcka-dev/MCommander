use super::{Colors, Condition, FILE_TESTS, ModeId, Profile, Rule, SCOPES, Settings};
use crate::config::ViewMode;
use crate::vfs::{SortColumn, SortSpec};
use egui::{ComboBox, ScrollArea, Ui};

pub(crate) struct Editor {
    pub settings: Settings,
    rules_page: bool,
    selected_profile: usize,
    selected_rule: usize,
    next_profile_id: ModeId,
}

impl Editor {
    pub fn new(settings: Settings, rules_page: bool) -> Self {
        let next_profile_id = settings
            .profiles
            .iter()
            .map(|mode| mode.id)
            .max()
            .unwrap_or(0)
            .wrapping_add(1)
            .max(1);
        Self {
            settings,
            rules_page,
            selected_profile: 0,
            selected_rule: 0,
            next_profile_id,
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, columns: &[crate::custom_columns::Set]) -> Option<usize> {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.rules_page, false, "View modes");
            ui.selectable_value(&mut self.rules_page, true, "Automatic switching");
        });
        ui.separator();
        let height = (ui.ctx().content_rect().height() - 150.0).clamp(120.0, 495.0);
        ScrollArea::vertical().max_height(height).show(ui, |ui| {
            if self.rules_page {
                self.rules(ui);
            } else {
                self.profiles(ui, columns);
            }
        });
        let duplicate = self
            .settings
            .profiles
            .iter()
            .enumerate()
            .any(|(index, mode)| {
                mode.name.trim().is_empty()
                    || self.settings.profiles[..index]
                        .iter()
                        .any(|other| other.name.trim().eq_ignore_ascii_case(mode.name.trim()))
            });
        if duplicate {
            ui.label("Use a different, non-empty name for each mode.");
        }
        ui.separator();
        let mut action = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!duplicate, egui::Button::new("OK"))
                .clicked()
            {
                action = Some(0);
            }
            if ui.button("Cancel").clicked() {
                action = Some(1);
            }
        });
        action
    }

    fn profiles(&mut self, ui: &mut Ui, columns: &[crate::custom_columns::Set]) {
        let profiles = &mut self.settings.profiles;
        for (index, profile) in profiles.iter().enumerate() {
            if ui
                .selectable_label(index == self.selected_profile, profile.name.trim())
                .clicked()
            {
                self.selected_profile = index;
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Add mode").clicked() {
                let id = (self.next_profile_id..=u32::MAX)
                    .chain(1..self.next_profile_id)
                    .find(|id| profiles.iter().all(|mode| mode.id != *id))
                    .unwrap();
                self.next_profile_id = id.wrapping_add(1).max(1);
                profiles.push(Profile::new(id, format!("View mode {id}")));
                self.selected_profile = profiles.len() - 1;
            }
            if ui
                .add_enabled(!profiles.is_empty(), egui::Button::new("Delete mode"))
                .clicked()
            {
                let id = profiles.remove(self.selected_profile).id;
                self.settings.rules.retain(|rule| rule.profile != id);
                if self.settings.fallback == Some(id) {
                    self.settings.fallback = None;
                }
                self.selected_profile = self.selected_profile.min(profiles.len().saturating_sub(1));
                self.selected_rule = self
                    .selected_rule
                    .min(self.settings.rules.len().saturating_sub(1));
            }
            move_selected(profiles, &mut self.selected_profile, ui);
        });
        let Some(profile) = profiles.get_mut(self.selected_profile) else {
            return;
        };
        ui.separator();
        egui::Grid::new("view-profile-fields")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(crate::text_edit::field(&mut profile.name, 360.0));
                ui.end_row();
                ui.label("Columns view");
                ComboBox::from_id_salt("view-profile-columns")
                    .selected_text(view_name(profile.view, columns))
                    .show_ui(ui, |ui| {
                        for view in [
                            ViewMode::Full,
                            ViewMode::Brief,
                            ViewMode::Thumbs,
                            ViewMode::Tree,
                        ]
                        .into_iter()
                        .chain((0..columns.len()).map(ViewMode::Custom))
                        {
                            ui.selectable_value(&mut profile.view, view, view_name(view, columns));
                        }
                    });
                ui.end_row();
                ui.label("Sort order");
                ui.horizontal(|ui| sort_fields(ui, "primary", &mut profile.sort, &[]));
                ui.end_row();
                profile
                    .secondary
                    .retain(|key| key.column != profile.sort.column);
                let mut used = vec![profile.sort.column];
                for (index, key) in profile.secondary.iter_mut().enumerate() {
                    ui.label(format!("Then by {}", index + 1));
                    ui.horizontal(|ui| sort_fields(ui, index, key, &used));
                    used.push(key.column);
                    ui.end_row();
                }
                ui.label("Additional sort keys");
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            profile.secondary.len() < 5,
                            egui::Button::new("Add sort key"),
                        )
                        .clicked()
                        && let Some(column) = (0..=6).map(SortColumn::from_index).find(|&col| {
                            col != SortColumn::Unsorted
                                && col != profile.sort.column
                                && profile.secondary.iter().all(|key| key.column != col)
                        })
                    {
                        profile.secondary.push(SortSpec {
                            column,
                            reverse: false,
                        });
                    }
                    if ui
                        .add_enabled(
                            !profile.secondary.is_empty(),
                            egui::Button::new("Remove last"),
                        )
                        .clicked()
                    {
                        profile.secondary.pop();
                    }
                });
                ui.end_row();
                ui.label("Tab icon");
                ui.horizontal(|ui| {
                    let icons = [
                        "Automatic",
                        "Folder",
                        "Document",
                        "Archive",
                        "Images",
                        "Network",
                    ];
                    ComboBox::from_id_salt("view-profile-icon")
                        .selected_text(icons[profile.icon])
                        .show_ui(ui, |ui| {
                            for (index, text) in icons.into_iter().enumerate() {
                                ui.selectable_value(&mut profile.icon, index, text);
                            }
                        });
                    ui.checkbox(&mut profile.prefer_icon, "Prefer mode icon");
                });
                ui.end_row();
                ui.label("Auto-run commands");
                ui.add(
                    crate::text_edit::field(&mut profile.commands, 360.0)
                        .hint_text("cm_Enter,em_Action | cm_Leave"),
                );
                ui.end_row();
            });
        ui.small("Separate commands with commas and exit commands with |. Use * for every folder change and - to skip switches between tabs.");
        color_section(ui, "Light theme", &mut profile.light);
        color_section(ui, "Dark theme", &mut profile.dark);
    }

    fn rules(&mut self, ui: &mut Ui) {
        let settings = &mut self.settings;
        ui.checkbox(
            &mut settings.enabled,
            "Switch view modes when changing folders",
        );
        ui.horizontal(|ui| {
            ui.label("When no rule matches");
            mode_combo(ui, "fallback", &settings.profiles, &mut settings.fallback);
        });
        ui.separator();
        for (index, rule) in settings.rules.iter().enumerate() {
            let name = settings
                .get(Some(rule.profile))
                .map(|mode| mode.name.as_str())
                .unwrap_or("Missing mode");
            if ui
                .selectable_label(index == self.selected_rule, name)
                .clicked()
            {
                self.selected_rule = index;
            }
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!settings.profiles.is_empty(), egui::Button::new("Add rule"))
                .clicked()
            {
                settings.rules.push(Rule {
                    profile: settings.profiles[0].id,
                    groups: vec![vec![Condition::default()]],
                });
                self.selected_rule = settings.rules.len() - 1;
            }
            if ui
                .add_enabled(!settings.rules.is_empty(), egui::Button::new("Delete rule"))
                .clicked()
            {
                settings.rules.remove(self.selected_rule);
                self.selected_rule = self
                    .selected_rule
                    .min(settings.rules.len().saturating_sub(1));
            }
            move_selected(&mut settings.rules, &mut self.selected_rule, ui);
        });
        let Some(rule) = settings.rules.get_mut(self.selected_rule) else {
            return;
        };
        ui.separator();
        ui.horizontal(|ui| {
            let mut selected = Some(rule.profile);
            ui.label("Apply mode");
            mode_combo(ui, "rule-mode", &settings.profiles, &mut selected);
            if let Some(id) = selected {
                rule.profile = id;
            }
        });
        let mut remove_group = None;
        for (group_index, group) in rule.groups.iter_mut().enumerate() {
            let label = if group_index == 0 {
                "Match all of these conditions"
            } else {
                "Or match all of these conditions"
            };
            ui.group(|ui| {
                ui.label(label);
                let mut remove_condition = None;
                let can_remove = group.len() > 1;
                for (index, condition) in group.iter_mut().enumerate() {
                    ui.push_id((group_index, index), |ui| {
                        ui.horizontal(|ui| {
                            ComboBox::from_id_salt("scope")
                                .selected_text(SCOPES[condition.scope])
                                .show_ui(ui, |ui| {
                                    for (index, name) in SCOPES.into_iter().enumerate() {
                                        ui.selectable_value(&mut condition.scope, index, name);
                                    }
                                });
                            ComboBox::from_id_salt("file-test")
                                .selected_text(FILE_TESTS[condition.test])
                                .show_ui(ui, |ui| {
                                    for (index, name) in FILE_TESTS.into_iter().enumerate() {
                                        ui.selectable_value(&mut condition.test, index, name);
                                    }
                                });
                            if ui
                                .add_enabled(can_remove, egui::Button::new("Remove"))
                                .clicked()
                            {
                                remove_condition = Some(index);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Path mask");
                            ui.add(
                                crate::text_edit::field(&mut condition.path, 285.0)
                                    .hint_text("Any path"),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("File masks");
                            ui.add(
                                crate::text_edit::field(&mut condition.files, 285.0)
                                    .hint_text("Any file type"),
                            );
                        });
                        ui.separator();
                    });
                }
                if let Some(index) = remove_condition {
                    group.remove(index);
                }
                ui.horizontal(|ui| {
                    if ui.button("Add AND condition").clicked() && group.len() < 100 {
                        group.push(Condition::default());
                    }
                    if group_index > 0 && ui.button("Remove OR group").clicked() {
                        remove_group = Some(group_index);
                    }
                });
            });
        }
        if let Some(index) = remove_group {
            rule.groups.remove(index);
        }
        if ui.button("Add OR group").clicked() {
            rule.groups.push(vec![Condition::default()]);
        }
    }
}

fn move_selected<T>(items: &mut [T], selected: &mut usize, ui: &mut Ui) {
    if ui
        .add_enabled(*selected > 0, egui::Button::new("Move up"))
        .clicked()
    {
        items.swap(*selected, *selected - 1);
        *selected -= 1;
    }
    if ui
        .add_enabled(*selected + 1 < items.len(), egui::Button::new("Move down"))
        .clicked()
    {
        items.swap(*selected, *selected + 1);
        *selected += 1;
    }
}

fn mode_combo(ui: &mut Ui, id: &str, profiles: &[Profile], selection: &mut Option<ModeId>) {
    let name = profiles
        .iter()
        .find(|mode| Some(mode.id) == *selection)
        .map_or("Previous view", |mode| &mode.name);
    ComboBox::from_id_salt(id)
        .selected_text(name)
        .show_ui(ui, |ui| {
            if id == "fallback" {
                ui.selectable_value(selection, None, "Previous view");
            }
            for profile in profiles {
                ui.selectable_value(selection, Some(profile.id), &profile.name);
            }
        });
}

fn color_section(ui: &mut Ui, label: &str, colors: &mut Colors) {
    ui.collapsing(label, |ui| {
        for (label, field) in [
            ("Background", &mut colors.background),
            ("Alternate rows", &mut colors.alternate),
            ("Tab", &mut colors.tab),
        ] {
            ui.horizontal(|ui| {
                let mut active = field.is_some();
                if ui.checkbox(&mut active, label).changed() {
                    *field = active.then_some(0x909090);
                }
                if let Some(value) = field {
                    let [_, r, g, b] = value.to_be_bytes();
                    let mut rgb = [r, g, b];
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        *value = u32::from_be_bytes([0, rgb[0], rgb[1], rgb[2]]);
                    }
                }
            });
        }
    });
}

fn view_name(view: ViewMode, columns: &[crate::custom_columns::Set]) -> &str {
    match view {
        ViewMode::Full => "Full",
        ViewMode::Comments => "Comments",
        ViewMode::Brief => "Brief",
        ViewMode::Thumbs => "Thumbnails",
        ViewMode::Tree => "Tree",
        ViewMode::Custom(index) => columns.get(index).map_or("Full", |set| &set.name),
    }
}

fn sort_fields(
    ui: &mut Ui,
    key: impl std::hash::Hash + std::fmt::Debug,
    sort: &mut SortSpec,
    unavailable: &[SortColumn],
) {
    let names = [
        "Name",
        "Extension",
        "Size",
        "Modified",
        "Attributes",
        "Unsorted",
        "Created",
    ];
    ComboBox::from_id_salt(key)
        .selected_text(names[sort.column.index() as usize])
        .show_ui(ui, |ui| {
            for (index, name) in names.into_iter().enumerate() {
                let column = SortColumn::from_index(index as i64);
                if !unavailable.contains(&column)
                    && (unavailable.is_empty() || column != SortColumn::Unsorted)
                {
                    ui.selectable_value(&mut sort.column, column, name);
                }
            }
        });
    ui.checkbox(&mut sort.reverse, "Reverse");
}
