//! Internal commands (the equivalent of Total Commander's `cm_*` commands),
//! their default keyboard bindings and the main menu layout.

use crate::panel::Side;
use crate::vfs::SortColumn;
use egui::{Key, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabAction {
    Activate,
    Duplicate,
    Rename,
    ToggleLock,
    LockWithNavigation,
    ToggleLockWithNavigation,
    SetLock { locked: bool, allow_navigation: bool },
    ReturnToLockedPath,
    Move { right: bool },
    ContextMenu,
    CopyToOther,
    CopyToOtherBackground,
    SaveFile { both: bool },
    LoadFile { append: bool },
    Close,
    CloseOthers,
    CloseDuplicates,
    List,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    // Cursor
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Left,
    Right,
    SelectUp,
    SelectDown,
    // Panels and navigation
    SwitchPanel,
    Open,
    OpenShell,
    Parent,
    Root,
    Reread,
    RereadWithOptions { icons: bool, view: bool },
    OpenTransferQueue,
    QueueTransfer { moving: bool },
    OpenInSide(Side),
    TransferDirectory(Side),
    TargetEqualsSource,
    Exchange,
    HistoryBack,
    HistoryForward,
    HistoryLocal(bool),
    HistoryMenu,
    HistoryMenuAll,
    PlacesMenu(Side),
    OpenPlace(Side, crate::win::places::Place),
    DriveMenu(Side),
    DriveByIndex(i32),
    DriveContextMenu,
    InternalContextMenu { cursor_only: bool },
    DirectorySortByName(Option<bool>),
    ThumbnailZoom { increase: bool, percent: Option<u16> },
    GotoDrive(Side, char),
    GotoSourceDrive(char),
    OpenSourcePlace(crate::win::places::Place),
    MoveFileCursor(FileCursor),
    SetWindowState(WindowState),
    ClearCommandLine,
    GotoRemoteDrive(Side, u64),
    GotoPath(String),
    NetworkDrives,
    BrowseNetwork(Side),
    MapNetworkDrive,
    DisconnectNetworkDrive,
    /// Saved FTP/SFTP connections (Ctrl+F).
    FtpConnect,
    /// Connect to a URL or host (Ctrl+N).
    FtpNew,
    /// Disconnect the server in the active panel (Ctrl+Shift+F).
    FtpDisconnect,
    FtpHiddenFiles,
    FtpAbort,
    FtpResumeDownload,
    FtpSelectTransferMode,
    FtpAddToList,
    FtpDownloadList,
    /// Jump to entry n of the active tab's directory history.
    HistoryGoto(usize),
    FrequentFolder(std::path::PathBuf),
    // View
    Brief,
    Comments(PanelRef),
    Full,
    Thumbnails,
    SortBy(SortColumn),
    SortSecondary { column: SortColumn, remove_if_present: bool },
    ReverseSort,
    ShowAll,
    ShowOnlySelected,
    ShowPrograms,
    ShowCustom,
    ShowCustomIn(PanelRef),
    LastCustomFilter(PanelRef),
    StoreFilter { panel: PanelRef, restore: bool },
    ToggleHidden,
    ToggleVisibility(Visibility),
    SetVisibility(Visibility, bool),
    SetSessionVisibility(Visibility, Option<bool>),
    FocusMainMenu,
    ConfigurePage(crate::dialogs::OptionsPage),
    ToggleFileColors,
    SetFileColors(bool),
    ToggleIgnoreList,
    SetIgnoreList(bool),
    SetWatchDirs(Option<bool>),
    QuickView,
    UpdateQuickView,
    CommandBrowser,
    CommandPalette,
    QuickViewBuiltin { separate: bool },
    QuickViewAt { panel: Side, builtin: bool, enabled: Option<bool> },
    ToggleStackedPanels,
    SyncChangeDir,
    SetSyncChangeDir(bool),    QuickViewSeparate,
    SetQuickView { separate: bool, enabled: bool, builtin: bool },
    SetPanelView { panel: PanelRef, view: crate::config::ViewMode, enabled: Option<bool> },
    SetStackedPanels(bool),
    EditPath(PanelRef),
    DriveMenuSource,
    /// Quick search box with the filter on (Ctrl+S).
    QuickFilter,
    /// The same with the last filter brought back (Ctrl+Shift+S).
    QuickFilterLast,
    /// Quick search box with the filter off.
    QuickSearchNoFilter,
    /// Quick search box, filter as it was.
    ShowQuickSearch,
    /// The filter button of the quick search box.
    QuickFilterToggle,
    BranchView,
    SetBranchView { selected_only: bool, enabled: Option<bool> },
    NewTab,
    CurrentTab(TabAction),
    TabAt(Side, u64, TabAction),
    NextTab,
    PrevTab,
    OpenDirInNewTab,
    OpenDirInOtherTab,
    ExchangeTabs,
    // Selection
    Select,
    SelectSpace,
    SelectGroup,
    UnselectGroup,
    UnselectGroupConfigured,
    SelectGroupByType { select: bool, folders: Option<bool> },
    UnselectConfigured,
    UnselectConfiguredFromCursor(i32),
    MarkName { select: bool, include_extension: bool },
    MarkFromCursor { stride: i32, count: Option<usize>, folders: Option<bool>, selected: Option<bool> },
    SelectAll,
    MarkEntries { folders: Option<bool>, selected: Option<bool> },
    UnselectAll,
    InvertSelection,
    SelectSameExt,
    UnselectSameExt,
    SelectGroupWithCurrentExtension(bool),
    MarkCurrentDirectory(bool),
    SaveSelection,
    RestoreSelection,
    CopyNames,
    CopyFullNames,
    CopyDetails,
    CopyListing { paths: bool, network: bool, details: bool, headers: bool },
    CopyPanelPath { target: bool },
    CopyDirectories,
    CompareDirs,
    CompareDirectoryOptions { recursive: bool, mode: u8 },
    MarkNewerHideSame,
    SyncDirs,
    CdTree,
    /// Separate folder trees: 0 none, 1 one for both panels, 2 one per panel.
    SeparateTree(u8),
    /// Cycle through one tree, two trees and none (Ctrl+Shift+F8).
    SwitchSeparateTree,
    /// Turn n separate trees on, or off when they are shown.
    ToggleSeparateTree(u8),
    /// Put the keyboard into a separate tree.
    FocusTree(PanelRef),
    /// Between the file list and its separate tree (Shift+Tab).
    ToggleTreeFocus,
    // File operations
    View,
    ViewAlternate,
    ViewOtherViewer,
    ViewInternal(bool),
    ViewLister(bool),
    ViewExternal,
    ViewOptions { mode: Box<Cmd>, options: String, path: String },
    RunFileAction { command: String, paths: Vec<std::path::PathBuf> },
    DropFolder { sources: Vec<crate::ops::Source>, location: crate::vfs::Location, modifiers: Modifiers },
    Edit,
    EditNew,
    CreateNewFile,
    EditOptions(crate::buttonbar::EditSwitches),
    Copy,
    TransferOptions { moving: bool, switches: crate::buttonbar::TransferSwitches },
    CopySame,
    CreateShortcuts,
    ShortcutOptions(crate::buttonbar::TransferSwitches),
    VolumeLabel,
    SystemAssociations,
    SplitFile,
    EncodeMime,
    DecodeMime,
    PrintDirectory { recursive: bool },
    PrintFileContents,
    PrintCursorFile,
    PrintMenu,
    SystemInformation,
    CheckForUpdates,
    CombineFiles,
    SaveSelectionDialog { ansi: bool },
    SaveDetailsDialog { ansi: bool, headers: bool },
    LoadSelectionDialog,
    LoadClipboardSelection,
    Move,
    Rename,
    RenameSelected,
    RenameAtCursor,
    MkDir,
    MkDirOther,
    FolderOptions { other: bool, switches: crate::buttonbar::FolderSwitches },
    Delete,
    DeleteNow,
    RecycleBinMenu(egui::Pos2),
    Pack,
    MovePack,
    ArchiveOptions { unpack: bool, moving: bool, args: String },
    UnlockArchive,
    Unpack,
    TestArchive,
    Properties,
    DirectorySharingProperties,
    FileSecurityProperties,
    EditNtfsSecurity { audit: bool },
    EditComment,
    Attributes,
    AttributeOptions(String),
    SyncOpen(String),
    MultiRenamePreset(String),
    OpenLanguageFile(String),
    OccupiedSpace,
    AllDirSizes,
    MultiRename,
    Search,
    SearchInDirectory { drive: Option<char> },
    SearchStandalone,
    PanelTree(PanelRef),
    CompareContent,
    Checksum,
    VerifyChecksums,
    Hotlist,
    HotlistAt { side: Side, at: egui::Pos2 },
    AddToHotlist,
    RemoveFromHotlist(usize),
    HotlistSubmenu(Vec<crate::config::HotlistEntry>),
    ApplyHotlist(crate::config::HotlistEntry),
    ConfigureHotlist,
    ClipCopy,
    ClipCut,
    ClipPaste,
    ContextMenu { extended: bool },
    PointerContextMenu { at: egui::Pos2, background: bool, extended: bool },
    FolderContextMenu { side: Side, dir: std::path::PathBuf, at: egui::Pos2, extended: bool },
    OpenTerminal,
    OpenWsl,
    OpenExplorer,
    OpenDesktop,
    // Command line
    CmdHistory,
    CompletePath,
    ApplyCompletedPath(Option<Side>, String),
    PrevCommand,
    NextCommand,
    ExecuteCommandLine { keep_open: bool },
    CmdAddName,
    CmdAddPath,
    CmdCopyPath,
    CmdCopyTargetPath,
    FocusCmdLine,
    FocusPanel,
    FocusPanelAt(PanelRef),
    PanelCommand(PanelRef, Box<Cmd>),
    ActivateTab(PanelRef, usize),
    ActivateTabFromEnd(PanelRef, usize),
    // Application
    Options,
    ToggleTheme,
    SetDarkMode(bool),
    ImportTc,
    SaveSettings,
    SaveWindowPosition,
    SaveDirectoryHistory,
    EditSettingsFiles,
    About,
    VisitCompatibilityHomepage,
    KeyboardHelp,
    HelpIndex,
    Exit,
    /// Run an external command line in the active directory.
    Run(String),
    /// Run a button bar button; `dropped` are files dragged onto it.
    RunButton { button: Box<crate::buttonbar::BarButton>, dropped: Vec<std::path::PathBuf> },
    RunButtonAsAdministrator(Box<crate::buttonbar::BarButton>),
    UserCommand { name: String, params: String },
    OpenStartMenu,
    StartSubmenu(Vec<usize>),
    ConfigureStartMenu,
    ConfigureMainMenu,
    ConfigureShortcuts,
    ConfigureColumns,
    FocusButtonBar(crate::buttonbar::BarKind),
    ReloadSelectedThumbnails,
    ChangeArchiveEncoding,
    ShowFileHint,
    OpenAsUser,
    ShellNewMenu,
    AdministerServer,
    ShowFileUser,
    ModernShare,
    LoadContentFields { selected: bool },
    StopContentFields,
    ConfigureViews(bool),
    ToggleAutoView,
    ViewModesMenu(PanelRef),
    ApplyViewMode(PanelRef, Option<crate::view_modes::ModeId>),
    NumberedViewMode(PanelRef, usize),
    NamedViewMode(PanelRef, String),
    ConfigurePlugins,
    UnloadPlugins,
    ColumnSet(usize),
    ColumnSetAt(PanelRef, usize),
    CustomViewMenu(PanelRef),
    SetAllTabsLock { locked: bool, resets: bool },
    StartMenuItem(usize),
    StepDrive(bool),
    CycleColumns(bool),
    SortColumnNumber(usize),
    SortParameter(Box<Cmd>, i32),
    OpenNamedSite(String),
    LoadTabs { name: String, side: Option<Side>, append: bool },
    SaveTabs { name: String, side: Option<Side>, both: bool },
    SaveFileSelection { name: String, details: bool, ansi: bool, headers: bool },
    LoadFileSelection(String),
    LoadFileList { name: String, quiet: bool },
    ZipFromList(String),
    SelectBySpec(String),
    SelectBySpecOnPanels { spec: String, flags: String },
    OpenNamedColumnSet { name: String, panels: char },
    OpenButtonBar { name: String, kind: crate::buttonbar::BarKind, popup: bool },
    LoadSearchPreset(String),
    /// "Change button bar" dialog, optionally with a button selected.
    ConfigureBar(crate::buttonbar::BarKind),
    EditBarButton(crate::buttonbar::BarKind, usize),
    DeleteBarButton(crate::buttonbar::BarKind, usize),
    CopyBarButton { kind: crate::buttonbar::BarKind, index: usize, cut: bool },
    PasteBarButton { kind: crate::buttonbar::BarKind, after: Option<usize>, button: Box<crate::buttonbar::BarButton> },
    /// Show or hide a button bar.
    ToggleBar(crate::buttonbar::BarKind),
    /// Set the left file panel's share of the available width, in percent.
    SetPanelSplit(u8),
    SplitFromSource { percent: i32, relative: bool },
    ReloadIcons { bars_only: bool },
    /// Open main menu number n (0 = Files ... 7 = Help) as a keyboard menu.
    MenuOpen(usize),
    CustomMenuBranch(usize, Vec<usize>),
}

/// Which panel a command means: a fixed side, or the source (active) or
/// target panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelRef {
    Left,
    Right,
    Source,
    Target,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileCursor {
    FirstEntry(usize),
    FirstFile(usize),
    LastFile,
    Relative { forward: bool, selected: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowState {
    Minimized,
    Maximized,
    Restored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Visibility {
    Hidden,
    System,
    DriveButtons,
    TwoDriveBars,
    FlatDriveBar,
    FlatInterface,
    ClickablePath,
    OverlayIcons,
    FileTooltips,
    LongNames,
    LowercaseShortNames,
    DriveCombo,
    Path,
    ColumnHeaders,
    FolderTabs,
    PathButtons,
    Status,
    CommandLine,
    FunctionKeys,
}

impl Visibility {
    pub(crate) fn setting(self, cfg: &mut crate::config::Config) -> &mut bool {
        match self {
            Self::Hidden => &mut cfg.show_hidden,
            Self::System => &mut cfg.show_system,
            Self::DriveButtons => &mut cfg.show_drive_buttons,
            Self::TwoDriveBars => &mut cfg.two_drive_bars,
            Self::FlatDriveBar => &mut cfg.flat_drive_bar,
            Self::FlatInterface => &mut cfg.flat_interface,
            Self::ClickablePath => &mut cfg.clickable_path,
            Self::OverlayIcons => &mut cfg.show_overlay_icons,
            Self::FileTooltips => &mut cfg.show_file_tooltips,
            Self::LongNames => &mut cfg.show_long_names,
            Self::LowercaseShortNames => &mut cfg.lowercase_short_names,
            Self::DriveCombo => &mut cfg.show_drive_combo,
            Self::Path => &mut cfg.show_path,
            Self::ColumnHeaders => &mut cfg.show_column_headers,
            Self::FolderTabs => &mut cfg.show_folder_tabs,
            Self::PathButtons => &mut cfg.show_path_buttons,
            Self::Status => &mut cfg.show_status,
            Self::CommandLine => &mut cfg.show_cmdline,
            Self::FunctionKeys => &mut cfg.show_fkeys,
        }
    }
}

impl PanelRef {
    pub fn side(self, active: Side) -> Side {
        match self {
            PanelRef::Left => Side::Left,
            PanelRef::Right => Side::Right,
            PanelRef::Source => active,
            PanelRef::Target => active.other(),
        }
    }
}

/// An internal command as Total Commander names it in button bars, menus and
/// on the command line (`cm_Copy`), with its number from TC's totalcmd.inc.
pub struct TcCommand {
    pub name: &'static str,
    pub id: u32,
    pub cmd: Cmd,
    pub help: &'static str,
}

/// The `cm_*` commands MCommander understands. Names without a TC number
/// (id 0) are MCommander's own.
pub fn tc_commands() -> &'static [TcCommand] {
    use Cmd::*;
    static LIST: std::sync::LazyLock<Vec<TcCommand>> = std::sync::LazyLock::new(|| {
        use crate::dialogs::{GeneralSection, OptionsPage};
        let c = |name, id, cmd, help| TcCommand { name, id, cmd, help };
        let mut entries = vec![
            c("cm_SrcShort", 301, Brief, "Brief view: only file names"),
            c("cm_SrcComments", 300, Comments(PanelRef::Source), "Comments in the active panel"),
            c("cm_LeftComments", 100, Comments(PanelRef::Left), "Comments in the left panel"),
            c("cm_RightComments", 200, Comments(PanelRef::Right), "Comments in the right panel"),
            c("cm_SrcLong", 302, Full, "Full view: all file details"),
            c("cm_SrcTree", 303, PanelTree(PanelRef::Source), "Directory tree in the active panel"),
            c("cm_LeftTree", 103, PanelTree(PanelRef::Left), "Directory tree in the left panel"),
            c("cm_RightTree", 203, PanelTree(PanelRef::Right), "Directory tree in the right panel"),
            c("cm_SrcThumbs", 269, Thumbnails, "Thumbnails view"),
            c("cm_SrcQuickView", 304, QuickView, "Quick view panel"),
            c("cm_LeftQuickView", 104, QuickViewAt { panel: Side::Left, builtin: false, enabled: None }, "Quick view in the left panel"),
            c("cm_RightQuickView", 204, QuickViewAt { panel: Side::Right, builtin: false, enabled: None }, "Quick view in the right panel"),
            c("cm_VerticalPanels", 305, ToggleStackedPanels, "Show panels above each other"),
            c("cm_SwitchColorsByFileType", 2957, ToggleFileColors, "Toggle colors by file type"),
            c("cm_SyncChangeDir", 2600, SyncChangeDir, "Synchronized directory changes"),
            c("cm_SrcQuickInternalOnly", 306, QuickViewBuiltin { separate: false }, "Quick view panel without plugins"),
            c("cm_LeftQuickInternalOnly", 106, QuickViewAt { panel: Side::Left, builtin: true, enabled: None }, "Quick view in the left panel without plugins"),
            c("cm_RightQuickInternalOnly", 206, QuickViewAt { panel: Side::Right, builtin: true, enabled: None }, "Quick view in the right panel without plugins"),
            c("cm_SrcHideQuickView", 307, SetQuickView { separate: false, enabled: false, builtin: false }, "Close quick view panel"),
            c("cm_LeftHideQuickView", 107, QuickViewAt { panel: Side::Left, builtin: false, enabled: Some(false) }, "Close left quick view"),
            c("cm_RightHideQuickView", 207, QuickViewAt { panel: Side::Right, builtin: false, enabled: Some(false) }, "Close right quick view"),
            c("cm_SeparateQuickView", 2941, QuickViewSeparate, "Separate quick view"),
            c("cm_SeparateQuickInternalOnly", 2942, QuickViewBuiltin { separate: true }, "Separate quick view without plugins"),
            c("cm_SrcOpenDrives", 331, DriveMenuSource, "Open the active drive list"),
            c("cm_SrcTabsList", 5515, CurrentTab(TabAction::List), "List source folder tabs"),
            c("cm_TrgTabsList", 5516, PanelCommand(PanelRef::Target, Box::new(CurrentTab(TabAction::List))), "List target folder tabs"),
            c("cm_LeftTabsList", 5517, PanelCommand(PanelRef::Left, Box::new(CurrentTab(TabAction::List))), "List left folder tabs"),
            c("cm_RightTabsList", 5518, PanelCommand(PanelRef::Right, Box::new(CurrentTab(TabAction::List))), "List right folder tabs"),
            c("cm_SrcPathFocus", 332, EditPath(PanelRef::Source), "Edit source path"),
            c("cm_LeftPathFocus", 132, EditPath(PanelRef::Left), "Edit left path"),
            c("cm_RightPathFocus", 232, EditPath(PanelRef::Right), "Edit right path"),
            c("cm_EditPath", 2912, EditPath(PanelRef::Source), "Edit current path"),
            c("cm_SrcViewModeList", 333, ViewModesMenu(PanelRef::Source), "Show the source view modes"),
            c("cm_LeftViewModeList", 133, ViewModesMenu(PanelRef::Left), "Show the left panel view modes"),
            c("cm_RightViewModeList", 233, ViewModesMenu(PanelRef::Right), "Show the right panel view modes"),
            c("cm_ConfigViewModes", 2939, ConfigureViews(false), "Configure named view modes"),
            c("cm_ConfigViewModeSwitch", 2940, ConfigureViews(true), "Configure automatic view mode switching"),
            c("cm_ToggleAutoViewModeSwitch", 2947, ToggleAutoView, "Toggle automatic view mode switching"),
            c("cm_ListInternalOnly", 1006, ViewInternal(false), "View file under cursor with the internal viewer"),
            c("cm_ListInternalMulti", 2933, ViewInternal(true), "View selected files with the internal viewer"),
            c("cm_ListOnly", 2934, ViewLister(false), "View file under cursor"),
            c("cm_ListMulti", 2935, ViewLister(true), "View selected files"),
            c("cm_ListExternal", 3026, ViewExternal, "Open the file with the external viewer"),
            c("cm_SrcByName", 321, SortBy(SortColumn::Name), "Sort by name"),
            c("cm_SrcByExt", 322, SortBy(SortColumn::Ext), "Sort by extension"),
            c("cm_SrcBySize", 323, SortBy(SortColumn::Size), "Sort by size"),
            c("cm_SrcByDateTime", 324, SortBy(SortColumn::Date), "Sort by date"),
            c("cm_SrcUnsorted", 325, SortBy(SortColumn::Unsorted), "Unsorted"),
            c("cm_SrcNegOrder", 330, ReverseSort, "Reversed sort order"),
            c("cm_SrcAllFiles", 312, ShowAll, "Show all files"),
            c("cm_SrcExecs", 311, ShowPrograms, "Show only programs"),
            c("cm_SrcUserDef", 314, ShowCustom, "Show files of a chosen type"),
            c("cm_LeftUserDef", 114, ShowCustomIn(PanelRef::Left), "Choose a file filter for the left panel"),
            c("cm_RightUserDef", 214, ShowCustomIn(PanelRef::Right), "Choose a file filter for the right panel"),
            c("cm_SrcUserSpec", 313, LastCustomFilter(PanelRef::Source), "Apply the last custom filter"),
            c("cm_LeftUserSpec", 113, LastCustomFilter(PanelRef::Left), "Apply the last left file filter"),
            c("cm_RightUserSpec", 213, LastCustomFilter(PanelRef::Right), "Apply the last right file filter"),
            c("cm_SrcCustomViewMenu", 270, CustomViewMenu(PanelRef::Source), "Open the source custom columns menu"),
            c("cm_LeftCustomViewMenu", 70, CustomViewMenu(PanelRef::Left), "Open the left custom columns menu"),
            c("cm_RightCustomViewMenu", 170, CustomViewMenu(PanelRef::Right), "Open the right custom columns menu"),
            c("cm_LeftSwitchToThisCustomView", 5510, ColumnSetAt(PanelRef::Left, 0), "Switch the left custom columns by number"),
            c("cm_RightSwitchToThisCustomView", 5511, ColumnSetAt(PanelRef::Right, 0), "Switch the right custom columns by number"),
            c("cm_LeftOpenDrives", 131, DriveMenu(Side::Left), "Open the left drive list"),
            c("cm_RightOpenDrives", 231, DriveMenu(Side::Right), "Open the right drive list"),
            c("cm_CDtree", 500, CdTree, "Directory tree"),
            c("cm_SeparateTreeOff", 3200, SeparateTree(0), "No separate tree"),
            c("cm_SeparateTree1", 3201, SeparateTree(1), "One separate tree for both panels"),
            c("cm_SeparateTree2", 3202, SeparateTree(2), "Two separate trees, one for each panel"),
            c("cm_SwitchSeparateTree", 3203, SwitchSeparateTree, "Switch through separate tree options"),
            c("cm_ToggleSeparateTree1", 3204, ToggleSeparateTree(1), "One separate tree on/off"),
            c("cm_ToggleSeparateTree2", 3205, ToggleSeparateTree(2), "Two separate trees on/off"),
            c("cm_FocusLeftTree", 4007, FocusTree(PanelRef::Left), "Focus the left separate tree"),
            c("cm_FocusRightTree", 4008, FocusTree(PanelRef::Right), "Focus the right separate tree"),
            c("cm_FocusSrcTree", 4009, FocusTree(PanelRef::Source), "Focus the source separate tree"),
            c("cm_FocusTrgTree", 4010, FocusTree(PanelRef::Target), "Focus the target separate tree"),
            c("cm_SearchFor", 501, Search, "Find files"),
            c("cm_SearchForInCurDir", 517, SearchInDirectory { drive: None }, "Find files in the folder under the cursor"),
            c("cm_SearchStandalone", 545, SearchStandalone, "Find files in a separate process"),
            c("cm_SetAttrib", 502, Attributes, "Change attributes"),
            c("cm_GetFileSpace", 503, OccupiedSpace, "Calculate occupied space"),
            c("cm_PackFiles", 508, Pack, "Pack files"),
            c("cm_CopyToArchive", 2955, Pack, "Copy to archive"),
            c("cm_MoveToArchive", 2956, MovePack, "Move to archive"),
            c("cm_UnpackFiles", 509, Unpack, "Unpack files"),
            c("cm_ExecuteDOS", 511, OpenTerminal, "Open command prompt window"),
            c("cm_NetConnect", 512, MapNetworkDrive, "Map network drive"),
            c("cm_NetDisconnect", 513, DisconnectNetworkDrive, "Disconnect network drive"),
            c("cm_TestArchive", 518, TestArchive, "Test archives"),
            c("cm_SpreadSelection", 521, SelectGroup, "Select group"),
            c("cm_ShrinkSelection", 522, UnselectGroup, "Unselect group"),
            c("cm_SpreadSelectionCurrentExt", 546, SelectGroupWithCurrentExtension(true), "Select group with the current extension"),
            c("cm_ShrinkSelectionCurrentExt", 547, SelectGroupWithCurrentExtension(false), "Unselect group with the current extension"),
            c("cm_SelectCurrentPath", 537, MarkCurrentDirectory(true), "Select entries in the current file's directory"),
            c("cm_UnselectCurrentPath", 538, MarkCurrentDirectory(false), "Unselect entries in the current file's directory"),
            c("cm_SelectAll", 523, SelectAll, "Select all"),
            c("cm_ClearAll", 524, UnselectAll, "Unselect all"),
            c("cm_ExchangeSelection", 525, InvertSelection, "Invert selection"),
            c("cm_DirectoryHotlist", 526, Hotlist, "Directory hotlist"),
            c("cm_SelectCurrentExtension", 527, SelectSameExt, "Select all files with the same extension"),
            c("cm_UnselectCurrentExtension", 528, UnselectSameExt, "Unselect all files with the same extension"),
            c("cm_RestoreSelection", 529, RestoreSelection, "Restore selection"),
            c("cm_SaveSelection", 530, SaveSelection, "Save selection"),
            c("cm_SelectBoth", 3311, SelectGroupByType { select: true, folders: None }, "Select files and folders by mask"),
            c("cm_SelectFiles", 3312, SelectGroupByType { select: true, folders: Some(false) }, "Select files by mask"),
            c("cm_SelectFolders", 3313, SelectGroupByType { select: true, folders: Some(true) }, "Select folders by mask"),
            c("cm_ClearFiles", 3314, SelectGroupByType { select: false, folders: Some(false) }, "Clear file selection by mask"),
            c("cm_ClearFolders", 3315, SelectGroupByType { select: false, folders: Some(true) }, "Clear folder selection by mask"),
            c("cm_ClearSelCfg", 3316, UnselectGroupConfigured, "Clear selection by configured mask"),
            c("cm_ClearAllCfg", 3306, UnselectConfigured, "Clear selection according to folder selection settings"),
            c("cm_Select", 2936, MarkFromCursor { stride: 1, count: Some(1), folders: None, selected: Some(true) }, "Select the current entry"),
            c("cm_UnSelect", 2937, MarkFromCursor { stride: 1, count: Some(1), folders: None, selected: Some(false) }, "Clear the current entry"),
            c("cm_Reverse", 2938, MarkFromCursor { stride: 1, count: Some(1), folders: None, selected: None }, "Invert the current entry's selection"),
            c("cm_SelectCurrentName", 541, MarkName { select: true, include_extension: false }, "Select entries with the same base name"),
            c("cm_UnselectCurrentName", 542, MarkName { select: false, include_extension: false }, "Clear selection by base name"),
            c("cm_SelectCurrentNameExt", 543, MarkName { select: true, include_extension: true }, "Select entries with the same full name"),
            c("cm_UnselectCurrentNameExt", 544, MarkName { select: false, include_extension: true }, "Clear selection by full name"),
            c("cm_SaveSelectionToFile", 2031, SaveSelectionDialog { ansi: false }, "Save selection to file"),
            c("cm_SaveSelectionToFileA", 2041, SaveSelectionDialog { ansi: true }, "Save selection to ANSI file"),
            c("cm_SaveSelectionToFileW", 2042, SaveSelectionDialog { ansi: false }, "Save selection to Unicode file"),
            c("cm_SaveDetailsToFile", 2039, SaveDetailsDialog { ansi: false, headers: false }, "Save file details"),
            c("cm_SaveDetailsToFileA", 2043, SaveDetailsDialog { ansi: true, headers: false }, "Save file details in ANSI"),
            c("cm_SaveDetailsToFileW", 2044, SaveDetailsDialog { ansi: false, headers: false }, "Save file details in Unicode"),
            c("cm_SaveHdrDetailsToFile", 2093, SaveDetailsDialog { ansi: false, headers: true }, "Save file details with headers"),
            c("cm_SaveHdrDetailsToFileA", 2094, SaveDetailsDialog { ansi: true, headers: true }, "Save file details with headers in ANSI"),
            c("cm_SaveHdrDetailsToFileW", 2095, SaveDetailsDialog { ansi: false, headers: true }, "Save file details with headers in Unicode"),
            c("cm_LoadSelectionFromFile", 2032, LoadSelectionDialog, "Restore selection from file"),
            c("cm_LoadSelectionFromClip", 2033, LoadClipboardSelection, "Restore selection from clipboard"),
            c("cm_CreateShortcut", 1004, CreateShortcuts, "Create shortcuts in the other panel"),
            c("cm_VolumeId", 505, VolumeLabel, "Change volume label"),
            c("cm_Associate", 507, SystemAssociations, "Show system associations"),
            c("cm_Split", 560, SplitFile, "Split a file"),
            c("cm_Combine", 561, CombineFiles, "Combine file parts"),
            c("cm_Exchange", 531, Exchange, "Swap panels"),
            c("cm_MatchSrc", 532, TargetEqualsSource, "Show the source directory in the target panel"),
            c("cm_ExchangeWithTabs", 535, ExchangeTabs, "Swap panels and their tabs"),
            c("cm_CompareDirs", 533, CompareDirs, "Compare directories"),
            c("cm_CompareDirsWithSubdirs", 536, CompareDirectoryOptions { recursive: true, mode: 0 }, "Compare directories including subdirectories"),
            c("cm_RereadSource", 540, Reread, "Reread source"),
            c("cm_SwitchWatchDirs", 2921, SetWatchDirs(None), "Toggle automatic folder refresh for this session"),
            c("cm_OpenTransferManager", 559, OpenTransferQueue, "Background transfer manager"),
            c("cm_FtpConnect", 550, FtpConnect, "Connect to FTP/SFTP server"),
            c("cm_FtpNew", 551, FtpNew, "New FTP/SFTP connection"),
            c("cm_FtpDisconnect", 552, FtpDisconnect, "Disconnect from server"),
            c("cm_FtpHiddenFiles", 553, FtpHiddenFiles, "Show or hide hidden FTP files"),
            c("cm_FtpAbort", 554, FtpAbort, "Cancel the current FTP command"),
            c("cm_FtpResumeDownload", 555, FtpResumeDownload, "Resume the selected FTP download"),
            c("cm_FtpSelectTransferMode", 556, FtpSelectTransferMode, "Select FTP transfer mode"),
            c("cm_FtpAddToList", 557, FtpAddToList, "Add selected files to a download list"),
            c("cm_FtpConfig", 489, ConfigurePage(crate::dialogs::OptionsPage::Ftp), "Configure FTP defaults"),
            c("cm_FtpDownloadList", 558, FtpDownloadList, "Queue FTP downloads from a list"),
            c("cm_CRCcreate", 564, Checksum, "Create checksum files"),
            c("cm_CRCcheck", 565, VerifyChecksums, "Verify checksum files"),
            c("cm_GoToPreviousDir", 570, HistoryBack, "Back"),
            c("cm_GoToNextDir", 571, HistoryForward, "Forward"),
            c("cm_GoToPreviousLocalDir", 573, HistoryLocal(false), "Go to the previous local directory"),
            c("cm_GoToNextLocalDir", 574, HistoryLocal(true), "Go to the next local directory"),
            c("cm_TransferLeft", 2024, TransferDirectory(Side::Left), "Show the directory under the cursor in the left panel"),
            c("cm_TransferRight", 2025, TransferDirectory(Side::Right), "Show the directory under the cursor in the right panel"),
            c("cm_GoToNextDrive", 2051, StepDrive(true), "Go to the next drive letter"),
            c("cm_GoToPreviousDrive", 2052, StepDrive(false), "Go to the previous drive letter"),
            c("cm_OpenDriveByIndex", 3025, DriveByIndex(0), "Open a drive by its position"),
            c("cm_DriveContextMenu", 3020, DriveContextMenu, "Show the current drive's context menu"),
            c("cm_ContextMenuInternal", 2927, InternalContextMenu { cursor_only: false }, "Show actions from internal file associations"),
            c("cm_ContextMenuInternalCursor", 2928, InternalContextMenu { cursor_only: true }, "Show actions for the file under the cursor"),
            c("cm_SwitchDirSort", 2012, DirectorySortByName(None), "Toggle sorting directories by name"),
            c("cm_ZoomIn", 2953, ThumbnailZoom { increase: true, percent: None }, "Increase thumbnail size"),
            c("cm_ZoomOut", 2954, ThumbnailZoom { increase: false, percent: None }, "Decrease thumbnail size"),
            c("cm_LanguageConfig", 499, ConfigurePage(OptionsPage::Language), "Choose the menu language"),
            c("cm_DirectoryHistory", 572, HistoryMenu, "Directory history"),
            c("cm_ConfigSaveSettings", 580, SaveSettings, "Save settings"),
            c("cm_ConfigSavePos", 493, SaveWindowPosition, "Save the current window position"),
            c("cm_ConfigSaveDirHistory", 582, SaveDirectoryHistory, "Save the current directory history"),
            c("cm_ConfigChangeIniFiles", 581, EditSettingsFiles, "Open settings files in the editor"),
            c("cm_Config", 490, Options, "Options"),
            c("cm_LayoutConfig", 476, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Layout)), "Configure window layout"),
            c("cm_DisplayConfig", 486, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Display)), "Configure display"),
            c("cm_FontConfig", 492, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Font)), "Configure font"),
            c("cm_ColorConfig", 494, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Colors)), "Configure file colors"),
            c("cm_ConfTabChange", 497, ConfigurePage(OptionsPage::FileList), "Configure file list formats"),
            c("cm_Config2", 516, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Operation)), "Configure operation"),
            c("cm_EditConfig", 496, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Editor)), "Configure viewer and editor"),
            c("cm_CopyConfig", 487, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Copy)), "Configure copying and deletion"),
            c("cm_RefreshConfig", 478, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Refresh)), "Configure list refresh"),
            c("cm_QuickSearchConfig", 479, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::QuickSearch)), "Configure quick search"),
            c("cm_LogConfig", 481, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Log)), "Configure operation logging"),
            c("cm_IgnoreConfig", 480, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Ignore)), "Configure ignored files"),
            c("cm_PackerConfig", 491, ConfigurePage(OptionsPage::Archivers), "Configure archive tools"),
            c("cm_Confirmation", 495, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Confirmation)), "Configure confirmations"),
            c("cm_InternalAssociate", 519, ConfigurePage(OptionsPage::GeneralAt(GeneralSection::Associations)), "Configure internal file associations"),
            c("cm_ButtonConfig", 498, ConfigureBar(crate::buttonbar::BarKind::Main), "Change button bar"),
            c("cm_ButtonConfig2", 583, ConfigureBar(crate::buttonbar::BarKind::Vertical), "Change vertical button bar"),
            c("cm_HelpIndex", 610, HelpIndex, "Help"),
            c("cm_SysInfo", 506, SystemInformation, "System information"),
            c("cm_PrintDir", 2027, PrintDirectory { recursive: false }, "Print the selected file list"),
            c("cm_PrintDirSub", 2028, PrintDirectory { recursive: true }, "Print the selected file list with subfolders"),
            c("cm_PrintFile", 504, PrintFileContents, "Print file contents"),
            c("cm_PrintCursorFile", 0, PrintCursorFile, "Print the file under the cursor"),
            c("cm_Encode", 562, EncodeMime, "Encode a MIME Base64 file"),
            c("cm_Decode", 563, DecodeMime, "Decode a MIME Base64 file"),
            c("cm_CheckForUpdates", 650, CheckForUpdates, "Check for MCommander updates"),
            c("cm_Keyboard", 620, KeyboardHelp, "Keyboard help"),
            c("cm_About", 690, About, "About MCommander"),
            c("cm_VisitHomepage", 640, VisitCompatibilityHomepage, "Open the Total Commander home page"),
            c("cm_CommandBrowser", 2924, CommandBrowser, "Browse internal commands"),
            c("cm_CommandPalette", 0, CommandPalette, "Search commands and settings"),
            c("cm_AddTargetPathToCmdLine", 0, CmdCopyTargetPath, "Copy opposite panel path to command line"),
            c("cm_KeyboardShortcuts", 0, ConfigureShortcuts, "Keyboard shortcuts"),
            c("cm_UpdateQuickView", 2946, UpdateQuickView, "Reload the current quick view"),
            c("cm_List", 903, View, "View file"),
            c("cm_Edit", 904, Edit, "Edit"),
            c("cm_Copy", 905, Copy, "Copy"),
            c("cm_CopyOtherPanel", 3101, Copy, "Copy to the other panel"),
            c("cm_RenMov", 906, Move, "Move / rename"),
            c("cm_MoveOnly", 1005, Move, "Move files"),
            c("cm_MkDir", 907, MkDir, "New folder"),
            c("cm_MkDirOther", 911, MkDirOther, "New folder in the target panel"),
            c("cm_Delete", 908, Delete, "Delete"),
            c("cm_Return", 1001, Open, "Enter (open)"),
            c("cm_RenameOnly", 1002, Rename, "Rename in place"),
            c("cm_Properties", 1003, Properties, "Properties"),
            c("cm_VersionInfo", 510, Properties, "Show file properties and version information"),
            c("cm_NetShareDir", 514, DirectorySharingProperties, "Open folder sharing properties"),
            c("cm_NetUnshareDir", 515, DirectorySharingProperties, "Open folder sharing properties"),
            c("cm_EditPermissionInfo", 2200, FileSecurityProperties, "Open file permissions"),
            c("cm_EditAuditInfo", 2201, EditNtfsSecurity { audit: true }, "Open NTFS auditing"),
            c("cm_EditOwnerInfo", 2202, EditNtfsSecurity { audit: false }, "Open NTFS ownership"),
            c("cm_DirMatch", 534, MarkNewerHideSame, "Mark newer or unique files and hide matching entries"),
            c("cm_VisDriveCombo", 2906, ToggleVisibility(Visibility::DriveCombo), "Show the drive selector"),
            c("cm_VisCurDir", 2907, ToggleVisibility(Visibility::Path), "Show the panel path"),
            c("cm_VisTabHeader", 2908, ToggleVisibility(Visibility::ColumnHeaders), "Show column headings"),
            c("cm_VisDirTabs", 2916, ToggleVisibility(Visibility::FolderTabs), "Show folder tabs"),
            c("cm_VisHistHotButtons", 2919, ToggleVisibility(Visibility::PathButtons), "Show history and hotlist buttons"),
            c("cm_EditComment", 2700, EditComment, "Edit a file comment"),
            c("cm_GoToRoot", 2001, Root, "Go to root directory"),
            c("cm_GoToParent", 2002, Parent, "Go to parent directory"),
            c("cm_GoToDir", 2003, Open, "Open directory or archive"),
            c("cm_NextCommand", 2005, NextCommand, "Next command line"),
            c("cm_PrevCommand", 2006, PrevCommand, "Previous command line"),
            c("cm_CutToClipboard", 2007, ClipCut, "Cut files to the clipboard"),
            c("cm_CopyToClipboard", 2008, ClipCopy, "Copy files to the clipboard"),
            c("cm_PasteFromClipboard", 2009, ClipPaste, "Paste files from the clipboard"),
            c("cm_SwitchHidSys", 2011, ToggleHidden, "Show hidden/system files"),
            c("cm_SwitchIgnoreList", 2922, ToggleIgnoreList, "Ignore list"),
            c("cm_CountDirContent", 2014, AllDirSizes, "Calculate the size of all directories"),
            c("cm_CopyNamesToClip", 2017, CopyNames, "Copy names to the clipboard"),
            c("cm_CopyFullNamesToClip", 2018, CopyFullNames, "Copy names with path to the clipboard"),
            c("cm_AddPathToCmdline", 2019, CmdCopyPath, "Copy path to the command line"),
            c("cm_FileSync", 2020, SyncDirs, "Synchronize directories"),
            c("cm_CompareFilesByContent", 2022, CompareContent, "Compare by content"),
            c("cm_IntCompareFilesByContent", 2040, CompareContent, "Compare with the internal tool"),
            c("cm_ShowOnlySelected", 2023, ShowOnlySelected, "Show only selected files"),
            c("cm_DirBranch", 2026, BranchView, "Branch view (all files in subdirectories)"),
            c("cm_DirBranchSel", 2046, SetBranchView { selected_only: true, enabled: None }, "Branch view for selected files and directories"),
            c("cm_LeftDirBranchSel", 2047, PanelCommand(PanelRef::Left, Box::new(SetBranchView { selected_only: true, enabled: None })), "Branch view for selected entries on the left"),
            c("cm_RightDirBranchSel", 2048, PanelCommand(PanelRef::Right, Box::new(SetBranchView { selected_only: true, enabled: None })), "Branch view for selected entries on the right"),
            c("cm_LeftDirBranch", 2034, PanelCommand(PanelRef::Left, Box::new(BranchView)), "Branch view in the left panel"),
            c("cm_RightDirBranch", 2035, PanelCommand(PanelRef::Right, Box::new(BranchView)), "Branch view in the right panel"),
            c("cm_DirectoryHistoryNoThinning", 575, HistoryMenuAll, "Show all directory history"),
            c("cm_OpenDrives", 2122, OpenSourcePlace(crate::win::places::THIS_PC), "Open This PC"),
            c("cm_OpenControls", 2123, OpenSourcePlace(crate::win::places::CONTROL_PANEL), "Open Control Panel"),
            c("cm_OpenFonts", 2124, OpenSourcePlace(crate::win::places::FONTS), "Open Fonts"),
            c("cm_OpenNetwork", 2125, OpenSourcePlace(crate::win::places::Place::Network), "Open the network neighborhood"),
            c("cm_OpenPrinters", 2126, OpenSourcePlace(crate::win::places::PRINTERS), "Open Printers"),
            c("cm_OpenRecycled", 2127, OpenSourcePlace(crate::win::places::Place::Shell(crate::win::places::RECYCLE_BIN)), "Open Recycle Bin"),
            c("cm_GoToFirstEntry", 2049, MoveFileCursor(FileCursor::FirstEntry(0)), "Go to the first folder or file"),
            c("cm_GoToFirstFile", 2050, MoveFileCursor(FileCursor::FirstFile(0)), "Go to the first file"),
            c("cm_GoToNextSelected", 2053, MoveFileCursor(FileCursor::Relative { forward: true, selected: true }), "Go to the next selected entry"),
            c("cm_GoToPrevSelected", 2054, MoveFileCursor(FileCursor::Relative { forward: false, selected: true }), "Go to the previous selected entry"),
            c("cm_GoToNext", 2055, MoveFileCursor(FileCursor::Relative { forward: true, selected: false }), "Go to the next file"),
            c("cm_GoToPrev", 2056, MoveFileCursor(FileCursor::Relative { forward: false, selected: false }), "Go to the previous file"),
            c("cm_GoToLast", 2057, MoveFileCursor(FileCursor::LastFile), "Go to the last file"),
            c("cm_CustomColumnConfig", 483, ConfigureColumns, "Configure custom columns"),
            c("cm_CustomColumnDlg", 2920, ConfigureColumns, "Edit custom columns"),
            c("cm_LoadAllOnDemandFields", 5512, LoadContentFields { selected: false }, "Load on-demand fields for all rows"),
            c("cm_LoadSelOnDemandFields", 5513, LoadContentFields { selected: true }, "Load on-demand fields for selected rows"),
            c("cm_ContentStopLoadFields", 5514, StopContentFields, "Cancel pending on-demand fields"),
            c("cm_PluginsConfig", 484, ConfigurePlugins, "Configure plugins"),
            c("cm_UnloadPlugins", 2913, UnloadPlugins, "Unload idle plugins"),
            c("cm_HistoryConfig", 475, ConfigurePage(crate::dialogs::OptionsPage::History), "Configure session and history"),
            c("cm_ThumbnailsConfig", 482, ConfigurePage(crate::dialogs::OptionsPage::Thumbnails), "Configure thumbnails"),
            c("cm_DirTabsConfig", 488, ConfigurePage(crate::dialogs::OptionsPage::FolderTabs), "Configure folder tabs"),
            c("cm_ConfigLister", 3036, ConfigurePage(crate::dialogs::OptionsPage::Lister), "Configure Lister"),
            c("cm_FocusMainMenu", 4011, FocusMainMenu, "Focus the main menu"),
            c("cm_FocusButtonBar", 4004, FocusButtonBar(crate::buttonbar::BarKind::Main), "Focus the button bar"),
            c("cm_FocusButtonBarVertical", 4012, FocusButtonBar(crate::buttonbar::BarKind::Vertical), "Focus the vertical button bar"),
            c("cm_ReloadSelThumbs", 2918, ReloadSelectedThumbnails, "Reload selected thumbnails"),
            c("cm_ChangeArchiveEncoding", 2948, ChangeArchiveEncoding, "Change ZIP file name encoding"),
            c("cm_ShowHint", 2914, ShowFileHint, "Show details for the file under the cursor"),
            c("cm_OpenAsUser", 2800, OpenAsUser, "Open as a different Windows user"),
            c("cm_EditFileMenu", 2943, ShellNewMenu, "Open the Windows New menu"),
            c("cm_AdministerServer", 2204, AdministerServer, "Open an administrative network share"),
            c("cm_ShowFileUser", 2203, ShowFileUser, "Show remote users who opened the selected file"),
            c("cm_ModernShare", 1008, ModernShare, "Open Windows Share for selected files"),
            c("cm_ClearCmdLine", 2004, ClearCommandLine, "Clear the command line"),
            c("cm_Minimize", 2000, SetWindowState(WindowState::Minimized), "Minimize MCommander"),
            c("cm_Maximize", 2015, SetWindowState(WindowState::Maximized), "Maximize MCommander"),
            c("cm_Restore", 2016, SetWindowState(WindowState::Restored), "Restore the window size"),
            c("cm_SwitchHid", 3013, ToggleVisibility(Visibility::Hidden), "Show or hide hidden files"),
            c("cm_SwitchSys", 3014, ToggleVisibility(Visibility::System), "Show or hide system files"),
            c("cm_VisDriveButtons", 2902, ToggleVisibility(Visibility::DriveButtons), "Show or hide drive buttons"),
            c("cm_VisTwoDriveButtons", 2903, ToggleVisibility(Visibility::TwoDriveBars), "Toggle separate drive bars"),
            c("cm_VisFlatDriveButtons", 2904, ToggleVisibility(Visibility::FlatDriveBar), "Toggle flat drive buttons"),
            c("cm_VisFlatInterface", 2905, ToggleVisibility(Visibility::FlatInterface), "Toggle flat panel chrome"),
            c("cm_VisBreadCrumbs", 2926, ToggleVisibility(Visibility::ClickablePath), "Toggle clickable parts of the path"),
            c("cm_SwitchOverlayIcons", 2917, ToggleVisibility(Visibility::OverlayIcons), "Toggle file icon overlays"),
            c("cm_SwitchFileTipWindows", 2959, ToggleVisibility(Visibility::FileTooltips), "Toggle file tooltips"),
            c("cm_SwitchLongNames", 2010, ToggleVisibility(Visibility::LongNames), "Toggle short file names in panels"),
            c("cm_Switch83Names", 2013, ToggleVisibility(Visibility::LowercaseShortNames), "Toggle lowercase short file names"),
            c("cm_IconConfig", 477, ConfigurePage(crate::dialogs::OptionsPage::Icons), "Configure file icons"),
            c("cm_ZipPackerConfig", 485, ConfigurePage(crate::dialogs::OptionsPage::Archivers), "Configure ZIP packing"),
            c("cm_7ZipPackerConfig", 474, ConfigurePage(crate::dialogs::OptionsPage::Archivers), "Configure 7-Zip"),
            c("cm_VisStatusBar", 2909, ToggleVisibility(Visibility::Status), "Show or hide status lines"),
            c("cm_VisCmdLine", 2910, ToggleVisibility(Visibility::CommandLine), "Show or hide the command line"),
            c("cm_VisKeyButtons", 2911, ToggleVisibility(Visibility::FunctionKeys), "Show or hide function key buttons"),
            c("cm_SelectAllBoth", 3301, MarkEntries { folders: None, selected: Some(true) }, "Select all files and folders"),
            c("cm_SelectAllFiles", 3302, MarkEntries { folders: Some(false), selected: Some(true) }, "Select all files"),
            c("cm_SelectAllFolders", 3303, MarkEntries { folders: Some(true), selected: Some(true) }, "Select all folders"),
            c("cm_ClearAllFiles", 3304, MarkEntries { folders: Some(false), selected: Some(false) }, "Clear file selection"),
            c("cm_ClearAllFolders", 3305, MarkEntries { folders: Some(true), selected: Some(false) }, "Clear folder selection"),
            c("cm_ExchangeSelBoth", 3321, MarkEntries { folders: None, selected: None }, "Invert file and folder selection"),
            c("cm_ExchangeSelFiles", 3322, MarkEntries { folders: Some(false), selected: None }, "Invert file selection"),
            c("cm_ExchangeSelFolders", 3323, MarkEntries { folders: Some(true), selected: None }, "Invert folder selection"),
            c("cm_CopyFileDetailsToClip", 2036, CopyDetails, "Copy names with all details to the clipboard"),
            c("cm_CopyNetNamesToClip", 2021, CopyListing { paths: true, network: true, details: false, headers: false }, "Copy network names"),
            c("cm_CopyFpFileDetailsToClip", 2037, CopyListing { paths: true, network: false, details: true, headers: false }, "Copy full path and details"),
            c("cm_CopyNetFileDetailsToClip", 2038, CopyListing { paths: true, network: true, details: true, headers: false }, "Copy network names and details"),
            c("cm_CopyHdrFileDetailsToClip", 2090, CopyListing { paths: false, network: false, details: true, headers: true }, "Copy names and details with headings"),
            c("cm_CopyHdrFpFileDetailsToClip", 2091, CopyListing { paths: true, network: false, details: true, headers: true }, "Copy full path and details with headings"),
            c("cm_CopyHdrNetFileDetailsToClip", 2092, CopyListing { paths: true, network: true, details: true, headers: true }, "Copy network paths and details with headings"),
            c("cm_CopySrcPathToClip", 2029, CopyPanelPath { target: false }, "Copy source folder"),
            c("cm_CopyTrgPathToClip", 2030, CopyPanelPath { target: true }, "Copy target folder"),
            c("cm_CopyPathOfFilesToClip", 3035, CopyDirectories, "Copy folders of selected files"),
            c("cm_OpenDesktop", 2121, OpenDesktop, "Desktop folder"),
            c("cm_MultiRenameFiles", 2400, MultiRename, "Multi-Rename Tool"),
            c("cm_ContextMenu", 2500, ContextMenu { extended: false }, "Context menu"),
            c("cm_VisButtonBar", 2901, ToggleBar(crate::buttonbar::BarKind::Main), "Show/hide button bar"),
            c("cm_EditNewFile", 2931, EditNew, "Create and edit a new file"),
            c("cm_EditExistingFile", 2932, Edit, "Edit the file under the cursor"),
            c("cm_VisButtonBar2", 2944, ToggleBar(crate::buttonbar::BarKind::Vertical), "Show/hide vertical button bar"),
            c("cm_SwitchDarkMode", 2950, ToggleTheme, "Dark <-> normal"),
            c("cm_EnableDarkMode", 2951, SetDarkMode(true), "Use the dark theme"),
            c("cm_DisableDarkMode", 2952, SetDarkMode(false), "Use the light theme"),
            c("cm_OpenNewTab", 3001, NewTab, "New folder tab"),
            c("cm_OpenNewTabBg", 3002, CurrentTab(TabAction::Duplicate), "Duplicate this tab"),
            c("cm_OpenNewTabOther", 3027, CurrentTab(TabAction::CopyToOther), "Copy tab to other panel"),
            c("cm_OpenNewTabBgOther", 3028, CurrentTab(TabAction::CopyToOtherBackground), "Copy tab to the other panel in the background"),
            c("cm_OpenDirInNewTab", 3003, OpenDirInNewTab, "Open directory in a background tab"),
            c("cm_OpenDirInNewTabOther", 3004, OpenDirInOtherTab, "Open directory in a background tab in the other panel"),
            c("cm_MoveTabLeft", 3015, CurrentTab(TabAction::Move { right: false }), "Move current tab left"),
            c("cm_MoveTabRight", 3016, CurrentTab(TabAction::Move { right: true }), "Move current tab right"),
            c("cm_DirTabsShowMenu", 3009, CurrentTab(TabAction::ContextMenu), "Show the tab context menu"),
            c("cm_GoToLockedDir", 3011, CurrentTab(TabAction::ReturnToLockedPath), "Return to the locked directory"),
            c("cm_ToggleLockDcaCurrentTab", 3012, CurrentTab(TabAction::ToggleLockWithNavigation), "Toggle tab lock with navigation"),
            c("cm_SetTabOptionNormal", 3029, CurrentTab(TabAction::SetLock { locked: false, allow_navigation: false }), "Unlock the tab"),
            c("cm_SetTabOptionPathLocked", 3030, CurrentTab(TabAction::SetLock { locked: true, allow_navigation: false }), "Lock the tab path"),
            c("cm_SetAllTabsOptionNormal", 3032, SetAllTabsLock { locked: false, resets: false }, "Unlock all tabs in the active panel"),
            c("cm_SetAllTabsOptionPathLocked", 3033, SetAllTabsLock { locked: true, resets: false }, "Lock all tab paths in the active panel"),
            c("cm_SetAllTabsOptionPathResets", 3034, SetAllTabsLock { locked: true, resets: true }, "Allow temporary navigation in all locked source tabs"),
            c("cm_SetTabOptionPathResets", 3031, CurrentTab(TabAction::SetLock { locked: true, allow_navigation: true }), "Lock the tab with navigation allowed"),
            c("cm_SwitchToNextTab", 3005, NextTab, "Next tab"),
            c("cm_SwitchToPreviousTab", 3006, PrevTab, "Previous tab"),
            c("cm_CloseCurrentTab", 3007, CurrentTab(TabAction::Close), "Close this tab"),
            c("cm_CloseAllTabs", 3008, CurrentTab(TabAction::CloseOthers), "Close other tabs"),
            c("cm_CloseDuplicateTabs", 3017, CurrentTab(TabAction::CloseDuplicates), "Close duplicate tabs"),
            c("cm_RenameTab", 3024, CurrentTab(TabAction::Rename), "Rename/Lock tab"),
            c("cm_ToggleLockCurrentTab", 3010, CurrentTab(TabAction::ToggleLock), "Lock/unlock tab"),
            c("cm_ShowQuickSearch", 2915, ShowQuickSearch, "Show the name search box"),
            c("cm_QuickSearch", 3018, QuickSearchNoFilter, "Name search box, quick filter off"),
            c("cm_QuickFilter", 3019, QuickFilter, "Name search box, quick filter on"),
            c("cm_AddFileNameToCmdline", 3021, CmdAddName, "Copy file name to the command line"),
            c("cm_AddPathAndFileNameToCmdline", 3022, CmdAddPath, "Copy path and file name to the command line"),
            c("cm_ShowCmdLineHistory", 3023, CmdHistory, "Command line history"),
            c("cm_CopySamePanel", 3100, CopySame, "Copy within the panel"),
            c("cm_RenameSingleFile", 1007, RenameAtCursor, "Rename the item under the cursor"),
            c("cm_50Percent", 909, SetPanelSplit(50), "Center the panel divider"),
            c("cm_100Percent", 910, SplitFromSource { percent: 100, relative: false }, "Expand the source panel"),
            c("cm_ReloadBarIcons", 2945, ReloadIcons { bars_only: true }, "Reload button and menu icons"),
            c("cm_ReloadFileIcons", 2958, ReloadIcons { bars_only: false }, "Reload file list icons"),
            c("cm_FocusCmdLine", 4003, FocusCmdLine, "Focus the command line"),
            c("cm_FocusLeft", 4001, FocusPanelAt(PanelRef::Left), "Focus left file list"),
            c("cm_FocusRight", 4002, FocusPanelAt(PanelRef::Right), "Focus right file list"),
            c("cm_FocusSrc", 4005, FocusPanelAt(PanelRef::Source), "Focus source file list"),
            c("cm_FocusTrg", 4006, FocusPanelAt(PanelRef::Target), "Focus target file list"),
            c("cm_Exit", 24340, Exit, "Exit"),
            c("cm_ExplorerHere", 0, OpenExplorer, "Open Explorer here"),
            c("cm_AddToHotlist", 0, AddToHotlist, "Add the current directory to the hotlist"),
            c("cm_ConfigDirHotlist", 0, ConfigureHotlist, "Configure the directory hotlist"),
            c("cm_ButtonConfigVertical", 0, ConfigureBar(crate::buttonbar::BarKind::Vertical), "Change vertical button bar"),
            c("cm_ImportTcSettings", 0, ImportTc, "Import Total Commander settings"),
            c("cm_OpenStartMenu", 0, OpenStartMenu, "Open the Start menu with user commands"),
            c("cm_ChangeStartMenu", 700, ConfigureStartMenu, "Edit the Start menu"),
            c("cm_ConfigMainMenu", 0, ConfigureMainMenu, "Change the main menu file"),
            c("cm_OpenWsl", 0, OpenWsl, "Open Windows Subsystem for Linux"),
        ];
        for index in 1..=10 {
            let name: &'static str = Box::leak(format!("cm_UserMenu{index}").into_boxed_str());
            entries.push(c(name, 700 + index, StartMenuItem(index as usize), "Run a numbered Start menu item"));
        }
        for (prefix, panel, base) in [
            ("Left", PanelRef::Left, 8000), ("Right", PanelRef::Right, 8250),
            ("Src", PanelRef::Source, 8500), ("Trg", PanelRef::Target, 8750),
        ] {
            for number in 0..=9 {
                let name: &'static str = Box::leak(format!("cm_{prefix}ViewMode{number}").into_boxed_str());
                entries.push(c(name, base + number, NumberedViewMode(panel, number as usize), "Apply a view mode by number"));
            }
        }
        for (prefix, panel, base) in [("Left", PanelRef::Left, 100), ("Right", PanelRef::Right, 200)] {
            for (suffix, id, action) in [
                ("Short", base + 1, Brief), ("Long", base + 2, Full), ("Thumbs", base - 31, Thumbnails),
                ("Execs", base + 11, ShowPrograms), ("AllFiles", base + 12, ShowAll),
                ("ByName", base + 21, SortBy(SortColumn::Name)), ("ByExt", base + 22, SortBy(SortColumn::Ext)),
                ("BySize", base + 23, SortBy(SortColumn::Size)), ("ByDateTime", base + 24, SortBy(SortColumn::Date)),
                ("Unsorted", base + 25, SortBy(SortColumn::Unsorted)), ("NegOrder", base + 30, ReverseSort),
            ] {
                let name: &'static str = Box::leak(format!("cm_{prefix}{suffix}").into_boxed_str());
                entries.push(c(name, id, PanelCommand(panel, Box::new(action)), "Set the indicated panel's view, sort or mask"));
            }
        }
        for (prefix, panel, base) in [
            ("Src", PanelRef::Source, 5000), ("Trg", PanelRef::Target, 5100),
            ("Left", PanelRef::Left, 5200), ("Right", PanelRef::Right, 5300),
        ] {
            for number in 1..=99 {
                let name: &'static str = Box::leak(format!("cm_{prefix}ActivateTab{number}").into_boxed_str());
                entries.push(c(name, base + number, ActivateTab(panel, number as usize - 1), "Activate a folder tab by number"));
                let name: &'static str = Box::leak(format!("cm_{prefix}SortByCol{number}").into_boxed_str());
                entries.push(c(name, base + 1000 + number, PanelCommand(panel, Box::new(SortColumnNumber(number as usize - 1))), "Sort by column number"));
            }
        }
        for (prefix, panel, base, cycle) in [
            ("Src", PanelRef::Source, 270, 5501),
            ("Trg", PanelRef::Target, 420, 5503),
            ("Left", PanelRef::Left, 70, 5505),
            ("Right", PanelRef::Right, 170, 5507),
        ] {
            for number in 1..=9 {
                let name: &'static str = Box::leak(format!("cm_{prefix}CustomView{number}").into_boxed_str());
                entries.push(c(name, base + number, PanelCommand(panel, Box::new(ColumnSet(number as usize - 1))), "Show custom columns"));
            }
            for (suffix, number, forward) in [("Next", cycle, true), ("Prev", cycle + 1, false)] {
                let name: &'static str = Box::leak(format!("cm_{prefix}{suffix}CustomView").into_boxed_str());
                entries.push(c(name, number, PanelCommand(panel, Box::new(CycleColumns(forward))), "Switch custom column set"));
            }
        }
        for letter in 'A'..='Z' {
            let name: &'static str = Box::leak(format!("cm_GoToDrive{letter}").into_boxed_str());
            entries.push(c(name, 2061 + (letter as u32 - 'A' as u32), GotoSourceDrive(letter), "Switch drive in the active panel"));
        }
        entries
    });
    &LIST
}

/// Looks up `cm_Name` (any case) or a command number.
pub fn tc_command(name: &str) -> Option<&'static TcCommand> {
    let name = name.trim();
    match name.parse::<u32>() {
        Ok(id) if id > 0 => tc_commands().iter().find(|c| c.id == id),
        _ => tc_commands().iter().find(|c| c.name.eq_ignore_ascii_case(name)),
    }
}

/// Alt+letter accelerators of the main menu titles (TC: &Files, &Mark,
/// &Commands, &Net, Sho&w, C&onfiguration, &Start, &Help).
pub fn menu_accelerator(c: char) -> Option<usize> {
    Some(match c.to_ascii_lowercase() {
        'f' => 0,
        'm' => 1,
        'c' => 2,
        'n' => 3,
        'w' => 4,
        'o' => 5,
        's' => 6,
        'h' => 7,
        _ => return None,
    })
}

pub const MENU_COUNT: usize = 8;

/// Context needed to resolve keys whose meaning depends on the command line.
#[derive(Clone, Copy, Debug)]
pub struct KeyCtx {
    pub editing: bool,
    pub brief: bool,
}

/// Resolve main-window shortcuts. Unmapped editing keys stay with TextEdit.
pub fn map_key(key: Key, m: Modifiers, kc: KeyCtx) -> Option<Cmd> {
    use Cmd::*;
    let none = !m.ctrl && !m.alt && !m.shift;
    let shift = m.shift && !m.ctrl && !m.alt;
    let ctrl = m.ctrl && !m.alt && !m.shift;
    let ctrl_shift = m.ctrl && m.shift && !m.alt;
    let alt = m.alt && !m.ctrl && !m.shift;
    let alt_shift = m.alt && m.shift && !m.ctrl;
    if kc.editing && !m.alt {
        match key {
            Key::ArrowUp | Key::ArrowDown if ctrl => return Some(CmdHistory),
            Key::ArrowUp if shift => return Some(PrevCommand),
            Key::ArrowDown if shift => return Some(NextCommand),
            Key::Enter if none || shift => return Some(ExecuteCommandLine { keep_open: shift }),
            Key::Space if ctrl => return Some(CompletePath),
            Key::F2 if none => return None,
            Key::Tab | Key::ArrowUp | Key::ArrowDown if none => return Some(FocusPanel),
            Key::Home | Key::End | Key::PageUp | Key::PageDown | Key::ArrowLeft | Key::ArrowRight
            | Key::Backspace | Key::Delete | Key::Insert | Key::Space | Key::A | Key::W | Key::T | Key::Z => return None,
            _ => {}
        }
    }
    Some(match key {
        Key::ArrowUp if none => Up,
        Key::ArrowDown if none => Down,
        Key::ArrowUp if shift => SelectUp,
        Key::ArrowDown if shift => SelectDown,
        Key::PageUp if none => PageUp,
        Key::PageDown if none => PageDown,
        Key::Home if none => Home,
        Key::End if none => End,
        Key::ArrowLeft if none && kc.brief => Left,
        Key::ArrowRight if none && kc.brief => Right,
        Key::ArrowLeft | Key::ArrowRight if none || shift => FocusCmdLine,
        Key::Tab if none => SwitchPanel,
        Key::Tab if shift => ToggleTreeFocus,
        Key::F8 if ctrl_shift => SwitchSeparateTree,
        Key::Tab if ctrl => NextTab,
        Key::Tab if ctrl_shift => PrevTab,
        Key::Enter if none => Open,
        Key::Enter if shift => OpenShell,
        Key::Enter if ctrl => CmdAddName,
        Key::Enter if ctrl_shift => CmdAddPath,
        Key::Enter if alt => Properties,
        Key::Enter if alt_shift => AllDirSizes,
        Key::Backspace if none => Parent,
        Key::PageUp if ctrl => Parent,
        Key::PageDown if ctrl => Open,
        Key::Backslash if ctrl => Root,
        Key::ArrowLeft if ctrl => OpenInSide(Side::Left),
        Key::ArrowRight if ctrl => OpenInSide(Side::Right),
        Key::ArrowUp if ctrl => OpenDirInNewTab,
        Key::ArrowDown if ctrl => CmdHistory,
        Key::ArrowLeft if alt => HistoryBack,
        Key::ArrowRight if alt => HistoryForward,
        Key::BrowserBack if none => HistoryBack,
        Key::BrowserForward if none => HistoryForward,
        Key::ArrowDown if alt => HistoryMenu,
        Key::ArrowDown if alt_shift => HistoryMenuAll,
        Key::Insert if none => Select,
        Key::Space if none => SelectSpace,
        Key::Delete if none => Delete,
        Key::Delete if shift => DeleteNow,
        Key::F1 if none => HelpIndex,
        Key::F1 if shift => CustomViewMenu(PanelRef::Source),
        Key::F2 if none => RenameSelected,
        Key::F3 if none => View,
        Key::F3 if shift => ViewAlternate,
        Key::F3 if alt => ViewOtherViewer,
        Key::F3 if alt_shift => ViewInternal(false),
        Key::F4 if none => Edit,
        Key::F5 if none => Copy,
        Key::F6 if none => Move,
        Key::F7 if none => MkDir,
        Key::F7 if shift => MkDirOther,
        Key::F8 if none => Delete,
        Key::F8 if ctrl => PanelTree(PanelRef::Source),
        Key::F9 if ctrl => PrintCursorFile,
        Key::F2 if shift => CompareDirs,
        Key::F4 if shift => EditNew,
        Key::F5 if shift => CopySame,
        Key::F5 if ctrl_shift => CreateShortcuts,
        Key::F6 if shift => Rename,
        Key::F8 if shift => DeleteNow,
        Key::Menu if none || shift => ContextMenu { extended: shift },
        Key::F10 if shift => ContextMenu { extended: true },
        Key::F1 if alt => DriveMenu(Side::Left),
        Key::F2 if alt => DriveMenu(Side::Right),
        Key::F5 if alt_shift => MovePack,
        Key::F5 if alt => Pack,
        Key::F6 | Key::F9 if alt => Unpack,
        Key::F9 if alt_shift => TestArchive,
        Key::F7 if alt_shift => SearchStandalone,
        Key::F7 if alt => Search,
        Key::F8 if alt => CmdHistory,
        Key::F10 if alt => CdTree,
        Key::F9 if none => MenuOpen(0),
        Key::F1 if ctrl => Brief,
        Key::F2 if ctrl => Full,
        Key::F2 if ctrl_shift => Comments(PanelRef::Source),
        Key::F1 if ctrl_shift => Thumbnails,
        Key::F3 if ctrl => SortBy(SortColumn::Name),
        Key::F4 if ctrl => SortBy(SortColumn::Ext),
        Key::F5 if ctrl => SortBy(SortColumn::Date),
        Key::F6 if ctrl => SortBy(SortColumn::Size),
        Key::F7 if ctrl => SortBy(SortColumn::Unsorted),
        Key::F10 if ctrl => ShowAll,
        Key::F11 if ctrl => ShowPrograms,
        Key::F12 if ctrl => ShowCustom,
        Key::A if ctrl => SelectAll,
        Key::A if ctrl_shift => CurrentTab(TabAction::List),
        Key::B if ctrl => BranchView,
        Key::B if ctrl_shift => SetBranchView { selected_only: true, enabled: None },
        Key::Z if ctrl => EditComment,
        Key::D if ctrl => Hotlist,
        Key::E if ctrl => PrevCommand,
        Key::F if ctrl => FtpConnect,
        Key::F if ctrl_shift => FtpDisconnect,
        Key::N if ctrl => FtpNew,
        Key::H if ctrl => ToggleHidden,
        Key::L if ctrl => OccupiedSpace,
        Key::M if ctrl => MultiRename,
        Key::P if ctrl => CmdCopyPath,
        Key::P if ctrl_shift => CommandPalette,
        Key::O if ctrl_shift => CmdCopyTargetPath,
        Key::Comma if ctrl => Options,
        Key::Q if ctrl_shift => QuickViewSeparate,
        Key::Q if ctrl => QuickView,
        Key::R if ctrl => Reread,
        Key::S if ctrl => QuickFilter,
        Key::S if ctrl_shift => QuickFilterLast,
        Key::T if ctrl => NewTab,
        Key::T if ctrl_shift => CurrentTab(TabAction::Duplicate),
        Key::U if ctrl => Exchange,
        Key::W if ctrl => CurrentTab(TabAction::Close),
        Key::W if ctrl_shift => CurrentTab(TabAction::CloseOthers),
        _ => return None,
    })
}

/// A main menu entry. `cmd == None` with an empty label is a separator.
pub struct MenuItem {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub cmd: Option<Cmd>,
}

const fn item(label: &'static str, shortcut: &'static str, cmd: Cmd) -> MenuItem {
    MenuItem { label, shortcut, cmd: Some(cmd) }
}

const SEP: MenuItem = MenuItem { label: "", shortcut: "", cmd: None };

pub(crate) fn print_menu() -> [MenuItem; 3] {
    use Cmd::*;
    [
        item("Print File List...", "", PrintDirectory { recursive: false }),
        item("Print File List With Subfolders...", "", PrintDirectory { recursive: true }),
        item("Print File Contents...", "", PrintFileContents),
    ]
}

pub fn main_menu() -> Vec<(&'static str, Vec<MenuItem>)> {
    use Cmd::*;
    vec![
        (
            "Files",
            vec![
                item("Change Attributes...", "", Attributes),
                item("Pack...", "Alt+F5", Pack),
                item("Unlock Archive...", "", UnlockArchive),
                item("Unpack Specific Files...", "Alt+F9", Unpack),
                item("Test Archive(s)", "Alt+Shift+F9", TestArchive),
                item("Compare By Content...", "", CompareContent),
                item("Properties...", "Alt+Enter", Properties),
                item("Edit Comment…", "Ctrl+Z", EditComment),
                item("Calculate Occupied Space...", "Ctrl+L", OccupiedSpace),
                item("Calculate Folder Sizes", "Alt+Shift+Enter", AllDirSizes),
                item("Multi-Rename Tool...", "Ctrl+M", MultiRename),
                SEP,
                item("Volume Label...", "", VolumeLabel),
                item("Associate With...", "", SystemAssociations),
                item("Split File...", "", SplitFile),
                item("Combine Files...", "", CombineFiles),
                item("Encode MIME Base64...", "", EncodeMime),
                item("Decode MIME Base64...", "", DecodeMime),
                item("Create Checksum File(s)...", "", Checksum),
                item("Verify Checksums (from checksum files)", "", VerifyChecksums),
                SEP,
                item("Print", "", PrintMenu),
                SEP,
                item("Quit", "Alt+F4", Exit),
            ],
        ),
        (
            "Mark",
            vec![
                item("Select Group...", "Num +", SelectGroup),
                item("Unselect Group...", "Num -", UnselectGroup),
                item("Select All", "Ctrl+Num +", SelectAll),
                item("Unselect All", "Ctrl+Num -", UnselectAll),
                item("Invert Selection", "Num *", InvertSelection),
                item("Select All With Same Extension", "Alt+Num +", SelectSameExt),
                SEP,
                item("Save Selection", "", SaveSelection),
                item("Restore Selection", "Num /", RestoreSelection),
                item("Save Selection to File...", "", SaveSelectionDialog { ansi: false }),
                item("Restore Selection from File...", "", LoadSelectionDialog),
                item("Restore Selection from Clipboard", "", LoadClipboardSelection),
                SEP,
                item("Copy Selected Names To Clipboard", "", CopyNames),
                item("Copy Names With Path To Clipboard", "", CopyFullNames),
                item("Copy To Clipboard With All Details", "", CopyDetails),
                item("Copy To Clipboard With Path+Details", "", CopyListing { paths: true, network: false, details: true, headers: false }),
                SEP,
                item("Compare Directories", "Shift+F2", CompareDirs),
                item("Mark Newer, Hide Same", "", MarkNewerHideSame),
                item("Synchronize Directory Changes", "", SyncChangeDir),
            ],
        ),
        (
            "Commands",
            vec![
                item("Command Palette...", "Ctrl+Shift+P", CommandPalette),
                SEP,
                item("CD Tree...", "Alt+F10", CdTree),
                item("Search...", "Alt+F7", Search),
                item("Search in Separate Process...", "Alt+Shift+F7", SearchStandalone),
                item("Synchronize Dirs...", "", SyncDirs),
                item("Background Transfer Manager…", "", OpenTransferQueue),
                item("Directory Hotlist", "Ctrl+D", Hotlist),
                item("Go Back", "Alt+Left", HistoryBack),
                item("Go Forward", "Alt+Right", HistoryForward),
                SEP,
                item("Open Command Prompt Window", "", OpenTerminal),
                item("Open Explorer Here", "", OpenExplorer),
                item("System Information...", "", SystemInformation),
                SEP,
                item("Branch View (With Subdirs)", "Ctrl+B", BranchView),
                item("Open Desktop Folder", "", OpenDesktop),
                SEP,
                item("Source <-> Target", "Ctrl+U", Exchange),
                item("Target = Source", "", TargetEqualsSource),
            ],
        ),
        (
            "Net",
            vec![
                item("FTP/SFTP Connect...", "Ctrl+F", FtpConnect),
                item("FTP/SFTP New Connection...", "Ctrl+N", FtpNew),
                item("FTP/SFTP Disconnect", "Ctrl+Shift+F", FtpDisconnect),
                item("FTP Show Hidden Files", "", FtpHiddenFiles),
                item("FTP Transfer Mode…", "", FtpSelectTransferMode),
                item("FTP Resume Download", "", FtpResumeDownload),
                item("FTP Cancel Command", "", FtpAbort),
                item("FTP Add to Download List…", "", FtpAddToList),
                item("FTP Download from List…", "", FtpDownloadList),
                item("FTP Defaults…", "", ConfigurePage(crate::dialogs::OptionsPage::Ftp)),
                SEP,
                item("Map Network Drive...", "", MapNetworkDrive),
                item("Disconnect Network Drive...", "", DisconnectNetworkDrive),
                item("Network Drives", "", NetworkDrives),
            ],
        ),
        (
            "Show",
            vec![
                item("Brief", "Ctrl+F1", Brief),
                item("Full", "Ctrl+F2", Full),
                item("Comments", "Ctrl+Shift+F2", Comments(PanelRef::Source)),
                item("Custom Columns", "Shift+F1", CustomViewMenu(PanelRef::Source)),
                item("Tree", "Ctrl+F8", PanelTree(PanelRef::Source)),
                item("Thumbnails", "Ctrl+Shift+F1", Thumbnails),
                item("Quick View Panel", "Ctrl+Q", QuickView),
                item("Vertical Alignment", "", ToggleStackedPanels),
                item("Separate Quick View", "Ctrl+Shift+Q", QuickViewSeparate),
                item("Separate Tree: None", "", SeparateTree(0)),
                item("Separate Tree: One For Both Panels", "", SeparateTree(1)),
                item("Separate Tree: Two, One For Each Panel", "", SeparateTree(2)),
                item("New Folder Tab", "Ctrl+T", NewTab),
                SEP,
                item("All Files", "Ctrl+F10", ShowAll),
                item("Programs", "Ctrl+F11", ShowPrograms),
                item("Custom...", "Ctrl+F12", ShowCustom),
                item("Last Custom Filter", "", LastCustomFilter(PanelRef::Source)),
                item("Only Selected", "", ShowOnlySelected),
                item("Quick Filter", "Ctrl+S", QuickFilter),
                item("Last Quick Filter", "Ctrl+Shift+S", QuickFilterLast),
                item("Hidden/System Files", "Ctrl+H", ToggleHidden),
                item("Use Ignore List", "", ToggleIgnoreList),
                SEP,
                item("Name", "Ctrl+F3", SortBy(SortColumn::Name)),
                item("Extension", "Ctrl+F4", SortBy(SortColumn::Ext)),
                item("Time", "Ctrl+F5", SortBy(SortColumn::Date)),
                item("Size", "Ctrl+F6", SortBy(SortColumn::Size)),
                item("Unsorted", "Ctrl+F7", SortBy(SortColumn::Unsorted)),
                SEP,
                item("Reversed Order", "", ReverseSort),
                SEP,
                item("Reread Source", "Ctrl+R", Reread),
            ],
        ),
        (
            "Configuration",
            vec![
                item("Options...", "Ctrl+,", Options),
                item("Keyboard Shortcuts...", "", ConfigureShortcuts),
                SEP,
                item("Dark <-> Normal", "", ToggleTheme),
                item("Directory Hotlist...", "", ConfigureHotlist),
                item("Custom Columns...", "", ConfigureColumns),
                item("View Modes...", "", ConfigureViews(false)),
                item("Automatic View Modes...", "", ConfigureViews(true)),
                SEP,
                item("Plugins...", "", ConfigurePlugins),
                item("Button Bar...", "", ConfigureBar(crate::buttonbar::BarKind::Main)),
                item("Vertical Button Bar...", "", ConfigureBar(crate::buttonbar::BarKind::Vertical)),
                SEP,
                item("Import Total Commander Settings", "", ImportTc),
                item("Save Settings", "", SaveSettings),
            ],
        ),
        ("Start", Vec::new()),
    ]
}

/// The keyboard shortcut of a command, for tooltips.
pub(crate) fn non_menu_shortcut(cmd: &Cmd) -> Option<&'static str> {
    use Cmd::*;
    let fkey = match cmd {
        View => "F3",
        Edit => "F4",
        Copy => "F5",
        Move => "F6",
        MkDir => "F7",
        Delete => "F8",
        CmdCopyPath => "Ctrl+P",
        CmdCopyTargetPath => "Ctrl+Shift+O",
        Rename => "Shift+F6",
        CopySame => "Shift+F5",
        EditNew => "Shift+F4",
        PrintCursorFile => "Ctrl+F9",
        ContextMenu { extended: false } => "Menu",
        ContextMenu { extended: true } => "Shift+Menu / Shift+F10",
        NewTab => "Ctrl+T",
        CurrentTab(action) | TabAt(_, _, action) => return match action {
            TabAction::Duplicate => Some("Ctrl+Shift+T"),
            TabAction::Close => Some("Ctrl+W"),
            TabAction::CloseOthers => Some("Ctrl+Shift+W"),
            TabAction::List => Some("Ctrl+Shift+A"),
            _ => None,
        },
        _ => "",
    };
    (!fkey.is_empty()).then_some(fkey)
}

pub fn shortcut_of(cmd: &Cmd) -> Option<&'static str> {
    if let Some(key) = non_menu_shortcut(cmd) {
        return Some(key);
    }
    main_menu()
        .into_iter()
        .flat_map(|(_, items)| items)
        .chain(help_menu())
        .find(|i| i.cmd.as_ref() == Some(cmd) && !i.shortcut.is_empty())
        .map(|i| i.shortcut)
}

pub fn help_menu() -> Vec<MenuItem> {
    use Cmd::*;
    vec![item("Keyboard", "", KeyboardHelp), item("Help Index", "F1", HelpIndex), item("Check for Updates...", "", CheckForUpdates),
        SEP, item("About MCommander...", "", About)]
}

/// Text for the F1 keyboard reference dialog.
pub const KEYBOARD_HELP: &[(&str, &str)] = &[
    ("Alt / F10", "Focus the main menu (arrow keys to navigate)"),
    ("F9, Alt+F/M/C/N/W/O/S/H", "Open a main menu"),
    ("F2", "Configurable in Keyboard Shortcuts (default: rename in place)"),
    ("Ctrl+R", "Reread source window"),
    ("F3", "View file with the default viewer"),
    ("Alt+F3", "View file with the other viewer"),
    ("F4", "Edit file"),
    ("F5 / Shift+F5", "Copy / copy in same directory"),
    ("F6 / Shift+F6", "Move or rename / rename in place"),
    ("F7", "Create directory"),
    ("F8 / Del", "Delete (hold Shift when confirming to bypass the recycle bin)"),
    ("Shift+F8 / Shift+Del", "Delete permanently"),
    ("Alt+F1 / Alt+F2", "Change left / right drive"),
    ("Alt+F5 / Alt+F9", "Pack / unpack"),
    ("Alt+Shift+F5", "Move to archive"),
    ("Alt+F7", "Find files"),
    ("Alt+Shift+F7", "Find files in a separate process"),
    ("Alt+Shift+Down", "Show the complete directory history"),
    ("Alt+F8, Ctrl+Down", "Command line history"),
    ("Alt+F10", "Directory tree of the current drive"),
    ("Alt+Left / Right / Down", "Directory history back / forward / list"),
    ("Shift+F2", "Compare directories"),
    ("Shift+F4", "Create new text file and edit"),
    ("Menu", "Context menu for the focused list or text field"),
    ("Shift+Menu / Shift+F10", "Extended file menu or text editing menu"),
    ("Tab", "Return from the command line or switch panels"),
    ("Shift+Tab", "Switch between the file list and its separate tree"),
    ("Ctrl+Shift+F8", "Separate tree: one, two, none"),
    ("In a separate tree", "Arrows move and open/close, Enter or a click opens the folder in the panel, Num +/- open/close, letters search, F5/F6/F8/Shift+F6/F7, Alt+Enter, Menu, Shift+Menu/Shift+F10, Ctrl+C/X/V act on the folder"),
    ("Insert / Space", "Select file (Space also counts directory size)"),
    ("Num + / Num - / Num *", "Select group / unselect group / invert"),
    ("Ctrl+Num + / Ctrl+Num -", "Select all / unselect all"),
    ("Alt+Num +", "Select all files with the same extension"),
    ("Num /", "Restore selection"),
    ("Backspace, Ctrl+PgUp", "Parent directory"),
    ("Ctrl+PgDn", "Open directory or archive"),
    ("Ctrl+\\", "Root directory"),
    ("Ctrl+Left / Ctrl+Right", "Open directory in left / right panel"),
    ("Ctrl+F1 / Ctrl+F2", "Brief / full view"),
    ("Ctrl+Shift+F1", "Thumbnails view"),
    ("Shift+F1", "Custom columns menu"),
    ("Ctrl+F9", "Print the file under the cursor"),
    ("Ctrl+F8", "Directory tree"),
    ("Ctrl+F3..F7", "Sort by name / extension / time / size / unsorted"),
    ("Ctrl+F10 / F11 / F12", "All files / programs / custom filter"),
    ("Ctrl+A", "Select all"),
    ("Ctrl+B", "Branch view (all files in subdirectories)"),
    ("Ctrl+C / X / V", "Copy / cut / paste files or selected text"),
    ("Ctrl+D", "Directory hotlist"),
    ("Ctrl+F", "Connect to an FTP/FTPS/SFTP server (saved connections)"),
    ("Ctrl+N", "New FTP/FTPS/SFTP connection (host name or URL)"),
    ("Ctrl+Shift+F", "Disconnect from the server"),
    ("Ctrl+H", "Show hidden and system files"),
    ("Ctrl+L", "Calculate occupied space"),
    ("Ctrl+M", "Multi-rename tool"),
    ("Ctrl+P", "Copy current path to command line"),
    ("Ctrl+Shift+P", "Search commands and settings"),
    ("Ctrl+,", "Options (Ctrl+F to search settings)"),
    ("Ctrl+Shift+O", "Copy opposite panel path to command line"),
    ("Ctrl+Space in the command line", "Complete the directory argument of cd"),
    ("Ctrl+Q", "Quick view panel"),
    ("Ctrl+S", "Quick search with filter (Ctrl+S in the box: filter on/off)"),
    ("Ctrl+Shift+S", "Quick search with the last filter"),
    ("Ctrl+T / Ctrl+W", "Panel: new / close tab. Command line: delete next / previous word"),
    ("Ctrl+Tab", "Next tab"),
    ("Ctrl+Shift+T", "Duplicate the current tab in the background"),
    ("Ctrl+Shift+W", "Close other unlocked tabs in this panel"),
    ("Ctrl+Shift+A", "Show all tabs in this panel"),
    ("Ctrl+U", "Exchange panels"),
    ("Ctrl+Up", "Panel: open the folder under the cursor (or current folder for a file) in a background tab. Command line: open history"),
    ("Ctrl+Enter / Ctrl+Shift+Enter", "Append file name / full path to command line"),
    ("Alt+Enter", "Properties"),
    ("Alt+Shift+Enter", "Calculate size of all directories"),
    ("Ctrl+Alt+Letters", "Quick search (configurable)"),
    ("Shift+Left / Right", "Focus the command line from any file view"),
    ("Command line", "Up / Down returns to the list without moving the cursor. Esc also clears the draft. Num +, -, *, / type symbols."),
    ("Shift+Up / Down", "Recall older / newer commands and select the entire text without opening history"),
    ("Ctrl+E", "Recall the previous command"),
    ("Ctrl+Up / Down in history", "Preview the selected command with all text selected. Enter accepts it. Esc restores the draft."),
    ("Enter (command line)", "Run command (cd/md/rd handled internally)"),
    ("Click on the path line", "A folder: go there; elsewhere: type or paste a path (Enter)"),
    ("Right mouse button", "Select / unselect; drag to select several; hold for the context menu"),
    ("Shift+right click", "Select everything from the last clicked file"),
    ("Right click beside the files, on [..] or the path line", "The folder's Explorer menu, with New (Shift: extended menu)"),
];

#[cfg(test)]
mod tests {
    use super::*;

    const CTX: KeyCtx = KeyCtx { editing: false, brief: false };

    #[test]
    fn file_comment_commands_resolve_by_official_name_and_number() {
        for (name, id, expected) in [
            ("cm_LeftComments", "100", Cmd::Comments(PanelRef::Left)),
            ("cm_RightComments", "200", Cmd::Comments(PanelRef::Right)),
            ("cm_SrcComments", "300", Cmd::Comments(PanelRef::Source)),
            ("cm_EditComment", "2700", Cmd::EditComment),
        ] {
            assert_eq!(tc_command(name).map(|command| &command.cmd), Some(&expected));
            assert_eq!(tc_command(id).map(|command| &command.cmd), Some(&expected));
        }
    }

    #[test]
    fn function_keys() {
        assert_eq!(map_key(Key::F5, Modifiers::NONE, CTX), Some(Cmd::Copy));
        assert_eq!(map_key(Key::F6, Modifiers::SHIFT, CTX), Some(Cmd::Rename));
        assert_eq!(map_key(Key::F7, Modifiers::ALT, CTX), Some(Cmd::Search));
        assert_eq!(map_key(Key::F7, Modifiers::ALT | Modifiers::SHIFT, CTX), Some(Cmd::SearchStandalone));
        assert_eq!(map_key(Key::F8, Modifiers::CTRL, CTX), Some(Cmd::PanelTree(PanelRef::Source)));
        assert_eq!(map_key(Key::F3, Modifiers::CTRL, CTX), Some(Cmd::SortBy(SortColumn::Name)));
        assert_eq!(map_key(Key::F3, Modifiers::ALT | Modifiers::SHIFT, CTX), Some(Cmd::ViewInternal(false)));
        assert_eq!(map_key(Key::F, Modifiers::CTRL, CTX), Some(Cmd::FtpConnect));
        assert_eq!(map_key(Key::F, Modifiers::CTRL | Modifiers::SHIFT, CTX), Some(Cmd::FtpDisconnect));
        assert_eq!(map_key(Key::N, Modifiers::CTRL, CTX), Some(Cmd::FtpNew));
        assert_eq!(map_key(Key::F8, Modifiers::CTRL | Modifiers::SHIFT, CTX), Some(Cmd::SwitchSeparateTree));
        assert_eq!(map_key(Key::Tab, Modifiers::SHIFT, CTX), Some(Cmd::ToggleTreeFocus));
    }

    #[test]
    fn separate_tree_commands_by_name_and_number() {
        assert_eq!(tc_command("cm_SwitchSeparateTree").map(|c| c.id), Some(3203));
        assert_eq!(tc_command("3202").map(|c| c.cmd.clone()), Some(Cmd::SeparateTree(2)));
        assert_eq!(tc_command("cm_focustrgtree").map(|c| c.cmd.clone()), Some(Cmd::FocusTree(PanelRef::Target)));
        assert_eq!(PanelRef::Target.side(Side::Left), Side::Right);
    }

    #[test]
    fn command_line_dependent_keys() {
        let typing = KeyCtx { editing: true, brief: false };
        assert_eq!(map_key(Key::Enter, Modifiers::NONE, CTX), Some(Cmd::Open));
        assert_eq!(map_key(Key::Enter, Modifiers::NONE, typing), Some(Cmd::ExecuteCommandLine { keep_open: false }));
        assert_eq!(map_key(Key::Backspace, Modifiers::NONE, typing), None);
        assert_eq!(map_key(Key::Space, Modifiers::NONE, typing), None);
        for (key, movement) in [(Key::ArrowUp, Cmd::Up), (Key::ArrowDown, Cmd::Down)] {
            assert_eq!(map_key(key, Modifiers::NONE, typing), Some(Cmd::FocusPanel));
            assert_eq!(map_key(key, Modifiers::NONE, CTX), Some(movement));
        }
        let brief = KeyCtx { editing: false, brief: true };
        assert_eq!(map_key(Key::ArrowRight, Modifiers::NONE, brief), Some(Cmd::Right));
    }

    #[test]
    fn menus_have_no_duplicate_shortcuts() {
        let mut seen = std::collections::HashSet::new();
        for (_, items) in main_menu() {
            for it in items.iter().filter(|i| !i.shortcut.is_empty()) {
                assert!(seen.insert(it.shortcut), "duplicate shortcut {}", it.shortcut);
            }
        }
    }
}
