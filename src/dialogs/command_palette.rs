//! Command discovery only. Dispatch the selected typed target after closing the modal.
use super::*;
use crate::{
    commands::{self, Cmd},
    main_menu_file::Row,
    navigation::{self, Entry, Results},
};

#[derive(Clone, PartialEq)]
enum Target {
    Command(Cmd),
    Setting(options::Setting),
    Unknown,
}
struct Item {
    target: Target,
    path: String,
    key: String,
    binding: Option<String>,
    checked: bool,
    disabled: Option<&'static str>,
}
type Index = Vec<Entry<Item>>;

#[cfg(test)]
mod tests;

fn unavailable(app: &App, cmd: &Cmd) -> Option<&'static str> {
    use Cmd::*;
    match cmd {
        CommandPalette => Some("Already open"),
        ActivateTab(panel, i) if *i >= app.panels[panel.side(app.active).index()].tabs.len() => Some("Tab unavailable"),
        PanelCommand(panel, inner) => match **inner {
            SortColumnNumber(i) => {
                let exists = match app.tab(panel.side(app.active)).view {
                    crate::config::ViewMode::Custom(set) => app
                        .cfg
                        .column_sets
                        .get(set)
                        .and_then(|set| set.sort_column(i))
                        .is_some(),
                    _ => i < 5,
                };
                (!exists).then_some("Column unavailable")
            }
            _ => unavailable(app, inner),
        },
        CmdCopyTargetPath | CmdCopyPath | CmdHistory | CmdAddName | CmdAddPath | CompletePath | FocusCmdLine
            if !app.cfg.show_cmdline =>
        {
            Some("Show the command line first")
        }
        FtpDisconnect | FtpHiddenFiles | FtpResumeDownload | FtpSelectTransferMode
            if app.atab().loc.remote().is_none() =>
        {
            Some("Connect to a server first")
        }
        ColumnSet(i) if *i >= app.cfg.column_sets.len() => Some("Column set unavailable"),
        DriveByIndex(0) => Some("Specify an index in the command line"),
        StartMenuItem(index) if app.start_menu.numbered_command(*index).is_none() => Some("Start item unavailable"),
        _ => None,
    }
}
fn needs_confirmation(app: &App, cmd: &Cmd) -> bool {
    use Cmd::*;
    match cmd {
        UserCommand { .. }
        | RunButton { .. }
        | RunButtonAsAdministrator(_)
        | StartMenuItem(_)
        | ExecuteCommandLine { .. }
        | Run(_)
        | Open
        | OpenAsUser
        | OpenShell
        | ViewExternal
        | Edit
        | EditSettingsFiles
        | ClipPaste
        | ImportTc
        | SaveSettings
        | SaveWindowPosition
        | SaveDirectoryHistory
        | PrintFileContents | PrintCursorFile => true,
        Delete | DeleteNow => !app.cfg.confirm_delete,
        PanelCommand(_, inner) => needs_confirmation(app, inner),
        _ => false,
    }
}
fn add(app: &App, index: &mut Index, cmd: Cmd, title: &str, path: &str, key: &str, name: &str) {
    let custom = matches!(cmd, Cmd::UserCommand { .. } | Cmd::RunButton { .. } | Cmd::Run(_));
    if let Some(entry) = index
        .iter_mut()
        .find(|e| matches!(&e.target.target,Target::Command(c) if *c==cmd))
    {
        entry.alias(title);
        entry.alias(path);
        if !name.is_empty() {
            entry.exact_alias(name);
            if entry.target.binding.is_none() {
                entry.target.binding = Some(name.split_whitespace().next().unwrap().into());
            }
        }
        if entry.target.path.is_empty() && !path.is_empty() {
            entry.target.path = path.into();
            entry.title = title.into();
        }
        if entry.target.key.is_empty() && !key.is_empty() {
            entry.target.key = key.into();
        }
        return;
    }
    let disabled = unavailable(app, &cmd);
    let checked = crate::ui::checked(app, &cmd) == Some(true);
    let binding = name.split_whitespace().next().map(str::to_owned);
    let label = if custom {
        format!("Run  ·  {title}")
    } else {
        title.to_owned()
    };
    let item = Item {
        path: path.into(),
        key: key.into(),
        binding,
        disabled,
        checked,
        target: Target::Command(cmd.clone()),
    };
    index.push(Entry::new(
        item,
        label,
        &format!("{path} {}", navigation::command_alias(&cmd)),
        name,
    ));
}
fn custom_rows(app: &App, index: &mut Index, path: &str, rows: &[Row]) {
    for row in rows {
        match row {
            Row::Separator => {}
            Row::Popup(label, rows) => custom_rows(app, index, &format!("{path}  ›  {}", label.text), rows),
            Row::Item(label, name) => {
                if let Some(c) = commands::tc_command(name) {
                    add(
                        app,
                        index,
                        c.cmd.clone(),
                        &label.text,
                        path,
                        "",
                        &navigation::command_names(c),
                    );
                } else if name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("em_")) && !name.contains([' ', ',']) {
                    add(
                        app,
                        index,
                        Cmd::UserCommand {
                            name: name.clone(),
                            params: String::new(),
                        },
                        &label.text,
                        path,
                        "",
                        name,
                    );
                } else {
                    index.push(Entry::new(
                        Item {
                            path: path.into(),
                            target: Target::Unknown,
                            checked: false,
                            binding: None,
                            key: String::new(),
                            disabled: Some("Unavailable menu command"),
                        },
                        label.text.clone(),
                        path,
                        "",
                    ));
                }
            }
        }
    }
}
fn start(app: &App, index: &mut Index, path: &str, route: &[usize]) {
    for item in app.start_menu.popup(route) {
        if let Some(cmd) = item.cmd {
            if let Cmd::StartSubmenu(next) = cmd {
                start(app, index, &format!("{path}  ›  {}", item.label), &next)
            } else {
                add(app, index, cmd, &item.label, path, &item.detail, "")
            }
        }
    }
}
fn catalog(app: &App) -> Index {
    let mut index = Vec::with_capacity(commands::tc_commands().len() + options::SETTINGS.len());
    if let Some(layout) = &app.custom_menu {
        for menu in &layout.0 {
            if !menu.starter {
                custom_rows(app, &mut index, &menu.label.text, &menu.rows);
            }
        }
    }
    let mut menus = commands::main_menu();
    menus.push(("Help", commands::help_menu()));
    for (i, (heading, items)) in menus.into_iter().enumerate() {
        let path = if app.custom_menu.is_none() {
            app.cfg.language.heading(i, heading)
        } else {
            ""
        };
        for it in items {
            if let Some(cmd) = it.cmd {
                let title = app.cfg.language.command(&cmd, it.label);
                add(app, &mut index, cmd.clone(), title, path, it.shortcut, "");
                if title != it.label {
                    add(app, &mut index, cmd, it.label, "", "", "");
                }
            }
        }
    }
    let print = app.cfg.language.command(&Cmd::PrintMenu, "Print");
    for item in commands::print_menu() {
        let cmd = item.cmd.unwrap();
        let title = app.cfg.language.command(&cmd, item.label);
        add(app, &mut index, cmd, title, print, item.shortcut, "");
    }
    let show = if app.custom_menu.is_none() {
        app.cfg.language.heading(4, "Show")
    } else {
        ""
    };
    add(app, &mut index, Cmd::ThumbnailZoom { increase: true, percent: Some(100) },
        "Thumbnail zoom — reset to 100%", show, "Ctrl+0", "");
    for (i, set) in app.cfg.column_sets.iter().enumerate() {
        if !set.name.trim().is_empty() {
            add(app, &mut index, Cmd::ColumnSet(i), &set.name, show, "", "");
        }
    }
    let mut views = Vec::new();
    app.add_named_view_items(app.active, &mut views);
    for item in views {
        if let Some(cmd) = item.cmd {
            add(app, &mut index, cmd, &item.label, show, "", "");
        }
    }
    start(app, &mut index, "Start", &[]);
    if let Ok(ini) = crate::ini::Ini::load_tc(&app.user_command_file()) {
        for section in ini.sections {
            let name = section.name;
            if name.get(..3).is_some_and(|v| v.eq_ignore_ascii_case("em_")) && !name.contains([' ', ',']) {
                add(
                    app,
                    &mut index,
                    Cmd::UserCommand {
                        name: name.clone(),
                        params: String::new(),
                    },
                    &name,
                    "User commands",
                    "",
                    &name,
                );
            }
        }
    }
    for c in commands::tc_commands() {
        let key = commands::non_menu_shortcut(&c.cmd).unwrap_or_default();
        add(
            app,
            &mut index,
            c.cmd.clone(),
            app.cfg.language.command(&c.cmd, c.help),
            "",
            key,
            &navigation::command_names(c),
        );
    }
    // Resolve user bindings once per opening, not once per command.
    let assigned: Vec<_> = crate::shortcuts::assigned(&app.cfg.shortcuts).collect();
    for entry in &mut index {
        let item = &entry.target;
        let Target::Command(cmd) = &item.target else { continue };
        let key = match assigned.iter().find(|(bound, _)| *bound == cmd) {
            Some((_, key)) => key.name(),
            None => crate::shortcuts::unshadowed(app, cmd, &item.key),
        };
        if !key.is_empty() {
            entry.exact_alias(&key);
        }
        entry.target.key = key;
    }
    for e in options::SETTINGS.iter() {
        let path = e.target.path();
        index.push(e.map_target(Item {
            path,
            target: Target::Setting(e.target),
            binding: None,
            key: String::new(),
            checked: false,
            disabled: None,
        }));
    }
    index.sort_by(|a, b| a.title.cmp(&b.title));
    for group in index.chunk_by_mut(|a, b| a.title == b.title) {
        if group.len() > 1 {
            for entry in group {
                if let Some(name) = &entry.target.binding {
                    entry.title.push_str("   ·   ");
                    entry.title.push_str(name);
                }
            }
        }
    }
    index
}

#[derive(PartialEq)]
struct ContextStamp {
    active: Side,
    tabs: [(u64, crate::vfs::Location); 2],
    lists: [(u64, std::time::Instant, usize, Vec<String>); 2],
}
impl ContextStamp {
    fn capture(app: &App) -> Self {
        Self {
            active: app.active,
            tabs: app.chain_tabs(),
            lists: [Side::Left, Side::Right].map(|s| {
                let t = app.tab(s);
                (
                    t.listing_generation,
                    t.loaded_at,
                    t.cursor,
                    t.entries
                        .iter()
                        .filter(|e| e.selected.get())
                        .map(|e| e.name.clone())
                        .collect(),
                )
            }),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Default)]
enum Scope {
    #[default]
    All,
    Commands,
    Settings,
}
pub(crate) struct State {
    index: Index,
    query: String,
    results: Results,
    scope: Scope,
    initial: ContextStamp,
    confirm: Option<usize>,
    message: Option<&'static str>,
    focus: bool,
}
pub(crate) fn open(app: &App) -> Dialog {
    Dialog::Palette(Box::new(State {
        index: catalog(app),
        initial: ContextStamp::capture(app),
        query: String::new(),
        results: Results::default(),
        scope: Scope::All,
        confirm: None,
        message: None,
        focus: true,
    }))
}
// Match on original UTF-8 boundaries. Never reuse byte offsets from case folding.
fn highlight(ui: &Ui, title: &str, words: &[String]) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Button.resolve(ui.style());
    if words.is_empty() {
        job.append(title, 0., egui::TextFormat::simple(font, ui.visuals().text_color()));
        return job;
    }
    let mut rest = title;
    let mut plain = 0;
    for (i, c) in title.char_indices() {
        if i < plain || c.is_whitespace() {
            continue;
        }
        if let Some(word) = words.iter().find(|w| {
            title[i..]
                .get(..w.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(w) || s.to_lowercase() == **w)
        }) {
            job.append(
                &title[plain..i],
                0.,
                egui::TextFormat::simple(font.clone(), ui.visuals().text_color()),
            );
            plain = i + word.len();
            rest = &title[plain..];
            let mut format = egui::TextFormat::simple(font.clone(), ui.visuals().strong_text_color());
            format.underline = egui::Stroke::new(1., ui.visuals().strong_text_color());
            job.append(&title[i..plain], 0., format);
        }
    }
    job.append(rest, 0., egui::TextFormat::simple(font, ui.visuals().text_color()));
    job
}
const RECENT_LIMIT: usize = 5;

// Only session-local, path-free targets. Never retain command lines or user arguments.
#[derive(Default)]
pub(crate) struct Recent(Vec<Target>);

impl Recent {
    fn remember(&mut self, target: &Target) {
        use Cmd::*;
        match target {
            Target::Setting(_) => {}
            Target::Command(
                Options | Search | CompareContent | ConfigurePage(_) | ConfigureShortcuts | ConfigureColumns
                | ConfigurePlugins | ConfigureViews(_) | ConfigureHotlist | ConfigureBar(_) | ConfigureMainMenu
                | ConfigureStartMenu | KeyboardHelp | HelpIndex | FtpConnect | CommandBrowser | Hotlist | SyncDirs
                | ToggleTheme | SetDarkMode(_) | Brief | Full | Thumbnails | ToggleHidden | QuickView
                | ToggleStackedPanels | Reread | CdTree | HistoryMenu | OpenTransferQueue,
            ) => {}
            _ => return,
        }
        self.0.retain(|entry| entry != target);
        self.0.truncate(RECENT_LIMIT - 1);
        self.0.insert(0, target.clone());
    }

    fn position(&self, target: &Target) -> Option<usize> {
        self.0.iter().position(|entry| entry == target)
    }
}

impl State {
    fn update(&mut self, history: &Recent) {
        let (scope, text) = match self.query.trim().split_once(':') {
            Some((s, t)) if s.eq_ignore_ascii_case("settings") => (Scope::Settings, t),
            Some((s, t)) if s.eq_ignore_ascii_case("commands") => (Scope::Commands, t),
            _ => (Scope::All, self.query.as_str()),
        };
        if self.scope != scope {
            self.scope = scope;
            self.results = Results::default();
        }
        self.results.update(
            &self.index,
            text,
            |item| match scope {
                Scope::All => true,
                Scope::Settings => matches!(item.target, Target::Setting(_)),
                Scope::Commands => !matches!(item.target, Target::Setting(_)),
            },
            |item| {
                if item.disabled.is_some() {
                    return 100;
                }
                if let Some(i) = history.position(&item.target) {
                    return i;
                }
                if !text.trim().is_empty() {
                    return RECENT_LIMIT;
                }
                RECENT_LIMIT
                    + match item.target {
                        Target::Command(Cmd::Options) => 0,
                        Target::Command(Cmd::Search) => 1,
                        Target::Command(Cmd::CompareContent) => 2,
                        _ => 3,
                    }
            },
        );
    }
    pub(super) fn draw(&mut self, app: &mut App, ctx: &Context) -> bool {
        let screen = ctx.content_rect();
        let width = (screen.width() - 64.).clamp(0., 720.);
        let mut picked = None;
        let mut approved = false;
        let mut assign = false;
        let history = &app.palette_recent;
        let frame = modal_frame(ctx).fill(app.pal.face);
        let modal = egui::Modal::new(egui::Id::unique("command-palette"));
        let area = modal
            .area
            .clone()
            .anchor(egui::Align2::CENTER_TOP, [0., (screen.height() * 0.1).min(84.)]);
        let response = modal.area(area).frame(frame).show(ctx, |ui| {
            ui.set_width(width);
            if let Some(n) = self.confirm {
                ui.strong(&self.index[n].title);
                if matches!(self.index[n].target.target, Target::Command(Cmd::ImportTc)) {
                    ui.label("Importing replaces current settings, shortcuts and button bars.");
                    ui.label(app.cfg.file.display().to_string());
                } else {
                    ui.label(format!(
                        "{}  ·  {}",
                        app.atab().loc.display(),
                        app.atab().cursor_entry().map_or("", |e| &e.name)
                    ));
                    ui.label("Run this action with the current selection?");
                    egui::ScrollArea::vertical()
                        .max_height((screen.height() * 0.32).max(44.))
                        .show(ui, |ui| {
                            for e in app.atab().entries.iter().filter(|e| e.selected.get()) {
                                ui.label(&e.name);
                            }
                        });
                }
                match buttons(ui, &["Run", "Cancel"], Some(1)) {
                    Some(0) => {
                        approved = true;
                        picked = Some(n)
                    }
                    Some(_) => {
                        self.confirm = None;
                        self.focus = true
                    }
                    _ => {}
                }
                return;
            }
            let row = ui.text_style_height(&egui::TextStyle::Body).max(20.) + 12.;
            let count = (((screen.height() * 0.90 - 152.) / row).floor() as usize).clamp(1, 10);
            let popup = egui::Popup::is_any_open(ctx);
            let mut enter = false;
            ui.input_mut(|i| {
                i.events.retain(|e| {
                    if !popup
                        && let egui::Event::Key {
                            key: Key::Enter,
                            pressed: true,
                            repeat,
                            modifiers,
                            ..
                        } = e
                    {
                        if !*repeat && !modifiers.alt && !modifiers.shift {
                            enter = true;
                            assign = modifiers.ctrl;
                        }
                        return false;
                    }
                    true
                })
            });
            let id = ui.scope_id().with("query");
            if self.focus {
                ui.memory_mut(|m| m.request_focus(id));
            }
            ui.horizontal(|ui| {
                let response = ui.add(
                    crate::text_edit::field(&mut self.query, (width - 100.).max(40.))
                        .id(id)
                        .hint_text("Search commands and settings…"),
                );
                if self.focus && !ui.is_sizing_pass() {
                    response.request_focus();
                    self.focus = false;
                }
                if response.changed() {
                    self.message = None;
                }
                self.update(history);
                if !popup {
                    self.results.navigate(ui, count);
                }
                let total = self.results.hits.len();
                let position = if total == 0 { 0 } else { self.results.selected + 1 };
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.weak(format!("{position}/{total}"));
                });
            });
            if enter {
                picked = self.results.current();
            }
            ui.separator();
            if self.results.hits.is_empty() {
                ui.horizontal(|ui| {
                    ui.label("No results");
                    if ui.button("Clear search").clicked() {
                        self.query.clear();
                        self.focus = true;
                    }
                });
            } else {
                let mut scroll = egui::ScrollArea::vertical()
                    .max_height(row * count as f32)
                    .min_scrolled_height(0.)
                    .auto_shrink([false, true]);
                if self.results.reveal && !ui.is_sizing_pass() {
                    scroll =
                        scroll.vertical_scroll_offset(self.results.selected.saturating_sub(count / 2) as f32 * row);
                    self.results.reveal = false;
                }
                let query = self.query.split_once(':').map_or(self.query.as_str(), |(_, s)| s);
                let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
                let spacing = ui.spacing().item_spacing.y;
                scroll.show_rows(ui, row - spacing, self.results.hits.len(), |ui, range| {
                    for pos in range {
                        let n = self.results.hits[pos];
                        let e = &self.index[n];
                        let item = &e.target;
                        let path = &item.path;
                        let title = if path.is_empty() {
                            e.title.clone()
                        } else {
                            format!("{path}  ›  {}", e.title)
                        };
                        let title = if item.checked { format!("✓  {title}") } else { title };
                        let recent = self.query.trim().is_empty()
                            && item.disabled.is_none()
                            && history.position(&item.target).is_some();
                        let label;
                        let hint = match (recent, item.key.is_empty()) {
                            (true, false) => {
                                label = format!("Recent     {}", item.key);
                                label.as_str()
                            }
                            (true, true) => "Recent",
                            _ => item.key.as_str(),
                        };
                        let mut b =
                            egui::Button::selectable(pos == self.results.selected, highlight(ui, &title, &words))
                                .truncate()
                                .shortcut_text(hint);
                        b = b.min_size(egui::vec2(ui.available_width(), row - spacing));
                        let resp = ui.add_enabled(item.disabled.is_none(), b);
                        if resp.clicked() {
                            self.results.selected = pos;
                            picked = Some(n);
                        }
                        if let Some(reason) = item.disabled {
                            resp.on_disabled_hover_text(reason);
                        }
                    }
                });
            }
            ui.separator();
            if let Some(n) = self.results.current() {
                let item = &self.index[n].target;
                let detail = self
                    .message
                    .or(item.disabled)
                    .or(item.binding.as_deref())
                    .unwrap_or(&item.path);
                let number = commands::tc_command(detail).filter(|c| c.id != 0).map(|c| c.id);
                if let Some(id) = number {
                    ui.add(egui::Label::new(format!("{detail}   ·   {id}")).truncate());
                } else {
                    ui.add(egui::Label::new(detail).truncate());
                }
                ui.add(
                    egui::Label::new(
                        RichText::new(if item.binding.is_some() {
                            "↑ ↓   Select     Ctrl+Enter   Set shortcut     Enter   Run     Esc   Close"
                        } else {
                            "↑ ↓   Select     Enter   Open     Esc   Close"
                        })
                        .weak(),
                    )
                    .truncate(),
                );
            }
        });
        if response.should_close() {
            if self.confirm.take().is_some() {
                self.focus = true;
                return true;
            }
            return false;
        }
        let Some(n) = picked else { return true };
        let item = &self.index[n].target;
        if item.disabled.is_some() {
            return true;
        }
        if assign {
            if let Some(name) = &item.binding {
                app.exec(ctx, Cmd::ConfigureShortcuts);
                if let Some(Dialog::Shortcuts(editor)) = &mut app.dialog {
                    editor.select_command(name);
                }
                return false;
            }
            self.message = Some("This entry has no assignable command name.");
            return true;
        }
        match &item.target {
            Target::Setting(s) => app.dialog = Some(options::open(&app.cfg, s.route(), Some(*s))),
            Target::Unknown => return true,
            Target::Command(cmd) => {
                if let Some(reason) = unavailable(app, cmd) {
                    self.message = Some(reason);
                    return true;
                }
                if !matches!(
                    cmd,
                    Cmd::Options
                        | Cmd::ConfigurePage(_)
                        | Cmd::HelpIndex
                        | Cmd::KeyboardHelp
                        | Cmd::ConfigureShortcuts
                        | Cmd::ToggleTheme
                        | Cmd::SetDarkMode(_)
                ) && self.initial != ContextStamp::capture(app)
                {
                    self.confirm = None;
                    self.message = Some("Panel changed. Close the palette and select files again.");
                    return true;
                }
                if !approved && needs_confirmation(app, cmd) {
                    self.confirm = Some(n);
                    return true;
                }
                // A numbered Start command normally reloads its menu. Never run a
                // different command if the user file changed during confirmation.
                if let Cmd::StartMenuItem(index) = cmd {
                    let current = crate::start_menu::Menu::load(&app.user_command_file())
                        .ok()
                        .and_then(|menu| menu.numbered_command(*index));
                    if let Some(action) = current
                        && app.start_menu.numbered_command(*index).as_ref() == Some(&action)
                    {
                        app.exec(ctx, action);
                        return false;
                    }
                    self.confirm = None;
                    self.message = Some("Start menu changed. Reopen the palette.");
                    return true;
                }
                app.exec(ctx, cmd.clone());
            }
        }
        if !matches!(app.dialog, Some(Dialog::Message { error: true, .. })) {
            app.palette_recent.remember(&item.target);
        }
        false
    }
}
