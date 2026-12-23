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
}

pub struct RenameTool {
    items: Vec<(PathBuf, FileEntry)>,
    rules: Rules,
    /// Focus the name mask on the first frames (modals start with a sizing pass).
    focus: u8,
    profile_name: String,
    auto_start: bool,
    keep_after_run: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    volume: u32,
    index: u64,
}

fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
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
/// Characters `from..to` (1-based, inclusive; negative counts from the end).
fn substr(s: &str, spec: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len() as i64;
    let idx = |v: i64| -> i64 { if v < 0 { n + v + 1 } else { v } };
    let parse = |t: &str| t.trim().parse::<i64>().ok();
    let (from, to) = if let Some((a, len)) = spec.split_once(',') {
        let a = idx(parse(a).unwrap_or(1));
        (a, a + parse(len).unwrap_or(n) - 1)
    } else if let Some(rest) = spec.strip_prefix('-') {
        // "[N-3-]" style: negative start.
        match rest.split_once('-') {
            Some((a, b)) => (idx(-parse(a).unwrap_or(1)), if b.is_empty() { n } else { idx(parse(b).unwrap_or(n)) }),
            None => (idx(-parse(rest).unwrap_or(1)), idx(-parse(rest).unwrap_or(1))),
        }
    } else if let Some((a, b)) = spec.split_once('-') {
        (idx(parse(a).unwrap_or(1)), if b.is_empty() { n } else { idx(parse(b).unwrap_or(n)) })
    } else {
        let a = idx(parse(spec).unwrap_or(1));
        (a, a)
    };
    let from = from.max(1);
    let to = to.min(n);
    if from > to {
        return String::new();
    }
    chars[(from - 1) as usize..to as usize].iter().collect()
}

fn two(v: u32) -> String {
    format!("{v:02}")
}

/// Expands placeholders: [N] [N2-5] [N2,3] [E] [C] [C10+5:3] [P] [G] [Y] [M] [D] [h] [m] [s] [[.
pub fn expand(mask: &str, path: &Path, e: &FileEntry, index: usize, rules: &Rules) -> String {
    expand_with_content(mask, path, e, index, rules, None).expect("only WDX substitutions can fail")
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
            'N' if spec.is_empty() => stem.to_string(),
            'N' => substr(stem, spec),
            'E' if spec.is_empty() => ext.to_string(),
            'E' => substr(ext, spec),
            'C' => {
                let (mut s, mut step, mut digits) = (rules.counter_start, rules.counter_step, rules.counter_digits);
                if !spec.is_empty() {
                    let (nums, d) = spec.split_once(':').unwrap_or((spec, ""));
                    let (a, b) = nums.split_once('+').unwrap_or((nums, ""));
                    if let Ok(v) = a.parse() {
                        s = v;
                    }
                    if let Ok(v) = b.parse() {
                        step = v;
                    }
                    if let Ok(v) = d.parse() {
                        digits = v;
                    }
                }
                format!("{:0width$}", s + step * index as i64, width = digits)
            }
            'P' => path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            'G' => path
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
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

/// `$2_$1` -> `${2}_${1}`: the regex crate would otherwise read `$2_` as a
/// group named "2_".
fn braced_groups(replacement: &str) -> String {
    let mut out = String::new();
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && chars.peek().is_some_and(char::is_ascii_digit) {
            out.push_str("${");
            while let Some(d) = chars.peek().copied().filter(char::is_ascii_digit) {
                out.push(d);
                chars.next();
            }
            out.push('}');
        } else {
            out.push(c);
        }
    }
    out
}

/// Computes the new name for one entry.
fn new_name_with_content(path: &Path, e: &FileEntry, index: usize, rules: &Rules,
    mut content: impl FnMut(crate::plugins::content::Reference) -> Result<String, String>) -> Result<String, String> {
    let name = expand_with_content(&rules.name_mask, path, e, index, rules, Some(&mut content))?;
    let ext = expand_with_content(&rules.ext_mask, path, e, index, rules, Some(&mut content))?;
    let mut full = if ext.is_empty() { name } else { format!("{name}.{ext}") };
    if !rules.search.is_empty() {
        if rules.regex {
            let pattern = if rules.case_sensitive { rules.search.clone() } else { format!("(?i){}", rules.search) };
            let re = regex::Regex::new(&pattern).map_err(|e| format!("Invalid regular expression: {e}"))?;
            full = re.replace_all(&full, braced_groups(&rules.replace).as_str()).into_owned();
        } else if rules.case_sensitive {
            full = full.replace(&rules.search, &rules.replace);
        } else {
            let re = regex::RegexBuilder::new(&regex::escape(&rules.search)).case_insensitive(true)
                .build().map_err(|error| error.to_string())?;
            full = re.replace_all(&full, regex::NoExpand(&rules.replace)).into_owned();
        }
    }
    let full = apply_case(&full, rules.case);
    if full.ends_with(['.', ' ']) {
        return Err("names cannot end in a dot or space".into());
    }
    if full.trim().is_empty() {
        return Err("empty name".into());
    }
    if full.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("invalid character".into());
    }
    Ok(full)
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
        RenameTool { items, rules: Rules::default(), focus: 2, profile_name: String::new(), auto_start: false, keep_after_run: false }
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
        self.auto_start = auto_start;
        self.keep_after_run = keep;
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

    fn preview(&self, mut content: impl FnMut(&Path, &FileEntry, crate::plugins::content::Reference) -> Result<String, String>) -> Vec<Result<String, String>> {
        let results: Vec<Result<String, String>> =
            self.items.iter().enumerate()
                .map(|(i, (p, e))| new_name_with_content(p, e, i, &self.rules, |field| content(p, e, field))).collect();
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
        let preview = self.preview(|path, entry, field| {
            cache.value(ui.ctx(), plugins, path, entry, field).ok_or("Reading content field")?
                .and_then(|value| value.ok_or("Content field has no value".into()))
        });
        let errors = preview.iter().filter(|p| p.is_err()).count();
        let pending = preview.iter().any(|result| matches!(result, Err(error) if error == "Reading content field"));
        if self.auto_start && !pending {
            self.auto_start = false;
            return self.execute_preview(&preview, undo);
        }
        egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border)).inner_margin(4.0).show(ui, |ui| {
            let height = crate::dialogs::list_height(ui, 300.0, 44.0);
            crate::dialogs::scroll_panel(ui, pal, "rename-preview", height, |ui| {
                egui::Grid::new("mrt-preview").num_columns(2).striped(true).min_col_width(360.0).show(ui, |ui| {
                    ui.label(RichText::new("Old name").strong());
                    ui.label(RichText::new("New name").strong());
                    ui.end_row();
                    for ((_, e), p) in self.items.iter().zip(&preview) {
                        ui.label(&e.name);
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
                let start = ui.add_enabled(errors == 0 && !preview.is_empty(), egui::Button::new("Start!").min_size(egui::vec2(84.0, 24.0)));
                if start.clicked() {
                    result = self.execute_preview(&preview, undo);
                }
                if ui.add_enabled(undo.is_some(), egui::Button::new("Undo")).clicked()
                    && let Some(batch) = undo.as_ref()
                {
                    result = batch.restore();
                    if matches!(result, RenameResult::Done { .. }) {
                        *undo = None;
                    }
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
        if matches!(result, RenameResult::Done { .. }) && self.keep_after_run {
            for ((path, entry), name) in self.items.iter_mut().zip(preview) {
                if let Ok(name) = name {
                    path.set_file_name(name);
                    entry.name.clone_from(name);
                    if entry.full_path.is_some() {
                        entry.full_path = Some(path.clone());
                    }
                }
            }
        }
        if self.keep_after_run && matches!(result, RenameResult::Close) { RenameResult::Open } else { result }
    }

    /// Renames in two phases (via temporary names) so chains and swaps work.
    fn execute(&self, preview: &[Result<String, String>], undo: &mut Option<UndoBatch>) -> RenameResult {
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
        apply_steps(&steps, move_new)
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

fn apply_steps(steps: &[RenameStep<'_>], mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>) -> RenameResult {
    // Undo successful moves in reverse order, including completed swaps.
    let mut undo = Vec::with_capacity(steps.len() * 2);
    for (from, to) in steps.iter().map(|s| (s.from, s.temp.as_path()))
        .chain(steps.iter().map(|s| (s.temp.as_path(), s.to.as_path())))
    {
        if let Err(error) = rename(from, to) {
            let mut message = format!("Could not rename {} to {}: {error}", from.display(), to.display());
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
        undo.push((to, from));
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
            selected: false,
            dir_size: None,
            shell: None,
            wsl_link: None,
            full_path: None,
            display: None,
            mode: None,
        }
    }

    #[test]
    fn rename_preview_uses_the_wdx_value_and_preserves_extension() {
        use crate::plugins::{Kind, Plugin, content::Reader, tests::build_fixture};
        let dir = tempfile::tempdir().unwrap();
        let plugin = Plugin { path: build_fixture(dir.path()), kind: Kind::Content, enabled: true };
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
        assert_eq!(substr("abcdef", "-2-"), "ef");
        assert_eq!(substr("abcdef", "2"), "b");
        assert_eq!(substr("abcdef", "3-"), "cdef");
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
            });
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
        });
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
}
