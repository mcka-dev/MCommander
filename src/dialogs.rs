//! Modal dialogs, including job progress and the overwrite prompt.

use crate::app::App;
use crate::attributes::BITS as ATTR_BITS;
use crate::checksum::Algorithm;
use crate::config::{Config, HotlistEntry, InterfaceScale, QuickSearchMode, ThemeMode};
use crate::{fonts, format};
use crate::ops::{Decision, OpKind, OpRequest, Source};
use crate::panel::{FileFilter, Side};
use crate::theme::Palette;
use egui::{Align, Context, Key, Layout, RichText, Ui};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Archive formats offered by the pack dialog.
const PACK_FORMATS: [&str; 10] = [".zip", ".7z", ".tar", ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".rar", ".arj", ".lzh"];

fn pack_target(text: &str) -> (PathBuf, Option<bool>) {
    let text = text.trim().trim_matches('"');
    let (path, extension, external) = match text.split_once(':') {
        Some((prefix, path)) => match prefix.to_ascii_lowercase().as_str() {
            "ext" => (path, Some("zip"), Some(true)),
            "int" => (path, Some("zip"), Some(false)),
            "rar" => (path, Some("rar"), Some(true)),
            "arj" => (path, Some("arj"), Some(true)),
            "lha" | "lzh" => (path, Some("lzh"), Some(true)),
            "zip" => (path, Some("zip"), None),
            "7z" => (path, Some("7z"), None),
            _ => (text, None, None),
        },
        None => (text, None, None),
    };
    let mut path = PathBuf::from(crate::vfs::expand_env(path.trim().trim_matches('"')));
    if let Some(ext) = extension {
        path.set_extension(ext);
    } else if path.extension().is_none() {
        path.set_extension("zip");
    }
    (path, external)
}

/// The archive extension at the end of `name` (".tar.gz" before ".gz"), or "".
fn archive_suffix<'a>(name: &'a str, packers: &crate::plugins::packer::Packers) -> &'a str {
    let lower = name.to_ascii_lowercase();
    let mut best = "";
    for ext in PACK_FORMATS {
        if lower.ends_with(ext) && ext.len() > best.len() {
            best = ext;
        }
    }
    if lower.ends_with(".lha") { best = ".lha"; }
    if best.is_empty() && packers.handles(std::path::Path::new(name))
        && let Some((_, ext)) = name.rsplit_once('.') {
        return &name[name.len() - ext.len() - 1..];
    }
    &name[name.len() - best.len()..]
}

pub enum ConfirmAction {
    WfxTransfer(crate::plugins::filesystem::Transfer,bool),
    RunDownloadList(Vec<crate::remote::download_list::PreparedJob>),
    WfxDelete { side: Side, module: Arc<PathBuf>, dir: String, entries: Vec<crate::vfs::FileEntry> },
    CloseTab(Side, u64),
    Delete(Vec<Source>, bool),
    DeleteIncludingIgnored(Vec<Source>),
    /// Add a connection made with Ctrl+N to the saved list.
    SaveSite(Box<crate::remote::sites::Site>),
    /// Upload an edited temporary copy back to its server directory.
    Upload(PathBuf, std::sync::Arc<crate::remote::Connection>, String, bool),
    ReplaceChecksum { dir: PathBuf, files: Vec<PathBuf>, options: crate::checksum::CreateOptions, algorithm: Algorithm },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputKind {
    RenameTab(Side, u64),
    VolumeLabel { letter: char, serial: u32 },
    MkDir,
    MkDirOther,
    FolderOptions(Side, crate::buttonbar::FolderSwitches),
    NewFile { launch: bool },
    EditOptions(crate::buttonbar::EditSwitches),
    /// Rename the folder `App::tree_target` (from a separate tree).
    TreeRename,
    /// New folder inside `App::tree_target`.
    TreeMkDir,
    SelectGroup { select: bool, folders: Option<bool> },
    CustomFilter(Side),
    FtpAddToList(Vec<String>),
    AdministerServer(Side),
    CreateShortcuts(Vec<PathBuf>, Option<crate::ops::OverwriteMode>),
}

#[derive(Clone)]
pub struct AttrState {
    fields: Option<Vec<(crate::plugins::Plugin, crate::plugins::content::Field)>>,
    field: Option<usize>,
    unit: usize,
    value: String,
    profile_name: String,
    pub paths: Vec<PathBuf>,
    pub flags: [Option<bool>; 4],
    pub time: String,
    pub set_time: bool,
    pub recursive: bool,
}

pub(crate) struct ChecksumDialog {
    result: Option<Result<crate::checksum::Report, &'static str>>,
    receiver: Receiver<crate::checksum::Report>,
    cancel: Arc<AtomicBool>,
    only_errors: bool,
}

pub(crate) struct FileChange {
    title: &'static str,
    result: Receiver<(String, bool, bool)>,
    cancel: Arc<AtomicBool>,
    category: u16,
}

pub(crate) struct DeleteCheck {
    sources: Vec<Source>,
    result: Receiver<std::io::Result<bool>>,
    cancel: Arc<crate::remote::Cancellation>,
}

impl Drop for DeleteCheck {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl FileChange {
    pub(crate) fn start(ctx: &Context, title: &'static str, category: u16,
        work: impl FnOnce(&AtomicBool) -> (String, bool, bool) + Send + 'static) -> Dialog {
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(&flag));
            ctx.request_repaint();
        });
        Dialog::FileChange(Self { title, result, cancel, category })
    }

    fn checksums(ctx: &Context, dir: PathBuf, files: Vec<PathBuf>, options: crate::checksum::CreateOptions, algorithm: Algorithm, replace: bool) -> Dialog {
        Self::start(ctx, "Create checksum files", crate::operation_log::ARCHIVES, move |cancel| {
            match crate::checksum::create_manifests(&dir, &files, algorithm, &options, replace, cancel) {
                Ok((count, outputs)) => (format!("Wrote {count} checksum(s) to {outputs} manifest(s)."), false, false),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => ("Cancelled. No checksum file was replaced.".into(), false, true),
                Err(e) => (e.to_string(), true, false),
            }
        })
    }
}

impl Drop for FileChange {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for ChecksumDialog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct TransferOptions {
    pub filter: String,
    pub branch_base: Option<PathBuf>,
    pub keep_relative: bool,
    pub copy_ntfs_permissions: bool,
    pub enqueue: bool,
    pub background: Option<bool>,
    pub behavior: crate::ops::TransferBehavior,
    pub selected_targets: Option<Vec<crate::ops::Dest>>,
}

pub enum Dialog {
    ChainStep { dialog: Box<Dialog>, confirmation: Box<crate::bar_ui::ConfirmationChain> },
    CommandBrowser { filter: String, focus: u8 },
    WfxRequest { request: crate::plugins::filesystem::Request, first: bool, resume: Option<Box<Dialog>> },
    WfxBusy(Arc<AtomicBool>),
    WfxAttributes {side:Side,module:Arc<PathBuf>,dir:String,entries:Vec<crate::vfs::FileEntry>, state:AttrState},
    Message { title: String, text: String, error: bool },
    AdminView {
        path: PathBuf,
        target: Option<egui::ViewportId>,
        result: Option<Receiver<std::io::Result<Option<crate::viewer::ViewerFile>>>>,
    },
    AdminFolder {
        retry: crate::app::FolderRetry,
        result: Option<Receiver<crate::win::admin_listing::Result>>,
    },
    CreateChecksums { dir: PathBuf, files: Vec<PathBuf>, algorithm: Algorithm, options: crate::checksum::CreateOptions },
    ChecksumVerification(ChecksumDialog),
    FileChange(FileChange),
    FileComment(crate::comments::Dialog),
    FileParts { source: PathBuf, dest: String, size: Option<String> },
    MimeFile { source: PathBuf, dest: String, encode: bool, lines: String, bytes: String },
    Print(Box<crate::printing::State>),
    PrintFiles(Vec<PathBuf>),
    SystemInformation(Box<crate::system_info::State>),
    UpdateResult(Option<Result<crate::update::Release, String>>),
    SystemAssociations { extension: String, program: String, kind: String },
    DeleteCheck(DeleteCheck),
    ArchiveEdit(crate::archive_edit::Edit),
    Confirm { title: String, text: String, action: ConfirmAction },
    Input { kind: InputKind, prompt: String, text: String, history: Vec<String>, init: bool, opened: std::time::SystemTime },
    Transfer { mv: bool, sources: Vec<Source>, label: String, target: String, src_dir: Option<PathBuf>, init: bool, verify: bool, extra: TransferOptions },
    Pack { label: String, sources: Vec<Source>, target: String, src_dir: PathBuf, move_files: bool,
        settings: crate::archive::PackSettings, init: bool },
    ArchivePassword {
        side: Side,
        path: PathBuf,
        inner: String,
        password: crate::remote::Secret,
        error: Option<String>,
        init: bool,
        cancel: Arc<AtomicBool>,
        result: Option<Receiver<std::io::Result<()>>>,
    },
    ArchiveEncoding { archive: PathBuf, code_page: Option<u32> },
    Unpack { archives: Vec<PathBuf>, target: String, mask: String, paths: bool, overwrite: bool, separate: bool, code_page: Option<u32>, init: bool },
    Attributes(AttrState),
    RemotePermissions(Box<crate::remote_permissions::RemotePermissions>),
    RemoteProperties(Box<crate::remote_properties::RemotePropertiesDialog>),
    Occupied { what: String, result: Option<crate::vfs::OccupiedSpace> },
    Hotlist { entries: Vec<HotlistEntry>, sel: usize, reveal: bool },
    Options { config: Box<Config>, font_error: Option<String>, page: OptionsPage },
    Shortcuts(crate::shortcuts::Editor),
    StartMenu(crate::start_menu::Editor),
    CustomColumns(crate::custom_columns::Editor),
    ViewModes(crate::view_modes::Editor),
    Plugins(crate::plugins::Editor),
    MultiRename(Box<crate::rename::RenameTool>),
    Sync(Box<crate::sync::SyncTool>),
    Compare(Box<crate::compare_view::CompareView>),
    Tree(Box<crate::tree::TreeDialog>),
    About,
    Keyboard,
    Help { topic: usize, return_to: Option<Box<Dialog>> },
    /// Saved FTP/SFTP connections (Ctrl+F).
    Sites { sel: usize },
    FtpTransferMode(Arc<crate::remote::Connection>),
    SiteEdit(Box<crate::remote_ui::SiteEdit>),
    /// Connect to a URL (Ctrl+N).
    QuickConnect { text: String, error: Option<String>, init: bool },
    Password(Box<crate::remote_ui::PasswordState>),
    HostKey { req: Box<crate::remote_ui::ConnectRequest>, info: crate::remote::HostKeyInfo },
    Certificate { req: Box<crate::remote_ui::ConnectRequest>, info: crate::remote::CertInfo },
    Connecting { label: String },
    /// Change button bar.
    BarEditor(Box<crate::bar_ui::BarEditor>),
    /// Edit "?" parameters before a button's program starts.
    RunParams(Box<crate::bar_ui::PendingRun>),
}

pub(crate) enum ProfileAction {
    Load(String),
    Save(String),
}

pub(crate) fn profile_control(ui: &mut Ui, profiles: &crate::ini::Ini, kind: &str, name: &mut String) -> Option<ProfileAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label("Profile");
        ui.add(crate::text_edit::field(name, 180.0));
        ui.menu_button("Load", |ui| {
            for section in &profiles.sections {
                if let Some(label) = section.name.strip_prefix(kind) && !label.starts_with('<')
                    && ui.button(label).clicked()
                {
                    *name = label.to_owned();
                    action = Some(ProfileAction::Load(section.name.clone()));
                    ui.close();
                }
            }
        });
        let name = name.trim();
        let valid = !name.is_empty() && !name.starts_with(['=', '<']) && !name.contains(['[', ']', '\r', '\n']);
        if ui.add_enabled(valid, egui::Button::new("Save profile")).clicked() {
            action = Some(ProfileAction::Save(format!("{kind}{name}")));
        }
    });
    action
}

impl AttrState {
    fn plugin_fields(plugins: &[crate::plugins::Plugin]) -> Vec<(crate::plugins::Plugin, crate::plugins::content::Field)> {
        plugins.iter().filter(|plugin| plugin.enabled && plugin.kind == crate::plugins::Kind::Content)
            .filter_map(|plugin| crate::plugins::content::Reader::open(plugin).ok().map(|reader| (plugin, reader)))
            .flat_map(|(plugin, mut reader)| std::mem::take(&mut reader.fields).into_iter().filter(|field| field.flags & 1 != 0)
                .map(move |field| (plugin.clone(), field)))
            .collect()
    }

    fn load_profile(&mut self, profiles: &crate::ini::Ini, section: &str, plugins: &[crate::plugins::Plugin]) -> Result<(), String> {
        let plugin = profiles.get(section, "Plugin").ok_or("Unknown plugin attributes profile.")?;
        let field = profiles.get(section, "Field").ok_or("The profile has no plugin field.")?;
        let units = profiles.get_or(section, "Unit", "");
        let value = profiles.get_or(section, "Value", "");
        let value = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value);
        let fields = self.fields.get_or_insert_with(|| Self::plugin_fields(plugins));
        let (index, (_, field)) = fields.iter().enumerate().find(|(_, (module, property))|
            module.name().eq_ignore_ascii_case(plugin) && property.name.eq_ignore_ascii_case(field))
            .ok_or("The saved plugin field is unavailable or read-only.")?;
        let unit = if units.is_empty() {
            0
        } else {
            field.units.iter().position(|name| name.eq_ignore_ascii_case(units)).ok_or("The saved plugin unit is unavailable.")?
        };
        crate::plugins::content::operations::encode(field.kind, value, &mut [0; 8192]).map_err(|error| error.to_string())?;
        self.field = Some(index);
        self.unit = unit;
        self.value = value.to_owned();
        Ok(())
    }

    fn save_profile(&self, profiles: &mut crate::ini::Ini, section: &str) -> Result<(), String> {
        let (plugin, field) = self.field.and_then(|index| self.fields.as_ref()?.get(index))
            .ok_or("Choose an editable plugin field first.")?;
        if self.value.contains(['\r', '\n']) { return Err("The profile value must fit on one line.".into()); }
        crate::plugins::content::operations::encode(field.kind, &self.value, &mut [0; 8192]).map_err(|error| error.to_string())?;
        profiles.set(section, "Plugin", plugin.name());
        profiles.set(section, "Field", &field.name);
        profiles.set(section, "Unit", field.units.get(self.unit).map_or("", String::as_str));
        profiles.set(section, "Value", format!("\"{}\"", self.value));
        Ok(())
    }

    pub(crate) fn apply_options(
        &mut self, args: &str, profiles: &crate::ini::Ini, plugins: &[crate::plugins::Plugin], load: impl Fn(bool) -> Option<PathBuf>,
    ) -> Result<bool, String> {
        use chrono::{Local, NaiveDate, NaiveTime};
        use std::os::windows::fs::MetadataExt;
        self.flags = [None; 4];
        let (immediate, args) = args.trim_start().strip_prefix('=').map_or((false, args), |tail| (true, tail));
        if let Some(name) = args.trim().strip_prefix('<').and_then(|value| value.strip_suffix('>')) {
            let name = name.trim();
            if name.is_empty() || name.contains(['<', '>']) { return Err("Enter a plugin attributes profile name.".into()); }
            self.load_profile(profiles, &format!("AttrProfile:{name}"), plugins)?;
            self.profile_name = name.to_owned();
            return Ok(immediate);
        }
        let mut tokens = args.split_whitespace().peekable();
        while let Some(token) = tokens.next() {
            let lower = token.to_ascii_lowercase();
            match lower.as_str() {
                "+f" => self.recursive = true,
                "-f" => self.recursive = false,
                "+a" | "-a" => self.flags[1] = Some(token.starts_with('+')),
                "+r" | "-r" => self.flags[0] = Some(token.starts_with('+')),
                "+h" | "-h" => self.flags[2] = Some(token.starts_with('+')),
                "+s" | "-s" => self.flags[3] = Some(token.starts_with('+')),
                "+l" | "+l1" | "+l2" => {
                    let path = load(lower == "+l2").ok_or("Select a reference file.")?;
                    let meta = path.metadata().map_err(|error| error.to_string())?;
                    self.flags = ATTR_BITS.map(|(bit, _)| Some(meta.file_attributes() & bit != 0));
                    self.time = format::datetime_secs(meta.modified().map_err(|error| error.to_string())?);
                    self.set_time = true;
                }
                "+c" => {
                    self.time = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
                    self.set_time = true;
                }
                option if option.starts_with("+d") || option.starts_with("+t") => {
                    let now = Local::now().naive_local();
                    let current = chrono::NaiveDateTime::parse_from_str(&self.time, "%Y-%m-%d %H:%M:%S").unwrap_or(now);
                    let value = if token.len() > 2 {
                        Some(&token[2..])
                    } else {
                        tokens.next_if(|next| !next.starts_with(['+', '-']))
                    };
                    if let Some(value) = value {
                        self.time = if option.starts_with("+d") {
                            ["%Y-%m-%d", "%d.%m.%Y", "%d/%m/%Y"].into_iter()
                                .find_map(|fmt| NaiveDate::parse_from_str(value, fmt).ok())
                                .map(|date| date.and_time(current.time()))
                        } else {
                            ["%H:%M:%S", "%H:%M"].into_iter()
                                .find_map(|fmt| NaiveTime::parse_from_str(value, fmt).ok())
                                .map(|time| current.date().and_time(time))
                        }.ok_or_else(|| format!("Invalid date/time: {value}"))?.format("%Y-%m-%d %H:%M:%S").to_string();
                        self.set_time = true;
                    } else if self.set_time {
                        let original = self.paths.first().and_then(|path| path.metadata().ok()?.modified().ok())
                            .map(chrono::DateTime::<Local>::from).map(|time| time.naive_local()).unwrap_or(now);
                        self.time = if option.starts_with("+d") { original.date().and_time(current.time()) }
                            else { current.date().and_time(original.time()) }.format("%Y-%m-%d %H:%M:%S").to_string();
                    }
                }
                _ => return Err(format!("Unsupported OPENATTRIBUTES option: {token}")),
            }
        }
        Ok(immediate)
    }

    pub(crate) fn start(self, ctx: &Context) -> Result<Dialog, String> {
        if let Some((plugin,field)) = self.field.and_then(|i|self.fields.as_ref()?.get(i)).cloned() {
            return Ok(FileChange::start(ctx,"Change plugin attributes",0,move |cancel| {
                let result = crate::plugins::content::Reader::open(&plugin)
                    .and_then(|r|r.write(&self.paths,&field,self.unit as i32,&self.value,cancel));
                match result {
                    Ok(()) => (format!("Changed {} item(s).",self.paths.len()),false,false),
                    Err(e) => (e.to_string(),true,cancel.load(Ordering::Relaxed)),
                }
            }));
        }
        let time = self.set_time.then(|| crate::attributes::parse_time(&self.time)).transpose()?;
        Ok(FileChange::start(ctx, "Change attributes", 0, move |cancel| {
            let report = crate::attributes::apply(self.paths, self.flags, time, self.recursive, cancel);
            let mut text = if report.cancelled { "Cancelled. ".to_owned() } else { String::new() };
            text.push_str(&format!("Changed {} item(s). Skipped {} link(s).", report.changed, report.skipped));
            if !report.errors.is_empty() {
                text.push_str("\n\n");
                text.push_str(&report.errors.join("\n"));
            }
            (text, !report.errors.is_empty(), report.cancelled)
        }))
    }
}

impl Dialog {
    pub(crate) fn interface_scale_preview(&self) -> Option<InterfaceScale> {
        match self {
            Self::Options { config, .. } => Some(config.interface_scale),
            Self::Help { return_to: Some(dialog), .. } | Self::WfxRequest { resume: Some(dialog), .. } => {
                dialog.interface_scale_preview()
            }
            _ => None,
        }
    }

    pub(crate) fn accepts_command_chain(&self) -> bool {
        matches!(self,
            Self::Transfer { .. } | Self::Pack { .. } | Self::Unpack { .. } | Self::DeleteCheck(_)
                | Self::Confirm { action: ConfirmAction::Delete(..) | ConfirmAction::DeleteIncludingIgnored(_)
                    | ConfirmAction::WfxTransfer(..) | ConfirmAction::WfxDelete { .. }, .. }
                | Self::Input { kind: InputKind::MkDir | InputKind::MkDirOther | InputKind::FolderOptions(..)
                    | InputKind::TreeRename | InputKind::TreeMkDir | InputKind::CreateShortcuts(..), .. }
        )
    }

    pub(crate) fn apply_archive_options(&mut self, mut args: &str) -> bool {
        while !args.is_empty() {
            let Some(flag) = args.strip_prefix('/').and_then(|s| s.chars().next()).filter(char::is_ascii) else { return false };
            args = &args[2..];
            let flag = flag.to_ascii_uppercase();
            let value = if let Some(tail) = args.strip_prefix("=\"") {
                let Some((value, rest)) = tail.split_once('"') else { return false };
                args = rest;
                value
            } else {
                let (value, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                args = rest;
                value.trim_start_matches('=')
            };
            args = args.trim_start();
            let on = matches!(value, "" | "1");
            match (&mut *self, flag) {
                (Self::Pack { move_files, .. }, 'M') if on || value == "0" => *move_files = on,
                (Self::Pack { settings, .. }, 'Z') => {
                    let Ok(level @ 0..=9) = value.parse() else { return false };
                    settings.level = level;
                }
                (Self::Pack { target, src_dir, .. }, 'T') => {
                    let Some(name) = std::path::Path::new(target).file_name().map(|n| n.to_owned()) else { return false };
                    let path = match value {
                        "" | "." => src_dir.join(name),
                        dir if dir.ends_with("\\.") => std::path::Path::new(&dir[..dir.len()-1]).join(name),
                        path => std::path::PathBuf::from(path),
                    };
                    *target = path.to_string_lossy().into_owned();
                }
                (Self::Pack { target, .. }, 'E') => {
                    if !matches!(value.to_ascii_lowercase().as_str(), "zip" | "7z" | "tar" | "tar.gz" | "tar.xz" | "tar.bz2" | "tar.zst") { return false; }
                    *target = std::path::Path::new(target).with_extension(value).to_string_lossy().into_owned();
                }
                (Self::Unpack { target, .. }, 'T') => *target = if value == "." { String::new() } else { value.into() },
                (Self::Unpack { paths, .. }, 'D') if on || value == "0" => *paths = on,
                (Self::Unpack { separate, .. }, 'S') if on || value == "0" => *separate = on,
                _ => return false,
            }
        }
        true
    }

    pub(crate) fn check_ignored_delete(ctx: &Context, sources: Vec<Source>, ignored: Arc<crate::ignore_list::IgnoreList>) -> Self {
        let (send, result) = mpsc::channel();
        let cancel = Arc::new(crate::remote::Cancellation::default());
        let scan = cancel.clone();
        let tasks = sources.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(ignored.contains_for_delete(&tasks, &scan));
            ctx.request_repaint();
        });
        Self::DeleteCheck(DeleteCheck { sources, result, cancel })
    }

    pub fn input(kind: InputKind, prompt: &str, text: String, history: Vec<String>) -> Dialog {
        Dialog::Input { kind, prompt: prompt.to_string(), text, history, init: true, opened: std::time::SystemTime::now() }
    }

    pub(crate) fn verify_checksums(manifests: Vec<(PathBuf, Algorithm)>, ctx: Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            if let Some(report) = crate::checksum::verify(&manifests, &flag) {
                let _ = sender.send(report);
            }
            ctx.request_repaint();
        });
        Self::ChecksumVerification(ChecksumDialog { result: None, receiver, cancel, only_errors: false })
    }

    pub(crate) fn wfx_attributes(side:Side,module:Arc<PathBuf>,dir:String,entries:Vec<crate::vfs::FileEntry>)->Self {
        let time=entries.first().and_then(|e|e.modified).map(format::datetime_secs).unwrap_or_default();
        let state=AttrState{fields:None,field:None,unit:0,value:String::new(),profile_name:String::new(),flags:[None;4],time,set_time:false,recursive:false,paths:Vec::new()};
        Self::WfxAttributes{side,module,dir,entries,state}
    }

    pub fn attributes(paths: Vec<PathBuf>) -> Dialog {
        use std::os::windows::fs::MetadataExt;
        let metas: Vec<_> = paths.iter().filter_map(|p| std::fs::metadata(p).ok()).collect();
        let mut flags = [None; 4];
        for (i, (bit, _)) in ATTR_BITS.iter().enumerate() {
            let on = metas.iter().filter(|m| m.file_attributes() & bit != 0).count();
            flags[i] = if on == 0 {
                Some(false)
            } else if on == metas.len() {
                Some(true)
            } else {
                None
            };
        }
        let time = metas.first().and_then(|m| m.modified().ok()).map(format::datetime_secs).unwrap_or_default();
        Dialog::Attributes(AttrState { fields: None, field: None, unit: 0, value:String::new(), profile_name: String::new(), paths, flags, time, set_time: false, recursive: false })
    }
}

fn modal_frame(ctx: &Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::same(14))
}

/// Shows a modal with a title; returns the inner value and whether Escape
/// was pressed.
pub(crate) fn modal<R>(ctx: &Context, id: &str, title: &str, pal: &Palette, width: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    modal_layout(ctx, id, title, pal, width, |ui| scroll_panel(ui, pal, "dialog-body", f32::INFINITY, add))
}

pub(crate) fn modal_layout<R>(ctx: &Context, id: &str, title: &str, pal: &Palette, width: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let frame = modal_frame(ctx).fill(pal.face);
    let modal = egui::Modal::new(egui::Id::unique(id)).frame(frame);
    if !egui::Popup::is_any_open(ctx)
        && ctx.memory(|m| m.is_above_modal_layer(modal.area.layer()))
        && let Some(focused) = ctx.memory(|m| m.focused())
        && ctx.read_response(focused).is_none_or(|r| r.layer_id != modal.area.layer())
    {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
    let resp = modal.show(ctx, |ui| {
        ui.set_width(width);
        ui.label(RichText::new(title).strong().size(ui.style().text_styles[&egui::TextStyle::Body].size + 1.5));
        ui.add_space(8.0);
        // An Area starts with its last measured size, even if the viewport has changed.
        let body = ui.available_rect_before_wrap();
        let title_height = body.top() - ui.min_rect().top();
        let max_height = (ctx.content_rect().height() - frame.total_margin().sum().y - title_height - 12.0).max(0.0);
        let bounds = egui::Rect::from_min_size(body.min, egui::vec2(width, max_height));
        ui.scope_builder(egui::UiBuilder::new().max_rect(bounds), add).inner
    });
    let esc = resp.is_top_modal && !resp.any_popup_open && ctx.input(|i| i.key_pressed(Key::Escape));
    (resp.inner, esc)
}

pub(crate) fn scroll_panel<R>(ui: &mut Ui, pal: &Palette, id: &str, max_height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    scroll_panel_with(ui, pal, id, max_height, |area, ui| area.show(ui, add))
}

pub(crate) fn scroll_panel_with<R>(
    ui: &mut Ui, pal: &Palette, id: &str, max_height: f32,
    draw: impl FnOnce(egui::ScrollArea, &mut Ui) -> egui::scroll_area::ScrollAreaOutput<R>,
) -> R {
    use egui::scroll_area::ScrollBarVisibility;

    let width = crate::ui::COMPACT_SCROLL_W;
    let scroll_id = ui.make_persistent_id(("shared-scroll-track", id));
    let offset_id = scroll_id.with("track-offset");
    let next_offset = ui.data_mut(|data| data.remove_temp::<f32>(offset_id));
    let mut area = egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(max_height)
        .min_scrolled_height(0.0)
        .auto_shrink([false, true])
        .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
        .content_margin(egui::Margin { right: width as i8, ..egui::Margin::ZERO });
    if let Some(offset) = next_offset {
        area = area.vertical_scroll_offset(offset);
    }
    let output = draw(area, ui);
    let view = output.inner_rect;
    let overflow = output.content_size.y - view.height();
    if overflow > 1.0 && view.is_positive() {
        let track = egui::Rect::from_min_max(view.right_top() - egui::vec2(width, 0.0), view.right_bottom());
        let visible = view.height().round() as usize;
        let total = visible + overflow.ceil() as usize;
        let offset = output.state.clamped_offset().y.round() as usize;
        let step = (ui.spacing().interact_size.y + ui.spacing().item_spacing.y).round() as usize;
        if let Some(next) = crate::ui::scroll_track_with_step(ui, pal, scroll_id, track, total, visible, true, offset, step)
            && next != offset
        {
            ui.data_mut(|data| data.insert_temp(offset_id, (next as f32).min(overflow)));
            ui.ctx().request_repaint();
        }
    }
    output.inner
}

/// Caps a list while leaving room for controls below it. The dialog body can
/// still scroll when there is too little room for both the list and the controls.
pub(crate) fn list_height(ui: &Ui, preferred: f32, below: f32) -> f32 {
    (ui.available_height() - below).clamp(48.0, preferred)
}

const ACTION_HEIGHT: f32 = 24.0;
const ACTION_TOP_SPACE: f32 = 10.0;
const OPTIONS_WIDTH: f32 = 560.0;

fn action_footer_height(ui: &Ui) -> f32 {
    ACTION_TOP_SPACE + ACTION_HEIGHT + ui.spacing().item_spacing.y
}

pub(crate) fn scroll_above_actions(ui: &mut Ui, pal: &Palette, id: &str, add: impl FnOnce(&mut Ui)) {
    let height = (ui.available_height() - action_footer_height(ui)).max(0.0);
    scroll_panel(ui, pal, id, height, add);
}

pub(crate) fn action_button<'a>(ui: &Ui, label: &'a str, width: f32, default: bool) -> egui::Button<'a> {
    let button = egui::Button::new(label).min_size(egui::vec2(width, ACTION_HEIGHT));
    if default {
        button.stroke(egui::Stroke::new(1.5, ui.visuals().widgets.active.bg_stroke.color))
    } else {
        button
    }
}

/// With no focused control, the first arrow moves from the visual default.
fn initial_button_focus(ui: &Ui, count: usize, default: Option<usize>) -> Option<usize> {
    let default = default?;
    if count < 2 || !ui.is_visible() || ui.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ui.ctx()) {
        return None;
    }
    ui.input(|i| i.events.iter().rev().find_map(|event| match event {
        egui::Event::Key { key, pressed: true, modifiers, .. } if modifiers.is_none() => match key {
            Key::ArrowLeft => Some((default + count - 1) % count),
            Key::ArrowRight => Some((default + 1) % count),
            _ => None,
        },
        _ => None,
    }))
}

fn button_choices(ui: &mut Ui, labels: &[&str], width: f32, default: Option<usize>) -> Option<(usize, egui::Response)> {
    let initial_focus = initial_button_focus(ui, labels.len(), default);
    let rtl = ui.layout().main_dir == egui::Direction::RightToLeft;
    let mut clicked = None;
    for offset in 0..labels.len() {
        let i = if rtl { labels.len() - 1 - offset } else { offset };
        let response = ui.add(action_button(ui, labels[i], width, default == Some(i)));
        if initial_focus == Some(i) {
            // egui resolves arrow focus at the end of the frame. This first move already picked its target.
            ui.memory_mut(|m| {
                m.request_focus(response.id);
                m.move_focus(egui::FocusDirection::None);
            });
            ui.ctx().request_repaint();
        }
        if response.clicked() {
            clicked = Some((i, response));
        }
    }
    clicked
}

fn clicked_button(ui: &mut Ui, labels: &[&str], default: Option<usize>) -> Option<(usize, egui::Response)> {
    ui.add_space(ACTION_TOP_SPACE);
    let bounds = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(ui.available_width(), ACTION_HEIGHT));
    ui.scope_builder(egui::UiBuilder::new().max_rect(bounds).layout(Layout::right_to_left(Align::Center)), |ui| {
        button_choices(ui, labels, 84.0, default)
    }).inner
}

/// A focused control handles Enter first. The default is used only if Enter is still unhandled.
pub(crate) fn buttons(ui: &mut Ui, labels: &[&str], default: Option<usize>) -> Option<usize> {
    clicked_button(ui, labels, default).map(|(i, _)| i).or_else(|| default.filter(|_| default_enter(ui)))
}

fn shift_on_confirmation(ui: &Ui, response: &egui::Response) -> bool {
    let pointer = response.clicked_by(egui::PointerButton::Primary);
    let keyboard = !pointer && response.has_focus();
    // Sample the event that confirmed Yes, since Shift may change later in the same frame.
    ui.input(|i| i.events.iter().rev().find_map(|event| match event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers }
            if pointer && response.interact_rect.contains(*pos) => Some(modifiers.shift_only()),
        egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, modifiers, .. }
            if keyboard => Some(modifiers.shift_only()),
        _ => None,
    }).unwrap_or(false))
}

fn delete_buttons(ui: &mut Ui, labels: &[&str], default: usize) -> Option<(usize, bool)> {
    if let Some((index, response)) = clicked_button(ui, labels, Some(default)) {
        return Some((index, index == 0 && shift_on_confirmation(ui, &response)));
    }
    if !default_button_available(ui) {
        return None;
    }
    // Read modifiers from the Enter event. Shift may be released before this frame is drawn.
    ui.input_mut(|input| {
        if input.key_pressed(Key::Escape) {
            return None;
        }
        let (index, shift) = input.events.iter().enumerate().find_map(|(index, event)| match event {
            egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                if modifiers.is_none() || modifiers.shift_only() => Some((index, modifiers.shift_only())),
            _ => None,
        })?;
        input.events.remove(index);
        Some((default, shift))
    })
}

pub(crate) fn enter(ui: &Ui) -> bool {
    ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.any() && !i.key_pressed(Key::Escape))
}

fn default_button_available(ui: &Ui) -> bool {
    ui.is_visible()
        && ui.memory(|m| m.focused().is_none())
        && !egui::Popup::is_any_open(ui.ctx())
}

pub(crate) fn default_enter(ui: &Ui) -> bool {
    default_button_available(ui)
        && enter(ui)
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
}

/// Focuses a text field and selects the char range `from..to` *before* it is
/// drawn: egui collapses the selection of fields that do not have focus.
pub fn focus_select(ui: &Ui, id: egui::Id, from: usize, to: usize) {
    ui.memory_mut(|m| m.request_focus(id));
    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(from), egui::text::CCursor::new(to))));
    state.store(ui.ctx(), id);
}

/// Like [`focus_select`] for the main field of a modal dialog: applied on the
/// first two frames, because a modal's first frame is an invisible sizing
/// pass that drops keyboard focus.
pub fn focus_select_modal(ui: &Ui, id: egui::Id, first: bool, from: usize, to: usize) {
    let key = id.with("focus-frames");
    let left = if first { 2u8 } else { ui.data(|d| d.get_temp::<u8>(key)).unwrap_or(0) };
    if left > 0 {
        focus_select(ui, id, from, to);
        ui.data_mut(|d| d.insert_temp(key, left - 1));
    }
}

fn text_field(ui: &mut Ui, text: &mut String, id: &str, first: bool) {
    let id = egui::Id::unique(id);
    focus_select_modal(ui, id, first, 0, text.chars().count());
    ui.add(crate::text_edit::field(text, f32::INFINITY).id(id));
}

const HELP_TOPICS: [(&str, &str); 7] = [
    ("Panels and keyboard", "Tab switches panels. Ctrl+T opens a folder tab and Ctrl+W closes it. Use the tab menu to save or load a group of tabs. Show > Vertical Alignment places the panels above each other."),
    ("Copy, move and delete", "F5 copies selected files to the other panel. F6 moves them. Ctrl+Shift+F5 creates Windows shortcuts there. F8 opens the delete confirmation. The operation panel shows conflicts, errors and cancellation."),
    ("Archives and file parts", "Alt+F5 creates an archive, Alt+F9 extracts by mask, and Alt+Shift+F9 tests archive data. Use Files > Split File to create numbered parts and a CRC manifest. Choose the first part and Files > Combine Files to restore it."),
    ("Search and comparison", "Alt+F7 opens Find Files. Saved search filters can be used in selection and copying. Synchronize Directories compares two local folders and shows the planned differences before any file is copied."),
    ("Settings and connections", "Open Configuration > Options for colors, layout, programs and controls. Use the Net menu to configure FTP, FTPS and SFTP. Settings can be imported from Total Commander. The import summary identifies unmapped settings."),
    ("File associations", "Files > Associate With shows the Windows default app for the selected file. Open Windows Settings to change it. Configure internal file rules to change how MCommander opens, views and edits files."),
    ("Compatibility", "MCommander supports local and UNC paths. Available file operations depend on the archive format, the server and Windows permissions. Check About for the settings path and version. System associations are managed by Windows."),
];

fn help_topic(dialog: Option<&Dialog>) -> usize {
    match dialog {
        Some(Dialog::ChainStep { dialog, .. }) => help_topic(Some(dialog)),
        Some(Dialog::Transfer { .. } | Dialog::Confirm { .. }) => 1,
        Some(Dialog::Pack { .. } | Dialog::Unpack { .. } | Dialog::FileParts { .. }) => 2,
        Some(Dialog::Sync(_) | Dialog::Compare(_)) => 3,
        Some(Dialog::Options { .. } | Dialog::Sites { .. } | Dialog::SiteEdit(_)) => 4,
        Some(Dialog::SystemAssociations { .. }) => 5,
        Some(Dialog::About) => 6,
        _ => 0,
    }
}

pub(crate) fn open_help(app: &mut App) {
    if matches!(app.dialog, Some(Dialog::Help { .. })) { return; }
    let previous = app.dialog.take();
    app.dialog = Some(Dialog::Help { topic: help_topic(previous.as_ref()), return_to: previous.map(Box::new) });
}

pub fn draw(app: &mut App, ctx: &Context) {
    app.poll_update(ctx);
    if matches!(app.dialog, None | Some(Dialog::WfxBusy(_))) && let Some(request) = app.wfx_requests.pop_front() {
        let resume = app.dialog.take().map(Box::new);
        app.dialog = Some(Dialog::WfxRequest { request, first: true, resume });
    }
    if app.dialog.as_ref().is_some_and(|dialog| !matches!(dialog, Dialog::WfxBusy(_) | Dialog::WfxRequest { .. }))
        && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
        open_help(app);
    }
    if app.dialog.is_none() {
        draw_job(app, ctx);
        return;
    }
    let pal = app.pal.clone();
    let (mut dialog, confirmation) = match app.dialog.take().unwrap() {
        Dialog::ChainStep { dialog, confirmation } => (*dialog, Some(confirmation)),
        dialog => (dialog, None),
    };
    if confirmation.as_ref().is_some_and(|chain| !chain.matches(app)) {
        app.toast("Command sequence stopped because the panel changed.");
        return;
    }
    let work = confirmation.as_ref().map(|_| app.chain_work());
    let mut accepted = false;
    let keep = match &mut dialog {
        Dialog::ChainStep { .. } => unreachable!("nested command confirmation"),
        Dialog::WfxAttributes{side,module,dir,entries,state}=>{
            let info=app.wfx.info(module).unwrap_or_default();
            let (action,escape)=modal(ctx,"wfx-attr","Change attributes",&pal,420.0,|ui|{
                ui.label(format!("{} selected item(s)",entries.len()));
                for (i,(_,name)) in ATTR_BITS.iter().enumerate(){
                    ui.horizontal(|ui|{
                        ui.label(*name);
                        ui.selectable_value(&mut state.flags[i],None,"Unchanged");
                        ui.selectable_value(&mut state.flags[i],Some(true),"Set");
                        ui.selectable_value(&mut state.flags[i],Some(false),"Clear");
                    });
                }
                ui.checkbox(&mut state.set_time,"Modified (YYYY-MM-DD HH:MM:SS)");
                ui.add_enabled(state.set_time,crate::text_edit::field(&mut state.time,ui.available_width()));
                if info.fields.iter().any(|f| f.flags&1!=0){
                    ui.menu_button(state.field.and_then(|i|info.fields.get(i)).map_or("Plugin field…",|f|&f.name),|ui|{
                        ui.selectable_value(&mut state.field,None,"Unchanged");
                        for (i,f) in info.fields.iter().enumerate().filter(|(_,f)|f.flags&1!=0) {
                            if ui.selectable_value(&mut state.field,Some(i),&f.name).changed(){state.unit=0;state.value.clear();}
                        }
                    });
                    if let Some(f)=state.field.and_then(|i|info.fields.get(i)) {
                        if !f.units.is_empty(){egui::ComboBox::from_id_salt("unit").show_index(ui,&mut state.unit,f.units.len(),|i|&f.units[i]);}
                        ui.add(crate::text_edit::field(&mut state.value,ui.available_width()));
                    }
                }
                buttons(ui,&["OK","Cancel"],Some(0))
            });
            if action==Some(0) && !escape {
                let time=state.set_time.then(||crate::attributes::parse_time(&state.time)).transpose();
                if let Err(e)=time {app.toast(e);true} else {
                    let time=time.unwrap();
                    let flags=state.flags;
                    let field=state.field.and_then(|i|info.fields.get(i)).map(|f|(f.index,state.unit as i32,state.value.clone()));
                    let folder=dir.clone();
                    let entries=std::mem::take(entries);
                    app.wfx_action(*side,module,move|s|{
                        let _status=s.status(&folder,9);
                        let names:Vec<_>=entries.iter().map(|e|format!("{folder}{}",e.name)).collect();
                        if let Some((index,unit,value))=field{s.write_content(&names,index,unit,&value)?;}
                        for (entry,name) in entries.iter().zip(names){
                            if crate::plugins::filesystem::cancelled(){return Err(std::io::ErrorKind::Interrupted.into());}
                            let mut a=entry.attrs & 0x27;
                            for ((bit,_),value) in ATTR_BITS.into_iter().zip(flags){
                                match value {Some(true)=>a|=bit,Some(false)=>a&=!bit,None=>{}}
                            }
                            s.attributes(&name,flags.iter().any(Option::is_some).then_some(a),time)?;
                        }
                        Ok(crate::plugins::filesystem::Execution::Refresh)
                    });
                    false
                }
            } else {action.is_none()&&!escape}
        }
        Dialog::WfxBusy(cancel) => {
            let (action, escape) = modal(ctx, "wfx-progress", "WFX operation", &pal, 360.0, |ui| {
                ui.spinner();
                ui.label(if cancel.load(Ordering::Relaxed) { "Waiting for the plugin to cancel..." } else { "Waiting for the plugin..." });
                buttons(ui, &["Cancel"], None)
            });
            if escape || action == Some(0) { cancel.store(true, Ordering::Relaxed); }
            true
        }
        Dialog::WfxRequest { request, first, resume } => {
            let title = if request.title.is_empty() { "WFX plugin" } else { &request.title };
            let width = (ctx.content_rect().width() - 48.0).clamp(180.0, 460.0);
            let (action, escape) = modal(ctx, "wfx-request", title, &pal, width, |ui| {
                let password = matches!(request.kind, 2 | 5);
                ui.label(if password && request.message.is_empty() { "Password:" } else { &request.message });
                if request.kind < 8 {
                    let id = egui::Id::unique("wfx-request-text");
                    let field = egui::TextEdit::singleline(&mut request.text).id(id)
                        .desired_width(ui.available_width()).password(password).char_limit(request.limit);
                    let response = ui.add(field);
                    if *first { response.request_focus(); }
                    *first = false;
                }
                let labels: &[&str] = match request.kind {
                    8 => &["OK"], 9 => &["Yes", "No"], _ => &["OK", "Cancel"],
                };
                buttons(ui, labels, Some(usize::from(request.kind == 9)))
            });
            if escape || action.is_some() {
                let reply = (!escape && action == Some(0)).then(|| std::mem::take(&mut request.text));
                let _ = request.reply.send(reply);
                app.dialog = resume.take().map(|dialog| *dialog);
                false
            } else {
                true
            }
        }
        Dialog::AdminView { path, target, result } => {
            if let Some(rx) = result {
                match rx.try_recv() {
                    Ok(Ok(Some(file))) => {
                        app.show_viewer_file(std::mem::take(path), file, *target);
                        if let Some(id) = *target {
                            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
                        }
                        false
                    }
                    Ok(Ok(None)) => false,
                    Ok(Err(err)) => {
                        app.error(format!("Cannot open for viewing.\n{}\n{err}", path.display()));
                        false
                    }
                    Err(TryRecvError::Disconnected) => {
                        app.error("The file reader stopped unexpectedly.");
                        false
                    }
                    Err(TryRecvError::Empty) => {
                        let (_, esc) = modal(ctx, "dlg-reading-file", "Open for viewing", &pal, 360.0, |ui| {
                            ui.spinner();
                            ui.label("Waiting for Windows...");
                        });
                        !esc
                    }
                }
            } else {
                let request = format!("Open for viewing:\n{}", path.display());
                match admin_prompt(ctx, &pal, &request, app.icons.shield(ctx)) {
                    Some(Decision::AsAdministrator) => {
                        let (tx, rx) = mpsc::channel();
                        let owner = app.hwnd.map(|h| h.0 as isize);
                        let path = path.clone();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let opened = crate::win::admin_listing::open_file(owner, &path)
                                .and_then(|file| file.map(crate::viewer::ViewerFile::read).transpose());
                            let _ = tx.send(opened);
                            ctx.request_repaint();
                        });
                        *result = Some(rx);
                        true
                    }
                    None => true,
                    _ => false,
                }
            }
        }
        Dialog::AdminFolder { retry, result } => {
            if let Some(rx) = result {
                match rx.try_recv() {
                    Ok(listing) => {
                        app.finish_folder_retry(retry, listing);
                        false
                    }
                    Err(TryRecvError::Disconnected) => {
                        app.error("The folder reader stopped unexpectedly.");
                        false
                    }
                    Err(TryRecvError::Empty) => {
                        let (_, esc) = modal(ctx, "dlg-reading-folder", "Open folder", &pal, 360.0, |ui| {
                            ui.spinner();
                            ui.label("Waiting for Windows...");
                        });
                        !esc
                    }
                }
            } else {
                let request = format!("List folder contents:\n{}", retry.path.display());
                match admin_prompt(ctx, &pal, &request, app.icons.shield(ctx)) {
                    Some(Decision::AsAdministrator) => {
                        let (tx, rx) = mpsc::channel();
                        let owner = app.hwnd.map(|h| h.0 as isize);
                        let path = retry.path.clone();
                        let opts = app.list_opts();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::win::admin_listing::read(owner, &path, opts));
                            ctx.request_repaint();
                        });
                        *result = Some(rx);
                        true
                    }
                    None => true,
                    _ => false,
                }
            }
        }
        Dialog::FileComment(state) => state.draw(app, ctx),
        Dialog::Message { title, text, error } => {
            let (r, esc) = modal_layout(ctx, "dlg-msg", title, &pal, 440.0, |ui| {
                let color = if *error { pal.error } else { pal.text };
                scroll_above_actions(ui, &pal, "message", |ui| {
                    ui.add(egui::Label::new(RichText::new(text.as_str()).color(color)).wrap());
                });
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::CreateChecksums { dir, files, algorithm, options } => {
            use crate::checksum::Group;
            let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 480.0);
            let (choice, esc) = modal(ctx, "dlg-checksum-create", "Create checksum files", &pal, width, |ui| {
                ui.label(format!("Selected files and folders: {}", files.len()));
                ui.horizontal_wrapped(|ui| {
                    for option in Algorithm::ALL {
                        ui.radio_value(algorithm, option, format!("{} (.{})", option.label(), option.extension()));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(&mut options.group, Group::Together, "One manifest");
                    ui.radio_value(&mut options.group, Group::ByFile, "Per file");
                    ui.radio_value(&mut options.group, Group::ByDirectory, "Per directory");
                });
                let hint = if options.group == Group::ByFile { "Filename pattern such as *.*.sha256" } else { "Manifest path (optional)" };
                ui.add_enabled(options.group != Group::ByDirectory,
                    crate::text_edit::field(&mut options.output, f32::INFINITY).hint_text(hint));
                ui.checkbox(&mut options.unix, "Unix line endings and paths");
                ui.checkbox(&mut options.bom, "Write UTF-8 byte order mark");
                buttons(ui, &["Create", "Cancel"], Some(0))
            });
            match (choice, esc) {
                (Some(0), false) => {
                    let options = std::mem::take(options);
                    let typed = options.output.trim().trim_matches('"');
                    let out = if typed.is_empty() { crate::checksum::output_path(dir, files, *algorithm) } else { dir.join(typed) };
                    let (dir, files, algorithm) = (std::mem::take(dir), std::mem::take(files), *algorithm);
                    app.dialog = Some(if options.group != Group::Together {
                        FileChange::checksums(ctx, dir, files, options, algorithm, false)
                    } else { match out.symlink_metadata() {
                        Ok(_) => Dialog::Confirm {
                            title: "Replace checksum file".into(),
                            text: format!("Replace the existing checksum file at {}?", out.display()),
                            action: ConfirmAction::ReplaceChecksum { dir, files, options, algorithm },
                        },
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileChange::checksums(ctx, dir, files, options, algorithm, false),
                        Err(e) => Dialog::Message { title: "Create checksum files".into(), text: format!("{}: {e}", out.display()), error: true },
                    } });
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::ArchiveEdit(edit) => {
            let (r, esc) = modal(ctx, "dlg-archive-edit", "Edit archive member", &pal, 520.0, |ui| {
                ui.label("Save the file in the editor, then choose Update archive.");
                ui.label(edit.local.display().to_string());
                buttons(ui, &["Update archive", "Close"], Some(1))
            });
            match (r, esc) {
                (Some(0), false) => {
                    match crate::archive_edit::Stamp::read(&edit.local) {
                        Ok(stamp) if stamp != edit.local_stamp => {
                            let edit = edit.clone();
                            app.dialog = Some(FileChange::start(ctx, "Update archive", crate::operation_log::ARCHIVES, move |cancel| {
                                match crate::archive_edit::save_edit(&edit, cancel) {
                                    Ok(()) => ("Archive updated.".into(), false, false),
                                    Err(e) => (format!("{e}\nWorking file: {}", edit.local.display()), true, e.kind() == std::io::ErrorKind::Interrupted),
                                }
                            }));
                        }
                        Ok(_) => app.toast("No changes to save"),
                        Err(e) => app.error(e.to_string()),
                    }
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::ChecksumVerification(state) => {
            let pending = state.result.is_none();
            let keep = checksum_dialog(ctx, &pal, state);
            if pending {
                let result = match &state.result {
                    Some(Ok(report)) => Some((report.ok, report.ok + report.errors(), report.errors(), false)),
                    Some(Err(_)) => Some((0, 1, 1, false)),
                    None if !keep => Some((0, 0, 0, true)),
                    None => None,
                };
                if let Some((completed, total, errors, cancelled)) = result {
                    app.log_summary(crate::operation_log::ARCHIVES, crate::operation_log::Summary {
                        title: "Verify checksums", completed: completed as u64, total: total as u64, bytes: 0, errors, cancelled,
                    });
                }
            }
            keep
        }
        Dialog::SystemInformation(state) => state.draw(ctx, &pal),
        Dialog::Print(state) => state.draw(ctx, &pal, app.hwnd),
        Dialog::PrintFiles(paths) => {
            let (action, escape) = modal(ctx, "print-file-contents", "Print file contents", &pal, 510.0, |ui| {
                ui.label("Use the registered Windows print action for these files.");
                for path in paths.iter().take(6) { ui.label(path.display().to_string()); }
                if paths.len() > 6 { ui.label(format!("{} more file(s)", paths.len() - 6)); }
                buttons(ui, &["Print", "Cancel"], Some(1))
            });
            if action == Some(0) && !escape {
                let paths = std::mem::take(paths);
                app.dialog = Some(FileChange::start(ctx, "Print file contents", 0, move |cancel| {
                    let mut errors = Vec::new();
                    let mut dispatched = 0;
                    for path in paths {
                        if cancel.load(Ordering::Relaxed) { break; }
                        match crate::printing::print_file(&path) {
                            Ok(()) => dispatched += 1,
                            Err(error) => errors.push(format!("{}: {error}", path.display())),
                        }
                    }
                    let mut message = format!("Sent {dispatched} file(s) to their print handlers.");
                    if !errors.is_empty() {
                        message.push('\n');
                        message.push_str(&errors.join("\n"));
                    }
                    (message, !errors.is_empty(), cancel.load(Ordering::Relaxed))
                }));
            }
            action.is_none() && !escape
        }
        Dialog::UpdateResult(result) => {
            let waiting = result.is_none();
            let (close, escape) = modal(ctx, "check-for-updates", "Check for Updates", &pal, 490.0, |ui| {
                ui.label(format!("Installed version: {}", env!("CARGO_PKG_VERSION")));
                match result {
                    None => { ui.spinner(); ui.label("Checking GitHub for a stable release…"); }
                    Some(Ok(release)) => {
                        let message = if release.newer { "A newer version is available" } else { "You have the latest stable version or newer" };
                        ui.label(format!("{message}. Latest stable version: {}", release.version));
                        ui.hyperlink_to("View release notes and download", &release.url);
                    }
                    Some(Err(error)) => {
                        ui.label("Unable to check for updates.");
                        ui.label(error.as_str());
                        ui.hyperlink_to("Open releases on GitHub", crate::update::RELEASES);
                    }
                }
                buttons(ui, &[if waiting { "Cancel" } else { "Close" }], Some(0)).is_some()
            });
            if (close || escape) && waiting && let Some(check) = app.update_check.as_mut() {
                check.cancel_notification();
            }
            !(close || escape)
        }
        Dialog::MimeFile { source, dest, encode, lines, bytes } => {
            let title = if *encode { "Encode MIME Base64" } else { "Decode MIME Base64" };
            let (action, escape) = modal(ctx, "mime-file", title, &pal, 510.0, |ui| {
                ui.label(source.file_name().unwrap_or_default().to_string_lossy());
                ui.label("Destination folder");
                ui.add(crate::text_edit::field(dest, 440.0));
                if *encode {
                    ui.horizontal(|ui| {
                        ui.label("Lines per part");
                        ui.add(crate::text_edit::field(lines, 90.0));
                        ui.label("or bytes per part");
                        ui.add(crate::text_edit::field(bytes, 110.0));
                    });
                    ui.label("Leave both fields empty to create one file.");
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            if action == Some(0) && !escape {
                let source = source.clone();
                let base = source.parent().unwrap_or(std::path::Path::new("."));
                let dest = crate::vfs::resolve_input_path(base, dest.trim());
                let encode = *encode;
                let limit = match crate::mime_file::lines_per_part(lines, bytes) {
                    Ok(limit) => limit,
                    Err(error) => { app.error(error.to_string()); return; }
                };
                app.dialog = Some(FileChange::start(ctx, title, crate::operation_log::TRANSFER, move |cancel| {
                    let result = if encode {
                        crate::mime_file::encode(&source, &dest, limit, cancel).map(|count| format!("Created {count} Base64 file(s)."))
                    } else {
                        crate::mime_file::decode(&source, &dest, cancel).map(|path| format!("Decoded {}.", path.display()))
                    };
                    match result {
                        Ok(message) => (message, false, false),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => ("Cancelled.".into(), false, true),
                        Err(error) => (error.to_string(), true, false),
                    }
                }));
            }
            action.is_none() && !escape
        }
        Dialog::SystemAssociations { extension, program, kind } => {
            let (action, escape) = modal(ctx, "system-associations", "Associate with", &pal, 440.0, |ui| {
                ui.label(format!("{kind} {extension}"));
                ui.label(format!("Default application: {program}"));
                buttons(ui, &["Open Windows Settings", "Close"], Some(1))
            });
            if action == Some(0) && !escape
                && let Err(error) = crate::win::shell_execute("open", "ms-settings:defaultapps", "", None)
            {
                app.error(error);
            }
            action.is_none() && !escape
        }
        Dialog::FileParts { source, dest, size } => {
            let title = if size.is_some() { "Split file" } else { "Combine files" };
            let (action, escape) = modal(ctx, "file-parts", title, &pal, 510.0, |ui| {
                ui.label(source.file_name().unwrap_or_default().to_string_lossy());
                ui.label("Destination folder");
                ui.add(crate::text_edit::field(dest, 440.0));
                if let Some(size) = size {
                    ui.label("Maximum part size (bytes, KiB, MiB or GiB)");
                    ui.add(crate::text_edit::field(size, 140.0));
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (action, escape) {
                (Some(0), false) => {
                    let source = source.clone();
                    let base = source.parent().unwrap_or(std::path::Path::new("."));
                    let dest = crate::vfs::resolve_input_path(base, dest.trim());
                    let size = match size.as_deref().map(crate::file_parts::part_size).transpose() {
                        Ok(size) => size,
                        Err(error) => { app.error(error.to_string()); return; }
                    };
                    app.dialog = Some(FileChange::start(ctx, title, crate::operation_log::TRANSFER, move |cancel| {
                        let result = if let Some(size) = size {
                            crate::file_parts::split(&source, &dest, size, cancel)
                                .map(|count| format!("Created {count} part(s) and a CRC manifest."))
                        } else {
                            crate::file_parts::combine(&source, &dest, cancel).map(|(path, count, verified)| {
                                let status = if verified { "Size and CRC verified." } else { "CRC manifest unavailable." };
                                format!("Combined {count} part(s) into {}. {status}", path.display())
                            })
                        };
                        match result {
                            Ok(message) => (message, false, false),
                            Err(error) => (error.to_string(), true, error.kind() == std::io::ErrorKind::Interrupted),
                        }
                    }));
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::FileChange(state) => {
            match state.result.try_recv() {
                Ok((text, error, cancelled)) => {
                    app.log_summary(state.category, crate::operation_log::Summary {
                        title: state.title, completed: u64::from(!error && !cancelled), total: 1,
                        bytes: 0, errors: usize::from(error), cancelled,
                    });
                    app.refresh_all();
                    app.dialog = Some(Dialog::Message { title: state.title.into(), text, error });
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    app.log_summary(state.category, crate::operation_log::Summary {
                        title: state.title, completed: 0, total: 1, bytes: 0, errors: 1, cancelled: false,
                    });
                    app.refresh_all();
                    app.error("The operation stopped before returning a result.");
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
            let (r, esc) = modal(ctx, "dlg-file-change", state.title, &pal, 400.0, |ui| {
                ui.spinner();
                ui.label(if state.cancel.load(Ordering::Relaxed) { "Cancelling..." } else { "Working..." });
                buttons(ui, &["Cancel"], None)
            });
            if r.is_some() || esc {
                state.cancel.store(true, Ordering::Relaxed);
            }
            true
        }
        Dialog::DeleteCheck(state) => {
            let result = match state.result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(std::io::Error::other("The check stopped before returning a result."))),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let sources = std::mem::take(&mut state.sources);
                match result {
                    Ok(false) => {
                        app.start_job(OpRequest { kind: OpKind::Delete { recycle: false }, sources, dest: None, mask: String::new() });
                    }
                    Ok(true) | Err(_) => {
                        let text = result.err().map_or_else(
                            || "The selected folders contain items hidden by the ignore list. Permanently delete everything in the selected folders?".into(),
                            |error| format!("The folders could not be checked for ignored items.\n\n{error}\n\nPermanently delete the selected folders?"),
                        );
                        app.dialog = Some(Dialog::Confirm { title: "Permanently delete".into(), text,
                            action: ConfirmAction::DeleteIncludingIgnored(sources) });
                    }
                }
                accepted = true;
                false
            } else {
                let (response, esc) = modal(ctx, "dlg-check-ignored-delete", "Permanently delete", &pal, 420.0, |ui| {
                    ui.spinner();
                    ui.label("Checking selected folders for ignored items…");
                    buttons(ui, &["Cancel"], None)
                });
                response.is_none() && !esc
            }
        }
        Dialog::Confirm { title, text, action } => {
            let can_recycle = matches!(action, ConfirmAction::Delete(_, true));
            let deleting = matches!(action, ConfirmAction::Delete(..) | ConfirmAction::DeleteIncludingIgnored(_)
                | ConfirmAction::WfxDelete { .. });
            let default = usize::from(matches!(action, ConfirmAction::ReplaceChecksum { .. } | ConfirmAction::DeleteIncludingIgnored(_)
                | ConfirmAction::RunDownloadList(_)));
            let title = if can_recycle && ctx.input(|i| i.modifiers.shift_only()) { "Permanently delete" } else { title.as_str() };
            let (r, esc) = modal_layout(ctx, "dlg-confirm", title, &pal, 420.0, |ui| {
                scroll_above_actions(ui, &pal, "confirmation", |ui| {
                    ui.add(egui::Label::new(text.as_str()).wrap());
                    if let ConfirmAction::WfxTransfer(transfer,background)=action
                        && transfer.options.background.is_none()
                        && let Some(module)=transfer.module()
                        && let Some(info)=app.wfx.info(&module)
                        && let Some(auto)=transfer.background_mode(info.background) {
                        if auto {*background=true;}
                        else {ui.checkbox(background,"Transfer in background (separate connection)");}
                    }
                    if can_recycle {
                        ui.add(egui::Label::new(RichText::new("Hold Shift when choosing Yes to bypass the recycle bin.").weak()).wrap());
                    }
                });
                if deleting {
                    delete_buttons(ui, &["Yes", "No"], default)
                } else {
                    buttons(ui, &["Yes", "No"], Some(default)).map(|choice| (choice, false))
                }
            });
            match (r, esc) {
                (Some((0, permanent)), false) => {
                    accepted = true;
                    match action {
                        ConfirmAction::RunDownloadList(requests) => app.enqueue_ftp_list(std::mem::take(requests)),
                        ConfirmAction::WfxTransfer(transfer,background) => {
                            let transfer = crate::plugins::filesystem::Transfer {
                                source: transfer.source.clone(), target: transfer.target.clone(),
                                entries: std::mem::take(&mut transfer.entries), moving: transfer.moving,
                                ignore: transfer.ignore.clone(),
                                options: std::mem::take(&mut transfer.options),
                            };
                            app.wfx_transfer(transfer,*background);
                        }
                        ConfirmAction::WfxDelete { side, module, dir, entries } => {
                            app.wfx_delete(*side, module, std::mem::take(dir), std::mem::take(entries));
                        }
                        ConfirmAction::CloseTab(side, id) => app.close_tab(*side, *id),
                        ConfirmAction::Delete(sources, recycle) => {
                            app.delete_confirmed(std::mem::take(sources), *recycle && !permanent);
                        }
                        ConfirmAction::DeleteIncludingIgnored(sources) => {
                            app.start_job(OpRequest { kind: OpKind::Delete { recycle: false },
                                sources: std::mem::take(sources), dest: None, mask: String::new() });
                        }
                        ConfirmAction::SaveSite(site) => {
                            app.cfg.sites.push((**site).clone());
                            app.save_config();
                            app.toast("Connection saved (Ctrl+F)");
                        }
                        ConfirmAction::Upload(local, conn, dir, new) => {
                            app.upload_edited(local.clone(), conn.clone(), dir.clone(), *new);
                        }
                        ConfirmAction::ReplaceChecksum { dir, files, options, algorithm } => {
                            app.dialog = Some(FileChange::checksums(ctx, std::mem::take(dir), std::mem::take(files), std::mem::take(options), *algorithm, true));
                        }
                    }
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Input { kind, prompt, text, history, init, opened } => {
            let title = match kind {
                InputKind::MkDir | InputKind::MkDirOther | InputKind::FolderOptions(..) | InputKind::TreeMkDir => "New folder",
                InputKind::NewFile { launch: true } | InputKind::EditOptions(_) => "Edit new file",
                InputKind::NewFile { launch: false } => "Create new file",
                InputKind::TreeRename => "Rename folder",
                InputKind::RenameTab(..) => "Rename/Lock tab",
                InputKind::VolumeLabel { .. } => "Volume label",
                InputKind::SelectGroup { select: true, .. } => "Select",
                InputKind::SelectGroup { select: false, .. } => "Unselect",
                InputKind::CustomFilter(_) => "Custom file filter",
                InputKind::FtpAddToList(_) => "Add to FTP download list",
                InputKind::AdministerServer(_) => "Administrative network share",
                InputKind::CreateShortcuts(..) => "Create shortcuts",
            };
            let first = *init;
            *init = false;
            let (r, esc) = modal(ctx, "dlg-input", title, &pal, 420.0, |ui| {
                ui.label(prompt.as_str());
                text_field(ui, text, "dlg-input-text", first);
                if matches!(kind, InputKind::MkDir | InputKind::MkDirOther | InputKind::FolderOptions(..)
                    | InputKind::NewFile { .. } | InputKind::EditOptions(_))
                {
                    egui::ComboBox::from_id_salt("new-item-placeholder").selected_text("Insert placeholder").show_ui(ui, |ui| {
                        for (label, placeholder) in [
                            ("Current name", "[N]"), ("Date", "[Y]-[M]-[D]"),
                            ("Time", "[h]-[m]-[s]"), ("Counter", "[C]"),
                        ] {
                            if ui.selectable_label(false, label).clicked() {
                                if !text.starts_with('<') {
                                    text.insert(0, '<');
                                }
                                text.push_str(placeholder);
                            }
                        }
                    });
                }
                if matches!(kind, InputKind::SelectGroup { .. }) && !app.cfg.search_presets.is_empty() {
                    search_filter_choices(ui, "mark-filter-presets", text, &app.cfg.search_presets);
                }
                if !history.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("History:").weak());
                        for h in history.iter().take(8) {
                            if ui.small_button(h).clicked() {
                                *text = h.clone();
                            }
                        }
                    });
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), false) => {
                    let (kind, value) = (kind.clone(), text.clone());
                    finish_input(app, ctx, kind, value, *opened);
                    accepted = true;
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Transfer { mv, sources, label, target, src_dir, init, verify, extra } => {
            let first = *init;
            *init = false;
            let title = if *mv { "Move / rename" } else { "Copy" };
            let (r, esc) = modal(ctx, "dlg-transfer", title, &pal, 520.0, |ui| {
                if let Some(targets) = &extra.selected_targets {
                    ui.label(format!("Copy to {} selected folder(s)", targets.len()));
                    ui.label("File name or mask");
                } else {
                    ui.label(label.as_str());
                }
                let id = egui::Id::unique("dlg-transfer-target");
                // Select the file name part (after the last backslash), like TC.
                let start = target.rfind('\\').map(|i| target[..=i].chars().count()).unwrap_or(0);
                focus_select_modal(ui, id, first, start, target.chars().count());
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                ui.add_space(4.0);
                ui.label(RichText::new("Wildcards rename on the fly: *.bak, new_*.*, h?.txt").weak().small());
                if sources.iter().all(|s| matches!(s, Source::Fs(_))) {
                    ui.checkbox(verify, "Verify after copying");
                    if !*mv {
                        ui.checkbox(&mut extra.copy_ntfs_permissions, "Copy NTFS permissions")
                            .on_hover_text("Keep the source owner and access rules. Inherited rules become explicit on the copy.");
                    }
                }
                let behavior = &mut extra.behavior;
                let show_options = behavior.overwrite.is_some() || behavior.skip_unreadable || behavior.overwrite_protected;
                egui::CollapsingHeader::new("Transfer options").default_open(show_options).show(ui, |ui| {
                    use crate::ops::OverwriteMode;
                    let label = ui.label("Only files of this type");
                    ui.add(crate::text_edit::field(&mut extra.filter, f32::INFINITY).hint_text("*.*"))
                        .labelled_by(label.id);
                    if !app.cfg.search_presets.is_empty() {
                        search_filter_choices(ui, "transfer-filter-presets", &mut extra.filter, &app.cfg.search_presets);
                    }
                    if extra.branch_base.is_some() {
                        ui.checkbox(&mut extra.keep_relative, "Keep relative paths");
                    }
                    ui.horizontal(|ui| {
                        let label = ui.label("Overwrite");
                        let mut mode = behavior.overwrite.unwrap_or_default();
                        egui::ComboBox::from_id_salt("transfer-overwrite").selected_text(mode.label()).show_ui(ui, |ui| {
                            for code in 0..=9 {
                                let choice = OverwriteMode::from_command(code).unwrap();
                                if ui.selectable_value(&mut mode, choice, choice.label()).clicked() {
                                    behavior.overwrite = Some(mode);
                                }
                            }
                        }).response.labelled_by(label.id);
                    });
                    ui.checkbox(&mut behavior.skip_unreadable, "Skip files that cannot be opened for reading");
                    ui.checkbox(&mut behavior.overwrite_protected, "Allow replacing protected files");
                });
                if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F2)) {
                    return Some(2);
                }
                buttons(ui, &["OK", "Cancel", "F2 Queue"], Some(0))
            });
            match (r, esc) {
                (Some(choice @ (0 | 2)), false) => {
                    let (mv, sources, target, src_dir) = (*mv, std::mem::take(sources), target.clone(), src_dir.clone());
                    extra.enqueue |= choice == 2;
                    app.start_transfer(mv, sources, &target, src_dir, *verify, std::mem::take(extra));
                    accepted = true;
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Pack { label, sources, target, src_dir, move_files, settings, init } => {
            use crate::archive::{Encryption, Format, WcxOutput};
            let first = std::mem::take(init);
            let (r, esc) = modal(ctx, "dlg-pack", "Pack files", &pal, 520.0, |ui| {
                ui.label(label.as_str());
                let id = egui::Id::unique("dlg-pack-target");
                // Select the archive name without ".zip".
                let n = target.chars().count();
                let start = target.rfind('\\').map(|i| target[..=i].chars().count()).unwrap_or(0);
                let packers = &app.zips.packers;
                let end = n - archive_suffix(target, packers).chars().count();
                focus_select_modal(ui, id, first, start, end);
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                // Format choice rewrites the extension (like TC's packer radio buttons).
                ui.horizontal_wrapped(|ui| {
                    ui.label("Packer:");
                    let (resolved, _) = pack_target(target);
                    let name = resolved.to_string_lossy();
                    let suffix = archive_suffix(&name, packers);
                    let current = suffix.trim_start_matches('.');
                    for ext in PACK_FORMATS.map(|ext| ext.trim_start_matches('.')).into_iter().chain(packers.extensions()) {
                        if ui.radio(current.eq_ignore_ascii_case(ext), ext.to_uppercase()).clicked() {
                            let stem_len = name.len() - suffix.len();
                            *target = name[..stem_len].to_string();
                            target.push('.');
                            target.push_str(ext);
                        }
                    }
                });
                let (resolved, external_prefix) = pack_target(target);
                let path = resolved.as_path();
                if packers.has_registered_packer(path) {
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut settings.wcx_output, WcxOutput::Archive, "Archive");
                        ui.selectable_value(&mut settings.wcx_output, WcxOutput::Volumes, "Save WCX volumes in a new folder");
                        ui.selectable_value(&mut settings.wcx_output, WcxOutput::Media, "Volumes on different media");
                        ui.selectable_value(&mut settings.wcx_output, WcxOutput::Sfx, "Self-extracting (.exe)");
                    });
                } else {
                    settings.wcx_output = WcxOutput::Archive;
                }
                let format = if settings.wcx_output != WcxOutput::Archive || packers.handles(path) { Format::Wcx }
                    else { crate::archive::format_of(&resolved.to_string_lossy()).unwrap_or(Format::Zip) };
                match format {
                    Format::Zip | Format::SevenZ => {
                        if let Some(external) = external_prefix { settings.external = external; }
                        ui.add_enabled(external_prefix.is_none(), egui::Checkbox::new(&mut settings.external, "Use external 7-Zip"));
                    }
                    Format::Rar | Format::Legacy(_) => settings.external = true,
                    _ => settings.external = false,
                }
                if matches!(format, Format::Zip | Format::SevenZ)
                    || !settings.external && !matches!(format, Format::Wcx | Format::Tar(crate::archive::Compression::None)) {
                    ui.horizontal(|ui| {
                        ui.label("Compression level");
                        if format == Format::Tar(crate::archive::Compression::Zstd) {
                            let mut compress = settings.level != 0;
                            if ui.checkbox(&mut compress, "Fast compression").changed() { settings.level = if compress { 1 } else { 0 }; }
                        } else {
                            ui.add(egui::DragValue::new(&mut settings.level).range(0..=9));
                        }
                    });
                }
                if format == Format::SevenZ && settings.level > 0 && !settings.external {
                    use crate::archive::Method;
                    ui.horizontal(|ui| {
                        for (method, name) in [(Method::Lzma2, "LZMA2"), (Method::Lzma, "LZMA"), (Method::Ppmd, "PPMd"), (Method::Bzip2, "BZip2")] {
                            ui.selectable_value(&mut settings.method, method, name);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Solid block size");
                        egui::ComboBox::from_id_salt("pack-solid")
                            .selected_text(settings.solid_mib.map_or("Off".into(), |size| format!("{size} MiB")))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut settings.solid_mib, None, "Off");
                                for size in [1, 4, 16, 64, 256, 1024, 4096] {
                                    ui.selectable_value(&mut settings.solid_mib, Some(size), format!("{size} MiB"));
                                }
                            });
                    });
                    ui.horizontal_wrapped(|ui| {
                        if !matches!(settings.method, Method::Lzma | Method::Lzma2) { return; }
                        ui.label("Dictionary");
                        egui::ComboBox::from_id_salt("pack-dictionary")
                            .selected_text(settings.dictionary_mib.map_or("Automatic".into(), |size| format!("{size} MiB")))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut settings.dictionary_mib, None, "Automatic");
                                for size in [1, 2, 4, 8, 16, 32, 64] {
                                    ui.selectable_value(&mut settings.dictionary_mib, Some(size), format!("{size} MiB"));
                                }
                            });
                        ui.label("Word size");
                        egui::ComboBox::from_id_salt("pack-word")
                            .selected_text(settings.word_size.map_or("Automatic".into(), |n| n.to_string()))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut settings.word_size, None, "Automatic");
                                for n in [8, 16, 32, 64, 128, 256, 273] {
                                    ui.selectable_value(&mut settings.word_size, Some(n), n.to_string());
                                }
                            });
                        if settings.method != Method::Lzma2 { return; }
                        ui.label("Threads");
                        ui.add(egui::DragValue::new(&mut settings.threads).range(1..=8));
                    });
                }
                if matches!(format, Format::Zip | Format::SevenZ | Format::Rar) {
                    if format != Format::Zip && matches!(settings.encryption, Encryption::Aes128 | Encryption::Aes192) {
                        settings.encryption = Encryption::Aes256;
                    }
                    ui.horizontal(|ui| {
                        ui.label("Encryption");
                        egui::ComboBox::from_id_salt("pack-encryption")
                            .selected_text(settings.encryption.label())
                            .show_ui(ui, |ui| {
                                for mode in [Encryption::None, Encryption::Aes128, Encryption::Aes192, Encryption::Aes256] {
                                    if format == Format::Zip || matches!(mode, Encryption::None | Encryption::Aes256) {
                                        ui.selectable_value(&mut settings.encryption, mode, mode.label());
                                    }
                                }
                            });
                    });
                    if settings.encryption != Encryption::None {
                        ui.label("Password");
                        ui.add(crate::text_edit::field(&mut settings.password.0, f32::INFINITY).password());
                        if matches!(format, Format::SevenZ | Format::Rar) {
                            ui.checkbox(&mut settings.encrypt_headers, "Encrypt file names");
                        }
                    }
                } else {
                    settings.encryption = Encryption::None;
                }
                if settings.encryption == Encryption::None {
                    settings.password = Default::default();
                }
                if format == Format::Wcx {
                    settings.newest_date = false;
                    ui.checkbox(&mut settings.plugin_encrypt,"Request encryption from the plugin");
                    ui.checkbox(move_files,"Move to archive (delete originals after verification)");
                    let help = match settings.wcx_output {
                        WcxOutput::Archive => "The plugin controls compression and password prompts.",
                        WcxOutput::Volumes => "Set the volume size in the packer. All volumes are saved in a folder named after the archive.",
                        WcxOutput::Media => "Set the volume size in the packer. Choose a folder for each volume after verification.",
                        WcxOutput::Sfx => "The selected plugin must support SFX. Choose a new name for the executable.",
                    };
                    ui.label(RichText::new(help).weak().small());
                    if settings.wcx_output == WcxOutput::Sfx {
                        let output = WcxOutput::Sfx.destination(path);
                        if let Some(name) = output.file_name() {
                            ui.label(format!("Output: {}", name.to_string_lossy()));
                        }
                    }
                } else if settings.external {
                    ui.checkbox(&mut settings.newest_date, "Set archive date to newest file date");
                    ui.checkbox(move_files, "Move to archive (delete originals after verification)");
                    ui.label(RichText::new("Program paths are configured in Options > Archive tools.").weak().small());
                } else {
                    ui.checkbox(&mut settings.newest_date, "Set archive date to newest file date");
                    ui.checkbox(move_files, "Move to archive (delete originals)");
                    ui.label(RichText::new("Existing ZIP archives are updated. 7z and TAR archives are created new.").weak().small());
                }
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), false) if settings.encryption != Encryption::None && settings.password.0.is_empty() => {
                    app.toast("Enter a password for the encrypted archive.");
                    true
                }
                (Some(0), false) => {
                    let (archive, _) = pack_target(target);
                    if archive.file_name().is_none() {
                        app.error("No archive name specified.");
                        return;
                    }
                    let req = OpRequest {
                        kind: OpKind::Pack { archive: src_dir.join(archive), move_files: *move_files, settings: std::mem::take(settings) },
                        sources: std::mem::take(sources),
                        dest: None,
                        mask: "*.*".into(),
                    };
                    app.start_job(req);
                    accepted = true;
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::ArchivePassword { side, path, inner, password, error, init, cancel, result } => {
            if let Some(outcome) = result.as_ref().and_then(|rx| match rx.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(TryRecvError::Disconnected) => Some(Err(std::io::Error::other("Password check stopped."))),
                Err(TryRecvError::Empty) => None,
            }) {
                *result = None;
                match outcome {
                    Ok(()) => {
                        app.zips.forget(path);
                        app.go(*side, crate::vfs::Location::Archive { archive: path.clone(), inner: inner.clone() }, None);
                        return;
                    }
                    Err(reason) => {
                        *error = Some(reason.to_string());
                        *init = true;
                    }
                }
            }
            let first = std::mem::take(init);
            let (choice, escape) = modal(ctx, "dlg-archive-password", "Unlock archive", &pal, 460.0, |ui| {
                ui.label(path.display().to_string());
                if let Some(reason) = error {
                    ui.colored_label(ui.visuals().error_fg_color, reason.as_str());
                }
                if result.is_some() {
                    ui.label("Checking password…");
                    return buttons(ui, &["Cancel"], Some(0)).map(|_| 1);
                }
                let id = egui::Id::unique("dlg-archive-password-input");
                focus_select_modal(ui, id, first, 0, password.0.chars().count());
                ui.add(crate::text_edit::field(&mut password.0, f32::INFINITY).id(id).password());
                buttons(ui, &["Unlock", "Cancel"], Some(0))
            });
            if escape || choice == Some(1) {
                cancel.store(true, Ordering::Relaxed);
                false
            } else {
                if choice == Some(0) && !password.0.is_empty() {
                    let secret = std::mem::take(password);
                    let path = path.clone();
                    let cancel = cancel.clone();
                    let ctx = ctx.clone();
                    let (tx, rx) = mpsc::channel();
                    *error = None;
                    *result = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::archive::unlock(&path, secret, &cancel));
                        ctx.request_repaint();
                    });
                }
                true
            }
        }
        Dialog::ArchiveEncoding { archive, code_page } => {
            let (action, escape) = modal(ctx, "archive-encoding", "ZIP file name encoding", &pal, 420.0, |ui| {
                ui.label(archive.file_name().unwrap_or_default().to_string_lossy());
                zip_code_page(ui, code_page);
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            if !escape && action == Some(0) {
                app.zips.packers.set_name_encoding(archive, *code_page);
                app.zips.forget(archive);
                for side in [Side::Left, Side::Right] {
                    if matches!(&app.tab(side).loc, crate::vfs::Location::Archive { archive: current, .. } if current == archive) {
                        app.go(side, crate::vfs::Location::Archive { archive: archive.clone(), inner: String::new() }, None);
                    }
                }
            }
            action.is_none() && !escape
        }
        Dialog::Unpack { archives, target, mask, paths, overwrite, separate, code_page, init } => {
            let first = std::mem::take(init);
            let what = if archives.len() == 1 {
                archives[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                format!("{} archives", archives.len())
            };
            let (r, esc) = modal(ctx, "dlg-unpack", "Unpack files", &pal, 520.0, |ui| {
                ui.label(format!("Unpack {what} to:"));
                let id = egui::Id::unique("dlg-unpack-target");
                focus_select_modal(ui, id, first, 0, target.chars().count());
                ui.add(crate::text_edit::field(target, f32::INFINITY).id(id));
                ui.label("Files to unpack");
                ui.add(crate::text_edit::field(mask, f32::INFINITY).id(egui::Id::unique("dlg-unpack-mask")));
                if archives.iter().any(|a| crate::archive::format_of(&a.to_string_lossy()).unwrap_or(crate::archive::Format::Zip) == crate::archive::Format::Zip) {
                    zip_code_page(ui, code_page);
                }
                ui.checkbox(paths, "Unpack path names if stored with files");
                ui.checkbox(overwrite, "Overwrite existing files");
                ui.checkbox(separate, "Unpack each archive to a separate subdirectory (name of the archive)");
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), false) => {
                    let (a, t, s) = (std::mem::take(archives), target.clone(), *separate);
                    app.start_unpack(a, &t, std::mem::take(mask), s, *paths, *overwrite, *code_page);
                    accepted = true;
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::RemotePermissions(state) => state.draw(app, ctx, &pal),
        Dialog::RemoteProperties(state) => state.draw(ctx, &pal),
        Dialog::Attributes(st) => {
            let (r, esc) = modal(ctx, "dlg-attr", "Change attributes", &pal, 400.0, |ui| {
                ui.label(format!("{} item(s)", st.paths.len()));
                ui.add_space(4.0);
                if app.cfg.plugins.iter().any(|p|p.enabled && p.kind==crate::plugins::Kind::Content) {
                    let caption=st.field.and_then(|i|st.fields.as_ref()?.get(i)).map(|(p,f)|format!("{} · {}",p.name(),f.name)).unwrap_or_else(||"File attributes".into());
                    ui.menu_button(caption,|ui|{
                        ui.selectable_value(&mut st.field,None,"File attributes");
                        let list = st.fields.get_or_insert_with(|| AttrState::plugin_fields(&app.cfg.plugins));
                        for (i,(p,f)) in list.iter().enumerate() {
                            if ui.selectable_value(&mut st.field,Some(i),format!("{} · {}",p.name(),f.name)).changed(){
                                st.value.clear(); st.unit=0; ui.close();
                            }
                        }
                        if list.is_empty(){ui.label("No editable plugin fields.");}
                    });
                    match profile_control(ui, &app.cfg.tool_profiles, "AttrProfile:", &mut st.profile_name) {
                        Some(ProfileAction::Load(section)) => {
                            if let Err(error) = st.load_profile(&app.cfg.tool_profiles, &section, &app.cfg.plugins) { app.toast(error); }
                        }
                        Some(ProfileAction::Save(section)) => match st.save_profile(&mut app.cfg.tool_profiles, &section) {
                            Ok(()) => app.save_config(),
                            Err(error) => app.toast(error),
                        },
                        None => {}
                    }
                    if let Some((p,f))=st.field.and_then(|i|st.fields.as_ref()?.get(i)) {
                        if !f.units.is_empty() {
                            egui::ComboBox::from_id_salt("unit").show_index(ui,&mut st.unit,f.units.len(),|i|&f.units[i]);
                        }
                        ui.label("New value for the selected items");
                        ui.add(crate::text_edit::field(&mut st.value,ui.available_width()));
                        if f.flags&16!=0 && ui.button("Edit value…").clicked()
                            && let Err(e)=crate::plugins::content::Reader::open(p).and_then(|reader|reader.edit(app.hwnd.unwrap_or_default(),f,st.unit as i32,&mut st.value)) {
                            app.toast(e.to_string());
                        }
                        return buttons(ui,&["OK","Cancel"],Some(0));
                    }
                }
                for (i, (_, name)) in ATTR_BITS.iter().enumerate() {
                    let mut on = st.flags[i].unwrap_or(false);
                    let label = if st.flags[i].is_none() { format!("{name} (mixed - unchanged)") } else { name.to_string() };
                    if ui.checkbox(&mut on, label).changed() {
                        st.flags[i] = Some(on);
                    }
                }
                ui.add_space(4.0);
                ui.checkbox(&mut st.set_time, "Change date/time (YYYY-MM-DD HH:MM:SS):");
                ui.add_enabled(st.set_time, crate::text_edit::field(&mut st.time, 200.0));
                ui.checkbox(&mut st.recursive, "Process subdirectory contents");
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            match (r, esc) {
                (Some(0), _) => {
                    match st.clone().start(ctx) {
                        Ok(dialog) => app.dialog = Some(dialog),
                        Err(error) => app.error(error),
                    }
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Occupied { what, result } => {
            let (r, esc) = modal(ctx, "dlg-occupied", "Occupied space", &pal, 420.0, |ui| {
                ui.label(what.as_str());
                ui.add_space(6.0);
                match result {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Calculating...");
                        });
                    }
                    Some(space) => {
                        if space.incomplete {
                            ui.colored_label(pal.error, "Incomplete result. Some items could not be read or were skipped.");
                        }
                        egui::Grid::new("occ").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                            ui.label("Total size:");
                            ui.label(format!("{} bytes ({})", format::thousands(space.bytes), format::human(space.bytes)));
                            ui.end_row();
                            for (label, size) in [("On source:", space.source), ("On target:", space.target)] {
                                ui.label(label);
                                ui.label(size.map_or_else(|| "Unavailable".into(), |n| format!("{} bytes", format::thousands(n))));
                                ui.end_row();
                            }
                            ui.label("Files:");
                            ui.label(format::thousands(space.files));
                            ui.end_row();
                            ui.label("Directories:");
                            ui.label(format::thousands(space.dirs));
                            ui.end_row();
                        });
                    }
                }
                let action = if result.is_some() { "OK" } else { "Cancel" };
                buttons(ui, &[action], Some(0)).is_some()
            });
            if r || esc {
                app.size_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                false
            } else {
                true
            }
        }
        Dialog::Hotlist { entries, sel, reveal } => {
            let current = app.atab().loc.fs_path().map(|p| HotlistEntry::path(app.atab().loc.caption(), p.to_string_lossy()));
            let width = (ctx.content_rect().width() - 48.0).clamp(0.0, 640.0);
            let (r, esc) = modal_layout(ctx, "dlg-hotlist", "Directory hotlist", &pal, width,
                |ui| hotlist_editor(ui, &pal, entries, sel, reveal, current, &app.cfg.hotlist));
            match (r, esc) {
                (Some(0), _) => {
                    app.cfg.hotlist = std::mem::take(entries);
                    app.save_config();
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Shortcuts(editor) => {
            let (r, esc) = modal(ctx, "dlg-shortcuts", "Keyboard shortcuts", &pal, 590.0, |ui| editor.draw(ui, &pal));
            match (r, esc) {
                (Some(0), false) => {
                    app.cfg.shortcuts = std::mem::take(&mut editor.pending);
                    app.save_config();
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::StartMenu(editor) => {
            let width = (ctx.content_rect().width() - 40.0).clamp(280.0, 760.0);
            let (action, escape) = modal_layout(ctx, "dlg-start-menu", "Change Start Menu", &pal, width,
                |ui| editor.draw(ui, &pal, &app.cfg.file));
            match (action, escape) {
                (Some(0), false) => match editor.save(&app.user_command_file(), &app.cfg.shortcuts) {
                    Ok(menu) => { app.set_start_menu(menu); false }
                    Err(error) => { editor.error = error.to_string(); true }
                },
                (Some(2), false) => {
                    if let Err(error) = app.edit_user_commands() { editor.error = error; }
                    true
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Plugins(editor) => {
            let width = (ctx.content_rect().width() - 40.0).clamp(236.0, 744.0);
            let package_prompt = editor.has_installation_prompt();
            let title = if package_prompt { "Install plugin package" } else { "Plugins" };
            let mut browse = None;
            let (r, esc) = modal_layout(ctx, "dlg-plugins", title, &pal, width, |ui| {
                if package_prompt {
                    browse = editor.draw_package(ui, &pal, &app.cfg.file);
                    return None;
                }
                let height = (ui.available_height() - action_footer_height(ui)).max(0.0);
                scroll_panel(ui, &pal, "plugin-settings", height, |ui| {
                    editor.draw(ui, &pal, &app.ignored, &app.wfx, &app.cfg.file);
                });
                buttons(ui, &["OK", "Cancel"], Some(0))
            });
            if let Some((side, archive)) = browse {
                app.go(side, crate::vfs::Location::Archive { archive, inner: String::new() }, None);
                false
            } else if package_prompt {
                if esc { editor.cancel_installation(); }
                true
            } else {
                match (r, esc) {
                    (Some(0), false) => {
                        let already_saved = match editor.save_package_changes(&app.cfg) {
                            Ok(saved) => saved,
                            Err(error) => {
                                editor.show_save_error(error);
                                app.dialog = Some(dialog);
                                return;
                            }
                        };
                        let filesystem_plugins = |plugins: &[crate::plugins::Plugin]| plugins.iter()
                            .filter(|plugin| plugin.kind == crate::plugins::Kind::FileSystem && plugin.enabled)
                            .map(|plugin| plugin.path.clone()).collect::<Vec<_>>();
                        let refresh_network = filesystem_plugins(&app.cfg.plugins) != filesystem_plugins(&editor.pending);
                        app.cfg.plugins = std::mem::take(&mut editor.pending);
                        app.thumbs.set_plugins(&app.cfg.plugins, &app.cfg.file);
                        app.zips.set_packers(crate::plugins::packer::Packers::new(&app.cfg.plugins, &app.cfg.file)
                            .with_external_reader(app.cfg.external_packers.reader_override()));
                        crate::associations::refresh_presets(&mut app.cfg.associations, &app.cfg.search_presets, &app.cfg.plugins);
                        crate::file_colors::refresh(&mut app.cfg.file_colors, &app.cfg.search_presets, &app.cfg.plugins);
                        app.rule_cache = Default::default();
                        app.preview = None;
                        app.panel_preview.reset();
                        for viewer in &mut app.viewers {
                            viewer.set_plugins(&app.cfg.plugins, &app.cfg.file);
                        }
                        app.content_cache = Default::default();
                        if let Some(search) = &app.search {
                            search.replace_plugins(app.cfg.plugins.clone());
                        }
                        if refresh_network { app.refresh_network_plugins(); }
                        if !already_saved { app.save_config(); }
                        false
                    }
                    (Some(_), _) | (_, true) => false,
                    _ => true,
                }
            }
        }
        Dialog::CustomColumns(editor) => {
            let picking = editor.is_picking();
            let width = (ctx.content_rect().width() - 40.0).clamp(236.0, 756.0);
            let title = if picking { "Choose a file property" } else { "Custom columns" };
            let (r, esc) = modal_layout(ctx, "dlg-custom-columns", title, &pal, width, |ui| {
                let tab = app.panels[app.active.index()].tab();
                editor.draw(ui, &pal, &app.cfg.plugins, tab, &mut app.content_cache)
            });
            match (r, esc) {
                (_, true) if picking => {
                    editor.close_picker();
                    true
                }
                (Some(0), false) => {
                    let remap = |view| {
                        if let crate::config::ViewMode::Custom(index) = view {
                            editor.original.iter().position(|old| *old == Some(index))
                                .map_or(crate::config::ViewMode::Full, crate::config::ViewMode::Custom)
                        } else { view }
                    };
                    for panel in &mut app.panels {
                        for tab in &mut panel.tabs {
                            tab.view = remap(tab.view);
                            if let Some(baseline) = &mut tab.mode.baseline { baseline.view = remap(baseline.view); }
                        }
                    }
                    for mode in &mut app.cfg.view_modes.profiles { mode.view = remap(mode.view); }
                    app.cfg.column_sets = std::mem::take(&mut editor.sets);
                    app.save_config();
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::ViewModes(editor) => {
            let (r, esc) = modal_layout(ctx, "dlg-view-modes", "View Modes", &pal, 670.0, |ui| editor.ui(ui, &app.cfg.column_sets));
            match (r, esc) {
                (Some(0), false) => {
                    app.replace_view_modes(std::mem::take(&mut editor.settings));
                    false
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::Options { config, font_error, page } => {
            let title = if *page == OptionsPage::MainMenu { "Change Main Menu" } else { "Options" };
            let width = (ctx.content_rect().width() - 36.0).clamp(0.0, OPTIONS_WIDTH);
            let (r, esc) = modal_layout(ctx, "dlg-options", title, &pal, width, |ui| options_ui(ui, &pal, config, font_error, page));
            match (r, esc) {
                (Some(2), false) => {
                    config.directory_history = app.snapshot_directory_history(&config.history_settings);
                    app.cfg.directory_history.clone_from(&config.directory_history);
                    match app.cfg.save() {
                        Ok(()) => app.toast("Directory history saved."),
                        Err(error) => *font_error = Some(error.to_string()),
                    }
                    true
                }
                (Some(3), false) => {
                    config.directory_history = Default::default();
                    app.cfg.directory_history = Default::default();
                    match app.cfg.save() {
                        Ok(()) => app.toast("Saved directory history deleted."),
                        Err(error) => *font_error = Some(error.to_string()),
                    }
                    true
                }
                (Some(action @ (4 | 5)), false) => {
                    let clear = action == 5;
                    let folders = if clear { Vec::new() } else { app.snapshot_frequent_folders(config.history_settings.frequent_stored) };
                    let mut saved = app.cfg.clone();
                    saved.frequent_folders = folders;
                    match saved.save() {
                        Ok(()) => {
                            if clear { app.clear_frequent_folders(); }
                            app.cfg.frequent_folders.clone_from(&saved.frequent_folders);
                            config.frequent_folders = saved.frequent_folders;
                            *font_error = None;
                            app.toast(if clear { "Frequently used folders cleared." } else { "Frequently used folders saved." });
                        }
                        Err(error) => *font_error = Some(error.to_string()),
                    }
                    true
                }
                (Some(6), false) => {
                    app.thumbs.clear();
                    app.toast("Thumbnail memory cache cleared.");
                    true
                }
                (Some(7), false) => {
                    if app.thumbs.clear_disk() {
                        app.toast("Clearing the thumbnail disk cache…");
                    } else {
                        app.toast("Save a thumbnail cache folder first.");
                    }
                    true
                }
                (Some(0), false) if *page == OptionsPage::MainMenu => {
                    match crate::main_menu_file::Layout::from_setting(&config.main_menu_file, &config.file)
                        .and_then(|menu| config.save().map(|()| menu)) {
                        Ok(menu) => {
                            app.custom_menu = menu;
                            app.cfg.main_menu_file.clone_from(&config.main_menu_file);
                            false
                        }
                        Err(error) => { *font_error = Some(format!("Could not change the main menu: {error}")); true }
                    }
                }
                (Some(0), false) => {
                    let new = (**config).clone();
                    let menu = if new.main_menu_file != app.cfg.main_menu_file {
                        crate::main_menu_file::Layout::from_setting(&new.main_menu_file, &new.file).map(Some)
                    } else { Ok(None) };
                    if let Err(error) = &menu {
                        *font_error = Some(format!("Cannot load the main menu: {error}"));
                        true
                    } else if (new.font_family != app.cfg.font_family || new.history_settings.font != app.cfg.history_settings.font
                        || new.lister_fonts != app.cfg.lister_fonts)
                        && let Err(family) = fonts::set_ui_family(ctx, &new.font_family, &new.history_settings.font, &new.lister_fonts)
                    {
                        *font_error = Some(format!("Could not load {family}. Select another font family."));
                        true
                    } else {
                        if let Ok(Some(layout)) = menu { app.custom_menu = layout; }
                        let size_changed = new.font_size != app.cfg.font_size;
                        let list_changed = new.show_hidden != app.cfg.show_hidden || new.show_system != app.cfg.show_system;
                        let ignore_changed = new.ignore_enabled != app.cfg.ignore_enabled || new.ignore_text != app.cfg.ignore_text;
                        let tree_changed = new.separate_tree != app.cfg.separate_tree;
                        let refresh_changed = new.refresh != app.cfg.refresh;
                        let directory_sort_changed = new.directory_sort != app.cfg.directory_sort;
                        if new.external_packers.seven_zip != app.cfg.external_packers.seven_zip {
                            let reader = new.external_packers.reader_override();
                            app.zips.set_packers(crate::plugins::packer::Packers::new(&new.plugins, &new.file)
                                .with_external_reader(reader.clone()));
                            if let Some(search) = &app.search { search.set_external_archive_reader(reader); }
                        }
                        app.cfg = new;
                        app.thumbs.configure(&app.cfg.thumbnails, &app.cfg.file);
                        if directory_sort_changed {
                            for tab in app.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
                                tab.directory_sort = app.cfg.directory_sort;
                                tab.resort();
                            }
                        }
                        if refresh_changed {
                            app.update_watches();
                        }
                        if tree_changed {
                            app.set_separate_tree(app.cfg.separate_tree);
                        }
                        if size_changed {
                            crate::app::setup_font_style(ctx, app.cfg.font_size);
                        }
                        app.reapply_theme();
                        if ignore_changed {
                            app.update_ignore_list();
                        } else if list_changed {
                            app.refresh_visibility();
                        }
                        app.save_config();
                        false
                    }
                }
                (Some(_), _) | (_, true) => false,
                _ => true,
            }
        }
        Dialog::MultiRename(tool) => {
            let (r, esc) = modal(ctx, "dlg-mrt", "Multi-Rename Tool", &pal, 820.0, |ui| {
                tool.ui(ui, &pal, &mut app.rename_undo, &app.cfg.plugins, &mut app.content_cache, &mut app.cfg.tool_profiles)
            });
            match r {
                crate::rename::RenameResult::Done { message, changed } => {
                    let moved: std::collections::HashMap<_, _> = tool.take_moved_paths().into_iter().collect();
                    if !moved.is_empty() {
                        for tab in app.panels.iter_mut().flat_map(|panel| &mut panel.tabs) {
                            if let crate::vfs::Location::Results { items, origin: None, .. } = &mut tab.loc
                                && items.iter().any(|path| moved.contains_key(path))
                            {
                                for path in std::sync::Arc::make_mut(items) {
                                    if let Some(target) = moved.get(path) { path.clone_from(target); }
                                }
                                tab.history[tab.hist_pos] = tab.loc.clone();
                            }
                        }
                    }
                    app.refresh_all();
                    app.toast(message);
                    app.log_summary(crate::operation_log::TRANSFER, crate::operation_log::Summary {
                        title: "Multi-rename", completed: changed as u64, total: changed as u64, bytes: 0, errors: 0, cancelled: false,
                    });
                    tool.keep_after_run()
                }
                crate::rename::RenameResult::Error(msg) => {
                    app.refresh_all();
                    app.error(msg);
                    app.log_summary(crate::operation_log::TRANSFER, crate::operation_log::Summary {
                        title: "Multi-rename", completed: 0, total: 0, bytes: 0, errors: 1, cancelled: false,
                    });
                    false
                }
                crate::rename::RenameResult::Close => false,
                crate::rename::RenameResult::EditNames(path) => {
                    let editor = app.cfg.editor.trim();
                    let editor = if editor.is_empty() || editor.eq_ignore_ascii_case("none") { "notepad.exe" } else { editor };
                    if let Err(error) = crate::associations::launch(editor, &path) {
                        tool.report_list_error(format!("Could not open the name list: {error}"));
                    }
                    true
                }
                crate::rename::RenameResult::Open => !esc,
            }
        }
        Dialog::Compare(compare) => !compare.show(ctx, &pal),
        Dialog::Sync(tool) => {
            let (r, esc) = modal(ctx, "dlg-sync", "Synchronize directories", &pal, 940.0, |ui| tool.ui(ui, &pal, &mut app.cfg.tool_profiles));
            match r {
                crate::sync::SyncResult::Start(pairs) => {
                    app.start_job(OpRequest { kind: OpKind::CopyPairs(pairs), sources: Vec::new(), dest: None, mask: String::new() });
                    false
                }
                crate::sync::SyncResult::Close => false,
                crate::sync::SyncResult::Open => !esc,
            }
        }
        Dialog::Tree(tree) => {
            if let Some(printing) = &mut tree.printing {
                if !printing.draw(ctx, &pal, app.hwnd) { tree.printing = None; }
                true
            } else {
                let (r, esc) = modal(ctx, "dlg-tree", "Change directory (tree)", &pal, 460.0, |ui| tree.ui(ui, &pal, &mut app.icons));
                match r {
                    crate::tree::TreeResult::Go(p) => {
                        let side = app.active;
                        app.go(side, crate::vfs::Location::fs(p), None);
                        false
                    }
                    crate::tree::TreeResult::Close => false,
                    crate::tree::TreeResult::Print(document) => {
                        tree.printing = Some(Box::new(crate::printing::State::text(document)));
                        ctx.request_repaint();
                        true
                    }
                    crate::tree::TreeResult::Open => !esc,
                }
            }
        }
        Dialog::About => {
            let (r, esc) = modal(ctx, "dlg-about", "About MCommander", &pal, 460.0, |ui| {
                ui.label(RichText::new(format!("MCommander {}", env!("CARGO_PKG_VERSION"))).size(20.0).strong());
                ui.label("A dual-pane file manager for Windows, written in Rust.");
                ui.add_space(8.0);
                ui.label("Inspired by Total Commander (c) Christian Ghisler. MCommander is an independent, clean-room reimplementation and is not affiliated with or endorsed by Ghisler Software.");
                ui.add_space(8.0);
                ui.label(format!("Settings: {}", app.cfg.file.display()));
                ui.hyperlink_to("github.com/Mad-Mange/MCommander", "https://github.com/Mad-Mange/MCommander");
                ui.label(RichText::new("MIT License. Built with egui/eframe and the windows crate.").weak());
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::CommandBrowser { filter, focus } => {
            let (action, escape) = modal_layout(ctx, "command-browser", "Internal commands", &pal, 660.0, |ui| {
                let pick = crate::bar_ui::command_picker(ui, &pal, "browser-command-picker", filter, focus, 300.0);
                let close = buttons(ui, &["Close"], None).is_some();
                (pick, close)
            });
            if let Some(name) = action.0 {
                app.cmdline = name.into();
                app.focus_command_line(ctx);
            }
            !escape && !action.1 && action.0.is_none()
        }
        Dialog::Help { topic, return_to } => {
            let (close, escape) = modal_layout(ctx, "help-index", "MCommander Help", &pal, 630.0, |ui| {
                ui.columns(2, |columns| {
                    for (i, (name, _)) in HELP_TOPICS.iter().enumerate() {
                        columns[0].selectable_value(topic, i, *name);
                    }
                    let (name, text) = HELP_TOPICS[*topic];
                    columns[1].heading(name);
                    columns[1].add(egui::Label::new(text).wrap());
                });
                buttons(ui, &["Close"], Some(0)).is_some()
            });
            if close || escape {
                app.dialog = return_to.take().map(|previous| *previous);
                false
            } else {
                true
            }
        }
        Dialog::Keyboard => {
            let (r, esc) = modal_layout(ctx, "dlg-keys", "Keyboard", &pal, 620.0, |ui| {
                scroll_above_actions(ui, &pal, "keys", |ui| {
                    egui::Grid::new("keys").num_columns(2).max_col_width(400.0).striped(true).spacing([18.0, 3.0]).show(ui, |ui| {
                        for (k, d) in crate::commands::KEYBOARD_HELP {
                            ui.label(RichText::new(*k).strong());
                            ui.label(*d);
                            ui.end_row();
                        }
                    });
                });
                buttons(ui, &["OK"], Some(0)).is_some()
            });
            !(r || esc)
        }
        Dialog::BarEditor(ed) => crate::bar_ui::draw_editor(app, ctx, ed),
        Dialog::RunParams(run) => crate::bar_ui::draw_run_params(app, ctx, run),
        Dialog::FtpTransferMode(connection) => {
            use crate::remote::TransferMode;
            let default = match connection.transfer_mode() {
                TransferMode::Binary => 0, TransferMode::Ascii => 1, TransferMode::Auto => 2,
            };
            let (action, escape) = modal(ctx, "ftp-transfer-mode", "FTP transfer mode", &pal, 440.0, |ui| {
                ui.label(&connection.name);
                buttons(ui, &["Binary", "Text (ASCII)", "Automatic", "Cancel"], Some(default))
            });
            if !escape && let Some(mode) = action.and_then(|index| [TransferMode::Binary, TransferMode::Ascii, TransferMode::Auto].get(index)) {
                connection.set_transfer_mode(*mode);
            }
            action.is_none() && !escape
        }
        Dialog::Sites { .. }
        | Dialog::SiteEdit(_)
        | Dialog::QuickConnect { .. }
        | Dialog::Password(_)
        | Dialog::HostKey { .. }
        | Dialog::Certificate { .. }
        | Dialog::Connecting { .. } => crate::remote_ui::draw_dialog(app, ctx, &mut dialog),
    };
    if keep && app.dialog.is_none() {
        app.dialog = Some(if let Some(confirmation) = confirmation {
            Dialog::ChainStep { dialog: Box::new(dialog), confirmation }
        } else { dialog });
    } else if accepted && let Some(confirmation) = confirmation {
        app.finish_chain_confirmation(*confirmation, work.unwrap());
    }
}

fn zip_code_page(ui: &mut Ui, code_page: &mut Option<u32>) {
    const PAGES: &[(Option<u32>, &str)] = &[(None, "Automatic"), (Some(65001), "UTF-8"),
        (Some(866), "DOS Cyrillic (866)"), (Some(1251), "Windows Cyrillic (1251)"),
        (Some(437), "DOS (437)"), (Some(850), "DOS Western (850)"), (Some(1252), "Windows Western (1252)")];
    egui::ComboBox::from_label("Encoding of ZIP names")
        .selected_text(PAGES.iter().find(|(cp, _)| cp == code_page).map_or("Automatic", |pair| pair.1))
        .show_ui(ui, |ui| {
            for (cp, name) in PAGES { ui.selectable_value(code_page, *cp, *name); }
        });
}

fn checksum_dialog(ctx: &Context, pal: &Palette, state: &mut ChecksumDialog) -> bool {
    use crate::checksum::Status;

    if state.result.is_none() {
        state.result = match state.receiver.try_recv() {
            Ok(report) => Some(Ok(report)),
            Err(TryRecvError::Disconnected) => Some(Err("Verification stopped before producing a report.")),
            Err(TryRecvError::Empty) => None,
        };
    }
    let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 520.0);
    let (close, esc) = modal(ctx, "dlg-checksum", "Verify checksums", pal, width, |ui| {
        let report = match &state.result {
            None => {
                ui.label("Verifying checksums…");
                return clicked_button(ui, &["Cancel"], Some(0)).is_some();
            }
            Some(Err(message)) => {
                ui.colored_label(pal.error, *message);
                return buttons(ui, &["Close"], Some(0)).is_some();
            }
            Some(Ok(report)) => report,
        };
        ui.label(format!("Errors: {}", report.errors()));
        ui.label(format!("OK: {}   Not found: {}   Read errors: {}   Wrong checksums: {}   Invalid entries: {}",
            report.ok, report.missing, report.read_errors, report.mismatches, report.invalid));
        ui.separator();
        ui.checkbox(&mut state.only_errors, "Only errors");
        let height = list_height(ui, 340.0, action_footer_height(ui));
        scroll_panel(ui, pal, "checksum-results", height, |ui| {
            if state.only_errors && report.errors() == 0 {
                ui.label("No errors.");
            }
            for manifest in &report.manifests {
                if state.only_errors && manifest.rows.iter().all(|(status, _)| *status == Status::Ok) {
                    continue;
                }
                ui.label(RichText::new(&manifest.title).strong());
                for (status, text) in &manifest.rows {
                    if !state.only_errors || *status != Status::Ok {
                        let color = if *status == Status::Ok { pal.text } else { pal.error };
                        ui.colored_label(color, format!("{}: {text}", status.label()));
                    }
                }
                ui.add_space(6.0);
            }
        });
        buttons(ui, &["Close"], Some(0)).is_some()
    });
    !(close || esc)
}

pub(crate) fn planned_names(app: &App, side: Side, value: &str, opened: std::time::SystemTime) -> Result<Vec<String>, String> {
    let tab = app.tab(side);
    let base = tab.loc.fs_path().unwrap_or(std::path::Path::new("."));
    let entry = tab.cursor_entry().filter(|e| !e.is_parent);
    let selected = entry.and_then(|e| tab.loc.child_path(e)).unwrap_or_else(|| base.join(""));
    let value = if tab.loc.fs_path().is_some() { value } else { value.trim() };
    crate::create_names::expand(value, &selected, entry, opened, |name| {
        tab.index_of(name).is_some() || tab.loc.fs_path().is_some_and(|path| !crate::vfs::resolve_input_path(path, name)
            .symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
    })
}

fn finish_input(app: &mut App, ctx: &Context, kind: InputKind, value: String, opened: std::time::SystemTime) {
    let side = app.active;
    match kind {
        InputKind::CreateShortcuts(sources, overwrite) => app.create_parameterized_shortcuts(sources, &value, overwrite),
        InputKind::AdministerServer(side) => {
            let path = value.trim();
            if !crate::vfs::unc_parts(path).is_some_and(|(server, share)| {
                !server.is_empty() && share.trim_start_matches('\\').split('\\').next().is_some_and(|part|
                    !part.is_empty() && crate::vfs::valid_file_name(part))
            }) {
                app.error("Enter a network share, for example \\\\server\\C$.");
                return;
            }
            app.go(side, crate::vfs::Location::fs(path), None);
        }
        InputKind::FtpAddToList(urls) => {
            let path = PathBuf::from(value.trim());
            if path.as_os_str().is_empty() { return; }
            match crate::remote::download_list::append(&path, &urls) {
                Ok(()) => app.toast(format!("Saved {}", path.display())),
                Err(error) => app.error(format!("{}: {error}", path.display())),
            }
        }
        InputKind::VolumeLabel { letter, serial } => {
            match crate::win::volume::set(letter, serial, value.trim()) {
                Ok(()) => app.invalidate_drive_label(letter),
                Err(error) => app.error(format!("{letter}: {error}")),
            }
        }
        InputKind::RenameTab(side, id) => {
            if let Some(tab) = app.panels[side.index()].tabs.iter_mut().find(|t| t.id == id) {
                tab.locked_name = Some(value.trim().replace(['\r', '\n'], " "));
            }
        }
        InputKind::FolderOptions(side, switches) => app.create_folders_with_options(side, &value, switches, opened),
        InputKind::MkDir | InputKind::MkDirOther => {
            if value.trim().is_empty() {
                return;
            }
            let side = if kind == InputKind::MkDirOther { side.other() } else { side };
            let names = match planned_names(app, side, &value, opened) {
                Ok(names) => names,
                Err(e) => { app.error(e); return; }
            };
            match app.tab(side).loc.clone() {
                crate::vfs::Location::Wfx { .. } => app.wfx_mkdir(side, names),
                crate::vfs::Location::Fs(dir) | crate::vfs::Location::FsAlias { target: dir, .. } => {
                    let mut paths = match crate::create_names::local_paths(&dir, &names) {
                        Ok(paths) => paths,
                        Err(error) => { app.error(error); return; }
                    };
                    if paths.len() == 1 {
                        app.create_folder(side, paths.pop().unwrap(), None);
                    } else {
                        app.start_job(OpRequest { kind: OpKind::CreateDirs(paths), sources: vec![], dest: None, mask: String::new() });
                    }
                }
                crate::vfs::Location::Remote { path, .. } => {
                    let dirs = names.iter().map(|name| crate::archive::normalize_inner(name).filter(|p| !p.is_empty()))
                        .collect::<Option<Vec<_>>>();
                    let Some(dirs) = dirs else { app.error("Enter a relative folder name."); return; };
                    let first = dirs.last().and_then(|d| d.split('/').next()).map(str::to_owned);
                    app.remote_op(side, first, move |fs| {
                        for dir in dirs {
                            let mut parts = dir.split('/').peekable();
                            let mut at = path.clone();
                            while let Some(d) = parts.next() {
                                at = crate::remote::join(&at, d);
                                if let Err(e) = fs.mkdir(&at)
                                    && (parts.peek().is_none() || fs.list(&at).is_err())
                                {
                                    return Err(e);
                                }
                            }
                        }
                        Ok(())
                    });
                }
                crate::vfs::Location::Archive { archive, inner } => {
                    if let Err(error) = app.zips.packers.require_standard_names(&archive) {
                        app.error(error.to_string());
                        return;
                    }
                    let profiles = app.cfg.external_packers.clone();
                    app.dialog = Some(FileChange::start(ctx, "Create archive folder", crate::operation_log::ARCHIVES, move |cancel| {
                        match create_archive_dirs(&archive, &inner, &names, &profiles, cancel) {
                            Ok(()) => ("Archive updated.".into(), false, false),
                            Err(error) => (error.to_string(), true, error.kind() == std::io::ErrorKind::Interrupted),
                        }
                    }));
                }
                _ => {}
            }
        }
        InputKind::TreeRename => {
            let Some(from) = app.tree_target.take() else { return };
            let (Some(parent), Some(old)) = (from.parent(), from.file_name()) else { return };
            let new = value.as_str();
            if new.is_empty() || new == old.to_string_lossy() {
                return;
            }
            if !crate::vfs::valid_file_name(new) {
                app.error(format!("\"{new}\" is not a folder name."));
                return;
            }
            let to = parent.join(new);
            if to.exists() && !old.to_string_lossy().eq_ignore_ascii_case(new) {
                app.error(format!("\"{new}\" already exists."));
                return;
            }
            app.rename_local(side, from, to, true);
        }
        InputKind::TreeMkDir => {
            let Some(dir) = app.tree_target.take() else { return };
            match crate::create_names::local_path(&dir, &value) {
                Ok(target) => app.create_folder(side, target, Some(dir)),
                Err(error) => app.error(error),
            }
        }
        InputKind::NewFile { launch } => {
            let names = match planned_names(app, side, &value, opened) {
                Ok(names) => names,
                Err(e) => { app.error(e); return; }
            };
            let multi = names.len() > 1;
            let loc = app.atab().loc.clone();
            if let crate::vfs::Location::Archive { archive, .. } = &loc {
                if let [name] = names.as_slice()
                    && let Some(name) = crate::archive::normalize_inner(name).filter(|n| !n.contains('/'))
                    && let Some(inner) = loc.inner_path(&name)
                {
                    app.edit_archive_entry(archive.clone(), inner, true);
                } else {
                    app.error("Enter one new file name in the archive.");
                }
                return;
            }
            if let crate::vfs::Location::Remote { conn, path } = &loc {
                if let [name] = names.as_slice() {
                    app.edit_new_remote(name, conn.clone(), path.clone());
                } else {
                    app.error("Enter one new file name on the server.");
                }
                return;
            }
            let Some(dir) = loc.fs_path().map(|p| p.to_path_buf()) else { return };
            let paths = match crate::create_names::local_paths(&dir, &names) {
                Ok(paths) => paths,
                Err(error) => { app.error(error); return; }
            };
            let mut last = None;
            for path in paths {
                if let Err(e) = std::fs::File::create_new(&path)
                    && !(e.kind() == std::io::ErrorKind::AlreadyExists && !multi && path.is_file())
                {
                    app.refresh(side);
                    app.error(format!("{}: {e}", path.display()));
                    return;
                }
                last = Some(path);
            }
            app.refresh(side);
            if let Some(path) = last.filter(|_| launch && !multi) {
                app.launch_file_program(&path, false);
            }
        }
        InputKind::EditOptions(switches) => {
            app.edit_with_options(&value, &switches, opened);
        }
        InputKind::SelectGroup { select, folders } => {
            Config::push_history(&mut app.cfg.select_history, &value);
            app.select_group_by_filter(&value, select, folders);
        }
        InputKind::CustomFilter(target) => {
            Config::push_history(&mut app.cfg.select_history, &value);
            let filter = FileFilter::from_mask(&value);
            let tab = app.tab_mut(target);
            tab.last_custom_filter = Some(filter.clone());
            tab.filter = filter;
            app.refresh(target);
        }
    }
}

pub(crate) fn search_filter_choices(ui: &mut Ui, id: &str, spec: &mut String, presets: &[crate::search::Preset]) -> bool {
    egui::ComboBox::from_id_salt(id).selected_text("Saved searches").show_ui(ui, |ui| {
        for preset in presets {
            if ui.selectable_label(spec.strip_prefix('>') == Some(&preset.name), &preset.name).clicked() {
                *spec = format!(">{}", preset.name);
                return true;
            }
        }
        false
    }).inner.unwrap_or(false)
}

fn create_archive_dirs(archive: &std::path::Path, inner: &str, names: &[String], profiles: &crate::archive::external::Profiles,
    cancel: &AtomicBool) -> std::io::Result<()> {
    let stamp = crate::archive_edit::Stamp::read(archive)?;
    let index = crate::archive::ArchiveIndex::open(archive)?;
    let tar = match index.format {
        crate::archive::Format::Tar(compression) => Some(compression),
        _ => None,
    };
    let rar = index.format == crate::archive::Format::Rar;
    if !index.format.writable() && tar.is_none() && !rar {
        return Err(std::io::Error::other("This archive can only be read."));
    }
    let temp = tempfile::tempdir()?;
    let mut items = Vec::new();
    for name in names {
        let name = crate::archive::normalize_inner(name).filter(|n| !n.is_empty())
            .ok_or_else(|| std::io::Error::other("Enter a relative folder name."))?;
        let name = if inner.is_empty() { name } else { format!("{inner}/{name}") };
        if index.items.iter().any(|entry| !entry.is_dir && (entry.path == name || crate::archive::within(&name, &entry.path))) {
            return Err(std::io::Error::other(format!("A file exists with this name: {name}")));
        }
        if !index.items.iter().any(|entry| entry.path == name || crate::archive::within(&entry.path, &name))
            && !items.iter().any(|item: &crate::archive::AddItem| item.name == name)
        {
            items.push(crate::archive::AddItem { source: temp.path().to_owned(), name });
        }
    }
    if items.is_empty() { return Ok(()); }
    let check_destination = || {
        if crate::archive_edit::Stamp::read(archive)? != stamp {
            return Err(std::io::Error::other("The archive changed."));
        }
        Ok(())
    };
    if let Some(compression) = tar {
        crate::archive::append_tar_directories(archive, compression, &items, cancel, check_destination)
    } else if rar {
        crate::archive::rar_write::add_directories(profiles, archive, &items, stamp, cancel, check_destination)
    } else {
        crate::archive::rebuild_checked(archive, &|_| true, &items, &mut |_, _| true, cancel, check_destination)
    }
}

fn hotlist_editor(
    ui: &mut Ui, pal: &Palette, entries: &mut Vec<HotlistEntry>, sel: &mut usize, reveal: &mut bool,
    current: Option<HotlistEntry>, saved: &[HotlistEntry],
) -> Option<usize> {
    enum Action {
        New,
        Current,
        Separator,
        Submenu,
        Move(usize),
        Delete,
    }

    let actions_width = 132.0;
    let list_width = ui.available_width() - actions_width - ui.spacing().item_spacing.x;
    let height = list_height(ui, 260.0, action_footer_height(ui) + 84.0);
    let reveal_selection = std::mem::take(reveal);
    let action = ui.horizontal_top(|ui| {
        let frame = egui::Frame::new().fill(pal.list_bg).stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(4).inner_margin(egui::Margin::same(4));
        frame.show(ui, |ui| ui.vertical(|ui| {
            ui.set_width((list_width - frame.total_margin().sum().x).max(0.0));
            scroll_panel_with(ui, pal, "hotlist-entries", height, |area, ui| {
                area.auto_shrink([false, false]).min_scrolled_height(height).show(ui, |ui| {
                    let mut depth = 0usize;
                    for (index, entry) in entries.iter().enumerate() {
                        if entry.closes_submenu() { depth = depth.saturating_sub(1); }
                        let label = if entry.separator() {
                            RichText::new("Separator").weak()
                        } else if entry.closes_submenu() {
                            RichText::new(format!("{}End of submenu", "    ".repeat(depth))).weak()
                        } else {
                            RichText::new(format!("{}{}", "    ".repeat(depth), entry.name))
                        };
                        if entry.submenu().is_some() { depth += 1; }
                        let selected = *sel == index;
                        let row = ui.add(egui::Button::selectable(selected, "").left_text(label).truncate()
                            .min_size(egui::vec2(ui.available_width(), ACTION_HEIGHT)));
                        if row.clicked() {
                            *sel = index;
                        }
                        if selected && reveal_selection {
                            row.scroll_to_me(None);
                        }
                    }
                })
            });
        }));
        ui.vertical(|ui| {
            let selected = *sel < entries.len();
            let mut action = None;
            for (label, enabled, command) in [
                ("Add item", true, Action::New),
                ("Add current dir", current.is_some(), Action::Current),
                ("Add separator", true, Action::Separator),
                ("Add submenu", true, Action::Submenu),
                ("Move up", selected && *sel > 0, Action::Move(sel.saturating_sub(1))),
                ("Move down", *sel + 1 < entries.len(), Action::Move(*sel + 1)),
                ("Delete", selected, Action::Delete),
            ] {
                if ui.add_enabled(enabled, action_button(ui, label, actions_width, false)).clicked() {
                    action = Some(command);
                }
            }
            action
        }).inner
    }).inner;

    let focus_title = matches!(action, Some(Action::New | Action::Submenu));
    if let Some(action) = action {
        match action {
            Action::New => entries.push(HotlistEntry::path("New item", "")),
            Action::Current => entries.extend(current),
            Action::Separator => entries.push(HotlistEntry::path("-", "")),
            Action::Submenu => {
                entries.push(HotlistEntry::path("-New submenu", ""));
                entries.push(HotlistEntry::path("--", ""));
            }
            Action::Move(index) => entries.swap(*sel, index),
            Action::Delete => { entries.remove(*sel); }
        }
        *sel = match action {
            Action::Move(index) => index,
            Action::Delete => (*sel).min(entries.len().saturating_sub(1)),
            Action::Submenu => entries.len() - 2,
            _ => entries.len() - 1,
        };
        *reveal = true;
        ui.ctx().request_repaint();
    }

    ui.add_space(8.0);
    let mut empty = HotlistEntry::default();
    let selected = entries.get_mut(*sel).filter(|entry| !entry.separator() && !entry.closes_submenu());
    let editable = selected.is_some();
    let entry = selected.unwrap_or(&mut empty);
    let submenu = entry.submenu().is_some();
    let field_width = (ui.available_width() - 96.0).max(0.0);
    ui.add_enabled_ui(editable, |ui| {
        egui::Grid::new("hotlist-fields").num_columns(2).min_col_width(76.0).spacing([8.0, 4.0]).show(ui, |ui| {
            let title_id = egui::Id::unique("hotlist-title");
            focus_select_modal(ui, title_id, focus_title, 0, entry.name.chars().count());
            let label = ui.label("Title");
            ui.add(crate::text_edit::field(&mut entry.name, field_width).id(title_id)).labelled_by(label.id);
            ui.end_row();
            let label = ui.label("Path / command");
            ui.add_enabled(!submenu, crate::text_edit::field(&mut entry.path, field_width).id(egui::Id::unique("hotlist-path")))
                .labelled_by(label.id);
            ui.end_row();
            let label = ui.label("Target path");
            ui.add_enabled(!submenu, crate::text_edit::field(&mut entry.target, field_width).id(egui::Id::unique("hotlist-target")))
                .labelled_by(label.id);
            ui.end_row();
        });
    });

    // Keep old entries readable, including separators written by older versions.
    let incomplete = entries.iter().position(|entry|
        (entry.name.trim().is_empty() || entry.path.trim().is_empty() && entry.target.trim().is_empty())
        && !entry.separator() && entry.submenu().is_none() && !entry.closes_submenu() && !saved.contains(entry));
    let mut depth = 0i32;
    let unbalanced = entries.iter().any(|entry| {
        depth += i32::from(entry.submenu().is_some()) - i32::from(entry.closes_submenu());
        depth < 0
    }) || depth != 0;
    if unbalanced {
        ui.colored_label(pal.error, "Each submenu needs a matching end marker.");
    }
    if incomplete.is_some() {
        ui.colored_label(pal.error, "Enter a title and folder path for each item.");
    }
    let result = buttons(ui, &["OK", "Cancel"], Some(0));
    if result == Some(0) && unbalanced {
        return None;
    }
    if result == Some(0)
        && let Some(index) = incomplete
    {
        *sel = index;
        *reveal = true;
        ui.ctx().request_repaint();
        return None;
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OptionsPage {
    #[default]
    General,
    GeneralAt(GeneralSection),
    Lister,
    History,
    FolderTabs,
    FileList,
    Icons,
    Ftp,
    Thumbnails,
    Archivers,
    Language,
    MainMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneralSection {
    Display, Font, Layout, Operation, QuickSearch, Confirmation, Editor, Copy, Refresh, Colors, Ignore, Log, Associations,
}

fn scroll_options(ui: &mut Ui, pal: &Palette, id: &str, add: impl FnOnce(&mut Ui)) {
    if ui.available_width() < OPTIONS_WIDTH {
        let height = (ui.available_height() - action_footer_height(ui)).max(0.0);
        egui::ScrollArea::both()
            .id_salt(id)
            .max_height(height)
            .min_scrolled_height(0.0)
            .auto_shrink([false, true])
            .show(ui, add);
    } else {
        scroll_above_actions(ui, pal, id, add);
    }
}

fn options_ui(ui: &mut Ui, pal: &Palette, cfg: &mut Config, font_error: &mut Option<String>, page: &mut OptionsPage) -> Option<usize> {
    let mut history_action = None;
    match page {
        OptionsPage::General | OptionsPage::GeneralAt(_) => scroll_options(ui, pal, "options-fields", |ui| {
            let focus = match *page { OptionsPage::GeneralAt(section) => Some(section), _ => None };
            if focus.is_some() && !ui.is_sizing_pass() { *page = OptionsPage::General; }
            options_fields(ui, cfg, font_error, page, focus);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("Lister display").clicked() { *page = OptionsPage::Lister; }
                if ui.small_button("Session and history").clicked() { *page = OptionsPage::History; }
                if ui.small_button("Folder tabs").clicked() { *page = OptionsPage::FolderTabs; }
                if ui.small_button("File list formats").clicked() { *page = OptionsPage::FileList; }
                if ui.small_button("Thumbnails").clicked() { *page = OptionsPage::Thumbnails; }
                ui.add(egui::Label::new(RichText::new(format!("Settings file: {}", cfg.file.display())).weak().small()).truncate());
            });
        }),
        OptionsPage::Language => scroll_options(ui, pal, "options-language", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            let current = cfg.language.file.as_deref().and_then(std::path::Path::file_name)
                .map_or_else(|| "English".into(), |name| name.to_string_lossy());
            ui.label(format!("Menu language  ·  {current}"));
            ui.horizontal(|ui| {
                if ui.button("Choose language file...").clicked() {
                    match crate::win::file_dialog::pick(cfg.language.file.as_deref().unwrap_or(&cfg.file), false) {
                        Ok(Some(path)) => match crate::language::Language::read(&path) {
                            Ok(language) => { cfg.language = language; *font_error = None; }
                            Err(error) => *font_error = Some(error.to_string()),
                        },
                        Ok(None) => {}
                        Err(error) => *font_error = Some(error.message()),
                    }
                }
                if ui.add_enabled(cfg.language.file.is_some(), egui::Button::new("Use English")).clicked() {
                    cfg.language = Default::default();
                    *font_error = None;
                }
            });
            if let Some(error) = font_error.as_deref() { ui.colored_label(pal.error, error); }
        }),
        OptionsPage::Archivers => scroll_options(ui, pal, "options-archivers", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            let profiles = &mut cfg.external_packers;
            ui.checkbox(&mut profiles.prefer_external_zip, "Use external 7-Zip for ZIP by default");
            for (label, path, hint) in [
                ("7-Zip (ZIP and 7z)", &mut profiles.seven_zip, "Use installed 7z.exe"),
                ("RAR", &mut profiles.rar, "Use installed Rar.exe"),
                ("ARJ", &mut profiles.arj, "Full path to arj.exe or arj32.exe"),
                ("LHA", &mut profiles.lha, "Full path to LHa for Windows (lha.exe)"),
            ] {
                ui.label(label);
                ui.horizontal(|ui| {
                    ui.add(crate::text_edit::field(path, (ui.available_width() - 112.0).max(64.0)).hint_text(hint));
                    if ui.button("Browse...").clicked()
                        && let Ok(Some(exe)) = crate::win::file_dialog::pick(std::path::Path::new(path), false)
                    {
                        *path = exe.to_string_lossy().into_owned();
                    }
                });
            }
        }),
        OptionsPage::FileList => scroll_options(ui, pal, "options-panel-formats", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            if ui.button("File icons and panel layout").clicked() { *page = OptionsPage::Icons; }
            crate::panel_format::edit(ui, &mut cfg.panel_formats);
            ui.separator();
            ui.label("Directory sort order");
            use crate::vfs::DirectorySort;
            ui.radio_value(&mut cfg.directory_sort, DirectorySort::Name, "Always by name");
            ui.radio_value(&mut cfg.directory_sort, DirectorySort::Panel, "Use the panel sort order");
            ui.radio_value(&mut cfg.directory_sort, DirectorySort::PanelWithExtension, "Use the panel sort order, including extensions");
        }),
        OptionsPage::Icons => scroll_options(ui, pal, "options-file-icons", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            ui.checkbox(&mut cfg.show_file_icons, "Show icons beside file names");
            ui.checkbox(&mut cfg.show_overlay_icons, "Show link overlays");
            ui.checkbox(&mut cfg.show_file_tooltips, "Show file name tooltips");
            ui.separator();
            ui.checkbox(&mut cfg.two_drive_bars, "A drive bar for each panel");
            ui.checkbox(&mut cfg.flat_drive_bar, "Flat drive buttons");
            ui.checkbox(&mut cfg.clickable_path, "Clickable folder names in the path");
            ui.checkbox(&mut cfg.flat_interface, "Flat panel borders");
            ui.checkbox(&mut cfg.show_long_names, "Show long file names");
            ui.checkbox(&mut cfg.lowercase_short_names, "Show short names in lowercase");
        }),
        OptionsPage::Ftp => scroll_options(ui, pal, "options-ftp", |ui| {
            use crate::remote::TransferMode;
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            let defaults = &mut cfg.ftp_defaults;
            ui.checkbox(&mut defaults.passive, "Use passive mode for new connections");
            ui.checkbox(&mut defaults.hidden, "Request hidden files on connection");
            ui.label("Default transfer mode");
            egui::ComboBox::from_id_salt("ftp-default-mode").selected_text(defaults.mode.label()).show_ui(ui, |ui| {
                for mode in [TransferMode::Binary, TransferMode::Ascii, TransferMode::Auto] {
                    ui.selectable_value(&mut defaults.mode, mode, mode.label());
                }
            });
            let label = ui.label("Text file masks in automatic mode");
            ui.add(crate::text_edit::field(&mut defaults.ascii_masks, f32::INFINITY)).labelled_by(label.id);
        }),
        OptionsPage::Thumbnails => scroll_options(ui, pal, "options-thumbnails", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            let settings = &mut cfg.thumbnails;
            ui.horizontal_wrapped(|ui| {
                ui.label("Width");
                ui.add(egui::DragValue::new(&mut settings.width).range(48..=384));
                ui.label("Height");
                ui.add(egui::DragValue::new(&mut settings.height).range(48..=384));
                ui.label("Memory limit (MiB)");
                ui.add(egui::DragValue::new(&mut settings.memory_mib).range(8..=256));
            });
            ui.checkbox(&mut settings.labels_enabled, "Show details under file names");
            let edit = egui::TextEdit::singleline(&mut settings.labels).desired_width(ui.available_width())
                .char_limit(1023).hint_text(r"[=tc.size] bytes\n[=tc.writedate]");
            ui.add_enabled(settings.labels_enabled, crate::text_edit::custom(edit));
            ui.label("Thumbnail cache folder");
            ui.add(crate::text_edit::field(&mut settings.cache_directory, ui.available_width()).hint_text("Use the Windows thumbnail cache"));
            ui.add_enabled_ui(!settings.cache_directory.trim().is_empty(), |ui| {
                ui.horizontal(|ui| {
                    ui.label("Disk cache target (MiB)");
                    ui.add(egui::DragValue::new(&mut settings.disk_mib).range(16..=512));
                });
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("Clear thumbnail memory cache").clicked() { history_action = Some(6); }
                if ui.button("Clear thumbnail disk cache").clicked() { history_action = Some(7); }
            });
        }),
        OptionsPage::FolderTabs => scroll_options(ui, pal, "options-folder-tabs", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            let settings = &mut cfg.folder_tabs;
            ui.checkbox(&mut settings.show_single, "Show the tab bar for a single tab");
            ui.checkbox(&mut settings.wrap, "Show tabs on multiple rows");
            ui.checkbox(&mut settings.equal_width, "Give all tabs the same width");
            ui.horizontal(|ui| {
                ui.checkbox(&mut settings.limit_titles, "Limit tab titles to");
                ui.add_enabled(settings.limit_titles, egui::DragValue::new(&mut settings.max_chars).range(1..=255));
                ui.label("characters");
            });
            ui.checkbox(&mut settings.return_on_switch, "Return to the locked folder when switching back to a tab");
        }),
        OptionsPage::Lister => scroll_options(ui, pal, "options-lister", |ui| {
            use crate::viewer::{Mode, TextFont};
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            ui.label(RichText::new("Lister display").strong());
            ui.horizontal(|ui| {
                ui.label("Display at startup");
                ui.radio_value(&mut cfg.lister.startup, None, "Autodetect");
                ui.radio_value(&mut cfg.lister.startup, Some(Mode::Text), "Text");
                ui.radio_value(&mut cfg.lister.startup, Some(Mode::Binary), "Binary");
                ui.radio_value(&mut cfg.lister.startup, Some(Mode::Hex), "Hex");
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Text font at startup");
                for (value, label) in [(TextFont::Auto, "Automatic"), (TextFont::Ansi, "ANSI"),
                    (TextFont::Oem, "DOS"), (TextFont::Variable, "Variable width")] {
                    ui.radio_value(&mut cfg.lister.font, value, label);
                }
            });
            for (label, family) in ["ANSI font family", "DOS font family", "Variable-width font family"].into_iter().zip(&mut cfg.lister_fonts) {
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(label).selected_text(if family.is_empty() { "Default" } else { family.as_str() })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(family, String::new(), "Default");
                            for name in fonts::installed_families() {
                                if ui.selectable_label(family == name, name).clicked() { family.clone_from(name); }
                            }
                        });
                });
            }
            ui.checkbox(&mut cfg.lister.wrap, "Wrap text");
            ui.horizontal(|ui| {
                ui.label("Maximum line width (0 = window)");
                ui.add(egui::DragValue::new(&mut cfg.lister.columns).range(0..=1024));
                ui.label("Font size");
                ui.add(egui::DragValue::new(&mut cfg.lister.font_size).range(8.0..=32.0));
            });
            ui.horizontal(|ui| {
                ui.label("Binary line width");
                ui.add(egui::DragValue::new(&mut cfg.lister.binary_columns).range(1..=1024));
            });
            ui.checkbox(&mut cfg.lister.show_images, "Display images automatically");
            ui.checkbox(&mut cfg.lister.center_images, "Center images");
            ui.horizontal(|ui| {
                ui.label("Image scale");
                ui.radio_value(&mut cfg.lister.image_scale, 0, "Original size");
                ui.radio_value(&mut cfg.lister.image_scale, 1, "Fit to window");
                ui.radio_value(&mut cfg.lister.image_scale, 2, "Shrink only");
            });
        }),
        OptionsPage::History => scroll_options(ui, pal, "options-history", |ui| {
            if ui.button("Back to general options").clicked() { *page = OptionsPage::General; }
            ui.label(RichText::new("Save on exit").strong());
            ui.checkbox(&mut cfg.save_directories, "Directories and folder tabs");
            ui.checkbox(&mut cfg.save_panels, "Panel views and sort order");
            ui.checkbox(&mut cfg.save_command_lines, "Command line history");
            ui.separator();
            ui.label(RichText::new("Command line completion").strong());
            ui.checkbox(&mut cfg.auto_complete_paths, "Suggest matches while typing an absolute cd path");
            ui.horizontal_wrapped(|ui| {
                ui.label("Tab key");
                ui.radio_value(&mut cfg.complete_tab, 0, "Return to file list");
                ui.radio_value(&mut cfg.complete_tab, 1, "Next suggestion, otherwise file list");
                ui.radio_value(&mut cfg.complete_tab, 2, "Next suggestion only");
            });
            ui.separator();
            ui.label(RichText::new("Directory history").strong());
            ui.checkbox(&mut cfg.history_settings.save, "Save directory history on exit");
            ui.checkbox(&mut cfg.history_settings.newest_first, "Most recent first");
            ui.checkbox(&mut cfg.history_settings.thin, "Hide brief visits");
            ui.horizontal_wrapped(|ui| {
                ui.label("Minimum time (ms)");
                ui.add(egui::DragValue::new(&mut cfg.history_settings.milliseconds).range(0..=3_600_000));
                ui.label("Maximum to show");
                ui.add(egui::DragValue::new(&mut cfg.history_settings.shown).range(1..=100));
                ui.label("Maximum to save");
                ui.add(egui::DragValue::new(&mut cfg.history_settings.stored).range(1..=200));
            });
            history_action = ui.horizontal(|ui| {
                let save = ui.button("Save history now").clicked();
                let delete = ui.button("Clear saved history").clicked();
                if save { Some(2) } else if delete { Some(3) } else { None }
            }).inner;
            ui.checkbox(&mut cfg.history_settings.icons, "Show icons");
            let font = &mut cfg.history_settings.font;
            egui::ComboBox::from_id_salt("directory-history-font")
                .selected_text(match font.as_str() { "" | "0" => "File list", "1" => "Main menu", name => name })
                .show_ui(ui, |ui| {
                    ui.selectable_value(font, "0".into(), "File list");
                    ui.selectable_value(font, "1".into(), "Main menu");
                    ui.separator();
                    for name in fonts::installed_families() {
                        if ui.selectable_label(font == name, name).clicked() { font.clone_from(name); }
                    }
                });
            ui.separator();
            ui.label(RichText::new("Frequently used folders").strong());
            ui.checkbox(&mut cfg.history_settings.show_frequent, "Show in directory history");
            ui.checkbox(&mut cfg.history_settings.save_frequent, "Save frequently used folders on exit");
            ui.checkbox(&mut cfg.history_settings.most_used_last, "Show the most used folder last");
            ui.horizontal_wrapped(|ui| {
                ui.label("Maximum to show");
                ui.add(egui::DragValue::new(&mut cfg.history_settings.frequent_shown).range(1..=200));
                ui.label("Maximum to save");
                ui.add(egui::DragValue::new(&mut cfg.history_settings.frequent_stored).range(1..=10_000));
            });
            history_action = history_action.or(ui.horizontal(|ui| {
                let save = ui.button("Save frequent folders now").clicked();
                let clear = ui.button("Clear frequent folders").clicked();
                if save { Some(4) } else if clear { Some(5) } else { None }
            }).inner);
            if let Some(error) = font_error { ui.colored_label(pal.marked, error.as_str()); }
        }),
        OptionsPage::MainMenu => scroll_options(ui, pal, "options-main-menu", |ui| {
            ui.label("Main menu file (.mnu)");
            ui.add(crate::text_edit::field(&mut cfg.main_menu_file, ui.available_width()).hint_text("Default menu"));
            ui.horizontal(|ui| {
                if ui.button("Browse...").clicked() {
                    match crate::win::file_dialog::pick(&cfg.file, false) {
                        Ok(Some(path)) => { cfg.main_menu_file = path.to_string_lossy().into_owned(); *font_error = None; }
                        Ok(None) => {}
                        Err(error) => *font_error = Some(error.to_string()),
                    }
                }
                if ui.button("Use default menu").clicked() {
                    cfg.main_menu_file.clear();
                    *font_error = None;
                }
            });
            if let Some(error) = font_error { ui.colored_label(ui.visuals().error_fg_color, error.as_str()); }
        }),
    }
    history_action.or_else(|| buttons(ui, &["OK", "Cancel"], Some(0)))
}

fn options_fields(ui: &mut Ui, cfg: &mut Config, font_error: &mut Option<String>, page: &mut OptionsPage, focus: Option<GeneralSection>) {
    use GeneralSection::*;
    let jump = |section, response: egui::Response| {
        if focus == Some(section) { response.scroll_to_me(Some(egui::Align::TOP)); }
    };
    egui::Grid::new("opts").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
        jump(Display, ui.label(RichText::new("Display").strong()));
        ui.end_row();
        ui.label("Theme");
        ui.horizontal(|ui| {
            ui.radio_value(&mut cfg.theme, ThemeMode::Light, "Light");
            ui.radio_value(&mut cfg.theme, ThemeMode::Dark, "Dark");
            ui.radio_value(&mut cfg.theme, ThemeMode::System, "Follow Windows");
        });
        ui.end_row();
        let label = ui.label("Interface scale");
        ui.horizontal(|ui| {
            let scale = cfg.interface_scale;
            let smaller = scale.stepped(-1);
            let larger = scale.stepped(1);
            if ui.add_enabled(smaller != scale, action_button(ui, "−", 28.0, false))
                .on_hover_text("Decrease interface scale").clicked()
            {
                cfg.interface_scale = smaller;
            }
            if ui.add(egui::Button::new(format!("{}%", scale.percent())).min_size(egui::vec2(56.0, ACTION_HEIGHT)))
                .labelled_by(label.id).on_hover_text("Reset to 100%").clicked()
            {
                cfg.interface_scale = InterfaceScale::default();
            }
            if ui.add_enabled(larger != scale, action_button(ui, "+", 28.0, false))
                .on_hover_text("Increase interface scale").clicked()
            {
                cfg.interface_scale = larger;
            }
        });
        ui.end_row();
        jump(Font, ui.label("Font size"));
        ui.add(egui::Slider::new(&mut cfg.font_size, 10.0..=18.0).step_by(0.5));
        ui.end_row();
        ui.label("Font family");
        let family = cfg.font_family.as_str();
        let selected = egui::ComboBox::from_id_salt("font-family").width(248.0).height(280.0).selected_text(family).show_ui(ui, |ui| {
            let mut selected = None;
            for name in fonts::installed_families() {
                if ui.selectable_label(name.eq_ignore_ascii_case(family), name).clicked() {
                    selected = Some(name);
                }
            }
            selected
        });
        if let Some(name) = selected.inner.flatten() {
            cfg.font_family.clone_from(name);
            *font_error = None;
        }
        ui.end_row();
        ui.label("Main menu file");
        ui.add(crate::text_edit::field(&mut cfg.main_menu_file, 252.0).hint_text("Default menu"));
        ui.end_row();
        ui.label("Everything instance");
        ui.add(crate::text_edit::field(&mut cfg.everything_instance, 252.0).hint_text("Default instance"));
        ui.end_row();
        if let Some(error) = font_error.as_deref() {
            ui.label("");
            ui.colored_label(ui.visuals().error_fg_color, error);
            ui.end_row();
        }
        ui.label("File list");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.show_hidden, "Show hidden files");
            ui.checkbox(&mut cfg.show_system, "Show system files");
            ui.checkbox(&mut cfg.dir_brackets, "Show square brackets around directories");
        });
        ui.end_row();
        jump(Layout, ui.label("Window parts"));
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.show_toolbar, "Button bar");
            ui.checkbox(&mut cfg.show_drive_buttons, "Drive buttons");
            ui.checkbox(&mut cfg.show_middle_bar, "Vertical button bar");
            ui.checkbox(&mut cfg.show_status, "Status lines");
            ui.checkbox(&mut cfg.show_cmdline, "Command line");
            ui.checkbox(&mut cfg.show_fkeys, "Function key buttons");
        });
        ui.end_row();
        ui.label("Separate tree");
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut cfg.separate_tree, 0, "None");
                ui.radio_value(&mut cfg.separate_tree, 1, "One for both panels");
                ui.radio_value(&mut cfg.separate_tree, 2, "One for each panel");
            });
            ui.checkbox(&mut cfg.tree_follows_cursor, "Open the folder under the tree cursor in the panel");
        });
        ui.end_row();
        jump(Operation, ui.label(RichText::new("Operation").strong()));
        ui.end_row();
        jump(QuickSearch, ui.label("Quick search"));
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("qs").selected_text(cfg.quick_search.label()).show_ui(ui, |ui| {
                for m in QuickSearchMode::ALL {
                    ui.selectable_value(&mut cfg.quick_search, m, m.label());
                }
            });
            ui.checkbox(&mut cfg.filter_while_searching, "Hide non-matching files and folders (Ctrl+S)");
            ui.checkbox(&mut cfg.quick_search_beginning, "Names must start with the typed text (else: *text)");
            ui.checkbox(&mut cfg.quick_search_exact_end, "A typed dot must follow the text directly (win.i: not wincmd.ini)");
        });
        ui.end_row();
        ui.label("Mouse selection");
        ui.vertical(|ui| {
            ui.radio_value(&mut cfg.right_button_select, true, "Right button selects (Total Commander)")
                .on_hover_text("Right-click to mark or unmark. Drag to apply the same mark to a range. Hold the button still for the selection's context menu.");
            ui.radio_value(&mut cfg.right_button_select, false, "Left button with Ctrl/Shift, right button for the context menu (Explorer)");
        });
        ui.end_row();
        ui.label("Selection");
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.space_calculates_dirs, "Space on a directory calculates its size");
            ui.checkbox(&mut cfg.num_plus_selects_dirs, "Num + / Num * include directories");
        });
        ui.end_row();
        jump(Confirmation, ui.label("Delete"));
        ui.vertical(|ui| {
            ui.checkbox(&mut cfg.use_recycle_bin, "Delete to recycle bin (Shift+Del deletes permanently)");
            ui.checkbox(&mut cfg.confirm_delete, "Confirm before deleting");
            ui.checkbox(&mut cfg.verify_copy, "Verify after copying");
        });
        ui.end_row();
        jump(Editor, ui.label(RichText::new("Programs").strong()));
        if ui.link("Archive tools").clicked() { *page = OptionsPage::Archivers; }
        ui.end_row();
        let label = ui.label("Viewer (F3)").on_hover_text("Alt+F3 uses the other viewer.");
        ui.horizontal(|ui| {
            ui.radio_value(&mut cfg.view_external_by_default, false, "Internal Lister");
            ui.radio_value(&mut cfg.view_external_by_default, true, "External viewer");
            ui.add(crate::text_edit::field(&mut cfg.viewer, 176.0).hint_text("External viewer command"))
                .labelled_by(label.id).on_hover_text("External viewer command. Leave empty to use Lister for files without a viewer association.");
        });
        ui.end_row();
        ui.label("Editor (F4)");
        ui.add(crate::text_edit::field(&mut cfg.editor, 320.0));
        ui.end_row();
        ui.label("Command prompt");
        ui.add(crate::text_edit::field(&mut cfg.terminal, 320.0));
        ui.end_row();
        ui.label("Additional options");
        egui::CollapsingHeader::new("File rules, refresh and logging")
            .open(focus.filter(|section| matches!(section, Copy | Refresh | Associations | Colors | Ignore | Log)).map(|_| true))
            .show(ui, |ui| {
            ui.checkbox(&mut cfg.check_for_updates, "Check GitHub for stable updates once a day");
            let copy = egui::CollapsingHeader::new("Mouse, transfer and sound").open((focus == Some(Copy)).then_some(true)).show(ui, |ui| {
                ui.checkbox(&mut cfg.single_click_open, "Open files and folders with a single click");
                ui.checkbox(&mut cfg.confirm_drag_transfer, "Confirm drag-and-drop transfers");
                ui.checkbox(&mut cfg.confirm_protected_overwrite, "Confirm overwriting read-only, hidden or system files");
                ui.checkbox(&mut cfg.confirm_protected_delete, "Confirm deleting read-only, hidden or system items");
                ui.checkbox(&mut cfg.confirm_nonempty_delete, "Confirm deleting non-empty folders");
                ui.checkbox(&mut cfg.preserve_folder_times, "Preserve folder modification times");
                ui.checkbox(&mut cfg.unbuffered_large_copy, "Bypass the Windows file cache for copies of 64 MiB or more");
                ui.checkbox(&mut cfg.copy_file_comments, "Copy file comments");
                let sound = ui.label("Operation sound");
                ui.add(crate::text_edit::field(&mut cfg.operation_sound, 320.0).hint_text("Full path to a WAV file (optional)"))
                    .labelled_by(sound.id);
                ui.add_enabled_ui(!cfg.operation_sound.trim().is_empty(), |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Play after operations lasting at least");
                        ui.add(egui::DragValue::new(&mut cfg.operation_sound_seconds).range(0..=3600).suffix(" s"));
                    });
                });
            });
            jump(Copy, copy.header_response);
            let refresh = egui::CollapsingHeader::new("Auto-refresh").open((focus == Some(Refresh)).then_some(true)).show(ui, |ui| {
                ui.checkbox(&mut cfg.refresh.on_activate, "When switching back to MCommander");
                ui.horizontal(|ui| {
                    ui.label("Do not remember these drives on exit");
                    ui.add(crate::text_edit::field(&mut cfg.refresh.restart_excluded, 85.0));
                });
                ui.add_enabled_ui(cfg.refresh.on_activate, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Exclude from activation");
                        ui.add(crate::text_edit::field(&mut cfg.refresh.activation_excluded, 85.0));
                    });
                });
                ui.checkbox(&mut cfg.refresh.changes, "When files are created, deleted or renamed");
                ui.add_enabled_ui(cfg.refresh.changes, |ui| {
                    ui.checkbox(&mut cfg.refresh.metadata, "Also when size, date or attributes change");
                    ui.checkbox(&mut cfg.refresh.append_new, "Add new files at the end of the list");
                    ui.checkbox(&mut cfg.refresh.foreground_only, "Apply changes only in the foreground");
                    ui.checkbox(&mut cfg.refresh.update_footer, "Update file totals in the footer");
                    ui.checkbox(&mut cfg.refresh.update_header, "Update free space in the drive header");
                    ui.horizontal(|ui| {
                        ui.label("Exclude from monitoring");
                        ui.add(crate::text_edit::field(&mut cfg.refresh.watching_excluded, 85.0));
                    });
                });
                ui.checkbox(&mut cfg.refresh.slow_paths, "Include network and other slow locations");
            });
            jump(Refresh, refresh.header_response);
            ui.checkbox(&mut cfg.view_selected, "Browse selected files in Lister (F3)");
            let rules = egui::CollapsingHeader::new("File rules").open((focus == Some(Associations)).then_some(true)).show(ui, |ui| {
                ui.checkbox(&mut cfg.association_extra_actions, "Load extra actions from all matching file rules");
                crate::associations::draw(ui, &mut cfg.associations, &cfg.search_presets, &cfg.plugins);
            });
            jump(Associations, rules.header_response);
            let colors = egui::CollapsingHeader::new("Colors by file type").open((focus == Some(Colors)).then_some(true)).show(ui, |ui| {
                ui.checkbox(&mut cfg.file_colors_enabled, "Apply colors by file type");
                crate::file_colors::draw(ui, &mut cfg.file_colors, &cfg.search_presets, &cfg.plugins);
            });
            jump(Colors, colors.header_response);
            ui.checkbox(&mut cfg.ignore_enabled, "Use ignore list");
            let ignore = egui::CollapsingHeader::new("Ignore patterns").open((focus == Some(Ignore)).then_some(true)).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut cfg.ignore_text).desired_rows(5).desired_width(320.0)
                    .hint_text("One mask or full path per line"));
            });
            jump(Ignore, ignore.header_response);
            use crate::operation_log::{self as log, Rotation};
            let settings = &mut cfg.operation_log;
            jump(Log, ui.checkbox(&mut settings.enabled, "Write operation log"));
            if !settings.enabled {
                return;
            }
            ui.add(crate::text_edit::field(&mut settings.path, 320.0).hint_text("Log file"));
            for (flag, label) in [
                (log::TRANSFER, "Copy, move and rename"),
                (log::DELETE, "Delete"),
                (log::FOLDERS, "Create folders"),
                (log::ARCHIVES, "Archives"),
                (log::REMOTE, "FTP, FTPS and SFTP"),
            ] {
                let mut selected = settings.flags & flag != 0;
                if ui.checkbox(&mut selected, label).changed() {
                    if selected { settings.flags |= flag } else { settings.flags &= !flag }
                }
            }
            let mut size = if let Rotation::Size(kib) = settings.rotation { kib } else { 1024 };
            ui.horizontal(|ui| {
                ui.radio_value(&mut settings.rotation, Rotation::Never, "Never rotate");
                ui.radio_value(&mut settings.rotation, Rotation::Daily, "Daily");
                ui.radio_value(&mut settings.rotation, Rotation::Size(size), "By size");
            });
            if matches!(settings.rotation, Rotation::Size(_)) {
                ui.horizontal(|ui| {
                    ui.label("Maximum size (KiB)");
                    if ui.add(egui::DragValue::new(&mut size).range(1..=1_000_000)).changed() {
                        settings.rotation = Rotation::Size(size);
                    }
                });
            }
            if settings.rotation != Rotation::Never {
                ui.horizontal(|ui| {
                    ui.label("Keep copies");
                    ui.add(egui::DragValue::new(&mut settings.keep).range(1..=1000));
                });
            }
        });
        ui.end_row();
    });
}

// ---- job progress -----------------------------------------------------------------------

fn bar(ui: &mut Ui, frac: f32, text: String) {
    // ProgressBar takes its width literally (unlike TextEdit): an infinite
    // width turns into NaN layout during a modal's sizing pass.
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    ui.add(egui::ProgressBar::new(frac).text(text).desired_width(ui.available_width().min(2000.0)));
}

fn admin_prompt(ctx: &Context, pal: &Palette, request: &str, shield: Option<egui::TextureId>) -> Option<Decision> {
    let width = (ctx.content_rect().width() - 48.0).clamp(304.0, 500.0);
    let (choice, esc) = modal(ctx, "dlg-admin", "Access denied", pal, width, |ui| {
        let height = list_height(ui, 240.0, 76.0);
        scroll_panel(ui, pal, "admin-request", height, |ui| {
            ui.add(egui::Label::new(request).wrap());
        });
        ui.add_space(8.0);
        ui.label("Retry this operation with administrator permissions?");
        ui.add_space(12.0);
        let focus = initial_button_focus(ui, 2, Some(0));
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), ACTION_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
            let size = egui::vec2(144.0, ACTION_HEIGHT);
            let admin = match shield {
                Some(id) => egui::Button::image_and_text((id, egui::Vec2::splat(16.0)), "As Administrator"),
                None => egui::Button::new("As Administrator"),
            };
            let approve = ui.add(admin.min_size(size));
            let cancel = ui.add(action_button(ui, "Cancel", size.x, true));
            if focus == Some(1) {
                approve.request_focus();
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
            if cancel.clicked() || default_enter(ui) {
                Some(Decision::Cancel)
            } else if approve.clicked() {
                Some(Decision::AsAdministrator)
            } else {
                None
            }
        }).inner
    });
    if esc { Some(Decision::Cancel) } else { choice }
}

fn draw_job(app: &mut App, ctx: &Context) {
    let Some(idx) = app.jobs.iter().position(|j| !j.background) else { return };
    let pal = app.pal.clone();
    let p = app.jobs[idx].progress();
    if app.jobs[idx].is_cancelling() {
        modal(ctx, "dlg-progress", &p.title, &pal, 520.0, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Cancelling...");
            });
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if let Some(request) = &p.admin_request {
        let shield = app.icons.shield(ctx);
        let choice = admin_prompt(ctx, &pal, request, shield);
        if choice == Some(Decision::Cancel) {
            app.jobs[idx].cancel();
        } else if let Some(decision) = choice {
            app.jobs[idx].decide(decision);
        }
        return;
    }
    if p.shell_active {
        modal(ctx, "dlg-shell-operation", &p.title, &pal, 360.0, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Waiting for Windows...");
            });
        });
        return;
    }
    if let Some(volume) = &p.volume {
        let id = egui::Id::unique(("wcx-media-folder", app.jobs[idx].id, volume.number));
        let suggested = volume.suggested.parent().unwrap().to_string_lossy();
        let name = volume.suggested.file_name().unwrap().to_string_lossy();
        let (decision, escape) = modal(ctx, "dlg-wcx-media", "Save archive volume", &pal, 520.0, |ui| {
            ui.label(format!("Volume {} of {} · {name}", volume.number, volume.total));
            if let Some(error) = &volume.error {
                ui.add(egui::Label::new(RichText::new(error).color(pal.error)).wrap());
                ui.label("Choose another destination to retry this volume.");
            } else {
                ui.label(if volume.number == 1 {
                "Choose a folder on the destination medium."
                } else {
                    "The previous volume is saved. Insert or select the next medium."
                });
            }
            let mut folder = ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_else(|| suggested.into_owned());
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 112.0).max(64.0);
                ui.add(crate::text_edit::field(&mut folder, width).id(id).hint_text("Destination folder"));
                if ui.button("Browse...").clicked()
                    && let Ok(Some(path)) = crate::win::file_dialog::pick_folder(std::path::Path::new(&folder))
                {
                    folder = path.to_string_lossy().into_owned();
                }
            });
            let path = PathBuf::from(crate::vfs::expand_env(folder.trim().trim_matches('"')));
            ui.data_mut(|data| data.insert_temp(id, folder));
            match buttons(ui, &["Save volume", "Cancel"], Some(0)) {
                Some(0) if path.is_absolute() => Some(Decision::VolumeFolder(path)),
                Some(1) => Some(Decision::Cancel),
                _ => None,
            }
        });
        if escape || decision == Some(Decision::Cancel) {
            app.jobs[idx].cancel();
        } else if let Some(decision) = decision {
            app.jobs[idx].decide(decision);
        }
        return;
    }
    if let Some((change, path)) = &p.confirmation {
        use crate::ops::Change;
        let (title, message, action) = match change {
            Change::Replace => ("Replace protected file?", "The destination is read-only, hidden or a system file.", "Replace"),
            Change::Delete { recycle: true, nonempty: true } => ("Move folder to the Recycle Bin?", "The entire folder and its contents will be moved.", "Move"),
            Change::Delete { recycle: true, nonempty: false } => ("Move protected item to the Recycle Bin?", "This item is read-only, hidden or a system item.", "Move"),
            Change::Delete { recycle: false, nonempty: true } => ("Permanently delete folder?", "The entire folder and its contents will be deleted.", "Delete"),
            Change::Delete { recycle: false, nonempty: false } => ("Permanently delete protected item?", "This item is read-only, hidden or a system item.", "Delete"),
        };
        let (choice, esc) = modal(ctx, "dlg-confirm-file-change", title, &pal, 500.0, |ui| {
            ui.label(message);
            ui.add(egui::Label::new(path).wrap());
            let labels = [action, "Skip", "Cancel"];
            if matches!(change, Change::Delete { .. }) {
                delete_buttons(ui, &labels, 1).map(|(choice, _)| choice)
            } else {
                buttons(ui, &labels, Some(1))
            }
        });
        match (choice, esc) {
            (_, true) | (Some(2), false) => app.jobs[idx].cancel(),
            (Some(0), false) => app.jobs[idx].decide(Decision::ConfirmChange { change: *change, path: path.clone() }),
            (Some(1), false) => app.jobs[idx].decide(Decision::Skip),
            _ => {}
        }
        return;
    }
    if let Some(c) = &p.conflict {
        enum Action { Decide(Decision), View(PathBuf), Compare([PathBuf; 2]) }
        let (r, esc) = modal(ctx, "dlg-overwrite", "File exists!", &pal, 560.0, |ui| {
            ui.label("Overwrite:");
            ui.label(RichText::new(&c.target).strong());
            ui.label(format!(
                "{} bytes   {}",
                format::thousands(c.dst_size),
                c.dst_time.map(format::datetime_secs).unwrap_or_default()
            ));
            ui.add_space(6.0);
            ui.label("With:");
            ui.label(format!(
                "{} bytes   {}",
                format::thousands(c.src_size),
                c.src_time.map(format::datetime_secs).unwrap_or_default()
            ));
            ui.add_space(10.0);
            let choices = [
                ("Overwrite", Decision::Overwrite),
                ("Overwrite all", Decision::OverwriteAll),
                ("Skip", Decision::Skip),
                ("Skip all", Decision::SkipAll),
                ("Overwrite all older", Decision::OverwriteOlder),
                ("Rename copied", Decision::AutoRename),
                ("Auto-rename all", Decision::AutoRenameAll),
                ("Cancel", Decision::Cancel),
            ];
            let labels = choices.each_ref().map(|(label, _)| *label);
            let default = choices.iter().position(|(_, decision)| *decision == Decision::Skip);
            let main = ui.horizontal_wrapped(|ui| button_choices(ui, &labels, 96.0, default)).inner
                .map(|(i, _)| Action::Decide(choices[i].1.clone()));
            let mut action = main;
            if c.allow_resume && ui.button("Resume transfer").clicked() {
                action = Some(Action::Decide(Decision::Resume));
            }
            if let Some(paths) = &c.local_files {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("View target (F3)").clicked()
                        || ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F3)) {
                        action = Some(Action::View(paths[0].clone()));
                    }
                    if ui.button("View source (Shift+F3)").clicked()
                        || ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)) {
                        action = Some(Action::View(paths[1].clone()));
                    }
                    if ui.button("Compare").clicked()
                        || ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::F3)) {
                        action = Some(Action::Compare(paths.clone()));
                    }
                });
            }
            if c.local_files.is_some() {
                egui::CollapsingHeader::new("More options").show(ui, |ui| {
                    for (label, decision) in [
                        ("Overwrite older or equal", Decision::OverwriteOlderOrEqual),
                        ("Copy larger files", Decision::CopyLarger), ("Copy smaller files", Decision::CopySmaller),
                    ] {
                        if ui.button(label).clicked() { action = Some(Action::Decide(decision)); }
                    }
                    if c.allow_append && ui.button("Append source to target").clicked() { action = Some(Action::Decide(Decision::Append)); }
                    let id = egui::Id::unique(("overwrite-new-name", app.jobs[idx].id, c.target.as_str()));
                    let mut name = ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_default();
                    ui.add(crate::text_edit::field(&mut name, f32::INFINITY).hint_text("New name for the copied file"));
                    if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Copy with new name")).clicked() {
                        action = Some(Action::Decide(Decision::RenameCopied(name.trim().to_owned())));
                    }
                    ui.data_mut(|data| data.insert_temp(id, name));
                    if c.allow_rename_existing {
                        let id = id.with("existing-target");
                        let mut name = ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_default();
                        ui.add(crate::text_edit::field(&mut name, f32::INFINITY).hint_text("New name for the existing target"));
                        if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Rename existing target")).clicked() {
                            action = Some(Action::Decide(Decision::RenameExisting(name.trim().to_owned())));
                        }
                        ui.data_mut(|data| data.insert_temp(id, name));
                        if ui.button("Auto-rename existing targets").clicked() {
                            action = Some(Action::Decide(Decision::AutoRenameExisting));
                        }
                        if ui.button("Rename older targets, skip newer").clicked() {
                            action = Some(Action::Decide(Decision::RenameOlderExisting));
                        }
                    }
                });
            }
            action.or_else(|| default_enter(ui).then_some(Action::Decide(Decision::Skip)))
        });
        match if esc { Some(Action::Decide(Decision::Cancel)) } else { r } {
            Some(Action::Decide(Decision::Cancel)) => app.jobs[idx].cancel(),
            Some(Action::Decide(decision)) => app.jobs[idx].decide(decision),
            Some(Action::View(path)) => app.open_viewer(path),
            Some(Action::Compare(paths)) => app.dialog = Some(Dialog::Compare(Box::new(crate::compare_view::CompareView::new(ctx, paths).read_only()))),
            None => {}
        }
        return;
    }
    let (r, esc) = modal(ctx, "dlg-progress", &p.title, &pal, 520.0, |ui| {
        if p.counting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Counting files...");
            });
        } else {
            ui.add(egui::Label::new(RichText::new(&p.current).small()).truncate());
            if !p.target.is_empty() {
                ui.add(egui::Label::new(RichText::new(format!("-> {}", p.target)).small()).truncate());
            }
            ui.add_space(4.0);
            if p.cur_total > 0 {
                bar(ui, p.cur_done as f32 / p.cur_total as f32, format!("{} / {}", format::human(p.cur_done), format::human(p.cur_total)));
            }
            let frac = if p.bytes_total > 0 {
                p.bytes_done as f32 / p.bytes_total as f32
            } else if p.files_total > 0 {
                p.files_done as f32 / p.files_total as f32
            } else {
                0.0
            };
            let secs = p.started.elapsed().as_secs_f64().max(0.001);
            let speed = p.bytes_done as f64 / secs;
            bar(ui, frac, format!("{} / {} file(s)   {}/s", p.files_done, p.files_total, format::human(speed as u64)));
        }
        buttons(ui, &["Background", "Cancel"], Some(0))
    });
    match (r, esc) {
        (Some(0), _) => app.jobs[idx].background = true,
        (Some(1), _) | (_, true) => {
            app.jobs[idx].cancel();
            ctx.request_repaint();
        }
        _ => {}
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_target_recognizes_external_and_internal_zip_without_consuming_the_drive_letter() {
        for (input, expected, external) in [
            (r#"EXT:"C:\new folder\архив.zip""#, r"C:\new folder\архив.zip", Some(true)),
            (r"int:D:\archive", r"D:\archive.zip", Some(false)),
            (r"lha:E:\older", r"E:\older.lzh", Some(true)),
            (r"E:\work\name.7z", r"E:\work\name.7z", None),
        ] {
            assert_eq!(pack_target(input), (PathBuf::from(expected), external));
        }
    }

    #[test]
    fn modal_uses_the_shared_scroll_track_when_its_content_overflows() {
        use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Shape, vec2};

        for pal in [Palette::light(), Palette::dark()] {
            let ctx = Context::default();
            ctx.set_visuals(pal.visuals());
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            let draw = |height, events| {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, height));
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |_| {
                    modal(&ctx, "test-dialog-scrollbar", "Test dialog", &pal, 440.0, |ui| {
                        for row in 0..28 {
                            ui.label(format!("Field {row}"));
                        }
                        buttons(ui, &["OK"], Some(0))
                    });
                });
                frame.textures_delta.clear();
                frame
            };
            let track = |frame: &egui::FullOutput, color| frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Rect(shape) if shape.fill == color && shape.rect.width() <= crate::ui::COMPACT_SCROLL_W + 1.0
                    && shape.rect.height() > 20.0 => Some(shape.rect),
                _ => None,
            });
            let visible = |frame: &egui::FullOutput, label| frame.shapes.iter().any(|clipped| match &clipped.shape {
                Shape::Text(text) => text.galley.text() == label && clipped.clip_rect.contains(text.pos + text.galley.size() * 0.5),
                _ => false,
            });
            let short = 230.0;
            draw(short, vec![]);
            let frame = draw(short, vec![]);
            let rail = track(&frame, pal.scrollbar_track).unwrap();
            let thumb = track(&frame, pal.scrollbar_thumb).unwrap();
            assert!(rail.contains_rect(thumb));
            assert!(visible(&frame, "Field 0"));
            assert!(!visible(&frame, "Field 27"));

            let from = thumb.center();
            let to = rail.center_bottom() + vec2(0.0, 8.0);
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            draw(short, vec![Event::PointerMoved(from)]);
            draw(short, vec![button(from, true)]);
            draw(short, vec![Event::PointerMoved(to)]);
            draw(short, vec![button(to, false)]);
            let frame = draw(short, vec![]);
            assert!(visible(&frame, "Field 27"));
            assert!(visible(&frame, "OK"));

            draw(820.0, vec![]);
            let frame = draw(820.0, vec![]);
            assert!(track(&frame, pal.scrollbar_track).is_none());
            assert!(visible(&frame, "Field 0"));
            assert!(visible(&frame, "Field 27"));
        }
    }

    #[test]
    fn administrator_retry_requires_an_explicit_choice() {
        for (arrow, key, expected) in [
            (false, Key::Enter, Decision::Cancel),
            (true, Key::Escape, Decision::Cancel),
            (true, Key::Enter, Decision::AsAdministrator),
        ] {
            let ctx = Context::default();
            let draw = |key: Option<Key>| {
                let mut choice = None;
                let events = key.into_iter().map(|key| egui::Event::Key {
                    key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }).collect();
                let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| {
                    choice = admin_prompt(&ctx, &Palette::light(), "Create folder", None);
                });
                frame.textures_delta.clear();
                choice
            };
            assert_eq!(draw(None), None);
            assert_eq!(draw(None), None);
            if arrow {
                assert_eq!(draw(Some(Key::ArrowRight)), None);
            }
            assert_eq!(draw(Some(key)), Some(expected));
        }
    }

    #[test]
    fn pressing_shift_after_confirming_does_not_bypass_the_recycle_bin() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let ctx = Context::default();
        let draw = |events| {
            let mut observed = None;
            let mut frame = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                let response = ui.button("Yes");
                let shift = response.clicked().then(|| shift_on_confirmation(ui, &response));
                observed = Some((response.rect.center(), shift));
            });
            frame.textures_delta.clear();
            observed.unwrap()
        };
        let (yes, _) = draw(vec![]);
        let button = |pressed| Event::PointerButton { pos: yes, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        draw(vec![Event::PointerMoved(yes), button(true)]);
        let (_, shift) = draw(vec![button(false), Event::ModifiersChanged(Modifiers::SHIFT)]);
        assert_eq!(shift, Some(false));
    }
}
