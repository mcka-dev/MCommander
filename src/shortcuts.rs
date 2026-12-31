use crate::{buttonbar::BarButton, commands::Cmd, ini::Ini};
use egui::{Key, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutKey {
    key: Key,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

impl ShortcutKey {
    pub fn from_event(key: Key, mods: Modifiers) -> Self {
        Self { key, ctrl: mods.ctrl, shift: mods.shift, alt: mods.alt }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_uppercase();
        let mut parts = value.split('+').peekable();
        let mut mods = Modifiers::NONE;
        let key = loop {
            let part = parts.next()?.trim();
            if parts.peek().is_none() {
                if part == "," { break Key::Comma; }
                break Key::ALL.iter().copied().find(|k| k.name().eq_ignore_ascii_case(part))?;
            }
            match part {
                "CTRL" => mods.ctrl = true,
                "ALT" => mods.alt = true,
                "SHIFT" => mods.shift = true,
                short if !short.is_empty() && short.chars().all(|c| matches!(c, 'A' | 'C' | 'S')) => {
                    mods.ctrl |= short.contains('C');
                    mods.shift |= short.contains('S');
                    mods.alt |= short.contains('A');
                }
                _ => return None,
            }
        };
        Some(Self::from_event(key, mods))
    }

    pub(crate) fn name(self) -> String {
        format!("{}{}{}{}", if self.ctrl { "Ctrl+" } else { "" }, if self.alt { "Alt+" } else { "" },
            if self.shift { "Shift+" } else { "" }, if self.key == Key::Comma { "," } else { self.key.name() })
    }
}

pub(crate) fn is_assigned(shortcuts: &[Shortcut], key: ShortcutKey) -> bool {
    shortcuts.iter().any(|shortcut| shortcut.key == key)
}

#[derive(Clone, Debug)]
pub(crate) struct Shortcut {
    key: ShortcutKey,
    command: String,
    params: String,
}

pub(crate) fn read(ini: &Ini) -> Vec<Shortcut> {
    ini.section("Shortcuts").into_iter().flat_map(|section| &section.entries).filter_map(|(name, cmd)| {
        Some(Shortcut {
            key: ShortcutKey::parse(name)?,
            command: cmd.clone(),
            params: ini.get_or("Shortcuts", &format!("{name}_params"), "").into(),
        })
    }).collect()
}

pub(crate) fn write(ini: &mut Ini, shortcuts: &[Shortcut]) {
    for shortcut in shortcuts {
        let name = shortcut.key.name();
        ini.set("Shortcuts", &name, &shortcut.command);
        if !shortcut.params.is_empty() {
            ini.set("Shortcuts", &format!("{name}_params"), &shortcut.params);
        }
    }
}

pub(crate) fn owns_key(name: &str) -> bool {
    ShortcutKey::parse(name).is_some() || name.strip_suffix("_params").and_then(ShortcutKey::parse).is_some()
}

pub(crate) fn imports_key(ini: &Ini, name: &str) -> bool {
    ShortcutKey::parse(name).is_some() || name.to_ascii_lowercase().strip_suffix("_params")
        .is_some_and(|base| ShortcutKey::parse(base).is_some() && ini.get("Shortcuts", base).is_some())
}

pub(crate) fn binding(shortcuts: &[Shortcut], key: Key, mods: Modifiers) -> Option<Cmd> {
    let key = ShortcutKey::from_event(key, mods);
    shortcuts.iter().rev().find(|sc| sc.key == key).map(|sc| {
        if sc.params.is_empty() && let Some(entry) = crate::commands::tc_command(&sc.command) {
            return entry.cmd.clone();
        }
        Cmd::RunButton {
            button: Box::new(BarButton { cmd: sc.command.clone(), params: sc.params.clone(), ..Default::default() }),
            dropped: Vec::new(),
        }
    })
}

pub(crate) fn assigned(shortcuts: &[Shortcut]) -> impl Iterator<Item = (&'static Cmd, ShortcutKey)> + '_ {
    shortcuts.iter().rev().filter(|s| s.params.is_empty()).filter_map(|s| {
        crate::commands::tc_command(&s.command).map(|c| (&c.cmd, s.key))
    })
}

pub(crate) fn effective(app: &crate::app::App, cmd: &Cmd, fallback: &str) -> String {
    if let Some((_, key)) = assigned(&app.cfg.shortcuts).find(|(bound, _)| *bound == cmd) {
        return key.name();
    }
    unshadowed(app, cmd, fallback)
}

pub(crate) fn unshadowed(app: &crate::app::App, cmd: &Cmd, fallback: &str) -> String {
    if fallback.is_empty() { return String::new(); }
    if let Some(key) = ShortcutKey::parse(fallback) {
        let mods = Modifiers { ctrl: key.ctrl, shift: key.shift, alt: key.alt, ..Modifiers::NONE };
        if app.panel_shortcut(key.key, mods).is_some_and(|bound| &bound != cmd) { return String::new(); }
    }
    fallback.into()
}

const F2: ShortcutKey = ShortcutKey { key: Key::F2, ctrl: false, shift: false, alt: false };

const F2_PRESETS: [(&str, Cmd, Option<&str>); 3] = [
    ("Rename in place", Cmd::RenameSelected, None),
    ("Open user menu (Start)", Cmd::OpenStartMenu, Some("cm_OpenStartMenu")),
    ("Reread active panel", Cmd::Reread, Some("cm_RereadSource")),
];

pub(crate) struct Editor {
    pub pending: Vec<Shortcut>,
    key: String,
    command: String,
    params: String,
    message: String,
}

impl Editor {
    pub(crate) fn select_command(&mut self, command: &str) { self.command = command.into(); }
    pub fn new(pending: Vec<Shortcut>) -> Self {
        Self { pending, key: String::new(), command: String::new(), params: String::new(), message: String::new() }
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, pal: &crate::theme::Palette) -> Option<usize> {
        let current = binding(&self.pending, Key::F2, Modifiers::NONE).unwrap_or(Cmd::RenameSelected);
        let selected = F2_PRESETS.iter().find(|(_, action, _)| *action == current)
            .map_or("Custom assignment", |(label, _, _)| *label);
        ui.horizontal(|ui| {
            ui.label("F2 in file panels");
            egui::ComboBox::from_id_salt("f2-action")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (label, action, command) in F2_PRESETS {
                        if ui.selectable_label(current == action, label).clicked() {
                            self.pending.retain(|shortcut| shortcut.key != F2);
                            if let Some(command) = command {
                                self.pending.push(Shortcut { key: F2, command: command.into(), params: String::new() });
                            }
                            self.message.clear();
                        }
                    }
                });
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Shortcut");
            ui.add(crate::text_edit::field(&mut self.key, 122.0).hint_text("Ctrl+Shift+K"));
            ui.label("Command");
            ui.add(crate::text_edit::field(&mut self.command, 240.0).hint_text("Command name or number"));
        });
        if !self.command.trim().is_empty() && crate::commands::tc_command(&self.command).is_none() {
            ui.horizontal_wrapped(|ui| {
                for cmd in crate::navigation::matches(ui, "shortcut", &self.command).take(8) {
                    if ui.small_button(cmd.name).clicked() {
                        self.command = cmd.name.to_owned();
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("Parameters");
            ui.add(crate::text_edit::field(&mut self.params, 240.0));
        });
        ui.horizontal(|ui| {
            if ui.button("Assign").clicked() {
                self.assign();
            }
            if ui.button("Restore default").clicked() && let Some(key) = ShortcutKey::parse(&self.key) {
                self.pending.retain(|shortcut| shortcut.key != key);
                self.message = "Restored the default action.".into();
            }
            if !self.message.is_empty() { ui.label(&self.message); }
        });
        crate::dialogs::scroll_panel(ui, pal, "shortcut-bindings", 220.0, |ui| {
            for shortcut in &self.pending {
                if ui.selectable_label(self.key == shortcut.key.name(), format!("{}    {}", shortcut.key.name(), shortcut.command)).clicked() {
                    self.key = shortcut.key.name();
                    self.command.clone_from(&shortcut.command);
                    self.params.clone_from(&shortcut.params);
                }
            }
        });
        crate::dialogs::buttons(ui, &["OK", "Cancel"], None)
    }

    fn assign(&mut self) {
        let Some(key) = ShortcutKey::parse(&self.key) else {
            self.message = "Enter a shortcut such as Ctrl+Shift+K.".into();
            return;
        };
        let command = self.command.trim().to_owned();
        if crate::commands::tc_command(&command).is_none() && !command.to_ascii_lowercase().starts_with("em_") {
            self.message = "Choose an internal or user command.".into();
            return;
        }
        let replacement = Shortcut { key, command, params: self.params.clone() };
        if let Some(entry) = self.pending.iter_mut().find(|shortcut| shortcut.key == key) {
            *entry = replacement;
            self.message = "Replaced the existing assignment.".into();
        } else {
            self.pending.push(replacement);
            self.message = "Assigned. The file panel uses this action for the shortcut.".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_import_assign_conflict_and_round_trip() {
        let ini = Ini::parse("[Shortcuts]\nCS+F2=cm_Copy\n");
        let mut editor = Editor::new(read(&ini));
        editor.key = "Ctrl+Shift+F2".into();
        editor.command = "cm_RereadSource".into();
        editor.assign();
        assert_eq!(editor.pending.len(), 1);
        let mut ini = Ini::default();
        write(&mut ini, &editor.pending);
        assert_eq!(binding(&read(&ini), Key::F2, Modifiers { ctrl: true, shift: true, ..Modifiers::NONE }), Some(Cmd::Reread));
        assert_eq!(binding(&read(&ini), Key::F2, Modifiers::CTRL), None);
    }
}
