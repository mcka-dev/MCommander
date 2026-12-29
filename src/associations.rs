use crate::ini::Ini;
use crate::mask::MaskSet;
use crate::search::{EntryFilter, Preset};
use crate::vfs::FileEntry;
use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Clone, Debug, Default)]
pub(crate) struct Rule {
    pub mask: String,
    pub viewer: String,
    pub editor: String,
    pub open: String,
    pub icon: String,
    pub verbs: Vec<Verb>,
    filter: MaskSet,
    saved: Option<Arc<EntryFilter>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Verb {
    pub title: String,
    pub command: String,
}

impl Rule {
    fn matches(&self, name: &str) -> bool {
        !self.mask.trim().is_empty() && !self.mask.trim_start().starts_with('>') && self.filter.matches(name, false)
    }

    fn update_mask(&mut self) {
        self.filter = MaskSet::parse(&self.mask);
    }

    fn matches_path(&self, name: &str, path: Option<&Path>) -> bool {
        if let Some(filter) = self.saved.as_ref() {
            let Some(path) = path else { return false };
            path.metadata().is_ok_and(|meta| {
                filter.matches_path(path, &meta, &AtomicBool::new(false)).unwrap_or(false)
            })
        } else {
            self.matches(name)
        }
    }

    fn bind(&mut self, presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
        self.saved = self.mask.trim_start().starts_with('>')
            .then(|| EntryFilter::parse(&self.mask, presets, plugins).ok().map(Arc::new)).flatten();
    }
}

pub(crate) fn refresh_presets(rules: &mut [Rule], presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
    for rule in rules {
        rule.bind(presets, plugins);
    }
}

pub(crate) fn read(ini: &Ini, presets: &[Preset], plugins: &[crate::plugins::Plugin]) -> Vec<Rule> {
    (0..1000).map_while(|i| {
        let section = format!("Association{i}");
        let mask = ini.get(&section, "Mask")?.to_owned();
        let mut rule = Rule {
            mask,
            viewer: ini.get_or(&section, "Viewer", "").to_owned(),
            editor: ini.get_or(&section, "Editor", "").to_owned(),
            open: ini.get_or(&section, "Open", "").to_owned(),
            icon: ini.get_or(&section, "Icon", "").to_owned(),
            verbs: (0..100).map_while(|i| Some(Verb {
                title: ini.get(&section, &format!("Verb{i}"))?.to_owned(),
                command: ini.get(&section, &format!("Command{i}"))?.to_owned(),
            })).collect(),
            filter: MaskSet::default(),
            saved: None,
        };
        rule.update_mask();
        rule.bind(presets, plugins);
        Some(rule)
    }).collect()
}

pub(crate) fn write(ini: &mut Ini, rules: &[Rule]) {
    for (i, rule) in rules.iter().enumerate() {
        let section = format!("Association{i}");
        ini.set(&section, "Mask", &rule.mask);
        ini.set(&section, "Viewer", &rule.viewer);
        ini.set(&section, "Editor", &rule.editor);
        ini.set(&section, "Open", &rule.open);
        ini.set(&section, "Icon", &rule.icon);
        for (i, verb) in rule.verbs.iter().enumerate() {
            ini.set(&section, &format!("Verb{i}"), &verb.title);
            ini.set(&section, &format!("Command{i}"), &verb.command);
        }
    }
}

pub(crate) fn choose<'a>(rules: &'a [Rule], name: &str, path: Option<&Path>, viewer: bool, fallback: &'a str) -> &'a str {
    rules.iter().find_map(|rule| {
        let command = if viewer { &rule.viewer } else { &rule.editor };
        (!command.trim().is_empty() && rule.matches_path(name, path))
            .then(|| command.as_str())
    }).unwrap_or(fallback)
}

pub(crate) fn open_command<'a>(rules: &'a [Rule], name: &str, path: Option<&Path>) -> Option<&'a str> {
    let ext = Path::new(name).extension().unwrap_or_default();
    if ["exe", "com", "bat", "cmd", "lnk"].iter().any(|own| ext.eq_ignore_ascii_case(own)) {
        return None;
    }
    let archive = crate::archive::is_archive_name(name);
    rules.iter().find(|rule| !rule.open.trim().is_empty() && (!archive || rule.open.starts_with("***"))
        && rule.matches_path(name, path)).map(|rule| rule.open.trim())
}

pub(crate) fn icon<'a>(rules: &'a [Rule], entry: &FileEntry, mut matches: impl FnMut(&Arc<EntryFilter>) -> bool) -> Option<&'a str> {
    rules.iter().find(|rule| !rule.icon.trim().is_empty() && match rule.saved.as_ref() {
        Some(filter) => matches(filter),
        None => rule.matches(&entry.name),
    }).map(|rule| rule.icon.trim())
}

pub(crate) fn menu<'a>(rules: &'a [Rule], paths: &[std::path::PathBuf], all_matching: bool) -> Vec<&'a Verb> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut matching = rules.iter().filter(|rule| paths.iter().all(|path| {
        path.file_name().is_some_and(|name| rule.matches_path(&name.to_string_lossy(), Some(path)))
    }));
    let valid_verbs = |rule: &'a Rule| rule.verbs.iter().filter(|verb| {
        !verb.title.trim().is_empty() && !verb.command.trim().is_empty()
    });
    if all_matching {
        matching.flat_map(valid_verbs).collect()
    } else {
        matching.next().into_iter().flat_map(valid_verbs).collect()
    }
}

/// Group only associations that requested one invocation for a list of files.
pub(crate) fn open_groups<'a>(rules: &'a [Rule], paths: &[std::path::PathBuf]) -> Vec<(Option<&'a str>, Vec<std::path::PathBuf>)> {
    let mut groups: Vec<(Option<&str>, Vec<_>)> = Vec::new();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let command = open_command(rules, &name, Some(path));
        if command.is_some_and(|command| !command.starts_with('*') && command.contains("%2"))
            && let Some((_, files)) = groups.iter_mut().find(|(value, _)| *value == command)
        {
            files.push(path.clone());
        } else {
            groups.push((command, vec![path.clone()]));
        }
    }
    groups
}

pub(crate) fn launch(command: &str, path: &Path) -> std::io::Result<()> {
    launch_many(command, &[path.to_owned()])
}

pub(crate) fn launch_with_verb(
    command: &str,
    path: &Path,
    verb: &str,
    owner: Option<windows::Win32::Foundation::HWND>,
) -> std::io::Result<()> {
    let (program, arguments) = if command.starts_with('*') {
        (path.to_string_lossy().into_owned(), String::new())
    } else {
        invocation(command, &[path.to_owned()])
    };
    let verb = if verb.is_empty() { "open" } else { verb };
    crate::win::shell_execute_ex(owner, verb, &program, &arguments, path.parent(), 1)
        .map(crate::win::close_process)
        .map_err(std::io::Error::other)
}

pub(crate) fn launch_many(command: &str, paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    let Some(first) = paths.first() else { return Ok(()); };
    if let Some(verb) = command.strip_prefix('*').filter(|verb| !verb.starts_with('*')) {
        for path in paths {
            crate::win::shell_execute(if verb.is_empty() { "open" } else { verb }, &path.to_string_lossy(), "", path.parent())
                .map_err(std::io::Error::other)?;
        }
    } else if command == "**" {
        for path in paths {
            crate::win::shell_open(path, path.parent()).map_err(std::io::Error::other)?;
        }
    } else if command.contains("%2") {
        let (program, args) = invocation(command, paths);
        crate::win::spawn_detached(&program, &args, first.parent())?;
    } else {
        for path in paths {
            let (program, args) = invocation(command, std::slice::from_ref(path));
            crate::win::spawn_detached(&program, &args, path.parent())?;
        }
    }
    Ok(())
}

fn invocation(command: &str, paths: &[std::path::PathBuf]) -> (String, String) {
    let (program, arguments) = crate::app::split_program(command);
    let program = crate::vfs::expand_env(&program);
    let arguments = crate::vfs::expand_env(arguments);
    let path = paths.first().map_or_else(String::new, |path| format!("\"{}\"", path.display()));
    let arguments = if arguments.contains("%2") {
        let list = paths.iter().map(|path| format!("\"{}\"", path.display())).collect::<Vec<_>>().join(" ");
        arguments.replace("\"%2\"", "%2").replace("%2", &list)
    } else {
        arguments
    };
    let arguments = if arguments.contains("%1") {
        arguments.replace("\"%1\"", "%1").replace("%1", &path)
    } else if command.contains("%2") {
        arguments
    } else if arguments.is_empty() {
        path
    } else {
        format!("{arguments} {path}")
    };
    (program, arguments)
}

pub(crate) fn draw(ui: &mut egui::Ui, rules: &mut Vec<Rule>, presets: &[Preset], plugins: &[crate::plugins::Plugin]) {
    let mut action = None;
    for (index, rule) in rules.iter_mut().enumerate() {
        ui.push_id(index, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add(crate::text_edit::field(&mut rule.mask, 160.0).hint_text("Mask or >saved search")).changed() {
                    rule.update_mask();
                    rule.bind(presets, plugins);
                }
                ui.add(crate::text_edit::field(&mut rule.viewer, 260.0).hint_text("View command"));
                if ui.add_enabled(index > 0, egui::Button::new("Up")).clicked() { action = Some((index, true)); }
                if ui.button("Remove").clicked() { action = Some((index, false)); }
            });
            ui.add(crate::text_edit::field(&mut rule.editor, 260.0).hint_text("Edit command"));
            ui.add(crate::text_edit::field(&mut rule.open, 260.0).hint_text("Open command"));
            ui.add(crate::text_edit::field(&mut rule.icon, 260.0).hint_text("Icon file"));
            let mut remove_verb = None;
            for (i, verb) in rule.verbs.iter_mut().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.add(crate::text_edit::field(&mut verb.title, 120.0).hint_text("Menu label"));
                    ui.add(crate::text_edit::field(&mut verb.command, 260.0).hint_text("Command"));
                    if ui.button("Remove action").clicked() { remove_verb = Some(i); }
                });
            }
            if let Some(i) = remove_verb { rule.verbs.remove(i); }
            if ui.button("Add context menu action").clicked() { rule.verbs.push(Verb::default()); }
        });
    }
    if let Some((index, earlier)) = action {
        if earlier { rules.swap(index, index - 1); } else { rules.remove(index); }
    }
    if ui.button("Add file rule").clicked() {
        rules.push(Rule::default());
        ui.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_program_uses_mask_priority_and_quotes_the_unicode_path_once() {
        let mut rules = [
            Rule { mask: "*.md".into(), viewer: "one.exe".into(), ..Rule::default() },
            Rule { mask: "*.*".into(), viewer: "two.exe".into(), editor: "edit.exe".into(), ..Rule::default() },
        ];
        for rule in &mut rules { rule.update_mask(); }
        assert_eq!(choose(&rules, "Notes.MD", None, true, "default.exe"), "one.exe");
        assert_eq!(choose(&rules, "Notes.MD", None, false, "default.exe"), "edit.exe");
        let path: std::path::PathBuf = r"D:\Два слова\файл.md".into();
        assert_eq!(invocation(r#""C:\Viewer Tool\view.exe" --path "%1""#, std::slice::from_ref(&path)),
            (r"C:\Viewer Tool\view.exe".into(), r#"--path "D:\Два слова\файл.md""#.into()));
        assert_eq!(invocation("notepad.exe", &[path]).1, r#""D:\Два слова\файл.md""#);
    }

    #[test]
    fn internal_rules_preserve_priority_executable_defaults_and_common_context_actions() {
        let ini = Ini::parse("[Association0]\nMask=*.txt\nOpen=first.exe %1\nIcon=note.ico\nVerb0=For text\nCommand0=first.exe %2\n[Association1]\nMask=*.txt *.md *.exe\nOpen=second.exe %1\nVerb0=For both\nCommand0=second.exe %2\n");
        let rules = read(&ini, &[], &[]);
        assert_eq!(open_command(&rules, "note.txt", None), Some("first.exe %1"));
        assert_eq!(open_command(&rules, "real.exe", None), None);
        let mut entry = FileEntry::parent_entry(None, 0);
        entry.name = "note.txt".into();
        entry.is_parent = false;
        entry.is_dir = false;
        assert_eq!(icon(&rules, &entry, |_| false), Some("note.ico"));
        let paths = [r"C:\One A.txt".into(), r"C:\Two.md".into()];
        let common = menu(&rules, &paths, false);
        assert_eq!(common[0].title, "For both");
        let text_only = &paths[..1];
        assert_eq!(menu(&rules, text_only, false).len(), 1);
        assert_eq!(menu(&rules, text_only, true).iter().map(|verb| verb.title.as_str()).collect::<Vec<_>>(),
            ["For text", "For both"]);
        assert_eq!(invocation(&common[0].command, &paths).1, r#""C:\One A.txt" "C:\Two.md""#);
        let mut saved = Ini::default();
        write(&mut saved, &rules);
        assert_eq!(open_command(&read(&saved, &[], &[]), "note.txt", None), Some("first.exe %1"));
    }

    #[test]
    fn opening_selection_passes_percent_two_once_and_preserves_per_file_rules() {
        let ini = Ini::parse("[Association0]\nMask=*.log\nOpen=viewer.exe %2\n[Association1]\nMask=*.txt\nOpen=editor.exe %1\n");
        let rules = read(&ini, &[], &[]);
        let paths = ["first.log", "others.txt", "second log.log", "another.txt", "process.exe"].map(std::path::PathBuf::from);
        let groups = open_groups(&rules, &paths);
        assert_eq!(groups, vec![
            (Some("viewer.exe %2"), vec![paths[0].clone(), paths[2].clone()]),
            (Some("editor.exe %1"), vec![paths[1].clone()]),
            (Some("editor.exe %1"), vec![paths[3].clone()]),
            (None, vec![paths[4].clone()]),
        ]);
    }

    #[test]
    fn saved_search_priority_applies_to_open_edit_and_actions_on_every_target() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        std::fs::write(&first, "important").unwrap();
        std::fs::write(&second, "ordinary").unwrap();
        let preset = Preset { name: "Notes".into(), start: None, criteria: crate::search::Criteria {
            pattern: "*.txt".into(), use_text: true, text: "important".into(), ..Default::default()
        } };
        let ini = Ini::parse("[Association0]\nMask=>Notes\nOpen=first.exe\nEditor=edit.exe\nVerb0=Matches\nCommand0=first.exe\n[Association1]\nMask=*.txt\nOpen=fallback.exe\nVerb0=Both\nCommand0=fallback.exe\n");
        let mut rules = read(&ini, &[preset], &[]);
        assert_eq!(open_command(&rules, "first.txt", Some(&first)), Some("first.exe"));
        assert_eq!(choose(&rules, "first.txt", Some(&first), false, "fallback.exe"), "edit.exe");
        assert_eq!(open_command(&rules, "second.txt", Some(&second)), Some("fallback.exe"));
        assert_eq!(menu(&rules, std::slice::from_ref(&first), false)[0].title, "Matches");
        assert_eq!(menu(&rules, &[first.clone(), second], false)[0].title, "Both");
        refresh_presets(&mut rules, &[], &[]);
        assert_eq!(open_command(&rules, "first.txt", Some(&first)), Some("fallback.exe"));
    }
}
