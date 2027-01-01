//! Imports labels for MCommander's menus and function keys from a TC language pack.

use std::{io, path::{Path, PathBuf}};

#[derive(Clone, Debug, Default)]
pub(crate) struct Language {
    pub file: Option<PathBuf>,
    pub(crate) builtin_russian: bool,
    headings: [Option<String>; 8],
    functions: [Option<String>; 7],
    commands: Vec<(crate::commands::Cmd, String)>,
    strings: crate::ini::Ini,
}

impl Language {
    pub(crate) fn russian() -> Self {
        Self {
            builtin_russian: true,
            strings: crate::ini::Ini::parse(include_str!("../res/language/mcommander-ru.lng")),
            ..Self::default()
        }
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lng")) {
            return Err(io::Error::other("Choose a .lng language file."));
        }
        let bytes = std::fs::read(path)?;
        let header = crate::ini::Ini::parse(&crate::ini::decode_text(&bytes));
        let code_page = header.get_i64("", "codepage").and_then(|code| u32::try_from(code).ok())
            .unwrap_or(windows::Win32::Globalization::CP_ACP);
        let strings = crate::ini::Ini::parse(&crate::ini::decode_tc_text(&bytes, code_page));
        let mut language = Self { file: Some(path.to_owned()), ..Self::default() };
        language.headings[6] = strings.get("", "129").map(clean_label);
        language.functions = std::array::from_fn(|i| strings.get("", &(1072 + i).to_string()).map(clean_label));
        let menu = path.with_extension("mnu");
        let text = match std::fs::read(menu) {
            Ok(bytes) => crate::ini::decode_tc_text(&bytes, code_page),
            Err(error) if error.kind() == io::ErrorKind::NotFound && strings.section("MCommander").is_some() => String::new(),
            Err(error) => return Err(error),
        };
        let mut depth = 0usize;
        let mut heading = 0usize;
        let mut help = false;
        for line in text.lines().map(str::trim) {
            if line.eq_ignore_ascii_case("HELP_BREAK") {
                help = true;
            } else if line.eq_ignore_ascii_case("END_POPUP") {
                depth = depth.saturating_sub(1);
            } else if let Some((kind, rest)) = line.split_once(char::is_whitespace) {
                let Some((caption, tail)) = rest.trim_start().strip_prefix('"').and_then(|value| value.split_once('"')) else { continue };
                match kind {
                    "POPUP" => {
                        if depth == 0 {
                            if help { language.headings[7] = Some(clean_label(caption)); }
                            else if heading < 6 {
                                language.headings[heading] = Some(clean_label(caption));
                                heading += 1;
                            }
                        }
                        depth += 1;
                    }
                    "MENUITEM" => {
                        let Some(command) = tail.trim_start().strip_prefix(',').and_then(|value| crate::commands::tc_command(value.trim())) else { continue };
                        language.commands.push((command.cmd.clone(), clean_label(caption)));
                    }
                    _ => {}
                }
            }
        }
        if heading == 0 && strings.section("MCommander").is_none() {
            return Err(io::Error::other("The language pack has no translated menus."));
        }
        language.strings = strings;
        Ok(language)
    }

    pub fn heading<'a>(&'a self, index: usize, fallback: &'a str) -> &'a str {
        self.headings[index].as_deref().filter(|label| !label.is_empty()).unwrap_or(fallback)
    }

    pub fn function<'a>(&'a self, index: usize, fallback: &'a str) -> &'a str {
        self.functions[index].as_deref().filter(|label| !label.is_empty()).unwrap_or(fallback)
    }

    pub fn command<'a>(&'a self, command: &crate::commands::Cmd, fallback: &'a str) -> &'a str {
        let own = match command {
            crate::commands::Cmd::PrintMenu => Some("menu.print"),
            crate::commands::Cmd::PrintCursorFile => Some("menu.print_cursor"),
            crate::commands::Cmd::PrintFileContents => Some("menu.print_contents"),
            crate::commands::Cmd::PrintDirectory { recursive: false } => Some("menu.print_list"),
            crate::commands::Cmd::PrintDirectory { recursive: true } => Some("menu.print_list_recursive"),
            crate::commands::Cmd::CustomViewMenu(crate::commands::PanelRef::Source) => Some("menu.custom_columns"),
            crate::commands::Cmd::LastCustomFilter(crate::commands::PanelRef::Source) => Some("menu.last_custom_filter"),
            crate::commands::Cmd::ShowOnlySelected => Some("menu.only_selected"),
            _ => None,
        };
        if let Some(label) = own.and_then(|key| self.strings.get("MCommander", key)).filter(|value| !value.is_empty()) {
            return label;
        }
        self.commands.iter().find(|(candidate, text)| candidate == command && !text.is_empty())
            .map_or(fallback, |(_, label)| label)
    }

    pub(crate) fn text<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.strings.get("MCommander", key).filter(|value| !value.is_empty()).unwrap_or(fallback)
    }
}

fn clean_label(text: &str) -> String {
    let text = text.trim_matches('"').split("\\t").next().unwrap_or_default();
    let mut result = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            if let Some(next) = chars.next() { result.push(next); }
        } else {
            result.push(ch);
        }
    }
    result
}

#[test]
fn command_opens_a_language_pack_and_restores_english() {
    use crate::commands::Cmd;
    let folder = tempfile::tempdir().unwrap();
    let lng = folder.path().join("wcmd_test.lng");
    std::fs::write(&lng, "Test\ncodepage=1251\n1072=\"F3 Test view\"\n129=\"&Test start\"\n").unwrap();
    std::fs::write(lng.with_extension("mnu"),
        "POPUP \"&File list\"\n MENUITEM \"&Archive\\tAlt+F5\", cm_PackFiles\nEND_POPUP\nSTARTMENU\nHELP_BREAK\nPOPUP \"&About\"\nEND_POPUP\n").unwrap();
    let config_file = folder.path().join("mcommander.ini");
    let language = Language::read(&lng).unwrap();
    assert_eq!(language.heading(0, "Files"), "File list");
    assert_eq!(language.heading(6, "Start"), "Test start");
    assert_eq!(language.heading(7, "Help"), "About");
    assert_eq!(language.function(0, "F3 View"), "F3 Test view");
    assert_eq!(language.command(&Cmd::Pack, "Pack"), "Archive");

    let config = crate::config::Config { file: config_file.clone(), language, ..Default::default() };
    config.save().unwrap();
    let reloaded = crate::config::Config::load(config_file);
    assert_eq!(reloaded.language.heading(0, "Files"), "File list");
    assert_eq!(crate::buttonbar::parameterized("OPENLANGUAGEFILE"), Some(Cmd::OpenLanguageFile(String::new())));
    let command = format!(r#"OPENLANGUAGEFILE "{}""#, lng.display());
    assert_eq!(crate::buttonbar::parameterized(&command), Some(Cmd::OpenLanguageFile(lng.to_string_lossy().into())));
}

#[test]
fn russian_mcommander_pack_loads_without_a_companion_menu_and_falls_back_to_english() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("res/language/mcommander-ru.lng");
    let language = Language::read(&path).unwrap();
    assert_eq!(language.command(&crate::commands::Cmd::PrintMenu, "Print"), "Печать");
    assert_eq!(language.text("sync.compare", "Compare"), "Сравнить");
    assert_eq!(language.text("sync.missing_key", "Compare"), "Compare");
    let built_in = Language::russian();
    assert_eq!(built_in.command(&crate::commands::Cmd::PrintMenu, "Print"), "Печать");
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("mcommander.ini");
    let config = crate::config::Config { file: file.clone(), language: built_in, ..Default::default() };
    config.save().unwrap();
    assert!(crate::config::Config::load(file).language.builtin_russian);
}
