//! Synchronize directories: compares two trees by size and date and copies
//! the differences in the chosen direction.

use crate::mask::MaskSet;
use crate::theme::Palette;
use egui::{Align2, FontId, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::SystemTime;
use crate::vfs::Location;

mod virtual_dirs;
pub(crate) use virtual_dirs::VirtualCopy;
use virtual_dirs::VirtualRoots;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Equal,
    LeftNewer,
    RightNewer,
    LeftOnly,
    RightOnly,
    /// Same time, different size.
    Differ,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    ToRight,
    ToLeft,
    DeleteRight,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub rel: String,
    left_rel: Option<String>,
    right_rel: Option<String>,
    pub left: Option<(u64, Option<SystemTime>)>,
    pub right: Option<(u64, Option<SystemTime>)>,
    pub state: State,
    pub action: Action,
}

fn default_action(s: State) -> Action {
    match s {
        State::LeftNewer | State::LeftOnly => Action::ToRight,
        State::RightNewer | State::RightOnly => Action::ToLeft,
        State::Equal | State::Differ => Action::None,
    }
}

pub(crate) fn compare_dates(
    left: Option<SystemTime>, right: Option<SystemTime>,
) -> std::cmp::Ordering {
    compare_dates_with(left, right, std::time::Duration::from_secs(2))
}

fn compare_dates_with(left: Option<SystemTime>, right: Option<SystemTime>, tolerance: std::time::Duration) -> std::cmp::Ordering {
    let (Some(left), Some(right)) = (left, right) else { return std::cmp::Ordering::Equal };
    if left.duration_since(right).is_ok_and(|delta| delta > tolerance) {
        std::cmp::Ordering::Greater
    } else if right.duration_since(left).is_ok_and(|delta| delta > tolerance) {
        std::cmp::Ordering::Less
    } else {
        std::cmp::Ordering::Equal
    }
}
type FileMap = BTreeMap<String, (String, u64, Option<SystemTime>)>;
type FileInfo = (u64, Option<SystemTime>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncCopy {
    pub from: PathBuf,
    pub to: PathBuf,
    pub size: u64,
    source: FileInfo,
    target: Option<FileInfo>,
    from_root: PathBuf,
    to_root: PathBuf,
}

impl SyncCopy {
    pub fn validate(&self) -> Result<(), String> {
        for (root, path, expected) in [
            (&self.from_root, &self.from, Some(self.source)),
            (&self.to_root, &self.to, self.target),
        ] {
            let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
            if crate::archive::safe_join(root, &relative.to_string_lossy()).as_deref() != Some(path) {
                return Err(format!("Path changed since comparison: {}", path.display()));
            }
            match path.symlink_metadata() {
                Ok(m) if m.is_file() && Some((m.len(), Some(m.modified().map_err(|e| e.to_string())?))) == expected => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound && expected.is_none() => {}
                Ok(_) | Err(_) => return Err(format!("File changed since comparison: {}", path.display())),
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncPlan {
    pub copies: Vec<SyncCopy>,
    pub virtual_copies: Vec<VirtualCopy>,
    pub ask_overwrites: bool,
    directions: [(usize, u64); 2],
    pub deletions: Vec<SyncDeletion>,
}

impl SyncPlan {
    fn is_empty(&self) -> bool {
        self.copies.is_empty() && self.virtual_copies.is_empty() && self.deletions.is_empty()
    }

    pub fn summary(&self) -> String {
        let [(lr, lb), (rl, rb)] = self.directions;
        let mut text = format!("Left to right: {lr} file(s), {}\nRight to left: {rl} file(s), {}", crate::format::human(lb), crate::format::human(rb));
        if !self.deletions.is_empty() {
            text.push_str(&format!("\nMove {} right-only file(s) to the Recycle Bin.", self.deletions.len()));
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncDeletion {
    pub path: PathBuf,
    left: PathBuf,
    right: PathBuf,
    relative: String,
    expected: FileInfo,
}

impl SyncDeletion {
    pub fn validate(&self) -> Result<(), String> {
        validate_mirror_roots(&self.left, &self.right)?;
        let changed = || format!("File changed since comparison: {}", self.path.display());
        let missing = crate::archive::safe_join(&self.left, &self.relative).ok_or_else(changed)?;
        if !missing.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            || crate::archive::safe_join(&self.right, &self.relative).as_ref() != Some(&self.path)
        {
            return Err(changed());
        }
        let meta = self.path.symlink_metadata().map_err(|_| changed())?;
        if !meta.is_file() || crate::safe_output::is_reparse(&meta) || (meta.len(), meta.modified().ok()) != self.expected {
            return Err(changed());
        }
        Ok(())
    }
}

fn validate_mirror_roots(left: &Path, right: &Path) -> Result<(), String> {
    for path in [left, right] {
        if !path.is_absolute() || path.ancestors().any(|ancestor| {
            ancestor.symlink_metadata().map_or(true, |meta| !meta.is_dir() || crate::safe_output::is_reparse(&meta))
        }) {
            return Err(format!("Asymmetric synchronization requires a direct directory path: {}", path.display()));
        }
    }
    let canonical = |path: &Path| path.canonicalize().map(|value| PathBuf::from(value.to_string_lossy().to_lowercase()))
        .map_err(|e| format!("{}: {e}", path.display()));
    let left = canonical(left)?;
    let right = canonical(right)?;
    if left.starts_with(&right) || right.starts_with(&left) {
        return Err("Asymmetric synchronization requires two disjoint directories.".into());
    }
    Ok(())
}

type ContentCache = HashMap<(PathBuf, PathBuf), (FileInfo, FileInfo, bool)>;

struct CompareState {
    methods: Vec<crate::plugins::content::Method>,
    any: bool,
    cache: Option<Arc<Mutex<ContentCache>>>,
    cancel: Arc<AtomicBool>,
    ignored: Arc<crate::ignore_list::IgnoreList>,
    filter: Option<SyncFilter>,
}

struct SyncFilter {
    rule: crate::search::EntryFilter,
    matcher: crate::search::ContentMatcher,
    scope: FilterScope,
    invert: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterScope {
    Either,
    Both,
    Left,
    LeftOrSingle,
    Right,
    RightOrSingle,
}

impl FilterScope {
    const ALL: [Self; 6] = [Self::Either, Self::Both, Self::Left, Self::LeftOrSingle, Self::Right, Self::RightOrSingle];

    fn label(self) -> &'static str {
        match self {
            Self::Either => "Either side",
            Self::Both => "Both sides or single file",
            Self::Left => "Left side",
            Self::LeftOrSingle => "Left side or single file",
            Self::Right => "Right side",
            Self::RightOrSingle => "Right side or single file",
        }
    }

    fn includes(self, left: Option<bool>, right: Option<bool>) -> bool {
        match self {
            Self::Either => left == Some(true) || right == Some(true),
            Self::Both => left.unwrap_or(true) && right.unwrap_or(true) && (left.is_some() || right.is_some()),
            Self::Left => left == Some(true),
            Self::LeftOrSingle => left.or(right) == Some(true),
            Self::Right => right == Some(true),
            Self::RightOrSingle => right.or(left) == Some(true),
        }
    }
}

impl SyncFilter {
    fn matches(&self, root: &Path, file: Option<&(String, u64, Option<SystemTime>)>, cancel: &AtomicBool) -> Result<Option<bool>, String> {
        let Some((relative, _, _)) = file else { return Ok(None); };
        let path = root.join(relative);
        let check = || -> io::Result<bool> {
            let metadata = path.symlink_metadata()?;
            if !metadata.is_file() || crate::safe_output::is_reparse(&metadata) {
                return Err(io::Error::other("File changed during comparison."));
            }
            self.rule.matches_path_with(&path, &metadata, cancel, Some(&self.matcher))
        };
        check().map(Some).map_err(|error| format!("{}: {error}", path.display()))
    }
}

impl CompareState {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) { Err("Cancelled.".into()) } else { Ok(()) }
    }

    fn matches(&self, left: PathBuf, right: PathBuf, a: FileInfo, b: FileInfo) -> Result<bool, String> {
        let Some(cache) = &self.cache else { return Ok(true) };
        let mut supported = false;
        for method in &self.methods {
            if let Some(hit) = method.compare(&left,&right,&self.cancel).map_err(|e|e.to_string())? {
                supported = true;
                if hit == self.any {return Ok(hit);}
            }
        }
        if supported {return Ok(!self.any);}
        if a.0 != b.0 {return Ok(false);}
        let key = (left, right);
        if let Some((_, _, equal)) = cache.lock().unwrap().get(&key).filter(|(old_a, old_b, _)| *old_a == a && *old_b == b) {
            return Ok(*equal);
        }
        let equal = crate::ops::compare_files_while(&key.0, &key.1, || !self.cancel.load(Ordering::Relaxed))
            .map_err(|e| format!("{} / {}: {e}", key.0.display(), key.1.display()))?.is_none();
        let mut cache = cache.lock().unwrap();
        if cache.len() >= 8192 {
            cache.clear();
        }
        cache.insert(key, (a, b, equal));
        Ok(equal)
    }
}

fn check_name(names: &mut BTreeMap<String, String>, root: &Path, key: &str, path: &str) -> Result<(), String> {
    if let Some(other) = names.insert(key.to_owned(), path.to_owned()) {
        return Err(format!("Ambiguous names in {}: {other} and {path}", root.display()));
    }
    Ok(())
}

fn collect(root: &Path, subdirs: bool, mask: &MaskSet, state: &CompareState) -> Result<(FileMap, BTreeMap<String, String>), String> {
    let mut out = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut dirs = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = root.join(&rel);
        let explain = |e: io::Error| format!("{}: {e}", dir.display());
        let rd = std::fs::read_dir(&dir).map_err(explain)?;
        for e in rd {
            state.check()?;
            let e = e.map_err(explain)?;
            let m = e.metadata().map_err(|error| format!("{}: {error}", e.path().display()))?;
            if !state.ignored.is_empty() && state.ignored.hides(&e.path(), m.is_dir()) {
                continue;
            }
            let name = e.file_name();
            let name = name.to_str().ok_or_else(|| format!("Unsupported file name: {}", e.path().display()))?;
            let path = rel.join(name).into_os_string().into_string().unwrap();
            let key = path.to_lowercase();
            check_name(&mut names, root, &key, &path)?;
            if crate::safe_output::is_reparse(&m) {
                if (m.is_dir() && subdirs) || (!m.is_dir() && mask.matches(name, false)) {
                    return Err(format!("Cannot compare a link or reparse point: {}", e.path().display()));
                }
                continue;
            }
            if m.is_dir() {
                if subdirs {
                    stack.push(PathBuf::from(&path));
                    dirs.insert(key, path);
                }
            } else if mask.matches(name, false) {
                let modified = m.modified().map_err(|error| format!("{}: {error}", e.path().display()))?;
                out.insert(key, (path, m.len(), Some(modified)));
            }
        }
    }
    Ok((out, dirs))
}

/// Compares two directory trees (case-insensitive paths, 2 s time tolerance).
fn compare_with(left: &Path, right: &Path, subdirs: bool, mask: &MaskSet, ignore_date: bool, options: &CompareState) -> Result<Vec<Item>, String> {
    options.check()?;
    let (l, ld) = collect(left, subdirs, mask, options)?;
    let (r, rd) = collect(right, subdirs, mask, options)?;
    for (key, path) in &ld {
        if r.contains_key(key) || rd.get(key).is_some_and(|other| other != path) {
            return Err(format!("Conflicting directory in the comparison: {path}"));
        }
    }
    if let Some((_, path)) = rd.iter().find(|(key, _)| l.contains_key(*key)) {
        return Err(format!("Conflicting directory in the comparison: {path}"));
    }
    let mut keys: Vec<&String> = l.keys().chain(r.keys()).collect();
    keys.sort();
    keys.dedup();
    if !options.ignored.is_empty() {
        keys.retain(|key| {
            let lpath = l.get(*key).or_else(|| r.get(*key)).map(|(rel, _, _)| left.join(rel));
            let rpath = r.get(*key).or_else(|| l.get(*key)).map(|(rel, _, _)| right.join(rel));
            !lpath.is_some_and(|path| options.ignored.hides(&path, false))
                && !rpath.is_some_and(|path| options.ignored.hides(&path, false))
        });
    }
    let mut items = Vec::new();
    for k in keys {
        options.check()?;
        let a = l.get(k);
        let b = r.get(k);
        if let Some(filter) = &options.filter {
            let left_matches = filter.matches(left, a, &options.cancel)?;
            let right_matches = filter.matches(right, b, &options.cancel)?;
            if filter.scope.includes(left_matches, right_matches) == filter.invert { continue; }
        }
        let state = match (a, b) {
            (Some(_), None) => State::LeftOnly,
            (None, Some(_)) => State::RightOnly,
            (Some((left_path, sa, ta)), Some((right_path, sb, tb))) => {
                let order = compare_dates(*ta, *tb);
                if ignore_date || order.is_eq() {
                    if (sa == sb || (options.cache.is_some() && !options.methods.is_empty())) && options.matches(left.join(left_path), right.join(right_path), (*sa, *ta), (*sb, *tb))? {
                        State::Equal
                    } else {
                        State::Differ
                    }
                } else if order.is_gt() {
                    State::LeftNewer
                } else {
                    State::RightNewer
                }
            }
            (None, None) => State::Equal,
        };
        let rel = a.or(b).map(|(s, _, _)| s.clone()).unwrap_or_default();
        items.push(Item {
            rel,
            left_rel: a.map(|(path, _, _)| path.clone()),
            right_rel: b.map(|(path, _, _)| path.clone()),
            left: a.map(|(_, s, t)| (*s, *t)),
            right: b.map(|(_, s, t)| (*s, *t)),
            state,
            action: default_action(state),
        });
    }
    Ok(items)
}

pub enum SyncResult {
    Open,
    Close,
    Start(SyncPlan),
}

const MIN_PATH_WIDTH: f32 = 96.0;
const FILE_INFO_WIDTH: f32 = 200.0;
const DIRECTION_WIDTH: f32 = 36.0;
const DETAILS_WIDTH: f32 = 2.0 * FILE_INFO_WIDTH + DIRECTION_WIDTH;

fn result_columns(row: Rect, path_width: f32) -> [Rect; 4] {
    let left_info = row.width() - path_width - DIRECTION_WIDTH - FILE_INFO_WIDTH;
    let mut x = row.left();
    [path_width, left_info, DIRECTION_WIDTH, FILE_INFO_WIDTH].map(|width| {
        let rect = Rect::from_min_size(pos2(x, row.top()), vec2(width, row.height()));
        x += width;
        rect
    })
}

pub struct SyncTool {
    left: String,
    right: String,
    mask: String,
    filter_scope: FilterScope,
    invert_filter: bool,
    subdirs: bool,
    ignore_date: bool,
    by_content: bool,
    pub(crate) plugins: Vec<crate::plugins::Plugin>,
    pub(crate) presets: Vec<crate::search::Preset>,
    methods: Vec<crate::plugins::content::Method>,
    choices: Option<Vec<crate::plugins::content::Method>>,
    any_method: bool,
    asymmetric: bool,
    profile_name: String,
    content_cache: Arc<Mutex<ContentCache>>,
    cancel: Arc<AtomicBool>,
    show: [bool; 4],
    items: Vec<Item>,
    path_width: Option<f32>,
    panel_locations: [Option<Location>; 2],
    virtual_roots: Option<VirtualRoots>,
    recheck: HashSet<String>,
    running: Option<Receiver<Result<(Vec<Item>, Option<VirtualRoots>), String>>>,
    status: String,
    confirm: Option<SyncPlan>,
    confirm_deletions: bool,
    pub(crate) ignored: Arc<crate::ignore_list::IgnoreList>,
}

impl SyncTool {
    pub fn new(left: &Path, right: &Path) -> SyncTool {
        SyncTool {
            left: left.to_string_lossy().into_owned(),
            right: right.to_string_lossy().into_owned(),
            mask: "*.*".into(),
            filter_scope: FilterScope::Either,
            invert_filter: false,
            subdirs: true,
            ignore_date: false,
            by_content: false,
            plugins: Vec::new(), presets: Vec::new(), methods: Vec::new(), choices: None, any_method: false,
            asymmetric: false,
            profile_name: String::new(),
            content_cache: Arc::default(),
            cancel: Arc::default(),
            show: [false, true, true, true],
            items: Vec::new(),
            path_width: None,
            panel_locations: [None, None],
            virtual_roots: None,
            recheck: HashSet::new(),
            running: None,
            status: "Press Compare to start.".into(),
            confirm: None,
            confirm_deletions: false,
            ignored: Arc::default(),
        }
    }

    pub(crate) fn from_panels(left: &Location, right: &Location) -> Option<Self> {
        let supported = |loc: &Location| loc.fs_path().is_some() || match loc {
            Location::Archive { archive, .. } => crate::archive::format_of(&archive.to_string_lossy()) == Some(crate::archive::Format::Zip),
            Location::Remote { conn, .. } => conn.params.protocol.is_ftp(),
            _ => false,
        };
        if !supported(left) || !supported(right) || (left.fs_path().is_none() && right.fs_path().is_none()) {
            return None;
        }
        let mut tool = Self::new(left.fs_path().unwrap_or(Path::new("")), right.fs_path().unwrap_or(Path::new("")));
        for ((text, loc), binding) in [(&mut tool.left, left), (&mut tool.right, right)].into_iter().zip(&mut tool.panel_locations) {
            if loc.fs_path().is_none() {
                *text = loc.display();
                *binding = Some(loc.clone());
            }
        }
        Some(tool)
    }

    pub(crate) fn load_profile(&mut self, profiles: &crate::ini::Ini, section: &str, paths: bool) -> bool {
        if profiles.section(section).is_none() {
            return false;
        }
        if paths {
            self.left = profiles.get_or(section, "Left", &self.left).to_owned();
            self.right = profiles.get_or(section, "Right", &self.right).to_owned();
        }
        self.mask = profiles.get_or(section, "Mask", "*.*").into();
        self.filter_scope = profiles.get_i64(section, "FilterScope").and_then(|value| usize::try_from(value).ok())
            .and_then(|index| FilterScope::ALL.get(index)).copied().unwrap_or(FilterScope::Either);
        self.invert_filter = profiles.get_bool(section, "InvertFilter", false);
        self.subdirs = profiles.get_bool(section, "Subdirectories", true);
        self.ignore_date = profiles.get_bool(section, "IgnoreDate", false);
        self.by_content = profiles.get_bool(section, "ByContent", false);
        self.asymmetric = profiles.get_bool(section, "Asymmetric", false);
        self.show = std::array::from_fn(|i| profiles.get_bool(section, &format!("Show{i}"), i != 0));
        true
    }

    fn save_profile(&self, profiles: &mut crate::ini::Ini, section: &str) {
        profiles.set(section, "Left", &self.left);
        profiles.set(section, "Right", &self.right);
        profiles.set(section, "Mask", &self.mask);
        profiles.set(section, "FilterScope", self.filter_scope as u8);
        profiles.set(section, "InvertFilter", self.invert_filter as u8);
        profiles.set(section, "Subdirectories", self.subdirs as u8);
        profiles.set(section, "IgnoreDate", self.ignore_date as u8);
        profiles.set(section, "ByContent", self.by_content as u8);
        profiles.set(section, "Asymmetric", self.asymmetric as u8);
        for (i, visible) in self.show.iter().enumerate() {
            profiles.set(section, &format!("Show{i}"), *visible as u8);
        }
    }

    pub(crate) fn start(&mut self, ctx: &egui::Context) {
        let (l, r) = (PathBuf::from(self.left.trim()), PathBuf::from(self.right.trim()));
        self.items.clear();
        self.virtual_roots = None;
        self.stop();
        let filter = if self.mask.trim_start().starts_with(['>', '<']) {
            match crate::search::EntryFilter::parse(&self.mask, &self.presets, &self.plugins) {
                Ok(rule) => Some(rule),
                Err(error) => {
                    self.status = format!("Comparison stopped. {error}");
                    return;
                }
            }
        } else {
            None
        };
        let (tx, rx) = channel();
        self.cancel = Arc::default();
        let methods = self.methods.clone();
        let any = self.any_method;
        let cache = self.by_content.then(|| self.content_cache.clone());
        let cancel = self.cancel.clone();
        let ignored = self.ignored.clone();
        let scope = self.filter_scope;
        let invert = self.invert_filter;
        let mask = MaskSet::parse(if filter.is_some() { "*.*" } else { &self.mask });
        let (subdirs, ignore, asymmetric, ctx) = (self.subdirs, self.ignore_date, self.asymmetric, ctx.clone());
        let bindings = self.panel_locations.clone();
        let texts = [self.left.clone(), self.right.clone()];
        let recheck = self.recheck.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let filter = if let Some(rule) = filter {
                    let matcher = rule.content_matcher().map_err(|error| error.to_string())?;
                    Some(SyncFilter { rule, matcher, scope, invert })
                } else { None };
                let state = CompareState { methods, any, cache, cancel, ignored, filter };
                let [left_text, right_text] = texts;
                let left = virtual_dirs::resolve(l.clone(), &bindings, &left_text)?;
                let right = virtual_dirs::resolve(r.clone(), &bindings, &right_text)?;
                if left.fs_path().is_none() || right.fs_path().is_none() {
                    if asymmetric || state.cache.is_some() || state.filter.is_some() {
                        return Err("ZIP and FTP synchronization supports size, date and file masks. Clear Asymmetric, By content and saved search filters.".into());
                    }
                    return virtual_dirs::compare([left, right], subdirs, &mask, ignore, &state, &recheck)
                        .map(|(items, roots)| (items, Some(roots)));
                }
                if !l.is_dir() || !r.is_dir() { return Err("Both directories must exist.".into()); }
                if asymmetric { validate_mirror_roots(&l, &r)?; }
                let mut items = compare_with(&l, &r, subdirs, &mask, ignore, &state)?;
                if asymmetric {
                    for item in &mut items {
                        item.action = match item.state {
                            State::Equal => Action::None,
                            State::RightOnly => Action::DeleteRight,
                            _ => Action::ToRight,
                        };
                    }
                }
                Ok((items, None))
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.running = Some(rx);
        self.status = "Comparing...".into();
    }

    pub(crate) fn recheck_after_transfer(&mut self) {
        self.recheck.extend(self.items.iter().filter(|item| item.action != Action::None && self.visible(item))
            .map(|item| item.rel.to_lowercase()).collect::<Vec<_>>());
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.running = None;
    }

    fn visible(&self, it: &Item) -> bool {
        match it.state {
            State::Equal => self.show[0],
            State::LeftNewer | State::RightNewer | State::Differ => self.show[1],
            State::LeftOnly => self.show[2],
            State::RightOnly => self.show[3],
        }
    }

    fn visible_rows(&self) -> Vec<usize> {
        (0..self.items.len()).filter(|&i| self.visible(&self.items[i])).collect()
    }

    fn transfers<'a>(&'a self, rows: &'a [usize]) -> impl Iterator<Item = &'a Item> {
        rows.iter().filter_map(|&i| {
            let item = &self.items[i];
            (item.action != Action::None).then_some(item)
        })
    }

    fn plan(&self, rows: &[usize]) -> SyncPlan {
        let (left, right) = (Path::new(self.left.trim()), Path::new(self.right.trim()));
        let mut directions = [(0, 0u64); 2];
        let mut deletions = Vec::new();
        let mut virtual_copies = Vec::new();
        let copies = self.transfers(rows).filter_map(|item| {
            let l = left.join(item.left_rel.as_deref().unwrap_or(&item.rel));
            let r = right.join(item.right_rel.as_deref().unwrap_or(&item.rel));
            if item.action == Action::DeleteRight {
                deletions.push(SyncDeletion { path: r, left: left.into(), right: right.into(), relative: item.rel.clone(), expected: item.right.unwrap() });
                return None;
            }
            let (index, from, to, source, target, from_root, to_root) = if item.action == Action::ToRight {
                (0, l, r, item.left.unwrap(), item.right, left, right)
            } else {
                (1, r, l, item.right.unwrap(), item.left, right, left)
            };
            directions[index].0 += 1;
            directions[index].1 = directions[index].1.saturating_add(source.0);
            if let Some(roots) = &self.virtual_roots {
                virtual_copies.push(roots.copy(item, index));
                return None;
            }
            Some(SyncCopy { from, to, source, target, size: source.0, from_root: from_root.into(), to_root: to_root.into() })
        }).collect();
        SyncPlan { copies, virtual_copies, directions, ask_overwrites: true, deletions }
    }

    fn results(&mut self, ui: &mut Ui, pal: &Palette, rows: &[usize]) {
        const ROW_HEIGHT: f32 = 19.0;
        const HEADER_HEIGHT: f32 = 24.0;
        egui::Frame::new().fill(pal.list_bg).stroke(Stroke::new(1.0, pal.border)).inner_margin(4.0).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let height = crate::dialogs::list_height(ui, 320.0, 44.0) - HEADER_HEIGHT;
            let available = ui.available_width();
            let fit_width = if rows.len() as f32 * ROW_HEIGHT > height {
                available - ui.spacing().scroll.allocated_width()
            } else {
                available
            };
            let path_width = self.path_width.unwrap_or_else(|| (fit_width - DETAILS_WIDTH).max(MIN_PATH_WIDTH));
            let table_width = (path_width + DETAILS_WIDTH).max(fit_width);
            let (header, _) = ui.allocate_exact_size(vec2(available, HEADER_HEIGHT), Sense::hover());
            let font = FontId::proportional(12.5);
            let mono = FontId::monospace(12.0);
            let result = egui::ScrollArea::both().id_salt("sync-results-table")
                .max_height(height).auto_shrink([false, false])
                .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
                    ui.set_min_width(table_width);
                    for (n, &index) in rows[range.clone()].iter().enumerate() {
                        let (row, _) = ui.allocate_exact_size(vec2(table_width, ROW_HEIGHT), Sense::hover());
                        if (range.start + n) % 2 == 1 {
                            ui.painter().rect_filled(row, 0.0, pal.hover.gamma_multiply(0.5));
                        }
                        let item = &mut self.items[index];
                        let [path, left, direction, right] = result_columns(row, path_width);
                        let path = path.shrink2(vec2(4.0, 0.0));
                        let painter = ui.painter();
                        let mut job = egui::text::LayoutJob::simple_singleline(item.rel.clone(), font.clone(), pal.text);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(path.width());
                        let galley = painter.layout_job(job);
                        let at = Align2::LEFT_CENTER.anchor_size(path.left_center(), galley.size()).min;
                        let visible = path.intersect(ui.clip_rect());
                        if visible.is_positive() && (galley.elided || !visible.contains_rect(Rect::from_min_size(at, galley.size()))) {
                            ui.interact(visible, ui.scope_id().with(("sync-path", index)), Sense::hover()).on_hover_text(item.rel.as_str());
                        }
                        painter.with_clip_rect(path).galley(at, galley, pal.text);
                        for (cell, info) in [(left, item.left), (right, item.right)] {
                            if let Some((size, modified)) = info {
                                let text = format!("{}  {}", crate::format::thousands(size),
                                    modified.map(crate::format::datetime).unwrap_or_default());
                                painter.with_clip_rect(cell).text(cell.right_center() - vec2(4.0, 0.0),
                                    Align2::RIGHT_CENTER, text, mono.clone(), pal.text);
                            }
                        }
                        let (symbol, color) = match item.action {
                            Action::ToRight => ("→", pal.accent),
                            Action::ToLeft => ("←", Color::GREEN),
                            Action::DeleteRight => ("×", pal.error),
                            Action::None if item.state == State::Equal => ("=", pal.text_dim),
                            Action::None => ("≠", pal.error),
                        };
                        let arrow = direction.shrink2(vec2(4.0, 1.0));
                        let response = ui.interact(arrow, ui.scope_id().with(("sync-arrow", index)), Sense::click());
                        let fill = if response.hovered() { pal.pressed } else { pal.bar };
                        painter.rect(arrow, 3.0, fill, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
                        painter.text(arrow.center(), Align2::CENTER_CENTER, symbol, FontId::proportional(14.0), color);
                        if response.on_hover_text(if self.asymmetric { "Click to include or skip this action" } else { "Click to change the direction" }).clicked() {
                            item.action = match (item.action, item.left.is_some(), item.right.is_some()) {
                                (Action::None, false, true) if self.asymmetric => Action::DeleteRight,
                                (Action::ToRight | Action::DeleteRight, _, _) if self.asymmetric => Action::None,
                                (Action::None, true, _) => Action::ToRight,
                                (Action::None, false, _) => Action::ToLeft,
                                (Action::ToRight, _, true) => Action::ToLeft,
                                (Action::ToRight, _, false) => Action::None,
                                (Action::ToLeft | Action::DeleteRight, _, _) => Action::None,
                            };
                        }
                    }
                });

            // Keep the header fixed vertically and align it with the scrolled rows.
            let origin = header.min - vec2(result.state.unclamped_offset().x, 0.0);
            let table = Rect::from_min_size(origin, vec2(table_width, HEADER_HEIGHT));
            let clip = Rect::from_x_y_ranges(result.inner_rect.x_range(), header.y_range());
            let cells = result_columns(table, path_width);
            let divider = cells[0].right();
            let handle = Rect::from_center_size(pos2(divider, header.center().y), vec2(8.0, HEADER_HEIGHT)).intersect(clip);
            if handle.is_positive() {
                let grip = ui.interact(handle, ui.scope_id().with("sync-path-width"), Sense::drag());
                if grip.hovered() || grip.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                }
                if grip.dragged() {
                    self.path_width = Some((path_width + grip.drag_delta().x).max(MIN_PATH_WIDTH));
                    ui.ctx().request_repaint();
                }
                grip.on_hover_text("Drag to resize the path column");
            }
            ui.painter().rect_filled(header, 0.0, pal.col_header_bg);
            ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, pal.border));
            let painter = ui.painter().with_clip_rect(clip);
            for (index, (cell, title)) in cells.into_iter().zip(["Path", "Left size / date", "↔", "Right size / date"]).enumerate() {
                let (at, align) = match index {
                    0 => (cell.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER),
                    2 => (cell.center(), Align2::CENTER_CENTER),
                    _ => (cell.right_center() - vec2(4.0, 0.0), Align2::RIGHT_CENTER),
                };
                painter.with_clip_rect(cell).text(at, align, title, font.clone(), pal.text);
                painter.vline(cell.right() - 0.5, cell.y_range(), Stroke::new(1.0, pal.col_sep));
            }
        });
    }

    pub fn ui(&mut self, ui: &mut Ui, pal: &Palette, profiles: &mut crate::ini::Ini, language: &crate::language::Language) -> SyncResult {
        let t = |key: &str, fallback: &'static str| language.text(key, fallback);
        if let Some(plan) = &mut self.confirm {
            ui.label(plan.summary());
            ui.checkbox(&mut plan.ask_overwrites, t("sync.confirm_overwrite", "Confirm overwrites"));
            if !plan.deletions.is_empty() {
                ui.checkbox(&mut self.confirm_deletions, t("sync.include_deletions", "Include the listed deletions"));
            }
            match crate::dialogs::buttons(ui, &[t("button.ok", "OK"), t("button.cancel", "Cancel")], Some(1)) {
                Some(0) => {
                    let mut plan = self.confirm.take().unwrap();
                    if !self.confirm_deletions { plan.deletions.clear(); }
                    if !plan.is_empty() { return SyncResult::Start(plan); }
                }
                Some(1) => self.confirm = None,
                _ => {}
            }
            return SyncResult::Open;
        }
        if let Some(rx) = &self.running {
            match rx.try_recv() {
                Ok(Ok((items, roots))) => {
                    let count = |s: State| items.iter().filter(|i| i.state == s).count();
                    self.status = format!(
                        "{} files: {} equal, {} newer left, {} newer right, {} different, {} left only, {} right only",
                        items.len(),
                        count(State::Equal),
                        count(State::LeftNewer),
                        count(State::RightNewer),
                        count(State::Differ),
                        count(State::LeftOnly),
                        count(State::RightOnly)
                    );
                    self.items = items;
                    self.virtual_roots = roots;
                    self.running = None;
                }
                Ok(Err(error)) => {
                    self.status = format!("Comparison stopped. {error}");
                    self.items.clear();
                    self.running = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.status = "Comparison stopped before producing a result.".into();
                    self.items.clear();
                    self.running = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut changed = false;
        match crate::dialogs::profile_control(ui, profiles, "SyncProfile:", &mut self.profile_name) {
            Some(crate::dialogs::ProfileAction::Load(section)) => changed |= self.load_profile(profiles, &section, true),
            Some(crate::dialogs::ProfileAction::Save(section)) => self.save_profile(profiles, &section),
            None => {}
        }
        egui::Grid::new("sync-grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label(t("sync.left", "Left:"));
            changed |= ui.add(crate::text_edit::field(&mut self.left, f32::INFINITY)).changed();
            ui.end_row();
            if self.mask.trim_start().starts_with(['>', '<']) {
                ui.label("Search filter:");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("sync-filter-scope").selected_text(self.filter_scope.label()).show_ui(ui, |ui| {
                        for scope in FilterScope::ALL {
                            changed |= ui.selectable_value(&mut self.filter_scope, scope, scope.label()).changed();
                        }
                    });
                    changed |= ui.checkbox(&mut self.invert_filter, "Invert").changed();
                });
                ui.end_row();
            }
            ui.label(t("sync.right", "Right:"));
            changed |= ui.add(crate::text_edit::field(&mut self.right, f32::INFINITY)).changed();
            ui.end_row();
            ui.label(t("sync.files", "Files:"));
            ui.horizontal(|ui| {
                changed |= ui.add(crate::text_edit::field(&mut self.mask, 160.0)).changed();
                if !self.presets.is_empty() {
                    changed |= crate::dialogs::search_filter_choices(ui, "sync-filter-presets", &mut self.mask, &self.presets);
                }
                changed |= ui.checkbox(&mut self.subdirs, t("sync.subdirs", "Subdirectories")).changed();
                changed |= ui.checkbox(&mut self.ignore_date, t("sync.ignore_date", "Ignore date (size only)")).changed();
                changed |= ui.checkbox(&mut self.by_content, t("sync.by_content", "By content")).changed();
                if self.by_content && self.plugins.iter().any(|p|p.enabled && p.kind==crate::plugins::Kind::Content) {
                    ui.menu_button(if self.methods.is_empty() { "WDX…" } else { "WDX ✓" }, |ui| {
                        let choices=self.choices.get_or_insert_with(|| self.plugins.iter().filter(|p|p.enabled && p.kind==crate::plugins::Kind::Content)
                            .filter_map(|p|crate::plugins::content::Method::choices(p).ok()).flatten().collect());
                        if choices.is_empty(){ui.label("No comparison methods available.");}
                        for m in choices {
                            let mut on=self.methods.contains(m);
                            if ui.checkbox(&mut on,format!("{} · {}",m.plugin.name(),m.name)).changed(){
                                if on {self.methods.push(m.clone());} else {self.methods.retain(|v|v!=m);}
                                changed=true;
                            }
                        }
                        if self.methods.len()>1 {changed |= ui.checkbox(&mut self.any_method,"Any method matches").changed();}
                    });
                }
                changed |= ui.checkbox(&mut self.asymmetric, t("sync.asymmetric", "Asymmetric"))
                    .on_hover_text(t("sync.asymmetric_hint", "Mirror the left folder to the right folder")).changed();
            });
            ui.end_row();
        });
        if changed {
            // Drop the receiver too: a late comparison belongs to the old paths.
            self.stop();
            self.items.clear();
            self.recheck.clear();
            self.status = "Press Compare to start.".into();
        }
        ui.horizontal(|ui| {
            let busy = self.running.is_some();
            let compare = crate::dialogs::action_button(ui, t("sync.compare", "Compare"), 96.0, !busy);
            if ui.add_enabled(!busy, compare).clicked() {
                let ctx = ui.ctx().clone();
                self.save_profile(profiles, "SyncProfile:<Last>");
                self.start(&ctx);
            }
            if busy {
                ui.spinner();
                if ui.button(t("sync.cancel_compare", "Cancel comparison")).clicked() {
                    self.stop();
                    self.status = "Comparison cancelled.".into();
                }
            }
            ui.separator();
            ui.label("Show:");
            ui.toggle_value(&mut self.show[0], "= equal");
            ui.toggle_value(&mut self.show[1], "\u{2260} different");
            ui.toggle_value(&mut self.show[2], "\u{2192} left only");
            ui.toggle_value(&mut self.show[3], "\u{2190} right only");
        });
        ui.label(RichText::new(&self.status).weak());
        let rows = self.visible_rows();
        self.results(ui, pal, &rows);
        let (mut to_right, mut to_left, mut deletes) = (0usize, 0usize, 0usize);
        for item in self.transfers(&rows) {
            match item.action {
                Action::ToRight => to_right += 1,
                Action::ToLeft => to_left += 1,
                Action::DeleteRight => deletes += 1,
                Action::None => {}
            }
        }
        let mut result = SyncResult::Open;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(if self.asymmetric { format!("{to_right} file(s) to copy right, {deletes} to delete on right") }
                else { format!("{to_right} file(s) to copy right, {to_left} to copy left") });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(t("button.close", "Close")).min_size(egui::vec2(84.0, 24.0))).clicked() {
                    result = SyncResult::Close;
                }
                let go = ui.add_enabled(to_left + to_right + deletes > 0 && self.running.is_none(),
                    egui::Button::new(t("sync.run", "Synchronize")).min_size(egui::vec2(110.0, 24.0)));
                if go.clicked() {
                    self.confirm_deletions = false;
                    self.confirm = Some(self.plan(&rows));
                }
            });
        });
        if matches!(result, SyncResult::Open) && self.confirm.is_none()
            && self.running.is_none() && crate::dialogs::default_enter(ui) {
            self.start(ui.ctx());
        }
        result
    }
}

pub(crate) fn import_tc_profiles(source: &crate::ini::Ini, profiles: &mut crate::ini::Ini, mut note: impl FnMut(&str, &str)) {
    let Some(section) = source.section("SyncOptions") else { return };
    for (key, flags) in &section.entries {
        let Some((name, suffix)) = key.rsplit_once('_') else { continue };
        if !suffix.eq_ignore_ascii_case("Flags") || name.trim().is_empty() { continue; }
        let destination = format!("SyncProfile:{name}");
        let paths = ["L", "R", "Wcs"].map(|suffix| section.get(&format!("{name}_{suffix}")));
        let mut blocks = flags.trim().split('|');
        let compare = blocks.next().and_then(|block| block.parse::<u8>().ok());
        let display = blocks.next().and_then(|block| block.parse::<u8>().ok());
        let sort = blocks.next().and_then(|block| block.parse::<i32>().ok());
        let criteria = blocks.next().map_or(Some(0), |block| block.parse::<i32>().ok());
        let [Some(left), Some(right), mask] = paths else {
            note(key, "Skipped synchronization profile with missing paths");
            continue;
        };
        let (Some(compare), Some(display), Some(_), Some(criteria @ -6..=6)) = (compare, display, sort, criteria) else {
            note(key, "Skipped synchronization profile with invalid flags or unsupported search criteria");
            continue;
        };
        let mask = mask.filter(|mask| !mask.trim().is_empty()).unwrap_or("*.*");
        let directions = display & 13;
        if blocks.next().is_some() || compare & !15 != 0 || display & !63 != 0
            || display & 48 != 48 || !matches!(directions, 0 | 13)
        {
            note(key, "Skipped synchronization profile with unsupported compare, display or mask settings");
            continue;
        }
        if profiles.section(&destination).is_some() {
            note(key, "Kept existing synchronization profile");
            continue;
        }
        for (field, value) in [("Left", left), ("Right", right), ("Mask", mask)] {
            profiles.set(&destination, field, value);
        }
        profiles.set(&destination, "FilterScope", criteria.unsigned_abs().saturating_sub(1));
        profiles.set(&destination, "InvertFilter", u8::from(criteria < 0));
        for (field, bit) in [("Subdirectories", 1), ("ByContent", 2), ("IgnoreDate", 4), ("Asymmetric", 8)] {
            profiles.set(&destination, field, u8::from(compare & bit != 0));
        }
        for (index, visible) in [display & 2 != 0, directions != 0, directions != 0, directions != 0].into_iter().enumerate() {
            profiles.set(&destination, &format!("Show{index}"), u8::from(visible));
        }
        note(key, "Imported synchronization settings with MCommander sort order");
        for suffix in ["L", "R", "Wcs"] {
            note(&format!("{name}_{suffix}"), "Used synchronization profile setting");
        }
    }
}

#[test]
fn imports_each_documented_sync_search_scope_and_inversion() {
    let mut ini = crate::ini::Ini::default();
    for mode in -6_i32..=6 {
        for (key, value) in [("L", r"C:\left"), ("R", r"C:\right"), ("Wcs", ">Saved find")] {
            ini.set("SyncOptions", &format!("Scope{mode}_{key}"), value);
        }
        ini.set("SyncOptions", &format!("Scope{mode}_Flags"), format!("3|63|-8|{mode}"));
    }
    let mut imported = crate::ini::Ini::default();
    import_tc_profiles(&ini, &mut imported, |_, _| {});
    for mode in -6_i64..=6 {
        let profile = format!("SyncProfile:Scope{mode}");
        assert_eq!(imported.get(&profile, "Mask"), Some(">Saved find"));
        assert_eq!(imported.get_i64(&profile, "FilterScope"), Some(mode.unsigned_abs().saturating_sub(1) as i64));
        assert_eq!(imported.get_bool(&profile, "InvertFilter", false), mode < 0);
    }
}

impl Drop for SyncTool {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn p1_sync_preset_keeps_both_files_when_the_search_matches_only_one_side() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("paired.txt"), b"a").unwrap();
    std::fs::write(right.join("paired.txt"), b"longer").unwrap();
    std::fs::write(right.join("excluded.txt"), b"b").unwrap();
    let source = crate::ini::Ini::parse(&format!(
        "[Searches]\nShared_SearchFor=*.txt\nShared_plugin=tc.size.bytes > 3\n\
         [SyncOptions]\nWork_L={}\nWork_R={}\nWork_Wcs=>Shared\nWork_Flags=11|63|-8\n",
        left.display(), right.display(),
    ));
    let mut config = crate::config::Config::default();
    assert!(config.import_tc_audit(&source).0.is_empty());
    let mut sync = SyncTool::new(&left, &right);
    sync.presets = config.search_presets;
    assert!(sync.load_profile(&config.tool_profiles, "SyncProfile:Work", true));
    sync.start(&egui::Context::default());
    let (items, _) = sync.running.take().unwrap().recv_timeout(std::time::Duration::from_secs(8)).unwrap().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].rel, "paired.txt");
    assert!(items[0].left.is_some() && items[0].right.is_some());
    assert_eq!(items[0].action, Action::ToRight);
    sync.filter_scope = FilterScope::Both;
    sync.start(&egui::Context::default());
    let (items, _) = sync.running.take().unwrap().recv_timeout(std::time::Duration::from_secs(8)).unwrap().unwrap();
    assert!(items.is_empty());
    sync.invert_filter = true;
    let mut settings = crate::ini::Ini::default();
    sync.save_profile(&mut settings, "SyncProfile:Filter");
    let mut restored = SyncTool::new(&left, &right);
    assert!(restored.load_profile(&settings, "SyncProfile:Filter", true));
    assert!(restored.filter_scope == FilterScope::Both && restored.invert_filter);
}

struct Color;
impl Color {
    const GREEN: egui::Color32 = egui::Color32::from_rgb(0x2E, 0x9E, 0x3E);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn asymmetric_plan_checks_visibility_missing_source_and_changed_target() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        std::fs::write(left.join("left-only.txt"), b"new").unwrap();
        let remove = right.join("right-only.txt");
        std::fs::write(&remove, b"old").unwrap();
        std::fs::write(right.join("excluded.bin"), b"keep").unwrap();
        let mut tool = SyncTool::new(&left, &right);
        tool.asymmetric = true;
        tool.mask = "*.txt".into();
        tool.start(&egui::Context::default());
        (tool.items, tool.virtual_roots) = tool.running.take().unwrap().recv_timeout(Duration::from_secs(5)).unwrap().unwrap();

        let plan = tool.plan(&tool.visible_rows());
        assert_eq!(plan.copies.len(), 1);
        assert_eq!(plan.deletions.len(), 1);
        let deletion = &plan.deletions[0];
        assert_eq!(deletion.path, remove);
        deletion.validate().unwrap();
        tool.show[3] = false;
        assert!(tool.plan(&tool.visible_rows()).deletions.is_empty());
        std::fs::write(left.join("right-only.txt"), b"appeared during confirmation").unwrap();
        assert!(deletion.validate().is_err());
        std::fs::remove_file(left.join("right-only.txt")).unwrap();
        std::fs::write(&remove, b"changed on the right").unwrap();
        assert!(deletion.validate().is_err());
        assert!(validate_mirror_roots(dir.path(), &right).is_err());
        assert_eq!(std::fs::read(right.join("excluded.bin")).unwrap(), b"keep");
    }

    #[test]
    fn sync_results_resize_paths_and_scroll_to_the_direction_buttons() {
        let mut tool = SyncTool::new(Path::new("left"), Path::new("right"));
        let path = format!("Plugins\\{}\\Calibration.txt", "LongDirectory".repeat(12));
        tool.items.push(Item {
            rel: path.clone(), left_rel: None, right_rel: Some(path.clone()), left: None,
            right: Some((25, None)), state: State::RightOnly, action: Action::ToLeft,
        });
        let ctx = egui::Context::default();
        let pal = Palette::dark();
        let draw = |tool: &mut SyncTool, events| {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(780.0, 530.0))),
                events, ..Default::default()
            }, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    tool.ui(ui, &pal, &mut crate::ini::Ini::default(), &crate::language::Language::default());
                });
            });
            output.textures_delta.clear();
            output
        };
        let text = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some((Rect::from_min_size(text.pos, text.galley.size()), shape.clip_rect, text.galley.elided))
                }
                _ => None,
            }).unwrap_or_else(|| panic!("Missing result label {label}"))
        };
        let click = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };

        draw(&mut tool, vec![]);
        let initial = draw(&mut tool, vec![]);
        let (header, path_column, _) = text(&initial, "Path");
        let (row, _, was_truncated) = text(&initial, &path);
        assert!(was_truncated);
        let divider = pos2(path_column.right(), header.center().y);
        let end = divider + vec2(220.0, 0.0);
        let hover = draw(&mut tool, vec![egui::Event::PointerMoved(divider)]);
        assert_eq!(hover.platform_output.cursor_icon, egui::CursorIcon::ResizeColumn);
        draw(&mut tool, vec![click(divider, true)]);
        draw(&mut tool, vec![egui::Event::PointerMoved(end)]);
        draw(&mut tool, vec![click(end, false)]);
        let resized = draw(&mut tool, vec![]);
        let (_, new_column, _) = text(&resized, "Path");
        assert!((new_column.right() - end.x).abs() <= 2.0);
        assert_eq!(tool.items[0].action, Action::ToLeft);
        assert_eq!(tool.plan(&tool.visible_rows()).copies[0].from, Path::new("right").join(&path));

        draw(&mut tool, vec![
            egui::Event::PointerMoved(row.center()),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point, delta: vec2(-400.0, 0.0),
                phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let mut scrolled = draw(&mut tool, vec![]);
        for _ in 0..12 {
            scrolled = draw(&mut tool, vec![]);
        }
        let (scrolled_header, _, _) = text(&scrolled, "Path");
        assert!(scrolled_header.left() < header.left() - 50.0);
        let (_, body_clip, _) = text(&scrolled, &path);
        let (_, header_clip, _) = text(&scrolled, "Path");
        assert!((body_clip.right() + 4.0 - header_clip.right()).abs() <= 2.0);
        let (arrow, _, _) = text(&scrolled, "←");
        let point = arrow.center();
        draw(&mut tool, vec![egui::Event::PointerMoved(point), click(point, true)]);
        draw(&mut tool, vec![click(point, false)]);
        assert_eq!(tool.items[0].action, Action::None);
    }

    fn compare(left: &Path, right: &Path, subdirs: bool, mask: &MaskSet, ignore_date: bool) -> Result<Vec<Item>, String> {
        compare_with(left, right, subdirs, mask, ignore_date, &CompareState { methods: vec![], any:false, cache: None, cancel: Arc::default(), ignored: Arc::default(), filter: None })
    }

    impl SyncTool {
        fn pairs(&self, rows: &[usize]) -> Vec<(PathBuf, PathBuf)> {
            self.plan(rows).copies.into_iter().map(|copy| (copy.from, copy.to)).collect()
        }
    }

    fn touch(p: &Path, data: &[u8], age_secs: u64) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        std::fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn synchronize_only_visible_rows_in_both_directions() {
        let d = tempfile::tempdir().unwrap();
        let (l, r) = (d.path().join("l"), d.path().join("r"));
        touch(&l.join("new"), b"new", 10);
        touch(&r.join("only"), b"right", 10);
        touch(&l.join("changed"), b"new", 10);
        touch(&r.join("changed"), b"old", 2000);
        let mut tool = SyncTool::new(&l, &r);
        tool.items = compare(&l, &r, true, &MaskSet::parse("*.*"), false).unwrap();
        tool.show = [false, false, true, false];
        let pairs = tool.pairs(&tool.visible_rows());
        assert_eq!(pairs, [(l.join("new"), r.join("new"))]);
        for (src, dst) in pairs {
            std::fs::copy(src, dst).unwrap();
        }
        assert_eq!(std::fs::read(r.join("changed")).unwrap(), b"old");
        tool.show = [false, false, false, true];
        assert_eq!(tool.pairs(&tool.visible_rows()), [(r.join("only"), l.join("only"))]);
        tool.show = [false; 4];
        assert!(tool.pairs(&tool.visible_rows()).is_empty());
    }

    #[test]
    fn classifies_differences() {
        let d = tempfile::tempdir().unwrap();
        let (l, r) = (d.path().join("l"), d.path().join("r"));
        touch(&l.join("same.txt"), b"x", 1000);
        touch(&r.join("same.txt"), b"x", 1000);
        touch(&l.join("newer.txt"), b"new", 10);
        touch(&r.join("NEWER.txt"), b"old", 5000);
        touch(&l.join("sub").join("only_left.txt"), b"l", 10);
        touch(&r.join("only_right.txt"), b"r", 10);
        touch(&l.join("size.txt"), b"aa", 1000);
        touch(&r.join("size.txt"), b"a", 1000);
        let items = compare(&l, &r, true, &MaskSet::parse("*.*"), false).unwrap();
        let state = |name: &str| items.iter().find(|i| i.rel.to_lowercase().ends_with(name)).unwrap().state;
        assert_eq!(state("same.txt"), State::Equal);
        assert_eq!(state("newer.txt"), State::LeftNewer);
        assert_eq!(state("only_left.txt"), State::LeftOnly);
        assert_eq!(state("only_right.txt"), State::RightOnly);
        assert_eq!(state("size.txt"), State::Differ);
        assert_eq!(items.iter().find(|i| i.state == State::LeftNewer).unwrap().action, Action::ToRight);
        let flat = compare(&l, &r, false, &MaskSet::parse("*.*"), false).unwrap();
        assert!(flat.iter().all(|i| !i.rel.contains('\\')));
        let mut tool = SyncTool::new(&l, &r);
        tool.items = items;
        assert!(tool.pairs(&tool.visible_rows()).contains(&(l.join("newer.txt"), r.join("NEWER.txt"))));
    }

    #[test]
    fn unavailable_root_and_redirected_subtree_stop_comparison() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        touch(&left.join("linked").join("important"), b"original", 10);
        let mask = MaskSet::parse("*.*");
        assert!(compare(&left, &right, true, &mask, false).unwrap_err().contains("right"));
        let mut tool = SyncTool::new(&left, &right);
        std::fs::create_dir(&right).unwrap();
        tool.items = compare(&left, &right, true, &mask, false).unwrap();
        assert!(!tool.pairs(&tool.visible_rows()).is_empty());
        std::fs::remove_dir(&right).unwrap();
        tool.start(&egui::Context::default());
        assert!(tool.pairs(&tool.visible_rows()).is_empty());
        std::fs::create_dir(&right).unwrap();
        let junction = right.join("linked");
        let result = std::process::Command::new("cmd.exe").args(["/C", "mklink", "/J"])
            .arg(&junction).arg(left.join("linked")).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(compare(&left, &right, true, &mask, false).unwrap_err().contains("reparse point"));
    }

    #[test]
    fn directory_case_conflict_stops_comparison_before_generating_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("left");
        let right = dir.path().join("right");
        touch(&left.join("Sub").join("leaf"), b"left", 10);
        touch(&right.join("sub").join("leaf"), b"right", 10);
        assert!(compare(&left, &right, true, &MaskSet::parse("*.*"), false)
            .unwrap_err().contains("Conflicting directory"));
    }

    #[test]
    fn case_sensitive_listing_cannot_silently_discard_one_of_two_names() {
        let mut names = BTreeMap::new();
        let root = Path::new(r"C:\test");
        check_name(&mut names, root, &"A.txt".to_lowercase(), "A.txt").unwrap();
        let error = check_name(&mut names, root, &"a.txt".to_lowercase(), "a.txt").unwrap_err();
        assert!(error.contains("A.txt and a.txt"));
    }

    #[test]
    fn confirmation_plan_rejects_modified_and_new_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        touch(&left.join("new"), b"new", 10);
        touch(&left.join("old"), b"new", 10);
        touch(&right.join("old"), b"old", 100);
        let mut tool = SyncTool::new(&left, &right);
        tool.items = compare(&left, &right, true, &MaskSet::parse("*.*"), false).unwrap();
        let plan = tool.plan(&tool.visible_rows());
        assert_eq!(plan.directions, [(2, 6), (0, 0)]);
        assert!(plan.ask_overwrites);
        for copy in &plan.copies { copy.validate().unwrap(); }
        std::fs::write(right.join("new"), b"added").unwrap();
        std::fs::write(right.join("old"), b"modified").unwrap();
        for copy in &plan.copies { assert!(copy.validate().is_err()); }
    }

    #[test]
    fn by_content_checks_same_date_and_size_caches_and_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        touch(&left.join("a"), b"a", 10);
        touch(&right.join("a"), b"b", 10);
        let mask = MaskSet::parse("*.*");
        let state = CompareState { methods: vec![], any:false, cache: Some(Arc::default()), cancel: Arc::default(), ignored: Arc::default(), filter: None };
        assert_eq!(compare(&left, &right, true, &mask, false).unwrap()[0].state, State::Equal);
        let items = compare_with(&left, &right, true, &mask, false, &state).unwrap();
        assert_eq!((items[0].state, items[0].action), (State::Differ, Action::None));
        assert_eq!(state.cache.as_ref().unwrap().lock().unwrap().len(), 1);
        touch(&right.join("a"), b"a", 11);
        assert_eq!(compare_with(&left, &right, true, &mask, false, &state).unwrap()[0].state, State::Equal);
        state.cancel.store(true, Ordering::Relaxed);
        assert!(compare_with(&left, &right, true, &mask, false, &state).is_err());
    }

    #[test]
    fn ignore_list_blocks_a_visible_source_from_replacing_an_ignored_destination() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        touch(&left.join("same.txt"), b"new", 1);
        touch(&right.join("same.txt"), b"old", 20);
        touch(&left.join("ordinary.txt"), b"ordinary", 10);
        let ignored = Arc::new(crate::ignore_list::IgnoreList::parse(&right.join("same.txt").to_string_lossy()));
        let state = CompareState { methods: vec![], any:false, cache: None, cancel: Arc::default(), ignored, filter: None };
        let items = compare_with(&left, &right, true, &MaskSet::parse("*"), false, &state).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].rel, "ordinary.txt");
        assert_eq!(std::fs::read(right.join("same.txt")).unwrap(), b"old");
    }

    #[test]
    fn dates_within_two_seconds_are_equal_in_both_directions() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        assert!(compare_dates(Some(t + Duration::from_secs(2)), Some(t)).is_eq());
        assert!(compare_dates(Some(t), Some(t + Duration::from_secs(2))).is_eq());
        assert!(compare_dates(Some(t + Duration::from_millis(2001)), Some(t)).is_gt());
        assert!(compare_dates(Some(t), Some(t + Duration::from_millis(2001))).is_lt());
        assert!(compare_dates(Some(t), None).is_eq());
    }
}
