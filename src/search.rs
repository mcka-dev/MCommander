//! Find files (Alt+F7): a separate window that searches on a background thread.

mod criteria;
mod directory;
mod duplicates;
mod archive_files;
mod content_filter;
pub(crate) use content_filter::ContentMatcher;
pub(crate) use archive_files::{Hit as ArchiveHit, StagedArchive};
#[cfg(test)]
pub(crate) use archive_files::members as scan_archive_members;
mod import;
pub(crate) use import::presets as import_presets;
mod form;
mod scope;
mod results;
pub use results::read_provider_results;
pub(crate) use results::read_wfx_results;
use crate::vfs::{ListOptions, Location};
use criteria::Limits;
pub use criteria::{Criteria, Preset};

use crate::mask::MaskSet;
use crate::theme::Palette;
use egui::{Key, RichText, ViewportBuilder, ViewportId};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, channel};

pub enum SearchAction {
    None,
    Close,
    GoTo(Location, String, bool),
    Feed(Location, bool, Vec<PathBuf>),
    View(Location, PathBuf),
    ViewNested(ArchiveHit),
    GoToNested(ArchiveHit, bool),
    PresetsChanged(Vec<Preset>),
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub(crate) packers: std::sync::Arc<crate::plugins::packer::Packers>,
    pub mask: MaskSet,
    pub name_regex: Option<fancy_regex::Regex>,
    pub text: Option<String>,
    pub case_sensitive: bool,
    pub regex: bool,
    pub depth: Option<usize>,
    pub whole_words: bool,
    pub exclude_text: bool,
    pub hex_text: bool,
    pub encodings: u8,
    pub limits: Limits,
    pub selection: bool,
    pub include_dirs: bool,
    pub include_hidden: bool,
    /// Raw search string; when set, names are looked up through Everything (es.exe).
    pub everything: Option<String>,
    pub(super) everything_global: bool,
    pub(super) everything_instance: Option<String>,
    uncapped_everything: bool,
    pub(crate) content: Vec<crate::plugins::content::Predicate>,
    pub(super) content_any: bool,
}

#[derive(Debug)]
pub struct EntryFilter {
    query: Query,
    text: Option<TextMatcher>,
    content: Vec<content_filter::Rule>,
}

impl EntryFilter {
    pub fn parse(spec: &str, presets: &[Preset], plugins: &[crate::plugins::Plugin]) -> Result<Self, String> {
        let query = if let Some(name) = spec.trim().strip_prefix('>') {
            let mut criteria = presets.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim()))
                .ok_or_else(|| format!("No saved search named {}", name.trim()))?.criteria.clone();
            criteria.use_everything = false;
            criteria.depth = None;
            if criteria.pattern.trim() == ">" {
                criteria.pattern = "*.*".into();
                criteria.name_regex = false;
            }
            let mut query = criteria.query()?;
            if query.everything.is_some() { return Err("Everything searches cannot be used as file operation filters.".into()); }
            query.content = content_filter::resolve(&criteria, plugins)?;
            query
        } else if let Some(pattern) = spec.trim().strip_prefix('<') {
            Criteria { pattern: pattern.to_owned(), name_regex: true, ..Default::default() }.query()?
        } else {
            Query { mask: MaskSet::parse(spec), include_dirs: true, ..Default::default() }
        };
        let mut query = query;
        let text = query.text_matcher()?;
        let content = content_filter::compile(std::mem::take(&mut query.content))?;
        Ok(Self { query, text, content })
    }

    pub fn reads_contents(&self) -> bool {
        self.text.is_some() || self.requires_path()
    }

    pub(crate) fn requires_path(&self) -> bool {
        !self.content.is_empty()
    }

    pub(crate) fn content_matcher(&self) -> std::io::Result<ContentMatcher> {
        ContentMatcher::new(&self.content)
    }

    pub(crate) fn for_transfer(spec: &str, presets: &[Preset], plugins: &[crate::plugins::Plugin]) -> Result<(Self, crate::mask::TransferDirectories), String> {
        if spec.trim().starts_with(['>', '<']) {
            let filter = Self::parse(spec, presets, plugins)?;
            let mut directories = crate::mask::TransferDirectories::default();
            directories.skip_empty = filter.requires_path();
            Ok((filter, directories))
        } else {
            let include = spec.split('|').next().unwrap_or_default();
            if let Some((primary, related)) = include.split_once('>')
                && (primary.trim().is_empty() || primary.contains(['/', '\\']) || related.trim().is_empty()
                    || related.contains(['/', '\\', '>', ':', ';']) || matches!(related.trim(), "." | ".."))
            {
                return Err("Use a related file mask such as *.jpg>*.cr2.".into());
            }
            let mask = MaskSet::parse("*");
            let dirs = crate::mask::TransferDirectories::parse(spec);
            Ok((Self { query: Query { mask, include_dirs: true, ..Default::default() }, text: None, content: Vec::new() }, dirs))
        }
    }

    pub fn accepts_directory(&self, name: &str) -> bool {
        self.query.mask.allows_directory(name)
    }

    pub(crate) fn matches_values(&self, name: &str, is_dir: bool, size: u64, attrs: u32, modified: Option<std::time::SystemTime>) -> bool {
        (!is_dir || self.query.include_dirs) && self.query.matches_name(name, is_dir)
            && self.query.limits.matches_values(size, attrs, || modified)
    }

    pub(crate) fn matches_reader(&self, reader: &mut dyn Read, cancel: &AtomicBool) -> std::io::Result<bool> {
        if self.requires_path() { return Err(std::io::Error::other("WDX filters require a file-system source.")); }
        self.text.as_ref().map_or(Ok(true), |matcher| {
            matcher.reader_contains(reader, cancel).map(|found| found != self.query.exclude_text)
        })
    }

    pub fn matches_path(&self, path: &Path, meta: &std::fs::Metadata, cancel: &AtomicBool) -> std::io::Result<bool> {
        self.matches_path_with(path, meta, cancel, None)
    }

    pub(crate) fn matches_path_with(&self, path: &Path, meta: &std::fs::Metadata, cancel: &AtomicBool, content: Option<&ContentMatcher>) -> std::io::Result<bool> {
        let Some(name) = path.file_name() else { return Ok(false); };
        if (meta.is_dir() && !self.query.include_dirs) || !self.query.matches_name(&name.to_string_lossy(), meta.is_dir())
            || !self.query.limits.matches(meta) {
            return Ok(false);
        }
        if self.requires_path() {
            let matched = match content {
                Some(content) => content.matches(&self.content, self.query.content_any, path, meta, cancel)?,
                None => self.content_matcher()?.matches(&self.content, self.query.content_any, path, meta, cancel)?,
            };
            if !matched { return Ok(false); }
        }
        self.matches_path_text(path, cancel)
    }

    fn matches_path_text(&self, path: &Path, cancel: &AtomicBool) -> std::io::Result<bool> {
        match &self.text {
            Some(matcher) => matcher.file_contains(path, cancel).map(|found| found != self.query.exclude_text),
            None => Ok(true),
        }
    }

    pub(crate) fn matches(&self, entry: &crate::vfs::FileEntry, path: Option<&Path>, cancel: &AtomicBool, content: Option<&ContentMatcher>) -> std::io::Result<bool> {
        if entry.is_parent || entry.is_dir && !self.query.include_dirs
            || !self.query.matches_name(&entry.name, entry.is_dir)
            || !self.query.limits.matches_values(entry.size, entry.attrs, || entry.modified)
        {
            return Ok(false);
        }
        if self.requires_path() {
            let path = path.ok_or_else(|| std::io::Error::other("WDX filters require a file-system source."))?;
            return self.matches_path_with(path, &path.symlink_metadata()?, cancel, content);
        }
        match (&self.text, path) {
            (Some(matcher), Some(path)) => matcher.file_contains(path, cancel).map(|found| found != self.query.exclude_text),
            (Some(_), None) => Err(std::io::Error::other("Content filters require a file-system path.")),
            _ => Ok(true),
        }
    }

    pub(crate) fn matches_wfx(
        &self, session: &crate::plugins::filesystem::Session, remote: &str,
        entry: &crate::vfs::FileEntry, cancel: &AtomicBool, content: &ContentMatcher,
    ) -> std::io::Result<bool> {
        use crate::plugins::filesystem::Execution;

        if entry.is_parent || !self.matches_values(&entry.name, entry.is_dir, entry.size, entry.attrs, entry.modified)
            || entry.is_dir && self.text.is_some()
        {
            return Ok(false);
        }
        let local = if content.needs_file() || self.text.is_some() {
            if entry.is_dir {
                return Err(std::io::Error::other("External WDX rules require a file when selecting on a WFX panel."));
            }
            Some(session.fetch_temp(remote, entry, None)?)
        } else {
            None
        };
        let path = match &local {
            Some(Execution::LocalFile { path, .. } | Execution::MappedFile { path, .. }) => Some(path.as_path()),
            Some(_) => return Err(std::io::Error::other("The WFX plugin did not return a local file.")),
            None => None,
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if !content.matches_with(&self.content, self.query.content_any, path, cancel, |field|
            field.builtin_entry_value(Path::new(remote), entry))?
        {
            return Ok(false);
        }
        match path {
            Some(path) => self.matches_path_text(path, cancel),
            None => Ok(true),
        }
    }
}

struct Running {
    rx: Receiver<Vec<PathBuf>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    scanned: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
    capped: bool,
    duplicate_groups: Arc<Mutex<Option<Vec<Vec<PathBuf>>>>>,
    archive_hits: Arc<Mutex<Vec<ArchiveHit>>>,
    archive_errors: Arc<AtomicU64>,
}

/// The most results asked of Everything when no file contents are searched.
/// One typed letter can match millions of names on a big disk.
const ES_MAX_RESULTS: usize = 100_000;

/// The Find Files window; its state is shared with a deferred viewport.
pub struct SearchHandle {
    id: ViewportId,
    state: Arc<Mutex<SearchWindow>>,
}

impl SearchHandle {
    pub(crate) fn for_root(mut self) -> Self {
        self.id = ViewportId::ROOT;
        self.state.lock().unwrap().id = self.id;
        self
    }

    pub(crate) fn show_root(&self, ui: &mut egui::Ui, pal: &Palette) -> Vec<SearchAction> {
        let mut window = self.state.lock().unwrap();
        window.pal = pal.clone();
        window.ui(ui);
        std::mem::take(&mut window.actions)
    }

    pub fn new(start: Location, selected: Vec<PathBuf>, cfg: &crate::config::Config, pal: &Palette) -> SearchHandle {
        let mut w = SearchWindow::new(start, cfg.search_history.clone(), pal.clone());
        w.selected_paths = selected;
        w.presets = cfg.search_presets.clone();
        w.config_file=cfg.file.clone();
        w.plugins = cfg.plugins.clone();
        w.external_archive_reader = cfg.external_packers.reader_override();
        w.everything_instance.clone_from(&cfg.everything_instance);
        SearchHandle { id: w.id, state: Arc::new(Mutex::new(w)) }
    }

    pub fn viewport_id(&self) -> ViewportId {
        self.id
    }

    pub fn history(&self) -> Vec<String> {
        self.state.lock().unwrap().history.clone()
    }

    pub fn replace_history(&self, ctx: &egui::Context, history: Vec<String>) {
        self.state.lock().unwrap().history = history;
        ctx.request_repaint_of(self.id);
    }

    pub(crate) fn set_wfx(&self, runtime: crate::plugins::filesystem::Runtime, prompt:crate::plugins::filesystem::Prompt, ignore:Arc<crate::ignore_list::IgnoreList>){
        self.state.lock().unwrap().wfx=Some((runtime,prompt,ignore));
    }

    pub(crate) fn replace_plugins(&self, plugins: Vec<crate::plugins::Plugin>) {
        let mut state = self.state.lock().unwrap();
        state.cancel();
        if state.plugins != plugins {
            state.plugins = plugins;
            state.content_fields = None;
            state.loading_content_fields = None;
        }
    }

    pub(crate) fn set_external_archive_reader(&self, reader: Option<PathBuf>) {
        let mut state = self.state.lock().unwrap();
        state.cancel();
        state.external_archive_reader = reader;
    }
    /// Keeps the window alive and returns the actions the user triggered.
    /// The window is hidden rather than destroyed when closed: destroying its
    /// GL context crashes some Intel graphics drivers.
    pub fn show(&self, ctx: &egui::Context, pal: &Palette) -> Vec<SearchAction> {
        let actions = {
            let mut w = self.state.lock().unwrap();
            w.pal = pal.clone();
            std::mem::take(&mut w.actions)
        };
        let builder = ViewportBuilder::default().with_title("Find Files").with_inner_size([780.0, 620.0]).with_min_inner_size([480.0, 360.0]);
        let state = self.state.clone();
        ctx.show_viewport_deferred(self.id, builder, move |ui, _| {
            state.lock().unwrap().ui(ui);
        });
        actions
    }

    pub fn hide(&self, ctx: &egui::Context) {
        let mut w = self.state.lock().unwrap();
        w.cancel();
        w.hidden = true;
        ctx.send_viewport_cmd_to(self.id, egui::ViewportCommand::Visible(false));
    }

    pub fn reveal(&self, ctx: &egui::Context, start: Location, selected: Vec<PathBuf>) {
        let mut w = self.state.lock().unwrap();
        w.set_location(start, selected);
        w.hidden = false;
        ctx.send_viewport_cmd_to(self.id, egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd_to(self.id, egui::ViewportCommand::Focus);
        ctx.request_repaint_of(self.id);
    }

    pub(crate) fn select_preset(&self, name: &str, ctx: &egui::Context) -> bool {
        let mut window = self.state.lock().unwrap();
        let autostart = name.starts_with('=');
        let auto_feed = name.starts_with("==");
        let name = name.trim_start_matches('=');
        let Some(index) = window.presets.iter().position(|p| p.name.eq_ignore_ascii_case(name)) else { return false };
        window.load_preset(index);
        if autostart {
            window.start_search(ctx);
            window.feed_when_done = auto_feed && window.running.is_some();
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page { General, Advanced, Plugins, Presets }

enum PatternFocus { Focus, SelectAll }

type ContentFields = Vec<(String, Vec<crate::plugins::content::Field>)>;

pub struct SearchWindow {
    id: ViewportId,
    pal: Palette,
    actions: Vec<SearchAction>,
    criteria: Criteria,
    page: Page,
    location: Location,
    selected_paths: Vec<PathBuf>,
    only_selected: bool,
    presets: Vec<Preset>,
    wfx:Option<(crate::plugins::filesystem::Runtime,crate::plugins::filesystem::Prompt,Arc<crate::ignore_list::IgnoreList>)>,
    config_file:PathBuf,
    external_archive_reader: Option<PathBuf>,
    plugins: Vec<crate::plugins::Plugin>,
    content_fields: Option<ContentFields>,
    loading_content_fields: Option<Receiver<ContentFields>>,
    preset_name: String,
    start: String,
    saved_start: String,
    saved_depth: Option<usize>,
    everything_instance: String,
    running: Option<Running>,
    results: Vec<PathBuf>,
    duplicate_groups: Vec<std::ops::Range<usize>>,
    archive_hits: std::collections::BTreeMap<usize, ArchiveHit>,
    first_result: usize,
    selected: usize,
    status: String,
    history: Vec<String>,
    focus_pattern: Option<PatternFocus>,
    title_dark: Option<bool>,
    hidden: bool,
    feed_when_done: bool,
}

impl SearchWindow {
    fn new(start: Location, history: Vec<String>, pal: Palette) -> SearchWindow {
        SearchWindow {
            id: ViewportId::from_hash_of("find-files"),
            pal,
            actions: Vec::new(),
            criteria: Criteria { pattern: history.first().cloned().unwrap_or_else(|| "*.*".into()), ..Default::default() },
            page: Page::General,
            selected_paths: Vec::new(),
            only_selected: false,
            presets: Vec::new(),
            wfx:None,
            config_file:crate::config::default_config_path(),
            external_archive_reader: None,
            plugins: Vec::new(),
            content_fields: None,
            loading_content_fields: None,
            preset_name: String::new(),
            start: Self::start_field(&start),
            location: start,
            saved_start: String::new(),
            saved_depth: None,
            everything_instance: String::new(),
            running: None,
            results: Vec::new(),
            duplicate_groups: Vec::new(),
            archive_hits: Default::default(),
            first_result: 0,
            selected: 0,
            status: String::new(),
            history,
            focus_pattern: Some(PatternFocus::SelectAll),
            title_dark: None,
            hidden: false,
            feed_when_done: false,
        }
    }

    fn start_field(location: &Location) -> String {
        location.fs_path().map_or_else(|| location.display(), |p| p.to_string_lossy().into_owned())
    }

    fn set_location(&mut self, location: Location, selected: Vec<PathBuf>) {
        if self.hidden || self.location != location || self.selected_paths != selected {
            self.cancel();
            self.running = None;
            self.results.clear();
            self.duplicate_groups.clear();
            self.archive_hits.clear();
            self.status.clear();
            self.only_selected = false;
            if self.criteria.use_everything && location.fs_path().is_none() {
                self.criteria.use_everything = false;
                self.criteria.depth = self.saved_depth.take();
            }
            if self.criteria.use_everything {
                self.saved_start = Self::start_field(&location);
                if !self.start.is_empty() {
                    self.start.clone_from(&self.saved_start);
                }
            } else {
                self.start = Self::start_field(&location);
                self.saved_start.clear();
            }
            self.location = location;
            self.selected_paths = selected;
        }
        self.focus_pattern = Some(PatternFocus::SelectAll);
        self.page = Page::General;
    }

    fn start_search(&mut self, ctx: &egui::Context) {
        self.launch_search(ctx);
        if self.running.is_some() {
            crate::config::Config::push_history(&mut self.history, &self.criteria.pattern);
        }
    }

    fn launch_search(&mut self, ctx: &egui::Context) {
        // Forget the old search so that none of its results reach the new list.
        if let Some(r) = self.running.take() {
            r.cancel.store(true, Ordering::Relaxed);
        }
        self.results.clear();
        self.feed_when_done = false;
        self.duplicate_groups.clear();
        self.archive_hits.clear();
        self.first_result = 0;
        self.selected = 0;
        let mut query = match self.criteria.query() {
            Ok(query) => query,
            Err(message) => {
                self.status = message;
                return;
            }
        };
        query.selection = self.only_selected && query.everything.is_none();
        let location = self.location.clone();
        let duplicate_rules = self.criteria.advanced.duplicates;
        let file_system = !self.virtual_folder() && !matches!(location, Location::Results { origin: Some(_), .. });
        if self.criteria.active_content_rules().next().is_some()
            && (!file_system || self.criteria.search_archives || query.everything.is_some())
        {
            self.status = "WDX fields require a file-system search without Search archives or Everything.".into();
            return;
        }
        query.content = match content_filter::resolve(&self.criteria, &self.plugins) {
            Ok(content) => content,
            Err(error) => { self.status = error; return; }
        };
        let archive_search = self.criteria.search_archives && query.everything.is_none() && file_system;
        if archive_search || matches!(location, Location::Archive{..}) {
            query.packers=std::sync::Arc::new(crate::plugins::packer::Packers::new(&self.plugins,&self.config_file)
                .with_external_reader(self.external_archive_reader.clone()));
        }
        let office_search = self.criteria.office_xml && query.everything.is_none() && file_system && query.text.is_some();
        if duplicate_rules != 0 && archive_search {
            self.status = "Turn off Search archives before finding duplicate files.".into();
            return;
        }
        if duplicate_rules != 0 && (self.virtual_folder() || matches!(location, Location::Results { origin: Some(_), .. })) {
            self.status = "Duplicate search requires a folder on the file system.".into();
            return;
        }
        if duplicate_rules != 0 {
            query.include_dirs = false;
        }
        if query.everything.is_some() && self.location.fs_path().is_none() {
            self.status = "Everything requires a filesystem folder.".into();
            return;
        }
        if query.everything.is_some() && !self.everything_instance.trim().is_empty() {
            let instance = self.everything_instance.trim();
            if instance.chars().any(|ch| ch.is_control() || matches!(ch, '"' | '\\')) {
                self.status = "Enter a valid Everything instance name.".into();
                return;
            }
            query.everything_instance = Some(instance.to_owned());
        }
        let roots: Vec<PathBuf> = if query.everything_global {
            vec![PathBuf::new()]
        } else if query.selection {
            self.selected_paths.clone()
        } else if let Location::Results { items, .. } = &location {
            query.selection = true;
            items.as_ref().clone()
        } else if self.virtual_folder() {
            match scope::provider_roots(&location, &self.start) {
                Ok(roots) => roots,
                Err(message) => { self.status = message; return; }
            }
        } else if query.everything.is_some() && self.start.trim().is_empty() {
            if query.depth.is_some() || self.criteria.everything_prefix().is_some() {
                self.status = "Enter a folder for a scoped Everything search.".into();
                return;
            }
            vec![PathBuf::new()]
        } else {
            let roots = scope::split_roots(&self.start);
            if roots.iter().any(|root| root.contains("://")) {
                self.status = "Search roots must all belong to the same filesystem or connected server.".into();
                return;
            }
            if let Some(base) = location.fs_path() {
                roots.into_iter().map(|root| crate::vfs::resolve_input_path(base, root)).collect()
            } else {
                roots.into_iter().map(PathBuf::from).collect()
            }
        };
        if roots.is_empty() && !self.virtual_folder() {
            self.status = "The start directory does not exist.".into();
            return;
        }
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let scanned = Arc::new(AtomicU64::new(0));
        let error = Arc::new(Mutex::new(None));
        let (c2, d2, s2, e2, ctx2, id) = (cancel.clone(), done.clone(), scanned.clone(), error.clone(), ctx.clone(), self.id);
        let capped = query.everything.is_some() && query.cap_results();
        let duplicate_groups = Arc::new(Mutex::new(None));
        let grouped = duplicate_groups.clone();
        let archive_hits = Arc::new(Mutex::new(Vec::new()));
        let archive_errors = Arc::new(AtomicU64::new(0));
        let found_members = archive_hits.clone();
        let failed_members = archive_errors.clone();
        let plugin=if let Location::Wfx{module,..}=&location{
            let plugin=self.plugins.iter().find(|p|p.enabled && p.kind==crate::plugins::Kind::FileSystem && p.path==**module);
            let Some((plugin,context))=plugin.cloned().zip(self.wfx.clone()) else {
                self.status="The WFX plugin is disabled or removed.".into();
                return;
            };
            Some((plugin,context,self.config_file.clone()))
        }else{None};
        std::thread::spawn(move || {
            let repaint=ctx2.clone();
            let emit = move |batch| {
                let _ = tx.send(batch);
                repaint.request_repaint_of(id);
            };
            let result = if archive_search || office_search {
                let mut candidates = Vec::new();
                let result = walk_search(&roots, &query, &c2, &s2, office_search, |path| {
                    if archive_search && (crate::archive::is_archive_name(&path.to_string_lossy()) || query.packers.handles(path)) {
                        candidates.push(path.to_owned());
                    }
                }, emit);
                for archive in candidates {
                    if c2.load(Ordering::Relaxed) { break; }
                    let (items, errors) = archive_files::members(&archive, &query, &c2, &s2);
                    found_members.lock().unwrap().extend(items);
                    failed_members.fetch_add(errors, Ordering::Relaxed);
                    ctx2.request_repaint_of(id);
                }
                result
            } else if let Some((plugin,(runtime,prompt,ignore),config))=plugin {
                let name=plugin.name().to_owned();
                runtime.run_cancellable(plugin,config,Some(prompt),Some(c2.clone()),move |session|{
                    Ok(scope::run(&location,&roots,&query,&c2,&s2,Some((session,&name,&ignore)),emit))
                }).unwrap_or_else(|e|Err(e.to_string()))
            } else if duplicate_rules == 0 {
                scope::run(&location, &roots, &query, &c2, &s2, None, emit)
            } else {
                let mut candidates = Vec::new();
                scope::run(&location, &roots, &query, &c2, &s2, None, |batch| candidates.extend(batch)).and_then(|_| {
                    let groups = duplicates::groups(candidates, duplicate_rules, &c2).map_err(|e| e.to_string())?;
                    *grouped.lock().unwrap() = Some(groups);
                    Ok(())
                })
            };
            *e2.lock().unwrap() = result.err();
            d2.store(true, Ordering::Release);
            ctx2.request_repaint_of(id);
        });
        self.running = Some(Running { rx, cancel, done, scanned, error, capped, duplicate_groups, archive_hits, archive_errors });
        self.status = "Searching...".into();
    }

    fn poll(&mut self) {
        let Some(r) = &self.running else { return };
        // Read `done` first: a batch sent just after the channel was drained
        // would be lost if this were checked afterwards.
        let done = r.done.load(Ordering::Acquire);
        while let Ok(batch) = r.rx.try_recv() {
            self.results.extend(batch);
        }
        let scanned = r.scanned.load(Ordering::Relaxed);
        if done {
            for hit in std::mem::take(&mut *r.archive_hits.lock().unwrap()) {
                let index = self.results.len();
                self.results.push(hit.display_path());
                self.archive_hits.insert(index, hit);
            }
            let cancelled = r.cancel.load(Ordering::Relaxed);
            let error = r.error.lock().unwrap().take();
            if !cancelled && let Some(groups) = r.duplicate_groups.lock().unwrap().take() {
                for group in groups {
                    let start = self.results.len();
                    self.results.extend(group);
                    self.duplicate_groups.push(start..self.results.len());
                }
            }
            let capped = r.capped && self.results.len() >= ES_MAX_RESULTS;
            self.status = match error {
                Some(e) if !cancelled => e,
                _ => format!(
                    "{}: {} found, {} items checked{}",
                    if cancelled { "Cancelled" } else { "Done" },
                    self.results.len(),
                    scanned,
                    if capped { " (Everything's list was cut off here: refine the search)" } else { "" }
                ),
            };
            let skipped = r.archive_errors.load(Ordering::Relaxed);
            if skipped > 0 {
                self.status.push_str(&format!(" · {skipped} archive(s) could not be fully searched"));
            }
            self.running = None;
        } else {
            self.status = format!("Searching... {} found, {} items checked", self.results.len(), scanned);
        }
    }

    fn act(&mut self, ctx: &egui::Context, action: SearchAction) {
        self.actions.push(action);
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        if self.hidden {
            return;
        }
        self.poll();
        if self.running.is_none() && std::mem::take(&mut self.feed_when_done) && self.status.starts_with("Done") {
            self.act(ui.ctx(), SearchAction::Feed(self.result_location(), false, Vec::new()));
            return;
        }
        let pal = &self.pal.clone();
        let mut action = SearchAction::None;
        let mut enter_in_pattern = false;
        {
            let ctx = ui.ctx().clone();
            let dark = pal.dark;
            // winit can reset the title bar to the system theme, so assert it every frame.
            let title = if self.id == ViewportId::ROOT { "Find Files (separate)" } else { "Find Files" };
            crate::win::set_dark_title_bar_by_title(title, dark);
            if self.title_dark != Some(dark) {
                self.title_dark = Some(dark);
                ctx.send_viewport_cmd_to(
                    self.id,
                    egui::ViewportCommand::SetTheme(if dark { egui::SystemTheme::Dark } else { egui::SystemTheme::Light }),
                );
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                self.cancel();
                if self.id == ViewportId::ROOT { return; }
                self.hidden = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                return;
            }
            if self.running.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
            egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.face).inner_margin(12.0)).show(ui, |ui| {
                self.tabs(ui);
                let form_height = (ui.available_height() - 152.0).max(84.0);
                let id = match self.page { Page::General => "find-general", Page::Advanced => "find-advanced",
                    Page::Plugins => "find-plugins", Page::Presets => "find-presets" };
                crate::dialogs::scroll_panel(ui, pal, id, form_height, |ui| {
                    enter_in_pattern = self.form(ui);
                });
                ui.add_space(6.0);
                let mut primary_clicked = false;
                ui.horizontal_wrapped(|ui| {
                    if self.running.is_none() {
                        let start = crate::dialogs::action_button(ui, "Start search", 110.0, true);
                        let preset = (self.page == Page::Presets).then(|| self.preset_index()).flatten();
                        if ui.add_enabled(self.page != Page::Presets || preset.is_some(), start).clicked() {
                            if let Some(i) = preset {
                                self.load_preset(i);
                            }
                            self.start_search(&ctx);
                            primary_clicked = true;
                        }
                    } else if ui.add(egui::Button::new("Cancel").min_size(egui::vec2(110.0, 26.0))).clicked() {
                        self.cancel();
                        primary_clicked = true;
                    }
                    let has = !self.results.is_empty();
                    if ui.add_enabled(has, egui::Button::new("Go to file")).clicked() {
                        action = self.go_to(self.selected.min(self.results.len() - 1), ui.input(|input| input.modifiers.shift));
                    }
                    if ui.add_enabled(has, egui::Button::new("Feed to listbox")).clicked() {
                        self.cancel();
                        action = SearchAction::Feed(self.result_location(), ui.input(|input| input.modifiers.shift), Vec::new());
                    }
                    if !self.duplicate_groups.is_empty() && ui.button("Feed and mark duplicates").clicked() {
                        action = SearchAction::Feed(self.result_location(), ui.input(|input| input.modifiers.shift), self.duplicate_marks());
                    }
                    if ui.add_enabled(has, egui::Button::new("View (F3)")).clicked() {
                        action = self.view(self.selected.min(self.results.len() - 1));
                    }
                    if self.running.is_some() {
                        ui.spinner();
                    }
                });
                ui.add(egui::Label::new(RichText::new(&self.status).weak()).truncate()).on_hover_text(&self.status);
                ui.add_space(4.0);
                let keys_active = !ctx.text_edit_focused() && !egui::Popup::is_any_open(&ctx) && !enter_in_pattern;
                let result = egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border))
                    .show(ui, |ui| self.draw_results(ui, pal, keys_active)).inner;
                if !matches!(result, SearchAction::None) {
                    action = result;
                }
                if self.page != Page::Presets && !primary_clicked && !enter_in_pattern && matches!(action, SearchAction::None)
                    && self.running.is_none() && crate::dialogs::default_enter(ui)
                {
                    self.start_search(&ctx);
                }
            });
            // Keyboard in the result list. The Enter that ends typing a search
            // must not also open the first result.
            if !ctx.text_edit_focused() && !egui::Popup::is_any_open(&ctx) && !self.results.is_empty() && !enter_in_pattern {
                ctx.input(|i| {
                    if i.key_pressed(Key::F3) {
                        action = self.view(self.selected);
                    }
                });
            }
            if !egui::Popup::is_any_open(&ctx) && ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.cancel();
                action = SearchAction::Close;
            }
            if !matches!(action, SearchAction::None) {
                self.act(&ctx, action);
            }
        }
    }

    fn draw_results(&mut self, ui: &mut egui::Ui, pal: &Palette, keys_active: bool) -> SearchAction {
        let row_h = 18.0;
        let gap = ui.spacing().item_spacing.y;
        let row_step = row_h + gap;
        let (viewport, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        let total = self.results.len();
        if total == 0 || !viewport.is_positive() {
            return SearchAction::None;
        }

        let visible = ((viewport.height() + gap) / row_step).floor().max(1.0) as usize;
        let max_top = total.saturating_sub(visible);
        self.first_result = self.first_result.min(max_top);
        let row_id = |index| egui::Id::unique(("find-result", self.id, index));
        if keys_active {
            let step = ui.input(|i| i.key_pressed(Key::ArrowDown) as isize - i.key_pressed(Key::ArrowUp) as isize);
            if step != 0 {
                self.selected = self.selected.saturating_add_signed(step).min(total - 1);
                self.first_result = self.first_result.clamp((self.selected + 1).saturating_sub(visible), self.selected);
                ui.memory_mut(|m| m.request_focus(row_id(self.selected)));
            }
        }
        if ui.rect_contains_pointer(viewport) {
            let lines = crate::ui::wheel_lines(ui, row_step, visible);
            self.first_result = self.first_result.saturating_add_signed(lines.saturating_neg()).min(max_top);
        }

        let mut list = viewport;
        if max_top > 0 {
            list.max.x -= crate::ui::COMPACT_SCROLL_W;
            let track = egui::Rect::from_min_max(egui::pos2(list.right(), viewport.top()), viewport.max);
            let id = egui::Id::unique(("find-results-scroll", self.id));
            if let Some(top) = crate::ui::scroll_track(ui, pal, id, track, total, visible, true, self.first_result) {
                self.first_result = top;
            }
        }

        let font = egui::TextStyle::Body.resolve(ui.style());
        let mut action = SearchAction::None;
        for i in self.first_result..(self.first_result + visible + 1).min(total) {
            let y = list.top() + (i - self.first_result) as f32 * row_step;
            let row = egui::Rect::from_min_size(egui::pos2(list.left(), y), egui::vec2(list.width(), row_h));
            let visible_row = row.intersect(list);
            if !visible_row.is_positive() {
                break;
            }
            let resp = ui.interact(visible_row, row_id(i), egui::Sense::click());
            if resp.clicked() {
                self.selected = i;
            }
            let v = ui.visuals();
            let (fill, color) = if i == self.selected {
                (Some(v.selection.bg_fill), v.selection.stroke.color)
            } else if resp.hovered() {
                (Some(v.widgets.hovered.bg_fill), v.text_color())
            } else {
                (None, v.text_color())
            };
            let painter = ui.painter().with_clip_rect(visible_row);
            if i != 0 && self.duplicate_groups.binary_search_by_key(&i, |group| group.start).is_ok() {
                painter.hline(row.x_range(), row.top(), egui::Stroke::new(1.0, pal.border));
            }
            if let Some(fill) = fill {
                painter.rect_filled(row, 0.0, fill);
            }
            painter.text(row.left_center() + egui::vec2(6.0, 0.0), egui::Align2::LEFT_CENTER,
                self.results[i].to_string_lossy(), font.clone(), color);
            if resp.double_clicked() || (keys_active && resp.has_focus() && crate::dialogs::enter(ui)) {
                action = self.go_to(i, ui.input(|input| input.modifiers.shift));
            }
        }
        action
    }

    fn virtual_folder(&self) -> bool {
        matches!(self.location, Location::Remote { .. } | Location::Archive { .. } | Location::Wfx { .. })
    }

    fn result_location(&self) -> Location {
        if let Some(first) = self.archive_hits.values().next()
            && self.archive_hits.len() == self.results.len()
            && self.archive_hits.values().all(|hit| hit.archive == first.archive && hit.containers.is_empty())
        {
            return Location::Results {
                title: format!("Search results ({})", self.results.len()),
                items: Arc::new(self.archive_hits.values().map(|hit| hit.member.clone()).collect()),
                origin: Some(Arc::new(Location::Archive { archive: first.archive.clone(), inner: String::new() })),
            };
        }
        let mut seen = std::collections::HashSet::new();
        let items: Vec<_> = self.results.iter().enumerate().filter_map(|(index, path)| {
            let path = self.archive_hits.get(&index).map_or(path, |hit| &hit.archive);
            seen.insert(path).then(|| path.clone())
        }).collect();
        Location::Results {
            title: format!("Search results ({})", items.len()),
            items: Arc::new(items),
            origin: self.virtual_folder().then(|| Arc::new(self.location.clone())),
        }
    }

    fn duplicate_marks(&self) -> Vec<PathBuf> {
        self.duplicate_groups.iter().flat_map(|group| self.results[group.start + 1..group.end].iter().cloned()).collect()
    }

    fn view(&self, index: usize) -> SearchAction {
        if let Some(hit) = self.archive_hits.get(&index) {
            if !hit.containers.is_empty() { return SearchAction::ViewNested(hit.clone()); }
            return SearchAction::View(Location::Archive { archive: hit.archive.clone(), inner: String::new() }, hit.member.clone());
        }
        let Some(path) = self.results.get(index) else { return SearchAction::None; };
        let location = if self.virtual_folder() { self.location.clone() } else { Location::fs(path) };
        SearchAction::View(location, path.clone())
    }

    fn go_to(&self, index: usize, new_tab: bool) -> SearchAction {
        let Some(path) = self.results.get(index) else { return SearchAction::None; };
        let entry = if let Some(hit) = self.archive_hits.get(&index) {
            if !hit.containers.is_empty() { return SearchAction::GoToNested(hit.clone(), new_tab); }
            let inner = hit.member.to_string_lossy().into_owned();
            Location::Archive { archive: hit.archive.clone(), inner }
        } else { match &self.location {
            Location::Archive { archive, .. } => Location::Archive { archive: archive.clone(), inner: path.to_string_lossy().into_owned() },
            Location::Remote { conn, .. } => Location::Remote { conn: conn.clone(), path: path.to_string_lossy().into_owned() },
            Location::Wfx {module,title,..}=>Location::Wfx{module:module.clone(),title:title.clone(),dir:path.to_string_lossy().into_owned()},
            _ => Location::Fs(path.clone()),
        }};
        entry.parent().map_or(SearchAction::None, |(dir, name)| SearchAction::GoTo(dir, name, new_tab))
    }

    fn cancel(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Locates Everything's command-line client, which its installer does not
/// include: people put the downloaded es.exe in PATH or beside a program.
fn find_es() -> Option<PathBuf> {
    let from_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("es.exe")).find(|f| f.is_file()));
    from_path
        .or_else(|| std::env::current_exe().ok()?.parent().map(|d| d.join("es.exe")).filter(|f| f.is_file()))
        .or_else(|| {
            ["C:\\Program Files\\Everything\\es.exe", "C:\\Program Files (x86)\\Everything\\es.exe", "C:\\Program Files\\Everything 1.5a\\es.exe"]
                .iter()
                .map(PathBuf::from)
                .find(|f| f.is_file())
        })
}

/// A folder as es.exe reads it. Its parser does not treat a backslash as an
/// escape, but one before the closing quote breaks if es.ini asks for Windows
/// argument rules, so none is left there. es.exe adds the final backslash itself.
fn es_path_arg(root: &Path) -> String {
    let path = root.to_string_lossy();
    let path = path.trim_end_matches(['\\', '/']);
    if path.ends_with(':') {
        format!("{path}\\")
    } else {
        format!("\"{path}\"")
    }
}

/// The es.exe command line, written as raw text because es.exe has parsing
/// rules of its own. Two details matter:
/// - `-cp 65001` makes it print UTF-8. Otherwise it uses the console's code
///   page and names like åäö arrive damaged (`-utf8-bom` only adds a BOM).
/// - `-s*` hands the rest of the line to Everything untouched. Passed as a
///   normal argument, `foo bar` would become the quoted phrase "foo bar", and
///   text starting with `-` would be taken as a switch of es.exe.
fn es_args(root: &Path, q: &Query, search: &str, instance: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["-cp", "65001", "-txt", "-no-header", "-no-double-quote"].map(String::from).into();
    if let Some(name) = instance {
        let name = if name.chars().any(char::is_whitespace) { format!("\"{name}\"") } else { name.to_owned() };
        args.extend(["-instance".to_string(), name]);
    }
    // Applying a limit before local filtering would silently hide matches.
    if q.cap_results() {
        args.extend(["-n".to_string(), ES_MAX_RESULTS.to_string()]);
    }
    if !root.as_os_str().is_empty() {
        args.extend([if q.depth == Some(0) { "-parent" } else { "-path" }.to_string(), es_path_arg(root)]);
    }
    if !q.include_dirs {
        args.push("/a-d".to_string());
    }
    args.extend(["-s*".to_string(), search.trim().to_string()]);
    args
}

/// Runs es.exe once, passes it each printed line and returns its exit code.
fn run_es(es: &Path, args: &[String], cancel: &AtomicBool, on_line: &mut impl FnMut(&str)) -> Result<i32, String> {
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(es);
    for arg in args {
        cmd.raw_arg(arg);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", es.display()))?;
    let stdout = child.stdout.take().unwrap();
    let child = Mutex::new(child);
    let finished = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // es.exe prints nothing until Everything answers, so a blocking read
        // can't notice Cancel: a watcher ends the process, which ends the read.
        scope.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.lock().unwrap().kill();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut first = true;
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            // A BOM only comes from a setting saved in es.ini.
            let bytes = if first { line.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&line) } else { &line };
            let text = String::from_utf8_lossy(bytes);
            let text = text.trim_end_matches(['\r', '\n']);
            if !text.is_empty() {
                on_line(text);
            }
            line.clear();
            first = false;
        }
        finished.store(true, Ordering::Relaxed);
    });
    let status = child.into_inner().unwrap().wait().map_err(|e| format!("es.exe failed: {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

/// Name search through Everything; results stream in as es.exe prints them.
fn run_everything(es: &Path, roots: &[PathBuf], q: &Query, search: &str, matcher: Option<&TextMatcher>, cancel: &AtomicBool, scanned: &AtomicU64, emit: &mut impl FnMut(Vec<PathBuf>)) -> Result<(), String> {
    const ES_UNKNOWN_SWITCH: i32 = 6;
    const ES_NO_EVERYTHING: i32 = 8;
    const ES_NO_RESULTS: i32 = 9; // only with -no-result-error saved in es.ini
    let mut batch = Vec::new();
    let mut last_emit = std::time::Instant::now();
    let mut result = Ok(());
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        let mut on_line = |text: &str| {
            scanned.fetch_add(1, Ordering::Relaxed);
            let p = PathBuf::from(text);
            if !q.everything_global && let Some(max) = q.depth.filter(|max| *max > 0) {
                let mut path = p.components();
                if !root.components().all(|part| path.next().is_some_and(|value| {
                    value.as_os_str().eq_ignore_ascii_case(part.as_os_str())
                })) || path.next().is_none() || path.count() > max {
                    return;
                }
            }
            if q.limits != Limits::default() && !p.metadata().is_ok_and(|meta| q.limits.matches(&meta)) {
                return;
            }
            if let Some(m) = matcher && !m.accepts(&p, q.exclude_text, cancel) {
                return;
            }
            if roots.len() > 1 && !seen.insert(p.clone()) { return; }
            batch.push(p);
            if batch.len() >= 200 || last_emit.elapsed().as_millis() > 200 {
                emit(std::mem::take(&mut batch));
                last_emit = std::time::Instant::now();
            }
        };
        let instance = q.everything_instance.as_deref();
        let mut code = run_es(es, &es_args(root, q, search, instance), cancel, &mut on_line)?;
        // Everything 1.5 alpha runs as an instance of its own.
        if code == ES_NO_EVERYTHING && instance.is_none() && !cancel.load(Ordering::Relaxed) {
            code = run_es(es, &es_args(root, q, search, Some("1.5a")), cancel, &mut on_line)?;
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match code {
            0 | ES_NO_RESULTS => {}
            ES_NO_EVERYTHING => result = Err("Everything is not running.".to_string()),
            ES_UNKNOWN_SWITCH => result = Err("This es.exe is too old: version 1.1.0.35 or newer is needed (voidtools.com/downloads).".to_string()),
            other => result = Err(format!("es.exe failed with error {other}.")),
        }
        if result.is_err() {
            break;
        }
    }
    if !batch.is_empty() {
        emit(batch);
    }
    result
}

impl Query {
    fn text_matcher(&self) -> Result<Option<TextMatcher>, String> {
        let Some(text) = &self.text else { return Ok(None); };
        let result = if self.hex_text {
            TextMatcher::hex(text, self.case_sensitive)
        } else if self.encodings != 0 && !self.regex && !self.whole_words {
            TextMatcher::encoded(text, self.case_sensitive, self.encodings)
        } else {
            TextMatcher::new(text, self.case_sensitive, self.regex, self.whole_words)
                .map_err(|error| format!("Invalid regular expression: {error}"))
        };
        result.map(Some)
    }

    fn cap_results(&self) -> bool {
        !self.uncapped_everything && self.text.is_none() && self.limits == Limits::default()
            && (self.everything_global || self.depth.is_none_or(|depth| depth == 0))
    }

    fn accepts(&self, path: &Path, meta: &std::fs::Metadata, matcher: Option<&TextMatcher>, cancel: &AtomicBool) -> bool {
        if meta.is_dir() && (!self.include_dirs || matcher.is_some()) {
            return false;
        }
        let Some(name) = path.file_name() else { return false };
        let name = name.to_string_lossy();
        self.matches_name(&name, meta.is_dir()) && self.limits.matches(meta) && matcher.is_none_or(|m| m.accepts(path, self.exclude_text, cancel))
    }

    fn matches_name(&self, name: &str, is_dir: bool) -> bool {
        match &self.name_regex {
            Some(regex) => regex.is_match(name).unwrap_or(false),
            None => self.mask.matches(name, is_dir),
        }
    }
}

/// Finds files and reports them in batches: by walking the roots, or through
/// Everything if the query asks for it. An error is for the user to read.
pub fn run_search(roots: &[PathBuf], q: &Query, cancel: &AtomicBool, scanned: &AtomicU64, emit: impl FnMut(Vec<PathBuf>)) -> Result<(), String> {
    walk_search(roots, q, cancel, scanned, false, |_| {}, emit)
}

pub(crate) fn everything_folders(
    root: &Path, instance: &str, visibility: ListOptions, cancel: &AtomicBool,
) -> Result<Vec<PathBuf>, String> {
    let instance = instance.trim();
    if instance.contains(['"', '\r', '\n', '\0']) {
        return Err("Enter a valid Everything instance name.".into());
    }
    let mut pattern = String::from("folder: !attrib:0x400");
    if !visibility.show_hidden { pattern.push_str(" !attrib:h"); }
    if !visibility.show_system { pattern.push_str(" !attrib:s"); }
    let query = Query {
        everything: Some(pattern),
        everything_instance: (!instance.is_empty()).then(|| instance.to_owned()),
        uncapped_everything: true,
        include_dirs: true,
        ..Default::default()
    };
    let mut folders = Vec::new();
    run_search(&[root.to_owned()], &query, cancel, &AtomicU64::default(), |batch| folders.extend(batch))?;
    Ok(folders)
}

fn walk_search(roots: &[PathBuf], q: &Query, cancel: &AtomicBool, scanned: &AtomicU64,
    office: bool, mut archive_candidate: impl FnMut(&Path), mut emit: impl FnMut(Vec<PathBuf>),
) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    let matcher = q.text_matcher()?;
    let rules = content_filter::compile(q.content.clone())?;
    let content = ContentMatcher::new(&rules).map_err(|error| error.to_string())?;
    let office_matcher = if office {
        let mut adjusted = q.clone();
        adjusted.encodings = 0;
        adjusted.text_matcher()?
    } else {
        None
    };
    if let Some(search) = &q.everything {
        let global = [PathBuf::new()];
        let roots = if q.everything_global { &global[..] } else { roots };
        if let Some(root) = roots.iter().find(|p| !p.as_os_str().is_empty() && !p.is_dir()) {
            return Err(format!("Invalid search folder: {}", root.display()));
        }
        let es = find_es().ok_or("Everything's es.exe was not found: put it in PATH or next to MCommander (voidtools.com/downloads).")?;
        return run_everything(&es, roots, q, search, matcher.as_ref(), cancel, scanned, &mut emit);
    }
    enum Visit {
        Enter {
            path: PathBuf,
            depth: usize,
            link: bool,
        },
        Leave(directory::Identity),
    }
    let mut batch = Vec::new();
    let mut last_emit = std::time::Instant::now();
    let mut stack = Vec::new();
    let mut ancestors = std::collections::HashSet::new();
    let mut root_error = None;
    let mut report = |path: PathBuf| {
        batch.push(path);
        if batch.len() >= 200 || last_emit.elapsed().as_millis() > 200 {
            emit(std::mem::take(&mut batch));
            last_emit = std::time::Instant::now();
        }
    };
    let match_path = |path: &Path, meta: &std::fs::Metadata| {
        let ordinary = if let Some(office) = &office_matcher && meta.is_file() && archive_files::is_office_document(path) {
            q.accepts(path, meta, None, cancel)
                && archive_files::office_matches(path, office, cancel).is_ok_and(|found| found != q.exclude_text)
        } else {
            q.accepts(path, meta, matcher.as_ref(), cancel)
        };
        ordinary && content.matches(&rules, q.content_any, path, meta, cancel).unwrap_or(false)
    };
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if q.selection {
            let meta = match root.symlink_metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    root_error.get_or_insert_with(|| format!("{}: {e}", root.display()));
                    continue;
                }
            };
            if !meta.is_dir() && !directory::is_directory_link(&meta) {
                scanned.fetch_add(1, Ordering::Relaxed);
                if meta.is_file() && meta.file_attributes() & crate::format::ATTR_REPARSE == 0 {
                    archive_candidate(root);
                }
                if match_path(root, &meta) {
                    report(root.clone());
                }
                continue;
            }
        }
        stack.push(Visit::Enter {
            path: root.clone(),
            depth: 0,
            link: false,
        });
    }
    while let Some(visit) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let (dir, depth, link) = match visit {
            Visit::Enter { path, depth, link } => (path, depth, link),
            Visit::Leave(id) => {
                ancestors.remove(&id);
                continue;
            }
        };
        let identity = directory::Identity::read(&dir);
        // Only ancestors matter. A sibling link can expose the same directory under a different path.
        if identity.as_ref().is_some_and(|id| ancestors.contains(id))
            || link && identity.is_none()
        {
            continue;
        }
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                if depth == 0 {
                    root_error.get_or_insert_with(|| format!("{}: {e}", dir.display()));
                }
                continue;
            }
        };
        if let Some(id) = identity {
            ancestors.insert(id.clone());
            stack.push(Visit::Leave(id));
        }
        for e in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(meta) = e.metadata() else { continue };
            scanned.fetch_add(1, Ordering::Relaxed);
            let attrs = meta.file_attributes();
            if !q.include_hidden && attrs & (crate::format::ATTR_HIDDEN | crate::format::ATTR_SYSTEM) != 0 {
                continue;
            }
            let path = e.path();
            let link = directory::is_directory_link(&meta);
            let meta = if link {
                match path.metadata() {
                    Ok(target) if target.is_dir() => target,
                    _ => continue,
                }
            } else {
                meta
            };
            if meta.is_dir() && q.depth.is_none_or(|limit| depth < limit) {
                stack.push(Visit::Enter {
                    path: path.clone(),
                    depth: depth + 1,
                    link,
                });
            }
            if meta.is_file() && attrs & crate::format::ATTR_REPARSE == 0 {
                archive_candidate(&path);
            }
            if match_path(&path, &meta) {
                report(path);
            }
        }
    }
    if !batch.is_empty() {
        emit(batch);
    }
    root_error.map_or(Ok(()), Err)
}

#[derive(Debug)]
pub enum TextMatcher {
    Bytes { needles: Vec<Vec<u8>>, case_sensitive: bool },
    Regex(regex::bytes::Regex),
    Compatible(fancy_regex::Regex),
    Decoded(regex::Regex, usize),
    Pattern(regex::bytes::Regex, usize),
}

impl TextMatcher {
    fn hex(input: &str, case_sensitive: bool) -> Result<Self, String> {
        let bytes = crate::viewer::hex_pattern(input)?;
        let mut pattern = String::new();
        for &byte in &bytes {
            if !case_sensitive && byte.is_ascii_lowercase() {
                pattern.push_str(&format!("[\\x{byte:02x}\\x{:02x}]", byte.to_ascii_uppercase()));
            } else {
                pattern.push_str(&format!("\\x{byte:02x}"));
            }
        }
        Self::byte_pattern(&pattern, bytes.len())
    }

    fn encoded(input: &str, case_sensitive: bool, encodings: u8) -> Result<Self, String> {
        use std::fmt::Write as _;
        let mut alternatives = Vec::new();
        let mut overlap = 0;
        // UTF-16 can be stored in either byte order.
        for (flag, encoding) in [(1, 0), (2, 1), (4, 2), (8, 3), (8, 4)] {
            if encodings & flag == 0 { continue; }
            let mut pattern = String::new();
            let mut length = 0usize;
            let mut all_representable = true;
            for ch in input.chars() {
                let mut encoded = Vec::new();
                let original = ch.to_string();
                let lower = ch.to_lowercase().collect::<String>();
                let upper = ch.to_uppercase().collect::<String>();
                for value in [&original, &lower, &upper].into_iter().take(if case_sensitive { 1 } else { 3 }) {
                    if let Some(bytes) = encode_needle(value, encoding) && !encoded.contains(&bytes) {
                        encoded.push(bytes);
                    }
                }
                if encoded.is_empty() {
                    all_representable = false;
                    break;
                }
                length += encoded.iter().map(Vec::len).max().unwrap_or(0);
                if encoded.len() > 1 { pattern.push_str("(?:"); }
                for (i, bytes) in encoded.iter().enumerate() {
                    if i > 0 { pattern.push('|'); }
                    for byte in bytes { write!(pattern, "\\x{byte:02x}").unwrap(); }
                }
                if encoded.len() > 1 { pattern.push(')'); }
            }
            if all_representable {
                alternatives.push(pattern);
                overlap = overlap.max(length);
            }
        }
        if alternatives.is_empty() {
            return Err("The search text cannot be represented in the selected code pages.".into());
        }
        Self::byte_pattern(&alternatives.join("|"), overlap)
    }

    fn byte_pattern(pattern: &str, overlap: usize) -> Result<Self, String> {
        regex::bytes::RegexBuilder::new(pattern).unicode(false).build().map(|re| Self::Pattern(re, overlap))
            .map_err(|error| format!("Invalid byte search: {error}"))
    }

    pub fn new(text: &str, case_sensitive: bool, regex: bool, whole_words: bool) -> Result<TextMatcher, String> {
        if regex {
            let pattern = crate::tc_regex::pattern(text);
            return match regex::bytes::RegexBuilder::new(&pattern).case_insensitive(!case_sensitive).build() {
                Ok(regex) => Ok(Self::Regex(regex)),
                Err(_) => crate::tc_regex::build(text, case_sensitive).map(Self::Compatible),
            };
        }
        if whole_words || (!case_sensitive && !text.is_ascii()) {
            let mut pattern = regex::escape(text);
            if whole_words {
                pattern = format!(r"\b{pattern}\b");
            }
            let re = regex::RegexBuilder::new(&pattern).case_insensitive(!case_sensitive).build().map_err(|e| e.to_string())?;
            return Ok(Self::Decoded(re, text.len() * 4 + 8));
        }
        let norm = |s: &str| if case_sensitive { s.to_string() } else { s.to_lowercase() };
        let t = norm(text);
        let utf8 = t.as_bytes().to_vec();
        let utf16: Vec<u8> = t.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let (ansi, _, unmappable) = encoding_rs::WINDOWS_1252.encode(&t);
        let mut needles = vec![utf8, utf16];
        if !unmappable && ansi.as_ref() != needles[0].as_slice() {
            needles.push(ansi.into_owned());
        }
        Ok(TextMatcher::Bytes { needles, case_sensitive })
    }

    fn accepts(&self, path: &Path, exclude: bool, cancel: &AtomicBool) -> bool {
        // An unreadable or cancelled file is never a successful negative match.
        self.file_contains(path, cancel).is_ok_and(|found| found != exclude)
    }

    fn file_contains(&self, path: &Path, cancel: &AtomicBool) -> std::io::Result<bool> {
        self.reader_contains(&mut std::fs::File::open(path)?, cancel)
    }

    fn reader_contains(&self, mut f: &mut dyn Read, cancel: &AtomicBool) -> std::io::Result<bool> {
        if let Self::Decoded(re, overlap) = self {
            return contains_decoded(&mut f, re, *overlap, cancel);
        }
        if let Self::Compatible(re) = self {
            return contains_compatible(&mut f, re, cancel);
        }
        let overlap = match self {
            Self::Bytes { needles, .. } => needles.iter().map(Vec::len).max().unwrap_or(0),
            Self::Pattern(_, overlap) => *overlap,
            _ => 1024,
        };
        let mut buf = vec![0u8; 1 << 20];
        let mut carry: Vec<u8> = Vec::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let n = f.read(&mut buf)?;
            if n == 0 { return Ok(false); }
            let mut chunk = std::mem::take(&mut carry);
            chunk.extend_from_slice(&buf[..n]);
            if self.matches(&chunk) {
                return Ok(true);
            }
            let keep = chunk.len().min(overlap);
            carry = chunk[chunk.len() - keep..].to_vec();
        }
    }

    fn matches(&self, data: &[u8]) -> bool {
        match self {
            TextMatcher::Decoded(..) | TextMatcher::Compatible(_) => unreachable!("decoded text uses a separate stream"),
            TextMatcher::Regex(re) | TextMatcher::Pattern(re, _) => re.is_match(data),
            TextMatcher::Bytes { needles, case_sensitive } => {
                let lowered;
                let hay: &[u8] = if *case_sensitive {
                    data
                } else {
                    lowered = data.to_ascii_lowercase();
                    &lowered
                };
                needles.iter().any(|n| !n.is_empty() && hay.windows(n.len()).any(|w| w == n.as_slice()))
            }
        }
    }
}

fn contains_compatible(file: &mut dyn Read, regex: &fancy_regex::Regex, cancel: &AtomicBool) -> std::io::Result<bool> {
    use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
    const LINE_LIMIT: usize = 1024 * 1024;
    let mut buffer = vec![0; 64 * 1024];
    let mut text = String::new();
    let mut decoder = None;
    loop {
        if cancel.load(Ordering::Relaxed) { return Err(std::io::ErrorKind::Interrupted.into()); }
        let n = file.read(&mut buffer)?;
        let bytes = &buffer[..n];
        let decoder = decoder.get_or_insert_with(|| {
            let encoding = Encoding::for_bom(bytes).map(|(encoding, _)| encoding).unwrap_or_else(|| {
                if std::str::from_utf8(bytes).is_err_and(|error| error.error_len().is_some()) { WINDOWS_1252 } else { UTF_8 }
            });
            encoding.new_decoder_with_bom_removal()
        });
        text.reserve(decoder.max_utf8_buffer_length(n).unwrap());
        let (_, used, _) = decoder.decode_to_string(bytes, &mut text, n == 0);
        debug_assert_eq!(used, n);
        let end = if n == 0 { text.len() } else { text.rfind('\n').map_or(0, |index| index + 1) };
        for line in text[..end].split_terminator(['\r', '\n']) {
            if cancel.load(Ordering::Relaxed) { return Err(std::io::ErrorKind::Interrupted.into()); }
            if regex.is_match(line).map_err(std::io::Error::other)? { return Ok(true); }
        }
        if n == 0 { return Ok(false); }
        text.drain(..end);
        if text.len() > LINE_LIMIT { return Err(std::io::Error::other("Line is too long for a backtracking search")); }
    }
}

fn encode_needle(text: &str, encoding: u8) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{GetACP, GetOEMCP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
    match encoding {
        2 => return Some(text.as_bytes().to_vec()),
        3 => return Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        4 => return Some(text.encode_utf16().flat_map(u16::to_be_bytes).collect()),
        _ => {}
    }
    let cp = unsafe { if encoding == 0 { GetACP() } else { GetOEMCP() } };
    if cp == 65001 { return Some(text.as_bytes().to_vec()); }
    let wide: Vec<_> = text.encode_utf16().collect();
    let mut buffer = vec![0; wide.len() * 4];
    let mut replaced = windows::core::BOOL(0);
    let count = unsafe { WideCharToMultiByte(cp, WC_NO_BEST_FIT_CHARS, &wide, Some(&mut buffer), windows::core::PCSTR::null(), Some(&mut replaced)) };
    if count <= 0 || replaced.as_bool() { return None; }
    buffer.truncate(count as usize);
    Some(buffer)
}

/// Retain both word boundaries when a match crosses a read or a UTF-16 code unit.
fn contains_decoded(file: &mut impl Read, re: &regex::Regex, overlap: usize, cancel: &AtomicBool) -> std::io::Result<bool> {
    use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
    let mut buffer = vec![0; 64 * 1024];
    let mut text = String::new();
    let mut decoder = None;
    let mut trimmed = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut buffer)?;
        let bytes = &buffer[..n];
        let decoder = decoder.get_or_insert_with(|| {
            let encoding = Encoding::for_bom(bytes).map(|(enc, _)| enc).unwrap_or_else(|| {
                if std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_some()) { WINDOWS_1252 } else { UTF_8 }
            });
            encoding.new_decoder_with_bom_removal()
        });
        text.reserve(decoder.max_utf8_buffer_length(n).unwrap());
        let (_, used, _) = decoder.decode_to_string(bytes, &mut text, n == 0);
        debug_assert_eq!(used, n);
        // The end of a chunk is not necessarily the end of a word.
        if re.find_iter(&text).any(|m| (!trimmed || m.start() > 0) && (n == 0 || m.end() < text.len())) {
            return Ok(true);
        }
        if n == 0 {
            return Ok(false);
        }
        if text.len() > overlap {
            let cut = text.floor_char_boundary(text.len() - overlap);
            text.drain(..cut);
            trimmed |= cut != 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_a_saved_unicode_wdx_field_in_the_requested_directory() {
        use crate::plugins::{Kind, Plugin, content::{Comparison, Predicate, Reference}, tests::build_fixture};
        use criteria::ContentRule;
        let bin = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Имя файла.txt");
        std::fs::write(&file, "").unwrap();
        std::fs::write(dir.path().join("other.bin"), "").unwrap();
        let plugin = Plugin::new(build_fixture(bin.path()), Kind::Content, true);
        let criteria = Criteria { pattern: "*.txt".into(), content_rules: vec![
            ContentRule { field: "[=fixture.Label.long]".into(), op: Comparison::Contains, value: "пример".into() },
            ContentRule { field: "[=fixture.Label.long]".into(), op: Comparison::Regex, value: "^never matches$".into() },
        ], ..Default::default() };
        let preset = Preset { name: "WDX".into(), criteria, start: None };
        let mut ini = crate::ini::Ini::default();
        preset.write(&mut ini, 0);
        assert_eq!(Preset::read(&ini), [preset.clone()]);
        let criteria = preset.criteria;
        let mut query = criteria.query().unwrap();
        query.content = criteria.active_content_rules().map(|rule| Predicate {
            plugin: Some(plugin.clone()), field: Reference::parse(&rule.field).unwrap(), op: rule.op, value: rule.value.clone(),
        }).collect();
        let find = |query: &Query| {
            let mut hits = Vec::new();
            run_search(&[dir.path().to_owned()], query, &AtomicBool::new(false), &AtomicU64::new(0), |batch| hits.extend(batch)).unwrap();
            hits
        };
        assert!(find(&query).is_empty());
        query.content_any = true;
        assert_eq!(find(&query), [file]);

        let mut legacy = crate::ini::Ini::default();
        legacy.set("FindPreset0", "Name", "Legacy");
        legacy.set("FindPreset0", "WdxField", "[=fixture.Label.long]");
        legacy.set("FindPreset0", "WdxCompare", 2);
        legacy.set("FindPreset0", "WdxValue", "пример");
        assert_eq!(Preset::read(&legacy)[0].criteria.content_rules, criteria.content_rules[..1]);
    }

    fn results_frame(search: &mut SearchWindow, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(780.0, 620.0));
        search_frame(search, ctx, screen, events)
    }

    #[test]
    fn search_mixes_builtin_and_wdx_fields_and_validates_units() {
        use crate::plugins::{Kind, Plugin, content::Comparison, tests::build_fixture};
        use criteria::ContentRule;
        let bin = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("отчет.txt");
        std::fs::write(&file, vec![0; 1536]).unwrap();
        std::fs::write(dir.path().join("short.txt"), b"short").unwrap();
        let mut search = SearchWindow::new(Location::fs(dir.path()), Vec::new(), Palette::light());
        search.plugins.push(Plugin::new(build_fixture(bin.path()), Kind::Content, true));
        search.criteria.content_rules = vec![
            ContentRule { field: "[=tc.size.kbytes]".into(), op: Comparison::GreaterEqual, value: "1.5".into() },
            ContentRule { field: "[=fixture.Label.long]".into(), op: Comparison::Contains, value: "пример".into() },
        ];
        let ctx = egui::Context::default();
        search.launch_search(&ctx);
        let start = std::time::Instant::now();
        while search.running.is_some() {
            search.poll();
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "{}", search.status);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(search.results, [file]);
        search.criteria.content_rules[0].field = "[=tc.size.unknown]".into();
        search.launch_search(&ctx);
        assert!(search.running.is_none());
        assert!(search.status.contains("field or unit"), "{}", search.status);
    }

    fn search_frame(search: &mut SearchWindow, ctx: &egui::Context, screen: egui::Rect, events: Vec<egui::Event>) -> egui::FullOutput {
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| search.ui(ui));
        frame.textures_delta.clear();
        frame
    }

    #[test]
    fn find_files_selects_the_entire_pattern_on_open_and_reopen() {
        let ctx = egui::Context::default();
        let location = Location::fs(r"C:\");
        let config = crate::config::Config {
            search_history: vec!["файл 📄.txt".into()], ..Default::default()
        };
        let handle = SearchHandle::new(location.clone(), Vec::new(), &config, &Palette::light());
        let edit = |window: &mut SearchWindow, text: &str| {
            results_frame(window, &ctx, vec![egui::Event::Text(text.into())]);
        };
        {
            let mut window = handle.state.lock().unwrap();
            results_frame(&mut window, &ctx, Vec::new());
            edit(&mut window, "новый");
            assert_eq!(window.criteria.pattern, "новый");
            edit(&mut window, ".txt");
            assert_eq!(window.criteria.pattern, "новый.txt");
        }
        handle.hide(&ctx);
        handle.reveal(&ctx, location, Vec::new());
        let mut window = handle.state.lock().unwrap();
        results_frame(&mut window, &ctx, Vec::new());
        edit(&mut window, "*.md");
        assert_eq!(window.criteria.pattern, "*.md");
    }

    fn scroll_rect(frame: &egui::FullOutput, color: egui::Color32) -> Option<egui::Rect> {
        frame.shapes.iter().filter_map(|clipped| match &clipped.shape {
            egui::Shape::Rect(shape) if shape.fill == color
                && shape.rect.width() <= crate::ui::COMPACT_SCROLL_W && shape.rect.right() > 750.0 =>
            {
                Some(shape.rect.intersect(clipped.clip_rect))
            }
            _ => None,
        }).filter(|rect| rect.is_positive()).max_by(|a, b| a.height().total_cmp(&b.height()))
    }

    fn search_with_results(pal: &Palette) -> (SearchWindow, egui::Context) {
        let ctx = egui::Context::default();
        ctx.set_visuals(pal.visuals());
        crate::app::setup_font_style(&ctx, 14.0);
        let mut search = SearchWindow::new(Location::fs(r"C:\results"), Vec::new(), pal.clone());
        search.focus_pattern = None;
        let long_path = "long-folder\\".repeat(16);
        search.results = (0..262).map(|i| PathBuf::from(format!(r"C:\{long_path}{i}.txt"))).collect();
        // Prime the viewport before sending pointer events.
        results_frame(&mut search, &ctx, vec![]);
        (search, ctx)
    }

    #[test]
    fn search_tabs_save_and_restore_filters_in_a_short_window() {
        for pal in [Palette::light(), Palette::dark()] {
            let (mut search, ctx) = search_with_results(&pal);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 360.0));
            let frame = |search: &mut SearchWindow, events| search_frame(search, &ctx, screen, events);
            let click = |search: &mut SearchWindow, label: &str| {
                let output = frame(search, vec![]);
                let pos = output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        let center = t.pos + t.galley.size() * 0.5;
                        s.clip_rect.contains(center).then_some(center)
                    }
                    _ => None,
                }).unwrap_or_else(|| panic!("Missing or clipped: {label}"));
                assert!(screen.contains(pos));
                for pressed in [true, false] {
                    frame(search, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
                    }]);
                }
            };
            click(&mut search, "Advanced");
            click(&mut search, "Last 7 days");
            assert!(search.criteria.advanced.active());
            let saved = search.criteria.clone();
            click(&mut search, "Load/Save");
            search.preset_name = "Recent".into();
            search.start = ">".into();
            click(&mut search, "Save");
            assert!(matches!(search.actions.pop(), Some(SearchAction::PresetsChanged(p)) if p.len() == 1));
            search.criteria = Criteria::default();
            search.start = r"C:\new".into();
            click(&mut search, "Load");
            assert_eq!(search.criteria, saved);
            assert_eq!(search.start, r"C:\new");
            assert!(search.page == Page::General);
            click(&mut search, "Load/Save");
            click(&mut search, "Delete");
            assert!(matches!(search.actions.pop(), Some(SearchAction::PresetsChanged(p)) if p.is_empty()));
        }
    }

    #[test]
    fn overflowing_search_results_use_the_shared_scrollbar_in_both_themes() {
        for pal in [Palette::light(), Palette::dark()] {
            let (mut search, ctx) = search_with_results(&pal);
            let idle = results_frame(&mut search, &ctx, vec![]);
            let track = scroll_rect(&idle, pal.scrollbar_track).unwrap();
            let thin = scroll_rect(&idle, pal.scrollbar_thumb).unwrap();
            assert!(thin.is_positive());

            let hover = results_frame(&mut search, &ctx, vec![egui::Event::PointerMoved(track.center())]);
            assert!(scroll_rect(&hover, pal.text_dim).unwrap().width() > thin.width());
            let arrows = hover.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Path(path)
                if path.fill == pal.text_dim && track.contains(path.visual_bounding_rect().center()))).count();
            let arrow_bounds: Vec<_> = hover.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Path(path) if path.fill == pal.text_dim => Some((path.visual_bounding_rect(), s.clip_rect)),
                _ => None,
            }).collect();
            assert_eq!(arrows, 2, "track {track:?}, arrows {arrow_bounds:?}");

            search.results.truncate(1);
            let short = results_frame(&mut search, &ctx, vec![]);
            assert!(scroll_rect(&short, pal.scrollbar_track).is_none());
        }
    }

    #[test]
    fn search_scrollbar_and_wheel_move_results_without_changing_selection() {
        use egui::{Event, Modifiers, PointerButton, vec2};

        let pal = Palette::light();
        let (mut search, ctx) = search_with_results(&pal);
        let frame = results_frame(&mut search, &ctx, vec![]);
        let track = scroll_rect(&frame, pal.scrollbar_track).unwrap();
        let forward = track.center_bottom() - vec2(0.0, crate::ui::COMPACT_SCROLL_W / 2.0);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        results_frame(&mut search, &ctx, vec![Event::PointerMoved(forward), button(forward, true)]);
        results_frame(&mut search, &ctx, vec![button(forward, false)]);
        assert_eq!(search.first_result, 1);

        let frame = results_frame(&mut search, &ctx, vec![Event::PointerMoved(track.center() - vec2(25.0, 0.0)), Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -1.0), phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE,
        }]);
        assert_eq!(search.first_result, 4);
        let thumb = scroll_rect(&frame, pal.scrollbar_thumb).unwrap().center();
        results_frame(&mut search, &ctx, vec![Event::PointerMoved(thumb), button(thumb, true)]);
        results_frame(&mut search, &ctx, vec![Event::PointerMoved(forward)]);
        let end = results_frame(&mut search, &ctx, vec![button(forward, false)]);
        assert_eq!(search.selected, 0);
        assert!(end.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().ends_with(r"\261.txt"))));

        results_frame(&mut search, &ctx, vec![Event::Key {
            key: Key::ArrowDown, physical_key: Some(Key::ArrowDown), pressed: true, repeat: false, modifiers: Modifiers::NONE,
        }]);
        assert_eq!((search.selected, search.first_result), (1, 1));
        search.criteria.use_everything = true;
        search.criteria.pattern.clear();
        search.launch_search(&ctx);
        assert_eq!(search.first_result, 0);
    }

    #[test]
    fn selected_files_and_directories_honor_depth_and_filename_regex() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let selected = root.join("Выбор 1");
        let sub = selected.join("sub");
        std::fs::create_dir_all(sub.join("deep")).unwrap();
        for path in [root.join("A0.txt"), root.join("A1.txt"), selected.join("A2.txt"),
            sub.join("a3.TXT"), sub.join("copy a3.txt"), sub.join("deep").join("A4.txt")]
        {
            std::fs::write(path, "data").unwrap();
        }
        let roots = [root.join("A1.txt"), selected.clone()];
        let run = |depth| {
            let mut query = Criteria { pattern: r"^a\d\.txt$".into(), name_regex: true, depth, ..Default::default() }.query().unwrap();
            query.selection = true;
            let mut paths = Vec::new();
            run_search(&roots, &query, &AtomicBool::new(false), &AtomicU64::new(0), |b| paths.extend(b)).unwrap();
            paths
        };
        assert_eq!(run(Some(0)), [root.join("A1.txt"), selected.join("A2.txt")]);
        assert_eq!(run(Some(1)), [root.join("A1.txt"), selected.join("A2.txt"), sub.join("a3.TXT")]);
        assert_eq!(run(None).len(), 4);
        assert!(Criteria { pattern: "(".into(), name_regex: true, ..Default::default() }.query().is_err());
    }

    fn make_search_junction(link: &Path, destination: &Path) {
        let output = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(destination)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Cannot create junction {}: {}",
            link.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn filesystem_search_follows_ntfs_junctions_without_looping() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("search");
        let target = dir.path().join("Отдельный каталог");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(target.join("child")).unwrap();
        std::fs::write(root.join("local.txt"), "local").unwrap();
        std::fs::write(target.join("mounted.txt"), "target").unwrap();
        std::fs::write(target.join("child").join("deep.txt"), "target child").unwrap();
        let mounted = root.join("mounted");
        let alias = root.join("second alias");
        for (link, destination) in [
            (mounted.clone(), &target),
            (alias.clone(), &target),
            (target.join("back"), &root),
        ] {
            make_search_junction(&link, destination);
        }

        let run = |roots: &[PathBuf], depth, selection| {
            let mut query = Criteria {
                pattern: "*.txt".into(),
                include_dirs: false,
                depth,
                ..Default::default()
            }
            .query()
            .unwrap();
            query.selection = selection;
            let mut results = Vec::new();
            run_search(roots, &query, &AtomicBool::new(false), &AtomicU64::default(), |batch| {
                results.extend(batch);
            }).unwrap();
            results.sort();
            results
        };
        assert_eq!(run(std::slice::from_ref(&root), Some(0), false), [root.join("local.txt")]);
        let mut shallow = [root.join("local.txt"), mounted.join("mounted.txt"), alias.join("mounted.txt")];
        shallow.sort();
        assert_eq!(run(std::slice::from_ref(&root), Some(1), false), shallow);
        let mut expected = [
            root.join("local.txt"),
            mounted.join("mounted.txt"),
            mounted.join("child").join("deep.txt"),
            alias.join("mounted.txt"),
            alias.join("child").join("deep.txt"),
        ];
        expected.sort();
        assert_eq!(run(std::slice::from_ref(&root), None, false), expected);
        assert_eq!(run(std::slice::from_ref(&mounted), Some(0), true), [mounted.join("mounted.txt")]);
    }

    #[test]
    fn find_files_searches_content_through_a_junction_with_a_broken_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("search");
        let target = dir.path().join("target");
        let missing = dir.path().join("missing");
        for folder in [&root, &target, &missing] {
            std::fs::create_dir(folder).unwrap();
        }
        std::fs::write(target.join("match.txt"), "find this marker").unwrap();
        std::fs::write(target.join("other.txt"), "different content").unwrap();
        let mounted = root.join("mounted");
        make_search_junction(&mounted, &target);
        make_search_junction(&root.join("broken"), &missing);
        std::fs::remove_dir(&missing).unwrap();

        let ctx = egui::Context::default();
        let mut search = SearchWindow::new(Location::fs(&root), Vec::new(), Palette::light());
        search.criteria.pattern = "*.txt".into();
        search.criteria.use_text = true;
        search.criteria.text = "find this marker".into();
        search.launch_search(&ctx);
        assert!(search.running.is_some(), "{}", search.status);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while search.running.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            search.poll();
        }
        assert!(search.running.is_none(), "Search did not finish");
        assert_eq!(search.results, [mounted.join("match.txt")]);
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_NTFS_MOUNT_FILE to an existing file under an NTFS volume mounted in a folder"]
    fn filesystem_search_finds_a_file_on_a_mounted_ntfs_volume() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows::Win32::Storage::FileSystem::{
            GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
        };
        use windows::core::PCWSTR;

        fn volume_root(path: &Path) -> PathBuf {
            let path = crate::win::wide_path(path);
            let mut root = vec![0; 32_768];
            unsafe { GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut root).unwrap(); }
            let length = root.iter().position(|&word| word == 0).unwrap();
            PathBuf::from(OsString::from_wide(&root[..length]))
        }

        fn volume_guid(root: &Path) -> [u16; 50] {
            let root = crate::win::wide_path(root);
            let mut guid = [0; 50];
            unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut guid).unwrap(); }
            guid
        }

        let file = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_MOUNT_FILE")
            .expect("Set MCOMMANDER_TEST_NTFS_MOUNT_FILE to a file on a mounted NTFS volume"));
        assert!(file.is_absolute() && file.is_file(), "The fixture must be an existing absolute file path");
        let mount = volume_root(&file);
        let root = mount.parent().expect("The volume must be mounted in a folder");
        assert_ne!(volume_guid(&mount), volume_guid(&volume_root(root)));
        let mount_path = crate::win::wide_path(&mount);
        let mut filesystem = [0; 16];
        unsafe {
            GetVolumeInformationW(PCWSTR(mount_path.as_ptr()), None, None, None, None, Some(&mut filesystem)).unwrap();
        }
        assert!(filesystem.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0]));
        let relative = file.strip_prefix(&mount).expect("Pass the file's path through the mount folder");
        let depth = relative.components().count();
        let file_name = file.file_name().unwrap().to_string_lossy();
        let criteria = Criteria {
            pattern: format!("^{}$", regex::escape(&file_name)),
            name_regex: true,
            include_dirs: false,
            include_hidden: true,
            ..Default::default()
        };
        let from_parent = |depth| {
            let mut query = criteria.query().unwrap();
            query.depth = Some(depth);
            let mut found = false;
            run_search(&[root.to_owned()], &query, &AtomicBool::new(false), &AtomicU64::default(), |batch| {
                found |= batch.contains(&file);
            }).unwrap();
            found
        };
        assert!(from_parent(depth), "Search should return the path through the mount folder");
        assert!(!from_parent(depth - 1), "The depth limit should also apply across volumes");
    }

    #[test]
    fn missing_search_root_reports_the_error_and_keeps_other_results() {
        let dir = tempfile::tempdir().unwrap();
        let hit = dir.path().join("file.txt");
        std::fs::write(&hit, "content").unwrap();
        let roots = [dir.path().to_owned(), dir.path().join("missing")];
        let mut paths = Vec::new();
        let query = Criteria::default().query().unwrap();
        let result = run_search(&roots, &query, &AtomicBool::new(false), &AtomicU64::new(0), |b| paths.extend(b));
        assert!(result.unwrap_err().contains("missing"));
        assert_eq!(paths, [hit]);
    }

    #[test]
    fn duplicate_group_marking_keeps_the_first_file_of_each_group() {
        let mut window = SearchWindow::new(Location::fs("C:\\"), vec![], Palette::light());
        window.results = ["first", "second", "third", "fourth", "fifth"].map(PathBuf::from).to_vec();
        window.duplicate_groups = vec![0..2, 2..5];
        assert_eq!(window.duplicate_marks(), ["second", "fourth", "fifth"].map(PathBuf::from));
    }

    #[test]
    fn advanced_search_combines_age_attributes_and_binary_or_explicit_encoding() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = temp.path().join("archive.bin");
        let mut data = b"xxPK\x01\x02".to_vec();
        data.extend("ПрИвЕт".encode_utf16().flat_map(u16::to_be_bytes));
        std::fs::write(&fixture, data).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&fixture).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400)).unwrap();
        drop(file);
        let cancel = AtomicBool::new(false);
        let mut criteria = Criteria { pattern: "*.bin".into(), use_text: true, text: "\"pk\"0102".into(), hex_text: true, ..Default::default() };
        criteria.advanced.min_age = "7".into();
        criteria.advanced.max_age = "10".into();
        criteria.advanced.exclude_attrs = crate::format::ATTR_DIRECTORY;
        criteria.advanced.unit = 1;
        criteria.advanced.max_size = "0.5".into();
        let matches = |criteria: &Criteria| {
            let q = criteria.query().unwrap();
            q.accepts(&fixture, &fixture.metadata().unwrap(), q.text_matcher().unwrap().as_ref(), &cancel)
        };
        assert!(matches(&criteria));
        criteria.hex_text = false;
        criteria.text = "привет".into();
        criteria.encodings = 8;
        assert!(matches(&criteria));
        criteria.encodings = 4;
        assert!(!matches(&criteria));
        criteria.encodings = 8;
        criteria.advanced.min_age = "9".into();
        assert!(!matches(&criteria));
        criteria.advanced.min_age = "7".into();
        criteria.advanced.require_attrs = crate::format::ATTR_HIDDEN;
        assert!(!matches(&criteria));
    }

    #[test]
    fn advanced_limits_are_inclusive_and_applied_after_descending_into_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("child");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("one.bin");
        std::fs::write(&path, [0; 1024]).unwrap();
        std::fs::write(folder.join("small.bin"), [0; 1023]).unwrap();
        std::fs::write(folder.join("large.bin"), [0; 1025]).unwrap();
        let day = chrono::DateTime::<chrono::Local>::from(path.metadata().unwrap().modified().unwrap()).date_naive();
        let advanced = criteria::Advanced {
            min_size: "1".into(), max_size: "1".into(), unit: 1,
            from: day.format("%d.%m.%Y").to_string(), to: day.to_string(), ..Default::default()
        };
        let mut c = Criteria { advanced, ..Default::default() };
        let mut paths = Vec::new();
        let q = c.query().unwrap();
        assert!(!q.include_dirs);
        run_search(&[dir.path().to_owned()], &q, &AtomicBool::new(false), &AtomicU64::new(0), |b| paths.extend(b)).unwrap();
        assert_eq!(paths, std::slice::from_ref(&path));
        c.advanced.read_only = true;
        assert!(!c.query().unwrap().limits.matches(&path.metadata().unwrap()));
        c.advanced.read_only = false;
        c.advanced.to.clear();
        c.advanced.from = day.succ_opt().unwrap().to_string();
        assert!(!c.query().unwrap().limits.matches(&path.metadata().unwrap()));
        c.advanced.to = day.to_string();
        assert!(c.query().is_err());
        c.advanced.from = "2026-02-31".into();
        assert!(c.query().is_err());
        c.advanced.from.clear();
        for invalid in ["-1", "2", "abc", "18446744073709551615"] {
            c.advanced.min_size = invalid.into();
            assert!(c.query().is_err(), "{invalid}");
        }
    }

    #[test]
    fn whole_words_and_negative_search_require_successful_reads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("текст.txt");
        let words = TextMatcher::new("слово", false, false, true).unwrap();
        let literal = TextMatcher::new("сло", false, false, false).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(!words.accepts(&file, true, &cancel));
        for (text, hit) in [("словосочетание", false), ("Это СЛОВО!", true), ("", false)] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(words.accepts(&file, false, &cancel), hit);
            assert_eq!(words.accepts(&file, true, &cancel), !hit);
            assert_eq!(literal.accepts(&file, false, &cancel), !text.is_empty());
            let utf16: Vec<_> = std::iter::once(0xfeff).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
            std::fs::write(&file, utf16).unwrap();
            assert_eq!(words.accepts(&file, false, &cancel), hit);
            assert_eq!(literal.accepts(&file, false, &cancel), !text.is_empty());
        }
        assert!(!words.accepts(&file, true, &AtomicBool::new(true)));
        let word = TextMatcher::new("word", false, false, true).unwrap();
        for (offset, suffix, hit) in [(4, "ing", false), (2, "!", true), (4, "", true)] {
            std::fs::write(&file, format!("{}word{suffix}", " ".repeat(65536 - offset))).unwrap();
            assert_eq!(word.accepts(&file, false, &cancel), hit);
        }
    }

    #[test]
    fn saved_search_round_trips_filters_and_unicode_without_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config { file: dir.path().join("test.ini"), ..Default::default() };
        let criteria = Criteria {
            pattern: r"^лог\d+".into(), name_regex: true, depth: Some(2), include_hidden: true,
            use_text: true, text: " запрос = \"тест\" ".into(), exclude_text: true, whole_words: true,
            advanced: criteria::Advanced { min_size: "12".into(), unit: 2, read_only: true, ..Default::default() },
            ..Default::default()
        };
        cfg.search_presets.push(Preset { name: "Логи".into(), criteria, start: None });
        cfg.save().unwrap();
        assert_eq!(crate::config::Config::load(cfg.file).search_presets, cfg.search_presets);
    }

    #[test]
    fn finds_by_name_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        std::fs::write(d.join("a").join("notes.txt"), "Hello World").unwrap();
        std::fs::write(d.join("a").join("b").join("other.txt"), "nothing here").unwrap();
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("say HELLO".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        std::fs::write(d.join("a").join("b").join("wide.txt"), utf16).unwrap();
        std::fs::write(d.join("readme.md"), "hello").unwrap();

        let run = |q: Query| {
            let mut out = Vec::new();
            run_search(&[d.to_path_buf()], &q, &AtomicBool::new(false), &AtomicU64::new(0), |b| out.extend(b)).unwrap();
            let mut names: Vec<String> = out.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        };
        let base = Query {
            mask: MaskSet::parse_loose("*.txt"),
            text: None,
            case_sensitive: false,
            regex: false,
            include_dirs: false,
            include_hidden: true,
            everything: None,
            ..Default::default()
        };
        assert_eq!(run(base.clone()), ["notes.txt", "other.txt", "wide.txt"]);
        assert_eq!(run(Query { text: Some("hello".into()), ..base.clone() }), ["notes.txt", "wide.txt"]);
        assert_eq!(run(Query { text: Some("Hello".into()), case_sensitive: true, ..base.clone() }), ["notes.txt"]);
        assert_eq!(run(Query { text: Some(r"W\w+d".into()), regex: true, ..base.clone() }), ["notes.txt"]);
        assert_eq!(run(Query { depth: Some(0), mask: MaskSet::parse_loose("read"), ..base.clone() }), ["readme.md"]);
        assert_eq!(run(Query { mask: MaskSet::parse_loose("b"), include_dirs: true, ..base }), ["b"]);
    }

    #[test]
    fn a_bad_regex_is_reported() {
        let q = Query { text: Some("(".into()), regex: true, ..everything_query() };
        let err = run_search(&[], &q, &AtomicBool::new(false), &AtomicU64::new(0), |_| {}).unwrap_err();
        assert!(err.starts_with("Invalid regular expression"), "{err}");
    }

    fn everything_query() -> Query {
        Query {
            mask: MaskSet::parse_loose("*"),
            text: None,
            case_sensitive: false,
            regex: false,
            include_dirs: true,
            include_hidden: false,
            everything: None,
            ..Default::default()
        }
    }

    #[test]
    fn everything_prefixes_override_the_checkbox_and_preserve_scope() {
        let global = Criteria { pattern: "EV:ext:rs case:Foo".into(), name_regex: true, depth: Some(2), ..Default::default() }.query().unwrap();
        assert_eq!(global.everything.as_deref(), Some("ext:rs case:Foo"));
        assert!(global.everything_global && global.name_regex.is_none() && global.cap_results());
        let limited = Criteria { pattern: "ed:ext:rs".into(), depth: Some(2), ..Default::default() }.query().unwrap();
        assert_eq!(limited.everything.as_deref(), Some("ext:rs"));
        assert!(!limited.everything_global && !limited.cap_results());
        assert!(Criteria { pattern: "ed: ".into(), ..Default::default() }.query().is_err());
    }

    #[test]
    fn backtracking_text_search_reads_utf16_and_names_use_capture_references() {
        let matcher = TextMatcher::new(r"(эхо) \1(?=!)", true, true, false).unwrap();
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend("первая строка\r\nэхо эхо!".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(matcher.reader_contains(&mut &bytes[..], &AtomicBool::new(false)).unwrap());
        let query = Criteria { pattern: r"(?i)^(ab)\1\.txt$".into(), name_regex: true, ..Default::default() }.query().unwrap();
        assert!(query.matches_name("abab.txt", false));
        assert!(!query.matches_name("abcd.txt", false));
    }

    #[test]
    fn es_command_line() {
        let q = everything_query();
        let base = ["-cp", "65001", "-txt", "-no-header", "-no-double-quote"];
        let tail = |extra: &[&str]| -> Vec<String> { base.iter().chain(extra).map(|s| s.to_string()).collect() };
        // Everywhere: no folder at all, and the text is passed on as typed.
        assert_eq!(es_args(Path::new(""), &q, "  foo bar  ", None), tail(&["-n", "100000", "-s*", "foo bar"]));
        // A folder, with and without its subfolders.
        assert_eq!(es_args(Path::new(r"D:\AI stuff"), &q, "x", None), tail(&["-n", "100000", "-path", r#""D:\AI stuff""#, "-s*", "x"]));
        let flat = Query { depth: Some(0), ..q.clone() };
        assert_eq!(es_args(Path::new(r"D:\AI stuff"), &flat, "x", None), tail(&["-n", "100000", "-parent", r#""D:\AI stuff""#, "-s*", "x"]));
        // Files only; no cut-off when file contents are searched.
        let files = Query { include_dirs: false, text: Some("needle".into()), ..q.clone() };
        assert_eq!(es_args(Path::new(""), &files, "x", None), tail(&["/a-d", "-s*", "x"]));
        // Another instance of Everything.
        assert_eq!(es_args(Path::new(""), &q, "x", Some("1.5a")), tail(&["-instance", "1.5a", "-n", "100000", "-s*", "x"]));
    }

    #[test]
    fn es_folder_arguments() {
        assert_eq!(es_path_arg(Path::new(r"D:\AI stuff\")), r#""D:\AI stuff""#);
        assert_eq!(es_path_arg(Path::new(r"D:\AI stuff")), r#""D:\AI stuff""#);
        assert_eq!(es_path_arg(Path::new(r"\\nas\share\")), r#""\\nas\share""#);
        // A drive stays a root: "D:" alone would mean D:'s current folder.
        assert_eq!(es_path_arg(Path::new(r"D:\")), r"D:\");
    }

    /// examples/fake_es.rs stands in for es.exe, since Everything can't be
    /// assumed on the machine. It does not prove what the real es.exe accepts.
    fn fake_es() -> PathBuf {
        // Examples land in <target>/debug/examples. The test binary is in
        // <target>/debug/deps, or in <target>/debug/build/<pkg>/<hash>/out
        // with the build-dir layout of newer Cargo versions.
        let exe = std::env::current_exe().unwrap();
        exe.ancestors()
            .skip(1)
            .map(|d| d.join("examples").join("fake_es.exe"))
            .find(|f| f.is_file())
            .unwrap_or_else(|| panic!("examples\\fake_es.exe not found above {}: cargo test builds it", exe.display()))
    }

    /// Runs a search through the stand-in; lines are the paths it printed.
    fn through_es(q: &Query, roots: &[PathBuf], search: &str) -> (Vec<String>, Result<(), String>) {
        let mut out = Vec::new();
        let result = run_everything(&fake_es(), roots, q, search, None, &AtomicBool::new(false), &AtomicU64::new(0), &mut |b| out.extend(b));
        (out.iter().map(|p| p.to_string_lossy().into_owned()).collect(), result)
    }

    #[test]
    fn es_output_is_read_as_utf8() {
        let (lines, result) = through_es(&everything_query(), &[PathBuf::new()], "unicode");
        result.unwrap();
        assert_eq!(lines, [r"C:\fake\åäö fil.txt", r"C:\fake\Привет.txt", r"C:\fake\日本語😀.txt"]);
    }

    #[test]
    fn es_applies_depth_before_reporting_and_quotes_explicit_instance_names() {
        let scoped = Query { depth: Some(1), ..everything_query() };
        let (lines, result) = through_es(&scoped, &[PathBuf::from(r"C:\fake")],
            r"list:C:\FAKE\a.txt;C:\fake\deep\b.txt;C:\fake\deep\deeper\c.txt;C:\fakes\d.txt");
        result.unwrap();
        assert_eq!(lines, [r"C:\FAKE\a.txt", r"C:\fake\deep\b.txt"]);
        let named = Query { everything_instance: Some("Projects and Work".into()), ..everything_query() };
        assert_eq!(through_es(&named, &[PathBuf::new()], "show-instance").0, ["Projects and Work"]);
        assert_eq!(through_es(&named, &[PathBuf::new()], "alpha-only").1.unwrap_err(), "Everything is not running.");
    }

    #[test]
    fn es_gets_the_search_text_unchanged() {
        for text in [r#""foo bar" baz"#, "foo bar", "-exit", "/a-d", "a|b !c", "unbalanced \"quote"] {
            let (lines, result) = through_es(&everything_query(), &[PathBuf::new()], &format!("echo:{text}"));
            result.unwrap();
            assert_eq!(lines, [format!("echo:{text}")]);
        }
    }

    #[test]
    fn es_errors_become_messages() {
        let q = everything_query();
        let roots = [PathBuf::new()];
        assert_eq!(through_es(&q, &roots, "exit:7").1.unwrap_err(), "es.exe failed with error 7.");
        assert!(through_es(&q, &roots, "exit:6").1.unwrap_err().contains("too old"));
        assert_eq!(through_es(&q, &roots, "exit:8").1.unwrap_err(), "Everything is not running.");
        // An empty result under -no-result-error is no failure.
        through_es(&q, &roots, "exit:9").1.unwrap();
    }

    #[test]
    fn es_falls_back_to_the_alpha_instance() {
        let (lines, result) = through_es(&everything_query(), &[PathBuf::new()], "alpha-only");
        result.unwrap();
        assert_eq!(lines, [r"C:\fake\from 1.5a.txt"]);
    }

    #[test]
    fn es_results_arrive_before_a_failure_is_reported() {
        let (lines, result) = through_es(&everything_query(), &[PathBuf::new()], "partial");
        assert_eq!(lines, [r"C:\fake\before the failure.txt"]);
        assert_eq!(result.unwrap_err(), "es.exe failed with error 7.");
    }

    #[test]
    fn cancel_ends_an_es_that_stays_silent() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            c2.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let q = everything_query();
        let result = run_everything(&fake_es(), &[PathBuf::new()], &q, "hang", None, &cancel, &AtomicU64::new(0), &mut |_| {});
        result.unwrap();
        assert!(started.elapsed().as_secs() < 20, "es.exe was not stopped");
    }

    #[test]
    fn everything_filters_metadata_before_reporting_matches() {
        let dir = tempfile::tempdir().unwrap();
        let hit = dir.path().join("hit.txt");
        let miss = dir.path().join("miss.txt");
        std::fs::write(&hit, "1234").unwrap();
        std::fs::write(&miss, "123").unwrap();
        let q = Criteria {
            use_everything: true,
            advanced: criteria::Advanced { min_size: "4".into(), ..Default::default() },
            ..Default::default()
        }.query().unwrap();
        assert!(!es_args(dir.path(), &q, "*", None).iter().any(|a| a == "-n"));
        let (paths, result) = through_es(&q, &[PathBuf::new()], &format!("list:{};{}", hit.display(), miss.display()));
        result.unwrap();
        assert_eq!(paths, [hit.to_string_lossy()]);
    }

    #[test]
    fn es_results_can_be_filtered_by_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let (hit, miss) = (dir.path().join("hit.txt"), dir.path().join("miss.txt"));
        std::fs::write(&hit, "a needle here").unwrap();
        std::fs::write(&miss, "nothing").unwrap();
        let matcher = TextMatcher::new("needle", false, false, false).unwrap();
        let q = Query { text: Some("needle".into()), ..everything_query() };
        let search = format!("list:{};{}", hit.display(), miss.display());
        let mut out = Vec::new();
        run_everything(&fake_es(), &[PathBuf::new()], &q, &search, Some(&matcher), &AtomicBool::new(false), &AtomicU64::new(0), &mut |b| out.extend(b)).unwrap();
        assert_eq!(out, [hit]);
    }
}
