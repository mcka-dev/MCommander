//! Background file operations with progress, overwrite prompts and cancel.
//!
//! A job runs on its own thread. The UI polls [`Job::progress`] every frame
//! and answers overwrite prompts through [`Job::decide`]. Transfers to and
//! from FTP/SFTP servers live in [`remote`].

pub(crate) mod extraction;
mod deferred;
mod delete;
mod ntfs;
mod remote;

use crate::archive::{self, AddItem, ArchiveIndex};
use crate::mask::apply_rename_mask;
use crate::win::file_operation::{Action, CopyItem};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Fs(PathBuf),
    Archive { archive: PathBuf, inner: String, is_dir: bool },
    /// A file or directory on a server. Deleting a link removes the link only.
    Remote { conn: Arc<crate::remote::Connection>, path: String, is_dir: bool, is_link: bool, size: u64, modified: Option<SystemTime> },
}

impl Source {
    pub fn name(&self) -> String {
        match self {
            Source::Fs(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            Source::Archive { inner, .. } => inner.rsplit('/').next().unwrap_or(inner).to_string(),
            Source::Remote { path, .. } => crate::remote::split(path).map(|(_, n)| n).unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dest {
    Dir(PathBuf),
    Archive { archive: PathBuf, inner: String },
    /// A directory on a server.
    Remote { conn: Arc<crate::remote::Connection>, dir: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpKind {
    CreateDir(PathBuf),
    CreateDirs(Vec<PathBuf>),
    Rename(PathBuf, PathBuf),
    CreateShortcuts,
    Copy,
    CopyWithPermissions { verify: bool, rules: Option<Box<TransferRules>> },
    /// Clipboard copies into the source directory get an unused sibling name.
    Paste,
    /// Copy, overwriting existing targets without asking (temporary copies
    /// for viewing, uploading an edited file back).
    CopyReplace,
    WebDownload(crate::remote::web_download::Download),
    QueueDelay(u32),
    Move,
    VerifiedTransfer { moving: bool },
    FilteredTransfer { moving: bool, verify: bool, rules: Box<TransferRules> },
    Delete { recycle: bool },
    Pack { archive: PathBuf, move_files: bool, settings: archive::PackSettings },
    Unpack { separate: bool, paths: bool, overwrite: bool, code_page: Option<u32> },
    /// Copy individual files to exact targets, overwriting (directory sync).
    CopyPairs(crate::sync::SyncPlan),
}

#[derive(Clone, Debug)]
pub struct OpRequest {
    pub kind: OpKind,
    pub sources: Vec<Source>,
    pub dest: Option<Dest>,
    /// Target name mask for top-level items (`*.*` keeps names).
    pub mask: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferRules {
    pub spec: String,
    pub preset: Option<crate::search::Preset>,
    pub(crate) plugins: Vec<crate::plugins::Plugin>,
    pub relative_to: Option<PathBuf>,
    pub(crate) ignored: Arc<crate::ignore_list::IgnoreList>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    AsAdministrator,
    VolumeFolder(PathBuf),
    Overwrite,
    OverwriteAll,
    ConfirmChange { change: Change, path: String },
    ConfirmAll { change: Change, path: String },
    OverwriteOlder,
    OverwriteOlderOrEqual,
    CopyLarger,
    CopySmaller,
    Skip,
    SkipAll,
    AutoRename,
    AutoRenameAll,
    RenameCopied(String),
    RenameExisting(String),
    AutoRenameExisting,
    RenameOlderExisting,
    Append,
    Resume,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct Conflict {
    pub target: String,
    pub src_size: u64,
    pub src_time: Option<SystemTime>,
    pub dst_size: u64,
    pub dst_time: Option<SystemTime>,
    pub local_files: Option<[PathBuf; 2]>,
    pub allow_append: bool,
    pub allow_rename_existing: bool,
    pub allow_resume: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Replace,
    Copy,
    Move,
    Delete { recycle: bool, nonempty: bool },
}

impl Change {
    pub(crate) fn is_protected_delete(self) -> bool {
        matches!(self, Self::Delete { nonempty: false, .. })
    }
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub title: String,
    pub counting: bool,
    pub current: String,
    pub target: String,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub cur_done: u64,
    pub cur_total: u64,
    pub conflict: Option<Conflict>,
    pub(crate) conflict_entries: Option<Arc<[crate::vfs::FileEntry; 2]>>,
    pub(crate) confirmation: Option<(Change, String)>,
    pub(crate) confirmation_attrs: u32,
    pub(crate) folder_changed: bool,
    pub(crate) volume: Option<crate::plugins::packer::VolumePrompt>,
    pub admin_request: Option<String>,
    pub shell_active: bool,
    pub errors: Vec<String>,
    pub finished: bool,
    pub cancelled: bool,
    pub started: Instant,
    /// Names of top-level sources that were fully processed (to unselect them).
    pub done_sources: Vec<String>,
    pub(crate) transfer_skipped: bool,
    pub(crate) overwrite_mode: OverwriteMode,
}

struct Shared {
    progress: Mutex<Progress>,
    cancel: Arc<crate::remote::Cancellation>,
    decision: Mutex<Option<Decision>>,
    cv: Condvar,
    last_repaint: AtomicU64,
}

pub struct Job {
    pub id: u64,
    pub background: bool,
    pub log_categories: u16,
    pub(crate) quiet_error: bool,
    chain_sources: Option<usize>,
    pub(crate) ftp_connections: Vec<u64>,
    control: Option<Arc<crate::transfer_queue::Control>>,
    shared: Arc<Shared>,
}

impl Job {
    #[cfg(test)]
    pub fn start(id: u64, request: OpRequest, ctx: egui::Context, owner: Option<windows::Win32::Foundation::HWND>) -> Job {
        Self::start_controlled(id, request, ctx, owner, None, CopyPolicy::default())
    }

    pub(crate) fn start_controlled(id: u64, request: OpRequest, ctx: egui::Context, owner: Option<windows::Win32::Foundation::HWND>,
        control: Option<Arc<crate::transfer_queue::Control>>, copy_policy: CopyPolicy,
    ) -> Job {
        let log_categories = crate::operation_log::categories(&request);
        let ftp_connections = request.sources.iter().filter_map(|source| match source {
            Source::Remote { conn, .. } if conn.params.protocol.is_ftp() => Some(conn.id),
            _ => None,
        }).chain(request.dest.iter().chain(&copy_policy.transfer.additional_targets).filter_map(|dest| match dest {
            Dest::Remote { conn, .. } if conn.params.protocol.is_ftp() => Some(conn.id),
            _ => None,
        })).collect();
        let chain_sources = matches!(&request.kind,
            OpKind::Copy | OpKind::CopyWithPermissions { .. } | OpKind::Paste | OpKind::CopyReplace | OpKind::CreateShortcuts
                | OpKind::Move | OpKind::VerifiedTransfer { .. } | OpKind::FilteredTransfer { .. }
                | OpKind::Delete { .. }
        ).then_some(request.sources.len());
        let title = match &request.kind {
            OpKind::CreateDir(_) | OpKind::CreateDirs(_) => "Creating folder",
            OpKind::Rename(..) => "Renaming",
            OpKind::CreateShortcuts => "Creating shortcuts",
            OpKind::Copy | OpKind::CopyWithPermissions { .. } | OpKind::Paste | OpKind::CopyReplace | OpKind::VerifiedTransfer { moving: false }
                | OpKind::FilteredTransfer { moving: false, .. } => "Copying",
            OpKind::Move | OpKind::VerifiedTransfer { moving: true } | OpKind::FilteredTransfer { moving: true, .. } => "Moving",
            OpKind::WebDownload(_) => "Downloading",
            OpKind::QueueDelay(_) => "Waiting",
            OpKind::Delete { .. } => "Deleting",
            OpKind::Pack { .. } => "Packing",
            OpKind::Unpack { .. } => "Unpacking",
            OpKind::CopyPairs(_) => "Synchronizing",
        };
        let shared = Arc::new(Shared {
            progress: Mutex::new(Progress {
                title: title.to_string(),
                counting: true,
                current: String::new(),
                target: String::new(),
                files_done: 0,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                cur_done: 0,
                cur_total: 0,
                conflict: None,
                conflict_entries: None,
                confirmation: None,
                confirmation_attrs: 0,
                folder_changed: false,
                volume: None,
                admin_request: None,
                shell_active: false,
                errors: Vec::new(),
                finished: false,
                cancelled: false,
                started: Instant::now(),
                done_sources: Vec::new(),
                transfer_skipped: false,
                overwrite_mode: OverwriteMode::Ask,
            }),
            cancel: Arc::default(),
            decision: Mutex::new(None),
            cv: Condvar::new(),
            last_repaint: AtomicU64::new(0),
        });
        let worker = Worker {
            approved: Vec::new(),
            skipped_delete_attrs: Vec::new(),
            confirm_sources: matches!(request.kind, OpKind::Copy | OpKind::Move | OpKind::Paste
                | OpKind::CopyWithPermissions { .. } | OpKind::FilteredTransfer { .. } | OpKind::VerifiedTransfer { .. })
                && copy_policy.confirm_protected_overwrite && !copy_policy.transfer.overwrite_protected,
            protected_trees: HashSet::new(),
            deferred: None,
            pending_copies: matches!(request.kind, OpKind::Copy | OpKind::Paste).then(Vec::new),
            owner: owner.map_or(0, |hwnd| hwnd.0 as isize),
            sh: shared.clone(),
            ctx,
            overwrite_mode: copy_policy.transfer.overwrite.unwrap_or_else(|| {
                if matches!(request.kind, OpKind::CopyReplace | OpKind::Unpack { overwrite: true, .. }) {
                    OverwriteMode::Replace
                } else {
                    OverwriteMode::Ask
                }
            }),
            verify: matches!(request.kind, OpKind::VerifiedTransfer { .. } | OpKind::FilteredTransfer { verify: true, .. }
                | OpKind::CopyWithPermissions { verify: true, .. }),
            copy_permissions: matches!(request.kind, OpKind::CopyWithPermissions { .. }),
            copy_audit: false,
            started: Instant::now(),
            control: control.clone(),
            copy_policy,
        };
        let req = request;
        std::thread::Builder::new()
            .name(format!("job-{id}"))
            .spawn(move || worker.run(req))
            .expect("spawn job thread");
        Job { id, background: control.is_some(), log_categories, quiet_error: false, chain_sources, ftp_connections, control, shared }
    }

    pub(crate) fn completed_chain_step(&self, progress: &Progress) -> bool {
        !progress.cancelled && progress.errors.is_empty() && !progress.transfer_skipped
            && self.chain_sources.is_none_or(|count| count > 0 && progress.done_sources.len() >= count)
    }

    pub fn progress(&self) -> Progress {
        self.shared.progress.lock().unwrap().clone()
    }

    pub fn decide(&self, d: Decision) {
        *self.shared.decision.lock().unwrap() = Some(d);
        self.shared.cv.notify_all();
    }

    pub fn cancel(&self) {
        self.shared.cancel.cancel();
        if let Some(control) = &self.control {
            control.wake();
        }
        self.decide(Decision::Cancel);
    }

    pub fn is_cancelling(&self) -> bool {
        self.shared.cancel.is_cancelled()
    }
}

#[derive(PartialEq)]
enum Resolution {
    Write(Option<FileStamp>),
    Skip,
    RenameTo(PathBuf),
    Append,
    Displace(DisplacedFile),
    Cancel,
}

/// The answer to "target exists" independent of where the target lives.
#[derive(PartialEq)]
enum Choice {
    Write,
    Skip,
    Rename,
    RenameCopied(String),
    Displace(Option<String>),
    Append,
    Resume,
    Cancel,
}

#[derive(PartialEq)]
struct DisplacedFile {
    backup: PathBuf,
    previous: (u64, u64, u64, u32),
}

type FileStamp = (u64, u64, u64, u32);

fn file_stamp(meta: &std::fs::Metadata) -> FileStamp {
    use std::os::windows::fs::MetadataExt;
    (meta.file_size(), meta.creation_time(), meta.last_write_time(), meta.file_attributes())
}

pub(crate) struct MoveSource {
    path: PathBuf,
    stamp: (u64, u64, u64, u32),
    directory: bool,
    media_identity: Option<(u32, u32, u32)>,
}

impl MoveSource {
    pub(crate) fn capture(path: &Path) -> R<Self> {
        let meta = path.symlink_metadata().map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_metadata(path, &meta, None)
    }

    fn capture_for_media_swap(path: &Path) -> R<Self> {
        let capture = || -> std::io::Result<_> {
            let file = Self::open_for_media_swap(path, false)?;
            Ok((file.metadata()?, Self::media_identity(&file)?))
        };
        let (meta, identity) = capture().map_err(|error| format!("{}: {error}", path.display()))?;
        Self::from_metadata(path, &meta, Some(identity))
    }

    fn from_metadata(path: &Path, meta: &std::fs::Metadata, media_identity: Option<(u32, u32, u32)>) -> R<Self> {
        if crate::safe_output::is_reparse(meta) { return Err(format!("Cannot move a link: {}", path.display())); }
        Ok(Self { path: path.into(), stamp: file_stamp(meta), directory: meta.is_dir(), media_identity })
    }

    pub(crate) fn remove_unchanged(&self) -> R<()> {
        let path = &self.path;
        let error = |e| format!("{}: {e}", path.display());
        let file = self.media_identity.map(|_| Self::open_for_media_swap(path, true)).transpose().map_err(error)?;
        let meta = file.as_ref().map_or_else(|| path.symlink_metadata(), std::fs::File::metadata).map_err(error)?;
        let identity = file.as_ref().map(Self::media_identity).transpose().map_err(error)?;
        if crate::safe_output::is_reparse(&meta) || meta.is_dir() != self.directory ||
            identity != self.media_identity || (!self.directory && file_stamp(&meta) != self.stamp) {
            return Err(format!("{} changed during transfer and was kept.", path.display()));
        }
        match file {
            Some(file) => crate::safe_output::remove_open(&file),
            None if self.directory => std::fs::remove_dir(path),
            None => std::fs::remove_file(path),
        }.map_err(error)
    }

    fn open_for_media_swap(path: &Path, delete: bool) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
        };
        let access = FILE_READ_ATTRIBUTES.0 | if delete { DELETE.0 } else { 0 };
        std::fs::File::options()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(path)
    }

    fn media_identity(file: &std::fs::File) -> std::io::Result<(u32, u32, u32)> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::GetFileInformationByHandle};
        let mut info = Default::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(std::io::Error::from)?;
        if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
            return Err(std::io::Error::other("Windows could not identify the source file for a safe move."));
        }
        Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }
}

enum Publication {
    Replace,
    ReplaceChecked(FileStamp),
    New,
    KeepPrevious(DisplacedFile),
}

impl Publication {
    fn for_destination(expected: Option<FileStamp>) -> Self {
        expected.map_or(Self::New, Self::ReplaceChecked)
    }

    fn check(&self, path: &Path) -> std::io::Result<()> {
        if let Self::ReplaceChecked(expected) = *self
            && !path.symlink_metadata().is_ok_and(|meta| file_stamp(&meta) == expected)
        {
            return Err(std::io::Error::other("The destination changed after the conflict was resolved"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OverwriteMode {
    KeepQueueChoice,
    #[default]
    Ask,
    Replace,
    Skip,
    Older,
    RenameCopied,
    RenameTarget,
    Larger,
    Smaller,
    RenameOlder,
    OlderOrEqual,
}

impl OverwriteMode {
    pub(crate) fn from_command(number: u8) -> Option<Self> {
        [
            Self::KeepQueueChoice, Self::Ask, Self::Replace, Self::Skip, Self::Older,
            Self::RenameCopied, Self::RenameTarget, Self::Larger, Self::Smaller, Self::RenameOlder,
        ].get(usize::from(number)).copied()
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::KeepQueueChoice => "Keep the queue's choice",
            Self::Ask => "Ask before replacing",
            Self::Replace => "Replace all",
            Self::Skip => "Skip existing files",
            Self::Older => "Replace older files",
            Self::RenameCopied => "Rename the incoming file",
            Self::RenameTarget => "Rename the existing file",
            Self::Larger => "Copy larger files",
            Self::Smaller => "Copy smaller files",
            Self::RenameOlder => "Rename older existing files",
            Self::OlderOrEqual => "Replace older or equally dated files",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransferBehavior {
    pub overwrite: Option<OverwriteMode>,
    pub skip_unreadable: bool,
    pub resume_download: bool,
    pub overwrite_protected: bool,
    pub selected_target_folders: bool,
    pub additional_targets: Vec<Dest>,
}

#[derive(Clone)]
pub(crate) struct CopyPolicy {
    pub preserve_folder_times: bool,
    pub unbuffered_large_copy: bool,
    pub copy_file_comments: bool,
    pub confirm_protected_overwrite: bool,
    pub confirm_protected_delete: bool,
    pub confirm_nonempty_delete: bool,
    pub packers: crate::plugins::packer::Packers,
    pub external_packers: archive::external::Profiles,
    pub transfer: TransferBehavior,
}

impl Default for CopyPolicy {
    fn default() -> Self {
        Self { preserve_folder_times: true, unbuffered_large_copy: false, copy_file_comments: false,
            confirm_protected_overwrite: true, confirm_protected_delete: true,
            confirm_nonempty_delete: true, packers: Default::default(), external_packers: Default::default(),
            transfer: TransferBehavior::default() }
    }
}

struct Worker {
    approved: Vec<(Change, u32)>,
    skipped_delete_attrs: Vec<u32>,
    confirm_sources: bool,
    protected_trees: HashSet<PathBuf>,
    deferred: Option<Vec<deferred::Transfer>>,
    pending_copies: Option<Vec<CopyItem>>,
    owner: isize,
    sh: Arc<Shared>,
    ctx: egui::Context,
    overwrite_mode: OverwriteMode,
    verify: bool,
    copy_permissions: bool,
    copy_audit: bool,
    started: Instant,
    control: Option<Arc<crate::transfer_queue::Control>>,
    copy_policy: CopyPolicy,
}

type R<T> = Result<T, String>;

const CANCELLED: &str = "\u{0}cancelled";

impl Worker {
    fn hold_transfer(&self, bytes: u64) {
        if let Some(control) = &self.control {
            control.hold(bytes, &self.sh.cancel);
        }
    }

    fn cancelled(&self) -> bool {
        self.sh.cancel.is_cancelled()
    }

    fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.sh.progress.lock().unwrap());
        // Throttle repaints to ~30 per second.
        let now = self.started.elapsed().as_millis() as u64;
        let last = self.sh.last_repaint.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= 33 {
            self.sh.last_repaint.store(now, Ordering::Relaxed);
            self.ctx.request_repaint();
        }
    }

    fn error(&self, msg: String) {
        if !self.cancelled() {
            self.update(|p| p.errors.push(msg));
        }
    }

    fn run(mut self, mut req: OpRequest) {
        self.hold_transfer(0);
        let result = if self.copy_policy.transfer.additional_targets.is_empty() {
            self.perform(&req)
        } else {
            let targets = std::mem::take(&mut self.copy_policy.transfer.additional_targets);
            self.run_selected_destinations(&mut req, targets)
        };
        let cancelled = self.cancelled() || matches!(&result, Err(e) if e == CANCELLED);
        if let Err(e) = result {
            if e != CANCELLED {
                self.error(e);
            }
        }
        self.update(|p| {
            p.finished = true;
            p.cancelled = cancelled;
            p.overwrite_mode = self.overwrite_mode;
            p.conflict = None;
            p.volume = None;
            p.admin_request = None;
        });
        self.ctx.request_repaint();
    }

    fn run_selected_destinations(&mut self, req: &mut OpRequest, targets: Vec<Dest>) -> R<()> {
        let count = targets.len() + 1;
        let mut targets = targets.into_iter();
        let mut completed: Option<Vec<String>> = None;
        for index in 0..count {
            self.update(|p| {
                p.title = format!("Copying to folder {} of {count}", index + 1);
                p.counting = true;
                p.files_done = 0;
                p.bytes_done = 0;
            });
            let result = self.perform(req);
            let mut rows = Vec::new();
            self.update(|p| rows = std::mem::take(&mut p.done_sources));
            if let Some(previous) = &mut completed {
                previous.retain(|name| rows.contains(name));
            } else {
                completed = Some(rows);
            }
            if result.is_err() || !self.sh.progress.lock().unwrap().errors.is_empty() {
                return result;
            }
            req.dest = targets.next();
        }
        self.update(|p| p.done_sources = completed.unwrap_or_default());
        Ok(())
    }

    fn perform(&mut self, req: &OpRequest) -> R<()> {
        if self.cancelled() { return Err(CANCELLED.into()); }
        if self.copy_policy.transfer.selected_target_folders
            && let Some(Dest::Dir(path)) = &req.dest
            && (!path.is_dir() || !path.canonicalize().is_ok_and(|current| current == *path))
        {
            return Err(format!("The selected destination folder changed: {}", path.display()));
        }
        if self.copy_policy.transfer.selected_target_folders && let Some(Dest::Dir(path)) = &req.dest {
            for source in &req.sources {
                if let Source::Fs(source) = source && source.is_dir()
                    && source.canonicalize().is_ok_and(|source| is_inside(path, &source))
                {
                    return Err(format!("Cannot copy a folder into itself: {}", path.display()));
                }
            }
        }
        match &req.kind {
            OpKind::CreateDir(path) => self.create_dir(path),
            OpKind::CreateDirs(paths) => {
                self.update(|p| {
                    p.counting = false;
                    p.files_total = paths.len() as u64;
                });
                paths.iter().try_for_each(|path| {
                    if self.cancelled() { return Err(CANCELLED.into()); }
                    self.create_dir(path)?;
                    self.update(|p| p.files_done += 1);
                    Ok(())
                })
            }
            OpKind::Rename(from, to) => {
                let comment = self.transfer_comment(from, true);
                self.retry_denied(crate::safe_output::move_new(from, to), Action::Move(from, to)).map(|()| {
                    self.finish_comment(comment, to, true);
                })
            }
            OpKind::CreateShortcuts => self.create_shortcuts(req),
            OpKind::Copy | OpKind::Paste | OpKind::CopyReplace | OpKind::Move => self.run_transfer(req, req.kind == OpKind::Move),
            OpKind::WebDownload(download) => self.download_web(download),
            OpKind::QueueDelay(milliseconds) => {
                self.update(|progress| progress.counting = false);
                let until = Instant::now() + std::time::Duration::from_millis(u64::from(*milliseconds));
                while !self.cancelled() && Instant::now() < until {
                    std::thread::sleep(until.saturating_duration_since(Instant::now()).min(std::time::Duration::from_millis(25)));
                }
                if self.cancelled() { Err(CANCELLED.into()) } else { Ok(()) }
            }
            OpKind::VerifiedTransfer { moving } => self.run_transfer(req, *moving),
            OpKind::CopyWithPermissions { rules, .. } => self.run_secure_transfer(req, rules.as_deref()),
            OpKind::FilteredTransfer { moving, rules, .. } => self.run_filtered_transfer(req, *moving, rules),
            OpKind::Delete { recycle } => self.run_delete(&req.sources, *recycle),
            OpKind::Pack { archive, move_files, settings } => self.run_pack(&req.sources, archive, *move_files, settings),
            OpKind::Unpack { separate, paths, code_page, .. } => self.unpack(req, *separate, *paths, *code_page),
            OpKind::CopyPairs(pairs) => self.run_pairs(pairs),
        }
    }

    fn create_dir(&self, path: &Path) -> R<()> {
        self.retry_denied(std::fs::create_dir_all(path), Action::CreateDir(path))
    }

    fn create_shortcuts(&mut self, request: &OpRequest) -> R<()> {
        let Some(Dest::Dir(dir)) = &request.dest else { return Err("Choose a Windows shortcut destination.".into()); };
        let stage = tempfile::Builder::new().prefix("mc-shortcuts-").tempdir_in(dir).map_err(|error| error.to_string())?;
        self.update(|p| { p.counting = false; p.files_total = request.sources.len() as u64; });
        for (index, source) in request.sources.iter().enumerate() {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let Source::Fs(source) = source else { return Err("Select Windows files or folders for shortcuts.".into()); };
            if !source.exists() { return Err(format!("The shortcut source is unavailable: {}", source.display())); }
            let name = source.file_name().and_then(|name| name.to_str()).ok_or("Invalid shortcut source name.")?;
            let mask = if request.mask.to_ascii_lowercase().ends_with(".lnk") {
                let mask = &request.mask[..request.mask.len() - 4];
                if mask == "*" { "*." } else { mask }
            } else {
                &request.mask
            };
            let renamed = format!("{}.lnk", apply_rename_mask(mask, name));
            if !crate::vfs::valid_file_name(&renamed) { return Err(format!("Invalid shortcut name: {renamed}")); }
            let mut final_path = dir.join(renamed);
            let staged = stage.path().join(format!("{index}.lnk"));
            crate::win::create_shortcut(source, &staged).map_err(|error| error.to_string())?;
            let metadata = staged.metadata().map_err(|error| error.to_string())?;
            let publication = match self.resolve(&final_path, metadata.len(), metadata.modified().ok()) {
                Resolution::Write(stamp) => Publication::for_destination(stamp),
                Resolution::Skip => { self.skip_file(0); continue; }
                Resolution::RenameTo(path) if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) => {
                    final_path = path;
                    Publication::New
                }
                Resolution::Displace(previous) => Publication::KeepPrevious(previous),
                Resolution::Cancel => return Err(CANCELLED.into()),
                _ => return Err("A Windows shortcut must have the .lnk extension.".into()),
            };
            if self.cancelled() { return Err(CANCELLED.into()); }
            publish_copy(&final_path, publication, |replace| if replace { std::fs::rename(&staged, &final_path) }
                else { crate::safe_output::move_new(&staged, &final_path) })
                .map_err(|error| format!("{}: {error}", final_path.display()))?;
            self.update(|p| { p.files_done += 1; p.done_sources.push(name.to_owned()); });
        }
        Ok(())
    }

    fn download_web(&mut self, download: &crate::remote::web_download::Download) -> R<()> {
        let target = &download.target;
        let error = |e: std::io::Error| format!("{} · {e}", target.display());
        let existing = match target.symlink_metadata() {
            Ok(meta) if meta.is_file() && !crate::safe_output::is_reparse(&meta) => Some(file_stamp(&meta)),
            Ok(_) => return Err(format!("{} is not a regular file.", target.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(error(e)),
        };
        let (target, expected, publication) = if let Some(stamp) = existing {
            match self.resolve_local(None, target, 0, None, false) {
                Resolution::Write(_) => (target.clone(), Some(stamp), Publication::Replace),
                Resolution::RenameTo(path) => (path, None, Publication::New),
                Resolution::Displace(previous) => (target.clone(), Some(stamp), Publication::KeepPrevious(previous)),
                Resolution::Skip => return Ok(()),
                _ => return Err(CANCELLED.into()),
            }
        } else {
            (target.clone(), None, Publication::New)
        };
        let error = |e: std::io::Error| format!("{} · {e}", target.display());
        let parent = target.parent().ok_or("The destination has no parent folder.")?;
        self.update(|p| {
            p.counting = false;
            p.files_total = 1;
            p.current = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
            p.target = target.display().to_string();
        });
        self.hold_transfer(0);
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        std::fs::create_dir_all(parent).map_err(error)?;
        let result = prepare_copy_to(&target, self.sh.cancel.flag(), publication, |temp| {
            let mut out = std::fs::File::create(temp)?;
            download.stream(&mut out, self.sh.cancel.flag(), |chunk, total| {
                self.hold_transfer(chunk);
                self.update(|p| {
                    p.cur_done += chunk;
                    p.bytes_done += chunk;
                    p.cur_total = total.unwrap_or_default();
                    p.bytes_total = p.cur_total;
                });
            })?;
            out.sync_all()?;
            if expected.is_some_and(|stamp| !target.symlink_metadata()
                .is_ok_and(|meta| !crate::safe_output::is_reparse(&meta) && file_stamp(&meta) == stamp))
            {
                return Err(std::io::Error::other("The destination changed during the download."));
            }
            Ok(())
        });
        if let Err(failure) = result {
            return Err(if self.cancelled() { CANCELLED.into() } else { error(failure) });
        }
        self.update(|p| p.files_done = 1);
        Ok(())
    }

    fn transfer_comment(&self, source: &Path, enabled: bool) -> Option<crate::comments::Transfer> {
        if !enabled {
            return None;
        }
        crate::comments::Transfer::read(source).unwrap_or_else(|error| {
            self.error(format!("Could not read the comment for {}. {error}", source.display()));
            None
        })
    }

    fn finish_comment(&self, comment: Option<crate::comments::Transfer>, target: &Path, moving: bool) {
        if let Some(comment) = comment && let Err(error) = comment.finish(target, moving) {
            self.error(format!("Could not transfer the comment for {}. {error}", target.display()));
        }
    }

    fn retry_denied(&self, result: std::io::Result<()>, action: Action<'_>) -> R<()> {
        self.retry_checked(result, action, || Ok(()))
    }

    fn retry_checked(&self, result: std::io::Result<()>, action: Action<'_>, check: impl FnOnce() -> std::io::Result<()>) -> R<()> {
        let Err(error) = result else { return Ok(()) };
        if self.cancelled() || error.kind() == std::io::ErrorKind::Interrupted {
            return Err(CANCELLED.into());
        }
        if !action.can_retry(&error) {
            return Err(format!("{}\n{error}", action.description()));
        }
        *self.sh.decision.lock().unwrap() = None;
        self.update(|p| p.admin_request = Some(action.description()));
        let approved = self.wait_decision() == Decision::AsAdministrator && !self.cancelled();
        self.update(|p| {
            p.admin_request = None;
            p.shell_active = approved;
        });
        self.ctx.request_repaint();
        if !approved {
            return Err(CANCELLED.into());
        }
        let result = check().and_then(|_| action.perform(self.owner, true));
        self.update(|p| p.shell_active = false);
        result.map_err(|e| match e.kind() {
            std::io::ErrorKind::Interrupted => CANCELLED.into(),
            _ => format!("{}\n{e}", action.description()),
        })
    }

    fn wait_decision(&self) -> Decision {
        self.ctx.request_repaint();
        let mut guard = self.sh.decision.lock().unwrap();
        while guard.is_none() && !self.cancelled() {
            guard = self.sh.cv.wait(guard).unwrap();
        }
        guard.take().unwrap_or(Decision::Cancel)
    }

    fn confirm_change(&mut self, change: Change, path: &Path, snapshot: &std::fs::Metadata) -> R<bool> {
        Ok(self.confirm_stamp(change, path, file_stamp(snapshot))?.is_some())
    }

    fn confirm_stamp(&mut self, change: Change, path: &Path, mut stamp: FileStamp) -> R<Option<FileStamp>> {
        let attrs = stamp.3 & deferred::PROTECTED;
        if change.is_protected_delete() && self.skipped_delete_attrs.contains(&attrs) {
            return Ok(None);
        }
        let display = path.display().to_string();
        let mut changed = false;
        loop {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let mut all = false;
            if changed || !self.approved.contains(&(change, attrs)) {
                *self.sh.decision.lock().unwrap() = None;
                self.update(|p| {
                    p.confirmation = Some((change, display.clone()));
                    p.confirmation_attrs = attrs;
                    p.folder_changed = changed;
                });
                let decision = self.wait_decision();
                self.update(|p| p.confirmation = None);
                if self.cancelled() || decision == Decision::Cancel { return Err(CANCELLED.into()); }
                if change.is_protected_delete() && decision == Decision::SkipAll {
                    self.skipped_delete_attrs.push(attrs);
                }
                all = matches!(decision, Decision::ConfirmAll { .. });
                if !matches!(decision, Decision::ConfirmChange { change: requested, path }
                    | Decision::ConfirmAll { change: requested, path } if change == requested && display == path)
                {
                    self.update(|p| p.transfer_skipped = true);
                    return Ok(None);
                }
            }
            if let Ok(current) = path.symlink_metadata() {
                let now = file_stamp(&current);
                if now == stamp {
                    if all && !self.approved.contains(&(change, attrs)) { self.approved.push((change, attrs)); }
                    return Ok(Some(stamp));
                }
                // A folder receiving a new file needs fresh consent for its new contents.
                if matches!(change, Change::Delete { nonempty: true, .. }) && current.is_dir()
                    && !crate::safe_output::is_reparse(&current) && now.1 == stamp.1 && now.3 == stamp.3
                {
                    stamp = now;
                    changed = true;
                    continue;
                }
            }
            return Err(format!("The item changed and was kept: {}", path.display()));
        }
    }

    fn item_done(&self, result: R<()>) -> R<bool> {
        match result {
            Ok(()) => Ok(true),
            Err(e) if e == CANCELLED => Err(e),
            Err(e) => {
                self.error(e);
                Ok(false)
            }
        }
    }

    fn open_archive(&self, path: &Path, code_page: Option<u32>) -> R<archive::ArchiveIndex> {
        self.copy_policy.packers.open_cancellable(path, code_page, self.sh.cancel.flag())
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::Interrupted {
                    CANCELLED.into()
                } else {
                    format!("{}: {error}", path.display())
                }
            })
    }

    // ---- counting ------------------------------------------------------

    fn count_fs(&self, paths: &[PathBuf]) -> (u64, u64) {
        self.count_with(paths, |_, _| {})
    }

    fn count_with(&self, paths: &[PathBuf], mut visit: impl FnMut(&Path, &std::fs::Metadata)) -> (u64, u64) {
        let (mut files, mut bytes) = (0u64, 0u64);
        let mut stack: Vec<PathBuf> = paths.to_vec();
        while let Some(p) = stack.pop() {
            if self.cancelled() {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            visit(&p, &meta);
            if meta.is_dir() && !crate::safe_output::is_reparse(&meta) {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    stack.extend(rd.flatten().map(|e| crate::vfs::exact_path(e.path())));
                }
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
        (files, bytes)
    }

    // ---- conflicts -----------------------------------------------------

    fn resolve(&mut self, target: &Path, src_size: u64, src_time: Option<SystemTime>) -> Resolution {
        self.resolve_local(None, target, src_size, src_time, false)
    }

    fn resolve_local(&mut self, source: Option<(&Path, &std::fs::Metadata)>, target: &Path, src_size: u64, src_time: Option<SystemTime>, allow_append: bool) -> Resolution {
        let dst = match target.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Resolution::Write(None),
            Err(error) => {
                self.error(format!("{}: {error}", target.display()));
                return Resolution::Skip;
            }
        };
        let allow_rename_existing = dst.is_file() && !crate::safe_output::is_reparse(&dst)
            && source.is_none_or(|(_, m)| m.is_file() && !crate::safe_output::is_reparse(m));
        let conflict = Conflict {
            target: target.to_string_lossy().into_owned(), src_size, src_time, dst_size: dst.len(), dst_time: dst.modified().ok(),
            local_files: source.map(|(path, _)| [target.to_owned(), path.to_owned()]),
            allow_append: allow_append && dst.is_file(),
            allow_rename_existing,
            allow_resume: false,
        };
        let choice = self.ask_conflict(conflict);
        if matches!(choice, Choice::Write | Choice::Displace(_) | Choice::Append)
            && let Some(rejected) = self.reject_local_replacement(target, &dst)
        {
            return rejected;
        }
        if !matches!(choice, Choice::Cancel | Choice::Skip)
            && let Some((path, original)) = source
            && !path.symlink_metadata().is_ok_and(|meta| file_stamp(&meta) == file_stamp(original))
        {
            self.error(format!("The source changed and was kept: {}", path.display()));
            return Resolution::Skip;
        }
        match choice {
            Choice::Write => Resolution::Write(Some(file_stamp(&dst))),
            Choice::Skip => Resolution::Skip,
            Choice::Rename => Resolution::RenameTo(unique_name(target)),
            Choice::RenameCopied(name) => {
                self.conflict_name(target, &name).map_or(Resolution::Skip, Resolution::RenameTo)
            }
            Choice::Displace(name) if allow_rename_existing => {
                let backup = match name {
                    Some(name) => self.conflict_name(target, &name),
                    None => Some(unique_name(target)),
                };
                backup.map_or(Resolution::Skip, |backup| Resolution::Displace(DisplacedFile { backup, previous: file_stamp(&dst) }))
            }
            Choice::Displace(_) => Resolution::Skip,
            Choice::Append if allow_append && dst.is_file() => Resolution::Append,
            Choice::Append | Choice::Resume => Resolution::Skip,
            Choice::Cancel => Resolution::Cancel,
        }
    }

    fn reject_local_replacement(&mut self, target: &Path, snapshot: &std::fs::Metadata) -> Option<Resolution> {
        use std::os::windows::fs::MetadataExt;
        if !target.symlink_metadata().is_ok_and(|current| file_stamp(&current) == file_stamp(snapshot)) {
            self.error(format!("The destination changed and was kept: {}", target.display()));
            return Some(Resolution::Skip);
        }
        if self.copy_policy.confirm_protected_overwrite && !self.copy_policy.transfer.overwrite_protected
            && snapshot.file_attributes() & deferred::PROTECTED != 0
        {
            match self.confirm_change(Change::Replace, target, snapshot) {
                Ok(true) => {}
                Ok(false) => return Some(Resolution::Skip),
                Err(error) if error == CANCELLED => return Some(Resolution::Cancel),
                Err(error) => {
                    self.error(error);
                    return Some(Resolution::Skip);
                }
            }
        }
        None
    }

    fn conflict_name(&self, target: &Path, name: &str) -> Option<PathBuf> {
        let path = target.with_file_name(name);
        if valid_renamed_component(name) && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            Some(path)
        } else {
            self.error(format!("The new file name is invalid or already exists: {name}"));
            None
        }
    }

    fn age_order(conflict: &Conflict) -> Option<std::cmp::Ordering> {
        if let Some([target, source]) = &conflict.local_files
            && let (Some(a), Some(b)) = (crate::win::file_version(source), crate::win::file_version(target))
            && a != b
        {
            return Some(a.cmp(&b));
        }
        Some(conflict.src_time?.cmp(&conflict.dst_time?))
    }

    /// Decides what to do with an existing target, asking the user unless an
    /// earlier "... all" answer applies.
    fn ask(&mut self, target: &str, src_size: u64, src_time: Option<SystemTime>, dst_size: u64, dst_time: Option<SystemTime>) -> Choice {
        self.ask_conflict(Conflict { target: target.to_owned(), src_size, src_time, dst_size, dst_time,
            local_files: None, allow_append: false, allow_rename_existing: false, allow_resume: false })
    }

    fn ask_conflict(&mut self, conflict: Conflict) -> Choice {
        let choice = self.conflict_choice(conflict);
        if choice == Choice::Skip {
            self.update(|p| p.transfer_skipped = true);
        }
        choice
    }

    fn conflict_choice(&mut self, conflict: Conflict) -> Choice {
        use OverwriteMode as Mode;
        if let Some(choice) = match self.overwrite_mode {
            Mode::Ask | Mode::KeepQueueChoice => None,
            Mode::Replace => Some(Choice::Write),
            Mode::Skip => Some(Choice::Skip),
            mode @ (Mode::Older | Mode::OlderOrEqual) => {
                let order = if self.copy_policy.transfer.overwrite == Some(Mode::Older) {
                    conflict.src_time.zip(conflict.dst_time).map(|(src, dst)| src.cmp(&dst))
                } else {
                    Self::age_order(&conflict)
                };
                Some(if order.is_some_and(|order| order.is_gt() || mode == Mode::OlderOrEqual && order.is_eq()) {
                    Choice::Write
                } else { Choice::Skip })
            }
            mode @ (Mode::Larger | Mode::Smaller) => {
                let order = conflict.src_size.cmp(&conflict.dst_size);
                Some(if mode == Mode::Larger && order.is_gt() || mode == Mode::Smaller && order.is_lt() {
                    Choice::Write
                } else { Choice::Skip })
            }
            Mode::RenameCopied => Some(Choice::Rename),
            mode @ (Mode::RenameTarget | Mode::RenameOlder) => Some(if conflict.allow_rename_existing
                && (mode == Mode::RenameTarget || conflict.src_time.zip(conflict.dst_time).is_some_and(|(src, dst)| src > dst))
            {
                Choice::Displace(None)
            } else {
                Choice::Skip
            }),
        } {
            return choice;
        }
        *self.sh.decision.lock().unwrap() = None;
        let entries = conflict.local_files.as_ref().and_then(|paths| {
            let mut rows: [crate::vfs::FileEntry; 2] = crate::vfs::list_results(paths).try_into().ok()?;
            for entry in &mut rows { entry.display = None; }
            Some(Arc::new(rows))
        });
        self.update(|p| {
            p.conflict_entries = entries;
            p.conflict = Some(conflict.clone());
        });
        let decision = self.wait_decision();
        self.update(|p| {
            p.conflict_entries = None;
            p.conflict = None;
        });
        match decision {
            Decision::Resume if conflict.allow_resume => Choice::Resume,
            Decision::Resume => Choice::Skip,
            Decision::Overwrite => Choice::Write,
            Decision::OverwriteAll => {
                self.overwrite_mode = Mode::Replace;
                Choice::Write
            }
            Decision::OverwriteOlder | Decision::OverwriteOlderOrEqual => {
                self.overwrite_mode = if decision == Decision::OverwriteOlderOrEqual { Mode::OlderOrEqual } else { Mode::Older };
                self.conflict_choice(conflict)
            }
            Decision::CopyLarger | Decision::CopySmaller => {
                self.overwrite_mode = if decision == Decision::CopyLarger { Mode::Larger } else { Mode::Smaller };
                self.conflict_choice(conflict)
            }
            Decision::Skip => Choice::Skip,
            Decision::SkipAll => {
                self.overwrite_mode = Mode::Skip;
                Choice::Skip
            }
            Decision::AutoRename => Choice::Rename,
            Decision::RenameCopied(name) => Choice::RenameCopied(name),
            Decision::RenameExisting(name) => Choice::Displace(Some(name)),
            Decision::AutoRenameExisting | Decision::RenameOlderExisting => {
                self.overwrite_mode = if decision == Decision::RenameOlderExisting { Mode::RenameOlder } else { Mode::RenameTarget };
                self.conflict_choice(conflict)
            }
            Decision::Append => Choice::Append,
            Decision::AutoRenameAll => {
                self.overwrite_mode = Mode::RenameCopied;
                Choice::Rename
            }
            Decision::Cancel | Decision::AsAdministrator | Decision::ConfirmChange { .. } | Decision::ConfirmAll { .. } | Decision::VolumeFolder(_) => Choice::Cancel,
        }
    }

    // ---- copy / move -----------------------------------------------------

    fn run_filtered_transfer(&mut self, req: &OpRequest, moving: bool, rules: &TransferRules) -> R<()> {
        let presets = rules.preset.as_ref().map(std::slice::from_ref).unwrap_or_default();
        let (filter, directory_filter) = crate::search::EntryFilter::for_transfer(&rules.spec, presets, &rules.plugins)?;
        if filter.requires_path() && req.sources.iter().any(|source| !matches!(source, Source::Fs(_))) {
            return Err("WDX filters require a file-system source.".into());
        }
        if matches!(req.dest, Some(Dest::Remote { .. })) || req.sources.iter().any(|source| matches!(source, Source::Remote { .. })) {
            return self.run_filtered_remote(req, moving, rules, &filter, &directory_filter);
        }
        let dest = match &req.dest {
            Some(Dest::Dir(dir)) => dir,
            Some(Dest::Archive { archive, inner }) if req.sources.iter().all(|s| matches!(s, Source::Fs(_))) => {
                let roots = req.sources.iter().filter_map(|s| match s {
                    Source::Fs(path) => Some(path.clone()), _ => None,
                }).collect::<Vec<_>>();
                Self::validate_pack_sources(archive, &roots)?;
                return self.filtered_zip(req, rules, &filter, &directory_filter, archive, inner, moving);
            }
            _ => return Err("Choose a folder for the filtered transfer.".into()),
        };
        if !req.sources.is_empty() && req.sources.iter().all(|source| matches!(source, Source::Archive { .. })) {
            return self.run_filtered_archive(req, dest, moving, rules, &filter, &directory_filter);
        }
        let content = filter.content_matcher().map_err(|error| error.to_string())?;
        self.protected_trees.clear();
        let mut planned = Vec::new();
        let mut pending = Vec::new();
        let mut directories = Vec::new();
        let mut targets = HashSet::new();
        let mut bytes = 0u64;
        for source in &req.sources {
            let Source::Fs(root) = source else { return Err("File filters require file-system sources.".into()); };
            let name = root.file_name().ok_or("Cannot filter a drive root.")?.to_string_lossy();
            let top = |path: &Path| path.with_file_name(apply_rename_mask(&req.mask, &name));
            let relative = match rules.relative_to.as_deref() {
                Some(base) => top(root.strip_prefix(base).map_err(|_| "Source is outside the branch directory.")?),
                None => top(Path::new(name.as_ref())),
            };
            let filter_base = rules.relative_to.as_deref().or_else(|| root.parent());
            let initial = crate::archive::safe_join(dest, &relative.to_string_lossy()).ok_or("Unsafe filtered destination.")?;
            let redirected_inside = root.is_dir()
                && root.canonicalize().ok().zip(initial.ancestors().find_map(|p| p.canonicalize().ok()))
                    .is_some_and(|(source, target)| is_inside(&target, &source));
            if is_inside(&initial, root) || redirected_inside {
                return Err(format!("Cannot transfer {} into itself", root.display()));
            }
            let mut work = vec![(root.clone(), relative)];
            while let Some((source, relative)) = work.pop() {
                if self.cancelled() { return Err(CANCELLED.into()); }
                let Some(info) = self.source_read(&source, 0, source.symlink_metadata())? else { continue; };
                if crate::safe_output::is_reparse(&info) || rules.ignored.hides(&source, info.is_dir()) {
                    continue;
                }
                if self.copy_permissions && self.source_needs_consent(&info) {
                    deferred::mark_parents(&mut self.protected_trees, &source);
                }
                if info.is_dir() {
                    let from_base = filter_base.and_then(|base| source.strip_prefix(base).ok()).unwrap_or(&source);
                    if !directory_filter.excludes(&from_base.to_string_lossy())
                        && filter.accepts_directory(&source.file_name().unwrap_or_default().to_string_lossy())
                    {
                        let directory = crate::archive::safe_join(dest, &relative.to_string_lossy()).ok_or("Unsafe filtered destination.")?;
                        if rules.ignored.hides(&directory, true) { continue; }
                        let Some(list) = self.source_read(&source, 0, source.read_dir())? else { continue; };
                        for item in list {
                            let Some(item) = self.source_read(&source, 0, item)? else { continue; };
                            work.push((item.path(), relative.join(item.file_name())));
                        }
                        let top = source == *root;
                        let create_empty = !directory_filter.skip_empty && directory_filter.includes(&from_base.to_string_lossy());
                        directories.push((source, relative, top, create_empty));
                    }
                } else if info.is_file()
                    && directory_filter.includes_file(&source.parent().and_then(|p| filter_base.and_then(|base| p.strip_prefix(base).ok()))
                        .unwrap_or_else(|| Path::new("")).to_string_lossy(), &source.file_name().unwrap_or_default().to_string_lossy())
                    && filter.matches_path_with(&source, &info, self.sh.cancel.flag(), Some(&content))
                    .map_err(|e| format!("{}: {e}", source.display()))?
                {
                    let path = crate::archive::safe_join(dest, &relative.to_string_lossy()).ok_or("Unsafe filtered destination.")?;
                    if rules.ignored.hides(&path, false) { continue; }
                    if !targets.insert(path.to_string_lossy().to_lowercase()) {
                        return Err(format!("Multiple files would write to {}", path.display()));
                    }
                    if same_path(&source, &path) {
                        return Err(format!("Cannot transfer {} onto itself", source.display()));
                    }
                    bytes = bytes.saturating_add(info.len());
                    let top = source == *root;
                    let list = if self.may_prompt(&info, path.symlink_metadata().ok().as_ref()) {
                        &mut pending
                    } else { &mut planned };
                    list.push((source, relative, top, info.len(), info.modified().ok()));
                }
            }
        }
        planned.append(&mut pending);
        if let Some(selected) = directory_filter.related_paths(planned.iter().map(|item| item.0.as_path())) {
            planned.retain(|item| crate::mask::TransferDirectories::selected_path(&selected, &item.0));
            bytes = planned.iter().map(|item| item.3).sum();
        }
        self.update(|p| {
            p.counting = false;
            p.files_total = planned.len() as u64;
            p.bytes_total = bytes;
        });
        if self.copy_permissions {
            return self.copy_secure_selection(dest, planned, directories);
        }
        for (_, relative, _, create_empty) in &directories {
            if !create_empty { continue; }
            if self.cancelled() { return Err(CANCELLED.into()); }
            let directory = crate::archive::safe_join(dest, &relative.to_string_lossy()).ok_or("Unsafe filtered destination.")?;
            std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
        }
        let mut populated = HashSet::new();
        for (source, relative, top_level, size, modified) in planned {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let Some(checked) = self.source_read(&source, size, source.symlink_metadata())? else { continue; };
            if !checked.is_file() || crate::safe_output::is_reparse(&checked)
                || checked.len() != size || checked.modified().ok() != modified
            {
                return Err(format!("{} changed during file filtering", source.display()));
            }
            let target = crate::archive::safe_join(dest, &relative.to_string_lossy()).ok_or("Unsafe filtered destination.")?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            let complete = if moving { self.move_item(&source, &target)? } else { self.copy_item(&source, &target)? };
            if complete {
                populated.extend(relative.ancestors().skip(1).map(Path::to_owned));
            }
            if complete && top_level
                && let Some(name) = source.file_name()
            {
                self.update(|p| p.done_sources.push(name.to_string_lossy().into_owned()));
            }
        }
        if moving {
            for (path, relative, top, create_empty) in directories.into_iter().rev() {
                if self.cancelled() { return Err(CANCELLED.into()); }
                if !create_empty && !populated.contains(&relative) {
                    continue;
                }
                if !path.symlink_metadata().is_ok_and(|info| info.is_dir() && !crate::safe_output::is_reparse(&info)) {
                    continue;
                }
                match std::fs::remove_dir(&path) {
                    Ok(()) if top => self.update(|p| p.done_sources.push(path.file_name().unwrap_or_default().to_string_lossy().into_owned())),
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                    Err(error) => return Err(format!("{}: {error}", path.display())),
                }
            }
        } else if self.sh.progress.lock().unwrap().errors.is_empty() {
            self.update(|p| p.done_sources.extend(directories.iter().filter(|(_, relative, top, create_empty)| *top && (*create_empty
                || populated.contains(relative)))
                .filter_map(|(path, _, _, _)| path.file_name().map(|name| name.to_string_lossy().into_owned()))));
        }
        Ok(())
    }

    fn run_transfer(&mut self, req: &OpRequest, is_move: bool) -> R<()> {
        let dest = req.dest.clone().ok_or("No target")?;
        if self.verify && (!matches!(dest, Dest::Dir(_)) || req.sources.iter().any(|s| !matches!(s, Source::Fs(_)))) {
            return Err("Verification requires files and folders accessible through the file system.".into());
        }
        if matches!(dest, Dest::Remote { .. }) || req.sources.iter().any(|s| matches!(s, Source::Remote { .. })) {
            return self.run_remote_transfer(req, dest, is_move, false);
        }
        let fs_sources: Vec<PathBuf> =
            req.sources.iter().filter_map(|s| if let Source::Fs(p) = s { Some(p.clone()) } else { None }).collect();
        let zip_sources: Vec<&Source> = req.sources.iter().filter(|s| matches!(s, Source::Archive { .. })).collect();

        // Totals for the progress bars.
        let mut protected_trees = HashSet::new();
        let (mut files, mut bytes) = self.count_with(&fs_sources, |path, meta| {
            if (is_move || self.copy_permissions) && self.source_needs_consent(meta) {
                deferred::mark_parents(&mut protected_trees, path);
            }
        });
        self.protected_trees = protected_trees;
        let mut zip_index = None;
        let mut zip_stamp = None;
        if let Some(Source::Archive { archive, .. }) = zip_sources.first() {
            if !fs_sources.is_empty() || zip_sources.iter().any(|s| !matches!(s, Source::Archive { archive: path, .. } if path == archive)) {
                return Err("Select entries from one archive.".into());
            }
            if is_move {
                self.require_writable(archive)?;
                zip_stamp = Some(crate::archive_edit::Stamp::read(archive).map_err(|e| e.to_string())?);
            }
            let idx = self.open_archive(archive, None)?;
            let paths: Vec<String> =
                zip_sources.iter().filter_map(|s| if let Source::Archive { inner, .. } = s { Some(inner.clone()) } else { None }).collect();
            for it in idx.files_under(&paths) {
                files += 1;
                bytes += it.size;
            }
            zip_index = Some(idx);
        }
        self.update(|p| {
            p.counting = false;
            p.files_total = files;
            p.bytes_total = bytes;
        });

        match dest {
            Dest::Dir(dir) => {
                if zip_index.is_none() && !dir.exists() {
                    self.create_dir(&dir)?;
                }
                let mut deferred_names = Vec::new();
                self.deferred = Some(Vec::new());
                for src in &fs_sources {
                    if self.cancelled() {
                        return Err(CANCELLED.into());
                    }
                    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut target = dir.join(apply_rename_mask(&req.mask, &name));
                    if req.kind == OpKind::Paste && same_path(src, &target) {
                        target = unique_name(&target);
                    }
                    let pending = self.pending_copies.as_ref().map(Vec::len);
                    let before = self.deferred.as_ref().map(Vec::len);
                    let ok = if is_move { self.move_item(src, &target)? } else { self.copy_item(src, &target)? };
                    let admin = pending != self.pending_copies.as_ref().map(Vec::len);
                    if let Some(queue) = &mut self.deferred && before != Some(queue.len()) {
                        queue.push(deferred::Transfer::FinishRoot { name, complete: ok, admin });
                    } else if ok && admin {
                        deferred_names.push(name);
                    } else if ok {
                        self.update(|p| p.done_sources.push(name));
                    }
                }
                self.finish_deferred(is_move, &mut deferred_names, None)?;
                if let Some(items) = self.pending_copies.take() && !items.is_empty() {
                    let action = Action::CopyBatch { archive: None, items: &items };
                    self.retry_denied(Err(std::io::ErrorKind::PermissionDenied.into()), action)?;
                    self.update(|p| p.done_sources.extend(deferred_names));
                }
                if let Some(idx) = &zip_index {
                    let complete = self.extract(idx, &zip_sources, &dir, &req.mask, None)?;
                    if is_move && complete && !self.cancelled() {
                        let removed: HashSet<String> = zip_sources
                            .iter()
                            .filter_map(|s| if let Source::Archive { inner, .. } = s { Some(inner.clone()) } else { None })
                            .collect();
                        self.delete_from_zip(&idx.path, &removed, zip_stamp)?;
                    }
                }
            }
            Dest::Remote { .. } => unreachable!("handled by run_remote_transfer"),
            Dest::Archive { archive, inner } => {
                if !zip_sources.is_empty() {
                    return Err("Copying between archives is not supported; unpack first.".into());
                }
                let settings = self.destination_pack_settings(&archive);
                self.add_to_zip(&archive, &inner, &fs_sources, &req.mask, is_move, &settings)?;
            }
        }
        Ok(())
    }

    /// Merge files individually, so a failed move never escalates cleanup
    /// into a recursive delete of files that were not transferred.
    fn transfer_dir(&mut self, src: &Path, target: &Path, moving: bool, modified: Option<SystemTime>) -> R<bool> {
        let children = src.read_dir().and_then(|rd| rd.collect::<std::io::Result<Vec<_>>>());
        if self.copy_policy.transfer.skip_unreadable && let Err(error) = &children {
            return self.source_read::<()>(src, 0, Err(std::io::Error::other(error.to_string()))).map(|_| false);
        }
        let mut children = match children.and_then(|list| std::fs::create_dir_all(target).map(|_| list)) {
            Ok(list) => list,
            Err(e) if self.verify => return Err(format!("{}: {e}", target.display())),
            Err(e) => {
                let ok = if moving {
                    self.item_done(self.retry_denied(Err(e), Action::Move(src, target)))?
                } else {
                    self.copy_result(Err(e), src, target)?
                };
                if ok {
                    let copied = if moving { target } else { src };
                    let (files, bytes) = self.count_fs(&[copied.to_owned()]);
                    self.update(|p| {
                        p.files_done += files;
                        p.bytes_done += bytes;
                    });
                }
                return Ok(ok);
            }
        };
        children.sort_by_key(|e| e.file_name());
        let before = self.deferred.as_ref().map(Vec::len);
        let mut all_ok = true;
        for child in children {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            let dst = target.join(child.file_name());
            if !moving && self.copy_policy.copy_file_comments && crate::comments::is_sidecar(&dst) && dst.is_file() {
                self.skip_file(child.metadata().map_or(0, |info| info.len()));
                continue;
            }
            all_ok &= if moving { self.move_item(&child.path(), &dst)? } else { self.copy_item(&child.path(), &dst)? };
        }
        if let (Some(queue), Some(first)) = (&mut self.deferred, before) && first != queue.len() {
            queue.push(deferred::Transfer::FinishDir { src: src.into(), dest: target.into(), modified, complete: all_ok, first });
        } else if all_ok {
            self.finish_directory(src, target, moving, modified)?;
        }
        Ok(all_ok)
    }

    fn finish_directory(&self, src: &Path, target: &Path, moving: bool, modified: Option<SystemTime>) -> R<()> {
        if self.copy_policy.preserve_folder_times && let Some(t) = modified {
            if let Err(error) = set_dir_mtime(target, t) {
                self.error(format!("Could not restore the folder time for {}: {error}", target.display()));
            }
        }
        if moving && !self.cancelled() {
            std::fs::remove_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        }
        Ok(())
    }

    /// Copies a file or directory tree. Returns false if anything was skipped.
    fn copy_item(&mut self, src: &Path, target: &Path) -> R<bool> {
        if self.copy_permissions {
            return self.copy_secure_item(src, target, None);
        }
        self.hold_transfer(0);
        if self.cancelled() { return Err(CANCELLED.into()); }
        let Some(meta) = self.source_read(src, 0, src.symlink_metadata())? else { return Ok(false); };
        if let Some(result) = self.transfer_wsl_symlink(src, target, &meta, false) {
            return result;
        }
        if same_path(src, target) {
            return Err(format!("Cannot copy {} onto itself", src.display()));
        }
        if let Some(result) = self.before_transfer(src, target, &meta, false)? { return Ok(result); }
        if meta.is_dir() {
            if is_inside(target, src) {
                return Err(format!("Cannot copy {} into its own subdirectory", src.display()));
            }
            return self.transfer_dir(src, target, false, meta.modified().ok());
        }
        if !self.source_readable(src, &meta)? { return Ok(false); }
        let mut target = target.to_path_buf();
        let publish = match self.resolve_local(Some((src, &meta)), &target, meta.len(), meta.modified().ok(), !self.verify) {
            Resolution::Write(expected) => Publication::for_destination(expected),
            Resolution::Skip => {
                self.skip_file(meta.len());
                return Ok(false);
            }
            Resolution::RenameTo(p) => { target = p; Publication::New }
            Resolution::Displace(previous) => Publication::KeepPrevious(previous),
            Resolution::Append => return self.append_file(src, &target, &meta),
            Resolution::Cancel => return Err(CANCELLED.into()),
        };
        self.copy_file(src, &target, meta.len(), false, publish)
    }

    fn transfer_wsl_symlink(&mut self, src: &Path, target: &Path, meta: &std::fs::Metadata, moving: bool) -> Option<R<bool>> {
        use crate::win::wsl::{LinkTransfer, transfer_symlink};
        use std::os::windows::fs::MetadataExt;

        if meta.file_attributes() & crate::format::ATTR_REPARSE == 0 {
            return None;
        }
        let mut target = target.to_owned();
        let mut replace = false;
        let mut recognized = false;
        let size = meta.len();
        loop {
            if self.cancelled() {
                return Some(Err(CANCELLED.into()));
            }
            self.update(|p| {
                p.current = src.to_string_lossy().into_owned();
                p.target = target.to_string_lossy().into_owned();
                p.cur_done = 0;
                p.cur_total = size;
            });
            let result = match transfer_symlink(src, &target, moving, replace) {
                Some(result) => result,
                None if recognized => Err(std::io::Error::other("The source is no longer a WSL symbolic link")),
                None => return None,
            };
            match result {
                Ok(LinkTransfer::Done) => {
                    self.update(|p| {
                        p.files_done += 1;
                        p.bytes_done += size;
                        p.cur_done = size;
                    });
                    return Some(Ok(true));
                }
                Ok(LinkTransfer::DestinationExists) => {
                    recognized = true;
                    let dst = match std::fs::symlink_metadata(&target) {
                        Ok(dst) => dst,
                        Err(error) => return Some(self.item_done(Err(format!("{}: {error}", target.display())))),
                    };
                    match self.ask(&target.to_string_lossy(), size, meta.modified().ok(), dst.len(), dst.modified().ok()) {
                        Choice::Write => replace = true,
                        Choice::Rename => target = unique_name(&target),
                        Choice::Skip => {
                            self.skip_file(size);
                            return Some(Ok(false));
                        }
                        Choice::Cancel | Choice::RenameCopied(_) | Choice::Displace(_) | Choice::Append | Choice::Resume => return Some(Err(CANCELLED.into())),
                    }
                }
                Err(error) => return Some(self.item_done(Err(format!("{} -> {}: {error}", src.display(), target.display())))),
            }
        }
    }

    fn skip_file(&self, size: u64) {
        self.update(|p| {
            p.files_done += 1;
            p.bytes_done += size;
        });
    }

    fn source_read<T>(&self, path: &Path, size: u64, result: std::io::Result<T>) -> R<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(_) if self.cancelled() => Err(CANCELLED.into()),
            Err(_) if self.copy_policy.transfer.skip_unreadable => {
                self.skip_unreadable_source(size);
                Ok(None)
            }
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    fn skip_unreadable_source(&self, size: u64) {
        self.skip_file(size);
        self.update(|p| p.transfer_skipped = true);
    }

    fn source_readable(&self, path: &Path, meta: &std::fs::Metadata) -> R<bool> {
        if !self.copy_policy.transfer.skip_unreadable { return Ok(true); }
        if meta.is_dir() {
            Ok(self.source_read(path, 0, path.read_dir())?.is_some())
        } else {
            Ok(self.source_read(path, meta.len(), std::fs::File::open(path))?.is_some())
        }
    }

    fn append_file(&mut self, source: &Path, target: &Path, source_meta: &std::fs::Metadata) -> R<bool> {
        use std::io::{Read, Write};
        let target_meta = target.symlink_metadata().map_err(|error| error.to_string())?;
        if !target_meta.is_file() || crate::safe_output::is_reparse(&target_meta) || crate::safe_output::is_reparse(source_meta) {
            return self.item_done(Err("Only regular files can be appended.".into()));
        }
        let cancel = self.sh.cancel.flag();
        let result = prepare_copy(target, cancel, |staged| {
            let mut output = std::fs::File::create(staged)?;
            let mut buffer = vec![0; 128 * 1024];
            for path in [target, source] {
                let mut input = std::fs::File::open(path)?;
                loop {
                    if self.cancelled() { return Err(std::io::ErrorKind::Interrupted.into()); }
                    let count = input.read(&mut buffer)?;
                    if count == 0 { break; }
                    output.write_all(&buffer[..count])?;
                    if path == source { self.hold_transfer(count as u64); }
                }
            }
            for (path, previous) in [(source, source_meta), (target, &target_meta)] {
                let current = path.symlink_metadata()?;
                if crate::safe_output::is_reparse(&current) || current.len() != previous.len() || current.modified()? != previous.modified()? {
                    return Err(std::io::Error::other("A file changed before the append finished"));
                }
            }
            output.set_permissions(target_meta.permissions())?;
            output.sync_all()
        });
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        let ok = self.item_done(result.map_err(|error| format!("{}: {error}", target.display())))?;
        if ok {
            self.update(|p| { p.files_done += 1; p.bytes_done += source_meta.len(); });
        }
        Ok(ok)
    }

    fn copy_result(&mut self, result: std::io::Result<()>, src: &Path, target: &Path) -> R<bool> {
        let action = Action::Copy(src, target);
        if let Err(e) = &result && let Some(items) = &mut self.pending_copies && action.can_retry(e) {
            items.push(CopyItem { source: src.to_owned(), target: target.to_owned() });
            return Ok(true);
        }
        self.item_done(self.retry_denied(result, action))
    }

    fn copy_file(&mut self, src: &Path, target: &Path, size: u64, move_source: bool, publish: Publication) -> R<bool> {
        if target.is_dir() {
            self.error(format!("{}: a directory with this name exists", target.display()));
            return Ok(false);
        }
        let base = self.sh.progress.lock().unwrap().bytes_done;
        let comment = self.transfer_comment(src, self.copy_policy.copy_file_comments);
        let destination_missing = matches!(target.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        let cancel = self.sh.cancel.flag();
        let original_stamp = if move_source && matches!(publish, Publication::KeepPrevious(_)) {
            Some(file_stamp(&src.symlink_metadata().map_err(|error| format!("{}: {error}", src.display()))?))
        } else {
            None
        };
        let source_is_current = || original_stamp.is_none_or(|stamp| src.symlink_metadata().is_ok_and(|info| file_stamp(&info) == stamp));
        let explicit_publication = matches!(publish, Publication::KeepPrevious(_) | Publication::ReplaceChecked(_))
            || self.copy_policy.transfer != TransferBehavior::default();
        let result = prepare_copy_to(target, cancel, publish, |temp| {
            self.copy_data(src, temp, target, size, base)?;
            if !source_is_current() {
                return Err(std::io::Error::other("Source changed during copy"));
            }
            Ok(())
        });
        let published = result.is_ok();
        // On a cross-volume move the Shell must own both steps if copying was
        // denied. Never infer permission to delete from a Shell copy result.
        let ok = if result.is_err() && (self.verify || !destination_missing || explicit_publication) {
            // A direct Shell retry could truncate an existing destination.
            self.item_done(result.map_err(|e| if self.cancelled() || e.kind() == std::io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                format!("{}: {e}", target.display())
            }))?
        } else if !move_source {
            self.copy_result(result, src, target)?
        } else if result.is_err() {
            self.item_done(self.retry_denied(result, Action::Move(src, target)))?
        } else {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            if !source_is_current() {
                return Err(format!("{} changed during the move and was kept at the source", src.display()));
            }
            clear_readonly(src);
            self.item_done(self.retry_denied(std::fs::remove_file(src), Action::Delete(src, false)))?
        };
        self.update(|p| {
            p.files_done += 1;
            if ok {
                p.bytes_done = base + size;
            }
        });
        if ok && published {
            self.finish_comment(comment, target, move_source);
        }
        Ok(ok)
    }

    fn copy_data(&self, src: &Path, staged: &Path, target: &Path, size: u64, base: u64) -> std::io::Result<()> {
        self.update(|p| {
            p.current = src.to_string_lossy().into_owned();
            p.target = target.to_string_lossy().into_owned();
            p.cur_done = 0;
            p.cur_total = size;
        });
        let cancel = self.sh.cancel.flag();
        let mut last = 0u64;
        let unbuffered = self.copy_policy.unbuffered_large_copy && size >= 64 * 1024 * 1024;
        copy_file_with_progress(src, staged, cancel, unbuffered, self.copy_permissions, |done| {
            self.update(|p| {
                p.cur_done = done;
                p.bytes_done = base + done;
            });
            self.hold_transfer(done.saturating_sub(last));
            last = done;
        })?;
        if self.verify { verify_copy(src, staged, cancel)?; }
        Ok(())
    }

    fn move_item(&mut self, src: &Path, target: &Path) -> R<bool> {
        self.hold_transfer(0);
        if self.cancelled() { return Err(CANCELLED.into()); }
        use windows::Win32::Foundation::{ERROR_GEN_FAILURE, ERROR_NOT_SAME_DEVICE};

        let Some(meta) = self.source_read(src, 0, src.symlink_metadata())? else { return Ok(false); };
        if let Some(result) = self.transfer_wsl_symlink(src, target, &meta, true) {
            return result;
        }
        if same_path(src, target) {
            return Ok(true);
        }
        if let Some(result) = self.before_transfer(src, target, &meta, true)? { return Ok(result); }
        if !self.source_readable(src, &meta)? { return Ok(false); }
        if meta.is_dir() && is_inside(target, src) {
            return Err(format!("Cannot move {} into its own subdirectory", src.display()));
        }
        let case_rename = src.to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy());
        let mut target = target.to_path_buf();
        let mut require_new = false;
        let mut expected = None;
        // A whole-tree rename would bypass consent for hidden or system children.
        if meta.is_dir() && !case_rename && (self.copy_policy.transfer.skip_unreadable || self.protected_trees.contains(src))
            && (target.is_dir() || target.symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
        {
            return self.transfer_dir(src, &target, true, meta.modified().ok());
        }
        if target.exists() && !case_rename {
            if meta.is_dir() && target.is_dir() {
                return self.transfer_dir(src, &target, true, None);
            }
            match self.resolve_local(Some((src, &meta)), &target, meta.len(), meta.modified().ok(), false) {
                Resolution::Write(stamp) => {
                    if target.is_dir() {
                        self.error(format!("{}: a directory with this name exists", target.display()));
                        return Ok(false);
                    }
                    expected = stamp;
                }
                Resolution::Skip => {
                    self.skip_file(meta.len());
                    return Ok(false);
                }
                Resolution::RenameTo(p) => { target = p; require_new = true; }
                Resolution::Displace(previous) =>
                    return self.copy_file(src, &target, meta.len(), true, Publication::KeepPrevious(previous)),
                Resolution::Cancel | Resolution::Append => return Err(CANCELLED.into()),
            }
        }
        self.update(|p| {
            p.current = src.to_string_lossy().into_owned();
            p.target = target.to_string_lossy().into_owned();
        });
        let comment = self.transfer_comment(src, self.copy_policy.copy_file_comments && meta.is_file());
        let publication = if case_rename { Publication::Replace } else { Publication::for_destination(expected) };
        let result = if require_new || !case_rename && expected.is_none() {
            crate::safe_output::move_new(src, &target)
        } else if meta.is_dir() || case_rename {
            std::fs::rename(src, &target)
        } else {
            publication.check(&target).and_then(|()| crate::safe_output::replace(src, &target))
        };
        // WSL UNC can report ERROR_GEN_FAILURE for a cross-device rename.
        // Confirm the Linux mounts before falling back to copy-and-delete.
        let error = result.as_ref().err().and_then(std::io::Error::raw_os_error);
        if error == Some(ERROR_NOT_SAME_DEVICE.0 as i32)
            || (error == Some(ERROR_GEN_FAILURE.0 as i32) && crate::win::wsl::different_devices(src, &target))
        {
            if meta.is_dir() {
                return self.transfer_dir(src, &target, true, meta.modified().ok());
            }
            if meta.is_file() {
                return self.copy_file(src, &target, meta.len(), true, publication);
            }
            return Ok(self.copy_item(src, &target)? && !self.cancelled() && self.remove_fs(src)?);
        }
        let ok = if self.verify || require_new || expected.is_some() {
            self.item_done(result.map_err(|e| format!("{}: {e}", target.display())))?
        } else {
            self.item_done(self.retry_denied(result, Action::Move(src, &target)))?
        };
        if ok {
            self.finish_comment(comment, &target, true);
            let (files, bytes) = if meta.is_dir() { self.count_fs(&[target]) } else { (1, meta.len()) };
            self.update(|p| {
                p.files_done += files;
                p.bytes_done += bytes;
            });
        }
        Ok(ok)
    }

    // ---- archives --------------------------------------------------------

    fn unpack(&mut self, req: &OpRequest, separate: bool, paths: bool, code_page: Option<u32>) -> R<()> {
        let masks = crate::mask::MaskSet::parse(&req.mask);
        let mut destinations = HashSet::new();
        // Keep the entire batch in one job so overwrite decisions apply in selection order.
        for source in &req.sources {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let Source::Fs(path) = source else { return Err("Select archive files.".into()); };
            let mut dest = match &req.dest {
                Some(Dest::Dir(dir)) => dir.clone(),
                None => path.parent().ok_or("Archive has no parent directory.")?.to_owned(),
                _ => return Err("Select a destination folder.".into()),
            };
            if separate {
                let stem = path.file_stem().and_then(|s| s.to_str()).ok_or("Invalid archive name.")?;
                dest = archive::safe_join(&dest, stem).ok_or("Unsafe archive folder name.")?;
            }
            let index = self.open_archive(path, code_page)?;
            let mut files = std::collections::HashMap::new();
            let mut dirs = std::collections::BTreeSet::new();
            let mut total = 0u64;
            for item in &index.items {
                if self.cancelled() { return Err(CANCELLED.into()); }
                let (parent, name) = item.path.rsplit_once('/').unwrap_or(("", &item.path));
                if parent.split('/').any(|part| !masks.allows_directory(part)) { continue; }
                if item.is_dir {
                    if paths && masks.allows_directory(name) && matches!(req.mask.trim(), "" | "*" | "*.*") {
                        dirs.insert(item.path.clone());
                    }
                    continue;
                }
                if !masks.matches(name, false) { continue; }
                let rel = if paths { &item.path } else { name };
                let target = archive::safe_join(&dest, rel).ok_or_else(|| format!("Unsafe archive name: {rel}"))?;
                if req.sources.iter().any(|s| matches!(s, Source::Fs(p) if same_path(&target, p))) {
                    return Err("Cannot overwrite a source archive.".into());
                }
                if !destinations.insert(target.to_string_lossy().to_lowercase()) {
                    return Err(format!("Multiple archive members would overwrite {}.", target.display()));
                }
                files.insert(item.path.clone(), rel.to_owned());
                total = total.checked_add(item.size).ok_or("Archive is too large.")?;
            }
            self.update(|p| {
                p.counting = false;
                p.files_total += files.len() as u64;
                p.bytes_total = p.bytes_total.saturating_add(total);
                p.current = path.to_string_lossy().into_owned();
            });
            if (!files.is_empty() || !dirs.is_empty()) && self.extract(&index, &[], &dest, "*.*", Some((&files, &dirs)))? {
                self.update(|p| p.done_sources.push(source.name()));
            }
        }
        Ok(())
    }

    fn run_filtered_archive(&mut self, request: &OpRequest, dest: &Path, moving: bool, rules: &TransferRules,
        filter: &crate::search::EntryFilter, directories: &crate::mask::TransferDirectories) -> R<()> {
        let Some(Source::Archive { archive: path, .. }) = request.sources.first() else { return Ok(()) };
        let stamp = crate::archive_edit::Stamp::read(path).map_err(|error| error.to_string())?;
        let index = self.open_archive(path, None)?;
        if moving && !index.format.writable() {
            return Err("Moving filtered files requires a ZIP archive.".into());
        }
        let mut files = std::collections::HashMap::new();
        let mut folder_targets = std::collections::BTreeSet::new();
        let mut target_names = HashSet::new();
        let mut used_names = HashSet::new();
        for item in &index.items {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let Some(Source::Archive { archive, inner, is_dir }) = request.sources.iter().find(|source| {
                matches!(source, Source::Archive { archive, inner, .. } if archive == path && archive::within(&item.path, inner))
            }) else { continue };
            if archive != path { continue; }
            let base = inner.rfind('/').map_or(0, |i| i + 1);
            let relative = &item.path[base..];
            let (parent, name) = relative.rsplit_once('/').unwrap_or(("", relative));
            let attrs = if item.is_dir { crate::format::ATTR_DIRECTORY } else { crate::format::ATTR_ARCHIVE };
            if !filter.matches_values(name, item.is_dir, item.size, attrs, item.modified) { continue; }
            let target = if !is_dir { apply_rename_mask(&request.mask, relative) } else { relative.to_owned() };
            let safe = archive::safe_join(dest, &target).ok_or("Unsafe archive destination.")?;
            if same_path(&safe, path) { return Err("Cannot write an archive member over its own archive.".into()); }
            if rules.ignored.hides(&safe, item.is_dir) { continue; }
            if item.is_dir {
                if !directories.skip_empty && !directories.excludes(relative) && directories.includes(relative) {
                    folder_targets.insert(target);
                }
            } else if directories.includes_file(parent, name) {
                if !target_names.insert(safe.to_string_lossy().to_lowercase()) || !used_names.insert(item.path.clone()) {
                    return Err(format!("Multiple archive entries would write to {}", safe.display()));
                }
                files.insert(item.path.clone(), target);
            }
        }
        if request.sources.iter().any(|source| !matches!(source, Source::Archive { archive, .. } if archive == path)) {
            return Err("Select filtered files from a single archive.".into());
        }
        if let Some(selected) = directories.related_paths(files.keys().map(Path::new)) {
            files.retain(|name, _| crate::mask::TransferDirectories::selected_path(&selected, Path::new(name)));
        }
        if filter.reads_contents() {
            let mut matching = HashSet::new();
            archive::for_each_entry(&index, &|name| files.contains_key(name), &mut |item, reader| {
                if filter.matches_reader(reader, self.sh.cancel.flag())? {
                    matching.insert(item.path.clone());
                }
                Ok(true)
            }, self.sh.cancel.flag()).map_err(|error| error.to_string())?;
            files.retain(|name, _| matching.contains(name));
        }
        if self.cancelled() { return Err(CANCELLED.into()); }
        self.update(|p| {
            p.counting = false;
            p.files_total = files.len() as u64;
            p.bytes_total = index.items.iter().filter(|item| files.contains_key(&item.path)).map(|item| item.size).sum();
        });
        if files.is_empty() && folder_targets.is_empty() { return Ok(()); }
        let complete = self.extract(&index, &[], dest, &request.mask, Some((&files, &folder_targets)))?;
        if moving && complete && !files.is_empty() {
            archive::rebuild_checked(path, &|name| !files.contains_key(name), &[], &mut |_, _| true, self.sh.cancel.flag(), || {
                if crate::archive_edit::Stamp::read(path)? != stamp {
                    return Err(std::io::Error::other("The source archive changed; the original entries were kept."));
                }
                Ok(())
            }).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn extract(&mut self, idx: &ArchiveIndex, sources: &[&Source], dest: &Path, mask: &str,
        exact: Option<(&std::collections::HashMap<String, String>, &std::collections::BTreeSet<String>)>) -> R<bool> {
        // Each selected item with the length of its parent prefix: extracted
        // paths are relative to the folder shown in the panel.
        struct Sel {
            inner: String,
            base: usize,
            is_dir: bool,
        }
        let sels: Vec<Sel> = sources
            .iter()
            .filter_map(|s| match s {
                Source::Archive { inner, is_dir, .. } => {
                    Some(Sel { base: inner.rfind('/').map(|i| i + 1).unwrap_or(0), inner: inner.clone(), is_dir: *is_dir })
                }
                _ => None,
            })
            .collect();
        let mut targets = HashSet::new();
        for entry in idx.items.iter().filter(|item| !item.is_dir) {
            let name = if let Some((files, _)) = exact {
                let Some(target) = files.get(&entry.path) else { continue };
                target.clone()
            } else {
                let Some(sel) = sels.iter().find(|sel| archive::within(&entry.path, &sel.inner)) else { continue };
                let name = &entry.path[sel.base..];
                if sel.is_dir { name.to_owned() } else { apply_rename_mask(mask, name) }
            };
            let key = archive::normalize_inner(&name).ok_or("Unsafe archive destination.")?.to_lowercase();
            if !targets.insert(key) { return Err(format!("Multiple archive members would overwrite {name}.")); }
        }
        let mut batch = extraction::Extraction::default();
        batch.directory(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        if let Some((_, directories)) = exact {
            for name in directories {
                if self.cancelled() { return Err(CANCELLED.into()); }
                let target = archive::safe_join(dest, name).ok_or("Unsafe filtered archive destination.")?;
                batch.directory(&target).map_err(|error| error.to_string())?;
            }
        }
        // Directories first, so empty ones are restored as well.
        for sel in sels.iter().filter(|s| s.is_dir) {
            let mut dirs: Vec<&str> = idx.items.iter().filter(|it| it.is_dir && archive::within(&it.path, &sel.inner)).map(|it| it.path.as_str()).collect();
            if !sel.inner.is_empty() {
                dirs.push(&sel.inner);
            }
            for d in dirs {
                if self.cancelled() {
                    return Err(CANCELLED.into());
                }
                let t = archive::safe_join(dest, &d[sel.base..]).ok_or_else(|| format!("Unsafe directory in archive: {d}"))?;
                batch.directory(&t).map_err(|e| format!("{}: {e}", t.display()))?;
            }
        }
        let shared = self.sh.clone();
        let mut buf = vec![0u8; 256 * 1024];
        let mut cancelled = false;
        let mut complete = true;
        let result = archive::for_each_entry(
            idx,
            &|p| exact.map_or_else(|| sels.iter().any(|s| archive::within(p, &s.inner)), |(names, _)| names.contains_key(p)),
            &mut |it, data| {
                let rel = if let Some((names, _)) = exact {
                    let Some(name) = names.get(&it.path) else { return Ok(true) };
                    name.clone()
                } else {
                    let Some(sel) = sels.iter().find(|s| archive::within(&it.path, &s.inner)) else { return Ok(true) };
                    let name = &it.path[sel.base..];
                    if sel.is_dir { name.to_owned() } else { apply_rename_mask(mask, name) }
                };
                let Some(mut target) = archive::safe_join(dest, &rel) else {
                    complete = false;
                    self.error(format!("Unsafe path in archive skipped: {}", it.path));
                    return Ok(true);
                };
                let publication = match self.resolve(&target, it.size, it.modified) {
                    Resolution::Write(expected) => Publication::for_destination(expected),
                    Resolution::Skip => {
                        complete = false;
                        self.skip_file(it.size);
                        return Ok(true);
                    }
                    Resolution::RenameTo(p) => { target = p; Publication::New }
                    Resolution::Displace(previous) => Publication::KeepPrevious(previous),
                    Resolution::Cancel | Resolution::Append => {
                        cancelled = true;
                        return Ok(false);
                    }
                };
                if same_path(&target, &idx.path) {
                    complete = false;
                    self.error("Cannot write an archive member over its own archive.".into());
                    return Ok(true);
                }
                self.update(|p| {
                    p.current = it.path.clone();
                    p.target = target.to_string_lossy().into_owned();
                    p.cur_done = 0;
                    p.cur_total = it.size;
                });
                let res = (|| -> std::io::Result<Option<tempfile::TempPath>> {
                    let (mut out, tmp, local) = batch.open(&target)?;
                    if !local && self.copy_policy.transfer != TransferBehavior::default() {
                        return Err(std::io::Error::other("The file could not be staged in the destination folder."));
                    }
                    extraction::write_entry(data, &mut out, &mut buf, it.size, |done, n| {
                        self.update(|p| {
                            p.cur_done = done;
                            p.bytes_done += n as u64;
                        });
                        !self.cancelled()
                    })?;
                    if let Some(t) = it.modified {
                        let _ = out.set_modified(t);
                    }
                    out.sync_all()?;
                    drop(out);
                    if self.cancelled() {
                        return Err(std::io::ErrorKind::Interrupted.into());
                    }
                    if local {
                        publish_copy(&target, publication, |replace| if replace { std::fs::rename(&tmp, &target) }
                            else { crate::safe_output::move_new(&tmp, &target) })?;
                        Ok(None)
                    } else {
                        Ok(Some(tmp))
                    }
                })();
                match res {
                    Ok(None) => self.update(|p| p.files_done += 1),
                    Ok(Some(temp)) => batch.files.push((temp, target)),
                    Err(_) if self.cancelled() => {
                        cancelled = true;
                        return Ok(false);
                    }
                    Err(e) => {
                        complete = false;
                        self.error(format!("{}: {e}", target.display()));
                    }
                }
                Ok(true)
            },
            shared.cancel.flag(),
        );
        if cancelled || self.cancelled() {
            return Err(CANCELLED.into());
        }
        result.map_err(|e| format!("{}: {e}", idx.path.display()))?;
        if let Some(e) = batch.denied.take() {
            let items = batch.items();
            if items.is_empty() {
                return Ok(false);
            }
            let action = Action::CopyBatch { archive: Some(&idx.path), items: &items };
            self.retry_checked(Err(e), action, || batch.validate())?;
            batch.verify_directories().map_err(|e| e.to_string())?;
            for (temp, target) in &batch.files {
                if self.cancelled() {
                    return Err(CANCELLED.into());
                }
                // A skipped Shell overwrite must not remove the source from a ZIP on F6.
                if compare_files(temp, target).map_err(|e| format!("{}: {e}", target.display()))?.is_some() {
                    return Err(format!("{}: the saved file differs from the extracted file.", target.display()));
                }
                self.update(|p| p.files_done += 1);
            }
        }
        if complete {
            if self.copy_policy.preserve_folder_times {
                for item in idx.items.iter().filter(|item| item.is_dir) {
                    let Some(modified) = item.modified else { continue };
                    if self.cancelled() { return Err(CANCELLED.into()); }
                    let name = if let Some((_, directories)) = exact {
                        directories.get(&item.path).map(String::as_str)
                    } else {
                        sels.iter().find(|sel| sel.is_dir && archive::within(&item.path, &sel.inner))
                            .map(|sel| &item.path[sel.base..])
                    };
                    let Some(target) = name.and_then(|name| archive::safe_join(dest, name)) else { continue };
                    if let Err(error) = set_dir_mtime(&target, modified) {
                        self.error(format!("Could not restore the folder time for {}: {error}", target.display()));
                    }
                }
            }
            let names: Vec<String> = sources.iter().map(|s| s.name()).collect();
            self.update(|p| p.done_sources.extend(names));
        }
        Ok(complete)
    }

    /// Progress callback for archive writers: counts files and bytes.
    fn archive_progress(&self) -> impl FnMut(&str, u64) -> bool + use<> {
        let sh = self.sh.clone();
        let ctx = self.ctx.clone();
        let mut last = String::new();
        move |name, n| {
            let mut p = sh.progress.lock().unwrap();
            if name != last {
                last = name.to_string();
                p.current = name.to_string();
                p.files_done += 1;
            }
            p.bytes_done += n;
            drop(p);
            ctx.request_repaint();
            true
        }
    }

    fn require_writable(&self, archive_path: &Path) -> R<()> {
        self.copy_policy.packers.require_standard_names(archive_path).map_err(|error| error.to_string())?;
        let format = if self.copy_policy.packers.handles(archive_path) {
            archive::Format::Wcx
        } else {
            archive::format_of(&archive_path.to_string_lossy()).unwrap_or(archive::Format::Zip)
        };
        if format.writable() || format==archive::Format::Wcx && (!archive_path.exists() || self.copy_policy.packers.writable(archive_path)) {
            Ok(())
        } else {
            Err(format!(
                "{}: {} archives can only be read. Files can be added to and deleted from ZIP archives.",
                archive_path.display(),
                format.label()
            ))
        }
    }

    fn destination_pack_settings(&self, path: &Path) -> archive::PackSettings {
        let external = !self.copy_policy.packers.handles(path)
            && match archive::format_of(&path.to_string_lossy()) {
                Some(archive::Format::Rar | archive::Format::Legacy(_)) => true,
                Some(archive::Format::Zip) => self.copy_policy.external_packers.prefer_external_zip,
                Some(archive::Format::SevenZ) => self.copy_policy.external_packers.reader_override().is_some(),
                _ => false,
            };
        archive::PackSettings { external, ..Default::default() }
    }

    fn filtered_zip(&mut self, request: &OpRequest, rules: &TransferRules, filter: &crate::search::EntryFilter,
        directories: &crate::mask::TransferDirectories, archive: &Path, inner: &str, moving: bool) -> R<()> {
        let settings = self.destination_pack_settings(archive);
        if !settings.external { self.require_writable(archive)?; }
        let expected = Self::pack_target_stamp(archive).map_err(|e| e.to_string())?;
        let content = filter.content_matcher().map_err(|error| error.to_string())?;
        let mut add = Vec::new();
        let mut stamps = std::collections::HashMap::new();
        for source in &request.sources {
            let Source::Fs(root) = source else { return Err("Select local files to pack.".into()) };
            Self::validate_pack_sources(archive, std::slice::from_ref(root))?;
            let base = rules.relative_to.as_deref().or_else(|| root.parent()).ok_or("Cannot pack a drive root.")?;
            let mut work = vec![root.clone()];
            while let Some(path) = work.pop() {
                if self.cancelled() { return Err(CANCELLED.into()); }
                let info = path.symlink_metadata().map_err(|e| format!("{}: {e}", path.display()))?;
                if crate::safe_output::is_reparse(&info) || rules.ignored.hides(&path, info.is_dir()) { continue; }
                let relative = path.strip_prefix(base).map_err(|_| "Source is outside the branch directory.")?;
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                if info.is_dir() {
                    if directories.excludes(&relative.to_string_lossy()) || !filter.accepts_directory(&file) { continue; }
                    for child in std::fs::read_dir(&path).map_err(|e| e.to_string())? {
                        work.push(child.map_err(|e| e.to_string())?.path());
                    }
                    if directories.skip_empty || !directories.includes(&relative.to_string_lossy()) { continue; }
                } else {
                    let parent = relative.parent().unwrap_or(Path::new(""));
                    if !directories.includes_file(&parent.to_string_lossy(), &file)
                        || !filter.matches_path_with(&path, &info, self.sh.cancel.flag(), Some(&content)).map_err(|e| e.to_string())? { continue; }
                    stamps.insert(path.clone(), file_stamp(&info));
                }
                let target = if !info.is_dir() && path == *root {
                    relative.with_file_name(apply_rename_mask(&request.mask, &file))
                } else { relative.to_owned() };
                let name = archive::normalize_inner(&format!("{inner}/{}", target.display())).ok_or("Invalid archive entry.")?;
                add.push(AddItem { source: path, name });
            }
        }
        if let Some(selected) = directories.related_paths(stamps.keys().map(PathBuf::as_path)) {
            add.retain(|item| !stamps.contains_key(&item.source)
                || crate::mask::TransferDirectories::selected_path(&selected, &item.source));
        }
        let mut skipped = HashSet::new();
        let written = self.write_zip_entries(archive, add, &settings, expected, &mut skipped)?;
        // Never remove a whole source tree after filtering or skipping a conflict.
        for item in written.iter().rev() {
            if self.cancelled() { return Err(CANCELLED.into()); }
            if moving {
                let path = &item.source;
                if let Some(stamp) = stamps.get(path) {
                    let current = path.symlink_metadata().map_err(|e| e.to_string())?;
                    if crate::safe_output::is_reparse(&current) || file_stamp(&current) != *stamp {
                        return Err(format!("{} changed during packing and was kept.", path.display()));
                    }
                    std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
                } else if let Err(e) = std::fs::remove_dir(path) {
                    if e.kind() == std::io::ErrorKind::DirectoryNotEmpty { continue; }
                    return Err(format!("{}: {e}", path.display()));
                }
            }
            if request.sources.iter().any(|source| matches!(source, Source::Fs(path) if path == &item.source)) {
                self.update(|p| p.done_sources.push(item.source.file_name().unwrap_or_default().to_string_lossy().into_owned()));
            }
        }
        Ok(())
    }

    fn add_to_zip(&mut self, archive_path: &Path, inner: &str, sources: &[PathBuf], mask: &str, moving: bool, settings: &archive::PackSettings) -> R<()> {
        if !settings.external { self.require_writable(archive_path)?; }
        let expected = Self::pack_target_stamp(archive_path).map_err(|error| error.to_string())?;
        Self::validate_pack_sources(archive_path, sources)?;
        let mut add = archive::expand_sources(sources, inner).map_err(|e| e.to_string())?;
        let mut skipped = HashSet::new();
        if mask != "*.*" && !mask.is_empty() {
            // The mask renames top-level files only.
            for item in add.iter_mut().filter(|a| a.source.is_file() && sources.contains(&a.source)) {
                let name = item.source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let renamed = apply_rename_mask(mask, &name);
                item.name = if inner.is_empty() { renamed } else { format!("{inner}/{renamed}") };
            }
        }
        let manifest = Self::pack_manifest(&add, moving)?;
        self.write_zip_entries(archive_path, add, settings, expected, &mut skipped)?;
        self.finish_pack(sources, &manifest, &skipped)
    }

    fn write_zip_entries(&mut self, archive_path: &Path, mut add: Vec<AddItem>, settings: &archive::PackSettings,
        expected: Option<crate::archive_edit::Stamp>, skipped: &mut HashSet<PathBuf>) -> R<Vec<AddItem>> {
        let mut renames = std::collections::HashMap::new();
        if self.copy_policy.transfer.skip_unreadable {
            let mut readable = Vec::with_capacity(add.len());
            for item in add {
                let info = self.source_read(&item.source, 0, item.source.symlink_metadata())?;
                if let Some(info) = info && self.source_readable(&item.source, &info)? {
                    readable.push(item);
                } else {
                    skipped.extend(item.source.ancestors().map(Path::to_path_buf));
                }
            }
            add = readable;
        }
        if expected.is_some() {
            let idx = self.open_archive(archive_path, None)?;
            let members: std::collections::HashMap<_, _> = idx.items.iter().filter(|i| !i.is_dir).map(|i| (i.path.as_str(), i)).collect();
            let mut reserved: HashSet<_> = idx.items.iter().map(|i| i.path.to_lowercase())
                .chain(add.iter().map(|item| item.name.to_lowercase())).collect();
            let can_rename = settings.external || idx.format == archive::Format::Zip || self.copy_policy.packers.handles(archive_path);
            let mut keep = Vec::new();
            for item in add {
                if let Some(old) = members.get(item.name.as_str()) {
                    let meta = std::fs::metadata(&item.source).ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    // Show the conflict against the archive member.
                    let pseudo = archive_path.join(item.name.replace('/', "\\"));
                    match self.ask_conflict(Conflict {
                        target: pseudo.to_string_lossy().into_owned(), src_size: size, src_time: meta.and_then(|m| m.modified().ok()),
                        dst_size: old.size, dst_time: old.modified, local_files: None,
                        allow_append: false, allow_rename_existing: can_rename, allow_resume: false,
                    }) {
                        Choice::Write => keep.push(item),
                        Choice::Skip => {
                            self.skip_file(size);
                            // Never recursively delete a source tree containing skipped entries.
                            skipped.extend(item.source.ancestors().map(Path::to_path_buf));
                        }
                        Choice::Rename => {
                            let name = auto_rename_inner(&item.name, &reserved);
                            reserved.insert(name.to_lowercase());
                            keep.push(AddItem { name, ..item });
                        }
                        Choice::Displace(None) if can_rename => {
                            let name = auto_rename_inner(&item.name, &reserved);
                            reserved.insert(name.to_lowercase());
                            renames.insert(item.name.clone(), name);
                            keep.push(item);
                        }
                        Choice::RenameCopied(name) if valid_renamed_component(&name) => {
                            let name = item.name.rsplit_once('/').map_or_else(|| name.clone(), |(parent, _)| format!("{parent}/{name}"));
                            if !reserved.insert(name.to_lowercase()) { return Err(format!("{name} already exists in the archive.")); }
                            keep.push(AddItem { name, ..item });
                        }
                        _ => return Err(CANCELLED.into()),
                    }
                } else {
                    keep.push(item);
                }
            }
            add = keep;
        }
        let total: u64 = add.iter().filter_map(|a| std::fs::metadata(&a.source).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum();
        self.update(|p| {
            p.bytes_total = total;
            p.target = archive_path.to_string_lossy().into_owned();
        });
        if !add.is_empty() {
            self.pack_archive(archive_path, &add, settings, expected, &renames)?;
        }
        Ok(add)
    }

    fn pack_target_stamp(path: &Path) -> std::io::Result<Option<crate::archive_edit::Stamp>> {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && !crate::safe_output::is_reparse(&meta) => crate::archive_edit::Stamp::read(path).map(Some),
            Ok(_) => Err(std::io::Error::other("The archive target must be an ordinary file.")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn validate_pack_sources(path: &Path, sources: &[PathBuf]) -> R<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        let actual = parent.canonicalize().ok().zip(path.file_name()).map(|(dir, name)| dir.join(name));
        if sources.iter().any(|source| {
            is_inside(path, source) || same_path(path, source)
                || source.canonicalize().ok().zip(actual.as_ref()).is_some_and(|(source, target)|
                    is_inside(target, &source) || same_path(target, &source))
        }) {
            return Err("Choose an archive outside the files and folders being packed.".into());
        }
        Ok(())
    }

    fn pack_on_media(&self, path: &Path, add: &[AddItem], sources: &[PathBuf], encrypt: bool) -> R<()> {
        let mut published = 0;
        let mut choose = |prompt: crate::plugins::packer::VolumePrompt| {
            let name = prompt.suggested.file_name().unwrap().to_owned();
            *self.sh.decision.lock().unwrap() = None;
            self.update(|p| {
                p.files_done = (prompt.number - 1) as u64;
                p.files_total = prompt.total as u64;
                p.volume = Some(prompt);
            });
            let decision = self.wait_decision();
            self.update(|p| p.volume = None);
            match decision {
                Decision::VolumeFolder(folder) if !self.cancelled() => {
                    let target = folder.join(name);
                    Self::validate_pack_sources(&target, sources).map_err(std::io::Error::other)?;
                    self.update(|p| p.target = target.display().to_string());
                    Ok(folder)
                }
                _ => Err(std::io::ErrorKind::Interrupted.into()),
            }
        };
        let result = self.copy_policy.packers.create_on_media(path, add, encrypt, self.sh.cancel.flag(), &mut choose, &mut published);
        if result.is_err() && published > 0 {
            self.update(|p| p.errors.push(format!("Already saved volumes ({published}) and all source files were kept.")));
        } else if result.is_ok() {
            self.update(|p| p.files_done = p.files_total);
        }
        result.map_err(|error| {
            if self.cancelled() || error.kind() == std::io::ErrorKind::Interrupted { CANCELLED.to_string() }
            else { format!("{}: {error}", path.display()) }
        })
    }

    fn pack_archive(&self, path: &Path, add: &[AddItem], settings: &archive::PackSettings,
        expected: Option<crate::archive_edit::Stamp>, renames: &std::collections::HashMap<String, String>,
    ) -> R<()> {
        let error = |e: std::io::Error| {
            if self.cancelled() || e.kind() == std::io::ErrorKind::Interrupted { CANCELLED.to_string() }
            else { format!("{}: {e}", settings.wcx_output.destination(path).display()) }
        };
        self.copy_policy.packers.require_standard_names(path).map_err(error)?;
        let staged_members;
        let mut pack_entries;
        let add = if !renames.is_empty() && (settings.external || self.copy_policy.packers.handles(path)) {
            let parent = path.parent().unwrap_or(Path::new("."));
            staged_members = tempfile::Builder::new().prefix("mc-archive-retained-").tempdir_in(parent).map_err(error)?;
            let original = self.open_archive(path, None)?;
            pack_entries = archive::stage_renamed_members(&original, renames, staged_members.path(), self.sh.cancel.flag())
                .map_err(error)?;
            pack_entries.extend_from_slice(add);
            &pack_entries
        } else {
            add
        };
        if settings.external {
            let format = archive::format_of(&path.to_string_lossy()).ok_or("Choose a supported external archive format.")?;
            let program = self.copy_policy.external_packers.program(format).map_err(error)?;
            return archive::external::update(&program, path, add, expected, settings, self.sh.cancel.flag()).map_err(error);
        }
        if settings.wcx_output != archive::WcxOutput::Archive {
            return self.copy_policy.packers.create_special(path, add, settings.wcx_output, settings.plugin_encrypt, self.sh.cancel.flag()).map_err(error);
        }
        if self.copy_policy.packers.handles(path) {
            return self.copy_policy.packers.update(path,add,None,expected,settings.plugin_encrypt,self.sh.cancel.flag()).map_err(error);
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        // Only a denied destination can trigger elevation. All input and compression
        // stay in this process, even when updating a protected ZIP.
        let ((out, tmp), denied) = match archive::temp_output(parent) {
            Ok(output) => (output, None),
            Err(e) if Action::SaveArchive(&std::env::temp_dir(), path).can_retry(&e) => {
                (archive::temp_output(&std::env::temp_dir()).map_err(error)?, Some(e))
            }
            Err(e) => return Err(error(e)),
        };
        archive::write_pack_with_renames(out, path, add, renames, &mut self.archive_progress(), self.sh.cancel.flag(), settings)
            .map_err(error)?;
        let format = archive::format_of(&path.to_string_lossy()).unwrap_or(archive::Format::Zip);
        archive::verify_staged(&tmp, format, settings, self.sh.cancel.flag()).map_err(error)?;
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        if Self::pack_target_stamp(path).map_err(error)? != expected {
            return Err(format!("{} changed during packing.", path.display()));
        }
        let denied = match denied {
            Some(e) => e,
            None => match if expected.is_some() { std::fs::rename(&tmp, path) } else { crate::safe_output::move_new(&tmp, path) } {
                Ok(()) => return Ok(()),
                Err(e) => e,
            },
        };
        self.retry_denied(Err(denied), Action::SaveArchive(&tmp, path))?;
        // A skipped replacement must never authorize removal of the originals.
        if compare_files(&tmp, path).map_err(error)?.is_some() {
            return Err(format!("{}: the saved archive differs from the packed file.", path.display()));
        }
        Ok(())
    }

    fn delete_from_zip(&mut self, archive_path: &Path, removed: &HashSet<String>, expected: Option<crate::archive_edit::Stamp>) -> R<()> {
        self.require_writable(archive_path)?;
        let stamp = crate::archive_edit::Stamp::read(archive_path).map_err(|e| e.to_string())?;
        if expected.is_some_and(|original| original != stamp) {
            return Err("The archive changed during extraction. The entries were kept.".into());
        }
        self.update(|p| p.current = archive_path.to_string_lossy().into_owned());
        if self.copy_policy.packers.handles(archive_path) {
            return self.copy_policy.packers.update(archive_path,&[],Some(removed),Some(stamp),false,self.sh.cancel.flag()).map_err(|e|e.to_string());
        }
        let keep = |name: &str| !removed.iter().any(|r| archive::within(name, r));
        archive::rebuild_checked(archive_path, &keep, &[], &mut |_, _| true, self.sh.cancel.flag(), || {
            if crate::archive_edit::Stamp::read(archive_path)? != stamp {
                return Err(std::io::Error::other("The archive changed during deletion."));
            }
            Ok(())
        }).map_err(|e| format!("{}: {e}", archive_path.display()))
    }

    fn run_pack(&mut self, sources: &[Source], archive_path: &Path, move_files: bool, settings: &archive::PackSettings) -> R<()> {
        let special = settings.wcx_output != archive::WcxOutput::Archive;
        if settings.external && (special || sources.iter().any(|source| !matches!(source, Source::Fs(_)))) {
            return Err("Choose file-system sources and the external archive mode.".into());
        }
        if special && (!self.copy_policy.packers.has_registered_packer(archive_path) || sources.iter().any(|source| !matches!(source, Source::Fs(_)))) {
            return Err("Choose a registered Unicode WCX packer and file-system sources.".into());
        }
        let fs: Vec<PathBuf> = sources.iter().filter_map(|s| if let Source::Fs(p) = s { Some(p.clone()) } else { None }).collect();
        let (files, bytes) = self.count_fs(&fs);
        self.update(|p| {
            p.counting = false;
            p.files_total = files;
            p.bytes_total = bytes;
        });
        if self.cancelled() { return Err(CANCELLED.into()); }
        if settings.external {
            return self.add_to_zip(archive_path, "", &fs, "*.*", move_files, settings);
        }
        if !special && self.copy_policy.packers.handles(archive_path) {
            if move_files && archive_path.file_stem().is_some_and(|name|Path::new(name).extension().is_some_and(|e|e.eq_ignore_ascii_case("tar"))){
                return Err("Keep the original files when creating a compressed TAR with a plugin.".into());
            }
            return self.add_to_zip(archive_path, "", &fs, "*.*", move_files, settings);
        }
        let format = archive::format_of(&archive_path.to_string_lossy()).unwrap_or(archive::Format::Zip);
        if !special && format.writable() {
            return self.add_to_zip(archive_path, "", &fs, "*.*", move_files, settings);
        }
        // 7z and tar archives are written in one go.
        if !special && archive_path.try_exists().map_err(|e| format!("{}: {e}", archive_path.display()))? {
            return Err(format!("{} already exists and {} archives cannot be updated; choose a new name.", archive_path.display(), format.label()));
        }
        let destination = settings.wcx_output.destination(archive_path);
        Self::validate_pack_sources(&destination, &fs)?;
        self.update(|p| p.target = destination.to_string_lossy().into_owned());
        let add = archive::expand_sources(&fs, "").map_err(|e| e.to_string())?;
        let manifest = if move_files && settings.wcx_output == archive::WcxOutput::Media {
            add.iter().map(|item| MoveSource::capture_for_media_swap(&item.source)).collect::<R<Vec<_>>>()?
        } else {
            Self::pack_manifest(&add, move_files)?
        };
        if settings.wcx_output == archive::WcxOutput::Media {
            self.pack_on_media(archive_path, &add, &fs, settings.plugin_encrypt)?;
        } else {
            self.pack_archive(archive_path, &add, settings, None, &std::collections::HashMap::new())?;
        }
        self.finish_pack(&fs, &manifest, &HashSet::new())
    }

    fn pack_manifest(add: &[AddItem], moving: bool) -> R<Vec<MoveSource>> {
        if !moving { return Ok(Vec::new()); }
        add.iter().map(|item| MoveSource::capture(&item.source)).collect()
    }

    fn finish_pack(&mut self, sources: &[PathBuf], manifest: &[MoveSource], skipped: &HashSet<PathBuf>) -> R<()> {
        if !self.sh.progress.lock().unwrap().errors.is_empty() {
            return Ok(());
        }
        // A newly created child was never packed. Never remove an entire tree here.
        for item in manifest.iter().rev() {
            if self.cancelled() { return Err(CANCELLED.into()); }
            if sources.iter().any(|root| skipped.contains(root) && item.path.starts_with(root)) { continue; }
            item.remove_unchanged()?;
        }
        for src in sources {
            if skipped.contains(src) { continue; }
            if let Some(name) = src.file_name() {
                self.update(|p| p.done_sources.push(name.to_string_lossy().into_owned()));
            }
        }
        Ok(())
    }

    fn run_pairs(&mut self, plan: &crate::sync::SyncPlan) -> R<()> {
        if !plan.virtual_copies.is_empty() {
            return self.run_virtual_pairs(plan);
        }
        for copy in &plan.copies {
            if self.cancelled() { return Err(CANCELLED.into()); }
            copy.validate()?;
        }
        for deletion in &plan.deletions {
            if self.cancelled() { return Err(CANCELLED.into()); }
            deletion.validate()?;
        }
        let bytes = plan.copies.iter().fold(0u64, |total, copy| total.saturating_add(copy.size));
        self.update(|p| {
            p.counting = false;
            p.files_total = (plan.copies.len() + plan.deletions.len()) as u64;
            p.bytes_total = bytes;
        });
        for copy in &plan.copies {
            if self.cancelled() {
                return Err(CANCELLED.into());
            }
            copy.validate()?;
            if let Some(parent) = copy.to.parent() && !self.item_done(self.create_dir(parent))? {
                continue;
            }
            if plan.ask_overwrites {
                self.copy_item(&copy.from, &copy.to)?;
            } else {
                self.copy_file(&copy.from, &copy.to, copy.size, false, Publication::Replace)?;
            }
        }
        for deletion in &plan.deletions {
            if self.cancelled() { return Err(CANCELLED.into()); }
            deletion.validate()?;
            self.update(|p| p.current = deletion.path.to_string_lossy().into_owned());
            let result = Action::Delete(&deletion.path, true).perform(self.owner, false).map_err(|error| {
                if error.kind() == std::io::ErrorKind::Interrupted { CANCELLED.into() }
                else { format!("{}: {error}", deletion.path.display()) }
            });
            if self.item_done(result)? {
                self.update(|p| p.files_done += 1);
            }
        }
        Ok(())
    }

    fn run_virtual_pairs(&mut self, plan: &crate::sync::SyncPlan) -> R<()> {
        let mut stamp = plan.virtual_copies[0].archive_stamp();
        let count = plan.virtual_copies.len() as u64;
        let bytes = plan.virtual_copies.iter().map(crate::sync::VirtualCopy::size).fold(0u64, u64::saturating_add);
        let mut archive_entries = Vec::new();
        let mut archive_target = None;
        for copy in &plan.virtual_copies {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let request = copy.request(stamp)?;
            if let Some(Dest::Archive { archive, inner }) = request.dest {
                let [Source::Fs(source)] = request.sources.as_slice() else { unreachable!() };
                let name = if inner.is_empty() { request.mask } else { format!("{inner}/{}", request.mask) };
                archive_entries.push(AddItem { source: source.clone(), name });
                archive_target = Some(archive);
            }
        }
        if !plan.ask_overwrites {
            self.overwrite_mode = OverwriteMode::Replace;
        }
        self.update(|p| {
            p.counting = false;
            p.files_total = count;
            p.bytes_total = bytes;
        });
        if let Some(archive) = archive_target {
            let settings = self.destination_pack_settings(&archive);
            if !settings.external { self.require_writable(&archive)?; }
            self.write_zip_entries(&archive, archive_entries, &settings, stamp, &mut HashSet::new())?;
            stamp = Some(crate::archive_edit::Stamp::read(&archive).map_err(|error| error.to_string())?);
        }
        for copy in plan.virtual_copies.iter().filter(|copy| copy.archive_target().is_none()) {
            if self.cancelled() { return Err(CANCELLED.into()); }
            let req = copy.request(stamp)?;
            let dest = req.dest.clone().unwrap();
            if let Dest::Dir(dir) = &dest {
                self.create_dir(dir)?;
            }
            let remote = matches!(dest, Dest::Remote { .. }) || matches!(req.sources[0], Source::Remote { .. });
            if remote {
                self.run_remote_transfer(&req, dest, false, true)?;
            } else {
                self.run_transfer(&req, false)?;
            }
            let failed = self.sh.progress.lock().unwrap().errors.len() != 0;
            self.update(|p| {
                p.files_total = count;
                p.bytes_total = bytes;
            });
            if failed || self.cancelled() { break; }
        }
        Ok(())
    }

    // ---- delete ------------------------------------------------------------

    fn run_delete(&mut self, sources: &[Source], recycle: bool) -> R<()> {
        if sources.iter().any(|s| matches!(s, Source::Remote { .. })) {
            return self.delete_remote(sources);
        }
        let fs: Vec<PathBuf> = sources.iter().filter_map(|s| if let Source::Fs(p) = s {
            Some(crate::vfs::exact_path(p.clone()))
        } else { None }).collect();
        if recycle && fs.iter().any(|path| crate::vfs::needs_exact_path(path)) {
            return Err(crate::vfs::NO_RECYCLE_EXACT.into());
        }
        let zip: HashSet<String> =
            sources.iter().filter_map(|s| if let Source::Archive { inner, .. } = s { Some(inner.clone()) } else { None }).collect();
        if !zip.is_empty() {
            let Some(Source::Archive { archive, .. }) = sources.iter().find(|s| matches!(s, Source::Archive { .. })) else {
                return Ok(());
            };
            self.update(|p| {
                p.counting = false;
                p.files_total = zip.len() as u64;
            });
            if sources.iter().any(|s| !matches!(s, Source::Archive { archive: path, inner, .. } if path == archive && !inner.is_empty())) {
                return Err("Select entries from one archive.".into());
            }
            self.delete_from_zip(archive, &zip, None)?;
            let names: Vec<String> = sources.iter().map(Source::name).collect();
            self.update(|p| {
                p.files_done = p.files_total;
                p.done_sources.extend(names);
            });
            return Ok(());
        }
        let files = if recycle { fs.len() as u64 } else { self.count_fs(&fs).0 };
        self.update(|p| {
            p.counting = false;
            p.files_total = files;
        });
        self.delete_local(fs, recycle)
    }

    /// Cleanup after a transfer must never escalate to a recursive Shell delete.
    fn remove_fs(&mut self, path: &Path) -> R<bool> {
        match self.remove_tree(path) {
            Ok(()) => Ok(true),
            Err(_) if self.cancelled() => Err(CANCELLED.into()),
            Err(e) => {
                self.error(format!("{}: {e}", path.display()));
                Ok(false)
            }
        }
    }

    fn remove_tree(&self, path: &Path) -> std::io::Result<()> {
        use std::os::windows::fs::MetadataExt;

        if self.cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let meta = match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        self.update(|p| p.current = path.to_string_lossy().into_owned());
        let attrs = meta.file_attributes();
        if attrs & crate::format::ATTR_REPARSE != 0
            && let Some(result) = crate::win::wsl::unlink_symlink(path)
        {
            result?;
            self.update(|p| p.files_done += 1);
            return Ok(());
        }
        if meta.is_dir() && !crate::safe_output::is_reparse(&meta) {
            for c in std::fs::read_dir(path)? {
                self.remove_tree(&crate::vfs::exact_path(c?.path()))?;
            }
            clear_readonly(path);
            return std::fs::remove_dir(path);
        }
        if attrs & crate::format::ATTR_REPARSE == 0 {
            clear_readonly(path);
        }
        // Directory symlinks and junctions report is_dir() == false but must be
        // removed with RemoveDirectory; this deletes the link, never its target.
        let dir_like = attrs & crate::format::ATTR_DIRECTORY != 0;
        if dir_like { std::fs::remove_dir(path)? } else { std::fs::remove_file(path)? }
        self.update(|p| p.files_done += 1);
        Ok(())
    }
}

// ---- helpers -----------------------------------------------------------------

pub fn compare_files(a: &Path, b: &Path) -> std::io::Result<Option<u64>> {
    compare_files_while(a, b, || true)
}

pub(crate) fn compare_files_while(a: &Path, b: &Path, mut running: impl FnMut() -> bool) -> std::io::Result<Option<u64>> {
    use std::io::Read;
    let mut fa = std::io::BufReader::new(std::fs::File::open(a)?);
    let mut fb = std::io::BufReader::new(std::fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 65536], vec![0u8; 65536]);
    let mut offset = 0u64;
    loop {
        if !running() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        let n = na.min(nb);
        if ba[..n] != bb[..n] && let Some(i) = (0..n).find(|&i| ba[i] != bb[i]) {
            return Ok(Some(offset + i as u64));
        }
        if na != nb {
            return Ok(Some(offset + n as u64));
        }
        if na == 0 {
            return Ok(None);
        }
        offset += na as u64;
    }
    fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            let k = r.read(&mut buf[n..])?;
            if k == 0 {
                break;
            }
            n += k;
        }
        Ok(n)
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// True when `inner` is `outer` or below it.
fn is_inside(inner: &Path, outer: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().trim_end_matches('\\').to_string();
    let (i, o) = (norm(inner), norm(outer));
    i == o || i.starts_with(&format!("{o}\\"))
}

pub(crate) fn valid_renamed_component(name: &str) -> bool {
    !name.is_empty() && !name.ends_with(['.', ' ']) && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(|c| c < ' ')
        && matches!(Path::new(name).components().next(), Some(std::path::Component::Normal(_)))
}

fn clear_readonly(p: &Path) {
    if let Ok(meta) = std::fs::metadata(p) {
        let mut perm = meta.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(p, perm);
        }
    }
}

fn set_dir_mtime(dir: &Path, t: SystemTime) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES};
    let f = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(dir)?;
    f.set_modified(t)
}

/// `name.ext` -> `name(1).ext`, `name(2).ext`, ... (TC's auto-rename scheme).
pub fn unique_name(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or(Path::new(""));
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    (1..)
        .map(|i| parent.join(format!("{stem}({i}){ext}")))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap()
}

pub(crate) fn auto_rename_inner(name: &str, existing: &HashSet<String>) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !name[i..].contains('/') => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..).map(|i| format!("{stem}({i}){ext}")).find(|n| {
        let folded = n.to_lowercase();
        let prefix = format!("{folded}/");
        !existing.contains(&folded) && !existing.iter().any(|entry| entry.starts_with(&prefix))
    }).unwrap()
}

#[cfg(test)]
fn copy_staged(src: &Path, dst: &Path, cancel: &AtomicBool, progress: impl FnMut(u64)) -> std::io::Result<()> {
    prepare_copy(dst, cancel, |temp| copy_file_with_progress(src, temp, cancel, false, false, progress))
}

fn verify_copy(source: &Path, staged: &Path, cancel: &AtomicBool) -> std::io::Result<()> {
    let mismatch = compare_files_while(source, staged, || !cancel.load(Ordering::Relaxed))?;
    if let Some(offset) = mismatch {
        return Err(std::io::Error::other(format!("Copy verification failed at byte {offset}")));
    }
    Ok(())
}

fn prepare_copy(dst: &Path, cancel: &AtomicBool, copy: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    prepare_copy_to(dst, cancel, Publication::Replace, copy)
}

fn prepare_copy_to(dst: &Path, cancel: &AtomicBool, publish: Publication, copy: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stage = tempfile::Builder::new().prefix("mc-copy-").tempdir_in(parent)?;
    let temp = stage.path().join("file");
    let result = copy(&temp).and_then(|()| {
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        publish_copy(dst, publish, |replace| if replace { std::fs::rename(&temp, dst) } else { crate::safe_output::move_new(&temp, dst) })
    });
    if result.is_err() {
        clear_readonly(&temp);
    }
    result
}

fn publish_copy(dst: &Path, publish: Publication, rename: impl FnOnce(bool) -> std::io::Result<()>) -> std::io::Result<()> {
    publish.check(dst)?;
    match publish {
            Publication::Replace | Publication::ReplaceChecked(_) => crate::safe_output::replace_with(dst, || rename(true)),
            Publication::New => rename(false),
            Publication::KeepPrevious(previous) => {
                let current = dst.symlink_metadata()?;
                if file_stamp(&current) != previous.previous {
                    return Err(std::io::Error::other("The destination changed after the conflict was resolved"));
                }
                crate::safe_output::move_new(dst, &previous.backup)?;
                if let Err(error) = rename(false) {
                    if let Err(restore) = crate::safe_output::move_new(&previous.backup, dst) {
                        return Err(std::io::Error::other(format!("{error}. Previous file remains at {} ({restore})", previous.backup.display())));
                    }
                    return Err(error);
                }
                Ok(())
            }
    }
}

/// CopyFileExW with a progress callback and cancellation.
pub(crate) fn copy_file_with_progress(src: &Path, dst: &Path, cancel: &AtomicBool, unbuffered: bool, create_new: bool, mut progress: impl FnMut(u64)) -> std::io::Result<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        COPY_FILE_ALLOW_DECRYPTED_DESTINATION, COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW, LPPROGRESS_ROUTINE_CALLBACK_REASON,
        PROGRESS_CANCEL, PROGRESS_CONTINUE,
    };
    struct Ctx<'a> {
        progress: &'a mut dyn FnMut(u64),
        cancel: &'a AtomicBool,
    }
    unsafe extern "system" fn cb(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _src: HANDLE,
        _dst: HANDLE,
        data: *const core::ffi::c_void,
    ) -> COPYPROGRESSROUTINE_PROGRESS {
        let ctx = unsafe { &mut *(data as *mut Ctx) };
        (ctx.progress)(transferred as u64);
        if ctx.cancel.load(Ordering::Relaxed) { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
    }
    let s = crate::win::wide_path(src);
    let d = crate::win::wide_path(dst);
    let mut ctx = Ctx { progress: &mut progress, cancel };
    let flags = if create_new { COPY_FILE_FAIL_IF_EXISTS } else { COPY_FILE_ALLOW_DECRYPTED_DESTINATION };
    unsafe {
        CopyFileExW(
            windows::core::PCWSTR(s.as_ptr()),
            windows::core::PCWSTR(d.as_ptr()),
            Some(cb),
            Some(&mut ctx as *mut Ctx as *const core::ffi::c_void),
            None,
            flags | if unbuffered { COPY_FILE_NO_BUFFERING } else { Default::default() },
        )
    }
    .map_err(|e| std::io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameterized_overwrite_renames_previous_entries_inside_a_zip() {
        let work = tempfile::tempdir().unwrap();
        let archive = work.path().join("packed.zip");
        let source = work.path().join("data.txt");
        let output = work.path().join("verify");
        std::fs::create_dir(&output).unwrap();
        let request = || OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(source.clone())],
            dest: Some(Dest::Archive { archive: archive.clone(), inner: String::new() }),
            mask: "*.*".into(),
        };
        std::fs::write(&source, b"previous").unwrap();
        assert!(run(request()).errors.is_empty());
        std::fs::write(&source, b"incoming").unwrap();
        let job = Job::start_controlled(1, request(), egui::Context::default(), None, None, CopyPolicy {
            transfer: TransferBehavior { overwrite: Some(OverwriteMode::RenameTarget), ..Default::default() },
            ..Default::default()
        });
        let started = Instant::now();
        loop {
            let status = job.progress();
            assert!(status.conflict.is_none(), "Unattended archive update asked for confirmation");
            if status.finished {
                assert!(job.completed_chain_step(&status), "{:?}", status.errors);
                break;
            }
            assert!(started.elapsed().as_secs() < 8);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let index = ArchiveIndex::open(&archive).unwrap();
        for (name, expected) in [("data.txt", b"incoming"), ("data(1).txt", b"previous")] {
            archive::extract_one(&index, name, &output.join(name)).unwrap();
            assert_eq!(std::fs::read(output.join(name)).unwrap(), expected);
        }
        assert_eq!(std::fs::read(&source).unwrap(), b"incoming");
    }

    #[test]
    fn wcx_media_move_keeps_a_replacement_directory_at_the_source_path() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let original = directory.path().join("original");
        std::fs::create_dir(&source).unwrap();
        let move_source = MoveSource::capture_for_media_swap(&source).unwrap();
        std::fs::rename(&source, &original).unwrap();
        std::fs::create_dir(&source).unwrap();
        let error = move_source.remove_unchanged().unwrap_err();
        assert!(error.contains("changed during transfer"));
        assert!(source.is_dir() && original.is_dir());
    }
    use std::io::Write;
    use std::time::Duration;

    #[test]
    fn local_copy_with_comments_preserves_existing_records_on_cancel_and_merge() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        let original = source.join("report.txt");
        let destination = target.join("report.txt");
        std::fs::write(&original, b"new data").unwrap();
        std::fs::write(&destination, b"old data").unwrap();
        let source_comments = source.join("descript.ion");
        let target_comments = target.join("descript.ion");
        std::fs::write(&source_comments, b"report.txt source comment\r\n").unwrap();
        let destination_records = b"report.txt destination comment\r\nother.log keep\r\n";
        std::fs::write(&target_comments, destination_records).unwrap();
        for choice in [Decision::Cancel, Decision::Skip, Decision::Overwrite] {
            let request = OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(original.clone())],
                dest: Some(Dest::Dir(target.clone())), mask: "*.*".into() };
            let policy = CopyPolicy { copy_file_comments: true, ..Default::default() };
            let job = Job::start_controlled(1, request, egui::Context::default(), None, None, policy);
            let limit = Instant::now() + Duration::from_secs(8);
            loop {
                let progress = job.progress();
                if progress.finished {
                    assert_eq!(progress.cancelled, choice == Decision::Cancel);
                    assert!(progress.errors.is_empty(), "{:?}", progress.errors);
                    break;
                }
                if progress.conflict.is_some() {
                    job.decide(choice.clone());
                }
                assert!(Instant::now() < limit, "{progress:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(std::fs::read(&original).unwrap(), b"new data");
            assert_eq!(std::fs::read(&source_comments).unwrap(), b"report.txt source comment\r\n");
            if choice == Decision::Overwrite {
                assert_eq!(std::fs::read(&destination).unwrap(), b"new data");
                assert_eq!(std::fs::read(&target_comments).unwrap(), b"other.log keep\r\nreport.txt source comment\r\n");
            } else {
                assert_eq!(std::fs::read(&destination).unwrap(), b"old data");
                assert_eq!(std::fs::read(&target_comments).unwrap(), destination_records);
            }
        }
    }

    #[test]
    fn single_file_rename_updates_its_comment_only_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("old name.txt");
        let to = dir.path().join("new name.txt");
        let sidecar = dir.path().join("descript.ion");
        let records = b"\"old name.txt\" keep this\r\nunrelated.txt separate\r\n";
        std::fs::write(&sidecar, records).unwrap();
        std::fs::write(&from, "old").unwrap();
        std::fs::write(&to, "occupied").unwrap();
        let rename = || run(OpRequest { kind: OpKind::Rename(from.clone(), to.clone()),
            sources: Vec::new(), dest: None, mask: String::new() });
        assert!(!rename().errors.is_empty());
        assert_eq!(std::fs::read(&sidecar).unwrap(), records);
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "occupied");
        std::fs::remove_file(&to).unwrap();
        assert!(rename().errors.is_empty());
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "old");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"unrelated.txt separate\r\n\"new name.txt\" keep this\r\n");
    }

    #[test]
    fn copy_policy_preserves_requested_folder_time_and_uses_uncached_copy_without_changing_content() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&destination).unwrap();
        let file = std::fs::File::create(source.join("한 Ⅳ.bin")).unwrap();
        file.set_len(64 * 1024 * 1024 + 17).unwrap();
        drop(file);
        let original = SystemTime::UNIX_EPOCH + Duration::from_secs(1_699_000_000);
        set_dir_mtime(&source, original).unwrap();

        for preserve in [true, false] {
            let name = if preserve { "preserve" } else { "current" };
            let kind = OpKind::VerifiedTransfer { moving: false };
            let request = OpRequest { kind, sources: vec![Source::Fs(source.clone())],
                dest: Some(Dest::Dir(destination.clone())), mask: name.into(),
            };
            let policy = CopyPolicy { preserve_folder_times: preserve, unbuffered_large_copy: true, ..Default::default() };
            let job = Job::start_controlled(1, request, egui::Context::default(), None, None, policy);
            let limit = Instant::now() + Duration::from_secs(20);
            let result = loop {
                let progress = job.progress();
                if progress.finished { break progress; }
                assert!(Instant::now() < limit, "{progress:?}");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let copied = destination.join(name);
            assert_eq!(copied.join("한 Ⅳ.bin").metadata().unwrap().len(), 64 * 1024 * 1024 + 17);
            assert_eq!(copied.metadata().unwrap().modified().unwrap() == original, preserve);
            assert_eq!(source.metadata().unwrap().modified().unwrap(), original);
        }
    }

    #[test]
    fn archive_target_cannot_be_a_source_or_inside_a_source_directory() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("source");
        std::fs::create_dir(&folder).unwrap();
        let source_archive = folder.join("source.zip");
        std::fs::write(&source_archive, b"preserve").unwrap();
        assert!(Worker::validate_pack_sources(&source_archive, std::slice::from_ref(&source_archive)).is_err());
        assert!(Worker::validate_pack_sources(&folder.join("new.zip"), std::slice::from_ref(&folder)).is_err());
        assert!(Worker::validate_pack_sources(&root.path().join("new.zip"), &[folder]).is_ok());
        assert_eq!(std::fs::read(source_archive).unwrap(), b"preserve");
    }

    #[test]
    fn overwrite_all_still_requires_consent_for_protected_destination() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        use windows::core::PCWSTR;

        for answer in ["skip", "replace", "changed", "cancel"] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("source");
            let dst = dir.path().join("target");
            std::fs::create_dir(&src).unwrap();
            std::fs::create_dir(&dst).unwrap();
            let normal = dst.join("ordinary.txt");
            let protected = dst.join("защищен.txt");
            for name in ["ordinary.txt", "защищен.txt"] {
                std::fs::write(src.join(name), b"new data").unwrap();
                std::fs::write(dst.join(name), b"previous data").unwrap();
            }
            let wide = crate::win::wide_path(&protected);
            unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap() };
            let job = Job::start(1, OpRequest {
                kind: OpKind::Copy,
                sources: vec![Source::Fs(src.join("ordinary.txt")), Source::Fs(src.join("защищен.txt"))],
                dest: Some(Dest::Dir(dst)),
                mask: "*.*".into(),
            }, egui::Context::default(), None);
            let started = Instant::now();
            let wait = |condition: fn(&Progress) -> bool| {
                loop {
                    let progress = job.progress();
                    if condition(&progress) { break progress; }
                    assert!(!progress.finished && started.elapsed() < Duration::from_secs(8), "{progress:?}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let progress = wait(|progress| progress.conflict.is_some());
            assert!(progress.conflict.unwrap().target.ends_with("ordinary.txt"));
            job.decide(Decision::OverwriteAll);
            let (change, path) = wait(|progress| progress.confirmation.is_some()).confirmation.unwrap();
            assert_eq!(change, Change::Replace);
            assert!(path.ends_with("защищен.txt"));
            let approve = Decision::ConfirmChange { change, path };
            assert_eq!(std::fs::read(&normal).unwrap(), b"new data");
            assert_eq!(std::fs::read(&protected).unwrap(), b"previous data");
            match answer {
                "replace" => job.decide(approve),
                "changed" => {
                    std::fs::write(&protected, b"external update").unwrap();
                    job.decide(approve);
                }
                "cancel" => job.cancel(),
                _ => job.decide(Decision::Skip),
            }
            let progress = wait(|progress| progress.finished);
            assert_eq!(progress.cancelled, answer == "cancel");
            assert_eq!(progress.errors.len(), usize::from(answer == "changed"));
            let expected: &[u8] = match answer {
                "replace" => b"new data",
                "changed" => b"external update",
                _ => b"previous data",
            };
            assert_eq!(std::fs::read(&protected).unwrap(), expected);
            assert_eq!(std::fs::read(src.join("защищен.txt")).unwrap(), b"new data");
        }
    }

    #[test]
    fn delete_requires_separate_consent_for_nonempty_folders_and_protected_items() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("keep-folder");
        let empty = dir.path().join("empty");
        let protected = dir.path().join("readonly.txt");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&empty).unwrap();
        std::fs::write(folder.join("keep.txt"), b"keep").unwrap();
        std::fs::write(&protected, b"protected").unwrap();
        let mut permissions = protected.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&protected, permissions).unwrap();
        let job = Job::start(1, OpRequest {
            kind: OpKind::Delete { recycle: false },
            sources: [&folder, &protected, &empty].into_iter().map(|path| Source::Fs(path.clone())).collect(),
            dest: None,
            mask: String::new(),
        }, egui::Context::default(), None);
        let started = Instant::now();
        let mut prompts = Vec::new();
        loop {
            let progress = job.progress();
            if let Some((change, path)) = progress.confirmation
                && !prompts.iter().any(|(seen, _)| *seen == change)
            {
                assert!(folder.join("keep.txt").is_file() && protected.is_file());
                prompts.push((change, path));
                job.decide(Decision::Skip);
            }
            if progress.finished {
                assert!(!progress.cancelled && progress.errors.is_empty());
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(8), "missing delete confirmation");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(prompts, [
            (Change::Delete { recycle: false, nonempty: true }, folder.display().to_string()),
            (Change::Delete { recycle: false, nonempty: false }, protected.display().to_string()),
        ]);
        assert!(!empty.exists());
        assert_eq!(std::fs::read(folder.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(&protected).unwrap(), b"protected");
        clear_readonly(&protected);
    }

    #[test]
    fn delete_handles_ordinary_siblings_before_confirming_protected_descendants() {
        let recycle = false;
        for approve in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let selected = dir.path().join("выбрано");
            let sub = selected.join("sub");
            let sibling = selected.join("ordinary.txt");
            let protected = sub.join("readonly.txt");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(&sibling, b"ordinary").unwrap();
            std::fs::write(&protected, b"protected").unwrap();
            let mut permissions = protected.metadata().unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&protected, permissions).unwrap();
            let job = Job::start(1, OpRequest {
                kind: OpKind::Delete { recycle },
                sources: vec![Source::Fs(selected.clone())],
                dest: None,
                mask: String::new(),
            }, egui::Context::default(), None);
            let mut prompts = Vec::new();
            let start = Instant::now();
            loop {
                let progress = job.progress();
                if let Some((change, path)) = progress.confirmation
                    && !prompts.iter().any(|(seen, _)| *seen == change)
                {
                    assert_eq!(sibling.exists(), matches!(change, Change::Delete { nonempty: true, .. }));
                    assert_eq!(std::fs::read(&protected).unwrap(), b"protected");
                    prompts.push((change, path.clone()));
                    job.decide(if change == (Change::Delete { recycle, nonempty: true }) || approve {
                        Decision::ConfirmChange { change, path }
                    } else {
                        Decision::Skip
                    });
                }
                if progress.finished {
                    assert!(!progress.cancelled && progress.errors.is_empty());
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(8), "missing nested delete confirmation");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(prompts, [
                (Change::Delete { recycle, nonempty: true }, selected.display().to_string()),
                (Change::Delete { recycle, nonempty: false }, protected.display().to_string()),
            ]);
            if approve {
                assert!(!selected.exists());
                assert_eq!(job.progress().done_sources, ["выбрано"]);
            } else {
                assert!(!sibling.exists());
                assert!(job.progress().done_sources.is_empty());
                assert_eq!(std::fs::read(&protected).unwrap(), b"protected");
                assert!(protected.metadata().unwrap().permissions().readonly());
                clear_readonly(&protected);
            }
        }
    }

    #[test]
    fn interrupted_copy_keeps_readonly_destination_and_source() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        let dst = dir.path().join("target");
        let data = vec![42; 4 * 1024 * 1024];
        std::fs::write(&src, &data).unwrap();
        std::fs::write(&dst, b"original").unwrap();
        let mut permissions = dst.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&dst, permissions).unwrap();
        let cancel = AtomicBool::new(false);
        let result = copy_staged(&src, &dst, &cancel, |bytes| {
            if bytes > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(cancel.load(Ordering::Relaxed));
        assert!(result.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"original");
        assert!(dst.metadata().unwrap().permissions().readonly());
        assert_eq!(std::fs::read(&src).unwrap(), data);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        let full = prepare_copy(&dst, &AtomicBool::new(false), |temp| {
            std::fs::write(temp, b"partial")?;
            Err(std::io::ErrorKind::StorageFull.into())
        });
        assert_eq!(full.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
        assert_eq!(std::fs::read(&dst).unwrap(), b"original");
        assert!(dst.metadata().unwrap().permissions().readonly());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        use std::os::windows::fs::OpenOptionsExt;
        let locked = std::fs::OpenOptions::new().read(true).share_mode(3).open(&dst).unwrap();
        cancel.store(false, Ordering::Relaxed);
        assert!(copy_staged(&src, &dst, &cancel, |_| {}).is_err());
        drop(locked);
        assert_eq!(std::fs::read(&dst).unwrap(), b"original");
        assert!(dst.metadata().unwrap().permissions().readonly());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        copy_staged(&src, &dst, &cancel, |_| {}).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), data);
    }

    #[test]
    fn corrupt_zip_move_preserves_existing_file_and_archive() {
        use zip::write::SimpleFileOptions;
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("bad.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        writer.start_file("file.txt", SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        writer.write_all(b"archive test payload").unwrap();
        drop(writer.finish().unwrap());
        let mut bytes = std::fs::read(&zip).unwrap();
        let offset = bytes.windows(b"archive test payload".len()).position(|w| w == b"archive test payload").unwrap();
        bytes[offset] ^= 1;
        std::fs::write(&zip, &bytes).unwrap();
        let dst = dir.path().join("file.txt");
        std::fs::write(&dst, b"original").unwrap();
        let progress = run(OpRequest {
            kind: OpKind::Move,
            sources: vec![Source::Archive { archive: zip.clone(), inner: "file.txt".into(), is_dir: false }],
            dest: Some(Dest::Dir(dir.path().into())),
            mask: "*.*".into(),
        });
        assert!(!progress.errors.is_empty(), "CRC error was not reported");
        assert!(progress.done_sources.is_empty());
        assert_eq!(std::fs::read(dst).unwrap(), b"original");
        assert_eq!(std::fs::read(zip).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    fn run(req: OpRequest) -> Progress {
        run_with_conflict(req, Decision::OverwriteAll)
    }

    #[test]
    fn renaming_an_existing_target_preserves_both_files_during_copy_and_move() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let src = dir.path().join("source.txt");
        let backup = dir.path().join("старый файл.txt");
        let request = |kind| OpRequest {
            kind, sources: vec![Source::Fs(src.clone())], dest: Some(Dest::Dir(dir.path().into())), mask: "target.txt".into(),
        };
        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&target, b"target").unwrap();
        let result = run_with_conflict(request(OpKind::Copy), Decision::RenameExisting("старый файл.txt".into()));
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(std::fs::read(&target).unwrap(), b"source");
        assert_eq!(std::fs::read(&backup).unwrap(), b"target");
        assert_eq!(std::fs::read(&src).unwrap(), b"source");

        std::fs::write(&target, b"next target").unwrap();
        let numbered = unique_name(&target);
        let result = run_with_conflict(request(OpKind::Move), Decision::AutoRenameExisting);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(std::fs::read(&numbered).unwrap(), b"next target");
        assert_eq!(std::fs::read(&target).unwrap(), b"source");
        assert!(!src.exists());
        assert_eq!(std::fs::read(&backup).unwrap(), b"target");
    }

    #[test]
    fn renaming_an_existing_target_checks_for_a_late_conflict_or_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let backup = dir.path().join("backup.txt");
        std::fs::write(&target, b"previous").unwrap();
        let before = file_stamp(&target.symlink_metadata().unwrap());
        let publish = || Publication::KeepPrevious(DisplacedFile { backup: backup.clone(), previous: before });
        let cancel = AtomicBool::new(false);
        let result = prepare_copy_to(&target, &cancel, publish(), |stage| {
            std::fs::write(stage, b"copy")?;
            std::fs::write(&backup, b"another file")
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"previous");
        assert_eq!(std::fs::read(&backup).unwrap(), b"another file");
        let result = prepare_copy_to(&target, &cancel, publish(), |stage| {
            std::fs::write(stage, b"copy")?;
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(std::fs::read(&target).unwrap(), b"previous");
    }

    #[test]
    fn append_uses_staging_and_keeps_source_while_manual_rename_uses_a_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source.txt");
        let target = dir.path().join("target.txt");
        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&target, b"target").unwrap();
        let req = OpRequest { kind: OpKind::Copy, sources: vec![Source::Fs(src.clone())], dest: Some(Dest::Dir(dir.path().into())), mask: "target.txt".into() };
        let progress = run_with_conflict(req.clone(), Decision::Append);
        assert!(progress.errors.is_empty(), "{:?}", progress.errors);
        assert_eq!(std::fs::read(&target).unwrap(), b"targetsource");
        assert_eq!(std::fs::read(src).unwrap(), b"source");
        let renamed = run_with_conflict(req, Decision::RenameCopied("Два слова.txt".into()));
        assert!(renamed.errors.is_empty(), "{:?}", renamed.errors);
        assert_eq!(std::fs::read(dir.path().join("Два слова.txt")).unwrap(), b"source");
        assert_eq!(std::fs::read(&target).unwrap(), b"targetsource");
        let late = dir.path().join("late.txt");
        assert!(prepare_copy_to(&late, &AtomicBool::new(false), Publication::New, |stage| {
            std::fs::write(stage, b"copy")?;
            std::fs::write(&late, b"late file")
        }).is_err());
        assert_eq!(std::fs::read(late).unwrap(), b"late file");
    }

    #[test]
    fn filtered_move_preserves_relative_paths_and_leaves_excluded_files_at_source() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("dest");
        let sub = source.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let accepted = sub.join("yes.txt");
        let rejected = sub.join("no.txt");
        let excluded = sub.join("notes.bak");
        for path in [&accepted, &rejected, &excluded] {
            std::fs::write(path, path.file_name().unwrap().to_string_lossy().as_bytes()).unwrap();
        }
        let p = run(OpRequest {
            kind: OpKind::FilteredTransfer {
                moving: true, verify: true,
                rules: Box::new(TransferRules {
                    spec: "<^yes\\.txt$".into(), preset: None, plugins: Vec::new(), relative_to: Some(source.clone()), ignored: Arc::default(),
                }),
            },
            sources: vec![Source::Fs(accepted.clone()), Source::Fs(rejected.clone()), Source::Fs(excluded.clone())],
            dest: Some(Dest::Dir(destination.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.files_done, 1);
        assert!(!accepted.exists());
        assert!(rejected.is_file() && excluded.is_file());
        assert_eq!(std::fs::read(destination.join("sub/yes.txt")).unwrap(), b"yes.txt");
        assert!(!destination.join("sub/no.txt").exists());
    }

    #[test]
    fn ignored_destination_and_excluded_children_survive_a_filtered_move() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        let output = target.join("source");
        std::fs::create_dir_all(source.join("empty")).unwrap();
        std::fs::create_dir_all(&output).unwrap();
        for name in ["kept.bak", "never-replace.txt", "move.txt"] {
            std::fs::write(source.join(name), "original").unwrap();
        }
        let hidden = output.join("never-replace.txt");
        std::fs::write(&hidden, "target").unwrap();
        let ignores = format!("*.bak\n{}", hidden.display());
        let progress = run(OpRequest {
            kind: OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
                spec: String::new(), preset: None, plugins: Vec::new(), relative_to: None,
                ignored: Arc::new(crate::ignore_list::IgnoreList::parse(&ignores)),
            }) },
            sources: vec![Source::Fs(source.clone())], dest: Some(Dest::Dir(target)), mask: "*.*".into(),
        });
        assert!(progress.errors.is_empty(), "{:?}", progress.errors);
        assert_eq!(std::fs::read(hidden).unwrap(), b"target");
        assert!(source.join("never-replace.txt").is_file() && source.join("kept.bak").is_file());
        assert!(!source.join("move.txt").exists() && output.join("move.txt").is_file());
        assert!(!source.join("empty").exists() && output.join("empty").is_dir());
    }

    #[test]
    fn rooted_recursive_directory_filter_moves_matches_and_leaves_excluded_and_empty_paths() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        for folder in ["choose/deeper", "choose/empty", "choose/skip", "other"] {
            std::fs::create_dir_all(source.join(folder)).unwrap();
        }
        for file in ["root.txt", "choose/yes.txt", "choose/deeper/yes.txt", "choose/skip/no.txt", "other/no.txt"] {
            std::fs::write(source.join(file), file).unwrap();
        }
        let p = run(OpRequest {
            kind: OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
                spec: r"*.txt \choose\**\ | \ **\skip\ **\".into(), preset: None, plugins: Vec::new(), relative_to: Some(source.clone()), ignored: Arc::default(),
            }) },
            sources: ["choose", "other", "root.txt"].into_iter().map(|name| Source::Fs(source.join(name))).collect(),
            dest: Some(Dest::Dir(target.clone())), mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(target.join("choose/yes.txt").is_file() && target.join("choose/deeper/yes.txt").is_file());
        assert!(!source.join("choose/deeper").exists() && !target.join("choose/empty").exists());
        assert!(source.join("choose/empty").is_dir());
        for file in ["root.txt", "choose/skip/no.txt", "other/no.txt"] {
            assert!(source.join(file).is_file() && !target.join(file).exists(), "{file}");
        }
    }

    #[test]
    fn filtered_zip_move_pairs_related_files_in_one_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photos");
        let archive = dir.path().join("out.zip");
        std::fs::create_dir_all(source.join("other")).unwrap();
        for name in ["IMG_01.JPG", "CRW_01.CR2", "CRW_02.CR2", "other/CRW_01.CR2"] {
            std::fs::write(source.join(name), name).unwrap();
        }
        let result = run(OpRequest {
            kind: OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
                spec: r"*.jpg > crw*.cr2 | **\".into(), preset: None, plugins: Vec::new(), relative_to: None, ignored: Arc::default(),
            }) },
            sources: vec![Source::Fs(source.clone())], mask: "*.*".into(),
            dest: Some(Dest::Archive { archive: archive.clone(), inner: "album".into() }),
        });
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let mut zip = archive::open_archive(&archive).unwrap();
        assert_eq!(zip.len(), 2);
        for name in ["IMG_01.JPG", "CRW_01.CR2"] {
            let entry = zip.by_name(&format!("album/photos/{name}")).unwrap();
            assert_eq!(std::io::read_to_string(entry).unwrap(), name);
            assert!(!source.join(name).exists());
        }
        assert!(source.join("other/CRW_01.CR2").exists() && source.join("CRW_02.CR2").exists());
    }

    #[test]
    fn filtered_zip_move_uses_relative_path_masks_and_removes_only_successful_entries() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("archive.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        use std::io::Write;
        for name in ["root/a.txt", "root/allowed/deep/yes.txt", "root/allowed/deep/keep.bak", "root/other/no.txt"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let dest = dir.path().join("out");
        let progress = run(OpRequest {
            kind: OpKind::FilteredTransfer { moving: true, verify: false, rules: Box::new(TransferRules {
                spec: r"allowed\**\*.txt | **\".into(), preset: None, plugins: Vec::new(), relative_to: None, ignored: Arc::default(),
            }) },
            sources: vec![Source::Archive { archive: zip_path.clone(), inner: "root".into(), is_dir: true }],
            dest: Some(Dest::Dir(dest.clone())), mask: "*.*".into(),
        });
        assert!(progress.errors.is_empty(), "{:?}", progress.errors);
        assert_eq!(std::fs::read(dest.join("root/allowed/deep/yes.txt")).unwrap(), b"root/allowed/deep/yes.txt");
        assert!(!dest.join("root/other").exists());
        let remaining = ArchiveIndex::open(&zip_path).unwrap();
        assert_eq!(remaining.items.iter().map(|item| item.path.as_str()).collect::<Vec<_>>(),
            ["root/a.txt", "root/allowed/deep/keep.bak", "root/other/no.txt"]);
    }

    fn run_with_conflict(req: OpRequest, decision: Decision) -> Progress {
        let job = Job::start(1, req, egui::Context::default(), None);
        let t0 = Instant::now();
        loop {
            let p = job.progress();
            if let Some((change, path)) = &p.confirmation {
                job.decide(Decision::ConfirmChange { change: *change, path: path.clone() });
            } else if p.conflict.is_some() {
                job.decide(decision.clone());
            }
            if p.finished {
                return p;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "job timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn check_device_entries(root: &Path) {
        let exact = root.canonicalize().unwrap();
        assert!(exact.to_string_lossy().starts_with(r"\\?\"));
        let mut names: Vec<_> = ["con", "aux.dat", "NUL.txt", "prn"].into_iter().map(String::from).collect();
        for n in 1..=9 {
            names.extend([format!("COM{n}"), format!("lpt{n}")]);
        }
        let keep = root.join("keep.txt");
        std::fs::write(&keep, b"preserve").unwrap();
        for directories in [false, true] {
            for name in &names {
                let path = exact.join(name);
                if directories {
                    std::fs::create_dir(&path).unwrap();
                    std::fs::write(path.join("nul"), b"child").unwrap();
                } else {
                    std::fs::write(path, b"file").unwrap();
                }
            }
            let entries = crate::vfs::list_fs(root, Default::default()).unwrap();
            let loc = crate::vfs::Location::fs(root);
            let sources = names.iter().map(|name| {
                let entry = entries.iter().find(|e| e.name.eq_ignore_ascii_case(name)).unwrap();
                assert_eq!(entry.is_dir, directories);
                let path = loc.child_path(entry).unwrap();
                if directories {
                    let inside = loc.entry_dir(entry).unwrap();
                    assert_eq!(std::fs::read(inside.fs_path().unwrap().join("nul")).unwrap(), b"child");
                } else {
                    assert_eq!(std::fs::read(&path).unwrap(), b"file");
                }
                Source::Fs(path)
            }).collect::<Vec<_>>();
            let progress = run(OpRequest { kind: OpKind::Delete { recycle: false }, sources, dest: None, mask: String::new() });
            assert!(progress.errors.is_empty(), "{:?}", progress.errors);
            assert_eq!(progress.done_sources.len(), names.len());
            assert_eq!(std::fs::read(&keep).unwrap(), b"preserve");
            assert_eq!(root.read_dir().unwrap().count(), 1);
        }
    }

    #[test]
    fn windows_names_delete_existing_dos_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        check_device_entries(dir.path());
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_FAT_DIR to a writable test directory on a mounted FAT volume"]
    fn windows_names_delete_existing_dos_entries_on_fat() {
        let base = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_FAT_DIR").unwrap());
        let letter = crate::vfs::Location::fs(&base).drive_letter().unwrap();
        assert!(matches!(crate::win::volume::read(letter).unwrap().filesystem.as_str(), "FAT" | "FAT32"));
        let dir = tempfile::tempdir_in(base).unwrap();
        check_device_entries(dir.path());
    }

    #[test]
    #[ignore = "requires MCOMMANDER_TEST_LINUX_FAT_DIR with the Linux-populated DOS name fixture"]
    fn windows_names_delete_entries_written_on_fat_by_linux() {
        let volume = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_LINUX_FAT_DIR").unwrap());
        let drive = crate::vfs::Location::fs(&volume).drive_letter().unwrap();
        assert_eq!(crate::win::volume::read(drive).unwrap().filesystem, "FAT32");
        let fixture = volume.join("linux-dos-cases");
        let keep = fixture.join(" keep.txt");
        assert_eq!(std::fs::read(&keep).unwrap(), b"Keep this file");

        let names = ["PRN", "NUL.txt", "AUX.txt", "CON", "LPT1", "COM9"];
        let entries = crate::vfs::list_fs(&fixture, Default::default()).unwrap();
        let location = crate::vfs::Location::fs(&fixture);
        let sources = names.iter().enumerate().map(|(index, name)| {
            let entry = entries.iter().find(|entry| entry.name.eq_ignore_ascii_case(name)).unwrap();
            assert_eq!(entry.is_dir, index >= 3);
            let path = location.child_path(entry).unwrap();
            if entry.is_dir {
                let dir = location.entry_dir(entry).unwrap();
                assert_eq!(
                    std::fs::read(dir.fs_path().unwrap().join("payload.txt")).unwrap(),
                    b"Linux directory data"
                );
            } else {
                assert_eq!(std::fs::read(&path).unwrap(), b"Linux file data");
            }
            Source::Fs(path)
        }).collect();
        let progress = run(OpRequest { kind: OpKind::Delete { recycle: false }, sources, dest: None, mask: String::new() });
        assert!(progress.errors.is_empty(), "{:?}", progress.errors);
        assert_eq!(progress.done_sources.len(), names.len());
        assert_eq!(std::fs::read(&keep).unwrap(), b"Keep this file");
        assert_eq!(fixture.read_dir().unwrap().count(), 1);
    }

    #[test]
    fn windows_names_delete_exact_only_and_refuse_mixed_recycle_before_changes() {
        let root = tempfile::tempdir().unwrap();
        let exact = root.path().canonicalize().unwrap();
        let keep = root.path().join("file");
        std::fs::write(&keep, b"keep").unwrap();
        for name in ["file ", "file.", " file", " file "] {
            std::fs::write(exact.join(name), b"selected").unwrap();
        }
        let delete = |names: &[&str], recycle| run(OpRequest {
            kind: OpKind::Delete { recycle },
            sources: names.iter().map(|name| Source::Fs(root.path().join(name))).collect(),
            dest: None, mask: String::new(),
        });
        let refused = delete(&["file", "file "], true);
        assert_eq!(refused.errors, [crate::vfs::NO_RECYCLE_EXACT]);
        assert_eq!(std::fs::read(&keep).unwrap(), b"keep");
        assert_eq!(std::fs::read(exact.join("file ")).unwrap(), b"selected");
        for name in ["file ", "file.", " file", " file "] {
            let p = delete(&[name], false);
            assert!(p.errors.is_empty(), "{:?}", p.errors);
            assert!(!exact.join(name).exists());
            assert_eq!(std::fs::read(&keep).unwrap(), b"keep");
        }
        let tree = root.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::create_dir(exact.join(r"tree\sub ")).unwrap();
        std::fs::write(exact.join(r"tree\sub \prn"), b"nested").unwrap();
        let p = delete(&["tree"], false);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(!tree.exists());
        assert_eq!(std::fs::read(&keep).unwrap(), b"keep");
    }

    #[test]
    fn copy_move_delete_tree() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"hello").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"world!").unwrap();
        let dst = dir.path().join("dst");

        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(src.clone())],
            dest: Some(Dest::Dir(dst.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.files_total, 2);
        assert_eq!(p.bytes_done, 11);
        assert_eq!(std::fs::read(dst.join("src").join("sub").join("b.txt")).unwrap(), b"world!");

        // Copy again: conflicts are answered with "overwrite all".
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(src.join("a.txt"))],
            dest: Some(Dest::Dir(dst.join("src"))),
            mask: "*.bak".into(),
        });
        assert!(p.errors.is_empty());
        assert!(dst.join("src").join("a.bak").exists());

        let moved = dir.path().join("moved");
        let p = run(OpRequest {
            kind: OpKind::Move,
            sources: vec![Source::Fs(dst.join("src"))],
            dest: Some(Dest::Dir(moved.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty());
        assert!(!dst.join("src").exists());
        assert!(moved.join("src").join("a.bak").exists());

        let p = run(OpRequest {
            kind: OpKind::Delete { recycle: false },
            sources: vec![Source::Fs(moved.join("src"))],
            dest: None,
            mask: String::new(),
        });
        assert!(p.errors.is_empty());
        assert!(!moved.join("src").exists());
    }

    #[test]
    fn deleting_a_junction_keeps_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"important").unwrap();
        let link = dir.path().join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !made {
            return; // Junctions unavailable (e.g. non-NTFS temp dir).
        }
        let p = run(OpRequest {
            kind: OpKind::Delete { recycle: false },
            sources: vec![Source::Fs(link.clone())],
            dest: None,
            mask: String::new(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(std::fs::symlink_metadata(&link).is_err(), "junction should be gone");
        assert_eq!(std::fs::read(target.join("keep.txt")).unwrap(), b"important");
    }

    #[test]
    fn paste_into_same_folder_creates_a_unique_copy() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("Проверка.zip");
        std::fs::write(&src, b"source").unwrap();
        std::fs::write(dir.path().join("Проверка(1).zip"), b"previous").unwrap();
        let folder = dir.path().join("docs");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("test.txt"), b"nested").unwrap();
        let p = run(OpRequest {
            kind: OpKind::Paste,
            sources: vec![Source::Fs(src.clone()), Source::Fs(folder)],
            dest: Some(Dest::Dir(dir.path().to_owned())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(std::fs::read(src).unwrap(), b"source");
        assert_eq!(std::fs::read(dir.path().join("Проверка(1).zip")).unwrap(), b"previous");
        assert_eq!(std::fs::read(dir.path().join("Проверка(2).zip")).unwrap(), b"source");
        assert_eq!(std::fs::read(dir.path().join("docs(1)/test.txt")).unwrap(), b"nested");
    }

    #[test]
    fn copy_into_itself_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("x");
        std::fs::create_dir_all(&src).unwrap();
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(src.clone())],
            dest: Some(Dest::Dir(src.clone())),
            mask: "*.*".into(),
        });
        assert!(!p.errors.is_empty());
    }

    #[test]
    fn archive_unpack_masks_paths_separate_folders_and_empty_destination() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("input");
        std::fs::write(&data, b"unpacked").unwrap();
        let items = ["nested/a.txt", "nested/two words.bin", "nested/skip.dat", "other/b.txt"].map(|name|
            AddItem { source: data.clone(), name: name.into() });
        let mut sources = Vec::new();
        for name in ["один.zip", "two.7z", "three.tar.zst"] {
            let path = root.path().join(name);
            let (out, temp) = archive::temp_output(root.path()).unwrap();
            archive::write_pack(out, &path, &items, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
            temp.persist(&path).unwrap();
            sources.push(Source::Fs(path));
        }
        let result = run(OpRequest { kind: OpKind::Unpack { separate: true, paths: true, overwrite: false, code_page: None },
            sources: sources.clone(), dest: None, mask: r#"*.txt "two words.bin" | other\"#.into() });
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.files_done, 6);
        for stem in ["один", "two", "three.tar"] {
            let dir = root.path().join(stem);
            assert_eq!(std::fs::read(dir.join("nested/a.txt")).unwrap(), b"unpacked");
            assert_eq!(std::fs::read(dir.join("nested/two words.bin")).unwrap(), b"unpacked");
            assert!(!dir.join("nested/skip.dat").exists() && !dir.join("other").exists());
        }
        let dest = root.path().join("flat");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("a.txt"), b"keep").unwrap();
        let mut req = OpRequest { kind: OpKind::Unpack { separate: false, paths: false, overwrite: false, code_page: None },
            sources: vec![sources.remove(0)], dest: Some(Dest::Dir(dest.clone())), mask: "*.txt".into() };
        assert!(run_with_conflict(req.clone(), Decision::Skip).errors.is_empty());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"keep");
        assert!(!dest.join("nested").exists());
        req.kind = OpKind::Unpack { separate: false, paths: false, overwrite: true, code_page: None };
        assert!(run_with_conflict(req, Decision::Cancel).errors.is_empty());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"unpacked");
    }

    #[test]
    fn archive_move_rejects_read_only_sources_and_ambiguous_destinations_before_extraction() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("input");
        std::fs::write(&data, b"preserve").unwrap();
        let cancel = AtomicBool::new(false);
        for ext in ["zip", "7z", "tar", "tar.zst"] {
            let path = root.path().join(format!("test.{ext}"));
            let dest = root.path().join(format!("out-{ext}"));
            let items = ["a.txt", "b.txt"].map(|name| AddItem { source: data.clone(), name: name.into() });
            let (out, temp) = archive::temp_output(root.path()).unwrap();
            archive::write_pack(out, &path, &items, &mut |_, _| true, &cancel).unwrap();
            temp.persist(&path).unwrap();
            let original = std::fs::read(&path).unwrap();
            let result = run(OpRequest {
                kind: OpKind::Move,
                sources: items.iter().map(|item| Source::Archive { archive: path.clone(), inner: item.name.clone(), is_dir: false }).collect(),
                dest: Some(Dest::Dir(dest.clone())),
                mask: if ext == "zip" { "same.txt" } else { "*.*" }.into(),
            });
            assert!(!result.errors.is_empty(), "{ext}");
            assert!(result.done_sources.is_empty());
            assert!(!dest.exists(), "{ext}");
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn archive_move_to_zip_respects_size_conflict_choice() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("data.txt");
        std::fs::write(&src, b"longer original").unwrap();
        let zip = root.path().join("test.zip");
        let add = archive::expand_sources(std::slice::from_ref(&src), "").unwrap();
        archive::rebuild(&zip, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let original = std::fs::read(&zip).unwrap();
        std::fs::write(&src, b"new").unwrap();
        let request = OpRequest { kind: OpKind::Move, sources: vec![Source::Fs(src.clone())], mask: "*.*".into(),
            dest: Some(Dest::Archive { archive: zip.clone(), inner: String::new() }) };
        let result = run_with_conflict(request.clone(), Decision::CopyLarger);
        assert!(result.errors.is_empty() && result.done_sources.is_empty());
        assert_eq!(std::fs::read(&src).unwrap(), b"new");
        assert_eq!(std::fs::read(&zip).unwrap(), original);
        let result = run_with_conflict(request, Decision::CopySmaller);
        assert!(result.errors.is_empty() && !src.exists());
        archive::extract_one(&ArchiveIndex::open(&zip).unwrap(), "data.txt", &src).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"new");
    }

    #[test]
    fn incomplete_extraction_does_not_remove_zip_members_on_move() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("test.zip");
        let src = dir.path().join("data.txt");
        std::fs::write(&src, b"archive contents").unwrap();
        let add = archive::expand_sources(&[src], "").unwrap();
        archive::rebuild(&zip, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let original = std::fs::read(&zip).unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let existing = dest.join("data.txt");
        std::fs::write(&existing, b"existing").unwrap();
        let request = || OpRequest {
            kind: OpKind::Move,
            sources: vec![Source::Archive { archive: zip.clone(), inner: "data.txt".into(), is_dir: false }],
            dest: Some(Dest::Dir(dest.clone())),
            mask: "*.*".into(),
        };
        for decision in [Decision::Skip, Decision::Cancel] {
            let cancelled = decision == Decision::Cancel;
            let p = run_with_conflict(request(), decision);
            assert_eq!(p.cancelled, cancelled);
            assert!(p.done_sources.is_empty());
            assert_eq!(std::fs::read(&existing).unwrap(), b"existing");
            assert_eq!(std::fs::read(&zip).unwrap(), original);
        }
        // A sharing violation must not request elevation or discard the ZIP entry.
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = std::fs::File::options().read(true).share_mode(0).open(&existing).unwrap();
        let p = run(request());
        assert!(!p.errors.is_empty());
        assert!(p.done_sources.is_empty());
        assert_eq!(std::fs::read(&zip).unwrap(), original);
    }

    #[test]
    fn archive_move_never_deletes_new_children_or_replaced_files() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        let file = tree.join("doc.txt");
        std::fs::write(&file, b"old").unwrap();
        let add = archive::expand_sources(std::slice::from_ref(&tree), "").unwrap();
        let manifest = Worker::pack_manifest(&add, true).unwrap();
        std::fs::write(&file, b"new contents").unwrap();
        std::fs::write(tree.join("new"), b"new child").unwrap();
        for entry in manifest.iter().rev() { assert!(entry.remove_unchanged().is_err()); }
        assert_eq!(std::fs::read(&file).unwrap(), b"new contents");
        assert_eq!(std::fs::read(tree.join("new")).unwrap(), b"new child");
    }

    #[test]
    fn moving_into_zip_retains_a_tree_with_skipped_files() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("existing.zip");
        let tree = dir.path().join("folder");
        std::fs::create_dir(&tree).unwrap();
        let child = tree.join("conflict.txt");
        std::fs::write(&child, b"old").unwrap();
        let add = archive::expand_sources(std::slice::from_ref(&tree), "").unwrap();
        archive::rebuild(&zip, &|_| true, &add, &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        std::fs::write(&child, b"new").unwrap();
        let other = dir.path().join("other.txt");
        std::fs::write(&other, b"added").unwrap();
        let p = run_with_conflict(OpRequest {
            kind: OpKind::Pack { archive: zip.clone(), move_files: true, settings: Default::default() },
            sources: vec![Source::Fs(tree), Source::Fs(other.clone())],
            dest: None,
            mask: "*.*".into(),
        }, Decision::SkipAll);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(std::fs::read(&child).unwrap(), b"new");
        assert!(!other.exists());
        assert_eq!(p.done_sources, ["other.txt"]);
        let index = ArchiveIndex::open(&zip).unwrap();
        archive::extract_one(&index, "folder/conflict.txt", &other).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"old");
        archive::extract_one(&index, "other.txt", &other).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"added");
    }

    #[test]
    fn cancelling_archive_replacement_preserves_originals_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("Архив с пробелами.zip");
        let src = dir.path().join("new.txt");
        std::fs::write(&src, b"source").unwrap();
        archive::rebuild(&zip, &|_| true, &[], &mut |_, _| true, &AtomicBool::new(false)).unwrap();
        let original = std::fs::read(&zip).unwrap();
        let mut permissions = zip.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&zip, permissions).unwrap();
        let denied = std::io::ErrorKind::PermissionDenied.into();
        let can_retry = Action::SaveArchive(&src, &zip).can_retry(&denied);
        let req = OpRequest {
            kind: OpKind::Pack { archive: zip.clone(), move_files: true, settings: Default::default() },
            sources: vec![Source::Fs(src.clone())],
            dest: None,
            mask: "*.*".into(),
        };
        let job = Job::start(1, req, egui::Context::default(), None);
        let started = Instant::now();
        let mut prompted = false;
        loop {
            let p = job.progress();
            if let Some(request) = p.admin_request {
                assert!(request.contains(&zip.to_string_lossy()[..]));
                prompted = true;
                job.cancel();
            }
            if p.finished {
                assert_eq!(prompted, can_retry, "{:?}", p.errors);
                assert_eq!(p.cancelled, prompted);
                assert_eq!(p.errors.is_empty(), prompted);
                assert!(p.done_sources.is_empty());
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        clear_readonly(&zip);
        assert_eq!(std::fs::read(&zip).unwrap(), original);
        assert_eq!(std::fs::read(&src).unwrap(), b"source");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn pack_then_extract_and_delete_inside_zip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("data");
        std::fs::create_dir_all(src.join("inner")).unwrap();
        std::fs::write(src.join("one.txt"), b"1").unwrap();
        std::fs::write(src.join("inner").join("two.txt"), b"22").unwrap();
        let zip = dir.path().join("pack.zip");
        let p = run(OpRequest {
            kind: OpKind::Pack { archive: zip.clone(), move_files: false, settings: Default::default() },
            sources: vec![Source::Fs(src.clone())],
            dest: None,
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);

        let out = dir.path().join("out");
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Archive { archive: zip.clone(), inner: "data/inner".into(), is_dir: true }],
            dest: Some(Dest::Dir(out.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(std::fs::read(out.join("inner").join("two.txt")).unwrap(), b"22");

        let p = run(OpRequest {
            kind: OpKind::Delete { recycle: false },
            sources: vec![Source::Archive { archive: zip.clone(), inner: "data/one.txt".into(), is_dir: false }],
            dest: None,
            mask: String::new(),
        });
        assert!(p.errors.is_empty());
        let idx = ArchiveIndex::open(&zip).unwrap();
        assert!(idx.items.iter().all(|i| i.path != "data/one.txt"));
        assert!(idx.items.iter().any(|i| i.path == "data/inner/two.txt"));

        // Copy a file into the archive, under a subfolder.
        std::fs::write(dir.path().join("new.md"), b"n").unwrap();
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Fs(dir.path().join("new.md"))],
            dest: Some(Dest::Archive { archive: zip.clone(), inner: "data".into() }),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let idx = ArchiveIndex::open(&zip).unwrap();
        assert!(idx.items.iter().any(|i| i.path == "data/new.md"));
    }

    #[test]
    fn extracts_from_7z_and_refuses_to_modify_it() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("data");
        std::fs::create_dir_all(src.join("inner").join("empty")).unwrap();
        std::fs::write(src.join("one.txt"), b"1").unwrap();
        std::fs::write(src.join("inner").join("two.txt"), b"22").unwrap();
        let arc = dir.path().join("pack.7z");
        let p = run(OpRequest {
            kind: OpKind::Pack { archive: arc.clone(), move_files: false, settings: Default::default() },
            sources: vec![Source::Fs(src.clone())],
            dest: None,
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);

        // A folder from inside the archive.
        let out = dir.path().join("out");
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Archive { archive: arc.clone(), inner: "data/inner".into(), is_dir: true }],
            dest: Some(Dest::Dir(out.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(std::fs::read(out.join("inner").join("two.txt")).unwrap(), b"22");
        assert!(out.join("inner").join("empty").is_dir());

        // The whole archive (Alt+F9).
        let all = dir.path().join("all");
        let p = run(OpRequest {
            kind: OpKind::Copy,
            sources: vec![Source::Archive { archive: arc.clone(), inner: String::new(), is_dir: true }],
            dest: Some(Dest::Dir(all.clone())),
            mask: "*.*".into(),
        });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(std::fs::read(all.join("data").join("one.txt")).unwrap(), b"1");

        // 7z is read-only: deleting inside reports a clear error.
        let p = run(OpRequest {
            kind: OpKind::Delete { recycle: false },
            sources: vec![Source::Archive { archive: arc.clone(), inner: "data/one.txt".into(), is_dir: false }],
            dest: None,
            mask: String::new(),
        });
        assert!(p.errors.iter().any(|e| e.contains("can only be read")), "{:?}", p.errors);
    }

    #[test]
    fn unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("a.txt");
        std::fs::write(&t, b"").unwrap();
        assert_eq!(unique_name(&t), dir.path().join("a(1).txt"));
        std::fs::write(dir.path().join("a(1).txt"), b"").unwrap();
        assert_eq!(unique_name(&t), dir.path().join("a(2).txt"));
    }
}
    #[test]
    fn verified_copy_does_not_publish_or_remove_source_on_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        std::fs::write(&source, b"source").unwrap();
        std::fs::write(&target, b"previous target").unwrap();
        let cancel = AtomicBool::new(false);
        let mismatch = prepare_copy(&target, &cancel, |temp| {
            std::fs::write(temp, b"sourfe")?;
            verify_copy(&source, temp, &cancel)
        }).unwrap_err();
        assert!(mismatch.to_string().contains("byte 4"));
        assert_eq!(std::fs::read(&source).unwrap(), b"source");
        assert_eq!(std::fs::read(&target).unwrap(), b"previous target");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
