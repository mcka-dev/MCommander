//! Persistent settings (`%APPDATA%\MCommander\mcommander.ini`) and the
//! one-time import of an existing Total Commander configuration.

use crate::ini::Ini;
use crate::vfs::{SortColumn, SortSpec};
use std::path::{Path, PathBuf};

mod import_report;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterfaceScale(u16);

impl InterfaceScale {
    const MIN: i32 = 90;
    const MAX: i32 = 140;
    const STEP: i32 = 5;

    fn from_percent(percent: i32) -> Self {
        let percent = percent.clamp(Self::MIN, Self::MAX);
        Self((((percent + Self::STEP / 2) / Self::STEP) * Self::STEP) as u16)
    }

    pub(crate) fn stepped(self, direction: i32) -> Self {
        Self::from_percent(i32::from(self.0) + direction * Self::STEP)
    }

    pub(crate) fn percent(self) -> u16 {
        self.0
    }

    pub(crate) fn factor(self) -> f32 {
        f32::from(self.0) / 100.0
    }
}

impl Default for InterfaceScale {
    fn default() -> Self {
        Self(100)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickSearchMode {
    CtrlAlt = 0,
    Alt = 1,
    Letters = 2,
    LettersDialog = 3,
    Disabled = 4,
}

impl QuickSearchMode {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Alt,
            2 => Self::Letters,
            3 => Self::LettersDialog,
            4 => Self::Disabled,
            _ => Self::CtrlAlt,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CtrlAlt => "Ctrl+Alt+Letters",
            Self::Alt => "Alt+Letters",
            Self::Letters => "Letter only",
            Self::LettersDialog => "Letters, with search dialog",
            Self::Disabled => "Disabled",
        }
    }

    pub const ALL: [QuickSearchMode; 5] =
        [Self::CtrlAlt, Self::Alt, Self::Letters, Self::LettersDialog, Self::Disabled];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Full,
    Comments,
    Brief,
    Thumbs,
    Tree,
    Custom(usize),
}

impl ViewMode {
    pub(crate) fn detailed(self) -> bool {
        matches!(self, Self::Full | Self::Custom(_))
    }
}

#[derive(Clone, Debug)]
pub struct PanelConfig {
    pub tabs: Vec<String>,
    pub locked_tabs: std::collections::HashMap<usize, String>,
    pub tab_roots: std::collections::HashMap<usize, String>,
    pub tab_layouts: std::collections::HashMap<usize, (SortSpec, ViewMode)>,
    pub(crate) tab_sort_keys: std::collections::HashMap<usize, Vec<SortSpec>>,
    pub(crate) tab_modes: std::collections::HashMap<usize, crate::view_modes::ModeId>,
    pub active_tab: usize,
    pub sort: SortSpec,
    pub view: ViewMode,
}

#[derive(Clone, Debug)]
pub(crate) struct FolderTabSettings {
    pub show_single: bool,
    pub wrap: bool,
    pub equal_width: bool,
    pub limit_titles: bool,
    pub max_chars: usize,
    pub return_on_switch: bool,
    other_flags: i64,
}

impl Default for FolderTabSettings {
    fn default() -> Self {
        Self { show_single: false, wrap: false, equal_width: false, limit_titles: false,
            max_chars: 32, return_on_switch: true, other_flags: 0 }
    }
}

impl FolderTabSettings {
    fn apply(&mut self, ini: &Ini) {
        let section = "Configuration";
        if let Some(flags) = ini.get_i64(section, "DirTabOptions") {
            self.show_single = flags & 1 != 0;
            self.wrap = flags & 2 != 0;
            self.equal_width = flags & 4 != 0;
            self.limit_titles = flags & 8 != 0;
            self.other_flags = flags & !15;
        }
        if let Some(limit) = ini.get_i64(section, "DirTabLimit") {
            self.max_chars = limit.clamp(1, 255) as usize;
        }
        self.return_on_switch = ini.get_bool(section, "DirTabRevert", self.return_on_switch);
    }

    fn write(&self, ini: &mut Ini) {
        let flags = self.other_flags | i64::from(self.show_single) | (i64::from(self.wrap) << 1)
            | (i64::from(self.equal_width) << 2) | (i64::from(self.limit_titles) << 3);
        ini.set("Configuration", "DirTabOptions", flags);
        ini.set("Configuration", "DirTabLimit", self.max_chars);
        ini.set("Configuration", "DirTabRevert", i32::from(self.return_on_switch));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistorySettings {
    pub save: bool,
    pub newest_first: bool,
    pub shown: usize,
    pub stored: usize,
    pub thin: bool,
    pub milliseconds: u64,
    pub show_frequent: bool,
    pub save_frequent: bool,
    pub frequent_shown: usize,
    pub frequent_stored: usize,
    pub most_used_last: bool,
    pub icons: bool,
    pub font: String,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self { save: true, newest_first: true, shown: 26, stored: 200, thin: false, milliseconds: 5000,
            show_frequent: false, save_frequent: true, frequent_shown: 30, frequent_stored: 200,
            most_used_last: false, icons: false, font: "0".into() }
    }
}

impl HistorySettings {
    fn apply(&mut self, ini: &Ini) {
        let integer = |key| ini.get_i64("Configuration", key);
        if let Some(value) = integer("SaveHistory") { self.save = value != 0; }
        if let Some(value) = integer("ReverseHistory") { self.newest_first = value != 0; }
        if let Some(value) = integer("HistoryLen") { self.shown = value.clamp(1, 100) as usize; }
        if let Some(value) = integer("HistoryLenStored") { self.stored = value.clamp(1, 200) as usize; }
        if let Some(value) = integer("HistoryThinning") { self.thin = value != 0; }
        if let Some(value) = integer("HistoryThinningDelta") { self.milliseconds = value.clamp(0, 3_600_000) as u64; }
        if let Some(value) = integer("ShowFrequentlyUsed") { self.show_frequent = value != 0; }
        if let Some(value) = integer("SaveFrequentlyUsed").or_else(|| integer("SaveHistory")) { self.save_frequent = value != 0; }
        if let Some(value) = integer("FrequentlyUsedLen") { self.frequent_shown = value.clamp(1, 200) as usize; }
        if let Some(value) = integer("FrequentlyUsedLenStored") { self.frequent_stored = value.clamp(1, 10_000) as usize; }
        if let Some(value) = integer("ShowFrequentlyUsedMaxInMiddle") { self.most_used_last = value == 0; }
        if let Some(value) = integer("HistoryIcons") { self.icons = value != 0; }
        if let Some(font) = ini.get("Configuration", "HistoryFont") { self.font = font.to_owned(); }
    }

    fn read(ini: &Ini) -> Self {
        let mut settings = Self::default();
        settings.apply(ini);
        settings
    }
}

fn read_directory_history(ini: &Ini) -> [Vec<(String, bool)>; 2] {
    ["LeftHistory", "RightHistory"].map(|section| {
        let mut items: Vec<_> = ini.section(section).into_iter().flat_map(|section| &section.entries)
            .filter_map(|(key, value)| Some((key.parse::<usize>().ok()?, value))).collect();
        items.sort_unstable_by_key(|(index, _)| *index);
        items.into_iter().filter(|(_, path)| !path.trim().is_empty()).take(200).map(|(index, path)| {
            (path.to_owned(), ini.get_bool(section, &format!("Visible{index}"), true))
        }).collect()
    })
}

fn read_lister_fonts(ini: &Ini, mut fonts: [String; 3]) -> [String; 3] {
    for (index, family) in fonts.iter_mut().enumerate() {
        if let Some(value) = ini.get("Lister", &format!("Font{}", index + 1)) {
            *family = value.split(',').next().unwrap_or_default().trim().to_owned();
        }
    }
    fonts
}

impl PanelConfig {
    fn new(path: String) -> Self {
        PanelConfig { tabs: vec![path], locked_tabs: Default::default(), tab_roots: Default::default(),
            tab_layouts: Default::default(), tab_sort_keys: Default::default(), tab_modes: Default::default(), active_tab: 0, sort: SortSpec::default(), view: ViewMode::Full }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HotlistEntry {
    pub name: String,
    /// Source path or an explicit command.
    pub path: String,
    pub target: String,
}

impl HotlistEntry {
    pub fn path(name: impl Into<String>, path: impl Into<String>) -> Self {
        Self { name: name.into(), path: path.into(), target: String::new() }
    }

    pub fn separator(&self) -> bool {
        self.path.is_empty() && self.name == "-"
    }

    pub fn submenu(&self) -> Option<&str> {
        self.name.strip_prefix('-').filter(|name| self.path.is_empty() && !matches!(*name, "" | "-"))
    }

    pub fn closes_submenu(&self) -> bool {
        self.path.is_empty() && self.name == "--"
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub file: PathBuf,
    pub(crate) site_file: Option<PathBuf>,
    pub theme: ThemeMode,
    pub quick_search: QuickSearchMode,
    /// Quick search hides non-matching names (TC's QuickSearchAutoFilter, Ctrl+S).
    pub filter_while_searching: bool,
    /// Quick search text must match the start of names (TC's QuickSearchMatchBeginning).
    pub quick_search_beginning: bool,
    /// A typed dot must follow the text directly instead of meaning `*.`
    /// (TC's QuickSearchExactMatch).
    pub quick_search_exact_end: bool,
    /// Accept quick search text that matches nothing (TC's QuickSearchAllowNoMatch).
    pub quick_search_allow_no_match: bool,
    pub show_hidden: bool,
    pub show_system: bool,
    pub ignore_enabled: bool,
    pub ignore_text: String,
    pub dir_brackets: bool,
    pub use_recycle_bin: bool,
    pub confirm_delete: bool,
    pub(crate) confirm_protected_overwrite: bool,
    pub(crate) confirm_protected_delete: bool,
    pub(crate) confirm_nonempty_delete: bool,
    pub verify_copy: bool,
    pub(crate) preserve_folder_times: bool,
    pub(crate) unbuffered_large_copy: bool,
    pub(crate) copy_file_comments: bool,
    pub(crate) confirm_drag_transfer: bool,
    pub(crate) single_click_open: bool,
    pub(crate) rename_select_only_name: bool,
    pub(crate) operation_sound: String,
    pub(crate) operation_sound_seconds: u64,
    pub check_for_updates: bool,
    pub operation_log: crate::operation_log::Settings,
    pub refresh: crate::watch::Settings,
    pub lister_code_page: Option<u32>,
    pub(crate) lister: crate::viewer::Preferences,
    pub(crate) lister_fonts: [String; 3],
    pub(crate) shortcuts: Vec<crate::shortcuts::Shortcut>,
    pub(crate) aliases: Vec<(String, String)>,
    pub space_calculates_dirs: bool,
    pub num_plus_selects_dirs: bool,
    /// Total Commander's mouse mode: the right button selects files and
    /// holding it opens the context menu (false = Explorer style).
    pub right_button_select: bool,
    /// How long the right button must be held for the context menu (ms).
    pub popup_delay_ms: u32,
    pub editor: String,
    pub viewer: String,
    pub view_external_by_default: bool,
    pub view_selected: bool,
    pub(crate) associations: Vec<crate::associations::Rule>,
    pub(crate) association_extra_actions: bool,
    pub(crate) tool_profiles: Ini,
    pub(crate) language: crate::language::Language,
    pub(crate) main_menu_file: String,
    pub(crate) file_colors: Vec<crate::file_colors::Rule>,
    pub(crate) file_colors_enabled: bool,
    pub terminal: String,
    pub font_family: String,
    pub font_size: f32,
    pub interface_scale: InterfaceScale,
    pub show_toolbar: bool,
    pub show_drive_buttons: bool,
    pub(crate) two_drive_bars: bool,
    pub(crate) flat_drive_bar: bool,
    pub(crate) flat_interface: bool,
    pub(crate) clickable_path: bool,
    pub(crate) show_file_icons: bool,
    pub(crate) show_overlay_icons: bool,
    pub(crate) show_file_tooltips: bool,
    pub(crate) show_long_names: bool,
    pub(crate) lowercase_short_names: bool,
    pub(crate) show_drive_combo: bool,
    pub(crate) show_path: bool,
    pub(crate) show_column_headers: bool,
    pub(crate) show_folder_tabs: bool,
    pub(crate) show_path_buttons: bool,
    pub show_middle_bar: bool,
    pub show_cmdline: bool,
    pub show_fkeys: bool,
    pub show_status: bool,
    /// Widths of the Ext, Size, Date and Attr columns; Name takes the rest.
    pub columns: [f32; 4],
    pub(crate) panel_formats: crate::panel_format::Settings,
    pub(crate) thumbnails: crate::thumbs::Settings,
    pub(crate) directory_sort: crate::vfs::DirectorySort,
    pub(crate) column_sets: Vec<crate::custom_columns::Set>,
    pub(crate) view_modes: crate::view_modes::Settings,
    pub(crate) plugins: Vec<crate::plugins::Plugin>,
    pub(crate) external_packers: crate::archive::external::Profiles,
    /// Left panel share of the width (0..1).
    pub divider: f32,
    pub stacked_panels: bool,
    pub sync_change_dir_mode: u8,
    pub stacked_divider: f32,
    /// Separate folder trees: 0 none, 1 one for the active panel, 2 one per panel.
    pub separate_tree: u8,
    /// Width of a separate tree (points).
    pub tree_width: f32,
    /// The panel follows the cursor of a separate tree (after a short rest).
    pub tree_follows_cursor: bool,
    pub window: Option<[f32; 4]>,
    pub maximized: bool,
    pub left: PanelConfig,
    pub right: PanelConfig,
    pub active_right: bool,
    pub save_directories: bool,
    pub save_panels: bool,
    pub save_command_lines: bool,
    pub(crate) auto_complete_paths: bool,
    pub(crate) complete_tab: i64,
    pub hotlist: Vec<HotlistEntry>,
    pub cmd_history: Vec<String>,
    pub select_history: Vec<String>,
    pub search_history: Vec<String>,
    pub(crate) history_settings: HistorySettings,
    pub(crate) folder_tabs: FolderTabSettings,
    pub(crate) directory_history: [Vec<(String, bool)>; 2],
    pub(crate) frequent_folders: Vec<(String, u64)>,
    pub(crate) everything_instance: String,
    pub search_presets: Vec<crate::search::Preset>,
    pub imported_from: Option<String>,
    pub(crate) sftp_profiles_imported: bool,
    /// Saved FTP/SFTP connections.
    pub sites: Vec<crate::remote::sites::Site>,
    pub(crate) ftp_defaults: crate::remote::FtpDefaults,
    /// URLs typed into "new connection".
    pub ftp_history: Vec<String>,
}

pub const MAX_HISTORY: usize = 30;

impl Default for Config {
    fn default() -> Self {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
        Config {
            file: default_config_path(),
            site_file: None,
            theme: ThemeMode::System,
            quick_search: QuickSearchMode::CtrlAlt,
            filter_while_searching: false,
            quick_search_beginning: true,
            quick_search_exact_end: false,
            quick_search_allow_no_match: false,
            show_hidden: false,
            show_system: false,
            ignore_enabled: false,
            ignore_text: String::new(),
            dir_brackets: true,
            use_recycle_bin: true,
            confirm_delete: true,
            confirm_protected_overwrite: true,
            confirm_protected_delete: true,
            confirm_nonempty_delete: true,
            verify_copy: false,
            preserve_folder_times: true,
            unbuffered_large_copy: false,
            copy_file_comments: false,
            confirm_drag_transfer: true,
            single_click_open: false,
            rename_select_only_name: false,
            operation_sound: String::new(),
            operation_sound_seconds: 10,
            check_for_updates: false,
            operation_log: crate::operation_log::Settings::default(),
            refresh: Default::default(),
            folder_tabs: Default::default(),
            lister_code_page: None,
            lister: Default::default(),
            lister_fonts: Default::default(),
            shortcuts: Vec::new(),
            aliases: Vec::new(),
            space_calculates_dirs: true,
            num_plus_selects_dirs: true,
            right_button_select: true,
            popup_delay_ms: 500,
            editor: "notepad.exe".into(),
            viewer: String::new(),
            view_external_by_default: false,
            view_selected: false,
            associations: Vec::new(),
            association_extra_actions: false,
            tool_profiles: Ini::default(),
            language: crate::language::Language::default(),
            main_menu_file: String::new(),
            file_colors: Vec::new(),
            file_colors_enabled: true,
            terminal: "cmd.exe".into(),
            font_family: crate::fonts::DEFAULT_UI_FONT.into(),
            font_size: 12.0,
            interface_scale: InterfaceScale::default(),
            show_toolbar: true,
            show_drive_buttons: true,
            two_drive_bars: true,
            flat_drive_bar: true,
            flat_interface: true,
            clickable_path: true,
            show_file_icons: true,
            show_overlay_icons: true,
            show_file_tooltips: true,
            show_long_names: true,
            lowercase_short_names: false,
            show_drive_combo: true,
            show_path: true,
            show_column_headers: true,
            show_folder_tabs: true,
            show_path_buttons: true,
            show_middle_bar: true,
            show_cmdline: true,
            show_fkeys: true,
            show_status: true,
            columns: [100.0, 82.0, 108.0, 40.0],
            panel_formats: Default::default(),
            thumbnails: Default::default(),
            directory_sort: Default::default(),
            column_sets: Vec::new(),
            view_modes: Default::default(),
            plugins: Vec::new(),
            external_packers: Default::default(),
            divider: 0.5,
            stacked_panels: false,
            sync_change_dir_mode: 2,
            stacked_divider: 0.5,
            separate_tree: 0,
            tree_width: 160.0,
            tree_follows_cursor: true,
            window: None,
            maximized: false,
            left: PanelConfig::new(format!("{home}\\")),
            right: PanelConfig::new("C:\\".into()),
            active_right: false,
            hotlist: Vec::new(),
            cmd_history: Vec::new(),
            save_directories: true,
            save_panels: true,
            save_command_lines: true,
            select_history: vec!["*.*".into()],
            search_history: Vec::new(),
            history_settings: HistorySettings::default(),
            auto_complete_paths: true,
            complete_tab: 0,
            directory_history: Default::default(),
            frequent_folders: Vec::new(),
            everything_instance: String::new(),
            search_presets: Vec::new(),
            imported_from: None,
            sftp_profiles_imported: false,
            sites: Vec::new(),
            ftp_history: Vec::new(),
            ftp_defaults: Default::default(),
        }
    }
}

pub fn default_config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("MCommander").join("mcommander.ini")
}

/// Location of Total Commander's main ini file, if one exists.
pub fn find_tc_ini() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = std::env::var_os("COMMANDER_INI") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(a) = std::env::var_os("APPDATA") {
        candidates.push(PathBuf::from(a).join("GHISLER").join("wincmd.ini"));
    }
    for dir in [r"C:\Program Files\totalcmd", r"C:\totalcmd", r"C:\Program Files (x86)\totalcmd"] {
        candidates.push(Path::new(dir).join("wincmd.ini"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub(crate) fn sort_to_ini(s: SortSpec) -> String {
    format!("{},{}", s.column.index(), s.reverse as i32)
}

pub(crate) fn sort_from_ini(v: &str) -> SortSpec {
    let mut it = v.split(';').next().unwrap_or("").split(',');
    let col = it.next().and_then(|c| c.trim().parse().ok()).unwrap_or(0);
    let rev = it.next().map(|r| r.trim() == "1").unwrap_or(false);
    SortSpec { column: SortColumn::from_index(col), reverse: rev }
}

pub(crate) fn read_sort_keys(text: &str, primary: SortColumn) -> Vec<SortSpec> {
    let mut keys = Vec::<SortSpec>::new();
    for pair in text.split(';') {
        let Some((number, reverse)) = pair.split_once(',') else { continue };
        let Ok(number @ 0..=6) = number.parse::<i64>() else { continue };
        let column = SortColumn::from_index(number);
        if column != primary && column != SortColumn::Unsorted && keys.iter().all(|key| key.column != column) {
            keys.push(SortSpec { column, reverse: reverse == "1" });
        }
    }
    keys
}

pub(crate) fn write_sort_keys(keys: &[SortSpec]) -> String {
    keys.iter().copied().map(sort_to_ini).collect::<Vec<_>>().join(";")
}

pub(crate) fn view_from_ini(mode: &str, column_sets: usize) -> Option<ViewMode> {
    match mode {
        "brief" => Some(ViewMode::Brief),
        "full" => Some(ViewMode::Full),
        "comments" => Some(ViewMode::Comments),
        "thumbs" => Some(ViewMode::Thumbs),
        "tree" => Some(ViewMode::Tree),
        _ => mode.strip_prefix("custom:")?.parse::<usize>().ok().filter(|&index| index < column_sets).map(ViewMode::Custom),
    }
}

pub(crate) fn view_to_ini(view: ViewMode) -> String {
    match view {
        ViewMode::Brief => "brief".into(),
        ViewMode::Thumbs => "thumbs".into(),
        ViewMode::Tree => "tree".into(),
        ViewMode::Full => "full".into(),
        ViewMode::Comments => "comments".into(),
        ViewMode::Custom(index) => format!("custom:{index}"),
    }
}

impl Config {
    pub(crate) fn use_site_file(&mut self, file: PathBuf) -> std::io::Result<()> {
        let current = crate::vfs::resolve_input_path(&std::env::current_dir()?, &self.file.to_string_lossy());
        if file.to_string_lossy().eq_ignore_ascii_case(&current.to_string_lossy())
            || file.canonicalize().ok().zip(current.canonicalize().ok()).is_some_and(|(a, b)| a == b)
        {
            return Err(std::io::Error::other("The FTP settings file must differ from the main settings file"));
        }
        let ini = match Ini::load_tc(&file) {
            Ok(ini) => ini,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ini::default(),
            Err(error) => return Err(error),
        };
        self.sites = if ini.section("Site1").is_some() || ini.get_bool("MCommander", "ManagedSites", false) {
            crate::remote::sites::from_ini(&ini)
        } else {
            crate::remote::sites::import_tc(&ini)
        };
        self.site_file = Some(file);
        Ok(())
    }

    /// Loads the configuration from `file`, importing Total Commander
    /// settings when the file does not exist yet.
    pub fn load(file: PathBuf) -> Config {
        if let Ok(ini) = Ini::load(&file) {
            let mut c = Config::from_ini(&ini);
            c.file = file;
            c.repair_tc_search_history(windows::Win32::Globalization::CP_ACP);
            return c;
        }
        let mut c = Config { file, ..Config::default() };
        if let Some(tc) = find_tc_ini() {
            if let Ok((ini, _)) = Ini::load_tc_profile(&tc) {
                c.import_tc(&ini);
                c.imported_from = Some(tc.to_string_lossy().into_owned());
            }
        }
        if let Some(ftp) = crate::remote::sites::find_tc_ftp_ini().and_then(|p| Ini::load(&p).ok()) {
            c.sites = crate::remote::sites::import_tc(&ftp);
        }
        c
    }

    fn from_ini(ini: &Ini) -> Config {
        let d = Config::default();
        let b = |k: &str, def: bool| ini.get_bool("Configuration", k, def);
        let s = |k: &str, def: &str| ini.get_or("Configuration", k, def).to_string();
        let theme = match ini.get_or("Configuration", "Theme", "system") {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        };
        let column_sets = crate::custom_columns::read(ini);
        let view_modes = crate::view_modes::Settings::read(ini, column_sets.len());
        let search_presets = crate::search::Preset::read(ini);
        let plugins = crate::plugins::read(ini);
        let panel = |sec: &str, def: &PanelConfig| -> PanelConfig {
            let indexed = ini.section(sec).map_or_else(Vec::new, |section| section.indexed("tab", ""));
            let selected = ini.get_i64(sec, "activetab").unwrap_or(0).max(0) as usize;
            let active_tab = indexed.partition_point(|(index, _, _)| *index <= selected).saturating_sub(1);
            let tabs = if indexed.is_empty() {
                def.tabs.clone()
            } else {
                indexed.iter().map(|(_, _, path)| (*path).to_owned()).collect()
            };
            let sort = ini.get(sec, "sort").map(sort_from_ini).unwrap_or_default();
            let view = view_from_ini(ini.get_or(sec, "view", "full"), column_sets.len()).unwrap_or(ViewMode::Full);
            let tab_layouts = indexed.iter().enumerate().filter_map(|(i, (original, _, _))| {
                let tab_sort = ini.get(sec, &format!("tabsort{original}")).map(sort_from_ini);
                let tab_view = ini.get(sec, &format!("tabview{original}")).and_then(|mode| view_from_ini(mode, column_sets.len()));
                (tab_sort.is_some() || tab_view.is_some()).then_some((i, (tab_sort.unwrap_or(sort), tab_view.unwrap_or(view))))
            }).collect();
            PanelConfig {
                locked_tabs: indexed.iter().enumerate().filter_map(|(i, (original, _, _))|
                    ini.get(sec, &format!("locked{original}")).map(|name| (i, name.to_owned()))).collect(),
                tab_roots: indexed.iter().enumerate().filter_map(|(i, (original, _, _))|
                    ini.get(sec, &format!("tabroot{original}")).filter(|root| !root.is_empty())
                        .map(|root| (i, root.to_owned()))).collect(),
                tabs,
                tab_layouts,
                tab_sort_keys: indexed.iter().enumerate().filter_map(|(i, (original, _, _))| {
                    let spec = ini.get(sec, &format!("tabsort{original}"))?;
                    let secondary = read_sort_keys(spec.split_once(';')?.1, sort_from_ini(spec).column);
                    (!secondary.is_empty()).then_some((i, secondary))
                }).collect(),
                tab_modes: indexed.iter().enumerate().filter_map(|(i, (original, _, _))| {
                    let id = ini.get(sec, &format!("tabmode{original}"))?.parse().ok()?;
                    view_modes.get(Some(id)).map(|_| (i, id))
                }).collect(),
                active_tab,
                sort,
                view,
            }
        };
        let list = |sec: &str| -> Vec<String> {
            ini.section(sec).map(|s| s.entries.iter().filter(|(k, _)| k.bytes().all(|b| b.is_ascii_digit()))
                .map(|(_, v)| v.clone()).collect()).unwrap_or_default()
        };
        let mut hotlist = Vec::new();
        if let Some(sec) = ini.section("Hotlist") {
            for i in 1..1000 {
                let (Some(n), Some(p)) = (sec.get(&format!("name{i}")), sec.get(&format!("path{i}"))) else { break };
                let target = sec.get(&format!("target{i}")).unwrap_or("").to_string();
                hotlist.push(HotlistEntry { name: n.to_string(), path: p.to_string(), target });
            }
        }
        let columns = ini
            .get("Layout", "columns")
            .map(|v| {
                let mut c = d.columns;
                for (i, w) in v.split(',').take(4).enumerate() {
                    if let Ok(w) = w.trim().parse::<f32>() {
                        c[i] = w.clamp(20.0, 600.0);
                    }
                }
                c
            })
            .unwrap_or(d.columns);
        let window = ini.get("Layout", "window").and_then(|v| {
            let mut fields = v.split(',');
            let mut window = [0.0_f32; 4];
            for value in &mut window {
                *value = fields.next()?.trim().parse().ok()?;
            }
            let [_, _, width, height] = window;
            (fields.next().is_none() && window.iter().all(|n| n.is_finite()) && width > 200.0 && height > 150.0)
                .then_some(window)
        });
        let mut lister = crate::viewer::Preferences::default();
        lister.apply_ini(ini);
        Config {
            file: d.file.clone(),
            theme,
            quick_search: QuickSearchMode::from_i64(ini.get_i64("Configuration", "QuickSearch").unwrap_or(0)),
            show_hidden: b("ShowHidden", d.show_hidden),
            // Older MCommander versions used ShowHidden for both attributes.
            show_system: b("ShowSystem", b("ShowHidden", d.show_system)),
            ignore_enabled: b("IgnoreEnabled", false),
            ignore_text: list("Ignored").join("\n"),
            dir_brackets: b("DirBrackets", d.dir_brackets),
            filter_while_searching: b("FilterWhileSearching", d.filter_while_searching),
            quick_search_beginning: b("QuickSearchMatchBeginning", d.quick_search_beginning),
            quick_search_exact_end: b("QuickSearchExactMatch", d.quick_search_exact_end),
            quick_search_allow_no_match: b("QuickSearchAllowNoMatch", d.quick_search_allow_no_match),
            use_recycle_bin: b("UseRecycleBin", d.use_recycle_bin),
            confirm_delete: b("ConfirmDelete", d.confirm_delete),
            confirm_protected_overwrite: b("ConfirmProtectedOverwrite", d.confirm_protected_overwrite),
            confirm_protected_delete: b("ConfirmProtectedDelete", d.confirm_protected_delete),
            confirm_nonempty_delete: b("ConfirmNonemptyDelete", d.confirm_nonempty_delete),
            verify_copy: b("VerifyCopy", d.verify_copy),
            preserve_folder_times: b("PreserveFolderTimes", d.preserve_folder_times),
            unbuffered_large_copy: b("UnbufferedLargeCopy", d.unbuffered_large_copy),
            copy_file_comments: b("CopyFileComments", d.copy_file_comments),
            confirm_drag_transfer: b("ConfirmDragTransfer", d.confirm_drag_transfer),
            single_click_open: b("SingleClickOpen", d.single_click_open),
            rename_select_only_name: b("RenameSelOnlyName", d.rename_select_only_name),
            operation_sound: s("OperationSound", ""),
            operation_sound_seconds: ini.get_i64("Configuration", "OperationSoundSeconds").unwrap_or(10).clamp(0, 3600) as u64,
            check_for_updates: b("MCommanderCheckForUpdates", false),
            operation_log: crate::operation_log::Settings::read(ini),
            refresh: {
                let mut refresh = d.refresh.clone();
                if let Some(flags) = ini.get_i64("Configuration", "WatchDirs") {
                    refresh.apply_watch_flags(flags);
                    refresh.update_footer = b("MCommanderWatchFooter", refresh.update_footer || flags & (4 | 16 | 32) == 0);
                }
                refresh.on_activate = b("RefreshOnActivate", refresh.on_activate);
                refresh.slow_paths = b("RefreshSlowPaths", refresh.slow_paths);
                refresh.watching_excluded = s("WatchDirsExclude", "");
                refresh.activation_excluded = s("NoReread", "");
                refresh.restart_excluded = s("NoReread2", "");
                refresh
            },
            folder_tabs: {
                let mut settings = d.folder_tabs.clone();
                settings.apply(ini);
                settings
            },
            panel_formats: {
                let mut formats = d.panel_formats.clone();
                formats.apply(ini);
                formats
            },
            thumbnails: {
                let mut settings = d.thumbnails.clone();
                settings.apply(ini);
                settings
            },
            directory_sort: crate::vfs::DirectorySort::read(ini, d.directory_sort),
            lister_code_page: ini.get_i64("Configuration", "ListerCodePage").and_then(|v| u32::try_from(v).ok()),
            lister,
            lister_fonts: read_lister_fonts(ini, Default::default()),
            shortcuts: crate::shortcuts::read(ini),
            aliases: crate::user_commands::aliases(ini),
            space_calculates_dirs: b("SpaceCalculatesDirs", d.space_calculates_dirs),
            num_plus_selects_dirs: b("NumPlusSelectsDirs", d.num_plus_selects_dirs),
            right_button_select: b("RightButtonSelect", d.right_button_select),
            popup_delay_ms: ini.get_i64("Configuration", "PopupDelay").map_or(d.popup_delay_ms, |v| v.clamp(100, 3000) as u32),
            site_file: None,
            editor: s("Editor", &d.editor),
            viewer: s("Viewer", &d.viewer),
            view_external_by_default: b("ViewExternalByDefault", d.view_external_by_default),
            view_selected: b("ViewSelected", false),
            language: if b("BuiltinRussian", false) {
                crate::language::Language::russian()
            } else {
                ini.get("Configuration", "LanguageFile").filter(|p| !p.is_empty())
                    .and_then(|p| crate::language::Language::read(Path::new(p)).ok()).unwrap_or_default()
            },
            main_menu_file: s("Mainmenu", ""),
            associations: crate::associations::read(ini, &search_presets, &plugins),
            association_extra_actions: ini.get("Configuration", "AssociationExtraActions") == Some("1"),
            tool_profiles: Ini { sections: ini.sections.iter().filter(|section| {
                ["RenameProfile:", "SyncProfile:", "AttrProfile:"].iter().any(|prefix| section.name.starts_with(prefix))
            }).cloned().collect() },
            file_colors: crate::file_colors::read(ini, &search_presets, &plugins),
            file_colors_enabled: b("ColorFilters", true),
            terminal: s("Terminal", &d.terminal),
            font_family: ini.get("Configuration", "FontFamily").filter(|name| !name.is_empty()).unwrap_or(&d.font_family).to_string(),
            font_size: ini
                .get("Configuration", "FontSize")
                .and_then(|v| v.parse().ok())
                .unwrap_or(d.font_size)
                .clamp(9.0, 24.0),
            interface_scale: ini.get("Configuration", "InterfaceScale")
                .and_then(|value| value.parse().ok()).map(InterfaceScale::from_percent).unwrap_or_default(),
            show_toolbar: b("ShowToolbar", true),
            show_drive_buttons: b("ShowDriveButtons", true),
            two_drive_bars: b("TwoDriveBars", true),
            flat_drive_bar: b("FlatDriveBar", true),
            flat_interface: b("FlatInterface", true),
            clickable_path: b("ClickablePath", true),
            show_file_icons: b("ShowFileIcons", true),
            show_overlay_icons: b("ShowOverlayIcons", true),
            show_file_tooltips: b("ShowFileTooltips", true),
            show_long_names: b("UseLongNames", true),
            lowercase_short_names: b("Small83Names", false),
            show_drive_combo: b("ShowDriveCombo", true),
            show_path: b("ShowPanelPath", true),
            show_column_headers: b("ShowColumnHeaders", true),
            show_folder_tabs: b("ShowFolderTabs", true),
            show_path_buttons: b("ShowPathButtons", true),
            show_middle_bar: b("ShowMiddleBar", true),
            show_cmdline: b("ShowCmdLine", true),
            show_fkeys: b("ShowFKeys", true),
            show_status: b("ShowStatus", true),
            columns,
            stacked_panels: ini.get_bool("Layout", "StackedPanels", false),
            sync_change_dir_mode: ini.get_i64("Configuration", "SyncChangeDirMode").filter(|mode| (0..=7).contains(mode))
                .map_or(d.sync_change_dir_mode, |mode| mode as u8),
            stacked_divider: ini.get("Layout", "StackedDivider").and_then(|v| v.parse::<f32>().ok())
                .filter(|value| value.is_finite()).unwrap_or(0.5).clamp(0.0, 1.0),
            divider: ini
                .get("Layout", "divider")
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|value| value.is_finite())
                .unwrap_or(0.5f32)
                .clamp(0.0, 1.0),
            separate_tree: ini.get_i64("Layout", "SeparateTree").map_or(d.separate_tree, |v| v.clamp(0, 2) as u8),
            tree_width: ini
                .get("Layout", "SeparateTreeWidth")
                .and_then(|v| v.parse().ok())
                .unwrap_or(d.tree_width)
                .clamp(60.0, 800.0),
            tree_follows_cursor: b("TreeFollowsCursor", d.tree_follows_cursor),
            window,
            maximized: ini.get_bool("Layout", "maximized", false),
            left: panel("Left", &d.left),
            right: panel("Right", &d.right),
            column_sets,
            view_modes,
            plugins,
            active_right: ini.get_bool("Layout", "activeright", false),
            hotlist,
            cmd_history: list("CmdHistory"),
            save_directories: b("Savepath", d.save_directories),
            save_panels: b("Savepanels", d.save_panels),
            save_command_lines: b("SaveCommands", d.save_command_lines),
            select_history: {
                let l = list("SelectHistory");
                if l.is_empty() { d.select_history.clone() } else { l }
            },
            search_history: list("SearchHistory"),
            history_settings: HistorySettings::read(ini),
            auto_complete_paths: ini.get_i64("Configuration", "AutoComplete").is_none_or(|value| value & 1 != 0),
            complete_tab: ini.get_i64("Configuration", "AutoCompleteTab").unwrap_or(0).clamp(0, 2),
            directory_history: read_directory_history(ini),
            frequent_folders: ini.section("FrequentFolders").into_iter()
                .flat_map(|section| section.indexed("Path", ""))
                .filter_map(|(index, _, path)| {
                    let count = ini.get("FrequentFolders", &format!("Count{index}"))?.parse::<u64>().ok()?;
                    (count > 0 && !path.is_empty()).then(|| (path.to_owned(), count))
                }).take(10_000).collect(),
            everything_instance: s("UseEverythingInstance", ""),
            search_presets,
            external_packers: crate::archive::external::Profiles::read(ini),
            imported_from: ini.get("Configuration", "ImportedFrom").map(str::to_string),
            sftp_profiles_imported: b("SftpProfilesImported", false),
            sites: crate::remote::sites::from_ini(ini),
            ftp_history: list("FtpHistory"),
            ftp_defaults: crate::remote::FtpDefaults::read(ini),
        }
    }

    pub fn to_ini(&self) -> Ini {
        let mut ini = self.tool_profiles.clone();
        self.ftp_defaults.write(&mut ini);
        let c = "Configuration";
        ini.set(c, "Theme", match self.theme {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::System => "system",
        });
        ini.set(c, "QuickSearch", self.quick_search as i32);
        let flags = [
            ("ShowHidden", self.show_hidden),
            ("ShowSystem", self.show_system),
            ("DirBrackets", self.dir_brackets),
            ("FilterWhileSearching", self.filter_while_searching),
            ("QuickSearchMatchBeginning", self.quick_search_beginning),
            ("QuickSearchExactMatch", self.quick_search_exact_end),
            ("QuickSearchAllowNoMatch", self.quick_search_allow_no_match),
            ("UseRecycleBin", self.use_recycle_bin),
            ("ConfirmDelete", self.confirm_delete),
            ("ConfirmProtectedOverwrite", self.confirm_protected_overwrite),
            ("ConfirmProtectedDelete", self.confirm_protected_delete),
            ("ConfirmNonemptyDelete", self.confirm_nonempty_delete),
            ("VerifyCopy", self.verify_copy),
            ("PreserveFolderTimes", self.preserve_folder_times),
            ("UnbufferedLargeCopy", self.unbuffered_large_copy),
            ("CopyFileComments", self.copy_file_comments),
            ("ConfirmDragTransfer", self.confirm_drag_transfer),
            ("SingleClickOpen", self.single_click_open),
            ("RenameSelOnlyName", self.rename_select_only_name),
            ("MCommanderCheckForUpdates", self.check_for_updates),
            ("RefreshOnActivate", self.refresh.on_activate),
            ("RefreshSlowPaths", self.refresh.slow_paths),
            ("SpaceCalculatesDirs", self.space_calculates_dirs),
            ("NumPlusSelectsDirs", self.num_plus_selects_dirs),
            ("RightButtonSelect", self.right_button_select),
            ("ShowToolbar", self.show_toolbar),
            ("ShowDriveButtons", self.show_drive_buttons),
            ("TwoDriveBars", self.two_drive_bars),
            ("FlatDriveBar", self.flat_drive_bar),
            ("FlatInterface", self.flat_interface),
            ("ClickablePath", self.clickable_path),
            ("ShowFileIcons", self.show_file_icons),
            ("ShowOverlayIcons", self.show_overlay_icons),
            ("ShowFileTooltips", self.show_file_tooltips),
            ("UseLongNames", self.show_long_names),
            ("Small83Names", self.lowercase_short_names),
            ("ShowDriveCombo", self.show_drive_combo),
            ("ShowPanelPath", self.show_path),
            ("ShowColumnHeaders", self.show_column_headers),
            ("ShowFolderTabs", self.show_folder_tabs),
            ("ShowPathButtons", self.show_path_buttons),
            ("ShowMiddleBar", self.show_middle_bar),
            ("ShowCmdLine", self.show_cmdline),
            ("ShowFKeys", self.show_fkeys),
            ("ShowStatus", self.show_status),
            ("TreeFollowsCursor", self.tree_follows_cursor),
            ("Savepath", self.save_directories),
            ("Savepanels", self.save_panels),
            ("SaveCommands", self.save_command_lines),
        ];
        for (k, v) in flags {
            ini.set(c, k, v as i32);
        }
        ini.set(c, "PopupDelay", self.popup_delay_ms);
        ini.set(c, "OperationSound", &self.operation_sound);
        ini.set(c, "OperationSoundSeconds", self.operation_sound_seconds);
        ini.set(c, "AutoComplete", u8::from(self.auto_complete_paths));
        ini.set(c, "AutoCompleteTab", self.complete_tab);
        ini.set(c, "WatchDirs", self.refresh.watch_flags());
        ini.set(c, "MCommanderWatchFooter", i32::from(self.refresh.update_footer));
        ini.set(c, "WatchDirsExclude", &self.refresh.watching_excluded);
        ini.set(c, "NoReread", &self.refresh.activation_excluded);
        ini.set(c, "NoReread2", &self.refresh.restart_excluded);
        ini.set(c, "Editor", &self.editor);
        ini.set(c, "Terminal", &self.terminal);
        if let Some(cp) = self.lister_code_page {
            ini.set(c, "ListerCodePage", cp);
        }
        self.lister.write_ini(&mut ini);
        for (index, family) in self.lister_fonts.iter().enumerate() {
            let value = if family.is_empty() { String::new() } else { format!("{family},-{:.0}", self.lister.font_size) };
            ini.set("Lister", &format!("Font{}", index + 1), value);
        }
        self.folder_tabs.write(&mut ini);
        self.panel_formats.write(&mut ini);
        self.thumbnails.write(&mut ini);
        self.directory_sort.write(&mut ini);
        ini.set(c, "FontFamily", &self.font_family);
        ini.set(c, "FontSize", self.font_size);
        ini.set(c, "InterfaceScale", self.interface_scale.percent());
        if let Some(src) = &self.imported_from {
            ini.set(c, "ImportedFrom", src);
            ini.set(c, "SftpProfilesImported", self.sftp_profiles_imported as u8);
        }
        let l = "Layout";
        ini.set(l, "columns", self.columns.iter().map(|w| format!("{w:.0}")).collect::<Vec<_>>().join(","));
        ini.set(l, "divider", format!("{:.4}", self.divider));
        ini.set(c, "SyncChangeDirMode", self.sync_change_dir_mode);
        ini.set(l, "StackedPanels", self.stacked_panels as u8);
        ini.set(l, "StackedDivider", self.stacked_divider);
        ini.set(l, "SeparateTree", self.separate_tree);
        ini.set(l, "SeparateTreeWidth", format!("{:.0}", self.tree_width));
        if let Some(w) = self.window {
            ini.set(l, "window", format!("{:.0},{:.0},{:.0},{:.0}", w[0], w[1], w[2], w[3]));
        }
        ini.set(l, "maximized", self.maximized as i32);
        ini.set(l, "activeright", self.active_right as i32);
        for (sec, p) in [("Left", &self.left), ("Right", &self.right)] {
            for (i, t) in p.tabs.iter().enumerate() {
                ini.set(sec, &format!("tab{i}"), t);
                if let Some(name) = p.locked_tabs.get(&i) {
                    ini.set(sec, &format!("locked{i}"), name);
                    if let Some(root) = p.tab_roots.get(&i) {
                        ini.set(sec, &format!("tabroot{i}"), root);
                    }
                }
                if let Some(&(sort, view)) = p.tab_layouts.get(&i) {
                    let primary = sort_to_ini(sort);
                    let sorts = p.tab_sort_keys.get(&i).filter(|keys| !keys.is_empty()).map_or(primary.clone(), |keys| {
                        format!("{primary};{}", write_sort_keys(keys))
                    });
                    ini.set(sec, &format!("tabsort{i}"), sorts);
                    ini.set(sec, &format!("tabview{i}"), view_to_ini(view));
                }
                if let Some(id) = p.tab_modes.get(&i) { ini.set(sec, &format!("tabmode{i}"), id); }
            }
            ini.set(sec, "activetab", p.active_tab);
            ini.set(sec, "sort", sort_to_ini(p.sort));
            ini.set(sec, "view", view_to_ini(p.view));
        }
        for (i, h) in self.hotlist.iter().enumerate() {
            ini.set("Hotlist", &format!("name{}", i + 1), &h.name);
            ini.set("Hotlist", &format!("path{}", i + 1), &h.path);
            ini.set("Hotlist", &format!("target{}", i + 1), &h.target);
        }
        for (sec, list) in [
            ("CmdHistory", &self.cmd_history),
            ("SelectHistory", &self.select_history),
            ("SearchHistory", &self.search_history),
            ("FtpHistory", &self.ftp_history),
        ] {
            for (i, v) in list.iter().take(MAX_HISTORY).enumerate() {
                ini.set(sec, &i.to_string(), v);
            }
        }
        ini.set("Configuration", "IgnoreEnabled", self.ignore_enabled as u8);
        for (i, line) in self.ignore_text.lines().enumerate() {
            ini.set("Ignored", &i.to_string(), line);
        }
        for (i, preset) in self.search_presets.iter().enumerate() {
            preset.write(&mut ini, i);
        }
        if self.site_file.is_none() {
            crate::remote::sites::to_ini(&mut ini, &self.sites);
        }
        ini.set("Configuration", "LanguageFile", self.language.file.as_deref().map(Path::to_string_lossy).unwrap_or_default());
        ini.set("Configuration", "BuiltinRussian", u8::from(self.language.builtin_russian));
        ini.set("Configuration", "Mainmenu", &self.main_menu_file);
        ini.set("Configuration", "UseEverythingInstance", &self.everything_instance);
        let history = &self.history_settings;
        for (key, value) in [
            ("SaveHistory", u64::from(history.save)), ("ReverseHistory", u64::from(history.newest_first)),
            ("HistoryLen", history.shown as u64), ("HistoryLenStored", history.stored as u64),
            ("HistoryThinning", u64::from(history.thin)), ("HistoryThinningDelta", history.milliseconds),
            ("ShowFrequentlyUsed", u64::from(history.show_frequent)), ("SaveFrequentlyUsed", u64::from(history.save_frequent)),
            ("FrequentlyUsedLen", history.frequent_shown as u64), ("FrequentlyUsedLenStored", history.frequent_stored as u64),
            ("ShowFrequentlyUsedMaxInMiddle", u64::from(!history.most_used_last)), ("HistoryIcons", u64::from(history.icons)),
        ] { ini.set("Configuration", key, value); }
        ini.set("Configuration", "HistoryFont", &history.font);
        self.write_directory_history(&mut ini);
        self.write_frequent_folders(&mut ini);
        ini.set("Configuration", "Viewer", &self.viewer);
        ini.set("Configuration", "ViewExternalByDefault", self.view_external_by_default as u8);
        ini.set("Configuration", "ViewSelected", self.view_selected as u8);
        ini.set("Configuration", "AssociationExtraActions", self.association_extra_actions as u8);
        crate::associations::write(&mut ini, &self.associations);
        ini.set("Configuration", "ColorFilters", self.file_colors_enabled as u8);
        crate::file_colors::write(&mut ini, &self.file_colors);
        crate::shortcuts::write(&mut ini, &self.shortcuts);
        for (alias, command) in &self.aliases {
            ini.set("Alias", alias, command);
        }
        self.operation_log.write(&mut ini);
        crate::custom_columns::write(&mut ini, &self.column_sets);
        self.view_modes.write(&mut ini);
        crate::plugins::write(&mut ini, &self.plugins);
        self.external_packers.write(&mut ini);
        ini
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_settings(false)
    }

    pub(crate) fn save_plugins(&self, plugins: &[crate::plugins::Plugin]) -> std::io::Result<()> {
        let mut ini = match Ini::load(&self.file) {
            Ok(ini) => ini,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.to_ini(),
            Err(error) => return Err(error),
        };
        ini.sections.retain(|section| {
            !section.name.to_ascii_lowercase().strip_prefix("plugin")
                .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
        });
        crate::plugins::write(&mut ini, plugins);
        ini.save(&self.file)
    }

    fn write_directory_history(&self, ini: &mut Ini) {
        for (section, paths) in ["LeftHistory", "RightHistory"].into_iter().zip(&self.directory_history) {
            for (index, (path, visible)) in paths.iter().enumerate() {
                ini.set(section, &index.to_string(), path);
                ini.set(section, &format!("Visible{index}"), u8::from(*visible));
            }
        }
    }

    fn write_frequent_folders(&self, ini: &mut Ini) {
        for (index, (path, count)) in self.frequent_folders.iter().enumerate() {
            ini.set("FrequentFolders", &format!("Path{index}"), path);
            ini.set("FrequentFolders", &format!("Count{index}"), count);
        }
    }

    pub(crate) fn edit_profile(&self, edit: impl FnOnce(&mut Ini)) -> std::io::Result<()> {
        let mut ini = match Ini::load(&self.file) {
            Ok(ini) => ini,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ini::default(),
            Err(error) => return Err(error),
        };
        edit(&mut ini);
        ini.save(&self.file)
    }

    pub(crate) fn save_history_only(&self, frequent: bool) -> std::io::Result<()> {
        self.edit_profile(|ini| {
            let sections: &[&str] = if frequent { &["FrequentFolders"] } else { &["LeftHistory", "RightHistory"] };
            for section in sections {
                ini.section_mut(section).entries.retain(|(key, _)| {
                    !history_key(&section.to_ascii_lowercase(), &key.to_ascii_lowercase())
                });
            }
            if frequent { self.write_frequent_folders(ini); } else { self.write_directory_history(ini); }
        })
    }

    pub(crate) fn save_settings(&self, manual: bool) -> std::io::Result<()> {
        if let Some(path) = &self.site_file {
            let mut profile = match Ini::load_tc(path) {
                Ok(ini) => ini,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ini::default(),
                Err(error) => return Err(error),
            };
            profile.sections.retain(|section| !site_section(&section.name.to_ascii_lowercase()));
            profile.set("MCommander", "ManagedSites", 1);
            crate::remote::sites::to_ini(&mut profile, &self.sites);
            profile.save_utf16(path)?;
        }
        self.save_profile(manual)
    }

    pub(crate) fn save_profile(&self, manual: bool) -> std::io::Result<()> {
        let mut next = self.to_ini();
        let save_commands = manual || self.save_command_lines;
        if !save_commands {
            next.sections.retain(|section| !section.name.eq_ignore_ascii_case("CmdHistory"));
        }
        let existing = match Ini::load(&self.file) {
            Ok(existing) => existing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return next.save(&self.file),
            Err(error) => return Err(error),
        };
        for section in existing.sections {
            let name = section.name.to_ascii_lowercase();
            if name == "mcommanderviewmodes" || name.starts_with("mcommanderviewmode:") || name.starts_with("mcommanderviewrule:") { continue; }
            if self.site_file.is_some() && site_section(&name) {
                next.sections.push(section);
                continue;
            }
            let numbered = |value: &str, prefix: &str| value.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            for (key, value) in section.entries {
                let lower = key.to_ascii_lowercase();
                let indexed = match name.as_str() {
                    "left" | "right" => ["tab", "locked", "tabroot", "tabsort", "tabview", "tabmode"].iter().any(|prefix| numbered(&lower, prefix)),
                    "hotlist" => numbered(&lower, "name") || numbered(&lower, "path") || numbered(&lower, "target"),
                    "cmdhistory" => save_commands && numbered(&lower, ""),
                    "selecthistory" | "searchhistory" | "ftphistory" | "ignored" => numbered(&lower, ""),
                    "lefthistory" | "righthistory" | "frequentfolders" => history_key(&name, &lower),
                    "shortcuts" => crate::shortcuts::owns_key(&lower),
                    "alias" => true,
                    _ if numbered(&name, "association") && next.section(&section.name).is_some() => numbered(&lower, "verb") || numbered(&lower, "command"),
                    _ if numbered(&name, "columnset") && next.section(&section.name).is_some() =>
                        ["field", "title", "width", "right", "expression"].iter().any(|prefix| numbered(&lower, prefix)),
                    _ => ["site", "findpreset", "association", "columnset", "plugin", "filecolor"].iter().any(|prefix| numbered(&name, prefix))
                        && next.section(&section.name).is_none(),
                };
                let optional = matches!((name.as_str(), lower.as_str()),
                    ("layout", "window") | ("configuration", "importedfrom" | "listercodepage"))
                    || (numbered(&name, "findpreset") && matches!(lower.as_str(), "text" | "depth" | "start" | "wdxfield" | "wdxcompare" | "wdxvalue"));
                if !indexed && !optional && next.get(&section.name, &key).is_none() {
                    next.set(&section.name, &key, value);
                }
            }
        }
        next.save(&self.file)
    }

    /// Repairs only queries that match the old decoding of the original import.
    fn repair_tc_search_history(&mut self, code_page: u32) {
        let Some(source) = &self.imported_from else { return };
        if self.search_history.iter().all(|query| query.is_ascii()) {
            return;
        }
        let Ok(bytes) = std::fs::read(source) else { return };
        let legacy = crate::ini::decode_text(&bytes);
        let corrected = crate::ini::decode_tc_text(&bytes, code_page);
        if legacy == corrected {
            return;
        }
        let legacy = Ini::parse(&legacy);
        let corrected = Ini::parse(&corrected);
        let (Some(legacy), Some(corrected)) = (legacy.section("SearchName"), corrected.section("SearchName")) else { return };
        for query in &mut self.search_history {
            if corrected.entries.iter().any(|(_, value)| value == query) {
                continue;
            }
            if let Some((key, _)) = legacy.entries.iter().find(|(_, value)| value == query)
                && let Some(value) = corrected.get(key)
                && value != query
            {
                *query = value.to_owned();
            }
        }
    }

    /// Imports the parts of a `wincmd.ini` that map onto MCommander settings.
    pub fn import_tc(&mut self, ini: &Ini) -> Vec<String> {
        self.import_tc_audit(ini).0
    }

    pub(crate) fn import_tc_audit(&mut self, ini: &Ini) -> (Vec<String>, String) {
        let audit = import_report::Audit::new(ini);
        let cfg = "Configuration";
        if let Some(shortcuts) = ini.section("Shortcuts") {
            self.shortcuts = crate::shortcuts::read(ini);
            for (name, _) in &shortcuts.entries {
                if crate::shortcuts::imports_key(ini, name) {
                    audit.note("Shortcuts", name, "Used shortcut text");
                }
            }
        }
        for (alias, command) in crate::user_commands::aliases(ini) {
            if !self.aliases.iter().any(|(name, _)| name.eq_ignore_ascii_case(&alias)) {
                audit.note("Alias", &alias, "Used alias command");
                self.aliases.push((alias, command));
            } else {
                audit.note("Alias", &alias, "Kept existing alias");
            }
        }
        if let Some(enabled) = audit.integer(cfg, "VerifyCopy") {
            self.verify_copy = enabled != 0;
        }
        if let Some(value) = audit.integer(cfg, "Savepath") { self.save_directories = value != 0; }
        if let Some(value) = audit.integer(cfg, "Savepanels") { self.save_panels = value != 0; }
        if let Some(value) = audit.integer(cfg, "SaveCommands") { self.save_command_lines = value != 0; }
        if let Some(path) = audit.text(cfg, "Mainmenu") { self.main_menu_file = path.to_owned(); }
        if let Some(instance) = audit.text(cfg, "UseEverythingInstance") { self.everything_instance = instance.to_owned(); }
        self.history_settings.apply(ini);
        if let Some(value) = audit.integer(cfg, "AutoComplete") { self.auto_complete_paths = value & 1 != 0; }
        if let Some(value) = audit.integer(cfg, "AutoCompleteTab") { self.complete_tab = value.clamp(0, 2); }
        self.folder_tabs.apply(ini);
        self.panel_formats.apply(ini);
        self.thumbnails.apply(ini);
        self.directory_sort = crate::vfs::DirectorySort::read(ini, self.directory_sort);
        self.lister.apply_ini(ini);
        self.lister_fonts = read_lister_fonts(ini, self.lister_fonts.clone());
        let imported = read_directory_history(ini);
        for (history, paths) in self.directory_history.iter_mut().zip(imported) {
            for path in paths {
                if history.len() == 200 { break; }
                if !history.iter().any(|entry| entry.0.eq_ignore_ascii_case(&path.0)) { history.push(path); }
            }
        }
        if let Some(flags) = audit.integer(cfg, "WatchDirs") {
            self.refresh.apply_watch_flags(flags);
        }
        if let Some(excluded) = audit.text(cfg, "NoReread") {
            self.refresh.activation_excluded = excluded.to_owned();
            if ini.get(cfg, "NoReread2").is_none() {
                self.refresh.restart_excluded = excluded.to_owned();
            }
        }
        if let Some(excluded) = audit.text(cfg, "NoReread2") {
            self.refresh.restart_excluded = excluded.to_owned();
        }
        if let Some(excluded) = audit.text(cfg, "WatchDirsExclude") {
            self.refresh.watching_excluded = excluded.to_owned();
        }
        if let Some(viewer) = audit.text(cfg, "Viewer") {
            self.viewer = viewer.to_owned();
        }
        match audit.integer(cfg, "Viewertype") {
            Some(mode @ (0 | 1)) => {
                self.view_external_by_default = false;
                self.view_selected = mode == 1;
            }
            Some(2) => self.view_external_by_default = true,
            _ => {}
        }
        if let Some(v) = audit.integer(cfg, "AltSearch") {
            self.quick_search = QuickSearchMode::from_i64(v);
        }
        // 1 and 2 turn the filter on (2 without saving the state; -1 is off).
        if let Some(v) = audit.integer(cfg, "QuickSearchAutoFilter") {
            self.filter_while_searching = v == 1 || v == 2;
        }
        if let Some(v) = audit.integer(cfg, "QuickSearchMatchBeginning") {
            self.quick_search_beginning = v != 0;
        }
        if let Some(v) = audit.integer(cfg, "QuickSearchExactMatch") {
            self.quick_search_exact_end = v != 0;
        }
        if let Some(v) = audit.integer(cfg, "QuickSearchAllowNoMatch") {
            self.quick_search_allow_no_match = v != 0;
        }
        if let Some(v) = audit.integer(cfg, "DarkMode") {
            self.theme = match v {
                0 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
        }
        if let Some(v) = audit.integer(cfg, "ShowHiddenSystem") {
            self.show_hidden = matches!(v, 1 | 2);
            self.show_system = matches!(v, 1 | 3);
        }
        if let Some(v) = audit.integer(cfg, "DirBrackets") {
            self.dir_brackets = v & 1 == 1;
        }
        if let Some(v) = audit.integer(cfg, "MarkDirectories") {
            self.num_plus_selects_dirs = v != 0;
        }
        if let Some(v) = audit.integer(cfg, "RenameSelOnlyName") {
            self.rename_select_only_name = v != 0;
        }
        // TC's default is the right button; the key is only written when changed.
        self.right_button_select = audit.integer(cfg, "UseRightButton").is_none_or(|v| v != 0);
        if let Some(v) = audit.integer(cfg, "PopupDelay") {
            self.popup_delay_ms = v.clamp(100, 3000) as u32;
        }
        if let Some(v) = audit.integer(cfg, "SeparateTree") {
            self.separate_tree = v.clamp(0, 2) as u8;
        }
        if let Some(v) = audit.integer(cfg, "SeparateTreeWidth") {
            self.tree_width = (v as f32).clamp(60.0, 800.0);
        }
        for (sec, tabs_sec, target) in [("left", "lefttabs", &mut self.left), ("right", "righttabs", &mut self.right)] {
            let mut tabs = std::collections::BTreeMap::new();
            if let Some(section) = ini.section(tabs_sec) {
                for (index, key, _) in section.indexed("", "_path") {
                    if let Some(path) = audit.text(tabs_sec, key) {
                        tabs.insert(index, path.to_owned());
                    }
                }
            }
            let active = audit.integer(tabs_sec, "activetab").unwrap_or(0).max(0) as usize;
            if let Some(path) = audit.text(sec, "path") {
                // The active tab's path lives in [left]/[right], not in the tabs section.
                tabs.insert(active, path.to_owned());
            }
            if !tabs.is_empty() {
                target.active_tab = tabs.range(..=active).count().saturating_sub(1);
                target.tabs = tabs.into_values().collect();
                target.locked_tabs.clear();
                target.tab_roots.clear();
                target.tab_layouts.clear();
                target.tab_sort_keys.clear();
            }
            let col = match audit.integer(sec, "sortorder").unwrap_or(0) {
                1 => SortColumn::Ext,
                2 => SortColumn::Size,
                3 => SortColumn::Date,
                4 => SortColumn::Unsorted,
                _ => SortColumn::Name,
            };
            target.sort = SortSpec { column: col, reverse: audit.boolean(sec, "negative Sortorder") };
        }
        if let Some(menu) = ini.section("DirMenu") {
            let mut list = Vec::new();
            for i in 1..1000 {
                let Some(name) = audit.text(&menu.name, &format!("menu{i}")) else { break };
                let command = audit.text(&menu.name, &format!("cmd{i}")).unwrap_or("").trim();
                let path = command.get(..3).filter(|head| head.eq_ignore_ascii_case("cd "))
                    .map_or(command, |_| command[3..].trim());
                let target = audit.text(&menu.name, &format!("path{i}")).unwrap_or("").trim().to_owned();
                list.push(HotlistEntry { name: name.to_string(), path: path.to_owned(), target });
            }
            if !list.is_empty() {
                self.hotlist = list;
            }
        }
        if let Some(h) = ini.section("Command line history") {
            self.cmd_history = h.entries.iter().take(MAX_HISTORY).map(|(key, value)| {
                audit.note(&h.name, key, "Used command history text");
                value.clone()
            }).collect();
        }
        if let Some(h) = ini.section("SearchName") {
            let list: Vec<String> = h.entries.iter().filter(|(_, value)| !value.is_empty()).map(|(key, value)| {
                audit.note(&h.name, key, "Used search history text");
                value.clone()
            }).collect();
            if !list.is_empty() {
                self.search_history = list;
            }
        }
        crate::sync::import_tc_profiles(ini, &mut self.tool_profiles, |key, status| {
            audit.note("SyncOptions", key, status);
        });
        crate::rename::import_tc_profiles(ini, &mut self.tool_profiles, |key, status| {
            audit.note("Rename", key, status);
        });
        let (presets, skipped) = crate::search::import_presets(ini);
        for incoming in presets {
            for suffix in ["SearchFor", "SearchIn", "SearchText", "SearchFlags", "plugin"] {
                let key = format!("{}_{suffix}", incoming.name);
                if ini.get("Searches", &key).is_some() {
                    audit.note("Searches", &key, "Recognized saved search setting");
                }
            }
            if !self.search_presets.iter().any(|preset| preset.name.eq_ignore_ascii_case(&incoming.name)) {
                self.search_presets.push(incoming);
            }
        }
        crate::associations::refresh_presets(&mut self.associations, &self.search_presets, &self.plugins);
        if ini.get("Configuration", "ColorFilters").is_some() {
            self.file_colors_enabled = audit.boolean("Configuration", "ColorFilters");
        }
        if let Some(mode) = audit.integer("Configuration", "SyncChangeDirMode").filter(|mode| (0..=7).contains(mode)) {
            self.sync_change_dir_mode = mode as u8;
        }
        if self.file_colors.is_empty() {
            self.file_colors = crate::file_colors::import_tc(ini, &self.search_presets, &self.plugins, |section, key, status| {
                audit.note(section, key, status);
            });
        }
        crate::file_colors::refresh(&mut self.file_colors, &self.search_presets, &self.plugins);
        (skipped, audit.finish())
    }

    pub fn push_history(list: &mut Vec<String>, value: &str) {
        if value.trim().is_empty() {
            return;
        }
        list.retain(|v| v != value);
        list.insert(0, value.to_string());
        list.truncate(MAX_HISTORY);
    }

    pub(crate) fn file_program(&self, name: &str, viewer: bool) -> &str {
        self.file_program_for_path(name, None, viewer)
    }

    pub(crate) fn file_program_for_path(&self, name: &str, path: Option<&Path>, viewer: bool) -> &str {
        let fallback = if viewer { &self.viewer } else { &self.editor };
        crate::associations::choose(&self.associations, name, path, viewer, fallback)
    }
}

fn history_key(section: &str, key: &str) -> bool {
    let prefixes = if section == "frequentfolders" { ["path", "count"] } else { ["", "visible"] };
    prefixes.iter().any(|prefix| key.strip_prefix(prefix).is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
}

fn site_section(name: &str) -> bool {
    name.strip_prefix("site").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tc_import_report_distinguishes_used_invalid_and_unknown_keys_without_copying_private_values() {
        let ini = Ini::parse("[Configuration]\nDarkMode=2\nPopupDelay=bad\nUnknown=secret\n[left]\npath=C:\\Private Folder\nnegative Sortorder=yes\n[Shortcuts]\nCA+F8=cm_List\nCA+F8_params=private\n[Command line history]\n0=command with secret\n");
        let mut cfg = Config::default();
        let (_, report) = cfg.import_tc_audit(&ini);
        assert!(report.contains("DarkMode — Used integer (2)"));
        assert!(report.contains("PopupDelay — Ignored invalid integer"));
        assert!(report.contains("Unknown — Unmapped"));
        assert!(report.contains("negative Sortorder — Used boolean (true)"));
        assert!(report.contains("CA+F8_params — Used shortcut text"));
        assert!(report.contains("[Command line history] 0 — Used command history text"));
        assert!(!report.contains("secret") && !report.contains("Private Folder"));
        assert_eq!(cfg.left.tabs[0], r"C:\Private Folder");
        assert!(cfg.left.sort.reverse);
    }

    #[test]
    fn tc_import_reads_sync_and_rename_profiles_and_reports_unsupported_options() {
        let input = Ini::parse(concat!(
            "[SyncOptions]\nWork_L=C:\\one\nWork_R=D:\\two\nWork_Wcs=*.txt\nWork_Flags=11|63|-8\n",
            "Restricted_L=C:\\one\nRestricted_R=D:\\two\nRestricted_Wcs=>Shared\nRestricted_Flags=1|63|0|7\n",
            "[Rename]\nNumber_name=[N]_[C]\nNumber_ext=[E]\nNumber_params=0|9|2|3|0|0|0|0|0\n",
            "Unsupported_name=[N]_[T2]\nUnsupported_ext=[E]\nUnsupported_params=0|1|1|1\n",
        ));
        let mut cfg = Config::default();
        let (_, report) = cfg.import_tc_audit(&input);
        let profile = "SyncProfile:Work";
        assert_eq!(cfg.tool_profiles.get(profile, "Left"), Some(r"C:\one"));
        assert_eq!(cfg.tool_profiles.get(profile, "Right"), Some(r"D:\two"));
        assert_eq!(cfg.tool_profiles.get(profile, "Mask"), Some("*.txt"));
        assert!(cfg.tool_profiles.get_bool(profile, "Subdirectories", false));
        assert!(cfg.tool_profiles.get_bool(profile, "ByContent", false));
        assert!(cfg.tool_profiles.get_bool(profile, "Asymmetric", false));
        assert!(cfg.tool_profiles.section("SyncProfile:Restricted").is_none());
        assert_eq!(cfg.tool_profiles.get("RenameProfile:Number", "Name"), Some("\"[N]_[C]\""));
        assert_eq!(cfg.tool_profiles.get_i64("RenameProfile:Number", "CounterStart"), Some(9));
        assert_eq!(cfg.tool_profiles.get_i64("RenameProfile:Number", "CounterStep"), Some(2));
        assert_eq!(cfg.tool_profiles.get_i64("RenameProfile:Number", "CounterDigits"), Some(3));
        assert!(cfg.tool_profiles.section("RenameProfile:Unsupported").is_none());
        assert!(report.contains("Restricted_Flags — Skipped synchronization profile"));
        assert!(report.contains("Unsupported_params — Skipped rename profile"));

        cfg.tool_profiles.set(profile, "Mask", "*.md");
        let (_, report) = cfg.import_tc_audit(&input);
        assert_eq!(cfg.tool_profiles.get(profile, "Mask"), Some("*.md"));
        assert!(report.contains("Work_Flags — Kept existing synchronization profile"));
        assert!(report.contains("Number_params — Kept existing rename profile"));
    }

    #[test]
    fn alternate_ftp_profile_keeps_main_connections_and_total_commander_settings() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("mcommander.ini");
        let ftp = dir.path().join("other-ftp.ini");
        std::fs::write(&main, "[Site1]\nname=Main\nhost=localhost\n").unwrap();
        std::fs::write(&ftp, "[connections]\n1=From TC\n[From TC]\nhost=example.test\nusername=test\n").unwrap();
        let mut cfg = Config::load(main.clone());
        cfg.use_site_file(ftp.clone()).unwrap();
        assert_eq!(cfg.sites[0].name, "From TC");
        cfg.sites[0].name = "Edited".into();
        cfg.save().unwrap();
        assert_eq!(Config::load(main.clone()).sites[0].name, "Main");
        let saved = Ini::load_tc(&ftp).unwrap();
        assert_eq!(saved.get("From TC", "host"), Some("example.test"));
        let mut reloaded = Config::load(main);
        reloaded.use_site_file(ftp).unwrap();
        assert_eq!(reloaded.sites[0].name, "Edited");
    }

    #[test]
    fn save_preserves_extension_keys_and_does_not_restore_removed_records() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.ini");
        std::fs::write(&file, "[Configuration]\nUnknown=Русский\nVerifyCopy=1\nListerCodePage=1251\n[Extension]\nEnabled=1\n[Hotlist]\nname1=old\npath1=C:\\old\n[Site1]\nname=removed\nhost=localhost\n").unwrap();
        let mut cfg = Config::load(file.clone());
        assert!(cfg.verify_copy);
        assert_eq!(cfg.lister_code_page, Some(1251));
        cfg.hotlist.clear();
        cfg.sites.clear();
        cfg.lister_code_page = None;
        cfg.save().unwrap();
        let ini = Ini::load(&file).unwrap();
        assert_eq!(ini.get("Configuration", "Unknown"), Some("Русский"));
        assert_eq!(ini.get("Extension", "Enabled"), Some("1"));
        assert_eq!(ini.get("Configuration", "ListerCodePage"), None);
        assert_eq!(ini.get("Hotlist", "name1"), None);
        assert!(ini.section("Site1").is_none());
    }

    const TC_INI: &str = r"[Configuration]
AltSearch=2
QuickSearchAutoFilter=2
QuickSearchMatchBeginning=0
QuickSearchExactMatch=1
DarkMode=0
ShowHiddenSystem=2
DirBrackets=1
[DirMenu]
menu1=Downloads
cmd1=cd c:\Users\me\Downloads
menu2=-
menu3=Games
cmd3=cd D:\Games
[left]
path=d:\Work\Website\
sortorder=3
negative Sortorder=1
[right]
path=c:\Users\me\Downloads\
[Command line history]
0=code .
1=cmd
";

    #[test]
    fn file_visibility_migrates_legacy_ini_and_round_trips_both_options() {
        let legacy = Config::from_ini(&Ini::parse("[Configuration]\nShowHidden=1\n"));
        assert!(legacy.show_hidden && legacy.show_system);
        for (value, hidden, system) in [(0, false, false), (1, true, true), (2, true, false), (3, false, true)] {
            let mut cfg = legacy.clone();
            cfg.import_tc(&Ini::parse(&format!("[Configuration]\nShowHiddenSystem={value}\n")));
            let saved = Config::from_ini(&cfg.to_ini());
            assert_eq!((saved.show_hidden, saved.show_system), (hidden, system));
        }
    }

    #[test]
    fn p2_settings_keep_more_than_64_tabs_and_preserve_sparse_selection() {
        let mut ini = Ini::parse("[Left]\ntab1=C:\\first\nTab70=C:\\second\nlocked70=Name\nTAB90=C:\\last\nActiveTab=70\n");
        let sparse = Config::from_ini(&ini);
        assert_eq!(sparse.left.tabs, [r"C:\first", r"C:\second", r"C:\last"]);
        assert_eq!(sparse.left.active_tab, 1);
        assert_eq!(sparse.left.locked_tabs.get(&1).map(String::as_str), Some("Name"));
        for i in 100..180 {
            ini.set("Left", &format!("tab{i}"), format!(r"C:\{i}"));
        }
        let config = Config::from_ini(&ini);
        assert_eq!(config.left.tabs.len(), 83);
        assert_eq!(Config::from_ini(&config.to_ini()).left.tabs, config.left.tabs);
        let mut imported = Config::default();
        imported.import_tc(&Ini::parse("[lefttabs]\n2_path=C:\\first\n80_path=C:\\last\nactivetab=78\n[left]\npath=C:\\current\n"));
        assert_eq!(imported.left.tabs, [r"C:\first", r"C:\current", r"C:\last"]);
        assert_eq!(imported.left.active_tab, 1);
    }

    #[test]
    fn imports_total_commander_settings() {
        let mut c = Config::default();
        c.import_tc(&Ini::parse(TC_INI));
        assert_eq!(c.quick_search, QuickSearchMode::Letters);
        assert!(c.filter_while_searching && !c.quick_search_beginning && c.quick_search_exact_end);
        assert_eq!(c.theme, ThemeMode::Light);
        assert!(c.show_hidden);
        assert_eq!(c.left.tabs, vec![r"d:\Work\Website\".to_string()]);
        assert_eq!(c.left.sort, SortSpec { column: SortColumn::Date, reverse: true });
        assert_eq!(c.right.tabs[0], r"c:\Users\me\Downloads\");
        assert_eq!(c.hotlist.len(), 3);
        assert_eq!(c.hotlist[0], HotlistEntry::path("Downloads", r"c:\Users\me\Downloads"));
        assert_eq!(c.hotlist[1].path, "");
        assert_eq!(c.cmd_history, vec!["code .".to_string(), "cmd".to_string()]);
        // TC's default mouse mode: the right button selects.
        assert!(c.right_button_select);
        c.import_tc(&Ini::parse("[Configuration]
UseRightButton=0
PopupDelay=800
"));
        assert!(!c.right_button_select);
        assert_eq!(c.popup_delay_ms, 800);
    }

    #[test]
    fn viewer_mode_preserves_existing_settings_and_imports_total_commander_modes() {
        let legacy = Ini::parse("[Configuration]\nViewer=old-viewer.exe %1\nViewSelected=1\n");
        let mut cfg = Config::from_ini(&legacy);
        assert!(!cfg.view_external_by_default);
        assert!(cfg.view_selected);
        assert_eq!(cfg.viewer, "old-viewer.exe %1");

        let input = Ini::parse("[Configuration]\nViewer=other-viewer.exe %1\nViewertype=2\n");
        cfg.import_tc(&input);
        let mut saved = Config::from_ini(&cfg.to_ini());
        assert!(saved.view_external_by_default);
        assert!(saved.view_selected);
        assert_eq!(saved.viewer, "other-viewer.exe %1");

        for (mode, selected) in [(0, false), (1, true)] {
            saved.import_tc(&Ini::parse(&format!("[Configuration]\nViewertype={mode}\n")));
            assert!(!saved.view_external_by_default);
            assert_eq!(saved.view_selected, selected);
            assert_eq!(saved.viewer, "other-viewer.exe %1");
        }
    }

    #[test]
    fn imported_cyrillic_search_history_is_restored_without_replacing_local_queries() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("wincmd.ini");
        let (ansi, _, errors) = encoding_rs::WINDOWS_1251.encode("[SearchName]\r\n0=Passengers\r\n1=Пассажиры\r\n2=Я легенда\r\n");
        assert!(!errors);
        std::fs::write(&source, &ansi).unwrap();
        let repaired = Ini::parse(&crate::ini::decode_tc_text(&ansi, 1251));
        let mut fresh = Config::default();
        fresh.import_tc(&repaired);
        assert_eq!(fresh.search_history, ["Passengers", "Пассажиры", "Я легенда"]);

        let legacy = Ini::parse(&crate::ini::decode_text(&ansi));
        let mut existing = Config {
            file: dir.path().join("mcommander.ini"),
            imported_from: Some(source.to_string_lossy().into_owned()),
            search_history: vec!["café".into(), legacy.get("SearchName", "1").unwrap().into(), "Локальный запрос".into(), "Passengers".into()],
            ..Config::default()
        };
        existing.repair_tc_search_history(1251);
        assert_eq!(existing.search_history, ["café", "Пассажиры", "Локальный запрос", "Passengers"]);
        existing.save().unwrap();
        assert_eq!(Config::load(existing.file).search_history, existing.search_history);
    }

    #[test]
    fn numpad_directory_selection_defaults_on_and_respects_saved_and_imported_settings() {
        assert!(Config::default().num_plus_selects_dirs);
        let mut c = Config::from_ini(&Ini::parse("[Configuration]\nNumPlusSelectsDirs=0\n"));
        assert!(!c.num_plus_selects_dirs);
        c.import_tc(&Ini::parse("[Configuration]\n"));
        assert!(!c.num_plus_selects_dirs);
        c.import_tc(&Ini::parse("[Configuration]\nMarkDirectories=1\n"));
        assert!(c.num_plus_selects_dirs);
        c.import_tc(&Ini::parse("[Configuration]\nMarkDirectories=0\n"));
        assert!(!c.num_plus_selects_dirs);
    }

    #[test]
    fn total_commander_import_keeps_local_window_placement() {
        let ini = Ini::parse("[5120x1440 (8x16)]\nx=2010\ny=66\ndx=4000\ndy=1201\nmaximized=1\n");
        for (window, maximized) in [(None, false), (Some([-850.0, 20.0, 900.0, 700.0]), true)] {
            let mut cfg = Config { window, maximized, ..Config::default() };
            cfg.import_tc(&ini);
            assert_eq!(cfg.window, window);
            assert_eq!(cfg.maximized, maximized);
        }
    }

    #[test]
    fn rejects_invalid_saved_window_placement() {
        for window in ["NaN,0,1100,820", "0,0,inf,820", "0,typo,0,1100,820", "0,0,1100,0"] {
            let ini = Ini::parse(&format!("[Layout]\nwindow={window}\n"));
            assert_eq!(Config::from_ini(&ini).window, None, "{window}");
        }
    }

    #[test]
    fn file_operation_preferences_have_safe_defaults_and_round_trip() {
        let mut cfg = Config::default();
        assert!(cfg.confirm_drag_transfer && cfg.preserve_folder_times && cfg.confirm_protected_overwrite);
        assert!(cfg.confirm_protected_delete && cfg.confirm_nonempty_delete);
        assert!(!cfg.single_click_open && !cfg.unbuffered_large_copy);
        assert!(cfg.operation_sound.is_empty());
        cfg.confirm_drag_transfer = false;
        cfg.confirm_protected_overwrite = false;
        cfg.confirm_protected_delete = false;
        cfg.confirm_nonempty_delete = false;
        cfg.preserve_folder_times = false;
        cfg.single_click_open = true;
        cfg.unbuffered_large_copy = true;
        cfg.operation_sound = String::from(r"C:\Sounds\Готово.wav");
        cfg.operation_sound_seconds = 42;
        let read = Config::from_ini(&Ini::parse(&cfg.to_ini().to_string()));
        assert!(!read.confirm_drag_transfer && !read.preserve_folder_times && !read.confirm_protected_overwrite);
        assert!(!read.confirm_protected_delete && !read.confirm_nonempty_delete);
        assert!(read.single_click_open && read.unbuffered_large_copy);
        assert_eq!(read.operation_sound, cfg.operation_sound);
        assert_eq!(read.operation_sound_seconds, 42);
    }

    #[test]
    fn rename_selection_defaults_to_the_full_name_and_preserves_saved_and_imported_settings() {
        let empty = Ini::parse("[Configuration]\n");
        assert!(!Config::from_ini(&empty).rename_select_only_name);
        let mut cfg = Config::default();
        for value in [true, false] {
            let source = Ini::parse(&format!("[Configuration]\nRenameSelOnlyName={}\n", u8::from(value)));
            cfg.import_tc(&source);
            assert_eq!(cfg.rename_select_only_name, value);
            cfg.import_tc(&empty);
            assert_eq!(cfg.rename_select_only_name, value);
            assert_eq!(Config::from_ini(&cfg.to_ini()).rename_select_only_name, value);
        }
    }

    #[test]
    fn interface_scale_ini_defaults_and_normalizes_to_five_percent_steps() {
        for (setting, expected) in [("", 100), ("invalid", 100), ("-5", 90), ("80", 90),
            ("85", 90), ("90", 90), ("92", 90), ("93", 95), ("127", 125), ("128", 130), ("140", 140), ("999", 140)]
        {
            let ini = Ini::parse(&format!("[Configuration]\nInterfaceScale={setting}\n"));
            let config = Config::from_ini(&ini);
            assert_eq!(config.interface_scale.percent(), expected, "{setting:?}");
            let saved = config.to_ini();
            assert_eq!(saved.get("Configuration", "InterfaceScale").unwrap(), expected.to_string());
        }
        assert_eq!(Config::default().interface_scale.percent(), 100);
        assert_eq!(Config::from_ini(&Ini::parse("[Configuration]\nFontSize=14\n")).interface_scale.percent(), 100);
    }

    #[test]
    fn file_extensions_align_when_the_profile_has_no_saved_preference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcommander.ini");
        for (contents, aligned) in [
            ("[Configuration]\n", true),
            ("[Configuration]\nAligned extension=0\n", false),
            ("[Configuration]\nAligned extension=1\n", true),
        ] {
            std::fs::write(&path, contents).unwrap();
            assert_eq!(Config::load(path.clone()).panel_formats.separate_extension, aligned);
        }
    }

    #[test]
    fn config_round_trips_through_ini() {
        let mut c = Config::default();
        c.theme = ThemeMode::Dark;
        c.font_family = "Yu Gothic UI".into();
        c.font_size = 16.0;
        c.quick_search = QuickSearchMode::Alt;
        c.filter_while_searching = true;
        c.left.tabs = vec!["c:\\".into(), "d:\\x\\".into()];
        c.left.active_tab = 1;
        c.left.locked_tabs.insert(0, String::new());
        c.left.locked_tabs.insert(1, "Проекты".into());
        c.left.sort = SortSpec { column: SortColumn::Size, reverse: true };
        c.right.view = ViewMode::Brief;
        c.hotlist.push(HotlistEntry::path("Src", "d:\\src"));
        c.cmd_history = vec!["code .".into()];
        c.columns = [90.0, 70.0, 120.0, 44.0];
        c.window = Some([10.0, 20.0, 1100.0, 900.0]);
        c.right_button_select = false;
        c.popup_delay_ms = 700;
        let back = Config::from_ini(&Ini::parse(&c.to_ini().to_string()));
        assert_eq!(back.theme, ThemeMode::Dark);
        assert_eq!(back.font_family, c.font_family);
        assert_eq!(back.font_size, c.font_size);
        assert_eq!(back.quick_search, QuickSearchMode::Alt);
        assert!(back.filter_while_searching);
        assert_eq!(back.left.tabs, c.left.tabs);
        assert_eq!(back.left.locked_tabs, c.left.locked_tabs);
        assert_eq!(back.left.active_tab, 1);
        assert_eq!(back.left.sort, c.left.sort);
        assert_eq!(back.right.view, ViewMode::Brief);
        assert_eq!(back.hotlist, c.hotlist);
        assert_eq!(back.cmd_history, c.cmd_history);
        assert_eq!(back.columns, c.columns);
        assert_eq!(back.window, c.window);
        assert!(!back.right_button_select);
        assert_eq!(back.popup_delay_ms, 700);
    }

    #[test]
    fn legacy_settings_keep_the_default_font_family() {
        let cfg = Config::from_ini(&Ini::parse("[Configuration]\nFontSize=14.5\n"));
        assert_eq!(cfg.font_family, crate::fonts::DEFAULT_UI_FONT);
        assert_eq!(cfg.font_size, 14.5);
    }

    #[test]
    fn history_dedupes_and_caps() {
        let mut h = vec!["a".to_string(), "b".to_string()];
        Config::push_history(&mut h, "b");
        assert_eq!(h, vec!["b", "a"]);
        for i in 0..50 {
            Config::push_history(&mut h, &i.to_string());
        }
        assert_eq!(h.len(), MAX_HISTORY);
    }
}
