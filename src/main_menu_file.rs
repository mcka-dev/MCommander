//! Total Commander MNU main-menu files.

use std::io;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Label {
    pub text: String,
    pub shortcut: String,
    pub mnemonic: Option<char>,
}

impl Label {
    pub(crate) fn parse(value: &str) -> Self {
        let (title, shortcut) = value.split_once("\\t").or_else(|| value.split_once('\t')).unwrap_or((value, ""));
        let mut text = String::new();
        let mut mnemonic = None;
        let mut chars = title.chars();
        while let Some(ch) = chars.next() {
            if ch == '&' {
                if let Some(next) = chars.next() {
                    if next != '&' && mnemonic.is_none() { mnemonic = Some(next.to_ascii_lowercase()); }
                    text.push(next);
                }
            } else {
                text.push(ch);
            }
        }
        Self { text, shortcut: shortcut.into(), mnemonic }
    }
}

#[derive(Debug)]
pub(crate) enum Row {
    Separator,
    Item(Label, String),
    Popup(Label, Vec<Row>),
}

impl Row {
    pub fn label(&self) -> Option<&Label> {
        match self { Self::Separator => None, Self::Item(label, _) | Self::Popup(label, _) => Some(label) }
    }
}

#[derive(Debug)]
pub(crate) struct Menu {
    pub label: Label,
    pub rows: Vec<Row>,
    pub starter: bool,
    pub align_right: bool,
}

#[derive(Debug)]
pub(crate) struct Layout(pub Vec<Menu>);

impl Layout {
    pub fn from_setting(input: &str, config: &Path) -> io::Result<Option<Self>> {
        let input = input.trim().trim_matches('"');
        if input.is_empty() { return Ok(None); }
        let base = config.parent().unwrap_or_else(|| Path::new("."));
        let path = base.join(crate::vfs::expand_env(input));
        let text = crate::ini::decode_text(&std::fs::read(&path)?);
        Self::parse(&text).map(Some).map_err(|error| io::Error::other(format!("{}: {error}", path.display())))
    }

    fn parse(input: &str) -> io::Result<Self> {
        let mut menus = Vec::new();
        let mut stack: Vec<(Label, Vec<Row>)> = Vec::new();
        let mut align_right = false;
        for (number, line) in input.lines().enumerate() {
            let invalid = || io::Error::other(format!("Invalid main-menu directive on line {}", number + 1));
            let line = line.trim();
            if line.is_empty() || line.starts_with([';', '#']) || line.starts_with("//") { continue; }
            let (keyword, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let value = value.trim();
            match keyword.to_ascii_uppercase().as_str() {
                "HELP_BREAK" if stack.is_empty() => align_right = true,
                "STARTMENU" if stack.is_empty() && !align_right => menus.push(Menu {
                    label: Label::parse("&Start"), rows: Vec::new(), starter: true, align_right,
                }),
                "POPUP" if stack.len() < 64 => {
                    let (name, _) = quoted(value).ok_or_else(invalid)?;
                    stack.push((Label::parse(&name), Vec::new()));
                }
                "END_POPUP" => {
                    let (label, rows) = stack.pop().ok_or_else(invalid)?;
                    if let Some((_, parent)) = stack.last_mut() { parent.push(Row::Popup(label, rows)); }
                    else { menus.push(Menu { label, rows, starter: false, align_right }); }
                }
                "MENUITEM" => {
                    let (_, rows) = stack.last_mut().ok_or_else(invalid)?;
                    if value.eq_ignore_ascii_case("SEPARATOR") { rows.push(Row::Separator); }
                    else {
                        let (name, tail) = quoted(value).ok_or_else(invalid)?;
                        let command = tail.trim_start().strip_prefix(',').map(str::trim).filter(|value| !value.is_empty()).ok_or_else(invalid)?;
                        rows.push(Row::Item(Label::parse(&name), command.to_owned()));
                    }
                }
                _ => return Err(invalid()),
            }
        }
        if !stack.is_empty() || menus.is_empty() { return Err(io::Error::other("The main-menu file has missing or unclosed menus.")); }
        Ok(Self(menus))
    }

    pub fn rows(&self, menu: usize, route: &[usize]) -> Option<&[Row]> {
        let mut rows = self.0.get(menu)?.rows.as_slice();
        for index in route {
            let Row::Popup(_, children) = rows.get(*index)? else { return None };
            rows = children;
        }
        Some(rows)
    }
}

fn quoted(input: &str) -> Option<(String, &str)> {
    let input = input.strip_prefix('"')?;
    let mut name = String::new();
    let mut chars = input.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '"' {
            if chars.next_if(|(_, next)| *next == '"').is_none() {
                return Some((name, &input[index + 1..]));
            }
        }
        name.push(ch);
    }
    None
}

#[test]
fn reads_nested_menus_numeric_commands_mnemonics_and_unknown_items() {
    let layout = Layout::parse("POPUP \"&Tools && Files\"\nPOPUP \"&More\"\nMENUITEM \"&Find\\tAlt+F7\", 501\nMENUITEM SEPARATOR\nMENUITEM \"Unmapped\", cm_UnknownFutureCommand\nEND_POPUP\nEND_POPUP\nSTARTMENU\nHELP_BREAK\nPOPUP \"&Help\"\nEND_POPUP\n").unwrap();
    assert_eq!(layout.0[0].label.text, "Tools & Files");
    assert_eq!(layout.0[0].label.mnemonic, Some('t'));
    assert!(layout.0[1].starter && layout.0[2].align_right);
    let [Row::Item(label, command), Row::Separator, Row::Item(_, unknown)] = layout.rows(0, &[0]).unwrap() else { panic!("Invalid nested menu") };
    assert_eq!((&*label.text, &*label.shortcut, &**command), ("Find", "Alt+F7", "501"));
    assert_eq!(unknown, "cm_UnknownFutureCommand");
    assert!(Layout::parse("POPUP \"Unclosed\"").is_err());
}
