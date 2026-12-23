use crate::{app::{App, PopupItem}, buttonbar::{Action, BarButton, Step}, commands::Cmd, ini::Ini};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuEntry {
    Run(String, BarButton),
    Folder(String, Vec<MenuEntry>),
    Separator,
}

pub(crate) fn aliases(ini: &Ini) -> Vec<(String, String)> {
    ini.section("Alias").into_iter().flat_map(|section| &section.entries)
        .filter(|(name, command)| !name.is_empty() && !name.contains(char::is_whitespace) && !command.trim().is_empty())
        .map(|(name, command)| (name.clone(), command.clone())).collect()
}

fn button(lookup: impl Fn(&str) -> Option<String>) -> BarButton {
    BarButton {
        cmd: lookup("cmd").unwrap_or_default(),
        params: lookup("param").unwrap_or_default(),
        path: lookup("path").unwrap_or_default(),
        icon: lookup("button").unwrap_or_default(),
        tip: lookup("menu").unwrap_or_default(),
        iconic: lookup("iconic").and_then(|v| v.parse().ok()).unwrap_or_default(),
    }
}

pub(crate) fn start_menu(ini: &Ini) -> Vec<MenuEntry> {
    let mut branch = vec![(String::new(), Vec::new())];
    for i in 1..=999 {
        let Some(label) = ini.get("user", &format!("menu{i}")) else { break };
        match label {
            "-" => branch.last_mut().unwrap().1.push(MenuEntry::Separator),
            "--" if branch.len() > 1 => close_folder(&mut branch),
            "--" => {}
            label if label.starts_with('-') => {
                if branch.len() < 32 {
                    branch.push((label[1..].trim().to_owned(), Vec::new()));
                }
            }
            label => {
                let button = button(|k| ini.get("user", &format!("{k}{i}")).map(str::to_owned));
                if !button.cmd.trim().is_empty() {
                    branch.last_mut().unwrap().1.push(MenuEntry::Run(label.to_owned(), button));
                }
            }
        }
    }
    while branch.len() > 1 { close_folder(&mut branch); }
    branch.pop().unwrap().1
}

fn close_folder(stack: &mut Vec<(String, Vec<MenuEntry>)>) {
    let (label, children) = stack.pop().unwrap();
    stack.last_mut().unwrap().1.push(MenuEntry::Folder(label, children));
}

pub(crate) fn popup_entries(entries: Vec<MenuEntry>) -> Vec<PopupItem> {
    entries.into_iter().map(|entry| match entry {
        MenuEntry::Run(label, button) => PopupItem::new(label, "", Cmd::RunButton { button: Box::new(button), dropped: Vec::new() }),
        MenuEntry::Folder(label, items) => PopupItem::new(label, "›", Cmd::StartSubmenu(items)),
        MenuEntry::Separator => PopupItem::separator(),
    }).collect()
}

fn validate(ini: &Ini, name: &str, ancestors: &mut Vec<String>) -> Result<BarButton, String> {
    if ancestors.len() >= 32 || ancestors.iter().any(|entry| entry.eq_ignore_ascii_case(name)) {
        return Err(format!("User command cycle or excessive nesting: {name}"));
    }
    let section = ini.section(name).ok_or_else(|| format!("Unknown user command: {name}"))?;
    let button = button(|key| section.get(key).map(str::to_owned));
    if button.cmd.trim().is_empty() {
        return Err(format!("User command has no action: {name}"));
    }
    ancestors.push(name.to_owned());
    if let Action::Internal(steps) = button.action() {
        for step in steps {
            match step {
                Step::Cmd(Cmd::UserCommand { name, .. }) => { validate(ini, &name, ancestors)?; }
                Step::Unknown(name) => return Err(format!("Unknown command: {name}")),
                _ => {}
            }
        }
    }
    ancestors.pop();
    Ok(button)
}

impl App {
    pub(crate) fn user_command_file(&self) -> PathBuf {
        self.cfg.file.with_file_name("usercmd.ini")
    }

    pub(crate) fn user_menu(&self) -> Vec<MenuEntry> {
        Ini::load_tc(&self.user_command_file()).map(|ini| start_menu(&ini)).unwrap_or_default()
    }

    pub(crate) fn run_user_command(&mut self, ctx: &egui::Context, name: &str, params: &str, dropped: Vec<PathBuf>) {
        self.run_user_command_with_alias(ctx, name, params, dropped, None);
    }

    pub(crate) fn run_user_command_with_alias(&mut self, ctx: &egui::Context, name: &str, params: &str, dropped: Vec<PathBuf>, alias: Option<&str>) {
        match Ini::load_tc(&self.user_command_file()).map_err(|e| e.to_string()).and_then(|ini| validate(&ini, name, &mut Vec::new())) {
            Ok(mut command) => {
                if !params.is_empty() {
                    command.params = params.into();
                }
                self.run_button_with_alias(ctx, command, dropped, alias);
            }
            Err(error) => self.error(error),
        }
    }

    pub(crate) fn edit_user_commands(&mut self) {
        let path = self.user_command_file();
        let create = || -> std::io::Result<()> {
            use std::io::Write;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            match std::fs::File::create_new(&path) {
                Ok(mut file) => file.write_all(b"; Put a command in an [em_name] section with cmd, param and path.\r\n; In [user], menu1 is the label and cmd1 is the command.\r\n; Set a label to - for a separator, -Title for a submenu and -- to close it.\r\n[user]\r\n"),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(e),
            }
        };
        let result = create().map_err(|e| e.to_string()).and_then(|()| {
            let editor = if self.cfg.editor.is_empty() { "notepad.exe" } else { &self.cfg.editor };
            crate::win::spawn_detached(editor, &format!("\"{}\"", path.display()), path.parent())
                .map_err(|e| e.to_string())
        });
        if let Err(e) = result { self.error(e); }
    }

    pub(crate) fn import_user_commands(&mut self, source: &Path, profile: &Ini) {
        let target = self.user_command_file();
        let mut local = Ini::load_tc(&target).unwrap_or_default();
        if local.section("user").is_none() && let Some(section) = profile.section("user") {
            local.sections.push(section.clone());
        }
        if let Ok(other) = Ini::load_tc(&source.with_file_name("usercmd.ini")) {
            for section in other.sections {
                if section.name.to_ascii_lowercase().starts_with("em_") && local.section(&section.name).is_none() {
                    local.sections.push(section);
                }
            }
        }
        if !local.sections.is_empty() && let Err(e) = local.save(&target) {
            self.toast(format!("Could not import user commands: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_menu_reads_submenus_and_user_command_graph_detects_cycles() {
        let ini = Ini::parse("[user]\nmenu1=-Tools\nmenu2=Open file\ncmd2=em_open\nmenu3=-\nmenu4=--\n[em_open]\ncmd=notepad.exe\nparam=%P%N\n[em_a]\ncmd=cm_SelectAll,em_b\n[em_b]\ncmd=em_A\n");
        let menu = start_menu(&ini);
        assert!(matches!(&menu[..], [MenuEntry::Folder(label, items)] if label == "Tools"
            && matches!(&items[..], [MenuEntry::Run(_, run), MenuEntry::Separator] if run.cmd == "em_open")));
        assert_eq!(validate(&ini, "EM_OPEN", &mut vec![]).unwrap().params, "%P%N");
        assert!(validate(&ini, "em_a", &mut vec![]).unwrap_err().contains("cycle"));
    }
}
