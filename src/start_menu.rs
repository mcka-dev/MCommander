use crate::{app::PopupItem, buttonbar::BarButton, commands::Cmd, ini::Ini, params::{WORKING_DIR, WSL_WORKING_DIR}, shortcuts::ShortcutKey};
use std::{io::{self, Write}, path::Path};

mod editor;
pub(crate) use editor::Editor;

const MAX_ROWS: usize = 999;
const MAX_DEPTH: usize = 31;
const DEFAULTS_APPLIED: &str = "MCommanderStartMenu";
const MENU_VERSION: u32 = 2;
const WSL_TITLE: &str = "Windows Subsystem for Linux";
const EXPLORER_TITLE: &str = "Explorer Here";
const WSL_PROGRAM: &str = r"%SystemRoot%\System32\wsl.exe";
const EXPLORER_PROGRAM: &str = r"%SystemRoot%\explorer.exe";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    Run(String, BarButton, String),
    Folder(String, Vec<Entry>),
    Separator,
}

impl Entry {
    fn title(&self) -> &str {
        match self {
            Self::Run(title, ..) | Self::Folder(title, _) => title,
            Self::Separator => "Separator",
        }
    }
}

fn defaults() -> Vec<Entry> {
    [
        ("Command Prompt", "cmd.exe", ""),
        ("PowerShell", "powershell.exe", ""),
        (WSL_TITLE, WSL_PROGRAM, WSL_WORKING_DIR),
        ("Visual Studio Code Here", "code", "."),
        (EXPLORER_TITLE, EXPLORER_PROGRAM, WORKING_DIR),
        ("Notepad", "notepad.exe", ""),
    ].into_iter().map(|(title, cmd, params)| {
        Entry::Run(title.into(), BarButton { params: params.into(), ..BarButton::command(cmd) }, String::new())
    }).collect()
}

fn same_default(entries: &[Entry], title: &str, action: &BarButton) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Run(name, button, _) => plain_title(name).eq_ignore_ascii_case(title) || (
            button.cmd.trim_matches('"').eq_ignore_ascii_case(&action.cmd)
                && button.params == action.params && button.path == action.path
        ),
        Entry::Folder(_, children) => same_default(children, title, action),
        Entry::Separator => false,
    })
}

fn read_entries(ini: &Ini) -> Vec<Entry> {
    let mut branch = vec![(String::new(), Vec::new())];
    let Some(section) = ini.section("user") else { return defaults(); };
    let mut omitted_depth = 0;
    for (index, _, title) in section.indexed("menu", "").into_iter().take(MAX_ROWS) {
        match title {
            "--" if omitted_depth > 0 => omitted_depth -= 1,
            "--" if branch.len() > 1 => close_folder(&mut branch),
            "--" | "" => {}
            "-" => branch.last_mut().unwrap().1.push(Entry::Separator),
            title if title.starts_with('-') => {
                if branch.len() <= MAX_DEPTH && omitted_depth == 0 {
                    branch.push((title[1..].trim().to_owned(), Vec::new()));
                } else {
                    omitted_depth += 1;
                }
            }
            title => {
                let button = crate::user_commands::button(|key| {
                    if key == "menu" { return None; }
                    section.get(&format!("{key}{index}")).map(str::to_owned)
                });
                branch.last_mut().unwrap().1.push(Entry::Run(title.into(), button, section.get(&format!("key{index}")).unwrap_or_default().into()));
            }
        }
    }
    while branch.len() > 1 { close_folder(&mut branch); }
    let mut entries = branch.pop().unwrap().1;
    let version = section.get(DEFAULTS_APPLIED);
    if version.and_then(|number| number.parse::<u32>().ok()).unwrap_or(0) < MENU_VERSION {
        migrate_builtin_launchers(&mut entries);
    }
    if version.is_some() { return entries; }
    let mut merged = defaults();
    merged.retain(|entry| match entry {
        Entry::Run(title, button, _) => !same_default(&entries, title, button),
        _ => false,
    });
    merged.extend(entries);
    merged
}

fn migrate_builtin_launchers(entries: &mut [Entry]) {
    for entry in entries {
        match entry {
            Entry::Run(title, button, _) if button.params.is_empty() && button.path.is_empty() => {
                let title = plain_title(title);
                let (program, params) = if title.eq_ignore_ascii_case(WSL_TITLE) && button.cmd.eq_ignore_ascii_case("cm_OpenWsl") {
                    (WSL_PROGRAM, WSL_WORKING_DIR)
                } else if title.eq_ignore_ascii_case(EXPLORER_TITLE) && button.cmd.eq_ignore_ascii_case("cm_ExplorerHere") {
                    (EXPLORER_PROGRAM, WORKING_DIR)
                } else { continue };
                button.cmd = program.into();
                button.params = params.into();
            }
            Entry::Folder(_, entries) => migrate_builtin_launchers(entries),
            _ => {}
        }
    }
}

fn close_folder(stack: &mut Vec<(String, Vec<Entry>)>) {
    let (label, children) = stack.pop().unwrap();
    stack.last_mut().unwrap().1.push(Entry::Folder(label, children));
}

pub(crate) fn snapshot(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

pub(crate) fn decode(bytes: &[u8]) -> String {
    crate::ini::decode_tc_text(bytes, windows::Win32::Globalization::CP_ACP)
}

pub(crate) struct Menu {
    entries: Vec<Entry>,
    shortcuts: Vec<(ShortcutKey, Vec<usize>)>,
}

impl Menu {
    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        Ok(Self::new(read_entries(&Ini::parse(&decode(&snapshot(path)?)))))
    }

    pub(crate) fn new(entries: Vec<Entry>) -> Self {
        let mut shortcuts = Vec::new();
        visit(&entries, &mut Vec::new(), &mut |route, entry| {
            if let Entry::Run(_, _, key) = entry && let Some(key) = parse_key(key) {
                shortcuts.push((key, route.to_vec()));
            }
        });
        Self { entries, shortcuts }
    }

    pub(crate) fn standard() -> Self { Self::new(defaults()) }

    pub(crate) fn numbered_command(&self, number: usize) -> Option<Cmd> {
        fn find(entries: &[Entry], row: &mut usize) -> Option<Cmd> {
            for entry in entries {
                *row = row.checked_sub(1)?;
                if *row == 0 {
                    return match entry {
                        Entry::Run(_, button, _) if !button.cmd.trim().is_empty() => Some(run(button)),
                        _ => None,
                    };
                }
                if let Entry::Folder(_, children) = entry {
                    if let Some(command) = find(children, row) { return Some(command); }
                    *row = row.checked_sub(1)?;
                }
            }
            None
        }
        let mut row = number;
        find(&self.entries, &mut row)
    }

    pub(crate) fn binding(&self, key: egui::Key, modifiers: egui::Modifiers) -> Option<Cmd> {
        let key = ShortcutKey::from_event(key, modifiers);
        let (_, route) = self.shortcuts.iter().find(|(assigned, _)| *assigned == key)?;
        let Entry::Run(_, button, _) = entry_at(&self.entries, route)? else { return None };
        (!button.cmd.trim().is_empty() && (!is_wsl(button) || crate::win::wsl::launcher().is_some())).then(|| run(button))
    }

    pub(crate) fn popup(&self, route: &[usize]) -> Vec<PopupItem> {
        let Some(entries) = children_at(&self.entries, route) else { return Vec::new() };
        let mut items = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            match entry {
                Entry::Run(title, button, key) => {
                    if button.cmd.trim().is_empty() || is_wsl(button) && crate::win::wsl::launcher().is_none() { continue; }
                    let label = crate::main_menu_file::Label::parse(title);
                    items.push(PopupItem { mnemonic: label.mnemonic,
                        ..PopupItem::new(label.text, parse_key(key).map(ShortcutKey::name).unwrap_or_default(), run(button)) });
                }
                Entry::Folder(title, _) => {
                    let mut path = route.to_vec();
                    path.push(index);
                    let label = crate::main_menu_file::Label::parse(title);
                    items.push(PopupItem { mnemonic: label.mnemonic, ..PopupItem::new(label.text, "›", Cmd::StartSubmenu(path)) });
                }
                Entry::Separator if items.last().is_some_and(|item| item.cmd.is_some()) => items.push(PopupItem::separator()),
                Entry::Separator => {}
            }
        }
        if items.last().is_some_and(|item| item.cmd.is_none()) { items.pop(); }
        items
    }

    pub(crate) fn mnemonic(&self, route: &[usize], key: char) -> Option<Cmd> {
        let entries = children_at(&self.entries, route)?;
        entries.iter().enumerate().find_map(|(index, entry)| {
            if mnemonic(entry.title()) != Some(key.to_ascii_lowercase()) { return None; }
            match entry {
                Entry::Run(_, button, _) if !button.cmd.trim().is_empty()
                    && (!is_wsl(button) || crate::win::wsl::launcher().is_some()) => Some(run(button)),
                Entry::Folder(..) => {
                    let mut path = route.to_vec();
                    path.push(index);
                    Some(Cmd::StartSubmenu(path))
                }
                _ => None,
            }
        })
    }
}

fn is_wsl(button: &BarButton) -> bool {
    if button.cmd.trim().eq_ignore_ascii_case("cm_OpenWsl") { return true; }
    if !button.params.split_whitespace().any(|arg| arg == WSL_WORKING_DIR) { return false; }
    let (program, _) = crate::app::split_program(button.cmd.trim().trim_start_matches('*').trim_start());
    Path::new(&program).file_name().is_some_and(|name| name.eq_ignore_ascii_case("wsl.exe") || name.eq_ignore_ascii_case("wsl"))
}

fn run(button: &BarButton) -> Cmd { Cmd::RunButton { button: Box::new(button.clone()), dropped: Vec::new() } }

fn plain_title(title: &str) -> String { crate::main_menu_file::Label::parse(title).text }
fn mnemonic(title: &str) -> Option<char> { crate::main_menu_file::Label::parse(title).mnemonic }

fn entry_at<'a>(entries: &'a [Entry], route: &[usize]) -> Option<&'a Entry> {
    let (&index, parent) = route.split_last()?;
    children_at(entries, parent)?.get(index)
}

fn children_at<'a>(entries: &'a [Entry], route: &[usize]) -> Option<&'a [Entry]> {
    let Some((&index, rest)) = route.split_first() else { return Some(entries); };
    let Entry::Folder(_, children) = entries.get(index)? else { return None };
    children_at(children, rest)
}

fn visit(entries: &[Entry], route: &mut Vec<usize>, f: &mut impl FnMut(&[usize], &Entry)) {
    for (index, entry) in entries.iter().enumerate() {
        route.push(index);
        f(route, entry);
        if let Entry::Folder(_, children) = entry { visit(children, route, f); }
        route.pop();
    }
}

fn parse_key(value: &str) -> Option<ShortcutKey> {
    if let Ok(code) = value.trim().parse::<u16>() {
        let (vk, modifiers) = (code & 255, code >> 8);
        let name = match vk {
            0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            _ => return None,
        };
        return ShortcutKey::parse(&format!("{}{}{}{name}",
            if modifiers & 2 != 0 { "Ctrl+" } else { "" },
            if modifiers & 4 != 0 { "Alt+" } else { "" },
            if modifiers & 1 != 0 { "Shift+" } else { "" }));
    }
    ShortcutKey::parse(value)
}

fn write_rows(entries: &[Entry], ini: &mut Ini, index: &mut usize) {
    for entry in entries {
        let row = *index;
        *index += 1;
        match entry {
            Entry::Run(title, button, key) => {
                for (field, value) in [("menu", title.as_str()), ("cmd", &button.cmd), ("param", &button.params),
                    ("path", &button.path), ("button", &button.icon), ("key", key)] {
                    if !value.is_empty() { ini.set("user", &format!("{field}{row}"), value); }
                }
                if button.iconic != 0 { ini.set("user", &format!("iconic{row}"), button.iconic); }
            }
            Entry::Folder(title, children) => {
                ini.set("user", &format!("menu{row}"), format!("-{title}"));
                write_rows(children, ini, index);
                ini.set("user", &format!("menu{}", *index), "--");
                *index += 1;
            }
            Entry::Separator => ini.set("user", &format!("menu{row}"), "-"),
        }
    }
}

fn owned_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    key.eq_ignore_ascii_case(DEFAULTS_APPLIED) || ["menu", "cmd", "param", "path", "button", "iconic", "key"]
        .iter().any(|prefix| lower.strip_prefix(prefix).is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        }))
}

fn merge_rows(text: &str, entries: &[Entry]) -> String {
    let mut ini = Ini::default();
    ini.set("user", DEFAULTS_APPLIED, MENU_VERSION);
    let mut index = 1;
    write_rows(entries, &mut ini, &mut index);
    let rows = ini.to_string();
    let mut output = String::new();
    let (mut in_user, mut inserted) = (false, false);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|section| section.strip_suffix(']')) {
            in_user = section.trim().eq_ignore_ascii_case("user");
            if in_user && !inserted {
                output.push_str(&rows);
                inserted = true;
                continue;
            }
        }
        if !in_user || !trimmed.split_once('=').is_some_and(|(key, _)| owned_key(key.trim())) {
            output.push_str(line);
            output.push('\n');
        }
    }
    if !inserted { output.push_str(&rows); }
    output
}

fn save_rows(path: &Path, original: &[u8], entries: &[Entry]) -> io::Result<()> {
    save_snapshot(path, original, &merge_rows(&decode(original), entries))
}

pub(crate) fn save_snapshot(path: &Path, original: &[u8], text: &str) -> io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let (mut file, temp) = crate::archive::temp_output(dir)?;
    file.write_all(&[0xEF, 0xBB, 0xBF])?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    if snapshot(path)? != original {
        return Err(io::Error::other("The user commands file changed on disk. Reopen the editor or retry the import."));
    }
    crate::safe_output::replace(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_builtin_launchers_upgrade_to_system_programs_without_overwriting_custom_commands() {
        let legacy = Ini::parse(concat!(
            "[user]\nMCommanderStartMenu=1\nmenu1=-Tools\n",
            "menu2=Explorer Here\ncmd2=cm_ExplorerHere\nkey2=Ctrl+Shift+K\nbutton2=shell32.dll,1\n",
            "menu3=Windows Subsystem for Linux\ncmd3=cm_OpenWsl\nmenu4=--\n",
            "menu5=Explorer Here\ncmd5=cm_ExplorerHere\npath5=D:\\Custom\n",
        ));
        let entries = read_entries(&legacy);
        assert_eq!(entries.len(), 2);
        let Some(Entry::Run(_, explorer, key)) = entry_at(&entries, &[0, 0]) else { panic!("expected Explorer"); };
        assert_eq!((explorer.cmd.as_str(), explorer.params.as_str()), (EXPLORER_PROGRAM, WORKING_DIR));
        assert_eq!((explorer.icon.as_str(), key.as_str()), ("shell32.dll,1", "Ctrl+Shift+K"));
        let Some(Entry::Run(_, wsl, _)) = entry_at(&entries, &[0, 1]) else { panic!("expected WSL"); };
        assert_eq!((wsl.cmd.as_str(), wsl.params.as_str()), (WSL_PROGRAM, WSL_WORKING_DIR));
        assert!(is_wsl(wsl));
        assert!(matches!(&entries[1], Entry::Run(_, custom, _) if custom.cmd == "cm_ExplorerHere" && custom.path == r"D:\Custom"));

        let explicitly_internal = Ini::parse("[user]\nMCommanderStartMenu=2\nmenu1=Explorer Here\ncmd1=cm_ExplorerHere\n");
        assert!(matches!(&read_entries(&explicitly_internal)[0], Entry::Run(_, button, _) if button.cmd == "cm_ExplorerHere"));
        assert_eq!(read_entries(&Ini::parse(&merge_rows("", &entries))), entries);
    }

    #[test]
    fn legacy_defaults_are_merged_once_and_saving_preserves_other_user_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usercmd.ini");
        let text = "[user]\n; Keep this menu comment\nmenu1=-&Tools\nmenu2=\nmenu3=Open text\ncmd3=notepad.exe\nmenu4=--\nuserFlag=keep\n[em_open]\n; Keep this command comment\ncmd=notepad.exe\nparam=한글.txt\n";
        let mut original = vec![0xEF, 0xBB, 0xBF];
        original.extend_from_slice(text.as_bytes());
        std::fs::write(&path, &original).unwrap();
        let mut menu = Menu::load(&path).unwrap();
        assert_eq!(menu.entries.len(), 6);
        assert!(!menu.entries.iter().any(|entry| entry.title() == "Notepad"));
        let tools = menu.entries.pop().unwrap();
        assert!(matches!(&tools, Entry::Folder(title, children) if title == "&Tools" && children.len() == 1));
        save_rows(&path, &original, &[tools]).unwrap();
        let saved = snapshot(&path).unwrap();
        let text = decode(&saved);
        assert!(text.contains("[em_open]\n; Keep this command comment\ncmd=notepad.exe\nparam=한글.txt"));
        assert!(text.contains("; Keep this menu comment") && text.contains("userFlag=keep"));
        assert_eq!(Menu::load(&path).unwrap().entries.len(), 1);
        save_rows(&path, &saved, &[]).unwrap();
        assert!(Menu::load(&path).unwrap().entries.is_empty());
    }

    #[test]
    fn saving_start_menu_rejects_an_external_edit_and_preserves_its_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usercmd.ini");
        let original = snapshot(&path).unwrap();
        let external = b"[em_external]\ncmd=cm_SrcShort\n";
        std::fs::write(&path, external).unwrap();
        assert!(save_rows(&path, &original, &defaults()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), external);
    }

    #[test]
    fn start_menu_mnemonics_and_shortcuts_resolve_nested_commands() {
        let menu = Menu::new(read_entries(&Ini::parse("[user]\nMCommanderStartMenu=1\nmenu1=-&Tools\nmenu2=&Brief view\ncmd2=cm_SrcShort\nkey2=587\nmenu3=--\n")));
        assert_eq!(menu.mnemonic(&[], 't'), Some(Cmd::StartSubmenu(vec![0])));
        let items = menu.popup(&[0]);
        assert_eq!(items[0].label, "Brief view");
        assert_eq!(items[0].detail, "Ctrl+K");
        assert_eq!(menu.mnemonic(&[0], 'b'), items[0].cmd);
        let mods = egui::Modifiers { ctrl: true, ..egui::Modifiers::NONE };
        assert_eq!(menu.binding(egui::Key::K, mods), items[0].cmd);
    }
}
