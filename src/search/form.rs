use super::{
    Page, PatternFocus, Preset, SearchAction, SearchWindow,
    criteria::{Advanced, UNITS},
};
use crate::text_edit::field;
use egui::{ComboBox, Ui};

impl SearchWindow {
    pub(super) fn tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.page, Page::General, "General");
            let advanced = if self.criteria.advanced.active() { "Advanced *" } else { "Advanced" };
            ui.selectable_value(&mut self.page, Page::Advanced, advanced);
            let plugins = if self.criteria.active_content_rules().next().is_none() { "Plugins" } else { "Plugins *" };
            ui.selectable_value(&mut self.page, Page::Plugins, plugins);
            ui.selectable_value(&mut self.page, Page::Presets, "Load/Save");
        });
        ui.separator();
    }

    pub(super) fn form(&mut self, ui: &mut Ui) -> bool {
        match self.page {
            Page::General => return self.general(ui),
            Page::Advanced => advanced(ui, &mut self.criteria.advanced),
            Page::Plugins => {
                use crate::plugins::content::{Comparison, Reference};
                self.load_content_fields(ui.ctx());
                let fields = self.content_fields.as_deref().unwrap_or(&[]);
                let loading = self.loading_content_fields.is_some();
                let criteria = &mut self.criteria;
                ui.checkbox(&mut criteria.content_enabled, "Search in plugins");
                ui.add_enabled_ui(criteria.content_enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut criteria.content_any, false, "AND (all match)");
                        ui.selectable_value(&mut criteria.content_any, true, "OR (any match)");
                    });
                    let mut remove = None;
                    let mut reorder = None;
                    let count = criteria.content_rules.len();
                    egui::ScrollArea::vertical().max_height(190.0).show(ui, |ui| {
                        for (index, rule) in criteria.content_rules.iter_mut().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                ui.add(field(&mut rule.field, 176.0).hint_text("[=plugin.field.unit]"));
                                ui.menu_button("Fields", |ui| {
                                    ui.menu_button("tc", |ui| {
                                        for &(name, units) in Reference::BUILTIN_FIELDS {
                                            content_field_choice(ui, rule, "tc", name, units);
                                        }
                                    });
                                    for (plugin, fields) in fields {
                                        ui.menu_button(plugin, |ui| {
                                            for field in fields {
                                                content_field_choice(ui, rule, plugin, &field.name, &field.units);
                                            }
                                        });
                                    }
                                    if loading { ui.spinner(); }
                                });
                                let operators = Reference::parse(&rule.field).and_then(|r| {
                                    fields.iter().find(|(name,_)| name.eq_ignore_ascii_case(&r.plugin))?.1.iter()
                                        .find(|f| f.name.eq_ignore_ascii_case(&r.field)).map(|f| f.operators.as_slice())
                                }).unwrap_or_default();
                                if !operators.is_empty() && !matches!(rule.op,Comparison::Custom(_)) { rule.op = Comparison::Custom(0); }
                                let caption = match rule.op {
                                    Comparison::Custom(n) => operators.get(n as usize).map_or("Plugin operator",String::as_str),
                                    op => op.label(),
                                };
                                ComboBox::from_id_salt(("wdx-compare", index)).selected_text(caption).show_ui(ui, |ui| {
                                    if operators.is_empty() {
                                        for op in Comparison::ALL { ui.selectable_value(&mut rule.op, op, op.label()); }
                                    } else {
                                        for (i,label) in operators.iter().enumerate() { ui.selectable_value(&mut rule.op, Comparison::Custom(i as u16), label); }
                                    }
                                });
                                ui.add(field(&mut rule.value, 152.0).hint_text("Value"));
                                if ui.add_enabled(index > 0, egui::Button::new("↑")).on_hover_text("Move rule up").clicked() { reorder = Some((index - 1, index)); }
                                if ui.add_enabled(index + 1 < count, egui::Button::new("↓")).on_hover_text("Move rule down").clicked() { reorder = Some((index, index + 1)); }
                                if ui.button("Remove").clicked() { remove = Some(index); }
                            });
                        }
                    });
                    if let Some((a, b)) = reorder { criteria.content_rules.swap(a, b); }
                    if let Some(index) = remove { criteria.content_rules.remove(index); }
                    if ui.add_enabled(criteria.content_rules.len() < 64, egui::Button::new("Add rule")).clicked() {
                        criteria.content_rules.push(Default::default());
                    }
                });
            }
            Page::Presets => self.presets(ui),
        }
        false
    }

    fn load_content_fields(&mut self, ctx: &egui::Context) {
        use crate::plugins::{Kind, content::Reader};
        use std::sync::mpsc::TryRecvError;
        if let Some(rx) = &self.loading_content_fields {
            match rx.try_recv() {
                Ok(fields) => self.content_fields = Some(fields),
                Err(TryRecvError::Disconnected) => self.content_fields = Some(Vec::new()),
                Err(TryRecvError::Empty) => return,
            }
            self.loading_content_fields = None;
        }
        if self.content_fields.is_some() { return; }
        let plugins: Vec<_> = self.plugins.iter().filter(|plugin| plugin.enabled && plugin.kind == Kind::Content).cloned().collect();
        if plugins.is_empty() {
            self.content_fields = Some(Vec::new());
            return;
        }
        let (send, receive) = std::sync::mpsc::channel();
        let context = ctx.clone();
        let viewport = self.id;
        std::thread::spawn(move || {
            let fields = plugins.into_iter().filter_map(|plugin| {
                Reader::open(&plugin).ok().map(|reader| (plugin.name().to_owned(), reader.fields.clone()))
            }).collect();
            let _ = send.send(fields);
            context.request_repaint_of(viewport);
        });
        self.loading_content_fields = Some(receive);
    }

    fn general(&mut self, ui: &mut Ui) -> bool {
        let ctx = ui.ctx().clone();
        let c = &mut self.criteria;
        let mut enter = false;
        let mut changed = false;
        let mut toggle = false;
        let label_width = ui
            .fonts_mut(|f| f.layout_no_wrap("Search for:".into(), egui::TextStyle::Body.resolve(ui.style()), ui.visuals().text_color()))
            .size()
            .x
            + 24.0;
        let label = |ui: &mut Ui, title| {
            ui.allocate_ui_with_layout(egui::vec2(label_width, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(label_width);
                ui.label(title);
            });
        };
        ui.horizontal(|ui| {
            label(ui, "Search for:");
            let history_width = if self.history.is_empty() { 0.0 } else { 38.0 };
            let hint = if c.everything().is_some() {
                "Everything syntax: ext:rs, case:Foo"
            } else if c.name_regex {
                r"File name expression, e.g. ^report-\d+\.txt$"
            } else {
                "*.txt *.md | *.bak   (no wildcards = part of name)"
            };
            let id = ui.make_persistent_id("find-pattern");
            match self.focus_pattern.take() {
                Some(PatternFocus::SelectAll) => crate::dialogs::focus_select(ui, id, 0, c.pattern.chars().count()),
                Some(PatternFocus::Focus) => ui.memory_mut(|memory| memory.request_focus(id)),
                None => {}
            }
            let resp = ui.add(field(&mut c.pattern, (ui.available_width() - history_width).max(64.0)).id(id).hint_text(hint));
            changed |= resp.changed();
            enter = resp.lost_focus() && crate::dialogs::default_enter(ui);
            if !self.history.is_empty() {
                ComboBox::from_id_salt("recent-masks")
                    .width(24.0)
                    .selected_text("")
                    .show_ui(ui, |ui| {
                        ui.set_min_width(180.0);
                        for mask in &self.history {
                            if ui.selectable_label(mask == &c.pattern, mask).clicked() {
                                c.pattern.clone_from(mask);
                                changed = true;
                            }
                        }
                    })
                    .response
                    .on_hover_text("Recent searches");
            }
        });
        ui.horizontal(|ui| {
            label(ui, "Search in:");
            let hint = if c.use_everything { "(empty = everywhere)" } else { "Separate folders with ;" };
            if self.location.fs_path().is_some() || matches!(self.location, super::Location::Remote { .. } | super::Location::Archive { .. }) {
                ui.add_enabled(!self.only_selected, field(&mut self.start, f32::INFINITY).hint_text(hint))
                    .on_hover_text("Separate multiple folders with a semicolon.");
            } else {
                ui.add(egui::Label::new(&self.start).truncate()).on_hover_text(&self.start);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled(!c.use_everything, egui::Checkbox::new(&mut c.name_regex, "RegEx (name)"));
            toggle = ui
                .add_enabled(self.location.fs_path().is_some(), egui::Checkbox::new(&mut c.use_everything, "'Everything'"))
                .on_hover_text("Instant name search using Everything's es.exe and search syntax.")
                .changed();
            let selected = format!("Only selected files and folders ({})", self.selected_paths.len());
            ui.add_enabled(!c.use_everything && !self.selected_paths.is_empty(), egui::Checkbox::new(&mut self.only_selected, selected));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Subdirectories:");
            let before = c.depth;
            let label = match c.depth {
                None => "All levels".to_owned(),
                Some(0) => "Current folder only".to_owned(),
                Some(1) => "1 level".to_owned(),
                Some(n) => format!("{n} levels"),
            };
            ComboBox::from_id_salt("find-depth").width(152.0).selected_text(label).show_ui(ui, |ui| {
                ui.selectable_value(&mut c.depth, None, "All levels");
                ui.selectable_value(&mut c.depth, Some(0), "Current folder only");
                if !c.everything().is_some_and(|(_, global)| global) {
                    for n in 1..=10 {
                        let label = if n == 1 { "1 level".into() } else { format!("{n} levels") };
                        ui.selectable_value(&mut c.depth, Some(n), label);
                    }
                }
            });
            changed |= before != c.depth;
            let files_only = c.files_only();
            let mut dirs = c.include_dirs && !files_only;
            if ui
                .add_enabled(!files_only, egui::Checkbox::new(&mut dirs, "Find directories too"))
                .on_disabled_hover_text("Text and size filters apply to files only.")
                .changed()
            {
                c.include_dirs = dirs;
                changed = true;
            }
            ui.add_enabled(!c.use_everything, egui::Checkbox::new(&mut c.include_hidden, "Include hidden/system"));
            ui.add_enabled(!c.use_everything, egui::Checkbox::new(&mut c.search_archives, "Search archives"));
        });
        ui.separator();
        ui.horizontal(|ui| {
            changed |= ui.add_sized([label_width, 20.0], egui::Checkbox::new(&mut c.use_text, "Find text:")).changed();
            ui.add_enabled(c.use_text, field(&mut c.text, f32::INFINITY));
        });
        ui.add_enabled_ui(c.use_text, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut c.case_sensitive, "Case sensitive");
                ui.add_enabled(!c.hex_text, egui::Checkbox::new(&mut c.regex, "RegEx (text)"));
                ui.checkbox(&mut c.hex_text, "Hex");
                if c.hex_text { c.regex = false; }
                if c.regex || c.hex_text {
                    c.whole_words = false;
                }
                ui.add_enabled(!c.regex && !c.hex_text, egui::Checkbox::new(&mut c.whole_words, "Whole words only"));
                ui.checkbox(&mut c.exclude_text, "Not containing text");
            });
            ui.add_enabled_ui(!c.hex_text && !c.regex && !c.whole_words, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.selectable_label(c.encodings == 0, "Automatic encoding").clicked() { c.encodings = 0; }
                    for (label, flag) in super::criteria::ENCODINGS {
                        let mut enabled = c.encodings & flag != 0;
                        if ui.checkbox(&mut enabled, label).changed() {
                            if enabled { c.encodings |= flag } else { c.encodings &= !flag }
                        }
                    }
                });
            });
            ui.add_enabled(!c.use_everything && !c.hex_text, egui::Checkbox::new(&mut c.office_xml, "Office XML and EPUB text"));
        });
        if toggle {
            self.switch_scope(false);
            self.focus_pattern.get_or_insert(PatternFocus::Focus);
        }
        if enter && self.running.is_none() {
            self.start_search(&ctx);
        } else if self.criteria.use_everything && (toggle || changed) {
            self.launch_search(&ctx);
        } else if enter && self.criteria.use_everything {
            crate::config::Config::push_history(&mut self.history, &self.criteria.pattern);
        }
        enter
    }

    fn switch_scope(&mut self, keep_folder: bool) {
        self.cancel();
        self.only_selected = false;
        if self.criteria.use_everything {
            self.saved_start.clone_from(&self.start);
            if !keep_folder {
                self.start.clear();
            }
            self.saved_depth = self.criteria.depth.take();
        } else {
            if !keep_folder || self.start.is_empty() {
                self.start = std::mem::take(&mut self.saved_start);
            }
            self.criteria.depth = self.saved_depth.take();
        }
    }

    pub(super) fn preset_index(&self) -> Option<usize> {
        self.presets.iter().position(|p| p.name == self.preset_name.trim())
    }

    pub(super) fn load_preset(&mut self, i: usize) {
        let everything = self.presets[i].criteria.use_everything && self.location.fs_path().is_some();
        if everything != self.criteria.use_everything {
            self.criteria.use_everything = everything;
            self.switch_scope(true);
        }
        let current_pattern = self.criteria.pattern.clone();
        self.criteria.clone_from(&self.presets[i].criteria);
        if self.criteria.pattern.trim() == ">" {
            self.criteria.pattern = current_pattern;
        }
        self.criteria.use_everything = everything;
        if let Some(start) = &self.presets[i].start {
            self.start.clone_from(start);
        }
        self.page = Page::General;
        self.focus_pattern.get_or_insert(PatternFocus::Focus);
    }

    fn presets(&mut self, ui: &mut Ui) {
          ui.weak("Filters, text and the search folder are stored in the preset. Enter > to keep the current folder on load.");
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.add(field(&mut self.preset_name, f32::INFINITY).hint_text("Name this search"));
        });
        let name = self.preset_name.trim().to_owned();
        let index = self.preset_index();
        let mut changed = false;
        let mut load = None;
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(index.is_some(), egui::Button::new("Load")).clicked() {
                load = index;
            }
            let save = if index.is_some() { "Replace" } else { "Save" };
            if ui.add_enabled(!name.is_empty() && !name.contains(['\r', '\n']), egui::Button::new(save)).clicked() {
                if let Err(message) = self.criteria.query().and_then(|q| q.text_matcher()) {
                    self.status = message;
                    return;
                }
                let mut criteria = self.criteria.clone();
                if !criteria.use_text {
                    criteria.text.clear();
                }
                let start = self.start.trim();
                let preset = Preset {
                    name: name.clone(),
                    criteria,
                    start: (!self.virtual_folder() && !start.is_empty() && start != ">").then(|| start.to_owned()),
                };
                if let Some(i) = index {
                    self.presets[i] = preset;
                } else {
                    self.presets.push(preset);
                }
                changed = true;
            }
            if ui.add_enabled(index.is_some(), egui::Button::new("Delete")).clicked()
                && let Some(i) = index
            {
                self.presets.remove(i);
                self.preset_name.clear();
                changed = true;
            }
        });
        ui.separator();
        for (i, preset) in self.presets.iter().enumerate() {
            let response = ui.selectable_label(preset.name == name, &preset.name).on_hover_text(&preset.criteria.pattern);
            if response.clicked() {
                self.preset_name.clone_from(&preset.name);
            }
            if response.double_clicked() {
                load = Some(i);
            }
        }
        if changed {
            self.act(ui.ctx(), SearchAction::PresetsChanged(self.presets.clone()));
        }
        if let Some(i) = load {
            self.load_preset(i);
        }
    }
}

fn content_field_choice(
    ui: &mut Ui, rule: &mut super::criteria::ContentRule, plugin: &str, name: &str, units: &[impl AsRef<str>],
) {
    let mut button = |ui: &mut Ui, label: &str, unit: Option<&str>| {
        if ui.button(label).clicked() {
            rule.field = match unit {
                Some(unit) => format!("[={plugin}.{name}.{unit}]"),
                None => format!("[={plugin}.{name}]"),
            };
            ui.close_kind(egui::UiKind::Menu);
        }
    };
    if units.is_empty() {
        button(ui, name, None);
    } else {
        ui.menu_button(name, |ui| {
            button(ui, "Default", None);
            for unit in units {
                let unit = unit.as_ref();
                button(ui, unit, Some(unit));
            }
        });
    }
}

fn advanced(ui: &mut Ui, a: &mut Advanced) {
    ui.label("Modified date (inclusive)");
    ui.horizontal_wrapped(|ui| {
        ui.label("From");
        ui.add(field(&mut a.from, 104.0).hint_text("YYYY-MM-DD"));
        ui.label("to");
        ui.add(field(&mut a.to, 104.0).hint_text("YYYY-MM-DD"));
        for (label, days) in [("Today", 0), ("Last 7 days", 6), ("Last 30 days", 29)] {
            if ui.button(label).clicked() {
                let today = chrono::Local::now().date_naive();
                a.from = (today - chrono::Days::new(days)).to_string();
                a.to = today.to_string();
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Older than");
        ui.add(field(&mut a.min_age, 60.0).hint_text("Days"));
        ui.label("Not older than");
        ui.add(field(&mut a.max_age, 60.0).hint_text("Days"));
    });
    ui.separator();
    ui.label("File size (inclusive)");
    ui.horizontal_wrapped(|ui| {
        ui.label("From");
        ui.add(field(&mut a.min_size, 104.0).hint_text("Minimum"));
        ui.label("to");
        ui.add(field(&mut a.max_size, 104.0).hint_text("Maximum"));
        ComboBox::from_id_salt("size-unit").width(84.0).show_index(ui, &mut a.unit, UNITS.len(), |i| UNITS[i]);
    });
    ui.weak("Leave either end blank for an open range.");
    ui.label("Attributes");
    ui.horizontal_wrapped(|ui| {
        for (label, flag) in super::criteria::ATTRIBUTES {
            let state = if a.exclude_attrs & flag != 0 {
                "No"
            } else if a.require_attrs & flag != 0 || flag == crate::format::ATTR_READONLY && a.read_only {
                "Yes"
            } else {
                "Any"
            };
            if ui.button(format!("{label} · {state}")).on_hover_text("Click to cycle Any, Yes and No").clicked() {
                match state {
                    "Any" => a.require_attrs |= flag,
                    "Yes" => { a.require_attrs &= !flag; a.exclude_attrs |= flag; }
                    _ => a.exclude_attrs &= !flag,
                }
                if flag == crate::format::ATTR_READONLY { a.read_only = false; }
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button("Clear advanced filters").clicked() {
            *a = Advanced::default();
        }
    });
    ui.label("Find duplicate files");
    ui.horizontal_wrapped(|ui| {
        use super::duplicates::{CONTENT, NAME, SIZE};
        for (flag, label) in [(NAME, "Matching name"), (SIZE, "Matching size"), (CONTENT, "Identical contents")] {
            let mut active = a.duplicates & flag != 0;
            if ui.checkbox(&mut active, label).changed() {
                if active { a.duplicates |= flag } else { a.duplicates &= !flag }
            }
        }
    });
}
