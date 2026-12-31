use super::{Entry, MAX_DEPTH, MAX_ROWS, Menu, defaults, is_wsl, parse_key, read_entries, save_rows, snapshot, visit};
use crate::{buttonbar::BarButton, ini::Ini, shortcuts::{self, Shortcut, ShortcutKey}, theme::Palette};
use egui::{Align, Button, Key, Layout, Modifiers, Sense, TextStyle, Ui, vec2};
use std::{io, path::Path};

pub(crate) struct Editor {
    original: Vec<u8>,
    entries: Vec<Entry>,
    selected: Vec<usize>,
    pub(crate) error: String,
    help: bool,
    choose_command: bool,
    search: String,
    user_commands: Vec<String>,
    wsl_available: bool,
    recording_shortcut: bool,
}

impl Editor {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let original = snapshot(path)?;
        let ini = Ini::parse(&super::decode(&original));
        let entries = read_entries(&ini);
        let user_commands = ini.sections.iter().filter_map(|section| {
            section.name.get(..3).filter(|prefix| prefix.eq_ignore_ascii_case("em_"))?;
            Some(section.name.clone())
        }).collect();
        Ok(Self {
            original, selected: if entries.is_empty() { Vec::new() } else { vec![0] }, entries,
            error: String::new(), help: false, choose_command: false, search: String::new(), user_commands,
            wsl_available: crate::win::wsl::launcher().is_some(),
            recording_shortcut: false,
        })
    }

    pub(crate) fn save(&mut self, path: &Path, configured: &[Shortcut]) -> io::Result<Menu> {
        validate(&self.entries, configured)?;
        save_rows(path, &self.original, &self.entries)?;
        Ok(Menu::new(std::mem::take(&mut self.entries)))
    }

    pub(crate) fn draw(&mut self, ui: &mut Ui, pal: &Palette, profile: &Path) -> Option<usize> {
        let mut edit = false;
        let row_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
        let list_height = crate::dialogs::list_height(ui, 220.0, row_height * 12.0);
        crate::dialogs::scroll_above_actions(ui, pal, "start-menu-fields", |ui| {
            let mut rows = Vec::new();
            visit(&self.entries, &mut Vec::new(), &mut |route, entry| rows.push((route.to_vec(), entry.title().to_owned(), matches!(entry, Entry::Folder(..)))));
            let mut drop = None;
            let mut can_move_from_keyboard = false;
            let mut ids = Vec::new();
            egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border))
                .corner_radius(4).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                crate::dialogs::scroll_panel(ui, pal, "start-menu-list", list_height, |ui| for (route, title, folder) in rows {
                    ui.push_id(&route, |ui| ui.horizontal(|ui| {
                        let indent = ((route.len() - 1) as f32 * 16.0).min(ui.available_width() / 3.0);
                        ui.add_space(indent);
                        let label = if folder { format!("▾ {title}") } else { title };
                        let response = ui.add(Button::selectable(self.selected == route, "")
                            .left_text(label).truncate().sense(Sense::click_and_drag())
                            .min_size(vec2(ui.available_width(), ui.spacing().interact_size.y)));
                        response.dnd_set_drag_payload(DraggedRow(route.clone()));
                        if let Some(from) = response.dnd_hover_payload::<DraggedRow>() && !route.starts_with(&from.0) {
                            let y = ui.input(|input| input.pointer.interact_pos()).map_or(response.rect.center().y, |p| p.y);
                            let mut parent = route.clone();
                            let index = parent.pop().unwrap();
                            let into = folder && (y - response.rect.center().y).abs() < response.rect.height() * 0.25;
                            let stroke = egui::Stroke::new(1.0, pal.accent);
                            if into {
                                ui.painter().rect_stroke(response.rect, 2.0, stroke, egui::StrokeKind::Inside);
                            } else {
                                let edge = if y > response.rect.center().y { response.rect.bottom() } else { response.rect.top() };
                                ui.painter().hline(response.rect.x_range(), edge, stroke);
                            }
                            if response.dnd_release_payload::<DraggedRow>().is_some() {
                                drop = Some((from.0.clone(), if into { route.clone() } else { parent },
                                    if into { usize::MAX } else { index + usize::from(y > response.rect.center().y) }));
                            }
                        }
                        if response.clicked() || response.has_focus() && ui.input(|input| input.key_pressed(Key::Space)) {
                            self.selected.clone_from(&route);
                            self.choose_command = false;
                            self.recording_shortcut = false;
                        }
                        can_move_from_keyboard |= response.has_focus() && self.selected == route;
                        ids.push((route.clone(), response.id));
                    }));
                });
            });
            if let Some((from, parent, index)) = drop { self.move_to(&from, parent, index); }
            if can_move_from_keyboard {
                let (up, down) = ui.input_mut(|input| (
                    input.consume_key(Modifiers::SHIFT, Key::ArrowUp), input.consume_key(Modifiers::SHIFT, Key::ArrowDown),
                ));
                if up { self.move_selected(false); }
                if down { self.move_selected(true); }
                if (up || down) && let Some((_, id)) = ids.iter().find(|(route, _)| route == &self.selected) {
                    ui.memory_mut(|memory| memory.request_focus(*id));
                }
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Add item").clicked() { self.add(Entry::Run("New item".into(), BarButton::default(), String::new())); }
                if ui.button("Add submenu").clicked() { self.add(Entry::Folder("New submenu".into(), Vec::new())); }
                if ui.button("Add separator").clicked() { self.add(Entry::Separator); }
                if ui.add_enabled(!self.selected.is_empty(), Button::new("Delete item")).clicked() { self.delete(); }
                let (up, down) = self.selected.split_last().and_then(|(&index, parent)| {
                    super::children_at(&self.entries, parent).map(|items| (index > 0, index + 1 < items.len()))
                }).unwrap_or_default();
                if ui.add_enabled(up, Button::new("Move up")).clicked() { self.move_selected(false); }
                if ui.add_enabled(down, Button::new("Move down")).clicked() { self.move_selected(true); }
            });
            ui.add_space(8.0);
            self.fields(ui, pal, profile);
            if self.help {
                ui.separator();
                ui.label("Drag near the middle of a submenu to move an item into it. Use Shift+Up or Shift+Down to reorder with the keyboard.");
                ui.label("Use & before a letter for a menu mnemonic, or && for a literal ampersand.");
                ui.label("%P inserts the source path, %N the current filename, %T the target path, and %% a percent sign. Start parameters with ? to review them before running.");
                ui.label("Use %{cwd} for the launch directory or %{wsl-cwd} for the wsl.exe directory and distribution. Enter either placeholder as a separate argument without quotes.");
                ui.label("Leave Start path empty to use the active panel. For a cd command, Start path changes the other panel.");
            }
            if !self.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &self.error); }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Restore missing defaults").clicked() {
                    let mut missing = defaults();
                    missing.retain(|entry| match entry {
                        Entry::Run(title, button, _) => !super::same_default(&self.entries, title, button),
                        _ => false,
                    });
                    let had_selection = !self.selected.is_empty();
                    let count = missing.len();
                    missing.append(&mut self.entries);
                    self.entries = missing;
                    if had_selection { self.selected[0] += count; }
                    else if count > 0 { self.selected = vec![0]; }
                }
                ui.toggle_value(&mut self.help, "Help");
                edit = ui.button("Edit usercmd.ini...").clicked();
            });
        });
        if edit { Some(2) } else { crate::dialogs::buttons(ui, &["OK", "Cancel"], None) }
    }

    fn fields(&mut self, ui: &mut Ui, pal: &Palette, profile: &Path) {
        let Some((&index, parent)) = self.selected.split_last() else { return };
        let Some(entry) = children_mut(&mut self.entries, parent).and_then(|items| items.get_mut(index)) else { return };
        let form = PropertiesLayout::new(ui);
        if let Entry::Folder(title, _) = entry {
            form.field(ui, "Title", title, "", &[]);
            return;
        }
        let Entry::Run(title, button, key) = entry else { return };
        if self.recording_shortcut {
            let pressed = ui.input_mut(|input| {
                let index = input.events.iter().position(|event| matches!(event, egui::Event::Key { pressed: true, repeat: false, .. }))?;
                let event = input.events.remove(index);
                input.events.retain(|event| !matches!(event, egui::Event::Text(_)));
                Some(event)
            });
            if let Some(egui::Event::Key { key: pressed, modifiers, .. }) = pressed {
                if pressed != Key::Escape { *key = ShortcutKey::from_event(pressed, modifiers).name(); }
                self.recording_shortcut = false;
            }
        }
        form.field(ui, "Title", title, "", &[]);
        match form.field(ui, "Command", &mut button.cmd, "Program path or internal command", &["Choose...", "Browse..."]) {
            Some(0) => self.choose_command = !self.choose_command,
            Some(1) => match crate::win::file_dialog::pick(profile, false) {
                Ok(Some(path)) => button.cmd = format!("\"{}\"", path.display()),
                Ok(None) => {}
                Err(error) => self.error = error.to_string(),
            },
            _ => {}
        }
        form.field(ui, "Parameters", &mut button.params, "", &[]);
        form.field(ui, "Start path", &mut button.path, "Active panel folder", &[]);
        let record = if self.recording_shortcut { "Press a shortcut" } else { "Record shortcut" };
        if form.field(ui, "Shortcut key", key, "Ctrl+Shift+K", &[record]).is_some() {
            self.recording_shortcut = !self.recording_shortcut;
        }
        if form.field(ui, "Icon", &mut button.icon, "Automatic or file,index", &["Browse..."]).is_some() {
            match crate::win::file_dialog::pick(profile, false) {
                Ok(Some(path)) => button.icon = path.to_string_lossy().into_owned(),
                Ok(None) => {}
                Err(error) => self.error = error.to_string(),
            }
        }
        form.row(ui, "Run window", |ui, _| {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut button.iconic, 0, "Normal");
                ui.radio_value(&mut button.iconic, 1, "Minimized");
                ui.radio_value(&mut button.iconic, -1, "Maximized");
            });
        });
        if is_wsl(button) && !self.wsl_available {
            ui.weak("Windows Subsystem for Linux is unavailable on this computer.");
        }
        if self.choose_command {
            ui.add(crate::text_edit::field(&mut self.search, ui.available_width()).hint_text("Find an internal or user command"));
            let query = self.search.trim().to_ascii_lowercase();
            let mut chosen = None;
            crate::dialogs::scroll_panel(ui, pal, "start-command-picker", 148.0, |ui| {
                for (name, description) in crate::navigation::matches(ui, "start", &self.search).map(|command| (command.name, command.help))
                    .chain(self.user_commands.iter().filter(|name| name.to_ascii_lowercase().contains(&query) || "user command".contains(&query))
                        .map(|name| (name.as_str(), "User command"))) {
                    if ui.selectable_label(button.cmd == name, format!("{name} — {description}")).clicked() {
                        chosen = Some(name.to_owned());
                    }
                }
            });
            if let Some(command) = chosen {
                button.cmd = command;
                self.choose_command = false;
            }
        }
    }

    fn add(&mut self, entry: Entry) {
        let mut route = self.selected.clone();
        if matches!(super::entry_at(&self.entries, &route), Some(Entry::Folder(..))) && route.len() < MAX_DEPTH {
            let children = children_mut(&mut self.entries, &route).unwrap();
            route.push(children.len());
            children.push(entry);
        } else {
            let index = route.pop().map(|index| index + 1);
            let items = children_mut(&mut self.entries, &route).unwrap();
            let index = index.unwrap_or(items.len());
            items.insert(index, entry);
            route.push(index);
        }
        self.selected = route;
        self.choose_command = false;
        self.recording_shortcut = false;
    }

    fn delete(&mut self) {
        let Some(index) = self.selected.pop() else { return };
        let items = children_mut(&mut self.entries, &self.selected).unwrap();
        items.remove(index);
        if !items.is_empty() { self.selected.push(index.min(items.len() - 1)); }
        self.choose_command = false;
        self.recording_shortcut = false;
    }

    fn move_selected(&mut self, down: bool) {
        let Some((&index, parent)) = self.selected.split_last() else { return };
        let items = children_mut(&mut self.entries, parent).unwrap();
        let to = if down { Some(index + 1).filter(|&next| next < items.len()) } else { index.checked_sub(1) };
        if let Some(to) = to {
            items.swap(index, to);
            *self.selected.last_mut().unwrap() = to;
        }
    }

    fn move_to(&mut self, from: &[usize], mut parent: Vec<usize>, mut to: usize) {
        let Some((&index, old_parent)) = from.split_last() else { return };
        if parent.starts_with(from) { return; }
        let Some(entry) = super::entry_at(&self.entries, from) else { return };
        if parent.len() + entry_depth(entry) > MAX_DEPTH { return; }
        if parent == old_parent && to > index { to -= 1; }
        if parent.starts_with(old_parent) && let Some(part) = parent.get_mut(old_parent.len()) && *part > index { *part -= 1; }
        let entry = children_mut(&mut self.entries, old_parent).unwrap().remove(index);
        let items = children_mut(&mut self.entries, &parent).unwrap();
        let to = to.min(items.len());
        items.insert(to, entry);
        parent.push(to);
        self.selected = parent;
        self.choose_command = false;
        self.recording_shortcut = false;
    }
}

#[derive(Clone)]
struct DraggedRow(Vec<usize>);

struct PropertiesLayout {
    label_width: f32,
}

impl PropertiesLayout {
    fn new(ui: &Ui) -> Self {
        let labels = ["Title", "Command", "Parameters", "Start path", "Shortcut key", "Icon", "Run window"];
        let label_width = labels.into_iter().map(|label| text_width(ui, label, TextStyle::Body)).fold(0.0, f32::max).ceil() + 8.0;
        Self { label_width }
    }

    fn row<R>(&self, ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui, egui::Id) -> R) -> R {
        if ui.available_width() >= self.label_width + 248.0 {
            ui.horizontal_top(|ui| {
                let caption = ui.allocate_ui_with_layout(vec2(self.label_width, ui.spacing().interact_size.y),
                    Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(self.label_width);
                        ui.label(label)
                    }).inner;
                ui.vertical(|ui| add(ui, caption.id)).inner
            }).inner
        } else {
            let caption = ui.label(label);
            add(ui, caption.id)
        }
    }

    fn field(&self, ui: &mut Ui, label: &'static str, text: &mut String, hint: &'static str, actions: &[&str]) -> Option<usize> {
        self.row(ui, label, |ui, caption| {
            let render_field = |ui: &mut Ui, text: &mut String, width: f32| {
                ui.add_sized([width, ui.spacing().interact_size.y], crate::text_edit::field(text, f32::INFINITY)
                    .id(egui::Id::unique(("start-menu-field", label))).hint_text(hint)).labelled_by(caption);
            };
            let width = ui.available_width();
            if actions.is_empty() {
                render_field(ui, text, width);
                return None;
            }
            let action_width = |ui: &Ui, action: &str| (text_width(ui, action, TextStyle::Button) + 2.0 * ui.spacing().button_padding.x + 4.0)
                .ceil().max(ui.spacing().interact_size.x);
            let reserved = actions.iter().map(|action| action_width(ui, action) + ui.spacing().item_spacing.x).sum::<f32>();
            let buttons = |ui: &mut Ui| {
                let mut clicked = None;
                for (index, label) in actions.iter().enumerate() {
                    let size = vec2(action_width(ui, label), ui.spacing().interact_size.y);
                    if ui.add(Button::new(*label).min_size(size)).clicked() { clicked = Some(index); }
                }
                clicked
            };
            if width - reserved >= 200.0 {
                ui.horizontal(|ui| {
                    render_field(ui, text, width - reserved);
                    buttons(ui)
                }).inner
            } else {
                render_field(ui, text, width);
                ui.horizontal_wrapped(buttons).inner
            }
        })
    }
}

fn text_width(ui: &Ui, text: &str, style: TextStyle) -> f32 {
    ui.painter().layout_no_wrap(text.into(), style.resolve(ui.style()), ui.visuals().text_color()).size().x
}

fn children_mut<'a>(entries: &'a mut Vec<Entry>, route: &[usize]) -> Option<&'a mut Vec<Entry>> {
    let Some((&index, rest)) = route.split_first() else { return Some(entries); };
    let Entry::Folder(_, children) = entries.get_mut(index)? else { return None };
    children_mut(children, rest)
}

fn entry_depth(entry: &Entry) -> usize {
    if let Entry::Folder(_, children) = entry { 1 + children.iter().map(entry_depth).max().unwrap_or(0) } else { 1 }
}

fn validate(entries: &[Entry], configured: &[Shortcut]) -> io::Result<()> {
    let mut keys = Vec::new();
    let mut rows = 0;
    let mut result = Ok(());
    visit(entries, &mut Vec::new(), &mut |route, entry| {
        rows += if matches!(entry, Entry::Folder(..)) { 2 } else { 1 };
        if result.is_err() { return; }
        let title = entry.title().trim();
        let error = if rows > MAX_ROWS || route.len() > MAX_DEPTH {
            Some("The Start menu has too many items or levels of submenus.".into())
        } else if title.is_empty() || title.starts_with('-') || title.contains(['\n', '\r', '\0']) {
            Some("Enter a title that is not empty and does not start with a hyphen.".into())
        } else if let Entry::Run(_, button, key) = entry {
            validate_command(title, button, key, &mut keys, configured)
        } else { None };
        if let Some(error) = error { result = Err(io::Error::other(error)); }
    });
    result
}

fn validate_command(title: &str, button: &BarButton, key: &str, keys: &mut Vec<ShortcutKey>, configured: &[Shortcut]) -> Option<String> {
    if button.cmd.trim().is_empty() || [button.cmd.as_str(), &button.params, &button.path, &button.icon, key]
        .iter().any(|field| field.contains(['\r', '\n', '\0'])) {
        return Some(format!("Enter a command and single-line fields for \"{title}\"."));
    }
    if key.trim().is_empty() || key.trim() == "0" { return None; }
    let Some(key) = parse_key(key) else { return Some(format!("Enter a valid shortcut for \"{title}\", such as Ctrl+Shift+K.")); };
    if key == ShortcutKey::from_event(Key::Escape, Modifiers::NONE) || key == ShortcutKey::from_event(Key::F10, Modifiers::NONE) {
        return Some(format!("{} is reserved for menu navigation.", key.name()));
    }
    if keys.contains(&key) || shortcuts::is_assigned(configured, key) {
        return Some(format!("{} is already assigned. Choose another shortcut or clear the existing assignment.", key.name()));
    }
    keys.push(key);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_moves_subtrees_and_keeps_launch_options_on_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usercmd.ini");
        std::fs::write(&path, "[user]\nMCommanderStartMenu=1\n").unwrap();
        let mut editor = Editor::open(&path).unwrap();
        editor.add(Entry::Folder("Tools".into(), Vec::new()));
        let command = BarButton { cmd: "notepad.exe".into(), params: "? %P%N".into(),
            path: r"C:\Tools".into(), icon: "shell32.dll,1".into(), iconic: -1, ..Default::default() };
        editor.add(Entry::Run("Edit".into(), command.clone(), "Ctrl+Shift+K".into()));
        editor.selected.clear();
        editor.add(Entry::Folder("Utilities".into(), Vec::new()));
        editor.move_to(&[0], vec![1], 0);
        assert_eq!(editor.selected, [0, 0]);
        editor.move_to(&[0], vec![0, 0], 0);
        assert_eq!(editor.selected, [0, 0]);
        editor.add(Entry::Separator);
        editor.move_selected(false);
        assert_eq!(editor.selected, [0, 0, 0]);
        editor.save(&path, &[]).unwrap();
        let reopened = Editor::open(&path).unwrap();
        assert!(matches!(super::super::entry_at(&reopened.entries, &[0, 0, 0]), Some(Entry::Separator)));
        assert_eq!(super::super::entry_at(&reopened.entries, &[0, 0, 1]),
            Some(&Entry::Run("Edit".into(), command, "Ctrl+Shift+K".into())));
    }

    #[test]
    fn editor_rejects_duplicate_and_overridden_shortcuts_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usercmd.ini");
        let original = b"[user]\nMCommanderStartMenu=1\n";
        std::fs::write(&path, original).unwrap();
        let mut editor = Editor::open(&path).unwrap();
        for label in ["First", "Second"] {
            editor.add(Entry::Run(label.into(), BarButton::command("cm_SrcShort"), "Ctrl+Shift+K".into()));
        }
        assert!(editor.save(&path, &[]).is_err());
        editor.delete();
        let configured = shortcuts::read(&Ini::parse("[Shortcuts]\nCtrl+Shift+K=cm_RereadSource\n"));
        assert!(editor.save(&path, &configured).is_err());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }
}
