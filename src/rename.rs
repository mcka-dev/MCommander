//! Multi-Rename Tool (Ctrl+M): rename masks with placeholders, search and
//! replace (optionally regex), case conversion and a counter, with preview.

use crate::theme::Palette;
use crate::vfs::FileEntry;
use egui::{RichText, Ui};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    Unchanged,
    Lower,
    Upper,
    FirstUpper,
    WordsUpper,
}

impl CaseMode {
    const ALL: [CaseMode; 5] = [Self::Unchanged, Self::Lower, Self::Upper, Self::FirstUpper, Self::WordsUpper];
    fn label(self) -> &'static str {
        match self {
            Self::Unchanged => "Unchanged",
            Self::Lower => "lowercase",
            Self::Upper => "UPPERCASE",
            Self::FirstUpper => "First letter uppercase",
            Self::WordsUpper => "First Of Each Word Uppercase",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Rules {
    pub name_mask: String,
    pub ext_mask: String,
    pub search: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub case: CaseMode,
    pub counter_start: i64,
    pub counter_step: i64,
    pub counter_digits: usize,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            name_mask: "[N]".into(),
            ext_mask: "[E]".into(),
            search: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
            case: CaseMode::Unchanged,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 1,
        }
    }
}

pub enum RenameResult {
    Open,
    Close,
    Done { message: String, changed: usize },
    Error(String),
    EditNames(PathBuf),
}

pub(crate) fn import_tc_profiles(source: &crate::ini::Ini, profiles: &mut crate::ini::Ini, mut note: impl FnMut(&str, &str)) {
    let Some(section) = source.section("Rename") else { return };
    for (key, params) in &section.entries {
        let Some((name, suffix)) = key.rsplit_once('_') else { continue };
        if !suffix.eq_ignore_ascii_case("params") || name.trim().is_empty() { continue; }
        let destination = format!("RenameProfile:{name}");
        let mask_key = format!("{name}_name");
        let ext_key = format!("{name}_ext");
        let search_key = format!("{name}_search");
        let replace_key = format!("{name}_replace");
        let mask = section.get(&mask_key);
        let extension = section.get(&ext_key);
        let read_mask = |value: &str| value.trim().strip_prefix('"').and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value.trim()).to_owned();
        let mut blocks = params.trim().split('|');
        let case = blocks.next();
        let mut number = || blocks.next().and_then(|value| value.parse::<i32>().ok());
        let (Some(start), Some(step), Some(digits)) = (number(), number(), number()) else {
            note(key, "Skipped rename profile with an invalid counter");
            continue;
        };
        let flags: Vec<_> = blocks.collect();
        // RegEx profile exported by Total Commander 11.58.
        let regex = flags == ["1", "0", "0", "0", "1"];
        let search = section.get(&search_key).map(read_mask).unwrap_or_default();
        let replace = section.get(&replace_key).map(read_mask).unwrap_or_default();
        let prefix = format!("{name}_");
        let unsupported_fields = section.entries.iter().any(|(field, value)| {
            let Some(head) = field.get(..prefix.len()) else { return false };
            head.eq_ignore_ascii_case(&prefix) && !value.is_empty()
                && ![key, &mask_key, &ext_key, &search_key, &replace_key].iter().any(|known| field.eq_ignore_ascii_case(known))
                && !field[prefix.len()..].rsplit_once('_').is_some_and(|(nested, _)| section.get(&format!("{prefix}{nested}_params")).is_some())
        });
        if case != Some("0") || !(1..=10).contains(&digits) || unsupported_fields
            || if regex {
                search.is_empty() || crate::tc_regex::build(&search, false).is_err()
            } else {
                !search.is_empty() || !replace.is_empty() || flags.iter().any(|flag| !matches!(*flag, "" | "0"))
            }
        {
            note(key, "Skipped rename profile with unsupported search, case conversion or counter settings");
            continue;
        }
        let (Some(mask), Some(extension)) = (mask.map(read_mask), extension.map(read_mask)) else {
            note(key, "Skipped rename profile with missing name or extension mask");
            continue;
        };
        if ![&mask, &extension].into_iter().all(|mask| {
            let mut rest = mask.as_str();
            while let Some((_, tail)) = rest.split_once('[') {
                if let Some(after_escape) = tail.strip_prefix('[') {
                    rest = after_escape;
                } else if let Some((tag, after)) = tail.split_once(']')
                    && supported_tc_tag(tag)
                {
                    rest = after;
                } else {
                    return false;
                }
            }
            true
        }) {
            note(key, "Skipped rename profile with unsupported mask placeholders");
            continue;
        }
        if name.eq_ignore_ascii_case("<Default>") || profiles.section(&destination).is_some() {
            note(key, "Kept existing rename profile");
            continue;
        }
        let mut tool = RenameTool::new(Vec::new());
        tool.rules.name_mask = mask;
        tool.rules.ext_mask = extension;
        tool.rules.counter_start = i64::from(start);
        tool.rules.counter_step = i64::from(step);
        tool.rules.counter_digits = digits as usize;
        tool.rules.regex = regex;
        tool.rules.search = search;
        tool.rules.replace = replace;
        tool.save_profile(profiles, &destination);
        note(key, "Imported rename profile");
        note(&mask_key, "Used rename mask");
        note(&ext_key, "Used extension mask");
    }
}

fn supported_tc_tag(tag: &str) -> bool {
    let mut chars = tag.chars();
    let head = chars.next();
    let spec = chars.as_str();
    match head {
        Some('N' | 'E' | 'A' | 'P' | 'G') => spec.is_empty() || range(spec).is_some() || padded_range(spec).is_some(),
        Some('C') => counter(spec, &Rules::default()).is_some(),
        Some('=') => crate::plugins::content::Reference::parse(&format!("[{tag}]")).is_some(),
        _ => matches!(tag, "S" | "Y" | "y" | "M" | "D" | "h" | "m" | "s" | "YMD" | "ymd" | "hms"),
    }
}

pub struct RenameTool {
    items: Vec<(PathBuf, FileEntry)>,
    rules: Rules,
    /// Focus the name mask on the first frames (modals start with a sizing pass).
    focus: u8,
    profile_name: String,
    auto_action: Option<AutoAction>,
    keep_after_run: bool,
    selected: Option<usize>,
    exact_names: Option<Vec<String>>,
    external_list: Option<tempfile::TempDir>,
    external_order_stale: bool,
    list_error: Option<String>,
    moved_paths: Vec<(PathBuf, PathBuf)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AutoAction {
    Rename,
    Undo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    volume: u32,
    index: u64,
}

pub(crate) fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        GetFileInformationByHandle,
    };

    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0).open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.map_err(std::io::Error::from)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 {
        return Err(std::io::Error::other("File identity is unavailable"));
    }
    Ok(FileIdentity { volume: info.dwVolumeSerialNumber, index })
}

pub(crate) struct UndoBatch(Vec<(PathBuf, PathBuf, FileIdentity)>);

impl UndoBatch {
    fn restore(&self) -> RenameResult {
        for (_, current, original) in &self.0 {
            if !file_identity(current).is_ok_and(|found| found == *original) {
                return RenameResult::Error(format!("Cannot undo: the renamed item changed or disappeared at {}", current.display()));
            }
        }
        let plan = self.0.iter().rev().map(|(old, current, _)| (current.as_path(), old.clone())).collect();
        execute_moves(plan)
    }
}
enum RangeEnd {
    Index(i32),
    Length(i32),
    Last,
}

fn range(spec: &str) -> Option<(i32, RangeEnd)> {
    let number = |value: &str| {
        let digits = value.strip_prefix('-').unwrap_or(value);
        // TC interprets a leading zero or space as a padding request.
        (!digits.is_empty() && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<i32>().ok()).flatten()
    };
    if let Some((from, count)) = spec.split_once(',') {
        return Some((number(from)?, RangeEnd::Length(number(count).filter(|n| *n > 0)?)));
    }
    let head = spec.strip_prefix('-').unwrap_or(spec);
    if let Some((offset, _)) = head.char_indices().find(|&(_, ch)| ch == '-') {
        let split = offset + spec.len() - head.len();
        let from = number(&spec[..split])?;
        let end = &spec[split + 1..];
        let end = if end.is_empty() {
            RangeEnd::Last
        } else if from < 0 && !end.starts_with('-') {
            RangeEnd::Index(-number(end)?)
        } else {
            RangeEnd::Index(number(end)?)
        };
        Some((from, end))
    } else {
        let from = number(spec)?;
        Some((from, RangeEnd::Index(from)))
    }
}

fn padded_range(spec: &str) -> Option<(char, usize, usize)> {
    let fill = spec.chars().next().filter(|ch| matches!(ch, '0' | ' '))?;
    let (from, RangeEnd::Index(to)) = range(&spec[1..])? else { return None; };
    let width = to.checked_sub(from)?.checked_add(1)?;
    (from > 0 && (1..=255).contains(&width)).then_some((fill, from as usize, width as usize))
}

/// Characters `from..to` (1-based, inclusive; negative counts from the end).
fn substr(s: &str, spec: &str) -> Result<String, String> {
    if spec.is_empty() { return Ok(s.to_owned()); }
    if let Some((fill, from, width)) = padded_range(spec) {
        let text = s.chars().skip(from - 1).take(width);
        let missing = width - text.clone().count();
        return Ok(std::iter::repeat_n(fill, missing).chain(text).collect());
    }
    let (from, end) = range(spec).ok_or("Unsupported character range in rename mask")?;
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len() as i64;
    let idx = |v: i32| -> i64 { if v < 0 { n + i64::from(v) + 1 } else { i64::from(v) } };
    let from = idx(from);
    let to = match end {
        RangeEnd::Index(index) => idx(index),
        RangeEnd::Length(count) => from + i64::from(count) - 1,
        RangeEnd::Last => n,
    };
    let from = from.max(1);
    let to = to.min(n);
    if from > to {
        return Ok(String::new());
    }
    Ok(chars[(from - 1) as usize..to as usize].iter().collect())
}

fn counter(spec: &str, rules: &Rules) -> Option<(i64, i64, usize)> {
    if spec.is_empty() {
        return Some((rules.counter_start, rules.counter_step, rules.counter_digits.min(260)));
    }
    let (numbers, digits) = match spec.split_once(':') {
        Some((numbers, width)) => (numbers, width.parse::<usize>().ok().filter(|n| *n <= 260)?),
        None => (spec, rules.counter_digits.min(260)),
    };
    let (start, step) = match numbers.split_once('+') {
        Some((start, step)) => (start, step.parse().ok()?),
        None => (numbers, rules.counter_step),
    };
    Some((if start.is_empty() { rules.counter_start } else { start.parse().ok()? }, step, digits))
}

fn two(v: u32) -> String {
    format!("{v:02}")
}

/// Expands placeholders: [N] [N2-5] [N2,3] [E] [C] [C10+5:3] [P] [G] [Y] [M] [D] [h] [m] [s] [[.
pub fn expand(mask: &str, path: &Path, e: &FileEntry, index: usize, rules: &Rules) -> Result<String, String> {
    expand_with_content(mask, path, e, index, rules, None)
}

fn expand_with_content(mask: &str, path: &Path, e: &FileEntry, index: usize, rules: &Rules,
    mut content: Option<&mut dyn FnMut(crate::plugins::content::Reference) -> Result<String, String>>) -> Result<String, String> {
    use chrono::{Datelike, Timelike};
    let (stem, ext) = crate::format::split_ext(&e.name, e.is_dir);
    let dt: Option<chrono::DateTime<chrono::Local>> = e.modified.map(Into::into);
    let mut out = String::new();
    let mut rest = mask;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(stripped) = after.strip_prefix('[') {
            out.push('[');
            rest = stripped;
            continue;
        }
        let Some(end) = after.find(']') else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let tag = &after[..end];
        rest = &after[end + 1..];
        let mut chars = tag.chars();
        let head = chars.next().unwrap_or(' ');
        let spec = chars.as_str();
        let value = match head {
            '=' => {
                let raw = format!("[{tag}]");
                if let Some(content) = content.as_deref_mut() {
                    let field = crate::plugins::content::Reference::parse(&raw).ok_or("Invalid WDX field reference")?;
                    content(field)?
                } else {
                    raw
                }
            }
            'N' => substr(stem, spec)?,
            'E' => substr(ext, spec)?,
            'A' => substr(&e.name, spec)?,
            'C' => {
                let (start, step, digits) = counter(spec, rules).ok_or("Unsupported counter in rename mask")?;
                let value = i128::from(start) + i128::from(step) * index as i128;
                format!("{value:0digits$}")
            }
            'P' | 'G' => {
                let parent = path.parent();
                let folder = if head == 'G' { parent.and_then(Path::parent) } else { parent };
                let name = folder.and_then(Path::file_name).map(|name| name.to_string_lossy()).unwrap_or_default();
                substr(&name, spec)?
            }
            'S' if spec.is_empty() => e.size.to_string(),
            _ if matches!(tag, "YMD" | "ymd" | "hms") => dt.map(|d| {
                let format = match tag { "YMD" => "%Y%m%d", "ymd" => "%y%m%d", _ => "%H%M%S" };
                d.format(format).to_string()
            }).unwrap_or_default(),
            'y' => dt.map(|d| d.format("%y").to_string()).unwrap_or_default(),
            'Y' => dt.map(|d| d.year().to_string()).unwrap_or_default(),
            'M' => dt.map(|d| two(d.month())).unwrap_or_default(),
            'D' => dt.map(|d| two(d.day())).unwrap_or_default(),
            'h' => dt.map(|d| two(d.hour())).unwrap_or_default(),
            'm' => dt.map(|d| two(d.minute())).unwrap_or_default(),
            's' => dt.map(|d| two(d.second())).unwrap_or_default(),
            _ => format!("[{tag}]"),
        };
        out.push_str(&value);
    }
    out.push_str(rest);
    Ok(out)
}

fn apply_case(s: &str, mode: CaseMode) -> String {
    match mode {
        CaseMode::Unchanged => s.to_string(),
        CaseMode::Lower => s.to_lowercase(),
        CaseMode::Upper => s.to_uppercase(),
        CaseMode::FirstUpper => {
            let lower = s.to_lowercase();
            let mut c = lower.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        }
        CaseMode::WordsUpper => {
            let mut out = String::new();
            let mut start = true;
            for ch in s.to_lowercase().chars() {
                if start && ch.is_alphanumeric() {
                    out.extend(ch.to_uppercase());
                    start = false;
                } else {
                    out.push(ch);
                }
                if ch.is_whitespace() || ch == '_' || ch == '-' || ch == '.' {
                    start = true;
                }
            }
            out
        }
    }
}

/// Computes the new name for one entry.
fn new_name_with_content(path: &Path, e: &FileEntry, index: usize, rules: &Rules,
    mut content: impl FnMut(crate::plugins::content::Reference) -> Result<String, String>) -> Result<String, String> {
    let name = expand_with_content(&rules.name_mask, path, e, index, rules, Some(&mut content))?;
    let ext = expand_with_content(&rules.ext_mask, path, e, index, rules, Some(&mut content))?;
    let mut full = if ext.is_empty() { name } else { format!("{name}.{ext}") };
    if !rules.search.is_empty() {
        if rules.regex {
            let re = crate::tc_regex::build(&rules.search, rules.case_sensitive).map_err(|e| format!("Invalid regular expression: {e}"))?;
            full = re.try_replacen(&full, 0, |captures: &fancy_regex::Captures<'_, str>| crate::tc_regex::replacement(&rules.replace, captures))
                .map_err(|error| error.to_string())?.into_owned();
        } else if rules.case_sensitive {
            full = full.replace(&rules.search, &rules.replace);
        } else {
            let re = regex::RegexBuilder::new(&regex::escape(&rules.search)).case_insensitive(true)
                .build().map_err(|error| error.to_string())?;
            full = re.replace_all(&full, regex::NoExpand(&rules.replace)).into_owned();
        }
    }
    let full = apply_case(&full, rules.case);
    if crate::vfs::valid_file_name(&full) { Ok(full) } else { Err("invalid file name".into()) }
}

#[cfg(test)]
fn new_name(path: &Path, e: &FileEntry, index: usize, rules: &Rules) -> Result<String, String> {
    new_name_with_content(path, e, index, rules, |_| Err("No content plugin configured".into()))
}

#[test]
fn rename_profiles_round_trip_literal_whitespace_and_quotes() {
    let mut tool = RenameTool::new(Vec::new());
    tool.rules.search = " \"word\" ".into();
    tool.rules.replace = " ".into();
    let mut ini = crate::ini::Ini::default();
    tool.save_profile(&mut ini, "RenameProfile:Spaces");
    let stored = crate::ini::Ini::parse(&ini.to_string());
    let mut restored = RenameTool::new(Vec::new());
    assert!(restored.load_profile(&stored, "Spaces", false, false));
    assert_eq!(restored.rules.search, " \"word\" ");
    assert_eq!(restored.rules.replace, " ");
}

impl RenameTool {
    pub fn new(items: Vec<(PathBuf, FileEntry)>) -> RenameTool {
        RenameTool { items, rules: Rules::default(), focus: 2, profile_name: String::new(), auto_action: None,
            keep_after_run: false, selected: None, exact_names: None, external_list: None, external_order_stale: false,
            list_error: None, moved_paths: Vec::new() }
    }

    pub(crate) fn load_profile(&mut self, profiles: &crate::ini::Ini, name: &str, auto_start: bool, keep: bool) -> bool {
        let section = format!("RenameProfile:{name}");
        if name.eq_ignore_ascii_case("<Default>") {
            self.rules = Rules::default();
        } else if profiles.section(&section).is_some() {
            let text = |key, default| {
                let value = profiles.get_or(&section, key, default);
                value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value).to_owned()
            };
            let integer = |key, default| profiles.get_i64(&section, key).unwrap_or(default);
            self.rules = Rules {
                name_mask: text("Name", "[N]"),
                ext_mask: text("Extension", "[E]"),
                search: text("Search", ""),
                replace: text("Replace", ""),
                regex: profiles.get_bool(&section, "Regex", false),
                case_sensitive: profiles.get_bool(&section, "CaseSensitive", false),
                case: CaseMode::ALL[integer("Case", 0).clamp(0, 4) as usize],
                counter_start: integer("CounterStart", 1),
                counter_step: integer("CounterStep", 1),
                counter_digits: integer("CounterDigits", 1).clamp(1, 10) as usize,
            };
        } else {
            return false;
        }
        self.profile_name = name.to_owned();
        self.auto_action = auto_start.then_some(AutoAction::Rename);
        self.keep_after_run = keep;
        self.exact_names = None;
        self.list_error = None;
        true
    }

    fn save_profile(&self, profiles: &mut crate::ini::Ini, section: &str) {
        let rules = &self.rules;
        for (key, value) in [("Name", &rules.name_mask), ("Extension", &rules.ext_mask), ("Search", &rules.search), ("Replace", &rules.replace)] {
            profiles.set(section, key, format!("\"{value}\""));
        }
        profiles.set(section, "Regex", rules.regex as u8);
        profiles.set(section, "CaseSensitive", rules.case_sensitive as u8);
        profiles.set(section, "Case", rules.case as u8);
        profiles.set(section, "CounterStart", rules.counter_start);
        profiles.set(section, "CounterStep", rules.counter_step);
        profiles.set(section, "CounterDigits", rules.counter_digits);
    }

    pub(crate) fn keep_after_run(&self) -> bool { self.keep_after_run }

    pub(crate) fn closes_after_auto_run(&self) -> bool { self.auto_action.is_some() && !self.keep_after_run }

    pub(crate) fn schedule_undo(&mut self) {
        self.auto_action = Some(AutoAction::Undo);
    }

    fn restore_last(&mut self, undo: &mut Option<UndoBatch>) -> RenameResult {
        let Some(batch) = undo.as_ref() else { return RenameResult::Error("There is no rename to undo.".into()); };
        let result = batch.restore();
        if matches!(result, RenameResult::Done { .. }) {
            self.moved_paths = batch.0.iter().map(|(from, to, _)| (to.clone(), from.clone())).collect();
            *undo = None;
        }
        result
    }

    pub(crate) fn report_list_error(&mut self, message: String) {
        self.list_error = Some(message);
    }

    pub(crate) fn take_moved_paths(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.moved_paths)
    }

    fn import_names(&mut self, path: &Path) -> Result<(), String> {
        use std::io::Read;
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        std::fs::File::open(path).and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > LIMIT { return Err("The name list is larger than 16 MiB.".into()); }
        let text = std::str::from_utf8(&bytes).map(|s| s.trim_start_matches('\u{FEFF}').to_owned())
            .unwrap_or_else(|_| crate::ini::decode_tc_text(&bytes, windows::Win32::Globalization::CP_ACP));
        let names: Vec<_> = text.lines().map(str::to_owned).collect();
        if names.len() != self.items.len() {
            return Err(format!("Expected {} names, found {}.", self.items.len(), names.len()));
        }
        if let Some(row) = names.iter().position(|name| !crate::vfs::valid_file_name(name)) {
            return Err(format!("Invalid file name on line {}.", row + 1));
        }
        self.exact_names = Some(names);
        Ok(())
    }

    fn export_for_editing(&mut self, preview: &[Result<String, String>]) -> Result<PathBuf, String> {
        use std::io::Write;
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("rename-list.txt");
        let mut file = std::fs::File::create_new(&path).map_err(|error| error.to_string())?;
        file.write_all(&[0xEF, 0xBB, 0xBF]).map_err(|error| error.to_string())?;
        for ((_, entry), name) in self.items.iter().zip(preview) {
            write!(file, "{}\r\n", name.as_deref().unwrap_or(&entry.name)).map_err(|error| error.to_string())?;
        }
        self.external_list = Some(directory);
        self.external_order_stale = false;
        Ok(path)
    }

    fn move_row(&mut self, from: usize, to: usize) {
        let item = self.items.remove(from);
        self.items.insert(to, item);
        if let Some(names) = &mut self.exact_names {
            let name = names.remove(from);
            names.insert(to, name);
        }
        // An external list still refers to the previous order.
        self.external_order_stale = true;
        self.selected = Some(to);
    }

    fn preview(&self, mut content: impl FnMut(&Path, &FileEntry, crate::plugins::content::Reference) -> Result<String, String>) -> Vec<Result<String, String>> {
        let results: Vec<Result<String, String>> = if let Some(names) = &self.exact_names {
            names.iter().cloned().map(Ok).collect()
        } else {
            self.items.iter().enumerate()
                .map(|(i, (p, e))| new_name_with_content(p, e, i, &self.rules, |field| content(p, e, field))).collect()
        };
        // Flag duplicates (case-insensitive, as on NTFS).
        let mut seen = HashSet::new();
        let mut dup = HashSet::new();
        for (i, r) in results.iter().enumerate() {
            if let Ok(n) = r {
                let key = self.items[i].0.with_file_name(n).to_string_lossy().to_lowercase();
                if !seen.insert(key.clone()) {
                    dup.insert(key);
                }
            }
        }
        results
            .into_iter()
            .enumerate()
            .map(|(i, r)| match r {
                Ok(n) if dup.contains(&self.items[i].0.with_file_name(&n).to_string_lossy().to_lowercase()) => Err(format!("{n} (duplicate)")),
                other => other,
            })
            .collect()
    }

    pub fn ui(&mut self, ui: &mut Ui, pal: &Palette, undo: &mut Option<UndoBatch>,
        plugins: &[crate::plugins::Plugin], cache: &mut crate::plugins::content::Cache,
        profiles: &mut crate::ini::Ini) -> RenameResult {
        match crate::dialogs::profile_control(ui, profiles, "RenameProfile:", &mut self.profile_name) {
            Some(crate::dialogs::ProfileAction::Load(section)) => {
                self.load_profile(profiles, &section["RenameProfile:".len()..], false, false);
            }
            Some(crate::dialogs::ProfileAction::Save(section)) => self.save_profile(profiles, &section),
            None => {}
        }
        let no_focus = ui.memory(|m| m.focused().is_none());
        let r = &mut self.rules;
        egui::Grid::new("mrt").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Rename mask: file name");
            let id = egui::Id::unique("mrt-name-mask");
            crate::dialogs::focus_select_modal(ui, id, std::mem::take(&mut self.focus) > 0, 0, r.name_mask.chars().count());
            ui.add(crate::text_edit::field(&mut r.name_mask, 220.0).id(id));
            ui.label("Extension");
            ui.add(crate::text_edit::field(&mut r.ext_mask, 120.0));
            ui.end_row();
            ui.label("Search for");
            ui.add(crate::text_edit::field(&mut r.search, 220.0));
            ui.label("Replace with");
            ui.add(crate::text_edit::field(&mut r.replace, 120.0));
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                ui.checkbox(&mut r.regex, "RegEx");
                ui.checkbox(&mut r.case_sensitive, "Case sensitive");
            });
            ui.label("Upper/lowercase");
            egui::ComboBox::from_id_salt("mrt-case").selected_text(r.case.label()).show_ui(ui, |ui| {
                for m in CaseMode::ALL {
                    ui.selectable_value(&mut r.case, m, m.label());
                }
            });
            ui.end_row();
            ui.label("Counter [C]: start");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut r.counter_start));
                ui.label("step");
                ui.add(egui::DragValue::new(&mut r.counter_step));
                ui.label("digits");
                ui.add(egui::DragValue::new(&mut r.counter_digits).range(1..=10));
            });
            ui.end_row();
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Placeholders:").weak());
            for (tag, tip) in [
                ("[N]", "name"),
                ("[N1-3]", "chars 1-3 of name"),
                ("[E]", "extension"),
                ("[C]", "counter"),
                ("[P]", "parent folder"),
                ("[Y]", "year"),
                ("[M]", "month"),
                ("[D]", "day"),
                ("[h]", "hour"),
                ("[m]", "minute"),
                ("[s]", "second"),
            ] {
                if ui.small_button(tag).on_hover_text(tip).clicked() {
                    r.name_mask.push_str(tag);
                }
            }
        });
        ui.add_space(6.0);
        if self.auto_action == Some(AutoAction::Undo) {
            self.auto_action = None;
            return self.restore_last(undo);
        }
        let preview = self.preview(|path, entry, field| {
            cache.value(ui.ctx(), plugins, path, entry, field).ok_or("Reading content field")?
                .and_then(|value| value.ok_or("Content field has no value".into()))
        });
        let errors = preview.iter().filter(|p| p.is_err()).count();
        let pending = preview.iter().any(|result| matches!(result, Err(error) if error == "Reading content field"));
        if self.auto_action == Some(AutoAction::Rename) && !pending {
            self.auto_action = None;
            return self.execute_preview(&preview, undo);
        }
        let mut action = RenameResult::Open;
        let has_rows = !self.items.is_empty();
        let mut changed_preview = false;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(has_rows, |ui| {
                ui.menu_button("Name list", |ui| {
                    if ui.button("Load names from file…").clicked() {
                        let initial = self.items.first().map_or_else(|| PathBuf::from("rename-list.txt"), |(path, _)| path.with_file_name("rename-list.txt"));
                        match crate::win::file_dialog::pick(&initial, false) {
                            Ok(Some(path)) => match self.import_names(&path) {
                                Ok(()) => { self.list_error = None; changed_preview = true; }
                                Err(error) => self.report_list_error(error),
                            },
                            Ok(None) => {}
                            Err(error) => self.report_list_error(error.to_string()),
                        }
                        ui.close();
                    }
                    if ui.button("Edit names in configured editor…").clicked() {
                        match self.export_for_editing(&preview) {
                            Ok(path) => action = RenameResult::EditNames(path),
                            Err(error) => self.report_list_error(error),
                        }
                        ui.close();
                    }
                    if let Some(path) = self.external_list.as_ref().map(|directory| directory.path().join("rename-list.txt")) {
                        let load = ui.add_enabled(!self.external_order_stale, egui::Button::new("Reload edited names"));
                        if load.clicked() {
                            match self.import_names(&path) {
                                Ok(()) => { self.list_error = None; changed_preview = true; }
                                Err(error) => self.report_list_error(error),
                            }
                            ui.close();
                        }
                    }
                    if ui.add_enabled(self.exact_names.is_some() || self.list_error.is_some(), egui::Button::new("Use rename masks")).clicked() {
                        self.exact_names = None;
                        self.list_error = None;
                        changed_preview = true;
                        ui.close();
                    }
                });
            });
            if let Some(index) = self.selected {
                let up = ui.add_enabled(index > 0, egui::Button::new("Move up")).clicked();
                let down = ui.add_enabled(index + 1 < self.items.len(), egui::Button::new("Move down")).clicked();
                if up || down {
                    self.move_row(index, if up { index - 1 } else { index + 1 });
                    changed_preview = true;
                }
            } else {
                ui.add_enabled(false, egui::Button::new("Move up"));
                ui.add_enabled(false, egui::Button::new("Move down"));
            }
            if self.exact_names.is_some() {
                ui.label("Using names from the list");
            }
        });
        if let Some(error) = &self.list_error {
            ui.colored_label(pal.error, error);
        }
        if changed_preview || !matches!(action, RenameResult::Open) {
            ui.ctx().request_repaint();
            return action;
        }
        egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border)).inner_margin(4.0).show(ui, |ui| {
            let height = crate::dialogs::list_height(ui, 300.0, 44.0);
            crate::dialogs::scroll_panel(ui, pal, "rename-preview", height, |ui| {
                egui::Grid::new("mrt-preview").num_columns(2).striped(true).min_col_width(360.0).show(ui, |ui| {
                    ui.label(RichText::new("Old name").strong());
                    ui.label(RichText::new("New name").strong());
                    ui.end_row();
                    for (index, ((path, e), p)) in self.items.iter().zip(&preview).enumerate() {
                        if ui.selectable_label(self.selected == Some(index), &e.name)
                            .on_hover_text(path.display().to_string()).clicked()
                        {
                            self.selected = Some(index);
                        }
                        match p {
                            Ok(n) if *n != e.name => ui.label(RichText::new(n).color(pal.accent)),
                            Ok(n) => ui.label(n),
                            Err(err) => ui.label(RichText::new(format!("! {err}")).color(pal.error)),
                        };
                        ui.end_row();
                    }
                });
            });
        });
        let mut result = RenameResult::Open;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(format!("{} file(s)", self.items.len()));
            if errors > 0 {
                ui.label(RichText::new(format!("{errors} problem(s)")).color(pal.error));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let close = crate::dialogs::action_button(ui, "Close", 84.0, true);
                if ui.add(close).clicked() {
                    result = RenameResult::Close;
                }
                let start = ui.add_enabled(errors == 0 && !preview.is_empty() && self.list_error.is_none(),
                    egui::Button::new("Start!").min_size(egui::vec2(84.0, 24.0)));
                if start.clicked() {
                    result = self.execute_preview(&preview, undo);
                }
                if ui.add_enabled(undo.is_some(), egui::Button::new("Undo")).clicked() {
                    result = self.restore_last(undo);
                }
            });
        });
        if matches!(result, RenameResult::Open) && no_focus && crate::dialogs::default_enter(ui) {
            RenameResult::Close
        } else {
            result
        }
    }

    fn execute_preview(&mut self, preview: &[Result<String, String>], undo: &mut Option<UndoBatch>) -> RenameResult {
        let result = self.execute(preview, undo);
        if matches!(result, RenameResult::Done { .. }) {
            self.moved_paths = self.items.iter().zip(preview).filter_map(|((path, entry), result)| {
                let name = result.as_ref().ok()?;
                (name != &entry.name).then(|| (path.clone(), path.with_file_name(name)))
            }).collect();
            if !self.keep_after_run {
                return result;
            }
            for ((path, entry), name) in self.items.iter_mut().zip(preview) {
                if let Ok(name) = name {
                    path.set_file_name(name);
                    entry.name.clone_from(name);
                    if entry.full_path.is_some() {
                        entry.full_path = Some(path.clone());
                    }
                }
            }
            self.exact_names = None;
            self.external_order_stale = true;
        }
        if self.keep_after_run && matches!(result, RenameResult::Close) { RenameResult::Open } else { result }
    }

    /// Renames in two phases (via temporary names) so chains and swaps work.
    fn execute(&self, preview: &[Result<String, String>], undo: &mut Option<UndoBatch>) -> RenameResult {
        if preview.len() != self.items.len() {
            return RenameResult::Error("The names no longer match the selected rows.".into());
        }
        let mut plan = Vec::new();
        let mut history = Vec::new();
        let mut reserved = HashSet::new();
        let key = |p: &Path| p.to_string_lossy().to_lowercase();
        for ((path, e), p) in self.items.iter().zip(preview) {
            let Ok(new) = p else { return RenameResult::Error("Invalid rename preview.".into()) };
            let target = path.with_file_name(new);
            if !reserved.insert(key(&target)) {
                return RenameResult::Error(format!("Duplicate target: {}", target.display()));
            }
            if *new != e.name {
                let identity = file_identity(path);
                history.push((path.clone(), target.clone(), identity));
                plan.push((path.as_path(), target));
            }
        }
        if plan.is_empty() {
            return RenameResult::Close;
        }
        let result = execute_moves(plan);
        if matches!(result, RenameResult::Done { .. }) {
            *undo = history.into_iter().map(|(from, to, identity)| identity.ok().map(|id| (from, to, id)))
                .collect::<Option<Vec<_>>>().map(UndoBatch);
            if undo.is_none() && let RenameResult::Done { message, changed } = result {
                return RenameResult::Done { message: format!("{message}. Undo is unavailable because the file system did not report every file identity."), changed };
            }
        }
        result
    }
}

fn execute_moves(plan: Vec<(&Path, PathBuf)>) -> RenameResult {
        let key = |p: &Path| p.to_string_lossy().to_lowercase();
        let sources: HashSet<_> = plan.iter().map(|(from, _)| key(from)).collect();
    if sources.len() != plan.len() {
        return RenameResult::Error("The same source appears more than once.".into());
    }
    if plan.iter().any(|(source, _)| source.ancestors().skip(1).any(|parent| sources.contains(&key(parent)))) {
        return RenameResult::Error("Select either a parent directory or its contents for a rename batch.".into());
    }
        let mut reserved: HashSet<_> = plan.iter().map(|(_, to)| key(to)).collect();
        for (_, to) in &plan {
            if !sources.contains(&key(to)) && !is_vacant(to) {
                return RenameResult::Error(format!("Target already exists or is inaccessible: {}", to.display()));
            }
        }
        reserved.extend(sources);
        let mut steps = Vec::with_capacity(plan.len());
        for (i, (from, to)) in plan.into_iter().enumerate() {
            let temp = (0..100).map(|attempt| {
                from.with_file_name(format!("~mcren{i}_{}_{attempt}", std::process::id()))
            }).find(|p| !reserved.contains(&key(p)) && is_vacant(p));
            let Some(temp) = temp else {
                return RenameResult::Error(format!("No free temporary name for {}", from.display()));
            };
            steps.push(RenameStep { from, temp, to });
        }
        let comments = match crate::comments::RenameComments::prepare(steps.iter().map(|step| (step.from, step.to.as_path()))) {
            Ok(comments) => comments,
            Err(error) => return RenameResult::Error(format!("Could not prepare comments: {error}")),
        };
        apply_steps(&steps, move_new, || comments.commit())
}

struct RenameStep<'a> {
    from: &'a Path,
    temp: PathBuf,
    to: PathBuf,
}

fn is_vacant(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

// std::fs::rename can replace an unrelated file created after the preview.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    crate::safe_output::move_new(from, to)
}

fn apply_steps(steps: &[RenameStep<'_>], mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    commit: impl FnOnce() -> std::io::Result<()>,
) -> RenameResult {
    // Undo successful moves in reverse order, including completed swaps.
    let mut undo = Vec::with_capacity(steps.len() * 2);
    let result = steps.iter().map(|s| (s.from, s.temp.as_path()))
        .chain(steps.iter().map(|s| (s.temp.as_path(), s.to.as_path())))
        .try_for_each(|(from, to)| {
            rename(from, to).map_err(|error| format!("Could not rename {} to {}: {error}", from.display(), to.display()))?;
            undo.push((to, from));
            Ok(())
        }).and_then(|()| commit().map_err(|error| format!("Could not update comments: {error}")));
    if let Err(mut message) = result {
            let mut blocked = HashSet::new();
            for (current, original) in undo.into_iter().rev() {
                if blocked.contains(current) {
                    continue;
                }
                if let Err(e) = rename(current, original) {
                    blocked.insert(original);
                    let source = steps.iter().find(|s| s.temp == original).map_or(original, |s| s.from);
                    message.push_str(&format!("\nCould not restore {}. File remains at {}: {e}", source.display(), current.display()));
                }
            }
            if blocked.is_empty() {
                message.push_str("\nNo names were changed.");
            }
            return RenameResult::Error(message);
    }
    RenameResult::Done { message: format!("Renamed {} file(s)", steps.len()), changed: steps.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_survives_reopening_and_rejects_replaced_items_and_occupied_paths() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.txt");
        let renamed = dir.path().join("new.txt");
        std::fs::write(&old, b"original").unwrap();
        let mut undo = None;
        {
            let tool = RenameTool::new(vec![(old.clone(), entry("old.txt"))]);
            assert!(matches!(tool.execute(&[Ok("new.txt".into())], &mut undo), RenameResult::Done { changed: 1, .. }));
        }
        let batch = undo.unwrap();
        std::fs::write(&old, b"unrelated").unwrap();
        assert!(matches!(batch.restore(), RenameResult::Error(_)));
        assert_eq!(std::fs::read(&old).unwrap(), b"unrelated");
        std::fs::remove_file(&old).unwrap();
        let parked = dir.path().join("parked");
        std::fs::rename(&renamed, &parked).unwrap();
        std::fs::write(&renamed, b"replacement").unwrap();
        assert!(matches!(batch.restore(), RenameResult::Error(_)));
        assert_eq!(std::fs::read(&renamed).unwrap(), b"replacement");
        std::fs::remove_file(&renamed).unwrap();
        std::fs::rename(parked, &renamed).unwrap();
        assert!(matches!(batch.restore(), RenameResult::Done { changed: 1, .. }));
        assert_eq!(std::fs::read(&old).unwrap(), b"original");
        assert!(!renamed.exists());
    }

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.into(),
            is_dir: false,
            is_parent: false,
            size: 0,
            modified: None,
            created: None,
            attrs: 0,
            selected: Default::default(),
            dir_size: None,
            shell: None,
            wsl_link: None,
            full_path: None,
            display: None,
            mode: None,
        }
    }

    #[test]
    fn edited_name_list_keeps_order_and_supports_undo_across_directories() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let a = left.join("old.txt");
        let b = right.join("old.txt");
        std::fs::write(&a, b"left").unwrap();
        std::fs::write(&b, b"right").unwrap();
        let mut tool = RenameTool::new(vec![(a.clone(), entry("old.txt")), (b.clone(), entry("old.txt"))]);
        let preview = tool.preview(|_, _, _| unreachable!());
        let list = tool.export_for_editing(&preview).unwrap();
        assert_eq!(std::fs::read(&list).unwrap(), b"\xEF\xBB\xBFold.txt\r\nold.txt\r\n");
        std::fs::write(&list, "\u{feff}한글 Ⅳ.txt\r\nПример.txt\r\n").unwrap();
        tool.import_names(&list).unwrap();
        for invalid in ["one.txt\n", "good.txt\n../bad.txt\n", "good.txt\nCON.txt\n"] {
            std::fs::write(&list, invalid).unwrap();
            assert!(tool.import_names(&list).is_err());
        }
        tool.move_row(0, 1);
        assert!(tool.external_order_stale);
        let preview = tool.preview(|_, _, _| unreachable!());
        assert_eq!(preview, [Ok("Пример.txt".into()), Ok("한글 Ⅳ.txt".into())]);
        let mut undo = None;
        assert!(matches!(tool.execute_preview(&preview, &mut undo), RenameResult::Done { changed: 2, .. }));
        let renamed_a = left.join("한글 Ⅳ.txt");
        let renamed_b = right.join("Пример.txt");
        assert_eq!(tool.take_moved_paths(), [(b.clone(), renamed_b.clone()), (a.clone(), renamed_a.clone())]);
        assert_eq!(std::fs::read(renamed_a).unwrap(), b"left");
        assert_eq!(std::fs::read(renamed_b).unwrap(), b"right");
        assert!(matches!(undo.unwrap().restore(), RenameResult::Done { changed: 2, .. }));
        assert_eq!(std::fs::read(a).unwrap(), b"left");
        assert_eq!(std::fs::read(b).unwrap(), b"right");
    }

    #[test]
    fn overlapping_sources_are_rejected_before_renaming_either_path() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("old");
        let child = parent.join("old.txt");
        std::fs::create_dir(&parent).unwrap();
        std::fs::write(&child, b"keep").unwrap();
        let folder = FileEntry { is_dir: true, ..entry("old") };
        let tool = RenameTool::new(vec![(parent, folder), (child.clone(), entry("old.txt"))]);
        let preview = [Ok("new".into()), Ok("new.txt".into())];
        assert!(matches!(tool.execute(&preview, &mut None), RenameResult::Error(_)));
        assert_eq!(std::fs::read(child).unwrap(), b"keep");
        assert!(!dir.path().join("new").exists());
    }

    #[test]
    fn rename_preview_uses_the_wdx_value_and_preserves_extension() {
        use crate::plugins::{Kind, Plugin, content::Reader, tests::build_fixture};
        let dir = tempfile::tempdir().unwrap();
        let plugin = Plugin::new(build_fixture(dir.path()), Kind::Content, true);
        let reader = Reader::open(&plugin).unwrap();
        let path = dir.path().join("Старое.txt");
        std::fs::write(&path, "original").unwrap();
        let mut tool = RenameTool::new(vec![(path, entry("Старое.txt"))]);
        tool.rules.name_mask = "[=fixture.Label.long]_[N]".into();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let preview = tool.preview(|path, _, field| reader.get(path, &field, &cancel)
            .map_err(|error| error.to_string()).and_then(|value| value.map(|item| item.to_string()).ok_or("missing value".into())));
        assert_eq!(preview, [Ok("Пример_Старое.txt".into())]);
        let mut undo = None;
        assert!(matches!(tool.execute(&preview, &mut undo), RenameResult::Done { changed: 1, .. }));
        assert_eq!(std::fs::read(dir.path().join("Пример_Старое.txt")).unwrap(), b"original");
    }

    #[test]
    fn placeholders() {
        let rules = Rules::default();
        let p = Path::new(r"c:\photos\trip\IMG_1234.JPG");
        let e = entry("IMG_1234.JPG");
        assert_eq!(new_name(p, &e, 0, &rules).unwrap(), "IMG_1234.JPG");
        let r = Rules { name_mask: "[P]_[C]".into(), counter_digits: 3, ..Rules::default() };
        assert_eq!(new_name(p, &e, 4, &r).unwrap(), "trip_005.JPG");
        let r = Rules { name_mask: "[N5-8]".into(), ext_mask: "[E]".into(), case: CaseMode::Lower, ..Rules::default() };
        assert_eq!(new_name(p, &e, 0, &r).unwrap(), "1234.jpg");
        let r = Rules { name_mask: "[N1,3]-[C10+5:2]".into(), ..Rules::default() };
        assert_eq!(new_name(p, &e, 2, &r).unwrap(), "IMG-20.JPG");
        let r = Rules { name_mask: "[[x]] [N]".into(), ..Rules::default() };
        assert_eq!(new_name(p, &e, 0, &r).unwrap(), "[x]] IMG_1234.JPG");
        assert_eq!(substr("abcdef", "-2-").unwrap(), "ef");
        assert_eq!(substr("abcdef", "2").unwrap(), "b");
        assert_eq!(substr("abcdef", "3-").unwrap(), "cdef");
        assert_eq!(substr("안aбcde", "-4-2").unwrap(), "бcd");
        assert_eq!(substr("안aбcde", "2--2").unwrap(), "aбcd");
    }

    #[test]
    fn p1_tc_rename_import_preserves_substrings_and_counter_syntax() {
        let src = crate::ini::Ini::parse(concat!(
            "[Rename]\n", "Photos_name=[P1-3]-[N-4-2]-[C10+5:3]\n",
            "Photos_ext=[E1-2]\n", "Photos_params=0|1|1|1\n",
            "Padded_name=[N02-9]\nPadded_ext=[E]\nPadded_params=0|1|1|1\n",
        ));
        let mut profiles = crate::ini::Ini::default();
        let mut diagnostics = Vec::new();
        import_tc_profiles(&src, &mut profiles, |k, v| diagnostics.push((k.to_owned(), v.to_owned())));
        assert!(profiles.section("RenameProfile:Photos").is_some());
        assert!(profiles.section("RenameProfile:Padded").is_some());
        assert_eq!(substr("abc", "02-9").unwrap(), "000000bc");
        assert_eq!(substr("а漢🙂", " 2-5").unwrap(), "  漢🙂");
        assert!(substr("abc", "02-1024").is_err());
        let rules = Rules {
            name_mask: "[P1-3]-[N-4-2]-[C10+5:3]".into(), ext_mask: "[E1-2]".into(), ..Rules::default()
        };
        assert_eq!(new_name(Path::new(r"C:\trip\안aбcde.txt"), &entry("안aбcde.txt"), 2, &rules).unwrap(), "tri-бcd-020.tx");
        assert!(diagnostics.iter().any(|(key, note)| key == "Padded_params" && note == "Imported rename profile"));
    }

    #[test]
    fn search_replace_and_case() {
        let p = Path::new(r"c:\x\My File name.txt");
        let e = entry("My File name.txt");
        let r = Rules { search: "file".into(), replace: "Doc".into(), ..Rules::default() };
        assert_eq!(new_name(p, &e, 0, &r).unwrap(), "My Doc name.txt");
        let r = Rules { search: r"(\w+) (\w+)".into(), replace: "$2_$1".into(), regex: true, ..Rules::default() };
        assert_eq!(new_name(p, &e, 0, &r).unwrap(), "File_My name.txt");
        let r = Rules { case: CaseMode::WordsUpper, ..Rules::default() };
        assert_eq!(new_name(p, &e, 0, &r).unwrap(), "My File Name.Txt");
        let r = Rules { search: "name".into(), replace: "a/b".into(), ..Rules::default() };
        assert!(new_name(p, &e, 0, &r).is_err());
    }

    #[test]
    fn failure_in_either_phase_restores_the_entire_swap() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        let steps = [
            RenameStep { from: &a, temp: d.path().join("tmp1"), to: b.clone() },
            RenameStep { from: &b, temp: d.path().join("tmp2"), to: a.clone() },
        ];
        for failure in 1..=4 {
            let mut calls = 0;
            let result = apply_steps(&steps, |from, to| {
                calls += 1;
                if calls == failure { return Err(std::io::ErrorKind::PermissionDenied.into()); }
                move_new(from, to)
            }, || Ok(()));
            assert!(matches!(result, RenameResult::Error(_)));
            assert_eq!(std::fs::read(&a).unwrap(), b"A");
            assert_eq!(std::fs::read(&b).unwrap(), b"B");
            assert_eq!(d.path().read_dir().unwrap().count(), 2);
        }
    }

    #[test]
    fn conflict_during_rollback_preserves_both_files_and_reports_location() {
        let d = tempfile::tempdir().unwrap();
        let (a, tmp, target) = (d.path().join("a"), d.path().join("tmp"), d.path().join("b"));
        std::fs::write(&a, b"original").unwrap();
        let steps = [RenameStep { from: &a, temp: tmp.clone(), to: target.clone() }];
        let result = apply_steps(&steps, |from, to| {
            if to == target {
                std::fs::write(&a, b"external").unwrap();
                std::fs::write(&target, b"new").unwrap();
            }
            move_new(from, to)
        }, || Ok(()));
        assert!(matches!(result, RenameResult::Error(msg) if msg.contains(&*tmp.to_string_lossy())));
        assert_eq!(std::fs::read(&a).unwrap(), b"external");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read(&tmp).unwrap(), b"original");
    }

    #[test]
    fn swap_names_via_two_phase_rename() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        let tool = RenameTool::new(vec![(a.clone(), entry("a.txt")), (b.clone(), entry("b.txt"))]);
        let conflict = dir.path().join(format!("~mcren0_{}_0", std::process::id()));
        std::fs::write(&conflict, b"keep").unwrap();
        let preview = vec![Ok("b.txt".to_string()), Ok("a.txt".to_string())];
        assert!(matches!(tool.execute(&preview, &mut None), RenameResult::Done { changed: 2, .. }));
        assert_eq!(std::fs::read(conflict).unwrap(), b"keep");
        assert_eq!(std::fs::read(&a).unwrap(), b"B");
        assert_eq!(std::fs::read(&b).unwrap(), b"A");
    }

    #[test]
    fn batch_rename_swaps_unicode_comments_and_undo_restores_the_original_association() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.txt"), dir.path().join("данные.txt"));
        let sidecar = dir.path().join("descript.ion");
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        std::fs::write(&sidecar, "\u{feff}a.txt первый\r\nданные.txt второй\r\nkeep.txt untouched\r\n").unwrap();
        let tool = RenameTool::new(vec![(a.clone(), entry("a.txt")), (b.clone(), entry("данные.txt"))]);
        let mut undo = None;
        assert!(matches!(tool.execute(&[Ok("данные.txt".into()), Ok("a.txt".into())], &mut undo), RenameResult::Done { changed: 2, .. }));
        let comments = crate::comments::list(dir.path()).unwrap();
        assert_eq!((&comments["a.txt"][..], &comments["данные.txt"][..], &comments["keep.txt"][..]), ("второй", "первый", "untouched"));
        assert_eq!(std::fs::read(&a).unwrap(), b"B");
        assert_eq!(std::fs::read(&b).unwrap(), b"A");
        assert!(matches!(undo.unwrap().restore(), RenameResult::Done { changed: 2, .. }));
        let comments = crate::comments::list(dir.path()).unwrap();
        assert_eq!((&comments["a.txt"][..], &comments["данные.txt"][..]), ("первый", "второй"));
    }

    #[test]
    fn batch_rename_rolls_back_names_if_comment_destination_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        let sidecar = dir.path().join("files.bbs");
        let original = b"a.txt first\r\nb.txt existing comment\r\n";
        std::fs::write(&source, b"A").unwrap();
        std::fs::write(&sidecar, original).unwrap();
        let tool = RenameTool::new(vec![(source.clone(), entry("a.txt"))]);
        assert!(matches!(tool.execute(&[Ok("b.txt".into())], &mut None), RenameResult::Error(message) if message.contains("Comment destination")));
        assert_eq!(std::fs::read(&source).unwrap(), b"A");
        assert!(!dir.path().join("b.txt").exists());
        assert_eq!(std::fs::read(&sidecar).unwrap(), original);
    }
}
