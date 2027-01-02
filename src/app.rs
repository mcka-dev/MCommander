//! Application state, input routing and command execution.

use crate::commands::{Cmd, KeyCtx, TabAction, map_key};
use crate::checksum::Algorithm;
use crate::config::{Config, QuickSearchMode, ThemeMode, ViewMode};
use crate::dialogs::{ConfirmAction, Dialog, InputKind, OccupiedReport};
use crate::fonts;
use crate::icons::IconCache;
use crate::ops::{Dest, Job, OpKind, OpRequest, Source};
#[cfg(test)]
use crate::ops::compare_files;
use crate::panel::{ArchiveCache, FileFilter, ListingError, Panel, QuickMatch, Side, Tab};
use crate::septree::{self, TreeAction};
use crate::theme::Palette;
use crate::vfs::{self, FileEntry, ListOptions, Location, SortColumn, SortSpec};
use crate::watch::DirWatcher;
use crate::win;
use egui::{Event, Key, Modifiers, Pos2};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

/// The main keyboard target when no dialog, popup or inline editor owns input.
/// The active side and any draft command survive a focus change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainFocus {
    Panel,
    Tree,
    CommandLine,
}

pub struct QuickSearch {
    pub text: String,
    pub last: Instant,
    pending: Option<QuickJob>,
    /// Stays open until closed explicitly (dialog modes).
    pub sticky: bool,
}

impl QuickSearch {
    pub(crate) fn searching(&self) -> bool { self.pending.is_some() }
}

struct QuickJob {
    tab: u64,
    loaded: Instant,
    checked: usize,
    source: crate::panel::Source,
    cancel: Arc<AtomicBool>,
    rx: Receiver<(String, Vec<bool>, Option<usize>)>,
}

impl Drop for QuickJob {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Relaxed); }
}

/// Validate in typing order. If a literal fails, skip further impossible
/// letters using the continuations seen in the same scan.
fn validate_quick_input(
    list: &crate::panel::Entries, text: &mut String, input: &str, m: QuickMatch,
    cancel: &AtomicBool, mut flags: Option<&mut Vec<bool>>,
) {
    // Wildcards, extension rules and contextual or expanding lowercase need the full matcher.
    let literal = |c: char| {
        let mut lower = c.to_lowercase();
        let first = lower.next()?;
        (lower.next().is_none() && !matches!(c, '*' | '?' | '.' | 'Σ' | 'σ' | 'ς')).then_some(first)
    };
    let stopped = || cancel.load(Ordering::Relaxed);
    let mut chars = input.chars().peekable();
    let mut next = HashSet::new();
    while let Some(c) = chars.next() {
        if stopped() { return; }
        if let Some(bits) = &mut flags { bits.clear(); }
        text.push(c);
        let matches = crate::panel::quick_matcher(text, m);
        let hit = |mut chunk: std::ops::Range<usize>| chunk.any(|i| !list[i].is_parent && matches(&list[i].name));
        let blocks = || (0..list.len()).step_by(1024).map(|i| i..(i + 1024).min(list.len()));
        let mut chunks = blocks();
        if chunks.next().is_some_and(hit) { continue; }
        text.pop();
        let prefix = text.strip_prefix('*').unwrap_or(text);
        if let Some(letter) = literal(c)
            && chars.peek().is_some_and(|&ch| literal(ch).is_some())
            && !prefix.contains(['*', '?', '.', 'Σ', 'σ', 'ς'])
        {
            let anywhere = !m.beginning || text.starts_with('*');
            let prefix = prefix.to_lowercase();
            next.clear();
            let complete = blocks().all(|mut chunk| !stopped() && chunk.all(|i| {
                let e = &list[i];
                if e.name.contains('*') { return false; }
                let found = !e.is_parent && crate::mask::literal_followers(&e.name, &prefix, anywhere, &mut next);
                if let Some(bits) = &mut flags { bits.push(found || e.is_parent); }
                !found || !next.contains(&letter)
            }));
            if complete {
                while let Some(&ch) = chars.peek() && let Some(letter) = literal(ch) {
                    if stopped() { return; }
                    chars.next();
                    if next.contains(&letter) {
                        text.push(ch);
                        if let Some(bits) = &mut flags { bits.clear(); }
                        break;
                    }
                }
                continue;
            }
            if let Some(bits) = &mut flags { bits.clear(); }
            if next.contains(&letter) {
                text.push(c);
                continue;
            }
        }
        if chunks.any(|chunk| stopped() || hit(chunk)) { text.push(c); }
    }
}

/// Editing keys of the quick search box.
#[derive(Clone, Copy, PartialEq)]
enum QuickEdit {
    /// Ctrl+S: filter on/off.
    ToggleFilter,
    /// Ctrl+Y / Ctrl+Z.
    Clear,
    /// Ctrl+W: the word before the end.
    DeleteWord,
}

pub struct InlineRename {
    pub side: Side,
    pub tab_id: u64,
    pub location: Location,
    pub is_dir: bool,
    pub original: String,
    pub text: String,
    pub init: bool,
}

/// The path line above a file list while it is edited (click beside the path).
pub struct PathEdit {
    pub side: Side,
    pub text: String,
    /// Clicks on the mask select just that suffix in the full path.
    pub edit_mask: bool,
    /// Focus the field and select its text on the next frame.
    pub init: bool,
}

pub struct DragState {
    pub side: Side,
    pub names: Vec<String>,
    pub file: Option<Source>,
    pub start: Pos2,
    pub active: bool,
    pub button: egui::PointerButton,
    /// Folders dragged from a separate tree (instead of `names`).
    pub paths: Vec<PathBuf>,
}

/// In-progress right-button selection or context-menu gesture in a file list.
pub struct RightSelect {
    pub side: Side,
    pub tab_id: u64,
    pub loaded_at: Instant,
    /// Entry under the press, including ".."; `None` in the empty area.
    pub start: Option<usize>,
    /// Last entry the selection state was applied to.
    pub last: Option<usize>,
    pub state: bool,
    pub hold_at: Option<f64>,
    pub pos: Pos2,
    pub dragged: bool,
    pub extended: bool,
}

struct HeldContextMenu {
    frame: u64,
    side: Side,
    tab_id: u64,
    loaded_at: Instant,
    at: Pos2,
    item: Option<usize>,
    extended: bool,
}

pub struct PopupItem {
    pub label: String,
    pub detail: String,
    pub cmd: Option<Cmd>,
    pub checked: bool,
    pub(crate) mnemonic: Option<char>,
}

impl PopupItem {
    pub fn new(label: impl Into<String>, detail: impl Into<String>, cmd: Cmd) -> Self {
        Self { label: label.into(), detail: detail.into(), cmd: Some(cmd), checked: false, mnemonic: None }
    }

    pub fn separator() -> Self {
        Self { label: String::new(), detail: String::new(), cmd: None, checked: false, mnemonic: None }
    }

    fn drive(side: Side, letter: char, extra: Option<&DriveExtra>) -> Self {
        let label = extra.and_then(|e| e.label.as_deref()).unwrap_or_default();
        let detail = extra.and_then(|e| e.space).map(|(free, _)| format!("{} free", crate::format::kilo(free))).unwrap_or_default();
        Self::new(format!("{}:  {label}", letter.to_ascii_lowercase()), detail, Cmd::GotoDrive(side, letter))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PopupPlacement {
    Point(Pos2),
    DirectoryHistory(Pos2),
    Drive(Side),
    Places(Side),
    CommandHistory,
    PathCompletion(Option<Side>),
}

pub struct PopupMenu {
    pub(crate) placement: PopupPlacement,
    pub items: Vec<PopupItem>,
    pub sel: usize,
    pub(crate) reveal_selection: bool,
    pub opened: Instant,
    /// Set when the popup shows a main menu (Left/Right switch menus).
    pub menu: Option<usize>,
    pub(crate) menu_route: Vec<usize>,
    pub(crate) start_route: Option<Vec<usize>>,
    pub(crate) print_submenu: Option<PrintSubmenu>,
}

pub(crate) struct PrintSubmenu {
    pub items: Vec<PopupItem>,
    pub sel: usize,
}

pub struct Toast {
    pub text: String,
    pub at: Instant,
    pub error: bool,
}

#[derive(Clone, Default)]
pub struct DriveExtra {
    pub label: Option<String>,
    pub space: Option<(u64, u64)>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum ListingTarget {
    Navigate(Option<FileFilter>),
    NewTab { activate: bool, filter: Option<FileFilter> },
    History(usize),
    Filter(FileFilter),
    ShowAll,
    ShellNew,
    Refresh,
    Watch,
    Reread,
    Paired { session: u64, source: Side, old: Location, current: Location },
}

enum LocalRead {
    Regular,
    Ready(Vec<FileEntry>),
    Pending,
}

// Maximum number of local directory entries examined before handing off the iterator.
const LOCAL_BATCH: usize = 2048;

pub struct FolderRetry {
    side: Side,
    tab_id: u64,
    generation: u64,
    target: ListingTarget,
    focus: Option<String>,
    pub path: PathBuf,
}

pub struct DirSizeScan {
    tab_id: u64,
    loaded_at: Instant,
    cancel: Arc<crate::remote::Cancellation>,
}

struct DirSizeProgress {
    scan: Arc<DirSizeScan>,
    current: Option<Arc<str>>,
}

pub struct Listed {
    pub tab_id: u64,
    pub generation: u64,
    pub loc: Location,
    pub resolved: Option<Location>,
    pub listing: crate::panel::Listing,
    pub focus: Option<String>,
    pub target: ListingTarget,
    pub opts: ListOptions,
    pub order: Option<vfs::SortOrder>,
    pub branch: Option<bool>,
}

impl Listed {
    fn send_sorted(mut self, order: vfs::SortOrder, cancel: Option<Arc<AtomicBool>>, tx: Sender<BgMsg>, ctx: egui::Context) {
        let cancelled = || cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
        if cancelled() { return; }
        if let Ok((rows, _)) = &mut self.listing {
            order.sort(rows);
            self.order = Some(order);
        }
        if !cancelled() && tx.send(BgMsg::Listed(self)).is_ok() { ctx.request_repaint(); }
    }

    fn discard(self) {
        if let Ok((rows, _)) = self.listing { crate::panel::retire(rows); }
    }
}

pub enum BgMsg {
    Listed(Listed),
    WfxRequest(crate::plugins::filesystem::Request),
    WfxDone { side: Side, tab: u64, location: Location, cancel: Arc<AtomicBool>, action: std::io::Result<crate::plugins::filesystem::Execution> },
    ProfileName(String),
    ShortcutDropped(std::io::Result<PathBuf>),
    FtpReply { connection: u64, reply: std::io::Result<(u32, String)> },
    FtpListPrepared(Result<Vec<crate::remote::download_list::PreparedJob>, String>),
    FtpListConnect(Box<crate::remote_ui::ConnectRequest>),
    PathCompletion { field: Option<Side>, tab: u64, base: PathBuf, draft: String, automatic: bool, choices: Vec<(String, String)> },
    DirSize { scan: Arc<DirSizeScan>, index: usize, name: Arc<str>, size: Option<vfs::DirectorySize>, next: Option<Arc<str>> },
    DirSizesDone { scan: Arc<DirSizeScan>, error: Option<String> },
    DriveInfo { letter: char, requested: Instant, label: Option<String>, space: Option<(u64, u64)> },
    Occupied { cancel: Arc<AtomicBool>, report: OccupiedReport },
    ArchivesTested { text: String, passed: u64, errors: usize },
    NestedPanel(Side, bool, PathBuf, std::io::Result<Option<crate::search::StagedArchive>>),
    NestedViewReady(PathBuf, std::io::Result<crate::viewer::ViewerFile>),
    /// Mapped resources found while Windows is still discovering the network.
    NetworkSeed { tab_id: u64, generation: u64, entries: Vec<vfs::FileEntry>, focus: Option<String> },
    /// A connection attempt finished (session and login directory).
    Connected {
        attempt: u64,
        req: Box<crate::remote_ui::ConnectRequest>,
        result: Result<(Box<dyn crate::remote::RemoteFs>, String), crate::remote::ConnectError>,
    },
    /// A quick server command (rename, make directory) finished.
    RemoteDone { side: Side, focus: Option<String>, error: Option<String> },
    RemoteEditPrepared { conn: Arc<crate::remote::Connection>, dir: String, result: Result<(tempfile::TempDir, PathBuf, bool), String> },
    FilteredSelection {
        tab_id: u64,
        loaded_at: Instant,
        generation: u64,
        request: Arc<AtomicBool>,
        rows: std::collections::HashSet<(String, Option<PathBuf>)>,
        select: bool,
        failures: usize,
    },
    DirectoryComparison {
        tabs: [(u64, u64); 2],
        request: Arc<AtomicBool>,
        roots: Option<[std::collections::HashSet<String>; 2]>,
    },
}

pub enum Preview {
    Text(String),
    Image(egui::TextureHandle, [usize; 2]),
    Info(String),
}

/// Scripted input for automated UI tests (`--keys`, `--screenshot`).
pub enum Step {
    Key(Key, Modifiers),
    Text(String),
    Raw(win::RawKey),
    Wait(u64),
    Shot(PathBuf),
    ShotChild(PathBuf),
    ShotSearch(PathBuf),
    /// Mouse button press or release at a position in points; `click`
    /// releases the button again right after the press.
    Mouse { pos: Pos2, button: egui::PointerButton, pressed: bool, click: bool },
    /// Pointer movement (for drags).
    Move(Pos2),
    Exit,
}

pub enum JobAfter {
    Sync(Box<crate::sync::SyncTool>),
    Download(crate::remote_ui::After),
    Focus(Side, PathBuf),
    OpenCreatedFolder { side: Side, tab: u64, directory: Location, path: PathBuf },
    TreeCreated(PathBuf, PathBuf),
    TreeRenamed(PathBuf, PathBuf),
}

pub struct App {
    pub cfg: Config,
    pub pal: Palette,
    standalone: Option<Standalone>,
    pub(crate) custom_menu: Option<crate::main_menu_file::Layout>,
    pub(crate) start_menu: crate::start_menu::Menu,
    pub(crate) palette_recent: crate::dialogs::command_palette::Recent,
    pub panels: [Panel; 2],
    pub active: Side,
    pub zips: ArchiveCache,
    nested_panels: Vec<(std::fs::File, crate::search::StagedArchive)>,
    pub icons: IconCache,
    pub(crate) rule_cache: crate::file_colors::ContentCache,
    pub thumbs: crate::thumbs::ThumbCache,
    pub(crate) content_cache: crate::plugins::content::Cache,
    pub cmdline: String,
    completing_path: bool,
    next_completion: Option<(Option<Side>, bool)>,
    pub(crate) focus: MainFocus,
    /// History index and the draft to restore when stepping back past the newest entry.
    pub(crate) cmd_recall: Option<(usize, String)>,
    pub pending: Vec<Cmd>,
    pub dialog: Option<Dialog>,
    pub popup: Option<PopupMenu>,
    pub jobs: Vec<Job>,
    pub(crate) transfer_queue: crate::transfer_queue::Queue,
    pub(crate) ignored: Arc<crate::ignore_list::IgnoreList>,
    next_job: u64,
    visibility_before_override: HashMap<crate::commands::Visibility, bool>,
    pub viewers: Vec<crate::viewer::ViewerWindow>,
    pub(crate) comparisons: Vec<crate::compare_view::CompareWindow>,
    next_compare: u64,
    pub(crate) rename_undo: Option<crate::rename::UndoBatch>,
    next_viewer: u64,
    pub search: Option<crate::search::SearchHandle>,
    pub quick: Option<QuickSearch>,
    /// The last quick search filter that was removed (Ctrl+Shift+S brings it back).
    pub last_filter: String,
    pub rename: Option<InlineRename>,
    pub(crate) mouse_rename: Option<crate::ui::MouseRename>,
    pub(crate) path_click: Option<crate::ui::PathClick>,
    pub path_edit: Option<PathEdit>,
    pub drag: Option<DragState>,
    pub(crate) drop_target: Option<crate::ui::DropTarget>,
    pub right_sel: Option<RightSelect>,
    held_context_menu: Option<HeldContextMenu>,
    /// The bar under the menu and the vertical bar.
    pub bars: [crate::buttonbar::ButtonBar; 2],
    pub(crate) active_bar_files: [Option<PathBuf>; 2],
    /// Where each button's picture comes from (by icon and command).
    pub bar_icons: HashMap<(String, String), crate::buttonbar::IconSource>,
    pub(crate) bar_focus: Option<(crate::buttonbar::BarKind, usize)>,
    pub(crate) short_names: HashMap<PathBuf, Option<String>>,
    /// Button rectangles drawn this frame, for drops and menus.
    pub bar_hits: Vec<(crate::buttonbar::BarKind, usize, egui::Rect)>,
    pub bar_areas: [egui::Rect; 2],
    /// Below the last clicked button: where a sub-bar menu opens.
    pub bar_anchor: Option<Pos2>,
    pub(crate) button_chains: Vec<crate::bar_ui::CommandChain>,
    pub drives: Vec<win::DriveInfo>,
    drives_at: Instant,
    pub drive_extra: HashMap<char, DriveExtra>,
    profile_name: Option<String>,
    drive_requested: HashMap<char, Instant>,
    frequent_folders: HashMap<String, (String, u64)>,
    last_counted_folder: [Option<PathBuf>; 2],
    pub bg_tx: Sender<BgMsg>,
    pub(crate) wfx: crate::plugins::filesystem::Runtime,
    pub(crate) wfx_background: Vec<Arc<AtomicBool>>,
    pub(crate) wfx_jobs: Vec<(u64, Arc<AtomicBool>, Option<crate::ops::OverwriteMode>)>,
    ftp_commands: HashMap<u64, Arc<crate::remote::Cancellation>>,
    ftp_list_review: VecDeque<Vec<crate::remote::download_list::PreparedJob>>,
    ftp_list_connections: VecDeque<crate::remote_ui::ConnectRequest>,
    share_session: Option<win::shares::ShareSession>,
    pub(crate) wfx_requests: std::collections::VecDeque<crate::plugins::filesystem::Request>,
    bg_rx: Receiver<BgMsg>,
    watcher: DirWatcher,
    watch_override: Option<bool>,
    pub(crate) update_check: Option<crate::update::Check>,
    next_update_check: Instant,
    pub hwnd: Option<windows::Win32::Foundation::HWND>,
    pub toast: Option<Toast>,
    pub thumbnail_zoom_at: Option<Instant>,
    pub quick_view: bool,
    pub(crate) sync_change_dir: bool,
    sync_paused_at: Option<(Side, Location)>,
    sync_last_missing: Option<Location>,
    sync_generation: u64,
    pub(crate) separate_preview: Option<crate::quick_preview::SeparateWindow>,
    pub(crate) panel_preview: crate::quick_preview::WindowState,
    pub(crate) quick_view_builtin: bool,
    pub(crate) preview: Option<crate::quick_preview::QuickPreview>,
    pub panel_rects: [egui::Rect; 2],
    pub list_rects: [egui::Rect; 2],
    pub cursor_rects: [Option<egui::Rect>; 2],
    pub dark: bool,
    applied_dark: Option<bool>,
    pub steps: VecDeque<Step>,
    step_at: Instant,
    pub size_cancel: Arc<AtomicBool>,
    pub(crate) selection_cancel: Arc<AtomicBool>,
    pub(crate) selection_result: Option<bool>,
    dir_size_scans: Vec<DirSizeProgress>,
    pub window_rect: Option<egui::Rect>,
    window_zoom: f32,
    pub maximized: bool,
    pub frame_no: u64,
    /// Screen rectangles of the main menu titles (for keyboard menus).
    pub menu_rects: Vec<egui::Rect>,
    pub(crate) menu_focus: Option<usize>,
    /// A modal loop (OLE drag, shell context menu) swallowed this button's
    /// mouse-up: synthesize it next frame.
    pub release_pointer: Option<egui::PointerButton>,
    pub ppp: f32,
    /// Id of the connection attempt in progress (results of others are dropped).
    pub connecting: Option<u64>,
    pub(crate) startup_paths: VecDeque<(Side, String, bool, bool, crate::win::instance::TabOpen)>,
    pub(crate) instance: Option<crate::win::instance::Registration>,
    pub(crate) external_drop: Option<crate::win::drop_target::Receiver>,
    pub(crate) displayed_modes: [Option<crate::view_modes::Displayed>; 2],
    pub(crate) instance_number: u16,
    pub connect_attempt: u64,
    /// Connections stay available even when both panels show other locations.
    pub(crate) remote_drives: Vec<crate::remote_ui::RemoteDrive>,
    /// Server files being edited locally (uploaded back when saved).
    pub remote_edits: Vec<crate::remote_ui::RemoteEdit>,
    pub edits_checked: Instant,
    /// What to do when a job finishes (open a downloaded file, ...).
    pub job_after: HashMap<u64, JobAfter>,
    /// Entry to put the cursor on after the next re-read of a panel.
    pub refresh_focus: Option<(Side, String)>,
    /// Separate folder trees (the first one is also the single tree).
    pub trees: [crate::septree::DirTree; 4],
    pub tree_rects: [egui::Rect; 4],
    pub tree_actions: Vec<TreeAction>,
    /// The folder a tree dialog (rename, new folder) works on.
    pub tree_target: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Standalone { Compare, Find, Lister, Sync }

impl Standalone {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Compare => "Compare by Content",
            Self::Find => "Find Files (separate)",
            Self::Lister => "Lister",
            Self::Sync => "Synchronize directories",
        }
    }
}

pub(crate) fn main_window_title(instance: u16) -> String {
    let title = format!("MCommander (x64) {}", env!("CARGO_PKG_VERSION"));
    if instance == 1 { title } else { format!("{title} [{instance}]") }
}

pub struct Options {
    pub config: PathBuf,
    pub left: Option<String>,
    pub right: Option<String>,
    pub steps: VecDeque<Step>,
}

fn directory_entry_differs(entry: &vfs::FileEntry, (modified, size): (Option<SystemTime>, u64), mode: u8) -> bool {
    match mode {
        1 => false,
        2 => entry.size != size,
        _ => match crate::sync::compare_dates(entry.modified, modified) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => entry.size != size,
            std::cmp::Ordering::Less => false,
        },
    }
}

fn compare_tree_roots(
    paths: [&Path; 2], opts: ListOptions, mode: u8, cancel: &AtomicBool,
) -> Option<[std::collections::HashSet<String>; 2]> {
    let read = |root| {
        let (entries, incomplete) = vfs::list_comparison_tree(root, opts, cancel);
        if incomplete { return None; }
        let mut by_path = HashMap::with_capacity(entries.len());
        for entry in entries {
            let key = entry.name_shown().to_lowercase();
            if by_path.insert(key, entry).is_some() { return None; }
        }
        Some(by_path)
    };
    let left = read(paths[0])?;
    let right = read(paths[1])?;
    let mut roots = std::array::from_fn(|_| std::collections::HashSet::new());
    for (index, (list, other)) in [(&left, &right), (&right, &left)].into_iter().enumerate() {
        for (path, entry) in list {
            if cancel.load(Ordering::Relaxed) { return None; }
            if other.get(path).is_none_or(|peer| entry.is_dir != peer.is_dir
                || !entry.is_dir && directory_entry_differs(entry, (peer.modified, peer.size), mode))
            {
                if let Some(first) = path.split('\\').next() {
                    roots[index].insert(first.to_owned());
                }
            }
        }
    }
    Some(roots)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, mut cfg: Config, opts: Options) -> App {
        let ctx = cc.egui_ctx.clone();
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        ctx.set_zoom_factor(cfg.interface_scale.factor());
        while let Err(family) = fonts::set_ui_family(&ctx, &cfg.font_family, &cfg.history_settings.font, &cfg.lister_fonts) {
            if family == cfg.font_family { cfg.font_family = fonts::DEFAULT_UI_FONT.into(); }
            if family == cfg.history_settings.font { cfg.history_settings.font = "0".into(); }
            for lister in &mut cfg.lister_fonts {
                if *lister == family { lister.clear(); }
            }
        }
        setup_font_style(&ctx, cfg.font_size);
        let hwnd = win::hwnd_of(cc);
        if let Some(h) = hwnd {
            win::install_key_hook(h, &ctx);
        }
        let drop_receiver = hwnd.map(|h| win::drop_target::Receiver::new(h, ctx.clone())).transpose();
        let (bg_tx, bg_rx) = channel();
        let ignored = Arc::new(if cfg.ignore_enabled { crate::ignore_list::IgnoreList::parse(&cfg.ignore_text) } else { Default::default() });
        let make_panel = |pc: &crate::config::PanelConfig, override_path: Option<&String>| {
            let mut tabs: Vec<Tab> = pc
                .tabs
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let (sort, view) = pc.tab_layouts.get(&i).copied().unwrap_or((pc.sort, pc.view));
                    let loc = Location::fs(p);
                    let restore = cfg.refresh.remembers(&loc);
                    let mut tab = Tab::new(if restore { loc } else { startup_folder() }, sort, view);
                    tab.directory_sort = cfg.directory_sort;
                    if let Some(keys) = pc.tab_sort_keys.get(&i) { tab.secondary.clone_from(keys); }
                    if restore { tab.mode.manual = pc.tab_modes.get(&i).copied(); }
                    tab.ignored = ignored.clone();
                    let root = pc.tab_roots.get(&i).map(Location::fs);
                    if restore && root.as_ref().is_none_or(|root| cfg.refresh.remembers(root)) {
                        tab.locked_name = pc.locked_tabs.get(&i).cloned();
                        tab.locked_root = root.filter(|_| tab.locked_name.is_some());
                    }
                    tab
                })
                .collect();
            if let Some(p) = override_path {
                let i = pc.active_tab.min(tabs.len() - 1);
                tabs[i] = tabs[i].with_layout(Location::fs(p));
            }
            let mut panel = Panel::new(tabs.remove(0));
            panel.tabs.extend(tabs);
            panel.active = pc.active_tab.min(panel.tabs.len() - 1);
            panel
        };
        let panels = [make_panel(&cfg.left, opts.left.as_ref()), make_panel(&cfg.right, opts.right.as_ref())];
        let mut app = App {
            pal: Palette::light(),
            panels,
            active: if cfg.active_right { Side::Right } else { Side::Left },
            zips: {
                let mut cache = ArchiveCache::default();
                cache.set_packers(crate::plugins::packer::Packers::new(&cfg.plugins, &cfg.file)
                    .with_external_reader(cfg.external_packers.reader_override()));
                cache
            },
            nested_panels: Vec::new(),
            icons: IconCache::new(ctx.clone()),
            rule_cache: Default::default(),
            thumbs: crate::thumbs::ThumbCache::new(ctx.clone()),
            content_cache: Default::default(),
            cmdline: String::new(),
            completing_path: false,
            next_completion: None,
            focus: MainFocus::Panel,
            cmd_recall: None,
            pending: Vec::new(),
            dialog: None,
            popup: None,
            jobs: Vec::new(),
            transfer_queue: Default::default(),
            ignored,
            next_job: 1,
            visibility_before_override: HashMap::new(),
            viewers: Vec::new(),
            comparisons: Vec::new(),
            next_compare: 1,
            rename_undo: None,
            next_viewer: 1,
            search: None,
            quick: None,
            last_filter: String::new(),
            rename: None,
            mouse_rename: None,
            path_click: None,
            path_edit: None,
            drag: None,
            drop_target: None,
            right_sel: None,
            held_context_menu: None,
            bars: [crate::buttonbar::ButtonBar::default_main(), crate::buttonbar::ButtonBar::default_vertical()],
            active_bar_files: [None, None],
            bar_icons: HashMap::new(),
            bar_focus: None,
            short_names: HashMap::new(),
            bar_hits: Vec::new(),
            bar_areas: [egui::Rect::NOTHING; 2],
            bar_anchor: None,
            button_chains: Vec::new(),
            drives: win::drives(),
            drives_at: Instant::now(),
            drive_extra: HashMap::new(),
            profile_name: None,
            drive_requested: HashMap::new(),
            frequent_folders: cfg.frequent_folders.iter().map(|(path, count)| (path.to_lowercase(), (path.clone(), *count))).collect(),
            last_counted_folder: [None, None],
            bg_tx,
            wfx: crate::plugins::filesystem::Runtime::new(hwnd),
            wfx_background:Vec::new(),
            wfx_jobs: Vec::new(),
            ftp_commands: HashMap::new(),
            ftp_list_review: VecDeque::new(),
            ftp_list_connections: VecDeque::new(),
            share_session: None,
            wfx_requests: Default::default(),
            bg_rx,
            update_check: None,
            next_update_check: Instant::now() + crate::update::INITIAL_DELAY,
            watcher: DirWatcher::new(ctx.clone()),
            watch_override: None,
            hwnd,
            toast: None,
            thumbnail_zoom_at: None,
            quick_view: false,
            sync_change_dir: false,
            sync_paused_at: None,
            sync_last_missing: None,
            sync_generation: 0,
            separate_preview: None,
            panel_preview: Default::default(),
            quick_view_builtin: false,
            preview: None,
            panel_rects: [egui::Rect::NOTHING; 2],
            list_rects: [egui::Rect::NOTHING; 2],
            cursor_rects: [None; 2],
            dark: false,
            applied_dark: None,
            steps: opts.steps,
            step_at: Instant::now() + Duration::from_millis(400),
            size_cancel: Arc::new(AtomicBool::new(false)),
            selection_cancel: Arc::new(AtomicBool::new(false)),
            selection_result: Some(true),
            dir_size_scans: Vec::new(),
            window_rect: None,
            window_zoom: 1.0,
            maximized: cfg.maximized,
            frame_no: 0,
            menu_rects: Vec::new(),
            menu_focus: None,
            release_pointer: None,
            ppp: 1.0,
            connecting: None,
            startup_paths: VecDeque::new(),
            instance: None,
            external_drop: None,
            displayed_modes: [None; 2],
            instance_number: 1,
            connect_attempt: 0,
            remote_drives: Vec::new(),
            remote_edits: Vec::new(),
            edits_checked: Instant::now(),
            job_after: HashMap::new(),
            refresh_focus: None,
            trees: Default::default(),
            tree_rects: [egui::Rect::NOTHING; 4],
            tree_actions: Vec::new(),
            tree_target: None,
            standalone: None,
            custom_menu: crate::main_menu_file::Layout::from_setting(&cfg.main_menu_file, &cfg.file).ok().flatten(),
            start_menu: crate::start_menu::Menu::load(&cfg.file.with_file_name("usercmd.ini")).unwrap_or_else(|_| crate::start_menu::Menu::standard()),
            palette_recent: Default::default(),
            cfg,
        };
        match drop_receiver {
            Ok(receiver) => app.external_drop = receiver,
            Err(error) => app.toast(format!("Could not enable Windows drag & drop: {error}")),
        }
        let lo = app.list_opts();
        for side in [Side::Left, Side::Right] {
            for i in 0..app.panels[side.index()].tabs.len() {
                let loc = app.panels[side.index()].tabs[i].loc.clone();
                if app.is_slow(&loc) {
                    // Network or removable drive: don't block startup.
                    app.spawn_listing(side, i, loc, None, ListingTarget::Navigate(None));
                    continue;
                }
                match app.read_local(side, i, &loc, None, ListingTarget::Navigate(None)) {
                    LocalRead::Pending => continue,
                    LocalRead::Ready(entries) => {
                        let tab = &mut app.panels[side.index()].tabs[i];
                        let _ = tab.finish_go(loc, Ok((entries, None)), None, None);
                        continue;
                    }
                    LocalRead::Regular => {}
                }
                let tab = &mut app.panels[side.index()].tabs[i];
                if tab.go(loc.clone(), None, lo, &mut app.zips).is_err() {
                    // A saved protected folder may exist but require fresh consent.
                    let parents = loc.fs_path().into_iter().flat_map(|p| p.ancestors().skip(1));
                    for parent in parents.chain(std::iter::once(Path::new("C:\\"))) {
                        if tab.go(Location::fs(parent), None, lo, &mut app.zips).is_ok() {
                            tab.locked_name = None;
                            tab.locked_root = None;
                            break;
                        }
                    }
                }
            }
            app.remember_drive(side);
            let saved = std::mem::take(&mut app.cfg.directory_history[side.index()]);
            app.tab_mut(side).restore_history(&saved);
            app.cfg.directory_history[side.index()] = saved;
        }
        app.thumbs.configure(&app.cfg.thumbnails, &app.cfg.file);
        app.thumbs.set_plugins(&app.cfg.plugins, &app.cfg.file);
        app.update_watches();
        app.load_bars();
        app.import_sftp_profiles();
        if let Some(src) = app.cfg.imported_from.clone().filter(|_| !app.cfg.file.exists()) {
            // First start: Total Commander's button bars come along.
            if let Ok((ini, _)) = crate::ini::Ini::load_tc_profile(Path::new(&src)) {
                app.import_tc_bars(Path::new(&src), &ini);
                app.import_user_commands(Path::new(&src), &ini);
            }
            app.toast(format!("Imported settings from {src}"));
            let _ = app.cfg.save();
        }
        app
    }

    // ---- small accessors --------------------------------------------------

    pub(crate) fn start_standalone(&mut self, ctx: &egui::Context, tool: Standalone, paths: [Option<String>; 2], options: &str) {
        self.standalone = Some(tool);
        let make = || -> Result<_, String> {
            let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
            let [left, right] = paths.each_ref().map(|path| path.as_ref().map(|text| vfs::resolve_input_path(&cwd, text)));
            match tool {
                Standalone::Compare => {
                    let (Some(left), Some(right)) = (left, right) else { return Err("Supply two files to compare.".into()); };
                    if !options.is_empty() { return Err("Compare does not accept additional startup options.".into()); }
                    self.comparisons.push(crate::compare_view::CompareWindow::new(ctx, 1, [left, right], false, true));
                }
                Standalone::Find => {
                    if right.is_some() { return Err("Supply one starting path for Find Files.".into()); }
                    if paths[0].as_ref().is_some_and(|text| text.contains("://")) {
                        return Err("Open Find Files from the connected panel to search a remote server.".into());
                    }
                    let path = left.or_else(|| self.atab().loc.host_dir()).unwrap_or(cwd);
                    let start = if let Some((archive, inner)) = vfs::split_archive_path(&path) {
                        Location::Archive { archive, inner }
                    } else { Location::fs(path) };
                    let search = crate::search::SearchHandle::new(start, Vec::new(), &self.cfg, &self.pal).for_root();
                    if !options.is_empty() {
                        let preset = options.strip_prefix(['L', 'l']).ok_or("Use Lname or L=name to open a saved search.")?;
                        if !search.select_preset(preset, ctx) { return Err(format!("Unknown search preset: {preset}")); }
                    }
                    self.search = Some(search);
                }
                Standalone::Lister => {
                    let Some(path) = left else { return Err("Supply a file to open in Lister.".into()); };
                    if right.is_some() { return Err("Supply only one file to open in Lister.".into()); }
                    let (options, plugin) = self.lister_plugin_option(options, false)?;
                    let mut display = self.cfg.lister;
                    let mut code_page = self.cfg.lister_code_page;
                    let launch = display.apply_arguments(options, &mut code_page)?;
                    if launch.preview {
                        if plugin.is_some() { return Err("Explorer Preview cannot use a named Lister plugin.".into()); }
                        if !win::try_preview(&path) { return Err("Windows has no preview action for this file.".into()); }
                        return Ok(());
                    }
                    let (path, bookmark) = display.resolve_startup_path(path);
                    let builtin = options.contains(['N', 'n']) || plugin.is_none() && display.startup == Some(crate::viewer::Mode::Html);
                    let previous_count = self.viewers.len();
                    self.open_viewer_with_mode(path, builtin);
                    if self.viewers.len() > previous_count && let Some(viewer) = self.viewers.last_mut() {
                        viewer.set_startup_preferences(display, code_page, bookmark.as_deref());
                        if let Some(plugin) = &plugin { viewer.set_named_plugin(plugin, &self.cfg.file); }
                        if launch.fullscreen { ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true)); }
                    }
                }
                Standalone::Sync => {
                    let (immediate, name) = options.strip_prefix('=').map_or((false, options), |name| (true, name));
                    if (left.is_none() || right.is_none()) && name.is_empty() { return Err("Supply two folders or a saved synchronization profile.".into()); }
                    let mut sync = crate::sync::SyncTool::new(left.as_deref().unwrap_or(&cwd), right.as_deref().unwrap_or(&cwd));
                    sync.ignored = self.ignored.clone();
                    sync.plugins = self.cfg.plugins.clone();
                    sync.presets = self.cfg.search_presets.clone();
                    let section = if name.is_empty() { "SyncProfile:<Last>".into() } else { format!("SyncProfile:{name}") };
                    if !sync.load_profile(&self.cfg.tool_profiles, &section, !name.is_empty()) && !name.is_empty() {
                        return Err(format!("Unknown synchronization profile: {name}"));
                    }
                    if immediate { sync.start(ctx); }
                    self.dialog = Some(Dialog::Sync(Box::new(sync)));
                }
            }
            Ok(())
        };
        let mut make = make;
        if let Err(message) = make() { self.error(message); }
    }

    fn promote_standalone_find(&mut self, ctx: &egui::Context) {
        self.standalone = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(main_window_title(self.instance_number)));
    }

    pub fn list_opts(&self) -> ListOptions {
        ListOptions { show_hidden: self.cfg.show_hidden, show_system: self.cfg.show_system, show_parent_in_root: false }
    }

    pub fn tab(&self, side: Side) -> &Tab {
        self.panels[side.index()].tab()
    }

    pub fn tab_mut(&mut self, side: Side) -> &mut Tab {
        self.panels[side.index()].tab_mut()
    }

    pub fn atab(&self) -> &Tab {
        self.tab(self.active)
    }

    pub fn atab_mut(&mut self) -> &mut Tab {
        let s = self.active;
        self.tab_mut(s)
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), at: Instant::now(), error: false });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.dialog = Some(Dialog::Message { title: "MCommander".into(), text: text.into(), error: true });
    }

    pub fn main_input_available(&self) -> bool {
        self.dialog.is_none() && self.popup.is_none() && self.rename.is_none() && self.path_edit.is_none() && !self.jobs.iter().any(|j| !j.background)
    }

    fn file_keys_active(&self, ctx: &egui::Context) -> bool {
        self.main_input_available() && self.focus != MainFocus::CommandLine
            && self.menu_focus.is_none() && !crate::ui::command_line_menu_open(ctx)
    }

    pub(crate) fn focus_command_line(&mut self, ctx: &egui::Context) {
        self.focus_command_input(ctx, false);
    }

    pub(crate) fn accept_history_entry(&mut self, ctx: &egui::Context, line: String) {
        self.cmdline = line;
        self.cmd_recall = None;
        self.focus_command_input(ctx, true);
    }

    fn focus_command_input(&mut self, ctx: &egui::Context, select_all: bool) {
        if self.cfg.show_cmdline {
            self.focus = MainFocus::CommandLine;
            self.quick = None;
            crate::ui::set_command_selection(ctx, &self.cmdline, select_all);
        }
    }

    fn recall_command(&mut self, ctx: &egui::Context, older: bool) {
        if !self.cfg.show_cmdline || self.cfg.cmd_history.is_empty() {
            return;
        }
        let (index, draft) = match self.cmd_recall.take() {
            Some((0, draft)) if !older => {
                self.cmdline = draft;
                self.focus_command_line(ctx);
                return;
            }
            Some((index, draft)) => (if older { index + 1 } else { index - 1 }, draft),
            None => (0, std::mem::take(&mut self.cmdline)),
        };
        let index = index.min(self.cfg.cmd_history.len() - 1);
        self.cmdline.clone_from(&self.cfg.cmd_history[index]);
        self.cmd_recall = Some((index, draft));
        self.focus_command_input(ctx, true);
    }

    // ---- navigation ---------------------------------------------------------

    /// Locations whose listing may take long (network shares, removable and
    /// optical drives); these are read on a worker thread.
    pub fn is_slow(&self, loc: &Location) -> bool {
        if let Location::Archive { archive, .. } = loc {
            return self.zips.packers.handles(archive);
        }
        if matches!(loc, Location::Remote { .. } | Location::Wfx { .. } | Location::Shell { .. } | Location::Results { origin: Some(_), .. }) || loc.is_windows_network() {
            return true;
        }
        if loc.fs_path().is_none() {
            return false;
        }
        loc.drive_letter().is_some_and(|l| {
            self.drives.iter().any(|d| {
                d.letter == l && matches!(d.kind, win::DriveKind::Network | win::DriveKind::Removable | win::DriveKind::Cdrom | win::DriveKind::Unknown)
            })
        })
    }

    // Called after the slow-drive check. Preserve the existing alias / denied
    // access path if opening the directory fails.
    fn read_local(&mut self, side: Side, index: usize, loc: &Location, focus: Option<&str>, target: ListingTarget) -> LocalRead {
        let Some(dir) = loc.fs_path() else { return LocalRead::Regular };
        let opts = self.list_opts();
        let tab = &self.panels[side.index()].tabs[index];
        if tab.branch && tab.loc == *loc && !matches!(target, ListingTarget::NewTab { .. }) {
            return LocalRead::Regular;
        }
        let Ok(mut scan) = vfs::FsRead::open(dir, opts) else { return LocalRead::Regular };
        if scan.read_batch(LOCAL_BATCH) {
            return LocalRead::Ready(scan.finish(dir));
        }
        let panel = &mut self.panels[side.index()];
        let (index, target) = match target {
            ListingTarget::NewTab { activate, filter } => {
                let next = panel.tabs[index].with_layout(loc.clone());
                panel.insert_tab_after(index, next, activate);
                (index + 1, ListingTarget::Navigate(filter))
            }
            target => (index, target),
        };
        self.list_in_background(side, index, loc.clone(), focus.map(str::to_owned), target, Some(scan));
        LocalRead::Pending
    }

    fn spawn_listing(&mut self, side: Side, index: usize, loc: Location, focus: Option<String>, target: ListingTarget) {
        self.list_in_background(side, index, loc, focus, target, None);
    }

    fn list_in_background(&mut self, side: Side, index: usize, loc: Location, focus: Option<String>, target: ListingTarget, scan: Option<vfs::FsRead>) {
        if loc.fs_path().is_none() && !matches!(loc, Location::Archive { .. } | Location::Remote { .. } | Location::Network(_) | Location::Wfx { .. } | Location::Shell { .. } | Location::Results { origin: Some(_), .. }) {
            return;
        }
        let mapped: Vec<char> = if matches!(loc, Location::Network(_)) {
            self.drives.iter().filter(|d| d.kind == win::DriveKind::Network).map(|d| d.letter).collect()
        } else {
            Vec::new()
        };
        let origin=match &loc {Location::Results{origin:Some(origin),..}=>origin.as_ref(),_=>&loc};
        let plugins = match origin {
            Location::Network(None) => self.cfg.plugins.iter().filter(|plugin|
                plugin.enabled && plugin.kind == crate::plugins::Kind::FileSystem).cloned().collect(),
            Location::Wfx { module, .. } => self.cfg.plugins.iter().filter(|plugin|
                plugin.enabled && plugin.kind == crate::plugins::Kind::FileSystem && plugin.path == **module).cloned().collect(),
            _ => Vec::new(),
        };
        let ignored = self.ignored.clone();
        if let Some(path)=loc.fs_path() {self.content_cache.state(1,path);}
        let wfx = matches!(origin, Location::Wfx { .. }).then(|| self.wfx_context());
        let packers = matches!(&loc, Location::Archive { .. }|Location::Results{origin:Some(_),..}).then(|| self.zips.packers.clone());
        let opts = self.list_opts();
        let tab = &mut self.panels[side.index()].tabs[index];
        let new_tab = matches!(target, ListingTarget::NewTab { .. });
        let filter = match &target {
            ListingTarget::NewTab { filter, .. } => filter.clone().unwrap_or(FileFilter::All),
            ListingTarget::ShowAll => FileFilter::All,
            ListingTarget::Navigate(Some(filter)) | ListingTarget::Filter(filter) => filter.clone(),
            _ => tab.filter.clone(),
        };
        let branch = tab.branch && loc == tab.loc && !new_tab;
        let selected = branch.then(|| tab.branch_selection.clone()).flatten();
        let (tab_id, generation) = tab.begin_listing(&loc);
        let order = tab.sort_order(new_tab);
        let cancel = Arc::new(AtomicBool::new(false));
        tab.listing_cancel = Some(cancel.clone());
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            if cancel.load(Ordering::Relaxed) { return; }
            let mut resolved = None;
            let mut incomplete = None;
            let mut listing = match &loc {
                Location::Remote { conn, path } => crate::panel::read_remote(conn, path, opts, Some(&cancel)),
                Location::Fs(path) | Location::FsAlias { target: path, .. } => {
                    let flag = &*cancel;
                    if branch {
                        let (entries, partial) = if let Some(selected) = selected {
                            vfs::list_selected_branch(path, &selected, opts, 200_000, flag)
                        } else {
                            vfs::list_branch(path, opts, 200_000, flag)
                        };
                        incomplete = Some(partial);
                        Ok((entries, None))
                    } else if let Some(mut scan) = scan.or_else(|| vfs::FsRead::open(path, opts).ok()) {
                        while !flag.load(Ordering::Relaxed) && !scan.read_batch(LOCAL_BATCH) {}
                        if flag.load(Ordering::Relaxed) { return; }
                        Ok((scan.finish(path), None))
                    } else {
                        let (listing, alias) = crate::panel::read_fs_resolving_alias(&loc, false, opts);
                        resolved = alias;
                        listing
                    }
                }
                Location::Shell { .. } => crate::panel::read_shell(&loc, opts),
                Location::Archive { archive, inner } => packers.unwrap().open_cancellable(archive, None, &cancel)
                    .map(|index| (vfs::list_archive(&index, inner), Some(Arc::new(index))))
                    .map_err(|error| format!("{}: {error}", archive.display()).into()),
                Location::Results { origin: Some(origin), items, .. } if matches!(origin.as_ref(), Location::Wfx{..}) => {
                    let (runtime,config,prompt)=wfx.expect("WFX results context");
                    crate::search::read_wfx_results(items, |dir| {
                        let plugin=plugins.first().ok_or_else(||crate::panel::ListingError::from("The WFX plugin is disabled or removed.".to_owned()))?;
                        crate::panel::read_wfx(&runtime,plugin.clone(),config.clone(),prompt.clone(),dir,ignored.clone(),opts,Some(cancel.clone()))
                    })
                }
                Location::Results { origin: Some(origin), items, .. } => crate::search::read_provider_results(origin, items, opts,&packers.unwrap()),
                Location::Wfx { title, dir, .. } => {
                    plugins.first().ok_or_else(|| crate::panel::ListingError::from(format!("{title}: The WFX plugin is disabled or removed.")))
                        .and_then(|plugin| {
                            let (runtime, config, prompt) = wfx.expect("WFX listing context");
                            crate::panel::read_wfx(&runtime, plugin.clone(), config, prompt, dir.clone(), ignored, opts, Some(cancel.clone()))
                        })
                }
                Location::Network(host) => {
                    let mapped: Vec<String> = mapped.into_iter().filter_map(win::mapped_drive_path).collect();
                    let mut roots = crate::plugins::filesystem::network_roots(&plugins, &ignored);
                    if host.is_none() { roots.push(crate::panel::local_network_entry()); }
                    let mut entries = crate::panel::network_entries(host.as_deref(), mapped.iter().map(String::as_str));
                    entries.extend(roots.iter().cloned());
                    if !new_tab && entries.iter().any(|entry| !entry.is_parent) {
                        let _ = tx.send(BgMsg::NetworkSeed { tab_id, generation, entries, focus: focus.clone() });
                        ctx.request_repaint();
                    }
                    crate::panel::read_network(host.as_deref(), &mapped).map(|(mut entries, archive)| {
                        entries.extend(roots);
                        (entries, archive)
                    })
                }
                _ => return,
            };
            if cancel.load(Ordering::Relaxed) { return; }
            if let Ok((rows, _)) = &mut listing { filter.apply(rows); }
            Listed { tab_id, generation, loc, resolved, listing, focus, target, opts, order: None, branch: incomplete }
                .send_sorted(order, Some(cancel), tx, ctx);
        });
    }

    fn finish_listing(&mut self, reply: Listed) {
        let Some((side, index)) = [Side::Left, Side::Right].into_iter().find_map(|side| {
            self.panels[side.index()].tabs.iter().position(|tab| tab.id == reply.tab_id
                && tab.listing_generation == reply.generation && tab.loading.as_ref() == Some(&reply.loc))
                .map(|index| (side, index))
        }) else { return reply.discard() };
        let lo = self.list_opts();
        let pair_valid = match &reply.target {
            ListingTarget::Paired { session, source, current, .. } => self.sync_change_dir
                && self.sync_generation == *session && self.tab(*source).loc == *current
                && index == self.panels[side.index()].active,
            _ => true,
        };
        let mut follow = None;
        let mut pair_failed = false;
        let mut retry = None;
        let mut rename = None;
        {
            let panel = &mut self.panels[side.index()];
            let tab = &mut panel.tabs[index];
            if !pair_valid || reply.branch.is_some() && !tab.branch {
                tab.loading = None;
                tab.listing_cancel = None;
                return reply.discard();
            }
            let repeat = tab.repeat_refresh.take();
            let changed = reply.order.as_ref().and_then(|order| {
                let current = tab.sort_order(matches!(reply.target, ListingTarget::NewTab { .. }));
                (current != *order).then_some(current)
            });
            if repeat.is_some() || changed.as_ref().is_some_and(vfs::SortOrder::keeps_file_order)
                || reply.opts != lo && (reply.loc.fs_path().is_some() || matches!(reply.loc, Location::Remote { .. } | Location::Wfx { .. } | Location::Shell { .. } | Location::Results { origin: Some(_), .. }))
            {
                let Listed { loc, listing, focus, target, .. } = reply;
                if let Ok((rows, _)) = listing { crate::panel::retire(rows); }
                let next = match target {
                    ListingTarget::Refresh | ListingTarget::Watch if repeat == Some(true) => ListingTarget::Reread,
                    ListingTarget::Watch if repeat.is_some() => ListingTarget::Refresh,
                    _ => target,
                };
                self.spawn_listing(side, index, loc, focus, next);
                return;
            }
            if let Some(order) = changed {
                let cancel = tab.listing_cancel.clone();
                let tx = self.bg_tx.clone();
                let ctx = self.ctx_clone();
                std::thread::spawn(move || reply.send_sorted(order, cancel, tx, ctx));
                return;
            }
            let Listed { tab_id, loc, resolved, listing, focus, target, order, branch, .. } = reply;
            let presorted = order.is_some();
            if let Some(incomplete) = branch { tab.branch_incomplete = incomplete; }
            tab.listing_cancel = None;
            tab.loading = None;
            let previous = (self.sync_change_dir && index == panel.active && matches!(target, ListingTarget::Navigate(_) | ListingTarget::History(_)))
                .then(|| tab.loc.clone());
            let loc = if let Some(alias) = resolved {
                // Replace a saved path in place so Back cannot land on a second copy.
                if !matches!(target, ListingTarget::History(_) | ListingTarget::NewTab { .. }) && tab.loc == loc {
                    tab.loc = alias.clone();
                    tab.history[tab.hist_pos] = alias.clone();
                }
                alias
            } else {
                loc
            };
            let failed = if matches!(target, ListingTarget::Refresh | ListingTarget::Reread | ListingTarget::Watch | ListingTarget::Filter(_) | ListingTarget::ShowAll | ListingTarget::ShellNew) {
                if listing.is_ok() {
                    if let ListingTarget::Filter(filter) = &target {
                        tab.filter.clone_from(filter);
                    } else if target == ListingTarget::ShowAll {
                        if !tab.search_text.is_empty() { self.last_filter = std::mem::take(&mut tab.search_text); }
                        tab.only_selected = false;
                        tab.filter = FileFilter::All;
                    }
                }
                let watch = (target == ListingTarget::Watch).then_some(&self.cfg.refresh);
                let detect = target == ListingTarget::ShellNew && index == panel.active && side == self.active;
                let result = tab.finish_refresh_ordered(listing, lo, &mut self.zips, watch, presorted, detect);
                if let Ok(added) = result { rename = added; }
                if matches!(tab.loc, Location::Network(_)) && tab.cursor == 0
                    && let Some(i) = focus.as_deref().and_then(|name| tab.index_of(name))
                {
                    tab.set_cursor(i);
                }
                result.err().filter(|_| target == ListingTarget::Reread)
            } else if let ListingTarget::NewTab { activate, ref filter } = target {
                let mut new_tab = tab.with_layout(loc.clone());
                match new_tab.finish_go_ordered(loc, listing, focus.as_deref(), filter.as_ref(), presorted) {
                    Ok(()) => {
                        panel.insert_tab_after(index, new_tab, activate);
                        None
                    }
                    Err(e) => Some(e),
                }
            } else {
                let result = match &target {
                    ListingTarget::History(pos) => tab.finish_history(*pos, loc, listing, focus.as_deref(), presorted),
                    ListingTarget::Navigate(filter) => tab.finish_go_ordered(loc, listing, focus.as_deref(), filter.as_ref(), presorted),
                    ListingTarget::Paired { .. } => tab.finish_go_ordered(loc, listing, focus.as_deref(), None, presorted),
                    _ => unreachable!(),
                };
                match result {
                    Ok(()) => {
                        if let Some(previous) = previous.filter(|previous| *previous != tab.loc) {
                            follow = Some((side, previous, tab.loc.clone()));
                        }
                        None
                    }
                    Err(_) if matches!(target, ListingTarget::Paired { .. }) => {
                        pair_failed = true;
                        None
                    }
                    Err(e) => {
                        if tab.entries.is_empty() {
                            // Nothing shown yet (startup): fall back to the system drive.
                            let _ = tab.go(Location::fs("C:\\"), None, lo, &mut self.zips);
                            tab.locked_name = None;
                            tab.locked_root = None;
                        }
                        Some(e)
                    }
                }
            };
            if let Some(e) = failed && self.dialog.is_none() {
                if panel.tab().id == tab_id {
                    self.listing_error(side, e, focus.as_deref(), target.clone());
                } else {
                    self.error(e.message);
                }
            }
            if pair_failed {
                if let ListingTarget::Paired { source, old, current, .. } = target {
                    retry = Some((source, old, current));
                }
            } else if matches!(target, ListingTarget::Paired { .. }) {
                self.sync_last_missing = None;
            }
        }
        self.remember_drive(side);
        if let Some(i) = rename && self.rename.is_none() && self.dialog.is_none() {
            self.start_inline_rename(i);
        }
        self.update_watches();
        if let Some((side, old, current)) = follow {
            self.sync_folder_change(side, &old, &current);
        }
        if let Some((source, old, current)) = retry {
            self.sync_missing(source, &old, &current);
        }
    }

    fn listing_error(&mut self, side: Side, error: ListingError, focus: Option<&str>, target: ListingTarget) {
        let Some(path) = error.denied.filter(|p| win::admin_listing::can_retry(p)) else {
            self.error(error.message);
            return;
        };
        let tab = self.tab(side);
        let retry = FolderRetry {
            side, tab_id: tab.id, generation: tab.listing_generation, target,
            focus: focus.map(str::to_owned), path,
        };
        self.dialog = Some(Dialog::AdminFolder { retry, result: None });
    }

    pub fn finish_folder_retry(&mut self, retry: &FolderRetry, result: win::admin_listing::Result) {
        let tab = self.tab_mut(retry.side);
        if tab.id != retry.tab_id || tab.listing_generation != retry.generation {
            return;
        }
        let entries = match result {
            Ok(Some(entries)) => entries,
            Ok(None) => return,
            Err(error) => {
                self.error(format!("{}: {error}", retry.path.display()));
                return;
            }
        };
        let loc = Location::Fs(retry.path.clone());
        tab.loading = Some(loc.clone());
        self.finish_listing(Listed {
            tab_id: retry.tab_id, generation: retry.generation, loc, resolved: None, listing: Ok((entries, None)),
            focus: retry.focus.clone(), target: retry.target.clone(), opts: self.list_opts(), order: None, branch: None,
        });
    }

    pub(crate) fn open_new_tab(&mut self, side: Side, loc: Location, focus: Option<&str>, activate: bool, filter: Option<FileFilter>) {
        let index = self.panels[side.index()].active;
        if self.is_slow(&loc) {
            self.spawn_listing(side, index, loc, focus.map(str::to_owned), ListingTarget::NewTab { activate, filter });
            return;
        }
        let read = self.read_local(side, index, &loc, focus, ListingTarget::NewTab { activate, filter: filter.clone() });
        let mut next = self.tab(side).with_layout(loc.clone());
        let result = match read {
            LocalRead::Pending => return,
            LocalRead::Ready(entries) => next.finish_go(loc, Ok((entries, None)), focus, filter.as_ref()),
            LocalRead::Regular => next.go_filtered(loc, focus, self.list_opts(), &mut self.zips, filter.as_ref()),
        };
        match result {
            Ok(()) => {
                let panel = &mut self.panels[side.index()];
                panel.insert_tab_after(index, next, activate);
                self.remember_drive(side);
                self.update_watches();
            }
            Err(e) => self.listing_error(side, e, focus, ListingTarget::NewTab { activate, filter }),
        }
    }

    pub fn go(&mut self, side: Side, loc: Location, focus: Option<&str>) {
        self.go_filtered(side, loc, focus, None);
    }

    pub(crate) fn go_filtered(&mut self, side: Side, loc: Location, focus: Option<&str>, filter: Option<FileFilter>) {
        if !self.sync_change_dir {
            self.go_filtered_inner(side, loc, focus, filter);
            return;
        }
        let previous = self.tab(side).loc.clone();
        if previous != loc { self.sync_generation = self.sync_generation.wrapping_add(1); }
        self.go_filtered_inner(side, loc, focus, filter);
        let target = self.tab(side).loc.clone();
        if previous != target {
            self.sync_folder_change(side, &previous, &target);
        }
    }

    fn sync_folder_change(&mut self, side: Side, previous: &Location, target: &Location) {
        use crate::sync_navigation::{Match, below, matching};
        if let Some((paused_side, base)) = &self.sync_paused_at {
            if *paused_side == side && target != base && below(target, base).is_some() { return; }
            self.sync_paused_at = None;
            self.sync_last_missing = None;
            return;
        }
        let other = side.other();
        let mode = self.cfg.sync_change_dir_mode;
        let peer = self.tab(other);
        let candidate = match matching(previous, target, &peer.loc, mode & 4 != 0) {
            Match::Candidate(candidate) if !(peer.locked_name.is_some() && peer.locked_root.is_none()) => candidate,
            Match::Candidate(_) | Match::Missing => return self.sync_missing(side, previous, target),
            Match::Unrelated => { self.sync_last_missing = None; return; }
        };
        let index = self.panels[other.index()].active;
        let request = ListingTarget::Paired { session: self.sync_generation, source: side, old: previous.clone(), current: target.clone() };
        if self.is_slow(&candidate) {
            self.spawn_listing(other, index, candidate, None, request);
        } else {
            if let Location::Archive { archive, inner } = &candidate
                && !inner.is_empty() && !self.zips.get(archive).is_ok_and(|index| {
                    index.items.iter().any(|entry| entry.is_dir && entry.path == *inner
                        || entry.path.strip_prefix(inner).is_some_and(|tail| tail.starts_with('/')))
                })
            {
                self.sync_missing(side, previous, target);
                return;
            }
            let opts = self.list_opts();
            let read = self.read_local(other, index, &candidate, None, request);
            let tab = self.panels[other.index()].tab_mut();
            let result = match read {
                LocalRead::Pending => return,
                LocalRead::Ready(entries) => {
                    tab.cancel_listing();
                    tab.loading = None;
                    tab.finish_go(candidate, Ok((entries, None)), None, None)
                }
                LocalRead::Regular => tab.go(candidate, None, opts, &mut self.zips),
            };
            if result.is_err() {
                self.sync_missing(side, previous, target);
                return;
            }
            self.sync_last_missing = None;
            self.remember_drive(other);
            self.update_watches();
        }
    }

    fn sync_missing(&mut self, side: Side, previous: &Location, target: &Location) {
        let mode = self.cfg.sync_change_dir_mode;
        if mode & 2 != 0 && self.sync_last_missing.as_ref() != Some(target) {
            self.toast("The other panel has no matching folder.");
        }
        self.sync_last_missing = Some(target.clone());
        if mode & 4 != 0 {
            self.sync_paused_at = Some((side, previous.clone()));
        } else if mode & 1 == 0 {
            self.sync_change_dir = false;
        }
    }

    fn go_filtered_inner(&mut self, side: Side, loc: Location, focus: Option<&str>, filter: Option<FileFilter>) {
        let lo = self.list_opts();
        if self.tab(side).loc != loc {
            self.clear_directory_comparison();
            self.tab_mut(side).cancel_listing();
        }
        let tab = self.tab(side);
        let network = matches!(loc, Location::Network(_));
        if tab.locked_name.is_some() && tab.locked_root.is_none() && loc != tab.loc && !network {
            self.open_new_tab(side, loc, focus, true, filter);
            return;
        }
        if self.is_slow(&loc) {
            if self.rename.as_ref().is_some_and(|r| r.side == side) {
                self.rename = None;
            }
            let panel = &mut self.panels[side.index()];
            if panel.tab().locked_name.is_some() && panel.tab().locked_root.is_none() && panel.tab().loc != loc {
                let tab = panel.tab().with_layout(loc.clone());
                panel.insert_tab_after(panel.active, tab, true);
            }
            if let Location::Network(host) = &loc
                && (panel.tab().loc != loc || panel.tab().entries.is_empty())
            {
                // Start in the requested view while Windows discovers resources.
                let entries = crate::panel::network_entries(host.as_deref(), []);
                let _ = panel.tab_mut().finish_go(loc.clone(), Ok((entries, None)), None, filter.as_ref());
            }
            let target = if network { ListingTarget::Refresh } else { ListingTarget::Navigate(filter) };
            self.spawn_listing(side, self.panels[side.index()].active, loc, focus.map(str::to_string), target);
            if network {
                self.update_watches();
            }
            return;
        }
        let index = self.panels[side.index()].active;
        let read = self.read_local(side, index, &loc, focus, ListingTarget::Navigate(filter.clone()));
        let tab = self.panels[side.index()].tab_mut();
        let result = match read {
            LocalRead::Pending => {
                if self.rename.as_ref().is_some_and(|r| r.side == side) { self.rename = None; }
                return;
            }
            LocalRead::Ready(entries) => {
                tab.cancel_listing();
                tab.loading = None;
                tab.finish_go(loc, Ok((entries, None)), focus, filter.as_ref())
            }
            LocalRead::Regular => tab.go_filtered(loc, focus, lo, &mut self.zips, filter.as_ref()),
        };
        if let Err(e) = result {
            self.listing_error(side, e, focus, ListingTarget::Navigate(filter));
            return;
        }
        if self.rename.as_ref().is_some_and(|r| r.side == side) {
            self.rename = None;
        }
        self.remember_drive(side);
        self.update_watches();
    }

    pub fn refresh(&mut self, side: Side) {
        self.refresh_panel(side, ListingTarget::Refresh);
    }

    fn import_sftp_profiles(&mut self) {
        match crate::plugins::filesystem::import_connections(&mut self.cfg) {
            Ok(0) => {}
            Ok(n) => self.toast(format!("Imported {n} Secure FTP connection(s) without passwords.")),
            Err(error) => self.toast(format!("Could not import Secure FTP connections: {error}")),
        }
    }

    pub(crate) fn refresh_network_plugins(&mut self) {
        self.import_sftp_profiles();
        self.wfx.retain(&self.cfg.plugins);
        for side in [Side::Left, Side::Right] {
            let panel = &self.panels[side.index()];
            if panel.tab().loc == Location::Network(None) && panel.tab().loading.as_ref().is_none_or(|loc| *loc == Location::Network(None)) {
                self.spawn_listing(side, panel.active, Location::Network(None), None, ListingTarget::Refresh);
            }
        }
    }

    pub(crate) fn wfx_connection(&self) -> Option<(Side, Arc<str>)> {
        if self.atab().loc.remote().is_some() { return None; }
        let side = if matches!(self.atab().loc, Location::Wfx { .. }) { self.active } else { self.active.other() };
        let tab = self.tab(side);
        let Location::Wfx { module, dir, .. } = &tab.loc else { return None };
        let cursor = tab.cursor_entry().map(|entry| entry.name.as_str());
        self.wfx.connection(module, dir, cursor).map(|path| (side, path))
    }

    fn finish_wfx_disconnect(&mut self, module: &Path, connection: &str) {
        let closed = |loc: &Location| matches!(loc, Location::Wfx { module: path, dir, .. }
            if path.as_path() == module && crate::plugins::filesystem::in_connection(dir, connection));
        for side in [Side::Left, Side::Right] {
            for index in 0..self.panels[side.index()].tabs.len() {
                let tab = &mut self.panels[side.index()].tabs[index];
                if tab.loading.as_ref().is_some_and(closed) { tab.loading = None; }
                if !closed(&tab.loc) { continue; }
                let root = tab.loc.root();
                let focus = connection.trim_matches('\\').split('\\').next().map(str::to_owned);
                tab.locked_root = None;
                tab.locked_name = None;
                let _ = tab.finish_go(root.clone(), Ok((Vec::new(), None)), None, None);
                self.spawn_listing(side, index, root, focus, ListingTarget::Navigate(None));
            }
        }
    }

    pub(crate) fn wfx_context(&self) -> (
        crate::plugins::filesystem::Runtime, PathBuf, crate::plugins::filesystem::Prompt,
    ) {
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        (self.wfx.clone(), self.cfg.file.clone(), Arc::new(move |request| {
            let _ = tx.send(BgMsg::WfxRequest(request));
            ctx.request_repaint();
        }))
    }

    pub(crate) fn wfx_action(&mut self, side: Side, module: &Path,
        action: impl FnOnce(&crate::plugins::filesystem::Session) -> std::io::Result<crate::plugins::filesystem::Execution> + Send + 'static,
    ) {
        let Some(plugin) = self.cfg.plugins.iter().find(|plugin| plugin.path == module
            && plugin.kind == crate::plugins::Kind::FileSystem && plugin.enabled).cloned() else {
            self.error("The WFX plugin is disabled or removed.");
            return;
        };
        let (runtime, config, prompt) = self.wfx_context();
        let tab = self.tab(side);
        let (id, location) = (tab.id, tab.loc.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.wfx_jobs.push((self.next_job, cancel.clone(), None));
        self.next_job += 1;
        self.dialog = Some(Dialog::WfxBusy(cancel.clone()));
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let action = runtime.run_cancellable(plugin, config, Some(prompt), Some(cancel.clone()), action);
            let _ = tx.send(BgMsg::WfxDone { side, tab: id, location, cancel, action });
            ctx.request_repaint();
        });
    }

    fn wfx_execute(&mut self, side: Side, location: Location, entry: Option<vfs::FileEntry>, verb: &str) {
        let Location::Wfx { module, mut dir, .. } = location else { return };
        if let Some(entry) = &entry { dir.push_str(&entry.name); }
        let verb = verb.to_owned();
        let hwnd = self.hwnd.map_or(0, |hwnd| hwnd.0 as usize);
        self.wfx_action(side, &module, move |session| {
            let action = match session.execute(hwnd, &dir, &verb) {
                Err(error) if verb == "open" && error.kind() == std::io::ErrorKind::Unsupported => crate::plugins::filesystem::Execution::Download,
                result => result?,
            };
            if matches!(action, crate::plugins::filesystem::Execution::Download)
                && verb == "open" && let Some(entry) = entry {
                return session.fetch_temp(&dir, &entry, None);
            }
            Ok(action)
        });
    }

    pub(crate) fn wfx_mkdir(&mut self, side: Side, names: Vec<String>) {
        let Location::Wfx { module, dir, .. } = self.tab(side).loc.clone() else { return };
        if names.iter().any(|name| matches!(name.as_str(), "" | "." | "..") || name.contains(['/', '\\', '\0'])) {
            self.error("Enter a folder or connection name.");
            return;
        }
        self.wfx_action(side, &module, move |session| {
            for name in names { session.mkdir(&format!("{dir}{name}"))?; }
            Ok(crate::plugins::filesystem::Execution::Refresh)
        });
    }

    pub(crate) fn wfx_transfer(&mut self, transfer: crate::plugins::filesystem::Transfer, background:bool) {
        if transfer.options.background == Some(2) {
            self.transfer_queue.enqueue_wfx(transfer);
            self.transfer_queue.visible = true;
            self.ctx_clone().request_repaint();
        } else {
            self.start_wfx_transfer(transfer, background);
        }
    }

    fn start_wfx_transfer(&mut self, transfer: crate::plugins::filesystem::Transfer, background: bool) -> Option<u64> {
        let module = transfer.module()?;
        let overwrite = transfer.options.overwrite;
        self.wfx_action(self.active, &module, move |session| transfer.start(session,background));
        let Some(Dialog::WfxBusy(cancel)) = &self.dialog else { return None; };
        let job = self.wfx_jobs.last_mut().expect("started WFX transfer");
        job.2 = overwrite;
        let id = job.0;
        if background {
            self.wfx_background.push(cancel.clone());
            self.dialog = None;
        }
        Some(id)
    }

    pub(crate) fn wfx_delete(&mut self, side: Side, module: &Path, dir: String, entries: Vec<vfs::FileEntry>) {
        let plugin=module.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let ignore=self.ignored.clone();
        self.wfx_action(side, module, move |session| {
            for entry in entries {
                session.delete_tree(&plugin,&dir,&entry,&ignore,0)?;
            }
            Ok(crate::plugins::filesystem::Execution::Refresh)
        });
    }

    pub(crate) fn change_filter(&mut self, side: Side, filter: FileFilter) {
        self.refresh_panel(side, ListingTarget::Filter(filter));
    }

    fn refresh_panel(&mut self, side: Side, target: ListingTarget) {
        self.clear_directory_comparison();
        self.short_names.clear();
        let lo = self.list_opts();
        let loc = self.tab(side).loc.clone();
        if let Some(dir) = loc.fs_path() {
            if target == ListingTarget::Reread { self.content_cache.state(2,dir); }
            // Its subfolders may have changed too.
            for t in &mut self.trees {
                t.invalidate(dir);
            }
        }
        let tab = self.tab_mut(side);
        if let Some(loading) = &tab.loading {
            if *loading != loc || target == ListingTarget::Watch { return; }
            if matches!(target, ListingTarget::Refresh | ListingTarget::Reread) {
                *tab.repeat_refresh.get_or_insert(false) |= target == ListingTarget::Reread;
                return;
            }
            tab.cancel_listing();
        }
        let index = self.panels[side.index()].active;
        if self.is_slow(&loc) || self.tab(side).branch {
            self.spawn_listing(side, index, loc, None, target);
            return;
        }
        let read = self.read_local(side, index, &loc, None, target.clone());
        let tab = self.panels[side.index()].tab_mut();
        let listing = match read {
            LocalRead::Pending => return,
            LocalRead::Ready(entries) => Ok((entries, None)),
            LocalRead::Regular => tab.read(&loc, tab.branch, lo, &mut self.zips),
        };
        tab.loading = Some(loc.clone());
        let reply = Listed {
            tab_id: tab.id, generation: tab.listing_generation, loc, resolved: None, listing,
            focus: None, target, opts: lo, order: None, branch: None,
        };
        self.finish_listing(reply);
    }

    pub fn refresh_all(&mut self) {
        self.refresh(Side::Left);
        self.refresh(Side::Right);
    }

    fn poll_drives(&mut self, ctx: &egui::Context, activated: bool) {
        const INTERVAL: Duration = Duration::from_secs(2);
        let changed = win::take_drive_change();
        if changed.is_some() {
            // Some device notifications arrive before the drive table has settled.
            ctx.request_repaint_after(INTERVAL);
        }
        if changed.is_some() || activated || self.drives_at.elapsed() >= INTERVAL {
            self.drives_at = Instant::now();
            if let Some(drives) = win::drive_snapshot() {
                self.apply_drive_snapshot(drives, changed.unwrap_or_default());
            } else if let Some(removed) = changed.filter(|mask| *mask != 0) {
                self.apply_drive_snapshot(self.drives.clone(), removed);
            }
        }
    }

    pub(crate) fn apply_drive_snapshot(&mut self, drives: Vec<win::DriveInfo>, removed: u32) {
        if self.drives == drives && removed == 0 { return; }
        let disconnected: Vec<char> = self.drives.iter()
            .filter(|old| !drives.iter().any(|new| new.letter == old.letter
                && (old.kind != win::DriveKind::Network || new.kind == win::DriveKind::Network)))
            .map(|drive| drive.letter)
            .chain((0..26).filter(|index| removed & (1 << index) != 0).map(|index| char::from(b'A' + index)))
            .collect();
        self.drives = drives;
        self.drive_requested.retain(|letter, _| !disconnected.contains(letter));
        self.drive_extra.retain(|letter, _| !disconnected.contains(letter));
        let lost = |location: &Location| disconnected_location_drive(location, &disconnected);
        for side in [Side::Left, Side::Right] {
            let panel = &mut self.panels[side.index()];
            for tab in &mut panel.tabs {
                if tab.loading.as_ref().and_then(lost).is_some() {
                    tab.cancel_listing();
                }
                if let Some(letter) = lost(&tab.loc) { tab.drive_disconnected(letter); }
            }
            panel.drive_dirs.retain(|letter, _| !disconnected.contains(letter));
            let Some(letter) = lost(&panel.tab().loc) else { continue };
            if self.rename.as_ref().is_some_and(|rename| rename.side == side) { self.rename = None; }
            if self.path_edit.as_ref().is_some_and(|edit| edit.side == side) { self.path_edit = None; }
            if self.right_sel.as_ref().is_some_and(|gesture| gesture.side == side) { self.right_sel = None; }
            if self.drag.as_ref().is_some_and(|drag| drag.side == side) { self.drag = None; }
            if self.refresh_focus.as_ref().is_some_and(|(focus_side, _)| *focus_side == side) { self.refresh_focus = None; }
            // A navigation already in progress to a connected drive takes priority.
            if self.tab(side).loading.is_none() && let Some(fallback) = self.drive_fallback(side, &disconnected) {
                if self.tab(side).locked_name.is_some() || self.tab(side).locked_root.is_some() {
                    self.open_new_tab(side, fallback, None, true, None);
                } else {
                    self.go_filtered_inner(side, fallback, None, None);
                }
            }
            self.toast(format!("Drive {letter}: disconnected."));
        }
        self.update_watches();
        if let Some(side) = self.popup.as_ref().and_then(|popup| match popup.placement {
            PopupPlacement::Drive(side) => Some(side),
            _ => None,
        }) {
            let items = self.drive_menu_items(side);
            if let Some(popup) = &mut self.popup {
                let selected = popup.items.get(popup.sel).and_then(|item| item.cmd.as_ref());
                popup.sel = items.iter().position(|item| item.cmd.as_ref() == selected).unwrap_or(0);
                popup.items = items;
            }
        }
    }

    fn drive_fallback(&self, side: Side, disconnected: &[char]) -> Option<Location> {
        let fixed = |letter| !disconnected.contains(&letter)
            && self.drives.iter().any(|drive| drive.letter == letter && drive.kind == win::DriveKind::Fixed);
        let accessible = |location: &Location| disconnected_location_drive(location, disconnected).is_none()
            && location.drive_letter().is_some_and(fixed)
            && location.fs_path().is_some_and(Path::is_dir);
        let tab = self.tab(side);
        if let Some(folder) = tab.history.iter().take(tab.hist_pos + 1).rev().find(|location| accessible(location)) {
            return Some(folder.clone());
        }
        let home = startup_folder();
        if accessible(&home) { return Some(home); }
        self.drives.iter().find(|drive| fixed(drive.letter))
            .map(|drive| Location::fs(format!("{}:\\", drive.letter)))
    }

    pub fn refresh_visibility(&mut self) {
        let opts = self.list_opts();
        for side in [Side::Left, Side::Right] {
            for index in 0..self.panels[side.index()].tabs.len() {
                let loc = self.panels[side.index()].tabs[index].loc.clone();
                if loc.fs_path().is_none() && !matches!(loc, Location::Remote { .. }) {
                    continue;
                }
                let slow = self.is_slow(&loc) || self.panels[side.index()].tabs[index].branch;
                let tab = &mut self.panels[side.index()].tabs[index];
                if slow || tab.loading.is_some() || tab.all_entries().len() >= LOCAL_BATCH {
                    tab.hide_excluded(opts);
                    if tab.loading.is_none() {
                        self.spawn_listing(side, index, loc, None, ListingTarget::Refresh);
                    }
                } else if tab.refresh(opts, &mut self.zips).is_some() {
                    // Retain a protected listing while applying the current visibility.
                    tab.hide_excluded(opts);
                }
            }
        }
        self.update_watches();
    }

    pub(crate) fn update_ignore_list(&mut self) {
        self.preview = None;
        self.ignored = Arc::new(if self.cfg.ignore_enabled { crate::ignore_list::IgnoreList::parse(&self.cfg.ignore_text) } else { Default::default() });
        for tab in self.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
            tab.ignored = self.ignored.clone();
        }
        self.refresh_visibility();
    }

    pub(crate) fn update_watches(&mut self) {
        self.watcher.set_metadata(self.cfg.refresh.metadata);
        for side in [Side::Left, Side::Right] {
            let tab = self.tab(side);
            let watch = self.watch_override.unwrap_or(self.cfg.refresh.changes) && !tab.branch
                && self.cfg.refresh.allows(&tab.loc, self.is_slow(&tab.loc), false);
            let dir = tab.loc.fs_path().filter(|_| watch).map(Path::to_path_buf);
            self.watcher.watch(side.index(), dir.as_deref());
        }
    }

    pub(crate) fn refresh_on_activation(&mut self) {
        self.clear_directory_comparison();
        if !self.cfg.refresh.on_activate {
            return;
        }
        for side in [Side::Left, Side::Right] {
            let tab = self.tab(side);
            if tab.loading.is_none() && self.rename.as_ref().is_none_or(|rename| rename.side != side)
                && self.cfg.refresh.allows(&tab.loc, self.is_slow(&tab.loc), true)
            {
                self.refresh(side);
            }
        }
    }

    fn remember_drive(&mut self, side: Side) {
        let panel = &mut self.panels[side.index()];
        panel.remember_drive();
        if let Some((conn, path)) = panel.tab().loc.remote()
            && let Some(drive) = self.remote_drives.iter_mut().find(|drive| drive.conn.id == conn.id)
        {
            path.clone_into(&mut drive.dirs[side.index()]);
        }
        let current = panel.tab().loc.logical_fs_path();
        let previous = &mut self.last_counted_folder[side.index()];
        if current != previous.as_deref() {
            *previous = current.map(Path::to_path_buf);
            if let Some(path) = current {
                let path = path.to_string_lossy();
                let count = &mut self.frequent_folders.entry(path.to_lowercase()).or_insert_with(|| (path.into_owned(), 0)).1;
                *count = count.saturating_add(1);
            }
        }
    }

    pub fn goto_drive(&mut self, side: Side, letter: char) {
        let letter = letter.to_ascii_uppercase();
        let peer = &self.tab(side.other()).loc;
        if peer.drive_letter() == Some(letter)
            && let Some(path) = peer.fs_path()
        {
            // Matching the peer's folder only navigates the requested panel.
            self.go_filtered_inner(side, Location::fs(path), None, None);
        } else {
            let target = self.panels[side.index()]
                .drive_dirs
                .get(&letter)
                .filter(|dir| dir.is_dir())
                .cloned()
                .unwrap_or_else(|| PathBuf::from(format!("{letter}:\\")));
            self.go(side, Location::fs(target), None);
        }
        self.active = side;
    }

    /// Opens the entry at `index` (Enter / double click).
    pub fn open_entry(&mut self, side: Side, index: usize, force_archive: bool) {
        let tab = self.tab(side);
        let Some(entry) = tab.entries.get(index).cloned() else { return };
        let loc = tab.loc.clone();
        if entry.is_parent {
            self.go_parent(side);
            return;
        }
        if matches!(loc, Location::Wfx { .. }) && (!entry.is_dir || entry.is_link()) {
            self.wfx_execute(side, loc, Some(entry), "open");
            return;
        }
        if let Some(next) = loc.entry_dir(&entry) {
            self.go(side, next, None);
            return;
        }
        if matches!(entry.wsl_link.as_deref(), Some(win::wsl::WslLink::Unavailable)) {
            self.wsl_link_unavailable(&entry.name);
            return;
        }
        if let Some(full) = &entry.full_path {
            if let Some(provider) = loc.provider_result(full) {
                match provider {
                    Location::Archive { archive, inner } => {
                        if let Some(path) = self.extract_for_open(&archive, &inner) {
                            self.shell_open(&path);
                        }
                    }
                    Location::Remote { .. } => self.fetch_then(side, index, "open"),
                    Location::Wfx{..}=>if let Some((parent,_))=provider.parent(){
                        self.wfx_execute(side,parent,Some(entry),"open");
                    },
                    _ => {}
                }
                return;
            }
            if !force_archive && (self.open_associated(&entry.name, full) || self.offer_plugin_package(side, full)) { return; }
            if force_archive || crate::archive::is_archive_name(&entry.name) || self.zips.packers.can_enter(full) {
                self.go(side, Location::Archive { archive: full.clone(), inner: String::new() }, None);
            } else {
                self.shell_open(full);
            }
            return;
        }
        match &loc {
            Location::Fs(_) | Location::FsAlias { .. } => {
                let Some(path) = loc.child_path(&entry) else { return };
                if !force_archive && (self.open_associated(&entry.name, &path) || self.offer_plugin_package(side, &path)) { return; }
                if force_archive || crate::archive::is_archive_name(&entry.name) || self.zips.packers.can_enter(&path) {
                    self.go(side, Location::Archive { archive: path, inner: String::new() }, None);
                } else {
                    self.shell_open(&path);
                }
            }
            Location::Archive { .. } => {
                if let Some(p) = self.materialize(side, index) {
                    self.shell_open(&p);
                }
            }
            Location::Remote { .. } => self.fetch_then(side, index, "open"),
            Location::Shell { name, .. } if name == win::places::RECYCLE_BIN => {
                self.toast("Use the context menu to restore or permanently delete this item.");
            }
            Location::Shell { .. } => {
                if let Some(id) = entry.shell_id().filter(|_| !entry.is_dir) {
                    if let Err(e) = id.open(self.hwnd.unwrap_or_default()) {
                        self.error(format!("{}: {e}", entry.name));
                    }
                } else {
                    self.toast("Windows cannot open this item.");
                }
            }
            Location::Wfx { .. } => {}
            Location::Results { .. } | Location::Network(_) => {}
        }
    }

    fn offer_plugin_package(&mut self, side: Side, path: &Path) -> bool {
        use crate::plugins::Package;
        if !Package::is_zip(path) || !self.zips.get(path).is_ok_and(|archive| archive.items.iter()
            .any(|item| !item.is_dir && Package::is_manifest(&item.path))) {
            return false;
        }
        let Ok(Some(package)) = Package::inspect(path) else { return false; };
        self.dialog = Some(Dialog::Plugins(crate::plugins::Editor::for_package(
            self.cfg.plugins.clone(), package, side,
        )));
        true
    }

    pub fn open_viewer(&mut self, path: PathBuf) {
        self.open_viewer_with_mode(path, false);
    }

    pub(crate) fn open_viewer_with_mode(&mut self, path: PathBuf, builtin_only: bool) {
        match crate::viewer::ViewerFile::open(&path) {
            Ok(file) => {
                self.show_viewer_file(path, file, None);
                if builtin_only && let Some(viewer) = self.viewers.last_mut() {
                    viewer.use_builtin_only();
                }
            }
            Err(error) => self.viewer_open_error(path, error, None),
        }
    }

    pub(crate) fn show_viewer_file(&mut self, path: PathBuf, file: crate::viewer::ViewerFile, target: Option<egui::ViewportId>) {
        if let Some(target) = target {
            if let Some(viewer) = self.viewers.iter_mut().find(|v| v.viewport_id() == target) {
                viewer.replace_file(path, file);
            }
            return;
        }
        let id = self.next_viewer;
        self.next_viewer += 1;
        let mut viewer = crate::viewer::ViewerWindow::open(id, path, file, &self.pal, self.cfg.lister_code_page);
        viewer.set_preferences(self.cfg.lister, self.cfg.lister_code_page);
        viewer.set_plugins(&self.cfg.plugins, &self.cfg.file);
        self.viewers.push(viewer);
    }

    pub(crate) fn viewer_open_error(&mut self, path: PathBuf, error: std::io::Error, target: Option<egui::ViewportId>) {
        if error.raw_os_error() == Some(5) && win::admin_listing::can_retry(&path) {
            self.dialog = Some(Dialog::AdminView { path, target, result: None });
        } else {
            self.error(format!("Cannot open for viewing.\n{}\n{error}", path.display()));
        }
    }

    pub fn shell_open(&mut self, path: &Path) {
        if let Err(e) = win::shell_open(path, path.parent()) {
            self.error(format!("{}\n\n{e}", path.display()));
        }
    }

    pub fn go_parent(&mut self, side: Side) {
        if self.tab(side).branch {
            let tab = self.tab_mut(side);
            tab.cancel_listing();
            tab.branch = false;
            self.refresh(side);
            return;
        }
        let tab = self.tab(side);
        let previous = tab.hist_pos.checked_sub(1).and_then(|pos| tab.history.get(pos));
        if let Some(up @ Location::Shell { .. }) = previous
            && (tab.loc.parent().is_some_and(|(p, _)| p == *up)
                || matches!(&tab.loc, Location::Fs(p) if p.parent().is_none()))
        {
            self.history_step(side, -1);
        } else if let Some((up, name)) = self.tab(side).loc.parent() {
            self.go(side, up, Some(&name));
        } else if matches!(self.tab(side).loc, Location::Results { .. } | Location::Network(None) | Location::Shell { .. }) {
            self.history_step(side, -1);
        }
    }

    fn history_step(&mut self, side: Side, delta: isize) {
        let lo = self.list_opts();
        let target = {
            let tab = self.panels[side.index()].tab();
            let pos = tab.hist_pos as isize + delta;
            if pos < 0 || pos as usize >= tab.history.len() {
                return;
            }
            (pos as usize, tab.history[pos as usize].clone())
        };
        if self.tab(side).locked_name.is_some() && self.tab(side).locked_root.is_none() {
            self.go(side, target.1, None);
            return;
        }
        let previous = self.sync_change_dir.then(|| {
            self.sync_generation = self.sync_generation.wrapping_add(1);
            self.tab(side).loc.clone()
        });
        let index = self.panels[side.index()].active;
        let focus = self.tab(side).loc.parent().filter(|(p, _)| *p == target.1).map(|(_, n)| n);
        if self.is_slow(&target.1) {
            // Read in the background; the history is restored afterwards.
            self.spawn_listing(side, index, target.1, focus, ListingTarget::History(target.0));
            return;
        }
        let read = self.read_local(side, index, &target.1, focus.as_deref(), ListingTarget::History(target.0));
        let tab = self.panels[side.index()].tab_mut();
        let result = match read {
            LocalRead::Pending => return,
            LocalRead::Ready(entries) => {
                tab.cancel_listing();
                tab.loading = None;
                tab.finish_history(target.0, target.1, Ok((entries, None)), focus.as_deref(), false)
            }
            LocalRead::Regular => tab.history_jump(target.0, lo, &mut self.zips),
        };
        if let Err(e) = result {
            self.listing_error(side, e, focus.as_deref(), ListingTarget::History(target.0));
        }
        self.remember_drive(side);
        self.update_watches();
        if let Some(previous) = previous {
            let current = self.tab(side).loc.clone();
            if current != previous {
                self.sync_folder_change(side, &previous, &current);
            }
        }
    }

    /// Full path of an entry on disk; archive members are extracted to a
    /// temporary folder first (for viewing, editing and opening).
    pub fn materialize(&mut self, side: Side, index: usize) -> Option<PathBuf> {
        let tab = self.tab(side);
        let entry = tab.entries.get(index)?.clone();
        if let Some(p) = tab.loc.child_path(&entry) {
            return Some(p);
        }
        let (archive, inner) = match entry.full_path.as_deref().and_then(|path| tab.loc.provider_result(path)) {
            Some(Location::Archive { archive, inner }) => (archive, inner),
            _ => {
                let Location::Archive { archive, .. } = &tab.loc else { return None };
                (archive.clone(), tab.loc.inner_path(&entry.name)?)
            }
        };
        self.extract_for_open(&archive, &inner)
    }

    fn extract_for_open(&mut self, archive: &Path, inner: &str) -> Option<PathBuf> {
        let result = (|| {
            let idx = self.zips.get(archive)?;
            let stage = tempfile::Builder::new().prefix("mcommander-view-").tempdir().map_err(|e| e.to_string())?;
            let name = inner.rsplit('/').next().unwrap_or_default();
            let target = crate::archive::safe_join(stage.path(), name).ok_or("Unsafe archive member name")?;
            crate::archive::extract_one(&idx, inner, &target).map_err(|e| e.to_string())?;
            let _ = stage.keep();
            Ok::<_, String>(target)
        })();
        match result {
            Ok(target) => Some(target),
            Err(e) => {
                self.error(format!("Could not extract {inner}: {e}"));
                None
            }
        }
    }

    // ---- sources for file operations -----------------------------------------

    pub fn sources(&self, side: Side) -> Vec<Source> {
        self.tab(side).targets().into_iter().filter_map(|index| self.source_at(side, index)).collect()
    }

    pub(crate) fn source_at(&self, side: Side, index: usize) -> Option<Source> {
        let tab = self.tab(side);
        let entry = tab.entries.get(index)?;
        if entry.is_parent { return None; }
        if let Some(path) = &entry.full_path {
            if let Some(provider) = tab.loc.provider_result(path) {
                return match provider {
                    Location::Archive { archive, inner } => Some(Source::Archive { archive, inner, is_dir: entry.is_dir }),
                    Location::Remote { conn, path } => Some(Source::Remote {
                        conn, path, is_dir: entry.is_dir, is_link: entry.is_link(), size: entry.size, modified: entry.modified,
                    }),
                    _ => None,
                };
            }
            return Some(Source::Fs(vfs::exact_path(path.clone())));
        }
        match &tab.loc {
            Location::Fs(_) | Location::FsAlias { .. } => tab.loc.child_path(entry).map(Source::Fs),
            Location::Archive { archive, .. } => Some(Source::Archive {
                archive: archive.clone(), inner: tab.loc.inner_path(&entry.name)?, is_dir: entry.is_dir,
            }),
            Location::Remote { conn, path } => Some(Source::Remote {
                conn: conn.clone(), path: crate::remote::join(path, &entry.name), is_dir: entry.is_dir,
                is_link: entry.is_link(), size: entry.size, modified: entry.modified,
            }),
            Location::Results { .. } | Location::Network(_) | Location::Wfx { .. } | Location::Shell { .. } => None,
        }
    }

    fn describe(&self, side: Side) -> String {
        let tab = self.tab(side);
        let t = tab.targets();
        if t.len() == 1 {
            let e = &tab.entries[t[0]];
            format!("\"{}\"", e.name_shown())
        } else {
            let files = t.iter().filter(|&&i| !tab.entries[i].is_dir).count();
            let dirs = t.len() - files;
            format!("{files} file(s), {dirs} director(y/ies)")
        }
    }

    /// Starts a background file operation; returns its id.
    pub fn start_job(&mut self, req: OpRequest) -> u64 {
        self.start_job_with_control(req, None, Default::default())
    }

    fn start_job_with_control(&mut self, req: OpRequest, control: Option<Arc<crate::transfer_queue::Control>>,
        transfer: crate::ops::TransferBehavior,
    ) -> u64 {
        self.atab_mut().history_used();
        if !matches!(req.kind, OpKind::CreateDir(_) | OpKind::Rename(..)) {
            for side in [Side::Left, Side::Right] {
                self.tab_mut(side).save_selection();
            }
        }
        if matches!(req.kind, OpKind::Delete { .. } | OpKind::Move | OpKind::VerifiedTransfer { moving: true }) {
            // A panel showing a folder that goes away moves to its parent
            // first (it would hold the folder open, too).
            for side in [Side::Left, Side::Right] {
                let Some(dir) = self.tab(side).loc.fs_path() else { continue };
                let parent = req.sources.iter().find_map(|s| match s {
                    Source::Fs(p) if septree::within(dir, p) => p.parent().map(Path::to_path_buf),
                    _ => None,
                });
                if let Some(parent) = parent {
                    self.go(side, Location::fs(parent), None);
                }
            }
        }
        let id = self.next_job;
        self.next_job += 1;
        // Stop watching while a big operation floods change notifications;
        // panels are refreshed when the job finishes.
        let policy = crate::ops::CopyPolicy {
            preserve_folder_times: self.cfg.preserve_folder_times,
            unbuffered_large_copy: self.cfg.unbuffered_large_copy,
            copy_file_comments: self.cfg.copy_file_comments,
            confirm_protected_overwrite: self.cfg.confirm_protected_overwrite,
            confirm_protected_delete: self.cfg.confirm_protected_delete,
            confirm_nonempty_delete: self.cfg.confirm_nonempty_delete,
            packers: self.zips.packers.clone(),
            external_packers: self.cfg.external_packers.clone(),
            transfer,
        };
        let job = Job::start_controlled(id, req, self.ctx_clone(), self.hwnd, control, policy);
        self.jobs.push(job);
        id
    }

    pub fn create_folder(&mut self, side: Side, target: PathBuf, tree_parent: Option<PathBuf>) {
        let after = match tree_parent {
            Some(parent) => JobAfter::TreeCreated(parent, target.clone()),
            None => JobAfter::Focus(side, target.clone()),
        };
        let id = self.start_job(OpRequest { kind: OpKind::CreateDir(target), sources: vec![], dest: None, mask: String::new() });
        self.job_after.insert(id, after);
    }

    pub(crate) fn create_folders_with_options(
        &mut self, side: Side, names: &str, switches: crate::buttonbar::FolderSwitches,
        opened: std::time::SystemTime,
    ) {
        let tab = self.tab(side);
        let Some(current) = tab.loc.fs_path() else {
            self.error("Folder creation parameters require a Windows folder.");
            return;
        };
        let base = switches.base.as_ref().map_or_else(|| current.to_owned(), |(name, _)| vfs::resolve_input_path(current, name));
        if switches.base.as_ref().is_some_and(|(_, required)| *required) && !base.is_dir() {
            if !switches.quiet { self.error(format!("The base folder does not exist: {}", base.display())); }
            return;
        }
        let cursor = tab.cursor_entry().filter(|entry| !entry.is_parent);
        let context = cursor.and_then(|entry| tab.loc.child_path(entry)).unwrap_or_else(|| base.clone());
        let names = match crate::create_names::expand(names, &context, cursor, opened, |name|
            !vfs::exact_path(base.join(name)).symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
        {
            Ok(names) => names,
            Err(error) => { self.error(error); return; }
        };
        let relative = |name: &str| Path::new(name).components().all(|component|
            matches!(component, std::path::Component::Normal(part)
                if part.to_str().is_some_and(vfs::valid_file_name)));
        if !names.iter().all(|name| !name.is_empty() && relative(name)) {
            self.error("Enter relative folder names within the base folder.");
            return;
        }
        let paths: Vec<_> = names.iter().map(|name| base.join(name)).collect();
        let path = paths.last().unwrap().clone();
        let after = match switches.launch.unwrap_or(1) {
            1 => Some(JobAfter::Focus(side, path)),
            2 => Some(JobAfter::OpenCreatedFolder { side, tab: tab.id, directory: tab.loc.clone(), path }),
            _ => None,
        };
        let id = self.start_job(OpRequest { kind: OpKind::CreateDirs(paths), sources: Vec::new(), dest: None, mask: String::new() });
        if let Some(after) = after { self.job_after.insert(id, after); }
        if switches.quiet && let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) { job.quiet_error = true; }
    }

    pub fn rename_local(&mut self, side: Side, from: PathBuf, to: PathBuf, tree: bool) {
        let after = if tree { JobAfter::TreeRenamed(from.clone(), to.clone()) } else { JobAfter::Focus(side, to.clone()) };
        let id = self.start_job(OpRequest { kind: OpKind::Rename(from, to), sources: vec![], dest: None, mask: String::new() });
        self.job_after.insert(id, after);
    }

    pub(crate) fn ctx_clone(&self) -> egui::Context {
        crate::CTX.get().cloned().unwrap_or_default()
    }

    fn poll_jobs(&mut self) {
        let mut finished = Vec::new();
        for (i, job) in self.jobs.iter_mut().enumerate() {
            let p = job.progress();
            if p.admin_request.is_some() || p.conflict.is_some() || p.confirmation.is_some() || p.volume.is_some() {
                job.background = false;
            }
            if p.finished {
                finished.push((i, p));
            }
        }
        let mut play_sound = false;
        for (i, p) in finished.into_iter().rev() {
            let job = self.jobs.remove(i);
            self.transfer_queue.finished(job.id, (!p.cancelled && p.errors.is_empty()).then_some(p.overwrite_mode));
            play_sound |= operation_sound_due(
                job.log_categories,
                p.errors.is_empty() && !p.cancelled && p.files_done > 0,
                p.started.elapsed(),
                self.cfg.operation_sound_seconds,
            );
            if let Err(error) = self.cfg.operation_log.record(job.id, job.log_categories, &p) {
                self.toast(format!("Could not write operation log: {error}"));
            }
            // Unselect what was processed, in whichever panel shows the sources.
            for side in [Side::Left, Side::Right] {
                self.tab_mut(side).unselect_names(&p.done_sources);
            }
            let after = self.job_after.remove(&job.id);
            if let (Some(after), true) = (after, p.errors.is_empty() && !p.cancelled) {
                match after {
                    JobAfter::Sync(mut tool) => {
                        if self.dialog.is_none() {
                            tool.start(&self.ctx_clone());
                            self.dialog = Some(Dialog::Sync(tool));
                        }
                        self.refresh_all();
                        self.reload_trees();
                    }
                    JobAfter::Download(action) => self.run_after(action),
                    JobAfter::TreeCreated(parent, path) => self.tree_created(&parent, &path),
                    JobAfter::TreeRenamed(from, to) => self.tree_renamed(&from, &to),
                    JobAfter::OpenCreatedFolder { side, tab, directory, path } => {
                        if self.tab(side).id == tab && self.tab(side).loc == directory && self.tab(side).loading.is_none() {
                            let previous = self.chain_tabs();
                            let requested = Location::fs(path);
                            self.go(side, requested.clone(), None);
                            let tab = self.tab(side);
                            if tab.loading.as_ref().unwrap_or(&tab.loc) == &requested {
                                self.retarget_button_chain_job(job.id, previous);
                            } else {
                                self.finish_button_chain_job(job.id, false);
                            }
                        } else {
                            self.refresh(side);
                            self.finish_button_chain_job(job.id, false);
                        }
                    }
                    JobAfter::Focus(side, path) => {
                        self.refresh_all();
                        if let Some(dir) = self.tab(side).loc.fs_path()
                            && let Ok(relative) = path.strip_prefix(dir)
                            && let Some(name) = relative.iter().next()
                        {
                            let name = name.to_string_lossy().into_owned();
                            if self.tab(side).loading.is_some() {
                                self.refresh_focus = Some((side, name));
                            } else if let Some(i) = self.tab(side).index_of(&name) {
                                self.tab_mut(side).set_cursor(i);
                            }
                        }
                    }
                }
                self.finish_button_chain_job(job.id, job.completed_chain_step(&p));
                continue;
            }
            self.finish_button_chain_job(job.id, job.completed_chain_step(&p));
            self.refresh_all();
            self.reload_trees();
            if !p.errors.is_empty() && !job.quiet_error {
                let mut text = p.errors.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
                if p.errors.len() > 20 {
                    text.push_str(&format!("\n... and {} more", p.errors.len() - 20));
                }
                self.dialog = Some(Dialog::Message { title: format!("{} - errors", p.title), text, error: true });
            } else if p.cancelled {
                self.toast("Operation cancelled");
            } else if job.background && p.errors.is_empty() {
                self.toast(format!("{} finished", p.title));
            }
        }
        if play_sound && !self.cfg.operation_sound.trim().is_empty() {
            win::play_operation_sound(&self.cfg.operation_sound);
        }
    }

    // ---- background helpers ------------------------------------------------------

    fn calc_dir_sizes(&mut self, side: Side, indices: Vec<usize>) {
        let tab = self.tab(side);
        let loc = tab.loc.clone();
        let wfx=if let Location::Wfx{module,..}=&loc {
            self.cfg.plugins.iter().find(|p|p.enabled && p.kind==crate::plugins::Kind::FileSystem && p.path==**module).cloned().map(|p|(p,self.wfx_context()))
        }else{None};
        if wfx.is_none() && loc.fs_path().is_none() && loc.remote().is_none() && !matches!(loc, Location::Network(Some(_))) {
            return;
        }
        let targets: Vec<_> = indices.into_iter().filter_map(|index| {
            let entry = tab.entries.get(index)?;
            (entry.is_dir && !entry.is_parent && !entry.is_link()
                && !matches!(entry.name.as_str(), "" | "." | "..")
                && !entry.name.contains(['/', '\r', '\n', '\0'])).then(|| (index, Arc::<str>::from(entry.name.as_str())))
        }).collect();
        if targets.is_empty() {
            return;
        }
        let scan = Arc::new(DirSizeScan { tab_id: tab.id, loaded_at: tab.loaded_at, cancel: Arc::default() });
        let ignored = self.ignored.clone();
        self.dir_size_scans.push(DirSizeProgress { scan: scan.clone(), current: Some(targets[0].1.clone()) });
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let result = (|| -> std::io::Result<Option<String>> {
                let mut session = loc.remote()
                    .map(|(conn, _)| crate::remote::JobSession::open_cancellable(conn, scan.cancel.clone()))
                    .transpose()?;
                let mut error = None;
                let mut targets = targets.into_iter().peekable();
                while let Some((index, name)) = targets.next() {
                    scan.cancel.check()?;
                    let target = loc.child_dir(&name);
                    let size = if let (Some((conn, path)), Some(session)) = (target.remote(), &mut session) {
                        crate::remote::directory_bytes(session, conn, path, &ignored)
                            .map(vfs::DirectorySize::Complete)
                    } else if let (Location::Wfx{dir,..},Some((plugin,(runtime,config,prompt))))=(&target,&wfx) {
                        let dir=dir.clone();
                        let name=plugin.name().to_owned();
                        let ignored=ignored.clone();
                        let scan=scan.clone();
                        runtime.run(plugin.clone(),config.clone(),Some(prompt.clone()),move |session|{
                            let mut bytes=0u64;
                            crate::plugins::filesystem::walk(session,&name,&dir,&ignored,12,scan.cancel.flag(),|entry,_,_|{
                                if !entry.is_dir {bytes=bytes.checked_add(entry.size).ok_or(std::io::ErrorKind::InvalidData)?;}
                                Ok(true)
                            })?;
                            Ok(vfs::DirectorySize::Complete(bytes))
                        })
                    } else {
                        vfs::directory_bytes(target.fs_path().expect("a filesystem directory"), scan.cancel.flag(), &ignored)
                    };
                    scan.cancel.check()?;
                    let size = match size {
                        Ok(bytes) => Some(bytes),
                        Err(cause) => {
                            error.get_or_insert_with(|| format!("{name}: {cause}"));
                            None
                        }
                    };
                    let next = targets.peek().map(|(_, name)| name.clone());
                    if tx.send(BgMsg::DirSize { scan: scan.clone(), index, name, size, next }).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
                Ok(error)
            })();
            let error = result.unwrap_or_else(|error| Some(error.to_string()));
            let _ = tx.send(BgMsg::DirSizesDone { scan, error });
            ctx.request_repaint();
        });
    }

    pub(crate) fn counting_folder(&self, side: Side, entry: &FileEntry) -> bool {
        if !entry.is_dir || entry.is_parent {
            return false;
        }
        let tab = self.tab(side);
        self.dir_size_scans.iter().any(|progress| {
            let scan = &progress.scan;
            scan.tab_id == tab.id && scan.loaded_at == tab.loaded_at
                && progress.current.as_deref() == Some(entry.name.as_str())
        })
    }

    fn cancel_dir_sizes(&mut self, tab_id: u64) -> bool {
        let mut cancelled = false;
        self.dir_size_scans.retain(|progress| {
            let scan = &progress.scan;
            if scan.tab_id != tab_id {
                return true;
            }
            scan.cancel.cancel();
            cancelled = true;
            false
        });
        if cancelled {
            self.resort_after_dir_sizes(tab_id);
        }
        cancelled
    }

    fn resort_after_dir_sizes(&mut self, tab_id: u64) {
        if let Some(tab) = self.panels.iter_mut().flat_map(|panel| &mut panel.tabs).find(|tab| tab.id == tab_id)
            && tab.sort.column == vfs::SortColumn::Size
        {
            tab.resort();
        }
    }

    pub(crate) fn invalidate_drive_label(&mut self, letter: char) {
        self.drive_requested.remove(&letter);
        self.request_drive_info(letter);
    }

    pub fn request_drive_info(&mut self, letter: char) {
        if !self.drives.iter().any(|drive| drive.letter == letter) { return; }
        let due = self.drive_requested.get(&letter).is_none_or(|t| t.elapsed() > Duration::from_secs(5));
        if !due {
            return;
        }
        let requested = Instant::now();
        self.drive_requested.insert(letter, requested);
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let root = PathBuf::from(format!("{letter}:\\"));
            let label = win::volume_label(&root);
            let space = win::disk_space(&root);
            let _ = tx.send(BgMsg::DriveInfo { letter, requested, label, space });
            ctx.request_repaint();
        });
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        for tab in self.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
            // Publish a consistent view when both readers have finished.
            if tab.entries.has_readers() {
                // A cancelled reader can exit without sending a result.
                ctx.request_repaint_after(Duration::from_millis(100));
            } else {
                tab.poll_sort();
            }
        }
        self.dir_size_scans.retain(|progress| {
            let scan = &progress.scan;
            let valid = self.panels.iter().flat_map(|panel| &panel.tabs)
                .any(|tab| tab.id == scan.tab_id && tab.loaded_at == scan.loaded_at);
            if !valid {
                scan.cancel.cancel();
            }
            valid
        });
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMsg::WfxRequest(request) => self.wfx_requests.push_back(request),
                BgMsg::WfxDone { side, tab, location, cancel, action } => {
                    use crate::plugins::filesystem::Execution;
                    if let Some(position) = self.wfx_jobs.iter().position(|(_, token, _)| Arc::ptr_eq(token, &cancel)) {
                        let (job, _, mode) = self.wfx_jobs.swap_remove(position);
                        let completed = !cancel.load(Ordering::Relaxed)
                            && matches!(&action, Ok(Execution::Refresh | Execution::RefreshBoth));
                        self.transfer_queue.finished(job, action.is_ok().then_some(mode).flatten());
                        self.finish_button_chain_job(job, completed);
                    }
                    let background=self.wfx_background.iter().any(|c|Arc::ptr_eq(c,&cancel));
                    self.wfx_background.retain(|c|!Arc::ptr_eq(c,&cancel));
                    if matches!(&self.dialog, Some(Dialog::WfxBusy(current)) if Arc::ptr_eq(current, &cancel)) { self.dialog = None; }
                    match action {
                        Ok(Execution::Disconnected(connection)) => {
                            if let Location::Wfx { module, .. } = &location {
                                self.finish_wfx_disconnect(module, &connection);
                            }
                        }
                        _ if !background && (self.tab(side).id != tab || self.tab(side).loc != location) => continue,
                        Ok(Execution::Refresh) => self.refresh(side),
                        Ok(Execution::RefreshBoth) => self.refresh_all(),
                        Ok(Execution::TransferSkipped) => {
                            self.refresh_all();
                            self.toast("Some items were skipped.");
                        }
                        Ok(Execution::Navigate(path)) => match crate::plugins::filesystem::execution_target(&location, &path) {
                            Some(target) => self.go(side, target, None),
                            None => self.error("The WFX plugin returned an invalid destination."),
                        },
                        Ok(Execution::Download) => self.error("This WFX command needs a local copy of the file."),
                        Ok(Execution::MappedFile { path, view }) => {
                            if let Some(builtin)=view {self.open_viewer_with_mode(path,builtin);} else {self.shell_open(&path);}
                        }
                        Ok(Execution::LocalFile { stage, path, view }) => {
                            let _ = stage.keep();
                            if let Some(builtin) = view { self.open_viewer_with_mode(path, builtin); }
                            else { self.shell_open(&path); }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => self.toast("WFX operation cancelled."),
                        Err(error) => self.error(error.to_string()),
                    }
                }
                BgMsg::FtpReply { connection, reply } => {
                    self.ftp_commands.remove(&connection);
                    if self.atab().loc.remote().is_some_and(|(active, _)| active.id == connection) {
                        match reply {
                            Ok((code, text)) => self.dialog = Some(Dialog::Message {
                                title: format!("FTP reply · {code}"), text, error: code >= 400,
                            }),
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => self.toast("FTP command cancelled."),
                            Err(error) => self.error(format!("FTP command: {error}")),
                        }
                    }
                }
                BgMsg::FtpListPrepared(result) => match result {
                    Ok(requests) => {
                        if requests.iter().any(|(request, _)| request.sources.iter().any(|source| matches!(source, Source::Fs(_)))) {
                            self.ftp_list_review.push_back(requests);
                        } else {
                            self.enqueue_ftp_list(requests);
                        }
                    }
                    Err(error) => self.error(error),
                },
                BgMsg::FtpListConnect(request) => self.ftp_list_connections.push_back(*request),
                BgMsg::ShortcutDropped(result) => match result {
                    Ok(path) => {
                        self.refresh_all();
                        self.toast(format!("Created {}", path.file_name().unwrap_or_default().to_string_lossy()));
                    }
                    Err(error) => self.error(format!("Could not create the Internet shortcut: {error}")),
                },
                BgMsg::PathCompletion { field, tab, base, draft, automatic, choices } => {
                    self.completing_path = false;
                    let next = self.next_completion.take();
                    let current_tab = self.tab(field.unwrap_or(self.active));
                    if current_tab.id == tab && current_tab.loc.logical_fs_path() == Some(base.as_path())
                        && self.completion_draft(field) == Some(&draft)
                    {
                        if choices.is_empty() {
                            if !automatic { self.toast("No matching directories"); }
                        } else {
                            let items = choices.into_iter().map(|(label, line)| {
                                PopupItem::new(label, "", Cmd::ApplyCompletedPath(field, line))
                            }).collect();
                            self.open_popup_with_placement(items, PopupPlacement::PathCompletion(field), 0);
                        }
                    }
                    if let Some((field, automatic)) = next {
                        self.complete_directory(ctx, field, automatic);
                    }
                }
                BgMsg::ProfileName(name) => {
                    if let Some(popup) = &mut self.popup
                        && let PopupPlacement::Places(side) = popup.placement
                        && let Some(item) = popup.items.iter_mut().find(|item| item.cmd == Some(Cmd::OpenPlace(side, win::places::PROFILE)))
                    {
                        item.label.clone_from(&name);
                    }
                    self.profile_name = Some(name);
                }
                BgMsg::DirSize { scan, index, name, size, next } => {
                    if !scan.cancel.is_cancelled()
                        && let Some(progress) = self.dir_size_scans.iter_mut()
                            .find(|progress| Arc::ptr_eq(&progress.scan, &scan))
                        && let Some(tab) = self.panels.iter_mut().flat_map(|panel| &mut panel.tabs)
                            .find(|tab| tab.id == scan.tab_id && tab.loaded_at == scan.loaded_at)
                    {
                        progress.current = next;
                        tab.set_directory_size(index, &name, size);
                    }
                }
                BgMsg::DirSizesDone { scan, error } => {
                    self.dir_size_scans.retain(|progress| !Arc::ptr_eq(&progress.scan, &scan));
                    if !scan.cancel.is_cancelled()
                        && self.panels.iter().flat_map(|panel| &panel.tabs)
                            .any(|tab| tab.id == scan.tab_id && tab.loaded_at == scan.loaded_at)
                    {
                        self.resort_after_dir_sizes(scan.tab_id);
                        if let Some(error) = error && self.atab().id == scan.tab_id {
                            self.toast(format!("Could not calculate some folder sizes: {error}"));
                        }
                    }
                }
                BgMsg::DriveInfo { letter, requested, label, space } => {
                    if self.drive_requested.get(&letter) != Some(&requested) { continue; }
                    let extra = DriveExtra { label, space };
                    if let Some(popup) = &mut self.popup
                        && let PopupPlacement::Drive(side) = popup.placement
                        && let Some(item) = popup.items.iter_mut().find(|item| item.cmd == Some(Cmd::GotoDrive(side, letter)))
                    {
                        *item = PopupItem::drive(side, letter, Some(&extra));
                    }
                    self.drive_extra.insert(letter, extra);
                }
                BgMsg::Occupied { cancel, report } => {
                    if Arc::ptr_eq(&cancel, &self.size_cancel)
                        && let Some(Dialog::Occupied { result, .. }) = &mut self.dialog
                    {
                        *result = Some(report);
                    }
                }
                BgMsg::ArchivesTested { text, passed, errors } => {
                    let title = "Test archives";
                    self.log_summary(crate::operation_log::ARCHIVES, crate::operation_log::Summary {
                        title, completed: passed, total: passed + errors as u64, bytes: 0, errors, cancelled: false,
                    });
                    self.dialog = Some(Dialog::Message { title: title.into(), text, error: errors != 0 });
                }
                BgMsg::Listed(reply) => self.finish_listing(reply),
                BgMsg::NetworkSeed { tab_id, generation, entries, focus } => {
                    let opts = self.list_opts();
                    if let Some(tab) = self.panels.iter_mut().flat_map(|panel| &mut panel.tabs).find(|tab| tab.id == tab_id)
                        && tab.listing_generation == generation && tab.loading.as_ref() == Some(&tab.loc)
                        && tab.entries.iter().all(|e| e.is_parent)
                    {
                        tab.finish_refresh(Ok((entries, None)), opts, &mut self.zips);
                        if let Some(index) = focus.as_deref().and_then(|name| tab.index_of(name)) {
                            tab.set_cursor(index);
                        }
                    }
                }
                BgMsg::Connected { attempt, req, result } => self.finish_connect(attempt, *req, result),
                BgMsg::RemoteDone { side, focus, error } => {
                    self.log_summary(crate::operation_log::REMOTE, crate::operation_log::Summary {
                        title: "Server file operation", completed: u64::from(error.is_none()), total: 1,
                        bytes: 0, errors: usize::from(error.is_some()), cancelled: false,
                    });
                    if let Some(e) = error {
                        self.error(e);
                    }
                    self.refresh_focus = focus.map(|f| (side, f));
                    self.refresh(side);
                }
                BgMsg::RemoteEditPrepared { conn, dir, result } => self.finish_remote_edit(conn, dir, result),
                BgMsg::NestedPanel(side, new_tab, member, result) => {
                    use std::os::windows::fs::OpenOptionsExt;
                    let staged = result.and_then(|file| {
                        let file = file.ok_or(std::io::ErrorKind::NotFound)?;
                        // Prevent edits to a detached copy from appearing to modify the original.
                        let lock = std::fs::OpenOptions::new().read(true).share_mode(1).open(file.path())?;
                        Ok((lock, file))
                    });
                    match staged {
                        Ok((lock, file)) => {
                            let archive = file.path().to_path_buf();
                            self.nested_panels.push((lock, file));
                            let inner = member.to_string_lossy().into_owned();
                            if let Some((dir, name)) = (Location::Archive { archive, inner }).parent() {
                                if new_tab { self.open_new_tab(side, dir, Some(&name), true, None); }
                                else { self.go(side, dir, Some(&name)); }
                                self.toast("Nested archive opened read-only.");
                            }
                        }
                        Err(error) => self.error(error.to_string()),
                    }
                }
                BgMsg::NestedViewReady(path, result) => match result {
                    Ok(file) => self.show_viewer_file(path, file, None),
                    Err(error) => self.error(format!("{}: {error}", path.display())),
                },
                BgMsg::FilteredSelection { tab_id, loaded_at, generation, request, rows, select, failures } => {
                    if !Arc::ptr_eq(&request, &self.selection_cancel) || request.load(std::sync::atomic::Ordering::Relaxed) {
                        continue;
                    }
                    self.selection_result = Some(false);
                    if failures != 0 {
                        self.error(format!("Selection was not changed. Could not read {failures} item(s)."));
                    } else if let Some(tab) = self.panels.iter_mut().flat_map(|panel| &mut panel.tabs)
                        .find(|tab| tab.id == tab_id && tab.loaded_at == loaded_at && tab.listing_generation == generation
                            && tab.loading.is_none())
                    {
                        let (count, _) = tab.entries.mark(|entry| {
                            (entry.selected.get() != select && rows.contains(&(entry.name.clone(), entry.full_path.clone()))).then_some(select)
                        });
                        self.selection_result = Some(!select || !rows.is_empty());
                        self.toast(format!("{} {count} item(s)",
                            if select { "Selected" } else { "Unselected" }));
                    }
                }
                BgMsg::DirectoryComparison { tabs, request, roots } => {
                    if !Arc::ptr_eq(&request, &self.selection_cancel) || request.load(Ordering::Relaxed) {
                        continue;
                    }
                    self.selection_result = Some(false);
                    let sides = [Side::Left, Side::Right];
                    if tabs != sides.map(|side| (self.tab(side).id, self.tab(side).listing_generation)) {
                        continue;
                    }
                    let Some(roots) = roots else {
                        self.error("Directory comparison was incomplete. Selection was preserved.");
                        continue;
                    };
                    self.clear_directory_comparison();
                    let mut counts = [0; 2];
                    for (side, roots) in sides.into_iter().zip(roots) {
                        self.tab_mut(side).entries.mark(|entry| {
                            let selected = roots.contains(&entry.name.to_lowercase());
                            counts[side.index()] += usize::from(selected);
                            Some(selected)
                        });
                    }
                    self.selection_result = Some(counts[self.active.index()] != 0);
                    self.toast(format!("Compare: {} item(s) left, {} right", counts[0], counts[1]));
                }
            }
        }
        self.check_remote_edits();
        if let Some((side, name)) = self.refresh_focus.clone() {
            // Select the renamed/created entry once the re-read arrived.
            if self.tab(side).loading.is_none() {
                self.refresh_focus = None;
                if let Some(i) = self.tab(side).index_of(&name) {
                    self.tab_mut(side).set_cursor(i);
                }
            }
        }
        let sides = [Side::Left, Side::Right];
        let can_refresh = !self.cfg.refresh.foreground_only || ctx.input(|input| input.focused);
        let ready = sides.map(|side| can_refresh && self.tab(side).loading.is_none() && self.rename.as_ref().is_none_or(|r| r.side != side));
        let mut refreshed_drive = None;
        for (side, dirty) in sides.into_iter().zip(self.watcher.poll(ready)) {
            if !dirty { continue; }
            if self.cfg.refresh.update_header && let Some(letter) = self.tab(side).loc.drive_letter()
                && refreshed_drive != Some(letter)
            {
                self.invalidate_drive_label(letter);
                refreshed_drive = Some(letter);
            }
            self.refresh_panel(side, ListingTarget::Watch);
        }
        self.icons.poll(ctx);
        if let Some(result) = self.thumbs.poll(ctx, self.cfg.thumbnails.memory_mib) {
            match result {
                Ok(()) => self.toast("Thumbnail disk cache cleared."),
            Err(error) => self.toast(format!("Could not clear thumbnail disk cache: {error}")),
            }
        }
        for t in &mut self.trees {
            t.poll(ctx);
        }
        self.poll_jobs();
        self.content_cache.poll();
        if self.dialog.is_none() && let Some(request) = self.ftp_list_connections.pop_front() {
            self.start_connect(request);
        }
        if self.dialog.is_none() && let Some(requests) = self.ftp_list_review.pop_front() {
            let mut text = requests.iter().take(12).map(|(request, _)| crate::transfer_queue::description(request))
                .collect::<Vec<_>>().join("\n");
            if requests.len() > 12 { text.push_str(&format!("\n{} more operations", requests.len() - 12)); }
            self.dialog = Some(Dialog::Confirm {
                title: "Run download list".into(), text: format!("Run these {} file operations?\n\n{text}", requests.len()),
                action: ConfirmAction::RunDownloadList(requests),
            });
        }
        if self.dialog.is_none() && let Some((ticket, request)) = self.transfer_queue.next() {
            let id = match request {
                crate::transfer_queue::Request::File(request, behavior) =>
                    Some(self.start_job_with_control(request, Some(self.transfer_queue.control.clone()), behavior)),
                crate::transfer_queue::Request::Wfx(transfer) => self.start_wfx_transfer(*transfer, true),
            };
            self.transfer_queue.active = id;
            self.update_button_chain_ticket(ticket, id);
        }
        if let Some(t) = &self.toast {
            if t.at.elapsed() > Duration::from_secs(4) {
                self.toast = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        if !self.atab().entries.has_readers() { self.poll_quick(); }
        if let Some(q) = &self.quick {
            if !q.sticky && q.pending.is_none() && q.last.elapsed() > Duration::from_millis(1200) {
                self.quick = None;
            } else if !q.sticky {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    // ---- theme -------------------------------------------------------------------

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let dark = match self.cfg.theme {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => ctx.system_theme() == Some(egui::Theme::Dark),
        };
        if self.applied_dark == Some(dark) {
            // winit can reset the title bar to the system theme when the window
            // is restored or moved between monitors, so assert it again.
            if let Some(h) = self.hwnd {
                win::set_dark_title_bar(h, dark);
            }
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
            egui::SystemTheme::Dark
        } else {
            egui::SystemTheme::Light
        }));
        self.applied_dark = Some(dark);
        self.dark = dark;
        self.pal = if dark { Palette::dark() } else { Palette::light() };
        let visuals = self.pal.visuals();
        ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
        ctx.set_visuals_of(egui::Theme::Light, visuals);
        ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        if let Some(h) = self.hwnd {
            win::set_dark_title_bar(h, dark);
        }
        self.preview = None;
    }

    /// Forces the theme to be re-evaluated (after the options changed).
    pub fn reapply_theme(&mut self) {
        self.applied_dark = None;
    }

    // ---- input ---------------------------------------------------------------------

    fn dismiss_main_menu(&mut self) {
        self.menu_focus = None;
        if self.popup.as_ref().is_some_and(|popup| popup.menu.is_some()) {
            self.popup = None;
        }
    }

    fn handle_menu_input(&mut self, ctx: &egui::Context, raw_keys: &[win::RawKey]) -> bool {
        let open = self.popup.as_ref().and_then(|popup| popup.menu);
        if !ctx.input(|i| i.focused) {
            self.dismiss_main_menu();
            return false;
        }
        if open.is_none() && !self.main_input_available() {
            self.menu_focus = None;
            return false;
        }

        let mut f10 = false;
        ctx.input_mut(|i| i.events.retain(|event| {
            if let Event::Key { key: Key::F10, modifiers, pressed: true, repeat, .. } = event
                && modifiers.is_none()
            {
                f10 |= !repeat;
                return false;
            }
            true
        }));
        let alt_tapped = raw_keys.iter().filter(|&&key| key == win::RawKey::MENU_TOGGLE).count() % 2 != 0;
        if alt_tapped || f10 {
            let active = self.menu_focus.is_some() || open.is_some();
            self.popup = None;
            self.menu_focus = (!active).then_some(0);
        }
        if self.popup.is_some() || self.menu_focus.is_some() {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if self.popup.is_some() {
            return false;
        }
        let Some(index) = self.menu_focus else { return alt_tapped || f10 };
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.menu_focus = None;
            return false;
        }

        let mut focus = Some(index);
        let mut show = None;
        ctx.input_mut(|i| i.events.retain(|event| match event {
            Event::Key { key, modifiers, pressed: true, .. } => {
                if let Some(index) = focus {
                    if modifiers.is_none() {
                        let count = self.menu_count();
                        match key {
                            Key::ArrowLeft => focus = Some((index + count - 1) % count),
                            Key::ArrowRight => focus = Some((index + 1) % count),
                            Key::ArrowUp | Key::ArrowDown | Key::Enter => show = Some(index),
                            Key::Escape => focus = None,
                            _ => show = letter_of(*key).and_then(|letter| self.menu_accelerator(letter)),
                        }
                    } else if modifiers.alt && !modifiers.ctrl && !modifiers.shift {
                        show = letter_of(*key).and_then(|letter| self.menu_accelerator(letter));
                    }
                }
                false
            }
            Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut => false,
            _ => true,
        }));
        self.menu_focus = focus;
        if let Some(index) = show.filter(|_| focus.is_some()) {
            self.open_main_menu(index);
        }
        true
    }

    fn handle_input(&mut self, ctx: &egui::Context, raw_keys: &[win::RawKey]) {
        if win::take_title_bar_press() {
            self.dismiss_main_menu();
            return;
        }
        if !self.cfg.show_cmdline && self.focus == MainFocus::CommandLine {
            self.focus = MainFocus::Panel;
        }
        if crate::ui::command_line_menu_open(ctx) {
            return;
        }
        if self.handle_menu_input(ctx, raw_keys) {
            self.bar_focus = None;
            return;
        }
        if self.handle_bar_keys(ctx) { return; }
        if self.quick_view && self.panel_preview.wlx.take_input().is_some() {
            self.exec(ctx, Cmd::QuickView);
            return;
        }
        if self.quick_view && self.main_input_available() && crate::quick_preview::WindowState::focused(ctx) {
            let separate = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
            if ctx.input_mut(|input| input.consume_key(separate, Key::Q)) {
                self.exec(ctx, Cmd::QuickViewSeparate);
            } else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, Key::Q)) {
                self.exec(ctx, Cmd::QuickView);
            } else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Tab)) {
                ctx.memory_mut(|memory| {
                    if let Some(id) = memory.focused() { memory.surrender_focus(id); }
                });
            }
            return;
        }
        let main_input = self.main_input_available();
        if main_input {
            // egui schedules directional widget navigation before our event handler runs.
            ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            // A header or tab can switch the active panel before keyboard input resumes.
            if self.quick.is_some() && ctx.input(|i| i.pointer.any_pressed())
                && ctx.pointer_interact_pos().is_some_and(|p| !self.list_rects[self.active.index()].contains(p))
            {
                self.close_quick();
            }
            if self.cfg.show_cmdline && ctx.input(|i| i.pointer.any_pressed())
                && let Some(field) = ctx.read_response(egui::Id::unique("cmdline"))
            {
                if ctx.pointer_interact_pos().is_some_and(|p| field.rect.contains(p)) {
                    self.focus = MainFocus::CommandLine;
                } else if self.focus == MainFocus::CommandLine {
                    self.focus = MainFocus::Panel;
                }
            }
        }
        let file_keys = self.file_keys_active(ctx);

        let in_tree = main_input && self.focused_tree().is_some();
        let history_input_allowed = ctx.input(|i| i.focused)
            && !self.drag.as_ref().is_some_and(|drag| drag.active);
        for &rk in raw_keys {
            if !main_input {
                continue;
            }
            if matches!(rk, win::RawKey::BROWSER_BACK | win::RawKey::BROWSER_FORWARD) {
                if history_input_allowed {
                    self.close_quick();
                    self.pending.push(if rk == win::RawKey::BROWSER_BACK { Cmd::HistoryBack } else { Cmd::HistoryForward });
                }
                continue;
            }
            if !file_keys {
                // Scripted keys and keys queued just before a focus change bypass winit.
                if !rk.ctrl && !rk.alt && let Some(symbol) = rk.numpad_symbol() {
                    ctx.input_mut(|i| i.events.push(Event::Text(symbol.into())));
                }
                continue;
            }
            let shift_delete = rk.is_shift_delete();
            if !in_tree {
                let key = match rk.vk { 0x43 => Some(Key::C), 0x58 => Some(Key::X), 0x56 => Some(Key::V), _ if shift_delete => Some(Key::Delete), _ => None };
                let mods = Modifiers { ctrl: rk.ctrl, shift: rk.shift, alt: rk.alt, ..Modifiers::NONE };
                if let Some(command) = key.and_then(|key| self.panel_shortcut(key, mods)) {
                    self.close_quick();
                    self.pending.push(command);
                    continue;
                }
            }
            if in_tree {
                let action = match rk.vk {
                    win::VK_NUM_PLUS if !rk.ctrl && !rk.alt => Some(TreeAction::Expand),
                    win::VK_NUM_MINUS if !rk.ctrl && !rk.alt => Some(TreeAction::Collapse),
                    0x43 => Some(TreeAction::ClipCopy),
                    0x58 => Some(TreeAction::ClipCut),
                    0x56 => Some(TreeAction::ClipPaste),
                    _ if shift_delete => Some(TreeAction::Delete { permanent: true }),
                    _ => None,
                };
                self.tree_actions.extend(action);
                continue;
            }
            let cmd = match rk.vk {
                win::VK_NUM_PLUS if rk.ctrl => Some(Cmd::SelectAll),
                win::VK_NUM_PLUS if rk.alt => Some(Cmd::SelectSameExt),
                win::VK_NUM_PLUS => Some(Cmd::SelectGroup),
                win::VK_NUM_MINUS if rk.ctrl => Some(Cmd::UnselectAll),
                win::VK_NUM_MINUS if rk.alt => Some(Cmd::UnselectSameExt),
                win::VK_NUM_MINUS => Some(Cmd::UnselectGroup),
                win::VK_NUM_STAR => Some(Cmd::InvertSelection),
                win::VK_NUM_SLASH => Some(Cmd::RestoreSelection),
                0x43 => Some(Cmd::ClipCopy),
                0x58 => Some(Cmd::ClipCut),
                0x56 if self.quick.as_ref().is_some_and(|q| q.sticky) => {
                    if let Some(text) = win::clipboard_text() {
                        ctx.input_mut(|i| i.events.push(Event::Paste(text)));
                    }
                    None
                }
                0x56 => Some(Cmd::ClipPaste),
                _ if shift_delete => Some(Cmd::DeleteNow),
                _ => None,
            };
            if let Some(c) = cmd {
                self.close_quick();
                self.pending.push(c);
            }
        }
        let mut kc = KeyCtx { editing: self.focus == MainFocus::CommandLine, brief: !self.atab().view.detailed() };
        if !main_input {
            if self.dialog.is_none() && let Some(PopupPlacement::PathCompletion(field)) = self.popup.as_ref().map(|p| p.placement)
                && ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Paste(_)))
                    || i.key_pressed(Key::Backspace) || i.key_pressed(Key::Delete) || self.cfg.complete_tab == 0 && i.key_pressed(Key::Tab))
            {
                self.popup = None;
                if field.is_some() {
                    if let Some(edit) = &mut self.path_edit {
                        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("path-edit", edit.side.index()))));
                    }
                } else if ctx.input(|i| i.key_pressed(Key::Tab)) {
                    self.focus = MainFocus::Panel;
                } else {
                    self.focus_command_line(ctx);
                }
                return;
            }
            if self.dialog.is_none() && let Some(popup) = &self.popup
                && matches!(popup.placement, PopupPlacement::CommandHistory)
                && ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Paste(_)))
                    || i.key_pressed(Key::Backspace) || i.key_pressed(Key::Delete))
            {
                // Let TextEdit apply this same event to the selected history entry.
                let line = popup.items[popup.sel].label.clone();
                self.popup = None;
                self.accept_history_entry(ctx, line);
                return;
            }
            if self.dialog.is_none() && self.popup.as_ref().is_some_and(|p| matches!(p.placement, PopupPlacement::Drive(_))) {
                let mut target = None;
                ctx.input_mut(|input| input.events.retain(|event| {
                    if let Event::Key { key, modifiers, pressed: true, repeat, .. } = *event
                        && let Some(Cmd::DriveMenu(side)) = map_key(key, modifiers, kc)
                    {
                        if !repeat {
                            target = Some(side);
                        }
                        return false;
                    }
                    true
                }));
                if let Some(side) = target {
                    self.open_drive_menu(side);
                }
            }
            return;
        }
        if let Some((t, _)) = self.focused_tree() {
            let actions = self.tree_keys(ctx, t);
            self.tree_actions.extend(actions);
        }

        // Left/Right move the cursor in the column-based views.
        let qs_mode = self.cfg.quick_search;
        let letters_mode = matches!(qs_mode, QuickSearchMode::Letters | QuickSearchMode::LettersDialog);
        let mut cmds = Vec::new();
        let mut eat_space = false;
        let mut eat_alt_text: Option<char> = None;
        let mut quick_chars = String::new();
        let mut quick_back = false;
        let mut quick_nav: isize = 0;
        let mut quick_edit: Option<QuickEdit> = None;
        let mut close_quick = false;
        let mut escape = false;
        let quick_open = self.quick.is_some();
        let searching = self.quick.as_ref().is_some_and(QuickSearch::searching);
        let cmdline_visible = self.cfg.show_cmdline;
        let ignore_empty_tab = self.cfg.complete_tab == 2;
        let mut open_cmdline_menu = false;
        let mut edit_pending = false;
        let quick_sticky = self.quick.as_ref().is_some_and(|q| q.sticky);

        ctx.input_mut(|i| {
            i.events.retain_mut(|ev| match ev {
                Event::Key { key, pressed: true, repeat, modifiers: m, .. } => {
                    // Use the editor's word deletion so selection and undo work as usual.
                    if kc.editing && *key == Key::T && m.ctrl && !m.alt && !m.shift {
                        *key = Key::Delete;
                        edit_pending = true;
                        return true;
                    }
                    let key = *key;
                    if kc.editing && key == Key::Tab && m.is_none() && ignore_empty_tab {
                        return false;
                    }
                    let navigation = m.ctrl && !m.alt && ((m.shift && matches!(key, Key::P | Key::O)) || (!m.shift && key == Key::Comma));
                    if navigation {
                        eat_alt_text = if key == Key::Comma { Some(',') } else { letter_of(key) };
                        if *repeat || quick_open || self.drag.is_some() || self.focused_tree().is_some_and(|(t, _)| self.trees[t].quick.is_some()) {
                            return false;
                        }
                        let binding = self.panel_shortcut(key, *m);
                        if !kc.editing && !in_tree || matches!(binding, Some(Cmd::CommandPalette | Cmd::CmdCopyTargetPath | Cmd::Options)) {
                            if let Some(cmd) = binding.or_else(|| map_key(key, *m, kc)) { cmds.push(cmd); }
                            return false;
                        }
                    }
                    if file_keys && !in_tree && !kc.editing && key != Key::Escape
                        && (!quick_open || key == Key::F2 && m.is_none())
                        && let Some(command) = self.panel_shortcut(key, *m)
                        && (!quick_open || matches!(command, Cmd::OpenStartMenu | Cmd::Reread))
                    {
                        if !*repeat { cmds.push(command); }
                        close_quick |= quick_open;
                        eat_alt_text = letter_of(key);
                        return false;
                    }
                    if file_keys && !in_tree && !kc.editing && !quick_open && m.ctrl && !m.alt
                        && self.atab().view == ViewMode::Thumbs
                        && (matches!(key, Key::Plus | Key::Equals) || !m.shift && matches!(key, Key::Minus | Key::Num0))
                    {
                        cmds.push(Cmd::ThumbnailZoom { increase: key != Key::Minus, percent: (key == Key::Num0).then_some(100) });
                        return false;
                    }
                    // Quick search box keys.
                    if quick_open {
                        // Never open, select or delete an old row while new matches are pending.
                        if searching && !matches!(key, Key::Escape | Key::Backspace | Key::Space)
                            && !is_typing_key(key) { return false; }
                        match key {
                            Key::Backspace => {
                                quick_back = true;
                                return false;
                            }
                            Key::ArrowUp if !m.any() => {
                                quick_nav -= 1;
                                return false;
                            }
                            Key::ArrowDown if !m.any() => {
                                quick_nav += 1;
                                return false;
                            }
                            // Esc only closes the box: a filter stays until Esc in the panel.
                            Key::Escape => {
                                close_quick = true;
                                return false;
                            }
                            Key::Enter => {
                                close_quick = true;
                                cmds.push(Cmd::Open);
                                return false;
                            }
                            Key::S if m.ctrl && !m.alt && !m.shift => {
                                quick_edit = Some(QuickEdit::ToggleFilter);
                                return false;
                            }
                            Key::Y | Key::Z if m.ctrl && !m.alt && !m.shift => {
                                quick_edit = Some(QuickEdit::Clear);
                                return false;
                            }
                            Key::W if m.ctrl && !m.alt && !m.shift => {
                                quick_edit = Some(QuickEdit::DeleteWord);
                                return false;
                            }
                            // Insert selects the file and moves on; the box stays open.
                            Key::Insert if !m.any() => {}
                            // In the search box a space is part of the text (it arrives as text).
                            Key::Space if quick_sticky && !m.any() => return false,
                            _ if is_typing_key(key) && (m.ctrl && m.alt || m.alt && !m.ctrl || !m.any() || m.shift_only()) => {}
                            _ => close_quick = true,
                        }
                    }
                    // Alt+letter opens the main menus (unless Alt+letters is the quick search key).
                    if m.alt && !m.ctrl && !m.shift && qs_mode != QuickSearchMode::Alt && !quick_open {
                        if let Some(i) = letter_of(key).and_then(|letter| self.menu_accelerator(letter)) {
                            cmds.push(Cmd::MenuOpen(i));
                            eat_alt_text = letter_of(key);
                            return false;
                        }
                    }
                    // Ctrl+Alt+letter / Alt+letter quick search.
                    if let Some(c) = letter_of(key) {
                        let trigger = match qs_mode {
                            QuickSearchMode::CtrlAlt => m.ctrl && m.alt && !m.shift,
                            QuickSearchMode::Alt => m.alt && !m.ctrl,
                            _ => false,
                        };
                        if trigger && !kc.editing {
                            quick_chars.push(c);
                            eat_alt_text = Some(c);
                            return false;
                        }
                    }
                    if key == Key::Escape {
                        escape = true;
                        return false;
                    }
                    if let Some(c) = map_key(key, *m, kc) {
                        if matches!(key, Key::BrowserBack | Key::BrowserForward) && (*repeat || !history_input_allowed) {
                            return false;
                        }
                        if let Cmd::ContextMenu { extended } = c {
                            if *repeat {
                                return false;
                            }
                            if kc.editing {
                                open_cmdline_menu = true;
                                return false;
                            }
                            // TrackPopupMenuEx can consume key-up. The native hook filters held keys.
                            i.keys_down.remove(&key);
                            if in_tree {
                                self.tree_actions.push(TreeAction::ContextMenu { at: None, extended });
                                return false;
                            }
                        }
                        if c == Cmd::FocusCmdLine {
                            kc.editing = cmdline_visible;
                            return false;
                        }
                        if kc.editing && matches!(c, Cmd::FocusPanel | Cmd::ToggleTreeFocus | Cmd::DriveMenu(_)) {
                            kc.editing = false;
                            if c == Cmd::FocusPanel {
                                return false;
                            }
                        }
                        if key == Key::Space {
                            eat_space = true;
                        }
                        cmds.push(c);
                        return false;
                    }
                    edit_pending |= kc.editing;
                    true
                }
                Event::PointerButton { button: button @ (egui::PointerButton::Extra1 | egui::PointerButton::Extra2), pressed, .. } => {
                    if !*pressed && history_input_allowed {
                        close_quick = true;
                        cmds.push(if *button == egui::PointerButton::Extra1 { Cmd::HistoryBack } else { Cmd::HistoryForward });
                    }
                    false
                }
                Event::Text(t) => {
                    if eat_space && t == " " {
                        eat_space = false;
                        return false;
                    }
                    if eat_alt_text.is_some_and(|c| t.eq_ignore_ascii_case(&c.to_string())) {
                        eat_alt_text = None;
                        return false;
                    }
                    if quick_open && !t.is_empty() {
                        quick_chars.push_str(t);
                        return false;
                    }
                    if letters_mode && !kc.editing && t.chars().all(|c| !c.is_control()) {
                        quick_chars.push_str(t);
                        return false;
                    }
                    // AltGr / Ctrl+Alt produce text too; don't let it reach the command line
                    // when it started a quick search.
                    if !quick_chars.is_empty() && qs_mode == QuickSearchMode::CtrlAlt {
                        return false;
                    }
                    kc.editing |= cmdline_visible && !t.is_empty();
                    edit_pending |= kc.editing;
                    true
                }
                Event::Paste(text) if quick_sticky && !kc.editing => {
                    quick_chars.push_str(text.lines().next().unwrap_or_default());
                    false
                }
                Event::Paste(_) | Event::Cut | Event::Copy => {
                    edit_pending |= kc.editing;
                    true
                }
                _ => true,
            });
        });
        // A final keystroke and the arrow leaving the field can share a frame.
        // Let TextEdit consume the edits before returning control to the panel.
        if kc.editing || edit_pending {
            if self.focus != MainFocus::CommandLine {
                self.focus_command_line(ctx);
            }
            if !kc.editing {
                cmds.insert(0, Cmd::FocusPanel);
            }
        } else if self.focus == MainFocus::CommandLine {
            self.focus = MainFocus::Panel;
        }
        if open_cmdline_menu {
            crate::ui::request_command_line_menu(ctx);
        }

        if let Some(edit) = quick_edit {
            self.quick_edit(edit);
        }
        if close_quick {
            self.close_quick();
        }
        if quick_back {
            self.quick_backspace();
        }
        if !quick_chars.is_empty() {
            self.quick_type(&quick_chars);
        }
        if quick_nav != 0
            && let Some(q) = &mut self.quick
        {
            q.last = Instant::now();
            let text = q.text.clone();
            self.quick_search_find(&text, quick_nav);
        }
        if escape {
            if self.focus == MainFocus::CommandLine {
                self.cmdline.clear();
                self.cmd_recall = None;
                self.focus = MainFocus::Panel;
            } else if matches!(self.atab().loading, Some(Location::Archive { .. }))
                || self.atab().listing_cancel.is_some() && (!self.atab().branch || self.atab().loading.as_ref() != Some(&self.atab().loc))
            {
                self.atab_mut().cancel_listing();
            } else if self.atab_mut().cancel_listing() {
                self.atab_mut().branch = false;
                self.refresh(self.active);
                self.toast("Branch scan cancelled");
            } else if self.atab().loading.is_some() {
                // Stop waiting for a slow drive; the result will be ignored.
                self.atab_mut().loading = None;
            } else if self.quick.is_some() {
                self.close_quick();
            } else if self.cancel_dir_sizes(self.atab().id) {
                self.toast("Folder size calculation cancelled");
            } else if !self.atab().search_text.is_empty() {
                self.clear_search_filter(self.active);
            } else if self.cfg.show_cmdline && !self.cmdline.is_empty() {
                self.cmdline.clear();
                self.cmd_recall = None;
            } else if self.atab().branch {
                self.pending.push(Cmd::BranchView);
            }
        }
        if !cmds.is_empty() {
            if self.quick.as_ref().is_some_and(|q| !q.sticky) {
                self.quick = None;
            }
        }
        self.pending.extend(cmds);
    }

    /// Takes the keys a focused separate tree uses; the rest go on to the
    /// panel handling (menus, Ctrl shortcuts, Tab...).
    fn tree_keys(&mut self, ctx: &egui::Context, t: usize) -> Vec<TreeAction> {
        use TreeAction as A;
        let quick_open = self.trees[t].quick.is_some();
        let qs_mode = self.cfg.quick_search;
        let mut actions = Vec::new();
        let mut eat_space = false;
        let mut eat_text = false;
        ctx.input_mut(|i| {
            let mods = i.modifiers;
            i.events.retain(|ev| match ev {
                Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let (none, shift, alt) = (!m.any(), m.shift_only(), m.alt && !m.ctrl && !m.shift);
                    let action = match key {
                        Key::ArrowUp if none && quick_open => A::QuickStep(-1),
                        Key::ArrowDown if none && quick_open => A::QuickStep(1),
                        Key::ArrowUp if none => A::Cursor(-1),
                        Key::ArrowDown if none => A::Cursor(1),
                        Key::PageUp if none => A::Page(-1),
                        Key::PageDown if none => A::Page(1),
                        Key::Home if none => A::First,
                        Key::End if none => A::Last,
                        Key::ArrowLeft if none => A::Left,
                        Key::ArrowRight if none => A::Right,
                        Key::Enter if none => {
                            if quick_open {
                                actions.push(A::QuickClose);
                            }
                            A::Open
                        }
                        Key::Enter if alt => A::Properties,
                        Key::Space if none && !quick_open => {
                            eat_space = true;
                            A::Toggle
                        }
                        Key::Backspace if none && quick_open => A::QuickBack,
                        Key::Escape if quick_open => A::QuickClose,
                        Key::Delete | Key::F8 if none => A::Delete { permanent: false },
                        Key::Delete | Key::F8 if shift => A::Delete { permanent: true },
                        Key::F5 if none => A::Transfer { mv: false },
                        Key::F6 if none => A::Transfer { mv: true },
                        Key::F6 if shift => A::Rename,
                        Key::F7 if none => A::MkDir,
                        Key::F2 if none => A::Reload,
                        _ => {
                            // Ctrl+Alt+letter / Alt+letter quick search, as in the panels.
                            let trigger = match qs_mode {
                                QuickSearchMode::CtrlAlt => m.ctrl && m.alt && !m.shift,
                                QuickSearchMode::Alt => m.alt && !m.ctrl,
                                _ => false,
                            };
                            match letter_of(*key).filter(|_| trigger) {
                                Some(c) => {
                                    eat_text = true;
                                    A::QuickText(c.to_string())
                                }
                                None => return true,
                            }
                        }
                    };
                    actions.push(action);
                    false
                }
                Event::Text(text) => {
                    if eat_space && text == " " {
                        eat_space = false;
                        return false;
                    }
                    if eat_text {
                        return false;
                    }
                    // Plain typing searches the tree (Alt/Ctrl text belongs to menus).
                    if mods.alt || mods.ctrl || text.is_empty() || text.chars().any(char::is_control) {
                        return true;
                    }
                    actions.push(A::QuickText(text.clone()));
                    false
                }
                _ => true,
            });
        });
        actions
    }

    fn quick_match(&self) -> QuickMatch {
        QuickMatch { beginning: self.cfg.quick_search_beginning, exact_end: self.cfg.quick_search_exact_end }
    }

    /// Opens the quick search box, as TC's cm_QuickFilter (`filter` on),
    /// cm_QuickSearch (off) and cm_ShowQuickSearch (unchanged). Without `text`
    /// an open box keeps its text and a new one starts with the active filter.
    fn open_quick(&mut self, filter: Option<bool>, text: Option<String>) {
        if let Some(f) = filter {
            self.cfg.filter_while_searching = f;
            if !f {
                self.clear_search_filter(self.active);
            }
        }
        let text = match (text, &self.quick) {
            (Some(t), _) => t,
            (None, Some(q)) => q.text.clone(),
            (None, None) if self.cfg.filter_while_searching => self.atab().search_text.clone(),
            (None, None) => String::new(),
        };
        self.focus = MainFocus::Panel;
        self.quick = Some(QuickSearch { text, last: Instant::now(), sticky: true, pending: None });
        self.quick_apply();
    }

    /// Closes the box; a filter it set stays on the panel.
    pub fn close_quick(&mut self) {
        if self.quick.take().is_some() {
            let text = &self.atab().search_text;
            if !text.is_empty() {
                self.last_filter = text.clone();
            }
        }
    }

    /// Removes the quick search filter of a panel.
    fn clear_search_filter(&mut self, side: Side) {
        let m = self.quick_match();
        let tab = self.tab_mut(side);
        if !tab.search_text.is_empty() {
            let text = tab.search_text.clone();
            tab.set_search_text(String::new(), m);
            self.last_filter = text;
        }
    }

    /// Filters by the box's text when the filter is on, and moves the cursor
    /// to the first match.
    fn quick_apply(&mut self) {
        let Some(q) = &mut self.quick else { return };
        q.pending = None;
        let text = q.text.clone();
        if !text.is_empty() && self.start_quick_job(text.len()) { return; }
        if self.cfg.filter_while_searching {
            let m = self.quick_match();
            self.atab_mut().set_search_text(text.clone(), m);
        }
        if !text.is_empty() {
            self.quick_search_find(&text, 0);
        }
    }

    /// Adds typed characters to the quick search, opening the box if needed.
    /// As in TC, a character that would match nothing is refused.
    fn quick_type(&mut self, chars: &str) {
        let filter = self.cfg.filter_while_searching;
        if self.quick.is_none() {
            // "Letter only" forgets the letters after a moment, except while filtering.
            let sticky = filter || self.cfg.quick_search != QuickSearchMode::Letters;
            let text = if filter { self.atab().search_text.clone() } else { String::new() };
            self.quick = Some(QuickSearch { text, last: Instant::now(), sticky, pending: None });
        }
        let m = self.quick_match();
        if self.atab().all_entries().len() >= vfs::LARGE_LIST {
            let q = self.quick.as_mut().unwrap();
            let checked = q.pending.as_ref().map_or(q.text.len(), |job| job.checked);
            q.last = Instant::now();
            q.text.push_str(chars);
            self.start_quick_job(checked);
            return;
        }
        let Some(mut text) = self.quick.as_ref().map(|q| q.text.clone()) else { return };
        let old = text.clone();
        for c in chars.chars() {
            text.push(c);
            if !self.cfg.quick_search_allow_no_match && !self.atab().has_match(&text, m, filter) { text.pop(); }
        }
        let Some(q) = &mut self.quick else { return };
        q.last = Instant::now();
        q.text = text;
        if q.text.is_empty() && !q.sticky {
            self.quick = None;
        } else if q.text != old {
            self.quick_apply();
        }
    }

    fn start_quick_job(&mut self, checked: usize) -> bool {
        let tab = self.atab();
        if tab.all_entries().len() < vfs::LARGE_LIST { return false; }
        let filter = self.cfg.filter_while_searching;
        let rows = tab.entries.search_rows(filter);
        let allow = self.cfg.quick_search_allow_no_match;
        let visible = tab.entries.len();
        let cursor = tab.cursor.min(visible);
        let m = self.quick_match();
        let ctx = self.ctx_clone();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let job = QuickJob { tab: tab.id, loaded: tab.loaded_at, checked, source: tab.entries.source(), cancel: cancel.clone(), rx };
        let q = self.quick.as_mut().unwrap();
        q.pending = Some(job);
        let mut text = q.text.clone();
        std::thread::spawn(move || {
            let list = &rows;
            let stopped = || cancel.load(Ordering::Relaxed);
            let mut flags = Vec::new();
            if filter { flags.reserve(list.len()); }
            if !allow && checked < text.len() {
                let input = text.split_off(checked);
                validate_quick_input(list, &mut text, &input, m, &cancel, filter.then_some(&mut flags));
                if stopped() { return; }
            }
            let matches = crate::panel::quick_matcher(&text, m);
            let mut found = None;
            if filter && flags.is_empty() {
                for chunk in list.all().chunks(1024) {
                    if stopped() { return; }
                    flags.extend(chunk.iter().map(|e| e.is_parent || matches(&e.name)));
                }
            } else if !filter && !text.is_empty() {
                found = (cursor..visible).chain(0..cursor).find(|&i| stopped() || !list[i].is_parent && matches(&list[i].name));
            }
            drop(rows);
            if !stopped() && tx.send((text, flags, found)).is_ok() { ctx.request_repaint(); }
        });
        true
    }

    fn poll_quick(&mut self) {
        let Some(q) = &mut self.quick else { return };
        let Some(job) = &q.pending else { return };
        let result = job.rx.try_recv();
        if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) { return; }
        let job = q.pending.take().unwrap();
        let Ok((text, flags, found)) = result else { return };
        if self.atab().id != job.tab || self.atab().loaded_at != job.loaded {
            self.quick = None;
            return;
        }
        if !self.atab().entries.is_source(&job.source) {
            if !self.start_quick_job(job.checked) { self.quick_apply(); }
            return;
        }
        drop(job);
        let q = self.quick.as_mut().unwrap();
        q.text.clone_from(&text);
        if text.is_empty() && !q.sticky {
            self.quick = None;
        } else if !flags.is_empty() {
            let m = self.quick_match();
            self.atab_mut().set_search_matches(text, m, Some(flags));
        } else if let Some(i) = found {
            self.atab_mut().set_cursor(i);
        }
    }

    fn quick_backspace(&mut self) {
        let Some(q) = &mut self.quick else { return };
        q.last = Instant::now();
        if q.text.pop().is_none() {
            return;
        }
        if q.text.is_empty() && !q.sticky {
            self.quick = None;
        } else {
            self.quick_apply();
        }
    }

    fn quick_edit(&mut self, edit: QuickEdit) {
        let Some(q) = &mut self.quick else { return };
        q.last = Instant::now();
        match edit {
            QuickEdit::Clear => q.text.clear(),
            QuickEdit::DeleteWord => {
                let keep = q.text.trim_end_matches(|c: char| !c.is_alphanumeric()).trim_end_matches(char::is_alphanumeric).len();
                q.text.truncate(keep);
            }
            QuickEdit::ToggleFilter => {
                self.cfg.filter_while_searching = !self.cfg.filter_while_searching;
                if !self.cfg.filter_while_searching {
                    self.clear_search_filter(self.active);
                }
            }
        }
        self.quick_apply();
    }

    /// `dir` 0 = from the current entry, +1/-1 = next/previous match.
    fn quick_search_find(&mut self, text: &str, dir: isize) {
        let matches = crate::panel::quick_matcher(text, self.quick_match());
        let tab = self.atab_mut();
        let n = tab.entries.len();
        if n == 0 || text.is_empty() {
            return;
        }
        let start = tab.cursor as isize;
        let step = if dir < 0 { -1 } else { 1 };
        let first = if dir == 0 { 0 } else { step };
        for k in 0..n as isize {
            let i = (start + first + k * step).rem_euclid(n as isize) as usize;
            if !tab.entries[i].is_parent && matches(&tab.entries[i].name) {
                tab.set_cursor(i);
                return;
            }
        }
    }

    // ---- command line ------------------------------------------------------------

    fn run_ftp_command(&mut self, conn: Arc<crate::remote::Connection>, dir: String, line: &str) {
        let verb = line.split_whitespace().next().unwrap_or("");
        let argument = line[verb.len()..].trim().trim_matches('"');
        if ["GET", "RETR", "PUT", "STOR"].iter().any(|name| verb.eq_ignore_ascii_case(name)) {
            let Some(local) = self.tab(self.active.other()).loc.fs_path().map(Path::to_path_buf) else {
                self.error("Open a local folder in the other panel before transferring files.");
                return;
            };
            if argument.is_empty() || argument.contains(['\r', '\n', '\0']) {
                self.error("Enter a file path for the FTP transfer.");
                return;
            }
            if verb.eq_ignore_ascii_case("PUT") || verb.eq_ignore_ascii_case("STOR") {
                let source = vfs::resolve_input_path(&local, argument);
                self.start_job(OpRequest {
                    kind: OpKind::Copy, sources: vec![Source::Fs(source)],
                    dest: Some(Dest::Remote { conn, dir }), mask: "*.*".into(),
                });
            } else {
                let path = crate::remote::normalize(argument, &dir);
                let tx = self.bg_tx.clone();
                let ctx = self.ctx_clone();
                std::thread::spawn(move || {
                    let result = crate::remote::download_list::request(conn, path, Some(local))
                        .map(|request| vec![(request, Default::default())]);
                    let _ = tx.send(BgMsg::FtpListPrepared(result));
                    ctx.request_repaint();
                });
            }
        } else if let Some(command) = crate::remote::download_list::simple_control(line) {
            if self.ftp_commands.contains_key(&conn.id) {
                self.error("An FTP command is already running on this connection.");
                return;
            }
            let cancel = Arc::new(crate::remote::Cancellation::default());
            self.ftp_commands.insert(conn.id, cancel.clone());
            let tx = self.bg_tx.clone();
            let ctx = self.ctx_clone();
            std::thread::spawn(move || {
                let reply = crate::remote::JobSession::open_cancellable(&conn, cancel.clone())
                    .and_then(|mut session| session.call_once(|fs| fs.control_reply(&dir, &command)))
                    .and_then(|reply| cancel.check().map(|()| reply));
                let _ = tx.send(BgMsg::FtpReply { connection: conn.id, reply });
                ctx.request_repaint();
            });
        } else {
            self.error("Available FTP commands: cd, PWD, SYST, FEAT, NOOP, STAT, HELP, SIZE, MDTM, MLST, GET and PUT.");
        }
    }

    pub(crate) fn queue_ftp_download_list(&self, list: PathBuf, base: PathBuf) {
        let connections = self.panels.iter().flat_map(|panel| &panel.tabs)
            .filter_map(|tab| tab.loc.remote().map(|(conn, _)| conn.clone())).collect::<Vec<_>>();
        self.prepare_ftp_download_list(move || crate::remote::download_list::ListWork::new(&list, base, connections));
    }

    pub(crate) fn resume_ftp_download_list(&self, work: crate::remote::download_list::ListWork) {
        self.prepare_ftp_download_list(move || Ok(work));
    }

    fn prepare_ftp_download_list(&self, load: impl FnOnce() -> Result<crate::remote::download_list::ListWork, String> + Send + 'static) {
        use crate::remote::download_list::PrepareError;
        use crate::remote_ui::ConnectRequest;
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        let sites = self.cfg.sites.clone();
        let defaults = self.cfg.ftp_defaults.clone();
        let side = self.active;
        std::thread::spawn(move || {
            let message = match load() {
                Err(error) => BgMsg::FtpListPrepared(Err(error)),
                Ok(work) => match work.prepare(&sites, &defaults) {
                    Ok(jobs) => BgMsg::FtpListPrepared(Ok(jobs)),
                    Err(PrepareError::Message(error)) => BgMsg::FtpListPrepared(Err(error)),
                    Err(PrepareError::Connect { params, name, site }) => BgMsg::FtpListConnect(Box::new(ConnectRequest {
                        side, name, params: *params, site, store_password: false, accepted: Vec::new(),
                        adhoc: false, filter: None, startup: None, download_list: Some(Box::new(work)),
                    })),
                },
            };
            let _ = tx.send(message);
            ctx.request_repaint();
        });
    }

    pub(crate) fn enqueue_ftp_list(&mut self, requests: Vec<crate::remote::download_list::PreparedJob>) {
        let count = requests.len();
        for (request, behavior) in requests { self.transfer_queue.enqueue_with_behavior(request, behavior); }
        self.transfer_queue.visible = true;
        self.toast(format!("Queued {count} file operation(s)"));
    }

    pub fn run_command_line(&mut self, line: &str, keep_open: bool) {
        let line = line.trim_start();
        let literal_path = line.split_once(' ').is_some_and(|(verb, arg)| !arg.trim().is_empty()
            && ["cd", "md", "mkdir", "rd", "rmdir"].iter().any(|v| verb.eq_ignore_ascii_case(v)));
        let line = if literal_path && self.atab().loc.fs_path().is_some() { line } else { line.trim_end() };
        if line.is_empty() {
            return;
        }
        if self.atab().loc.remote().is_some() && crate::remote::download_list::is_sensitive_control(line) {
            self.error("Use the connection dialog to change FTP authentication.");
            return;
        }
        self.cmd_recall = None;
        Config::push_history(&mut self.cfg.cmd_history, line);
        let expanded;
        let line = if line.contains('%') {
            expanded = self.expand_command_variables(line);
            expanded.as_str()
        } else { line };
        let first = line.split_whitespace().next().unwrap_or("");
        if let Some((_, command)) = self.cfg.aliases.iter().find(|(name, _)| name.eq_ignore_ascii_case(first)) {
            let command = crate::buttonbar::BarButton::command(command);
            self.run_button_with_alias(&self.ctx_clone(), command, Vec::new(), Some(line[first.len()..].trim_start()));
            return;
        }
        if crate::buttonbar::is_internal_line(line) {
            self.run_button(&self.ctx_clone(), crate::buttonbar::BarButton::command(line), Vec::new());
            return;
        }
        if matches!(self.atab().loc, Location::Wfx { .. }) {
            self.wfx_execute(self.active, self.atab().loc.clone(), None, &format!("quote {line}"));
            return;
        }
        if let Some((conn, dir)) = self.atab().loc.remote().map(|(c, d)| (c.clone(), d.to_string())) {
            let lower = line.to_lowercase();
            match lower.strip_prefix("cd").filter(|r| r.is_empty() || r.starts_with([' ', '/', '.'])) {
                Some(_) => {
                    let arg = line[2..].trim();
                    let target = if arg.is_empty() { "/".to_string() } else { crate::remote::normalize(&arg.replace('\\', "/"), &dir) };
                    let side = self.active;
                    self.go(side, Location::Remote { conn, path: target }, None);
                }
                None if conn.params.protocol.is_ftp() => self.run_ftp_command(conn, dir, line),
                None => self.error("Use cd <path> to navigate on this SFTP connection."),
            }
            return;
        }
        let lower = line.to_lowercase();
        let side = self.active;
        // Internal commands: cd, drive change, md, rd.
        let cd_arg = if lower == "cd" || lower == "chdir" {
            Some("")
        } else if lower.strip_prefix("cd").is_some_and(|r| r.starts_with(['\\', '.', ' ', '/'])) {
            let arg = line[2..].trim_start();
            let path = match arg.split_once(char::is_whitespace) {
                Some((flag, path)) if flag.eq_ignore_ascii_case("/d") => path.trim_start(),
                _ => arg,
            };
            Some(path)
        } else {
            None
        };
        if let Some(home) = cd_arg.and_then(vfs::profile_path) {
            match home {
                Ok(path) => self.go(side, Location::fs(path), None),
                Err(message) => self.error(message),
            }
            return;
        }
        if cd_arg.is_some_and(|arg| self.goto_network_path(side, arg, None)) {
            return;
        }
        let Some(cwd) = self.atab().loc.host_dir() else {
            self.error("The command line needs a real directory in the active panel.");
            return;
        };
        if let Some(arg) = cd_arg {
            if arg.is_empty() {
                return;
            }
            if matches!(self.atab().loc, Location::FsAlias { .. }) && matches!(arg.trim_matches('"'), ".." | "..\\" | "../") {
                self.go_parent(side);
                return;
            }
            let target = vfs::resolve_input_path(&cwd, arg);
            if directory_candidate(&target) {
                self.go(side, Location::fs(target), None);
            } else if target.is_file() && crate::archive::is_archive_name(&target.to_string_lossy()) {
                self.go(side, Location::Archive { archive: target, inner: String::new() }, None);
            } else {
                self.error(format!("Directory not found:\n{}", target.display()));
            }
            return;
        }
        if line.len() == 2 && line.ends_with(':') && line.as_bytes()[0].is_ascii_alphabetic() {
            self.goto_drive(side, line.chars().next().unwrap().to_ascii_uppercase());
            return;
        }
        for (prefix, make) in [("md ", true), ("mkdir ", true), ("rd ", false), ("rmdir ", false)] {
            if lower.starts_with(prefix) {
                let arg = line[prefix.len()..].trim_start();
                if make {
                    match crate::create_names::local_path(&cwd, arg) {
                        Ok(target) => self.create_folder(side, target, None),
                        Err(error) => self.error(error),
                    }
                } else {
                    let target = vfs::resolve_input_path(&cwd, arg);
                    if target == cwd {
                        self.error("Choose a folder other than the current directory.");
                    } else if let Err(e) = std::fs::remove_dir(&target) {
                        self.error(format!("{}: {e}", target.display()));
                    } else {
                        self.refresh(side);
                    }
                }
                return;
            }
        }
        let result = if keep_open {
            win::spawn_detached("cmd.exe", &format!("/K {line}"), Some(&cwd))
        } else {
            let (prog, rest) = split_program(line);
            match win::find_on_path(&prog, Some(&cwd)) {
                Some(exe) => {
                    let ext = exe.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    if ext == "exe" || ext == "com" {
                        win::spawn_detached(&exe.to_string_lossy(), rest, Some(&cwd))
                    } else if (ext == "cmd" || ext == "bat") && win::batch_starts_gui_only(&exe) {
                        // A launcher such as VS Code's code.cmd: no console window.
                        win::spawn_hidden("cmd.exe", &format!("/S /C \"{line}\""), Some(&cwd))
                    } else {
                        win::spawn_detached("cmd.exe", &format!("/S /C \"{line}\""), Some(&cwd))
                    }
                }
                None => {
                    let doc = vfs::resolve_input_path(&cwd, &prog);
                    if doc.exists() {
                        win::shell_open(&doc, Some(&cwd)).map_err(std::io::Error::other)
                    } else if win::shell_execute("open", &prog, rest, Some(&cwd)).is_ok() {
                        Ok(())
                    } else {
                        win::spawn_detached("cmd.exe", &format!("/S /C \"{line}\""), Some(&cwd))
                    }
                }
            }
        };
        if let Err(e) = result {
            self.error(format!("Could not run \"{line}\":\n{e}"));
        }
    }

    pub(crate) fn queue_startup_paths(&mut self, request: crate::win::instance::Navigation) {
        if let Some(side) = request.side {
            self.active = side;
        }
        let first = if request.source_target { self.active } else { Side::Left };
        for (side, path) in [first, first.other()].into_iter().zip(request.paths) {
            if let Some(path) = path {
                self.startup_paths.push_back((side, path, request.parent, request.focus_archive, request.tab));
            }
        }
    }

    fn process_startup_paths(&mut self) {
        while self.dialog.is_none() && self.connecting.is_none() {
            if let Some((side, path, parent, focus_archive, tab)) = self.startup_paths.pop_front() {
                let active = self.active;
                self.open_startup_path(side, &path, parent, focus_archive, tab);
                self.active = active;
            } else if let Some(request) = self.instance.as_ref().and_then(|instance| instance.next()) {
                self.queue_startup_paths(request);
            } else {
                break;
            }
        }
    }

    pub(crate) fn open_startup_path(&mut self, side: Side, input: &str, parent: bool, focus_archive: bool, tab: crate::win::instance::TabOpen) {
        use crate::win::instance::TabOpen::*;
        self.active = side;
        if let Some((command, value)) = input.split_once(':') {
            if command.eq_ignore_ascii_case("FTPOPEN") {
                if let Some(index) = self.cfg.sites.iter().position(|site| site.name.eq_ignore_ascii_case(value)) {
                    self.connect_site_at(index, side, Some(tab));
                } else {
                    self.error(format!("No saved connection named {value}"));
                }
                return;
            }
            if command.eq_ignore_ascii_case("LOADLIST") {
                self.open_file_list(side, value, true, tab);
                return;
            }
        }
        let converted;
        let input = if input.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("smb://")) {
            let name = &input[6..];
            converted = format!("\\\\{}", name.replace('/', "\\"));
            &converted
        } else {
            input
        };
        if input.contains("://") {
            if let Err(error) = self.connect_url_at(input, None, side, Some(tab)) {
                self.error(error);
            }
            return;
        }
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:\\"));
        let path = vfs::resolve_input_path(&base, input);
        if !parent && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("tab")) && path.is_file() {
            self.load_tab_file(&path, side, tab != Current, true, tab != Background);
            return;
        }
        let mut focus = None;
        let loc = if (parent || focus_archive && crate::archive::is_archive_name(input))
            && let (Some(dir), Some(name)) = (path.parent(), path.file_name())
        {
            focus = Some(name.to_string_lossy().into_owned());
            Location::fs(dir)
        } else if let Some(shell) = shell_location(input) {
            shell
        } else if (input.starts_with("\\\\") || input.starts_with("//"))
            && let Some(target) = self.tab(side).loc.network_target(input)
        {
            target
        } else if let Some((archive, inner)) = vfs::split_archive_path(&path) {
            Location::Archive { archive, inner }
        } else if directory_candidate(&path) {
            Location::fs(path)
        } else {
            self.goto_typed_path(side, input);
            return;
        };
        if tab != Current {
            self.open_new_tab(side, loc, focus.as_deref(), tab == New, None);
        } else {
            self.go(side, loc, focus.as_deref());
        }
    }

    fn open_file_list(&mut self, side: Side, name: &str, quiet: bool, tab: crate::win::instance::TabOpen) {
        use crate::win::instance::TabOpen::*;
        let base = self.tab(side).loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
        let file = vfs::resolve_input_path(&base, name);
        match crate::file_list::load(&file, &base) {
            Ok((items, missing)) => {
                let loc = Location::Results {
                    title: file.file_name().unwrap_or_default().to_string_lossy().into_owned(), items: Arc::new(items), origin: None,
                };
                if tab != Current {
                    self.open_new_tab(side, loc, None, tab == New, None);
                } else {
                    self.go(side, loc, None);
                }
                if missing > 0 && !quiet {
                    self.toast(format!("{missing} file-list entries were not found"));
                }
            }
            Err(error) => self.error(format!("{}: {error}", file.display())),
        }
    }

    fn zip_from_list(&mut self, side: Side, spec: &str) {
        let (archive, tail) = split_program(spec);
        let (list, extra) = split_program(tail);
        if archive.is_empty() || list.is_empty() || !extra.is_empty() {
            self.error("ZIPFROMLIST requires an archive and a file list. Quote paths containing spaces.");
            return;
        }
        let base = self.tab(side).loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
        let mut archive = vfs::resolve_input_path(&base, &archive);
        if archive.extension().is_none() {
            archive.set_extension("zip");
        }
        if crate::archive::format_of(&archive.to_string_lossy()) != Some(crate::archive::Format::Zip) {
            self.error("ZIPFROMLIST requires a ZIP archive.");
            return;
        }
        let list = vfs::resolve_input_path(&base, &list);
        match crate::file_list::load(&list, &base) {
            Ok((paths, 0)) if !paths.is_empty() => {
                self.start_job(OpRequest {
                    kind: OpKind::Pack { archive, move_files: false, settings: Default::default() },
                    sources: paths.into_iter().map(Source::Fs).collect(),
                    dest: None,
                    mask: "*.*".into(),
                });
            }
            Ok((_, missing)) if missing != 0 => self.error(format!("{missing} file-list entries were not found.")),
            Ok(_) => self.error("The file list is empty."),
            Err(error) => self.error(format!("{}: {error}", list.display())),
        }
    }

    pub(crate) fn clipboard_listing(&self, cmd: &Cmd, side: Side) -> String {
        let (paths, network, details, headers) = match *cmd {
            Cmd::CopyListing { paths, network, details, headers } => (paths, network, details, headers),
            Cmd::CopyDirectories | Cmd::CopyFullNames => (true, false, false, false),
            Cmd::CopyDetails => (false, false, true, false),
            _ => (false, false, false, false),
        };
        let tab = self.tab(side);
        let mut lines = Vec::new();
        let mut mappings = HashMap::new();
        let mut folders = std::collections::HashSet::new();
        for index in tab.targets() {
            let entry = &tab.entries[index];
            if entry.is_parent { continue; }
            let name = if paths {
                if let Some(full) = tab.loc.child_path(entry) {
                    if *cmd == Cmd::CopyDirectories {
                        let folder = full.parent().unwrap_or(&full).to_owned();
                        if folders.insert(folder.clone()) {
                            lines.push(folder.to_string_lossy().into());
                        }
                        continue;
                    }
                    let name = full.to_string_lossy();
                    if network {
                        if let Some(letter) = name.as_bytes().first().filter(|letter| letter.is_ascii_alphabetic())
                            && name.as_bytes().get(1) == Some(&b':')
                            && let Some(prefix) = mappings.entry(letter.to_ascii_uppercase())
                                .or_insert_with(|| win::mapped_drive_path(char::from(letter.to_ascii_uppercase())))
                        {
                            format!("{}{}", prefix.trim_end_matches('\\'), &name[2..])
                        } else {
                            name.into_owned()
                        }
                    } else { name.into_owned() }
                } else {
                    format!("{}{}", tab.loc.transfer_path(), entry.name)
                }
            } else {
                entry.name_shown().into()
            };
            if details {
                let size = if entry.is_dir { "<DIR>".to_owned() } else { crate::format::thousands(entry.size) };
                let date = entry.modified.map(crate::format::datetime).unwrap_or_default();
                lines.push(format!("{name}\t{size}\t{date}\t{}", entry.attr_text()));
            } else {
                lines.push(name);
            }
        }
        if headers && details && !lines.is_empty() {
            lines.insert(0, "Name\tSize\tDate\tAttributes".into());
        }
        lines.join("\r\n")
    }

    fn pick_profile_file(&mut self, location: PathBuf, save: bool) -> Option<PathBuf> {
        match win::file_dialog::pick(&location, save) {
            Ok(path) => path,
            Err(error) => {
                self.error(error.message());
                None
            }
        }
    }

    pub(crate) fn apply_selection_list(&mut self, text: &str) {
        use std::collections::HashSet;
        let names: HashSet<_> = text.lines().filter(|line| !line.is_empty() && *line != "Name\tSize\tDate\tAttributes")
            .map(|line| line.split('\t').next().unwrap_or_default().trim_matches('"').to_lowercase()).collect();
        let loc = self.atab().loc.clone();
        let has_paths = names.iter().any(|name| name.contains(['\\', '/']));
        let mut matched = HashSet::new();
        let (count, _) = self.atab_mut().entries.mark(|entry| {
            let name = entry.name_shown().to_lowercase();
            let full = if has_paths {
                loc.child_path(entry).map(|path| path.to_string_lossy().to_lowercase())
            } else {
                None
            };
            let mut select = None;
            for key in std::iter::once(name).chain(full) {
                if names.contains(&key) {
                    matched.insert(key);
                    select = Some(true);
                }
            }
            select
        });
        self.toast(format!("Marked {count} new item(s). {} name(s) not found.", names.len() - matched.len()));
    }

    fn load_tab_file(&mut self, file: &Path, first: Side, append: bool, both: bool, activate: bool) {
        let ini = match crate::ini::Ini::load_tc(file) {
            Ok(ini) => ini,
            Err(error) => { self.error(format!("{}: {error}", file.display())); return; }
        };
        let mut prepared = Vec::new();
        let mut missing = Vec::new();
        for (side, section) in [(first, crate::tab_file::ACTIVE), (first.other(), crate::tab_file::INACTIVE)].into_iter().take(if both { 2 } else { 1 }) {
            let (settings, selected) = crate::tab_file::read(&ini, section);
            let base = self.tab(side).loc.host_dir().unwrap_or_else(|| PathBuf::from("C:\\"));
            let mut active = 0;
            let mut tabs = Vec::new();
            for (i, settings) in settings.into_iter().enumerate() {
                let path = vfs::resolve_input_path(&base, &settings.path);
                let candidate = shell_location(&settings.path).or_else(|| {
                    if let Some((archive, inner)) = vfs::split_archive_path(&path) {
                        Some(Location::Archive { archive, inner })
                    } else if directory_candidate(&path) {
                        Some(Location::fs(path))
                    } else {
                        None
                    }
                });
                let Some(loc) = candidate else { missing.push(settings.path); continue; };
                let mut tab = Tab::new(loc.clone(), settings.sort, settings.view);
                tab.secondary = settings.sort_keys;
                tab.directory_sort = self.cfg.directory_sort;
                tab.ignored = self.ignored.clone();
                let slow = self.is_slow(&loc);
                if !slow && tab.go(loc, None, self.list_opts(), &mut self.zips).is_err() {
                    missing.push(settings.path);
                    continue;
                }
                tab.locked_name = settings.caption.or_else(|| settings.locked.then(String::new));
                if tab.locked_name.is_some() {
                    tab.locked_root = settings.root.map(|root| Location::fs(vfs::resolve_input_path(&base, &root)));
                }
                if i <= selected { active = tabs.len(); }
                tabs.push((tab, slow));
            }
            if !tabs.is_empty() { prepared.push((side, tabs, active)); }
        }
        if prepared.is_empty() {
            self.error(format!("No accessible tabs in {}", file.display()));
            return;
        }
        for (side, tabs, active) in prepared {
            let panel = &mut self.panels[side.index()];
            let first_index = if append { panel.tabs.len() } else { panel.tabs.clear(); 0 };
            let slow: Vec<_> = tabs.iter().enumerate().filter(|(_, (_, slow))| *slow)
                .map(|(i, (tab, _))| (first_index + i, tab.loc.clone())).collect();
            panel.tabs.extend(tabs.into_iter().map(|(tab, _)| tab));
            if activate { panel.active = first_index + active; }
            for (index, loc) in slow {
                self.spawn_listing(side, index, loc, None, ListingTarget::Navigate(None));
            }
            self.remember_drive(side);
        }
        self.update_watches();
        if !missing.is_empty() {
            self.toast(format!("{} unavailable tab(s) were skipped", missing.len()));
        }
    }

    fn save_tab_file(&mut self, file: &Path, first: Side, both: bool) {
        let mut ini = crate::ini::Ini::default();
        let panel = &self.panels[first.index()];
        crate::tab_file::write(&mut ini, crate::tab_file::ACTIVE, &panel.tabs, panel.active);
        if both {
            let panel = &self.panels[first.other().index()];
            crate::tab_file::write(&mut ini, crate::tab_file::INACTIVE, &panel.tabs, panel.active);
        }
        if let Err(error) = crate::tab_file::save(&ini, file) {
            self.error(format!("{}: {error}", file.display()));
        }
    }

    pub fn goto_typed_path(&mut self, side: Side, input: &str) -> bool {
        let expanded;
        let input = if input.contains('%') {
            expanded = self.expand_command_variables(input);
            expanded.as_str()
        } else { input };
        let (text, mask) = vfs::split_path_mask(input);
        self.active = side;
        let filter = mask.map(FileFilter::from_mask);
        if text.is_empty() || ((filter.is_some() || matches!(self.tab(side).loc, Location::Shell { .. })) && text == self.tab(side).loc.display()) {
            if let Some(filter) = filter {
                self.change_filter(side, filter);
            }
            return true;
        }
        if let Some(home) = vfs::profile_path(text) {
            return match home {
                Ok(path) => self.open_typed_path(side, path, filter),
                Err(message) => {
                    self.error(message);
                    false
                }
            };
        }
        if let Some((conn, dir)) = self.tab(side).loc.remote().map(|(c, d)| (c.clone(), d.to_string())) {
            // A path on the same server, with or without its URL prefix.
            let prefix = conn.url_prefix();
            let rest = match text.get(..prefix.len()) {
                Some(p) if p.eq_ignore_ascii_case(&prefix) => Some(&text[prefix.len()..]),
                _ if !text.contains(':') && !text.starts_with("\\\\") => Some(text),
                _ => None,
            };
            if let Some(rest) = rest {
                let path = crate::remote::normalize(&rest.replace('\\', "/"), &dir);
                self.go_filtered(side, Location::Remote { conn, path }, None, filter);
                return true;
            }
        }
        if text.contains("://") {
            return match self.connect_url(text, filter) {
                Ok(()) => true,
                Err(e) => {
                    self.error(e);
                    false
                }
            };
        }
        if self.goto_network_path(side, text, filter.as_ref()) {
            return true;
        }
        let base = self.tab(side).loc.host_dir().unwrap_or_else(|| PathBuf::from("C:\\"));
        self.open_typed_path(side, vfs::resolve_input_path(&base, text), filter)
    }

    fn open_typed_path(&mut self, side: Side, target: PathBuf, filter: Option<FileFilter>) -> bool {
        if let Some(alias) = self.tab(side).loc.fs_alias_at(&target).cloned() {
            self.go_filtered(side, alias, None, filter);
            return self.dialog.is_none();
        }
        // A mask already identifies a directory. Avoid probing slow folders on the UI thread.
        let defer = filter.is_some() && self.is_slow(&Location::Fs(target.clone()))
            && !target.iter().any(|name| crate::archive::is_archive_name(&name.to_string_lossy()));
        if defer || directory_candidate(&target) {
            self.go_filtered(side, Location::fs(target), None, filter);
        } else if let Some((archive, inner)) = vfs::split_archive_path(&target) {
            self.go_filtered(side, Location::Archive { archive, inner }, None, filter);
        } else if let (true, Some(dir), Some(name)) = (filter.is_none() && target.is_file(), target.parent(), target.file_name()) {
            let name = name.to_string_lossy().into_owned();
            self.go(side, Location::fs(dir.to_path_buf()), Some(&name));
        } else {
            self.error(format!("Directory not found:\n{}", target.display()));
            return false;
        }
        self.dialog.is_none()
    }

    fn goto_network_path(&mut self, side: Side, input: &str, filter: Option<&FileFilter>) -> bool {
        let current = &self.tab(side).loc;
        let Some(target) = current.network_target(input) else { return false };
        if matches!(target, Location::Network(None)) {
            self.go_parent(side);
        } else if !input.is_empty() {
            self.go_filtered(side, target, None, filter.cloned());
        }
        true
    }

    // ---- scripted input (tests) ------------------------------------------------------

    pub fn inject_steps(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.steps.is_empty() || Instant::now() < self.step_at {
            if !self.steps.is_empty() {
                ctx.request_repaint_after(Duration::from_millis(30));
            }
            return;
        }
        let step = self.steps.pop_front().unwrap();
        let step_kind = matches!(step, Step::ShotSearch(_)) as u8;
        let mut delay = 120;
        match step {
            Step::Key(key, modifiers) => {
                for pressed in [true, false] {
                    raw.events.push(Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
                }
                if key == Key::Space && modifiers.is_none() {
                    raw.events.push(Event::Text(" ".into()));
                }
            }
            Step::Text(t) => raw.events.push(Event::Text(t)),
            Step::Mouse { pos, button, pressed, click } => {
                raw.events.push(Event::PointerMoved(pos));
                raw.events.push(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
                if pressed && click {
                    self.steps.push_front(Step::Mouse { pos, button, pressed: false, click: false });
                    delay = 60;
                }
            }
            Step::Move(pos) => raw.events.push(Event::PointerMoved(pos)),
            Step::Raw(k) => win::push_raw_key(k),
            Step::Wait(ms) => delay = ms,
            Step::Shot(path) => {
                ctx.request_screenshot(move |img| {
                    let _ = save_png(&path, &img);
                });
                delay = 500;
            }
            Step::ShotChild(path) | Step::ShotSearch(path) => {
                let id = if matches!(step_kind, 1) {
                    self.search.as_ref().map(|s| s.viewport_id())
                } else {
                    self.viewers.last().map(|v| v.viewport_id())
                };
                if let Some(id) = id {
                    let cb = egui::ScreenshotCallback::new(move |img: Arc<egui::ColorImage>| {
                        let _ = save_png(&path, &img);
                    });
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Screenshot(cb));
                    ctx.request_repaint_of(id);
                }
                delay = 600;
            }
            Step::Exit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
        self.step_at = Instant::now() + Duration::from_millis(delay);
        ctx.request_repaint_after(Duration::from_millis(delay));
    }

    pub fn save_config(&mut self) {
        self.save_settings(false);
    }

    fn save_settings(&mut self, manual: bool) {
        if let Err(e) = self.persist_settings(manual, false) {
            self.toast = Some(Toast { text: format!("Could not save settings: {e}"), at: Instant::now(), error: true });
        }
    }

    pub(crate) fn save_options(&mut self, candidate: &mut Config) -> std::io::Result<()> {
        std::mem::swap(&mut self.cfg, candidate);
        let result = self.persist_settings(false, true);
        std::mem::swap(&mut self.cfg, candidate);
        result
    }

    fn persist_settings(&mut self, manual: bool, profile_only: bool) -> std::io::Result<()> {
        if let Some(tool) = self.standalone {
            let mut shared = Config::load(self.cfg.file.clone());
            match tool {
                Standalone::Find => {
                    shared.search_history.clone_from(&self.cfg.search_history);
                    shared.search_presets.clone_from(&self.cfg.search_presets);
                }
                Standalone::Lister => shared.lister_code_page = self.cfg.lister_code_page,
                Standalone::Sync => shared.tool_profiles.clone_from(&self.cfg.tool_profiles),
                Standalone::Compare => return Ok(()),
            }
            return shared.save();
        }
        let cfg = &mut self.cfg;
        let save_directories = manual || cfg.save_directories;
        let save_panels = manual || cfg.save_panels;
        for (side, pc) in [(Side::Left, &mut cfg.left), (Side::Right, &mut cfg.right)] {
            let panel = &self.panels[side.index()];
            if save_directories {
                let paths: Vec<_> = panel.tabs.iter().map(|tab| {
                    if !cfg.refresh.remembers(&tab.loc) {
                        return tab.history.iter().take(tab.hist_pos + 1).rev()
                            .filter(|loc| cfg.refresh.remembers(loc))
                            .find_map(|loc| loc.logical_fs_path())
                            .map(|path| path.to_string_lossy().into_owned())
                            .unwrap_or_else(|| startup_folder().display());
                    }
                    match &tab.loc {
                    Location::Fs(p) | Location::FsAlias { path: p, .. } => p.to_string_lossy().into_owned(),
                    // Server connections aren't restored; keep the last local folder.
                    Location::Remote { .. } | Location::Network(_) | Location::Wfx { .. } | Location::Shell { .. } => tab.history
                        .iter().take(tab.hist_pos + 1).rev().filter(|loc| cfg.refresh.remembers(loc))
                        .find_map(|loc| loc.logical_fs_path().map(|p| p.to_string_lossy().into_owned()))
                        .unwrap_or_else(|| "C:\\".into()),
                    other => other.host_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "C:\\".into()),
                    }
                }).collect();
                if save_panels {
                    pc.tab_layouts = panel.tabs.iter().enumerate().map(|(index, tab)| {
                        let (sort, view, _) = tab.saved_layout();
                        (index, (sort, view))
                    }).collect();
                    pc.tab_sort_keys = panel.tabs.iter().enumerate().filter_map(|(index, tab)| {
                        let (_, _, keys) = tab.saved_layout();
                        (!keys.is_empty()).then(|| (index, keys.to_vec()))
                    }).collect();
                    pc.tab_modes = panel.tabs.iter().enumerate().filter_map(|(index, tab)| Some((index, tab.mode.manual?))).collect();
                } else {
                    pc.tab_layouts.retain(|index, _| {
                        paths.get(*index).is_some_and(|path| pc.tabs.get(*index) == Some(path))
                    });
                    pc.tab_sort_keys.retain(|index, _| pc.tab_layouts.contains_key(index));
                    pc.tab_modes.retain(|index, _| pc.tab_layouts.contains_key(index));
                }
                pc.tabs = paths;
                // Only filesystem tabs are restored at their original location.
                pc.locked_tabs = panel.tabs.iter().enumerate()
                    .filter(|(_, t)| t.loc.fs_path().is_some() && cfg.refresh.remembers(&t.loc)
                        && t.locked_root.as_ref().is_none_or(|root| cfg.refresh.remembers(root)))
                    .filter_map(|(i, t)| t.locked_name.clone().map(|name| (i, name)))
                    .collect();
                pc.tab_roots = panel.tabs.iter().enumerate()
                    .filter(|(index, _)| pc.locked_tabs.contains_key(index))
                    .filter_map(|(index, tab)| Some((index,
                        tab.locked_root.as_ref()?.logical_fs_path()?.to_string_lossy().into_owned())))
                    .collect();
                pc.active_tab = panel.active;
            }
            if save_panels {
                if !save_directories {
                    for (index, (saved, tab)) in pc.tabs.iter().zip(&panel.tabs).enumerate() {
                        if tab.loc.logical_fs_path() == Some(Path::new(saved)) {
                            let (sort, view, keys) = tab.saved_layout();
                            pc.tab_layouts.insert(index, (sort, view));
                            if keys.is_empty() { pc.tab_sort_keys.remove(&index); }
                            else { pc.tab_sort_keys.insert(index, keys.to_vec()); }
                            if let Some(mode) = tab.mode.manual { pc.tab_modes.insert(index, mode); }
                            else { pc.tab_modes.remove(&index); }
                        }
                    }
                }
                let (sort, view, _) = panel.tab().saved_layout();
                pc.sort = sort;
                pc.view = view;
            }
        }
        if save_panels {
            cfg.active_right = self.active == Side::Right;
        }
        if let Some(r) = self.window_rect {
            cfg.window = Some([r.min.x, r.min.y, r.width(), r.height()]);
        }
        cfg.maximized = self.maximized;
        let session: Vec<_> = self.visibility_before_override.iter().map(|(&item, &persistent)| {
            (item, std::mem::replace(item.setting(cfg), persistent))
        }).collect();
        let result = if profile_only { cfg.save_profile(manual) } else { cfg.save_settings(manual) };
        for (item, value) in session {
            *item.setting(cfg) = value;
        }
        result
    }

    // ---- command execution -----------------------------------------------------------

    pub fn exec(&mut self, ctx: &egui::Context, cmd: Cmd) {
        use Cmd::*;
        let side = self.active;
        let other = side.other();
        let lo = self.list_opts();
        match cmd {
            PanelCommand(panel, action) => {
                self.active = panel.side(side);
                self.exec(ctx, *action);
                self.active = side;
            }
            FocusPanelAt(panel) => {
                self.active = panel.side(side);
                self.focus = MainFocus::Panel;
            }
            ActivateTab(panel, index) => {
                self.activate_folder_tab(panel.side(side), index, false);
            }
            ActivateTabFromEnd(panel, offset) => {
                let side = panel.side(side);
                if let Some(index) = self.panels[side.index()].tabs.len().checked_sub(offset) {
                    self.activate_folder_tab(side, index, false);
                }
            }
            Up | Down => {
                // In the thumbnails grid Up/Down move by a whole row.
                let tab = self.atab_mut();
                let step = if tab.view == ViewMode::Thumbs { tab.grid_cols.max(1) as isize } else { 1 };
                tab.move_cursor(if cmd == Up { -step } else { step });
            }
            PageUp => {
                let n = self.page_step();
                self.atab_mut().move_cursor(-n);
            }
            PageDown => {
                let n = self.page_step();
                self.atab_mut().move_cursor(n);
            }
            Home => self.atab_mut().set_cursor(0),
            MoveFileCursor(movement) => {
                use crate::commands::FileCursor;
                let tab = self.atab_mut();
                let entries = tab.entries.iter().enumerate();
                let position = match movement {
                    FileCursor::FirstEntry(offset) => entries.filter(|(_, entry)| !entry.is_parent).nth(offset).map(|(index, _)| index),
                    FileCursor::FirstFile(offset) => entries.filter(|(_, entry)| !entry.is_dir).nth(offset).map(|(index, _)| index),
                    FileCursor::LastFile => entries.rev().find(|(_, entry)| !entry.is_dir).map(|(index, _)| index),
                    FileCursor::Relative { forward, selected } => {
                        let eligible = |entry: &crate::vfs::FileEntry| if selected { entry.selected.get() && !entry.is_parent } else { !entry.is_dir };
                        if forward {
                            entries.skip(tab.cursor.saturating_add(1)).find(|(_, entry)| eligible(entry)).map(|(index, _)| index)
                        } else {
                            entries.take(tab.cursor).rev().find(|(_, entry)| eligible(entry)).map(|(index, _)| index)
                        }
                    }
                };
                if let Some(position) = position {
                    tab.set_cursor(position);
                }
            }
            End => {
                let n = self.atab().entries.len();
                self.atab_mut().set_cursor(n.saturating_sub(1));
            }
            Left | Right => {
                // Brief view: a column of entries; thumbnails: one entry.
                let tab = self.atab_mut();
                let step = if tab.view == ViewMode::Thumbs { 1 } else { tab.page_rows.max(1) as isize };
                tab.move_cursor(if cmd == Left { -step } else { step });
            }
            SelectUp | SelectDown => {
                let tab = self.atab_mut();
                let c = tab.cursor;
                tab.toggle(c);
                tab.move_cursor(if cmd == SelectUp { -1 } else { 1 });
            }
            SwitchPanel => {
                self.active = other;
                self.quick = None;
                self.focus = MainFocus::Panel;
            }
            SeparateTree(n) => self.set_separate_tree(n),
            SwitchSeparateTree => self.set_separate_tree((self.cfg.separate_tree + 1) % 3),
            ToggleSeparateTree(n) => self.set_separate_tree(if self.cfg.separate_tree == n { 0 } else { n }),
            FocusTree(which) => {
                if self.cfg.separate_tree > 0 {
                    self.active = which.side(side);
                    self.focus = MainFocus::Tree;
                    self.quick = None;
                }
            }
            ToggleTreeFocus => {
                if self.cfg.separate_tree > 0 {
                    self.focus = if self.focus == MainFocus::Tree { MainFocus::Panel } else { MainFocus::Tree };
                    self.quick = None;
                } else {
                    self.active = other;
                }
            }
            Open => {
                let c = self.atab().cursor;
                self.open_entry(side, c, false);
            }
            OpenShell => {
                let c = self.atab().cursor;
                if self.atab().loc.remote().is_some() {
                    self.fetch_then(side, c, "open");
                    return;
                }
                if let Some(p) = self.materialize(side, c) {
                    let is_dir = self.atab().entries.get(c).is_some_and(|e| e.is_dir);
                    if is_dir || crate::archive::is_archive_name(&p.to_string_lossy()) {
                        self.shell_open(&p);
                    } else {
                        let _ = win::spawn_detached("cmd.exe", &format!("/K \"{}\"", p.display()), p.parent());
                    }
                }
            }
            Parent => self.go_parent(side),
            Root => {
                let tab = self.atab();
                let root = tab.locked_root.clone().unwrap_or_else(|| tab.loc.root());
                self.go(side, root, None);
            }
            Reread => {
                // As in TC, F2 / Ctrl+R also removes a quick search filter.
                self.clear_search_filter(side);
                if matches!(self.atab().loc, Location::Results { .. }) && self.atab().hist_pos > 0 {
                    self.history_step(side, -1);
                    return;
                }
                if self.atab().branch {
                    let tab = self.atab_mut();
                    tab.cancel_listing();
                    tab.branch = false;
                    tab.branch_selection = None;
                }
                if let Some(drives) = win::drive_snapshot() { self.apply_drive_snapshot(drives, 0); }
                self.drive_requested.clear();
                self.refresh_panel(side, ListingTarget::Reread);
            }
            RereadWithOptions { icons, view } => {
                if icons {
                    self.icons = IconCache::new(ctx.clone());
                    self.exec(ctx, Reread);
                }
                if view {
                    self.atab_mut().mode.location = None;
                    self.update_view_modes(ctx);
                }
            }
            OpenTransferQueue => self.transfer_queue.visible = true,
            QueueTransfer { moving } => {
                self.transfer_dialog(moving, false);
                if let Some(Dialog::Transfer { extra, .. }) = &mut self.dialog {
                    extra.enqueue = true;
                }
            }
            OpenInSide(target) => {
                // Ctrl+Left/Right: show the directory under the cursor (or the
                // current one) in the given panel.
                let tab = self.atab();
                let loc = match tab.cursor_entry() {
                    Some(e) if e.is_dir && !e.is_parent && target != side => tab.loc.entry_dir(e).unwrap_or_else(|| tab.loc.clone()),
                    Some(e) if e.is_parent && target != side => tab.loc.parent().map(|(l, _)| l).unwrap_or(tab.loc.clone()),
                    _ => tab.loc.clone(),
                };
                if target == side {
                    let o = self.tab(other).loc.clone();
                    self.go(side, o, None);
                } else {
                    self.go(target, loc, None);
                }
            }
            TransferDirectory(target) => {
                let tab = self.tab(side);
                let location = tab.cursor_entry().and_then(|entry| {
                    if entry.is_parent { tab.loc.parent().map(|(loc, _)| loc) }
                    else { tab.loc.entry_dir(entry) }
                }).unwrap_or_else(|| tab.loc.clone());
                self.go(target, location, None);
            }
            TargetEqualsSource => {
                let loc = self.atab().loc.clone();
                self.go(other, loc, None);
            }
            Exchange => {
                let l = self.tab(Side::Left).loc.clone();
                let r = self.tab(Side::Right).loc.clone();
                self.go(Side::Left, r, None);
                self.go(Side::Right, l, None);
            }
            ExchangeTabs => {
                self.panels.swap(0, 1);
                self.update_watches();
            }
            HistoryBack => self.history_step(side, -1),
            HistoryForward => self.history_step(side, 1),
            HistoryLocal(forward) => {
                let tab = self.tab(side);
                let index = if forward {
                    (tab.hist_pos + 1..tab.history.len()).find(|&index| tab.history[index].fs_path().is_some())
                } else {
                    (0..tab.hist_pos).rev().find(|&index| tab.history[index].fs_path().is_some())
                };
                if let Some(index) = index {
                    self.history_step(side, index as isize - self.tab(side).hist_pos as isize);
                }
            }
            StepDrive(forward) => {
                let current = self.tab(side).loc.drive_letter().map(|letter| letter.to_ascii_uppercase());
                let candidate = self.drives.iter().map(|drive| drive.letter.to_ascii_uppercase())
                    .filter(|&letter| current.is_none_or(|current| if forward { letter > current } else { letter < current }));
                if let Some(letter) = if forward { candidate.min() } else { candidate.max() } {
                    self.exec(ctx, GotoDrive(side, letter));
                }
            }
            HistoryMenu | HistoryMenuAll => self.open_history_menu(side, cmd == HistoryMenuAll),
            PlacesMenu(s) => self.open_places_menu(s),
            OpenPlace(s, place) => {
                use win::places::Place;
                self.active = s;
                self.focus = MainFocus::Panel;
                match place {
                    Place::Folder(id) => match win::places::folder_path(&id) {
                        Ok(path) => self.go(s, Location::fs(path), None),
                        Err(message) => self.error(message),
                    },
                    Place::Network => self.exec(ctx, BrowseNetwork(s)),
                    Place::Shell(name) => self.go(s, Location::Shell {
                        title: win::places::title(place).into(), name: name.into(), parent: None,
                    }, None),
                }
            }
            DriveMenu(s) => self.open_drive_menu(s),
            DriveByIndex(index) => {
                if index == 0 {
                    self.open_drive_menu(side);
                } else if let Some(action) = self.drive_by_index(side, index) {
                    self.exec(ctx, action);
                } else {
                    self.error("There is no drive at the requested position.");
                }
            }
            DriveContextMenu => {
                if let Some(letter) = self.atab().loc.drive_letter() {
                    let at = self.list_rects[side.index()].left_top();
                    self.open_folder_context_menu(side, Path::new(&format!("{letter}:\\")), at, false);
                }
            }
            InternalContextMenu { cursor_only } => {
                let tab = self.atab();
                let indices = if cursor_only { vec![tab.cursor] } else { tab.targets() };
                let paths: Option<Vec<_>> = indices.iter().map(|&index| {
                    let entry = tab.entries.get(index).filter(|entry| !entry.is_dir && !entry.is_parent)?;
                    tab.loc.child_path(entry)
                }).collect();
                let Some(paths) = paths else { return };
                let items: Vec<_> = crate::associations::menu(&self.cfg.associations, &paths, self.cfg.association_extra_actions)
                    .into_iter().map(|verb| PopupItem::new(&verb.title, "", RunFileAction {
                        command: verb.command.clone(), paths: paths.clone(),
                    })).collect();
                if items.is_empty() {
                    self.toast("No internal file actions are available.");
                } else {
                    self.open_popup(items);
                }
            }
            DirectorySortByName(enabled) => {
                use crate::vfs::DirectorySort;
                let by_name = enabled.unwrap_or(self.cfg.directory_sort != DirectorySort::Name);
                if by_name || self.cfg.directory_sort == DirectorySort::Name {
                    self.cfg.directory_sort = if by_name { DirectorySort::Name } else { DirectorySort::Panel };
                    for tab in self.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
                        tab.directory_sort = self.cfg.directory_sort;
                        tab.resort();
                    }
                }
            }
            ThumbnailZoom { increase, percent } => {
                let settings = &mut self.cfg.thumbnails;
                settings.zoom_percent = match percent {
                    Some(value) => crate::thumbs::Settings::bounded_zoom(i64::from(value)),
                    None => settings.stepped_zoom(if increase { 1 } else { -1 }),
                };
                self.thumbnail_zoom_at = Some(Instant::now());
                ctx.request_repaint();
            }
            GotoDrive(s, letter) => self.goto_drive(s, letter),
            GotoSourceDrive(letter) => self.goto_drive(side, letter),
            OpenSourcePlace(place) => self.exec(ctx, OpenPlace(side, place)),
            GotoRemoteDrive(s, id) => self.goto_remote_drive(s, id),
            BrowseNetwork(s) => {
                self.active = s;
                self.focus = MainFocus::Panel;
                if self.tab(s).loc == Location::Network(None) {
                    self.refresh(s);
                } else {
                    self.go(s, Location::Network(None), None);
                }
            }
            GotoPath(p) => {
                self.goto_typed_path(side, &p);
            }
            NetworkDrives => {
                let items = self
                    .drives
                    .iter()
                    .filter(|d| d.kind == win::DriveKind::Network)
                    .map(|d| PopupItem::new(format!("{}:", d.letter), "", GotoDrive(side, d.letter)))
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    self.toast("No mapped network drives");
                } else {
                    self.open_popup(items);
                }
            }
            MapNetworkDrive | DisconnectNetworkDrive => {
                let disconnect = cmd == DisconnectNetworkDrive;
                match win::network_drive_dialog(self.hwnd, disconnect) {
                    Ok(true) => {
                        if let Some(drives) = win::drive_snapshot() { self.apply_drive_snapshot(drives, 0); }
                        self.refresh_all();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let action = if disconnect { "disconnect" } else { "map" };
                        self.error(format!("Could not {action} the network drive. {error}"));
                    }
                }
            }
            Brief | Full | Thumbnails => {
                self.atab_mut().view = match cmd {
                    Brief => ViewMode::Brief,
                    Thumbnails => ViewMode::Thumbs,
                    _ => ViewMode::Full,
                };
                self.atab_mut().follow_cursor = true;
            }
            Comments(panel) => {
                let tab = self.tab_mut(panel.side(side));
                tab.view = ViewMode::Comments;
                tab.follow_cursor = true;
            }
            SetPanelView { panel, view, enabled } => {
                let tab = self.tab_mut(panel.side(side));
                let active = tab.view == view;
                if enabled.unwrap_or(!active) {
                    tab.view = view;
                } else if active {
                    tab.view = ViewMode::Full;
                }
                tab.follow_cursor = true;
            }
            PanelTree(panel) => {
                let target = panel.side(side);
                self.tab_mut(target).view = ViewMode::Tree;
                if target == side { self.focus = MainFocus::Panel; }
            }
            SortParameter(command, parameter) => {
                let numbered = matches!(*command, SortColumnNumber(_));
                if !numbered && matches!(parameter, 8 | 9) {
                    let tab = self.atab_mut();
                    if parameter == 8 {
                        tab.stored_sort = Some((tab.sort, tab.secondary.clone()));
                    } else if let Some((sort, secondary)) = tab.stored_sort.clone() {
                        tab.sort = sort;
                        tab.secondary = secondary;
                        tab.resort();
                    }
                } else if *command == ReverseSort {
                    let tab = self.atab_mut();
                    tab.sort.reverse = match parameter { 0 => !tab.sort.reverse, 1 => true, -1 | 2 => false, _ => return };
                    tab.resort();
                } else if parameter == 0 {
                    self.exec(ctx, *command);
                } else {
                    if let SortColumnNumber(index)=*command && let ViewMode::Custom(set)=self.atab().view
                        && let Some(field)=self.cfg.column_sets.get(set).and_then(|set|set.reference(index)){
                        self.sort_field(side,index,field,parameter);
                        return;
                    }
                    let col = match *command {
                        SortColumnNumber(index) => match self.atab().view {
                            ViewMode::Custom(set) => self.cfg.column_sets.get(set).and_then(|set| set.sort_column(index)),
                            _ => [SortColumn::Name, SortColumn::Ext, SortColumn::Size, SortColumn::Date, SortColumn::Attr].get(index).copied(),
                        },
                        SortBy(col) => Some(col),
                        _ => None,
                    };
                    let Some(column) = col else { return };
                    let tab = self.atab_mut();
                    let secondary = parameter & if numbered { 12 } else { 4 } != 0;
                    let previous = tab.secondary.iter().position(|key| key.column == column);
                    let old = if secondary { previous.map(|i| tab.secondary[i]) } else { (tab.sort.column == column).then_some(tab.sort) };
                    let descending = matches!(column, SortColumn::Size | SortColumn::Date | SortColumn::Created);
                    let reverse = match parameter & 3 {
                        1 => descending, 2 => !descending, _ => old.is_some_and(|key| !key.reverse),
                    };
                    let key = SortSpec { column, reverse };
                    if !secondary {
                        tab.secondary.clear();
                        tab.sort = key;
                    } else if column != tab.sort.column {
                        if let Some(index) = previous {
                            if numbered && parameter & 8 != 0 { tab.secondary.remove(index); }
                            else { tab.secondary[index] = key; }
                        } else { tab.secondary.push(key); }
                    }
                    tab.resort();
                }
            }
            SortBy(col) => {
                let tab = self.atab_mut();
                tab.secondary.clear();
                tab.sort = if tab.sort.column == col { SortSpec { column: col, reverse: !tab.sort.reverse } } else { SortSpec { column: col, reverse: false } };
                if col == SortColumn::Unsorted {
                    self.refresh(side);
                } else {
                    self.atab_mut().resort();
                }
            }
            SortSecondary { column, remove_if_present } => {
                let tab = self.atab_mut();
                if column == tab.sort.column {
                    if remove_if_present && !tab.secondary.is_empty() {
                        tab.sort = tab.secondary.remove(0);
                    } else if !remove_if_present {
                        tab.sort.reverse = !tab.sort.reverse;
                    }
                } else if let Some(index) = tab.secondary.iter().position(|key| key.column == column) {
                    if remove_if_present { tab.secondary.remove(index); }
                    else { tab.secondary[index].reverse = !tab.secondary[index].reverse; }
                } else {
                    tab.secondary.push(SortSpec { column, reverse: false });
                }
                tab.resort();
            }
            ReverseSort => {
                self.atab_mut().sort.reverse ^= true;
                self.atab_mut().resort();
            }
            ShowAll => self.refresh_panel(side, ListingTarget::ShowAll),
            ShowOnlySelected => {
                let tab = self.atab_mut();
                tab.set_only_selected(!tab.only_selected);
            }
            ShowPrograms => {
                self.change_filter(side, FileFilter::Programs);
            }
            ShowCustom | ShowCustomIn(_) => {
                let target = match cmd { ShowCustomIn(panel) => panel.side(side), _ => side };
                let tab = self.tab(target);
                let current = match tab.last_custom_filter.as_ref().unwrap_or(&tab.filter) {
                    FileFilter::Custom(m) => m.clone(),
                    _ => "*.*".into(),
                };
                self.dialog = Some(Dialog::input(InputKind::CustomFilter(target), "Show only files matching:", current, self.cfg.select_history.clone()));
            }
            LastCustomFilter(panel) | StoreFilter { panel, .. } => {
                let target = panel.side(side);
                let tab = self.tab_mut(target);
                let filter = match cmd {
                    LastCustomFilter(_) => Some(tab.last_custom_filter.clone().unwrap_or(FileFilter::All)),
                    StoreFilter { restore: true, .. } => tab.stored_filter.clone(),
                    _ => {
                        tab.stored_filter = Some(tab.filter.clone());
                        None
                    }
                };
                if let Some(filter) = filter {
                    self.change_filter(target, filter);
                }
            }
            ToggleIgnoreList | SetIgnoreList(_) => {
                self.cfg.ignore_enabled = match cmd { SetIgnoreList(enabled) => enabled, _ => !self.cfg.ignore_enabled };
                self.update_ignore_list();
                self.save_config();
            }
            SetWatchDirs(enabled) => {
                let current = self.watch_override.unwrap_or(self.cfg.refresh.changes);
                self.watch_override = Some(enabled.unwrap_or(!current));
                self.update_watches();
            }
            ToggleHidden => {
                let show = !(self.cfg.show_hidden && self.cfg.show_system);
                self.cfg.show_hidden = show;
                self.cfg.show_system = show;
                self.refresh_visibility();
                self.toast(if self.cfg.show_hidden { "Showing hidden and system files" } else { "Hiding hidden and system files" });
            }
            ToggleVisibility(item) | SetVisibility(item, _) | SetSessionVisibility(item, _) => {
                use crate::commands::Visibility;
                let setting = item.setting(&mut self.cfg);
                let previous = *setting;
                let next = match cmd {
                    SetVisibility(_, value) => value,
                    SetSessionVisibility(_, value) => value.unwrap_or(!previous),
                    _ => !previous,
                };
                if matches!(cmd, SetSessionVisibility(..)) {
                    self.visibility_before_override.entry(item).or_insert(previous);
                } else {
                    self.visibility_before_override.remove(&item);
                }
                *setting = next;
                if previous != next && matches!(item, Visibility::Hidden | Visibility::System) {
                    self.refresh_visibility();
                }
            }
            SetQuickView { separate, enabled, builtin } => {
                let current = if separate { self.separate_preview.as_ref().map(|view| view.builtin_only) }
                    else { self.quick_view.then_some(self.quick_view_builtin) };
                let toggle = if separate { QuickViewSeparate } else { QuickView };
                if !enabled && current.is_some() {
                    self.exec(ctx, toggle);
                } else if enabled && current != Some(builtin) {
                    if builtin {
                        self.exec(ctx, QuickViewBuiltin { separate });
                    } else {
                        if current.is_some() { self.exec(ctx, toggle.clone()); }
                        self.exec(ctx, toggle);
                    }
                }
            }
            QuickViewAt { panel, builtin, enabled } => {
                let preview_on_panel = self.quick_view && side == panel.other();
                if enabled == Some(false) || enabled.is_none() && preview_on_panel && builtin == self.quick_view_builtin {
                    if preview_on_panel { self.exec(ctx, QuickView); }
                } else {
                    self.active = panel.other();
                    self.focus = MainFocus::Panel;
                    self.quick_view = true;
                    self.quick_view_builtin = builtin;
                    self.panel_preview.reset();
                }
            }
            EditPath(panel) => {
                use crate::commands::PanelRef;
                let target = match panel {
                    PanelRef::Left => Side::Left,
                    PanelRef::Right => Side::Right,
                    PanelRef::Source => side,
                    PanelRef::Target => side.other(),
                };
                crate::ui::start_path_edit(self, target, false);
            }
            DriveMenuSource => self.exec(ctx, DriveMenu(side)),
            QuickView => {
                self.quick_view = !self.quick_view;
                self.quick_view_builtin = false;
                if !self.quick_view {
                    self.panel_preview.reset();
                    if self.separate_preview.is_none() { self.preview = None; }
                }
            }
            UpdateQuickView => {
                self.preview = None;
                self.panel_preview.reset();
                if let Some(preview) = &self.separate_preview { preview.reload(); }
                ctx.request_repaint();
            }
            QuickViewBuiltin { separate: false } => {
                if self.quick_view && self.quick_view_builtin {
                    self.exec(ctx, QuickView);
                } else {
                    self.quick_view = true;
                    self.quick_view_builtin = true;
                    self.panel_preview.reset();
                }
            }
            QuickViewSeparate => {
                if self.separate_preview.take().is_none() {
                    self.separate_preview = Some(Default::default());
                } else if !self.quick_view {
                    self.preview = None;
                }
            }
            QuickViewBuiltin { separate: true } => {
                if self.separate_preview.as_ref().is_some_and(|view| view.builtin_only) {
                    self.exec(ctx, QuickViewSeparate);
                } else {
                    let mut view = crate::quick_preview::SeparateWindow::default();
                    view.builtin_only = true;
                    self.separate_preview = Some(view);
                }
            }
            QuickFilter => self.open_quick(Some(true), None),
            QuickFilterLast => {
                let text = self.last_filter.clone();
                self.open_quick(Some(true), Some(text));
            }
            QuickSearchNoFilter => self.open_quick(Some(false), Some(String::new())),
            ShowQuickSearch => self.open_quick(None, None),
            QuickFilterToggle => self.quick_edit(QuickEdit::ToggleFilter),
            BranchView | SetBranchView { .. } => {
                if self.atab().loc.fs_path().is_some() {
                    let tab = self.atab_mut();
                    let was_branch = tab.branch;
                    let (selected_only, enabled) = match cmd {
                        SetBranchView { selected_only, enabled } => (selected_only, enabled),
                        _ => (false, None),
                    };
                    let same = was_branch && tab.branch_selection.is_some() == selected_only;
                    let next_branch = enabled.unwrap_or(!same);
                    if next_branch == was_branch && (same || !was_branch) { return; }
                    let selected = if next_branch && selected_only {
                        let rows: Vec<_> = tab.entries.iter().filter(|entry| entry.selected.get() && !entry.is_parent)
                            .filter(|_| !was_branch).cloned().collect();
                        if rows.is_empty() { self.toast("Select files or folders before opening the selected branch."); return; }
                        Some(Arc::new(rows))
                    } else { None };
                    let destination = if was_branch && !next_branch {
                        tab.cursor_entry().and_then(|e| e.full_path.as_ref()).and_then(|p| {
                            Some((p.parent()?.to_owned(), p.file_name()?.to_string_lossy().into_owned()))
                        })
                    } else { None };
                    tab.cancel_listing();
                    tab.branch = next_branch;
                    tab.branch_selection = selected;
                    tab.branch_incomplete = false;
                    if let Some((parent, name)) = destination {
                        self.go(side, Location::fs(parent), Some(&name));
                    } else {
                        self.refresh(side);
                    }
                }
            }
            NewTab => {
                let loc = self.tab(side).loc.clone();
                let slow = self.is_slow(&loc);
                let mut nt = self.tab(side).with_layout(loc.clone());
                let index = self.panels[side.index()].active;
                let snapshot = if slow {
                    true
                } else {
                    let target = ListingTarget::NewTab { activate: true, filter: None };
                    match self.read_local(side, index, &loc, None, target) {
                        LocalRead::Pending => return,
                        LocalRead::Ready(entries) => nt.finish_go(loc, Ok((entries, None)), None, None).is_err(),
                        LocalRead::Regular => nt.go(loc, None, lo, &mut self.zips).is_err(),
                    }
                };
                if snapshot {
                    // Copy the full snapshot for slow or protected folders.
                    nt.entries = self.tab(side).full_listing().into();
                    nt.select_all(false, true);
                }
                let p = &mut self.panels[side.index()];
                p.insert_tab_after(p.active, nt, true);
            }
            OpenDirInNewTab | OpenDirInOtherTab => {
                let target = if cmd == OpenDirInOtherTab { other } else { side };
                let t = self.atab();
                let loc = match t.cursor_entry() {
                    // Search results can come from different directories.
                    Some(e) if matches!(t.loc, Location::Results { .. }) => {
                        let path = e.full_path.as_deref();
                        if let Some(provider) = path.and_then(|path| t.loc.provider_result(path)) {
                            let loc = if e.is_dir { provider } else { provider.parent().map_or_else(|| t.loc.clone(), |(parent, _)| parent) };
                            self.open_new_tab(target, loc, None, false, None);
                            return;
                        }
                        let Some(folder) = (if e.is_dir { path } else { path.and_then(Path::parent) }) else { return };
                        Location::fs(folder)
                    }
                    Some(e) if e.is_dir && !e.is_parent => t.loc.entry_dir(e).unwrap_or_else(|| t.loc.clone()),
                    _ => t.loc.clone(),
                };
                self.open_new_tab(target, loc, None, false, None);
            }
            CurrentTab(action) => self.tab_action(side, self.atab().id, action),
            TabAt(side, id, action) => self.tab_action(side, id, action),
            NextTab | PrevTab => {
                let p = &self.panels[side.index()];
                let n = p.tabs.len();
                let index = if cmd == NextTab { (p.active + 1) % n } else { (p.active + n - 1) % n };
                self.activate_folder_tab(side, index, false);
            }
            Select => {
                let tab = self.atab_mut();
                let c = tab.cursor;
                tab.toggle(c);
                tab.move_cursor(1);
            }
            SelectSpace => {
                let tab = self.atab_mut();
                let c = tab.cursor;
                tab.toggle(c);
                let calc = tab.entries.get(c).is_some_and(|e| e.is_dir && !e.is_parent && e.selected.get()
                    && !matches!(e.dir_size, Some(vfs::DirectorySize::Complete(_))));
                if self.cfg.space_calculates_dirs && calc {
                    self.calc_dir_sizes(side, vec![c]);
                }
                self.load_content_fields(ctx, |index, _| index == c);
            }
            SelectGroup | UnselectGroup | UnselectGroupConfigured | SelectGroupByType { .. } | SelectGroupWithCurrentExtension(_) => {
                let configured = (!self.cfg.num_plus_selects_dirs).then_some(false);
                let (select, folders) = match cmd {
                    SelectGroup | SelectGroupWithCurrentExtension(true) => (true, configured),
                    UnselectGroupConfigured => (false, configured),
                    SelectGroupWithCurrentExtension(false) => (false, configured),
                    SelectGroupByType { select, folders } => (select, folders),
                    _ => (false, None),
                };
                let prompt = match (select, folders) {
                    (true, None) => "Select files and folders matching:",
                    (true, Some(false)) => "Select files matching:",
                    (true, Some(true)) => "Select folders matching:",
                    (false, None) => "Unselect files and folders matching:",
                    (false, Some(false)) => "Unselect files matching:",
                    (false, Some(true)) => "Unselect folders matching:",
                };
                let default = if matches!(cmd, SelectGroupWithCurrentExtension(_)) {
                    self.atab().cursor_entry().filter(|entry| !entry.is_dir)
                        .map(|entry| {
                            let extension = entry.ext();
                            if extension.is_empty() { "*.".into() }
                            else if extension.contains(char::is_whitespace) { format!("\"*.{extension}\"") }
                            else { format!("*.{extension}") }
                        })
                } else { self.cfg.select_history.first().cloned() }.unwrap_or_else(|| "*.*".into());
                self.dialog = Some(Dialog::input(
                    InputKind::SelectGroup { select, folders },
                    prompt,
                    default,
                    self.cfg.select_history.clone(),
                ));
            }
            SelectAll => {
                let dirs = true;
                self.atab_mut().select_all(true, dirs);
            }
            UnselectAll => self.atab_mut().select_all(false, true),
            UnselectConfigured | UnselectConfiguredFromCursor(_) => {
                let folders = (!self.cfg.num_plus_selects_dirs).then_some(false);
                let action = match cmd {
                    UnselectConfiguredFromCursor(stride) => MarkFromCursor { stride, count: None, folders, selected: Some(false) },
                    _ => MarkEntries { folders, selected: Some(false) },
                };
                self.exec(ctx, action);
            }
            MarkEntries { folders, selected } => {
                self.atab_mut().entries.mark(|entry| {
                    folders.is_none_or(|folders| folders == entry.is_dir).then(|| selected.unwrap_or(!entry.selected.get()))
                });
            }
            MarkName { select, include_extension } => self.atab_mut().select_same_name(select, include_extension),
            MarkFromCursor { stride, count, folders, selected } =>
                self.atab_mut().mark_from_cursor(stride, count, folders, selected),
            InvertSelection => {
                let dirs = self.cfg.num_plus_selects_dirs;
                self.atab_mut().invert(dirs);
            }
            SelectSameExt => self.atab_mut().select_same_ext(true),
            MarkCurrentDirectory(selected) => {
                let tab = self.tab_mut(side);
                let dir = |entry: &vfs::FileEntry| tab.loc.child_path(entry)
                    .and_then(|path| path.parent().map(Path::to_path_buf));
                if let Some(folder) = tab.cursor_entry().filter(|entry| !entry.is_parent).and_then(dir) {
                    tab.entries.mark(|entry| (dir(entry).as_ref() == Some(&folder)).then_some(selected));
                }
            }
            UnselectSameExt => self.atab_mut().select_same_ext(false),
            SaveSelection => self.atab_mut().save_selection(),
            RestoreSelection => self.atab_mut().restore_selection(),
            CopyPanelPath { target } => {
                let loc = &self.tab(if target { side.other() } else { side }).loc;
                ctx.copy_text(loc.display());
            }
            CopyNames | CopyFullNames | CopyDetails | CopyDirectories | CopyListing { .. } => {
                let contents = self.clipboard_listing(&cmd, side);
                if !contents.is_empty() {
                    ctx.copy_text(contents);
                    self.toast("Copied selection to the clipboard.");
                }
            }
            CompareDirs => self.compare_dirs(false, 0),
            CompareDirectoryOptions { recursive: false, mode } => self.compare_dirs(false, mode),
            CompareDirectoryOptions { recursive: true, mode } => self.compare_directory_trees(mode),
            MarkNewerHideSame => self.compare_dirs(true, 0),
            SyncDirs => match crate::sync::SyncTool::from_panels(&self.tab(Side::Left).loc, &self.tab(Side::Right).loc) {
                Some(mut sync) => {
                    sync.ignored = self.ignored.clone();
                    sync.plugins = self.cfg.plugins.clone();
                    sync.presets = self.cfg.search_presets.clone();
                    self.dialog = Some(Dialog::Sync(Box::new(sync)));
                }
                None => self.error("Choose two Windows folders, or a Windows folder and a ZIP or FTP folder."),
            },
            SyncOpen(args) => {
                let (immediate, name) = args.strip_prefix('=').map_or((false, args.as_str()), |tail| (true, tail.trim()));
                let Some(mut sync) = crate::sync::SyncTool::from_panels(&self.tab(Side::Left).loc, &self.tab(Side::Right).loc) else {
                    self.error("Choose two Windows folders, or a Windows folder and a ZIP or FTP folder.");
                    return;
                };
                sync.ignored = self.ignored.clone();
                    sync.plugins = self.cfg.plugins.clone();
                sync.presets = self.cfg.search_presets.clone();
                let section = if name.is_empty() { "SyncProfile:<Last>".into() } else { format!("SyncProfile:{name}") };
                if !sync.load_profile(&self.cfg.tool_profiles, &section, !name.is_empty()) && !name.is_empty() {
                    self.error(format!("Unknown synchronization profile: {name}"));
                    return;
                }
                if immediate {
                    sync.start(ctx);
                }
                self.dialog = Some(Dialog::Sync(Box::new(sync)));
            }
            CdTree => {
                if let Some(dir) = self.atab().loc.host_dir() {
                    let mut tree = crate::tree::TreeDialog::new(&dir, self.list_opts());
                    tree.everything_instance.clone_from(&self.cfg.everything_instance);
                    self.dialog = Some(Dialog::Tree(Box::new(tree)));
                }
            }
            ViewInternal(selected) => if selected { self.view_selected(true); } else { self.view_current(true); },
            ViewLister(selected) => if selected { self.view_selected(false); } else { self.view_current(false); },
            ViewExternal => self.view_external(),
            ViewOptions { mode, options, path } => self.view_with_options(ctx, *mode, &options, &path),
            View if self.cfg.view_external_by_default => {
                if self.atab().cursor_entry().is_some_and(|entry| entry.is_dir) {
                    self.view_current(false);
                } else {
                    self.view_external();
                }
            }
            ViewOtherViewer if !self.cfg.view_external_by_default => self.view_external(),
            View | ViewAlternate | ViewOtherViewer => {
                if self.cfg.view_selected != (cmd == ViewAlternate) {
                    self.view_selected(false);
                } else {
                    self.view_current(false);
                }
            }
            RunFileAction { command, paths } => self.run_file_action(&command, &paths),
            DropFolder { sources, location, modifiers } => {
                self.drop_at_target(sources, crate::ui::DropTarget::Folder(location), modifiers);
            }
            Edit => {
                let c = self.atab().cursor;
                if self.atab().cursor_entry().is_none_or(|entry| entry.is_dir) { return; }
                if let Some(source) = self.source_at(side, c) {
                    self.edit_source(source);
                }
            }
            EditNew | CreateNewFile => {
                let launch = cmd == EditNew;
                if self.atab().loc.fs_path().is_some() || launch && matches!(self.atab().loc, Location::Remote { .. } | Location::Archive { .. }) {
                    let def = self.atab().cursor_entry().filter(|e| !e.is_dir).map(|e| e.name.clone()).unwrap_or_else(|| "new.txt".into());
                    let prompt = if launch { "Edit file (created if it does not exist):" } else { "Create a new file:" };
                    self.dialog = Some(Dialog::input(InputKind::NewFile { launch }, prompt, def, Vec::new()));
                } else if !launch {
                    self.error("Creating a file without an editor requires a file system directory.");
                }
            }
            EditOptions(switches) => {
                let name = switches.names.clone().or_else(|| {
                    self.atab().cursor_entry().filter(|entry| !entry.is_dir).map(|entry| entry.name.clone())
                });
                if switches.create && !switches.go {
                    self.dialog = Some(Dialog::input(InputKind::EditOptions(switches), "File names:", name.unwrap_or_else(|| "new.txt".into()), Vec::new()));
                } else if let Some(name) = name {
                    self.edit_with_options(&name, &switches, SystemTime::now());
                }
            }
            Copy | Move | CopySame => self.transfer_dialog(cmd == Move, cmd == CopySame),
            SystemAssociations => {
                let Some(entry) = self.atab().cursor_entry().filter(|entry| !entry.is_dir && !entry.is_parent) else {
                    self.error("Select a file.");
                    return;
                };
                let name = entry.name_shown();
                let extension = Path::new(name).extension().map(|value| format!(".{}", value.to_string_lossy())).unwrap_or_default();
                let program = win::default_application(&extension).unwrap_or_else(|| "No default application found".into());
                let kind = win::type_name(name, false);
                self.dialog = Some(Dialog::SystemAssociations { extension, program, kind });
            }
            VolumeLabel => {
                let letter = self.atab().loc.drive_letter().filter(|&letter| self.drives.iter().any(|device| {
                    device.letter == letter && matches!(device.kind, win::DriveKind::Fixed | win::DriveKind::Removable | win::DriveKind::Ram)
                }));
                if let Some(letter) = letter {
                    match win::volume::read(letter) {
                        Ok(volume) => self.dialog = Some(Dialog::input(InputKind::VolumeLabel { letter, serial: volume.serial },
                            &format!("New label for {letter}: ({})", volume.filesystem), volume.label, Vec::new())),
                        Err(error) => self.error(error.to_string()),
                    }
                } else {
                    self.error("Select a local writable volume.");
                }
            }
            PrintDirectory { recursive } => {
                let tab = self.tab(side);
                if matches!(tab.loc, Location::Archive { .. }) {
                    self.error("Open a folder outside the archive to print a file list.");
                    return;
                }
                let targets = tab.targets();
                if targets.is_empty() {
                    self.error("Select the files or folders to print.");
                    return;
                }
                if recursive {
                    let Some(path) = tab.loc.fs_path() else {
                        self.error("Printing subfolders requires a Windows file system path.");
                        return;
                    };
                    let selected = targets.iter().filter_map(|&index| tab.loc.child_path(&tab.entries[index])).collect();
                    self.dialog = Some(Dialog::Print(Box::new(crate::printing::State::folder(
                        path.to_owned(), selected, self.list_opts(), tab.view.detailed(), self.ignored.clone(),
                    ))));
                } else {
                    let rows = targets.iter().map(|&index| {
                        let entry = &tab.entries[index];
                        crate::printing::list_row(entry.name_shown(), entry.is_dir, entry.size, entry.modified, tab.view.detailed())
                    }).collect();
                    let document = crate::printing::Document::new(tab.loc.display(), rows);
                    self.dialog = Some(Dialog::Print(Box::new(crate::printing::State::text(document))));
                }
            }
            PrintMenu => self.open_print_submenu(),
            PrintFileContents | PrintCursorFile => {
                let sources = if cmd == PrintCursorFile {
                    self.source_at(side, self.tab(side).cursor).into_iter().collect()
                } else {
                    self.sources(side)
                };
                let paths: Vec<_> = sources.into_iter().filter_map(|source| match source {
                    Source::Fs(path) if path.is_file() => Some(path),
                    _ => None,
                }).collect();
                if paths.is_empty() {
                    self.error("Select one or more files with a Windows path.");
                } else {
                    self.dialog = Some(Dialog::PrintFiles(paths));
                }
            }
            EncodeMime | DecodeMime | SplitFile | CombineFiles => {
                let sources = self.sources(side);
                let [Source::Fs(source)] = sources.as_slice() else {
                    self.error("Select one local file.");
                    return;
                };
                if !source.is_file() {
                    self.error("Select a regular file.");
                    return;
                }
                let dest = self.tab(side.other()).loc.fs_path().unwrap_or_else(|| source.parent().unwrap_or(Path::new(".")));
                self.dialog = Some(if matches!(cmd, EncodeMime | DecodeMime) {
                    Dialog::MimeFile {
                        source: source.clone(), dest: dest.to_string_lossy().into(),
                        encode: cmd == EncodeMime, lines: String::new(), bytes: String::new(),
                    }
                } else {
                    Dialog::FileParts {
                        source: source.clone(), dest: dest.to_string_lossy().into(),
                        size: (cmd == SplitFile).then(|| "64 MiB".to_owned()),
                    }
                });
            }
            CreateShortcuts => {
                let location = self.tab(side.other()).loc.clone();
                let sources = self.sources(side);
                self.drop_at_target(sources, crate::ui::DropTarget::Folder(location), Modifiers::CTRL | Modifiers::SHIFT);
            }
            ShortcutOptions(options) => {
                let Some(dir) = self.tab(side.other()).loc.fs_path().or_else(|| self.atab().loc.fs_path()) else {
                    self.error("Open a Windows destination folder.");
                    return;
                };
                let filter = options.filter.as_deref().map(crate::mask::MaskSet::parse);
                let sources: Vec<_> = self.sources(side).into_iter().filter_map(|source| match source {
                    Source::Fs(path) if filter.as_ref().is_none_or(|filter| filter.matches(
                        &path.file_name().unwrap_or_default().to_string_lossy(), path.is_dir())) => Some(path),
                    _ => None,
                }).collect();
                if sources.is_empty() { self.error("Select Windows files or folders that match the shortcut filter."); return; }
                let target = options.target.map(|target| vfs::resolve_input_path(dir, &target).to_string_lossy().into_owned())
                    .unwrap_or_else(|| dir.to_string_lossy().into_owned());
                if options.go {
                    self.create_parameterized_shortcuts(sources, &target, options.overwrite);
                } else {
                    self.dialog = Some(Dialog::input(InputKind::CreateShortcuts(sources, options.overwrite),
                        "Destination folder or shortcut name", target, vec![]));
                }
            }
            TransferOptions { moving, switches } => self.transfer_options(moving, switches),
            Rename => self.start_rename(),
            RenameSelected => {
                let tab = self.atab();
                let mut marked = tab.entries.iter().enumerate().filter(|(_, entry)| entry.selected.get() && !entry.is_parent);
                let single = marked.next().filter(move |_| marked.next().is_none());
                self.start_inline_rename(single.map_or(tab.cursor, |(index, _)| index));
            }
            RenameAtCursor => self.start_inline_rename(self.atab().cursor),
            FolderOptions { other, switches } => {
                let target = if other { side.other() } else { side };
                let names = switches.names.clone();
                if switches.go {
                    self.create_folders_with_options(target, &names, switches, std::time::SystemTime::now());
                } else {
                    self.dialog = Some(Dialog::input(InputKind::FolderOptions(target, switches),
                        "Enter folder names:", names, Vec::new()));
                }
            }
            MkDir | MkDirOther => {
                let target = if cmd == MkDirOther { side.other() } else { side };
                let tab = self.tab(target);
                if matches!(tab.loc, Location::Results { .. } | Location::Network(_) | Location::Shell { .. }) {
                    return;
                }
                let name = tab.cursor_entry().filter(|e| !e.is_parent).map_or_else(String::new, |e| {
                    if matches!(tab.loc, Location::Wfx { .. }) {
                        crate::format::split_ext(&e.name, e.is_dir).0.to_owned()
                    } else {
                        e.name.clone()
                    }
                });
                let kind = if cmd == MkDirOther { InputKind::MkDirOther } else { InputKind::MkDir };
                self.dialog = Some(Dialog::input(kind, "New folder (directory):", name, Vec::new()));
            }
            Delete | DeleteNow => self.delete_dialog(cmd == DeleteNow),
            RecycleBinMenu(at) => {
                if let Some(hwnd) = self.hwnd {
                    let client = ((at.x * self.ppp) as i32, (at.y * self.ppp) as i32);
                    if let Err(e) = win::shell_recycle_bin_menu(hwnd, client, win::shift_down()) {
                        self.toast(format!("Recycle Bin menu: {e}"));
                    }
                }
            }
            Pack => self.pack_dialog(false),
            MovePack => self.pack_dialog(true),
            ArchiveOptions { unpack, moving, args } => {
                if unpack { self.unpack_dialog(); } else { self.pack_dialog(moving); }
                if let Some(dialog) = &mut self.dialog && !dialog.apply_archive_options(&args) {
                    self.error("Unsupported archive options. Check the command parameters.");
                }
            }
            UnlockArchive => self.unlock_archive_dialog(),
            Unpack => self.unpack_dialog(),
            TestArchive => self.test_archives(),
            EditComment => {
                let tab = self.tab(side);
                let Some(path) = tab.cursor_entry().filter(|entry| !entry.is_dir && !entry.is_parent)
                    .and_then(|entry| tab.loc.child_path(entry)).filter(|_| tab.loc.fs_path().is_some()) else {
                    self.error("Select a regular file in a Windows folder.");
                    return;
                };
                self.dialog = Some(Dialog::FileComment(crate::comments::Dialog::open(ctx, path)));
            }
            Properties => {
                let tab = self.atab();
                if matches!(tab.loc, Location::Wfx { .. }) {
                    let entry = tab.cursor_entry().filter(|entry| !entry.is_parent).cloned();
                    self.wfx_execute(side, tab.loc.clone(), entry, "properties");
                    return;
                }
                if let Some(location @ Location::Wfx { .. }) = tab.cursor_entry().and_then(vfs::FileEntry::navigation) {
                    self.wfx_execute(side, location.clone(), None, "properties");
                    return;
                }
                if let Some((conn, dir)) = tab.loc.remote() {
                    let path = match tab.cursor_entry() {
                        Some(entry) if !entry.is_parent => crate::remote::join(dir, &entry.name),
                        _ => dir.to_owned(),
                    };
                    let state = crate::remote_properties::RemotePropertiesDialog::open(ctx, conn.clone(), path);
                    self.dialog = Some(Dialog::RemoteProperties(Box::new(state)));
                    return;
                }
                let path = match tab.cursor_entry() {
                    Some(e) if !e.is_parent => tab.loc.child_path(e),
                    _ => tab.loc.fs_path().map(Path::to_path_buf),
                };
                if let Some(p) = path {
                    win::show_properties(self.hwnd, &p);
                }
            }
            DirectorySharingProperties | FileSecurityProperties => {
                let tab = self.atab();
                let sharing = cmd == DirectorySharingProperties;
                let path = match tab.cursor_entry() {
                    Some(entry) if !entry.is_parent && (!sharing || entry.is_dir) => tab.loc.child_path(entry),
                    _ => tab.loc.fs_path().map(Path::to_path_buf),
                };
                if let Some(path) = path {
                    if !win::show_property_page(self.hwnd, &path, if sharing { "Sharing" } else { "Security" }) {
                        win::show_properties(self.hwnd, &path);
                    }
                }
            }
            EditNtfsSecurity { audit } => {
                let tab = self.atab();
                let path = tab.cursor_entry().filter(|entry| !entry.is_parent)
                    .and_then(|entry| tab.loc.child_path(entry)).or_else(|| tab.loc.fs_path().map(Path::to_owned));
                let (Some(path), Some(owner)) = (path, self.hwnd) else {
                    self.error("Select an NTFS file or folder.");
                    return;
                };
                let owner = owner.0 as usize;
                let (label, page) = if audit { ("NTFS auditing", win::ntfs_editor::Page::Audit) }
                    else { ("NTFS ownership", win::ntfs_editor::Page::Owner) };
                self.dialog = Some(crate::dialogs::FileChange::start(ctx, label, 0, move |_| {
                    match win::ntfs_editor::edit(owner, &path, page) {
                        Ok(()) => ("Windows security dialog closed.".into(), false, false),
                        Err(error) => (error.to_string(), true, false),
                    }
                }));
            }
            Attributes => {
                let tab=self.tab(side);
                if let Location::Wfx{module,dir,..}=&tab.loc {
                    let rows:Vec<_>=tab.targets().into_iter().map(|i|tab.entries[i].clone()).collect();
                    if !rows.is_empty(){self.dialog=Some(Dialog::wfx_attributes(side,module.clone(),dir.clone(),rows));}
                    return;
                }
                if self.tab(side).loc.remote().is_some() {
                    if let Some(state) = crate::remote_permissions::RemotePermissions::from_panel(self, side) {
                        self.dialog = Some(Dialog::RemotePermissions(Box::new(state)));
                    }
                    return;
                }
                let paths: Vec<PathBuf> = self.sources(side).into_iter().filter_map(|s| if let Source::Fs(p) = s { Some(p) } else { None }).collect();
                if !paths.is_empty() {
                    self.dialog = Some(Dialog::attributes(paths));
                }
            }
            AttributeOptions(args) => {
                let paths: Vec<_> = self.sources(side).into_iter().filter_map(|source| match source {
                    Source::Fs(path) => Some(path),
                    _ => None,
                }).collect();
                if paths.is_empty() {
                    self.error("Select files or directories on the Windows file system.");
                    return;
                }
                let Dialog::Attributes(mut state) = Dialog::attributes(paths) else { unreachable!() };
                match state.apply_options(&args, &self.cfg.tool_profiles, &self.cfg.plugins, |other| {
                    let tab = self.tab(if other { side.other() } else { side });
                    tab.cursor_entry().filter(|entry| !entry.is_parent).and_then(|entry| tab.loc.child_path(entry))
                }) {
                    Ok(false) => self.dialog = Some(Dialog::Attributes(state)),
                    Ok(true) => match state.start(ctx) {
                        Ok(dialog) => self.dialog = Some(dialog),
                        Err(error) => self.error(error),
                    },
                    Err(error) => self.error(error),
                }
            }
            OccupiedSpace => self.occupied_space(),
            AllDirSizes => {
                self.cancel_dir_sizes(self.atab().id);
                let indices = self.atab().entries.iter().enumerate()
                    .filter_map(|(index, entry)| (entry.is_dir && !entry.is_parent).then_some(index)).collect();
                self.calc_dir_sizes(side, indices);
            }
            MultiRename | MultiRenamePreset(_) => {
                if matches!(&cmd, MultiRenamePreset(args) if args.eq_ignore_ascii_case("<UNDO>")) {
                    if self.rename_undo.is_none() {
                        self.error("There is no rename to undo.");
                    } else {
                        let mut tool = crate::rename::RenameTool::new(Vec::new());
                        tool.schedule_undo();
                        self.dialog = Some(Dialog::MultiRename(Box::new(tool)));
                    }
                    return;
                }
                let tab = self.atab();
                let mut items: Vec<(PathBuf, FileEntry)> = Vec::new();
                if matches!(tab.loc, Location::Fs(_) | Location::FsAlias { .. } | Location::Results { origin: None, .. }) {
                    for i in tab.targets() {
                        let e = tab.entries[i].clone();
                        if let Some(path) = tab.loc.child_path(&e) {
                            items.push((path, e));
                        }
                    }
                }
                if !items.is_empty() || self.rename_undo.is_some() {
                    let mut tool = crate::rename::RenameTool::new(items);
                    if let MultiRenamePreset(args) = cmd {
                        let name = args.trim_start_matches('=').trim();
                        if !tool.load_profile(&self.cfg.tool_profiles, name, args.starts_with('='), args.starts_with('=') && !args.starts_with("==")) {
                            self.error(format!("Unknown rename profile: {name}"));
                            return;
                        }
                    }
                    self.dialog = Some(Dialog::MultiRename(Box::new(tool)));
                }
            }
            Search | SearchInDirectory { .. } => {
                let tab = self.atab();
                let start = match cmd {
                    SearchInDirectory { drive: Some(drive) } => Location::fs(format!("{drive}:\\")),
                    SearchInDirectory { drive: None } => tab.cursor_entry()
                        .filter(|entry| entry.is_dir && !entry.is_parent)
                        .and_then(|entry| tab.loc.entry_dir(entry))
                        .unwrap_or_else(|| tab.loc.clone()),
                    _ => tab.loc.clone(),
                };
                if matches!(start, Location::Network(_) | Location::Shell { .. }) {
                    self.error("Open a folder before starting a search.");
                    return;
                }
                let selected = tab.entries.iter().filter(|e| cmd == Search && e.selected.get() && !e.is_parent).map(|e| {
                    e.full_path.clone().unwrap_or_else(|| match start.fs_path() {
                        Some(dir) => dir.join(&e.name),
                        None => PathBuf::from(&e.name),
                    })
                }).collect();
                if let Some(s) = &self.search {
                    s.reveal(ctx, start, selected);
                } else {
                    self.search = Some(crate::search::SearchHandle::new(start, selected, &self.cfg, &self.pal));
                }
                if let Some(search)=&self.search {
                    let (runtime,_,prompt)=self.wfx_context();
                    search.set_wfx(runtime,prompt,self.ignored.clone());
                }
            }
            SearchStandalone => {
                let loc = &self.atab().loc;
                let path = match loc {
                    Location::Archive { .. } => loc.display(),
                    _ => match loc.fs_path() {
                        Some(path) => path.to_string_lossy().into_owned(),
                        None => { self.error("Open a filesystem folder or archive for a separate search."); return; }
                    },
                };
                if let Err(error) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe)
                    .arg("/S=F").arg(format!("/I={}", self.cfg.file.display())).arg(path).spawn())
                {
                    self.error(format!("Could not start a separate search: {error}"));
                }
            }
            CompareContent => self.compare_content(ctx),
            Checksum => self.checksum(),
            VerifyChecksums => self.verify_checksums(),
            Hotlist => self.open_hotlist(None),
            HotlistAt { side, at } => {
                self.active = side;
                self.focus = MainFocus::Panel;
                self.open_hotlist(Some(at));
            }
            AddToHotlist => {
                if let Some(dir) = self.atab().loc.fs_path() {
                    let name = self.atab().loc.caption();
                    let path = dir.to_string_lossy().into_owned();
                    self.cfg.hotlist.push(crate::config::HotlistEntry::path(name, path));
                    self.save_config();
                    self.toast("Added to directory hotlist");
                }
            }
            RemoveFromHotlist(index) => {
                if index < self.cfg.hotlist.len() {
                    self.cfg.hotlist.remove(index);
                    self.save_config();
                }
            }
            HotlistSubmenu(entries) => {
                let mut items = hotlist_items(&entries);
                items.push(PopupItem::separator());
                items.push(PopupItem::new("Back to Directory Hotlist", "", Hotlist));
                self.open_popup(items);
            }
            ApplyHotlist(entry) => {
                let old_side = self.active;
                let command = entry.path.trim();
                if hotlist_command(command) {
                    self.run_button(ctx, crate::buttonbar::BarButton::command(command), Vec::new());
                } else if let Some(path) = command.strip_suffix("\\:") {
                    self.open_startup_path(side, path, true, false, crate::win::instance::TabOpen::Current);
                } else if !command.is_empty() {
                    self.goto_typed_path(side, hotlist_path(command));
                }
                if !entry.target.trim().is_empty() && self.dialog.is_none() {
                    self.goto_typed_path(side.other(), hotlist_path(entry.target.trim()));
                    self.active = old_side;
                }
            }
            ConfigureHotlist => self.dialog = Some(Dialog::Hotlist { entries: self.cfg.hotlist.clone(), sel: 0, reveal: false }),
            ClipCopy | ClipCut => {
                let paths: Vec<PathBuf> = self.sources(side).into_iter().filter_map(|s| if let Source::Fs(p) = s { Some(p) } else { None }).collect();
                if !paths.is_empty() {
                    match win::set_clipboard_files(&paths, cmd == ClipCut) {
                        Ok(()) => self.toast(format!("{} {} item(s) to the clipboard", if cmd == ClipCut { "Cut" } else { "Copied" }, paths.len())),
                        Err(e) => self.error(format!("Clipboard error: {e}")),
                    }
                }
            }
            ClipPaste => {
                let dest = match &self.atab().loc {
                    Location::Fs(d) | Location::FsAlias { target: d, .. } => Dest::Dir(d.clone()),
                    Location::Archive { archive, inner } => Dest::Archive { archive: archive.clone(), inner: inner.clone() },
                    Location::Remote { conn, path } => Dest::Remote { conn: conn.clone(), dir: path.clone() },
                    _ => return,
                };
                match win::get_clipboard_files() {
                    Some((files, cut)) if !files.is_empty() => {
                        self.start_job(OpRequest {
                            kind: if cut { OpKind::Move } else { OpKind::Paste },
                            sources: files.into_iter().map(Source::Fs).collect(),
                            dest: Some(dest),
                            mask: "*.*".into(),
                        });
                    }
                    _ => self.toast("No files on the clipboard"),
                }
            }
            ContextMenu { extended } => self.open_context_menu(None, false, extended),
            PointerContextMenu { at, background, extended } => self.open_context_menu(Some(at), background, extended),
            FolderContextMenu { side, dir, at, extended } => self.open_folder_context_menu(side, &dir, at, extended),
            OpenTerminal => {
                if let Some(dir) = self.atab().loc.host_dir() {
                    let term = self.cfg.terminal.clone();
                    if let Err(e) = win::spawn_detached(&term, "", Some(&dir)) {
                        self.error(format!("Could not start {term}: {e}"));
                    }
                }
            }
            OpenWsl => {
                let dir = self.atab().loc.host_dir();
                if let Err(error) = win::wsl::open(dir.as_deref()) {
                    self.error(format!("Could not start Windows Subsystem for Linux: {error}"));
                }
            }
            OpenExplorer => {
                if let Some(dir) = self.atab().loc.host_dir() {
                    let _ = win::spawn_detached("explorer.exe", &format!("\"{}\"", dir.display()), None);
                }
            }
            OpenDesktop => self.exec(ctx, OpenPlace(side, win::places::DESKTOP)),
            CmdHistory | CompletePath | CmdAddName | CmdAddPath | CmdCopyPath | CmdCopyTargetPath if !self.cfg.show_cmdline => {}
            CompletePath => self.complete_directory_argument(ctx, false),
            ApplyCompletedPath(Some(side), line) => {
                if let Some(edit) = self.path_edit.as_mut().filter(|edit| edit.side == side) {
                    edit.text = line;
                    edit.edit_mask = false;
                    edit.init = false;
                    let id = egui::Id::unique(("path-edit", side.index()));
                    ctx.memory_mut(|m| m.request_focus(id));
                    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(edit.text.chars().count()))));
                    state.store(ctx, id);
                }
            }
            ApplyCompletedPath(None, line) => {
                self.cmdline = line;
                self.cmd_recall = None;
                self.focus_command_line(ctx);
                if self.cmdline.ends_with('"') {
                    let id = egui::Id::unique("cmdline");
                    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
                    let caret = egui::text::CCursor::new(self.cmdline.chars().count() - 1);
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(caret, caret)));
                    state.store(ctx, id);
                }
            }
            CmdHistory => {
                self.focus_command_line(ctx);
                self.open_cmd_history();
            }
            PrevCommand | NextCommand => self.recall_command(ctx, cmd == PrevCommand),
            ExecuteCommandLine { keep_open } => {
                // TextEdit must apply any text or paste events from this frame first.
                let line = std::mem::take(&mut self.cmdline);
                self.cmd_recall = None;
                self.focus = MainFocus::Panel;
                self.run_command_line(&line, keep_open);
            }
            CmdAddName | CmdAddPath => {
                let tab = self.atab();
                if let Some(e) = tab.cursor_entry().filter(|e| !e.is_parent) {
                    let text = if cmd == CmdAddPath {
                        tab.loc.child_path(e).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| e.name.clone())
                    } else {
                        e.name_shown().to_string()
                    };
                    let quoted = if text.contains(' ') { format!("\"{text}\"") } else { text };
                    if !self.cmdline.is_empty() && !self.cmdline.ends_with(' ') {
                        self.cmdline.push(' ');
                    }
                    self.cmdline.push_str(&quoted);
                    self.cmdline.push(' ');
                    self.cmd_recall = None;
                    self.focus_command_line(ctx);
                }
            }
            CmdCopyPath | CmdCopyTargetPath => {
                let source = if cmd == CmdCopyPath { side } else { side.other() };
                let p = self.tab(source).loc.display();
                self.cmdline.push_str(&p);
                self.cmd_recall = None;
                self.focus_command_line(ctx);
            }
            FocusCmdLine => self.focus_command_line(ctx),
            FocusPanel => self.focus = MainFocus::Panel,
            ClearCommandLine => {
                self.cmdline.clear();
                if self.next_completion.is_some_and(|(side, _)| side.is_none()) {
                    self.next_completion = None;
                }
            }
            FocusMainMenu => {
                self.popup = None;
                self.menu_focus = Some(0);
            }
            SetWindowState(state) => {
                use crate::commands::WindowState;
                use egui::ViewportCommand;
                match state {
                    WindowState::Minimized => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                    WindowState::Maximized => ctx.send_viewport_cmd(ViewportCommand::Maximized(true)),
                    WindowState::Restored => {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                    }
                }
            }
            Options => self.exec(ctx, ConfigurePage(Default::default())),
            ConfigureMainMenu => self.exec(ctx, ConfigurePage(crate::dialogs::OptionsPage::MainMenu)),
            CommandPalette => {
                self.reload_start_menu();
                self.dialog = Some(crate::dialogs::command_palette::open(self));
            }
            ConfigurePage(page) => self.dialog = Some(crate::dialogs::options::open(&self.cfg, page, None)),
            ConfigureStartMenu => match crate::start_menu::Editor::open(&self.user_command_file()) {
                Ok(editor) => self.dialog = Some(Dialog::StartMenu(editor)),
                Err(error) => self.error(format!("Could not open the Start menu settings: {error}")),
            },
            ConfigureShortcuts => self.dialog = Some(Dialog::Shortcuts(crate::shortcuts::Editor::new(self.cfg.shortcuts.clone()))),
            ConfigureColumns => {
                let index = match self.atab().view {
                    ViewMode::Custom(index) => index,
                    _ => 0,
                };
                self.dialog = Some(Dialog::CustomColumns(crate::custom_columns::Editor::new(self.cfg.column_sets.clone(), index)));
            }
            LoadContentFields { selected } => {
                let tab = self.atab();
                let cursor = tab.cursor;
                let use_cursor = selected && !tab.entries.iter().any(|entry| entry.selected.get() && !entry.is_parent);
                self.load_content_fields(ctx, |index, entry| !selected || entry.selected.get() || use_cursor && index == cursor);
            }
            StopContentFields => self.content_cache.stop(),
            FocusButtonBar(kind) => self.focus_button_bar(ctx, kind),
            ReloadSelectedThumbnails => {
                let paths: HashSet<_> = self.sources(side).into_iter().filter_map(|source| match source {
                    Source::Fs(path) if path.is_file() => Some(path),
                    _ => None,
                }).collect();
                self.thumbs.reload(paths);
                ctx.request_repaint();
            }
            ChangeArchiveEncoding => {
                let Location::Archive { archive, .. } = &self.atab().loc else {
                    self.error("Open a ZIP archive to change the file name encoding.");
                    return;
                };
                if crate::archive::format_of(&archive.to_string_lossy()) != Some(crate::archive::Format::Zip) {
                    self.error("File name encoding can be changed for ZIP archives.");
                    return;
                }
                self.dialog = Some(Dialog::ArchiveEncoding { archive: archive.clone(), code_page: self.zips.packers.name_encoding(archive) });
            }
            ShowFileHint => {
                if let Some(entry) = self.atab().cursor_entry().filter(|entry| !entry.is_parent) {
                    let details = if entry.is_dir { "Folder".into() } else { format!("{} bytes", crate::format::thousands(entry.size)) };
                    self.toast(format!("{} · {details}", entry.name_shown()));
                }
            }
            OpenAsUser => {
                let Some(Source::Fs(path)) = self.atab().cursor_entry().filter(|entry| !entry.is_dir)
                    .and_then(|_| self.source_at(side, self.atab().cursor))
                else { self.error("Select a local program."); return; };
                if let Err(error) = win::shell_execute("runasuser", &path.to_string_lossy(), "", path.parent()) {
                    self.error(error);
                }
            }
            ShellNewMenu => {
                let Some(hwnd) = self.hwnd else { return; };
                let Some(dir) = self.atab().loc.fs_path().map(Path::to_owned) else {
                    self.error("Open a Windows folder to create a file using the shell.");
                    return;
                };
                let point = self.cursor_rects[side.index()].map_or(self.list_rects[side.index()].left_top(), |rect| rect.left_bottom());
                match win::shell_new_menu(hwnd, &dir, ((point.x * self.ppp) as i32, (point.y * self.ppp) as i32)) {
                    Ok(win::MenuOutcome::Invoked) => self.refresh_after_shell(side, &dir),
                    Ok(_) => {}
                    Err(error) => self.error(error),
                }
            }
            AdministerServer => {
                let host = match &self.atab().loc {
                    Location::Network(Some(name)) => Some(name.as_str()),
                    location => location.fs_path().and_then(Path::to_str).and_then(vfs::unc_parts).map(|(host, _)| host),
                };
                let target = host.map_or_else(|| r"\\".into(), |host| format!(r"\\{host}\C$"));
                self.dialog = Some(Dialog::input(InputKind::AdministerServer(side), "Network share", target, vec![]));
            }
            ShowFileUser => {
                let Some(Source::Fs(path)) = self.atab().cursor_entry().filter(|entry| !entry.is_dir)
                    .and_then(|_| self.source_at(side, self.atab().cursor))
                else { self.error("Select a local file shared by this computer."); return; };
                if path.to_str().and_then(vfs::unc_parts).is_some() {
                    self.error("Select the file on the computer that hosts the share.");
                    return;
                }
                self.dialog = Some(crate::dialogs::FileChange::start(ctx, "Remote file users", 0, move |cancel| {
                    match win::shares::file_users(&path, cancel) {
                        Ok(users) if users.is_empty() => ("No remote users have this file open.".into(), false, false),
                        Ok(users) => (users.join("\n"), false, false),
                        Err(error) => (error.to_string(), true, error.kind() == std::io::ErrorKind::Interrupted),
                    }
                }));
            }
            ModernShare => {
                let Some(hwnd) = self.hwnd else { return; };
                let paths: Option<Vec<_>> = self.sources(side).into_iter().map(|source| match source {
                    Source::Fs(path) if path.is_file() => Some(path),
                    _ => None,
                }).collect();
                let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
                    self.error("Select Windows files to share.");
                    return;
                };
                self.share_session = None;
                match win::shares::ShareSession::show(hwnd, paths) {
                    Ok(session) => self.share_session = Some(session),
                    Err(error) => self.error(format!("Windows Share: {error}")),
                }
            }
            ConfigureViews(rules) => self.dialog = Some(Dialog::ViewModes(crate::view_modes::Editor::new(self.cfg.view_modes.clone(), rules))),
            ToggleAutoView => {
                let mut modes = self.cfg.view_modes.clone();
                modes.enabled = !modes.enabled;
                self.replace_view_modes(modes);
            }
            ApplyViewMode(panel, id) => self.set_named_view(panel.side(self.active), id),
            NumberedViewMode(panel, index) => {
                if index == 0 {
                    self.set_named_view(panel.side(self.active), self.cfg.view_modes.fallback);
                } else if let Some(mode) = self.cfg.view_modes.profiles.get(index - 1) {
                    self.set_named_view(panel.side(self.active), Some(mode.id));
                }
            }
            NamedViewMode(panel, name) => {
                if let Some(mode) = self.cfg.view_modes.profiles.iter().find(|mode| mode.name.eq_ignore_ascii_case(&name)) {
                    self.set_named_view(panel.side(side), Some(mode.id));
                } else {
                    self.error(format!("No view mode named {name}."));
                }
            }
            ViewModesMenu(panel) => {
                let side = panel.side(self.active);
                self.open_view_mode_menu(side, self.panel_rects[side.index()].left_top() + egui::vec2(4.0, 60.0));
            }
            ConfigurePlugins => {
                let tab = self.atab();
                let path = tab.cursor_entry().and_then(|entry| tab.loc.child_path(entry));
                self.dialog = Some(Dialog::Plugins(crate::plugins::Editor::new(self.cfg.plugins.clone(), path.as_deref())));
            }
            UnloadPlugins => {
                if !self.wfx_jobs.is_empty() || self.jobs.iter().any(|job| !job.progress().finished) {
                    self.error("Wait for file and plugin operations to finish before unloading plugins.");
                    return;
                }
                self.content_cache.stop();
                self.content_cache = Default::default();
                self.wfx.retain(&[]);
                self.panel_preview.wlx.internal();
                for viewer in &mut self.viewers { viewer.use_builtin_only(); }
                self.thumbs.clear();
                self.toast("Plugins unloaded.");
            }
            ColumnSetAt(panel, index) => {
                let target = panel.side(side);
                if index == 0 {
                    self.tab_mut(target).view = ViewMode::Full;
                    self.tab_mut(target).follow_cursor = true;
                } else if index <= self.cfg.column_sets.len() {
                    let tab = self.tab_mut(target);
                    tab.view = ViewMode::Custom(index - 1);
                    tab.follow_cursor = true;
                } else {
                    self.error("There is no custom column set with that number.");
                }
            }
            CustomViewMenu(panel) => {
                let target = panel.side(side);
                let anchor = self.list_rects[target.index()].left_top();
                self.open_view_menu(target, anchor, true);
            }
            SetAllTabsLock { locked, resets } => {
                for panel in [Side::Left, Side::Right] {
                    let ids: Vec<_> = self.panels[panel.index()].tabs.iter().map(|tab| tab.id).collect();
                    for id in ids {
                        self.tab_action(panel, id, crate::commands::TabAction::SetLock { locked, allow_navigation: resets });
                    }
                }
            }
            StartMenuItem(index) => {
                self.reload_start_menu();
                if let Some(action) = self.start_menu.numbered_command(index) {
                    self.exec(ctx, action);
                } else {
                    self.toast("There is no command at that Start menu number.");
                }
            }
            ColumnSet(index) => {
                if index < self.cfg.column_sets.len() {
                    self.atab_mut().view = ViewMode::Custom(index);
                    self.atab_mut().follow_cursor = true;
                }
            }
            CycleColumns(forward) => {
                let len = self.cfg.column_sets.len();
                if len == 0 { return; }
                let next = match self.atab().view {
                    ViewMode::Custom(index) if forward => (index + 1) % len,
                    ViewMode::Custom(index) => (index + len - 1) % len,
                    _ if forward => 0,
                    _ => len - 1,
                };
                self.exec(ctx, ColumnSet(next));
            }
            SortColumnNumber(index) => {
                let parameter = ctx.input(|i| if i.modifiers.shift { 8 } else if i.modifiers.ctrl { 4 } else { 3 });
                self.exec(ctx, SortParameter(Box::new(SortColumnNumber(index)), parameter));
            }
            ToggleTheme | SetDarkMode(_) => {
                let dark = match cmd { SetDarkMode(dark) => dark, _ => !self.dark };
                self.cfg.theme = if dark { ThemeMode::Dark } else { ThemeMode::Light };
                self.apply_theme(ctx);
                self.save_config();
            }
            ImportTc => match crate::config::find_tc_ini() {
                Some(path) => match crate::ini::Ini::load_tc_profile(&path) {
                    Ok((ini, missing)) => {
                        let previous_menu = self.cfg.main_menu_file.clone();
                        let (skipped_searches, audit) = self.cfg.import_tc_audit(&ini);
                        if self.cfg.main_menu_file != previous_menu {
                            match crate::main_menu_file::Layout::from_setting(&self.cfg.main_menu_file, &path) {
                                Ok(menu) => {
                                    self.custom_menu = menu;
                                    if !self.cfg.main_menu_file.trim().is_empty() {
                                        self.cfg.main_menu_file = path.parent().unwrap_or_else(|| Path::new(".")).join(
                                            vfs::expand_env(self.cfg.main_menu_file.trim().trim_matches('"')),
                                        ).to_string_lossy().into_owned();
                                    }
                                }
                                Err(_) => self.cfg.main_menu_file = previous_menu,
                            }
                        }
                        if let Some(search) = &self.search {
                            search.replace_history(ctx, self.cfg.search_history.clone());
                        }
                        let sites = self.import_tc_sites();
                        self.cfg.imported_from = Some(path.to_string_lossy().into_owned());
                        self.cfg.sftp_profiles_imported = false;
                        let sftp = match crate::plugins::filesystem::import_connections(&mut self.cfg) {
                            Ok(0) => String::new(),
                            Ok(n) => format!("\n- {n} new Secure FTP connection(s) without passwords"),
                            Err(e) => format!("\n- Secure FTP import failed: {e}"),
                        };
                        self.applied_dark = None;
                        let (l, r) = (self.cfg.left.clone(), self.cfg.right.clone());
                        for (s, pc) in [(Side::Left, l), (Side::Right, r)] {
                            if let Some(p) = pc.tabs.get(pc.active_tab) {
                                self.tab_mut(s).sort = pc.sort;
                                self.go(s, Location::fs(p), None);
                            }
                        }
                        let bars = self.import_tc_bars(&path, &ini);
                        self.import_user_commands(&path, &ini);
                        let bars = if bars.is_empty() { String::new() } else { format!("\n- the {}", bars.join(" and the ")) };
                        let missing = missing.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
                        self.save_config();
                        self.dialog = Some(Dialog::Message {
                            title: "Import".into(),
                            text: format!(
                                "Imported from {}:\n\n- {} hotlist entries\n- {} command line history entries\n- {} saved searches available\n- {sites} new FTP connection(s){sftp}{bars}\n- panel paths, sort order, quick search mode, mouse mode, theme and hidden-file setting\n\nUnmapped Total Commander settings remain in the original INI.{}{}\n\nProfile settings\n{audit}",
                                path.display(),
                                self.cfg.hotlist.len(),
                                self.cfg.cmd_history.len(),
                                self.cfg.search_presets.len(),
                                if missing.is_empty() { String::new() } else { format!("\n\nCould not read redirected settings from:\n{missing}") },
                                if skipped_searches.is_empty() { String::new() } else { format!("\n\nSkipped saved searches:\n{}", skipped_searches.join("\n")) },
                            ),
                            error: false,
                        });
                    }
                    Err(e) => self.error(format!("{}: {e}", path.display())),
                },
                None => self.error("No Total Commander configuration (wincmd.ini) was found."),
            },
            SaveSettings => {
                self.save_settings(true);
                self.toast(format!("Settings saved to {}", self.cfg.file.display()));
            }
            SaveWindowPosition => self.save_config(),
            SaveDirectoryHistory => {
                self.cfg.directory_history = self.snapshot_directory_history(&self.cfg.history_settings);
                self.save_config();
            }
            EditSettingsFiles => {
                if !self.cfg.file.is_file() { self.save_config(); }
                let files = [Some(self.cfg.file.clone()), self.cfg.site_file.clone()];
                for path in files.into_iter().flatten().filter(|path| path.is_file()) {
                    self.launch_file_program(&path, false);
                    if self.dialog.is_some() { break; }
                }
            }
            About => self.dialog = Some(Dialog::About),
            CommandBrowser => self.dialog = Some(Dialog::CommandBrowser { filter: String::new(), focus: 2 }),
            VisitCompatibilityHomepage => ctx.open_url(egui::OpenUrl::new_tab("https://www.ghisler.com/")),
            SystemInformation => self.dialog = Some(Dialog::SystemInformation(Box::new(crate::system_info::State::start(ctx)))),
            CheckForUpdates => self.open_update_check(ctx),
            KeyboardHelp => self.dialog = Some(Dialog::Keyboard),
            HelpIndex => crate::dialogs::open_help(self),
            Exit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Run(line) => self.run_command_line(&line, false),
            RunButton { button, dropped } => self.run_button(ctx, *button, dropped),
            RunButtonAsAdministrator(button) => self.run_button_as_admin(ctx, *button),
            UserCommand { name, params } => self.run_user_command(ctx, &name, &params, Vec::new()),
            OpenStartMenu => {
                self.menu_focus = self.start_menu_index();
                self.open_start_submenu(Vec::new());
            }
            StartSubmenu(route) => self.open_start_submenu(route),
            OpenNamedSite(name) => {
                if let Some(index) = self.cfg.sites.iter().position(|site| site.name.eq_ignore_ascii_case(&name)) {
                    self.connect_site(index);
                } else {
                    self.error(format!("No saved connection named {name}"));
                }
            }
            LoadTabs { name, side, append } => {
                let first = side.unwrap_or(self.active);
                let base = self.atab().loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
                let path = if name.is_empty() {
                    let Some(path) = self.pick_profile_file(base.join("tabs.tab"), false) else { return };
                    path
                } else {
                    vfs::resolve_input_path(&base, &name)
                };
                self.load_tab_file(&path, first, append, side.is_none(), true);
            }
            SaveTabs { name, side, both } => {
                let first = side.unwrap_or(self.active);
                let base = self.atab().loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
                self.save_tab_file(&vfs::resolve_input_path(&base, &name), first, both);
            }
            SaveSelectionDialog { ansi } | SaveDetailsDialog { ansi, .. } => {
                let base = self.atab().loc.host_dir().unwrap_or_default();
                let details = matches!(cmd, SaveDetailsDialog { .. });
                let headers = matches!(cmd, SaveDetailsDialog { headers: true, .. });
                if let Some(path) = self.pick_profile_file(base.join(if details { "details.txt" } else { "selection.txt" }), true) {
                    self.exec(ctx, SaveFileSelection { name: path.to_string_lossy().into(), details, ansi, headers });
                }
            }
            LoadSelectionDialog => {
                let base = self.atab().loc.host_dir().unwrap_or_default();
                if let Some(path) = self.pick_profile_file(base.join("selection.txt"), false) {
                    self.exec(ctx, LoadFileSelection(path.to_string_lossy().into()));
                }
            }
            LoadClipboardSelection => {
                if let Some(text) = win::clipboard_text() {
                    self.apply_selection_list(&text);
                } else {
                    self.toast("The clipboard has no text selection.");
                }
            }
            SaveFileSelection { name, details, ansi, headers } => {
                let tab = self.atab();
                let base = tab.loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
                let file = vfs::resolve_input_path(&base, &name);
                let mut lines = Vec::new();
                if headers { lines.push("Name\tSize\tDate\tAttributes".to_owned()); }
                for e in tab.entries.iter().filter(|e| e.selected.get() && !e.is_parent) {
                    if details {
                        let size = if e.is_dir { "<DIR>".to_owned() } else { crate::format::thousands(e.size) };
                        let date = e.modified.map(crate::format::datetime).unwrap_or_default();
                        lines.push(format!("{}\t{size}\t{date}\t{}", e.name_shown(), e.attr_text()));
                    } else {
                        lines.push(e.name_shown().into());
                    }
                }
                if let Err(error) = crate::file_list::save(&file, &lines.join("\r\n"), ansi) {
                    self.error(format!("{}: {error}", file.display()));
                }
            }
            LoadFileSelection(name) => {
                let base = self.atab().loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
                let path = vfs::resolve_input_path(&base, &name);
                match crate::file_list::decode(&path) {
                    Ok(text) => self.apply_selection_list(&text),
                    Err(error) => self.error(format!("{}: {error}", path.display())),
                }
            }
            LoadFileList { name, quiet } => self.open_file_list(side, &name, quiet, crate::win::instance::TabOpen::Current),
            ZipFromList(spec) => self.zip_from_list(side, &spec),
            SelectBySpec(spec) => {
                let include_dirs = self.cfg.num_plus_selects_dirs;
                self.select_by_filter(&spec, true, include_dirs);
            }
            SelectBySpecOnPanels { spec, flags } => {
                self.select_on_panels(ctx, &spec, &flags);
            }
            OpenNamedColumnSet { name, panels } => {
                let Some(index) = self.cfg.column_sets.iter().position(|set| set.name == name) else {
                    self.error(format!("No custom column set named {name}"));
                    return;
                };
                let target = match panels { 'L' => Side::Left, 'R' => Side::Right, 'T' => side.other(), _ => side };
                for target in [Side::Left, Side::Right].into_iter().filter(|&panel| panel == target || panels == 'B') {
                    let tab = self.tab_mut(target);
                    tab.view = ViewMode::Custom(index);
                    tab.follow_cursor = true;
                }
            }
            OpenButtonBar { name, kind, popup } => self.open_named_bar(&name, kind, popup),
            LoadSearchPreset(name) => {
                self.exec(ctx, Search);
                if self.search.as_ref().is_none_or(|search| !search.select_preset(&name, ctx)) {
                    self.error(format!("No saved search named {name}"));
                }
            }
            OpenLanguageFile(name) => {
                if name.is_empty() {
                    self.cfg.language = crate::language::Language::default();
                } else {
                    let path = PathBuf::from(&name);
                    let config_dir = self.cfg.file.parent().unwrap_or(Path::new("."));
                    let candidates = if path.is_absolute() { vec![path] } else {
                        let mut candidates = vec![config_dir.join("language").join(&path)];
                        if let Ok(exe) = std::env::current_exe() && let Some(base) = exe.parent() {
                            candidates.push(base.join("language").join(&path));
                        }
                        if let Some(programs) = std::env::var_os("ProgramFiles") {
                            candidates.push(PathBuf::from(programs).join("totalcmd").join("language").join(&path));
                        }
                        candidates
                    };
                    let selected = candidates.into_iter().find(|path| path.is_file());
                    match selected.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "Language file not found."))
                        .and_then(|path| crate::language::Language::read(&path))
                    {
                        Ok(language) => self.cfg.language = language,
                        Err(error) => { self.error(error.to_string()); return; }
                    }
                }
                self.save_config();
            }
            ConfigureBar(kind) => {
                let bar = self.bars[kind.index()].clone();
                self.dialog = Some(Dialog::BarEditor(Box::new(crate::bar_ui::BarEditor::new(kind, bar, None))));
            }
            EditBarButton(kind, i) => {
                let bar = self.bars[kind.index()].clone();
                self.dialog = Some(Dialog::BarEditor(Box::new(crate::bar_ui::BarEditor::new(kind, bar, Some(i)))));
            }
            DeleteBarButton(kind, i) => {
                let mut bar = self.bars[kind.index()].clone();
                if i < bar.buttons.len() {
                    bar.buttons.remove(i);
                    self.set_bar(kind, bar);
                }
            }
            CopyBarButton { kind, index, cut } => {
                let owner = self.hwnd;
                self.copy_bar_button(kind, index, cut, |text| win::set_clipboard_text(owner, text));
            }
            PasteBarButton { kind, after, button } => self.paste_bar_button(kind, after, *button),
            ToggleBar(kind) => {
                let flag = match kind {
                    crate::buttonbar::BarKind::Main => &mut self.cfg.show_toolbar,
                    crate::buttonbar::BarKind::Vertical => &mut self.cfg.show_middle_bar,
                };
                *flag = !*flag;
                self.save_config();
            }
            SyncChangeDir | SetSyncChangeDir(_) => {
                let enabled = match cmd { SetSyncChangeDir(enabled) => enabled, _ => !self.sync_change_dir };
                if enabled && [Side::Left, Side::Right].into_iter().any(|side| {
                    !crate::sync_navigation::supported(&self.tab(side).loc)
                }) {
                    self.error("Synchronized navigation requires folders on a disk, network share, archive or server.");
                    return;
                }
                self.sync_change_dir = enabled;
                self.sync_generation = self.sync_generation.wrapping_add(1);
                self.sync_paused_at = None;
                self.sync_last_missing = None;
            }
            ToggleFileColors | SetFileColors(_) => {
                self.cfg.file_colors_enabled = match cmd { SetFileColors(enabled) => enabled, _ => !self.cfg.file_colors_enabled };
                self.save_config();
            }
            ToggleStackedPanels | SetStackedPanels(_) => {
                self.cfg.stacked_panels = if let SetStackedPanels(enabled) = cmd { enabled } else { !self.cfg.stacked_panels };
                self.save_config();
            }
            SetPanelSplit(percent) => {
                let divider = if self.cfg.stacked_panels { &mut self.cfg.stacked_divider } else { &mut self.cfg.divider };
                *divider = f32::from(percent) / 100.0;
                self.save_config();
            }
            SplitFromSource { percent, relative } => {
                let left = if self.cfg.stacked_panels { self.cfg.stacked_divider } else { self.cfg.divider };
                let current = if side == Side::Left { left } else { 1.0 - left };
                let source = if relative {
                    ((current * 100.0).round() as i32 + percent).clamp(0, 100)
                } else {
                    percent.clamp(0, 100)
                };
                let left = if side == Side::Left { source } else { 100 - source };
                self.exec(ctx, SetPanelSplit(left as u8));
            }
            ReloadIcons { bars_only } => {
                if bars_only { self.bar_icons.clear(); }
                self.icons = IconCache::new(ctx.clone());
            }
            MenuOpen(i) => {
                let i = i % self.menu_count();
                self.menu_focus = Some(i);
                self.open_main_menu(i);
            }
            CustomMenuBranch(index, route) => self.open_custom_menu(index, route),
            FtpConnect => self.dialog = Some(Dialog::Sites { sel: 0 }),
            FtpNew => self.dialog = Some(Dialog::QuickConnect { text: self.cfg.ftp_history.first().cloned().unwrap_or_default(), error: None, init: true }),
            FtpDisconnect => {
                if let Some((side, connection)) = self.wfx_connection()
                    && let Location::Wfx { module, .. } = self.tab(side).loc.clone() {
                    self.wfx_action(side, &module, move |session| {
                        session.disconnect(&connection)?;
                        Ok(crate::plugins::filesystem::Execution::Disconnected(connection))
                    });
                } else {
                    self.disconnect(side);
                }
            }
            FtpHiddenFiles | FtpAbort | FtpResumeDownload | FtpSelectTransferMode | FtpAddToList => {
                self.ftp_panel_command(cmd);
            }
            FtpDownloadList => {
                let Some(base) = self.atab().loc.fs_path().or_else(|| self.tab(side.other()).loc.fs_path()) else {
                    self.error("Open a local destination folder before importing a download list.");
                    return;
                };
                let base = base.to_owned();
                if let Some(list) = self.pick_profile_file(base.join("download-list.txt"), false) {
                    self.queue_ftp_download_list(list, base);
                }
            }
            HistoryGoto(pos) => {
                let delta = pos as isize - self.atab().hist_pos as isize;
                if delta != 0 {
                    self.history_step(side, delta);
                }
            }
            FrequentFolder(path) => self.go(side, Location::fs(path), None),
        }
    }

    pub(crate) fn create_parameterized_shortcuts(&mut self, sources: Vec<PathBuf>, target: &str,
        overwrite: Option<crate::ops::OverwriteMode>,
    ) {
        let base = self.tab(self.active.other()).loc.fs_path().or_else(|| self.atab().loc.fs_path());
        match parse_target(target, base, sources.len(), Some(&self.zips.packers)) {
            Ok((Dest::Dir(dir), mask)) => {
                self.start_job_with_control(OpRequest { kind: OpKind::CreateShortcuts,
                    sources: sources.into_iter().map(Source::Fs).collect(), dest: Some(Dest::Dir(dir)), mask },
                    None, crate::ops::TransferBehavior { overwrite, ..Default::default() });
            }
            Err(error) => self.error(error),
            _ => self.error("Choose a Windows destination folder."),
        }
    }

    fn load_content_fields(&mut self, ctx: &egui::Context, include: impl Fn(usize, &vfs::FileEntry) -> bool) {
        let panel = &self.panels[self.active.index()];
        let tab = panel.tab();
        let ViewMode::Custom(index) = tab.view else { return; };
        let Some(set) = self.cfg.column_sets.get(index) else { return; };
        let fields = set.content_fields();
        if fields.is_empty() { return; }
        let files = tab.entries.iter().enumerate().filter_map(|(index, entry)| {
            if entry.is_parent || !include(index, entry) { return None; }
            Some((tab.loc.child_path(entry)?, entry))
        });
        self.content_cache.load_on_demand(ctx, &self.cfg.plugins, &fields, files);
    }

    fn ftp_panel_command(&mut self, command: Cmd) {
        let Some((connection, _)) = self.atab().loc.remote().filter(|(conn, _)| conn.params.protocol.is_ftp()) else {
            self.error("Open an FTP or FTPS connection first.");
            return;
        };
        let connection = connection.clone();
        match command {
            Cmd::FtpHiddenFiles => {
                let enabled = !connection.show_hidden(self.cfg.show_hidden);
                connection.set_ftp_hidden(enabled);
                self.refresh(self.active);
                self.toast(if enabled { "Showing hidden FTP files." } else { "Using the standard FTP listing." });
            }
            Cmd::FtpAbort => {
                if let Some(cancel) = self.ftp_commands.get(&connection.id) { cancel.cancel(); }
                for job in &self.jobs {
                    if job.ftp_connections.contains(&connection.id) { job.cancel(); }
                }
            }
            Cmd::FtpSelectTransferMode => self.dialog = Some(Dialog::FtpTransferMode(connection)),
            Cmd::FtpResumeDownload => {
                let Some(target) = self.tab(self.active.other()).loc.fs_path().map(Path::to_owned) else {
                    self.error("Open the folder containing the partial downloads in the other panel.");
                    return;
                };
                let sources = self.sources(self.active);
                if sources.is_empty() || sources.iter().any(|source| !matches!(source,
                    Source::Remote { conn, is_dir: false, is_link: false, .. } if conn.id == connection.id))
                {
                    self.error("Select downloadable files from the active FTP connection.");
                    return;
                }
                self.start_job_with_control(OpRequest { kind: OpKind::Copy, sources, dest: Some(Dest::Dir(target)), mask: "*.*".into() },
                    None, crate::ops::TransferBehavior { resume_download: true, ..Default::default() });
            }
            Cmd::FtpAddToList => {
                let sources = self.sources(self.active);
                let urls: Result<Vec<_>, _> = sources.iter().map(|source| match source {
                    Source::Remote { conn, path, .. } if conn.id == connection.id => crate::remote::download_list::item_url(conn, path),
                    _ => Err("Select files or folders from the active FTP connection.".into()),
                }).collect();
                match urls {
                    Ok(urls) if !urls.is_empty() => {
                        let base = self.tab(self.active.other()).loc.fs_path().unwrap_or_else(|| Path::new("."));
                        self.dialog = Some(Dialog::input(InputKind::FtpAddToList(urls), "Download list", base.join("download-list.txt")
                            .to_string_lossy().into_owned(), vec![]));
                    }
                    Ok(_) => self.error("Select files or folders from the active FTP connection."),
                    Err(error) => self.error(error),
                }
            }
            _ => unreachable!("FTP panel command"),
        }
    }

    pub(crate) fn select_on_panels(&mut self, ctx: &egui::Context, spec: &str, flags: &str) -> bool {
        let selected = !flags.contains('U');
        let folders_only = flags.contains('D');
        let include_folders = folders_only || flags.contains('B') || self.cfg.num_plus_selects_dirs
            || flags.contains('S') && ctx.input(|input| input.modifiers.shift);
        let side = self.active;
        let target = match flags.chars().find(|flag| matches!(flag, 'L' | 'R' | 'T')) {
            Some('L') => Side::Left,
            Some('R') => Side::Right,
            Some('T') => side.other(),
            _ => side,
        };
        let filter = match crate::search::EntryFilter::parse(spec, &self.cfg.search_presets, &self.cfg.plugins) {
            Ok(filter) => filter,
            Err(error) => { self.error(error); return false; }
        };
        let reads_contents = filter.reads_contents() && (!folders_only || filter.requires_path());
        if reads_contents {
            self.active = target;
            let accepted = self.select_matching_entries(filter, selected, include_folders, folders_only);
            self.active = side;
            return accepted;
        }
        self.selection_cancel.store(true, Ordering::Relaxed);
        let cancel = AtomicBool::new(false);
        let (_, matched) = self.tab_mut(target).entries.mark(|item| {
            ((include_folders || !item.is_dir) && (!folders_only || item.is_dir)
                && filter.matches(item, None, &cancel, None).unwrap_or(false)).then_some(selected)
        });
        !selected || matched
    }

    pub(crate) fn select_by_filter(&mut self, spec: &str, select: bool, include_dirs: bool) -> bool {
        self.select_group_by_filter(spec, select, (!include_dirs).then_some(false))
    }

    pub(crate) fn select_group_by_filter(&mut self, spec: &str, select: bool, folders: Option<bool>) -> bool {
        use std::sync::atomic::Ordering;
        self.selection_cancel.store(true, Ordering::Relaxed);
        if !spec.trim_start().starts_with(['<', '>']) {
            let (changed, matched) = self.atab_mut().select_mask(spec, select, folders);
            self.toast(format!("{} {changed} item(s)", if select { "Selected" } else { "Unselected" }));
            return !select || matched;
        }
        let filter = match crate::search::EntryFilter::parse(spec, &self.cfg.search_presets, &self.cfg.plugins) {
            Ok(filter) => filter,
            Err(error) => {
                self.error(error);
                return false;
            }
        };
        self.select_matching_entries(filter, select, folders != Some(false), folders == Some(true))
    }

    /// Returns whether a chain can continue or wait for the pending selection.
    fn select_matching_entries(&mut self, filter: crate::search::EntryFilter, select: bool, include_dirs: bool, folders_only: bool) -> bool {
        use std::sync::atomic::Ordering;
        self.selection_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let tab = self.atab();
        if !filter.reads_contents() {
            let (changed, matched) = self.atab_mut().entries.mark(|entry| {
                ((include_dirs || !entry.is_dir) && (!folders_only || entry.is_dir)
                    && filter.matches(entry, None, &cancel, None).unwrap_or(false)).then_some(select)
            });
            self.toast(format!("{} {changed} item(s)", if select { "Selected" } else { "Unselected" }));
            return !select || matched;
        }
        let loc = tab.loc.clone();
        let origin = if let Location::Results { origin: Some(origin), .. } = &loc { origin } else { &loc };
        let wfx = if let Location::Wfx { module, dir, .. } = origin {
            let Some(plugin) = self.cfg.plugins.iter().find(|plugin| plugin.path == **module
                && plugin.kind == crate::plugins::Kind::FileSystem && plugin.enabled).cloned() else {
                self.error("The WFX plugin is disabled or removed.");
                return false;
            };
            Some((plugin, dir.clone(), self.wfx_context()))
        } else {
            None
        };
        if wfx.is_none() && loc.fs_path().is_none() && !matches!(loc, Location::Results { origin: None, .. }) {
            self.error("Content selection requires a file system or WFX panel.");
            return false;
        }
        let tab_id = tab.id;
        let loaded_at = tab.loaded_at;
        let generation = tab.listing_generation;
        let candidates: Vec<_> = tab.entries.iter().filter(|e| !e.is_parent
            && (!folders_only || e.is_dir) && (!e.is_dir || include_dirs && filter.requires_path())).cloned().collect();
        self.selection_cancel = cancel.clone();
        self.selection_result = None;
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        std::thread::spawn(move || {
            let stop = cancel.clone();
            let scan = move |wfx: Option<(&crate::plugins::filesystem::Session, &str)>| {
                let content = filter.content_matcher()?;
                let mut rows = HashSet::new();
                let mut failures = 0;
                for entry in candidates {
                    if stop.load(Ordering::Relaxed) { return Err(std::io::ErrorKind::Interrupted.into()); }
                    let result = if let Some((session, dir)) = wfx {
                        let remote = if matches!(loc, Location::Results { .. }) {
                            entry.full_path.as_deref().and_then(Path::to_str).map(str::to_owned)
                        } else {
                            Some(format!("{dir}{}", entry.name))
                        };
                        remote.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
                            .and_then(|remote| filter.matches_wfx(session, &remote, &entry, &stop, &content))
                    } else {
                        filter.matches(&entry, loc.child_path(&entry).as_deref(), &stop, Some(&content))
                    };
                    match result {
                        Ok(true) => { rows.insert((entry.name, entry.full_path)); }
                        Ok(false) => {}
                        Err(_) => failures += 1,
                    }
                }
                Ok((rows, failures))
            };
            let finished = match wfx {
                Some((plugin, dir, (runtime, config, prompt))) => runtime.run_cancellable(
                    plugin, config, Some(prompt), Some(cancel.clone()), move |session| scan(Some((session, &dir))),
                ),
                None => scan(None),
            };
            let (rows, failures) = finished.unwrap_or_else(|_| (HashSet::new(), 1));
            let _ = tx.send(BgMsg::FilteredSelection { tab_id, loaded_at, generation, request: cancel, rows, select, failures });
            ctx.request_repaint();
        });
        true
    }

    fn page_step(&self) -> isize {
        let tab = self.atab();
        let rows = tab.page_rows.max(1) as isize;
        match tab.view {
            ViewMode::Brief | ViewMode::Thumbs => rows * tab.grid_cols.max(1) as isize,
            ViewMode::Full | ViewMode::Custom(_) | ViewMode::Tree | ViewMode::Comments => (rows - 1).max(1),
        }
    }

    // ---- dialogs that prepare operations ------------------------------------------------

    fn transfer_options(&mut self, moving: bool, switches: crate::buttonbar::TransferSwitches) {
        self.transfer_dialog(moving, false);
        if matches!(self.dialog, Some(Dialog::Confirm { action: ConfirmAction::WfxTransfer(..), .. })) {
            let Some(Dialog::Confirm { action: ConfirmAction::WfxTransfer(transfer, _), .. }) = self.dialog.take() else { unreachable!() };
            if let Err(error) = self.wfx_transfer_options(transfer, switches) { self.error(error); }
            return;
        }
        let Some(Dialog::Transfer { mut target, label, sources, src_dir, mut verify, mut extra, init, .. }) = self.dialog.take() else {
            self.error("These transfer options require a supported file or folder selection.");
            return;
        };
        if let Some(path) = switches.target {
            target = vfs::expand_env(&path);
            if !target.contains("://") {
                target = target.replace('/', "\\");
                if target.ends_with('\\') { target.push_str("*.*"); }
            }
        }
        if let Some(filter) = switches.filter { extra.filter = filter; }
        if let Some(relative) = switches.relative { extra.keep_relative = relative; }
        extra.behavior.overwrite = switches.overwrite;
        extra.behavior.skip_unreadable = switches.skip_unreadable;
        extra.behavior.overwrite_protected = switches.overwrite_protected;
        if switches.all_target_folders {
            if moving {
                self.error("Copying to selected folders is available only for Copy.");
                return;
            }
            match self.selected_transfer_targets(self.active.other()) {
                Ok(targets) => {
                    let mask = target.trim_matches('"').rsplit(['\\', '/']).next().unwrap_or_default();
                    target = if mask.is_empty() { "*.*".into() } else { mask.into() };
                    extra.selected_targets = Some(targets);
                }
                Err(error) => { self.error(error); return; }
            }
        }
        if let Some(permissions) = switches.permissions {
            if permissions && (moving || !sources.iter().all(|source| matches!(source, Source::Fs(_)))) {
                self.error("Copying NTFS permissions requires file-system sources in a copy operation.");
                return;
            }
            extra.copy_ntfs_permissions = permissions;
        }
        if let Some(mode) = switches.background {
            extra.enqueue = mode == 2;
            extra.background = Some(mode != 0);
        }
        if let Some(enabled) = switches.verify {
            let file_system_target = extra.selected_targets.as_ref().map_or_else(
                || matches!(parse_target(&target, src_dir.as_deref(), sources.len(), Some(&self.zips.packers)), Ok((Dest::Dir(_), _))),
                |targets| targets.iter().all(|target| matches!(target, Dest::Dir(_))),
            );
            if enabled && (!sources.iter().all(|source| matches!(source, Source::Fs(_))) || !file_system_target)
            {
                self.error("Verification requires local file-system sources and destination.");
                return;
            }
            verify = enabled;
        }
        if switches.go {
            self.start_transfer(moving, sources, &target, src_dir, verify, extra);
        } else {
            self.dialog = Some(Dialog::Transfer { mv: moving, sources, label, target, src_dir, verify, extra, init });
        }
    }

    fn wfx_transfer_options(
        &mut self, mut transfer: crate::plugins::filesystem::Transfer, switches: crate::buttonbar::TransferSwitches,
    ) -> Result<(), String> {
        if switches.permissions == Some(true) {
            return Err("NTFS access rules require local file-system endpoints.".into());
        }
        if switches.filter.as_deref().is_some_and(|filter| filter.trim_start().starts_with('>')) {
            return Err("Use a file mask for WFX transfers. Saved search filters are unavailable.".into());
        }
        let mut options = crate::plugins::filesystem::TransferOptions {
            overwrite: Some(switches.overwrite.unwrap_or_default()),
            overwrite_protected: switches.overwrite_protected || !self.cfg.confirm_protected_overwrite,
            skip_unreadable: switches.skip_unreadable,
            verify: switches.verify.unwrap_or_default(),
            filter: switches.filter.as_deref().map(crate::mask::MaskSet::parse),
            background: if switches.all_target_folders { Some(2) } else { switches.background },
            selected_targets: switches.all_target_folders,
            relative: switches.relative.unwrap_or(false) && self.atab().branch,
            ..Default::default()
        };
        if switches.all_target_folders {
            if transfer.moving { return Err("Copying to selected folders is available only for Copy.".into()); }
            let mut locations = self.selected_folder_locations(self.active.other())?.into_iter();
            transfer.target = locations.next().ok_or("Select one or more folders in the target panel.")?;
            options.additional_targets = locations.collect();
            if let Some(target) = switches.target {
                options.mask = target.rsplit(['\\', '/']).next().filter(|mask| !mask.is_empty()).map(str::to_owned);
            }
        } else if let Some(target) = switches.target {
            let target = vfs::expand_env(&target).replace('/', "\\");
            if let Location::Wfx { .. } = transfer.target {
                let (base, mask) = target.rsplit_once('\\').ok_or("Enter an absolute WFX path.")?;
                let base = format!("{base}\\");
                transfer.target = crate::plugins::filesystem::execution_target(&transfer.target, &base)
                    .ok_or("Enter a valid WFX destination.")?;
                if !mask.is_empty() { options.mask = Some(mask.into()); }
            } else {
                let (dest, mask) = parse_target(&target, transfer.source.fs_path(), transfer.entries.len(), Some(&self.zips.packers))?;
                let Dest::Dir(path) = dest else { return Err("Choose a local folder or another folder in the same WFX plugin.".into()); };
                transfer.target = Location::fs(path);
                options.mask = Some(mask);
            }
        }
        if options.mask.as_ref().is_some_and(|mask| !vfs::valid_file_name(&mask.replace(['*', '?'], "_"))) {
            return Err("Enter a valid destination file name or mask.".into());
        }
        let module = transfer.module().ok_or("Choose a local folder or another folder in the same WFX plugin.")?;
        if options.additional_targets.iter().any(|target| match target {
            Location::Wfx { module: target_module, .. } => target_module != &module,
            location => location.fs_path().is_none() || transfer.source.fs_path().is_some(),
        }) {
            return Err("Choose folders supported by the same WFX plugin.".into());
        }
        transfer.options = options;
        let background = switches.background.is_some_and(|mode| mode != 0) || switches.all_target_folders;
        if switches.go {
            self.wfx_transfer(transfer, background);
        } else {
            let verb = if transfer.moving { "Move" } else { "Copy" };
            let text = if switches.all_target_folders {
                format!("{verb} {} item(s) to {} selected folders?", transfer.entries.len(), transfer.options.additional_targets.len() + 1)
            } else {
                format!("{verb} {} item(s) to {}?", transfer.entries.len(), transfer.target.display())
            };
            self.dialog = Some(Dialog::Confirm { title: verb.into(), text, action: ConfirmAction::WfxTransfer(transfer, background) });
        }
        Ok(())
    }

    fn selected_transfer_targets(&self, side: Side) -> Result<Vec<Dest>, String> {
        let mut targets = Vec::new();
        for location in self.selected_folder_locations(side)? {
            let target = if let Some(path) = location.fs_path() {
                Dest::Dir(path.canonicalize().map_err(|error| format!("{}: {error}", path.display()))?)
            } else if let Some((conn, dir)) = location.remote() {
                Dest::Remote { conn: conn.clone(), dir: dir.into() }
            } else {
                return Err(format!("Cannot copy to the selected folder: {}", location.display()));
            };
            targets.push(target);
        }
        Ok(targets)
    }

    fn selected_folder_locations(&self, side: Side) -> Result<Vec<Location>, String> {
        let tab = self.tab(side);
        let mut targets = Vec::new();
        let mut local_paths = HashSet::new();
        for entry in tab.entries.iter().filter(|entry| entry.selected.get() && !entry.is_parent) {
            let location = if entry.is_dir {
                tab.loc.entry_dir(entry)
            } else if entry.ext().eq_ignore_ascii_case("lnk") {
                let path = tab.loc.child_path(entry).ok_or("The selected shortcut is not accessible in Windows.")?;
                let path = win::shortcut_path(&path).map_err(|error| format!("{}: {error}", entry.name))?;
                if path.as_os_str().is_empty() || !path.is_absolute() {
                    return Err(format!("The selected shortcut does not point to a folder: {}", entry.name));
                }
                Some(Location::fs(path))
            } else if tab.branch || matches!(tab.loc, Location::Results { origin: None, .. }) {
                tab.loc.child_path(entry).and_then(|path| path.parent().map(Location::fs))
            } else {
                continue;
            };
            let Some(location) = location else { return Err(format!("Cannot use {} as a copy destination.", entry.name)); };
            let target = if let Some(path) = location.fs_path() {
                let canonical = path.canonicalize().map_err(|error| format!("{}: {error}", path.display()))?;
                if !canonical.is_dir() {
                    return Err(format!("The selected copy destination is not a folder: {}", path.display()));
                }
                if !local_paths.insert(canonical.to_string_lossy().to_lowercase()) { continue; }
                Location::fs(canonical)
            } else {
                location
            };
            if !targets.contains(&target) { targets.push(target); }
        }
        if targets.is_empty() { return Err("Select one or more folders in the target panel.".into()); }
        Ok(targets)
    }

    fn transfer_dialog(&mut self, mv: bool, same_dir: bool) {
        let side = self.active;
        if !same_dir && (matches!(self.tab(side).loc, Location::Wfx { .. }) || matches!(self.tab(side.other()).loc, Location::Wfx { .. })) {
            let source = self.tab(side);
            let transfer = crate::plugins::filesystem::Transfer {
                source: source.loc.clone(), target: self.tab(side.other()).loc.clone(), moving: mv,
                entries: source.targets().into_iter().map(|index| source.entries[index].clone()).collect(),
                ignore: self.ignored.clone(),
                options: Default::default(),
            };
            if transfer.entries.is_empty() { return; }
            if transfer.module().is_none() {
                self.error("Choose a local folder or another folder in the same WFX plugin.");
                return;
            }
            let within = matches!((&transfer.source, &transfer.target), (Location::Wfx { .. }, Location::Wfx { .. }));
            if !within && transfer.entries.iter().any(vfs::FileEntry::is_link) {
                self.error("Cannot transfer links between WFX and a local folder.");
                return;
            }
            let verb = if mv { "Move" } else { "Copy" };
            self.dialog = Some(Dialog::Confirm {
                title: verb.into(),
                text: format!("{verb} {} item(s) to {}?", transfer.entries.len(), transfer.target.display()),
                action: ConfirmAction::WfxTransfer(transfer,false),
            });
            return;
        }
        if same_dir && matches!(self.atab().loc, Location::Shell { .. }) {
            return;
        }
        let sources = self.sources(side);
        if sources.is_empty() {
            return;
        }
        let single = (sources.len() == 1).then(|| sources[0].name());
        let src_dir = self.atab().loc.host_dir();
        let target_base = if same_dir {
            self.atab().loc.transfer_path()
        } else {
            match &self.tab(side.other()).loc {
                Location::Results { .. } | Location::Network(_) => self.atab().loc.transfer_path(),
                Location::Shell { .. } | Location::Wfx { .. } => return,
                other => other.transfer_path(),
            }
        };
        let is_dir_single = sources.len() == 1
            && match &sources[0] {
                Source::Fs(p) => p.is_dir(),
                Source::Archive { is_dir, .. } | Source::Remote { is_dir, .. } => *is_dir,
            };
        let target = match &single {
            // An unqualified component inside an archive is treated as a directory.
            Some(_) if !same_dir && matches!(self.tab(side.other()).loc, Location::Archive { .. }) => format!("{target_base}*.*"),
            Some(name) if same_dir || !is_dir_single => format!("{target_base}{name}"),
            _ => format!("{target_base}*.*"),
        };
        let what = self.describe(side);
        let verb = if mv { "Rename/move" } else { "Copy" };
        let destination = if same_dir { side } else { side.other() };
        let verify_available = self.tab(destination).loc.fs_path().is_some() && sources.iter().all(|s| matches!(s, Source::Fs(_)));
        self.dialog = Some(Dialog::Transfer {
            mv,
            sources,
            label: format!("{verb} {what} to:"),
            target,
            src_dir,
            verify: self.cfg.verify_copy && verify_available,
            extra: crate::dialogs::TransferOptions {
                branch_base: self.atab().branch.then(|| self.atab().loc.host_dir()).flatten(),
                ..Default::default()
            },
            init: true,
        });
    }

    pub(crate) fn start_transfer(&mut self, mv: bool, sources: Vec<Source>, target: &str, src_dir: Option<PathBuf>, verify: bool, mut extra: crate::dialogs::TransferOptions) {
        let selected_targets = extra.selected_targets.take();
        let parsed = if let Some(targets) = selected_targets {
            let mut targets = targets.into_iter();
            let dest = targets.next().expect("selected transfer destination");
            extra.behavior.selected_target_folders = true;
            extra.behavior.additional_targets = targets.collect();
            extra.enqueue = true;
            let mask = target.trim();
            let mask = if mask.is_empty() { "*.*" } else { mask };
            if !vfs::valid_file_name(&mask.replace(['*', '?'], "_")) {
                self.error("Enter a file name or mask for the selected folders.");
                return;
            }
            Ok((dest, mask.into()))
        } else { match self.parse_remote_target(target, sources.len()) {
            Some(r) => r,
            None => parse_target(target, src_dir.as_deref(), sources.len(), Some(&self.zips.packers)),
        }};
        match parsed {
            Ok((dest, mask)) => {
                let all_local = sources.iter().all(|source| matches!(source, Source::Fs(_)));
                let all_remote = sources.iter().all(|source| matches!(source, Source::Remote { .. }));
                let all_local_targets = matches!(dest, Dest::Dir(_)) && extra.behavior.additional_targets.iter().all(|target| matches!(target, Dest::Dir(_)));
                if extra.copy_ntfs_permissions && (mv || !all_local || !all_local_targets) {
                    self.error("Copying NTFS permissions requires a file-system source and destination.");
                    return;
                }
                let ignored = !self.ignored.is_empty() && ((matches!(dest, Dest::Dir(_)) && (all_local || all_remote))
                    || matches!(dest, Dest::Remote { .. }) && (all_local || all_remote)
                    || matches!(dest, Dest::Archive { .. }) && all_local);
                let kind = if !extra.filter.trim().is_empty() || extra.keep_relative || ignored {
                    if let Err(error) = crate::search::EntryFilter::for_transfer(&extra.filter, &self.cfg.search_presets, &self.cfg.plugins) {
                        self.error(error);
                        return;
                    }
                    let preset = extra.filter.trim().strip_prefix('>').and_then(|name| {
                        self.cfg.search_presets.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim())).cloned()
                    });
                    let rules = Box::new(crate::ops::TransferRules {
                            spec: extra.filter,
                            preset,
                            plugins: self.cfg.plugins.clone(),
                            relative_to: extra.branch_base.filter(|_| extra.keep_relative),
                            ignored: self.ignored.clone(),
                    });
                    if extra.copy_ntfs_permissions {
                        OpKind::CopyWithPermissions { verify, rules: Some(rules) }
                    } else {
                        OpKind::FilteredTransfer { moving: mv, verify, rules }
                    }
                } else if extra.copy_ntfs_permissions {
                    OpKind::CopyWithPermissions { verify, rules: None }
                } else if verify {
                    OpKind::VerifiedTransfer { moving: mv }
                } else if mv {
                    OpKind::Move
                } else {
                    OpKind::Copy
                };
                let request = OpRequest { kind, sources, dest: Some(dest), mask };
                if extra.enqueue {
                    self.transfer_queue.enqueue_with_behavior(request, extra.behavior);
                    self.transfer_queue.visible = true;
                    self.ctx_clone().request_repaint();
                } else {
                    let id = self.start_job_with_control(request, None, extra.behavior);
                    if let Some(background) = extra.background && let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
                        job.background = background;
                    }
                }
            }
            Err(e) => self.error(e),
        }
    }

    /// A target like `sftp://me@host/dir/` names a directory on a server that
    /// is open in a panel. `None` when the text isn't a URL.
    fn parse_remote_target(&self, text: &str, n_sources: usize) -> Option<Result<(Dest, String), String>> {
        let t = text.trim().trim_matches('"');
        let (scheme, _) = t.split_once("://")?;
        if scheme.contains(['\\', '/']) {
            return None;
        }
        let conns = self.panels.iter().flat_map(|p| p.tabs.iter()).filter_map(|tab| tab.loc.remote().map(|(c, _)| c.clone()));
        let mut best: Option<(Arc<crate::remote::Connection>, usize)> = None;
        for c in conns {
            let prefix = c.url_prefix();
            let matches = t.len() >= prefix.len() && t[..prefix.len()].eq_ignore_ascii_case(&prefix) && t[prefix.len()..].chars().next().is_none_or(|ch| ch == '/');
            if matches && best.as_ref().is_none_or(|(_, n)| prefix.len() > *n) {
                best = Some((c, prefix.len()));
            }
        }
        let Some((conn, n)) = best else {
            return Some(Err(format!("Not connected to {t}.\n\nConnect first (Ctrl+F or Ctrl+N), then copy into that panel.")));
        };
        let rest = &t[n..];
        let path = crate::remote::normalize(rest, "/");
        if rest.is_empty() || rest.ends_with('/') {
            return Some(Ok((Dest::Remote { conn, dir: path }, "*.*".into())));
        }
        let (dir, last) = crate::remote::split(&path).unwrap_or(("/".into(), String::new()));
        if crate::mask::has_wildcards(&last) || n_sources == 1 {
            Some(Ok((Dest::Remote { conn, dir }, last)))
        } else {
            Some(Ok((Dest::Remote { conn, dir: path }, "*.*".into())))
        }
    }

    fn start_rename(&mut self) {
        self.rename_current(true);
    }

    pub(crate) fn start_mouse_rename(&mut self) {
        self.rename_current(false);
    }

    fn rename_current(&mut self, allow_dialog: bool) {
        let tab = self.atab();
        if (tab.loc.fs_path().is_none() && !matches!(tab.loc, Location::Remote { .. } | Location::Wfx { .. }))
            || tab.entries.iter().filter(|e| e.selected.get()).nth(1).is_some()
        {
            if allow_dialog {
                self.transfer_dialog(true, true);
            }
            return;
        }
        self.start_inline_rename(tab.cursor);
    }

    fn start_inline_rename(&mut self, index: usize) {
        let side = self.active;
        let tab = self.tab(side);
        if tab.loc.fs_path().is_none() && tab.loc.remote().is_none() && !matches!(tab.loc, Location::Wfx { .. }) { return; }
        let Some(entry) = tab.entries.get(index).filter(|entry| !entry.is_parent && entry.full_path.is_none()) else { return };
        self.rename = Some(InlineRename {
            side, tab_id: tab.id, location: tab.loc.clone(), is_dir: entry.is_dir,
            original: entry.name.clone(), text: entry.name.clone(), init: true,
        });
        self.tab_mut(side).set_cursor(index);
    }

    pub fn finish_rename(&mut self, accept: bool) {
        let Some(r) = self.rename.take() else { return };
        if !accept || r.text == r.original || r.text.trim().is_empty() {
            return;
        }
        let tab = self.tab(r.side);
        if tab.id != r.tab_id || tab.loc != r.location { return; }
        if let Location::Wfx { module, dir, .. } = r.location {
            let name = r.text.trim();
            if matches!(name, "." | "..") || name.contains(['\\', '/', '\r', '\n', '\0']) {
                self.error("Enter a single file or folder name.");
                return;
            }
            let Some(entry) = tab.entries.iter().find(|entry| entry.name == r.original).cloned() else { return };
            let (source, target) = (format!("{dir}{}", r.original), format!("{dir}{name}"));
            self.wfx_action(r.side, &module, move |session| {
                session.rename(&source, &target, &entry, true)?;
                Ok(crate::plugins::filesystem::Execution::Refresh)
            });
            return;
        }
        if let Some((_, dir)) = r.location.remote() {
            let new = r.text.trim().to_string();
            if new.contains(['/', '\r', '\n', '\0']) || matches!(new.as_str(), "." | "..") {
                self.error("Enter a single file or folder name.");
                return;
            }
            if self.tab(r.side).entries.iter().any(|e| e.name == new) {
                self.error(format!("\"{new}\" already exists."));
                return;
            }
            let (from, to) = (crate::remote::join(dir, &r.original), crate::remote::join(dir, &new));
            self.remote_op(r.side, Some(new), move |fs| fs.rename(&from, &to));
            return;
        }
        let Some(dir) = r.location.fs_path() else { return };
        if !vfs::valid_file_name(&r.text) {
            self.error("Enter a single valid file or folder name.");
            return;
        }
        let from = vfs::exact_path(dir.join(&r.original));
        let to = dir.join(&r.text);
        if to.exists() && !r.original.eq_ignore_ascii_case(&r.text) {
            self.error(format!("\"{}\" already exists.", r.text));
            return;
        }
        self.rename_local(r.side, from, to, false);
    }

    fn delete_dialog(&mut self, permanent: bool) {
        let side = self.active;
        let tab = self.tab(side);
        if let Location::Wfx { module, dir, .. } = &tab.loc {
            let entries: Vec<_> = tab.targets().into_iter().map(|index| tab.entries[index].clone()).collect();
            if entries.is_empty() { return; }
            self.dialog = Some(Dialog::Confirm {
                title: "Delete".into(),
                text: format!("Permanently delete {} item(s), including subfolders and their contents, from {}?", entries.len(), tab.loc.display()),
                action: ConfirmAction::WfxDelete { side, module: module.clone(), dir: dir.clone(), entries },
            });
            return;
        }
        let sources = self.sources(side);
        if sources.is_empty() {
            return;
        }
        if sources.iter().any(|s| matches!(s, Source::Remote { .. })) {
            // Servers have no recycle bin.
            let req = OpRequest { kind: OpKind::Delete { recycle: false }, sources, dest: None, mask: String::new() };
            if !self.cfg.confirm_delete {
                self.delete_confirmed(req.sources, false);
                return;
            }
            let what = self.describe(side);
            let server = self.atab().loc.remote().map(|(c, _)| c.url_prefix()).unwrap_or_default();
            self.dialog = Some(Dialog::Confirm {
                title: "Delete".into(),
                text: format!("Do you really want to delete {what} from {server}?\n\nFiles on a server cannot be restored."),
                action: ConfirmAction::Delete(req.sources, false),
            });
            return;
        }
        let what = self.describe(side);
        self.confirm_delete(sources, what, permanent);
    }

    /// Asks (when configured) and deletes local or archive items; `what`
    /// names them in the question.
    fn confirm_delete(&mut self, sources: Vec<Source>, what: String, permanent: bool) {
        if self.cfg.use_recycle_bin && !permanent
            && sources.iter().any(|s| matches!(s, Source::Fs(p) if vfs::needs_exact_path(p)))
        {
            self.error(vfs::NO_RECYCLE_EXACT);
            return;
        }
        let in_archive = sources.iter().any(|s| matches!(s, Source::Archive { .. }));
        // Network shares have no recycle bin: Windows would delete permanently.
        let network = sources.iter().any(|s| match s {
            Source::Fs(p) => {
                let text = vfs::display_path(p);
                let letter = text.chars().next().filter(|_| text.as_bytes().get(1) == Some(&b':')).map(|c| c.to_ascii_uppercase());
                text.starts_with("\\\\") || letter.is_some_and(|l| self.drives.iter().any(|d| d.letter == l && d.kind == win::DriveKind::Network))
            }
            Source::Archive { .. } | Source::Remote { .. } => false,
        });
        let recycle = self.cfg.use_recycle_bin && !permanent && !in_archive && !network;
        if !self.cfg.confirm_delete && !(network && self.cfg.use_recycle_bin && !permanent) {
            self.delete_confirmed(sources, recycle);
            return;
        }
        let text = if recycle {
            format!("Do you really want to delete {what}?")
        } else if network && !permanent && self.cfg.use_recycle_bin {
            format!("Network drives have no recycle bin.\n\nDo you really want to PERMANENTLY delete {what}?")
        } else {
            format!("Do you really want to PERMANENTLY delete {what}?")
        };
        let title = if recycle { "Move to the recycle bin" } else { "Permanently delete" };
        self.dialog = Some(Dialog::Confirm { title: title.into(), text, action: ConfirmAction::Delete(sources, recycle) });
    }

    pub(crate) fn delete_confirmed(&mut self, sources: Vec<Source>, recycle: bool) {
        if !recycle && !self.ignored.is_empty() && sources.iter().any(|source| match source {
            Source::Fs(path) => path.is_dir(),
            Source::Remote { is_dir, is_link, .. } => *is_dir && !is_link,
            Source::Archive { .. } => false,
        }) {
            self.dialog = Some(Dialog::check_ignored_delete(&self.ctx_clone(), sources, self.ignored.clone()));
        } else {
            self.start_job(OpRequest { kind: OpKind::Delete { recycle }, sources, dest: None, mask: String::new() });
        }
    }

    fn pack_dialog(&mut self, moving: bool) {
        let side = self.active;
        let sources: Vec<Source> = self.sources(side).into_iter().filter(|s| matches!(s, Source::Fs(_))).collect();
        let Some(Source::Fs(first)) = sources.first() else { return };
        let Some(src_dir) = self.atab().loc.host_dir().or_else(|| first.parent().map(Path::to_path_buf)) else { return };
        let base = self.tab(side.other()).loc.fs_path().unwrap_or(&src_dir);
        let name = if sources.len() == 1 {
            let n = sources[0].name();
            let stem = if first.is_dir() { n } else { crate::format::split_ext(&n, false).0.to_string() };
            format!("{stem}.zip")
        } else {
            format!("{}.zip", self.atab().loc.caption())
        };
        self.dialog = Some(Dialog::Pack {
            label: format!("Pack {} to archive:", self.describe(side)),
            sources,
            target: base.join(name).to_string_lossy().into_owned(),
            src_dir,
            move_files: moving,
            settings: crate::archive::PackSettings {
                external: self.cfg.external_packers.prefer_external_zip,
                ..Default::default()
            },
            init: true,
        });
    }

    fn unlock_archive_dialog(&mut self) {
        use crate::archive::{Format, format_of};
        let side = self.active;
        let (path, inner) = match &self.atab().loc {
            Location::Archive { archive, inner } => (archive.clone(), inner.clone()),
            _ => match self.source_at(side, self.atab().cursor) {
                Some(Source::Fs(path)) if path.is_file() => (path, String::new()),
                _ => return,
            },
        };
        if !matches!(format_of(&path.to_string_lossy()), Some(Format::Zip | Format::SevenZ | Format::Rar)) {
            self.toast("Password entry is available for ZIP, 7z and RAR archives.");
            return;
        }
        self.dialog = Some(Dialog::ArchivePassword {
            side, path, inner, password: Default::default(), error: None, init: true,
            cancel: Arc::new(AtomicBool::new(false)), result: None,
        });
    }

    fn unpack_dialog(&mut self) {
        let side = self.active;
        let tab = self.atab();
        let archives: Vec<PathBuf> = match &tab.loc {
            Location::Archive { archive, .. } => vec![archive.clone()],
            _ => self
                .sources(side)
                .into_iter()
                .filter_map(|s| if let Source::Fs(p) = s { Some(p) } else { None })
                .filter(|p| p.is_file())
                .collect(),
        };
        if archives.is_empty() {
            return;
        }
        let target = match self.tab(side.other()).loc.fs_path() {
            Some(p) => p.to_path_buf(),
            None => tab.loc.host_dir().unwrap_or_default(),
        };
        self.dialog = Some(Dialog::Unpack { archives, target: vfs::Location::fs(target).display(),
            mask: "*.*".into(), paths: true, overwrite: false, separate: false, code_page: None, init: true });
    }

    pub fn start_unpack(&mut self, archives: Vec<PathBuf>, target: &str, mask: String, separate: bool, paths: bool, overwrite: bool, code_page: Option<u32>) {
        let target = vfs::expand_env(target.trim());
        self.start_job(OpRequest {
            kind: OpKind::Unpack { separate, paths, overwrite, code_page },
            sources: archives.into_iter().map(Source::Fs).collect(),
            dest: (!target.is_empty()).then(|| Dest::Dir(PathBuf::from(target))),
            mask,
        });
    }

    fn test_archives(&mut self) {
        let side = self.active;
        let archives: Vec<PathBuf> = match &self.atab().loc {
            Location::Archive { archive, .. } => vec![archive.clone()],
            _ => self.sources(side).into_iter().filter_map(|s| if let Source::Fs(p) = s { Some(p) } else { None }).filter(|p| p.is_file()).collect(),
        };
        if archives.is_empty() {
            return;
        }
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        self.toast("Testing archive(s)...");
        let packers = self.zips.packers.clone();
        std::thread::spawn(move || {
            let mut report = Vec::new();
            let mut passed = 0;
            let mut errors = 0;
            for a in archives {
                let res = packers.test(&a).map_err(|e| e.to_string());
                let name = a.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                report.push(match res {
                    Ok(n) => {
                        passed += 1;
                        format!("OK     {name} ({n} entries)")
                    }
                    Err(e) => {
                        errors += 1;
                        format!("ERROR  {name}: {e}")
                    }
                });
            }
            let _ = tx.send(BgMsg::ArchivesTested { text: report.join("\n"), passed, errors });
            ctx.request_repaint();
        });
    }

    pub(crate) fn log_summary(&mut self, category: u16, summary: crate::operation_log::Summary<'_>) {
        if !self.cfg.operation_log.enabled || self.cfg.operation_log.flags & category == 0 { return; }
        let id = self.next_job;
        self.next_job += 1;
        if let Err(error) = self.cfg.operation_log.record_summary(id, category, summary) {
            self.toast(format!("Could not write operation log: {error}"));
        }
    }

    fn occupied_space(&mut self) {
        let side = self.active;
        // sources() already prefers the selection and excludes the parent row.
        let paths: Vec<_> = self.sources(side).into_iter().filter_map(|s| match s {
            Source::Fs(path) => Some(path),
            _ => None,
        }).collect();
        if paths.is_empty() {
            return;
        }
        let panel_paths = [side, side.other()].map(|side| self.tab(side).loc.fs_path().map(Path::to_owned));
        let what = if paths.len() == 1 { paths[0].display().to_string() } else { format!("{} selected items", paths.len()) };
        self.dialog = Some(Dialog::Occupied { what, result: None });
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        self.size_cancel.store(true, Ordering::Relaxed);
        self.size_cancel = Arc::default();
        let cancel = self.size_cancel.clone();
        let ignored = self.ignored.clone();
        std::thread::spawn(move || {
            let space = vfs::occupied_space(&paths, panel_paths[1].as_deref(), &cancel, &ignored);
            let volumes = panel_paths.map(|path| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                path.as_deref().and_then(win::volume_space)
            });
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(BgMsg::Occupied { cancel, report: OccupiedReport { space, volumes } });
                ctx.request_repaint();
            }
        });
    }

    fn clear_directory_comparison(&mut self) {
        for tab in self.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
            tab.set_comparison(None);
        }
    }

    fn compare_dirs(&mut self, hide_same: bool, mode: u8) {
        self.clear_directory_comparison();
        if hide_same && self.panels.iter().any(|panel| {
            let tab = panel.tab();
            tab.branch || tab.loading.is_some() || !matches!(tab.loc, Location::Fs(_) | Location::FsAlias { .. }
                | Location::Remote { .. } | Location::Archive { .. })
        }) {
            self.toast("Open two directories before comparing.");
            return;
        }
        // Remote and archive filenames may differ only in case.
        let case_sensitive = self.panels.iter().any(|panel| {
            let loc = &panel.tab().loc;
            matches!(loc, Location::Remote { .. } | Location::Archive { .. } | Location::Wfx { .. })
                || matches!(loc, Location::FsAlias { .. } if loc.drive_letter().is_none())
        });
        let name_key = |name: &str| if case_sensitive { name.to_owned() } else { name.to_lowercase() };
        let map = |tab: &Tab| {
            tab.entries.iter().filter(|entry| !entry.is_dir)
                .map(|entry| (name_key(&entry.name), (entry.modified, entry.size))).collect::<HashMap<_, _>>()
        };
        let l = map(self.tab(Side::Left));
        let r = map(self.tab(Side::Right));
        let mut counts = [0usize; 2];
        for (side, other) in [(Side::Left, &r), (Side::Right, &l)] {
            let tab = self.tab_mut(side);
            let mut hidden = std::collections::HashSet::new();
            tab.entries.mark(|entry| {
                if entry.is_dir { return None; }
                let selected = match other.get(&name_key(&entry.name)) {
                    None => true,
                    Some(&(modified, size)) => {
                        let date_order = crate::sync::compare_dates(entry.modified, modified);
                        if hide_same && entry.modified.is_some() && modified.is_some() && date_order.is_eq() && entry.size == size {
                            hidden.insert(entry.name.clone());
                        }
                        if hide_same { date_order.is_gt() }
                        else { directory_entry_differs(entry, (modified, size), mode) }
                    }
                };
                counts[side.index()] += usize::from(selected);
                Some(selected)
            });
            if hide_same {
                tab.set_comparison(Some(hidden));
            }
        }
        self.toast(format!("Compare: {} file(s) left, {} right", counts[0], counts[1]));
    }

    fn compare_directory_trees(&mut self, mode: u8) {
        let sides = [Side::Left, Side::Right];
        let [Some(left), Some(right)] = sides.map(|side| {
            let tab = self.tab(side);
            (tab.loading.is_none() && !tab.branch).then(|| tab.loc.fs_path().map(Path::to_path_buf)).flatten()
        }) else {
            self.error("Open two file system directories for recursive comparison.");
            return;
        };
        let tabs = sides.map(|side| (self.tab(side).id, self.tab(side).listing_generation));
        self.selection_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.selection_cancel = cancel.clone();
        self.selection_result = None;
        let tx = self.bg_tx.clone();
        let ctx = self.ctx_clone();
        let opts = self.list_opts();
        std::thread::spawn(move || {
            let roots = compare_tree_roots([&left, &right], opts, mode, &cancel);
            let _ = tx.send(BgMsg::DirectoryComparison { tabs, request: cancel, roots });
            ctx.request_repaint();
        });
    }

    fn compare_content(&mut self, ctx: &egui::Context) {
        let Some(paths) = crate::compare_view::panel_files(self.atab(), self.tab(self.active.other())) else {
            self.error("Select two files or place the cursor on a file in each panel.");
            return;
        };
        self.open_comparison(ctx, paths, false);
    }

    pub(crate) fn open_comparison(&mut self, ctx: &egui::Context, paths: [PathBuf; 2], read_only: bool) {
        let number = self.next_compare;
        self.next_compare += 1;
        self.comparisons.push(crate::compare_view::CompareWindow::new(ctx, number, paths, read_only, false));
        ctx.request_repaint();
    }

    fn checksum(&mut self) {
        let side = self.active;
        let Some(dir) = self.atab().loc.fs_path().map(Path::to_path_buf) else { return };
        let files: Vec<PathBuf> = self.sources(side).into_iter().filter_map(|s| if let Source::Fs(p) = s { Some(p) } else { None }).collect();
        if !files.is_empty() {
            self.dialog = Some(Dialog::CreateChecksums { dir, files, algorithm: Algorithm::Sha256, options: Default::default() });
        }
    }

    fn verify_checksums(&mut self) {
        let files = self.sources(self.active);
        let manifests: Option<Vec<_>> = files.into_iter().map(|source| match source {
            Source::Fs(path) => Algorithm::from_manifest(&path).map(|algorithm| (path, algorithm)),
            _ => None,
        }).collect();
        match manifests {
            Some(paths) if !paths.is_empty() => {
                self.dialog = Some(Dialog::verify_checksums(paths, self.ctx_clone()));
            }
            _ => self.error("Select one or more SFV, MD5, SHA-1, SHA-2, SHA-3 or BLAKE3 checksum files."),
        }
    }

    pub(crate) fn launch_file_program(&mut self, path: &Path, viewer: bool) {
        self.launch_file_program_with_verb(path, viewer, None);
    }

    fn launch_file_program_with_verb(&mut self, path: &Path, viewer: bool, verb: Option<&str>) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let command = self.cfg.file_program_for_path(&name, Some(path), viewer).trim();
        if command.is_empty() || command.eq_ignore_ascii_case("none") {
            if viewer && (!command.is_empty() || !win::try_preview(path)) { self.open_viewer(path.to_owned()); }
        } else {
            let result = match verb {
                Some(verb) => crate::associations::launch_with_verb(command, path, verb, self.hwnd),
                None => crate::associations::launch(command, path),
            };
            if let Err(error) = result {
                self.error(format!("Could not launch the configured program: {error}"));
            }
        }
    }

    pub(crate) fn edit_with_options(&mut self, names: &str, switches: &crate::buttonbar::EditSwitches, opened: SystemTime) {
        let side = self.active;
        let Some(dir) = self.atab().loc.fs_path().map(Path::to_path_buf) else {
            self.error("Edit parameters require a file system directory.");
            return;
        };
        let names = match crate::dialogs::planned_names(self, side, names, opened) {
            Ok(names) => names,
            Err(error) => { self.error(error); return; }
        };
        if switches.create && names.iter().any(|name| !vfs::valid_file_name(name)) {
            self.error("Enter file names within the active folder.");
            return;
        }
        let paths: Vec<_> = if switches.create {
            match crate::create_names::local_paths(&dir, &names) {
                Ok(paths) => paths,
                Err(error) => { self.error(error); return; }
            }
        } else {
            names.iter().map(|name| vfs::resolve_input_path(&dir, name)).collect()
        };
        if switches.create {
            let templates = switches.template.as_ref().and_then(|location| match location {
                Some(location) => Some(vfs::resolve_input_path(&dir, &vfs::expand_env(location))),
                None => win::places::folder_path(&windows::Win32::UI::Shell::FOLDERID_Templates).ok(),
            });
            for path in &paths {
                if path.is_file() { continue; }
                if let Err(error) = Self::create_edit_file(path, templates.as_deref())
                    && !(error.kind() == std::io::ErrorKind::AlreadyExists && path.is_file())
                {
                    self.refresh(side);
                    self.error(format!("{}: {error}", path.display()));
                    return;
                }
            }
            self.refresh(side);
        }
        if let [path] = paths.as_slice() {
            if !path.is_file() {
                self.error(format!("File not found: {}", path.display()));
                return;
            }
            match switches.launch.unwrap_or(1) {
                0 => {}
                1 => self.launch_file_program_with_verb(path, false, switches.verb.as_deref()),
                mode => {
                    let verb = switches.verb.as_deref().filter(|verb| !verb.is_empty()).unwrap_or("open");
                    let operated = mode == 2 && verb.eq_ignore_ascii_case("open")
                        && self.open_associated(&path.file_name().unwrap_or_default().to_string_lossy(), path);
                    if !operated && let Err(error) = win::shell_execute(verb, &path.to_string_lossy(), "", path.parent()) {
                        self.error(error);
                    }
                }
            }
        }
    }

    fn create_edit_file(target: &Path, templates: Option<&Path>) -> std::io::Result<()> {
        let Some(templates) = templates else { return std::fs::File::create_new(target).map(drop); };
        let files = match templates.read_dir() {
            Ok(files) => files,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return std::fs::File::create_new(target).map(drop),
            Err(error) => return Err(error),
        };
        let extension = |path: &Path| path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        let wanted = extension(target);
        let mut template = None;
        for entry in files {
            let entry = entry?;
            if entry.file_type()?.is_file() && extension(&entry.path()) == wanted {
                let path = entry.path();
                if template.as_ref().is_none_or(|first| &path < first) { template = Some(path); }
            }
        }
        let Some(template) = template else { return std::fs::File::create_new(target).map(drop); };
        let mut input = std::fs::File::open(template)?;
        let mut output = tempfile::NamedTempFile::new_in(target.parent().unwrap_or(Path::new(".")))?;
        std::io::copy(&mut input, output.as_file_mut())?;
        output.as_file().sync_all()?;
        let output = output.into_temp_path();
        crate::safe_output::move_new(&output, target)
    }

    fn view_selected(&mut self, builtin_only: bool) {
        let tab = self.atab();
        let files: Vec<_> = tab.entries.iter().enumerate().filter(|(_, entry)| entry.selected.get() && !entry.is_dir && !entry.is_parent)
            .filter_map(|(index, _)| self.source_at(self.active, index)).collect();
        if files.is_empty() {
            self.view_current(builtin_only);
        } else {
            self.view_sources(files, builtin_only);
        }
    }

    fn view_sources(&mut self, files: Vec<Source>, builtin_only: bool) {
        if files.iter().any(|source| !matches!(source, Source::Fs(_))) {
            let id = self.next_viewer;
            self.next_viewer += 1;
            match crate::viewer::ViewerWindow::open_provider_sequence(
                &self.ctx_clone(), id, files, &self.pal, self.cfg.lister_code_page, self.zips.packers.clone(),
            ) {
                Ok(mut window) => {
                    window.set_preferences(self.cfg.lister, self.cfg.lister_code_page);
                    if builtin_only { window.use_builtin_only(); }
                    self.viewers.push(window);
                }
                Err(error) => self.error(error.to_string()),
            }
            return;
        }
        let sequence: Vec<_> = files.into_iter().filter_map(|source| match source {
            Source::Fs(path) => Some(path), _ => None,
        }).collect();
        let Some(first) = sequence.first().cloned() else { return };
        let count = self.viewers.len();
        self.open_viewer_with_mode(first, builtin_only);
        if self.viewers.len() > count {
            self.viewers.last_mut().unwrap().set_file_sequence(sequence);
        }
    }

    fn view_external(&mut self) {
        let side = self.active;
        let tab = self.atab();
        if tab.cursor_entry().is_none_or(|entry| entry.is_dir) { return; }
        if let Some(source) = self.source_at(side, tab.cursor) {
            self.view_external_source(source);
        }
    }

    fn view_with_options(&mut self, ctx: &egui::Context, mode: Cmd, options: &str, path: &str) {
        let (options, plugin) = match self.lister_plugin_option(options, matches!(mode, Cmd::ViewInternal(_))) {
            Ok(options) => options,
            Err(error) => { self.error(error); return; }
        };
        let mut display = self.cfg.lister;
        let mut code_page = self.cfg.lister_code_page;
        let launch = match display.apply_arguments(options, &mut code_page) {
            Ok(launch) => launch,
            Err(error) => { self.error(error); return; }
        };
        if launch.preview {
            if plugin.is_some() {
                self.error("Explorer Preview cannot use a named Lister plugin.");
                return;
            }
            let path = if path.is_empty() {
                self.atab().cursor_entry().and_then(|entry| self.atab().loc.child_path(entry))
            } else {
                let base = self.atab().loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
                Some(vfs::resolve_input_path(&base, path))
            };
            if !path.is_some_and(|path| win::try_preview(&path)) { self.error("Windows has no preview action for this file."); }
            return;
        }
        let explicit = if path.is_empty() {
            None
        } else {
            let base = self.atab().loc.host_dir().unwrap_or_else(|| PathBuf::from("."));
            let path = vfs::resolve_input_path(&base, path);
            if mode == Cmd::ViewExternal {
                self.launch_file_program(&path, true);
                return;
            }
            Some(display.resolve_startup_path(path))
        };
        let builtin = matches!(mode, Cmd::ViewInternal(_)) || options.contains(['N', 'n'])
            || plugin.is_none() && display.startup == Some(crate::viewer::Mode::Html);
        if builtin { display.show_images = false; }
        let previous_count = self.viewers.len();
        let mut bookmark = None;
        if let Some((path, anchor)) = explicit {
            bookmark = anchor;
            self.open_viewer_with_mode(path, builtin);
        } else {
            if matches!(mode, Cmd::ViewInternal(true) | Cmd::ViewLister(true)) {
                self.view_selected(builtin);
            } else {
                let tab = self.atab();
                if tab.loc.fs_path().is_none() {
                    self.error("Lister parameters require a file system path or a selected file list.");
                    return;
                }
                self.view_current(builtin);
            }
        }
        if self.viewers.len() > previous_count && let Some(viewer) = self.viewers.last_mut() {
            viewer.set_startup_preferences(display, code_page, bookmark.as_deref());
            if let Some(plugin) = &plugin { viewer.set_named_plugin(plugin, &self.cfg.file); }
            if launch.fullscreen { ctx.send_viewport_cmd_to(viewer.viewport_id(), egui::ViewportCommand::Fullscreen(true)); }
        }
    }

    fn lister_plugin_option<'a>(&self, options: &'a str, internal: bool) -> Result<(&'a str, Option<crate::plugins::Plugin>), String> {
        let Some(index) = options.find(['P', 'p']) else { return Ok((options, None)); };
        let flags = &options[..index];
        if internal || flags.contains(['N', 'n']) {
            return Err("A named Lister plugin is incompatible with the internal-only mode.".into());
        }
        let name = &options[index + 1..];
        let plugin = crate::plugins::lister::enabled(&self.cfg.plugins)
            .find(|plugin| plugin.name().eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("Lister plugin {name} is unavailable."))?;
        Ok((flags, Some(plugin.clone())))
    }

    fn view_external_source(&mut self, source: Source) {
        match source {
            Source::Fs(path) => self.launch_file_program(&path, true),
            Source::Archive { archive, inner, .. } => {
                if let Some(path) = self.extract_for_open(&archive, &inner) {
                    self.launch_file_program(&path, true);
                }
            }
            Source::Remote { .. } => self.fetch_source(source, "external view"),
        }
    }

    fn view_current(&mut self, builtin_only: bool) {
        let side = self.active;
        let c = self.atab().cursor;
        let Some(entry) = self.atab().entries.get(c).cloned() else { return };
        let current=&self.atab().loc;
        let origin=entry.full_path.as_deref().and_then(|path|current.provider_result(path)).and_then(|p|p.parent().map(|(dir,_)|dir));
        if let Location::Wfx { module, dir, .. } = origin.as_ref().unwrap_or(current) {
            let (module,dir)=(module.clone(),dir.clone());
            if !entry.is_dir {
                self.wfx_action(side, &module, move |session| session.fetch_temp(&format!("{dir}{}", entry.name), &entry, Some(builtin_only)));
            }
            return;
        }
        if let Some(link) = entry.wsl_link.as_deref() {
            use win::wsl::WslLink;
            match link {
                WslLink::File(path) => self.open_viewer_with_mode(path.clone(), builtin_only),
                WslLink::Unavailable => self.wsl_link_unavailable(&entry.name),
                WslLink::Directory(_) => {}
            }
            return;
        }
        if entry.is_dir {
            if !entry.is_parent {
                self.calc_dir_sizes(side, vec![c]);
            }
            return;
        }
        if let Some(source) = self.source_at(side, c) {
            self.view_source(source, builtin_only);
        }
    }

    fn view_source(&mut self, source: Source, builtin_only: bool) {
        match source {
            Source::Fs(path) => self.open_viewer_with_mode(path, builtin_only),
            Source::Archive { archive, inner, .. } => {
                if let Some(path) = self.extract_for_open(&archive, &inner) {
                    self.open_viewer_with_mode(path, builtin_only);
                }
            }
            Source::Remote { .. } => self.fetch_source(source, if builtin_only { "builtin view" } else { "view" }),
        }
    }

    fn edit_source(&mut self, source: Source) {
        match source {
            Source::Fs(path) => self.launch_file_program(&path, false),
            Source::Archive { archive, inner, .. } => self.edit_archive_entry(archive, inner, false),
            Source::Remote { .. } => self.fetch_source(source, "edit"),
        }
    }

    fn wsl_link_unavailable(&mut self, name: &str) {
        self.error(format!("The WSL link \"{name}\" does not point to an accessible file or folder."));
    }

    // ---- popup menus -------------------------------------------------------------------

    pub fn open_popup(&mut self, items: Vec<PopupItem>) {
        let pos = self.list_rects[self.active.index()].left_top() + egui::vec2(20.0, 4.0);
        self.open_popup_at(items, pos);
    }

    pub fn open_popup_at(&mut self, items: Vec<PopupItem>, pos: Pos2) {
        self.open_popup_with_placement(items, PopupPlacement::Point(pos), 0);
    }

    pub(crate) fn open_tab_menu(&mut self, side: Side, index: usize, pos: Pos2) {
        use TabAction::*;
        let panel = &self.panels[side.index()];
        let tab = &panel.tabs[index];
        let item = |label: &str, action| {
            let cmd = Cmd::TabAt(side, tab.id, action);
            let enabled = match action {
                Close => panel.tabs.len() > 1,
                CloseOthers | CloseDuplicates => !panel.tabs_to_close(index, action == CloseDuplicates).is_empty(),
                _ => true,
            };
            PopupItem { label: label.into(), detail: crate::commands::shortcut_of(&cmd).unwrap_or_default().into(),
                cmd: enabled.then_some(cmd), checked: false, mnemonic: None }
        };
        let items = vec![
            item("Duplicate this tab", Duplicate),
            item("Rename/Lock tab...", Rename),
            item(if tab.locked_name.is_some() { "Unlock this tab" } else { "Lock this tab" }, ToggleLock),
            item("Locked, but directory changes allowed", LockWithNavigation),
            PopupItem::separator(),
            item("Copy tab to other panel", CopyToOther),
            PopupItem::separator(),
            item("Save tabs to file...", SaveFile { both: false }),
            item("Save tabs on both sides to file...", SaveFile { both: true }),
            item("Load tabs from file, keep current...", LoadFile { append: true }),
            item("Load tabs from file, replace tabs...", LoadFile { append: false }),
            PopupItem::separator(),
            item("Close this tab", Close),
            item("Close other tabs", CloseOthers),
            item("Close duplicate tabs", CloseDuplicates),
            item("Show list of all tabs", List),
        ];
        self.open_popup_at(items, pos);
    }

    pub(crate) fn close_tab(&mut self, side: Side, id: u64) {
        let panel = &mut self.panels[side.index()];
        if let Some(index) = panel.tabs.iter().position(|t| t.id == id) {
            panel.close_tab(index);
            self.remember_drive(side);
            self.update_watches();
        }
    }

    fn activate_folder_tab(&mut self, side: Side, index: usize, clicked: bool) {
        let panel = &mut self.panels[side.index()];
        let Some(tab) = panel.tabs.get(index) else { return };
        let return_to_root = if panel.active == index { clicked } else { self.cfg.folder_tabs.return_on_switch };
        let root = tab.locked_root.clone().filter(|root| return_to_root && *root != tab.loc);
        panel.active = index;
        if let Some(root) = root {
            self.go(side, root, None);
        }
        self.remember_drive(side);
        self.update_watches();
    }

    fn tab_action(&mut self, side: Side, id: u64, action: TabAction) {
        use TabAction::*;
        let panel = &mut self.panels[side.index()];
        // A pending directory listing can insert a tab while the menu is open.
        let Some(index) = panel.tabs.iter().position(|t| t.id == id) else { return };
        let tab = &panel.tabs[index];
        match action {
            SaveFile { both } | LoadFile { append: both } => {
                let save = matches!(action, SaveFile { .. });
                let initial = tab.loc.host_dir().unwrap_or_default().join("folders.tab");
                if let Some(path) = self.pick_profile_file(initial, save) {
                    if save {
                        self.save_tab_file(&path, side, both);
                    } else {
                        self.load_tab_file(&path, side, both, true, true);
                    }
                }
            }
            Activate => {
                self.active = side;
                self.focus = MainFocus::Panel;
                self.quick = None;
                self.activate_folder_tab(side, index, true);
                return;
            }
            Duplicate | CopyToOther | CopyToOtherBackground => {
                let loading = tab.loading.as_ref() == Some(&tab.loc);
                let copy = tab.duplicate();
                let (dest, after) = if action == Duplicate {
                    (side, index)
                } else {
                    (side.other(), self.panels[side.other().index()].active)
                };
                let target = &mut self.panels[dest.index()];
                target.insert_tab_after(after, copy, action == CopyToOther);
                if action == CopyToOther {
                    self.remember_drive(dest);
                    self.update_watches();
                }
                if loading {
                    let loc = self.panels[dest.index()].tabs[after + 1].loc.clone();
                    self.spawn_listing(dest, after + 1, loc, None, ListingTarget::Refresh);
                }
                return;
            }
            Rename => {
                self.dialog = Some(Dialog::input(InputKind::RenameTab(side, id),
                    "Tab name (leave blank to use the folder name):", tab.caption(), Vec::new()));
                return;
            }
            ToggleLock => {
                panel.tabs[index].locked_name = tab.locked_name.is_none().then(String::new);
                panel.tabs[index].locked_root = None;
                return;
            }
            LockWithNavigation | ToggleLockWithNavigation | SetLock { .. } => {
                let tab = &mut panel.tabs[index];
                let (locked, allow_navigation) = match action {
                    ToggleLockWithNavigation => (tab.locked_root.is_none(), true),
                    SetLock { locked, allow_navigation } => (locked, allow_navigation),
                    _ => (true, true),
                };
                if locked {
                    tab.locked_name.get_or_insert_with(String::new);
                    if allow_navigation {
                        tab.locked_root.get_or_insert_with(|| tab.loc.clone());
                    } else {
                        tab.locked_root = None;
                    }
                } else {
                    tab.locked_name = None;
                    tab.locked_root = None;
                }
                return;
            }
            ReturnToLockedPath => {
                if let Some(root) = tab.locked_root.clone() {
                    panel.active = index;
                    self.go(side, root, None);
                }
                return;
            }
            Move { right } => {
                let sibling = if right { index + 1 } else { index.saturating_sub(1) };
                if sibling < panel.tabs.len() && sibling != index {
                    panel.tabs.swap(index, sibling);
                    if panel.active == index { panel.active = sibling; }
                    else if panel.active == sibling { panel.active = index; }
                }
                return;
            }
            ContextMenu => {
                let position = self.panel_rects[side.index()].left_top() + egui::vec2(4.0, 32.0);
                self.open_tab_menu(side, index, position);
                return;
            }
            Close => {
                if panel.tabs.len() > 1 && tab.locked_name.is_some() {
                    self.dialog = Some(Dialog::Confirm {
                        title: "Close tab".into(),
                        text: format!("Close the locked tab \"{}\"?", tab.caption()),
                        action: ConfirmAction::CloseTab(side, id),
                    });
                } else {
                    self.close_tab(side, id);
                }
                return;
            }
            CloseOthers | CloseDuplicates => panel.close_other_tabs(index, action == CloseDuplicates),
            List => {
                let items = panel.tabs.iter().enumerate().map(|(i, t)| {
                    let path = t.loc.display();
                    let label = match t.locked_name.as_deref() {
                        Some(name) if !name.is_empty() => format!("{name}  —  {path}"),
                        _ => path,
                    };
                    PopupItem { checked: i == panel.active, ..PopupItem::new(label, "", Cmd::TabAt(side, t.id, Activate)) }
                }).collect();
                let pos = self.list_rects[side.index()].left_top();
                self.open_popup_with_placement(items, PopupPlacement::Point(pos), index);
                return;
            }
        }
        self.remember_drive(side);
        self.update_watches();
    }

    pub(crate) fn open_view_mode_menu(&mut self, side: Side, pos: Pos2) {
        self.open_view_menu(side, pos, false);
    }

    fn open_view_menu(&mut self, side: Side, pos: Pos2, custom_only: bool) {
        self.active = side;
        let mut selected = 0;
        let standard = [("Brief", Cmd::Brief), ("Full", Cmd::Full), ("Thumbnail View", Cmd::Thumbnails),
            ("Comments", Cmd::Comments(crate::commands::PanelRef::Source))]
            ;
        let mut items: Vec<_> = standard.into_iter()
            .filter(|_| !custom_only)
            .enumerate()
            .map(|(i, (name, cmd))| {
                let checked = crate::ui::checked(self, &cmd) == Some(true);
                if checked {
                    selected = i;
                }
                    PopupItem { checked, ..PopupItem::new(self.cfg.language.command(&cmd, name), crate::commands::shortcut_of(&cmd).unwrap_or_default(), cmd) }
            })
            .collect();
        for (index, set) in self.cfg.column_sets.iter().enumerate().filter(|(_, set)| !set.name.trim().is_empty()) {
            if items.len() == 4 { items.push(PopupItem::separator()); }
            let checked = self.atab().view == ViewMode::Custom(index);
            if checked { selected = items.len(); }
            items.push(PopupItem { checked, ..PopupItem::new(&set.name, "", Cmd::ColumnSet(index)) });
        }
        if !custom_only { self.add_named_view_items(side, &mut items); }
        if !items.is_empty() { items.push(PopupItem::separator()); }
        items.push(PopupItem::new(self.cfg.language.command(&Cmd::ConfigureColumns, "Configure custom columns…"), "", Cmd::ConfigureColumns));
        if let Some(index) = items.iter().rposition(|item| item.checked) { selected = index; }
        self.open_popup_with_placement(items, PopupPlacement::Point(pos), selected);
    }

    pub(crate) fn add_named_view_items(&self, side: Side, items: &mut Vec<PopupItem>) {
        let current = self.tab(side).mode.current;
        if self.cfg.view_modes.profiles.is_empty() { return; }
        items.push(PopupItem::separator());
        let target = if side == Side::Left { crate::commands::PanelRef::Left } else { crate::commands::PanelRef::Right };
        items.extend(self.cfg.view_modes.profiles.iter().map(|mode| PopupItem {
            checked: current == Some(mode.id),
            ..PopupItem::new(&mode.name, "", Cmd::ApplyViewMode(target, Some(mode.id)))
        }));
        items.push(PopupItem::new("Previous view", "", Cmd::ApplyViewMode(target, None)));
    }

    fn open_popup_with_placement(&mut self, items: Vec<PopupItem>, placement: PopupPlacement, sel: usize) {
        if items.is_empty() {
            return;
        }
        self.quick = None;
        self.popup = Some(PopupMenu { placement, items, sel, reveal_selection: true, opened: Instant::now(), menu: None, menu_route: Vec::new(), start_route: None, print_submenu: None });
    }

    fn open_print_submenu(&mut self) {
        let print_row = |menu: &PopupMenu| menu.items.iter().position(|row| row.cmd == Some(Cmd::PrintMenu));
        if self.popup.as_ref().and_then(print_row).is_none() {
            self.open_main_menu(0);
        }
        let items = crate::commands::print_menu().into_iter().filter_map(|item| {
            let cmd = item.cmd?;
            let shortcut = if cmd == Cmd::PrintFileContents {
                crate::shortcuts::effective(self, &Cmd::PrintCursorFile, "Ctrl+F9")
            } else {
                String::new()
            };
            Some(PopupItem::new(self.cfg.language.command(&cmd, item.label), shortcut, cmd))
        }).collect();
        if let Some(popup) = &mut self.popup && let Some(row) = print_row(popup) {
            popup.sel = row;
            popup.print_submenu = Some(PrintSubmenu { items, sel: 0 });
        } else {
            // A custom main menu may omit Print. The palette still opens the commands.
            self.open_popup(items);
        }
    }

    /// Shows a main menu as a keyboard-navigable popup under its title.
    pub(crate) fn menu_count(&self) -> usize {
        self.custom_menu.as_ref().map_or(crate::commands::MENU_COUNT, |menu| menu.0.len())
    }

    fn menu_accelerator(&self, letter: char) -> Option<usize> {
        match &self.custom_menu {
            Some(menu) => menu.0.iter().position(|entry| entry.label.mnemonic == Some(letter.to_ascii_lowercase())),
            None => crate::commands::menu_accelerator(letter),
        }
    }

    pub(crate) fn custom_menu_mnemonic(&self, key: Key) -> Option<Cmd> {
        let letter = letter_of(key)?.to_ascii_lowercase();
        let popup = self.popup.as_ref()?;
        if let Some(route) = &popup.start_route { return self.start_menu.mnemonic(route, letter); }
        let rows = self.custom_menu.as_ref()?.rows(popup.menu?, &popup.menu_route)?;
        rows.iter().zip(&popup.items).find_map(|(row, item)| {
            (row.label()?.mnemonic == Some(letter)).then(|| item.cmd.clone()).flatten()
        })
    }

    pub(crate) fn panel_shortcut(&self, key: Key, mods: Modifiers) -> Option<Cmd> {
        crate::shortcuts::binding(&self.cfg.shortcuts, key, mods).or_else(|| self.start_menu.binding(key, mods))
    }

    pub(crate) fn reload_start_menu(&mut self) {
        if let Ok(menu) = crate::start_menu::Menu::load(&self.user_command_file()) { self.start_menu = menu; }
    }

    pub(crate) fn set_start_menu(&mut self, menu: crate::start_menu::Menu) { self.start_menu = menu; }

    fn start_menu_index(&self) -> Option<usize> {
        self.custom_menu.as_ref().map_or(Some(6), |menu| menu.0.iter().position(|item| item.starter))
    }

    fn open_start_submenu(&mut self, route: Vec<usize>) {
        let index = self.start_menu_index();
        if route.is_empty() { self.reload_start_menu(); }
        let mut items = self.start_menu.popup(&route);
        if !items.is_empty() { items.push(PopupItem::separator()); }
        if let Some((_, parent)) = route.split_last() {
            items.push(PopupItem::new("Back", "←", Cmd::StartSubmenu(parent.to_vec())));
        } else {
            items.push(PopupItem::new("Change Start Menu...", "", Cmd::ConfigureStartMenu));
            items.push(PopupItem::new("Change Main Menu...", "", Cmd::ConfigureMainMenu));
        }
        let pos = index.and_then(|i| self.menu_rects.get(i)).map(|r| r.left_bottom()).unwrap_or(egui::pos2(4.0, 22.0));
        self.open_popup_at(items, pos);
        if let Some(popup) = &mut self.popup {
            popup.menu = index;
            popup.start_route = Some(route);
        }
    }

    fn open_custom_menu(&mut self, index: usize, route: Vec<usize>) {
        use crate::main_menu_file::Row;
        let Some(layout) = &self.custom_menu else { return };
        let Some(menu) = layout.0.get(index) else { return };
        if menu.starter { self.open_start_submenu(Vec::new()); return; }
        let Some(rows) = layout.rows(index, &route) else { return };
        let items: Vec<_> = rows.iter().enumerate().map(|(position, row)| match row {
            Row::Separator => PopupItem::separator(),
            Row::Popup(label, _) => {
                let mut next = route.clone();
                next.push(position);
                PopupItem::new(&label.text, "›", Cmd::CustomMenuBranch(index, next))
            }
            Row::Item(label, command) => {
                let cmd = crate::commands::tc_command(command).map(|mapped| mapped.cmd.clone()).or_else(|| {
                    command.get(..3).filter(|prefix| prefix.eq_ignore_ascii_case("em_")).map(|_| Cmd::Run(command.clone()))
                });
                let checked = cmd.as_ref().is_some_and(|command| crate::ui::checked(self, command) == Some(true));
                PopupItem { label: label.text.clone(), detail: label.shortcut.clone(), cmd, checked, mnemonic: label.mnemonic }
            }
        }).collect();
        let position = self.menu_rects.get(index).map(|rect| rect.left_bottom()).unwrap_or(egui::pos2(4.0, 22.0));
        self.popup = None;
        self.open_popup_at(items, position);
        if let Some(popup) = &mut self.popup {
            popup.menu = Some(index);
            popup.menu_route = route;
        }
    }

    pub(crate) fn open_main_menu(&mut self, index: usize) {
        if self.menu_focus.is_some() {
            self.menu_focus = Some(index);
        }
        if self.custom_menu.is_some() {
            self.open_custom_menu(index, Vec::new());
            return;
        }
        if index == 6 { self.open_start_submenu(Vec::new()); return; }
        let mut menus = crate::commands::main_menu();
        let items = if index < menus.len() { menus.swap_remove(index).1 } else { crate::commands::help_menu() };
        let mut items: Vec<PopupItem> = items
            .into_iter()
            .map(|it| match it.cmd {
                None => PopupItem::separator(),
                Some(cmd) => PopupItem {
                    checked: crate::ui::checked(self, &cmd) == Some(true),
                    ..{
                        let label = self.cfg.language.command(&cmd, it.label);
                        let shortcut = match cmd {
                            Cmd::LastCustomFilter(_) => self.atab().last_custom_filter.as_ref().map_or("*.*", FileFilter::mask).into(),
                            Cmd::PrintMenu => "›".into(),
                            _ => crate::shortcuts::effective(self, &cmd, it.shortcut),
                        };
                        PopupItem::new(label, shortcut, cmd)
                    }
                },
            })
            .collect();
        if index == 4 { self.add_named_view_items(self.active, &mut items); }
        let pos = self.menu_rects.get(index).map(|r| r.left_bottom()).unwrap_or(egui::pos2(4.0, 22.0));
        self.open_popup_at(items, pos);
        if let Some(p) = &mut self.popup {
            p.menu = Some(index);
        }
    }

    fn open_hotlist(&mut self, at: Option<Pos2>) {
        let mut items = hotlist_items(&self.cfg.hotlist);
        if !items.is_empty() {
            items.push(PopupItem::separator());
        }
        if let Some(folder) = self.atab().loc.fs_path() {
            let current = self.cfg.hotlist.iter().position(|entry| {
                !entry.path.is_empty() && vfs::resolve_input_path(folder, hotlist_path(&entry.path)) == *folder
                    && entry.target.is_empty()
            });
            let (action, command) = current.map_or(("Add", Cmd::AddToHotlist), |i| ("Remove", Cmd::RemoveFromHotlist(i)));
            items.push(PopupItem::new(format!("{action} current directory ({})", self.atab().loc.caption()), "", command));
        }
        items.push(PopupItem::new("Configure...", "", Cmd::ConfigureHotlist));
        if let Some(at) = at {
            self.open_popup_at(items, at);
        } else {
            self.open_popup(items);
        }
    }

    fn open_places_menu(&mut self, side: Side) {
        self.active = side;
        self.focus = MainFocus::Panel;
        if self.profile_name.is_none() {
            // A domain display name lookup can block when disconnected.
            self.profile_name = Some(std::env::var("USERNAME").unwrap_or_default());
            let tx = self.bg_tx.clone();
            let ctx = self.ctx_clone();
            std::thread::spawn(move || {
                if let Some(name) = win::places::display_name() {
                    let _ = tx.send(BgMsg::ProfileName(name));
                    ctx.request_repaint();
                }
            });
        }
        let items = win::places::entries().map(|(label, place)| {
            let label = if place == win::places::PROFILE {
                self.profile_name.as_deref().filter(|name| !name.is_empty()).unwrap_or(label)
            } else {
                label
            };
            PopupItem::new(label, "", Cmd::OpenPlace(side, place))
        }).collect();
        self.open_popup_with_placement(items, PopupPlacement::Places(side), 0);
    }

    pub(crate) fn open_update_check(&mut self, ctx: &egui::Context) {
        if let Some(check) = self.update_check.as_mut() {
            check.show_result = true;
        } else {
            self.update_check = Some(crate::update::Check::start(ctx, true));
        }
        self.next_update_check = Instant::now() + crate::update::INTERVAL;
        self.dialog = Some(Dialog::UpdateResult(None));
    }

    pub(crate) fn poll_update(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self.update_check.is_none() && crate::update::due(self.next_update_check, self.cfg.check_for_updates, now) {
            self.update_check = Some(crate::update::Check::start(ctx, false));
            self.next_update_check = now + crate::update::INTERVAL;
        }
        if self.cfg.check_for_updates {
            ctx.request_repaint_after(self.next_update_check.saturating_duration_since(now));
        }
        let Some(check) = self.update_check.as_ref() else { return; };
        let manual = check.show_result && matches!(self.dialog, Some(Dialog::UpdateResult(None)));
        if !manual && self.dialog.is_some() {
            return;
        }
        if let crate::update::Poll::Result(result) = check.poll() {
            let notify = check.notify && self.cfg.check_for_updates;
            self.update_check = None;
            if manual || (notify && result.as_ref().is_ok_and(|release| release.newer)) {
                self.dialog = Some(Dialog::UpdateResult(Some(result)));
            }
        }
    }

    fn open_history_menu(&mut self, side: Side, all: bool) {
        let tab = self.tab(side);
        let settings = &self.cfg.history_settings;
        let mut items: Vec<PopupItem> = tab
            .history
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, _)| all || tab.history_visible(*index, settings))
            .take(if all { usize::MAX } else { settings.shown })
            .map(|(i, l)| PopupItem {
                label: l.display(),
                checked: i == tab.hist_pos,
                mnemonic: None,
                detail: String::new(),
                cmd: match l {
                    Location::Results { .. } => None,
                    _ => Some(Cmd::HistoryGoto(i)),
                },
            })
            .collect();
        if !settings.newest_first { items.reverse(); }
        let selected = items.iter().position(|item| item.checked).unwrap_or(0);
        if settings.show_frequent && !self.frequent_folders.is_empty() {
            let mut folders = self.ranked_folders(if all { usize::MAX } else { settings.frequent_shown });
            if settings.most_used_last { folders.reverse(); }
            items.push(PopupItem::separator());
            items.extend(folders.into_iter().map(|(path, count)| {
                PopupItem::new(path, count.to_string(), Cmd::FrequentFolder(PathBuf::from(path)))
            }));
        }
        let anchor = self.ctx_clone().pointer_latest_pos().unwrap_or(Pos2::new(30.0, 100.0));
        self.open_popup_with_placement(items, PopupPlacement::DirectoryHistory(anchor), selected);
    }

    fn ranked_folders(&self, limit: usize) -> Vec<&(String, u64)> {
        let mut folders: Vec<_> = self.frequent_folders.values().collect();
        folders.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        folders.truncate(limit);
        folders
    }

    pub(crate) fn snapshot_frequent_folders(&self, limit: usize) -> Vec<(String, u64)> {
        self.ranked_folders(limit).into_iter().cloned().collect()
    }

    pub(crate) fn clear_frequent_folders(&mut self) {
        self.frequent_folders.clear();
    }

    pub(crate) fn snapshot_directory_history(&self, settings: &crate::config::HistorySettings) -> [Vec<(String, bool)>; 2] {
        [Side::Left, Side::Right].map(|side| {
            let tab = self.tab(side);
            let mut seen = std::collections::HashSet::new();
            tab.history.iter().take(tab.hist_pos + 1).enumerate().rev()
                .filter_map(|(index, location)| location.logical_fs_path().map(|path| (index, path.to_string_lossy().into_owned())))
                .filter(|(_, path)| seen.insert(path.to_lowercase()))
                .take(settings.stored)
                .map(|(index, path)| (path, tab.history_visible(index, settings))).collect()
        })
    }

    fn drive_menu_items(&self, side: Side) -> Vec<PopupItem> {
        let mut items: Vec<PopupItem> = self
            .drives
            .iter()
            .map(|d| PopupItem::drive(side, d.letter, self.drive_extra.get(&d.letter)))
            .collect();
        items.push(PopupItem::new("\\  Network Neighborhood", "", Cmd::BrowseNetwork(side)));
        items.extend(self.remote_drives.iter().map(|drive| {
            PopupItem::new(
                format!("{}:  {}", drive.number, drive.conn.name),
                drive.conn.params.protocol.short(),
                Cmd::GotoRemoteDrive(side, drive.conn.id),
            )
        }));
        items
    }

    fn drive_by_index(&self, side: Side, index: i32) -> Option<Cmd> {
        let all_items = index.unsigned_abs() > 100;
        if matches!(index, -100 | -1 | 0 | 100) { return None; }
        let offset = index.unsigned_abs() as usize - if all_items { 101 } else { 1 };
        let len = if all_items { 1 + self.drives.len() + self.remote_drives.len() } else { self.drives.len() };
        let position = if index < 0 { len.checked_sub(offset + 1)? } else { offset };
        if all_items {
            self.drive_menu_items(side).into_iter().nth(position)?.cmd
        } else {
            self.drives.get(position).map(|drive| Cmd::GotoDrive(side, drive.letter))
        }
    }

    fn open_drive_menu(&mut self, side: Side) {
        self.focus = MainFocus::Panel;
        let items = self.drive_menu_items(side);
        let loc = &self.tab(side).loc;
        let current = if let Some((conn, _)) = loc.remote() {
            Some(Cmd::GotoRemoteDrive(side, conn.id))
        } else if loc.is_windows_network() {
            Some(Cmd::BrowseNetwork(side))
        } else {
            loc.drive_letter().map(|letter| Cmd::GotoDrive(side, letter))
        };
        let selected = items.iter().position(|item| item.cmd == current).unwrap_or(0);
        for d in self.drives.clone() {
            self.request_drive_info(d.letter);
        }
        self.active = side;
        self.open_popup_with_placement(items, PopupPlacement::Drive(side), selected);
    }

    fn open_cmd_history(&mut self) {
        let items: Vec<PopupItem> = self
            .cfg
            .cmd_history
            .iter()
            .map(|c| PopupItem::new(c, "", Cmd::Run(c.clone())))
            .collect();
        if items.is_empty() {
            self.toast("Command line history is empty");
            return;
        }
        let selected = self.cmd_recall.as_ref().map_or(0, |(index, _)| *index).min(items.len() - 1);
        self.open_popup_with_placement(items, PopupPlacement::CommandHistory, selected);
    }

    pub(crate) fn complete_directory_argument(&mut self, ctx: &egui::Context, automatic: bool) {
        self.complete_directory(ctx, None, automatic);
    }

    fn completion_draft(&self, field: Option<Side>) -> Option<&str> {
        if let Some(side) = field {
            if self.dialog.is_some() || self.popup.is_some() { return None; }
            self.path_edit.as_ref().filter(|edit| edit.side == side && !edit.edit_mask).map(|edit| edit.text.as_str())
        } else {
            (self.focus == MainFocus::CommandLine && self.main_input_available()).then_some(self.cmdline.as_str())
        }
    }

    pub(crate) fn complete_directory(&mut self, ctx: &egui::Context, field: Option<Side>, automatic: bool) {
        let Some(draft) = self.completion_draft(field) else { return };
        if automatic && (!self.cfg.auto_complete_paths || if field.is_none() {
            !crate::path_completion::supports_automatic(draft)
        } else {
            draft.is_empty() || draft.ends_with(['\\', '/'])
        }) {
            return;
        }
        if self.completing_path {
            let automatic = automatic && self.next_completion.is_none_or(|(last, auto)| last != field || auto);
            self.next_completion = Some((field, automatic));
            return;
        }
        let tab = self.tab(field.unwrap_or(self.active));
        let Some(base) = tab.loc.logical_fs_path().map(Path::to_path_buf) else { return };
        let tab = tab.id;
        let draft = draft.to_owned();
        let input = self.expand_command_variables(&draft);
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        self.completing_path = true;
        std::thread::spawn(move || {
            let choices = if field.is_some() {
                crate::path_completion::path_field(&base, &input, automatic)
            } else {
                crate::path_completion::directories(&base, &input, automatic)
            };
            let _ = tx.send(BgMsg::PathCompletion { field, tab, base, draft, automatic, choices });
            ctx.request_repaint();
        });
    }

    fn expand_command_variables(&self, input: &str) -> String {
        vfs::expand_env_with(input, |name| {
            if name.eq_ignore_ascii_case("COMMANDER_INI") {
                return Some(self.cfg.file.to_string_lossy().into_owned());
            }
            if name.eq_ignore_ascii_case("COMMANDER_INI_PATH") {
                return self.cfg.file.parent().map(|path| path.to_string_lossy().into_owned());
            }
            if name.eq_ignore_ascii_case("COMMANDER_INSTANCE") {
                return Some(self.instance_number.to_string());
            }
            if name.eq_ignore_ascii_case("COMMANDER_OPEN") {
                return Some("cmdline".into());
            }
            if name.eq_ignore_ascii_case("COMMANDER_SESSIONNAME") {
                return win::file_operation::process_elevated().map(|elevated| if elevated { "admin" } else { "user" }.into());
            }
            if name.eq_ignore_ascii_case("COMMANDER_EXE") || name.eq_ignore_ascii_case("COMMANDER_PATH")
                || name.eq_ignore_ascii_case("COMMANDER_DRIVE")
            {
                let executable = std::env::current_exe().ok()?;
                let path = if name.eq_ignore_ascii_case("COMMANDER_DRIVE") { vfs::root_of(&executable) }
                    else if name.eq_ignore_ascii_case("COMMANDER_PATH") { executable.parent()?.to_path_buf() }
                    else { executable };
                let value = path.to_string_lossy();
                return Some(if name.eq_ignore_ascii_case("COMMANDER_DRIVE") { value.trim_end_matches('\\').to_owned() } else { value.into_owned() });
            }
            std::env::var(name).ok()
        })
    }

    /// Explorer's context menu for the selection (or the item under the
    /// cursor, or the current directory on `..`); an internal menu inside
    /// archives.
    // ---- separate trees ----------------------------------------------------------

    /// The separate tree that has the keyboard, and the panel it follows.
    pub fn focused_tree(&self) -> Option<(usize, Side)> {
        if self.focus == MainFocus::Panel && self.atab().view == ViewMode::Tree {
            return Some((2 + self.active.index(), self.active));
        }
        if self.focus != MainFocus::Tree {
            return None;
        }
        match self.cfg.separate_tree {
            1 => Some((0, self.active)),
            2 => Some((self.active.index(), self.active)),
            _ => None,
        }
    }

    pub fn set_separate_tree(&mut self, n: u8) {
        self.cfg.separate_tree = n.min(2);
        if n == 0 && self.focus == MainFocus::Tree {
            self.focus = MainFocus::Panel;
        }
        for t in &mut self.trees {
            t.synced = None;
            t.reload();
        }
    }

    pub fn reload_trees(&mut self) {
        for t in &mut self.trees {
            t.reload();
        }
    }

    /// Top-level entries of the trees: the drives, and the share of a UNC
    /// path shown in a panel.
    pub fn tree_roots(&mut self) -> Vec<septree::Root> {
        let drives: Vec<(char, bool)> = self
            .drives
            .iter()
            .map(|d| (d.letter, matches!(d.kind, win::DriveKind::Network | win::DriveKind::Removable | win::DriveKind::Cdrom | win::DriveKind::Unknown)))
            .collect();
        let mut roots = Vec::new();
        for (letter, slow) in drives {
            if !self.drive_extra.contains_key(&letter) {
                self.request_drive_info(letter);
            }
            let name = if self.cfg.dir_brackets { format!("[{letter}:]") } else { format!("{letter}:") };
            let label = match self.drive_extra.get(&letter).and_then(|x| x.label.clone()).filter(|l| !l.is_empty()) {
                Some(l) => format!("{name}  {l}"),
                None => name,
            };
            roots.push(septree::Root { path: PathBuf::from(format!("{letter}:\\")), label, drive: Some(letter), slow });
        }
        for side in [Side::Left, Side::Right] {
            let Some(dir) = self.tab(side).loc.host_dir().filter(|d| d.to_string_lossy().starts_with("\\\\")) else { continue };
            let root = vfs::root_of(&dir);
            if !roots.iter().any(|r| septree::same(&r.path, &root)) {
                let label = root.to_string_lossy().trim_end_matches('\\').to_string();
                roots.push(septree::Root { path: root, label, drive: None, slow: true });
            }
        }
        roots
    }

    /// Shows a folder picked in a separate tree in the panel it belongs to.
    pub fn tree_open(&mut self, side: Side, dir: &Path) {
        if self.tab(side).loc.fs_path().is_some_and(|shown| septree::same(shown, dir)) {
            return;
        }
        self.go(side, Location::fs(dir), None);
    }

    /// The tree folder under a screen position, if a tree is there.
    pub fn tree_folder_at(&self, p: Pos2) -> Option<PathBuf> {
        (0..self.tree_rects.len()).find(|&t| self.tree_rects[t].contains(p)).and_then(|t| self.trees[t].path_at(p))
    }

    /// Paths of what is being dragged.
    pub fn dragged_paths(&self, drag: &DragState) -> Vec<PathBuf> {
        if !drag.paths.is_empty() {
            return drag.paths.clone();
        }
        let tab = self.tab(drag.side);
        tab.entries.iter().filter(|e| drag.names.contains(&e.name)).filter_map(|e| tab.loc.child_path(e)).collect()
    }

    pub(crate) fn drag_out(&self, hwnd: windows::Win32::Foundation::HWND, drag: &DragState) -> Result<u32, String> {
        let right = drag.button == egui::PointerButton::Secondary;
        if drag.paths.is_empty() && matches!(self.tab(drag.side).loc, Location::Archive { .. } | Location::Results { .. }) {
            let sources: Vec<_> = self.tab(drag.side).entries.iter().enumerate()
                .filter(|(_, entry)| drag.names.contains(&entry.name))
                .filter_map(|(index, _)| self.source_at(drag.side, index))
                .collect();
            if sources.iter().any(|source| matches!(source, Source::Archive { .. })) {
                return win::archive_drag::start(hwnd, sources, self.zips.packers.clone(), right);
            }
        }
        let paths = self.dragged_paths(drag);
        if paths.is_empty() { return Ok(0); }
        win::drag_files_out(hwnd, &paths, right)
    }

    /// What a drag moves or copies (dragged panel entries become the selection).
    pub fn drag_sources(&mut self, drag: &DragState) -> Vec<Source> {
        if !drag.paths.is_empty() {
            return drag.paths.iter().cloned().map(Source::Fs).collect();
        }
        self.tab_mut(drag.side).entries.mark(|e| Some(drag.names.contains(&e.name)));
        self.sources(drag.side)
    }

    /// Offers to copy (or with Shift move) dropped items into a folder;
    /// nothing happens for a folder dropped onto itself or where it already is.
    pub fn drop_into_folder(&mut self, sources: Vec<Source>, dest: &Path, mv: bool) {
        let pointless = sources.iter().all(|s| match s {
            Source::Fs(p) => septree::within(dest, p) || p.parent().is_some_and(|parent| septree::same(parent, dest)),
            _ => false,
        });
        if sources.is_empty() || pointless {
            return;
        }
        let src_dir = match &sources[0] {
            Source::Fs(p) => p.parent().map(Path::to_path_buf),
            _ => None,
        };
        let verify = self.cfg.verify_copy && sources.iter().all(|s| matches!(s, Source::Fs(_)));
        let target = format!("{}*.*", Location::fs(dest).display());
        if !self.cfg.confirm_drag_transfer {
            self.start_transfer(mv, sources, &target, src_dir, verify, Default::default());
            return;
        }
        self.dialog = Some(Dialog::Transfer {
            mv,
            label: format!("{} {} item(s) to:", if mv { "Move" } else { "Copy" }, sources.len()),
            sources,
            target,
            src_dir,
            verify,
            extra: Default::default(),
            init: true,
        });
    }

    pub(crate) fn drop_on_file_action(&mut self, key: Cmd, first: Option<Source>, sources: Vec<Source>) {
        let mut files = sources.into_iter().filter(|source| match source {
            Source::Fs(path) => path.is_file(),
            Source::Archive { is_dir, .. } | Source::Remote { is_dir, .. } => !is_dir,
        });
        if key == Cmd::View && !self.cfg.view_external_by_default && self.cfg.view_selected {
            let mut selected: Vec<_> = files.collect();
            if selected.is_empty() {
                selected.extend(first);
            }
            self.view_sources(selected, false);
        } else if let Some(source) = first.or_else(|| files.next()) {
            if key == Cmd::Edit {
                self.edit_source(source);
            } else if self.cfg.view_external_by_default {
                self.view_external_source(source);
            } else {
                self.view_source(source, false);
            }
        }
    }

    pub(crate) fn drop_web_shortcut(&self, shortcut: crate::internet_shortcut::InternetShortcut, directory: PathBuf, ctx: &egui::Context) {
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = shortcut.save(&directory).map_err(|error| {
                std::io::Error::new(error.kind(), format!("{} · {error}", directory.display()))
            });
            let _ = tx.send(BgMsg::ShortcutDropped(result));
            ctx.request_repaint();
        });
    }

    pub(crate) fn drop_at_target(&mut self, sources: Vec<Source>, target: crate::ui::DropTarget, modifiers: Modifiers) {
        use crate::ui::DropTarget;
        if sources.is_empty() { return; }
        match target {
            DropTarget::Unavailable => {}
            DropTarget::Key(Cmd::Delete | Cmd::DeleteNow) => {
                let count = sources.len();
                self.confirm_delete(sources, format!("{count} dropped item(s)"), modifiers.shift);
            }
            DropTarget::Key(key) => self.drop_on_file_action(key, None, sources),
            DropTarget::Folder(loc) => {
                let moving = modifiers.shift || modifiers.alt;
                if modifiers.ctrl && modifiers.shift {
                    let Some(dest) = loc.fs_path() else {
                        self.error("Shortcuts require a file-system destination.");
                        return;
                    };
                    let total = sources.len() as u64;
                    let mut created = 0;
                    let mut errors = 0;
                    for source in sources {
                        let Source::Fs(path) = source else {
                            errors += 1;
                            continue;
                        };
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let link = crate::ops::unique_name(&dest.join(format!("{name}.lnk")));
                        if let Err(error) = win::create_shortcut(&path, &link) {
                            self.error(format!("{}: {error}", link.display()));
                            errors += 1;
                            break;
                        }
                        created += 1;
                    }
                    self.log_summary(crate::operation_log::TRANSFER, crate::operation_log::Summary {
                        title: "Create shortcut", completed: created, total, bytes: 0, errors, cancelled: false,
                    });
                    self.refresh_all();
                } else if let Some(dir) = loc.fs_path() {
                    self.drop_into_folder(sources, dir, moving);
                } else if matches!(loc, Location::Archive { .. } | Location::Remote { .. }) {
                    let src_dir = self.atab().loc.host_dir();
                    let target = format!("{}*.*", loc.transfer_path());
                    if !self.cfg.confirm_drag_transfer {
                        self.start_transfer(moving, sources, &target, src_dir, false, Default::default());
                        return;
                    }
                    self.dialog = Some(Dialog::Transfer {
                        mv: moving, label: format!("{} {} item(s) to:", if moving { "Move" } else { "Copy" }, sources.len()),
                        src_dir, sources, target,
                        init: true, verify: false, extra: Default::default(),
                    });
                }
            }
        }
    }

    /// Runs a keyboard or mouse action in the focused separate tree.
    pub fn tree_action(&mut self, ctx: &egui::Context, action: TreeAction) {
        use TreeAction as A;
        let Some((t, side)) = self.focused_tree() else { return };
        let follows = t < 2 && self.cfg.tree_follows_cursor;
        let destination = if t < 2 { side } else { side.other() };
        let tree = &mut self.trees[t];
        let n = tree.rows().len();
        let cur = tree.cursor_index();
        let path = tree.cursor.clone();
        let mut moved = false;
        match action {
            A::Cursor(_) | A::Page(_) | A::First | A::Last => {
                if n == 0 {
                    return;
                }
                let page = tree.page_rows.max(1) as isize;
                let target = match action {
                    A::Cursor(d) => cur.map_or(0, |c| c as isize + d),
                    A::Page(d) => cur.map_or(0, |c| c as isize + d * page),
                    A::First => 0,
                    _ => n as isize - 1,
                };
                tree.set_cursor_index(target.clamp(0, n as isize - 1) as usize);
                moved = true;
            }
            A::Left => {
                let (Some(p), Some(c)) = (path, cur) else { return };
                if tree.is_expanded(&p) {
                    tree.collapse(&p);
                } else {
                    let depth = tree.rows()[c].depth;
                    if let Some(i) = (0..c).rev().find(|&i| tree.rows()[i].depth < depth) {
                        tree.set_cursor_index(i);
                        moved = true;
                    }
                }
            }
            A::Right => {
                let (Some(p), Some(c)) = (path, cur) else { return };
                if !tree.is_expanded(&p) {
                    if tree.has_children(&p) {
                        tree.expand(&p);
                    }
                } else if tree.rows().get(c + 1).map(|r| r.depth) > Some(tree.rows()[c].depth) {
                    tree.set_cursor_index(c + 1);
                    moved = true;
                }
            }
            A::Expand | A::Collapse | A::Toggle => {
                let Some(p) = path else { return };
                match action {
                    A::Expand => tree.expand(&p),
                    A::Collapse => tree.collapse(&p),
                    _ => tree.toggle(&p),
                }
            }
            A::Open => {
                tree.open_at = None;
                if let Some(p) = path {
                    self.tree_open(destination, &p);
                }
                return;
            }
            A::Reload => {
                tree.reload();
                self.refresh(destination);
                return;
            }
            A::QuickText(text) => {
                let q = tree.quick.get_or_insert_with(|| (String::new(), Instant::now()));
                q.0.push_str(&text);
                q.1 = Instant::now();
                let text = q.0.clone();
                moved = tree.quick_find(&text, 0);
            }
            A::QuickBack => {
                if let Some(q) = &mut tree.quick {
                    q.0.pop();
                    q.1 = Instant::now();
                    if q.0.is_empty() {
                        tree.quick = None;
                    }
                }
            }
            A::QuickStep(d) => {
                if let Some(q) = &mut tree.quick {
                    q.1 = Instant::now();
                    let text = q.0.clone();
                    moved = tree.quick_find(&text, d);
                }
            }
            A::QuickClose => tree.quick = None,
            other => {
                if let Some(p) = path {
                    self.tree_file_action(t, other, p);
                }
                return;
            }
        }
        if moved {
            let tree = &mut self.trees[t];
            tree.follow = true;
            tree.open_at = follows.then(|| Instant::now() + septree::OPEN_DELAY);
            ctx.request_repaint_after(septree::OPEN_DELAY);
        }
    }

    /// File operations on the folder under a tree's cursor.
    fn tree_file_action(&mut self, t: usize, action: TreeAction, p: PathBuf) {
        use TreeAction as A;
        let side = self.active;
        let is_root = p.parent().is_none();
        let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        match action {
            A::Delete { permanent } if !is_root => self.confirm_delete(vec![Source::Fs(p)], format!("the folder \"{name}\""), permanent),
            A::Transfer { mv } if !(mv && is_root) => {
                let target = match &self.tab(side.other()).loc {
                    Location::Results { .. } | Location::Network(_) | Location::Shell { .. } => return,
                    other => format!("{}*.*", other.display()),
                };
                self.dialog = Some(Dialog::Transfer {
                    mv,
                    label: format!("{} the folder \"{name}\" to:", if mv { "Move" } else { "Copy" }),
                    src_dir: p.parent().map(Path::to_path_buf),
                    sources: vec![Source::Fs(p)],
                    target,
                    verify: self.cfg.verify_copy && self.tab(side.other()).loc.fs_path().is_some(),
                    extra: Default::default(),
                    init: true,
                });
            }
            A::Rename if !is_root => {
                self.tree_target = Some(p);
                self.dialog = Some(Dialog::input(InputKind::TreeRename, &format!("Rename the folder \"{name}\" to:"), name, Vec::new()));
            }
            A::MkDir => {
                self.dialog = Some(Dialog::input(InputKind::TreeMkDir, &format!("New folder in {}:", p.display()), String::new(), Vec::new()));
                self.tree_target = Some(p);
            }
            A::Properties => win::show_properties(self.hwnd, &p),
            A::ContextMenu { at, extended } => {
                let Some(hwnd) = self.hwnd else { return };
                let point = at.or_else(|| self.trees[t].cursor_pos()).unwrap_or_default();
                let client = ((point.x * self.ppp) as i32, (point.y * self.ppp) as i32);
                match win::shell_context_menu(hwnd, std::slice::from_ref(&p), Some(client), extended) {
                    Ok(win::MenuOutcome::Rename) => self.tree_file_action(t, A::Rename, p),
                    Ok(win::MenuOutcome::Invoked) => {
                        self.reload_trees();
                        self.refresh_all();
                    }
                    Ok(win::MenuOutcome::Cancelled | win::MenuOutcome::OpenInPanel | win::MenuOutcome::FileAction(_)) => {}
                    Err(e) => self.toast(format!("Context menu: {e}")),
                }
            }
            A::ClipCopy | A::ClipCut => {
                let cut = action == A::ClipCut;
                match win::set_clipboard_files(std::slice::from_ref(&p), cut) {
                    Ok(()) => self.toast(format!("{} \"{name}\" to the clipboard", if cut { "Cut" } else { "Copied" })),
                    Err(e) => self.error(format!("Clipboard error: {e}")),
                }
            }
            A::ClipPaste => match win::get_clipboard_files() {
                Some((files, cut)) if !files.is_empty() => {
                    self.start_job(OpRequest {
                        kind: if cut { OpKind::Move } else { OpKind::Paste },
                        sources: files.into_iter().map(Source::Fs).collect(),
                        dest: Some(Dest::Dir(p)),
                        mask: "*.*".into(),
                    });
                }
                _ => self.toast("No files on the clipboard"),
            },
            _ => {}
        }
    }

    /// A folder was renamed from a tree: panels inside it follow the new name.
    pub fn tree_renamed(&mut self, from: &Path, to: &Path) {
        let depth = from.components().count();
        for side in [Side::Left, Side::Right] {
            let Some(dir) = self.tab(side).loc.fs_path() else { continue };
            if septree::within(dir, from) {
                let mut moved = to.to_path_buf();
                moved.extend(dir.components().skip(depth));
                self.go(side, Location::fs(moved), None);
            }
        }
        for t in &mut self.trees {
            t.reload();
            if t.cursor.as_deref() == Some(from) {
                t.cursor = Some(to.to_path_buf());
                t.follow = true;
            }
        }
        self.refresh_all();
    }

    /// A folder was made from a tree: show it there.
    pub fn tree_created(&mut self, parent: &Path, made: &Path) {
        let focused = self.focused_tree().map(|(t, _)| t);
        for (i, t) in self.trees.iter_mut().enumerate() {
            t.invalidate(parent);
            if Some(i) == focused {
                t.expand(parent);
                t.cursor = Some(made.to_path_buf());
                t.follow = true;
            }
        }
        self.refresh_all();
    }

    fn refresh_after_shell(&mut self, side: Side, dir: &Path) {
        if self.tab(side).loc.fs_path() == Some(dir) {
            self.refresh_panel(side, ListingTarget::ShellNew);
        } else {
            self.refresh(side);
        }
        self.refresh(side.other());
    }

    fn open_folder_context_menu(&mut self, side: Side, dir: &Path, at: Pos2, extended: bool) {
        let Some(hwnd) = self.hwnd else { return };
        let client = ((at.x * self.ppp) as i32, (at.y * self.ppp) as i32);
        match win::shell_directory_menu(hwnd, dir, Some(client), extended) {
            Ok(win::MenuOutcome::Invoked) => self.refresh_after_shell(side, dir),
            Ok(_) => {}
            Err(e) => self.toast(format!("Context menu: {e}")),
        }
    }

    pub(crate) fn defer_held_context_menu(&mut self, ctx: &egui::Context, gesture: &RightSelect, item: Option<usize>, extended: bool) {
        self.held_context_menu = Some(HeldContextMenu {
            frame: ctx.cumulative_frame_nr(),
            side: gesture.side,
            tab_id: gesture.tab_id,
            loaded_at: gesture.loaded_at,
            at: gesture.pos,
            item,
            extended,
        });
        // Paint without the hold indicator before the shell menu enters its modal loop.
        ctx.request_repaint();
    }

    pub(crate) fn take_held_context_menu(&mut self, ctx: &egui::Context) -> Option<Cmd> {
        if self.held_context_menu.as_ref()?.frame == ctx.cumulative_frame_nr() {
            return None;
        }
        let menu = self.held_context_menu.take()?;
        let tab = self.tab(menu.side);
        if self.active != menu.side || self.focus != MainFocus::Panel || !self.main_input_available()
            || (tab.id, tab.loaded_at) != (menu.tab_id, menu.loaded_at)
            || menu.item.is_some_and(|item| item != tab.cursor)
            || !ctx.input(|input| input.focused && !input.viewport().close_requested())
        {
            return None;
        }
        if ctx.input(|input| input.pointer.secondary_down()) {
            self.release_pointer = Some(egui::PointerButton::Secondary);
        }
        Some(Cmd::PointerContextMenu { at: menu.at, background: menu.item.is_none(), extended: menu.extended })
    }

    fn open_context_menu(&mut self, at: Option<Pos2>, background: bool, extended: bool) {
        use Cmd::*;
        let side = self.active;
        let tab = self.atab();
        let point = at.unwrap_or_else(|| {
            let list = self.list_rects[side.index()];
            self.cursor_rects[side.index()].map_or(list.left_top(), |r| {
                egui::pos2(r.left() + r.width().min(60.0), r.bottom())
            })
        });
        let client = ((point.x * self.ppp) as i32, (point.y * self.ppp) as i32);
        if matches!(tab.loc, Location::Network(_) | Location::Shell { .. }) {
            let targets = tab.context_targets(at.is_some(), background);
            let single = match targets.as_slice() {
                [index] => Some((*index, &tab.entries[*index])),
                _ => None,
            };
            // A Shell view may aggregate items from unrelated folders. Never send
            // just part of the selection to a potentially destructive command.
            if let Some(hwnd) = self.hwnd
                && !targets.is_empty()
                && let Some(ids) = targets.iter().map(|&i| tab.entries[i].shell_id()).collect::<Option<Vec<_>>>()
            {
                let folder = single.filter(|(_, e)| tab.loc.entry_dir(e).is_some());
                match win::places::context_menu(hwnd, &ids, client, extended, folder.is_some()) {
                    Ok(Some(win::MenuOutcome::OpenInPanel)) => {
                        if let Some((index, _)) = folder {
                            self.open_entry(side, index, false);
                        }
                        return;
                    }
                    Ok(Some(win::MenuOutcome::Invoked)) => return self.refresh_all(),
                    Ok(Some(_)) => return,
                    Err(e) => return self.error(format!("Context menu: {e}")),
                    Ok(None) => {}
                }
            }
            let mut items = Vec::new();
            if let Some((index, entry)) = single
                && index == tab.cursor
                && !matches!(&tab.loc, Location::Shell { name, .. } if name == win::places::RECYCLE_BIN)
                && (tab.loc.entry_dir(entry).is_some() || entry.full_path.is_some() || (!entry.is_dir && entry.shell_id().is_some()))
            {
                items.push(PopupItem::new("Open", "Enter", Open));
            }
            if targets.len() > 1 {
                items.push(PopupItem::new("Copy Selected Names To Clipboard", "", CopyNames));
            }
            items.push(PopupItem::new("Refresh", "F2", Reread));
            self.open_popup_at(items, point);
            return;
        }
        if let (Some(hwnd), true) = (self.hwnd, tab.loc.fs_path().is_some() || matches!(tab.loc, Location::Results { origin: None, .. })) {
            let targets = tab.context_targets(at.is_some(), background);
            let paths: Vec<_> = targets.iter().filter_map(|&i| tab.loc.child_path(&tab.entries[i])).collect();
            let all_files = targets.iter().all(|&i| !tab.entries[i].is_dir);
            let actions = if all_files {
                crate::associations::menu(&self.cfg.associations, &paths, self.cfg.association_extra_actions)
                    .into_iter().cloned().collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            if paths.len() != targets.len() || paths.windows(2).any(|p| p[0].parent() != p[1].parent()) {
                // Search results and branch views can span multiple physical directories.
                let mut items = vec![
                    PopupItem::new("Copy Selected Names To Clipboard", "", CopyNames),
                    PopupItem::new("Copy Names With Path To Clipboard", "", CopyFullNames),
                    PopupItem::new("Refresh", "F2", Reread),
                ];
                if paths.len() == targets.len() {
                    items.extend(actions.into_iter().map(|verb| PopupItem::new(verb.title, "", RunFileAction { command: verb.command, paths: paths.clone() })));
                }
                self.open_popup_at(items, point);
                return;
            }
            if paths.is_empty() {
                // The parent row and the empty area both target the current directory.
                let Some(dir) = tab.loc.fs_path().map(Path::to_path_buf) else { return };
                self.open_folder_context_menu(side, &dir, point, extended);
                return;
            }
            let has_open = all_files && targets.iter().zip(&paths).any(|(&i, path)| {
                crate::associations::open_command(&self.cfg.associations, &tab.entries[i].name, Some(path)).is_some()
            });
            let labels: Vec<_> = actions.iter().map(|verb| verb.title.as_str()).collect();
            match win::shell_context_menu_with_actions(hwnd, &paths, Some(client), extended, has_open, &labels) {
                Ok(win::MenuOutcome::Rename) => {
                    if let [index] = targets.as_slice() {
                        self.atab_mut().set_cursor(*index);
                        if self.atab().loc.fs_path().is_some() {
                            self.start_inline_rename(self.atab().cursor);
                        } else {
                            self.start_rename();
                        }
                    }
                }
                Ok(win::MenuOutcome::Invoked) => self.refresh_all(),
                Ok(win::MenuOutcome::OpenInPanel) => {
                    let groups: Vec<_> = crate::associations::open_groups(&self.cfg.associations, &paths).into_iter()
                        .map(|(command, paths)| (command.map(str::to_owned), paths)).collect();
                    for (command, files) in groups {
                        match command.as_deref() {
                            Some("*") => {
                                let path = &files[0];
                                if !self.open_associated(&path.file_name().unwrap_or_default().to_string_lossy(), path) {
                                    self.shell_open(path);
                                }
                            }
                            Some(command) => self.run_file_action(command, &files),
                            None => self.shell_open(&files[0]),
                        }
                    }
                }
                Ok(win::MenuOutcome::FileAction(index)) => {
                    if let Some(verb) = actions.get(index) {
                        self.run_file_action(&verb.command, &paths);
                    }
                }
                Ok(win::MenuOutcome::Cancelled) => {}
                Err(e) => self.toast(format!("Context menu: {e}")),
            }
            return;
        }
        let on_file = tab.cursor_entry().is_some_and(|e| !e.is_parent);
        let fs = tab.loc.fs_path().is_some();
        let mut items = Vec::new();
        let mut add = |label: &str, detail: &str, cmd: Cmd| items.push(PopupItem::new(label, detail, cmd));
        if on_file {
            add("Open", "Enter", Open);
            add("View", "F3", View);
            add("Edit", "F4", Edit);
            if !background && tab.loc.remote().is_some_and(|(conn, _)| conn.params.protocol.is_ftp()) {
                add("Add to FTP Download List…", "", FtpAddToList);
            }
        }
        add("Copy", "Ctrl+C", ClipCopy);
        add("Cut", "Ctrl+X", ClipCut);
        add("Paste", "Ctrl+V", ClipPaste);
        if on_file {
            add("Rename", "Shift+F6", Rename);
            add("Delete", "Del", Delete);
            add("Pack...", "Alt+F5", Pack);
        }
        if fs {
            add("Open Explorer here", "", OpenExplorer);
            add("Open command prompt here", "", OpenTerminal);
        }
        add("Properties", "Alt+Enter", Properties);
        self.open_popup_at(items, point);
    }

    fn open_associated(&mut self, name: &str, path: &Path) -> bool {
        let Some(command) = crate::associations::open_command(&self.cfg.associations, name, Some(path)).map(str::to_owned) else { return false; };
        if command == "*" {
            let actions = crate::associations::menu(&self.cfg.associations, &[path.to_owned()], self.cfg.association_extra_actions);
            let items = actions.iter().filter(|verb| !verb.title.is_empty() && !verb.command.is_empty()).map(|verb| {
                PopupItem::new(&verb.title, "", Cmd::RunFileAction { command: verb.command.clone(), paths: vec![path.to_owned()] })
            }).collect::<Vec<_>>();
            if items.is_empty() { return false; }
            self.open_popup(items);
        } else {
            self.run_file_action(&command, &[path.to_owned()]);
        }
        true
    }

    fn run_file_action(&mut self, command: &str, paths: &[PathBuf]) {
        if let Some(internal) = command.strip_prefix("***") {
            for path in paths {
                let argument = format!("\"{}\"", path.display());
                let line = internal.replace("\"%1\"", "%1").replace("%1", &argument);
                self.run_button(&self.ctx_clone(), crate::buttonbar::BarButton::command(&line), Vec::new());
            }
        } else if let Err(error) = crate::associations::launch_many(command, paths) {
            self.error(format!("Could not run the file action: {error}"));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame_no += 1;
        self.ppp = ctx.pixels_per_point();
        self.apply_theme(&ctx);
        let zoom = ctx.zoom_factor();
        let viewport_measured_at_zoom = self.window_zoom == zoom;
        self.window_zoom = zoom;
        if !viewport_measured_at_zoom {
            ctx.request_repaint();
        }
        ctx.input(|i| {
            let vp = i.viewport();
            if viewport_measured_at_zoom && vp.maximized != Some(true) && vp.minimized != Some(true)
                && let (Some(outer), Some(inner)) = (vp.outer_rect, vp.inner_rect)
            {
                // Save native logical units, which the startup builder uses before zoom is applied.
                self.window_rect = Some(egui::Rect::from_min_size(outer.min * zoom, inner.size() * zoom));
            }
            if let Some(m) = vp.maximized {
                self.maximized = m;
            }
        });
        let activated = self.frame_no > 1 && ctx.input(|input| input.events.contains(&egui::Event::WindowFocused(true)));
        self.poll_drives(&ctx, activated);
        if activated {
            self.refresh_on_activation();
        }
        self.poll_background(&ctx);
        self.process_startup_paths();
        if self.standalone.is_none() && self.dialog.is_none() && self.rename.is_none() {
            self.update_view_modes(&ctx);
        }
        let raw_keys = win::take_raw_keys();
        if self.standalone.is_none() {
            self.handle_input(&ctx, &raw_keys);
        }
        let root_compare = self.standalone == Some(Standalone::Compare);
        let confirm_exit = ctx.input(|input| input.viewport().close_requested())
            && if root_compare { !self.comparisons.is_empty() } else {
                self.comparisons.iter().any(|window| window.intercept_app_close(&ctx))
            };
        if confirm_exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        for side in [Side::Left, Side::Right] {
            let selecting = self.right_sel.as_ref().is_some_and(|gesture| gesture.side == side && gesture.tab_id == self.tab(side).id);
            let tab = self.tab_mut(side);
            // Keep the rows under the pointer stable until the right-button gesture ends.
            if tab.only_selected && !selecting && !tab.entries.has_readers() {
                tab.update_selected_visibility();
            }
        }
        if !self.quick_view || self.dialog.is_some() || self.popup.is_some() {
            self.panel_preview.wlx.hide();
        }
        self.bar_hits.clear();
        self.drop_target = None;
        if self.standalone.is_none() { crate::ui::draw(self, ui); }
        if let Some(receiver) = &self.external_drop {
            let link_panels = [Side::Left, Side::Right].map(|side| crate::ui::link_drop_area(self, side));
            receiver.update(self.standalone.is_none() && self.main_input_available(), link_panels, self.ppp);
        }
        if self.separate_preview.is_some() {
            let name = crate::ui::refresh_quick_preview(self, &ctx);
            if !self.separate_preview.as_ref().unwrap().show(&ctx, name.as_deref().unwrap_or("Quick View"), self.preview.as_mut(), &self.cfg.plugins, &self.cfg.file) {
                self.separate_preview = None;
                if !self.quick_view { self.preview = None; }
            }
        }
        crate::dialogs::draw(self, &ctx);
        crate::transfer_queue::Queue::draw(self, &ctx);
        crate::ui::draw_popup(self, &ctx);
        self.comparisons.retain_mut(|window| if root_compare { window.show_root(ui, &self.pal) } else { window.show(&ctx, &self.pal) });
        // Viewer windows.
        let pal = self.pal.clone();
        let root_lister = self.standalone == Some(Standalone::Lister);
        self.viewers.retain_mut(|v| if root_lister { v.show_root(ui, &pal, self.hwnd) } else { v.show(&ctx, &pal) });
        if let Some(code_page) = self.viewers.iter().filter_map(|v| v.take_encoding_change()).last() {
            self.cfg.lister_code_page = code_page;
            self.save_config();
        }
        if self.dialog.is_none()
            && let Some((id, (path, error))) = self.viewers.iter().find_map(|v| v.take_open_error().map(|error| (v.viewport_id(), error)))
        {
            self.viewer_open_error(path, error, Some(id));
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        }
        // Search window.
        if let Some(s) = self.search.take() {
            let root_find = self.standalone == Some(Standalone::Find);
            let actions = if root_find { s.show_root(ui, &pal) } else { s.show(&ctx, &pal) };
            for action in actions {
                use crate::search::SearchAction as A;
                match action {
                    A::None => {}
                    A::Close => if root_find { ctx.send_viewport_cmd(egui::ViewportCommand::Close); } else { s.hide(&ctx); },
                    A::PresetsChanged(presets) => {
                        self.cfg.search_presets = presets;
                        crate::associations::refresh_presets(&mut self.cfg.associations, &self.cfg.search_presets, &self.cfg.plugins);
                        crate::file_colors::refresh(&mut self.cfg.file_colors, &self.cfg.search_presets, &self.cfg.plugins);
                        self.save_config();
                    }
                    A::GoTo(dir, name, new_tab) => {
                        if root_find { self.promote_standalone_find(&ctx); }
                        if new_tab {
                            self.open_new_tab(self.active, dir, Some(&name), true, None);
                        } else {
                            self.go(self.active, dir, Some(&name));
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    A::Feed(location, new_tab, marks) => {
                        if root_find { self.promote_standalone_find(&ctx); }
                        if new_tab {
                            self.open_new_tab(self.active, location.clone(), None, true, None);
                        } else {
                            self.go(self.active, location.clone(), None);
                        }
                        if !marks.is_empty() && self.atab().loc == location {
                            let marks: std::collections::HashSet<_> = marks.into_iter().collect();
                            self.atab_mut().entries.mark(|entry| Some(entry.full_path.as_ref().is_some_and(|path| marks.contains(path))));
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        if !root_find { s.hide(&ctx); }
                    }
                    A::GoToNested(hit, new_tab) => {
                        if root_find { self.promote_standalone_find(&ctx); }
                        let tx = self.bg_tx.clone();
                        let side = self.active;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let result = hit.stage(&AtomicBool::new(false));
                            let _ = tx.send(BgMsg::NestedPanel(side, new_tab, hit.member, result));
                            ctx.request_repaint();
                        });
                    }
                    A::ViewNested(hit) => {
                        let tx = self.bg_tx.clone();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let result = hit.read(&AtomicBool::new(false));
                            let _ = tx.send(BgMsg::NestedViewReady(hit.display_path(), result));
                            ctx.request_repaint();
                        });
                    }
                    A::View(origin, path) => {
                        match origin {
                            Location::Wfx{module,..}=>{
                                let path=path.to_string_lossy().into_owned();
                                let ignored=self.ignored.clone();
                                let plugin=module.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                                self.wfx_action(self.active,&module,move|session|{
                                    let (parent,name)=path.rsplit_once('\\').ok_or(std::io::ErrorKind::InvalidInput)?;
                                    let entry=crate::plugins::filesystem::list_session(session,&plugin,&format!("{parent}\\"),&ignored)?
                                        .into_iter().find(|e|e.name==name && !e.is_dir && !e.is_link()).ok_or(std::io::ErrorKind::NotFound)?;
                                    session.fetch_temp(&path,&entry,Some(false))
                                });
                            }
                            Location::Remote { conn, .. } => self.fetch_source(Source::Remote {
                                conn, path: path.to_string_lossy().into_owned(), is_dir: false, is_link: false,
                                size: 0, modified: None,
                            }, "view"),
                            Location::Archive { archive, .. } => {
                                if let Some(path) = self.extract_for_open(&archive, &path.to_string_lossy()) {
                                    self.open_viewer(path);
                                }
                            }
                            _ => self.open_viewer(path),
                        }
                        if self.dialog.is_some() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        }
                    }
                }
            }
            let history = s.history();
            if history != self.cfg.search_history {
                self.cfg.search_history = history;
                self.save_config();
            }
            if !root_find || self.standalone.is_some() { self.search = Some(s); }
        }
        if self.standalone.is_some() && self.dialog.is_none() && self.search.is_none()
            && self.viewers.is_empty() && self.comparisons.is_empty() && self.jobs.is_empty()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.poll_button_chains(&ctx);
        for action in std::mem::take(&mut self.tree_actions) {
            self.tree_action(&ctx, action);
        }
        let pending = std::mem::take(&mut self.pending);
        for cmd in pending {
            self.exec(&ctx, cmd);
        }
        if let Some(cmd) = self.take_held_context_menu(&ctx) {
            self.exec(&ctx, cmd);
        }
        let scale = self.dialog.as_ref().and_then(Dialog::interface_scale_preview).unwrap_or(self.cfg.interface_scale);
        if zoom != scale.factor() {
            ctx.set_zoom_factor(scale.factor());
        }
        // Publish the final target, including mouse clicks and commands from this frame.
        if self.focus != MainFocus::CommandLine {
            ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique("cmdline")));
        }
        win::PANEL_KEYS.store(self.standalone.is_none() && self.file_keys_active(&ctx), Ordering::Relaxed);
        if !self.steps.is_empty() {
            // Keep frames coming while a test script runs.
            ctx.request_repaint_after(self.step_at.saturating_duration_since(Instant::now()).max(Duration::from_millis(15)));
        }
        if !confirm_exit && ctx.input(|i| i.viewport().close_requested()) {
            if !self.wfx_background.is_empty(){
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.toast("Wait for the WFX transfer or cancel it before closing.");
                return;
            }
            self.size_cancel.store(true, Ordering::Relaxed);
            for progress in &self.dir_size_scans {
                progress.scan.cancel.cancel();
            }
            if self.standalone.is_none() && self.cfg.history_settings.save {
                self.cfg.directory_history = self.snapshot_directory_history(&self.cfg.history_settings);
            }
            if self.standalone.is_none() && self.cfg.history_settings.save_frequent {
                self.cfg.frequent_folders = self.snapshot_frequent_folders(self.cfg.history_settings.frequent_stored);
            }
            self.save_config();
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(button) = self.release_pointer.take() {
            let pos = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(Pos2::ZERO);
            raw_input.events.push(Event::PointerButton { pos, button, pressed: false, modifiers: Modifiers::NONE });
            raw_input.events.push(Event::PointerGone);
        }
        self.inject_steps(ctx, raw_input);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.pal.face.to_normalized_gamma_f32()
    }
}

// ---- free helpers ------------------------------------------------------------------------

fn startup_folder() -> Location {
    Location::fs(std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from))
}

fn disconnected_location_drive(location: &Location, disconnected: &[char]) -> Option<char> {
    let location = match location {
        Location::Results { origin: Some(origin), .. } => origin,
        _ => location,
    };
    location.drive_letter().filter(|letter| disconnected.contains(letter)).or_else(||
        location.logical_fs_path().and_then(vfs::path_drive_letter).filter(|letter| disconnected.contains(letter)))
}

pub(crate) fn shell_location(input: &str) -> Option<Location> {
    let input = input.trim().trim_matches('"');
    let label = input.strip_prefix("shell:").or_else(|| input.strip_prefix("::{"))?;
    if label.is_empty() { return None; }
    let title = win::places::entries().find_map(|(title, place)| {
        if let win::places::Place::Shell(id) = place && input.eq_ignore_ascii_case(id) { Some(title) } else { None }
    }).unwrap_or(label);
    Some(Location::Shell { title: title.into(), name: input.into(), parent: None })
}

fn operation_sound_due(categories: u16, completed: bool, elapsed: Duration, minimum_seconds: u64) -> bool {
    let audible = crate::operation_log::TRANSFER | crate::operation_log::DELETE | crate::operation_log::ARCHIVES;
    completed && categories & audible != 0 && elapsed >= Duration::from_secs(minimum_seconds)
}

#[test]
fn operation_sound_respects_job_type_duration_and_success() {
    let quick = Duration::from_secs(2);
    let adequate = Duration::from_secs(4);
    assert!(!operation_sound_due(crate::operation_log::TRANSFER, true, quick, 4));
    assert!(operation_sound_due(crate::operation_log::TRANSFER, true, adequate, 4));
    assert!(operation_sound_due(crate::operation_log::ARCHIVES, true, adequate, 4));
    assert!(!operation_sound_due(crate::operation_log::FOLDERS, true, adequate, 4));
    assert!(!operation_sound_due(crate::operation_log::DELETE, false, adequate, 4));
}

fn hotlist_command(command: &str) -> bool {
    let head = command.get(..3).unwrap_or("");
    head.eq_ignore_ascii_case("cm_") || head.eq_ignore_ascii_case("em_")
        || crate::buttonbar::parameterized(command).is_some()
}

fn hotlist_path(value: &str) -> &str {
    if value.get(..3).is_some_and(|head| head.eq_ignore_ascii_case("cd ")) {
        value[3..].trim()
    } else {
        value
    }
}

fn hotlist_items(entries: &[crate::config::HotlistEntry]) -> Vec<PopupItem> {
    let mut items = Vec::new();
    let mut index = 0;
    while let Some(entry) = entries.get(index) {
        index += 1;
        if let Some(title) = entry.submenu() {
            let first = index;
            let mut depth = 1;
            while let Some(nested) = entries.get(index) {
                if nested.submenu().is_some() {
                    depth += 1;
                } else if nested.closes_submenu() {
                    depth -= 1;
                    if depth == 0 { break; }
                }
                index += 1;
            }
            items.push(PopupItem::new(title, "›", Cmd::HotlistSubmenu(entries[first..index].to_vec())));
            index += 1;
        } else if entry.separator() {
            items.push(PopupItem::separator());
        } else if !entry.path.is_empty() || !entry.target.is_empty() {
            let command = if entry.target.is_empty() && !hotlist_command(&entry.path) && !entry.path.ends_with("\\:") {
                Cmd::GotoPath(hotlist_path(&entry.path).to_owned())
            } else {
                Cmd::ApplyHotlist(entry.clone())
            };
            items.push(PopupItem::new(&entry.name, &entry.path, command));
        }
    }
    items
}

fn directory_candidate(path: &Path) -> bool {
    match path.metadata() {
        Ok(meta) => meta.is_dir(),
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

/// Keys that type a character into the quick search box rather than run a command.
fn is_typing_key(key: Key) -> bool {
    letter_of(key).is_some()
        || matches!(
            key,
            Key::Minus
                | Key::Period
                | Key::Comma
                | Key::Semicolon
                | Key::Quote
                | Key::Slash
                | Key::Backslash
                | Key::OpenBracket
                | Key::CloseBracket
                | Key::Backtick
                | Key::Equals
                | Key::Plus
                | Key::Colon
                | Key::Pipe
                | Key::Questionmark
                | Key::Exclamationmark
                | Key::OpenCurlyBracket
                | Key::CloseCurlyBracket
        )
}

pub(crate) fn letter_of(key: Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

/// Splits a command line into the program and the raw argument string.
pub fn split_program(line: &str) -> (String, &str) {
    let line = line.trim();
    let quotes = line.bytes().take_while(|&b| b == b'"').count();
    let (opening, rest) = line.split_at(quotes);
    if !opening.is_empty()
        && let Some((program, tail)) = rest.split_once('"')
        && let Some(args) = tail.strip_prefix(&opening[1..])
    {
        return (program.to_string(), args.trim_start());
    }
    match line.find(char::is_whitespace) {
        Some(i) => (line[..i].to_string(), line[i + 1..].trim_start()),
        None => (line.to_string(), ""),
    }
}

/// Interprets the target text of the copy/move dialog.
fn parse_target(text: &str, src_dir: Option<&Path>, n_sources: usize, packers: Option<&crate::plugins::packer::Packers>) -> Result<(Dest, String), String> {
    let t = vfs::expand_env(text.trim().trim_matches('"'));
    if t.is_empty() {
        return Err("No target specified.".into());
    }
    let absolute = t.starts_with("\\\\") || (t.len() >= 2 && t.as_bytes()[1] == b':');
    let full = if absolute {
        PathBuf::from(&t)
    } else {
        match src_dir {
            Some(d) => vfs::resolve_input_path(d, &t),
            None => return Err("A relative target needs a source directory.".into()),
        }
    };
    let ends_sep = t.ends_with('\\') || t.ends_with('/');
    // A path that runs through an existing archive file targets the archive.
    let mut acc = PathBuf::new();
    let comps: Vec<_> = full.components().collect();
    for (i, c) in comps.iter().enumerate() {
        acc.push(c.as_os_str());
        if i + 1 < comps.len() && acc.is_file() && (crate::archive::is_archive_name(&acc.to_string_lossy())
            || packers.is_some_and(|packers| packers.has_registered_packer(&acc)))
        {
            let mut rest: Vec<String> = comps[i + 1..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            let mut mask = "*.*".to_string();
            if rest.last().is_some_and(|l| crate::mask::has_wildcards(l)) {
                mask = rest.pop().unwrap();
            }
            return Ok((Dest::Archive { archive: acc, inner: rest.join("/") }, mask));
        }
    }
    if ends_sep || full.is_dir() {
        return Ok((Dest::Dir(vfs::normalize_dir(&full)), "*.*".into()));
    }
    let last = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = full.parent().map(Path::to_path_buf).unwrap_or_else(|| full.clone());
    if crate::mask::has_wildcards(&last) || n_sources == 1 {
        Ok((Dest::Dir(parent), last))
    } else {
        Ok((Dest::Dir(full), "*.*".into()))
    }
}

fn save_png(path: &Path, img: &egui::ColorImage) -> image::ImageResult<()> {
    let [w, h] = img.resolution();
    let mut buf = Vec::with_capacity(w * h * 4);
    for c in img.pixels() {
        buf.extend_from_slice(&c.to_srgba_unmultiplied());
    }
    image::save_buffer(path, &buf, w as u32, h as u32, image::ColorType::Rgba8)
}

pub fn setup_font_style(ctx: &egui::Context, size: f32) {
    use egui::{FontId, TextStyle};
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(size - 2.0)),
            (TextStyle::Body, FontId::proportional(size)),
            (TextStyle::Button, FontId::proportional(size)),
            (TextStyle::Heading, FontId::proportional(size + 4.0)),
            (TextStyle::Monospace, FontId::monospace(size)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 2.0);
        style.spacing.interact_size.y = 20.0;
        style.spacing.menu_margin = egui::Margin::same(3);
        style.interaction.tooltip_delay = 0.6;
        style.spacing.scroll = egui::style::ScrollStyle::solid();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    mod large_directory_performance;
    mod listing_regressions;

    #[test]
    fn local_batches_survive_navigation_history_and_filtered_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("Большая папка");
        std::fs::create_dir(&large).unwrap();
        for i in 0..LOCAL_BATCH + 1 {
            std::fs::write(large.join(format!("файл{i}.txt")), []).unwrap();
        }
        let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Brief);
        let side = app.active;
        let root = app.atab().loc.clone();
        let location = Location::fs(large);
        let wait = |app: &mut App| {
            let started = Instant::now();
            while app.atab().loading.is_some() {
                assert!(started.elapsed().as_secs() < 15);
                app.poll_background(&ctx);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        app.go(side, location.clone(), None);
        let tab = app.atab();
        assert_eq!(tab.loading.as_ref(), Some(&location));
        let cancel = tab.listing_cancel.clone().unwrap();
        let (tab_id, generation, order) = (tab.id, tab.listing_generation, tab.sort_order(false));
        app.go(side, root.clone(), None);
        assert!(cancel.load(Ordering::Relaxed));
        app.go(side, location.clone(), Some("файл10.txt"));
        // Even a result queued just before cancellation must lose to the new request.
        app.bg_tx.send(BgMsg::Listed(Listed {
            tab_id, generation, loc: location.clone(), focus: None, target: ListingTarget::Navigate(None),
            opts: app.list_opts(), listing: Ok((Vec::new(), None)), resolved: None, order: Some(order), branch: None,
        })).unwrap();
        wait(&mut app);
        assert_eq!(app.atab().entries.len(), LOCAL_BATCH + 2);
        assert_eq!(app.atab().cursor_entry().unwrap().name, "файл10.txt");
        assert_eq!(app.atab().entries[3].name, "файл2.txt");
        let index = app.atab().cursor;
        app.atab_mut().toggle(index);
        app.atab_mut().set_search_text("файл2".into(), Default::default());
        app.refresh(side);
        assert!(app.atab().loading.is_some());
        wait(&mut app);
        assert_eq!(app.atab().stats().sel_files, 0);
        app.atab_mut().set_search_text(String::new(), Default::default());
        assert_eq!(app.atab().stats().sel_files, 1);
        app.history_step(side, -1);
        assert_eq!(app.atab().loc, root);
        app.history_step(side, 1);
        assert!(app.atab().loading.is_some());
        wait(&mut app);
        assert_eq!(app.atab().loc, location);
        assert_eq!(app.atab().stats().total_files, LOCAL_BATCH + 1);
    }

    #[test]
    fn wcx_registered_extension_opens_browses_extracts_and_tests_unicode_members() {
        use crate::plugins::{Kind, Plugin, tests::build_fixture};

        let dir = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let module = dir.path().join("Demo.wcx64");
        std::fs::copy(build_fixture(dir.path()), &module).unwrap();
        let archive = dir.path().join("архив.MCD");
        std::fs::write(&archive, "папка\\\nпапка\\файл Ⅳ.txt\nother.txt\ndeferred.txt\n").unwrap();
        let mut plugin = Plugin::new(module, Kind::Packer, true);
        plugin.archive_extension = ".mcd".into();
        let mut ini = crate::ini::Ini::default();
        crate::plugins::write(&mut ini, std::slice::from_ref(&plugin));
        assert_eq!(crate::plugins::read(&ini), [plugin.clone()]);
        let mut cfg = Config {
            file: dir.path().join("mcommander.ini"),
            plugins: vec![plugin.clone()],
            ..Default::default()
        };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = vec![target.path().to_string_lossy().into_owned()];
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        let wait_for = |app: &mut App, name: &str| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while app.atab().index_of(name).is_none() {
                app.poll_background(&ctx);
                assert!(Instant::now() < deadline, "Missing {name} in {:?}", app.atab().loc);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(&mut app, "архив.MCD");
        let row = app.atab().index_of("архив.MCD").unwrap();
        app.atab_mut().set_cursor(row);
        app.exec(&ctx, Cmd::Open);
        wait_for(&mut app, "папка");
        assert!(matches!(&app.atab().loc, Location::Archive { archive: path, inner } if *path == archive && inner.is_empty()));
        let row = app.atab().index_of("папка").unwrap();
        app.atab_mut().set_cursor(row);
        app.exec(&ctx, Cmd::Open);
        wait_for(&mut app, "файл Ⅳ.txt");
        let row = app.atab().index_of("файл Ⅳ.txt").unwrap();
        let source = app.source_at(app.active, row).unwrap();
        assert_eq!(crate::quick_preview::read_sample(&source, 3, &Arc::default(), &app.zips.packers).unwrap(), b"sam");
        app.start_job(OpRequest {
            kind: OpKind::Copy, sources: vec![source], dest: Some(Dest::Dir(target.path().to_owned())),
            mask: "*.*".into(),
        });
        let progress = |app: &App| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let progress = app.jobs.last().unwrap().progress();
                if progress.finished { return progress; }
                assert!(Instant::now() < deadline, "WCX job stalled");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(progress(&app).errors.is_empty());
        let extracted = target.path().join("файл Ⅳ.txt");
        assert_eq!(std::fs::read(&extracted).unwrap(), b"sample");
        assert_eq!(app.zips.packers.test(&archive).unwrap(), 3);
        let deferred = Source::Archive { archive: archive.clone(), inner: "deferred.txt".into(), is_dir: false };
        assert_eq!(crate::quick_preview::read_sample(&deferred, 6, &Arc::default(), &app.zips.packers).unwrap(), b"sample");
        let packed = target.path().join("новый.mcd");
        for expected_to_succeed in [true, false] {
            app.start_job(OpRequest {
                kind: OpKind::Pack { archive: packed.clone(), move_files: false, settings: Default::default() },
                sources: vec![Source::Fs(extracted.clone())], dest: None, mask: "*.*".into(),
            });
            let result = progress(&app);
            assert_eq!(result.errors.is_empty(), expected_to_succeed, "{:?}", result.errors);
            assert_eq!(std::fs::read(&extracted).unwrap(), b"sample");
            let index = app.zips.packers.open(&packed, None).unwrap();
            assert_eq!(index.items[0].path, "файл Ⅳ.txt");
        }
        let incomplete = target.path().join("неполный.mcd");
        let input = target.path().join("другой.txt");
        std::fs::write(&input, b"seven!!").unwrap();
        let sources = vec![input.clone()];
        let members = crate::archive::expand_sources(&sources, "").unwrap();
        let cancel = AtomicBool::new(true);
        assert_eq!(
            app.zips.packers.create(&incomplete, &sources, &members, &cancel).unwrap_err().kind(),
            std::io::ErrorKind::Interrupted,
        );
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(app.zips.packers.create(&incomplete, &sources, &members, &cancel).is_err());
        assert!(!incomplete.exists());
        assert_eq!(std::fs::read(&input).unwrap(), b"seven!!");

        let bad = dir.path().join("bad.mcd");
        std::fs::write(&bad, "..\\escape.txt\n").unwrap();
        assert_eq!(app.zips.packers.open(&bad, None).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        let builtin = dir.path().join("data.zip");
        plugin.archive_extension = "zip".into();
        assert!(!crate::plugins::packer::Packers::new(&[plugin], &app.cfg.file).handles(&builtin));
    }

    #[test]
    fn enabled_wfx_is_visible_in_network_and_navigates_without_local_file_operations() {
        use crate::plugins::{Kind, Plugin, tests::build_fixture};

        let dir = tempfile::tempdir().unwrap();
        let dll = build_fixture(dir.path());
        let module = dir.path().join("sftpplug.wfx64");
        std::fs::copy(dll, &module).unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), ..Default::default() };
        let tc = tempfile::tempdir().unwrap();
        std::fs::write(tc.path().join("sftpplug.ini"), "[Server.andrei]\r\nserver=example.invalid\r\n").unwrap();
        cfg.imported_from = Some(tc.path().join("wincmd.ini").display().to_string());
        std::fs::write(&cfg.file, "").unwrap();
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        cfg.plugins = vec![Plugin::new(module.clone(), Kind::FileSystem, true),
            Plugin::new(dir.path().join("Disabled.wfx64"), Kind::FileSystem, false)];
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        let wait = |app: &mut App, done: fn(&Tab) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !done(app.tab(Side::Right)) {
                assert!(Instant::now() < deadline, "WFX listing stalled in {:?}", app.atab().loc);
                app.poll_background(&ctx);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        app.exec(&ctx, Cmd::BrowseNetwork(Side::Right));
        wait(&mut app, |tab| tab.index_of("Fixture filesystem").is_some());
        assert_eq!(app.active, Side::Right);
        assert!(app.atab().entries.iter().all(|entry| !entry.is_parent));
        assert!(app.atab().entries.iter().any(|entry| matches!(entry.navigation(),
            Some(Location::Shell { name, .. }) if name == win::places::LOCAL_NETWORK)));
        assert!(app.atab().index_of("Disabled").is_none());
        let root = app.atab().index_of("Fixture filesystem").unwrap();
        app.atab_mut().set_cursor(root);
        app.exec(&ctx, Cmd::Open);
        wait(&mut app, |tab| tab.index_of("cache").is_some());
        assert!(app.atab().entries[0].is_parent);
        assert!(matches!(&app.atab().loc, Location::Wfx { module: path, dir, .. } if **path == module && dir == "\\"));
        let profile_icon = |app: &App| {
            let index = app.atab().index_of("Server.andrei").unwrap();
            app.wfx.icon(&module, "\\", &app.atab().entries[index], &ctx)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while profile_icon(&app).is_none() {
            assert!(Instant::now() < deadline, "Missing initial profile icon");
            std::thread::sleep(Duration::from_millis(5));
        }
        let file = app.atab().index_of("данные.txt").unwrap();
        app.atab_mut().set_cursor(file);
        app.exec(&ctx, Cmd::MkDir);
        assert!(matches!(&app.dialog, Some(Dialog::Input { kind: InputKind::MkDir, text, init: true, .. }) if text == "данные"));
        app.dialog = None;
        app.wfx_mkdir(Side::Right, vec!["New connection".into()]);
        wait(&mut app, |tab| tab.index_of("New connection").is_some());
        for (name, kind, title, label) in [
            ("Server.andrei", 2, "SFTP password", "Password"),
            ("file.tmp", 7, "Quick Connection", "Host"),
        ] {
            let index = app.atab().index_of(name).expect("missing WFX connection");
            app.atab_mut().set_cursor(index);
            app.exec(&ctx, Cmd::Open);
            let deadline = Instant::now() + Duration::from_secs(8);
            let request = loop {
                app.poll_background(&ctx);
                if let Some(request) = app.wfx_requests.pop_front() { break request; }
                assert!(Instant::now() < deadline, "WFX did not request {label}");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!((request.kind, request.title.as_str(), request.message.as_str()), (kind, title, label));
            assert!(request.text.is_empty());
            // While the worker waits for input, a refresh must keep the previous icon.
            let icon = profile_icon(&app).expect("Lost the profile icon during login");
            assert_eq!(profile_icon(&app), Some(icon));
            request.reply.send(Some("fixture.invalid".into())).unwrap();
            wait(&mut app, |tab| tab.index_of("вложенный.txt").is_some());
            assert_eq!(app.wfx_connection().unwrap().1.as_ref(), "\\cache");
            app.exec(&ctx, if kind == 2 { Cmd::FtpDisconnect } else { Cmd::Parent });
            wait(&mut app, |tab| tab.index_of("cache").is_some());
            assert_eq!(app.atab().cursor_entry().unwrap().name, "cache");
            if kind == 7 {
                assert_eq!(app.wfx_connection().unwrap().1.as_ref(), "\\cache");
                app.exec(&ctx, Cmd::FtpDisconnect);
                let deadline = Instant::now() + Duration::from_secs(8);
                while app.dialog.is_some() {
                    app.poll_background(&ctx);
                    assert!(Instant::now() < deadline, "Disconnect stalled");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert!(app.wfx_connection().is_none());
        }
        let folder = app.atab().index_of("cache").unwrap();
        app.atab_mut().set_cursor(folder);
        app.exec(&ctx, Cmd::Open);
        wait(&mut app, |tab| tab.index_of("вложенный.txt").is_some());
        assert!(app.atab().loc.fs_path().is_none());
        let file = app.atab().index_of("вложенный.txt").unwrap();
        assert!(app.source_at(Side::Right, file).is_none());
        app.exec(&ctx, Cmd::Parent);
        wait(&mut app, |tab| tab.cursor_entry().is_some_and(|entry| entry.name == "cache"));
        app.exec(&ctx, Cmd::Parent);
        wait(&mut app, |tab| tab.cursor_entry().is_some_and(|entry| entry.name == "Fixture filesystem"));
        assert_eq!(app.atab().loc, Location::Network(None));
        assert!(app.atab().index_of("..").is_none());
        app.cfg.plugins[0].enabled = false;
        app.refresh_network_plugins();
        wait(&mut app, |tab| tab.loading.is_none());
        assert!(app.atab().index_of("Fixture filesystem").is_none());
    }

    #[test]
    fn keyboard_context_menu_handles_releases_consumed_by_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), separate_tree: 1, ..Default::default() };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);

        for tree_focus in [false, true] {
            app.focus = if tree_focus { MainFocus::Tree } else { MainFocus::Panel };
            for (key, modifiers, extended) in [
                (Key::Menu, Modifiers::NONE, false),
                (Key::Menu, Modifiers::SHIFT, true),
                (Key::F10, Modifiers::SHIFT, true),
            ] {
                let key_event = |pressed| Event::Key {
                    key, physical_key: Some(key), pressed, repeat: false, modifiers: if pressed { modifiers } else { Modifiers::NONE },
                };
                let press = vec![
                    Event::ModifiersChanged(modifiers),
                    key_event(true),
                    key_event(true),
                    Event::ModifiersChanged(Modifiers::NONE),
                ];
                // The shell consumes the first release. The next press must still open exactly one menu.
                let mut next_press = press.clone();
                next_press.push(key_event(false));
                for events in [press, next_press] {
                    ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| {
                        app.handle_input(&ctx, &[]);
                    }).textures_delta.clear();

                    if tree_focus {
                        assert_eq!(std::mem::take(&mut app.tree_actions), [TreeAction::ContextMenu { at: None, extended }]);
                        assert!(app.pending.is_empty());
                    } else {
                        assert_eq!(std::mem::take(&mut app.pending), [Cmd::ContextMenu { extended }]);
                        assert!(app.tree_actions.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn occupied_space_uses_cursor_or_marks_but_never_parent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        let file = dir.path().join("file");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, b"A").unwrap();
        std::fs::write(folder.join("large"), [0; 8192]).unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), ..Default::default() };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let mut app = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), cfg, opts);
        app.atab_mut().cursor = app.atab().index_of("file").unwrap();
        app.occupied_space();
        assert!(matches!(app.dialog.take(), Some(Dialog::Occupied { what, .. }) if Path::new(&what) == file));
        let i = app.atab().index_of("folder").unwrap();
        app.atab_mut().entries.set_selected(i, true);
        app.occupied_space();
        assert!(matches!(app.dialog.take(), Some(Dialog::Occupied { what, .. }) if Path::new(&what) == folder));
        app.atab_mut().entries.set_selected(i, false);
        app.atab_mut().cursor = 0;
        assert!(app.atab().entries[0].is_parent);
        app.occupied_space();
        assert!(app.dialog.is_none());
        let totals = vfs::occupied_space(&[folder, file], Some(dir.path()), &AtomicBool::new(false), &Default::default());
        assert_eq!((totals.bytes, totals.files, totals.dirs), (8193, 2, 1));
        assert!(!totals.incomplete());
    }

    #[test]
    fn folder_size_badge_follows_the_scan_and_escape_clears_it() {
        use crate::config::ViewMode;

        let dir = tempfile::tempdir().unwrap();
        for name in ["first", "second"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let (mut app, ctx) = crate::ui::tests::test_app(dir.path(), ViewMode::Brief);
        app.active = Side::Left;
        let tab = app.atab();
        let [first, second] = ["first", "second"].map(|name| tab.index_of(name).unwrap());
        let scan = Arc::new(DirSizeScan {
            tab_id: tab.id, loaded_at: tab.loaded_at, cancel: Arc::default(),
        });
        app.dir_size_scans.push(DirSizeProgress { scan: scan.clone(), current: Some("first".into()) });
        app.atab_mut().cursor = first;
        let badge = |app: &mut App, view| {
            app.atab_mut().view = view;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 620.0))),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(input, |ui| crate::ui::draw(app, ui));
            frame.textures_delta.clear();
            let badges: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle) if circle.stroke.color == egui::Color32::from_gray(250)
                    && circle.fill == egui::Color32::TRANSPARENT
                    && shape.clip_rect.contains(circle.center) => {
                        let max_radius = if view == ViewMode::Thumbs { 8.0 } else { 5.5 };
                        assert!(circle.radius + circle.stroke.width <= max_radius, "{view:?}: {circle:?}");
                        Some(circle.center)
                    }
                _ => None,
            }).collect();
            assert!(badges.len() <= 1, "{view:?}: {badges:?}");
            assert!(badges.iter().all(|pos| app.list_rects[Side::Left.index()].contains(*pos)));
            badges.first().copied()
        };
        let views = [ViewMode::Brief, ViewMode::Full, ViewMode::Thumbs];
        let before = views.map(|view| {
            let pos = badge(&mut app, view).expect("badge on first folder");
            let cell = app.cursor_rects[Side::Left.index()].unwrap();
            assert!(cell.contains(pos) && pos.y < cell.center().y, "{view:?}: {pos:?} in {cell:?}");
            if view == ViewMode::Thumbs {
                assert!(pos.x > cell.center().x);
            }
            pos
        });
        app.bg_tx.send(BgMsg::DirSize {
            scan: scan.clone(), index: first, name: "first".into(), size: Some(vfs::DirectorySize::Complete(12)), next: Some("second".into()),
        }).unwrap();
        app.poll_background(&ctx);
        assert_eq!(app.atab().entries[first].dir_size, Some(vfs::DirectorySize::Complete(12)));
        for (view, previous) in views.into_iter().zip(before) {
            let next = badge(&mut app, view).expect("badge on second folder");
            assert_ne!(next, previous, "{view:?}");
        }
        let events = vec![Event::Key {
            key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE,
        }];
        ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| app.handle_input(&ctx, &[])).textures_delta.clear();
        assert!(scan.cancel.is_cancelled() && app.dir_size_scans.is_empty());

        app.bg_tx.send(BgMsg::DirSize {
            scan, index: second, name: "second".into(), size: Some(vfs::DirectorySize::Complete(42)), next: None,
        }).unwrap();
        app.poll_background(&ctx);
        assert_eq!(app.atab().entries[second].dir_size, None);
        assert!(badge(&mut app, ViewMode::Brief).is_none());
    }

    #[test]
    fn open_drive_menu_updates_when_an_inactive_drive_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), ..Default::default() };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        app.drives = ['D', 'E'].map(|letter| win::DriveInfo { letter, kind: win::DriveKind::Fixed }).to_vec();
        app.tab_mut(Side::Left).loc = Location::Fs(r"D:\folder".into());
        // Simulate requests still in flight at the moment the popup opens.
        let requested = Instant::now();
        app.drive_requested.extend(['D', 'E'].map(|letter| (letter, requested)));
        app.open_drive_menu(Side::Left);
        let popup = app.popup.as_ref().unwrap();
        let opened = popup.opened;
        assert_eq!(popup.sel, 0);
        assert_eq!(popup.items[1].label.trim_end(), "e:");

        app.bg_tx.send(BgMsg::DriveInfo { letter: 'E', requested, label: Some("Works".into()), space: Some((1024, 4096)) }).unwrap();
        app.poll_background(&ctx);

        let popup = app.popup.as_ref().unwrap();
        assert_eq!(popup.opened, opened);
        assert_eq!(popup.sel, 0);
        assert_eq!(popup.items[1].label, "e:  Works");
        assert_eq!(popup.items[1].detail, "1 k free");
        assert_eq!(popup.items[1].cmd, Some(Cmd::GotoDrive(Side::Left, 'E')));
        assert_eq!(app.atab().loc.drive_letter(), Some('D'));
    }

    #[test]
    #[ignore = "temporarily assigns a free Windows drive letter to a test folder"]
    fn disconnected_drive_is_removed_from_the_live_windows_snapshot() {
        use windows::Win32::Storage::FileSystem::{
            DefineDosDeviceW, DDD_EXACT_MATCH_ON_REMOVE, DDD_NO_BROADCAST_SYSTEM, DDD_REMOVE_DEFINITION,
        };
        use windows::core::PCWSTR;

        struct TestDrive {
            name: Vec<u16>,
            path: Vec<u16>,
        }
        impl Drop for TestDrive {
            fn drop(&mut self) {
                let _ = unsafe { DefineDosDeviceW(
                    DDD_EXACT_MATCH_ON_REMOVE | DDD_NO_BROADCAST_SYSTEM | DDD_REMOVE_DEFINITION,
                    PCWSTR(self.name.as_ptr()), PCWSTR(self.path.as_ptr()),
                ) };
            }
        }

        let mounted = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let letter = ('U'..='Z').rev().find(|letter| !win::drives().iter().any(|drive| drive.letter == *letter))
            .expect("A free test drive letter is required");
        let name = format!("{letter}:");
        std::fs::write(mounted.path().join("on-the-test-drive.txt"), b"fixture").unwrap();
        let drive = TestDrive { name: win::wide(&name), path: win::wide_path(mounted.path()) };
        unsafe {
            DefineDosDeviceW(DDD_NO_BROADCAST_SYSTEM, PCWSTR(drive.name.as_ptr()), PCWSTR(drive.path.as_ptr())).unwrap();
        }
        let location = Location::fs(format!("{name}\\"));
        assert!(win::drives().iter().any(|drive| drive.letter == letter));
        assert!(location.fs_path().unwrap().join("on-the-test-drive.txt").exists());
        let mut cfg = Config { file: local.path().join("mcommander.ini"), ..Default::default() };
        cfg.left.tabs = vec![local.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        app.go(Side::Right, location, None);
        assert!(app.tab(Side::Right).index_of("on-the-test-drive.txt").is_some());

        drop(drive);
        assert!(win::drives().iter().all(|drive| drive.letter != letter));
        app.drives_at = Instant::now() - Duration::from_secs(3);
        app.poll_drives(&ctx, false);

        assert_eq!(app.tab(Side::Right).loc, Location::fs(local.path()));
        assert!(app.tab(Side::Right).index_of("on-the-test-drive.txt").is_none());
        assert_eq!(app.tab(Side::Left).loc, Location::fs(local.path()));
        assert!(app.drives.iter().all(|drive| drive.letter != letter));
        assert_eq!(std::fs::read(mounted.path().join("on-the-test-drive.txt")).unwrap(), b"fixture");
    }

    #[test]
    fn bare_alt_focuses_menu_and_keeps_arrows_out_of_the_file_panel() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), b"test").unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), ..Default::default() };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        let render = |app: &mut App, keys: &[Key], raw: &[win::RawKey]| {
            let events = keys.iter().flat_map(|&key| [true, false].map(|pressed| Event::Key {
                key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE,
            })).collect();
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                app.handle_input(&ctx, raw);
                crate::ui::draw(app, ui);
                crate::ui::draw_popup(app, &ctx);
                for cmd in std::mem::take(&mut app.pending) {
                    app.exec(&ctx, cmd);
                }
            }).textures_delta.clear();
        };
        render(&mut app, &[], &[]);
        let original_cursor = app.atab().cursor;
        render(&mut app, &[], &[win::RawKey::MENU_TOGGLE]);
        assert_eq!(app.menu_focus, Some(0));
        assert!(app.popup.is_none());

        render(&mut app, &[Key::ArrowRight], &[]);
        assert_eq!(app.menu_focus, Some(1));
        assert!(app.popup.is_none());
        render(&mut app, &[Key::ArrowDown], &[]);
        assert_eq!(app.popup.as_ref().and_then(|popup| popup.menu), Some(1));
        render(&mut app, &[Key::ArrowRight], &[]);
        assert_eq!(app.popup.as_ref().and_then(|popup| popup.menu), Some(2));
        render(&mut app, &[Key::Escape], &[]);
        assert!(app.menu_focus.is_none());
        assert!(app.popup.is_none());
        assert_eq!(app.atab().cursor, original_cursor);

        render(&mut app, &[Key::F10], &[]);
        assert_eq!(app.menu_focus, Some(0));
        render(&mut app, &[], &[win::RawKey::MENU_TOGGLE]);
        assert!(app.menu_focus.is_none());
        render(&mut app, &[Key::ArrowDown], &[]);
        assert_ne!(app.atab().cursor, original_cursor);
    }

    #[test]
    fn native_keypad_and_clipboard_shortcuts_follow_focus_not_text_length() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config { file: dir.path().join("mcommander.ini"), ..Default::default() };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        let keys = [win::VK_NUM_PLUS, win::VK_NUM_MINUS, win::VK_NUM_STAR, win::VK_NUM_SLASH, 0x43, 0x58, 0x56]
            .map(|vk| win::RawKey { vk, ctrl: matches!(vk, 0x43 | 0x58 | 0x56), shift: false, alt: false });
        app.focus = MainFocus::CommandLine;
        ctx.run_ui(Default::default(), |ui| {
            assert!(!app.file_keys_active(&ctx));
            app.handle_input(&ctx, &keys);
            crate::ui::draw(&mut app, ui);
        }).textures_delta.clear();
        assert!(app.pending.is_empty());
        assert_eq!(app.cmdline, "+-*/");
        app.focus = MainFocus::Panel;
        ctx.run_ui(Default::default(), |_| {
            assert!(app.file_keys_active(&ctx));
            app.handle_input(&ctx, &keys);
        }).textures_delta.clear();
        assert_eq!(app.pending, [Cmd::SelectGroup, Cmd::UnselectGroup, Cmd::InvertSelection, Cmd::RestoreSelection,
                                 Cmd::ClipCopy, Cmd::ClipCut, Cmd::ClipPaste]);
    }

    #[test]
    fn native_shift_delete_opens_permanent_confirmation_in_the_file_panel() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep.txt");
        std::fs::write(&path, b"Keep me until confirmed").unwrap();
        let mut cfg = Config {
            file: dir.path().join("mcommander.ini"),
            use_recycle_bin: true,
            confirm_delete: true,
            ..Default::default()
        };
        cfg.left.tabs = vec![dir.path().to_string_lossy().into_owned()];
        cfg.right.tabs = cfg.left.tabs.clone();
        let opts = Options { config: cfg.file.clone(), left: None, right: None, steps: Default::default() };
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, opts);
        let index = app.atab().index_of("keep.txt").unwrap();
        app.atab_mut().set_cursor(index);
        let shift_delete = win::RawKey { vk: VK_DELETE.0, ctrl: false, shift: true, alt: false };
        let press = |app: &mut App| {
            ctx.run_ui(Default::default(), |_| app.handle_input(&ctx, &[shift_delete])).textures_delta.clear();
        };

        app.focus = MainFocus::CommandLine;
        press(&mut app);
        assert!(app.pending.is_empty());

        app.focus = MainFocus::Panel;
        press(&mut app);
        assert_eq!(app.pending.as_slice(), &[Cmd::DeleteNow]);
        for cmd in std::mem::take(&mut app.pending) {
            app.exec(&ctx, cmd);
        }
        assert!(matches!(&app.dialog, Some(Dialog::Confirm { title, action: ConfirmAction::Delete(_, false), .. }) if title == "Permanently delete"));
        assert!(app.jobs.is_empty());
        assert!(path.is_file());
    }

    #[test]
    fn program_splitting() {
        assert_eq!(split_program("code ."), ("code".to_string(), "."));
        assert_eq!(split_program("\"C:\\Program Files\\x.exe\" -a b"), ("C:\\Program Files\\x.exe".to_string(), "-a b"));
        assert_eq!(split_program("notepad"), ("notepad".to_string(), ""));
    }

    #[test]
    fn copy_targets() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir(d.join("sub")).unwrap();
        let (dest, mask) = parse_target(&format!("{}\\sub\\*.*", d.display()), None, 3, None).unwrap();
        assert_eq!(dest, Dest::Dir(d.join("sub")));
        assert_eq!(mask, "*.*");
        let (dest, mask) = parse_target(&format!("{}\\sub\\renamed.txt", d.display()), None, 1, None).unwrap();
        assert_eq!(dest, Dest::Dir(d.join("sub")));
        assert_eq!(mask, "renamed.txt");
        let (dest, _) = parse_target(&format!("{}\\newdir", d.display()), None, 2, None).unwrap();
        assert_eq!(dest, Dest::Dir(d.join("newdir")));
        let (dest, mask) = parse_target("sub\\*.bak", Some(d), 2, None).unwrap();
        assert_eq!(dest, Dest::Dir(d.join("sub")));
        assert_eq!(mask, "*.bak");
        // Into an archive.
        let zip = d.join("a.zip");
        crate::archive::rebuild(&zip, &|_| true, &[], &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let (dest, mask) = parse_target(&format!("{}\\inner\\*.*", zip.display()), None, 2, None).unwrap();
        assert_eq!(dest, Dest::Archive { archive: zip.clone(), inner: "inner".into() });
        assert_eq!(mask, "*.*");
    }

    #[test]
    fn compare_detects_first_difference() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"hello world").unwrap();
        std::fs::write(&b, b"hello there").unwrap();
        assert_eq!(compare_files(&a, &b).unwrap(), Some(6));
        std::fs::write(&b, b"hello world").unwrap();
        assert_eq!(compare_files(&a, &b).unwrap(), None);
        std::fs::write(&b, b"hello world!").unwrap();
        assert_eq!(compare_files(&a, &b).unwrap(), Some(11));
    }

}
