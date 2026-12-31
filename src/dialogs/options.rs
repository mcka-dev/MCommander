//! One modal, one draft. Only explicit actions may publish changes.
use super::*;
use crate::{commands::Cmd, navigation::Results, start_menu::snapshot};
mod catalog;
#[cfg(test)]
mod tests;
use catalog::PAGES;
pub(crate) use catalog::SETTINGS;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Setting {
    page: usize,
    row: usize,
}
impl Setting {
    pub fn route(self) -> OptionsPage {
        PAGES[self.page].route
    }
    pub fn path(self) -> String {
        let p = &PAGES[self.page];
        format!("{}  ›  {}", p.group, p.name)
    }
}
#[derive(Clone)]
enum Action {
    Save,
    Cancel,
    Open(Cmd),
    SaveHistory,
    ClearHistory,
    SaveFrequent,
    ClearFrequent,
    ClearDisk,
    ClearMemory,
}
pub(crate) struct State {
    query: String,
    results: Results,
    mark: Option<Setting>,
    jump: bool,
    reveal_page: bool,
    previous: Option<String>,
    disk: std::io::Result<Vec<u8>>,
    pending: Option<Action>,
}
pub(crate) fn open(cfg: &Config, mut page: OptionsPage, mut mark: Option<Setting>) -> Dialog {
    if page == OptionsPage::GeneralAt(GeneralSection::Font) {
        page = OptionsPage::General;
        mark = Some(Setting { page: 0, row: 2 })
    }
    let mut state = Box::new(State {
        query: String::new(),
        results: Results::default(),
        mark,
        jump: mark.is_some(),
        reveal_page: true,
        previous: None,
        disk: snapshot(&cfg.file),
        pending: None,
    });
    if let Some(target) = mark {
        state.choose(&mut page, target, cfg);
    }
    Dialog::Options {
        config: Box::new(cfg.clone()),
        font_error: None,
        page,
        state,
    }
}

impl State {
    fn choose(&mut self, route: &mut OptionsPage, mut target: Setting, cfg: &Config) {
        *route = target.route();

        if *route == OptionsPage::GeneralAt(GeneralSection::Log) {
            if !cfg.operation_log.enabled {
                target.row = 0
            } else if target.row == 4 && !matches!(cfg.operation_log.rotation, crate::operation_log::Rotation::Size(_))
            {
                target.row = 3
            }
        }
        if *route == OptionsPage::GeneralAt(GeneralSection::Refresh) {
            if !cfg.refresh.changes && (4..=9).contains(&target.row) {
                target.row = 3;
            }
            if !cfg.refresh.on_activate && target.row == 2 {
                target.row = 0;
            }
        }
        if *route == OptionsPage::Thumbnails && target.row == 4 && cfg.thumbnails.cache_directory.trim().is_empty() {
            target.row = 3;
        }
        self.mark = Some(target);
        self.jump = true;
        self.reveal_page = true;
        if !self.query.is_empty() {
            self.previous = Some(std::mem::take(&mut self.query))
        }
    }
    fn check_disk(&self, cfg: &Config) -> std::io::Result<()> {
        if *self.disk.as_ref().map_err(|e| std::io::Error::other(e.to_string()))? != snapshot(&cfg.file)? {
            return Err(std::io::Error::other(
                "Profile changed outside Options. Cancel and reopen before editing.",
            ));
        }
        Ok(())
    }
    fn body(
        &mut self,
        ui: &mut Ui,
        page: &mut OptionsPage,
        cfg: &mut Config,
        error: &mut Option<String>,
    ) -> Option<Action> {
        let mut action = None;
        let dedicated = *page == OptionsPage::MainMenu;
        let narrow = ui.available_width() < 720.;
        let idx = PAGES
            .iter()
            .position(|p| p.route == if dedicated { OptionsPage::Language } else { *page })
            .unwrap_or(0);
        let width = ui.available_width();
        let search = ui.scope_id().with("options-find");
        let mut enter = false;
        let popup = egui::Popup::is_any_open(ui.ctx());
        let search_focused = ui.memory(|m| m.has_focus(search));
        if !dedicated {
            ui.horizontal(|ui| {
                let typing = ui.memory(|m| m.focused().is_none())
                    && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(_))));
                if !popup && (ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::F)) || typing) {
                    focus_select(ui, search, 0, self.query.chars().count());
                }
                if !egui::Popup::is_any_open(ui.ctx()) && ui.memory(|m| m.has_focus(search)) {
                    self.results.navigate(ui, 6);
                    enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
                }
                let w = if narrow { (width - 178.).max(60.) } else { 232. };
                let edit = ui.add(
                    crate::text_edit::field(&mut self.query, w)
                        .id(search)
                        .hint_text("Search settings…   Ctrl+F"),
                );
                if !self.query.is_empty() {
                    if ui.small_button("×").on_hover_text("Clear search").clicked() {
                        self.query.clear();
                        edit.request_focus();
                    }
                } else if !narrow
                    && self.previous.is_some()
                    && ui
                        .small_button("Results")
                        .on_hover_text("Back to search results")
                        .clicked()
                {
                    self.query = self.previous.take().unwrap();
                    self.results.reveal = true;
                    edit.request_focus();
                }
                if narrow
                    && self.query.is_empty()
                    && self.previous.is_some()
                    && ui.small_button("↩").on_hover_text("Back to search results").clicked()
                {
                    self.query = self.previous.take().unwrap();
                    self.results.reveal = true;
                    edit.request_focus();
                }
                if narrow && self.query.is_empty() {
                    egui::ComboBox::from_id_salt("pages")
                        .width(ui.available_width().max(60.))
                        .truncate()
                        .selected_text(PAGES[idx].name)
                        .show_ui(ui, |ui| {
                            for p in PAGES {
                                if ui.selectable_label(*page == p.route, p.name).clicked() {
                                    *page = p.route;
                                    self.mark = None;
                                }
                            }
                        });
                } else if !narrow {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{}  /  {}", PAGES[idx].group, PAGES[idx].name)).strong(),
                        )
                        .truncate(),
                    );
                }
            });
        }
        let searching = !self.query.trim().is_empty();
        if searching {
            self.results.update(&SETTINGS, &self.query, |_| true, |_| 0);
        }
        let mut pick = if enter && searching {
            self.results.current()
        } else {
            None
        };
        let h = (ui.available_height() - action_footer_height(ui) - if error.is_some() { 34. } else { 0. })
            .clamp(28., if dedicated { 124. } else { 568. });
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, h), egui::Sense::hover());
        let mut content = rect;
        if !dedicated && (!narrow || searching) {
            let mut nav = rect;
            if !narrow {
                nav.max.x = rect.left() + 232.;
                content.min.x = nav.right() + 16.;
                ui.painter().vline(
                    nav.right() + 8.,
                    nav.y_range(),
                    ui.visuals().widgets.noninteractive.bg_stroke,
                );
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(nav), |ui| {
                ui.set_clip_rect(nav.intersect(ui.clip_rect()));
                egui::ScrollArea::vertical()
                    .id_salt(("options-nav", searching))
                    .auto_shrink([false, false])
                    .min_scrolled_height(0.)
                    .show(ui, |ui| {
                        if searching {
                            ui.weak(format!("{} results", self.results.hits.len()));
                            if self.results.hits.is_empty() {
                                ui.label("No settings found. Try fewer words.");
                            }
                            for (pos, &n) in self.results.hits.iter().enumerate() {
                                let e = &SETTINGS[n];
                                let selected = pos == self.results.selected;
                                let response = ui.add(
                                    egui::Button::selectable(selected, format!("{}\n{}", e.title, e.target.path()))
                                        .wrap()
                                        .min_size(egui::vec2(ui.available_width(), 40.)),
                                );
                                if selected && self.results.reveal && !ui.is_sizing_pass() {
                                    response.scroll_to_me(None);
                                    self.results.reveal = false;
                                }
                                if response.clicked() {
                                    pick = Some(n);
                                    self.results.selected = pos;
                                }
                            }
                        } else {
                            let mut group = "";
                            for p in PAGES {
                                if p.group != group {
                                    if !group.is_empty() {
                                        ui.add_space(8.);
                                    }
                                    group = p.group;
                                    ui.strong(group);
                                }
                                let response = ui.add(
                                    egui::Button::selectable(*page == p.route, p.name)
                                        .min_size(egui::vec2(ui.available_width(), 24.)),
                                );
                                if self.reveal_page && p.route == *page && !ui.is_sizing_pass() {
                                    self.reveal_page = false;
                                    response.scroll_to_me(None);
                                }
                                if response.clicked() {
                                    *page = p.route;
                                    self.mark = None;
                                    self.previous = None;
                                }
                            }
                        }
                    });
            });
        }
        if let Some(i) = pick {
            self.choose(page, SETTINGS[i].target, cfg);
        }
        if !narrow || !searching {
            ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
                ui.set_clip_rect(content.intersect(ui.clip_rect()));
                let current = PAGES.iter().position(|p| p.route == *page).unwrap_or(idx);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .min_scrolled_height(0.)
                    .id_salt(("options-page", current))
                    .show(ui, |ui| {
                        ui.add_space(4.);
                        for (row, f) in PAGES[current].fields.iter().enumerate() {
                            if dedicated && row != 1 {
                                continue;
                            }
                            let id = Setting { page: current, row };
                            let r = ui.push_id((current, row), |ui| {
                                ui.set_min_width(ui.available_width());
                                f.draw(ui, cfg, error, &mut action)
                            });
                            if self.mark == Some(id) {
                                ui.painter().rect_stroke(
                                    r.response.rect.expand(3.),
                                    4.,
                                    egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
                                    egui::StrokeKind::Inside,
                                );
                                if self.jump && !ui.is_sizing_pass() {
                                    let focus = r.inner.as_ref().unwrap_or(&r.response);
                                    if focus.enabled() {
                                        focus.request_focus();
                                    }
                                    r.response.scroll_to_me(Some(Align::Center));
                                    self.jump = false;
                                }
                            }
                            ui.add_space(8.);
                        }
                    });
            });
        }
        if let Some(e) = error {
            ui.add(egui::Label::new(RichText::new(e.as_str()).color(ui.visuals().error_fg_color)).truncate())
                .on_hover_text(e.as_str());
        }
        ui.add_space(6.);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add(action_button(ui, "Cancel", 84., false)).clicked() {
                action = Some(Action::Cancel);
            }
            if ui.add(action_button(ui, "OK", 84., true)).clicked()
                || (!enter && !search_focused && !popup && default_enter(ui))
            {
                action = Some(Action::Save);
            }
            if !narrow {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Profile   {}",
                            cfg.file.file_name().unwrap_or_default().to_string_lossy()
                        ))
                        .weak(),
                    )
                    .truncate(),
                )
                .on_hover_text(cfg.file.display().to_string());
            }
        });
        action
    }
}

// Apply only fields owned by Options. The running session may have changed.
fn candidate(live: &Config, draft: &Config) -> Config {
    let mut out = live.clone();
    macro_rules! fields { ($($key:ident),*)=>{$(out.$key.clone_from(&draft.$key);)*} }
    fields!(
        refresh,
        interface_scale,
        theme,
        font_size,
        font_family,
        language,
        main_menu_file,
        file_colors_enabled,
        file_colors,
        show_toolbar,
        show_drive_buttons,
        show_middle_bar,
        show_status,
        show_cmdline,
        show_fkeys,
        separate_tree,
        tree_follows_cursor,
        show_hidden,
        show_system,
        dir_brackets,
        directory_sort,
        panel_formats,
        show_file_icons,
        show_overlay_icons,
        show_file_tooltips,
        two_drive_bars,
        flat_drive_bar,
        clickable_path,
        flat_interface,
        show_long_names,
        lowercase_short_names,
        folder_tabs,
        thumbnails,
        right_button_select,
        space_calculates_dirs,
        num_plus_selects_dirs,
        single_click_open,
        quick_search,
        filter_while_searching,
        quick_search_beginning,
        quick_search_exact_end,
        everything_instance,
        auto_complete_paths,
        complete_tab,
        verify_copy,
        preserve_folder_times,
        unbuffered_large_copy,
        copy_file_comments,
        operation_sound,
        operation_sound_seconds,
        use_recycle_bin,
        confirm_delete,
        confirm_drag_transfer,
        confirm_protected_overwrite,
        confirm_protected_delete,
        confirm_nonempty_delete,
        ignore_enabled,
        ignore_text,
        association_extra_actions,
        associations,
        operation_log,
        view_external_by_default,
        viewer,
        view_selected,
        editor,
        terminal,
        lister,
        lister_fonts,
        ftp_defaults,
        external_packers,
        save_directories,
        save_panels,
        save_command_lines,
        check_for_updates,
        history_settings
    );
    out
}

fn publish(app: &mut App, ctx: &Context, draft: &Config, state: &mut State, dedicated: bool) -> Result<(), String> {
    if dedicated {
        let menu = crate::main_menu_file::Layout::from_setting(&draft.main_menu_file, &draft.file)
            .map_err(|e| format!("Cannot load the main menu: {e}"))?;
        state
            .check_disk(draft)
            .and_then(|_| draft.edit_profile(|ini| ini.set("Configuration", "Mainmenu", &draft.main_menu_file)))
            .map_err(|e| format!("Cannot save {}: {e}", draft.file.display()))?;
        app.custom_menu = menu;
        app.cfg.main_menu_file.clone_from(&draft.main_menu_file);
        return Ok(());
    }
    let mut new = candidate(&app.cfg, draft);
    let menu = if new.main_menu_file != app.cfg.main_menu_file {
        Some(
            crate::main_menu_file::Layout::from_setting(&new.main_menu_file, &new.file)
                .map_err(|e| format!("Cannot load the main menu: {e}"))?,
        )
    } else {
        None
    };
    let fonts_changed = new.font_family != app.cfg.font_family
        || new.history_settings.font != app.cfg.history_settings.font
        || new.lister_fonts != app.cfg.lister_fonts;
    if fonts_changed {
        fonts::set_ui_family(ctx, &new.font_family, &new.history_settings.font, &new.lister_fonts)
            .map_err(|f| format!("Could not load {f}. Select another font family."))?;
    }
    if let Err(e) = state.check_disk(&new).and_then(|_| app.save_options(&mut new)) {
        if fonts_changed {
            let _ = fonts::set_ui_family(
                ctx,
                &app.cfg.font_family,
                &app.cfg.history_settings.font,
                &app.cfg.lister_fonts,
            );
        }
        return Err(format!("Cannot save {}: {e}", draft.file.display()));
    }
    if let Some(menu) = menu {
        app.custom_menu = menu;
    }
    let size_changed = new.font_size != app.cfg.font_size;
    let list_changed = new.show_hidden != app.cfg.show_hidden || new.show_system != app.cfg.show_system;
    let ignore_changed = new.ignore_enabled != app.cfg.ignore_enabled || new.ignore_text != app.cfg.ignore_text;
    let tree_changed = new.separate_tree != app.cfg.separate_tree;
    let refresh_changed = new.refresh != app.cfg.refresh;
    let directory_sort_changed = new.directory_sort != app.cfg.directory_sort;
    if new.external_packers.seven_zip != app.cfg.external_packers.seven_zip {
        let reader = new.external_packers.reader_override();
        app.zips.set_packers(
            crate::plugins::packer::Packers::new(&new.plugins, &new.file).with_external_reader(reader.clone()),
        );
        if let Some(search) = &app.search {
            search.set_external_archive_reader(reader);
        }
    }
    app.cfg = new;
    app.thumbs.configure(&app.cfg.thumbnails, &app.cfg.file);
    if directory_sort_changed {
        for tab in app.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
            tab.directory_sort = app.cfg.directory_sort;
            tab.resort();
        }
    }
    if refresh_changed {
        app.update_watches();
    }
    if tree_changed {
        app.set_separate_tree(app.cfg.separate_tree);
    }
    if size_changed {
        crate::app::setup_font_style(ctx, app.cfg.font_size);
    }
    app.reapply_theme();
    if ignore_changed {
        app.update_ignore_list();
    } else if list_changed {
        app.refresh_visibility();
    }
    Ok(())
}
pub(super) fn draw(
    app: &mut App,
    ctx: &Context,
    cfg: &mut Config,
    error: &mut Option<String>,
    page: &mut OptionsPage,
    state: &mut State,
) -> bool {
    let dedicated = *page == OptionsPage::MainMenu;
    let width = (ctx.content_rect().width() - 64.).clamp(0., if dedicated { 560. } else { 928. });
    let mut approved = false;
    let (result, esc) = modal_layout(
        ctx,
        "dlg-options",
        if dedicated { "Change Main Menu" } else { "Options" },
        &app.pal,
        width,
        |ui| {
            if let Some(a) = &state.pending {
                let link = matches!(a, Action::Open(_));
                ui.label(match a {
                    Action::Open(_) => "Save your changes before opening the editor?",
                    Action::ClearHistory => "Clear saved directory history now?",
                    Action::ClearFrequent => "Clear frequent folders now?",
                    Action::ClearDisk => "Clear the saved thumbnail disk cache now?",
                    _ => "Clear thumbnail memory cache now?",
                });
                return match buttons(ui, &[if link { "Save and open" } else { "Clear" }, "Stay"], Some(1)) {
                    Some(0) => {
                        approved = true;
                        state.pending.take()
                    }
                    Some(_) => {
                        state.pending = None;
                        None
                    }
                    None => None,
                };
            }
            state.body(ui, page, cfg, error)
        },
    );
    if esc {
        if state.pending.take().is_some() {
            return true;
        }
        if !state.query.is_empty() {
            state.query.clear();
            return true;
        }
        return false;
    }
    let Some(action) = result else { return true };
    match action {
        Action::Cancel => return false,
        Action::Save | Action::Open(_) => {
            if let Action::Open(cmd) = &action
                && !approved
            {
                if candidate(&app.cfg, cfg).to_ini().to_string() == app.cfg.to_ini().to_string() {
                    app.exec(ctx, cmd.clone());
                    return false;
                }
                state.pending = Some(action);
                return true;
            }
            match publish(app, ctx, cfg, state, dedicated) {
                Ok(()) => {
                    if let Action::Open(cmd) = action {
                        app.exec(ctx, cmd);
                    }
                    return false;
                }
                Err(e) => {
                    if !dedicated {
                        let tag = if e.starts_with("Cannot load") {
                            Some("Main menu file")
                        } else if e.starts_with("Could not load") {
                            Some("Font family")
                        } else {
                            None
                        };
                        if let Some(t) = tag
                            && let Some(s) = SETTINGS.iter().find(|f| f.title == t)
                        {
                            state.choose(page, s.target, cfg)
                        }
                    }
                    *error = Some(e)
                }
            }
        }
        Action::ClearDisk | Action::ClearMemory | Action::ClearFrequent | Action::ClearHistory if !approved => {
            state.pending = Some(action)
        }
        Action::ClearMemory => {
            app.thumbs.clear();
            app.toast("Thumbnail memory cache cleared.");
        }
        Action::ClearDisk => {
            app.toast(if app.thumbs.clear_disk() {
                "Clearing the thumbnail disk cache…"
            } else {
                "Save a thumbnail cache folder first."
            });
        }
        _ => {
            let mut next = app.cfg.clone();
            match action {
                Action::ClearFrequent => next.frequent_folders.clear(),
                Action::SaveFrequent => {
                    next.frequent_folders = app.snapshot_frequent_folders(cfg.history_settings.frequent_stored)
                }
                Action::ClearHistory => next.directory_history = Default::default(),
                Action::SaveHistory => next.directory_history = app.snapshot_directory_history(&cfg.history_settings),
                _ => unreachable!(),
            }
            match state
                .check_disk(cfg)
                .and_then(|_| next.save_history_only(matches!(action, Action::ClearFrequent | Action::SaveFrequent)))
            {
                Ok(()) => {
                    if matches!(action, Action::ClearFrequent) {
                        app.clear_frequent_folders();
                    }
                    app.cfg.frequent_folders = next.frequent_folders;
                    app.cfg.directory_history = next.directory_history;
                    state.disk = snapshot(&cfg.file);
                    *error = None;
                    app.toast("History updated.");
                }
                Err(e) => *error = Some(format!("Cannot save {}: {e}", cfg.file.display())),
            }
        }
    }
    true
}
