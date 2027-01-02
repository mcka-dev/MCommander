//! File panel model: tabs, listing, cursor, selection, history and filters.

mod entries;
use entries::Entries;
pub(crate) use entries::retire;
use crate::archive::ArchiveIndex;
use crate::config::ViewMode;
use crate::mask::MaskSet;
use crate::vfs::{self, FileEntry, ListOptions, Location, SortSpec};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// Which files the panel shows (Ctrl+F10/F11/F12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileFilter {
    All,
    Programs,
    Custom(String),
}

impl FileFilter {
    pub(crate) fn apply(&self, entries: &mut Vec<FileEntry>) {
        if *self != Self::All {
            let mask = MaskSet::parse(self.mask());
            entries.retain(|e| e.is_parent || e.is_dir || mask.matches(&e.name, false));
        }
    }

    const PROGRAMS: &'static str = "*.exe;*.com;*.bat;*.cmd;*.ps1;*.msi;*.lnk";

    pub fn from_mask(mask: &str) -> Self {
        match mask.trim() {
            "" | "*" | "*.*" => Self::All,
            Self::PROGRAMS => Self::Programs,
            mask => Self::Custom(mask.to_owned()),
        }
    }

    pub fn mask(&self) -> &str {
        match self {
            Self::All => "*.*",
            Self::Programs => Self::PROGRAMS,
            Self::Custom(mask) => mask,
        }
    }
}

/// Caches opened ZIP indexes by path and modification time.
#[derive(Default)]
pub struct ArchiveCache {
    map: HashMap<PathBuf, (Option<SystemTime>, Arc<ArchiveIndex>)>,
    pub(crate) packers: crate::plugins::packer::Packers,
}

impl ArchiveCache {
    pub(crate) fn set_packers(&mut self, mut packers: crate::plugins::packer::Packers) {
        packers.keep_name_encodings(&self.packers);
        if self.packers != packers {
            self.packers = packers;
            self.map.clear();
        }
    }

    pub(crate) fn forget(&mut self, path: &std::path::Path) {
        self.map.remove(path);
    }

    pub fn get(&mut self, path: &std::path::Path) -> Result<Arc<ArchiveIndex>, String> {
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((t, idx)) = self.map.get(path) {
            if *t == mtime {
                return Ok(idx.clone());
            }
        }
        let idx = Arc::new(self.packers.open(path, None).map_err(|e| format!("{}: {e}", path.display()))?);
        self.map.insert(path.to_path_buf(), (mtime, idx.clone()));
        Ok(idx)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub sel_bytes: u64,
    pub total_bytes: u64,
    pub sel_files: usize,
    pub total_files: usize,
    pub sel_dirs: usize,
    pub total_dirs: usize,
}

/// Result of reading a location: entries plus the archive index, if any.
pub type Listing = Result<(Vec<FileEntry>, Option<Arc<ArchiveIndex>>), ListingError>;

#[derive(Debug)]
pub struct ListingError {
    pub message: String,
    pub denied: Option<PathBuf>,
}

impl From<String> for ListingError {
    fn from(message: String) -> Self {
        Self { message, denied: None }
    }
}

impl ListingError {
    pub fn filesystem(path: &std::path::Path, error: std::io::Error) -> Self {
        Self {
            message: format!("{}: {error}", path.display()),
            denied: (error.kind() == std::io::ErrorKind::PermissionDenied).then(|| path.to_owned()),
        }
    }
}

static NEXT_TAB_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Reads a file-system directory; safe to call from a worker thread.
pub fn read_fs(path: &std::path::Path, branch: bool, opts: ListOptions) -> Listing {
    if branch {
        Ok((vfs::list_branch(path, opts, 200_000, &std::sync::atomic::AtomicBool::new(false)).0, None))
    } else {
        vfs::list_fs(path, opts).map(|v| (v, None)).map_err(|e| ListingError::filesystem(path, e))
    }
}

/// A directory alias can require listing its target through a different path.
pub fn read_fs_resolving_alias(loc: &Location, branch: bool, opts: ListOptions) -> (Listing, Option<Location>) {
    let path = loc.fs_path().expect("directory listing requires a filesystem location");
    let listing = read_fs(path, branch, opts);
    if listing.as_ref().is_err_and(|error| error.denied.is_some())
        && let Some(target) = crate::win::compatibility_junction_target(path)
        && let Ok(entries) = read_fs(&target, branch, opts)
        && let Some(alias) = loc.with_fs_target(target)
    {
        return (Ok(entries), Some(alias));
    }
    if matches!(loc, Location::Fs(_)) && listing.as_ref().is_err_and(|error| error.denied.is_none())
        && let Some(alias) = Location::resolve_wsl_alias(path)
        && let Some(target) = alias.fs_path()
    {
        let listing = read_fs(target, branch, opts);
        let resolved = listing.is_ok().then_some(alias);
        return (listing, resolved);
    }
    (listing, None)
}

/// Reads a directory on a server; runs on a worker thread.
pub fn read_remote(conn: &crate::remote::Connection, path: &str, opts: ListOptions, cancel: Option<&AtomicBool>) -> Listing {
    let list = conn.with(|fs| {
        // The tab may have gone away while waiting for the shared connection.
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        fs.list(path)
    }).map_err(|e| format!("{}{path}\n\n{e}", conn.url_prefix()))?;
    let mut out = Vec::new();
    if path != "/" {
        out.push(FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY));
    }
    out.extend(crate::remote::to_file_entries(list, conn.show_hidden(opts.show_hidden)));
    Ok((out, None))
}

pub fn read_shell(loc: &Location, opts: ListOptions) -> Listing {
    use crate::format::ATTR_DIRECTORY;
    use std::os::windows::fs::MetadataExt;
    let Location::Shell { name, title, .. } = loc else { unreachable!() };
    if name == crate::win::places::LINUX {
        let host = crate::win::places::wsl_host();
        return Ok((linux_entries(host, crate::win::places::wsl_distributions()), None));
    }
    let parent = Arc::new(loc.clone());
    let mut entries = vec![FileEntry::parent_entry(None, ATTR_DIRECTORY)];
    crate::win::places::enumerate(name, opts.show_hidden, |item| {
        let mut path = item.path;
        // A drive root is a navigation link, never a candidate for Delete or Move.
        let navigation = if path.as_ref().is_some_and(|p| p.parent().is_none()) {
            path.take().map(Location::fs)
        } else {
            item.parsing_name.filter(|id| id != name).map(|id| Location::Shell {
                title: item.label.clone(), name: id, parent: Some(parent.clone()),
            })
        };
        let meta = path.as_ref().and_then(|p| std::fs::symlink_metadata(p).ok());
        let is_dir = navigation.is_some() || meta.as_ref().map_or(item.directory, |m| m.is_dir());
        let attrs = meta.as_ref().map_or(if is_dir { ATTR_DIRECTORY } else { 0 }, |m| m.file_attributes());
        if !opts.shows(attrs) {
            return;
        }
        let name = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or(item.label);
        let shell = Some(Arc::new(vfs::ShellTarget { navigation, id: item.id, original_path: item.original_path }));
        entries.push(FileEntry {
            name, is_dir, is_parent: false, attrs,
            size: if is_dir { 0 } else { meta.as_ref().map_or(item.size, |m| m.file_size()) },
            modified: meta.as_ref().and_then(|m| m.modified().ok()).or(item.modified),
            created: meta.and_then(|m| m.created().ok()),
            selected: false, dir_size: None, full_path: path, shell, wsl_link: None, display: None, mode: None,
        });
    }).map_err(|e| format!("{title}: {e}"))?;
    Ok((entries, None))
}

fn linux_entries(host: &str, names: Vec<String>) -> Vec<FileEntry> {
    let mut entries = Vec::with_capacity(names.len() + 1);
    entries.push(FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY));
    entries.extend(names.into_iter().map(|name| {
        let path = Location::fs(format!(r"\\{host}\{name}\"));
        FileEntry {
            name, is_dir: true, is_parent: false, attrs: crate::format::ATTR_DIRECTORY,
            size: 0, modified: None, created: None, selected: false, dir_size: None, full_path: None, display: None, mode: None,
            shell: Some(Arc::new(vfs::ShellTarget { navigation: Some(path), id: None, original_path: None })),
            wsl_link: None,
        }
    }));
    entries
}

pub fn read_network(host: Option<&str>, mapped: &[String]) -> Listing {
    let shell = crate::win::shell_network_folders(host);
    let paths = shell.iter().flatten().map(|(path, id)| (path.as_str(), id.clone()))
        .chain(mapped.iter().map(|path| (path.as_str(), None)));
    let entries = network_rows(host, paths);
    if entries.len() == 1 && host.is_some() {
        shell.map_err(|e| format!("{}: {e}", Location::Network(host.map(str::to_owned)).display()))?;
    }
    Ok((entries, None))
}

pub(crate) fn read_wfx(
    runtime: &crate::plugins::filesystem::Runtime, plugin: crate::plugins::Plugin, config: PathBuf,
    prompt: crate::plugins::filesystem::Prompt, dir: String, ignore: Arc<crate::ignore_list::IgnoreList>, opts: ListOptions,
    cancel: Option<Arc<AtomicBool>>,
) -> Listing {
    let name = plugin.name().to_owned();
    let context = format!("{name}: {dir}");
    let rows = runtime.run_cancellable(plugin, config, Some(prompt), cancel, move |session|
        crate::plugins::filesystem::list_session(session, &name, &dir, &ignore))
        .map_err(|error| format!("{context}: {error}"))?;
    let mut entries = Vec::with_capacity(rows.len() + 1);
    entries.push(FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY));
    entries.extend(rows.into_iter().filter(|row| opts.shows(row.attrs)));
    Ok((entries, None))
}

pub fn network_entries<'a>(host: Option<&str>, paths: impl IntoIterator<Item = &'a str>) -> Vec<FileEntry> {
    network_rows(host, paths.into_iter().map(|path| (path, None)))
}

pub(crate) fn local_network_entry() -> FileEntry {
    let name = "Local Network".to_owned();
    let mut entry = FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY);
    entry.is_parent = false;
    entry.name = name.clone();
    entry.shell = Some(Arc::new(vfs::ShellTarget {
        id: None, original_path: None,
        navigation: Some(Location::Shell {
            title: name, name: crate::win::places::LOCAL_NETWORK.into(),
            parent: Some(Arc::new(Location::Network(None))),
        }),
    }));
    entry
}

fn network_rows<'a>(host: Option<&str>, paths: impl IntoIterator<Item = (&'a str, Option<crate::win::places::ShellId>)>) -> Vec<FileEntry> {
    let mut names = HashSet::new();
    let mut entries = Vec::new();
    if host.is_some() {
        entries.push(FileEntry::parent_entry(None, crate::format::ATTR_DIRECTORY));
    }
    for (path, id) in paths {
        let Some((computer, child)) = vfs::unc_parts(path) else { continue };
        let name = match host {
            None => computer,
            Some(host) if computer.eq_ignore_ascii_case(host) => child.split('\\').next().unwrap_or_default(),
            _ => continue,
        };
        if name.is_empty() || matches!(name, "." | "..") || !names.insert(name.to_ascii_lowercase()) {
            continue;
        }
        // A mapped share can also supply a computer name. Its menu would target the wrong row.
        let exact = if host.is_some() { child == name } else { child.is_empty() };
        let shell = id.filter(|_| exact).map(|id| Arc::new(vfs::ShellTarget {
            id: Some(id), navigation: None, original_path: None,
        }));
        entries.push(FileEntry {
            name: name.to_owned(),
            is_dir: true,
            is_parent: false,
            size: 0,
            modified: None,
            created: None,
            attrs: crate::format::ATTR_DIRECTORY,
            selected: false,
            dir_size: None,
            shell,
            full_path: None,
            display: None,
            mode: None,
            wsl_link: None,
        });
    }
    entries
}

pub struct Tab {
    sort_job: Option<SortJob>,
    pub(crate) plugin_sort:Option<crate::plugins::content::sort::SortJob>,
    /// Stable identity, used to route results of background listings.
    pub id: u64,
    /// Location being read in the background (slow drives, servers); the
    /// old entries stay visible meanwhile.
    pub loading: Option<Location>,
    pub listing_generation: u64,
    /// One follow-up for this request. An explicit reread takes precedence.
    pub(crate) repeat_refresh: Option<bool>,
    pub loc: Location,
    pub entries: Entries,
    pub cursor: usize,
    /// First visible row (full view) or first visible column * rows (brief view).
    pub top: usize,
    pub sort: SortSpec,
    pub secondary: Vec<SortSpec>,
    pub(crate) directory_sort: vfs::DirectorySort,
    pub stored_sort: Option<(SortSpec, Vec<SortSpec>)>,
    pub view: ViewMode,
    pub(crate) comments: Option<crate::comments::View>,
    pub(crate) mode: crate::view_modes::TabMode,
    pub filter: FileFilter,
    pub(crate) last_custom_filter: Option<FileFilter>,
    pub(crate) stored_filter: Option<FileFilter>,
    /// Quick search filter (Ctrl+S): only matching names are shown.
    pub search_text: String,
    pub only_selected: bool,
    search_match: QuickMatch,
    comparison_hidden: Option<HashSet<String>>,
    pub branch: bool,
    pub(crate) branch_selection: Option<Arc<Vec<FileEntry>>>,
    pub branch_incomplete: bool,
    pub listing_cancel: Option<Arc<AtomicBool>>,
    pub(crate) ignored: Arc<crate::ignore_list::IgnoreList>,
    pub history: Vec<Location>,
    pub hist_pos: usize,
    visits: HashMap<Location, (std::time::Duration, bool)>,
    visited_at: Instant,
    pub error: Option<String>,
    saved_selection: Vec<EntryKey>,
    pub zip: Option<Arc<ArchiveIndex>>,
    /// Anchor for Shift+click range selection.
    pub anchor: Option<usize>,
    /// Scroll so the cursor is visible on the next draw.
    pub follow_cursor: bool,
    /// Fraction of a row or column from high-resolution wheel input.
    pub(crate) wheel_remainder: f64,
    /// Rows that fit in the list area (updated while drawing).
    pub page_rows: usize,
    /// Visible columns in brief and thumbnails view (1 in full view).
    pub grid_cols: usize,
    pub loaded_at: Instant,
    /// A locked tab uses the folder caption when the stored name is empty.
    pub locked_name: Option<String>,
    pub locked_root: Option<Location>,
    pub(crate) watched_totals: Option<Stats>,
}

impl Tab {
    pub fn new(loc: Location, sort: SortSpec, view: ViewMode) -> Tab {
        Tab {
            id: NEXT_TAB_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            sort_job: None,
            loading: None,
            listing_generation: 0,
            repeat_refresh: None,
            plugin_sort:None,
            history: vec![loc.clone()],
            loc,
            entries: Entries::default(),
            cursor: 0,
            top: 0,
            sort,
            secondary: Vec::new(),
            directory_sort: Default::default(),
            stored_sort: None,
            view,
            comments: None,
            mode: Default::default(),
            filter: FileFilter::All,
            last_custom_filter: None,
            stored_filter: None,
            search_text: String::new(),
            only_selected: false,
            search_match: QuickMatch::default(),
            comparison_hidden: None,
            branch: false,
            branch_selection: None,
            branch_incomplete: false,
            listing_cancel: None,
            ignored: Arc::default(),
            hist_pos: 0,
            visits: HashMap::new(),
            visited_at: Instant::now(),
            error: None,
            saved_selection: Vec::new(),
            zip: None,
            anchor: None,
            follow_cursor: true,
            wheel_remainder: 0.0,
            page_rows: 20,
            grid_cols: 1,
            loaded_at: Instant::now(),
            locked_name: None,
            locked_root: None,
            watched_totals: None,
        }
    }

    /// Duplicate the filtered tab without another network request or shared selection.
    pub fn duplicate(&self) -> Tab {
        let mut copy = self.with_layout(self.loc.clone());
        copy.stored_sort.clone_from(&self.stored_sort);
        copy.entries = self.full_listing().into();
        for entry in &mut copy.entries {
            entry.selected = false;
        }
        copy.cursor = self.cursor;
        copy.top = self.top;
        copy.filter = self.filter.clone();
        copy.last_custom_filter.clone_from(&self.last_custom_filter);
        copy.stored_filter.clone_from(&self.stored_filter);
        copy.search_text = self.search_text.clone();
        copy.search_match = self.search_match;
        copy.partition_search();
        copy.branch = self.branch;
        copy.branch_selection.clone_from(&self.branch_selection);
        copy.branch_incomplete = self.branch_incomplete;
        copy.zip = self.zip.clone();
        copy.error = self.error.clone();
        copy
    }

    pub(crate) fn with_layout(&self, location: Location) -> Tab {
        let (sort, view, secondary) = self.saved_layout();
        let mut tab = Tab::new(location, sort, view);
        tab.secondary.extend_from_slice(secondary);
        tab.mode.manual = self.mode.manual;
        tab.directory_sort = self.directory_sort;
        tab.ignored = self.ignored.clone();
        tab
    }

    pub(crate) fn read(&self, loc: &Location, branch: bool, opts: ListOptions, zips: &mut ArchiveCache) -> Listing {
        match loc {
            Location::Fs(p) | Location::FsAlias { target: p, .. } => read_fs(p, branch, opts),
            Location::Archive { archive, inner } => {
                let idx = zips.get(archive)?;
                Ok((vfs::list_archive(&idx, inner), Some(idx)))
            }
            Location::Results { items, origin: Some(origin), .. } => crate::search::read_provider_results(origin, items, opts,&zips.packers),
            Location::Results { items, origin: None, .. } => Ok((vfs::list_results(items), None)),
            Location::Shell { .. } => read_shell(loc, opts),
            Location::Network(host) => read_network(host.as_deref(), &[]),
            Location::Wfx { .. } => Err("WFX directories must be listed on a background worker.".to_owned().into()),
            Location::Remote { conn, path } => read_remote(conn, path, opts, None),
        }
    }

    fn read_navigation(&self, loc: Location, opts: ListOptions, zips: &mut ArchiveCache) -> (Location, Listing) {
        let branch = self.branch && loc == self.loc;
        if loc.fs_path().is_some() {
            let (listing, resolved) = read_fs_resolving_alias(&loc, branch, opts);
            return (resolved.unwrap_or(loc), listing);
        }
        let listing = self.read(&loc, branch, opts, zips);
        (loc, listing)
    }

    pub(crate) fn sort_order(&self, new_tab: bool) -> vfs::SortOrder {
        let (primary, secondary) = if new_tab {
            let (sort, _, secondary) = self.saved_layout();
            (sort, secondary)
        } else {
            (self.sort, self.secondary.as_slice())
        };
        vfs::SortOrder {
            primary,
            secondary: secondary.to_vec(),
            directories: self.directory_sort,
        }
    }

    fn apply_ordered(&mut self, mut entries: Vec<FileEntry>, previous: Option<&HashMap<EntryKeyRef<'_>, usize>>, presorted: bool) {
        if !self.ignored.is_empty() {
            entries.retain(|entry| entry.is_parent || match self.loc.remote() {
                Some((conn, directory)) => !self.ignored.hides_remote_below(conn, &crate::remote::join(directory, &entry.name), entry.is_dir, Some(directory)),
                None => self.loc.child_path(entry)
                .is_none_or(|path| {
                    let base = if self.branch { self.loc.fs_path() } else { path.parent() };
                    !self.ignored.hides_below(&path, entry.is_dir, base)
                }),
            });
        }
        if !presorted {
            self.filter.apply(&mut entries);
            vfs::sort_with_secondary(&mut entries, self.sort, &self.secondary, self.directory_sort);
        }
        if let Some(previous) = previous {
            entries.sort_by_cached_key(|entry| previous.get(&EntryKeyRef::of(entry)).copied().unwrap_or(usize::MAX));
        }
        self.plugin_sort=None;
        self.entries = entries.into();
        self.partition_search();
    }

    fn partition_search(&mut self) {
        self.partition_matches(None);
    }

    fn partition_matches(&mut self, prepared: Option<Vec<bool>>) {
        self.plugin_sort=None;
        if self.search_text.is_empty() && !self.only_selected && self.comparison_hidden.is_none() {
            return;
        }
        // `..` stays, as in TC.
        let matches = quick_matcher(&self.search_text, self.search_match);
        let mut flags = prepared.map(Vec::into_iter);
        self.entries.filter(|entry| {
            let hit = flags.as_mut().map(|f| f.next().unwrap());
            let excluded = self.comparison_hidden.as_ref().is_some_and(|hidden| hidden.contains(&entry.name));
            entry.is_parent || (!excluded && (!self.only_selected || entry.selected)
                && (self.search_text.is_empty() || hit.unwrap_or_else(|| matches(&entry.name))))
        });
    }

    pub fn comparison_active(&self) -> bool {
        self.comparison_hidden.is_some()
    }

    pub fn set_comparison(&mut self, names: Option<HashSet<String>>) {
        if self.comparison_hidden == names {
            return;
        }
        let focus = self.cursor_entry().map(key_of);
        self.restore_search_rows();
        self.comparison_hidden = names;
        self.partition_search();
        self.cursor = focus.and_then(|key| self.index_of_key(&key))
            .unwrap_or_else(|| self.cursor.min(self.entries.len().saturating_sub(1)));
        self.anchor = None;
        self.follow_cursor = true;
    }

    fn restore_search_rows(&mut self) {
        self.entries.restore();
    }

    /// Includes filtered rows without copying or restoring their display order.
    pub(crate) fn all_entries(&self) -> std::slice::Iter<'_, FileEntry> {
        self.entries.all().iter()
    }

    /// The whole listing in display order, including the rows a live search hides.
    pub fn full_listing(&self) -> Vec<FileEntry> {
        self.entries.snapshot()
    }

    pub fn set_directory_size(&mut self, index: usize, name: &str, size: Option<u64>) {
        let matches = |entry: &FileEntry| entry.is_dir && !entry.is_parent && entry.name == name;
        if self.entries.get(index).is_some_and(matches) {
            self.entries[index].dir_size = size;
        } else if let Some(entry) = self.entries.all_mut().iter_mut()
            .find(|entry| matches(entry))
        {
            entry.dir_size = size;
        }
    }

    /// Whether a name other than `..` matches `text`, also among the rows the
    /// search filter hides when `hidden` is set.
    pub fn has_match(&self, text: &str, m: QuickMatch, hidden: bool) -> bool {
        let matches = quick_matcher(text, m);
        let rows = if hidden { self.entries.all() } else { &self.entries };
        rows.iter().any(|e| !e.is_parent && matches(&e.name))
    }

    /// Shows only the names matching `text` (all for an empty text). The cursor
    /// stays on its entry while that is shown, otherwise it goes to the first match.
    pub fn set_search_text(&mut self, text: String, m: QuickMatch) {
        self.set_search_matches(text, m, None);
    }

    pub(crate) fn set_search_matches(&mut self, text: String, m: QuickMatch, mut flags: Option<Vec<bool>>) {
        if self.search_text == text && self.search_match == m {
            return;
        }
        let focus = self.cursor_entry().filter(|e| !e.is_parent || text.is_empty()).map(key_of);
        if let Some(flags) = &mut flags { self.entries.restore_flags(flags); }
        self.restore_search_rows();
        self.search_text = text;
        self.search_match = m;
        self.partition_matches(flags);
        let first = self.entries.iter().position(|e| !e.is_parent).unwrap_or(0);
        self.cursor = focus.and_then(|k| self.index_of_key(&k)).unwrap_or(first);
        self.top = 0;
        self.anchor = None;
        self.follow_cursor = true;
    }

    pub fn set_only_selected(&mut self, enabled: bool) {
        self.only_selected = enabled;
        self.update_selected_visibility();
    }

    pub fn update_selected_visibility(&mut self) {
        if self.only_selected {
            let s = self.stats();
            if s.sel_files == s.total_files && s.sel_dirs == s.total_dirs { return; }
        }
        let focus = self.cursor_entry().map(key_of);
        self.restore_search_rows();
        self.partition_search();
        self.cursor = focus.and_then(|k| self.index_of_key(&k))
            .unwrap_or_else(|| self.cursor.min(self.entries.len().saturating_sub(1)));
        self.anchor = None;
        self.follow_cursor = true;
    }

    /// Changes to a new location. On failure the tab stays where it was.
    pub fn go(&mut self, loc: Location, focus: Option<&str>, opts: ListOptions, zips: &mut ArchiveCache) -> Result<(), ListingError> {
        self.go_filtered(loc, focus, opts, zips, None)
    }

    pub fn go_filtered(&mut self, loc: Location, focus: Option<&str>, opts: ListOptions, zips: &mut ArchiveCache, filter: Option<&FileFilter>) -> Result<(), ListingError> {
        let replaces_current = loc == self.loc;
        let (loc, listing) = self.read_navigation(loc, opts, zips);
        self.loading = None;
        if replaces_current && loc != self.loc {
            self.loc = loc.clone();
            self.history[self.hist_pos] = loc.clone();
        }
        self.finish_go(loc, listing, focus, filter)
    }

    /// Applies the result of reading `loc` for a navigation.
    pub fn finish_go(&mut self, loc: Location, listing: Listing, focus: Option<&str>, filter: Option<&FileFilter>) -> Result<(), ListingError> {
        self.finish_go_ordered(loc, listing, focus, filter, false)
    }

    pub(crate) fn finish_go_ordered(&mut self, loc: Location, listing: Listing, focus: Option<&str>, filter: Option<&FileFilter>, presorted: bool) -> Result<(), ListingError> {
        match listing {
            Ok((entries, zip)) => {
                if loc != self.loc {
                    self.branch = false;
                    self.branch_selection = None;
                    self.branch_incomplete = false;
                    self.only_selected = false;
                }
                self.zip = zip;
                self.error = None;
                if loc != self.loc {
                    self.search_text.clear();
                    let record = !self.history.is_empty();
                    if record { self.finish_visit(); }
                    self.history.truncate(self.hist_pos + 1);
                    if self.history.last() != Some(&loc) {
                        self.history.push(loc.clone());
                    }
                    if self.history.len() > 200 {
                        self.history.remove(0);
                    }
                    if record { self.visits.retain(|location, _| self.history.contains(location)); }
                    self.hist_pos = self.history.len() - 1;
                }
                self.loc = loc;
                // Commit the path and its mask together, only after a successful read.
                if let Some(filter) = filter {
                    self.filter.clone_from(filter);
                }
                self.watched_totals = None;
                self.apply_ordered(entries, None, presorted);
                self.cursor = focus.and_then(|f| self.index_of(f)).unwrap_or(0);
                self.top = 0;
                self.anchor = None;
                self.follow_cursor = true;
                self.loaded_at = Instant::now();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Re-reads the current location, keeping cursor, selection and computed sizes.
    pub fn refresh(&mut self, opts: ListOptions, zips: &mut ArchiveCache) -> Option<ListingError> {
        let listing = self.read(&self.loc.clone(), self.branch, opts, zips);
        self.finish_refresh(listing, opts, zips)
    }

    pub(crate) fn begin_listing(&mut self, loc: &Location) -> (u64, u64) {
        self.cancel_listing();
        self.loading = Some(loc.clone());
        self.listing_generation = self.listing_generation.wrapping_add(1);
        (self.id, self.listing_generation)
    }

    pub fn cancel_listing(&mut self) -> bool {
        self.repeat_refresh = None;
        let Some(cancel) = self.listing_cancel.take() else { return false; };
        cancel.store(true, Ordering::Relaxed);
        self.listing_generation = self.listing_generation.wrapping_add(1);
        self.loading = None;
        true
    }

    pub(crate) fn drive_disconnected(&mut self, letter: char) {
        self.branch = false;
        self.branch_selection = None;
        self.branch_incomplete = false;
        self.search_text.clear();
        self.only_selected = false;
        self.comparison_hidden = None;
        self.saved_selection.clear();
        let _ = self.finish_go(self.loc.clone(), Ok((Vec::new(), None)), None, None);
        self.error = Some(format!("Drive {letter}: disconnected."));
    }

    /// Applies a re-read of the current location.
    pub fn finish_refresh(&mut self, listing: Listing, opts: ListOptions, zips: &mut ArchiveCache) -> Option<ListingError> {
        self.finish_refresh_ordered(listing, opts, zips, None, false, false).err()
    }

    #[cfg(test)]
    pub(crate) fn refresh_watched(&mut self, opts: ListOptions, zips: &mut ArchiveCache, settings: &crate::watch::Settings) {
        let listing = self.read(&self.loc.clone(), self.branch, opts, zips);
        let _ = self.finish_refresh_ordered(listing, opts, zips, Some(settings), false, false);
    }

    pub(crate) fn finish_refresh_ordered(&mut self, listing: Listing, opts: ListOptions, zips: &mut ArchiveCache, watch: Option<&crate::watch::Settings>, presorted: bool, detect_new: bool) -> Result<Option<usize>, ListingError> {
        // A protected directory still exists. Keep the last listing on automatic refresh.
        if matches!(&listing, Err(e) if e.denied.is_some() && !self.entries.all().is_empty()) {
            return listing.map(|_| None);
        }
        let cursor_key = self.cursor_entry().map(key_of);
        let old_cursor = self.cursor;
        match listing {
            Ok((mut entries, zip)) => {
                let append_new = watch.is_some_and(|settings| settings.append_new);
                let keep_totals = watch.is_some_and(|settings| !settings.update_footer);
                self.watched_totals = keep_totals.then(|| self.watched_totals.unwrap_or_else(|| self.stats()));
                let mut old = std::mem::take(&mut self.entries);
                if append_new {
                    old.restore();
                }
                let previous = append_new.then(|| old.iter().enumerate()
                    .map(|(index, entry)| (EntryKeyRef::of(entry), index)).collect());
                let mut saved: HashMap<_, (bool, Option<u64>)> = HashMap::new();
                let mut has_sizes = false;
                for entry in old.all() {
                    if entry.selected || entry.dir_size.is_some() {
                        let (selected, size) = saved.entry(EntryKeyRef::of(entry)).or_default();
                        *selected |= entry.selected;
                        if let Some(value) = entry.dir_size {
                            *size = Some(value);
                            has_sizes = true;
                        }
                    }
                }
                // Fresh filesystem rows already have no marks or computed sizes.
                if !saved.is_empty() || self.loc.fs_path().is_none() || !presorted {
                    for entry in &mut entries {
                        let (selected, size) = saved.get(&EntryKeyRef::of(entry)).copied().unwrap_or_default();
                        entry.selected = selected;
                        if entry.is_dir { entry.dir_size = size; }
                    }
                }
                self.zip = zip;
                self.error = None;
                if presorted && has_sizes && self.directory_sort != vfs::DirectorySort::Name
                    && self.sort.column != vfs::SortColumn::Unsorted
                    && std::iter::once(&self.sort).chain(&self.secondary).any(|sort| sort.column == vfs::SortColumn::Size)
                {
                    // Only directories can have acquired a different size since the worker sort.
                    let end = entries.partition_point(|entry| entry.is_parent || entry.is_dir);
                    vfs::sort_with_secondary(&mut entries[..end], self.sort, &self.secondary, self.directory_sort);
                }
                self.apply_ordered(entries, previous.as_ref(), presorted);
                drop(previous);
                drop(saved);
                self.cursor = cursor_key
                    .and_then(|key| self.index_of_key(&key))
                    .unwrap_or_else(|| old_cursor.min(self.entries.len().saturating_sub(1)));
                self.loaded_at = Instant::now();
                // Only a single insertion is an unambiguous Shell "New" result.
                let mut added = None;
                if detect_new && self.entries.len() == old.len() + 1 {
                    let i = old.iter().zip(&self.entries).take_while(|(a, b)| a.name == b.name).count();
                    if !self.entries[i].is_parent && old[i..].iter().zip(&self.entries[i + 1..]).all(|(a, b)| a.name == b.name) {
                        added = Some(i);
                    }
                }
                return Ok(added);
            }
            Err(e) => {
                // The directory vanished (e.g. deleted elsewhere): go to the nearest existing parent.
                if let Location::Fs(p) = &self.loc {
                    let mut up = p.clone();
                    while up.pop() {
                        if up.is_dir() {
                            let _ = self.go(Location::fs(up.clone()), None, opts, zips);
                            return Ok(None);
                        }
                    }
                }
                self.error = Some(e.message);
            }
        }
        Ok(None)
    }

    /// Applies visibility to a cached list while a new enumeration is unavailable.
    pub fn hide_excluded(&mut self, opts: ListOptions) {
        let keep = |entry: &FileEntry| entry.is_parent || opts.shows(entry.attrs);
        let cursor = self.entries.iter().take(self.cursor).filter(|e| keep(e)).count();
        // Rebuild hidden indices as well, so clearing the filter cannot reveal excluded files.
        let previous_len = self.entries.all().len();
        self.entries.retain(keep);
        if self.entries.len() != previous_len {
            self.anchor = None;
            self.loaded_at = Instant::now();
        }
        self.partition_search();
        self.set_cursor(cursor);
    }

    /// Re-sorts / re-filters without touching the disk.
    pub fn resort(&mut self) {
        self.plugin_sort=None;
        if self.sort_job.as_ref().is_some_and(|job| job.loaded == self.loaded_at) { return; }
        let n = self.entries.all().len();
        if (vfs::LARGE_LIST..=u32::MAX as usize).contains(&n) && self.sort.column != vfs::SortColumn::Unsorted {
            let rows = self.entries.shared();
            let original = self.entries.original_indices();
            let order = self.sort_order(false);
            let (tx, rx) = std::sync::mpsc::channel();
            self.sort_job = Some(SortJob { loaded: self.loaded_at, source: Arc::downgrade(&rows), rx });
            std::thread::spawn(move || {
                let indices = order.indices(&rows, original);
                drop(rows);
                if tx.send((order, indices)).is_ok() && let Some(ctx) = crate::CTX.get() { ctx.request_repaint(); }
            });
            return;
        }
        let cursor_key = self.cursor_entry().map(key_of);
        self.restore_search_rows();
        vfs::sort_with_secondary(&mut self.entries, self.sort, &self.secondary, self.directory_sort);
        self.partition_search();
        self.cursor = cursor_key.and_then(|key| self.index_of_key(&key)).unwrap_or(0);
        self.follow_cursor = true;
    }

    #[cfg(test)]
    pub(crate) fn sorting(&self) -> bool { self.sort_job.is_some() }

    pub(crate) fn poll_sort(&mut self) {
        let Some(job) = &self.sort_job else { return };
        let answer = job.rx.try_recv();
        if matches!(answer, Err(std::sync::mpsc::TryRecvError::Empty)) { return; }
        let job = self.sort_job.take().unwrap();
        if self.loaded_at != job.loaded || self.plugin_sort.is_some() { return; }
        let Ok((order, indices)) = answer else { return };
        let unchanged = self.entries.is_source(&job.source);
        drop(job);
        if !unchanged || order != self.sort_order(false) {
            self.resort();
        } else if let Some(indices) = indices {
            let cursor = self.entries.reorder(indices, self.cursor);
            self.set_cursor(cursor);
        }
    }

    fn index_of_key(&self, key: &EntryKey) -> Option<usize> {
        match key {
            EntryKey::Name(name) => self.index_of(name),
            EntryKey::Path(path) => self.entries.iter().position(|e| e.full_path.as_ref() == Some(path)),
            EntryKey::Shell(id) => self.entries.iter().position(|e| e.shell_id() == Some(id)),
        }
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.name == name)
            .or_else(|| self.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name)))
    }

    pub fn cursor_entry(&self) -> Option<&FileEntry> {
        self.entries.get(self.cursor)
    }

    pub fn set_cursor(&mut self, i: usize) {
        if self.entries.is_empty() {
            self.cursor = 0;
            return;
        }
        self.cursor = i.min(self.entries.len() - 1);
        self.follow_cursor = true;
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let n = self.entries.len() as isize;
        if n == 0 {
            return;
        }
        let c = (self.cursor as isize + delta).clamp(0, n - 1);
        self.set_cursor(c as usize);
    }

    /// Indices of the selected entries, or the cursor entry when nothing is
    /// selected (never `..`).
    pub fn targets(&self) -> Vec<usize> {
        let sel: Vec<usize> = self.entries.iter().enumerate().filter(|(_, e)| e.selected).map(|(i, _)| i).collect();
        if !sel.is_empty() {
            return sel;
        }
        match self.cursor_entry() {
            Some(e) if !e.is_parent => vec![self.cursor],
            _ => Vec::new(),
        }
    }

    pub fn context_targets(&self, pointer: bool, background: bool) -> Vec<usize> {
        if background {
            Vec::new()
        } else if pointer && self.cursor_entry().is_some_and(|e| !e.is_parent && !e.selected) {
            vec![self.cursor]
        } else {
            self.targets()
        }
    }

    #[cfg(test)]
    pub fn has_selection(&self) -> bool {
        self.entries.iter().any(|e| e.selected)
    }

    pub fn toggle(&mut self, i: usize) {
        if let Some(e) = self.entries.get_mut(i) {
            if !e.is_parent {
                e.selected = !e.selected;
            }
        }
    }

    pub fn select_range(&mut self, a: usize, b: usize, state: bool) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for e in self.entries.iter_mut().take(hi + 1).skip(lo) {
            if !e.is_parent {
                e.selected = state;
            }
        }
    }

    pub fn select_all(&mut self, state: bool, include_dirs: bool) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent) {
            if state && e.is_dir && !include_dirs {
                continue;
            }
            e.selected = state;
        }
    }

    pub fn invert(&mut self, include_dirs: bool) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent && (include_dirs || !e.is_dir)) {
            e.selected = !e.selected;
        }
    }

    /// Num+ / Num-: (un)select entries matching a mask.
    pub fn select_mask(&mut self, spec: &str, state: bool, folders: Option<bool>) -> (usize, bool) {
        let mask = MaskSet::parse(spec);
        let mut changed = 0;
        let mut matched = false;
        for e in self.entries.iter_mut().filter(|e| !e.is_parent) {
            if folders.is_some_and(|folders| folders != e.is_dir) {
                continue;
            }
            if mask.matches(&e.name, e.is_dir) {
                matched = true;
                if e.selected != state {
                    e.selected = state;
                    changed += 1;
                }
            }
        }
        (changed, matched)
    }

    pub fn select_same_name(&mut self, state: bool, include_extension: bool) {
        let name_key = |entry: &FileEntry| {
            if include_extension {
                entry.name.to_lowercase()
            } else {
                crate::format::split_ext(&entry.name, entry.is_dir).0.to_lowercase()
            }
        };
        let Some(current) = self.cursor_entry().filter(|entry| !entry.is_parent) else { return };
        let name = name_key(current);
        for entry in self.entries.iter_mut().filter(|entry| !entry.is_parent) {
            if name_key(entry) == name {
                entry.selected = state;
            }
        }
    }

    pub fn mark_from_cursor(&mut self, stride: i32, count: Option<usize>, folders: Option<bool>, selected: Option<bool>) {
        if stride == 0 { return; }
        let mut index = self.cursor;
        let mut remaining = count.unwrap_or(usize::MAX);
        while remaining != 0 {
            let Some(entry) = self.entries.get_mut(index) else { break };
            if !entry.is_parent && folders.is_none_or(|folders| folders == entry.is_dir) {
                entry.selected = selected.unwrap_or(!entry.selected);
                remaining -= 1;
            }
            let Some(next) = index.checked_add_signed(stride as isize) else { break };
            index = next;
        }
    }

    pub fn select_same_ext(&mut self, state: bool) {
        let Some(cur) = self.cursor_entry() else { return };
        if cur.is_dir {
            return;
        }
        let ext = cur.ext().to_lowercase();
        for e in self.entries.iter_mut().filter(|e| !e.is_dir) {
            if e.ext().to_lowercase() == ext {
                e.selected = state;
            }
        }
    }

    pub fn save_selection(&mut self) {
        self.saved_selection = self.entries.iter().filter(|e| e.selected).map(key_of).collect();
    }

    pub fn restore_selection(&mut self) {
        let set: HashSet<_> = self.saved_selection.iter().collect();
        for e in self.entries.iter_mut() {
            e.selected = set.contains(&key_of(e));
        }
    }

    pub fn unselect_names(&mut self, names: &[String]) {
        let set: HashSet<&String> = names.iter().collect();
        for e in self.entries.iter_mut() {
            if set.contains(&e.name) {
                e.selected = false;
            }
        }
    }

    pub fn stats(&self) -> Stats {
        self.entries.stats()
    }

    pub fn can_go_back(&self) -> bool {
        self.hist_pos > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.hist_pos + 1 < self.history.len()
    }

    /// Moves through history without adding entries.
    pub fn history_jump(&mut self, pos: usize, opts: ListOptions, zips: &mut ArchiveCache) -> Result<(), ListingError> {
        let Some(loc) = self.history.get(pos).cloned() else { return Ok(()) };
        // Focus the directory we came from when it is a child of the target.
        let focus = self.loc.parent().filter(|(p, _)| *p == loc).map(|(_, n)| n);
        let (loc, listing) = self.read_navigation(loc, opts, zips);
        self.loading = None;
        self.finish_history(pos, loc, listing, focus.as_deref(), false)
    }

    pub fn finish_history(&mut self, pos: usize, loc: Location, listing: Listing, focus: Option<&str>, presorted: bool) -> Result<(), ListingError> {
        if listing.is_ok() && loc != self.loc { self.finish_visit(); }
        let hist = std::mem::take(&mut self.history);
        let result = self.finish_go_ordered(loc, listing, focus, None, presorted);
        self.history = hist;
        result?;
        self.history[pos].clone_from(&self.loc);
        self.hist_pos = pos;
        Ok(())
    }

    fn finish_visit(&mut self) {
        let duration = self.visited_at.elapsed();
        self.visited_at = Instant::now();
        let entry = self.visits.entry(self.loc.clone()).or_default();
        entry.0 = entry.0.max(duration);
    }

    pub(crate) fn history_used(&mut self) {
        self.visits.entry(self.loc.clone()).or_default().1 = true;
    }

    pub(crate) fn history_visible(&self, index: usize, settings: &crate::config::HistorySettings) -> bool {
        if !settings.thin || index == self.hist_pos { return true; }
        self.visits.get(&self.history[index]).is_some_and(|(stay, used)| {
            *used || (settings.milliseconds > 0 && stay.as_millis() >= u128::from(settings.milliseconds))
        })
    }

    pub(crate) fn restore_history(&mut self, paths: &[(String, bool)]) {
        let mut history = Vec::new();
        for (path, visible) in paths.iter().rev() {
            let path = std::path::Path::new(path);
            if !path.is_absolute() { continue; }
            let location = Location::fs(path);
            if location == self.loc || self.history.contains(&location) || history.contains(&location) { continue; }
            if *visible { self.visits.entry(location.clone()).or_default().1 = true; }
            history.push(location);
        }
        let added = history.len();
        history.append(&mut self.history);
        self.history = history;
        self.hist_pos += added;
    }

    pub fn caption(&self) -> String {
        self.locked_name.as_ref().filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| self.loc.caption())
    }
}

struct SortJob {
    loaded: Instant,
    source: std::sync::Weak<Vec<FileEntry>>,
    rx: std::sync::mpsc::Receiver<(vfs::SortOrder, Option<Vec<u32>>)>,
}

/// How typed quick search text matches names (TC's "Exact name match" options).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickMatch {
    /// The name must start with the text (otherwise a `*` is put in front).
    pub beginning: bool,
    /// A typed dot must follow the text directly; otherwise it reads as `*.`,
    /// so `win.i` also finds `wincmd.ini`.
    pub exact_end: bool,
}

impl Default for QuickMatch {
    fn default() -> Self {
        QuickMatch { beginning: true, exact_end: false }
    }
}

/// Matches names against typed quick search text. `*` and `?` are wildcards,
/// and a leading `*` searches anywhere in the name.
pub fn quick_matcher(text: &str, m: QuickMatch) -> impl Fn(&str) -> bool + use<> {
    let mut pattern = String::new();
    if !m.beginning && !text.starts_with('*') {
        pattern.push('*');
    }
    for c in text.chars() {
        if c == '.' && !m.exact_end {
            pattern.push('*');
        }
        pattern.push(c);
    }
    pattern.push('*');
    crate::mask::quick_pattern(pattern)
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum EntryKey {
    Name(String),
    Path(PathBuf),
    Shell(crate::win::places::ShellId),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum EntryKeyRef<'a> {
    Name(&'a str),
    Path(&'a std::path::Path),
    Shell(&'a crate::win::places::ShellId),
}

impl<'a> EntryKeyRef<'a> {
    fn of(entry: &'a FileEntry) -> Self {
        if let Some(id) = entry.shell_id() {
            Self::Shell(id)
        } else if let Some(path) = entry.full_path.as_deref() {
            Self::Path(path)
        } else {
            Self::Name(&entry.name)
        }
    }
}

fn key_of(e: &FileEntry) -> EntryKey {
    match EntryKeyRef::of(e) {
        EntryKeyRef::Name(name) => EntryKey::Name(name.to_owned()),
        EntryKeyRef::Path(path) => EntryKey::Path(path.to_owned()),
        EntryKeyRef::Shell(id) => EntryKey::Shell(id.clone()),
    }
}

pub struct Panel {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Last visited directory per drive letter (for drive buttons).
    pub drive_dirs: HashMap<char, PathBuf>,
}

impl Panel {
    pub fn new(tab: Tab) -> Panel {
        Panel { tabs: vec![tab], active: 0, drive_dirs: HashMap::new() }
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn insert_tab_after(&mut self, source: usize, tab: Tab, activate: bool) {
        self.tabs.insert(source + 1, tab);
        // A slow listing may finish after the user has switched to another tab.
        if self.active > source || (activate && self.active == source) {
            self.active += 1;
        }
    }

    pub fn close_tab(&mut self, index: usize) {
        if self.tabs.len() > 1 {
            self.tabs.remove(index).cancel_listing();
            if self.active > index || self.active == self.tabs.len() {
                self.active -= 1;
            }
        }
    }

    pub fn tabs_to_close(&self, keep: usize, duplicates_only: bool) -> HashSet<u64> {
        let keep_id = self.tabs[keep].id;
        let protected = |t: &Tab| t.id == keep_id || t.locked_name.is_some();
        let candidates = self.tabs.iter().filter(|t| !protected(t));
        if !duplicates_only {
            return candidates.map(|t| t.id).collect();
        }

        // Prefer protected tabs, then the active tab, then the first remaining copy.
        let mut seen: Vec<_> = self.tabs.iter().filter(|t| protected(t)).map(|t| &t.loc).collect();
        let mut close = HashSet::new();
        let active = self.tab();
        for tab in std::iter::once(active).filter(|t| !protected(t))
            .chain(candidates.filter(|t| t.id != active.id))
        {
            if seen.contains(&&tab.loc) {
                close.insert(tab.id);
            } else {
                seen.push(&tab.loc);
            }
        }
        close
    }

    pub fn close_other_tabs(&mut self, keep: usize, duplicates_only: bool) {
        let close = self.tabs_to_close(keep, duplicates_only);
        let keep_id = self.tabs[keep].id;
        let active_id = self.tab().id;
        self.tabs.retain_mut(|tab| {
            if !close.contains(&tab.id) { return true; }
            tab.cancel_listing();
            false
        });
        self.active = self.tabs.iter().position(|t| t.id == active_id)
            .unwrap_or_else(|| self.tabs.iter().position(|t| t.id == keep_id).unwrap());
    }

    /// The last local directory this tab showed (to return to after a
    /// server is disconnected).
    pub fn last_local(tab: &Tab) -> Option<Location> {
        tab.history.iter().rev().find(|l| l.fs_path().is_some()).cloned()
    }

    pub fn remember_drive(&mut self) {
        let loc = &self.tabs[self.active].loc;
        if let (Some(letter), Some(dir)) = (loc.drive_letter(), loc.host_dir()) {
            self.drive_dirs.insert(letter, dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_distributions_are_navigation_targets() {
        let rows = linux_entries("wsl.localhost", vec!["Ubuntu-24.04".into(), "Debian Test".into()]);
        let linux = Location::fs(r"C:\").network_target(r"\\wsl.localhost\").unwrap();
        assert!(rows[0].is_parent);
        assert_eq!(linux.entry_dir(&rows[2]), Some(Location::fs(r"\\wsl.localhost\Debian Test\")));
        assert!(rows.iter().all(|row| linux.child_path(row).is_none()));
    }

    #[test]
    fn shell_listing_preserves_real_targets_and_unicode_names() {
        let dir = tempfile::tempdir().unwrap();
        // The shell expands the short profile alias often present in %TEMP%.
        let root = vfs::normalize_dir(&dir.path().canonicalize().unwrap());
        let child = root.join("Новая папка");
        let file = root.join("Мой файл.txt");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(&file, b"abc").unwrap();
        let loc = Location::Shell { title: "Test".into(), name: dir.path().to_string_lossy().into_owned(), parent: None };
        let (entries, _) = read_shell(&loc, ListOptions::default()).unwrap();
        assert!(entries[0].is_parent);
        let folder = entries.iter().find(|e| e.name == "Новая папка").unwrap();
        assert_eq!(loc.entry_dir(folder), Some(Location::fs(child)));
        let entry = entries.iter().find(|e| e.name == "Мой файл.txt").unwrap();
        assert_eq!(entry.size, 3);
        assert_eq!(loc.child_path(entry), Some(file));
        assert!(loc.entry_dir(entry).is_none());
    }

    #[test]
    fn network_entries_include_mapped_computers_and_only_the_selected_computers_shares() {
        let paths = [r"\\Office", r"\\office\Documents\subdir", r"\\Office\Documents", r"\\Office\Images", r"\\Backup\Data", "::{shell-folder}"];
        let names = |host| network_entries(host, paths).into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert!(network_entries(None, []).is_empty());
        assert_eq!(names(None), ["Office", "Backup"]);
        assert_eq!(names(Some("Office")), ["..", "Documents", "Images"]);
    }

    fn tab_with_files() -> (tempfile::TempDir, Tab, ArchiveCache) {
        let dir = tempfile::tempdir().unwrap();
        for n in ["b.txt", "a.rs", "c.TXT", "d.md"] {
            std::fs::write(dir.path().join(n), n.as_bytes()).unwrap();
        }
        std::fs::create_dir(dir.path().join("zdir")).unwrap();
        let mut zips = ArchiveCache::default();
        let mut tab = Tab::new(Location::fs(dir.path()), SortSpec::default(), ViewMode::Full);
        tab.go(Location::fs(dir.path()), None, ListOptions::default(), &mut zips).unwrap();
        (dir, tab, zips)
    }

    #[test]
    fn context_menu_targets_clicked_row_or_marked_group() {
        let (_d, mut tab, _) = tab_with_files();
        tab.toggle(1);
        tab.toggle(3);
        tab.set_cursor(1);
        assert_eq!(tab.context_targets(true, false), [1, 3]);
        tab.set_cursor(2);
        assert_eq!(tab.context_targets(true, false), [2]);
        assert_eq!(tab.context_targets(false, false), [1, 3]);
        assert!(tab.context_targets(true, true).is_empty());
        tab.select_all(false, true);
        assert_eq!(tab.context_targets(false, false), [2]);
        tab.set_cursor(0);
        assert!(tab.context_targets(false, false).is_empty());
    }

    #[test]
    fn selection_helpers() {
        let (_d, mut tab, _) = tab_with_files();
        let names: Vec<_> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "zdir", "a.rs", "b.txt", "c.TXT", "d.md"]);
        assert_eq!(tab.select_mask("*.txt", true, Some(false)), (2, true));
        assert_eq!(tab.select_mask("*.txt", true, Some(false)), (0, true));
        assert_eq!(tab.stats().sel_files, 2);
        tab.invert(false);
        let sel: Vec<_> = tab.entries.iter().filter(|e| e.selected).map(|e| e.name.as_str()).collect();
        assert_eq!(sel, ["a.rs", "d.md"]);
        tab.save_selection();
        tab.select_all(false, true);
        assert!(!tab.has_selection());
        tab.restore_selection();
        assert_eq!(tab.stats().sel_files, 2);
        tab.select_all(true, true);
        assert_eq!(tab.stats().sel_dirs, 1);
        tab.select_all(false, true);
        tab.set_cursor(3);
        tab.select_same_ext(true);
        assert_eq!(tab.targets().len(), 2);
    }

    #[test]
    fn navigation_history_and_refresh() {
        let (d, mut tab, mut zips) = tab_with_files();
        let opts = ListOptions::default();
        let sub = tab.loc.child_dir("zdir");
        tab.go(sub, None, opts, &mut zips).unwrap();
        assert_eq!(tab.entries.len(), 1);
        assert!(tab.can_go_back());
        tab.history_jump(0, opts, &mut zips).unwrap();
        assert_eq!(tab.cursor_entry().unwrap().name, "zdir");
        assert!(tab.can_go_forward());

        // Refresh keeps selection and cursor by name.
        tab.set_cursor(tab.index_of("d.md").unwrap());
        tab.toggle(tab.index_of("b.txt").unwrap());
        std::fs::write(d.path().join("0first.txt"), b"x").unwrap();
        tab.refresh(opts, &mut zips);
        assert_eq!(tab.cursor_entry().unwrap().name, "d.md");
        assert!(tab.entries[tab.index_of("b.txt").unwrap()].selected);
    }

    #[test]
    fn denied_refresh_and_history_jump_keep_the_current_listing() {
        let (dir, mut tab, mut zips) = tab_with_files();
        let opts = ListOptions::default();
        let original = tab.loc.clone();
        let sub = original.child_dir("zdir");
        tab.go(sub.clone(), None, opts, &mut zips).unwrap();
        tab.history_jump(0, opts, &mut zips).unwrap();
        tab.toggle(tab.index_of("b.txt").unwrap());
        let denied = || ListingError::filesystem(dir.path(), std::io::Error::from_raw_os_error(5));
        let err = tab.finish_refresh(Err(denied()), opts, &mut zips).unwrap();
        assert_eq!(err.denied.as_deref(), Some(dir.path()));
        assert!(tab.finish_history(1, sub, Err(denied()), None, false).is_err());
        assert_eq!(tab.loc, original);
        assert!(tab.can_go_forward());
        assert_eq!(tab.cursor_entry().unwrap().name, "zdir");
        assert!(tab.entries[tab.index_of("b.txt").unwrap()].selected);
    }

    #[test]
    fn live_search_narrows_and_restores_the_current_listing() {
        let (_d, mut tab, mut zips) = tab_with_files();
        let m = QuickMatch::default();
        tab.toggle(tab.index_of("a.rs").unwrap());
        tab.set_search_text("Z".into(), m);
        let names: Vec<_> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "zdir"]);
        assert_eq!(tab.cursor_entry().unwrap().name, "zdir");
        let dir_index = tab.index_of("zdir").unwrap();
        assert!(tab.has_match("a", m, true));
        assert!(!tab.has_match("a", m, false));
        tab.set_search_text("zz".into(), m);
        assert!(tab.targets().is_empty());
        tab.refresh(ListOptions::default(), &mut zips);
        tab.set_search_text("*TXT".into(), m);
        assert_eq!(tab.entries.len(), 3);
        let all: Vec<_> = tab.full_listing().into_iter().map(|e| e.name).collect();
        assert_eq!(all, ["..", "zdir", "a.rs", "b.txt", "c.TXT", "d.md"]);
        tab.set_directory_size(dir_index, "zdir", Some(7));
        tab.set_cursor(2);
        tab.set_search_text(String::new(), m);
        assert_eq!(tab.entries.len(), 6);
        assert_eq!(tab.cursor_entry().unwrap().name, "c.TXT");
        assert!(tab.entries[tab.index_of("a.rs").unwrap()].selected);
        assert_eq!(tab.entries[tab.index_of("zdir").unwrap()].dir_size, Some(7));
    }

    #[test]
    fn quick_filter_duplicate_preserves_mask_and_order_without_sharing_selection() {
        let (_d, mut tab, mut zips) = tab_with_files();
        tab.filter = FileFilter::Custom("*.txt".into());
        tab.refresh(ListOptions::default(), &mut zips);
        tab.select_all(true, true);
        let m = QuickMatch { beginning: false, exact_end: false };
        tab.set_search_text("txt".into(), m);
        tab.sort.reverse = true;
        tab.resort();
        assert_eq!(tab.cursor_entry().unwrap().name, "b.txt");
        assert_eq!(tab.context_targets(false, false), [1, 2]);

        let mut copy = tab.duplicate();
        copy.resort();
        assert_eq!(copy.search_text, "txt");
        assert_eq!(copy.entries.len(), 3);
        assert_eq!(copy.filter, tab.filter);
        copy.set_search_text(String::new(), m);
        assert_eq!(copy.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["..", "zdir", "c.TXT", "b.txt"]);
        assert!(!copy.has_selection());
        assert_eq!(tab.targets().len(), 2);
        tab.set_search_text(String::new(), m);
        assert_eq!(tab.targets().len(), 3);
    }

    #[test]
    fn clearing_quick_filter_respects_cached_visibility_changes() {
        let (_d, mut tab, _) = tab_with_files();
        let system = tab.index_of("a.rs").unwrap();
        let hidden = tab.index_of("b.txt").unwrap();
        tab.entries[system].attrs |= crate::format::ATTR_SYSTEM;
        tab.entries[hidden].attrs |= crate::format::ATTR_HIDDEN;
        tab.set_cursor(tab.index_of("c.TXT").unwrap());
        tab.set_search_text("*txt".into(), QuickMatch::default());
        tab.hide_excluded(ListOptions::default());
        assert_eq!(tab.cursor_entry().unwrap().name, "c.TXT");
        tab.set_search_text(String::new(), QuickMatch::default());
        assert_eq!(tab.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["..", "zdir", "c.TXT", "d.md"]);
    }

    #[test]
    fn filters() {
        let (_d, mut tab, mut zips) = tab_with_files();
        tab.filter = FileFilter::Custom("*.md".into());
        tab.refresh(ListOptions::default(), &mut zips);
        let names: Vec<_> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "zdir", "d.md"]);
    }

    #[test]
    fn quick_search_matching_follows_tc_options() {
        let begin = QuickMatch { beginning: true, exact_end: false };
        let m = quick_matcher("win.i", begin);
        assert!(m("wincmd.ini") && m("Win.ini") && !m("otherwin.ini"));
        let m = quick_matcher("win.i", QuickMatch { beginning: true, exact_end: true });
        assert!(m("win.ini") && !m("wincmd.ini"));
        let m = quick_matcher("win", QuickMatch { beginning: false, exact_end: false });
        assert!(m("otherwin.ini") && m("win.ini"));
        let m = quick_matcher("*cmd", begin);
        assert!(m("wincmd.ini") && !m("win.ini"));
        let m = quick_matcher("w?n", begin);
        assert!(m("wincmd.ini") && m("WAN.txt") && !m("ww"));
    }
    #[test]
    fn only_selected_and_quick_filter_compose_and_restore_marks() {
        let (_dir, mut tab, _) = tab_with_files();
        tab.toggle(tab.index_of("a.rs").unwrap());
        tab.toggle(tab.index_of("b.txt").unwrap());
        tab.set_only_selected(true);
        assert!(tab.index_of("d.md").is_none());
        tab.set_search_text("b".into(), QuickMatch::default());
        assert!(tab.index_of("a.rs").is_none());
        tab.set_search_text(String::new(), QuickMatch::default());
        assert!(tab.entries[tab.index_of("a.rs").unwrap()].selected);
        tab.toggle(tab.index_of("b.txt").unwrap());
        tab.update_selected_visibility();
        assert!(tab.index_of("b.txt").is_none());
        tab.set_only_selected(false);
        assert!(!tab.entries[tab.index_of("b.txt").unwrap()].selected);
        assert!(tab.entries[tab.index_of("a.rs").unwrap()].selected);
    }
}
