//! Button bars: the bar under the main menu and the vertical bar between the
//! panels. They are stored in Total Commander's `.bar` format, so bars made
//! for TC (and sub-bars they open) work as they are.

use crate::commands::{self, Cmd};
use crate::ini::Ini;
use crate::paint_icons::Icon;
use std::io::Write;
use std::path::{Path, PathBuf};

const CLIPBOARD_HEADER: &str = "TOTALCMD#BAR#DATA";
pub(crate) const MAX_CLIPBOARD_UNITS: usize = 64 * 1024;
pub(crate) const MAX_BUTTONS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarKind {
    /// Under the main menu.
    Main,
    /// Between the panels.
    Vertical,
}

impl BarKind {
    pub fn index(self) -> usize {
        self as usize
    }

    /// File name of the bar in the settings folder.
    pub fn file_name(self) -> &'static str {
        match self {
            BarKind::Main => "default.bar",
            BarKind::Vertical => "vertical.bar",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            BarKind::Main => "button bar",
            BarKind::Vertical => "vertical button bar",
        }
    }

    pub(crate) fn default_button_size(self) -> u16 {
        match self {
            BarKind::Main => 30,
            BarKind::Vertical => 28,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarButton {
    /// Internal command(s) (`cm_Copy`, `cm_SelectAll,cm_Copy`, `cd c:\dir`), a
    /// program with fixed parameters, or another .bar file (a sub-bar).
    pub cmd: String,
    /// Parameters with placeholders such as `%P%N` (see `params`).
    pub params: String,
    /// Start directory; for `cd` buttons the directory for the other panel.
    pub path: String,
    /// `file,index` (`wcmicons.dll,62`, `notepad.exe`); empty: from the command.
    pub icon: String,
    /// Tooltip (and label in drop-down menus); `|` starts a new line.
    pub tip: String,
    /// 0 = normal window, 1 = minimized, -1 = maximized.
    pub iconic: i32,
}

impl BarButton {
    pub fn command(cmd: &str) -> BarButton {
        BarButton { cmd: cmd.into(), ..Default::default() }
    }

    pub fn is_separator(&self) -> bool {
        self.cmd.trim().is_empty() && self.icon.trim().is_empty()
    }

    /// TC: a command of -2 without an icon breaks the bar into another row
    /// (a gap in the vertical bar).
    pub fn is_break(&self) -> bool {
        self.cmd.trim() == "-2" && self.icon.trim().is_empty()
    }

    /// Takes no room and does nothing (separator or break).
    pub fn is_spacer(&self) -> bool {
        self.is_separator() || self.is_break()
    }

    pub fn action(&self) -> Action {
        parse_action(&self.cmd)
    }

    pub(crate) fn clipboard_text(&self) -> Option<String> {
        let fields = [&self.cmd, &self.params, &self.icon, &self.tip, &self.path];
        if fields.iter().any(|text| text.contains(['\r', '\n', '\0'])) {
            return None;
        }
        let window = if self.iconic == 0 { String::new() } else { self.iconic.to_string() };
        let number = commands::tc_command(self.cmd.trim()).filter(|command| command.id > 0)
            .map_or_else(|| "-1".to_owned(), |command| command.id.to_string());
        let text = [CLIPBOARD_HEADER, &self.cmd, &self.params, &self.icon, &self.tip, &self.path, &window, &number].join("\r\n");
        (text.encode_utf16().count() <= MAX_CLIPBOARD_UNITS).then_some(text)
    }

    pub(crate) fn from_clipboard_text(text: &str) -> Option<Self> {
        let mut lines = text.trim_end_matches('\0').lines();
        if lines.next()?.trim_start_matches('\u{feff}') != CLIPBOARD_HEADER {
            return None;
        }
        let cmd = lines.next()?.to_owned();
        let params = lines.next()?.to_owned();
        let icon = lines.next()?.to_owned();
        let tip = lines.next().unwrap_or_default().to_owned();
        let path = lines.next().unwrap_or_default().to_owned();
        let iconic = match lines.next().unwrap_or_default().trim() {
            "" => 0,
            value => value.parse().ok()?,
        };
        let number = lines.next().unwrap_or_default().trim().parse::<u32>().ok();
        let cmd = if cmd.trim().is_empty() {
            number.filter(|id| *id != 0).and_then(|id| commands::tc_command(&id.to_string()))
                .map_or(cmd, |command| command.name.to_owned())
        } else {
            cmd
        };
        let button = Self { cmd, params, path, icon, tip, iconic };
        (!button.is_spacer() && !lines.any(|line| !line.trim().is_empty())
            && [&button.cmd, &button.params, &button.path, &button.icon, &button.tip]
                .iter().all(|text| !text.contains('\0'))).then_some(button)
    }

    /// Tooltip text: the configured one (`|` = new line, `||` = `|`) or a
    /// description of the command.
    pub fn tooltip(&self) -> String {
        self.tooltip_with(describe)
    }

    pub(crate) fn tooltip_with(&self, description: impl Fn(&Cmd) -> String) -> String {
        let tip = self.tip.trim();
        if !tip.is_empty() {
            return tip.replace("||", "\u{1}").replace('|', "\n").replace('\u{1}', "|");
        }
        match self.action() {
            Action::Internal(steps) => steps
                .iter()
                .map(|s| match s {
                    Step::Cmd(c) => description(c),
                    Step::Cd(p) => format!("Change directory: {p}"),
                    Step::Wait(ms) => format!("Wait {ms} ms"),
                    Step::Unknown(n) => format!("{n} (not available in MCommander)"),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Action::SubBar(p) => p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            Action::Program { .. } => self.cmd.trim().to_string(),
            Action::Nothing => String::new(),
        }
    }

    /// One-line label for drop-down menus.
    pub fn label(&self) -> String {
        self.tooltip().lines().next().unwrap_or_default().to_string()
    }
}

/// A command's description with its keyboard shortcut, for tooltips.
pub fn describe(cmd: &Cmd) -> String {
    describe_key(cmd, commands::shortcut_of(cmd).unwrap_or_default())
}

pub(crate) fn describe_key(cmd: &Cmd, key: &str) -> String {
    let help = commands::tc_commands().iter().find(|c| &c.cmd == cmd).map(|c| c.help).unwrap_or("Command");
    if key.is_empty() { help.to_string() } else { format!("{help} ({key})") }
}

/// What pressing a button does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Internal commands, run one after the other.
    Internal(Vec<Step>),
    /// Another bar, shown as a drop-down menu.
    SubBar(PathBuf),
    /// An external program; `args` are the fixed parameters written after it
    /// in the command field. `admin`: the command started with `*`.
    Program { program: String, args: String, admin: bool },
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Cmd(Cmd),
    /// `cd path`: change the active panel's directory.
    Cd(String),
    /// `cm_wait 500`.
    Wait(u64),
    /// A command MCommander does not have.
    Unknown(String),
}

impl Step {
    pub(crate) fn error_label(&self) -> Option<&str> {
        match self {
            Self::Unknown(name) if name == "Unclosed quotation mark" => Some(name),
            Self::Unknown(name) => name.split_whitespace().next(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransferSwitches {
    pub target: Option<String>,
    pub filter: Option<String>,
    pub verify: Option<bool>,
    pub permissions: Option<bool>,
    pub relative: Option<bool>,
    pub background: Option<u8>,
    pub overwrite: Option<crate::ops::OverwriteMode>,
    pub skip_unreadable: bool,
    pub overwrite_protected: bool,
    pub all_target_folders: bool,
    pub go: bool,
}

impl TransferSwitches {
    fn parse(mut input: &str) -> Option<Self> {
        let mut options = Self::default();
        let mut seen = 0u16;
        input = input.strip_prefix('/')?;
        while !input.is_empty() {
            input = input.trim_start();
            input = input.strip_prefix('/').unwrap_or(input);
            let (flag, tail) = input.split_at_checked(1)?;
            input = tail;
            let flag = flag.as_bytes()[0].to_ascii_uppercase();
            let slot = b"TVWRBGPOSHA".iter().position(|&known| known == flag)?;
            if seen & (1 << slot) != 0 { return None; }
            seen |= 1 << slot;
            if matches!(flag, b'T' | b'W') {
                let mut tail = input.strip_prefix("=\"")?;
                let mut value = String::new();
                loop {
                    let (part, rest) = tail.split_once('"')?;
                    value.push_str(part);
                    if let Some(after_quote) = rest.strip_prefix('"') {
                        value.push('"');
                        tail = after_quote;
                    } else {
                        input = rest;
                        break;
                    }
                }
                if flag == b'T' {
                    if value.is_empty() { return None; }
                    options.target = Some(value);
                } else {
                    options.filter = Some(value);
                }
            } else {
                let digit = input.as_bytes().first().copied().filter(u8::is_ascii_digit);
                if digit.is_some() { input = &input[1..]; }
                let enabled = matches!(digit, None | Some(b'1'));
                match flag {
                    b'O' => options.overwrite = Some(crate::ops::OverwriteMode::from_command(digit? - b'0')?),
                    b'S' if enabled || digit == Some(b'0') => options.skip_unreadable = enabled,
                    b'H' if enabled || digit == Some(b'0') => options.overwrite_protected = enabled,
                    b'A' if enabled || digit == Some(b'0') => options.all_target_folders = enabled,
                    b'V' if enabled || digit == Some(b'0') => options.verify = Some(enabled),
                    b'P' if enabled || digit == Some(b'0') => options.permissions = Some(enabled),
                    b'R' if enabled || digit == Some(b'0') => options.relative = Some(enabled),
                    b'G' if enabled || digit == Some(b'0') => options.go = enabled,
                    b'B' => options.background = Some(digit.filter(|n| (b'0'..=b'2').contains(n))? - b'0'),
                    _ => return None,
                }
            }
        }
        (seen != 0).then_some(options)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderSwitches {
    pub names: String,
    pub base: Option<(String, bool)>,
    pub launch: Option<u8>,
    pub go: bool,
    pub quiet: bool,
}

impl FolderSwitches {
    fn parse(input: &str) -> Option<Self> {
        let mut result = Self::default();
        let mut input = input.strip_prefix('/')?;
        let mut seen = 0u8;
        while !input.trim().is_empty() {
            let flag = input.trim_start().strip_prefix('/').unwrap_or(input.trim_start());
            let (flag, tail) = flag.split_at_checked(1)?;
            input = tail;
            let index = b"NSGLW".iter().position(|&ch| ch == flag.as_bytes()[0].to_ascii_uppercase())?;
            if seen & (1 << index) != 0 { return None; }
            seen |= 1 << index;
            if index < 2 {
                let argument = input.strip_prefix('=')?;
                let (value, rest) = quoted_switch_value(argument)?;
                input = rest;
                if index == 0 { result.names = value; }
                else {
                    if value.is_empty() { return None; }
                    result.base = Some((value, flag == "s"));
                }
            } else {
                let digit = input.as_bytes().first().copied().filter(u8::is_ascii_digit);
                if digit.is_some() { input = &input[1..]; }
                if index == 3 {
                    result.launch = Some(digit.filter(|n| (b'0'..=b'2').contains(n))? - b'0');
                } else {
                    let value = match digit { None | Some(b'1') => true, Some(b'0') => false, _ => return None };
                    if index == 2 { result.go = value; }
                    else { result.quiet = value; }
                }
            }
        }
        (seen != 0 && (!result.go || !result.names.is_empty())).then_some(result)
    }
}

fn quoted_switch_value(input: &str) -> Option<(String, &str)> {
    let Some(mut tail) = input.strip_prefix('"') else {
        let arg = input.strip_prefix('<')?;
        let mut quoted = false;
        let mut depth = 1;
        for (index, ch) in arg.char_indices() {
            match ch {
                '"' => quoted = !quoted,
                '<' if !quoted => depth += 1,
                '>' if !quoted => {
                    depth -= 1;
                    if depth == 0 { return Some((arg[..index].to_owned(), &arg[index + 1..])); }
                }
                _ => {}
            }
        }
        return None;
    };
    let mut value = String::new();
    loop {
        let (part, rest) = tail.split_once('"')?;
        value.push_str(part);
        if let Some(after) = rest.strip_prefix('"') {
            value.push('"');
            tail = after;
        } else {
            return Some((value, rest));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditSwitches {
    pub names: Option<String>,
    pub template: Option<Option<String>>,
    pub verb: Option<String>,
    pub launch: Option<u8>,
    pub create: bool,
    pub go: bool,
}

impl EditSwitches {
    fn parse(input: &str) -> Option<Self> {
        let mut options = Self::default();
        let mut input = input.strip_prefix('/')?;
        let mut seen = 0u8;
        while !input.trim().is_empty() {
            let rest = input.trim_start();
            let (flag, tail) = rest.strip_prefix('/').unwrap_or(rest).split_at_checked(1)?;
            input = tail;
            let flag = flag.as_bytes()[0].to_ascii_uppercase();
            let index = b"NCGLVT".iter().position(|&known| known == flag)?;
            if seen & (1 << index) != 0 { return None; }
            seen |= 1 << index;
            match flag {
                b'N' | b'V' => {
                    let (value, rest) = quoted_switch_value(input.strip_prefix('=')?)?;
                    input = rest;
                    if flag == b'N' { options.names = Some(value); } else { options.verb = Some(value); }
                }
                b'L' => {
                    let digit = *input.as_bytes().first()?;
                    options.launch = Some(digit.checked_sub(b'0').filter(|n| *n <= 3)?);
                    input = &input[1..];
                }
                b'C' => options.create = true,
                b'T' => {
                    options.create = true;
                    options.template = Some(if let Some(value) = input.strip_prefix('=') {
                        let (value, rest) = quoted_switch_value(value)?;
                        input = rest;
                        Some(value)
                    } else { None });
                }
                b'G' => options.go = true,
                _ => return None,
            }
        }
        (seen != 0 && (!options.go || options.create && options.names.is_some())
            && (options.launch != Some(0) || options.create)
            && (options.verb.is_none() || matches!(options.launch, Some(2 | 3))))
            .then_some(options)
    }
}

pub fn parse_action(cmd: &str) -> Action {
    let t = cmd.trim();
    if t.is_empty() || t == "-2" {
        return Action::Nothing;
    }
    let (parameter_steps, balanced) = split_commands(t);
    let internal_action = || {
        if balanced {
            Action::Internal(parameter_steps.iter().map(|step| parse_step(step)).collect())
        } else {
            Action::Internal(vec![Step::Unknown("Unclosed quotation mark".into())])
        }
    };
    if parameter_steps.first().and_then(|step| parameterized(step)).is_some() {
        return internal_action();
    }
    let first_step = parameter_steps.first().map_or(t, String::as_str);
    let (first, rest) = first_step.split_once(char::is_whitespace).map_or((first_step, ""), |(a, b)| (a, b.trim()));
    let lower = first.to_ascii_lowercase();
    let internal = lower.starts_with("cm_") || lower.starts_with("em_") || matches!(lower.as_str(), "cd" | "-12")
        || parameter_command_name(&lower)
        || first.chars().all(|c| c.is_ascii_digit());
    if internal {
        return internal_action();
    }
    let unquoted = t.trim_matches('"');
    if unquoted.to_ascii_lowercase().ends_with(".bar") {
        return Action::SubBar(PathBuf::from(crate::vfs::expand_env(unquoted)));
    }
    if first.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) && first.len() > 4 && !rest.is_empty() {
        // TC's capitalised commands (FTPOPEN, OPENTABS, SELECTFILES...).
        return Action::Internal(vec![Step::Unknown(first.to_string())]);
    }
    let (admin, line) = match t.strip_prefix('*') {
        Some(r) => (true, r.trim_start_matches('*').trim()),
        None => (false, t),
    };
    let (program, args) = crate::app::split_program(line);
    Action::Program { program: crate::vfs::expand_env(&program), args: args.to_string(), admin }
}

pub(crate) fn is_internal_line(line: &str) -> bool {
    let head = |step: &str| step.split(char::is_whitespace).next().unwrap_or_default().to_ascii_lowercase();
    let named = |name: &str| (name.starts_with("cm_") || name.starts_with("em_")) && !name.contains(['.', '/', '\\']);
    let first = line.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or_default().to_ascii_lowercase();
    if named(&first) || parameter_command_name(&first) || first == "-12"
        || first.bytes().all(|b| b.is_ascii_digit()) && commands::tc_command(&first).is_some()
    {
        return true;
    }
    if line.contains(',') {
        let (steps, _) = split_commands(line);
        if let Some(step) = steps.first() {
            return parameterized(step).is_some() || steps.len() > 1
                && (crate::commands::tc_command(&head(step)).is_some()
                    || head(step) == "cd" && (named(&head(&steps[1])) || !matches!(parse_step(&steps[1]), Step::Unknown(_))));
        }
    }
    parameterized(line).is_some()
}

fn parameter_command_name(lower: &str) -> bool {
    if matches!(lower, "ftpopen" | "openattributes" | "openlanguagefile" | "syncopen" | "multirename"
        | "loadlist" | "loadlist0" | "loadselection" | "zipfromlist" | "loadsearch" | "openbar"
        | "openbar1" | "openbar2" | "openbarmenu")
    {
        return true;
    }
    ["selectfiles", "opentabs", "appendtabs", "savetabs", "opencustomview", "savedetails", "saveselection"]
        .into_iter().any(|prefix| lower.strip_prefix(prefix).is_some_and(|suffix| suffix.bytes().all(|ch| ch.is_ascii_alphanumeric())))
}

/// Splits `cd "c:\a,b",cm_SelectAll` at the commas outside quotes.
fn split_commands(t: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut angle = 0;
    for c in t.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted && (angle > 0 || cur.trim_end().ends_with('=')) => {
                angle += 1;
                cur.push(c);
            }
            '>' if !quoted && angle > 0 => {
                angle -= 1;
                cur.push(c);
            }
            ',' if !quoted && angle == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    (out.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(), !quoted && angle == 0)
}

fn parse_step(s: &str) -> Step {
    if let Some(cmd) = parameterized(s) {
        return Step::Cmd(cmd);
    }
    let (name, arg) = s.split_once(char::is_whitespace).map_or((s, ""), |(a, b)| (a, b.trim()));
    let lower = name.to_ascii_lowercase();
    if lower == "cd" {
        return Step::Cd(crate::vfs::expand_env(arg.trim_matches('"')));
    }
    if lower == "cm_wait" || lower == "-12" {
        return arg.parse::<u64>().map_or_else(|_| Step::Unknown(s.into()), |delay| Step::Wait(delay.min(10_000)));
    }
    if lower.starts_with("em_") {
        return Step::Cmd(Cmd::UserCommand { name: name.into(), params: arg.into() });
    }
    // "cm_QuickFilter 1" brings back the last filter, like Ctrl+Shift+S.
    if (lower == "cm_quickfilter" || lower == "3019") && arg == "1" {
        return Step::Cmd(Cmd::QuickFilterLast);
    }
    match commands::tc_command(name) {
        Some(c) if arg.is_empty() => Step::Cmd(c.cmd.clone()),
        _ => Step::Unknown(s.to_owned()),
    }
}

pub(crate) fn parameterized(input: &str) -> Option<Cmd> {
    if input.trim().eq_ignore_ascii_case("OPENLANGUAGEFILE") {
        return Some(Cmd::OpenLanguageFile(String::new()));
    }
    if input.trim().eq_ignore_ascii_case("OPENATTRIBUTES") {
        return Some(Cmd::Attributes);
    }
    if input.trim().eq_ignore_ascii_case("ZIPFROMLIST") {
        return Some(Cmd::ZipFromList(String::new()));
    }
    let input = input.trim();
    let (name, value) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let raw = value.trim();
    let value = raw.strip_prefix('"').and_then(|initial| initial.strip_suffix('"'))
        .filter(|inside| !inside.contains('"')).unwrap_or(raw);
    let upper = name.to_ascii_uppercase();
    for (prefix, append) in [("OPENTABS", false), ("APPENDTABS", true)] {
        if let Some(suffix) = upper.strip_prefix(prefix) {
            let side = match suffix { "" => None, "L" => Some(crate::panel::Side::Left), "R" => Some(crate::panel::Side::Right), _ => return None };
            return Some(Cmd::LoadTabs { name: value.into(), side, append });
        }
    }
    if value.is_empty() { return None; }
    if let Some(entry) = commands::tc_command(name) {
        let letter = |value: &str| {
            let value = value.trim_end_matches(':');
            (value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic())
                .then(|| char::from(value.as_bytes()[0].to_ascii_uppercase()))
        };
        let drive = match entry.cmd {
            Cmd::DriveMenu(side) => Some(Some(side)),
            Cmd::DriveMenuSource => Some(None),
            _ => None,
        };
        if let Some(side) = drive {
            use crate::commands::PanelRef;
            let panel = side.map_or(PanelRef::Source, |side| match side {
                crate::panel::Side::Left => PanelRef::Left,
                crate::panel::Side::Right => PanelRef::Right,
            });
            let special = match value {
                "\\" => Some(Cmd::Root),
                "." => Some(Cmd::Parent),
                "[" => Some(Cmd::OpenSourcePlace(crate::win::places::Place::Network)),
                _ => None,
            };
            if let Some(special) = special {
                return Some(Cmd::PanelCommand(panel, Box::new(special)));
            }
            let letter = letter(value).or_else(|| {
                let ascii = value.parse::<u8>().ok()?;
                ascii.is_ascii_uppercase().then(|| char::from(ascii))
            })?;
            return Some(side.map_or(Cmd::GotoSourceDrive(letter), |side| Cmd::GotoDrive(side, letter)));
        }
        if matches!(entry.cmd, Cmd::SearchInDirectory { .. }) {
            return Some(Cmd::SearchInDirectory { drive: Some(letter(value)?) });
        }
        if let Cmd::ViewModesMenu(panel) = entry.cmd {
            return Some(match value.parse::<usize>() {
                Ok(index) => Cmd::NumberedViewMode(panel, index),
                Err(_) => Cmd::NamedViewMode(panel, value.into()),
            });
        }
        if let Cmd::ColumnSetAt(panel, _) = entry.cmd {
            return Some(Cmd::ColumnSetAt(panel, value.parse().ok()?));
        }
        if matches!(&entry.cmd, Cmd::View | Cmd::ViewLister(_) | Cmd::ViewInternal(_) | Cmd::ViewExternal) {
            let (options, path) = if let Some(raw) = raw.strip_prefix('/') {
                if entry.cmd == Cmd::ViewExternal { return None; }
                raw.split_once(char::is_whitespace).map_or((raw, ""), |(options, path)| (options, path.trim()))
            } else {
                ("", raw)
            };
            let path = if let Some(quoted) = path.strip_prefix('"') {
                quoted.strip_suffix('"').filter(|path| !path.contains('"'))?
            } else {
                if path.contains('"') { return None; }
                path
            };
            return Some(Cmd::ViewOptions { mode: Box::new(entry.cmd.clone()), options: options.into(), path: path.into() });
        }
        if let Cmd::ThumbnailZoom { increase, .. } = entry.cmd {
            let percent = value.parse::<u16>().ok().filter(|n| *n > 0)?;
            return Some(Cmd::ThumbnailZoom { increase, percent: Some(percent) });
        }
        if matches!(entry.cmd, Cmd::DriveByIndex(_)) {
            return Some(Cmd::DriveByIndex(value.parse().ok()?));
        }
        if matches!(entry.cmd, Cmd::CompareDirs | Cmd::CompareDirectoryOptions { .. }) {
            let mode = value.parse::<u8>().ok().filter(|mode| *mode <= 2)?;
            return Some(Cmd::CompareDirectoryOptions { recursive: entry.id == 536, mode });
        }
    }
    if raw.starts_with('/') && let Some(entry) = commands::tc_command(name)
        && matches!(entry.cmd, Cmd::Copy | Cmd::Move)
    {
        return Some(Cmd::TransferOptions { moving: entry.cmd == Cmd::Move, switches: TransferSwitches::parse(raw)? });
    }
    if raw.starts_with('/') && commands::tc_command(name).is_some_and(|entry| entry.cmd == Cmd::CreateShortcuts) {
        let options = TransferSwitches::parse(raw)?;
        return (options.verify.is_none() && options.permissions.is_none() && options.relative.is_none()
            && options.background.is_none() && !options.skip_unreadable && !options.overwrite_protected
            && !options.all_target_folders).then_some(Cmd::ShortcutOptions(options));
    }
    if raw.starts_with('/') && let Some(entry) = commands::tc_command(name)
        && matches!(entry.cmd, Cmd::MkDir | Cmd::MkDirOther)
    {
        return Some(Cmd::FolderOptions { other: entry.cmd == Cmd::MkDirOther, switches: FolderSwitches::parse(raw)? });
    }
    if raw.starts_with('/') && commands::tc_command(name).is_some_and(|entry| entry.cmd == Cmd::Edit) {
        return Some(Cmd::EditOptions(EditSwitches::parse(raw)?));
    }
    if raw.starts_with('/') && let Some(entry) = commands::tc_command(name)
        && matches!(entry.cmd, Cmd::Pack | Cmd::MovePack | Cmd::Unpack)
    {
        return Some(Cmd::ArchiveOptions { unpack: entry.cmd == Cmd::Unpack, moving: entry.cmd == Cmd::MovePack, args: raw.into() });
    }
    if let Ok(parameter) = value.parse::<i32>()
        && let Some(entry) = commands::tc_command(name)
    {
        let (panel, cmd) = match &entry.cmd {
            Cmd::PanelCommand(side, inner) => (Some(*side), inner.as_ref()),
            other => (None, other),
        };
        if *cmd == Cmd::EditNew {
            return match parameter {
                0 => Some(Cmd::EditNew),
                1 => Some(Cmd::CreateNewFile),
                _ => None,
            };
        }
        if *cmd == Cmd::DirectorySortByName(None) {
            return match parameter {
                0 => Some(cmd.clone()),
                -1 | 1 | 2 => Some(Cmd::DirectorySortByName(Some(parameter == 1))),
                _ => None,
            };
        }
        if let Cmd::ActivateTab(panel, _) = cmd {
            return Some(match parameter {
                0 => entry.cmd.clone(),
                n if n > 0 => Cmd::ActivateTab(*panel, n as usize - 1),
                n => Cmd::ActivateTabFromEnd(*panel, n.unsigned_abs() as usize),
            });
        }
        if let Cmd::LastCustomFilter(panel) = cmd {
            return match parameter {
                0 => Some(entry.cmd.clone()),
                8 | 9 => Some(Cmd::StoreFilter { panel: *panel, restore: parameter == 9 }),
                _ => None,
            };
        }
        if entry.id == 540 {
            return match parameter {
                0 => Some(Cmd::Reread),
                1..=3 => Some(Cmd::RereadWithOptions { icons: parameter & 1 != 0, view: parameter & 2 != 0 }),
                _ => None,
            };
        }
        if matches!(entry.id, 909 | 910) {
            return match entry.id {
                909 if (-100..=100).contains(&parameter) => Some(Cmd::SplitFromSource { percent: parameter, relative: true }),
                910 if (0..=100).contains(&parameter) => Some(Cmd::SplitFromSource { percent: parameter, relative: false }),
                _ => None,
            };
        }
        if matches!(cmd, Cmd::ToggleFileColors | Cmd::ToggleIgnoreList | Cmd::SetWatchDirs(None)) {
            return match parameter {
                0 => Some(cmd.clone()),
                -1 | 1 | 2 => Some(match cmd {
                    Cmd::ToggleFileColors => Cmd::SetFileColors(parameter == 1),
                    Cmd::ToggleIgnoreList => Cmd::SetIgnoreList(parameter == 1),
                    _ => Cmd::SetWatchDirs(Some(parameter == 1)),
                }),
                _ => None,
            };
        }
        if let Cmd::MarkFromCursor { count: Some(_), selected, .. } = cmd {
            return (parameter > 0).then_some(Cmd::MarkFromCursor {
                stride: 1, count: Some(parameter as usize), folders: None, selected: *selected,
            });
        }
        if matches!(entry.id, 523 | 524 | 3301..=3306) {
            if parameter == 0 { return Some(entry.cmd.clone()); }
            let (folders, selected) = match cmd {
                Cmd::MarkEntries { folders, selected } => (*folders, *selected),
                Cmd::SelectAll => (None, Some(true)),
                Cmd::UnselectAll => (None, Some(false)),
                Cmd::UnselectConfigured => return Some(Cmd::UnselectConfiguredFromCursor(parameter)),
                _ => return None,
            };
            return Some(Cmd::MarkFromCursor { stride: parameter, count: None, folders, selected });
        }
        if let Cmd::ToggleVisibility(item) = cmd {
            return match parameter {
                0 => Some(cmd.clone()),
                -1 | 1 | 2 => Some(Cmd::SetVisibility(*item, parameter == 1)),
                4..=6 => Some(Cmd::SetSessionVisibility(*item, (parameter != 4).then_some(parameter == 5))),
                _ => None,
            };
        }
        if let Cmd::MoveFileCursor(cursor) = cmd {
            use crate::commands::FileCursor;
            let offset = usize::try_from(parameter).ok()?;
            return match cursor {
                FileCursor::FirstEntry(_) => Some(Cmd::MoveFileCursor(FileCursor::FirstEntry(offset))),
                FileCursor::FirstFile(_) => Some(Cmd::MoveFileCursor(FileCursor::FirstFile(offset))),
                _ => None,
            };
        }
        if *cmd == Cmd::SyncChangeDir && matches!(parameter, -1 | 1 | 2) {
            return Some(Cmd::SetSyncChangeDir(parameter == 1));
        }
        if matches!(cmd, Cmd::QuickView | Cmd::QuickViewSeparate | Cmd::QuickViewBuiltin { .. }) {
            return match parameter {
                0 => Some(entry.cmd.clone()),
                -1 | 1 | 2 => Some(Cmd::SetQuickView {
                    separate: matches!(cmd, Cmd::QuickViewSeparate | Cmd::QuickViewBuiltin { separate: true }),
                    enabled: parameter == 1,
                    builtin: matches!(cmd, Cmd::QuickViewBuiltin { .. }),
                }),
                _ => None,
            };
        }
        if *cmd == Cmd::ToggleStackedPanels {
            return match parameter {
                0 => Some(entry.cmd.clone()),
                -1 | 1 | 2 => Some(Cmd::SetStackedPanels(parameter == 1)),
                _ => None,
            };
        }
        if matches!(cmd, Cmd::Comments(_) | Cmd::Thumbnails) {
            let (panel, view) = if let Cmd::Comments(panel) = cmd { (*panel, crate::config::ViewMode::Comments) }
                else { (panel.unwrap_or(crate::commands::PanelRef::Source), crate::config::ViewMode::Thumbs) };
            return matches!(parameter, -1..=2).then_some(Cmd::SetPanelView {
                panel, view, enabled: (parameter != 0).then_some(parameter == 1),
            });
        }
        if let Cmd::QuickViewAt { panel, builtin, enabled: None } = cmd {
            return match parameter {
                0 => Some(entry.cmd.clone()),
                -1 | 1 | 2 => Some(Cmd::QuickViewAt { panel: *panel, builtin: *builtin, enabled: Some(parameter == 1) }),
                _ => None,
            };
        }
        if matches!(cmd, Cmd::BranchView | Cmd::SetBranchView { .. }) && matches!(parameter, -1..=2) {
            if parameter == 0 { return Some(entry.cmd.clone()); }
            let mode = Cmd::SetBranchView {
                selected_only: matches!(cmd, Cmd::SetBranchView { selected_only: true, .. }),
                enabled: Some(parameter == 1),
            };
            return Some(panel.map_or_else(|| mode.clone(), |side| Cmd::PanelCommand(side, Box::new(mode.clone()))));
        }
        if matches!(cmd, Cmd::SortBy(_) | Cmd::ReverseSort | Cmd::SortColumnNumber(_)) {
            let valid = match cmd {
                Cmd::SortBy(_) => matches!(parameter, 0..=2 | 4..=6 | 8 | 9),
                Cmd::ReverseSort => matches!(parameter, -1..=2 | 8 | 9),
                _ => (0..=15).contains(&parameter),
            };
            if !valid { return None; }
            let action = Cmd::SortParameter(Box::new(cmd.clone()), parameter);
            return Some(if let Some(p) = panel { Cmd::PanelCommand(p, Box::new(action)) } else { action });
        }
    }
    if let Some(suffix) = upper.strip_prefix("OPENCUSTOMVIEW") {
        let panels = match suffix { "" | "S" => 'S', "L" => 'L', "R" => 'R', "T" => 'T', "B" => 'B', _ => return None };
        return Some(Cmd::OpenNamedColumnSet { name: value.into(), panels });
    }
    if let Some(suffix) = upper.strip_prefix("SELECTFILES").filter(|suffix| !suffix.is_empty()) {
        if !suffix.bytes().enumerate().all(|(index, flag)| b"DBULRTS".contains(&flag)
            && !suffix.as_bytes()[..index].contains(&flag))
            || suffix.chars().filter(|flag| matches!(flag, 'L' | 'R' | 'T')).count() > 1
            || suffix.contains('D') && suffix.contains('B')
        {
            return None;
        }
        return Some(Cmd::SelectBySpecOnPanels { spec: raw.into(), flags: suffix.into() });
    }
    if let Some(suffix) = upper.strip_prefix("SAVETABS") {
        let both = suffix.starts_with('2');
        let side = match suffix.trim_start_matches('2') {
            "" => None, "L" => Some(crate::panel::Side::Left), "R" => Some(crate::panel::Side::Right), _ => return None,
        };
        return Some(Cmd::SaveTabs { name: value.into(), side, both });
    }
    if let Some((details, flags)) = upper.strip_prefix("SAVEDETAILS").map(|flags| (true, flags))
        .or_else(|| upper.strip_prefix("SAVESELECTION").map(|flags| (false, flags)))
    {
        let (headers, encoding) = if details { flags.strip_prefix('H').map_or((false, flags), |rest| (true, rest)) } else { (false, flags) };
        if matches!(encoding, "" | "A" | "W") {
            return Some(Cmd::SaveFileSelection { name: value.into(), details, ansi: encoding == "A", headers });
        }
    }
    Some(match upper.as_str() {
        "FTPOPEN" => Cmd::OpenNamedSite(value.into()),
        "OPENATTRIBUTES" => Cmd::AttributeOptions(raw.into()),
        "OPENLANGUAGEFILE" => Cmd::OpenLanguageFile(value.into()),
        "SYNCOPEN" => Cmd::SyncOpen(value.into()),
        "MULTIRENAME" => Cmd::MultiRenamePreset(value.into()),
        "LOADLIST" | "LOADLIST0" => Cmd::LoadFileList { name: value.into(), quiet: name.ends_with('0') },
        "LOADSELECTION" => Cmd::LoadFileSelection(value.into()),
        "ZIPFROMLIST" => Cmd::ZipFromList(raw.into()),
        "SELECTFILES" => Cmd::SelectBySpec(raw.into()),
        "LOADSEARCH" => Cmd::LoadSearchPreset(value.into()),
        "OPENBAR" | "OPENBAR1" | "OPENBAR2" | "OPENBARMENU" => Cmd::OpenButtonBar {
            name: value.into(), kind: if upper.ends_with('2') { BarKind::Vertical } else { BarKind::Main },
            popup: upper == "OPENBARMENU",
        },
        _ => return None,
    })
}

/// Where a button's picture comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum IconSource {
    Painted(Icon),
    /// An icon resource in a file (`index` as in ExtractIcon: negative
    /// numbers are resource ids).
    File(PathBuf, i32),
    /// The shell's icon for a file type (`@name.ext`).
    FileType(String),
}

pub fn icon_source(b: &BarButton) -> IconSource {
    let spec = crate::vfs::expand_env(b.icon.trim());
    let fallback = || match b.action() {
        Action::Internal(steps) => match steps.first() {
            Some(Step::Cmd(c)) => IconSource::Painted(cmd_icon(c).unwrap_or(Icon::Command)),
            Some(Step::Cd(_)) => IconSource::Painted(Icon::Folder),
            _ => IconSource::Painted(Icon::Command),
        },
        Action::SubBar(_) => IconSource::Painted(Icon::Menu),
        Action::Program { program, .. } => match resolve_file(&program) {
            Some(p) => IconSource::File(p, 0),
            None => IconSource::Painted(Icon::Command),
        },
        Action::Nothing => IconSource::Painted(Icon::Command),
    };
    if spec.is_empty() {
        return fallback();
    }
    if let Some(ext) = spec.strip_prefix('@') {
        return IconSource::FileType(ext.to_string());
    }
    let (file, index) = match spec.rsplit_once(',') {
        Some((f, i)) if i.trim().parse::<i32>().is_ok() => (f.trim(), i.trim().parse().unwrap()),
        _ => (spec.as_str(), 0),
    };
    let file = file.trim_matches('"');
    let base = Path::new(file).file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if base == "wcmicons.dll" {
        // TC's icon library: use our own drawing of the same picture.
        return match wcm_icon(index) {
            Some(icon) => IconSource::Painted(icon),
            None => fallback(),
        };
    }
    match resolve_file(file) {
        Some(p) => IconSource::File(p, index),
        None => fallback(),
    }
}

/// An existing file for a name that may rely on the search path.
fn resolve_file(name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(name);
    if p.is_file() {
        return Some(p);
    }
    if p.is_absolute() {
        return None;
    }
    crate::win::find_on_path(name, None)
}

/// MCommander's picture for an internal command.
pub fn cmd_icon(cmd: &Cmd) -> Option<Icon> {
    use Cmd::*;
    Some(match cmd {
        Reread => Icon::Refresh,
        Brief => Icon::Brief,
        Full => Icon::Full,
        Thumbnails => Icon::Thumbs,
        QuickView => Icon::QuickView,
        BranchView => Icon::Branch,
        InvertSelection => Icon::Invert,
        HistoryBack => Icon::Back,
        HistoryForward => Icon::Forward,
        Pack | MovePack => Icon::Pack,
        Unpack | TestArchive => Icon::Unpack,
        Search => Icon::Search,
        MultiRename => Icon::MultiRename,
        SyncDirs | CompareDirs | CompareContent => Icon::Compare,
        CopyNames | CopyFullNames | CopyDetails => Icon::CopyNames,
        ToggleHidden => Icon::Hidden,
        ToggleTheme => Icon::Theme,
        OpenTerminal => Icon::Terminal,
        View => Icon::View,
        Edit | EditNew => Icon::Edit,
        Copy | CopySame | ClipCopy => Icon::Copy,
        Move | Rename | ClipCut => Icon::Move,
        MkDir => Icon::MkDir,
        Delete | DeleteNow => Icon::Delete,
        Hotlist | AddToHotlist | ConfigureHotlist => Icon::Hotlist,
        FtpConnect | FtpNew | FtpDisconnect | MapNetworkDrive | DisconnectNetworkDrive | NetworkDrives => Icon::Network,
        Parent | Root => Icon::ParentDir,
        OpenDesktop | OpenExplorer => Icon::Folder,
        CdTree | SeparateTree(_) | SwitchSeparateTree | ToggleSeparateTree(_) | FocusTree(_) | ToggleTreeFocus => Icon::Tree,
        Options | ConfigureBar(_) | ImportTc | SaveSettings => Icon::Gear,
        _ => return None,
    })
}

/// Our drawing for an icon of Total Commander's wcmicons.dll, by index.
fn wcm_icon(index: i32) -> Option<Icon> {
    Some(match index {
        0 => Icon::Refresh,
        1 | 2 | 51 | 76..=78 => Icon::Tree,
        3 => Icon::Brief,
        4 => Icon::Full,
        11 => Icon::Invert,
        14 | 34 => Icon::Gear,
        15 => Icon::ParentDir,
        16 | 17 | 53 | 54 => Icon::Network,
        18 => Icon::Back,
        19 => Icon::Forward,
        22 => Icon::QuickView,
        26 => Icon::Thumbs,
        27 => Icon::View,
        28 => Icon::Edit,
        29 => Icon::MkDir,
        30 => Icon::Pack,
        31 | 60 => Icon::Unpack,
        32 | 63 => Icon::Move,
        35 | 48 | 49 => Icon::Compare,
        45 | 59 => Icon::CopyNames,
        46 => Icon::MultiRename,
        47 => Icon::Search,
        50 => Icon::Branch,
        62 => Icon::Copy,
        64 => Icon::Delete,
        79 => Icon::Hidden,
        _ => return None,
    })
}

/// The pictures offered for `wcmicons.dll`, each under its first TC number.
pub fn wcm_icons() -> Vec<(i32, Icon)> {
    let mut out: Vec<(i32, Icon)> = Vec::new();
    for i in 0..100 {
        if let Some(icon) = wcm_icon(i).filter(|icon| !out.iter().any(|(_, o)| o == icon)) {
            out.push((i, icon));
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ButtonBar {
    pub buttons: Vec<BarButton>,
    pub(crate) button_size: Option<u16>,
}

impl ButtonBar {
    pub(crate) const BUTTON_SIZES: std::ops::RangeInclusive<u16> = 16..=64;
    pub(crate) const BUTTON_SIZE_STEP: u16 = 2;

    pub(crate) fn button_size(&self, kind: BarKind) -> f32 {
        f32::from(self.button_size.unwrap_or_else(|| kind.default_button_size()))
    }

    pub fn from_ini(ini: &Ini) -> ButtonBar {
        let sec = "Buttonbar";
        let count = ini.get_i64(sec, "Buttoncount").unwrap_or(0).clamp(0, MAX_BUTTONS as i64) as usize;
        let get = |k: &str, i: usize| ini.get(sec, &format!("{k}{i}")).unwrap_or("").to_string();
        let buttons = (1..=count)
            .map(|i| BarButton {
                cmd: get("cmd", i),
                params: get("param", i),
                path: get("path", i),
                icon: get("button", i),
                tip: get("menu", i),
                iconic: get("iconic", i).trim().parse().unwrap_or(0),
            })
            .collect();
        let button_size = ini.get_i64(sec, "MCommanderButtonSize")
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| Self::BUTTON_SIZES.contains(value));
        ButtonBar { buttons, button_size }
    }

    pub fn to_ini(&self) -> Ini {
        let mut ini = Ini::default();
        let sec = "Buttonbar";
        ini.set(sec, "Buttoncount", self.buttons.len());
        if let Some(size) = self.button_size {
            ini.set(sec, "MCommanderButtonSize", size);
        }
        for (n, b) in self.buttons.iter().enumerate() {
            let i = n + 1;
            ini.set(sec, &format!("button{i}"), &b.icon);
            for (k, v) in [("cmd", &b.cmd), ("param", &b.params), ("path", &b.path), ("menu", &b.tip)] {
                if !v.is_empty() {
                    ini.set(sec, &format!("{k}{i}"), v);
                }
            }
            if b.iconic != 0 {
                ini.set(sec, &format!("iconic{i}"), b.iconic);
            }
        }
        ini
    }

    pub fn load(path: &Path) -> std::io::Result<ButtonBar> {
        Ini::load(path).map(|ini| ButtonBar::from_ini(&ini))
    }

    /// Writes the bar as UTF-16 with a byte order mark, which Total Commander
    /// reads too.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let text = self.to_ini().to_string().replace('\n', "\r\n");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let (mut output, staged) = crate::archive::temp_output(dir)?;
        output.write_all(&bytes)?;
        output.sync_all()?;
        drop(output);
        crate::safe_output::replace(&staged, path)
    }

    /// The bar under the menu when none has been configured.
    pub fn default_main() -> ButtonBar {
        let sep = BarButton::default;
        let c = BarButton::command;
        let buttons = vec![
            c("cm_RereadSource"),
            sep(),
            c("cm_SrcShort"),
            c("cm_SrcLong"),
            c("cm_SrcThumbs"),
            c("cm_SrcQuickView"),
            sep(),
            c("cm_DirBranch"),
            sep(),
            c("cm_ExchangeSelection"),
            sep(),
            c("cm_GoToPreviousDir"),
            c("cm_GoToNextDir"),
            sep(),
            c("cm_PackFiles"),
            c("cm_UnpackFiles"),
            sep(),
            c("cm_SearchFor"),
            c("cm_MultiRenameFiles"),
            c("cm_FileSync"),
            c("cm_CopyFullNamesToClip"),
            sep(),
            c("cm_SwitchHidSys"),
            c("cm_DirectoryHotlist"),
            c("cm_FtpConnect"),
            sep(),
            c("cm_ExecuteDOS"),
            BarButton { cmd: "notepad.exe".into(), icon: "notepad.exe".into(), tip: "Notepad".into(), ..Default::default() },
            sep(),
            c("cm_SwitchDarkMode"),
        ];
        ButtonBar { buttons, ..Default::default() }
    }

    /// The bar between the panels when none has been configured.
    pub fn default_vertical() -> ButtonBar {
        let c = BarButton::command;
        let buttons = vec![
            c("-2"),
            c("-2"),
            c("cm_List"),
            c("cm_Edit"),
            c("cm_Copy"),
            c("cm_RenMov"),
            BarButton::default(),
            c("cm_PackFiles"),
            c("cm_MkDir"),
            c("cm_Delete"),
        ];
        ButtonBar { buttons, ..Default::default() }
    }

    pub fn default_for(kind: BarKind) -> ButtonBar {
        match kind {
            BarKind::Main => ButtonBar::default_main(),
            BarKind::Vertical => ButtonBar::default_vertical(),
        }
    }

    /// Replaces `%COMMANDER_PATH%` (TC's program folder) in all fields, for
    /// bars imported from Total Commander.
    pub fn resolve_commander_path(&mut self, tc_dir: &str) {
        let tc_dir = tc_dir.trim_end_matches('\\');
        for b in &mut self.buttons {
            for f in [&mut b.cmd, &mut b.params, &mut b.path, &mut b.icon] {
                *f = replace_ci(f, "%COMMANDER_PATH%", tc_dir);
            }
        }
    }
}

fn replace_ci(s: &str, pat: &str, with: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let pat = pat.to_ascii_lowercase();
    let mut out = String::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&pat) {
        out.push_str(&s[from..from + i]);
        out.push_str(with);
        from += i + pat.len();
    }
    out.push_str(&s[from..]);
    out
}

/// Total Commander's main and vertical bar files for a `wincmd.ini`.
pub fn tc_bar_files(tc_ini: &Path, ini: &Ini) -> [Option<PathBuf>; 2] {
    let tc_dir = tc_program_dir(ini);
    let ini_dir = tc_ini.parent().map(Path::to_path_buf);
    let find = |section: &str, default: &str| -> Option<PathBuf> {
        if let Some(v) = ini.get(section, "Buttonbar").filter(|v| !v.trim().is_empty()) {
            let v = replace_ci(v.trim(), "%COMMANDER_PATH%", tc_dir.as_deref().unwrap_or(""));
            let mut p = PathBuf::from(crate::vfs::expand_env(&v));
            if p.is_relative() {
                if let Some(d) = &tc_dir {
                    p = Path::new(d).join(p);
                }
            }
            return p.is_file().then_some(p);
        }
        // Without a setting TC uses its copy next to wincmd.ini, else the one in its folder.
        [ini_dir.clone(), tc_dir.as_ref().map(PathBuf::from)].into_iter().flatten().map(|d| d.join(default)).find(|p| p.is_file())
    };
    [find("Buttonbar", "default.bar"), find("ButtonbarVertical", "vertical.bar")]
}

/// Total Commander's program folder (`%COMMANDER_PATH%`).
pub fn tc_program_dir(ini: &Ini) -> Option<String> {
    std::env::var("COMMANDER_PATH")
        .ok()
        .or_else(|| ini.get("Configuration", "InstallDir").map(str::to_string))
        .filter(|d| !d.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TC_BAR: &str = "[Buttonbar]\r\nButtoncount=6\r\nbutton1=wcmicons.dll\r\ncmd1=cm_Rereadsource\r\nbutton2=\r\nbutton3=wcmicons.dll,62\r\ncmd3=cm_Copy\r\nbutton4=notepad.exe\r\ncmd4=notepad.exe\r\nparam4=%P%N\r\nmenu4=Notepad|edit||view\r\niconic4=1\r\nbutton5=\r\ncmd5=-2\r\nbutton6=%COMMANDER_PATH%\\tools.ico\r\ncmd6=cd \"c:\\a,b\",cm_SelectAll,cm_wait 200,cm_NoSuchThing\r\n";

    #[test]
    fn reads_total_commander_bars() {
        let bar = ButtonBar::from_ini(&Ini::parse(TC_BAR));
        assert_eq!(bar.button_size(BarKind::Main), 30.0);
        assert_eq!(bar.button_size(BarKind::Vertical), 28.0);
        assert_eq!(bar.buttons.len(), 6);
        assert_eq!(bar.buttons[0].action(), Action::Internal(vec![Step::Cmd(Cmd::Reread)]));
        assert!(bar.buttons[1].is_separator());
        assert_eq!(icon_source(&bar.buttons[2]), IconSource::Painted(Icon::Copy));
        assert_eq!(bar.buttons[3].params, "%P%N");
        assert_eq!(bar.buttons[3].iconic, 1);
        assert_eq!(bar.buttons[3].tooltip(), "Notepad\nedit|view");
        assert!(matches!(bar.buttons[3].action(), Action::Program { ref program, admin: false, .. } if program == "notepad.exe"));
        assert!(bar.buttons[4].is_break());
        assert_eq!(
            bar.buttons[5].action(),
            Action::Internal(vec![Step::Cd(r"c:\a,b".into()), Step::Cmd(Cmd::SelectAll), Step::Wait(200), Step::Unknown("cm_NoSuchThing".into())])
        );
    }

    #[test]
    fn button_size_round_trips_without_changing_the_bar_commands() {
        let mut ini = Ini::parse(TC_BAR);
        let original = ButtonBar::from_ini(&ini);
        for invalid in ["-1", "15", "65", "65584", "invalid"] {
            ini.set("Buttonbar", "MCommanderButtonSize", invalid);
            assert_eq!(ButtonBar::from_ini(&ini), original);
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("custom.bar");
        for size in [16_u16, 33, 48, 64] {
            ini.set("Buttonbar", "MCommanderButtonSize", size);
            let bar = ButtonBar::from_ini(&ini);
            assert_eq!(bar.button_size(BarKind::Main), f32::from(size));
            assert_eq!(bar.buttons, original.buttons);
            bar.save(&file).unwrap();
            assert_eq!(ButtonBar::load(&file).unwrap(), bar);
        }
    }

    #[test]
    fn command_chain_rejects_unsupported_parameters_without_dropping_them() {
        assert_eq!(
            parse_action("cm_ClearAll, cm_Copy /unsupported, cm_Wait typo"),
            Action::Internal(vec![Step::Cmd(Cmd::UnselectAll), Step::Unknown("cm_Copy /unsupported".into()), Step::Unknown("cm_Wait typo".into())])
        );
        assert_eq!(
            parse_action("cm_SwitchSys 1, 2909 -1"),
            Action::Internal(vec![
                Step::Cmd(Cmd::SetVisibility(crate::commands::Visibility::System, true)),
                Step::Cmd(Cmd::SetVisibility(crate::commands::Visibility::Status, false)),
            ])
        );
    }

    #[test]
    fn button_clipboard_round_trips_total_commander_format() {
        let button = BarButton {
            cmd: r#""D:\Программы с пробелами\tool.exe" --verbose"#.into(),
            params: "%P%N".into(),
            path: r"D:\Рабочая папка".into(),
            icon: r"D:\Значки\tools.dll,2".into(),
            tip: "Текст|подсказки".into(),
            iconic: -1,
        };
        let text = button.clipboard_text().unwrap();
        assert_eq!(text.split("\r\n").count(), 8);
        assert!(text.starts_with("TOTALCMD#BAR#DATA\r\n"));
        assert_eq!(BarButton::from_clipboard_text(&text), Some(button.clone()));
        assert_eq!(BarButton::from_clipboard_text(&text.replace("\r\n", "\n")), Some(button));
        let by_number = "TOTALCMD#BAR#DATA\r\n\r\n\r\n\r\nRefresh\r\n\r\n\r\n540";
        assert_eq!(BarButton::from_clipboard_text(by_number).unwrap().action(),
            Action::Internal(vec![Step::Cmd(Cmd::Reread)]));
        assert!(BarButton::from_clipboard_text("other clipboard text").is_none());
        let oversized = BarButton { tip: "x".repeat(MAX_CLIPBOARD_UNITS), ..BarButton::command("notepad.exe") };
        assert!(oversized.clipboard_text().is_none());
    }

    #[test]
    fn round_trips_through_bar_file() {
        let mut bar = ButtonBar::from_ini(&Ini::parse(TC_BAR));
        bar.resolve_commander_path(r"C:\Program Files\totalcmd\");
        assert_eq!(bar.buttons[5].icon, r"C:\Program Files\totalcmd\tools.ico");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.bar");
        bar.save(&path).unwrap();
        assert_eq!(&std::fs::read(&path).unwrap()[..2], &[0xFF, 0xFE]);
        assert_eq!(ButtonBar::load(&path).unwrap(), bar);
        assert_eq!(ButtonBar::from_ini(&ButtonBar::default_main().to_ini()), ButtonBar::default_main());
    }

    #[test]
    fn parses_programs_and_sub_bars() {
        assert_eq!(
            parse_action(r#"*"C:\Tools\my app.exe" -x"#),
            Action::Program { program: r"C:\Tools\my app.exe".into(), args: "-x".into(), admin: true }
        );
        assert_eq!(parse_action(r"d:\bars\tools.bar"), Action::SubBar(PathBuf::from(r"d:\bars\tools.bar")));
        assert_eq!(parse_action("OPENBARMENU extra.bar"), Action::Internal(vec![Step::Cmd(Cmd::OpenButtonBar {
            name: "extra.bar".into(), kind: BarKind::Main, popup: true,
        })]));
        assert_eq!(parse_action("905"), Action::Internal(vec![Step::Cmd(Cmd::Copy)]));
        assert_eq!(parse_action("FTPOPEN mysite"), Action::Internal(vec![Step::Cmd(Cmd::OpenNamedSite("mysite".into()))]));
        assert_eq!(parse_action(""), Action::Nothing);
    }

    #[test]
    fn default_bars_use_known_commands() {
        for kind in [BarKind::Main, BarKind::Vertical] {
            for b in ButtonBar::default_for(kind).buttons.iter().filter(|b| !b.is_spacer()) {
                if let Action::Internal(steps) = b.action() {
                    assert!(steps.iter().all(|s| matches!(s, Step::Cmd(_))), "{}", b.cmd);
                    assert!(matches!(icon_source(b), IconSource::Painted(i) if i != Icon::Command), "{}", b.cmd);
                }
            }
        }
        assert_eq!(describe(&Cmd::Copy), "Copy (F5)");
    }

    #[test]
    fn every_tc_command_name_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in commands::tc_commands() {
            assert!(seen.insert(c.name.to_ascii_lowercase()), "{}", c.name);
            assert!(c.name.starts_with("cm_"));
        }
        assert_eq!(commands::tc_command("CM_COPY").map(|c| c.id), Some(905));
    }
}
